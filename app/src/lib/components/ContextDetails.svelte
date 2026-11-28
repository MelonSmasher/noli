<script lang="ts">
  import type { ContextReference } from "@melonsmasher/noli-presentation/composer";
  import { store } from "$lib/store.svelte";
  import { revealContextFile, revealContextSource } from "$lib/context-navigation";
  import { clientCall, type ResultFor } from "$lib/api";
  let { reference, onclose }: { reference: ContextReference; onclose: () => void } = $props();
  let error = $state("");
  let access = $state<ResultFor<"context.reference_status">["result"]["state"] | "checking">("checking");
  let revoking = $state(false);
  let statusGeneration = 0;
  const device = $derived(store.machines.find(view => view.machine.id === reference.source.machineId));
  $effect(() => {
    const source = reference.source;
    if (reference.kind !== "thread" || reference.mode !== "live" || !source.machineId || !source.threadId || !source.referenceId) return;
    if (device?.state.state !== "connected") { access = "unavailable"; return; }
    let cancelled = false;
    const generation = ++statusGeneration;
    access = "checking";
    void clientCall(source.machineId, { command: "context.reference_status", thread_id: source.threadId, reference_id: source.referenceId }).then(({ result }) => { if (!cancelled && generation === statusGeneration) access = result.state; }).catch(() => { if (!cancelled && generation === statusGeneration) access = "unavailable"; });
    return () => { cancelled = true; };
  });
  async function revoke() {
    const source = reference.source;
    if (!source.machineId || !source.threadId || !source.referenceId || revoking) return;
    revoking = true; error = "";
    statusGeneration++;
    try {
      await clientCall(source.machineId, { command: "context.reference_revoke", thread_id: source.threadId, reference_id: source.referenceId });
      access = "revoked";
    } catch (cause) { error = String(cause); }
    finally { revoking = false; }
  }
  let dialog: HTMLDialogElement;
  $effect(() => { if (dialog && !dialog.open) dialog.showModal(); });
  async function navigate() {
    error = "";
    try {
      const source = reference.source;
      if (source.path && source.machineId && source.threadId && !["git", "workspace"].includes(reference.kind)) {
        revealContextFile(reference);
      } else if (source.url) {
        const url = new URL(source.url);
        if (!["https:", "http:"].includes(url.protocol) || url.username || url.password) throw new Error("This context has no safe web destination.");
        await store.openLink(url.href);
      } else if (source.machineId && source.threadId) {
        await store.openThread(source.machineId, source.threadId);
        revealContextSource(reference);
      } else throw new Error("This captured context has no navigable source.");
      onclose();
    } catch (cause) { error = String(cause); }
  }
</script>
<dialog bind:this={dialog} class="context-details panel" aria-label={`Context: ${reference.label}`} onclose={onclose} oncancel={onclose}>
    <header><strong>{reference.label}</strong><button class="btn sm" type="button" onclick={onclose}>Close</button></header>
    <p class="muted">{reference.kind} · {reference.mode}{reference.capturedAt ? ` · ${new Date(reference.capturedAt).toLocaleString()}` : ""}</p>
    {#if reference.kind === "thread"}
      <p class="muted">Source: {device?.machine.label ?? reference.source.machineId ?? "Unknown device"}</p>
      {#if reference.mode === "live"}
        <p role="status">{!reference.source.referenceId ? "Live read access will be authorized when you send. This draft grants no access." : access === "checking" ? "Loading live access status…" : access === "revoked" ? "Live access revoked. The captured excerpt remains below." : access === "expired" ? "Live access expired. The captured excerpt remains below." : access === "pending" ? "Live access is pending a successfully submitted message." : access === "unavailable" ? "Live access is unavailable. The captured excerpt remains below." : "Live read access is available. The excerpt below is the captured snapshot, not current history."}</p>
        {#if reference.source.referenceId && access !== "revoked" && access !== "expired"}<button class="btn sm" type="button" disabled={revoking} onclick={revoke}>{revoking ? "Revoking…" : "Revoke live access"}</button>{/if}
      {:else}<p class="muted">Captured excerpt only—not current thread history.</p>{/if}
    {/if}
    {#each Object.entries(reference.source) as [key, value]}<div class="origin"><span class="muted">{key}</span> <code>{value}</code></div>{/each}
    {#if reference.comment}<p>{reference.comment}</p>{/if}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre tabindex="0">{reference.text || "Live reference: contents have not been captured."}</pre>
    {#if reference.source.url || reference.source.threadId}<button class="btn sm" type="button" onclick={navigate}>Open source</button>{/if}
    {#if error}<p role="alert">{error}</p>{/if}
</dialog>
<style>
  .context-details { width: min(720px, calc(100vw - 40px)); max-height: 85vh; overflow: auto; padding: 18px; background: var(--panel); color: var(--text); border: 1px solid var(--border); border-radius: 12px; }
  .context-details::backdrop { background: #0006; }
  header { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
  pre { white-space: pre-wrap; overflow-wrap: anywhere; max-height: 50vh; overflow: auto; font-size: var(--fs-sm); }
  .origin { overflow-wrap: anywhere; font-size: var(--fs-sm); }
</style>
