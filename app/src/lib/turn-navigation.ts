import type { TurnMark } from "@melonsmasher/noli-contracts";
import type { TimelineRow } from "@melonsmasher/noli-presentation/timeline";
import { humanText } from "./watch-wake";

export type TurnTarget = { id: string; preview: string };
export type TurnNavigation = { turns: readonly TurnTarget[]; current: number };
export const EMPTY_NAVIGATION: TurnNavigation = { turns: [], current: -1 };
const targets = new WeakMap<object, TurnTarget>();

function preview(text: string): string {
  return text.slice(0, 240).replace(/\s+/g, " ").trim() || "User message";
}

/** User-authored submissions only, never agent coordination or tool receipts. */
export function turnTarget(row: TimelineRow): TurnTarget | null {
  if (row.kind !== "message") return null;
  const body = row.item.body;
  const text = humanText(body);
  if (text === null) return null;
  if (row.annotation && row.annotation.userSubmission === undefined) return null;
  const cached = targets.get(row.item);
  if (cached?.id === row.id) return cached;
  const target = { id: row.id, preview: preview(text) };
  targets.set(row.item, target);
  return target;
}

/**
 * The server's marks for prompts before the loaded history (oldest first),
 * without those that earlier pages have since loaded as `loaded` turns.
 */
export function unloadedTurns(marks: readonly TurnMark[], loaded: readonly TurnTarget[]): TurnTarget[] {
  if (!marks.length) return [];
  const have = new Set(loaded.map((turn) => turn.id));
  return marks.filter((mark) => !have.has(mark.item_id)).map((mark) => ({ id: mark.item_id, preview: preview(mark.preview) }));
}

/** Keep the rail DOM bounded even when thousands of turns are loaded. */
export function minimapStops(count: number): number[] {
  const size = Math.min(count, 80);
  return Array.from({ length: size }, (_, index) => size <= 1 ? 0 : Math.round(index * (count - 1) / (size - 1)));
}
