import type { TaskAttemptHistory, TaskAttemptPage, TaskAttemptRole, TaskHandoffDelivery } from "@melonsmasher/noli-contracts";
import { taskAttemptBlocked } from "@melonsmasher/noli-presentation/timeline";

export type FleetAttempt = { machineId: string; serverId: string; history: TaskAttemptHistory };
export function attemptKey(row: FleetAttempt): string {
  return JSON.stringify([row.serverId, row.history.attempt.association.attempt_id]);
}
export function holdsWriter(history: TaskAttemptHistory): boolean {
  return history.admission.role === "writer" && !["stopped", "released"].includes(history.admission.state);
}
export function canStop(history: TaskAttemptHistory): boolean {
  return ["active", "stopping", "recovery_required"].includes(history.admission.state);
}
export const attemptRoleLabel: Record<TaskAttemptRole, string> = { writer: "Writer", reviewer: "Reviewer", researcher: "Researcher" };
export function admissionLabel(history: TaskAttemptHistory): string {
  if (history.attempt.phase === "compensated") return "Creation cancelled";
  // Failed or restart-interrupted work waits for Resume or Compensate; nothing is running it.
  // The reason itself is shown beside the attempt.
  if (taskAttemptBlocked(history)) return history.attempt.phase === "compensating" ? "Couldn't finish removing unused resources. Needs recovery" : "Needs recovery";
  if (history.attempt.phase === "compensating") return "Removing unused resources";
  switch (history.admission.state) {
    case "reserved": return "Starting";
    case "recovery_required": return "Needs recovery";
    case "stopping": return "Stopping";
    case "released": return "Inactive";
    case "stopped": return "Stopped";
    case "active": return "Running";
  }
}

export function canResumeAttempt(history: TaskAttemptHistory): boolean {
  return history.admission.state === "reserved" && !["compensating", "compensated"].includes(history.attempt.phase);
}
export function attemptRecoveryCommand(history: TaskAttemptHistory, action: "resume" | "compensate"): "tasks.resume" | "tasks.compensate" | null {
  if (action === "resume") return canResumeAttempt(history) ? "tasks.resume" : null;
  return ["active", "compensated"].includes(history.attempt.phase) ? null : "tasks.compensate";
}
export type PrimaryAttemptAction = "stop" | "resume" | "cancel" | "compensate" | "continue" | "history";
export function primaryAttemptAction(history: TaskAttemptHistory): PrimaryAttemptAction {
  if (history.attempt.phase === "compensated") return "history";
  if (history.attempt.phase === "compensating") return "compensate";
  switch (history.admission.state) {
    case "active": return "stop";
    case "reserved": return history.attempt.phase === "active" ? "resume" : "cancel";
    case "recovery_required": return "stop";
    case "stopped": return "continue";
    case "stopping":
    case "released": return "history";
  }
}
export function replaceAttemptPage(rows: FleetAttempt[], machineId: string, serverId: string, page: TaskAttemptPage, append: boolean): FleetAttempt[] {
  const byKey = new Map(rows.filter(row => append || row.machineId !== machineId).map(row => [attemptKey(row), row]));
  for (const history of page.attempts) {
    const row = { machineId, serverId, history };
    const key = attemptKey(row);
    const prior = byKey.get(key);
    if (!prior || history.admission.revision >= prior.history.admission.revision) byKey.set(key, row);
  }
  return [...byKey.values()].sort((left, right) => right.history.attempt.created_ms - left.history.attempt.created_ms || attemptKey(left).localeCompare(attemptKey(right)));
}

export function pendingHandoffs(row: FleetAttempt): TaskHandoffDelivery[] {
  return row.history.handoffs.filter(delivery => !delivery.peer_recorded && delivery.handoff.destination.association.attempt_id === row.history.attempt.association.attempt_id);
}
