import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compile, compileModule } from "svelte/compiler";
import { render } from "svelte/server";
import type { SubagentInfo } from "@melonsmasher/noli-contracts";

// The production component, server-rendered with its child components stubbed and a live root.
// It is compiled here at run time, so it is imported from a data URL, not statically.
const dataModule = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
const runtime = JSON.stringify(new URL("../../../node_modules/svelte/src/internal/server/index.js", import.meta.url).href);
const serverCode = (source: string, filename: string) => compile(source, { filename, generate: "server", dev: false }).js.code.replace(/['"]svelte\/internal\/server['"]/g, runtime);
const stub = JSON.stringify(dataModule(serverCode("<span></span>", "Stub.svelte")));
const store = JSON.stringify(dataModule("export const subagents = { rootLive: true };"));
const card = (await import(dataModule(serverCode(await readFile(new URL("SubagentGroupCard.svelte", import.meta.url), "utf8"), "SubagentGroupCard.svelte")
  .replace(/['"]\.\/(?:Icon|StatusGlyph|SubagentCard|SubagentElapsed|SubagentAvatar)\.svelte['"]/g, stub)
  .replace(/['"]\$lib\/subagents\.svelte['"]/g, store)
  .replace(/['"]@melonsmasher\/noli-presentation\/(timeline|metrics)['"]/g, (_, path: string) => JSON.stringify(import.meta.resolve(`@melonsmasher/noli-presentation/${path}`)))))).default;
const agent = (id: string, status: string) => ({ id, agent: "reviewer", kind: "sub", status, state: status === "running" ? "running" : "terminated", task: id, description: id, cost: 0, tokens: 0, duration_ms: 1000, tool_count: 3, created_at: 1, parent_id: "main" }) as unknown as SubagentInfo;
const summaryClass = (agents: SubagentInfo[]) => /<span class="([^"]*\bsummary\b[^"]*)"/.exec(render(card, { props: { agents, all: agents } }).body)?.[1]?.split(/\s+/) ?? [];

test("a failed member colours the summary as a failure even while another works", () => {
  expect(summaryClass([agent("a", "running"), agent("b", "failed")])).toContain("bad");
  expect(summaryClass([agent("a", "running"), agent("b", "failed")])).not.toContain("info");
  expect(summaryClass([agent("a", "running"), agent("b", "completed")])).toContain("info");
  expect(summaryClass([agent("a", "completed"), agent("b", "completed")])).not.toContain("info");
});

test("unchanged projected ids render current group totals and individual progress", async () => {
  const identity = Object.freeze({ id: "worker" });
  const launched = Object.freeze([identity]);
  const initial = { ...agent("worker", "running"), current_tool: "read", tool_count: 3 };
  const updated = { ...initial, current_tool: "write", duration_ms: 9000, tokens: 1200, tool_count: 11 };
  expect(render(card, { props: { agents: launched, all: [initial] } }).body).toContain("3 tools");
  expect(render(card, { props: { agents: launched, all: [updated] } }).body).toContain("11 tools");

  const source = await readFile(new URL("SubagentCard.svelte", import.meta.url), "utf8");
  const subagents = JSON.stringify(dataModule("export const subagents = { rootLive: true, report: () => null, all: [] };"));
  const appStore = JSON.stringify(dataModule("export const store = { live: null, openSummary: null };"));
  const elapsed = JSON.stringify(dataModule(serverCode('<script>let { duration } = $props();</script><span>{duration}ms</span>', "Elapsed.svelte")));
  const individual = (await import(dataModule(serverCode(source, "SubagentCard.svelte")
    .replace(/['"]\.\/(?:Icon|StatusGlyph|SubagentReport|SubagentAvatar|SubagentHoverCard)\.svelte['"]/g, stub)
    .replace(/['"]\.\/SubagentElapsed\.svelte['"]/g, elapsed)
    .replace(/['"]\$lib\/subagents\.svelte['"]/g, subagents)
    .replace(/['"]\$lib\/store\.svelte['"]/g, appStore)
    .replace(/['"]\$lib\/format['"]/g, JSON.stringify(import.meta.resolve("../format")))
    .replace(/['"]@melonsmasher\/noli-presentation\/(timeline|metrics)['"]/g, (_, path: string) => JSON.stringify(import.meta.resolve(`@melonsmasher/noli-presentation/${path}`)))))).default;
  const show = (all: SubagentInfo[]) => render(individual, { props: { agent: identity, all, metrics: true } }).body;
  expect(show([initial])).toContain("Running read");
  const output = show([updated]);
  expect(output).toContain("Running write");
  expect(output).toContain("11 tools");
  expect(output).toContain("9000ms");
  expect(output).not.toContain("Running read");

  // Exercise the actual card's client derivations too: the projected identity
  // never changes, while a new roster record must invalidate the rendered detail.
  const start = source.indexOf("  const agent = $derived("), end = source.indexOf("  const rootModel =", start);
  expect(start).toBeGreaterThan(0); expect(end).toBeGreaterThan(start);
  const script = `
    import { agentStatus, isActive, agentTitle, agentDetail } from ${JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/timeline"))};
    export function mount(identity, initial) {
      let api;
      const dispose = $effect.root(() => {
        let all = $state.raw(initial);
        const subagents = { rootLive: true, report: () => null }, notification = undefined;
        ${source.slice(start, end)}
        const rendered = [];
        $effect(() => rendered.push({ detail, duration: agent?.duration_ms, tokens: agent?.tokens }));
        api = { update(value) { all = value; }, rendered: () => rendered };
      });
      return { api, dispose };
    }
  `;
  const js = new Bun.Transpiler({ loader: "ts" }).transformSync(script);
  const internal = new URL("../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const compiled = compileModule(js, { filename: "live-card.svelte.js", generate: "client", dev: false }).js.code;
  // This module's specifier is generated from production source at runtime.
  const [{ mount }, { flush }] = await Promise.all([import(dataModule(compiled.replace(/['"]svelte\/internal\/client['"]/g, JSON.stringify(internal)))), import(internal)]);
  const mounted = mount(identity, [initial]);
  try {
    flush();
    expect(mounted.api.rendered()).toEqual([{ detail: "Running read", duration: 1000, tokens: 0 }]);
    mounted.api.update([updated]); flush();
    expect(mounted.api.rendered()).toEqual([{ detail: "Running read", duration: 1000, tokens: 0 }, { detail: "Running write", duration: 9000, tokens: 1200 }]);
    expect(launched[0]).toBe(identity);
  } finally { mounted.dispose(); }
});
