<script lang="ts">
  import { tick } from "svelte";
  import { styledSelect } from "$lib/styled-select";
  import { settingsScope as scope, scopeField } from "$lib/settings-scope.svelte";
  import { TASK_DISMISS_DELAYS } from "@melonsmasher/noli-presentation/timeline";
  import PreferenceScope from "./PreferenceScope.svelte";
  import NativeSettings from "./native/NativeSettings.svelte";
  import { store } from "$lib/store.svelte";
  import { openSetting } from "$lib/settings-navigation.svelte";
  import TaskDispatcherSettings from "./TaskDispatcherSettings.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import SettingsLoading from "./SettingsLoading.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";

  const repositories = $derived.by(() => {
    const seen = new Set<string>();
    return scope.connectedIds.flatMap(machineId => Object.values(store.servers[machineId]?.projects ?? {})
      .filter(project => {
        const repository = project.repository;
        if (!repository?.origin || !repository.stable) return false;
        if (scope.fleet && seen.has(repository.key)) return false;
        seen.add(repository.key);
        return true;
      }).map(project => ({ key: scope.fleet ? project.repository!.key : JSON.stringify([machineId, project.id]), machineId, project })));
  });
  let expandedRepository = $state<string | null>(null);
  $effect(() => { scope.target; expandedRepository = null; });
  $effect(() => {
    const requested = store.settingsRepository;
    if (!requested) return;
    const key = store.servers[requested.machineId]?.projects[requested.projectId]?.repository?.key;
    const selected = repositories.find(value => scope.fleet ? value.project.repository?.key === key : value.machineId === requested.machineId && value.project.id === requested.projectId);
    if (selected) {
      expandedRepository = selected.key;
      store.settingsRepository = null;
    }
  });

  const settings = $derived(scope.settings);
  let resetTick = $state(0);
  let error = $state("");
  let savingDismissal = $state(false);
  let dismissalError = $state("");
  let pendingDismissal = $state<number | null>(null);
  let nativeOpen = $state(false);
  let dismissalRequest = 0;
  let dismissalSelect = $state<HTMLSelectElement>();
  $effect(() => { scope.target; error = ""; dismissalError = ""; pendingDismissal = null; savingDismissal = false; dismissalRequest += 1; });

  async function saveDays(days: number | null) {
    if (scope.saving("auto_settle_after_days") || !scope.preferencesReady) return;
    error = "";
    const target = scope.target;
    if (await scope.setPreference({ field: "auto_settle_after_days", value: days }, "Inactive threads") === false && scope.target === target) scope.reset("auto_settle_after_days");
  }

  function setDays(value: string) {
    const days = Number(value);
    if (!value.trim() || !Number.isInteger(days) || days < 1) {
      error = "Enter a whole number of days, at least 1.";
      scope.reset("auto_settle_after_days");
      return;
    }
    void saveDays(days);
  }

  async function saveDismissal(seconds: number) {
    if (savingDismissal) return;
    const select = dismissalSelect;
    const target = scope.target;
    const request = ++dismissalRequest;
    const document = select?.ownerDocument;
    const focused = !!select && document?.activeElement === select.nextElementSibling;
    let restoreFocus = focused;
    let savedCurrent = false;
    const relinquishFocus = () => { restoreFocus = false; };
    if (focused) {
      document.addEventListener("pointerdown", relinquishFocus, true);
      document.addEventListener("keydown", relinquishFocus, true);
      document.addEventListener("focusin", relinquishFocus, true);
    }
    savingDismissal = true;
    dismissalError = "";
    pendingDismissal = seconds;
    try {
      const saved = await scope.setPreference({ field: "task_dismissal", value: seconds }, "Task dismissal timing");
      if (request !== dismissalRequest || scope.target !== target) return;
      savedCurrent = saved === true;
      if (saved !== false) pendingDismissal = null;
      else dismissalError = "Could not finish saving. Review the current preference before retrying.";
      if (saved === false) resetTick += 1;
    } catch (cause) {
      if (request !== dismissalRequest || scope.target !== target) return;
      dismissalError = cause instanceof Error ? cause.message : String(cause);
      resetTick += 1;
    } finally {
      if (request === dismissalRequest) savingDismissal = false;
      if (focused) {
        await tick();
        // The styled-select observer queues its trigger update after the DOM flush.
        await Promise.resolve();
        document.removeEventListener("pointerdown", relinquishFocus, true);
        document.removeEventListener("keydown", relinquishFocus, true);
        document.removeEventListener("focusin", relinquishFocus, true);
        if (savedCurrent && restoreFocus && scope.target === target && select.isConnected && !select.disabled && document.activeElement === document.body) select.focus({ preventScroll: true });
      }
    }
  }
</script>

<SettingsSection id="automatic-start" title="Automatic start" description="Turn matching issues into work, with limits you control.">
  {#snippet headerAction()}<button class="btn sm" type="button" onclick={() => openSetting("source_control", "forge-repositories")}>Manage repositories</button>{/snippet}
  <SettingsRow id="tasks-readiness" title={repositories.length ? `${repositories.length} connected ${repositories.length === 1 ? "repository" : "repositories"}` : "No connected repositories"} labelled={false}>
    {#snippet description()}{repositories.length ? "Open a repository to see if automatic start is enabled and inspect its limits." : "Connect a repository in Source control to start tasks automatically."}{/snippet}
    {#snippet status()}{scope.fleet ? "Editing fleet defaults; machine overrides remain in effect." : `Applies to ${scope.label}.`}{#if scope.offlineIds.length} {scope.offlineIds.length} selected {scope.offlineIds.length === 1 ? "machine is" : "machines are"} unavailable; repository status is not current there.{/if}{/snippet}
  </SettingsRow>
  {#each repositories as value (value.key)}
    <TaskDispatcherSettings machineId={value.machineId} projectId={value.project.id} repositoryKey={value.project.repository!.key} name={value.project.name} path={`${value.project.repository!.host}/${value.project.repository!.path}`} expanded={expandedRepository === value.key} onexpand={() => expandedRepository = value.key} oncollapse={() => expandedRepository = null} />
  {/each}
</SettingsSection>

<SettingsSection id="tasks-threads" title="Thread cleanup" description="Keep finished work out of your way. These preferences use the selected policy scope; they do not run a task.">
  {#if error}<SettingsNotice tone="bad">{error}</SettingsNotice>{/if}
  {#if !settings}
    {#if scope.connectedIds.length}<SettingsLoading label="Loading settings…" />{:else}<SettingsNotice>Connect a selected machine to change its settings.</SettingsNotice>{/if}
  {:else}
    {#key scope.target}
      <SettingsRow id="settle-inactive-threads" title="Settle inactive threads" description="Move quiet threads to Settled after a few days.">
        {#snippet preference()}<PreferenceScope entry={scope.preference("auto_settle_after_days")} label="settle inactive threads" scope={scope.preferenceScope} disabled={scope.saving("auto_settle_after_days") || !scope.preferencesReady} onchange={(change, target) => void scope.changePreference("auto_settle_after_days", change, target)} />{/snippet}
        {#snippet control({ id, describedby })}
          {#if settings.auto_settle_after_days != null || scope.mixed("auto_settle_after_days")}
            <input class="input days" use:scopeField={"auto_settle_after_days"} type="number" min="1" step="1" aria-busy={scope.saving("auto_settle_after_days")} disabled={scope.saving("auto_settle_after_days") || !scope.preferencesReady} value={settings.auto_settle_after_days ?? ""} onchange={event => setDays(event.currentTarget.value)} aria-label="Days without activity" />
            <span class="muted">days</span>
          {:else}<span class="muted">Off</span>{/if}
          <span class="switch"><input {id} aria-describedby={describedby} use:scopeField={"auto_settle_after_days"} type="checkbox" role="switch" aria-label="Settle inactive threads" aria-busy={scope.saving("auto_settle_after_days")} disabled={scope.saving("auto_settle_after_days") || !scope.preferencesReady} checked={settings.auto_settle_after_days != null} onchange={event => void saveDays(event.currentTarget.checked ? 14 : null)} /></span>
        {/snippet}
      </SettingsRow>
    {/key}
  {/if}
  <SettingsRow id="dismiss-task-lists" title="Dismiss finished task lists" description="Hide a completed agent task list after this delay." controlId="task-dismiss-after">
    {#snippet preference()}<PreferenceScope entry={scope.preference("task_dismissal")} label="dismiss finished task lists" scope={scope.preferenceScope} disabled={savingDismissal || !scope.preferencesReady} onchange={(change, target) => void scope.changePreference("task_dismissal", change, target)} />{/snippet}
    {#snippet control({ id, describedby })}
      {#key resetTick}
        <select bind:this={dismissalSelect} use:styledSelect class="select" {id} aria-describedby={describedby} aria-label="Dismiss finished task lists" value={settings?.task_dismissal?.seconds ?? 120} disabled={savingDismissal || !scope.preferencesReady} onchange={event => void saveDismissal(Number(event.currentTarget.value))}>
          {#each TASK_DISMISS_DELAYS as option}<option value={option.seconds}>{option.label}</option>{/each}
        </select>
      {/key}
    {/snippet}
  </SettingsRow>
  {#if savingDismissal}<SettingsLoading label="Saving task dismissal…" />{/if}
  {#if dismissalError}
    <SettingsNotice tone="bad">{dismissalError} <button class="btn ghost sm" type="button" disabled={savingDismissal || pendingDismissal === null || !scope.preferencesReady} onclick={() => { if (pendingDismissal !== null) void saveDismissal(pendingDismissal); }}>Retry</button></SettingsNotice>
  {/if}
</SettingsSection>

{#if !scope.fleet}
  <SettingsSection id="tasks-native" title="Advanced" description="Native agent task settings" variant="plain">
    {#snippet headerAction()}<button class="btn ghost sm" type="button" aria-expanded={nativeOpen} onclick={() => (nativeOpen = !nativeOpen)}>{nativeOpen ? "Hide" : "Show"}</button>{/snippet}
    {#if nativeOpen}<NativeSettings profile={settings?.omp?.default_profile ?? "default"} page="advanced" subset="tasks" />{/if}
  </SettingsSection>
{/if}

<style>
  .days { width: 72px; }
</style>
