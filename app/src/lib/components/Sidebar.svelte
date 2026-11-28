<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import type { Project, ThreadSummary } from "@melonsmasher/noli-contracts";
  import { THIS_DEVICE, key, store, type MachineProject, type MachineThread } from "$lib/store.svelte";
  import { relativeTime } from "$lib/format";
  import { heldWhileHidden, provideSurfaceVisibility } from "$lib/surface";
  import { equalValue } from "$lib/thread-summary";
  import { CHANGE_STATE_LABEL, SETTLE_REASON_LABEL, changeNoun, connectionText, machineIcon, primaryChange } from "$lib/sources";
  import ProjectBadge from "./ProjectBadge.svelte";
  import { groupProjects, projectGroupKey } from "$lib/project-identity";
  import ThreadStatus from "./ThreadStatus.svelte";
  import Icon from "./Icon.svelte";
  import AppNav from "./AppNav.svelte";
  import NewThreadPalette from "./NewThreadPalette.svelte";
  import NewProjectPalette from "./NewProjectPalette.svelte";
  import { attachDraftFiles } from "$lib/draft-attachments";
  import { isSnoozed, nextSnoozeTick, snoozeCountdown } from "$lib/snooze";
  import { shelfOf, type Shelf } from "$lib/sidebar-shelves";
  import { sidebarPreferences } from "$lib/sidebar-preferences.svelte";
  import SnoozePicker from "./SnoozePicker.svelte";

  let { newThreadFor = $bindable(null), shown = true }: { newThreadFor?: string | null; shown?: boolean } = $props();

  // The sidebar stays mounted while Settings or a collapsed rail hides it, so
  // Back only shows it again. While hidden, its rows and clocks hold their last
  // presentation (as a hidden conversation does) and catch up once when shown.
  provideSurfaceVisibility(() => shown);
  const presentLists = heldWhileHidden<Record<Shelf, MachineThread[]>>(() => shown);
  const presentProjects = heldWhileHidden<MachineProject[]>(() => shown, equalValue);
  type RowSummary = Pick<ThreadSummary, "id" | "project_id" | "title" | "last_activity_ms" | "state" | "unread" | "needs_attention" | "attention_reason" | "binding_id" | "activity" | "active_agent_count" | "waiting_agent_count" | "workspace" | "settlement" | "changes" | "snoozed_until_ms">;
  // Separate from the visibility gate below so reopening the rail does not
  // copy every unchanged summary.
  function projectThreadRow(thread: ThreadSummary): RowSummary {
    return {
      id: thread.id,
      project_id: thread.project_id,
      title: thread.title,
      last_activity_ms: thread.last_activity_ms,
      state: thread.state,
      unread: thread.unread,
      needs_attention: thread.needs_attention,
      attention_reason: thread.attention_reason,
      binding_id: thread.binding_id,
      activity: thread.activity,
      active_agent_count: thread.active_agent_count ?? 0,
      waiting_agent_count: thread.waiting_agent_count ?? 0,
      snoozed_until_ms: thread.snoozed_until_ms,
      workspace: { ...thread.workspace },
      settlement: { ...thread.settlement },
      changes: thread.changes.map(change => ({ ...change })),
    };
  }

  let now = $state(Date.now());
  $effect(() => {
    if (!shown) return;
    const current = Date.now();
    now = current;
    snoozeNow = current;
    const t = window.setInterval(() => (now = Date.now()), 30_000);
    return () => clearInterval(t);
  });

  let menuFor = $state<string | null>(null);
  let menuPanel = $state<HTMLDivElement | null>(null);
  let menuPosition = $state({ x: 8, y: 8 });
  let menuReturnFocus: HTMLElement | null = null;
  let snoozeFor = $state<MachineThread | null>(null);
  let renameFor = $state<MachineThread | null>(null);
  let renameTitle = $state("");
  let renameDialog = $state<HTMLDialogElement | null>(null);
  let renameInput = $state<HTMLInputElement | null>(null);
  let renameError = $state("");
  let renameReturnFocus: HTMLElement | null = null;
  const renameBlocked = $derived(!renameFor || !store.isConnected(renameFor.machineId) || store.closing);

  $effect(() => {
    const dialog = renameDialog;
    if (!dialog || !renameFor) return;
    untrack(() => { dialog.showModal(); renameInput?.select(); });
    return () => dialog.close();
  });

  function startRename(item: MachineThread) {
    if (!store.isConnected(item.machineId) || store.closing) return;
    renameReturnFocus = menuReturnFocus;
    renameTitle = item.thread.title;
    renameError = "";
    renameFor = item;
  }

  function closeRename() {
    renameFor = null;
    renameReturnFocus?.focus();
  }

  /** The title shows at once and the dialog closes; a refused rename reopens it with the typed title. */
  async function saveRename(event: SubmitEvent) {
    event.preventDefault();
    const item = renameFor;
    const title = renameTitle.trim();
    if (!item || renameBlocked || !title) return;
    const returnFocus = renameReturnFocus;
    closeRename();
    if (title === item.thread.title) return;
    const outcome = await store.renameThread(item.machineId, item.thread.id, title);
    if (outcome === "ok" || renameFor || store.closing) return;
    const current = store.inbox.find(row => row.key === item.key);
    if (!current || !store.isConnected(current.machineId)) return;
    renameReturnFocus = returnFocus;
    renameTitle = title;
    renameError = outcome === "stale" ? "This thread changed. Review your title and save again." : "Could not rename this thread. Your title has been kept; try again.";
    renameFor = current;
    await tick();
    renameInput?.focus();
  }
  let snoozeAnchor = $state({ x: 8, y: 8 });
  let snoozedOpen = $state(false);
  let liveOpen = $state({ working: false, waiting: false });
  let snoozeNow = $state(Date.now());
  let actionError = $state("");
  let newProjectOpen = $state(false);
  let filterOpen = $state(false);
  /** Repository group key, or independent checkout key; `null` for every project. */
  let projectFilter = $state<string | null>(null);
  let machineFilter = $state<string | null>(null);
  let search = $state("");
  let settledOpen = $state(false);
  let cleanupDialog = $state<HTMLDialogElement | null>(null);
  let cancelCleanupButton = $state<HTMLButtonElement | null>(null);
  let cleanupReturnFocus: HTMLElement | null = null;
  $effect(() => {
    const pending = store.bulkCleanupConfirmation;
    const dialog = cleanupDialog;
    if (!pending || !dialog) return;
    untrack(() => {
      cleanupReturnFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      dialog.showModal();
      cancelCleanupButton?.focus();
    });
    return () => {
      dialog.close();
      pending.resolve(false);
      cleanupReturnFocus?.focus();
    };
  });

  function answerCleanup(confirmed: boolean) {
    cleanupDialog?.close();
    store.bulkCleanupConfirmation?.resolve(confirmed);
    cleanupReturnFocus?.focus();
  }
  let imageDropTarget = $state<string | null>(null);
  /** Working and Waiting follow this device's settings; input requests always stay in the main list. */
  const shelf = (thread: ThreadSummary): Shelf => shelfOf(thread, sidebarPreferences, snoozeNow);



  // Detached row records hold their last shown values without swapping every
  // row's identity on hide/show. The store remains live behind the surface.
  const projects = $derived(presentProjects(() => $state.snapshot(store.projects)));
  const inbox = $derived(store.inbox);
  const projectByKey = $derived(new Map(projects.map((p) => [p.key, p.project])));
  const multi = $derived(store.multiMachine);
  const optimisticChat = $derived(shown && store.pendingChat?.sending && !store.pendingChat.threadId ? store.pendingChat : null);

  /** Projects that have at least one thread, for the filter menu. */
  const filterProjects = $derived(
    groupProjects(projects.filter(
      (p) =>
        (!machineFilter || p.machineId === machineFilter) &&
        inbox.some((t) => t.machineId === p.machineId && t.thread.project_id === p.project.id),
    )),
  );
  /** Shelf presence ignores search and project selection, but follows the machine filter. */
  const projectShelves = $derived.by(() => {
    const shelves = new Map<string, Set<Shelf>>();
    for (const item of inbox) {
      if (machineFilter && item.machineId !== machineFilter) continue;
      if (item.thread.project_id == null) continue;
      const checkoutKey = key(item.machineId, item.thread.project_id);
      let present = shelves.get(checkoutKey);
      if (!present) shelves.set(checkoutKey, present = new Set<Shelf>());
      present.add(shelf(item.thread));
    }
    return new Map(filterProjects.map((group) => [group.key, new Set(group.members.flatMap((p) => [...(shelves.get(p.key) ?? [])]))]));
  });
  /** Distinct repositories with the same name need a repository or machine label. */
  const ambiguousNames = $derived.by(() => {
    const seen = new Map<string, string>();
    const dup = new Set<string>();
    for (const group of filterProjects) {
      const p = group.members[0]!;
      const other = seen.get(p.project.name);
      if (other !== undefined && other !== group.key) dup.add(p.project.name);
      seen.set(p.project.name, group.key);
    }
    return dup;
  });
  const machinesWithThreads = $derived(store.machines.filter((m) => inbox.some((t) => t.machineId === m.machine.id)));

  function matches(row: MachineThread): boolean {
    if (machineFilter && row.machineId !== machineFilter) return false;
    const projectId = row.thread.project_id;
    const checkout = projectId == null ? undefined : projects.find((p) => p.key === key(row.machineId, projectId));
    if (projectFilter === "no-project" ? row.thread.project_id != null : projectFilter && (!checkout || projectGroupKey(checkout) !== projectFilter)) return false;
    const q = search.trim().toLowerCase();
    if (!q) return true;
    const project = row.thread.project_id == null ? undefined : projectByKey.get(key(row.machineId, row.thread.project_id));
    return [row.thread.title, row.thread.preview ?? "", project?.name ?? (row.thread.project_id == null ? "No project" : "")].some((s) => s.toLowerCase().includes(q));
  }

  const lists = $derived(presentLists(() => {
    const shelves: Record<Shelf, MachineThread[]> = { active: [], working: [], waiting: [], snoozed: [], settled: [] };
    for (const item of inbox) if (matches(item)) shelves[shelf(item.thread)].push(item);
    shelves.snoozed.sort((a, b) => a.thread.snoozed_until_ms! - b.thread.snoozed_until_ms! || a.key.localeCompare(b.key));
    shelves.settled.sort((a, b) => b.thread.last_activity_ms - a.thread.last_activity_ms || a.key.localeCompare(b.key));
    return shelves;
  }));
  const working = $derived(lists.working);
  const waiting = $derived(lists.waiting);
  const snoozed = $derived(lists.snoozed);
  const active = $derived(lists.active);
  const settled = $derived(lists.settled);
  const menuRow = $derived(inbox.find((t) => t.key === menuFor) ?? null);

  // One timeout to the next visible snooze change (a whole-minute countdown
  // step or an expiry), re-armed after each; none while hidden or unsnoozed.
  let pageVisible = $state(!document.hidden);
  $effect(() => {
    if (!shown || !pageVisible) return;
    void snoozeNow;
    const delay = nextSnoozeTick(inbox.map((t) => t.thread.snoozed_until_ms), Date.now());
    if (delay === null) return;
    const timer = window.setTimeout(() => (snoozeNow = Date.now()), delay);
    return () => window.clearTimeout(timer);
  });

  function resumeClock() {
    pageVisible = !document.hidden;
    if (!shown) return;
    snoozeNow = Date.now();
    now = snoozeNow;
  }

  $effect(() => {
    document.addEventListener("visibilitychange", resumeClock);
    return () => document.removeEventListener("visibilitychange", resumeClock);
  });

  $effect(() => {
    const panel = menuPanel;
    if (!panel || !menuRow) return;
    panel.showPopover();
    const position = () => {
      if (!panel.isConnected) return;
      const bounds = panel.getBoundingClientRect();
      menuPosition = {
        x: Math.max(8, Math.min(menuPosition.x, window.innerWidth - bounds.width - 8)),
        y: Math.max(8, Math.min(menuPosition.y, window.innerHeight - bounds.height - 8)),
      };
    };
    void tick().then(() => {
      position();
      panel.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus();
    });
    window.addEventListener("resize", position);
    return () => window.removeEventListener("resize", position);
  });
  /** Projects whose clone is still running or failed: shown above the threads. */
  const cloning = $derived(projects.filter((p) => p.project.clone && (!machineFilter || p.machineId === machineFilter)));
  const adding = $derived(store.pendingProjects.filter((p) => !machineFilter || p.machineId === machineFilter));

  // A filter on a project or machine that no longer has threads would hide everything.
  $effect(() => {
    if (!shown) return;
    if (projectFilter === "no-project") {
      if (!inbox.some((t) => t.thread.project_id == null && (!machineFilter || t.machineId === machineFilter))) projectFilter = null;
    } else if (projectFilter && !filterProjects.some((p) => p.key === projectFilter)) projectFilter = null;
  });
  $effect(() => {
    if (!shown) return;
    if (machineFilter && !machinesWithThreads.some((m) => m.machine.id === machineFilter)) machineFilter = null;
  });

  function openThread(machineId: string, threadId: string) {
    store.view = "inbox";
    void store.openThread(machineId, threadId);
  }


  function closePopups() {
    newThreadFor = null;
    newProjectOpen = false;
    filterOpen = false;
    closeContextMenu();
  }
  // Popovers live in the top layer and would stay on screen over Settings;
  // hiding closes them as unmounting did, without moving focus.
  $effect(() => {
    if (shown) return;
    untrack(() => {
      menuFor = null;
      snoozeFor = null;
      renameFor = null;
      filterOpen = false;
      newProjectOpen = false;
      newThreadFor = null;
      store.bulkCleanupConfirmation?.resolve(false);
    });
  });

  function startGlobalThread() {
    store.view = "inbox";
    newProjectOpen = false;
    newThreadFor = "global";
  }

  $effect(() => {
    store.sidebarMatches = matches;
    return () => { store.sidebarMatches = null; };
  });

  function rowKeydown(event: KeyboardEvent, row: MachineThread) {
    if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
      event.preventDefault();
      const target = event.currentTarget as HTMLElement;
      const box = target.getBoundingClientRect();
      openContextMenu(row, box.left + 12, box.bottom, target);
      return;
    }
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      openThread(row.machineId, row.thread.id);
    }
  }
  function threadDragOver(event: DragEvent, row: MachineThread) {
    if (!event.dataTransfer?.types.includes("Files")) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = store.closing ? "none" : "copy";
    imageDropTarget = store.closing ? null : row.key;
  }

  function threadDrop(event: DragEvent, row: MachineThread) {
    imageDropTarget = null;
    const files = Array.from(event.dataTransfer?.files ?? []);
    if (!files.length) return;
    event.preventDefault();
    event.stopPropagation();
    const draft = store.composerDraft(`${row.key}#${row.thread.binding_id ?? ""}`);
    attachDraftFiles(draft, files);
  }


  function openContextMenu(row: MachineThread, x: number, y: number, target: HTMLElement | null) {
    menuReturnFocus = target;
    menuPosition = { x, y };
    menuFor = row.key;
  }

  function closeContextMenu() {
    menuFor = null;
    menuReturnFocus?.focus();
  }

  function contextMenu(event: MouseEvent, row: MachineThread) {
    event.preventDefault();
    openContextMenu(row, event.clientX, event.clientY, (event.currentTarget as HTMLElement).querySelector<HTMLElement>(".row-hit"));
  }

  function contextKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      closeContextMenu();
      return;
    }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    const buttons = [...(menuPanel?.querySelectorAll<HTMLButtonElement>("button:not(:disabled)") ?? [])];
    if (!buttons.length) return;
    event.preventDefault();
    const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
    const next = event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1 :
      (index + (event.key === "ArrowUp" ? -1 : 1) + buttons.length) % buttons.length;
    buttons[next]?.focus();
  }

  function pickSnooze(item: MachineThread, target: HTMLElement | null = null) {
    if (!store.isConnected(item.machineId) || store.closing) return;
    const box = target?.getBoundingClientRect();
    snoozeAnchor = box ? { x: box.left, y: box.bottom + 4 } : menuPosition;
    menuFor = null;
    actionError = "";
    snoozeFor = item;
  }

  /** The row leaves the Snoozed shelf at once; other rows stay usable while it is sent. */
  async function unsnooze(item: MachineThread) {
    if (!store.isConnected(item.machineId) || store.closing) return;
    actionError = "";
    try {
      const result = await store.unsnoozeThread(item.machineId, item.thread.id);
      if (result !== "ok") actionError = result === "stale" ? "This thread changed. Try unsnoozing again." : "Could not unsnooze this thread. Try again.";
    } catch (error) {
      actionError = error instanceof Error ? error.message : String(error);
    }
  }

  function branchOf(thread: RowSummary, project: Project | undefined): string | null {
    return thread.workspace.branch ?? project?.default_branch ?? null;
  }

</script>

{#if store.bulkCleanupConfirmation}
  {@const pending = store.bulkCleanupConfirmation}
  <dialog bind:this={cleanupDialog} class="cleanup-confirmation" role="alertdialog" aria-labelledby="cleanup-heading" aria-describedby="cleanup-description"
    oncancel={(event) => { event.preventDefault(); answerCleanup(false); }}>
    <h2 id="cleanup-heading">{pending.action === "archive" ? "Archive" : "Delete"} {pending.count} settled {pending.count === 1 ? "thread" : "threads"}?</h2>
    <p id="cleanup-description">{pending.message}</p>
    <div class="confirmation-actions">
      <button bind:this={cancelCleanupButton} class="btn ghost" type="button" onclick={() => answerCleanup(false)}>Cancel</button>
      <button class="btn" class:danger={pending.action === "delete"} class:primary={pending.action === "archive"} type="button" onclick={() => answerCleanup(true)}>{pending.action === "archive" ? "Archive threads" : "Delete threads"}</button>
    </div>
  </dialog>
{/if}

{#if renameFor}
  <dialog bind:this={renameDialog} class="rename-dialog" aria-labelledby="rename-heading"
    oncancel={(event) => { event.preventDefault(); closeRename(); }}>
    <form onsubmit={saveRename}>
      <h2 id="rename-heading">Rename thread</h2>
      <label class="rename-label">Thread title
        <input bind:this={renameInput} bind:value={renameTitle} aria-label="Thread title" maxlength="120" required />
      </label>
      {#if renameError}<p class="rename-error" role="alert">{renameError}</p>{/if}
      <div class="confirmation-actions">
        <button class="btn ghost" type="button" onclick={closeRename}>Cancel</button>
        <button class="btn primary" type="submit" disabled={renameBlocked || !renameTitle.trim()}>Save</button>
      </div>
    </form>
  </dialog>
{/if}

<svelte:window
  onfocus={resumeClock}
  onpageshow={resumeClock}
  onpointerdown={(event) => {
    if (menuFor && event.target instanceof Node && !menuPanel?.contains(event.target)) closeContextMenu();
  }}
  onkeydown={(e) => {
    if (e.key === "Escape") { closeContextMenu(); filterOpen = false; }
  }}
  onclick={() => { filterOpen = false; }}
/>

{#snippet machineTag(machineId: string)}
  {#if multi}
    {@const view = store.machine(machineId)}
    {#if view}
      <span class="machine-tag" class:offline={view.state.state !== "connected"} data-tooltip="{view.machine.label}: {connectionText(view)}">
        <Icon name={machineIcon(view.machine, store.servers[machineId]?.info)} size={10} />{view.machine.label}
      </span>
    {/if}
  {/if}
{/snippet}

{#snippet cloneRow(item: MachineProject)}
  {@const project = item.project}
  {@const clone = project.clone}
  {#if clone}
    <li class="clone-row" class:failed={clone.state === "failed"}>
      <div class="row-top">
        <ProjectBadge {project} machineId={item.machineId} />
        <span class="project-name strong">{project.name}</span>
        {@render machineTag(item.machineId)}
        {#if clone.state === "running"}
          <span class="time">{clone.percent != null ? `${clone.percent}%` : ""}</span>
        {/if}
      </div>
      {#if clone.state === "running"}
        <div class="progress" role="progressbar" aria-label="Cloning {project.name}" aria-valuenow={clone.percent ?? undefined} aria-valuemin={0} aria-valuemax={100}>
          <span class="bar" class:indeterminate={clone.percent == null} style:width={clone.percent != null ? `${clone.percent}%` : undefined}></span>
        </div>
        <div class="row-sub">
          <span class="clone-detail" data-tooltip={clone.detail ?? ""}>{clone.detail ?? "Cloning…"}</span>
          <button class="link-btn" type="button" onclick={() => store.cancelClone(item.machineId, project.id)}>Cancel</button>
        </div>
      {:else}
        <div class="clone-error" data-tooltip={clone.error}>{clone.error}</div>
        <div class="row-sub">
          <span class="spacer"></span>
          <button class="link-btn" type="button" onclick={() => store.retryClone(item.machineId, project.id)}>Retry</button>
          <button class="link-btn" type="button" onclick={() => store.cancelClone(item.machineId, project.id)}>Cancel</button>
        </div>
      {/if}
    </li>
  {/if}
{/snippet}


{#snippet row(item: MachineThread)}
  {@const projection = projectThreadRow(item.thread)}
  {@const present = heldWhileHidden<RowSummary>(() => shown, equalValue)}
  {@const thread = present(() => projection)}
  {@const activeAgentCount = thread.active_agent_count}
  {@const agentsTooltip = thread.waiting_agent_count ? `${thread.waiting_agent_count} waiting · ${activeAgentCount} running` : "Agents (⌥/Alt+A)"}
  {@const machineId = item.machineId}
  {@const project = thread.project_id == null ? undefined : projectByKey.get(key(machineId, thread.project_id))}
  {@const branch = branchOf(thread, project)}
  {@const change = primaryChange(thread.changes)}
  {@const isSettled = thread.settlement.settled}
  {@const offline = !store.isConnected(machineId)}
  {@const cleanable = shelf(item.thread) === "settled"}
  <li
    class="row"
    data-thread-key={item.key}
    class:active={store.selectedKey === item.key && store.view === "inbox"}
    class:loading={store.opening?.key === item.key && !store.opening.error}
    aria-busy={store.opening?.key === item.key && !store.opening.error}
    class:unread={thread.unread}
    oncontextmenu={(e) => contextMenu(e, item)}
  >
    <div
      class="row-hit"
      role="button"
      tabindex="0"
      aria-label="Open {thread.title || 'Untitled'}"
      onclick={() => openThread(machineId, thread.id)}
      onkeydown={(e) => rowKeydown(e, item)}
      ondragover={(event) => threadDragOver(event, item)}
      ondragleave={(event) => {
        const next = event.relatedTarget;
        if (!(next instanceof Node) || !event.currentTarget.contains(next)) imageDropTarget = null;
      }}
      ondrop={(event) => threadDrop(event, item)}
      class:image-drop-target={imageDropTarget === item.key}
    >
      <div class="row-top">
        <ProjectBadge {project} {machineId} fallbackId={thread.project_id} />
        <span class="project-name">{project?.name ?? (thread.project_id == null ? "No project" : "Unknown project")}</span>
        {@render machineTag(machineId)}
        <span class="time">{relativeTime(thread.last_activity_ms, now)}</span>
      </div>
      <div class="row-title">
        <span class="title">{thread.title || "Untitled"}</span>
        {#if !activeAgentCount && store.opening?.key === item.key && !store.opening.error}<span class="spinner sm" aria-hidden="true"></span><span class="visually-hidden" role="status">Opening {thread.title || "thread"}</span>{/if}
        {#if thread.state === "draft"}<span class="reason" data-tooltip="No message sent yet">Draft</span>{/if}
        {#if thread.needs_attention}
          <span class="attention" data-tooltip={thread.attention_reason ?? "Needs attention"}>!</span>
        {/if}
      </div>
      <div class="row-sub">
        {#if change}
          <a
            class="pr {change.state}"
            class:draft={change.draft && change.state === "open"}
            href={change.url}
            aria-label={`Open ${changeNoun(change.forge)} ${change.forge === "gitlab" ? "!" : "#"}${change.number}: ${change.title}`}
            onclick={(event) => { event.preventDefault(); event.stopPropagation(); void store.openLink(change.url); }}
            onkeydown={(event) => event.stopPropagation()}
            data-tooltip={change.title}
          >
            <Icon name="pr" size={11} />{changeNoun(change.forge)} {change.forge === "gitlab" ? "!" : "#"}{change.number}
          </a>
        {/if}
        {#if branch}<span class="ws mono" data-tooltip={thread.workspace.path}>{thread.workspace.kind === "worktree" ? "⎇ " : ""}{branch}</span>{/if}
        <span class="spacer"></span>
        {#if isSettled && thread.settlement.reason}
          <span class="reason">{SETTLE_REASON_LABEL[thread.settlement.reason]}</span>
        {/if}
        {#if offline}
          <ThreadStatus activity={thread.activity} unread={thread.unread} attention={thread.needs_attention} settled={isSettled} activeAgentCount={activeAgentCount} {agentsTooltip} />
        {:else if activeAgentCount || thread.binding_id !== null || thread.activity !== "idle"}
          <ThreadStatus activity={thread.activity} unread={thread.unread} attention={thread.needs_attention} settled={isSettled} activeAgentCount={activeAgentCount} {agentsTooltip} />
        {/if}
      </div>
    </div>
    <div class="row-actions">
      <button class="btn ghost sm icon" type="button" data-tooltip="Snooze until later" aria-label="Snooze {thread.title || 'Untitled'}"
        aria-haspopup="dialog" disabled={offline || store.closing}
        onclick={(event) => { event.stopPropagation(); pickSnooze(item, event.currentTarget); }}>
        <Icon name="moon" size={13} />
      </button>
      {#if thread.state !== "draft"}
      <button
        class="btn ghost sm icon"
        type="button"
        data-tooltip={isSettled ? "Unsettle" : "Settle"}
        aria-label="{isSettled ? 'Unsettle' : 'Settle'} {thread.title}"
        disabled={offline}
        onclick={(e) => {
          e.stopPropagation();
          void (isSettled ? store.unsettleThread(machineId, thread.id) : store.settleThread(machineId, thread.id));
        }}
      >
        <Icon name={isSettled ? "unsettle" : "settle"} size={13} />
      </button>
      {#if cleanable}
      <button
        class="btn ghost sm icon"
        type="button"
        data-tooltip="Archive"
        aria-label="Archive {thread.title}"
        disabled={offline}
        onclick={(e) => {
          e.stopPropagation();
          void store.archiveThread(machineId, thread.id);
        }}
      >
        <Icon name="archive" size={13} />
      </button>
      {/if}
      {/if}
      {#if cleanable}
      <button class="btn ghost sm icon" type="button" data-tooltip="Delete thread" aria-label="Delete {thread.title}" disabled={offline} onclick={(e) => { e.stopPropagation(); void store.deleteThread(machineId, thread.id); }}>
        <Icon name="trash" size={13} />
      </button>
      {/if}
    </div>
  </li>
{/snippet}

{#snippet snoozedRow(item: MachineThread)}
  {@const projection = projectThreadRow(item.thread)}
  {@const present = heldWhileHidden<RowSummary>(() => shown, equalValue)}
  {@const thread = present(() => projection)}
  {@const activeAgentCount = thread.active_agent_count}
  {@const agentsTooltip = thread.waiting_agent_count ? `${thread.waiting_agent_count} waiting · ${activeAgentCount} running` : "Agents (⌥/Alt+A)"}
  {@const project = thread.project_id == null ? undefined : projectByKey.get(key(item.machineId, thread.project_id))}
  {@const offline = !store.isConnected(item.machineId)}
  <li class="row snoozed-row" data-thread-key={item.key} class:active={store.selectedKey === item.key && store.view === "inbox"} class:loading={store.opening?.key === item.key && !store.opening.error}
    aria-busy={store.opening?.key === item.key && !store.opening.error}
    oncontextmenu={(event) => contextMenu(event, item)}>
    <div class="row-hit snoozed-hit" role="button" tabindex="0" aria-label="Open {thread.title || 'Untitled'}"
      onclick={() => openThread(item.machineId, thread.id)} onkeydown={(event) => rowKeydown(event, item)}
      ondragover={(event) => threadDragOver(event, item)}
      ondragleave={(event) => { if (!(event.relatedTarget instanceof Node) || !event.currentTarget.contains(event.relatedTarget)) imageDropTarget = null; }}
      ondrop={(event) => threadDrop(event, item)} class:image-drop-target={imageDropTarget === item.key}>
      <ProjectBadge {project} machineId={item.machineId} fallbackId={thread.project_id} size="compact" />
      <span class="title">{thread.title || "Untitled"}</span>
      {#if activeAgentCount}
        <ThreadStatus activity={thread.activity} unread={thread.unread} attention={thread.needs_attention} settled={thread.settlement.settled} {activeAgentCount} {agentsTooltip} />
      {:else if store.opening?.key === item.key && !store.opening.error}<span class="spinner sm" aria-hidden="true"></span><span class="visually-hidden" role="status">Opening {thread.title || "thread"}</span>{/if}
      <span class="countdown" data-tooltip="Snoozed until {new Date(thread.snoozed_until_ms!).toLocaleString()}">{snoozeCountdown(thread.snoozed_until_ms!, snoozeNow)}</span>
    </div>
    <div class="row-actions snoozed-actions">
      <button class="btn ghost sm icon" type="button" data-tooltip="Unsnooze" aria-label="Unsnooze {thread.title || 'Untitled'}"
        disabled={offline || store.closing} onclick={(event) => { event.stopPropagation(); void unsnooze(item); }}>
        <Icon name="sun" size={13} />
      </button>
    </div>
  </li>
{/snippet}

{#snippet liveShelf(name: "working" | "waiting", label: string, icon: "play" | "clock", items: MachineThread[])}
  {@const open = liveOpen[name]}
  <section class="live-shelf" class:working={name === "working"} class:waiting={name === "waiting"} class:open aria-label="{label} threads">
    <button class="settled-toggle" type="button" aria-expanded={open} onclick={() => { liveOpen[name] = !open; }}>
      <span class="shelf-label"><Icon name={icon} size={12} />{label} ({items.length})</span>
      <span class="chevron" aria-hidden="true">{open ? "⌃" : "⌄"}</span>
    </button>
    {#if open}
      <ul class="threads live-list" aria-label="{label} threads">
        {#each items as item (item.key)}{@render row(item)}{/each}
      </ul>
    {/if}
  </section>
{/snippet}

{#snippet menuItem(icon: "settle" | "unsettle" | "archive" | "play" | "pause" | "x" | "trash" | "moon" | "sun", label: string, run: () => unknown, disabled = false)}
  <button
    class="menu-item menu-option"
    type="button"
    role="menuitem"
    disabled={disabled || store.closing || !menuRow || !store.isConnected(menuRow.machineId)}
    onclick={(e) => {
      e.stopPropagation();
      void run();
      closeContextMenu();
    }}
  >
    <Icon name={icon} size={13} />{label}
  </button>
{/snippet}

<nav class="sidebar sidebar-frame" aria-label="Inbox">
  <div class="toolbar">
    <label class="search">
      <svg viewBox="0 0 16 16" aria-hidden="true"><circle cx="7" cy="7" r="4.5" /><path d="M10.5 10.5 14 14" /></svg>
      <input type="search" placeholder="Search" aria-label="Search threads" bind:value={search} />
    </label>
    <div>
      <button
        class="tool"
        class:on={projectFilter !== null || machineFilter !== null}
        type="button"
        data-tooltip="Filter threads"
        aria-label="Filter threads"
        aria-haspopup="menu"
        aria-expanded={filterOpen}
        onclick={(e) => { e.stopPropagation(); filterOpen = !filterOpen; }}
      >
        <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M2 2.5h12L9.5 8v4.5l-3 1V8z" /></svg>
      </button>
      {#if filterOpen}
        <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
        <div class="popover menu filter-menu" role="menu" tabindex="-1" onclick={(e) => e.stopPropagation()}>
          {#if multi}
            <div class="menu-group">Machine</div>
            <button class="menu-item menu-option" class:checked={machineFilter === null} type="button" role="menuitemradio" aria-checked={machineFilter === null} onclick={() => (machineFilter = null)}>
              All machines
            </button>
            {#each machinesWithThreads as m (m.machine.id)}
              <button class="menu-item menu-option" class:checked={machineFilter === m.machine.id} type="button" role="menuitemradio" aria-checked={machineFilter === m.machine.id} onclick={() => (machineFilter = m.machine.id)}>
                <Icon name={machineIcon(m.machine, store.servers[m.machine.id]?.info)} size={13} />{m.machine.label}
              </button>
            {/each}
            <div class="menu-group">Project</div>
          {/if}
          <button class="menu-item menu-option" class:checked={projectFilter === null} type="button" role="menuitemradio" aria-checked={projectFilter === null} onclick={() => { projectFilter = null; filterOpen = false; }}>
            All projects
          </button>
          {#if inbox.some((t) => t.thread.project_id == null && (!machineFilter || t.machineId === machineFilter))}
            <button class="menu-item menu-option" class:checked={projectFilter === "no-project"} type="button" role="menuitemradio" aria-checked={projectFilter === "no-project"} onclick={() => { projectFilter = "no-project"; filterOpen = false; }}>
              <Icon name="ghost" size={13} />No project
            </button>
          {/if}
          {#each filterProjects as group (group.key)}
            {@const p = group.members[0]!}
            {@const shelves = projectShelves.get(group.key)!}
            <button class="menu-item menu-option" class:checked={projectFilter === group.key} type="button" role="menuitemradio" aria-checked={projectFilter === group.key} onclick={() => { projectFilter = group.key; filterOpen = false; }}>
              <ProjectBadge project={p.project} machineId={p.machineId} />
              <span class="filter-project-name">
                {p.project.name}
                {#if ambiguousNames.has(p.project.name)}<span class="menu-sub">{p.project.repository?.key ?? ""} · {store.machineLabel(p.machineId)}</span>{/if}
              </span>
              <span class="project-shelves">
                {#if shelves.has("active")}<span class="project-shelf active-shelf" role="img" aria-label="Active threads" data-tooltip="Active threads"><Icon name="chat" size={13} /></span>{/if}
                {#if shelves.has("working")}<span class="project-shelf working-shelf" role="img" aria-label="Working threads" data-tooltip="Working threads"><Icon name="play" size={13} /></span>{/if}
                {#if shelves.has("waiting")}<span class="project-shelf waiting-shelf" role="img" aria-label="Waiting threads" data-tooltip="Waiting threads"><Icon name="clock" size={13} /></span>{/if}
                {#if shelves.has("snoozed")}<span class="project-shelf snoozed-shelf" role="img" aria-label="Snoozed threads" data-tooltip="Snoozed threads"><Icon name="moon" size={13} /></span>{/if}
                {#if shelves.has("settled")}<span class="project-shelf settled-shelf" role="img" aria-label="Settled threads" data-tooltip="Settled threads"><Icon name="settle" size={13} /></span>{/if}
              </span>
            </button>
          {/each}
        </div>
      {/if}
    </div>
    <button class="tool" type="button" data-tooltip="New project" aria-label="New project" onclick={() => { store.view = "inbox"; newProjectOpen = !newProjectOpen; }}>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M1.5 4.5a1 1 0 0 1 1-1h3.6l1.4 1.5h6a1 1 0 0 1 1 1v6.5a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1z" /><path d="M8 7.5v4M6 9.5h4" /></svg>
    </button>
    <button class="tool" type="button" data-tooltip="New thread (⌘T / Ctrl+T)" aria-label="New thread" onclick={startGlobalThread}>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M13 9v3.5a1 1 0 0 1-1 1H3.5a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1H7" /><path d="m11.5 2.5 2 2L8 10H6V8z" /></svg>
    </button>
  </div>

  {#if newProjectOpen}
    <NewProjectPalette onclose={() => (newProjectOpen = false)} />
  {:else if newThreadFor === "global" || newThreadFor === "change"}
    <NewThreadPalette change={newThreadFor === "change"} onclose={() => { newThreadFor = null; store.focusComposer(); }} />
  {/if}

  <!-- Once rows are available, connection feedback stays in their glyphs/tooltips
       and Machines settings; transient stream startup must not move the list. -->
  {#if inbox.length === 0}
    {#each store.machines.filter(({ machine, state }) => state.state === "connected" && !store.servers[machine.id]?.synced) as machine (machine.machine.id)}
      <p class="none" role="status">{machine.machine.label}: {store.servers[machine.machine.id]?.loadingError ?? "Loading threads…"} <button class="btn ghost sm" type="button" onclick={() => { void store.reconnectMachine(machine.machine.id); }}>Retry</button></p>
    {/each}
  {/if}
  {#if optimisticChat?.setup}
    {@const chat = optimisticChat}
    {@const project = chat.projectId ? store.project(chat.machineId, chat.projectId) : null}
    <ul class="threads" aria-label="New thread setup">
      <li class="row active loading" aria-busy="true">
        <div class="row-hit optimistic-row">
          <div class="row-top"><ProjectBadge {project} machineId={chat.machineId} fallbackId={chat.projectId} /><span class="project-name">{project?.name ?? "No project"}</span>{@render machineTag(chat.machineId)}<span class="time">now</span></div>
          <div class="row-title"><span class="title">{chat.setup?.title}</span></div>
          <div class="row-sub setup-status" role="status">{chat.setup?.phase === "creating" && chat.worktree ? "Creating worktree" : chat.setup?.steps.find(step => step.phase === chat.setup?.phase)?.title}</div>
        </div>
      </li>
    </ul>
  {/if}
  {#if projects.length === 0 && inbox.length === 0}
    <div class="empty">
      <h3>{store.inboxesReady ? "Start a chat" : "Threads are still loading"}</h3>
      <p>Chat in a temporary workspace, or add a project.</p>
      <button class="btn primary" type="button" onclick={startGlobalThread}>New thread</button>
      <button class="btn" type="button" onclick={() => { store.view = "inbox"; newProjectOpen = true; }}>
        New project
      </button>
    </div>
  {:else}
    <div class="list">
      {#if cloning.length > 0 || adding.length > 0}
        <ul class="threads clones" aria-label="Clones">
          {#each adding as pending (pending.id)}
            <!-- Client-owned until the server answers: no Cancel/Retry, which would need the server's id. -->
            <li class="clone-row" aria-busy="true">
              <div class="row-top">
                <ProjectBadge project={null} machineId={pending.machineId} fallbackId={pending.name} />
                <span class="project-name strong">{pending.name}</span>
                {@render machineTag(pending.machineId)}
              </div>
              <div class="progress" role="progressbar" aria-label="Adding {pending.name}"><span class="bar indeterminate"></span></div>
              <div class="row-sub"><span class="clone-detail">Adding project…</span></div>
            </li>
          {/each}
          {#each cloning as p (p.key)}{@render cloneRow(p)}{/each}
        </ul>
      {/if}
      {#if active.length > 0}
        <ul class="threads">
          {#each active as item (item.key)}{@render row(item)}{/each}
        </ul>
      {:else if cloning.length === 0 && adding.length === 0}
        <p class="none">{search.trim() || projectFilter || machineFilter ? "No matching threads." : !store.inboxesReady ? "Waiting for the remaining devices." : working.length || waiting.length ? "Nothing needs your attention." : "No open threads."}</p>
      {/if}
    </div>
    {#if working.length > 0}{@render liveShelf("working", "Working", "play", working)}{/if}
    {#if waiting.length > 0}{@render liveShelf("waiting", "Waiting", "clock", waiting)}{/if}
    {#if snoozed.length > 0}
      <section class="snoozed info" class:open={snoozedOpen} aria-label="Snoozed threads">
        <button class="settled-toggle" type="button" aria-expanded={snoozedOpen} onclick={() => { snoozedOpen = !snoozedOpen; }}>
          <span class="shelf-label"><Icon name="moon" size={12} />Snoozed ({snoozed.length})</span>
          <span class="chevron" aria-hidden="true">{snoozedOpen ? "⌃" : "⌄"}</span>
        </button>
        {#if snoozedOpen}
          <ul class="threads snoozed-list" aria-label="Snoozed threads">
            {#each snoozed as item (item.key)}{@render snoozedRow(item)}{/each}
          </ul>
        {/if}
      </section>
    {/if}
    {#if settled.length > 0}
      <section class="settled success" class:open={settledOpen} aria-label="Settled threads">
        <div class="settled-head">
          <button class="settled-toggle" type="button" aria-expanded={settledOpen} onclick={() => { settledOpen = !settledOpen; }}>
            <span class="shelf-label"><Icon name="settle" size={12} />Settled ({settled.length})</span>
            <span class="chevron" aria-hidden="true">{settledOpen ? "⌃" : "⌄"}</span>
          </button>
          {#if settledOpen}
          <div class="settled-actions">
            <button class="btn ghost sm icon" type="button" data-tooltip="Archive filtered settled threads" aria-label="Archive all settled threads"
              disabled={!!store.bulkCleanup || !!store.bulkCleanupConfirmation || store.closing || !settled.some((row) => store.isConnected(row.machineId))}
              onclick={() => store.cleanupSettledThreads(settled, "archive")}><Icon name="archive" size={13} /></button>
            <button class="btn ghost sm icon" type="button" data-tooltip="Delete filtered settled threads" aria-label="Delete all settled threads"
              disabled={!!store.bulkCleanup || !!store.bulkCleanupConfirmation || store.closing || !settled.some((row) => store.isConnected(row.machineId))}
              onclick={() => store.cleanupSettledThreads(settled, "delete")}><Icon name="trash" size={13} /></button>
          </div>
          {/if}
        </div>
        {#if settledOpen}
          <ul class="threads settled-list">
            {#each settled as item (item.key)}{@render row(item)}{/each}
          </ul>
        {/if}
      </section>
    {/if}
  {/if}
  {#if actionError}<p class="sidebar-action-error" role="alert">{actionError}</p>{/if}
  {#if store.bulkCleanup}
    <p class="bulk-status" role="status">{store.bulkCleanup.action === "archive" ? "Archiving" : "Deleting"} settled threads… {store.bulkCleanup.completed}/{store.bulkCleanup.total}</p>
  {:else if store.bulkCleanupResult}
    <p class="bulk-status" role="status">{store.bulkCleanupResult}</p>
  {/if}
  <AppNav onnavigate={closePopups} />
</nav>

{#if menuRow}
  {@const item = menuRow}
  {@const thread = menuRow.thread}
  {@const machineId = menuRow.machineId}
  {@const isSettled = thread.settlement.settled}
  {@const cleanable = shelf(thread) === "settled"}
  <!-- Manual dismissal avoids auto-popover light-dismiss on the opening right-button release. -->
  <div bind:this={menuPanel} class="popover menu thread-menu" popover="manual" role="menu" tabindex="-1" aria-label="Thread actions"
    style:left="{menuPosition.x}px" style:top="{menuPosition.y}px" onkeydown={contextKeydown}
    ontoggle={(event) => { if (event.newState === "closed" && !snoozeFor) closeContextMenu(); }}>
    <button class="menu-item menu-option" type="button" role="menuitem" disabled={store.closing || !store.isConnected(machineId)}
      onclick={(event) => { event.stopPropagation(); startRename(item); closeContextMenu(); }}>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="m10.5 2.5 3 3-7.5 7.5-4 1 1-4zM9 4l3 3" /></svg>Rename…
    </button>
    {#if isSnoozed(thread, snoozeNow)}
      {@render menuItem("sun", "Unsnooze", () => unsnooze(item))}
    {:else}
      {@render menuItem("moon", "Snooze…", () => pickSnooze(item))}
    {/if}
    {#if thread.state !== "draft"}
      {@render menuItem(isSettled ? "unsettle" : "settle", isSettled ? "Unsettle" : "Settle", () =>
        isSettled ? store.unsettleThread(machineId, thread.id) : store.settleThread(machineId, thread.id),
      )}
      {#if cleanable}{@render menuItem("archive", "Archive", () => store.archiveThread(machineId, thread.id))}{/if}
      {@render menuItem(thread.settlement.auto_settle_disabled ? "play" : "pause",
        thread.settlement.auto_settle_disabled ? "Turn auto-settle on" : "Turn auto-settle off",
        () => store.setAutoSettle(machineId, thread.id, thread.settlement.auto_settle_disabled))}
    {/if}
    {#if cleanable}{@render menuItem("trash", "Delete", () => store.deleteThread(machineId, thread.id))}{/if}
    {#if thread.needs_attention}
      {@render menuItem("x", "Mark attention resolved", () => store.resolveAttention(machineId, thread.id))}
    {/if}
  </div>
{/if}

{#if snoozeFor}
  <SnoozePicker item={snoozeFor} anchor={snoozeAnchor} onclose={() => (snoozeFor = null)} />
{/if}

<style>
  .info { --shelf-color: var(--info); }
  .success { --shelf-color: var(--ok); }
  .working { --shelf-color: var(--warn); }
  .waiting { --shelf-color: var(--merged); }
  .snoozed, .live-shelf { display: flex; flex-direction: column; min-height: 0; flex-shrink: 0; overflow: hidden; padding: 0 6px; border-top: 1px solid color-mix(in srgb, var(--shelf-color) 40%, transparent); }
  .live-shelf.open { max-height: 30%; }
  /* Open shelves share what the list leaves instead of pushing the nav out of the sidebar; each keeps its header. */
  .live-shelf.open, .snoozed.open, .settled.open { flex-shrink: 1; min-height: calc(var(--fs-sm) * 1.5 + 9px); }
  .snoozed.open { max-height: 30%; }
  .shelf-label { display: inline-flex; align-items: center; gap: 6px; }
  .row-hit.snoozed-hit { flex-direction: row; align-items: center; gap: 6px; padding: 5px 36px 5px 10px; min-height: 30px; }
  .snoozed-hit .title { font-size: var(--fs-sm); color: var(--muted); }
  .countdown { flex-shrink: 0; color: var(--shelf-color); font-size: var(--fs-xs); font-variant-numeric: tabular-nums; }
  .snoozed-actions { top: 3px; color: var(--shelf-color); }
  .sidebar-action-error { flex-shrink: 0; margin: 4px 12px; color: var(--bad); font-size: var(--fs-sm); overflow-wrap: anywhere; }
  .menu.thread-menu { position: fixed; inset: auto; margin: 0; min-width: 180px; max-width: calc(100vw - 16px); max-height: calc(100dvh - 16px); overflow-y: auto; }
  .row-hit.image-drop-target { border-radius: var(--radius); box-shadow: inset 0 0 0 2px color-mix(in srgb, var(--accent) 55%, transparent), inset 0 0 20px color-mix(in srgb, var(--accent) 22%, transparent); }
  .toolbar {
    position: relative;
    display: flex;
    align-items: center;
    gap: 2px;
    padding: 8px 8px 8px 10px;
    flex-shrink: 0;
  }
  .search {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 6px;
    height: 28px;
    padding: 0 6px;
    border-radius: var(--radius);
    color: var(--muted);
  }
  .search:focus-within {
    background: var(--panel-hover);
  }
  .search input {
    flex: 1;
    min-width: 0;
    border: 0;
    outline: 0;
    background: transparent;
    font-size: var(--fs-md);
  }
  .search input::placeholder {
    color: var(--muted);
  }
  .search input::-webkit-search-cancel-button {
    display: none;
  }
  svg {
    width: 15px;
    height: 15px;
    flex-shrink: 0;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.3;
    stroke-linecap: round;
    stroke-linejoin: round;
  }
  .tool {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 28px;
    height: 28px;
    border: 0;
    border-radius: var(--radius);
    background: transparent;
    color: var(--muted);
  }
  .tool:hover,
  .tool[aria-expanded="true"] {
    background: var(--panel-hover);
    color: var(--text);
  }
  .tool:disabled { opacity: .45; cursor: default; background: transparent; color: var(--muted); }
  .tool.on {
    color: var(--accent);
  }
  /* Anchored to the toolbar, not the button: the sidebar clips overflow, and
     the button sits near its right edge. */
  .menu.filter-menu {
    top: 38px;
    left: 8px;
    right: 8px;
    min-width: 0;
    max-height: 360px;
    overflow-y: auto;
  }
  .filter-project-name { flex: 1; min-width: 0; overflow-wrap: anywhere; }
  .project-shelves { display: inline-flex; align-items: center; gap: 5px; margin-left: auto; flex-shrink: 0; }
  .project-shelf { display: inline-flex; align-items: center; }
  .active-shelf { color: var(--accent); }
  .working-shelf { color: var(--warn); }
  .waiting-shelf { color: var(--merged); }
  .snoozed-shelf { color: var(--info); }
  .settled-shelf { color: var(--ok); }
  .list {
    flex: 1;
    /* Open shelves give way first: threads needing input surface here. */
    min-height: 30%;
    overscroll-behavior-y: contain;
    overflow-y: auto;
    padding: 0 6px 8px;
  }
  .threads {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .none {
    margin: 12px 10px;
    font-size: var(--fs-sm);
    color: var(--faint);
  }
  .row {
    position: relative;
    border-radius: var(--radius-lg);
    transition: background 100ms ease;
    /* Hundreds of rows: skip style/layout/paint of rows outside the scrollport
       (showing the sidebar again after Settings lays out only visible rows).
       The size placeholder is the row's last rendered size (`auto`). */
    content-visibility: auto;
    contain-intrinsic-size: auto 80px;
  }
  .row-hit {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 8px 10px;
    border-radius: var(--radius-lg);
    cursor: pointer;
    outline-offset: -2px;
  }
  .row:hover {
    background: var(--panel-hover);
  }
  .row.active {
    background: var(--panel-active);
  }
  .row-top,
  .row-title,
  .row-sub {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .project-name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: var(--fs-xs);
    color: var(--muted);
  }
  .time {
    font-size: var(--fs-xs);
    color: var(--faint);
    flex-shrink: 0;
    font-variant-numeric: tabular-nums;
  }
  .title {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: var(--fs-md);
    color: var(--text-2);
  }
  .unread .title,
  .row.active .title {
    color: var(--text);
  }
  .unread .title {
    font-weight: 500;
  }
  .attention {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 14px;
    height: 14px;
    border-radius: 50%;
    background: var(--bad);
    color: #fff;
    font-size: 10px;
    font-weight: 700;
    flex-shrink: 0;
  }
  .row-sub {
    min-height: 16px;
  }
  .ws {
    font-size: var(--fs-xs);
    color: var(--faint);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    max-width: 160px;
  }
  .spacer {
    flex: 1;
  }
  .row-actions {
    position: absolute;
    top: 5px;
    right: 6px;
    display: flex;
    gap: 1px;
    padding: 1px;
    border-radius: var(--radius);
    background: var(--panel-active);
    opacity: 0;
  }
  .row:hover .row-actions,
  .row:focus-within .row-actions {
    opacity: 1;
  }
  .pr {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    height: 15px;
    padding: 0 4px;
    border-radius: 4px;
    font-size: 10px;
    font-weight: 600;
    font-variant-numeric: tabular-nums;
    flex-shrink: 0;
  }
  .pr.open {
    color: var(--ok);
    background: var(--ok-soft);
  }
  .pr.open.draft {
    color: var(--muted);
    background: var(--panel-active);
  }
  .pr.merged {
    color: var(--merged);
    background: var(--merged-soft);
  }
  .pr.closed {
    color: var(--bad);
    background: var(--bad-soft);
  }
  .reason {
    font-size: 10px;
    color: var(--faint);
  }
  .clones {
    margin-bottom: 4px;
  }
  .clone-row {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 8px 10px;
    border: 1px dashed var(--border-strong);
    border-radius: var(--radius-lg);
  }
  .clone-row.failed {
    border-color: var(--bad-soft);
    background: var(--bad-soft);
  }
  .project-name.strong {
    color: var(--text-2);
    font-size: var(--fs-sm);
  }
  .progress {
    height: 3px;
    border-radius: 999px;
    background: var(--panel-active);
    overflow: hidden;
  }
  .progress .bar {
    display: block;
    height: 100%;
    background: var(--accent);
    transition: width 300ms ease;
  }
  .progress .bar.indeterminate {
    width: 35%;
    animation: slide 1.2s ease-in-out infinite;
  }
  @keyframes slide {
    from {
      transform: translateX(-100%);
    }
    to {
      transform: translateX(300%);
    }
  }
  .setup-status { color: var(--accent-strong); }
  .optimistic-row { cursor: default; }
  @media (prefers-reduced-motion: reduce) {
    .progress .bar.indeterminate { animation: none; transform: translateX(90%); }
    .progress .bar { transition: none; }
  }
  .clone-detail {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: var(--fs-xs);
    color: var(--faint);
    font-family: var(--mono);
  }
  .clone-error {
    font-size: var(--fs-xs);
    color: var(--bad);
    overflow-wrap: anywhere;
    display: -webkit-box;
    -webkit-line-clamp: 3;
    line-clamp: 3;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }
  .link-btn {
    padding: 0;
    border: 0;
    background: transparent;
    color: var(--muted);
    font-size: var(--fs-xs);
  }
  .link-btn:hover {
    color: var(--text);
    text-decoration: underline;
  }
  .row:hover .time,
  .row:focus-within .time {
    visibility: hidden;
  }
  .settled {
    display: flex;
    flex-direction: column;
    min-height: 0;
    overflow: hidden;
    flex-shrink: 0;
    padding: 0 6px;
    border-top: 1px solid color-mix(in srgb, var(--ok) 40%, transparent);
  }
  .settled.open {
    max-height: 45%;
  }
  /* Keep headers outside the scrollports so each shelf scrolls independently. */
  .threads.live-list,
  .threads.snoozed-list,
  .threads.settled-list {
    min-height: 0;
    overflow-y: auto;
    overscroll-behavior-y: contain;
  }
  .threads.live-list > :global(li),
  .threads.snoozed-list > :global(li),
  .threads.settled-list > :global(li) {
    flex-shrink: 0;
  }
  .settled-head {
    display: grid;
    flex-shrink: 0;
    align-items: center;
  }
  .settled-head .settled-toggle {
    grid-area: 1 / 1;
    min-width: 0;
  }
  .settled-head .settled-toggle > span:first-child {
    padding-right: 72px;
  }
  .settled-actions {
    display: flex;
    gap: 1px;
    flex-shrink: 0;
    grid-area: 1 / 1;
    justify-self: end;
    margin-right: 30px;
    position: relative;
  }
  .bulk-status {
    margin: 4px 12px;
    color: var(--muted);
    font-size: var(--fs-xs);
    overflow-wrap: anywhere;
  }
  .cleanup-confirmation, .rename-dialog {
    width: min(440px, calc(100vw - 32px));
    padding: 20px;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-lg);
    background: var(--panel);
    color: var(--text);
  }
  .cleanup-confirmation::backdrop, .rename-dialog::backdrop { background: rgb(0 0 0 / 58%); backdrop-filter: blur(3px); }
  .cleanup-confirmation h2, .rename-dialog h2 { margin: 0 0 12px; font-size: var(--fs-md); }
  .cleanup-confirmation p { margin: 0 0 20px; color: var(--text-2); line-height: 1.5; }
  .confirmation-actions { display: flex; justify-content: flex-end; gap: 8px; }
  .rename-label { display: grid; gap: 8px; margin-bottom: 20px; font-size: var(--fs-sm); color: var(--text-2); }
  .rename-label input { width: 100%; min-width: 0; padding: 8px 10px; border: 1px solid var(--border-strong); border-radius: var(--radius-sm); background: var(--bg); color: var(--text); }
  .rename-label input:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }
  .rename-error { color: var(--bad); font-size: var(--fs-sm); margin: 0 0 16px; }
  .settled-toggle {
    display: flex;
    flex-shrink: 0;
    align-items: center;
    justify-content: space-between;
    width: 100%;
    padding: 4px 10px;
    border: 0;
    border-radius: var(--radius);
    background: transparent;
    color: var(--shelf-color);
    font-size: var(--fs-sm);
  }
  .settled-toggle:hover {
    background: var(--panel-hover);
  }
  .settled-list .title {
    color: var(--muted);
  }
  .menu {
    top: 30px;
    right: 8px;
    padding: 4px;
    min-width: 180px;
  }
  .menu-item {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 6px 8px;
    border: 0;
    background: transparent;
    text-align: left;
    font-size: var(--fs-sm);
  }
  .menu-group {
    padding: 6px 8px 2px;
    font-size: var(--fs-xs);
    color: var(--faint);
  }
  .menu-sub {
    margin-left: auto;
    font-size: var(--fs-xs);
    color: var(--faint);
  }
  .machine-tag {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    max-width: 90px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 10px;
    color: var(--faint);
    flex-shrink: 0;
  }
  .machine-tag.offline::after {
    content: "";
    width: 5px;
    height: 5px;
    border-radius: 50%;
    background: var(--warn);
    flex-shrink: 0;
  }
</style>
