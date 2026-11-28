import { expect, test } from "bun:test";
import { TaskDismissalTiming } from "./task-dismissal";

function timing() {
  let time = 0;
  const dismissal = new TaskDismissalTiming(() => time);
  return { dismissal, at(ms: number) { time = ms; } };
}

test("finished task timing retains elapsed completion across remounts and preference changes", () => {
  const { dismissal, at } = timing();
  const key = JSON.stringify(["owning-machine", "binding-remount", ["finished"]]);
  at(10_000);
  expect(dismissal.remaining(key, true, 120)).toBe(120_000);
  at(40_000);
  expect(dismissal.remaining(key, true, 120)).toBe(90_000);
  expect(dismissal.remaining(key, true, 300)).toBe(270_000);
  expect(dismissal.remaining(key, true, 30)).toBe(0);
  expect(dismissal.remaining(key, true, 0)).toBeNull();
  at(50_000);
  expect(dismissal.remaining(key, true, 120)).toBe(80_000);
});

test("unfinished progress resets completion and timing identities stay on their owning machine", () => {
  const { dismissal, at } = timing();
  const first = JSON.stringify(["local", "same-binding", ["finished"]]);
  const second = JSON.stringify(["remote", "same-binding", ["finished"]]);
  at(100_000);
  expect(dismissal.remaining(first, true, 30)).toBe(30_000);
  at(120_000);
  expect(dismissal.remaining(second, true, 300)).toBe(300_000);
  expect(dismissal.remaining(first, true, 30)).toBe(10_000);
  expect(dismissal.remaining(first, false, 30)).toBeNull();
  at(130_000);
  expect(dismissal.remaining(first, true, 30)).toBe(30_000);
  expect(dismissal.remaining(second, true, 300)).toBe(290_000);
});
