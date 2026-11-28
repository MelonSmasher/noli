<script lang="ts">
  import { untrack } from "svelte";
  import { styledSelect } from "$lib/styled-select";
  import { NativeSettingsController } from "$lib/native-settings.svelte";
  import { TOOL_REPORT_CHOICES, TOOL_REPORT_SETTING_KEY, toolReportConsent, type ToolReportConsent } from "./tool-report-settings";
  import type { ScopeResult } from "$lib/settings-scope";
  import { settingsScope as scope } from "$lib/settings-scope.svelte";
  import { store } from "$lib/store.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import SettingsLoading from "./SettingsLoading.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";

  let controllers = $state<Record<string, NativeSettingsController>>({});
  let selection = $state("unset");
  let saving = $state(false);
  let saveError = $state("");

  const machines = $derived(scope.connectedIds.map(id => {
    const controller = controllers[id];
    const setting = controller?.snapshot?.settings.find(setting => setting.key === TOOL_REPORT_SETTING_KEY);
    const value = toolReportConsent(setting);
    const problem = !controller || controller.loading ? "" : controller.error
      || (!controller.snapshot ? "Native settings could not be loaded." : !setting ? "Tool issue reporting is unavailable in this Oh My Pi runtime." : value === null ? "Oh My Pi returned an unsupported tool-report preference." : setting.locked || setting.error || "");
    return { id, controller, setting, value, problem };
  }));
  const loading = $derived(machines.some(machine => !machine.controller || machine.controller.loading));
  const ready = $derived(machines.length > 0 && machines.every(machine => !!machine.controller?.snapshot && !!machine.setting && machine.value !== null));
  const mixed = $derived(ready && machines.some(machine => machine.value !== machines[0]!.value));
  const effective = $derived(mixed ? "__noli_mixed__" : machines[0]?.value ?? "unset");
  const disabled = $derived(scope.busy || loading || !ready || machines.some(machine => !!machine.setting?.locked || machine.controller?.saving));

  $effect(() => {
    scope.target;
    const profiles = scope.connectedIds.map(id => ({ id, profile: store.settings[id] ? store.settings[id]!.omp?.default_profile ?? "default" : null }));
    untrack(() => {
      const next: Record<string, NativeSettingsController> = {};
      for (const { id, profile } of profiles) {
        if (profile === null) continue;
        const current = controllers[id];
        if (current?.profile === profile) next[id] = current;
        else {
          const controller = new NativeSettingsController();
          next[id] = controller;
          void controller.load(id, profile);
        }
      }
      for (const [id, controller] of Object.entries(controllers)) if (next[id] !== controller) controller.dispose();
      controllers = next;
    });
  });
  // Controllers are created after setup, so this component releases them itself.
  $effect(() => () => { for (const controller of Object.values(untrack(() => controllers))) controller.dispose(); });
  $effect(() => { selection = effective; });
  $effect(() => { scope.target; saveError = ""; });

  async function reload(id: string) {
    const controller = controllers[id];
    if (controller && !scope.busy && !controller.loading && store.isConnected(id)) await controller.load(id, controller.profile);
  }

  async function save(value: ToolReportConsent) {
    if (disabled || !TOOL_REPORT_CHOICES.some(option => option.value === value)) return;
    // Capture the entire selection: an All machines save never writes only its display representative.
    const targets = scope.ids.map(id => ({ id, label: store.machineLabel(id), connected: store.isConnected(id), controller: controllers[id] }));
    saving = true;
    scope.busy = true;
    scope.error = "";
    saveError = "";
    scope.results = [];
    try {
      scope.results = await Promise.all(targets.map(async target => {
        const result = (status: ScopeResult["status"], message: string): ScopeResult => ({ id: target.id, label: target.label, status, message });
        if (!target.connected) return result("offline", "Skipped — offline. No change is queued.");
        if (!target.controller?.snapshot) return result("failed", "Native settings have not loaded. Nothing was saved.");
        if (!store.isConnected(target.id)) return result("failed", "The machine disconnected. No change was queued.");
        const saved = await target.controller.apply("machine", { op: "set", key: TOOL_REPORT_SETTING_KEY, value });
        const setting = target.controller.snapshot?.settings.find(setting => setting.key === TOOL_REPORT_SETTING_KEY);
        if (saved && !setting?.error && toolReportConsent(setting) === value) return result("saved", "Tool-report preference saved.");
        return result("failed", target.controller.error || setting?.error || "The native preference was not applied. Reload this machine’s settings and try again.");
      }));
      const failures = scope.results.filter(result => !["saved", "offline"].includes(result.status));
      if (failures.length) saveError = scope.error = `${failures.map(result => result.label).join(", ")}: ${failures[0]!.message}`;
    } finally {
      selection = effective;
      saving = false;
      scope.busy = false;
      scope.version += 1;
    }
  }
</script>

<SettingsSection id="privacy" title="Privacy">
  <SettingsRow id="tool-issue-reporting" title="Tool issue reporting" description="Lets Oh My Pi report tool problems. Ask prompts in the thread." controlId="tool-report-consent">
    {#snippet control({ id, describedby })}
      <select use:styledSelect class="select" {id} aria-describedby="{describedby} tool-report-scope" aria-busy={loading || saving} data-mixed={mixed} {disabled} bind:value={selection} onchange={event => { void save(event.currentTarget.value as ToolReportConsent); }}>
        {#if mixed}<option value="__noli_mixed__" disabled>Mixed across machines</option>{/if}
        {#each TOOL_REPORT_CHOICES as option}<option value={option.value}>{option.label}</option>{/each}
      </select>
    {/snippet}
    {#snippet status()}
      <span id="tool-report-scope">{#if scope.fleet}Saved on every connected machine.{:else}Saved on {scope.label}.{/if}</span>
      {#if mixed}
        <details class="machine-values">
          <summary>Different values across connected machines</summary>
          <dl>{#each machines as machine (machine.id)}<dt>{store.machineLabel(machine.id)}</dt><dd>{TOOL_REPORT_CHOICES.find(option => option.value === machine.value)?.label ?? "Unavailable"}</dd>{/each}</dl>
        </details>
      {/if}
    {/snippet}
  </SettingsRow>
  {#if !scope.connectedIds.length}
    <SettingsNotice>Connect a selected machine to change tool issue reporting.</SettingsNotice>
  {:else if loading}
    <SettingsLoading label="Loading tool-report preference…" />
  {:else if saving}
    <SettingsLoading label="Saving tool-report preference…" />
  {/if}
  {#if saveError}<SettingsNotice tone="bad">{saveError}</SettingsNotice>{/if}
  {#each machines.filter(machine => machine.setting?.status === "adopted") as machine (machine.id)}
    <SettingsNotice><strong>{store.machineLabel(machine.id)}:</strong> Adopted the tool issue reporting answer saved by Oh My Pi on this machine only. Other machines were not changed. Choose a different answer here to replace it.</SettingsNotice>
  {/each}
  {#each machines.filter(machine => machine.problem) as machine (machine.id)}
    <SettingsNotice tone="bad"><strong>{store.machineLabel(machine.id)}:</strong> {machine.problem} <button class="btn ghost sm" type="button" disabled={scope.busy || machine.controller?.loading} onclick={() => { void reload(machine.id); }}>Reload</button></SettingsNotice>
  {/each}
  {#if scope.fleet && scope.offlineIds.length}<SettingsNotice>Offline machines skipped: {scope.offlineIds.map(id => store.machineLabel(id)).join(", ")}.</SettingsNotice>{/if}
</SettingsSection>

<style>
  .machine-values { width: fit-content; margin-top: 4px; }
  summary { cursor: pointer; }
  dl { display: grid; grid-template-columns: minmax(70px, auto) minmax(0, 1fr); gap: 5px 18px; margin: 10px 0 0; }
  dt { color: var(--text-2); }
  dd { margin: 0; text-align: right; }
</style>
