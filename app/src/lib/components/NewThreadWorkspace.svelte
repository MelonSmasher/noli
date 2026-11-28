<script lang="ts">
  import { store } from "$lib/store.svelte";
  import type { ProjectBranches, GitBranch, PreferenceScope as RemoteScope, PreferenceChange } from "@melonsmasher/noli-contracts";
  import { preferredBase } from "$lib/remote-branch-preferences";
  import { machineIcon } from "$lib/sources";
  import ChipMenu from "./ChipMenu.svelte";
  import Icon from "./Icon.svelte";
  import PreferenceScope from "./settings/PreferenceScope.svelte";
  import { styledSelect } from "$lib/styled-select";
  let remoteScope = $state<RemoteScope>("this_machine");
  let savingPreference = $state(false);
  let workspaceOpen = $state(false);
  let branchOpen = $state(false);
  let machineOpen = $state(false);
  let workspaceMenu = $state<ChipMenu | null>(null);
  let branchMenu = $state<ChipMenu | null>(null);
  let search = $state("");
  let branches = $state<ProjectBranches | null>(null);
  let error = $state("");
  let loading = $state(false);
  let generation = 0;
  const chat = $derived(store.pendingChat);
  const project = $derived(chat?.projectId ? store.project(chat.machineId, chat.projectId) : null);
  const host = $derived(chat ? store.machine(chat.machineId) : undefined);
  const preferences = $derived(chat ? store.preferences[chat.machineId] : undefined);
  const preferenceReady = $derived(!!chat && store.preferencesCurrent(chat.machineId));
  const remoteEntry = $derived(preferences?.entries.find(entry => entry.key.field === "remote_branch" && entry.key.repository === project?.repository?.key));
  $effect(() => { chat?.machineId; remoteScope = "this_machine"; });
  $effect(() => { if (!preferences?.sync.group_id) remoteScope = "this_machine"; });
  async function changeRemotePreference(change: PreferenceChange, scope: RemoteScope) {
    const target = chat, repository = project?.repository?.key;
    if (!target || !repository || locked || savingPreference || !preferenceReady) return;
    savingPreference = true;
    try { await store.applyPreferences(target.machineId, scope, [{ key: { field: "remote_branch", repository }, change }], "Remember base branch", () => store.pendingChat === target); }
    finally { savingPreference = false; }
  }
  $effect(() => {
    if (!chat) return;
    const settings = store.watchSettings(chat.machineId);
    const preferences = store.watchPreferences(chat.machineId);
    return () => { settings(); preferences(); };
  });
  const locked = $derived(!chat || chat.sending || chat.switching || !!chat.threadId);
  $effect(() => { if (locked) { workspaceOpen = false; branchOpen = false; machineOpen = false; } });
  // Only machines already holding this repository; switching never clones it elsewhere.
  const machines = $derived(chat ? store.chatHosts(project ? { machineId: chat.machineId, projectId: project.id } : null) : []);
  $effect(() => {
    const current = chat;
    const p = project;
    const connected = current && store.isConnected(current.machineId);
    if (current) void store.servers[current.machineId]?.generation;
    const request = ++generation;
    branches = null; error = ""; loading = false;
    if (!current || !p?.is_git || !connected) return;
    loading = true;
    store.listBranches(current.machineId, p.id).then(list => {
      if (generation !== request || store.pendingChat !== current) return;
      branches = list;
      if (!current.base && !current.sending && !current.threadId) current.base = preferredBase(list, p.default_branch, p.repository?.key ? store.settings[current.machineId]?.remote_branch_preferences?.[p.repository.key] : undefined);
    }, err => { if (generation === request) error = err instanceof Error ? err.message : String(err); })
      .finally(() => { if (generation === request) loading = false; });
    return () => { generation++; };
  });
  const matching = $derived(branches?.branches.filter(branch => branch.name.toLowerCase().includes(search.toLowerCase())) ?? []);
  const base = $derived(branches?.branches.find(branch => branch.reference === chat?.base));
  async function chooseBranch(branch: GitBranch) {
    if (!chat || locked) return;
    chat.base = branch.reference;
    branchMenu?.close();
    if (branch.remote && project?.repository?.key && preferenceReady) {
      const target = chat;
      savingPreference = true;
      try { await store.rememberRemoteBranch(chat.machineId, project.repository.key, branch, remoteScope, () => store.pendingChat === target); }
      finally { savingPreference = false; }
    }
  }
  function first(event: KeyboardEvent) {
    if (event.key === "Enter" && !event.isComposing && matching[0]) { event.preventDefault(); void chooseBranch(matching[0]); }
  }
</script>

{#if chat}
  <div class="workspace-subbar conversation-column" aria-label="New thread workspace">
    <div class="workspace-left">
      {#if machines.length > 1}
        <ChipMenu label="Machine" bind:open={machineOpen} disabled={locked}>
          {#snippet trigger()}<Icon name={host ? machineIcon(host.machine, store.servers[chat.machineId]?.info) : "server"} size={13} />{host?.machine.transport.kind === "local" ? "Local" : store.machineLabel(chat.machineId)}{/snippet}
          <div role="listbox" aria-label="Machines">
            {#each machines as machine (`${machine.machineId}/${machine.projectId}`)}
              {@const view = store.machine(machine.machineId)}
              <button class="option" type="button" role="option" aria-selected={chat.machineId === machine.machineId} disabled={!store.chatHostUsable(machine)} onclick={() => { machineOpen = false; void store.chooseChatProject(machine.machineId, machine.projectId); }}><Icon name={view ? machineIcon(view.machine, store.servers[machine.machineId]?.info) : "server"} size={13} />{view?.machine.transport.kind === "local" ? "Local" : store.machineLabel(machine.machineId)}</button>
            {/each}
          </div>
        </ChipMenu>
      {/if}
      {#if project?.is_git}
        <ChipMenu label="Workspace" bind:this={workspaceMenu} bind:open={workspaceOpen} disabled={locked}>
          {#snippet trigger()}<Icon name="branch" size={13} />{chat.worktree ? "New worktree" : "Current checkout"}{/snippet}
          <div role="listbox" aria-label="Workspace">
            <button class="option" type="button" role="option" aria-selected={chat.worktree} onclick={() => { if (!locked) chat.worktree = true; workspaceMenu?.close(); }}>New worktree</button>
            <button class="option" type="button" role="option" aria-selected={!chat.worktree} onclick={() => { if (!locked) chat.worktree = false; workspaceMenu?.close(); }}>Current checkout</button>
          </div>
        </ChipMenu>
      {:else}<span class="workspace-label">{project ? "Current checkout" : "Temporary workspace"}</span>{/if}
    </div>
    {#if project?.is_git && chat.worktree}
      <ChipMenu label="Base branch" bind:this={branchMenu} align="end" bind:open={branchOpen} disabled={locked || savingPreference} width={340}>
        {#snippet trigger()}<Icon name="branch" size={13} />From {base?.name ?? (loading ? "…" : "HEAD")}{/snippet}
        <div class="menu-search"><input bind:value={search} aria-label="Search branches" placeholder="Search branches…" onkeydown={first} /></div>
        <div class="branch-list" role="listbox" aria-label="Base branches">
          {#each matching as branch (branch.reference)}<button class="option" type="button" role="option" aria-selected={chat.base === branch.reference} data-tooltip={branch.reference} onclick={() => void chooseBranch(branch)}><Icon name={branch.remote ? "cloud" : "branch"} size={13} />{branch.name}</button>{/each}
          {#if loading}<p role="status">Loading branches…</p>{:else if error}<p role="alert">{error}</p>{:else if !matching.length}<p>No matching branches. Uses checkout HEAD.</p>{/if}
        </div>
        {#if project.repository?.key}
          <div class="branch-preference">
            <label>Remember remote branch<select use:styledSelect class="select" aria-label="Remember remote branch scope" bind:value={remoteScope} disabled={locked || savingPreference || !preferenceReady}><option value="this_machine">This machine</option><option value="fleet" disabled={!preferences?.sync.group_id}>Fleet</option></select></label>
            <PreferenceScope entry={remoteEntry} scope={remoteScope} label="remote base branch" disabled={locked || savingPreference || !preferenceReady} fleetDisabled={!preferences?.sync.group_id} onchange={(change, scope) => void changeRemotePreference(change, scope)} />
            {#if !preferenceReady}<p role="status">Preferences are not current. You can choose a base branch, but it will not be remembered.</p>{/if}
          </div>
        {/if}
      </ChipMenu>
    {/if}
  </div>
{/if}

<style>
  .workspace-subbar { display: flex; align-items: center; justify-content: space-between; gap: 12px; min-width: 0; }
  .workspace-left { display: flex; align-items: center; gap: 8px; min-width: 0; }
  .workspace-label { font-size: var(--fs-sm); color: var(--muted); }
  .option { display: flex; align-items: center; gap: 8px; width: 100%; padding: 8px; border: 0; border-radius: 4px; color: var(--text-2); background: transparent; text-align: left; }
  .option:hover, .option:focus-visible, .option[aria-selected="true"] { background: var(--panel-hover); color: var(--text); }
  .option:focus-visible { outline: 1px solid var(--accent); }
  .option:disabled { opacity: .5; }
  .menu-search { padding: 5px; }
  input { width: 100%; padding: 6px; border: 1px solid var(--border); background: var(--bg); color: var(--text); border-radius: 4px; }
  .branch-list { max-height: 280px; overflow: auto; }
  p { padding: 8px; font-size: var(--fs-sm); color: var(--muted); }
  .branch-preference { padding: 8px; border-top: 1px solid var(--border); }
  label { display: flex; align-items: center; justify-content: space-between; gap: 8px; font-size: var(--fs-sm); color: var(--muted); }
</style>
