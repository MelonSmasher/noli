<script lang="ts">
  import { settingsScope as scope, formatSettingValue } from "$lib/settings-scope.svelte";
  let { path }: { path: string } = $props();
</script>

{#if scope.mixed(path)}
  <details class="mixed-setting">
    <summary><span class="mixed-dot"></span>Mixed<span class="sr-only"> values across machines</span></summary>
    <div class="machine-values">
      {#each scope.values(path) as entry (entry.id)}
        <span class="machine-name">{entry.label}</span><span class="machine-value">{entry.value === undefined ? "Offline · not changed" : formatSettingValue(entry.value)}</span>
      {/each}
    </div>
  </details>
{/if}

<style>
  .mixed-setting { display: block; width: fit-content; margin-top: 5px; font-size: var(--fs-xs); font-weight: 400; }
  summary { display: flex; align-items: center; gap: 5px; width: fit-content; cursor: pointer; list-style: none; border: 1px solid color-mix(in srgb, var(--accent) 25%, var(--border)); background: color-mix(in srgb, var(--accent) 7%, var(--panel)); color: var(--accent); padding: 2px 7px; border-radius: 20px; }
  summary::-webkit-details-marker { display: none; }
  summary:hover { background: color-mix(in srgb, var(--accent) 13%, var(--panel)); }
  summary:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
  .mixed-dot { height: 5px; width: 5px; background: currentColor; border-radius: 50%; }
  .machine-values { display: grid; grid-template-columns: minmax(70px, auto) minmax(0, 1fr); gap: 5px 18px; padding: 10px 0 4px; max-width: 400px; }
  .machine-name { color: var(--text-2); }
  .machine-value { color: var(--muted); overflow-wrap: anywhere; text-align: right; }
  .sr-only { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); }
</style>
