<script lang="ts">
  import type { Snippet } from "svelte";
  import { styledSelect } from "$lib/styled-select";
  import { NativeSettingsController } from "$lib/native-settings.svelte";
  import { PAGE_RESOURCES, filterSettings, isModelSetting, type NativePage } from "$lib/native-settings";
  import type { NativeSettingScope } from "@melonsmasher/noli-contracts";
  import { store } from "$lib/store.svelte";
  import { settingsScope } from "$lib/settings-scope.svelte";
  import SettingRow from "./SettingRow.svelte";
  import Resources from "./Resources.svelte";
  import Workflows from "./Workflows.svelte";
  import SyncSettings from "./SyncSettings.svelte";
  import MemorySetup from "./MemorySetup.svelte";
  import Extensions from "./Extensions.svelte";
  import SettingsSection from "../SettingsSection.svelte";
  import SettingsGroup from "../SettingsGroup.svelte";
  import SettingsRow from "../SettingsRow.svelte";
  import SettingsEmpty from "../SettingsEmpty.svelte";
  import SettingsLoading from "../SettingsLoading.svelte";
  import SettingsNotice from "../SettingsNotice.svelte";
  let { profile, page = "behavior", subset = null }: { profile: string; page?: NativePage; subset?: "git" | "tasks" | null } = $props();
  const controller = new NativeSettingsController();
  let open = $state<Record<string, boolean>>({});
  let search = $state("");
  let offset = $state(0);
  let scope = $state<NativeSettingScope>("machine");
  const machineId = $derived(settingsScope.machineId);
  const local = $derived((store.machine(controller.machineId)?.machine.transport.kind ?? (controller.machineId === "local" ? "local" : "")) === "local");
  const snapshot = $derived(controller.snapshot);
  const settings = $derived(filterSettings(snapshot?.settings ?? [], subset ? "advanced" : page, search, !!subset || page === "advanced").filter(setting => {
    const owner = /^(git\.|commit\.|bash\.gitGuard$|task\.isolation\.commits$)/.test(setting.key) ? "git" : setting.key.startsWith("task.") ? "tasks" : null;
    if (setting.key.startsWith("github.") || owner !== subset) return false;
    if (setting.key === "dev.autoqaConsent" || isModelSetting(setting) || /^(credentials\.|broker\.|gateway\.|auth\.|modelRoles$|enabledModels$|enabledProviders$|disabledProviders$|modelProviderOrder$|providers\.(?!fetch$))/.test(setting.key)) return false;
    if (page === "knowledge" && /^(memory\.backend|hindsight\.)/.test(setting.key)) return false;
    if (page === "tools" && setting.key === "tools.approvalMode") return false;
    if (page === "tools" && /^(searxng\.|firecrawl\.|exa\.|web_search\.enabled$|providers\.fetch$|modelRoles\.web$)/.test(setting.key)) return false;
    return true;
  }));
  const visibleSettings = $derived(!subset && page === "advanced" ? settings.slice(offset, offset + 20) : settings);
  const ready = $derived(machineId === controller.machineId && profile === controller.profile);
  $effect(() => { if (machineId) void controller.load(machineId, profile); });
  $effect(() => { page; subset; search = ""; });
  $effect(() => { page; subset; search; offset = 0; });
</script>

{#snippet disclosure(key: string, title: string, body: Snippet)}
  <SettingsSection id={`omp-${key}`} {title} collapsed={!open[key]}>
    {#snippet headerAction()}<button class="btn ghost sm" type="button" aria-expanded={!!open[key]} onclick={() => (open[key] = !open[key])}>{open[key] ? "Hide" : "Show"}</button>{/snippet}
    <div class="pane">{@render body()}</div>
  </SettingsSection>
{/snippet}

<div class="native-settings">
  {#if controller.error}<SettingsNotice tone="bad">{controller.error} <button class="btn ghost sm" onclick={() => controller.load(machineId, profile)}>Reload</button></SettingsNotice>{/if}
  {#if page === "plugins"}
    {#key `${machineId}/${profile}/${page}`}<Extensions {controller} />{/key}
  {:else}
    {#if page === "knowledge" || page === "tools"}
      {#key `${machineId}/${profile}/${page}`}<MemorySetup {machineId} {profile} services={page === "tools"} />{/key}
    {/if}
    {#if page === "runtime"}
      <SettingsSection id="omp-runtime" title="Runtime"><SettingsRow title="Dedicated Oh My Pi" description={`Oh My Pi ${snapshot?.runtime_version ?? "is being prepared"}. Updates install only when you choose.`} labelled={false}>{#snippet control()}<button class="btn ghost sm" onclick={() => store.ompSetup = { machineId }}>Runtime status</button>{/snippet}</SettingsRow></SettingsSection>
    {/if}
    {#if controller.loading}<SettingsLoading label="Loading configuration…" />
    {:else if snapshot && ready}
      {#if subset || page === "advanced"}
        <div class="toolbar">{#if !subset}<label class="search">Find any native setting<input class="input" type="search" bind:value={search} placeholder="Search settings, tools or services…" /></label>{/if}<label>Save to<select use:styledSelect class="select" bind:value={scope} disabled={controller.saving}><option value="machine">This machine</option><option value="global">Mesh Global</option></select></label></div>
        {#if scope === "global"}<p class="scope-note">Syncs to authorized Mesh machines. Machine overrides win; secrets stay local.</p>{/if}
      {/if}
      {#if settings.length}
        {#snippet rows()}{#each visibleSettings as setting (`${machineId}/${profile}/${page}/${scope}/${setting.key}`)}<SettingRow {setting} {local} details={!!subset || page === "advanced"} disabled={controller.saving} global={(!!subset || page === "advanced") && scope === "global"} save={change => controller.apply(subset || page === "advanced" ? scope : "machine", change)} resolve={change => controller.resolve(change)} />{/each}{/snippet}
        {#if page === "knowledge" || page === "tools" || page === "runtime"}<SettingsSection title={page === "tools" ? "Tool behavior" : page === "runtime" ? "Interface" : "More memory & context options"}>{@render rows()}</SettingsSection>{:else}<SettingsGroup>{@render rows()}</SettingsGroup>{/if}
      {:else if subset || page === "advanced"}<SettingsGroup><SettingsEmpty icon="search" title={subset ? `No ${subset === "git" ? "Git" : "task"} settings are available in this Oh My Pi version.` : "No native settings match your search."} /></SettingsGroup>{/if}
      {#if !subset && page === "advanced" && settings.length > 20}<div class="pagination"><button class="btn ghost sm" disabled={offset === 0} onclick={() => offset = Math.max(0, offset - 20)}>Previous</button><span role="status">{offset + 1}–{Math.min(offset + 20, settings.length)} of {settings.length}</span><button class="btn ghost sm" disabled={offset + 20 >= settings.length} onclick={() => offset += 20}>Next</button></div>{/if}
      {#if !subset && page === "advanced"}
        {@render disclosure("resources", "Configuration files & resources", resources)}
        {#snippet resources()}{#each ["behavior", "tools", "knowledge", "runtime"] as category}{@const resourcePage = category as NativePage}<Resources {controller} kinds={PAGE_RESOURCES[resourcePage]} />{/each}{/snippet}
        {@render disclosure("actions", "Native actions & diagnostics", actions)}
        {#snippet actions()}{#each ["behavior", "tools", "knowledge", "runtime"] as category}<Workflows {controller} page={category as NativePage} />{/each}{/snippet}
        {@render disclosure("sync", "Privacy & Mesh synchronization", sync)}
        {#snippet sync()}<SyncSettings {controller} />{/snippet}
      {/if}
      {#if controller.saving}<SettingsLoading label="Saving…" />{/if}
    {/if}
  {/if}
</div>
<style>
  .native-settings { display: flex; flex-direction: column; gap: 24px; min-width: 0; }
  p { color: var(--muted); font-size: var(--fs-sm); line-height: 1.6; }
  .toolbar { display: flex; align-items: end; gap: 16px; }
  label { display: flex; flex-direction: column; gap: 6px; font-size: var(--fs-sm); min-width: 0; }
  .search { flex: 1; }
  .scope-note { margin: 0; }
  .pane { padding: 12px 16px; }
  .pagination { display: flex; align-items: center; justify-content: space-between; gap: 12px; color: var(--muted); font-size: var(--fs-sm); }
  @media (max-width: 650px) { .toolbar { flex-wrap: wrap; } .search { flex-basis: 100%; } }
</style>
