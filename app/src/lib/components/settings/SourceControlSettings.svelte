<script lang="ts">
  import { styledSelect } from "$lib/styled-select";
  import { store } from "$lib/store.svelte";
  import { PREFERENCE_FIELD_PATHS, type ScalarPreference } from "$lib/settings-scope";
  import { settingsScope as scope, scopeField } from "$lib/settings-scope.svelte";
  import PreferenceScope from "./PreferenceScope.svelte";
  import Icon from "../Icon.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import SettingsLoading from "./SettingsLoading.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";

  let { advancedOnly = false }: { advancedOnly?: boolean } = $props();
  const machineId = $derived(scope.machineId);
  const settings = $derived(scope.settings);
  const unavailable = $derived(!scope.preferencesReady);
  const machine = $derived(store.machine(machineId));
  const info = $derived(store.servers[machineId]?.info ?? null);
  let rescanning = $state(false);

  async function rescan() {
    if (rescanning) return;
    rescanning = true;
    try { await store.rescan(machineId); }
    finally { rescanning = false; }
  }
  const REFRESH_OPTIONS: { secs: number; label: string }[] = [
    { secs: 0, label: "Off" },
    { secs: 30, label: "30 seconds" },
    { secs: 60, label: "1 minute" },
    { secs: 300, label: "5 minutes" },
    { secs: 900, label: "15 minutes" },
    { secs: 3600, label: "1 hour" },
  ];

  /** A failed save rewrites only its own control from the latest settings; other controls keep what was typed. */
  async function update(value: ScalarPreference): Promise<boolean | null> {
    if (unavailable) return false;
    const ok = await scope.setPreference(value, "Noli Forge");
    if (ok === false) scope.reset(PREFERENCE_FIELD_PATHS[value.field]);
    return ok;
  }


  function setBaseDir(value: string) {
    if (scope.fleet) return;
    const dir = value.trim();
    void scope.update({ project_base_dir: dir ? { set: dir } : "clear" }, "Project folder");
  }

</script>

{#snippet toggle(field: "auto_settle_on_merge" | "auto_settle_on_close", title: string, label: string)}
  <SettingsRow id={field.replaceAll("_", "-")} {title}>
    {#snippet preference()}<PreferenceScope entry={scope.preference(field)} {label} scope={scope.preferenceScope} disabled={unavailable} onchange={(change, target) => void scope.changePreference(field, change, target)} />{/snippet}
    {#snippet control({ id })}<span class="switch"><input {id} use:scopeField={field} type="checkbox" aria-label={label} aria-busy={scope.saving(field)} disabled={scope.saving(field)} checked={settings?.[field] ?? false} onchange={(e) => update({ field, value: e.currentTarget.checked })} /></span>{/snippet}
  </SettingsRow>
{/snippet}

{#if !advancedOnly}
  <SettingsSection id="pull-requests" title="Pull & merge requests" description="Keep threads up to date as reviews merge or close." disabled={unavailable} label="Pull and merge requests">
    {#if !settings}
      {#if scope.connectedIds.length}<SettingsLoading label="Loading settings…" />{:else}<SettingsNotice>Connect a selected machine to change its settings.</SettingsNotice>{/if}
    {:else}
      {#key scope.target}
        {@render toggle("auto_settle_on_merge", "Settle merged pull/merge requests", "Settle when a pull/merge request merges")}
        {@render toggle("auto_settle_on_close", "Settle closed pull/merge requests", "Settle when a pull/merge request is closed")}
        <SettingsRow id="status-refresh" title="Status refresh">
          {#snippet preference()}<PreferenceScope entry={scope.preference("refresh_interval_secs")} label="refresh interval" scope={scope.preferenceScope} disabled={unavailable} onchange={(change, target) => void scope.changePreference("refresh_interval_secs", change, target)} />{/snippet}
          {#snippet control({ id })}
            <select {id} use:styledSelect class="select" use:scopeField={"refresh_interval_secs"} aria-busy={scope.saving("refresh_interval_secs")} disabled={scope.saving("refresh_interval_secs")} value={settings.refresh_interval_secs} onchange={(e) => update({ field: "refresh_interval_secs", value: Number(e.currentTarget.value) })} aria-label="Refresh interval">
              {#if !REFRESH_OPTIONS.some((o) => o.secs === settings.refresh_interval_secs)}
                <option value={settings.refresh_interval_secs}>{settings.refresh_interval_secs} seconds</option>
              {/if}
              {#each REFRESH_OPTIONS as o (o.secs)}<option value={o.secs}>{o.label}</option>{/each}
            </select>
          {/snippet}
        </SettingsRow>
      {/key}
    {/if}
  </SettingsSection>
{:else if !scope.fleet}
  <SettingsSection id="local-git" title="Local Git & project folder" description={`Saved on ${store.machineLabel(machineId)} only.`}>
    {#if !settings}
      {#if scope.connectedIds.length}<SettingsLoading label="Loading settings…" />{:else}<SettingsNotice>Connect a selected machine to change its settings.</SettingsNotice>{/if}
    {:else}
      {#key scope.target}
        <SettingsRow id="default-project-folder" title="Default project folder" mixed="project_base_dir">
          {#snippet control({ id })}
            <input
              {id}
              class="input mono"
              use:scopeField={"project_base_dir"}
              disabled={scope.saving("project_base_dir") || !scope.ready}
              value={settings.project_base_dir ?? ""}
              placeholder="~/Developer"
              spellcheck="false"
              onchange={(e) => setBaseDir(e.currentTarget.value)}
              aria-label="Default project folder on {store.machineLabel(machineId)}"
            />
          {/snippet}
        </SettingsRow>
      {/key}
    {/if}
    <SettingsRow id="local-git-version" title="Git" labelled={false}>
      {#snippet description()}<span class:missing={info && !info.git_version}>{info?.git_version ?? "Not checked"}</span>{/snippet}
      {#snippet control()}
        <button class="btn ghost sm" type="button" disabled={rescanning || machine?.state.state !== "connected"} onclick={rescan}>
          {#if rescanning}<span class="spinner sm"></span>{:else}<Icon name="refresh" size={13} />{/if}Refresh
        </button>
      {/snippet}
    </SettingsRow>
  </SettingsSection>
{/if}

<style>
  .missing { color: var(--bad); }
</style>
