import type { HostMetricsSample } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  appendHostMetricsHistory,
  HOST_TRACE_SAMPLES,
  type HostMetricsHistory,
} from "./hostMetrics.ts";

const sample = (
  sampledAt: number,
  overrides: Partial<HostMetricsSample> = {},
): HostMetricsSample => ({
  sampledAt,
  cadenceMs: 2_000,
  cpu: { utilization: 0.5, cores: 8 },
  memory: { usedBytes: 1, totalBytes: 2 },
  network: { receivedBytesPerSecond: sampledAt, transmittedBytesPerSecond: 1 },
  disk: { readBytesPerSecond: 10, writtenBytesPerSecond: 5 },
  ...overrides,
});

const run = (samples: ReadonlyArray<HostMetricsSample>) =>
  samples.reduce<HostMetricsHistory | null>(appendHostMetricsHistory, null);

describe("appendHostMetricsHistory", () => {
  it("keeps the latest sample and the newest 16 totals of each trace", () => {
    const history = run(Array.from({ length: 20 }, (_, index) => sample(index * 2_000)));
    expect(history?.latest.sampledAt).toBe(38_000);
    expect(history?.network).toHaveLength(HOST_TRACE_SAMPLES);
    expect(history?.network.at(-1)).toBe(38_000 + 1);
    expect(history?.network[0]).toBe(8_000 + 1);
    expect(history?.disk.at(-1)).toBe(15);
  });

  it("clears only the trace of a metric that stops being measured", () => {
    const history = run([sample(0), sample(2_000), sample(4_000, { network: null })]);
    expect(history?.network).toEqual([]);
    expect(history?.disk).toEqual([15, 15, 15]);
  });

  it("tolerates one missed tick but starts over after a longer gap", () => {
    // 5 s is one missed 2 s tick; a trace keeps its history.
    expect(run([sample(0), sample(2_000), sample(7_000)])?.disk).toHaveLength(3);
    // A dropped connection: 5.1 s with no sample is more than 2.5 cadences.
    expect(run([sample(0), sample(2_000), sample(7_100)])?.disk).toEqual([15]);
  });

  it("starts over when the cadence changes", () => {
    const history = run([sample(0), sample(2_000), sample(7_000, { cadenceMs: 5_000 })]);
    expect(history?.network).toEqual([7_001]);
  });
});
