<script lang="ts">
  // One status chip for every connection and account state in Settings: a dot (or a spinner
  // while connecting) and a short label, coloured by tone. Long detail goes in the tooltip.
  let { tone, label, busy = false, detail }: { tone: "ok" | "warn" | "bad" | "muted"; label: string; busy?: boolean; detail?: string } = $props();
</script>

<span class="status-chip {tone}" data-tooltip={detail}>
  {#if busy}<span class="spinner sm"></span>{:else}<span class="dot"></span>{/if}
  <span class="label">{label}</span>
</span>

<style>
  .status-chip { display: inline-flex; align-items: center; gap: 6px; min-width: 0; max-width: 260px; height: 20px; padding: 0 8px; border-radius: 999px; background: var(--panel-active); color: var(--muted); font-size: var(--fs-xs); white-space: nowrap; }
  .label { min-width: 0; overflow: hidden; text-overflow: ellipsis; }
  .dot { width: 6px; height: 6px; flex-shrink: 0; border-radius: 50%; background: currentColor; }
  .ok { background: var(--ok-soft); color: var(--ok); }
  .warn { background: var(--warn-soft); color: var(--warn); }
  .bad { background: var(--bad-soft); color: var(--bad); }
</style>
