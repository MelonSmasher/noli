import type { Money, StatusChip, SubagentInfo, UsageTotals } from "@melonsmasher/noli-contracts";
import { addMoney, totalCost } from "@melonsmasher/noli-presentation/metrics";

/** OMP 18.8.6 status-line inputs; never substitute the active-window session_cost. */
export interface SessionCostMetrics {
  cost_total?: number | null;
  cost_task_results?: number | null;
  cost_advisors?: number | null;
  cost_subscription?: boolean | null;
  cost_advisor_subscription?: boolean | null;
}

export interface SessionCostParts {
  main: number | null;
  subagents: number | null;
  advisors: number | null;
  subscription: boolean | null;
  advisorSubscription: boolean | null;
  scope: string;
  gatewayManaged?: boolean;
}

function amount(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : null;
}

function metric(statuses: readonly StatusChip[], key: string): number | null {
  const text = statuses.find(status => status.key === key)?.text.trim();
  return text !== undefined && /^(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?$/i.test(text) ? amount(Number(text)) : null;
}

function booleanMetric(statuses: readonly StatusChip[], key: string): boolean | null {
  const text = statuses.find(status => status.key === key)?.text;
  return text === "true" ? true : text === "false" ? false : null;
}

/**
 * Exact OMP costSummary arithmetic: completed task results are already in total;
 * tree spend replaces (never adds to) that floor. The root's advisors are separate.
 * Focused children use only their own completed task results, not the root tree.
 */
export function sessionCostParts(options: {
  statuses?: readonly StatusChip[];
  childSelected?: boolean;
  selectedAgent?: (Pick<SubagentInfo, "id" | "agent"> & SessionCostMetrics) | null;
  gatewayManaged?: boolean;
}): SessionCostParts {
  const statuses = options.statuses ?? [];
  const child = options.childSelected === true;
  const selected = options.selectedAgent;
  if (options.gatewayManaged) return {
    main: null, subagents: null, advisors: null, subscription: null, advisorSubscription: null,
    scope: child ? selected ? `Selected agent ${selected.agent || selected.id}` : "Selected agent unavailable" : "Main conversation",
    gatewayManaged: true,
  };
  const total = child ? amount(selected?.cost_total) : metric(statuses, "noli.cost-total");
  const tasks = child ? amount(selected?.cost_task_results) : metric(statuses, "noli.cost-task-results");
  const tree = child ? tasks : metric(statuses, "noli.cost-subagents");
  return {
    main: total !== null && tasks !== null ? Math.max(0, total - tasks) : null,
    subagents: tasks !== null && tree !== null ? Math.max(tasks, tree) : null,
    advisors: child ? amount(selected?.cost_advisors) : metric(statuses, "noli.cost-advisors"),
    subscription: child ? typeof selected?.cost_subscription === "boolean" ? selected.cost_subscription : null : booleanMetric(statuses, "noli.cost-subscription"),
    advisorSubscription: child ? typeof selected?.cost_advisor_subscription === "boolean" ? selected.cost_advisor_subscription : null : booleanMetric(statuses, "noli.cost-advisor-subscription"),
    scope: child ? selected ? `Selected agent ${selected.agent || selected.id}` : "Selected agent unavailable" : "Main conversation",
  };
}

/** Footer amounts include all agents once. The bar shows one total; the tooltip keeps API charges and plan value apart. */
export function sessionCostSummary(parts: SessionCostParts, ledger?: UsageTotals | null): { total: Money; api: Money; plan: Money } {
  const unknown: Money = { usd: null, quality: "unknown", completeness: "unknown" };
  if (parts.gatewayManaged) {
    if (!ledger || parts.scope !== "Main conversation") return { total: unknown, api: unknown, plan: unknown };
    return { total: totalCost(ledger), api: ledger.api_charges_usd, plan: ledger.subscription_value_usd };
  }
  const observed = (usd: number | null): Money => usd === null ? unknown : { usd, quality: "estimated", completeness: "complete" };
  let api = observed(0), plan = observed(0);
  for (const [amount, subscription] of [[parts.main, parts.subscription], [parts.subagents, parts.subscription], [parts.advisors, parts.advisorSubscription]] as const) {
    if (amount === 0) continue;
    if (subscription === true) plan = addMoney(plan, observed(amount));
    else if (subscription === false) api = addMoney(api, observed(amount));
    else { api = addMoney(api, unknown); plan = addMoney(plan, unknown); }
  }
  return { total: totalCost({ api_charges_usd: api, subscription_value_usd: plan }), api, plan };
}
