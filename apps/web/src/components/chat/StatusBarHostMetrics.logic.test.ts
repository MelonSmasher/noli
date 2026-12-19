import { CALM_HOST_PRESSURE } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import { HOST_NETWORK_TRACE_FLOOR_BYTES } from "@noli/shared/brand/meter";
import {
  formatByteRateCompact,
  hostMetricsTier,
  hostMetricsTones,
  hostTraceLevels,
  isHostMetricsShown,
  TRACE_COLUMNS,
} from "./StatusBarHostMetrics.logic";

describe("hostMetricsTier", () => {
  it("shows everything from 72rem, the gauges from 40rem, and nothing below", () => {
    expect(hostMetricsTier(72 * 16, 16)).toBe("full");
    expect(hostMetricsTier(72 * 16 - 1, 16)).toBe("gauges");
    expect(hostMetricsTier(40 * 16, 16)).toBe("gauges");
    expect(hostMetricsTier(40 * 16 - 1, 16)).toBe("off");
    // The rem follows the root font size, as the container queries do.
    expect(hostMetricsTier(72 * 20, 20)).toBe("full");
  });
});

describe("isHostMetricsShown", () => {
  const shown = {
    tier: "gauges" as const,
    hiddenThread: false,
    offscreen: false,
    documentVisible: true,
  };

  it("subscribes only while the group can be seen", () => {
    expect(isHostMetricsShown(shown)).toBe(true);
    expect(isHostMetricsShown({ ...shown, tier: "off" })).toBe(false);
    // Before the footer is measured, a narrow bar must not subscribe for a frame.
    expect(isHostMetricsShown({ ...shown, tier: null })).toBe(false);
    expect(isHostMetricsShown({ ...shown, hiddenThread: true })).toBe(false);
    expect(isHostMetricsShown({ ...shown, offscreen: true })).toBe(false);
    expect(isHostMetricsShown({ ...shown, documentVisible: false })).toBe(false);
  });
});

describe("hostTraceLevels", () => {
  it("fills a fresh trace from the right", () => {
    const levels = hostTraceLevels(
      [HOST_NETWORK_TRACE_FLOOR_BYTES],
      HOST_NETWORK_TRACE_FLOOR_BYTES,
    );
    expect(levels).toHaveLength(TRACE_COLUMNS);
    expect(levels.at(-1)).toBe(4);
    expect(levels.slice(0, -1).every((level) => level === 0)).toBe(true);
  });

  it("keeps an idle link low against the floor and lights any traffic", () => {
    const levels = hostTraceLevels([0, 10, 1_000], HOST_NETWORK_TRACE_FLOOR_BYTES);
    expect(levels.slice(-3)).toEqual([0, 1, 1]);
  });

  it("scales to the busiest sample in view", () => {
    const busy = 8 * HOST_NETWORK_TRACE_FLOOR_BYTES;
    expect(hostTraceLevels([busy, busy / 2], HOST_NETWORK_TRACE_FLOOR_BYTES).slice(-2)).toEqual([
      4, 2,
    ]);
  });
});

describe("formatByteRateCompact", () => {
  it("reads bytes, then binary units with one decimal below ten", () => {
    expect(formatByteRateCompact(0, "en")).toBe("0");
    expect(formatByteRateCompact(840, "en")).toBe("840");
    expect(formatByteRateCompact(84 * 1024, "en")).toBe("84K");
    expect(formatByteRateCompact(1.2 * 1024 ** 2, "en")).toBe("1.2M");
    expect(formatByteRateCompact(3.4 * 1024 ** 3, "en")).toBe("3.4G");
    // Rounded up into the next unit rather than reading 1024K.
    expect(formatByteRateCompact(1023.9 * 1024, "en")).toBe("1.0M");
    expect(formatByteRateCompact(1.5 * 1024 ** 2, "de")).toBe("1,5M");
  });
});

describe("hostMetricsTones", () => {
  it("tones memory by memory pressure and CPU by CPU or storage stalls", () => {
    expect(hostMetricsTones(undefined)).toEqual({ cpu: null, memory: null });
    expect(hostMetricsTones({ ...CALM_HOST_PRESSURE, memory: "severe" })).toEqual({
      cpu: null,
      memory: "error",
    });
    expect(hostMetricsTones({ ...CALM_HOST_PRESSURE, io: "elevated" })).toEqual({
      cpu: "warning",
      memory: null,
    });
  });
});
