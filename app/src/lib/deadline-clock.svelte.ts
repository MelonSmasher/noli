import { untrack } from "svelte";
import type { SurfaceVisibility } from "./surface";

/** Timer seam; tests pass a fake clock. */
export interface DeadlineTimers {
  now(): number;
  setTimeout(callback: () => void, delay: number): unknown;
  clearTimeout(id: unknown): void;
}
const systemTimers: DeadlineTimers = {
  now: () => Date.now(),
  setTimeout: (callback, delay) => setTimeout(callback, delay),
  clearTimeout: id => clearTimeout(id as ReturnType<typeof setTimeout>),
};
/** Browsers fire a longer timeout immediately; a capped wait rearms for the remainder. */
const MAX_TIMEOUT_MS = 2_147_483_647;

export interface DeadlineClock { readonly now: number }

/**
 * The current time, advanced exactly when the next of `deadlines` passes. One
 * timer at most, armed only while the surface is visible and some deadline is
 * still ahead; every tick rearms for the next one. Each (re)schedule reads the
 * real time first, so a deadline added after an idle period waits only for its
 * remainder, changing the entries never postpones an existing deadline, and an
 * already-passed deadline reads as expired at once. Showing the surface again
 * refreshes the time the same way. Call during component initialisation.
 */
export function deadlineClock(visible: SurfaceVisibility, deadlines: () => readonly number[], timers: DeadlineTimers = systemTimers): DeadlineClock {
  let now = $state(timers.now());
  // Bumped by every callback so the timer rearms even if the clock has not moved past the deadline yet.
  let fired = $state(0);
  $effect(() => {
    if (!visible()) return;
    // Tracked: every tick reschedules, even if the clock has not yet passed the deadline.
    const generation = fired;
    const pending = deadlines();
    // `now` is written, never tracked, here: only visibility, entries and ticks reschedule.
    const current = timers.now();
    untrack(() => { if (now !== current) now = current; });
    let next = Infinity;
    for (const deadline of pending) if (deadline > current && deadline < next) next = deadline;
    if (next === Infinity) return;
    const id = timers.setTimeout(() => { if (fired === generation) fired++; }, Math.min(next - current, MAX_TIMEOUT_MS));
    return () => timers.clearTimeout(id);
  });
  return { get now() { return now; } };
}
