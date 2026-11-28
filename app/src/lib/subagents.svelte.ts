import { untrack } from "svelte";
import { clientCall } from "./api";
import { store } from "./store.svelte";
import { toasts } from "./toasts.svelte";
import { formatContextDelivery } from "@melonsmasher/noli-presentation/composer";
import type { AgentOutput, AgentsListResult, SubagentInfo } from "@melonsmasher/noli-contracts";
import { type ConversationItem, type SubagentIdentity, subagentIdentity, agentStatus, breadcrumbPath, isActive, siblingId } from "@melonsmasher/noli-presentation/timeline";
import { childTimeline, readChildHistory, type ChildComposer } from "./child-conversation";
import { childMessages, childReadReason, childReport, type ChildMessage, type ChildSubmission } from "./child-messages";
import { completionStatus, completionTransitions, deriveChildCompletions, type ChildCompletion } from "./child-notifications";
import { threadCache, type CachedChildMetadata, type CachedChildHistory, type CachedSubagentInfo } from "./thread-cache";
import { pollWhileVisible } from "./surface";

export type { ChildMessage } from "./child-messages";
type ChildRecord = {
  outputRevision: number; loading: boolean; error: string | null;
  submissions: ChildSubmission[]; text: string; delivery: "steer" | "follow_up" | "turn";
  atBottom: boolean; returnedReport?: string; extractedReport?: string; reportRevision?: number; loadedRevision?: number; readingRevision?: number;
};
/**
 * A class, so the `sessions` record does not deep-proxy it. Rosters are replaced
 * whole on every change and stay raw: a progress event costs the changed agents,
 * not proxy traps over every agent's fields.
 */
class SessionRecord {
  hydrated = $state(false);
  metadataDirty = false;
  readonly cachedChildren = new Set<string>();
  historyRevision = $state<Record<string, number>>({});
  roster = $state.raw<CachedChildMetadata["roster"]>(null);
  /** Never mutated in place; unchanged agents keep their object identity across observations. */
  agents = $state.raw<SubagentInfo[]>([]);
  notificationAgents = $state.raw<SubagentIdentity[]>([]);
  children = $state<Record<string, ChildRecord>>({});
  transitions = $state<Record<string, { status: string; createdMs: number }[]>>({});
  /** Read only while observing; never rendered. */
  readonly observedStatus: Record<string, string> = {};
}
type RetainedHistory = { key: string; id: string; session: SessionRecord; pages: AgentOutput[]; latest: AgentOutput | null; hydrated: boolean; hydration?: Promise<void>; dirty: boolean; dirtySince?: number; fullRead: boolean; saveTimer?: number | NodeJS.Timeout; flushOnRead?: boolean };

/** At most eight histories across root sessions, including the selected child. */
export const CHILD_MEMORY_RETENTION = 8;
/** Full history payloads are persisted after five seconds without a change. */
export const CHILD_HISTORY_QUIET_MS = 5000;
/** Compact roster metadata is persisted once its lifecycle changes go quiet. */
export const CHILD_METADATA_QUIET_MS = 5000;
/** Continuous changes still persist within thirty seconds of first becoming dirty. */
export const CHILD_PERSIST_MAX_WAIT_MS = 30000;

const CACHED_AGENT_FIELDS = ["id", "agent", "description", "status", "task", "state", "kind", "live", "definition", "parent_id", "created_at", "model", "effort"] as const;
function cachedAgent(agent: CachedSubagentInfo): CachedSubagentInfo {
  const { id, agent: name, description, status, task, state, kind, live, definition, parent_id, created_at, model, effort } = agent;
  return { id, agent: name, description, status, task, state, kind, live, definition, parent_id, created_at, model, effort };
}

/** Roster rows and identities are flat records of scalars; compare them field by field. */
function sameRow(left: object, right: object): boolean {
  const a = left as Record<string, unknown>, b = right as Record<string, unknown>;
  const keys = Object.keys(a);
  if (keys.length !== Object.keys(b).length) return false;
  for (const key of keys) if (a[key] !== b[key]) return false;
  return true;
}

function sameLatest(left: AgentOutput, right: AgentOutput): boolean {
  const a = left.spans.at(-1), b = right.spans.at(-1);
  return left.agent_id === right.agent_id && left.next_offset === right.next_offset
    && left.spans.length === right.spans.length && left.text === right.text
    && a?.id === b?.id && a?.end === b?.end && a?.role === b?.role && a?.tool === b?.tool;
}

/** One boundary for roster, live observations, messages and child commands.
 * Components consume typed observations, not polling endpoints. Reads use stored
 * snapshots even after Stop; only mutations require a live, writable root.
 */
class SubagentAdapter {
  selectedId = $state<string | null>(null);
  overviewOpen = $state(false);
  lineageOpen = $state(false);
  error = $state<string | null>(null);
  busy = $state<string | null>(null);
  private sessions = $state<Record<string, SessionRecord>>({});
  // Plain immutable pages never enter sessions' deep proxy or metadata snapshots.
  private histories = new Map<string, RetainedHistory>();
  private pendingMetadata = new Map<string, { session: SessionRecord; dirtySince: number; timer?: number | NodeJS.Timeout; flush: boolean }>();
  private rosterBusy = new Set<string>();
  private readRevision = 0;
  private outputReads = 0;
  private outputQueue = new Map<string, { key: string; id: string; current: () => boolean; coalesce: boolean; resolve: () => void; promise: Promise<void> }>();
  private outputActive = new Set<string>();
  private outputStarted = new Map<string, number>();
  private outputTimer: number | NodeJS.Timeout | undefined;
  private visible = () => false;
  private rosterProcess = $derived(store.live?.process);
  private readsAllowed = $derived(this.canRead);
  private completions = $state.raw<ChildCompletion[]>([]);
  private completionsKey = $state("");
  private notificationValues = $derived.by(() => {
    const session = this.session;
    if (!session) return [];
    const byChild = new Map<string, ChildCompletion[]>();
    for (const event of this.completionsKey === this.key ? this.completions : []) {
      const events = byChild.get(event.id);
      if (events) events.push(event); else byChild.set(event.id, [event]);
    }
    return session.notificationAgents.flatMap(agent => {
      if (agent.kind === "main") return [];
      const completion = byChild.get(agent.id);
      const events: { status: string; createdMs: number; sourceId?: string; report?: string | null }[] = completion?.length ? completion : completionTransitions(session.transitions[agent.id] ?? []);
      return events.flatMap(event => ["completed", "failed", "aborted"].includes(event.status)
        ? [{ agent, createdMs: event.createdMs, sourceId: event.sourceId, report: event.report ?? undefined, status: event.status === "completed" ? "done" as const : event.status === "failed" ? "failed" as const : "stopped" as const }] : []);
    });
  });
  private get key() { return store.viewKey ?? ""; }
  get rootLive() { return this.rosterProcess === "live" && !store.openOffline; }
  get canRead() {
    const open = store.open;
    return !!open && !store.viewingSuperseded && store.childReadsAllowed(open.machineId, open.id);
  }
  constructor() {
    store.onChildCacheInvalidated((machineId, threadId) => {
      const prefix = threadId == null ? `${machineId}/` : `${machineId}/${threadId}#`;
      for (const key of Object.keys(this.sessions)) if (key.startsWith(prefix)) delete this.sessions[key];
      for (const [key, pending] of this.pendingMetadata) if (key.startsWith(prefix)) { clearTimeout(pending.timer); this.pendingMetadata.delete(key); }
      for (const [token, history] of this.histories) if (history.key.startsWith(prefix)) {
        clearTimeout(history.saveTimer);
        this.histories.delete(token);
      }
      for (const [token, read] of this.outputQueue) if (read.key.startsWith(prefix)) {
        this.outputQueue.delete(token);
        read.resolve();
      }
      for (const token of this.outputStarted.keys()) if ((JSON.parse(token) as string[])[0]?.startsWith(prefix)) this.outputStarted.delete(token);
    });
    store.onChildHistoryChanged(change => {
      const open = store.open;
      if (!open || open.machineId !== change.machineId || open.id !== change.threadId
        || open.snapshot.thread.binding_id !== change.bindingId) return;
      const session = this.session;
      if (!session) return;
      session.historyRevision[change.agentId] = (session.historyRevision[change.agentId] ?? 0) + 1;
      const history = this.histories.get(this.historyKey(this.key, change.agentId));
      if (history) {
        if (history.dirty) this.scheduleHistory(history);
        if (this.canRead) void this.loadOutput(change.agentId, () => this.histories.get(this.historyKey(history.key, history.id)) === history, true);
      }
    });
  }
  get readonlyReason() {
    return childReadReason({ rootLive: this.rootLive, connected: !store.openOffline, readOnly: store.openReadOnly, superseded: store.viewingSuperseded, closing: store.closing });
  }
  private get session() { return this.sessions[this.key]; }
  get all(): SubagentInfo[] { return store.viewingSuperseded ? [] : this.session?.agents ?? []; }
  get agents(): SubagentInfo[] { return this.all.filter(agent => agent.kind !== "main"); }
  get selected() { return this.agents.find(agent => agent.id === this.selectedId) ?? null; }
  get breadcrumbs() { return this.selectedId ? breadcrumbPath(this.all, this.selectedId) : []; }
  outputError(id: string) { return this.session?.children[id]?.error ?? null; }
  get child() { return this.selectedId ? this.session?.children[this.selectedId] ?? null : null; }

  /** Called once in the owning page's component scope. Effects own their timers. */
  connect(visible: () => boolean) {
    this.visible = visible;
    $effect(() => {
      const pagehide = () => { this.flushHistories(); this.flushMetadata(); };
      if (typeof window !== "undefined") window.addEventListener("pagehide", pagehide);
      return () => {
        if (typeof window !== "undefined") window.removeEventListener("pagehide", pagehide);
        this.visible = () => false;
        this.readRevision++;
        this.flushHistories();
        this.flushMetadata();
        clearTimeout(this.outputTimer);
        this.outputTimer = undefined;
        for (const read of this.outputQueue.values()) read.resolve();
        this.outputQueue.clear();
      };
    });
    $effect(() => {
      const key = this.key;
      untrack(() => {
        this.selectedId = null; this.overviewOpen = false; this.lineageOpen = false; this.error = null;
        if (key) this.restore(key);
      });
      return () => untrack(() => { this.flushHistories(key); this.flushMetadata(key); });
    });
    $effect(() => {
      const key = this.key;
      const live = store.live;
      const agents = live?.subagents;
      const controls = live?.agent_controls;
      if (!key || store.viewingSuperseded) return;
      untrack(() => {
        const session = this.sessions[key];
        if (!session) return;
        const rosterChanged = !!controls && this.observeRoster(session, controls);
        const rows = new Map(session.agents.map(agent => [agent.id, agent]));
        for (const agent of controls?.agents ?? []) rows.set(agent.id, agent);
        for (const agent of agents ?? []) rows.set(agent.id, agent);
        this.observe(session, [...rows.values()], rosterChanged);
      });
    });
    $effect(() => {
      const key = this.key;
      if (!key || !visible()) return;
      const source = store.timeline;
      const work = deriveChildCompletions(source);
      const install = (value: ChildCompletion[]) => {
        this.completions = value;
        this.completionsKey = key;
      };
      if (source.length < 1000) {
        let step = work.next();
        while (!step.done) step = work.next();
        install(step.value);
        return;
      }
      let stopped = false;
      let frame = 0;
      const advance = () => {
        if (stopped) return;
        const until = performance.now() + 4;
        let step = work.next();
        while (!step.done && performance.now() < until) step = work.next();
        if (step.done) install(step.value);
        else frame = requestAnimationFrame(advance);
      };
      frame = requestAnimationFrame(advance);
      return () => { stopped = true; cancelAnimationFrame(frame); work.return([]); };
    });
    $effect(() => {
      const key = this.key, readable = this.readsAllowed;
      void store.childReconnectRevision;
      // Reconnects invalidate reads; unrelated root snapshots do not.
      untrack(() => {
        this.readRevision++;
        if (!readable) { this.flushHistories(key); this.flushMetadata(key); }
        for (const read of this.outputQueue.values()) read.resolve();
        this.outputQueue.clear();
        for (const child of Object.values(this.session?.children ?? {})) {
          child.loadedRevision = undefined; child.readingRevision = undefined;
        }
        for (const history of this.histories.values()) if (history.key === key) history.fullRead = true;
        if (!key || !readable) return;
        void this.refresh();
        if (this.selectedId) void this.loadSelected();
      });
    });
    $effect(() => {
      const id = this.selectedId;
      if (!id || !visible() || this.overviewOpen) return;
      untrack(() => { void this.loadSelected(); });
    });
    $effect(() => {
      const key = this.key;
      void store.childSnapshotRevision;
      if (!key || !this.readsAllowed) return;
      untrack(() => { void this.refresh(); });
    });
    $effect(() => {
      const key = this.key;
      // A roster poll discovers new children, but history refreshes are driven
      // by committed server snapshots, not one output poll per child.
      const rosterProcess = this.rosterProcess;
      if (!key || rosterProcess !== "live" || !visible() || !this.canRead) return;
      return untrack(() => pollWhileVisible(visible, current => this.refresh(current), 5000));
    });
  }

  private observeRoster(session: SessionRecord, roster: AgentsListResult): boolean {
    const previous = session.roster;
    const changed = !previous || JSON.stringify(previous.capabilities) !== JSON.stringify(roster.capabilities)
      || JSON.stringify(previous.definitions) !== JSON.stringify(roster.definitions)
      || JSON.stringify(previous.discovery) !== JSON.stringify(roster.discovery);
    if (changed) session.roster = { capabilities: roster.capabilities, definitions: roster.definitions, discovery: roster.discovery };
    return changed;
  }

  private observe(session: SessionRecord, agents: SubagentInfo[], rosterChanged = false) {
    // Progress remains live in memory; only durable roster/lifecycle changes write.
    const previousAgents = new Map(session.agents.map(agent => [agent.id, agent]));
    let metadataChanged = rosterChanged || agents.length !== session.agents.length;
    agents = agents.map(agent => {
      const previous = previousAgents.get(agent.id);
      // Rows carried over from the current roster are unchanged by construction.
      if (previous === agent) return agent;
      if (!previous || CACHED_AGENT_FIELDS.some(field => previous[field] !== agent[field])) metadataChanged = true;
      if (previous && (previous.status !== agent.status || previous.state !== agent.state)) {
        const child = session.children[agent.id];
        if (child) { child.loadedRevision = undefined; child.extractedReport = undefined; child.reportRevision = undefined; }
        session.historyRevision[agent.id] = (session.historyRevision[agent.id] ?? 0) + 1;
        const history = this.histories.get(this.historyKey(this.key, agent.id));
        if (history) {
          const terminal = ["completed", "failed", "aborted"].includes(completionStatus(agent.status)) || agent.state === "terminated";
          if (terminal) history.fullRead = true;
          // Terminal publication requires one authoritative full read, even when
          // the newest page is unchanged; older cached prefixes may have rewound.
          history.flushOnRead = terminal;
          if (terminal && this.canRead) void this.loadOutput(agent.id);
          else if (terminal) this.saveHistory(history);
        }
      }
      return previous && sameRow(previous, agent) ? previous : agent;
    });
    const changed = agents.length !== session.agents.length || agents.some((agent, index) => agent !== session.agents[index]);
    for (const agent of agents) {
      const status = completionStatus(agent.status);
      const previous = session.observedStatus[agent.id];
      if (previous !== undefined && completionStatus(previous) !== status) {
        session.transitions[agent.id] ??= [];
        session.transitions[agent.id]!.push({ status, createdMs: Date.now() });
        metadataChanged = true;
      }
      session.observedStatus[agent.id] = status;
    }
    if (changed) session.agents = agents;
    const previousIdentities = new Map(session.notificationAgents.map(agent => [agent.id, agent]));
    const identities = agents.map(agent => {
      const previous = previousIdentities.get(agent.id);
      if (previous && previousAgents.get(agent.id) === agent) return previous;
      const identity = subagentIdentity(agent);
      return previous && sameRow(previous, identity) ? previous : identity;
    });
    if (identities.length !== session.notificationAgents.length || identities.some((agent, index) => agent !== session.notificationAgents[index])) session.notificationAgents = identities;
    if (metadataChanged) this.scheduleMetadata(this.key, session);
  }

  private restore(key: string): SessionRecord {
    for (const history of this.histories.values()) if (history.key !== key) this.saveHistory(history);
    for (const [pendingKey, pending] of this.pendingMetadata) if (pendingKey !== key) this.saveMetadata(pendingKey, pending.session);
    if (this.sessions[key]) return this.sessions[key];
    this.sessions[key] = new SessionRecord();
    const session = this.sessions[key];
    void threadCache.loadChildren(key).then(saved => {
      if (this.sessions[key] !== session) return;
      if (saved) {
        const ids = new Set(session.agents.map(agent => agent.id));
        session.agents = [...session.agents, ...saved.agents.filter(agent => !ids.has(agent.id)).map(agent => ({ tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, ...cachedAgent(agent) }))];
        session.notificationAgents = session.agents.map(subagentIdentity);
        for (const agent of saved.agents) session.observedStatus[agent.id] ??= agent.status;
        session.roster ??= saved.roster ? { capabilities: saved.roster.capabilities, definitions: saved.roster.definitions, discovery: saved.roster.discovery } : null;
        for (const id of saved.cachedChildren) session.cachedChildren.add(id);
        for (const [id, transitions] of Object.entries(saved.transitions)) session.transitions[id] = [...transitions, ...(session.transitions[id] ?? [])];
      }
      session.hydrated = true;
      // Merge metadata under its original key even after selection moves away.
      if (session.metadataDirty) {
        if (this.pendingMetadata.get(key)?.flush || this.key !== key) this.saveMetadata(key, session);
        else this.scheduleMetadata(key, session);
      }
      // Selection and reports own hydration; restoring a roster never fans out.
    });
    return session;
  }

  private scheduleMetadata(key: string, session: SessionRecord) {
    session.metadataDirty = true;
    const pending = this.pendingMetadata.get(key) ?? { session, dirtySince: Date.now(), timer: undefined, flush: false };
    clearTimeout(pending.timer);
    pending.timer = setTimeout(() => this.saveMetadata(key, session), Math.min(CHILD_METADATA_QUIET_MS, Math.max(0, pending.dirtySince + CHILD_PERSIST_MAX_WAIT_MS - Date.now())));
    this.pendingMetadata.set(key, pending);
  }

  private saveMetadata(key: string, session: SessionRecord) {
    const pending = this.pendingMetadata.get(key);
    clearTimeout(pending?.timer);
    if (pending) { pending.timer = undefined; pending.flush = true; }
    if (!session.hydrated || !session.metadataDirty || this.sessions[key] !== session) return;
    this.pendingMetadata.delete(key);
    session.metadataDirty = false;
    const value: CachedChildMetadata = { roster: session.roster, agents: session.agents.map(cachedAgent), transitions: session.transitions };
    void threadCache.saveChildMetadata(key, $state.snapshot(value));
  }

  private flushMetadata(key?: string) {
    for (const [pendingKey, pending] of this.pendingMetadata) if (key === undefined || pendingKey === key) this.saveMetadata(pendingKey, pending.session);
  }

  private scheduleHistory(history: RetainedHistory) {
    history.dirty = true;
    history.dirtySince ??= Date.now();
    clearTimeout(history.saveTimer);
    history.saveTimer = setTimeout(() => this.saveHistory(history), Math.min(CHILD_HISTORY_QUIET_MS, Math.max(0, history.dirtySince + CHILD_PERSIST_MAX_WAIT_MS - Date.now())));
  }

  private saveHistory(history: RetainedHistory) {
    clearTimeout(history.saveTimer);
    history.saveTimer = undefined;
    if (!history.dirty || this.sessions[history.key] !== history.session) return;
    const child = history.session.children[history.id];
    if (!child) return;
    history.dirty = false;
    history.dirtySince = undefined;
    const value: CachedChildHistory = { pages: history.pages, submissions: $state.snapshot(child.submissions), returnedReport: child.returnedReport };
    void threadCache.saveChildHistory(history.key, history.id, value);
    history.session.cachedChildren.add(history.id);
  }

  private flushHistories(key?: string) {
    // The retained working set is bounded; never walk the roster or history bytes.
    for (const history of this.histories.values()) if (key === undefined || history.key === key) this.saveHistory(history);
  }

  open(id: string | null) {
    const key = this.key;
    if (key) this.restore(key);
    this.selectedId = id; this.overviewOpen = false; this.lineageOpen = false;
    if (id) this.record(id);
    if (id) void this.loadSelected();
  }
  showOverview() { this.overviewOpen = true; this.lineageOpen = false; }
  closeOverview() { this.overviewOpen = false; }
  parent() { const path = this.breadcrumbs; this.open(path.at(-2)?.id ?? null); }
  sibling(direction: 1 | -1) { if (this.selectedId) { const id = siblingId(this.all, this.selectedId, direction); if (id) this.open(id); } }

  private record(id: string): ChildRecord | null {
    const session = this.session;
    if (!session) return null;
    session.children[id] ??= { outputRevision: 0, loading: false, error: null, submissions: [], text: "", delivery: "steer", atBottom: true };
    return session.children[id]!;
  }

  async refresh(current: () => boolean = () => true) {
    const open = store.open, key = this.key, session = this.session, revision = this.readRevision;
    if (!open || !session || !this.canRead || this.rosterBusy.has(key) || !current()) return;
    this.rosterBusy.add(key);
    const valid = () => this.key === key && this.session === session && this.readRevision === revision && this.canRead && current();
    try {
      const caps = session.roster?.capabilities;
      const { result } = await clientCall(open.machineId, { command: "agents.list", thread_id: open.id, ...(caps?.["agents.list.persisted"]?.available === false ? { persisted: false } : {}) });
      if (!valid()) return;
      const rosterChanged = this.observeRoster(session, result);
      this.observe(session, result.agents, rosterChanged);
      this.error = null;
    } catch (error) { if (valid()) this.error = error instanceof Error ? error.message : String(error); }
    finally {
      this.rosterBusy.delete(key);
      if (this.key === key && this.canRead && this.readRevision !== revision) void this.refresh();
    }
  }
  private loadSelected() {
    const id = this.selectedId, record = this.child;
    if (!id || !record) return Promise.resolve();
    const history = this.retainHistory(id);
    const revision = this.session?.historyRevision[id] ?? 0;
    if (record.loading && (history?.hydrated || history?.hydration) && record.readingRevision === revision) return Promise.resolve();
    if (history?.hydrated && record.loadedRevision === revision) return Promise.resolve();
    return this.loadOutput(id, () => this.selectedId === id);
  }


  loadOutput(id: string, current: () => boolean = () => true, coalesce = false): Promise<void> {
    const key = this.key;
    if (!key || !this.session || !current()) return Promise.resolve();
    const history = coalesce ? this.histories.get(this.historyKey(key, id)) : this.retainHistory(id);
    if (!history) return Promise.resolve();
    const retained = () => this.histories.get(this.historyKey(key, id)) === history && current();
    return this.hydrateHistory(history).then(() => {
      if (this.key !== key || this.session !== history.session || !this.canRead || !retained()) return;
      const token = this.historyKey(key, id);
      const queued = this.outputQueue.get(token);
      if (queued) {
        if (!coalesce) { queued.coalesce = false; this.drainOutputs(); }
        return queued.promise;
      }
      const { promise, resolve } = Promise.withResolvers<void>();
      this.outputQueue.set(token, { key, id, current: retained, coalesce, resolve, promise });
      this.drainOutputs();
      return promise;
    });
  }

  private historyKey(key: string, id: string) { return JSON.stringify([key, id]); }

  private retainHistory(id: string): RetainedHistory | null {
    const key = this.key, session = this.session, record = this.record(id);
    if (!session || !record) return null;
    const token = this.historyKey(key, id);
    const history = this.histories.get(token) ?? { key, id, session, pages: [], latest: null, hydrated: false, dirty: false, fullRead: true };
    this.histories.delete(token);
    this.histories.set(token, history);
    for (const [oldToken, old] of this.histories) {
      if (this.histories.size <= CHILD_MEMORY_RETENTION) break;
      if (old.key === key && old.id === this.selectedId) continue;
      this.saveHistory(old);
      const child = old.session.children[old.id];
      if (child) {
        const revision = old.session.historyRevision[old.id] ?? 0;
        if (child.reportRevision !== revision) {
          const agent = old.session.agents.find(agent => agent.id === old.id);
          // Use the same transcript report extraction as loadReport, including
          // histories opened only in the drawer and histories from other roots.
          const report = agent ? childReport(childTimeline(old.pages, old.id, undefined, agent.effort), agent) : null;
          child.extractedReport = report?.text;
          child.reportRevision = revision;
        }
        child.loadedRevision = undefined; child.outputRevision++;
      }
      this.histories.delete(oldToken);
    }
    return history;
  }

  private hydrateHistory(history: RetainedHistory): Promise<void> {
    if (history.hydration) return history.hydration;
    if (history.hydrated) return Promise.resolve();
    const { key, id, session } = history;
    const record = session.children[id]!;
    record.loading = true;
    record.readingRevision = session.historyRevision[id] ?? 0;
    const cached = !session.hydrated || session.cachedChildren.has(id) ? threadCache.loadChildHistory(key, id) : Promise.resolve(null);
    history.hydration = cached.then(saved => {
      if (this.sessions[key] !== session || this.histories.get(this.historyKey(key, id)) !== history) return;
      if (saved) {
        history.pages = saved.pages;
        // An incrementally assembled chain need not end on a bridge page boundary.
        history.latest = null;
        const submitted = new Set(record.submissions.map(submission => submission.id));
        record.submissions = [...saved.submissions.filter(submission => !submitted.has(submission.id)), ...record.submissions];
        record.returnedReport ??= saved.returnedReport;
        record.outputRevision++;
      }
      history.hydrated = true;
    }).finally(() => { history.hydration = undefined; record.loading = false; });
    return history.hydration;
  }

  pages(id: string): AgentOutput[] {
    void this.session?.children[id]?.outputRevision;
    return this.histories.get(this.historyKey(this.key, id))?.pages ?? [];
  }

  private drainOutputs() {
    if (this.outputTimer !== undefined) { clearTimeout(this.outputTimer); this.outputTimer = undefined; }
    let next = Infinity;
    for (const [token, read] of this.outputQueue) {
      if (this.outputReads >= 2) break;
      if (this.outputActive.has(token)) continue;
      if (read.key !== this.key || !this.canRead || !read.current()) { this.outputQueue.delete(token); read.resolve(); continue; }
      const wait = read.coalesce ? 1000 - (Date.now() - (this.outputStarted.get(token) ?? -Infinity)) : 0;
      if (wait > 0) {
        next = Math.min(next, wait);
        continue;
      }
      this.outputQueue.delete(token);
      if (read.coalesce) this.outputStarted.set(token, Date.now());
      this.outputReads++;
      this.outputActive.add(token);
      void this.readOutput(read.id, read.current).finally(() => {
        this.outputReads--;
        this.outputActive.delete(token);
        read.resolve();
        this.drainOutputs();
      });
    }
    if (next !== Infinity) this.outputTimer = setTimeout(() => { this.outputTimer = undefined; this.drainOutputs(); }, next);
  }

  private async readOutput(id: string, current: () => boolean) {
    const open = store.open, key = this.key, session = this.session, record = this.record(id), revision = this.readRevision;
    const history = this.histories.get(this.historyKey(key, id));
    if (!open || !record || !session || !history || !this.canRead || !current()) return;
    const historyRevision = session.historyRevision[id] ?? 0;
    const snapshotRevision = store.childSnapshotRevision;
    record.readingRevision = historyRevision;
    record.loading = true; record.error = null;
    const valid = () => this.key === key && this.session === session && this.readRevision === revision
      && store.childSnapshotRevision === snapshotRevision && (session.historyRevision[id] ?? 0) === historyRevision && this.canRead && current();
    try {
      const fetchPage = async (offset?: number) => {
        const { result } = await clientCall(open.machineId, { command: "agents.output", thread_id: open.id, agent_id: id, limit: 200, ...(offset != null ? { offset } : {}) });
        return result;
      };
      const latest = await fetchPage();
      if (!valid()) return;
      if (!history.fullRead && history.latest && sameLatest(latest, history.latest)) { record.loadedRevision = historyRevision; return; }
      const pages = await readChildHistory(id, offset => offset == null ? Promise.resolve(latest) : fetchPage(offset), valid, history.fullRead ? undefined : history.pages);
      if (!pages || !valid()) return;
      history.latest = latest;
      history.pages = pages;
      history.fullRead = false;
      record.outputRevision++;
      record.loadedRevision = historyRevision;
      this.scheduleHistory(history);
      if (history.flushOnRead) {
        history.flushOnRead = false;
        if (record.extractedReport !== undefined) {
          const report = this.messages(id).find(message => message.kind === "report");
          record.extractedReport = report?.kind === "report" ? report.text : undefined;
          record.reportRevision = historyRevision;
        }
        this.saveHistory(history);
      }
    } catch (error) { if (valid()) record.error = error instanceof Error ? error.message : String(error); }
    finally {
      record.loading = false;
      if (this.key === key && this.session === session && this.canRead && current() && store.childSnapshotRevision !== snapshotRevision) void this.loadOutput(id);
    }
  }
  async loadReport(id: string) {
    const session = this.session;
    const completion = this.completionsKey === this.key ? this.completions.findLast(completion => completion.id === id) : undefined;
    const existing = session?.children[id];
    if (completion?.report || existing?.returnedReport || (existing?.extractedReport && existing.reportRevision === (session?.historyRevision[id] ?? 0))) return;
    await this.loadOutput(id);
    if (!session || this.session !== session) return;
    const record = session.children[id];
    const report = this.messages(id).find(message => message.kind === "report");
    if (record && report?.kind === "report") { record.extractedReport = report.text; record.reportRevision = session.historyRevision[id] ?? 0; }
  }
  jumpLatest() {
    const record = this.child;
    if (!record) return;
    // Jump changes scroll-following only; never discard loaded history.
    record.atBottom = true;
  }

  messages(id: string): ChildMessage[] {
    const agent = this.all.find(agent => agent.id === id), record = this.session?.children[id];
    if (!agent) return [];
    const context = { agentId: agent.id, agentName: agent.agent, parentId: agent.parent_id, parentName: this.all.find(parent => parent.id === agent.parent_id)?.agent, agents: this.all.map(value => ({ id: value.id, name: value.agent })) };
    const completion = this.completionsKey === this.key ? this.completions.findLast(completion => completion.id === id) : undefined;
    const messages = childMessages(this.pages(id), agent, context, record?.submissions ?? [], completion?.report ?? record?.returnedReport);
    // Only genuinely observed transitions become events; initial snapshots are not notifications.
    for (const [index, transition] of (this.session?.transitions[id] ?? []).entries()) {
      const item: ConversationItem = { id: `status:${id}:${index}`, binding_id: id, created_ms: transition.createdMs, entry_id: null, turn_id: null, on_path: true, conversationContext: context, body: { kind: "marker", text: `Status changed to ${transition.status}` } };
      messages.push({ kind: "status", id: item.id, createdMs: transition.createdMs, item, status: transition.status, text: item.body.kind === "marker" ? item.body.text : "" });
    }
    return messages;
  }
  timeline(id: string): ConversationItem[] {
    const seen = new Set<string>();
    return this.messages(id).filter(message => message.kind !== "status" && !seen.has(message.id) && !!seen.add(message.id)).map(message => message.item);
  }
  report(id: string): string | null {
    const completion = this.completionsKey === this.key ? this.completions.findLast(completion => completion.id === id) : undefined;
    if (completion?.report) return completion.report;
    const record = this.session?.children[id];
    if (record?.returnedReport) return record.returnedReport;
    // Card previews never trigger reads or project an unopened transcript.
    if (!this.pages(id).length || record?.reportRevision === (this.session?.historyRevision[id] ?? 0)) return record?.extractedReport ?? null;
    const report = this.messages(id).find(message => message.kind === "report");
    return report?.kind === "report" ? report.text : null;
  }
  get notifications() { return store.viewingSuperseded ? [] : this.notificationValues; }

  private capability(name: string): string | null {
    const capability = this.session?.roster?.capabilities[name];
    return capability?.available ? null : capability?.reason ?? `${name} is unavailable or not yet reported.`;
  }
  private controlReason(agent: SubagentInfo): string | null {
    if (this.readonlyReason) return this.readonlyReason;
    if (agent.kind !== "sub") return "Only child agents can be controlled.";
    if (agent.state === "terminated") return "This child was permanently stopped and cannot be revived.";
    if (agent.state === "unknown") return "Child lifecycle is unknown; controls are unavailable.";
    if (this.busy) return "A child command is in progress.";
    return null;
  }
  canKill(agent: SubagentInfo) { return isActive(agentStatus(agent, this.rootLive)) && !this.controlReason(agent) && !this.capability(agent.live ? "agents.kill.live" : "agents.kill.parked"); }
  async kill(agent: SubagentInfo) {
    if (!this.canKill(agent) || !window.confirm(`Permanently stop ${agent.agent}? This child cannot be revived. Its recorded conversation stays readable.`)) return;
    const open = store.open, key = this.key;
    if (!open || !this.canKill(agent)) return;
    this.busy = agent.id;
    try {
      const { result } = await clientCall(open.machineId, { command: "agents.kill", thread_id: open.id, agent_id: agent.id });
      if (this.key !== key) return;
      if (!result.killed) throw new Error("The bridge did not confirm termination.");
      await this.refresh();
    } catch (error) { toasts.error(error, "Stop child"); }
    finally { this.busy = null; }
  }

  get composer(): ChildComposer | null {
    const agent = this.selected, record = this.child;
    if (!agent || !record) return null;
    const running = isActive(agentStatus(agent, this.rootLive));
    const delivery = agent.state === "parked" || agent.state === "idle" ? "turn" : record.delivery === "follow_up" ? "follow_up" : "steer";
    const blocked = this.controlReason(agent);
    const capability = this.capability(delivery === "turn" ? "agents.turn" : delivery === "follow_up" ? "agents.followUp" : "agents.steer");
    return { name: agent.agent, model: agent.model ?? null, effort: agent.effort ?? null, text: record.text,
      running, parked: delivery === "turn", busy: this.busy === agent.id, blocked,
      sendReason: blocked ?? capability ?? (record.text.trim() ? null : "Enter a message for this child."),
      followUpReason: blocked ?? this.capability("agents.followUp"), delivery,
      setText: text => { record.text = text; }, setDelivery: value => { record.delivery = value; }, send: () => { void this.send(); } };
  }
  async send() {
    const agent = this.selected, record = this.child, composer = this.composer, open = store.open, key = this.key;
    if (!agent || !record || !composer || !open || composer.sendReason || composer.busy) return;
    const original = record.text.trim(), text = formatContextDelivery(original);
    this.busy = agent.id;
    try {
      const history = this.retainHistory(agent.id);
      if (!history) return;
      await this.hydrateHistory(history);
      if (this.key !== key || this.session?.children[agent.id] !== record) return;
      const spans = history.pages.flatMap(page => page.spans);
      const submission: ChildSubmission = { id: `you:${crypto.randomUUID()}`, createdMs: Date.now(), text, delivery: composer.delivery, afterCreatedMs: spans.reduce((maximum, span) => Math.max(maximum, span.created_ms), 0), existingUserIds: spans.filter(span => span.role === "user").map(span => span.id) };
      const target = { thread_id: open.id, agent_id: agent.id, text };
      if (composer.delivery === "turn") {
        const { result } = await clientCall(open.machineId, { command: "agents.turn", ...target, ...(agent.definition ? { agent: agent.definition } : {}) });
        if (this.key !== key || this.session?.children[agent.id] !== record) return;
        if (result.output && !result.aborted) record.returnedReport = result.output;
      } else {
        const { result } = await clientCall(open.machineId, { command: composer.delivery === "steer" ? "agents.steer" : "agents.follow_up", ...target });
        if (this.key !== key || this.session?.children[agent.id] !== record) return;
        if (!result.queued) throw new Error("The bridge did not confirm message admission.");
      }
      record.submissions.push(submission);
      record.loadedRevision = undefined;
      if (record.text.trim() === original) record.text = "";
      history.dirty = true;
      this.saveHistory(history);
      if (this.key !== key) return;
      await this.refresh();
      await this.loadOutput(agent.id, () => this.selectedId === agent.id);
    } catch (error) { toasts.error(error, "Message child"); }
    finally { this.busy = null; }
  }
}
export const subagents = new SubagentAdapter();
