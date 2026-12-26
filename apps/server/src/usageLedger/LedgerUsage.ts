/**
 * Reads the per-turn usage ledger for the Usage page: this machine's turns and those replicated
 * from machines it shares usage with, raw where they are still kept and daily rollups where they
 * are not, summed per group and per time bucket. Sums keep NULL as unknown: a cost no turn priced
 * stays null, and a sum over some unpriced turns is partial.
 */
import {
  FLEET_USAGE_MAX_ROWS,
  FLEET_USAGE_PERIOD_MS,
  type FleetUsageBucket,
  type FleetUsageCost,
  type FleetUsageCostKind,
  type FleetUsageGroupBy,
  type FleetUsageOverview,
  type FleetUsageQuery,
  type FleetUsageSummary,
  type FleetUsageTokens,
  FleetUsageError,
} from "@noli/contracts";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import { planValues } from "@noli/shared/planValue";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as FleetIdentity from "../fleet/FleetIdentity.ts";
import * as ServerSettings from "../serverSettings.ts";
import { sharedUsageOrigins } from "./FleetUsage.ts";

const encodeOrigins = Schema.encodeEffect(Schema.fromJsonString(Schema.Array(Schema.String)));

export class LedgerUsage extends Context.Service<
  LedgerUsage,
  {
    readonly overview: (
      query: FleetUsageQuery,
      scope?: "local" | "fleet",
    ) => Effect.Effect<FleetUsageOverview, FleetUsageError>;
  }
>()("noli/usageLedger/LedgerUsage") {}

// Rolled-up days keep no thread or provider, so those group as not recorded.
const GROUP_COLUMNS: Record<FleetUsageGroupBy, { raw: string; daily: string }> = {
  machine: { raw: "origin_author", daily: "origin_author" },
  project: { raw: "project_id", daily: "project_id" },
  thread: { raw: "thread_id", daily: "NULL" },
  account: { raw: "account_id", daily: "account_id" },
  model: { raw: "model", daily: "model" },
  provider: { raw: "driver", daily: "NULL" },
};

const HOUR_MS = 3_600_000;
const DAY_MS = 24 * HOUR_MS;
const WEEK_MS = 7 * DAY_MS;
// 1970-01-05, the first Monday after the epoch.
const MONDAY_MS = 4 * DAY_MS;
const BUCKET_START: Record<FleetUsageBucket, string> = {
  hour: `(at_ms / ${HOUR_MS}) * ${HOUR_MS}`,
  day: `(at_ms / ${DAY_MS}) * ${DAY_MS}`,
  week: `((at_ms - ${MONDAY_MS}) / ${WEEK_MS}) * ${WEEK_MS} + ${MONDAY_MS}`,
};

// The columns both raw tables share, as every group key and bucket expression reads them.
const RAW_COLUMNS = `origin_author, project_id, thread_id, account_id, model, driver, cost_kind,
  usage_status, uncached_input_tokens, cached_input_tokens, cache_write_tokens, output_tokens,
  reasoning_tokens, cost_micros, cost_partial, finished_at_ms AS at_ms`;

interface SummedRow {
  readonly key: string | number | null;
  readonly cost_kind: FleetUsageCostKind | null;
  readonly turns: number;
  readonly incomplete: number;
  readonly uncached: number | null;
  readonly cached: number | null;
  readonly cache_write: number | null;
  readonly output: number | null;
  readonly reasoning: number | null;
  readonly cost_micros: number | null;
  readonly partial_turns: number;
  readonly unpriced_turns: number;
}

interface CostSum {
  turns: number;
  costMicros: number | null;
  partialTurns: number;
  unpricedTurns: number;
}

interface Accumulator {
  turns: number;
  incompleteUsageTurns: number;
  tokens: { -readonly [K in keyof FleetUsageTokens]: number | null };
  costs: Map<FleetUsageCostKind | null, CostSum>;
}

const addKnown = (left: number | null, right: number | null) =>
  left === null ? right : right === null ? left : left + right;

const emptyAccumulator = (): Accumulator => ({
  turns: 0,
  incompleteUsageTurns: 0,
  tokens: {
    uncachedInput: null,
    cachedInput: null,
    cacheWrite: null,
    output: null,
    reasoning: null,
  },
  costs: new Map(),
});

const addCost = (into: Accumulator, kind: FleetUsageCostKind | null, cost: CostSum) => {
  const held = into.costs.get(kind);
  if (held === undefined) {
    into.costs.set(kind, { ...cost });
    return;
  }
  held.turns += cost.turns;
  held.costMicros = addKnown(held.costMicros, cost.costMicros);
  held.partialTurns += cost.partialTurns;
  held.unpricedTurns += cost.unpricedTurns;
};

const addRow = (into: Accumulator, row: SummedRow) => {
  into.turns += row.turns;
  into.incompleteUsageTurns += row.incomplete;
  into.tokens.uncachedInput = addKnown(into.tokens.uncachedInput, row.uncached);
  into.tokens.cachedInput = addKnown(into.tokens.cachedInput, row.cached);
  into.tokens.cacheWrite = addKnown(into.tokens.cacheWrite, row.cache_write);
  into.tokens.output = addKnown(into.tokens.output, row.output);
  into.tokens.reasoning = addKnown(into.tokens.reasoning, row.reasoning);
  addCost(into, row.cost_kind, {
    turns: row.turns,
    costMicros: row.cost_micros,
    partialTurns: row.partial_turns,
    unpricedTurns: row.unpriced_turns,
  });
};

const addAccumulator = (into: Accumulator, from: Accumulator) => {
  into.turns += from.turns;
  into.incompleteUsageTurns += from.incompleteUsageTurns;
  for (const field of Object.keys(into.tokens) as Array<keyof FleetUsageTokens>) {
    into.tokens[field] = addKnown(into.tokens[field], from.tokens[field]);
  }
  for (const [kind, cost] of from.costs) addCost(into, kind, cost);
};

const COST_ORDER: ReadonlyArray<FleetUsageCostKind | null> = [
  "api_estimate",
  "subscription_equiv",
  null,
];

const summaryOf = (from: Accumulator): FleetUsageSummary => ({
  turns: from.turns,
  incompleteUsageTurns: from.incompleteUsageTurns,
  tokens: { ...from.tokens },
  costs: COST_ORDER.flatMap((kind): FleetUsageCost[] => {
    const cost = from.costs.get(kind);
    if (cost === undefined) return [];
    return [
      {
        kind,
        turns: cost.turns,
        costMicros: cost.costMicros,
        partial: cost.partialTurns > 0 || (cost.costMicros !== null && cost.unpricedTurns > 0),
      },
    ];
  }),
});

const groupRows = (rows: ReadonlyArray<SummedRow>) => {
  const groups = new Map<SummedRow["key"], Accumulator>();
  for (const row of rows) {
    let group = groups.get(row.key);
    if (group === undefined) {
      group = emptyAccumulator();
      groups.set(row.key, group);
    }
    addRow(group, row);
  }
  return groups;
};

export const make = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const { author } = yield* FleetIdentity.FleetIdentity;
  const serverSettings = yield* ServerSettings.ServerSettingsService;

  /**
   * Sums per key and cost kind; `key` names the expression each table groups by. `origins` is the
   * JSON list of allowed origins for a fleet read, or null for just this machine.
   */
  const summed = (
    key: { readonly raw: string; readonly daily: string },
    sinceMs: number,
    untilMs: number,
    origins: string | null,
  ) =>
    // A rolled-up day counts whole when any part of it is inside the window.
    NodeSqliteClient.readOnly(
      sql<SummedRow>`
        SELECT key, cost_kind, sum(turns) AS turns, sum(incomplete) AS incomplete,
          sum(uncached) AS uncached, sum(cached) AS cached, sum(cache_write) AS cache_write,
          sum(output) AS output, sum(reasoning) AS reasoning, sum(cost_micros) AS cost_micros,
          sum(partial_turns) AS partial_turns, sum(unpriced_turns) AS unpriced_turns
        FROM (
          SELECT ${sql.literal(key.raw)} AS key,
            cost_kind, 1 AS turns, usage_status <> 'complete' AS incomplete,
            uncached_input_tokens AS uncached, cached_input_tokens AS cached,
            cache_write_tokens AS cache_write, output_tokens AS output,
            reasoning_tokens AS reasoning, cost_micros, cost_partial AS partial_turns,
            cost_micros IS NULL AS unpriced_turns
          FROM (
            SELECT ${sql.literal(RAW_COLUMNS)} FROM usage_ledger_turns
            WHERE finished_at_ms >= ${sinceMs} AND finished_at_ms < ${untilMs}
              AND origin_author = ${author}
            ${
              origins === null
                ? sql``
                : sql`
              UNION ALL
              SELECT ${sql.literal(RAW_COLUMNS)} FROM fleet_usage_rows
              WHERE finished_at_ms >= ${sinceMs} AND finished_at_ms < ${untilMs}
                AND origin_author IN (SELECT value FROM json_each(${origins}))
            `
            }
          )
          UNION ALL
          SELECT ${sql.literal(key.daily)},
            cost_kind, turns, incomplete_usage_turns, uncached_input_tokens,
            cached_input_tokens, cache_write_tokens, output_tokens, reasoning_tokens,
            cost_micros, partial_cost_turns, unpriced_turns
          FROM (SELECT *, CAST(strftime('%s', day) AS INTEGER) * 1000 AS at_ms
            FROM usage_ledger_daily
            WHERE day >= strftime('%Y-%m-%d', ${sinceMs} / 1000, 'unixepoch')
              AND day <= strftime('%Y-%m-%d', ${untilMs} / 1000, 'unixepoch')
              AND ${origins === null ? sql`origin_author = ${author}` : sql`origin_author IN (SELECT value FROM json_each(${origins}))`})
        )
        GROUP BY key, cost_kind
      `,
    );

  const overview = Effect.fn("LedgerUsage.overview")(
    function* (query: FleetUsageQuery, scope: "local" | "fleet" = "local") {
      const untilMs = yield* Clock.currentTimeMillis;
      const sinceMs = Math.max(0, untilMs - FLEET_USAGE_PERIOD_MS[query.period]);
      // A list of strings always encodes.
      const origins =
        scope === "fleet"
          ? yield* encodeOrigins([
              author,
              ...(yield* NodeSqliteClient.readOnly(sharedUsageOrigins(sql))),
            ]).pipe(Effect.orDie)
          : null;
      const byGroup = groupRows(
        yield* summed(GROUP_COLUMNS[query.groupBy], sinceMs, untilMs, origins),
      );
      const bucketStart = BUCKET_START[query.bucket];
      const byBucket = groupRows(
        yield* summed({ raw: bucketStart, daily: bucketStart }, sinceMs, untilMs, origins),
      );

      const ranked = [...byGroup].toSorted(
        ([leftKey, left], [rightKey, right]) =>
          right.turns - left.turns || String(leftKey).localeCompare(String(rightKey)),
      );
      const totals = emptyAccumulator();
      for (const [, group] of ranked) addAccumulator(totals, group);
      const shown = ranked.slice(0, FLEET_USAGE_MAX_ROWS);
      const hidden = ranked.slice(FLEET_USAGE_MAX_ROWS);
      const rest = emptyAccumulator();
      for (const [, group] of hidden) addAccumulator(rest, group);
      const byAccount =
        query.groupBy === "account"
          ? byGroup
          : groupRows(yield* summed(GROUP_COLUMNS.account, sinceMs, untilMs, origins));
      const subscriptions = [...byAccount].flatMap(([key, group]) => {
        const cost = group.costs.get("subscription_equiv");
        if (key === null || cost === undefined) return [];
        return [
          {
            accountId: String(key),
            turns: cost.turns,
            valueMicros: cost.costMicros,
            partial: cost.partialTurns > 0 || cost.unpricedTurns > 0,
          },
        ];
      });
      const { accountPlanPrices } = yield* serverSettings.getSettings;

      return {
        sinceMs,
        untilMs,
        localMachine: author,
        totals: summaryOf(totals),
        rows: shown.map(([key, group]) => ({
          key: key === null ? null : String(key),
          ...summaryOf(group),
        })),
        rest: hidden.length === 0 ? null : { groups: hidden.length, ...summaryOf(rest) },
        points: [...byBucket]
          .map(([startMs, bucket]) => ({
            startMs: Math.max(0, Number(startMs)),
            ...summaryOf(bucket),
          }))
          .toSorted((left, right) => left.startMs - right.startMs),
        planValues: planValues(subscriptions, accountPlanPrices, untilMs - sinceMs),
      } satisfies FleetUsageOverview;
    },
    Effect.catchTags({
      SqlError: (cause) =>
        Effect.logWarning("usage-ledger.read-failed", { cause }).pipe(
          Effect.andThen(Effect.fail(new FleetUsageError({ reason: "storage" }))),
        ),
      ServerSettingsError: (cause) =>
        Effect.logWarning("usage-ledger.settings-read-failed", { cause }).pipe(
          Effect.andThen(Effect.fail(new FleetUsageError({ reason: "storage" }))),
        ),
    }),
  );

  return LedgerUsage.of({ overview });
});

export const layer = Layer.effect(LedgerUsage, make);
