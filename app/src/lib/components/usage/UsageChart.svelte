<script lang="ts">
  import type { UsagePoint, UsageQuality } from "@melonsmasher/noli-contracts";
  import { knownMoney, money, partialCostNote, partialTokenNote, tokens, totalTokens } from "@melonsmasher/noli-presentation/metrics";

  let { points, bucketMs, fromMs, toMs, label, mode = "usage" }: {
    points: UsagePoint[];
    bucketMs: number;
    fromMs: number;
    toMs: number;
    label: (ms: number) => string;
    mode?: "usage" | "costs";
  } = $props();
  const W = 640, H = 100, PAD = 4;
  let hover = $state<number | null>(null);
  type Measure = { value: number | null; quality: UsageQuality; incomplete: boolean; text: string };
  type Slot = { at: number; point: UsagePoint | null; primary: Measure; secondary: Measure };
  const empty: Measure = { value: 0, quality: "reported", incomplete: false, text: "0" };
  const primaryLabel = $derived(mode === "usage" ? "Tokens" : "API charges");
  const secondaryLabel = $derived(mode === "usage" ? "Requests" : "Plan usage at API prices");
  const slots = $derived.by(() => {
    const recorded = new Map(points.map(point => [point.start_ms, point]));
    const offset = bucketMs === 604_800_000 ? -259_200_000 : 0; // UTC Monday, matching the ledger.
    const result: Slot[] = [];
    for (let at = Math.floor((fromMs - offset) / bucketMs) * bucketMs + offset; at < toMs; at += bucketMs) {
      const point = recorded.get(at) ?? null;
      if (!point) { result.push({ at, point, primary: empty, secondary: empty }); continue; }
      if (mode === "usage") {
        const total = totalTokens(point.totals);
        result.push({ at, point,
          primary: { value: total.quality === "unknown" ? null : total.value ?? null, quality: total.quality, incomplete: total.completeness !== "complete", text: tokens(total) },
          secondary: { value: point.totals.requests, quality: "reported", incomplete: false, text: point.totals.requests.toLocaleString() },
        });
      } else {
        const api = point.totals.api_charges_usd, plan = point.totals.subscription_value_usd;
        result.push({ at, point,
          primary: { value: knownMoney(api) ? api.usd : null, quality: api.quality, incomplete: api.completeness !== "complete", text: money(api) },
          secondary: { value: knownMoney(plan) ? plan.usd : null, quality: plan.quality, incomplete: plan.completeness !== "complete", text: money(plan) },
        });
      }
    }
    return result;
  });
  function summarize(key: "primary" | "secondary") {
    let peak: Measure | null = null;
    let recorded = false, incomplete = false, estimated = false;
    for (const slot of slots) {
      // Empty buckets continue the curve at zero, but are not observed amounts.
      if (!slot.point) continue;
      recorded = true;
      const measure = slot[key];
      incomplete ||= measure.value === null || measure.incomplete || measure.quality === "partial";
      estimated ||= measure.quality === "estimated";
      if (measure.value !== null && (peak === null || measure.value > peak.value!)) peak = measure;
    }
    if (peak === null) return { value: 0, text: recorded ? "Amounts unknown" : "Nothing recorded", note: null };
    // Missing/nonfinal buckets can exceed the observed maximum. Do not claim a whole-period peak.
    const note = !incomplete ? null : mode === "costs"
      ? partialCostNote({ usd: peak.value, quality: "partial", completeness: "partial" })
      : partialTokenNote({ value: peak.value, quality: "partial", completeness: "partial" });
    return { value: peak.value!, text: `${incomplete ? "Known peak" : estimated ? "Estimated peak" : "Peak"} ${peak.text}`, note };
  }
  const primaryPeak = $derived(summarize("primary"));
  const secondaryPeak = $derived(summarize("secondary"));
  // Costs share a USD geometry scale, never a caption or a combined amount.
  const costPeak = $derived(Math.max(primaryPeak.value, secondaryPeak.value));
  const step = $derived((W - PAD * 2) / Math.max(1, slots.length));
  const activeIndex = $derived(hover === null ? null : Math.min(hover, slots.length - 1));
  const active = $derived(activeIndex === null ? null : slots[activeIndex] ?? null);
  const plots = $derived([
    { key: "primary" as const, label: primaryLabel, peak: primaryPeak, scale: mode === "costs" ? costPeak : primaryPeak.value },
    { key: "secondary" as const, label: secondaryLabel, peak: secondaryPeak, scale: mode === "costs" ? costPeak : secondaryPeak.value },
  ]);
  const x = (index: number) => PAD + (index + 0.5) * step;
  const height = (value: number, peak: number) => peak > 0 ? Math.max(0, value) / peak * (H - PAD * 2) : 0;
  const approximate = (measure: Measure) => measure.incomplete || measure.quality === "partial" || measure.quality === "estimated";
  function geometry(key: "primary" | "secondary", peak: number) {
    const runs: { area: string; line: string; estimated: string; markers: { x: number; y: number; approximate: boolean }[] }[] = [];
    let start = 0;
    while (start < slots.length) {
      if (slots[start]![key].value === null) { start++; continue; }
      let end = start;
      while (end + 1 < slots.length && slots[end + 1]![key].value !== null) end++;
      const coords: { x: number; y: number; approximate: boolean }[] = [];
      for (let index = start; index <= end; index++) {
        const measure = slots[index]![key];
        coords.push({ x: x(index), y: H - PAD - height(measure.value!, peak), approximate: approximate(measure) });
      }
      if (start === 0 && !slots[0]!.point) coords.unshift({ x: PAD, y: H - PAD, approximate: false });
      if (end === slots.length - 1 && !slots[end]!.point) coords.push({ x: W - PAD, y: H - PAD, approximate: false });
      const first = coords[0]!, last = coords[coords.length - 1]!;
      // Monotone cubic tangents flatten at turning points and cannot invent new extrema.
      const slopes = coords.slice(1).map((point, index) => (point.y - coords[index]!.y) / (point.x - coords[index]!.x));
      const tangents = coords.map((_, index) => {
        if (index === 0) return slopes[0] ?? 0;
        if (index === coords.length - 1) return slopes[index - 1] ?? 0;
        const before = slopes[index - 1]!, after = slopes[index]!;
        return before * after <= 0 ? 0 : 2 * before * after / (before + after);
      });
      let line = "", estimated = "", curve = "";
      for (let index = 1; index < coords.length; index++) {
        const before = coords[index - 1]!, current = coords[index]!;
        const third = (current.x - before.x) / 3;
        const segment = `C${before.x + third},${before.y + tangents[index - 1]! * third} ${current.x - third},${current.y - tangents[index]! * third} ${current.x},${current.y}`;
        const edge = `M${before.x},${before.y}${segment}`;
        curve += segment;
        if (before.approximate || current.approximate) estimated += edge;
        else line += edge;
      }
      runs.push({
        area: coords.length > 1 ? `M${first.x},${H - PAD}L${first.x},${first.y}${curve}L${last.x},${H - PAD}Z` : "",
        line, estimated,
        markers: coords.filter(point => coords.length === 1 || point.approximate),
      });
      start = end + 1;
    }
    return runs;
  }
  const traces = $derived(plots.map(plot => ({ ...plot, runs: geometry(plot.key, plot.scale) })));
  function describe(slot: Slot): string {
    if (!slot.point) return `${label(slot.at)}: nothing recorded`;
    const measures = `${label(slot.at)}: ${slot.primary.text} ${primaryLabel.toLowerCase()}, ${slot.secondary.text} ${secondaryLabel.toLowerCase()}`;
    if (mode === "usage") {
      const note = partialTokenNote(totalTokens(slot.point.totals));
      return `${measures}, ${slot.point.totals.attempts.toLocaleString()} attempts, ${slot.point.totals.failures.toLocaleString()} failed attempts${note ? `. ${note}` : ""}`;
    }
    const note = partialCostNote(slot.point.totals.api_charges_usd, slot.point.totals.subscription_value_usd);
    return note ? `${measures}. ${note}` : measures;
  }
  function move(event: PointerEvent) {
    const box = (event.currentTarget as SVGElement).getBoundingClientRect();
    hover = slots.length ? Math.max(0, Math.min(slots.length - 1, Math.floor((event.clientX - box.left) / box.width * slots.length))) : null;
  }
  function key(event: KeyboardEvent) {
    if (!slots.length) return;
    const last = slots.length - 1;
    const next = { ArrowRight: (activeIndex ?? -1) + 1, ArrowLeft: (activeIndex ?? last + 1) - 1, Home: 0, End: last }[event.key];
    if (next === undefined) return;
    event.preventDefault();
    hover = Math.max(0, Math.min(last, next));
  }
</script>

<figure class="chart" data-testid={mode === "usage" ? "usage-trend" : "cost-trend"}>
  <div class="plots">
    {#each traces as plot (plot.key)}
      <div class="plot-heading"><span><i class="swatch" class:secondary={plot.key === "secondary"}></i>{plot.label}</span><span class="scale" data-tooltip={plot.peak.note ?? undefined}>{plot.peak.text}{#if plot.peak.note}<span class="visually-hidden">. {plot.peak.note}</span>{/if}</span></div>
      <svg class:secondary={plot.key === "secondary"} viewBox="0 0 {W} {H}" preserveAspectRatio="none" role="slider" aria-label={`${plot.label} over time`} aria-valuemin={0} aria-valuemax={Math.max(0, slots.length - 1)} aria-valuenow={activeIndex ?? 0} aria-valuetext={active ? describe(active) : slots[0] ? `${describe(slots[0])}. Use the arrow keys to read each point.` : "Nothing recorded"} tabindex="0" onpointermove={move} onpointerleave={() => hover = null} onkeydown={key} onblur={() => hover = null}>
        <line class="baseline" x1={PAD} x2={W - PAD} y1={H - PAD} y2={H - PAD} />
        {#each plot.runs as run}
          {#if run.area}<path class="area" d={run.area} />{/if}
          {#if run.line}<path class="trace" d={run.line} />{/if}
          {#if run.estimated}<path class="trace approximate" d={run.estimated} />{/if}
          {#each run.markers as marker}
            <circle class="point" class:approximate={marker.approximate} cx={marker.x} cy={marker.y} r="2.5" />
          {/each}
        {/each}
        {#if activeIndex !== null && active}<line class="cursor" x1={x(activeIndex)} x2={x(activeIndex)} y1="0" y2={H} />{/if}
      </svg>
    {/each}
  </div>
  <figcaption>
    <div class="readout" aria-live="polite">{active ? describe(active) : slots.length ? `${label(Math.max(fromMs, slots[0]!.at))} to ${label(toMs)}. Hover or use the arrow keys to read each point.` : "Nothing recorded yet."}</div>
  </figcaption>
</figure>

<style>
  .chart { margin: 0; min-width: 0; }
  .plots { display: grid; gap: 8px; }
  .plot-heading { display: flex; justify-content: space-between; align-items: baseline; gap: 8px 12px; flex-wrap: wrap; color: var(--text-2); font-size: var(--fs-xs); }
  .scale { color: var(--muted); font-variant-numeric: tabular-nums; flex-shrink: 0; }
  svg { --series: var(--accent); display: block; width: 100%; height: 92px; margin-bottom: 8px; cursor: crosshair; border-radius: var(--radius-sm); }
  svg.secondary { --series: var(--info); }
  svg:focus-visible { outline: 1px solid var(--accent); outline-offset: 4px; }
  .baseline, .cursor { stroke: var(--border-strong); stroke-width: 1; vector-effect: non-scaling-stroke; }
  .area { fill: color-mix(in srgb, var(--series) 22%, transparent); }
  .trace { fill: none; stroke: var(--series); stroke-width: 2; stroke-linecap: round; stroke-linejoin: round; vector-effect: non-scaling-stroke; }
  .trace.approximate { stroke-dasharray: 4 3; }
  .point { fill: var(--series); stroke: var(--series); stroke-width: 1.5; vector-effect: non-scaling-stroke; }
  .point.approximate { fill: var(--bg); }
  figcaption { margin-top: 4px; color: var(--muted); font-size: var(--fs-xs); line-height: 1.6; }
  .readout { min-height: 1.6em; font-variant-numeric: tabular-nums; color: var(--text-2); }
  .swatch { display: inline-block; width: 8px; height: 8px; margin-right: 6px; border-radius: 2px; background: var(--accent); }
  .swatch.secondary { background: var(--info); }
</style>
