<script lang="ts">
  import { settingsScope as scope, scopeField } from "$lib/settings-scope.svelte";
  import PreferenceScope from "./PreferenceScope.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import SettingsLoading from "./SettingsLoading.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";
  import { retentionDays, retentionEnabled, type RetentionKey, type ToggleKey } from "./storage-settings";
  let { worktrees = false }: { worktrees?: boolean } = $props();

  let error = $state("");
  $effect(() => { scope.target; error = ""; });
  const settings = $derived(scope.settings);
  const policy = $derived(settings?.storage_cleanup ?? null);
  const connected = $derived(scope.connectedIds.length > 0);
  const unavailable = $derived(worktrees ? !scope.preferencesReady : !scope.ready);

  async function updateToggle(key: ToggleKey, value: boolean) {
    if (unavailable) return;
    error = "";
    if (await scope.setPreference({ field: key, value }, "Worktree cleanup") === false) scope.reset(`storage_cleanup.${key}`);
  }

  async function updateRetention(key: RetentionKey, value: number | null) {
    if (unavailable) return;
    error = "";
    const saved = key === "worktree_after_days"
      ? await scope.setPreference({ field: key, value }, "Worktree cleanup")
      : await scope.update({ storage_cleanup: { [key]: value } }, "Storage cleanup");
    if (saved === false) scope.reset(`storage_cleanup.${key}`);
  }

  function setDays(key: RetentionKey, value: string) {
    const days = retentionDays(value);
    if (days === null) {
      error = "Enter a retention period from 1 to 3650 days.";
      scope.reset(`storage_cleanup.${key}`);
      return;
    }
    void updateRetention(key, days);
  }
</script>

{#snippet toggle(key: ToggleKey, title: string)}
  <SettingsRow id={`storage-${key.replaceAll("_", "-")}`} {title}>
    {#snippet preference()}<PreferenceScope entry={scope.preference(key)} label={title} scope={scope.preferenceScope} disabled={unavailable} onchange={(change, target) => void scope.changePreference(key, change, target)} />{/snippet}
    {#snippet control({ id })}<span class="switch"><input {id} use:scopeField={`storage_cleanup.${key}`} type="checkbox" aria-label={title} aria-busy={scope.saving(`storage_cleanup.${key}`)} disabled={scope.saving(`storage_cleanup.${key}`)} checked={policy?.[key] ?? false} onchange={(event) => updateToggle(key, event.currentTarget.checked)} /></span>{/snippet}
  </SettingsRow>
{/snippet}

{#snippet retention(key: RetentionKey, title: string)}
  <SettingsRow id={`storage-${key.replaceAll("_", "-")}`} {title} mixed={key === "worktree_after_days" ? undefined : `storage_cleanup.${key}`}>
    {#snippet preference()}{#if key === "worktree_after_days"}<PreferenceScope entry={scope.preference(key)} label={title} scope={scope.preferenceScope} disabled={unavailable} onchange={(change, target) => void scope.changePreference(key, change, target)} />{/if}{/snippet}
    {#snippet control({ id })}
      {#if policy?.[key] != null || scope.mixed(`storage_cleanup.${key}`)}
        <input class="input days" use:scopeField={`storage_cleanup.${key}`} type="number" min="1" max="3650" step="1" aria-busy={scope.saving(`storage_cleanup.${key}`)} disabled={scope.saving(`storage_cleanup.${key}`)} value={policy?.[key] ?? ""} onchange={(event) => setDays(key, event.currentTarget.value)} aria-label={`${title} in days`} />
        <span class="muted">days</span>
      {:else}
        <span class="muted">Off</span>
      {/if}
      <span class="switch"><input {id} use:scopeField={`storage_cleanup.${key}`} type="checkbox" aria-label={title} aria-busy={scope.saving(`storage_cleanup.${key}`)} disabled={scope.saving(`storage_cleanup.${key}`)} checked={policy?.[key] != null} onchange={(event) => updateRetention(key, retentionEnabled(event.currentTarget.checked))} /></span>
    {/snippet}
  </SettingsRow>
{/snippet}

<SettingsSection id={worktrees ? "worktree-cleanup" : "artifacts-and-logs"} title={worktrees ? "Worktree cleanup" : "Artifacts and logs"} disabled={unavailable} label={worktrees ? "Worktree cleanup" : "Artifact and log cleanup"}>
  {#if !connected}<SettingsNotice>No selected machines are connected. Reconnect to change storage settings.</SettingsNotice>{/if}
  {#if error}<SettingsNotice tone="bad">{error}</SettingsNotice>{/if}
  {#if !settings || !policy}
    {#if connected}<SettingsLoading label="Loading storage settings…" />{:else}<SettingsNotice>Storage settings are not available while this machine is offline.</SettingsNotice>{/if}
  {:else}
    {#key scope.target}
      {#if worktrees}
        {@render toggle("worktree_on_delete", "Clean orphaned worktrees")}
        {@render retention("worktree_after_days", "Delete inactive worktrees")}
        {@render toggle("worktree_on_merge", "Delete merged worktrees")}
        {@render toggle("worktree_unchanged", "Delete unchanged worktrees")}
      {:else}
        {@render retention("browser_artifacts_after_days", "Delete old browser artifacts")}
        {@render retention("logs_after_days", "Delete old rotated logs")}
      {/if}
    {/key}
  {/if}
</SettingsSection>

<style>
  .days { width: 72px; }
</style>
