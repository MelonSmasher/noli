import { expect, test } from "bun:test";
import { modelIdMarkLabel, modelMarkLabel } from "./model-label";
import { PROVIDER_MARKS } from "./provider-marks";

test("every mark the parser returns exists", () => {
  for (const mark of ["anthropic", "openai", "gemini", "grok", "kimi", "meta", "cursor", "devin"] as const) expect(PROVIDER_MARKS[mark]).toBeDefined();
});

test("Anthropic: Claude names keep family and version", () => {
  expect(modelMarkLabel("Claude Opus 4.7")).toEqual({ mark: "anthropic", label: "Opus 4.7" });
  expect(modelMarkLabel("Claude Fable 5.1", "anthropic")).toEqual({ mark: "anthropic", label: "Fable 5.1" });
});

test("OpenAI: GPT names put the family first; prefixless models need the provider", () => {
  expect(modelMarkLabel("GPT-6.1-Sol")).toEqual({ mark: "openai", label: "Sol 6.1" });
  expect(modelMarkLabel("GPT 6.1 Sol")).toEqual({ mark: "openai", label: "Sol 6.1" });
  expect(modelMarkLabel("GPT-5")).toEqual({ mark: "openai", label: "5" });
  expect(modelMarkLabel("GPT-4o")).toEqual({ mark: "openai", label: "4o" });
  expect(modelMarkLabel("o3", "openai")).toEqual({ mark: "openai", label: "o3" });
  expect(modelMarkLabel("codex-mini", "openai-codex")).toEqual({ mark: "openai", label: "codex-mini" });
  expect(modelMarkLabel("gpt-5", "cursor")).toEqual({ mark: "openai", label: "5" });
  expect(modelMarkLabel("o3", "cursor")).toEqual({ mark: null, label: "o3" });
  expect(modelMarkLabel("o3")).toEqual({ mark: null, label: "o3" });
});

test("Google: Gemini names put the tier first; Gemma needs the provider", () => {
  expect(modelMarkLabel("Gemini 3 Pro")).toEqual({ mark: "gemini", label: "Pro 3" });
  expect(modelMarkLabel("Gemini 2.5 Flash", "google")).toEqual({ mark: "gemini", label: "Flash 2.5" });
  expect(modelMarkLabel("Gemma 3")).toEqual({ mark: null, label: "Gemma 3" });
  expect(modelMarkLabel("Gemma 3", "google")).toEqual({ mark: "gemini", label: "Gemma 3" });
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

test("Cursor and Devin house models need their own provider", () => {
  expect(modelMarkLabel("composer-1", "cursor")).toEqual({ mark: "cursor", label: "composer-1" });
  expect(modelMarkLabel("Devin 2", "devin")).toEqual({ mark: "devin", label: "Devin 2" });
  expect(modelMarkLabel("SWE-1.5", "windsurf")).toEqual({ mark: "devin", label: "SWE-1.5" });
  expect(modelMarkLabel("Composer 1")).toEqual({ mark: null, label: "Composer 1" });
  expect(modelMarkLabel("SWE-1.5", "cursor")).toEqual({ mark: null, label: "SWE-1.5" });
});

test("unknown vendors keep the full name without a mark", () => {
  expect(modelMarkLabel("Mistral Large 2")).toEqual({ mark: null, label: "Mistral Large 2" });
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
  expect(modelMarkLabel("Claude Opus 4.7", "openai")).toEqual({ mark: "anthropic", label: "Opus 4.7" });
  expect(modelMarkLabel("claude-sonnet-4-5", "google-antigravity")).toEqual({ mark: "anthropic", label: "sonnet-4-5" });
  expect(modelMarkLabel("Llama 4 Maverick", "google")).toEqual({ mark: "meta", label: "Maverick 4" });
});

test("multi-vendor channels never decide on their own", () => {
  for (const channel of ["google-antigravity", "google-vertex", "github-copilot", "openrouter", "amazon-bedrock", "cursor"]) {
    expect(modelMarkLabel("Gemma 3", channel)).toEqual({ mark: null, label: "Gemma 3" });
  }
  // Gateways and routers name no vendor, so the name's vendor word decides.
  expect(modelMarkLabel("Claude Opus 4.7", "noli-gateway")).toEqual({ mark: "anthropic", label: "Opus 4.7" });
});

test("raw ids keep their own order unless only named words follow the version", () => {
  expect(modelMarkLabel("grok-4.20-0309-reasoning", "xai")).toEqual({ mark: "grok", label: "4.20-0309-reasoning" });
  expect(modelMarkLabel("gpt-5-4", "openai")).toEqual({ mark: "openai", label: "5-4" });
  expect(modelMarkLabel("claude-opus-4-7", "anthropic")).toEqual({ mark: "anthropic", label: "opus-4-7" });
  expect(modelMarkLabel("gpt-6.1-sol", "openai")).toEqual({ mark: "openai", label: "sol 6.1" });
  expect(modelMarkLabel("gemini-2.5-flash", "google")).toEqual({ mark: "gemini", label: "flash 2.5" });
  expect(modelMarkLabel("llama-3.3-70b", "meta")).toEqual({ mark: "meta", label: "3.3-70b" });
  expect(modelMarkLabel("llama-4-maverick-17b", "meta")).toEqual({ mark: "meta", label: "maverick 4 17b" });
});

test("child model ids: the maker word outranks the channel, unmarked ids stay whole", () => {
  expect(modelIdMarkLabel("noli-anthropic/claude-opus-5-5")).toEqual({ mark: "anthropic", label: "opus-5-5" });
  expect(modelIdMarkLabel("noli-codex/gpt-6.1-sol")).toEqual({ mark: "openai", label: "sol 6.1" });
  expect(modelIdMarkLabel("openai/o3")).toEqual({ mark: "openai", label: "o3" });
  expect(modelIdMarkLabel("openrouter/qwen-3")).toEqual({ mark: null, label: "openrouter/qwen-3" });
});
