import { expect, test } from "bun:test";
import { applyLiveConversation, deriveDurableConversation, RowDerivationCache } from "./activity";
import { deriveCommunicationRows, type GroupedConversationRow } from "./communication-groups";
import { deriveInlineSubagentRows, deriveHistoricalProjection, updateHistoricalProjection, applyProjectedLive, entryTimes, subagentCards, subagentProjection, subagentIdentity } from "./subagent-rows";
import type { ConversationItem } from "./communication";
import type { SubagentInfo, RunningTool } from "@melonsmasher/noli-contracts";
import { newLiveOrder, observeLiveOrder, observeTimelineOrder } from "./live-order";
import { preCutoverConversationRows, stagingGroupCommunicationRows, stagingInlineSubagentRows as oracleInlineSubagentRows, oracleBoundedActivityRows, type GroupedConversationRow as OracleRow } from "./__fixtures__/conversation-rows-oracle";
import { ACTIVITY_ROW_ENTRIES } from "./timeline-rows";

// Placement/grouping still use the independent oracle; only its old captured
// progress payload is reduced to the row's new identity-only contract.
function identityRows(rows: OracleRow[]): GroupedConversationRow[] {
  return rows.map(row => row.kind !== "subagents" ? row : { ...row, agents: row.agents.map(subagentIdentity) });
}
function stagingInlineSubagentRows(...args: Parameters<typeof oracleInlineSubagentRows>): GroupedConversationRow[] {
  return identityRows(oracleInlineSubagentRows(...args));
}

test("cached cooperative root and child projections match the independent staging oracle through live deltas", () => {
  const agents: SubagentInfo[] = [
    { id: "main", agent: "Parent", kind: "main", state: "running", status: "running", tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, created_at: 1 },
    { id: "child", agent: "Worker", parent_id: "main", kind: "sub", state: "running", status: "running", tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, created_at: 30 },
    { id: "peer", agent: "Reviewer", parent_id: "main", kind: "sub", state: "running", status: "running", tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, created_at: 31 },
    { id: "nested", agent: "Nested", parent_id: "child", kind: "sub", state: "running", status: "running", tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, created_at: 35 },
  ];
  const context = { agentId: "main", agentName: "Parent", agents: agents.map(agent => ({ id: agent.id, name: agent.agent })) };
  const items: ConversationItem[] = Array.from({ length: 2000 }, (_, index) => ({
    id: `item-${index}`, binding_id: "root", entry_id: null, turn_id: null, on_path: true, created_ms: index * 20,
    body: { kind: "assistant", blocks: [{ type: "text", text: `Reply ${index}` }], model: null, error: null, aborted: false },
    ...(index === 0 ? { presentation: "brief" as const } : {}),
  }));
  items.push({ id: "completion", binding_id: "root", entry_id: null, turn_id: null, on_path: true, created_ms: 40000,
    body: { kind: "tool_result", tool: "task", call_id: "spawn", text: "Native report", is_error: false } });
  const notifications = [{ agent: agents[1]!, createdMs: 40000, status: "done" as const, sourceId: "completion", report: "Native report" }];
  const cache = new RowDerivationCache();
  const history = deriveDurableConversation(items, cache);
  let durable = history.next();
  while (!durable.done) durable = history.next();
  const derived = cache.derived;
  for (const childView of [false, true]) for (const text of ["Streaming one", "Streaming two"]) {
    const drafts = [{ messageId: "live", role: "assistant" as const, ended: false, blocks: [{ kind: "text" as const, text }] }];
    const live = applyLiveConversation(durable.value, [], drafts);
    const groupedWork = deriveCommunicationRows(live, context, childView);
    let grouped = groupedWork.next();
    let yields = 0;
    while (!grouped.done) { yields++; grouped = groupedWork.next(); }
    expect(yields).toBeGreaterThan(0);
    const cardsWork = deriveInlineSubagentRows(grouped.value, items, agents, childView ? "child" : null, notifications);
    let cards = cardsWork.next();
    yields = 0;
    while (!cards.done) { yields++; cards = cardsWork.next(); }
    expect(yields).toBeGreaterThan(0);
    const expected = stagingInlineSubagentRows(stagingGroupCommunicationRows(preCutoverConversationRows(items, [], drafts), context, childView), items, agents, childView ? "child" : null, notifications);
    const planWork = deriveHistoricalProjection(durable.value, items, context, childView, agents, childView ? "child" : null, notifications);
    let plan = planWork.next();
    while (!plan.done) plan = planWork.next();
    expect(applyProjectedLive(plan.value, [], drafts)).toEqual(expected);
    expect(plan.value.tail.rows.length).toBeLessThan(5);
    expect(cards.value).toEqual(expected);
    expect(cache.derived).toBe(derived);
    expect(cards.value.some(row => row.kind === "subagents")).toBe(true);
  }
});

test("historical prefix/live tail preserves open exchanges, unresolved tools, receipts and launch boundaries", () => {
  const agents: SubagentInfo[] = [
    { id: "main", agent: "Parent", kind: "main", state: "running", status: "running", tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, created_at: 1 },
    { id: "child", agent: "Child", parent_id: "main", kind: "sub", state: "running", status: "running", tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, created_at: 25 },
  ];
  const context = { agentId: "main", agentName: "Parent", agents: agents.map(agent => ({ id: agent.id, name: agent.agent })) };
  const make = (id: string, created_ms: number, body: ConversationItem["body"]): ConversationItem => ({ id, created_ms, body, binding_id: "binding", entry_id: id, turn_id: null, on_path: true });
  const prose = (id: string, time: number) => make(id, time, { kind: "assistant", blocks: [{ type: "text", text: id }], model: null, error: null, aborted: false });
  const send = (id: string, time: number, settled: boolean) => make(id, time, { kind: "assistant", blocks: [{ type: "tool_call", call_id: id, name: "write", arguments: { path: "agent://Child", content: "Original" }, result: settled ? { text: "Delivered to Child.", is_error: false } : null }], model: null, error: null, aborted: false });
  const cases = [
    [prose("old", 10), send("out", 20, true), prose("between", 30), prose("last", 40)],
    [prose("old", 10), send("out", 20, true), make("reset", 30, { kind: "user_message", text: "Next turn" }), prose("last", 40)],
    [prose("old", 10), send("out", 20, false), prose("between", 30), prose("last", 40)],
    [prose("old", 10), send("out", 20, false), make("paired", 21, { kind: "tool_result", call_id: "out", tool: "write", text: "Delivered to Child.", is_error: false }), make("reset", 30, { kind: "user_message", text: "Next turn" }), prose("last", 40)],
    [prose("old", 10), make("receipt", 20, { kind: "tool_result", call_id: "live", tool: "write", text: "Failed delivery", is_error: true }), prose("last", 40)],
    [prose("old", 10), make("thinking", 20, { kind: "assistant", blocks: [{ type: "thinking", text: "Reason" }], model: null, error: null, aborted: false }), prose("last", 40)],
  ];
  for (const items of cases) for (const childView of [false, true]) for (const notifications of [[], [{ agent: agents[1]!, createdMs: 31, status: "done" as const, sourceId: "receipt", report: "Report" }]]) {
    const work = deriveDurableConversation(items);
    let durable = work.next(); while (!durable.done) durable = work.next();
    const projection = deriveHistoricalProjection(durable.value, items, context, childView, agents, null, notifications);
    let plan = projection.next(); while (!plan.done) plan = projection.next();
    for (const tools of [[], [{ call_id: "live", name: "write", arguments: { path: "agent://Child", content: "Latest" }, output: "" }], [{ call_id: "out", name: "write", arguments: { path: "agent://Child", content: "Updated existing" }, output: "" }]]) {
      const drafts = [{ messageId: "draft", role: "assistant" as const, ended: false, blocks: [{ kind: "thinking" as const, text: "Live reason" }, { kind: "text" as const, text: "Latest text" }] }];
      expect(applyProjectedLive(plan.value, tools, drafts)).toEqual(stagingInlineSubagentRows(stagingGroupCommunicationRows(preCutoverConversationRows(items, tools, drafts), context, childView), items, agents, null, notifications));
    }
  }
});

test("live file arguments merge completed A and mutable communication B into one activity", () => {
  const make = (id: string, created_ms: number, body: ConversationItem["body"]): ConversationItem => ({ id, created_ms, body, binding_id: "binding", entry_id: id, turn_id: null, on_path: true });
  const call = (id: string, path: string, completed: boolean) => make(id, id === "A" ? 10 : 20, { kind: "assistant", blocks: [{ type: "tool_call", call_id: id, name: "write", arguments: { path, content: id }, result: completed ? { text: "Written", is_error: false } : null }], model: null, error: null, aborted: false });
  for (const receipt of [false, true]) {
    const items = [call("A", "a.txt", true), call("B", "agent://Child", false),
      ...(receipt ? [make("receipt", 21, { kind: "tool_result", call_id: "B", tool: "write", text: "Delivered to Child.", is_error: false })] : []),
      make("human", 30, { kind: "user_message", text: "Next turn" }),
      make("reply", 40, { kind: "assistant", blocks: [{ type: "text", text: "Reply" }], model: null, error: null, aborted: false })];
    const work = deriveDurableConversation(items);
    let durable = work.next(); while (!durable.done) durable = work.next();
    for (const childView of [false, true]) {
      const context = { agentId: "main", agentName: "Parent", agents: [{ id: "child", name: "Child" }] };
      const historical = deriveHistoricalProjection(durable.value, items, context, childView, [], null, []);
      let plan = historical.next(); while (!plan.done) plan = historical.next();
      const tools = [{ call_id: "B", name: "write", arguments: { path: "b.txt", content: "Live file" }, output: "" }];
      const actual = applyProjectedLive(plan.value, tools, []);
      expect(actual).toEqual(stagingGroupCommunicationRows(preCutoverConversationRows(items, tools), context, childView));
      expect(actual[0]).toMatchObject({ id: "activity:tool:A", kind: "activity", entries: [{ id: "tool:A" }, { id: "tool:B" }] });
      expect(plan.value.prefix).toEqual([]);
    }
  }
});

test("a live reclassification that merges two long logs keeps both of them (#326)", () => {
  const make = (id: string, created_ms: number, body: ConversationItem["body"]): ConversationItem => ({ id, created_ms, body, binding_id: "binding", entry_id: id, turn_id: null, on_path: true });
  const call = (id: string, path: string, completed: boolean, time: number) => make(id, time, { kind: "assistant", blocks: [{ type: "tool_call", call_id: id, name: "write", arguments: { path, content: id }, result: completed ? { text: "Written", is_error: false } : null }], model: null, error: null, aborted: false });
  // Completed log A (48), an unfinished write B to a child, completed log C (48).
  const items = [
    ...Array.from({ length: 48 }, (_, index) => call(`A${index}`, `a${index}.txt`, true, index)),
    call("B", "agent://Child", false, 100),
    ...Array.from({ length: 48 }, (_, index) => call(`C${index}`, `c${index}.txt`, true, 200 + index)),
  ];
  const work = deriveDurableConversation(items);
  let durable = work.next(); while (!durable.done) durable = work.next();
  for (const childView of [false, true]) {
    const context = { agentId: "main", agentName: "Parent", agents: [{ id: "child", name: "Child" }] };
    const historical = deriveHistoricalProjection(durable.value, items, context, childView, [], null, []);
    let plan = historical.next(); while (!plan.done) plan = historical.next();
    // B's live arguments name a file: it becomes an ordinary tool and joins A and C into one log.
    for (const path of ["agent://Child", "b.txt"]) {
      const tools = [{ call_id: "B", name: "write", arguments: { path, content: "Live" }, output: "" }];
      const actual = applyProjectedLive(plan.value, tools, []);
      expect(actual).toEqual(oracleBoundedActivityRows(stagingGroupCommunicationRows(preCutoverConversationRows(items, tools), context, childView), ACTIVITY_ROW_ENTRIES));
      const shown = actual.flatMap(row => row.kind === "activity" ? row.entries.map(entry => entry.id) : []);
      expect(shown.filter(id => id.startsWith("tool:C"))).toHaveLength(48);
      expect(shown.filter(id => id.startsWith("tool:A"))).toHaveLength(48);
    }
  }
});

test("seeded full-history oracle matches prefix plus reclassified live tools at every boundary", () => {
  const agents: SubagentInfo[] = [
    { id: "main", agent: "Parent", kind: "main", state: "running", status: "running", tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, created_at: 1 },
    { id: "child", agent: "Child", parent_id: "main", kind: "sub", state: "running", status: "running", tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, created_at: 11000 },
  ];
  const context = { agentId: "main", agentName: "Parent", agents: agents.map(agent => ({ id: agent.id, name: agent.agent })) };
  for (let seed = 1; seed <= 80; seed++) {
    let state = seed;
    const random = () => { state = (Math.imul(state, 1664525) + 1013904223) >>> 0; return state / 4294967296; };
    const make = (id: string, body: ConversationItem["body"]): ConversationItem => ({ id, body, created_ms: ++time, binding_id: "binding", entry_id: id, turn_id: null, on_path: true });
    let time = 0;
    const prose = (id: string) => make(id, { kind: "assistant", blocks: [{ type: "text", text: id }], model: null, error: null, aborted: false });
    const items: ConversationItem[] = Array.from({ length: 1100 }, (_, i) => prose("history:" + i));
    const tools: (RunningTool & { arguments: { path: string; content: string } })[] = [];
    for (let i = 0; i < 12; i++) {
      const id = "call:" + i, communication = random() < 0.5, mutable = i === 0 || random() < 0.6;
      const arguments_ = { path: communication ? "agent://Child" : `file-${i}.txt`, content: "Original " + i };
      items.push(make(id, { kind: "assistant", blocks: [{ type: "tool_call", call_id: id, name: "write", arguments: arguments_, result: mutable ? null : { text: communication ? "Delivered to Child." : "Written", is_error: false } }], model: null, error: null, aborted: false }));
      if (mutable) {
        tools.push({ call_id: id, name: "write", arguments: { path: communication ? `live-${i}.txt` : "agent://Child", content: "Latest " + i }, output: "" });
        if (random() < 0.5) items.push(make("receipt:" + i, { kind: "tool_result", call_id: id, tool: "write", text: "Recorded receipt", is_error: random() < 0.3 }));
      }
      if (random() < 0.25) items.push(make("human:" + i, { kind: "user_message", text: "Next turn" }));
      else if (random() < 0.4) items.push(prose("between:" + i));
    }
    items.push(make("human:last", { kind: "user_message", text: "Next turn" }), prose("last"));
    const notifications = random() < 0.5 ? [{ agent: agents[1]!, createdMs: 1110, status: "done" as const, sourceId: "receipt:0", report: "Report" }] : [];
    const work = deriveDurableConversation(items);
    let durable = work.next(); while (!durable.done) durable = work.next();
    for (const childView of [false, true]) {
      const historical = deriveHistoricalProjection(durable.value, items, context, childView, agents, null, notifications);
      let plan = historical.next(); while (!plan.done) plan = historical.next();
      for (const live of [tools, tools.map(tool => ({ ...tool, arguments: { ...tool.arguments, path: tool.arguments.path === "agent://Child" ? "second.txt" : "agent://Child" } }))]) {
        const drafts = [{ messageId: "draft", role: "assistant" as const, ended: false, blocks: [{ kind: "text" as const, text: "Seed " + seed }] }];
        const expected = stagingInlineSubagentRows(stagingGroupCommunicationRows(preCutoverConversationRows(items, live, drafts), context, childView), items, agents, null, notifications);
        expect(applyProjectedLive(plan.value, live, drafts)).toEqual(expected);
      }
    }
  }
});

test("a consumed steer stays below earlier live output even after later durable rows arrive", () => {
  const make = (id: string, body: ConversationItem["body"]): ConversationItem => ({ id, body, created_ms: 1, binding_id: "binding", entry_id: id, turn_id: "turn", on_path: true });
  const initial = make("initial", { kind: "prompt", text: "Start", delivery: "prompt", images: [], state: "sent", error: null });
  const steer = make("steer", { kind: "prompt", text: "Change direction", delivery: "steer", images: [], state: "sent", error: null });
  const after = make("after", { kind: "assistant", blocks: [{ type: "text", text: "After the steer" }], model: null, error: null, aborted: false });
  const items = [initial, steer, after];
  const order = newLiveOrder();
  observeLiveOrder(order, { event: "stream_delta", message_id: "earlier", block: 0, kind: "text", text: "Earlier output" });
  observeTimelineOrder(order, steer);
  const drafts = [{ messageId: "earlier", role: "assistant" as const, ended: true, blocks: [{ kind: "text" as const, text: "Earlier output" }] }];
  const work = deriveDurableConversation(items);
  let durable = work.next(); while (!durable.done) durable = work.next();
  const projection = deriveHistoricalProjection(durable.value, items, {}, false, [], null, [], order);
  let plan = projection.next(); while (!plan.done) plan = projection.next();
  expect(applyProjectedLive(plan.value, [], drafts, order).map(row => row.id)).toEqual(["initial", "draft:earlier:0:0", "steer", "after:0:0"]);
});

test("live updates to a long work log visit only its changing end, whatever its length (#326)", () => {
  const visits: number[] = [], copied: number[] = [];
  for (const length of [400, 4000]) {
    const make = (id: string, body: ConversationItem["body"], created_ms: number): ConversationItem => ({ id, body, created_ms, binding_id: "binding", entry_id: id, turn_id: "turn", on_path: true });
    const agents: SubagentInfo[] = [
      { id: "main", agent: "Parent", kind: "main", state: "running", status: "running", tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, created_at: 1 },
      // Launched mid-log: like staging, its card follows the whole log.
      { id: "child", agent: "Child", parent_id: "main", kind: "sub", state: "running", status: "running", tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, created_at: length / 2 },
    ];
    const context = { agentId: "main", agentName: "Parent", agents: agents.map(agent => ({ id: agent.id, name: agent.agent })) };
    const items = [make("prompt", { kind: "prompt", text: "Integrate", delivery: "prompt", images: [], state: "sent", error: null }, 1)];
    for (let index = 0; index < length; index++) {
      const last = index === length - 1;
      items.push(make(`work:${index}`, { kind: "assistant", blocks: [{ type: "thinking", text: `Step ${index}` }, { type: "tool_call", call_id: `call:${index}`, name: "read", arguments: { path: `f${index}` }, result: last ? null : { text: "ok", is_error: false } }], model: null, error: null, aborted: false }, index + 2));
      // A completion notification replaces this call's entry inside the log.
      if (index === 10) items.push(make("receipt", { kind: "tool_result", call_id: "call:10", tool: "read", text: "Delivered", is_error: false }, index + 2));
    }
    const notifications = [{ agent: agents[1]!, createdMs: length + 100, status: "done" as const, sourceId: "receipt", report: "Report" }];
    const work = deriveDurableConversation(items);
    let durable = work.next(); while (!durable.done) durable = work.next();
    const projection = deriveHistoricalProjection(durable.value, items, context, false, agents, null, notifications);
    let plan = projection.next(); while (!plan.done) plan = projection.next();
    // Every entry a live update reads from the projection is counted. Later
    // stages only work on what this first pass read, plus live entries.
    let count = 0;
    const counted = <T extends { kind: string }>(rows: T[]): T[] => rows.map(row => "entries" in row && Array.isArray(row.entries) ? { ...row, entries: new Proxy(row.entries, { get(target, key, receiver) { if (typeof key === "string" && /^\d+$/.test(key)) count++; return Reflect.get(target, key, receiver); } }) } : row);
    const measured = { ...plan.value, prefix: counted(plan.value.prefix), tail: { ...plan.value.tail, rows: counted(plan.value.tail.rows) } };
    let previous: GroupedConversationRow[] = [];
    for (const output of ["a", "ab", "abc"]) {
      const tools = [{ call_id: `call:${length - 1}`, name: "read", arguments: { path: "live" }, output }];
      const drafts = [{ messageId: "draft", role: "assistant" as const, ended: false, blocks: [{ kind: "thinking" as const, text: `Reading ${output}` }] }];
      count = 0;
      const rows = applyProjectedLive(measured, tools, drafts);
      expect(rows).toEqual(identityRows(oracleBoundedActivityRows(oracleInlineSubagentRows(stagingGroupCommunicationRows(preCutoverConversationRows(items, tools, drafts), context, false), items, agents, null, notifications), ACTIVITY_ROW_ENTRIES)));
      expect(rows.every(row => row.kind !== "activity" || row.entries.length <= ACTIVITY_ROW_ENTRIES)).toBe(true);
      if (previous.length) copied.push(rows.reduce((sum, row, index) => row === previous[index] ? sum : sum + (row.kind === "activity" ? row.entries.length : 1), 0));
      previous = rows;
    }
    visits.push(count);
  }
  expect(visits[0]).toBeLessThanOrEqual(2 * ACTIVITY_ROW_ENTRIES);
  expect(visits[1]).toBe(visits[0]);
  expect(Math.max(...copied)).toBeLessThanOrEqual(2 * ACTIVITY_ROW_ENTRIES);
  expect(copied.slice(2)).toEqual(copied.slice(0, 2));
});

test("a transcript growing by appends and replacements projects like the oracle at every step (#326)", () => {
  const agents: SubagentInfo[] = [
    { id: "main", agent: "Parent", kind: "main", state: "running", status: "running", tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, created_at: 1 },
    { id: "child", agent: "Child", parent_id: "main", kind: "sub", state: "running", status: "running", tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, created_at: 61 },
  ];
  const context = { agentId: "main", agentName: "Parent", agents: agents.map(agent => ({ id: agent.id, name: agent.agent })) };
  const make = (id: string, created_ms: number, body: ConversationItem["body"]): ConversationItem => ({ id, created_ms, body, binding_id: "binding", entry_id: id, turn_id: "turn", on_path: true });
  const call = (index: number, result: boolean) => make(`work:${index}`, index, { kind: "assistant", blocks: [{ type: "thinking", text: `Step ${index}` }, { type: "tool_call", call_id: `call:${index}`, name: index % 7 === 0 ? "task" : "read", arguments: { path: `f${index}` }, result: result ? { text: "ok", is_error: false } : null }], model: null, error: null, aborted: false });
  const notifications = [{ agent: agents[1]!, createdMs: 90, status: "done" as const, report: "Report" }];
  for (const fresh of [false, true]) {
    let items: ConversationItem[] = [make("prompt", 0, { kind: "prompt", text: "Integrate", delivery: "prompt", images: [], state: "sent", error: null })];
    for (let index = 1; index <= 120; index++) {
      // The store's upserts: a copy that appends the call, then one that replaces it with its result.
      for (const result of [false, true]) {
        items = result ? [...items.slice(0, -1), call(index, true)] : [...items, call(index, false)];
        if (index % 30 === 0 && result) items = [...items, make(`prose:${index}`, index, { kind: "assistant", blocks: [{ type: "text", text: `Checkpoint ${index}` }], model: null, error: null, aborted: false })];
        // A fresh copy of every record is another transcript: its index starts over.
        const source = fresh ? items.map(item => ({ ...item })) : items;
        const work = deriveDurableConversation(source);
        let durable = work.next(); while (!durable.done) durable = work.next();
        const projection = deriveHistoricalProjection(durable.value, source, context, false, agents, null, notifications);
        let plan = projection.next(); while (!plan.done) plan = projection.next();
        expect(applyProjectedLive(plan.value, [], [])).toEqual(identityRows(oracleBoundedActivityRows(oracleInlineSubagentRows(stagingGroupCommunicationRows(preCutoverConversationRows(source), context, false), source, agents, null, notifications), ACTIVITY_ROW_ENTRIES)));
      }
    }
  }
});

test("entryTimes gives each work-log entry its record's time, and none for live work", () => {
  const records: ConversationItem[] = [
    { id: "w1", created_ms: 4000, binding_id: "b", entry_id: null, turn_id: null, on_path: true, body: { kind: "assistant", aborted: false, error: null, model: null, blocks: [{ type: "thinking", text: "Plan" }, { type: "tool_call", call_id: "c1", name: "bash", arguments: { command: "ls" }, result: { text: "", is_error: false } }] } } as ConversationItem,
  ];
  const time = entryTimes(records);
  expect(time({ id: "w1:0", kind: "detail", label: "Thinking", text: "Plan" })).toBe(4000);
  expect(time({ id: "tool:c1", kind: "tool", block: { type: "tool_call", call_id: "c1", name: "bash", arguments: {}, result: null } as never, running: null })).toBe(4000);
  expect(time({ id: "tool:live", kind: "tool", block: { type: "tool_call", call_id: "live", name: "bash", arguments: {}, result: null } as never, running: null })).toBeNull();
});

test("card placement, cooperative inputs and live tails never read or retain progress", () => {
  const initial: SubagentInfo = { id: "child", agent: "Worker", kind: "sub", parent_id: "main", created_at: 2, status: "running", state: "running", duration_ms: 1, tokens: 1, cost: 1, tool_count: 1 };
  const progress = ["duration_ms", "tokens", "cost", "cost_source", "cost_total", "last_activity", "current_tool", "last_intent", "requests", "context_tokens", "session_cost", "tool_count"];
  const guarded = new Proxy(initial, { get(target, key, receiver) {
    if (progress.includes(String(key))) throw new Error(`projection read progress: ${String(key)}`);
    return Reflect.get(target, key, receiver);
  } });
  // Positive control for the read trap before using it as an absence oracle.
  expect(() => guarded.duration_ms).toThrow("projection read progress");
  const events = [{ agent: guarded, createdMs: 3, status: "done" as const, report: "Report" }];
  const original = subagentCards([guarded], null, events);
  const signature = JSON.stringify(subagentProjection([guarded], null, events));
  for (let update = 0; update < 200; update++) {
    const next = { ...initial, duration_ms: update, tokens: update, cost: update, tool_count: update, current_tool: update % 2 ? "ask" : "read", last_intent: `Intent ${update}`, streaming: !!(update % 2), last_activity: update, requests: update, context_tokens: update, session_cost: update };
    expect(subagentCards([next], null, [{ ...events[0]!, agent: next }])).toEqual(original);
    expect(JSON.stringify(subagentProjection([next], null, [{ ...events[0]!, agent: next }]))).toBe(signature);
  }
  expect(subagentCards([{ ...initial, status: "completed", state: "idle" }], null)).not.toEqual(original);
  expect(subagentCards([{ ...initial, created_at: 4 }], null)).not.toEqual(subagentCards([initial], null));
  expect(subagentCards([{ ...initial, parent_id: "other" }, { ...initial, id: "other" }], "main").size).toBe(1);
  const work = deriveHistoricalProjection({ rows: [], tools: new Map(), results: new Map() }, [], {}, false, [guarded], null, events);
  let step = work.next(); while (!step.done) step = work.next();
  const plan = step.value;
  for (const agent of [...plan.agents, ...plan.notifications.map(event => event.agent)]) {
    expect(Object.keys(agent).sort()).toEqual(["agent", "created_at", "description", "id", "kind", "parent_id", "state", "status", "streaming", "task"]);
  }
  const before = applyProjectedLive(plan, [], []);
  initial.duration_ms = 9999;
  initial.current_tool = "changed after snapshot";
  expect(applyProjectedLive(plan, [], [])).toEqual(before);
  for (const row of before) if (row.kind === "subagents") for (const agent of row.agents) {
    expect(Object.keys(agent).sort()).toEqual(["agent", "created_at", "description", "id", "kind", "parent_id", "state", "status", "streaming", "task"]);
  }
  // agents_list passes bridge rows through; the server explicitly supports
  // idle/unknown + streaming in thread_agent_counts_match_child_activity_semantics.
  for (const state of ["idle", "unknown"] as const) {
    const unknown = { ...initial, status: "unknown", state };
    expect(subagentCards([{ ...unknown, streaming: false }], null).get("subagent:child")?.live).toBe(false);
    expect(subagentCards([{ ...unknown, streaming: true }], null).get("subagent:child")?.live).toBe(true);
    expect(subagentProjection([{ ...unknown, streaming: true }], null).agents[0]?.streaming).toBe(true);
    expect(subagentProjection([{ ...unknown, streaming: false }], null).agents[0]?.streaming).toBe(false);
  }
});

test("seeded roster lifecycle, placement and notification edits equal full root/child projection", () => {
  const drain = <T>(work: Generator<void, T>): T => { let step = work.next(); while (!step.done) step = work.next(); return step.value; };
  const make = (id: string, time: number, body: ConversationItem["body"]): ConversationItem => ({ id, created_ms: time, body, binding_id: "binding", entry_id: id, turn_id: `turn-${Math.floor(time / 100)}`, on_path: true });
  const worker = (id: string, parent_id: string, created_at: number): SubagentInfo => ({ id, agent: id, parent_id, kind: "sub", created_at, state: "running", status: "running", duration_ms: 0, tokens: 0, cost: 0, tool_count: 0 });
  for (let seed = 1; seed <= 20; seed++) for (const childView of [false, true]) {
    let state = seed;
    const random = (limit: number) => { state = (Math.imul(state, 1664525) + 1013904223) >>> 0; return state % limit; };
    const items: ConversationItem[] = [];
    for (let turn = 0; turn < 25; turn++) {
      const time = turn * 100 + 1;
      items.push(make(`prompt-${turn}`, time, { kind: "user_message", text: `Task ${turn}` }));
      items.push(make(`work-${turn}`, time + 10, { kind: "assistant", blocks: [{ type: "thinking", text: "Reason" }, { type: "tool_call", name: "read", call_id: `call-${turn}`, arguments: { path: "file" }, result: { text: "Read", is_error: false } }], model: null, error: null, aborted: false }));
      items.push(make(`receipt-${turn}`, time + 12, { kind: "tool_result", tool: "read", call_id: `call-${turn}`, text: "Report", is_error: false }));
      // Repeated communication in one root turn exercises retained exchange
      // grouping; child views keep their independent inline/exchange rules.
      for (let message = 0; message < 4; message++) items.push(make(`send-${turn}-${message}`, time + 15 + message, { kind: "assistant", blocks: [{ type: "tool_call", name: "write", call_id: `send-${turn}-${message}`, arguments: { path: "agent://worker", content: `Message ${message}` }, result: { text: "Delivered to worker.", is_error: false } }], model: null, error: null, aborted: false }));
      items.push(make(`answer-${turn}`, time + 30, { kind: "assistant", blocks: [{ type: "text", text: "Answer" }], model: null, error: null, aborted: false }));
      items.push(make(`end-${turn}`, time + 40, { kind: "turn_ended", end: "completed", error: null, retryable: false }));
    }
    const context = { agentId: "main", agentName: "Parent", agents: [{ id: "worker", name: "worker" }] }, parentId = childView ? "parent" : null;
    let agents: SubagentInfo[] = [worker("parent", "main", 3), ...Array.from({ length: 12 }, (_, index) => worker(`child-${index}`, index % 2 ? "main" : "parent", index * 100 + 21))];
    let notifications: { agent: SubagentInfo; createdMs: number; status: "done"; sourceId: string; report: string }[] = [{ agent: agents[1]!, createdMs: 150, status: "done", sourceId: "receipt-1", report: "Initial report" }];
    const base = drain(deriveDurableConversation(items));
    let plan = drain(deriveHistoricalProjection(base, items, context, childView, agents, parentId, notifications));
    for (let step = 0; step < 80; step++) {
      const at = random(agents.length), agent = agents[at]!;
      switch (step % 8) {
        case 0: agents = agents.map((value, index) => index === at ? { ...value, state: "idle", status: "completed", streaming: false } : value); break;
        case 1: agents = agents.map((value, index) => index === at ? { ...value, created_at: random(2600) } : value); break;
        case 2: agents = [...agents, worker(`restored-${step}`, random(2) ? "main" : "parent", random(2600))]; break;
        case 3: agents = agents.filter((_, index) => index !== at); break;
        case 4: agents = agents.map((value, index) => index === at ? { ...value, parent_id: value.parent_id === "main" ? "parent" : "main" } : value); break;
        case 5: agents = agents.map((value, index) => index === at ? { ...value, state: "idle", status: "unknown", streaming: true, task: `Revised ${step}` } : value); break;
        case 6: notifications = [...notifications.slice(-2), { agent, createdMs: random(2600), status: "done", sourceId: `receipt-${random(25)}`, report: `Report ${step}` }]; break;
        case 7: notifications = notifications.map(event => ({ ...event, agent: agents.find(value => value.id === event.agent.id) ?? event.agent, report: `Updated ${step}` })); break;
      }
      plan = drain(updateHistoricalProjection(plan, agents, parentId, notifications));
      const full = drain(deriveHistoricalProjection(base, items, context, childView, agents, parentId, notifications));
      for (const drafts of [[], [{ messageId: "live", role: "assistant" as const, ended: false, blocks: [{ kind: "text" as const, text: `Live ${step}` }] }]]) {
        const actual = applyProjectedLive(plan, [], drafts);
        expect(actual).toEqual(applyProjectedLive(full, [], drafts));
        expect(actual).toEqual(identityRows(oracleBoundedActivityRows(oracleInlineSubagentRows(stagingGroupCommunicationRows(preCutoverConversationRows(items, [], drafts), context, childView), items, agents, parentId, notifications), ACTIVITY_ROW_ENTRIES)));
      }
    }
  }
}, 30000);

test("cancelling a scoped roster pass preserves the installed plan and its size index", () => {
  const drain = <T>(work: Generator<void, T>): T => { let step = work.next(); while (!step.done) step = work.next(); return step.value; };
  const items: ConversationItem[] = Array.from({ length: 600 }, (_, index) => ({ id: `item-${index}`, binding_id: "binding", entry_id: null, turn_id: "turn", on_path: true, created_ms: index + 1, body: { kind: "assistant", blocks: [{ type: "text", text: `${index}` }], model: null, error: null, aborted: false } }));
  const agent: SubagentInfo = { id: "child", agent: "Worker", kind: "sub", created_at: 200, state: "running", status: "running", duration_ms: 0, tokens: 0, cost: 0, tool_count: 0 };
  const base = drain(deriveDurableConversation(items));
  const plan = drain(deriveHistoricalProjection(base, items, {}, false, [agent], null, []));
  const before = applyProjectedLive(plan, [], []), cancelled = updateHistoricalProjection(plan, [{ ...agent, created_at: 300 }], null);
  expect(cancelled.next().done).toBe(false);
  cancelled.return(plan);
  expect(applyProjectedLive(plan, [], [])).toEqual(before);
  const moved = [{ ...agent, created_at: 400, state: "idle" as const, status: "completed" }];
  const next = drain(updateHistoricalProjection(plan, moved, null));
  expect(applyProjectedLive(next, [], [])).toEqual(applyProjectedLive(drain(deriveHistoricalProjection(base, items, {}, false, moved, null, [])), [], []));
});
