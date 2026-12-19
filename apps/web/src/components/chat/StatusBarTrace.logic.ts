import { BRAILLE_CELL } from "@noli/shared/brand/braille";
import { TRACE_CELLS, TRACE_LEVEL_THRESHOLDS, meterColumnX } from "@noli/shared/brand/meter";

export const TRACE_COLUMNS = TRACE_CELLS * 2;

/** Assistant messages near the end of the thread worth checking for new streamed text. */
const SCANNED_MESSAGES = 8;

interface TraceMessage {
  readonly id: string;
  readonly role: string;
  readonly text: string;
}

/**
 * Characters the latest assistant messages gained since the last look. `lengths` holds each
 * message's last seen length and is rebuilt from the scanned tail, so it stays bounded. With
 * `seed`, current text counts as already seen (a thread opened mid-stream starts flat).
 */
export function countNewText(
  lengths: Map<string, number>,
  messages: readonly TraceMessage[],
  seed: boolean,
): number {
  let added = 0;
  const seen = new Map<string, number>();
  for (
    let index = messages.length - 1;
    index >= 0 && index >= messages.length - SCANNED_MESSAGES;
    index--
  ) {
    const message = messages[index]!;
    if (message.role !== "assistant") continue;
    const length = message.text.length;
    const previous = lengths.get(message.id) ?? (seed ? length : 0);
    added += Math.max(0, length - previous);
    seen.set(message.id, length);
  }
  lengths.clear();
  for (const [id, length] of seen) lengths.set(id, length);
  return added;
}

/** Dots a window of `chars` characters lights, 0-4. */
export function traceLevel(chars: number): number {
  let level = 0;
  for (const threshold of TRACE_LEVEL_THRESHOLDS) if (chars >= threshold) level++;
  return level;
}

/** The trace after one window: every column moves left and the window's level enters at the right. */
export function shiftTrace(levels: readonly number[], chars: number): number[] {
  return [...levels.slice(1), traceLevel(chars)];
}

export const emptyTrace = (): number[] => Array.from({ length: TRACE_COLUMNS }, () => 0);

const circle = (cx: number, cy: number, r: number) =>
  `M${cx - r} ${cy}a${r} ${r} 0 1 0 ${2 * r} 0a${r} ${r} 0 1 0 ${-2 * r} 0`;

/** One path of the lit dots: each column filled from the bottom row up to its level. */
export function tracePath(levels: readonly number[], r = BRAILLE_CELL.radius): string {
  let d = "";
  const rows = BRAILLE_CELL.rows;
  levels.forEach((level, column) => {
    for (let lit = 0; lit < level; lit++)
      d += circle(meterColumnX(column), rows[rows.length - 1 - lit]!, r);
  });
  return d;
}
