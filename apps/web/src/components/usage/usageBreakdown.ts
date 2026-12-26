import type { UsageTokenTotals } from "@noli/contracts";
import { formatModelSlugName } from "@noli/shared/model";
import {
  isModelCostUnknown,
  splitOutputTokens,
  type CategoryCost,
  type ModelTotals,
  type SpeedCost,
} from "@noli/shared/usageMerge";
import { formatDateTimeShort, formatHourShort } from "@noli/shared/usageFormat";

import { msg } from "gt-react";

import type { ShareSegment } from "./UsageShareBar";

// A 24-hour window across spring-forward opens and closes on the same wall hour; date those two rows.
export function breakdownHourLabel(
  hourStart: string,
  hours: readonly string[],
  timeZone: string,
  hour12: boolean,
  locale?: string,
) {
  const label = (hour: string) => formatHourShort(hour, timeZone, hour12, locale);
  const first = hours[0];
  const last = hours.at(-1);
  const endsCollide =
    first !== undefined && last !== undefined && first !== last && label(first) === label(last);
  return endsCollide && (hourStart === first || hourStart === last)
    ? formatDateTimeShort(hourStart, timeZone, hour12, locale)
    : label(hourStart);
}

export function sortModelsByTokens(models: readonly ModelTotals[]) {
  return models.toSorted(
    (left, right) => right.totalTokens - left.totalTokens || right.costUsd - left.costUsd,
  );
}

/** The ids whose name another id shares, such as two dated releases; their rows show the id too. */
export function modelsNamedAlike(models: Iterable<string>): ReadonlySet<string> {
  const byName = new Map<string, string[]>();
  for (const model of new Set(models)) {
    const name = formatModelSlugName(model);
    byName.set(name, [...(byName.get(name) ?? []), model]);
  }
  return new Set([...byName.values()].filter((ids) => ids.length > 1).flat());
}

/** Unknown cost yields null cost share; unpriced models still have token shares. */
export function modelShare(model: ModelTotals, metric: "cost" | "tokens"): number | null {
  if (metric === "tokens") return model.tokenShare;
  return isModelCostUnknown(model) ? null : model.costShare;
}

/** Returns null without input; cache writes count as misses because input was fully processed. */
export function cacheHitRate({ tokens }: ModelTotals): number | null {
  const input = tokens.uncachedInputTokens + tokens.cachedInputTokens + tokens.cacheCreationTokens;
  return input === 0 ? null : tokens.cachedInputTokens / input;
}

/** Effective USD per million priced tokens, or `null` when none were priced. */
export function costPerMillionTokens(model: ModelTotals): number | null {
  const pricedTokens = model.totalTokens - model.unpricedTokens;
  return pricedTokens <= 0 || isModelCostUnknown(model)
    ? null
    : (model.costUsd / pricedTokens) * 1_000_000;
}

const TYPE_COLORS = {
  input: "var(--info)",
  cacheRead: "var(--success)",
  cacheWrite: "var(--instrument-warn)",
  output: "var(--instrument-hot)",
  other: "var(--foreground)",
};

export function costTypeSegments(cost: CategoryCost): readonly ShareSegment[] {
  return [
    {
      label: msg({ context: "input tokens" })`Input`,
      value: cost.input,
      color: TYPE_COLORS.input,
    },
    { label: msg("Cache read"), value: cost.cacheRead, color: TYPE_COLORS.cacheRead },
    { label: msg("Cache write"), value: cost.cacheWrite, color: TYPE_COLORS.cacheWrite },
    { label: msg("Output"), value: cost.output, color: TYPE_COLORS.output },
    {
      label: msg("Other"),
      value: cost.unsplit >= 0.005 ? cost.unsplit : 0,
      color: TYPE_COLORS.other,
    },
  ];
}

export function tokenTypeSegments(tokens: UsageTokenTotals): readonly ShareSegment[] {
  const { thinking, otherOutput } = splitOutputTokens(tokens);
  return [
    {
      label: msg({ context: "input tokens" })`Input`,
      value: tokens.uncachedInputTokens,
      color: TYPE_COLORS.input,
    },
    { label: msg("Cache read"), value: tokens.cachedInputTokens, color: TYPE_COLORS.cacheRead },
    { label: msg("Cache write"), value: tokens.cacheCreationTokens, color: TYPE_COLORS.cacheWrite },
    { label: msg("Thinking"), value: thinking, color: TYPE_COLORS.other },
    {
      label: thinking > 0 ? msg("Other output") : msg("Output"),
      value: otherOutput,
      color: TYPE_COLORS.output,
    },
  ];
}

export function speedCostSegments(cost: SpeedCost): readonly ShareSegment[] {
  return [
    { label: msg("Standard"), value: cost.standard, color: TYPE_COLORS.input },
    { label: msg("Fast"), value: cost.fast, color: TYPE_COLORS.cacheWrite },
    { label: msg("Ultrafast"), value: cost.ultrafast, color: TYPE_COLORS.output },
  ];
}
