<script lang="ts">
  import { styledSelect } from "$lib/styled-select";
  import ThemeSettings from "./ThemeSettings.svelte";
  import { terminalAppearance, DEFAULT_TERMINAL_FONT } from "$lib/terminal-appearance.svelte";
  import { sidebarPreferences } from "$lib/sidebar-preferences.svelte";
  import type { ChatWidth } from "@melonsmasher/noli-contracts";
  import { settingsScope as scope, scopeField } from "$lib/settings-scope.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";
  import Icon from "../Icon.svelte";
</script>

<ThemeSettings />


<SettingsSection id="sidebar-shelves" title="Sidebar" description="Move live threads out of the main list. A thread that needs your input always stays in the main list." device>
  <SettingsRow id="working-shelf" description="Threads that are running or have active subagents." controlId="working-shelf-toggle">
    {#snippet title()}<span class="shelf-title working"><Icon name="play" size={12} />Working shelf</span>{/snippet}
    {#snippet control({ id, describedby })}<span class="switch"><input {id} aria-describedby={describedby} type="checkbox" role="switch" checked={sidebarPreferences.working} onchange={event => sidebarPreferences.setWorking(event.currentTarget.checked)} /></span>{/snippet}
  </SettingsRow>
  <SettingsRow id="waiting-shelf" description="Threads waiting on background work, such as CI, reviews or other watches." controlId="waiting-shelf-toggle">
    {#snippet title()}<span class="shelf-title waiting"><Icon name="clock" size={12} />Waiting shelf</span>{/snippet}
    {#snippet control({ id, describedby })}<span class="switch"><input {id} aria-describedby={describedby} type="checkbox" role="switch" checked={sidebarPreferences.waiting} onchange={event => sidebarPreferences.setWaiting(event.currentTarget.checked)} /></span>{/snippet}
  </SettingsRow>
</SettingsSection>

<SettingsSection id="terminal" title="Terminal" device>
  <SettingsRow id="terminal-font-row" title="Font family" description="A font installed on this device. Leave empty for JetBrains Mono Nerd Font." controlId="terminal-font">
    {#snippet control({ id, describedby })}<input {id} aria-describedby={describedby} class="input" type="text" placeholder={DEFAULT_TERMINAL_FONT} value={terminalAppearance.fontOverride} onchange={event => terminalAppearance.setFont(event.currentTarget.value)} />{/snippet}
    <div class="terminal-preview" style:font-family={terminalAppearance.fontFamily} aria-label="Terminal font sample"><span class="muted">Font sample</span><br />noli ~/project<br />The quick brown fox · 0123456789</div>
  </SettingsRow>
  <SettingsRow id="predictive-echo" title="Predictive echo" description="Shows your typing before a slow remote server echoes it. Choose Never if your shell key bindings read secrets." controlId="terminal-prediction">
    {#snippet control({ id, describedby })}
      <select use:styledSelect class="select" {id} aria-describedby={describedby} value={terminalAppearance.prediction} onchange={event => terminalAppearance.setPrediction(event.currentTarget.value)}>
        <option value="adaptive">Adaptive</option>
        <option value="always">Always</option>
        <option value="never">Never</option>
      </select>
    {/snippet}
  </SettingsRow>
  <SettingsRow id="shell-integration" title="Shell integration" description="Lets predictive echo work at zsh and bash prompts. Turn off if it conflicts with your shell config.">
    {#snippet control({ id, describedby })}<span class="switch"><input {id} aria-describedby={describedby} type="checkbox" role="switch" aria-label="Shell integration" checked={terminalAppearance.shellIntegration} onchange={event => terminalAppearance.setShellIntegration(event.currentTarget.checked)} /></span>{/snippet}
  </SettingsRow>
</SettingsSection>
<SettingsSection id="chat" title="Machine-owned chat layout" description={scope.fleet ? "Changes update each connected machine; offline machines are skipped." : `Applies to conversations from ${scope.label}.`}>
  {#if !scope.ready}<SettingsNotice>Connect the selected machine and wait for its settings before changing chat layout.</SettingsNotice>{/if}
  <SettingsRow id="chat-width-row" title="Chat width" description="Set how wide messages and the composer can grow on large screens." controlId="chat-width" mixed="chat_width">
    {#snippet control({ id, describedby })}
      <select use:styledSelect class="select" {id} aria-describedby={describedby} use:scopeField={"chat_width"} value={scope.settings?.chat_width ?? "comfortable"} aria-busy={scope.saving("chat_width")} disabled={scope.saving("chat_width") || !scope.ready} onchange={event => void scope.update({ chat_width: event.currentTarget.value as ChatWidth }, "Chat width")}>
        <option value="comfortable">Comfortable (default)</option>
        <option value="wide">Wide</option>
        <option value="full">Full</option>
      </select>
    {/snippet}
  </SettingsRow>
</SettingsSection>

<style>
  .shelf-title { display: inline-flex; align-items: center; gap: 6px; }
  .shelf-title :global(.icon) { color: var(--shelf-color); }
  .working { --shelf-color: var(--warn); }
  .waiting { --shelf-color: var(--merged); }
  .terminal-preview { padding: 12px; border-top: 1px solid var(--border); margin-top: 12px; font-size: var(--fs-sm); line-height: 1.7; overflow-wrap: anywhere; }
</style>
