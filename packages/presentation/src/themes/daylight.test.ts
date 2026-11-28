import { expect, test } from "bun:test";
import { daylightAt } from "./daylight";

test("northern and southern seasons have opposite daylight lengths", () => {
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

test("sunrise includes daylight and sunset excludes it", () => {
  const date = new Date("2026-10-02T12:00:00Z");
  const times = daylightAt(date, "Europe/London");
  // London is UTC+1 on this date.
  const midnight = Date.parse("2026-10-02T00:00:00+01:00");
  expect(daylightAt(new Date(midnight + (times.sunrise - 1) * 60000), "Europe/London").dark).toBe(true);
  expect(daylightAt(new Date(midnight + (times.sunrise + 1) * 60000), "Europe/London").dark).toBe(false);
  expect(daylightAt(new Date(midnight + (times.sunset - 1) * 60000), "Europe/London").dark).toBe(false);
  expect(daylightAt(new Date(midnight + (times.sunset + 1) * 60000), "Europe/London").dark).toBe(true);
});

test("polar day/night and unknown-zone estimates stay usable", () => {
  expect(daylightAt(new Date("2026-06-21T12:00:00Z"), "Arctic/Longyearbyen").polar).toBe("day");
  expect(daylightAt(new Date("2026-12-21T12:00:00Z"), "Arctic/Longyearbyen").polar).toBe("night");
  expect(daylightAt(new Date("2026-10-02T06:00:00Z"), "UTC").dark).toBe(false);
  expect(daylightAt(new Date("2026-10-02T18:00:00Z"), "UTC").dark).toBe(true);
  expect(daylightAt(new Date("2026-10-02T12:00:00Z"), "UTC").basis).toBe("fallback");
  expect(daylightAt(new Date("2026-10-02T12:00:00Z"), "Asia/Calcutta").basis).toBe("timezone");
});
