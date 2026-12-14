import { BRAILLE_CELL } from "./braille";

/**
 * Braille instruments: rows of cells whose dots light column by column, so `cells` cells read at
 * `2 * cells` columns of resolution. Dot positions come from `BRAILLE_CELL`; cells sit edge to
 * edge, so every column is one even pitch apart.
 */
export const COLUMN_PITCH = BRAILLE_CELL.columns[1] - BRAILLE_CELL.columns[0];

/** x of column `column` in a row of cells. */
export function meterColumnX(column: number): number {
  return BRAILLE_CELL.columns[0] + column * COLUMN_PITCH;
}

/**
 * Lit columns for a 0-100 value. Any use shows one column and anything short of full leaves the
 * last one dark, so neither empty nor full is claimed by rounding.
 */
export function meterLitColumns(percent: number, columns: number): number {
  if (!(percent > 0) || columns <= 0) return 0;
  if (percent >= 100) return columns;
  const lit = Math.round((percent / 100) * columns);
  return Math.min(columns - 1, Math.max(1, lit));
}

/** The column a mark at `percent` replaces. */
export function meterMarkColumn(percent: number, columns: number): number {
  return Math.min(columns - 1, Math.max(0, Math.floor((percent / 100) * columns)));
}

/**
 * Splits `columns` between shares by largest remainder. Every positive share keeps at least one
 * column (taken from the widest) so a sliver is never rounded out of sight.
 */
export function meterShareColumns(values: readonly number[], columns: number): number[] {
  const total = values.reduce((sum, value) => sum + Math.max(0, value), 0);
  if (total <= 0 || columns <= 0) return values.map(() => 0);
  const exact = values.map((value) => (Math.max(0, value) / total) * columns);
  const out = exact.map(Math.floor);
  const order = exact
    .map((value, index) => ({ index, rest: value - Math.floor(value) }))
    .toSorted((a, b) => b.rest - a.rest);
  for (let left = columns - out.reduce((sum, n) => sum + n, 0), at = 0; left > 0; left--, at++)
    out[order[at % order.length]!.index]! += 1;
  for (let index = 0; index < out.length; index++) {
    if (values[index]! <= 0 || out[index]! > 0) continue;
    const widest = out.indexOf(Math.max(...out));
    if (out[widest]! <= 1) break;
    out[widest]! -= 1;
    out[index] = 1;
  }
  return out;
}

/** The diff stat bar: five cells split between additions and deletions. */
export const DIFF_STAT_CELLS = 5;

export function diffStatSplit(
  additions: number,
  deletions: number,
  columns = DIFF_STAT_CELLS * 2,
): { readonly additions: number; readonly deletions: number } {
  const [added = 0, deleted = 0] = meterShareColumns([additions, deletions], columns);
  return { additions: added, deletions: deleted };
}

/**
 * The effort picker's stepped meter, one cell per level from off to the top: `⠀ ⣀ ⣤ ⣶ ⣿`, filled
 * from the bottom row up.
 */
export const EFFORT_METER_PATTERNS = ["⠀", "⣀", "⣤", "⣶", "⣿"] as const;

/** The meter step for a brain rank (0-6): minimal and low share the bottom row, xhigh and max the full cell. */
export function effortMeterStep(rank: number): number {
  return [0, 1, 1, 2, 3, 4, 4][Math.max(0, Math.min(6, rank))]!;
}

/**
 * The skeleton's dot matrix: unlit dots on the braille pitch with a band of lit dots stepping
 * across, revealed only once loading has lasted `SKELETON_REVEAL_DELAY_MS`.
 */
export const SKELETON_SWEEP_MS = 2400;
export const SKELETON_SWEEP_STEPS = 24;
export const SKELETON_REVEAL_DELAY_MS = 150;

/**
 * The status bar trace: `TRACE_CELLS` cells, one column per `TRACE_WINDOW_MS` window of streamed
 * assistant text, newest at the right. A column lights one dot per threshold its window reaches.
 */
export const TRACE_CELLS = 8;
export const TRACE_WINDOW_MS = 250;
export const TRACE_LEVEL_THRESHOLDS = [1, 24, 64, 128] as const;

/** Braille's column pitch over its row pitch: sparkline dots keep the cell's spacing. */
export const SPARKLINE_COLUMN_RATIO = COLUMN_PITCH / (BRAILLE_CELL.rows[1] - BRAILLE_CELL.rows[0]);
/** Dot radius as a share of the row pitch, as in the cell. */
export const SPARKLINE_DOT_RATIO =
  BRAILLE_CELL.radius / (BRAILLE_CELL.rows[1] - BRAILLE_CELL.rows[0]);

/**
 * Lit dots per sparkline column for `values` spread over `columns` dot columns, `rows` high at
 * `max`. A column covering several values shows the highest, so no peak is lost; a column
 * covering a slice of one value repeats it. With `gap`, the last column of each value stays dark
 * to set the values apart. Any positive value lights at least one dot.
 */
/** How many dot columns a sparkline of this size draws; the chart's hit testing uses it too. */
export function sparklineColumnCount(width: number, height: number, rows: number): number {
  if (width <= 0 || height <= 0 || rows <= 0) return 0;
  return Math.max(1, Math.floor(width / ((height / rows) * SPARKLINE_COLUMN_RATIO)));
}

/** The values one dot column stands for, [start, end): the column draws their peak. */
export function sparklineBucket(column: number, columns: number, count: number): [number, number] {
  const start = Math.floor((column * count) / columns);
  return [start, Math.max(start + 1, Math.floor(((column + 1) * count) / columns))];
}

export function sparklineLevels(
  values: readonly number[],
  columns: number,
  rows: number,
  max: number,
  gap = false,
): number[] {
  const count = values.length;
  return Array.from({ length: columns }, (_, column) => {
    if (count === 0 || max <= 0) return 0;
    const [start, end] = sparklineBucket(column, columns, count);
    if (gap && Math.floor(((column + 1) * count) / columns) > start) return 0;
    let peak = 0;
    for (let index = start; index < end && index < count; index++)
      peak = Math.max(peak, values[index]!);
    if (!(peak > 0)) return 0;
    return Math.min(rows, Math.max(1, Math.round((peak / max) * rows)));
  });
}
