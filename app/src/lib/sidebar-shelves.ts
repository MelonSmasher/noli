import type { ThreadSummary } from "@melonsmasher/noli-contracts";
import { isSnoozed } from "./snooze";

/** Where a sidebar row sits: the main list or one of the collapsible shelves. */
export type Shelf = "active" | "working" | "waiting" | "snoozed" | "settled";

/** The optional shelves this device shows. Snoozed and Settled are always shown. */
export type ShelfOptions = { working: boolean; waiting: boolean };

type ShelvedThread = Pick<ThreadSummary, "activity" | "settlement" | "snoozed_until_ms" | "active_agent_count" | "waiting_agent_count">;

/** The thread, or one of its subagents, is waiting for the user's answer. */
export function needsInput(thread: Pick<ThreadSummary, "activity" | "waiting_agent_count">): boolean {
  return thread.activity === "needs_input" || (thread.waiting_agent_count ?? 0) > 0;
}

/**
 * A thread that needs input stays in the main list, whatever shelf it would
 * otherwise be on, so the question is noticed. Otherwise Snoozed and Settled
 * win, then the shelf matching the row's glyph: the clock (`waiting`, or
 * `settling` with no subagent left) is Waiting; running, starting or any
 * active subagent is Working. A shelf that is off leaves its rows in the main
 * list.
 */
export function shelfOf(thread: ShelvedThread, options: ShelfOptions, now: number): Shelf {
  if (needsInput(thread)) return "active";
  if (isSnoozed(thread, now)) return "snoozed";
  if (thread.settlement.settled) return "settled";
  const agents = (thread.active_agent_count ?? 0) > 0;
  if (thread.activity === "waiting" || (thread.activity === "settling" && !agents)) return options.waiting ? "waiting" : "active";
  if (options.working && (agents || thread.activity === "running" || thread.activity === "starting")) return "working";
  return "active";
}
