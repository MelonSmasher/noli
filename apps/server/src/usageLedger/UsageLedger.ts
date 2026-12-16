/**
 * The per-turn usage ledger (port plan §6.1, after Noli's `replica/usage.rs`): one row per ended
 * provider turn, with the account that ran it and its cost pinned when written, so a later price
 * change never rewrites history. Unknown tokens and costs stay NULL, never zero. Raw rows are kept
 * for 90 days, then summed into daily rollups; each thread's own totals are kept apart from them.
 */
import {
  type AccountId,
  type AccountKind,
  AccountSignInKind,
  type OrchestrationV2ProviderTurn,
  type ProjectId,
  type ProviderDriverKind,
  type ProviderInstanceId,
  type RunId,
  type ThreadId,
  type TurnTokenUsage,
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

import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as FleetIdentity from "../fleet/FleetIdentity.ts";
import * as Benchmarks from "../routing/benchmarks.ts";
import * as Prices from "../routing/prices.ts";
import { forkParked } from "../serverActivation.ts";
import { priceTurnUsage, type TurnCost, type TurnUsage, turnUsageOf } from "./turnCost.ts";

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

interface HeldUsage {
  readonly uncached_input_tokens: number | null;
  readonly cached_input_tokens: number | null;
  readonly cache_write_tokens: number | null;
  readonly output_tokens: number | null;
  readonly usage_status: string;
  /** The models the settled report named, if it named any (never the requested fallback). */
  readonly settled_model: string | null;
  readonly multi_model: number;
  readonly cost_partial: number;
  readonly cost_micros: number | null;
}

/** One model or several as settled; a report naming one model must name the settled one. */
const sameModels = (held: HeldUsage, models: ReadonlyArray<string> | undefined) => {
  if (models === undefined) return true;
  // Several models as the price counted them (names as reported); which one only up to its date.
  if (new Set(models).size > 1) return held.multi_model === 1;
  return (
    held.multi_model === 0 &&
    (models.length === 0 ||
      held.settled_model === null ||
      // Claude names a turn's model by catalog slug and its usage by the dated API id.
      Benchmarks.undatedModelOf(models[0]!) === Benchmarks.undatedModelOf(held.settled_model))
  );
};

/**
 * A settled turn reporting the same usage again, or none at all, is no news. Same means what its
 * price rests on: the counts, their completeness, the model (or several), and no unpriced work
 * the settled cost did not already flag (or could not price at all).
 */
const isNoNews = (held: HeldUsage, usage: TurnUsage) =>
  usage.usageStatus === "unavailable" ||
  (held.uncached_input_tokens === usage.uncached &&
    held.cached_input_tokens === usage.cached &&
    held.cache_write_tokens === usage.cacheWrite &&
    held.output_tokens === usage.output &&
    held.usage_status === usage.usageStatus &&
    sameModels(held, usage.models) &&
    (!usage.hasUnpricedWork || held.cost_partial === 1 || held.cost_micros === null));

/** One fact from a thread's settlement queue, in the order the thread's state recorded it. */
export type SettlementFact =
  /**
   * `ledgerOnly`: the thread is deleted, so the fact touches no thread accounting (totals,
   * baseline, watermark); a turn still joins the ledger, deduplicated by its row's key.
   */
  | { readonly kind: "turn"; readonly turn: LedgerTurn; readonly ledgerOnly?: boolean }
  /**
   * A usage report for a turn already settled: kept as a warning, never as a cost change. Without
   * `usage` (queued before it was carried) any report counts.
   */
  | {
      readonly kind: "late_usage";
      readonly turnId: string;
      readonly observedAtMs: number;
      readonly usage?: TurnTokenUsage | undefined;
    }
  /** Turns the lane gave up on; the thread's totals miss them. */
  | { readonly kind: "unaccounted"; readonly turns: number; readonly ledgerOnly?: boolean }
  | { readonly kind: "thread_deleted" };

export type SettleOutcome = "applied" | "replayed" | "replayed_changed";

/** What identifies a settled turn's usage, to tell a replay from a changed one. */
const usageKeyOf = (turn: LedgerTurn) => JSON.stringify(turn.turn.turnTokenUsage ?? null);

export class UsageLedger extends Context.Service<
  UsageLedger,
  {
    /**
     * Applies one fact of a thread's settlement queue: the ledger row, the thread's totals, the
     * session cost baseline and the thread's watermark commit together. A fact at or below the
     * watermark was applied before, so a replay writes nothing. `replayed_changed` is a replay of
     * the last settled turn whose usage changed since, after a crash before acknowledgement.
     */
    readonly settle: (input: {
      readonly threadId: ThreadId;
      readonly seq: number;
      readonly fact: SettlementFact;
    }) => Effect.Effect<SettleOutcome, SqlError.SqlError>;
    /**
     * Rolls up raw rows past retention and returns when the oldest remaining row is due, or null
     * when none remain. Writes nothing when nothing is due.
     */
    readonly rollup: Effect.Effect<{ readonly nextDueMs: number | null }, SqlError.SqlError>;
  }
>()("noli/usageLedger/UsageLedger") {}

const dueAtMs = (finishedAtMs: number) =>
  Math.floor(finishedAtMs / DAY_MS) * DAY_MS + DAY_MS + USAGE_LEDGER_RAW_RETENTION_MS;

interface BaselineRow {
  readonly turn_ordinal: number;
  readonly session_cost: number;
  readonly currency: string;
}

/**
 * The turn's share of the provider's running session total: the difference from the previous
 * turn's total. A missing predecessor, a currency change or a total that went down (a counter
 * reset) leaves it unknown.
 */
export const reportedCostOf = (
  ordinal: number,
  session: { readonly amount: number; readonly currency: string },
  baseline: BaselineRow | undefined,
): number | null => {
  if (ordinal === 1) return session.amount;
  if (
    baseline === undefined ||
    baseline.turn_ordinal !== ordinal - 1 ||
    baseline.currency !== session.currency ||
    session.amount < baseline.session_cost
  ) {
    return null;
  }
  return session.amount - baseline.session_cost;
};

export const make = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const { author } = yield* FleetIdentity.FleetIdentity;
  const prices = yield* Prices.Prices;

  const advance = (
    threadId: ThreadId,
    seq: number,
    unaccounted: number,
    usageKey: string | null = null,
  ) => sql`
    INSERT INTO thread_usage_watermarks (thread_id, last_seq, unaccounted_turns, last_usage_key)
    VALUES (${threadId}, ${seq}, ${unaccounted}, ${usageKey})
    ON CONFLICT (thread_id) DO UPDATE SET
      last_seq = excluded.last_seq,
      unaccounted_turns = unaccounted_turns + excluded.unaccounted_turns,
      last_usage_key = excluded.last_usage_key
  `;

  // Once per turn; the thread's count of them rises with each new one, so reads need not count.
  const recordLateReport = Effect.fn("UsageLedger.recordLateReport")(function* (
    threadId: ThreadId,
    turnId: string,
    atMs: number,
  ) {
    const inserted = yield* sql`
      INSERT OR IGNORE INTO thread_usage_late_reports (thread_id, turn_id, recorded_at_ms)
      VALUES (${threadId}, ${turnId}, ${atMs})
      RETURNING turn_id
    `;
    if (inserted.length === 0) return;
    yield* sql`
      INSERT INTO thread_usage_watermarks (thread_id, last_seq, late_usage_turns)
      VALUES (${threadId}, 0, 1)
      ON CONFLICT (thread_id) DO UPDATE SET late_usage_turns = late_usage_turns + 1
    `;
  });

  // Only a turn that settled can have reported late; one given up on never settled.
  const lateReport = Effect.fn("UsageLedger.lateReport")(function* (
    threadId: ThreadId,
    fact: Extract<SettlementFact, { readonly kind: "late_usage" }>,
  ) {
    const held = yield* heldCounts(fact.turnId);
    if (
      held !== undefined &&
      (fact.usage === undefined || !isNoNews(held, turnUsageOf({ turnTokenUsage: fact.usage }, "")))
    ) {
      yield* recordLateReport(threadId, fact.turnId, fact.observedAtMs);
    }
  });

  const heldCounts = (turnId: string) =>
    sql<HeldUsage>`
      SELECT
        uncached_input_tokens, cached_input_tokens, cache_write_tokens, output_tokens,
        usage_status, cost_partial, cost_micros, json_extract(models_json, '$[0]') AS settled_model,
        (SELECT count(DISTINCT value) FROM json_each(models_json)) > 1 AS multi_model
      FROM usage_ledger_turns WHERE turn_id = ${turnId}
    `.pipe(Effect.map(([held]) => held));

  const writeTurn = Effect.fn("UsageLedger.writeTurn")(function* (
    input: LedgerTurn,
    usage: TurnUsage,
    cost: TurnCost,
    options?: { readonly ledgerOnly: boolean },
  ) {
    const { turn } = input;
    const ledgerOnly = options?.ledgerOnly === true;
    const held = yield* heldCounts(turn.id);
    // Already settled: this turn reopened and ended again, so its new usage is a late report and
    // its cost stays as settled. (Rows written before this lane are in the backfilled totals.)
    if (held !== undefined) {
      if (!ledgerOnly && !isNoNews(held, usage)) {
        yield* recordLateReport(input.threadId, turn.id, input.observedAtMs);
      }
      return;
    }

    // A deleted thread's row keeps what the provider reported. Its baselines may be gone, so its
    // share comes from the previous turn's own ledger row, and no baseline is written.
    const session = input.sessionCost;
    const [baseline] =
      session === null
        ? []
        : ledgerOnly
          ? yield* sql<BaselineRow>`
              SELECT turn_ordinal, reported_session_cost AS session_cost,
                reported_currency AS currency
              FROM usage_ledger_turns
              WHERE provider_thread_id = ${turn.providerThreadId}
                AND turn_ordinal = ${turn.ordinal - 1}
                AND reported_session_cost IS NOT NULL AND reported_currency IS NOT NULL
              ORDER BY finished_at_ms DESC
              LIMIT 1
            `
          : yield* sql<BaselineRow>`
            SELECT turn_ordinal, session_cost, currency FROM provider_session_cost_baselines
            WHERE provider_thread_id = ${turn.providerThreadId}
          `;
    const finishedAtMs =
      turn.completedAt === null ? input.observedAtMs : DateTime.toEpochMillis(turn.completedAt);
    const costKind = costKindOf(input.accountKind);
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
      model: usage.model,
      // A list of strings always encodes.
      models_json:
        usage.models === undefined ? null : yield* encodeModels(usage.models).pipe(Effect.orDie),
      status: turn.status,
      started_at_ms: turn.startedAt === null ? null : DateTime.toEpochMillis(turn.startedAt),
      finished_at_ms: finishedAtMs,
      uncached_input_tokens: usage.uncached,
      cached_input_tokens: usage.cached,
      cache_write_tokens: usage.cacheWrite,
      output_tokens: usage.output,
      reasoning_tokens: usage.reasoning,
      usage_status: usage.usageStatus,
      reported_cost: session === null ? null : reportedCostOf(turn.ordinal, session, baseline),
      reported_currency: session?.currency ?? null,
      reported_session_cost: session?.amount ?? null,
      cost_micros: cost.micros,
      cost_partial: cost.partial ? 1 : 0,
      price_card_id: cost.cardId,
      cost_kind: costKind,
      recorded_at_ms: yield* Clock.currentTimeMillis,
    };
    yield* sql`INSERT INTO usage_ledger_turns ${sql.insert(row)}`;
    if (ledgerOnly) return;
    yield* sql`
      INSERT INTO thread_usage_totals (
        thread_id, kind, turns, cost_micros, partial_turns, unpriced_turns
      )
      VALUES (
        ${input.threadId}, ${costKind ?? "unclassified"}, 1, ${cost.micros},
        ${cost.partial ? 1 : 0}, ${cost.micros === null ? 1 : 0}
      )
      ON CONFLICT (thread_id, kind) DO UPDATE SET
        turns = turns + 1,
        cost_micros = coalesce(
          cost_micros + excluded.cost_micros, cost_micros, excluded.cost_micros),
        partial_turns = partial_turns + excluded.partial_turns,
        unpriced_turns = unpriced_turns + excluded.unpriced_turns
    `;
    // A later turn already moved the baseline; an older one arriving late must not move it back.
    // A provider can reuse an ordinal across a restart; the later turn then holds the baseline.
    if (
      !ledgerOnly &&
      session !== null &&
      (baseline === undefined || baseline.turn_ordinal <= turn.ordinal)
    ) {
      yield* sql`
        INSERT INTO provider_session_cost_baselines (
          provider_thread_id, thread_id, turn_ordinal, session_cost, currency
        )
        VALUES (
          ${turn.providerThreadId}, ${input.threadId}, ${turn.ordinal}, ${session.amount},
          ${session.currency}
        )
        ON CONFLICT (provider_thread_id) DO UPDATE SET
          turn_ordinal = excluded.turn_ordinal,
          session_cost = excluded.session_cost,
          currency = excluded.currency
      `;
    }
  });

  const settle = Effect.fn("UsageLedger.settle")(function* (input: {
    readonly threadId: ThreadId;
    readonly seq: number;
    readonly fact: SettlementFact;
  }) {
    const { threadId, seq, fact } = input;
    // Priced before the transaction: price cards are read from the reader pool.
    let priced: { readonly usage: TurnUsage; readonly cost: TurnCost } | null = null;
    if (fact.kind === "turn") {
      const turn = fact.turn.turn;
      const usage = turnUsageOf(turn, fact.turn.requestedModel);
      const atMs =
        turn.completedAt === null
          ? fact.turn.observedAtMs
          : DateTime.toEpochMillis(turn.completedAt);
      priced = { usage, cost: yield* priceTurnUsage(prices, usage, atMs) };
    }
    return yield* sql.withTransaction(
      Effect.gen(function* () {
        const [mark] = yield* sql<{
          readonly last_seq: number;
          readonly last_usage_key: string | null;
        }>`
          SELECT last_seq, last_usage_key FROM thread_usage_watermarks
          WHERE thread_id = ${threadId}
        `;
        if (mark !== undefined && mark.last_seq >= seq) {
          // A late report may have changed since it was applied (crash before acknowledgement);
          // checking it again is idempotent, so a replay sees the newest report too.
          if (fact.kind === "late_usage") yield* lateReport(threadId, fact);
          return fact.kind === "turn" &&
            mark.last_seq === seq &&
            mark.last_usage_key !== usageKeyOf(fact.turn)
            ? ("replayed_changed" as const)
            : ("replayed" as const);
        }
        switch (fact.kind) {
          case "turn":
            if (fact.ledgerOnly === true) {
              // The ledger row's key dedupes a replay; no thread accounting is recreated.
              yield* writeTurn(fact.turn, priced!.usage, priced!.cost, { ledgerOnly: true });
              return "applied" as const;
            }
            yield* writeTurn(fact.turn, priced!.usage, priced!.cost);
            yield* advance(threadId, seq, 0, usageKeyOf(fact.turn));
            return "applied" as const;
          case "late_usage":
            yield* lateReport(threadId, fact);
            yield* advance(threadId, seq, 0);
            return "applied" as const;
          case "unaccounted":
            // A deleted thread keeps no watermark; only the machine-wide count records the loss.
            if (fact.ledgerOnly !== true) yield* advance(threadId, seq, fact.turns);
            // Kept for the whole machine too, so the loss stays known after the thread goes.
            yield* sql`
              INSERT INTO usage_ledger_meta (key, value) VALUES ('unaccounted_turns', ${fact.turns})
              ON CONFLICT (key) DO UPDATE SET value = value + excluded.value
            `;
            return "applied" as const;
          case "thread_deleted":
            // The ledger's rows stay: they are history, and the Usage page sums them.
            for (const table of [
              "thread_usage_totals",
              "thread_usage_watermarks",
              "provider_session_cost_baselines",
              "thread_usage_late_reports",
            ]) {
              yield* sql`DELETE FROM ${sql.literal(table)} WHERE thread_id = ${threadId}`;
            }
            return "applied" as const;
        }
      }),
    );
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

  return UsageLedger.of({ settle, rollup });
});

export const layer = Layer.effect(UsageLedger, make);

/**
 * Rolls up expired rows. It sleeps until the oldest row is due, at most a day at a time, so an
 * empty or young ledger costs one indexed read a day. Turns reach the ledger through
 * `UsageSettlement`, which delivers them from the state database's settlement queue.
 */
export const layerWorker = Layer.effectDiscard(
  Effect.gen(function* () {
    const ledger = yield* UsageLedger;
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
