// Pure presentation model for subagent rows. Statuses are derived only from
// lifecycle fields and exact tool signals; elapsed time, silence, and intent
// prose never imply waiting, and an unknown lifecycle is never shown as progress.
import type { SubagentInfo } from "@melonsmasher/noli-contracts";
import { isTaskWait } from "./task-waiting";

export type AgentStatus = "working" | "waiting_user" | "waiting_work" | "queued" | "done" | "failed" | "stopped" | "unknown";

const LABELS: Record<AgentStatus, string> = {
  working: "Working",
  waiting_user: "Waiting on you",
  waiting_work: "Waiting on work",
  queued: "Queued",
  done: "Done",
  failed: "Failed",
  stopped: "Stopped",
  unknown: "Unknown",
};
const SUMMARY_ORDER: readonly AgentStatus[] = ["waiting_user", "failed", "working", "waiting_work", "queued", "done", "stopped", "unknown"];

// Exact question/approval tool names, matched on the last namespace segment
// (`functions.ask`). Work waits reuse the task-waiting classifier; progress
// rows carry no tool arguments, so shell-based CI watches cannot be detected.
const USER_TOOLS: Record<string, true> = { ask: true, ask_user: true, ask_user_question: true, request_user_input: true };

function waiting(tool: string | null | undefined): "waiting_user" | "waiting_work" | null {
  if (!tool) return null;
  const name = tool.split(/[.:/]/).at(-1)!.toLowerCase();
  if (Object.hasOwn(USER_TOOLS, name)) return "waiting_user";
  return isTaskWait(tool, null) ? "waiting_work" : null;
}

/**
 * Terminal lifecycle wins over any live-looking field. While the root process
 * is stopped, nothing that still claims to run or queue can progress, so it is
 * Stopped rather than a moving indicator. `status` comes from progress
 * (`pending|running|completed|failed|aborted`) or the bridge lifecycle
 * (`running|idle|parked|terminated|unknown`); `state` is the bridge lifecycle.
 */
export function agentStatus(agent: Pick<SubagentInfo, "status" | "state" | "streaming" | "current_tool">, rootLive = true): AgentStatus {
  const status = agent.status.trim().toLowerCase();
  const state = agent.state ?? "unknown";
  if (status === "failed") return "failed";
  if (status === "completed") return "done";
  if (status === "aborted" || status === "terminated" || state === "terminated") return "stopped";
  let active: "working" | "queued" | null = null;
  if (state === "running" || agent.streaming) active = "working";
  else if (state === "idle" || state === "parked") return "done";
  else if (status === "running") active = "working";
  else if (status === "pending") active = "queued";
  else if (status === "idle" || status === "parked") return "done";
  if (!active) return "unknown";
  if (!rootLive) return "stopped";
  return active === "queued" ? "queued" : waiting(agent.current_tool?.trim()) ?? "working";
}

export function statusLabel(status: AgentStatus): string {
  return LABELS[status];
}

export function isActive(status: AgentStatus): boolean {
  return status === "working" || status === "waiting_user" || status === "waiting_work" || status === "queued";
}

function firstLine(text: string | null | undefined, max = 120): string {
  const line = text?.split("\n").map(part => part.trim()).find(Boolean) ?? "";
  return line.length > max ? `${line.slice(0, max - 1).trimEnd()}…` : line;
}

export function structuredReport(source: string | null | undefined): Record<string, unknown> | null {
  const text = source?.trim();
  if (!text?.startsWith("{") || !text.endsWith("}")) return null;
  try {
    const value: unknown = JSON.parse(text);
    return value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : null;
  } catch { return null; }
}

/** Compact report surfaces show prose, never the serialized structured payload. */
export function reportPreview(source: string | null | undefined, max = 280): string {
  const report = structuredReport(source);
  if (!report) return firstLine(source, max);
  const summary = typeof report.summary === "string" ? report.summary : "";
  const text = summary.trim() ? summary : Object.values(report).find((value): value is string => typeof value === "string" && !!value.trim());
  return firstLine(text, max) || "Structured report";
}

export function agentTitle(agent: SubagentInfo): string {
  return firstLine(agent.description) || firstLine(agent.task) || agent.agent.trim() || agent.id;
}

/**
 * One line explaining the row beyond its title; empty when nothing new is
 * known. Live tool/intent text is only shown while the agent can still act.
 */
export function agentDetail(agent: SubagentInfo, report?: string | null, rootLive = true): string {
  const title = agentTitle(agent);
  const status = agentStatus(agent, rootLive);
  const tool = agent.current_tool?.trim();
  const intent = firstLine(agent.last_intent);
  const candidates = isActive(status)
    ? [intent || (tool ? `Running ${tool}` : ""), firstLine(agent.task)]
    : [reportPreview(report, 120), intent, firstLine(agent.task)];
  return candidates.find(text => text && text !== title) ?? "";
}

/**
 * The agent's own short name (`QueueBulk`). A name equal to the agent's
 * definition is its type (`task`), so the id names it instead when it differs.
 */
export function agentName(agent: SubagentInfo): string {
  const name = agent.agent.trim();
  return !name || (name === agent.definition && agent.id !== name) ? agent.id : name;
}

/**
 * Roster-table text beside `agentName`: the newest thing known about the work,
 * never the name again. A running tool has its own cell, so it is not named here.
 */
export function agentActivity(agent: SubagentInfo, report?: string | null, rootLive = true): string {
  const name = agentName(agent);
  const intent = firstLine(agent.last_intent);
  const candidates = isActive(agentStatus(agent, rootLive))
    ? [intent, agentTitle(agent)]
    : [reportPreview(report, 120), intent, agentTitle(agent)];
  return candidates.find(text => text && text !== name) ?? "";
}

/** Spawn time in epoch milliseconds; the protocol defaults `created_at` to 0 when unobserved. */
export function agentStartMs(agent: Pick<SubagentInfo, "created_at">): number | null {
  return agent.created_at && agent.created_at > 0 ? agent.created_at : null;
}

/**
 * Applies a `subagents_changed` live event to a roster, as the server does:
 * `removed` ids leave first, then each row replaces the row with its id or is
 * appended. Returns a new array; unchanged rows keep their identity.
 */
export function applySubagentsChanged(rows: readonly SubagentInfo[], changed: readonly SubagentInfo[], removed: readonly string[] = []): SubagentInfo[] {
  const gone = removed.length ? new Set(removed) : null;
  const next = gone ? rows.filter(row => !gone.has(row.id)) : rows.slice();
  // A delta names a few rows of a roster that can hold thousands: index the
  // roster only when a scan per row would cost more than building the index.
  const index = changed.length > 16 ? new Map(next.map((row, at) => [row.id, at])) : null;
  for (const row of changed) {
    const at = index ? index.get(row.id) ?? -1 : next.findIndex(known => known.id === row.id);
    if (at >= 0) next[at] = row;
    else {
      index?.set(row.id, next.length);
      next.push(row);
    }
  }
  return next;
}

/** Sum adapter activity counters; model usage belongs exclusively to the Gateway ledger. */
export function agentTotals(agents: readonly SubagentInfo[]): { tools: number; duration: number } {
  const totals = { tools: 0, duration: 0 };
  for (const agent of agents) {
    totals.tools += agent.tool_count;
    totals.duration += agent.duration_ms;
  }
  return totals;
}

export function statusCounts(agents: readonly SubagentInfo[], rootLive = true): { status: AgentStatus; count: number }[] {
  const counts = new Map<AgentStatus, number>();
  for (const agent of agents) {
    const status = agentStatus(agent, rootLive);
    counts.set(status, (counts.get(status) ?? 0) + 1);
  }
  return SUMMARY_ORDER.filter(status => counts.has(status)).map(status => ({ status, count: counts.get(status)! }));
}

export function statusSummary(agents: readonly SubagentInfo[], rootLive = true): string {
  return statusCounts(agents, rootLive).map(({ status, count }) => `${count} ${LABELS[status].toLowerCase()}`).join(" · ") || "No agents";
}

/** Parent within this list; dangling or self parents make the row a root. */
function parentOf(agent: SubagentInfo, byId: ReadonlyMap<string, SubagentInfo>): string | null {
  const parent = agent.parent_id;
  return parent && parent !== agent.id && byId.has(parent) ? parent : null;
}

function index(agents: readonly SubagentInfo[]): Map<string, SubagentInfo> {
  const byId = new Map<string, SubagentInfo>();
  for (const agent of agents) if (!byId.has(agent.id)) byId.set(agent.id, agent);
  return byId;
}

/**
 * Preorder rows with depth, each agent at most once. Without `rootIds` the
 * whole forest is returned: true roots and orphans first, then any members of
 * parent cycles that no root reaches. With `rootIds`, only those agents and
 * their descendants, depths relative to each requested root.
 */
export function agentTree(agents: readonly SubagentInfo[], rootIds?: readonly string[]): { agent: SubagentInfo; depth: number }[] {
  const byId = index(agents);
  const children = new Map<string, SubagentInfo[]>();
  const roots: SubagentInfo[] = [];
  for (const agent of byId.values()) {
    const parent = parentOf(agent, byId);
    if (!parent) roots.push(agent);
    else {
      const list = children.get(parent);
      if (list) list.push(agent);
      else children.set(parent, [agent]);
    }
  }
  const rows: { agent: SubagentInfo; depth: number }[] = [];
  const seen = new Set<string>();
  const visit = (root: SubagentInfo) => {
    const stack: { agent: SubagentInfo; depth: number }[] = [{ agent: root, depth: 0 }];
    while (stack.length) {
      const row = stack.pop()!;
      if (seen.has(row.agent.id)) continue;
      seen.add(row.agent.id);
      rows.push(row);
      const kids = children.get(row.agent.id) ?? [];
      for (let i = kids.length - 1; i >= 0; i--) stack.push({ agent: kids[i]!, depth: row.depth + 1 });
    }
  };
  if (rootIds) {
    for (const id of rootIds) {
      const agent = byId.get(id);
      if (agent) visit(agent);
    }
    return rows;
  }
  for (const root of roots) visit(root);
  for (const agent of byId.values()) visit(agent);
  return rows;
}

/** Ancestors through the selected agent, outermost first, excluding the main session. */
export function breadcrumbPath(agents: readonly SubagentInfo[], id: string): SubagentInfo[] {
  const byId = index(agents);
  const path: SubagentInfo[] = [];
  const seen = new Set<string>();
  for (let agent = byId.get(id); agent && !seen.has(agent.id); ) {
    seen.add(agent.id);
    if (agent.kind !== "main") path.push(agent);
    const parent = parentOf(agent, byId);
    agent = parent ? byId.get(parent) : undefined;
  }
  return path.reverse();
}

/** Next/previous non-main agent sharing the same parent, wrapping; null without another sibling. */
export function siblingId(agents: readonly SubagentInfo[], id: string, direction: 1 | -1): string | null {
  const byId = index(agents);
  const agent = byId.get(id);
  if (!agent || agent.kind === "main") return null;
  const parent = parentOf(agent, byId);
  const siblings = [...byId.values()].filter(other => other.kind !== "main" && parentOf(other, byId) === parent);
  if (siblings.length < 2) return null;
  const at = siblings.indexOf(agent);
  return siblings[(at + direction + siblings.length) % siblings.length]!.id;
}

/**
 * Wall-clock span of a group in milliseconds. Active groups run to `now`;
 * finished groups end at their latest observed activity or start + duration.
 * Without any spawn time the longest single duration is the honest lower bound.
 */
export function groupTiming(agents: readonly SubagentInfo[], rootLive = true, now = Date.now()): { start: number | null; duration: number; active: boolean } {
  let start: number | null = null;
  let end = 0;
  let longest = 0;
  let active = false;
  for (const agent of agents) {
    active ||= isActive(agentStatus(agent, rootLive));
    longest = Math.max(longest, agent.duration_ms);
    const begin = agentStartMs(agent);
    if (begin !== null) {
      start = start === null ? begin : Math.min(start, begin);
      end = Math.max(end, begin + agent.duration_ms);
    }
    if (agent.last_activity && agent.last_activity > 0) end = Math.max(end, agent.last_activity);
  }
  if (start === null) return { start, duration: longest, active };
  const duration = active ? Math.max(0, now - start) : Math.max(0, end - start);
  return { start, duration: Math.max(duration, longest), active };
}
