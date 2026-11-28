import { expect, test } from "bun:test";
import type { AssistantBlock } from "@melonsmasher/noli-contracts";
import type { ConversationItem } from "./communication";
import { answerText, compactionLabel, interruptDetail, markerLabel } from "./message-meta";

const assistant = (...blocks: AssistantBlock[]): ConversationItem => ({ id: "a", binding_id: "b", turn_id: "t", created_ms: 0, entry_id: "a", on_path: true, body: { kind: "assistant", blocks, model: null, aborted: false, error: null } });

test("compaction reads in sentence case with the count it had", () => {
  expect(compactionLabel(182_000)).toBe("Context compacted from 182k tokens");
  expect(compactionLabel(null)).toBe("Context compacted");
  expect(compactionLabel(0)).toBe("Context compacted");
});

test("an interrupt names its cause, or the reader when there is no other", () => {
  expect(interruptDetail(null)).toBe("You stopped the agent");
  expect(interruptDetail("Interrupted by user")).toBe("You stopped the agent");
  expect(interruptDetail("Tool budget exhausted\nat step 4")).toBe("Tool budget exhausted");
  expect(interruptDetail("429 Too Many Requests: rate limit exceeded; retry-after-ms=2000")).toBe("The provider's rate limit was reached.");
});

test("markers read as dividers: a model change as a switch, the rest in sentence case", () => {
  expect(markerLabel("Model: anthropic/claude-sonnet-4")).toBe("Switched to anthropic/claude-sonnet-4");
  expect(markerLabel("handoff to the reviewer")).toBe("Handoff to the reviewer");
});

test("an answer copies its prose after the last tool call, without advisories", () => {
  const item = assistant(
    { type: "text", text: "Looking first." },
    { type: "tool_call", call_id: "c", name: "read", arguments: { path: "a" }, result: { text: "ok", is_error: false } },
    { type: "thinking", text: "Hmm" },
    { type: "text", text: 'Part one <advisory severity="info">Heads up</advisory> Part two' },
  );
  expect(answerText(item)).toBe("Part one\n\nPart two");
  expect(answerText(assistant({ type: "text", text: "Only prose." }))).toBe("Only prose.");
});
