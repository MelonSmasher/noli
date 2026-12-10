<script lang="ts">
  import type { ModelView, RoutingPolicyDto } from "@melonsmasher/noli-contracts";
  import { styledSelect } from "$lib/styled-select";
  import SettingsSection from "../settings/SettingsSection.svelte";
  import SettingsRow from "../settings/SettingsRow.svelte";
  import SettingsNotice from "../settings/SettingsNotice.svelte";
  import { isShortcut } from "./policy-form";

  let { policy, fleetPolicy, models, roles, fleet, machineLabel, overridden, disabled, onsave, onreset }: {
    policy: RoutingPolicyDto;
    fleetPolicy: RoutingPolicyDto;
    models: ModelView[];
    roles: readonly { name: string; label: string }[];
    fleet: boolean;
    machineLabel: string;
    overridden: Set<string>;
    disabled: (field: string) => boolean;
    onsave: (field: string, value: boolean | string) => Promise<void>;
    onreset: (field: string) => Promise<void>;
  } = $props();

  const prewalk = $derived(policy.prewalk ?? { enabled: false, target: "@smol" });
  const fleetPrewalk = $derived(fleetPolicy.prewalk ?? { enabled: false, target: "@smol" });
  const available = $derived(models.filter(model => model.enabled && !(model.status ?? "").startsWith("Not available")));
  const roleNames = $derived(roles.map(role => role.name));
  const roleOptions = $derived(roleNames.map(name => {
    const ancestors = name === "title" || name === "commit" ? [name, "smol", "default"] : [name, "default"];
    const route = ancestors.map(role => policy.roles[role]).find(route => route && available.some(model => model.id === route.primary));
    const label = roles.find(role => role.name === name)?.label;
    return { value: `@${name}`, label: `@${name}${label ? ` · ${label}` : ""}`, ready: !!route };
  }));
  const selectedAvailable = $derived(prewalk.target.startsWith("@")
    ? roleOptions.some(role => role.value === prewalk.target && role.ready)
    : available.some(model => model.id === prewalk.target));
  const selectedListed = $derived(prewalk.target.startsWith("@")
    ? roleOptions.some(role => role.value === prewalk.target)
    : available.some(model => model.id === prewalk.target));

  function targetLabel(target: string): string {
    const role = target.startsWith("@") ? roles.find(role => `@${role.name}` === target) : null;
    return role ? `${target} · ${role.label}` : models.find(model => model.id === target)?.name ?? target;
  }
</script>

<SettingsSection id="prewalk" title="Prewalk" description="Plan with this model, then hand off once to your main model." label="Prewalk defaults">
  {#snippet headerAction()}<span class="scope">{fleet ? "All machines" : machineLabel}</span>{/snippet}
  {#snippet footer()}<p class="note">{fleet ? "Shared defaults apply to every machine. " : ""}Changes to a busy session apply once current work finishes.</p>{/snippet}
  <SettingsRow title="Enable Prewalk" description="Use OMP’s native one-shot planning-to-implementation handoff.">
    {#snippet preference()}
      {#if !fleet}<small>{machineLabel} · {overridden.has("prewalk/enabled") ? "Machine override" : "Follows All machines"} · All machines: {fleetPrewalk.enabled ? "On" : "Off"}</small>{/if}
      {#if !fleet && overridden.has("prewalk/enabled")}<button class="reset" type="button" disabled={disabled("prewalk/enabled")} onclick={() => void onreset("prewalk/enabled")}>Use All machines</button>{/if}
    {/snippet}
    {#snippet control({ id, describedby })}
      <input {id} aria-describedby={describedby} data-field="prewalk/enabled" type="checkbox" role="switch" aria-label="Enable Prewalk" checked={prewalk.enabled} disabled={disabled("prewalk/enabled")} onchange={event => void onsave("prewalk/enabled", event.currentTarget.checked)} />
    {/snippet}
  </SettingsRow>
  <SettingsRow title="Planning model" description="A shared model or OMP role used for planning.">
    {#snippet preference()}
      {#if !fleet}<small>{machineLabel} · {overridden.has("prewalk/target") ? "Machine override" : "Follows All machines"} · All machines: {targetLabel(fleetPrewalk.target)}</small>{/if}
      {#if !fleet && overridden.has("prewalk/target")}<button class="reset" type="button" disabled={disabled("prewalk/target")} onclick={() => void onreset("prewalk/target")}>Use All machines</button>{/if}
    {/snippet}
    {#snippet control({ id, describedby })}
      <select {id} aria-describedby={describedby} data-field="prewalk/target" use:styledSelect class="select" aria-label="Prewalk Planning model" value={prewalk.target} disabled={disabled("prewalk/target")} onchange={event => void onsave("prewalk/target", event.currentTarget.value)}>
        {#if !selectedListed}<option value={prewalk.target} disabled>{targetLabel(prewalk.target)} · unavailable</option>{/if}
        <optgroup label="OMP roles">{#each roleOptions as role (role.value)}<option value={role.value} disabled={!role.ready}>{role.label}{role.ready ? "" : " · unavailable"}</option>{/each}</optgroup>
        <optgroup label="Shared models">{#each available.filter(model => !isShortcut(model) || model.id === prewalk.target) as model (model.id)}<option value={model.id}>{model.name} · {model.id}</option>{/each}</optgroup>
      </select>
    {/snippet}
  </SettingsRow>
  {#if !selectedAvailable}<SettingsNotice tone="warn">Planning model {targetLabel(prewalk.target)} isn't available on this machine. Pick another before using Prewalk.</SettingsNotice>{/if}
</SettingsSection>

<style>
  .scope, small { display: block; color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  .reset { align-self: flex-start; padding: 0; border: 0; background: none; color: var(--accent); font-size: var(--fs-xs); text-align: left; }
  .note { margin: 0; padding: 0 16px; color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
</style>
