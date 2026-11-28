<script lang="ts">
  import type { StatusKind } from "@melonsmasher/noli-presentation/timeline";
  import type { IconName } from "@melonsmasher/noli-presentation/brand";
  import Icon from "./Icon.svelte";

  // The one status indicator for every timeline row (#315): one shape per
  // state, so it reads without colour, named in the row's own tensed words.
  // `onclick` makes it the row's single action (review a pending approval).
  let { status, label, onclick }: { status: StatusKind; label: string; onclick?: () => void } = $props();
  const ICON: Record<Exclude<StatusKind, "running">, IconName> = { waiting: "clock", done: "check", failed: "x", stopped: "slash", unknown: "question" };
</script>

{#snippet glyph()}
  <!-- The running indicator is the shared braille spinner: CSS only and absent at rest. -->
  {#if status === "running"}<span class="spinner sm" aria-hidden="true"></span>{:else}<Icon name={ICON[status]} size={14} />{/if}
{/snippet}

{#if onclick}
  <button class="status-glyph {status}" type="button" data-status={status} aria-label={label} data-tooltip={label} onclick={(event) => { event.stopPropagation(); onclick(); }}>{@render glyph()}</button>
{:else}
  <span class="status-glyph {status}" role="img" data-status={status} aria-label={label} data-tooltip={label}>{@render glyph()}</span>
{/if}

<style>
  /* A fixed box in the row's trailing slot, just before the caret, so every glyph lines up. */
  .status-glyph { display: inline-flex; align-items: center; justify-content: center; flex: 0 0 16px; width: 16px; height: 16px; margin-left: auto; padding: 0; border: 0; border-radius: 4px; background: transparent; color: var(--muted); }
  button.status-glyph { cursor: pointer; }
  button.status-glyph:hover { background: var(--panel-hover); }
  button.status-glyph:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .running, .stopped { color: var(--muted); }
  /* Timeline rows tint live spinners with the accent; the status language keeps running muted. */
  .running :global(.spinner) { color: inherit; }
  .waiting, .unknown { color: var(--warn); }
  .done { color: var(--ok); }
  .failed { color: var(--bad); }
</style>
