<script lang="ts">
  import { minimapStops, type TurnNavigation } from "$lib/turn-navigation";
  import Icon from "./Icon.svelte";
  let { navigation, visible, onselect }: { navigation: TurnNavigation; visible: boolean; onselect: (index: number) => void } = $props();
  const turns = $derived(navigation.turns);
  const stops = $derived(minimapStops(turns.length));
  let hovered = $state<number | null>(null);
  let dragging = $state(false);
  let rail = $state<HTMLDivElement | null>(null);
  const selected = $derived(Math.min(turns.length - 1, hovered ?? navigation.current));
  const preview = $derived(turns[selected]?.preview ?? "User message");

  function select(index: number) {
    if (!visible || !turns.length) return;
    onselect(Math.max(0, Math.min(turns.length - 1, index)));
  }
  function pointerIndex(event: PointerEvent): number {
    const box = rail!.getBoundingClientRect();
    return Math.max(0, Math.min(turns.length - 1, Math.round((event.clientY - box.top) / box.height * (turns.length - 1))));
  }
  function pointerdown(event: PointerEvent) {
    if (event.button !== 0 || !rail) return;
    event.preventDefault();
    rail.focus({ preventScroll: true });
    rail.setPointerCapture(event.pointerId);
    dragging = true;
    hovered = pointerIndex(event);
    select(hovered);
  }
  function pointermove(event: PointerEvent) {
    // A selection that began in the transcript must pass over the rail untouched.
    if (event.buttons && !dragging) return;
    const next = pointerIndex(event);
    if (next === hovered) return;
    hovered = next;
    if (dragging) select(next);
  }
  function release() { dragging = false; hovered = null; }
  function railKey(event: KeyboardEvent) {
    const target = event.key === "Home" ? 0 : event.key === "End" ? turns.length - 1 : event.key === "ArrowUp" ? navigation.current - 1 : event.key === "ArrowDown" ? navigation.current + 1 : null;
    if (target === null) return;
    event.preventDefault();
    event.stopPropagation();
    hovered = null;
    select(target);
  }
  function shortcut(event: KeyboardEvent) {
    if (!visible || event.defaultPrevented || !event.altKey || !(event.ctrlKey || event.metaKey) || event.shiftKey || (event.key !== "ArrowUp" && event.key !== "ArrowDown")) return;
    // Do not steal editable cursor shortcuts or act through a modal dialog.
    if ((event.target instanceof Element && event.target.closest("input, textarea, select, [contenteditable]:not([contenteditable='false'])")) || document.querySelector('[role="dialog"], dialog[open]')) return;
    event.preventDefault();
    select(navigation.current + (event.key === "ArrowUp" ? -1 : 1));
  }
</script>

<svelte:document onkeydown={shortcut} />
{#if visible && turns.length > 1}
  <nav class="turn-navigation" aria-label="Conversation turns">
    <button class="btn ghost sm icon" type="button" aria-label="Previous turn" data-tooltip="Previous turn (Ctrl/⌘+Alt+↑)" disabled={navigation.current <= 0} onclick={() => select(navigation.current - 1)}><span class="up"><Icon name="chevron" size={14} /></span></button>
    <div class="minimap" class:dragging bind:this={rail} role="slider" tabindex="0" aria-label="Conversation minimap" aria-orientation="vertical" aria-valuemin={1} aria-valuemax={turns.length} aria-valuenow={navigation.current + 1} aria-valuetext={`Turn ${navigation.current + 1} of ${turns.length}: ${turns[navigation.current]?.preview ?? ''}`} data-tooltip={`Turn ${selected + 1}: ${preview}`} onkeydown={railKey} onpointerdown={pointerdown} onpointermove={pointermove} onpointerup={release} onpointercancel={release} onlostpointercapture={release} onpointerleave={() => { if (!dragging) hovered = null; }}>
      {#each stops as index (index)}<span class="mark" style:top="{index / (turns.length - 1) * 100}%" aria-hidden="true"></span>{/each}
      <span class="current" style:top="{navigation.current / (turns.length - 1) * 100}%" aria-hidden="true"></span>
      {#if hovered !== null}<span class="hovered" style:top="{hovered / (turns.length - 1) * 100}%" aria-hidden="true"></span>{/if}
    </div>
    <button class="btn ghost sm icon" type="button" aria-label="Next turn" data-tooltip="Next turn (Ctrl/⌘+Alt+↓)" disabled={navigation.current >= turns.length - 1} onclick={() => select(navigation.current + 1)}><Icon name="chevron" size={14} /></button>
  </nav>
{/if}

<style>
  .turn-navigation { position: absolute; z-index: 2; top: 14px; right: 6px; bottom: 64px; max-height: 360px; width: 28px; display: flex; flex-direction: column; align-items: center; gap: 12px; pointer-events: none; }
  .turn-navigation button, .minimap { pointer-events: auto; }
  .turn-navigation button { flex-shrink: 0; width: 28px; height: 28px; background: var(--panel); }
  .up { display: flex; transform: rotate(180deg); }
  .minimap { flex: 1; width: 24px; min-height: 48px; position: relative; cursor: pointer; touch-action: none; user-select: none; }
  .minimap:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; border-radius: 3px; }
  .mark, .current, .hovered { position: absolute; right: 6px; width: 10px; height: 2px; border-radius: 2px; background: var(--muted); opacity: .4; pointer-events: none; }
  .current { width: 18px; background: var(--accent); opacity: 1; height: 3px; }
  .hovered { width: 22px; background: var(--text); opacity: .8; }
  .dragging { cursor: grabbing; }
  @media (max-width: 600px) { .turn-navigation { right: 2px; max-height: 240px; } }
</style>
