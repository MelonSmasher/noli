import * as Schema from "effect/Schema";

import { NonNegativeInt } from "./baseSchemas.ts";

/**
 * Reads of the per-turn usage ledger: totals, one row per group and one point per time bucket
 * over a period. Costs were pinned when each turn was written and are never recomputed here. A
 * cost or token count no turn reported is null, which means unknown, never zero.
 */

export const FleetUsagePeriod = Schema.Literals(["24h", "7d", "30d", "90d", "365d"]);
export type FleetUsagePeriod = typeof FleetUsagePeriod.Type;

const HOUR_MS = 60 * 60 * 1000;
const DAY_MS = 24 * HOUR_MS;
export const FLEET_USAGE_PERIOD_MS: Record<FleetUsagePeriod, number> = {
  "24h": DAY_MS,
  "7d": 7 * DAY_MS,
  "30d": 30 * DAY_MS,
  "90d": 90 * DAY_MS,
  "365d": 365 * DAY_MS,
};

export const FleetUsageGroupBy = Schema.Literals([
  "machine",
  "project",
  "thread",
  "account",
  "model",
  "provider",
]);
export type FleetUsageGroupBy = typeof FleetUsageGroupBy.Type;

/** Buckets start on UTC boundaries; weeks start on Monday. */
export const FleetUsageBucket = Schema.Literals(["hour", "day", "week"]);
export type FleetUsageBucket = typeof FleetUsageBucket.Type;

export const FleetUsageCostKind = Schema.Literals(["api_estimate", "subscription_equiv"]);
export type FleetUsageCostKind = typeof FleetUsageCostKind.Type;

export const FleetUsageQuery = Schema.Struct({
  period: FleetUsagePeriod,
  groupBy: FleetUsageGroupBy,
  bucket: FleetUsageBucket,
}).check(
  // Past 90 days only daily rollups remain, so an hour has nothing to hold.
  Schema.makeFilter((query) => query.period !== "365d" || query.bucket !== "hour", {
    expected: "a day or week bucket for a 365 day period",
  }),
);
export type FleetUsageQuery = typeof FleetUsageQuery.Type;

const TokenCount = Schema.NullOr(NonNegativeInt);

export const FleetUsageTokens = Schema.Struct({
  uncachedInput: TokenCount,
  cachedInput: TokenCount,
  cacheWrite: TokenCount,
  output: TokenCount,
  reasoning: TokenCount,
});
export type FleetUsageTokens = typeof FleetUsageTokens.Type;

/** The cost of the turns of one kind; `kind` is null for turns whose account is not known here. */
export const FleetUsageCost = Schema.Struct({
  kind: Schema.NullOr(FleetUsageCostKind),
  turns: NonNegativeInt,
  /** In millionths of a US dollar; null when no turn of this kind has a known cost. */
  costMicros: Schema.NullOr(NonNegativeInt),
  /** Some turns are unpriced, or priced from incomplete counts: the true cost is higher. */
  partial: Schema.Boolean,
});
export type FleetUsageCost = typeof FleetUsageCost.Type;

const summaryFields = {
  turns: NonNegativeInt,
  /** Turns whose provider reported partial or no token counts. */
  incompleteUsageTurns: NonNegativeInt,
  tokens: FleetUsageTokens,
  costs: Schema.Array(FleetUsageCost),
};

export const FleetUsageSummary = Schema.Struct(summaryFields);
export type FleetUsageSummary = typeof FleetUsageSummary.Type;

/**
 * One group's usage. `key` is the machine's fleet author, a project, thread or account id, a
 * model, or a provider driver; null when the turn did not record it (rolled-up days keep no
 * thread or provider).
 */
export const FleetUsageRow = Schema.Struct({
  key: Schema.NullOr(Schema.String.check(Schema.isMaxLength(512))),
  ...summaryFields,
});
export type FleetUsageRow = typeof FleetUsageRow.Type;

export const FleetUsagePoint = Schema.Struct({
  startMs: NonNegativeInt,
  ...summaryFields,
});
export type FleetUsagePoint = typeof FleetUsagePoint.Type;

const PlanValueFields = {
  /** The monthly plan price set in settings, in US dollars; null when none is set. */
  monthlyPriceUsd: Schema.NullOr(Schema.Number.check(Schema.isFinite(), Schema.isGreaterThan(0))),
  /** Known subscription value over the period, in millionths of a dollar; null if none is known. */
  valueMicros: Schema.NullOr(NonNegativeInt),
  /**
   * The known value over the monthly price prorated to the period; null without a price or a
   * known value.
   */
  ratio: Schema.NullOr(Schema.Number.check(Schema.isFinite(), Schema.isGreaterThanOrEqualTo(0))),
  /** Some turns are unpriced or priced from incomplete counts: the true value and ratio are higher. */
  partial: Schema.Boolean,
};

/** What one subscription account's turns over the period would have cost at API prices. */
export const FleetUsagePlanValue = Schema.Struct({
  accountId: Schema.String.check(Schema.isMaxLength(512)),
  turns: NonNegativeInt,
  ...PlanValueFields,
});
export type FleetUsagePlanValue = typeof FleetUsagePlanValue.Type;

export const FleetUsagePlanValues = Schema.Struct({
  /** Accounts with subscription turns in the period, by known value, largest first. */
  accounts: Schema.Array(FleetUsagePlanValue),
  /** Over every account; null unless every account has a price. */
  total: Schema.NullOr(Schema.Struct(PlanValueFields)),
});
export type FleetUsagePlanValues = typeof FleetUsagePlanValues.Type;

export const FLEET_USAGE_MAX_ROWS = 200;

export const FleetUsageOverview = Schema.Struct({
  sinceMs: NonNegativeInt,
  untilMs: NonNegativeInt,
  /** This machine's fleet author, the `machine` key of its own turns. */
  localMachine: Schema.String,
  totals: FleetUsageSummary,
  /** The largest groups by turns, at most `FLEET_USAGE_MAX_ROWS`. */
  rows: Schema.Array(FleetUsageRow),
  /** The groups past the cap, summed, so the rows and this add up to the totals. */
  rest: Schema.NullOr(Schema.Struct({ groups: NonNegativeInt, ...summaryFields })),
  points: Schema.Array(FleetUsagePoint),
  /** Absent from servers older than plan prices. */
  planValues: Schema.optionalKey(FleetUsagePlanValues),
});
export type FleetUsageOverview = typeof FleetUsageOverview.Type;

export class FleetUsageError extends Schema.TaggedError<FleetUsageError>()("FleetUsageError", {
  reason: Schema.Literals(["storage"]),
}) {
  override get message(): string {
    return "The usage ledger could not be read.";
  }
}
