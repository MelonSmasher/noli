<script lang="ts">
  // The one Back control: first item in the top bar of every page that is not the conversation.
  let { to, label = "Back", onclick }: { to: string; label?: string; onclick: () => void } = $props();
</script>

<button class="back-button" type="button" aria-label={`Back to ${to}`} data-tooltip={`Back to ${to} (Esc)`} {onclick}>
  <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M13 8H3M7 4 3 8l4 4" /></svg>
  <span>{label}</span>
</button>

<style>
  .back-button { display: inline-flex; align-items: center; gap: 5px; flex-shrink: 0; height: 26px; padding: 0 9px 0 7px; border: 1px solid var(--border); border-radius: var(--radius); background: transparent; color: var(--text-2); font-size: var(--fs-sm); }
  .back-button:hover { background: var(--panel-hover); color: var(--text); }
  .back-button:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  @media (max-width: 640px) { .back-button span { display: none; } .back-button { padding: 0 6px; } }
</style>
