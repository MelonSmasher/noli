// The message dock owns every decision. A read-only timeline row that points at
// a pending prompt (a forge write awaiting approval) asks the dock to show that
// exact prompt through this registry; it never offers controls of its own.
import type { TimelineBody } from "@melonsmasher/noli-contracts";

type InputBody = Extract<TimelineBody, { kind: "input" }>;

/** One pending forge operation in one thread. */
export interface DockTarget { machineId: string; threadId: string; requestId: string; operationId: string }
export type DockReveal = { ok: true } | { ok: false; reason: string };
type Reveal = (target: DockTarget) => Promise<DockReveal>;

let current: Reveal | null = null;

/** Registers the mounted composer dock; the returned function unregisters it. */
export function provideInputDockReveal(reveal: Reveal): () => void {
  current = reveal;
  return () => { if (current === reveal) current = null; };
}

/** Shows, scrolls to and focuses exactly `target` in the dock, or says why it cannot. */
export function revealInputDock(target: DockTarget): Promise<DockReveal> {
  return current?.(target) ?? Promise.resolve({ ok: false, reason: "Open this thread to review the approval in its message dock." });
}

/** Whether `body` is exactly the targeted operation's prompt; nothing else may take focus for it. */
export function dockShows(body: InputBody | null | undefined, target: DockTarget): boolean {
  return body?.request_id === target.requestId && body.state === "live" && body.prompt.kind === "forge_approval"
    && body.prompt.approval.operation.identity.operation_id === target.operationId
    && body.prompt.approval.approval.binding.operation_id === target.operationId;
}

/** Why the composer cannot show `target` now, or null when it can. */
export function dockRevealBlocker(target: DockTarget, state: {
  open: { machineId: string; id: string } | null;
  child: boolean;
  editing: boolean;
  queued: InputBody | null;
}): string | null {
  if (!state.open || state.open.machineId !== target.machineId || state.open.id !== target.threadId) return "Open this thread to review the approval in its message dock.";
  if (state.child) return "Return to the main conversation to review this approval in the message dock.";
  if (state.editing) return "Finish or cancel editing the queued message to review this approval.";
  if (!dockShows(state.queued, target)) return "This approval is no longer waiting in the message dock.";
  return null;
}
