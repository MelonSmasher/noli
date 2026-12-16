/**
 * `fleet.usage` (port plan §6.1, after Noli's `replica/usage.rs`): this machine's ledger rows are
 * signed into the journal from an outbox, and other machines' rows are projected into
 * `fleet_usage_rows` in the transaction that records their receipt. Rows travel with their cost
 * pinned; nothing here prices or reprices.
 */
import {
  FLEET_MAX_PAGE_OPS,
  FLEET_USAGE_DOMAIN,
  type FleetOperation,
  type FleetUsageValue,
  fleetUsageKey,
  fleetUsageValueOf,
} from "@noli/contracts";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Context from "effect/Context";
import * as Digest from "effect/crypto/Digest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Semaphore from "effect/Semaphore";
import type * as SqlClient from "effect/sql/SqlClient";
import type * as SqlError from "effect/sql/SqlError";

import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as FleetIdentity from "../fleet/FleetIdentity.ts";
import * as FleetJournal from "../fleet/FleetJournal.ts";
import * as FleetPolicy from "../fleet/FleetPolicy.ts";
import { fleetAuthorOf } from "../fleet/fleetSignature.ts";
import type { UsageLedgerRow } from "./UsageLedger.ts";

export class FleetUsage extends Context.Service<
  FleetUsage,
  {
    /**
     * Signs this machine's waiting ledger rows into `fleet.usage`, a bounded page per commit, and
     * returns how many it signed. Waits while unpaired, recovering, or no member takes usage.
     */
    readonly publishPending: Effect.Effect<number, FleetJournal.JournalError>;
    /** Projects received usage operations whose authors this machine shares usage with. */
    readonly applyReceived: Effect.Effect<number, FleetJournal.JournalError>;
  }
>()("noli/usageLedger/FleetUsage") {}

type OutboxRow = UsageLedgerRow & { readonly outbox_id: number };

type FleetUsageRow = Omit<
  UsageLedgerRow,
  "provider_thread_id" | "turn_ordinal" | "reported_session_cost" | "recorded_at_ms"
>;

const MICROS = 1_000_000;

// Ledger rows are written by the ledger alone, after validation.
const parseModels = (text: string): ReadonlyArray<string> => JSON.parse(text);

/** `fleet.usage` text fields hold at most this many characters, on every version. */
const USAGE_TEXT_MAX = 256;
const USAGE_MODELS_MAX = 32;
const DIGEST_PREFIX = "sha256:";

/**
 * A value that fits `fleet.usage`: unchanged when it fits, otherwise a digest. Ids of turns run by
 * delegated tasks outgrow the limit; the prefix is reserved, so a digest never equals a raw value.
 * Receivers keep it as an opaque id that links to nothing on their machine.
 */
export const fleetUsageText = Effect.fnUntraced(function* (value: string) {
  if (value.length <= USAGE_TEXT_MAX && !value.startsWith(DIGEST_PREFIX)) return value;
  const digest = yield* Digest.Digest;
  return `${DIGEST_PREFIX}${yield* digest.digestHex(Digest.sha256, new TextEncoder().encode(value))}`;
});

const fitText = (value: string | null) =>
  value === null ? Effect.succeed(null) : fleetUsageText(value);

export const usageValueOf = Effect.fnUntraced(function* (row: UsageLedgerRow) {
  const models =
    row.models_json === null
      ? null
      : yield* Effect.forEach(
          parseModels(row.models_json).slice(0, USAGE_MODELS_MAX),
          fleetUsageText,
        );
  return {
    turnId: yield* fleetUsageText(row.turn_id),
    threadId: yield* fleetUsageText(row.thread_id),
    runId: yield* fleetUsageText(row.run_id),
    projectId: yield* fitText(row.project_id),
    accountId: yield* fitText(row.account_id),
    driver: yield* fitText(row.driver),
    providerInstanceId: yield* fleetUsageText(row.provider_instance_id),
    model: yield* fleetUsageText(row.model),
    models,
    status: yield* fleetUsageText(row.status),
    startedAtMs: row.started_at_ms,
    finishedAtMs: row.finished_at_ms,
    tokens: {
      uncachedInput: row.uncached_input_tokens,
      cachedInput: row.cached_input_tokens,
      cacheWrite: row.cache_write_tokens,
      output: row.output_tokens,
      reasoning: row.reasoning_tokens,
    },
    usageStatus: row.usage_status,
    reportedCostMicros: row.reported_cost === null ? null : Math.round(row.reported_cost * MICROS),
    reportedCurrency: yield* fitText(row.reported_currency),
    costMicros: row.cost_micros,
    costPartial: row.cost_partial === 1,
    priceCardId: yield* fitText(row.price_card_id),
    costKind: row.cost_kind,
  } satisfies FleetUsageValue;
});

const usageRowOf = (origin: string, value: FleetUsageValue): FleetUsageRow => ({
  origin_author: origin,
  turn_id: value.turnId,
  thread_id: value.threadId,
  run_id: value.runId,
  project_id: value.projectId,
  account_id: value.accountId,
  driver: value.driver,
  provider_instance_id: value.providerInstanceId,
  model: value.model,
  models_json: value.models === null ? null : JSON.stringify(value.models),
  status: value.status,
  started_at_ms: value.startedAtMs,
  finished_at_ms: value.finishedAtMs,
  uncached_input_tokens: value.tokens.uncachedInput,
  cached_input_tokens: value.tokens.cachedInput,
  cache_write_tokens: value.tokens.cacheWrite,
  output_tokens: value.tokens.output,
  reasoning_tokens: value.tokens.reasoning,
  usage_status: value.usageStatus,
  reported_cost: value.reportedCostMicros === null ? null : value.reportedCostMicros / MICROS,
  reported_currency: value.reportedCurrency,
  cost_micros: value.costMicros,
  cost_partial: value.costPartial ? 1 : 0,
  price_card_id: value.priceCardId,
  cost_kind: value.costKind,
});

/**
 * The authors whose replicated usage this machine shows: pinned peers it shares `fleet.usage`
 * with. Revoking the grant hides that origin's rows and rollups without deleting them.
 */
export const sharedUsageOrigins = (sql: SqlClient.SqlClient) =>
  sql<{ readonly public_key: string }>`
    SELECT DISTINCT p.public_key FROM peers p
    JOIN domain_grants g ON g.peer = p.transport
    WHERE g.domain = 'fleet.usage' AND g.revoked_ms IS NULL
  `.pipe(
    Effect.map((rows) => rows.map((row) => fleetAuthorOf(Buffer.from(row.public_key, "base64")))),
  );

export const make = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const digest = yield* Digest.Digest;
  const journal = yield* FleetJournal.FleetJournal;
  const identity = yield* FleetIdentity.FleetIdentity;
  const policy = yield* FleetPolicy.FleetPolicy;
  const solo = `solo.${identity.author}`;
  const lock = yield* Semaphore.make(1);

  const project: FleetJournal.FleetProjection<SqlError.SqlError> = Effect.fnUntraced(function* (
    op: FleetOperation,
  ) {
    // This machine's own rows are its ledger; an echo of them is not a second copy.
    if (op.id.author === identity.author) return;
    const value = fleetUsageValueOf(op);
    if (value === undefined) return;
    // A key applied once stays counted once, even after its row was rolled up and deleted.
    const [seen] = yield* sql<{ readonly seen: number }>`
      SELECT 1 AS seen FROM ops o
      JOIN applied a ON a.domain = o.domain AND a.author = o.author AND a.seq = o.seq
      WHERE o.domain = 'fleet.usage' AND o.author = ${op.id.author} AND o.key = ${op.key}
      LIMIT 1
    `;
    if (seen !== undefined) return;
    yield* sql`INSERT OR IGNORE INTO fleet_usage_rows ${sql.insert(usageRowOf(op.id.author, value))}`;
  });

  // A row the journal can never sign would hold every later row back; it stays in the local ledger.
  const drop = (row: OutboxRow) => (error: { readonly _tag: string }) =>
    Effect.logWarning("fleet-usage.unpublishable-row", {
      turnId: row.turn_id,
      error: error._tag,
    }).pipe(
      Effect.andThen(sql`DELETE FROM fleet_usage_outbox WHERE id = ${row.outbox_id}`),
      Effect.as(false),
    );

  const publishPage = Effect.fnUntraced(function* (authority: FleetJournal.FleetAuthority) {
    const rows = yield* NodeSqliteClient.readOnly(
      sql<OutboxRow>`
        SELECT o.id AS outbox_id, t.* FROM fleet_usage_outbox o
        JOIN usage_ledger_turns t ON t.turn_id = o.turn_id
        ORDER BY o.id LIMIT ${FLEET_MAX_PAGE_OPS}
      `,
    );
    let signed = 0;
    for (const row of rows) {
      const payload = yield* usageValueOf(row).pipe(Effect.provideService(Digest.Digest, digest));
      const published = yield* journal
        .append({
          authority,
          domain: FLEET_USAGE_DOMAIN,
          // The key names the turn as the payload does, so receivers can match the two.
          key: fleetUsageKey(payload.turnId),
          payload,
          project: () =>
            sql`DELETE FROM fleet_usage_outbox WHERE id = ${row.outbox_id}`.pipe(Effect.asVoid),
        })
        .pipe(
          Effect.as(true),
          Effect.catchTags({
            FleetInvalidOperationError: drop(row),
            FleetPageTooLargeError: drop(row),
            FleetEquivocationError: drop(row),
          }),
        );
      if (published) signed += 1;
    }
    return { signed, full: rows.length === FLEET_MAX_PAGE_OPS };
  });

  const publishPending: FleetUsage["Service"]["publishPending"] = lock
    .withPermits(1)(
      Effect.gen(function* () {
        const authority = yield* policy.authority;
        if (authority.group === solo) return 0;
        const shared = (yield* journal.grants).some(
          (grant) =>
            grant.domain === FLEET_USAGE_DOMAIN &&
            grant.granted &&
            authority.members.has(grant.peer),
        );
        if (!shared || (yield* journal.signingPaused(authority))) return 0;
        let total = 0;
        while (true) {
          const { signed, full } = yield* publishPage(authority);
          total += signed;
          if (!full) break;
        }
        return total;
      }),
    )
    .pipe(Effect.withSpan("FleetUsage.publishPending"));

  const applyReceived: FleetUsage["Service"]["applyReceived"] = lock
    .withPermits(1)(
      Effect.gen(function* () {
        const authority = yield* policy.authority;
        let total = 0;
        while (true) {
          const applied = yield* journal.applyReady({
            authority,
            domain: FLEET_USAGE_DOMAIN,
            limit: FLEET_MAX_PAGE_OPS,
            project,
          });
          if (applied === 0) break;
          total += applied;
        }
        return total;
      }),
    )
    .pipe(Effect.withSpan("FleetUsage.applyReceived"));

  return FleetUsage.of({ publishPending, applyReceived });
});

export const layer = Layer.effect(FleetUsage, make);
