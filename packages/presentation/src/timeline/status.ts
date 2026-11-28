import type { InputState, PromptState, TaskAttemptHistory, TaskSnapshotChange, ToolResultInfo } from "@melonsmasher/noli-contracts";
import type { ForgeOutcome } from "../forge/forge-change";
import type { MessageAnnotation } from "./communication";
import type { AgentStatus } from "./subagent-model";

// One status language for every timeline row (#315). Each operation maps its
// native states onto these six; the app draws one glyph per kind in one
// trailing slot, so a reader learns it once.

/** Where an operation stands. Identity icons never carry it. */
export type StatusKind = "running" | "waiting" | "done" | "failed" | "stopped" | "unknown";
export const STATUS_KINDS: readonly StatusKind[] = ["running", "waiting", "done", "failed", "stopped", "unknown"];

/** Fallback wording for a glyph whose row has no sentence of its own. */
export const STATUS_TEXT: Readonly<Record<StatusKind, string>> = {
  running: "In progress", waiting: "Waiting", done: "Done", failed: "Failed", stopped: "Stopped", unknown: "Outcome unknown",
};

/** A tool call: live, waiting on another task, or settled by its result. */
export function toolStatus(tool: { result?: Pick<ToolResultInfo, "is_error" | "interruption"> | null; running: boolean; waiting?: boolean }): StatusKind {
  if (tool.result) return tool.result.interruption ? "stopped" : tool.result.is_error ? "failed" : "done";
  if (tool.running) return tool.waiting ? "waiting" : "running";
  // Recorded without a result and no longer running: nothing says it finished.
  return "unknown";
}

/** A user shell command; a missing exit code was never reported. */
export function bashStatus(exitCode: number | null | undefined): StatusKind {
  return exitCode == null ? "unknown" : exitCode === 0 ? "done" : "failed";
}

/** A forge write, from its approval and journal state (see forge-change.ts). */
export const FORGE_STATUS: Readonly<Record<ForgeOutcome, StatusKind>> = {
  awaiting: "waiting", approved: "running", sending: "running", confirmed: "done", unknown: "unknown",
  failed: "failed", conflict: "failed", denied: "stopped", cancelled: "stopped", revoked: "stopped", expired: "stopped",
};

type AttemptState = { admission: Pick<TaskAttemptHistory["admission"], "state">; attempt: Pick<TaskAttemptHistory["attempt"], "phase" | "blocked_reason"> };
/**
 * An unfinished attempt the server recorded as blocked: its creation failed, or a
 * restart interrupted creation or compensation. No executor is advancing it; it
 * waits for Resume or Compensate.
 */
export function taskAttemptBlocked(history: AttemptState): boolean {
  if (!history.attempt.blocked_reason || history.attempt.phase === "compensated") return false;
  return history.attempt.phase === "compensating" || (history.admission.state !== "released" && history.admission.state !== "stopped");
}

/** A task attempt, from its admission and provisioning saga. */
export function taskAttemptStatus(history: AttemptState): StatusKind {
  if (history.attempt.phase === "compensated") return "stopped";
  if (taskAttemptBlocked(history)) return "waiting";
  if (history.attempt.phase === "compensating") return "running";
  switch (history.admission.state) {
    case "reserved": case "active": case "stopping": return "running";
    case "recovery_required": return "waiting";
    case "released": return "done";
    case "stopped": return "stopped";
  }
}

/** A sub-agent, from its observed status. Queued agents wait for a slot. */
export const SUBAGENT_STATUS: Readonly<Record<AgentStatus, StatusKind>> = {
  working: "running", waiting_user: "waiting", waiting_work: "waiting", queued: "waiting",
  done: "done", failed: "failed", stopped: "stopped", unknown: "unknown",
};

/** One glyph for many operations: what needs the reader first, done only when nothing else applies. */
export function groupStatus(kinds: readonly StatusKind[]): StatusKind {
  for (const kind of ["waiting", "running", "failed", "unknown", "done"] as const) if (kinds.includes(kind)) return kind;
  return kinds.length ? "stopped" : "unknown";
}

/** A CI run or job. GitHub reports `conclusion` once completed; GitLab only `status`. */
export function ciStatus(status: string, conclusion?: string | null): StatusKind {
  switch (conclusion || status) {
    case "success": case "passed": case "neutral": return "done";
    case "failure": case "failed": case "error": case "timed_out": case "startup_failure": return "failed";
    case "canceled": case "cancelled": case "skipped": return "stopped";
    case "manual": case "waiting": case "waiting_for_resource": case "scheduled": case "created": case "pending": case "queued": case "requested": case "action_required": return "waiting";
    case "running": case "in_progress": case "preparing": return "running";
    default: return "unknown";
  }
}

/** A question or approval asked of the user. */
export function inputStatus(state: InputState): StatusKind {
  return state === "live" ? "waiting" : state === "answered" ? "done" : "stopped";
}

/** A prompt still on its way, or one that never arrived; a sent prompt shows no glyph. */
export function promptStatus(state: Exclude<PromptState, "sent">): StatusKind {
  switch (state) {
    case "pending": case "delivering": return "running";
    case "failed": return "failed";
    case "cancelled": return "stopped";
    case "unknown": return "unknown";
  }
}

/** A message between agents. */
export function receiptStatus(receipt: NonNullable<MessageAnnotation["receipt"]>): StatusKind {
  switch (receipt) {
    case "sending": return "running";
    case "queued": return "waiting";
    case "delivered": case "saved": return "done";
    case "failed": return "failed";
    case "partial": case "unknown": return "unknown";
  }
}

type Receipt = NonNullable<MessageAnnotation["receipt"]>;
/**
 * One glyph for an exchange between agents: its receipts' group status, named
 * by what needs the reader ("Couldn't deliver 2 messages"). Null without receipts.
 */
export function exchangeStatus(receipts: readonly Receipt[]): { status: StatusKind; label: string } | null {
  if (!receipts.length) return null;
  const count = (kind: Receipt) => receipts.filter(receipt => receipt === kind).length;
  const messages = (n: number) => n === 1 ? "1 message" : `${n} messages`;
  const [sending, failed, partial, unknown, queued] = (["sending", "failed", "partial", "unknown", "queued"] as const).map(count);
  const parts = [
    sending ? `Sending ${messages(sending)}` : "",
    failed ? `Couldn't deliver ${messages(failed)}` : "",
    partial ? `Only some recipients received ${messages(partial)}` : "",
    unknown ? `${messages(unknown)} may not have been delivered` : "",
    queued ? `${messages(queued)} waiting to be received` : "",
  ].filter(Boolean);
  return { status: groupStatus(receipts.map(receiptStatus)), label: parts.join(". ") || (count("saved") === receipts.length ? "Saved" : "Delivered") };
}

/** An observed change to a task's issue: done, unless Noli lost sight of it. */
export function taskSnapshotStatus(change: Pick<TaskSnapshotChange, "notice">): StatusKind {
  return change.notice.lifecycle.some(kind => kind === "unavailable" || kind === "permission_lost") ? "unknown" : "done";
}
