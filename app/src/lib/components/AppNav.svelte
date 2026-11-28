<script lang="ts" module>
  import { tick } from "svelte";
  import { store } from "$lib/store.svelte";

  export type Page = "settings" | "usage";

  /**
   * Focuses the page's rail button in the rail that is shown. The inbox
   * sidebar stays mounted (hidden) behind Settings, so two rails can exist.
   */
  export function focusNavButton(page: Page): void {
    const buttons = document.querySelectorAll<HTMLButtonElement>(`.app-nav [data-view="${page}"]`);
    // The rail footer is always on screen: skip scroll-into-view, which would
    // force a synchronous layout of the whole just-shown sidebar in the click.
    const target = Array.from(buttons).find(button => !button.closest("[hidden]"))
      ?? document.querySelector<HTMLButtonElement>(".sidebar-toggle");
    target?.focus({ preventScroll: true });
  }

  /** Opens a page, or returns to threads when it is already open; focus follows to the rail button. */
  export async function togglePage(page: Page): Promise<void> {
    store.view = store.view === page ? "inbox" : page;
    await tick();
    focusNavButton(page);
  }
</script>

<script lang="ts">
  import Icon from "./Icon.svelte";
  import RadioTool from "./RadioTool.svelte";

  // Navigation stays in the same corner of every left rail.
  let { onnavigate }: { onnavigate?: () => void } = $props();
</script>

<footer class="sidebar-footer app-nav">
  <button class="sidebar-tool" type="button" data-view="settings" aria-label="Settings" aria-pressed={store.view === "settings"} data-tooltip={store.view === "settings" ? "Close settings (Esc) · Search settings (/ or ⌘F)" : "Settings (⌘,)"} onclick={() => { onnavigate?.(); void togglePage("settings"); }}><Icon name="gear" /></button>
  <button class="sidebar-tool" type="button" data-view="usage" aria-label="Metrics" aria-pressed={store.view === "usage"} data-tooltip={store.view === "usage" ? "Close metrics (Esc)" : "Metrics"} onclick={() => { onnavigate?.(); void togglePage("usage"); }}><Icon name="chart" /></button>
  <RadioTool />
</footer>

<style>
  .app-nav { gap: 2px; padding: 6px 8px; border-top: 1px solid var(--border); }
</style>
