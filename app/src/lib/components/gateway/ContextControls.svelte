<script lang="ts">
  import type { ModelView, RoutingPolicyDto } from "@melonsmasher/noli-contracts";
  import { compactNumber } from "@melonsmasher/noli-presentation/metrics";
  import SettingsSection from "../settings/SettingsSection.svelte";
  import SettingsRow from "../settings/SettingsRow.svelte";

  let { policy, fleetPolicy, model = null, fleet, overridden, disabled, onsave, onreset }: {
    policy: RoutingPolicyDto;
    fleetPolicy: RoutingPolicyDto;
    model?: ModelView | null;
    fleet: boolean;
    overridden: Set<string>;
    disabled: (field: string) => boolean;
    onsave: (field: string, enabled: boolean) => Promise<void>;
    onreset: (field: string) => Promise<void>;
  } = $props();

  const fields = [
    { key: "auto_compaction", label: "Auto-compaction", description: "OMP compacts context automatically before the context window fills.", defaultValue: true },
    { key: "extended_context", label: "Extended context", description: "Uses each model's full context window. Premium long-context pricing may apply.", defaultValue: false },
  ] as const;
  const metadata = $derived(model?.context_pricing ?? null);
  const verified = $derived(metadata?.pricing === "tiered" && typeof metadata.above_tokens === "number" && Number.isFinite(metadata.above_tokens) && metadata.above_tokens > 0);
</script>

{#if !model}
  <SettingsSection id="models-context" title="Context" label="Context defaults">
    {#snippet headerAction()}<span class="scope" data-testid="context-defaults">{fleet ? "All machines" : "This machine"}</span>{/snippet}
    {#each fields as field (field.key)}
      <SettingsRow title={field.label} description={field.description}>
        {#snippet preference()}
          {#if !fleet}<small>{overridden.has(field.key) ? "Machine override" : "Follows All machines"} · All machines: {(fleetPolicy[field.key] ?? field.defaultValue) ? "On" : "Off"}</small>{/if}
          {#if !fleet && overridden.has(field.key)}<button class="reset" type="button" disabled={disabled(field.key)} onclick={() => void onreset(field.key)}>Use All machines</button>{/if}
        {/snippet}
        {#snippet control({ id, describedby })}<input {id} aria-describedby={describedby} data-field={field.key} type="checkbox" role="switch" aria-label={field.label} checked={policy[field.key] ?? field.defaultValue} disabled={disabled(field.key)} onchange={event => void onsave(field.key, event.currentTarget.checked)} />{/snippet}
      </SettingsRow>
    {/each}
  </SettingsSection>
{:else}
  <section class="context-controls model-pricing" aria-label={`Context pricing for ${model.name}`} data-testid="model-context-pricing" data-model={model.id}>
    <div class="pricing">
      {#if verified && metadata && typeof metadata.above_tokens === "number"}
        <span>Standard pricing up to {compactNumber(metadata.above_tokens).toUpperCase()} input tokens; Extended context uses the full window</span>
      {:else}
        <span>{metadata?.pricing === "flat" ? "No published context premium" : "Context pricing unknown"}</span>
      {/if}
    </div>
  </section>
{/if}

<style>
  .model-pricing { min-width: 0; padding: 12px 0; border-top: 1px solid var(--border); }
  .pricing { color: var(--text); font-size: var(--fs-xs); line-height: 1.5; overflow-wrap: anywhere; }
  .scope, small { display: block; color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  .reset { align-self: flex-start; padding: 0; border: 0; background: none; color: var(--accent); font-size: var(--fs-xs); text-align: left; }
</style>
