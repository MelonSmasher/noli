<script lang="ts">
  import { onMount } from "svelte";
  import { insertContext } from "$lib/context-actions";
  import type { ContextReference } from "@melonsmasher/noli-presentation/composer";
  import { store } from "$lib/store.svelte";

  let { host, kind, label, source, selectionSource, oninsert }: {
    host: HTMLElement | undefined;
    kind: ContextReference["kind"];
    label: string;
    source: ContextReference["source"];
    selectionSource?: (range: Range) => ContextReference["source"];
    oninsert?: () => void;
  } = $props();
  let captured = $state<ContextReference | null>(null);
  let error = $state("");
  let busy = $state(false);
  let originScopeKey = "";
  let anchor = $state<{ x: number; y: number } | null>(null);
  onMount(() => {
    const select = () => {
      const selection = window.getSelection();
      if (!host || !selection?.rangeCount || selection.isCollapsed) { captured = null; anchor = null; return; }
      const range = selection.getRangeAt(0);
      if (!host.contains(range.startContainer) || !host.contains(range.endContainer)) { captured = null; anchor = null; return; }
      const text = selection.toString();
      if (!text.trim()) { captured = null; anchor = null; return; }
      const rect = range.getBoundingClientRect();
      anchor = { x: Math.max(8, Math.min(rect.left, innerWidth - 150)), y: Math.max(8, rect.top - 34) };
      captured = { version: 1, kind, label, mode: "captured", text,
        source: { ...source, ...selectionSource?.(range) }, capturedAt: Date.now() };
      originScopeKey = store.composerKey;
      error = "";
    };
    document.addEventListener("selectionchange", select);
    const scroll = () => { captured = null; anchor = null; };
    window.addEventListener('scroll', scroll, true);
    return () => { document.removeEventListener("selectionchange", select); window.removeEventListener('scroll', scroll, true); };
  });
  async function insert() {
    if (!captured || busy) return;
    busy = true;
    try {
      await insertContext(captured, originScopeKey);
      captured = null;
      anchor = null;
      window.getSelection()?.removeAllRanges();
      oninsert?.();
    } catch (cause) { error = cause instanceof Error ? cause.message : String(cause); }
    finally { busy = false; }
  }
</script>

{#if captured && anchor}
  <div class="selection-context" style:left={`${anchor.x}px`} style:top={`${anchor.y}px`}>
    <button type="button" class="btn sm icon-only" disabled={busy} aria-label={kind === "quote" ? "Insert quotation into message" : "Insert selection into message"} data-tooltip={kind === "quote" ? "Insert quote" : "Insert selection"} onmousedown={(event) => event.preventDefault()} onclick={insert}>
      <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true"><path d="M5 4h14v12H9l-4 4V4Z"/><path d="M12 7v6m-3-3h6"/></svg>
    </button>
    {#if error}<span role="alert">{error}</span>{/if}
  </div>
{/if}

<style>
  .selection-context { display: flex; gap: 6px; align-items: center; font-family: var(--font); font-size: var(--fs-xs); position: fixed; z-index: 100; padding: 0; border-radius: 6px; background: var(--panel); box-shadow: 0 2px 10px #0003; }
  .icon-only { display: inline-flex; align-items: center; justify-content: center; width: 28px; height: 28px; padding: 0; color: var(--accent); }
  [role="alert"] { color: var(--bad); }
</style>
