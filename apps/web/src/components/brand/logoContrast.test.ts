import { describe, expect, it } from "vite-plus/test";

import { contrastRatio, flattenBackground, isAccentTooFaint, type Rgba } from "./logoContrast";

const evergruvDark: Rgba = [40, 40, 40, 1];
const evergruvGreen: Rgba = [169, 182, 101, 1];
const white: Rgba = [255, 255, 255, 1];
const black: Rgba = [0, 0, 0, 1];

describe("logo accent contrast", () => {
  it("measures WCAG ratios", () => {
    expect(contrastRatio(black, white)).toBeCloseTo(21, 5);
    expect(contrastRatio(white, white)).toBe(1);
  });

  it("keeps a visible accent", () => {
    expect(isAccentTooFaint(evergruvGreen, evergruvDark)).toBe(false);
  });

  it("falls back when the accent nearly matches the background", () => {
    expect(isAccentTooFaint([250, 250, 250, 1], white)).toBe(true);
    expect(isAccentTooFaint([60, 60, 60, 1], evergruvDark)).toBe(true);
  });

  it("judges a translucent accent by what it paints over the background", () => {
    expect(isAccentTooFaint([0, 0, 0, 1], white)).toBe(false);
    expect(isAccentTooFaint([0, 0, 0, 0.1], white)).toBe(true);
  });

  it("composites translucent background layers down to the first opaque one", () => {
    expect(flattenBackground([[0, 0, 0, 0], evergruvDark, white])).toEqual(evergruvDark);
    expect(flattenBackground([[255, 255, 255, 0.5], black])).toEqual([127.5, 127.5, 127.5, 1]);
    expect(flattenBackground([])).toEqual(white);
  });
});
