import { useId } from "react";

import { BRAILLE_CELL, ICON_DOT_RADIUS } from "~/brand/braille";
import {
  COLUMN_PITCH,
  meterShareColumns,
  SPARKLINE_COLUMN_RATIO,
  SPARKLINE_DOT_RATIO,
  sparklineColumnCount,
  sparklineLevels,
  sparklinePeriods,
} from "~/brand/meter";

export interface SparklineSeries {
  readonly key: string;
  readonly color: string;
  readonly values: readonly number[];
  readonly className?: string;
}

/** Slot stacks keep a little of the cell's width so a day's dots read as one column. */
const SLOT_SQUASH = 0.85;
/** The most dot columns one period's stack takes, and the least gap it leaves, in dot pitches. */
const SLOT_MAX_COLUMNS = 8;
const SLOT_MIN_GAP = 0.6;

/**
 * Where each period's stack sits when every period has its own slot: `rows` grouped four to a
 * braille cell, `columns` whole dot columns centred in a slot of `slot` pixels. The chart's hover,
 * outline and date labels read the same numbers as the drawing.
 */
export function sparklineSlots(width: number, height: number, rows: number, count: number) {
  const cells = Math.max(1, Math.ceil(rows / BRAILLE_CELL.rows.length));
  const cellHeight = height / cells;
  const scale = cellHeight / BRAILLE_CELL.height;
  const slot = count > 0 ? width / count : width;
  const pitch = Math.min(COLUMN_PITCH * scale * SLOT_SQUASH, slot);
  const fit = Math.floor(slot / pitch - SLOT_MIN_GAP);
  const columns = Math.max(1, fit >= 2 ? Math.min(SLOT_MAX_COLUMNS, fit - (fit % 2)) : 1);
  const stackWidth = columns * pitch;
  return {
    cells,
    cellHeight,
    scale,
    slot,
    pitch,
    columns,
    stackWidth,
    radius: Math.min(ICON_DOT_RADIUS * scale, pitch * 0.4),
    /** Left edge of period `index`'s stack. */
    stackX: (index: number) => index * slot + (slot - stackWidth) / 2,
  };
}

/** The y that separates lit row `level - 1` from row `level`, counting rows from the bottom. */
function slotCut(level: number, rows: number, height: number, cellHeight: number, scale: number) {
  if (level <= 0) return height;
  if (level >= rows) return 0;
  const rowY = (row: number) => {
    const cell = Math.floor(row / 4);
    const fromTop = BRAILLE_CELL.rows[3 - (row % 4)] ?? 0;
    return height - (cell + 1) * cellHeight + fromTop * scale;
  };
  return (rowY(level - 1) + rowY(level)) / 2;
}

/**
 * Series drawn as columns of braille dots on an unlit dot grid, a column's height its value.
 * Series paint in order, later ones over earlier ones, so pass the largest first. Each lit run is
 * one rect filled with a one-dot pattern on the grid, so the drawing costs one element per run
 * rather than one per dot. Drawn on data or size change only.
 */
export function BrailleSparkline({
  width,
  height,
  rows,
  max,
  series,
  stacked = false,
  slots = false,
  unlit = true,
}: {
  /** Pixel size of the drawing, measured by the caller. */
  width: number;
  height: number;
  rows: number;
  max: number;
  series: readonly SparklineSeries[];
  /** Stack the series in each column (each a solid segment) instead of overlapping them. */
  stacked?: boolean;
  /**
   * Give each period its own slot: a stack of whole dot columns with a gap to the next, rows in
   * braille cells, series stacked in order from the bottom. Sized by `sparklineSlots`.
   */
  slots?: boolean;
  /** Draw the unlit dot grid behind the series. */
  unlit?: boolean;
}) {
  const id = useId();
  if (width <= 0 || height <= 0 || rows <= 0) return null;
  if (slots) {
    return (
      <SlotStacks
        id={id}
        width={width}
        height={height}
        rows={rows}
        max={max}
        series={series}
        unlit={unlit}
      />
    );
  }
  const pitchY = height / rows;
  const columns = sparklineColumnCount(width, height, rows);
  const pitchX = width / columns;
  const radius = Math.min(pitchX / SPARKLINE_COLUMN_RATIO, pitchY) * SPARKLINE_DOT_RATIO;
  const periods = sparklinePeriods(
    series.map((entry) => entry.values),
    columns,
  );
  const pattern = (key: string, fill: string) => (
    <pattern
      key={key}
      id={`${id}-${key}`}
      patternUnits="userSpaceOnUse"
      width={pitchX}
      height={pitchY}
    >
      <circle
        cx={pitchX / 2}
        cy={pitchY / 2}
        r={radius}
        fill={fill}
        data-lit={key === "unlit" ? undefined : ""}
      />
    </pattern>
  );
  // Stacked, each series is drawn at its running total, tallest first, so the ones drawn after
  // it cover all but its own segment.
  const drawn = stacked
    ? series
        .map((entry, index) => ({
          ...entry,
          values: entry.values.map((_, at) =>
            series.slice(0, index + 1).reduce((sum, below) => sum + (below.values[at] ?? 0), 0),
          ),
        }))
        .toReversed()
    : series;
  const runsBySeries = drawn.map((entry) => {
    const runs: { start: number; length: number; level: number }[] = [];
    sparklineLevels(entry.values, periods, rows, max).forEach((level, column) => {
      const last = runs.at(-1);
      if (level === 0) return;
      if (last && last.level === level && last.start + last.length === column) last.length++;
      else runs.push({ start: column, length: 1, level });
    });
    return { entry, runs };
  });
  return (
    <svg
      aria-hidden
      viewBox={`0 0 ${width} ${height}`}
      width={width}
      height={height}
      className="absolute inset-0"
    >
      <defs>
        {pattern("unlit", "var(--instrument-unlit)")}
        {series.map((entry) => pattern(`s-${entry.key}`, entry.color))}
      </defs>
      {unlit ? <rect width={width} height={height} fill={`url(#${id}-unlit)`} /> : null}
      {/* Overlapping series stay readable: every faint body is painted before any solid top
          dot, so no series hides or tints where another one peaks. */}
      {(stacked ? (["solid"] as const) : (["body", "top"] as const)).map((layer) =>
        runsBySeries.map(({ entry, runs }) => (
          <g
            key={`${layer}-${entry.key}`}
            className={entry.className}
            fill={`url(#${id}-s-${entry.key})`}
            opacity={layer === "body" ? 0.4 : undefined}
          >
            {runs.map((run) => (
              <rect
                key={run.start}
                x={run.start * pitchX}
                y={height - run.level * pitchY}
                width={run.length * pitchX}
                height={layer === "top" ? pitchY : run.level * pitchY}
              />
            ))}
          </g>
        )),
      )}
    </svg>
  );
}

function SlotStacks({
  id,
  width,
  height,
  rows,
  max,
  series,
  unlit,
}: {
  id: string;
  width: number;
  height: number;
  rows: number;
  max: number;
  series: readonly SparklineSeries[];
  unlit: boolean;
}) {
  const count = Math.max(0, ...series.map((entry) => entry.values.length));
  const geometry = sparklineSlots(width, height, rows, count);
  const { cellHeight, scale, pitch, stackWidth, radius } = geometry;
  const cut = (level: number) => slotCut(level, rows, height, cellHeight, scale);
  const pattern = (key: string, fill: string) => (
    <pattern
      key={key}
      id={`${id}-${key}`}
      patternUnits="userSpaceOnUse"
      width={pitch}
      height={cellHeight}
    >
      {BRAILLE_CELL.rows.map((row) => (
        <circle
          key={row}
          cx={pitch / 2}
          cy={row * scale}
          r={radius}
          fill={fill}
          data-lit={key === "unlit" ? undefined : ""}
        />
      ))}
    </pattern>
  );
  // A period's height comes from its total alone (any positive total lights one row); the
  // series then share those rows, so several small parts never stand taller than one big one.
  const stacks = Array.from({ length: count }, (_, period) => {
    const values = series.map((entry) => entry.values[period] ?? 0);
    const sum = values.reduce((acc, value) => acc + Math.max(0, value), 0);
    const level =
      sum > 0 && max > 0 ? Math.min(rows, Math.max(1, Math.round((sum / max) * rows))) : 0;
    const shares = meterShareColumns(values, level);
    let below = 0;
    const segments = series.flatMap((entry, index) => {
      const segment = { entry, low: below, high: below + shares[index]! };
      below = segment.high;
      return segment.high > segment.low ? [segment] : [];
    });
    return { period, segments };
  });
  return (
    <svg
      aria-hidden
      viewBox={`0 0 ${width} ${height}`}
      width={width}
      height={height}
      className="absolute inset-0"
    >
      <defs>
        {unlit ? pattern("unlit", "var(--instrument-unlit)") : null}
        {series.map((entry) => pattern(`s-${entry.key}`, entry.color))}
      </defs>
      {/* Patterns tile in each stack's own space, so every stack starts on a whole dot. */}
      {stacks.map(({ period, segments }) => (
        <g key={period} transform={`translate(${geometry.stackX(period)} 0)`}>
          {unlit ? <rect width={stackWidth} height={height} fill={`url(#${id}-unlit)`} /> : null}
          {segments.map(({ entry, low, high }) => (
            <rect
              key={entry.key}
              className={entry.className}
              fill={`url(#${id}-s-${entry.key})`}
              y={cut(high)}
              width={stackWidth}
              height={cut(low) - cut(high)}
            />
          ))}
        </g>
      ))}
    </svg>
  );
}
