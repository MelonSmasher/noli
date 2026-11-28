/// <reference types="bun" />
import { describe, expect, test } from "bun:test";
import { applyLiveConversation, conversationRows, deriveConversationRows, deriveDurableConversation, RowDerivationCache, splitAdvisories, type ActivityEntry } from "./activity";
import { activityLine } from "./activity-category";
import type { AssistantBlock, TimelineItem, RunningTool } from "@melonsmasher/noli-contracts";
import type { StreamDraft } from "./stream-draft";
import { newLiveOrder, observeLiveOrder, observeTimelineOrder } from "./live-order";
import { preCutoverConversationRows } from "./__fixtures__/conversation-rows-oracle";

const item = (id: string, body: TimelineItem["body"]): TimelineItem => ({ id, body, created_ms: 0, binding_id: "binding", entry_id: id, turn_id: null, on_path: true });
const text = (text: string): AssistantBlock => ({ type: "text", text });
const tool = (call_id: string): Extract<AssistantBlock, { type: "tool_call" }> => ({ type: "tool_call", call_id, name: "read", arguments: { path: "README.md" }, intent: "Read documentation", result: { text: "contents", is_error: false } });
const assistant = (id: string, blocks: AssistantBlock[]) => item(id, { kind: "assistant", blocks, model: "model", aborted: false, error: null });

test("cooperative full-history passes publish only the complete exact result", () => {
  const items = Array.from({ length: 2000 }, (_, index) => assistant(`chunk-${index}`, [text(`Reply ${index}`)]));
  const cache = new RowDerivationCache();
  const work = deriveConversationRows(items, [], [], undefined, cache);
  let step = work.next();
  let chunks = 0;
  while (!step.done) { expect(step.value).toBeUndefined(); chunks++; step = work.next(); }
  expect(chunks).toBe(Math.floor(items.length * 3 / 128));
  expect(step.value).toEqual(conversationRows(items));
  expect(cache.derived).toBe(2000);
  const cancelled = deriveConversationRows(items, [], [], undefined, new RowDerivationCache());
  expect(cancelled.next().done).toBe(false);
  expect(cancelled.return([])).toEqual({ done: true, value: [] });
  expect(cancelled.next().done).toBe(true);
});

test("full history derives once per identity and only changed durable records per delta", () => {
  const cache = new RowDerivationCache();
  const items = Array.from({ length: 2000 }, (_, index) => assistant(`reply-${index}`, [text(`Reply ${index}`)]));
  const first = conversationRows(items, [], [], undefined, cache);
  expect(cache.derived).toBe(2000);
  expect(conversationRows(items, [], [], undefined, cache)).toEqual(first);
  expect(cache.derived).toBe(2000);
  expect(cache.reused).toBe(2000);
  conversationRows(items, [], [{ messageId: "draft", role: "assistant", ended: false, blocks: [{ kind: "text", text: "Streaming" }] }], undefined, cache);
  expect(cache.derived).toBe(2000);
  const changed = [...items];
  changed[1999] = assistant("reply-1999", [text("Replacement")]);
  conversationRows(changed, [], [], undefined, cache);
  expect(cache.derived).toBe(2001);
});

test("cached rows revalidate full-history pairing, effort and interruption scopes", () => {
  const cache = new RowDerivationCache();
  const call = assistant("call", [{ ...tool("paired"), result: null }]);
  const reason = assistant("reason", [{ type: "thinking", text: "Reason" }]);
  const aborted = item("aborted", { kind: "assistant", blocks: [], model: null, aborted: true, error: "Interrupted by user" });
  const before = [call, reason, aborted];
  const first = conversationRows(before, [], [], undefined, cache);
  const after = [item("effort", { kind: "marker", text: "Thinking: high" }), ...before,
    item("result", { kind: "tool_result", call_id: "paired", tool: "read", text: "Final", is_error: false }),
    item("end", { kind: "turn_ended", end: "interrupted", error: null, retryable: false })];
  expect(conversationRows(after, [], [], undefined, cache)).toEqual(conversationRows(after, [], [], undefined, new RowDerivationCache()));
  expect(conversationRows(before, [], [], undefined, cache)).toEqual(first);
  expect(conversationRows(before, [], [], undefined, cache)).toEqual(first);
});

test("durable derivation advances with changing live state and preserves exact final overlays", () => {
  const items = Array.from({ length: 2000 }, (_, index) => assistant(`live-${index}`, [text(`Reply ${index}`)]));
  items.push(assistant("live-call", [{ ...tool("running"), result: null }]));
  const cache = new RowDerivationCache();
  const work = deriveDurableConversation(items, cache);
  let step = work.next();
  let frames = 0;
  const drafts = [{ messageId: "live", role: "assistant" as const, ended: false, blocks: [{ kind: "text" as const, text: "" }] }];
  while (!step.done) {
    drafts[0]!.blocks[0]!.text = `Frame ${++frames}`;
    step = work.next();
  }
  expect(frames).toBe(Math.floor(items.length * 3 / 128));
  const running: RunningTool[] = [{ call_id: "running", name: "read", arguments: { path: "changed" }, intent: "Latest", output: "Latest output" }];
  const rows = applyLiveConversation(step.value, running, drafts);
  expect(rows).toEqual(conversationRows(items, running, drafts));
  expect(rows.at(-1)).toMatchObject({ kind: "draft", draft: { blocks: [{ text: `Frame ${frames}` }] } });
  expect(cache.derived).toBe(2001);
  drafts[0]!.blocks[0]!.text = "Latest delta";
  expect(applyLiveConversation(step.value, running, drafts).at(-1)).toMatchObject({ draft: { blocks: [{ text: "Latest delta" }] } });
  expect(cache.derived).toBe(2001);
});

test("live overlays preserve durable communication receipts, thinking effort and cache immutability", () => {
  const call: AssistantBlock = { type: "tool_call", call_id: "send", name: "write", arguments: { path: "agent://Main", content: "Original" }, result: null };
  const items = [item("effort", { kind: "marker", text: "Thinking: high" }), assistant("send", [call])];
  const work = deriveDurableConversation(items);
  let step = work.next();
  while (!step.done) step = work.next();
  const original = JSON.stringify(step.value.rows);
  const live: RunningTool = { call_id: "send", name: "write", arguments: { path: "agent://Main", content: "Latest" }, output: "pending" };
  const drafts = [{ messageId: "reason", role: "assistant" as const, ended: false, blocks: [{ kind: "thinking" as const, text: "Thinking now" }] }];
  const rows = applyLiveConversation(step.value, [live], drafts);
  expect(rows[0]).toMatchObject({ id: "tool:send", annotation: { receipt: "sending" }, item: { body: { blocks: [{ text: "Latest" }] } } });
  expect(rows.at(-1)).toMatchObject({ kind: "activity", entries: [{ label: "Thinking", effort: "high", text: "Thinking now" }] });
  expect(JSON.stringify(step.value.rows)).toBe(original);
  expect(applyLiveConversation(step.value)).toBe(step.value.rows);
});

test("a live update to one tool keeps every other entry's line object", () => {
  const items = [assistant("work", [tool("done-1"), { type: "thinking", text: "Reasoning" }, tool("done-2"), { ...tool("running"), result: null }])];
  const work = deriveDurableConversation(items);
  let step = work.next();
  while (!step.done) step = work.next();
  const entries = (output: string) => applyLiveConversation(step.value, [{ call_id: "running", name: "read", arguments: { path: "README.md" }, intent: "Reading the docs", output }])
    .flatMap(row => row.kind === "activity" ? row.entries : []);
  const before = entries("first chunk"), after = entries("second chunk");
  const lines = (list: ActivityEntry[]) => Object.fromEntries(list.map(entry => [entry.id, activityLine(entry)]));
  const [first, second] = [lines(before), lines(after)];
  expect(Object.keys(second)).toEqual(Object.keys(first));
  for (const id of Object.keys(first)) if (id !== "tool:running") expect(second[id]).toBe(first[id]!);
  expect(second["tool:running"]).toMatchObject({ text: "Reading the docs", status: "running" });
  // Find and copy read the same cached line.
  expect(activityLine(before[0]!)).toBe(first[before[0]!.id]!);
});

test("live arguments override original calls before separate receipts on cold and cached paths", () => {
  const call = assistant("write", [{ type: "tool_call", call_id: "send", name: "write", arguments: { path: "agent://Main", content: "Original" }, result: null }]);
  const receipt = item("receipt", { kind: "tool_result", call_id: "send", tool: "write", text: "Delivered to Main.", is_error: false });
  const live: RunningTool = { call_id: "send", name: "write", arguments: { path: "agent://Main", content: "Latest" }, output: "" };
  const cache = new RowDerivationCache();
  for (let pass = 0; pass < 2; pass++) {
    const rows = conversationRows([call, receipt], [live], [], undefined, cache);
    expect(rows).toEqual(preCutoverConversationRows([call, receipt], [live]));
    expect(rows[0]).toMatchObject({ annotation: { receipt: "delivered" }, item: { body: { blocks: [{ text: "Latest" }] } } });
  }
  expect(cache.reused).toBe(2);
});

test("cached durable/live derivation equals the independent pre-cutover semantic oracle", () => {
  let seed = 45;
  const random = () => { seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0; return seed; };
  for (let fixture = 0; fixture < 80; fixture++) {
    const items: TimelineItem[] = [item("effort", { kind: "marker", text: fixture % 2 ? "Thinking: high" : "Thinking: low" })];
    const running: RunningTool[] = [];
    for (let at = 0; at < 12; at++) {
      const id = `${fixture}:${at}`;
      const kind = random() % 6;
      if (kind === 0) items.push(assistant(id, [text(`Reply ${id}<advisory severity="note">Advice</advisory>`), { type: "thinking", text: `Reason ${id}` }]));
      else if (kind === 1) items.push(item(id, { kind: "user_message", text: `Prompt ${id}` }));
      else if (kind === 2 || kind === 3) {
        const name = kind === 2 ? "write" : "read";
        const arguments_ = kind === 2 ? { path: "agent://Main", content: "Original" } : { path: "Original" };
        const result = fixture % 3 === 0 ? { text: "inline failure", is_error: true } : null;
        items.push(assistant(id, [{ type: "tool_call", call_id: id, name, arguments: arguments_, intent: "Original intent", result }]));
        const liveName = fixture % 4 === 0 ? (name === "read" ? "write" : "read") : name;
        running.push({ call_id: id, name: liveName, arguments: kind === 2 ? { path: "agent://Main", content: "Latest" } : { path: "Latest" }, intent: "Latest intent", output: "Live output" });
        if (fixture % 2 === 0) items.push(item(`${id}:result`, { kind: "tool_result", call_id: id, tool: fixture % 8 === 0 ? liveName : name, text: kind === 2 ? "Delivered to Main." : "Separate output", is_error: false }));
      } else if (kind === 4) items.push(item(id, { kind: "bash", command: "pwd", output: "/tmp", exit_code: 0 }));
      else {
        items.push(assistant(id, []));
        items[items.length - 1]!.body = { kind: "assistant", blocks: [], model: null, aborted: true, error: "Interrupted by user" };
        items.push(item(`${id}:end`, { kind: "turn_ended", end: "interrupted", error: null, retryable: false }));
      }
    }
    running.push({ call_id: "live-only", name: "read", arguments: { path: "Live" }, output: "Live only" });
    const drafts = [{ messageId: "draft", role: "assistant" as const, ended: fixture % 3 === 0, blocks: [{ kind: "thinking" as const, text: "Live reason" }, { kind: "text" as const, text: "Live text<advisory>Live advisory</advisory>After" }] }];
    const order = newLiveOrder();
    observeLiveOrder(order, { event: "stream_delta", message_id: "draft", block: 0, kind: "thinking", text: "Live reason" });
    observeLiveOrder(order, { event: "tool_started", tool: running.at(-1)! });
    observeLiveOrder(order, { event: "stream_delta", message_id: "draft", block: 1, kind: "text", text: "Live text" });
    const cache = new RowDerivationCache();
    const expected = preCutoverConversationRows(items, running, drafts, order);
    expect(conversationRows(items, running, drafts, order, cache)).toEqual(expected);
    expect(conversationRows(items, running, drafts, order, cache)).toEqual(expected);
    expect(conversationRows(items, [], drafts, order, cache)).toEqual(preCutoverConversationRows(items, [], drafts, order));
  }
});

describe("conversation activity", () => {
  test("effort changes annotate reasoning without adding timeline notices", () => {
    const marker = (id: string, level: string) => item(id, { kind: "marker", text: `Thinking: ${level}` });
    const rows = conversationRows([
      marker("high", "xhigh"),
      assistant("first", [{ type: "thinking", text: "First reason" }]),
      marker("low", "low"),
      assistant("second", [{ type: "thinking", text: "Second reason" }]),
      item("note", { kind: "marker", text: "Thinking: check the boundary" }),
    ], [], [{ messageId: "live", role: "assistant", ended: false, blocks: [{ kind: "thinking", text: "Live reason" }] }]);
    expect(rows.map(row => row.kind)).toEqual(["activity"]);
    expect(rows[0]?.kind === "activity" && rows[0].entries.map(entry => entry.kind === "detail" && [entry.text, entry.effort])).toEqual([
      ["First reason", "xhigh"], ["Second reason", "low"],
      ["Thinking: check the boundary", undefined], ["Live reason", "low"],
    ]);
    expect(conversationRows([marker("only", "medium")])).toEqual([]);
  });

  test("a model change is a message row, shown as a divider, not a work-log note (noli#338)", () => {
    const rows = conversationRows([
      assistant("first", [{ type: "thinking", text: "Reason" }]),
      item("model", { kind: "marker", text: "Model: provider/model" }),
      item("checkpoint", { kind: "marker", text: "Checkpoint 4" }),
    ]);
    expect(rows.map(row => [row.kind, row.id])).toEqual([["activity", "activity:first:0"], ["message", "model"], ["activity", "activity:checkpoint:0"]]);
  });

  test("default effort resets later reasoning without changing historical effort", () => {
    const reset = item("default", { kind: "marker", text: "Thinking: default" });
    const rows = conversationRows([
      item("xhigh", { kind: "marker", text: "Thinking: xhigh" }),
      assistant("before", [{ type: "thinking", text: "Before reset" }]),
      reset,
      assistant("after", [{ type: "thinking", text: "After reset" }]),
    ], [], [{ messageId: "live", role: "assistant", ended: false, blocks: [{ kind: "thinking", text: "Live after reset" }] }]);
    expect(rows.map(row => row.kind)).toEqual(["activity"]);
    expect(rows[0]?.kind === "activity" && rows[0].entries.map(entry => entry.kind === "detail" && [entry.text, entry.effort])).toEqual([
      ["Before reset", "xhigh"], ["After reset", undefined], ["Live after reset", undefined],
    ]);
    expect(conversationRows([reset])).toEqual([]);
  });

  test("a page whose thinking change is on an older page uses each item's recorded effort (#312)", () => {
    const recorded = (id: string, effort: string | undefined) => ({ ...assistant(id, [{ type: "thinking", text: `${id} reason` }]), ...(effort ? { effort } : {}) });
    const drafts: StreamDraft[] = [{ messageId: "live", role: "assistant", ended: false, blocks: [{ kind: "thinking", text: "Live reason" }] }];
    const efforts = (items: TimelineItem[]) => {
      const rows = conversationRows(items, [], drafts);
      return rows.flatMap(row => row.kind === "activity" ? row.entries.map(entry => entry.kind === "detail" && [entry.text, entry.effort]) : []);
    };
    // No marker in the window: the server's path level, per item, then for the live draft.
    expect(efforts([recorded("xhigh", "xhigh"), recorded("max", "max")])).toEqual([["xhigh reason", "xhigh"], ["max reason", "max"], ["Live reason", "max"]]);
    // Unknown stays unknown: nothing recorded and no marker.
    expect(efforts([recorded("plain", undefined)])).toEqual([["plain reason", undefined], ["Live reason", undefined]]);
    // An in-window change governs the rows after it.
    expect(efforts([recorded("before", "high"), item("change", { kind: "marker", text: "Thinking: low" }), recorded("after", "low")]))
      .toEqual([["before reason", "high"], ["after reason", "low"], ["Live reason", "low"]]);
  });

  test("keeps pending and delivering steers visible with the same row identity", () => {
    for (const delivery of ["steer", "follow_up", "prompt"] as const) {
      const queued: TimelineItem = { ...item("queued", { kind: "prompt", text: "Next instruction", images: [], delivery, state: "pending", error: null }), entry_id: null };
      for (const state of ["pending", "delivering", "sent", "unknown", "failed", "cancelled"] as const) {
        const current = { ...queued, body: { ...queued.body as Extract<TimelineItem["body"], { kind: "prompt" }>, state } };
        expect(conversationRows([current])).toEqual([{ id: current.id, kind: "message", item: current }]);
      }
      const consumed = { ...queued, entry_id: "native-user-entry" };
      expect(conversationRows([consumed])).toEqual([{ id: queued.id, kind: "message", item: consumed }]);
    }
  });

  test("consumed inputs split observed model and tool activity without hoisting earlier output", () => {
    const order = newLiveOrder();
    const start = item("start", { kind: "user_message", text: "Start" });
    const steer = item("steer", { kind: "prompt", text: "Change course", images: [], delivery: "steer", state: "sent", error: null });
    const drafts = [{ messageId: "before", role: "assistant" as const, ended: false, blocks: [{ kind: "thinking" as const, text: "Earlier reasoning" }, { kind: "text" as const, text: "Earlier output" }] }];
    const running: RunningTool[] = [{ call_id: "before-tool", name: "read", arguments: { path: "before" }, output: "Earlier result" }];
    observeTimelineOrder(order, start);
    observeLiveOrder(order, { event: "stream_delta", message_id: "before", block: 0, kind: "thinking", text: "Earlier reasoning" });
    observeLiveOrder(order, { event: "stream_delta", message_id: "before", block: 1, kind: "text", text: "Earlier output" });
    observeLiveOrder(order, { event: "tool_started", tool: running[0]! });
    observeTimelineOrder(order, { ...steer, entry_id: null });
    expect(order.items.steer).toBeDefined();
    observeTimelineOrder(order, steer);
    drafts.push({ messageId: "after", role: "assistant", ended: false, blocks: [{ kind: "thinking", text: "Later reasoning" }, { kind: "text", text: "Later output" }] });
    running.push({ call_id: "after-tool", name: "read", arguments: { path: "after" }, output: "Later result" });
    observeLiveOrder(order, { event: "stream_delta", message_id: "after", block: 0, kind: "thinking", text: "Later reasoning" });
    observeLiveOrder(order, { event: "tool_started", tool: running[1]! });
    observeLiveOrder(order, { event: "stream_delta", message_id: "after", block: 1, kind: "text", text: "Later output" });
    const rows = conversationRows([start, steer], running, drafts, order);
    expect(rows.map(row => row.id)).toEqual(["start", "activity:draft:before:0", "draft:before:1:0", "activity:tool:before-tool", "steer", "activity:draft:after:0", "draft:after:1:0"]);
    expect(rows[5]).toMatchObject({ kind: "activity", entries: [{ text: "Later reasoning" }, { kind: "tool", block: { call_id: "after-tool" } }] });
    expect(new Set(rows.map(row => row.id)).size).toBe(rows.length);
  });

  test("late native consumption stays between completed and newer streaming responses across persistence", () => {
    const order = newLiveOrder();
    const before = { messageId: "before", role: "assistant" as const, ended: true, blocks: [{ kind: "thinking" as const, text: "Earlier reason" }, { kind: "text" as const, text: "Earlier answer" }] };
    const after = { messageId: "after", role: "assistant" as const, ended: false, blocks: [{ kind: "thinking" as const, text: "Later reason" }, { kind: "text" as const, text: "Later answer" }] };
    for (const [block, value] of before.blocks.entries()) observeLiveOrder(order, { event: "stream_delta", message_id: before.messageId, block, kind: value.kind, text: value.text });
    observeLiveOrder(order, { event: "stream_ended", message_id: before.messageId });
    for (const [block, value] of after.blocks.entries()) observeLiveOrder(order, { event: "stream_delta", message_id: after.messageId, block, kind: value.kind, text: value.text });
    const durableBefore = assistant("native-before", [{ type: "thinking", text: "Earlier reason" }, text("Finalized earlier answer")]);
    const steer = item("steer", { kind: "prompt", text: "Steer", images: [], delivery: "steer", state: "sent", error: null });
    expect(observeTimelineOrder(order, durableBefore, [before, after])).toBe("before");
    observeTimelineOrder(order, steer, [after]);
    const live = conversationRows([durableBefore, steer], [], [after], order);
    expect(live.map(row => row.id)).toEqual(["activity:native-before:0", "native-before:1:0", "steer", "activity:draft:after:0", "draft:after:1:0"]);
    expect(Math.min(...Object.values(order.pending))).toBeGreaterThan(order.items.steer!);
    after.ended = true;
    observeLiveOrder(order, { event: "stream_ended", message_id: "after" });
    const durableAfter = assistant("native-after", [{ type: "thinking", text: "Later reason" }, text("Later answer")]);
    expect(observeTimelineOrder(order, durableAfter, [after])).toBe("after");
    expect(order.pending).toEqual({});
    const persisted = [durableBefore, steer, durableAfter];
    expect(conversationRows(persisted, [], [], order)).toEqual(conversationRows(JSON.parse(JSON.stringify(persisted))));
  });

  test("late tool-only history does not replace a newer completed prose draft", () => {
    const order = newLiveOrder();
    const running: RunningTool = { call_id: "older-tool", name: "read", arguments: { path: "before" }, output: "" };
    observeLiveOrder(order, { event: "tool_started", tool: running });
    observeLiveOrder(order, { event: "tool_ended", call_id: running.call_id, is_error: false });
    observeLiveOrder(order, { event: "stream_delta", message_id: "newer", block: 0, kind: "text", text: "Newer answer" });
    observeLiveOrder(order, { event: "stream_ended", message_id: "newer" });
    const draft: StreamDraft = { messageId: "newer", role: "assistant", ended: true, blocks: [{ kind: "text", text: "Newer answer" }] };
    const call = assistant("old-call", [tool(running.call_id)]);
    expect(observeTimelineOrder(order, call, [draft])).toBeUndefined();
    const steer = item("steer", { kind: "prompt", text: "Next", images: [], delivery: "steer", state: "sent", error: null });
    observeTimelineOrder(order, steer, [draft]);
    expect(conversationRows([call, steer], [], [draft], order).map(row => row.id)).toEqual(["activity:tool:older-tool", "steer", "draft:newer:0:0"]);
    expect(Object.values(order.pending)).toHaveLength(1);
  });

  test("multiple consumed steers keep earlier ended drafts and fresh activity groups in order", () => {
    const order = newLiveOrder();
    const drafts: StreamDraft[] = [];
    const inputs: TimelineItem[] = [];
    for (let index = 0; index < 3; index++) {
      const messageId = `draft-${index}`;
      const draft = { messageId, role: "assistant" as const, ended: true, blocks: [{ kind: "thinking" as const, text: `Reason ${index}` }] };
      drafts.push(draft);
      observeLiveOrder(order, { event: "stream_delta", message_id: messageId, block: 0, kind: "thinking", text: `Reason ${index}` });
      observeLiveOrder(order, { event: "stream_ended", message_id: messageId });
      if (index < 2) {
        const prompt = item(`input-${index}`, { kind: "prompt", text: `Next ${index}`, images: [], delivery: index ? "follow_up" : "steer", state: "sent", error: null });
        inputs.push(prompt);
        observeTimelineOrder(order, prompt, drafts);
        const observed = order.items[prompt.id];
        observeTimelineOrder(order, { ...prompt }, drafts);
        expect(order.items[prompt.id]).toBe(observed);
      }
    }
    expect(conversationRows(inputs, [], drafts, order).map(row => row.id)).toEqual(["activity:draft:draft-0:0", "input-0", "activity:draft:draft-1:0", "input-1", "activity:draft:draft-2:0"]);
    const history = [] as TimelineItem[];
    for (let index = 0; index < drafts.length; index++) {
      const durable = assistant(`native-${index}`, [{ type: "thinking", text: `Reason ${index}` }]);
      expect(observeTimelineOrder(order, durable, drafts.slice(index))).toBe(`draft-${index}`);
      history.push(durable);
      if (index < inputs.length) history.push(inputs[index]!);
    }
    expect(conversationRows(history).map(row => row.id)).toEqual(["activity:native-0:0", "input-0", "activity:native-1:0", "input-1", "activity:native-2:0"]);
  });

  test("groups across tool-only records but splits at user and assistant prose", () => {
    const rows = conversationRows([
      item("user", { kind: "user_message", text: "Start" }),
      assistant("a", [tool("1")]), assistant("b", [tool("2")]),
      assistant("c", [text("Progress"), tool("3"), { type: "thinking", text: "Reason" }, text("Done")]),
      assistant("d", [tool("4")]), item("next", { kind: "user_message", text: "Next" }), assistant("e", [tool("5")]),
    ]);
    expect(rows.map(row => row.kind)).toEqual(["message", "activity", "message", "activity", "message", "activity", "message", "activity"]);
    expect(rows.filter(row => row.kind === "activity").map(row => row.entries.map(entry => entry.kind))).toEqual([["tool", "tool"], ["tool", "detail"], ["tool"], ["tool"]]);
  });

  test("keeps assistant images between prose and tool activity without turning them into Notes", () => {
    const image: AssistantBlock = { type: "image", mime_type: "image/png", data: "aW1hZ2U=" };
    const rows = conversationRows([assistant("a", [text("Before"), image, tool("1"), text("After"), image])]);
    expect(rows.map(row => row.kind)).toEqual(["message", "message", "activity", "message", "message"]);
    expect(rows.filter(row => row.kind === "message").map(row => row.item.body.kind === "assistant" && row.item.body.blocks)).toEqual([
      [text("Before")], [image], [text("After")], [image],
    ]);
    const activity = rows[2]!;
    expect(activity.kind === "activity" && activity.entries.map(entry => entry.kind)).toEqual(["tool"]);
    const imageRow = rows[1]!;
    expect(imageRow.kind === "message" && imageRow.item.body.kind === "assistant" && imageRow.item.body.blocks[0]).toBe(image);
  });

  test("shows image-only assistant messages and assigns model and usage identity only to the final message fragment", () => {
    const image: AssistantBlock = { type: "image", mime_type: "image/png", data: "aW1hZ2U=" };
    for (const blocks of [[image], [text("Caption"), image, tool("1")], [image, text("Caption")]]) {
      const source = item("a", { kind: "assistant", blocks, model: "model", response_id: "resp_1", aborted: false, error: null });
      const messages = conversationRows([source]).filter(row => row.kind === "message");
      expect(messages).toHaveLength(blocks.filter(block => block.type !== "tool_call").length);
      expect(messages.map(row => row.item.body.kind === "assistant" && { model: row.item.body.model, response: row.item.body.response_id })).toEqual([
        ...messages.slice(0, -1).map(() => ({ model: null, response: null })),
        { model: "model", response: "resp_1" },
      ]);
      expect(messages.flatMap(row => row.item.body.kind === "assistant" ? row.item.body.blocks : [])).toEqual(blocks.filter(block => block.type !== "tool_call"));
    }
  });

  test("cached history preserves the ledger join on the last prose fragment and invalidates replaced responses", () => {
    const cache = new RowDerivationCache();
    const source = item("joined", { kind: "assistant", blocks: [text("Before"), tool("joined-tool"), text("After")], model: "model", response_id: "resp_old", aborted: false, error: null });
    const first = conversationRows([source], [], [], undefined, cache);
    expect(conversationRows([source], [], [], undefined, cache)).toEqual(first);
    expect(cache.reused).toBe(1);
    const replacement = { ...source, body: { ...source.body as Extract<TimelineItem["body"], { kind: "assistant" }>, response_id: "resp_new" } };
    const messages = conversationRows([replacement], [], [], undefined, cache).filter(row => row.kind === "message");
    expect(messages.map(row => row.item.body.kind === "assistant" && row.item.body.response_id)).toEqual([null, "resp_new"]);
    expect(cache.derived).toBe(2);
    expect(conversationRows([item("only-tool", { kind: "assistant", blocks: [tool("only-tool")], model: "model", response_id: "resp_tool", aborted: false, error: null })], [], [], undefined, cache).every(row => row.kind === "activity")).toBe(true);
  });

  test("extracts advisory metadata without hiding surrounding prose or interpreting user tags", () => {
    const advisory = '<advisory severity="concern" guidance="Weigh carefully">**Check** the draft.</advisory>';
    const rows = conversationRows([assistant("a", [text(`Before ${advisory} After`)]), item("user", { kind: "user_message", text: advisory })]);
    expect(rows.map(row => row.kind)).toEqual(["message", "activity", "message", "message"]);
    const group = rows[1]!;
    expect(group.kind === "activity" && group.entries[0]).toMatchObject({ kind: "detail", label: "Advisory", severity: "concern", guidance: "Weigh carefully", text: "**Check** the draft." });
    expect(splitAdvisories('<advisory severity="concern">Partial')).toEqual([{ kind: "advisory", text: "Partial", severity: "concern", guidance: undefined }]);
  });

  test("preserves extension, shell and unmatched result order; keeps actionable failures and approvals visible", () => {
    const rows = conversationRows([
      assistant("a", [tool("1")]), item("note", { kind: "marker", text: '<advisory severity="concern">Inspect this</advisory>' }),
      item("shell", { kind: "bash", command: "pwd", output: "/tmp", exit_code: 0 }),
      item("result", { kind: "tool_result", call_id: "missing", tool: "read", text: "failed", is_error: true }),
      item("end", { kind: "turn_ended", end: "completed", error: null, retryable: false }),
      item("approval", { kind: "input", request_id: "request", title: "Approve?", prompt: { kind: "confirm", message: "Run command?" }, state: "live", answer: null }),
      item("failure", { kind: "turn_ended", end: "failed", error: "Broken", retryable: true }),
    ]);
    expect(rows.map(row => row.kind)).toEqual(["activity", "message", "message"]);
    const group = rows[0]!;
    expect(group.kind === "activity" && group.entries.map(entry => entry.id)).toEqual(["tool:1", "note:0", "shell", "result"]);
    expect(rows[1]!.id).toBe("approval");
    expect(rows[2]!.id).toBe("failure");
  });

  test("shows one interruption for late aborted history while retaining partial prose", () => {
    const end = { ...item("end", { kind: "turn_ended", end: "interrupted", error: null, retryable: false }), turn_id: "turn" };
    const body: Extract<TimelineItem["body"], { kind: "assistant" }> = { kind: "assistant", blocks: [text("Partial answer")], model: "model", aborted: true, error: "Interrupted by user" };
    const aborted = item("aborted", body);
    for (const records of [[aborted, end], [end, aborted]]) {
      const rows = conversationRows(records);
      expect(rows.filter(row => row.kind === "message").map(row => row.item.body)).toEqual(records[0] === end
        ? [end.body, { ...body, response_id: null, aborted: false, error: null }]
        : [{ ...body, response_id: null, aborted: false, error: null }, end.body]);
    }
    const failure = item("failure", { ...body, blocks: [], error: "Provider connection lost" });
    expect(conversationRows([failure, end]).filter(row => row.kind === "message").map(row => row.item.body)).toEqual([end.body]);
  });

  test("keeps interruption visible without a turn-end and never merges separate turns", () => {
    const aborted = item("aborted", { kind: "assistant", blocks: [], model: null, aborted: true, error: "Interrupted by user" });
    const end = item("end", { kind: "turn_ended", end: "interrupted", error: null, retryable: false });
    expect(conversationRows([aborted])[0]).toMatchObject({ kind: "message", item: { body: { aborted: true, error: null } } });
    expect(conversationRows([end, item("user", { kind: "user_message", text: "Continue" }), aborted]).at(-1)).toMatchObject({ item: { body: { aborted: true } } });
    expect(conversationRows([{ ...end, turn_id: "first" }, { ...aborted, turn_id: "second" }]).at(-1)).toMatchObject({ item: { body: { aborted: true } } });
  });

  test("failed attempts remain diagnostic-only through retries and successful completion", () => {
    const diagnostic = "Codex error event: upstream error 503; retry-after-ms=29974 (code=overloaded_error)";
    const attempt = { ...item("attempt", { kind: "assistant", blocks: [text("Partial answer")], model: "model", aborted: false, error: diagnostic }), turn_id: "turn" };
    const nextAttempt = { ...attempt, id: "retry", body: { ...attempt.body as Extract<TimelineItem["body"], { kind: "assistant" }>, blocks: [] } };
    const recovered = { ...assistant("recovered", [text("Finished answer")]), turn_id: "turn" };
    const end = { ...item("completed", { kind: "turn_ended", end: "completed", error: null, retryable: false }), turn_id: "turn" };
    const cache = new RowDerivationCache();
    const stored = JSON.stringify(attempt);
    for (const records of [[attempt], [attempt, nextAttempt], [attempt, nextAttempt, recovered], [attempt, nextAttempt, recovered, end]]) {
      const rows = conversationRows(records, [], [], undefined, cache);
      expect(rows.filter(row => row.kind === "message" && "error" in row.item.body && row.item.body.error)).toEqual([]);
      expect(rows.some(row => row.kind === "message" && row.item.body.kind === "assistant" && row.item.body.blocks.some(block => block.type === "text" && block.text === "Partial answer"))).toBe(true);
      expect(rows).toEqual(conversationRows(JSON.parse(JSON.stringify(records)), [], [], undefined, new RowDerivationCache()));
    }
    expect(JSON.stringify(attempt)).toBe(stored);
  });

  test("final failure owns the only error despite different attempt diagnostics and arrival order", () => {
    const attempt = item("attempt", { kind: "assistant", blocks: [text("Partial answer"), { type: "thinking", text: "Partial reasoning" }, tool("partial-tool")], model: "model", aborted: false, error: "Temporary overload" });
    for (const retryable of [true, false]) {
      const end = item("end", { kind: "turn_ended", end: "failed", error: "Recovery failed", retryable });
      const cache = new RowDerivationCache();
      for (const records of [[attempt], [attempt, end], [end], [end, attempt], [attempt]]) {
        const rows = conversationRows(records, [], [], undefined, cache);
        const errors = rows.filter(row => row.kind === "message" && "error" in row.item.body && row.item.body.error);
        expect(errors.map(row => row.kind === "message" && row.item.body)).toEqual(records.includes(end) ? [end.body] : []);
        if (records.includes(attempt)) {
          expect(rows.some(row => row.kind === "message" && row.item.body.kind === "assistant" && row.item.body.blocks.some(block => block.type === "text" && block.text === "Partial answer"))).toBe(true);
          const entries = rows.flatMap(row => row.kind === "activity" ? row.entries : []);
          expect(entries.some(entry => entry.kind === "detail" && entry.text === "Partial reasoning")).toBe(true);
          expect(entries.some(entry => entry.kind === "tool" && entry.block.call_id === "partial-tool")).toBe(true);
        }
        expect(rows).toEqual(conversationRows(records, [], [], undefined, new RowDerivationCache()));
      }
    }
  });

  test("separate terminal failures remain visible across turns and bindings", () => {
    const first = { ...item("first", { kind: "turn_ended", end: "failed", error: "Provider unavailable", retryable: true }), turn_id: "first-turn" };
    const second = { ...first, id: "second", turn_id: "second-turn" };
    const other = { ...first, id: "other", binding_id: "other-binding" };
    expect(conversationRows([first, second, other]).filter(row => row.kind === "message").map(row => row.item.id)).toEqual(["first", "second", "other"]);
  });

  test("a real interrupted-turn diagnostic is presented once with retryability intact", () => {
    const history = { ...item("interrupted-failure-history", { kind: "assistant", blocks: [text("Interrupted partial reply")], model: null, aborted: true, error: "Provider connection lost" }), turn_id: "interrupted-failure-turn" };
    const end = { ...item("interrupted-failure-end", { kind: "turn_ended", end: "interrupted", error: "Provider connection lost", retryable: true }), turn_id: "interrupted-failure-turn" };
    for (const records of [[history, end], [end, history]]) {
      const errors = conversationRows(records).filter(row => row.kind === "message" && "error" in row.item.body && row.item.body.error);
      expect(errors).toHaveLength(1);
      expect(errors[0]).toMatchObject({ item: { body: { error: "Provider connection lost", retryable: true } } });
    }
  });

  test("merges live tools and thinking into trailing group without duplicating durable calls", () => {
    const live: RunningTool = { call_id: "live", name: "bash", arguments: { command: "pwd" }, intent: null, output: "running" };
    const rows = conversationRows([assistant("a", [tool("1")])], [live, { ...live, call_id: "1" }], [{ messageId: "draft", role: "assistant", ended: false, blocks: [{ kind: "thinking", text: "Reasoning" }, { kind: "text", text: "Result" }] }]);
    expect(rows.map(row => row.kind)).toEqual(["activity", "draft"]);
    const group = rows[0]!;
    expect(group.kind === "activity" && group.entries.map(entry => entry.id)).toEqual(["tool:1", "tool:live", "draft:draft:0"]);
    expect(conversationRows([assistant("a", [tool("live")])])[0]!.id).toBe("activity:tool:live");
  });
  test("live prose before a tool creates a new drawer and later prose stays after it", () => {
    const order = newLiveOrder();
    const live: RunningTool = { call_id: "live", name: "read", arguments: {}, output: "" };
    observeLiveOrder(order, { event: "stream_delta", message_id: "draft", block: 0, kind: "text", text: "Before" });
    observeLiveOrder(order, { event: "tool_started", tool: live });
    observeLiveOrder(order, { event: "stream_delta", message_id: "draft", block: 1, kind: "text", text: "After" });
    // More output for the first block must not move it past the tool.
    observeLiveOrder(order, { event: "stream_delta", message_id: "draft", block: 0, kind: "text", text: " continued" });
    observeLiveOrder(order, { event: "tool_started", tool: live });
    const rows = conversationRows([assistant("old", [tool("old")])], [live], [{ messageId: "draft", role: "assistant", ended: false, blocks: [{ kind: "text", text: "Before continued" }, { kind: "text", text: "After" }] }], order);
    expect(rows.map(row => row.kind)).toEqual(["activity", "draft", "activity", "draft"]);
    const group = rows[2]!;
    expect(group.kind === "activity" && group.entries.map(entry => entry.id)).toEqual(["tool:live"]);
    expect(rows[1]!.kind === "draft" && rows[1]!.draft.blocks[0]?.text).toBe("Before continued");
  });
  test("agent messages show prose and parent labels once with matched native receipts", () => {
    const call: AssistantBlock = { type: "tool_call", name: "write", call_id: "send", arguments: { i: "Answering parent", path: "agent://Main", content: "**Remaining work**\n\n- Native pairing" }, result: null };
    const source = { ...assistant("a", [text("Before"), call]), conversationContext: { agentId: "Child", parentId: "Main" } };
    const receipt = item("receipt", { kind: "tool_result", call_id: "send", tool: "write", text: "Delivered to Main.", is_error: false });
    const rows = conversationRows([source, receipt]);
    expect(rows).toHaveLength(2);
    expect(rows[1]).toMatchObject({ id: "tool:send", kind: "message", annotation: { kind: "communication", label: "Message to parent · Main", receipt: "delivered" }, item: { body: { blocks: [text("**Remaining work**\n\n- Native pairing")], model: null } } });
    expect(rows.filter(row => row.kind === "activity")).toEqual([]);
    expect(source.body).toMatchObject({ blocks: [text("Before"), { result: null }] });
  });

  test("communication annotations never take the request's model", () => {
    const call: AssistantBlock = { type: "tool_call", name: "write", call_id: "send", arguments: { path: "agent://Reviewer", content: "Check this" }, result: { text: "Delivered to Reviewer.", is_error: false } };
    const rows = conversationRows([item("a", { kind: "assistant", blocks: [text("Answer"), call], model: "model", aborted: false, error: null })]);
    expect(rows[0]).toMatchObject({ item: { body: { model: "model" } } });
    expect(rows[1]).toMatchObject({ annotation: { label: "Message to Reviewer" }, item: { body: { model: null } } });
    expect(conversationRows([assistant("only", [call])])[0]).toMatchObject({ item: { body: { model: null } } });
  });

  test("live communication uses stable call keys and only observed receipts", () => {
    const live: RunningTool = { call_id: "send", name: "write", arguments: { path: "agent://Main", content: "Hello" }, output: "Delivered to Main." };
    expect(conversationRows([], [live])[0]).toMatchObject({ id: "tool:send", annotation: { receipt: "sending", label: "Message to Main" } });
    const result = item("r", { kind: "tool_result", call_id: "send", tool: "write", text: "Delivered to Main.", is_error: false });
    expect(conversationRows([result], [live])).toHaveLength(1);
    expect(conversationRows([result], [live])[0]).toMatchObject({ id: "tool:send", annotation: { receipt: "delivered" } });
    const block: AssistantBlock = { type: "tool_call", ...live, arguments: live.arguments as Extract<AssistantBlock, { type: "tool_call" }>["arguments"], result: null };
    expect(conversationRows([assistant("a", [block])])[0]).toMatchObject({ id: "tool:send", annotation: { receipt: "unknown" } });
    expect(conversationRows([assistant("a", [block])], [live])).toHaveLength(1);
  });

  test("failed, queued, unknown and partial receipts never claim delivery", () => {
    const make = (path: string, result: { text: string; is_error: boolean }) => conversationRows([assistant("a", [{ type: "tool_call", name: "write", call_id: "send", arguments: { path, content: "Hello" }, result }])])[0];
    expect(make("agent://Main", { text: "Delivered to Main.", is_error: true })).toMatchObject({ annotation: { receipt: "failed", detail: "Delivered to Main." } });
    expect(make("agent://Main", { text: "Failed: Main is not running.", is_error: false })).toMatchObject({ annotation: { receipt: "failed" } });
    expect(make("agent://self", { text: "Cannot send a message to yourself.", is_error: false })).toMatchObject({ annotation: { kind: "communication", receipt: "failed" } });
    expect(make("agent://Main", { text: "Queued for Main (was parked; revived).", is_error: false })).toMatchObject({ annotation: { receipt: "queued" } });
    expect(make("agent://Main", { text: "Successfully wrote 5 bytes", is_error: false })).toMatchObject({ annotation: { receipt: "unknown" } });
    expect(make("agent://all", { text: "Broadcast delivered to 1 of 2 peer(s).\n- Main: injected\n- Peer: failed — not running", is_error: false })).toMatchObject({ annotation: { label: "Message to all agents", receipt: "partial" } });
    expect(make("agent://all", { text: "No live peers to broadcast to.", is_error: false })).toMatchObject({ annotation: { receipt: "failed" } });
    const failedCall: AssistantBlock = { type: "tool_call", name: "write", call_id: "conflict", arguments: { path: "agent://Main", content: "Report" }, result: { text: "Transport failed", is_error: true } };
    expect(conversationRows([assistant("a", [failedCall]), item("r", { kind: "tool_result", call_id: "conflict", tool: "write", text: "Delivered to Main.", is_error: false })])[0]).toMatchObject({ annotation: { receipt: "failed", detail: "Transport failed" } });
  });

  test("normal writes and partial arguments stay tools; explicit notebook writes become notes", () => {
    for (const args of [{ path: "notes.md", content: "I think" }, { path: "agent://Main/result", content: "Hello" }, { path: "agent://Main:1-5", content: "Hello" }, { path: "agent://Main", content: " " }, { "Partial arguments": 'write({"path":"agent://Main","content":"clipped' }]) {
      expect(conversationRows([assistant("a", [{ type: "tool_call", name: "write", call_id: "c", arguments: args, result: null }])])[0]?.kind).toBe("activity");
    }
    const note: AssistantBlock = { type: "tool_call", name: "context_notes", call_id: "note", arguments: { text: "**Working state**" }, result: { text: "Context notes saved.", is_error: false } };
    expect(conversationRows([assistant("a", [note])])[0]).toMatchObject({ annotation: { kind: "note", label: "Internal note", receipt: "saved" }, item: { body: { blocks: [text("**Working state**")] } } });
    expect(conversationRows([assistant("a", [{ ...note, arguments: {} }])])[0]?.kind).toBe("activity");
    expect(conversationRows([assistant("a", [{ ...note, arguments: { text: "" } }])])[0]?.kind).toBe("activity");
  });

  test("native parent steer and custom incoming envelopes become Markdown messages", () => {
    const parent = '[Wait interrupted by message]\n<irc from="parent" agent="Main">\n**Do this**\n\n```ts\nconst x = 1;\n```\n</irc>';
    const incoming = '<irc>\nIncoming IRC message from agent `Main`:\n\n**Follow up**\n\nSent while waiting/working. Active interruptible wait stopped early for immediate reading.\n\nIf response expected, reply via `write` (`path: "agent://Main"`, `content: "…"`); may finish current step first. No one replies on your behalf.\n</irc>';
    const rows = conversationRows([item("p", { kind: "user_message", text: parent }), { ...item("i", { kind: "marker", text: incoming }), conversationContext: { parentId: "Main" } }]);
    expect(rows).toHaveLength(2);
    expect(rows[0]).toMatchObject({ annotation: { label: "Message from parent · Main", receipt: "delivered" }, item: { body: { kind: "assistant", blocks: [text("**Do this**\n\n```ts\nconst x = 1;\n```")] } } });
    expect(rows[1]).toMatchObject({ annotation: { label: "Message from parent · Main" }, item: { body: { blocks: [text("**Follow up**")] } } });
    expect(conversationRows([item("clipped", { kind: "user_message", text: parent.slice(0, -6) })])[0]).not.toHaveProperty("annotation");
    expect(conversationRows([item("human", { kind: "user_message", text: 'Example <irc from="parent" agent="Main">hello</irc>' })])[0]).not.toHaveProperty("annotation");
  });

  test("root display-only agent traffic relays expose both endpoints without inventing receipt", () => {
    const rows = conversationRows([item("relay", { kind: "marker", text: '[IRC `Worker` → `Reviewer`]\n\n**Check this**' })]);
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({ kind: "message", annotation: { kind: "communication", label: "Worker → Reviewer" }, item: { body: { blocks: [text("**Check this**")] } } });
    expect(rows[0]?.kind === "message" && rows[0].annotation).not.toHaveProperty("receipt");
  });
});
