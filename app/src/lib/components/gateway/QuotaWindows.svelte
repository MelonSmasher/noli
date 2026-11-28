<script lang="ts">
  import type { QuotaWindowView } from "@melonsmasher/noli-contracts";
  import { resetsIn } from "@melonsmasher/noli-presentation/metrics";
  import { relativeTime } from "$lib/format";
  import { quotaInvalidReason, type QuotaInvalidReason } from "$lib/quota-validity";
  import Icon from "../Icon.svelte";
  let { windows, now = Date.now(), empty = true }: { windows: QuotaWindowView[]; now?: number; empty?: boolean } = $props();
  const usageFormat = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });
  const duration = (at: number) => resetsIn(at, now).replace("Resets in ", "");
  function freshness(window: QuotaWindowView, reason: QuotaInvalidReason): string {
    if (reason === "observation_future") return "Clock mismatch";
    if (reason === "reset_elapsed") return "Awaiting update";
    if (reason === "unavailable" || window.observed_ms <= 0) return "Unavailable";
    return now - window.observed_ms < 60_000 ? "Stale" : `Stale · ${relativeTime(window.observed_ms, now)}`;
  }
</script>

<div class="quota-windows" aria-label="Plan usage">
  {#each windows as window (window.label)}
    {@const used = window.used_percent}
    {@const reason = quotaInvalidReason(window, now)}
    {@const high = reason === null && used != null && used >= 85}
    {@const reset = window.resets_ms}
    {@const depletion = window.depletion_ms}
    {@const forecast = reason === null && used != null && used < 100 && (window.burn_rate_percent_per_hour ?? 0) > 0 && depletion != null && depletion > now && (reset == null || depletion < reset)}
    <div class="quota" class:stale={reason !== null} data-testid="quota-window" data-window={window.label}>
      <div class="line">
        <strong>{window.label}</strong>
        <span class="amount" class:high>{#if high}<Icon name="warn" size={12} />{/if}{used == null ? "—" : `${usageFormat.format(used)}%`}</span>
      </div>
      <div class="track" class:unknown={used == null} role={used == null ? "img" : "meter"} aria-label={`${window.label} usage${reason ? `, ${freshness(window, reason)}` : ""}${used == null ? ", unknown" : ""}`} aria-valuemin={used == null ? undefined : 0} aria-valuemax={used == null ? undefined : 100} aria-valuenow={used == null ? undefined : Math.max(0, Math.min(100, used))} aria-valuetext={used == null ? undefined : `${usageFormat.format(used)}% used`}>
        <i class:high style:width={`${Math.max(0, Math.min(100, used ?? 0))}%`}></i>
      </div>
      <div class="timing">
        <span data-testid="quota-reset" aria-label={reset == null ? "Reset unknown" : reason === "observation_future" ? "Reset timing unknown" : reason === "reset_elapsed" || reset <= Math.max(now, window.observed_ms) ? "Reset due" : resetsIn(reset, now)}>
          <Icon name="refresh" size={12} />{reset == null || reason === "observation_future" ? "Reset —" : reason === "reset_elapsed" || reset <= Math.max(now, window.observed_ms) ? "Reset due" : duration(reset)}
        </span>
        {#if reason}
          <span class="warning" data-testid="quota-freshness"><Icon name="clock" size={12} />{freshness(window, reason)}</span>
        {:else if forecast && depletion != null}
          <span class="warning" data-testid="quota-depletion" aria-label={`Estimated ${window.label} quota depletion in ${duration(depletion)}`}><Icon name="warn" size={12} />Empty in ~{duration(depletion)}</span>
        {/if}
      </div>
    </div>
  {:else}{#if empty}<p>No quota data</p>{/if}{/each}
</div>

<style>
  .quota-windows { display: grid; gap: 16px; min-width: 0; }
  .quota { min-width: 0; }
  .line { display: flex; justify-content: space-between; align-items: baseline; gap: 4px 12px; font-size: var(--fs-xs); line-height: 1.5; }
  strong { font-weight: 500; overflow-wrap: anywhere; }
  .amount { display: inline-flex; align-items: center; gap: 5px; flex-shrink: 0; color: var(--text); font-variant-numeric: tabular-nums; }
  .amount.high, .warning { color: var(--warn); }
  .track { height: 6px; margin: 6px 0; background: var(--panel-active); border-radius: 99px; overflow: hidden; }
  .track.unknown { background: repeating-linear-gradient(90deg, var(--panel-active) 0 5px, var(--border) 5px 7px); }
  i { display: block; height: 100%; background: var(--info); border-radius: inherit; }
  i.high { background: var(--warn); }
  .stale i { background: repeating-linear-gradient(135deg, var(--muted) 0 3px, color-mix(in srgb, var(--muted) 45%, var(--panel)) 3px 5px); }
  .timing { display: flex; justify-content: space-between; flex-wrap: wrap; gap: 3px 12px; color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; font-variant-numeric: tabular-nums; }
  .timing > span { display: inline-flex; align-items: center; gap: 5px; }
  p { margin: 0; color: var(--muted); font-size: var(--fs-xs); }
</style>
