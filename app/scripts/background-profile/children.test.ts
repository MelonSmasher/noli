import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import type { AgentOutput, AgentsListResult } from "@melonsmasher/noli-contracts";

interface Responses { "agents.list": AgentsListResult; "agents.output": AgentOutput }
type Call = <C extends keyof Responses>(command: C, extra?: object) => Promise<Responses[C]>;
interface ChildEvent { event: string; binding_id?: string; agent_id?: string; agents?: AgentsListResult["agents"] }
interface FixtureRuntime {
  __TAURI_INTERNALS__: { invoke(command: string, args: object): Promise<{ result: Responses[keyof Responses] }> };
  __noliPerf: {
    live(event: ChildEvent): void;
    children: {
      tickRoster(): void; tick(): void; start(options: { everyMs: number }): void; stop(): void; stopRoster(): void;
      tickLifecycle(): void; startLifecycle(options: { everyMs: number }): void; stopLifecycle(): void;
      stats(): { outputBytes: number; outputCalls: number; appendedSpans: number; lifecycleEvents: number; lifecycleStarted: number; lifecycleFinished: number; lifecycleChildren: number };
    };
  };
}

const source = readFileSync(new URL("ipc.js", import.meta.url), "utf8");
function backend(options: object = {}) {
  const timers = new Map<number, () => void>();
  let next = 0;
  const window = { __NOLI_FIXTURE__: { replies: 1, older: 0, agents: 377, liveAgents: 12, childHistoryKb: 475, ...options } };
  runInNewContext(source, {
    window, location: { search: "" }, URLSearchParams, TextEncoder,
    performance: { now: () => 0 }, requestAnimationFrame() {},
    document: { documentElement: null, addEventListener() {}, querySelectorAll: () => [] },
    setTimeout: (fn: () => void) => { timers.set(++next, fn); return next; }, clearTimeout: (id: number) => timers.delete(id),
    setInterval: (fn: () => void) => { timers.set(++next, fn); return next; }, clearInterval: (id: number) => timers.delete(id),
  });
  // The owned JS fixture installs this exact in-process runtime on window.
  const runtime = window as unknown as FixtureRuntime;
  const call: Call = async <C extends keyof Responses>(command: C, extra: object = {}) => {
    const response = await runtime.__TAURI_INTERNALS__.invoke("client_call", { machineId: "local", call: { command: { command, thread_id: "thread-long", ...extra } } });
    // The fixture's command discriminant selects the corresponding response.
    return response.result as Responses[C];
  };
  return { perf: runtime.__noliPerf, call, timers };
}

async function history(call: Call, id: string) {
  const pages: AgentOutput[] = [];
  let offset: number | undefined;
  for (;;) {
    const page = await call("agents.output", { agent_id: id, offset });
    pages.unshift(page);
    if (page.next_offset === null) return pages;
    offset = page.next_offset;
  }
}

test("child fixture serves deterministic bounded pages with the production-sized distribution", async () => {
  const { call, perf } = backend();
  const roster = await call("agents.list");
  expect(roster.agents.filter(agent => agent.kind === "sub")).toHaveLength(377);
  expect(roster.agents.filter(agent => agent.kind === "sub" && agent.live && agent.state === "running")).toHaveLength(12);
  expect(roster.agents.slice(1).every(agent => agent.parent_id === "main")).toBe(true);
  const pages = await history(call, "child-0001");
  expect(pages.length).toBeGreaterThan(2);
  expect(pages.every(page => page.spans.length <= 200 && page.spans.length > 0)).toBe(true);
  const ids = pages.flatMap(page => page.spans.map(span => span.id));
  expect(new Set(ids).size).toBe(ids.length);
  for (const page of pages) for (const span of page.spans) expect(page.text.slice(span.start, span.end)).toStartWith("Child child-0001 entry ");
  const bytes = pages.reduce((sum, page) => sum + Buffer.byteLength(JSON.stringify(page)), 0);
  expect(bytes).toBeGreaterThan(425 * 1024);
  expect(bytes).toBeLessThan(525 * 1024);
  expect(perf.children.stats().outputBytes).toBe(bytes);
  expect(perf.children.stats().outputCalls).toBe(pages.length);
  const large = await history(call, "child-0053");
  const largeBytes = large.reduce((sum, page) => sum + Buffer.byteLength(JSON.stringify(page)), 0);
  expect(largeBytes / bytes).toBeGreaterThan(4.9);
  expect(largeBytes / bytes).toBeLessThan(5.1);
  expect(await history(backend().call, "child-0001")).toEqual(pages);
});

test("child fixture progress ticks change no history and append events name only changed children", async () => {
  const { perf, call, timers } = backend();
  const before = await call("agents.list");
  const oldPage = await call("agents.output", { agent_id: "child-0001" });
  perf.children.tickRoster();
  const after = await call("agents.list");
  expect(after.agents[1].duration_ms).toBeGreaterThan(before.agents[1].duration_ms);
  expect(after.agents[1].tokens).toBeGreaterThan(before.agents[1].tokens);
  expect(after.agents[1].current_tool).not.toBe(before.agents[1].current_tool);
  expect(after.agents[13]).toEqual(before.agents[13]);
  expect(await call("agents.output", { agent_id: "child-0001" })).toEqual(oldPage);
  const events: ChildEvent[] = [];
  perf.live = event => events.push(event);
  perf.children.tick();
  expect(events).toHaveLength(12);
  expect(events[0]).toEqual({ event: "child_history_changed", binding_id: "binding-1", agent_id: "child-0001" });
  const page = await call("agents.output", { agent_id: "child-0001" });
  expect(page.spans.at(-1).id).not.toBe(oldPage.spans.at(-1).id);
  expect(page.spans.at(-2).id).toBe(oldPage.spans.at(-1).id);
  expect(perf.children.stats().appendedSpans).toBe(12);
  perf.children.start({ everyMs: 3000 });
  expect(timers.size).toBe(2);
  perf.children.stop(); perf.children.stopRoster();
  expect(timers.size).toBe(0);
});

test("explicit visual-test rosters remain available on their selected thread", async () => {
  const agents = [{ id: "custom", agent: "Custom", kind: "sub", status: "completed", duration_ms: 1, cost: 0, tokens: 1, tool_count: 0 }];
  const { call } = backend({ agents });
  expect((await call("agents.list", { thread_id: "custom-thread" })).agents).toEqual(agents);
  expect((await backend().call("agents.list", { thread_id: "thread-short-1" })).agents).toEqual([]);
});

test("lifecycle producer starts and finishes children across the roster without fetching history", async () => {
  const { perf, call, timers } = backend();
  const events: ChildEvent[] = [];
  perf.live = event => events.push(event);
  for (let i = 0; i < 11; i++) perf.children.tickLifecycle();
  const measured = perf.children.stats();
  expect(measured.lifecycleEvents).toBe(11);
  expect(measured.lifecycleChildren).toBe(365);
  expect(measured.lifecycleStarted).toBe(440);
  expect(measured.lifecycleFinished).toBe(400);
  expect(measured.outputCalls).toBe(0);
  expect(events.every(event => event.event === "subagents" && event.agents?.length === 378)).toBe(true);
  expect(events[0].agents?.[13].status).toBe("running");
  expect(events[1].agents?.[13].status).toBe("completed");
  expect((await call("agents.list")).agents.filter(agent => agent.kind === "sub" && agent.live)).toHaveLength(52);
  perf.children.startLifecycle({ everyMs: 1000 });
  expect(timers.size).toBe(2);
  perf.children.stopLifecycle(); perf.children.stopRoster();
  expect(timers.size).toBe(0);
});
