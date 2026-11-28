/// <reference types="bun" />
// Responsiveness regressions, measured by counters instead of clocks.
//
// `Markdown.svelte` parses only when a mounted instance's input pair changes:
// the displayed text (`contextDisplayText(source)`) or, for message Markdown,
// the identity of `store.repositoryReferenceContext`. These tests rebuild the
// conversation rows exactly as `ThreadView.svelte` does
// (`groupCommunicationRows(conversationRows(timeline, running tools, drafts,
// live order))`), list every `source` each row hands to `<Markdown>`, and count
// historical Markdown input changes: one per pre-existing row whose inputs
// differ (or that vanished), plus one per pre-existing row with message
// Markdown whenever the repository context identity changed. Every count is a
// deterministic upper bound on historical reparses; nothing here reads a clock.
// The browser qualification harness (`app/scripts/qualification`) measures the
// same quantity in the real renderer with counters around the actual `marked`
// calls; this file pins it at the store boundary so a regression fails in
// `bun test` first.
//
// The store is the real one, driven through a fake app shell exactly like
// `thread-selection.test.ts`: only the IPC boundary (`./api`) is replaced.
import { beforeEach, expect, mock, test } from "bun:test";
import * as api from "./api";
import { readFile } from "node:fs/promises";
import { compileModule } from "svelte/compiler";
import type { LiveEvent, MachineView, ServerInfo, Settings, StreamEnvelope, StreamEvent, StreamRequest, ThreadSummary, TimelineItem, UiCommand, WorkspaceGitState, WorkspaceState } from "@melonsmasher/noli-contracts";
import type { CachedShell, CachedThread } from "./thread-cache";
import { conversationRows, type ActivityEntry, type ConversationItem, groupCommunicationRows, type GroupedConversationRow, readableOutput } from "@melonsmasher/noli-presentation/timeline";
import { contextDisplayText } from "@melonsmasher/noli-presentation/composer";
import { streamRouter } from "./stream-router";
// @ts-ignore Svelte does not publish declarations for its client test runtime.
import { flush } from "svelte/internal/client";

const MACHINE = "responsiveness-harness";

interface Opened { id: number; request: StreamRequest; closed: boolean }
let machines: MachineView[] = [];
let opened: Opened[] = [];
let calls: UiCommand[] = [];
// The store and its stream router are process-wide singletons that another test
// file may already have booted and whose closed stream ids the router remembers:
// this file's ids live in their own range.
let nextStream = 1_000_000;

// `mock.module` is process-wide: keep every real export (notably `UiError`, which
// other test files construct and match) and replace only the shell boundary.
mock.module("./api", () => ({
  ...api,
  clientMachines: async () => machines,
  clientOpen: async (_machine: string, request: StreamRequest) => {
    const id = nextStream++;
    opened.push({ id, request, closed: false });
    return id;
  },
  clientClose: async (_machine: string, id: number) => {
    const stream = opened.find((s) => s.id === id);
    if (stream) stream.closed = true;
    return null;
  },
  clientCall: async (_machine: string, command: UiCommand) => {
    calls.push(command);
    if (command.command === "threads.mark_read") return { command: command.command, result: summary(command.thread_id) };
    return { command: command.command, result: null };
  },
  machineReconnect: async () => null,
  onMachines: async () => () => {},
  startStreams: async () => {},
}));

mock.module("./toasts.svelte", () => ({
  toasts: { push: () => {}, error: () => {} },
}));

// Bun has no IndexedDB: the cache is an in-memory map behind the same module boundary.
const cachedThreads = new Map<string, CachedThread>();
mock.module("./thread-cache", () => ({
  threadCache: {
    loadShell: async () => null,
    saveShell: async (_machineId: string, _value: CachedShell) => {},
    loadThread: async (machineId: string, threadId: string) => cachedThreads.get(`${machineId}/${threadId}`) ?? null,
    saveThread: async (machineId: string, threadId: string, value: CachedThread) => { cachedThreads.set(`${machineId}/${threadId}`, value); },
    deleteThread: async (machineId: string, threadId: string) => { cachedThreads.delete(`${machineId}/${threadId}`); },
    forgetMachine: async () => {},
  },
}));

// Dynamic: the store must load after the module mocks above are registered.
const { store } = await import("./store.svelte");

function machine(): MachineView {
  return {
    machine: { id: MACHINE, label: "Harness", hostname: "harness", name_override: null, transport: { kind: "local" } },
    state: { state: "connected", server: { arch: "aarch64", auth: { methods: [] }, hostname: "harness", label: "Harness", os: "macos", server_id: "s", server_version: "0", wire_versions: [1] }, session: { method: "peer_credentials", scopes: [], session_id: "x", expires_ms: null } },
  } as MachineView;
}

function summary(id: string, revision = 1): ThreadSummary {
  return {
    activity: "idle", archived_ms: null, attention_reason: null, binding_id: `bind-${id}`, changes: [], created_ms: 0, git: null, id,
    last_activity_ms: 0, needs_attention: false, pending_finish: null, presentation: {}, preview: "", project_id: null, revision,
    settings: { approval: "agent_default", model: null, thinking: null, profile: "default" },
    settlement: { auto_settle_disabled: false, kept_active: false, reason: null, settled: false, settled_ms: null },
    snoozed_until_ms: null, state: "active", title: `Thread ${id}`, unread: false,
    workspace: { kind: "checkout", path: "/tmp", branch: "main", base: null },
  } as ThreadSummary;
}

function gitState(checked_ms: number): WorkspaceGitState {
  return {
    ahead: 0, behind: 0, branch: "main", checked_ms, default_branch: "main", dirty: false,
    has_commits: true, is_git: true, remotes: [], upstream: "origin/main",
    target: { forge: "gitlab", host: "git.example.test", key: "git.example.test/team/project", path: "team/project", remote: "origin" },
  };
}

/** Delivers an envelope the way the shell does: through the router the store registered with `startStreams`. */
function emit(stream: number, event: StreamEvent) {
  return streamRouter.route({ machine_id: MACHINE, stream_id: stream, event });
}

function streamOf(kind: StreamRequest["stream"], threadId?: string): number {
  const stream = opened.findLast((s) => !s.closed && s.request.stream === kind && (threadId === undefined || ("thread_id" in s.request && s.request.thread_id === threadId)));
  if (!stream) throw new Error(`no open ${kind} stream${threadId ? ` for ${threadId}` : ""}`);
  return stream.id;
}

const OTHERS = ["a1", "a2", "a3", "a4", "a5", "a6", "a7", "a8"];

/** A Markdown-heavy reply: headings, lists, links, forge references and a fenced code block. */
function reply(n: number): string {
  return [
    `## Step ${n}`,
    "",
    `The change touches \`module_${n}\` and fixes #${n + 100}; see [the notes](https://example.test/notes/${n}).`,
    "",
    `- first point for ${n}`,
    `- second point with **emphasis** and _style_`,
    "",
    "```ts",
    `export function step${n}(input: number): number {`,
    `  return input * ${n} + ${n % 7};`,
    "}",
    "```",
  ].join("\n");
}

function base(id: string, item: string, n: number): Omit<TimelineItem, "body"> {
  return { id: `${id}-${item}`, binding_id: `bind-${id}`, created_ms: n, entry_id: `entry-${item}`, on_path: true, turn_id: `turn-${n}` };
}

/** `pairs` prompt/reply exchanges; every fifth reply also thinks and runs a completed tool. */
function history(id: string, pairs: number): TimelineItem[] {
  const items: TimelineItem[] = [];
  for (let n = 0; n < pairs; n++) {
    items.push({ ...base(id, `u${n}`, n), body: { kind: "prompt", delivery: "prompt", state: "sent", text: `Question ${n}: why does \`step${n}\` *round* the way it does?` } });
    const blocks: Extract<TimelineItem["body"], { kind: "assistant" }>["blocks"] = [];
    if (n % 5 === 0) {
      blocks.push({ type: "thinking", text: `Considering **step ${n}** carefully.` });
      blocks.push({ type: "tool_call", call_id: `${id}-call-${n}`, name: "web_fetch", arguments: { url: `https://example.test/${n}` }, result: { is_error: false, text: `# Page ${n}\n\nFetched *content* ${n}.` } });
    }
    blocks.push({ type: "text", text: reply(n) });
    items.push({ ...base(id, `r${n}`, n), body: { kind: "assistant", aborted: false, blocks, model: "harness-model", error: null } });
  }
  return items;
}

function deliverSnapshot(id: string, items: TimelineItem[]) {
  emit(streamOf("thread", id), { kind: "items", items: [{ stream: "thread", item: { type: "snapshot", reason: "initial", snapshot: {
    queued: { revision: 0, items: [], held: null },
    items,
    live: { capabilities: ["steer", "follow_up"], process: "live", process_detail: null, queue: { steering: [], follow_up: [] }, running_tools: [], session: null, statuses: [], subagents: [], widgets: [] },
    position: 0, thread: summary(id),
  } } }] } as StreamEvent);
}

function live(id: string, event: LiveEvent) {
  emit(streamOf("thread", id), { kind: "items", items: [{ stream: "thread", item: { type: "live", event } }] });
}

function timeline(id: string, item: TimelineItem, position: number) {
  emit(streamOf("thread", id), { kind: "items", items: [{ stream: "thread", item: { type: "timeline", position, item } }] });
}

function deliverWorkspace(id: string, state: WorkspaceState) {
  emit(streamOf("workspace", id), { kind: "items", items: [{ stream: "workspace", item: state }] });
}

/** Opens `id` with `pairs` of history and an observed forge context, as a user would see it. */
async function openWithHistory(id: string, pairs: number): Promise<void> {
  await store.openThread(MACHINE, id);
  deliverSnapshot(id, history(id, pairs));
  // The snapshot handler opens the workspace stream; its `clientOpen` reply is a microtask.
  await Promise.resolve(); await Promise.resolve();
  deliverWorkspace(id, { thread_id: id, changes: [], checked_ms: 1, git: gitState(1) });
  expect(store.open?.id).toBe(id);
  expect(store.repositoryReferenceContext?.path).toBe("team/project");
}

beforeEach(async () => {
  store.closeThread();
  machines = [machine()];
  opened = opened.filter((s) => !s.closed);
  calls = [];
  // Re-register this suite's machine after another suite removed the singleton's
  // prior machine; assigning `machines` alone does not recreate its server state.
  store.booted = false;
  await store.boot();
  await store.retryStartup();
  await Promise.resolve();
  expect(store.isConnected(MACHINE)).toBe(true);
  await emit(streamOf("shell"), { kind: "items", items: [{ stream: "shell", item: { type: "snapshot", reason: "initial", projects: [], threads: [...OTHERS, "b1", "b2", "b3"].map((id) => summary(id)), position: 0 } }] } as StreamEvent);
  flush();
});

// ---------------------------------------------------------------------------
// The row-building path and the Markdown inputs of each row.

interface MarkdownInput { text: string; message: boolean }

/** The rows `ThreadView.svelte` builds for the open, current conversation. */
function rows(): GroupedConversationRow[] {
  const open = store.open;
  if (!open) return [];
  const items: ConversationItem[] = store.timeline;
  const agents = store.live?.agent_controls?.agents ?? store.live?.subagents ?? [];
  const main = agents.find((agent) => agent.kind === "main");
  return groupCommunicationRows(conversationRows(items, open.snapshot.live.running_tools, open.drafts, open.liveOrder), {
    agentId: main?.id,
    agentName: main?.agent ?? "Parent",
    agents: agents.map((agent) => ({ id: agent.id, name: agent.agent })),
    parentId: null,
    parentName: null,
  });
}

/** `TimelineItemView.svelte`: prompts, user messages and assistant text are message Markdown; a compaction summary is plain. */
function itemInputs(item: TimelineItem): MarkdownInput[] {
  const body = item.body;
  if (body.kind === "prompt" || body.kind === "user_message") return [{ text: body.text, message: true }];
  if (body.kind === "assistant") return body.blocks.flatMap((block) => block.type === "text" ? [{ text: block.text, message: true }] : []);
  if (body.kind === "compaction" && body.summary) return [{ text: body.summary, message: false }];
  return [];
}

/** `ToolCallCard.svelte` renders non-shell, non-file output through Markdown. */
function toolInputs(name: string, output: string): MarkdownInput[] {
  const text = readableOutput(output);
  return text && !/bash|shell|exec|read|grep|glob|edit|write/.test(name) ? [{ text, message: false }] : [];
}

/** `ActivityDrawer.svelte`: details render their text; tools and results go through `ToolCallCard`. */
function entryInputs(entry: ActivityEntry): MarkdownInput[] {
  if (entry.kind === "detail") return [{ text: entry.text, message: false }];
  if (entry.kind === "tool") return toolInputs(entry.block.name, entry.block.result?.text ?? entry.running?.output ?? "");
  const body = entry.item.body;
  if (body.kind === "bash") return [];
  if (body.kind === "tool_result") return toolInputs(body.tool, body.text);
  return itemInputs(entry.item);
}

function rowInputs(row: GroupedConversationRow): MarkdownInput[] {
  switch (row.kind) {
    case "message": return itemInputs(row.item);
    case "exchange": return row.messages.flatMap((message) => itemInputs(message.item));
    // `StreamDraftView.svelte`: every text block is message Markdown.
    case "draft": return row.draft.blocks.flatMap((block) => block?.kind === "text" ? [{ text: block.text, message: true }] : []);
    case "activity": return row.entries.flatMap(entryInputs);
    // Collapsed inline cards mount no report Markdown.
    case "subagents": return [];
  }
}

interface Frame {
  ids: string[];
  /** Row id → the exact `(text, message)` inputs its Markdown instances see. */
  inputs: Map<string, string>;
  /** Rows whose Markdown reads the repository context. */
  contextual: Set<string>;
  context: unknown;
}

function frame(): Frame {
  const built = rows();
  const inputs = new Map<string, string>();
  const contextual = new Set<string>();
  for (const row of built) {
    const list = rowInputs(row).map((input) => ({ text: contextDisplayText(input.text), message: input.message }));
    inputs.set(row.id, JSON.stringify(list));
    if (list.some((input) => input.message)) contextual.add(row.id);
  }
  return { ids: built.map((row) => row.id), inputs, contextual, context: store.repositoryReferenceContext };
}

/** Historical Markdown input changes between two frames; see the header. */
function historicalChanges(before: Frame, after: Frame): number {
  let changes = 0;
  for (const [id, inputs] of before.inputs) if (after.inputs.get(id) !== inputs) changes++;
  if (after.context !== before.context) for (const id of before.contextual) if (after.inputs.has(id)) changes++;
  return changes;
}

const projection = (items: TimelineItem[]) => items.map((item) => ({ id: item.id, inputs: itemInputs(item) }));

// ---------------------------------------------------------------------------

test("200 unrelated updates cause no historical Markdown input change and leave the transcript untouched", async () => {
  await openWithHistory("b1", 50);
  const history = store.timeline;
  const transcript = projection(history);
  const before = frame();
  expect(before.ids.length).toBeGreaterThan(100);
  expect(before.contextual.size).toBeGreaterThanOrEqual(100);

  const shell = streamOf("shell");
  const server = streamOf("server");
  const settings = streamOf("settings");
  const revisions = new Map(OTHERS.map((id) => [id, 1]));
  let applied = 0;
  let serverTick = 0, settingsRevision = 1, checked = 1;
  for (let i = 0; i < 200; i++) {
    const id = OTHERS[i % OTHERS.length]!;
    switch (i % 10) {
      case 0: case 1: case 2: case 3: {
        // Activity, preview and unread changes, each a revision bump.
        const revision = revisions.get(id)! + 1;
        revisions.set(id, revision);
        emit(shell, { kind: "items", items: [{ stream: "shell", item: { type: "thread", position: revision, thread: { ...summary(id, revision), activity: i % 2 ? "running" : "idle", preview: `Background reply ${i} with \`code\``, unread: i % 3 === 0, last_activity_ms: i } } }] });
        break;
      }
      case 4: case 5: {
        // Same-revision repeats of the current row.
        const revision = revisions.get(id)!;
        emit(shell, { kind: "items", items: [{ stream: "shell", item: { type: "thread", position: revision, thread: { ...summary(id, revision), preview: `Background reply ${i}` } } }] });
        break;
      }
      case 6: {
        // Server status refreshes (tool detection timestamps).
        serverTick++;
        emit(server, { kind: "items", items: [{ stream: "server", item: { agent_protocol_version: 1, agents: [], arch: "aarch64", checked_ms: serverTick, database: {}, forges: [], home: "/home/harness", hostname: "harness", model_catalogs: {}, omp_setup: {}, os: "macos", server_id: "s", server_version: "0", started_ms: 0, ui_api_version: 1, wire_version: 1 } as unknown as ServerInfo }] });
        break;
      }
      case 7: {
        // Machine settings changes, alternating with same-revision repeats.
        if (i % 20 === 7) settingsRevision++;
        emit(settings, { kind: "items", items: [{ stream: "settings", item: { auto_settle_on_close: false, auto_settle_on_merge: false, refresh_interval_secs: 30 + settingsRevision, revision: settingsRevision, secret_store: { kind: "file", location: "/tmp/secrets" } } as unknown as Settings }] });
        break;
      }
      default: {
        // The selected thread's workspace observed again: only timestamps move.
        checked++;
        deliverWorkspace("b1", { thread_id: "b1", changes: [], checked_ms: checked, git: gitState(checked) });
      }
    }
    applied++;
  }
  expect(applied).toBe(200);
  flush();
  // The updates did land elsewhere.
  expect(store.inbox.find((row) => row.thread.id === "a1")?.thread.revision).toBe(revisions.get("a1")!);

  const after = frame();
  expect(historicalChanges(before, after)).toBe(0);
  expect(after.context).toBe(before.context);
  expect(after.ids).toEqual(before.ids);
  expect(store.timeline).toBe(history);
  expect(projection(store.timeline)).toEqual(transcript);
  expect(calls.filter((c) => c.command === "workspace.git")).toEqual([]);
});

test("a streamed reply changes no historical Markdown input and lands once, exactly as streamed", async () => {
  await openWithHistory("b2", 50);
  const before = frame();
  const final = [
    "## Live answer",
    "",
    "Streaming `tokens` one at a time, with a list:",
    "",
    ...Array.from({ length: 40 }, (_, n) => `- item ${n} refers to #${n + 1} and **bold ${n}**`),
    "",
    "```rust",
    "fn main() {",
    "    println!(\"streamed\");",
    "}",
    "```",
  ].join("\n");
  // Deterministic, uneven chunking: 1..9 characters per delta.
  const deltas: string[] = [];
  for (let at = 0, n = 0; at < final.length; n++) {
    const size = 1 + (n * 7) % 9;
    deltas.push(final.slice(at, at + size));
    at += size;
  }
  expect(deltas.length).toBeGreaterThan(100);
  expect(deltas.join("")).toBe(final);

  const message = "b2-live-message";
  live("b2", { event: "stream_started", message_id: message, role: "assistant" });
  let streamed = "";
  let historical = 0;
  for (const text of deltas) {
    live("b2", { event: "stream_delta", message_id: message, block: 0, kind: "text", text });
    streamed += text;
    const current = frame();
    historical += historicalChanges(before, current);
    const drafts = rows().filter((row) => row.kind === "draft");
    expect(drafts).toHaveLength(1);
    expect(rowInputs(drafts[0]!)).toEqual([{ text: streamed, message: true }]);
    expect(current.ids.slice(0, before.ids.length)).toEqual(before.ids);
  }
  expect(historical).toBe(0);
  live("b2", { event: "stream_ended", message_id: message });
  expect(historicalChanges(before, frame())).toBe(0);

  // The durable item replaces the finished draft.
  const durable: TimelineItem = { ...base("b2", "live-reply", 999), body: { kind: "assistant", aborted: false, blocks: [{ type: "text", text: final }], model: "harness-model", error: null } };
  timeline("b2", durable, 1000);
  const after = frame();
  expect(historicalChanges(before, after)).toBe(0);
  const built = rows();
  expect(built.filter((row) => row.kind === "draft")).toEqual([]);
  expect(after.ids).toEqual([...before.ids, `${durable.id}:0:0`]);
  expect(new Set(after.ids).size).toBe(after.ids.length);
  expect(rowInputs(built.at(-1)!)).toEqual([{ text: final, message: true }]);
  expect(store.timeline.filter((item) => item.id === durable.id)).toHaveLength(1);
});

test("a 256 KiB cumulative tool output changes no historical Markdown input and ends exactly at the last output", async () => {
  await openWithHistory("b3", 50);
  const before = frame();
  const SIZE = 256 * 1024;
  const line = (n: number) => `line ${String(n).padStart(6, "0")} | ${"x".repeat(48)}\n`;
  let full = "";
  for (let n = 0; full.length < SIZE; n++) full += line(n);
  full = full.slice(0, SIZE);
  const call = "b3-fetch";
  live("b3", { event: "tool_started", tool: { call_id: call, name: "web_fetch", arguments: { url: "https://example.test/large" }, intent: "Fetching a large page", output: "" } });
  let historical = 0;
  let last = "";
  for (let i = 1; i <= 200; i++) {
    last = full.slice(0, Math.ceil((SIZE * i) / 200));
    live("b3", { event: "tool_output", call_id: call, output: last });
    const current = frame();
    historical += historicalChanges(before, current);
    expect(current.ids.slice(0, before.ids.length)).toEqual(before.ids);
  }
  expect(historical).toBe(0);
  expect(last.length).toBe(SIZE);
  expect(last).toBe(full);
  expect(store.live?.running_tools.map((tool) => tool.output)).toEqual([last]);
  const runningRow = rows().at(-1)!;
  expect(runningRow.id).toBe(`activity:tool:${call}`);
  expect(rowInputs(runningRow)).toEqual([{ text: last, message: false }]);

  // Completion: the durable call carries the same output; the live tool is gone.
  live("b3", { event: "tool_ended", call_id: call, is_error: false });
  timeline("b3", { ...base("b3", "fetch", 999), body: { kind: "assistant", aborted: false, blocks: [{ type: "tool_call", call_id: call, name: "web_fetch", arguments: { url: "https://example.test/large" }, result: { is_error: false, text: last } }], model: "harness-model", error: null } }, 1000);
  const after = frame();
  expect(historicalChanges(before, after)).toBe(0);
  expect(store.live?.running_tools).toEqual([]);
  expect(after.ids).toEqual([...before.ids, `activity:tool:${call}`]);
  expect(rowInputs(rows().at(-1)!)).toEqual([{ text: last, message: false }]);
});

test("pending steer stays visible and stationary while matching ended drafts reconcile", async () => {
  await openWithHistory("b1", 0);
  const queued: TimelineItem = { ...base("b1", "steer", 1), entry_id: null, body: { kind: "prompt", delivery: "steer", state: "sent", text: "Next instruction", images: [], error: null } };
  timeline("b1", queued, 1);
  expect(rows().map(row => row.id)).toEqual([queued.id]);
  for (const message of ["before", "after"]) {
    live("b1", { event: "stream_started", message_id: message, role: "assistant" });
    live("b1", { event: "stream_delta", message_id: message, block: 0, kind: "text", text: "Repeated output" });
    live("b1", { event: "stream_ended", message_id: message });
  }
  expect(store.open?.drafts.map(draft => draft.messageId)).toEqual(["before", "after"]);
  const previous: TimelineItem = { ...base("b1", "before", 2), body: { kind: "assistant", blocks: [{ type: "text", text: "Repeated output" }], model: null, error: null, aborted: false } };
  timeline("b1", previous, 2);
  expect(store.open?.drafts.map(draft => draft.messageId)).toEqual(["after"]);
  const consumed: TimelineItem = { ...queued, entry_id: "native-steer", created_ms: 3 };
  timeline("b1", consumed, 3);
  expect(store.timeline.map(item => item.id)).toEqual([consumed.id, previous.id]);
  expect(rows().map(row => row.id)).toEqual([consumed.id, `${previous.id}:0:0`, "draft:after:0:0"]);
  // A durable upsert (such as a tool result) must not eat an identical newer draft.
  timeline("b1", { ...previous }, 4);
  expect(store.open?.drafts.map(draft => draft.messageId)).toEqual(["after"]);
  const subsequent: TimelineItem = { ...base("b1", "after", 4), body: previous.body };
  timeline("b1", subsequent, 5);
  expect(store.open?.drafts).toEqual([]);
  const persisted = [previous, consumed, subsequent];
  const beforeReload = rows();
  expect(beforeReload.map(row => row.id)).toEqual([consumed.id, `${previous.id}:0:0`, `${subsequent.id}:0:0`]);
  deliverSnapshot("b1", persisted);
  expect(rows().map(row => row.id)).toEqual([`${previous.id}:0:0`, consumed.id, `${subsequent.id}:0:0`]);
});

test("ThreadView progress reads no history; lifecycle and card add/move/remove visit only owning turns", async () => {
  await openWithHistory("a1", 1600);
  const agent = (id: string, created_at = 20.5) => ({ id, agent: id, kind: "sub" as const, parent_id: "main", created_at, status: "running", state: "running" as const, duration_ms: 0, tokens: 0, cost: 0, tool_count: 0 });
  let roster = Array.from({ length: 377 }, (_, index) => agent(`child-${index}`, 20.5 + index));
  live("a1", { event: "subagents", agents: roster });
  let reportReads = 0;
  const report = "Report" + ".".repeat(65530);
  const notifications = roster.map((agent, index) => ({ agent, createdMs: 500.5 + index, status: "done" as const, get report() { reportReads++; return report; } }));
  // Negative control: point this at an original ThreadView source in a scratch
  // file. The same consumer/budget assertions must fail, without patching the
  // production tree or substituting a toy projection implementation.
  const source = await readFile(process.env.NOLI_THREAD_VIEW_SOURCE ?? new URL("./components/ThreadView.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  const messageAgents = $derived("), end = source.indexOf("\n  // Following the bottom is applied", start);
  expect(start).toBeGreaterThan(0); expect(end).toBeGreaterThan(start);
  const code = `
    import { untrack, tick } from "svelte";
    import { deriveDurableConversation as realDurable, deriveHistoricalProjection as realProjection, updateHistoricalProjection, deriveTurnPresentation, applyProjectedLive, TurnPresentationProjector as RealProjector, subagentCards, subagentProjection, mergeWorkLogs, liveActivity, entryTimes } from ${JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/timeline"))};
    const SvelteSet = Set, SvelteMap = Map, flushSync = () => {};
    export function mount(store, initialNotifications, schedule, cancel) {
      const requestAnimationFrame = schedule, cancelAnimationFrame = cancel, setTimeout = schedule, clearTimeout = cancel, performance = { now: () => 0 };
      let api;
      const dispose = $effect.root(() => {
        const items = $derived(store.timeline), open = $derived(store.open);
        const visible = true, child = null, childItems = [], view = null, drafts = [];
        let runningTools = $state.raw([]);
        let notices = $state.raw(initialNotifications);
        const subagents = { get all() { return store.live?.subagents ?? []; }, get notifications() { return notices; }, selectedId: null };
        const window = new EventTarget(), CONTEXT_SOURCE_EVENT = "noli-context-source", onMount = () => {};
        const matches = [], revealMatch = () => {};
        let atBottom = true, findOpen = false, findQuery = "", findIndex = 0;
        let visits = 0;
        const drain = work => { let step = work.next(); while (!step.done) step = work.next(); return step.value; };
        function* deriveDurableConversation(...args) {
          const value = yield* realDurable(...args);
          return { ...value, rows: value.rows.map(row => new Proxy(row, { get(target, key, receiver) { if (key === "kind") visits++; return Reflect.get(target, key, receiver); } })) };
        }
        const deriveHistoricalProjection = realProjection, TurnPresentationProjector = RealProjector;
        ${source.slice(start, end)}
        api = {
          rows: () => rows, turns: () => ({ folds: new Map(turnPresentation.folds), files: new Map(turnPresentation.files), terminal: new Set(turnPresentation.terminal) }),
          reset() { visits = 0; }, visits: () => visits, notifications(value) { notices = value; }, tools(value) { runningTools = value; },
          expected() {
            const base = drain(realDurable(items));
            const context = { ...JSON.parse(contextKey), agents: messageAgents.map(agent => ({ id: agent.id, name: agent.agent })) };
            const plan = drain(realProjection(base, items, context, false, messageAgents, null, notices));
            const rows = applyProjectedLive(plan, runningTools, []);
            return { rows, turns: drain(deriveTurnPresentation(rows, items)) };
          }
        };
      });
      return { api, dispose };
    }
  `;
  const javascript = new Bun.Transpiler({ loader: "ts" }).transformSync(code);
  const compiled = compileModule(javascript, { filename: "roster-projection.svelte.js", generate: "client", dev: false }).js.code;
  const internal = import.meta.resolve("svelte/internal/client");
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const callbacks = new Map<number, () => void>(); let next = 0;
  const mounted = module.mount(store, notifications, (callback: () => void) => { callbacks.set(++next, callback); return next; }, (id: number) => callbacks.delete(id));
  const settle = () => { flush(); while (callbacks.size) { const ready = [...callbacks.values()]; callbacks.clear(); for (const callback of ready) callback(); flush(); } };
  const check = (change: () => void, owners: number[]) => {
    const before = mounted.api.rows(), turns = mounted.api.turns();
    mounted.api.reset(); change(); settle();
    const visits = mounted.api.visits();
    expect(visits).toBeLessThan(150);
    const actual = mounted.api.rows(), expected = mounted.api.expected();
    expect(actual).toEqual(expected.rows);
    expect(mounted.api.turns()).toEqual(expected.turns);
    const ownRows = new Set(owners.flatMap(turn => before.filter((row: GroupedConversationRow) => row.kind === "message" && (row.item.created_ms === turn)).map((row: GroupedConversationRow) => row.id)));
    for (const row of before) if (row.kind !== "subagents" && !ownRows.has(row.id)) expect(actual.find((candidate: GroupedConversationRow) => candidate.id === row.id)).toBe(row);
    for (const [id, fold] of turns.folds) if (!owners.some(turn => id.includes(`a1-u${turn}:`))) expect(mounted.api.turns().folds.get(id)).toBe(fold);
  };
  try {
    settle();
    const initial = mounted.api.rows(), initialReportReads = reportReads;
    expect(initialReportReads).toBeGreaterThan(0);
    mounted.api.reset();
    for (let update = 1; update <= 200; update++) {
      roster = roster.map((child, index) => index === update % roster.length ? { ...child, duration_ms: update * 1000, tokens: update, current_tool: update % 2 ? "read" : "ask", streaming: !!(update % 2) } : child);
      live("a1", { event: "subagents", agents: roster }); settle();
      expect(mounted.api.visits()).toBe(0);
      expect(mounted.api.rows()).toBe(initial);
      expect(reportReads).toBe(initialReportReads);
    }
    check(() => { roster = roster.map(child => child.id === "child-0" ? { ...child, state: "idle" as never, status: "completed" } : child); live("a1", { event: "subagents", agents: roster }); }, [20]);
    // A new notification-array identity on the same lifecycle publication must
    // not turn the scoped update back into a whole-history projection.
    check(() => mounted.api.notifications(notifications.map(event => ({ ...event }))), []);
    check(() => { roster = [...roster, { ...agent("restored", 40.5), agent: "Restored worker" }]; live("a1", { event: "subagents", agents: roster }); }, [40]);
    check(() => { roster = roster.map(child => child.id === "restored" ? { ...child, created_at: 1200.5 } : child); live("a1", { event: "subagents", agents: roster }); }, [40, 1200]);
    // No durable communication references this newly restored child. Live
    // grouping must still resolve its id to the complete roster's display name.
    mounted.api.tools([{ call_id: "new-live-endpoint", name: "write", arguments: { path: "agent://restored", content: "Live instruction" }, output: "" }]); settle();
    expect(mounted.api.rows()).toEqual(mounted.api.expected().rows);
    expect(mounted.api.rows().find((row: GroupedConversationRow) => row.kind === "exchange" && row.messages.some(message => message.id === "tool:new-live-endpoint"))?.participants).toContain("Restored worker");
    mounted.api.tools([]); settle();
    check(() => { roster = roster.filter(child => child.id !== "restored"); live("a1", { event: "subagents", agents: roster }); }, [1200]);
    const changedReport = "Updated" + "!".repeat(report.length - 7);
    check(() => mounted.api.notifications([{ ...notifications[0]!, report: changedReport }, ...notifications.slice(1)]), [500]);
    expect(mounted.api.rows().find((row: GroupedConversationRow) => row.id === "subagent-event:child-0:500.5")?.notification.report).toBe(changedReport);
  } finally { mounted.dispose(); }
});
