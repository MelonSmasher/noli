// An actual OMP RPC session consumes Noli's production overlay and listener.
// Only the Rust caller supplies synthetic capability and loopback coordinates.
import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";

const sdk = process.argv[2];
assert.ok(sdk);
assert.equal(JSON.parse(await readFile(join(sdk, "package.json"), "utf8")).version, "18.13.3");
const config: {
  home: string;
  scenario: string;
  overlay: Record<string, unknown>;
  providers: Record<string, { api: string; models: unknown[] }>;
  base_url: string;
  token: string;
  control_url: string | null;
  selector: string;
} = JSON.parse(await Bun.stdin.text());
const { home, scenario, overlay, providers, base_url, token } = config;
assert.ok(["partial", "thinking", "invalid", "permission", "steering", "cancel", "cancel-backoff", "cap", "account"].includes(scenario));
const origin = new URL(base_url).origin;
assert.equal(new URL(base_url).hostname, "127.0.0.1");
const agent = join(home, ".omp/agent");
await mkdir(agent, { recursive: true });
const registered = Object.fromEntries(Object.entries(providers).map(([name, provider]) => [name, { api: provider.api, models: provider.models, apiKey: token, baseUrl: base_url }]));
await writeFile(join(agent, "models.yml"), JSON.stringify({ providers: registered }));
await writeFile(join(agent, "config.yml"), JSON.stringify({
  ...overlay,
  memory: { backend: "off" }, advisor: { enabled: false }, autolearn: { enabled: false },
  compaction: { enabled: false }, contextPromotion: { enabled: false },
  providers: { cacheWarming: "off" }, todo: { reminders: false },
}));
const isolation = join(home, "isolation.ts");
await writeFile(isolation, `
const nativeFetch = globalThis.fetch;
globalThis.fetch = Object.assign((input, init) => {
  const url = new URL(input instanceof Request ? input.url : String(input));
  if (url.origin !== ${JSON.stringify(origin)}) throw Error("External fetch denied");
  return nativeFetch(input, init);
}, { preconnect() {}, clearPreconnect() {} });
const NativeWS = globalThis.WebSocket;
globalThis.WebSocket = class extends NativeWS {
  constructor(...args) {
    if (new URL(String(args[0])).origin !== ${JSON.stringify(origin.replace("http:", "ws:"))}) throw Error("External socket denied");
    super(...args);
  }
};
export default function() {}
`);
const child = Bun.spawn(["bun", join(sdk, "src/cli.ts"), "--mode", "rpc-ui", "--no-title", "--cwd", home, "--auto-approve", "--model", config.selector, "--thinking", "off", "--no-rules", "--no-lsp", "--no-prewalk", "--tools", "write", "-e", isolation], {
  cwd: home,
  env: { HOME: home, PATH: process.env.PATH, PI_CODING_AGENT_DIR: agent, PI_CONFIG_DIR: ".omp", NOLI_OMP_SDK_ROOT: sdk, PI_CODEX_WEBSOCKET: "1", PI_CODEX_MAX_RETRIES: "0" },
  stdin: "pipe", stdout: "pipe", stderr: "pipe",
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
    if (done) return;
    pending += decoder.decode(value, { stream: true });
    let end: number;
    while ((end = pending.indexOf("\n")) >= 0) {
      const line = pending.slice(0, end); pending = pending.slice(end + 1);
      if (!line.trim()) continue;
      frames.push(JSON.parse(line));
      changed.resolve(); changed = Promise.withResolvers<void>();
    }
  }
})();
async function until(predicate: () => boolean, label: string) {
  const deadline = Date.now() + 360000;
  while (!predicate()) {
    if (Date.now() >= deadline) throw Error(`Timeout: ${label}`);
    const timer = setTimeout(() => changed.resolve(), Math.max(1, deadline - Date.now()));
    try { await Promise.race([changed.promise, child.exited.then(code => { throw Error(`Native exit ${code}: ${label}`); })]); }
    finally { clearTimeout(timer); }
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
  child.stdin.write(JSON.stringify({ type: "prompt", message: "Write the requested proof file, then report completion.", id: "work" }) + "\n");
  let resultId = "work";
  if (scenario === "account") {
    await until(() => frames.some(frame => frame.type === "prompt_result" && frame.id === "work"), "source turn settled");
    assert.equal(frames.find(frame => frame.type === "prompt_result" && frame.id === "work")?.status, "completed");
    assert.ok(JSON.stringify(frames).includes("SOURCE_READY"));
    assert.ok(config.control_url);
    assert.equal(new URL(config.control_url).hostname, "127.0.0.1");
    assert.equal((await fetch(config.control_url, { method: "POST" })).status, 204);
    resultId = "continued";
    child.stdin.write(JSON.stringify({ type: "prompt", message: "Continue from the completed write without executing it again.", id: resultId }) + "\n");
  }
  const cancelled = scenario === "cancel" || scenario === "cancel-backoff";
  if (cancelled) {
    await until(() => scenario === "cancel-backoff"
      ? frames.some(frame => frame.type === "auto_retry_start")
      : JSON.stringify(frames).includes("PARTIAL_RECOVERY_TEXT"), "cancellation point");
    await command({ type: "abort", id: "stop" });
  }
  await until(() => frames.some(frame => frame.type === "prompt_result" && frame.id === resultId), "prompt settled");
  const transcript = JSON.stringify(frames);
  const recovered = transcript.includes("RECOVERY_COMPLETE");
  assert.equal(recovered, scenario === "partial" || scenario === "thinking" || scenario === "account", `recovery decision for ${scenario}`);
  const settled = frames.find(frame => frame.type === "prompt_result" && frame.id === resultId);
  if (cancelled) {
    // Cancelling backoff retains the preceding error, rather than creating an aborted model response.
    assert.ok(settled?.status === "aborted" || settled?.status === "error", "Stop settles without completion");
    if (scenario === "cancel-backoff") {
      assert.ok(frames.some(frame => frame.type === "auto_retry_end" && frame.success === false), "Stop ends the pending retry");
    }
  } else {
    assert.equal(settled?.status, recovered ? "completed" : "error", "native turn has the correct terminal state");
  }
  assert.equal(frames.filter(frame => frame.type === "tool_execution_start" && frame.toolName === "write").length, 1, "completed native write executes once");
  assert.equal(await readFile(join(home, "recovery-proof.txt"), "utf8"), "written once\n");
  const partialHistory = ["partial", "cancel", "cancel-backoff", "cap"].includes(scenario);
  if (partialHistory) assert.ok(transcript.includes("PARTIAL_RECOVERY_TEXT"), "partial history retained");
  assert.ok(!transcript.includes("PRIVATE_CANARY"), "gateway redacts upstream payloads");
  if (["invalid", "permission", "steering"].includes(scenario)) assert.equal(frames.filter(frame => frame.type === "auto_retry_start").length, 0, "hard error never retries");
  if (scenario === "cap") {
    const retries = frames.filter(frame => frame.type === "auto_retry_start");
    assert.deepEqual(retries.map(frame => frame.attempt), [1, 2], "native retries reach the configured limit");
    assert.ok(frames.some(frame => frame.type === "auto_retry_end" && frame.success === false), "retry exhaustion surfaces an error");
  }
  console.log(JSON.stringify({ sdk: "18.13.3", scenario, recovered, nativeWriteOnce: true, partialHistory, retries: frames.filter(frame => frame.type === "auto_retry_start").length }));
} catch (error) {
  console.error(JSON.stringify({ scenario, lastFrames: frames.slice(-12) }));
  throw error;
} finally {
  child.kill(); await child.exited; await reading;
  const diagnostic = await stderr; if (diagnostic.trim()) console.error(diagnostic.slice(-4000));
}
