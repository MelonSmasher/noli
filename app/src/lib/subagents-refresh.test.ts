import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compileModule } from "svelte/compiler";
import type { AgentOutput } from "@melonsmasher/noli-contracts";

// Compile the actual adapter; replace only IPC/cache/timers and count calls into
// the real incremental pager. Rune effects and history invalidation stay real.
async function harness(count = 2, cached = true) {
  let source = await readFile(new URL("./subagents.svelte.ts", import.meta.url), "utf8");
  source = source.replace(/^import .* from "\.\/(api|store\.svelte|toasts\.svelte|thread-cache|surface)";\n/gm, "");
  source = source.replace("readChildHistory,", "readChildHistory as readHistory,");
  source = source.replace("private notificationValues = $derived.by(() => {", "private notificationValues = $derived.by(() => { notificationMetrics.runs++;");
  source = source.replace(/from "(\.\/[^\"]+)"/g, (_match, path: string) => `from ${JSON.stringify(new URL(`${path}.ts`, import.meta.url).href)}`)
    .replaceAll("Date.now()", "clock.now");
  const code = `
    export const clock = { now: 10000, next: 0, timers: new Map() };
    const setTimeout = (fn, ms) => { const id = ++clock.next; clock.timers.set(id, { fn, at: clock.now + ms }); return id; };
    const clearTimeout = id => clock.timers.delete(id);
    export const window = new EventTarget();
    export const calls = [], writes = [], metadataWrites = [], cacheReads = [], incrementalReads = [], observations = [];
    export const notificationMetrics = { runs: 0 };
    export const harnessId = '${crypto.randomUUID()}';
    export let deferred = null;
    export function deferOutput() { deferred = Promise.withResolvers(); return deferred; }
    const listeners = [];
    export const store = $state({ viewKey: 'm/t#b', open: { machineId: 'm', id: 't', snapshot: { thread: { binding_id: 'b' } } },
      live: { process: 'stopped', subagents: [], agent_controls: null }, openOffline: false, viewingSuperseded: false,
      openReadOnly: false, closing: false, timeline: [], childSnapshotRevision: 0, childReconnectRevision: 0 });
    store.onChildCacheInvalidated = () => {};
    store.onChildHistoryChanged = fn => { listeners.push(fn); };
    store.childReadsAllowed = () => !store.openOffline;
    export function history(id) { for (const fn of listeners) fn({machineId:'m', threadId:'t', bindingId:'b', agentId:id}); }
    export const ui = $state({ visible: true });
    export function page(id, text) { return {agent_id: id, text, next_offset: null, spans: [{id: id + ':' + text, role: 'assistant', tool: null, created_ms: 1, start: 0, end: text.length}]}; }
    export const fixture = { version: 0, agents: Array.from({length: ${count}}, (_, n) => ({ id: 'child-' + n, kind: 'sub', agent: 'Worker ' + n, status: 'running', state: 'working', live: true, parent_id: null })), outputs: new Map(), histories: new Map() };
    if (${cached}) for (const agent of fixture.agents) fixture.histories.set(agent.id, {pages: [page(agent.id, 'cached-' + agent.id)], submissions: []});
    async function clientCall(machine, request) {
      calls.push(request);
      if (request.command === 'agents.list') return { result: { agents: fixture.agents, capabilities: {}, definitions: [], discovery: null } };
      if (deferred) { const pending = deferred; deferred = null; return pending.promise; }
      return { result: fixture.outputs.get(request.agent_id + ':' + (request.offset ?? 'end')) ?? fixture.outputs.get(request.agent_id) ?? page(request.agent_id, 'reply-' + request.agent_id + '-' + fixture.version) };
    }
    const toasts = { error: () => {} };
    const threadCache = {
      loadChildren: async () => ({roster: null, agents: fixture.agents, transitions: {}, cachedChildren: [...fixture.histories.keys()]}),
      loadChildHistory: async (key, id) => { cacheReads.push({key, id}); return fixture.histories.get(id) ?? null; },
      saveChildMetadata: async (key, value) => { metadataWrites.push({key, value, at: clock.now}); },
      saveChildHistory: async (key, id, value) => { writes.push({key, id, value, at: clock.now}); fixture.histories.set(id, value); }
    };
    const readChildHistory = (...args) => { incrementalReads.push({id: args[0], known: args[3]}); return readHistory(...args); };
    const pollWhileVisible = () => () => {};
    ${source}
    export function snapshotMetadata() { return Object.fromEntries(Object.entries(subagents.sessions).map(([key, session]) => [key, { roster: session.roster, agents: session.agents, transitions: $state.snapshot(session.transitions), children: $state.snapshot(session.children) }])); }
    export function retainedIds() { return [...subagents.histories.values()].map(history => history.id); }
    export function historyTimers() { return [...subagents.histories.values()].filter(history => history.saveTimer !== undefined).length; }
    export function watch(id) { return $effect.root(() => { $effect(() => { observations.push(subagents.timeline(id)); }); }); }
    export const dispose = $effect.root(() => subagents.connect(() => ui.visible));
  `;
  const js = new Bun.Transpiler({ loader: "ts" }).transformSync(code);
  const compiled = compileModule(js, { filename: "subagent-refresh.svelte.js", generate: "client", dev: false }).js.code;
  const internal = new URL("../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const client = new URL("../../node_modules/svelte/src/index-client.js", import.meta.url).href;
  const { flush } = await import(internal);
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte\/internal\/client['"]/g, JSON.stringify(internal)).replace(/['"]svelte['"]/g, JSON.stringify(client))).toString("base64")}`);
  const settle = async () => { for (let n = 0; n < 40; n++) { flush(); await Promise.resolve(); } };
  const advance = async (ms: number) => {
    module.clock.now += ms;
    for (const [id, timer] of [...module.clock.timers]) if (timer.at <= module.clock.now) { module.clock.timers.delete(id); timer.fn(); }
    await settle();
  };
  await settle();
  return { ...module, settle, advance, output: () => module.calls.filter((call: { command: string }) => call.command === "agents.output") };
}

test("cached roster hydration reads no histories until a child is selected", async () => {
  const h = await harness(377);
  try {
    expect(h.subagents.all).toHaveLength(377);
    expect(h.output()).toEqual([]);
    expect(h.cacheReads).toEqual([]);
    for (let n = 0; n < 10; n++) { h.store.childSnapshotRevision++; await h.settle(); }
    expect(h.output()).toEqual([]);
    expect(h.cacheReads).toEqual([]);
    h.subagents.open("child-200"); await h.settle();
    expect(h.cacheReads).toEqual([{ key: "m/t#b", id: "child-200" }]);
    expect(h.output().map((call: { agent_id: string }) => call.agent_id)).toEqual(["child-200"]);
    expect(h.subagents.pages("child-200")[0].text).toBe("reply-child-200-0");
  } finally { h.dispose(); }
});

test("progress-only roster changes stay live without metadata writes; status writes once", async () => {
  const h = await harness();
  try {
    await h.advance(h.CHILD_METADATA_QUIET_MS);
    const before = h.metadataWrites.length;
    const unchanged = h.subagents.all[1];
    h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => agent.id === "child-0" ? { ...agent, duration_ms: 10, tokens: 30, input_tokens: 20, output_tokens: 10, cost: 0.1, session_cost: 0.2, last_activity: 2, current_tool: "read", last_intent: "Inspecting", streaming: true, requests: 4, context_tokens: 50 } : agent);
    await h.subagents.refresh(); await h.settle();
    expect(h.metadataWrites).toHaveLength(before);
    expect(h.subagents.all[0].tokens).toBe(30);
    expect(h.subagents.all[1]).toBe(unchanged);
    h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => agent.id === "child-0" ? { ...agent, status: "completed", state: "parked" } : agent);
    await h.subagents.refresh(); await h.settle();
    expect(h.metadataWrites).toHaveLength(before);
    await h.advance(h.CHILD_METADATA_QUIET_MS);
    expect(h.metadataWrites).toHaveLength(before + 1);
    expect(h.metadataWrites.at(-1).value.agents[0].status).toBe("completed");
    await h.subagents.refresh();
    expect(h.metadataWrites).toHaveLength(before + 1);
  } finally { h.dispose(); }
});

test("unretained child events do no work; selected child events use one incremental read", async () => {
  const h = await harness();
  try {
    const metadata = h.metadataWrites.length;
    h.history("child-1"); await h.settle();
    expect(h.output()).toEqual([]);
    expect(h.cacheReads).toEqual([]);
    expect(h.writes).toEqual([]);
    expect(h.metadataWrites).toHaveLength(metadata);
    h.subagents.open("child-0"); await h.settle();
    const known = h.subagents.pages("child-0");
    h.fixture.version++;
    h.history("child-0"); await h.settle();
    expect(h.output()).toHaveLength(2);
    expect(h.incrementalReads).toHaveLength(2);
    expect(h.incrementalReads[1].known).toBe(known);
    expect(h.writes).toHaveLength(0);
    expect(h.subagents.pages("child-0")[0].text).toBe("reply-child-0-1");
    h.history("child-1"); await h.settle();
    expect(h.output()).toHaveLength(2);
    expect(h.writes).toHaveLength(0);
  } finally { h.dispose(); }
});

test("metadata snapshots exclude pages and per-child output revisions notify timeline consumers", async () => {
  const h = await harness();
  const stop = h.watch("child-0");
  try {
    h.fixture.outputs.set("child-0", h.page("child-0", "x".repeat(1_000_000)));
    h.subagents.open("child-0"); await h.settle();
    await h.advance(h.CHILD_HISTORY_QUIET_MS);
    const pages = h.subagents.pages("child-0");
    expect(pages).toBe(h.writes.at(-1).value.pages);
    expect(structuredClone(pages)).toEqual(pages); // A deep reactive proxy is not cloneable.
    const metadata = h.snapshotMetadata();
    expect(metadata["m/t#b"].children["child-0"]).not.toHaveProperty("pages");
    expect(metadata["m/t#b"].children["child-0"]).not.toHaveProperty("latest");
    expect(JSON.stringify(metadata).length).toBeLessThan(10_000);
    const observed = h.observations.length;
    h.fixture.outputs.set("child-0", h.page("child-0", "changed"));
    h.history("child-0"); await h.settle();
    expect(h.observations.length).toBeGreaterThan(observed);
    expect(h.observations.at(-1)).toContainEqual(expect.objectContaining({ body: expect.objectContaining({ kind: "assistant", blocks: [{ type: "text", text: "changed" }] }) }));
    const after = h.observations.length;
    h.history("child-1"); await h.settle();
    expect(h.observations).toHaveLength(after);
  } finally { stop(); h.dispose(); }
});

test("history retention is bounded, pins selection, and restores evicted pages on demand", async () => {
  const h = await harness(12);
  try {
    h.subagents.open("child-0"); await h.settle();
    for (let n = 1; n < 12; n++) await h.subagents.loadReport(`child-${n}`);
    expect(h.retainedIds()).toHaveLength(h.CHILD_MEMORY_RETENTION);
    expect(h.retainedIds()).toContain("child-0");
    expect(h.retainedIds()).not.toContain("child-1");
    const reads = h.cacheReads.length, outputs = h.output().length, writes = h.writes.length;
    h.history("child-1"); await h.settle();
    expect(h.output()).toHaveLength(outputs);
    expect(h.writes).toHaveLength(writes);
    expect(h.fixture.histories.has("child-1")).toBe(true);
    h.store.openOffline = true; await h.settle();
    h.subagents.open("child-1"); await h.settle();
    expect(h.cacheReads).toHaveLength(reads + 1);
    expect(h.subagents.pages("child-1")[0].text).toBe("reply-child-1-0");
    expect(h.retainedIds()).toHaveLength(h.CHILD_MEMORY_RETENTION);
    expect(h.output()).toHaveLength(outputs);
  } finally { h.dispose(); }
});

test("retained child bursts coalesce while hidden without loading unopened children", async () => {
  const h = await harness();
  try {
    h.subagents.open("child-0"); await h.settle();
    h.ui.visible = false; await h.settle();
    h.fixture.version++;
    h.history("child-0"); await h.settle();
    expect(h.output()).toHaveLength(2);
    for (let n = 0; n < 100; n++) h.history("child-0");
    await h.settle();
    expect(h.output()).toHaveLength(2);
    await h.advance(999); expect(h.output()).toHaveLength(2);
    await h.advance(1); expect(h.output()).toHaveLength(3);
    expect(h.output().every((call: { agent_id: string }) => call.agent_id === "child-0")).toBe(true);
  } finally { h.dispose(); }
});

test("in-flight child commits queue a trailing read and snapshots fence stale writes", async () => {
  const h = await harness();
  try {
    h.subagents.open("child-0"); await h.settle();
    const pending = h.deferOutput();
    h.history("child-0"); await h.settle();
    h.history("child-0"); await h.settle();
    h.fixture.version++;
    pending.resolve({ result: h.page("child-0", "old") });
    await h.settle(); await h.advance(1000);
    expect(h.output()).toHaveLength(3);
    expect(h.subagents.pages("child-0")[0].text).toBe("reply-child-0-1");
    const stale = h.deferOutput();
    h.history("child-0"); await h.advance(1000);
    h.store.childSnapshotRevision++; await h.settle();
    const before = h.writes.length;
    h.fixture.version++;
    stale.resolve({ result: h.page("child-0", "stale") });
    await h.settle();
    await h.advance(h.CHILD_HISTORY_QUIET_MS);
    expect(h.writes).toHaveLength(before + 1);
    expect(h.subagents.pages("child-0")[0].text).toBe("reply-child-0-2");
  } finally { h.dispose(); }
});

test("reconnect marks unopened histories stale and refreshes only the selected child", async () => {
  const h = await harness();
  try {
    h.store.childReconnectRevision++; await h.settle();
    expect(h.output()).toHaveLength(0);
    h.subagents.open("child-0"); await h.settle();
    h.store.openOffline = true; await h.settle();
    h.history("child-0"); h.history("child-1"); await h.settle();
    expect(h.output()).toHaveLength(1);
    h.store.openOffline = false; await h.settle();
    expect(h.output().map((call: { agent_id: string }) => call.agent_id)).toEqual(["child-0", "child-0"]);
    expect(h.cacheReads).toHaveLength(1);
  } finally { h.dispose(); }
});

test("history retention permits reselection while an evicted read is still in flight", async () => {
  const h = await harness(12);
  try {
    const pending = h.deferOutput();
    h.subagents.open("child-0"); await h.settle();
    h.subagents.open(null);
    for (let n = 1; n < 12; n++) await h.subagents.loadReport(`child-${n}`);
    expect(h.retainedIds()).not.toContain("child-0");
    h.subagents.open("child-0"); await h.settle();
    expect(h.cacheReads.filter((read: { id: string }) => read.id === "child-0")).toHaveLength(2);
    pending.resolve({ result: h.page("child-0", "evicted stale response") });
    await h.settle();
    expect(h.subagents.pages("child-0")[0].text).toBe("reply-child-0-0");
    await h.advance(h.CHILD_HISTORY_QUIET_MS);
    expect(h.writes.filter((write: { id: string }) => write.id === "child-0")).toHaveLength(1);
  } finally { h.dispose(); }
});

test("history durability coalesces rapid committed changes into one quiet-period write", async () => {
  const h = await harness();
  try {
    h.subagents.open("child-0"); await h.settle();
    for (let n = 0; n < 12; n++) {
      h.fixture.version++;
      h.history("child-0"); await h.settle();
      await h.advance(1000);
    }
    expect(h.output()).toHaveLength(13); // Positive control: every update was read.
    expect(h.writes).toHaveLength(0);
    await h.advance(h.CHILD_HISTORY_QUIET_MS - 1001);
    expect(h.writes).toHaveLength(0);
    await h.advance(1);
    expect(h.writes).toHaveLength(1);
    expect(h.writes[0].value.pages).toBe(h.subagents.pages("child-0"));
    expect(h.writes[0].value.pages[0].text).toBe("reply-child-0-12");
    await h.advance(h.CHILD_HISTORY_QUIET_MS);
    expect(h.writes).toHaveLength(1);
    expect(h.clock.timers.size).toBe(0);
  } finally { h.dispose(); }
});

test("persistence maximum wait bounds continuous 1 Hz history and metadata changes", async () => {
  const h = await harness();
  try {
    h.subagents.open("child-0"); await h.settle();
    const started = h.clock.now;
    expect(h.CHILD_PERSIST_MAX_WAIT_MS).toBe(30000);
    for (let second = 0; second < 40; second++) {
      h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => agent.id === "child-0" ? { ...agent, description: `Revision ${second}` } : agent);
      await h.subagents.refresh();
      h.fixture.version++;
      h.history("child-0"); await h.settle();
      await h.advance(1000);
      const saves = second < 29 ? 0 : 1;
      expect(h.writes).toHaveLength(saves);
      expect(h.metadataWrites).toHaveLength(saves);
    }
    expect(h.output()).toHaveLength(41); // Every live change was read, not dropped.
    expect(h.writes[0].at - started).toBe(h.CHILD_PERSIST_MAX_WAIT_MS);
    expect(h.metadataWrites[0].at - started).toBe(h.CHILD_PERSIST_MAX_WAIT_MS);
    expect(h.writes[0].value.pages[0].text).toBe("reply-child-0-30");
    expect(h.metadataWrites[0].value.agents[0].description).toBe("Revision 29");
    await h.advance(h.CHILD_HISTORY_QUIET_MS);
    expect(h.writes).toHaveLength(2);
    expect(h.metadataWrites).toHaveLength(2);
    expect(h.writes[1].value.pages[0].text).toBe("reply-child-0-40");
    expect(h.metadataWrites[1].value.agents[0].description).toBe("Revision 39");
    expect(h.clock.timers.size).toBe(0);
  } finally { h.dispose(); }
});

test("pagehide durability flushes all dirty records and removes its listener on teardown", async () => {
  const h = await harness();
  try {
    h.subagents.open("child-0"); await h.settle();
    h.subagents.open("child-1"); await h.settle();
    expect(h.writes).toHaveLength(0);
    expect(h.metadataWrites).toHaveLength(0);
    h.window.dispatchEvent(new Event("pagehide"));
    expect(h.writes.map((write: { id: string }) => write.id)).toEqual(["child-0", "child-1"]);
    expect(h.metadataWrites).toHaveLength(1);
    expect(h.clock.timers.size).toBe(0);
    h.window.dispatchEvent(new Event("pagehide"));
    await h.advance(h.CHILD_PERSIST_MAX_WAIT_MS);
    expect(h.writes).toHaveLength(2);
    expect(h.metadataWrites).toHaveLength(1);
  } finally { h.dispose(); }
  // A new dirty record after disposal must not be flushed by an old listener.
  h.fixture.version++;
  await h.subagents.loadOutput("child-0");
  expect(h.historyTimers()).toBe(1);
  h.window.dispatchEvent(new Event("pagehide"));
  expect(h.writes).toHaveLength(2);
  await h.advance(h.CHILD_HISTORY_QUIET_MS);
  expect(h.writes).toHaveLength(3);
  expect(h.clock.timers.size).toBe(0);
});

test("history durability flushes dirty eviction and thread-switch boundaries without trailing timers", async () => {
  const h = await harness(12);
  try {
    for (let n = 0; n < h.CHILD_MEMORY_RETENTION; n++) await h.subagents.loadReport(`child-${n}`);
    expect(h.writes).toHaveLength(0);
    await h.subagents.loadReport(`child-${h.CHILD_MEMORY_RETENTION}`);
    expect(h.writes.map((write: { id: string }) => write.id)).toEqual(["child-0"]);
    expect(h.retainedIds()).not.toContain("child-0");
    h.store.viewKey = "m/next#next-binding";
    await h.settle();
    expect(h.writes).toHaveLength(h.CHILD_MEMORY_RETENTION + 1);
    expect(h.writes.every((write: { key: string }) => write.key === "m/t#b")).toBe(true);
    expect(new Set(h.writes.map((write: { id: string }) => write.id)).size).toBe(h.CHILD_MEMORY_RETENTION + 1);
    expect(h.historyTimers()).toBe(0);
    await h.advance(h.CHILD_HISTORY_QUIET_MS * 2);
    expect(h.writes).toHaveLength(h.CHILD_MEMORY_RETENTION + 1);
  } finally { h.dispose(); }
});

test("history durability flushes terminal and disconnect boundaries once", async () => {
  const h = await harness();
  try {
    await h.subagents.loadReport("child-0");
    await h.subagents.loadReport("child-1");
    expect(h.writes).toHaveLength(0);
    h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => agent.id === "child-0" ? { ...agent, status: "completed", state: "parked" } : agent);
    await h.subagents.refresh(); await h.settle();
    expect(h.writes.map((write: { id: string }) => write.id)).toEqual(["child-0"]);
    await h.subagents.refresh();
    expect(h.writes).toHaveLength(1);
    h.store.openOffline = true; await h.settle();
    expect(h.writes.map((write: { id: string }) => write.id)).toEqual(["child-0", "child-1"]);
    expect(h.clock.timers.size).toBe(0);
    await h.advance(h.CHILD_HISTORY_QUIET_MS * 2);
    expect(h.writes).toHaveLength(2);
  } finally { h.dispose(); }
});

test("history durability teardown flushes dirty history and fences pending reads", async () => {
  const h = await harness();
  await h.subagents.loadReport("child-0");
  const pending = h.deferOutput();
  h.subagents.open("child-1"); await h.settle();
  h.dispose();
  expect(h.writes.map((write: { id: string }) => write.id)).toEqual(["child-0"]);
  pending.resolve({ result: h.page("child-1", "late teardown response") });
  await h.settle();
  await h.advance(h.CHILD_HISTORY_QUIET_MS * 2);
  expect(h.writes).toHaveLength(1);
  expect(h.clock.timers.size).toBe(0);
});

test("report survives eviction without further history reads", async () => {
  const h = await harness(10);
  try {
    h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => ({ ...agent, status: "completed", state: "parked" }));
    await h.subagents.refresh(); await h.settle();
    for (let n = 1; n <= h.CHILD_MEMORY_RETENTION + 1; n++) await h.subagents.loadReport(`child-${n}`);
    expect(h.retainedIds()).not.toContain("child-1");
    const outputs = h.output().length, cached = h.cacheReads.length;
    expect(h.subagents.report("child-1")).toBe("reply-child-1-0");
    await h.subagents.loadReport("child-1");
    expect(h.subagents.report("child-1")).toBe("reply-child-1-0");
    expect(h.output()).toHaveLength(outputs);
    expect(h.cacheReads).toHaveLength(cached);
    h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => agent.id === "child-9" ? { ...agent, status: "running", state: "running" } : agent);
    await h.subagents.refresh(); await h.settle();
    h.fixture.outputs.set("child-9", h.page("child-9", "new terminal report"));
    h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => agent.id === "child-9" ? { ...agent, status: "completed", state: "parked" } : agent);
    await h.subagents.refresh(); await h.settle();
    expect(h.subagents.report("child-9")).toBe("new terminal report");
  } finally { h.dispose(); }
});

test("drawer report survives eviction, clears on lifecycle changes, and keeps parent report precedence", async () => {
  const h = await harness(10);
  try {
    h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => ({ ...agent, status: "completed", state: "parked" }));
    await h.subagents.refresh(); await h.settle();
    for (let n = 0; n <= h.CHILD_MEMORY_RETENTION; n++) {
      h.subagents.open(`child-${n}`); await h.settle();
    }
    expect(h.retainedIds()).not.toContain("child-0");
    expect(h.subagents.pages("child-0")).toEqual([]);
    const outputs = h.output().length, cached = h.cacheReads.length;
    expect(h.subagents.report("child-0")).toBe("reply-child-0-0");
    await h.subagents.loadReport("child-0");
    expect(h.output()).toHaveLength(outputs);
    expect(h.cacheReads).toHaveLength(cached);
    h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => agent.id === "child-0" ? { ...agent, status: "running", state: "working" } : agent);
    await h.subagents.refresh(); await h.settle();
    expect(h.subagents.report("child-0")).toBeNull();
    h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => agent.id === "child-0" ? { ...agent, status: "completed", state: "parked" } : agent);
    await h.subagents.refresh(); await h.settle();
    expect(h.subagents.report("child-0")).toBeNull();
    expect(h.output()).toHaveLength(outputs);
    expect(h.cacheReads).toHaveLength(cached);
    h.fixture.outputs.set("child-0", h.page("child-0", "new run report"));
    await h.subagents.loadReport("child-0");
    expect(h.subagents.report("child-0")).toBe("new run report");
    h.store.timeline = [{ id: "parent-report", created_ms: 10, body: { kind: "marker", text: '<task-result id="child-0" status="completed"><output>parent completion report</output></task-result>' } }];
    await h.settle();
    expect(h.subagents.report("child-0")).toBe("parent completion report");
    h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => agent.id === "child-0" ? { ...agent, status: "running", state: "working" } : agent);
    await h.subagents.refresh(); await h.settle();
    expect(h.subagents.report("child-0")).toBe("parent completion report");
  } finally { h.dispose(); }
});

test("metadata durability coalesces lifecycle changes into one lean 377-child record", async () => {
  const h = await harness(377);
  try {
    h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => ({ ...agent, tokens: 1000, cost: 1, duration_ms: 100, current_tool: "read", streaming: true, last_intent: "Reading", last_activity: 100, input_tokens: 600, output_tokens: 400, requests: 10, context_tokens: 100, session_cost: 2, tool_count: 4 }));
    for (let n = 0; n < 12; n++) {
      h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => agent.id === `child-${n}` ? { ...agent, status: "completed", state: "parked", created_at: n + 1, description: "Worker description", model: "model-a", effort: "high" } : agent);
      await h.subagents.refresh(); await h.settle();
      await h.advance(1000);
    }
    expect(h.metadataWrites).toHaveLength(0);
    await h.advance(h.CHILD_METADATA_QUIET_MS - 1000);
    expect(h.metadataWrites).toHaveLength(1);
    const value = h.metadataWrites[0].value;
    expect(value.agents).toHaveLength(377);
    expect(value.roster).not.toHaveProperty("agents");
    expect(value.agents[0]).toMatchObject({ created_at: 1, description: "Worker description", model: "model-a", effort: "high" });
    for (const agent of value.agents) for (const field of ["tokens", "cost", "duration_ms", "current_tool", "streaming", "last_intent", "last_activity", "input_tokens", "output_tokens", "requests", "context_tokens", "session_cost", "tool_count"]) expect(agent).not.toHaveProperty(field);
    expect(h.output()).toHaveLength(0);
    expect(h.cacheReads).toHaveLength(0);
  } finally { h.dispose(); }
});

test("metadata durability preserves placement, description, model and effort changes", async () => {
  const h = await harness();
  try {
    await h.advance(h.CHILD_METADATA_QUIET_MS);
    const before = h.metadataWrites.length;
    for (const change of [{ created_at: 123 }, { description: "new description" }, { model: "new model" }, { effort: "low" }]) {
      h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => agent.id === "child-0" ? { ...agent, ...change } : agent);
      await h.subagents.refresh();
    }
    expect(h.metadataWrites).toHaveLength(before);
    await h.advance(h.CHILD_METADATA_QUIET_MS);
    expect(h.metadataWrites).toHaveLength(before + 1);
    expect(h.metadataWrites.at(-1).value.agents[0]).toMatchObject({ created_at: 123, description: "new description", model: "new model", effort: "low" });
  } finally { h.dispose(); }
});

test("metadata durability flushes switch and disconnect without trailing writes", async () => {
  const h = await harness();
  try {
    expect(h.metadataWrites).toHaveLength(0);
    h.store.viewKey = "m/next#next-binding"; await h.settle();
    expect(h.metadataWrites.map((write: { key: string }) => write.key)).toEqual(["m/t#b"]);
    h.store.openOffline = true; await h.settle();
    expect(h.metadataWrites.map((write: { key: string }) => write.key)).toEqual(["m/t#b", "m/next#next-binding"]);
    await h.advance(h.CHILD_METADATA_QUIET_MS * 2);
    expect(h.metadataWrites).toHaveLength(2);
    expect(h.clock.timers.size).toBe(0);
  } finally { h.dispose(); }
});

test("cache membership skips history reads for children with no stored pages", async () => {
  const h = await harness(2, false);
  try {
    h.subagents.open("child-0"); await h.settle();
    expect(h.cacheReads).toHaveLength(0);
    expect(h.output()).toHaveLength(1);
    expect(h.subagents.pages("child-0")[0].text).toBe("reply-child-0-0");
  } finally { h.dispose(); }
});

test("nonterminal lifecycle transitions keep retained live history reads incremental", async () => {
  const h = await harness();
  try {
    h.subagents.open("child-0"); await h.settle();
    for (const change of [{ status: "starting" }, { status: "running" }, { state: "running" }]) {
      const known = h.subagents.pages("child-0"), outputs = h.output().length;
      h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => agent.id === "child-0" ? { ...agent, ...change } : agent);
      await h.subagents.refresh(); await h.settle();
      expect(h.output()).toHaveLength(outputs);
      h.fixture.version++;
      await h.subagents.loadOutput("child-0");
      expect(h.output()).toHaveLength(outputs + 1);
      expect(h.incrementalReads.at(-1).known).toBe(known);
    }
  } finally { h.dispose(); }
});

test("terminal final read ignores cached prefixes before persisting", async () => {
  const h = await harness();
  try {
    h.subagents.open("child-0"); await h.settle();
    expect(h.output()).toHaveLength(1);
    expect(h.writes).toHaveLength(0);
    h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => agent.id === "child-0" ? { ...agent, status: "completed", state: "parked" } : agent);
    await h.subagents.refresh(); await h.settle();
    expect(h.output()).toHaveLength(2);
    expect(h.incrementalReads.at(-1).known).toBeUndefined();
    expect(h.writes).toHaveLength(1);
    await h.subagents.refresh(); await h.settle();
    expect(h.output()).toHaveLength(2);
    expect(h.writes).toHaveLength(1);
  } finally { h.dispose(); }
});

test("notification identities and derivations ignore progress-only roster replacements", async () => {
  const h = await harness();
  try {
    h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => ({ ...agent, status: "completed", state: "parked" }));
    await h.subagents.refresh(); await h.settle();
    const notifications = h.subagents.notifications, runs = h.notificationMetrics.runs;
    expect(notifications).toHaveLength(2);
    for (let n = 0; n < 20; n++) {
      h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => ({ ...agent, tokens: n, duration_ms: n, cost: n, current_tool: "read", streaming: n % 2 === 0 }));
      await h.subagents.refresh(); await h.settle();
      expect(h.subagents.notifications).toBe(notifications);
      expect(h.subagents.notifications[0]).toBe(notifications[0]);
    }
    expect(h.notificationMetrics.runs).toBe(runs);
    h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => agent.id === "child-0" ? { ...agent, description: "Renamed task" } : agent);
    await h.subagents.refresh(); await h.settle();
    expect(h.subagents.notifications).not.toBe(notifications);
    expect(h.notificationMetrics.runs).toBe(runs + 1);
  } finally { h.dispose(); }
});

test("rewound cached history repairs hidden prefixes on open and terminal while live churn stays incremental", async () => {
  const h = await harness();
  const page = (lines: string[], start: number, end: number): AgentOutput => {
    const text = lines.slice(start, end).join("\n");
    let offset = 0;
    const spans = lines.slice(start, end).map((line, index) => {
      const span = { id: `line-${start + index}`, role: "assistant", tool: null, created_ms: start + index + 1, start: offset, end: offset + line.length };
      offset += line.length + 1;
      return span;
    });
    return { agent_id: "child-0", text, spans, next_offset: start || null };
  };
  const flattened = (pages: AgentOutput[]) => pages.flatMap(page => page.spans.map(span => ({ id: span.id, role: span.role, text: page.text.slice(span.start, span.end) })));
  const install = (lines: string[]) => {
    let end = lines.length;
    h.fixture.outputs.set("child-0:end", page(lines, Math.max(0, end - 200), end));
    end = Math.max(0, end - 200);
    while (end > 0) { h.fixture.outputs.set(`child-0:${end}`, page(lines, Math.max(0, end - 200), end)); end = Math.max(0, end - 200); }
  };
  try {
    const cached = Array.from({ length: 400 }, (_, n) => `old ${n}`);
    const server = cached.map((text, n) => n < 100 ? `new ${n}` : text);
    h.fixture.histories.set("child-0", { pages: [page(cached, 0, 200), page(cached, 200, 400)], submissions: [] });
    install(server);
    h.subagents.open("child-0"); await h.settle();
    expect(h.output()).toHaveLength(2);
    expect(h.incrementalReads[0].known).toBeUndefined();
    expect(flattened(h.subagents.pages("child-0"))).toEqual(flattened([page(server, 0, 400)]));
    await h.advance(h.CHILD_HISTORY_QUIET_MS);
    expect(flattened(h.writes.at(-1).value.pages)).toEqual(flattened([page(server, 0, 400)]));
    const known = h.subagents.pages("child-0");
    server.push("append 400"); install(server);
    h.history("child-0"); await h.settle();
    expect(h.output()).toHaveLength(3);
    expect(h.incrementalReads.at(-1).known).toBe(known);
    server[0] = "rewound before unchanged tail"; install(server);
    h.fixture.agents = h.fixture.agents.map((agent: { id: string }) => agent.id === "child-0" ? { ...agent, status: "completed", state: "parked" } : agent);
    await h.subagents.refresh(); await h.settle();
    expect(h.output()).toHaveLength(6);
    expect(h.incrementalReads.at(-1).known).toBeUndefined();
    expect(flattened(h.subagents.pages("child-0"))).toEqual(flattened([page(server, 0, server.length)]));
    expect(flattened(h.writes.at(-1).value.pages)).toEqual(flattened([page(server, 0, server.length)]));
  } finally { h.dispose(); }
});
