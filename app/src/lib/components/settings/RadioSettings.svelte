<script lang="ts">
  import { onMount } from "svelte";
  import SettingsRow from "./SettingsRow.svelte";
  let enabled = $state(false);
  onMount(() => { try { enabled = JSON.parse(localStorage.getItem("noli.radio.enabled") ?? "false") === true; } catch { enabled = false; } });
  function change(value: boolean) {
    enabled = value;
    try { localStorage.setItem("noli.radio.enabled", JSON.stringify(value)); } catch { /* Session toggle remains usable without persistent storage. */ }
    window.dispatchEvent(new CustomEvent("noli:radio-enabled", { detail: value }));
  }
</script>
<SettingsRow id="radio-setting" title="Radio" description="Shows a live radio player beside Metrics in the sidebar. Showing it does not start playback.">
  {#snippet control({ id, describedby })}<input {id} aria-describedby={describedby} type="checkbox" role="switch" aria-label="Show radio in the sidebar" checked={enabled} onchange={e => change(e.currentTarget.checked)} />{/snippet}
</SettingsRow>
