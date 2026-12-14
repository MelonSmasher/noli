import { formatPercent } from "@noli/shared/usageFormat";
import { useLocale, useMessages, type Msg } from "gt-react";
import type { ReactNode } from "react";

import { meterShareColumns } from "~/brand/meter";
import { BrailleColumns, useFitCells } from "../motion/BrailleMeter";
import { SharedTooltipTrigger } from "../ui/shared-tooltip";

export interface ShareSegment {
  readonly label: string | Msg;
  readonly value: number;
  readonly color: string;
}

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
  const columns = meterShareColumns(
    visible.map((segment) => segment.value),
    cells * 2,
  );

  return (
    <div className="flex min-w-0 flex-col gap-2.5">
      <div className="flex items-baseline justify-between gap-3">
        <h3 className="text-sm font-medium text-foreground">{label}</h3>
        {aside}
      </div>
      {/* The legend below carries every figure; the bar's tooltips are pointer-only. */}
      <div ref={fitRef} aria-hidden className="flex h-3 min-w-0">
        <span className="relative flex h-full">
          <BrailleColumns
            fills={visible.flatMap((segment, index) =>
              Array.from({ length: columns[index] ?? 0 }, () => segment.color),
            )}
            className="h-full w-auto"
          />
          {/* Pointer targets over each share's columns, which are all one width. */}
          <span className="absolute inset-0 flex">
            {visible.map((segment, index) => (
              <SharedTooltipTrigger
                key={m(segment.label)}
                render={<span className="h-full" style={{ flex: `${columns[index] ?? 0} 0 0` }} />}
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
      <ul aria-label={label} className="flex flex-wrap gap-x-4 gap-y-1 text-xs">
        {visible.map((segment) => (
          <li key={m(segment.label)} className="flex items-center gap-1.5">
            <span
              aria-hidden
              className="size-2 rounded-xs"
              style={{ backgroundColor: segment.color }}
            />
            <span className="text-muted-foreground">{m(segment.label)}</span>{" "}
            <span className="text-foreground tabular-nums">{format(segment.value)}</span>
            <span className="sr-only">
              , {formatPercent(segment.value / total, undefined, locale)}
            </span>
          </li>
        ))}
      </ul>
    </div>
  );
}
