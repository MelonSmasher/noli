// oxlint-disable effecttsgo/global-date -- daylightAt takes a plain Date, as its browser callers do.
import { expect, it } from "vite-plus/test";

import { daylightAt } from "./daylight.ts";

it("northern and southern seasons have opposite daylight lengths", () => {
  const northSummer = daylightAt(new Date("2026-06-21T12:00:00Z"), "America/New_York");
  const northWinter = daylightAt(new Date("2026-12-21T12:00:00Z"), "America/New_York");
  const southSummer = daylightAt(new Date("2026-12-21T12:00:00Z"), "Australia/Sydney");
  const southWinter = daylightAt(new Date("2026-06-21T12:00:00Z"), "Australia/Sydney");
  expect(northSummer.sunset - northSummer.sunrise).toBeGreaterThan(14 * 60);
  expect(northWinter.sunset - northWinter.sunrise).toBeLessThan(10 * 60);
  expect(southSummer.sunset - southSummer.sunrise).toBeGreaterThan(14 * 60);
  expect(southWinter.sunset - southWinter.sunrise).toBeLessThan(10 * 60);
  expect(northSummer.sunrise).toBeGreaterThan(5 * 60);
  expect(northSummer.sunrise).toBeLessThan(6 * 60);
});

it("sunrise includes daylight and sunset excludes it", () => {
  const times = daylightAt(new Date("2026-10-02T12:00:00Z"), "Europe/London");
  // London is UTC+1 on this date.
  const midnight = Date.parse("2026-10-02T00:00:00+01:00");
  const darkAt = (minute: number) =>
    daylightAt(new Date(midnight + minute * 60_000), "Europe/London").dark;
  expect(darkAt(times.sunrise - 1)).toBe(true);
  expect(darkAt(times.sunrise + 1)).toBe(false);
  expect(darkAt(times.sunset - 1)).toBe(false);
  expect(darkAt(times.sunset + 1)).toBe(true);
});

it("polar day and night and unknown-zone estimates stay usable", () => {
  expect(daylightAt(new Date("2026-06-21T12:00:00Z"), "Arctic/Longyearbyen").polar).toBe("day");
  expect(daylightAt(new Date("2026-12-21T12:00:00Z"), "Arctic/Longyearbyen").polar).toBe("night");
  expect(daylightAt(new Date("2026-10-02T06:00:00Z"), "UTC").dark).toBe(false);
  expect(daylightAt(new Date("2026-10-02T18:00:00Z"), "UTC").dark).toBe(true);
  expect(daylightAt(new Date("2026-10-02T12:00:00Z"), "UTC").basis).toBe("fallback");
  expect(daylightAt(new Date("2026-10-02T12:00:00Z"), "Asia/Calcutta").basis).toBe("timezone");
});
