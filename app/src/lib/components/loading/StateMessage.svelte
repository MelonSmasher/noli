<script lang="ts">
  import type { Snippet } from "svelte";
  // Empty and failed states: what belongs here (or what failed, and where), then the next action.
  let { title, detail = null, failed = false, actions }: { title: string; detail?: string | null; failed?: boolean; actions?: Snippet } = $props();
</script>

<div class="empty" class:failed role={failed ? "alert" : undefined}>
  <h3>{title}</h3>
  {#if detail}<p>{detail}</p>{/if}
  {#if actions}<div class="empty-actions">{@render actions()}</div>{/if}
</div>
