/**
 * The thinking-effort brain: a brain outline filled from the bottom by rank,
 * sparkles from "extra", and a cycling rainbow at "max".
 */
export type EffortRank = 0 | 1 | 2 | 3 | 4 | 5 | 6;

/** Effort level names (lower-case) by rank; unknown levels draw as rank 0. */
export const EFFORT_RANK_BY_LEVEL: Readonly<Record<string, EffortRank>> = {
  off: 0,
  minimal: 1,
  low: 2,
  medium: 3,
  high: 4,
  xhigh: 5,
  extra: 5,
  "extra-high": 5,
  "extra high": 5,
  max: 6,
  ultra: 6,
};

/** Rank of a reported effort level, case-insensitive. */
export function effortRank(level: string): EffortRank {
  return EFFORT_RANK_BY_LEVEL[level.toLowerCase()] ?? 0;
}

/** Filled fraction of the brain by rank. */
export const EFFORT_FILL: readonly [number, number, number, number, number, number, number] = [0, 0.15, 0.3, 0.55, 0.8, 1, 1];

/** Ranks that add sparkles, and the rank drawn in rainbow. */
export const EFFORT_SPARKLE_MIN_RANK = 5;
export const EFFORT_RAINBOW_RANK = 6;

export const EFFORT_VIEWBOX = "0 0 24 20";

/** The brain sits translated by (1, 3) inside the viewBox. */
export const EFFORT_BRAIN_OFFSET = { x: 1, y: 3 } as const;

/** Brain outline; also the clip for the fill. */
export const EFFORT_OUTLINE_PATH =
  "M8 3.5a2 2 0 0 0-3.9-.6 2.5 2.5 0 0 0-2.2 3.8 3 3 0 0 0 .6 5.3A2.5 2.5 0 0 0 8 13V3.5Zm0 0a2 2 0 0 1 3.9-.6 2.5 2.5 0 0 1 2.2 3.8 3 3 0 0 1-.6 5.3A2.5 2.5 0 0 1 8 13";

/** Inner folds, stroked thinner than the outline. */
export const EFFORT_FOLDS_PATH = "M4.1 2.9v1.6M11.9 2.9v1.6M3 7a2 2 0 0 1 2 2M13 7a2 2 0 0 0-2 2M5.5 11.5A2.5 2.5 0 0 0 8 9a2.5 2.5 0 0 0 2.5 2.5";

/**
 * The fill rectangle (brain coordinates): full height `height` with its bottom
 * edge at `bottom`; a rank fills `height * EFFORT_FILL[rank]` from the bottom.
 * The rainbow fill is drawn at `rainbowOpacity`.
 */
export const EFFORT_FILL_BOX = { x: 0, bottom: 15, width: 16, height: 14, rainbowOpacity: 0.7 } as const;

/** The four rainbow colours, in cycle order. */
export const EFFORT_RAINBOW_COLORS = ["#ef81aa", "#edb85e", "#65d5c1", "#af99ff"] as const;

/**
 * Rainbow fill gradient, from bottom-left (0, 1) to top-right (1, 0) of the
 * fill's bounding box. `offset` is the SVG attribute text.
 */
export const EFFORT_RAINBOW_STOPS: readonly { readonly offset: string; readonly color: string }[] = [
  { offset: "0", color: EFFORT_RAINBOW_COLORS[0] },
  { offset: ".35", color: EFFORT_RAINBOW_COLORS[1] },
  { offset: ".65", color: EFFORT_RAINBOW_COLORS[2] },
  { offset: "1", color: EFFORT_RAINBOW_COLORS[3] },
];

export interface EffortSparkle {
  readonly name: "first" | "second" | "third";
  readonly d: string;
  /** Twinkle phase offset (negative: start part-way through). */
  readonly twinkleDelayMs: number;
  /** Rainbow colour cycle phase offset at max rank. */
  readonly rainbowDelayMs: number;
  /** Fixed rainbow colour at max rank when motion is reduced. */
  readonly stillColor: string;
}

/** Sparkles in viewBox coordinates, drawn in the accent colour (rainbow at max). */
export const EFFORT_SPARKLES: readonly [EffortSparkle, EffortSparkle, EffortSparkle] = [
  { name: "first", d: "m19 1 .7 2.3L22 4l-2.3.7L19 7l-.7-2.3L16 4l2.3-.7z", twinkleDelayMs: 0, rainbowDelayMs: 0, stillColor: EFFORT_RAINBOW_COLORS[0] },
  { name: "second", d: "m21 10 .5 1.5L23 12l-1.5.5L21 14l-.5-1.5L19 12l1.5-.5z", twinkleDelayMs: -800, rainbowDelayMs: -2000, stillColor: EFFORT_RAINBOW_COLORS[2] },
  { name: "third", d: "m3 0 .4 1.1L4.5 1.5l-1.1.4L3 3l-.4-1.1-1.1-.4 1.1-.4z", twinkleDelayMs: -1600, rainbowDelayMs: -4000, stillColor: EFFORT_RAINBOW_COLORS[3] },
];

/**
 * Sparkle twinkle: ease-in-out, infinite, scaling about each sparkle's centre.
 * Reduced motion shows sparkles at full opacity and scale.
 */
export const EFFORT_TWINKLE: {
  readonly durationMs: number;
  readonly keyframes: readonly { readonly offset: number; readonly opacity: number; readonly scale: number }[];
} = {
  durationMs: 2400,
  keyframes: [
    { offset: 0, opacity: 0.4, scale: 0.7 },
    { offset: 0.5, opacity: 1, scale: 1 },
    { offset: 1, opacity: 0.4, scale: 0.7 },
  ],
};

/**
 * Max-rank rainbow: sparkles and gradient stops blend through
 * `EFFORT_RAINBOW_COLORS` (a quarter cycle each, back to the first), linear
 * and infinite. Stop `i` starts `stopDelaysMs[i]` into the cycle. Reduced
 * motion stops the cycle.
 */
export const EFFORT_RAINBOW_CYCLE: { readonly durationMs: number; readonly stopDelaysMs: readonly number[] } = {
  durationMs: 6000,
  stopDelaysMs: [0, -1500, -3000, -4500],
};
