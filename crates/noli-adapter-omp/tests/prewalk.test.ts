import { expect, test } from "bun:test";
import { mkdtemp, mkdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import prewalk from "../src/prewalk";

type Model = { provider: string; id: string };
type WakeSources = { readonly jobs: readonly string[]; readonly agents: readonly string[]; readonly queued: boolean };
type Event = { type: string; source?: string; level?: string; message?: string };
type Entry = { type: string; customType: string; data: unknown };
const implementation = { provider: "noli-fixture", id: "implementation" };
const planning = { provider: "noli-fixture", id: "planning" };
const alternate = { provider: "noli-fixture", id: "alternate" };
type Context = { agent: { id: string; kind: string }; ui: { setStatus(key: string, text?: string): void } };

// Fixtures exercise the actual extension's public SDK calls and callbacks.
// The separate certified smoke owns native todo/write/HTTP/handoff evidence.
async function fixture(options: { entries?: Entry[]; enabled?: boolean; target?: string; delaySelection?: boolean; missingPolicy?: boolean; paused?: boolean } = {}) {
  const directory = await mkdtemp(join(tmpdir(), "noli-prewalk-"));
  const root = join(directory, "sdk");
  const previous = { root: process.env.NOLI_OMP_SDK_ROOT, bridge: process.env.NOLI_BRIDGE_DIR };
  await mkdir(join(root, "src/session"), { recursive: true });
  await mkdir(join(root, "src/config"), { recursive: true });
  await writeFile(join(root, "src/session/settings.ts"), `export const cfgPrewalkEnabled = { get: s => s.enabled, provenance: s => s.runtime ? "runtime" : "global", override: (s,v) => { s.enabled=v; s.runtime=true; }, clearOverride: s => { s.enabled=true; s.runtime=false; } };`);
  await writeFile(join(root, "src/config/model-resolver.ts"), `
const patterns = (selector, settings) => [selector.startsWith("@") ? settings.getModelRole(selector.slice(1)) : selector];
export const resolveConfiguredModelPatterns = patterns;
export function parseModelPattern(pattern, models) { const [id, thinkingLevel] = pattern.split(":"); return { model: models.find(m => m.provider+"/"+m.id === id), thinkingLevel }; }
export const resolveModelRoleValue = (selector, models, {settings}) => ({ ...parseModelPattern(patterns(selector,settings)[0],models), matchedPatternIndex: 0 });
`);
  let policy = { enabled: options.enabled ?? true, target: options.target ?? "noli-fixture/planning", revision: "first", thinking: "high" };
  if (!options.missingPolicy) await writeFile(join(directory, "prewalk.json"), JSON.stringify(policy));
  process.env.NOLI_OMP_SDK_ROOT = root;
  process.env.NOLI_BRIDGE_DIR = directory;
  // The production poll is lifetime-bounded; these tests drive its callback
  // and macrotask queue deterministically instead of waiting on a platform clock.
  const timers = { setTimeout: globalThis.setTimeout, setInterval: globalThis.setInterval,
    clearTimeout: globalThis.clearTimeout, clearInterval: globalThis.clearInterval };
  const intervals = new Set<() => void>();
  const tasks = new Set<() => void>();
  globalThis.setTimeout = ((callback: () => void) => { tasks.add(callback); return { unref() {}, callback }; }) as unknown as typeof setTimeout;
  globalThis.setInterval = ((callback: () => void) => { intervals.add(callback); return { unref() {}, callback }; }) as unknown as typeof setInterval;
  globalThis.clearTimeout = ((timer: { callback?: () => void }) => { if (timer?.callback) tasks.delete(timer.callback); }) as unknown as typeof clearTimeout;
  globalThis.clearInterval = ((timer: { callback?: () => void }) => { if (timer?.callback) intervals.delete(timer.callback); }) as unknown as typeof clearInterval;
  const handlers = new Map<string, (event: unknown, context: Context) => unknown | Promise<unknown>>();
  const listeners = new Set<(event: Event) => void>();
  const gates = new Set<() => { stop: true; reason: string } | undefined>();
  const disposers: (() => void)[] = [];
  const notices: string[] = [];
  const statuses = new Map<string, string>();
  const calls: { kind: string; model?: string; thinking?: string; ephemeral?: boolean }[] = [];
  const entries = options.entries ?? [];
  let pending: { target: Model; thinkingLevel?: string } | undefined;
  let nativeId = "native-one";
  let idleWaiter = Promise.withResolvers<void>();
  let runEndWaiter = Promise.withResolvers<void>();
  let transitionWaiter = Promise.withResolvers<void>();
  let selection = options.delaySelection ? Promise.withResolvers<void>() : undefined;
  const models = [implementation, planning, alternate];
  const settings = { revision: 0, enabled: true, runtime: false, getModelRole: (role: string) => role === "plan" ? "noli-fixture/alternate:low" : "noli-fixture/implementation:high" };
  const emit = (event: Event) => { for (const listener of listeners) listener(event); };
  const session = {
    settings, model: implementation, effort: "high", isBusyForSnapshot: false, isSessionTransitioning: false,
    hasAdmittedSubmission: false, isDisposed: false, isAborting: false, queuedMessageCount: 0,
    scopedModels: [] as { model: Model }[], modelRegistry: { getAvailable: () => models },
    isRunActive: options.paused ?? false,
    wakeSources: (options.paused ? { jobs: ["background-job"], agents: [], queued: false } : undefined) as WakeSources | undefined,
    getAvailableModels: () => models,
    configuredThinkingLevel: () => session.effort,
    waitForRunEnd: async () => {
      do {
        if (session.isBusyForSnapshot) await idleWaiter.promise;
        if (session.isRunActive) await runEndWaiter.promise;
      } while (session.isBusyForSnapshot || session.isRunActive);
    },
    waitForSessionTransition: async () => { if (session.isSessionTransitioning) await transitionWaiter.promise; },
    async setModelTemporary(model: Model, thinking?: string, opts?: { ephemeral?: boolean }) {
      calls.push({ kind: "select", model: model.id, thinking, ephemeral: opts?.ephemeral });
      if (selection) { await selection.promise; selection = undefined; }
      session.model = model; session.effort = thinking ?? (model.id === "implementation" ? "high" : "low"); emit({ type: "model_changed" });
    },
    setThinkingLevel(thinking?: string) { calls.push({ kind: "thinking", thinking }); session.effort = thinking ?? "off"; },
    armPrewalk(target: Model, thinkingLevel?: string) {
      calls.push({ kind: "arm", model: target.id, thinking: thinkingLevel });
      if (target.id === session.model.id && thinkingLevel === session.effort) return false;
      pending = { target, thinkingLevel }; return true;
    },
    disarmPrewalk() { pending = undefined; }, getPrewalkState: () => pending,
    sessionManager: { getSessionId: () => nativeId, getBranch: () => entries,
      appendCustomEntry(customType: string, data: unknown) { entries.push({ type: "custom", customType, data }); return String(entries.length); } },
    emitNotice(_level: string, message: string) { notices.push(message); },
    subscribe(listener: (event: Event) => void) { listeners.add(listener); return () => { listeners.delete(listener); }; },
    agent: { addBeforeModelCall(gate: () => { stop: true; reason: string } | undefined) { gates.add(gate); return () => { gates.delete(gate); }; } },
    addDisposer(dispose: () => void) { disposers.push(dispose); },
  };
  const context = { agent: { id: "main", kind: "main" }, ui: { setStatus(key: string, text?: string) { if (text === undefined) statuses.delete(key); else statuses.set(key, text); } } };
  await prewalk({ pi: { AgentRegistry: { global: () => ({ get: () => ({ session }) }) } }, on: (name, handler) => { handlers.set(name, handler); } });
  const start = handlers.get("session_start")!({ type: "session_start" }, context);
  if (!selection) await start;
  return {
    session, calls, entries, notices, statuses, start,
    async tick() {
      for (const callback of intervals) callback();
      for (const callback of tasks) { tasks.delete(callback); callback(); }
      for (let index = 0; index < 20; ++index) await Promise.resolve();
    },
    releaseSelection() { selection?.resolve(); },
    gate() { for (const gate of gates) { const result = gate(); if (result) return result; } },
    emit,
    handoff() {
      expect(pending).toBeDefined();
      session.model = pending!.target; session.effort = pending!.thinkingLevel ?? "off";
      emit({ type: "model_changed" }); pending = undefined;
      emit({ type: "notice", source: "prewalk", level: "info", message: "Prewalk: switched to noli-fixture/implementation after first write call." });
    },
    busy(value: boolean) { session.isBusyForSnapshot = value; if (!value) { idleWaiter.resolve(); idleWaiter = Promise.withResolvers<void>(); } },
    run(value: boolean, wakeSources?: WakeSources) {
      session.isRunActive = value; session.wakeSources = wakeSources;
      if (!value) { runEndWaiter.resolve(); runEndWaiter = Promise.withResolvers<void>(); emit({ type: "agent_end" }); }
    },
    transition(value: boolean) { session.isSessionTransitioning = value; if (!value) { transitionWaiter.resolve(); transitionWaiter = Promise.withResolvers<void>(); } },
    async policy(change: Partial<typeof policy>) { policy = { ...policy, ...change }; await writeFile(join(directory, "prewalk.json"), JSON.stringify(policy)); },
    async newSession() { nativeId = "native-two"; entries.length = 0; pending = undefined; await handlers.get("session_switch")!({ type: "session_switch", reason: "new" }, context); },
    async dispose() {
      for (const dispose of disposers) dispose();
      Object.assign(globalThis, timers);
      if (previous.root === undefined) delete process.env.NOLI_OMP_SDK_ROOT; else process.env.NOLI_OMP_SDK_ROOT = previous.root;
      if (previous.bridge === undefined) delete process.env.NOLI_BRIDGE_DIR; else process.env.NOLI_BRIDGE_DIR = previous.bridge;
      await rm(directory, { recursive: true, force: true });
    },
  };
}

test("OMP19 session_start adopts only after a paused run actually ends", async () => {
  const f = await fixture({ paused: true });
  try {
    expect(f.calls).toEqual([]);
    expect(f.statuses.get("noli.prewalk-adopting")).toBe("native-one");
    expect(f.gate()?.stop).toBe(true);
    await f.tick();
    f.emit({ type: "agent_pause" });
    await f.tick();
    expect(f.calls).toEqual([]);
    // Even the last wake source disappearing is not the run-end boundary.
    f.run(true);
    await f.tick();
    expect(f.calls).toEqual([]);
    f.run(false);
    await f.tick();
    expect(f.session.model).toBe(planning);
    expect(f.session.getPrewalkState()?.target).toBe(implementation);
    expect(f.statuses.has("noli.prewalk-adopting")).toBe(false);
    expect(f.gate()).toBeUndefined();
  } finally { await f.dispose(); }
});

test("paused jobs, children and queued wakes defer policy replacement until terminal run end", async () => {
  const f = await fixture();
  try {
    const originalCalls = f.calls.slice();
    f.run(true, { jobs: ["job"], agents: ["child"], queued: true });
    await f.policy({ target: "noli-fixture/alternate", revision: "replacement" });
    await f.tick();
    f.emit({ type: "agent_pause" });
    await f.tick();
    expect(f.calls).toEqual(originalCalls);
    expect(f.session.getPrewalkState()?.target).toBe(implementation);
    f.run(true);
    await f.tick();
    expect(f.calls).toEqual(originalCalls);
    f.run(false);
    await f.tick();
    expect(f.session.model).toBe(alternate);
    expect(f.session.getPrewalkState()?.target).toBe(implementation);
    f.handoff();
    f.emit({ type: "agent_end" });
    await f.tick();
    expect(f.calls.filter(call => call.kind === "arm")).toHaveLength(2);
    expect(f.entries.at(-1)?.data).toMatchObject({ phase: "consumed", revision: "replacement" });
  } finally { await f.dispose(); }
});

test("fresh wake sources and admission guards are rechecked after a run-end wait", async () => {
  for (const guard of ["hasAdmittedSubmission", "isAborting", "queuedMessageCount", "wakeSources"] as const) {
    const f = await fixture({ paused: true });
    try {
      await f.tick();
      f.run(false);
      switch (guard) {
        case "hasAdmittedSubmission": f.session.hasAdmittedSubmission = true; break;
        case "isAborting": f.session.isAborting = true; break;
        case "queuedMessageCount": f.session.queuedMessageCount = 1; break;
        case "wakeSources": f.session.wakeSources = { jobs: [], agents: [], queued: true }; break;
      }
      await f.tick();
      expect(f.calls).toEqual([]);
      f.session.hasAdmittedSubmission = false;
      f.session.isAborting = false;
      f.session.queuedMessageCount = 0;
      f.session.wakeSources = undefined;
      await f.tick();
      expect(f.session.model).toBe(planning);
    } finally { await f.dispose(); }
  }
});

test("session_switch while a run is paused defers adoption and disposed waits cannot select", async () => {
  const f = await fixture();
  try {
    const originalCalls = f.calls.slice();
    f.run(true, { jobs: ["job"], agents: [], queued: false });
    await f.newSession();
    await f.tick();
    expect(f.calls).toEqual(originalCalls);
    expect(f.statuses.get("noli.prewalk-adopting")).toBe("native-two");
    f.run(false);
    await f.tick();
    expect(f.session.getPrewalkState()?.target).toBe(implementation);
    expect(f.gate()).toBeUndefined();
  } finally { await f.dispose(); }

  const cancelled = await fixture({ paused: true });
  await cancelled.tick();
  await cancelled.dispose();
  cancelled.run(false);
  for (let index = 0; index < 20; ++index) await Promise.resolve();
  expect(cancelled.calls).toEqual([]);
});


test("planning picker selects planning temporarily and native handoff retains main effort once", async () => {
  const f = await fixture({ target: "@plan" });
  try {
    expect(f.calls).toEqual([{ kind: "select", model: "alternate", thinking: "low", ephemeral: true }, { kind: "arm", model: "implementation", thinking: "high" }]);
    expect(f.session.model).toBe(alternate);
    expect(f.statuses.get("noli.prewalk-implementation")).toBe("noli-fixture/implementation");
    f.handoff(); f.emit({ type: "agent_end" });
    await f.tick();
    expect(f.session.model).toBe(implementation);
    expect(f.session.effort).toBe("high");
    expect(f.session.getPrewalkState()).toBeUndefined();
    expect(f.calls.filter(call => call.kind === "arm")).toHaveLength(1);
    expect(f.entries.at(-1)?.data).toMatchObject({ phase: "consumed", revision: "first" });
    expect(f.statuses.has("noli.prewalk-active")).toBe(false);
    expect(f.gate()).toBeUndefined();
  } finally { await f.dispose(); }
});

test("completed native handoff survives process resume without replanning or rearm", async () => {
  const entries: Entry[] = [];
  const original = await fixture({ entries });
  original.handoff(); await original.dispose();
  const resumed = await fixture({ entries });
  try { expect(resumed.session.model).toBe(implementation); expect(resumed.session.getPrewalkState()).toBeUndefined(); expect(resumed.calls.filter(call => call.kind !== "thinking")).toEqual([]); }
  finally { await resumed.dispose(); }
});

test("pending resume captures launch main rather than previous temporary planning", async () => {
  const entries: Entry[] = [];
  const original = await fixture({ entries }); await original.dispose();
  const resumed = await fixture({ entries });
  try { expect(resumed.session.model).toBe(planning); expect(resumed.session.getPrewalkState()).toEqual({ target: implementation, thinkingLevel: "high" }); }
  finally { await resumed.dispose(); }
});

test("busy planning selection waits for idle and retains implementation through target replacement", async () => {
  const f = await fixture();
  try {
    f.busy(true); await f.policy({ target: "noli-fixture/alternate", revision: "replacement" });
    await f.tick();
    expect(f.session.model).toBe(planning); expect(f.session.getPrewalkState()?.target).toBe(implementation);
    f.busy(false); await f.tick();
    expect(f.session.model).toBe(alternate);
    expect(f.session.getPrewalkState()?.target).toBe(implementation);
    f.handoff(); expect(f.session.model).toBe(implementation);
  } finally { await f.dispose(); }
});

test("busy implementation effort updates do not change planning or restart consumed handoff", async () => {
  const f = await fixture({ target: "@plan" });
  try {
    f.busy(true); await f.policy({ thinking: "xhigh" }); await f.tick();
    expect(f.session.effort).toBe("low"); expect(f.session.getPrewalkState()?.thinkingLevel).toBe("high");
    f.handoff(); f.busy(false); await f.tick();
    expect(f.session.effort).toBe("xhigh");
    expect(f.calls.filter(call => call.kind === "arm")).toHaveLength(1);
    expect(f.session.getPrewalkState()).toBeUndefined();
  } finally { await f.dispose(); }
});

test("Off restores uncommitted implementation at idle but never undoes completed handoff", async () => {
  const f = await fixture();
  try {
    await f.policy({ enabled: false, revision: "off" }); await f.tick();
    expect(f.session.getPrewalkState()).toBeUndefined(); expect(f.session.effort).toBe("high");
    await f.policy({ enabled: true, revision: "again" }); await f.tick();
    f.handoff(); await f.policy({ enabled: false, revision: "off-again" }); await f.tick();
    expect(f.session.model).toBe(implementation); expect(f.session.getPrewalkState()).toBeUndefined();
  } finally { await f.dispose(); }
});

test("asynchronous native selection closes primary admission until arm is complete", async () => {
  const f = await fixture({ delaySelection: true });
  try { await f.tick(); expect(f.gate()?.stop).toBe(true); f.releaseSelection(); await f.start; expect(f.gate()).toBeUndefined(); expect(f.session.getPrewalkState()?.target).toBe(implementation); }
  finally { await f.dispose(); }
});

test("unavailable planning fails closed; disabled policy and same model/effort no-op do not arm", async () => {
  for (const options of [{ target: "noli-fixture/missing" }, { enabled: false }, { target: "noli-fixture/implementation" }]) {
    const f = await fixture(options);
    try {
      expect(f.session.model).toBe(implementation); expect(f.session.getPrewalkState()).toBeUndefined();
      expect(!!f.gate()).toBe(options.target === "noli-fixture/missing");
    } finally { await f.dispose(); }
  }
});

test("missing managed policy blocks primary calls even when native prewalk is disabled; explicit Off survives adoption", async () => {
  const f = await fixture({ enabled: false, missingPolicy: true });
  try {
    expect(f.session.settings.enabled).toBe(false);
    expect(f.gate()?.stop).toBe(true);
    expect(f.session.model).toBe(implementation);
    expect(f.calls).toEqual([]);
    await f.policy({ enabled: false, revision: "explicit-off" });
    await f.tick();
    expect(f.gate()).toBeUndefined();
    await f.newSession();
    expect(f.gate()).toBeUndefined();
    expect(f.session.model).toBe(implementation);
    expect(f.session.getPrewalkState()).toBeUndefined();
    expect(f.calls).toEqual([]);
  } finally { await f.dispose(); }
});

test("adapter new_session after planning startup retains main implementation target", async () => {
  const f = await fixture({ target: "@plan" });
  try {
    await f.newSession();
    expect(f.session.model).toBe(alternate);
    expect(f.session.getPrewalkState()).toEqual({ target: implementation, thinkingLevel: "high" });
    f.handoff();
    expect(f.session.model).toBe(implementation);
    expect(f.session.effort).toBe("high");
  } finally { await f.dispose(); }
});

test("transition adoption retains main and publishes completion only after native safe idle", async () => {
  const f = await fixture({ target: "@plan" });
  try {
    f.transition(true);
    await f.newSession();
    expect(f.statuses.get("noli.prewalk-adopting")).toBe("native-two");
    await f.tick();
    expect(f.session.getPrewalkState()).toBeUndefined();
    f.transition(false);
    await f.tick();
    expect(f.session.getPrewalkState()).toEqual({ target: implementation, thinkingLevel: "high" });
    expect(f.statuses.has("noli.prewalk-adopting")).toBe(false);
    expect(f.gate()).toBeUndefined();
  } finally { await f.dispose(); }
});

test("Off after consumed handoff permits a new cycle with the same original planning policy", async () => {
  const f = await fixture();
  try {
    f.handoff();
    await f.policy({ enabled: false, revision: "off" }); await f.tick();
    expect(f.entries.at(-1)?.data).toMatchObject({ revision: "off", phase: "consumed" });
    await f.policy({ enabled: true, revision: "first" }); await f.tick();
    expect(f.session.model).toBe(planning);
    expect(f.session.getPrewalkState()).toEqual({ target: implementation, thinkingLevel: "high" });
    expect(f.calls.filter(call => call.kind === "arm")).toHaveLength(2);
  } finally { await f.dispose(); }
});
