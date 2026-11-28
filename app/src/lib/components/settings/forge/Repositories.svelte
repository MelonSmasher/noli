<script lang="ts">
  import { untrack } from "svelte";
  import { clientCall } from "$lib/api";
  import { forgeAccessLinks, readProjectConnections } from "$lib/forge-connections";
  import { forgeSetup } from "$lib/forge-setup.svelte";
  import { settingsScope as scope } from "$lib/settings-scope.svelte";
  import { store } from "$lib/store.svelte";
  import { styledSelect } from "$lib/styled-select";
  import type { ForgeProjectConnection } from "@melonsmasher/noli-contracts";
  import Icon from "../../Icon.svelte";
  import SettingsSection from "../SettingsSection.svelte";
  import SettingsEmpty from "../SettingsEmpty.svelte";
  import SettingsLoading from "../SettingsLoading.svelte";
  import SettingsNotice from "../SettingsNotice.svelte";
  import StatusChip from "../StatusChip.svelte";

  type Row = { machineId: string; connection: ForgeProjectConnection };
  let rows = $state<Row[]>([]);
  let errors = $state<Record<string, string>>({});
  let loading = $state(false);
  let switching = $state("");
  let generation = 0;
  const source = $derived(JSON.stringify([scope.target, scope.connectedIds.map(id => [id, store.servers[id]?.generation, store.servers[id]?.info?.server_id, store.servers[id]?.projects, store.servers[id]?.info?.forges])]));
  const visible = $derived(rows.filter(row => row.connection.status.state !== "no_remote"));
  const noRemote = $derived(rows.length - visible.length);
  async function load(refresh: boolean) {
    const epoch = ++generation; const stamp = source; const ids = [...scope.connectedIds];
    const servers = ids.map(id => store.servers[id]);
    const current = () => epoch === generation && stamp === source && ids.every((id, index) => store.isConnected(id) && store.servers[id] === servers[index]);
    loading = true;
    const results = await Promise.all(ids.map(async machineId => {
      try { return { machineId, connections: await readProjectConnections(machineId, refresh), error: "" }; }
      catch (cause) { return { machineId, connections: [], error: cause instanceof Error ? cause.message : "Couldn't read projects." }; }
    }));
    if (!current()) return;
    rows = results.flatMap(result => result.connections.map(connection => ({ machineId: result.machineId, connection })));
    errors = Object.fromEntries(results.filter(result => result.error).map(result => [result.machineId, result.error]));
    loading = false;
  }
  $effect(() => {
    source;
    untrack(() => { rows = []; errors = {}; switching = ""; void load(false); });
    return () => { generation++; };
  });
  async function switchAccount(row: Row, account: string) {
    if (switching || row.connection.status.state !== "connected") return;
    const stamp = source; const epoch = generation; const server = store.servers[row.machineId];
    const current = () => stamp === source && epoch === generation && store.servers[row.machineId] === server && store.isConnected(row.machineId);
    switching = row.connection.project_id;
    try {
      await clientCall(row.machineId, { command: "forge", request: { op: "bind_repository", repository: row.connection.status.repository, account } });
      if (current()) await load(false);
    } catch (cause) { if (current()) errors = { ...errors, [row.machineId]: cause instanceof Error ? cause.message : "Couldn't change the account." }; }
    finally { if (stamp === source) switching = ""; }
  }
</script>

<SettingsSection id="forge-repositories" title="Repositories" description="Noli connects projects automatically from their Git remotes.">
  {#snippet headerAction()}<button class="btn ghost sm" disabled={loading || !scope.connectedIds.length} onclick={() => load(true)}><Icon name="refresh" size={14} />{loading ? "Refreshing…" : "Refresh"}</button>{/snippet}
  {#each Object.entries(errors) as [id, error] (id)}<SettingsNotice tone="bad">{store.machineLabel(id)}: {error} <button class="btn ghost sm" onclick={() => load(true)}>Retry</button></SettingsNotice>{/each}
  {#if !visible.length}{#if loading}<SettingsLoading label="Finding your repositories…" />{:else}<SettingsEmpty icon="folder-git" title={scope.connectedIds.length ? "Projects with a Git remote will appear here automatically." : "Connect a selected machine to see its repositories."} />{/if}{/if}
  {#each visible as row (`${row.machineId}/${row.connection.project_id}`)}
    {@const project = store.servers[row.machineId]?.projects[row.connection.project_id]}
    {@const status = row.connection.status}
    {@const origin = store.servers[row.machineId]?.info?.forges.find(value => value.origin.id === row.connection.origin)}
    {@const accounts = origin?.accounts.filter(account => account.state === "ready") ?? []}
    <div class="repository"><div class="project"><Icon name="folder-git" size={20} /><div><strong>{project?.name ?? row.connection.path ?? "Project"}</strong><small>{[row.connection.host, row.connection.path].filter(Boolean).join("/")}{#if scope.fleet}<span>{` · ${store.machineLabel(row.machineId)}`}</span>{/if}</small></div></div><div class="connection-status">
      {#if status.state === "connected"}<StatusChip tone="ok" label={`Connected as ${accounts.find(account => account.id === status.account)?.login ?? "your account"}`} />{#if accounts.length > 1}<select class="select" use:styledSelect value={status.account} disabled={!!switching || loading} aria-label={`Account for ${project?.name ?? "repository"}`} onchange={event => switchAccount(row, event.currentTarget.value)}>{#each accounts as account (account.id)}<option value={account.id}>{account.login}</option>{/each}</select>{/if}
      {:else if status.state === "needs_account"}<StatusChip tone="warn" label="Needs an account" /><button class="btn sm" onclick={() => forgeSetup.open({ host: origin?.origin.web_base ?? row.connection.origin ?? row.connection.host, provider: origin?.origin.provider, machineId: row.machineId })}>Add account</button>
      {:else if status.state === "unknown_host"}<StatusChip tone="warn" label="Host not connected" /><button class="btn sm" onclick={() => forgeSetup.open({ host: row.connection.host, machineId: row.machineId })}>Connect {row.connection.host}</button>
      {:else if status.state === "unavailable"}{@const access = forgeAccessLinks(status.message, origin?.origin.web_base)}<span class="unavailable">Can't open · {access.text}</span>{#each access.links as link (link.url)}<button class="btn sm" onclick={() => void store.openLink(link.url)}>{link.label}</button>{/each}<button class="btn ghost sm" disabled={loading} onclick={() => load(true)}>Retry</button>{/if}
    </div></div>
  {/each}
  {#if noRemote}<details class="without-remote"><summary>{noRemote} {noRemote === 1 ? "project has" : "projects have"} no Git remote</summary><p>Noli leaves these projects unconnected.</p>{#each rows.filter(row => row.connection.status.state === "no_remote") as row (`${row.machineId}/${row.connection.project_id}`)}<p>{store.servers[row.machineId]?.projects[row.connection.project_id]?.name ?? "Project"}{#if scope.fleet} · {store.machineLabel(row.machineId)}{/if}</p>{/each}</details>{/if}
</SettingsSection>

<style>
  .repository { display: flex; align-items: center; gap: 18px; justify-content: space-between; padding: 12px 16px; } .project { display: flex; align-items: center; gap: 12px; min-width: 0; } .project div { min-width: 0; } strong { font-size: var(--fs-md); font-weight: 500; display: block; overflow-wrap: anywhere; } small { display: block; color: var(--muted); font-size: var(--fs-xs); margin-top: 4px; overflow-wrap: anywhere; } .connection-status { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; justify-content: flex-end; font-size: var(--fs-xs); color: var(--muted); } .select { max-width: 180px; } .unavailable { max-width: 260px; overflow-wrap: anywhere; } .without-remote { padding: 10px 16px; color: var(--muted); font-size: var(--fs-sm); } summary { cursor: pointer; font-size: var(--fs-xs); } .without-remote p { margin: 8px 0; font-size: var(--fs-xs); } button:focus-visible, summary:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; } @media (max-width: 600px) { .repository { align-items: flex-start; flex-direction: column; gap: 10px; } .connection-status { justify-content: flex-start; padding-left: 32px; } }
</style>
