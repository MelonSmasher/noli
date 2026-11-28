import { expect, test } from "bun:test";
import type { ModelOption } from "@melonsmasher/noli-contracts";
import { usageModelIdentity, usageModelIndex } from "./usage-models";

const model = (id: string, name: string, provider: string): ModelOption => ({ id, name, provider, reasoning: true, thinking_levels: [] });

test("upstream ledger IDs and qualified picker IDs use catalog names and serving providers", () => {
  const index = usageModelIndex([
    model("noli-anthropic/claude-opus-5-5", "Claude Opus 5.5", "Anthropic"),
    model("noli-openai/gpt-6-astra", "GPT-6 Astra", "OpenAI"),
  ]);
  expect(usageModelIdentity("claude-opus-5-5", "claude-opus-5-5", index)).toEqual({ name: "Claude Opus 5.5", providers: ["Anthropic"] });
  expect(usageModelIdentity("noli-openai/gpt-6-astra", "noli-openai/gpt-6-astra", index)).toEqual({ name: "GPT-6 Astra", providers: ["OpenAI"] });
});

test("unqualified shared models preserve multiple providers while exact routes stay distinct", () => {
  const index = usageModelIndex([
    model("anthropic/claude", "Claude", "Anthropic"),
    model("opencode/claude", "Claude", "OpenCode"),
    model("anthropic/claude", "Claude", "Anthropic"),
  ]);
  expect(usageModelIdentity("claude", "claude", index).providers).toEqual(["Anthropic", "OpenCode"]);
  expect(usageModelIdentity("opencode/claude", "opencode/claude", index).providers).toEqual(["OpenCode"]);
  expect(usageModelIdentity("anthropic/claude", "anthropic/claude", index).providers).toEqual(["Anthropic"]);
});

test("unknown compatible-endpoint model namespaces never imply a serving provider", () => {
  const index = usageModelIndex([]);
  expect(usageModelIdentity("openai/gpt-5.5", "openai/gpt-5.5", index)).toEqual({ name: "openai/gpt-5.5", providers: [] });
  expect(usageModelIdentity("noli-openai/future-model-2030", "Retired model", index)).toEqual({ name: "Retired model", providers: [] });
});

