import type { LiveState } from "@melonsmasher/noli-contracts";
import type { SubagentInfo } from "@melonsmasher/noli-contracts";
import { agentStartMs, agentStatus, agentTitle, isActive } from "./subagent-model";
import { isTaskWait } from "./task-waiting";

/** No observed foreground output, tool or turn progress for this long. */
export const STUCK_AFTER_MS = 5 * 60_000;

/** What keeps the session unsettled: background jobs, queued input, both, or nothing more specific. */
export type SettlingWait = "jobs" | "input" | "both" | "other";

export interface SettlingStatus {
  wait: SettlingWait;
  /** One line naming what keeps the session unsettled; never inferred beyond what was reported. */
  summary: string;
  /** What the reported state means for the conversation. */
  explanation: string;
  /** Running background jobs the user can cancel one by one. */
  jobs: NonNullable<LiveState["work"]>["jobs"];
  /** No progress for STUCK_AFTER_MS while still unsettled. */
  stuck: boolean;
  /** Quiet while something other than the agent's own background jobs is pending. Waiting on a job is expected, not a warning. */
  attention: boolean;
}

function plural(n: number, one: string, many = `${one}s`): string {
  return `${n} ${n === 1 ? one : many}`;
}

const observations = new WeakMap<LiveState, { age: number; received: number }>();

/**
 * Both timestamps originate on the server; elapsed time after receipt is local
 * and monotonic. `received` and `now` are readings of the host's monotonic
 * clock (desktop: `performance.now()`).
 */
export function observeProgress(live: LiveState, received: number): void {
  const progress = live.progress_ms;
  const observed = live.progress_observed_ms;
  if (progress == null || observed == null || observed < progress) {
    observations.delete(live);
    return;
  }
  observations.set(live, { age: observed - progress, received });
}

export function progressAge(live: LiveState, now: number): number | null {
  // Track these reactive fields even when the live object itself is unchanged.
  if (live.progress_ms == null || live.progress_observed_ms == null) return null;
  const observation = observations.get(live);
  return observation ? observation.age + Math.max(0, now - observation.received) : null;
}

const EXPLANATIONS: Record<SettlingWait, string> = {
  jobs: "The agent is waiting on background work and may continue when it finishes.",
  input: "OMP has queued input that may start another turn.",
  both: "The agent is waiting on background work, and queued input may start another turn.",
  other: "OMP still reports pending work.",
};

/**
 * Explains a finished turn whose native session is not settled yet, from the
 * bridge's work snapshot when available, else from `get_state` settlement fields.
 * Returns null when the thread is neither waiting nor settling.
 */
export function settlingStatus(activity: string | undefined, live: LiveState | null, now: number): SettlingStatus | null {
  if ((activity !== "settling" && activity !== "waiting") || !live || live.process !== "live") return null;
  const work = live.work;
  const native = live.session?.native_settlement;
  const background: string[] = [];
  const input: string[] = [];
  if (work) {
    if (work.jobs.length) background.push(`Waiting on ${plural(work.jobs.length, "background job")}`);
    if (work.undelivered_results) background.push(`${plural(work.undelivered_results, "finished job result")} not yet delivered`);
    if (work.hidden_queued) input.push(`${plural(work.hidden_queued, "queued message")} outside the chat`);
    const visible = work.queued - work.hidden_queued;
    if (visible > 0) input.push(plural(visible, "queued message"));
    if (work.admitted_submission) input.push("a submission is being admitted");
    if (!background.length && work.pending_async_work) background.push("Waiting on background work");
  } else if (native) {
    if (native.queued) input.push(plural(native.queued, "queued message"));
    if (native.pending_async_work) background.push("Waiting on background work");
  }
  const wait: SettlingWait = background.length ? (input.length ? "both" : "jobs") : input.length ? "input" : "other";
  const summary = [...background, ...input].join(" · ") || "the agent reports unsettled work";
  const age = progressAge(live, now);
  const stuck = age !== null && age >= STUCK_AFTER_MS;
  return {
    wait,
    summary: summary[0]!.toUpperCase() + summary.slice(1),
    explanation: EXPLANATIONS[wait],
    jobs: work?.jobs ?? [],
    stuck,
    attention: stuck && wait !== "jobs",
  };
}

export interface PendingWorkItem {
  id: string;
  kind: "subagent" | "command" | "background task";
  label: string;
  startedMs: number | null;
  jobId?: string;
  agent?: SubagentInfo;
}

export interface PendingWorkPresentation {
  title: string;
  items: PendingWorkItem[];
  waiting: boolean;
  explanation: string;
}

/** Native lifecycle and explicit waits only. No silence or intent-based inference. */
export function pendingBackgroundWork(activity: string | undefined, live: LiveState | null): PendingWorkPresentation | null {
  if (!live || live.process !== "live" || activity === "needs_input" || activity === "starting") return null;
  const explicitWait = live.running_tools.length > 0 && live.running_tools.every(tool => isTaskWait(tool.name, tool.arguments));
  // The banner is parked while the parent generates, even if its children keep running.
  if (live.work?.streaming || (!explicitWait && ["running", "compacting", "retrying"].includes(live.session?.activity ?? ""))) return null;
  const items: PendingWorkItem[] = [];
  const children = new Map<string, SubagentInfo>();
  for (const agent of [...(live.agent_controls?.agents ?? []), ...live.subagents]) children.set(agent.id, agent);
  const represented = new Set<string>();
  for (const job of live.work?.jobs ?? []) {
    const agent = job.agent_id ? children.get(job.agent_id) : undefined;
    if (job.agent_id) represented.add(job.agent_id);
    items.push({ id: `job:${job.id}`, kind: job.kind === "task" || job.agent_id ? "subagent" : job.kind === "bash" ? "command" : "background task",
      label: agent ? agentTitle(agent) : job.label.trim() || job.id, startedMs: job.started_ms || null, jobId: job.id });
  }
  for (const agent of children.values()) {
    if (agent.kind === "main" || agent.kind === "advisor" || !agent.live || represented.has(agent.id) || !isActive(agentStatus(agent))) continue;
    items.push({ id: `agent:${agent.id}`, kind: "subagent", label: agentTitle(agent), startedMs: agentStartMs(agent), agent });
  }
  if (explicitWait) {
    for (const tool of live.running_tools) {
      const args = tool.arguments && typeof tool.arguments === "object" ? tool.arguments as Record<string, unknown> : null;
      const command = typeof args?.command === "string" ? args.command.trim() : "";
      // A native wait is the join point, not an extra task when its dependencies are known.
      if (!command && items.length) continue;
      items.push({ id: `tool:${tool.call_id}`, kind: command ? "command" : "background task",
        label: command || tool.intent?.trim() || tool.name, startedMs: null });
    }
  }
  const pending = live.work?.pending_async_work || (live.work?.undelivered_results ?? 0) > 0 || live.session?.native_settlement?.pending_async_work;
  if (!items.length && !pending && !explicitWait) return null;
  items.sort((a, b) => Number(b.kind === "subagent") - Number(a.kind === "subagent"));
  const waiting = activity === "waiting" || activity === "settling" || explicitWait || !!pending;
  let title: string;
  if (items.length === 1) {
    const only = items[0]!;
    title = waiting ? `Waiting on ${only.kind} ${only.label}` : `Running: ${only.label}`;
  } else if (items.length) {
    const counts = new Map<PendingWorkItem["kind"], number>();
    for (const item of items) counts.set(item.kind, (counts.get(item.kind) ?? 0) + 1);
    const groups = [...counts].map(([kind, count]) => plural(count, kind));
    const joined = groups.length < 2 ? groups.join("") : `${groups.slice(0, -1).join(", ")} and ${groups.at(-1)}`;
    title = `${waiting ? "Waiting on" : "Running"} ${joined}`;
  } else title = "Waiting on background work";
  return { title, items, waiting, explanation: waiting
    ? "No action needed. The agent resumes when the work finishes."
    : "Running in the background; not blocking the agent." };
}

export function pendingWorkElapsed(startedMs: number | null, nowMs: number): string {
  if (startedMs === null) return "Start time unavailable";
  const seconds = Math.max(0, Math.floor((nowMs - startedMs) / 1000));
  const minutes = Math.floor(seconds / 60), hours = Math.floor(minutes / 60);
  return hours ? `${hours}h ${minutes % 60}m` : minutes ? `${minutes}m ${seconds % 60}s` : `${seconds}s`;
}
