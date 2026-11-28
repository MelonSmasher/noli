import { expect, test } from "bun:test";
import type { QuotaWindowView } from "@melonsmasher/noli-contracts";
import { quotaInvalidReason } from "./quota-validity";

const observed = 1_791_692_740_129;
const window = (overrides: Partial<QuotaWindowView> = {}): QuotaWindowView => ({
  label: "Secondary", used_percent: 0, resets_ms: observed + 3_600_000,
  observed_ms: observed, stale: false, ...overrides,
});

test("a recent zero-countdown report is expired, not old, even with a lagging UI clock", () => {
  const secondary = window({ resets_ms: observed, stale: true, stale_reason: "reset_elapsed" });
  expect(quotaInvalidReason(secondary, observed - 30_000)).toBe("reset_elapsed");
  expect(quotaInvalidReason(secondary, observed + 1_000)).toBe("reset_elapsed");
  expect(quotaInvalidReason(window({ resets_ms: observed }), observed - 30_000)).toBe("reset_elapsed");
});

test("a current snapshot becomes invalid at reset or after fifteen minutes without a new snapshot", () => {
  const short = window({ resets_ms: observed + 10_000 });
  expect(quotaInvalidReason(short, observed + 9_999)).toBeNull();
  expect(quotaInvalidReason(short, observed + 10_000)).toBe("reset_elapsed");
  expect(quotaInvalidReason(window(), observed + 900_000)).toBeNull();
  expect(quotaInvalidReason(window(), observed + 900_001)).toBe("observation_old");
});

test("clock skew and old-report reasons take precedence over an elapsed reset", () => {
  const elapsed = window({ resets_ms: observed });
  expect(quotaInvalidReason(elapsed, observed - 60_000)).toBe("reset_elapsed");
  expect(quotaInvalidReason(elapsed, observed - 60_001)).toBe("observation_future");
  expect(quotaInvalidReason(elapsed, observed + 900_001)).toBe("observation_old");
  expect(quotaInvalidReason(window({ stale: true, stale_reason: "observation_future" }), observed)).toBe("observation_future");
  expect(quotaInvalidReason(window({ stale: true, stale_reason: "observation_old" }), observed)).toBe("observation_old");
});

test("authoritative invalidation survives different client clocks, and a new valid report clears it", () => {
  expect(quotaInvalidReason(window({ stale: true, stale_reason: "reset_elapsed" }), observed)).toBe("reset_elapsed");
  expect(quotaInvalidReason(window({ stale: true }), observed)).toBe("unavailable");
  expect(quotaInvalidReason(window({ used_percent: null, resets_ms: null }), observed)).toBeNull();
  expect(quotaInvalidReason(window(), observed)).toBeNull();
});
