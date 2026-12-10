<script lang="ts">
  import { tick, untrack } from "svelte";
  import { UiError } from "$lib/api";
  import { gatewayFor } from "$lib/gateway.svelte";
  import { store } from "$lib/store.svelte";
  import { ComparisonLoader, comparisonChart, comparisonCost, comparisonEffort, comparisonModelColors, comparisonOverview, comparisonPairKey, comparisonProvider, comparisonScore, comparisonSelection, describeComparisonPair, visibleComparison, type CostScale } from "@melonsmasher/noli-presentation/metrics";
  import { modelIdentity, type ModelIdentity } from "@melonsmasher/noli-presentation/brand";
  import Icon from "../Icon.svelte";
  import { EFFORT_LABEL } from "../gateway/policy-form";
  import ProviderMark from "../gateway/ProviderMark.svelte";
  import Skeleton from "../loading/Skeleton.svelte";
  import ProgressLine from "../loading/ProgressLine.svelte";

  let { machineId, fleet = false, compact = false, refreshKey = 0 }: {
    machineId: string;
    fleet?: boolean;
    compact?: boolean;
    refreshKey?: number;
  } = $props();

  const viewId = $props.id();
  const connected = $derived(store.isConnected(machineId));
  const gateway = $derived(gatewayFor(machineId));
  const machineLabel = $derived(store.machineLabel(machineId));
  const loader = new ComparisonLoader({
    target: () => ({ machineId, connected }),
    request: id => gatewayFor(id).call({ op: "models.comparison" }),
    unavailable: failure => failure instanceof UiError && failure.code === "gateway.unavailable",
    publish: state => { view = state; },
  });
  let view = $state.raw(loader.state);
  let plotHost = $state<HTMLElement>();
  let plotWidth = $state(720);
  let costScale = $state<CostScale>("linear");
  const result = $derived(visibleComparison(view, { machineId, connected }));
  const refreshing = $derived(view.loading && result !== null);
  const pairs = $derived(result?.pairs ?? []);
  const overview = $derived(comparisonOverview(pairs));
  const selection = $derived(comparisonSelection(pairs, view.selectedKey, view.hoverKey));
  const availability = $derived(JSON.stringify(gateway.accounts?.map(account => ({
    id: account.id, provider: account.provider, enabled: account.enabled,
    models: account.models, status: ["needs_sign_in", "disabled", "problem"].includes(account.status.status) ? account.status.status : "ready",
  })) ?? null));
  const catalogRevision = $derived(JSON.stringify(Object.entries(store.servers[machineId]?.info?.model_catalogs ?? {}).map(([profile, catalog]) => [profile, catalog?.fetched_ms, catalog?.auto_model_enabled])));
  const modelProviders = $derived(new Map(Object.values(store.servers[machineId]?.info?.model_catalogs ?? {}).flatMap(catalog => catalog?.models.map(model => [model.id, model.provider.split(", ")[0]] as const) ?? [])));
  const modelColors = $derived(comparisonModelColors(pairs));
  const chart = $derived(comparisonChart(pairs, plotWidth, costScale));
  const identity = (pair: { model: string; name: string }) => modelIdentity({ id: pair.model, name: pair.name, provider: comparisonProvider(pair.model, modelProviders) });
  const effort = (value: string) => comparisonEffort(value, EFFORT_LABEL);

  $effect(() => connected ? gateway.watch() : undefined);
  $effect(() => {
    machineId; connected;
    gateway.policy?.revision;
    availability; catalogRevision; refreshKey;
    untrack(() => loader.invalidate());
    return () => loader.release();
  });
  $effect(() => {
    const host = plotHost;
    if (!host) return;
    const resize = new ResizeObserver(entries => { plotWidth = Math.max(280, Math.round(entries[0]!.contentRect.width)); });
    resize.observe(host);
    return () => resize.disconnect();
  });

  async function pointKey(event: KeyboardEvent, index: number) {
    if (event.key === "Enter" || event.key === " ") { event.preventDefault(); loader.select(pairs[index]!); return; }
    const last = pairs.length - 1;
    const next = { ArrowRight: index + 1, ArrowDown: index + 1, ArrowLeft: index - 1, ArrowUp: index - 1, Home: 0, End: last }[event.key];
    if (next === undefined) return;
    event.preventDefault();
    const target = Math.max(0, Math.min(last, next));
    loader.select(pairs[target]!);
    await tick();
    plotHost?.querySelector<SVGGElement>(`[data-point-index="${target}"]`)?.focus();
  }
</script>

{#snippet modelName(shown: ModelIdentity)}{#if shown.short !== shown.full}<span aria-hidden="true">{shown.short}</span><span class="visually-hidden">{shown.full}</span>{:else}{shown.short}{/if}{/snippet}

<section class="comparison" class:compact aria-labelledby={`${viewId}-title`} data-testid={compact ? "auto-model-preview" : "model-comparison"} aria-busy={view.loading}>
  <header class="heading">
    {#if compact}
      <div>
        <h2 id={`${viewId}-title`}>Available to Auto Inference</h2>
        <p class="scope-note">{#if fleet}Showing {machineLabel}'s models.{:else}Models available on {machineLabel}.{/if}</p>
      </div>
    {:else}
      <h2 class="statement" id={`${viewId}-title`}>{result && pairs.length ? `${overview.frontier.length} best-value option${overview.frontier.length === 1 ? "" : "s"} out of ${pairs.length}` : "Cost against intelligence"}</h2>
    {/if}
    <button class="btn ghost sm" type="button" disabled={!connected || view.loading} onclick={() => void loader.load()} aria-label="Refresh model comparison"><Icon name="refresh" size={13} />{view.loading ? "Refreshing…" : "Refresh"}</button>
    {#if refreshing}<ProgressLine label={`Loading models on ${machineLabel}…`} />{/if}
  </header>

  {#if !connected}
    <div class="empty" role="status"><strong>Machine offline</strong><p>Reconnect {machineLabel} to compare its models.</p></div>
  {:else if view.unavailable}
    <div class="empty" role="status"><strong>Model comparison isn't available yet</strong><p>Update Noli on {machineLabel} to compare its models.</p></div>
  {:else if view.error}
    <p class="error" role="alert">{view.error}</p>
  {:else if view.loading && !result}
    <div class="loading-delay comparison-skeleton" aria-busy="true">
      <span class="visually-hidden" role="status">Loading models on {machineLabel}…</span>
      {#each ["62%", "46%", "54%"] as width (width)}
        <div class="comparison-skeleton-row"><Skeleton {width} height="18px" /><Skeleton width="20%" height="18px" /></div>
      {/each}
    </div>
  {:else if result}
    {#if result.data.stale}<p class="notice warn-text">Benchmarks are out of date. Refresh to update.</p>{/if}
    {#if !result.judge_model}<p class="notice warn-text">No Judge model on {machineLabel}, so Auto Inference can't run. Pick one under Roles.</p>{/if}
    {#if !result.enabled}<p class="notice">Auto Inference is off on this machine.</p>{/if}

    {#if pairs.length}
      {#if compact}
        <p class="pair-count">{overview.frontier.length} on the best-value line, out of {pairs.length} option{pairs.length === 1 ? "" : "s"}</p>
        <ul class="frontier-preview" aria-label="Best-value options">
          {#each overview.frontier as pair (comparisonPairKey(pair))}{@const shown = identity(pair)}<li><span class="model-identity" data-tooltip={shown.full}><ProviderMark provider={shown.mark ?? undefined} size={22} /><span>{@render modelName(shown)} <small>{effort(pair.effort)}</small></span></span><span>{comparisonCost(pair.cost_per_task_micros)} <small>per task, {comparisonScore(pair.intelligence_milli)} intelligence</small></span></li>{/each}
        </ul>
      {:else}
        <dl class="poles">
          {#each [{ name: "Costs least", pair: overview.cheapest }, { name: "Scores highest", pair: overview.smartest }] as pole (pole.name)}
            {#if pole.pair}
              {@const pair = pole.pair}
              <div>
                <dt>{pole.name}</dt>
                <dd><button type="button" class="pole" aria-pressed={selection.selected === pair} onclick={() => loader.select(pair)} style:--model={modelColors.get(pair.model)}>
                  <i></i><span class="pole-name">{pair.name}<small>{effort(pair.effort)}</small></span><span class="pole-figure">{comparisonCost(pair.cost_per_task_micros)}<small>{comparisonScore(pair.intelligence_milli)} intelligence</small></span>
                </button></dd>
              </div>
            {/if}
          {/each}
        </dl>
        <div class="chart-bar">
          <div class="legend" aria-label="Chart legend">
            {#each [...modelColors] as [model, color] (model)}<span><i class="dot" style:background={color}></i>{pairs.find(pair => pair.model === model)?.name ?? model}</span>{/each}
            <span><i class="line-key"></i>Best-value line</span>
          </div>
          <div class="cost-scale" role="group" aria-labelledby={`${viewId}-cost-scale`}>
            <span id={`${viewId}-cost-scale`}>Cost scale</span>
            <button type="button" class:active={costScale === "linear"} aria-pressed={costScale === "linear"} aria-controls={`${viewId}-chart`} onclick={() => costScale = "linear"}>Linear</button>
            <button type="button" class:active={costScale === "log"} aria-pressed={costScale === "log"} aria-controls={`${viewId}-chart`} onclick={() => costScale = "log"}>Log</button>
          </div>
        </div>
        <div class="plot-layout">
          <figure class="plot" bind:this={plotHost}>
            <svg id={`${viewId}-chart`} viewBox={`0 0 ${chart.width} ${chart.height}`} role="group" aria-labelledby={`${viewId}-chart-title`} aria-describedby={`${viewId}-chart-note`} data-testid="model-comparison-scatter" data-cost-scale={costScale}>
              <title id={`${viewId}-chart-title`}>Cost per benchmark task in US dollars ({costScale === "log" ? "log" : "linear"} scale) against intelligence score</title>
              {#each chart.ticks as gridTick, index (index)}
                <line class="grid" x1={chart.left} x2={chart.width - chart.right} y1={gridTick.y} y2={gridTick.y} />
                <text class="tick" x={chart.left - 10} y={gridTick.y + 3} text-anchor="end">{gridTick.intelligence}</text>
                <text class="tick" x={gridTick.x} y={chart.height - chart.bottom + 20} text-anchor="middle">{gridTick.cost}</text>
              {/each}
              <text class="axis-title" x={chart.left} y={16}>Intelligence</text>
              <text class="axis-title" x={(chart.left + chart.width - chart.right) / 2} y={chart.height - 9} text-anchor="middle">Cost per benchmark task{costScale === "log" ? ", log scale" : ""}</text>
              <polyline class="frontier-line" points={chart.frontierPoints} aria-hidden="true" />
              {#each pairs as pair, index (comparisonPairKey(pair))}
                <g class="point" class:frontier={pair.frontier} class:estimated={pair.estimated} class:selected={selection.selected === pair} class:inspected={selection.inspected === pair} role="button" tabindex={selection.index === index ? 0 : -1} aria-label={describeComparisonPair(pair, EFFORT_LABEL)} aria-pressed={selection.selected === pair} aria-describedby={`${viewId}-chart-note`} data-point-index={index} data-model={pair.model} data-effort={pair.effort} transform={`translate(${chart.x(pair)},${chart.y(pair)})`} onclick={() => loader.select(pair)} onkeydown={event => void pointKey(event, index)} onfocus={() => loader.select(pair)} onpointerenter={() => loader.hover(pair)} onpointerleave={() => loader.hover(null)}>
                  <title>{describeComparisonPair(pair, EFFORT_LABEL)}</title><circle class="hit" r="14" /><circle class="halo" r="11" /><circle class="point-mark" r={pair.frontier ? 7 : 5} fill={modelColors.get(pair.model)} />
                  {#if pair.frontier && chart.pointLabels}{@const right = chart.labelEnd(pair)}<text class="point-label" x={right ? -4 : 4} y="22" text-anchor={right ? "end" : "start"} aria-hidden="true">{pair.name} {effort(pair.effort)}</text>{/if}
                </g>
              {/each}
            </svg>
            <figcaption id={`${viewId}-chart-note`}>Points on the line are the best value. Arrow keys move between points.{costScale === "log" ? " Log scale; labels show real dollars." : ""}</figcaption>
          </figure>
          {#if selection.inspected}
            {@const inspected = selection.inspected}
            {@const shown = identity(inspected)}
            <aside class="point-detail" aria-live="polite" aria-atomic="true" data-testid="model-comparison-detail">
              <div class="detail-heading" data-tooltip={shown.full}><ProviderMark provider={shown.mark ?? undefined} size={28} /><div><strong>{@render modelName(shown)}</strong><span>{effort(inspected.effort)} effort</span></div></div>
              <dl><div><dt>Cost per task</dt><dd>{comparisonCost(inspected.cost_per_task_micros)}</dd></div><div><dt>Intelligence</dt><dd>{comparisonScore(inspected.intelligence_milli)}</dd></div></dl>
              <p class="frontier-label">{inspected.frontier ? "On the best-value line" : "Off the best-value line"}</p>
              <p>{inspected.judge_candidate ? result.enabled ? "Judge can pick this." : "Judge could pick this, but Auto Inference is off." : inspected.frontier ? "Not on Judge's shortlist." : "Another option scores higher for the same cost or less."}</p>
              <small class="identity">{inspected.model}<br />Benchmark record {inspected.record_id}</small>
            </aside>
          {/if}
        </div>
      {/if}
    {:else}
      <div class="empty" role="status"><strong>No models to compare</strong><p>Turn on or sign in to a model with benchmark data.</p></div>
    {/if}
    {#if pairs.length}
      <details class="pair-list">
        <summary>All options ({pairs.length})</summary>
        <div class="table-scroll"><table><caption class="visually-hidden">Compared models, with cost, intelligence and best-value status</caption><thead><tr><th>Model and effort</th><th class="num">Cost per task</th><th class="num">Intelligence</th><th>Status</th></tr></thead><tbody>
          {#each pairs as pair (comparisonPairKey(pair))}
            {@const shown = identity(pair)}
            <tr class:chosen={!compact && selection.selected === pair}>
              <td><div class="model-identity" data-tooltip={shown.full}><ProviderMark provider={shown.mark ?? undefined} size={22} /><div>{#if compact}<span>{@render modelName(shown)}, {effort(pair.effort)}</span>{:else}<button class="pair-button" type="button" aria-pressed={selection.selected === pair} onclick={() => loader.select(pair)}>{@render modelName(shown)}, {effort(pair.effort)}</button>{/if}<small>{pair.model}</small></div></div></td>
              <td class="num">{comparisonCost(pair.cost_per_task_micros)}</td><td class="num">{comparisonScore(pair.intelligence_milli)}</td><td>{pair.frontier ? "Best value" : "Available"}{pair.judge_candidate ? ", on Judge's shortlist" : ""}</td>
            </tr>
          {/each}
        </tbody></table></div>
      </details>
    {/if}
    <details class="exclusions" data-testid="comparison-exclusions"><summary>Not compared ({result.exclusions.length})</summary><ul>{#each result.exclusions as exclusion, index (`${exclusion.model}\0${exclusion.effort}\0${index}`)}<li><span>{exclusion.model}{exclusion.effort ? `, ${effort(exclusion.effort)}` : ""}</span><small>{exclusion.reason}</small></li>{:else}<li>Every available model is compared.</li>{/each}</ul></details>
    {#if !compact}
      <details class="about"><summary>How Auto Inference uses this</summary><p class="notice">Before the first reply, Judge picks one model and effort from the best-value line.</p></details>
    {/if}
  {/if}
</section>

<style>
  .comparison { min-width: 0; color: var(--text); font-size: var(--fs-sm); }
  .heading { position: relative; display: flex; align-items: flex-start; justify-content: space-between; gap: 12px; }
  h2 { margin: 0; font-size: var(--fs-lg); font-weight: 600; line-height: 1.4; }
  .heading .statement { max-width: 22ch; font-size: clamp(30px, 4.6vw, 52px); font-weight: 650; letter-spacing: -0.035em; line-height: 1.04; text-wrap: balance; }
  .comparison:not(.compact) > .heading { align-items: flex-end; padding-bottom: 6px; }
  /* The two ends of the trade-off, each a direct way to inspect that option. */
  .poles { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); margin: 26px 0 0; border-top: 1px solid var(--border); border-bottom: 1px solid var(--border); }
  .poles > div { min-width: 0; padding: 16px 24px 18px 0; }
  .poles > div + div { padding-left: 24px; border-left: 1px solid var(--border); }
  .poles dd { margin: 8px 0 0; }
  .pole { display: grid; grid-template-columns: auto minmax(0, 1fr) auto; align-items: center; gap: 12px; width: 100%; padding: 0; border: 0; background: transparent; color: var(--text); text-align: left; }
  .pole i { width: 12px; height: 12px; border-radius: 50%; background: var(--model); box-shadow: 0 0 0 3px color-mix(in srgb, var(--model) 25%, transparent); }
  .pole-name { display: flex; flex-direction: column; gap: 2px; min-width: 0; font-size: var(--fs-lg); font-weight: 600; overflow-wrap: anywhere; }
  .pole-figure { display: flex; flex-direction: column; align-items: flex-end; gap: 2px; font-size: 22px; font-weight: 600; letter-spacing: -0.01em; font-variant-numeric: tabular-nums; }
  .pole small { color: var(--muted); font-size: var(--fs-xs); font-weight: 400; letter-spacing: 0; }
  .pole:hover .pole-name, .pole[aria-pressed="true"] .pole-name { text-decoration: underline 2px var(--model); text-underline-offset: 4px; }
  .scope-note { margin: 4px 0 0; max-width: 68ch; color: var(--muted); font-size: var(--fs-xs); line-height: 1.6; }
  .notice { margin: 10px 0; max-width: 72ch; font-size: var(--fs-xs); color: var(--muted); line-height: 1.6; overflow-wrap: anywhere; }
  .warn-text { color: var(--warn); }
  .chart-bar { display: flex; align-items: flex-start; justify-content: space-between; gap: 12px 24px; margin: 24px 0 12px; }
  .cost-scale { display: flex; flex-shrink: 0; align-items: center; gap: 4px; color: var(--muted); font-size: var(--fs-xs); }
  .cost-scale > span { margin-right: 6px; }
  .cost-scale button { padding: 4px 10px; border: 1px solid var(--border); border-radius: var(--radius-sm); background: var(--panel); color: var(--text-2); font: inherit; cursor: pointer; }
  .cost-scale button:hover { background: var(--panel-hover); }
  .cost-scale button.active { border-color: var(--accent); background: var(--accent-soft); color: var(--text); }
  .cost-scale button:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .legend { display: flex; flex-wrap: wrap; gap: 6px 16px; color: var(--text-2); font-size: var(--fs-xs); }
  .legend span { display: inline-flex; align-items: center; gap: 6px; }
  .dot { width: 8px; height: 8px; border-radius: 50%; background: var(--text-2); }
  .line-key { width: 14px; height: 0; border-top: 1.5px solid var(--text-2); }
  .plot-layout { display: grid; grid-template-columns: minmax(0, 1fr) 230px; gap: 28px; align-items: start; margin-bottom: 20px; }
  .plot { min-width: 0; margin: 0; }
  svg { display: block; width: 100%; height: 380px; overflow: visible; background: var(--panel); border: 1px solid var(--border); border-radius: var(--radius-lg); }
  .grid { stroke: var(--border); stroke-width: 1; }
  .frontier-line { fill: none; stroke: var(--text-2); stroke-width: 2; stroke-linejoin: round; opacity: 0.7; }
  .point-label { fill: var(--text-2); font: 11px var(--font); font-weight: 500; pointer-events: none; paint-order: stroke; stroke: var(--panel); stroke-width: 5px; stroke-linejoin: round; }
  .selected .point-label, .inspected .point-label { fill: var(--text); }
  .tick { fill: var(--muted); font: 10px var(--font); font-variant-numeric: tabular-nums; }
  .axis-title { fill: var(--text-2); font: 11px var(--font); }
  .point { cursor: pointer; outline: none; }
  .hit { fill: transparent; }
  .point-mark { stroke: var(--panel); stroke-width: 1.5; }
  .frontier .point-mark { stroke: var(--text); stroke-width: 1.5; }
  .estimated .point-mark { stroke-dasharray: 2 2; }
  .halo { fill: transparent; stroke: transparent; stroke-width: 1.5; }
  .selected .halo, .inspected .halo, .point:focus-visible .halo { stroke: var(--text); }
  .point:focus-visible .halo { stroke: var(--accent); stroke-width: 2.5; }
  figcaption { margin-top: 8px; max-width: 76ch; font-size: var(--fs-xs); line-height: 1.6; color: var(--muted); }
  .point-detail { min-width: 0; padding: 4px 0 0 20px; border-left: 1px solid var(--border); }
  .detail-heading { display: flex; align-items: center; gap: 10px; overflow-wrap: anywhere; }
  .detail-heading > div { display: flex; flex-direction: column; gap: 2px; min-width: 0; }
  .detail-heading strong { font-size: var(--fs-md); font-weight: 600; }
  .detail-heading span, .point-detail p { font-size: var(--fs-xs); color: var(--muted); line-height: 1.6; }
  .point-detail dl { display: grid; gap: 12px; margin: 18px 0 14px; }
  dt { color: var(--muted); font-size: var(--fs-xs); }
  dd { margin: 3px 0 0; color: var(--text); font-variant-numeric: tabular-nums; overflow-wrap: anywhere; }
  .point-detail dd { font-size: 28px; font-weight: 650; letter-spacing: -0.02em; }
  .point-detail .frontier-label { color: var(--text); font-weight: 500; margin-bottom: 3px; }
  .point-detail p { margin: 5px 0; }
  .identity { display: block; margin-top: 12px; padding-top: 12px; border-top: 1px solid var(--border); color: var(--muted); font-size: var(--fs-xs); overflow-wrap: anywhere; line-height: 1.6; }
  details { margin-top: 0; padding: 12px 0; border-top: 1px solid var(--border); }
  details:last-of-type { border-bottom: 1px solid var(--border); }
  summary { color: var(--text-2); cursor: pointer; font-size: var(--fs-sm); font-weight: 500; }
  summary:hover { color: var(--text); }
  .table-scroll { min-width: 0; max-width: 100%; overflow-x: auto; margin-top: 12px; }
  table { width: 100%; min-width: 560px; border-collapse: collapse; text-align: left; font-size: var(--fs-xs); }
  th { font-weight: 400; color: var(--muted); padding: 8px; border-bottom: 1px solid var(--border-strong); white-space: nowrap; }
  td { padding: 10px 8px; color: var(--text-2); border-bottom: 1px solid var(--border); font-variant-numeric: tabular-nums; }
  td:not(:first-child) { white-space: nowrap; }
  .num { text-align: right; }
  td small { display: block; color: var(--muted); overflow-wrap: anywhere; margin-top: 4px; }
  tr.chosen { background: var(--accent-soft); }
  .pair-button { padding: 0; border: 0; background: transparent; color: var(--text); font-size: inherit; text-align: left; }
  .pair-button:hover { color: var(--accent); }
  .exclusions ul { list-style: none; padding: 0; margin: 12px 0 0; }
  .exclusions li { display: flex; flex-direction: column; gap: 4px; padding: 8px 0; color: var(--text-2); font-size: var(--fs-xs); overflow-wrap: anywhere; }
  .exclusions li + li { border-top: 1px solid var(--border); }
  .about .notice { margin-bottom: 0; }
  .model-identity { display: inline-flex; align-items: center; gap: 8px; min-width: 0; }
  .model-identity > div, .model-identity > span { min-width: 0; overflow-wrap: anywhere; }
  .exclusions small { color: var(--muted); line-height: 1.6; }
  .empty { margin-top: 16px; padding: 18px; border: 1px dashed var(--border-strong); border-radius: var(--radius-lg); }
  .empty strong { font-size: var(--fs-sm); font-weight: 500; }
  .empty p { margin: 6px 0 0; max-width: 72ch; color: var(--muted); line-height: 1.6; }
  .comparison-skeleton { display: grid; gap: 18px; margin: 24px 0; }
  .comparison-skeleton-row { display: flex; align-items: center; gap: 24px; }
  .error { color: var(--bad); overflow-wrap: anywhere; }
  .compact { padding-top: 14px; border-top: 1px solid var(--border); margin-top: 14px; }
  .compact h2 { font-size: var(--fs-sm); font-weight: 500; }
  .compact details { padding-block: 10px; }
  .pair-count { margin: 14px 0 8px; color: var(--text-2); font-size: var(--fs-xs); }
  .frontier-preview { list-style: none; padding: 0; margin: 0 0 12px; }
  .frontier-preview li { display: flex; flex-wrap: wrap; justify-content: space-between; gap: 4px 12px; padding: 7px 0; font-size: var(--fs-xs); color: var(--text-2); }
  .frontier-preview small { color: var(--muted); font-size: inherit; }
  .frontier-preview li + li { border-top: 1px solid var(--border); }
  @media (max-width: 900px) { .plot-layout { grid-template-columns: minmax(0, 1fr); gap: 16px; } .point-detail { padding: 16px 0 0; border-left: 0; border-top: 1px solid var(--border); } .point-detail dl { grid-template-columns: repeat(2, minmax(0, 1fr)); margin: 12px 0; } .chart-bar { flex-direction: column-reverse; } }
  @media (max-width: 520px) { .heading { flex-wrap: wrap; } .poles { grid-template-columns: minmax(0, 1fr); } .poles > div + div { padding-left: 0; border-left: 0; border-top: 1px solid var(--border); } }
</style>
