import type { QuotaStaleReason, QuotaWindowView } from "@melonsmasher/noli-contracts";

export type QuotaInvalidReason = QuotaStaleReason | "unavailable";
/** A provider-reported snapshot: a quota window or Claude's rate-limit state. */
export type QuotaObservation = Pick<QuotaWindowView, "observed_ms" | "resets_ms" | "stale" | "stale_reason">;

/** Keep the server's invalidation, and age snapshots between provider updates. */
export function quotaInvalidReason(window: QuotaObservation, now: number): QuotaInvalidReason | null {
  if (window.stale_reason === "observation_future" || window.observed_ms > now + 60_000) return "observation_future";
  if (window.stale_reason === "observation_old" || now - window.observed_ms > 900_000) return "observation_old";
  // A reset at/before the report is already elapsed, even if the display clock
  // was sampled shortly before that report arrived.
  if (window.stale_reason === "reset_elapsed" || (window.resets_ms != null && window.resets_ms <= Math.max(now, window.observed_ms))) return "reset_elapsed";
  return window.stale ? "unavailable" : null;
}
