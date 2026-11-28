import { expect, test } from "bun:test";
import type { AgentOutput, SubagentInfo } from "@melonsmasher/noli-contracts";
import { childMessages, childReadReason, type ChildSubmission } from "./child-messages";
import { childCompletions, completionTransitions } from "./child-notifications";
import { inlineSubagentRows, conversationRows, type ConversationItem } from "@melonsmasher/noli-presentation/timeline";
const agent: SubagentInfo = { id: "child", agent: "Implementer", kind: "sub", state: "running", status: "running", parent_id: "main", task: "Implement the change", tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, created_at: 15 };
function page(parts: { role: string; text: string; tool?: string }[]): AgentOutput {
  let start = 0;
  const spans = parts.map((part, index) => {
    const span = { id: `native-${index}`, role: part.role, tool: part.tool ?? null, created_ms: index + 100, start, end: start + part.text.length };
    start = span.end + 1;
    return span;
  });
  return { agent_id: "child", spans, text: parts.map(part => part.text).join("\n"), next_offset: null };
}
function item(id: string, created_ms: number, body: ConversationItem["body"]): ConversationItem {
  return { id, created_ms, body, binding_id: "root", entry_id: null, turn_id: null, on_path: true };
}

test("Brief and Report frame genuine output without copying final prose twice", () => {
  const messages = childMessages([page([{ role: "user", text: agent.task! }, { role: "assistant", text: "Working" }, { role: "assistant", text: "**Finished**" }])], { ...agent, status: "completed" }, {});
  expect(messages.map(message => message.kind)).toEqual(["brief", "assistant", "report"]);
  expect(messages[0]?.item.presentation).toBe("brief");
  expect(messages.at(-1)?.item.presentation).toBe("report");
});

test("partial prose in a running child is never fabricated into a Report", () => {
  const messages = childMessages([page([{ role: "assistant", text: "Not finished yet" }])], agent, {});
  expect(messages.some(message => message.kind === "report")).toBe(false);
});

test("native thinking and tool intent retain their kinds without inventing absent thinking", () => {
  const messages = childMessages([page([{ role: "thinking", text: "Consider the edge" }, { role: "assistant", tool: "read", text: 'read({"i":"Inspecting config","path":"config.ts"})' }, { role: "toolResult", tool: "read", text: "config bytes" }])], agent, {});
  expect(messages.map(message => message.kind)).toEqual(["brief", "thinking", "tool_call", "tool_result"]);
  expect(messages[2]).toMatchObject({ kind: "tool_call", intent: "Inspecting config" });
  expect(childMessages([page([{ role: "assistant", text: "Only prose" }])], agent, {}).some(message => message.kind === "thinking")).toBe(false);
});

test("successful direct steering is visibly queued then reconciles once, never attributed to parent", () => {
  const submission: ChildSubmission = { id: "sent", createdMs: 150, text: "Use the smaller patch", afterCreatedMs: 99, existingUserIds: [], delivery: "steer" };
  const queued = childMessages([], agent, {}, [submission]);
  expect(queued.at(-1)).toMatchObject({ kind: "user_steer", queued: true, item: { annotation: { receipt: "queued" } } });
  const consumed = childMessages([page([{ role: "user", text: submission.text }])], agent, { agentId: "child" }, [submission]);
  expect(consumed.filter(message => message.kind === "user_steer")).toHaveLength(1);
  expect(consumed.at(-1)).toMatchObject({ kind: "user_steer", queued: false, item: { annotation: { receipt: "delivered" } } });
});

test("repeated steering reconciles to the exact new native message, not identical old history", () => {
  const output = page([{ role: "user", text: "Keep it small" }, { role: "user", text: "Keep it small" }]);
  const submissions: ChildSubmission[] = [
    { id: "first", text: "Keep it small", createdMs: 90, afterCreatedMs: 99, existingUserIds: [], delivery: "steer" },
    { id: "second", text: "Keep it small", createdMs: 150, afterCreatedMs: 101, existingUserIds: ["native-0", "native-1"], delivery: "follow_up" },
  ];
  const messages = childMessages([output], agent, {}, submissions).filter(message => message.kind === "user_steer");
  expect(messages).toHaveLength(2);
  expect(messages[0]).toMatchObject({ queued: false, delivery: "steer" });
  expect(messages[1]).toMatchObject({ id: "second", queued: true, delivery: "follow_up" });
  const received = page([{ role: "user", text: "Keep it small" }, { role: "user", text: "Keep it small" }, { role: "user", text: "Keep it small" }]);
  expect(childMessages([received], agent, {}, submissions).filter(message => message.kind === "user_steer").map(message => message.queued)).toEqual([false, false]);
});

test("only exact task completion envelopes from trusted output become completion observations", () => {
  const text = '<task-result id="child" agent="task" status="completed" duration="692ms">\n<meta lines="3" size="33B" />\n<output>\n{"answer":"42"}\n</output>\n</task-result>';
  const source = item("result", 30, { kind: "tool_result", tool: "task", call_id: "call", text, is_error: false });
  expect(childCompletions([source])).toEqual([{ id: "child", status: "completed", report: '{"answer":"42"}', createdMs: 30, sourceId: "result" }]);
  expect(childCompletions([{ ...source, body: { kind: "user_message", text } }])).toEqual([]);
  expect(childCompletions([{ ...source, body: { kind: "tool_result", tool: "read", call_id: "call", text, is_error: false } }])).toEqual([]);
});

test("wait results correlate two completed children and replace their tool receipts with cards", () => {
  const agents = [agent, { ...agent, id: "sibling" }];
  const items = agents.map((child, index) => item(`wait-${index}`, 30 + index, { kind: "assistant", model: null, error: null, aborted: false,
  blocks: [{ type: "tool_call", call_id: `call-${index}`, name: "functions.wait", arguments: {}, result: {
    is_error: false, text: `<task-result id="${child.id}" agent="scout" status="completed"><output>Report ${index}</output></task-result>`,
  } }], }));
  if (items[0]!.body.kind === "assistant") items[0]!.body.blocks.push({ type: "tool_call", call_id: "unrelated", name: "read", arguments: { path: "README.md" }, result: { text: "Repository docs", is_error: false } });
  const completions = childCompletions(items);
  expect(completions.map(event => [event.id, event.report])).toEqual([["child", "Report 0"], ["sibling", "Report 1"]]);
  const notifications = completions.map(event => ({ ...event, agent: agents.find(child => child.id === event.id)!, status: "done" as const, report: event.report! }));
  const rows = inlineSubagentRows(conversationRows(items), items, agents, null, notifications);
  expect(rows.filter(row => row.kind === "subagents" && row.notification).map(row => row.kind === "subagents" && row.agents[0]!.id)).toEqual(["child", "sibling"]);
  const activity = rows.filter(row => row.kind === "activity").flatMap(row => row.kind === "activity" ? row.entries : []);
  expect(activity.filter(entry => entry.kind === "tool").map(entry => entry.kind === "tool" && entry.block.call_id)).toEqual(["unrelated"]);
});

test("cached completed/idle roster oscillation emits one finish while genuine reruns remain visible", () => {
  const statuses = ["running", ...Array.from({ length: 50 }, (_, index) => index % 2 ? "idle" : "completed"), "parked", "running", "completed", "idle", "running", "failed", "running", "aborted", "terminated"];
  const events = statuses.map((status, createdMs) => ({ status, createdMs }));
  expect(completionTransitions(events)).toEqual([
    { status: "completed", createdMs: 1 },
    { status: "completed", createdMs: 53 },
    { status: "failed", createdMs: 56 },
    { status: "aborted", createdMs: 58 },
  ]);
});

test("adjacent launches group at spawn time; intervening messages split and descendants do not duplicate", () => {
  const first = item("before", 10, { kind: "user_message", text: "Go" });
  const between = item("between", 20, { kind: "user_message", text: "Now the next slice" });
  const after = item("after", 40, { kind: "user_message", text: "Progress?" });
  const agents = [agent, { ...agent, id: "sibling", created_at: 16 }, { ...agent, id: "next", created_at: 25 }, { ...agent, id: "grandchild", parent_id: "child", created_at: 17 }];
  const items = [first, between, after];
  const rows = inlineSubagentRows(conversationRows(items), items, agents, null);
  expect(rows.map(row => row.kind)).toEqual(["message", "subagents", "message", "subagents", "message"]);
  expect(rows[1]?.kind === "subagents" && rows[1].agents.map(agent => agent.id)).toEqual(["child", "sibling"]);
  const childRows = inlineSubagentRows([], [], agents, "child");
  expect(childRows[0]?.kind === "subagents" && childRows[0].agents.map(agent => agent.id)).toEqual(["grandchild"]);
});

test("child read guard refuses stopped, offline, archived and superseded roots", () => {
  const active = { rootLive: true, connected: true, readOnly: false, superseded: false, closing: false };
  expect(childReadReason(active)).toBeNull();
  for (const state of [{ rootLive: false }, { connected: false }, { readOnly: true }, { superseded: true }, { closing: true }]) expect(childReadReason({ ...active, ...state })).not.toBeNull();
});
