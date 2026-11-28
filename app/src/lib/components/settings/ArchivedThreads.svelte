<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { key, store } from "$lib/store.svelte";
  import { clientCall, observeStreams } from "$lib/api";
  import type { ThreadSummary } from "@melonsmasher/noli-contracts";
  import { settingsScope as scope } from "$lib/settings-scope.svelte";
  import { relativeTime } from "$lib/format";
  import { SETTLE_REASON_LABEL, primaryChange, changeNoun } from "$lib/sources";
  import ProjectBadge from "../ProjectBadge.svelte";
  import Icon from "../Icon.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import SettingsEmpty from "./SettingsEmpty.svelte";
  import SettingsLoading from "./SettingsLoading.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";

  type ArchiveList = { threads: ThreadSummary[]; before: string | null; loading: boolean; error: string; removed: Set<string> };
  let lists = $state<Record<string, ArchiveList>>({});
  let active = $state<string[]>([]);
  let busy = $state<Record<string, boolean>>({});
  const rows = $derived(scope.connectedIds.flatMap(machineId => (lists[machineId]?.threads ?? []).map(thread => ({ machineId, thread, key: key(machineId, thread.id) }))).sort((a, b) => (b.thread.archived_ms ?? 0) - (a.thread.archived_ms ?? 0) || a.key.localeCompare(b.key)));
  const loading = $derived(scope.connectedIds.some(id => lists[id]?.loading));

  $effect(() => {
    const ids = scope.connectedIds;
    scope.target;
    untrack(() => {
      for (const id of active) if (!ids.includes(id)) delete lists[id];
      for (const id of ids) if (!lists[id]) {
        lists[id] = { threads: [], before: null, loading: false, error: "", removed: new Set() };
        void load(id);
      }
      active = [...ids];
    });
  });

  async function load(machineId: string, more = false) {
    const list = lists[machineId];
    if (!list || list.loading || !store.isConnected(machineId) || (more && !list.before)) return;
    list.loading = true;
    list.error = "";
    const before = more ? list.before : null;
    try {
      const page = (await clientCall(machineId, { command: "threads.list_archived", before, limit: 50 })).result;
      if (lists[machineId] !== list || !store.isConnected(machineId)) return;
      const threads = new Map(list.threads.map(thread => [thread.id, thread]));
      for (const thread of page.threads) {
        if (list.removed.has(thread.id)) continue;
        const current = threads.get(thread.id);
        if (!current || current.revision <= thread.revision) threads.set(thread.id, thread);
      }
      list.threads = [...threads.values()];
      list.before = page.before ?? null;
    } catch (error) {
      if (lists[machineId] === list) list.error = error instanceof Error ? error.message : "Archived threads could not be loaded.";
    } finally {
      if (lists[machineId] === list) list.loading = false;
    }
  }

  onMount(() => observeStreams(envelope => {
    const list = lists[envelope.machine_id];
    if (!list || !store.isConnected(envelope.machine_id) || envelope.event.kind !== "items") return;
    for (const entry of envelope.event.items) {
      if (entry.stream !== "shell") continue;
      const item = entry.item;
      if (item.type === "thread_deleted") {
        list.removed.add(item.thread_id);
        list.threads = list.threads.filter(thread => thread.id !== item.thread_id);
      } else if (item.type === "thread") {
        const index = list.threads.findIndex(thread => thread.id === item.thread.id);
        const current = index < 0 ? null : list.threads[index];
        if (current && current.revision > item.thread.revision) continue;
        if (item.thread.state !== "archived") {
          list.removed.add(item.thread.id);
          if (index >= 0) list.threads.splice(index, 1);
        } else {
          list.removed.delete(item.thread.id);
          if (index >= 0) list.threads[index] = item.thread;
          else list.threads.unshift(item.thread);
        }
      }
    }
  }));

  async function open(machineId: string, thread: ThreadSummary) {
    if (!store.isConnected(machineId)) return;
    store.view = "inbox";
    await store.openThread(machineId, thread.id, null, thread);
  }

  /** Restore moves the row to the inbox at once and brings it back here if refused. Delete waits for its confirmation dialog. */
  async function change(machineId: string, threadId: string, action: "restore" | "delete") {
    const identity = key(machineId, threadId);
    const list = lists[machineId];
    if (busy[identity] || !store.isConnected(machineId) || !list) return;
    if (action === "restore") {
      const row = list.threads.find(thread => thread.id === threadId);
      if (!row) return;
      list.removed.add(threadId);
      list.threads = list.threads.filter(thread => thread.id !== threadId);
      const outcome = await store.unarchiveThread(machineId, threadId, row);
      if (outcome !== "ok" && lists[machineId] === list && !list.threads.some(thread => thread.id === threadId)) {
        list.removed.delete(threadId);
        list.threads = [...list.threads, row];
      }
      return;
    }
    busy[identity] = true;
    try {
      const outcome = await store.deleteThread(machineId, threadId, list.threads.find(thread => thread.id === threadId)?.title);
      if (outcome === "ok" && lists[machineId] === list) {
        list.removed.add(threadId);
        list.threads = list.threads.filter(thread => thread.id !== threadId);
      }
    } finally { busy[identity] = false; }
  }
</script>

<SettingsSection id="archived-threads" title="Archived threads" description="History stays readable here. Restoring brings a thread back to the inbox as it was.">
  {#snippet footer()}
    {#each scope.connectedIds as id (id)}
      {#if lists[id]?.before}
        <div class="more">
          <button class="btn ghost sm" type="button" disabled={lists[id].loading} onclick={() => load(id, true)}>
            {#if lists[id].loading}<span class="spinner sm"></span>{/if}Load more{scope.fleet ? ` from ${store.machineLabel(id)}` : ""}
          </button>
        </div>
      {/if}
    {/each}
  {/snippet}
  {#if scope.offlineIds.length}<SettingsNotice>Offline machines skipped: {scope.offlineIds.map(id => store.machineLabel(id)).join(", ")}. No archive actions are queued.</SettingsNotice>{/if}
  {#each scope.connectedIds as id (id)}
    {@const list = lists[id]}
    {#if list?.error}<SettingsNotice tone="bad">{store.machineLabel(id)}: {list.error} <button class="btn ghost sm" type="button" disabled={list.loading} onclick={() => load(id, !!list.before)}>Retry</button></SettingsNotice>{/if}
  {/each}
  {#if !scope.connectedIds.length}
    <SettingsEmpty icon="cloud-off" title="No selected machines are connected" description="Reconnect a machine to see its archived threads." />
  {:else if loading && !rows.length}
    <SettingsLoading label="Loading archived threads…" />
  {:else if !rows.length}
    <SettingsEmpty icon="archive" title={`No archived threads${scope.fleet ? " on connected machines" : ""}`} description="Archived threads stay here, readable, until you restore or delete them." />
  {:else}
    {#each rows as row (row.key)}
      {@const machineId = row.machineId}
      {@const t = row.thread}
      {@const project = t.project_id == null ? undefined : store.servers[machineId]?.projects[t.project_id]}
      {@const linkedChange = primaryChange(t.changes)}
      <SettingsRow labelled={false}>
        {#snippet title()}<span class="thread-title"><ProjectBadge {project} {machineId} fallbackId={t.project_id} /><span class="name">{t.title || "Untitled"}</span></span>{/snippet}
        {#snippet description()}
          {project?.name ?? (t.project_id == null ? "No project" : "Unknown project")}
          {#if scope.fleet}· {store.machineLabel(machineId)}{/if}
          {#if linkedChange}· {changeNoun(linkedChange.forge)} #{linkedChange.number}{/if}
          {#if t.settlement.settled}· Settled{t.settlement.reason ? ` (${SETTLE_REASON_LABEL[t.settlement.reason]})` : ""}{/if}
          · <span data-tooltip={t.archived_ms ? new Date(t.archived_ms).toLocaleString() : undefined}>{t.archived_ms ? `Archived ${relativeTime(t.archived_ms) === "now" ? "just now" : `${relativeTime(t.archived_ms)} ago`}` : "Archived"}</span>
        {/snippet}
        {#snippet control()}
          <button class="btn ghost sm" type="button" disabled={!store.isConnected(machineId)} onclick={() => open(machineId, t)}>Open</button>
          <button class="btn sm" type="button" disabled={busy[row.key] || !store.isConnected(machineId)} onclick={() => change(machineId, t.id, "restore")}>
            <Icon name="restore" size={12} />Restore
          </button>
          <button class="btn ghost sm icon" type="button" data-tooltip="Delete thread" aria-label="Delete {t.title} on {store.machineLabel(machineId)}" disabled={busy[row.key] || !store.isConnected(machineId)} onclick={() => change(machineId, t.id, "delete")}>
            <Icon name="trash" size={13} />
          </button>
        {/snippet}
      </SettingsRow>
    {/each}
  {/if}
</SettingsSection>

<style>
  .thread-title { display: flex; align-items: center; gap: 8px; min-width: 0; }
  .name { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .more { display: flex; justify-content: center; }
</style>
