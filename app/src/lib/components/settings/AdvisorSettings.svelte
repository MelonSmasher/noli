<script lang="ts">
  import { settingsScope as scope, scopeField } from "$lib/settings-scope.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import SettingsLoading from "./SettingsLoading.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";
  const settings = $derived(scope.settings);
</script>

<SettingsSection id="advisor" title="Advisor" disabled={!scope.ready}>
  {#if !settings}
    {#if scope.connectedIds.length}<SettingsLoading label="Loading settings…" />{:else}<SettingsNotice>Connect a selected machine to change its settings.</SettingsNotice>{/if}
  {:else}
    {#key scope.target}
      <SettingsRow id="advisor-auto-respond" title="Respond to advisor feedback automatically" description="The agent acts on new advisor feedback. Uses extra model requests." mixed="auto_respond_to_advisor">
        {#snippet control({ id, describedby })}
          <span class="switch"><input {id} aria-describedby={describedby} use:scopeField={"auto_respond_to_advisor"} type="checkbox" role="switch" aria-label="Automatically respond to advisor feedback" aria-busy={scope.saving("auto_respond_to_advisor")} disabled={scope.saving("auto_respond_to_advisor")} checked={settings.auto_respond_to_advisor ?? false} onchange={event => void scope.update({ auto_respond_to_advisor: event.currentTarget.checked }, "Advisor")} /></span>
        {/snippet}
      </SettingsRow>
    {/key}
  {/if}
</SettingsSection>
