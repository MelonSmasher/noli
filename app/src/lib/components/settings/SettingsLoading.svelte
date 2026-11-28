<script lang="ts">
  import Skeleton from "../loading/Skeleton.svelte";
  let { label }: { label: string } = $props();
</script>

<div class="settings-loading loading-delay" aria-busy="true">
  <span class="sr-only" role="status">{label}</span>
  {#each [1, 2, 3] as row (row)}
    <div class="loading-row" aria-hidden="true"><div class="copy"><Skeleton width="45%" height="12px" /><Skeleton width="75%" height="10px" /></div><Skeleton width="112px" height="26px" /></div>
  {/each}
</div>

<style>
  .settings-loading { padding: 0 16px; }
  .loading-row { display: flex; align-items: center; justify-content: space-between; gap: 20px; padding: 16px 0; }
  .loading-row + .loading-row { border-top: 1px solid var(--border); }
  .copy { display: flex; flex: 1; flex-direction: column; gap: 9px; }
</style>
