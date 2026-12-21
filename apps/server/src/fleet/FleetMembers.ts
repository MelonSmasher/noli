/**
 * `fleet.members`: each machine signs which machines it shares each domain with, and
 * a machine accepts the machines its paired machines vouch for, chain by chain, so sharing passes
 * on. Every hop must share the domain. A machine this one pinned, paired now or once, is decided
 * here alone: a statement never brings back what was unpaired or held back on this machine.
 */
import {
  FLEET_ACTIVE_DOMAINS,
  FLEET_GATED_CAPABILITIES,
  FLEET_MAX_AUTHORS,
  FLEET_MAX_PAGE_OPS,
  FLEET_MEMBER_NAME_MAX,
  FLEET_MEMBERS_DOMAIN,
  FLEET_MEMBERS_MAX,
  FLEET_MEMBERS_KEY,
  type EnvironmentMachineKind,
  type FleetDomain,
  type FleetMembersEntry,
  type FleetMembersStatement,
  type FleetOperation,
  canonicalJson,
  fleetMembersStatementOf,
  isEnvironmentMachineKind,
} from "@noli/contracts";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Semaphore from "effect/Semaphore";
import type * as SqlError from "effect/sql/SqlError";

import * as FleetDatabase from "./FleetDatabase.ts";
import * as FleetIdentity from "./FleetIdentity.ts";
import * as FleetJournal from "./FleetJournal.ts";
import * as FleetPolicy from "./FleetPolicy.ts";
import { type FleetPublicKey, fleetAuthorOf, fleetPublicKey } from "./fleetSignature.ts";

/** A machine named in a statement, with its key already checked. */
interface Vouched {
  readonly author: string;
  readonly publicKey: FleetPublicKey;
  readonly name: string;
  readonly domains: ReadonlyArray<FleetDomain>;
}

/**
 * The machines relayed to `self`: for each domain, start at the members it grants that domain and
 * follow each accepted machine's statement to the machines it grants that domain, skipping pinned
 * ones. A statement counts only while its author is accepted, so a machine dropped from the
 * statement that vouched for it leaves unless another chain still reaches it.
 */
export const fleetRelayClosure = (input: {
  readonly self: string;
  readonly members: ReadonlyMap<string, FleetJournal.FleetMember>;
  readonly granted: (transport: string, domain: FleetDomain) => boolean;
  /** Every author this machine pinned, current or awaiting approval, and its own. */
  readonly pinned: ReadonlySet<string>;
  readonly statements: ReadonlyMap<string, ReadonlyArray<Vouched>>;
  readonly capabilities: ReadonlyMap<string, ReadonlySet<string>>;
  /** The icon each author's own statement named. */
  readonly machines: ReadonlyMap<string, EnvironmentMachineKind>;
}): ReadonlyMap<string, FleetJournal.FleetRelayedMember> => {
  const found = new Map<
    string,
    { publicKey: FleetPublicKey; name: string; via: string; domains: Set<FleetDomain> }
  >();
  // A member's grants here are this machine's decision, even where another chain names it.
  const pinned = new Set(input.pinned);
  for (const member of input.members.values()) pinned.add(member.author);
  // A page offers this machine, its members and every relayed machine; past the cap it would be
  // refused for every peer, so a long statement anywhere upstream cannot stop replication here.
  const room = Math.max(0, FLEET_MAX_AUTHORS - 1 - input.members.size);
  for (const domain of FLEET_ACTIVE_DOMAINS) {
    const via = new Map<string, string>();
    const queue: Array<string> = [];
    for (const member of input.members.values()) {
      if (member.author === input.self || !input.granted(member.transport, domain)) continue;
      via.set(member.author, member.transport);
      queue.push(member.author);
    }
    for (let index = 0; index < queue.length; index += 1) {
      const voucher = queue[index]!;
      for (const vouched of input.statements.get(voucher) ?? []) {
        if (!vouched.domains.includes(domain)) continue;
        if (pinned.has(vouched.author) || via.has(vouched.author)) continue;
        if (!found.has(vouched.author) && found.size >= room) continue;
        const route = via.get(voucher)!;
        via.set(vouched.author, route);
        queue.push(vouched.author);
        const entry = found.get(vouched.author);
        if (entry === undefined) {
          found.set(vouched.author, {
            publicKey: vouched.publicKey,
            name: vouched.name,
            via: route,
            domains: new Set([domain]),
          });
        } else {
          entry.domains.add(domain);
        }
      }
    }
  }
  const result = new Map<string, FleetJournal.FleetRelayedMember>();
  for (const [author, entry] of found) {
    const machine = input.machines.get(author);
    result.set(author, {
      author,
      publicKey: entry.publicKey,
      domains: entry.domains,
      via: entry.via,
      name: entry.name,
      capabilities: input.capabilities.get(author),
      ...(machine === undefined ? {} : { machine }),
    });
  }
  return result;
};

export class FleetMembers extends Context.Service<
  FleetMembers,
  {
    /** The machines relayed to this one, from the members it pairs with and what it pinned. */
    readonly relayed: (input: {
      readonly members: ReadonlyMap<string, FleetJournal.FleetMember>;
      readonly pinned: ReadonlySet<string>;
    }) => Effect.Effect<ReadonlyMap<string, FleetJournal.FleetRelayedMember>, SqlError.SqlError>;
    /** Projects received statements; returns how many applied, so the caller recomputes once. */
    readonly applyReceived: Effect.Effect<number, FleetJournal.JournalError>;
    /**
     * Signs this machine's statement when it changed. `paired` is every pinned machine Mesh lists,
     * whatever its passing problem, so a blip never rewrites it. `deferred` while a journal that
     * has not heard back from a member since it started may still be recovering.
     */
    readonly publish: (input: {
      readonly authority: FleetJournal.FleetAuthority;
      readonly paired: ReadonlyMap<string, FleetJournal.FleetMember>;
      readonly names: ReadonlyMap<string, string>;
      /** The icon this machine shows for itself, signed once every holder can read it. */
      readonly machine: EnvironmentMachineKind;
    }) => Effect.Effect<"signed" | "unchanged" | "deferred", FleetJournal.JournalError>;
  }
>()("noli/fleet/FleetMembers") {}

/**
 * This machine's grants, with the defaults a member without a row is offered at its next
 * exchange, as Settings shows them; the journal stores those rows before anything moves.
 */
const grantedBy = (grants: ReadonlyArray<FleetJournal.FleetGrant>) => {
  const stored = new Map(
    grants.map((grant) => [`${grant.peer}\u0000${grant.domain}`, grant.granted]),
  );
  return (transport: string, domain: FleetDomain): boolean =>
    stored.get(`${transport}\u0000${domain}`) ??
    FleetJournal.DEFAULT_GRANTED_DOMAINS.includes(domain);
};

// Whole code points only: half a surrogate pair is not valid canonical JSON.
const truncateName = (name: string): string => {
  let result = "";
  for (const char of name) {
    if (result.length + char.length > FLEET_MEMBER_NAME_MAX) break;
    result += char;
  }
  return result;
};

// Statements are written only by this module after validation.
const parseStored = (text: string): FleetMembersStatement => JSON.parse(text);

const make = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const journal = yield* FleetJournal.FleetJournal;
  const identity = yield* FleetIdentity.FleetIdentity;
  const policy = yield* FleetPolicy.FleetPolicy;
  const lock = yield* Semaphore.make(1);
  // Key objects are built once per key; statements repeat the same few.
  const keys = new Map<string, FleetPublicKey | undefined>();
  const keyOf = (base64: string) => {
    if (!keys.has(base64)) keys.set(base64, fleetPublicKey(Buffer.from(base64, "base64")));
    return keys.get(base64);
  };

  const readStatements = sql<{ readonly author: string; readonly statement_json: string }>`
    SELECT author, statement_json FROM member_statements
  `;

  const relayed: FleetMembers["Service"]["relayed"] = Effect.fn("FleetMembers.relayed")(function* ({
    members,
    pinned,
  }) {
    const [grants, rows] = yield* NodeSqliteClient.readOnly(
      Effect.all([journal.grants, readStatements]),
    );
    const granted = grantedBy(grants);
    const statements = new Map<string, ReadonlyArray<Vouched>>();
    const capabilities = new Map<string, ReadonlySet<string>>();
    const machines = new Map<string, EnvironmentMachineKind>();
    for (const row of rows) {
      const statement = parseStored(row.statement_json);
      capabilities.set(row.author, new Set(statement.capabilities));
      // A newer machine may name a kind this version does not know; it shows the default.
      if (isEnvironmentMachineKind(statement.machine)) machines.set(row.author, statement.machine);
      statements.set(
        row.author,
        statement.members.flatMap((entry) => {
          const publicKey = keyOf(entry.publicKey);
          return publicKey === undefined
            ? []
            : [
                {
                  author: fleetAuthorOf(publicKey.bytes),
                  publicKey,
                  name: entry.name,
                  // A newer machine may name domains this version does not replicate.
                  domains: FLEET_ACTIVE_DOMAINS.filter((domain) => entry.domains.includes(domain)),
                },
              ];
        }),
      );
    }
    return fleetRelayClosure({
      self: identity.author,
      members,
      granted,
      pinned: new Set([...pinned, identity.author]),
      statements,
      capabilities,
      machines,
    });
  });

  // Only an author's latest statement counts; a late older one changes nothing.
  const project = Effect.fnUntraced(function* (op: FleetOperation) {
    const statement = fleetMembersStatementOf(op);
    if (statement === undefined) return yield* new FleetJournal.FleetInvalidOperationError();
    yield* sql`
      INSERT INTO member_statements (author, seq, statement_json)
      VALUES (${op.id.author}, ${op.id.seq}, ${canonicalJson(statement)})
      ON CONFLICT (author) DO UPDATE SET seq = excluded.seq, statement_json = excluded.statement_json
      WHERE excluded.seq > member_statements.seq
    `;
  });

  const applyReceived: FleetMembers["Service"]["applyReceived"] = lock
    .withPermits(1)(
      Effect.gen(function* () {
        const authority = yield* policy.authority;
        let total = 0;
        while (true) {
          const applied = yield* journal.applyReady({
            authority,
            domain: FLEET_MEMBERS_DOMAIN,
            limit: FLEET_MAX_PAGE_OPS,
            project,
          });
          if (applied === 0) break;
          total += applied;
        }
        return total;
      }),
    )
    .pipe(Effect.withSpan("FleetMembers.applyReceived"));

  const statementOf = (
    paired: ReadonlyMap<string, FleetJournal.FleetMember>,
    names: ReadonlyMap<string, string>,
    granted: (transport: string, domain: FleetDomain) => boolean,
    machine: EnvironmentMachineKind | undefined,
  ): FleetMembersStatement => {
    // A machine reached both ways is one entry: its key, with what either transport grants.
    const byKey = new Map<string, FleetMembersEntry>();
    for (const member of paired.values()) {
      const publicKey = Buffer.from(member.publicKey.bytes).toString("base64");
      const previous = byKey.get(publicKey);
      const domains = FLEET_ACTIVE_DOMAINS.filter(
        (domain) =>
          granted(member.transport, domain) || previous?.domains.includes(domain) === true,
      ) as FleetMembersEntry["domains"];
      if (domains.length === 0) continue;
      byKey.set(publicKey, {
        publicKey,
        name: previous?.name || truncateName(names.get(member.transport) ?? ""),
        domains,
      });
    }
    const members = [...byKey.values()];
    members.sort((a, b) => (a.publicKey < b.publicKey ? -1 : a.publicKey > b.publicKey ? 1 : 0));
    return {
      members: members.slice(0, FLEET_MEMBERS_MAX),
      capabilities: [...FLEET_GATED_CAPABILITIES].sort(),
      ...(machine === undefined ? {} : { machine }),
    };
  };

  const publish: FleetMembers["Service"]["publish"] = Effect.fn("FleetMembers.publish")(function* ({
    authority,
    paired,
    names,
    machine,
  }) {
    return yield* lock.withPermits(1)(
      Effect.gen(function* () {
        if (authority.group.startsWith("solo.") || authority.members.size === 0) {
          return "unchanged" as const;
        }
        if (yield* journal.signingPaused(authority)) return "deferred" as const;
        // The latest this machine signed, applied or not, so a restart never signs it twice.
        const [last] = yield* NodeSqliteClient.readOnly(
          sql<{ readonly payload_json: string }>`
              SELECT payload_json FROM ops
              WHERE domain = ${FLEET_MEMBERS_DOMAIN} AND author = ${identity.author}
                AND group_id = ${authority.group} AND key = ${FLEET_MEMBERS_KEY}
              ORDER BY seq DESC LIMIT 1
            `,
        );
        // An older holder refuses a statement with a field it does not know, so the icon waits
        // until every holder advertised it. Once signed it stays: operations replicate in order,
        // so dropping it would not reach an older holder, and peers re-advertise after a restart.
        const signedBefore =
          last !== undefined && Object.hasOwn(parseStored(last.payload_json), "machine");
        const signed =
          signedBefore || (yield* policy.supports("members.machine", FLEET_MEMBERS_DOMAIN))
            ? machine
            : undefined;
        const statement = statementOf(paired, names, grantedBy(yield* journal.grants), signed);
        if (last?.payload_json === canonicalJson(statement)) return "unchanged" as const;
        yield* journal.append({
          authority,
          domain: FLEET_MEMBERS_DOMAIN,
          key: FLEET_MEMBERS_KEY,
          payload: statement,
          project,
        });
        return "signed" as const;
      }),
    );
  });

  return FleetMembers.of({ relayed, applyReceived, publish });
});

export const layer = Layer.effect(FleetMembers, make);
