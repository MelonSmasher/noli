<script lang="ts">
  import type { RoutingPolicyDto } from "@melonsmasher/noli-contracts";
  import ModelComparison from "../usage/ModelComparison.svelte";
  import SettingsSection from "../settings/SettingsSection.svelte";
  import SettingsRow from "../settings/SettingsRow.svelte";

  let { policy, fleetPolicy, machineId, machineLabel, fleet, overridden, disabled, refreshKey = 0, onsave, onreset, onrole }: {
    policy: RoutingPolicyDto;
    fleetPolicy: RoutingPolicyDto;
    machineId: string;
    machineLabel: string;
    fleet: boolean;
    overridden: Set<string>;
    disabled: boolean;
    refreshKey?: number;
    onsave: (field: string, value: boolean) => Promise<void>;
    onreset: (field: string) => Promise<void>;
    onrole: (role: "judge") => void;
  } = $props();

  const enabled = $derived(policy.auto_model?.enabled ?? true);
  const fleetEnabled = $derived(fleetPolicy.auto_model?.enabled ?? true);
  const defaultForNewThreads = $derived(policy.auto_model?.default_for_new_threads ?? true);
  const fleetDefaultForNewThreads = $derived(fleetPolicy.auto_model?.default_for_new_threads ?? true);
</script>

<SettingsSection id="auto-inference" title="Auto Inference" icon="brain" description="Picks the best-value model and effort for each new thread." label="Auto Inference settings">
  {#snippet headerAction()}<span class="scope">{fleet ? "All machines" : machineLabel}</span>{/snippet}
  <SettingsRow title="Enable Auto Inference" description="Adds Auto to the model dropdown.">
    {#snippet preference()}
      {#if !fleet}<small>{machineLabel} · {overridden.has("auto_model/enabled") ? "Machine override" : "Follows All machines"} · All machines: {fleetEnabled ? "On" : "Off"}</small>{/if}
      {#if !fleet && overridden.has("auto_model/enabled")}<button class="reset" type="button" {disabled} onclick={() => void onreset("auto_model/enabled")}>Use All machines</button>{/if}
    {/snippet}
    {#snippet control({ id, describedby })}
      <input {id} aria-describedby={describedby} data-field="auto_model/enabled" type="checkbox" role="switch" aria-label="Enable Auto Inference" checked={enabled} {disabled} onchange={event => void onsave("auto_model/enabled", event.currentTarget.checked)} />
    {/snippet}
  </SettingsRow>
  <SettingsRow title="Use Auto Inference by default for new threads" description="New threads start with Auto selected. Existing threads are unchanged.">
    {#snippet preference()}
      {#if !fleet}<small>{machineLabel} · {overridden.has("auto_model/default_for_new_threads") ? "Machine override" : "Follows All machines"} · All machines: {fleetDefaultForNewThreads ? "On" : "Off"}</small>{/if}
      {#if !fleet && overridden.has("auto_model/default_for_new_threads")}<button class="reset" type="button" {disabled} onclick={() => void onreset("auto_model/default_for_new_threads")}>Use All machines</button>{/if}
    {/snippet}
    {#snippet control({ id, describedby })}
      <input {id} aria-describedby={describedby} data-field="auto_model/default_for_new_threads" type="checkbox" role="switch" aria-label="Use Auto Inference by default for new threads" checked={defaultForNewThreads} disabled={disabled || !enabled} onchange={event => void onsave("auto_model/default_for_new_threads", event.currentTarget.checked)} />
    {/snippet}
  </SettingsRow>
  <div class="explanation">
    <p>Auto picks once, before the first reply, and turns Prewalk off for that thread.</p>
    <p>The <button class="role-link" type="button" onclick={() => onrole("judge")}>Judge role</button> makes the pick. If it can't, Auto stops with an error rather than falling back.</p>
    {#if fleet}<p>Shared defaults apply to every machine unless overridden.</p>{/if}
  </div>
  <div class="comparison"><ModelComparison {machineId} {fleet} compact {refreshKey} /></div>
</SettingsSection>

<style>
  .scope, small { display: block; color: var(--muted); font-size: var(--fs-xs); line-height: 1.6; }
  p { margin: 8px 0 0; color: var(--muted); font-size: var(--fs-xs); line-height: 1.65; }
  .reset { align-self: flex-start; padding: 0; border: 0; background: transparent; color: var(--accent); font-size: var(--fs-xs); text-align: left; }
  .explanation { padding: 4px 16px 12px; }
  .comparison { padding: 12px 16px; }
  .role-link { display: inline; border: 0; padding: 0; background: transparent; color: var(--accent); font-size: inherit; text-decoration: underline; text-underline-offset: 2px; }
  .role-link:hover { color: var(--accent-strong); }
</style>
