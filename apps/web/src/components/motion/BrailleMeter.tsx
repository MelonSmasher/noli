import type * as React from "react";
import { useState } from "react";

import { BRAILLE_CELL } from "@noli/shared/brand/braille";
import { meterColumnX, meterLitColumns, meterMarkColumn } from "@noli/shared/brand/meter";
import { observeResize } from "~/lib/observeResize";
import { cn } from "~/lib/utils";

type SvgProps = Omit<React.ComponentPropsWithoutRef<"svg">, "children" | "viewBox">;

export type MeterTone = "warning" | "error" | null;

const UNLIT = "var(--instrument-unlit)";
/** A column fill for unlit dots that will not come back at the next reset: unlit, fainter still. */
export const DORMANT = "dormant";
const DORMANT_OPACITY = 0.4;

/** The lit colour for a meter zone: the theme's warn and hot inks past the site's thresholds. */
export function meterToneColor(tone: MeterTone, color?: string): string {
  return tone === "error"
    ? "var(--instrument-hot)"
    : tone === "warning"
      ? "var(--instrument-warn)"
      : (color ?? "var(--instrument-lit)");
}

export type MeterMarkShape = "tick" | "tee";

/**
 * Columns of braille dots in one SVG, cells edge to edge. Each column is lit in its colour or
 * drawn unlit (`null`, or fainter as `DORMANT`); `mark` swaps one column for a tall tick, or a
 * tee capped at the top. Sized in `em` so it follows the surrounding text unless a class sizes it.
 */
export function BrailleColumns({
  fills,
  mark = null,
  markShape = "tick",
  litOpacity = 1,
  dotRadius = BRAILLE_CELL.radius,
  className,
  ...props
}: SvgProps & {
  /** One entry per column, left to right; an odd count leaves the last cell's right column empty. */
  fills: readonly (string | null)[];
  mark?: number | null;
  markShape?: MeterMarkShape;
  litOpacity?: number;
  dotRadius?: number;
}) {
  const cells = Math.max(1, Math.ceil(fills.length / 2));
  const width = cells * BRAILLE_CELL.width;
  const groups = new Map<string, number[]>();
  fills.forEach((fill, column) => {
    if (column === mark) return;
    const key = fill ?? UNLIT;
    const columns = groups.get(key);
    if (columns) columns.push(column);
    else groups.set(key, [column]);
  });
  return (
    <svg
      viewBox={`0 0 ${width} ${BRAILLE_CELL.height}`}
      width={`${width / BRAILLE_CELL.height}em`}
      height="1em"
      aria-hidden
      data-braille-columns=""
      className={cn("shrink-0", className)}
      {...props}
    >
      {[...groups].map(([fill, columns]) => (
        <g
          key={fill}
          fill={fill === DORMANT ? UNLIT : fill}
          data-lit={fill === UNLIT || fill === DORMANT ? undefined : ""}
          fillOpacity={fill === UNLIT ? undefined : fill === DORMANT ? DORMANT_OPACITY : litOpacity}
        >
          {columns.flatMap((column) =>
            BRAILLE_CELL.rows.map((cy) => (
              <circle key={`${column}:${cy}`} cx={meterColumnX(column)} cy={cy} r={dotRadius} />
            )),
          )}
        </g>
      ))}
      {mark !== null && markShape === "tee" ? (
        <path
          data-meter-mark="tee"
          d={`M${meterColumnX(mark) - 3} 0h6v2.4h-1.9v${BRAILLE_CELL.height - 2.4}h-2.2v-${BRAILLE_CELL.height - 2.4}h-1.9z`}
          fill="var(--foreground)"
        />
      ) : mark !== null ? (
        <rect
          data-meter-mark=""
          x={meterColumnX(mark) - 0.75}
          y={0.5}
          width={1.5}
          height={BRAILLE_CELL.height - 1}
          fill="var(--foreground)"
          fillOpacity={0.75}
        />
      ) : null}
    </svg>
  );
}

/**
 * A 0-100 reading as braille cells: lit dots in the instrument ink (or the warn and hot zone
 * inks), the rest unlit. `mark` ticks a percent such as even pace, `estimate` dims the lit dots,
 * and `refill` is the unlit share that comes back at reset; unlit dots past it are fainter.
 */
export function BrailleMeter({
  value,
  cells,
  tone = null,
  color,
  mark = null,
  estimate = false,
  refill,
  ...props
}: Omit<React.ComponentProps<typeof BrailleColumns>, "fills" | "mark" | "litOpacity"> & {
  value: number;
  cells: number;
  tone?: MeterTone;
  /** The lit ink outside the warn and hot zones, `--instrument-lit` by default. */
  color?: string | undefined;
  mark?: number | null;
  estimate?: boolean;
  refill?: number | undefined;
}) {
  const columns = cells * 2;
  const lit = meterLitColumns(value, columns);
  const ink = meterToneColor(tone, color);
  const refilled =
    refill === undefined ? columns : lit + Math.round((Math.max(0, refill) / 100) * columns);
  return (
    <BrailleColumns
      fills={Array.from({ length: columns }, (_, column) =>
        column < lit ? ink : column < refilled ? null : DORMANT,
      )}
      mark={mark === null ? null : meterMarkColumn(mark, columns)}
      litOpacity={estimate ? 0.5 : 1}
      data-braille-meter={estimate ? "estimate" : ""}
      {...props}
    />
  );
}

/**
 * Whole braille cells that fit the measured box at its height, for meters that fill a flexible
 * column. Measures on resize only.
 */
export function useFitCells(minimum = 1) {
  const [cells, setCells] = useState(minimum);
  const measure = (node: HTMLElement | null) => {
    if (!node) return;
    return observeResize(node, (entries) => {
      const box = entries.at(-1)?.contentRect;
      if (!box || box.height <= 0) return;
      const cellWidth = (box.height * BRAILLE_CELL.width) / BRAILLE_CELL.height;
      setCells(Math.max(minimum, Math.floor(box.width / cellWidth)));
    });
  };
  return [measure, cells] as const;
}
