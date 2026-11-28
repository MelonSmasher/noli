<script lang="ts">
  import type { UsageTotals } from "@melonsmasher/noli-contracts";
  import { tokens } from "@melonsmasher/noli-presentation/metrics";
  let { totals }: { totals: UsageTotals } = $props();
  const parts = $derived([
    { key: "input", label: "Input", value: totals.input, color: "var(--accent)" },
    { key: "output", label: "Output", value: totals.output, color: "var(--info)" },
    { key: "cache-read", label: "Cache read", value: totals.cache_read, color: "var(--muted)" },
    { key: "cache-write", label: "Cache write", value: totals.cache_write, color: "var(--warn)" },
  ].map(part => ({ ...part, known: part.value.quality !== "unknown" && part.value.value != null ? part.value.value : null })));
  const knownTotal = $derived(parts.reduce((sum, part) => sum + (part.known ?? 0), 0));
  const meaningful = $derived(parts.filter(part => part.known != null && part.known > 0).length > 1);
  const complete = $derived(parts.every(part => part.value.completeness === "complete" && part.value.quality === "reported" && part.known != null));
  const percent = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });
</script>

<section class="composition" aria-label="Token composition" data-testid="token-composition">
  <div class="heading"><h3>Where the tokens went</h3>{#if meaningful}<span>{complete ? "Share of all tokens" : "Share of known tokens"}</span>{/if}</div>
  {#if meaningful}
    <div class="track" aria-hidden="true">
      {#each parts as part (part.key)}
        {#if part.known != null && part.known > 0}<i class:approximate={part.value.completeness !== "complete" || part.value.quality !== "reported"} style:width={`${part.known / knownTotal * 100}%`} style:background-color={part.color}></i>{/if}
      {/each}
    </div>
  {/if}
  <dl>
    {#each parts as part (part.key)}
      <div><dt><i class="swatch" style:background={part.color}></i>{part.label}</dt><dd>{tokens(part.value)}{#if meaningful && part.known != null}<small>{percent.format(part.known / knownTotal * 100)}%</small>{/if}</dd></div>
    {/each}
  </dl>
  <p>Reasoning used {tokens(totals.reasoning)}. Output already includes it.</p>
</section>

<style>
  .composition { padding-top: 16px; border-top: 1px solid var(--border); }
  .heading { display: flex; justify-content: space-between; align-items: baseline; gap: 8px 16px; flex-wrap: wrap; }
  h3 { margin: 0; color: var(--text); font-size: var(--fs-sm); font-weight: 600; }
  .heading span { color: var(--muted); font-size: var(--fs-xs); }
  .track { display: flex; height: 10px; overflow: hidden; border-radius: 99px; margin: 14px 0 0; background: var(--bg); }
  .track i { height: 100%; }
  .track i.approximate { background-image: repeating-linear-gradient(135deg, transparent 0 3px, color-mix(in srgb, var(--bg) 35%, transparent) 3px 5px); }
  dl { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 12px; margin: 14px 0 0; }
  dt { color: var(--muted); font-size: var(--fs-xs); }
  dd { margin: 5px 0 0; color: var(--text); font-size: var(--fs-md); font-weight: 600; font-variant-numeric: tabular-nums; }
  dd small { margin-left: 8px; color: var(--faint); font-size: var(--fs-xs); font-weight: 400; }
  .swatch { display: inline-block; width: 7px; height: 7px; margin-right: 6px; border-radius: 2px; }
  p { margin: 14px 0 0; color: var(--muted); font-size: var(--fs-xs); line-height: 1.6; }
  @media (max-width: 600px) { dl { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
</style>
