import { useId } from "react";

import "~/brand/motion.css";
import {
  EFFORT_BRAIN_OFFSET,
  EFFORT_FILL,
  EFFORT_FILL_BOX,
  EFFORT_FOLDS_PATH,
  EFFORT_OUTLINE_PATH,
  EFFORT_RAINBOW_RANK,
  EFFORT_RAINBOW_STOPS,
  EFFORT_SPARKLE_MIN_RANK,
  EFFORT_SPARKLES,
  EFFORT_VIEWBOX,
  type EffortRank,
} from "~/brand/effort";
import { observeVisibleAnimation } from "~/lib/visibleAnimation";

/** A brain filled from the bottom in the primary colour by rank, with sparkles and a rainbow on top. */
export function EffortBrain({
  rank,
  height,
  ...props
}: Omit<React.ComponentPropsWithoutRef<"svg">, "height" | "width" | "viewBox"> & {
  rank: EffortRank;
  height: number;
}) {
  const id = useId();
  const rainbow = rank === EFFORT_RAINBOW_RANK;
  const sparkles = rank >= EFFORT_SPARKLE_MIN_RANK;
  const fill = EFFORT_FILL[rank];
  const width = (height * 24) / 20;
  return (
    <svg
      ref={sparkles ? observeVisibleAnimation : undefined}
      viewBox={EFFORT_VIEWBOX}
      width={width}
      height={height}
      // Inline size: the composer control CSS forces unsized SVGs to 16px.
      style={{ width, height }}
      className="shrink-0 overflow-visible"
      aria-hidden="true"
      data-effort-rank={rank}
      {...props}
    >
      <defs>
        <clipPath id={`${id}-brain`}>
          <path d={EFFORT_OUTLINE_PATH} />
        </clipPath>
        {rainbow ? (
          <linearGradient data-effort-rainbow id={`${id}-rainbow`} x1="0" y1="1" x2="1" y2="0">
            {EFFORT_RAINBOW_STOPS.map((stop) => (
              <stop key={stop.offset} offset={stop.offset} stopColor={stop.color} />
            ))}
          </linearGradient>
        ) : null}
      </defs>
      <g transform={`translate(${EFFORT_BRAIN_OFFSET.x} ${EFFORT_BRAIN_OFFSET.y})`}>
        {fill > 0 ? (
          <rect
            clipPath={`url(#${id}-brain)`}
            x={EFFORT_FILL_BOX.x}
            y={EFFORT_FILL_BOX.bottom - EFFORT_FILL_BOX.height * fill}
            width={EFFORT_FILL_BOX.width}
            height={EFFORT_FILL_BOX.height * fill}
            fill={rainbow ? `url(#${id}-rainbow)` : "var(--primary)"}
            opacity={rainbow ? EFFORT_FILL_BOX.rainbowOpacity : 1}
          />
        ) : null}
        <path d={EFFORT_OUTLINE_PATH} data-effort-stroke="outline" />
        <path d={EFFORT_FOLDS_PATH} data-effort-stroke="folds" />
      </g>
      {sparkles ? (
        <g data-effort-sparkles={rainbow ? "rainbow" : "accent"}>
          {EFFORT_SPARKLES.map((sparkle) => (
            <path key={sparkle.name} data-effort-spark={sparkle.name} d={sparkle.d} />
          ))}
        </g>
      ) : null}
    </svg>
  );
}
