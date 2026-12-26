import "~/index.css";

import type { FleetLedger, FleetLedgerGroup } from "@noli/client-runtime/state/fleet-ledger";
import { EnvironmentId, type FleetUsageSummary } from "@noli/contracts";
import { expect, it } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import { render } from "../../test/render";
import { LedgerUsageView } from "./LedgerUsage";

const summary = (fields: Partial<FleetUsageSummary>): FleetUsageSummary => ({
  turns: 1,
  incompleteUsageTurns: 0,
  tokens: { uncachedInput: 100, cachedInput: 0, cacheWrite: 0, output: 50, reasoning: null },
  costs: [],
  ...fields,
});

const laptop = EnvironmentId.make("laptop");
const machines = [{ environmentId: laptop, name: "laptop", kind: "laptop" }] as const;
const group = (key: string | null, fields: FleetUsageSummary): FleetLedgerGroup => ({
  key,
  sourceKey: key,
  environmentIds: [laptop],
  ...fields,
});

const cellsOf = (container: HTMLElement, selector: string, label: string) =>
  Array.from(
    Array.from(container.querySelectorAll(selector))
      .find((row) => row.firstElementChild?.textContent === label)
      ?.querySelectorAll("td") ?? [],
    (cell) => cell.textContent,
  );

const planValues: NonNullable<FleetLedger["planValues"]> = {
  accounts: [
    {
      accountId: "max",
      turns: 4,
      monthlyPriceUsd: 200,
      valueMicros: 460_000_000,
      ratio: 2.34,
      partial: false,
    },
    {
      accountId: "pro",
      turns: 2,
      monthlyPriceUsd: 20,
      valueMicros: 10_000_000,
      ratio: 0.51,
      partial: true,
    },
    {
      accountId: "plus",
      turns: 1,
      monthlyPriceUsd: 20,
      valueMicros: null,
      ratio: null,
      partial: true,
    },
  ],
  total: { monthlyPriceUsd: 240, valueMicros: 470_000_000, ratio: 1.96, partial: true },
};
const accountLabels: Record<string, string> = {
  max: "Claude Max",
  pro: "Codex Pro",
  plus: "Codex Plus",
};
const accountOf = (id: string) => ({ label: accountLabels[id] ?? id, driver: null });

it("shows an unknown cost as unknown, a partial one as a floor, an absent one as a dash, never $0", async () => {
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
  const ledger: FleetLedger = {
    sinceMs: 0,
    untilMs: 7 * 24 * 60 * 60 * 1000,
    periodMs: 7 * 24 * 60 * 60 * 1000,
    totals: summary({
      turns: 3,
      incompleteUsageTurns: 2,
      costs: [unpriced.costs[0]!, priced.costs[0]!],
    }),
    groups: [group("mystery-model", unpriced), group(null, priced)],
    rest: null,
    points: [{ startMs: 0, turns: 1 }],
  };
  await using screen = await render(
    <LedgerUsageView
      ledger={ledger}
      machines={machines}
      groupBy="model"
      nameOf={({ key }) => key}
      accountOf={accountOf}
    />,
    { router: false },
  );

  await expect.element(screen.getByText("2 turns have incomplete token counts.")).toBeVisible();
  await expect.element(screen.getByText("≥ means at least.")).toBeVisible();
  // Group, turns, tokens, API charges, subscription value.
  expect(cellsOf(screen.container, "tbody tr", "mystery-model")).toEqual([
    "mystery-model",
    "1",
    "150",
    "Unknown",
    "–",
  ]);
  // No turn in that group reported tokens either.
  expect(cellsOf(screen.container, "tbody tr", "Not recorded")).toEqual([
    "Not recorded",
    "2",
    "Unknown",
    "–",
    "≥$1.25",
  ]);
  expect(screen.container.textContent).not.toContain("$0");
});

it("joins each account's plan value to its row, a floor when partly priced, with the total", async () => {
  const subscription = summary({
    costs: [{ kind: "subscription_equiv", turns: 1, costMicros: 1_000_000, partial: false }],
  });
  const ledger: FleetLedger = {
    sinceMs: 0,
    untilMs: 30 * 24 * 60 * 60 * 1000,
    periodMs: 30 * 24 * 60 * 60 * 1000,
    totals: subscription,
    groups: [
      group("max", { ...subscription, turns: 4 }),
      group("pro", { ...subscription, turns: 2 }),
      group("plus", { ...subscription, turns: 1 }),
    ],
    rest: null,
    points: [{ startMs: 0, turns: 1 }],
    planValues,
  };
  await using screen = await render(
    <LedgerUsageView
      ledger={ledger}
      machines={machines}
      groupBy="account"
      nameOf={({ key }) => accountOf(key ?? "").label}
      accountOf={accountOf}
    />,
    { router: false },
  );

  await expect.element(screen.getByText("Claude Max")).toBeVisible();
  // The last two columns are the plan price and its multiple, uncapped beside a capped meter.
  const planCells = (label: string) => cellsOf(screen.container, "tr", label).slice(-2);
  expect(planCells("Claude Max")).toEqual(["$200.00", "2.3×"]);
  expect(planCells("Codex Pro")).toEqual(["$20.00", "≥0.5×"]);
  expect(planCells("Codex Plus")).toEqual(["$20.00", "Unknown"]);
  expect(planCells("All plans")).toEqual(["$240.00", "≥2.0×"]);
});

it("keeps plan value by account under another grouping, and names a machine left out", async () => {
  const subscription = summary({
    costs: [{ kind: "subscription_equiv", turns: 7, costMicros: 470_000_000, partial: true }],
    turns: 7,
  });
  const ledger: FleetLedger = {
    sinceMs: 0,
    untilMs: 30 * 24 * 60 * 60 * 1000,
    periodMs: 30 * 24 * 60 * 60 * 1000,
    totals: subscription,
    groups: [group("claude-opus", subscription)],
    rest: null,
    points: [{ startMs: 0, turns: 1 }],
    planValues,
  };
  await using screen = await render(
    <LedgerUsageView
      ledger={ledger}
      missing={["server"]}
      machines={machines}
      groupBy="model"
      nameOf={({ key }) => key}
      accountOf={accountOf}
    />,
    { router: false },
  );

  await expect.element(screen.getByText("Totals leave out server.")).toBeVisible();
  expect(screen.container.textContent).not.toContain("Plan / mo");
  const plans = screen.getByRole("region", { name: "Plan value" });
  await userEvent.click(plans.getByRole("button", { name: "Plan value by account" }));
  await expect.element(plans.getByText("Codex Pro")).toBeVisible();
});
