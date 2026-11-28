<script lang="ts">
  import { store, THIS_DEVICE, type ChatHost, type MachineProject } from "$lib/store.svelte";
  import { groupProjects } from "$lib/project-identity";
  import { dismissOnOutsideClick, workspaceDialog } from "$lib/workspace-dialog";
  import ProjectBadge from "./ProjectBadge.svelte";
  import Icon from "./Icon.svelte";
  let { onclose, change = false }: { onclose: () => void; change?: boolean } = $props();
  let dialog = $state<HTMLDialogElement | null>(null);
  let input = $state<HTMLInputElement | null>(null);
  let query = $state("");
  let highlight = $state(0);
  let busy = $state(false);
  let error = $state("");
  const modifier = typeof navigator !== "undefined" && /Mac/i.test(navigator.platform) ? "⌘" : "Ctrl+";
  const machineLabel = (id: string) => store.machine(id)?.machine.transport.kind === "local" ? "Local" : store.machineLabel(id);
  const draft = $derived(change ? store.pendingChat : null);
  /** Re-choosing the draft's current project (or No project again) keeps its machine; any other
   *  choice starts on this device, else the first usable machine by name (`store.chatHosts`). */
  function kept(members: readonly MachineProject[] | null): ChatHost | null {
    if (!draft) return null;
    const same = members ? members.some(member => member.machineId === draft.machineId && member.project.id === draft.projectId) : draft.projectId === null;
    const host = { machineId: draft.machineId, projectId: draft.projectId };
    return same && store.chatHostUsable(host) ? host : null;
  }
  const scratchMachine = $derived(kept(null)?.machineId ?? store.defaultChatHost(null)?.machineId ?? THIS_DEVICE);
  /** Project rows are logical repositories; `members` is null only for No project. */
  type Row = { key: string; name: string; detail: string; members: MachineProject[] | null; target: ChatHost | null; status: string };
  const noProject = $derived<Row>({ key: "none", name: "No project", detail: "Temporary workspace", members: null, target: null, status: store.isConnected(scratchMachine) ? "" : "Offline" });
  const rows = $derived([
    noProject,
    ...groupProjects(store.projects).map((group): Row => {
      const first = group.members[0]!;
      const target = kept(group.members) ?? store.defaultChatHost({ machineId: first.machineId, projectId: first.project.id });
      const status = target ? "" : group.members.some(member => store.isConnected(member.machineId)) ? "Cloning" : "Offline";
      return { key: group.key, name: first.project.name, detail: first.project.repository?.key || first.project.path, members: group.members, target, status };
    }),
  ].filter(row => `${row.name} ${row.detail}`.toLowerCase().includes(query.trim().toLowerCase())));
  const projects = $derived(rows.filter(row => row.members));
  $effect(() => { query; highlight = 0; });
  $effect(() => { if (dialog && !dialog.open) { dialog.showModal(); input?.focus(); } });
  $effect(() => { dialog?.querySelector(`[data-index="${highlight}"]`)?.scrollIntoView({ block: "nearest" }); });
  async function choose(row: Row | undefined) {
    if (!row || busy) return;
    if (row.status === "Offline") {
      error = row.members ? `${row.name} is only on offline machines. Connect one before choosing it.` : `${machineLabel(scratchMachine)} is offline. Connect it before starting a thread.`;
      return;
    }
    if (row.status === "Cloning") { error = `${row.name} is still cloning. Wait for the clone to finish before choosing it.`; return; }
    const machineId = row.target?.machineId ?? scratchMachine, projectId = row.target?.projectId ?? null;
    busy = true;
    error = "";
    try {
      if (await (change ? store.chooseChatProject(machineId, projectId) : store.beginChat(machineId, projectId))) onclose();
      else error = "Could not open this draft. Check the machine connection and try again.";
    } catch (err) { error = err instanceof Error ? err.message : String(err); }
    finally { busy = false; }
  }
  function keydown(event: KeyboardEvent) {
    if (event.isComposing) return;
    const mod = event.metaKey || event.ctrlKey;
    if (mod && event.altKey && (event.code === "KeyN" || event.key.toLowerCase() === "n")) {
      event.preventDefault(); event.stopPropagation();
      void choose(noProject);
    } else if (mod && /^[1-9]$/.test(event.key)) {
      event.preventDefault(); event.stopPropagation(); void choose(projects[Number(event.key) - 1]);
    } else if (["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) {
      event.preventDefault();
      highlight = event.key === "Home" ? 0 : event.key === "End" ? Math.max(0, rows.length - 1) : (highlight + (event.key === "ArrowDown" ? 1 : -1) + rows.length) % Math.max(1, rows.length);
    } else if (event.key === "Enter" && event.target === input) {
      event.preventDefault(); event.stopPropagation(); void choose(rows[highlight]);
    } else if (event.key === "Backspace" && event.target === input && !query) {
      event.preventDefault(); onclose();
    }
  }
</script>

<dialog bind:this={dialog} use:workspaceDialog use:dismissOnOutsideClick={onclose} class="project-palette workspace-dialog" aria-label="Choose a project" onkeydown={keydown} oncancel={(event) => { event.preventDefault(); onclose(); }}>
  <div class="search"><Icon name="search" size={18} /><input bind:this={input} bind:value={query} placeholder="Search projects…" aria-label="Search projects" role="combobox" aria-expanded="true" aria-controls="new-thread-projects" aria-activedescendant={rows.length ? `new-thread-project-${highlight}` : undefined} autocomplete="off" /><button class="btn ghost sm" type="button" aria-label="Close project picker" onclick={onclose}>Esc</button></div>
  <div class="rows" id="new-thread-projects" role="listbox" aria-label="Projects">
    {#each rows as row, index (row.key)}
      {@const shortcut = row.members ? projects.indexOf(row) + 1 : null}
      {@const badge = row.members?.find(member => member.machineId === row.target?.machineId && member.project.id === row.target?.projectId) ?? row.members?.[0]}
      <button id={`new-thread-project-${index}`} data-index={index} class="row" class:highlighted={highlight === index} type="button" role="option" aria-selected={highlight === index} disabled={busy || !!row.status} onpointermove={() => highlight = index} onclick={() => void choose(row)}>
        <ProjectBadge project={badge?.project ?? null} machineId={badge?.machineId ?? scratchMachine} fallbackId={null} size="chip" />
        <span class="identity"><span>{row.name}</span><small>{row.detail}{row.status ? ` · ${row.status}` : ""}</small></span>
        {#if shortcut && shortcut <= 9}<kbd>{modifier}{shortcut}</kbd>{:else if !row.members}<kbd>⌥{modifier}N</kbd>{/if}
      </button>
    {/each}
    {#if !rows.length}<p class="muted">No matching projects.</p>{/if}
  </div>
  {#if error}<p class="error" role="status">{error}</p>{/if}
  <footer><span>↑ ↓ Navigate</span><span>↵ Select</span><span>Backspace Back</span></footer>
</dialog>

<style>
  .project-palette { width: min(580px, calc(100vw - 32px)); padding: 0; color: var(--text); }
  .search { display: flex; align-items: center; gap: 12px; padding: 14px 16px; border-bottom: 1px solid var(--border); color: var(--muted); }
  input { flex: 1; min-width: 0; border: 0; outline: 0; background: transparent; color: var(--text); font: inherit; }
  .rows { max-height: min(440px, 60vh); overflow: auto; padding: 7px; }
  .row { display: flex; align-items: center; gap: 12px; width: 100%; border: 0; border-radius: 6px; padding: 10px; background: transparent; color: var(--text); text-align: left; }
  .row.highlighted { background: var(--panel-hover); }
  .row:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .row:disabled { opacity: .5; }
  .identity { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 3px; }
  .identity small { color: var(--muted); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  kbd, footer { font-size: var(--fs-xs); color: var(--muted); }
  footer { display: flex; flex-wrap: wrap; gap: 18px; padding: 10px 16px; border-top: 1px solid var(--border); }
  .error { padding: 0 16px; color: var(--bad); }
</style>
