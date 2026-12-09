import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import type { Money, TimelineItem } from "@melonsmasher/noli-contracts";

const module = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
const runtime = (path: string) => JSON.stringify(new URL(`../../../node_modules/svelte/src/${path}`, import.meta.url).href);
async function serverComponent(file: string, replacements: [RegExp, string][] = []) {
  const source = file.endsWith(".svelte") ? await readFile(new URL(file, import.meta.url), "utf8") : file;
  let code = compile(source, { filename: file.endsWith(".svelte") ? file : "Stub.svelte", generate: "server", dev: false }).js.code
    .replace(/['"]svelte\/internal\/server['"]/g, runtime("internal/server/index.js"))
    .replace(/['"]svelte['"]/g, runtime("index-server.js"));
  for (const [from, to] of replacements) code = code.replace(from, to);
  return module(code);
}

// data: modules are cached by URL, so every render shares these stand-ins.
const store: Record<string, unknown> = {};
const cost: { total: Money; api: Money; plan: Money } = { total: { usd: null, quality: "unknown", completeness: "unknown" }, api: { usd: null, quality: "unknown", completeness: "unknown" }, plan: { usd: null, quality: "unknown", completeness: "unknown" } };
Object.assign(globalThis as Record<string, unknown>, { __sessionStatisticsStore: store, __sessionStatisticsCost: cost, __sessionStatisticsNow: 0 });
/** Server-renders the production bar against a stand-in open thread. */
const bar = await (async () => {
  const empty = await serverComponent("");
  const url = await serverComponent("SessionStatistics.svelte", [
    [/['"]\$lib\/store\.svelte['"]/g, JSON.stringify(module("export const store = globalThis.__sessionStatisticsStore;"))],
    [/['"]\$lib\/gateway\.svelte['"]/g, JSON.stringify(module("export function gatewayFor() { return { live: null, watch() {} }; }"))],
    [/['"]\$lib\/session-cost['"]/g, JSON.stringify(module("export function sessionCostParts() { return {}; } export function sessionCostSummary() { return globalThis.__sessionStatisticsCost; }"))],
    [/['"]\$lib\/sources['"]/g, JSON.stringify(module("export const CHANGE_STATE_LABEL = {}, CHECKS_GLYPH = {}, CHECKS_LABEL = {}; export function machineIcon() { return 'laptop'; } export function changeNoun() { return 'MR'; }"))],
    [/['"]\$lib\/api['"]/g, JSON.stringify(module("export async function clientCall() {}"))],
    [/['"]\$lib\/second-clock\.svelte['"]/g, JSON.stringify(module("export const secondClock = { get now() { return globalThis.__sessionStatisticsNow; } };"))],
    [/['"]\$lib\/toasts\.svelte['"]/g, JSON.stringify(module("export const toasts = { push() {} };"))],
    [/['"]@melonsmasher\/noli-presentation\/metrics['"]/g, JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/metrics"))],
    [/['"]@melonsmasher\/noli-presentation\/timeline['"]/g, JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/timeline"))],
    [/['"]@melonsmasher\/noli-presentation\/brand['"]/g, JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/brand"))],
    [/['"]\.\/gateway\/ProviderMark\.svelte['"]/g, JSON.stringify(await serverComponent(`<script lang="ts">let { provider } = $props();</script><i data-mark={provider}></i>`))],
    [/['"]\.\/(?:OmpProgress|Icon|ProjectBadge|ThinkingEffort|ForgeResourceDetails)\.svelte['"]/g, JSON.stringify(empty)],
  ]);
  // The compiled production component is a runtime data: URL; no static import can name it.
  return (await import(url)).default;
})();

const catalog: { default: { models: { id: string; name: string; provider: string }[] } } = { default: { models: [] } };
function renderBar({ activity = "idle", git = null, total = cost.total, model = null, props = {}, thread = "thread", timeline = [] }: { activity?: string; git?: object | null; total?: Money; model?: { id: string; name: string } | null; props?: object; thread?: string; timeline?: TimelineItem[] } = {}): string {
  cost.total = total;
  Object.assign(store, {
    open: { machineId: "machine", id: thread, key: `machine/${thread}`, workspace: { path: "/work" } },
    openSummary: { activity, project_id: null, git, workspace: { kind: "checkout", path: "/work", branch: "main" }, changes: [] },
    workspaceGit: null, live: model ? { process: "live", statuses: [], running_tools: [], subagents: [], queue: { steering: [], follow_up: [] }, session: { activity: "idle", model } } : null, openOffline: false, openReadOnly: false, openRunning: false, servers: { machine: { info: { model_catalogs: catalog } } },
    timeline,
    machine: () => null, project: () => null, isConnected: () => true, can: () => false,
  });
  return render(bar, { props }).body;
}
const segment = (body: string, name: string) => body.match(new RegExp(`<[a-z]+[^>]*class="segment ${name}[^"]*"[^>]*>[\\s\\S]*?</(?:span|button)>`))?.[0] ?? "";

test("the model segment swaps the maker word for the model's product mark and keeps the full name for tooltip and screen readers", () => {
  for (const [model, mark, label] of [
    [{ id: "anthropic/claude-opus-4-7", name: "Claude Opus 4.7" }, "claude", "Opus 4.7"],
    [{ id: "noli-codex/gpt-6.1-sol", name: "GPT-6.1-Sol" }, "codex", "Sol 6.1"],
    [{ id: "openai/gpt-6.1-sol", name: "GPT-6.1-Sol" }, "openai", "Sol 6.1"],
  ] as const) {
    const segmentHtml = segment(renderBar({ model }), "model");
    expect(segmentHtml).toContain(`data-mark="${mark}"`);
    expect(segmentHtml.replace(/<[^>]*>/g, "")).toBe(label);
    expect(segmentHtml).toContain(`data-tooltip="Current model: ${model.name}"`);
    expect(segmentHtml).toContain(`aria-label="Current model: ${model.name}"`);
  }
  const unknown = segment(renderBar({ model: { id: "acme/mystery-1", name: "Mystery 1" } }), "model");
  expect(unknown).not.toContain("data-mark");
  expect(unknown.replace(/<[^>]*>/g, "")).toBe("Mystery 1");
});

test("the bar shows the cost without a partial mark and the tooltip notes partial totals", () => {
  const partial = segment(renderBar({ total: { usd: 1.5, quality: "partial", completeness: "partial" } }), "cost");
  expect(partial).toContain("$1.50");
  expect(partial).not.toContain("+");
  expect(partial).toContain("Some costs aren't known yet");
  const complete = segment(renderBar({ total: { usd: 1.5, quality: "reported", completeness: "complete" } }), "cost");
  expect(complete).toContain("$1.50");
  expect(complete).not.toContain("+");
  expect(complete).not.toContain("known yet");
});

test("the git segment appears only when the branch is ahead or behind", () => {
  const synced = renderBar({ git: { upstream: "origin/main", ahead: 0, behind: 0 } });
  expect(synced).not.toContain("in sync");
  expect(segment(synced, "git")).toBe("");
  expect(segment(renderBar({ git: { upstream: "origin/main", ahead: 2, behind: 1 } }), "git")).toContain("↑2 ↓1");
});

const child = (model: string, state = "running") => ({ model: { id: "anthropic/claude-opus-4-7", name: "Claude Opus 4.7" }, props: { childSelected: true, selectedAgent: { id: "child", agent: "explore", state, status: state, live: true, model, duration_ms: 65_000 } } });
/** The accessible name: a `role="img"` element's aria-label (a plain span's would be ignored). */
const statusName = (body: string) => /<span class="status-glyph[^"]*" role="img" aria-label="([^"]*)"/.exec(segment(body, "identity"))?.[1];

test("the identity glyph is a named image, and the status word is not visible text", () => {
  for (const [activity, label] of [["running", "Working"], ["idle", "Idle"], ["waiting", "Waiting"]]) {
    const body = renderBar({ activity });
    expect(statusName(body)).toBe(`Status: ${label}`);
    expect(segment(body, "identity").replace(/<[^>]*>/g, "")).not.toContain(label);
  }
  expect(statusName(renderBar({ props: { agentsOpen: true } }))).toBe("Root session statistics. Status: Idle");
  expect(statusName(renderBar({ activity: "running", props: { agentsOpen: true } }))).toBe("Root session statistics. Status: Working");
  expect(statusName(renderBar({ activity: "waiting", props: { agentsOpen: true } }))).toBe("Root session statistics. Status: Waiting");
  const focused = renderBar(child("anthropic/claude-opus-4-7"));
  expect(statusName(focused)).toBe("Status: Working");
  // The elapsed timer stays outside the image, so its text is still read.
  expect(focused.replace(/<!--[^>]*-->/g, "")).toMatch(/aria-label="Status: Working"><\/span><span class="elapsed[^"]*">1:05<\/span>/);
});

const turnItem = (id: string, turn: string, created_ms: number, body: TimelineItem["body"]): TimelineItem => ({ id, created_ms, turn_id: turn, binding_id: "b", entry_id: null, on_path: true, body });
const prompt = (id: string, turn: string, created_ms: number, delivery: "prompt" | "steer" = "prompt") => turnItem(id, turn, created_ms, { kind: "prompt", text: "Go", images: [], delivery, state: "sent" } as TimelineItem["body"]);
const reply = (id: string, turn: string, created_ms: number) => turnItem(id, turn, created_ms, { kind: "assistant", blocks: [{ type: "text", text: "Working." }], model: null, error: null, aborted: false } as TimelineItem["body"]);
const clock = (body: string) => /<span class="elapsed[^"]*">([^<]*)<\/span>/.exec(body)?.[1] ?? null;

test("the root clock times the turn, not the view: switching threads, waiting and same-turn steers never restart it", () => {
  const T = Date.UTC(2026, 9, 27, 12);
  const a = [prompt("a-old", "a1", T - 600_000), reply("a-old-reply", "a1", T - 590_000), prompt("a", "a2", T), reply("a-reply", "a2", T + 5_000)];
  const b = [prompt("b", "b1", T + 50_000)];
  const at = (now: number, options: Parameters<typeof renderBar>[0]) => { (globalThis as Record<string, unknown>).__sessionStatisticsNow = now; return clock(renderBar(options)); };
  // Turn A is 65 s in when its thread is open.
  expect(at(T + 65_000, { activity: "running", thread: "a", timeline: a })).toBe("1:05");
  // Running thread B has its own clock.
  expect(at(T + 80_000, { activity: "running", thread: "b", timeline: b })).toBe("0:30");
  // Back on A, its turn kept counting while B was open.
  expect(at(T + 125_000, { activity: "running", thread: "a", timeline: a })).toBe("2:05");
  // Waiting on background work and a steer the agent took stay in the same turn.
  expect(at(T + 130_000, { activity: "waiting", thread: "a", timeline: a })).toBe("2:10");
  const steered = [...a, prompt("steer", "a2", T + 140_000, "steer"), reply("steer-reply", "a2", T + 141_000)];
  expect(at(T + 150_000, { activity: "running", thread: "a", timeline: steered })).toBe("2:30");
  // The next actual turn starts its own clock; an ended turn shows none.
  expect(at(T + 200_000, { activity: "running", thread: "a", timeline: [...steered, prompt("next", "a3", T + 190_000)] })).toBe("0:10");
  expect(at(T + 200_000, { activity: "idle", thread: "a", timeline: steered })).toBeNull();
  // Opening a long turn whose opening message isn't loaded shows no invented time.
  expect(at(T + 200_000, { activity: "running", thread: "a", timeline: [reply("tail", "a2", T + 199_000)] })).toBeNull();
});

test("a focused child keeps its observed id, even when a catalog alias is reassigned", () => {
  // Generation 1: the child's id is an alias pointing at Claude.
  catalog.default.models = [{ id: "noli-gateway/fast", name: "Claude Opus 4.7", provider: "noli-gateway" }];
  const before = segment(renderBar(child("noli-gateway/fast")), "model");
  // Generation 2: the same alias now resolves to GPT; the retained child ran on the old target.
  catalog.default.models = [{ id: "noli-gateway/fast", name: "GPT-6.1-Sol", provider: "noli-gateway" }];
  const after = segment(renderBar(child("noli-gateway/fast")), "model");
  for (const html of [before, after]) {
    expect(html).not.toContain("data-mark");
    expect(html.replace(/<[^>]*>/g, "")).toBe("noli-gateway/fast");
    expect(html).toContain('aria-label="Current model: noli-gateway/fast"');
  }
  // A concrete id keeps its own words beside the mark; an unknown one shows whole.
  const concrete = segment(renderBar(child("anthropic/claude-opus-4-7")), "model");
  expect(concrete).toContain('data-mark="claude"');
  expect(concrete.replace(/<[^>]*>/g, "")).toBe("opus-4-7");
  expect(concrete).toContain('aria-label="Current model: anthropic/claude-opus-4-7"');
  const unknown = segment(renderBar(child("acme/mystery-1")), "model");
  expect(unknown).not.toContain("data-mark");
  expect(unknown.replace(/<[^>]*>/g, "")).toBe("acme/mystery-1");
});

