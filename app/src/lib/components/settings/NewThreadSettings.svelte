<script lang="ts">
  import { styledSelect } from "$lib/styled-select";
  import type { SubmodulePolicy, WorkspaceKind } from "@melonsmasher/noli-contracts";
  import { settingsScope as scope, scopeField } from "$lib/settings-scope.svelte";
  import PreferenceScope from "./PreferenceScope.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import SettingsLoading from "./SettingsLoading.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";

  const settings = $derived(scope.settings);
  const unavailable = $derived(!scope.preferencesReady);
</script>

<SettingsSection id="new-threads" title="New threads" description="Choose how new threads start and where they work." disabled={unavailable} label="Workspace defaults">
  {#if !settings}
    {#if scope.connectedIds.length}<SettingsLoading label="Loading settings…" />{:else}<SettingsNotice>Connect a selected machine to change its settings.</SettingsNotice>{/if}
  {:else}
    {#key scope.target}
      <SettingsRow id="default-workspace" title="Default workspace">
        {#snippet preference()}<PreferenceScope entry={scope.preference("default_workspace")} label="default workspace" scope={scope.preferenceScope} disabled={unavailable || scope.saving("default_workspace")} onchange={(change, target) => void scope.changePreference("default_workspace", change, target)} />{/snippet}
        {#snippet control({ id })}<select {id} use:styledSelect class="select" use:scopeField={"default_workspace"} aria-label="Default workspace" aria-busy={scope.saving("default_workspace")} disabled={scope.saving("default_workspace")} value={settings.default_workspace} onchange={event => void scope.setPreference({ field: "default_workspace", value: event.currentTarget.value as WorkspaceKind }, "Workspace defaults")}><option value="worktree">New worktree</option><option value="checkout">Current checkout</option></select>{/snippet}
      </SettingsRow>
      <SettingsRow id="submodules" title="Submodules">
        {#snippet preference()}<PreferenceScope entry={scope.preference("submodule_policy")} label="submodules" scope={scope.preferenceScope} disabled={unavailable || scope.saving("submodule_policy")} onchange={(change, target) => void scope.changePreference("submodule_policy", change, target)} />{/snippet}
        {#snippet control({ id })}<select {id} use:styledSelect class="select" use:scopeField={"submodule_policy"} aria-label="Submodule policy" aria-busy={scope.saving("submodule_policy")} disabled={scope.saving("submodule_policy")} value={settings.submodule_policy} onchange={event => void scope.setPreference({ field: "submodule_policy", value: event.currentTarget.value as SubmodulePolicy }, "Workspace defaults")}><option value="skip">Skip</option><option value="top_level">Top-level</option><option value="recursive">Recursive</option></select>{/snippet}
      </SettingsRow>
    {/key}
  {/if}
</SettingsSection>
