<script lang="ts">
  import { NativeSettingsController } from "$lib/native-settings.svelte";
  import { styledSelect } from "$lib/styled-select";
  import SettingsRow from "../settings/SettingsRow.svelte";
  import { APPROVAL_DESCRIPTION, APPROVAL_LABEL } from "$lib/labels";
  import type { NativeSettingChange } from "@melonsmasher/noli-contracts";

  let { machineId, profile, fleet }: { machineId: string; profile: string; fleet: boolean } = $props();
  const controller = new NativeSettingsController();
  const key = "tools.approvalMode";
  // Native `tools.approvalMode` values, described with the same copy as the composer picker.
  const modes = [
    { value: "always-ask", label: APPROVAL_LABEL.always_ask, description: APPROVAL_DESCRIPTION.always_ask },
    { value: "write", label: APPROVAL_LABEL.writes_only, description: APPROVAL_DESCRIPTION.writes_only },
    { value: "yolo", label: APPROVAL_LABEL.never, description: APPROVAL_DESCRIPTION.never },
  ];
  const setting = $derived(controller.snapshot?.settings.find(setting => setting.key === key));
  const value = $derived(fleet ? setting?.global ?? setting?.default : setting?.value ?? setting?.default);
  const supportedModes = $derived(setting?.value_type === "enum" ? modes.filter(mode => setting.choices.includes(mode.value)) : []);
  const mode = $derived(supportedModes.find(mode => mode.value === value));
  let selection = $state("");
  const ready = $derived(machineId === controller.machineId && profile === controller.profile);
  const blocked = $derived(!ready || controller.loading || controller.saving || !setting || !supportedModes.length || !!setting.locked || setting.sensitive || setting.requires_trust || (fleet && !setting.portable));
  const source = $derived(fleet ? setting?.global_override ? "All machines" : "OMP built-in default" : setting?.source === "machine" ? "This machine" : setting?.source === "global" ? setting.global_override ? "All machines" : "Managed profile configuration" : setting?.source === "default" ? "OMP built-in default" : setting?.source ?? "Unavailable");
  $effect(() => { fleet; void controller.load(machineId, profile); });
  $effect(() => { selection = mode?.value ?? ""; });
  async function save(change: NativeSettingChange) {
    try {
      if (!blocked && (change.op !== "set" || supportedModes.some(mode => mode.value === change.value))) await controller.apply(fleet ? "global" : "machine", change);
    } finally {
      // A rejected save must not leave the native/styled select on its attempted value.
      selection = mode?.value ?? "";
    }
  }
</script>

<SettingsRow title="Default approval mode" description="Used by new conversations until you pick a mode in the composer." controlId="default-approval-mode">
  {#snippet status()}
    {#if mode}<small>{mode.description} Source: {source} · profile {profile}.</small>{/if}
    {#if setting}<small>OMP built-in default: {modes.find(mode => mode.value === setting.default)?.label ?? "Unavailable"}.</small>{/if}
    {#if setting}<small>{setting.applicability}</small>{/if}
    {#if !fleet && setting?.machine_override}<button class="reset" type="button" disabled={blocked} onclick={() => void save({ op: "inherit", key })}>Use All machines</button>{/if}
    {#if fleet && setting?.global_override}<button class="reset" type="button" disabled={blocked} onclick={() => void save({ op: "inherit", key })}>Use OMP default</button>{/if}
    {#if controller.loading}<small role="status">Loading approval default…</small>
    {:else if controller.error}<small role="alert">{controller.error} <button class="reset" type="button" disabled={controller.saving} onclick={() => void controller.load(machineId, profile)}>Reload</button></small>
    {:else if !setting || !mode}<small role="alert">The installed OMP runtime does not report a supported approval default.</small>{/if}
    {#if setting?.locked || setting?.error}<small role="alert">{setting.locked || setting.error}</small>{/if}
    {#if setting && setting.status !== "applied"}<small role="status">Native setting status: {setting.status}. {setting.status === "conflict" ? "Resolve competing defaults in OMP → Advanced." : "Refresh after the native profile applies the change."}</small>{/if}
    {#if fleet}<small>Portable defaults synchronize through Mesh Global; machine overrides take precedence.</small>{/if}
  {/snippet}
  {#snippet control({ id, describedby })}
  <select use:styledSelect class="select" {id} aria-describedby={describedby} aria-busy={controller.loading || controller.saving} value={selection} disabled={blocked} onchange={event => { selection = event.currentTarget.value; void save({ op: "set", key, value: selection }); }}>
    {#if !mode}<option value="" disabled>Unavailable</option>{/if}
    {#each supportedModes as option}<option value={option.value}>{option.label}</option>{/each}
  </select>
  {/snippet}
</SettingsRow>

<style>
  small { display: block; color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  .reset { display: block; border: 0; padding: 0; margin-top: 6px; background: transparent; color: var(--accent); cursor: pointer; font: inherit; font-size: var(--fs-xs); }
  .reset:disabled { opacity: .5; cursor: default; }
</style>
