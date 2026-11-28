<script lang="ts">
  import type { Snippet } from "svelte";
  import "../app.css";
  import { onMount } from "svelte";
  import { appearance } from "$lib/appearance.svelte";
  import { startDocumentAnimationClock } from "$lib/animation-clock";
  import { modelPreferences } from "$lib/modelPreferences.svelte";
  import { terminalAppearance } from "$lib/terminal-appearance.svelte";
  import { sidebarPreferences } from "$lib/sidebar-preferences.svelte";
  import { invoke, isTauri } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { store } from "$lib/store.svelte";
  import TooltipLayer from "$lib/components/TooltipLayer.svelte";
  import { observeUiFailures } from "$lib/ui-diagnostics";
  let shutdownRequest: string | null = null;

  async function prepareShutdown(requestId: string) {
    shutdownRequest = requestId;
    store.closing = true;
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
    store.shutdownError = null;
    try {
      // The thread cache is best effort (its writes never throw); drafts decide whether quitting is safe.
      await Promise.all([store.flushComposerDrafts(), store.flushThreadCache()]);
      if (shutdownRequest !== requestId) return;
      await invoke("drafts_shutdown_complete", { requestId, saved: true });
    } catch (error) {
      if (shutdownRequest !== requestId) return;
      store.shutdownError = `Could not safely quit: ${error instanceof Error ? error.message : String(error)}`;
      store.closing = false;
      await invoke("drafts_shutdown_complete", { requestId, saved: false });
    }
  }
  onMount(() => {
    store.initDraftCleanup();
    const stopUiDiagnostics = observeUiFailures();
    const listeners: (() => void)[] = [];
    let disposed = false;
    if (isTauri()) void (async () => {
      listeners.push(await listen<string>("noli://drafts-flush", (event) => { void prepareShutdown(event.payload); }));
      listeners.push(await listen<string>("noli://drafts-flush-cancelled", (event) => {
        if (shutdownRequest !== event.payload) return;
        shutdownRequest = null;
        store.closing = false;
        store.shutdownError ??= "Draft saving did not complete. Noli stayed open; retry storage and quit again.";
      }));
      if (disposed) { for (const stop of listeners) stop(); return; }
      await invoke("drafts_shutdown_ready");
    })().catch((error) => { store.shutdownError = `Quit protection unavailable: ${String(error)}`; });
    const stopAppearance = appearance.init();
    const stopAnimationClock = startDocumentAnimationClock();
    const stopModelPreferences = modelPreferences.init();
    const stopTerminalAppearance = terminalAppearance.init();
    const stopSidebarPreferences = sidebarPreferences.init();
    return () => { disposed = true; stopUiDiagnostics(); for (const stop of listeners) stop(); stopAppearance(); stopAnimationClock(); stopModelPreferences(); stopTerminalAppearance(); stopSidebarPreferences(); };
  });

  let { children }: { children: Snippet } = $props();
</script>

<div class="app-surface" inert={store.closing}>{@render children()}</div>
<TooltipLayer />

{#if store.draftCleanupError}
  <aside class="draft-lifecycle-notice" role="alert">
    <span>{store.draftCleanupError} Pending cleanup is retained on this device.</span>
    <button type="button" class="btn sm" onclick={() => store.retryDraftCleanup()}>Retry cleanup</button>
  </aside>
{/if}
{#if store.shutdownError}
  <aside class="draft-lifecycle-notice" role="alert"><span>{store.shutdownError}</span><button type="button" class="btn sm" onclick={() => { store.shutdownError = null; }}>Dismiss</button></aside>
{/if}
{#if store.closing}
  <div class="draft-shutdown-overlay" role="status">Saving drafts before quitting…</div>
{/if}

<style>
  .app-surface { display: contents; }
  .draft-lifecycle-notice { position: fixed; z-index: 1100; bottom: 16px; left: 16px; right: 16px; display: flex; gap: 12px; align-items: center; padding: 12px; background: var(--panel-raised); color: var(--text); border: 1px solid var(--border); border-radius: 8px; }
  .draft-shutdown-overlay { position: fixed; inset: 0; z-index: 1200; display: grid; place-items: center; background: rgb(0 0 0 / 65%); color: white; }
</style>
