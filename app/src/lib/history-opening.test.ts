import { expect, test } from "bun:test";
import { compileModule } from "svelte/compiler";
import { readFile } from "node:fs/promises";
import type { GroupedConversationRow } from "@melonsmasher/noli-presentation/timeline";

test("history opening cancels superseded work and installs only the complete selected generation", async () => {
  const source = await readFile(new URL("./components/ThreadView.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  const conversationKey = $derived(");
  const end = source.indexOf("\n  // Following the bottom is applied", start);
  expect(start).toBeGreaterThan(0);
  expect(end).toBeGreaterThan(start);
  const code = `
    import { untrack, tick } from "svelte";
    import { subagentProjection } from ${JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/timeline"))};
    const SvelteSet = Set, SvelteMap = Map, flushSync = () => {};
    class TurnPresentationProjector { *project() { return { folds: new Map(), files: new Map(), terminal: new Set() }; } }
    const subagentCards = () => new Map();
    const mergeWorkLogs = rows => rows, liveActivity = () => ({ header: null, liveRowId: null, liveItemId: null, label: "", thought: null, fallback: null }), entryTimes = () => () => null;
    export function mount(setTimeout, clearTimeout) {
      let api;
      const dispose = $effect.root(() => {
        const store = $state({ viewKey: "A" });
        let items = $state.raw(Array.from({ length: 1000 }, () => ({ id: "A" })));
        let visible = $state(true);
        const runningTools = [], child = null, childItems = [], mainAgent = null;
        let open = $state({ machineId: "cached", id: "A", liveOrder: null });
        const window = new EventTarget(), CONTEXT_SOURCE_EVENT = "noli-context-source";
        const cleanups = [];
        const onMount = callback => { cleanups.push(callback()); };
        let atBottom = true;
        let findOpen = $state(false), findQuery = $state("");
        const matches = $derived(rows.filter(row => row.item?.id.includes(findQuery)).map(row => ({ id: row.id })));
        let findIndex = 0;
        const revealMatch = match => revealed.push(match.id);
        const revealed = [];
        let messageAgents = $state([{ id: "agent", agent: "A", status: "running", state: "running" }]);
        let drafts = $state([{ messageId: "live", blocks: [{ text: "initial" }] }]);
        let cancelled = 0;
        let starts = 0;
        function* deriveDurableConversation(source) {
          starts++;
          try { yield; yield; return { rows: [...new Set(source.map(item => item.id))].map(id => source[0].quote ? ({ id: "row:" + id, kind: "message", item: { id } }) : ({ id })), tools: new Map(), results: new Map() }; }
          finally { cancelled++; }
        }
        const applyLiveConversation = (base, tools, drafts) => [...base.rows, ...drafts.map(draft => ({ id: "live", text: draft.blocks[0].text }))];
        const view = null, subagents = { notifications: [], selectedId: null };
        function* deriveHistoricalProjection(base) { return base; }
        const applyProjectedLive = (plan, tools, drafts) => applyLiveConversation(plan, tools, drafts);
        ${source.slice(start, end)}
        rowsView = { reveal(id) { revealed.push(id); } };
        api = {
          select(key) { store.viewKey = key; open.id = key; items = Array.from({ length: 1000 }, () => ({ id: key })); },
          hide() { visible = false; },
          show() { visible = true; },
          delta(text) { drafts[0].blocks[0].text = text; },
          end() { drafts = []; },
          durableChange() { items = [...items]; },
          context(name) { messageAgents[0].agent = name; },
          append(id) { items = [...items, { id }]; },
          cached(key) { store.viewKey = key; open.id = key; items = Array.from({ length: 1000 }, (_, i) => ({ id: key + ":" + i, quote: true })); },
          source(id) { const event = new Event(CONTEXT_SOURCE_EVENT); event.detail = { source: { machineId: "cached", threadId: open.id, itemId: id } }; window.dispatchEvent(event); },
          revealed() { return revealed; },
          find(query) { findOpen = true; findQuery = query; requestHistoryNavigation({ kind: "find", query, step: 0 }); },
          state() { return { rows, deriving, cancelled, starts }; }
        };
      });
      return { api: () => api, dispose };
    }
  `;
  const javascript = new Bun.Transpiler({ loader: "ts" }).transformSync(code);
  const compiled = compileModule(javascript, { filename: "history-opening.svelte.js", generate: "client", dev: false }).js.code;
  const internal = new URL("../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const { flush, tick } = await import(internal);
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const originalRequest = globalThis.requestAnimationFrame;
  const originalCancel = globalThis.cancelAnimationFrame;
  const originalNow = performance.now;
  let time = 0;
  performance.now = () => time += 5;
  const callbacks = new Map<number, FrameRequestCallback>();
  let next = 0;
  globalThis.requestAnimationFrame = callback => { callbacks.set(++next, callback); return next; };
  globalThis.cancelAnimationFrame = id => { callbacks.delete(id); };
  const tasks = new Map<number, () => void>();
  let nextTask = 0;
  const mounted = module.mount((callback: () => void) => { tasks.set(++nextTask, callback); return nextTask; }, (id: number) => tasks.delete(id));
  const runTasks = () => { const ready = [...tasks.values()]; tasks.clear(); for (const callback of ready) callback(); };
  try {
    flush();
    const api = mounted.api();
    const stale = callbacks.get(next)!;
    expect(api.state()).toMatchObject({ rows: [{ id: "live", text: "initial" }], deriving: true });
    stale(0);
    expect(api.state().starts).toBe(0);
    const staleTask = [...tasks.values()][0]!;
    api.select("B");
    flush();
    expect(tasks.size).toBe(0);
    staleTask();
    stale(0);
    expect(api.state().rows).toEqual([{ id: "live", text: "initial" }]);
    for (let frame = 1; frame <= 3; frame++) {
      api.delta(`Frame ${frame}`);
      flush();
      const id = next;
      const callback = callbacks.get(id)!;
      callbacks.delete(id);
      callback(0);
      runTasks();
      flush();
      expect(api.state().rows.at(-1)).toEqual({ id: "live", text: `Frame ${frame}` });
    }
    expect(api.state()).toMatchObject({ rows: [{ id: "B" }, { id: "live", text: "Frame 3" }], deriving: false, starts: 1 });
    api.durableChange();
    flush();
    expect(api.state().deriving).toBe(true);
    const restarted = callbacks.get(next)!;
    callbacks.delete(next);
    restarted(0);
    runTasks();
    flush();
    expect(api.state().starts).toBe(2);
    expect(api.state().rows.some((row: { id: string }) => row.id === "B")).toBe(true);
    api.select("C");
    flush();
    expect(api.state().rows.some((row: { id: string }) => row.id === "B")).toBe(false);
    const hidden = callbacks.get(next)!;
    hidden(0);
    const hiddenTask = [...tasks.values()][0]!;
    api.hide();
    flush();
    expect(tasks.size).toBe(0);
    hiddenTask();
    hidden(0);
    expect(api.state().rows.at(-1)).toEqual({ id: "live", text: "Frame 3" });
    api.show();
    flush();
    for (let frame = 0; frame < 3; frame++) {
      const id = next;
      const callback = callbacks.get(id)!;
      callbacks.delete(id);
      callback(0);
      runTasks();
      flush();
    }
    expect(api.state()).toMatchObject({ rows: [{ id: "C" }, { id: "live", text: "Frame 3" }], deriving: false });
    api.end();
    flush();
    const scheduled = next;
    const committed = api.state().rows;
    api.hide();
    flush();
    api.show();
    flush();
    expect(next).toBe(scheduled);
    expect(api.state().rows).toBe(committed);
    expect(tasks.size).toBe(0);
    // A roster name unused by communications changes no durable input.
    const durableStarts = api.state().starts;
    api.context("B"); flush();
    api.context("A"); flush();
    expect(api.state().starts).toBe(durableStarts);
    expect(api.state()).toMatchObject({ rows: [{ id: "C" }], deriving: false });
    const keyed = new Map<string, object>();
    const reconcile = () => {
      const ids = new Set<string>(api.state().rows.map((row: { id: string }) => row.id));
      for (const id of keyed.keys()) if (!ids.has(id)) keyed.delete(id);
      for (const id of ids) if (!keyed.has(id)) keyed.set(id, {});
    };
    reconcile();
    const retained = keyed.get("C");
    const stable = () => { reconcile(); expect(keyed.get("C")).toBe(retained); };
    api.append("update-1");
    flush();
    stable();
    const firstUpdate = callbacks.get(next)!;
    callbacks.delete(next);
    firstUpdate(0);
    runTasks();
    flush();
    stable();
    api.append("update-2");
    flush();
    stable();
    firstUpdate(0);
    flush();
    stable();
    for (let frame = 0; frame < 3; frame++) {
      const id = next;
      const callback = callbacks.get(id)!;
      callbacks.delete(id);
      callback(0);
      runTasks();
      flush();
      stable();
    }
    expect(api.state()).toMatchObject({ rows: [{ id: "C" }, { id: "update-1" }, { id: "update-2" }], deriving: false });
    api.cached("offline");
    api.source("offline:421");
    flush();
    await tick();
    expect(api.revealed()).toEqual([]);
    for (let frame = 0; frame < 3; frame++) {
      const id = next;
      const callback = callbacks.get(id)!;
      callbacks.delete(id);
      callback(0);
      runTasks();
      flush();
      await tick();
    }
    expect(api.revealed()).toEqual(["row:offline:421"]);
    api.cached("rejected");
    api.source("rejected:421");
    flush();
    const rejected = callbacks.get(next)!;
    api.select("different");
    flush();
    rejected(0);
    for (let frame = 0; frame < 3; frame++) {
      const id = next;
      const callback = callbacks.get(id)!;
      callbacks.delete(id);
      callback(0);
      runTasks();
      flush();
      await tick();
    }
    expect(api.revealed()).toEqual(["row:offline:421"]);
    api.cached("find");
    api.find("421");
    flush();
    await tick();
    expect(api.revealed()).toEqual(["row:offline:421"]);
    for (let frame = 0; frame < 3; frame++) {
      const id = next;
      const callback = callbacks.get(id)!;
      callbacks.delete(id);
      callback(0);
      runTasks();
      flush();
      await tick();
    }
    expect(api.revealed()).toEqual(["row:offline:421", "row:find:421"]);
    expect(tasks.size).toBe(0);
  } finally {
    mounted.dispose();
    globalThis.requestAnimationFrame = originalRequest;
    globalThis.cancelAnimationFrame = originalCancel;
    performance.now = originalNow;
  }
});

test("real historical card projection and pending navigation complete while every frame streams", async () => {
  const source = await readFile(new URL("./components/ThreadView.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  const conversationKey = $derived(");
  const end = source.indexOf("\n  // Following the bottom is applied", start);
  expect(start).toBeGreaterThan(0);
  expect(end).toBeGreaterThan(start);
  const timeline = import.meta.resolve("@melonsmasher/noli-presentation/timeline");
  const code = `
    import { untrack, tick } from "svelte";
    import { deriveDurableConversation as realDurable, deriveHistoricalProjection as realProjection, updateHistoricalProjection, applyProjectedLive, TurnPresentationProjector, subagentCards, subagentProjection, mergeWorkLogs, liveActivity, entryTimes } from ${JSON.stringify(timeline)};
    const SvelteSet = Set, SvelteMap = Map, flushSync = () => {};
    export function mount(setTimeout, clearTimeout) {
      let api;
      const dispose = $effect.root(() => {
        const store = $state({ viewKey: "A" });
        const records = key => Array.from({ length: 1200 }, (_, i) => ({ id: key + ":" + i, binding_id: key, entry_id: null, turn_id: null, on_path: true, created_ms: i * 10, body: { kind: "assistant", blocks: [{ type: "text", text: key + " reply " + i }], model: null, error: null, aborted: false } }));
        let items = $state.raw(records("A")), visible = $state(true);
        let runningTools = $state([]), drafts = $state([{ messageId: "stream", role: "assistant", ended: false, blocks: [{ kind: "text", text: "initial" }] }]);
        const child = null, childItems = [], mainAgent = null, view = null;
        const messageAgents = [{ id: "main", agent: "Parent", kind: "main", state: "running", status: "running" }, { id: "child", agent: "Worker", parent_id: "main", kind: "sub", created_at: 500, state: "running", status: "running" }];
        const subagents = { selectedId: null, notifications: [] };
        let open = $state({ machineId: "cached", id: "A", liveOrder: null });
        const window = new EventTarget(), CONTEXT_SOURCE_EVENT = "noli-context-source";
        const cleanups = [], onMount = callback => { cleanups.push(callback()); };
        let atBottom = true, findOpen = $state(false), findQuery = $state(""), findIndex = 0;
        const revealed = [], revealMatch = match => revealed.push(match.id);
        const matches = $derived(rows.filter(row => row.kind === "message" && row.item.id.includes(findQuery)).map(row => ({ id: row.id })));
        let durableStarts = 0, projectionStarts = 0, projectionYields = 0, projectionCancels = 0;
        function* deriveDurableConversation(items) { durableStarts++; return yield* realDurable(items); }
        function* deriveHistoricalProjection(...args) {
          projectionStarts++;
          const work = realProjection(...args);
          let complete = false;
          try {
            let step = work.next();
            while (!step.done) { projectionYields++; yield; step = work.next(); }
            complete = true; return step.value;
          } finally { if (!complete) { projectionCancels++; work.return(); } }
        }
        ${source.slice(start, end)}
        rowsView = { reveal(id) { revealed.push(id); } };
        api = {
          delta(text) { drafts[0].blocks[0].text = text; },
          source(id) { const event = new Event(CONTEXT_SOURCE_EVENT); event.detail = { source: { machineId: "cached", threadId: open.id, itemId: id } }; window.dispatchEvent(event); },
          find(query) { findOpen = true; findQuery = query; requestHistoryNavigation({ kind: "find", query, step: 0 }); },
          durableChange() { items = [...items]; },
          select(key) { store.viewKey = key; open.id = key; items = records(key); },
          hide() { visible = false; }, show() { visible = true; },
          state() { return { rows, deriving, projectionPending, durableStarts, projectionStarts, projectionYields, projectionCancels, revealed, pendingNavigation }; }
        };
      });
      return { api: () => api, dispose };
    }
  `;
  const internal = new URL("../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const { flush, tick } = await import(internal);
  const javascript = new Bun.Transpiler({ loader: "ts" }).transformSync(code);
  const compiled = compileModule(javascript, { filename: "projection-opening.svelte.js", generate: "client", dev: false }).js.code;
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const originalRequest = globalThis.requestAnimationFrame, originalCancel = globalThis.cancelAnimationFrame, originalNow = performance.now;
  let time = 0, next = 0;
  performance.now = () => time += 5;
  const callbacks = new Map<number, FrameRequestCallback>();
  globalThis.requestAnimationFrame = callback => { callbacks.set(++next, callback); return next; };
  globalThis.cancelAnimationFrame = id => { callbacks.delete(id); };
  const tasks = new Map<number, () => void>();
  let nextTask = 0;
  const mounted = module.mount((callback: () => void) => { tasks.set(++nextTask, callback); return nextTask; }, (id: number) => tasks.delete(id));
  const runTasks = () => { const ready = [...tasks.values()]; tasks.clear(); for (const callback of ready) callback(); };
  try {
    flush();
    const api = mounted.api();
    let frame = 0;
    const advance = async () => {
      api.delta("Frame " + ++frame); flush();
      const ready = [...callbacks]; callbacks.clear();
      const before = api.state();
      for (const [, callback] of ready) callback(0);
      expect(api.state().rows).toBe(before.rows);
      expect(api.state().deriving).toBe(before.deriving);
      expect(api.state().projectionPending).toBe(before.projectionPending);
      runTasks();
      flush(); await tick();
    };
    const complete = async () => {
      for (let count = 0; count < 160 && (api.state().deriving || api.state().projectionPending); count++) await advance();
      expect(api.state()).toMatchObject({ deriving: false, projectionPending: false });
      expect(callbacks.size).toBe(0);
      expect(tasks.size).toBe(0);
      const last = api.state().rows.at(-1);
      expect(last).toMatchObject({ kind: "draft", draft: { blocks: [{ text: "Frame " + frame }] } });
    };
    api.source("A:421"); flush();
    await complete();
    expect(api.state().revealed).toEqual(["A:421:0:0"]);
    expect(api.state().projectionYields).toBeGreaterThan(20);
    expect(api.state().projectionStarts).toBe(2); // Empty initial overlay, then completed history.
    expect(api.state().rows.some((row: GroupedConversationRow) => row.kind === "subagents")).toBe(true);
    const starts = api.state().projectionStarts;
    for (let i = 0; i < 8; i++) await advance();
    expect(api.state().projectionStarts).toBe(starts);
    expect(callbacks.size).toBe(0);
    expect(tasks.size).toBe(0);
    api.durableChange(); api.find("421"); flush();
    await complete();
    expect(api.state().projectionStarts).toBe(starts + 1);
    expect(api.state().revealed).toEqual(["A:421:0:0", "A:421:0:0"]);
    api.durableChange(); flush();
    while (api.state().deriving) await advance();
    expect(api.state().projectionPending).toBe(true);
    const stale = [...callbacks.values()];
    for (const callback of stale) callback(0);
    const staleTasks = [...tasks.values()];
    api.select("B"); flush();
    expect(tasks.size).toBe(0);
    for (const callback of staleTasks) callback();
    for (const callback of stale) callback(0);
    flush();
    expect(api.state().rows.some((row: GroupedConversationRow) => row.kind === "message" && row.item.id.startsWith("A:"))).toBe(false);
    expect(api.state().projectionCancels).toBeGreaterThan(0);
    api.source("B:421"); flush();
    await complete();
    expect(api.state().revealed.at(-1)).toBe("B:421:0:0");
    api.durableChange(); flush();
    while (api.state().deriving) await advance();
    const hidden = [...callbacks.values()];
    for (const callback of hidden) callback(0);
    const hiddenTasks = [...tasks.values()];
    api.hide(); flush();
    expect(tasks.size).toBe(0);
    for (const callback of hiddenTasks) callback();
    const held = api.state().rows;
    for (const callback of hidden) callback(0);
    api.delta("hidden"); flush();
    expect(api.state().rows).toBe(held);
    api.show(); flush(); await complete();
  } finally {
    mounted.dispose(); globalThis.requestAnimationFrame = originalRequest; globalThis.cancelAnimationFrame = originalCancel; performance.now = originalNow;
  }
});
