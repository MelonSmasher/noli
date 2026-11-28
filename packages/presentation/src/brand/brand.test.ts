import { describe, expect, test } from "bun:test";
import {
  BRAILLE_CELL,
  BRAILLE_DOTS,
  CLAUDE_STAR_PATH,
  EFFORT_FILL,
  EFFORT_RAINBOW_COLORS,
  EFFORT_RAINBOW_CYCLE,
  EFFORT_RAINBOW_STOPS,
  EFFORT_RANK_BY_LEVEL,
  EFFORT_SPARKLES,
  EFFORT_TWINKLE,
  ICONS,
  ICON_NAMES,
  ICON_VIEWBOX,
  LOGO_TITTLE,
  LOGO_TRAIL,
  LOGO_TRAIL_DOTS,
  LOGO_VIEWBOX,
  PROVIDER_MARKS,
  SPINNER_FRAMES,
  SPINNER_FRAME_MS,
  TASK_GLYPH_FRAMES,
  TASK_GLYPH_FRAME_MS,
  brailleDots,
  brailleSvg,
  effortRank,
  svgMarkup,
  type SvgNode,
} from ".";

const slot = (dot: number) => BRAILLE_DOTS.findIndex(entry => entry.dot === dot);

describe("svg markup", () => {
  test("writes attributes in data order, self-closes empty elements and nests children", () => {
    const node: SvgNode = { tag: "g", attrs: { fill: "none", d: "M0 0" }, children: [{ tag: "circle", attrs: { r: ".7" } }, { tag: "g", attrs: {}, children: [] }] };
    expect(svgMarkup(node)).toBe('<g fill="none" d="M0 0"><circle r=".7"/><g/></g>');
  });

  test("escapes attribute text so data cannot break out of the attribute", () => {
    expect(svgMarkup({ tag: "path", attrs: { d: 'a"b<c&d' } })).toBe('<path d="a&quot;b&lt;c&amp;d"/>');
  });
});

describe("braille cell", () => {
  test("lays dots 1-3 and 7 down the left column and 4-6 and 8 down the right", () => {
    expect(BRAILLE_DOTS.map(({ dot, cx, cy, r }) => [dot, cx, cy, r])).toEqual([
      [1, 2.5, 3, 1.35], [2, 2.5, 7, 1.35], [3, 2.5, 11, 1.35], [7, 2.5, 15, 1.35],
      [4, 7.5, 3, 1.35], [5, 7.5, 7, 1.35], [6, 7.5, 11, 1.35], [8, 7.5, 15, 1.35],
    ]);
    for (const { cx, cy, r } of BRAILLE_DOTS) {
      expect(cx - r).toBeGreaterThanOrEqual(0);
      expect(cx + r).toBeLessThanOrEqual(BRAILLE_CELL.width);
      expect(cy - r).toBeGreaterThanOrEqual(0);
      expect(cy + r).toBeLessThanOrEqual(BRAILLE_CELL.height);
    }
  });

  test("decodes the raised dots of a pattern and rejects anything else", () => {
    expect(brailleDots("⠋").map(dot => dot.dot)).toEqual([1, 2, 4]);
    expect(brailleDots("⣿")).toEqual([...BRAILLE_DOTS]);
    expect(brailleDots("⠀")).toEqual([]);
    expect(() => brailleDots("a")).toThrow(RangeError);
    expect(() => brailleDots("⠋⠙")).toThrow(RangeError);
    expect(() => brailleDots("")).toThrow(RangeError);
  });

  test("draws a pattern as a standalone svg", () => {
    expect(svgMarkup(brailleSvg("⠉"))).toBe(
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 18"><circle cx="2.5" cy="3" r="1.35"/><circle cx="7.5" cy="3" r="1.35"/></svg>',
    );
  });
});

describe("spinner", () => {
  test("cycles ten distinct six-dot frames of three or four dots in 800ms", () => {
    expect(SPINNER_FRAMES).toHaveLength(10);
    expect(new Set(SPINNER_FRAMES).size).toBe(10);
    for (const frame of SPINNER_FRAMES) {
      const dots = brailleDots(frame).map(dot => dot.dot);
      expect(dots.every(dot => dot <= 6)).toBe(true);
      expect([3, 4]).toContain(dots.length);
    }
    expect(SPINNER_FRAMES.length * SPINNER_FRAME_MS).toBe(800);
  });
});

describe("task glyph", () => {
  test("decodes to the original equalizer table in cell slot order", () => {
    expect(TASK_GLYPH_FRAMES.map(frame => brailleDots(frame).map(dot => slot(dot.dot)))).toEqual([
      [3, 5, 6, 7],
      [2, 3, 4, 5, 6, 7],
      [1, 2, 3, 5, 6, 7],
      [0, 1, 2, 3, 6, 7],
      [1, 2, 3, 7],
      [2, 3, 6, 7],
    ]);
    // Both bottom dots stay lit so the strip reads as a level meter.
    for (const frame of TASK_GLYPH_FRAMES) expect(brailleDots(frame).map(dot => dot.dot)).toEqual(expect.arrayContaining([7, 8]));
    expect(TASK_GLYPH_FRAMES.length * TASK_GLYPH_FRAME_MS).toBe(720);
  });
});

/** Absolute extents of an icon's circles, ellipses and rects, applying `scale()` groups. */
function extents(nodes: readonly SvgNode[], scale = 1): number[][] {
  return nodes.flatMap(node => {
    const n = (name: string) => Number(node.attrs[name] ?? 0) * scale;
    if (node.tag === "g") {
      const transform = node.attrs.transform;
      const factor = transform ? Number(/^scale\(([\d.]+)\)$/.exec(transform)?.[1]) : 1;
      expect(factor).toBeGreaterThan(0);
      return extents(node.children ?? [], scale * factor);
    }
    if (node.tag === "circle") return [[n("cx") - n("r"), n("cy") - n("r"), n("cx") + n("r"), n("cy") + n("r")]];
    if (node.tag === "ellipse") return [[n("cx") - n("rx"), n("cy") - n("ry"), n("cx") + n("rx"), n("cy") + n("ry")]];
    if (node.tag === "rect") return [[n("x"), n("y"), n("x") + n("width"), n("y") + n("height")]];
    expect(node.tag).toBe("path");
    expect(node.attrs.d?.length).toBeGreaterThan(0);
    return [];
  });
}

describe("icons", () => {
  test("names 69 distinct icons, each with a glyph", () => {
    expect(ICON_NAMES).toHaveLength(69);
    expect(new Set(ICON_NAMES).size).toBe(69);
    expect(Object.keys(ICONS).sort()).toEqual([...ICON_NAMES].sort());
    for (const name of ICON_NAMES) expect(ICONS[name].length).toBeGreaterThan(0);
  });

  test("draws every shape inside the shared 16×16 box", () => {
    expect(ICON_VIEWBOX).toBe("0 0 16 16");
    for (const name of ICON_NAMES) {
      for (const [x0, y0, x1, y1] of extents(ICONS[name])) {
        expect([x0, y0].every(value => value! >= 0)).toBe(true);
        expect([x1, y1].every(value => value! <= 16)).toBe(true);
      }
    }
  });

  test("star and star-filled differ only in fill", () => {
    const [star] = ICONS.star;
    const [filled] = ICONS["star-filled"];
    expect({ ...filled!.attrs, fill: "none" } as Record<string, string>).toEqual({ ...star!.attrs });
    expect(filled!.attrs.fill).toBe("currentColor");
  });
});

describe("logo", () => {
  const inside = (box: { x: number; y: number; w: number; h: number }, circle: { cx: number; cy: number; r: number }) =>
    circle.cx - circle.r >= box.x && circle.cy - circle.r >= box.y && circle.cx + circle.r <= box.x + box.w && circle.cy + circle.r <= box.y + box.h;

  test("frames the accent dots inside each variant's box", () => {
    for (const box of Object.values(LOGO_VIEWBOX)) {
      expect(inside(box, LOGO_TRAIL_DOTS.near)).toBe(true);
      expect(inside(box, LOGO_TRAIL_DOTS.far)).toBe(true);
    }
    expect(inside(LOGO_VIEWBOX.wordmark, LOGO_TITTLE)).toBe(true);
    expect(inside(LOGO_VIEWBOX.mark, LOGO_TITTLE)).toBe(false);
    expect(LOGO_VIEWBOX.mark.w).toBe(LOGO_VIEWBOX.mark.h);
  });

  test("trail fades from full opacity over a whole cycle, the far dot trailing the near one", () => {
    const offsets = LOGO_TRAIL.keyframes.map(frame => frame.offset);
    expect(offsets[0]).toBe(0);
    expect(offsets.at(-1)).toBe(1);
    expect([...offsets].sort((a, b) => a - b)).toEqual(offsets);
    expect(LOGO_TRAIL.keyframes[0]!.opacity).toBe(1);
    expect(LOGO_TRAIL.delay.near).toBeGreaterThanOrEqual(-1);
    expect(LOGO_TRAIL.delay.near).toBeLessThan(LOGO_TRAIL.delay.far);
    expect(LOGO_TRAIL.delay.far).toBeLessThanOrEqual(0);
  });
});

describe("effort brain", () => {
  test("maps every rank 0-6 and falls back to 0", () => {
    expect([...new Set(Object.values(EFFORT_RANK_BY_LEVEL))].sort()).toEqual([0, 1, 2, 3, 4, 5, 6]);
    expect(effortRank("Extra High")).toBe(5);
    expect(effortRank("MAX")).toBe(6);
    expect(effortRank("turbo")).toBe(0);
  });

  test("fills monotonically from empty to full", () => {
    expect(EFFORT_FILL).toHaveLength(7);
    expect(EFFORT_FILL[0]).toBe(0);
    expect(EFFORT_FILL[6]).toBe(1);
    expect([...EFFORT_FILL].sort((a, b) => a - b)).toEqual([...EFFORT_FILL]);
  });

  test("rainbow stops climb from 0 to 1 through the rainbow colours", () => {
    expect(EFFORT_RAINBOW_STOPS.map(stop => Number(stop.offset))).toEqual([0, 0.35, 0.65, 1]);
    expect(EFFORT_RAINBOW_STOPS.map(stop => stop.color)).toEqual([...EFFORT_RAINBOW_COLORS]);
    expect(EFFORT_RAINBOW_CYCLE.stopDelaysMs).toHaveLength(EFFORT_RAINBOW_STOPS.length);
  });

  test("sparkles twinkle and cycle out of phase within one period", () => {
    for (const [delays, duration] of [
      [EFFORT_SPARKLES.map(sparkle => sparkle.twinkleDelayMs), EFFORT_TWINKLE.durationMs],
      [EFFORT_SPARKLES.map(sparkle => sparkle.rainbowDelayMs), EFFORT_RAINBOW_CYCLE.durationMs],
      [[...EFFORT_RAINBOW_CYCLE.stopDelaysMs], EFFORT_RAINBOW_CYCLE.durationMs],
    ] as const) {
      expect(new Set(delays).size).toBe(delays.length);
      for (const delay of delays) expect(delay <= 0 && delay > -duration).toBe(true);
    }
    for (const sparkle of EFFORT_SPARKLES) expect<readonly string[]>(EFFORT_RAINBOW_COLORS).toContain(sparkle.stillColor);
    expect(EFFORT_TWINKLE.keyframes[0]).toEqual({ ...EFFORT_TWINKLE.keyframes.at(-1)!, offset: 0 });
  });
});

describe("provider marks", () => {
  test("every mark is a standalone svg document that draws something", () => {
    for (const [name, mark] of Object.entries(PROVIDER_MARKS)) {
      expect(mark.tag, name).toBe("svg");
      expect(mark.attrs.xmlns, name).toBe("http://www.w3.org/2000/svg");
      expect(mark.attrs.viewBox, name).toMatch(/^0 0 \d+ \d+$/);
      expect(svgMarkup(mark), name).toMatch(/<(path|rect) [^>]*\/>/);
    }
    expect(CLAUDE_STAR_PATH).toMatch(/^m[\d.-]/);
  });
});
