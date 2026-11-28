<script lang="ts">
  import { styledSelect } from "$lib/styled-select";
  import RadioSettings from "./RadioSettings.svelte";
  import AdvisorSettings from "./AdvisorSettings.svelte";
  import ToolReportSettings from "./ToolReportSettings.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import { editors } from "$lib/editors.svelte";
  import { composerPreferences } from "$lib/composer-preferences.svelte";
  const terminals = $derived(editors.catalog.filter(editor => editor.id === "iterm2" || editor.id.startsWith("terminal:") || (editor.id === "terminal" && !editors.catalog.some(candidate => candidate.id.startsWith("terminal:")))));
</script>

<SettingsSection id="behavior" title="Behavior" device>
  <SettingsRow id="follow-up-behavior-row" title="Follow-up behavior" description="Choose what sending does while the agent is working on this device." controlId="follow-up-behavior">
    {#snippet control({ id, describedby })}
      <select use:styledSelect class="select" {id} aria-describedby={describedby} value={composerPreferences.followUpBehavior} onchange={(event) => composerPreferences.setFollowUpBehavior(event.currentTarget.value)}>
        <option value="steer">Steer the running turn</option>
        <option value="queue">Queue for after the turn</option>
      </select>
    {/snippet}
  </SettingsRow>
  <SettingsRow id="external-terminal" title="External terminal" description="Opens Terminal, Vim and Neovim from a thread." controlId="preferred-terminal">
    {#snippet control({ id, describedby })}
      <select use:styledSelect class="select" {id} aria-describedby={describedby} value={editors.preferredTerminal ?? ""} onchange={(event) => editors.setTerminal(event.currentTarget.value)}>
        <option value="">Automatic</option>
        {#each terminals as terminal}
          <option value={terminal.id}>{terminal.name}</option>
        {/each}
        {#if editors.preferredTerminal && !terminals.some(terminal => terminal.id === editors.preferredTerminal)}
          <option value={editors.preferredTerminal}>Unavailable — using Automatic</option>
        {/if}
      </select>
    {/snippet}
  </SettingsRow>
  <RadioSettings />
</SettingsSection>
<AdvisorSettings />
<ToolReportSettings />
