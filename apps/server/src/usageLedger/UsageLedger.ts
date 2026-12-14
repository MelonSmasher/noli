/**
 * The per-turn usage ledger (port plan §6.1, after Noli's `replica/usage.rs`): one row per ended
 * provider turn, with the account that ran it and its cost pinned when written, so a later price
 * change never rewrites history. Unknown tokens and costs stay NULL, never zero. Raw rows are kept
 * for 90 days, then summed into daily rollups.
 */
import {
  type AccountId,
  type AccountKind,
  AccountSignInKind,
  accountIdOfInstance,
  type OrchestrationV2DomainEvent,
  type OrchestrationV2ProviderTurn,
  type ProjectId,
  type ProviderDriverKind,
  type ProviderInstanceId,
  type RunId,
  type ThreadId,
} from "@noli/contracts";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import type * as SqlError from "effect/sql/SqlError";
import * as Stream from "effect/Stream";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as FleetIdentity from "../fleet/FleetIdentity.ts";
import * as Orchestrator from "../orchestration-v2/Orchestrator.ts";
import * as ProjectionStore from "../orchestration-v2/ProjectionStore.ts";
import * as Prices from "../routing/prices.ts";
import { forkParked } from "../serverActivation.ts";

const DAY_MS = 24 * 60 * 60 * 1000;
/** Raw rows older than this, by whole UTC days, are rolled up. */
export const USAGE_LEDGER_RAW_RETENTION_MS = 90 * DAY_MS;
const ROLLUP_RETRY_MS = 60 * 60 * 1000;
const RAW_TABLES = ["usage_ledger_turns", "fleet_usage_rows"] as const;

const isSignInKind = Schema.is(AccountSignInKind);
const encodeModels = Schema.encodeEffect(Schema.fromJsonString(Schema.Array(Schema.String)));

export type UsageCostKind = "subscription_equiv" | "api_estimate";

/** Sign-in accounts spend a plan's allowance; every other harness account pays per token. */
export const costKindOf = (kind: AccountKind | null): UsageCostKind | null =>
  kind === null ? null : isSignInKind(kind) ? "subscription_equiv" : "api_estimate";

/** An ended provider turn with what the projection and account list say about it. */
export interface LedgerTurn {
  readonly turn: OrchestrationV2ProviderTurn;
  readonly threadId: ThreadId;
  readonly runId: RunId;
  readonly projectId: ProjectId | null;
  readonly providerInstanceId: ProviderInstanceId;
  readonly driver: ProviderDriverKind | null;
  /** The run's selected model, used when the provider reported none. */
  readonly requestedModel: string;
  readonly accountId: AccountId | null;
  /** Null when the account is no longer known here. */
  readonly accountKind: AccountKind | null;
  /** The provider thread's running session cost as the provider reported it, if it does. */
  readonly sessionCost: { readonly amount: number; readonly currency: string } | null;
  /** When the ledger saw the turn end, for a turn without its own completion time. */
  readonly observedAtMs: number;
}

// A type alias, not an interface: `sql.insert` takes it as a record.
export type UsageLedgerRow = {
  readonly turn_id: string;
  readonly origin_author: string;
  readonly thread_id: string;
  readonly run_id: string;
  readonly project_id: string | null;
  readonly provider_thread_id: string;
  readonly turn_ordinal: number;
  readonly account_id: string | null;
  readonly driver: string | null;
  readonly provider_instance_id: string;
  readonly model: string;
  readonly models_json: string | null;
  readonly status: string;
  readonly started_at_ms: number | null;
  readonly finished_at_ms: number;
  readonly uncached_input_tokens: number | null;
  readonly cached_input_tokens: number | null;
  readonly cache_write_tokens: number | null;
  readonly output_tokens: number | null;
  readonly reasoning_tokens: number | null;
  readonly usage_status: "complete" | "partial" | "unavailable";
  readonly reported_cost: number | null;
  readonly reported_currency: string | null;
  readonly reported_session_cost: number | null;
  readonly cost_micros: number | null;
  readonly cost_partial: number;
  readonly price_card_id: string | null;
  readonly cost_kind: UsageCostKind | null;
  readonly recorded_at_ms: number;
};

export class UsageLedger extends Context.Service<
  UsageLedger,
  {
    /** Writes the turn's row unless it has one; true when it wrote. */
    readonly record: (turn: LedgerTurn) => Effect.Effect<boolean, SqlError.SqlError>;
    /**
     * Rolls up raw rows past retention and returns when the oldest remaining row is due, or null
     * when none remain. Writes nothing when nothing is due.
     */
    readonly rollup: Effect.Effect<{ readonly nextDueMs: number | null }, SqlError.SqlError>;
  }
>()("noli/usageLedger/UsageLedger") {}

const dueAtMs = (finishedAtMs: number) =>
  Math.floor(finishedAtMs / DAY_MS) * DAY_MS + DAY_MS + USAGE_LEDGER_RAW_RETENTION_MS;

export const make = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const { author } = yield* FleetIdentity.FleetIdentity;
  const prices = yield* Prices.Prices;

  const reportedCostOf = Effect.fn("UsageLedger.reportedCostOf")(function* (input: LedgerTurn) {
    const session = input.sessionCost;
    if (session === null) return null;
    if (input.turn.ordinal === 1) return session.amount;
    const [previous] = yield* NodeSqliteClient.readOnly(
      sql<Pick<UsageLedgerRow, "reported_session_cost" | "reported_currency">>`
        SELECT reported_session_cost, reported_currency FROM usage_ledger_turns
        WHERE provider_thread_id = ${input.turn.providerThreadId}
          AND turn_ordinal = ${input.turn.ordinal - 1}
      `,
    );
    if (
      previous?.reported_session_cost == null ||
      previous.reported_currency !== session.currency ||
      session.amount < previous.reported_session_cost
    ) {
      return null;
    }
    return session.amount - previous.reported_session_cost;
  });

  const record = Effect.fn("UsageLedger.record")(function* (input: LedgerTurn) {
    const { turn } = input;
    const [held] = yield* NodeSqliteClient.readOnly(
      sql<{
        readonly held: number;
      }>`SELECT 1 AS held FROM usage_ledger_turns WHERE turn_id = ${turn.id}`,
    );
    if (held !== undefined) return false;

    const usage = turn.turnTokenUsage;
    const usageStatus = usage?.usageStatus ?? "unavailable";
    const cached = usage?.cachedInputTokens ?? null;
    const cacheWrite = usage?.cacheCreationTokens ?? null;
    // Input counts cache reads and writes; the ledger keeps the uncached part apart.
    const uncached =
      usage?.inputTokens === undefined
        ? null
        : Math.max(0, usage.inputTokens - (cached ?? 0) - (cacheWrite ?? 0));
    const output = usage?.outputTokens ?? null;
    const reasoning = usage?.reasoningTokens ?? null;
    const model = turn.model ?? usage?.models?.[0] ?? input.requestedModel;
    const models = usage?.models ?? (turn.model === undefined ? undefined : [turn.model]);
    const finishedAtMs =
      turn.completedAt === null ? input.observedAtMs : DateTime.toEpochMillis(turn.completedAt);

    let cost: { micros: number | null; partial: boolean; cardId: string | null } = {
      micros: null,
      partial: false,
      cardId: null,
    };
    if (usageStatus !== "unavailable" && (uncached !== null || output !== null)) {
      const priced = Prices.costOf(yield* prices.priceAt(model, finishedAtMs), {
        input: uncached ?? 0,
        output: output ?? 0,
        cacheRead: cached ?? 0,
        cacheWrite: cacheWrite ?? 0,
      });
      const otherUsage = usage?.otherUsage;
      cost =
        priced.status === "unknown"
          ? { micros: null, partial: false, cardId: priced.cardId }
          : {
              micros: priced.costMicros,
              // Subagent and compaction tokens are counted apart and left unpriced.
              partial:
                priced.status === "partial" ||
                usageStatus !== "complete" ||
                uncached === null ||
                output === null ||
                (otherUsage !== undefined && otherUsage.inputTokens + otherUsage.outputTokens > 0),
              cardId: priced.cardId,
            };
    }

    const row: UsageLedgerRow = {
      turn_id: turn.id,
      origin_author: author,
      thread_id: input.threadId,
      run_id: input.runId,
      project_id: input.projectId,
      provider_thread_id: turn.providerThreadId,
      turn_ordinal: turn.ordinal,
      account_id: input.accountId,
      driver: input.driver,
      provider_instance_id: input.providerInstanceId,
      model,
      // A list of strings always encodes.
      models_json: models === undefined ? null : yield* encodeModels(models).pipe(Effect.orDie),
      status: turn.status,
      started_at_ms: turn.startedAt === null ? null : DateTime.toEpochMillis(turn.startedAt),
      finished_at_ms: finishedAtMs,
      uncached_input_tokens: uncached,
      cached_input_tokens: cached,
      cache_write_tokens: cacheWrite,
      output_tokens: output,
      reasoning_tokens: reasoning,
      usage_status: usageStatus,
      reported_cost: yield* reportedCostOf(input),
      reported_currency: input.sessionCost?.currency ?? null,
      reported_session_cost: input.sessionCost?.amount ?? null,
      cost_micros: cost.micros,
      cost_partial: cost.partial ? 1 : 0,
      price_card_id: cost.cardId,
      cost_kind: costKindOf(input.accountKind),
      recorded_at_ms: yield* Clock.currentTimeMillis,
    };
    yield* sql`INSERT OR IGNORE INTO usage_ledger_turns ${sql.insert(row)}`;
    return true;
  });

  // Rows other machines replicated (`fleet_usage_rows`) keep the same window and roll up alike.
  const oldestFinished = NodeSqliteClient.readOnly(
    sql<{ readonly oldest: number | null }>`
      SELECT min(oldest) AS oldest FROM (
        SELECT (SELECT min(finished_at_ms) FROM usage_ledger_turns) AS oldest
        UNION ALL SELECT (SELECT min(finished_at_ms) FROM fleet_usage_rows)
      )
    `,
  ).pipe(Effect.map(([row]) => row?.oldest ?? null));

  const rollup = Effect.gen(function* () {
    const nowMs = yield* Clock.currentTimeMillis;
    const cutoffMs = Math.floor((nowMs - USAGE_LEDGER_RAW_RETENTION_MS) / DAY_MS) * DAY_MS;
    const oldest = yield* oldestFinished;
    if (oldest === null || oldest >= cutoffMs) {
      return { nextDueMs: oldest === null ? null : dueAtMs(oldest) };
    }
    // A day already rolled up adds to its rollup, so rows that reach a past day late still count.
    yield* sql.withTransaction(
      Effect.forEach(RAW_TABLES, (table) =>
        Effect.gen(function* () {
          yield* sql`
          INSERT INTO usage_ledger_daily (
            rollup_key, day, origin_author, account_id, model, project_id, cost_kind,
            reported_currency, turns, incomplete_usage_turns, uncached_input_tokens,
            cached_input_tokens, cache_write_tokens, output_tokens, reasoning_tokens,
            reported_cost, cost_micros, partial_cost_turns, unpriced_turns
          )
          SELECT
            json_array(day, origin_author, account_id, model, project_id, cost_kind,
              reported_currency),
            day, origin_author, account_id, model, project_id, cost_kind, reported_currency,
            count(*), sum(usage_status <> 'complete'), sum(uncached_input_tokens),
            sum(cached_input_tokens), sum(cache_write_tokens), sum(output_tokens),
            sum(reasoning_tokens), sum(reported_cost), sum(cost_micros), sum(cost_partial),
            sum(cost_micros IS NULL)
          FROM (
            SELECT strftime('%Y-%m-%d', finished_at_ms / 1000, 'unixepoch') AS day, *
            FROM ${sql.literal(table)} WHERE finished_at_ms < ${cutoffMs}
          )
          WHERE true
          GROUP BY day, origin_author, account_id, model, project_id, cost_kind, reported_currency
          ON CONFLICT (rollup_key) DO UPDATE SET
            turns = turns + excluded.turns,
            incomplete_usage_turns = incomplete_usage_turns + excluded.incomplete_usage_turns,
            uncached_input_tokens = coalesce(
              uncached_input_tokens + excluded.uncached_input_tokens,
              uncached_input_tokens, excluded.uncached_input_tokens),
            cached_input_tokens = coalesce(
              cached_input_tokens + excluded.cached_input_tokens,
              cached_input_tokens, excluded.cached_input_tokens),
            cache_write_tokens = coalesce(
              cache_write_tokens + excluded.cache_write_tokens,
              cache_write_tokens, excluded.cache_write_tokens),
            output_tokens = coalesce(
              output_tokens + excluded.output_tokens, output_tokens, excluded.output_tokens),
            reasoning_tokens = coalesce(
              reasoning_tokens + excluded.reasoning_tokens,
              reasoning_tokens, excluded.reasoning_tokens),
            reported_cost = coalesce(
              reported_cost + excluded.reported_cost, reported_cost, excluded.reported_cost),
            cost_micros = coalesce(
              cost_micros + excluded.cost_micros, cost_micros, excluded.cost_micros),
            partial_cost_turns = partial_cost_turns + excluded.partial_cost_turns,
            unpriced_turns = unpriced_turns + excluded.unpriced_turns
        `;
          yield* sql`DELETE FROM ${sql.literal(table)} WHERE finished_at_ms < ${cutoffMs}`;
        }),
      ),
    );
    const remaining = yield* oldestFinished;
    return { nextDueMs: remaining === null ? null : dueAtMs(remaining) };
  }).pipe(Effect.withSpan("UsageLedger.rollup"));

  return UsageLedger.of({ record, rollup });
});

export const layer = Layer.effect(UsageLedger, make);

/**
 * Records each ended provider turn of a run, and rolls up expired rows. The rollup sleeps until
 * the oldest row is due, at most a day at a time, so an empty or young ledger costs one indexed
 * read a day.
 */
export const layerWorker = Layer.effectDiscard(
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const accounts = yield* AccountStore.AccountStore;
    const ledger = yield* UsageLedger;

    const observe = Effect.fn("UsageLedger.observe")(function* (event: OrchestrationV2DomainEvent) {
      if (
        event.type !== "provider-turn.updated" ||
        event.runId === undefined ||
        event.payload.status === "pending" ||
        event.payload.status === "running"
      ) {
        return;
      }
      const runId = event.runId;
      const turn = event.payload;
      const records = yield* projections.getThreadRecords(
        event.threadId,
        ["runs", "providerThreads"],
        { runIds: [runId], providerThreadIds: [turn.providerThreadId] },
      );
      const run = records.runs.find((candidate) => candidate.id === runId);
      if (run === undefined) return;
      const providerThread = records.providerThreads.find(
        (candidate) => candidate.id === turn.providerThreadId,
      );
      const accountId =
        run.accountRoute?.accountId ?? accountIdOfInstance(run.providerInstanceId) ?? null;
      const account =
        accountId === null
          ? undefined
          : (yield* accounts.list).find((candidate) => candidate.id === accountId);
      yield* ledger.record({
        turn,
        threadId: event.threadId,
        runId,
        projectId: records.thread.projectId,
        providerInstanceId: providerThread?.providerInstanceId ?? run.providerInstanceId,
        driver: providerThread?.driver ?? event.driver ?? null,
        requestedModel: run.modelSelection.model,
        accountId,
        accountKind: account?.kind ?? null,
        sessionCost: providerThread?.contextUsage?.cost ?? null,
        observedAtMs: DateTime.toEpochMillis(event.occurredAt),
      });
    });

    yield* forkParked(
      Stream.runForEach(orchestrator.streamDomainEvents, (event) =>
        observe(event).pipe(
          Effect.catchCause((cause) => Effect.logWarning("usage-ledger.observe-failed", { cause })),
        ),
      ),
    );

    yield* forkParked(
      Effect.forever(
        Effect.gen(function* () {
          const { nextDueMs } = yield* ledger.rollup;
          const nowMs = yield* Clock.currentTimeMillis;
          const waitMs =
            nextDueMs === null ? DAY_MS : Math.min(DAY_MS, Math.max(0, nextDueMs - nowMs));
          yield* Effect.sleep(Duration.millis(waitMs));
        }).pipe(
          Effect.catchCause((cause) =>
            Effect.logWarning("usage-ledger.rollup-failed", { cause }).pipe(
              Effect.andThen(Effect.sleep(Duration.millis(ROLLUP_RETRY_MS))),
            ),
          ),
        ),
      ),
    );
  }),
);
