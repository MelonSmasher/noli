import { describe, expect, it } from "@effect/vitest";

import { feedRateTable } from "./feedRates.ts";
import { lookupRate, priceUsage } from "./usagePricing.ts";

const price = (
  model: string,
  cacheReadPerMillion: number | null,
  cacheWritePerMillion: number | null = null,
) => ({
  model,
  inputPerMillion: 5,
  outputPerMillion: 25,
  cacheReadPerMillion,
  cacheWritePerMillion,
});

const totals = {
  uncachedInputTokens: 1_000_000,
  cachedInputTokens: 1_000_000,
  cacheCreationTokens: 1_000_000,
  outputTokens: 1_000_000,
  reasoningTokens: 0,
};

const record = (model: string) => ({
  model,
  totals,
  cacheCreation1hTokens: 400_000,
  reportedCostUsd: null,
  speed: "standard" as const,
});

const near = (usd: number) => expect.closeTo(usd, 9);

describe("feedRateTable", () => {
  it("prices cache reads and writes at the feed's rates, from a dated slug too", () => {
    const table = feedRateTable([price("Claude-Opus-5-5", 0.5, 6.25)]);
    for (const model of ["claude-opus-5-5", "claude-opus-5-5-20261101"]) {
      expect(priceUsage(table, record(model))).toMatchObject({
        costUsd: near(5 + 0.5 + 6.25 + 25),
        costSource: "modelPriced",
        categoryCostUsd: {
          input: near(5),
          cacheRead: near(0.5),
          cacheWrite: near(6.25),
          output: near(25),
        },
      });
    }
  });

  it("leaves out a model without a cache-read price, and writes at the input rate when unpublished", () => {
    const table = feedRateTable([
      price("claude-haiku-5-5", null, 6.25),
      price("claude-sonnet-5-5", 0.3),
      { ...price("gpt-6-1-terra", 0.1), inputPerMillion: null },
    ]);
    expect(lookupRate(table, "claude-haiku-5-5")).toBeNull();
    expect(lookupRate(table, "gpt-6-1-terra")).toBeNull();
    expect(priceUsage(table, record("claude-sonnet-5-5")).categoryCostUsd).toEqual({
      input: near(5),
      cacheRead: near(0.3),
      cacheWrite: near(5),
      output: near(25),
    });
  });
});
