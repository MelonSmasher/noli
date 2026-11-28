/// <reference types="bun" />
import { expect, test } from "bun:test";
import { customSnoozeUntil, isSnoozed, nextSnoozeTick, snoozeCountdown, snoozePresets } from "./snooze";

const HOUR = 3_600_000;

test("only valid future deadlines hide threads, including the exact expiry boundary", () => {
  const thread = { snoozed_until_ms: 10_000 };
  expect(isSnoozed(thread, 9_999)).toBe(true);
  expect(isSnoozed(thread, 10_000)).toBe(false);
  expect(isSnoozed(thread, 20_000)).toBe(false);
  for (const snoozed_until_ms of [null, undefined, NaN, Infinity]) expect(isSnoozed({ snoozed_until_ms }, 1)).toBe(false);
});

test("countdowns never show zero while hidden and switch units at hour/day boundaries", () => {
  expect(snoozeCountdown(1, 0)).toBe("1m");
  expect(snoozeCountdown(60_001, 0)).toBe("2m");
  expect(snoozeCountdown(HOUR - 1, 0)).toBe("60m");
  expect(snoozeCountdown(HOUR, 0)).toBe("1h");
  expect(snoozeCountdown(HOUR + 1, 0)).toBe("2h");
  expect(snoozeCountdown(24 * HOUR, 0)).toBe("1d");
  expect(snoozeCountdown(24 * HOUR + 1, 0)).toBe("2d");
  expect(snoozeCountdown(1, 1)).toBe("now");
});

test("calendar presets use local morning and Monday, deduplicating Sunday tomorrow", () => {
  const friday = new Date(2026, 9, 2, 12, 23);
  const presets = snoozePresets(friday);
  expect(presets.find(p => p.id === "hour")!.untilMs).toBe(friday.getTime() + HOUR);
  expect(new Date(presets.find(p => p.id === "evening")!.untilMs).getHours()).toBe(18);
  const tomorrow = new Date(presets.find(p => p.id === "tomorrow")!.untilMs);
  expect([tomorrow.getDate(), tomorrow.getHours(), tomorrow.getMinutes()]).toEqual([3, 9, 0]);
  const monday = new Date(presets.find(p => p.id === "next-week")!.untilMs);
  expect([monday.getDay(), monday.getDate(), monday.getHours()]).toEqual([1, 5, 9]);
  expect(snoozePresets(new Date(2026, 9, 4, 12)).map(p => p.id)).not.toContain("next-week");
  expect(snoozePresets(new Date(2026, 9, 2, 17)).map(p => p.id)).not.toContain("evening");
});

test("custom durations support fractional units but reject invalid or nonrepresentable deadlines", () => {
  expect(customSnoozeUntil("1.5", "hours", 1000)).toBe(1000 + 1.5 * HOUR);
  expect(customSnoozeUntil("2", "days", 1000)).toBe(1000 + 48 * HOUR);
  for (const amount of ["", "0", "-1", "Infinity", "NaN", "abc", "1e300", "0.00000000001"]) {
    expect(customSnoozeUntil(amount, "minutes", 1000)).toBeNull();
  }
});

test("the snooze clock shares one minute cadence for countdowns and wakes exactly at expiries", () => {
  const MINUTE = 60_000;
  const now = 10 * MINUTE + 15_000;
  expect(nextSnoozeTick([], now)).toBeNull();
  expect(nextSnoozeTick([null, undefined, now - 1, now], now)).toBeNull();
  // Countdowns refresh on the next wall-clock minute, whatever each row's phase.
  expect(nextSnoozeTick([now + 2 * MINUTE + 30_000, now + 5 * HOUR + 1_000], now)).toBe(45_000);
  // An expiry before that boundary is scheduled exactly.
  expect(nextSnoozeTick([now + 20_000], now)).toBe(20_000);
});

test("sixty staggered snoozes cost one wake a minute until they start expiring", () => {
  const MINUTE = 60_000;
  const start = 1_000_000;
  // Sixty rows one second apart, all at least ten minutes away.
  const untils = Array.from({ length: 60 }, (_, index) => start + 10 * MINUTE + index * 1_000);
  let now = start, wakes = 0;
  while (now < start + 10 * MINUTE) {
    now += nextSnoozeTick(untils, now)!;
    wakes++;
  }
  expect(wakes).toBeLessThanOrEqual(11);
  // From the first expiry on, each expiry wakes once (they are one second apart), plus the shared minute.
  let expiring = 0;
  while (nextSnoozeTick(untils, now) !== null) { now += nextSnoozeTick(untils, now)!; expiring++; }
  expect(expiring).toBeLessThanOrEqual(61);
});
