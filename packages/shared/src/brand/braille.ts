import type { SvgNode } from "./svg.ts";

/**
 * One braille cell drawn with round dots, independent of platform fonts. The spinner and the
 * task glyphs share it: two columns of four dots on a 10×18 box.
 */
export const BRAILLE_CELL = {
  viewBox: "0 0 10 18",
  width: 10,
  height: 18,
  columns: [2.5, 7.5],
  rows: [3, 7, 11, 15],
  radius: 1.35,
} as const;

/** Dot radius for glyphs drawn 15px tall and up, where `BRAILLE_CELL.radius` reads as dust. */
export const ICON_DOT_RADIUS = 1.75;

export interface BrailleDot {
  /** Braille dot number, 1-8. */
  readonly dot: number;
  readonly cx: number;
  readonly cy: number;
  readonly r: number;
}

/** Dot number for each slot of the cell, left column then right column, top to bottom. */
const DOT_BY_SLOT = [1, 2, 3, 7, 4, 5, 6, 8] as const;

/** All eight dots of the cell, in slot order. */
export const BRAILLE_DOTS: readonly BrailleDot[] = DOT_BY_SLOT.map((dot, slot) => ({
  dot,
  cx: BRAILLE_CELL.columns[slot >> 2]!,
  cy: BRAILLE_CELL.rows[slot % 4]!,
  r: BRAILLE_CELL.radius,
}));

/** The raised dots of a Unicode braille pattern (U+2800-U+28FF), in slot order. */
export function brailleDots(pattern: string): BrailleDot[] {
  const bits = (pattern.codePointAt(0) ?? 0) - 0x2800;
  if (pattern.length !== 1 || bits < 0 || bits > 0xff)
    throw new RangeError(`not a braille pattern: ${JSON.stringify(pattern)}`);
  return BRAILLE_DOTS.filter(({ dot }) => bits & (1 << (dot - 1)));
}

/** A standalone `<svg>` drawing one braille pattern, as used for the spinner's CSS mask frames. */
export function brailleSvg(pattern: string): SvgNode {
  return {
    tag: "svg",
    attrs: { xmlns: "http://www.w3.org/2000/svg", viewBox: BRAILLE_CELL.viewBox },
    children: brailleDots(pattern).map(({ cx, cy, r }) => ({
      tag: "circle",
      attrs: { cx: String(cx), cy: String(cy), r: String(r) },
    })),
  };
}

/** One dot of a frame and how strongly it is lit (0-1). */
export interface LitDot {
  readonly dot: number;
  readonly opacity: number;
}

/** A standalone `<svg>` of lit dots with their own opacities, for alpha-mask frames. */
export function brailleFrameSvg(lit: readonly LitDot[]): SvgNode {
  const opacityByDot = new Map(lit.map(({ dot, opacity }) => [dot, opacity]));
  return {
    tag: "svg",
    attrs: { xmlns: "http://www.w3.org/2000/svg", viewBox: BRAILLE_CELL.viewBox },
    children: BRAILLE_DOTS.filter(({ dot }) => opacityByDot.has(dot)).map(({ dot, cx, cy, r }) => {
      const opacity = opacityByDot.get(dot)!;
      return {
        tag: "circle",
        attrs: {
          cx: String(cx),
          cy: String(cy),
          r: String(r),
          ...(opacity < 1 ? { "fill-opacity": String(opacity) } : {}),
        },
      };
    }),
  };
}
