import { expect, test } from "bun:test";
import { replayMessages } from "../src/reasoning-replay";

const model = { id: "claude-fixture", provider: "noli-anthropic", api: "anthropic-messages", compat: { signingEndpoint: true } };
const assistant = (content: unknown[], source = model) => ({ role: "assistant", api: source.api, provider: source.provider, model: source.id, content });

test("same-model replay omits unsigned thinking but preserves signed, opaque, visible and tool blocks", () => {
  const signed = { type: "thinking", thinking: "signed fixture", thinkingSignature: "opaque signature" };
  const redacted = { type: "redactedThinking", data: "opaque data" };
  const text = { type: "text", text: "visible output" };
  const tool = { type: "toolCall", id: "tool-1", name: "read", arguments: { path: "file" } };
  const user = { role: "user", content: "task" };
  const result = { role: "toolResult", toolCallId: "tool-1", content: [{ type: "text", text: "result" }] };
  const history = [user, assistant([{ type: "thinking", thinking: "private", thinkingSignature: "" }, signed, redacted, text, tool]), result];
  const serialized = JSON.stringify(history);
  const replay = replayMessages(history, model);
  expect(replay).toEqual([user, assistant([signed, redacted, text, tool]), result]);
  expect((replay[1].content as unknown[])[0]).toBe(signed);
  expect(JSON.stringify(history)).toBe(serialized);
});

test("cross-model, cross-provider and cross-API private state never becomes output", () => {
  for (const source of [{ ...model, id: "other" }, { ...model, provider: "other" }, { ...model, api: "openai-codex-responses" }]) {
    const text = { type: "text", text: "visible" };
    const privateOnly = assistant([{ type: "thinking", thinking: "private", thinkingSignature: "foreign" }], source);
    const mixed = assistant([{ type: "redactedThinking", data: "opaque" }, text], source);
    expect(replayMessages([privateOnly, mixed], model)).toEqual([assistant([text], source)]);
  }
});

test("signed-only native state and nonsigning targets retain original history", () => {
  const history = [assistant([{ type: "thinking", thinking: "signed", thinkingSignature: "signature" }])];
  expect(replayMessages(history, model)).toBe(history);
  expect(replayMessages(history, { ...model, compat: { signingEndpoint: false } })).toBe(history);
  expect(replayMessages(history, { ...model, api: "openai-codex-responses" })).toBe(history);
});
