// Real SDK cache-control regression; synthetic credentials/history, no network.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import type { Context } from "@oh-my-pi/pi-ai";
import type { ModelRegistry as Registry } from "@oh-my-pi/pi-coding-agent/config/model-registry";

const [root] = process.argv.slice(2);
const { provider, responses } = JSON.parse(await Bun.stdin.text());
const resolve = (name: string) => Bun.resolveSync(name, root);
assert.equal(JSON.parse(await readFile(resolve("@oh-my-pi/pi-ai/package.json"), "utf8")).version, "18.12.6", "use the explicitly selected parity SDK");
globalThis.fetch = (() => { throw new Error("Cache consumer forbids network access"); }) as typeof fetch;
globalThis.WebSocket = new Proxy(WebSocket, { construct() { throw new Error("Cache consumer forbids WebSocket access"); } });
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
const captures: string[] = [];
async function turn(registry: Registry, context: Context, first: boolean, reasoning: "medium" | "high" = "medium", cacheRetention?: "long" | "short" | "none") {
  const model = registry.find("noli-anthropic", provider.models[0].id);
  assert(model);
  const before = captures.length;
  const result = await streamSimple(model, context, {
    apiKey: "synthetic-local-token", reasoning, cacheRetention, maxTokens: 4096,
    sessionId: "11111111-2222-4333-8444-555555555555", providerSessionState: new Map(),
    signal: AbortSignal.timeout(15000),
    fetch: async (url: string, init: RequestInit) => {
      assert.equal(new URL(url).origin, "http://127.0.0.1:1");
      assert.equal(new URL(url).pathname, "/v1/messages");
      captures.push(await new Response(init.body).text());
      const wire = responses[first ? "first" : "second"].map((event: {type: string}) => `event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`).join("");
      return new Response(wire, { headers: { "content-type": "text/event-stream" } });
    },
  }).result();
  assert(!["error", "aborted"].includes(result.stopReason), result.errorMessage);
  assert.equal(captures.length, before + 1);
  return { body: JSON.parse(captures.at(-1)!), result };
}
function markers(body: any): any[] {
  return [...(body.tools ?? []), ...(body.system ?? []), ...body.messages.flatMap((message: any) => Array.isArray(message.content) ? message.content : [])]
    .flatMap((block: any) => block.cache_control ? [block.cache_control] : []);
}
const cachedTools = (body: any) => body.tools.filter((tool: any) => !tool.defer_loading);
try {
  const current = registry(provider);
  for (const retention of ["long", "short", "none", undefined] as const) {
    const { body } = await turn(current, initial(), true, "medium", retention);
    if (retention === "none") assert.deepEqual(markers(body), []);
    else {
      assert(markers(body).length > 0, "cache breakpoints must exist");
      assert(markers(body).every(marker => marker.ttl === (retention === "short" ? undefined : "1h")), `retention ${retention ?? "auto"} must be honored`);
    }
  }
  for (const legacy of [false, true]) {
    const config = structuredClone(provider);
    if (legacy) for (const key of ["supportsLongCacheRetention", "supportsMidConversationSystem", "supportsMidConversationToolChanges", "supportsPerMessageEffort"]) delete config.models[0].compat[key];
    let context = initial();
    const first = await turn(registry(config), context, true);
    context.messages.push(first.result);
    const calls = first.result.content.filter((block: {type: string}) => block.type === "toolCall");
    assert.equal(calls.length, 2);
    for (const call of calls) context.messages.push({ role: "toolResult", toolCallId: call.id, toolName: call.name, content: [{ type: "text", text: "Fixture inspected." }], isError: false, timestamp: 1700000001000 });
    context = JSON.parse(JSON.stringify(context));
    const baseline = await turn(current, context, false);
    context.messages.push(baseline.result, { role: "user", content: "Continue with another tool and higher effort.", timestamp: 1700000002000 });
    context.tools!.push({ name: "second", description: "Second fixture tool", parameters: { type: "object", properties: {} } });
    const changed = await turn(current, context, false, "high");
    assert.deepEqual(cachedTools(changed.body), cachedTools(baseline.body), "adding a tool must preserve the cached tools prefix");
    assert.deepEqual(changed.body.output_config, baseline.body.output_config, "effort changes must preserve the top-level baseline");
    assert(changed.body.messages.some((message: any) => message.role === "system" && message.output_config?.effort === "high"));
    assert(changed.body.messages.some((message: any) => message.role === "system" && message.content.some((block: any) => block.type === "tool_addition")));
    assert.equal(changed.body.messages[1].content[0].signature, "fixture-anthropic-signature");
    context.messages.push(changed.result, { role: "user", content: "Continue after resuming.", timestamp: 1700000003000 });
    context = JSON.parse(JSON.stringify(context));
    const resumed = await turn(registry(provider), context, false, "high");
    assert.deepEqual(cachedTools(resumed.body), cachedTools(baseline.body));
    assert.deepEqual(resumed.body.output_config, baseline.body.output_config);
    assert.deepEqual(resumed.body.messages.filter((message: any) => message.role === "system"), changed.body.messages.filter((message: any) => message.role === "system"));
    context.messages.push(resumed.result, { role: "user", content: "Remove the first tool.", timestamp: 1700000004000 });
    // Agent.prepareProviderCall retains retired definitions in inactiveTools.
    // Without them the SDK must rebuild the declaration rather than invent one.
    const allTools = context.tools!;
    context.inactiveTools = allTools.filter(tool => tool.name === "inspect");
    context.tools = allTools.filter(tool => tool.name !== "inspect");
    const removed = await turn(current, context, false, "high");
    assert.deepEqual(cachedTools(removed.body), cachedTools(baseline.body), "retiring a tool must preserve the cached prefix");
    const earlierControls = resumed.body.messages.filter((message: any) => message.role === "system");
    const removalControls = removed.body.messages.filter((message: any) => message.role === "system");
    assert.deepEqual(removalControls.slice(0, earlierControls.length), earlierControls);
    assert(removalControls.slice(earlierControls.length).flatMap((message: any) => message.content).some((block: any) => block.type === "tool_removal"));
    context.messages.push(removed.result, { role: "user", content: "Restore the first tool.", timestamp: 1700000005000 });
    context.tools = allTools;
    delete context.inactiveTools;
    const restored = await turn(current, context, false, "high");
    assert.deepEqual(cachedTools(restored.body), cachedTools(baseline.body));
    const restorationControls = restored.body.messages.filter((message: any) => message.role === "system");
    assert.deepEqual(restorationControls.slice(0, removalControls.length), removalControls);
    assert(restorationControls.slice(removalControls.length).flatMap((message: any) => message.content).some((block: any) => block.type === "tool_addition"));
  }
  console.log(JSON.stringify(captures));
} finally {
  auth.close();
}
