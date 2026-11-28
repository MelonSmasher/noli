<script lang="ts">
  import SettingsSection from "../settings/SettingsSection.svelte";
  import SettingsEmpty from "../settings/SettingsEmpty.svelte";
  import SettingsLoading from "../settings/SettingsLoading.svelte";
  import SettingsNotice from "../settings/SettingsNotice.svelte";
  import { untrack } from "svelte";
  import { styledSelect } from "$lib/styled-select";
  import { NativeSettingsController } from "$lib/native-settings.svelte";
  import { isModelSetting, isGatewayManagedSetting, parseSetting, requiresSettingTrust, supportsSetting } from "$lib/native-settings";
  import type { NativeSetting } from "@melonsmasher/noli-contracts";
  import StructuredValue from "./StructuredValue.svelte";
  import { nativeModelValue } from "./native-model-form";
  let { machineId, profile, fleet }: { machineId: string; profile: string; fleet: boolean } = $props();
  const controller = new NativeSettingsController();
  let drafts = $state<Record<string, unknown>>({});
  let observed: Record<string, string> = {};
  let draftTarget = "";
  const ready = $derived(machineId === controller.machineId && profile === controller.profile);
  const settings = $derived(controller.snapshot?.settings.filter(setting => isModelSetting(setting) && !isGatewayManagedSetting(setting) && !setting.locked && !setting.sensitive) ?? []);
  $effect(() => { fleet; void controller.load(machineId, profile); });
  $effect(() => {
    const target = JSON.stringify([machineId, profile, fleet]);
    const reset = target !== draftTarget;
    draftTarget = target;
    const current = untrack(() => drafts);
    const next: Record<string, unknown> = {};
    const observations: Record<string, string> = {};
    for (const setting of settings) {
      const value = nativeModelValue($state.snapshot(setting), fleet);
      const signature = JSON.stringify([setting.value_type, value]);
      next[setting.key] = !reset && observed[setting.key] === signature ? untrack(() => current[setting.key]) : value;
      observations[setting.key] = signature;
    }
    observed = observations;
    drafts = next;
  });
  async function save(setting: NativeSetting) {
    await controller.apply(fleet ? "global" : "machine", { op: "set", key: setting.key, value: drafts[setting.key] });
  }
  let open = $state(false);
</script>
<SettingsSection id="generation-preferences" title="Generation preferences" collapsed={!open}>
  {#snippet description()}Sampling and other generation preferences. {fleet ? "Machine overrides take precedence." : "Applies to this machine."}{/snippet}
  {#snippet headerAction()}<button class="btn ghost sm" type="button" aria-expanded={open} onclick={() => (open = !open)}>{open ? "Hide" : "Show"}</button>{/snippet}
  {#if controller.loading}<SettingsLoading label="Loading installed preferences…" />
  {/if}
  {#if controller.error}<SettingsNotice tone="bad">{controller.error} <button class="btn ghost sm" type="button" disabled={controller.saving || controller.loading} onclick={() => controller.load(machineId, profile)}>Reload preferences</button></SettingsNotice>{/if}
  {#if !controller.loading && ready}
  {#if !settings.length}<SettingsEmpty icon="gear" title="The installed runtime reports no additional model preferences." />
  {:else}{#each settings as setting (setting.key)}
    {@const blocked = controller.saving || !supportsSetting(setting) || (fleet && !setting.portable) || setting.requires_trust}
    <details class="preference"><summary>{setting.label}<span>{fleet ? "All machines" : setting.machine_override ? "Machine override" : "Inherited"}</span></summary>
      <p>{setting.description}</p>
      <p>{setting.applicability}</p>
      {#if setting.error}<p class="error" role="alert">{setting.error}</p>{/if}
      {#if setting.status !== "applied"}<p role="status">Native setting status: {setting.status}. {setting.status === "conflict" ? "Choose a global value below to resolve competing changes." : "Reload to review native application."}</p>{/if}
      {#if setting.value_type === "enum"}<label>{setting.label}<select use:styledSelect class="select" disabled={blocked} value={String(drafts[setting.key])} onchange={event => drafts[setting.key] = parseSetting(setting, event.currentTarget.value)}>{#if !setting.choices.includes(drafts[setting.key])}<option value={String(drafts[setting.key])} disabled>{String(drafts[setting.key]) || "Not set"}</option>{/if}{#each setting.choices as choice}<option value={String(choice)}>{String(choice)}</option>{/each}</select></label>
      {:else}<StructuredValue value={drafts[setting.key]} label={setting.label} disabled={blocked} onchange={value => drafts[setting.key] = value} />{/if}
      {#if fleet && !setting.portable}<p>This preference stays on a machine. Choose that machine to edit it.</p>{:else if setting.requires_trust || requiresSettingTrust(setting.key, drafts[setting.key])}<p>This executable preference requires the native trusted configuration workflow.</p>{/if}
      {#if !supportsSetting(setting)}<p>The installed runtime does not support editing this preference.</p>{/if}
      <div class="actions"><button class="btn sm" type="button" disabled={blocked || requiresSettingTrust(setting.key, drafts[setting.key])} onclick={() => void save(setting)}>Save preference</button><button class="btn ghost sm" type="button" disabled={blocked} onclick={() => void controller.apply(fleet ? "global" : "machine", { op: "default", key: setting.key })}>Runtime default</button>{#if fleet && setting.global_override}<button class="btn ghost sm" type="button" disabled={blocked} onclick={() => void controller.apply("global", { op: "inherit", key: setting.key })}>Use inherited value</button>{:else if !fleet && setting.machine_override}<button class="btn ghost sm" type="button" disabled={blocked} onclick={() => void controller.apply("machine", { op: "inherit", key: setting.key })}>Use All machines</button>{/if}</div>
      {#if setting.candidates.length > 1}
        <fieldset><legend>Competing global changes</legend><p>The provisional value is from {setting.provisional_author}. Resolving changes Mesh Global, even when viewing a machine override.</p><div class="actions">
          {#each setting.candidates as candidate (`${candidate.author}/${candidate.sequence}`)}
            <button class="btn ghost sm" type="button" disabled={blocked || !setting.portable || !["set", "default", "inherit"].includes(candidate.mode) || requiresSettingTrust(setting.key, candidate.value)} onclick={() => { if (window.confirm("Use this value to resolve the global conflict on all authorized members?")) void controller.resolve(candidate.mode === "set" ? { op: "set", key: setting.key, value: candidate.value } : { op: candidate.mode === "default" ? "default" : "inherit", key: setting.key }); }}>{candidate.author} · {candidate.mode === "set" ? JSON.stringify(candidate.value) : candidate.mode === "default" ? "OMP default" : "Inherit"}</button>
          {/each}
        </div></fieldset>
      {/if}
    </details>
  {/each}{/if}
  {/if}
</SettingsSection>
<style>
  summary { cursor: pointer; font-size: var(--fs-md); font-weight: 500; }
  .select { min-height: 32px; font-size: var(--fs-sm); }
  p { font-size: var(--fs-xs); color: var(--muted); line-height: 1.6; } .preference { padding: 12px 16px; }
  .preference summary { display: flex; align-items: center; justify-content: space-between; gap: 12px; } summary span { font-size: var(--fs-xs); font-weight: 400; color: var(--muted); }
  .actions { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 14px; } label { display: flex; flex-direction: column; gap: 6px; font-size: var(--fs-xs); } .error { color: var(--bad); }
</style>
