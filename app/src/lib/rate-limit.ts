import type { AccountKind, ProviderKind, QuotaWindowView, RateLimitView } from "@melonsmasher/noli-contracts";

/** Claude subscriptions also report unified admission and usage-credit state. */
export function claudeSubscription(provider: ProviderKind | undefined, kind: AccountKind | undefined): boolean {
  return provider === "anthropic" && kind === "subscription";
}

/**
 * A Claude subscription shows no usage because the machine showing it has its
 * background usage checks off. `polling` is that machine's effective setting;
 * unknown (not loaded yet) never claims the checks are off.
 */
export function usageChecksOff(provider: ProviderKind | undefined, kind: AccountKind | undefined, windows: QuotaWindowView[], polling: boolean | undefined): boolean {
  return claudeSubscription(provider, kind) && polling === false && !windows.some(window => window.used_percent != null);
}

/**
 * The provider last reported this Claude account at its usage limit, with no
 * reported reset passed yet. A blocked account receives no traffic, so an
 * old report still counts: "Check now" lets the next request recheck it.
 */
export function usageLimited(rateLimit: RateLimitView | null | undefined, now: number): boolean {
  return rateLimit?.status === "rejected" && (rateLimit.resets_ms == null || rateLimit.resets_ms > now);
}
