<script lang="ts">
  import type { Snippet } from "svelte";

  // One container draws the section's row dividers, without boxing the section into a card.
  // `disabled` (even `false`) renders a fieldset, which disables every control inside at once.
  let { variant = "grouped", disabled, label, hidden = false, children }: {
    variant?: "grouped" | "plain";
    disabled?: boolean;
    label?: string;
    /** Hidden, not removed: collapsed content keeps its state and unsaved drafts. */
    hidden?: boolean;
    children: Snippet;
  } = $props();
</script>

{#if disabled !== undefined}
  <fieldset class="settings-group {variant}" {disabled} {hidden} aria-label={label}>{@render children()}</fieldset>
{:else}
  <div class="settings-group {variant}" {hidden} role={label ? "group" : undefined} aria-label={label}>{@render children()}</div>
{/if}

<style>
  .settings-group { position: relative; min-width: 0; margin: 0; padding: 0; border: 0; }
  .grouped { border-bottom: 1px solid var(--border); }
  .grouped > :global(*) + :global(*) { border-top: 1px solid var(--border); }
  .settings-group[hidden] { display: none; }
  .plain { display: flex; flex-direction: column; gap: 12px; }
</style>
