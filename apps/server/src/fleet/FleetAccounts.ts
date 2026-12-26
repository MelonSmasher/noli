/**
 * `fleet.accounts`: shared account fields, never credentials, state or credential generation.
 * An operation drops the heads its context covers, as policy heads do; heads left concurrent
 * resolve alike everywhere: a withdrawal wins, otherwise the greatest author, then sequence.
 */
import {
  type AccountId,
  FLEET_ACCOUNTS_DOMAIN,
  FLEET_MAX_PAGE_OPS,
  type FleetAccountFields,
  type FleetAccountValue,
  type FleetFrontier,
  type FleetOperation,
  FleetAccountFields as FleetAccountFieldsSchema,
  accountIdOfFleetKey,
  canonicalJson,
  decodeFleetAccountValue,
  fleetAccountKey,
} from "@noli/contracts";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as PubSub from "effect/PubSub";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import type * as SqlError from "effect/sql/SqlError";

import * as FleetDatabase from "./FleetDatabase.ts";
import * as FleetIdentity from "./FleetIdentity.ts";
import * as FleetJournal from "./FleetJournal.ts";
import * as FleetPolicy from "./FleetPolicy.ts";

/** One account as the fleet resolves it on this machine. */
export interface FleetSharedAccount {
  readonly accountId: AccountId;
  /** The author that first published it; the refresh lease falls back to it. */
  readonly origin: string;
  readonly fields: FleetAccountFields | undefined;
  /** The one author that keeps a withdrawn account; every other machine drops it. */
  readonly withdrawnBy: string | undefined;
  /** Removed for good: no later edit brings it back. */
  readonly tombstone: boolean;
}

/** An endpoint account offered to a fleet where some member predates endpoint accounts. */
export class FleetAccountsOutdatedError extends Schema.TaggedError<FleetAccountsOutdatedError>()(
  "FleetAccountsOutdatedError",
  { accountId: Schema.String },
) {
  override get message(): string {
    return "A paired machine needs updating before this account can be shared.";
  }
}

export class FleetAccounts extends Context.Service<
  FleetAccounts,
  {
    /** This machine's fleet author. */
    readonly author: string;
    readonly snapshot: Effect.Effect<ReadonlyMap<AccountId, FleetSharedAccount>>;
    /** Fires after the snapshot changed. */
    readonly changes: Stream.Stream<void>;
    /** Whether every member that takes `fleet.accounts` reads an account's endpoint. */
    readonly endpointsShared: Effect.Effect<boolean, SqlError.SqlError>;
    /** Shares the account's fields, or shares it again after this machine withdrew it. */
    readonly publish: (
      accountId: AccountId,
      fields: FleetAccountFields,
    ) => Effect.Effect<void, FleetJournal.JournalError | FleetAccountsOutdatedError>;
    /** `retainLocal` keeps the account on this machine only; without it the removal is permanent. */
    readonly withdraw: (
      accountId: AccountId,
      retainLocal: boolean,
    ) => Effect.Effect<void, FleetJournal.JournalError>;
    /** Applies received operations, republishes solo ones once paired, and publishes changes. */
    readonly applyReceived: Effect.Effect<number, FleetJournal.JournalError>;
  }
>()("noli/fleet/FleetAccounts") {}

interface HeadRow {
  readonly author: string;
  readonly seq: number;
  readonly group_id: string;
  readonly payload_json: string;
  readonly context_json: string;
}

interface SnapshotRow {
  readonly account_id: string;
  readonly origin: string;
  readonly fields_json: string | null;
  readonly withdrawn_by: string | null;
  readonly tombstone: number;
}

// Rows are written only by the journal and this projection after validation.
const parseStored = <A>(text: string): A => JSON.parse(text);
const decodeFields = Schema.decodeUnknownExit(Schema.fromJsonString(FleetAccountFieldsSchema));

const valueOf = (payload: unknown): FleetAccountValue | undefined => {
  const value = decodeFleetAccountValue(payload);
  return Exit.isSuccess(value) ? value.value : undefined;
};

const greater = (a: HeadRow, b: HeadRow) =>
  a.author === b.author ? a.seq > b.seq : a.author > b.author;

const make = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const journal = yield* FleetJournal.FleetJournal;
  const identity = yield* FleetIdentity.FleetIdentity;
  const policy = yield* FleetPolicy.FleetPolicy;
  const solo = `solo.${identity.author}`;
  const lock = yield* Semaphore.make(1);

  const loadSnapshot = NodeSqliteClient.readOnly(
    sql<SnapshotRow>`
      SELECT account_id, origin, fields_json, withdrawn_by, tombstone FROM account_snapshot
    `,
  ).pipe(
    Effect.map((rows) => {
      const result = new Map<AccountId, FleetSharedAccount>();
      for (const row of rows) {
        const accountId = accountIdOfFleetKey(fleetAccountKey(row.account_id as AccountId));
        if (accountId === undefined) continue;
        const fields = row.fields_json === null ? undefined : decodeFields(row.fields_json);
        result.set(accountId, {
          accountId,
          origin: row.origin,
          fields: fields !== undefined && Exit.isSuccess(fields) ? fields.value : undefined,
          withdrawnBy: row.withdrawn_by ?? undefined,
          tombstone: row.tombstone === 1,
        });
      }
      return result as ReadonlyMap<AccountId, FleetSharedAccount>;
    }),
  );

  const snapshotRef = yield* Ref.make(yield* loadSnapshot);
  const changes = yield* PubSub.unbounded<void>();
  const refresh = Effect.gen(function* () {
    yield* Ref.set(snapshotRef, yield* loadSnapshot);
    yield* PubSub.publish(changes, undefined);
  });

  const headsOf = (accountId: string) =>
    sql<HeadRow>`
      SELECT o.author, o.seq, o.group_id, o.payload_json, o.context_json
      FROM account_heads h JOIN ops o ON o.author = h.author AND o.seq = h.seq
      WHERE h.account_id = ${accountId}
    `;

  const snapshotRow = (accountId: string) =>
    sql<SnapshotRow>`
      SELECT account_id, origin, fields_json, withdrawn_by, tombstone FROM account_snapshot
      WHERE account_id = ${accountId}
    `.pipe(Effect.map((rows) => rows[0]));

  // Runs inside the transaction that records the operation's receipt.
  const resolve = Effect.fnUntraced(function* (
    accountId: string,
    previous: SnapshotRow | undefined,
  ) {
    const heads = yield* headsOf(accountId);
    const decoded = heads.flatMap((head) => {
      const value = valueOf(parseStored(head.payload_json));
      return value === undefined ? [] : [{ head, value }];
    });
    const withdrawals = decoded.filter(({ value }) => value.op === "withdraw");
    const pool = withdrawals.length > 0 ? withdrawals : decoded;
    const winner = pool.reduce<(typeof pool)[number] | undefined>(
      (best, candidate) =>
        best === undefined || greater(candidate.head, best.head) ? candidate : best,
      undefined,
    );
    if (winner === undefined) return;
    const firstUpsert = decoded.find(({ value }) => value.op === "upsert")?.value;
    const origin =
      previous?.origin ??
      (firstUpsert?.op === "upsert" ? firstUpsert.origin : undefined) ??
      winner.head.author;
    const fieldsJson =
      winner.value.op === "upsert"
        ? canonicalJson(winner.value.account)
        : (previous?.fields_json ?? null);
    const withdrawnBy = winner.value.op === "withdraw" ? winner.head.author : null;
    yield* sql`
      INSERT INTO account_snapshot (account_id, origin, fields_json, withdrawn_by, tombstone)
      VALUES (${accountId}, ${origin}, ${fieldsJson}, ${withdrawnBy}, 0)
      ON CONFLICT (account_id) DO UPDATE SET
        fields_json = excluded.fields_json, withdrawn_by = excluded.withdrawn_by
      WHERE fields_json IS NOT excluded.fields_json OR withdrawn_by IS NOT excluded.withdrawn_by
    `;
  });

  const project: FleetJournal.FleetProjection<SqlError.SqlError> = Effect.fnUntraced(function* (
    op: FleetOperation,
  ) {
    const accountId = accountIdOfFleetKey(op.key);
    const value = valueOf(op.payload);
    if (accountId === undefined || value === undefined) return;
    const previous = yield* snapshotRow(accountId);
    if (previous?.tombstone === 1) return;
    if (value.op === "withdraw" && !value.retainLocal) {
      yield* sql`DELETE FROM account_heads WHERE account_id = ${accountId}`;
      yield* sql`
          INSERT INTO account_snapshot (account_id, origin, fields_json, withdrawn_by, tombstone)
          VALUES (${accountId}, ${previous?.origin ?? op.id.author}, NULL, NULL, 1)
          ON CONFLICT (account_id) DO UPDATE SET fields_json = NULL, withdrawn_by = NULL, tombstone = 1
        `;
      return;
    }
    const heads = yield* headsOf(accountId);
    if (
      heads.some(
        (head) => (parseStored<FleetFrontier>(head.context_json)[op.id.author] ?? 0) >= op.id.seq,
      )
    ) {
      return;
    }
    const covered = heads.filter((head) => (op.context[head.author] ?? 0) >= head.seq);
    // Only the machine that kept a withdrawn account may share it again.
    const sharesAnothersWithdrawal = covered.some((head) => {
      const headValue = valueOf(parseStored(head.payload_json));
      return headValue?.op === "withdraw" && head.author !== op.id.author;
    });
    if (sharesAnothersWithdrawal && value.op === "upsert") return;
    for (const head of covered) {
      yield* sql`
          DELETE FROM account_heads
          WHERE account_id = ${accountId} AND author = ${head.author} AND seq = ${head.seq}
        `;
    }
    yield* sql`
        INSERT INTO account_heads (account_id, author, seq) VALUES (${accountId}, ${op.id.author}, ${op.id.seq})
      `;
    yield* resolve(accountId, previous);
  });

  const appendLocked = Effect.fnUntraced(function* (
    accountId: AccountId,
    payload: FleetAccountValue,
    replacing: ReadonlyArray<HeadRow> = [],
  ) {
    yield* journal.append({
      authority: yield* policy.authority,
      domain: FLEET_ACCOUNTS_DOMAIN,
      key: fleetAccountKey(accountId),
      payload,
      // A republished solo head is replaced by its copy in the group, in the same transaction.
      project: Effect.fnUntraced(function* (op: FleetOperation) {
        for (const head of replacing) {
          yield* sql`
            DELETE FROM account_heads
            WHERE account_id = ${accountId} AND author = ${head.author} AND seq = ${head.seq}
          `;
        }
        yield* project(op);
      }),
    });
  });

  const endpointsShared = policy.supports("accounts.endpoint", FLEET_ACCOUNTS_DOMAIN);

  /**
   * An endpoint's context windows wait until every member reads them. Once in the group's journal
   * they stay: operations replicate in order, so leaving them out later would clear them for
   * everyone without reaching a member that cannot read them.
   */
  const publishable = Effect.fnUntraced(function* (
    accountId: AccountId,
    fields: FleetAccountFields,
  ) {
    if (
      fields.endpoint?.contextWindows === undefined ||
      (yield* policy.supports("accounts.endpoint.windows", FLEET_ACCOUNTS_DOMAIN))
    ) {
      return fields;
    }
    const { group } = yield* policy.authority;
    const published = (yield* headsOf(accountId)).some((head) => {
      const value = head.group_id === group ? valueOf(parseStored(head.payload_json)) : undefined;
      return value?.op === "upsert" && value.account.endpoint?.contextWindows !== undefined;
    });
    if (published) return fields;
    const { contextWindows: _unread, ...endpoint } = fields.endpoint;
    return { ...fields, endpoint };
  });

  // Solo operations are never offered to peers; once paired, this machine's solo heads are signed
  // again in the group. Restart-safe: a solo head is dropped in the transaction that republishes it.
  const promoteLocked = Effect.fnUntraced(function* () {
    const authority = yield* policy.authority;
    if (authority.group === solo || (yield* journal.signingPaused(authority))) return false;
    const soloHeads = yield* sql<HeadRow & { readonly account_id: string }>`
      SELECT h.account_id, o.author, o.seq, o.group_id, o.payload_json, o.context_json
      FROM account_heads h JOIN ops o ON o.author = h.author AND o.seq = h.seq
      WHERE o.group_id = ${solo} AND o.author = ${identity.author}
      ORDER BY h.account_id
    `;
    // An endpoint account waits in solo until every member reads endpoints.
    let shareEndpoints: boolean | undefined;
    let promoted = false;
    for (const head of soloHeads) {
      const accountId = accountIdOfFleetKey(fleetAccountKey(head.account_id as AccountId));
      const value = valueOf(parseStored(head.payload_json));
      if (accountId === undefined || value === undefined) continue;
      if (value.op === "upsert" && value.account.endpoint !== undefined) {
        shareEndpoints ??= yield* endpointsShared;
        if (!shareEndpoints) continue;
      }
      yield* appendLocked(
        accountId,
        value.op === "upsert"
          ? { ...value, account: yield* publishable(accountId, value.account) }
          : value,
        [head],
      );
      promoted = true;
    }
    return promoted;
  });

  const publish: FleetAccounts["Service"]["publish"] = Effect.fn("FleetAccounts.publish")(
    function* (accountId, shared) {
      yield* lock.withPermits(1)(
        Effect.gen(function* () {
          const current = (yield* Ref.get(snapshotRef)).get(accountId);
          if (current?.tombstone) return;
          if (shared.endpoint !== undefined && !(yield* endpointsShared)) {
            return yield* new FleetAccountsOutdatedError({ accountId });
          }
          const fields = yield* publishable(accountId, shared);
          if (
            current !== undefined &&
            current.withdrawnBy === undefined &&
            current.fields !== undefined &&
            canonicalJson(current.fields) === canonicalJson(fields)
          ) {
            return;
          }
          yield* appendLocked(accountId, {
            op: "upsert",
            origin: current?.origin ?? identity.author,
            account: fields,
          });
          yield* refresh;
        }),
      );
    },
  );

  const withdraw: FleetAccounts["Service"]["withdraw"] = Effect.fn("FleetAccounts.withdraw")(
    function* (accountId, retainLocal) {
      yield* lock.withPermits(1)(
        Effect.gen(function* () {
          const current = (yield* Ref.get(snapshotRef)).get(accountId);
          // Never published, already gone, or already kept here alone.
          if (current === undefined || current.tombstone) return;
          if (retainLocal && current.withdrawnBy === identity.author) return;
          yield* appendLocked(accountId, { op: "withdraw", retainLocal });
          yield* refresh;
        }),
      );
    },
  );

  const applyReceived: FleetAccounts["Service"]["applyReceived"] = lock
    .withPermits(1)(
      Effect.gen(function* () {
        const authority = yield* policy.authority;
        let total = 0;
        while (true) {
          const applied = yield* journal.applyReady({
            authority,
            domain: FLEET_ACCOUNTS_DOMAIN,
            limit: FLEET_MAX_PAGE_OPS,
            project,
          });
          if (applied === 0) break;
          total += applied;
        }
        const promoted = yield* promoteLocked();
        if (total > 0 || promoted) yield* refresh;
        return total;
      }),
    )
    .pipe(Effect.withSpan("FleetAccounts.applyReceived"));

  return FleetAccounts.of({
    author: identity.author,
    snapshot: Ref.get(snapshotRef),
    changes: Stream.fromPubSub(changes),
    endpointsShared,
    publish,
    withdraw,
    applyReceived,
  });
});

export const layer = Layer.effect(FleetAccounts, make);
