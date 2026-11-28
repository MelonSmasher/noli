// Real official OMP consumes the gateway projection. Synthetic providers and
// an isolated HOME keep this regression credential-free and loopback-only.
import assert from "node:assert/strict";
import { mkdtemp, mkdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

const sdk = process.argv[2];
assert.ok(sdk, "Explicit official SDK required");
const projection: unknown = JSON.parse(await Bun.stdin.text());
assert.ok(projection && typeof projection === "object" && "providers" in projection);
const providers = projection.providers;
assert.ok(providers && typeof providers === "object");
const scratch = await mkdtemp(join(tmpdir(), "noli-codex-boundary-"));
const home = join(scratch, "home");
const bridge = join(scratch, "bridge");
await mkdir(join(home, ".omp/agent/skills/boundary"), { recursive: true });
await mkdir(bridge);
const planningInstruction = "BOUNDARY_PLANNING_INSTRUCTION";
const handoffInstruction = "BOUNDARY_HANDOFF_INSTRUCTION";
const promoted = `/skill:boundary ${handoffInstruction}`;
const requests: Record<string, unknown>[] = [];
const clientFrames: string[] = [];
const implementationHistory: string[] = [];
let firstResponse = Promise.withResolvers<void>();
let finishFirst: (() => void) | undefined;
let planningCalls = 0;
let implementationCalls = 0;
let sideCalls = 0;
const server = Bun.serve({ hostname: "127.0.0.1", port: 0,
  async fetch(request, server) {
    if (server.upgrade(request)) return;
    assert.ok(new URL(request.url).pathname.endsWith("/messages"));
    const body: unknown = await request.json();
    assert.ok(body && typeof body === "object" && "model" in body && body.model === "claude-opus-5-5" && "messages" in body && Array.isArray(body.messages));
    if ("tools" in body && Array.isArray(body.tools) && body.tools.length > 0) {
      implementationCalls++;
      implementationHistory.push(JSON.stringify(body.messages));
    } else {
      sideCalls++;
    }
    const events = [
      { type: "message_start", message: { id: "implementation", type: "message", role: "assistant", model: body.model, content: [], stop_reason: null, stop_sequence: null, usage: { input_tokens: 100, output_tokens: 0 } } },
      { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
      { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "BOUNDARY_COMPLETE" } },
      { type: "content_block_stop", index: 0 },
      { type: "message_delta", delta: { stop_reason: "end_turn", stop_sequence: null }, usage: { output_tokens: 1 } },
      { type: "message_stop" },
    ];
    return new Response(events.map(event => `event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`).join(""), { headers: { "Content-Type": "text/event-stream" } });
  },
  websocket: {
    message(socket, raw) {
      const body: unknown = JSON.parse(String(raw));
      assert.ok(body && typeof body === "object" && "type" in body && typeof body.type === "string");
      clientFrames.push(body.type);
      if (body.type === "response.steer") {
        socket.send(JSON.stringify({ type: "error", code: "unsupported_native_inflight_message", message: "Native fixture cannot accept live steering", error: { code: "unsupported_native_inflight_message", type: "invalid_request_error" } }));
        return;
      }
      assert.equal(body.type, "response.create");
      assert.ok("input" in body && Array.isArray(body.input));
      requests.push(Object.fromEntries(Object.entries(body)));
      planningCalls++;
      assert.ok(planningCalls <= 2, "no repeated planning or writes after handoff");
      if (planningCalls === 2) {
        assert.equal(JSON.stringify(body.input).split(planningInstruction).length - 1, 1, "steering is injected at the next planning boundary");
      }
      const number = planningCalls;
      const id = `planning-${number}`;
      const send = (event: Record<string, unknown>) => socket.send(JSON.stringify(event));
      const message = { type: "message", id: `msg-${number}`, role: "assistant", status: "completed", content: [{ type: "output_text", text: "Planning", annotations: [] }] };
      send({ type: "response.created", sequence_number: 0, response: { id, model: "gpt-6.1-sol", status: "in_progress", output: [] } });
      send({ type: "response.output_item.added", sequence_number: 1, output_index: 0, item: { ...message, status: "in_progress", content: [] } });
      send({ type: "response.content_part.added", sequence_number: 2, output_index: 0, content_index: 0, part: { type: "output_text", text: "", annotations: [] } });
      send({ type: "response.output_text.delta", sequence_number: 3, output_index: 0, content_index: 0, delta: "Planning" });
      const finish = () => {
        const name = number === 1 ? "todo" : "write";
        const args = number === 1 ? { op: "init", items: ["Write native-boundary.txt"] } : { path: "native-boundary.txt", content: "native write completed once\n" };
        const call = { type: "function_call", id: `fc-${number}`, call_id: `call-${number}`, name, arguments: JSON.stringify(args), status: "completed" };
        send({ type: "response.output_item.done", sequence_number: 4, output_index: 0, item: message });
        send({ type: "response.output_item.added", sequence_number: 5, output_index: 1, item: call });
        send({ type: "response.output_item.done", sequence_number: 6, output_index: 1, item: call });
        send({ type: "response.completed", sequence_number: 7, response: { id, model: "gpt-6.1-sol", status: "completed", output: [message, call], usage: { input_tokens: 100, output_tokens: 1 } } });
      };
      if (number === 1) { finishFirst = finish; firstResponse.resolve(); } else finish();
    },
  },
});
const origin = `http://127.0.0.1:${server.port}`;
const registered: Record<string, unknown> = {};
for (const [name, value] of Object.entries(providers)) {
  assert.ok(value && typeof value === "object" && "api" in value && typeof value.api === "string" && "models" in value && Array.isArray(value.models));
  registered[name] = { api: value.api, apiKey: "synthetic-loopback-only", baseUrl: origin + (name === "noli-codex" ? "/codex" : "/anthropic"), models: value.models };
}
await writeFile(join(home, ".omp/agent/models.yml"), JSON.stringify({ providers: registered }));
await writeFile(join(home, ".omp/agent/config.yml"), "modelRoles:\n  default: noli-anthropic/claude-opus-5-5\n  smol: noli-anthropic/claude-opus-5-5\nmemory:\n  backend: off\nadvisor:\n  enabled: false\nautolearn:\n  enabled: false\ncompaction:\n  enabled: false\ncontextPromotion:\n  enabled: false\nretry:\n  enabled: false\n  modelFallback: false\nproviders:\n  cacheWarming: off\ntodo:\n  reminders: false\n");
await writeFile(join(home, ".omp/agent/skills/boundary/SKILL.md"), "---\nname: boundary\ndescription: Native steering regression instruction\n---\nApply the user's instruction to the remaining work.\n");
await writeFile(join(bridge, "prewalk.json"), JSON.stringify({ enabled: true, target: "noli-codex/gpt-6.1-sol", thinking: "off", revision: "boundary-regression" }));
const isolation = join(scratch, "isolation.ts");
await writeFile(isolation, `import { watch } from "node:fs";
const original = globalThis.fetch;
globalThis.fetch = Object.assign((input, init) => { const url = new URL(input instanceof Request ? input.url : String(input)); if (url.origin !== ${JSON.stringify(origin)}) throw Error("External fetch denied"); return original(input, init); }, { preconnect() {}, clearPreconnect() {} });
const NativeWS = globalThis.WebSocket;
globalThis.WebSocket = class extends NativeWS { constructor(...args) { if (new URL(String(args[0])).origin !== ${JSON.stringify(origin.replace("http:", "ws:"))}) throw Error("External socket denied"); super(...args); } };
export default function(pi) {
  pi.on("tool_result", async (event, ctx) => {
    if (event.toolName !== "write" || event.isError) return;
    const release = Promise.withResolvers();
    const watcher = watch(${JSON.stringify(scratch)}, (_kind, name) => { if (name === "release-handoff") { watcher.close(); release.resolve(); } });
    ctx.ui.setStatus("fixture-write-fence", "ready");
    await release.promise;
    ctx.ui.setStatus("fixture-write-fence", undefined);
  });
}`);
const prewalk = join(import.meta.dir, "../../../noli-adapter-omp/src/prewalk.ts");
const child = Bun.spawn(["bun", join(sdk, "src/cli.ts"), "--mode", "rpc-ui", "--no-title", "--cwd", scratch, "--auto-approve", "--model", "noli-anthropic/claude-opus-5-5", "--thinking", "off", "--no-rules", "--no-lsp", "--no-prewalk", "--tools", "todo,write,read,edit", "-e", isolation, "-e", prewalk], {
  cwd: scratch, env: { HOME: home, PATH: process.env.PATH, PI_CODING_AGENT_DIR: join(home, ".omp/agent"), PI_CONFIG_DIR: ".omp", NOLI_OMP_SDK_ROOT: sdk, NOLI_BRIDGE_DIR: bridge, PI_CODEX_WEBSOCKET: "1", PI_CODEX_MAX_RETRIES: "0" }, stdin: "pipe", stdout: "pipe", stderr: "pipe",
});
const frames: Record<string, unknown>[] = [];
let changed = Promise.withResolvers<void>();
const stderr = new Response(child.stderr).text();
const reading = (async () => {
  const reader = child.stdout.getReader();
  const decoder = new TextDecoder();
  let pending = "";
  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    pending += decoder.decode(value, { stream: true });
    let end;
    while ((end = pending.indexOf("\n")) >= 0) {
      const line = pending.slice(0, end); pending = pending.slice(end + 1);
      if (!line.trim()) continue;
      const frame: unknown = JSON.parse(line);
      assert.ok(frame && typeof frame === "object" && !Array.isArray(frame));
      frames.push(Object.fromEntries(Object.entries(frame)));
      changed.resolve(); changed = Promise.withResolvers<void>();
    }
  }
})();
async function until(predicate: () => boolean, label: string) {
  const deadline = Date.now() + 60000;
  while (!predicate()) {
    if (Date.now() >= deadline) throw Error(`Timeout: ${label}`);
    const timer = setTimeout(() => changed.resolve(), Math.max(1, deadline - Date.now()));
    try { await Promise.race([changed.promise, child.exited.then(code => { throw Error(`Native exit ${code}: ${label}`); })]); } finally { clearTimeout(timer); }
  }
}
async function command(value: Record<string, unknown> & { id: string }) {
  child.stdin.write(JSON.stringify(value) + "\n");
  await until(() => frames.some(frame => frame.type === "response" && frame.id === value.id), value.id);
  assert.equal(frames.find(frame => frame.type === "response" && frame.id === value.id)?.success, true, value.id);
}
try {
  await until(() => frames.some(frame => frame.type === "ready"), "ready");
  await command({ type: "negotiate_protocol", protocolVersion: 2, id: "negotiate" });
  child.stdin.write(JSON.stringify({ type: "prompt", message: "Complete the scripted native write and respond.", id: "work" }) + "\n");
  const planningDeadline = Promise.withResolvers<void>();
  const timer = setTimeout(() => planningDeadline.reject(Error("Planning deadline")), 60000);
  try { await Promise.race([firstResponse.promise, child.exited.then(code => { throw Error(`Native exit ${code} before planning`); }), planningDeadline.promise]); } finally { clearTimeout(timer); }
  await command({ type: "steer", message: planningInstruction, id: "planning-steer" });
  assert.ok(finishFirst); finishFirst();
  await until(() => frames.some(frame => frame.type === "extension_ui_request" && frame.statusKey === "fixture-write-fence" && frame.statusText === "ready"), "completed write before handoff");
  assert.equal(await Bun.file(join(scratch, "native-boundary.txt")).text(), "native write completed once\n");
  await command({ type: "prompt", message: promoted, streamingBehavior: "followUp", id: "follow-up" });
  await command({ type: "promote_queued_message", message: promoted, id: "promote" });
  await writeFile(join(scratch, "release-handoff"), "continue");
  await until(() => frames.some(frame => frame.type === "prompt_result" && frame.id === "work"), "completion");
  assert.equal(planningCalls, 2);
  assert.equal(implementationCalls, 2, "implementation followed by the native verification checklist, without replay");
  for (const history of implementationHistory) {
    for (const instruction of [planningInstruction, handoffInstruction]) {
      assert.equal(history.split(instruction).length - 1, 1, `${instruction} crosses handoff once`);
    }
    assert.ok(history.includes("native-boundary.txt"), "completed write result survives handoff");
  }
  assert.deepEqual(clientFrames, ["response.create", "response.create"], "no unsupported in-flight frames");
  assert.ok(JSON.stringify(frames).includes("BOUNDARY_COMPLETE"));
  assert.ok(!JSON.stringify(frames).includes("unsupported_native_inflight_message"));
  assert.equal(await Bun.file(join(scratch, "native-boundary.txt")).text(), "native write completed once\n");
  assert.equal(frames.filter(frame => frame.type === "tool_execution_start" && frame.toolName === "write").length, 1, "the completed native write is never replayed");
  console.log(JSON.stringify({ proof: "CODEX_BOUNDARY_PREWALK_OK", planningCalls, implementationCalls, sideCalls, clientFrames, instructionsOnce: true, nativeWriteOnce: true, promotedSkillCrossedHandoff: true }));
} catch (error) {
  console.error(JSON.stringify({ clientFrames, planningCalls, implementationCalls, sideCalls, implementationHistory, requests, lastFrames: frames.slice(-12) }));
  throw error;
} finally {
  child.kill(); await child.exited; await reading; server.stop(true);
  const diagnostic = await stderr; if (diagnostic.trim()) console.error(diagnostic.slice(-4000));
  await rm(scratch, { recursive: true, force: true });
}
