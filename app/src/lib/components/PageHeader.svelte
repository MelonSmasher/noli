<script lang="ts">
  import type { Snippet } from "svelte";
  import BackButton from "./BackButton.svelte";

  // Top bar for Settings and Metrics: Back, where you are, then optional page actions on the right.
  let { crumbs, onback, actions, breadcrumbOnly = false }: { crumbs: string[]; onback: () => void; actions?: Snippet; breadcrumbOnly?: boolean } = $props();
</script>

<header class="page-header" data-tauri-drag-region>
  <BackButton to="threads" onclick={onback} />
  <nav class="crumbs" aria-label="Location" data-tauri-drag-region>
    {#each crumbs as crumb, index (index)}
      {#if index > 0}<span class="separator" aria-hidden="true">/</span>{/if}
      {#if index === crumbs.length - 1}
        {#if breadcrumbOnly}<span class="crumb current" aria-current="page">{crumb}</span>{:else}<h1 class="crumb current" aria-current="page">{crumb}</h1>{/if}
      {:else}<span class="crumb" data-tauri-drag-region>{crumb}</span>{/if}
    {/each}
  </nav>
  <span class="spacer" data-tauri-drag-region></span>
  {#if actions}<div class="actions">{@render actions()}</div>{/if}
</header>

<style>
  .page-header { display: flex; align-items: center; gap: 8px; min-width: 0; height: var(--titlebar-h); padding: 0 12px 0 16px; user-select: none; -webkit-user-select: none; }
  .crumbs { display: flex; align-items: center; gap: 8px; min-width: 0; overflow: hidden; font-size: var(--fs-sm); }
  .separator { color: var(--faint); flex-shrink: 0; }
  .crumb { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--muted); }
  .crumb.current { margin: 0; font-size: inherit; color: var(--text); font-weight: 600; }
  .spacer { flex: 1; align-self: stretch; }
  .actions { display: flex; align-items: center; gap: 8px; flex-shrink: 0; }
</style>
