/// <reference types="bun" />
import { expect, test } from "bun:test";
import { retentionDays } from "./storage-settings";

test("retention edits clamp and round to the supported one through 3650 days", () => {
  expect(retentionDays("1")).toBe(1);
  expect(retentionDays("3650")).toBe(3650);
  expect(retentionDays("0")).toBe(1);
  expect(retentionDays("-10")).toBe(1);
  expect(retentionDays("9999")).toBe(3650);
  expect(retentionDays("8.6")).toBe(9);
});

test("empty and non-finite retention drafts cannot accidentally disable cleanup", () => {
  for (const value of ["", " ", "NaN", "Infinity", "garbage"]) {
    expect(retentionDays(value)).toBeNull();
  }
});
