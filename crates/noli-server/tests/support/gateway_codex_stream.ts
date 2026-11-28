// Consume the real loopback listener with the certified Codex WebSocket client.
// Capabilities arrive only on stdin; neither credentials nor provider bodies log.
import { readFile } from "node:fs/promises";
import { join } from "node:path";

const [root] = process.argv.slice(2);
const ai = join(root, "node_modules/@oh-my-pi/pi-ai");
const version = JSON.parse(await readFile(join(ai, "package.json"), "utf8")).version;
if (version !== "18.8.7") throw new Error("Expected certified SDK 18.8.7");
// The SDK installation is selected by the caller at runtime, not this checkout.
const { setTransports } = await import(Bun.resolveSync("@oh-my-pi/pi-utils/logger", root));
setTransports({ file: false, console: false });
const { buildModel } = await import(Bun.resolveSync("@oh-my-pi/pi-catalog/build", root));
const { streamOpenAICodexResponses, getOpenAICodexTransportDetails } = await import(join(ai, "src/providers/openai-codex-responses.ts"));
const config = JSON.parse(await Bun.stdin.text());
const model = buildModel({
  id: "gpt-5.4", name: "Gateway sequence fixture", provider: "noli-fixture",
  api: "openai-codex-responses", baseUrl: config.base_url, reasoning: true,
  input: ["text"], cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
  contextWindow: 8192, maxTokens: 512,
});
const providerSessionState = new Map();
const options = {
  apiKey: config.token, sessionId: "gateway-sequence-fixture", providerSessionState,
  preferWebsockets: true, signal: AbortSignal.timeout(10_000),
  fetch: async () => { throw new Error("Unexpected HTTP replay"); },
};
const results = [];
for (const expected of config.expected) {
  const events = streamOpenAICodexResponses(model, {
    messages: [{ role: "user", content: "Inspect the fixture", timestamp: Date.now() }],
  }, options);
  let toolEnds = 0;
  let terminals = 0;
  for await (const event of events) {
    if (event.type === "toolcall_end") toolEnds++;
    if (event.type === "done" || event.type === "error") terminals++;
  }
  const result = await events.result();
  if (toolEnds !== 1 || terminals !== 1) throw new Error(`Tool/terminal cardinality changed: ${toolEnds}/${terminals}`);
  if (expected === "regression") {
    if (result.stopReason !== "error" || !result.errorMessage?.includes("sequence_number 0 regressed below 8")) throw new Error("Did not reproduce native sequence regression");
  } else if (expected === "error") {
    if (result.stopReason !== "error" || !result.errorMessage?.includes("upstream error 400") || result.errorMessage?.includes("regressed")) throw new Error("Substantive terminal error was lost");
  } else {
    if (result.stopReason !== "toolUse" || result.responseId !== expected) throw new Error("Native response identity/terminal changed");
    const thinking = result.content.find(block => block.type === "thinking");
    const tool = result.content.find(block => block.type === "toolCall");
    if (thinking?.thinking !== "Inspect carefully" || tool?.name !== "inspect" || tool?.arguments?.path !== "src") throw new Error("Reasoning/tool content changed");
    if (!JSON.stringify(result).includes("fixture-encrypted-reasoning")) throw new Error("Native encrypted reasoning was lost");
  }
  const transport = getOpenAICodexTransportDetails(model, options);
  if (transport.lastTransport !== "websocket" || transport.fallbackCount !== 0) throw new Error("Unexpected transport fallback");
  results.push({ stop: result.stopReason, toolEnds, terminals });
}
for (const state of providerSessionState.values()) state.releaseSession?.(options.sessionId);
console.log(JSON.stringify({ sdk: version, results }));
