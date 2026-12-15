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

/** A thread's cost dims while turns settle, but only once settling has lasted this long. */
export const COST_SETTLING_DIM_DELAY_MS = 1000;

/**
 * The status bar trace: `TRACE_CELLS` cells, one column per `TRACE_WINDOW_MS` window of streamed
 * assistant text, newest at the right. A column lights one dot per threshold its window reaches.
 */
export const TRACE_CELLS = 8;
export const TRACE_WINDOW_MS = 250;
export const TRACE_LEVEL_THRESHOLDS = [1, 24, 64, 128] as const;

/**
 * The status bar's machine load: four-cell gauges for CPU and memory, and eight-cell traces of
 * network and disk throughput (one column per sample, newest at the right). A trace scales to
 * its busiest sample in view, but never below its floor, so an idle link does not fill with noise.
 */
export const HOST_GAUGE_CELLS = 4;
export const HOST_TRACE_CELLS = 8;
export const HOST_NETWORK_TRACE_FLOOR_BYTES = 64 * 1024;
export const HOST_DISK_TRACE_FLOOR_BYTES = 1024 * 1024;

/** Braille's column pitch over its row pitch: sparkline dots keep the cell's spacing. */
export const SPARKLINE_COLUMN_RATIO = COLUMN_PITCH / (BRAILLE_CELL.rows[1] - BRAILLE_CELL.rows[0]);
/** Dot radius as a share of the row pitch, as in the cell. */
export const SPARKLINE_DOT_RATIO =
  BRAILLE_CELL.radius / (BRAILLE_CELL.rows[1] - BRAILLE_CELL.rows[0]);

/**
 * The voice level line's fine dots, in CSS pixels: rows 1.76px apart, columns at the cell's 5:4
 * ratio. The canvas rounds both pitches to whole device pixels so the grid stays even, which makes
 * it square at some ratios and lets a row cover slightly more or less time at others.
 */
export const VOICE_DOT_PITCH_Y = 1.76;
export const VOICE_DOT_PITCH_X = VOICE_DOT_PITCH_Y * SPARKLINE_COLUMN_RATIO;
export const VOICE_DOT_RADIUS = VOICE_DOT_PITCH_Y * SPARKLINE_DOT_RATIO;

/** How many dot columns a sparkline of this size draws; the chart's hit testing uses it too. */
export function sparklineColumnCount(width: number, height: number, rows: number): number {
  if (width <= 0 || height <= 0 || rows <= 0) return 0;
  return Math.max(1, Math.floor(width / ((height / rows) * SPARKLINE_COLUMN_RATIO)));
}

/** The periods one dot column stands for, [start, end). */
export function sparklineBucket(column: number, columns: number, count: number): [number, number] {
  const start = Math.floor((column * count) / columns);
  return [start, Math.max(start + 1, Math.floor(((column + 1) * count) / columns))];
}

/**
 * The one period each dot column draws, shared by the drawing and the chart's hover. A column
 * covering several periods draws the one with the highest total across series, so every series
 * in it shows the period the tooltip reports. When columns are plentiful (three or more per
 * period) the last column of each period is a dark gap (null) to set periods apart.
 */
export function sparklinePeriods(
  series: readonly (readonly number[])[],
  columns: number,
): (number | null)[] {
  const count = Math.max(0, ...series.map((values) => values.length));
  const gap = count > 0 && columns / count >= 3;
  return Array.from({ length: columns }, (_, column) => {
    if (count === 0) return null;
    const [start, end] = sparklineBucket(column, columns, count);
    if (gap && Math.floor(((column + 1) * count) / columns) > start) return null;
    let period = start;
    let peak = -1;
    for (let index = start; index < Math.min(end, count); index++) {
      const total = series.reduce((sum, values) => sum + (values[index] ?? 0), 0);
      if (total > peak) {
        period = index;
        peak = total;
      }
    }
    return period;
  });
}

/** Lit dots per column for one series at the columns' periods, `rows` high at `max`. Any positive value lights at least one dot. */
export function sparklineLevels(
  values: readonly number[],
  periods: readonly (number | null)[],
  rows: number,
  max: number,
): number[] {
  return periods.map((period) => {
    const value = period === null || max <= 0 ? 0 : (values[period] ?? 0);
    return value > 0 ? Math.min(rows, Math.max(1, Math.round((value / max) * rows))) : 0;
  });
}
