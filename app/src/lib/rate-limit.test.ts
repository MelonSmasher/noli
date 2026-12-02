import { expect, test } from "bun:test";
import type { RateLimitView } from "@melonsmasher/noli-contracts";
import { claudeSubscription, usageChecksOff, usageLimited } from "./rate-limit";

const observed = 1_791_692_740_129;
const view = (overrides: Partial<RateLimitView> = {}): RateLimitView => ({
  status: "allowed_warning", resets_ms: observed + 3_600_000, fallback_available: false,
  representative_claim: "five_hour", overage_in_use: false, observed_ms: observed, stale: false, ...overrides,
});

test("only Claude subscriptions use the header-only presentation", () => {
  expect(claudeSubscription("anthropic", "subscription")).toBe(true);
  expect(claudeSubscription("anthropic", "api_key")).toBe(false);
  expect(claudeSubscription("open_ai", "subscription")).toBe(false);
  expect(claudeSubscription(undefined, undefined)).toBe(false);
});

test("usageLimited offers Check now for a rejected Claude account until its reset passes", () => {
  expect(usageLimited(view({ status: "rejected", resets_ms: observed + 10_000 }), observed + 5_000)).toBe(true);
  expect(usageLimited(view({ status: "rejected", resets_ms: null }), observed + 86_400_000)).toBe(true);
  expect(usageLimited(view({ status: "rejected", resets_ms: observed + 4_000 }), observed + 5_000)).toBe(false);
  expect(usageLimited(view({ status: "allowed", resets_ms: observed + 10_000 }), observed + 5_000)).toBe(false);
  expect(usageLimited(null, 5_000)).toBe(false);
});

test("usageChecksOff explains a Claude subscription without usage only when this machine's checks are off", () => {
  const unknown = { label: "Weekly", observed_ms: observed, stale: false, used_percent: null };
  const known = { ...unknown, label: "5-hour", used_percent: 4 };
  expect(usageChecksOff("anthropic", "subscription", [], false)).toBe(true);
  // A rejection reports the weekly window without utilization ("Weekly —"): still no usage.
  expect(usageChecksOff("anthropic", "subscription", [unknown], false)).toBe(true);
  expect(usageChecksOff("anthropic", "subscription", [unknown, known], false)).toBe(false);
  expect(usageChecksOff("anthropic", "subscription", [], true)).toBe(false);
  expect(usageChecksOff("anthropic", "subscription", [], undefined)).toBe(false);
  expect(usageChecksOff("anthropic", "api_key", [], false)).toBe(false);
  expect(usageChecksOff("open_ai", "subscription", [], false)).toBe(false);
});
