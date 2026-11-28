import { expect, test } from "bun:test";
import { diagnosticsFilter } from "./diagnostics";

test("invalid and inverted time ranges fail before dispatch", () => {
  expect(() => diagnosticsFilter("invalid", "", "", "", 250)).toThrow();
  expect(() => diagnosticsFilter("", "invalid", "", "", 250)).toThrow();
  expect(() => diagnosticsFilter("2026-10-11T10:00", "2026-10-11T09:00", "", "", 250)).toThrow();
});

