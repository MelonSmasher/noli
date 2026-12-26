/**
 * Several machines' usage ledgers as one. Each machine answers for its own turns only, so their
 * overviews add up without counting a turn twice. Unknown stays unknown: a cost no machine priced
 * is null, and a sum that leaves an unknown out is a floor.
 */
import {
  type EnvironmentId,
  FLEET_USAGE_MAX_ROWS,
  type FleetUsageCost,
  type FleetUsageCostKind,
  type FleetUsageOverview,
  type FleetUsagePlanValues,
  type FleetUsageSummary,
} from "@noli/contracts";
import { type AccountSubscriptionValue, planValues } from "@noli/shared/planValue";

export interface LedgerAnswer {
  readonly environmentId: EnvironmentId;
  readonly overview: FleetUsageOverview;
}

export interface FleetLedgerGroup extends FleetUsageSummary {
  /** Null when the turns did not record what the ledger groups by. */
  readonly key: string | null;
  /** The machines whose turns are in this group, in the order they were given. */
  readonly environmentIds: ReadonlyArray<EnvironmentId>;
  /** The id the first of those machines reported, before the caller's grouping. */
  readonly sourceKey: string | null;
}

export interface FleetLedger {
  readonly sinceMs: number;
  readonly untilMs: number;
  /** How long each machine's answer covers. Clocks differ, so it can be under `untilMs - sinceMs`. */
  readonly periodMs: number;
  readonly totals: FleetUsageSummary;
  /** Busiest first, at most `FLEET_USAGE_MAX_ROWS`. */
  readonly groups: ReadonlyArray<FleetLedgerGroup>;
  /** The groups past that cap, on any machine or here, summed. */
  readonly rest: (FleetUsageSummary & { readonly groups: number }) | null;
  readonly points: ReadonlyArray<{ readonly startMs: number; readonly turns: number }>;
  /** Absent when every machine is older than plan prices. */
  readonly planValues?: FleetUsagePlanValues;
}

const COST_ORDER: ReadonlyArray<FleetUsageCostKind | null> = [
  "api_estimate",
  "subscription_equiv",
  null,
];

const addKnown = (left: number | null, right: number | null) =>
  left === null ? right : right === null ? left : left + right;

const sumKnown = (values: ReadonlyArray<number | null>) =>
  values.reduce<number | null>(addKnown, null);

function sumCosts(costs: ReadonlyArray<FleetUsageCost>): FleetUsageCost[] {
  return COST_ORDER.flatMap((kind) => {
    const same = costs.filter((cost) => cost.kind === kind);
    if (same.length === 0) return [];
    const costMicros = sumKnown(same.map((cost) => cost.costMicros));
    return [
      {
        kind,
        turns: same.reduce((sum, cost) => sum + cost.turns, 0),
        costMicros,
        partial:
          same.some((cost) => cost.partial) ||
          (costMicros !== null && same.some((cost) => cost.costMicros === null)),
      },
    ];
  });
}

function sumSummaries(summaries: ReadonlyArray<FleetUsageSummary>): FleetUsageSummary {
  const tokens = (field: keyof FleetUsageSummary["tokens"]) =>
    sumKnown(summaries.map((summary) => summary.tokens[field]));
  return {
    turns: summaries.reduce((sum, summary) => sum + summary.turns, 0),
    incompleteUsageTurns: summaries.reduce((sum, summary) => sum + summary.incompleteUsageTurns, 0),
    tokens: {
      uncachedInput: tokens("uncachedInput"),
      cachedInput: tokens("cachedInput"),
      cacheWrite: tokens("cacheWrite"),
      output: tokens("output"),
      reasoning: tokens("reasoning"),
    },
    costs: sumCosts(summaries.flatMap((summary) => summary.costs)),
  };
}

/**
 * An account is one sign-in on every machine that holds it, so its value adds up while its price
 * counts once: `ownPrices` first, else the first machine that has one set. A machine older than
 * plan values has turns this cannot place on an account, so every value is then a floor and there
 * is no total.
 */
function mergePlanValues(
  answers: ReadonlyArray<LedgerAnswer>,
  periodMs: number,
  ownPrices: Readonly<Record<string, number>>,
): FleetUsagePlanValues | undefined {
  const reported = answers.flatMap(({ overview }) => overview.planValues ?? []);
  if (reported.length === 0) return undefined;
  const unplaced = answers.some(
    ({ overview }) =>
      overview.planValues === undefined &&
      overview.totals.costs.some((cost) => cost.kind === "subscription_equiv"),
  );
  const accounts = new Map<string, AccountSubscriptionValue>();
  const prices = new Map(Object.entries(ownPrices));
  for (const plan of reported.flatMap((values) => values.accounts)) {
    const held = accounts.get(plan.accountId);
    accounts.set(plan.accountId, {
      accountId: plan.accountId,
      turns: (held?.turns ?? 0) + plan.turns,
      valueMicros: addKnown(held?.valueMicros ?? null, plan.valueMicros),
      partial: unplaced || (held?.partial ?? false) || plan.partial,
    });
    if (plan.monthlyPriceUsd !== null && !prices.has(plan.accountId)) {
      prices.set(plan.accountId, plan.monthlyPriceUsd);
    }
  }
  const merged = planValues([...accounts.values()], Object.fromEntries(prices), periodMs);
  return unplaced ? { ...merged, total: null } : merged;
}

/**
 * Adds up the machines that answered. `groupKeyOf` names the group a machine's row belongs to, so
 * one project, model or account on several machines is one group. `ownPrices` are the plan prices
 * set on the machine this client belongs to, which win over the others'.
 */
export function mergeLedgers(
  answers: ReadonlyArray<LedgerAnswer>,
  groupKeyOf: (environmentId: EnvironmentId, key: string | null) => string | null,
  ownPrices: Readonly<Record<string, number>> = {},
): FleetLedger | null {
  if (answers.length === 0) return null;
  const members = new Map<
    string | null,
    {
      readonly sourceKey: string | null;
      readonly environmentIds: Set<EnvironmentId>;
      readonly summaries: FleetUsageSummary[];
    }
  >();
  const turnsByStart = new Map<number, number>();
  for (const { environmentId, overview } of answers) {
    for (const row of overview.rows) {
      const key = groupKeyOf(environmentId, row.key);
      let group = members.get(key);
      if (group === undefined) {
        group = { sourceKey: row.key, environmentIds: new Set(), summaries: [] };
        members.set(key, group);
      }
      group.environmentIds.add(environmentId);
      group.summaries.push(row);
    }
    for (const point of overview.points) {
      turnsByStart.set(point.startMs, (turnsByStart.get(point.startMs) ?? 0) + point.turns);
    }
  }
  const ranked = Array.from(members, ([key, group]): FleetLedgerGroup => ({
    key,
    sourceKey: group.sourceKey,
    environmentIds: [...group.environmentIds],
    ...sumSummaries(group.summaries),
  })).sort(
    (left, right) =>
      right.turns - left.turns || String(left.key).localeCompare(String(right.key), "en"),
  );
  const past = ranked.slice(FLEET_USAGE_MAX_ROWS);
  const rests = answers.flatMap(({ overview }) => overview.rest ?? []);
  const periodMs = Math.max(...answers.map(({ overview }) => overview.untilMs - overview.sinceMs));
  const plans = mergePlanValues(answers, periodMs, ownPrices);
  return {
    sinceMs: Math.min(...answers.map(({ overview }) => overview.sinceMs)),
    untilMs: Math.max(...answers.map(({ overview }) => overview.untilMs)),
    periodMs,
    totals: sumSummaries(answers.map(({ overview }) => overview.totals)),
    groups: ranked.slice(0, FLEET_USAGE_MAX_ROWS),
    rest:
      past.length === 0 && rests.length === 0
        ? null
        : {
            groups: past.length + rests.reduce((sum, rest) => sum + rest.groups, 0),
            ...sumSummaries([...past, ...rests]),
          },
    points: Array.from(turnsByStart, ([startMs, turns]) => ({ startMs, turns })).sort(
      (left, right) => left.startMs - right.startMs,
    ),
    ...(plans === undefined ? {} : { planValues: plans }),
  };
}
