import { useId } from "react";

import "~/brand/motion.css";
import {
  EFFORT_BRAIN_PATHS,
  EFFORT_FILL,
  EFFORT_FILL_BOX,
  EFFORT_RAINBOW_RANK,
  EFFORT_RAINBOW_STOPS,
  EFFORT_SILHOUETTE,
  EFFORT_SPARKLE_MIN_RANK,
  EFFORT_SPARKLES,
  EFFORT_VIEWBOX,
  type EffortRank,
} from "@noli/shared/brand/effort";
import { observeVisibleAnimation } from "~/lib/visibleAnimation";
import { cn } from "~/lib/utils";

/**
 * Lucide's brain filled from the bottom in the primary colour by rank, with sparkles and a rainbow
 * on top. `still` holds the reduced-motion frame, for brains that mark finished work.
 */
export function EffortBrain({
  rank,
  size,
  still = false,
  className,
  ...props
}: Omit<React.ComponentPropsWithoutRef<"svg">, "height" | "width" | "viewBox"> & {
  rank: EffortRank;
  /** Pixel size; omit to size with `className`. */
  size?: number;
  still?: boolean;
}) {
  const id = useId();
  const rainbow = rank === EFFORT_RAINBOW_RANK;
  const sparkles = rank >= EFFORT_SPARKLE_MIN_RANK;
  const animated = sparkles && !still;
  const fill = EFFORT_FILL[rank];
  return (
    <svg
      ref={animated ? observeVisibleAnimation : undefined}
      viewBox={EFFORT_VIEWBOX}
      width={size}
      height={size}
      // Inline size: the composer control CSS forces unsized SVGs to 16px.
      style={size === undefined ? undefined : { width: size, height: size }}
      className={cn("shrink-0 overflow-visible", className)}
      aria-hidden="true"
      data-effort-rank={rank}
      data-effort-still={sparkles && still ? "" : undefined}
      {...props}
    >
      {fill > 0 ? (
        <>
          <defs>
            <clipPath id={`${id}-brain`}>
              {EFFORT_SILHOUETTE.lobes.map((lobe) => (
                <circle key={`${lobe.cx},${lobe.cy}`} cx={lobe.cx} cy={lobe.cy} r={lobe.r} />
              ))}
              <rect {...EFFORT_SILHOUETTE.core} />
            </clipPath>
            {rainbow ? (
              <linearGradient data-effort-rainbow id={`${id}-rainbow`} x1="0" y1="1" x2="1" y2="0">
                {EFFORT_RAINBOW_STOPS.map((stop) => (
                  <stop key={stop.offset} offset={stop.offset} stopColor={stop.color} />
                ))}
              </linearGradient>
            ) : null}
          </defs>
          <rect
            clipPath={`url(#${id}-brain)`}
            x={EFFORT_FILL_BOX.x}
            y={EFFORT_FILL_BOX.bottom - EFFORT_FILL_BOX.height * fill}
            width={EFFORT_FILL_BOX.width}
            height={EFFORT_FILL_BOX.height * fill}
            fill={rainbow ? `url(#${id}-rainbow)` : "var(--primary)"}
            opacity={rainbow ? EFFORT_FILL_BOX.rainbowOpacity : 1}
          />
        </>
      ) : null}
      <g data-effort-stroke>
        {EFFORT_BRAIN_PATHS.map((d) => (
          <path key={d} d={d} />
        ))}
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
