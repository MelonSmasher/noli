import "~/brand/motion.css";
import {
  BRAILLE_CELL,
  BRAILLE_DOTS,
  ICON_DOT_RADIUS,
  brailleDots,
} from "@noli/shared/brand/braille";
import {
  EFFORT_RAINBOW_COLORS,
  EFFORT_RAINBOW_RANK,
  type EffortRank,
} from "@noli/shared/brand/effort";
import { EFFORT_METER_PATTERNS, effortMeterStep } from "@noli/shared/brand/meter";
import { observeVisibleAnimation } from "~/lib/visibleAnimation";
import { cn } from "~/lib/utils";

/**
 * An effort level as a stepped braille meter, filled from the bottom row by rank, in the text
 * colour over unlit dots. The top rank takes a rainbow, one colour phase per row. `still` holds
 * the reduced-motion frame, for meters that mark finished work.
 */
export function EffortMeter({
  rank,
  size,
  still = false,
  className,
  style,
  ...props
}: Omit<React.ComponentPropsWithoutRef<"svg">, "height" | "width" | "viewBox"> & {
  rank: EffortRank;
  /** Side of the square box the cell is centred in, in pixels; omit to size with `className`. */
  size?: number;
  still?: boolean;
}) {
  const rainbow = rank === EFFORT_RAINBOW_RANK;
  const animated = rainbow && !still;
  const pattern = EFFORT_METER_PATTERNS[effortMeterStep(rank)] ?? EFFORT_METER_PATTERNS[0];
  const lit = new Set(brailleDots(pattern).map((d) => d.dot));
  return (
    <svg
      aria-hidden
      {...props}
      viewBox={BRAILLE_CELL.viewBox}
      width={BRAILLE_CELL.width}
      height={BRAILLE_CELL.height}
      fill="currentColor"
      ref={animated ? observeVisibleAnimation : undefined}
      data-effort-meter={animated ? "rainbow" : ""}
      // Inline size: the composer control CSS resizes unsized SVGs.
      style={size === undefined ? style : { ...style, width: size, height: size }}
      className={cn("h-4 w-2.5 shrink-0", className)}
    >
      {BRAILLE_DOTS.map(({ dot, cx, cy }, slot) => {
        // Slots run down each column, so a dot's row from the bottom is 3 minus its slot's row.
        const row = 3 - (slot % 4);
        return lit.has(dot) ? (
          <circle
            key={dot}
            cx={cx}
            cy={cy}
            r={ICON_DOT_RADIUS}
            data-lit=""
            data-effort-meter-row={row}
            fill={rainbow ? EFFORT_RAINBOW_COLORS[row] : undefined}
          />
        ) : (
          <circle key={dot} cx={cx} cy={cy} r={ICON_DOT_RADIUS} fill="var(--instrument-unlit)" />
        );
      })}
    </svg>
  );
}
