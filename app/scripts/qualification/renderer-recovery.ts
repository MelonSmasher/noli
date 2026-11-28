#!/usr/bin/env bun
// Isolated packaged Linux regression for #348. Invoke through native.ts: it owns
// the scratch HOME, private bus, shell and descendant cleanup. No live app IPC.
import assert from "node:assert/strict";
import { connect } from "node:net";
import { dirname, join } from "node:path";
import { mkdir, readFile, readdir, writeFile } from "node:fs/promises";

const arg = (name: string) => { const i = process.argv.indexOf(`--${name}`); return i < 0 ? undefined : process.argv[i + 1]; };
const socket = arg("socket"), out = arg("out"), pid = Number(arg("pid"));
assert(socket && out && Number.isInteger(pid) && pid > 1, "Run via native.ts --campaign-script renderer-recovery.ts");
assert.equal(process.platform, "linux", "Linux WebKit campaign only");
const scratch = dirname(socket);
assert.equal(await readFile(join(scratch, "disposable"), "utf8"), "noli-qualification-v1\n");
const report: Record<string, unknown> = { schemaVersion: 1, kind: "native-renderer-recovery", generatedAt: new Date().toISOString(), failures: [] };
const failures = report.failures as string[];
function object(value: unknown): Record<string, unknown> {
  assert(value && typeof value === "object" && !Array.isArray(value), "Expected IPC object");
  return value as Record<string, unknown>;
}
function command(value: object, timeout = 5000): Promise<unknown> {
  const { promise, resolve, reject } = Promise.withResolvers<unknown>();
    const client = connect(socket!); let data = "";
    client.setTimeout(timeout, () => client.destroy(new Error("Qualification socket timeout")));
    client.on("connect", () => client.write(JSON.stringify(value) + "\n"));
    client.on("data", chunk => {
      data += chunk;
      if (data.length > 4 * 1024 * 1024) return client.destroy(new Error("Oversized qualification response"));
      if (!data.endsWith("\n")) return;
      client.end();
      try { const result = object(JSON.parse(data)); assert(!result.error && result.ok !== false, String(result.error)); resolve(result.ok === true ? result.value : result); } catch (error) { reject(error); }
    });
    client.on("error", reject);
    client.on("end", () => { if (!data.endsWith("\n")) reject(new Error("Incomplete qualification response")); });
  return promise;
}
const evaluate = (script: string) => command({ script });
const call = async (value: object) => object(await evaluate(`return await window.__TAURI_INTERNALS__.invoke('client_call',{machineId:'local',call:{command:${JSON.stringify(value)},expected:null}})`)).result;
async function until<T>(description: string, action: () => Promise<T>, accept: (value: T) => boolean, ms = 60_000): Promise<T> {
  const end = Date.now() + ms; let last: unknown;
  while (Date.now() < end) { try { const value = await action(); if (accept(value)) return value; last = value; } catch (error) { last = String(error); } await Bun.sleep(200); }
  throw new Error(`${description} deadline: ${JSON.stringify(last)}`);
}
const dom = (script: string, ms?: number) => until("WebView readiness", () => evaluate(script), Boolean, ms);
interface Proc { pid: number; ppid: number; start: string; name: string; command: string }
async function table(): Promise<Proc[]> {
  const result: Proc[] = [];
  for (const entry of await readdir("/proc")) {
    if (!/^\d+$/.test(entry)) continue;
    try {
      const stat = await readFile(`/proc/${entry}/stat`, "utf8"), end = stat.lastIndexOf(")"), fields = stat.slice(end + 2).split(" ");
      result.push({ pid: Number(entry), ppid: Number(fields[1]), start: fields[19]!, name: stat.slice(stat.indexOf("(") + 1, end), command: (await readFile(`/proc/${entry}/cmdline`, "utf8")).replaceAll("\0", " ") });
    } catch { /* A concurrent process exit is not an owned identity. */ }
  }
  return result;
}
async function owned(): Promise<Proc[]> {
  const all = await table(), ids = new Set([pid]);
  let changed = true;
  while (changed) { changed = false; for (const p of all) if (ids.has(p.ppid) && !ids.has(p.pid)) { ids.add(p.pid); changed = true; } }
  return all.filter(p => ids.has(p.pid));
}
const shellEnv = Object.fromEntries((await readFile(`/proc/${pid}/environ`, "utf8")).split("\0").filter(Boolean).map(item => { const i = item.indexOf("="); return [item.slice(0, i), item.slice(i + 1)]; }));
assert.equal(shellEnv.NOLI_QUALIFICATION_DIR, scratch, "Refusing a shell outside the marked scratch campaign");
const env = { ...process.env, DISPLAY: shellEnv.DISPLAY, XAUTHORITY: shellEnv.XAUTHORITY ?? "", DBUS_SESSION_BUS_ADDRESS: shellEnv.DBUS_SESSION_BUS_ADDRESS };
async function run(args: string[]): Promise<string> {
  const child = Bun.spawn(args, { env, stdout: "pipe", stderr: "pipe" });
  const timer = setTimeout(() => child.kill("SIGKILL"), 10_000);
  try { const [stdout, stderr, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]); assert.equal(code, 0, `${args[0]}: ${stderr}`); return stdout.trim(); } finally { clearTimeout(timer); }
}
let requests = 0, chunks = 0, release = false, active = false, threadId: string | undefined;
const pieces = ["I348_BEGIN ", ...Array.from({ length: 24 }, (_, i) => `recovered-${i.toString().padStart(2, "0")} `), "I348_END"];
const expected = pieces.join("");
const upstream = Bun.serve({ hostname: "127.0.0.1", port: 0, idleTimeout: 0, async fetch(request) {
  if (new URL(request.url).pathname.endsWith("/models")) return Response.json({ data: [{ id: "stable", object: "model" }] });
  await request.json(); requests++; active = true;
  const encoder = new TextEncoder();
  return new Response(new ReadableStream({ async start(controller) {
    const send = (delta: object, finish: string | null = null) => controller.enqueue(encoder.encode(`data: ${JSON.stringify({ id: "i348-response", object: "chat.completion.chunk", created: 1, model: "stable", choices: [{ index: 0, delta, finish_reason: finish }] })}\n\n`));
    try {
      send({ role: "assistant", content: pieces[0] }); chunks++;
      const end = Date.now() + 180_000;
      while (!release) { assert(Date.now() < end, "Producer release deadline"); await Bun.sleep(100); }
      for (const text of pieces.slice(1)) { send({ content: text }); chunks++; await Bun.sleep(60); }
      send({}, "stop"); controller.enqueue(encoder.encode("data: [DONE]\n\n")); controller.close();
    } catch (error) { failures.push(`Producer: ${String(error)}`); try { controller.error(error); } catch {} } finally { active = false; }
  } }), { headers: { "content-type": "text/event-stream", "cache-control": "no-store" } });
} });
try {
  for (const tool of ["xdotool", "import", "tesseract"]) await run(["which", tool]);
  await dom("return !!document.querySelector('.app-nav')", 120_000);
  await dom("const setup=document.querySelector('dialog.omp-setup[open]');if(setup){setup.querySelector('footer button')?.click();return false;}const picker=document.querySelector('dialog[aria-label=\"Choose a project\"][open]');if(picker){picker.querySelector('button[aria-label=\"Close project picker\"]')?.click();return false;}return !document.querySelector('dialog[open]')");
  const configuration = JSON.stringify([{ base_url: `${upstream.url}v1/`, models: [{ id: "stable", protocol: "open_ai_chat", capabilities: { context_window: 32768, max_output_tokens: 4096, tools: true, parallel_tools: true, reasoning: false, efforts: [], image_in: false, file_in: false, audio_in: false, image_out: false, structured_output: false, prompt_cache: false, controls: { max_tokens: true, temperature: true, top_p: true, stop: true, service_tier: false } } }] }]);
  await call({ command: "gateway", request: { op: "compatible.set", configuration } });
  await call({ command: "gateway", request: { op: "keys.add", secret: "disposable-qualification-not-a-credential", provider: "open_ai_compatible", label: "Disposable renderer qualification", base_url: `${upstream.url}v1`, sync: "this_machine" } });
  await call({ command: "server.rescan" });
  report.managedRuntime = await until("Managed OMP preparation", async () => object(object(await call({ command: "server.info" })).omp_setup), setup => {
    const install = setup.install === null ? null : object(setup.install);
    assert(!install?.error, String(install?.error)); return typeof object(setup.update).current_version === "string";
  }, 300_000);
  const projectPath = join(scratch, "renderer-project"), gitHome = join(scratch, "renderer-git-home");
  await mkdir(projectPath); await mkdir(gitHome);
  for (const args of [["init", "--initial-branch=qualification"], ["-c", "core.hooksPath=/dev/null", "-c", "commit.gpgsign=false", "-c", "user.name=Qualification", "-c", "user.email=qualification@example.invalid", "commit", "--allow-empty", "-m", "Disposable renderer base"]]) {
    const git = Bun.spawnSync(["git", ...args], { cwd: projectPath, env: { PATH: process.env.PATH, HOME: gitHome, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: "/dev/null", GIT_TERMINAL_PROMPT: "0" }, stdout: "pipe", stderr: "pipe" });
    assert.equal(git.exitCode, 0, git.stderr.toString());
  }
  const project = object(await call({ command: "projects.add", source: { kind: "local_folder", path: projectPath, create: false }, settings: { approval: "never", model: "noli-openai-chat/stable", thinking: "off", profile: null, prewalk: { enabled: false } } }));
  const createdThreadId = object(project.thread).id; assert(typeof createdThreadId === "string"); threadId = createdThreadId;
  const select = async () => {
    await dom(`const row=document.querySelector('[data-thread-key="local/${threadId}"] .row-hit');if(row){row.click();return true;}for(const toggle of document.querySelectorAll('.sidebar .live-shelf .settled-toggle[aria-expanded="false"]'))toggle.click();return false`);
    await dom("return !!document.querySelector('.thread .composer-slot .prompt-input')");
  };
  await select();
  const turnId = crypto.randomUUID();
  await call({ command: "turns.send", thread_id: threadId, turn_id: turnId, text: "QUALIFICATION-I348 deterministic renderer recovery", images: [], delivery: "prompt" });
  await until("Actual upstream stream", async () => ({ requests, chunks, active }), value => value.requests === 1 && value.chunks === 1 && value.active);
  await dom("return document.querySelector('.thread')?.textContent?.includes('I348_BEGIN')");
  const binding = object(await call({ command: "threads.bindings", thread_id: threadId, binding_id: null })).binding_id;
  assert.equal(typeof binding, "string");
  const before = await owned();
  const roles = { shell: before.filter(p => p.pid === pid), server: before.filter(p => /noli-server/.test(p.name)), mesh: before.filter(p => /mesh/i.test(p.name)), omp: before.filter(p => /(?:omp|bun|node)/i.test(p.name) && /(?:omp|pi\/)/i.test(p.command)) };
  for (const [role, processes] of Object.entries(roles)) assert(processes.length > 0, `Missing owned ${role} identity`);
  const protectedProcesses = [...new Map(Object.values(roles).flat().map(p => [p.pid, p])).values()];
  report.before = roles; report.turn = { threadId, turnId, binding, expected };
  const renderer = object(await command({ operation: "renderer", action: "status" }));
  assert.equal(renderer.responsive, true);
  const renderers = before.filter(p => /WebKitWebProces/.test(p.name)); assert(renderers.length > 0, "Missing owned WebKit renderer");
  const terminated = object(await command({ operation: "renderer", action: "terminate" })); assert.equal(terminated.terminated, true);
  const afterTermination = await until("Owned renderer exit", owned, value => renderers.some(old => !value.some(p => p.pid === old.pid && p.start === old.start)));
  report.afterTermination = afterTermination;
  const remainingWebkit = afterTermination.filter(p => /WebKitWebProces/.test(p.name));
  assert(remainingWebkit.every(p => renderers.some(old => old.pid === p.pid && old.start === p.start)), "Renderer restarted immediately after termination without explicit action");
  // X11 window discovery and OCR are outside the dead JavaScript engine. Match
  // only windows belonging to this scratch shell, never an installed session.
  const dialog = await until("Native recovery dialog", async () => {
    const ids = (await run(["xdotool", "search", "--onlyvisible", "--pid", String(pid)])).split(/\s+/).filter(Boolean);
    for (const id of ids) {
      const title = await run(["xdotool", "getwindowname", id]);
      if (title === "Noli window stopped") return { id, title };
    }
    return null;
  }, value => value !== null, 15_000);
  assert(dialog);
  const screenshot = out!.replace(/\.json$/, "") + ".dialog.png";
  await run(["import", "-window", dialog.id, screenshot]);
  const text = await run(["tesseract", screenshot, "stdout"]);
  assert.match(text, /Reload window/i); assert.match(text, /unsaved|memory.only/i); assert.match(text, /server|threads/i); assert.match(text, /continu|running/i);
  report.dialog = { ...dialog, screenshot, ocr: text, method: "X11 PID-owned native window screenshot + external OCR; not renderer DOM" };
  await run(["xdotool", "windowfocus", "--sync", dialog.id, "key", "--window", dialog.id, "Escape"]);
  const observationStart = Date.now();
  while (Date.now() - observationStart < 2500) {
    const currentWebkit = (await owned()).filter(p => /WebKitWebProces/.test(p.name));
    assert(currentWebkit.every(p => remainingWebkit.some(old => old.pid === p.pid && old.start === p.start)), "Renderer restarted before explicit Reload window action");
    assert.equal(await run(["xdotool", "getwindowname", dialog.id]), dialog.title);
    const visible = (await run(["xdotool", "search", "--onlyvisible", "--pid", String(pid)])).split(/\s+/);
    assert(visible.includes(dialog.id), "Escape dismissed the only native recovery action");
    await Bun.sleep(200);
  }
  report.noAutomaticReloadMs = Date.now() - observationStart;
  report.escapePreservesRecoveryAction = true;
  // OCR supplies coordinates of the explicit native action; xdotool clicks the
  // actual GTK button rather than relying on a mnemonic GTK may not install.
  const tsv = await run(["tesseract", screenshot, "stdout", "tsv"]);
  const words = tsv.split("\n").slice(1).map(line => line.split("\t"));
  const reload = words.filter(word => /^reload$/i.test(word[11] ?? "")).sort((a, b) => Number(b[7]) - Number(a[7]))[0];
  assert(reload, "OCR must locate the native Reload button");
  await run(["xdotool", "mousemove", "--window", dialog.id, String(Number(reload[6]) + Number(reload[8]) / 2), String(Number(reload[7]) + Number(reload[9]) / 2), "click", "1"]);
  await dom("return !!window.__TAURI_INTERNALS__ && !!document.querySelector('.app-nav')", 60_000);
  const recovered = object(await command({ operation: "renderer", action: "status" })); assert.equal(recovered.responsive, true);
  await select();
  assert.equal(object(await call({ command: "threads.bindings", thread_id: threadId, binding_id: null })).binding_id, binding);
  release = true;
  await until("Producer finished", async () => active, value => !value);
  const history = await until("Exact durable original turn output", async () => object(await call({ command: "threads.binding_history", thread_id: threadId, binding_id: binding, before: null, limit: null })), value => {
    assert(Array.isArray(value.items), "History must contain items");
    return value.items.map(object).filter(item => object(item.body).kind === "assistant" && item.turn_id === turnId && item.binding_id === binding).some(item => {
      const body = object(item.body); assert(Array.isArray(body.blocks));
      return body.aborted === false && body.error === null && body.blocks.map(object).filter(block => block.type === "text").map(block => block.text).join("") === expected;
    });
  });
  report.durable = history;
  await dom(`const rows=[...document.querySelectorAll('.thread .assistant .md')];return rows.some(row=>row.textContent.trim()===${JSON.stringify(expected)})`);
  await dom("return !!document.querySelector('.thread .composer-slot button[aria-label=\"Send message\"]') && !document.querySelector('.thread .composer-slot button[aria-label=\"Stop the agent\"]')");
  report.turnCompleted = true;
  const mainWindow = await until("Recovered native main window", async () => {
    const ids = (await run(["xdotool", "search", "--onlyvisible", "--pid", String(pid), "--name", "^Noli$"])).split(/\s+/).filter(Boolean);
    assert.equal(ids.length, 1, "Expected exactly one owned visible Noli main window");
    return ids[0]!;
  }, Boolean, 15_000);
  const recoveredScreenshot = out!.replace(/\.json$/, "") + ".recovered.png";
  await run(["import", "-window", mainWindow, recoveredScreenshot]);
  report.recoveredScreenshot = recoveredScreenshot;
  assert.equal(requests, 1, "Recovery must not resubmit the turn");
  const after = await owned();
  for (const original of protectedProcesses) assert(after.some(p => p.pid === original.pid && p.start === original.start), `${original.name} restarted or exited across renderer recovery`);
  report.after = after; report.recoveredRenderer = recovered; report.producer = { requests, chunks, expectedChunks: pieces.length }; report.savedDraft = "Not asserted: this campaign does not claim memory-only edits survive a dead renderer";
  assert.equal(failures.length, 0, failures.join("; "));
  report.result = "I348_NATIVE_RECOVERY_OK";
} catch (error) { failures.push(String(error instanceof Error ? error.stack : error)); }
finally {
  release = true;
  if (threadId) { try { await call({ command: "turns.interrupt", thread_id: threadId }); } catch (error) { failures.push(`Cleanup interrupt: ${String(error)}`); } }
  upstream.stop(true);
  if (failures.length) delete report.result;
  await writeFile(out!, JSON.stringify(report, null, 2) + "\n");
}
if (failures.length) { console.error(failures.join("\n")); process.exitCode = 1; }
else console.log("I348_NATIVE_RECOVERY_OK");
