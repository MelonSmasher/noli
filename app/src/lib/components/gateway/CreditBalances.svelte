<script lang="ts">
  import type { CreditBalanceView } from "@melonsmasher/noli-contracts";
  import { relativeTime } from "$lib/format";
  let { credits, now = Date.now(), empty = true }: { credits: CreditBalanceView[]; now?: number; empty?: boolean } = $props();
  const number = new Intl.NumberFormat(undefined, { maximumFractionDigits: 4 });
  const reported = $derived(credits.filter(credit => credit.balance != null || credit.used != null || credit.limit != null || credit.enabled != null || credit.unlimited === true));
  function amount(value: number, unit: string): string { return `${number.format(value)}${unit ? ` ${unit}` : ""}`; }
</script>
<div class="credit-balances" aria-label="Provider-reported credits">
  {#each reported as credit (credit.label)}
    <div class="credit" class:stale={credit.stale} data-testid="credit-balance">
      <div class="credit-title">
        <strong>{credit.label}</strong>
        {#if credit.balance != null}<span data-testid="credit-remaining">{amount(credit.balance, credit.unit)} remaining</span>{/if}
      </div>
      <div class="credit-detail">
        {#if credit.used != null}<span>Used · {amount(credit.used, credit.unit)}</span>{/if}
        {#if credit.limit != null}<span>Limit · {amount(credit.limit, credit.unit)}</span>{/if}
        {#if credit.unlimited === true}<span>Unlimited</span>{/if}
        {#if credit.enabled != null}<span>{credit.enabled ? "Enabled" : "Disabled"}</span>{/if}
        <span class:stale-label={credit.stale}>{credit.stale ? "Stale · last reported" : "Reported"}{credit.observed_ms > 0 ? now - credit.observed_ms < 45_000 ? " just now" : ` ${relativeTime(credit.observed_ms, now)} ago` : " · time not reported"}</span>
      </div>
    </div>
  {:else}{#if empty}<p class="unknown">Provider credits not reported.</p>{/if}{/each}
</div>
<style>
  .credit-balances { display: flex; flex-direction: column; gap: 8px; }
  .credit { min-width: 0; padding: 9px 11px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--bg); }
  .credit-title { display: flex; justify-content: space-between; gap: 4px 12px; flex-wrap: wrap; align-items: baseline; font-size: var(--fs-xs); line-height: 1.5; overflow-wrap: anywhere; }
  strong { font-weight: 500; color: var(--text); } .credit-title > span { color: var(--text-2); font-variant-numeric: tabular-nums; } .stale-label { color: var(--warn); }
  .credit-detail { display: flex; gap: 6px 14px; flex-wrap: wrap; color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; margin-top: 4px; }
  .unknown { margin: 0; color: var(--muted); font-size: var(--fs-xs); }
  @media (max-width: 600px) { .credit-title { align-items: start; flex-direction: column; gap: 4px; } }
</style>
