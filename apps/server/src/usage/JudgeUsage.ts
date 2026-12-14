/**
 * Judge calls in usage (plan §6.7 item 6). A judge call spends its source's allowance but leaves
 * no transcript for the usage scan to read, so the judge records each call here as it is made.
 */
import {
  ProviderInstanceId,
  type UsageJudgeOutcome,
  type UsageJudgeSource,
  type UsageSummaryInput,
  type UsageTokenTotals,
} from "@noli/contracts";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import { usageTimestampFilter } from "./usageAggregation.ts";

/** Judge calls older than this are deleted. */
export const JUDGE_USAGE_RETENTION_MS = 30 * 24 * 60 * 60 * 1000;
/** Deleting expired calls is a write; it runs with a record at most this often. */
const PRUNE_INTERVAL_MS = 60 * 60 * 1000;
/** A day in any time zone falls within this much of the same UTC day. */
const ZONE_SLACK_MS = 36 * 60 * 60 * 1000;
const DAY_MS = 24 * 60 * 60 * 1000;

export interface JudgeCallRecord {
  readonly instanceId: ProviderInstanceId | undefined;
  readonly accountId: string | undefined;
  readonly model: string | undefined;
  readonly outcome: UsageJudgeOutcome;
  readonly latencyMs: number;
  readonly tokens: UsageTokenTotals | undefined;
}

export interface JudgeCallRow {
  readonly recorded_at_ms: number;
  readonly instance_id: string | null;
  readonly account_id: string | null;
  readonly model: string | null;
  readonly outcome: string;
  readonly latency_ms: number;
  readonly uncached_input_tokens: number | null;
  readonly cached_input_tokens: number | null;
  readonly cache_creation_tokens: number | null;
  readonly output_tokens: number | null;
  readonly reasoning_tokens: number | null;
}

const OUTCOMES: ReadonlyArray<UsageJudgeOutcome> = ["opinion", "late", "failed", "unreadable"];
const isOutcome = (value: string): value is UsageJudgeOutcome =>
  OUTCOMES.some((outcome) => outcome === value);

interface SourceTally {
  readonly row: JudgeCallRow;
  calls: number;
  readonly outcomes: Record<UsageJudgeOutcome, number>;
  latencyTotalMs: number;
  maxLatencyMs: number;
  callsWithTokens: number;
  readonly tokens: { -readonly [K in keyof UsageTokenTotals]: number };
}

/** Sums calls in the window by source; pure, so the summary and its test share it. */
export const summarizeJudgeCalls = (
  rows: ReadonlyArray<JudgeCallRow>,
  inWindow: (timestampMs: number) => boolean,
): ReadonlyArray<UsageJudgeSource> => {
  const tallies = new Map<string, SourceTally>();
  for (const row of rows) {
    if (!inWindow(row.recorded_at_ms) || !isOutcome(row.outcome)) continue;
    const key = JSON.stringify([row.instance_id, row.account_id, row.model]);
    let tally = tallies.get(key);
    if (tally === undefined) {
      tally = {
        row,
        calls: 0,
        outcomes: { opinion: 0, late: 0, failed: 0, unreadable: 0 },
        latencyTotalMs: 0,
        maxLatencyMs: 0,
        callsWithTokens: 0,
        tokens: {
          uncachedInputTokens: 0,
          cachedInputTokens: 0,
          cacheCreationTokens: 0,
          outputTokens: 0,
          reasoningTokens: 0,
        },
      };
      tallies.set(key, tally);
    }
    tally.calls += 1;
    tally.outcomes[row.outcome] += 1;
    tally.latencyTotalMs += row.latency_ms;
    tally.maxLatencyMs = Math.max(tally.maxLatencyMs, row.latency_ms);
    if (row.output_tokens !== null) {
      tally.callsWithTokens += 1;
      tally.tokens.uncachedInputTokens += row.uncached_input_tokens ?? 0;
      tally.tokens.cachedInputTokens += row.cached_input_tokens ?? 0;
      tally.tokens.cacheCreationTokens += row.cache_creation_tokens ?? 0;
      tally.tokens.outputTokens += row.output_tokens;
      tally.tokens.reasoningTokens += row.reasoning_tokens ?? 0;
    }
  }
  return Array.from(tallies.values(), (tally): UsageJudgeSource => ({
    ...(tally.row.instance_id === null
      ? {}
      : { instanceId: ProviderInstanceId.make(tally.row.instance_id) }),
    ...(tally.row.account_id === null ? {} : { accountId: tally.row.account_id }),
    ...(tally.row.model === null ? {} : { model: tally.row.model }),
    calls: tally.calls,
    outcomes: tally.outcomes,
    averageLatencyMs: Math.round(tally.latencyTotalMs / tally.calls),
    maxLatencyMs: tally.maxLatencyMs,
    callsWithTokens: tally.callsWithTokens,
    tokens: tally.tokens,
  })).toSorted((left, right) => right.calls - left.calls);
};

export class JudgeUsage extends Context.Service<
  JudgeUsage,
  {
    /** Never fails: a call that could not be recorded is logged and dropped. */
    readonly record: (call: JudgeCallRecord) => Effect.Effect<void>;
    /** The window's judge calls by source; empty when they could not be read. */
    readonly summarize: (
      input: Pick<
        UsageSummaryInput,
        "sinceDay" | "untilDay" | "timeZone" | "sinceTime" | "untilTime"
      >,
    ) => Effect.Effect<ReadonlyArray<UsageJudgeSource>>;
  }
>()("noli/usage/JudgeUsage") {}

/** Also returns `write`, the record a test can wait for. */
export const make = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const scope = yield* Effect.scope;
  let prunedAtMs = Number.NEGATIVE_INFINITY;

  const write = Effect.fn("JudgeUsage.write")(
    function* (call: JudgeCallRecord) {
      const now = yield* Clock.currentTimeMillis;
      const tokens = call.tokens;
      yield* sql`
      INSERT INTO usage_judge_calls (
        recorded_at_ms, instance_id, account_id, model, outcome, latency_ms,
        uncached_input_tokens, cached_input_tokens, cache_creation_tokens, output_tokens,
        reasoning_tokens
      ) VALUES (
        ${now}, ${call.instanceId ?? null}, ${call.accountId ?? null}, ${call.model ?? null},
        ${call.outcome}, ${Math.max(0, Math.round(call.latencyMs))},
        ${tokens?.uncachedInputTokens ?? null}, ${tokens?.cachedInputTokens ?? null},
        ${tokens?.cacheCreationTokens ?? null}, ${tokens?.outputTokens ?? null},
        ${tokens?.reasoningTokens ?? null}
      )
    `;
      if (now - prunedAtMs >= PRUNE_INTERVAL_MS) {
        prunedAtMs = now;
        yield* sql`DELETE FROM usage_judge_calls WHERE recorded_at_ms < ${now - JUDGE_USAGE_RETENTION_MS}`;
      }
    },
    Effect.catchCause((cause) => Effect.logWarning("usage.judge.record-failed", { cause })),
  );

  // The judge's caller is a turn start; it never waits for the database writer.
  const record = (call: JudgeCallRecord) => write(call).pipe(Effect.forkIn(scope), Effect.asVoid);

  const summarize = Effect.fn("JudgeUsage.summarize")(
    function* (
      input: Pick<
        UsageSummaryInput,
        "sinceDay" | "untilDay" | "timeZone" | "sinceTime" | "untilTime"
      >,
    ) {
      const sinceTimeMs = input.sinceTime === undefined ? undefined : Date.parse(input.sinceTime);
      const untilTimeMs = input.untilTime === undefined ? undefined : Date.parse(input.untilTime);
      const hourly =
        sinceTimeMs !== undefined &&
        untilTimeMs !== undefined &&
        Number.isFinite(sinceTimeMs) &&
        Number.isFinite(untilTimeMs)
          ? { sinceTimeMs, untilTimeMs }
          : undefined;
      const fromMs =
        hourly?.sinceTimeMs ?? Date.parse(`${input.sinceDay}T00:00:00Z`) - ZONE_SLACK_MS;
      const untilMs =
        hourly?.untilTimeMs ?? Date.parse(`${input.untilDay}T00:00:00Z`) + DAY_MS + ZONE_SLACK_MS;
      const rows = yield* NodeSqliteClient.readOnly(
        sql<JudgeCallRow>`
          SELECT recorded_at_ms, instance_id, account_id, model, outcome, latency_ms,
            uncached_input_tokens, cached_input_tokens, cache_creation_tokens, output_tokens,
            reasoning_tokens
          FROM usage_judge_calls
          WHERE recorded_at_ms >= ${fromMs} AND recorded_at_ms < ${untilMs}
        `,
      );
      return summarizeJudgeCalls(rows, usageTimestampFilter({ ...input, ...hourly }));
    },
    Effect.catchCause((cause) =>
      Effect.logWarning("usage.judge.read-failed", { cause }).pipe(
        Effect.as<ReadonlyArray<UsageJudgeSource>>([]),
      ),
    ),
  );

  return { record, summarize, write };
});

/** Holds no state but the prune clock, so two builds of it would only prune twice as often. */
export const layer = Layer.effect(
  JudgeUsage,
  Effect.map(make, ({ record, summarize }) => JudgeUsage.of({ record, summarize })),
);

/** Keeps recorded calls in `calls` and reports none, for tests of the judge's callers. */
export const layerTest = (calls: Array<JudgeCallRecord> = []) =>
  Layer.succeed(
    JudgeUsage,
    JudgeUsage.of({
      record: Effect.fn("JudgeUsage.recordTest")((call: JudgeCallRecord) =>
        Effect.sync(() => void calls.push(call)),
      ),
      summarize: Effect.fn("JudgeUsage.summarizeTest")(() => Effect.succeed([])),
    }),
  );
