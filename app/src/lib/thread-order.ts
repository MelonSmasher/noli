import type { ThreadSummary } from "@melonsmasher/noli-contracts";

type OrderableThread = {
  key: string;
  thread: Pick<ThreadSummary, "activity" | "last_activity_ms">;
};
type Position = { working: boolean; activityMs: number; recency: number };

/** Client-session transition recency; initial snapshots use submission time. */
export class ThreadOrder {
  private positions = new Map<string, Position>();
  private next = 0;

  observe(row: OrderableThread, initial = false): boolean {
    const working = row.thread.activity === "running" || row.thread.activity === "starting";
    const previous = this.positions.get(row.key);
    const changed = previous
      ? previous.working !== working || row.thread.last_activity_ms > previous.activityMs
      : !initial;
    if (previous && previous.working === working && previous.activityMs === row.thread.last_activity_ms) return false;
    this.positions.set(row.key, {
      working,
      activityMs: row.thread.last_activity_ms,
      recency: changed ? ++this.next : previous?.recency ?? 0,
    });
    return changed;
  }

  remove(key: string): void {
    this.positions.delete(key);
  }

  sort<T extends OrderableThread>(rows: T[]): T[] {
    return [...rows].sort((a, b) => {
      const leftWorking = a.thread.activity === "running" || a.thread.activity === "starting";
      const rightWorking = b.thread.activity === "running" || b.thread.activity === "starting";
      return Number(leftWorking) - Number(rightWorking)
        || (this.positions.get(b.key)?.recency ?? 0) - (this.positions.get(a.key)?.recency ?? 0)
        || b.thread.last_activity_ms - a.thread.last_activity_ms
        || a.key.localeCompare(b.key);
    });
  }
}
