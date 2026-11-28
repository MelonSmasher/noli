<script lang="ts">
  import type { ModelRuleDto, ModelView, RoutingPolicyDto } from "@melonsmasher/noli-contracts";
  import { modelField, updateModelRule } from "./policy-form";
  import SettingsSection from "../settings/SettingsSection.svelte";
  import SettingsRow from "../settings/SettingsRow.svelte";
  let { policy, fleetPolicy, models, fleet, overridden, disabled, onsave, onreset }: { policy: RoutingPolicyDto; fleetPolicy: RoutingPolicyDto; models: ModelView[]; fleet: boolean; overridden: Set<string>; disabled: (field: string) => boolean; onsave: (field: string, value: ModelRuleDto) => Promise<void>; onreset: (field: string) => Promise<void> } = $props();
  const patterns = $derived([...new Set(["*", ...models.flatMap(model => model.sources.map(source => `${source.provider}/*`)), ...Object.keys(fleetPolicy.models).filter(selector => selector.includes("*") || !selector.includes("/")), ...Object.keys(policy.models).filter(selector => selector.includes("*") || !selector.includes("/"))])]);
  let open = $state(false);
</script>
<SettingsSection id="model-availability" title="All-model & provider availability" description="Disabling here overrides individual model settings." collapsed={!open}>
  {#snippet headerAction()}<button class="btn ghost sm" type="button" aria-expanded={open} onclick={() => (open = !open)}>{open ? "Hide" : "Show"}</button>{/snippet}
    {#each patterns as selector (selector)}
      {@const field = modelField(selector)}
      <SettingsRow title={selector === "*" ? "All models" : selector.endsWith("/*") ? `All ${selector.slice(0, -2)} models` : selector}>
        {#snippet preference()}{#if !fleet}<small>All machines: {fleetPolicy.models[selector]?.hidden ? "Disabled" : "Enabled"}</small>{/if}{#if overridden.has(field)}<button class="reset" type="button" disabled={disabled(field)} onclick={() => void onreset(field)}>Use All machines</button>{/if}{/snippet}
        {#snippet control({ id })}<input {id} type="checkbox" role="switch" aria-label={`Enable ${selector === "*" ? "all models" : selector}`} checked={!policy.models[selector]?.hidden} disabled={disabled(field)} onchange={event => void onsave(field, updateModelRule(policy.models[selector], { hidden: !event.currentTarget.checked }))} />{/snippet}
      </SettingsRow>
    {/each}
</SettingsSection>

<style>
  small { display: block; color: var(--muted); font-size: var(--fs-xs); }
  .reset { display: block; align-self: flex-start; margin-top: 5px; border: 0; padding: 0; background: none; color: var(--accent); font-size: var(--fs-xs); }
</style>
