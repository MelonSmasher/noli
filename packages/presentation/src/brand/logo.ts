/**
 * The Noli mark and wordmark. Both paint two parts: the body (the πn glyph, plus
 * the "oli" letters in the wordmark) and the accent (two trail dots, plus the
 * i's tittle in the wordmark). Paths use the even-odd fill rule.
 */
export type LogoVariant = "mark" | "wordmark";

/** The πn glyph. */
export const LOGO_BODY_PATH =
  "M34 36H55A21 21 0 0 1 76 57V72A4 4 0 0 0 80 76A6 6 0 0 1 80 88" +
  "A16 16 0 0 1 64 72V57A9 9 0 0 0 55 48H40V82A6 6 0 0 1 28 82V42A6 6 0 0 1 34 36Z";

/** The wordmark's "oli" letters, appended to the body path. */
export const LOGO_OLI_PATH =
  "M126.5 34.5A27.5 27.5 0 1 1 126.5 89.5A27.5 27.5 0 1 1 126.5 34.5Z" +
  "M126.5 46.5A15.5 15.5 0 1 0 126.5 77.5A15.5 15.5 0 1 0 126.5 46.5Z" +
  "M171 22A6 6 0 0 1 183 22V82A6 6 0 0 1 171 82Z" +
  "M202 42A6 6 0 0 1 214 42V82A6 6 0 0 1 202 82Z";

export interface LogoBox {
  readonly x: number;
  readonly y: number;
  readonly w: number;
  readonly h: number;
}

export const LOGO_VIEWBOX: { readonly [Variant in LogoVariant]: LogoBox } = {
  mark: { x: -11.75, y: 11.09, w: 101.83, h: 101.83 },
  wordmark: { x: -10, y: 13, w: 226, h: 78 },
};

export interface LogoCircle {
  readonly cx: number;
  readonly cy: number;
  readonly r: number;
}

/** The two trail dots behind the glyph, nearest first. */
export const LOGO_TRAIL_DOTS: { readonly near: LogoCircle; readonly far: LogoCircle } = {
  near: { cx: 15.5, cy: 42, r: 6.48 },
  far: { cx: -2.5, cy: 42, r: 5.18 },
};

/** The wordmark's i tittle. */
export const LOGO_TITTLE: LogoCircle = { cx: 208, cy: 22, r: 6.48 };

/**
 * Working state: the trail dots stream away from the glyph, like the dot
 * spinner. Each dot fades on a linear, infinitely repeating opacity cycle;
 * delays are fractions of the cycle (negative: start part-way through).
 * Reduced motion keeps the dots still.
 */
export const LOGO_TRAIL: {
  readonly durationMs: number;
  readonly keyframes: readonly { readonly offset: number; readonly opacity: number }[];
  readonly delay: { readonly near: number; readonly far: number };
} = {
  durationMs: 1200,
  keyframes: [
    { offset: 0, opacity: 1 },
    { offset: 0.35, opacity: 0.25 },
    { offset: 1, opacity: 0.25 },
  ],
  delay: { near: -1, far: -0.75 },
};
