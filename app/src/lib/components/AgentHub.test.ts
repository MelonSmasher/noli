import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import type { SubagentInfo, UsageTotals } from "@melonsmasher/noli-contracts";

/** Render the production overview with roster data and an independent Gateway ledger. */
async function agentHub() {
  const source = await readFile(new URL("AgentHub.svelte", import.meta.url), "utf8");
  const module = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
  const component = module("export default function Component() {}");
  const imports: Record<string, string> = {
    "svelte": import.meta.resolve("svelte"),
    "svelte/internal/server": import.meta.resolve("svelte/internal/server"),
    "$lib/subagents.svelte": module("export const subagents = { get all() { return globalThis.__agentHubAgents; }, rootLive: true, error: null, readonlyReason: null, report(id) { return globalThis.__agentHubReports[id] ?? null; }, loadReport() { throw new Error('Roster must not fetch reports'); } };"),
    "$lib/surface": module("export const heldWhileHidden = () => read => read(); export const provideSurfaceVisibility = () => {};"),
    "@melonsmasher/noli-presentation/timeline": import.meta.resolve("@melonsmasher/noli-presentation/timeline"),
    "@melonsmasher/noli-presentation/metrics": import.meta.resolve("@melonsmasher/noli-presentation/metrics"),
    "@melonsmasher/noli-presentation/brand": import.meta.resolve("@melonsmasher/noli-presentation/brand"),
    "$lib/store.svelte": module('export const store = { open: { machineId: "machine", id: "thread" } };'),
    "$lib/gateway.svelte": module("export const gatewayFor = () => ({ watch() {}, live: { threads: [{ thread_id: 'thread', totals: globalThis.__agentHubLedger }] } });"),
    "./Icon.svelte": component,
    "./gateway/ProviderMark.svelte": component,
    "./SubagentAvatar.svelte": component,
    "./loading/StateMessage.svelte": component,
  };
  const compiled = compile(source, { filename: "AgentHub.svelte", generate: "server", dev: false }).js.code
    .replace(/\bfrom\s*(["'])([^"']+)\1/g, (_match, _quote: string, specifier: string) => {
      if (!imports[specifier]) throw new Error(`Unresolved AgentHub import: ${specifier}`);
      return `from ${JSON.stringify(imports[specifier])}`;
    });
  // This component's data: URL is generated at runtime, so a static import cannot name it.
  const view = (await import(module(compiled))).default;
  return (agents: SubagentInfo[], reports: Record<string, string> = {}) => {
    Object.assign(globalThis, { __agentHubLedger: ledger, __agentHubAgents: agents, __agentHubReports: reports });
    return render(view, { props: { onclose() {} } }).body
      .replace(/<!--[^>]*-->/g, "")
      .replace(/ class="([^"]*)"/g, (_match, value: string) => {
        const classes = value.split(/\s+/).filter(name => name && !name.startsWith("svelte-"));
        return classes.length ? ` class="${classes.join(" ")}"` : "";
      });
  };
}

const renderHub = agentHub();
const token = { value: 1000, quality: "reported" as const, completeness: "complete" as const };
const ledger = {
  interval: { resolution: "hour", start_ms: 0, end_ms: 1 }, requests: 1, attempts: 1, failures: 0,
  input: token, output: token, cache_read: token, cache_write: token, reasoning: token,
  api_charges_usd: { usd: 0.5, quality: "reported", completeness: "complete" },
  subscription_value_usd: { usd: 3, quality: "estimated", completeness: "complete" },
  ttft_p50_ms: null, latency_p50_ms: null,
} as UsageTotals;
const agent = (id: string, status: string, extra: Partial<SubagentInfo> = {}): SubagentInfo => ({
  id, agent: "Worker", description: `Agent ${id}`, task: `Task ${id}`, status, kind: "sub", cost: 0,
  duration_ms: 2000, tokens: 123, tool_count: 4, ...extra,
});

test("the comparison table shows running and finished agents together", async () => {
  const html = (await renderHub)([agent("live", "running", { current_tool: "bash", last_intent: "Inspecting the build" }), agent("done", "completed")]);
  expect(html).toContain('<table aria-label="Agents">');
  expect(html).toContain('<tbody aria-label="Running">');
  expect(html).toContain('<tbody aria-label="Finished">');
  expect(html).toContain('data-agent-id="live"');
  expect(html).toContain('data-agent-id="done"');
  expect(html).toContain('<code>bash</code>');
  expect(html).toContain("Inspecting the build");
  expect(html).toContain('tabindex="0" aria-label="Open Worker"');
});

test("each agent shows its name and model once, never its name again as activity", async () => {
  const html = (await renderHub)([
    agent("QueueBulk", "running", { agent: "QueueBulk", description: null, task: null, model: "noli-anthropic/claude-opus-5-5" }),
    agent("Sol", "completed", { agent: "Sol", description: "Review the queue lane", model: "noli-codex/gpt-6.1-sol" }),
    agent("Bare", "completed", { agent: "Bare", description: null, task: null }),
  ]);
  expect(html).toContain('<span class="agent-name">QueueBulk</span><span class="model" data-tooltip="noli-anthropic/claude-opus-5-5"><span class="model-label">opus-5-5</span></span>');
  expect(html).toContain('<span class="model-label">sol 6.1</span>');
  expect(html.match(/QueueBulk/g)?.length).toBe(3); // aria-label, data-agent-id, name
  expect(html).toContain("<span>Review the queue lane</span>");
  // The section and status dot already say it finished.
  expect(html).toMatch(/data-agent-id="Bare"[\s\S]*?<td class="doing"><span><\/span><\/td>/);
});

test("finished failures and stopped agents precede successful outcomes without report reads", async () => {
  const html = (await renderHub)([
    agent("done", "completed"), agent("failed", "failed", { last_intent: "Build failed" }), agent("stopped", "aborted"),
  ], { done: '{"summary":"The fix is complete"}' });
  expect(html.indexOf('data-agent-id="failed"')).toBeLessThan(html.indexOf('data-agent-id="done"'));
  expect(html.indexOf('data-agent-id="stopped"')).toBeLessThan(html.indexOf('data-agent-id="done"'));
  expect(html).toContain("Failed: Build failed");
  expect(html).toContain("The fix is complete");
});

test("summary tokens use the Gateway ledger while row counters use the agent", async () => {
  const html = (await renderHub)([agent("done", "completed", { tokens: 777, tool_count: 9 })]);
  const summary = html.match(/<p class="summary"[^>]*>([\s\S]*?)<\/p>/)?.[1];
  expect(summary).toContain("4.0k tokens");
  expect(summary).toContain("9 tool calls");
  expect(html).toContain('class="number">777</td>');
  expect(html).not.toContain("API charges");
  expect(html).not.toContain("Plan API-equivalent estimate");
});

test("agents without a parent show Main without inventing a parent agent", async () => {
  const html = (await renderHub)([agent("orphan", "completed", { parent_id: "missing" })]);
  expect(html).toContain('class="parent">Main</td>');
});
