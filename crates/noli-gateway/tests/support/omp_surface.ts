// Process fixture only: HTTP is served and recorded by Rust MockUpstream.
import { createHash } from "node:crypto";
import { readFile, readdir } from "node:fs/promises";
import { join } from "node:path";
import type { AssistantMessage, Context, ImageContent, OpenAIResponsesHistoryPayload, OptionsForApi, ToolCall } from "@oh-my-pi/pi-ai";

// Runtime imports intentionally select the opt-in SDK installation, not this
// checkout or the operator's active OMP distribution.

const [sdkRoot, baseUrl, api] = process.argv.slice(2);
const origin = new URL(baseUrl).origin;
if (new URL(baseUrl).hostname !== "127.0.0.1") throw new Error("Recorder requires loopback");
const nativeFetch = globalThis.fetch;
let denied = 0;
const guardedFetch = (input: Parameters<typeof fetch>[0], init?: Parameters<typeof fetch>[1]) => {
  const url = new URL(typeof input === "string" || input instanceof URL ? input : input.url);
  if (url.origin !== origin) {
    denied++;
    throw new Error("Recorder denied non-mock egress");
  }
  return nativeFetch(input, { ...init, redirect: "error" });
};
globalThis.fetch = guardedFetch as typeof fetch;
// None of these captures opts into WS. Fail closed if a provider tries it anyway.
const deniedWebSocket = new Proxy(WebSocket, { construct() { throw new Error("Unscripted WebSocket denied"); } });
globalThis.WebSocket = deniedWebSocket;
try { await fetch("https://example.invalid/egress-control"); } catch {}
if (denied !== 1) throw new Error("Egress guard failed its positive control");
const resolve = (name: string) => Bun.resolveSync(name, sdkRoot);
const { setTransports } = await import(resolve("@oh-my-pi/pi-utils/logger"));
setTransports({ file: false, console: false });
const { getBundledModel } = await import(resolve("@oh-my-pi/pi-catalog/models"));
const versions: Record<string, string> = {};
const digests: Record<string, string> = {};
const treeDigests: Record<string, string> = {};
for (const name of ["pi-coding-agent", "pi-ai", "pi-agent-core", "pi-catalog"]) {
  const packageRoot = join(sdkRoot, "node_modules", "@oh-my-pi", name);
  const bytes = await readFile(join(packageRoot, "package.json"));
  const pkg: unknown = JSON.parse(bytes.toString());
  if (!pkg || typeof pkg !== "object" || !("version" in pkg) || pkg.version !== "18.8.2") throw new Error(`Wrong ${name} version`);
  versions[name] = pkg.version;
  digests[name] = createHash("sha256").update(bytes).digest("hex");
  const hash = createHash("sha256");
  async function hashDirectory(directory: string) {
    for (const entry of (await readdir(join(packageRoot, directory), { withFileTypes: true })).sort((left, right) => left.name.localeCompare(right.name, "en"))) {
      if (entry.name === "node_modules") continue;
      const relative = join(directory, entry.name);
      if (entry.isDirectory()) await hashDirectory(relative);
      else if (entry.isFile()) hash.update(relative).update("\0").update(await readFile(join(packageRoot, relative))).update("\0");
      else throw new Error("Unexpected link in SDK package tree");
    }
  }
  await hashDirectory("");
  treeDigests[name] = hash.digest("hex");
}
const lockDigest = createHash("sha256").update(await readFile(join(sdkRoot, "bun.lock"))).digest("hex");
const isGoogle = ["google-generative-ai", "google-gemini-cli", "google-vertex"].includes(api);
const wireApi = isGoogle ? "google-generative-ai" : ["openrouter", "devin-agent"].includes(api) ? "openai-completions" : api === "responses-compact" ? "openai-responses" : api;
const source = wireApi === "anthropic-messages" ? ["anthropic", "claude-sonnet-4-5"] : isGoogle ? ["google", "gemini-2.5-pro"] : wireApi === "openai-codex-responses" ? ["openai-codex", "gpt-6.1-sol"] : ["openai", "gpt-5.4"];
const bundled = getBundledModel(...source);
if (!bundled) throw new Error(`Missing bundled model ${source.join("/")}`);
const model = structuredClone(bundled);
model.api = wireApi;
model.baseUrl = baseUrl + (isGoogle ? "/v1beta" : wireApi === "anthropic-messages" ? "" : wireApi === "openai-codex-responses" ? "/codex" : "/v1");
if (["openrouter", "devin-agent", "google-gemini-cli", "google-vertex"].includes(api)) model.provider = `noli-${api}`;
const providers: Record<string, [string, string]> = {
  "anthropic-messages": ["anthropic", "streamAnthropic"],
  "openai-completions": ["openai-completions", "streamOpenAICompletions"],
  "openai-responses": ["openai-responses", "streamOpenAIResponses"],
  "openai-codex-responses": ["openai-codex-responses", "streamOpenAICodexResponses"],
  "google-generative-ai": ["google", "streamGoogle"],
};
const [module, entry] = providers[wireApi];
const stream = (await import(resolve(`@oh-my-pi/pi-ai/providers/${module}`)))[entry];
const image: ImageContent = { type: "image", mimeType: "image/png", data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=" };
const context: Context = {
  systemPrompt: "You are a loopback protocol recorder. Use the inspect tool, then report the result.",
  messages: [{ role: "user", content: [{ type: "text", text: "Inspect the attached pixel twice." }, image], timestamp: 1700000000000 }],
  tools: [{ name: "inspect", description: "Inspect a fixture pixel", parameters: { type: "object", properties: { label: { type: "string" } }, required: ["label"], additionalProperties: false } }],
};
const options: OptionsForApi<"anthropic-messages"> & OptionsForApi<"openai-responses"> & OptionsForApi<"openai-codex-responses"> & OptionsForApi<"google-generative-ai"> = {
  apiKey: "noli-loopback-recorder-not-a-provider-credential",
  fetch: guardedFetch,
  sessionId: "recorder-session-1",
  promptCacheKey: "recorder-session-1",
  providerSessionState: new Map(),
  maxTokens: 4096,
  reasoning: "medium",
  thinkingEnabled: true,
  thinkingBudgetTokens: 1024,
  thinking: { enabled: true, budgetTokens: 1024 },
  cacheRetention: "long",
  includeEncryptedReasoning: true,
  statefulResponses: false,
  preferWebsockets: false,
  toolChoice: "auto",
  signal: AbortSignal.timeout(20_000),
};
const results: AssistantMessage[] = [];
const eventTypes: string[][] = [];
async function turn() {
  const events: string[] = [];
  const response = stream(model, context, options);
  for await (const event of response) events.push(event.type);
  const result = await response.result();
  if (["error", "aborted"].includes(result.stopReason)) throw new Error(`${api}: ${result.errorMessage ?? result.stopReason}`);
  eventTypes.push(events);
  results.push(result);
  context.messages.push(result);
  return result;
}
let compact: { replacementHistory: Record<string, unknown>[]; compactionItem: Record<string, unknown> } | undefined;
if (api === "responses-compact") {
  const corePath = join(sdkRoot, "node_modules/@oh-my-pi/pi-agent-core/src/compaction/openai.ts");
  const { requestOpenAiRemoteCompaction, buildOpenAiNativeHistory } = await import(corePath);
  await turn();
  compact = await requestOpenAiRemoteCompaction(model, options.apiKey, buildOpenAiNativeHistory(context.messages, model), "Retain the pixel observation and opaque reasoning state.", options.signal, { fetch: guardedFetch, sessionId: options.sessionId, providerSessionState: options.providerSessionState });
  // Feed the provider-native replacement history through the SDK's real replay seam.
  const history: OpenAIResponsesHistoryPayload = { type: "openaiResponsesHistory", provider: model.provider, items: compact!.replacementHistory };
  context.messages = [{ role: "assistant", content: [{ type: "text", text: "Compacted fixture context." }], api: model.api, provider: model.provider, model: model.id, usage: results[0].usage, stopReason: "stop", timestamp: 1700000000001, providerPayload: history }, { role: "user", content: "Continue after remote compaction.", timestamp: 1700000000002 }];
  await turn();
} else {
  const first = await turn();
  const calls = first.content.filter((part: AssistantMessage["content"][number]): part is ToolCall => part.type === "toolCall");
  if (calls.length !== 2) throw new Error(`${api}: expected two actual SDK-parsed tool calls, got ${calls.length}`);
  for (const call of calls) context.messages.push({ role: "toolResult", toolCallId: call.id, toolName: call.name, content: [{ type: "text", text: `Observed ${call.arguments.label}.` }, image], isError: false, timestamp: 1700000000001 });
  options.reasoning = "high";
  await turn();
}
if (denied !== 1) throw new Error("SDK attempted non-mock egress");
// Only synthetic SDK outputs leave the isolated child. Rust redacts transport headers.
console.log(JSON.stringify({ versions, packageManifestSha256: digests, packageTreeSha256: treeDigests, lockSha256: lockDigest, bun: Bun.version, api, wireApi, sourceModel: source.join("/"), binding: api === wireApi ? "native-sdk" : api === "responses-compact" ? "core-remote-compaction" : "explicit-supported-surface-projection", bridge: "not-loaded; #74a registration is separately gated", eventTypes, results, compact, egressPositiveControl: true }));
