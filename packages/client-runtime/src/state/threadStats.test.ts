import { ThreadId, type ThreadStats } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import { deriveThreadStatsDisplay } from "./threadStats.ts";

const stats = (cost: Partial<ThreadStats["cost"]>, throughput: ThreadStats["throughput"] = null) =>
  ({
    threadId: ThreadId.make("thread-1"),
    revision: 1,
    throughput,
    cost: {
      settled: [],
      provisional: [],
      historyFromMs: null,
      unaccountedTurns: 0,
      lateUsageTurns: 0,
      ...cost,
    },
  }) satisfies ThreadStats;

describe("deriveThreadStatsDisplay", () => {
  it("shows nothing until a response is measured or a turn has ended", () => {
    expect(deriveThreadStatsDisplay(null)).toEqual({ tokensPerSecond: null, cost: null });
    expect(deriveThreadStatsDisplay(stats({}))).toEqual({ tokensPerSecond: null, cost: null });
  });

  it("totals every kind, keeps each apart, and marks what is still settling", () => {
    const display = deriveThreadStatsDisplay(
      stats(
        {
          settled: [
            { kind: "api_estimate", turns: 2, costMicros: 300_000, partial: false },
            { kind: "subscription_equiv", turns: 1, costMicros: 120_000, partial: false },
          ],
          provisional: [{ kind: "api_estimate", turns: 1, costMicros: 50_000, partial: false }],
        },
        { outputTokens: 300, durationMs: 4_000, model: "m", observedAt: "2026-12-15T00:00:00Z" },
      ),
    );
    expect(display.tokensPerSecond).toBe(75);
    expect(display.cost).toEqual({
      total: { micros: 470_000, partial: false },
      workPartial: false,
      pricePartial: false,
      apiEstimate: { micros: 350_000, partial: false },
      subscriptionValue: { micros: 120_000, partial: false },
      unclassified: null,
      provisionalMicros: 50_000,
      settling: true,
      historyFromMs: null,
      unaccountedTurns: 0,
      lateUsageTurns: 0,
    });
  });

  it("shows no cost while none is known, and marks a partly known total as a lower bound", () => {
    expect(
      deriveThreadStatsDisplay(
        stats({
          settled: [{ kind: null, turns: 1, costMicros: null, partial: false }],
          unaccountedTurns: 1,
        }),
      ).cost,
    ).toBeNull();
    expect(
      deriveThreadStatsDisplay(
        stats({
          settled: [{ kind: "api_estimate", turns: 1, costMicros: 10, partial: false }],
          unaccountedTurns: 2,
        }),
      ).cost?.total,
    ).toEqual({ micros: 10, partial: true });
  });
});
