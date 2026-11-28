import { expect, test } from "bun:test";
import { FORGE_STATUS, STATUS_KINDS, SUBAGENT_STATUS, bashStatus, ciStatus, exchangeStatus, groupStatus, inputStatus, promptStatus, receiptStatus, taskAttemptBlocked, taskAttemptStatus, taskSnapshotStatus, toolStatus } from "./status";

test("an agent exchange shows one glyph named by what needs the reader", () => {
  expect(exchangeStatus([])).toBeNull();
  expect(exchangeStatus(["delivered", "saved"])).toEqual({ status: "done", label: "Delivered" });
  expect(exchangeStatus(["saved"])).toEqual({ status: "done", label: "Saved" });
  expect(exchangeStatus(["delivered", "sending"])).toEqual({ status: "running", label: "Sending 1 message" });
  expect(exchangeStatus(["failed", "failed", "unknown", "delivered"])).toEqual({ status: "failed", label: "Couldn't deliver 2 messages. 1 message may not have been delivered" });
  expect(exchangeStatus(["partial", "queued"])).toEqual({ status: "waiting", label: "Only some recipients received 1 message. 1 message waiting to be received" });
});

test("a tool maps its live, waiting and settled states", () => {
  expect(toolStatus({ result: null, running: true })).toBe("running");
  expect(toolStatus({ result: null, running: true, waiting: true })).toBe("waiting");
  expect(toolStatus({ result: { is_error: false }, running: false })).toBe("done");
  expect(toolStatus({ result: { is_error: true }, running: false })).toBe("failed");
  expect(toolStatus({ result: { is_error: true, interruption: "started" }, running: false })).toBe("stopped");
  expect(toolStatus({ result: { is_error: true, interruption: "not_started" }, running: false })).toBe("stopped");
  // A result outranks a stale live entry; no result and no live entry is not success.
  expect(toolStatus({ result: { is_error: false }, running: true })).toBe("done");
  expect(toolStatus({ result: null, running: false })).toBe("unknown");
});

test("a shell command is done only with exit code 0", () => {
  expect([bashStatus(0), bashStatus(1), bashStatus(130), bashStatus(null), bashStatus(undefined)]).toEqual(["done", "failed", "failed", "unknown", "unknown"]);
});

test("every forge write outcome has a status", () => {
  expect(FORGE_STATUS).toEqual({
    awaiting: "waiting", approved: "running", sending: "running", confirmed: "done", unknown: "unknown",
    failed: "failed", conflict: "failed", denied: "stopped", cancelled: "stopped", revoked: "stopped", expired: "stopped",
  });
});

test("a task attempt maps its admission, with the saga's removal phases first", () => {
  const attempt = (state: string, phase = "active", blocked_reason: string | null = null) => taskAttemptStatus({ admission: { state }, attempt: { phase, blocked_reason } } as never);
  expect(["reserved", "active", "stopping", "recovery_required", "released", "stopped"].map(state => attempt(state))).toEqual(["running", "running", "running", "waiting", "done", "stopped"]);
  expect(attempt("stopped", "compensating")).toBe("running");
  expect(attempt("active", "compensated")).toBe("stopped");
});

test("a blocked, unfinished attempt waits for recovery instead of spinning", () => {
  const attempt = (state: string, phase: string, blocked_reason: string | null) => ({ admission: { state }, attempt: { phase, blocked_reason } }) as never;
  // task_resume recorded a failed creation; startup marked creation and compensation interrupted.
  const failedCreation = attempt("reserved", "worktree", "Creating the worktree failed: path exists");
  const interruptedCreation = attempt("reserved", "thread", "Interrupted by a server restart. Resume or compensate it.");
  const interruptedCompensation = attempt("stopped", "compensating", "Interrupted by a server restart. Resume or compensate it.");
  // task_compensate records a refusal to remove a worktree that holds work (the server's own message).
  const refusedCompensation = attempt("reserved", "compensating", "The task worktree has files to preserve. Compensation left it untouched.");
  for (const history of [failedCreation, interruptedCreation, interruptedCompensation, refusedCompensation]) {
    expect(taskAttemptBlocked(history)).toBe(true);
    expect(taskAttemptStatus(history)).toBe("waiting");
  }
  // A compensation in progress, with no reason recorded, still runs.
  expect(taskAttemptStatus(attempt("reserved", "compensating", null))).toBe("running");
  // Finished attempts keep their outcome; a compensated attempt stays stopped.
  expect(taskAttemptStatus(attempt("reserved", "compensated", "Creating the worktree failed"))).toBe("stopped");
  expect(taskAttemptStatus(attempt("released", "active", "Old failure"))).toBe("done");
  expect(taskAttemptBlocked(attempt("reserved", "thread", null))).toBe(false);
});

test("every sub-agent status maps, and queued agents wait", () => {
  expect(SUBAGENT_STATUS).toEqual({ working: "running", waiting_user: "waiting", waiting_work: "waiting", queued: "waiting", done: "done", failed: "failed", stopped: "stopped", unknown: "unknown" });
});

test("CI runs and jobs map GitLab statuses and GitHub conclusions", () => {
  expect(["success", "failed", "canceled", "skipped", "manual", "pending", "created", "scheduled", "waiting_for_resource", "running", "preparing"].map(status => ciStatus(status)))
    .toEqual(["done", "failed", "stopped", "stopped", "waiting", "waiting", "waiting", "waiting", "waiting", "running", "running"]);
  expect(["queued", "in_progress", "waiting", "requested"].map(status => ciStatus(status))).toEqual(["waiting", "running", "waiting", "waiting"]);
  expect(["success", "failure", "cancelled", "timed_out", "startup_failure", "action_required", "neutral", "stale"].map(conclusion => ciStatus("completed", conclusion)))
    .toEqual(["done", "failed", "stopped", "failed", "failed", "waiting", "done", "unknown"]);
  expect(ciStatus("completed")).toBe("unknown");
});

test("inputs, prompts, receipts and task snapshots map to the same states", () => {
  expect((["live", "answered", "cancelled", "expired"] as const).map(inputStatus)).toEqual(["waiting", "done", "stopped", "stopped"]);
  expect((["pending", "delivering", "failed", "cancelled", "unknown"] as const).map(promptStatus)).toEqual(["running", "running", "failed", "stopped", "unknown"]);
  expect((["sending", "queued", "delivered", "saved", "failed", "partial", "unknown"] as const).map(receiptStatus)).toEqual(["running", "waiting", "done", "done", "failed", "unknown", "unknown"]);
  const snapshot = (...lifecycle: string[]) => taskSnapshotStatus({ notice: { lifecycle } } as never);
  expect([snapshot("changed"), snapshot("closed"), snapshot("unavailable"), snapshot("changed", "permission_lost")]).toEqual(["done", "done", "unknown", "unknown"]);
});

test("a group shows what needs the reader first", () => {
  expect(groupStatus(["done", "failed", "waiting", "running"])).toBe("waiting");
  expect(groupStatus(["done", "running", "failed"])).toBe("running");
  expect(groupStatus(["done", "failed", "stopped"])).toBe("failed");
  expect(groupStatus(["done", "stopped"])).toBe("done");
  expect(groupStatus(["stopped", "stopped"])).toBe("stopped");
  expect(groupStatus([])).toBe("unknown");
  expect(STATUS_KINDS).toEqual(["running", "waiting", "done", "failed", "stopped", "unknown"]);
});
