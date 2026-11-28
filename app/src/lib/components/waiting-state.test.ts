import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compile, compileModule } from "svelte/compiler";
import { render } from "svelte/server";

// @ts-ignore Svelte's internal client test runtime does not publish declarations.
import { flush } from "svelte/internal/client";
import type { LiveState } from "@melonsmasher/noli-contracts";
import { observeProgress, settlingStatus, STUCK_AFTER_MS } from "@melonsmasher/noli-presentation/timeline";
const dataModule = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;

test("sidebar waiting takes precedence over active agents, with distinct working and idle states", async () => {
  const source = await readFile(new URL("ThreadStatus.svelte", import.meta.url), "utf8");
  const compiled = compile(source, { filename: "ThreadStatus.svelte", generate: "server", dev: false }).js.code
    .replace(/['"]svelte\/internal\/server['"]/g, JSON.stringify(new URL("../../../node_modules/svelte/src/internal/server/index.js", import.meta.url).href))
    .replace(/['"]\.\/Icon\.svelte['"]/g, JSON.stringify(dataModule("export default function Icon() {}")))
    .replace(/['"]\.\/OmpProgress\.svelte['"]/g, JSON.stringify(dataModule("export default function OmpProgress() {}")));
  // The compiled component exists only at runtime as a data: module.
  const component = (await import(dataModule(compiled))).default;
  const props = { unread: false, attention: false, settled: false, activeAgentCount: 2 };
  const waiting = render(component, { props: { ...props, activity: "waiting" } }).body;
  expect(waiting).toContain('aria-label="Waiting on background work"');
  expect(waiting).not.toContain("agent-ghost");
  expect(render(component, { props: { ...props, activeAgentCount: 0, activity: "running" } }).body).toContain('aria-label="Running"');
  expect(render(component, { props: { ...props, activeAgentCount: 0, activity: "idle" } }).body).not.toContain("Waiting on background work");
});

test("production banner clock advances pending attention and is idle without a visible banner", async () => {
  const source = await readFile(new URL("SettlingBanner.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  $effect(() => {\n    if (!visible()");
  const end = source.indexOf("  const canStop", start);
  if (start < 0 || end < start) throw new Error("Missing production elapsed-clock effect");
  const code = `export function mount(timers) {
    let api;
    const dispose = $effect.root(() => {
      let surfaceShown = $state(true), pageVisible = $state(true), expanded = $state(true), pending = $state(null), status = $state(null);
      const shown = $derived(pending !== null || status !== null);
      let nowMs = $state(0), now = $state(0);
      const visible = () => surfaceShown;
      const Date = { now: timers.now }, performance = { now: timers.now };
      const setInterval = timers.start, clearInterval = timers.stop;
      ${source.slice(start, end)}
      api = { work(value) { pending = value; }, settle(value) { status = value; }, show(value) { surfaceShown = value; }, page(value) { pageVisible = value; }, expand(value) { expanded = value; }, time: () => now, wall: () => nowMs };
    });
    return { api: () => api, dispose };
  }`;
  const internal = new URL("../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const compiled = compileModule(code, { filename: "waiting-clock.svelte.js", generate: "client", dev: false }).js.code
    .replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal));
  // The rune harness is compiled from production source at runtime.
  const module = await import(dataModule(compiled));
  const active = new Map<number, () => void>();
  let next = 0, time = 1_000;
  const mounted = module.mount({ now: () => time, start(callback: () => void, delay: number) { expect(delay).toBe(1000); active.set(++next, callback); return next; }, stop(id: number) { active.delete(id); } });
  flush();
  const api = mounted.api();
  try {
    expect(active.size).toBe(0);
    api.work({ items: [{}] }); flush(); expect(active.size).toBe(1);
    for (const callback of active.values()) callback();
    flush(); expect(api.time()).toBeGreaterThan(0); expect(active.size).toBe(1);
    api.expand(false); flush(); expect(active.size).toBe(1);
    api.expand(true); flush(); expect(active.size).toBe(1);
    api.show(false); flush(); expect(active.size).toBe(0);
    api.show(true); flush(); expect(active.size).toBe(1);
    api.page(false); flush(); expect(active.size).toBe(0);
    api.page(true); flush(); expect(active.size).toBe(1);
    api.work(null); flush(); expect(active.size).toBe(0);
    api.work({ items: [] }); flush(); expect(active.size).toBe(1);
    api.work(null); api.settle({}); flush(); expect(active.size).toBe(1);
    const live: LiveState = { process: "live", process_detail: null, capabilities: [], queue: { steering: [], follow_up: [] }, statuses: [], widgets: [], subagents: [], running_tools: [], session: null, progress_ms: 0, progress_observed_ms: 0 };
    observeProgress(live, 0);
    expect(settlingStatus("settling", live, api.time())?.stuck).toBe(false);
    time = STUCK_AFTER_MS + 1;
    for (const callback of active.values()) callback();
    flush();
    expect(settlingStatus("settling", live, api.time())).toMatchObject({ stuck: true, attention: true });
    api.settle(null); flush(); expect(active.size).toBe(0);
    api.work({ items: [{}] }); flush(); expect(active.size).toBe(1);
  } finally { mounted.dispose(); }
  expect(active.size).toBe(0);
});
