import type { MessageUsage, Money, Tok, UsageCompleteness, UsageQuality, UsageTotals } from "@melonsmasher/noli-contracts";
import { compactNumber } from "./compact-number";

const currency = new Intl.NumberFormat(undefined, { style: "currency", currency: "USD", maximumFractionDigits: 2, minimumFractionDigits: 2 });
const smallCurrency = new Intl.NumberFormat(undefined, { style: "currency", currency: "USD", maximumFractionDigits: 4 });

function combineCompleteness(values: readonly (Money | Tok)[]): UsageCompleteness {
  if (!values.length || values.some(value => value.completeness !== "complete" && value.completeness !== "partial")) return "unknown";
  return values.some(value => value.completeness === "partial") ? "partial" : "complete";
}

/** The weakest quality of a sum: any unknown or partial part makes it partial. */
function combineQuality(values: readonly (Money | Tok)[], known: readonly (Money | Tok)[]): UsageQuality {
  return known.length < values.length || known.some(value => value.quality === "partial") ? "partial"
    : known.some(value => value.quality === "estimated") ? "estimated"
    : "reported";
}

/** Whether an amount was actually observed: unknown amounts and an incomplete zero are not "free". */
export function knownMoney(value: Money): value is Money & { usd: number } {
  return value.usd != null && value.quality !== "unknown" && (value.usd !== 0 || value.quality === "partial" || value.completeness === "complete");
}

/** Format observed amounts without treating unavailable usage as zero. Partial amounts carry no mark; see `partialCostNote`. */
export function money(value: Money): string {
  if (!knownMoney(value)) return "—";
  const usd = value.usd;
  return usd !== 0 && Math.abs(usd) < 0.01 ? smallCurrency.format(usd) : currency.format(usd);
}

/** The one wording for a shown amount that leaves some costs out, for its tooltip and accessible name; null when every shown amount is whole. */
export function partialCostNote(...values: Money[]): string | null {
  return values.some(value => knownMoney(value) && (value.quality === "partial" || value.completeness !== "complete")) ? "Some costs aren't known yet" : null;
}

export function tokens(value: Tok): string {
  if (value.value == null || value.quality === "unknown") return "—";
  return compactNumber(value.value);
}

/** Token uncertainty is not a financial-cost warning; dashed amounts speak for themselves. */
export function partialTokenNote(value: Tok): string | null {
  return value.value != null && value.quality !== "unknown" && (value.quality === "partial" || value.completeness !== "complete")
    ? "Some token counts aren't known yet" : null;
}

/** Sum counters without promoting estimated partial evidence to a whole total. */
export function addTokens(...parts: Tok[]): Tok {
  const known = parts.filter(part => part.value != null && part.quality !== "unknown");
  if (!known.length) return { value: null, quality: "unknown", completeness: combineCompleteness(parts) };
  const quality: UsageQuality = known.length < parts.length || known.some(part => part.quality === "partial") ? "partial"
    : known.some(part => part.quality === "estimated") ? "estimated" : "reported";
  return { value: known.reduce((sum, part) => sum + (part.value ?? 0), 0), quality, completeness: combineCompleteness(parts) };
}

/** Sum of disjoint token kinds; reasoning and TTL splits are already included. */
export function totalTokens(totals: UsageTotals): Tok {
  return addTokens(totals.input, totals.output, totals.cache_read, totals.cache_write);
}

/** A plotting number. Unknown is 0 here; callers mark it with `quality` instead of showing it as free. */
export function usdOf(value: Money): number {
  return value.usd != null && value.quality !== "unknown" ? value.usd : 0;
}

/** Sums money keeping the weakest quality: anything unknown makes the total unknown-or-partial, never free. */
export function addMoney(...values: Money[]): Money {
  const known = values.filter(value => value.usd != null && value.quality !== "unknown");
  if (!known.length) return { usd: null, quality: "unknown", completeness: combineCompleteness(values) };
  return { usd: known.reduce((sum, value) => sum + value.usd!, 0), quality: combineQuality(values, known), completeness: combineCompleteness(values) };
}

/**
 * Combines breakdown rows' totals, as the ledger merges them. Medians don't
 * add, so a sum of more than one row has no first-token or latency median.
 */
export function addTotals(totals: readonly [UsageTotals, ...UsageTotals[]]): UsageTotals {
  if (totals.length === 1) return totals[0];
  const intervals = totals.flatMap(value => value.interval ? [value.interval] : []);
  const sum = (pick: (value: UsageTotals) => number) => totals.reduce((total, value) => total + pick(value), 0);
  return {
    interval: intervals.length ? {
      resolution: intervals.some(interval => interval.resolution === "day") ? "day" : "hour",
      start_ms: Math.min(...intervals.map(interval => interval.start_ms)),
      end_ms: Math.max(...intervals.map(interval => interval.end_ms)),
    } : null,
    requests: sum(value => value.requests),
    attempts: sum(value => value.attempts),
    failures: sum(value => value.failures),
    input: addTokens(...totals.map(value => value.input)),
    output: addTokens(...totals.map(value => value.output)),
    cache_read: addTokens(...totals.map(value => value.cache_read)),
    cache_write: addTokens(...totals.map(value => value.cache_write)),
    reasoning: addTokens(...totals.map(value => value.reasoning)),
    api_charges_usd: addMoney(...totals.map(value => value.api_charges_usd)),
    subscription_value_usd: addMoney(...totals.map(value => value.subscription_value_usd)),
    ttft_p50_ms: null,
    latency_p50_ms: null,
  };
}

/** Everything usage cost at API prices: API charges plus plan usage. Every combined cost total uses this one definition. */
export function totalCost(totals: Pick<UsageTotals, "api_charges_usd" | "subscription_value_usd">): Money {
  const parts = [totals.api_charges_usd, totals.subscription_value_usd];
  const total = addMoney(...parts);
  // A known zero beside an unknown part bounds nothing, so the total stays unknown rather than showing $0.00.
  if (total.usd === 0 && parts.some(part => part.usd == null || part.quality === "unknown")) return { usd: null, quality: "unknown", completeness: total.completeness };
  return total;
}

/** Message billing never presents subscription value as a charge. */
export function messageCostLabel(message: MessageUsage): string | null {
  const { api_charges_usd: api, subscription_value_usd: plan } = message.totals;
  if (message.included) return knownMoney(plan) ? `Included (≈${money(plan)} API)` : "Included";
  return knownMoney(api) ? money(api) : null;
}

export function resetsIn(ms: number, now: number): string {
  const minutes = Math.ceil((ms - now) / 60_000);
  if (minutes <= 0) return "Resetting";
  const days = Math.floor(minutes / 1440), hours = Math.floor((minutes % 1440) / 60), rest = minutes % 60;
  return `Resets in ${days ? `${days}d ${hours}h` : hours ? `${hours}h ${rest}m` : `${minutes}m`}`;
}
