<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import type { FileChangeKind, FileDiff, ForgeMutationCursor, ForgeMutationRecord, ForgeResourceHandle } from "@melonsmasher/noli-contracts";
  import { clientCall } from "$lib/api";
  import { store } from "$lib/store.svelte";
  import { toasts } from "$lib/toasts.svelte";
  import { clockTime } from "$lib/format";
  import DiffView from "./DiffView.svelte";
  import Icon from "./Icon.svelte";
  import ForgeOperations from "./ForgeOperations.svelte";
  import type { ForgeResourceSelection } from "$lib/forge-resources";
  import { resourceIdentifier, resourceLabel } from "@melonsmasher/noli-presentation/forge";
  import ForgeResourceDetails from "./ForgeResourceDetails.svelte";
  import ForgeCiExplorer from "./ForgeCiExplorer.svelte";
  import CreateReviewDialog from "./CreateReviewDialog.svelte";
  import { changeFor, changesNavigation } from "$lib/changes-navigation.svelte";
  import { buildChangeTree, type ChangeTreeNode } from "@melonsmasher/noli-presentation/changes";
  import { editors } from "$lib/editors.svelte";
  import Skeleton from "./loading/Skeleton.svelte";
  import StateMessage from "./loading/StateMessage.svelte";

  let { onclose, oninsert }: { onclose: () => void; oninsert: () => void } = $props();
  const filesId = $props.id();
  let page = $state<HTMLElement | null>(null);
  // A request this view never got to honour must not select a file the next time it opens.
  onMount(() => { page?.focus({ preventScroll: true }); return () => { changesNavigation.path = null; }; });
  const open = $derived(store.open);
  // The existing workspace stream owns the list and refreshes the selected diff.
  const changes = $derived(open?.workspace?.changes ?? null);
  let selectedPath = $state<string | null>(null);
  let diff = $state<FileDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let retry = $state(0);
  let request = 0;
  let query = $state("");
  let filesOpen = $state(true);
  let searchInput = $state<HTMLInputElement | null>(null);
  let committing = $state(false);
  let createReviewOpen = $state(false);
  let preparingReview = $state(false);
  const filtered = $derived.by(() => {
    const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    return (changes ?? []).filter(file => words.every(word => file.path.toLowerCase().includes(word)));
  });
  const allTree = $derived(buildChangeTree(changes ?? []));
  const tree = $derived(query.trim() ? buildChangeTree(filtered) : allTree);
  let collapsed = $state<Set<string>>(new Set());
  let filesList = $state<HTMLDivElement | null>(null);
  const fileOrder = $derived.by(() => {
    const paths: string[] = [];
    function visit(nodes: typeof tree) { for (const node of nodes) { if (node.type === "file") paths.push(node.path); else visit(node.children); } }
    visit(allTree);
    return paths;
  });
  // A requested or next/previous file must remain reachable even after its parent was collapsed.
  $effect(() => {
    const path = selectedPath;
    if (!path) return;
    untrack(() => {
      const next = new Set(collapsed);
      for (let end = path.lastIndexOf("/"); end >= 0; end = path.lastIndexOf("/", end - 1)) {
        next.delete(path.slice(0, end));
        if (end === 0) break;
      }
      if (next.size !== collapsed.size) collapsed = next;
    });
  });
  const selectedIndex = $derived(selectedPath ? fileOrder.indexOf(selectedPath) : -1);
  const selectedName = $derived(selectedPath?.split("/").pop() ?? "");
  const selectedDirectory = $derived(selectedPath?.slice(0, -selectedName.length) ?? "");
  const preferredEditor = $derived(open ? editors.available(open.machineId !== "local", store.servers[open.machineId]?.info?.terminal_editors)[0] : undefined);
  const selected = $derived(changes?.find(file => file.path === selectedPath) ?? null);
  const totals = $derived((changes ?? []).reduce((sum, file) => ({ add: sum.add + file.additions, del: sum.del + file.deletions }), { add: 0, del: 0 }));
  const canCommit = $derived(!!open && (store.workspaceGit?.is_git ?? !!store.openSummary?.git) && !store.gitBusy && !store.openReadOnly && !store.viewingSuperseded && store.isConnected(open.machineId) && !!changes?.length && !["running", "waiting", "starting", "needs_input", "settling"].includes(open.snapshot.thread.activity));
  const KIND_GLYPH: Record<FileChangeKind, string> = { added: "A", modified: "M", deleted: "D", renamed: "R", untracked: "?" };

  const forgeMachine = $derived(open?.machineId ?? null);
  const forgeThread = $derived(open?.id ?? null);
  const forgeConnected = $derived(!!forgeMachine && store.isConnected(forgeMachine));
  const forgeOwner = $derived(`${forgeMachine ?? ""}:${forgeThread ?? ""}`);
  let forgeExpanded = $state(false);
  let ciExpanded = $state(false);
  let ciMounted = $state(false);
  let forgeMounted = $state(false);
  let headerPanel = $state<HTMLDivElement | null>(null);
  let ciButton = $state<HTMLButtonElement | null>(null);
  let forgeButton = $state<HTMLButtonElement | null>(null);

  async function togglePanel(kind: "ci" | "forge") {
    const expanded = kind === "ci" ? ciExpanded : forgeExpanded;
    ciExpanded = !expanded && kind === "ci";
    forgeExpanded = !expanded && kind === "forge";
    if (ciExpanded) ciMounted = true;
    if (forgeExpanded) forgeMounted = true;
    if (!expanded) { await tick(); headerPanel?.focus(); }
  }
  function closePanel(restoreFocus = true) {
    const trigger = ciExpanded ? ciButton : forgeButton;
    ciExpanded = false;
    forgeExpanded = false;
    if (restoreFocus) trigger?.focus();
  }
  function toggleDirectory(path: string) {
    const next = new Set(collapsed);
    if (next.has(path)) next.delete(path); else next.add(path);
    collapsed = next;
  }
  function filesKeydown(event: KeyboardEvent) {
    if (!["ArrowUp", "ArrowDown"].includes(event.key)) return;
    const buttons = Array.from(filesList?.querySelectorAll<HTMLButtonElement>(".file") ?? []);
    if (!buttons.length) return;
    event.preventDefault();
    const focused = buttons.indexOf(document.activeElement as HTMLButtonElement);
    const current = focused >= 0 ? focused : buttons.findIndex(button => button.dataset.path === selectedPath);
    const next = current < 0 ? 0 : Math.max(0, Math.min(buttons.length - 1, current + (event.key === "ArrowDown" ? 1 : -1)));
    const button = buttons[next];
    if (!button) return;
    selectedPath = button.dataset.path ?? null;
    button.focus();
  }
  function moveFile(offset: number) { selectedPath = fileOrder[selectedIndex + offset] ?? selectedPath; }
  async function openInEditor() {
    if (!open || !selectedPath || !preferredEditor) return;
    await editors.open(preferredEditor, open.machineId, `${open.snapshot.thread.workspace.path.replace(/\/$/, "")}/${selectedPath}`);
  }
  let forgeOperations = $state<ForgeMutationRecord[]>([]);
  let forgeTarget = $state<ForgeResourceHandle | null>(null);
  let forgeResource = $state<ForgeResourceSelection | null>(null);
  let forgeNext = $state<ForgeMutationCursor | null>(null);
  let forgePages = $state<(ForgeMutationCursor | null)[]>([null]);
  let forgePage = $state(0);
  let forgeLoading = $state(false);
  let forgeError = $state<string | null>(null);
  let forgeGeneration = 0;
  let forgeRequest = 0;
  let forgeLastOwner = "";

  $effect(() => {
    const owner = forgeOwner;
    const connected = forgeConnected;
    const expanded = forgeExpanded;
    forgeGeneration++;
    forgeRequest++;
    forgeLoading = false;
    forgeError = null;
    if (owner !== forgeLastOwner) {
      forgeLastOwner = owner;
      forgeOperations = [];
      forgeTarget = null;
      forgeResource = null;
      forgeNext = null;
      forgePages = [null];
      forgePage = 0;
    }
    if (expanded && connected) untrack(() => { void loadForgePage(0); });
    return () => { forgeGeneration++; forgeRequest++; };
  });

  async function loadForgePage(index: number) {
    const machine = forgeMachine;
    const thread = forgeThread;
    if (!machine || !thread || !forgeExpanded || !forgeConnected) return;
    const owner = forgeOwner;
    const generation = forgeGeneration;
    const token = ++forgeRequest;
    const cursor = forgePages[index] ?? null;
    forgeLoading = true;
    forgeError = null;
    try {
      const { result } = await clientCall(machine, { command: "forge.mutations", thread_id: thread, request: { op: "list", target: forgeTarget, cursor } });
      if (generation !== forgeGeneration || token !== forgeRequest || owner !== forgeOwner) return;
      if (result.op !== "list") throw new Error("Forge activity could not be loaded.");
      const known = new Map(forgeOperations.map(operation => [operation.identity.operation_id, operation]));
      forgeOperations = result.data.operations.map(operation => {
        const current = known.get(operation.identity.operation_id);
        return current && current.revision > operation.revision ? current : operation;
      });
      forgeNext = result.data.next ?? null;
      forgePage = index;
      forgePages = [...forgePages.slice(0, index + 1), ...(forgeNext ? [forgeNext] : [])];
    } catch (error) {
      if (generation === forgeGeneration && token === forgeRequest) forgeError = error instanceof Error ? error.message : String(error);
    } finally {
      if (generation === forgeGeneration && token === forgeRequest) forgeLoading = false;
    }
  }

  function filterForgeResource(target: ForgeResourceHandle | null) {
    forgeRequest++;
    forgeTarget = target;
    forgeOperations = [];
    forgeNext = null;
    forgePages = [null];
    forgePage = 0;
    void loadForgePage(0);
  }

  function inspectForgeResource(handle: ForgeResourceHandle) {
    const machineId = forgeMachine;
    const threadId = forgeThread;
    if (machineId && threadId) forgeResource = { handle, machineId, threadId };
  }

  async function reconcileForgeOperation(operationId: string) {
    const machine = forgeMachine;
    const thread = forgeThread;
    if (!machine || !thread || !forgeConnected) throw new Error("Reconnect to check this outcome.");
    const generation = forgeGeneration;
    const owner = forgeOwner;
    const { result } = await clientCall(machine, { command: "forge.mutations", thread_id: thread, request: { op: "reconcile", operation_id: operationId } });
    if (generation !== forgeGeneration || owner !== forgeOwner) return;
    if (result.op !== "operation") throw new Error("The operation outcome could not be checked.");
    forgeOperations = forgeOperations.map(operation => operation.identity.operation_id === operationId && result.data.revision >= operation.revision ? result.data : operation);
  }

  $effect(() => {
    const files = changes;
    // A turn's Open diff asks for its first file once the workspace lists the changes.
    const requested = untrack(() => changesNavigation.path);
    if (requested && files) {
      changesNavigation.path = null;
      const match = changeFor(files, requested);
      if (match) { selectedPath = match.path; return; }
    }
    const path = untrack(() => selectedPath);
    if (!files?.some(file => file.path === path)) selectedPath = files?.[0]?.path ?? null;
  });
  $effect(() => {
    const o = open;
    const workspace = o?.workspace;
    const path = selectedPath;
    retry;
    const token = ++request;
    diff = null;
    diffError = null;
    diffLoading = !!o && !!path;
    if (o && path && workspace?.changes.some(file => file.path === path)) {
      untrack(() => {
        void clientCall(o.machineId, { command: "workspace.diff", thread_id: o.id, path }).then(({ result }) => {
          if (request === token) diff = result;
        }).catch(error => {
          if (request === token) diffError = error instanceof Error ? error.message : String(error);
        }).finally(() => {
          if (request === token) diffLoading = false;
        });
      });
    } else diffLoading = false;
    return () => { request++; };
  });

  async function focusSearch() {
    filesOpen = true;
    await tick();
    searchInput?.focus();
  }
  async function commit() {
    if (committing || !canCommit) return;
    committing = true;
    try {
      if (await store.commitWorkspace()) toasts.push({ level: "info", message: "Local commit created." });
    } finally { committing = false; await store.refreshWorkspaceGit(); }
  }
  async function createReview() {
    const owner = store.open?.key;
    if (!owner || preparingReview || store.gitBusy) return;
    preparingReview = true;
    try {
      await store.refreshWorkspaceGit(true);
      if (store.open?.key !== owner) return;
      if (store.workspaceGit?.branch && store.workspaceGit.has_commits) createReviewOpen = true;
      else toasts.push({ level: "warning", message: store.gitError ?? "Create a commit on an attached branch before preparing a review." });
    } finally { preparingReview = false; }
  }
  function keydown(event: KeyboardEvent) {
    if (event.defaultPrevented || event.isComposing || event.key !== "Escape" || document.querySelector("dialog[open]")) return;
    event.preventDefault();
    if (ciExpanded || forgeExpanded) closePanel();
    else if (event.target === searchInput && query) query = "";
    else onclose();
  }
</script>

<svelte:window onkeydown={keydown} onpointerdown={event => { if ((ciExpanded || forgeExpanded) && !headerPanel?.contains(event.target as Node) && !ciButton?.contains(event.target as Node) && !forgeButton?.contains(event.target as Node)) closePanel(false); }} />

{#snippet fileTree(nodes: ChangeTreeNode<(typeof filtered)[number]>[], depth: number)}
  <ul class="files">
    {#each nodes as node (`${node.type}:${node.path}`)}
      <li>
        {#if node.type === "directory"}
          <button class="folder" type="button" style:padding-left={`${10 + Math.min(depth, 5) * 12}px`} aria-expanded={!!query.trim() || !collapsed.has(node.path)} onclick={() => toggleDirectory(node.path)} data-tooltip={node.path}><span aria-hidden="true">{!query.trim() && collapsed.has(node.path) ? "▸" : "▾"}</span><span class="path mono">{node.name}</span></button>
          {#if query.trim() || !collapsed.has(node.path)}{@render fileTree(node.children, depth + 1)}{/if}
        {:else}
          <button class="file" class:selected={selectedPath === node.path} aria-current={selectedPath === node.path ? "true" : undefined} aria-label={node.path} type="button" style:padding-left={`${10 + Math.min(depth, 5) * 12}px`} onkeydown={filesKeydown} onclick={() => selectedPath = node.path} data-path={node.path} data-tooltip={node.path}><span class="kind {node.file.kind}">{KIND_GLYPH[node.file.kind]}</span><span class="path mono">{node.name}</span><span class="counts">{#if node.file.additions > 0}<span class="add">+{node.file.additions}</span>{/if}{#if node.file.deletions > 0}<span class="del">−{node.file.deletions}</span>{/if}</span></button>
        {/if}
      </li>
    {/each}
  </ul>
{/snippet}

<section id="workspace-changes" class="changes-browser" aria-label="Changes browser" bind:this={page} tabindex="-1">
  <header class="page-head">
    <span class="files-count">{changes ? `${changes.length} ${changes.length === 1 ? "file" : "files"}` : "Changes"}</span>
    {#if changes}<span class="totals"><span class="add">+{totals.add}</span> <span class="del">−{totals.del}</span></span>{/if}
    <span class="spacer"></span>
    {#if forgeThread && forgeMachine}<button class="btn ghost sm" type="button" bind:this={ciButton} aria-expanded={ciExpanded} aria-controls={`${filesId}-ci`} onclick={() => togglePanel("ci")}>CI</button>{/if}
    {#if forgeThread}<button class="btn ghost sm" type="button" bind:this={forgeButton} aria-expanded={forgeExpanded} aria-controls={`${filesId}-forge`} onclick={() => togglePanel("forge")}>Forge activity</button>{/if}
    {#if (store.workspaceGit?.is_git ?? !!store.openSummary?.git) && !store.openReadOnly}
      <button class="btn ghost sm" type="button" disabled={preparingReview || store.gitBusy || !forgeConnected || store.viewingSuperseded} onclick={createReview}>{#if preparingReview}<span class="spinner sm"></span>{/if}{preparingReview ? "Opening review…" : "Create review"}</button>
    {/if}
    {#if (store.workspaceGit?.is_git ?? !!store.openSummary?.git) && changes?.length && !store.openReadOnly}<button class="btn sm commit" type="button" disabled={committing || !canCommit} onclick={commit} data-tooltip="Commit locally without pushing">{#if committing}<span class="spinner sm"></span>{/if}{committing ? "Committing…" : `Commit ${changes.length} ${changes.length === 1 ? "file" : "files"}`}</button>{/if}
    <div class="files-controls" role="group" aria-label="Changed files controls">
      <button class="btn ghost sm icon" type="button" aria-label="Search changed files" data-tooltip="Search changed files" onclick={focusSearch}><Icon name="search" size={16} /></button>
      <button class="btn ghost sm icon" type="button" aria-label={filesOpen ? "Collapse files sidebar" : "Expand files sidebar"} data-tooltip={filesOpen ? "Collapse files sidebar" : "Expand files sidebar"} aria-controls={filesId} aria-expanded={filesOpen} onclick={() => (filesOpen = !filesOpen)}><svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3" aria-hidden="true"><rect x="2" y="2.5" width="12" height="11" rx="2" /><path d="M10 2.5v11" /></svg></button>
    </div>
    <div class="header-panel" bind:this={headerPanel} hidden={!ciExpanded && !forgeExpanded} role="region" aria-label={ciExpanded ? "CI" : "Forge activity"} tabindex="-1">
      <div class="panel-head"><h2>{ciExpanded ? "CI" : "Forge activity"}</h2><button class="btn ghost sm" type="button" onclick={() => closePanel()}>Close</button></div>
      {#if forgeThread && forgeMachine && ciMounted}
        <div id={`${filesId}-ci`} class="forge-ci-body" hidden={!ciExpanded}>
          <ForgeCiExplorer context={{ machineId: forgeMachine, owner: { type: "thread", thread_id: forgeThread }, selection: { sha: store.workspaceGit?.head ?? null, git_ref: store.workspaceGit?.branch ?? null } }} />
        </div>
      {/if}
      {#if forgeThread && forgeMounted}
        <div id={`${filesId}-forge`} class="forge-history-body" hidden={!forgeExpanded} aria-busy={forgeLoading}>
          <div class="forge-history-controls">
            <span role="status">{forgeLoading ? "Loading activity…" : !forgeConnected ? "Offline" : ""}</span>
            {#if forgeTarget}
              <span>{resourceLabel(forgeTarget)} {resourceIdentifier(forgeTarget)}</span>
              <button class="btn ghost sm" type="button" disabled={forgeLoading || !forgeConnected} onclick={() => filterForgeResource(null)}>All activity</button>
            {/if}
            <button class="btn ghost sm" type="button" disabled={forgeLoading || !forgeConnected} onclick={() => loadForgePage(0)}>Refresh</button>
          </div>
          {#if forgeError}<StateMessage failed title="Couldn’t load forge activity" detail={forgeError}>{#snippet actions()}<button class="btn sm" type="button" disabled={!forgeConnected} onclick={() => loadForgePage(forgePage)}>Retry</button>{/snippet}</StateMessage>{/if}
          {#if forgeOperations.length}
            {#key forgeOwner}<ForgeOperations threadId={forgeThread} operations={forgeOperations} onreconcile={reconcileForgeOperation} onresource={inspectForgeResource} onhistory={filterForgeResource} />{/key}
          {:else if !forgeLoading && !forgeError}
            <p>{forgeConnected ? "No forge activity yet." : "Reconnect to load forge activity."}</p>
          {/if}
          {#if forgePage > 0 || forgeNext}
            <nav class="forge-history-controls" aria-label="Forge activity pages">
              <button class="btn ghost sm" type="button" disabled={forgeLoading || !forgeConnected || forgePage === 0} onclick={() => loadForgePage(forgePage - 1)}>Newer</button>
              <span class="spacer"></span>
              <button class="btn ghost sm" type="button" disabled={forgeLoading || !forgeConnected || !forgeNext} onclick={() => loadForgePage(forgePage + 1)}>Older</button>
            </nav>
          {/if}
        </div>
      {/if}
    </div>
  </header>
  <div class="browser-body">
    <aside id={filesId} class="files-sidebar" hidden={!filesOpen} aria-label="Changed files">
      <label class="search"><Icon name="search" size={14} /><input bind:this={searchInput} type="search" bind:value={query} aria-label="Filter changed files" placeholder="Filter files…" /></label>
      {#if open?.workspace}<div class="checked">Checked {clockTime(open.workspace.checked_ms)}</div>{/if}
      <div class="files-scroll" bind:this={filesList} role="group" aria-label="Changed file list">
        {#if changes === null && store.openReadOnly}<p class="list-notice">Workspace changes unavailable.</p>
        {:else if changes === null}<div class="file-skeletons loading-delay" aria-busy="true"><span class="visually-hidden" role="status">Loading workspace files</span>{#each [72, 85, 62, 78, 68] as width}<div class="skeleton-row"><Skeleton width={`${width}%`} height="14px" /><Skeleton width="32px" height="12px" /></div>{/each}</div>
        {:else if !changes.length}<p class="list-notice">No changed files.</p>
        {:else if !filtered.length}<div class="list-notice"><p>No files match “{query}”.</p><button class="btn ghost sm" type="button" onclick={() => query = ""}>Clear search</button></div>
        {:else}{@render fileTree(tree, 0)}{/if}
      </div>
      {#if query.trim()}<div class="filter-count" role="status">{filtered.length} of {changes?.length ?? 0} files</div>{/if}
    </aside>
    <div class="diff-pane" aria-label="Selected file changes" aria-busy={diffLoading}>
      {#if selected}
        <header class="diff-head">
          <span class="kind {selected.kind}">{KIND_GLYPH[selected.kind]}</span>
          <h2 class="diff-path mono" data-tooltip={selected.path}><span class="directory">{selectedDirectory}</span><span class="filename">{selectedName}</span></h2>
          <span class="counts"><span class="add">+{selected.additions}</span><span class="del">−{selected.deletions}</span></span>
          <span class="spacer"></span>
          {#if open}<button class="btn ghost sm editor" type="button" disabled={!preferredEditor || editors.launching} onclick={openInEditor} data-tooltip={preferredEditor ? `Open in ${preferredEditor.name}` : "No supported editor available"}>{editors.launching ? "Opening…" : "Open in editor"}</button>{/if}
          <nav class="file-navigation" aria-label="File navigation"><span>{selectedIndex >= 0 ? selectedIndex + 1 : 0} of {fileOrder.length}</span><button class="btn ghost sm" type="button" aria-label="Previous file" disabled={selectedIndex <= 0} onclick={() => moveFile(-1)}>↑</button><button class="btn ghost sm" type="button" aria-label="Next file" disabled={selectedIndex < 0 || selectedIndex >= fileOrder.length - 1} onclick={() => moveFile(1)}>↓</button></nav>
        </header>
      {/if}
      <div class="diff-scroll">
        {#if changes === null && store.openReadOnly}<StateMessage title="Workspace changes unavailable" detail="Archived threads don’t track workspace changes." />
        {:else if changes === null || diffLoading}<div class="diff-skeletons loading-delay" aria-busy="true"><span class="visually-hidden" role="status">Loading file changes</span><Skeleton width="100%" height="30px" />{#each [62, 78, 45, 70, 55, 82, 64, 42, 73, 58] as width}<div class="skeleton-row"><Skeleton width="26px" height="12px" /><Skeleton width="26px" height="12px" /><Skeleton width={`${width}%`} height="14px" /></div>{/each}</div>
        {:else if !changes.length}<StateMessage title="No uncommitted changes" detail="This workspace is clean." />
        {:else if diffError}<StateMessage failed title={`Couldn’t load changes for ${selectedPath}`} detail={diffError}>{#snippet actions()}<button class="btn sm" type="button" onclick={() => retry++}>Retry</button>{/snippet}</StateMessage>
        {:else if diff}{#key diff}<DiffView {diff} {oninsert} />{/key}
        {:else}<StateMessage title="Select a file" detail="Choose a file to inspect its changes.">{#snippet actions()}<button class="btn ghost sm" type="button" onclick={focusSearch}>Browse files</button>{/snippet}</StateMessage>{/if}
      </div>
    </div>
  </div>
</section>

{#if forgeResource}<ForgeResourceDetails {...forgeResource} onclose={() => forgeResource = null} />{/if}
{#if createReviewOpen}<CreateReviewDialog onclose={() => createReviewOpen = false} onpending={() => { createReviewOpen = false; onclose(); }} />{/if}

<style>
  .page-head .spacer { flex: 1; }
  .changes-browser { display: flex; flex: 1; flex-direction: column; min-width: 0; min-height: 0; background: var(--bg); container-type: inline-size; }
  .page-head { position: relative; display: flex; align-items: center; gap: 10px; min-height: 38px; padding: 4px 12px 4px 16px; border-bottom: 1px solid var(--border); flex-shrink: 0; }
  .files-count { color: var(--text-2); font-size: var(--fs-sm); }
  h2 { margin: 0; font-size: var(--fs-sm); font-weight: 600; }
  .totals, .counts { display: inline-flex; gap: 6px; font: var(--fs-xs)/1.5 var(--font); font-variant-numeric: tabular-nums; flex-shrink: 0; }
  .files-controls { display: flex; align-items: center; gap: 4px; }
  .btn.commit { background: var(--text); border-color: var(--text); color: var(--bg); font-weight: 600; }
  .btn.commit:hover:not(:disabled) { background: var(--text-2); border-color: var(--text-2); }
  .header-panel { position: absolute; top: calc(100% + 4px); right: 12px; z-index: 50; width: min(720px, calc(100% - 24px)); max-height: 70vh; overflow: auto; border: 1px solid var(--border-strong); border-radius: 8px; background: var(--panel-raised); box-shadow: 0 12px 36px var(--bg); }
  .header-panel[hidden], .forge-history-body[hidden], .forge-ci-body[hidden] { display: none; }
  .header-panel:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .panel-head { display: flex; align-items: center; justify-content: space-between; padding: 10px 16px; border-bottom: 1px solid var(--border); }
  .forge-history-body, .forge-ci-body { padding: 12px 16px; }
  .forge-history-body > p { margin: 8px 0; color: var(--muted); font-size: var(--fs-sm); }
  .forge-history-controls { display: flex; align-items: center; justify-content: space-between; gap: 8px; color: var(--muted); font-size: var(--fs-sm); }
  .forge-history-controls .spacer { flex: 1; }
  .browser-body { display: flex; flex: 1; min-width: 0; min-height: 0; }
  .diff-pane { display: flex; flex-direction: column; flex: 1; min-width: 0; min-height: 0; }
  .diff-head { display: flex; align-items: center; gap: 10px; padding: 10px 16px; border-bottom: 1px solid var(--border); background: var(--panel); }
  .diff-path { display: flex; min-width: 0; font-weight: 400; }
  .directory { color: var(--muted); min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .filename { flex-shrink: 0; overflow-wrap: anywhere; }
  .diff-head .spacer { flex: 1; }
  .file-navigation { display: flex; align-items: center; gap: 4px; flex-shrink: 0; color: var(--muted); font-size: var(--fs-xs); font-variant-numeric: tabular-nums; }
  .diff-scroll { flex: 1; min-height: 0; overflow: auto; padding: 0 0 24px; }
  .diff-scroll :global(.diff) { font-size: var(--fs-sm); }
  .files-sidebar { display: flex; flex-direction: column; width: clamp(220px, 30%, 340px); min-width: 0; flex-shrink: 0; border-right: 1px solid var(--border); background: var(--panel); padding-top: 12px; }
  .files-sidebar[hidden] { display: none; }
  .checked { color: var(--muted); font-size: var(--fs-xs); padding: 0 14px 10px; }
  .search { display: flex; align-items: center; gap: 6px; margin: 0 10px 10px; padding: 0 8px; border: 1px solid var(--border); border-radius: 7px; color: var(--muted); background: var(--bg); }
  .search:focus-within { border-color: var(--accent); }
  .search input { width: 100%; min-width: 0; border: 0; outline: 0; padding: 7px 0; background: transparent; font-size: var(--fs-sm); }
  .files-scroll { flex: 1; min-height: 0; overflow-y: auto; }
  .files { list-style: none; margin: 0; padding: 0; }
  .file, .folder { display: flex; align-items: center; gap: 8px; width: 100%; padding: 7px 10px; border: 0; background: transparent; text-align: left; font-size: var(--fs-sm); }
  .folder { color: var(--text-2); }
  .folder:hover { background: var(--panel-hover); }
  .folder:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .file:hover { background: var(--panel-hover); }
  .file.selected { background: var(--accent-soft); }
  .file:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .path { flex: 1; min-width: 0; overflow-wrap: anywhere; text-align: left; }
  .kind { width: 14px; text-align: center; font: 700 var(--fs-xs)/1.5 var(--font); flex-shrink: 0; }
  .kind.added, .kind.untracked, .add { color: var(--ok); }
  .kind.modified, .kind.renamed { color: var(--warn); }
  .kind.deleted, .del { color: var(--bad); }
  .file-skeletons { padding: 0 12px; }
  .diff-skeletons { padding: 12px 16px; }
  .skeleton-row { display: flex; align-items: center; gap: 10px; height: 28px; }
  .list-notice { padding: 12px; color: var(--muted); font-size: var(--fs-sm); }
  .list-notice .btn { margin-top: 8px; }
  .filter-count { padding: 8px 14px; border-top: 1px solid var(--border); color: var(--muted); font-size: var(--fs-xs); }
  @container (max-width: 600px) {
    .page-head { padding: 8px; gap: 6px; flex-wrap: wrap; }
    .totals { display: none; }
    .files-sidebar { width: 45%; }
    .file { flex-wrap: wrap; gap: 4px; }
    .file .counts { padding-left: 18px; width: 100%; }
    .diff-head { padding: 12px; flex-wrap: wrap; }
    .diff-path { flex: 1; }
    .editor { order: 1; }
    .file-navigation { margin-left: auto; }
  }
  .changes-browser:focus { outline: none; }
</style>
