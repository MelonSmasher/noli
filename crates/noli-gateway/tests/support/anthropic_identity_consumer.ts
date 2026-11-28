// Opt-in real managed SDK request capture. Only synthetic history/credentials;
// all HTTP is answered in memory and unexpected network/WS fails closed.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import type { Context } from "@oh-my-pi/pi-ai";
import type { ModelRegistry as Registry } from "@oh-my-pi/pi-coding-agent/config/model-registry";

const [root] = process.argv.slice(2);
const { provider, responses } = JSON.parse(await Bun.stdin.text());
const resolve = (name: string) => Bun.resolveSync(name, root);
const manifest = JSON.parse(await readFile(resolve("@oh-my-pi/pi-ai/package.json"), "utf8"));
assert.equal(manifest.version, "18.12.6", "use the explicitly selected parity SDK, not an ambient installation");
globalThis.fetch = (() => { throw new Error("Identity consumer forbids network access"); }) as typeof fetch;
globalThis.WebSocket = new Proxy(WebSocket, { construct() { throw new Error("Identity consumer forbids WebSocket access"); } });
assert.throws(() => fetch("https://example.invalid/egress-control"), /forbids network/);
const { setTransports } = await import(resolve("@oh-my-pi/pi-utils/logger"));
setTransports({ file: false, console: false });
const { AuthStorage } = await import(resolve("@oh-my-pi/pi-ai/auth-storage"));
const { ModelRegistry } = await import(resolve("@oh-my-pi/pi-coding-agent/config/model-registry"));
const { streamSimple } = await import(resolve("@oh-my-pi/pi-ai"));
const auth = await AuthStorage.create(join(process.cwd(), "fixture-auth.db"));
function registry(config: typeof provider) {
  const registry = new ModelRegistry(auth, join(process.cwd(), "models.yml"), {
    ignoreLocalModelConfig: true, cacheDbPath: join(process.cwd(), "models.db"), fetch: globalThis.fetch,
  });
  registry.registerProvider("noli-anthropic", { ...config, baseUrl: "http://127.0.0.1:1", apiKey: "synthetic-local-token" });
  return registry;
}
const initial = (): Context => ({
  systemPrompt: ["Stable caller coding instructions.", "Stable project context."],
  messages: [{ role: "user", content: "Inspect both fixtures.", timestamp: 1700000000000 }],
  tools: [{ name: "inspect", description: "Inspect fixture", parameters: { type: "object", properties: { label: { type: "string" } }, required: ["label"] } }],
});
async function turn(registry: Registry, context: Context, first: boolean) {
  const model = registry.find("noli-anthropic", provider.models[0].id);
  assert(model);
  const captures: string[] = [];
  const events = streamSimple(model, context, {
    apiKey: "synthetic-local-token", reasoning: "medium", maxTokens: 4096,
    sessionId: "11111111-2222-4333-8444-555555555555", providerSessionState: new Map(),
    signal: AbortSignal.timeout(15000),
    fetch: async (url: string, init: RequestInit) => {
      assert.equal(new URL(url).origin, "http://127.0.0.1:1");
      assert.equal(new URL(url).pathname, "/v1/messages");
      captures.push(await new Response(init.body).text());
      const wire = responses[first ? "first" : "second"].map((event: {type: string}) => `event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`).join("");
      return new Response(wire, { headers: { "content-type": "text/event-stream" } });
    },
  });
  const result = await events.result();
  assert(!["error", "aborted"].includes(result.stopReason), result.errorMessage);
  assert.equal(captures.length, 1);
  return { raw: captures[0], result };
}
try {
  // Historical turns were produced with the old projection. Their request-only
  // identity wrapper must not become conversation history requiring migration.
  const legacy = structuredClone(provider);
  delete legacy.models[0].compat.injectClaudeCodeInstruction;
  const oldContext = initial();
  const oldTurn = await turn(registry(legacy), oldContext, true);
  assert(JSON.parse(oldTurn.raw).system.some((block: {text: string}) => block.text.startsWith("x-anthropic-billing-header:")), "positive control must reproduce old SDK identity injection");
  oldContext.messages.push(oldTurn.result);
  const calls = oldTurn.result.content.filter((block: {type: string}) => block.type === "toolCall");
  assert.equal(calls.length, 2);
  for (const call of calls) oldContext.messages.push({ role: "toolResult", toolCallId: call.id, toolName: call.name, content: [{ type: "text", text: "Fixture inspected." }], isError: false, timestamp: 1700000001000 });
  // Serialize/reload old history and create a fresh provider registry as on resume.
  const resumed: Context = JSON.parse(JSON.stringify(oldContext));
  const current = registry(provider);
  const continued = await turn(current, resumed, false);
  resumed.messages.push(continued.result, { role: "user", content: "Continue with this existing chat.", timestamp: 1700000002000 });
  const followup = await turn(current, resumed, false);
  const fresh = await turn(current, initial(), true);
  console.log(JSON.stringify([fresh.raw, continued.raw, followup.raw]));
} finally {
  auth.close();
}
