import { expect, it } from "vite-plus/test";

import { caseFails, gradeRating, percentile } from "./grade.ts";

it.each([
  { effort: "high", confidence: 0.9, grade: "right" },
  { effort: "medium", confidence: 0.9, grade: "too-low" },
  // Capped to Extra high, as a turn is.
  { effort: "max", confidence: 0.9, grade: "right" },
  { effort: "high", confidence: 0.3, grade: "unsure" },
  { effort: "huge", confidence: 0.9, grade: "failed" },
])("grades $effort at $confidence as $grade", ({ effort, confidence, grade }) => {
  expect(gradeRating(["high", "xhigh"], { effort, confidence })).toBe(grade);
});

it("grades a rating above every accepted level as too high", () => {
  expect(gradeRating(["low"], { effort: "high", confidence: 0.9 })).toBe("too-high");
});

it("keeps the thread's last level when the rating is unsure", () => {
  const unsure = { effort: "low", confidence: 0.3 };
  expect(gradeRating(["xhigh"], unsure, "xhigh")).toBe("right");
  expect(gradeRating(["low"], unsure, "xhigh")).toBe("too-high");
});

it("grades a missing answer as failed", () => {
  expect(gradeRating(["low"], undefined)).toBe("failed");
});

it("fails a case when half its samples miss", () => {
  expect(caseFails(["right", "too-low"])).toBe(true);
  expect(caseFails(["right", "right", "unsure"])).toBe(false);
});

it("takes the nearest-rank percentile", () => {
  expect(percentile([30, 10, 20, 40], 0.9)).toBe(40);
  expect(percentile([30, 10, 20, 40], 0.5)).toBe(20);
  expect(percentile([], 0.5)).toBeUndefined();
});
