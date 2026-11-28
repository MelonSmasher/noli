<script lang="ts">
  import type { Snippet } from "svelte";

  let { title, width = "readable", scopeControl, action, children }: { title?: string; width?: "readable" | "wide"; scopeControl?: Snippet; action?: Snippet; children: Snippet } = $props();
</script>

<div class="settings-page {width}">
  {#if title}
    <header class="page-heading">
      <h1 tabindex="-1">{title}</h1>
      <div class="page-controls">{@render scopeControl?.()}{@render action?.()}</div>
    </header>
  {/if}
  {@render children()}
</div>

<style>
  .settings-page { display: flex; flex-direction: column; gap: 32px; width: 100%; max-width: 760px; min-width: 0; margin: 0 auto; }
  .wide { max-width: 1000px; }
  .page-heading { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: baseline; gap: 12px 24px; padding: 0 16px; }
  h1 { margin: 0; font-size: 30px; line-height: 1.18; font-weight: 600; overflow-wrap: anywhere; }
  .page-controls { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; min-width: 0; }
  @media (max-width: 640px) { h1 { font-size: 24px; } .settings-page { gap: 24px; } }
</style>
