/**
 * Effort ranks and their rainbow, which web and desktop draw as the braille meter in `meter.ts`.
 * The effort brain's artwork is kept only for the mobile app: a brain outline filled from the
 * bottom by rank, sparkles from the sparkle rank, and a cycling rainbow at the top rank.
 */
export type EffortRank = 0 | 1 | 2 | 3 | 4 | 5 | 6;

const TOP_RANK = 6;

/**
 * Spreads a scale of levels whose names are off `effortRankForName`'s table (an ACP agent's own)
 * over ranks 1-6 by position, off as 0 and the top level the rainbow.
 */
export function effortRankForLevels(count: number, filled: number): EffortRank {
  if (filled <= 0 || count <= 0) return 0;
  return Math.min(TOP_RANK, Math.max(1, Math.round((filled * TOP_RANK) / count))) as EffortRank;
}

/** Old Noli's ranks by level name: sparkles from extra high, the rainbow for Max and its kin. */
const EFFORT_RANK_BY_NAME: Readonly<Record<string, EffortRank>> = {
  off: 0,
  none: 0,
  minimal: 1,
  low: 2,
  medium: 3,
  high: 4,
  xhigh: 5,
  extra: 5,
  "extra-high": 5,
  "extra high": 5,
  // Claude's older workflow level, which runs at xhigh.
  ultracode: 5,
  max: 6,
  ultra: 6,
  persistent: 6,
  ultrathink: 6,
};

/** The rank of a level by its name, or undefined for a name off the table. */
export function effortRankForName(level: string): EffortRank | undefined {
  return EFFORT_RANK_BY_NAME[level.toLowerCase()];
}

/** Filled fraction of the brain by rank. */
export const EFFORT_FILL: readonly [number, number, number, number, number, number, number] = [
  0, 0.15, 0.3, 0.55, 0.8, 1, 1,
];

export const EFFORT_SPARKLE_MIN_RANK = 5;
export const EFFORT_RAINBOW_RANK = TOP_RANK;

export const EFFORT_VIEWBOX = "0 0 24 24";

/** Lucide's brain, stroked as Lucide strokes it. */
export const EFFORT_BRAIN_PATHS: readonly string[] = [
  "M12 18V5",
  "M15 13a4.17 4.17 0 0 1-3-4 4.17 4.17 0 0 1-3 4",
  "M17.598 6.5A3 3 0 1 0 12 5a3 3 0 1 0-5.598 1.5",
  "M17.997 5.125a4 4 0 0 1 2.526 5.77",
  "M18 18a4 4 0 0 0 2-7.464",
  "M19.967 17.483A4 4 0 1 1 12 18a4 4 0 1 1-7.967-.517",
  "M6 18a4 4 0 0 1-2-7.464",
  "M6.003 5.125a4 4 0 0 0-2.526 5.77",
];

/**
 * The brain's silhouette for clipping the fill: the circles its lobes are drawn on, joined by a
 * core that covers the notches at the top and bottom of the midline.
 */
export const EFFORT_SILHOUETTE = {
  lobes: [
    { cx: 9, cy: 5, r: 3 },
    { cx: 15, cy: 5, r: 3 },
    { cx: 7, cy: 9, r: 4 },
    { cx: 17, cy: 9, r: 4 },
    { cx: 6, cy: 14, r: 4 },
    { cx: 18, cy: 14, r: 4 },
    { cx: 8, cy: 18, r: 4 },
    { cx: 16, cy: 18, r: 4 },
  ],
  core: { x: 7, y: 5, width: 10, height: 13 },
} as const;

/**
 * The fill rectangle: full height `height` with its bottom edge at `bottom`; a rank fills
 * `height * EFFORT_FILL[rank]` from the bottom. The rainbow fill uses `rainbowOpacity`.
 */
export const EFFORT_FILL_BOX = {
  x: 2,
  bottom: 22,
  width: 20,
  height: 20,
  rainbowOpacity: 0.7,
} as const;

/** The four rainbow colours, in cycle order. */
export const EFFORT_RAINBOW_COLORS = ["#ef81aa", "#edb85e", "#65d5c1", "#af99ff"] as const;

/** Rainbow fill gradient stops, bottom-left to top-right; `offset` is the SVG attribute text. */
export const EFFORT_RAINBOW_STOPS: readonly { readonly offset: string; readonly color: string }[] =
  [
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
  /** Rainbow colour cycle phase offset at the rainbow rank. */
  readonly rainbowDelayMs: number;
  /** Fixed rainbow colour at the rainbow rank when motion is reduced. */
  readonly stillColor: string;
}

/** Sparkles in the corners the brain leaves empty, in the primary colour (rainbow at the top rank). */
export const EFFORT_SPARKLES: readonly [EffortSparkle, EffortSparkle, EffortSparkle] = [
  {
    name: "first",
    d: "M21.5-.5l.84 2.16 2.16.84-2.16.84-.84 2.16-.84-2.16-2.16-.84 2.16-.84z",
    twinkleDelayMs: 0,
    rainbowDelayMs: 0,
    stillColor: EFFORT_RAINBOW_COLORS[0],
  },
  {
    name: "second",
    d: "M22.5 19l.56 1.44 1.44.56-1.44.56-.56 1.44-.56-1.44-1.44-.56 1.44-.56z",
    twinkleDelayMs: -800,
    rainbowDelayMs: -2000,
    stillColor: EFFORT_RAINBOW_COLORS[2],
  },
  {
    name: "third",
    d: "M2 .4l.45 1.15L3.6 2l-1.15.45L2 3.6l-.45-1.15L.4 2l1.15-.45z",
    twinkleDelayMs: -1600,
    rainbowDelayMs: -4000,
    stillColor: EFFORT_RAINBOW_COLORS[3],
  },
];

/** Sparkle twinkle, scaling about each sparkle's centre. Reduced motion shows sparkles at rest. */
export const EFFORT_TWINKLE: {
  readonly durationMs: number;
  readonly keyframes: readonly {
    readonly offset: number;
    readonly opacity: number;
    readonly scale: number;
  }[];
} = {
  durationMs: 2400,
  keyframes: [
    { offset: 0, opacity: 0.4, scale: 0.7 },
    { offset: 0.5, opacity: 1, scale: 1 },
    { offset: 1, opacity: 0.4, scale: 0.7 },
  ],
};

/**
 * Rainbow-rank cycle: sparkles and gradient stops blend through `EFFORT_RAINBOW_COLORS`, a quarter
 * cycle each and back to the first. Stop `i` starts `stopDelaysMs[i]` into the cycle.
 */
export const EFFORT_RAINBOW_CYCLE: {
  readonly durationMs: number;
  readonly stopDelaysMs: readonly number[];
} = {
  durationMs: 6000,
  stopDelaysMs: [0, -1500, -3000, -4500],
};
