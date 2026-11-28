<script lang="ts">
  import { settingsScope as scope } from "$lib/settings-scope.svelte";
  import { roving } from "$lib/roving";
  import { styledSelect } from "$lib/styled-select";
  import { store } from "$lib/store.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";
  import NativeSettings from "./native/NativeSettings.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsEmpty from "./SettingsEmpty.svelte";
  import CompatibleProfiles from "../gateway/CompatibleProfiles.svelte";
  import NativeModelSettings from "../gateway/NativeModelSettings.svelte";
  import { NATIVE_PAGES, type NativePage } from "$lib/native-settings";
  const activeId = $derived(scope.settings?.omp?.default_profile ?? "default");
  let page = $state<NativePage>("behavior");
  const current = $derived(NATIVE_PAGES.find(item => item.id === page)!);
  const tabId = $props.id();
  const machine = $derived(scope.fleet ? null : store.machine(scope.target));
  const info = $derived(machine ? store.servers[machine.machine.id]?.info : null);
  const agent = $derived(info?.agents.find(item => item.state === "available") ?? info?.agents[0]);
  const version = $derived(info?.omp_setup?.update?.current_version ?? agent?.version);
  const connected = $derived(!!machine && store.isConnected(machine.machine.id));
  const update = $derived(info?.omp_setup?.update);
  const nextAction = $derived(update?.updating ? "View installation progress" : update?.available_version ? "Review runtime update" : agent?.state !== "available" ? "Set up runtime" : "Inspect runtime status");
</script>

<SettingsSection id="agent-runtime-status" title="Runtime status">
  <SettingsRow title="Machine" controlId="agent-runtime-machine" description="Native configuration and runtime actions use this named machine. Portable native settings keep their own Save to control.">
    {#snippet control({ id, describedby })}
      <select use:styledSelect class="select" {id} aria-describedby={describedby} value={scope.fleet ? "" : scope.target} disabled={scope.busy} onchange={event => scope.select(event.currentTarget.value)}>
        <option value="" disabled>Choose a machine</option>
        {#each store.machines as view (view.machine.id)}<option value={view.machine.id}>{view.machine.label}{store.isConnected(view.machine.id) ? "" : " (unavailable)"}</option>{/each}
      </select>
    {/snippet}
  </SettingsRow>
  {#if machine}
    <SettingsRow id="agent-runtime-summary" title={`Oh My Pi on ${machine.machine.label}`} labelled={false} description={`Version: ${version ?? "not reported"}. Profile: ${activeId}.`}>
      {#snippet status()}{!connected ? "Machine unavailable; reconnect before changing native configuration." : !info ? "Waiting for runtime status." : update?.updating ? "Runtime installation is in progress." : update?.available_version ? `Oh My Pi ${update.available_version} is available. Review it before installing.` : agent?.state === "available" ? "Agent available. Inspect configuration below or open runtime status." : agent?.detail ?? "Agent unavailable. Open runtime status to inspect installation."}{/snippet}
      {#snippet control()}
        {#if connected}<button class="btn sm" type="button" onclick={() => store.ompSetup = { machineId: machine.machine.id }}>{nextAction}</button>
        {:else}<button class="btn sm" type="button" onclick={() => store.reconnectMachine(machine.machine.id)}>Reconnect {machine.machine.label}</button>{/if}
      {/snippet}
    </SettingsRow>
  {:else}<SettingsNotice>Choose a machine above to inspect its runtime, profile and native configuration.</SettingsNotice>{/if}
</SettingsSection>

<SettingsSection id="providers" title="Runtime settings" hideTitle variant="plain">
  <div class="tabs" role="tablist" aria-label="Agent runtime settings" use:roving>
    {#each NATIVE_PAGES as item (item.id)}
      <button id={`omp-tab-${item.id}`} class="tab" class:active={page === item.id} type="button" role="tab" aria-selected={page === item.id} aria-controls={`${tabId}-panel`} onclick={() => (page = item.id)}>{item.label}</button>
    {/each}
  </div>
  <div class="panel" id={`${tabId}-panel`} role="tabpanel" aria-labelledby={`omp-tab-${page}`}>
    <p class="description">{current.description}</p>
    {#if !machine}
      <SettingsEmpty icon="server" title="Choose a machine to configure its agent runtime." />
    {:else if !connected}
      <SettingsNotice>Reconnect {machine.machine.label} to inspect native configuration.</SettingsNotice>
    {:else}
      <NativeSettings profile={activeId} {page} />
    {/if}
  </div>
</SettingsSection>
{#if machine && connected}
  {#key scope.target}
    <CompatibleProfiles machineId={scope.target} fleet={false} />
    <NativeModelSettings machineId={scope.target} profile={activeId} fleet={false} />
  {/key}
{/if}

<style>
  .tabs { display: flex; gap: 4px; min-width: 0; overflow-x: auto; border-bottom: 1px solid var(--border); }
  .tab { flex-shrink: 0; padding: 8px 12px; border: 0; border-bottom: 2px solid transparent; border-radius: var(--radius-sm) var(--radius-sm) 0 0; background: transparent; color: var(--muted); font-size: var(--fs-sm); }
  .tab:hover { color: var(--text); background: var(--panel-hover); }
  .tab.active { color: var(--text); border-bottom-color: var(--accent); }
  .tab:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .panel { display: flex; flex-direction: column; gap: 16px; min-width: 0; padding-top: 8px; }
  .description { margin: 0; padding: 0 16px; color: var(--muted); font-size: var(--fs-xs); line-height: 1.55; }
</style>
