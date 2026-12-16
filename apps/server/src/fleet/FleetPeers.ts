import {
  FLEET_ACTIVE_DOMAINS,
  FLEET_DEFAULT_GROUP,
  FLEET_POLICY_DOMAIN,
  type FleetBootstrap,
  type FleetRefusal,
  fleetMachineIdOf,
  fleetMachineTransports,
} from "@noli/contracts";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import type * as SqlError from "effect/sql/SqlError";

import * as FleetDatabase from "./FleetDatabase.ts";
import * as FleetIdentity from "./FleetIdentity.ts";
import * as FleetJournal from "./FleetJournal.ts";
import * as FleetPolicy from "./FleetPolicy.ts";

export type FleetAdmission =
  | { readonly _tag: "Admitted"; readonly group: string }
  | { readonly _tag: "Refused"; readonly refusal: FleetRefusal };

export interface FleetPin {
  readonly author: string;
  /** The peer presented a different key; it stays out until a local administrator approves it. */
  readonly keyChanged: boolean;
  /** The author of that different key, while it waits for approval. */
  readonly pendingAuthor?: string;
}

/** Pinned fleet keys per Mesh transport, and the group two machines agree on. */
export class FleetPeers extends Context.Service<
  FleetPeers,
  {
    /** What this machine tells a peer: its key and the group it belongs to, if any. */
    readonly bootstrap: Effect.Effect<FleetBootstrap>;
    /**
     * Pins a first key, refuses a different one, and picks the group: this machine's, else the
     * peer's, else the default. Two different groups are refused.
     */
    readonly admit: (
      transport: string,
      bootstrap: FleetBootstrap,
    ) => Effect.Effect<FleetAdmission, SqlError.SqlError>;
    /**
     * Local administrators only: accepts the key a peer presented after its pin, for every
     * transport of that machine. With `pendingAuthor`, only the key the approver was shown.
     */
    readonly approveKey: (
      transport: string,
      pendingAuthor?: string,
    ) => Effect.Effect<boolean, SqlError.SqlError>;
    readonly pins: Effect.Effect<ReadonlyMap<string, FleetPin>, SqlError.SqlError>;
    /** Members for these transports: pinned, with no unapproved key change. */
    readonly members: (
      transports: Iterable<string>,
    ) => Effect.Effect<ReadonlyMap<string, FleetJournal.FleetMember>, SqlError.SqlError>;
    /**
     * Records the sync pairings of Mesh's first complete listing, once: they were made before
     * pairing shared everything, and keep the choices made for them. Until then nothing is
     * granted.
     */
    readonly recordPairingBaseline: (
      transports: ReadonlyArray<string>,
    ) => Effect.Effect<void, SqlError.SqlError>;
    /**
     * After a transport's first admission: a pairing new in that direction shares every category
     * with a machine nobody has chosen for yet, on each side by its own choice. True when it did.
     */
    readonly grantNewPairing: (transport: string) => Effect.Effect<boolean, SqlError.SqlError>;
    /**
     * Mesh no longer lists `transport`. Pairing that direction again is new; once the machine is
     * gone both ways its grants go too, so pairing it again is a fresh choice.
     */
    readonly forgetPairing: (
      transport: string,
      listed: ReadonlySet<string>,
    ) => Effect.Effect<void, SqlError.SqlError>;
    /**
     * Forgets every recorded pairing Mesh no longer lists, from a complete listing (an online
     * helper), so one removed while this process was not watching is forgotten too. A
     * controller still paired at lower access keeps its record and choices.
     */
    readonly forgetUnlisted: (
      listed: ReadonlySet<string>,
      pairedControllers: ReadonlySet<string>,
    ) => Effect.Effect<void, SqlError.SqlError>;
  }
>()("noli/fleet/FleetPeers") {}

const toBase64 = (bytes: Uint8Array) => Buffer.from(bytes).toString("base64");

const make = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const identity = yield* FleetIdentity.FleetIdentity;
  const policy = yield* FleetPolicy.FleetPolicy;
  const ownKey = toBase64(identity.publicKey.bytes);

  const joinedGroup = policy.authority.pipe(
    Effect.map((authority) => (authority.group.startsWith("solo.") ? null : authority.group)),
  );

  const readPins = NodeSqliteClient.readOnly(
    sql<{
      readonly transport: string;
      readonly public_key: string;
      readonly pending_key: string | null;
    }>`
      SELECT transport, public_key, pending_key FROM peers
    `,
  );

  /**
   * Pins a first key, or records a different one as waiting, in one transaction so two
   * transports of one machine admitted at once agree on its key. True when the key changed.
   */
  const checkAndPin = (transport: string, presented: string) =>
    sql.withTransaction(
      Effect.gen(function* () {
        const [pinned] = yield* sql<{
          readonly public_key: string;
          readonly pending_key: string | null;
        }>`SELECT public_key, pending_key FROM peers WHERE transport = ${transport}`;
        if (pinned !== undefined) {
          if (pinned.public_key === presented) return false;
          if (pinned.pending_key !== presented) {
            yield* sql`UPDATE peers SET pending_key = ${presented} WHERE transport = ${transport}`;
          }
          return true;
        }
        // The machine's other transport already pinned its key: a different one waits here.
        const siblings = fleetMachineTransports(transport).filter((other) => other !== transport);
        const [sibling] =
          siblings.length === 0
            ? []
            : yield* sql<{ readonly public_key: string }>`
                SELECT public_key FROM peers
                WHERE transport IN ${sql.in(siblings)} AND public_key <> ${presented}
                ORDER BY pinned_ms DESC, transport LIMIT 1
              `;
        const nowMs = yield* Clock.currentTimeMillis;
        yield* sql`
          INSERT INTO peers (transport, public_key, pending_key, pinned_ms)
          VALUES (${transport}, ${sibling?.public_key ?? presented},
            ${sibling === undefined ? null : presented}, ${nowMs})
        `;
        return sibling !== undefined;
      }),
    );

  const admit: FleetPeers["Service"]["admit"] = Effect.fn("FleetPeers.admit")(
    function* (transport, bootstrap) {
      const member = FleetJournal.fleetMember(
        transport,
        Buffer.from(bootstrap.publicKey, "base64"),
      );
      if (member === undefined || member.author === identity.author) {
        return { _tag: "Refused", refusal: "invalid" } as const;
      }
      // The usual bootstrap presents the pinned key: a read answers it without the writer.
      const [current] = yield* NodeSqliteClient.readOnly(
        sql<{ readonly public_key: string; readonly pending_key: string | null }>`
          SELECT public_key, pending_key FROM peers WHERE transport = ${transport}
        `,
      );
      if (current?.public_key === bootstrap.publicKey && current.pending_key !== null) {
        // The pinned key came back: a key that waited instead is no longer presented here, and
        // approving it would re-key the machine to a key nothing uses.
        yield* sql`
          UPDATE peers SET pending_key = NULL
          WHERE transport = ${transport} AND pending_key = ${current.pending_key}
        `;
      }
      const changed =
        current?.public_key === bootstrap.publicKey
          ? false
          : yield* checkAndPin(transport, bootstrap.publicKey);
      if (changed) return { _tag: "Refused", refusal: "key_changed" } as const;
      const local = yield* joinedGroup;
      if (local !== null && bootstrap.group !== null && local !== bootstrap.group) {
        return { _tag: "Refused", refusal: "group_mismatch" } as const;
      }
      return { _tag: "Admitted", group: local ?? bootstrap.group ?? FLEET_DEFAULT_GROUP } as const;
    },
  );

  const approveKey: FleetPeers["Service"]["approveKey"] = Effect.fn("FleetPeers.approveKey")(
    function* (transport, pendingAuthor) {
      return yield* sql.withTransaction(
        Effect.gen(function* () {
          const [row] = yield* sql<{ readonly pending_key: string }>`
            SELECT pending_key FROM peers WHERE transport = ${transport} AND pending_key IS NOT NULL
          `;
          if (row === undefined) return false;
          // `admit` may have replaced the waiting key since the approver saw it.
          const waiting = FleetJournal.fleetMember(
            transport,
            Buffer.from(row.pending_key, "base64"),
          );
          if (pendingAuthor !== undefined && waiting?.author !== pendingAuthor) return false;
          // One key per machine: every transport takes it, and only a matching wait clears.
          const nowMs = yield* Clock.currentTimeMillis;
          yield* sql`
            UPDATE peers SET public_key = ${row.pending_key}, pinned_ms = ${nowMs},
              pending_key = CASE WHEN pending_key = ${row.pending_key} THEN NULL ELSE pending_key END
            WHERE transport IN ${sql.in(fleetMachineTransports(transport))}
          `;
          return true;
        }),
      );
    },
  );

  const pins: FleetPeers["Service"]["pins"] = readPins.pipe(
    Effect.map((rows) => {
      const result = new Map<string, FleetPin>();
      for (const row of rows) {
        const member = FleetJournal.fleetMember(
          row.transport,
          Buffer.from(row.public_key, "base64"),
        );
        if (member !== undefined) {
          const pending =
            row.pending_key === null
              ? undefined
              : FleetJournal.fleetMember(row.transport, Buffer.from(row.pending_key, "base64"));
          result.set(row.transport, {
            author: member.author,
            keyChanged: row.pending_key !== null,
            ...(pending === undefined ? {} : { pendingAuthor: pending.author }),
          });
        }
      }
      return result;
    }),
    Effect.withSpan("FleetPeers.pins"),
  );

  const members: FleetPeers["Service"]["members"] = Effect.fn("FleetPeers.members")(
    function* (transports) {
      const wanted = new Set(transports);
      const result = new Map<string, FleetJournal.FleetMember>();
      for (const row of yield* readPins) {
        if (!wanted.has(row.transport) || row.pending_key !== null) continue;
        const member = FleetJournal.fleetMember(
          row.transport,
          Buffer.from(row.public_key, "base64"),
        );
        if (member !== undefined) result.set(row.transport, member);
      }
      return result;
    },
  );

  const directionOf = (transport: string) =>
    transport.startsWith("server.") ? "dialed" : "controller_sync";

  const baselineDone = sql<{ readonly done: number }>`
    SELECT EXISTS (SELECT 1 FROM fleet_state WHERE key = 'pairing-baseline') AS done
  `.pipe(Effect.map((rows) => rows[0]?.done === 1));

  const recordPairingBaseline: FleetPeers["Service"]["recordPairingBaseline"] = Effect.fn(
    "FleetPeers.recordPairingBaseline",
  )(function* (transports) {
    if (yield* NodeSqliteClient.readOnly(baselineDone)) return;
    yield* sql.withTransaction(
      Effect.gen(function* () {
        for (const transport of transports) {
          const machine = fleetMachineIdOf(transport);
          if (machine === undefined) continue;
          yield* sql`
            INSERT OR IGNORE INTO known_machines (machine_id, direction)
            VALUES (${machine}, ${directionOf(transport)})
          `;
        }
        yield* sql`INSERT OR IGNORE INTO fleet_state (key, value) VALUES ('pairing-baseline', '1')`;
      }),
    );
  });

  const grantNewPairing: FleetPeers["Service"]["grantNewPairing"] = Effect.fn(
    "FleetPeers.grantNewPairing",
  )(function* (transport) {
    const machine = fleetMachineIdOf(transport);
    if (machine === undefined) return false;
    // Every bootstrap after the first finds the pairing recorded: a read answers it.
    const [recorded] = yield* NodeSqliteClient.readOnly(
      sql<{ readonly known: number }>`
        SELECT EXISTS (
          SELECT 1 FROM known_machines
          WHERE machine_id = ${machine} AND direction = ${directionOf(transport)}
        ) AS known
      `,
    );
    if (recorded?.known === 1) return false;
    return yield* sql.withTransaction(
      Effect.gen(function* () {
        if (!(yield* baselineDone)) return false;
        const inserted = yield* sql<{ readonly machine_id: string }>`
          INSERT INTO known_machines (machine_id, direction)
          VALUES (${machine}, ${directionOf(transport)})
          ON CONFLICT DO NOTHING RETURNING machine_id
        `;
        if (inserted.length === 0) return false;
        const transports = fleetMachineTransports(transport);
        // A machine reached the other way already has choices; the default Settings grant every
        // member receives is not one.
        const [chosen] = yield* sql<{ readonly chosen: number }>`
          SELECT EXISTS (
            SELECT 1 FROM domain_grants WHERE peer IN ${sql.in(transports)}
              AND (domain <> ${FLEET_POLICY_DOMAIN} OR revoked_ms IS NOT NULL)
          ) AS chosen
        `;
        if (chosen?.chosen === 1) return false;
        // The machine's other transport gets the same choice unless it is pinned to another key.
        const [own] = yield* sql<{ readonly public_key: string }>`
          SELECT public_key FROM peers WHERE transport = ${transport}
        `;
        const otherKeys = new Set(
          own === undefined
            ? []
            : (yield* sql<{ readonly transport: string }>`
                SELECT transport FROM peers
                WHERE transport IN ${sql.in(transports)} AND public_key <> ${own.public_key}
              `).map((row) => row.transport),
        );
        const nowMs = yield* Clock.currentTimeMillis;
        for (const peer of transports.filter((candidate) => !otherKeys.has(candidate))) {
          for (const domain of FLEET_ACTIVE_DOMAINS) {
            yield* sql`
              INSERT OR IGNORE INTO domain_grants (peer, domain, granted_ms, revoked_ms)
              VALUES (${peer}, ${domain}, ${nowMs}, NULL)
            `;
          }
        }
        return true;
      }),
    );
  });

  const forgetPairing: FleetPeers["Service"]["forgetPairing"] = Effect.fn(
    "FleetPeers.forgetPairing",
  )(function* (transport, listed) {
    const machine = fleetMachineIdOf(transport);
    if (machine === undefined) return;
    const transports = fleetMachineTransports(transport);
    yield* sql.withTransaction(
      Effect.gen(function* () {
        yield* sql`
          DELETE FROM known_machines
          WHERE machine_id = ${machine} AND direction = ${directionOf(transport)}
        `;
        if (transports.some((other) => listed.has(other))) return;
        yield* sql`DELETE FROM domain_grants WHERE peer IN ${sql.in(transports)}`;
      }),
    );
  });

  const forgetUnlisted: FleetPeers["Service"]["forgetUnlisted"] = Effect.fn(
    "FleetPeers.forgetUnlisted",
  )(function* (listed, pairedControllers) {
    const known = yield* NodeSqliteClient.readOnly(
      sql<{ readonly machine_id: string; readonly direction: string }>`
        SELECT machine_id, direction FROM known_machines
      `,
    );
    for (const { machine_id: machine, direction } of known) {
      const transport = direction === "dialed" ? `server.${machine}` : `controller.${machine}`;
      if (listed.has(transport)) continue;
      if (direction === "controller_sync" && pairedControllers.has(machine)) continue;
      // Still paired the other way, or lowered to control: the machine keeps its choices.
      const stillPaired = new Set(
        pairedControllers.has(machine) ? [...listed, `controller.${machine}`] : listed,
      );
      yield* forgetPairing(transport, stillPaired);
    }
    // Grants of a machine paired in no direction any more, left when its last recorded direction
    // went while an unrecorded one remained: pairing it again must be a fresh choice.
    const granted = yield* NodeSqliteClient.readOnly(
      sql<{ readonly peer: string }>`SELECT DISTINCT peer FROM domain_grants`,
    );
    const stale = new Set<string>();
    for (const { peer } of granted) {
      const machine = fleetMachineIdOf(peer);
      if (machine === undefined || pairedControllers.has(machine)) continue;
      if (fleetMachineTransports(peer).some((transport) => listed.has(transport))) continue;
      stale.add(machine);
    }
    for (const machine of stale) {
      yield* sql`
        DELETE FROM domain_grants
        WHERE peer IN (${`server.${machine}`}, ${`controller.${machine}`})
      `;
    }
  });

  return FleetPeers.of({
    bootstrap: joinedGroup.pipe(Effect.map((group) => ({ publicKey: ownKey, group }))),
    admit,
    approveKey,
    pins,
    members,
    recordPairingBaseline,
    grantNewPairing,
    forgetPairing,
    forgetUnlisted,
  });
});

export const layer = Layer.effect(FleetPeers, make);
