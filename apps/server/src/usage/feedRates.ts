import * as Benchmarks from "../routing/benchmarks.ts";
import type { ModelRate, RateTable } from "./usagePricing.ts";

/** A dated slug finds its undated model's rate, as the ledger's price cards do. */
class FeedRateTable extends Map<string, ModelRate> {
  override get(model: string): ModelRate | undefined {
    return super.get(model) ?? super.get(Benchmarks.undatedModelOf(model));
  }
}

/**
 * The Usage page's rates from the price feed. A model without a cache-read price is left out:
 * pricing cache reads at the input rate overstates agent sessions many times over. An unpublished
 * cache-write price falls back to the input rate, as user price overrides do.
 */
export function feedRateTable(prices: ReadonlyArray<Benchmarks.FeedPrice>): RateTable {
  const table = new FeedRateTable();
  for (const price of prices) {
    const { inputPerMillion, outputPerMillion, cacheReadPerMillion } = price;
    if (inputPerMillion === null || outputPerMillion === null || cacheReadPerMillion === null) {
      continue;
    }
    const cacheCreationCostPerToken = (price.cacheWritePerMillion ?? inputPerMillion) / 1_000_000;
    table.set(price.model.toLowerCase(), {
      inputCostPerToken: inputPerMillion / 1_000_000,
      outputCostPerToken: outputPerMillion / 1_000_000,
      cacheReadCostPerToken: cacheReadPerMillion / 1_000_000,
      cacheCreationCostPerToken,
      cacheCreation1hCostPerToken: cacheCreationCostPerToken,
      fast: null,
      ultrafast: null,
      contextTiers: [],
    });
  }
  return table;
}
