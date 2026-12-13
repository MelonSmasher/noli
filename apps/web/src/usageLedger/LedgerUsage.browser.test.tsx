import "~/index.css";

import type { FleetUsageOverview, FleetUsageSummary } from "@noli/contracts";
import { expect, it } from "vite-plus/test";

import { render } from "../../test/render";
import { LedgerUsageView } from "./LedgerUsage";

const summary = (fields: Partial<FleetUsageSummary>): FleetUsageSummary => ({
  turns: 1,
  incompleteUsageTurns: 0,
  tokens: { uncachedInput: 100, cachedInput: 0, cacheWrite: 0, output: 50, reasoning: null },
  costs: [],
  ...fields,
});

it("shows an unpriced cost as unknown and a partly priced one as a floor, never $0", async () => {
  const unpriced = summary({
    costs: [{ kind: "api_estimate", turns: 1, costMicros: null, partial: false }],
  });
  const priced = summary({
    turns: 2,
    tokens: {
      uncachedInput: null,
      cachedInput: null,
      cacheWrite: null,
      output: null,
      reasoning: null,
    },
    incompleteUsageTurns: 2,
    costs: [{ kind: "subscription_equiv", turns: 2, costMicros: 1_250_000, partial: true }],
  });
  const overview: FleetUsageOverview = {
    sinceMs: 0,
    untilMs: 7 * 24 * 60 * 60 * 1000,
    localMachine: "author-1",
    totals: summary({
      turns: 3,
      incompleteUsageTurns: 2,
      costs: [unpriced.costs[0]!, priced.costs[0]!],
    }),
    rows: [
      { key: "mystery-model", ...unpriced },
      { key: null, ...priced },
    ],
    rest: null,
    points: [{ startMs: 0, ...unpriced }],
  };
  await using screen = await render(
    <LedgerUsageView overview={overview} labelOf={(key) => key ?? "Not recorded"} />,
    { router: false },
  );

  await expect.element(screen.getByText("2 turns have incomplete token counts.")).toBeVisible();
  const cellsOf = (label: string) =>
    Array.from(screen.container.querySelectorAll("tbody tr"))
      .find((row) => row.firstElementChild?.textContent === label)
      ?.querySelectorAll("td") ?? [];
  // Group, turns, tokens, API charges, subscription value.
  expect(Array.from(cellsOf("mystery-model"), (cell) => cell.textContent)).toEqual([
    "mystery-model",
    "1",
    "150",
    "Unknown",
    "",
  ]);
  // No turn in that group reported tokens either.
  expect(Array.from(cellsOf("Not recorded"), (cell) => cell.textContent)).toEqual([
    "Not recorded",
    "2",
    "Unknown",
    "",
    "At least $1.25",
  ]);
  expect(screen.container.textContent).not.toContain("$0");
});
