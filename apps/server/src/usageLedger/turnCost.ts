import type { OrchestrationV2ProviderTurn } from "@noli/contracts";
import * as Effect from "effect/Effect";
import type * as SqlError from "effect/sql/SqlError";

import * as Prices from "../routing/prices.ts";

/** No model to price at: never priced, though fleet usage still needs a non-empty model. */
export const UNKNOWN_MODEL = "unknown";

/** A provider turn's usage as the ledger counts it. Unknown counts stay null, never zero. */
export interface TurnUsage {
  readonly usageStatus: "complete" | "partial" | "unavailable";
  readonly uncached: number | null;
  readonly cached: number | null;
  readonly cacheWrite: number | null;
  readonly output: number | null;
  readonly reasoning: number | null;
  /** The model the turn is priced at: the reported one, else the run's selection. */
  readonly model: string;
  readonly models: ReadonlyArray<string> | undefined;
  /** Subagent and compaction tokens, counted apart and left unpriced. */
  readonly hasUnpricedWork: boolean;
}

export interface TurnCost {
  readonly micros: number | null;
  readonly partial: boolean;
  /** The price card in force, pinned even when the turn could not be priced in full. */
  readonly cardId: string | null;
}

export const turnUsageOf = (
  turn: Pick<OrchestrationV2ProviderTurn, "turnTokenUsage" | "model">,
  requestedModel: string,
): TurnUsage => {
  const usage = turn.turnTokenUsage;
  const cached = usage?.cachedInputTokens ?? null;
  const cacheWrite = usage?.cacheCreationTokens ?? null;
  const otherUsage = usage?.otherUsage;
  return {
    usageStatus: usage?.usageStatus ?? "unavailable",
    // Input counts cache reads and writes; the ledger keeps the uncached part apart.
    uncached:
      usage?.inputTokens === undefined
        ? null
        : Math.max(0, usage.inputTokens - (cached ?? 0) - (cacheWrite ?? 0)),
    cached,
    cacheWrite,
    output: usage?.outputTokens ?? null,
    reasoning: usage?.reasoningTokens ?? null,
    model: turn.model ?? usage?.models?.[0] ?? requestedModel,
    models: usage?.models ?? (turn.model === undefined ? undefined : [turn.model]),
    // Subagent tokens are counted apart and left unpriced. A provider that ran subagents without
    // reporting their counts (a resumed Claude session) may still have spent on them.
    hasUnpricedWork:
      otherUsage === undefined
        ? usage?.hasSubagents === true
        : otherUsage.inputTokens + otherUsage.outputTokens > 0,
  };
};

/** Prices the usage at the card in force at `atMs`; the same for a provisional and a settled turn. */
export const priceTurnUsage = Effect.fn("UsageLedger.priceTurnUsage")(function* (
  prices: Pick<Prices.Prices["Service"], "priceAt">,
  usage: TurnUsage,
  atMs: number,
): Effect.fn.Return<TurnCost, SqlError.SqlError> {
  if (usage.model === UNKNOWN_MODEL) return { micros: null, partial: false, cardId: null };
  const view = yield* prices.priceAt(usage.model, atMs);
  const cardId = view?.card.id ?? null;
  if (usage.usageStatus === "unavailable" || (usage.uncached === null && usage.output === null)) {
    return { micros: null, partial: false, cardId };
  }
  // Tokens of several models without per-model counts: any one card's price would be wrong in
  // either direction, so the turn stays unpriced rather than confidently off.
  if (usage.models !== undefined && new Set(usage.models).size > 1) {
    return { micros: null, partial: false, cardId };
  }
  const priced = Prices.costOf(view, {
    input: usage.uncached ?? 0,
    output: usage.output ?? 0,
    cacheRead: usage.cached ?? 0,
    cacheWrite: usage.cacheWrite ?? 0,
  });
  if (priced.status === "unknown") return { micros: null, partial: false, cardId };
  return {
    micros: priced.costMicros,
    partial:
      priced.status === "partial" ||
      usage.usageStatus !== "complete" ||
      usage.uncached === null ||
      usage.output === null ||
      usage.hasUnpricedWork,
    cardId,
  };
});
