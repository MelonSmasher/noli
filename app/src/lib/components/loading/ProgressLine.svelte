<script lang="ts">
  // The single "refreshing" signal: a line under the pane header, over content that stays readable.
  // Its parent must be positioned. `label` is announced politely; the line itself is decorative.
  let { label, slow = null }: { label: string; slow?: string | null } = $props();
</script>

<span class="progress-line loading-delay" aria-hidden="true"></span>
<span class="visually-hidden" role="status">{label}</span>
{#if slow}<span class="slow-note" role="status">{slow}</span>{/if}

<style>
  /* Appears only once a read is genuinely slow: four seconds, no timers. */
  .slow-note { position: absolute; right: 16px; bottom: 6px; z-index: 2; color: var(--muted); font-size: var(--fs-xs); white-space: nowrap; pointer-events: none; animation: slow-note 1ms linear 4s both; }
  @keyframes slow-note { from { visibility: hidden; } to { visibility: visible; } }
</style>
