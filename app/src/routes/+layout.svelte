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
  import { desktopProgress, desktopUpdates } from "$lib/software-updates.svelte";
  import TooltipLayer from "$lib/components/TooltipLayer.svelte";
  import { observeUiFailures } from "$lib/ui-diagnostics";
  type DraftFlush = { request_id: string; intent: "quit" | "update" };
  type DraftFlushCancelled = { request_id: string; reason: "drafts" | "update" };
  let shutdownRequest = $state<DraftFlush | null>(null);
  const desktopUpdate = $derived(desktopUpdates.view);

  async function prepareShutdown(request: DraftFlush) {
    const { request_id: requestId, intent } = request;
    shutdownRequest = request;
    store.closing = true;
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
    store.shutdownError = null;
    try {
      // The thread cache is best effort (its writes never throw); drafts decide whether shutdown is safe.
      await Promise.all([store.flushComposerDrafts(), store.flushThreadCache()]);
      if (shutdownRequest?.request_id !== requestId) return;
      await invoke("drafts_shutdown_complete", { requestId, saved: true });
    } catch (error) {
      if (shutdownRequest?.request_id !== requestId) return;
      store.shutdownError = `Could not safely ${intent === "update" ? "update Noli" : "quit"}: ${error instanceof Error ? error.message : String(error)}`;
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
      listeners.push(await listen<DraftFlush>("noli://drafts-flush", (event) => { void prepareShutdown(event.payload); }));
      listeners.push(await listen<DraftFlushCancelled>("noli://drafts-flush-cancelled", ({ payload }) => {
        if (shutdownRequest?.request_id !== payload.request_id) return;
        const { intent } = shutdownRequest;
        shutdownRequest = null;
        store.closing = false;
        if (payload.reason === "drafts") {
          store.shutdownError ??= intent === "update"
            ? "Draft saving did not complete. Noli stayed open; retry storage and try the update again."
            : "Draft saving did not complete. Noli stayed open; retry storage and quit again.";
        }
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
  <div class="draft-shutdown-overlay" role="status">
    {#if shutdownRequest?.intent !== "update"}Saving drafts before quitting…
    {:else if desktopUpdate?.operation && ["installing", "restarting", "confirming"].includes(desktopUpdate.operation.phase)}
      {desktopProgress(desktopUpdate.operation)}
    {:else}
      {desktopUpdate?.recovery?.message ?? desktopUpdate?.failure?.message ?? "Saving drafts before updating Noli…"}
    {/if}
  </div>
{/if}

<style>
  .app-surface { display: contents; }
  .draft-lifecycle-notice { position: fixed; z-index: 1100; bottom: 16px; left: 16px; right: 16px; display: flex; gap: 12px; align-items: center; padding: 12px; background: var(--panel-raised); color: var(--text); border: 1px solid var(--border); border-radius: 8px; }
  .draft-shutdown-overlay { position: fixed; inset: 0; z-index: 1200; display: grid; place-items: center; background: rgb(0 0 0 / 65%); color: white; }
</style>
