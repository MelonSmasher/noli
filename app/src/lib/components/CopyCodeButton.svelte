<script lang="ts">
  import { onDestroy } from "svelte";
  import Icon from "./Icon.svelte";

  let { getText, noun = "code" }: { getText: () => string; noun?: "code" | "text" } = $props();
  let status = $state<"idle" | "copied" | "failed">("idle");
  let busy = $state(false);
  let timer: ReturnType<typeof setTimeout> | undefined;
  const label = $derived(status === "copied" ? "Copied!" : status === "failed" ? "Copy failed — try again" : `Copy ${noun}`);

  async function copy() {
    busy = true;
    clearTimeout(timer);
    try {
      await navigator.clipboard.writeText(getText());
      status = "copied";
    } catch {
      status = "failed";
    } finally {
      busy = false;
      timer = setTimeout(() => status = "idle", 2000);
    }
  }

  onDestroy(() => clearTimeout(timer));
</script>

<button type="button" class="code-copy-button" class:feedback={status !== "idle"} class:failed={status === "failed"}
  aria-label={label} data-tooltip={label} disabled={busy} onclick={copy}>
  {#if status === "copied"}<Icon name="check" size={15} />
  {:else if status === "failed"}<Icon name="warn" size={15} />
  {:else}<svg width="15" height="15" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3" aria-hidden="true"><rect x="5.5" y="5.5" width="8" height="8" rx="1.5" /><path d="M10.5 5.5v-2a1 1 0 0 0-1-1h-6a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2" /></svg>{/if}
</button>
<span class="sr-only" role="status">{status === "copied" ? `${noun === "code" ? "Code" : "Text"} copied to clipboard` : status === "failed" ? `Could not copy ${noun} to clipboard` : ""}</span>

<style>
  .sr-only { position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; border: 0; }
</style>
