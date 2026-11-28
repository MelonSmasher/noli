<script lang="ts">
  import type { RateLimitView } from "@melonsmasher/noli-contracts";
  import { resetsIn } from "@melonsmasher/noli-presentation/metrics";
  import { quotaInvalidReason } from "$lib/quota-validity";
  import Icon from "../Icon.svelte";
  let { rateLimit, now = Date.now(), hasWindows = false }: { rateLimit: RateLimitView | null | undefined; now?: number; hasWindows?: boolean } = $props();
  const invalid = $derived(rateLimit ? quotaInvalidReason(rateLimit, now) : null);
  const status = $derived(rateLimit?.status === "rejected" ? "Limit reached" : rateLimit?.status === "allowed_warning" ? "Near limit" : rateLimit?.status === "allowed" ? hasWindows ? null : "Available" : rateLimit?.status?.replaceAll("_", " "));
  const extra = $derived(rateLimit?.overage_disabled_reason === "org_level_disabled" ? "Extra off" : rateLimit?.overage_disabled_reason === "out_of_credits" ? "Extra empty" : rateLimit?.overage_status === "rejected" ? "Extra blocked" : rateLimit?.overage_in_use ? "Extra active" : null);
</script>

{#if rateLimit && (status || extra)}
  <div class="rate-limit" class:stale={invalid !== null} data-testid="rate-limit" aria-label="Account limits">
    {#if status}<span class="status" class:limited={invalid === null && rateLimit.status !== "allowed"} data-testid="rate-limit-status"><Icon name={invalid ? "clock" : rateLimit.status === "allowed" ? "check" : "warn"} size={12} />{invalid ? "Last: " : ""}{status}</span>{/if}
    {#if extra}<span class="extra" data-testid="rate-limit-overage">{invalid ? "Last: " : ""}{extra}</span>{/if}
    {#if !hasWindows && !invalid && rateLimit.resets_ms != null}<span class="reset" aria-label={resetsIn(rateLimit.resets_ms, now)}><Icon name="refresh" size={12} />{resetsIn(rateLimit.resets_ms, now).replace("Resets in ", "")}</span>{/if}
  </div>
{/if}

<style>
  .rate-limit { display: flex; align-items: center; flex-wrap: wrap; gap: 4px 12px; min-width: 0; font-size: var(--fs-xs); line-height: 1.5; color: var(--muted); }
  .status, .reset { display: inline-flex; align-items: center; gap: 5px; }
  .status { color: var(--text-2); }
  .limited { color: var(--warn); }
  .stale .status { color: var(--muted); }
  .reset { font-variant-numeric: tabular-nums; }
</style>
