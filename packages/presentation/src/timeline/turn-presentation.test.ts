import { expect, test } from "bun:test";
import type { AssistantBlock, SubagentInfo, TaskSnapshotChange } from "@melonsmasher/noli-contracts";
import type { ConversationItem } from "./communication";
import { conversationRows, deriveDurableConversation, type ActivityEntry } from "./activity";
import { groupCommunicationRows, type GroupedConversationRow } from "./communication-groups";
import { boundActivityRows } from "./timeline-rows";
import { applyProjectedLive, deriveHistoricalProjection, inlineSubagentRows, subagentCards, type SubagentCard } from "./subagent-rows";
import type { ForgeChange } from "../forge/forge-change";
import { deriveTurnPresentation, foldCause, foldLabel, longPrompt, turnFiles, TurnPresentationProjector, TURN_DIFF_LIMITS, type TurnFold, type TurnPresentation } from "./turn-presentation";
const item = (id: string, body: ConversationItem["body"], ms = 0): ConversationItem => ({ id, body, binding_id: "b", turn_id: "t", created_ms: ms, entry_id: id, on_path: true });
const prose = (text: string): ConversationItem["body"] => ({ kind: "assistant", blocks: [{ type: "text", text }], model: null, aborted: false, error: null });
const blocks = (...content: AssistantBlock[]): ConversationItem["body"] => ({ kind: "assistant", blocks: content, model: null, aborted: false, error: null });
const call = (id: string, name: string, args: Record<string, unknown>, text: string, isError = false): AssistantBlock => ({ type: "tool_call", call_id: id, name, arguments: args, result: { text, is_error: isError } });
const ended = (id: string, ms = 0, end: "completed" | "failed" = "completed") => item(id, { kind: "turn_ended", end, error: end === "failed" ? "Provider failed" : null, retryable: false }, ms);
const ask = (id: string, state: "live" | "answered", kind: "confirm" | "approval" = "confirm") => item(id, { kind: "input", request_id: id, title: `Question ${id}`, prompt: kind === "confirm" ? { kind, message: "Proceed?" } : { kind, detail: "Run rm", tool: "bash" }, state, answer: state === "answered" ? "Yes" : null });
function edit(path: string, before: string, after: string, id = path): ActivityEntry {
  return { id, kind: "tool", running: null, block: { type: "tool_call", call_id: id, name: "edit", intent: "Editing file", arguments: { path, old_string: before, new_string: after }, result: { text: "Applied", is_error: false } } };
}
const drain = <T>(work: Generator<void, T>): T => { let step = work.next(); while (!step.done) step = work.next(); return step.value; };
/** The folds in a stable order (by id): a presentation's maps carry no order. */
const list = (value: TurnPresentation) => [...value.folds.values()].sort((a, b) => a.id.localeCompare(b.id));
const fileList = (value: Pick<TurnPresentation, "files">) => [...value.files].sort(([a], [b]) => a.localeCompare(b));
/** A finished pass with its folds as a list. */
const listed = (work: Generator<void, TurnPresentation>) => { const value = drain(work); return { ...value, folds: list(value) }; };
function present(items: ConversationItem[]) {
  const rows = conversationRows(items);
  return { rows, ...listed(deriveTurnPresentation(rows, items)) };
}
/** Row ids a reader sees with every fold closed: the fold's own anchor shows only its disclosure. */
function shown(rows: GroupedConversationRow[], value: TurnPresentation | { folds: TurnFold[] }): string[] {
  const hidden = new Set([...value.folds.values()].flatMap(fold => [...fold.rows]));
  return rows.filter(row => !hidden.has(row.id)).map(row => row.id);
}
/** What a reader sees with every fold closed: a fold as its summary, a message as its text (the user's after `> `), any other row as its id. */
function reading(value: { rows: GroupedConversationRow[]; folds: TurnFold[] }): string[] {
  const anchors = new Map(value.folds.map(fold => [fold.anchor, fold] as const));
  const hidden = new Set(value.folds.flatMap(fold => [...fold.rows]));
  return value.rows.flatMap(row => {
    const fold = anchors.get(row.id);
    if (fold) return [[foldLabel(fold), foldCause(fold)].filter(Boolean).join(" · ")];
    if (hidden.has(row.id)) return [];
    if (row.kind !== "message") return [row.id];
    const body = row.item.body;
    if (body.kind === "user_message" || body.kind === "prompt") return [`> ${body.text}`];
    const text = body.kind === "assistant" ? body.blocks.map(block => block.type === "text" ? block.text : "").join("") : "";
    return [text || row.id];
  });
}
const s = 1000;
const said = (id: string, text: string, ms: number) => item(id, { kind: "user_message", text }, ms);
/** A message sent from Noli; `taken` once the agent has it (its native entry), else still queued. */
const sent = (id: string, text: string, delivery: "prompt" | "steer" | "follow_up", ms: number, taken = true): ConversationItem =>
  ({ ...item(id, { kind: "prompt", text, delivery, images: [], state: "sent", error: null }, ms), entry_id: taken ? `native-${id}` : null });
const read = (id: string) => call(id, "read", { path: `${id}.ts` }, "contents");
const failing = (id: string, ms: number) => item(id, { kind: "assistant", blocks: [{ type: "text", text: "Partial" }], model: null, aborted: false, error: "overloaded_error: Overloaded" }, ms);
const cutOff = (id: string, ms: number) => item(id, { kind: "assistant", blocks: [{ type: "text", text: "Half a repl" }], model: null, aborted: true, error: "Interrupted by user" }, ms);
test("completed turn folds intermediate prose but keeps final answer", () => {
  const value = present([item("prompt", { kind: "user_message", text: "Do the work" }), item("progress", prose("Investigating"), 1000), item("final", prose("The answer"), 22000), item("end", { kind: "turn_ended", end: "completed", error: null, retryable: false }, 23000)]);
  expect(value.folds).toHaveLength(1);
  expect(value.folds[0]!.elapsedMs).toBe(23000);
  expect(value.folds[0]!.rows.has("progress:0:0")).toBe(true);
  expect(value.folds[0]!.rows.has("final:0:0")).toBe(false);
});
test("live turns never fold even with multiple assistant messages", () => {
  expect(present([item("a", prose("Progress")), item("b", prose("Still working"))]).folds).toEqual([]);
});
test("a finished agent-heavy turn shows only its final answer; the fold keeps the work in order (#330)", () => {
  const relay = (from: string, text: string) => `<irc>\nIncoming IRC message from agent \`${from}\`:\n\n${text}\n\nIf response expected, reply via \`write\` (\`path: "agent://${from}"\`, \`content: "…"\`); may finish current step first. No one replies on your behalf.\n</irc>`;
  const items = [
    item("prompt", { kind: "user_message", text: "Ship it" }),
    item("plan", blocks({ type: "thinking", text: "Planning" }, { type: "text", text: "Looking around first." }, call("read-1", "read", { path: "a.ts" }, "ok")), 1000),
    item("broken", blocks(call("read-2", "read", { path: "missing.ts" }, "ENOENT", true)), 2000),
    item("advice", { kind: "marker", text: '<advisory severity="warning">Check the tests</advisory>' }, 3000),
    item("send-ok", blocks(call("send-ok", "write", { path: "agent://Child", content: "Investigate" }, "Delivered to Child.")), 4000),
    item("send-queued", blocks(call("send-queued", "write", { path: "agent://Parked", content: "Wake up" }, "Queued for Parked (was parked; revived).")), 5000),
    item("send-failed", blocks(call("send-failed", "write", { path: "agent://Gone", content: "Hello" }, "Failed: Gone is not running.")), 6000),
    item("reply", { kind: "user_message", text: relay("Child", "Found it") }, 7000),
    item("note", blocks(call("note", "context_notes", { text: "Working state" }, "Context notes saved.")), 8000),
    item("compact", { kind: "compaction", summary: "Earlier work", tokens_before: 1000 }, 9000),
    ask("answered", "answered"),
    item("final", blocks({ type: "thinking", text: "Wrap up" }, { type: "text", text: "Shipped." }), 11000),
    ended("end", 12000),
  ];
  const rows = groupCommunicationRows(conversationRows(items));
  const done: SubagentInfo = { id: "child", agent: "Child", parent_id: "main", kind: "sub", state: "idle", status: "completed", tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, created_at: 4 };
  rows.splice(rows.findIndex(row => row.id === "exchange:tool:send-ok") + 1, 0, { id: "subagent:child", kind: "subagents", agents: [done], createdMs: 4500 });
  const value = listed(deriveTurnPresentation(rows, items));
  // An answered question stays visible, as in T3 (MessagesTimeline.logic.ts:1152).
  expect(shown(rows, value)).toEqual(["prompt", "answered", "final:1:0"]);
  expect(value.folds).toHaveLength(1);
  const fold = value.folds[0]!;
  // Thinking, tools (the failed one too), prose, advisories, coordination, receipts, the card and the compaction, in order.
  expect(rows.filter(row => fold.rows.has(row.id)).map(row => row.id)).toEqual(rows.map(row => row.id).filter(id => id !== "prompt" && id !== "answered" && id !== "final:1:0"));
  expect(fold.anchor).toBe(rows[1]!.id);
  // T3's label has no counts: failures stay visible where they matter, in failed turns and failed trailing work.
  expect(foldLabel(fold)).toBe("Worked for 12s");
});
test("a model change between turns stays a visible divider: a fold that would hide only dividers isn't created (noli#338)", () => {
  const value = present([
    item("model-start", { kind: "marker", text: "Model: provider/first" }, 0),
    item("p1", { kind: "user_message", text: "One" }, 1), item("a1", prose("Done one"), 2), ended("e1", 3),
    item("model", { kind: "marker", text: "Model: provider/second" }, 4),
    item("p2", { kind: "user_message", text: "Two" }, 5), item("a2", prose("Done two"), 6), ended("e2", 7),
  ]);
  expect(shown(value.rows, value)).toEqual(["model-start", "p1", "a1:0:0", "model", "p2", "a2:0:0"]);
});
test("the final answer keeps every text fragment of its item; its thinking and every advisory fold", () => {
  const value = present([item("prompt", { kind: "user_message", text: "Task" }), item("work", prose("Working")), item("advice", { kind: "marker", text: '<advisory severity="warning">Check the tests</advisory>' }), item("final", blocks({ type: "thinking", text: "Hmm" }, { type: "text", text: 'Part one <advisory severity="info">Heads up</advisory> Part two' })), ended("end")]);
  // The marker's advisory and the final item's thinking share one work-log row.
  expect(value.rows.map(row => row.id)).toEqual(["prompt", "work:0:0", "activity:advice:0", "final:1:0", "activity:final:1:1", "final:1:2"]);
  expect(shown(value.rows, value)).toEqual(["prompt", "final:1:0", "final:1:2"]);
});
test("a failed turn never folds, with or without an answer or a retry, as T3 leaves failed runs open", () => {
  const prompt = item("prompt", { kind: "user_message", text: "Task" });
  const noAnswer = present([prompt, item("work", blocks(call("read", "read", { path: "a" }, "ok"))), ended("end", 0, "failed")]);
  expect(noAnswer.folds).toEqual([]);
  expect(shown(noAnswer.rows, noAnswer)).toContain("end");
  expect(present([prompt, item("progress", prose("Working")), item("final", prose("Answer")), ended("end", 0, "failed")]).folds).toEqual([]);
  expect(present([prompt, item("attempt", { ...prose("Replaced"), aborted: true } as ConversationItem["body"]), item("retry", prose("Retrying")), ended("end", 0, "failed")]).folds).toEqual([]);
});
test("questions and approvals stay visible, answered ones too (T3 MessagesTimeline.logic.ts:1152); a confirmed forge change folds", () => {
  const forge = (id: string, outcome: ForgeChange["outcome"]): GroupedConversationRow => ({ id: `activity:${id}`, kind: "activity", entries: [{ id, kind: "item", label: "Merge MR !15", item: items.find(entry => entry.id === id)!, change: { outcome } as ForgeChange }] });
  const items = [item("prompt", { kind: "user_message", text: "Task" }), ask("open", "live"), ask("permission", "live", "approval"), ask("done", "answered"), ask("forge-open", "answered"), ask("forge-done", "answered"), item("progress", prose("Working")), item("final", prose("Answer")), ended("end")];
  const rows: GroupedConversationRow[] = conversationRows(items).map(row => row.id === "forge-open" ? forge("forge-open", "awaiting") : row.id === "forge-done" ? forge("forge-done", "confirmed") : row);
  const value = drain(deriveTurnPresentation(rows, items));
  expect(shown(rows, value)).toEqual(["prompt", "open", "permission", "done", "activity:forge-open", "final:0:0"]);
});
const child = (id: string, live: boolean, createdAt = 1, progress = 0): SubagentInfo => ({ id, agent: id, kind: "sub", state: live ? "running" : "idle", status: live ? "running" : "completed", tokens: progress, cost: 0, tool_count: progress, duration_ms: progress * 1000, created_at: createdAt, ...(progress ? { current_tool: `read-${progress}` } : {}) });
/**
 * What the desktop projects (ThreadView): the historical projection's rows, and the cards from the same roster
 * and notifications. The desktop's transcript is a new array on each change, which the row derivation's caches rely on.
 */
function desktop(items: ConversationItem[], agents: SubagentInfo[], notifications: NonNullable<Parameters<typeof subagentCards>[2]> = []) {
  const source = [...items];
  const plan = drain(deriveHistoricalProjection(drain(deriveDurableConversation(source)), source, {}, false, agents, null, notifications));
  return { rows: applyProjectedLive(plan, [], []), cards: subagentCards(agents, null, notifications) };
}
/** The rows with every index the projector reads recorded. */
function counted(rows: GroupedConversationRow[]) {
  const reads: number[] = [];
  return { reads, rows: new Proxy(rows, { get(target, property, receiver) { if (typeof property === "string" && /^\d+$/.test(property)) reads.push(Number(property)); return Reflect.get(target, property, receiver); } }) };
}
test("a sub-agent card stays out of the fold while its child works, and the projector notices it ending without a new record", () => {
  const items = [item("prompt", { kind: "user_message", text: "Task" }), item("spawn", blocks(call("spawn", "task", { agent: "Child" }, "Started")), 1000), item("final", prose("Started a child"), 2000), ended("end", 3000)];
  const projector = new TurnPresentationProjector();
  for (const live of [true, false, true]) {
    const { rows, cards } = desktop(items, [child("Child", live, 1500)]);
    const projected = listed(projector.project(rows, items, "thread", cards));
    expect(shown(rows, projected).includes("subagent:Child")).toBe(live);
    expect(projected.folds).toEqual(listed(deriveTurnPresentation(rows, items)).folds);
  }
});

test("an idle or unknown child that streams stays outside a completed turn's fold", () => {
  const items = [item("prompt", { kind: "user_message", text: "Task" }), item("spawn", blocks(call("spawn", "task", { agent: "Child" }, "Started")), 1000), item("final", prose("Started a child"), 2000), ended("end", 3000)];
  for (const state of ["idle", "unknown"] as const) {
    const projector = new TurnPresentationProjector();
    for (const streaming of [true, false, true]) {
      const agent = { ...child("Child", false, 1500), status: "unknown", state, streaming };
      const { rows, cards } = desktop(items, [agent]);
      const projected = listed(projector.project(rows, items, "thread", cards));
      expect(shown(rows, projected).includes("subagent:Child")).toBe(streaming);
      expect(projected.folds).toEqual(listed(deriveTurnPresentation(rows, items)).folds);
    }
  }
});
test("a card that arrives later with unchanged records joins its turn's fold once its child ends", () => {
  const items = [item("prompt", { kind: "user_message", text: "Task" }), item("spawn", blocks(call("spawn", "task", { agent: "Child" }, "Started")), 1000), item("final", prose("Started a child"), 2000), ended("end", 3000)];
  const projector = new TurnPresentationProjector();
  const bare = desktop(items, []);
  expect(listed(projector.project(bare.rows, items, "thread", bare.cards)).folds).toEqual(listed(deriveTurnPresentation(bare.rows, items)).folds);
  for (const live of [true, false]) {
    // Restored or refreshed sub-agent metadata inserts the card; no record changes.
    const { rows, cards } = desktop(items, [child("Child", live, 1500)]);
    const projected = listed(projector.project(rows, items, "thread", cards));
    expect(projected.folds).toEqual(listed(deriveTurnPresentation(rows, items)).folds);
    expect(shown(rows, projected).includes("subagent:Child")).toBe(live);
  }
});
test("a card launched after the answer item follows all of it, and fragment membership never depends on adjacency", () => {
  const items = [item("prompt", { kind: "user_message", text: "Task" }), item("work", blocks(call("read", "read", { path: "a" }, "ok")), 1000),
    item("final", blocks({ type: "text", text: 'Part one <advisory severity="info">Notice</advisory> Part two' }), 3000), ended("end", 4000)];
  // The advisory's part entry has its item's time, so a child started after the answer item follows the whole answer.
  const rows = inlineSubagentRows(groupCommunicationRows(conversationRows(items)), items, [child("Child", false, 3500)], null);
  expect(rows.map(row => row.id)).toEqual(["prompt", "activity:tool:read", "final:0:0", "activity:final:0:1", "final:0:2", "subagent:Child"]);
  expect(shown(rows, drain(deriveTurnPresentation(rows, items)))).toEqual(["prompt", "final:0:0", "final:0:2"]);
  // Any row between the fragments still leaves both in the answer: membership comes from the item, not adjacency.
  const split = [...rows.slice(0, 3), rows[5]!, ...rows.slice(3, 5)];
  expect(shown(split, drain(deriveTurnPresentation(split, items)))).toEqual(["prompt", "final:0:0", "final:0:2"]);
});
test("work after the final answer folds once settled; failed or unfinished trailing work stays visible, as in T3", () => {
  const base = [item("prompt", { kind: "user_message", text: "Task" }), item("progress", prose("Working")), item("final", prose("Answer"))];
  const settled = present([...base, item("after", blocks(call("after", "read", { path: "a" }, "ok"))), item("sent", blocks(call("sent", "write", { path: "agent://Child", content: "Done" }, "Delivered to Child."))), ended("end")]);
  expect(shown(settled.rows, settled)).toEqual(["prompt", "final:0:0"]);
  const failed = present([...base, item("after", blocks(call("after", "read", { path: "a" }, "ENOENT", true))), ended("end")]);
  expect(shown(failed.rows, failed)).toEqual(["prompt", "final:0:0", "activity:tool:after"]);
  const receipt = present([...base, item("after", blocks(call("after", "write", { path: "agent://Gone", content: "Bye" }, "Failed: Gone is not running."))), ended("end")]);
  expect(shown(receipt.rows, receipt)).toEqual(["prompt", "final:0:0", "tool:after"]);
});
test("delivered files and observed task changes stay visible while failed work folds; a compaction alone is no fold", () => {
  const items = [item("prompt", { kind: "user_message", text: "Task" }), item("broken", blocks(call("broken", "read", { path: "a" }, "ENOENT", true))), item("file", { kind: "attachment", attachment_id: "a", caption: null, name: "report.pdf", size: 1 }),
    item("task", { kind: "task_snapshot", change: {} as TaskSnapshotChange }), item("progress", prose("Working")), item("final", prose("Here it is")), ended("end")];
  const attached = present(items);
  expect(shown(attached.rows, attached)).toEqual(["prompt", "file", "task", "final:0:0"]);
  expect(present([item("prompt", { kind: "user_message", text: "Task" }), item("compact", { kind: "compaction", summary: "", tokens_before: 1 }), item("final", prose("Answer")), ended("end")]).folds).toEqual([]);
});
test("single, multiple, empty and cancelled turn edits", () => {
  expect(turnFiles([]).files).toEqual([]);
  expect(turnFiles([edit("a.ts", "a", "b")]).files[0]).toMatchObject({ path: "a.ts", additions: 1, removals: 1 });
  expect(turnFiles([edit("a.ts", "a", "b"), edit("b.ts", "x", "y")]).files).toHaveLength(2);
  expect(turnFiles([edit("a.ts", "a", "b", "1"), edit("a.ts", "b", "a", "2")]).files).toEqual([]);
});
test("failed edits cannot appear as changed files", () => {
  const entry = edit("a.ts", "a", "b"); if (entry.kind === "tool") entry.block.result!.is_error = true;
  expect(turnFiles([entry]).files).toEqual([]);
});
test("huge turns bound file count and retained bytes and report partial data", () => {
  const files = turnFiles(Array.from({ length: TURN_DIFF_LIMITS.files + 10 }, (_, index) => edit(`file-${index}`, "a", "b")));
  expect(files.files).toHaveLength(TURN_DIFF_LIMITS.files); expect(files.limited).toBe(true);
  const huge = turnFiles([edit("huge", "x", "x".repeat(TURN_DIFF_LIMITS.bytes))]);
  expect(huge.files).toEqual([]); expect(huge.limited).toBe(true);
});
test("prompt threshold includes long single-line prompts", () => {
  expect(longPrompt("short")).toBe(false); expect(longPrompt("x".repeat(1201))).toBe(true); expect(longPrompt("line\n".repeat(13))).toBe(true);
});
test("a normal turn: its answer stays and the work before it folds behind Worked for…", () => {
  const value = present([said("prompt", "Fix it", 0), item("look", blocks({ type: "text", text: "Looking." }, read("r1")), 1 * s), item("answer", prose("Fixed."), 4 * s), ended("end", 5 * s)]);
  expect(reading(value)).toEqual(["> Fix it", "Worked for 5.0s", "Fixed."]);
  expect(value.folds).toEqual([{ id: "b:t:prompt:0", kind: "worked", startedMs: 0, elapsedMs: 5000, anchor: "look:0:0", rows: new Set(["look:0:0", "activity:tool:r1"]) }]);
  // T3's terminal assistant message: the answer's last row, one per finished turn.
  expect([...value.terminal]).toEqual(["answer:0:0"]);
});
// T3 folds the work after a steer under the steer as "Continued for…" (apps/web/src/components/chat/MessagesTimeline.logic.ts:1206-1222).
test("steers taken mid-run each end a turn: every reply stays visible, and the work after a steer folds as Continued for… (#337)", () => {
  const change = edit("parser.test.ts", "", "test('parses');");
  if (change.kind !== "tool") throw new Error("Expected edit fixture");
  const value = present([
    said("prompt", "Fix the parser", 0),
    item("look", blocks({ type: "text", text: "Looking." }, read("r1")), 1 * s),
    item("found", prose("Found it in parser.ts."), 5 * s),
    said("steer-1", "Also add a test", 6 * s),
    item("test", blocks(change.block), 8 * s),
    item("added", prose("Added the test."), 10 * s),
    sent("steer-2", "Run the suite too", "steer", 11 * s),
    item("run", blocks(read("r3")), 12 * s),
    item("green", prose("All green."), 20 * s),
    ended("end", 21 * s),
  ]);
  expect(reading(value)).toEqual([
    "> Fix the parser", "Worked for 5.0s", "Found it in parser.ts.",
    "> Also add a test", "Continued for 4.0s", "Added the test.",
    "> Run the suite too", "Continued for 10s", "All green.",
  ]);
  // An edit stays with the answer of the turn that made it.
  expect(fileList(value).map(([id, files]) => [id, files.files.map(file => file.path)])).toEqual([["added:0:0", ["parser.test.ts"]]]);
});
// Mid-turn guidance answers a steer, then works on: that reply is never the final answer, yet it is the user's answer (#191).
test("the reply to a steer, up to its first tool call, stays out of the fold whether the turn runs, a message ends it, or it answers (#191)", () => {
  const steered = [
    said("prompt", "Fix the parser", 0), item("look", blocks(read("r1")), 1 * s),
    sent("steer", "Which file is it in?", "steer", 2 * s),
    item("reply", blocks({ type: "thinking", text: "They asked." }, { type: "text", text: "It is in parser.ts." }, read("r2")), 3 * s),
    item("more", blocks({ type: "text", text: "Checking the lexer." }, read("r3")), 5 * s),
  ];
  const cases = {
    running: steered,
    ended: [...steered, said("next", "Thanks", 6 * s)],
    answered: [...steered, item("final", prose("Fixed."), 7 * s), ended("end", 8 * s)],
  };
  const expected = {
    running: ["> Fix the parser", "Worked for 1.0s", "> Which file is it in?", "activity:reply:0", "It is in parser.ts.", "activity:tool:r2", "Checking the lexer.", "activity:tool:r3"],
    ended: ["> Fix the parser", "Worked for 1.0s", "> Which file is it in?", "It is in parser.ts.", "Continued for 3.0s", "> Thanks"],
    answered: ["> Fix the parser", "Worked for 1.0s", "> Which file is it in?", "It is in parser.ts.", "Continued for 6.0s", "Fixed."],
  };
  for (const [name, items] of Object.entries(cases) as [keyof typeof cases, ConversationItem[]][]) {
    const value = present(items);
    expect(reading(value)).toEqual(expected[name]);
    // Only the steer's reply is kept: its thinking and the text after its first tool call fold.
    if (name !== "running") expect(value.folds.at(-1)!.rows).toEqual(new Set(["activity:reply:0", "activity:tool:r2", "more:0:0", "activity:tool:r3"]));
    expect([...value.terminal]).toEqual(name === "answered" ? ["final:0:0"] : []);
    // Appending record by record projects the same.
    const projector = new TurnPresentationProjector();
    let projected = list(drain(projector.project([], [], "thread", new Map())));
    for (let at = 1; at <= items.length; at++) projected = list(drain(projector.project(conversationRows(items.slice(0, at)), items.slice(0, at), "thread", new Map())));
    expect(projected).toEqual(value.folds);
  }
  // A message that is no steer opens a turn whose reply folds as before.
  const prompted = present([said("prompt", "Which file is it in?", 0), item("reply", blocks({ type: "text", text: "It is in parser.ts." }, read("r2")), 1 * s), item("more", blocks(read("r3")), 2 * s), item("final", prose("Fixed."), 3 * s), ended("end", 4 * s)]);
  expect(reading(prompted)).toEqual(["> Which file is it in?", "Worked for 4.0s", "Fixed."]);
  // A reply attempt that failed partway is no reply; its retry's is.
  const retried = present([said("prompt", "Fix the parser", 0), item("look", blocks(read("r1")), 1 * s), sent("steer", "Which file is it in?", "steer", 2 * s), failing("failed", 3 * s), item("reply", blocks({ type: "text", text: "It is in parser.ts." }, read("r2")), 4 * s), said("next", "Thanks", 5 * s)]);
  expect(reading(retried)).toEqual(["> Fix the parser", "Worked for 1.0s", "> Which file is it in?", "It is in parser.ts.", "Continued for 2.0s", "> Thanks"]);
});
// A follow-up or prompt starts a response of its own in T3 (MessagesTimeline.logic.ts:917-922): Worked for….
test("a follow-up taken mid-run ends the turn before it, whose answer stays visible; its own work folds as Worked for… (#337)", () => {
  const value = present([said("prompt", "Fix it", 0), item("work", blocks(read("r1")), 1 * s), item("answer", prose("Fixed."), 3 * s), sent("next", "And the docs?", "follow_up", 4 * s), item("edit", blocks(read("r2")), 5 * s), item("docs", prose("Docs updated."), 7 * s), ended("end", 8 * s)]);
  expect(reading(value)).toEqual(["> Fix it", "Worked for 3.0s", "Fixed.", "> And the docs?", "Worked for 4.0s", "Docs updated."]);
  expect([...value.terminal].sort()).toEqual(["answer:0:0", "docs:0:0"]);
  // A steer only splits a run that is going: taken after the turn ended, it starts a response like a prompt.
  const late = present([said("prompt", "Fix it", 0), item("answer", prose("Fixed."), 1 * s), ended("end", 2 * s), sent("next", "And the docs?", "steer", 3 * s), item("edit", blocks(read("r2")), 4 * s), item("docs", prose("Docs updated."), 5 * s), ended("end-2", 6 * s)]);
  expect(reading(late)).toEqual(["> Fix it", "Fixed.", "> And the docs?", "Worked for 3.0s", "Docs updated."]);
});
test("overlapping ordinary prompts retain both normally completed answers (#339)", () => {
  const of = (entry: ConversationItem, turn: string) => ({ ...entry, turn_id: turn });
  const items = [
    of(said("a", "Fix it", 0), "tA"), of(item("work", blocks(read("r1")), 1 * s), "tA"),
    of(sent("b", "Then the docs", "prompt", 2 * s), "tB"),
    of(item("fixed", prose("Fixed."), 3 * s), "tA"), of(ended("end-a", 4 * s), "tA"),
    of(item("docs", blocks(read("r2")), 5 * s), "tB"),
    of(item("documented", prose("Documented."), 6 * s), "tB"), of(ended("end-b", 7 * s), "tB"),
  ];
  const projector = new TurnPresentationProjector();
  for (let length = 1; length <= items.length; length++) {
    const slice = items.slice(0, length), rows = conversationRows(slice);
    const projected = listed(projector.project(rows, slice, "thread", new Map()));
    const full = listed(deriveTurnPresentation(rows, slice));
    expect(projected.folds).toEqual(full.folds);
    expect(projected.terminal).toEqual(full.terminal);
    const visible = reading({ rows, folds: projected.folds });
    if (length >= 4) expect(visible).toContain("Fixed.");
    if (length >= 7) expect(visible).toContain("Documented.");
  }
});
test("a retry after an error stays in its turn, as T3 keeps a run's attempts in one fold; an unrecovered error stays open", () => {
  const retried = present([said("prompt", "Fix it", 0), item("work", blocks(read("r1")), 1 * s), failing("failed", 2 * s), item("retry", blocks(read("r2")), 3 * s), item("answer", prose("Fixed."), 5 * s), ended("end", 6 * s)]);
  expect(reading(retried)).toEqual(["> Fix it", "Worked for 6.0s", "Fixed."]);
  // Ended by the next message without recovering: failed, so nothing folds and the error stays with its work.
  const unrecovered = present([said("prompt", "Fix it", 0), item("work", blocks(read("r1")), 1 * s), failing("failed", 2 * s), said("next", "Try again", 3 * s), item("answer", prose("Fixed."), 4 * s), ended("end", 5 * s)]);
  expect(unrecovered.folds).toEqual([]);
  expect(reading(unrecovered)).toContain("Partial");
});
test("a stop folds as You stopped after… only with a complete answer and nothing cut off, in either record order (T3)", () => {
  const stop = (id: string, ms: number) => item(id, { kind: "turn_ended", end: "interrupted", error: null, retryable: false }, ms);
  const prompt = said("prompt", "Fix it", 0), work = item("work", blocks(read("r1")), 1 * s), answer = item("answer", prose("Fixed."), 2 * s);
  // T3 never folds a run whose stop cut something off (MessagesTimeline.logic.ts:1012-1023): the aborted message before the end…
  expect(present([prompt, work, answer, cutOff("partial", 2.5 * s), stop("stop", 3 * s)]).folds).toEqual([]);
  // …or after it, where OMP records it.
  const late = [prompt, work, answer, stop("stop", 3 * s), cutOff("partial", 3.5 * s)];
  expect(present(late).folds).toEqual([]);
  const projector = new TurnPresentationProjector();
  for (let length = 1; length <= late.length; length++) {
    const slice = late.slice(0, length), rows = conversationRows(slice);
    expect(list(drain(projector.project(rows, slice, "thread", new Map())))).toEqual(list(drain(deriveTurnPresentation(rows, slice))));
  }
  // A stop with nothing but tools has no answer to keep: it stays open.
  expect(present([prompt, work, stop("stop", 3 * s)]).folds).toEqual([]);
  // T3 labels a stopped run that still folds "You stopped after…" (MessagesTimeline.logic.ts:1170-1190); its answer stays.
  const after = present([prompt, work, answer, stop("stop", 3 * s)]);
  expect(reading(after)).toEqual(["> Fix it", "You stopped after 3.0s", "Fixed.", "stop"]);
  expect([...after.terminal]).toEqual(["answer:0:0"]);
});
test("an attempt abandoned mid-stream folds as Superseded attempt with its cause and no answer (T3)", () => {
  const steered = present([said("prompt", "Fix it", 0), item("work", blocks(read("r1")), 1 * s), cutOff("partial", 2 * s), said("steer", "Use the other parser", 3 * s), item("answer", prose("Switched."), 4 * s), ended("end", 5 * s)]);
  // T3: "Superseded attempt", "Cut off by a steer" (MessagesTimeline.logic.ts:753-833, :1638-1643; MessagesTimeline.tsx:1360-1380).
  expect(reading(steered)).toEqual(["> Fix it", "Superseded attempt · Cut off by a steer", "> Use the other parser", "Switched."]);
  expect([...steered.terminal]).toEqual(["answer:0:0"]);
  // A run that ended by itself after its stream broke off was abandoned to an error.
  const broken = present([said("prompt", "Fix it", 0), item("work", blocks(read("r1")), 1 * s), cutOff("partial", 2 * s), ended("end", 3 * s)]);
  expect(reading(broken)).toEqual(["> Fix it", "Superseded attempt · Stopped after an error"]);
  expect(broken.terminal.size).toBe(0);
});
test("a taken steer's response is timed and labelled from the steer, whatever record comes first (projection.rs identities)", () => {
  // Noli tags a steer with its own turn, a task snapshot with none, and the agent's output with the original prompt's turn.
  const steer = { ...sent("steer", "Use the other parser", "steer", 4 * s), turn_id: "steer-turn" };
  const snapshot = { ...item("snap", { kind: "task_snapshot", change: {} as TaskSnapshotChange }, 5 * s), turn_id: null };
  const value = present([said("prompt", "Fix it", 0), item("work", blocks(read("r1")), 1 * s), item("found", prose("Found it."), 3 * s),
    steer, snapshot, item("run", blocks(read("r2")), 6 * s), item("done", prose("Switched."), 9 * s), ended("end", 10 * s)]);
  expect(reading(value)).toEqual(["> Fix it", "Worked for 3.0s", "Found it.", "> Use the other parser", "snap", "Continued for 6.0s", "Switched."]);
});
test("a stopped stream's aborted message recorded after the turn's end stays with the stopped turn and starts no run", () => {
  const stop = item("stop", { kind: "turn_ended", end: "interrupted", error: null, retryable: false }, 2 * s);
  const items = [said("prompt", "Fix it", 0), item("work", blocks(read("r1")), 1 * s), stop, cutOff("partial", 2.5 * s), said("next", "Go on", 3 * s), item("answer", prose("Done."), 4 * s), ended("end", 5 * s)];
  const value = present(items);
  // Stopped, so nothing folds and the cut-off reply stays with it; the next message is no steer (the run had ended).
  expect(value.folds).toEqual([]);
  expect(reading(value)).toEqual(["> Fix it", "activity:tool:r1", "stop", "Half a repl", "> Go on", "Done."]);
  const projector = new TurnPresentationProjector();
  for (let length = 1; length <= items.length; length++) {
    const slice = items.slice(0, length), rows = conversationRows(slice);
    expect(list(drain(projector.project(rows, slice, "thread", new Map())))).toEqual(list(drain(deriveTurnPresentation(rows, slice))));
  }
});
test.each(["pending", "failed", "started-before-echo"] as const)("an overlapping %s prompt never hides the stopped response's late abort (#339)", state => {
  const of = (entry: ConversationItem, turn: string) => ({ ...entry, turn_id: turn });
  const b = of(sent("b", "Then the docs", "prompt", 2 * s, false), "tB");
  if (b.body.kind === "prompt") b.body = { ...b.body, state: state === "started-before-echo" ? "sent" : state, error: state === "failed" ? "Not delivered" : null };
  const items = [
    of(said("a", "Fix it", 0), "tA"), of(item("work", blocks(read("r1")), 1 * s), "tA"), b,
    of(item("stop-a", { kind: "turn_ended", end: "interrupted", error: null, retryable: false }, 3 * s), "tA"),
    of(cutOff("a-partial", 4 * s), "tA"),
    ...(state === "started-before-echo" ? [of(ask("b-input", "live"), "tB")] : []),
    of(sent("c", "Continue", "prompt", 5 * s), "tC"),
    of(item("answer", prose("Done."), 6 * s), "tC"), of(ended("end", 7 * s), "tC"),
  ];
  const projector = new TurnPresentationProjector();
  for (let length = 1; length <= items.length; length++) {
    const slice = items.slice(0, length), rows = conversationRows(slice);
    const projected = listed(projector.project(rows, slice, "thread", new Map()));
    expect(projected.folds).toEqual(listed(deriveTurnPresentation(rows, slice)).folds);
    if (length >= 5) expect(reading({ rows, folds: projected.folds })).toContain("Half a repl");
    expect(projected.folds.some(fold => fold.rows.has("a-partial:0:0"))).toBe(false);
  }
  const visible = reading(present(items));
  expect(visible).toContain("Half a repl");
  expect(visible.some(text => text.startsWith("Superseded attempt"))).toBe(false);
  expect(visible.at(-1)).toBe("Done.");
});
test("an aborted message from another response after a stop is not the stopped turn's: its run goes on, and a steer cuts it off", () => {
  // Prompt A runs; prompt B is sent meanwhile; A ends stopped; B's first record arrives aborted; steer C follows.
  const of = (entry: ConversationItem, turn: string) => ({ ...entry, turn_id: turn });
  const items = [
    of(said("a", "Fix it", 0), "tA"), of(item("work", blocks(read("r1")), 1 * s), "tA"),
    of(sent("b", "Then the docs", "prompt", 2 * s, false), "tB"),
    of(item("stop-a", { kind: "turn_ended", end: "interrupted", error: null, retryable: false }, 3 * s), "tA"),
    of(cutOff("b-partial", 4 * s), "tB"),
    of(sent("c", "Use the other parser", "steer", 5 * s), "tC"),
    of(item("answer", prose("Done."), 6 * s), "tB"), of(ended("end", 7 * s), "tB"),
  ];
  const shownText = reading(present(items));
  // B was running when C arrived, so C is a steer and B's cut-off attempt folds as superseded.
  expect(shownText).toContain("Superseded attempt · Cut off by a steer");
  expect(shownText).not.toContain("Half a repl");
  expect(shownText.at(-1)).toBe("Done.");
  const projector = new TurnPresentationProjector();
  for (let length = 1; length <= items.length; length++) {
    const slice = items.slice(0, length), rows = conversationRows(slice);
    expect(list(drain(projector.project(rows, slice, "thread", new Map())))).toEqual(list(drain(deriveTurnPresentation(rows, slice))));
  }
});
test("native numbered previews cancel, separate files retain identical patches and additions have no fake removals", () => {
  const native = (path: string, diff: string, id: string): ActivityEntry => ({ id, kind: "tool", running: null, block: { type: "tool_call", name: "edit", call_id: id, arguments: { perFileDiffPreview: [{ path, diff }] }, result: { text: "Applied", is_error: false } } });
  expect(turnFiles([native("a", "-12: before\n+12: after", "1"), native("a", "-12: after\n+12: before", "2")]).files).toEqual([]);
  expect(turnFiles([native("a", "-1: x\n+1: y", "1"), native("b", "-1: x\n+1: y", "2")]).files).toHaveLength(2);
  expect(turnFiles([edit("new", "", "new line")]).files[0]).toMatchObject({ additions: 1, removals: 0 });
  expect(longPrompt(`[short](https://example.com/${"x".repeat(2000)})`)).toBe(false);
  expect(longPrompt("x".repeat(601))).toBe(true);
  expect(longPrompt("line\n".repeat(8))).toBe(true);
});
test("the answer owns only its turn's recorded files and an unchanged turn has no card", () => {
  const entry = edit("a.ts", "a", "b");
  if (entry.kind !== "tool") throw new Error("Expected edit fixture");
  const value = present([item("prompt", { kind: "user_message", text: "First" }), item("edit", { kind: "assistant", blocks: [entry.block], model: null, error: null, aborted: false }), item("answer", prose("Changed")), item("end", { kind: "turn_ended", end: "completed", error: null, retryable: false }), item("next", { kind: "user_message", text: "Second" }), item("no-change", prose("No edits")), item("end2", { kind: "turn_ended", end: "completed", error: null, retryable: false })]);
  expect(value.files.get("answer:0:0")!.files[0]!.path).toBe("a.ts");
  expect(value.files.has("no-change:0:0")).toBe(false);
});
test("append projection equals full derivation; progress reads no rows and a card change reads only its own turn", () => {
  const projector = new TurnPresentationProjector(), items: ConversationItem[] = [];
  // Children launched in turns 5 and 20, between their progress and their answer.
  let agents = [child("c5", false, 515), child("c20", true, 2015)], notifications: NonNullable<Parameters<typeof subagentCards>[2]> = [];
  const at = (turn: number, step: number) => turn * 100 + step * 10;
  const project = (rows: GroupedConversationRow[], cards: Map<string, SubagentCard>) => drain(projector.project(rows, items, "thread", cards));
  const full = (rows: GroupedConversationRow[]) => drain(deriveTurnPresentation(rows, items));
  for (let turn = 0; turn < 30; turn++) {
    // Early part-indexed details: a standalone advisory and a note in turn 2, an inline advisory in turn 3's answer.
    // Later cards must still be inserted by time after them, where ownership looks for them.
    const details = turn === 2 ? [item("advice-2", { kind: "marker", text: '<advisory severity="warning">Check the tests</advisory>' }, at(2, 1) + 3), item("note-2", { kind: "marker", text: "Branch summary" }, at(2, 1) + 4)] : [];
    const additions = [item(`prompt-${turn}`, { kind: "user_message", text: `Task ${turn}` }, at(turn, 0)), item(`progress-${turn}`, prose(`Progress ${turn}`), at(turn, 1)), ...details,
      item(`answer-${turn}`, prose(turn === 3 ? 'Answer 3 <advisory severity="info">Heads up</advisory> continued' : `Answer ${turn}`), at(turn, 2)), ended(`end-${turn}`, at(turn, 3))];
    for (const addition of additions) {
      items.push(addition);
      const { rows, cards } = desktop(items, agents, notifications), expected = full(rows), actual = project(rows, cards);
      expect(list(actual)).toEqual(list(expected));
      expect(fileList(actual)).toEqual(fileList(expected));
    }
  }
  items.push(item("live-prompt", { kind: "user_message", text: "New task" }, 3000));
  project(desktop(items, agents, notifications).rows, desktop(items, agents, notifications).cards);
  items.push(item("live-progress", prose("Still working"), 3010));
  const unreadableRows = new Proxy(desktop(items, agents, notifications).rows, { get(target, property, receiver) { if (/^\d+$/.test(String(property))) throw new Error("Active update scanned historical rows"); return Reflect.get(target, property, receiver); } });
  const active = project(unreadableRows, desktop(items, agents, notifications).cards);
  expect(project(unreadableRows, desktop(items, agents, notifications).cards)).toBe(active);
  // Progress the desktop observes (current tool, counters) moves no card and changes no liveness: no row is read.
  for (let progress = 1; progress <= 20; progress++) {
    agents = [agents[0]!, child("c20", true, 2015, progress)];
    const { rows, cards } = desktop(items, agents, notifications), watched = counted(rows);
    expect(project(watched.rows, cards)).toBe(active);
    expect(watched.reads).toEqual([]);
  }
  /**
   * Applies a roster change. The projection equals a full derivation, reads only `turn`'s rows (prompt
   * through the next prompt) and the latest prompt's, and keeps the same fold and file maps and every
   * other turn's fold and file entry: nothing else in the presentation is rebuilt.
   */
  const change = (turn: number, next: () => void) => {
    const previous = project(desktop(items, agents, notifications).rows, desktop(items, agents, notifications).cards);
    const folds = new Map(previous.folds), files = new Map(previous.files), own = `b:t:prompt-${turn}:`;
    next();
    const { rows, cards } = desktop(items, agents, notifications), watched = counted(rows);
    const projected = project(watched.rows, cards);
    expect(list(projected)).toEqual(list(full(rows)));
    expect(fileList(projected)).toEqual(fileList(full(rows)));
    const from = rows.findIndex(row => row.id === `prompt-${turn}`), to = rows.findIndex(row => row.id === `prompt-${turn + 1}`), latest = rows.findIndex(row => row.id === "live-prompt");
    expect(watched.reads.length).toBeGreaterThan(0);
    expect(watched.reads.filter(index => index !== latest).every(index => index >= from && index <= to)).toBe(true);
    expect(new Set(watched.reads).size).toBeLessThanOrEqual(to - from + 2);
    expect(projected.folds).toBe(previous.folds);
    expect(projected.files).toBe(previous.files);
    for (const [id, fold] of folds) if (!id.startsWith(own)) expect(projected.folds.get(id)).toBe(fold);
    for (const [id, value] of files) if (!id.startsWith(`answer-${turn}:`)) expect(projected.files.get(id)).toBe(value);
    expect(projector.fallbacks).toBe(0);
    return { rows, projected };
  };
  // Turn 20's child ends: liveness only, so not even the latest prompt is read.
  const ended20 = change(20, () => { agents = [agents[0]!, child("c20", false, 2015, 20)]; });
  expect(shown(ended20.rows, ended20.projected)).not.toContain("subagent:c20");
  // Its completion notice is a new card inside turn 20, after the answer.
  change(20, () => { notifications = [{ agent: agents[1]!, createdMs: at(20, 2) + 5, status: "done" }]; });
  // A launch restored for turn 25, whose owner is found by its time, then turn 5's card removed.
  const launched = change(25, () => { agents = [...agents, child("c25", true, at(25, 1) + 5)]; });
  expect(shown(launched.rows, launched.projected)).toContain("subagent:c25");
  change(5, () => { agents = agents.filter(agent => agent.id !== "c5"); });
  // A card launched right after turn 2's advisory and note, in their own turn.
  change(2, () => { agents = [...agents, child("c2", true, at(2, 1) + 5)]; });
  expect(projector.fallbacks).toBe(0);
  expect(turnFiles([edit("flags", "--flag", "++flag")]).files[0]).toMatchObject({ additions: 1, removals: 1 });
});
test("live appends project like a full derivation, read only the latest turn's rows, and never change a turn a message ended (#337)", () => {
  const projector = new TurnPresentationProjector(), items: ConversationItem[] = [];
  const waiting = sent("waiting", "Steer queued while busy", "steer", 0, false);
  // Each step appends one record, or (`take`) moves the queued steer to where the agent took it.
  const steps: (ConversationItem | "take")[] = [
    said("p1", "Fix it", 1 * s), item("a1", blocks({ type: "text", text: "Looking." }, read("r1")), 2 * s), item("a2", prose("Reply one."), 3 * s),
    said("p2", "Steer one", 4 * s), item("a3", blocks(read("r2")), 5 * s), { ...waiting, created_ms: 5500 }, item("a4", prose("Reply two."), 6 * s), "take",
    item("a5", blocks(read("r3")), 8 * s), failing("a6", 9 * s), item("a7", blocks(read("r4")), 10 * s), item("a8", prose("Reply three."), 11 * s),
    sent("p4", "Follow-up", "follow_up", 12 * s), item("a9", prose("Reply four."), 13 * s), ended("e1", 14 * s),
    said("p5", "Next task", 15 * s), item("a10", blocks(read("r5")), 16 * s), cutOff("a11", 17 * s),
    said("p6", "Other way", 18 * s), item("a12", prose("Reply six."), 19 * s), ended("e2", 20 * s),
  ];
  const starts = new Set(["p1", "p2", "waiting", "p4", "p5", "p6"]);
  let scope = "", fixed = new Map<string, TurnFold>();
  for (const step of steps) {
    const moved = step === "take";
    if (moved) { items.splice(items.findIndex(entry => entry.id === "waiting"), 1); items.push({ ...waiting, created_ms: 7 * s, entry_id: "native-waiting" }); }
    else items.push(step);
    const rows = conversationRows(items), watched = counted(rows);
    const projected = drain(projector.project(watched.rows, items, "thread", new Map())), full = drain(deriveTurnPresentation(rows, items));
    expect(list(projected)).toEqual(list(full));
    expect(fileList(projected)).toEqual(fileList(full));
    expect([...projected.terminal].sort()).toEqual([...full.terminal].sort());
    // A live delta reads from the latest message on; the move derives everything again.
    const from = scope ? rows.findIndex(row => row.id === scope) : 0;
    if (!moved) expect(watched.reads.every(index => index >= from)).toBe(true);
    // A turn a message ended keeps its fold object: closed turns are immutable on append. The move is no append.
    for (const [id, fold] of fixed) if (moved) expect(projected.folds.get(id)).toEqual(fold); else expect(projected.folds.get(id)).toBe(fold);
    const latest = items.findLast(entry => starts.has(entry.id) && entry.entry_id !== null)!.id;
    if (latest !== scope || moved) fixed = new Map([...projected.folds].filter(([id]) => !id.includes(`:${latest}:`)));
    scope = latest;
  }
  expect(projector.fallbacks).toBe(0);
  expect(reading({ rows: conversationRows(items), folds: list(drain(projector.project(conversationRows(items), items, "thread", new Map()))) })).toEqual([
    "> Fix it", "Worked for 2.0s", "Reply one.",
    "> Steer one", "Continued for 2.0s", "Reply two.",
    "> Steer queued while busy", "Continued for 4.0s", "Reply three.",
    "> Follow-up", "Reply four.",
    "> Next task", "Superseded attempt · Cut off by a steer",
    "> Other way", "Reply six.",
  ]);
});
test("a bounded log folds as one log: failures inside fold with it, one failed trailing tool keeps all of it visible (#326)", () => {
  const logId = "activity:tool:c0";
  for (const trailing of [false, true]) for (const failAt of [null, 40]) {
    const tools = Array.from({ length: 60 }, (_, index) => item(`a${index}`, blocks(call(`c${index}`, "read", { path: `f${index}` }, "ok", index === failAt)), index + 1));
    const final = item("final", prose("Done"), 100);
    const items = [item("prompt", { kind: "user_message", text: "Do the work" }), ...(trailing ? [final, ...tools] : [...tools, final]), ended("end", 101)];
    const logical = groupCommunicationRows(conversationRows(items));
    const bounded = boundActivityRows(logical);
    const chunks = bounded.filter(row => row.kind === "activity").map(row => row.id);
    expect(chunks).toHaveLength(3);
    const whole = listed(deriveTurnPresentation(logical, items)).folds, split = listed(deriveTurnPresentation(bounded, items)).folds;
    // Eligibility, identity and the one disclosure anchor are the whole log's.
    expect(split.map(fold => ({ ...fold, rows: [...fold.rows] }))).toEqual(whole.map(fold => ({ ...fold, rows: [...fold.rows].flatMap(id => id === logId ? chunks : [id]) })));
    if (trailing && failAt !== null) expect(split).toEqual([]);
    else expect(split[0]).toMatchObject({ anchor: logId });
  }
});
