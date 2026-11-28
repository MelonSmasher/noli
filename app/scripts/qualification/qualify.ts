#!/usr/bin/env bun
// Responsiveness qualification of a production Noli renderer build (issue #45).
//
//   bun install --cwd app/scripts/qualification
//   bun app/scripts/qualification/qualify.ts --app app --machine build-host --out report.json
//
// --app prepares an isolated, counter-instrumented copy of the given app
// directory (app/scripts/background-profile/prepare.ts: marked/highlight.js/
// DOMPurify counters only; product code is otherwise unchanged) and builds it
// with Vite. --build reuses such a build. Every scenario runs in a fresh
// Chromium context against the synthetic Tauri backend in
// app/scripts/background-profile/ipc.js + background.js (deterministic
// fixture text, no network, no user data), and is judged against budgets.json.
// The report contains build provenance, workload parameters, environment and
// counters only: no transcript text, paths outside the build, or secrets.
import { chromium } from "playwright";
import type { Browser, CDPSession, Page } from "playwright";
import { existsSync, mkdtempSync, readFileSync, statSync } from "node:fs";
import { basename, extname, join, resolve, sep } from "node:path";
import { cpus, arch, platform, release, totalmem, tmpdir, loadavg } from "node:os";
import { childLifecycleChecks, childOpeningChecks, childPersistenceChecks, childStatsDelta, childWindowChecks, openingChecks, scheduleToolOutput, type ChildStats, type ChildWindow } from "./checks";
import { createHash } from "node:crypto";

const usage = "bun qualify.ts (--app APP_DIR | --build INSTRUMENTED_BUILD) --out REPORT.json [--machine NAME] [--label NAME] [--git-sha SHA] [--scenarios a,b] [--runs 3] [--duration-ms 4000] [--idle-ms 60000] [--replies 500] [--threads 200] [--cpu-throttle 1] [--chromium PATH] [--headed]";
const args = process.argv.slice(2);
if (args.includes("--help")) { console.log(usage); process.exit(0); }
const arg = (name: string, fallback?: string) => { const i = args.indexOf(`--${name}`); return i < 0 ? fallback : args[i + 1]; };
const number = (name: string, fallback: number) => { const value = Number(arg(name, String(fallback))); if (!Number.isFinite(value) || value <= 0) throw new Error(`--${name} must be positive`); return value; };
const out = arg("out");
if (!out) throw new Error(usage);
const runs = number("runs", 3), durationMs = number("duration-ms", 4000), idleMs = number("idle-ms", 60000);
const replies = number("replies", 500), threads = number("threads", 200), throttle = number("cpu-throttle", 1);
const here = import.meta.dir, profile = join(here, "../background-profile");
const budgets = JSON.parse(readFileSync(join(here, "budgets.json"), "utf8"));

// ---------------------------------------------------------------------------
// Build and provenance
// ---------------------------------------------------------------------------
async function run(command: string[], cwd: string): Promise<string> {
  const child = Bun.spawn(command, { cwd, stdout: "pipe", stderr: "pipe" });
  const [stdout, stderr, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
  if (code !== 0) throw new Error(`${command.join(" ")} failed (${code}): ${stderr.slice(-2000)}`);
  return stdout.trim();
}
const appDir = arg("app") ? resolve(arg("app")!) : null;
let build = arg("build") ? resolve(arg("build")!) : null;
let gitSha = arg("git-sha") ?? null;
let packageVersion: string | null = null;
if (appDir) {
  packageVersion = JSON.parse(readFileSync(join(appDir, "package.json"), "utf8")).version;
  if (!gitSha) gitSha = await run(["git", "rev-parse", "HEAD"], appDir).catch(() => null);
  const dirty = gitSha ? (await run(["git", "status", "--porcelain", "--", "."], appDir).catch(() => "")).length > 0 : false;
  if (dirty) gitSha += "+dirty";
  if (!existsSync(join(appDir, "../packages/contracts/src/generated/client-api.ts"))) await run(["bun", "run", "gen:types"], appDir);
  const copy = join(mkdtempSync(join(tmpdir(), "noli-qualify-")), "app");
  await run([process.execPath, join(profile, "prepare.ts"), appDir, copy], here);
  await run(["bun", "x", "vite", "build"], copy);
  build = join(copy, "build");
}
if (!build || !existsSync(join(build, "index.html"))) throw new Error(`Need --app or an instrumented --build; ${usage}`);
// A prepared copy keeps its package.json beside the build.
packageVersion ??= existsSync(join(build, "../package.json")) ? JSON.parse(readFileSync(join(build, "../package.json"), "utf8")).version : null;
const buildHash = new Bun.CryptoHasher("sha256");
for (const file of ["index.html", "_app/version.json"]) if (existsSync(join(build, file))) buildHash.update(readFileSync(join(build, file)));

const server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch(req) {
  const path = resolve(build!, "." + decodeURIComponent(new URL(req.url).pathname));
  if (path !== build && !path.startsWith(build + sep)) return new Response("Not found", { status: 404 });
  const file = existsSync(path) && !statSync(path).isDirectory() ? path : join(build!, "index.html");
  return new Response(Bun.file(file), { headers: { "cache-control": "no-store", ...(extname(file) === ".js" ? { "content-type": "text/javascript" } : {}) } });
} });
const script = await Bun.file(join(profile, "ipc.js")).text() + "\n" + await Bun.file(join(profile, "background.js")).text();

// A local tone stands in for the radio station: deterministic and offline.
let radioAudio: Buffer | null = null;
if (Bun.which("ffmpeg")) {
  const wav = join(mkdtempSync(join(tmpdir(), "noli-qualify-radio-")), "tone.wav");
  await run(["ffmpeg", "-loglevel", "error", "-f", "lavfi", "-i", "sine=frequency=330:duration=180", "-ac", "2", "-ar", "44100", wav], here);
  radioAudio = readFileSync(wav);
}

// ---------------------------------------------------------------------------
// Scenarios
// ---------------------------------------------------------------------------
type Input = "composer" | "search" | "agents" | "none";
/** Called at run time: COMPOSER is declared below. */
const inputSelector = (input: Exclude<Input, "none">) => input === "search" ? '[aria-label="Search threads"]' : input === "agents" ? '#agent-workspace input[type="search"]' : COMPOSER;
interface Scenario {
  name: string;
  description: string;
  select: boolean;
  /** Background shell summary producers (activity/preview/unread changes at 30 Hz). */
  summaries?: { activeThreads: number; remote?: boolean };
  reply?: { hz: number; chunk: number };
  tool?: { updates: number; bytes: number };
  /** Single envelope this large, delivered once (reported separately). */
  hugeBytes?: number;
  /** One plain-text assistant reply this large: a single delta, then its durable item. */
  hugeReply?: number;
  /** The `hugeBytes` tool keeps running and its card is opened to show the output. */
  expandTool?: boolean;
  input: Input;
  /** Clicks: [open selector, close selector] pairs, measured click-to-frame. */
  navigation?: [string, string][];
  /** Page to show (hiding the conversation) before measuring. */
  hide?: string;
  /** The Agents page (Alt+A) covers the conversation before measuring. */
  agentHub?: boolean;
  radio?: boolean;
  idle?: boolean;
  reducedMotion?: boolean;
  /** Sidebar rows put in animated states (unread glow, running spinner) first. */
  animatedRows?: number;
  repliesOverride?: number;
  /** Updates are unrelated to every shown Markdown row: any parse is a regression. */
  unrelated?: boolean;
  oneOff?: boolean;
  children?: { agents: number; liveAgents: number; childHistoryKb: number; churn: boolean; everyMs?: number; lifecycle?: boolean; progressHz?: number };
}
const COMPOSER = ".thread .composer-slot .prompt-input:visible, .thread .composer-slot textarea:visible";
const ROW = '[data-thread-key="local/thread-long"] .row-hit';
const NAVIGATION: [string, string][] = [
  ['.app-nav [data-view="settings"]', ".page-header .back-button"],
  ['.app-nav [data-view="usage"]', ".page-header .back-button"],
  ['button[aria-label="Show changes"]', ".back-button:visible"],
  ['shortcut:Alt+a', ".back-button:visible"],
];
const SCENARIOS: Scenario[] = [
  { name: "foreground-reply", description: "Selected B streams a Markdown reply with code at 30 Hz while typing in its composer", select: true, reply: { hz: 30, chunk: 12 }, input: "composer" },
  { name: "background-reply-selected-b", description: "A replies (shell activity/preview updates at 30 Hz) while B is selected and typed into", select: true, summaries: { activeThreads: 1 }, input: "composer", unrelated: true },
  { name: "many-background-threads", description: "Eight background threads change status at 30 Hz each while B is typed into", select: true, summaries: { activeThreads: 8 }, input: "composer", unrelated: true },
  { name: "remote-background-threads", description: "Eight threads on a paired machine change status while B is typed into", select: true, summaries: { activeThreads: 8, remote: true }, input: "composer", unrelated: true },
  { name: "no-selected-thread", description: "No thread selected; eight background threads change status while searching the sidebar", select: false, summaries: { activeThreads: 8 }, input: "search", unrelated: true },
  { name: "navigation", description: "Settings, Usage, Changes and Agent hub opened and closed while eight background threads change status", select: true, summaries: { activeThreads: 8 }, input: "none", navigation: NAVIGATION, unrelated: true },
  { name: "hidden-conversation-reply", description: "B streams a reply while Usage hides the conversation; no Markdown may render until shown", select: true, hide: '.app-nav [data-view="usage"]', reply: { hz: 30, chunk: 12 }, input: "none" },
  { name: "large-tool-log", description: "B's running bash tool output grows cumulatively to 256 KiB over 4 s while typing", select: true, tool: { updates: 120, bytes: 256 << 10 }, input: "composer" },
  { name: "large-history-open", description: "Open a 2,000-reply conversation and type immediately", select: true, repliesOverride: 2000, input: "composer" },
  { name: "subagent-roster-open", description: "Open 377 cached child histories (475 KiB median, 12 live), then type while progress-only roster polls run without opening a child", select: true, input: "composer", children: { agents: 377, liveAgents: 12, childHistoryKb: 475, churn: false } },
  { name: "subagent-churn", description: "Twelve children append every 3 s while typing, followed by lifecycle transitions across the roster, selected-child updates and a 1 Hz persistence burst", select: true, input: "composer", children: { agents: 377, liveAgents: 12, childHistoryKb: 475, churn: true } },
  { name: "agent-hub-churn", description: "The Agents page lists 1,200 children (as a long lane-coordination thread does) while twelve append every 3 s, stream their changed rows as 10 Hz `subagents_changed` progress, and its filter is typed into", select: true, agentHub: true, input: "agents", children: { agents: 1200, liveAgents: 12, childHistoryKb: 16, churn: true, progressHz: 10 } },
  { name: "sidebar-animations", description: "40 sidebar rows unread (glow) or running (spinner) while idle with B selected", select: true, animatedRows: 40, input: "composer", unrelated: true },
  { name: "sidebar-animations-reduced-motion", description: "Control for sidebar-animations with prefers-reduced-motion", select: true, animatedRows: 40, reducedMotion: true, input: "composer", unrelated: true },
  { name: "radio-steady", description: "Synthetic local radio stream playing with visualization while B is typed into", select: true, radio: true, input: "composer", unrelated: true },
  { name: "radio-hidden", description: "Radio playing while the collapsed sidebar hides the rail's radio button; visualization must stop, audio continues", select: true, radio: true, hide: ".sidebar-toggle", input: "none", unrelated: true },
  { name: "long-idle", description: "B selected, no activity, for --idle-ms", select: true, idle: true, input: "none", unrelated: true },
  { name: "one-off-huge-tool-output", description: "A single 4 MiB cumulative tool output envelope (reported separately, not budgeted)", select: true, hugeBytes: 4 << 20, input: "composer", oneOff: true },
  // Budgeted (#277): showing 4 MiB of text may not block the main thread past the long-task budget.
  { name: "huge-plain-text-reply", description: "B receives one 4 MiB plain-text reply (a single delta, then the durable item) while typing; all of it stays reachable and copyable", select: true, hugeReply: 4 << 20, input: "composer" },
  { name: "huge-tool-output-opened", description: "B's running bash tool receives one 4 MiB output and its card is opened while typing; all of it stays reachable and copyable", select: true, hugeBytes: 4 << 20, expandTool: true, input: "composer" },
];
const chosen = arg("scenarios")?.split(",") ?? SCENARIOS.map(s => s.name);
for (const name of chosen) if (!SCENARIOS.some(s => s.name === name)) throw new Error(`Unknown scenario ${name}; known: ${SCENARIOS.map(s => s.name).join(", ")}`);

// ---------------------------------------------------------------------------
// Measurement
// ---------------------------------------------------------------------------
interface Summary { count: number; p50: number; p95: number; max: number }
interface PhaseReport {
  frames: { count: number; p95: number; max: number; over50ms: number };
  longTasks: { count: number; max: number; total: number; durations: number[] };
  delivery: { pull: boolean; maxPendingBytes: number; maxUnackedBytes: number; maxEventAgeMs: number; batches: number; envelopes: number; pendingBytesNow: number };
  markdownInstalls: number; draftMarkdownInstalls: number; historicalMarkdownInstalls: number; mutationRecords: number;
  counters: Record<string, number>; timings: Record<string, { count: number; ms: number; maxMs: number }>;
  actualMarkdownParses: number; instrumentationAvailable: boolean;
  inputToFrame: Summary; clickToFrame: Summary; interactionFrames: { id: string | null; type: string; ms: number }[];
  summary: { sourceRows: number; envelopes: number };
}
declare global {
  interface Window {
    __noliBackground: { reset(): number; start(o: object): number; stop(): void; report(): PhaseReport; armInteraction(id: string): void; summary(machine: string, id: string, patch?: object, revision?: string): unknown };
    __noliPerf: { MACHINE: string; startReply(): string; delta(id: string, text: string): void; endReply(id: string): void; appendDurable(text: string): string; toolStarted(id?: string, name?: string): string; toolOutput(id: string, out: string): void; toolEnded(id: string): void; sampleMarkdown(i: number): string; unhandled: string[]; children: { start(options: { everyMs: number }): void; startProgress(options: { hz: number }): void; stop(): void; startLifecycle(options: { everyMs: number }): void; stopLifecycle(): void; seedCache(): Promise<ChildStats>; stats(): ChildStats } };
    __qualify: { radioMutations: number; workload: { deltas: number; toolBytes: number; toolUpdates: number; toolEnded: number; toolId: string | null; marker: string | null } };
    __qualifyScheduleTool: typeof scheduleToolOutput;
    __qualifyToolDone?: Promise<void>;
    __qualifyToolApplied?: Record<string, { updates: number; output: string; ended: number }>;
    __navigationNodes: { sidebar: Element | null; conversation: Element | null };
    __qualifyHugeText?: string;
  }
}
/**
 * The packaged campaign's 4 MiB reply (`nativeHugeFixture` on the native
 * harness): hex digests with no spaces or newlines, so one unbreakable
 * paragraph that only text layout limits.
 */
const hugeReplyText = (bytes: number) => Array.from({ length: bytes / 64 }, (_, index) => createHash("sha256").update(`noli-native-qualification-${index}`).digest("hex")).join("");
const pct = (values: number[], p: number) => { const s = [...values].sort((a, b) => a - b); return s.length ? s[Math.min(s.length - 1, Math.floor(p * (s.length - 1) + 0.5))]! : 0; };
const round = (v: number) => Math.round(v * 10) / 10;
const settle = (page: Page) => page.evaluate(() => { const { promise, resolve } = Promise.withResolvers<void>(); requestAnimationFrame(() => requestAnimationFrame(() => resolve())); return promise; });
async function metrics(cdp: CDPSession): Promise<Record<string, number>> {
  const { metrics } = await cdp.send("Performance.getMetrics");
  return Object.fromEntries(metrics.filter(m => ["TaskDuration", "ScriptDuration", "LayoutDuration", "RecalcStyleDuration", "JSHeapUsedSize", "Nodes"].includes(m.name)).map(m => [m.name, m.value]));
}

/** One measured window of one scenario run. */
interface PhaseResult {
  windowMs: number;
  frames: PhaseReport["frames"];
  longTasks: { count: number; max: number; over50: number; durations: number[] };
  inputToFrame: Summary; clickToFrame: Summary;
  interactionFramesMs: number[];
  markdown: { parses: number | null; installs: number; draftInstalls: number; historicalInstalls: number };
  timings: PhaseReport["timings"];
  delivery: PhaseReport["delivery"];
  sources: { summaryRows: number; deltas: number; toolBytes: number };
  cpu: Record<string, number | undefined>;
  mutationRecords: number;
  radio: { mutations: number; currentTime: number | null; paused: boolean | null } | null;
  interactions: { kind: string; ok: boolean; detail?: string }[];
  counters: Record<string, number>;
  children: ChildWindow | null;
}
interface RunResult extends PhaseResult {
  openMs: number | null;
  /** The thread-open interaction itself (large-history-open only). */
  open: { clickToFrameMs: number[]; longTasks: number[]; frames: PhaseReport["frames"]; timings: PhaseReport["timings"]; markdownParses: number; cpu: { taskMs: number; scriptMs: number; layoutMs: number }; traceMainThread?: { name: string; wallMs: number; cpuMs: number }[] } | null;
  errors: string[];
  unhandledIpc: string[];
  childOpening: ChildStats | null;
  selectedChild: PhaseResult | null;
  persistenceBurst: PhaseResult | null;
  lifecycleChurn: PhaseResult | null;
}
async function phase(page: Page, cdp: CDPSession, s: Scenario, selectedChild?: string): Promise<PhaseResult> {
  // Two 5 s roster polls and three 3 s child changes must fit in every window.
  const windowMs = s.children ? Math.max(durationMs, 11000) : s.idle ? idleMs : durationMs;
  const childBefore = s.children ? await page.evaluate(() => window.__noliPerf.children.stats()) : null;
  const before = await metrics(cdp);
  const t0 = await page.evaluate(({ s, windowMs }) => {
    const perf = window.__noliPerf, bg = window.__noliBackground;
    const t0 = bg.reset();
    const workload = window.__qualify.workload = { deltas: 0, toolBytes: 0, toolUpdates: 0, toolEnded: 0, toolId: null as string | null, marker: null as string | null };
    window.__qualify.radioMutations = 0;
    if (s.summaries) bg.start({ mode: "status", remote: !!s.summaries.remote, activeThreads: s.summaries.activeThreads, hz: 30, burst: 1, durationMs: windowMs });
    if (s.children?.churn) perf.children.start({ everyMs: s.children.everyMs ?? 3000 });
    if (s.children?.progressHz) perf.children.startProgress({ hz: s.children.progressHz });
    if (s.children?.lifecycle) perf.children.startLifecycle({ everyMs: 1000 });
    const until = (fn: () => boolean, period: number) => { const tick = () => { if (performance.now() - t0 < windowMs && fn()) setTimeout(tick, period); }; setTimeout(tick, period); };
    if (s.reply) {
      const marker = `QUALIFICATION-END-${Math.round(t0)}`;
      const text = [1, 2, 3, 4].map(i => perf.sampleMarkdown(9000 + i)).join("\n\n") + `\n\n${marker}`;
      const id = perf.startReply();
      let at = 0;
      until(() => {
        const chunk = text.slice(at, at + s.reply!.chunk);
        if (chunk) { perf.delta(id, chunk); at += chunk.length; workload.deltas++; }
        return true;
      }, 1000 / s.reply.hz);
      setTimeout(() => {
        // Finish exactly like a real turn: the rest of the text, end, durable item.
        if (at < text.length) perf.delta(id, text.slice(at));
        perf.endReply(id); perf.appendDurable(text); workload.marker = marker;
      }, windowMs);
    }
    if (s.tool) {
      const id = perf.toolStarted(undefined, "bash");
      // Absolute deadlines deliver every update, including the exact final bytes.
      workload.toolId = id;
      window.__qualifyToolDone = window.__qualifyScheduleTool(s.tool.updates, s.tool.bytes, windowMs, output => {
        perf.toolOutput(id, output);
        workload.toolBytes = output.length;
        workload.toolUpdates++;
      }).then(() => { perf.toolEnded(id); workload.toolEnded++; });
    }
    if (s.hugeBytes) {
      const id = perf.toolStarted(undefined, "bash");
      setTimeout(() => {
        const output = "x".repeat(79) + "\n";
        const big = output.repeat(Math.ceil(s.hugeBytes! / output.length));
        perf.toolOutput(id, big);
        workload.toolBytes = big.length;
        if (!s.expandTool) { perf.toolEnded(id); return; }
        // The controller opens this running tool when output delivery begins.
        window.__qualifyHugeText = big;
      }, 200);
    }
    if (s.hugeReply) {
      const text = window.__qualifyHugeText!;
      // Like the native producer: the whole reply in one delta, then the turn ends.
      setTimeout(() => { const id = perf.startReply(); perf.delta(id, text); perf.endReply(id); perf.appendDurable(text); }, 200);
    }
    return t0;
  }, { s, windowMs });
  if (s.expandTool) {
    await page.waitForFunction(() => window.__qualify.workload.toolBytes > 0);
    await page.getByRole("button", { name: "cargo test, in progress", exact: true }).last().click();
    await page.locator(COMPOSER).first().click();
  }

  const interactions: { kind: string; ok: boolean; detail?: string }[] = [];
  if (s.input !== "none") {
    const input = page.locator(inputSelector(s.input)).first();
    // The Agents filter keeps every synthetic child ("Qualification child N") listed.
    const text = s.input === "agents" ? "qualification child" : "qualification typing stays responsive";
    for (let i = 0; i < text.length; i++) {
      await page.evaluate(id => window.__noliBackground.armInteraction(id), `key-${i}`);
      await page.keyboard.type(text[i]!);
      await page.waitForTimeout(s.children ? windowMs / text.length : Math.max(10, Math.min(40, windowMs / text.length / 2)));
    }
    const value = await input.evaluate(el => (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement ? el.value : el.textContent ?? "").replaceAll("\u00a0", " "));
    interactions.push({ kind: "typing-integrity", ok: value.trim() === text, detail: value.trim() === text ? undefined : `received ${value.length} chars` });
    if (s.agentHub) {
      // Only rows near the viewport are mounted; scrolling to the end still reaches the last agent.
      const mounted = await page.locator("#agent-workspace tr[data-agent-id]").count();
      await page.locator("#agent-workspace .page-body").evaluate(el => { el.scrollTop = el.scrollHeight; });
      const last = `child-${String(s.children!.agents).padStart(4, "0")}`;
      const reached = await page.locator(`#agent-workspace [data-agent-id="${last}"]`).waitFor({ timeout: 5000 }).then(() => true, () => false);
      interactions.push({ kind: "agent-hub-mounts-near-viewport", ok: mounted < 100 && reached, detail: `mounted ${mounted}, reached last ${reached}` });
    }
  }
  for (const [open, close] of s.navigation ?? []) {
    const beforeNavigation = await page.evaluate(() => {
      const sidebar = document.querySelector("#inbox-sidebar");
      const conversation = document.querySelector(".thread .scroll");
      window.__navigationNodes = { sidebar, conversation };
      // Followers may get a different total height on remeasure; their
      // invariant is still being at the bottom, not an absolute scrollTop.
      const bottom = conversation ? conversation.scrollHeight - conversation.scrollTop - conversation.clientHeight : null;
      return { scrollTop: conversation?.scrollTop ?? null, bottom, selected: sidebar?.querySelector(".row.active")?.getAttribute("data-thread-key") ?? null };
    });
    for (const selector of [open, close]) {
      await page.evaluate(id => window.__noliBackground.armInteraction(id), selector);
      if (selector.startsWith("shortcut:")) await page.keyboard.press(selector.slice("shortcut:".length));
      else await page.locator(selector).first().click();
      await page.waitForTimeout(250);
    }
    const integrity = await page.evaluate(before => {
      const nodes = window.__navigationNodes;
      const sidebar = document.querySelector("#inbox-sidebar");
      const conversation = document.querySelector(".thread .scroll");
      const focus = document.activeElement;
      return {
        nodesRetained: sidebar === nodes.sidebar && conversation === nodes.conversation,
        scrollDrift: before.scrollTop === null ? 0 : before.bottom !== null && before.bottom < 48
          ? (conversation ? conversation.scrollHeight - conversation.scrollTop - conversation.clientHeight : 0)
          : (conversation?.scrollTop ?? 0) - before.scrollTop,
        selectedRetained: sidebar?.querySelector(".row.active")?.getAttribute("data-thread-key") === before.selected,
        visibleFocus: !!focus && focus !== document.body && !focus.closest("[hidden]"),
      };
    }, beforeNavigation);
    const ok = integrity.nodesRetained && Math.abs(integrity.scrollDrift) <= 1 && integrity.selectedRetained && integrity.visibleFocus;
    interactions.push({ kind: `navigation-state:${open}`, ok, detail: ok ? undefined : JSON.stringify(integrity) });
  }
  await page.evaluate(async ({ t0, windowMs }) => {
    const remain = t0 + windowMs - performance.now();
    if (remain > 0) { const wait = Promise.withResolvers<void>(); setTimeout(wait.resolve, remain); await wait.promise; }
    window.__noliBackground.stop();
    window.__noliPerf.children.stop();
    window.__noliPerf.children.stopLifecycle();
    const frames = Promise.withResolvers<void>();
    requestAnimationFrame(() => requestAnimationFrame(() => frames.resolve()));
    await frames.promise;
  }, { t0, windowMs });
  if (s.tool) {
    await page.waitForFunction(() => window.__qualify.workload.toolEnded === 1, null, { timeout: 20000 });
    await page.evaluate(() => window.__qualifyToolDone);
    // A zero queue means the final batch was applied and acknowledged, not just emitted.
    await page.waitForFunction(() => window.__noliBackground.report().delivery.pendingBytesNow === 0, null, { timeout: 20000 });
    await settle(page);
    const integrity = await page.evaluate(tool => {
      const workload = window.__qualify.workload;
      const applied = workload.toolId ? window.__qualifyToolApplied?.[workload.toolId] : null;
      const line = "test result: ok. 412 passed; 0 failed; 3 ignored; finished in 2.31s\n";
      const expected = line.repeat(Math.ceil(tool.bytes / line.length)).slice(0, tool.bytes);
      return workload.toolUpdates === tool.updates && workload.toolBytes === tool.bytes && workload.toolEnded === 1
        && applied?.updates === tool.updates && applied.ended === 1 && applied.output === expected;
    }, s.tool);
    interactions.push({ kind: "exact-terminal-tool-output-and-end", ok: integrity });
  }
  const largeText = !!s.hugeReply || !!s.expandTool;
  if (largeText) {
    // The whole text is in the DOM exactly once (reachable by scrolling, find
    // and selection). Waiting here keeps all of its rendering inside the window.
    const shown = await page.waitForFunction(() => [...document.querySelectorAll(".thread .md, .thread .large-text-body")].filter(el => el.textContent === window.__qualifyHugeText).length === 1, null, { timeout: 20000, polling: 250 }).then(() => true, () => false);
    interactions.push({ kind: "huge-text-fully-reachable-once", ok: shown });
  }
  const report = await page.evaluate(() => window.__noliBackground.report());
  const after = await metrics(cdp);
  const workload = await page.evaluate(() => window.__qualify.workload);
  const childAfter = s.children ? await page.evaluate(() => window.__noliPerf.children.stats()) : null;
  const childDelta = childBefore && childAfter ? childStatsDelta(childAfter, childBefore) : null;
  if (largeText) {
    // Copy of the whole text, outside the measured window.
    const copied = await page.locator(".thread .large-text .code-copy-button, .thread .code-copy-container:has(.large-text-body) > .code-copy-button").last().click({ timeout: 5000 })
      .then(() => page.waitForFunction(async () => await navigator.clipboard.readText() === window.__qualifyHugeText, null, { timeout: 5000, polling: 250 }))
      .then(() => true, () => false);
    interactions.push({ kind: "huge-text-copy-is-exact", ok: copied });
  }
  if (workload.marker) {
    // The durable reply must be shown exactly once, once its surface is visible.
    if (s.hide) await page.locator(".page-header .back-button").click();
    await page.waitForFunction(m => document.querySelector(".thread")?.textContent?.includes(m), workload.marker, { timeout: 20000 });
    const count = await page.evaluate(m => (document.querySelector(".thread")?.textContent ?? "").split(m).length - 1, workload.marker);
    interactions.push({ kind: "final-text-once", ok: count === 1, detail: `occurrences ${count}` });
  }
  const seconds = (after.TaskDuration! - before.TaskDuration!);
  const radio = s.radio ? await page.evaluate(() => {
    const audio = document.querySelector<HTMLAudioElement>("audio[data-noli-radio-audio]");
    return { mutations: window.__qualify.radioMutations, currentTime: audio?.currentTime ?? null, paused: audio?.paused ?? null };
  }) : null;
  return {
    windowMs,
    frames: report.frames,
    longTasks: { count: report.longTasks.count, max: report.longTasks.max, over50: report.longTasks.durations.filter(d => d > budgets.longTaskMs).length, durations: report.longTasks.durations },
    inputToFrame: report.inputToFrame, clickToFrame: report.clickToFrame,
    // keydown and click, so one typed key is one sample (input would double it).
    interactionFramesMs: report.interactionFrames.filter(f => f.type !== "input").map(f => round(f.ms)),
    markdown: { parses: report.instrumentationAvailable ? report.actualMarkdownParses : null, installs: report.markdownInstalls, draftInstalls: report.draftMarkdownInstalls, historicalInstalls: report.historicalMarkdownInstalls },
    timings: report.timings,
    counters: report.counters,
    children: childDelta ? { stats: childDelta, counters: report.counters, selectedId: selectedChild, selectedEvents: selectedChild ? childDelta.events / s.children!.liveAgents : 0 } : null,
    delivery: report.delivery,
    sources: { summaryRows: report.summary.sourceRows, deltas: workload.deltas, toolBytes: workload.toolBytes },
    cpu: { mainThreadBusyMs: round(seconds * 1000), mainThreadBusyPercent: round(seconds * 100000 / windowMs), scriptMs: round((after.ScriptDuration! - before.ScriptDuration!) * 1000), styleMs: round((after.RecalcStyleDuration! - before.RecalcStyleDuration!) * 1000), layoutMs: round((after.LayoutDuration! - before.LayoutDuration!) * 1000), heapUsedBytesBefore: before.JSHeapUsedSize, heapUsedBytesAfter: after.JSHeapUsedSize, domNodes: after.Nodes },
    mutationRecords: report.mutationRecords,
    radio,
    interactions,
  };
}

async function scenarioRun(browser: Browser, s: Scenario): Promise<RunResult> {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1, reducedMotion: s.reducedMotion ? "reduce" : "no-preference" });
  await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, route => route.abort());
  if (s.radio) {
    if (!radioAudio) throw new Error("radio scenarios need ffmpeg for the synthetic tone");
    await context.route(/^https:\/\/stream\.nightride\.fm\/.*\.mp3/, route => route.fulfill({ status: 200, body: radioAudio!, headers: { "content-type": "audio/wav", "access-control-allow-origin": "*" } }));
    await context.addInitScript(() => { localStorage.setItem("noli.radio.enabled", "true"); localStorage.setItem("noli.radio.local.volume", "1"); });
  }
  if (s.hugeReply || s.expandTool) await context.grantPermissions(["clipboard-read", "clipboard-write"], { origin: `http://127.0.0.1:${server.port}` });
  await context.addInitScript({ content: script });
  await context.addInitScript({ content: `window.__qualifyScheduleTool = ${scheduleToolOutput.toString()};` });
  await context.addInitScript(() => {
    window.__qualify = { radioMutations: 0, workload: { deltas: 0, toolBytes: 0, toolUpdates: 0, toolEnded: 0, toolId: null, marker: null } };
    addEventListener("DOMContentLoaded", () => new MutationObserver(records => {
      for (const r of records) if ((r.target instanceof Element ? r.target : r.target.parentElement)?.closest(".radio-widget")) window.__qualify.radioMutations++;
    }).observe(document.body, { subtree: true, childList: true, characterData: true }));
  });
  const page = await context.newPage();
  const errors: string[] = [];
  page.on("pageerror", e => errors.push(e.message));
  const cdp = await context.newCDPSession(page);
  await cdp.send("Performance.enable");
  if (throttle > 1) await cdp.send("Emulation.setCPUThrottlingRate", { rate: throttle });
  try {
    const childQuery = s.children ? `&agents=${s.children.agents}&liveAgents=${s.children.liveAgents}&childHistoryKb=${s.children.childHistoryKb}&childFullReread=${Number(args.includes("--child-full-reread"))}&childPersistEveryEvent=${Number(args.includes("--child-persist-every-event"))}&childPersistEveryTransition=${Number(args.includes("--child-persist-every-transition"))}` : "";
    await page.goto(`http://127.0.0.1:${server.port}/?replies=${s.repliesOverride ?? replies}&older=60&backgroundThreads=${threads}&seed=7${childQuery}`);
    await page.locator(ROW).waitFor({ timeout: 120000 });
    await settle(page);
    if (s.children) await page.evaluate(() => window.__noliPerf.children.seedCache());
    if (s.hugeReply) await page.evaluate(text => { window.__qualifyHugeText = text; }, hugeReplyText(s.hugeReply));
    for (let i = 0; i < (s.animatedRows ?? 0); i++) await page.evaluate(i => window.__noliBackground.summary(window.__noliPerf.MACHINE, `thread-bg-${i}`, i % 2 ? { activity: "running" } : { unread: true, activity: "idle" }), i);
    let openMs: number | null = null;
    if (s.select) {
      const started = Date.now();
      await page.locator(ROW).click();
      await page.locator(COMPOSER).first().waitFor({ timeout: 120000 });
      await settle(page);
      openMs = Date.now() - started;
    }
    if (s.input !== "none" && !s.agentHub) await page.locator(inputSelector(s.input)).first().click();
    if (s.radio) {
      await page.locator(".radio-tool").click();
      await page.locator('button[aria-label="Play radio"]').click();
      await page.locator(".radio-tool.live .mini").waitFor({ timeout: 20000 });
      await page.locator(".radio-tool").click();
      if (s.input !== "none") await page.locator(COMPOSER).first().click();
    }
    if (s.hide) { await page.locator(s.hide).click(); await settle(page); }
    if (s.agentHub) {
      await page.keyboard.press("Alt+a");
      await page.locator('#agent-workspace [data-agent-id="child-0001"]').waitFor();
      await settle(page);
      if (s.input !== "none") await page.locator(inputSelector(s.input)).first().click();
    }
    // Opening's debounced metadata snapshot belongs to opening, not roster ticks.
    // Keep its entire output traffic in childOpening before resetting counters.
    await page.waitForTimeout(s.children ? budgets.children.metadataQuietMs + 100 : 500);
    const childOpening = s.children ? await page.evaluate(() => window.__noliPerf.children.stats()) : null;
    let result: PhaseResult;
    let open: RunResult["open"] = null;
    if (s.repliesOverride) {
      // The open itself is measured: reload, then select, then type.
      await page.reload();
      await page.locator(ROW).waitFor({ timeout: 120000 });
      await settle(page);
      const openingBefore = await metrics(cdp);
      const traceEvents: { name: string; tid: number; ph: string; dur?: number; tdur?: number; args?: { name?: string } }[] = [];
      if (args.includes("--trace-opening")) {
        cdp.on("Tracing.dataCollected", ({ value }) => {
          for (const raw of value) {
            const event = raw as Record<string, unknown>;
            if (typeof event.name !== "string" || typeof event.tid !== "number" || typeof event.ph !== "string") continue;
            const metadata = event.args as { name?: string } | undefined;
            traceEvents.push({ name: event.name, tid: event.tid, ph: event.ph, dur: typeof event.dur === "number" ? event.dur : undefined, tdur: typeof event.tdur === "number" ? event.tdur : undefined, args: metadata });
          }
        });
        await cdp.send("Tracing.start", { categories: "devtools.timeline,v8,blink.user_timing", transferMode: "ReportEvents" });
      }
      await page.evaluate(() => { window.__noliBackground.reset(); window.__noliBackground.armInteraction("open"); });
      const started = Date.now();
      await page.locator(ROW).click();
      await page.locator(COMPOSER).first().waitFor({ timeout: 120000 });
      // The composer can paint before bounded full-history derivation finishes.
      // Include every chunk and final row/layout installation in opening.
      await page.waitForFunction(() => !!document.querySelector(".thread [data-row-id]") && document.querySelector(".thread .scroll")?.getAttribute("aria-busy") !== "true");
      await settle(page);
      const openingAfter = await metrics(cdp);
      if (args.includes("--trace-opening")) {
        const ended = new Promise<void>(resolve => cdp.once("Tracing.tracingComplete", () => resolve()));
        await cdp.send("Tracing.end");
        await ended;
      }
      openMs = Date.now() - started;
      const opened = await page.evaluate(() => window.__noliBackground.report());
      const mainTid = traceEvents.find(event => event.name === "thread_name" && event.args?.name === "CrRendererMain")?.tid;
      open = { clickToFrameMs: opened.interactionFrames.filter(f => f.type === "click" && f.id === "open").map(f => round(f.ms)), longTasks: opened.longTasks.durations, frames: opened.frames, timings: opened.timings, markdownParses: opened.actualMarkdownParses,
        cpu: { taskMs: round(((openingAfter.TaskDuration ?? 0) - (openingBefore.TaskDuration ?? 0)) * 1000), scriptMs: round(((openingAfter.ScriptDuration ?? 0) - (openingBefore.ScriptDuration ?? 0)) * 1000), layoutMs: round(((openingAfter.LayoutDuration ?? 0) - (openingBefore.LayoutDuration ?? 0)) * 1000) },
        ...(mainTid === undefined ? {} : { traceMainThread: traceEvents.filter(event => event.tid === mainTid && event.ph === "X" && (event.dur ?? 0) >= 1000 && event.tdur !== undefined).map(event => ({ name: event.name, wallMs: round(event.dur! / 1000), cpuMs: round(event.tdur! / 1000) })) }),
      };
      await page.locator(COMPOSER).first().click();
      result = await phase(page, cdp, s);
    } else result = await phase(page, cdp, s);
    let selectedChild: PhaseResult | null = null;
    let persistenceBurst: PhaseResult | null = null;
    let lifecycleChurn: PhaseResult | null = null;
    if (s.children?.churn && !s.agentHub) {
      await page.locator(COMPOSER).first().fill("");
      lifecycleChurn = await phase(page, cdp, { ...s, children: { ...s.children, churn: false, lifecycle: true } });
      // Let the final lifecycle snapshot persist before progress-only counters reset.
      await page.waitForTimeout(budgets.children.metadataQuietMs + 100);
      await page.locator(COMPOSER).first().fill("");
      await page.keyboard.press("Alt+a");
      await page.locator('#agent-workspace [data-agent-id="child-0001"]').click();
      await page.locator('.child-header [aria-current="page"]').waitFor();
      await page.waitForFunction(() => !document.querySelector('.child-notice[role="status"]') && !!document.querySelector('.thread [data-row-id]') && document.querySelector('.thread .scroll')?.getAttribute('aria-busy') !== 'true');
      await settle(page);
      await page.waitForTimeout(500);
      await page.locator(COMPOSER).first().click();
      selectedChild = await phase(page, cdp, s, "child-0001");
      const shown = await page.locator('.thread:visible').innerText();
      const total = await page.evaluate(() => window.__noliPerf.children.stats().appendedSpans);
      selectedChild.interactions.push({ kind: "selected-child-appended-output-visible", ok: shown.includes(`Child child-0001 update ${total / s.children.liveAgents}:`) });
      await page.locator(COMPOSER).first().fill("");
      persistenceBurst = await phase(page, cdp, { ...s, children: { ...s.children, everyMs: 1000 } }, "child-0001");
    }
    const unhandled = await page.evaluate(() => window.__noliPerf.unhandled);
    return { ...result, openMs, open, childOpening, selectedChild, persistenceBurst, lifecycleChurn, errors, unhandledIpc: unhandled };
  } finally { await context.close(); }
}

function judge(s: Scenario, results: RunResult[]) {
  const inputs = results.flatMap(r => r.interactionFramesMs);
  const frameP95 = Math.max(...results.map(r => r.frames.p95));
  const repeatedLongTasks = Math.max(...results.map(r => r.longTasks.over50));
  const checks: { name: string; value: number | boolean | null; budget: number | boolean; pass: boolean }[] = [
    { name: "p95 input-to-frame ms", value: inputs.length ? round(pct(inputs, 0.95)) : null, budget: budgets.inputToPaintP95Ms, pass: !inputs.length || pct(inputs, 0.95) < budgets.inputToPaintP95Ms },
    { name: "worst-run p95 frame interval ms", value: frameP95, budget: budgets.frameIntervalP95Ms, pass: frameP95 < budgets.frameIntervalP95Ms },
    { name: `worst-run long tasks >${budgets.longTaskMs} ms`, value: repeatedLongTasks, budget: budgets.maxLongTasksOverBudget, pass: repeatedLongTasks <= budgets.maxLongTasksOverBudget },
    { name: "historical Markdown re-renders", value: Math.max(...results.map(r => r.markdown.historicalInstalls)), budget: budgets.historicalMarkdownRenders, pass: results.every(r => r.markdown.historicalInstalls <= budgets.historicalMarkdownRenders) },
  ];
  if (s.navigation) {
    const projectsRetained = results.every(r => r.counters["sidebar.projectByKey"] === 0);
    checks.push({ name: "unchanged sidebar projects retained across navigation", value: projectsRetained, budget: true, pass: projectsRetained });
  }
  if (s.repliesOverride) checks.push(...openingChecks(results.map(r => r.open)));
  if (s.children) {
    for (const result of results) {
      if (!result.childOpening || !result.children) throw new Error("Missing child qualification counters");
      checks.push(...childOpeningChecks(result.childOpening, s.children), ...childWindowChecks(result.children, s.children.churn));
      if (s.children.churn && !s.agentHub) {
        const lifecycle = result.lifecycleChurn;
        if (!lifecycle?.children) throw new Error("Missing lifecycle churn phase");
        checks.push(...childLifecycleChecks(lifecycle.children, lifecycle.windowMs));
        const lifecycleInput = pct(lifecycle.interactionFramesMs, 0.95);
        checks.push({ name: "lifecycle p95 input-to-frame ms", value: lifecycleInput, budget: budgets.inputToPaintP95Ms, pass: lifecycle.interactionFramesMs.length > 0 && lifecycleInput < budgets.inputToPaintP95Ms });
        checks.push({ name: "lifecycle p95 frame interval ms", value: lifecycle.frames.p95, budget: budgets.frameIntervalP95Ms, pass: lifecycle.frames.p95 < budgets.frameIntervalP95Ms });
        checks.push({ name: "lifecycle long tasks over budget", value: lifecycle.longTasks.over50, budget: budgets.maxLongTasksOverBudget, pass: lifecycle.longTasks.over50 <= budgets.maxLongTasksOverBudget });
        checks.push({ name: "lifecycle interaction integrity", value: lifecycle.interactions.every(i => i.ok), budget: true, pass: lifecycle.interactions.every(i => i.ok) });
        const selected = result.selectedChild;
        if (!selected?.children) throw new Error("Missing selected-child phase");
        checks.push(...childWindowChecks(selected.children, true));
        const inputP95 = pct(selected.interactionFramesMs, 0.95);
        checks.push({ name: "selected child p95 input-to-frame ms", value: inputP95, budget: budgets.inputToPaintP95Ms, pass: selected.interactionFramesMs.length > 0 && inputP95 < budgets.inputToPaintP95Ms });
        checks.push({ name: "selected child p95 frame interval ms", value: selected.frames.p95, budget: budgets.frameIntervalP95Ms, pass: selected.frames.p95 < budgets.frameIntervalP95Ms });
        checks.push({ name: "selected child long tasks over budget", value: selected.longTasks.over50, budget: budgets.maxLongTasksOverBudget, pass: selected.longTasks.over50 <= budgets.maxLongTasksOverBudget });
        checks.push({ name: "selected child interaction integrity", value: selected.interactions.every(i => i.ok), budget: true, pass: selected.interactions.every(i => i.ok) });
        const burst = result.persistenceBurst;
        if (!burst?.children) throw new Error("Missing selected-child persistence burst");
        checks.push(...childPersistenceChecks(burst.children, burst.windowMs));
        checks.push(...childWindowChecks(burst.children, true).map(check => ({ ...check, name: `burst ${check.name}` })));
        const burstInput = pct(burst.interactionFramesMs, 0.95);
        checks.push({ name: "persistence burst p95 input-to-frame ms", value: burstInput, budget: budgets.inputToPaintP95Ms, pass: burst.interactionFramesMs.length > 0 && burstInput < budgets.inputToPaintP95Ms });
        checks.push({ name: "persistence burst p95 frame interval ms", value: burst.frames.p95, budget: budgets.frameIntervalP95Ms, pass: burst.frames.p95 < budgets.frameIntervalP95Ms });
        checks.push({ name: "persistence burst long tasks over budget", value: burst.longTasks.over50, budget: budgets.maxLongTasksOverBudget, pass: burst.longTasks.over50 <= budgets.maxLongTasksOverBudget });
        checks.push({ name: "persistence burst interaction integrity", value: burst.interactions.every(i => i.ok), budget: true, pass: burst.interactions.every(i => i.ok) });
      }
    }
  }
  // #277: no allowance for even one long task while the huge text is shown.
  if (s.hugeReply || s.expandTool) checks.push({ name: `long tasks >${budgets.longTaskMs} ms showing the huge text`, value: repeatedLongTasks, budget: 0, pass: repeatedLongTasks === 0 });
  if (s.unrelated) {
    const parses = results.map(r => r.markdown.parses);
    const counted = parses.filter(p => p !== null);
    checks.push({ name: "Markdown parses for unrelated updates", value: counted.length === parses.length ? Math.max(...counted) : null, budget: 0, pass: parses.every(p => p === 0) });
  }
  if (s.hide && s.reply) checks.push({ name: "Markdown renders while hidden", value: Math.max(...results.map(r => r.markdown.installs)), budget: budgets.hiddenMarkdownRenders, pass: results.every(r => r.markdown.installs === 0) });
  if (s.radio && s.hide) checks.push({ name: "visualization DOM updates while hidden", value: Math.max(...results.map(r => r.radio?.mutations ?? -1)), budget: 0, pass: results.every(r => r.radio?.mutations === 0 && r.radio.paused === false) });
  const delivery = results.map(r => r.delivery).filter(d => d.pull);
  if (delivery.length) {
    const bytes = Math.max(...delivery.map(d => d.maxPendingBytes)), age = Math.max(...delivery.map(d => d.maxEventAgeMs));
    // Its single envelopes exceed the published pending limit by design.
    checks.push({ name: "max queued delivery bytes", value: bytes, budget: budgets.delivery.pendingBytes, pass: bytes <= budgets.delivery.pendingBytes || !!s.oneOff || !!s.hugeReply || !!s.hugeBytes });
    checks.push({ name: "max delivered event age ms", value: round(age), budget: budgets.delivery.maxEventAgeMs, pass: age <= budgets.delivery.maxEventAgeMs });
  }
  checks.push({ name: "interaction integrity, final text once, no page errors or unhandled IPC", value: results.every(r => r.interactions.every(i => i.ok) && !r.errors.length && !r.unhandledIpc.length), budget: true, pass: results.every(r => r.interactions.every(i => i.ok) && !r.errors.length && !r.unhandledIpc.length) });
  return checks;
}

// ---------------------------------------------------------------------------
const browser = await chromium.launch({ executablePath: arg("chromium"), headless: !args.includes("--headed"), args: ["--disable-background-timer-throttling", "--disable-renderer-backgrounding", "--disable-backgrounding-occluded-windows", "--autoplay-policy=no-user-gesture-required", ...(arg("renderer-process-limit") ? [`--renderer-process-limit=${number("renderer-process-limit", 2)}`] : [])] });
const cpu = cpus();
const report = {
  schemaVersion: 1,
  kind: "renderer-qualification",
  label: arg("label", "unlabelled"),
  provenance: {
    gitSha, packageVersion, buildSha256: buildHash.digest("hex"), build: basename(resolve(build, "..")),
    instrumentation: "app/scripts/background-profile/prepare.ts counters (marked parse/lexer/parser, highlight.js, DOMPurify, store/sidebar derivations)",
  },
  environment: {
    machine: arg("machine", "unnamed"), os: `${platform()} ${release()}`, arch: arch(), cpu: cpu[0]?.model ?? "unknown", cores: cpu.length, memoryGiB: round(totalmem() / 2 ** 30),
    browser: `Chromium ${browser.version()}`, headless: !args.includes("--headed"), cpuThrottle: throttle, bun: Bun.version,
    cpuAffinity: arg("cpu-affinity") ?? null, loadAverageAtStart: loadavg(),
  },
  workload: { replies, olderReplies: 60, backgroundThreadsPerMachine: threads, seed: 7, viewport: "1440x900@1", runs, durationMs, idleMs, producerHz: 30 },
  childWorkload: { agents: 377, liveAgents: 12, childHistoryKb: 475, everyMs: 3000, lifecycleEveryMs: 1000, lifecycleBatchSize: 40, persistenceBurstEveryMs: 1000, minimumWindowMs: 11000, fullRereadControl: args.includes("--child-full-reread"), perEventPersistenceControl: args.includes("--child-persist-every-event"), perTransitionPersistenceControl: args.includes("--child-persist-every-transition") },
  semantics: {
    inputToFrame: "trusted input/click event timeStamp to the next requestAnimationFrame callback (a paint opportunity, not compositor completion)",
    frameInterval: "gaps between consecutive requestAnimationFrame callbacks during the measured window",
    longTasks: "PerformanceObserver longtask entries (>50 ms main-thread tasks)",
    historicalMarkdownRenders: "sanitized HTML installs into a Markdown element that was already shown when the window began (drafts excluded)",
    markdownParses: "calls of marked.parse/marked.parser counted by instrumentation",
    delivery: "synthetic shell outbox for client_attach/client_next builds: bytes waiting or unacknowledged, and the age of the oldest event when its batch is pulled. It neither folds nor applies backpressure, so it is an upper bound on the native outbox for the same producer",
    cpu: "Chrome DevTools Performance.getMetrics TaskDuration delta over the window (renderer main thread busy time)",
    children: "Cached histories are seeded before selection, bypassing retention to reproduce a legacy-sized cache. Opening counts cover all traffic through the metadata quiet boundary before the first phase. Each child phase retains independent before/after per-agent RPC bytes, producer spans and lifecycle transitions, cache/projection counts and timings. Selected-child history and roster lifecycle changes may reproject; progress-only ticks may not. Scratch-only controls separately discard the known page chain, disable history debounce or disable metadata debounce and must fail their respective measured byte/write budget.",
  },
  budgets,
  scenarios: [] as unknown[],
  oneOff: [] as unknown[],
  exclusions: [
    "Renderer only: Chromium, not WKWebView/WebKitGTK; the native Tauri shell, real server, database and transport are replaced by the synthetic backend (see app/scripts/qualification/native.ts for packaged runs)",
    "Dictation: native-only (dictation_status reports disabled); not exercised here",
    "Radio: browser audio element playing a local synthetic tone, not the isolated native playback WebView or native sampler",
  ],
};
try {
  for (const s of SCENARIOS.filter(s => chosen.includes(s.name))) {
    const results: (RunResult | null)[] = [];
    for (let i = 0; i < runs; i++) {
      try { results.push(await scenarioRun(browser, s)); }
      catch (error) { results.push(null); console.error(`${s.name} run ${i}: ${error instanceof Error ? error.message : error}`); }
    }
    const completed = results.filter(r => r !== null);
    const checks = completed.length === runs ? judge(s, completed) : [{ name: "all runs completed", value: completed.length, budget: runs, pass: false }];
    const entry = { name: s.name, description: s.description, runs: completed, checks, pass: checks.every(c => c.pass) };
    (s.oneOff ? report.oneOff : report.scenarios).push(entry);
    console.log(`${entry.pass ? "PASS" : "FAIL"} ${s.oneOff ? "(one-off) " : ""}${s.name}: ${checks.map(c => `${c.name}=${JSON.stringify(c.value)}${c.pass ? "" : "!"}`).join("; ")}`);
    await Bun.write(out, JSON.stringify(report, null, 2) + "\n");
  }
} finally { await browser.close(); server.stop(); }
const failed = (report.scenarios as { name: string; pass: boolean }[]).filter(s => !s.pass).map(s => s.name);
await Bun.write(out, JSON.stringify({ ...report, summary: { pass: failed.length === 0, failed } }, null, 2) + "\n");
console.log(failed.length ? `Budget failures: ${failed.join(", ")}` : "All budgeted scenarios pass");
console.log(`wrote ${out}`);
process.exitCode = failed.length ? 1 : 0;
