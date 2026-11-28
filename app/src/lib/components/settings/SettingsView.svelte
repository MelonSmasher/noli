<script lang="ts">
  import { onMount, tick } from "svelte";
  import { settingsScope as scope } from "$lib/settings-scope.svelte";
  import { store } from "$lib/store.svelte";
  import { SETTINGS_NAV_GROUPS, forgeSignInCount, scopeSentence, type SettingsSection } from "$lib/settings-sections";
  import Icon from "../Icon.svelte";
  import AppNav from "../AppNav.svelte";
  import MachinesSettings from "./MachinesSettings.svelte";
  import ForgeSettings from "./ForgeSettings.svelte";
  import TasksSettings from "./TasksSettings.svelte";
  import GeneralSettings from "./GeneralSettings.svelte";
  import ArchivedThreads from "./ArchivedThreads.svelte";
  import AppearanceSettings from "./AppearanceSettings.svelte";
  import ProvidersSettings from "./ProvidersSettings.svelte";
  import StorageSettings from "./StorageSettings.svelte";
  import DictationSettings from "./DictationSettings.svelte";
  import MeshSettings from "./MeshSettings.svelte";
  import GatewaySettings from "./GatewaySettings.svelte";
  import DiagnosticsSettings from "./DiagnosticsSettings.svelte";
  import SkillsSettings from "./SkillsSettings.svelte";
  import SettingsPage from "./SettingsPage.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";
  import ScopePicker from "../ScopePicker.svelte";
  import SettingsSearch from "./SettingsSearch.svelte";
  import StatusChip from "./StatusChip.svelte";
  import { diagnosticsNavigation } from "$lib/diagnostics-navigation.svelte";
  import { revealSettingsTarget, sectionLabel, type SettingsSearchItem } from "$lib/settings-search";
  import { openSetting, providerSettingsScope as providerScope, settingsNavigation, type RouteRepair } from "$lib/settings-navigation.svelte";

  const section = $derived(store.settingsSection);
  const activeScope = $derived(section === "provider_accounts" ? providerScope : scope);
  const sentence = $derived(scopeSentence(section, activeScope.fleet, diagnosticsNavigation.source));
  // Mesh, Gateway decisions and preference conflicts load only on their own sections: no badge reads.
  const attention = $derived(forgeSignInCount(scope.ids.flatMap(id => store.servers[id]?.info?.forges ?? [])));
  let content = $state<HTMLElement | null>(null);
  onMount(() => { scope.init(); providerScope.init(); });
  // Providers uses the settings and server snapshots already maintained for each machine.
  $effect(() => { if (section !== "provider_accounts") return scope.watch(); });
  $effect(() => {
    const target = settingsNavigation.target;
    if (!target || target.section !== section) return;
    settingsNavigation.target = null;
    void reveal({ ...target, title: sectionLabel(section) });
  });

  let query = $state("");
  let gatewaySettings: ReturnType<typeof GatewaySettings> | undefined = $state();
  let repair = $state<RouteRepair | null>(null);
  function show(next: SettingsSection) {
    store.settingsSection = next;
    content?.scrollTo({ top: 0 });
  }
  async function reveal(item: SettingsSearchItem) {
    show(item.section);
    await tick();
    if (store.settingsSection !== item.section) return;
    if (item.id === "open-vsx-themes") {
      const details = content?.querySelector<HTMLDetailsElement>("#open-vsx-themes details");
      if (details) details.open = true;
    }
    if (item.id === "return-to-route") { gatewaySettings?.returnToRoute(); return; }
    gatewaySettings?.showTarget(item.id);
    if (!await revealSettingsTarget(item.id) && store.settingsSection === item.section) content?.querySelector<HTMLElement>("h1")?.focus({ preventScroll: true });
  }
</script>

<div class="settings">
  <nav class="sidebar-frame" aria-label="Settings sections">
    <div class="nav-content">
      <SettingsSearch bind:query onchoose={item => void reveal(item)} />
      {#if !query.trim()}
        <label class="compact-nav">Settings section
          <select class="select" value={section} onchange={event => show(event.currentTarget.value as SettingsSection)}>
            {#each SETTINGS_NAV_GROUPS as group (group.label)}
              <optgroup label={group.label}>{#each group.sections as s (s.id)}<option value={s.id}>{s.label}</option>{/each}</optgroup>
            {/each}
          </select>
          {#if attention && section === "source_control"}<span class="attention">{attention} accounts need sign-in</span>{/if}
        </label>
      {/if}
      {#if !query.trim()}
      {#each SETTINGS_NAV_GROUPS as group (group.label)}
        <div class="nav-group" role="group" aria-labelledby="settings-nav-{group.label.toLowerCase().replace(/[^a-z]+/g, '-')}">
          <span class="nav-group-label" id="settings-nav-{group.label.toLowerCase().replace(/[^a-z]+/g, '-')}">{group.label}</span>
          {#each group.sections as s (s.id)}
            <button class="nav-item" class:on={section === s.id} type="button" data-section={s.id} aria-label={s.id === "source_control" && attention ? `${s.label}, ${attention} accounts need sign-in` : s.label} data-tooltip={s.label} aria-current={section === s.id ? "page" : undefined} onclick={() => show(s.id)}>
              <Icon name={s.icon} size={14} /><span>{s.label}</span>
              {#if s.id === "source_control" && attention}<span class="attention" aria-label={`${attention} accounts need sign-in`}>{attention}</span>{/if}
            </button>
          {/each}
        </div>
      {/each}
      {/if}
    </div>
    <div class="footer-links">
      <button class="project-link" type="button" aria-label="Noli website" data-tooltip="Noli website" onclick={() => store.openLink("https://noli.codes")}>
        <svg class="heart" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M20.8 4.6a5.5 5.5 0 0 0-7.8 0L12 5.7l-1.1-1.1a5.5 5.5 0 0 0-7.8 7.8L12 21l8.8-8.6a5.5 5.5 0 0 0 0-7.8Z" /></svg>
        <span>Made with love</span>
      </button>
      <button class="project-link" type="button" aria-label="Noli on GitHub" data-tooltip="Noli on GitHub" onclick={() => store.openLink("https://github.com/MelonSmasher/noli")}>
        <Icon name="github" size={14} />
        <span>Fork me</span>
      </button>
      <button class="project-link" type="button" aria-label="Support Noli" data-tooltip="Support Noli" onclick={() => store.openLink("https://ko-fi.com/melonsmasher")}>
        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4 8h12v8a4 4 0 0 1-4 4H8a4 4 0 0 1-4-4ZM16 8h2a3 3 0 1 1 0 6h-2M7 2v2M11 2v2M3 22h15" /></svg>
        <span>Buy me a coffee</span>
      </button>
    </div>
    <AppNav />
  </nav>
  <main class="content page-body" tabindex="-1" bind:this={content}>
    <SettingsPage title={sectionLabel(section)} width={["diagnostics", "provider_accounts", "models"].includes(section) ? "wide" : "readable"}>
      {#snippet scopeControl()}
        {#if sentence}
          <div class="scope-control"><span>{sentence.lead}</span>{#if sentence.picker}<ScopePicker scope={activeScope} saves={sentence.mode === "bulk" || section === "source_control" || section === "tasks"} defaults={sentence.mode === "defaults"} machineOnly={sentence.machineOnly} align="start" />{/if}</div>
        {:else if section === "dictation"}
          <StatusChip tone="muted" label="This device" />
        {/if}
      {/snippet}
      {#snippet action()}
        {#if section === "provider_accounts"}
          <button id="settings-add-account" class="btn primary" type="button" disabled={providerScope.connectedIds.length === 0 && !store.machines.some(view => store.isConnected(view.machine.id))} onclick={() => gatewaySettings?.addAccount()}><Icon name="plus" size={14} />Add account</button>
        {/if}
      {/snippet}
      <div class="notices">
      {#if sentence?.mode === "bulk" && scope.fleet && scope.offlineIds.length}
        <SettingsNotice>Offline machines are skipped.</SettingsNotice>
      {/if}
      {#if scope.error && (section === "source_control" || section === "tasks" || section === "storage")}
        <SettingsNotice tone="bad">{scope.error}</SettingsNotice>
      {/if}
      {#if section === "source_control" || section === "tasks"}
        {#if !store.isConnected(scope.machineId)}
          <SettingsNotice>{scope.label} is offline. Last saved values are shown; connect before editing.</SettingsNotice>
        {:else if scope.preferencesStatus?.state === "failed"}
          <SettingsNotice tone="warn">{scope.preferencesStatus.message} {scope.preferences ? "Saved values may be out of date." : "Preferences are unavailable."} <button class="btn ghost sm" type="button" onclick={() => store.retryPreferences(scope.machineId)}>Retry loading preferences</button></SettingsNotice>
        {:else if !scope.preferences || scope.preferencesStatus?.state !== "live"}
          <SettingsNotice>Loading preferences…{scope.preferences ? " Saved values may be out of date." : ""}</SettingsNotice>
        {:else}
          {#if scope.preferences.pending}<SettingsNotice tone="warn">Preferences are saved, but their application is pending. Retry the edit or restart this server to repair it.</SettingsNotice>{/if}
          {#if scope.fleet && !scope.preferences.sync.group_id}<SettingsNotice>Authorize settings sharing before editing Fleet preferences, or choose a machine for local overrides.</SettingsNotice>{/if}
          {#each scope.preferences.sync.peers.filter(peer => peer.authorized) as peer (peer.instance_id)}
            {#if peer.status !== "applied"}<SettingsNotice>{peer.name}: {peer.status === "offline" ? "Offline; fleet changes stay queued." : peer.status === "unsupported" ? "Update this peer to receive fleet changes." : peer.status === "pending" ? "Fleet changes pending." : peer.error ?? peer.status}</SettingsNotice>{/if}
          {/each}
        {/if}
      {/if}
      </div>
      {#if section === "general"}
        <GeneralSettings />
      {:else if section === "appearance"}
        <AppearanceSettings />
      {:else if section === "dictation"}
        <DictationSettings />
      {:else if section === "machines"}
        {#if repair}<button class="btn ghost" type="button" onclick={() => openSetting("models", "return-to-route")}>Back to model route</button>{/if}
        <MachinesSettings />
      {:else if section === "mesh"}
        <MeshSettings />
      {:else if section === "models" || section === "provider_accounts"}
        <GatewaySettings bind:this={gatewaySettings} mode={section === "models" ? "routing" : "providers"} {providerScope} bind:repair />
      {:else if section === "providers"}
        <ProvidersSettings />
      {:else if section === "skills"}
        <SkillsSettings />
      {:else if section === "source_control"}
        <ForgeSettings />
      {:else if section === "tasks"}
        <TasksSettings />
      {:else if section === "storage"}
        <StorageSettings />
      {:else if section === "diagnostics"}
        <DiagnosticsSettings />
      {:else}
        <ArchivedThreads />
      {/if}
    </SettingsPage>
  </main>
</div>

<style>
  .settings { display: flex; width: 100%; height: 100%; background: var(--bg); }
  .nav-content { flex: 1; min-height: 0; overflow-y: auto; padding: 8px 6px; display: flex; flex-direction: column; gap: 14px; }
  .nav-group { display: flex; flex-direction: column; gap: 2px; }
  .nav-group-label { padding: 0 10px 4px; color: var(--faint); font-size: var(--fs-xs); font-weight: 500; }
  .footer-links { display: flex; flex-direction: column; gap: 1px; padding: 4px 6px; }
  .project-link { display: grid; grid-template-columns: 14px 1fr; align-items: center; gap: 12px; padding: 5px 10px; border: 0; border-radius: var(--radius); background: transparent; color: var(--muted); font-size: var(--fs-xs); text-align: left; }
  .project-link:hover { background: var(--panel-hover); color: var(--text); }
  .compact-nav { display: none; }
  .nav-item { position: relative; display: flex; align-items: center; gap: 9px; padding: 6px 10px; border: 0; border-radius: var(--radius-lg); background: transparent; color: var(--text-2); text-align: left; }
  .nav-item:hover { background: var(--panel-hover); }
  .nav-item.on { background: var(--panel-active); color: var(--text); }
  .nav-item:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .content { flex: 1; min-width: 0; outline: none; }
  .scope-control { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; color: var(--text-2); font-size: var(--fs-sm); }
  .attention { margin-left: auto; padding: 0 6px; min-width: 19px; border: 1px solid var(--warn); border-radius: 999px; color: var(--warn); font-size: var(--fs-xs); font-variant-numeric: tabular-nums; text-align: center; }
  .notices { display: flex; flex-direction: column; margin-bottom: -20px; }
  .notices:not(:has(> *)) { display: none; }
  @media (max-width: 640px) {
    .settings { flex-direction: column; }
    .settings > nav { width: 100%; min-width: 0; flex: 0 0 auto; height: auto; border-right: 0; border-bottom: 1px solid var(--border); }
    .nav-content { overflow: visible; padding: 8px 16px; gap: 8px; }
    .compact-nav { display: flex; flex-wrap: wrap; align-items: center; gap: 4px 12px; font-size: var(--fs-xs); color: var(--muted); }
    .compact-nav select { max-width: 100%; min-height: 44px; }
    #settings-add-account { min-height: 44px; }
    .nav-group, .footer-links { display: none; }
    .settings > nav :global(.app-nav) { display: flex; flex-direction: row; }
    .content { min-height: 0; }
  }
</style>
