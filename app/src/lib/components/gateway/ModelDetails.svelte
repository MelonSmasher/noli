<script lang="ts">
  import type { ModelControls, ModelMetadata, ModelSource, ModelView } from "@melonsmasher/noli-contracts";
  import { compactNumber } from "@melonsmasher/noli-presentation/metrics";
  let { model, sources = model.sources }: { model: ModelView; sources?: ModelSource[] } = $props();
  const state = (value: boolean | null | undefined) => value == null ? "Unknown" : value ? "Supported" : "Not supported";
  const list = (values: string[] | null | undefined) => values == null ? "Not reported" : values.length ? values.join(", ") : "None advertised";
  const tokens = (value: number | null | undefined) => value == null || value === 0 ? "Not reported" : `${compactNumber(value)} tokens`;
  const tiers = (metadata: ModelMetadata | null | undefined) => metadata?.service_tiers == null ? "Not reported" : metadata.service_tiers.length ? metadata.service_tiers.map(tier => tier.name ? `${tier.name} (${tier.id})` : tier.id).join(", ") : "None advertised";
  const controlLabels: [keyof ModelControls, string][] = [["max_tokens", "Output cap"], ["temperature", "Temperature"], ["top_p", "Top-p"], ["stop", "Stop sequences"], ["service_tier", "Service tier"]];
  const controls = (value: ModelControls | null | undefined) => value == null ? "Not reported" : controlLabels.filter(([key]) => value[key]).map(([, label]) => label).join(", ") || "None supported";
</script>

<section class="model-details" aria-label={`${model.name} discovered details`} data-testid="model-discovered-details">
  {#if model.metadata?.description}<p class="description">{model.metadata.description}</p>{/if}
  <div class="detail-heading"><h3>Discovered capabilities</h3><span class="provenance">Provider catalog{model.stale ? " · needs refresh" : ""}</span></div>
  <dl class="detail-grid">
    <div><dt>Active context</dt><dd>{tokens(model.context)}</dd></div>
    <div><dt>Published maximum context</dt><dd>{tokens(model.metadata?.max_context_window)}</dd></div>
    <div><dt>Output limit</dt><dd>{tokens(model.max_output_tokens)}</dd></div>
    <div><dt>Default thinking effort</dt><dd>{model.metadata?.default_effort ?? "Not reported"}</dd></div>
    <div><dt>Strict function schemas</dt><dd>{state(model.strict_tools)}</dd></div>
    <div><dt>Advertised service tiers</dt><dd data-testid="model-common-service-tiers">{tiers(model.metadata)}</dd></div>
    <div><dt>Provider aliases</dt><dd>{list(model.metadata?.aliases)}</dd></div>
    <div><dt>Variant of</dt><dd>{model.metadata?.variant_of ?? "Not reported"}</dd></div>
  </dl>
  <p class="boundary-note">Shows only controls every source supports. Per-account details are below.</p>
  <div class="controls" aria-label="Shared generation controls">
    {#each [ ["Output cap", model.controls?.max_tokens], ["Temperature", model.controls?.temperature], ["Top-p", model.controls?.top_p], ["Stop sequences", model.controls?.stop], ["Service-tier selection", model.controls?.service_tier] ] as [label, supported]}
      <span class="control" class:supported={supported === true}><span>{label}</span><small>{supported == null ? "Unknown" : supported ? "Available" : "Unavailable"}</small></span>
    {/each}
  </div>
  <details class="source-details">
    <summary>Account advertisements <span class="count">{sources.length}</span></summary>
    <div class="sources">
      {#each sources as source (source.account_id)}
        <article class="source-card" class:disabled={!source.enabled} data-testid="model-source-details" data-account={source.account_id}>
          <div class="source-heading"><div><strong>{source.label}</strong><small>{source.channel || "Channel not reported"}</small></div><span class="status">{source.available ? "Available" : !source.enabled ? "Disabled" : "Unavailable"}</span></div>
          {#if source.unavailable_reason}<p class="source-reason">{source.unavailable_reason}</p>{/if}
          {#if source.metadata?.description}<p class="description">{source.metadata.description}</p>{/if}
          <dl class="detail-grid source-grid">
            <div><dt>Upstream identity</dt><dd class="mono">{source.upstream_model || "Not reported"}</dd></div>
            <div><dt>Service tiers</dt><dd>{tiers(source.metadata)}</dd></div>
            <div><dt>Context / published maximum</dt><dd>{tokens(source.context_window)} / {tokens(source.metadata?.max_context_window)}</dd></div>
            <div><dt>Default effort</dt><dd>{source.metadata?.default_effort ?? "Not reported"}</dd></div>
            <div><dt>Strict function schemas</dt><dd>{state(source.strict_tools)}</dd></div>
            <div><dt>Cyber access programs</dt><dd>{list(source.metadata?.cyber_programs)}</dd></div>
            <div><dt>Provider aliases</dt><dd>{list(source.metadata?.aliases)}</dd></div>
            <div><dt>Variant of</dt><dd>{source.metadata?.variant_of ?? "Not reported"}</dd></div>
            <div><dt>WebSocket preference</dt><dd>{source.metadata?.prefer_websockets == null ? "Not reported" : source.metadata.prefer_websockets ? "Preferred" : "Not preferred"}</dd></div>
            <div><dt>Native Lite compaction</dt><dd>{source.metadata?.use_responses_lite == null ? "Not reported" : source.metadata.use_responses_lite ? "Preferred" : "Not preferred"}</dd></div>
            <div><dt>Tool mode</dt><dd>{source.metadata?.tool_mode === "code_mode_only" ? "Code mode only" : source.metadata?.tool_mode ?? "Not reported"}</dd></div>
            <div><dt>Provider visibility / priority</dt><dd>{source.metadata?.visibility ?? "Not reported"} / {source.metadata?.priority ?? "Not reported"}</dd></div>
            <div><dt>Generation controls</dt><dd>{controls(source.controls)}</dd></div>
          </dl>
          {#if source.metadata?.service_tiers?.some(tier => tier.description)}
            <ul class="tier-descriptions">{#each source.metadata.service_tiers as tier}{#if tier.description}<li><strong>{tier.name ?? tier.id}</strong> — {tier.description}</li>{/if}{/each}</ul>
          {/if}
        </article>
      {/each}
    </div>
  </details>
</section>

<style>
  .model-details { margin: 14px 0; padding-top: 14px; border-top: 1px solid var(--border); }
  .detail-heading, .source-heading { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
  h3 { margin: 0; font-size: var(--fs-xs); font-weight: 600; } .provenance, .boundary-note, .source-reason { color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  .description { margin: 0 0 12px; font-size: var(--fs-sm); line-height: 1.5; }
  .detail-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 12px 20px; margin: 14px 0; }
  .detail-grid div { min-width: 0; } dt { color: var(--muted); font-size: var(--fs-xs); margin-bottom: 4px; } dd { margin: 0; font-size: var(--fs-xs); line-height: 1.5; overflow-wrap: anywhere; }
  .controls { display: flex; flex-wrap: wrap; gap: 8px; margin: 12px 0; } .control { display: flex; gap: 7px; align-items: center; padding: 5px 8px; border: 1px solid var(--border); border-radius: 6px; font-size: var(--fs-xs); } .control small { color: var(--muted); } .control.supported small { color: var(--ok); }
  summary { cursor: pointer; font-size: var(--fs-xs); font-weight: 500; padding: 8px 0; } .count { color: var(--muted); margin-left: 6px; }
  .sources { display: grid; gap: 10px; margin-top: 8px; } .source-card { padding: 12px; border: 1px solid var(--border); border-radius: 8px; background: var(--panel); } .source-card.disabled { border-style: dashed; }
  .source-heading strong { font-size: var(--fs-xs); } .source-heading small { display: block; margin-top: 3px; color: var(--muted); font-size: var(--fs-xs); } .status { color: var(--muted); font-size: var(--fs-xs); }
  .tier-descriptions { margin: 8px 0; padding-left: 18px; font-size: var(--fs-xs); line-height: 1.6; } .mono { font-family: var(--mono); }
  @media (max-width: 600px) { .detail-grid { grid-template-columns: minmax(0, 1fr); gap: 10px; } .detail-heading { align-items: flex-start; flex-direction: column; gap: 5px; } }
</style>
