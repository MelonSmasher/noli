import type { AccountKind, ProviderKind, RateLimitView } from "@melonsmasher/noli-contracts";

/** Claude subscriptions also report unified admission and usage-credit state. */
export function claudeSubscription(provider: ProviderKind | undefined, kind: AccountKind | undefined): boolean {
  return provider === "anthropic" && kind === "subscription";
}


/**
 * The provider last reported this Claude account at its usage limit, with no
 * reported reset passed yet. A blocked account receives no traffic, so an
 * old report still counts: "Check now" lets the next request recheck it.
 */
export function usageLimited(rateLimit: RateLimitView | null | undefined, now: number): boolean {
  return rateLimit?.status === "rejected" && (rateLimit.resets_ms == null || rateLimit.resets_ms > now);
}
