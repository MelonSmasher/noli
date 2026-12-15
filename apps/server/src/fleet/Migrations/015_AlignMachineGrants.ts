import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

// Fixed here, not imported: a migration must read the same tomorrow as when it shipped.
const POLICY_DOMAIN = "fleet.policy";
const machineIdOf = (transport: string): string | undefined => {
  for (const prefix of ["server.", "controller."]) {
    if (transport.startsWith(prefix) && transport.length > prefix.length) {
      return transport.slice(prefix.length);
    }
  }
  return undefined;
};

interface Pin {
  readonly transport: string;
  readonly public_key: string;
  readonly pending_key: string | null;
  readonly pinned_ms: number;
}

interface Grant {
  readonly peer: string;
  readonly domain: string;
  readonly granted_ms: number;
  readonly revoked_ms: number | null;
}

const decidedAt = (grant: Grant) => grant.revoked_ms ?? grant.granted_ms;

/**
 * The machine's one decision for a domain. Settings may have been offered by default without
 * anyone choosing, so any refusal of them stands; otherwise the latest choice wins and a
 * refusal wins a tie.
 */
const mergedGrant = (domain: string, grants: ReadonlyArray<Grant>): Grant => {
  const revoked = grants.filter((grant) => grant.revoked_ms !== null);
  if (domain === POLICY_DOMAIN && revoked.length > 0) {
    return revoked.reduce((latest, grant) =>
      decidedAt(grant) > decidedAt(latest) ? grant : latest,
    );
  }
  return grants.reduce((latest, grant) => {
    const at = decidedAt(grant);
    const latestAt = decidedAt(latest);
    if (at !== latestAt) return at > latestAt ? grant : latest;
    return grant.revoked_ms !== null ? grant : latest;
  });
};

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // A machine paired both ways is reached over `server.<id>` and `controller.<id>`; until now
  // each transport kept its own key and grants. From here a machine has one key and one decision
  // per domain, kept on both transports' rows so an older build reads the same grants.
  const pins = yield* sql<Pin>`SELECT transport, public_key, pending_key, pinned_ms FROM peers`;
  const byMachine = new Map<string, Array<Pin>>();
  for (const pin of pins) {
    const machine = machineIdOf(pin.transport);
    if (machine === undefined) continue;
    byMachine.set(machine, [...(byMachine.get(machine) ?? []), pin]);
  }
  // Two transports pinned to different keys: the one pinned last keeps the machine's key and the
  // other takes it. The other's own grants are dropped below; if it presents its old key again,
  // `admit` refuses it as a changed key until a local approval.
  const quarantined = new Set<string>();
  for (const machinePins of byMachine.values()) {
    if (machinePins.length < 2) continue;
    const [kept, ...others] = [...machinePins].sort(
      (a, b) => b.pinned_ms - a.pinned_ms || (a.transport < b.transport ? -1 : 1),
    );
    for (const other of others) {
      if (kept === undefined || other.public_key === kept.public_key) continue;
      quarantined.add(other.transport);
      // A key it already waits on that is not the kept one stays waiting; otherwise nothing waits,
      // and `admit` flags the old key if it is ever presented again. Waiting on the kept key, or
      // on a dead one, would only offer an approval that breaks the transport that works.
      const waiting =
        other.pending_key !== null && other.pending_key !== kept.public_key
          ? other.pending_key
          : null;
      yield* sql`
        UPDATE peers SET public_key = ${kept.public_key}, pending_key = ${waiting}
        WHERE transport = ${other.transport}
      `;
    }
  }

  const grants = yield* sql<Grant>`
    SELECT peer, domain, granted_ms, revoked_ms FROM domain_grants
  `;
  const decisions = new Map<string, Map<string, Array<Grant>>>();
  for (const grant of grants) {
    const machine = machineIdOf(grant.peer);
    if (machine === undefined) continue;
    // A quarantined key's choices are not the machine's.
    if (quarantined.has(grant.peer)) continue;
    const domains = decisions.get(machine) ?? new Map<string, Array<Grant>>();
    domains.set(grant.domain, [...(domains.get(grant.domain) ?? []), grant]);
    decisions.set(machine, domains);
  }
  // Nothing the quarantined key chose survives to apply once a key is approved: its transport
  // takes the machine's decisions below, or none.
  for (const transport of quarantined) {
    yield* sql`DELETE FROM domain_grants WHERE peer = ${transport}`;
  }
  // Both directions carry the machine's decisions, even one never seen yet: a refusal made
  // before must still hold when the other direction pairs.
  for (const [machine, domains] of decisions) {
    const transports = [`server.${machine}`, `controller.${machine}`];
    for (const [domain, domainGrants] of domains) {
      const merged = mergedGrant(domain, domainGrants);
      for (const transport of transports) {
        yield* sql`
          INSERT INTO domain_grants (peer, domain, granted_ms, revoked_ms)
          VALUES (${transport}, ${domain}, ${merged.granted_ms}, ${merged.revoked_ms})
          ON CONFLICT (peer, domain) DO UPDATE SET
            granted_ms = excluded.granted_ms, revoked_ms = excluded.revoked_ms
          WHERE granted_ms <> excluded.granted_ms OR revoked_ms IS NOT excluded.revoked_ms
        `;
      }
    }
  }
});
