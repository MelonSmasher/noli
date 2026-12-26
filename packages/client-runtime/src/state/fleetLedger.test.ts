import { EnvironmentId, type FleetUsageOverview, type FleetUsageSummary } from "@noli/contracts";
import { expect, it } from "vite-plus/test";

import { mergeLedgers } from "./fleetLedger.ts";

const DAY_MS = 24 * 60 * 60 * 1000;
const laptop = EnvironmentId.make("laptop");
const server = EnvironmentId.make("server");

const summary = (
  turns: number,
  costMicros: number | null,
  output: number | null = 10,
): FleetUsageSummary => ({
  turns,
  incompleteUsageTurns: output === null ? turns : 0,
  tokens: { uncachedInput: 100, cachedInput: null, cacheWrite: null, output, reasoning: null },
  costs: [{ kind: "subscription_equiv", turns, costMicros, partial: false }],
});

const overview = (fields: Partial<FleetUsageOverview>): FleetUsageOverview => ({
  sinceMs: 0,
  untilMs: 30.4375 * DAY_MS,
  localMachine: "author",
  totals: summary(0, null),
  rows: [],
  rest: null,
  points: [],
  ...fields,
});

const plan = (monthlyPriceUsd: number | null, valueMicros: number | null) => ({
  accounts: [
    {
      accountId: "plan",
      turns: 1,
      monthlyPriceUsd,
      valueMicros,
      ratio: null,
      partial: valueMicros === null,
    },
  ],
  total: null,
});

it("adds a project's turns up over machines, a floor where one could not price them", () => {
  const ledger = mergeLedgers(
    [
      {
        environmentId: laptop,
        overview: overview({
          totals: summary(5, 3_000_000),
          rows: [
            { key: "noli-here", ...summary(3, 3_000_000) },
            { key: null, ...summary(2, null, null) },
          ],
          points: [{ startMs: DAY_MS, ...summary(5, 3_000_000) }],
          planValues: plan(100, 80_000_000),
        }),
      },
      {
        environmentId: server,
        overview: overview({
          totals: summary(4, null),
          rows: [{ key: "noli-there", ...summary(4, null) }],
          rest: { groups: 7, ...summary(9, 1_000_000) },
          points: [
            { startMs: 0, ...summary(1, null) },
            { startMs: DAY_MS, ...summary(3, null) },
          ],
          // The same account, priced only on the laptop.
          planValues: plan(null, 20_000_000),
        }),
      },
    ],
    (_environmentId, key) => (key === null ? null : "noli"),
  );

  expect(ledger?.totals).toMatchObject({
    turns: 9,
    tokens: { uncachedInput: 200, cachedInput: null, output: 20 },
    costs: [{ kind: "subscription_equiv", turns: 9, costMicros: 3_000_000, partial: true }],
  });
  expect(ledger?.groups).toMatchObject([
    {
      key: "noli",
      sourceKey: "noli-here",
      environmentIds: [laptop, server],
      turns: 7,
      costs: [{ turns: 7, costMicros: 3_000_000, partial: true }],
    },
    // Unknown on its own stays unknown, never zero.
    { key: null, turns: 2, tokens: { output: null }, costs: [{ costMicros: null }] },
  ]);
  expect(ledger?.rest).toMatchObject({ groups: 7, turns: 9 });
  expect(ledger?.points).toEqual([
    { startMs: 0, turns: 1 },
    { startMs: DAY_MS, turns: 8 },
  ]);
  // One plan, paid once, against what it carried on both machines.
  expect(ledger?.planValues).toEqual({
    accounts: [
      {
        accountId: "plan",
        turns: 2,
        monthlyPriceUsd: 100,
        valueMicros: 100_000_000,
        ratio: 1,
        partial: false,
      },
    ],
    total: { monthlyPriceUsd: 100, valueMicros: 100_000_000, ratio: 1, partial: false },
  });
});

it("calls plan value a floor, with no total, beside a machine too old to report it", () => {
  const ledger = mergeLedgers(
    [
      {
        environmentId: laptop,
        overview: overview({ totals: summary(1, 50_000_000), planValues: plan(100, 50_000_000) }),
      },
      { environmentId: server, overview: overview({ totals: summary(1, 50_000_000) }) },
    ],
    (_environmentId, key) => key,
    { plan: 200 },
  );
  expect(ledger?.planValues).toMatchObject({
    accounts: [{ monthlyPriceUsd: 200, ratio: 0.25, partial: true }],
    total: null,
  });
});
