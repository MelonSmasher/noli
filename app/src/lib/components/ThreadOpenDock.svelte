<script lang="ts">
  import { store } from "$lib/store.svelte";
  import type { PendingThreadOpen } from "@melonsmasher/noli-contracts";
  import Icon from "./Icon.svelte";

  let { proposal, machineId, threadId }: { proposal: PendingThreadOpen; machineId: string; threadId: string } = $props();
  const busy = $derived(store.isThreadOpenBusy(machineId, threadId));
  const unavailable = $derived(store.closing || store.openOffline || store.openReadOnly || store.viewingSuperseded);
  const disabled = $derived(busy || unavailable);
</script>

<section class="thread-open-dock" aria-label="Proposed new thread" aria-busy={busy}>
  <header><Icon name="plus" size={15} /><span>Suggested new thread</span></header>
  <h3>{proposal.title}</h3>
  <p class="problem">{proposal.problem}</p>
  <p class="context">Opens here with this thread’s project, model and approval settings.</p>
  <div class="actions">
    <button class="btn primary sm" type="button" {disabled} onclick={() => store.resolveThreadOpen(machineId, threadId, proposal.request_id, true)}><Icon name="plus" size={13} />{busy ? "Working…" : "Open thread"}</button>
    <button class="btn sm" type="button" {disabled} onclick={() => store.resolveThreadOpen(machineId, threadId, proposal.request_id, false)}>Dismiss</button>
  </div>
  {#if unavailable}<p class="unavailable">Reconnect and return to the current conversation to respond.</p>{/if}
</section>

<style>
  .thread-open-dock { margin: 0 14px -22px; padding: 14px 18px 34px; border: 1px solid var(--composer-border); border-bottom: 0; border-radius: 18px 18px 0 0; background: color-mix(in srgb, var(--composer-bg) 70%, var(--bg)); max-height: min(45vh, 360px); overflow-y: auto; }
  header { display: flex; align-items: center; gap: 7px; color: var(--muted); font-size: var(--fs-sm); }
  h3 { margin: 10px 0 6px; font-size: var(--fs-md); overflow-wrap: anywhere; }
  .problem { margin: 0; white-space: pre-wrap; overflow-wrap: anywhere; max-height: 160px; overflow-y: auto; }
  .context, .unavailable { margin: 10px 0; color: var(--muted); font-size: var(--fs-sm); line-height: 1.5; }
  .actions { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 12px; }
</style>
