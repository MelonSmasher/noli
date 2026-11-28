#!/usr/bin/env bun
// Long-thread responsiveness profile (issue #326).
//
//   bun install --cwd app/scripts/qualification
//   bun app/scripts/qualification/long-thread.ts --app app --engine webkit --out webkit.json
//
// Opens the synthetic integrator-shaped thread (app/scripts/background-profile/
// ipc.js `shape=integrator`: 2,848 items in 154 turns, the current turn 862
// items long and ending in a 300-entry work log) in a counter-instrumented,
// unminified Vite build of the app, with an agent working on it, and
// measures in WebKit or Chromium:
//   - keystroke-to-paint latency while typing into the dock, idle and live;
//   - main-thread time per live event (the store's application and Svelte's
//     flush, and the next frame; Chromium adds DevTools task time and CPU
//     profiles of the busiest functions);
//   - wheel scrolling frame intervals, thread switch time and DOM size.
// `--warm N` first replays N agent cycles, like a thread left open while its
// agent works for hours; `--items` and `--cap` (the server's snapshot cap,
// 500 in production) change the history the store holds. `--trace DIR` saves
// a Chromium performance trace of the live phase. The report holds counts and
// timings only, never fixture text. It declares its own page globals, so it
// is typechecked on its own, not in this directory's tsconfig with qualify.ts.
import { chromium, webkit, type Page, type BrowserContext, type CDPSession } from "playwright";
import { existsSync, mkdtempSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { extname, join, resolve, sep } from "node:path";
import { tmpdir } from "node:os";

const usage = "bun long-thread.ts (--app APP_DIR | --build BUILD) --out REPORT.json [--engine webkit|chromium] [--items 2848] [--cap 0] [--warm 0] [--agents 0] [--live 0] [--runs 2] [--keys 40] [--live-ms 4000] [--trace DIR] [--screenshot DIR] [--verbose]";
const args = process.argv.slice(2);
const arg = (name: string, fallback?: string) => { const i = args.indexOf(`--${name}`); return i < 0 ? fallback : args[i + 1]; };
const count = (name: string, fallback: number) => { const value = Number(arg(name, String(fallback))); if (!Number.isFinite(value) || value < 0) throw new Error(`--${name} must be a non-negative number`); return value; };
const out = arg("out");
if (!out) throw new Error(usage);
const engine = arg("engine", "webkit")!;
if (engine !== "webkit" && engine !== "chromium") throw new Error(usage);
const items = count("items", 2848), cap = count("cap", 0), warm = count("warm", 0), runs = count("runs", 2), keys = count("keys", 40), liveMs = count("live-ms", 4000);
const agents = count("agents", 0), live = count("live", 0);
if (live > agents || !Number.isInteger(agents) || !Number.isInteger(live)) throw new Error("--agents and --live must be integers with live <= agents");
const traceDir = arg("trace"), screenshotDir = arg("screenshot");
const here = import.meta.dir, profile = join(here, "../background-profile");

async function run(command: string[], cwd: string): Promise<void> {
  const child = Bun.spawn(command, { cwd, stdout: "pipe", stderr: "pipe" });
  const [stderr, code] = await Promise.all([new Response(child.stderr).text(), child.exited]);
  if (code !== 0) throw new Error(`${command.join(" ")} failed (${code}): ${stderr.slice(-2000)}`);
}
let build = arg("build") ? resolve(arg("build")!) : null;
if (arg("app")) {
  const app = resolve(arg("app")!);
  if (!existsSync(join(app, "../packages/contracts/src/generated/client-api.ts"))) await run(["bun", "run", "gen:types"], app);
  const copy = join(mkdtempSync(join(tmpdir(), "noli-long-thread-")), "app");
  await run([process.execPath, join(profile, "prepare.ts"), app, copy], here);
  // Unminified, so CPU profiles name the functions that do the work.
  await run(["bun", "x", "vite", "build", "--minify", "false"], copy);
  build = join(copy, "build");
}
if (!build || !existsSync(join(build, "index.html"))) throw new Error(usage);
const root = build;
const server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch(req) {
  const path = resolve(root, "." + decodeURIComponent(new URL(req.url).pathname));
  if (path !== root && !path.startsWith(root + sep)) return new Response("Not found", { status: 404 });
  const file = existsSync(path) && !statSync(path).isDirectory() ? path : join(root, "index.html");
  return new Response(Bun.file(file), { headers: { "cache-control": "no-store", ...(extname(file) === ".js" ? { "content-type": "text/javascript" } : {}) } });
} });
const script = readFileSync(join(profile, "ipc.js"), "utf8") + "\n" + readFileSync(join(profile, "background.js"), "utf8");

type Key = { frame: number; paint: number };
type Batch = { events: number; sync: number; paint: number };
type Timings = Record<string, { count: number; ms: number }>;
type PulledBatch = { envelopes?: { event?: { items?: unknown[] } }[] } | null;
declare global {
  interface Window {
    __TAURI_INTERNALS__: { invoke(cmd: string, args?: unknown): Promise<unknown> };
    __longThread: { state: { keys: Key[]; batches: Batch[]; frames: number[] }; reset(): number; nodes(): number; rows(): number };
    __noliPerf: {
      agent: { start(options?: { hz?: number; prose?: number }): void; stop(): void; replay(cycles: number): Promise<void>; stats(): { events: number; items: number; cycles: number; lastCall: string | null } };
      children: { start(options: { everyMs: number }): void; stop(): void; stats(): object };
      MACHINE: string; THREAD: string;
      report(): { longTasks: { count: number; max: number } };
    };
    __noliBackground: { reset(): number; summary(machine: string, id: string, patch: object): unknown; report(): { timings: Timings } };
  }
}

// Keystroke and delivery probes. A MessageChannel task posted after a frame's
// animation callbacks runs once that frame has been rendered, so "paint" is
// the event's timestamp to the end of the first frame that could show it.
const probe = () => {
  const state = { keys: [] as Key[], batches: [] as Batch[], frames: [] as number[] };
  const after = (fn: () => void) => { const channel = new MessageChannel(); channel.port1.onmessage = () => fn(); channel.port2.postMessage(0); };
  document.addEventListener("keydown", event => {
    if (!event.isTrusted) return;
    const at = event.timeStamp;
    requestAnimationFrame(() => { const frame = performance.now() - at; after(() => state.keys.push({ frame, paint: performance.now() - at })); });
  }, true);
  const frame = (t: number) => { state.frames.push(t); requestAnimationFrame(frame); };
  requestAnimationFrame(frame);
  const internals = window.__TAURI_INTERNALS__;
  const invoke = internals.invoke.bind(internals);
  internals.invoke = async (cmd: string, args?: unknown) => {
    const result: PulledBatch = await invoke(cmd, args) as PulledBatch; // The synthetic shell's pulled batch.
    if (cmd === "client_next" && result?.envelopes) {
      // The store applies every item of a pulled batch in this task, before
      // the MessageChannel task runs.
      const events = result.envelopes.reduce((sum, envelope) => sum + (envelope.event?.items?.length ?? 0), 0);
      const start = performance.now();
      after(() => { const sync = performance.now() - start; requestAnimationFrame(() => after(() => state.batches.push({ events, sync, paint: performance.now() - start }))); });
    }
    return result;
  };
  window.__longThread = {
    state,
    reset() { state.keys.length = 0; state.batches.length = 0; state.frames.length = 0; return performance.now(); },
    nodes: () => document.getElementsByTagName("*").length,
    rows: () => document.querySelectorAll(".thread [data-row-id]").length,
  };
};

const pct = (values: number[], p: number) => { const s = [...values].sort((a, b) => a - b); return s.length ? s[Math.min(s.length - 1, Math.floor(p * (s.length - 1) + 0.5))]! : 0; };
const round = (v: number) => Math.round(v * 10) / 10;
const stats = (values: number[]) => ({ n: values.length, p50: round(pct(values, 0.5)), p95: round(pct(values, 0.95)), max: round(Math.max(0, ...values)), mean: round(values.reduce((a, b) => a + b, 0) / Math.max(1, values.length)) });
const gaps = (frames: number[]) => frames.slice(1).map((t, i) => t - frames[i]!);
const LONG = '[data-thread-key="local/thread-long"] .row-hit';
const SHORT = '[data-thread-key="local/thread-short-1"] .row-hit';
const COMPOSER = ".thread .composer-slot .prompt-input, .thread .composer-slot textarea";
const ready = (page: Page) => page.waitForFunction(() => !!document.querySelector(".thread [data-row-id]") && document.querySelector(".thread .scroll")?.getAttribute("aria-busy") !== "true", undefined, { timeout: 300_000 });
const settle = (page: Page) => page.evaluate(() => {
  const { promise, resolve } = Promise.withResolvers<void>();
  requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
  return promise;
});
// Running/idle threads can move into collapsed Working/Waiting shelves while
// another thread is selected. Reveal shelves, rather than waiting on an absent row.
async function revealShelves(page: Page) {
  const closed = page.locator('.sidebar .live-shelf > button[aria-expanded="false"]');
  while (await closed.count()) await closed.first().click();
}
/** Resolves true once no frame took longer than 50 ms for `ms`, false after 30 s. */
const quiet = (page: Page, ms = 500) => page.evaluate(ms => {
  const { promise, resolve } = Promise.withResolvers<boolean>();
  const start = performance.now();
  let last = start, calm = start;
  const frame = (t: number) => {
    if (t - last > 50) calm = t;
    last = t;
    if (t - calm >= ms) resolve(true);
    else if (t - start > 30_000) resolve(false);
    else requestAnimationFrame(frame);
  };
  requestAnimationFrame(frame);
  return promise;
}, ms);
const phase = (name: string) => { if (args.includes("--verbose")) console.error(`${new Date().toISOString()} ${engine} ${name}`); };

async function counters(page: Page): Promise<Timings> { return page.evaluate(() => window.__noliBackground.report().timings); }
function delta(after: Timings, before: Timings): Timings {
  const changed: Timings = {};
  for (const [name, t] of Object.entries(after)) {
    const calls = t.count - (before[name]?.count ?? 0);
    if (calls > 0) changed[name] = { count: calls, ms: round(t.ms - (before[name]?.ms ?? 0)) };
  }
  return changed;
}
async function taskMs(cdp: CDPSession | null): Promise<number> {
  if (!cdp) return 0;
  const { metrics } = await cdp.send("Performance.getMetrics");
  return (metrics.find(m => m.name === "TaskDuration")?.value ?? 0) * 1000;
}

async function type(page: Page, n: number, gap: number) {
  const text = "long threads keep typing responsive everywhere ".repeat(4).slice(0, n);
  await page.evaluate(() => window.__longThread.reset());
  for (const char of text) { await page.keyboard.type(char); await page.waitForTimeout(gap); }
  await settle(page);
  await page.waitForTimeout(100);
  return page.evaluate(() => window.__longThread.state.keys.map(k => k.paint));
}

async function measure(context: BrowserContext, index: number) {
  const page = await context.newPage();
  const errors: string[] = [];
  page.on("pageerror", e => errors.push(e.message));
  const cdp = engine === "chromium" ? await context.newCDPSession(page) : null;
  await cdp?.send("Performance.enable");
  const cpu: Record<string, { fn: string; selfMs: number }[]> = {};
  // Chromium only: the busiest functions of one phase, by self time.
  const profiled = async <T>(name: string, work: () => Promise<T>): Promise<T> => {
    if (!cdp) return work();
    await cdp.send("Profiler.enable");
    await cdp.send("Profiler.setSamplingInterval", { interval: 200 });
    await cdp.send("Profiler.start");
    const value = await work();
    const { profile } = await cdp.send("Profiler.stop");
    const self = new Map<string, number>();
    const byId = new Map(profile.nodes.map(node => [node.id, node]));
    const interval = (profile.endTime - profile.startTime) / Math.max(1, profile.samples?.length ?? 1) / 1000;
    for (const id of profile.samples ?? []) {
      const frame = byId.get(id)!.callFrame;
      const key = `${frame.functionName || "(anonymous)"} ${frame.url.split("/").at(-1)}:${frame.lineNumber + 1}`;
      self.set(key, (self.get(key) ?? 0) + interval);
    }
    cpu[name] = [...self].filter(([key]) => !key.startsWith("(idle)") && !key.startsWith("(program)")).sort((a, b) => b[1] - a[1]).slice(0, 20).map(([fn, ms]) => ({ fn, selfMs: round(ms) }));
    return value;
  };
  const result: Record<string, unknown> = { run: index, cpu };
  await page.goto(`http://127.0.0.1:${server.port}/?shape=integrator&items=${items}&snapshotCap=${cap}&backgroundThreads=24&seed=7&agents=${agents}&liveAgents=${live}`);
  await page.locator(".sidebar").waitFor({ timeout: 120_000 });
  await revealShelves(page);
  await page.locator(LONG).waitFor({ timeout: 120_000 });
  await settle(page);

  phase("open");
  let started = performance.now();
  await page.locator(LONG).click();
  await page.locator(COMPOSER).first().waitFor({ timeout: 120_000 });
  await ready(page);
  await settle(page);
  result.openMs = round(performance.now() - started);
  await quiet(page);
  if (warm) {
    phase("warm");
    started = performance.now();
    await page.evaluate(n => window.__noliPerf.agent.replay(n), warm);
    await ready(page);
    result.warmQuiet = await quiet(page, 1000);
    result.warmMs = round(performance.now() - started);
  }
  result.dom = await page.evaluate(() => ({ nodes: window.__longThread.nodes(), rows: window.__longThread.rows() }));
  if (screenshotDir) await page.screenshot({ path: join(screenshotDir, `long-thread-${engine}-open.png`) });

  phase("typing");
  await page.locator(COMPOSER).first().click();
  let before = await counters(page);
  result.typingIdle = stats(await profiled("typingIdle", () => type(page, keys, 40)));
  result.typingIdleCounters = delta(await counters(page), before);

  // A working agent: one event per tick at 30 Hz, like a busy turn.
  phase("live typing");
  await page.evaluate(() => { window.__noliBackground.summary(window.__noliPerf.MACHINE, window.__noliPerf.THREAD, { activity: "running" }); window.__noliPerf.agent.start({ hz: 30 }); });
  if (live) await page.evaluate(() => window.__noliPerf.children.start({ everyMs: 3000 }));
  await page.waitForTimeout(500);
  before = await counters(page);
  result.typingLive = stats(await type(page, keys, 60));
  result.typingLiveCounters = delta(await counters(page), before);

  // Live events alone.
  phase("live");
  if (cdp && traceDir) await cdp.send("Tracing.start", { categories: "devtools.timeline,v8.execute,disabled-by-default-devtools.timeline,disabled-by-default-v8.cpu_profiler", transferMode: "ReturnAsStream" });
  await profiled("live", async () => {
    const eventsBefore = await page.evaluate(() => { window.__longThread.reset(); window.__noliBackground.reset(); return window.__noliPerf.agent.stats().events; });
    const countersBefore = await counters(page);
    const taskBefore = await taskMs(cdp);
    await page.waitForTimeout(liveMs);
    const taskAfter = await taskMs(cdp);
    const live = await page.evaluate(() => ({ events: window.__noliPerf.agent.stats().events, batches: window.__longThread.state.batches, frames: window.__longThread.state.frames, longTasks: window.__noliPerf.report().longTasks }));
    const events = live.events - eventsBefore;
    const frames = gaps(live.frames);
    result.live = {
      events,
      syncMsPerEvent: round(live.batches.reduce((sum, batch) => sum + batch.sync, 0) / Math.max(1, events)),
      batchSync: stats(live.batches.map(batch => batch.sync)),
      batchToPaint: stats(live.batches.map(batch => batch.paint)),
      frameInterval: stats(frames),
      framesOver50: frames.filter(gap => gap > 50).length,
      ...(cdp ? { mainThreadMsPerEvent: round((taskAfter - taskBefore) / Math.max(1, events)), mainThreadBusyPct: round((taskAfter - taskBefore) / liveMs * 100), longTasks: { count: live.longTasks.count, max: live.longTasks.max } } : {}),
      counters: delta(await counters(page), countersBefore),
    };
  });
  if (cdp && traceDir) {
    const { promise, resolve } = Promise.withResolvers<string>();
    cdp.once("Tracing.tracingComplete", ({ stream }) => resolve(stream!));
    await cdp.send("Tracing.end");
    const stream = await promise;
    const chunks: string[] = [];
    for (;;) { const { data, eof } = await cdp.send("IO.read", { handle: stream }); chunks.push(data); if (eof) break; }
    await cdp.send("IO.close", { handle: stream });
    writeFileSync(join(traceDir, `long-thread-${engine}-items${items}-cap${cap}-warm${warm}-run${index}.json`), chunks.join(""));
  }
  await page.evaluate(() => window.__noliPerf.agent.stop());
  await page.evaluate(() => window.__noliPerf.children.stop());
  await quiet(page);
  result.domLive = await page.evaluate(() => ({ nodes: window.__longThread.nodes(), rows: window.__longThread.rows() }));

  // Wheel scrolling up through history.
  phase("scroll");
  const box = (await page.locator(".thread .scroll").boundingBox())!;
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.evaluate(() => window.__longThread.reset());
  const taskScrollBefore = await taskMs(cdp);
  await profiled("scroll", async () => {
    for (let i = 0; i < 60; i++) { await page.mouse.wheel(0, -240); await page.waitForTimeout(16); }
    await settle(page);
  });
  const scrolled = gaps(await page.evaluate(() => window.__longThread.state.frames));
  result.scroll = { frameInterval: stats(scrolled), framesOver50: scrolled.filter(gap => gap > 50).length, ...(cdp ? { mainThreadMs: round(await taskMs(cdp) - taskScrollBefore) } : {}), rows: await page.evaluate(() => window.__longThread.rows()) };

  // Switching to a short thread and back, then typing again while the agent works.
  phase("switch");
  await revealShelves(page);
  started = performance.now();
  await page.locator(SHORT).click();
  await page.waitForFunction(() => document.querySelector('[data-thread-key="local/thread-short-1"]')?.classList.contains("active") && !!document.querySelector(".thread [data-row-id]") && document.querySelector(".thread .scroll")?.getAttribute("aria-busy") !== "true");
  await settle(page);
  result.switchAwayMs = round(performance.now() - started);
  await revealShelves(page);
  started = performance.now();
  await page.locator(LONG).click();
  await ready(page);
  await settle(page);
  result.switchBackMs = round(performance.now() - started);
  // Completed tools can be inside collapsed, windowed work groups. Find uses
  // the real persisted transcript and reveals their group; DOM absence alone
  // is not evidence that the switch lost the agent's work.
  const cycles = await page.evaluate(() => window.__noliPerf.agent.stats().cycles);
  await page.keyboard.press("Control+f");
  await page.getByRole("searchbox", { name: "Find in conversation", exact: true }).fill(`qualification-agent-cycle-${cycles}`);
  await page.waitForFunction(() => {
    const last = window.__noliPerf.agent.stats().lastCall;
    return !!last && !!document.querySelector(`.thread [data-activity-id="${last}"]`);
  }, undefined, { timeout: 30000 });
  result.reopenedAgentWork = true;
  await page.getByRole("button", { name: "Close find", exact: true }).click();
  await quiet(page);
  await page.locator(COMPOSER).first().click();
  await page.evaluate(() => window.__noliPerf.agent.start({ hz: 30 }));
  if (live) await page.evaluate(() => window.__noliPerf.children.start({ everyMs: 3000 }));
  await page.waitForTimeout(500);
  result.typingLiveAfterSwitch = stats(await type(page, keys, 60));
  await page.evaluate(() => window.__noliPerf.agent.stop());
  await page.evaluate(() => window.__noliPerf.children.stop());
  result.children = await page.evaluate(() => window.__noliPerf.children.stats());
  result.errors = errors;
  await page.close();
  return result;
}

const launcher = engine === "webkit" ? webkit : chromium;
const browser = await launcher.launch({ headless: !args.includes("--headed"), ...(engine === "chromium" ? { args: ["--disable-background-timer-throttling", "--disable-renderer-backgrounding"] } : {}) });
const results: unknown[] = [];
try {
  for (let i = 0; i < runs; i++) {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
    await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, route => route.abort());
    await context.addInitScript({ content: script });
    await context.addInitScript(probe);
    try { results.push(await measure(context, i)); } finally { await context.close(); }
    phase(`run ${i} done`);
  }
} finally { await browser.close(); server.stop(); }
writeFileSync(out, JSON.stringify({ engine, version: browser.version(), items, cap, warm, keys, liveMs, agents, liveAgents: live, runs: results }, null, 2) + "\n");
console.log(`wrote ${out}`);
