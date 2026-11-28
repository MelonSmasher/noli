import { describe, expect, test } from "bun:test";
import type { StatusChip, UsageTotals } from "@melonsmasher/noli-contracts";
import { sessionCostParts, sessionCostSummary } from "./session-cost";

function statuses(values: Record<string, number | boolean | string>): StatusChip[] {
  return Object.entries(values).map(([key, value]) => ({ key: `noli.${key}`, text: String(value) }));
}

const root = statuses({
  "cost-total": 16.79,
  "cost-task-results": 4.91,
  "cost-subagents": 4.91,
  "cost-advisors": 4.27,
  "cost-subscription": false,
  "cost-advisor-subscription": false,
});

describe("OMP-native cost decomposition", () => {
  test("completed task results are split out once and root advisors are a third part", () => {
    const parts = sessionCostParts({ statuses: root });
    expect(parts.main).toBeCloseTo(11.88, 12);
    expect(parts.subagents).toBe(4.91);
    expect(parts.advisors).toBe(4.27);
    expect(parts.main! + parts.subagents! + parts.advisors!).toBeCloseTo(21.06, 12);
  });

  test.each([
    [2.5, 1, 4, 1.5, 4],
    [2.5, 1, 0.25, 1.5, 1],
    [2.5, 1, 1, 1.5, 1],
    [0.25, 1, 1, 0, 1],
    [0, 0, 0, 0, 0],
  ])("total %s task floor %s tree %s yields own %s agents %s", (total, tasks, tree, main, agents) => {
    const parts = sessionCostParts({ statuses: statuses({ "cost-total": total, "cost-task-results": tasks, "cost-subagents": tree, "cost-advisors": 0 }) });
    expect(parts.main).toBe(main);
    expect(parts.subagents).toBe(agents);
    expect(parts.advisors).toBe(0);
  });

  test("a focused child uses its own lifetime inputs and task floor, never root metrics or roster sums", () => {
    const parts = sessionCostParts({ statuses: root, childSelected: true, selectedAgent: {
      id: "worker", agent: "Worker", cost_total: 1.75, cost_task_results: 0.5, cost_advisors: 0.125,
      cost_subscription: true, cost_advisor_subscription: false,
    } });
    expect(parts).toEqual({ main: 1.25, subagents: 0.5, advisors: 0.125, subscription: true, advisorSubscription: false, scope: "Selected agent Worker" });
  });

  test("unavailable child cost does not inherit the parent's known charge", () => {
    const selected = sessionCostParts({ statuses: root, childSelected: true, selectedAgent: { id: "child", agent: "Child" } });
    const missing = sessionCostParts({ statuses: root, childSelected: true, selectedAgent: null });
    for (const parts of [selected, missing]) {
      expect(parts.main).toBeNull();
      expect(parts.subagents).toBeNull();
      expect(parts.advisors).toBeNull();
    }
  });

  test("legacy active-window and progress cost fields cannot impersonate lifetime costs", () => {
    const parts = sessionCostParts({ statuses: statuses({ cost: 99, "cost-subagents": 8 }), childSelected: true,
      selectedAgent: { id: "child", agent: "Child", session_cost: 99, cost: 99 } as Parameters<typeof sessionCostParts>[0]["selectedAgent"],
    });
    expect(parts.main).toBeNull();
    expect(parts.subagents).toBeNull();
    expect(sessionCostParts({ statuses: statuses({ cost: 99, "cost-subagents": 8 }) }).main).toBeNull();
  });

  test.each(["", " ", "NaN", "Infinity", "-1", "0x10", "null", "true", "1.2 USD"])("invalid metric %j stays unknown instead of zero", text => {
    const parts = sessionCostParts({ statuses: statuses({ "cost-total": text, "cost-task-results": text, "cost-subagents": text, "cost-advisors": text }) });
    expect([parts.main, parts.subagents, parts.advisors]).toEqual([null, null, null]);
  });

  test("missing components remain unknown even when another component is present", () => {
    expect(sessionCostParts({ statuses: statuses({ "cost-total": 5, "cost-subagents": 2, "cost-advisors": 0 }) })).toMatchObject({ main: null, subagents: null, advisors: 0 });
    expect(sessionCostParts({ statuses: statuses({ "cost-total": 5, "cost-task-results": 1 }) })).toMatchObject({ main: 4, subagents: null, advisors: null });
  });


  test("managed Gateway zero-priced metrics never impersonate free or subscription native spend", () => {
    const zero = statuses({ "cost-total": 0, "cost-task-results": 0, "cost-subagents": 0, "cost-advisors": 0, "cost-subscription": false });
    const managed = sessionCostParts({ statuses: zero, gatewayManaged: true });
    expect(managed).toMatchObject({ main: null, subagents: null, advisors: null, subscription: null });
    expect(sessionCostParts({ statuses: zero }).main).toBe(0);
    const child = sessionCostParts({ childSelected: true, gatewayManaged: true, selectedAgent: { id: "c", agent: "C", cost_total: 0, cost_task_results: 0 } });
    expect(child.main).toBeNull();
  });
});

test("footer totals combine native main, agent and advisor costs without double counting", () => {
  const parts = sessionCostParts({ statuses: root });
  const summary = sessionCostSummary(parts);
  expect(summary.api.usd).toBeCloseTo(21.06, 12);
  expect(summary.plan.usd).toBe(0);
});

test("native plan usage and API advisors retain separate billing amounts", () => {
  const parts = sessionCostParts({ childSelected: true, selectedAgent: {
    id: "child", agent: "Child", cost_total: 3, cost_task_results: 1, cost_advisors: 0.25,
    cost_subscription: true, cost_advisor_subscription: false,
  } });
  const summary = sessionCostSummary(parts);
  expect(summary.api.usd).toBe(0.25);
  expect(summary.plan.usd).toBe(3);
  // The bar shows one figure: plan API-equivalent plus API charges.
  expect(summary.total.usd).toBeCloseTo(3.25, 12);
});

test("missing native cost and billing classifications do not become confirmed zero", () => {
  const summary = sessionCostSummary(sessionCostParts({ statuses: [] }));
  expect(summary.api.quality).toBe("partial");
  expect(summary.api.completeness).toBe("unknown");
  expect(summary.plan.completeness).toBe("unknown");
  expect(summary.total.completeness).toBe("unknown");
});

test("Gateway footer keeps ledger channels separate without borrowing the root for a selected child", () => {
  const ledger = {
    api_charges_usd: { usd: 2.15, quality: "reported", completeness: "complete" },
    subscription_value_usd: { usd: 3.44, quality: "estimated", completeness: "unknown" },
  } as UsageTotals;
  const rootSummary = sessionCostSummary(sessionCostParts({ gatewayManaged: true }), ledger);
  expect(rootSummary.api.usd).toBe(2.15);
  expect(rootSummary.plan.usd).toBe(3.44);
  expect(rootSummary.plan.completeness).toBe("unknown");
  expect(rootSummary.total.usd).toBeCloseTo(5.59, 12);
  expect(rootSummary.total.quality).toBe("estimated");
  const child = sessionCostSummary(sessionCostParts({ gatewayManaged: true, childSelected: true }), ledger);
  expect(child.api.usd).toBeNull();
  expect(child.plan.usd).toBeNull();
  expect(child.total.usd).toBeNull();
});
