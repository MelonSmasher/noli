<script lang="ts">
  import { clientCall, readForgeResource } from "$lib/api";
  import { untrack } from "svelte";
  import { store } from "$lib/store.svelte";
  import { freshnessText, isForgeResourceOwner } from "$lib/forge-resources";
  import { resourceIdentifier, resourceLabel } from "@melonsmasher/noli-presentation/forge";
  import type { ForgeResourceHandle, ForgeResourceSnapshot } from "@melonsmasher/noli-contracts";
  import type { ForgeWriteProposal } from "@melonsmasher/noli-contracts";
  import { toasts } from "$lib/toasts.svelte";
  import ForgeReview from "./ForgeReview.svelte";
  let { handle, machineId, threadId, onclose }: { handle: ForgeResourceHandle; machineId: string; threadId: string; onclose: (event?: Event, closingOwnedFocus?: boolean) => void } = $props();
  let snapshot = $state<ForgeResourceSnapshot | null>(null);
  let busy = $state(false);
  let error = $state("");
  let offline = $state(false);
  let generation = 0;
  let dialog: HTMLDialogElement;
  let closingOwnedFocus = false;
  const server = $derived(store.servers[machineId]);
  const publication = $derived(server?.info?.forges);
  const accounts = $derived(publication?.flatMap(connection => connection.accounts));
  const threadOwner = $derived(store.open);
  const authorityStamp = $derived(JSON.stringify([handle, machineId, threadId, store.isConnected(machineId),
    server?.generation, server?.info?.server_id, publication, store.workspaceGit?.target, store.openSummary?.binding_id]));
  const authority = $derived({ server, publication, accounts, threadOwner, stamp: authorityStamp });
  $effect(() => { if (dialog && !dialog.open) dialog.showModal(); });
  $effect.pre(() => {
    void authority;
    const owner = store.open;
    const selected = handle;
    const connected = store.isConnected(machineId);
    untrack(() => { snapshot = null; error = ""; busy = false; offline = false; });
    if (!isForgeResourceOwner(owner, machineId, threadId)) {
      generation++; snapshot = null; error = ""; busy = false;
      onclose();
    } else if (connected && selected.kind !== "review") untrack(() => { void load(false, selected); });
    else if (connected) { generation++; snapshot = null; error = ""; busy = false; }
    else { generation++; snapshot = null; busy = false; error = "Connect the owning machine to read this resource."; }
    return () => { generation++; };
  });
  async function prepareReview(proposal: ForgeWriteProposal) {
    const current = generation;
    const captured = authority;
    if (!isForgeResourceOwner(store.open, machineId, threadId) || !store.isConnected(machineId)) throw new Error("Reconnect the owning thread before requesting approval.");
    const { result } = await clientCall(machineId, { command: "forge.approvals", subject: { kind: "thread", thread_id: threadId }, request: { op: "prepare", proposal } });
    if (current !== generation || captured !== authority || !isForgeResourceOwner(store.open, machineId, threadId) || !store.isConnected(machineId)) return;
    if (result.op !== "approval") throw new Error("The review action was not prepared for approval.");
    toasts.push({ level: "info", message: "Review action is waiting for approval." });
    onclose();
  }
  async function load(cached: boolean, selected = handle) {
    const current = ++generation;
    const captured = authority;
    snapshot = null; error = ""; offline = cached;
    const owner = store.open;
    if (!isForgeResourceOwner(owner, machineId, threadId)) { busy = false; onclose(); return; }
    busy = true;
    try {
      const result = await readForgeResource(machineId, threadId, selected, cached);
      const owner = store.open;
      if (current === generation && captured === authority && store.isConnected(machineId) && isForgeResourceOwner(owner, machineId, threadId)) snapshot = result;
    } catch (cause) { if (current === generation && captured === authority && isForgeResourceOwner(store.open, machineId, threadId)) error = cause instanceof Error ? cause.message : "Could not read this forge resource."; }
    finally { if (current === generation && captured === authority) busy = false; }
  }
  const content = $derived.by(() => {
    const resource = snapshot?.resource.data;
    if (!resource) return { title: `${resourceLabel(handle)} ${resourceIdentifier(handle)}`, body: "" };
    switch (resource.kind) {
      case "repository": return { title: resource.data.path, body: resource.data.description ?? "" };
      case "issue": case "review": return { title: resource.data.title, body: resource.data.body ?? "" };
      case "comment": return { title: `Comment by ${resource.data.author.login}`, body: resource.data.body };
      case "review_thread": return { title: "Review thread", body: "" };
      case "pipeline": return { title: resource.data.name ?? resource.data.git_ref, body: "" };
      case "job": return { title: resource.data.name, body: "" };
      case "release": return { title: resource.data.name ?? resource.data.tag_name, body: resource.data.body ?? "" };
      case "tag": return { title: resource.data.name, body: "" };
      case "milestone": return { title: resource.data.title, body: resource.data.description };
      case "label": return { title: resource.data.name, body: resource.data.description ?? "" };
      case "project_item": return { title: resource.data.extension.provider === "github" ? resource.data.extension.data.draft_title ?? "Project item" : "Board item", body: "" };
    }
  });
  async function openSource() {
    const token = generation, captured = authority;
    try { await store.openLink(snapshot?.resource.handle.web_url ?? handle.web_url); }
    catch (cause) { if (token === generation && captured === authority) error = cause instanceof Error ? cause.message : "Could not open the web destination."; }
  }
</script>

<dialog bind:this={dialog} class="resource-details" aria-label={content.title}
  onbeforetoggle={(event) => { if (event.newState === "closed") closingOwnedFocus = dialog.contains(document.activeElement); }}
  onclose={(event) => onclose(event, closingOwnedFocus)}>
  <header><strong>{content.title}</strong><button class="btn sm" type="button" onclick={() => dialog.close()}>Close</button></header>
  <div class="actions">
    {#if handle.kind !== "review"}<button class="btn sm" type="button" disabled={busy} onclick={() => load(false)}>Refresh</button>{/if}
    <button class="btn sm" type="button" disabled={busy} aria-pressed={offline} onclick={() => handle.kind === "review" ? offline = !offline : load(true)}>Cached</button>
    <button class="btn sm" type="button" onclick={openSource}>Open source</button>
  </div>
  {#if busy}<p role="status">{offline ? "Loading cached data…" : "Loading…"}</p>{/if}
  {#if error}<p role="alert">{error}</p>{/if}
  {#if handle.kind === "review"}
    {#key authority}<ForgeReview {handle} {machineId} {threadId} {offline} onprepare={prepareReview} onprepared={() => onclose()} />{/key}
  {:else if snapshot}
    <p class="muted" role="status">{freshnessText(snapshot)}</p>
    {#if content.body}<pre class="body">{content.body}</pre>{/if}
  {/if}
</dialog>

<style>
  .resource-details { width: min(640px, calc(100vw - 40px)); max-height: 85vh; overflow: auto; padding: 16px; background: var(--panel); color: var(--text); border: 1px solid var(--border); border-radius: var(--radius-lg); }
  .resource-details::backdrop { background: #0006; }
  header, .actions { display: flex; align-items: center; gap: 8px; }
  header { justify-content: space-between; }
  header strong { overflow-wrap: anywhere; }
  .actions { flex-wrap: wrap; margin-top: 12px; }
  p { font-size: var(--fs-sm); overflow-wrap: anywhere; }
  pre { white-space: pre-wrap; overflow-wrap: anywhere; max-height: 45vh; overflow: auto; font-size: var(--fs-sm); }
  .body { font-family: var(--font); }
</style>
