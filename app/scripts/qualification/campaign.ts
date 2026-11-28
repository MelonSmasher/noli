#!/usr/bin/env bun
// Drives only the feature-gated Unix socket in a marked disposable native app.
// All IPC, server, Gateway, managed OMP and WebKit work remains real. The model
// upstream is a credential-free deterministic loopback producer, not fake IPC.
import { connect } from "node:net";
import { basename, dirname, join } from "node:path";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { nativeBackgroundChecks, nativeDictationStopSucceeded, nativeFreshnessChecks, nativeHugeFixture, nativePhaseChecks, nativeProducerMode, nativeServerReadChecks } from "./checks";
import type { Subprocess } from "bun";
const arg = (name: string) => { const index = process.argv.indexOf(`--${name}`); return index < 0 ? undefined : process.argv[index + 1]; };
const requiredArg = (name: string): string => { const value = arg(name); if (!value) throw new Error(`Missing --${name} argument`); return value; };
const socket = requiredArg("socket"), out = requiredArg("out"), pid = Number(arg("pid"));
if (!Number.isInteger(pid)) throw new Error("campaign.ts --socket PATH --out REPORT.json --pid OWNED_SHELL_PID");
const shellProfile = arg("shell-profile") ?? "native";
if (shellProfile !== "native" && shellProfile !== "none") throw new Error("--shell-profile must be native or none");
interface RequestCapture { at: number; mode: string; chunks: number }
interface NativeReport { schemaVersion: number; kind: string; generatedAt: string; semantics: Record<string, string>; phases: Record<string, unknown>[]; failures: string[]; environment?: Record<string, unknown>; provider?: { requests: RequestCapture[]; activeAtEnd: number }; unsupported?: string[] }
function object(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("Expected native measurement object");
  // Values deliberately remain unknown until each field is validated below.
  return value as Record<string, unknown>;
}
function numeric(value: unknown): number { if (typeof value !== "number" || !Number.isFinite(value)) throw new Error("Expected finite native metric"); return value; }
function numbers(value: unknown): number[] { if (!Array.isArray(value)) throw new Error("Expected native metric samples"); return value.map(numeric); }
function counters(value: unknown): Record<string, number> { return Object.fromEntries(Object.entries(object(value)).map(([key, count]) => [key, numeric(count)])); }
function phaseMetrics(value: unknown) {
  const entry = object(value), markdown = object(entry.markdown);
  return { frames: numbers(entry.frames), frameGapTimeline: Array.isArray(entry.frameGapTimeline) ? entry.frameGapTimeline : [], frameGapTimelineDropped: numeric(entry.frameGapTimelineDropped), inputs: numbers(entry.inputs), longTasks: numbers(entry.longTasks), longTasksSupported: entry.longTasksSupported === true, markdown: { markdown: counters(markdown.markdown), highlights: numeric(markdown.highlights), highlightMs: numeric(markdown.highlightMs) }, radio: typeof entry.radio === "string" ? entry.radio : null, visibility: typeof entry.visibility === "string" ? entry.visibility : null, focused: entry.focused === true, draft: entry.draft === null ? null : numeric(entry.draft), draftStart: entry.draftStart === null ? null : numeric(entry.draftStart) };
}
const report: NativeReport = { schemaVersion: 1, kind: "native-webview", generatedAt: new Date().toISOString(), semantics: { input: "synthetic DOM keydown plus insertion/input event to next requestAnimationFrame, with verified composer text growth; not OS input or display scanout", frames: "main WebView requestAnimationFrame intervals; gaps over 50ms are the explicit WebKit responsiveness proxy, not attributed JavaScript long tasks", shell: "fixed 50ms timestamped main-loop no-op dispatch, one outstanding callback; synchronous Tauri invoke dispatch durations, not asynchronous completion", queue: "actual Pool outbox stats sampled every 100ms; queued age, not end-to-end delivered age", upstream: "deterministic loopback OpenAI-compatible producer; no provider credentials", longTasks: "PerformanceObserver longtask entries when supported, otherwise null with measured frame-gap budgets" }, phases: [], failures: [] };
report.semantics.producerToDom = "foreground loopback SSE chunk emission to matching sequence observed in the actual selected-thread DOM; wall-clock age includes 100ms polling and socket/DOM response time, not display scanout; unmatched observations are not zero samples";
report.semantics.serverReads = "in-page performance.now duration around client_call(server.info), including native IPC and server completion; requires at least two valid samples, each strictly below100ms; excludes external controller scheduling and transport";
report.semantics.serverReadControllerRoundTrips = "external controller command round trip including WebView evaluation scheduling, socket transport and in-page invoke; diagnostic only, not gated";
report.semantics.shellProfile = shellProfile === "native" ? "Native sampling profiler runs during each phase; diagnostic instrumentation can perturb latency; preserve failures and compare with a separate timing-only run" : "Timing-only run: no native sampling profiler requested; collect ownership profiles separately, never fabricate them from dispatch timers";
function command(request: object): Promise<unknown> {
  const { promise, resolve, reject } = Promise.withResolvers<unknown>();
  const client = connect(socket);
  let data = "";
  client.setTimeout(20_000, () => client.destroy(new Error("Native measurement socket timeout")));
  client.on("connect", () => client.write(JSON.stringify(request) + "\n"));
  client.on("data", chunk => {
    data += chunk;
    if (data.length > 4 * 1024 * 1024) { client.destroy(new Error("Native measurement response too large")); return; }
    if (!data.endsWith("\n")) return;
    client.end();
    try { const value = object(JSON.parse(data)); if (value.error || value.ok === false) reject(new Error(String(value.error))); else resolve(value.ok === true ? value.value : value); } catch (error) { reject(error); }
  });
  client.on("error", reject);
  return promise;
}
const evaluate = (script: string) => command({ script });
const call = (value: object) => evaluate(`try{return await window.__TAURI_INTERNALS__.invoke('client_call',{machineId:'local',call:{command:${JSON.stringify(value)},expected:null}})}catch(error){throw new Error(JSON.stringify(error))}`);
async function waitFor(script: string, ms = 60_000): Promise<unknown> {
  const end = Date.now() + ms;
  let last: unknown;
  while (Date.now() < end) { try { const value = await evaluate(script); if (value) return value; } catch (error) { last = error; } await Bun.sleep(200); }
  throw new Error(`Native readiness deadline: ${script.slice(0, 150)} ${String(last ?? "")}`);
}
const pct = (values: number[], q: number) => { const sorted = [...values].sort((a, b) => a - b); return sorted[Math.min(sorted.length - 1, Math.ceil(q * sorted.length) - 1)] ?? null; };
const requests: RequestCapture[] = [];
const foregroundChunks = new Map<number, number>();
const shortReply = "Qualified deterministic native reply.\n\n```ts\nconst qualification = true;\n```\n";
const hugeReply = nativeHugeFixture();
let active = 0;
const upstream = Bun.serve({ hostname: "127.0.0.1", port: 0, async fetch(request) {
  if (new URL(request.url).pathname.endsWith("/models")) return Response.json({ object: "list", data: [{ id: "stable", object: "model" }] });
  if (!new URL(request.url).pathname.endsWith("/chat/completions")) return new Response("Not found", { status: 404 });
  const body = object(await request.json());
  const messages = Array.isArray(body.messages) ? body.messages.map(object) : [];
  const marker = [...messages].reverse().filter(message => message.role === "user").map(message => JSON.stringify(message.content)).find(content => content.includes("QUALIFICATION-")) ?? "";
  const afterTool = messages.at(-1)?.role === "tool";
  const toolsDeclared = Array.isArray(body.tools) && body.tools.length > 0 && body.tool_choice !== "none";
  const currentMode = nativeProducerMode(marker, afterTool, toolsDeclared);
  if (requests.length >= 4096) { const error = "Qualification producer exceeded 4096 retained request records"; if (!report.failures.includes(error)) report.failures.push(error); return new Response(error, { status: 429 }); }
  const capture = { at: Date.now(), mode: currentMode, chunks: 0 }; requests.push(capture); active++;
  const foreground = currentMode === "stream" && marker.includes("foreground selected reply");
  if (foreground) foregroundChunks.clear();
  const total = currentMode === "stream" ? 3600 : 1;
  const encoder = new TextEncoder();
  const stream = new ReadableStream({ async start(controller) {
    const send = (delta: object, finish: string | null = null) => controller.enqueue(encoder.encode(`data: ${JSON.stringify({ id: "qualification", object: "chat.completion.chunk", created: 1, model: "stable", choices: [{ index: 0, delta, finish_reason: finish }] })}\n\n`));
    try {
      send({ role: "assistant", content: "" });
      if (currentMode === "log") {
        const command = "for i in $(seq 1 120); do printf '%02180d\\n' \"$i\"; sleep 0.033; done";
        send({ tool_calls: [{ index: 0, id: "qualification-bash", type: "function", function: { name: "bash", arguments: JSON.stringify({ command, timeout: 30 }) } }] }, "tool_calls");
      } else {
        for (let index = 0; index < total; index++) {
          if (currentMode === "stream") await Bun.sleep(33);
          const text = currentMode === "summary" ? "Qualification fixture summary: deterministic native replies and counter-output tools ran in disposable workspaces; there are no external credentials or user files." : currentMode === "huge" ? hugeReply : currentMode === "stream" ? `native-${index} ` : shortReply;
          if (foreground) { foregroundChunks.set(index, Date.now()); if (foregroundChunks.size > 512) foregroundChunks.delete(foregroundChunks.keys().next().value!); }
          send({ content: text }); capture.chunks++;
        }
        send({}, "stop");
      }
      controller.enqueue(encoder.encode("data: [DONE]\n\n")); controller.close();
    } catch { /* A real Stop cancels the owned HTTP response. */ } finally { active--; }
  } });
  return new Response(stream, { headers: { "content-type": "text/event-stream", "cache-control": "no-store" } });
} });
async function waitForProducer(mode: string, count = 1) {
  const deadline = Date.now() + 120_000;
  while (requests.filter(request => request.mode === mode).length < count) {
    if (Date.now() >= deadline) throw new Error(`Real upstream never received ${count} ${mode} requests`);
    await Bun.sleep(100);
  }
}
async function click(selector: string) { return evaluate(`const target=document.querySelector(${JSON.stringify(selector)});if(!target)throw new Error('Missing control '+${JSON.stringify(selector)});target.click();return true`); }
async function phase(name: string, durationMs: number, options: { input?: boolean; start?: string; hidden?: boolean; historical?: boolean; ordinary?: boolean; serverProgress?: boolean; eventFreshness?: boolean } = {}) {
  const startedAtUnixMs = Date.now();
  await command({ operation: "foreground" });
  await waitFor("return document.visibilityState==='visible'", 5000);
  await command({ operation: "shell_samples", reset: true });
  // A real read-only command proves invoke instrumentation works even in idle panels.
  await evaluate("await window.__TAURI_INTERNALS__.invoke('client_machines');return true");
  await evaluate(`if(document.querySelector('dialog[open]'))throw new Error('Native phase is obscured by an open modal');window.__noliQualification={markdown:{},highlights:0,highlightMs:0};
    const state=window.__qualificationPhase={frames:[],frameGapTimeline:[],frameGapTimelineDropped:0,inputs:[],longTasks:[],last:performance.now(),stop:false,timers:[],draftStart:document.querySelector('.thread .composer-slot .prompt-input')?.textContent?.length??null,longTasksSupported:PerformanceObserver.supportedEntryTypes?.includes('longtask')??false};
    if(state.longTasksSupported){state.observer=new PerformanceObserver(list=>{for(const entry of list.getEntries())state.longTasks.push(entry.duration)});state.observer.observe({entryTypes:['longtask']})}
    const frame=now=>{if(state.stop)return;const gap=now-state.last;state.frames.push(gap);if(gap>50){if(state.frameGapTimeline.length<128)state.frameGapTimeline.push({atUnixMs:performance.timeOrigin+now,durationMs:gap});else state.frameGapTimelineDropped++;}state.last=now;state.frame=requestAnimationFrame(frame)};state.frame=requestAnimationFrame(frame);
    ${options.input ? `const type=()=>{if(state.stop)return;const input=document.querySelector('.thread .composer-slot .prompt-input[contenteditable="true"]');if(input){input.focus();const started=performance.now();input.dispatchEvent(new KeyboardEvent('keydown',{key:'x',bubbles:true}));input.textContent+='x';input.dispatchEvent(new InputEvent('input',{data:'x',inputType:'insertText',bubbles:true}));requestAnimationFrame(()=>state.inputs.push(performance.now()-started));}state.timers.push(setTimeout(type,100));};type();` : ""}
    ${options.start ?? ""};return true;`);
  const profileDir = out.replace(/\.json$/, "") + ".profiles";
  await mkdir(profileDir, { recursive: true });
  const profilePath = join(profileDir, `${name}.${process.platform === "darwin" ? "sample.txt" : "perf.data"}`);
  const profileCommand = process.platform === "darwin" ? ["sample", String(pid), String(Math.max(1, Math.floor(durationMs / 1000))), "10", "-file", profilePath] : ["perf", "record", "-F", "99", "-g", "-t", String(pid), "-o", profilePath, "--", "sleep", String(durationMs / 1000)];
  let profile: Subprocess | null = null, profileError: string | null = null;
  if (shellProfile === "native") try { profile = Bun.spawn(profileCommand, { stdout: "ignore", stderr: Bun.file(join(profileDir, `${name}.profile-errors.txt`)) }); } catch (error) { profileError = String(error); }
  const queue: { pendingBytes: number; unackedBytes: number; oldestMs: number }[] = [], main: number[] = [];
  const serverReads: number[] = [], serverReadControllerRoundTrips: number[] = [];
  const observedAges: number[] = [];
  let nextRead = Date.now();
  const end = Date.now() + durationMs;
  while (Date.now() < end) {
    const sample = object(await command({ operation: "queue" }));
    queue.push({ pendingBytes: numeric(sample.pendingBytes), unackedBytes: numeric(sample.unackedBytes), oldestMs: sample.oldestMs === null ? 0 : numeric(sample.oldestMs) });
    main.push(numeric(object(await command({ operation: "main_thread" })).dispatchMs));
    if (options.eventFreshness) {
      const observed = object(await evaluate("const text=document.querySelector('.thread')?.textContent??'';const matches=Array.from(text.matchAll(/native-(\\d+) /g));return {index:matches.length?Number(matches.at(-1)[1]):null}"));
      if (typeof observed.index === "number") { const emitted = foregroundChunks.get(observed.index); if (emitted !== undefined) observedAges.push(Date.now() - emitted); }
    }
    if (options.serverProgress && Date.now() >= nextRead) {
      const started = performance.now();
      const invokeElapsedMs = await evaluate("const started=performance.now();await window.__TAURI_INTERNALS__.invoke('client_call',{machineId:'local',call:{command:{command:'server.info'},expected:null}});return performance.now()-started;");
      if (typeof invokeElapsedMs !== "number") throw new Error("Missing in-page server-read duration");
      serverReads.push(invokeElapsedMs);
      serverReadControllerRoundTrips.push(performance.now() - started);
      nextRead = Date.now() + 500;
    }
    await Bun.sleep(Math.min(100, Math.max(0, end - Date.now())));
  }
  const metrics = phaseMetrics(await evaluate(`const s=window.__qualificationPhase;s.stop=true;cancelAnimationFrame(s.frame);for(const t of s.timers)clearTimeout(t);s.observer?.disconnect();return {frames:s.frames,frameGapTimeline:s.frameGapTimeline,frameGapTimelineDropped:s.frameGapTimelineDropped,inputs:s.inputs,longTasks:s.longTasks,longTasksSupported:s.longTasksSupported,markdown:window.__noliQualification,radio:document.querySelector('#inbox-sidebar .app-nav .radio-tool')?.getAttribute('aria-label')??null,visibility:document.visibilityState,focused:document.hasFocus(),draft:document.querySelector('.thread .composer-slot .prompt-input')?.textContent?.length??null,draftStart:s.draftStart};`));
  const shell = object(await command({ operation: "shell_samples" }));
  const dispatch = numbers(shell.dispatchMs), synchronous = numbers(shell.commandMs);
  const result = {
    name, durationMs, ordinary: options.ordinary !== false,
    startedAtUnixMs, finishedAtUnixMs: Date.now(),
    inputSamples: metrics.inputs.length, inputP95Ms: pct(metrics.inputs, .95),
    draftLength: metrics.draft, draftChanged: metrics.draft !== null && metrics.draftStart !== null && metrics.draft > metrics.draftStart,
    frameSamples: metrics.frames.length, frameP95Ms: pct(metrics.frames, .95), frameMaxMs: Math.max(0, ...metrics.frames), frameGaps: metrics.frames.filter(ms => ms > 50),
    frameGapTimeline: metrics.frameGapTimeline, frameGapTimelineDropped: metrics.frameGapTimelineDropped,
    longTasks: metrics.longTasksSupported ? metrics.longTasks : null, markdown: metrics.markdown, radio: metrics.radio, visibility: metrics.visibility, focused: metrics.focused,
    queue: { samples: queue.length, maxPendingBytes: Math.max(0, ...queue.map(item => item.pendingBytes)), maxUnackedBytes: Math.max(0, ...queue.map(item => item.unackedBytes)), maxOldestMs: Math.max(0, ...queue.map(item => item.oldestMs)) },
    mainThread: { intervalMs: 50, samples: dispatch.length, dispatchP95Ms: pct(dispatch, .95), dispatchMaxMs: Math.max(0, ...dispatch), commandSamples: synchronous.length, commandP95Ms: pct(synchronous, .95), commandMaxMs: Math.max(0, ...synchronous), dropped: numeric(shell.dropped), onDemandP95Ms: pct(main, .95) },
    serverReads: { samples: serverReads.length, p95Ms: pct(serverReads, .95), maxMs: Math.max(0, ...serverReads) },
    serverReadControllerRoundTrips: { samples: serverReadControllerRoundTrips.length, p95Ms: pct(serverReadControllerRoundTrips, .95), maxMs: Math.max(0, ...serverReadControllerRoundTrips) },
    producerToDom: options.eventFreshness ? { samples: observedAges.length, p95Ms: pct(observedAges, .95), maxMs: observedAges.length ? Math.max(...observedAges) : null } : null,
  };
  const profileExit = profile ? await profile.exited : null;
  Object.assign(result, { shellCpuProfile: shellProfile === "none" ? null : { tool: profileCommand[0], report: `${basename(profileDir)}/${basename(profilePath)}`, exitCode: profileExit, error: profileError, scope: process.platform === "darwin" ? "owned native shell, all threads; not a WebView long-task measurement" : "owned native shell main thread; not a WebView long-task measurement" } });
  if (shellProfile === "native" && profileExit !== 0) report.unsupported?.push(`${name}: owned-shell CPU profile unavailable, exit ${profileExit}; fixed-rate main-loop and synchronous invoke timings retained instead`);
  report.phases.push(result);
  const checks = nativePhaseChecks(result, options);
  if (options.eventFreshness) checks.push(...nativeFreshnessChecks(observedAges));
  if (options.serverProgress) checks.push(...nativeServerReadChecks(serverReads));
  Object.assign(result, { checks });
  for (const check of checks) if (!check.pass) report.failures.push(`${name}: ${check.name} ${check.value}`);
  await writeFile(out, JSON.stringify(report, null, 2) + "\n");
  console.log(`${name}: input p95 ${result.inputP95Ms}, frame p95 ${result.frameP95Ms}, queue age ${result.queue.maxOldestMs}`);
  return result;
}
let threads: string[] = [];
async function send(id: string, text: string) { return call({ command: "turns.send", thread_id: id, turn_id: crypto.randomUUID(), text, images: [], delivery: "prompt" }); }
async function select(id: string) { await waitFor(`return !!document.querySelector('[data-thread-key="local/${id}"] .row-hit')`); await click(`[data-thread-key="local/${id}"] .row-hit`); await waitFor("return !!document.querySelector('.thread .composer-slot .prompt-input, .thread .composer-slot textarea')"); }
// A thread-less chat: New thread's project palette, then its real "No project" row.
async function newChat() {
  await click('#inbox-sidebar button[aria-label="New thread"]');
  await waitFor("return [...document.querySelectorAll('dialog[aria-label=\"Choose a project\"][open] [role=\"option\"]')].some(row=>row.textContent.includes('No project'))");
  await evaluate("[...document.querySelectorAll('dialog[aria-label=\"Choose a project\"][open] [role=\"option\"]')].find(row=>row.textContent.includes('No project')).click();return true");
  await waitFor("return !document.querySelector('dialog[open]')&&!!document.querySelector('.thread .composer-slot .prompt-input[contenteditable=\"true\"]')");
}
async function verifyDurableText(id: string, expected: string) {
  const expectedHash = new Bun.CryptoHasher("sha256").update(expected).digest("hex");
  const deadline = Date.now() + 120_000;
  while (true) {
    const actual = object(await evaluate(`const read=async command=>await window.__TAURI_INTERNALS__.invoke('client_call',{machineId:'local',call:{command,expected:null}});const tree=await read({command:'threads.bindings',thread_id:${JSON.stringify(id)},binding_id:null});const page=await read({command:'threads.binding_history',thread_id:${JSON.stringify(id)},binding_id:tree.result.binding_id,before:null,limit:50});const item=page.result.items.filter(item=>item.body.kind==='assistant').at(-1);const text=item?.body.blocks.filter(block=>block.type==='text').map(block=>block.text).join('')??'';const bytes=new TextEncoder().encode(text);const digest=new Uint8Array(await crypto.subtle.digest('SHA-256',bytes));return {bytes:bytes.length,sha256:Array.from(digest,value=>value.toString(16).padStart(2,'0')).join('')};`));
    if (actual.bytes === expected.length && actual.sha256 === expectedHash) return { bytes: actual.bytes, sha256: expectedHash, exact: true };
    if (Date.now() >= deadline) throw new Error(`Durable fixture text mismatch: expected ${expected.length} bytes ${expectedHash}; observed ${JSON.stringify(actual)}`);
    await Bun.sleep(200);
  }
}
async function nativeUntil(request: object, ready: (value: Record<string, unknown>) => boolean, timeout = 30_000) {
  const deadline = Date.now() + timeout;
  while (true) {
    const value = object(await command(request));
    if (ready(value)) return value;
    if (Date.now() >= deadline) throw new Error(`Native control deadline: ${JSON.stringify(request)} ${JSON.stringify(value)}`);
    await Bun.sleep(100);
  }
}
async function fileUntil(path: string, ready: (value: Record<string, unknown>) => boolean) {
  const deadline = Date.now() + 30_000;
  while (true) {
    let value: Record<string, unknown> | null = null;
    try { value = object(JSON.parse(await readFile(path, "utf8"))); } catch (error) { if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error; }
    if (value && ready(value)) return value;
    if (Date.now() >= deadline) throw new Error(`Native server gate deadline: ${JSON.stringify(value)}`);
    await Bun.sleep(100);
  }
}
const digest = (text: string) => new Bun.CryptoHasher("sha256").update(text).digest("hex");
async function qualifyIo() {
  const io: Record<string, unknown> = { shell: [], server: [] };
  Object.assign(report, { executionBoundaries: io });
  for (const id of threads.slice(1)) await call({ command: "turns.interrupt", thread_id: id });
  const quietDeadline = Date.now() + 30_000;
  while (active > 0 && Date.now() < quietDeadline) await Bun.sleep(100);
  for (const id of threads.slice(1)) await send(id, "QUALIFICATION-STREAM concurrent slow I/O probe");
  const backgroundDeadline = Date.now() + 60_000;
  while (active < 9 && Date.now() < backgroundDeadline) await Bun.sleep(100);
  io.background = { activeProducers: active, workspaceCount: threads.length };
  if (active < 9) throw new Error("Slow I/O qualification never reached nine real background producers");
  for (const [index, cancel] of [false, true, false].entries()) {
    const job = object(await command({ operation: "io_start", bytes: 1 << 20, seed: cancel ? 37 : index === 0 ? 61 : 83 })), id = numeric(job.id);
    const held = await nativeUntil({ operation: "io_status" }, value => value.active !== null && object(object(value.active).gate).reached === true);
    if (held.activeWorkers !== 1 || held.queuedWorkers !== 0 || object(object(held.active).gate).held !== true) throw new Error("Shell attachment admission/gate positive control failed");
    await phase(`native-shell-disk-${id}-${cancel ? "cancel" : "commit"}`, 4000, { input: true, historical: true, serverProgress: true });
    await command({ operation: cancel ? "io_cancel" : "io_release", id });
    const finished = await nativeUntil({ operation: "io_status" }, value => value.active === null);
    const results = finished.results;
    if (!Array.isArray(results)) throw new Error("Missing shell worker results");
    const result = object(results.at(-1));
    if (result.saved !== !cancel || object(result.verification).integrityOk !== true || object(result.gate).timedOut === true) throw new Error(`Shell worker lost final/cancelled bytes: ${JSON.stringify(result)}`);
    (io.shell as unknown[]).push({ held, finished });
  }
  const root = dirname(socket), managed = join(root, "data/managed-omp"), activePath = join(managed, "active.json"), journalPath = join(managed, "activation.json");
  for (const [index, cancel] of [true, false].entries()) {
    const id = index + 1, before = await readFile(activePath, "utf8"), selection = object(JSON.parse(before));
    if (typeof selection.state_generation !== "string") throw new Error("Native managed generation is missing");
    const journal = JSON.stringify({ selection, old_root: null, new_root: join(managed, "generations", selection.state_generation, "root"), published: true });
    await writeFile(journalPath, journal, { mode: 0o600 });
    await writeFile(join(root, "server-io.arm.json"), JSON.stringify({ id, point: "activation_recovery" }), { mode: 0o600 });
    await call({ command: "omp.update" });
    const statusPath = join(root, "server-io.status.json");
    const held = await fileUntil(statusPath, value => value.id === id && value.held === true);
    if (held.workerLimit !== 1 || held.queuedWorkers !== 0) throw new Error("Server worker admission is not bounded");
    await phase(`native-server-recovery-${cancel ? "cancel" : "commit"}`, 4000, { input: true, historical: true, serverProgress: true });
    await writeFile(join(root, cancel ? "server-io.cancel.json" : "server-io.release.json"), JSON.stringify({ id }), { mode: 0o600 });
    const finished = await fileUntil(statusPath, value => value.id === id && value.outcome === (cancel ? "cancelled" : "completed"));
    const afterJournal = await readFile(journalPath, "utf8"), afterSelection = await readFile(activePath, "utf8");
    const exact = cancel ? afterJournal === journal && afterSelection === before : JSON.parse(afterJournal) === null;
    (io.server as unknown[]).push({ held, finished, exact, journalBeforeSha256: digest(journal), journalAfterSha256: digest(afterJournal), selectionBeforeSha256: digest(before), selectionAfterSha256: digest(afterSelection) });
    if (!exact) throw new Error("Server recovery cancelled or published the wrong durable state");
    await waitFor("const value=await window.__TAURI_INTERNALS__.invoke('client_call',{machineId:'local',call:{command:{command:'server.info'},expected:null}});return !value.result.omp_setup.update.updating", 120_000);
  }
  const after = await verifyDurableText(threads[0]!, shortReply);
  Object.assign(io, { finalTextUnchanged: after });
}
async function qualifyDictation() {
  const result: Record<string, unknown> = { input: "checked-in synthetic speech WAV; no microphone", cancelled: [] };
  Object.assign(report, { dictation: result });
  await command({ operation: "dictation", action: "prepare" });
  const ready = await nativeUntil({ operation: "dictation", action: "status" }, value => {
    const status = object(value.status);
    if (status.error) throw new Error(`Real native dictation preparation failed: ${status.error}`);
    return value.currentModel === "moonshine-tiny";
  }, 300_000);
  result.prepared = ready;
  for (const cancel of [false, true]) {
    const recordingId = crypto.randomUUID();
    const started = object(await command({ operation: "dictation", action: "start", recordingId, audioPath: join(dirname(socket), "dictation-fixture.wav") }));
    if (numeric(started.fixtureBytes) === 0 || numeric(started.fixtureSamples) === 0) throw new Error("Real dictation fixture did not reach capture");
    await phase(`native-dictation-${cancel ? "cancel" : "capture"}`, 4000, { input: true, serverProgress: true });
    if (cancel) {
      await evaluate(`await window.__TAURI_INTERNALS__.invoke('dictation_cancel',{recordingId:${JSON.stringify(recordingId)}});return true`);
      const stopped = object(await command({ operation: "dictation", action: "status" }));
      await phase("native-dictation-after-cancel", 4000, { input: true, serverProgress: true });
      const later = object(await command({ operation: "dictation", action: "status" }));
      if (object(later.recording).phase !== "cancelled" || object(later.recording).text !== null || object(stopped.recording).transcript_revisions !== object(later.recording).transcript_revisions) throw new Error("Cancelled dictation published a stale transcript");
      (result.cancelled as unknown[]).push({ started, stopped, later });
    } else {
      await evaluate(`window.__qualificationDictationStop={pending:true};window.__TAURI_INTERNALS__.invoke('dictation_stop',{recordingId:${JSON.stringify(recordingId)}}).then(text=>window.__qualificationDictationStop={pending:false,text},error=>window.__qualificationDictationStop={pending:false,error:String(error)});return true`);
      await phase("native-dictation-transcribe", 8000, { input: true, serverProgress: true });
      const final = object(await waitFor("return window.__qualificationDictationStop?.pending===false?window.__qualificationDictationStop:false", 120_000));
      if (!nativeDictationStopSucceeded(final)) throw new Error(`Native speech transcription failed: ${JSON.stringify(final)}`);
      result.completed = { started, final, status: await command({ operation: "dictation", action: "status" }) };
    }
  }
}
try {
  await waitFor("return !!document.querySelector('.app-nav')", 120_000);
  // Dismiss the real first-run dialogs through their Close buttons; preparation keeps running.
  await waitFor("const setup=document.querySelector('dialog.omp-setup[open]');if(setup){setup.querySelector('footer button')?.click();return false;}const palette=document.querySelector('dialog[aria-label=\"Choose a project\"][open]');if(palette){palette.querySelector('button[aria-label=\"Close project picker\"]')?.click();return false;}return !document.querySelector('dialog[open]')");
  report.environment = object(await evaluate("return {userAgent:navigator.userAgent,viewport:{width:innerWidth,height:innerHeight},longTasksSupported:PerformanceObserver.supportedEntryTypes?.includes('longtask')??false}"));
  report.unsupported = report.environment?.longTasksSupported === true ? [] : ["WebKit does not expose longtask PerformanceObserver entries; no zero-long-task claim is made"];
  const configuration = JSON.stringify([{ base_url: `${upstream.url}v1/`, models: [{ id: "stable", protocol: "open_ai_chat", capabilities: { context_window: 32768, max_output_tokens: 4096, tools: true, parallel_tools: true, reasoning: false, efforts: [], image_in: false, file_in: false, audio_in: false, image_out: false, structured_output: false, prompt_cache: false, controls: { max_tokens: true, temperature: true, top_p: true, stop: true, service_tier: false } } }] }]);
  await call({ command: "gateway", request: { op: "compatible.set", configuration } });
  await call({ command: "gateway", request: { op: "keys.add", secret: "disposable-qualification-not-a-credential", provider: "open_ai_compatible", label: "Disposable qualification model", base_url: `${upstream.url}v1`, sync: "this_machine" } });
  await call({ command: "server.rescan" });
  await newChat();
  await phase("native-no-selected-thread", 4000, { input: true });
  for (const [name, selector] of [["settings",'.app-nav [data-view="settings"]'],["usage",'.app-nav [data-view="usage"]']] as const) {
    await click(selector); await phase(`native-empty-${name}`, 4000, { hidden: true }); await click('.page-header .back-button');
  }
  const preparationDeadline = Date.now() + 300_000;
  while (true) {
    const info = object(object(await call({ command: "server.info" })).result), setup = object(info.omp_setup);
    Object.assign(report, { managedRuntime: setup });
    const progress = setup.install === null ? null : object(setup.install);
    if (progress?.error) throw new Error(`Packaged private OMP preparation failed: ${String(progress.error)}`);
    if (typeof object(setup.update).current_version === "string") break;
    if (Date.now() >= preparationDeadline) throw new Error("Packaged private OMP preparation deadline");
    await Bun.sleep(500);
  }
  const threadSettings = { approval: "never", model: "noli-openai-chat/stable", thinking: "off", profile: null, prewalk: { enabled: false } };
  const projectPath = join(dirname(socket), "qualification-project"), gitHome = join(dirname(socket), "git-home");
  await mkdir(projectPath); await mkdir(gitHome);
  const gitEnv = { PATH: process.env.PATH ?? "/usr/bin:/bin", HOME: gitHome, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: "/dev/null", GIT_TERMINAL_PROMPT: "0" };
  for (const args of [["init", "--initial-branch=qualification"], ["-c", "core.hooksPath=/dev/null", "-c", "commit.gpgsign=false", "-c", "user.name=Qualification", "-c", "user.email=qualification@example.invalid", "commit", "--allow-empty", "-m", "Disposable qualification base"]]) {
    const git = Bun.spawnSync(["git", ...args], { cwd: projectPath, env: gitEnv, stdout: "pipe", stderr: "pipe" });
    if (git.exitCode !== 0) throw new Error(`Disposable Git fixture: ${git.stderr.toString()}`);
  }
  const project = object(object(await call({ command: "projects.add", source: { kind: "local_folder", path: projectPath, create: false }, settings: threadSettings })).result);
  const projectId = object(project.project).id, firstThread = object(project.thread).id;
  if (typeof projectId !== "string" || typeof firstThread !== "string") throw new Error("Missing disposable project/thread identities");
  threads.push(firstThread);
  const workspacePaths = new Set([object(object(project.thread).workspace).path]);
  for (let index = 1; index < 10; index++) {
    const response = object(await call({ command: "threads.create", project_id: projectId, title: `Qualification ${index}`, worktree: true, base: "refs/heads/qualification", settings: threadSettings }));
    const id = object(response.result).id;
    if (typeof id !== "string") throw new Error("Missing native thread identity");
    const workspace = object(object(response.result).workspace);
    if (workspace.kind !== "worktree" || typeof workspace.path !== "string" || workspacePaths.has(workspace.path)) throw new Error("Background producer did not receive an independent worktree");
    workspacePaths.add(workspace.path);
    threads.push(id);
  }
  await select(threads[0]!);
  await evaluate("window.__noliQualification={markdown:{},highlights:0,highlightMs:0};return true");
  await send(threads[0]!, "QUALIFICATION-SHORT historical code block");
  const firstReply = await waitFor("const error=document.querySelector('.thread .error-event');return error?{failure:error.textContent}:document.querySelector('.thread')?.textContent?.includes('Qualified deterministic native reply.')", 180_000);
  if (firstReply !== true) throw new Error(JSON.stringify(firstReply));
  const control = object(await evaluate("return {parses:Object.values(window.__noliQualification.markdown).reduce((sum,count)=>sum+count,0),highlights:window.__noliQualification.highlights}"));
  Object.assign(report, { instrumentationControl: control });
  if (numeric(control.parses) === 0 || numeric(control.highlights) === 0) throw new Error("Native parser/highlighter instrumentation positive control failed");
  const seedIntegrity = await verifyDurableText(threads[0]!, shortReply);
  Object.assign(report, { seedIntegrity });
  await phase("native-idle-selected", 4000, { input: true, historical: true });
  await send(threads[1]!, "QUALIFICATION-STREAM A replies while B stays selected");
  await waitForProducer("stream");
  await phase("native-background-a-selected-b", 4000, { input: true, historical: true });
  for (const id of threads.slice(2)) await send(id, "QUALIFICATION-STREAM eight background producers");
  const manyDeadline = Date.now() + 120_000;
  while ((active < 9 || requests.filter(request => request.mode === "stream").length < 9) && Date.now() < manyDeadline) await Bun.sleep(100);
  const backgroundControl = { distinctWorkspaces: workspacePaths.size, activeProducers: active, streamRequests: requests.filter(request => request.mode === "stream").length };
  const backgroundChecks = nativeBackgroundChecks(backgroundControl);
  Object.assign(report, { backgroundControl: { ...backgroundControl, checks: backgroundChecks } });
  if (backgroundChecks.some(check => !check.pass)) throw new Error("Nine independent background producers never reached the real upstream concurrently");
  await phase("native-many-background-threads", 4000, { input: true, historical: true });
  await newChat();
  await phase("native-background-no-selected-thread", 4000, { input: true });
  await select(threads[0]!);
  for (const [name, selector] of [["settings",'.app-nav [data-view="settings"]'],["usage",'.app-nav [data-view="usage"]']] as const) { await click(selector); await phase(`native-${name}-hidden`, 4000, { hidden: true }); await click('.page-header .back-button'); }
  await select(threads[0]!);
  await send(threads[0]!, "QUALIFICATION-STREAM foreground selected reply");
  await phase("native-foreground-reply", 4000, { input: true, eventFreshness: true });
  await call({ command: "turns.interrupt", thread_id: threads[0]! });
  await waitFor("return document.querySelector('button[aria-label=\"Show changes\"]')?.disabled===false", 120_000);
  await click('button[aria-label="Show changes"]');
  await waitFor("return document.querySelector('.thread-head .agent-crumb')?.textContent==='Changes'");
  await phase("native-changes", 4000, { hidden: true });
  await click('.back-button');
  try {
    Object.assign(report, { agentHubControl: await evaluate("const event=new KeyboardEvent('keydown',{key:'a',code:'KeyA',altKey:true,bubbles:true,cancelable:true,view:window});window.dispatchEvent(event);return {handled:event.defaultPrevented,openDialogs:document.querySelectorAll('dialog[open]').length,header:document.querySelector('.thread-head')?.textContent?.slice(-500)??null}") });
    await waitFor("return !!document.querySelector('.agent-hub:not([hidden])')", 5000);
    await phase("native-agent-hub", 4000, { hidden: true });
  } catch (error) { report.failures.push(`Native agent-hub scenario: ${String(error)}`); }
  await click('.thread-head .crumb.title');
  await send(threads[0]!, "QUALIFICATION-LOG real cumulative bash output");
  await waitForProducer("log");
  await phase("native-large-tool-log", 8000, { input: true });
  try {
  // Mute before enabling the real native player. This never touches system audio.
  await evaluate("localStorage.setItem('noli.radio.local.volume','0');localStorage.setItem('noli.radio.enabled','true');window.dispatchEvent(new CustomEvent('noli:radio-enabled',{detail:true}));return true");
  // The radio lives in the inbox rail's tools; its picker holds transport, volume and status.
  const radioTool = "#inbox-sidebar .app-nav .radio-tool";
  await waitFor(`return !!document.querySelector(${JSON.stringify(radioTool)})`);
  await click(radioTool);
  await waitFor("return !!document.querySelector('.picker input[aria-label=\"Radio volume\"]')");
  await evaluate("const volume=document.querySelector('.picker input[aria-label=\"Radio volume\"]');volume.value='0';volume.dispatchEvent(new Event('input',{bubbles:true}));return true");
  await waitFor("return !!document.querySelector('.picker button[aria-label=\"Unmute radio\"]')");
  await phase("native-radio-startup", 12000, { input: true, start: "document.querySelector('.picker button[aria-label=\"Play radio\"]')?.click()" });
  const radioReadiness = object(await waitFor(`const tool=document.querySelector(${JSON.stringify(radioTool)});const status=document.querySelector('.picker .status')?.textContent??'';return tool?.getAttribute('aria-label')==='Radio, playing'&&tool.classList.contains('live')?{live:true}:status.includes('unavailable')?{error:status}:false`, 90_000));
  Object.assign(report, { radioReadiness });
  if (radioReadiness.error) throw new Error(String(radioReadiness.error));
  // Typing while the picker stays open is measured separately: steady listening uses the rail.
  await phase("native-radio-picker-open", 4000, { input: true, ordinary: false });
  await click('.picker button[aria-label="Close radio picker"]');
  await waitFor("return !document.querySelector('.picker')");
  await phase("native-radio-steady", 4000, { input: true });
  await click('.app-nav [data-view="settings"]');
  await phase("native-radio-hidden", 4000, { hidden: true });
  await click('.page-header .back-button');
  await evaluate(`const tool=document.querySelector(${JSON.stringify(radioTool)});if(tool?.getAttribute('aria-expanded')!=='true')tool?.click();return true`);
  await waitFor("return !!document.querySelector('.picker button[aria-label=\"Pause radio\"]')");
  await click('.picker button[aria-label="Pause radio"]');
  await click('.picker button[aria-label="Close radio picker"]');
  } catch (error) {
    report.failures.push(`Native radio scenario: ${String(error)}`);
    await evaluate("document.querySelector('.picker button[aria-label=\"Pause radio\"]')?.click();document.querySelector('.picker button[aria-label=\"Close radio picker\"]')?.click();return true");
  }
  try { await qualifyIo(); } catch (error) { report.failures.push(`Native execution-boundary scenario: ${String(error)}`); }
  try { await qualifyDictation(); } catch (error) { report.failures.push(`Native fixture dictation scenario: ${String(error)}`); }
  report.provider = { requests, activeAtEnd: active };
  report.unsupported.push("Allocation measurements require a separate native.ts --allocation-profiler leaks launch on macOS or launch-time heaptrack on Linux. This timing campaign does not satisfy the allocation gate; RSS is not an allocation count.");
  await send(threads[0]!, "QUALIFICATION-LARGE one-off four MiB response");
  await waitForProducer("huge");
  await phase("native-one-off-huge-payload", 8000, { input: true, ordinary: false });
  const hugeIntegrity = await verifyDurableText(threads[0]!, hugeReply);
  Object.assign(report, { hugeIntegrity });
} catch (error) {
  report.failures.push(error instanceof Error ? error.message : String(error));
  try { Object.assign(report, { fixtureFailure: await evaluate("return document.querySelector('.thread')?.textContent?.slice(-12000)??document.body.textContent?.slice(-12000)??''") }); } catch {}
}
finally {
  // The runner's long idle follows this campaign: stop every turn through the real
  // interrupt command first, so idle samples measure a settled app, not aborted streams.
  const settleDeadline = Date.now() + 30_000;
  const activeBeforeSettle = active;
  try { for (const id of threads) await call({ command: "turns.interrupt", thread_id: id }); } catch (error) { report.failures.push(`Native end-of-campaign interrupt failed: ${String(error)}`); }
  while (active > 0 && Date.now() < settleDeadline) await Bun.sleep(100);
  report.provider = { requests, activeAtEnd: active };
  Object.assign(report, { settledForIdle: { activeBeforeSettle, activeAfterSettle: active } });
  if (active > 0) report.failures.push(`Native producers still streaming ${active} responses 30 s after interrupt; the following idle is not at rest`);
  upstream.stop(true);
  await mkdir(dirname(out), { recursive: true }); await writeFile(out, JSON.stringify(report, null, 2) + "\n");
}
if (report.failures.length) { console.error(report.failures.join("\n")); process.exitCode = 1; }
else console.log(`native campaign written: ${out}`);
