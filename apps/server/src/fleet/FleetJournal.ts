import {
  FLEET_ACTIVE_DOMAINS,
  FLEET_MAX_AUTHORS,
  FLEET_MEMBERS_DOMAIN,
  FLEET_REPLICATED_DOMAINS,
  FLEET_MAX_PAGE_BYTES,
  FLEET_MAX_PAGE_OPS,
  FLEET_POLICY_DOMAIN,
  FLEET_ACCOUNTS_DOMAIN,
  FLEET_SECRETS_DOMAIN,
  FLEET_USAGE_DOMAIN,
  accountIdOfFleetKey,
  decodeFleetAccountValue,
  FLEET_PROTOCOL,
  type EnvironmentMachineKind,
  type FleetDomain,
  type FleetDomainAuthors,
  type FleetDomainFrontiers,
  type FleetEnvelope,
  type FleetFrontier,
  type FleetOpId,
  type FleetOperation,
  type FleetPolicyConflict,
  FleetUnsignedOperation,
  type FleetUnsignedOperation as FleetUnsignedOperationType,
  canonicalJson,
  fleetMachineTransports,
  decodeFleetPolicyValue,
  fleetEncodedLength,
  fleetMembersStatementOf,
  fleetUsageValueOf,
} from "@noli/contracts";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Result from "effect/Result";
import * as Schema from "effect/Schema";
import type * as SqlError from "effect/sql/SqlError";

import * as FleetDatabase from "./FleetDatabase.ts";
import * as FleetIdentity from "./FleetIdentity.ts";
import {
  type FleetPublicKey,
  fleetAuthorOf,
  fleetPublicKey,
  verifyFleetOperation,
} from "./fleetSignature.ts";
import { fleetSecretValueOf } from "./fleetSecretOps.ts";
import { policyFieldClass, validPolicyOperation } from "./policyFields.ts";

export class FleetUnauthorizedError extends Schema.TaggedError<FleetUnauthorizedError>()(
  "FleetUnauthorizedError",
  {},
) {
  override get message(): string {
    return "Fleet replication is not authorized.";
  }
}

export class FleetSignatureError extends Schema.TaggedError<FleetSignatureError>()(
  "FleetSignatureError",
  {},
) {
  override get message(): string {
    return "A fleet operation signature was rejected.";
  }
}

export class FleetInvalidOperationError extends Schema.TaggedError<FleetInvalidOperationError>()(
  "FleetInvalidOperationError",
  {},
) {
  override get message(): string {
    return "Invalid fleet replication operation.";
  }
}

export class FleetPageTooLargeError extends Schema.TaggedError<FleetPageTooLargeError>()(
  "FleetPageTooLargeError",
  {},
) {
  override get message(): string {
    return "A fleet operation exceeds the page limit.";
  }
}

export class FleetMissingContextError extends Schema.TaggedError<FleetMissingContextError>()(
  "FleetMissingContextError",
  {},
) {
  override get message(): string {
    return "Fleet replication is missing earlier operations of an author.";
  }
}

export class FleetEquivocationError extends Schema.TaggedError<FleetEquivocationError>()(
  "FleetEquivocationError",
  { author: Schema.String, seq: Schema.Number },
) {
  override get message(): string {
    return `Fleet author ${this.author} signed two different operations as ${this.seq}.`;
  }
}

export class FleetRecoveringError extends Schema.TaggedError<FleetRecoveringError>()(
  "FleetRecoveringError",
  {},
) {
  override get message(): string {
    return "This machine is recovering its fleet history from its peers; try again shortly.";
  }
}

/** A paired machine: its Mesh transport id and its pinned fleet key. */
export interface FleetMember {
  readonly transport: string;
  readonly author: string;
  readonly publicKey: FleetPublicKey;
}

/**
 * A machine this one is not paired with, accepted because a chain of paired machines vouches for
 * it in each of `domains`. Never a machine this one pinned: there only the local decision counts.
 */
export interface FleetRelayedMember {
  readonly author: string;
  readonly publicKey: FleetPublicKey;
  readonly domains: ReadonlySet<FleetDomain>;
  /** The transport of the paired machine the chain starts at. */
  readonly via: string;
  readonly name: string;
  /** What its own statement advertised; undefined until that statement arrives. */
  readonly capabilities: ReadonlySet<string> | undefined;
  /** The icon its own statement named, if any. */
  readonly machine?: EnvironmentMachineKind;
}

/** A point-in-time membership view; the caller holds it fixed for one journal call. */
export interface FleetAuthority {
  readonly group: string;
  /** Keyed by transport id. */
  readonly members: ReadonlyMap<string, FleetMember>;
  /** Keyed by author. */
  readonly relayed?: ReadonlyMap<string, FleetRelayedMember>;
}

/**
 * Whether a relayed machine is accepted in `domain`. `fleet.members` follows any domain; the
 * others wait for its own statement, so a machine that predates relaying, which would never seal
 * its sign-ins for this one, is not half accepted.
 */
export const relayedIn = (member: FleetRelayedMember, domain: FleetDomain): boolean =>
  domain === FLEET_MEMBERS_DOMAIN
    ? member.domains.size > 0
    : member.capabilities !== undefined && member.domains.has(domain);

/** Authors are the hash of their key, so a member's author can never name another key. */
export const fleetMember = (transport: string, publicKey: Uint8Array): FleetMember | undefined => {
  const key = fleetPublicKey(publicKey);
  return key === undefined
    ? undefined
    : { transport, author: fleetAuthorOf(key.bytes), publicKey: key };
};

export interface FleetGrant {
  readonly peer: string;
  readonly domain: FleetDomain;
  readonly granted: boolean;
}

/** A consumer's projection, committed in the same transaction as the operation's receipt. */
export type FleetProjection<E> = (op: FleetOperation) => Effect.Effect<void, E>;

export type JournalError =
  | FleetUnauthorizedError
  | FleetSignatureError
  | FleetInvalidOperationError
  | FleetPageTooLargeError
  | FleetMissingContextError
  | FleetEquivocationError
  | FleetRecoveringError
  | SqlError.SqlError;

export const DEFAULT_GRANTED_DOMAINS: ReadonlyArray<FleetDomain> = [FLEET_POLICY_DOMAIN];
const DEFAULT_GRANTED_DOMAINS_JSON = canonicalJson(DEFAULT_GRANTED_DOMAINS);
const ACTIVE_DOMAINS_JSON = canonicalJson(FLEET_ACTIVE_DOMAINS);
const VERIFY_CONCURRENCY = 8;

// Stored JSON and json_each arguments are written by this journal alone, after validation.
const parseStored = <A>(text: string): A => JSON.parse(text);

export class FleetJournal extends Context.Service<
  FleetJournal,
  {
    /** Signs and stores a local operation, projecting it and its receipt in one transaction. */
    readonly append: <E = never>(input: {
      readonly authority: FleetAuthority;
      readonly domain: FleetDomain;
      readonly key: string;
      readonly payload: FleetUnsignedOperationType["payload"];
      readonly project?: FleetProjection<E>;
    }) => Effect.Effect<FleetOperation, E | JournalError>;
    /** Stores a peer's page and receipts; refuses the whole envelope on equivocation or a gap. */
    readonly receive: (input: {
      readonly authority: FleetAuthority;
      readonly peer: string;
      readonly envelope: FleetEnvelope;
    }) => Effect.Effect<number, JournalError>;
    /** Read-only: whether `receive` would write anything. */
    readonly receiveNeeded: (input: {
      readonly authority: FleetAuthority;
      readonly peer: string;
      readonly envelope: FleetEnvelope;
    }) => Effect.Effect<boolean, JournalError>;
    readonly apply: <E = never>(input: {
      readonly authority: FleetAuthority;
      readonly id: FleetOpId;
      readonly project?: FleetProjection<E>;
    }) => Effect.Effect<boolean, E | JournalError>;
    /**
     * Applies up to `limit` received operations in one commit, each in its own savepoint. A failed
     * operation rolls back only itself; earlier receipts commit before the error returns.
     */
    readonly applyReady: <E = never>(input: {
      readonly authority: FleetAuthority;
      readonly domain: FleetDomain;
      readonly limit: number;
      readonly project?: FleetProjection<E>;
    }) => Effect.Effect<number, E | JournalError>;
    readonly ready: (input: {
      readonly authority: FleetAuthority;
      readonly domain: FleetDomain;
      readonly limit: number;
      readonly after?: FleetOpId;
    }) => Effect.Effect<ReadonlyArray<FleetOpId>, SqlError.SqlError>;
    /** The next bounded page for `peer`, from the frontier and authors it advertised. */
    readonly page: (input: {
      readonly authority: FleetAuthority;
      readonly peer: string;
      readonly known: FleetDomainFrontiers;
      readonly accepted: FleetDomainAuthors;
    }) => Effect.Effect<FleetEnvelope, JournalError>;
    readonly frontiers: Effect.Effect<FleetDomainFrontiers, SqlError.SqlError>;
    readonly peerFrontier: (peer: string) => Effect.Effect<FleetDomainFrontiers, SqlError.SqlError>;
    readonly peerAuthors: (peer: string) => Effect.Effect<FleetDomainAuthors, SqlError.SqlError>;
    /** True while a lost or older journal waits for peers to return this machine's own history. */
    readonly signingPaused: (
      authority: FleetAuthority,
    ) => Effect.Effect<boolean, SqlError.SqlError>;
    /** Local administrators only; never reachable by a Mesh caller. */
    readonly setGrant: (input: {
      readonly authority: FleetAuthority;
      readonly peer: string;
      readonly domain: FleetDomain;
      readonly granted: boolean;
    }) => Effect.Effect<
      void,
      FleetUnauthorizedError | FleetInvalidOperationError | SqlError.SqlError
    >;
    readonly grants: Effect.Effect<ReadonlyArray<FleetGrant>, SqlError.SqlError>;
    readonly policyCandidates: (
      profile: string,
      key: string,
    ) => Effect.Effect<ReadonlyArray<FleetOperation>, SqlError.SqlError>;
    /** Known fields with concurrent heads; both stay until a user picks one. */
    readonly policyConflicts: Effect.Effect<ReadonlyArray<FleetPolicyConflict>, SqlError.SqlError>;
  }
>()("noli/fleet/FleetJournal") {}

interface OpRow {
  readonly author: string;
  readonly seq: number;
  readonly group_id: string;
  readonly domain: string;
  readonly key: string;
  readonly payload_json: string;
  readonly context_json: string;
  readonly signature: string;
}

// Rows are written only by this journal after validation, so they are trusted on the way out.
const rowOperation = (row: OpRow): FleetOperation => ({
  id: { author: row.author, seq: row.seq },
  group: row.group_id,
  domain: row.domain as FleetDomain,
  key: row.key,
  payload: parseStored(row.payload_json),
  context: parseStored(row.context_json),
  signature: row.signature,
});

const decodeUnsigned = Schema.decodeUnknownExit(FleetUnsignedOperation, {
  onExcessProperty: "error",
});

// Skills has no consumer yet; its operations are refused until one exists.
const validOperation = (
  op: Pick<FleetOperation, "domain" | "key" | "payload">,
  author: string,
): boolean => {
  switch (op.domain) {
    case FLEET_POLICY_DOMAIN:
      return validPolicyOperation(op, author);
    case FLEET_ACCOUNTS_DOMAIN:
      return (
        accountIdOfFleetKey(op.key) !== undefined &&
        Exit.isSuccess(decodeFleetAccountValue(op.payload))
      );
    case FLEET_SECRETS_DOMAIN:
      return fleetSecretValueOf(op, author) !== undefined;
    case FLEET_USAGE_DOMAIN:
      return fleetUsageValueOf(op) !== undefined;
    case FLEET_MEMBERS_DOMAIN:
      return fleetMembersStatementOf(op) !== undefined;
    default:
      return false;
  }
};

const mergeInto = (target: Record<string, number>, author: string, seq: number) => {
  target[author] = Math.max(target[author] ?? 0, seq);
};

const sortedAuthors = (authors: Iterable<string>): ReadonlyArray<string> =>
  [...new Set(authors)].sort();

const make = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const identity = yield* FleetIdentity.FleetIdentity;

  // `fleet.members` has no switch of its own: it goes wherever any domain is shared.
  const hasGrant = (peer: string, domain: FleetDomain) =>
    domain === FLEET_MEMBERS_DOMAIN
      ? sql<{ readonly granted: number }>`
          SELECT EXISTS (
            SELECT 1 FROM domain_grants WHERE peer = ${peer} AND revoked_ms IS NULL
              AND domain IN (SELECT value FROM json_each(${ACTIVE_DOMAINS_JSON}))
          ) AS granted
        `.pipe(Effect.map((rows) => rows[0]?.granted === 1))
      : sql<{ readonly granted: number }>`
          SELECT revoked_ms IS NULL AS granted FROM domain_grants WHERE peer = ${peer} AND domain = ${domain}
        `.pipe(Effect.map((rows) => rows[0]?.granted === 1));

  const memberByAuthor = (authority: FleetAuthority, author: string) => {
    for (const member of authority.members.values()) if (member.author === author) return member;
    return undefined;
  };

  // A pinned machine is decided here alone, so a relayed entry never stands in for a member's.
  const relayedKey = (authority: FleetAuthority, author: string, domain: FleetDomain) => {
    const relayed = authority.relayed?.get(author);
    return relayed !== undefined && relayedIn(relayed, domain) ? relayed.publicKey : undefined;
  };

  // The key an author signs with in `domain`, or undefined when that author is not authorised there.
  const authorKey = Effect.fnUntraced(function* (
    authority: FleetAuthority,
    author: string,
    domain: FleetDomain,
  ) {
    if (author === identity.author) return identity.publicKey;
    const member = memberByAuthor(authority, author);
    if (member !== undefined) {
      return (yield* hasGrant(member.transport, domain)) ? member.publicKey : undefined;
    }
    return relayedKey(authority, author, domain);
  });

  /** This machine, the members it grants `domain` and the machines relayed to it there. */
  const acceptedAuthors = Effect.fnUntraced(function* (
    authority: FleetAuthority,
    domain: FleetDomain,
  ) {
    const authors = [identity.author];
    for (const member of authority.members.values()) {
      if (yield* hasGrant(member.transport, domain)) authors.push(member.author);
    }
    for (const relayed of authority.relayed?.values() ?? []) {
      if (relayedIn(relayed, domain)) authors.push(relayed.author);
    }
    return authors;
  });

  const operation = (id: FleetOpId) =>
    sql<OpRow>`
      SELECT author, seq, group_id, domain, key, payload_json, context_json, signature
      FROM ops WHERE author = ${id.author} AND seq = ${id.seq}
    `.pipe(Effect.map((rows) => (rows[0] === undefined ? undefined : rowOperation(rows[0]))));

  const frontier = (domain: FleetDomain) =>
    sql<{ readonly author: string; readonly max_seq: number }>`
      SELECT author, max_seq FROM heads WHERE domain = ${domain}
    `.pipe(Effect.map((rows) => Object.fromEntries(rows.map((row) => [row.author, row.max_seq]))));

  const prior = (domain: FleetDomain, author: string, group: string) =>
    sql<{ readonly seq: number }>`
      SELECT COALESCE(MAX(seq), 0) AS seq FROM ops
      WHERE domain = ${domain} AND author = ${author} AND group_id = ${group}
    `.pipe(Effect.map((rows) => rows[0]?.seq ?? 0));

  const contextOf = (author: string, seq: number) =>
    sql<{ readonly context_json: string }>`
      SELECT context_json FROM ops WHERE author = ${author} AND seq = ${seq}
    `.pipe(
      Effect.map((rows): FleetFrontier =>
        rows[0] === undefined ? {} : parseStored(rows[0].context_json),
      ),
    );

  const transports = (authority: FleetAuthority) => canonicalJson([...authority.members.keys()]);

  const signingPausedQuery = (authority: FleetAuthority) =>
    authority.members.size === 0
      ? Effect.succeed(false)
      : sql<{ readonly paused: number }>`
          WITH members (peer) AS (
            SELECT value FROM json_each(${transports(authority)}) m
            WHERE NOT EXISTS (SELECT 1 FROM domain_grants g WHERE g.peer = m.value)
              OR EXISTS (SELECT 1 FROM domain_grants g WHERE g.peer = m.value AND g.revoked_ms IS NULL)
          )
          SELECT (
            NOT EXISTS (SELECT 1 FROM heads WHERE author = ${identity.author})
            AND EXISTS (SELECT 1 FROM members)
            AND NOT EXISTS (SELECT 1 FROM peer_domains d JOIN members m ON m.peer = d.peer)
            AND NOT EXISTS (SELECT 1 FROM peer_frontier f JOIN members m ON m.peer = f.peer)
          ) OR EXISTS (
            SELECT 1 FROM peer_frontier f
            JOIN members m ON m.peer = f.peer
            JOIN peer_domains d ON d.peer = f.peer AND d.domain = f.domain
            WHERE f.author = ${identity.author}
              AND f.max_seq > COALESCE(
                (SELECT h.max_seq FROM heads h WHERE h.domain = f.domain AND h.author = ${identity.author}),
                0
              )
          ) AS paused
        `.pipe(Effect.map((rows) => rows[0]?.paused === 1));

  const defaultsMissing = (authority: FleetAuthority) =>
    authority.members.size === 0
      ? Effect.succeed(false)
      : sql<{ readonly missing: number }>`
          SELECT EXISTS (
            SELECT 1 FROM json_each(${transports(authority)}) m, json_each(${DEFAULT_GRANTED_DOMAINS_JSON}) d
            WHERE NOT EXISTS (SELECT 1 FROM domain_grants g WHERE g.peer = m.value AND g.domain = d.value)
          ) AS missing
        `.pipe(Effect.map((rows) => rows[0]?.missing === 1));

  // INSERT OR IGNORE keeps a revocation across restarts and membership changes. A transport new
  // to a machine already reached another way takes that machine's decisions before any default.
  const offerDefaults = Effect.fnUntraced(function* (authority: FleetAuthority, nowMs: number) {
    if (!(yield* defaultsMissing(authority))) return;
    const withRows = new Set(
      (yield* sql<{ readonly peer: string }>`
        SELECT DISTINCT peer FROM domain_grants
        WHERE peer IN (SELECT value FROM json_each(${transports(authority)}))
      `).map((row) => row.peer),
    );
    for (const member of authority.members.values()) {
      if (withRows.has(member.transport)) continue;
      const sibling = fleetMachineTransports(member.transport).find(
        (transport) =>
          transport !== member.transport &&
          withRows.has(transport) &&
          authority.members.get(transport)?.author === member.author,
      );
      if (sibling === undefined) continue;
      yield* sql`
        INSERT OR IGNORE INTO domain_grants (peer, domain, granted_ms, revoked_ms)
        SELECT ${member.transport}, domain, granted_ms, revoked_ms FROM domain_grants
        WHERE peer = ${sibling}
      `;
    }
    yield* sql`
      INSERT OR IGNORE INTO domain_grants (peer, domain, granted_ms, revoked_ms)
      SELECT m.value, d.value, ${nowMs}, NULL
      FROM json_each(${transports(authority)}) m, json_each(${DEFAULT_GRANTED_DOMAINS_JSON}) d
    `;
  });

  // Context observes only foreign operations already applied here, plus this author's own chain.
  const appendContext = Effect.fnUntraced(function* (
    authority: FleetAuthority,
    domain: FleetDomain,
  ) {
    const context: Record<string, number> = {};
    const latest = yield* sql<{
      readonly author: string;
      readonly seq: number;
      readonly context_json: string;
    }>`
      SELECT o.author, o.seq, o.context_json FROM ops o
      JOIN (SELECT author, MAX(seq) AS seq FROM applied WHERE domain = ${domain} GROUP BY author) a
        ON a.author = o.author AND a.seq = o.seq
      WHERE o.domain = ${domain} AND o.group_id = ${authority.group}
    `;
    for (const row of latest) {
      if ((yield* authorKey(authority, row.author, domain)) === undefined) continue;
      const observed: FleetFrontier = parseStored(row.context_json);
      for (const [author, seq] of Object.entries(observed)) mergeInto(context, author, seq);
      mergeInto(context, row.author, row.seq);
    }
    const own = yield* prior(domain, identity.author, authority.group);
    if (own !== 0) {
      for (const [author, seq] of Object.entries(yield* contextOf(identity.author, own))) {
        mergeInto(context, author, seq);
      }
      context[identity.author] = own;
    }
    return context;
  });

  const insert = (op: FleetOperation, nowMs: number) =>
    sql`
      INSERT INTO ops (author, seq, group_id, domain, key, payload_json, context_json, signature, received_ms)
      VALUES (${op.id.author}, ${op.id.seq}, ${op.group}, ${op.domain}, ${op.key},
        ${canonicalJson(op.payload)}, ${canonicalJson(op.context)}, ${op.signature}, ${nowMs})
    `;

  const insertReceipt = (op: FleetOperation) =>
    sql`INSERT INTO applied (domain, author, seq) VALUES (${op.domain}, ${op.id.author}, ${op.id.seq})`;

  // `fleet.usage` is append-only per key: another payload under an author's key is equivocation.
  const keyEquivocates = (domain: FleetDomain, author: string, key: string, payload: unknown) =>
    domain !== FLEET_USAGE_DOMAIN
      ? Effect.succeed(false)
      : sql<{ readonly payload_json: string }>`
          SELECT payload_json FROM ops WHERE domain = 'fleet.usage' AND author = ${author} AND key = ${key}
        `.pipe(
          Effect.map((rows) => {
            const encoded = canonicalJson(payload);
            return rows.some((row) => row.payload_json !== encoded);
          }),
        );

  const policyCandidatesQuery = (profile: string, key: string) =>
    sql<OpRow>`
      SELECT o.author, o.seq, o.group_id, o.domain, o.key, o.payload_json, o.context_json, o.signature
      FROM ops o JOIN policy_heads h ON h.author = o.author AND h.seq = o.seq
      WHERE h.profile = ${profile} AND h.key = ${key}
      ORDER BY o.author, o.seq
    `.pipe(Effect.map((rows) => rows.map(rowOperation)));

  // Concurrent heads stay; a late predecessor never resurrects after its successor applied.
  const projectBuiltin = Effect.fnUntraced(function* (op: FleetOperation) {
    // Account, secret and usage rows are their consumers' projections.
    if (
      op.domain === FLEET_ACCOUNTS_DOMAIN ||
      op.domain === FLEET_SECRETS_DOMAIN ||
      op.domain === FLEET_USAGE_DOMAIN ||
      op.domain === FLEET_MEMBERS_DOMAIN
    ) {
      return;
    }
    if (op.domain !== FLEET_POLICY_DOMAIN) return yield* new FleetInvalidOperationError();
    const value = decodeFleetPolicyValue(op.payload);
    if (Exit.isFailure(value)) return yield* new FleetInvalidOperationError();
    const { profile } = value.value;
    const heads = yield* policyCandidatesQuery(profile, op.key);
    if (heads.some((head) => (head.context[op.id.author] ?? 0) >= op.id.seq)) return;
    for (const head of heads) {
      if ((op.context[head.id.author] ?? 0) >= head.id.seq) {
        yield* sql`
          DELETE FROM policy_heads WHERE profile = ${profile} AND key = ${op.key}
            AND author = ${head.id.author} AND seq = ${head.id.seq}
        `;
      }
    }
    yield* sql`
      INSERT INTO policy_heads (profile, key, author, seq) VALUES (${profile}, ${op.key}, ${op.id.author}, ${op.id.seq})
    `;
  });

  const append: FleetJournal["Service"]["append"] = Effect.fn("FleetJournal.append")(function* <E>({
    authority,
    domain,
    key,
    payload,
    project,
  }: {
    readonly authority: FleetAuthority;
    readonly domain: FleetDomain;
    readonly key: string;
    readonly payload: FleetUnsignedOperationType["payload"];
    readonly project?: FleetProjection<E>;
  }) {
    // Unknown fields are forwarded for newer machines, never authored here.
    const fieldClass = domain === FLEET_POLICY_DOMAIN ? policyFieldClass(key) : undefined;
    if (
      !FLEET_REPLICATED_DOMAINS.includes(domain) ||
      (domain === FLEET_POLICY_DOMAIN &&
        (fieldClass === "unknown" || fieldClass === "local_only")) ||
      !validOperation({ domain, key, payload }, identity.author)
    ) {
      return yield* new FleetInvalidOperationError();
    }
    const nowMs = yield* Clock.currentTimeMillis;
    return yield* sql.withTransaction(
      Effect.gen(function* () {
        if (yield* signingPausedQuery(authority)) return yield* new FleetRecoveringError();
        yield* offerDefaults(authority, nowMs);
        const [latest] = yield* sql<{ readonly seq: number }>`
          SELECT COALESCE(MAX(max_seq), 0) AS seq FROM heads WHERE author = ${identity.author}
        `;
        const unsigned = decodeUnsigned({
          id: { author: identity.author, seq: (latest?.seq ?? 0) + 1 },
          group: authority.group,
          domain,
          key,
          payload,
          context: yield* appendContext(authority, domain),
        });
        if (Exit.isFailure(unsigned)) return yield* new FleetInvalidOperationError();
        const op = yield* identity.sign(unsigned.value);
        if (fleetEncodedLength(op) + 2 > FLEET_MAX_PAGE_BYTES)
          return yield* new FleetPageTooLargeError();
        if (yield* keyEquivocates(domain, op.id.author, key, payload)) {
          return yield* new FleetEquivocationError({ author: op.id.author, seq: op.id.seq });
        }
        yield* insert(op, nowMs);
        yield* projectBuiltin(op);
        if (project !== undefined) yield* project(op);
        yield* insertReceipt(op);
        return op;
      }),
    );
  });

  const peerAuthorsQuery = (peer: string) =>
    sql<{ readonly domain: FleetDomain; readonly authors_json: string }>`
      SELECT domain, authors_json FROM peer_domains WHERE peer = ${peer}
    `.pipe(
      Effect.map((rows): FleetDomainAuthors =>
        Object.fromEntries(rows.map((row) => [row.domain, parseStored(row.authors_json)])),
      ),
    );

  const peerFrontierQuery = (peer: string) =>
    sql<{
      readonly domain: FleetDomain;
      readonly author: string | null;
      readonly max_seq: number | null;
    }>`
      SELECT d.domain, f.author, f.max_seq FROM peer_domains d
      LEFT JOIN peer_frontier f ON f.peer = d.peer AND f.domain = d.domain
      WHERE d.peer = ${peer}
    `.pipe(
      Effect.map((rows) => {
        const result: Partial<Record<FleetDomain, Record<string, number>>> = {};
        for (const row of rows) {
          const domain = (result[row.domain] ??= {});
          if (row.author !== null && row.max_seq !== null) domain[row.author] = row.max_seq;
        }
        return result as FleetDomainFrontiers;
      }),
    );

  // Exact, not only higher: a receipt that falls (a lost journal) must be stored too.
  const receiptChangesNeeded = Effect.fnUntraced(function* (peer: string, envelope: FleetEnvelope) {
    const offered: Record<string, ReadonlyArray<string>> = {};
    for (const [domain, authors] of Object.entries(envelope.authors) as Array<
      [FleetDomain, ReadonlyArray<string>]
    >) {
      if (yield* hasGrant(peer, domain)) offered[domain] = sortedAuthors(authors);
    }
    const stored = yield* peerAuthorsQuery(peer);
    if (canonicalJson(stored) !== canonicalJson(offered)) return true;
    const held = yield* peerFrontierQuery(peer);
    return Object.keys(offered).some(
      (domain) =>
        canonicalJson(held[domain as FleetDomain] ?? null) !==
        canonicalJson(envelope.frontier[domain as FleetDomain] ?? null),
    );
  });

  const checkSender = (authority: FleetAuthority, peer: string, envelope: FleetEnvelope) => {
    const member = authority.members.get(peer);
    return member === undefined ||
      envelope.group !== authority.group ||
      envelope.sender !== member.author
      ? Effect.fail(new FleetUnauthorizedError())
      : Effect.void;
  };

  const receiveNeeded: FleetJournal["Service"]["receiveNeeded"] = Effect.fn(
    "FleetJournal.receiveNeeded",
  )(function* ({ authority, peer, envelope }) {
    yield* checkSender(authority, peer, envelope);
    if (envelope.operations.length > 0) return true;
    return yield* NodeSqliteClient.readOnly(
      Effect.gen(function* () {
        return (yield* defaultsMissing(authority)) || (yield* receiptChangesNeeded(peer, envelope));
      }),
    );
  });

  // Members echo this machine's own operations only to a journal that is behind them; they carry
  // its own signature and chain, so it takes them back. Foreign context entries are observations,
  // never demands; only the author's own gap-free chain is enforced.
  const validateContext = Effect.fnUntraced(function* (op: FleetOperation) {
    const previous = yield* prior(op.domain, op.id.author, op.group);
    if (previous >= op.id.seq || (op.context[op.id.author] ?? 0) !== previous) {
      return yield* new FleetMissingContextError();
    }
    if (previous !== 0) {
      const observed = yield* contextOf(op.id.author, previous);
      if (Object.entries(observed).some(([author, seq]) => (op.context[author] ?? 0) < seq)) {
        return yield* new FleetInvalidOperationError();
      }
    }
  });

  const receive: FleetJournal["Service"]["receive"] = Effect.fn("FleetJournal.receive")(function* ({
    authority,
    peer,
    envelope,
  }) {
    yield* checkSender(authority, peer, envelope);
    if (
      envelope.operations.length === 0 &&
      !(yield* receiveNeeded({ authority, peer, envelope }))
    ) {
      return 0;
    }
    // Keys follow from authors, so signatures are checked before the writer is taken.
    const signed = yield* Effect.forEach(
      envelope.operations,
      (op) => {
        const key =
          op.id.author === identity.author
            ? identity.publicKey
            : (memberByAuthor(authority, op.id.author)?.publicKey ??
              authority.relayed?.get(op.id.author)?.publicKey);
        return key === undefined ? Effect.undefined : verifyFleetOperation(key, op);
      },
      { concurrency: VERIFY_CONCURRENCY },
    );
    const nowMs = yield* Clock.currentTimeMillis;
    return yield* sql.withTransaction(
      Effect.gen(function* () {
        yield* offerDefaults(authority, nowMs);
        let inserted = 0;
        for (const [index, op] of envelope.operations.entries()) {
          // A domain this machine withholds from the peer is skipped, not refused: the answer
          // drops the domain from the peer's receipts, so it stops sending.
          if (!(yield* hasGrant(peer, op.domain))) continue;
          if (!validOperation(op, op.id.author)) return yield* new FleetInvalidOperationError();
          const key = yield* authorKey(authority, op.id.author, op.domain);
          if (key === undefined) {
            // Kept apart: never applied or forwarded, and it does not advance receipts.
            yield* sql`
              INSERT OR IGNORE INTO rejected (peer, domain, author, seq, received_ms)
              VALUES (${peer}, ${op.domain}, ${op.id.author}, ${op.id.seq}, ${nowMs})
            `;
            continue;
          }
          if (op.group !== authority.group) return yield* new FleetUnauthorizedError();
          if (signed[index] !== true) return yield* new FleetSignatureError();
          const existing = yield* operation(op.id);
          if (existing !== undefined) {
            if (canonicalJson(existing) !== canonicalJson(op)) {
              return yield* new FleetEquivocationError({ author: op.id.author, seq: op.id.seq });
            }
            continue;
          }
          yield* validateContext(op);
          if (yield* keyEquivocates(op.domain, op.id.author, op.key, op.payload)) {
            return yield* new FleetEquivocationError({ author: op.id.author, seq: op.id.seq });
          }
          yield* insert(op, nowMs);
          inserted += 1;
        }
        // A peer's receipt is what it holds now, down as well as up, so a lost journal pages from zero.
        const offered: Array<string> = [];
        for (const [domain, frontier] of Object.entries(envelope.frontier) as Array<
          [FleetDomain, FleetFrontier]
        >) {
          if (!(yield* hasGrant(peer, domain))) continue;
          offered.push(domain);
          const authors = canonicalJson(sortedAuthors(envelope.authors[domain] ?? []));
          yield* sql`
            INSERT INTO peer_domains (peer, domain, authors_json) VALUES (${peer}, ${domain}, ${authors})
            ON CONFLICT (peer, domain) DO UPDATE SET authors_json = excluded.authors_json
            WHERE authors_json <> excluded.authors_json
          `;
          yield* sql`
            DELETE FROM peer_frontier WHERE peer = ${peer} AND domain = ${domain}
              AND author NOT IN (SELECT value FROM json_each(${canonicalJson(Object.keys(frontier))}))
          `;
          for (const [author, seq] of Object.entries(frontier)) {
            yield* sql`
              INSERT INTO peer_frontier (peer, domain, author, max_seq) VALUES (${peer}, ${domain}, ${author}, ${seq})
              ON CONFLICT (peer, domain, author) DO UPDATE SET max_seq = excluded.max_seq
              WHERE excluded.max_seq <> max_seq
            `;
          }
        }
        yield* sql`
          DELETE FROM peer_domains WHERE peer = ${peer}
            AND domain NOT IN (SELECT value FROM json_each(${canonicalJson(offered)}))
        `;
        return inserted;
      }),
    );
  });

  const applyOne = Effect.fnUntraced(function* <E>(
    authority: FleetAuthority,
    id: FleetOpId,
    project: FleetProjection<E> | undefined,
  ) {
    const op = yield* operation(id);
    if (op === undefined) return yield* new FleetInvalidOperationError();
    if (op.group !== authority.group) return yield* new FleetUnauthorizedError();
    // Signatures were verified on receipt, and an author's key is fixed by its id.
    if ((yield* authorKey(authority, id.author, op.domain)) === undefined) {
      return yield* new FleetUnauthorizedError();
    }
    const [done] = yield* sql<{ readonly applied: number }>`
      SELECT EXISTS (
        SELECT 1 FROM applied WHERE domain = ${op.domain} AND author = ${id.author} AND seq = ${id.seq}
      ) AS applied
    `;
    if (done?.applied === 1) return false;
    yield* projectBuiltin(op);
    if (project !== undefined) yield* project(op);
    yield* insertReceipt(op);
    return true;
  });

  const apply: FleetJournal["Service"]["apply"] = Effect.fn("FleetJournal.apply")(function* <E>({
    authority,
    id,
    project,
  }: {
    readonly authority: FleetAuthority;
    readonly id: FleetOpId;
    readonly project?: FleetProjection<E>;
  }) {
    return yield* sql.withTransaction(applyOne(authority, id, project));
  });

  const readyQuery = Effect.fnUntraced(function* ({
    authority,
    domain,
    limit,
    after,
  }: {
    readonly authority: FleetAuthority;
    readonly domain: FleetDomain;
    readonly limit: number;
    readonly after?: FleetOpId;
  }) {
    const authors = yield* acceptedAuthors(authority, domain);
    const rows = yield* sql<{ readonly author: string; readonly seq: number }>`
      SELECT p.author, p.seq FROM pending p JOIN ops o ON o.rowid = p.op_rowid
      WHERE p.domain = ${domain} AND o.group_id = ${authority.group}
        AND p.author IN (SELECT value FROM json_each(${canonicalJson(authors)}))
        AND p.op_rowid > COALESCE(
          (SELECT rowid FROM ops WHERE author = ${after?.author ?? null} AND seq = ${after?.seq ?? null}),
          0
        )
      ORDER BY p.op_rowid LIMIT ${Math.min(limit, FLEET_MAX_PAGE_OPS)}
    `;
    return rows.map((row): FleetOpId => ({ author: row.author, seq: row.seq }));
  });

  const ready: FleetJournal["Service"]["ready"] = (input) =>
    NodeSqliteClient.readOnly(readyQuery(input)).pipe(Effect.withSpan("FleetJournal.ready"));

  const applyReady: FleetJournal["Service"]["applyReady"] = Effect.fn("FleetJournal.applyReady")(
    function* <E>({
      authority,
      domain,
      limit,
      project,
    }: {
      readonly authority: FleetAuthority;
      readonly domain: FleetDomain;
      readonly limit: number;
      readonly project?: FleetProjection<E>;
    }) {
      const ids = yield* readyQuery({ authority, domain, limit });
      if (ids.length === 0) return 0;
      const outcome = yield* sql.withTransaction(
        Effect.gen(function* () {
          let count = 0;
          for (const id of ids) {
            // A nested transaction is a savepoint: a failure rolls back this operation only.
            const result = yield* Effect.result(
              sql.withTransaction(applyOne(authority, id, project)),
            );
            if (Result.isFailure(result)) return { count, failure: Option.some(result.failure) };
            if (result.success) count += 1;
          }
          return { count, failure: Option.none() };
        }),
      );
      return Option.isSome(outcome.failure)
        ? yield* Effect.fail(outcome.failure.value)
        : outcome.count;
    },
  );

  const page: FleetJournal["Service"]["page"] = Effect.fn("FleetJournal.page")(function* ({
    authority,
    peer,
    known,
    accepted,
  }) {
    if (!authority.members.has(peer)) return yield* new FleetUnauthorizedError();
    return yield* NodeSqliteClient.readOnly(
      Effect.gen(function* () {
        const offeredFrontier: Partial<Record<FleetDomain, FleetFrontier>> = {};
        const authors: Partial<Record<FleetDomain, ReadonlyArray<string>>> = {};
        const operations: Array<FleetOperation> = [];
        let more = false;
        for (const domain of FLEET_REPLICATED_DOMAINS) {
          if (!(yield* hasGrant(peer, domain))) continue;
          const offered = yield* acceptedAuthors(authority, domain);
          if (offered.length > FLEET_MAX_AUTHORS) return yield* new FleetPageTooLargeError();
          authors[domain] = sortedAuthors(offered);
          offeredFrontier[domain] = yield* frontier(domain);
          // A domain the receiver did not offer is not an empty history to fill unsolicited.
          const knownDomain = known[domain];
          if (knownDomain === undefined) continue;
          const delivered: Record<string, number> = { ...knownDomain };
          const rowids: Array<number> = [];
          for (const author of accepted[domain] ?? []) {
            if ((yield* authorKey(authority, author, domain)) === undefined) continue;
            const rows = yield* sql<{ readonly id: number }>`
              SELECT rowid AS id FROM ops INDEXED BY ops_domain
              WHERE domain = ${domain} AND author = ${author} AND seq > ${delivered[author] ?? 0}
                AND group_id = ${authority.group}
              ORDER BY seq LIMIT ${FLEET_MAX_PAGE_OPS + 1}
            `;
            for (const row of rows) rowids.push(row.id);
          }
          rowids.sort((a, b) => a - b);
          let count = 0;
          let bytes = 2;
          for (const rowid of rowids) {
            if (count === FLEET_MAX_PAGE_OPS) {
              more = true;
              break;
            }
            const [row] = yield* sql<OpRow>`
              SELECT author, seq, group_id, domain, key, payload_json, context_json, signature
              FROM ops WHERE rowid = ${rowid}
            `;
            if (row === undefined) continue;
            const op = rowOperation(row);
            if ((op.context[op.id.author] ?? 0) > (delivered[op.id.author] ?? 0)) {
              return yield* new FleetMissingContextError();
            }
            const next = bytes + fleetEncodedLength(op) + (count > 0 ? 1 : 0);
            if (next > FLEET_MAX_PAGE_BYTES) {
              more = true;
              break;
            }
            bytes = next;
            count += 1;
            delivered[op.id.author] = op.id.seq;
            operations.push(op);
          }
        }
        return {
          protocol: FLEET_PROTOCOL,
          group: authority.group,
          sender: identity.author,
          frontier: offeredFrontier,
          authors,
          operations,
          more,
        } satisfies FleetEnvelope;
      }),
    );
  });

  const frontiers: FleetJournal["Service"]["frontiers"] = NodeSqliteClient.readOnly(
    Effect.gen(function* () {
      const result: Partial<Record<FleetDomain, FleetFrontier>> = {};
      for (const domain of FLEET_REPLICATED_DOMAINS) result[domain] = yield* frontier(domain);
      return result;
    }),
  ).pipe(Effect.withSpan("FleetJournal.frontiers"));

  const setGrant: FleetJournal["Service"]["setGrant"] = Effect.fn("FleetJournal.setGrant")(
    function* ({ authority, peer, domain, granted }) {
      const member = authority.members.get(peer);
      if (member === undefined) return yield* new FleetUnauthorizedError();
      if (!FLEET_ACTIVE_DOMAINS.includes(domain)) return yield* new FleetInvalidOperationError();
      const nowMs = yield* Clock.currentTimeMillis;
      const revokedMs = granted ? null : nowMs;
      // One decision per machine: every transport of it follows, connected or not yet, so a
      // direction paired later cannot bring back a category turned off. Only a transport pinned
      // to a different key is another identity and keeps its own rows.
      const memberKey = Buffer.from(member.publicKey.bytes).toString("base64");
      const siblings = fleetMachineTransports(peer);
      // The key check and the writes are one transaction, so a pin or approval in between
      // cannot change which transports belong to this machine.
      yield* sql.withTransaction(
        Effect.gen(function* () {
          const otherKeys = new Set(
            (yield* sql<{ readonly transport: string }>`
              SELECT transport FROM peers
              WHERE transport IN ${sql.in(siblings)} AND public_key <> ${memberKey}
            `).map((row) => row.transport),
          );
          for (const transport of siblings) {
            if (transport !== peer && otherKeys.has(transport)) continue;
            yield* sql`
              INSERT INTO domain_grants (peer, domain, granted_ms, revoked_ms)
              VALUES (${transport}, ${domain}, ${nowMs}, ${revokedMs})
              ON CONFLICT (peer, domain) DO UPDATE SET
                granted_ms = CASE WHEN excluded.revoked_ms IS NULL THEN excluded.granted_ms ELSE granted_ms END,
                revoked_ms = excluded.revoked_ms
              WHERE (revoked_ms IS NULL) <> (excluded.revoked_ms IS NULL)
            `;
          }
        }),
      );
    },
  );

  const grants: FleetJournal["Service"]["grants"] = NodeSqliteClient.readOnly(
    sql<{ readonly peer: string; readonly domain: FleetDomain; readonly granted: number }>`
      SELECT peer, domain, revoked_ms IS NULL AS granted FROM domain_grants ORDER BY peer, domain
    `,
  ).pipe(
    Effect.map((rows) =>
      rows.map((row) => ({ peer: row.peer, domain: row.domain, granted: row.granted === 1 })),
    ),
    Effect.withSpan("FleetJournal.grants"),
  );

  const policyConflicts: FleetJournal["Service"]["policyConflicts"] = NodeSqliteClient.readOnly(
    Effect.gen(function* () {
      const keys = yield* sql<{ readonly profile: string; readonly key: string }>`
        SELECT profile, key FROM policy_heads GROUP BY profile, key HAVING COUNT(*) > 1 ORDER BY profile, key
      `;
      const conflicts: Array<FleetPolicyConflict> = [];
      for (const { profile, key } of keys) {
        // A newer machine's field is not this version's to show or resolve.
        if (policyFieldClass(key) === "unknown") continue;
        conflicts.push({
          profile,
          field: key,
          candidates: yield* policyCandidatesQuery(profile, key),
        });
      }
      return conflicts;
    }),
  ).pipe(Effect.withSpan("FleetJournal.policyConflicts"));

  return FleetJournal.of({
    append,
    receive,
    receiveNeeded,
    apply,
    applyReady,
    ready,
    page,
    frontiers,
    peerFrontier: Effect.fn("FleetJournal.peerFrontier")((peer: string) =>
      NodeSqliteClient.readOnly(peerFrontierQuery(peer)),
    ),
    peerAuthors: Effect.fn("FleetJournal.peerAuthors")((peer: string) =>
      NodeSqliteClient.readOnly(peerAuthorsQuery(peer)),
    ),
    signingPaused: Effect.fn("FleetJournal.signingPaused")((authority: FleetAuthority) =>
      NodeSqliteClient.readOnly(signingPausedQuery(authority)),
    ),
    setGrant,
    grants,
    policyCandidates: Effect.fn("FleetJournal.policyCandidates")((profile: string, key: string) =>
      NodeSqliteClient.readOnly(policyCandidatesQuery(profile, key)),
    ),
    policyConflicts,
  });
});

export const layer = Layer.effect(FleetJournal, make);
