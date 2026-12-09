import { beginSend, pendingItem, moveSends, reconcileSends, canRestoreDraft, projectSettings, reconcileSettings, revertOperation, reconcileAnswers, projectAnswers, projectMessageQueue, reconcileMessageQueue, projectThread, setsPresence, type MessageQueueOverride, type PendingSend, type SettingOverride, type ThreadOverlay } from "./optimistic";
import { mapBounded } from "./bounded";
import { contextDisplayText, formatContextDelivery, noliCommand } from "@melonsmasher/noli-presentation/composer";
import { prepareThreadReferences } from "./thread-references";
import { approvalSubjectKey, liveInputCount, liveInputFor, oldestLiveInput, submitForgeApprovalDecision } from "@melonsmasher/noli-presentation/forge";
// UI state layer. The app is a thin client of every known machine's server:
// for each machine it keeps a `shell` stream (projects + inbox threads) and a
// `server` stream (ServerInfo) open through the app shell, plus a `thread` and
// `workspace` stream for the open thread and a `settings` stream for whichever
// machine's settings are on screen. Everything is keyed by (machine id, id).
import { applySubagentsChanged, observeProgress, newLiveOrder, observeLiveOrder, observeTimelineOrder, type LiveOrder, workspaceReferenceContext, type RepositoryReferenceContext, type StreamDraft } from "@melonsmasher/noli-presentation/timeline";
import { isSnoozed } from "./snooze";
import type { SettingsSection } from "./settings-sections";
import {
  UiError,
  clientCall,
  clientMachines,
  machineReconnect,
  machineUpdate,
  onMachines,
  startStreams,
  openLink,
} from "./api";
import type {
  ApprovalMode,
  AskAnswer,
  BindingTree,
  ChangeRequest,
  CloneProgress,
  CommandOption,
  ConnectStage,
  FolderListing,
  ProjectBranches,
  GitBranch,
  ForgeKind,
  ForgeApprovalInput,
  ForgeApprovalSubject,
  InputAnswer,
  LiveEvent,
  LiveState,
  SubagentInfo,
  MachineView,
  Project,
  ProjectAdded,
  ProjectSource,
  PromptDelivery,
  ImageAttachment,
  MessageQueue,
  RepositoryInfo,
  ServerInfo,
  Settings,
  SettingsPatch,
  PreferenceEdit,
  PreferenceScope,
  PreferencesSnapshot,
  ShellItem,
  StreamEvent,
  StreamItem,
  StreamRequest,
  ThreadCapability,
  ThreadItem,
  ThreadSettings,
  ThreadSnapshot,
  ThreadSummary,
  TimelineItem,
  WorkspaceState,
  WorkspaceGitState,
  GitActionRequest,
  GitActionResult,
} from "@melonsmasher/noli-contracts";
import { toasts } from "./toasts.svelte";
import { ThreadOrder } from "./thread-order";
import { reconcileThreadSummary } from "./thread-summary";
import { ComposerDrafts, DeferredBinding, type ComposerDraft, type EditorReplacement } from "./composer-drafts";
import { threadCache, type CachedThread, type ShellChange } from "./thread-cache";
import { editors } from "./editors.svelte";
import { editorCommand } from "./editors";
import { streamRouter, type StreamHandler } from "./stream-router";
import { AUTO_MODEL, chatAutoModelAvailable, chatEffort, chatSettingsForCatalog, chatSettingsForModel, nativeEffort, newChatSettings, type ChatChoices } from "./chat-defaults";
import { groupProjects } from "./project-identity";

/** The id of this device in the client's machine registry. */
export const THIS_DEVICE = "local";

/** Composite key of something a machine's server owns. Machine ids never contain `/`. */
export function key(machineId: string, id: string): string {
  return `${machineId}/${id}`;
}

/** Observation timestamps are diagnostics, never workspace invalidation. */
function workspaceSemanticKey(workspace: WorkspaceState): string {
  const { checked_ms: _checked, git, ...state } = workspace;
  const facts = git ? (({ checked_ms: _gitChecked, ...rest }) => rest)(git) : git;
  return JSON.stringify({ ...state, git: facts });
}

/** Combines an older pending inbox change with a newer one; newer rows win and a newer replace discards the older. */
function mergeShellChanges(earlier: ShellChange | null, later: ShellChange | null): ShellChange | null {
  if (!earlier || !later || later.replace) return later ?? earlier;
  const projects = new Set([...later.projects.map(project => project.id), ...later.removedProjects]);
  const threads = new Set([...later.threads.map(thread => thread.id), ...later.removedThreads]);
  return {
    replace: earlier.replace,
    projects: [...earlier.projects.filter(project => !projects.has(project.id)), ...later.projects],
    threads: [...earlier.threads.filter(thread => !threads.has(thread.id)), ...later.threads],
    removedProjects: [...earlier.removedProjects.filter(id => !projects.has(id)), ...later.removedProjects],
    removedThreads: [...earlier.removedThreads.filter(id => !threads.has(id)), ...later.removedThreads],
  };
}

/** Bulk archive/delete calls in flight at once; each keeps its own revision guard and outcome. */
const BULK_CONCURRENCY = 4;

// Durable timeline records are replace-on-write. Svelte must track the array
// property, not lazily create a signal/proxy for every historical block during
// opening. An Array subclass keeps native array/JSON semantics and is not a
// deep-state object (unlike plain arrays). Array methods return plain arrays.
class TimelineItems extends Array<TimelineItem> {
  static get [Symbol.species]() { return Array; }
}
function timelineItems(items: TimelineItem[]): TimelineItem[] {
  return Object.setPrototypeOf(items, TimelineItems.prototype);
}
// The server republishes the whole child roster on every progress event, so a
// long lane-coordination thread delivers 1,000+ rows several times a second.
// Proxying each row made every roster reader pay proxy traps per field. Rows
// are replace-on-write like timeline items, so they stay raw the same way.
class RosterRows extends Array<SubagentInfo> {
  static get [Symbol.species]() { return Array; }
}
function rosterRows(rows: SubagentInfo[]): SubagentInfo[] {
  return Object.setPrototypeOf(rows, RosterRows.prototype);
}
/** Call on a received (not yet proxied) live state, before it enters `open`. */
function rawRoster(live: LiveState): LiveState {
  live.subagents = rosterRows(live.subagents);
  if (live.agent_controls) live.agent_controls.agents = rosterRows(live.agent_controls.agents);
  return live;
}
// Live order positions gain entries with every streamed block and tool for
// as long as a thread stays open. A deep-state proxy would make every reader
// snapshot (clone) all of them on each live event, a cost that grew with the
// time the thread had been open (#326). The record is not a plain object, so
// Svelte never proxies it: writers bump `liveOrderRevision`, and readers
// subscribe to that and read the record as it is.
class LiveOrderRecord {}
function liveOrder(): LiveOrder {
  return Object.setPrototypeOf(newLiveOrder(), LiveOrderRecord.prototype);
}
/** Positions of each transcript array's items by id, built once per array and handed on by upserts. */
const itemIndexes = new WeakMap<TimelineItem[], Map<string, number>>();

/** One machine's server state, as its streams last reported it. */
export interface ServerState {
  projects: Record<string, Project>;
  /** Inbox threads (settled included); archived threads are never here. */
  threads: Record<string, ThreadSummary>;
  info: ServerInfo | null;
  /** The shell stream has synchronized on the current connection. */
  synced: boolean;
  infoReady: boolean;
  settingsReady: boolean;
  loadingError: string | null;
  generation: number;
}

interface PreferencesWatch {
  count: number;
  acquisition: { stream: number | null } | null;
}

export interface MachineProject {
  machineId: string;
  key: string;
  project: Project;
}

/** A machine a new draft can start on, with its own checkout of the chosen project. */
export interface ChatHost {
  machineId: string;
  projectId: string | null;
}

export interface MachineThread {
  machineId: string;
  key: string;
  thread: ThreadSummary;
}

/** A superseded conversation of the open thread, read-only. */
export interface BindingView {
  bindingId: string;
  items: TimelineItem[];
  before: string | null;
  loading: boolean;
}

export interface OpenThread {
  machineId: string;
  id: string;
  key: string;
  snapshot: ThreadSnapshot;
  /** Transient agent notices belong to this open conversation, never global toasts. */
  notices: Array<Extract<LiveEvent, { event: "notice" }>>;
  /** Opened from the archive: archived is expected and doesn't close it. */
  openedArchived: boolean;
  /** The thread stream has caught up. */
  synced: boolean;
  loadingOlder: boolean;
  drafts: StreamDraft[];
  liveOrder: LiveOrder;
  /** Bumped whenever `liveOrder` changes in place. */
  liveOrderRevision: number;
  /** Latest native editor replacement, scoped to this open thread and binding. */
  editorText: EditorReplacement | null;
  /** Slash commands fetched lazily when the user types `/`. */
  commands: CommandOption[] | null;
  commandsLoading: boolean;
  commandsRevision: number;
  /** Uncommitted changes from the workspace stream; `null` until the first state. */
  workspace: WorkspaceState | null;
  /** The thread's bindings and the current one's entries; `null` until requested. */
  tree: BindingTree | null;
  /** A superseded conversation being read instead of the current one. */
  view: BindingView | null;
  /** The selected message of a branch made here, until its binding is current. */
  branchText: { bindingId: string; text: string } | null;
  branching: boolean;
}

export type View = "inbox" | "settings" | "usage" | "tasks";

/** What became of a mutation guarded by a revision. */
export type GuardedOutcome = "ok" | "stale" | "failed";

interface ThreadStreams {
  machineId: string;
  threadId: string;
  thread: number | "opening" | null;
  /** `failed`: opening it failed (already reported); not retried for this thread. */
  workspace: number | "opening" | "failed" | null;
}

interface ServerInfoAcquisition {
  server: ServerState;
  generation: number;
  info: ServerInfo | null;
}

interface MachineStreams {
  shell: number | "opening" | null;
  server: number | "opening" | null;
  serverAcquisition: ServerInfoAcquisition | null;
  settings: number | "opening" | null;
}

export interface PendingChat {
  machineId: string;
  key: string;
  settings: ThreadSettings;
  projectId: string | null;
  worktree: boolean;
  base: string | null;
  threadId: string | null;
  sending: boolean;
  switching: boolean;
  setup: {
    phase: "creating" | "opening" | "sending";
    title: string;
    text: string;
    images: ImageAttachment[];
    sendId: string;
    error: string | null;
    steps: { phase: "creating" | "opening" | "sending"; title: string; startedMs: number | null; endedMs: number | null }[];
  } | null;
}

/**
 * A thread selected but not yet installed: its snapshot has not arrived.
 * While set, `open` is null, so no conversation, control or command can
 * act on the previously open thread.
 */
export interface OpeningThread {
  machineId: string;
  id: string;
  key: string;
  /** The row known at selection (archived threads are not in the inbox). */
  summary: ThreadSummary | null;
  /** Why opening stopped before the snapshot arrived; retryable. */
  error: string | null;
}

class AppStore {
  // The chain orders dispatch, not acknowledgements. The server owns execution order.
  #sessionSettingsChanges = new Map<string, Promise<void>>();
  #pendingSends = $state<PendingSend[]>([]);
  readonly #pendingQueue = $derived(this.#pendingSends.filter(send => send.key === this.composerKey && send.delivery === "queue" && !send.cancelled));
  readonly #pendingQueueIds = $derived(new Set(this.#pendingQueue.map(send => send.id)));
  #cancellingSends = $state<Record<string, boolean>>({});
  #queueAdmissions = new Map<string, Promise<number | null>>();
  #sendAcknowledgements = new Map<string, Promise<boolean>>();
  #settingOverrides = $state<Record<string, SettingOverride[]>>({});
  #messageQueueOverrides = $state<Record<string, MessageQueueOverride[]>>({});
  #answeredInputs = $state<Record<string, string[]>>({});
  /** Lifecycle changes (settle, archive, rename, …) shown before their reply, by thread key. */
  #threadOverlays = $state<Record<string, ThreadOverlay[]>>({});
  #chatDefaults = new WeakMap<PendingChat, { choices: ChatChoices; awaitingCatalog: boolean }>();
  /** One deferred-finish cancellation per thread, shared across mounted views. */
  #finishCancellations = $state<Record<string, string>>({});
  /** Serialize approve/dismiss across views; the server owns exactly-once creation. */
  #threadOpenActions = $state<Record<string, string>>({});
  /** Every known machine, this device first, in the shell's order. */
  machines = $state<MachineView[]>([]);
  servers = $state<Record<string, ServerState>>({});
  /** Include child agents and all connected machines, even outside the selected thread. */
  anyAgentRunning = $derived(this.machines.some(({ machine, state }) => state.state === "connected"
    && Object.values(this.servers[machine.id]?.threads ?? {}).some(thread =>
      thread.activity === "starting" || thread.activity === "running" || (thread.active_agent_count ?? 0) > 0)));
  /** Settings of machines whose settings stream is open, by machine id. */
  settings = $state<Record<string, Settings>>({});
  open = $state<OpenThread | null>(null);
  pendingChat = $state<PendingChat | null>(null);
  #selectionRevision = 0;
  get composerKey(): string { return this.pendingChat?.key ?? `${this.open?.key ?? ""}#${this.openSummary?.binding_id ?? ""}`; }
  get composerMachineId(): string | null { return this.pendingChat?.machineId ?? this.open?.machineId ?? null; }
  get composerSettings(): ThreadSettings | null {
    if (this.pendingChat) return this.pendingChat.settings;
    const open = this.open;
    return open ? projectSettings(open.snapshot.thread.settings, this.#settingOverrides[open.key] ?? []) : null;
  }
  settingPending(field: keyof ThreadSettings): boolean {
    return !!this.open && (this.#settingOverrides[this.open.key] ?? []).some(override => field in override.patch);
  }
  #gitStates = $state<Record<string, WorkspaceGitState>>({});
  #gitErrors = $state<Record<string, string | null>>({});
  #gitPending = $state<Record<string, boolean>>({});
  #gitMutations = $state<Record<string, boolean>>({});
  #gitReads = new Map<string, number>();
  /** Forced reconciliation cannot be superseded by an intervening stream frame. */
  #gitReconciliations = new Map<string, number>();
  get workspaceGit(): WorkspaceGitState | null { return this.open ? this.#gitStates[this.open.key] ?? null : null; }
  /**
   * Forge context for message references, keyed by its serialized value:
   * an identical Git result yields an equal string, so no rendered message
   * is invalidated; only a real context change rerenders history.
   */
  readonly #referenceContextKey = $derived(JSON.stringify(workspaceReferenceContext(this.workspaceGit)));
  readonly #referenceContext = $derived(JSON.parse(this.#referenceContextKey) as RepositoryReferenceContext | null);
  get repositoryReferenceContext(): RepositoryReferenceContext | null { return this.#referenceContext; }
  get gitError(): string | null { return this.open ? this.#gitErrors[this.open.key] ?? null : null; }
  get gitLoading(): boolean { return !!this.open && !!this.#gitPending[this.open.key]; }
  get gitBusy(): boolean { return !!this.open && !!this.#gitMutations[this.open.key]; }
  /** The selected thread until its snapshot is installed as `open`. */
  opening = $state<OpeningThread | null>(null);
  /** The sidebar's selection: the thread being opened, else the open one. */
  get selectedKey(): string | null { return this.opening?.key ?? this.open?.key ?? null; }
  /** The pending thread's newest known row, for its header and loading state. */
  get openingSummary(): ThreadSummary | null {
    const opening = this.opening;
    return opening ? this.#latestThread(opening.machineId, opening.id) : null;
  }
  /** Current sidebar filters; null while the sidebar is unmounted. */
  sidebarMatches: ((row: MachineThread) => boolean) | null = null;
  bulkCleanup = $state<{ action: "archive" | "delete"; total: number; completed: number } | null>(null);
  bulkCleanupResult = $state<string | null>(null);
  #bulkCleanupResultTimer: number | undefined;
  bulkCleanupConfirmation = $state<{ action: "archive" | "delete"; count: number; message: string; resolve: (confirmed: boolean) => void } | null>(null);
  deleteConfirmation = $state<{ title: string; resolve: (confirmed: boolean) => void } | null>(null);
  booted = $state(false);
  bootError = $state<string | null>(null);
  #view = $state<View>("inbox");
  get view(): View { return this.#view; }
  set view(value: View) {
    if (value !== this.#view) this.#selectionRevision++;
    this.#view = value;
  }

  get startupReady(): boolean {
    const local = this.machines.find(({ machine }) => machine.transport.kind === "local");
    const server = local && this.servers[local.machine.id];
    return this.booted && local?.state.state === "connected" && !!server?.synced && server.infoReady && server.settingsReady;
  }

  get startupError(): string | null {
    if (this.bootError) return this.bootError;
    if (!this.booted) return null;
    const local = this.machines.find(({ machine }) => machine.transport.kind === "local");
    if (!local) return "This device's server is missing from the machine registry.";
    if (local.state.state === "failed" || local.state.state === "reconnecting") return local.state.reason;
    return this.servers[local.machine.id]?.loadingError ?? null;
  }

  /** Where this device's server is while it starts: migrating a database, waiting for its predecessor. */
  get startupStage(): ConnectStage | null {
    const local = this.machines.find(({ machine }) => machine.transport.kind === "local");
    return local?.state.state === "connecting" ? local.state.stage : null;
  }

  /** Unknown or offline inboxes cannot establish fleet-wide emptiness. */
  get inboxesReady(): boolean {
    return this.booted && this.machines.length > 0 && this.machines.every(({ machine, state }) =>
      state.state === "connected" && this.servers[machine.id]?.synced);
  }

  async retryStartup(): Promise<void> {
    this.bootError = null;
    if (!this.booted) { await this.boot(); return; }
    const local = this.machines.find(({ machine }) => machine.transport.kind === "local");
    if (!local) { this.#syncMachines(await clientMachines()); return; }
    const id = local.machine.id;
    const streams = this.#machineStreams.get(id);
    this.#machineStreams.delete(id);
    for (const stream of [streams?.shell, streams?.server, streams?.settings]) {
      if (typeof stream === "number") this.#closeStream(id, stream);
    }
    this.#invalidateMachine(id);
    if (local.state.state !== "connected") await this.reconnectMachine(id);
    this.#ensureMachineStreams(id);
  }
  settingsSection = $state<SettingsSection>("general");
  /** Device-local navigation only. Repository policy remains in typed preferences. */
  settingsRepository = $state<{ machineId: string; projectId: string } | null>(null);
  tasksProject = $state<{ machineId: string; projectId: string } | null>(null);
  /** The guided setup dialog is shared by first launch and machine settings. */
  ompSetup = $state<{ machineId: string } | null>(null);
  /** Bumped to ask the open thread's composer to take focus. */
  composerFocusTick = $state(0);

  #threadOrder = new ThreadOrder();
  #inboxOrderRevision = $state(0);
  #machineStreams = new Map<string, MachineStreams>();
  #threadStreams: ThreadStreams | null = null;
  #settingsWatch = new Map<string, { count: number; stream: number | null }>();
  preferences = $state<Record<string, PreferencesSnapshot | undefined>>({});
  preferencesStatus = $state<Record<string, { state: "loading" | "live" | "failed"; message: string } | undefined>>({});
  #preferencesWatch = new Map<string, PreferencesWatch>();

  async rememberRemoteBranch(machineId: string, repository: string, branch: GitBranch, scope: PreferenceScope, isCurrent?: () => boolean): Promise<boolean | null> {
    if (!branch.remote) return true;
    const outcome = await this.applyPreferences(machineId, scope, [{
      key: { field: "remote_branch", repository },
      change: { mode: "set", value: { field: "remote_branch", value: branch.reference } },
    }], "Remote branch selection", isCurrent);
    return outcome === null ? null : outcome === "ok";
  }
  /** Clones the user started here: their first thread opens on `clone_finished`. */
  #awaitingClone = new Set<string>();
  #unlisten: (() => void)[] = [];
  /** Input persistence is independent of the mounted composer. */
  #composerDrafts = new ComposerDrafts(() => {
    const draft = $state<ComposerDraft>({
      text: "", images: [], editorReplacement: null, loading: true, saving: false, error: null,
      reading: 0, textVersion: 0, imagesVersion: 0,
      attachmentError: "",
    });
    return draft;
  }, async (machineId, threadId) => {
    if (!this.isConnected(machineId)) throw new DeferredBinding(`${this.machineLabel(machineId)} is offline.`);
    const { result } = await clientCall(machineId, { command: "threads.bindings", thread_id: threadId, binding_id: null });
    const initial = result.bindings[0];
    if (!initial) throw new Error("The initial conversation binding is not available yet.");
    return initial.binding_id;
  }, (error) => { this.draftCleanupError = error; });
  draftCleanupError = $state<string | null>(null);
  closing = $state(false);
  shutdownError = $state<string | null>(null);
  initDraftCleanup(): void { this.#composerDrafts.initCleanup(); }
  retryDraftCleanup(): void { void this.#composerDrafts.retryCleanup().catch(() => {}); }
  flushComposerDrafts(): Promise<void> { return this.#composerDrafts.flush(); }
  trackComposerAttachment(draft: ComposerDraft, read: Promise<void>): void { this.#composerDrafts.trackAttachment(draft, read); }

  composerDraft(key: string): ComposerDraft { return this.#composerDrafts.get(key); }
  setComposerText(draft: ComposerDraft, text: string): void { this.#composerDrafts.text(draft, text); }
  setComposerImages(draft: ComposerDraft, images: ImageAttachment[]): void { this.#composerDrafts.images(draft, images); }
  composerDraftReady(draft: ComposerDraft): Promise<boolean> { return this.#composerDrafts.ready(draft); }
  retryComposerDraft(draft: ComposerDraft): void { this.#composerDrafts.retry(draft); }

  #deletedThreads = new Set<string>();
  #childHistoryListeners = new Set<(change: { machineId: string; threadId: string; bindingId: string; agentId: string }) => void>();
  #childCacheListeners = new Set<(machineId: string, threadId?: string) => void>();
  childSnapshotRevision = $state(0);
  childReconnectRevision = $state(0);
  onChildHistoryChanged(listener: (change: { machineId: string; threadId: string; bindingId: string; agentId: string }) => void): () => void {
    this.#childHistoryListeners.add(listener);
    return () => { this.#childHistoryListeners.delete(listener); };
  }
  onChildCacheInvalidated(listener: (machineId: string, threadId?: string) => void): () => void {
    this.#childCacheListeners.add(listener);
    return () => { this.#childCacheListeners.delete(listener); };
  }
  childReadsAllowed(machineId: string, threadId: string): boolean {
    return !this.closing && !this.#deletedThreads.has(key(machineId, threadId)) && this.isConnected(machineId);
  }
  /**
   * Newest row seen for each archived thread. The inbox drops archived rows,
   * so this is their freshness source once they are no longer open: reopening
   * one never installs an older snapshot over a revision already seen.
   */
  #archivedRows = new Map<string, ThreadSummary>();

  async #deleteThreadState(machineId: string, threadId: string): Promise<void> {
    const threadKey = key(machineId, threadId);
    this.#deletedThreads.add(threadKey);
    for (const listener of this.#childCacheListeners) listener(machineId, threadId);
    const server = this.servers[machineId];
    if (server?.threads[threadId]) {
      delete server.threads[threadId];
      this.#markShell(machineId, "threads", threadId);
    }
    this.#archivedRows.delete(threadKey);
    // A deleted thread keeps no pending projection, so no restore can bring it back.
    delete this.#threadOverlays[threadKey];
    if (this.selectedKey === threadKey) this.closeThread();
    this.#unsavedThreads.delete(threadKey);
    void threadCache.deleteThread(machineId, threadId);
    await this.#composerDrafts.deleteThread(machineId, threadId);
  }

  // -------------------------------------------------------------------------
  // Local cache: last known inboxes and timelines, readable while offline
  // -------------------------------------------------------------------------

  /** Machines whose live shell snapshot arrived: the cache no longer seeds them. */
  #shellReceived = new Set<string>();
  /**
   * Saves scheduled but not yet written: inboxes by machine id, transcripts
   * by thread key. A pending transcript is read from the open thread while it
   * is on screen, or from the capture taken as it left, so reopening it
   * offline (or quitting) before the write loses nothing.
   */
  #shellSaves = new Set<string>();
  /** A pending inbox save's changed rows, captured when the inbox stopped being synchronized. */
  #unsavedShells = new Map<string, ShellChange>();
  /** Inbox rows changed since the last save; `replace` after a resnapshot. Unchanged rows are never rewritten. */
  #shellDirty = new Map<string, { replace: boolean; projects: Set<string>; threads: Set<string> }>();
  #threadSaves = new Set<string>();
  #unsavedThreads = new Map<string, CachedThread>();

  #markShell(machineId: string, kind: "projects" | "threads" | "replace", id = ""): void {
    let dirty = this.#shellDirty.get(machineId);
    if (!dirty) this.#shellDirty.set(machineId, dirty = { replace: false, projects: new Set(), threads: new Set() });
    if (kind === "replace") {
      dirty.replace = true;
      dirty.projects.clear();
      dirty.threads.clear();
    } else dirty[kind].add(id);
  }

  /** Encodes only the changed rows of the live inbox, and forgets them. */
  #takeShellChange(machineId: string): ShellChange | null {
    const server = this.servers[machineId];
    const dirty = this.#shellDirty.get(machineId);
    this.#shellDirty.delete(machineId);
    if (!server || !dirty) return null;
    if (dirty.replace) {
      return { replace: true, projects: $state.snapshot(Object.values(server.projects)), threads: $state.snapshot(Object.values(server.threads)), removedProjects: [], removedThreads: [] };
    }
    const change: ShellChange = { replace: false, projects: [], threads: [], removedProjects: [], removedThreads: [] };
    for (const id of dirty.projects) {
      const project = server.projects[id];
      if (project) change.projects.push($state.snapshot(project));
      else change.removedProjects.push(id);
    }
    for (const id of dirty.threads) {
      const thread = server.threads[id];
      if (thread) change.threads.push($state.snapshot(thread));
      else change.removedThreads.push(id);
    }
    return change;
  }

  async #hydrateShell(machineId: string): Promise<void> {
    const cached = await threadCache.loadShell(machineId);
    const server = this.servers[machineId];
    if (!cached || !server || this.#shellReceived.has(machineId)) return;
    for (const project of cached.projects) server.projects[project.id] = project;
    for (const thread of cached.threads) {
      const threadKey = key(machineId, thread.id);
      if (this.#deletedThreads.has(threadKey) || thread.state === "archived") continue;
      server.threads[thread.id] = thread;
      this.#threadOrder.observe({ key: threadKey, thread }, true);
    }
  }

  /** Saves a synchronized inbox's changed rows at most every two seconds; a partial inbox never replaces the cache. */
  #saveShell(machineId: string): void {
    if (!this.servers[machineId]?.synced || this.#shellSaves.has(machineId) || !this.#shellDirty.has(machineId)) return;
    this.#shellSaves.add(machineId);
    setTimeout(() => void this.#writeShell(machineId), 2_000);
  }

  /** The inbox is about to lose synchronization (disconnect, interruption, resnapshot): keep its pending save's rows. */
  #captureShell(machineId: string): void {
    const server = this.servers[machineId];
    if (!server?.synced || !this.#shellSaves.has(machineId)) return;
    const change = mergeShellChanges(this.#unsavedShells.get(machineId) ?? null, this.#takeShellChange(machineId));
    if (change) this.#unsavedShells.set(machineId, change);
  }

  async #writeShell(machineId: string): Promise<void> {
    if (!this.#shellSaves.delete(machineId)) return;
    const server = this.servers[machineId];
    const captured = this.#unsavedShells.get(machineId) ?? null;
    this.#unsavedShells.delete(machineId);
    if (!server) return;
    // Synchronized again since the capture: the live rows are newer.
    const change = server.synced ? mergeShellChanges(captured, this.#takeShellChange(machineId)) : captured;
    if (change) await threadCache.saveShell(machineId, change);
  }

  /**
   * Saves the open transcript at most every five seconds: a running turn
   * upserts items often, and encoding them must stay off that path. Items are
   * immutable and never proxied, so they are passed as they are (no deep
   * clone); the cache writes only the items that changed.
   */
  #saveThread(open: OpenThread): void {
    if (this.#threadSaves.has(open.key)) return;
    this.#threadSaves.add(open.key);
    setTimeout(() => void this.#writeThread(open.key), 5_000);
  }

  #cachedThread(open: OpenThread): CachedThread {
    const { thread, items, before, queued } = open.snapshot;
    return { thread: $state.snapshot(thread), items, queued: $state.snapshot(queued), before: before ?? null };
  }

  /** Captures the open transcript as it leaves the screen, while its save is pending. */
  #captureThread(): void {
    const open = this.open;
    if (!open || !this.#threadSaves.has(open.key)) return;
    this.#unsavedThreads.set(open.key, this.#cachedThread(open));
  }

  async #writeThread(threadKey: string): Promise<void> {
    if (!this.#threadSaves.delete(threadKey)) return;
    const open = this.open?.key === threadKey ? this.open : null;
    const value = open ? this.#cachedThread(open) : this.#unsavedThreads.get(threadKey);
    const machineId = threadKey.slice(0, threadKey.indexOf("/"));
    // Deleted meanwhile, or its machine removed: nothing may be written back.
    if (!value || this.#deletedThreads.has(threadKey) || !this.servers[machineId]) {
      this.#unsavedThreads.delete(threadKey);
      return;
    }
    this.#unsavedThreads.set(threadKey, value);
    await threadCache.saveThread(machineId, value.thread.id, value);
    // A capture taken during the write is newer and has its own pending save.
    if (this.#unsavedThreads.get(threadKey) === value) this.#unsavedThreads.delete(threadKey);
  }

  /** Writes every scheduled inbox and transcript save now; the app is about to quit. */
  async flushThreadCache(): Promise<void> {
    await Promise.all([
      ...[...this.#shellSaves].map((machineId) => this.#writeShell(machineId)),
      ...[...this.#threadSaves].map((threadKey) => this.#writeThread(threadKey)),
    ]);
  }

  /** Shows an offline machine's last known transcript; its stream opens on reconnect. */
  #installCached(streams: ThreadStreams, cached: CachedThread): void {
    const { machineId, threadId } = streams;
    if (this.#deletedThreads.has(key(machineId, threadId))) return;
    const latest = this.#latestThread(machineId, threadId);
    const thread = latest && latest.revision > cached.thread.revision ? latest : cached.thread;
    // A newer row naming another conversation (a branch) makes the cached transcript stale.
    const current = thread.binding_id === cached.thread.binding_id;
    this.open = this.#newOpen(machineId, threadId, {
      thread, items: current ? cached.items : [], before: current ? cached.before : null, position: 0,
      queued: cached.queued ?? { revision: 0, items: [], held: null },
      live: { capabilities: [], process: "not_running", process_detail: null, queue: { steering: [], follow_up: [] }, running_tools: [], session: null, statuses: [], subagents: [], widgets: [] },
    });
    this.opening = null;
  }

  #newOpen(machineId: string, threadId: string, snapshot: ThreadSnapshot): OpenThread {
    snapshot.items = timelineItems(snapshot.items);
    rawRoster(snapshot.live);
    return {
      machineId,
      id: threadId,
      key: key(machineId, threadId),
      snapshot,
      notices: [],
      openedArchived: snapshot.thread.state === "archived",
      synced: false,
      loadingOlder: false,
      drafts: [],
      liveOrder: liveOrder(),
      liveOrderRevision: 0,
      editorText: null,
      commands: null,
      commandsLoading: false,
      commandsRevision: 0,
      workspace: null,
      tree: null,
      view: null,
      branchText: null,
      branching: false,
    };
  }

  // -------------------------------------------------------------------------
  // Derived views
  // -------------------------------------------------------------------------

  /** The open thread's row, including its pending lifecycle changes (rename, settle, …). */
  get openSummary(): ThreadSummary | null {
    return this.#openSummary;
  }
  readonly #openSummary = $derived.by((): ThreadSummary | null => {
    const open = this.open;
    if (!open) return null;
    const pending = this.#threadOverlays[open.key];
    return pending ? projectThread(open.snapshot.thread, pending) ?? open.snapshot.thread : open.snapshot.thread;
  });

  /** The open thread is archived: readable, not usable. */
  get openReadOnly(): boolean {
    return this.open?.snapshot.thread.state === "archived";
  }

  /** A superseded conversation is on screen: readable, not usable. */
  get viewingSuperseded(): boolean {
    return this.open?.view != null;
  }

  /** Stable derived identity keeps navigation effects from resetting on same-binding summary/snapshot replacements. */
  readonly viewKey = $derived.by((): string | null => {
    const open = this.open;
    if (!open) return null;
    return `${open.key}#${open.view?.bindingId ?? open.snapshot.thread.binding_id ?? ""}`;
  });

  /** The items on screen: the current transcript or a superseded one. */
  get timeline(): TimelineItem[] {
    const open = this.open;
    if (open?.view) return open.view.items;
    // A cancelled message never reached the agent and is not part of the
    // conversation; its text went back to the composer (`cancelPending`).
    const pending = this.#pendingSends.filter(send => send.key === this.composerKey && send.delivery !== "queue" && !send.cancelled);
    const items = projectAnswers(open?.snapshot.items ?? [], open ? this.#answeredInputs[open.key] ?? [] : []);
    return pending.length ? [...items, ...pending.map(send => pendingItem(send, open?.snapshot.thread.binding_id ?? ""))] : items;
  }

  get live(): LiveState | null {
    return this.open?.snapshot.live ?? null;
  }

  get queued(): MessageQueue {
    const open = this.open;
    const queue = open?.snapshot.queued ?? { revision: 0, items: [], held: null };
    const ids = this.#pendingQueue.length ? new Set(queue.items.map(message => message.id)) : null;
    const provisional = this.#pendingQueue.filter(send => !ids?.has(send.id));
    const merged = provisional.length ? { ...queue, items: [...queue.items, ...provisional.map(send => ({ id: send.id, text: send.text, images: send.images, created_ms: send.created, updated_ms: send.created }))] } : queue;
    return open ? projectMessageQueue(merged, this.#messageQueueOverrides[open.key] ?? []) : merged;
  }

  queuedPending(id: string): boolean {
    return this.#pendingQueueIds.has(id);
  }

  /** The open conversation's live process is mid-turn. `session` is the agent's
   *  last report; once its process is gone that report is stale. A settling
   *  thread (turn done, background work pending) is not mid-turn: new input is
   *  a normal prompt, and the conversation's settling line offers Stop. */
  get openRunning(): boolean {
    const live = this.live;
    const activity = this.openSummary?.activity;
    return (
      live?.process === "live" &&
      (activity === "needs_input" || activity === "waiting" || activity === "running" || live.session?.activity === "running" || live.session?.activity === "compacting")
    );
  }

  /** More than one machine is known, so rows and headers name theirs. */
  get multiMachine(): boolean {
    return this.machines.length > 1;
  }

  /** Every machine's projects. */
  get projects(): MachineProject[] {
    const out: MachineProject[] = [];
    for (const m of this.machines) {
      const server = this.servers[m.machine.id];
      if (!server) continue;
      for (const p of Object.values(server.projects)) out.push({ machineId: m.machine.id, key: key(m.machine.id, p.id), project: p });
    }
    return out;
  }

  /** Only the last inbox's wrappers are retained; removed rows cannot accumulate. */
  #inboxRows = new Map<string, MachineThread>();

  /** Cached membership/order only. Row display fields invalidate their readers,
   * not the whole inbox; transition recency is recorded before any UI flush.
   * Rows with a pending lifecycle change are shown as projected copies. */
  readonly inbox = $derived.by((): MachineThread[] => {
    this.#inboxOrderRevision;
    const overlays = this.#threadOverlays;
    const out: MachineThread[] = [];
    const rows = new Map<string, MachineThread>();
    const append = (machineId: string, threadKey: string, thread: ThreadSummary) => {
      const previous = this.#inboxRows.get(threadKey);
      // Live summaries reconcile in place. Reordering must not invalidate every
      // keyed Sidebar row; optimistic projections still get their own wrapper.
      const row = previous?.thread === thread ? previous : { machineId, key: threadKey, thread };
      rows.set(threadKey, row);
      out.push(row);
    };
    for (const m of this.machines) {
      const server = this.servers[m.machine.id];
      if (!server) continue;
      for (const t of Object.values(server.threads)) {
        const threadKey = key(m.machine.id, t.id);
        const pending = overlays[threadKey];
        const thread = pending ? projectThread(t, pending) : t;
        if (thread) append(m.machine.id, threadKey, thread);
      }
    }
    // A restore shows its row before the inbox receives it.
    for (const [threadKey, pending] of Object.entries(overlays)) {
      const restored = pending.findLast(overlay => overlay.restored)?.restored;
      const machineId = threadKey.slice(0, threadKey.indexOf("/"));
      if (!restored || !this.servers[machineId] || this.servers[machineId].threads[restored.id] || this.#deletedThreads.has(threadKey)) continue;
      const thread = projectThread(restored, pending);
      if (thread) append(machineId, threadKey, thread);
    }
    this.#inboxRows = rows;
    return this.#threadOrder.sort(out);
  });

  /** Controls act on the live, current conversation of a connected machine only. */
  can(capability: ThreadCapability): boolean {
    const open = this.open;
    if (!open || open.view || open.snapshot.thread.state === "archived" || !this.isConnected(open.machineId)) return false;
    return open.snapshot.live.capabilities.includes(capability);
  }

  /** The open thread's machine is offline: its last known transcript is readable, not usable. */
  get openOffline(): boolean {
    return !!this.open && !this.isConnected(this.open.machineId);
  }

  machine(machineId: string): MachineView | undefined {
    return this.machines.find((m) => m.machine.id === machineId);
  }

  machineLabel(machineId: string): string {
    return this.machine(machineId)?.machine.label ?? machineId;
  }

  isConnected(machineId: string): boolean {
    return this.machine(machineId)?.state.state === "connected";
  }

  project(machineId: string, projectId: string): Project | undefined {
    return this.servers[machineId]?.projects[projectId];
  }

  // -------------------------------------------------------------------------
  // Boot, machines and stream routing
  // -------------------------------------------------------------------------

  async boot(): Promise<void> {
    if (this.booted) return;
    this.bootError = null;
    try {
      if (this.#unlisten.length === 0) {
        this.#unlisten = [await onMachines((list) => this.#syncMachines(list))];
        await startStreams(streamRouter.route, (error) => {
          // The batch stays unacknowledged and delivery stops: the store
          // can't tell which of its events applied. Reloading reattaches the
          // page, which closes its streams and resnapshots them.
          toasts.push({
            level: "error",
            message: `Live updates stopped: ${error instanceof Error ? error.message : String(error)}`,
            action: {
              label: "Reload",
              run: async () => {
                await Promise.all([this.flushComposerDrafts(), this.flushThreadCache()]);
                location.reload();
              },
            },
          });
        });
      }
      this.#syncMachines(await clientMachines());
      this.booted = true;
    } catch (err) {
      this.bootError = err instanceof Error ? err.message : String(err);
      toasts.error(err, "Startup failed");
    }
  }

  #syncMachines(list: MachineView[]): void {
    const known = new Set(list.map((m) => m.machine.id));
    for (const id of Object.keys(this.servers)) if (!known.has(id)) this.#forgetMachine(id);
    const before = new Map(this.machines.map((m) => [m.machine.id, m.state.state]));
    this.machines = list;
    for (const view of list) {
      const id = view.machine.id;
      const fresh = !this.servers[id];
      this.servers[id] ??= { projects: {}, threads: {}, info: null, synced: false, infoReady: false, settingsReady: false, loadingError: null, generation: 0 };
      if (fresh) void this.#hydrateShell(id);
      // A stream that ended (failed) stays closed until the machine connects again.
      const reconnected = view.state.state === "connected" && before.get(id) !== "connected";
      if (view.state.state !== "connected") {
        if (before.get(id) === "connected") this.#invalidateMachine(id);
      }
      if (!this.#machineStreams.has(id) || reconnected) this.#ensureMachineStreams(id);
      const preferences = this.#preferencesWatch.get(id);
      if (reconnected && preferences && !preferences.acquisition) this.#openPreferencesWatch(id, preferences);
      // Retry visible current failures; an unregistered offline selection may
      // have no published error because its disconnected completion was revoked.
      if (reconnected && this.opening?.machineId === id && this.opening.error) void this.retryOpening();
      const streams = this.#threadStreams;
      if (reconnected && streams?.machineId === id && streams.thread === null) {
        const opening = this.opening;
        const owner = this.servers[id];
        const generation = owner?.generation;
        if (opening?.machineId === id && opening.id === streams.threadId && opening.key === key(id, streams.threadId)
          && owner && this.isConnected(id)) {
          void this.#openThreadStream(streams, error => {
            if (this.#threadStreams === streams && this.opening === opening && this.servers[id] === owner
              && owner.generation === generation && this.isConnected(id)) opening.error = error;
          });
        } else if (this.open?.key === key(id, streams.threadId)) {
          // A retained cached transcript becomes live through the same stream.
          void this.#openThreadStream(streams, () => {});
        }
      }
    }
  }

  #invalidateMachine(machineId: string): void {
    const server = this.servers[machineId];
    if (!server) return;
    this.#captureShell(machineId);
    server.synced = false;
    server.infoReady = false;
    server.settingsReady = false;
    server.loadingError = null;
    server.generation++;
    const preferences = this.#preferencesWatch.get(machineId);
    if (preferences) {
      const stream = preferences.acquisition?.stream;
      preferences.acquisition = null;
      if (stream != null) this.#closeStream(machineId, stream);
      this.preferencesStatus[machineId] = { state: "failed", message: "This machine disconnected. Saved preferences may be out of date." };
    }
    for (const threadKey of this.#gitReads.keys()) {
      if (threadKey.startsWith(`${machineId}/`)) this.#invalidateGit(threadKey);
    }
    if (this.open?.machineId === machineId) this.open.workspace = null;
  }

  #ensureMachineStreams(machineId: string): void {
    let streams = this.#machineStreams.get(machineId);
    if (!streams) {
      streams = { shell: null, server: null, serverAcquisition: null, settings: null };
      this.#machineStreams.set(machineId, streams);
    }
    const s = streams;
    const owner = this.servers[machineId];
    const generation = owner?.generation;
    const failed = (error: unknown) => {
      if (this.#machineStreams.get(machineId) === s && owner && this.servers[machineId] === owner
        && owner.generation === generation && this.isConnected(machineId)) {
        owner.loadingError = error instanceof Error ? error.message : String(error);
      }
    };
    if (s.shell === null) {
      s.shell = "opening";
      void this.#openStream(machineId, { stream: "shell", after: null }, (ev) => {
        if (this.#machineStreams.get(machineId) === s) this.#onMachineStream(machineId, "shell", ev);
      }, failed).then((id) => {
        if (this.#machineStreams.get(machineId) === s) s.shell = id;
        else if (id !== null) this.#closeStream(machineId, id);
      });
    }
    if (s.server === null) {
      const server = this.servers[machineId];
      if (!server) return;
      const acquisition: ServerInfoAcquisition = { server, generation: server.generation, info: null };
      s.serverAcquisition = acquisition;
      s.server = "opening";
      void this.#openStream(machineId, { stream: "server" }, (ev) => {
        if (this.#machineStreams.get(machineId) === s && s.serverAcquisition === acquisition) this.#onMachineStream(machineId, "server", ev);
      }, failed).then(
        (id) => {
          if (this.#machineStreams.get(machineId) === s && s.serverAcquisition === acquisition) s.server = id;
          else if (id !== null) this.#closeStream(machineId, id);
        },
      );
    }
    if (this.isConnected(machineId) && s.settings === null) {
      s.settings = "opening";
      void this.#openStream(machineId, { stream: "settings" }, ev => {
        if (this.#machineStreams.get(machineId) !== s) return;
        const server = this.servers[machineId];
        if (server && ev.kind !== "items") {
          server.settingsReady = false;
          if (ev.kind === "ended") server.loadingError = ev.end.reason === "failed" ? ev.end.error.message : "Settings stream ended before startup completed.";
        }
        if (ev.kind === "ended") {
          s.settings = null;
        }
        this.#items(machineId, ev, "Settings", item => {
          if (item.stream === "settings") {
            this.#applySettings(machineId, item.item);
            if (server) server.settingsReady = true;
          }
        });
      }, failed).then(id => {
        if (this.#machineStreams.get(machineId) === s) s.settings = id;
        else if (id !== null) this.#closeStream(machineId, id);
      });
    }
  }

  #forgetMachine(machineId: string): void {
    for (const listener of this.#childCacheListeners) listener(machineId);
    const streams = this.#machineStreams.get(machineId);
    this.#machineStreams.delete(machineId);
    for (const id of [streams?.shell, streams?.server, streams?.settings]) if (typeof id === "number") this.#closeStream(machineId, id);
    const preferenceWatch = this.#preferencesWatch.get(machineId);
    if (preferenceWatch?.acquisition?.stream != null) this.#closeStream(machineId, preferenceWatch.acquisition.stream);
    this.#preferencesWatch.delete(machineId);
    delete this.preferences[machineId];
    delete this.preferencesStatus[machineId];
    const watch = this.#settingsWatch.get(machineId);
    if (watch?.stream != null) this.#closeStream(machineId, watch.stream);
    this.#settingsWatch.delete(machineId);
    if ((this.open ?? this.opening)?.machineId === machineId) this.closeThread();
    for (const id of Object.keys(this.servers[machineId]?.threads ?? {})) {
      this.#threadOrder.remove(key(machineId, id));
    }
    for (const threadKey of this.#archivedRows.keys()) if (threadKey.startsWith(`${machineId}/`)) this.#archivedRows.delete(threadKey);
    this.#shellReceived.delete(machineId);
    this.#unsavedShells.delete(machineId);
    this.#shellDirty.delete(machineId);
    void threadCache.forgetMachine(machineId);
    delete this.servers[machineId];
    delete this.settings[machineId];
  }

  async #openStream(machineId: string, request: StreamRequest, handler: StreamHandler, failed?: (error: unknown) => void): Promise<number | null> {
    const server = this.servers[machineId];
    const generation = server?.generation;
    const streams = this.#machineStreams.get(machineId);
    const acquisition = request.stream === "server" ? streams?.serverAcquisition : null;
    const thread = request.stream === "thread" || request.stream === "workspace" ? this.#threadStreams : null;
    const current = () => this.servers[machineId] === server && server?.generation === generation && this.isConnected(machineId)
      && (request.stream !== "server" || !!acquisition && acquisition.server === server
        && this.#machineStreams.get(machineId) === streams && streams?.serverAcquisition === acquisition)
      && (request.stream !== "thread" && request.stream !== "workspace" || !!thread && this.#threadStreams === thread
        && thread.machineId === machineId && thread.threadId === request.thread_id);
    return streamRouter.open(machineId, request, handler, (err) => {
      if (!current()) return;
      failed?.(err);
      if (current()) this.#fail(err, "Open stream", machineId);
    });
  }

  #closeStream(machineId: string, streamId: number): void {
    streamRouter.close(machineId, streamId);
  }

  /** Applies the items of a stream event, or reports how it ended. */
  #items(machineId: string, ev: StreamEvent, what: string, apply: (item: StreamItem) => void): void {
    if (ev.kind === "items") {
      for (const item of ev.items) apply(item);
    } else if (ev.kind === "ended" && ev.end.reason === "failed") {
      toasts.push({
        level: "error",
        message: `${what} on ${this.machineLabel(machineId)} stopped: ${ev.end.error.message}`,
        detail: `${ev.end.error.class}/${ev.end.error.code}`,
      });
    }
  }

  #onMachineStream(machineId: string, kind: "shell" | "server", ev: StreamEvent): void {
    const server = this.servers[machineId];
    const acquisition = kind === "server" ? this.#machineStreams.get(machineId)?.serverAcquisition : null;
    if (kind === "server" && (!acquisition || acquisition.server !== server)) return;
    if (kind === "server" && !this.isConnected(machineId)) {
      if (ev.kind === "ended") {
        const streams = this.#machineStreams.get(machineId);
        if (streams) {
          streams.server = null;
          streams.serverAcquisition = null;
        }
      }
      return;
    }
    if (server && ev.kind !== "items") {
      if (kind === "shell") {
        this.#captureShell(machineId);
        server.synced = false;
      }
      else server.infoReady = false;
      if (ev.kind === "interrupted") server.generation++;
      else server.loadingError = ev.end.reason === "failed" ? ev.end.error.message : `${kind === "shell" ? "Inbox" : "Server status"} stream ended before startup completed.`;
    }
    if (ev.kind === "ended") {
      const streams = this.#machineStreams.get(machineId);
      if (streams) {
        streams[kind] = null;
        if (kind === "server") streams.serverAcquisition = null;
      }
    }
    this.#items(machineId, ev, kind === "shell" ? "Inbox updates" : "Server status", (item) => {
      if (item.stream === "shell") this.#applyShell(machineId, item.item);
      else if (kind === "server" && item.stream === "server" && server && acquisition) {
        const current = server.info;
        const next = item.item;
        const sameServer = current?.server_id === next.server_id;
        const olderApproval = sameServer && current?.forge_approval_revision !== undefined
          && (next.forge_approval_revision === undefined || next.forge_approval_revision < current.forge_approval_revision);
        if (server.infoReady && acquisition.generation === server.generation && acquisition.info === current
          && current && sameServer && current.source_revision && next.source_revision === current.source_revision
          && next.publication === "forge_approvals") {
          if (!olderApproval) {
            current.forge_approval_inputs = next.forge_approval_inputs;
            current.forge_approval_revision = next.forge_approval_revision;
          }
        } else {
          this.#adoptServerInfo(machineId, next);
        }
        acquisition.info = server.info;
        acquisition.generation = server.generation;
        server.infoReady = true;
      }
    });
  }

  /** Replace full authority without letting a delayed frame regress its journal. */
  #adoptServerInfo(machineId: string, next: ServerInfo): void {
    const server = this.servers[machineId];
    if (!server) return;
    const current = server.info;
    const olderApproval = current?.server_id === next.server_id && current.forge_approval_revision !== undefined
      && (next.forge_approval_revision === undefined || next.forge_approval_revision < current.forge_approval_revision);
    // Full always replaces authority, even when its provenance token repeats.
    server.info = next;
    if (olderApproval && current) {
      server.info.forge_approval_inputs = current.forge_approval_inputs;
      server.info.forge_approval_revision = current.forge_approval_revision;
    }
    this.#refreshChatDefaults(machineId);
  }

  #applyShell(machineId: string, item: ShellItem): void {
    const server = this.servers[machineId];
    if (!server) return;
    switch (item.type) {
      case "snapshot": {
        this.#captureShell(machineId);
        server.synced = false;
        this.#shellReceived.add(machineId);
        this.#markShell(machineId, "replace");
        const projects: Record<string, Project> = {};
        for (const p of item.projects) projects[p.id] = p;
        const threads: Record<string, ThreadSummary> = {};
        for (const received of item.threads) if (!this.#deletedThreads.has(key(machineId, received.id))) {
          const current = this.#latestThread(machineId, received.id);
          const t = current && current.revision > received.revision ? current : received;
          if (t.state === "archived") continue;
          threads[t.id] = t;
          if (this.#threadOrder.observe({ key: key(machineId, t.id), thread: t }, true)) this.#inboxOrderRevision++;
          if (t.binding_id) void this.#composerDrafts.associate(`${key(machineId, t.id)}#`).catch(() => {});
        }
        for (const id of Object.keys(server.threads)) {
          if (!threads[id]) {
            delete server.threads[id];
            this.#threadOrder.remove(key(machineId, id));
          }
        }
        const chat = this.pendingChat;
        const gone = chat?.machineId === machineId && chat.projectId && server.projects[chat.projectId] && !projects[chat.projectId]
          ? { projectId: chat.projectId, hosts: this.chatHosts({ machineId, projectId: chat.projectId }) }
          : null;
        server.projects = projects;
        if (gone) this.#projectGone(machineId, gone.projectId, gone.hosts);
        for (const t of Object.values(threads)) this.#applyThread(machineId, t);
        return;
      }
      case "project":
        server.projects[item.project.id] = item.project;
        this.#markShell(machineId, "projects", item.project.id);
        this.#saveShell(machineId);
        return;
      case "project_removed": {
        const removed = server.projects[item.project_id];
        const hosts = removed ? this.chatHosts({ machineId, projectId: item.project_id }) : [];
        delete server.projects[item.project_id];
        this.#markShell(machineId, "projects", item.project_id);
        this.#awaitingClone.delete(key(machineId, item.project_id));
        this.#saveShell(machineId);
        this.#projectGone(machineId, item.project_id, hosts);
        // A cancelled clone was the user's own action; a vanished folder was not.
        if (removed && !removed.clone) {
          toasts.push({ level: "info", message: `${removed.name} was removed from ${this.machineLabel(machineId)}: its folder is no longer there.` });
        }
        return;
      }
      case "thread":
        this.#applyThread(machineId, item.thread);
        this.#saveShell(machineId);
        return;
      case "thread_deleted":
        void this.#deleteThreadState(machineId, item.thread_id).catch((error) => this.#fail(error, "Delete saved draft", machineId));
        this.#saveShell(machineId);
        return;
      case "thread_removed":
        if (server.threads[item.thread_id]) this.#markShell(machineId, "threads", item.thread_id);
        delete server.threads[item.thread_id];
        this.#threadOrder.remove(key(machineId, item.thread_id));
        this.#saveShell(machineId);
        return;
      case "clone_finished":
        if (this.#awaitingClone.delete(key(machineId, item.project_id))) {
          this.view = "inbox";
          void this.openThread(machineId, item.thread_id).then(() => this.focusComposer());
        }
        return;
      case "synced":
        server.synced = true;
        this.#saveShell(machineId);
        return;
    }
  }

  /**
   * A project left `machineId` (a cancelled clone, or its folder is gone).
   * A new-chat draft on it moves to another usable checkout of the same
   * repository (`hosts`, read before the removal), else to no project, and
   * device-local navigation stops naming it. Draft text is kept.
   */
  #projectGone(machineId: string, projectId: string, hosts: ChatHost[]): void {
    if (this.settingsRepository?.machineId === machineId && this.settingsRepository.projectId === projectId) this.settingsRepository = null;
    if (this.tasksProject?.machineId === machineId && this.tasksProject.projectId === projectId) this.tasksProject = null;
    const chat = this.pendingChat;
    if (!chat || chat.threadId || chat.sending || chat.machineId !== machineId || chat.projectId !== projectId) return;
    chat.projectId = null;
    chat.worktree = false;
    chat.base = null;
    const next = hosts.find(host => host.projectId && !(host.machineId === machineId && host.projectId === projectId) && this.chatHostUsable(host));
    if (next) void this.chooseChatProject(next.machineId, next.projectId);
  }

  /** The newest row already seen on any of the independently arriving streams. */
  #latestThread(machineId: string, threadId: string): ThreadSummary | null {
    const threadKey = key(machineId, threadId);
    const candidates = [
      this.servers[machineId]?.threads[threadId],
      this.#archivedRows.get(threadKey),
      this.open?.key === threadKey ? this.open.snapshot.thread : null,
      this.opening?.key === threadKey ? this.opening.summary : null,
    ];
    let latest: ThreadSummary | null = null;
    for (const thread of candidates) if (thread && (!latest || thread.revision > latest.revision)) latest = thread;
    return latest;
  }

  /** Applies a thread row from any source; an older revision never replaces a newer one. */
  #applyThread(machineId: string, thread: ThreadSummary, previousSnapshot?: ThreadSummary): void {
    const threadKey = key(machineId, thread.id);
    if (this.#deletedThreads.has(threadKey)) return;
    const latest = this.#latestThread(machineId, thread.id);
    if (latest && latest.revision > thread.revision) return;
    const open = this.open;
    // Capture transition inputs before reconciling a row shared with the inbox.
    const previous = open?.key === threadKey ? { ...(previousSnapshot ?? open.snapshot.thread) } : null;
    const openBinding = open?.key === threadKey ? open.snapshot.thread.binding_id : undefined;
    if (thread.binding_id) void this.#composerDrafts.associate(`${key(machineId, thread.id)}#`).catch(() => {});
    const server = this.servers[machineId];
    if (server) {
      const current = server.threads[thread.id];
      if (!current || current.revision <= thread.revision) {
        if (thread.state === "archived") {
          if (current) this.#markShell(machineId, "threads", thread.id);
          delete server.threads[thread.id];
          this.#threadOrder.remove(key(machineId, thread.id));
        } else {
          if (this.#threadOrder.observe({ key: key(machineId, thread.id), thread })) this.#inboxOrderRevision++;
          if (!current) server.threads[thread.id] = thread;
          if (!current || reconcileThreadSummary(current, thread)) this.#markShell(machineId, "threads", thread.id);
        }
      }
    }
    if (thread.state === "archived") this.#archivedRows.set(threadKey, thread);
    else this.#archivedRows.delete(threadKey);
    if (this.opening?.key === threadKey) {
      if (this.opening.summary) reconcileThreadSummary(this.opening.summary, thread);
      else this.opening.summary = thread;
    }
    if (open?.key === threadKey && previous) {
      const switched = openBinding !== thread.binding_id;
      reconcileThreadSummary(open.snapshot.thread, thread);
      if (!openBinding && thread.binding_id) this.#pendingSends = moveSends(this.#pendingSends, `${open.key}#`, `${open.key}#${thread.binding_id}`);
      this.#reconcileOptimistic(open);
      if (open.workspace?.git == null && (JSON.stringify(previous.git) !== JSON.stringify(thread.git) || previous.workspace.branch !== thread.workspace.branch)) {
        void this.refreshWorkspaceGit();
      }
      // A first binding has no earlier conversation to read: the stream
      // delivers all of its items, in order. Fetching a history page here
      // would put that page ahead of older items a lagging stream delivers
      // after it.
      if (switched) this.#bindingSwitched(open, openBinding !== null);
      // Opening an already-settled snapshot is not a lifecycle transition.
      // Only a newer authoritative row can advance an inbox selection.
      if (thread.revision > previous.revision && (
        (thread.state === "archived" && previous.state !== "archived") ||
        (thread.settlement.settled && !previous.settlement.settled)
      )) void this.#advanceSelection(open);
    }
  }

  /**
   * The thread's conversation is another binding now (a branch): the old
   * transcript, its drafts, tree and native editor text no longer apply.
   * With `reload`, the new binding's transcript is read afresh; items the
   * stream delivers meanwhile are kept. Without it, a snapshot already
   * holds that transcript.
   */
  #bindingSwitched(open: OpenThread, reload: boolean): void {
    const binding = open.snapshot.thread.binding_id;
    open.drafts = [];
    open.liveOrder = liveOrder();
    open.notices = [];
    // Only a branch made here prefills the new conversation.
    const branchText = open.branchText;
    open.editorText = branchText && branchText.bindingId === binding ? { text: branchText.text } : null;
    open.branchText = null;
    open.tree = null;
    open.commands = null;
    if (open.view?.bindingId === binding) open.view = null;
    if (!reload) return;
    open.snapshot.items = timelineItems(open.snapshot.items.filter((i) => i.binding_id === binding && i.on_path));
    open.snapshot.before = null;
    // Marks named the old binding's prompts.
    open.snapshot.turns = [];
    if (!binding) return;
    clientCall(open.machineId, { command: "threads.binding_history", thread_id: open.id, binding_id: binding, before: null, limit: null })
      .then(({ result }) => {
        if (this.open !== open || open.snapshot.thread.binding_id !== binding) return;
        const have = new Set(result.items.map((i) => i.id));
        open.snapshot.items = timelineItems([...result.items, ...open.snapshot.items.filter((i) => !have.has(i.id))]);
        open.snapshot.before = result.before ?? null;
      })
      .catch((err) => this.#fail(err, "Branch transcript", open.machineId));
  }

  // -------------------------------------------------------------------------
  // Errors
  // -------------------------------------------------------------------------

  /**
   * Reports a failed call. `thing` names what a revision guarded, for the
   * stale message. Returns whether the failure was a stale revision.
   */
  #fail(err: unknown, context: string, machineId: string, thing?: string): boolean {
    if (err instanceof UiError) {
      const label = this.machineLabel(machineId);
      if (err.class === "conflict" && err.code === "revision.stale") {
        toasts.push({
          level: "warning",
          message: `${thing ?? "It"} changed on ${label} since you opened it. Showing the latest; your change wasn't applied.`,
        });
        return true;
      }
      if (err.code === "command.result_expired") {
        toasts.push({ level: "info", message: `${context}: It finished, but its result is no longer available.` });
        return false;
      }
      if (err.class === "unavailable" && err.code === "machine.offline") {
        toasts.push({ level: "error", message: `${context}: ${label} is not connected.`, detail: `${err.class}/${err.code}` });
        return false;
      }
      if (err.class === "unavailable" && err.code === "machine.removed") {
        toasts.push({ level: "error", message: `${context}: ${label} was removed.`, detail: `${err.class}/${err.code}` });
        return false;
      }
    }
    toasts.error(err, context);
    return false;
  }

  // -------------------------------------------------------------------------
  // Machine registry
  // -------------------------------------------------------------------------

  #upsertMachine(view: MachineView): void {
    const idx = this.machines.findIndex((m) => m.machine.id === view.machine.id);
    if (idx >= 0) this.machines[idx] = view;
    else this.#syncMachines([...this.machines, view]);
  }

  async updateMachine(machineId: string, label: string): Promise<boolean> {
    try {
      this.#upsertMachine(await machineUpdate(machineId, label));
      return true;
    } catch (err) {
      toasts.error(err, "Edit machine");
      return false;
    }
  }

  async reconnectMachine(machineId: string): Promise<void> {
    try {
      await machineReconnect(machineId);
    } catch (err) {
      toasts.error(err, "Reconnect");
    }
  }

  async rescan(machineId: string): Promise<void> {
    try {
      await clientCall(machineId, { command: "server.rescan" });
    } catch (err) {
      this.#fail(err, "Rescan", machineId);
    }
  }

  // -------------------------------------------------------------------------
  // Settings
  // -------------------------------------------------------------------------

  /** Keeps `settings[machineId]` live while held; returns the release. */
  watchSettings(machineId: string): () => void {
    let watch = this.#settingsWatch.get(machineId);
    if (!watch) {
      const created = { count: 0, stream: null as number | null };
      watch = created;
      this.#settingsWatch.set(machineId, created);
      void this.#openStream(machineId, { stream: "settings" }, (ev) =>
        this.#items(machineId, ev, "Settings", (item) => {
          if (item.stream === "settings") this.#applySettings(machineId, item.item);
        }),
      ).then((id) => {
        if (this.#settingsWatch.get(machineId) === created) created.stream = id;
        else if (id !== null) this.#closeStream(machineId, id);
      });
    }
    watch.count += 1;
    const held = watch;
    return () => {
      held.count -= 1;
      if (held.count > 0 || this.#settingsWatch.get(machineId) !== held) return;
      this.#settingsWatch.delete(machineId);
      if (held.stream !== null) this.#closeStream(machineId, held.stream);
    };
  }


  #applySettings(machineId: string, settings: Settings): void {
    const current = this.settings[machineId];
    if (!current || current.revision <= settings.revision) {
      this.settings[machineId] = settings;
    }
  }

  /** Throws `UiError`. Reads a machine's settings once, without a stream. */
  async readSettings(machineId: string): Promise<Settings> {
    return this.settings[machineId] ?? (await clientCall(machineId, { command: "settings.get" })).result;
  }

  async patchSettings(machineId: string, patch: SettingsPatch, context = "Settings"): Promise<GuardedOutcome> {
    const current = this.settings[machineId];
    try {
      const { result } = await clientCall(machineId, { command: "settings.patch", patch }, current?.revision ?? null);
      this.#applySettings(machineId, result);
      return "ok";
    } catch (err) {
      return this.#fail(err, context, machineId, "Settings") ? "stale" : "failed";
    }
  }

  #applyPreferences(machineId: string, snapshot: PreferencesSnapshot): void {
    const current = this.preferences[machineId];
    if (!current || BigInt(current.revision) <= BigInt(snapshot.revision)) this.preferences[machineId] = snapshot;
  }

  async readPreferences(machineId: string): Promise<PreferencesSnapshot | null> {
    const server = this.servers[machineId];
    const generation = server?.generation;
    const watch = this.#preferencesWatch.get(machineId);
    const acquisition = watch?.acquisition;
    const { result } = await clientCall(machineId, { command: "preferences.get" });
    if (this.servers[machineId] !== server || server?.generation !== generation
      || this.#preferencesWatch.get(machineId) !== watch || watch?.acquisition !== acquisition) return null;
    this.#applyPreferences(machineId, result);
    return result;
  }

  /** Null means machine or caller ownership changed, not that a dispatched write rolled back. */
  async applyPreferences(machineId: string, scope: PreferenceScope, edits: PreferenceEdit[], context = "Preferences", isCurrent?: () => boolean): Promise<GuardedOutcome | null> {
    if (isCurrent?.() === false) return null;
    if (!this.isConnected(machineId)) {
      toasts.error("Connect to this machine before saving. No preference was changed.", context);
      return "failed";
    }
    const current = this.preferences[machineId];
    if (!current || !this.preferencesCurrent(machineId)) {
      toasts.error("Load current preference updates before saving. No preference was changed.", context);
      return "failed";
    }
    const server = this.servers[machineId];
    const generation = server?.generation;
    const watch = this.#preferencesWatch.get(machineId);
    const acquisition = watch?.acquisition;
    const owned = () => this.servers[machineId] === server && server?.generation === generation
      && this.#preferencesWatch.get(machineId) === watch && watch?.acquisition === acquisition;
    try {
      const { result } = await clientCall(machineId, { command: "preferences.apply", request: { expected: current.revision, scope, edits } });
      if (!owned()) return null;
      this.#applyPreferences(machineId, result);
      return isCurrent?.() === false ? null : "ok";
    } catch (error) {
      if (!owned()) return null;
      // A failed projection can follow a durable desired write. Read its honest
      // pending state before offering another edit; never pretend it rolled back.
      try { await this.readPreferences(machineId); } catch { /* The original failure remains visible. */ }
      if (!owned() || isCurrent?.() === false) return null;
      return this.#fail(error, context, machineId, "Settings") ? "stale" : "failed";
    }
  }

  preferencesCurrent(machineId: string): boolean {
    return this.isConnected(machineId) && this.preferencesStatus[machineId]?.state === "live" && !!this.preferences[machineId];
  }

  #openPreferencesWatch(machineId: string, watch: PreferencesWatch): void {
    if (!this.isConnected(machineId) || watch.acquisition || watch.count <= 0) return;
    const acquisition = { stream: null as number | null };
    watch.acquisition = acquisition;
    this.preferencesStatus[machineId] = { state: "loading", message: "" };
    const owned = () => this.#preferencesWatch.get(machineId) === watch && watch.acquisition === acquisition;
    const failed = (message: string) => {
      if (!owned()) return;
      watch.acquisition = null;
      this.preferencesStatus[machineId] = { state: "failed", message };
      if (acquisition.stream !== null) this.#closeStream(machineId, acquisition.stream);
    };
    void streamRouter.open(machineId, { stream: "preferences" }, event => {
      if (!owned()) return;
      if (event.kind === "items") {
        for (const item of event.items) {
          if (item.stream !== "preferences") continue;
          if (this.preferencesStatus[machineId]?.state !== "live") {
            this.preferences[machineId] = item.item;
            this.preferencesStatus[machineId] = { state: "live", message: "" };
          } else this.#applyPreferences(machineId, item.item);
        }
      } else if (event.kind === "ended") {
        failed(event.end.reason === "failed" ? event.end.error.message : "Preference updates stopped.");
        this.#items(machineId, event, "Preferences", () => {});
      } else {
        failed("Preference updates were interrupted.");
      }
    }, error => {
      if (!owned()) return;
      failed(error instanceof Error ? error.message : "Could not load preference updates.");
      this.#fail(error, "Open stream", machineId);
    }).then(id => {
      if (owned()) {
        if (id === null) failed("Could not load preference updates.");
        else acquisition.stream = id;
      } else if (id !== null) this.#closeStream(machineId, id);
    });
  }

  retryPreferences(machineId: string): void {
    const watch = this.#preferencesWatch.get(machineId);
    if (watch && !watch.acquisition) this.#openPreferencesWatch(machineId, watch);
  }

  watchPreferences(machineId: string): () => void {
    let watch = this.#preferencesWatch.get(machineId);
    if (!watch) {
      watch = { count: 0, acquisition: null };
      this.#preferencesWatch.set(machineId, watch);
    }
    watch.count += 1;
    this.#openPreferencesWatch(machineId, watch);
    const held = watch;
    let released = false;
    return () => {
      if (released) return;
      released = true;
      held.count -= 1;
      if (held.count > 0 || this.#preferencesWatch.get(machineId) !== held) return;
      this.#preferencesWatch.delete(machineId);
      delete this.preferencesStatus[machineId];
      const stream = held.acquisition?.stream;
      held.acquisition = null;
      if (stream != null) this.#closeStream(machineId, stream);
    };
  }

  // -------------------------------------------------------------------------
  // Projects
  // -------------------------------------------------------------------------

  /** Throws `UiError`: the folder browser shows it inline. */
  async listFolders(machineId: string, path: string): Promise<FolderListing> {
    return (await clientCall(machineId, { command: "fs.list_folders", path })).result;
  }

  /** Throws `UiError`: the new-thread dialog shows it in the branch menu. */
  async listBranches(machineId: string, projectId: string): Promise<ProjectBranches> {
    return (await clientCall(machineId, { command: "projects.branches", project_id: projectId })).result;
  }

  /** Throws `UiError`: the lookup step shows it inline. */
  async lookupSource(machineId: string, origin: string, account: string, repository: string): Promise<RepositoryInfo> {
    return (await clientCall(machineId, { command: "sources.lookup", origin, account, repository })).result;
  }

  /**
   * Projects being added, shown in the sidebar before the server answers.
   * Their id is client-owned and never sent to the server; the row has no
   * Cancel or Retry until the server's own row replaces it.
   */
  pendingProjects = $state<{ id: string; machineId: string; name: string }[]>([]);

  /**
   * Adds a project. A pending row shows at once; it is replaced by the
   * server's row on success and removed (with the error) on failure. A folder
   * opens its new thread at once; a clone returns the project with
   * `clone: running`, and its thread opens on `clone_finished`.
   */
  async addProject(machineId: string, source: ProjectSource, settings: ThreadSettings): Promise<ProjectAdded | null> {
    const location = source.kind === "local_folder" ? source.path : source.destination || (source.kind === "git_url" ? source.url : "");
    const name = location.replace(/[\\/]+$/, "").split(/[\\/:]/).at(-1)?.replace(/\.git$/, "") || "New project";
    const pending = { id: crypto.randomUUID(), machineId, name };
    this.pendingProjects = [...this.pendingProjects, pending];
    try {
      const { result } = await clientCall(machineId, { command: "projects.add", source, settings });
      this.pendingProjects = this.pendingProjects.filter(value => value.id !== pending.id);
      const server = this.servers[machineId];
      if (server) {
        server.projects[result.project.id] = result.project;
        this.#markShell(machineId, "projects", result.project.id);
      }
      if (result.thread) {
        this.#applyThread(machineId, result.thread);
        this.view = "inbox";
        await this.openThread(machineId, result.thread.id);
        this.focusComposer();
      } else {
        this.#awaitingClone.add(key(machineId, result.project.id));
      }
      return result;
    } catch (err) {
      this.pendingProjects = this.pendingProjects.filter(value => value.id !== pending.id);
      this.#fail(err, "New project", machineId);
      return null;
    }
  }

  /** The row shows a running clone at once; a refused retry restores its failure with a notice. */
  async retryClone(machineId: string, projectId: string): Promise<void> {
    const server = this.servers[machineId];
    const project = server?.projects[projectId];
    const previous = project?.clone ? $state.snapshot(project.clone) : null;
    const pending: CloneProgress = { state: "running", detail: "Retrying…", percent: null };
    if (project) project.clone = pending;
    try {
      const { result } = await clientCall(machineId, { command: "projects.retry_clone", project_id: projectId });
      if (this.servers[machineId] === server && server) {
        server.projects[result.id] = result;
        this.#markShell(machineId, "projects", result.id);
      }
      this.#awaitingClone.add(key(machineId, projectId));
    } catch (err) {
      // Only revert our own projection; a streamed row is newer.
      const current = server?.projects[projectId];
      if (current?.clone && current.clone.state === "running" && current.clone.detail === pending.detail && previous) current.clone = previous;
      this.#fail(err, "Retry clone", machineId);
    }
  }

  /** The row leaves at once; a refused cancel brings it back with a notice. */
  async cancelClone(machineId: string, projectId: string): Promise<void> {
    const server = this.servers[machineId];
    const project = server?.projects[projectId] ? $state.snapshot(server.projects[projectId]) : null;
    if (server) delete server.projects[projectId];
    try {
      await clientCall(machineId, { command: "projects.cancel_clone", project_id: projectId });
      this.#awaitingClone.delete(key(machineId, projectId));
      if (server) this.#markShell(machineId, "projects", projectId);
    } catch (err) {
      if (project && server && this.servers[machineId] === server && !server.projects[projectId]) server.projects[projectId] = project;
      this.#fail(err, "Cancel clone", machineId);
    }
  }

  // -------------------------------------------------------------------------
  // Threads
  // -------------------------------------------------------------------------

  #refreshChatDefaults(machineId: string): void {
    const chat = this.pendingChat;
    if (!chat || chat.machineId !== machineId || chat.switching || chat.sending || chat.threadId) return;
    const defaults = this.#chatDefaults.get(chat);
    if (!defaults) return;
    const catalog = this.servers[machineId]?.info?.model_catalogs?.[chat.settings.profile ?? "default"] ?? null;
    const next = chatSettingsForCatalog(chat.settings, catalog, defaults.choices,
      defaults.awaitingCatalog || (!defaults.choices.model && !chat.settings.model));
    chat.settings.model = next.model;
    chat.settings.thinking = next.thinking;
    chat.settings.prewalk = next.prewalk;
    defaults.awaitingCatalog = !catalog || (!catalog.fetched_ms && catalog.models.length === 0);
  }

  /** Hosts a new draft may start on, best first: this device, then by display name, so
   *  discovery order never decides. A project (any checkout of it) limits them to the
   *  machines holding its repository; `null` (No project) admits every machine. */
  chatHosts(project: { machineId: string; projectId: string } | null): ChatHost[] {
    const hosts: ChatHost[] = project
      ? (groupProjects(this.projects).find(group => group.members.some(member => member.machineId === project.machineId && member.project.id === project.projectId))?.members ?? [])
        // The named checkout leads its machine's other checkouts of the same repository.
        .sort((a, b) => Number(b.project.id === project.projectId && b.machineId === project.machineId) - Number(a.project.id === project.projectId && a.machineId === project.machineId))
        .map(member => ({ machineId: member.machineId, projectId: member.project.id }))
      : this.machines.map(view => ({ machineId: view.machine.id, projectId: null }));
    const collator = new Intl.Collator(undefined, { sensitivity: "base", numeric: true });
    return hosts.sort((a, b) => Number(b.machineId === THIS_DEVICE) - Number(a.machineId === THIS_DEVICE)
      || collator.compare(this.machineLabel(a.machineId), this.machineLabel(b.machineId))
      || (a.machineId < b.machineId ? -1 : a.machineId > b.machineId ? 1 : 0));
  }

  /** Whether a draft can start on this host now. */
  chatHostUsable(host: ChatHost): boolean {
    return this.isConnected(host.machineId) && !(host.projectId && this.project(host.machineId, host.projectId)?.clone);
  }

  /** The host a new draft defaults to: the best usable one, or null when none can run it. */
  defaultChatHost(project: { machineId: string; projectId: string } | null): ChatHost | null {
    return this.chatHosts(project).find(host => this.chatHostUsable(host)) ?? null;
  }

  async beginChat(machineId: string, projectId: string | null = null): Promise<boolean> {
    const selection = this.#selectionRevision;
    const generation = this.servers[machineId]?.generation;
    if (this.closing || !this.isConnected(machineId)) return false;
    const machineSettings = await this.readSettings(machineId);
    if (this.closing || !this.isConnected(machineId) || selection !== this.#selectionRevision || generation !== this.servers[machineId]?.generation) return false;
    this.#applySettings(machineId, machineSettings);
    const profile = machineSettings.omp?.default_profile ?? "default";
    // Settings can arrive before ServerInfo; reconcile again when its catalog arrives.
    const catalog = this.servers[machineId]?.info?.model_catalogs?.[profile] ?? null;
    this.closeThread();
    this.pendingChat = {
      machineId, key: `${machineId}/new-chat#`, threadId: null, sending: false, switching: false,
      setup: null,
      projectId, worktree: !!projectId && !!this.project(machineId, projectId)?.is_git && machineSettings.default_workspace !== "checkout", base: null,
      settings: newChatSettings(profile, catalog),
    };
    this.#chatDefaults.set(this.pendingChat, {
      choices: { model: false, thinking: false },
      awaitingCatalog: !catalog || (!catalog.fetched_ms && catalog.models.length === 0),
    });
    this.view = "inbox";
    this.focusComposer();
    return true;
  }

  async setChatMachine(machineId: string): Promise<boolean> {
    const chat = this.pendingChat;
    if (!chat || chat.sending || chat.switching || chat.threadId || this.closing || !this.isConnected(machineId)) return false;
    if (chat.machineId === machineId) return true;
    const previous = chat.machineId;
    const generation = this.servers[machineId]?.generation;
    chat.switching = true;
    chat.machineId = machineId;
    try {
      const machineSettings = await this.readSettings(machineId);
      if (this.pendingChat !== chat || this.closing || !this.isConnected(machineId) || generation !== this.servers[machineId]?.generation) {
        chat.machineId = previous;
        return false;
      }
      this.#applySettings(machineId, machineSettings);
      const profile = machineSettings.omp?.default_profile ?? "default";
      const catalog = this.servers[machineId]?.info?.model_catalogs?.[profile] ?? null;
      const defaults = this.#chatDefaults.get(chat);
      // Explicit valid choices survive; untouched defaults follow the destination host.
      chat.settings = chatSettingsForCatalog({ ...chat.settings, profile }, catalog,
        defaults?.choices ?? { model: true, thinking: true }, true);
      if (defaults) defaults.awaitingCatalog = !catalog || (!catalog.fetched_ms && catalog.models.length === 0);
      chat.projectId = null;
      chat.worktree = false;
      chat.base = null;
      return true;
    } catch (error) {
      chat.machineId = previous;
      this.#fail(error, "Change chat machine", machineId);
      return false;
    } finally {
      chat.switching = false;
    }
  }

  async chooseChatProject(machineId: string, projectId: string | null): Promise<boolean> {
    const chat = this.pendingChat;
    if (!chat) return this.beginChat(machineId, projectId);
    if (chat.sending || chat.switching || chat.threadId) return false;
    if (chat.machineId !== machineId && !await this.setChatMachine(machineId)) return false;
    if (this.pendingChat !== chat) return false;
    chat.projectId = projectId;
    chat.worktree = !!projectId && !!this.project(machineId, projectId)?.is_git && this.settings[machineId]?.default_workspace !== "checkout";
    chat.base = null;
    this.focusComposer();
    return true;
  }


  async #sendPendingChat(text: string, images: ImageAttachment[]): Promise<boolean> {
    const chat = this.pendingChat;
    if (!chat || chat.sending || chat.switching || this.closing || !this.isConnected(chat.machineId) || (!text.trim() && !images.length)) return false;
    this.#refreshChatDefaults(chat.machineId);
    if (noliCommand(text) || editorCommand(text, editors.available(chat.machineId !== THIS_DEVICE, this.servers[chat.machineId]?.info?.terminal_editors))) {
      toasts.push({ level: "warning", message: "Send a message before using thread or workspace commands. Your draft has been kept." });
      return false;
    }
    if (this.servers[chat.machineId]?.info?.agents.some(agent => agent.id === "omp" && agent.state === "not_installed")) {
      this.ompSetup = { machineId: chat.machineId };
      return false;
    }
    const draft = this.composerDraft(chat.key);
    if (draft.loading) return false;
    const operation = this.#beginOptimisticSend(text, images, "prompt", draft);
    let sent = false;
    const selectionRevision = this.#selectionRevision;
    const generation = this.servers[chat.machineId]?.generation;
    chat.sending = true;
    const baseLabel = chat.base?.replace(/^refs\/(?:heads\/|remotes\/)/, "") ?? this.project(chat.machineId, chat.projectId ?? "")?.default_branch ?? "default branch";
    const creationTitle = chat.worktree ? `Creating worktree from ${baseLabel}` : "Creating thread";
    chat.setup = {
      phase: chat.threadId ? "opening" : "creating",
      title: (text.trim().split(/\r?\n/, 1)[0] ?? "").replace(/\s+/g, " ").slice(0, 60) || "Image attachment",
      text, images, sendId: operation.send.id, error: null,
      steps: [
        ...(!chat.threadId ? [{ phase: "creating" as const, title: creationTitle, startedMs: performance.now(), endedMs: null }] : []),
        { phase: "opening", title: "Opening thread", startedMs: chat.threadId ? performance.now() : null, endedMs: null },
        { phase: "sending", title: "Sending prompt", startedMs: null, endedMs: null },
      ],
    };
    const setup = chat.setup;
    const advance = (phase: "opening" | "sending") => {
      const now = performance.now();
      const previous = setup.steps.find(step => step.phase === setup.phase);
      if (previous && setup.phase !== phase && previous.endedMs === null) previous.endedMs = now;
      setup.phase = phase;
      const next = setup.steps.find(step => step.phase === phase);
      if (next) next.startedMs = now;
    };
    try {
      if (!await this.composerDraftReady(draft) || this.pendingChat !== chat || this.view !== "inbox" || this.closing ||
        selectionRevision !== this.#selectionRevision || generation !== this.servers[chat.machineId]?.generation || !this.isConnected(chat.machineId)) return false;
      if (operation.send.cancelled) { operation.accept(null); sent = true; return true; }
      if (!chat.threadId) {
        const { result } = await clientCall(chat.machineId, { command: "threads.create", project_id: chat.projectId, settings: chat.settings, worktree: chat.worktree, base: chat.worktree ? chat.base : null, title: null });
        const created = setup.steps.find(step => step.phase === "creating");
        if (created) created.endedMs = performance.now();
        chat.threadId = result.id;
        this.#applyThread(chat.machineId, result);
        if (operation.send.cancelled) { operation.accept(null); sent = true; return true; }
      }
      const threadPrefix = `${key(chat.machineId, chat.threadId)}#`;
      const targetKey = chat.key.startsWith(threadPrefix) ? chat.key : threadPrefix;
      if (chat.key !== targetKey) {
        try { await this.#composerDrafts.move(draft, targetKey); }
        finally {
          this.#pendingSends = moveSends(this.#pendingSends, chat.key, targetKey);
          chat.key = targetKey;
        }
      }
      // Navigation wins: keep the saved draft, but never send into a replaced view.
      if (this.pendingChat !== chat || this.view !== "inbox" || this.closing || !this.isConnected(chat.machineId) ||
        selectionRevision !== this.#selectionRevision || generation !== this.servers[chat.machineId]?.generation) return false;
      const selection = this.#selectionRevision + 1;
      advance("opening");
      await this.openThread(chat.machineId, chat.threadId, chat);
      const opened = setup.steps.find(step => step.phase === "opening");
      if (opened) opened.endedMs = performance.now();
      if (this.opening?.error) throw new Error(this.opening.error);
      if (selection !== this.#selectionRevision || this.view !== "inbox" || this.closing) return false;
      // `openThread` resolves once the stream is registered; its snapshot installs
      // `open` later. The selection (opening, then open) is the identity to keep.
      const selected = key(chat.machineId, chat.threadId);
      const prepared = await prepareThreadReferences(text, chat.machineId, chat.threadId, () => this.selectedKey === selected && this.#selectionRevision === selection && !this.closing);
      if (prepared.capturedOnly.length) toasts.push({ level: "warning", message: `Live access unavailable—captured excerpt included: ${prepared.capturedOnly.join(", ")}` });
      const delivered = formatContextDelivery(prepared.text);
      if (operation.send.cancelled) { operation.accept(null); sent = true; return true; }
      operation.send.dispatched = true;
      advance("sending");
      await clientCall(chat.machineId, { command: "turns.send", turn_id: operation.send.id, thread_id: chat.threadId, text: delivered, context_source: delivered === prepared.text ? null : prepared.text, images, delivery: "prompt" });
      const sending = setup.steps.find(step => step.phase === "sending");
      if (sending) sending.endedMs = performance.now();
      operation.accept(null);
      if (this.open?.id === chat.threadId && this.open.machineId === chat.machineId) this.#reconcileOptimistic(this.open);
      sent = true;
      return true;
    } catch (error) {
      const open = this.open;
      if (open?.machineId === chat.machineId && open.id === chat.threadId && open.snapshot.items.some(item => item.turn_id === setup.sendId && item.body.kind === "prompt")) {
        operation.accept(null);
        this.#reconcileOptimistic(open);
        sent = true;
        return true;
      }
      this.#fail(error, "Send", chat.machineId);
      setup.error = error instanceof Error ? error.message : String(error);
      const failed = setup.steps.find(step => step.phase === setup.phase);
      if (failed) failed.endedMs = performance.now();
      return false;
    } finally {
      if (!sent && !operation.send.cancelled && !setup.error && this.pendingChat === chat) {
        setup.error = this.isConnected(chat.machineId) ? "Setup stopped before the prompt was sent. Try again." : `${this.machineLabel(chat.machineId)} disconnected during setup. Reconnect and try again.`;
        const stopped = setup.steps.find(step => step.phase === setup.phase);
        if (stopped) stopped.endedMs = performance.now();
      }
      if (!sent) operation.fail();
      chat.sending = false;
      if (sent || operation.send.cancelled) {
        chat.setup = null;
        if (this.pendingChat === chat && this.open?.id === chat.threadId && this.open.machineId === chat.machineId) this.pendingChat = null;
      }
    }
  }

  async cancelChatSetup(): Promise<void> {
    const chat = this.pendingChat;
    const prompt = this.timeline.find(item => item.turn_id === chat?.setup?.sendId);
    if (prompt && await this.cancelPending(prompt) && chat) chat.setup = null;
  }

  async retryChatSetup(): Promise<boolean> {
    const chat = this.pendingChat;
    if (!chat?.setup?.error || chat.sending) return false;
    const draft = this.composerDraft(chat.key);
    // Failure restores the prompt when safe. Retry the recoverable draft, never
    // discard text the user has edited since that failure.
    return this.#sendPendingChat(draft.text, draft.images);
  }


  /**
   * Selects a thread (an inbox thread, or an archived one read-only) and
   * opens its `thread` stream. The selection is shown at once as `opening`
   * and the previous thread is closed, so nothing on screen or in a command
   * still refers to it; the stream's snapshot installs the thread as `open`.
   * On an offline machine the cached transcript is installed instead, and its
   * stream opens on reconnect.
   * `summary` names a thread the inbox does not hold (an archived one).
   */
  async openThread(machineId: string, threadId: string, pending: PendingChat | null = null, summary: ThreadSummary | null = null): Promise<void> {
    this.#selectionRevision++;
    this.pendingChat = pending;
    const k = key(machineId, threadId);
    // A failed opening is retried by selecting it again.
    if (this.opening ? this.opening.key === k && this.opening.error === null : this.open?.key === k) return;
    this.#closeThreadStreams();
    const streams: ThreadStreams = { machineId, threadId, thread: null, workspace: null };
    // Newest known row, read before the installed thread (a freshness source) is cleared.
    const known = this.#latestThread(machineId, threadId);
    this.#threadStreams = streams;
    this.#captureThread();
    this.open = null;
    const opening: OpeningThread = { machineId, id: threadId, key: k, summary: summary && (!known || summary.revision > known.revision) ? summary : known, error: null };
    this.opening = opening;
    // `this.opening` is reactive state: its proxy, not `opening`, is what later reads see.
    const current = this.opening;
    const failed = (error: string) => { if (this.opening === current && this.#threadStreams === streams) current.error = error; };
    if (!this.isConnected(machineId)) {
      // An unsaved transcript (left within its save delay) is newer than storage.
      const cached = this.#unsavedThreads.get(k) ?? await threadCache.loadThread(machineId, threadId);
      if (this.#threadStreams !== streams) return;
      // Reconnected while reading: the live snapshot is moments away.
      if (cached && !this.isConnected(machineId)) {
        this.#installCached(streams, cached);
        return;
      }
    }
    await this.#openThreadStream(streams, failed);
  }

  async #openThreadStream(streams: ThreadStreams, failed: (error: string) => void): Promise<void> {
    const { machineId, threadId } = streams;
    streams.thread = "opening";
    const id = await this.#openStream(machineId, { stream: "thread", thread_id: threadId, after: null }, (ev) => {
      if (this.#threadStreams !== streams) return;
      if (ev.kind === "ended") failed(ev.end.reason === "failed" ? ev.end.error.message : "The thread stopped updating before it loaded.");
      this.#items(machineId, ev, "Thread updates", (item) => {
        if (item.stream === "thread") this.#applyThreadItem(streams, item.item);
      });
    }, (error) => failed(error instanceof Error ? error.message : String(error)));
    if (this.#threadStreams !== streams) {
      if (id !== null) this.#closeStream(machineId, id);
      return;
    }
    streams.thread = id;
  }

  #closeThreadStreams(): void {
    const streams = this.#threadStreams;
    this.#threadStreams = null;
    if (!streams) return;
    this.#invalidateGit(key(streams.machineId, streams.threadId));
    if (typeof streams.thread === "number") this.#closeStream(streams.machineId, streams.thread);
    if (typeof streams.workspace === "number") this.#closeStream(streams.machineId, streams.workspace);
  }

  #applyThreadItem(streams: ThreadStreams, item: ThreadItem): void {
    const { machineId, threadId } = streams;
    const k = key(machineId, threadId);
    if (item.type !== "deleted" && this.#deletedThreads.has(k)) return;
    const open = this.open?.key === k ? this.open : null;
    switch (item.type) {
      case "deleted":
        void this.#deleteThreadState(machineId, threadId).catch((error) => this.#fail(error, "Delete saved draft", machineId));
        return;
      case "snapshot": {
        const received = item.snapshot;
        const latest = this.#latestThread(machineId, threadId);
        const snapshot = latest && latest.revision > received.thread.revision ? { ...received, thread: latest } : received;
        const previousThread = snapshot !== received ? snapshot.thread : open?.snapshot.thread;
        if (open) {
          // A durable stream started over: replace the thread wholesale.
          const previous = open.snapshot.thread.binding_id;
          // Earlier pages already loaded (or cached) stay browsable when the new window continues them.
          const earlier = this.#earlierItems(open.snapshot, snapshot);
          snapshot.items = timelineItems(earlier ? [...earlier.items, ...snapshot.items] : snapshot.items);
          rawRoster(snapshot.live);
          open.snapshot = earlier ? { ...snapshot, before: earlier.before } : snapshot;
          open.drafts = [];
          open.liveOrder = liveOrder();
          open.synced = false;
          // The snapshot already holds the new binding's transcript.
          if (previous !== snapshot.thread.binding_id) this.#bindingSwitched(open, false);
        } else {
          this.open = this.#newOpen(machineId, threadId, snapshot);
          if (snapshot.thread.state !== "archived" && snapshot.thread.unread) {
            clientCall(machineId, { command: "threads.mark_read", thread_id: threadId })
              .then(({ result }) => this.#applyThread(machineId, result))
              .catch((err) => this.#fail(err, "Mark read", machineId));
          }
        }
        if (this.pendingChat?.threadId === threadId && this.pendingChat.machineId === machineId) {
          const chat = this.pendingChat;
          const targetKey = `${k}#${snapshot.thread.binding_id ?? ""}`;
          this.#pendingSends = moveSends(this.#pendingSends, chat.key, targetKey);
          chat.key = targetKey;
          if (!chat.sending && !chat.setup?.error) this.pendingChat = null;
        }
        if (this.open?.key === k) {
          observeProgress(this.open.snapshot.live, performance.now());
          this.#saveThread(this.open);
        }
        if (this.opening?.key === k) this.opening = null;
        // A snapshot may lag a command or another stream. Keep the newest row,
        // and reload its transcript if the stale snapshot names an old binding.
        if (snapshot.thread.binding_id !== received.thread.binding_id && this.open?.key === k) this.#bindingSwitched(this.open, true);
        this.#applyThread(machineId, snapshot.thread, previousThread);
        if (this.open?.key === k) this.#reconcileOptimistic(this.open);
        this.childSnapshotRevision++;
        if (item.reason === "initial") this.childReconnectRevision++;
        if (this.#threadStreams === streams && snapshot.thread.state !== "archived" && streams.workspace === null) this.#openWorkspace(streams);
        return;
      }
      case "summary":
        this.#applyThread(machineId, item.thread);
        if (this.#threadStreams === streams && this.open?.key === k && this.open.snapshot.thread.state !== "archived" && streams.workspace === null) {
          this.#openWorkspace(streams);
        }
        return;
      case "queued":
        if (open) {
          open.snapshot.queued = item.queue;
          this.#reconcileOptimistic(open);
          this.#saveThread(open);
        }
        return;
      case "timeline":
        if (open) {
          this.#offerFailedRestore(open, item.item);
          this.#upsertItem(open, item.item);
          this.#reconcileOptimistic(open);
          this.#saveThread(open);
        }
        return;
      case "live_state":
        if (open) {
          open.snapshot.live = rawRoster(item.live);
          this.#reconcileOptimistic(open);
          observeProgress(open.snapshot.live, performance.now());
          open.drafts = [];
          open.liveOrder = liveOrder();
        }
        return;
      case "live":
        if (open) this.#applyLive(open, item.event);
        return;
      case "synced":
        if (open) open.synced = true;
        return;
    }
  }

  #openWorkspace(streams: ThreadStreams): void {
    const { machineId, threadId } = streams;
    streams.workspace = "opening";
    void this.#openStream(machineId, { stream: "workspace", thread_id: threadId }, (ev) => {
      if (this.#threadStreams !== streams) return;
      const threadKey = key(machineId, threadId);
      if (ev.kind !== "items") {
        this.#invalidateGit(threadKey);
        if (this.open?.key === threadKey) this.open.workspace = null;
        if (ev.kind === "ended") streams.workspace = "failed";
      }
      this.#items(machineId, ev, "Workspace changes", (item) => {
        if (item.stream === "workspace" && this.open?.key === threadKey && this.isConnected(machineId)) {
          const previous = this.open.workspace;
          const changed = !previous || workspaceSemanticKey(previous) !== workspaceSemanticKey(item.item);
          if (changed) this.open.workspace = item.item;
          if (this.#gitMutations[threadKey] || this.#gitReconciliations.has(threadKey)) return;
          if (item.item.git != null) {
            this.#invalidateGitRead(threadKey);
            this.#gitStates[threadKey] = item.item.git;
            this.#gitErrors[threadKey] = null;
          } else if (changed) {
            this.#invalidateGitRead(threadKey);
            void this.refreshWorkspaceGit();
          }
        }
      });
    }, () => {
      if (this.#threadStreams === streams) {
        this.#invalidateGit(key(machineId, threadId));
        if (this.open?.key === key(machineId, threadId)) this.open.workspace = null;
      }
    }).then((id) => {
      if (this.#threadStreams === streams) {
        if (streams.workspace === "opening") streams.workspace = id ?? "failed";
      }
      else if (id !== null) this.#closeStream(machineId, id);
    });
  }

  /**
   * The items of `current` older than `next`'s window, when `next` continues
   * them: same binding, and `next` starts at an item `current` holds. A gap
   * between them (or another conversation) keeps nothing.
   */
  #earlierItems(current: ThreadSnapshot, next: ThreadSnapshot): { items: TimelineItem[]; before: string | null } | null {
    const first = next.items[0];
    if (!first || !next.before || current.thread.binding_id !== next.thread.binding_id) return null;
    const at = current.items.findIndex((item) => item.id === first.id);
    return at > 0 ? { items: current.items.slice(0, at), before: current.before ?? null } : null;
  }

  /**
   * Keeps the transcript to the current binding's on-path items: an item
   * that moved off the path (a leaf change) or belongs to another binding
   * leaves it.
   */
  #upsertItem(open: OpenThread, item: TimelineItem): void {
    const items = open.snapshot.items;
    // Ids → positions, kept per transcript array: a streamed item is found without scanning history.
    let index = itemIndexes.get(items);
    if (!index) itemIndexes.set(items, index = new Map(items.map((existing, position) => [existing.id, position])));
    const idx = index.get(item.id) ?? -1;
    // A cancelled prompt never reached the agent; the server also omits it from snapshots.
    const shown = item.on_path && item.binding_id === open.snapshot.thread.binding_id
      && !(item.body.kind === "prompt" && item.body.state === "cancelled");
    if (!shown) {
      if (idx >= 0) open.snapshot.items = timelineItems(items.filter((_, position) => position !== idx));
      return;
    }
    const persistedDraft = item.body.kind === "assistant" && idx >= 0 ? undefined : observeTimelineOrder(open.liveOrder, item, open.drafts);
    if (item.body.kind === "assistant" ? idx < 0 : item.body.kind === "prompt" || item.body.kind === "user_message") open.liveOrderRevision++;
    // One copy per change keeps the transcript replace-on-write (its identity is the render signal).
    const next = items.slice();
    if (idx >= 0) next[idx] = item;
    else next.push(item);
    // Replacing or appending keeps every other position: hand the index to the new array.
    itemIndexes.delete(items);
    if (idx < 0) index.set(item.id, next.length - 1);
    itemIndexes.set(next, index);
    open.snapshot.items = timelineItems(next);
    // Native append order replaces only this response, not newer ended drafts
    // whose history entries are still on the way.
    if (persistedDraft !== undefined) open.drafts = open.drafts.filter(draft => draft.messageId !== persistedDraft);
  }

  /** A message that fails after acceptance (the agent never received it) is
   *  offered back for another send; restoring appends, never replacing a draft.
   *  It restores the user's draft, not the delivered text: the generated
   *  context appendix holds captured data whose links must never become live
   *  references on resend. */
  #offerFailedRestore(open: OpenThread, item: TimelineItem): void {
    const body = item.body;
    // A prompt Noli started itself (a watch wake) is not the human's input to restore.
    if (body.kind !== "prompt" || body.state !== "failed" || body.origin) return;
    const previous = open.snapshot.items.find(current => current.id === item.id);
    if (previous?.body.kind !== "prompt" || (previous.body.state !== "pending" && previous.body.state !== "delivering")) return;
    const draft = this.composerDraft(`${open.key}#${open.snapshot.thread.binding_id ?? ""}`);
    const original = contextDisplayText(body.text);
    const restore = () => {
      this.setComposerText(draft, draft.text ? `${draft.text}\n\n${original}` : original);
      this.setComposerImages(draft, [...draft.images, ...(body.images ?? [])]);
    };
    toasts.push({ level: "error", message: `Message was not delivered${body.error ? `: ${body.error}` : "."}`, action: { label: "Restore message", run: restore } });
  }

  #applyLive(open: OpenThread, ev: LiveEvent): void {
    const live = open.snapshot.live;
    observeLiveOrder(open.liveOrder, ev);
    if (ev.event === "stream_delta" || ev.event === "tool_started" || ev.event === "tool_ended" || ev.event === "stream_ended") open.liveOrderRevision++;
    switch (ev.event) {
      case "task_watches":
        // Watcher publications have no client view.
        return;
      case "process":
        live.process = ev.state;
        live.process_detail = ev.detail ?? null;
        if (ev.state === "exited" || ev.state === "failed" || ev.state === "not_running") {
          live.running_tools = [];
          open.drafts = [];
          open.liveOrder = liveOrder();
        }
        return;
      case "session":
        live.session = ev.session;
        return;
      case "capabilities":
        live.capabilities = ev.available;
        return;
      case "queue":
        live.queue = ev.queue;
        this.#reconcileOptimistic(open);
        return;
      case "stream_started":
        open.drafts = open.drafts.filter((d) => d.messageId !== ev.message_id);
        open.drafts.push({ messageId: ev.message_id, role: ev.role, blocks: [], ended: false });
        return;
      case "stream_delta": {
        let draft = open.drafts.find((d) => d.messageId === ev.message_id);
        if (!draft) {
          draft = { messageId: ev.message_id, role: "assistant", blocks: [], ended: false };
          open.drafts.push(draft);
        }
        const block = draft.blocks[ev.block];
        if (block) block.text += ev.text;
        else draft.blocks[ev.block] = { kind: ev.kind, text: ev.text };
        return;
      }
      case "stream_ended": {
        const draft = open.drafts.find((d) => d.messageId === ev.message_id);
        if (!draft) return;
        draft.ended = true;
        // Nothing worth keeping (e.g. a tool-only message): drop it now.
        if (!draft.blocks.some((b) => b && b.kind !== "tool_arguments" && b.text.length > 0)) {
          open.drafts = open.drafts.filter((d) => d !== draft);
        }
        return;
      }
      case "tool_started": {
        const idx = live.running_tools.findIndex((t) => t.call_id === ev.tool.call_id);
        if (idx >= 0) live.running_tools[idx] = ev.tool;
        else live.running_tools.push(ev.tool);
        return;
      }
      case "tool_output": {
        const tool = live.running_tools.find((t) => t.call_id === ev.call_id);
        if (tool) tool.output = ev.output;
        return;
      }
      case "tool_ended":
        live.running_tools = live.running_tools.filter((t) => t.call_id !== ev.call_id);
        return;
      case "status": {
        const idx = live.statuses.findIndex((s) => s.key === ev.key);
        if (ev.text == null || ev.text === "") {
          if (idx >= 0) live.statuses.splice(idx, 1);
        } else if (idx >= 0) {
          live.statuses[idx] = { key: ev.key, text: ev.text };
        } else {
          live.statuses.push({ key: ev.key, text: ev.text });
        }
        return;
      }
      case "widget": {
        const idx = live.widgets.findIndex((w) => w.key === ev.key);
        if (!ev.lines || ev.lines.length === 0) {
          if (idx >= 0) live.widgets.splice(idx, 1);
        } else if (idx >= 0) {
          live.widgets[idx] = { key: ev.key, lines: ev.lines };
        } else {
          live.widgets.push({ key: ev.key, lines: ev.lines });
        }
        return;
      }
      case "subagents":
        live.subagents = rosterRows(ev.agents);
        return;
      case "agent_controls":
        ev.controls.agents = rosterRows(ev.controls.agents);
        live.agent_controls = ev.controls;
        live.subagents = ev.controls.agents;
        return;
      case "subagents_changed": {
        // Only the rows a progress event changed; the rest keep their identity.
        const removed = ev.removed ?? [];
        live.subagents = rosterRows(applySubagentsChanged(live.subagents, ev.agents, removed));
        if (live.agent_controls) live.agent_controls.agents = rosterRows(applySubagentsChanged(live.agent_controls.agents, ev.agents, removed));
        return;
      }
      case "child_history_changed":
        for (const listener of this.#childHistoryListeners) listener({ machineId: open.machineId, threadId: open.id, bindingId: ev.binding_id, agentId: ev.agent_id });
        return;
      case "work":
        live.work = ev.work ?? null;
        live.progress_ms = ev.progress_ms ?? null;
        live.progress_observed_ms = ev.progress_observed_ms ?? null;
        observeProgress(live, performance.now());
        return;
      case "notice": {
        if (ev.source != null) {
          const idx = open.notices.findIndex((notice) => notice.source === ev.source);
          if (ev.message === "") {
            if (idx >= 0) open.notices.splice(idx, 1);
          } else if (idx >= 0) {
            open.notices[idx] = ev;
          } else {
            open.notices.push(ev);
          }
        } else {
          open.notices.push(ev);
        }
        return;
      }
      case "commands_changed":
        open.commandsRevision += 1;
        open.commands = null;
        void this.loadCommands();
        return;
      case "editor_text":
        open.editorText = { text: ev.text };
        return;
      case "open_url":
        toasts.push({
          level: "info",
          message: ev.instructions ?? "The agent wants to open a link",
          detail: ev.url,
          action: { label: "Open", run: () => this.openLink(ev.launch_url ?? ev.url) },
        });
        return;
      case "compaction":
        if (ev.error) toasts.push({ level: "error", message: `Compaction failed: ${ev.error}` });
        return;
      case "retry":
        // Attempt diagnostics stay out of chat and popups. The authoritative
        // turn-end event presents a failure if recovery does not succeed.
        return;
    }
  }

  /** Loads the page of timeline items before the window on screen. */
  async loadOlder(): Promise<void> {
    const open = this.open;
    if (!open) return;
    const view = open.view;
    if (view) {
      if (view.before && !view.loading) await this.#loadView(open, view, view.before);
      return;
    }
    const before = open.snapshot.before;
    // Offline, only the cached transcript exists; earlier pages load on reconnect.
    if (!before || open.loadingOlder || !this.isConnected(open.machineId)) return;
    const binding = open.snapshot.thread.binding_id;
    open.loadingOlder = true;
    try {
      const { result } = await clientCall(open.machineId, { command: "threads.history", thread_id: open.id, before });
      if (this.open !== open || open.snapshot.thread.binding_id !== binding) return;
      const have = new Set(open.snapshot.items.map((i) => i.id));
      open.snapshot.items = timelineItems([...result.items.filter((i) => !have.has(i.id)), ...open.snapshot.items]);
      open.snapshot.before = result.before ?? null;
      this.#saveThread(open);
    } catch (err) {
      this.#fail(err, "Earlier messages", open.machineId);
    } finally {
      open.loadingOlder = false;
    }
  }

  // -------------------------------------------------------------------------
  // Branches
  // -------------------------------------------------------------------------

  /** Reads the open thread's bindings and the current one's entries; waits for an offline machine to return. */
  async loadTree(): Promise<void> {
    const open = this.open;
    if (!open || !this.isConnected(open.machineId)) return;
    try {
      const { result } = await clientCall(open.machineId, { command: "threads.bindings", thread_id: open.id, binding_id: null });
      if (this.open === open) open.tree = result;
    } catch (err) {
      this.#fail(err, "Conversation branches", open.machineId);
    }
  }

  /** Shows a superseded conversation, read-only; `null` returns to the current one. */
  async viewBinding(bindingId: string | null): Promise<void> {
    const open = this.open;
    if (!open) return;
    if (bindingId === null || bindingId === open.snapshot.thread.binding_id) {
      open.view = null;
      return;
    }
    open.view = { bindingId, items: timelineItems([]), before: null, loading: false };
    // The reactive proxy of what was stored: identity checks and updates go through it.
    const view = open.view;
    await this.#loadView(open, view, null);
  }

  async #loadView(open: OpenThread, view: BindingView, before: string | null): Promise<void> {
    view.loading = true;
    try {
      const { result } = await clientCall(open.machineId, {
        command: "threads.binding_history",
        thread_id: open.id,
        binding_id: view.bindingId,
        before,
        limit: null,
      });
      if (this.open !== open || open.view !== view) return;
      const have = new Set(view.items.map((i) => i.id));
      view.items = timelineItems([...result.items.filter((i) => !have.has(i.id)), ...view.items]);
      view.before = result.before ?? null;
    } catch (err) {
      this.#fail(err, "Earlier conversation", open.machineId);
    } finally {
      view.loading = false;
    }
  }

  /**
   * Branches the current conversation at one of its own user messages. On
   * success the thread's conversation becomes the branch (its summary
   * arrives on the stream) and the composer gets the message text to edit.
   */
  async branch(entryId: string): Promise<boolean> {
    const open = this.open;
    if (!open || open.branching) return false;
    open.branching = true;
    try {
      return await this.#onOpen("Branch", async (o) => {
        const { result } = await clientCall(o.machineId, { command: "threads.branch", thread_id: o.id, entry_id: entryId });
        if (this.open !== o) return;
        o.tree = null;
        const text = result.editor_text;
        if (!text) return;
        // The summary naming the new binding may arrive before or after this
        // reply; the text is for that binding's composer only.
        if (o.snapshot.thread.binding_id === result.binding_id) o.editorText = { text };
        else o.branchText = { bindingId: result.binding_id, text };
      });
    } finally {
      open.branching = false;
    }
  }

  closeThread(): void {
    this.#selectionRevision++;
    this.pendingChat = null;
    this.#closeThreadStreams();
    this.#captureThread();
    this.open = null;
    this.opening = null;
  }

  /** Selects a thread whose opening failed again. */
  async retryOpening(): Promise<void> {
    const opening = this.opening;
    if (!opening?.error) return;
    await this.openThread(opening.machineId, opening.id, this.pendingChat, opening.summary);
  }

  focusComposer(): void {
    this.composerFocusTick += 1;
  }

  /**
   * Runs a thread command that answers with the updated row (or nothing).
   * A lifecycle `change` renders at once and stays until the call settles:
   * the reply's row then takes over (the stream may deliver it first), and a
   * failure reverts it with a notice. Calls are issued in order; none waits
   * for an earlier reply.
   */
  async #threadUpdate(
    machineId: string,
    threadId: string,
    context: string,
    run: () => Promise<{ result: ThreadSummary } | void>,
    change?: Omit<ThreadOverlay, "id">,
  ): Promise<GuardedOutcome> {
    const threadKey = key(machineId, threadId);
    const id = crypto.randomUUID();
    if (change) this.#threadOverlays[threadKey] = [...(this.#threadOverlays[threadKey] ?? []), { id, ...change }];
    try {
      const reply = await run();
      if (reply) this.#applyThread(machineId, reply.result);
      if (change) this.#supersede(threadKey, id);
      return "ok";
    } catch (err) {
      return this.#fail(err, context, machineId, "This thread") ? "stale" : "failed";
    } finally {
      if (change) {
        const remaining = revertOperation(this.#threadOverlays[threadKey] ?? [], id);
        if (remaining.length) this.#threadOverlays[threadKey] = remaining;
        else delete this.#threadOverlays[threadKey];
      }
    }
  }

  /**
   * A confirmed operation is the newest intent for the fields it set, and for
   * the row's presence if it archived, deleted or restored it: earlier
   * operations still awaiting replies stop projecting those, so a reply
   * arriving out of order never shows an older value (or hides a restored
   * row) over the authoritative row. An earlier reply that the server
   * committed later carries a higher revision and is applied as the
   * authoritative row; a lower one is ignored.
   */
  #supersede(threadKey: string, id: string): void {
    const list = this.#threadOverlays[threadKey];
    const at = list?.findIndex(overlay => overlay.id === id) ?? -1;
    if (!list || at <= 0) return;
    const newer = list[at]!;
    const presence = setsPresence(newer);
    const next = list.flatMap((overlay, index) => {
      if (index >= at) return [overlay];
      const { settlement, ...fields } = overlay.patch;
      const kept = Object.fromEntries(Object.entries(fields).filter(([field]) => !(field in newer.patch)));
      const keptSettlement = settlement ? Object.fromEntries(Object.entries(settlement).filter(([field]) => !newer.patch.settlement || !(field in newer.patch.settlement))) : {};
      const patch = Object.keys(keptSettlement).length ? { ...kept, settlement: keptSettlement } : kept;
      const { removed, restored, ...rest } = overlay;
      const stays = presence ? {} : { ...(removed ? { removed } : {}), ...(restored ? { restored } : {}) };
      return Object.keys(stays).length || Object.keys(patch).length ? [{ ...rest, ...stays, patch }] : [];
    });
    this.#threadOverlays[threadKey] = next;
  }

  /** The newest known row, with earlier pending changes, as the base of another change. */
  #shownThread(machineId: string, threadId: string): ThreadSummary | null {
    const threadKey = key(machineId, threadId);
    const latest = this.#latestThread(machineId, threadId);
    const pending = this.#threadOverlays[threadKey];
    return latest && pending ? projectThread(latest, pending) : latest;
  }

  #revision(machineId: string, threadId: string): number | null {
    const open = this.open?.key === key(machineId, threadId) ? this.open.snapshot.thread : null;
    return (open ?? this.servers[machineId]?.threads[threadId])?.revision ?? null;
  }

  renameThread(machineId: string, threadId: string, title: string): Promise<GuardedOutcome> {
    const expected = this.#revision(machineId, threadId);
    return this.#threadUpdate(machineId, threadId, "Rename", () =>
      clientCall(machineId, { command: "threads.rename", thread_id: threadId, title: title.trim() }, expected),
    { patch: { title: title.trim() } });
  }

  dismissTasks(machineId: string, threadId: string, bindingId: string, tasks: { phase: string; text: string }[]): Promise<GuardedOutcome> {
    const presentation = this.#shownThread(machineId, threadId)?.presentation ?? {};
    return this.#threadUpdate(machineId, threadId, "Dismiss tasks", () =>
      clientCall(machineId, { command: "threads.dismiss_tasks", thread_id: threadId, binding_id: bindingId, tasks }),
    { patch: { presentation: { ...presentation, dismissed_task_lists: [...(presentation.dismissed_task_lists ?? []), { binding_id: bindingId, tasks }] } } });
  }

  isThreadFinishCancelling(machineId: string, threadId: string): boolean {
    return this.#finishCancellations[key(machineId, threadId)] !== undefined;
  }

  async cancelThreadFinish(machineId: string, threadId: string, requestId: string): Promise<GuardedOutcome> {
    const threadKey = key(machineId, threadId);
    if (this.isThreadFinishCancelling(machineId, threadId)) return "failed";
    this.#finishCancellations[threadKey] = requestId;
    try {
      return await this.#threadUpdate(machineId, threadId, "Cancel deferred finish", () =>
        clientCall(machineId, { command: "threads.cancel_finish", thread_id: threadId, request_id: requestId }),
      { patch: { pending_finish: null } });
    } finally {
      delete this.#finishCancellations[threadKey];
    }
  }

  isThreadOpenBusy(machineId: string, threadId: string): boolean {
    return this.#threadOpenActions[key(machineId, threadId)] !== undefined;
  }

  async resolveThreadOpen(machineId: string, threadId: string, requestId: string, approve: boolean): Promise<boolean> {
    const threadKey = key(machineId, threadId);
    const selected = this.open;
    if (this.closing || this.isThreadOpenBusy(machineId, threadId) || !this.isConnected(machineId)
      || selected?.key !== threadKey || selected.view || this.openReadOnly
      || selected.snapshot.thread.pending_thread_open?.request_id !== requestId) return false;
    const selection = this.#selectionRevision;
    this.#threadOpenActions[threadKey] = requestId;
    // The proposal dock leaves at once; the authorization and exactly-once guards above still hold.
    let created: ThreadSummary | null = null;
    try {
      const outcome = await this.#threadUpdate(machineId, threadId, approve ? "Open proposed thread" : "Dismiss proposed thread", async () => {
        if (!approve) return clientCall(machineId, { command: "threads.dismiss_open", thread_id: threadId, request_id: requestId });
        const { result } = await clientCall(machineId, { command: "threads.approve_open", thread_id: threadId, request_id: requestId });
        created = result.created;
        return { result: result.source };
      }, { patch: { pending_thread_open: null } });
      if (outcome !== "ok") return false;
      if (created) {
        const thread: ThreadSummary = created;
        this.#applyThread(machineId, thread);
        // Never steal navigation if the user changed threads while approval ran.
        if (this.open === selected && this.#selectionRevision === selection && !this.closing) {
          await this.openThread(machineId, thread.id, null, thread);
        }
      }
      return true;
    } finally {
      delete this.#threadOpenActions[threadKey];
    }
  }

  /** Advance once, without overriding a user selection or an asynchronous open. */
  async #advanceSelection(selected: OpenThread): Promise<void> {
    if (this.open !== selected || this.view !== "inbox" || selected.openedArchived) return;
    const now = Date.now();
    const next = this.inbox.find((row) => row.key !== selected.key && !row.thread.settlement.settled && !isSnoozed(row.thread, now) && (!this.sidebarMatches || this.sidebarMatches(row)));
    if (next) await this.openThread(next.machineId, next.thread.id);
    else this.closeThread();
  }
  async #removeThread(machineId: string, threadId: string, action: "settle" | "archive" | "snooze", untilMs?: number, expected: number | null = null): Promise<GuardedOutcome> {
    const selected = this.open?.key === key(machineId, threadId) ? this.open : null;
    const now = Date.now();
    const change: Omit<ThreadOverlay, "id"> = action === "archive" ? { patch: { state: "archived", archived_ms: now }, removed: true }
      : action === "settle" ? { patch: { settlement: { settled: true, settled_ms: now, reason: "manual" } } }
      : { patch: { snoozed_until_ms: untilMs! } };
    const outcome = this.#threadUpdate(machineId, threadId, action === "settle" ? "Settle" : action === "archive" ? "Archive" : "Snooze", () =>
      action === "snooze"
        ? clientCall(machineId, { command: "threads.snooze", thread_id: threadId, until_ms: untilMs! })
        : clientCall(machineId, { command: action === "settle" ? "threads.settle" : "threads.archive", thread_id: threadId }, expected),
    change);
    // The row has left its shelf already: advance the selection now, not on
    // the reply. A failure restores the row; the selection stays where it went.
    if (selected) await this.#advanceSelection(selected);
    return outcome;
  }

  archiveThread(machineId: string, threadId: string): Promise<GuardedOutcome> {
    return this.#removeThread(machineId, threadId, "archive");
  }

  async deleteThread(machineId: string, threadId: string, title?: string): Promise<GuardedOutcome> {
    if (this.deleteConfirmation || this.bulkCleanupConfirmation || this.bulkCleanup || this.closing) return "failed";
    const thread = this.open?.key === key(machineId, threadId) ? this.open.snapshot.thread
      : this.servers[machineId]?.threads[threadId];
    const confirmed = await new Promise<boolean>((resolve) => {
      this.deleteConfirmation = { title: title || thread?.title || "Untitled", resolve };
    });
    this.deleteConfirmation = null;
    if (!confirmed || this.closing) return "failed";
    return this.#deleteThread(machineId, threadId);
  }

  /** The row disappears once confirmed; a refused delete brings it back with a notice. */
  #deleteThread(machineId: string, threadId: string, expected: number | null = null): Promise<GuardedOutcome> {
    return this.#threadUpdate(machineId, threadId, "Delete thread", async () => {
      await clientCall(machineId, { command: "threads.delete", thread_id: threadId }, expected);
      await this.#deleteThreadState(machineId, threadId);
    }, { patch: {}, removed: true });
  }

  /** Freeze the filtered shelf before confirming; never expand the batch as rows change. */
  async cleanupSettledThreads(rows: MachineThread[], action: "archive" | "delete"): Promise<void> {
    if (this.bulkCleanup || this.bulkCleanupConfirmation || this.closing) return;
    const seen = new Set<string>();
    const targets = rows.flatMap((row) => {
      const thread = this.servers[row.machineId]?.threads[row.thread.id];
      if (seen.has(row.key) || !thread || thread.state === "archived" || !thread.settlement.settled || isSnoozed(thread, Date.now())) return [];
      seen.add(row.key);
      return [{ machineId: row.machineId, id: thread.id, revision: thread.revision }];
    });
    if (!targets.length) return;
    const message = action === "archive"
      ? "History stays in Settings → Archived threads."
      : "Their worktrees and uncommitted changes are deleted too. This can't be undone.";
    const confirmed = await new Promise<boolean>((resolve) => {
      this.bulkCleanupConfirmation = { action, count: targets.length, message, resolve };
    });
    this.bulkCleanupConfirmation = null;
    if (!confirmed || this.closing) return;
    this.bulkCleanup = { action, total: targets.length, completed: 0 };
    window.clearTimeout(this.#bulkCleanupResultTimer);
    this.#bulkCleanupResultTimer = undefined;
    this.bulkCleanupResult = null;
    let succeeded = 0, skipped = 0, failed = 0;
    try {
      // Bounded fan-out: rows leave the shelf as each call starts, without one RPC waiting on another's reply.
      await mapBounded(targets, BULK_CONCURRENCY, async (target) => {
        const thread = this.servers[target.machineId]?.threads[target.id];
        if (this.closing || !this.isConnected(target.machineId) || !thread || thread.state === "archived" || !thread.settlement.settled || isSnoozed(thread, Date.now()) || thread.revision !== target.revision) {
          skipped++;
        } else {
          const outcome = action === "archive"
            ? await this.#removeThread(target.machineId, target.id, "archive", undefined, target.revision)
            : await this.#deleteThread(target.machineId, target.id, target.revision);
          if (outcome === "ok") succeeded++;
          else if (outcome === "stale") skipped++;
          else failed++;
        }
        if (this.bulkCleanup) this.bulkCleanup.completed++;
      });
      const verb = action === "archive" ? "Archived" : "Deleted";
      const result = `${verb} ${succeeded} ${succeeded === 1 ? "thread" : "threads"}${skipped ? ` · ${skipped} skipped (offline or changed)` : ""}${failed ? ` · ${failed} failed; try again` : ""}.`;
      this.bulkCleanupResult = result;
      this.#bulkCleanupResultTimer = window.setTimeout(() => {
        this.bulkCleanupResult = null;
        this.#bulkCleanupResultTimer = undefined;
      }, 3000);
    } finally {
      this.bulkCleanup = null;
    }
  }

  /** `row` is the archived row the caller shows; it is listed in the inbox until the reply arrives. */
  unarchiveThread(machineId: string, threadId: string, row?: ThreadSummary): Promise<GuardedOutcome> {
    const restored = row ?? this.#archivedRows.get(key(machineId, threadId));
    return this.#threadUpdate(machineId, threadId, "Restore", () =>
      clientCall(machineId, { command: "threads.unarchive", thread_id: threadId }),
    { patch: { state: "active", archived_ms: null }, ...(restored ? { restored: $state.snapshot(restored) } : {}) });
  }

  snoozeThread(machineId: string, threadId: string, untilMs: number): Promise<GuardedOutcome> {
    return this.#removeThread(machineId, threadId, "snooze", untilMs);
  }

  unsnoozeThread(machineId: string, threadId: string): Promise<GuardedOutcome> {
    return this.#threadUpdate(machineId, threadId, "Unsnooze", () =>
      clientCall(machineId, { command: "threads.unsnooze", thread_id: threadId }),
    { patch: { snoozed_until_ms: null } });
  }

  settleThread(machineId: string, threadId: string): Promise<GuardedOutcome> {
    return this.#removeThread(machineId, threadId, "settle");
  }

  unsettleThread(machineId: string, threadId: string): Promise<GuardedOutcome> {
    return this.#threadUpdate(machineId, threadId, "Unsettle", () =>
      clientCall(machineId, { command: "threads.unsettle", thread_id: threadId }),
    { patch: { settlement: { settled: false, settled_ms: null, reason: null, kept_active: true } } });
  }

  setAutoSettle(machineId: string, threadId: string, enabled: boolean): Promise<GuardedOutcome> {
    return this.#threadUpdate(machineId, threadId, "Auto-settle", () =>
      clientCall(machineId, { command: "threads.set_auto_settle", thread_id: threadId, enabled }),
    { patch: { settlement: { auto_settle_disabled: !enabled } } });
  }

  /** The linked review is resolved by the server; its row arrives with the reply. */
  linkChange(machineId: string, threadId: string, reference: string): Promise<GuardedOutcome> {
    const expected = this.#revision(machineId, threadId);
    return this.#threadUpdate(machineId, threadId, "Link", () =>
      clientCall(machineId, { command: "threads.link_change", thread_id: threadId, reference }, expected),
    );
  }

  unlinkChange(machineId: string, threadId: string, change: ChangeRequest): Promise<GuardedOutcome> {
    const expected = this.#revision(machineId, threadId);
    const changes = (this.#shownThread(machineId, threadId)?.changes ?? []).filter(linked =>
      linked.forge !== change.forge || linked.host !== change.host || linked.repository !== change.repository || linked.number !== change.number);
    return this.#threadUpdate(machineId, threadId, "Unlink", () =>
      clientCall(
        machineId,
        {
          command: "threads.unlink_change",
          thread_id: threadId,
          forge: change.forge,
          host: change.host,
          repository: change.repository,
          number: change.number,
        },
        expected,
      ),
    { patch: { changes } });
  }

  refreshRemote(machineId: string, threadId: string): Promise<GuardedOutcome> {
    return this.#threadUpdate(machineId, threadId, "Refresh", () =>
      clientCall(machineId, { command: "threads.refresh_remote", thread_id: threadId }),
    );
  }

  #invalidateGitRead(threadKey: string): number {
    const token = (this.#gitReads.get(threadKey) ?? 0) + 1;
    this.#gitReads.set(threadKey, token);
    this.#gitPending[threadKey] = false;
    this.#gitReconciliations.delete(threadKey);
    return token;
  }

  #invalidateGit(threadKey: string): void {
    this.#invalidateGitRead(threadKey);
    delete this.#gitStates[threadKey];
    this.#gitErrors[threadKey] = null;
  }

  async commitWorkspace(): Promise<boolean> {
    const o = this.open;
    if (!o || this.gitBusy) return false;
    this.#gitMutations[o.key] = true;
    this.#invalidateGitRead(o.key);
    try { return await this.#onOpen("Commit", () => clientCall(o.machineId, { command: "workspace.commit", thread_id: o.id })); }
    finally {
      this.#gitMutations[o.key] = false;
      if (this.open?.key === o.key) await this.refreshWorkspaceGit(true);
    }
  }

  async refreshWorkspaceGit(reconcile = false): Promise<void> {
    const o = this.open;
    if (!o || !this.isConnected(o.machineId) || this.#gitMutations[o.key] || (!reconcile && (this.#gitPending[o.key] || this.#gitReconciliations.has(o.key)))) return;
    const token = this.#invalidateGitRead(o.key);
    this.#gitPending[o.key] = true;
    if (reconcile) this.#gitReconciliations.set(o.key, token);
    try {
      const { result } = await clientCall(o.machineId, { command: reconcile ? "workspace.refresh_git" : "workspace.git", thread_id: o.id });
      if (this.#gitReads.get(o.key) === token) {
        this.#gitStates[o.key] = result;
        this.#gitErrors[o.key] = null;
      }
    } catch (error) {
      if (this.#gitReads.get(o.key) === token) {
        delete this.#gitStates[o.key];
        this.#gitErrors[o.key] = error instanceof Error ? error.message : String(error);
      }
    } finally {
      if (this.#gitReads.get(o.key) === token) this.#gitPending[o.key] = false;
      if (this.#gitReconciliations.get(o.key) === token) this.#gitReconciliations.delete(o.key);
    }
  }

  async runGitAction(request: GitActionRequest): Promise<GitActionResult | null> {
    const o = this.open;
    if (!o || this.gitBusy || this.openReadOnly || this.viewingSuperseded || !this.isConnected(o.machineId)) return null;
    this.#gitMutations[o.key] = true;
    const token = this.#invalidateGitRead(o.key);
    this.#gitErrors[o.key] = null;
    try {
      const { result } = await clientCall(o.machineId, { command: "workspace.git_action", thread_id: o.id, request }, this.#revision(o.machineId, o.id));
      if (this.#gitReads.get(o.key) === token) {
        this.#gitStates[o.key] = result.state;
        this.#gitErrors[o.key] = result.error ?? null;
      }
      return result;
    } catch (error) {
      if (this.#gitReads.get(o.key) === token) this.#gitErrors[o.key] = error instanceof Error ? error.message : String(error);
      this.#fail(error, "Git action (may have partially completed; inspect before retrying)", o.machineId);
      return null;
    } finally {
      this.#gitMutations[o.key] = false;
      if (this.open?.key === o.key) {
        const error = this.#gitErrors[o.key];
        await this.refreshWorkspaceGit(true);
        if (error) this.#gitErrors[o.key] = error;
      }
    }
  }

  async configureForge(remote: string, forge: ForgeKind, web_url: string): Promise<boolean> {
    const o = this.open;
    if (!o || this.gitBusy || this.openReadOnly || this.viewingSuperseded || !this.isConnected(o.machineId)) return false;
    this.#gitMutations[o.key] = true;
    const token = this.#invalidateGitRead(o.key);
    this.#gitErrors[o.key] = null;
    try {
      const { result } = await clientCall(o.machineId, { command: "workspace.configure_forge", thread_id: o.id, remote, forge, web_url }, this.#revision(o.machineId, o.id));
      if (this.#gitReads.get(o.key) === token) this.#gitStates[o.key] = result;
      return true;
    } catch (error) {
      if (this.#gitReads.get(o.key) === token) this.#gitErrors[o.key] = error instanceof Error ? error.message : String(error);
      this.#fail(error, "Configure forge", o.machineId);
      return false;
    } finally {
      this.#gitMutations[o.key] = false;
      if (this.open?.key === o.key) {
        const error = this.#gitErrors[o.key];
        await this.refreshWorkspaceGit(true);
        if (error) this.#gitErrors[o.key] = error;
      }
    }
  }

  resolveAttention(machineId: string, threadId: string): Promise<GuardedOutcome> {
    return this.#threadUpdate(machineId, threadId, "Resolve", () =>
      clientCall(machineId, { command: "threads.resolve_attention", thread_id: threadId }),
    { patch: { needs_attention: false, attention_reason: null } });
  }

  // -------------------------------------------------------------------------
  // Turns, queue, inputs
  // -------------------------------------------------------------------------

  /** Runs per stream event: only pending operations are reconciled, and nothing is written when none exist. */
  #reconcileOptimistic(open: OpenThread): void {
    const composerKey = `${open.key}#${open.snapshot.thread.binding_id ?? ""}`;
    const sends = this.#pendingSends.filter(send => send.key === composerKey);
    if (sends.length) {
      const queued = new Set(open.snapshot.queued?.items.map(message => message.id) ?? []);
      const remaining = reconcileSends(sends, open.snapshot.items).filter(send => send.delivery !== "queue" || !queued.has(send.id));
      const retained = new Set(remaining.map(send => send.id));
      for (const send of sends) if (!retained.has(send.id)) this.#queueAdmissions.delete(send.id);
      this.#pendingSends = [...this.#pendingSends.filter(send => send.key !== composerKey), ...remaining];
    }
    const settings = this.#settingOverrides[open.key];
    if (settings?.length) this.#settingOverrides[open.key] = reconcileSettings(settings, open.snapshot.thread.settings);
    const messages = this.#messageQueueOverrides[open.key];
    if (messages?.length) {
      const rejected = new Set(open.snapshot.items.flatMap(item => item.body.kind === "prompt" && (item.body.state === "failed" || item.body.state === "cancelled") && item.turn_id ? [item.turn_id] : []));
      this.#messageQueueOverrides[open.key] = reconcileMessageQueue(messages.filter(operation => operation.action !== "steer" || !rejected.has(operation.id)), open.snapshot.queued ?? { revision: 0, items: [], held: null });
    }
    const answered = this.#answeredInputs[open.key];
    if (answered?.length) {
      const remaining = reconcileAnswers(answered, open.snapshot.items, this.servers[open.machineId]?.info?.forge_approval_inputs ?? []);
      if (remaining !== answered) this.#answeredInputs[open.key] = remaining;
    }
  }

  #dispatch<T>(threadKey: string, call: () => Promise<T>): Promise<T> {
    const previous = this.#sessionSettingsChanges.get(threadKey);
    let dispatched: Promise<void>;
    const result = previous ? previous.then(call) : call();
    // Promise.then adopts the RPC promise; a separate dispatch barrier must not.
    dispatched = previous ? previous.then(() => {}) : Promise.resolve();
    this.#sessionSettingsChanges.set(threadKey, dispatched);
    void dispatched.then(() => { if (this.#sessionSettingsChanges.get(threadKey) === dispatched) this.#sessionSettingsChanges.delete(threadKey); });
    return result;
  }

  #optimisticSetting(open: OpenThread, patch: Partial<ThreadSettings>, label: string, call: () => Promise<unknown>): Promise<boolean> {
    const id = crypto.randomUUID();
    this.#settingOverrides[open.key] = [...(this.#settingOverrides[open.key] ?? []), { id, patch }];
    return this.#dispatch(open.key, async () => {
      if (this.closing || this.open !== open || !this.isConnected(open.machineId)) throw new Error("The thread or connection changed before the setting was sent.");
      return call();
    }).then(() => true).catch(error => {
      this.#settingOverrides[open.key] = revertOperation(this.#settingOverrides[open.key] ?? [], id);
      this.#fail(error, label, open.machineId);
      return false;
    });
  }

  #beginOptimisticSend(text: string, images: ImageAttachment[], delivery: PendingSend["delivery"], draft: ComposerDraft): { send: PendingSend; restore: () => void; fail: () => void; accept: (revision: number | null) => void } {
    const send = beginSend(crypto.randomUUID(), this.composerKey, text, images, delivery);
    this.#pendingSends.push(send);
    const admission = Promise.withResolvers<number | null>();
    const acknowledged = Promise.withResolvers<boolean>();
    this.#sendAcknowledgements.set(send.id, acknowledged.promise);
    if (delivery === "queue") this.#queueAdmissions.set(send.id, admission.promise);
    if (this.open && delivery !== "queue") {
      observeTimelineOrder(this.open.liveOrder, pendingItem(send, this.open.snapshot.thread.binding_id ?? ""));
      this.open.liveOrderRevision++;
    }
    const originalText = draft.text || text;
    this.setComposerText(draft, "");
    this.setComposerImages(draft, []);
    const cleared = { textVersion: draft.textVersion, imagesVersion: draft.imagesVersion };
    const restore = () => {
      // Explicit recovery appends instead of discarding a newer draft.
      this.setComposerText(draft, draft.text ? `${draft.text}\n\n${originalText}` : originalText);
      this.setComposerImages(draft, [...draft.images, ...images]);
    };
    const store = this;
    return { get send() { return store.#pendingSends.find(operation => operation.id === send.id) ?? send; }, restore, accept: revision => {
      admission.resolve(revision);
      acknowledged.resolve(true);
      this.#sendAcknowledgements.delete(send.id);
      // Cancelled before dispatch: nothing will ever reconcile this row.
      if (this.#pendingSends.some(operation => operation.id === send.id && operation.cancelled)) {
        this.#pendingSends = revertOperation(this.#pendingSends, send.id);
        this.#queueAdmissions.delete(send.id);
      }
    }, fail: () => {
      admission.resolve(null);
      acknowledged.resolve(false);
      this.#sendAcknowledgements.delete(send.id);
      this.#queueAdmissions.delete(send.id);
      // A stream receipt is stronger than a lost/failed acknowledgement, and a
      // cancel already returned the text. Read the stored ($state) send: the
      // cancel flag is set there, not on this original object.
      const current = this.#pendingSends.find(operation => operation.id === send.id);
      if (!current || current.cancelled) return;
      this.#pendingSends = revertOperation(this.#pendingSends, send.id);
      if (canRestoreDraft(draft, cleared)) restore();
      else toasts.push({ level: "error", message: "Message was not sent. Your newer draft has been kept.", action: { label: "Restore message", run: restore } });
    } };
  }

  // A cancelled message leaves the timeline. Its draft (never the delivered
  // text; see `#offerFailedRestore`) returns to its thread's composer when that
  // is empty, or is offered through Restore message so newer typing is never
  // replaced. Keyed by the draft, so switching threads never loses the text.
  #restoreCancelled(draftKey: string, text: string, images: ImageAttachment[]): void {
    const draft = this.composerDraft(draftKey);
    const restore = () => {
      this.setComposerText(draft, draft.text ? `${draft.text}\n\n${text}` : text);
      this.setComposerImages(draft, [...draft.images, ...images]);
    };
    if (!draft.text && draft.images.length === 0) restore();
    else toasts.push({ level: "info", message: "Message cancelled. Your newer draft has been kept.", action: { label: "Restore message", run: restore } });
  }

  canCancelPending(item: TimelineItem): boolean {
    if (this.openReadOnly || this.openOffline || this.closing || !item.turn_id || this.#cancellingSends[item.turn_id]) return false;
    const current = this.timeline.find(current => current.id === item.id);
    return current?.body.kind === "prompt" && current.body.state === "pending";
  }

  async cancelPending(item: TimelineItem): Promise<boolean> {
    const open = this.open;
    if (!this.canCancelPending(item) || !item.turn_id) return false;
    const turnId = item.turn_id;
    const draftKey = this.composerKey;
    const pending = this.#pendingSends.find(send => send.key === draftKey && send.id === turnId);
    if (pending && !pending.dispatched) {
      // The send path sees the flag before dispatch and drops the row.
      pending.cancelled = true;
      this.#restoreCancelled(draftKey, pending.text, pending.images);
      return true;
    }
    if (!open) return false;
    this.#cancellingSends[turnId] = true;
    try {
      const acknowledgement = this.#sendAcknowledgements.get(turnId);
      if (acknowledgement && !await acknowledgement) {
        const receipt = open.snapshot.items.find(current => current.turn_id === turnId);
        if (receipt?.body.kind !== "prompt" || receipt.body.state !== "pending") return false;
      }
      const { result } = await clientCall(open.machineId, { command: "turns.cancel", thread_id: open.id, turn_id: turnId });
      const current = open.snapshot.items.find(current => current.turn_id === turnId);
      if (this.open === open) {
        if (current?.body.kind === "prompt" && current.body.state === "pending") {
          this.#upsertItem(open, { ...current, body: { ...current.body, state: result.status === "cancelled" ? "cancelled" : result.status === "delivered" ? "sent" : "delivering" } });
        }
        if (pending) pending.state = result.status === "cancelled" ? "cancelled" : result.status === "delivered" ? "sent" : "delivering";
        if (result.status === "unknown") toasts.push({ level: "warning", message: "This message is already delivering. It cannot be cancelled safely." });
      }
      // Even after the user moved to another thread: the row is gone
      // everywhere, so the text must come back to its own draft.
      if (result.status === "cancelled") {
        const body = current?.body.kind === "prompt" ? current.body : null;
        // The stored send may have moved keys (binding change) since the cancel began.
        const stored = this.#pendingSends.find(send => send.id === turnId) ?? pending;
        this.#pendingSends = revertOperation(this.#pendingSends, turnId);
        this.#restoreCancelled(stored?.key ?? draftKey, stored?.text ?? contextDisplayText(body?.text ?? ""), stored?.images ?? body?.images ?? []);
      }
      return result.status === "cancelled";
    } catch (error) {
      this.#fail(error, "Cancel message", open.machineId);
      return false;
    } finally {
      delete this.#cancellingSends[turnId];
    }
  }
  /**
   * Runs a command on the open thread's current conversation; reports
   * failures. Refused while a superseded conversation is on screen, the
   * thread is archived, or its machine is offline: those are read-only.
   */
  async #onOpen(context: string, run: (open: OpenThread) => Promise<unknown>): Promise<boolean> {
    const open = this.open;
    if (!open) return false;
    if (open.view || open.snapshot.thread.state === "archived") {
      toasts.push({ level: "warning", message: `${context}: this conversation is read-only.` });
      return false;
    }
    if (!this.isConnected(open.machineId)) {
      toasts.push({ level: "warning", message: `${context}: ${this.machineLabel(open.machineId)} is offline. Your draft has been kept.` });
      return false;
    }
    try {
      await run(open);
      return true;
    } catch (err) {
      this.#fail(err, context, open.machineId);
      return false;
    }
  }

  async send(text: string, delivery: PromptDelivery | "queue", images: ImageAttachment[] = []): Promise<boolean> {
    if (this.closing) return false;
    // Resolve live permissions against the exact destination only at send admission.
    if (this.pendingChat) return this.#sendPendingChat(text, images);
    const open = this.open;
    const editor = editorCommand(text, editors.available(open?.machineId !== THIS_DEVICE, open ? this.servers[open.machineId]?.info?.terminal_editors : []));
    if (editor && open) {
      if (editor.hasArguments || images.length > 0) {
        toasts.push({ level: "warning", message: `/${editor.editor.command} takes no arguments or images. Your draft has been kept.` });
        return false;
      }
      return editors.open(editor.editor, open.machineId, open.snapshot.thread.workspace.path);
    }
    const local = noliCommand(text);
    if (local) {
      if (local.hasArguments || images.length > 0) {
        toasts.push({ level: "warning", message: `/${local.name} takes no arguments or images. Your draft has been kept.` });
        return false;
      }
      const result: { outcome: GuardedOutcome } = { outcome: "failed" };
      const accepted = await this.#onOpen(`/${local.name}`, async (o) => {
        result.outcome = await (local.name === "settle" ? this.settleThread(o.machineId, o.id)
          : local.name === "archive" ? this.archiveThread(o.machineId, o.id)
          : this.unsettleThread(o.machineId, o.id));
      });
      return accepted && result.outcome === "ok";
    }
    if (this.open && this.servers[this.open.machineId]?.info?.agents.some((agent) => agent.id === "omp" && agent.state === "not_installed")) {
      this.ompSetup = { machineId: this.open.machineId };
      return false;
    }
    if (!open || open.view || open.snapshot.thread.state === "archived" || !this.isConnected(open.machineId)) return false;
    const draft = this.composerDraft(this.composerKey);
    const operation = this.#beginOptimisticSend(text, images, delivery, draft);
    const accepted = await this.#onOpen("Send", async (o) => {
      let source = operation.send.text;
      let prepared = await prepareThreadReferences(source, o.machineId, o.id, () => this.open === o && !this.closing && !operation.send.cancelled);
      while (source !== operation.send.text && !operation.send.cancelled) {
        source = operation.send.text;
        prepared = await prepareThreadReferences(source, o.machineId, o.id, () => this.open === o && !this.closing && !operation.send.cancelled);
      }
      if (this.open !== o || this.closing) throw new Error("The selected thread changed before the message was sent.");
      if (prepared.capturedOnly.length) toasts.push({ level: "warning", message: `Live access unavailable—captured excerpt included: ${prepared.capturedOnly.join(", ")}` });
      const delivered = formatContextDelivery(prepared.text);
      const content = { thread_id: o.id, text: delivered, context_source: delivered === prepared.text ? null : prepared.text, images: operation.send.images };
      if (operation.send.cancelled) { operation.accept(null); return; }
      await this.#dispatch(o.key, async () => {
        if (this.open !== o || this.closing) throw new Error("The selected thread changed before the message was sent.");
        if (operation.send.cancelled) { operation.accept(null); return; }
        operation.send.dispatched = true;
        const mode = operation.send.delivery;
        if (mode === "queue") {
          const { result } = await clientCall(o.machineId, { command: "queued.add", ...content, id: operation.send.id });
          operation.accept(result.revision);
        } else {
          await clientCall(o.machineId, { command: "turns.send", ...content, delivery: mode, turn_id: operation.send.id });
          operation.accept(null);
        }
      });
      this.#reconcileOptimistic(o);
    });
    if (!accepted) operation.fail();
    return accepted;
  }

  interrupt(): Promise<boolean> {
    return this.#onOpen("Stop", (o) => clientCall(o.machineId, { command: "turns.interrupt", thread_id: o.id }));
  }

  /** Cancels one running background job of the open thread's agent. */
  cancelJob(jobId: string): Promise<boolean> {
    return this.#onOpen("Cancel job", (o) => clientCall(o.machineId, { command: "jobs.cancel", thread_id: o.id, job_id: jobId }));
  }


  /** Server-owned queue mutations retain conflicts for the composer's error dock. */
  async queuedCommand(command: "queued.remove" | "queued.move" | "queued.steer" | "queued.resume", id?: string, before_id?: string | null): Promise<void> {
    const open = this.open;
    if (!open || open.view || this.openReadOnly || this.openOffline || this.closing) throw new Error("This conversation is unavailable for queue changes.");
    const operationId = crypto.randomUUID();
    const message = this.queued.items.find(message => message.id === id);
    const pending = this.#pendingSends.find(send => send.key === this.composerKey && send.id === id && send.delivery === "queue");
    if (pending && !pending.dispatched && command === "queued.remove") { pending.cancelled = true; return; }
    if (pending && !pending.dispatched && command === "queued.steer") {
      pending.delivery = "steer";
      observeTimelineOrder(open.liveOrder, pendingItem(pending, open.snapshot.thread.binding_id ?? ""));
      open.liveOrderRevision++;
      return;
    }
    const admission = id ? this.#queueAdmissions.get(id) : undefined;
    const revision = open.snapshot.queued?.revision ?? 0;
    const acknowledged = Promise.withResolvers<boolean>();
    if (command === "queued.steer") this.#sendAcknowledgements.set(operationId, acknowledged.promise);
    const operation: MessageQueueOverride = command === "queued.resume" ? { id: operationId, action: "resume" }
      : command === "queued.move" ? { id: operationId, action: "move", messageId: id!, before: before_id ?? null }
      : { id: operationId, action: command === "queued.steer" ? "steer" : "remove", messageId: id!, revision };
    this.#messageQueueOverrides[open.key] = [...(this.#messageQueueOverrides[open.key] ?? []), operation];
    if (command === "queued.steer" && message) {
      const send = { ...beginSend(operationId, this.composerKey, message.context_source ?? message.text, message.images ?? [], "steer"), dispatched: true };
      this.#pendingSends.push(send);
      observeTimelineOrder(open.liveOrder, pendingItem(send, open.snapshot.thread.binding_id ?? ""));
      open.liveOrderRevision++;
    }
    try {
      const admittedRevision = admission ? await admission : null;
      if (admission && admittedRevision === null) throw new Error("This queued message was not saved.");
      const expected_revision = admission ? Math.max(admittedRevision!, open.snapshot.queued?.revision ?? 0) : revision;
      if (command === "queued.resume") await clientCall(open.machineId, { command, thread_id: open.id });
      else if (command === "queued.move") await clientCall(open.machineId, { command, thread_id: open.id, id: id!, before_id: before_id ?? null, expected_revision });
      else if (command === "queued.steer") await clientCall(open.machineId, { command, thread_id: open.id, id: id!, expected_revision, turn_id: operationId });
      else await clientCall(open.machineId, { command, thread_id: open.id, id: id!, expected_revision });
      acknowledged.resolve(true);
      this.#sendAcknowledgements.delete(operationId);
      this.#reconcileOptimistic(open);
    } catch (error) {
      acknowledged.resolve(false);
      this.#sendAcknowledgements.delete(operationId);
      this.#messageQueueOverrides[open.key] = revertOperation(this.#messageQueueOverrides[open.key] ?? [], operationId);
      this.#pendingSends = revertOperation(this.#pendingSends, operationId);
      throw error;
    }
  }

  async editQueued(id: string, text: string, images: ImageAttachment[], observedRevision: number | null): Promise<void> {
    const open = this.open;
    if (!open || open.view || this.openReadOnly || this.openOffline || this.closing) throw new Error("This conversation is unavailable for queue changes.");
    const operationId = crypto.randomUUID();
    const message = this.queued.items.find(message => message.id === id);
    if (!message) throw new Error("This queued message is no longer available.");
    const pending = this.#pendingSends.find(send => send.key === this.composerKey && send.id === id && send.delivery === "queue");
    if (pending && !pending.dispatched) { pending.text = text; pending.images = [...images]; return; }
    const admission = this.#queueAdmissions.get(id);
    const revision = observedRevision ?? open.snapshot.queued?.revision ?? 0;
    this.#messageQueueOverrides[open.key] = [...(this.#messageQueueOverrides[open.key] ?? []), { id: operationId, action: "edit", message: { ...message, text, context_source: text, images, updated_ms: Date.now() } }];
    try {
      const prepared = await prepareThreadReferences(text, open.machineId, open.id, () => this.open === open && !this.closing);
      if (this.open !== open || this.closing) throw new Error("The conversation changed; your draft has been kept.");
      if (prepared.capturedOnly.length) toasts.push({ level: "warning", message: `Live access unavailable—captured excerpt included: ${prepared.capturedOnly.join(", ")}` });
      const delivered = formatContextDelivery(prepared.text);
      const content = { thread_id: open.id, text: delivered, context_source: delivered === prepared.text ? null : prepared.text, images };
      const admittedRevision = admission ? await admission : null;
      if (admission && admittedRevision === null) throw new Error("This queued message was not saved.");
      const expected_revision = observedRevision === null && admission ? Math.max(admittedRevision!, open.snapshot.queued?.revision ?? 0) : revision;
      await clientCall(open.machineId, { command: "queued.edit", ...content, id, expected_revision });
      const operation = this.#messageQueueOverrides[open.key]?.find(operation => operation.id === operationId);
      if (operation?.action === "edit") operation.message = { ...operation.message, text: delivered, context_source: content.context_source };
      this.#reconcileOptimistic(open);
    } catch (error) {
      this.#messageQueueOverrides[open.key] = revertOperation(this.#messageQueueOverrides[open.key] ?? [], operationId);
      throw error;
    }
  }


  async answerInput(requestId: string, answer: InputAnswer): Promise<boolean> {
    const open = this.open;
    if (!open || open.view || this.openReadOnly || !this.isConnected(open.machineId)) return false;
    this.#answeredInputs[open.key] = [...(this.#answeredInputs[open.key] ?? []), requestId];
    const ok = await this.#onOpen("Answer", o => clientCall(o.machineId, { command: "inputs.answer", thread_id: o.id, request_id: requestId, answer }));
    if (!ok) this.#answeredInputs[open.key] = (this.#answeredInputs[open.key] ?? []).filter(id => id !== requestId);
    return ok;
  }

  /** Capture this form's owner once; acknowledgements only drain the latest actual edit. */
  inputActivitySender(requestId: string): ((answers: AskAnswer[]) => void) | undefined {
    const open = this.open;
    if (!open || !this.can("answer_input") || this.closing) return undefined;
    const source = this.servers[open.machineId];
    const generation = source?.generation;
    const serverId = source?.info?.server_id;
    const bindingId = open.snapshot.thread.binding_id;
    let observedItems: TimelineItem[] | undefined;
    let observedAnswers: string[] | undefined;
    let input: Extract<TimelineItem["body"], { kind: "input" }> | null = null;
    const active = () => {
      if (this.open !== open || this.closing || !this.can("answer_input") || this.servers[open.machineId] !== source
        || source?.generation !== generation || source?.info?.server_id !== serverId || open.snapshot.thread.binding_id !== bindingId) return false;
      const connection = this.machine(open.machineId)?.state;
      if (connection?.state !== "connected" || !connection.features?.includes("inputs.activity@1")) return false;
      // Stream updates replace transcript arrays; unchanged keystrokes never revisit history.
      const items = open.snapshot.items;
      const answered = this.#answeredInputs[open.key];
      if (items !== observedItems || answered !== observedAnswers) {
        observedItems = items;
        observedAnswers = answered;
        input = this.liveInputFor(requestId);
      }
      return input?.state === "live" && input.prompt.kind === "ask" && (input.prompt.questions[0]?.form?.inactivity_timeout_ms ?? 0) > 0;
    };
    if (!active()) return undefined;
    let latest: AskAnswer[] | undefined;
    let sending = false;
    const flush = async () => {
      sending = true;
      try {
        while (latest && active()) {
          const answers = latest;
          latest = undefined;
          try {
            await clientCall(open.machineId, { command: "inputs.activity", thread_id: open.id, request_id: requestId, answers });
          } catch (cause) {
            toasts.error(cause, "Form activity was not sent; your draft has been kept");
          }
        }
      } finally {
        latest = undefined;
        sending = false;
      }
    };
    return answers => {
      if (!active()) return;
      latest = answers;
      if (!sending) void flush();
    };
  }

  /** The current conversation's unanswered prompts, as the message dock queues them. */
  #liveInputSources(): [items: TimelineItem[], approvals: ForgeApprovalInput[] | undefined, subject: ForgeApprovalSubject] | null {
    const open = this.open;
    if (!open || open.view || open.snapshot.thread.state === "archived") return null;
    const answered = this.#answeredInputs[open.key] ?? [];
    const items = answered.length ? open.snapshot.items.filter(item => item.body.kind !== "input" || !answered.includes(item.body.request_id)) : open.snapshot.items;
    const approvals = this.servers[open.machineId]?.info?.forge_approval_inputs?.filter(input => input.body.kind !== "input" || !answered.includes(input.body.request_id));
    return [items, approvals, { kind: "thread", thread_id: open.id }];
  }

  /** The oldest unanswered prompt of the current conversation; it docks onto the composer. */
  get liveInput(): Extract<TimelineItem["body"], { kind: "input" }> | null {
    const sources = this.#liveInputSources();
    return sources ? oldestLiveInput(...sources) : null;
  }

  /** Prompts queued in the dock, including the one it shows. */
  get liveInputCount(): number {
    const sources = this.#liveInputSources();
    return sources ? liveInputCount(...sources) : 0;
  }

  /** One queued prompt of the current conversation by request ID, or null once it is no longer live. */
  liveInputFor(requestId: string): Extract<TimelineItem["body"], { kind: "input" }> | null {
    const sources = this.#liveInputSources();
    return sources ? liveInputFor(...sources, requestId) : null;
  }

  /** One server-owned approval journal, projected into the matching UI context. */
  forgeApprovalInputs(machineId: string, subject: ForgeApprovalSubject): ForgeApprovalInput[] {
    const key = approvalSubjectKey(subject);
    return (this.servers[machineId]?.info?.forge_approval_inputs ?? []).filter(input => approvalSubjectKey(input.subject) === key);
  }

  async answerForgeApproval(machineId: string, subject: ForgeApprovalSubject, requestId: string, answer: InputAnswer, current: () => boolean): Promise<boolean> {
    if (!current() || !this.isConnected(machineId) || answer.kind !== "forge_approval") return false;
    const server = this.servers[machineId];
    const publication = server?.info?.forges;
    const isCurrent = () => current() && this.isConnected(machineId)
      && this.servers[machineId] === server && this.servers[machineId]?.info?.forges === publication;
    const input = this.forgeApprovalInputs(machineId, subject).find(input => input.body.kind === "input" && input.body.request_id === requestId);
    if (!input || input.body.kind !== "input" || input.body.state !== "live" || input.body.prompt.kind !== "forge_approval") return false;
    const view = $state.snapshot(input.body.prompt.approval);
    const capturedSubject = $state.snapshot(subject);
    return submitForgeApprovalDecision(view, answer, isCurrent,
      async decision => (await clientCall(machineId, { command: "forge.approvals", subject: capturedSubject, request: { op: "decide", answer: decision } })).result,
      error => { if (isCurrent()) this.#fail(error, "Forge approval", machineId); },
    );
  }

  // -------------------------------------------------------------------------
  // Session controls
  // -------------------------------------------------------------------------

  async loadCommands(): Promise<void> {
    const open = this.open;
    if (!open || open.commands || open.commandsLoading) return;
    if (!this.isConnected(open.machineId) || this.servers[open.machineId]?.info?.agents.some((agent) => agent.id === "omp" && agent.state === "not_installed")) return;
    open.commandsLoading = true;
    const revision = open.commandsRevision;
    try {
      const commands = (await clientCall(open.machineId, { command: "session.commands", thread_id: open.id })).result;
      if (open.commandsRevision === revision) open.commands = commands;
    } catch (err) {
      this.#fail(err, "Commands", open.machineId);
    } finally {
      open.commandsLoading = false;
      if (this.open === open && open.commandsRevision !== revision) void this.loadCommands();
    }
  }

  setModel(model: string | null): Promise<boolean> {
    const chat = this.pendingChat;
    if (chat) {
      if (chat.sending || chat.switching || chat.threadId || this.closing || !this.isConnected(chat.machineId)) return Promise.resolve(false);
      const catalog = this.servers[chat.machineId]?.info?.model_catalogs?.[chat.settings.profile ?? "default"] ?? null;
      chat.settings = chatSettingsForModel(chat.settings, catalog, model);
      const defaults = this.#chatDefaults.get(chat);
      if (defaults) {
        defaults.choices.model = true;
        // A deliberate model switch also commits its retained/normalized effort.
        if (catalog) defaults.choices.thinking = true;
      }
      return Promise.resolve(true);
    }
    const open = this.open;
    if (!open || open.view || open.snapshot.thread.state === "archived" || !this.isConnected(open.machineId)) return Promise.resolve(false);
    if (model === AUTO_MODEL && !chatAutoModelAvailable(open.snapshot.thread)) return Promise.resolve(false);
    const settings = this.composerSettings!;
    const catalog = this.servers[open.machineId]?.info?.model_catalogs?.[settings.profile ?? "default"] ?? null;
    const next = chatSettingsForModel(settings, catalog, model);
    return this.#optimisticSetting(open, { model: next.model, thinking: next.thinking, prewalk: next.prewalk }, "Model", () => {
      if (model === AUTO_MODEL && !chatAutoModelAvailable(open.snapshot.thread)) return Promise.reject(new Error("Auto is only available before the first turn."));
      return clientCall(open.machineId, { command: "session.set_model", thread_id: open.id, model });
    });
  }

  setThinking(level: string): Promise<boolean> {
    const chat = this.pendingChat;
    if (chat) {
      if (chat.sending || chat.switching || chat.threadId || this.closing || !this.isConnected(chat.machineId)) return Promise.resolve(false);
      const catalog = this.servers[chat.machineId]?.info?.model_catalogs?.[chat.settings.profile ?? "default"] ?? null;
      chat.settings.thinking = chat.settings.model === AUTO_MODEL ? "auto" : nativeEffort(catalog ? chatEffort(catalog, chat.settings.model, level) : level);
      const defaults = this.#chatDefaults.get(chat);
      if (defaults) defaults.choices.thinking = true;
      return Promise.resolve(true);
    }
    const open = this.open;
    if (!open || open.view || open.snapshot.thread.state === "archived" || !this.isConnected(open.machineId)) return Promise.resolve(false);
    const settings = this.composerSettings!;
    const catalog = this.servers[open.machineId]?.info?.model_catalogs?.[settings.profile ?? "default"] ?? null;
    const selectedModel = settings.model ?? (open.snapshot.live.process === "live" ? open.snapshot.live.statuses?.find(status => status.key === "noli.prewalk-implementation")?.text ?? open.snapshot.live.session?.model?.id : null);
    const thinking = selectedModel === AUTO_MODEL ? "auto" : nativeEffort(catalog ? chatEffort(catalog, selectedModel, level) : level);
    return this.#optimisticSetting(open, { thinking }, "Thinking", () =>
      clientCall(open.machineId, { command: "session.set_thinking", thread_id: open.id, level: thinking }));
  }

  setAutoCompaction(enabled: boolean): Promise<boolean> {
    return this.#setContextControl("auto_compaction", "session.set_auto_compaction", "Auto-compaction", enabled);
  }

  setExtendedContext(enabled: boolean): Promise<boolean> {
    return this.#setContextControl("extended_context", "session.set_extended_context", "Extended context", enabled);
  }

  #setContextControl(field: "auto_compaction" | "extended_context", command: "session.set_auto_compaction" | "session.set_extended_context", label: string, enabled: boolean): Promise<boolean> {
    const chat = this.pendingChat;
    if (chat) {
      if (chat.sending || chat.switching || chat.threadId || this.closing || !this.isConnected(chat.machineId)) return Promise.resolve(false);
      // Keep the pending conversation and its composer draft; only this choice changes.
      chat.settings[field] = enabled;
      return Promise.resolve(true);
    }
    const open = this.open;
    if (this.closing || !open || open.view || open.snapshot.thread.state === "archived" || !this.isConnected(open.machineId)) return Promise.resolve(false);
    return this.#optimisticSetting(open, { [field]: enabled }, label, () =>
      clientCall(open.machineId, { command, thread_id: open.id, enabled }));
  }

  setPrewalk(prewalk: NonNullable<ThreadSettings["prewalk"]> | null): Promise<boolean> {
    // Capture both independent fields before this atomic change joins the queue.
    const next = prewalk ? { enabled: prewalk.enabled, target: prewalk.target } : null;
    const chat = this.pendingChat;
    if (chat) {
      if (chat.sending || chat.switching || chat.threadId || this.closing || !this.isConnected(chat.machineId)) return Promise.resolve(false);
      chat.settings.prewalk = next;
      return Promise.resolve(true);
    }
    const open = this.open;
    if (this.closing || !open || open.view || open.snapshot.thread.state === "archived" || !this.isConnected(open.machineId)) return Promise.resolve(false);
    return this.#optimisticSetting(open, { prewalk: next }, "Prewalk", () =>
      clientCall(open.machineId, { command: "session.set_prewalk", thread_id: open.id, prewalk: next }));
  }

  setApproval(approval: ApprovalMode): Promise<boolean> {
    const chat = this.pendingChat;
    if (chat) {
      if (chat.sending || chat.switching || chat.threadId || this.closing || !this.isConnected(chat.machineId)) return Promise.resolve(false);
      chat.settings.approval = approval;
      return Promise.resolve(true);
    }
    const open = this.open;
    if (this.closing || !open || open.view || open.snapshot.thread.state === "archived" || !this.isConnected(open.machineId)) return Promise.resolve(false);
    return this.#optimisticSetting(open, { approval }, "Approval mode", () =>
      clientCall(open.machineId, { command: "session.set_approval", thread_id: open.id, approval }));
  }

  compact(): Promise<boolean> {
    return this.#onOpen("Compact", (o) => clientCall(o.machineId, { command: "session.compact", thread_id: o.id }));
  }

  handoff(): Promise<boolean> {
    return this.#onOpen("Handoff", (o) => clientCall(o.machineId, { command: "session.handoff", thread_id: o.id }));
  }

  stopSession(): Promise<boolean> {
    return this.#onOpen("Stop session", (o) => clientCall(o.machineId, { command: "session.stop", thread_id: o.id }));
  }

  // -------------------------------------------------------------------------
  // Links
  // -------------------------------------------------------------------------

  async openLink(url: string): Promise<void> {
    try {
      await openLink(url);
    } catch (err) {
      toasts.error(err, "Open link");
    }
  }
}

export const store = new AppStore();
