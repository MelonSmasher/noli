import { expect, test } from "bun:test";
import { mkdtemp, mkdir, rename, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import contextControls from "../src/context-controls";

type Model = { provider: string; id: string; contextWindow: number };
type Context = { agent: { id: string; kind: string }; ui: { setStatus(key: string, text: string | undefined): void } };
const adoptionEvents = ["session_start", "session_switch", "session_branch", "session_tree", "before_agent_start", "tool_result"];

async function fixture(options: { policy?: unknown; policySource?: string; nativeEnabled?: boolean; nativeMethods?: string[]; nativeExtendedContext?: boolean; deferRefit?: boolean; kind?: string } = {}) {
  const directory = await mkdtemp(join(tmpdir(), "noli-context-controls-"));
  const root = join(directory, "sdk");
  const previous = { root: process.env.NOLI_OMP_SDK_ROOT, bridge: process.env.NOLI_BRIDGE_DIR };
  const core = join(root, "node_modules/@oh-my-pi/pi-agent-core");
  await mkdir(join(root, "src/session"), { recursive: true });
  await mkdir(core, { recursive: true });
  await writeFile(join(core, "package.json"), JSON.stringify({ name: "@oh-my-pi/pi-agent-core", exports: { "./compaction": "./compaction.ts" } }));
  await writeFile(join(core, "compaction.ts"), `export const resolveThresholdTokens = (window, settings) => Math.min(settings.thresholdTokens, window - settings.reserveTokens);`);
  await writeFile(join(root, "src/session/model-compaction-threshold.ts"), `
export const resolveModelCompactionSettings = (settings, model) => ({
  enabled: settings.enabled,
  thresholdTokens: settings.modelThresholds[model.provider + "/" + model.id] ?? settings.thresholdTokens,
  thresholdPercent: -1,
  reserveTokens: settings.reserveTokens,
});
`);
  await writeFile(join(root, "src/session/compaction-methods.ts"), `export const resolveCompactionMethodOrder = value => Array.isArray(value) ? value.filter(method => method === "soft") : [];`);
  await writeFile(join(root, "src/session/context-settings.ts"), `
export const cfgCompactionMethodOrder = { get: settings => settings.methodOrder };
export const cfgExtendedContext = {
  get: settings => settings.extendedContext,
  override(settings, enabled) {
    settings.extendedCalls.push(enabled);
    settings.extendedContext = enabled;
    ++settings.revision;
    queueMicrotask(() => { for (const listener of settings.extendedListeners) listener(); });
  },
  listen(settings, listener) {
    settings.extendedListeners.add(listener);
    return () => settings.extendedListeners.delete(listener);
  },
};
`);
  const policyPath = join(directory, "context-controls.json");
  const policy = async (value: unknown) => {
    if (value === undefined) { await rm(policyPath, { force: true }); return; }
    const temporary = join(directory, "context-controls.next");
    await writeFile(temporary, JSON.stringify(value));
    await rename(temporary, policyPath);
  };
  await policy("policy" in options ? options.policy : { auto_compaction: true, extended_context: false });
  process.env.NOLI_OMP_SDK_ROOT = root;
  process.env.NOLI_BRIDGE_DIR = directory;
  const handlers = new Map<string, (event: unknown, context: Context) => void>();
  const listeners = new Set<(event: { type: string }) => void>();
  const disposers: (() => void)[] = [];
  if (options.policySource !== undefined) await writeFile(policyPath, options.policySource);
  const calls: (boolean | undefined)[][] = [];
  const statuses = new Map<string, string>();
  const publications: { key: string; text: string | undefined }[] = [];
  const statusListeners = new Set<() => void>();
  const settings = { revision: 0, enabled: options.nativeEnabled ?? true, methodOrder: options.nativeMethods ?? ["soft"], thresholdTokens: 170000, reserveTokens: 17000,
    modelThresholds: { "noli-fixture/alternate": 120000 } as Record<string, number>,
    extendedContext: options.nativeExtendedContext ?? false, extendedCalls: [] as boolean[], extendedListeners: new Set<() => void>() };
  const session = {
    settings,
    model: { provider: "noli-fixture", id: "main", contextWindow: settings.extendedContext ? 200000 : 100000 } as Model | undefined,
    autoCompactionEnabled: (options.nativeEnabled ?? true) && settings.methodOrder.length > 0,
    setAutoCompactionEnabled(...args: [boolean, boolean?]) {
      calls.push(args);
      session.autoCompactionEnabled = args[0];
      settings.enabled = args[0];
      // Mirror the native convenience setter's method-order reset, not just its flag.
      if (args[0] && settings.methodOrder.length === 0) settings.methodOrder = ["soft"];
      ++settings.revision;
    },
    subscribe(listener: (event: { type: string }) => void) { listeners.add(listener); return () => { listeners.delete(listener); }; },
    addDisposer(dispose: () => void) { disposers.push(dispose); },
  };
  const pendingRefit = Promise.withResolvers<void>();
  const completeRefit = () => {
    if (session.model) session.model.contextWindow = settings.extendedContext ? 200000 : 100000;
  };
  const refit = () => {
    if (options.deferRefit) pendingRefit.resolve(); else queueMicrotask(completeRefit);
  };
  settings.extendedListeners.add(refit);
  const context: Context = { agent: { id: "main", kind: options.kind ?? "main" }, ui: { setStatus(key, text) {
    publications.push({ key, text });
    if (text === undefined) statuses.delete(key); else statuses.set(key, text);
    for (const listener of statusListeners) listener();
  } } };
  await contextControls({ pi: { AgentRegistry: { global: () => ({ get: () => ({ session }) }) } }, on: (name, handler) => { handlers.set(name, handler); } });
  const dispatch = (name: string) => handlers.get(name)!({}, context);
  dispatch("session_start");
  return {
    session, settings, calls, statuses, publications, listeners, disposers, dispatch, policy,
    pendingRefit: pendingRefit.promise, completeRefit,
    emit(type: string) { for (const listener of listeners) listener({ type }); },
    waitStatus(text: string) {
      const { promise, resolve } = Promise.withResolvers<void>();
      const listener = () => {
        if (statuses.get("noli.context-limit") !== text) return;
        statusListeners.delete(listener);
        resolve();
      };
      statusListeners.add(listener);
      listener();
      return promise;
    },
    async dispose() {
      for (const dispose of disposers) dispose();
      settings.extendedListeners.delete(refit);
      if (previous.root === undefined) delete process.env.NOLI_OMP_SDK_ROOT; else process.env.NOLI_OMP_SDK_ROOT = previous.root;
      if (previous.bridge === undefined) delete process.env.NOLI_BRIDGE_DIR; else process.env.NOLI_BRIDGE_DIR = previous.bridge;
      await rm(directory, { recursive: true, force: true });
    },
  };
}

test("both policies apply independent session-scoped native overrides", async () => {
  for (const auto_compaction of [true, false]) {
    for (const extended_context of [true, false]) {
      const f = await fixture({ policy: { auto_compaction, extended_context }, nativeEnabled: !auto_compaction, nativeExtendedContext: !extended_context });
      try {
        await f.waitStatus(auto_compaction ? (extended_context ? "170000" : "83000") : "none");
        // Directory watchers may coalesce or duplicate atomic-rename notifications.
        expect(f.calls[0]).toEqual([auto_compaction]);
        expect(f.calls.every(call => call.length === 1 && call[0] === auto_compaction)).toBe(true);
        expect(f.session.autoCompactionEnabled).toBe(auto_compaction);
        expect(f.settings.extendedCalls).toEqual([extended_context]);
        expect(f.settings.extendedContext).toBe(extended_context);
      } finally { await f.dispose(); }
    }
  }
});

test("atomic policy replacement immediately reapplies the native setting and moves the wand", async () => {
  const f = await fixture();
  try {
    await f.policy({ auto_compaction: false, extended_context: false });
    await f.waitStatus("none");
    expect(f.session.autoCompactionEnabled).toBe(false);
    expect(f.calls.at(-1)).toEqual([false]);
    await f.policy({ auto_compaction: true, extended_context: false });
    await f.waitStatus("83000");
    expect(f.session.autoCompactionEnabled).toBe(true);
    expect(f.calls.at(-1)).toEqual([true]);
    expect(f.publications.map(({ text }) => text)).toEqual(["83000", "none", "83000"]);
  } finally { await f.dispose(); }
});

test("native model changes publish native model-specific points and unknown windows publish none", async () => {
  const f = await fixture();
  try {
    f.session.model = { provider: "noli-fixture", id: "alternate", contextWindow: 200000 };
    f.emit("model_changed");
    expect(f.statuses.get("noli.context-limit")).toBe("120000");
    f.session.model.contextWindow = 0;
    f.emit("model_changed");
    expect(f.statuses.get("noli.context-limit")).toBe("none");
    f.session.model = undefined;
    f.emit("model_changed");
    expect(f.publications.map(({ text }) => text)).toEqual(["83000", "120000", "none"]);
  } finally { await f.dispose(); }
});

test("absent or invalid policy leaves native settings untouched", async () => {
  for (const policy of [undefined, null, [], {}, { auto_compaction: true }, { extended_context: true },
      { auto_compaction: "false", extended_context: true }, { auto_compaction: true, extended_context: 1 }]) {
    for (const nativeEnabled of [true, false]) {
      const f = await fixture({ policy, nativeEnabled, nativeExtendedContext: false });
      try {
        for (const event of adoptionEvents) f.dispatch(event);
        expect(f.calls).toEqual([]);
        expect(f.session.autoCompactionEnabled).toBe(nativeEnabled);
        expect(f.settings.extendedCalls).toEqual([]);
        expect(f.settings.extendedContext).toBe(false);
        expect(f.statuses.get("noli.context-limit")).toBe(nativeEnabled ? "83000" : "none");
      } finally { await f.dispose(); }
    }
  }
});

test("malformed policy JSON leaves native settings untouched", async () => {
  const f = await fixture({ policySource: "{broken", nativeEnabled: false });
  try {
    f.dispatch("before_agent_start");
    expect(f.calls).toEqual([]);
    expect(f.session.autoCompactionEnabled).toBe(false);
    expect(f.settings.extendedCalls).toEqual([]);
    expect(f.settings.extendedContext).toBe(false);
    expect(f.statuses.get("noli.context-limit")).toBe("none");
  } finally { await f.dispose(); }
});

test("policy removal does not undo the last native override", async () => {
  const f = await fixture({ policy: { auto_compaction: false, extended_context: false } });
  try {
    await f.policy(undefined);
    f.dispatch("before_agent_start");
    expect(f.calls).toEqual([[false]]);
    expect(f.session.autoCompactionEnabled).toBe(false);
    expect(f.statuses.get("noli.context-limit")).toBe("none");
  } finally { await f.dispose(); }
});

test("native disabled settings publish none even when the session flag is enabled", async () => {
  const f = await fixture({ policy: undefined });
  try {
    f.settings.enabled = false;
    f.emit("model_changed");
    expect(f.session.autoCompactionEnabled).toBe(true);
    expect(f.statuses.get("noli.context-limit")).toBe("none");
  } finally { await f.dispose(); }
});

test("session adoption deduplicates subscriptions and wand publications", async () => {
  const f = await fixture();
  try {
    for (const event of adoptionEvents) f.dispatch(event);
    f.emit("model_changed");
    expect(f.calls).toEqual([]);
    expect(f.settings.revision).toBe(0);
    expect(f.listeners.size).toBe(1);
    expect(f.settings.extendedCalls).toEqual([]);
    expect(f.disposers).toHaveLength(1);
    expect(f.publications).toEqual([{ key: "noli.context-limit", text: "83000" }]);
  } finally { await f.dispose(); }
});

test("unchanged policy preserves native opt-outs without repeated settings writes", async () => {
  const f = await fixture({ policy: { auto_compaction: false, extended_context: false }, nativeEnabled: false });
  try {
    for (const event of adoptionEvents) f.dispatch(event);
    expect(f.calls).toEqual([]);
    expect(f.settings.revision).toBe(0);
    expect(f.session.autoCompactionEnabled).toBe(false);
    expect(f.statuses.get("noli.context-limit")).toBe("none");
    // An actual native change is still reconciled at the next safe boundary.
    f.session.autoCompactionEnabled = true;
    f.settings.enabled = true;
    f.dispatch("before_agent_start");
    expect(f.calls).toEqual([[false]]);
    expect(f.session.autoCompactionEnabled).toBe(false);
    const revision = f.settings.revision;
    for (const event of adoptionEvents) f.dispatch(event);
    expect(f.settings.revision).toBe(revision);
  } finally { await f.dispose(); }
});

test("thread policy never repopulates an explicitly empty native compaction method order", async () => {
  const f = await fixture({ nativeMethods: [] });
  try {
    for (const enabled of [true, false, true]) {
      await f.policy({ auto_compaction: enabled, extended_context: false });
      for (const event of adoptionEvents) f.dispatch(event);
      expect(f.settings.methodOrder).toEqual([]);
      expect(f.calls).toEqual([]);
      expect(f.settings.revision).toBe(0);
      expect(f.session.autoCompactionEnabled).toBe(false);
      expect(f.statuses.get("noli.context-limit")).toBe("none");
    }
  } finally { await f.dispose(); }
});

test("native disposal and session shutdown clear the wand and unsubscribe once", async () => {
  for (const shutdown of [false, true]) {
    const f = await fixture();
    try {
      if (shutdown) f.dispatch("session_shutdown"); else f.disposers[0]();
      expect(f.statuses.has("noli.context-limit")).toBe(false);
      expect(f.settings.extendedListeners.size).toBe(1);
      expect(f.listeners.size).toBe(0);
      f.emit("model_changed");
      f.disposers[0]();
      expect(f.publications).toEqual([{ key: "noli.context-limit", text: "83000" }, { key: "noli.context-limit", text: undefined }]);
    } finally { await f.dispose(); }
  }
});

test("subagent sessions are not adopted", async () => {
  const f = await fixture({ kind: "subagent" });
  try {
    for (const event of adoptionEvents) f.dispatch(event);
    expect(f.calls).toEqual([]);
    expect(f.settings.extendedCalls).toEqual([]);
    expect(f.publications).toEqual([]);
    expect(f.listeners.size).toBe(0);
    expect(f.disposers).toHaveLength(0);
  } finally { await f.dispose(); }
});

test("unmanaged launches do not load native modules or register handlers", async () => {
  const previous = { root: process.env.NOLI_OMP_SDK_ROOT, bridge: process.env.NOLI_BRIDGE_DIR };
  try {
    for (const missing of ["NOLI_OMP_SDK_ROOT", "NOLI_BRIDGE_DIR"] as const) {
      process.env.NOLI_OMP_SDK_ROOT = "/not-a-managed-sdk";
      process.env.NOLI_BRIDGE_DIR = "/not-a-bridge";
      delete process.env[missing];
      const events: string[] = [];
      await contextControls({ pi: { AgentRegistry: { global: () => ({ get: () => undefined }) } }, on: name => { events.push(name); } });
      expect(events).toEqual([]);
    }
  } finally {
    if (previous.root === undefined) delete process.env.NOLI_OMP_SDK_ROOT; else process.env.NOLI_OMP_SDK_ROOT = previous.root;
    if (previous.bridge === undefined) delete process.env.NOLI_BRIDGE_DIR; else process.env.NOLI_BRIDGE_DIR = previous.bridge;
  }
});

test("unchanged Extended Context is not re-applied on repeated adoption", async () => {
  const f = await fixture({ policy: { auto_compaction: true, extended_context: true } });
  try {
    await f.waitStatus("170000");
    for (const event of adoptionEvents) f.dispatch(event);
    expect(f.settings.extendedCalls).toEqual([true]);
    expect(f.publications.at(-1)?.text).toBe("170000");
  } finally { await f.dispose(); }
});

test("asynchronous same-model window re-fits republish the wand without a model event", async () => {
  const f = await fixture({ deferRefit: true });
  try {
    await f.policy({ auto_compaction: true, extended_context: true });
    await f.pendingRefit;
    expect(f.statuses.get("noli.context-limit")).toBe("83000");
    f.completeRefit();
    await f.waitStatus("170000");
    expect(f.session.model?.contextWindow).toBe(200000);
    await f.policy({ auto_compaction: true, extended_context: false });
    f.dispatch("before_agent_start");
    f.completeRefit();
    await f.waitStatus("83000");
    expect(f.session.model?.contextWindow).toBe(100000);
    expect(f.settings.extendedCalls).toEqual([true, false]);
    expect(f.publications.map(({ text }) => text)).toEqual(["83000", "170000", "83000"]);
  } finally { await f.dispose(); }
});
