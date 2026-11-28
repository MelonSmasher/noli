<script lang="ts">
  import type { Snippet } from "svelte";
  import Icon from "../Icon.svelte";

  // A note, warning or error inside or below a group. Errors are alerts; the rest are status.
  let { tone = "info", children }: { tone?: "info" | "warn" | "bad"; children: Snippet } = $props();
</script>

<div class="settings-notice {tone}" role={tone === "bad" ? "alert" : "status"}>
  <Icon name={tone === "info" ? "question" : "warn"} size={13} />
  <div class="body">{@render children()}</div>
</div>

<style>
  .settings-notice { display: flex; align-items: flex-start; gap: 8px; padding: 10px 16px; color: var(--muted); font-size: var(--fs-xs); line-height: 1.55; }
  .settings-notice :global(.icon) { margin-top: 2px; }
  .info :global(.icon) { color: var(--info); }
  .warn :global(.icon) { color: var(--warn); }
  .bad { color: var(--text); }
  .bad :global(.icon) { color: var(--bad); }
  .body { flex: 1; min-width: 0; overflow-wrap: anywhere; }
  .body :global(strong) { font-weight: 500; color: var(--text); }
  .body :global(.btn) { margin-left: 6px; vertical-align: middle; }
</style>
