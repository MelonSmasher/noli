// Opt-in native SDK18.8.9 consumer. Only synthetic loopback capabilities enter
// via stdin; all state lives in an isolated HOME and external egress is denied.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

interface UserMessage { role: "user"; content: { type: "text"; text: string }[]; timestamp: number }
interface ToolCall { type: "toolCall"; id: string; name: string; arguments: Record<string, unknown> }
interface Answer { role: "assistant"; content: ({ type: "text"; text: string } | ToolCall | { type: "thinking"; thinking: string; thinkingSignature?: string })[]; stopReason: string; responseId?: string }
interface ToolResult { role: "toolResult"; toolCallId: string; toolName: string; content: { type: "text"; text: string }[]; isError: boolean; timestamp: number }
interface Session { close(): void }
interface SteeringClaim { messages: UserMessage[]; accept(): void; reject(): void }
interface Steering { wait(signal: AbortSignal): Promise<void>; claim(): Promise<SteeringClaim | undefined> }

const [root] = process.argv.slice(2);
const parsed: unknown = JSON.parse(await Bun.stdin.text());
assert.equal(typeof root, "string");
assert(parsed !== null && typeof parsed === "object" && "home" in parsed && typeof parsed.home === "string" && "base_url" in parsed && typeof parsed.base_url === "string" && "token" in parsed && typeof parsed.token === "string" && "lite" in parsed && typeof parsed.lite === "boolean", "invalid synthetic runtime config");
const scenario = "scenario" in parsed ? parsed.scenario : "sessions";
assert(scenario === "sessions" || scenario === "steering-refusal" || scenario === "diagnostic" || scenario === "upstream-close", "invalid synthetic scenario");
const config = { home: parsed.home, base_url: parsed.base_url, token: parsed.token, lite: parsed.lite, scenario };
const origin = new URL(config.base_url);
assert.equal(origin.protocol, "http:");
assert.equal(origin.hostname, "127.0.0.1");
const path = process.env.PATH;
for (const key of Object.keys(process.env)) delete process.env[key];
Object.assign(process.env, { PATH: path, HOME: config.home, TMPDIR: config.home, XDG_CONFIG_HOME: config.home, XDG_CACHE_HOME: config.home, XDG_DATA_HOME: config.home, PI_CODING_AGENT_DIR: config.home, PI_CODEX_WEBSOCKET: "1", PI_CODEX_MAX_RETRIES: "0", NO_COLOR: "1" });
let denied = 0;
const nativeFetch = globalThis.fetch;
globalThis.fetch = Object.assign(async (input: Parameters<typeof fetch>[0], init?: Parameters<typeof fetch>[1]) => {
  const url = new URL(input instanceof Request ? input.url : String(input));
  if (url.origin !== origin.origin) { denied++; throw new Error("External fetch denied"); }
  return nativeFetch(input, init);
}, { preconnect() {}, clearPreconnect() {} }) as typeof fetch;
const NativeWS = globalThis.WebSocket;
let connections = 0;
globalThis.WebSocket = class extends NativeWS {
  constructor(...args: ConstructorParameters<typeof NativeWS>) {
    if (new URL(String(args[0])).origin !== origin.origin.replace("http:", "ws:")) { denied++; throw new Error("External WebSocket denied"); }
    connections++;
    super(...args);
  }
};
await assert.rejects(fetch("https://egress.invalid"));
assert.throws(() => new WebSocket("wss://egress.invalid"));
assert.equal(denied, 2);
const ai = join(root, "node_modules/@oh-my-pi/pi-ai");
const pkg: unknown = JSON.parse(await readFile(join(ai, "package.json"), "utf8"));
assert(pkg !== null && typeof pkg === "object" && "version" in pkg && pkg.version === "18.8.9", "Expected certified SDK18.8.9");
const version = pkg.version;
// Imports are runtime-selected from the explicitly supplied immutable SDK root.
const { setTransports } = await import(Bun.resolveSync("@oh-my-pi/pi-utils/logger", root));
setTransports({ file: false, console: false });
const { buildModel } = await import(Bun.resolveSync("@oh-my-pi/pi-catalog/build", root));
const { streamOpenAICodexResponses, getOpenAICodexTransportDetails } = await import(pathToFileURL(join(ai, "src/providers/openai-codex-responses.ts")).href);
const model = buildModel({ id: "gpt-5.4", name: "Synthetic native session fixture", api: "openai-codex-responses", provider: "noli-codex", baseUrl: config.base_url, reasoning: false, input: ["text"], contextWindow: 272000, maxTokens: 16384, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, preferWebsockets: true, useResponsesLite: config.lite, compat: { supportsSteering: true } });
assert.equal(model.compat.supportsSteering, true);
const state = new Map<string, Session>();
const messages: (UserMessage | Answer | ToolResult)[] = [{ role: "user", content: [{ type: "text", text: "first synthetic turn" }], timestamp: 1 }];
const systemPrompt = ["Synthetic local fixture"];
const tools = [{ name: "inspect", description: "Synthetic tool", parameters: { type: "object", properties: {}, additionalProperties: false } }];
const wire: { type: string; id?: string }[] = [];
let trigger: (() => void) | undefined;
let accepted = 0, rejected = 0;
const options = {
  apiKey: config.token, sessionId: "synthetic-native-session", providerSessionState: state, preferWebsockets: true,
  maxRetries: 0, signal: AbortSignal.timeout(20000),
  responsesLite: config.lite,
  onSseEvent(event: { data: string }) {
    if (event.data === "[DONE]") return;
    const value: unknown = JSON.parse(event.data);
    assert(value !== null && typeof value === "object" && "type" in value && typeof value.type === "string", "invalid native runtime frame");
    const response = "response" in value ? value.response : undefined;
    const id = response !== null && typeof response === "object" && "id" in response && typeof response.id === "string" ? response.id : undefined;
    wire.push({ type: value.type, id });
    if (value.type === "response.created" && (id === "resp-delta" || id === "resp-tool")) trigger?.();
    if (config.scenario === "steering-refusal" && value.type === "response.created") trigger?.();
    if (config.scenario === "steering-refusal" && value.type === "error") {
      assert("code" in value && value.code === "unsupported_native_inflight_message", "socket must receive its steering-refusal control code");
      assert(!event.data.includes("private"), "provider details must be redacted");
    }
  },
};
function steering(message: UserMessage): Steering {
  let pending = false, claimed = false, ready: (() => void) | undefined;
  trigger = () => { pending = true; ready?.(); };
  return {
    wait(signal: AbortSignal) { return pending ? Promise.resolve() : new Promise<void>(resolve => { ready = resolve; signal.addEventListener("abort", () => resolve(), { once: true }); }); },
    async claim() { if (!pending || claimed) return undefined; claimed = true; pending = false; return { messages: [message], accept() { accepted++; }, reject() { rejected++; } }; },
  };
}
async function turn(liveSteering?: Steering): Promise<Answer> {
  const stream = streamOpenAICodexResponses(model, { systemPrompt, messages, tools }, { ...options, liveSteering });
  let terminals = 0;
  for await (const event of stream) {
    if (event.type === "error") throw new Error(event.error.errorMessage);
    if (event.type === "done") terminals++;
  }
  assert.equal(terminals, 1);
  const answer = await stream.result();
  const transport = getOpenAICodexTransportDetails(model, options);
  assert.equal(transport.lastTransport, "websocket");
  assert.equal(transport.fallbackCount, 0);
  return answer;
}
function text(answer: Answer, expected: string) {
  assert.equal(answer.stopReason, "stop");
  assert(answer.content.some(block => block.type === "text" && block.text.includes(expected)));
}
try {
  if (config.scenario === "diagnostic") {
    const stream = streamOpenAICodexResponses(model, { systemPrompt, messages, tools }, options);
    let errors = 0;
    for await (const event of stream) if (event.type === "error") errors++;
    const answer = await stream.result();
    assert.equal(errors, 1);
    assert.equal(answer.stopReason, "error");
    assert(answer.content.some((block: { type: string; text?: string }) => block.type === "text" && block.text === "PARTIAL_DIAGNOSTIC"));
    assert(!JSON.stringify(answer).includes("PRIVATE_CANARY"));
    assert.equal(connections, 1);
    assert.equal(getOpenAICodexTransportDetails(model, options).fallbackCount, 0);
    console.log(JSON.stringify({ sdk: version, client_connections: connections, denied_external_egress: denied, error: answer.errorMessage, partial_history_retained: true }));
  } else if (config.scenario === "upstream-close") {
    const first = await turn(); text(first, "FIRST_COMPLETE");
    // The upstream closed its socket after this turn, taking the store=false
    // chain with it. The SDK still holds the gateway socket and sends a
    // previous_response_id delta; the Gateway must ask for full input instead
    // of failing the turn (#235).
    messages.push(first, { role: "user", content: [{ type: "text", text: "turn after upstream close" }], timestamp: 2 });
    const replayed = await turn(); text(replayed, "REPLAY_COMPLETE");
    assert.equal(connections, 1, "recovery stays on the authenticated ingress socket");
    assert.equal(denied, 2);
    assert.deepEqual(wire.filter(frame => frame.type === "response.created").map(frame => frame.id), ["resp-one", "resp-replay"]);
    console.log(JSON.stringify({ sdk: version, client_connections: connections, denied_external_egress: denied, stale_chain_recovered: true }));
  } else if (config.scenario === "steering-refusal") {
    const draft: UserMessage = { role: "user", content: [{ type: "text", text: "synthetic refused steer" }], timestamp: 2 };
    const began = performance.now();
    await assert.rejects(turn(steering(draft)), /unsupported_native_inflight_message/);
    assert(performance.now() - began < 8000, "a refused steer settles before the ten-second acknowledgement timeout");
    assert.equal(rejected, 1); assert.equal(accepted, 0);
    assert.equal(connections, 1, "the refusal does not replay the response");
    messages.push(draft);
    // The same provider session remembers the unsupported lane. A new source
    // remains unclaimed while a fresh socket consumes ordinary user history.
    const next = await turn(steering({ role: "user", content: [{ type: "text", text: "not claimed live" }], timestamp: 3 }));
    text(next, "REFUSAL_RECOVERY_OK");
    assert.equal(rejected, 1); assert.equal(accepted, 0);
    assert.equal(connections, 2);
    assert.equal(denied, 2);
    assert.deepEqual(wire.filter(frame => frame.type === "response.created").map(frame => frame.id), ["resp-refused", "resp-recovered"]);
    console.log(JSON.stringify({ sdk: version, client_connections: connections, rejected_steers: rejected, accepted_steers: accepted, denied_external_egress: denied, refused_claim_settled: true, subsequent_live_steering_disabled: true }));
  } else {
  const first = await turn(); text(first, "FIRST_COMPLETE");
  const retainedReasoning = first.content.find(block => block.type === "thinking");
  assert(retainedReasoning !== undefined && retainedReasoning.type === "thinking" && typeof retainedReasoning.thinkingSignature === "string", "native SDK must retain opaque reasoning in persisted history");
  const opaque: unknown = JSON.parse(retainedReasoning.thinkingSignature);
  assert(opaque !== null && typeof opaque === "object" && "encrypted_content" in opaque && typeof opaque.encrypted_content === "string", "native history retains upstream encrypted_content");
  messages.push(first, { role: "user", content: [{ type: "text", text: "delta turn" }], timestamp: 2 });
  const deltaSteer: UserMessage = { role: "user", content: [{ type: "text", text: "change delta course" }], timestamp: 3 };
  const delta = await turn(steering(deltaSteer)); text(delta, "DELTA_STEER_STOP");
  assert.equal(accepted, 1);
  messages.push(delta, deltaSteer);
  trigger = undefined;
  const successor = await turn(); text(successor, "STEER_SUCCESSOR_OK");
  messages.push(successor, { role: "user", content: [{ type: "text", text: "tool turn" }], timestamp: 4 });
  const toolSteer: UserMessage = { role: "user", content: [{ type: "text", text: "change tool course" }], timestamp: 5 };
  const toolAnswer = await turn(steering(toolSteer));
  assert.equal(toolAnswer.stopReason, "toolUse");
  const toolCall = toolAnswer.content.find(block => block.type === "toolCall");
  assert(toolCall !== undefined && toolCall.type === "toolCall");
  assert.equal(toolCall.name, "inspect");
  assert.equal(accepted, 2); assert.equal(rejected, 0);
  messages.push(toolAnswer, toolSteer, { role: "toolResult", toolCallId: toolCall.id, toolName: toolCall.name, content: [{ type: "text", text: "synthetic tool result" }], isError: false, timestamp: 6 });
  trigger = undefined;
  const result = await turn(); text(result, "TOOL_CONTINUATION_OK");
  assert.equal(connections, 1);
  messages.push(result, { role: "user", content: [{ type: "text", text: "reopened full history turn" }], timestamp: 7 });
  for (const entry of state.values()) entry.close();
  state.clear();
  const reopened = await turn(); text(reopened, "REOPENED_HISTORY_OK");
  assert.equal(connections, 2, "history reopens on a fresh authenticated ingress socket without native fallback");
  assert.equal(denied, 2);
  assert.deepEqual(wire.filter(frame => frame.type === "response.created").map(frame => frame.id), ["resp-one", "resp-delta", "resp-successor", "resp-tool", "resp-result", "resp-reopened"]);
  console.log(JSON.stringify({ sdk: version, client_connections: connections, accepted_steers: accepted, denied_external_egress: denied, responses: 6, full_history_reconnect: true }));
  }
} finally { for (const entry of state.values()) entry.close(); }
