import { useId } from "react";

import {
  SPARKLINE_COLUMN_RATIO,
  SPARKLINE_DOT_RATIO,
  sparklineColumnCount,
  sparklineLevels,
} from "~/brand/meter";

export interface SparklineSeries {
  readonly key: string;
  readonly color: string;
  readonly values: readonly number[];
  readonly className?: string;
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
}: {
  /** Pixel size of the drawing, measured by the caller. */
  width: number;
  height: number;
  rows: number;
  max: number;
  series: readonly SparklineSeries[];
}) {
  const id = useId();
  if (width <= 0 || height <= 0 || rows <= 0) return null;
  const pitchY = height / rows;
  const columns = sparklineColumnCount(width, height, rows);
  const pitchX = width / columns;
  const radius = Math.min(pitchX / SPARKLINE_COLUMN_RATIO, pitchY) * SPARKLINE_DOT_RATIO;
  const count = Math.max(0, ...series.map((entry) => entry.values.length));
  const gap = count > 0 && columns / count >= 3;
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
  const runsBySeries = series.map((entry) => {
    const runs: { start: number; length: number; level: number }[] = [];
    sparklineLevels(entry.values, columns, rows, max, gap).forEach((level, column) => {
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
      <rect width={width} height={height} fill={`url(#${id}-unlit)`} />
      {/* Overlapping series stay readable: every faint body is painted before any solid top
          dot, so no series hides or tints where another one peaks. */}
      {(["body", "top"] as const).map((layer) =>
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
                height={layer === "body" ? run.level * pitchY : pitchY}
              />
            ))}
          </g>
        )),
      )}
    </svg>
  );
}
