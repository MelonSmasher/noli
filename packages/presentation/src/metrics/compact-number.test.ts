import { expect, test } from "bun:test";
import { compactNumber } from "./compact-number";

test("unit, thousand and million boundaries", () => {
  expect([0, 999, 1000, 1049, 9_999, 10_000, 10_499, 999_499].map(compactNumber)).toEqual(["0", "999", "1.0k", "1.0k", "10.0k", "10k", "10k", "999k"]);
  expect([1_000_000, 1_049_999, 12_345_678].map(compactNumber)).toEqual(["1.0M", "1.0M", "12.3M"]);
});

test("values just under a million round within the thousand band", () => {
  expect(compactNumber(999_999)).toBe("1000k");
});
