import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import type { LiveState } from "@melonsmasher/noli-contracts";
import { STUCK_AFTER_MS, observeProgress } from "@melonsmasher/noli-presentation/timeline";

type Work = NonNullable<LiveState["work"]>;

/** Server-renders the production component against a stand-in for the open thread's store. */
async function banner() {
  const source = await readFile(new URL("SettlingBanner.svelte", import.meta.url), "utf8");
  const module = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
  const compiled = compile(source, { filename: "SettlingBanner.svelte", generate: "server", dev: false }).js.code
    .replace(/['"]svelte\/internal\/server['"]/g, JSON.stringify(new URL("../../../node_modules/svelte/src/internal/server/index.js", import.meta.url).href))
    .replace(/['"]svelte\/transition['"]/g, JSON.stringify(module("export function slide() { return {}; }")))
    .replace(/['"]\$lib\/store\.svelte['"]/g, JSON.stringify(module("export const store = globalThis.__settlingBannerStore;")))
    .replace(/['"]svelte['"]/g, JSON.stringify(import.meta.resolve("svelte")))
    .replace(/['"]\$lib\/subagents\.svelte['"]/g, JSON.stringify(module("export const subagents = { canKill: () => false, kill() {} };")))
    .replace(/['"]\$lib\/surface['"]/g, JSON.stringify(module("export const surfaceVisibility = () => () => true;")))
    .replace(/['"]@melonsmasher\/noli-presentation\/timeline['"]/g, JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/timeline")))
    .replace(/['"]\$lib\/format['"]/g, JSON.stringify(new URL("../format.ts", import.meta.url).href))
    .replace(/['"]\.\/Icon\.svelte['"]/g, JSON.stringify(module("export default function Icon() {}")))
    .replace(/['"]\.\/StatusGlyph\.svelte['"]/g, JSON.stringify(module(compile(await readFile(new URL("StatusGlyph.svelte", import.meta.url), "utf8"), { filename: "StatusGlyph.svelte", generate: "server", dev: false }).js.code
      .replace(/['"]svelte\/internal\/server['"]/g, JSON.stringify(new URL("../../../node_modules/svelte/src/internal/server/index.js", import.meta.url).href))
      .replace(/['"]\.\/Icon\.svelte['"]/g, JSON.stringify(module("export default function Icon() {}"))))));
  const store: Record<string, unknown> = {};
  (globalThis as Record<string, unknown>).__settlingBannerStore = store;
  // The compiled production component is a runtime data: URL; no static import can name it.
  const component = (await import(module(compiled))).default;
  return (live: LiveState, activity = live.work?.pending_async_work ? "waiting" : "settling", overrides: Record<string, unknown> = {}) => {
    Object.assign(store, {
      openSummary: { activity }, live, can: () => true,
      viewingSuperseded: false, openReadOnly: false, openOffline: false, closing: false, ...overrides,
    });
    return render(component, { props: {} }).body;
  };
}
// Compiled once: data: modules are cached by URL, so every render must share one stand-in store.
const renderBanner = banner();

const job = { id: "bg_1", kind: "bash" as const, label: "glab ci status --live", started_ms: Date.UTC(2026, 9, 15, 14, 2), agent_id: null };
const live = (work: Partial<Work>, quiet = false): LiveState => {
  const state: LiveState = {
    process: "live", process_detail: null,
    session: { activity: "idle", model: null, thinking: null, context: null, session_name: null, tokens_per_second: null, native_settlement: null, todo_phases: [], goal: null },
    capabilities: [], queue: { steering: [], follow_up: [] }, statuses: [], widgets: [], subagents: [], running_tools: [], progress_ms: 1_000, progress_observed_ms: 2_000,
    agent_controls: { capabilities: { "work.cancel": { available: true, detail: null } } } as unknown as LiveState["agent_controls"],
    work: { settled: false, streaming: false, admitted_submission: false, queued: 0, hidden_queued: 0, pending_async_work: false, jobs: [], undelivered_results: 0, ...work },
  };
  // Five quiet minutes before render.
  observeProgress(state, quiet ? performance.now() - STUCK_AFTER_MS - 1_000 : performance.now());
  return state;
};
const OLD = "still reports queued input or pending work";

test("background jobs only: waiting on the job, its command and start time, no queued-input wording or warning", async () => {
  const html = (await renderBanner)(live({ pending_async_work: true, jobs: [job] }, true));
  expect(html).toContain("Waiting on command glab ci status --live");
  expect(html).toContain(job.label);
  expect(html).toContain(`started ${new Date(job.started_ms).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })}`);
  expect(html).not.toContain(OLD);
  expect(html).not.toContain("queued");
  // Waiting on a job is expected: no warning style, label or hint even after the quiet period.
  expect(html).not.toContain("Needs attention");
  expect(html).not.toMatch(/class="hint[ "]/);
  expect(html).not.toMatch(/class="settling[^"]*attention/);
  // Cancel names its scope: that one job, not the agent's wider work.
  expect(html).toContain(`aria-label="Stop ${job.label}"`);
  expect(html).toContain("Stop only this job; the agent keeps its other work");
});

test("queued input only: names the queued input, no background jobs or cancel", async () => {
  const html = (await renderBanner)(live({ queued: 2, hidden_queued: 1 }, true));
  expect(html).toContain("1 queued message outside the chat · 1 queued message");
  expect(html).toContain("queued input");
  expect(html).not.toContain("background");
  expect(html).not.toContain("Cancel job");
  expect(html).not.toContain(OLD);
  // Visible words in the summary, not only the glyph's accessible name.
  expect(html).toMatch(/<summary[\s\S]*>Needs attention · no progress for [^<]+<\/span>[\s\S]*<\/summary>/);
  expect(html).toMatch(/class="settling[^"]*attention/);
});

test("both: names jobs and queued input, and still warns when quiet", async () => {
  const render = await renderBanner;
  const fresh = render(live({ queued: 1, pending_async_work: true, jobs: [job] }));
  expect(fresh).toContain("Waiting on 1 background job · 1 queued message");
  expect(fresh).toMatch(/queued input/i);
  expect(fresh).toContain(`aria-label="Stop ${job.label}"`);
  expect(fresh).not.toContain("Needs attention");
  expect(fresh).not.toContain(OLD);
  const quiet = render(live({ queued: 1, pending_async_work: true, jobs: [job] }, true));
  expect(quiet).toMatch(/>Needs attention · no progress for [^<]+<\/span>/);
  expect(quiet).toMatch(/class="hint[ "]/);
});

test("the waiting card renders collapsed: title and one-line preview, the list and Stop buttons one click away", async () => {
  const html = (await renderBanner)(live({ pending_async_work: true, jobs: [job, { ...job, id: "bg_2", label: "bun run check" }] }));
  const card = html.match(/<details class="settling[^"]*"[^>]*>/)?.[0];
  expect(card).toBeDefined();
  expect(card).not.toMatch(/\sopen(?=[\s>=])/);
  const summary = html.slice(html.indexOf("<summary"), html.indexOf("</summary>"));
  expect(summary).toContain("Waiting on 2 commands");
  expect(summary).toContain("glab ci status --live, bun run check");
});

/** Execute the production clock effect; SSR deliberately does not run effects. */
async function clockEffect(component: string) {
  const source = await readFile(new URL(component, import.meta.url), "utf8");
  const body = [...source.matchAll(/\$effect\(\(\) => \{([\s\S]*?)\n  \}\);/g)].find(match => match[1]?.includes("setInterval"))?.[1];
  if (!body) throw new Error(`Missing production clock effect in ${component}`);
  const execute = new Function("store", "thread", "visible", "performance", "Date", "window", "setInterval", "clearInterval", "shown", `let now = 0, nowMs = 0; const pageVisible = true; return { cleanup: (() => {${body}})(), now: () => now };`);
  return (store: { openSummary?: { activity: string } | null; live?: { process?: string } | null }, thread: Record<string, unknown> | null, visible = true) => {
    let current = 100;
    const timers = new Map<number, { run: () => void; delay: number }>();
    const setInterval = (run: () => void, delay: number) => { const id = timers.size + 1; timers.set(id, { run, delay }); return id; };
    const clearInterval = (id: number) => { timers.delete(id); };
    const shown = store.openSummary?.activity === "settling" && store.live?.process === "live";
    const result = execute(store, thread, () => visible, { now: () => current }, { now: () => current }, { setInterval }, setInterval, clearInterval, shown) as { cleanup?: () => void; now: () => number };
    return { ...result, timers, tick: () => { current += 100; for (const timer of timers.values()) timer.run(); } };
  };
}

test("settlement clock is absent in empty, idle, stopped and hidden conversations", async () => {
  const effect = await clockEffect("SettlingBanner.svelte");
  for (const store of [
    { openSummary: null, live: null },
    { openSummary: { activity: "idle" }, live: { process: "live" } },
    { openSummary: { activity: "settling" }, live: { process: "stopped" } },
  ]) expect(effect(store, null).timers.size).toBe(0);
  const settling = { openSummary: { activity: "settling" }, live: { process: "live" } };
  expect(effect(settling, null, false).timers.size).toBe(0);
  const shown = effect(settling, null);
  expect([...shown.timers.values()].map(timer => timer.delay)).toEqual([1000]);
  expect(shown.now()).toBe(100);
  shown.tick();
  expect(shown.now()).toBe(200);
  shown.cleanup?.();
  expect(shown.timers.size).toBe(0);
  expect(effect(settling, null, false).timers.size).toBe(0);
  expect(effect(settling, null).timers.size).toBe(1);
});

test("header clock exists only while a settled timestamp is displayed", async () => {
  const effect = await clockEffect("ThreadHeader.svelte");
  for (const thread of [null, { settlement: { settled: false, settled_ms: 1 } }, { settlement: { settled: true, settled_ms: null } }]) {
    expect(effect({}, thread).timers.size).toBe(0);
  }
  const shown = effect({}, { settlement: { settled: true, settled_ms: 1 } });
  expect([...shown.timers.values()].map(timer => timer.delay)).toEqual([30_000]);
  expect(shown.now()).toBe(100);
  shown.tick();
  expect(shown.now()).toBe(200);
  shown.cleanup?.();
  expect(shown.timers.size).toBe(0);
});

test("waiting with queued input preserves attention, mark-done and disabled Stop reasons", async () => {
  const render = await renderBanner;
  const state = live({ queued: 1, pending_async_work: true, jobs: [job] }, true);
  const html = render(state, "waiting");
  expect(html).toContain("1 queued message");
  expect(html).toContain("Needs attention");
  expect(html).toContain("Mark done");
  expect(render(state, "waiting", { openReadOnly: true })).toContain('data-tooltip="Read-only conversation"');
  expect(render(state, "waiting", { openOffline: true })).toContain('data-tooltip="Machine offline"');
});
