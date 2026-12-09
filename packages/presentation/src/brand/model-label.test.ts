import { expect, test } from "bun:test";
import { markFor, modelIdentity, modelMarkLabel } from "./model-label";
import { PROVIDER_MARKS } from "./provider-marks";

test("every mark the parser returns exists", () => {
  for (const mark of ["claude", "codex", "openai", "gemini", "grok", "kimi", "meta", "cursor", "devin", "qwen", "deepseek", "mistral", "endpoint"] as const) expect(PROVIDER_MARKS[mark]).toBeDefined();
});

test("Claude: names keep family and version under the Claude product mark", () => {
  expect(modelMarkLabel("Claude Opus 4.7")).toEqual({ mark: "claude", label: "Opus 4.7" });
  expect(modelMarkLabel("Claude Fable 5.1", "anthropic")).toEqual({ mark: "claude", label: "Fable 5.1" });
  // Claude Code quick picks on the Claude channel.
  expect(modelMarkLabel("opus", "claude")).toEqual({ mark: "claude", label: "opus" });
});

test("GPT names put the family first: Codex by default, OpenAI only where an API key serves them", () => {
  expect(modelMarkLabel("GPT-6.1-Sol")).toEqual({ mark: "codex", label: "Sol 6.1" });
  expect(modelMarkLabel("GPT 6.1 Sol")).toEqual({ mark: "codex", label: "Sol 6.1" });
  expect(modelMarkLabel("GPT-5")).toEqual({ mark: "codex", label: "5" });
  expect(modelMarkLabel("GPT-4o", "openai")).toEqual({ mark: "openai", label: "4o" });
  expect(modelMarkLabel("GPT-6.1-Sol", "noli-openai-responses")).toEqual({ mark: "openai", label: "Sol 6.1" });
  expect(modelMarkLabel("GPT-6.1-Sol", "noli-codex")).toEqual({ mark: "codex", label: "Sol 6.1" });
  // The open_ai family covers Codex subscriptions too, so it does not pick the API.
  expect(modelMarkLabel("GPT-6.1-Sol", "open_ai")).toEqual({ mark: "codex", label: "Sol 6.1" });
  expect(modelMarkLabel("o3", "openai")).toEqual({ mark: "openai", label: "o3" });
  expect(modelMarkLabel("codex-mini", "openai-codex")).toEqual({ mark: "codex", label: "codex-mini" });
  expect(modelMarkLabel("gpt-5", "cursor")).toEqual({ mark: "codex", label: "5" });
  expect(modelMarkLabel("o3", "cursor")).toEqual({ mark: null, label: "o3" });
  expect(modelMarkLabel("o3")).toEqual({ mark: null, label: "o3" });
});

test("Google: Gemini names put the tier first; Gemma needs the provider", () => {
  expect(modelMarkLabel("Gemini 3 Pro")).toEqual({ mark: "gemini", label: "Pro 3" });
  expect(modelMarkLabel("Gemini 2.5 Flash", "google")).toEqual({ mark: "gemini", label: "Flash 2.5" });
  expect(modelMarkLabel("Gemma 3")).toEqual({ mark: null, label: "Gemma 3" });
  expect(modelMarkLabel("Gemma 3", "google")).toEqual({ mark: "gemini", label: "Gemma 3" });
  expect(modelMarkLabel("Gemma 3", "Google Gemini")).toEqual({ mark: "gemini", label: "Gemma 3" });
});

test("xAI: Grok names drop only the vendor word", () => {
  expect(modelMarkLabel("Grok 4")).toEqual({ mark: "grok", label: "4" });
  expect(modelMarkLabel("Grok Code Fast 1", "xai")).toEqual({ mark: "grok", label: "Code Fast 1" });
});

test("Moonshot: Kimi names drop the vendor word", () => {
  expect(modelMarkLabel("Kimi K2")).toEqual({ mark: "kimi", label: "K2" });
  expect(modelMarkLabel("Kimi K2", "moonshot")).toEqual({ mark: "kimi", label: "K2" });
});

test("Meta: Llama names put the named model first", () => {
  expect(modelMarkLabel("Llama 4 Maverick")).toEqual({ mark: "meta", label: "Maverick 4" });
  // Sizes qualify the version and stay after it.
  expect(modelMarkLabel("Llama 3.3 70B", "meta")).toEqual({ mark: "meta", label: "3.3 70B" });
  expect(modelMarkLabel("Llama 4 Maverick 17B")).toEqual({ mark: "meta", label: "Maverick 4 17B" });
  expect(modelMarkLabel("Llama 4 Scout 8x7B A3B 1.5T")).toEqual({ mark: "meta", label: "Scout 4 8x7B A3B 1.5T" });
});

test("Qwen, DeepSeek and Mistral: the maker's word or model name wins on compatible endpoints", () => {
  expect(modelMarkLabel("Qwen 3.8 Flash Next", "open_ai_compatible")).toEqual({ mark: "qwen", label: "Flash Next 3.8" });
  expect(modelMarkLabel("Qwen3-Coder-480B-A35B")).toEqual({ mark: "qwen", label: "Coder 3 480B A35B" });
  expect(modelMarkLabel("QwQ-32B", "openrouter")).toEqual({ mark: "qwen", label: "QwQ-32B" });
  expect(modelMarkLabel("DeepSeek V3.2", "OpenAI compatible")).toEqual({ mark: "deepseek", label: "V3.2" });
  expect(modelMarkLabel("deepseek-chat", "deepseek")).toEqual({ mark: "deepseek", label: "chat" });
  expect(modelMarkLabel("Mistral Large 2")).toEqual({ mark: "mistral", label: "Large 2" });
  expect(modelMarkLabel("Codestral 25.01", "custom")).toEqual({ mark: "mistral", label: "Codestral 25.01" });
  expect(modelMarkLabel("open-mixtral-8x22b", "mistral")).toEqual({ mark: "mistral", label: "open-mixtral-8x22b" });
  // A compatible endpoint never decides the maker alone.
  expect(modelMarkLabel("Hermes 4", "open_ai_compatible")).toEqual({ mark: null, label: "Hermes 4" });
});

test("Cursor and Devin house models need their own provider", () => {
  expect(modelMarkLabel("composer-1", "cursor")).toEqual({ mark: "cursor", label: "composer-1" });
  expect(modelMarkLabel("Devin 2", "devin")).toEqual({ mark: "devin", label: "Devin 2" });
  expect(modelMarkLabel("SWE-1.5", "windsurf")).toEqual({ mark: "devin", label: "SWE-1.5" });
  expect(modelMarkLabel("Composer 1")).toEqual({ mark: null, label: "Composer 1" });
  expect(modelMarkLabel("SWE-1.5", "cursor")).toEqual({ mark: null, label: "SWE-1.5" });
});

test("unknown vendors keep the full name without a mark", () => {
  expect(modelMarkLabel("Mystery", "acme")).toEqual({ mark: null, label: "Mystery" });
  // Clients are not model vendors.
  expect(modelMarkLabel("Big Pickle", "opencode")).toEqual({ mark: null, label: "Big Pickle" });
  expect(modelMarkLabel("Claude")).toEqual({ mark: null, label: "Claude" });
});

test("a vendor word mid-string or inside another word is not a match", () => {
  expect(modelMarkLabel("Distilled Claude Opus")).toEqual({ mark: null, label: "Distilled Claude Opus" });
  expect(modelMarkLabel("Claudette 2")).toEqual({ mark: null, label: "Claudette 2" });
  expect(modelMarkLabel("CodeLlama 34B")).toEqual({ mark: null, label: "CodeLlama 34B" });
});

test("the name's maker word wins over a provider that disagrees", () => {
  expect(modelMarkLabel("Claude Opus 4.7", "openai")).toEqual({ mark: "claude", label: "Opus 4.7" });
  expect(modelMarkLabel("claude-sonnet-4-5", "google-antigravity")).toEqual({ mark: "claude", label: "sonnet-4-5" });
  expect(modelMarkLabel("Llama 4 Maverick", "google")).toEqual({ mark: "meta", label: "Maverick 4" });
});

test("multi-vendor channels never decide on their own", () => {
  for (const channel of ["google-antigravity", "google-vertex", "github-copilot", "openrouter", "amazon-bedrock", "cursor", "open_ai_compatible"]) {
    expect(modelMarkLabel("Gemma 3", channel)).toEqual({ mark: null, label: "Gemma 3" });
  }
  // Gateways and routers name no vendor, so the name's vendor word decides.
  expect(modelMarkLabel("Claude Opus 4.7", "noli-gateway")).toEqual({ mark: "claude", label: "Opus 4.7" });
});

test("raw ids keep their own order unless only named words follow the version", () => {
  expect(modelMarkLabel("grok-4.20-0309-reasoning", "xai")).toEqual({ mark: "grok", label: "4.20-0309-reasoning" });
  expect(modelMarkLabel("gpt-5-4", "openai")).toEqual({ mark: "openai", label: "5-4" });
  expect(modelMarkLabel("claude-opus-4-7", "anthropic")).toEqual({ mark: "claude", label: "opus-4-7" });
  expect(modelMarkLabel("gpt-6.1-sol", "openai")).toEqual({ mark: "openai", label: "sol 6.1" });
  expect(modelMarkLabel("gemini-2.5-flash", "google")).toEqual({ mark: "gemini", label: "flash 2.5" });
  expect(modelMarkLabel("llama-3.3-70b", "meta")).toEqual({ mark: "meta", label: "3.3-70b" });
  expect(modelMarkLabel("llama-4-maverick-17b", "meta")).toEqual({ mark: "meta", label: "maverick 4 17b" });
});

test("modelIdentity: the serving channel picks Codex or OpenAI for the same GPT model", () => {
  const sol = { name: "GPT-6.2 Sol", provider: "OpenAI" };
  expect(modelIdentity({ ...sol, id: "noli-codex/gpt-6.2-sol" })).toEqual({ mark: "codex", short: "Sol 6.2", full: "GPT-6.2 Sol" });
  expect(modelIdentity({ ...sol, id: "noli-openai-responses/gpt-6.2-sol" })).toEqual({ mark: "openai", short: "Sol 6.2", full: "GPT-6.2 Sol" });
  expect(modelIdentity({ id: "gpt-6.2-sol", name: "GPT-6.2 Sol", provider: "openai-codex" })).toEqual({ mark: "codex", short: "Sol 6.2", full: "GPT-6.2 Sol" });
});

test("modelIdentity: Claude models carry the Claude mark on every channel", () => {
  const opus = { name: "Claude Opus 5.5", provider: "Anthropic" };
  expect(modelIdentity({ ...opus, id: "noli-anthropic/claude-opus-5-5" })).toEqual({ mark: "claude", short: "Opus 5.5", full: "Claude Opus 5.5" });
  expect(modelIdentity({ ...opus, id: "noli-role-64656661756c74/claude-opus-5-5" })).toEqual({ mark: "claude", short: "Opus 5.5", full: "Claude Opus 5.5" });
  // A Claude Code quick pick without a name.
  expect(modelIdentity({ id: "default", provider: "anthropic" })).toEqual({ mark: "claude", short: "default", full: "default" });
});

test("modelIdentity: unknown makers show the full name and no mark", () => {
  expect(modelIdentity({ id: "noli-openai-chat/hermes-4", name: "Hermes 4", provider: "OpenAI compatible" })).toEqual({ mark: null, short: "Hermes 4", full: "Hermes 4" });
  expect(modelIdentity({ id: "openrouter/mystery", name: "Mystery", provider: "Anthropic, OpenAI" })).toEqual({ mark: null, short: "Mystery", full: "Mystery" });
  expect(modelIdentity({ id: "" })).toEqual({ mark: null, short: "", full: "" });
});

test("modelIdentity: raw child ids let the maker word outrank the channel; unmarked ids stay whole", () => {
  expect(modelIdentity({ id: "noli-anthropic/claude-opus-5-5" })).toEqual({ mark: "claude", short: "opus-5-5", full: "noli-anthropic/claude-opus-5-5" });
  expect(modelIdentity({ id: "noli-codex/gpt-6.1-sol" })).toEqual({ mark: "codex", short: "sol 6.1", full: "noli-codex/gpt-6.1-sol" });
  expect(modelIdentity({ id: "openai/o3" })).toEqual({ mark: "openai", short: "o3", full: "openai/o3" });
  expect(modelIdentity({ id: "noli-codex/new-model" })).toEqual({ mark: "codex", short: "new-model", full: "noli-codex/new-model" });
  expect(modelIdentity({ id: "openrouter/hermes-3" })).toEqual({ mark: null, short: "openrouter/hermes-3", full: "openrouter/hermes-3" });
  // With no maker in the name or the id's channel, the catalog family is the fallback.
  expect(modelIdentity({ id: "noli-openai-chat/o3", name: "o3", provider: "openai" })).toEqual({ mark: "openai", short: "o3", full: "o3" });
});

test("markFor: models and products get Claude or Codex, vendors get Anthropic or OpenAI", () => {
  expect(markFor({ kind: "model", id: "noli-codex/gpt-6.2-sol", name: "GPT-6.2 Sol", provider: "OpenAI" })).toBe("codex");
  expect(markFor({ kind: "model", id: "noli-openai-responses/gpt-6.2-sol", name: "GPT-6.2 Sol", provider: "OpenAI" })).toBe("openai");
  expect(markFor({ kind: "model", id: "noli-anthropic/claude-opus-5-5", name: "Claude Opus 5.5", provider: "Anthropic" })).toBe("claude");
  expect(markFor({ kind: "model", id: "x/mystery", name: "Mystery", provider: "acme" })).toBeNull();
  for (const provider of ["claude", "anthropic"]) expect(markFor({ kind: "product", provider })).toBe("claude");
  for (const provider of ["codex", "codex_device", "noli-codex", "openai-codex", "open_ai"]) expect(markFor({ kind: "product", provider })).toBe("codex");
  for (const provider of ["anthropic", "Anthropic", "claude"]) expect(markFor({ kind: "vendor", provider })).toBe("anthropic");
  for (const provider of ["open_ai", "OpenAI", "openai", "codex"]) expect(markFor({ kind: "vendor", provider })).toBe("openai");
  for (const [provider, mark] of [
    ["gemini", "gemini"], ["Google Gemini", "gemini"], ["gemini_cli", "gemini"], ["antigravity", "antigravity"],
    ["xai", "grok"], ["kimi", "kimi"], ["meta", "meta"], ["devin", "devin"], ["cursor", "cursor"],
    ["opencode", "opencode"], ["opencode_go", "opencode"], ["OpenCode Go · subscription", "opencode"],
    ["qwen", "qwen"], ["deepseek", "deepseek"], ["mistral", "mistral"],
    ["open_ai_compatible", "endpoint"], ["OpenAI compatible", "endpoint"], ["custom", "endpoint"],
  ] as const) {
    expect(markFor({ kind: "vendor", provider })).toBe(mark);
    // Only Anthropic and OpenAI have a separate product mark.
    expect(markFor({ kind: "product", provider })).toBe(mark);
  }
  expect(markFor({ kind: "vendor", provider: "acme" })).toBeNull();
});
