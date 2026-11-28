import { expect, test } from "bun:test";
import { toolReportConsent } from "./tool-report-settings";


test("tool-report consent follows the native effective value before its default", () => {
  expect(toolReportConsent({ value: "granted", default: "unset" })).toBe("granted");
  expect(toolReportConsent({ value: "denied", default: "granted" })).toBe("denied");
  expect(toolReportConsent({ value: "unset", default: "granted" })).toBe("unset");
  expect(toolReportConsent({ default: "denied" })).toBe("denied");
});

test("an available but unset native preference defaults to Ask", () => {
  expect(toolReportConsent({})).toBe("unset");
  expect(toolReportConsent({ value: null, default: null })).toBe("unset");
});

test("an accepted machine save shows its submitted value until applied, unless another layer overrides it", () => {
  const accepted = { value: "granted", default: "unset", machine: "denied", source: "machine", status: "pending" };
  expect(toolReportConsent(accepted)).toBe("denied");
  expect(toolReportConsent({ ...accepted, status: "applied" })).toBe("granted");
  expect(toolReportConsent({ ...accepted, source: "project" })).toBe("granted");
  expect(toolReportConsent({ ...accepted, machine: "Yes" })).toBeNull();
});

test("unavailable and unrecognized native settings are never treated as consent", () => {
  expect(toolReportConsent(undefined)).toBeNull();
  expect(toolReportConsent(null)).toBeNull();
  for (const value of [true, false, "Yes", "ask", "", 0, {}]) {
    expect(toolReportConsent({ value, default: "unset" })).toBeNull();
  }
});
