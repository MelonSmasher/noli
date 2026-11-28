<script lang="ts">
  import { styledSelect } from "$lib/styled-select";
  import { onDestroy, untrack } from "svelte";
  import type { NativeSettingsController } from "$lib/native-settings.svelte";
  import type { NativeSyncStatus, MeshStatus } from "@melonsmasher/noli-contracts";
  import { meshStatus } from "$lib/api";
  import { store } from "$lib/store.svelte";
  let { controller }: { controller: NativeSettingsController } = $props();
  let status = $state<NativeSyncStatus | null>(null);
  let paired = $state<MeshStatus | null>(null);
  let group = $state("");
  let peer = $state("");
  let busy = $state(false);
  let error = $state("");
  let generation = 0;
  let alive = true;
  onDestroy(() => { alive = false; ++generation; });
  function target() {
    const owner = controller, machine = controller.machineId, profile = controller.profile, token = generation;
    return { owner, local, current: () => alive && owner === controller && machine === controller.machineId && profile === controller.profile && token === generation };
  }
  const local = $derived((store.machine(controller.machineId)?.machine.transport.kind ?? (controller.machineId === "local" ? "local" : "")) === "local");
  $effect(() => {
    controller; controller.machineId; controller.profile;
    untrack(() => { ++generation; status = null; paired = null; group = ""; peer = ""; busy = false; error = ""; void refresh(); });
  });
  async function refresh() {
    if (busy) return;
    const scope = target();
    busy = true; error = "";
    try {
      const response = await scope.owner.request({ action: "sync_status" });
      if (!scope.current()) return;
      if (response.kind !== "sync") throw new Error("Unexpected settings-sync status.");
      status = response.data;
      group = status.group_id ?? "";
      if (scope.local) {
        const next = await meshStatus();
        if (scope.current()) paired = next;
      }
    } catch (cause) { if (scope.current()) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (scope.current()) busy = false; }
  }
  async function authorize() {
    if (!local || busy || !peer || !group.trim() || !window.confirm("Share global settings with this server? It must also authorize this machine.")) return;
    await change({ action: "sync_authorize", instance_id: peer, group_id: group.trim(), confirmed: true });
  }
  async function revoke(id: string) {
    if (busy) return;
    if (window.confirm("Stop sharing settings with this server? Current settings stay.")) await change({ action: "sync_revoke", instance_id: id });
  }
  async function change(request: Parameters<NativeSettingsController["request"]>[0]) {
    if (busy) return;
    const scope = target();
    busy = true; error = "";
    try {
      const response = await scope.owner.request(request);
      if (!scope.current()) return;
      if (response.kind !== "sync") throw new Error("Unexpected authorization result.");
      status = response.data; group = status.group_id ?? "";
    } catch (cause) { if (scope.current()) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (scope.current()) busy = false; }
  }
</script>
<details class="sync"><summary>Global synchronization</summary>
  <p>Both machines must authorize each other in the same group.</p>
  <button class="btn ghost sm" disabled={busy} onclick={refresh}>Refresh synchronization status</button>
  {#if status}
    <p>{status.group_id ? `Settings group: ${status.group_id}` : "This machine has not joined a settings-sync group."}</p>
    {#each status.peers as item (item.instance_id)}<div class="peer"><div><strong>{item.name}</strong><small>{item.status}{item.error ? ` · ${item.error}` : ""}</small><code>{item.instance_id}</code></div>{#if item.authorized}<button class="btn ghost sm" disabled={busy} onclick={() => revoke(item.instance_id)}>Revoke</button>{/if}</div>{/each}
    {#if status.pending_profiles?.length}<p role="status">Some settings are for older Oh My Pi environments and aren't applied.</p>{/if}
    {#each Object.entries(status.application_errors ?? {}) as [key, message]}<p class="error" role="alert">{key}: {message}</p>{/each}
    {#each status.conflicts as conflict}<p role="status">Conflict: {conflict}. Open the setting’s competing values to resolve it.</p>{/each}
  {/if}
  <form onsubmit={(event) => { event.preventDefault(); void authorize(); }}>
    <label>Settings group<input class="input" bind:value={group} disabled={!local || busy || !!status?.group_id} required placeholder="A shared group name" /></label>
    {#if local}<label>Paired server<select use:styledSelect class="select" bind:value={peer} disabled={busy} required><option value="">Choose a paired server</option>{#each paired?.servers ?? [] as item (item.instance_id)}<option value={item.instance_id}>{item.name}</option>{/each}</select></label>
    {:else}<p>Authorize this on that machine.</p>{/if}
    <button class="btn sm" type="submit" disabled={!local || busy || !group.trim() || !peer}>Authorize settings exchange</button>
  </form>
  {#if error}<p class="error" role="alert">{error}</p>{/if}
</details>
<style>
  .sync { margin-top: 24px; padding-top: 16px; border-top: 1px solid var(--border); }
  summary { font-size: var(--fs-sm); font-weight: 600; cursor: pointer; margin-bottom: 12px; }
  p, small, code { color: var(--muted); font-size: var(--fs-xs); line-height: 1.6; overflow-wrap: anywhere; }
  .peer { display: flex; justify-content: space-between; align-items: start; gap: 12px; margin: 16px 0; }
  .peer strong { font-size: var(--fs-xs); }
  .peer small, .peer code { display: block; }
  form { margin-top: 18px; max-width: 480px; }
  label { display: flex; flex-direction: column; gap: 6px; font-size: var(--fs-xs); margin: 12px 0; }
  .error { border-left: 2px solid var(--muted); padding-left: 10px; }
</style>
