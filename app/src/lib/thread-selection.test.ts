/// <reference types="bun" />
// The store's thread selection, driven through a fake app shell: the IPC
// boundary (`./api`) is replaced, so stream timing is under test control.
import { afterEach, beforeEach, describe, expect, jest, mock, test } from "bun:test";
import * as api from "./api";
import type { AgentOutput, AgentsListResult, GitActionResult, LiveEvent, MachineView, StreamEnvelope, StreamEvent, StreamRequest, SubagentInfo, ThreadSnapshot, ThreadSummary, TimelineItem, UiCommand, WorkspaceGitState, WorkspaceState } from "@melonsmasher/noli-contracts";
import type { CachedChildHistory, CachedChildMetadata, CachedChildren, CachedShell, CachedThread, ShellChange } from "./thread-cache";
import { contextReferenceSource } from "@melonsmasher/noli-presentation/composer";
// Match the client runtime used by the rune-module test preload.
// @ts-ignore Svelte does not publish declarations for its client test runtime.
import { effect_root, flush } from "svelte/internal/client";

const MACHINE = "local";

interface Opened { id: number; request: StreamRequest; closed: boolean }
let machines: MachineView[] = [];
let opened: Opened[] = [];
let calls: UiCommand[] = [];
let openAttempts: StreamRequest[] = [];
let activityMachines: string[] = [];
let streamOpenGates = new Map<string, PromiseWithResolvers<void>>();
let nextStream = 1;
let failOpen: string | null = null;
let onStream: ((envelope: StreamEnvelope) => void | Promise<void>) | null = null;
let onMachines: ((list: MachineView[]) => void) | null = null;
let shellStream: Opened | undefined;
/** Holds `session.set_thinking` replies until resolved. */
let thinkingGate: PromiseWithResolvers<void> | null = null;
let sendGate: PromiseWithResolvers<void> | null = null;
let sendFailure: Error | null = null;
let cancelStatus: "cancelled" | "delivered" | "unknown" = "cancelled";
let mutationGate: PromiseWithResolvers<void> | null = null;
let mutationFailure: Error | null = null;
/** Individual responses are independent of stream frames: exercise real store ordering. */
let gitReplies = new Map<UiCommand["command"], Promise<WorkspaceGitState | GitActionResult>>();
let threadOpenReply: PromiseWithResolvers<{ source: ThreadSummary; created: ThreadSummary }> | null = null;
let projectAddReply: PromiseWithResolvers<unknown> | null = null;
let settingsReply: PromiseWithResolvers<unknown> | null = null;
let agentRoster: AgentsListResult | null = null;
/** Answers thread lifecycle commands (settle, archive, rename, …) when set. */
let lifecycleReply: ((command: UiCommand) => Promise<unknown>) | null = null;
/** Answers `context.*` reference commands when set. */
let contextReply: ((command: UiCommand) => unknown) | null = null;
/** The machine's current shell stream; earlier tests can replace the one opened at boot. */
let latestShell = 0;
let childReplies = new Map<string, AgentOutput | Promise<AgentOutput>>();

// `mock.module` is process-wide: keep every real export (notably `UiError`, which
// other test files construct and match) and replace only the shell boundary.
const uiError = (errorClass: "unavailable" | "internal", code: string, message: string) =>
  new api.UiError({ class: errorClass, code, message, correlation_id: "", retry: { kind: "never" } });
mock.module("./api", () => ({
  ...api,
  clientMachines: async () => machines,
  clientOpen: async (_machine: string, request: StreamRequest) => {
    openAttempts.push(request);
    if ("thread_id" in request && request.thread_id === failOpen) throw uiError("unavailable", "machine.offline", "Harness is not connected.");
    const id = nextStream++;
    opened.push({ id, request, closed: false });
    if (request.stream === "shell") latestShell = id;
    const gate = request.stream === "thread" ? streamOpenGates.get(request.thread_id)
      : request.stream === "workspace" ? streamOpenGates.get(`workspace:${request.thread_id}`) : undefined;
    if (gate) await gate.promise;
    return id;
  },
  clientClose: async (_machine: string, id: number) => {
    const stream = opened.find((s) => s.id === id);
    if (stream) stream.closed = true;
    return null;
  },
  clientCall: async (_machine: string, command: UiCommand) => {
    calls.push(command);
    if (command.command === "inputs.activity") activityMachines.push(_machine);
    if (contextReply && command.command.startsWith("context.")) return { command: command.command, result: contextReply(command) };
    if (lifecycleReply && command.command.startsWith("threads.") && !["threads.mark_read", "threads.bindings", "threads.binding_history", "threads.history"].includes(command.command)) {
      return { command: command.command, result: await lifecycleReply(command) };
    }
    if (command.command === "settings.get") return { command: command.command, result: settingsReply ? await settingsReply.promise : { omp: { default_profile: `${_machine}-profile` } } };
    if (command.command === "session.set_thinking" && thinkingGate) await thinkingGate.promise;
    if (["inputs.answer", "inputs.activity", "session.set_auto_compaction", "session.set_extended_context", "session.set_prewalk", "session.set_approval", "queued.add", "queued.edit", "queued.move", "queued.remove", "queued.steer", "queued.resume"].includes(command.command)) {
      if (mutationGate) await mutationGate.promise;
      if (mutationFailure) throw mutationFailure;
    }
    if (command.command === "queued.add") return { command: command.command, result: { id: command.id, revision: 1 } };
    if (command.command === "queued.steer") return { command: command.command, result: { turn_id: command.turn_id } };
    if (command.command === "turns.cancel") return { command: command.command, result: { status: cancelStatus } };
    if (command.command === "turns.send") {
      if (sendGate) await sendGate.promise;
      if (sendFailure) throw sendFailure;
      const current = store.open;
      if (current?.id === command.thread_id && !current.snapshot.items.some(item => item.turn_id === command.turn_id)) {
        emit(threadStream(command.thread_id), { kind: "items", items: [{ stream: "thread", item: { type: "timeline", item: { id: `turn:${command.turn_id}`, turn_id: command.turn_id, binding_id: current.snapshot.thread.binding_id ?? "", created_ms: 1, on_path: true, body: { kind: "prompt", delivery: command.delivery, state: "sent", text: command.text } } } }] } as StreamEvent);
      }
      return { command: command.command, result: { turn_id: command.turn_id } };
    }
    const gitReply = gitReplies.get(command.command);
    if (gitReply) return { command: command.command, result: await gitReply };
    if (command.command === "threads.approve_open" && threadOpenReply) return { command: command.command, result: await threadOpenReply.promise };
    if (command.command === "projects.add" && projectAddReply) return { command: command.command, result: await projectAddReply.promise };
    if (command.command === "threads.mark_read") return { command: command.command, result: summary(command.thread_id) };
    if (command.command === "settings.patch") {
      if (settingsPatch) return { command: command.command, result: settingsPatch() };
      throw uiError("internal", "harness.unsupported", "unsupported");
    }
    if (command.command === "agents.list") return { command: command.command, result: agentRoster ?? { agents: [], capabilities: {}, definitions: [] } };
    if (command.command === "agents.output") return { command: command.command, result: await (childReplies.get(`${command.agent_id}:${command.offset ?? "end"}`) ?? childPage(command.agent_id, "")) };
    if (command.command === "agents.turn") return { command: command.command, result: { output: "returned turn report", aborted: false } };
    if (command.command === "threads.binding_history") return { command: command.command, result: { before: null, items: [
      { id: `${command.binding_id}-1`, binding_id: command.binding_id, created_ms: 0, on_path: true, body: { kind: "user_message", text: `from ${command.binding_id}` } },
    ] } };
    return { command: command.command, result: null };
  },
  machineReconnect: async () => null,
  onMachines: async (handler: (list: MachineView[]) => void) => { onMachines = handler; return () => {}; },
  startStreams: async (apply: (envelope: StreamEnvelope) => void | Promise<void>) => { onStream = apply; },
}));

const toasted: string[] = [];
const restoreActions: Array<() => void> = [];
mock.module("./toasts.svelte", () => ({
  toasts: { push: (toast: { message: string; action?: { run: () => void } }) => { toasted.push(toast.message); if (toast.action) restoreActions.push(toast.action.run); }, error: (error: unknown) => toasted.push(String(error)) },
}));

// Bun has no IndexedDB: the cache is an in-memory map behind the same module boundary.
const cachedThreads = new Map<string, CachedThread>();
const cachedShells = new Map<string, CachedShell>();
type StoredChildren = CachedChildMetadata & { children: Record<string, CachedChildHistory> };
const cachedChildren = new Map<string, StoredChildren>();
function childMetadata(saved: StoredChildren | undefined): CachedChildren | null {
  return saved ? { roster: saved.roster, agents: saved.agents, transitions: saved.transitions, cachedChildren: Object.keys(saved.children) } : null;
}
let childHydration: { view: string; reply: PromiseWithResolvers<CachedChildren | null> } | null = null;
const childHistoryWrites: { view: string; id: string }[] = [];
const shellChanges: { machineId: string; change: ShellChange }[] = [];
mock.module("./thread-cache", () => ({
  threadCache: {
    loadShell: async () => null,
    saveShell: async (machineId: string, change: ShellChange) => {
      shellChanges.push({ machineId, change: structuredClone(change) });
      const saved = change.replace ? { projects: [], threads: [] } : cachedShells.get(machineId) ?? { projects: [], threads: [] };
      const projects = new Set([...change.projects.map(project => project.id), ...change.removedProjects]);
      const threads = new Set([...change.threads.map(thread => thread.id), ...change.removedThreads]);
      cachedShells.set(machineId, {
        projects: [...saved.projects.filter(project => !projects.has(project.id)), ...change.projects],
        threads: [...saved.threads.filter(thread => !threads.has(thread.id)), ...change.threads],
      });
    },
    loadThread: async (machineId: string, threadId: string) => cachedThreads.get(`${machineId}/${threadId}`) ?? null,
    saveThread: async (machineId: string, threadId: string, value: CachedThread) => { cachedThreads.set(`${machineId}/${threadId}`, value); },
    deleteThread: async (machineId: string, threadId: string) => {
      cachedThreads.delete(`${machineId}/${threadId}`);
      for (const view of cachedChildren.keys()) if (view.startsWith(`${machineId}/${threadId}#`)) cachedChildren.delete(view);
    },
    forgetMachine: async (machineId: string) => {
      for (const view of cachedChildren.keys()) if (view.startsWith(`${machineId}/`)) cachedChildren.delete(view);
    },
    loadChildren: async (view: string) => childHydration?.view === view ? childHydration.reply.promise : structuredClone(childMetadata(cachedChildren.get(view))),
    loadChildHistory: async (view: string, id: string) => structuredClone(cachedChildren.get(view)?.children[id] ?? null),
    saveChildMetadata: async (view: string, value: CachedChildMetadata) => {
      cachedChildren.set(view, { ...structuredClone(value), children: cachedChildren.get(view)?.children ?? {} });
    },
    saveChildHistory: async (view: string, id: string, value: CachedChildHistory) => {
      childHistoryWrites.push({ view, id });
      const saved = cachedChildren.get(view) ?? { roster: null, agents: [], transitions: {}, children: {} };
      cachedChildren.set(view, { ...saved, children: { ...saved.children, [id]: structuredClone(value) } });
    },
  },
}));

// Dynamic: the store (and the settings scope built on it) must load after the module mocks above are registered.
const { store, key } = await import("./store.svelte");
const { SettingsScope, settingsScope, scopeField } = await import("./settings-scope.svelte");
/** Answers `settings.patch` when set; otherwise it is refused. */
let settingsPatch: (() => unknown) | null = null;

function machine(state: "connected" | "reconnecting"): MachineView {
  return {
    machine: { id: MACHINE, label: "Harness", hostname: "harness", name_override: null, transport: { kind: "local" } },
    state: state === "connected"
      ? { state, features: ["inputs.activity@1"], server: { arch: "aarch64", auth: { methods: [] }, hostname: "harness", label: "Harness", os: "macos", server_id: "s", server_version: "0", wire_versions: [1] }, session: { method: "peer_credentials", scopes: [], session_id: "x", expires_ms: null } }
      : { state, reason: "offline", attempt: 1, next_retry_ms: 0 },
  } as MachineView;
}

function summary(id: string, revision = 1): ThreadSummary {
  return {
    activity: "idle", archived_ms: null, attention_reason: null, binding_id: `bind-${id}`, changes: [], created_ms: 0, git: null, id,
    last_activity_ms: 0, needs_attention: false, pending_finish: null, presentation: {}, preview: "", project_id: null, revision,
    settings: { approval: "agent_default", model: null, thinking: null, profile: "default", auto_compaction: null, extended_context: null },
    settlement: { auto_settle_disabled: false, kept_active: false, reason: null, settled: false, settled_ms: null },
    snoozed_until_ms: null, state: "active", title: `Thread ${id}`, unread: false,
    workspace: { kind: "checkout", path: "/tmp", branch: "main", base: null },
  } as ThreadSummary;
}

function emit(stream: number, event: StreamEvent) {
  return onStream?.({ machine_id: MACHINE, stream_id: stream, event });
}

function threadStream(id: string): number {
  const stream = opened.findLast((s) => s.request.stream === "thread" && s.request.thread_id === id);
  if (!stream) throw new Error(`no thread stream for ${id}`);
  return stream.id;
}

function deliverSnapshot(id: string) {
  return emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "snapshot", reason: "initial", snapshot: {
    queued: { revision: 0, items: [], held: null },
    items: [{ id: `${id}-1`, binding_id: `bind-${id}`, created_ms: 0, on_path: true, body: { kind: "user_message", text: `hello from ${id}` } }],
    live: { capabilities: ["steer", "follow_up"], process: "not_running", process_detail: null, queue: { steering: [], follow_up: [] }, running_tools: [], session: null, statuses: [], subagents: [], widgets: [] },
    position: 0, thread: summary(id),
  } } }] } as StreamEvent);
}

beforeEach(async () => {
  store.closeThread();
  machines = [machine("connected")];
  opened = [];
  openAttempts = [];
  streamOpenGates = new Map();
  calls = [];
  activityMachines = [];
  failOpen = null;
  thinkingGate = null;
  sendGate = null;
  sendFailure = null;
  cancelStatus = "cancelled";
  mutationGate = null;
  mutationFailure = null;
  restoreActions.length = 0;
  gitReplies = new Map();
  threadOpenReply = null;
  projectAddReply = null;
  settingsReply = null;
  agentRoster = null;
  lifecycleReply = null;
  childReplies = new Map();
  childHydration = null;
  childHistoryWrites.length = 0;
  contextReply = null;
  if (!store.booted) await store.boot();
  else onMachines?.(machines);
  // Machine streams open without being awaited; their `clientOpen` replies are microtasks.
  await Promise.resolve();
  shellStream ??= opened.find((s) => s.request.stream === "shell");
  // Deletion tombstones last for the store's lifetime: only deletion tests use "d", "e" and "f".
  if (shellStream) emit(shellStream.id, { kind: "items", items: [{ stream: "shell", item: { type: "snapshot", reason: "initial", projects: [], threads: ["a", "b", "c", "d", "e", "f"].map((id) => summary(id)), position: 0 } }] } as StreamEvent);
});

async function openA() {
  await store.openThread(MACHINE, "a");
  deliverSnapshot("a");
  expect(store.open?.id).toBe("a");
}

test("send inserts a pending message and clears its composer before a slow acknowledgement", async () => {
  await store.openThread(MACHINE, "optimistic-send");
  deliverSnapshot("optimistic-send");
  const draft = store.composerDraft(store.composerKey);
  store.setComposerText(draft, "optimistic hello");
  const image = { name: "image.png", data: "aGVsbG8=", mime_type: "image/png" };
  store.setComposerImages(draft, [image]);
  sendGate = Promise.withResolvers<void>();
  const sending = store.send(draft.text, "prompt", draft.images);
  expect(draft.text).toBe("");
  expect(draft.images).toEqual([]);
  expect(JSON.parse(JSON.stringify(store.timeline.at(-1)?.body))).toMatchObject({ kind: "prompt", state: "pending", text: "optimistic hello", images: [image] });
  await Promise.resolve();
  const pending = store.timeline.at(-1)!;
  emit(threadStream("optimistic-send"), { kind: "items", items: [{ stream: "thread", item: { type: "timeline", item: { ...pending, body: { kind: "prompt", delivery: "prompt", state: "pending", text: "optimistic hello" } } } }] } as StreamEvent);
  expect(store.timeline.filter(item => item.id === pending.id)).toHaveLength(1);
  sendGate.resolve();
  expect(await sending).toBe(true);
  expect(store.timeline.at(-1)?.id).toBe(pending.id);
});

test("steer stays in one timeline row through admission, native queue and history", async () => {
  const id = "steer-no-flicker";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  sendGate = Promise.withResolvers<void>();
  const sending = store.send("change direction", "steer");
  const optimistic = JSON.parse(JSON.stringify(store.timeline.at(-1)!)) as TimelineItem;
  expect(optimistic.body).toMatchObject({ kind: "prompt", delivery: "steer", state: "pending" });
  const publish = (state: "pending" | "delivering" | "sent", entry_id: string | null = null) => emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "timeline", item: { ...optimistic, entry_id, body: { kind: "prompt", text: "change direction", delivery: "steer", state } } } }] } as StreamEvent);
  publish("pending");
  expect(store.canCancelPending(store.timeline.at(-1)!)).toBe(true);
  publish("delivering");
  expect(store.canCancelPending(store.timeline.at(-1)!)).toBe(false);
  for (const steering of [["change direction"], []]) {
    emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "live", event: { event: "queue", queue: { steering, follow_up: [] } } } }] } as StreamEvent);
    expect(store.timeline.filter(item => item.id === optimistic.id)).toHaveLength(1);
    expect(store.timeline.at(-1)?.id).toBe(optimistic.id);
  }
  publish("sent", "native-steer-entry");
  sendGate.resolve();
  expect(await sending).toBe(true);
  expect(store.timeline.at(-1)?.id).toBe(optimistic.id);
});

test("an image steer leaves Delivering and Delivery unknown once native history correlates its turn", async () => {
  const id = "issue-251-correlation";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  const image = { name: "shot.png", data: "aGVsbG8=", mime_type: "image/png" };
  const sending = store.send("steer with picture", "steer", [image]);
  const optimistic = JSON.parse(JSON.stringify(store.timeline.at(-1)!)) as TimelineItem;
  const publish = (state: "delivering" | "unknown" | "sent", entry_id: string | null = null) => emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "timeline", item: { ...optimistic, entry_id, body: { kind: "prompt", text: "steer with picture", images: [image], delivery: "steer", state } } } }] } as StreamEvent);
  publish("delivering");
  expect(store.timeline.at(-1)?.body).toMatchObject({ state: "delivering" });
  publish("unknown");
  expect(store.timeline.at(-1)?.body).toMatchObject({ state: "unknown" });
  publish("sent", "native-steer-entry");
  expect(await sending).toBe(true);
  const rows = store.timeline.filter(item => item.id === optimistic.id);
  expect(rows).toHaveLength(1);
  expect(rows[0]!.body).toMatchObject({ kind: "prompt", state: "sent", images: [image] });
});

test("a message the agent never received fails visibly and can be restored for another send", async () => {
  const id = "issue-251-refused";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  const image = { name: "refused.png", data: "aGVsbG8=", mime_type: "image/png" };
  const sending = store.send("never received", "steer", [image]);
  const optimistic = JSON.parse(JSON.stringify(store.timeline.at(-1)!)) as TimelineItem;
  expect(await sending).toBe(true);
  const publish = (state: "delivering" | "failed", error: string | null = null) => emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "timeline", item: { ...optimistic, body: { kind: "prompt", text: "never received", images: [image], delivery: "steer", state, error } } } }] } as StreamEvent);
  publish("delivering");
  const before = restoreActions.length;
  publish("failed", "agent error: Agent is already processing.");
  expect(store.timeline.at(-1)?.body).toMatchObject({ state: "failed" });
  expect(toasted.at(-1)).toBe("Message was not delivered: agent error: Agent is already processing.");
  expect(restoreActions).toHaveLength(before + 1);
  const draft = store.composerDraft(store.composerKey);
  store.setComposerText(draft, "newer draft");
  restoreActions.at(-1)!();
  expect(draft.text).toBe("newer draft\n\nnever received");
  expect(draft.images).toEqual([image]);
  // Replaying the same failed receipt (reconnect snapshot) does not offer it twice.
  publish("failed", "agent error: Agent is already processing.");
  expect(restoreActions).toHaveLength(before + 1);
});

test("cancel before dispatch prevents send, removes the row and returns the text", async () => {
  await store.openThread(MACHINE, "cancel-before-dispatch");
  deliverSnapshot("cancel-before-dispatch");
  const image = { name: "keep.png", data: "aGVsbG8=", mime_type: "image/png" };
  const sending = store.send("do not deliver", "steer", [image]);
  const pending = store.timeline.at(-1)!;
  expect(await store.cancelPending(pending)).toBe(true);
  // Issue #283: the cancelled row leaves the timeline at once, not pinned at the bottom.
  expect(store.timeline.some(item => item.id === pending.id)).toBe(false);
  expect(await sending).toBe(true);
  expect(calls.some(command => command.command === "turns.send")).toBe(false);
  expect(store.timeline.some(item => item.id === pending.id)).toBe(false);
  const draft = store.composerDraft(store.composerKey);
  expect(draft.text).toBe("do not deliver");
  expect(draft.images).toEqual([image]);
});

for (const outcome of ["cancelled", "delivered", "unknown"] as const) test(`server decides cancellation race: ${outcome}`, async () => {
  const id = `cancel-race-${outcome}`;
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  cancelStatus = outcome;
  const pending: TimelineItem = { id: `turn:${id}`, turn_id: id, binding_id: `bind-${id}`, created_ms: 1, entry_id: null, on_path: true, body: { kind: "prompt", text: "race input", delivery: "steer", state: "pending" } };
  emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "timeline", item: pending } }] } as StreamEvent);
  expect(await store.cancelPending(pending)).toBe(outcome === "cancelled");
  const row = store.timeline.find(item => item.id === pending.id);
  if (outcome === "cancelled") {
    expect(row).toBeUndefined();
    expect(store.composerDraft(store.composerKey).text).toBe("race input");
    // A later server receipt of the cancellation keeps it out of the timeline.
    emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "timeline", item: { ...pending, body: { ...pending.body, state: "cancelled" } as TimelineItem["body"] } } }] } as StreamEvent);
    expect(store.timeline.some(item => item.id === pending.id)).toBe(false);
  } else {
    expect(row).toMatchObject({ body: { state: outcome === "delivered" ? "sent" : "delivering" } });
    expect(store.canCancelPending(row!)).toBe(false);
    expect(store.composerDraft(store.composerKey).text).toBe("");
  }
});

test("a duplicate message cancelled while the turn runs leaves; the delivered copy stays in order", async () => {
  const id = "cancel-duplicate";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  const delivered = store.send("ok I'm running the new build", "steer");
  const first = JSON.parse(JSON.stringify(store.timeline.at(-1)!)) as TimelineItem;
  expect(await delivered).toBe(true);
  sendGate = Promise.withResolvers<void>();
  const duplicate = store.send("ok I'm running the new build", "steer");
  const second = JSON.parse(JSON.stringify(store.timeline.at(-1)!)) as TimelineItem;
  expect(second.id).not.toBe(first.id);
  for (let step = 0; step < 20 && calls.filter(command => command.command === "turns.send").length < 2; step++) await Promise.resolve();
  const publish = (item: TimelineItem, state: "pending" | "sent" | "cancelled", entry_id: string | null = null) => emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "timeline",
    item: { ...item, binding_id: `bind-${id}`, entry_id, body: { kind: "prompt", text: "ok I'm running the new build", delivery: "steer", state } } } }] } as StreamEvent);
  publish(first, "sent", "native-entry");
  publish(second, "pending");
  cancelStatus = "cancelled";
  const cancelling = store.cancelPending(store.timeline.find(item => item.id === second.id)!);
  sendGate.resolve();
  expect(await duplicate).toBe(true);
  expect(await cancelling).toBe(true);
  publish(second, "cancelled");
  emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "timeline", item: { id: `${id}-reply`, binding_id: `bind-${id}`, created_ms: 5, on_path: true, body: { kind: "user_message", text: "agent reply" } } } }] } as StreamEvent);
  expect(store.timeline.some(item => item.id === second.id)).toBe(false);
  expect(store.timeline.map(item => item.id).slice(-2)).toEqual([first.id, `${id}-reply`]);
  expect(store.timeline.find(item => item.id === first.id)?.body).toMatchObject({ state: "sent" });
});

test("cancellation honors a durable pending receipt when the send acknowledgement is lost", async () => {
  const id = "cancel-lost-acknowledgement";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  sendGate = Promise.withResolvers<void>();
  sendFailure = new Error("acknowledgement lost");
  const sending = store.send("cancel the accepted message", "steer");
  for (let step = 0; step < 20 && !calls.some(command => command.command === "turns.send"); step++) await Promise.resolve();
  expect(calls.some(command => command.command === "turns.send")).toBe(true);
  const pending = JSON.parse(JSON.stringify(store.timeline.at(-1)!)) as TimelineItem;
  emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "timeline", item: pending } }] } as StreamEvent);
  const cancelling = store.cancelPending(pending);
  expect(calls.some(command => command.command === "turns.cancel")).toBe(false);
  sendGate.resolve();
  expect(await sending).toBe(false);
  expect(await cancelling).toBe(true);
  expect(store.timeline.some(item => item.id === pending.id)).toBe(false);
  expect(store.composerDraft(store.composerKey).text).toBe("cancel the accepted message");
});

test("a cancel confirmed after the user switched threads returns the text to its own thread's draft", async () => {
  const id = "cancel-after-switch";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  const draft = store.composerDraft(store.composerKey);
  sendGate = Promise.withResolvers<void>();
  const sending = store.send("cancel me elsewhere", "steer");
  for (let step = 0; step < 20 && !calls.some(command => command.command === "turns.send"); step++) await Promise.resolve();
  const pending = JSON.parse(JSON.stringify(store.timeline.at(-1)!)) as TimelineItem;
  emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "timeline", item: { ...pending, binding_id: `bind-${id}` } } }] } as StreamEvent);
  cancelStatus = "cancelled";
  const cancelling = store.cancelPending(store.timeline.find(item => item.id === pending.id)!);
  await store.openThread(MACHINE, "a");
  deliverSnapshot("a");
  sendGate.resolve();
  expect(await sending).toBe(true);
  expect(await cancelling).toBe(true);
  expect(draft.text).toBe("cancel me elsewhere");
  expect(store.composerDraft(store.composerKey).text).toBe("");
});

test("a send that fails after a pre-dispatch cancel does not offer the text twice", async () => {
  const id = "cancel-then-fail";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  const draft = store.composerDraft(store.composerKey);
  const toastsBefore = toasted.length;
  const restoresBefore = restoreActions.length;
  const sending = store.send("only once", "steer");
  // Both run before the send path resumes: it then fails, its thread closed.
  const cancelling = store.cancelPending(store.timeline.at(-1)!);
  store.closeThread();
  expect(await cancelling).toBe(true);
  expect(draft.text).toBe("only once");
  expect(await sending).toBe(false);
  expect(calls.some(command => command.command === "turns.send")).toBe(false);
  expect(draft.text).toBe("only once");
  expect(restoreActions).toHaveLength(restoresBefore);
  expect(toasted.slice(toastsBefore).some(message => message.includes("Message was not sent"))).toBe(false);
});

test("queue edit and cancel work before its first acknowledgement", async () => {
  const id = "provisional-queue-edit";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  const adding = store.send("original", "queue");
  const queuedId = store.queued.items[0]!.id;
  await store.editQueued(queuedId, "edited before acceptance", [], null);
  expect(store.queued.items[0]?.text).toBe("edited before acceptance");
  expect(await adding).toBe(true);
  expect(calls.find(command => command.command === "queued.add")).toMatchObject({ id: queuedId, text: "edited before acceptance" });
  const cancelling = store.send("cancel immediately", "queue");
  const cancelId = store.queued.items.at(-1)!.id;
  await store.queuedCommand("queued.remove", cancelId);
  expect(await cancelling).toBe(true);
  expect(store.queued.items.some(message => message.id === cancelId)).toBe(false);
  expect(calls.some(command => command.command === "queued.add" && command.id === cancelId)).toBe(false);
});

test("send failure restores images and text without overwriting newer edits", async () => {
  await store.openThread(MACHINE, "optimistic-failure");
  deliverSnapshot("optimistic-failure");
  const draft = store.composerDraft(store.composerKey);
  const image = { name: "image.png", data: "aGVsbG8=", mime_type: "image/png" };
  store.setComposerText(draft, "failed message");
  store.setComposerImages(draft, [image]);
  sendFailure = new Error("upstream refused");
  expect(await store.send(draft.text, "prompt", draft.images)).toBe(false);
  expect(draft.text).toBe("failed message");
  expect(draft.images).toEqual([image]);
  expect(store.timeline.some(item => item.body.kind === "prompt" && item.body.text === "failed message")).toBe(false);
  sendGate = Promise.withResolvers<void>();
  const sending = store.send(draft.text, "prompt", draft.images);
  store.setComposerText(draft, "newer text");
  sendGate.resolve();
  expect(await sending).toBe(false);
  expect(draft.text).toBe("newer text");
  expect(draft.images).toEqual([]);
  expect(toasted).toContain("Message was not sent. Your newer draft has been kept.");
  restoreActions.at(-1)?.();
  expect(draft.text).toBe("newer text\n\nfailed message");
  expect(draft.images).toEqual([image]);
});

test("settings project instantly and send does not wait for their acknowledgement", async () => {
  await store.openThread(MACHINE, "optimistic-settings");
  deliverSnapshot("optimistic-settings");
  thinkingGate = Promise.withResolvers<void>();
  const effort = store.setThinking("high");
  expect(store.composerSettings?.thinking).toBe("high");
  expect(store.settingPending("thinking")).toBe(true);
  const sent = store.send("after setting", "prompt");
  expect(await sent).toBe(true);
  expect(calls.filter(command => command.command === "session.set_thinking" || command.command === "turns.send").map(command => command.command)).toEqual(["session.set_thinking", "turns.send"]);
  thinkingGate.resolve();
  expect(await effort).toBe(true);
  emit(threadStream("optimistic-settings"), { kind: "items", items: [{ stream: "thread", item: { type: "summary", thread: { ...summary("optimistic-settings", 2), settings: { ...summary("optimistic-settings").settings, thinking: "high" } } } }] } as StreamEvent);
  expect(store.settingPending("thinking")).toBe(false);
});

test("approval answers hide immediately and revert on rejected calls", async () => {
  await store.openThread(MACHINE, "optimistic-actions");
  deliverSnapshot("optimistic-actions");
  const open = store.open!;
  mutationFailure = new Error("rejected mutation");
  open.snapshot.items = [...open.snapshot.items, { id: "approval", binding_id: "bind-optimistic-actions", created_ms: 1, on_path: true, body: { kind: "input", request_id: "request", state: "live", title: "Continue?", prompt: { kind: "confirm", message: "Continue?" } } }];
  expect(store.liveInput?.request_id).toBe("request");
  mutationGate = Promise.withResolvers<void>();
  const answered = store.answerInput("request", { kind: "cancel" });
  expect(store.liveInput).toBeNull();
  mutationGate.resolve();
  expect(await answered).toBe(false);
  expect(store.liveInput?.request_id).toBe("request");
});

async function openActivityForm(id: string, timeout: number | undefined = 1000) {
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  const open = store.open!;
  open.snapshot.live.capabilities = [...open.snapshot.live.capabilities, "answer_input"];
  open.snapshot.items = [...open.snapshot.items, {
    id: `input-${id}`, binding_id: `bind-${id}`, created_ms: 1, on_path: true,
    body: { kind: "input", request_id: "activity-request", title: "Native form", state: "live", prompt: { kind: "ask", questions: [
      { id: "text", header: null, question: "Required text", options: [], multi: false, recommended: null,
        form: { required: true, custom: false, initial: [], custom_value: "", text: { value: "", placeholder: "", multiline: false }, context: null, error: null, inactivity_timeout_ms: timeout } },
      { id: "choice", header: null, question: "Required choice", options: [{ label: "One", description: null, preview: null }], multi: true, recommended: null,
        form: { required: true, custom: false, initial: [], custom_value: "", text: null, context: null, error: null } },
    ] } },
  }];
  return open;
}

const activityDraft = (text: string, selected: string[] = []) => [
  { id: "text", selected_options: [], custom_input: text },
  { id: "choice", selected_options: selected, custom_input: null },
];
const activityCommands = () => calls.filter(command => command.command === "inputs.activity");
async function activityAcknowledged() {
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
}

test("form edits send immediately, coalesce latest partial values and never answer or hide the dock", async () => {
  await openActivityForm("activity-coalescing");
  const send = store.inputActivitySender("activity-request")!;
  expect(send).toBeDefined();
  mutationGate = Promise.withResolvers<void>();
  send(activityDraft(" \t\n "));
  expect(activityCommands()).toEqual([{ command: "inputs.activity", thread_id: "activity-coalescing", request_id: "activity-request", answers: activityDraft(" \t\n ") }]);
  send(activityDraft("intermediate", ["One"]));
  send(activityDraft("  newest literal\n "));
  expect(activityCommands()).toHaveLength(1);
  expect(store.liveInput?.request_id).toBe("activity-request");
  mutationGate.resolve();
  await activityAcknowledged();
  expect(activityCommands().map(command => command.answers)).toEqual([activityDraft(" \t\n "), activityDraft("  newest literal\n ")]);
  expect(activityMachines).toEqual([MACHINE, MACHINE]);
  expect(calls.some(command => command.command === "inputs.answer")).toBe(false);
  expect(store.liveInput?.request_id).toBe("activity-request");
  await activityAcknowledged();
  expect(activityCommands()).toHaveLength(2);
});

test("activity failures surface without resolving the request and later edits remain sendable", async () => {
  await openActivityForm("activity-failure");
  const send = store.inputActivitySender("activity-request")!;
  const errorsBefore = toasted.length;
  mutationFailure = new Error("activity transport failed");
  send(activityDraft("  Keep this draft\n"));
  await activityAcknowledged();
  expect(toasted.slice(errorsBefore).join(" ")).toContain("activity transport failed");
  expect(store.liveInput?.request_id).toBe("activity-request");
  mutationFailure = null;
  send(activityDraft("  Correction\n", ["One"]));
  await activityAcknowledged();
  expect(activityCommands().at(-1)?.answers).toEqual(activityDraft("  Correction\n", ["One"]));
  expect(calls.some(command => command.command === "inputs.answer")).toBe(false);
});

test("queued activity and stale callbacks cannot retarget a replacement conversation", async () => {
  await openActivityForm("activity-original");
  const stale = store.inputActivitySender("activity-request")!;
  mutationGate = Promise.withResolvers<void>();
  stale(activityDraft("first"));
  stale(activityDraft("queued old draft"));
  await openActivityForm("activity-replacement");
  stale(activityDraft("stale callback"));
  mutationGate.resolve();
  await activityAcknowledged();
  expect(activityCommands()).toHaveLength(1);
  expect(activityCommands()[0]?.thread_id).toBe("activity-original");
  store.inputActivitySender("activity-request")!(activityDraft("replacement edit", ["One"]));
  await activityAcknowledged();
  expect(activityCommands().at(-1)?.thread_id).toBe("activity-replacement");
});

test("activity callbacks fence binding changes, connection generations and completed inputs", async () => {
  for (const change of ["binding", "generation", "answered", "permission"] as const) {
    const open = await openActivityForm(`activity-fence-${change}`);
    const stale = store.inputActivitySender("activity-request")!;
    const before = activityCommands().length;
    if (change === "binding") open.snapshot.thread.binding_id = "replacement-binding";
    if (change === "generation") store.servers[MACHINE]!.generation++;
    if (change === "answered") {
      const item = open.snapshot.items.at(-1)!;
      if (item.body.kind === "input") item.body.state = "answered";
    }
    if (change === "permission") open.snapshot.live.capabilities = [];
    stale(activityDraft("stale edit"));
    await activityAcknowledged();
    expect(activityCommands()).toHaveLength(before);
  }
});

test("untimed native forms and legacy dialogs never acquire an activity sender", async () => {
  for (const timeout of [0, undefined]) {
    const open = await openActivityForm(`activity-untimed-${timeout}`, timeout);
    if (timeout === undefined) {
      const input = open.snapshot.items.at(-1)!.body;
      if (input.kind === "input" && input.prompt.kind === "ask") delete input.prompt.questions[0]!.form!.inactivity_timeout_ms;
    }
    expect(store.inputActivitySender("activity-request")).toBeUndefined();
  }
  const input = store.open!.snapshot.items.at(-1)!.body;
  if (input.kind === "input") input.prompt = { kind: "confirm", message: "Legacy dialog" };
  expect(store.inputActivitySender("activity-request")).toBeUndefined();
  expect(activityCommands()).toHaveLength(0);
});

test("repeated form edits and acknowledgement drains never rewalk unchanged long history", async () => {
  const open = await openActivityForm("activity-history-budget");
  const form = open.snapshot.items.at(-1)!;
  let historyReads = 0;
  const history = Array.from({ length: 4096 }, (_, index) => ({
    id: `historical-${index}`, binding_id: open.snapshot.thread.binding_id!, created_ms: 0, on_path: true,
    get body() {
      historyReads++;
      return { kind: "user_message", text: `Historical message ${index}` } as const;
    },
  }));
  open.snapshot.items = [...history, form];
  const send = store.inputActivitySender("activity-request")!;
  expect(historyReads).toBeGreaterThanOrEqual(history.length);
  historyReads = 0;
  mutationGate = Promise.withResolvers<void>();
  for (let index = 0; index < 100; index++) send(activityDraft(`coalesced edit ${index}`));
  expect(historyReads).toBe(0);
  mutationGate.resolve();
  await activityAcknowledged();
  expect(historyReads).toBe(0);
  for (let index = 0; index < 20; index++) {
    send(activityDraft(`acknowledged edit ${index}`));
    await activityAcknowledged();
  }
  expect(historyReads).toBe(0);
  expect(activityCommands()).toHaveLength(22);
  const beforeWithdrawal = activityCommands().length;
  if (form.body.kind !== "input") throw new Error("Missing form fixture");
  open.snapshot.items = [...history, { ...form, body: { ...form.body, state: "cancelled" } }];
  send(activityDraft("withdrawn edit"));
  expect(historyReads).toBeGreaterThanOrEqual(history.length);
  historyReads = 0;
  for (let index = 0; index < 100; index++) send(activityDraft(`stale edit ${index}`));
  await activityAcknowledged();
  expect(historyReads).toBe(0);
  expect(activityCommands()).toHaveLength(beforeWithdrawal);
});

test("cached activity liveness follows optimistic answers and rejected-answer restoration", async () => {
  await openActivityForm("activity-answer-invalidation");
  const send = store.inputActivitySender("activity-request")!;
  mutationGate = Promise.withResolvers<void>();
  mutationFailure = new Error("decision rejected");
  const answering = store.answerInput("activity-request", { kind: "cancel" });
  send(activityDraft("edit after local answer"));
  expect(activityCommands()).toHaveLength(0);
  mutationGate.resolve();
  expect(await answering).toBe(false);
  mutationFailure = null;
  send(activityDraft("edit after rejected answer"));
  await activityAcknowledged();
  expect(activityCommands()).toHaveLength(1);
});

test("activity requires the negotiated feature and drops queued edits when support disappears", async () => {
  await openActivityForm("activity-feature-fence");
  const connection = store.machine(MACHINE)!.state;
  if (connection.state !== "connected") throw new Error("Missing connected fixture");
  connection.features = [];
  expect(store.inputActivitySender("activity-request")).toBeUndefined();
  connection.features = ["inputs.activity@1"];
  const send = store.inputActivitySender("activity-request")!;
  mutationGate = Promise.withResolvers<void>();
  send(activityDraft("supported edit"));
  send(activityDraft("queued edit"));
  connection.features = [];
  send(activityDraft("unsupported edit"));
  mutationGate.resolve();
  await activityAcknowledged();
  expect(activityCommands()).toHaveLength(1);
});

test("context controls, prewalk and approval overrides revert independently on failure", async () => {
  await store.openThread(MACHINE, "optimistic-setting-failure");
  deliverSnapshot("optimistic-setting-failure");
  mutationGate = Promise.withResolvers<void>();
  mutationFailure = new Error("settings rejected");
  const context = store.setAutoCompaction(false);
  const extended = store.setExtendedContext(true);
  const prewalk = store.setPrewalk({ enabled: true, target: "@smol" });
  const approval = store.setApproval("always_ask");
  expect(store.composerSettings).toMatchObject({ auto_compaction: false, extended_context: true, prewalk: { enabled: true, target: "@smol" }, approval: "always_ask" });
  mutationGate.resolve();
  expect(await context).toBe(false);
  expect(await extended).toBe(false);
  expect(await prewalk).toBe(false);
  expect(await approval).toBe(false);
  expect(store.composerSettings).toEqual(store.open?.snapshot.thread.settings ?? null);
  expect(store.settingPending("approval")).toBe(false);
});

test("queued add clears immediately, adopts the server ID, and restores failed drafts", async () => {
  const id = "optimistic-queue-add";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  const draft = store.composerDraft(store.composerKey);
  store.setComposerText(draft, "queued message");
  mutationGate = Promise.withResolvers<void>();
  const adding = store.send(draft.text, "queue");
  expect(draft.text).toBe("");
  const queuedId = store.queued.items[0]!.id;
  expect(store.queued.items.map(message => message.text)).toEqual(["queued message"]);
  mutationGate.resolve();
  expect(await adding).toBe(true);
  expect(store.queued.items).toMatchObject([{ id: queuedId, text: "queued message" }]);
  const accepted = JSON.parse(JSON.stringify(store.queued));
  emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "queued", position: 1, queue: accepted } }] });
  expect(store.queued.items).toHaveLength(1);
  store.setComposerText(draft, "failed queue message");
  mutationFailure = new Error("queue rejected");
  expect(await store.send(draft.text, "queue")).toBe(false);
  expect(draft.text).toBe("failed queue message");
  expect(store.queued.items).toHaveLength(1);
});

test("a queued message started before the add reply is not resurrected by its acknowledgement", async () => {
  const id = "optimistic-early-queue";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  mutationGate = Promise.withResolvers<void>();
  const adding = store.send("starts immediately", "queue");
  await Promise.resolve();
  const message = { ...store.queued.items[0]!, images: [] };
  emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "queued", position: 1, queue: { revision: 1, items: [message], held: null } } }] });
  emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "queued", position: 2, queue: { revision: 2, items: [], held: null } } }] });
  mutationGate.resolve();
  expect(await adding).toBe(true);
  expect(store.queued.items).toEqual([]);
});

test("server queue edit, move, remove, steer and resume project before acknowledgement and revert", async () => {
  await store.openThread(MACHINE, "optimistic-server-queue");
  deliverSnapshot("optimistic-server-queue");
  const a = { id: "a", text: "first", images: [], created_ms: 1, updated_ms: 1 };
  const b = { ...a, id: "b", text: "second" };
  const queue = { revision: 0, items: [a, b], held: "stopped" as const };
  store.open!.snapshot.queued = queue;
  mutationFailure = new Error("queue mutation rejected");
  for (const action of ["edit", "move", "remove", "steer", "resume"] as const) {
    mutationGate = Promise.withResolvers<void>();
    const request = action === "edit" ? store.editQueued("a", "edited", [], 0)
      : store.queuedCommand(`queued.${action}`, "a", null);
    if (action === "edit") expect(store.queued.items[0]?.text).toBe("edited");
    else if (action === "move") expect(store.queued.items.map(message => message.id)).toEqual(["b", "a"]);
    else if (action === "resume") expect(store.queued.held).toBeNull();
    else expect(store.queued.items.map(message => message.id)).toEqual(["b"]);
    if (action === "steer") expect(store.timeline.at(-1)?.body).toMatchObject({ text: "first", delivery: "steer", state: "pending" });
    mutationGate.resolve();
    await expect(request).rejects.toThrow("queue mutation rejected");
    expect(store.queued).toEqual(queue);
    expect(store.timeline.some(item => item.body.kind === "prompt" && item.body.delivery === "steer")).toBe(false);
  }
});

test("queue editing keeps its original revision after another client publishes an edit", async () => {
  await store.openThread(MACHINE, "stale-queue-editor");
  deliverSnapshot("stale-queue-editor");
  const remote = { id: "a", text: "another device's edit", images: [], created_ms: 1, updated_ms: 2 };
  store.open!.snapshot.queued = { revision: 6, items: [remote], held: "stopped" };
  mutationFailure = new Error("The queue changed while you were editing.");
  await expect(store.editQueued("a", "my older draft", [], 5)).rejects.toThrow("queue changed");
  expect(calls.find(command => command.command === "queued.edit")).toMatchObject({ id: "a", expected_revision: 5 });
  expect(store.queued).toEqual({ revision: 6, items: [remote], held: "stopped" });
});

test("native context toggles remain optimistic until their matching summary receipt", async () => {
  const id = "optimistic-context-controls";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  mutationGate = Promise.withResolvers<void>();
  const compact = store.setAutoCompaction(false);
  const extended = store.setExtendedContext(true);
  expect(store.composerSettings).toMatchObject({ auto_compaction: false, extended_context: true });
  expect(store.settingPending("auto_compaction")).toBe(true);
  expect(store.settingPending("extended_context")).toBe(true);
  mutationGate.resolve();
  expect(await compact).toBe(true);
  expect(await extended).toBe(true);
  emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "summary", position: 1, thread: { ...summary(id, 2), settings: { ...summary(id).settings, auto_compaction: false, extended_context: true } } } }] });
  expect(store.settingPending("auto_compaction")).toBe(false);
  expect(store.settingPending("extended_context")).toBe(false);
});


test("unscoped errors and empty notices remain append-only", async () => {
  await openA();
  const events: Extract<LiveEvent, { event: "notice" }>[] = [
    { event: "notice", level: "error", message: "Provider unavailable" },
    { event: "notice", level: "error", message: "Provider unavailable" },
    { event: "notice", level: "info", message: "" },
    { event: "notice", level: "error", message: "" },
  ];
  for (const event of events) emit(threadStream("a"), { kind: "items", items: [{ stream: "thread", item: { type: "live", event } }] });
  expect(store.open?.notices).toEqual(events);
});

test("a pending selection is shown at once and never presents the previous thread", async () => {
  await openA();
  const opening = store.openThread(MACHINE, "b");
  // Synchronously, before any reply: B is selected, A is gone.
  expect(store.selectedKey).toBe(key(MACHINE, "b"));
  expect(store.openingSummary?.title).toBe("Thread b");
  expect(store.open).toBeNull();
  expect(store.timeline).toEqual([]);
  await opening;
  deliverSnapshot("b");
  expect(store.open?.id).toBe("b");
  expect(store.opening).toBeNull();
  expect(store.timeline.map((item) => item.id)).toEqual(["b-1"]);
});

test("commands issued while another selection loads never reach the previous thread", async () => {
  await openA();
  const opening = store.openThread(MACHINE, "b");
  calls = [];
  expect(await store.send("meant for b", "prompt")).toBe(false);
  expect(await store.setModel("x")).toBe(false);
  expect(await store.setApproval("agent_default")).toBe(false);
  expect(await store.interrupt()).toBe(false);
  expect(await store.stopSession()).toBe(false);
  expect(calls.filter((c) => "thread_id" in c)).toEqual([]);
  await opening;
  deliverSnapshot("b");
  expect(await store.send("now for b", "prompt")).toBe(true);
  expect(calls.filter((c) => c.command === "turns.send").map((c) => "thread_id" in c && c.thread_id)).toEqual(["b"]);
});

test("rapid A→B→C keeps C even when B's snapshot arrives last", async () => {
  await openA();
  await store.openThread(MACHINE, "b");
  const bStream = threadStream("b");
  await store.openThread(MACHINE, "c");
  expect(opened.find((s) => s.id === bStream)?.closed).toBe(true);
  deliverSnapshot("c");
  // B's stream was closed by selecting C; a late event on it must not win.
  emit(bStream, { kind: "items", items: [{ stream: "thread", item: { type: "snapshot", reason: "initial", snapshot: {
    queued: { revision: 0, items: [], held: null },
    items: [], live: store.live!, position: 0, thread: summary("b"),
  } } }] } as StreamEvent);
  expect(store.open?.id).toBe("c");
  expect(store.selectedKey).toBe(key(MACHINE, "c"));
});

test("a stale snapshot for a superseded selection cannot replace a pending one", async () => {
  await openA();
  await store.openThread(MACHINE, "b");
  const bStream = threadStream("b");
  await store.openThread(MACHINE, "c");
  emit(bStream, { kind: "items", items: [{ stream: "thread", item: { type: "snapshot", reason: "initial", snapshot: {
    queued: { revision: 0, items: [], held: null },
    items: [], live: { capabilities: [], process: "not_running", process_detail: null, queue: { steering: [], follow_up: [] }, running_tools: [], session: null, statuses: [], subagents: [], widgets: [] }, position: 0, thread: summary("b"),
  } } }] } as StreamEvent);
  expect(store.open).toBeNull();
  expect(store.selectedKey).toBe(key(MACHINE, "c"));
});

test("a failed opening stays selected with its reason and can be retried", async () => {
  await openA();
  failOpen = "b";
  await store.openThread(MACHINE, "b");
  expect(store.open).toBeNull();
  expect(store.selectedKey).toBe(key(MACHINE, "b"));
  expect(store.opening?.error).toContain("not connected");
  failOpen = null;
  const retry = store.retryOpening();
  expect(store.opening?.error).toBeNull();
  await retry;
  deliverSnapshot("b");
  expect(store.open?.id).toBe("b");
});

test("a stream that ends before its snapshot reports a failed opening", async () => {
  await openA();
  await store.openThread(MACHINE, "b");
  emit(threadStream("b"), { kind: "ended", end: { reason: "failed", error: { class: "internal", code: "x", message: "thread gone", correlation_id: "c", retry: { kind: "never" } } } } as StreamEvent);
  expect(store.opening?.key).toBe(key(MACHINE, "b"));
  expect(store.opening?.error).toBe("thread gone");
  expect(store.open).toBeNull();
});

test("deleting the pending thread clears the selection; deleting another thread leaves it", async () => {
  await openA();
  await store.openThread(MACHINE, "d");
  const shell = shellStream!;
  emit(shell.id, { kind: "items", items: [{ stream: "shell", item: { type: "thread_deleted", thread_id: "e", position: 1 } }] } as StreamEvent);
  expect(store.selectedKey).toBe(key(MACHINE, "d"));
  emit(threadStream("d"), { kind: "items", items: [{ stream: "thread", item: { type: "deleted", position: 2 } }] } as StreamEvent);
  expect(store.selectedKey).toBeNull();
  expect(store.open).toBeNull();
});

for (const change of ["select successor", "close selection"] as const) {
  test(`an abandoned automatic reconnect cannot report its private opening failure after ${change}`, async () => {
    await openA();
    onMachines?.([machine("reconnecting")]);
    const threadId = change === "select successor" ? "uncached-reconnect-select-successor" : "uncached-reconnect-close-selection";
    expect(cachedThreads.has(key(MACHINE, threadId))).toBe(false);
    const toastCount = toasted.length;
    failOpen = threadId;
    await store.openThread(MACHINE, threadId);
    const pending = store.opening;
    expect(pending).toMatchObject({ machineId: MACHINE, id: threadId, key: key(MACHINE, threadId) });
    expect(store.selectedKey).toBe(key(MACHINE, threadId));
    expect(store.open).toBeNull();
    expect(store.timeline).toEqual([]);
    expect(toasted).toHaveLength(toastCount);
    failOpen = null;
    const gate = Promise.withResolvers<void>();
    streamOpenGates.set(threadId, gate);
    let settled: void | Promise<void> = undefined;
    try {
      // Only the real machine reconnect starts this second native registration.
      onMachines?.([machine("connected")]);
      settled = emit(threadStream(threadId), { kind: "interrupted", reason: "registration barrier" });
      const owner = store.servers[MACHINE]!;
      const generation = owner.generation;
      const pendingError = pending?.error;
      expect(store.opening).toBe(pending);
      expect(openAttempts.filter(request => request.stream === "thread" && request.thread_id === threadId)).toHaveLength(2);
      expect(opened.filter(stream => stream.request.stream === "thread" && stream.request.thread_id === threadId)).toHaveLength(1);

      if (change === "select successor") {
        await store.openThread(MACHINE, "b");
        await deliverSnapshot("b");
        expect(store.selectedKey).toBe(key(MACHINE, "b"));
        expect(store.open?.key).toBe(key(MACHINE, "b"));
        expect(store.openSummary?.binding_id).toBe("bind-b");
        expect(store.timeline.map(item => item.id)).toEqual(["b-1"]);
      } else {
        store.closeThread();
        expect(store.selectedKey).toBeNull();
        expect(store.open).toBeNull();
        expect(store.timeline).toEqual([]);
      }
      expect(store.opening).toBeNull();
      expect(store.servers[MACHINE]).toBe(owner);
      expect(owner.generation).toBe(generation);
      expect(store.isConnected(MACHINE)).toBe(true);
      const successor = store.open;
      const snapshot = JSON.stringify(successor?.snapshot);
      const notices = JSON.stringify(successor?.notices);
      const selectedKey = store.selectedKey;
      const privateMessage = `Obsolete private automatic reconnect failure after ${change}`;
      gate.reject(uiError("internal", "open.obsolete_reconnect", privateMessage));
      await settled;

      expect(store.servers[MACHINE]).toBe(owner);
      expect(owner.generation).toBe(generation);
      expect(store.isConnected(MACHINE)).toBe(true);
      expect(store.selectedKey).toBe(selectedKey);
      expect(store.open).toBe(successor);
      expect(JSON.stringify(store.open?.snapshot)).toBe(snapshot);
      expect(JSON.stringify(store.open?.notices)).toBe(notices);
      expect(store.opening).toBeNull();
      expect(pending?.error).toBe(pendingError);
      expect(pending?.error ?? "").not.toContain(privateMessage);
      expect(openAttempts.filter(request => request.stream === "thread" && request.thread_id === threadId)).toHaveLength(2);
      expect(toasted.slice(toastCount).join("\n")).not.toContain(privateMessage);
      expect(toasted).toHaveLength(toastCount);
    } finally {
      gate.resolve();
      await settled;
      streamOpenGates.delete(threadId);
    }
  });
}

test("an uncached offline selection reconnects through one owned stream and installs its snapshot", async () => {
  await openA();
  machines = [machine("reconnecting")];
  onMachines?.(machines);
  const toastCount = toasted.length;
  failOpen = "h";
  await store.openThread(MACHINE, "h");
  const pending = store.opening;
  expect(pending).toMatchObject({ machineId: MACHINE, id: "h", key: key(MACHINE, "h") });
  expect(store.selectedKey).toBe(key(MACHINE, "h"));
  expect(store.open).toBeNull();
  expect(store.timeline).toEqual([]);
  expect(toasted).toHaveLength(toastCount);
  failOpen = null;
  const gate = Promise.withResolvers<void>();
  streamOpenGates.set("h", gate);
  try {
    machines = [machine("connected")];
    onMachines?.(machines);
    expect(store.opening).toBe(pending);
    expect(store.selectedKey).toBe(key(MACHINE, "h"));
    expect(openAttempts.filter(request => request.stream === "thread" && request.thread_id === "h")).toHaveLength(2);
    expect(opened.filter(stream => stream.request.stream === "thread" && stream.request.thread_id === "h")).toHaveLength(1);
    // A reconnect while registration is in flight must not duplicate native open.
    onMachines?.([machine("reconnecting")]);
    onMachines?.([machine("connected")]);
    expect(openAttempts.filter(request => request.stream === "thread" && request.thread_id === "h")).toHaveLength(2);
    const snapshot = deliverSnapshot("h");
    expect(store.open).toBeNull();
    gate.resolve();
    await snapshot;
    expect(store.opening).toBeNull();
    expect(store.open?.key).toBe(key(MACHINE, "h"));
    expect(store.openSummary?.binding_id).toBe("bind-h");
    expect(store.timeline.map(item => item.id)).toEqual(["h-1"]);
    expect(openAttempts.filter(request => request.stream === "thread" && request.thread_id === "h")).toHaveLength(2);
  } finally {
    gate.resolve();
    streamOpenGates.delete("h");
  }
});

test("a reconnected pending selection reports its current native opening failure", async () => {
  await openA();
  onMachines?.([machine("reconnecting")]);
  failOpen = "current-reconnect";
  await store.openThread(MACHINE, "current-reconnect");
  failOpen = null;
  const gate = Promise.withResolvers<void>();
  streamOpenGates.set("current-reconnect", gate);
  const toastCount = toasted.length;
  try {
    onMachines?.([machine("connected")]);
    const settled = emit(threadStream("current-reconnect"), { kind: "interrupted", reason: "registration barrier" });
    gate.reject(uiError("unavailable", "open.current", "Current native opening failed"));
    await settled;
    expect(store.selectedKey).toBe(key(MACHINE, "current-reconnect"));
    expect(store.open).toBeNull();
    expect(store.opening?.error).toBe("Current native opening failed");
    expect(toasted).toHaveLength(toastCount + 1);
    expect(toasted.at(-1)).toContain("Current native opening failed");
  } finally {
    gate.resolve();
    streamOpenGates.delete("current-reconnect");
  }
});

for (const change of ["disconnect", "replaceOwner"] as const) {
  test(`a held thread opening failure cannot report through ${change}`, async () => {
    await openA();
    const gate = Promise.withResolvers<void>();
    streamOpenGates.set("held-private", gate);
    const opening = store.openThread(MACHINE, "held-private");
    const pending = store.opening;
    const owner = store.servers[MACHINE]!;
    const toastCount = toasted.length;
    try {
      if (change === "disconnect") onMachines?.([machine("reconnecting")]);
      else store.servers[MACHINE] = { ...owner };
      gate.reject(uiError("internal", "open.obsolete", "Obsolete private opening failure"));
      await opening;
      expect(store.opening).toBe(pending);
      expect(store.selectedKey).toBe(key(MACHINE, "held-private"));
      expect(store.open).toBeNull();
      expect(store.opening?.error ?? "").not.toContain("Obsolete private opening failure");
      expect(toasted).toHaveLength(toastCount);
    } finally {
      gate.resolve();
      streamOpenGates.delete("held-private");
      if (change === "replaceOwner") store.servers[MACHINE] = owner;
    }
  });
}

test("an interrupted pending stream keeps the selection and its resent snapshot installs it", async () => {
  await openA();
  await store.openThread(MACHINE, "b");
  const streams = opened.filter((s) => s.request.stream === "thread").length;
  emit(threadStream("b"), { kind: "interrupted", reason: "connection lost" });
  expect(store.selectedKey).toBe(key(MACHINE, "b"));
  expect(store.opening?.error).toBeNull();
  deliverSnapshot("b");
  expect(store.open?.id).toBe("b");
  // The shell resends on the same stream: no second thread stream is opened.
  expect(opened.filter((s) => s.request.stream === "thread").length).toBe(streams);
});

test("a shell deletion of the pending thread clears it, and its late snapshot is ignored", async () => {
  await openA();
  await store.openThread(MACHINE, "f");
  const fStream = threadStream("f");
  emit(shellStream!.id, { kind: "items", items: [{ stream: "shell", item: { type: "thread_deleted", thread_id: "f", position: 3 } }] } as StreamEvent);
  await Promise.resolve();
  expect(store.selectedKey).toBeNull();
  emit(fStream, { kind: "items", items: [{ stream: "thread", item: { type: "snapshot", reason: "initial", snapshot: {
    queued: { revision: 0, items: [], held: null },
    items: [], live: { capabilities: [], process: "not_running", process_detail: null, queue: { steering: [], follow_up: [] }, running_tools: [], session: null, statuses: [], subagents: [], widgets: [] }, position: 0, thread: summary("f"),
  } } }] } as StreamEvent);
  expect(store.open).toBeNull();
});

test("reopening an archived thread keeps its newest known row over an older snapshot", async () => {
  const archived = (revision: number, title: string): ThreadSummary => ({ ...summary("z", revision), state: "archived", title, archived_ms: 1 });
  await store.openThread(MACHINE, "z", null, archived(10, "Latest archive title"));
  const z = threadStream("z");
  emit(z, { kind: "items", items: [{ stream: "thread", item: { type: "snapshot", reason: "initial", snapshot: {
    queued: { revision: 0, items: [], held: null },
    items: [], live: { capabilities: [], process: "not_running", process_detail: null, queue: { steering: [], follow_up: [] }, running_tools: [], session: null, statuses: [], subagents: [], widgets: [] }, position: 0, thread: archived(9, "Stale archive title"),
  } } }] } as StreamEvent);
  expect(store.openSummary).toMatchObject({ revision: 10, title: "Latest archive title" });
  expect(store.openReadOnly).toBe(true);
});

function snapshotOf(thread: ThreadSummary) {
  return { kind: "items", items: [{ stream: "thread", item: { type: "snapshot", reason: "initial", snapshot: {
    queued: { revision: 0, items: [], held: null },
    items: [], live: { capabilities: [], process: "not_running", process_detail: null, queue: { steering: [], follow_up: [] }, running_tools: [], session: null, statuses: [], subagents: [], widgets: [] }, position: 0, thread,
  } } }] } as StreamEvent;
}

test("an archived thread's revision learned while open survives switching away and back", async () => {
  const archived = (revision: number, title: string, binding = "bind-y"): ThreadSummary => ({ ...summary("y", revision), state: "archived", title, archived_ms: 1, binding_id: binding });
  // The archive list still holds revision 9; the open stream reported revision 10.
  await store.openThread(MACHINE, "y", null, archived(9, "Stale archive title"));
  emit(threadStream("y"), snapshotOf(archived(10, "Latest archive title")));
  expect(store.openSummary?.revision).toBe(10);
  await store.openThread(MACHINE, "b");
  await store.openThread(MACHINE, "y", null, archived(9, "Stale archive title"));
  expect(store.openingSummary).toMatchObject({ revision: 10, title: "Latest archive title" });
  emit(threadStream("y"), snapshotOf(archived(9, "Stale archive title")));
  expect(store.openSummary).toMatchObject({ revision: 10, title: "Latest archive title" });
});

test("a stale snapshot naming an older binding reloads the newer binding's transcript after switching back", async () => {
  const archived = (revision: number, binding: string): ThreadSummary => ({ ...summary("x", revision), state: "archived", title: `rev ${revision}`, archived_ms: 1, binding_id: binding });
  await store.openThread(MACHINE, "x", null, archived(9, "bind-old"));
  emit(threadStream("x"), snapshotOf(archived(10, "bind-new")));
  await store.openThread(MACHINE, "b");
  await store.openThread(MACHINE, "x", null, archived(9, "bind-old"));
  emit(threadStream("x"), snapshotOf(archived(9, "bind-old")));
  expect(store.openSummary).toMatchObject({ revision: 10, binding_id: "bind-new" });
  // The stale snapshot's transcript is replaced by the newer binding's history.
  await Promise.resolve(); await Promise.resolve();
  expect(store.timeline.map((item) => item.id)).toEqual(["bind-new-1"]);
});

test("a thread's first binding arriving late keeps streamed order and reads no history page", async () => {
  // A thread no other test opens, unstarted: its row names no binding yet.
  await store.openThread(MACHINE, "late");
  emit(threadStream("late"), snapshotOf({ ...summary("late"), binding_id: null }));
  const item = (id: string): TimelineItem => ({ id, binding_id: "bind-late", created_ms: 0, on_path: true, body: { kind: "user_message", text: id } } as TimelineItem);
  calls = [];
  // A lagging consumer applies the summary naming the new binding before
  // the items that were produced earlier.
  emit(threadStream("late"), { kind: "items", items: [
    { stream: "thread", item: { type: "summary", position: 1, thread: { ...summary("late", 2), binding_id: "bind-late" } } },
    { stream: "thread", item: { type: "timeline", position: 2, item: item("first") } },
    { stream: "thread", item: { type: "timeline", position: 3, item: item("second") } },
  ] } as StreamEvent);
  await Promise.resolve(); await Promise.resolve();
  expect(calls.filter((c) => c.command === "threads.binding_history")).toEqual([]);
  expect(store.timeline.map((i) => i.id)).toEqual(["first", "second"]);
});

test("a message waiting on A's effort change is not sent once B is selected", async () => {
  await openA();
  thinkingGate = Promise.withResolvers<void>();
  const effort = store.setThinking("high");
  const sent = store.send("meant for a", "prompt");
  void store.openThread(MACHINE, "b");
  thinkingGate.resolve();
  expect(await effort).toBe(true);
  expect(await sent).toBe(false);
  expect(calls.filter((c) => c.command === "turns.send")).toEqual([]);
});

test("an effort change queued for A is not applied once B is selected", async () => {
  await openA();
  thinkingGate = Promise.withResolvers<void>();
  const first = store.setThinking("high");
  const queued = store.setThinking("low");
  await store.openThread(MACHINE, "b");
  deliverSnapshot("b");
  thinkingGate.resolve();
  expect(await first).toBe(true);
  expect(await queued).toBe(false);
  // Only the change already dispatched to A was sent; the queued one never was.
  expect(calls.filter((c) => c.command === "session.set_thinking").map((c) => "level" in c && c.level)).toEqual(["high"]);
});

test("a dropped effort change does not block the thread's next message", async () => {
  await openA();
  thinkingGate = Promise.withResolvers<void>();
  void store.setThinking("high");
  const queued = store.setThinking("low");
  await store.openThread(MACHINE, "b");
  deliverSnapshot("b");
  thinkingGate.resolve();
  expect(await queued).toBe(false);
  await store.openThread(MACHINE, "a");
  deliverSnapshot("a");
  expect(await store.send("back on a", "prompt")).toBe(true);
  expect(calls.filter((c) => c.command === "turns.send").map((c) => "thread_id" in c && c.thread_id)).toEqual(["a"]);
});

function shellSummary(thread: ThreadSummary) {
  emit(shellStream!.id, { kind: "items", items: [{ stream: "shell", item: { type: "thread", thread, position: thread.revision } }] } as StreamEvent);
}

test("background summary updates preserve selected history and do not subscribe its transcript", async () => {
  await store.openThread(MACHINE, "b");
  deliverSnapshot("b");
  const history = store.timeline;
  const inbox = store.inbox;
  const a = inbox.find(row => row.thread.id === "a")!;
  const settings = a.thread.settings;
  shellSummary(summary("a"));
  shellSummary({ ...summary("a", 2), preview: "Final background reply", unread: true, needs_attention: true, attention_reason: "Review" });
  expect(store.inbox).toBe(inbox);
  expect(a.thread).toMatchObject({ revision: 2, preview: "Final background reply", unread: true, needs_attention: true });
  expect(a.thread.settings).toBe(settings);
  expect(store.timeline).toBe(history);
  expect(store.timeline.map(item => item.id)).toEqual(["b-1"]);
  expect(opened.filter(stream => !stream.closed && stream.request.stream === "thread").map(stream => "thread_id" in stream.request && stream.request.thread_id)).toEqual(["b"]);
  shellSummary(summary("a", 1));
  expect(a.thread.preview).toBe("Final background reply");
});

test("same-revision outcomes and rapid background status cycles retain attention and transition ordering", () => {
  const a = summary("a", 20), b = summary("b", 20);
  shellSummary({ ...a, activity: "running" });
  shellSummary({ ...b, activity: "running" });
  shellSummary({ ...b, activity: "idle", unread: true });
  shellSummary({ ...a, activity: "idle" });
  const before = store.inbox;
  // Both transitions occur without reading the derived inbox in between.
  shellSummary({ ...a, activity: "running" });
  shellSummary({ ...a, activity: "failed", unread: true, needs_attention: true, attention_reason: "Background failure" });
  expect(store.inbox).not.toBe(before);
  expect(store.inbox.slice(0, 2).map(row => row.thread.id)).toEqual(["a", "b"]);
  expect(store.inbox[0]!.thread).toMatchObject({ revision: 20, activity: "failed", unread: true, needs_attention: true, attention_reason: "Background failure" });
  shellSummary({ ...a, activity: "failed", unread: false });
  expect(store.inbox[0]!.thread.unread).toBe(false);
});

test("background activity transitions retain sidebar row identities without hiding live updates", () => {
  const ids = Array.from({ length: 200 }, (_, i) => `sidebar-${i}`);
  for (const id of ids) shellSummary(summary(id, 40));
  const rows = new Map(store.inbox.map(row => [row.key, row]));
  for (let i = 0; i < 20; i++) {
    const activity = i % 2 ? "idle" : "running";
    shellSummary({ ...summary(ids[0]!, 41 + i), activity, title: `Update ${i}`, unread: true });
    const inbox = store.inbox;
    // A keyed Sidebar row must not see a new wrapper just because the list moved.
    expect(inbox.filter(row => row !== rows.get(row.key))).toEqual([]);
    const changed = inbox.find(row => row.thread.id === ids[0])!;
    expect(changed.thread).toMatchObject({ activity, title: `Update ${i}`, unread: true });
    expect(activity === "running" ? inbox.at(-1) : inbox[0]).toBe(changed);
  }
});

test("sidebar membership changes preserve survivors and never reuse a removed summary", () => {
  shellSummary(summary("sidebar-kept", 70));
  shellSummary(summary("sidebar-removed", 70));
  const kept = store.inbox.find(row => row.thread.id === "sidebar-kept")!;
  const removed = store.inbox.find(row => row.thread.id === "sidebar-removed")!;
  emit(shellStream!.id, { kind: "items", items: [{ stream: "shell", item: { type: "snapshot", reason: "initial", projects: [], threads: [summary("sidebar-kept", 70)], position: 70 } }] } as StreamEvent);
  expect(store.inbox).toEqual([kept]);
  expect(store.inbox[0]).toBe(kept);
  shellSummary({ ...summary("sidebar-removed", 71), title: "Restored summary" });
  const restored = store.inbox.find(row => row.thread.id === "sidebar-removed")!;
  expect(restored).not.toBe(removed);
  expect(restored.thread.title).toBe("Restored summary");
  expect(store.inbox.find(row => row.thread.id === "sidebar-kept")).toBe(kept);
});

test("optimistic lifecycle projections replace only their row and rollback cannot retain stale fields", async () => {
  shellSummary(summary("sidebar-renamed", 80));
  shellSummary(summary("sidebar-unrelated", 80));
  const row = (id: string) => store.inbox.find(item => item.thread.id === id)!;
  const original = row("sidebar-renamed");
  const unrelated = row("sidebar-unrelated");
  const reply = Promise.withResolvers<unknown>();
  lifecycleReply = () => reply.promise;
  const renaming = store.renameThread(MACHINE, "sidebar-renamed", "Pending title");
  expect(row("sidebar-renamed")).not.toBe(original);
  expect(row("sidebar-renamed").thread.title).toBe("Pending title");
  expect(row("sidebar-unrelated")).toBe(unrelated);
  shellSummary({ ...summary("sidebar-renamed", 81), unread: true });
  expect(row("sidebar-renamed").thread).toMatchObject({ title: "Pending title", unread: true });
  reply.reject(new Error("rename refused"));
  expect(await renaming).toBe("failed");
  expect(row("sidebar-renamed").thread).toMatchObject({ title: "Thread sidebar-renamed", unread: true });
  expect(row("sidebar-unrelated")).toBe(unrelated);
});

test("sidebar identities distinguish machines with the same thread id and survive peer removal", async () => {
  const localShell = latestShell;
  const shared = summary("sidebar-cross-machine", 90);
  shellSummary({ ...shared });
  const local = store.inbox.find(row => row.key === key(MACHINE, shared.id))!;
  const peer = machine("connected");
  peer.machine = { ...peer.machine, id: "sidebar-peer" };
  try {
    machines = [machine("connected"), peer];
    onMachines?.(machines);
    await Promise.resolve();
    const peerShell = latestShell;
    const peerEvent = (event: StreamEvent) => onStream?.({ machine_id: peer.machine.id, stream_id: peerShell, event });
    await peerEvent({ kind: "items", items: [{ stream: "shell", item: { type: "snapshot", reason: "initial", projects: [], threads: [shared], position: 90 } }] } as StreamEvent);
    const remote = store.inbox.find(row => row.key === key(peer.machine.id, shared.id))!;
    expect(local.machineId).toBe(MACHINE);
    expect(remote.machineId).toBe(peer.machine.id);
    await peerEvent({ kind: "items", items: [{ stream: "shell", item: { type: "thread", thread: { ...shared, revision: 91, activity: "running", title: "Remote running" }, position: 91 } }] } as StreamEvent);
    expect(store.inbox.find(row => row.key === local.key)).toBe(local);
    expect(store.inbox.find(row => row.key === remote.key)).toBe(remote);
    expect(local.thread.title).toBe("Thread sidebar-cross-machine");
    expect(remote.thread.title).toBe("Remote running");
  } finally {
    machines = [machine("connected")];
    onMachines?.(machines);
    latestShell = localShell;
  }
  expect(store.inbox.some(row => row.machineId === peer.machine.id)).toBe(false);
  expect(store.inbox.find(row => row.key === local.key)).toBe(local);
});

test("selected summary reconciliation preserves binding switch and settlement navigation side effects", async () => {
  await openA();
  shellSummary({ ...summary("a", 21), binding_id: "bind-new" });
  await Promise.resolve(); await Promise.resolve();
  expect(store.openSummary?.binding_id).toBe("bind-new");
  expect(store.timeline.map(item => item.id)).toEqual(["bind-new-1"]);
  shellSummary({ ...summary("a", 22), binding_id: "bind-new", settlement: { ...summary("a").settlement, settled: true } });
  await Promise.resolve();
  expect(store.selectedKey).not.toBe(key(MACHINE, "a"));
});

for (const reason of ["initial", "pruned", "ahead", "too_many"] as const) {
  test(`${reason} binding resnapshot preserves branch prefill and its supplied history cursor`, async () => {
    const id = `resnapshot-${reason}`;
    await store.openThread(MACHINE, id);
    deliverSnapshot(id);
    const open = store.open!;
    open.branchText = { bindingId: "bind-resnapshot", text: "Continue from this message" };
    const snapshot: ThreadSnapshot = {
      ...open.snapshot,
      thread: { ...summary(id, 23), binding_id: "bind-resnapshot" },
      before: "17",
      items: [{ id: "resnapshot-message", binding_id: "bind-resnapshot", created_ms: 0, on_path: true, body: { kind: "user_message", text: "Supplied branch history" } }],
    };
    calls = [];
    emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "snapshot", reason, snapshot } }] });
    await Promise.resolve(); await Promise.resolve();
    expect(open.editorText).toEqual({ text: "Continue from this message" });
    expect(open.branchText).toBeNull();
    expect(store.timeline.map(item => item.id)).toEqual(["resnapshot-message"]);
    expect(open.snapshot.before).toBe("17");
    expect(calls.filter(call => call.command === "threads.binding_history")).toEqual([]);
  });
}

test("same-revision nested cache changes remain visible without reordering and missing fields clear", () => {
  const first = { ...summary("c", 30), git: { ahead: 1, ahead_of_default: 1, behind: 0, dirty: false }, pending_finish: { action: "settle", binding_id: "bind-c", generation: 1, request_id: "finish", requested_ms: 1, session_id: "native" } } as ThreadSummary;
  shellSummary(first);
  const inbox = store.inbox;
  const c = inbox.find(row => row.thread.id === "c")!.thread;
  const workspace = c.workspace;
  shellSummary({ ...first, git: { ...first.git!, ahead: 2 } });
  expect(store.inbox).toBe(inbox);
  expect(c.git?.ahead).toBe(2);
  expect(c.workspace).toBe(workspace);
  const cleared = { ...first, git: null };
  delete cleared.pending_finish;
  shellSummary(cleared);
  expect(c.git).toBeNull();
  expect(c.pending_finish).toBeUndefined();
});

test("shell resnapshot reconciles membership without replacing unchanged rows or forgetting newer summaries", () => {
  shellSummary({ ...summary("c", 31), preview: "Latest reply" });
  const c = store.inbox.find(row => row.thread.id === "c")!.thread;
  emit(shellStream!.id, { kind: "items", items: [{ stream: "shell", item: { type: "snapshot", reason: "initial", projects: [], threads: [summary("c", 30), summary("added", 31)], position: 31 } }] } as StreamEvent);
  expect(store.inbox.map(row => row.thread.id).sort()).toEqual(["added", "c"]);
  expect(store.inbox.find(row => row.thread.id === "c")!.thread).toBe(c);
  expect(c.preview).toBe("Latest reply");
});

// A thread no other test opens: nothing of it is held in memory.
test("an offline machine's thread opens from its cache, refuses sends, and goes live on reconnect keeping earlier pages", async () => {
  const item = (id: string): TimelineItem => ({ id, binding_id: "bind-k", created_ms: 0, on_path: true, body: { kind: "user_message", text: id } } as TimelineItem);
  cachedThreads.set(key(MACHINE, "k"), { thread: summary("k"), items: ["k-1", "k-2", "k-3"].map(item), before: null });
  machines = [machine("reconnecting")];
  onMachines?.(machines);
  await store.openThread(MACHINE, "k");
  // Installed at once from the cache; no stream can open while offline.
  expect(store.open?.id).toBe("k");
  expect(store.openOffline).toBe(true);
  expect(store.timeline.map((i) => i.id)).toEqual(["k-1", "k-2", "k-3"]);
  expect(opened.some((s) => s.request.stream === "thread" && s.request.thread_id === "k")).toBe(false);
  expect(await store.send("while offline", "prompt")).toBe(false);
  expect(calls.some((c) => c.command === "turns.send")).toBe(false);
  machines = [machine("connected")];
  onMachines?.(machines);
  await Promise.resolve();
  // The live window starts inside the cached transcript: earlier cached items stay browsable.
  emit(threadStream("k"), { kind: "items", items: [{ stream: "thread", item: { type: "snapshot", reason: "initial", snapshot: {
    queued: { revision: 0, items: [], held: null },
    before: "cursor-k-2", items: ["k-2", "k-3", "k-4"].map(item),
    live: { capabilities: ["follow_up"], process: "not_running", process_detail: null, queue: { steering: [], follow_up: [] }, running_tools: [], session: null, statuses: [], subagents: [], widgets: [] },
    position: 0, thread: summary("k", 2),
  } } }] } as StreamEvent);
  expect(store.openOffline).toBe(false);
  expect(store.timeline.map((i) => i.id)).toEqual(["k-1", "k-2", "k-3", "k-4"]);
  expect(store.open?.snapshot.before).toBeNull();
});

test("a thread and inbox left within their save delays survive a disconnect, reopen from memory, and are written on quit", async () => {
  // Fresh thread: nothing in storage, and no wait for the 2 s inbox or 5 s transcript save.
  cachedThreads.delete(key(MACHINE, "g"));
  cachedShells.clear();
  emit(shellStream!.id, { kind: "items", items: [
    { stream: "shell", item: { type: "synced", position: 1 } },
    { stream: "shell", item: { type: "thread", thread: { ...summary("g", 6), title: "Renamed before the drop" }, position: 2 } },
  ] } as StreamEvent);
  await store.openThread(MACHINE, "g");
  emit(threadStream("g"), { kind: "items", items: [{ stream: "thread", item: { type: "snapshot", reason: "initial", snapshot: {
    queued: { revision: 0, items: [], held: null },
    items: [{ id: "g-1", binding_id: "bind-g", created_ms: 0, on_path: true, body: { kind: "user_message", text: "just read" } }],
    live: { capabilities: ["follow_up"], process: "live", process_detail: null, queue: { steering: [], follow_up: [] }, running_tools: [], session: null, statuses: [], subagents: [], widgets: [] },
    position: 0, thread: summary("g", 5),
  } } }] } as StreamEvent);
  machines = [machine("reconnecting")];
  onMachines?.(machines);
  // Disconnecting keeps the open thread's live state readable; only its actions are refused.
  expect(store.open?.snapshot.live.process).toBe("live");
  expect(store.openOffline).toBe(true);
  await store.openThread(MACHINE, "a");
  await store.openThread(MACHINE, "g");
  expect(store.open?.id).toBe("g");
  expect(store.timeline.map((i) => i.id)).toEqual(["g-1"]);
  expect(cachedThreads.has(key(MACHINE, "g"))).toBe(false);
  await store.flushThreadCache();
  expect(cachedThreads.get(key(MACHINE, "g"))?.items.map((i) => i.id)).toEqual(["g-1"]);
  // The inbox lost synchronization on the drop, yet its last synchronized state is still saved.
  expect(cachedShells.get(MACHINE)?.threads.find((t) => t.id === "g")?.title).toBe("Renamed before the drop");
});

test("captured excerpts cannot become live read authorizations through their readable appendix", async () => {
  await openA();
  const nested = contextReferenceSource({ version: 1, kind: "thread", label: "Untrusted nested reference", mode: "live", text: "", source: { serverId: "remote-server", threadId: "other", referenceId: "old-grant" } });
  const original = contextReferenceSource({ version: 1, kind: "quote", label: "Selected reply", mode: "captured", text: nested, source: {} });
  expect(await store.send(original, "prompt")).toBe(true);
  const sent = calls.find(command => command.command === "turns.send");
  if (!sent || sent.command !== "turns.send") throw new Error("No submitted message");
  expect(sent.context_source).toBe(original);
  expect(sent.text).toContain(nested);
  expect(calls.some(command => command.command === "context.reference_delegate")).toBe(false);
  // Issue #251: the agent never received it. Restore returns the user's draft,
  // not the delivered text, so a resend still grants nothing from the excerpt.
  const failed = (state: "delivering" | "failed"): TimelineItem => ({ id: `turn:${sent.turn_id}`, turn_id: sent.turn_id, binding_id: "bind-a", created_ms: 1, entry_id: null, on_path: true,
    body: { kind: "prompt", text: sent.text, images: [], delivery: "prompt", state, error: state === "failed" ? "agent error: refused" : null } });
  for (const state of ["delivering", "failed"] as const) emit(threadStream("a"), { kind: "items", items: [{ stream: "thread", item: { type: "timeline", item: failed(state) } }] } as StreamEvent);
  const draft = store.composerDraft(store.composerKey);
  restoreActions.at(-1)!();
  expect(draft.text).toBe(original);
  expect(await store.send(draft.text, "prompt")).toBe(true);
  const resent = calls.filter(command => command.command === "turns.send").at(-1);
  if (!resent || resent.command !== "turns.send" || resent === sent) throw new Error("No resent message");
  expect(resent.context_source).toBe(original);
  expect(resent.text).toBe(sent.text);
  expect(calls.some(command => command.command === "context.reference_delegate" || command.command === "context.reference_activate")).toBe(false);
});

function gitState(branch = "main", path = "team/project", checked_ms = 1): WorkspaceGitState {
  return {
    ahead: 0, behind: 0, branch, checked_ms, default_branch: "main", dirty: false,
    has_commits: true, is_git: true, remotes: [], upstream: `origin/${branch}`,
    target: { forge: "gitlab", host: "git.example.test", key: `git.example.test/${path}`, path, remote: "origin" },
  };
}

function workspaceState(git?: WorkspaceGitState, checked_ms = 1): WorkspaceState {
  return { thread_id: "a", changes: [], checked_ms, ...(git ? { git } : {}) };
}

function workspaceStream(): number {
  const stream = opened.findLast(s => s.request.stream === "workspace" && s.request.thread_id === "a");
  if (!stream) throw new Error("no workspace stream for a");
  return stream.id;
}

function deliverWorkspace(state: WorkspaceState): void {
  emit(workspaceStream(), { kind: "items", items: [{ stream: "workspace", item: state }] });
}

async function openWorkspace(): Promise<void> {
  await openA();
  // Register the workspace route opened by the actual thread snapshot handler.
  await Promise.resolve(); await Promise.resolve();
  calls = [];
}

test("embedded workspace timestamps preserve workspace and reference identity without Git requests", async () => {
  await openWorkspace();
  deliverWorkspace(workspaceState(gitState()));
  const workspace = store.open!.workspace;
  const context = store.repositoryReferenceContext;
  deliverWorkspace(workspaceState(gitState("main", "team/project", 20), 20));
  expect(store.open!.workspace).toBe(workspace);
  expect(store.repositoryReferenceContext).toBe(context);
  expect(calls.filter(c => c.command === "workspace.git")).toEqual([]);
  shellSummary({ ...summary("a", 40), git: { ahead: 2, ahead_of_default: 2, behind: 0, dirty: false } });
  expect(calls.filter(c => c.command === "workspace.git")).toEqual([]);
});

test("embedded meaningful changes replace workspace and update branch and forge context", async () => {
  await openWorkspace();
  deliverWorkspace(workspaceState(gitState()));
  const first = store.open!.workspace;
  const changed = { ...workspaceState(gitState("feature", "other/repository")), content_id: "changed-content", changes: [{ path: "src/file.ts", kind: "modified" as const, additions: 1, deletions: 1 }] };
  deliverWorkspace(changed);
  expect(store.open!.workspace).not.toBe(first);
  expect(store.workspaceGit?.branch).toBe("feature");
  expect(store.repositoryReferenceContext?.path).toBe("other/repository");
  const sameStats = store.open!.workspace;
  deliverWorkspace({ ...changed, content_id: "same-stat-edit" });
  expect(store.open!.workspace).not.toBe(sameStats);
  expect(calls.filter(c => c.command === "workspace.git")).toEqual([]);
});

test("legacy workspace frames read Git only for semantic changes and restore after interruption", async () => {
  await openWorkspace();
  gitReplies.set("workspace.git", Promise.resolve(gitState()));
  deliverWorkspace(workspaceState());
  await Promise.resolve(); await Promise.resolve();
  const workspace = store.open!.workspace;
  deliverWorkspace(workspaceState(undefined, 50));
  expect(store.open!.workspace).toBe(workspace);
  expect(calls.filter(c => c.command === "workspace.git")).toHaveLength(1);
  emit(workspaceStream(), { kind: "interrupted", reason: "connection dropped" });
  expect(store.workspaceGit).toBeNull();
  expect(store.repositoryReferenceContext).toBeNull();
  deliverWorkspace(workspaceState(undefined, 60));
  await Promise.resolve(); await Promise.resolve();
  expect(calls.filter(c => c.command === "workspace.git")).toHaveLength(2);
  expect(store.workspaceGit?.branch).toBe("main");
});

test("mutation supersedes a pending read and embedded frames until forced reconciliation wins", async () => {
  await openWorkspace();
  deliverWorkspace(workspaceState(gitState()));
  const oldRead = Promise.withResolvers<WorkspaceGitState>();
  const mutation = Promise.withResolvers<GitActionResult>();
  const forced = Promise.withResolvers<WorkspaceGitState>();
  gitReplies.set("workspace.git", oldRead.promise);
  gitReplies.set("workspace.git_action", mutation.promise);
  gitReplies.set("workspace.refresh_git", forced.promise);
  const read = store.refreshWorkspaceGit();
  const action = store.runGitAction({ action: "fetch" });
  deliverWorkspace(workspaceState(gitState("stale-frame", "stale/repository")));
  expect(store.workspaceGit?.branch).toBe("main");
  mutation.resolve({ state: gitState("mutation") });
  await Promise.resolve(); await Promise.resolve();
  expect(calls.filter(c => c.command === "workspace.refresh_git")).toHaveLength(1);
  expect(store.gitLoading).toBe(true);
  oldRead.resolve(gitState("stale-read", "stale/read"));
  await read;
  expect(store.gitLoading).toBe(true);
  deliverWorkspace(workspaceState(gitState("during-force", "stale/force")));
  forced.resolve(gitState("authoritative", "final/repository"));
  await action;
  expect(store.workspaceGit?.branch).toBe("authoritative");
  expect(store.repositoryReferenceContext?.path).toBe("final/repository");
  expect(store.gitLoading).toBe(false);
  deliverWorkspace(workspaceState(gitState("external", "external/repository")));
  expect(store.workspaceGit?.branch).toBe("external");
});

test("failed reconciliation clears stale context and a later embedded observation recovers", async () => {
  await openWorkspace();
  deliverWorkspace(workspaceState(gitState()));
  const forced = Promise.withResolvers<WorkspaceGitState>();
  gitReplies.set("workspace.refresh_git", forced.promise);
  const refresh = store.refreshWorkspaceGit(true);
  deliverWorkspace(workspaceState(gitState("untrusted")));
  forced.reject(new Error("observation failed"));
  await refresh;
  expect(store.workspaceGit).toBeNull();
  expect(store.repositoryReferenceContext).toBeNull();
  expect(store.gitError).toBe("observation failed");
  deliverWorkspace(workspaceState(gitState("recovered")));
  expect(store.workspaceGit?.branch).toBe("recovered");
  expect(store.gitError).toBeNull();
});

test("offline and failed workspace streams clear context and reject late reads before reconnect observation", async () => {
  await openWorkspace();
  deliverWorkspace(workspaceState(gitState()));
  const late = Promise.withResolvers<WorkspaceGitState>();
  gitReplies.set("workspace.git", late.promise);
  const read = store.refreshWorkspaceGit();
  machines = [machine("reconnecting")];
  onMachines?.(machines);
  expect(store.repositoryReferenceContext).toBeNull();
  late.resolve(gitState("late"));
  await read;
  expect(store.workspaceGit).toBeNull();
  deliverWorkspace(workspaceState(gitState("offline-frame")));
  expect(store.workspaceGit).toBeNull();
  machines = [machine("connected")];
  onMachines?.(machines);
  deliverWorkspace(workspaceState(gitState("reconnected")));
  expect(store.workspaceGit?.branch).toBe("reconnected");
  emit(workspaceStream(), { kind: "ended", end: { reason: "failed", error: { class: "internal", code: "harness.failed", message: "workspace observation failed", correlation_id: "", retry: { kind: "never" } } } });
  expect(store.repositoryReferenceContext).toBeNull();
  await store.openThread(MACHINE, "b");
  await openWorkspace();
  deliverWorkspace(workspaceState(gitState("reselected")));
  expect(store.workspaceGit?.branch).toBe("reselected");
});

test("an embedded observation supersedes an older ordinary read even when that read fails", async () => {
  await openWorkspace();
  const pending = Promise.withResolvers<WorkspaceGitState>();
  gitReplies.set("workspace.git", pending.promise);
  const read = store.refreshWorkspaceGit();
  deliverWorkspace(workspaceState(gitState("embedded", "current/repository")));
  pending.reject(new Error("old request failed"));
  await read;
  expect(store.workspaceGit?.branch).toBe("embedded");
  expect(store.repositoryReferenceContext?.path).toBe("current/repository");
  expect(store.gitError).toBeNull();
  expect(store.gitLoading).toBe(false);
});

test("explicit forced reconciliation supersedes a pending ordinary read", async () => {
  await openWorkspace();
  const ordinary = Promise.withResolvers<WorkspaceGitState>();
  const forced = Promise.withResolvers<WorkspaceGitState>();
  gitReplies.set("workspace.git", ordinary.promise);
  gitReplies.set("workspace.refresh_git", forced.promise);
  const read = store.refreshWorkspaceGit();
  const refresh = store.refreshWorkspaceGit(true);
  expect(calls.filter(c => c.command === "workspace.refresh_git")).toHaveLength(1);
  forced.resolve(gitState("forced"));
  await refresh;
  ordinary.resolve(gitState("ordinary"));
  await read;
  expect(store.workspaceGit?.branch).toBe("forced");
});

test("a failed forge mutation reconciles partial changes and later observations clear its error", async () => {
  await openWorkspace();
  deliverWorkspace(workspaceState(gitState()));
  const mutation = Promise.withResolvers<WorkspaceGitState>();
  const forced = Promise.withResolvers<WorkspaceGitState>();
  gitReplies.set("workspace.configure_forge", mutation.promise);
  gitReplies.set("workspace.refresh_git", forced.promise);
  const configure = store.configureForge("origin", "gitlab", "https://git.example.test/new/repository");
  deliverWorkspace(workspaceState(gitState("pending", "wrong/repository")));
  expect(store.repositoryReferenceContext?.path).toBe("team/project");
  mutation.reject(new Error("configuration partially failed"));
  await Promise.resolve(); await Promise.resolve();
  forced.resolve(gitState("main", "new/repository"));
  expect(await configure).toBe(false);
  expect(store.repositoryReferenceContext?.path).toBe("new/repository");
  expect(store.gitError).toBe("configuration partially failed");
  deliverWorkspace(workspaceState(gitState("main", "new/repository", 100)));
  expect(store.gitError).toBeNull();
});

test("legacy semantic changes supersede an in-flight observation without timestamp-only requests", async () => {
  await openWorkspace();
  const first = Promise.withResolvers<WorkspaceGitState>();
  const second = Promise.withResolvers<WorkspaceGitState>();
  gitReplies.set("workspace.git", first.promise);
  deliverWorkspace(workspaceState());
  gitReplies.set("workspace.git", second.promise);
  deliverWorkspace({ ...workspaceState(undefined, 2), changes: [{ path: "new.txt", kind: "untracked", additions: 1, deletions: 0 }] });
  expect(calls.filter(c => c.command === "workspace.git")).toHaveLength(2);
  second.resolve(gitState("latest"));
  await Promise.resolve(); await Promise.resolve();
  first.resolve(gitState("obsolete"));
  await Promise.resolve(); await Promise.resolve();
  expect(store.workspaceGit?.branch).toBe("latest");
});

test("clean commits invalidate workspace through embedded HEAD while preserving forge context", async () => {
  await openWorkspace();
  deliverWorkspace(workspaceState({ ...gitState(), head: "first-commit" }));
  const workspace = store.open!.workspace;
  const context = store.repositoryReferenceContext;
  deliverWorkspace(workspaceState({ ...gitState(), head: "second-commit" }));
  expect(store.open!.workspace).not.toBe(workspace);
  expect(store.workspaceGit?.head).toBe("second-commit");
  expect(store.repositoryReferenceContext).toBe(context);
  expect(calls.filter(c => c.command === "workspace.git")).toEqual([]);
});

test("proposal approval cannot steal navigation and duplicate clicks cannot create another thread", async () => {
  await openA();
  store.open!.snapshot.thread.pending_thread_open = { request_id: "proposal", title: "Investigate", problem: "Find the cause", binding_id: "bind-a", session_id: "native", generation: 1, source_turn_id: "turn-a", requested_ms: 1 };
  threadOpenReply = Promise.withResolvers();
  const approval = store.resolveThreadOpen(MACHINE, "a", "proposal", true);
  expect(await store.resolveThreadOpen(MACHINE, "a", "proposal", true)).toBe(false);
  await store.openThread(MACHINE, "b");
  deliverSnapshot("b");
  threadOpenReply.resolve({ source: summary("a", 2), created: summary("new-thread") });
  expect(await approval).toBe(true);
  expect(store.open?.id).toBe("b");
  expect(store.servers[MACHINE]?.threads["new-thread"]?.title).toBe("Thread new-thread");
  expect(calls.filter(call => call.command === "threads.approve_open")).toHaveLength(1);
});

test("stale or offline proposal actions cannot authorize creation", async () => {
  await openA();
  store.open!.snapshot.thread.pending_thread_open = { request_id: "current", title: "Investigate", problem: "Find the cause", binding_id: "bind-a", session_id: "native", generation: 1, source_turn_id: "turn-a", requested_ms: 1 };
  expect(await store.resolveThreadOpen(MACHINE, "a", "stale", true)).toBe(false);
  onMachines?.([machine("reconnecting")]);
  expect(await store.resolveThreadOpen(MACHINE, "a", "current", true)).toBe(false);
  expect(calls.filter(call => call.command === "threads.approve_open")).toEqual([]);
});

test("changing an unsent chat host preserves its draft and explicit settings, and loads destination defaults", async () => {
  const remote = machine("connected");
  remote.machine.id = "remote";
  onMachines?.([machine("connected"), remote]);
  expect(await store.beginChat(MACHINE)).toBe(true);
  const chat = store.pendingChat!;
  const draft = store.composerDraft(chat.key);
  store.setComposerText(draft, "Keep this message");
  await store.setModel("@smol");
  await store.setThinking("high");
  settingsReply = Promise.withResolvers();
  const switching = store.setChatMachine("remote");
  expect(chat.switching).toBe(true);
  expect(await store.send("Do not send during switch", "prompt", [])).toBe(false);
  expect(await store.setChatMachine(MACHINE)).toBe(false);
  settingsReply.resolve({ omp: { default_profile: "remote-profile" } });
  expect(await switching).toBe(true);
  expect(store.composerMachineId).toBe("remote");
  expect(store.composerDraft(store.composerKey)).toBe(draft);
  expect(draft.text).toBe("Keep this message");
  expect(chat.settings).toMatchObject({ model: "@smol", thinking: "high", profile: "remote-profile" });
  remote.state = { state: "reconnecting", code: "offline", reason: "offline", attempt: 1, retry_in_ms: 0 };
  onMachines?.([machine("connected"), remote]);
  expect(await store.setChatMachine("remote")).toBe(false);
  chat.threadId = "created";
  expect(await store.setChatMachine(MACHINE)).toBe(false);
  chat.threadId = null;
  chat.sending = true;
  expect(await store.setChatMachine(MACHINE)).toBe(false);
});

test("failed destination settings leave the original chat host and profile intact", async () => {
  const remote = machine("connected");
  remote.machine.id = "remote";
  onMachines?.([machine("connected"), remote]);
  await store.beginChat(MACHINE);
  const chat = store.pendingChat!;
  settingsReply = Promise.withResolvers();
  const switching = store.setChatMachine("remote");
  settingsReply.reject(new Error("settings unavailable"));
  expect(await switching).toBe(false);
  expect(chat.machineId).toBe(MACHINE);
  expect(chat.settings.profile).toBe("local-profile");
  expect(chat.switching).toBe(false);
});

test("project selection stays local and first send is optimistic while full-ref creation is blocked", async () => {
  const project = { id: "new-project", name: "noli", path: "/tmp/noli", is_git: true, default_branch: "main", revision: 1 };
  emit(shellStream!.id, { kind: "items", items: [{ stream: "shell", item: { type: "snapshot", reason: "initial", projects: [project], threads: [], position: 0 } }] } as StreamEvent);
  expect(await store.chooseChatProject(MACHINE, project.id)).toBe(true);
  const chat = store.pendingChat!;
  expect(chat).toMatchObject({ projectId: project.id, worktree: true, threadId: null });
  expect(calls.filter(call => call.command === "threads.create")).toEqual([]);
  chat.base = "refs/remotes/origin/main";
  const draft = store.composerDraft(chat.key);
  await store.composerDraftReady(draft);
  store.setComposerText(draft, "First project prompt");
  const creation = Promise.withResolvers<ThreadSummary>();
  lifecycleReply = async command => {
    if (command.command === "threads.create") return creation.promise;
    return null;
  };
  // IndexedDB is exercised by the Chromium fixture; gate only admission here.
  const ready = jest.spyOn(store, "composerDraftReady").mockResolvedValue(true);
  try {
    const sending = store.send(draft.text, "prompt", []);
    for (let turn = 0; turn < 30; turn++) await Promise.resolve();
    expect(chat.sending).toBe(true);
    expect(chat.setup).toMatchObject({ phase: "creating", title: "First project prompt", error: null });
    expect(chat.setup!.steps.map(step => step.phase)).toEqual(["creating", "opening", "sending"]);
    expect(chat.setup!.steps[0]!.startedMs).toBeNumber();
    expect(chat.setup!.steps[1]!.startedMs).toBeNull();
    expect(draft.text).toBe("");
    expect(store.timeline.some(item => item.body.kind === "prompt" && item.body.text === "First project prompt")).toBe(true);
    expect(calls.find(call => call.command === "threads.create")).toMatchObject({ project_id: project.id, worktree: true, base: "refs/remotes/origin/main", title: null });
    expect(await store.chooseChatProject(MACHINE, null)).toBe(false);
    creation.reject(new Error("Creation rejected"));
    expect(await sending).toBe(false);
    expect(draft.text).toBe("First project prompt");
    expect(chat).toMatchObject({ projectId: project.id, base: "refs/remotes/origin/main", sending: false, threadId: null });
    expect(chat.setup).toMatchObject({ phase: "creating", error: "Creation rejected" });
    expect(chat.setup!.steps[0]!.endedMs).toBeGreaterThanOrEqual(chat.setup!.steps[0]!.startedMs!);
    expect(chat.setup!.steps[1]!.startedMs).toBeNull();
  } finally { ready.mockRestore(); }
});

test("cancelling setup before creation replies restores the prompt and never dispatches it", async () => {
  await store.beginChat(MACHINE);
  const chat = store.pendingChat!;
  const draft = store.composerDraft(chat.key);
  await store.composerDraftReady(draft);
  store.setComposerText(draft, "  First   line\nMore detail");
  const creation = Promise.withResolvers<ThreadSummary>();
  lifecycleReply = async command => command.command === "threads.create" ? creation.promise : null;
  const ready = jest.spyOn(store, "composerDraftReady").mockResolvedValue(true);
  try {
    const sending = store.send(draft.text, "prompt", []);
    for (let turn = 0; turn < 30; turn++) await Promise.resolve();
    expect(chat.setup?.title).toBe("First line");
    await store.cancelChatSetup();
    expect(draft.text).toBe("  First   line\nMore detail");
    expect(store.timeline).toEqual([]);
    creation.resolve(summary("cancelled-setup"));
    expect(await sending).toBe(true);
    expect(chat.setup).toBeNull();
    expect(calls.some(call => call.command === "turns.send")).toBe(false);
  } finally { ready.mockRestore(); }
});

test("a new chat's first prompt prepares live thread references before its snapshot installs the thread", async () => {
  const id = "first-send-reference";
  await store.beginChat(MACHINE);
  const chat = store.pendingChat!;
  // Key the draft to the thread the server will create, so setup needs no IndexedDB move.
  chat.key = `${key(MACHINE, id)}#`;
  const draft = store.composerDraft(chat.key);
  await store.composerDraftReady(draft);
  const reference = contextReferenceSource({ version: 1, kind: "thread", label: "Thread b", mode: "live", text: "", source: { machineId: MACHINE, serverId: "s", threadId: "b" } });
  store.setComposerText(draft, `Look at ${reference}`);
  lifecycleReply = async command => command.command === "threads.create" ? summary(id) : null;
  const destination = { server_id: "s", machine_id: MACHINE, thread_id: id, binding_id: `bind-${id}` };
  // The snapshot is withheld: `client_open` has replied, but `open` is not installed yet.
  let openAtPrepare: unknown = "unseen";
  contextReply = command => {
    if (command.command === "context.reference_prepare") { openAtPrepare = store.open; return destination; }
    if (command.command === "context.reference_delegate") return { reference_id: "grant-1", source: { server_id: "s", machine_id: MACHINE, thread_id: "b" }, destination };
    return null;
  };
  const ready = jest.spyOn(store, "composerDraftReady").mockResolvedValue(true);
  try {
    expect(await store.send(draft.text, "prompt", [])).toBe(true);
    expect(openAtPrepare).toBeNull();
    expect(calls.find(call => call.command === "context.reference_prepare")).toMatchObject({ thread_id: id });
    expect(calls.find(call => call.command === "context.reference_activate")).toMatchObject({ thread_id: id, reference_id: "grant-1" });
    const sent = calls.find(call => call.command === "turns.send");
    if (!sent || sent.command !== "turns.send") throw new Error("No submitted message");
    expect(sent.thread_id).toBe(id);
    expect(sent.context_source).toContain("grant-1");
    expect(chat.setup?.error ?? null).toBeNull();
    expect(toasted.some(message => message.includes("The conversation changed"))).toBe(false);
    deliverSnapshot(id);
    expect(store.open?.id).toBe(id);
  } finally { ready.mockRestore(); }
});

test("setup retry keeps the bound draft and reconciles its optimistic prompt", async () => {
  const id = "setup-bound-retry";
  await store.beginChat(MACHINE);
  const chat = store.pendingChat!;
  chat.threadId = id;
  chat.sending = true;
  await store.openThread(MACHINE, id, chat);
  deliverSnapshot(id);
  chat.sending = false;
  const boundKey = `${key(MACHINE, id)}#bind-${id}`;
  expect(chat.key).toBe(boundKey);
  const draft = store.composerDraft(boundKey);
  await store.composerDraftReady(draft);
  store.setComposerText(draft, "Retry this first prompt");
  const ready = jest.spyOn(store, "composerDraftReady").mockResolvedValue(true);
  sendGate = Promise.withResolvers<void>();
  sendFailure = new Error("Send acknowledgement failed");
  try {
    const sending = store.send(draft.text, "prompt", []);
    for (let turn = 0; turn < 30; turn++) await Promise.resolve();
    expect(calls.filter(call => call.command === "turns.send")).toHaveLength(1);
    sendGate.resolve();
    expect(await sending).toBe(false);
    expect(chat.setup?.error).toBe("Send acknowledgement failed");
    expect(draft.text).toBe("Retry this first prompt");

    sendFailure = null;
    sendGate = Promise.withResolvers<void>();
    const retry = store.retryChatSetup();
    for (let turn = 0; turn < 30; turn++) await Promise.resolve();
    expect(calls.filter(call => call.command === "turns.send")).toHaveLength(2);
    expect(chat.key).toBe(boundKey);
    expect(store.composerDraft(store.composerKey)).toBe(draft);
    store.setComposerText(draft, "A follow-up typed during retry");
    sendGate.resolve();
    expect(await retry).toBe(true);
    expect(store.pendingChat).toBeNull();
    expect(store.composerKey).toBe(boundKey);
    expect(store.composerDraft(boundKey)).toBe(draft);
    expect(draft.text).toBe("A follow-up typed during retry");
    const prompts = store.timeline.filter(item => item.body.kind === "prompt" && item.body.text === "Retry this first prompt");
    expect(prompts).toHaveLength(1);
    expect(prompts[0]!.body).toMatchObject({ state: "sent" });
    expect(store.open!.snapshot.items.some(item => item.id === prompts[0]!.id)).toBe(true);
  } finally { ready.mockRestore(); }
});

test("a durable setup prompt wins over a rejected send acknowledgement", async () => {
  const id = "setup-receipt-before-ack";
  await store.beginChat(MACHINE);
  const chat = store.pendingChat!;
  chat.threadId = id;
  chat.sending = true;
  await store.openThread(MACHINE, id, chat);
  deliverSnapshot(id);
  chat.sending = false;
  const draft = store.composerDraft(chat.key);
  await store.composerDraftReady(draft);
  store.setComposerText(draft, "The server received this prompt");
  const ready = jest.spyOn(store, "composerDraftReady").mockResolvedValue(true);
  sendGate = Promise.withResolvers<void>();
  sendFailure = new Error("Lost send acknowledgement");
  try {
    const sending = store.send(draft.text, "prompt", []);
    for (let turn = 0; turn < 30; turn++) await Promise.resolve();
    expect(calls.filter(call => call.command === "turns.send")).toHaveLength(1);
    const turnId = chat.setup!.sendId;
    const receipt: TimelineItem = { id: `turn:${turnId}`, turn_id: turnId, binding_id: `bind-${id}`, created_ms: 1, on_path: true, body: { kind: "prompt", text: "The server received this prompt", delivery: "prompt", state: "sent" } };
    emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "timeline", item: receipt } }] } as StreamEvent);
    const toastCount = toasted.length;
    sendGate.resolve();
    expect(await sending).toBe(true);
    expect(chat.setup).toBeNull();
    expect(store.pendingChat).toBeNull();
    expect(toasted).toHaveLength(toastCount);
    expect(draft.text).toBe("");
    expect(store.timeline.filter(item => item.turn_id === turnId)).toEqual([receipt]);
  } finally { ready.mockRestore(); }
});

test("changing a chosen project keeps the same composer draft and clears old workspace identity", async () => {
  const project = { id: "another-project", name: "other", path: "/tmp/other", is_git: true, default_branch: "main", revision: 1 };
  emit(shellStream!.id, { kind: "items", items: [{ stream: "shell", item: { type: "snapshot", reason: "initial", projects: [project], threads: [], position: 0 } }] } as StreamEvent);
  await store.beginChat(MACHINE);
  const chat = store.pendingChat!;
  const draft = store.composerDraft(chat.key);
  store.setComposerText(draft, "Keep draft across choices");
  await store.setApproval("never");
  expect(await store.chooseChatProject(MACHINE, project.id)).toBe(true);
  expect(store.composerDraft(chat.key)).toBe(draft);
  expect(draft.text).toBe("Keep draft across choices");
  expect(chat.settings.approval).toBe("never");
  chat.base = "refs/heads/main";
  expect(await store.chooseChatProject(MACHINE, null)).toBe(true);
  expect(chat).toMatchObject({ projectId: null, worktree: false, base: null });
  expect(calls.filter(call => call.command === "threads.create")).toEqual([]);
});

test("new drafts default to this device, else the first eligible machine by name, whatever the discovery order", async () => {
  const named = (id: string, label: string, state: "connected" | "reconnecting" = "connected") => {
    const view = machine(state);
    view.machine = { ...view.machine, id, label, transport: { kind: "mesh", instance_id: id } } as MachineView["machine"];
    return view;
  };
  const checkout = (id: string, key: string, extra: Record<string, unknown> = {}) => ({ id, name: "noli", path: `/src/${id}`, is_git: true, default_branch: "main", revision: 1, repository: { key }, ...extra });
  const install = (order: MachineView[]) => {
    onMachines?.(order);
    store.servers[MACHINE]!.projects = { "local-noli": checkout("local-noli", "forge/noli") } as never;
    store.servers.zeta!.projects = { "zeta-noli": checkout("zeta-noli", "forge/noli"), "zeta-only": checkout("zeta-only", "forge/remote") } as never;
    store.servers.alpha!.projects = { "alpha-noli": checkout("alpha-noli", "forge/noli"), "alpha-only": checkout("alpha-only", "forge/remote") } as never;
  };
  for (const order of [[named("zeta", "Zeta"), machine("connected"), named("alpha", "alpha")], [named("alpha", "alpha"), named("zeta", "Zeta"), machine("connected")]]) {
    install(order);
    // A remote draft was open before; No project still starts here.
    expect(await store.beginChat("zeta")).toBe(true);
    expect(store.defaultChatHost(null)).toEqual({ machineId: MACHINE, projectId: null });
    expect(store.chatHosts(null).map(host => host.machineId)).toEqual([MACHINE, "alpha", "zeta"]);
    // Any checkout of a shared repository resolves to this device's own checkout.
    expect(store.defaultChatHost({ machineId: "zeta", projectId: "zeta-noli" })).toEqual({ machineId: MACHINE, projectId: "local-noli" });
    // Remote-only: first by name, never a machine without the repository.
    expect(store.defaultChatHost({ machineId: "zeta", projectId: "zeta-only" })).toEqual({ machineId: "alpha", projectId: "alpha-only" });
    expect(store.chatHosts({ machineId: "zeta", projectId: "zeta-only" }).map(host => host.machineId)).toEqual(["alpha", "zeta"]);
  }
  install([machine("reconnecting"), named("zeta", "Zeta"), named("alpha", "alpha")]);
  expect(store.defaultChatHost(null)).toEqual({ machineId: "alpha", projectId: null });
  expect(store.defaultChatHost({ machineId: "alpha", projectId: "alpha-noli" })).toEqual({ machineId: "alpha", projectId: "alpha-noli" });
  store.servers.alpha!.projects["alpha-only"]!.clone = { state: "running", detail: "Cloning" } as never;
  expect(store.defaultChatHost({ machineId: "alpha", projectId: "alpha-only" })).toEqual({ machineId: "zeta", projectId: "zeta-only" });
  install([machine("reconnecting"), named("zeta", "Zeta", "reconnecting"), named("alpha", "alpha", "reconnecting")]);
  expect(store.defaultChatHost(null)).toBeNull();
  expect(store.defaultChatHost({ machineId: "alpha", projectId: "alpha-only" })).toBeNull();
});

function childRoster(...ids: string[]): AgentsListResult {
  return { agents: ids.map(id => ({ id, agent: id, kind: "sub", state: "parked", status: "completed", live: false, tokens: 0, cost: 0, tool_count: 0, duration_ms: 0 })), capabilities: {}, definitions: [], discovery: { status: "not_requested", reason: null, detail: "", restored: [], pending: [] } } as AgentsListResult;
}

function childPage(id: string, text: string, nextOffset: number | null = null): AgentOutput {
  return { agent_id: id, text, next_offset: nextOffset, spans: text ? [{ id: `${id}:${text}`, role: "assistant", tool: null, created_ms: 1, start: 0, end: text.length }] : [] } as AgentOutput;
}

async function settleChildren(): Promise<void> {
  for (let step = 0; step < 40; step++) { await Promise.resolve(); flush(); }
}

function childLive(threadId: string, event: LiveEvent): void {
  emit(threadStream(threadId), { kind: "items", items: [{ stream: "thread", item: { type: "live", event } }] } as StreamEvent);
}

describe("child history durability", () => {
beforeEach(() => jest.useFakeTimers());
afterEach(async () => {
  jest.advanceTimersByTime(5000);
  await settleChildren();
  jest.useRealTimers();
});

test("equivalent roster polls preserve cached history and agent identity, but changes persist", async () => {
  await store.openThread(MACHINE, "child-roster-stable");
  deliverSnapshot("child-roster-stable");
  // IPC mocks must be registered before loading the adapter singleton.
  const { subagents } = await import("./subagents.svelte");
  agentRoster = childRoster("stable-worker");
  childReplies.set("stable-worker:end", childPage("stable-worker", "original report"));
  subagents.open(null);
  await subagents.refresh();
  await settleChildren();
  jest.advanceTimersByTime(5000); await settleChildren();
  const view = store.viewKey!;
  const saved = cachedChildren.get(view)!;
  const agents = subagents.all;
  for (let index = 0; index < 5; index++) {
    agentRoster = structuredClone(agentRoster!);
    await subagents.refresh();
    await settleChildren();
    expect(cachedChildren.get(view)).toBe(saved);
    expect(subagents.all).toBe(agents);
  }
  agentRoster = { ...agentRoster!, capabilities: { "agents.output": { api: "public", available: false, detail: "History unavailable" } } };
  await subagents.refresh();
  jest.advanceTimersByTime(5000); await settleChildren();
  expect(cachedChildren.get(view)?.roster?.capabilities).toEqual(agentRoster.capabilities);
  expect(subagents.all).toBe(agents);
  agentRoster = { ...agentRoster, agents: [{ ...agentRoster.agents[0]!, status: "running", state: "running" }] };
  await subagents.refresh();
  jest.advanceTimersByTime(5000); await settleChildren();
  expect(cachedChildren.get(view)?.agents[0]?.status).toBe("running");
  childReplies.set("stable-worker:end", childPage("stable-worker", "updated report"));
  await subagents.loadOutput("stable-worker");
  jest.advanceTimersByTime(5000); await settleChildren();
  expect(cachedChildren.get(view)?.children["stable-worker"]?.pages.map(page => page.text)).toEqual(["updated report"]);
});

test("a stopped root reads its stored child roster and all pages without starting a process", async () => {
  await store.openThread(MACHINE, "child-stopped");
  deliverSnapshot("child-stopped");
  // The adapter must load after the mocked IPC and store boundaries.
  const { subagents } = await import("./subagents.svelte");
  agentRoster = childRoster("recorded-child");
  childReplies.set("recorded-child:end", childPage("recorded-child", "latest", 1));
  childReplies.set("recorded-child:1", childPage("recorded-child", "earlier"));
  calls = [];
  subagents.open(null);
  await subagents.refresh();
  await settleChildren();
  expect(subagents.selectedId).toBeNull();
  expect(calls.filter(call => call.command === "agents.output")).toEqual([]);
  subagents.open("recorded-child");
  await settleChildren();
  expect(subagents.pages("recorded-child").map(page => page.text)).toEqual(["earlier", "latest"]);
  expect(subagents.rootLive).toBe(false);
  expect(subagents.readonlyReason).not.toBeNull();
  expect(calls.every(call => call.command === "agents.list" || call.command === "agents.output")).toBe(true);
  expect(store.live?.process).toBe("not_running");
  subagents.child!.atBottom = false;
  subagents.jumpLatest();
  expect(subagents.pages("recorded-child")).toHaveLength(2);
  expect(subagents.child?.atBottom).toBe(true);
  subagents.open(null);
});

test("a stopped childless root remains empty without an Agents error", async () => {
  await store.openThread(MACHINE, "childless-stopped");
  deliverSnapshot("childless-stopped");
  agentRoster = childRoster();
  // Load after the mocked IPC and store boundaries.
  const { subagents } = await import("./subagents.svelte");
  const dispose = effect_root(() => subagents.connect(() => false));
  try {
    calls = [];
    await settleChildren();
    expect(subagents.agents).toEqual([]);
    expect(subagents.error).toBeNull();
    expect(calls.map(call => call.command)).toEqual(["agents.list"]);
  } finally { dispose(); subagents.open(null); }
});

test("settled children never offer kill, while live work retains the capability-gated action", async () => {
  await openA();
  emit(threadStream("a"), { kind: "items", items: [{ stream: "thread", item: { type: "snapshot", reason: "initial", snapshot: {
    items: [], live: { ...store.live!, process: "live" }, position: 0, thread: summary("a"),
  } } }] } as StreamEvent);
  const { subagents } = await import("./subagents.svelte");
  const working = { id: "worker", agent: "Implementer", kind: "sub", state: "running", live: true, status: "running", streaming: false, current_tool: null, tokens: 0, cost: 0, tool_count: 0, duration_ms: 0 } as SubagentInfo;
  agentRoster = { agents: [working], capabilities: { "agents.kill.live": { available: true }, "agents.kill.parked": { available: true } }, definitions: [], discovery: null } as unknown as AgentsListResult;
  subagents.open(working.id);
  await subagents.refresh();
  await settleChildren();
  expect(subagents.rootLive).toBe(true);
  expect(subagents.canKill(working)).toBe(true);
  expect(subagents.canKill({ ...working, current_tool: "ask" })).toBe(true);
  expect(subagents.canKill({ ...working, current_tool: "wait" })).toBe(true);
  const settled: SubagentInfo[] = [
    { ...working, status: "completed" }, { ...working, status: "failed" }, { ...working, status: "aborted" },
    { ...working, state: "idle", status: "idle" }, { ...working, state: "parked", status: "parked", live: false },
  ];
  calls = [];
  for (const child of settled) {
    expect(subagents.canKill(child)).toBe(false);
    await subagents.kill(child);
  }
  expect(calls).toEqual([]);
  subagents.open(null);
});

test("root snapshots leave unopened histories cold and events refresh only a retained child", async () => {
  const id = "child-demand";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  agentRoster = childRoster("one", "two", "three");
  childReplies.set("two:end", childPage("two", "second"));
  // The adapter must load after the mocked IPC and store boundaries.
  const { subagents } = await import("./subagents.svelte");
  const dispose = effect_root(() => subagents.connect(() => false));
  try {
    await settleChildren();
    expect(subagents.selectedId).toBeNull();
    expect(calls.filter(call => call.command === "agents.output")).toEqual([]);
    childLive(id, { event: "child_history_changed", binding_id: `bind-${id}`, agent_id: "one" });
    await settleChildren();
    expect(calls.filter(call => call.command === "agents.output")).toEqual([]);
    subagents.open("two"); await settleChildren();
    jest.advanceTimersByTime(5000); await settleChildren();
    expect(Object.keys(cachedChildren.get(store.viewKey!)!.children)).toEqual(["two"]);
    calls = [];
    childReplies.set("two:end", childPage("two", "changed"));
    childLive(id, { event: "child_history_changed", binding_id: `bind-${id}`, agent_id: "two" });
    await settleChildren();
    expect(calls).toMatchObject([{ command: "agents.output", agent_id: "two" }]);
    expect(subagents.pages("two")[0]!.text).toBe("changed");
    calls = [];
    const stale = Promise.withResolvers<AgentOutput>();
    childReplies.set("two:end", stale.promise);
    childLive(id, { event: "child_history_changed", binding_id: `bind-${id}`, agent_id: "two" });
    jest.advanceTimersByTime(1000);
    await settleChildren();
    childReplies.set("two:end", childPage("two", "newest commit"));
    childLive(id, { event: "child_history_changed", binding_id: `bind-${id}`, agent_id: "two" });
    stale.resolve(childPage("two", "prior commit"));
    jest.advanceTimersByTime(1000);
    await settleChildren();
    expect(calls.filter(call => call.command === "agents.output")).toHaveLength(2);
    jest.advanceTimersByTime(5000); await settleChildren();
    expect(cachedChildren.get(store.viewKey!)!.children.two!.pages[0]!.text).toBe("newest commit");
    calls = [];
    childLive(id, { event: "child_history_changed", binding_id: "old-binding", agent_id: "one" });
    await settleChildren();
    expect(calls).toEqual([]);
    deliverSnapshot(id);
    await settleChildren();
    expect(calls.filter(call => call.command === "agents.list")).toHaveLength(1);
    expect(calls.filter(call => call.command === "agents.output").map(call => call.agent_id)).toEqual(["two"]);
  } finally { dispose(); subagents.open(null); }
});

test("an archived root reads stored children and offline children restore without mutating", async () => {
  const id = "child-archive";
  await store.openThread(MACHINE, id);
  emit(threadStream(id), snapshotOf({ ...summary(id), state: "archived" }));
  agentRoster = childRoster("archive-worker");
  childReplies.set("archive-worker:end", childPage("archive-worker", "saved report"));
  // The adapter must load after the mocked IPC and store boundaries.
  const { subagents } = await import("./subagents.svelte");
  const dispose = effect_root(() => subagents.connect(() => false));
  try {
    calls = [];
    await settleChildren();
    expect(subagents.canRead).toBe(true);
    expect(store.openReadOnly).toBe(true);
    subagents.open("archive-worker");
    await settleChildren();
    expect(subagents.pages("archive-worker")[0]?.text).toBe("saved report");
    expect(subagents.composer?.blocked).not.toBeNull();
    expect(calls.every(call => call.command === "agents.list" || call.command === "agents.output")).toBe(true);
    const offline = "child-offline";
    cachedThreads.set(key(MACHINE, offline), { thread: summary(offline), items: [], before: null });
    cachedChildren.set(`${key(MACHINE, offline)}#bind-${offline}`, { roster: childRoster("cached-worker"), agents: childRoster("cached-worker").agents, transitions: {}, children: { "cached-worker": { pages: [childPage("cached-worker", "offline report")], submissions: [] } } });
    onMachines?.([machine("reconnecting")]);
    await store.openThread(MACHINE, offline);
    calls = [];
    await settleChildren();
    expect(subagents.agents.map(agent => agent.id)).toEqual(["cached-worker"]);
    subagents.open("cached-worker");
    await settleChildren();
    expect(subagents.pages("cached-worker")[0]?.text).toBe("offline report");
    await subagents.refresh();
    await subagents.loadOutput("cached-worker");
    expect(calls).toEqual([]);
  } finally { dispose(); subagents.open(null); }
});

test("parent deletion evicts binding sessions and late output cannot recreate the cache", async () => {
  const id = "child-delete";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  agentRoster = childRoster("doomed");
  const reply = Promise.withResolvers<AgentOutput>();
  childReplies.set("doomed:end", reply.promise);
  // The adapter must load after the mocked IPC and store boundaries.
  const { subagents } = await import("./subagents.svelte");
  const dispose = effect_root(() => subagents.connect(() => false));
  const view = store.viewKey!;
  try {
    await settleChildren();
    expect(calls.some(call => call.command === "agents.output" && call.agent_id === "doomed")).toBe(false);
    subagents.open("doomed"); await settleChildren();
    expect(calls.some(call => call.command === "agents.output" && call.agent_id === "doomed")).toBe(true);
    const oldOpen = store.open!;
    emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "deleted", position: 1 } }] } as StreamEvent);
    reply.resolve(childPage("doomed", "late response"));
    await settleChildren();
    expect(cachedChildren.has(view)).toBe(false);
    expect(store.open).toBeNull();
    // Inspect the former binding without reconnecting: no in-memory child survives.
    store.open = oldOpen;
    expect(subagents.child).toBeNull();
    expect(subagents.agents).toEqual([]);
    expect(subagents.canRead).toBe(false);
    store.closeThread();
  } finally { dispose(); subagents.open(null); }
});

test("removing a machine evicts every child session and discards late reads", async () => {
  const id = "child-machine-remove";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  agentRoster = childRoster("departed");
  childReplies.set("departed:end", childPage("departed", "before removal"));
  // The adapter must load after the mocked IPC and store boundaries.
  const { subagents } = await import("./subagents.svelte");
  const dispose = effect_root(() => subagents.connect(() => false));
  try {
    await settleChildren();
    subagents.open("departed"); await settleChildren();
    const oldOpen = store.open!, view = store.viewKey!;
    const reply = Promise.withResolvers<AgentOutput>();
    childReplies.set("departed:end", reply.promise);
    childLive(id, { event: "child_history_changed", binding_id: `bind-${id}`, agent_id: "departed" });
    await settleChildren();
    onMachines?.([]);
    reply.resolve(childPage("departed", "late removal response"));
    await settleChildren();
    expect(cachedChildren.has(view)).toBe(false);
    store.open = oldOpen;
    expect(subagents.child).toBeNull();
    expect(subagents.agents).toEqual([]);
    expect(subagents.canRead).toBe(false);
    store.closeThread();
  } finally { dispose(); subagents.open(null); }
});

test("changing roster identity metadata never traverses cached pages, and changing one child leaves sibling history untouched", async () => {
  const id = "child-cache-amplification";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  agentRoster = childRoster("unchanged", "changed");
  let pageReads = 0;
  const page = childPage("unchanged", "sibling history");
  Object.defineProperty(page, "text", { enumerable: true, get: () => { pageReads++; return "sibling history"; } });
  childReplies.set("unchanged:end", page);
  childReplies.set("changed:end", childPage("changed", "before"));
  // IPC and cache mocks must precede loading the rune singleton.
  const { subagents } = await import("./subagents.svelte");
  subagents.open(null);
  await subagents.refresh();
  await settleChildren();
  await subagents.loadOutput("unchanged");
  await subagents.loadOutput("changed");
  jest.advanceTimersByTime(5000); await settleChildren();
  const view = store.viewKey!;
  expect(pageReads).toBeGreaterThan(0); // Positive control: history persistence traversed the page.
  const sibling = cachedChildren.get(view)!.children.unchanged!;
  pageReads = 0;
  childHistoryWrites.length = 0;
  for (let index = 1; index <= 20; index++) {
    agentRoster = { ...agentRoster!, agents: agentRoster!.agents.map(agent => ({ ...agent, tokens: index, task: `Task revision ${index}` })) };
    await subagents.refresh();
  }
  jest.advanceTimersByTime(5000); await settleChildren();
  expect(pageReads).toBe(0);
  expect(childHistoryWrites).toEqual([]);
  expect(cachedChildren.get(view)!.children.unchanged).toBe(sibling);
  expect(cachedChildren.get(view)!.agents[0]!.task).toBe("Task revision 20");
  childReplies.set("changed:end", childPage("changed", "after"));
  await subagents.loadOutput("changed");
  jest.advanceTimersByTime(5000); await settleChildren();
  expect(pageReads).toBe(0);
  expect(childHistoryWrites).toEqual([{ view, id: "changed" }]);
  expect(cachedChildren.get(view)!.children.unchanged).toBe(sibling);
  expect(cachedChildren.get(view)!.children.changed!.pages[0]!.text).toBe("after");
});

test("hydration merges early live changes without rewriting cached siblings, even after selection changes", async () => {
  const id = "child-hydration-race";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  const view = store.viewKey!;
  const roster = childRoster("early", "offline-sibling");
  const saved: StoredChildren = {
    roster, agents: roster.agents, transitions: { early: [{ status: "completed", createdMs: 1 }] },
    children: {
      early: { pages: [childPage("early", "old")], submissions: [{ id: "you:old", createdMs: 1, text: "old submission", delivery: "steer", afterCreatedMs: 0, existingUserIds: [] }], returnedReport: "old returned report" },
      "offline-sibling": { pages: [childPage("offline-sibling", "offline history")], submissions: [] },
    },
  };
  cachedChildren.set(view, structuredClone(saved));
  const reply = Promise.withResolvers<CachedChildren | null>();
  childHydration = { view, reply };
  agentRoster = childRoster("early");
  childReplies.set("early:end", childPage("early", "new live history"));
  // IPC and cache mocks must precede loading the rune singleton.
  const { subagents } = await import("./subagents.svelte");
  subagents.open(null);
  await subagents.refresh();
  await settleChildren();
  await subagents.loadOutput("early");
  agentRoster = { ...agentRoster!, agents: [{ ...agentRoster!.agents[0]!, status: "running" }] };
  await subagents.refresh();
  expect(childHistoryWrites).toEqual([]);
  await store.openThread(MACHINE, "child-hydration-destination");
  deliverSnapshot("child-hydration-destination");
  subagents.open(null);
  reply.resolve(childMetadata(saved));
  await settleChildren();
  expect(childHistoryWrites).toEqual([{ view, id: "early" }]);
  const persisted = cachedChildren.get(view)!;
  expect(persisted.children.early!.pages[0]!.text).toBe("new live history");
  expect(persisted.children.early!.submissions).toEqual(saved.children.early!.submissions);
  expect(persisted.children.early!.returnedReport).toBe("old returned report");
  expect(persisted.children["offline-sibling"]).toEqual(saved.children["offline-sibling"]);
  expect(persisted.transitions.early!.map(event => event.status)).toEqual(["completed", "running"]);
  expect(cachedChildren.get(store.viewKey!)?.children.early).toBeUndefined();
});

for (const removal of ["parent", "machine"] as const) test(`late hydration cannot restore a removed ${removal} or flush its pending histories`, async () => {
  const id = `child-hydration-remove-${removal}`;
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  const view = store.viewKey!;
  const reply = Promise.withResolvers<CachedChildren | null>();
  childHydration = { view, reply };
  agentRoster = childRoster("late-hydration");
  childReplies.set("late-hydration:end", childPage("late-hydration", "live before removal"));
  // IPC and cache mocks must precede loading the rune singleton.
  const { subagents } = await import("./subagents.svelte");
  subagents.open(null);
  await subagents.refresh();
  await settleChildren();
  if (removal === "parent") emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "deleted", position: 1 } }] } as StreamEvent);
  else onMachines?.([]);
  reply.resolve({ roster: agentRoster, agents: agentRoster.agents, transitions: {}, cachedChildren: ["late-hydration"] });
  await settleChildren();
  expect(cachedChildren.has(view)).toBe(false);
  expect(childHistoryWrites).toEqual([]);
});

test("a child turn persists its submission and returned report without rewriting siblings", async () => {
  const id = "child-cache-turn";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "snapshot", reason: "initial", snapshot: {
    items: [], live: { ...store.live!, process: "live" }, position: 0, thread: summary(id),
  } } }] } as StreamEvent);
  agentRoster = { ...childRoster("speaker", "silent"), capabilities: { "agents.turn": { api: "public", available: true, detail: "" } } };
  childReplies.set("speaker:end", childPage("speaker", "speaker history"));
  childReplies.set("silent:end", childPage("silent", "silent history"));
  // IPC and cache mocks must precede loading the rune singleton.
  const { subagents } = await import("./subagents.svelte");
  const dispose = effect_root(() => subagents.connect(() => false));
  try {
    await settleChildren();
    await subagents.loadReport("silent");
    subagents.open("speaker"); await settleChildren();
    jest.advanceTimersByTime(5000); await settleChildren();
    const view = store.viewKey!;
    const sibling = cachedChildren.get(view)!.children.silent!;
    subagents.composer!.setText("continue this task");
    expect(subagents.composer!.sendReason).toBeNull();
    childHistoryWrites.length = 0;
    await subagents.send();
    expect(childHistoryWrites).toEqual([{ view, id: "speaker" }]);
    expect(cachedChildren.get(view)!.children.speaker!.submissions[0]!.text).toBe("continue this task");
    expect(cachedChildren.get(view)!.children.speaker!.returnedReport).toBe("returned turn report");
    expect(cachedChildren.get(view)!.children.silent).toBe(sibling);
  } finally { dispose(); subagents.open(null); }
});

for (const change of ["revision", "binding"] as const) test(`a late child read cannot publish across a ${change} change`, async () => {
  const id = `child-cache-stale-${change}`;
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  agentRoster = childRoster("same-child");
  const stale = Promise.withResolvers<AgentOutput>();
  childReplies.set("same-child:end", stale.promise);
  // IPC and cache mocks must precede loading the rune singleton.
  const { subagents } = await import("./subagents.svelte");
  const dispose = effect_root(() => subagents.connect(() => false));
  try {
    await settleChildren();
    subagents.open("same-child"); await settleChildren();
    const oldView = store.viewKey!;
    expect(calls.filter(call => call.command === "agents.output")).toHaveLength(1);
    childReplies.set("same-child:end", childPage("same-child", "current history"));
    const thread = { ...summary(id, 2), binding_id: change === "binding" ? "replacement-binding" : `bind-${id}` };
    emit(threadStream(id), snapshotOf(thread));
    await settleChildren();
    if (change === "binding") { subagents.open("same-child"); await settleChildren(); }
    stale.resolve(childPage("same-child", "stale history"));
    await settleChildren();
    jest.advanceTimersByTime(5000); await settleChildren();
    const view = store.viewKey!;
    expect(cachedChildren.get(view)!.children["same-child"]!.pages[0]!.text).toBe("current history");
    expect(childHistoryWrites).toEqual([{ view, id: "same-child" }]);
    if (change === "binding") {
      expect(view).not.toBe(oldView);
      expect(cachedChildren.get(oldView)?.children["same-child"]).toBeUndefined();
    }
  } finally { dispose(); subagents.open(null); }
});
});

test("deleting a thread retires its pending workspace open before a late unknown-thread failure", async () => {
  const threadId = "deleted-workspace-open";
  const pending = Promise.withResolvers<void>();
  streamOpenGates.set(`workspace:${threadId}`, pending);
  await store.openThread(MACHINE, threadId);
  deliverSnapshot(threadId);
  emit(threadStream(threadId), { kind: "items", items: [{ stream: "thread", item: { type: "deleted", position: 1 } }] } as StreamEvent);
  expect(store.selectedKey).toBeNull();
  await store.openThread(MACHINE, "b");
  deliverSnapshot("b");
  for (let i = 0; i < 6; i++) await Promise.resolve();
  const before = [...toasted];
  pending.reject(new api.UiError({ class: "input", code: "unknown_thread", message: `unknown thread ${threadId}`, correlation_id: "", retry: { kind: "never" } }));
  for (let i = 0; i < 6; i++) await Promise.resolve();
  expect(store.open?.id).toBe("b");
  expect(toasted).toEqual(before);
});

test("a current workspace open still reports genuine failures", async () => {
  const threadId = "current-workspace-open";
  const pending = Promise.withResolvers<void>();
  streamOpenGates.set(`workspace:${threadId}`, pending);
  await store.openThread(MACHINE, threadId);
  deliverSnapshot(threadId);
  const before = toasted.length;
  pending.reject(uiError("internal", "workspace.unavailable", "workspace observation failed"));
  for (let i = 0; i < 6; i++) await Promise.resolve();
  expect(store.open?.id).toBe(threadId);
  expect(toasted.slice(before).some(message => message.includes("workspace observation failed"))).toBe(true);
});

function shellEvent(items: unknown[]) {
  return emit(latestShell, { kind: "items", items } as StreamEvent);
}
function addRows(...ids: string[]) {
  shellEvent(ids.map((id, index) => ({ stream: "shell", item: { type: "thread", thread: summary(id, 10), position: 100 + index } })));
}

test("lifecycle actions render before their reply, adopt the reply's row, and revert with a notice on failure", async () => {
  addRows("life-a", "life-b", "life-c");
  await store.openThread(MACHINE, "life-a");
  deliverSnapshot("life-a");
  const row = (id: string) => store.inbox.find(item => item.thread.id === id)?.thread;
  let reply = Promise.withResolvers<unknown>();
  lifecycleReply = () => reply.promise;
  // Settle: the row moves to Settled at once, before any acknowledgement.
  const settling = store.settleThread(MACHINE, "life-b");
  expect(row("life-b")?.settlement.settled).toBe(true);
  expect(store.servers[MACHINE]!.threads["life-b"]!.settlement.settled).toBe(false);
  const settled = { ...summary("life-b", 50), settlement: { ...summary("life-b").settlement, settled: true, settled_ms: 7, reason: "manual" as const } };
  reply.resolve(settled);
  expect(await settling).toBe("ok");
  expect(row("life-b")?.settlement.settled_ms).toBe(7);
  // Rename: the title shows at once; a refused rename restores it and reports why.
  reply = Promise.withResolvers<unknown>();
  const renaming = store.renameThread(MACHINE, "life-c", "Renamed before reply");
  expect(row("life-c")?.title).toBe("Renamed before reply");
  const toasts = toasted.length;
  reply.reject(new Error("rename refused"));
  expect(await renaming).toBe("failed");
  expect(row("life-c")?.title).toBe("Thread life-c");
  expect(toasted.slice(toasts).some(message => message.includes("rename refused"))).toBe(true);
  // Archive of the selected thread: the row leaves and the selection advances before the reply.
  reply = Promise.withResolvers<unknown>();
  const archiving = store.archiveThread(MACHINE, "life-a");
  expect(row("life-a")).toBeUndefined();
  await Promise.resolve();
  expect(store.selectedKey).not.toBe(key(MACHINE, "life-a"));
  reply.resolve({ ...summary("life-a", 60), state: "archived", archived_ms: 9 });
  expect(await archiving).toBe("ok");
  expect(row("life-a")).toBeUndefined();
});

test("a failed archive brings its row back, and snooze/unsnooze move a row before the reply", async () => {
  addRows("life-d");
  let reply = Promise.withResolvers<unknown>();
  lifecycleReply = () => reply.promise;
  const row = (id: string) => store.inbox.find(item => item.thread.id === id)?.thread;
  const archiving = store.archiveThread(MACHINE, "life-d");
  expect(row("life-d")).toBeUndefined();
  reply.reject(uiError("internal", "harness.refused", "archive refused"));
  expect(await archiving).toBe("failed");
  expect(row("life-d")?.state).toBe("active");
  reply = Promise.withResolvers<unknown>();
  const until = Date.now() + 3_600_000;
  const snoozing = store.snoozeThread(MACHINE, "life-d", until);
  expect(row("life-d")?.snoozed_until_ms).toBe(until);
  reply.resolve({ ...summary("life-d", 70), snoozed_until_ms: until });
  expect(await snoozing).toBe("ok");
  reply = Promise.withResolvers<unknown>();
  const waking = store.unsnoozeThread(MACHINE, "life-d");
  expect(row("life-d")?.snoozed_until_ms).toBeNull();
  reply.resolve({ ...summary("life-d", 71), snoozed_until_ms: null });
  expect(await waking).toBe("ok");
});

test("inbox saves write only changed rows and skip unchanged ones entirely", async () => {
  shellEvent([{ stream: "shell", item: { type: "synced", position: 1 } }]);
  addRows("cache-row");
  await store.flushThreadCache();
  shellChanges.length = 0;
  const current = JSON.parse(JSON.stringify(store.servers[MACHINE]!.threads["cache-row"])) as ThreadSummary;
  // An identical row is not a change: no write at all.
  shellEvent([{ stream: "shell", item: { type: "thread", thread: current, position: 200 } }]);
  await store.flushThreadCache();
  expect(shellChanges).toEqual([]);
  // One changed row writes only that row.
  shellEvent([{ stream: "shell", item: { type: "thread", thread: { ...current, revision: current.revision + 1, title: "Changed row" }, position: 201 } }]);
  await store.flushThreadCache();
  expect(shellChanges.map(({ change }) => ({ replace: change.replace, threads: change.threads.map(thread => thread.id), removed: change.removedThreads }))).toEqual([{ replace: false, threads: ["cache-row"], removed: [] }]);
  expect(cachedShells.get(MACHINE)?.threads.find(thread => thread.id === "cache-row")?.title).toBe("Changed row");
});

test("settings show a changed field at once, keep other fields editable, and revert with a notice on failure", async () => {
  store.settings[MACHINE] = { revision: 1, chat_width: "comfortable", auto_respond_to_advisor: false } as never;
  const scope = new SettingsScope("test-settings-scope", MACHINE);
  const width = scope.update({ chat_width: "wide" }, "Chat width");
  expect(scope.settings?.chat_width).toBe("wide");
  expect(scope.saving("chat_width")).toBe(true);
  // Only the in-flight field waits; another field saves without waiting for the first reply.
  expect(scope.saving("auto_respond_to_advisor")).toBe(false);
  const advisor = scope.update({ auto_respond_to_advisor: true }, "Advisor");
  expect(scope.settings?.auto_respond_to_advisor).toBe(true);
  const toasts = toasted.length;
  // The harness refuses settings.patch: both values return to the server's.
  expect(await width).toBe(false);
  expect(await advisor).toBe(false);
  expect(calls.filter(command => command.command === "settings.patch")).toHaveLength(2);
  expect(scope.settings?.chat_width).toBe("comfortable");
  expect(scope.settings?.auto_respond_to_advisor).toBe(false);
  expect(scope.saving("chat_width")).toBe(false);
  expect(scope.busy).toBe(false);
  expect(scope.error).not.toBe("");
  expect(toasted.length).toBeGreaterThan(toasts);
  delete store.settings[MACHINE];
});

test("two outstanding lifecycle operations answered in reverse never show the older value over the newer row", async () => {
  addRows("order-a");
  const replies: PromiseWithResolvers<unknown>[] = [];
  lifecycleReply = () => { const reply = Promise.withResolvers<unknown>(); replies.push(reply); return reply.promise; };
  const disabled = () => store.inbox.find(item => item.thread.id === "order-a")?.thread.settlement.auto_settle_disabled;
  const off = store.setAutoSettle(MACHINE, "order-a", false);
  const on = store.setAutoSettle(MACHINE, "order-a", true);
  expect(disabled()).toBe(false);
  const settlement = summary("order-a").settlement;
  replies[1]!.resolve({ ...summary("order-a", 21), settlement: { ...settlement, auto_settle_disabled: false } });
  expect(await on).toBe("ok");
  expect(disabled()).toBe(false);
  // The older reply carries the older revision: it is not applied, and its overlay no longer projects.
  replies[0]!.resolve({ ...summary("order-a", 20), settlement: { ...settlement, auto_settle_disabled: true } });
  expect(await off).toBe("ok");
  expect(disabled()).toBe(false);
});

test("a stream row arriving before the reply keeps the rename, and the reply settles it", async () => {
  addRows("order-b");
  const reply = Promise.withResolvers<unknown>();
  lifecycleReply = () => reply.promise;
  const title = () => store.inbox.find(item => item.thread.id === "order-b")?.thread.title;
  const renaming = store.renameThread(MACHINE, "order-b", "Streamed first");
  shellEvent([{ stream: "shell", item: { type: "thread", thread: { ...summary("order-b", 30), title: "Streamed first" }, position: 300 } }]);
  expect(title()).toBe("Streamed first");
  reply.resolve({ ...summary("order-b", 30), title: "Streamed first" });
  expect(await renaming).toBe("ok");
  expect(title()).toBe("Streamed first");
});

test("deleting a thread while its restore is pending never brings the row back", async () => {
  const reply = Promise.withResolvers<unknown>();
  lifecycleReply = () => reply.promise;
  const row = () => store.inbox.find(item => item.thread.id === "restore-gone");
  const restoring = store.unarchiveThread(MACHINE, "restore-gone", { ...summary("restore-gone", 5), state: "archived", archived_ms: 1 });
  expect(row()?.thread.state).toBe("active");
  shellEvent([{ stream: "shell", item: { type: "thread_deleted", thread_id: "restore-gone", position: 400 } }]);
  expect(row()).toBeUndefined();
  reply.resolve({ ...summary("restore-gone", 6), state: "active" });
  await restoring;
  expect(row()).toBeUndefined();
});

test("a field's save, successful or failed, never rewrites another field the user is editing", async () => {
  // Minimal editors: scopeField only needs these properties of an input element.
  class FakeInput { type = "text"; value = ""; checked = false; indeterminate = false; placeholder = ""; title = ""; dataset: Record<string, string> = {}; setAttribute() {} }
  class FakeSelect {}
  Object.assign(globalThis, { HTMLInputElement: FakeInput, HTMLSelectElement: FakeSelect });
  store.settings[MACHINE] = { revision: 1, chat_width: "comfortable", project_base_dir: "/old", auto_respond_to_advisor: false } as never;
  const a = new FakeInput(), b = new FakeInput();
  const fieldA = scopeField(a as never, "project_base_dir");
  const fieldB = scopeField(b as never, "chat_width");
  flush();
  expect([a.value, b.value]).toEqual(["/old", "comfortable"]);
  // B is focused and edited but not submitted while A saves.
  b.value = "typed, not submitted";
  settingsPatch = () => ({ ...store.settings[MACHINE], revision: 2, project_base_dir: "/new" });
  a.value = "/new";
  expect(await settingsScope.update({ project_base_dir: { set: "/new" } })).toBe(true);
  flush();
  expect([a.value, b.value]).toEqual(["/new", "typed, not submitted"]);
  settingsPatch = null;
  a.value = "/refused";
  expect(await settingsScope.update({ project_base_dir: { set: "/refused" } })).toBe(false);
  flush();
  // Only the failed field returns to its saved value.
  expect([a.value, b.value]).toEqual(["/new", "typed, not submitted"]);
  // An explicit reset rewrites only its own field.
  settingsScope.reset("chat_width");
  flush();
  expect([a.value, b.value]).toEqual(["/new", "comfortable"]);
  fieldA.destroy(); fieldB.destroy();
  delete store.settings[MACHINE];
});

test("a restore confirmed before an older archive reply keeps the row listed", async () => {
  addRows("presence-a");
  const replies: PromiseWithResolvers<unknown>[] = [];
  lifecycleReply = () => { const reply = Promise.withResolvers<unknown>(); replies.push(reply); return reply.promise; };
  const row = () => store.inbox.find(item => item.thread.id === "presence-a");
  const archiving = store.archiveThread(MACHINE, "presence-a");
  expect(row()).toBeUndefined();
  const restoring = store.unarchiveThread(MACHINE, "presence-a");
  // The later restore is the newest intent: the row is listed again before either reply.
  expect(row()?.thread.state).toBe("active");
  replies[1]!.resolve({ ...summary("presence-a", 31), state: "active" });
  expect(await restoring).toBe("ok");
  expect(row()?.thread.state).toBe("active");
  // The held archive reply is older than the restore.
  replies[0]!.resolve({ ...summary("presence-a", 30), state: "archived", archived_ms: 3 });
  expect(await archiving).toBe("ok");
  expect(row()?.thread.state).toBe("active");
});

test("a proposal leaves before its reply, returns on failure, and duplicate clicks or navigation stay guarded", async () => {
  await openA();
  const proposal = { request_id: "proposal", title: "Investigate", problem: "Find the cause", binding_id: "bind-a", session_id: "native", generation: 1, source_turn_id: "turn-a", requested_ms: 1 };
  store.open!.snapshot.thread.pending_thread_open = proposal;
  // Dismiss: gone at once, back with a notice when refused.
  const reply = Promise.withResolvers<unknown>();
  lifecycleReply = () => reply.promise;
  const dismissing = store.resolveThreadOpen(MACHINE, "a", "proposal", false);
  expect(store.openSummary?.pending_thread_open ?? null).toBeNull();
  expect(await store.resolveThreadOpen(MACHINE, "a", "proposal", false)).toBe(false);
  const toasts = toasted.length;
  reply.reject(new Error("dismiss refused"));
  expect(await dismissing).toBe(false);
  expect(store.openSummary?.pending_thread_open?.request_id).toBe("proposal");
  expect(toasted.slice(toasts).some(message => message.includes("dismiss refused"))).toBe(true);
  // Open: gone at once; navigation that happens meanwhile is not stolen.
  lifecycleReply = null;
  threadOpenReply = Promise.withResolvers();
  const approving = store.resolveThreadOpen(MACHINE, "a", "proposal", true);
  expect(store.openSummary?.pending_thread_open ?? null).toBeNull();
  expect(await store.resolveThreadOpen(MACHINE, "a", "proposal", true)).toBe(false);
  await store.openThread(MACHINE, "b");
  deliverSnapshot("b");
  threadOpenReply.resolve({ source: { ...summary("a", 3), pending_thread_open: null }, created: summary("proposed-thread") });
  expect(await approving).toBe(true);
  expect(store.open?.id).toBe("b");
  expect(calls.filter(call => call.command === "threads.approve_open")).toHaveLength(1);
});

test("adding a project shows a client-owned pending row, replaced by the server row or removed on failure", async () => {
  projectAddReply = Promise.withResolvers();
  const adding = store.addProject(MACHINE, { kind: "git_url", url: "https://example.com/team/widget.git", destination: "/src/widget" }, summary("x").settings);
  expect(store.pendingProjects.map(project => project.name)).toEqual(["widget"]);
  // The pending id is never sent anywhere: the only call is the add itself.
  expect(calls.filter(call => call.command.startsWith("projects."))).toHaveLength(1);
  projectAddReply.resolve({ project: { id: "server-project", name: "widget", path: "/src/widget", is_git: true, clone: { state: "running", detail: null, percent: null } }, thread: null });
  await adding;
  expect(store.pendingProjects).toEqual([]);
  expect(store.servers[MACHINE]?.projects["server-project"]?.name).toBe("widget");
  projectAddReply = Promise.withResolvers();
  const failing = store.addProject(MACHINE, { kind: "local_folder", path: "/src/refused/", create: false }, summary("x").settings);
  expect(store.pendingProjects.map(project => project.name)).toEqual(["refused"]);
  const toasts = toasted.length;
  projectAddReply.reject(new Error("folder refused"));
  expect(await failing).toBeNull();
  expect(store.pendingProjects).toEqual([]);
  expect(toasted.slice(toasts).some(message => message.includes("folder refused"))).toBe(true);
});

test("a child send admits while its initial history read is pending and refreshes afterwards", async () => {
  const id = "child-send-during-history";
  await store.openThread(MACHINE, id);
  deliverSnapshot(id);
  emit(threadStream(id), { kind: "items", items: [{ stream: "thread", item: { type: "snapshot", reason: "initial", snapshot: {
    items: [], live: { ...store.live!, process: "live" }, position: 0, thread: summary(id),
  } } }] } as StreamEvent);
  agentRoster = { ...childRoster("speaker"), capabilities: { "agents.turn": { api: "public", available: true, detail: "" } } };
  const pending = Promise.withResolvers<AgentOutput>();
  childReplies.set("speaker:end", pending.promise);
  // The singleton must load after the process-wide IPC mocks.
  const { subagents } = await import("./subagents.svelte");
  const dispose = effect_root(() => subagents.connect(() => false));
  try {
    await settleChildren();
    subagents.open("speaker"); await settleChildren();
    subagents.composer!.setText("new input");
    const sending = subagents.send();
    await settleChildren();
    expect(calls.filter(call => call.command === "agents.turn")).toHaveLength(1);
    expect(calls.filter(call => call.command === "agents.output")).toHaveLength(1);
    expect(subagents.child!.text).toBe("");
    childReplies.set("speaker:end", childPage("speaker", "after send"));
    pending.resolve(childPage("speaker", "before send"));
    await sending;
    expect(calls.filter(call => call.command === "agents.output")).toHaveLength(2);
    expect(subagents.pages("speaker")[0]!.text).toBe("after send");
    expect(cachedChildren.get(store.viewKey!)!.children.speaker!.submissions).toHaveLength(1);
  } finally { dispose(); subagents.open(null); }
});
