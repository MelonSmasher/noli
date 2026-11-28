import { expect, test } from "bun:test";
import { conversationRows } from "./activity";
import type { ConversationItem } from "./communication";
import { groupCommunicationRows } from "./communication-groups";

function item(id: string, body: ConversationItem["body"]): ConversationItem {
  return { id, binding_id: "binding", turn_id: "turn", entry_id: id, on_path: true, created_ms: 1000, body };
}
function send(id: string, recipient: string, text: string): ConversationItem {
  return item(id, { kind: "assistant", blocks: [{ type: "tool_call", call_id: id, name: "write", arguments: { path: `agent://${recipient}`, content: text }, result: { text: `Delivered to ${recipient}.`, is_error: false } }], model: null, error: null, aborted: false });
}
function incoming(id: string, sender: string, text: string): ConversationItem {
  return item(id, { kind: "user_message", text: `<irc>\nIncoming IRC message from agent \`${sender}\`:\n\n${text}\n\nIf response expected, reply via \`write\` (\`path: "agent://${sender}"\`, \`content: "…"\`); may finish current step first. No one replies on your behalf.\n</irc>` });
}

const context = { agentId: "main-id", agentName: "Main", agents: [{ id: "main-id", name: "Main" }, { id: "child-id", name: "Child" }, { id: "other-id", name: "Other" }] };

test("bidirectional exchanges span intervening tools, prose and other relationships without losing content", () => {
  const tools = item("tool", { kind: "bash", command: "pwd", output: "/tmp", exit_code: 0 });
  const prose = item("prose", { kind: "assistant", blocks: [{ type: "text", text: "Progress" }], model: null, error: null, aborted: false });
  const rows = conversationRows([send("out", "Child", "**Investigate**"), tools, send("other", "Other", "Separate"), prose, incoming("in", "Child", "Found it"), send("follow", "child-id", "Fix it")]);
  const grouped = groupCommunicationRows(rows, context);
  expect(grouped.map(row => row.kind)).toEqual(["exchange", "activity", "exchange", "message"]);
  expect(grouped[0]).toMatchObject({ participants: ["Main", "Child"], messages: [
    { id: "tool:out", annotation: { label: "Main → Child", receipt: "delivered" } },
    { id: "in", annotation: { label: "Child → Main", receipt: "delivered" } },
    { id: "tool:follow", annotation: { label: "Main → Child" } },
  ] });
  expect(grouped[2]).toMatchObject({ participants: ["Main", "Other"], messages: [{ id: "tool:other" }] });
  expect(rows[0]?.kind === "message" && rows[0].annotation?.label).toBe("Message to Child");
});

test("real user messages bound exchanges while incoming agent envelopes do not", () => {
  const grouped = groupCommunicationRows(conversationRows([send("first", "Child", "Before"), incoming("reply", "Child", "Reply"), item("human", { kind: "user_message", text: "Next turn" }), send("second", "Child", "After")]), context);
  expect(grouped.map(row => row.id)).toEqual(["exchange:tool:first", "human", "exchange:tool:second"]);
  expect(grouped[0]?.kind === "exchange" && grouped[0].messages.map(message => message.id)).toEqual(["tool:first", "reply"]);
});

test("child parent aliases and observed peer relays use the same endpoints, not one catch-all group", () => {
  const parent = item("parent", { kind: "user_message", text: '<irc from="parent" agent="Main">\nPlease inspect\n</irc>' });
  const childRows = conversationRows([parent, send("reply", "main-id", "Done")].map(row => ({ ...row, conversationContext: { ...context, agentId: "child-id", agentName: "Child", parentId: "main-id", parentName: "Main" } })));
  const grouped = groupCommunicationRows(childRows, { ...context, agentId: "child-id", agentName: "Child" });
  expect(grouped).toHaveLength(1);
  expect(grouped[0]).toMatchObject({ messages: [{ annotation: { label: "Main → Child" } }, { annotation: { label: "Child → Main" } }] });
  const relays = [item("relay1", { kind: "marker", text: "[IRC `Child` → `Other`]\n\nOne" }), item("relay2", { kind: "marker", text: "[IRC `Other` → `Child`]\n\nTwo" }), send("direct", "Child", "Three")];
  expect(groupCommunicationRows(conversationRows(relays), context).map(row => row.kind === "exchange" && row.messages.map(message => message.id))).toEqual([["relay1", "relay2"], ["tool:direct"]]);
});

test("live delivery transitions retain stable group identity, failure details, and single call/result representation", () => {
  const live = { call_id: "live", name: "write", arguments: { path: "agent://Child", content: "Hello" }, output: "" };
  const before = groupCommunicationRows(conversationRows([], [live]), context);
  const failed = item("result", { kind: "tool_result", call_id: "live", tool: "write", text: "Transport failed", is_error: true });
  const after = groupCommunicationRows(conversationRows([failed], [live]), context);
  expect(after[0]?.id).toBe(before[0]?.id);
  expect(before[0]).toMatchObject({ messages: [{ annotation: { receipt: "sending" } }] });
  expect(after[0]).toMatchObject({ messages: [{ annotation: { receipt: "failed", detail: "Transport failed" } }] });
  expect(after).toHaveLength(1);
});

test("broadcasts stay separate and ambiguous names are not guessed to be a particular child", () => {
  const ambiguous = { ...context, agents: [{ id: "one", name: "Repeated" }, { id: "two", name: "Repeated" }] };
  const rows = groupCommunicationRows(conversationRows([send("broadcast", "all", "All"), send("name", "Repeated", "Name"), send("id", "one", "ID")]), ambiguous);
  expect(rows).toHaveLength(3);
  expect(rows[0]).toMatchObject({ participants: ["Main", "All agents"] });
});

test("child conversations keep up to three consecutive directional messages inline", () => {
  const messages = [send("one", "Child", "One"), incoming("two", "Child", "Two"), send("three", "Child", "Three"), incoming("four", "Child", "Four")];
  expect(groupCommunicationRows(conversationRows(messages.slice(0, 3)), context, true).map(row => row.kind)).toEqual(["message", "message", "message"]);
  const long = groupCommunicationRows(conversationRows(messages), context, true);
  expect(long).toHaveLength(1);
  expect(long[0]).toMatchObject({ kind: "exchange", messages: [{ annotation: { label: "Main → Child" } }, { annotation: { label: "Child → Main" } }, {}, {}] });
  const prose = item("break", { kind: "assistant", blocks: [{ type: "text", text: "Working" }], model: null, error: null, aborted: false });
  expect(groupCommunicationRows(conversationRows([...messages.slice(0, 2), prose, ...messages.slice(2)]), context, true).map(row => row.kind)).toEqual(["message", "message", "message", "message", "message"]);
});
