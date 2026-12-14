import { describe, expect, it } from "vite-plus/test";

import { BRAILLE_CELL, BRAILLE_DOTS, brailleDots, brailleSvg } from "./braille";
import {
  EFFORT_FILL,
  EFFORT_RAINBOW_COLORS,
  EFFORT_RAINBOW_CYCLE,
  EFFORT_RAINBOW_STOPS,
  EFFORT_SPARKLES,
  EFFORT_TWINKLE,
  effortRankForLevels,
  effortRankForName,
} from "./effort";
import { SPINNER_FRAMES, SPINNER_FRAME_MS } from "./spinner";
import { svgMarkup, type SvgNode } from "./svg";
import { TASK_GLYPH_FRAMES, TASK_GLYPH_FRAME_MS } from "./taskGlyph";

const slot = (dot: number) => BRAILLE_DOTS.findIndex((entry) => entry.dot === dot);

describe("svg markup", () => {
  it("writes attributes in data order, self-closes empty elements and nests children", () => {
    const node: SvgNode = {
      tag: "g",
      attrs: { fill: "none", d: "M0 0" },
      children: [
        { tag: "circle", attrs: { r: ".7" } },
        { tag: "g", attrs: {}, children: [] },
      ],
    };
    expect(svgMarkup(node)).toBe('<g fill="none" d="M0 0"><circle r=".7"/><g/></g>');
  });

  it("escapes attribute text so data cannot break out of the attribute", () => {
    expect(svgMarkup({ tag: "circle", attrs: { d: 'a"b<c&d' } })).toBe(
      '<circle d="a&quot;b&lt;c&amp;d"/>',
    );
  });
});

describe("braille cell", () => {
  it("lays dots 1-3 and 7 down the left column and 4-6 and 8 down the right", () => {
    expect(BRAILLE_DOTS.map(({ dot, cx, cy, r }) => [dot, cx, cy, r])).toEqual([
      [1, 2.5, 3, 1.35],
      [2, 2.5, 7, 1.35],
      [3, 2.5, 11, 1.35],
      [7, 2.5, 15, 1.35],
      [4, 7.5, 3, 1.35],
      [5, 7.5, 7, 1.35],
      [6, 7.5, 11, 1.35],
      [8, 7.5, 15, 1.35],
    ]);
    for (const { cx, cy, r } of BRAILLE_DOTS) {
      expect(cx - r).toBeGreaterThanOrEqual(0);
      expect(cx + r).toBeLessThanOrEqual(BRAILLE_CELL.width);
      expect(cy - r).toBeGreaterThanOrEqual(0);
      expect(cy + r).toBeLessThanOrEqual(BRAILLE_CELL.height);
    }
  });

  it("decodes the raised dots of a pattern and rejects anything else", () => {
    expect(brailleDots("⠋").map((dot) => dot.dot)).toEqual([1, 2, 4]);
    expect(brailleDots("⣿")).toEqual([...BRAILLE_DOTS]);
    expect(brailleDots("⠀")).toEqual([]);
    expect(() => brailleDots("a")).toThrow(RangeError);
    expect(() => brailleDots("⠋⠙")).toThrow(RangeError);
    expect(() => brailleDots("")).toThrow(RangeError);
  });

  it("draws a pattern as a standalone svg", () => {
    expect(svgMarkup(brailleSvg("⠉"))).toBe(
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 18"><circle cx="2.5" cy="3" r="1.35"/><circle cx="7.5" cy="3" r="1.35"/></svg>',
    );
  });
});

describe("spinner", () => {
  it("cycles ten distinct six-dot frames of three or four dots in 800ms", () => {
    expect(SPINNER_FRAMES).toHaveLength(10);
    expect(new Set(SPINNER_FRAMES).size).toBe(10);
    for (const frame of SPINNER_FRAMES) {
      const dots = brailleDots(frame).map((dot) => dot.dot);
      expect(dots.every((dot) => dot <= 6)).toBe(true);
      expect([3, 4]).toContain(dots.length);
    }
    expect(SPINNER_FRAMES.length * SPINNER_FRAME_MS).toBe(800);
  });
});

describe("task glyph", () => {
  it("decodes to the equalizer table in cell slot order", () => {
    expect(
      TASK_GLYPH_FRAMES.map((frame) => brailleDots(frame).map((dot) => slot(dot.dot))),
    ).toEqual([
      [3, 5, 6, 7],
      [2, 3, 4, 5, 6, 7],
      [1, 2, 3, 5, 6, 7],
      [0, 1, 2, 3, 6, 7],
      [1, 2, 3, 7],
      [2, 3, 6, 7],
    ]);
    // Both bottom dots stay lit so the strip reads as a level meter.
    for (const frame of TASK_GLYPH_FRAMES)
      expect(brailleDots(frame).map((dot) => dot.dot)).toEqual(expect.arrayContaining([7, 8]));
    expect(TASK_GLYPH_FRAMES.length * TASK_GLYPH_FRAME_MS).toBe(720);
  });
});

describe("effort brain", () => {
  it("spreads ordinary levels over ranks 1-6 with off empty and the top level the rainbow", () => {
    expect([0, 1, 2, 3, 4].map((filled) => effortRankForLevels(4, filled))).toEqual([
      0, 2, 3, 5, 6,
    ]);
    expect([1, 2, 3].map((filled) => effortRankForLevels(3, filled))).toEqual([2, 4, 6]);
    expect([1, 2, 3, 4, 5, 6, 7].map((filled) => effortRankForLevels(7, filled))).toEqual([
      1, 2, 3, 3, 4, 5, 6,
    ]);
  });

  it("ranks named levels as old Noli did, whatever the scale around them", () => {
    expect(
      ["off", "minimal", "low", "medium", "high", "xhigh", "Extra High", "max", "persistent"].map(
        effortRankForName,
      ),
    ).toEqual([0, 1, 2, 3, 4, 5, 5, 6, 6]);
    expect(effortRankForName("default")).toBeUndefined();
  });

  it("fills monotonically from empty to full", () => {
    expect(EFFORT_FILL).toHaveLength(7);
    expect(EFFORT_FILL[0]).toBe(0);
    expect(EFFORT_FILL[6]).toBe(1);
    expect([...EFFORT_FILL].toSorted((a, b) => a - b)).toEqual([...EFFORT_FILL]);
  });

  it("rainbow stops climb from 0 to 1 through the rainbow colours", () => {
    expect(EFFORT_RAINBOW_STOPS.map((stop) => Number(stop.offset))).toEqual([0, 0.35, 0.65, 1]);
    expect(EFFORT_RAINBOW_STOPS.map((stop) => stop.color)).toEqual([...EFFORT_RAINBOW_COLORS]);
    expect(EFFORT_RAINBOW_CYCLE.stopDelaysMs).toHaveLength(EFFORT_RAINBOW_STOPS.length);
  });

  it("sparkles twinkle and cycle out of phase within one period", () => {
    for (const [delays, duration] of [
      [EFFORT_SPARKLES.map((sparkle) => sparkle.twinkleDelayMs), EFFORT_TWINKLE.durationMs],
      [EFFORT_SPARKLES.map((sparkle) => sparkle.rainbowDelayMs), EFFORT_RAINBOW_CYCLE.durationMs],
      [[...EFFORT_RAINBOW_CYCLE.stopDelaysMs], EFFORT_RAINBOW_CYCLE.durationMs],
    ] as const) {
      expect(new Set(delays).size).toBe(delays.length);
      for (const delay of delays) expect(delay <= 0 && delay > -duration).toBe(true);
    }
    for (const sparkle of EFFORT_SPARKLES)
      expect<readonly string[]>(EFFORT_RAINBOW_COLORS).toContain(sparkle.stillColor);
    expect(EFFORT_TWINKLE.keyframes[0]).toEqual({ ...EFFORT_TWINKLE.keyframes.at(-1)!, offset: 0 });
  });
});
