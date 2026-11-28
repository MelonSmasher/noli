export const TASK_DISMISS_DELAYS = [
  { seconds: 30, label: "30 seconds" },
  { seconds: 120, label: "2 minutes" },
  { seconds: 300, label: "5 minutes" },
  { seconds: 900, label: "15 minutes" },
  { seconds: 3600, label: "1 hour" },
  { seconds: 0, label: "Never" },
] as const;

/** Wall-clock milliseconds since the epoch, supplied by the host (desktop: `Date.now`). */
export type DismissalClock = () => number;

/**
 * Remaining time before a finished task list auto-dismisses. One instance per
 * app preserves observed completion times when the composer remounts or
 * changes threads.
 */
export class TaskDismissalTiming {
  private completedAt = new Map<string, number>();

  constructor(private readonly now: DismissalClock) {}

  /** Milliseconds left for `key`, or null while unfinished or when `seconds` is 0 (never). */
  remaining(key: string, finished: boolean, seconds: number) {
    if (!finished) {
      this.completedAt.delete(key);
      return null;
    }
    const now = this.now();
    const completedAt = this.completedAt.get(key) ?? now;
    this.completedAt.set(key, completedAt);
    return seconds === 0 ? null : Math.max(0, completedAt + seconds * 1_000 - now);
  }
}
