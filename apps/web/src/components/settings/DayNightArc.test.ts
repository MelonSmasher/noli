import { describe, expect, it } from "vite-plus/test";

import { BRAILLE_CELL } from "@noli/shared/brand/braille";
import { SUN_ARC_CELLS, sunArc } from "./DayNightArc";

const SUNRISE = 6 * 60;
const SUNSET = 18 * 60;
const [TOP, , , BOTTOM] = BRAILLE_CELL.rows;

describe("sunArc", () => {
  it("draws one dot per dot column, rising from the horizon to the top row and back", () => {
    const { dots } = sunArc(12 * 60, SUNRISE, SUNSET);
    expect(dots).toHaveLength(SUN_ARC_CELLS * 2);
    expect(dots[0]).toEqual({ cx: BRAILLE_CELL.columns[0], cy: BOTTOM });
    expect(dots.at(-1)).toEqual({
      cx: (SUN_ARC_CELLS - 1) * BRAILLE_CELL.width + BRAILLE_CELL.columns[1],
      cy: BOTTOM,
    });
    expect(dots[SUN_ARC_CELLS]!.cy).toBe(TOP);
    expect(dots.map((dot) => dot.cy)).toEqual(dots.map((dot) => dot.cy).reverse());
  });

  it("puts the sun on the left horizon at sunrise, the top at noon and the right before sunset", () => {
    expect(sunArc(SUNRISE, SUNRISE, SUNSET).sun).toBe(0);
    const noon = sunArc(12 * 60, SUNRISE, SUNSET);
    expect(noon.dots[noon.sun!]!.cy).toBe(TOP);
    expect(noon.untilNext).toBe(6 * 60);
    expect(sunArc(SUNSET - 1, SUNRISE, SUNSET).sun).toBe(SUN_ARC_CELLS * 2 - 1);
  });

  it("sets at sunset, when the theme switches to night", () => {
    expect(sunArc(SUNSET, SUNRISE, SUNSET)).toMatchObject({ sun: null, untilNext: 720 });
  });

  it("draws no sun at night and counts down to sunrise", () => {
    expect(sunArc(SUNRISE - 1, SUNRISE, SUNSET)).toMatchObject({ sun: null, untilNext: 1 });
    expect(sunArc(SUNSET + 1, SUNRISE, SUNSET)).toMatchObject({ sun: null, untilNext: 719 });
  });
});
