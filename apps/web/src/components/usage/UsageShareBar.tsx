import { formatPercent } from "@noli/shared/usageFormat";
import { useLocale, useMessages, type Msg } from "gt-react";
import type { ReactNode } from "react";

import { BRAILLE_CELL } from "@noli/shared/brand/braille";
import { meterColumnX, meterShareColumns } from "@noli/shared/brand/meter";
import { useFitCells } from "../motion/BrailleMeter";
import { SharedTooltipTrigger } from "../ui/shared-tooltip";

export interface ShareSegment {
  readonly label: string | Msg;
  readonly value: number;
  readonly color: string;
}

/**
 * Shares as runs of braille columns, one dark column between neighbours so adjacent inks never
 * touch, over a legend that gives each share its amount and percent.
 */
export function UsageShareBar({
  label,
  segments,
  format,
  aside,
}: {
  readonly label: string;
  readonly segments: readonly ShareSegment[];
  readonly format: (value: number) => string;
  readonly aside?: ReactNode;
}) {
  const m = useMessages();
  const locale = useLocale();
  const [fitRef, cells] = useFitCells();
  const visible = segments.filter((segment) => segment.value > 0);
  const total = visible.reduce((sum, segment) => sum + segment.value, 0);
  if (total <= 0) return null;
  const totalColumns = cells * 2;
  const gaps = visible.length - 1;
  const columns = meterShareColumns(
    visible.map((segment) => segment.value),
    Math.max(visible.length, totalColumns - gaps),
  );
  const runs = visible.map((segment, index) => {
    const start = columns.slice(0, index).reduce((sum, width) => sum + width, 0) + index;
    return { segment, start, width: columns[index] ?? 0 };
  });
  const drawnColumns = Math.max(
    totalColumns,
    (runs.at(-1)?.start ?? 0) + (runs.at(-1)?.width ?? 0),
  );
  const width = Math.ceil(drawnColumns / 2) * BRAILLE_CELL.width;

  return (
    <div className="flex min-w-0 flex-col">
      <div className="flex min-h-7.5 items-center justify-between gap-3">
        <h2 className="text-base font-semibold text-foreground">{label}</h2>
        {aside}
      </div>
      {/* The legend below carries every figure; the bar's tooltips are pointer-only. */}
      <div ref={fitRef} aria-hidden className="mt-4 mb-3 flex h-3 min-w-0">
        <span className="relative flex h-full">
          <svg
            viewBox={`0 0 ${width} ${BRAILLE_CELL.height}`}
            className="h-full w-auto"
            data-braille-columns=""
          >
            {runs.map(({ segment, start, width: runWidth }) => (
              <g key={m(segment.label)} fill={segment.color} data-lit="">
                {Array.from({ length: runWidth }, (_, offset) =>
                  BRAILLE_CELL.rows.map((cy) => (
                    <circle
                      key={`${offset}:${cy}`}
                      cx={meterColumnX(start + offset)}
                      cy={cy}
                      r={BRAILLE_CELL.radius}
                    />
                  )),
                )}
              </g>
            ))}
          </svg>
          {/* Pointer targets over each run and the dark column after it. */}
          <span className="absolute inset-0 flex">
            {runs.map(({ segment, width: runWidth }, index) => (
              <SharedTooltipTrigger
                key={m(segment.label)}
                render={
                  <span
                    className="h-full"
                    style={{ flex: `${runWidth + (index < gaps ? 1 : 0)} 0 0` }}
                  />
                }
                label={
                  <>
                    {m(segment.label)} · {format(segment.value)} ·{" "}
                    {formatPercent(segment.value / total, undefined, locale)}
                  </>
                }
              />
            ))}
          </span>
        </span>
      </div>
      <ul aria-label={label} className="flex flex-col">
        {visible.map((segment) => (
          <li key={m(segment.label)} className="flex min-h-7.5 items-center gap-2.5 text-sm">
            <span
              aria-hidden
              className="size-2 shrink-0 rounded-xs"
              style={{ backgroundColor: segment.color }}
            />
            <span className="min-w-0 truncate text-foreground">{m(segment.label)}</span>
            <span className="ms-auto font-chrome text-chrome text-foreground tabular-nums">
              {format(segment.value)}
            </span>
            <span className="w-14 shrink-0 text-right font-chrome text-xs text-muted-foreground tabular-nums">
              {formatPercent(segment.value / total, undefined, locale)}
            </span>
          </li>
        ))}
      </ul>
    </div>
  );
}
