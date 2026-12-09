import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compileModule } from "svelte/compiler";
import type { ModelCatalog, ModelOption, ThreadSettings, UiCommand } from "@melonsmasher/noli-contracts";
import { AUTO_MODEL, allowedChatEffort, canonicalEffort, chatAutoModelAvailable, chatEffort, chatEfforts, chatModel, chatSettingsForCatalog, chatSettingsForModel, nativeEffort, newChatSettings } from "./chat-defaults";
import { MODEL_ROLES } from "./model-roles";

const main: ModelOption = {
  id: "openai/main", name: "Main model", provider: "openai", reasoning: true,
  thinking_levels: ["none", "low", "high"], context_window: 128000,
};
const small: ModelOption = {
  id: "anthropic/small", name: "Small model", provider: "anthropic", reasoning: true,
  thinking_levels: ["low"], context_window: 64000,
};
const catalog: ModelCatalog = {
  default_effort: "auto", models: [main, small], refreshing: false, fetched_ms: 1,
  roles: [
    { name: "default", model: main.id, selector: main.id },
    { name: "smol", model: small.id, selector: small.id, thinking: "low" },
  ],
};
const explicit = { model: true, thinking: true };

// These helpers are the same persistence and availability paths the composer uses.
test("a new chat retains the default role and follows its later model changes", () => {
  const settings = newChatSettings("native", catalog);
  expect(settings).toEqual({ approval: "agent_default", profile: "native", model: "@default", thinking: "auto", auto_compaction: null, extended_context: null });
  const changed = { ...catalog, roles: [{ name: "default", model: small.id, selector: small.id }] };
  expect(chatModel(changed, settings.model)).toBe(small);
  expect(newChatSettings("native", { ...catalog, default_effort: undefined } as unknown as ModelCatalog).thinking).toBe("auto");
});

test("enabled Auto Inference is the new-chat model default while disabled policy uses Main", () => {
  const enabled = { ...catalog, auto_model_enabled: true, default_effort: "high" };
  expect(newChatSettings("native", enabled)).toMatchObject({ model: AUTO_MODEL, thinking: "auto", approval: "agent_default" });
  expect(newChatSettings("native", { ...enabled, auto_model_enabled: false })).toMatchObject({ model: "@default", thinking: "high" });
  expect(newChatSettings("native", { ...enabled, models: [], roles: [] })).toMatchObject({ model: AUTO_MODEL, thinking: "auto" });
  const manual = { ...newChatSettings("native", enabled), model: "@smol", thinking: "low" };
  expect(chatSettingsForCatalog(manual, enabled, explicit, true)).toMatchObject({ model: "@smol", thinking: "low" });
  expect(chatSettingsForCatalog(newChatSettings("native", null), enabled, { model: false, thinking: false }, true)).toMatchObject({ model: AUTO_MODEL, thinking: "auto" });
  expect(chatSettingsForCatalog({ ...manual, model: "@default" }, enabled, { model: true, thinking: false }, true).model).toBe("@default");
});

for (const enabled of [false, true]) {
  for (const byDefault of [false, true]) {
    test(`Auto availability ${enabled} and new-thread default ${byDefault} are independent`, () => {
      const policy = { ...catalog, auto_model_enabled: enabled, auto_model_default_for_new_threads: byDefault,
        default_effort: "high", prewalk: { enabled: true, target: "@smol" } };
      const settings = newChatSettings("native", policy);
      expect(settings.model).toBe(enabled && byDefault ? AUTO_MODEL : "@default");
      expect(settings.thinking).toBe(enabled && byDefault ? "auto" : "high");
      if (enabled && byDefault) expect(settings.prewalk?.enabled).toBe(false);
      else expect(settings.prewalk?.enabled).toBeUndefined();
      const selected = chatSettingsForModel({ ...settings, prewalk: { enabled: true, target: "@smol" } }, policy, AUTO_MODEL);
      expect(selected.prewalk).toEqual({ enabled: false, target: "@smol" });
      expect(chatSettingsForModel(selected, policy, "@default").prewalk?.enabled).toBe(false);
    });
  }
}

test("a global High default is saved only when the resolved Main model allows it", () => {
  expect(newChatSettings("native", { ...catalog, default_effort: "high" }).thinking).toBe("high");
  expect(newChatSettings("native", { ...catalog, default_effort: "high", models: [{ ...main, thinking_levels: ["low"] }] }).thinking).toBe("auto");
  expect(newChatSettings("native", { ...catalog, default_effort: "high", models: [{ ...main, thinking_levels: [] }] }).thinking).toBe("auto");
});

test("unknown or unavailable Main leaves a selection prompt and only Auto", () => {
  expect(newChatSettings("native", null)).toMatchObject({ model: null, thinking: "auto" });
  expect(newChatSettings("native", { ...catalog, models: [], roles: [], default_effort: "high" })).toMatchObject({ model: null, thinking: "auto" });
  expect(newChatSettings("native", { ...catalog, roles: [{ name: "default", model: "missing/model", selector: "missing/model" }] })).toMatchObject({ model: null, thinking: "auto" });
  expect(newChatSettings("native", { ...catalog, models: [], roles: [], refreshing: true, fetched_ms: null, default_effort: "high" })).toMatchObject({ model: null, thinking: "auto" });
  expect(chatEfforts(null)).toEqual(["auto"]);
});

test("all effort choices are Auto plus allowed levels without reintroducing disabled saved levels", () => {
  const restricted = { ...main, thinking_levels: ["low"] };
  expect(chatEfforts(restricted)).toEqual(["auto", "low"]);
  expect(allowedChatEffort(restricted, "high")).toBe("auto");
  expect(chatEfforts({ ...main, thinking_levels: [] })).toEqual(["auto"]);
  expect(chatEfforts({ ...main, thinking_levels: ["auto", "high"] })).toEqual(["auto", "high"]);
});

test("native off and policy none share availability while native settings persist off", () => {
  expect(canonicalEffort("off")).toBe("none");
  expect(nativeEffort("none")).toBe("off");
  expect(allowedChatEffort(main, "off")).toBe("none");
  expect(newChatSettings("native", { ...catalog, default_effort: "none" }).thinking).toBe("off");
  expect(chatSettingsForModel({ approval: "agent_default", model: main.id, thinking: "off" }, catalog, small.id).thinking).toBe("auto");
  const plain = { ...main, reasoning: false, thinking_levels: [] };
  expect(allowedChatEffort(plain, "off")).toBe("none");
  expect(chatSettingsForCatalog({ approval: "agent_default", model: plain.id, thinking: "off" }, { ...catalog, models: [plain] }, explicit, false).thinking).toBe("off");
});

test("model and role switches retain supported efforts or persist Auto for the destination", () => {
  const settings: ThreadSettings = { approval: "agent_default", profile: "native", model: main.id, thinking: "high" };
  expect(chatSettingsForModel(settings, catalog, small.id)).toMatchObject({ model: small.id, thinking: "auto" });
  expect(chatSettingsForModel({ ...settings, thinking: "low" }, catalog, "@smol")).toMatchObject({ model: "@smol", thinking: "low" });
  expect(chatModel(catalog, "@smol")).toBe(small);
  expect(chatEffort({ ...catalog, default_effort: "high" }, small.id, null)).toBe("auto");
  expect(chatEffort({ ...catalog, default_effort: "high" }, main.id, null)).toBe("high");
});

test("host defaults differ while explicit valid choices and approval survive", () => {
  const destination = { ...catalog, default_effort: "high", roles: [{ name: "default", model: small.id, selector: small.id }, ...catalog.roles.filter(role => role.name !== "default")] };
  const settings = newChatSettings("native", catalog);
  expect(chatSettingsForCatalog(settings, destination, { model: false, thinking: false }, true)).toMatchObject({ model: "@default", thinking: "auto" });
  expect(chatSettingsForCatalog({ ...settings, model: "@smol", thinking: "low", approval: "never" }, destination, explicit, true)).toMatchObject({ model: "@smol", thinking: "low", approval: "never" });
  expect(chatSettingsForCatalog({ ...settings, thinking: "high" }, { ...catalog, models: [small] }, explicit, true)).toMatchObject({ model: null, thinking: "auto" });
  expect(chatSettingsForCatalog({ ...settings, thinking: "high" }, null, explicit, true)).toMatchObject({ model: "@default", thinking: "high" });
});

test("late catalog defaults never overwrite explicit valid selections", () => {
  const waiting = newChatSettings("native", null);
  const ready = { ...catalog, default_effort: "high" };
  expect(chatSettingsForCatalog(waiting, ready, { model: false, thinking: false }, true)).toMatchObject({ model: "@default", thinking: "high" });
  expect(chatSettingsForCatalog({ ...waiting, model: "@smol", thinking: "low" }, ready, explicit, true)).toMatchObject({ model: "@smol", thinking: "low" });
  expect(chatSettingsForCatalog({ ...waiting, model: main.id, thinking: "high" }, { ...ready, models: [], roles: [], refreshing: true, fetched_ms: null }, explicit, true)).toMatchObject({ model: main.id, thinking: "high" });
});

test("explicit Auto remains a policy selection through missing and replacement catalogs", () => {
  const selected = chatSettingsForModel({ approval: "never", profile: "native", model: main.id, thinking: "high" }, catalog, AUTO_MODEL);
  expect(selected).toMatchObject({ model: AUTO_MODEL, thinking: "auto", approval: "never" });
  expect(chatModel(catalog, selected.model)).toBeNull();
  for (const replacement of [null, catalog, { ...catalog, models: [], roles: [], refreshing: true, fetched_ms: null }, { ...catalog, models: [], roles: [], default_effort: "high" }]) {
    expect(chatSettingsForCatalog(selected, replacement, explicit, true)).toMatchObject({ model: AUTO_MODEL, thinking: "auto", approval: "never" });
  }
  expect(chatSettingsForModel(selected, catalog, "@smol")).toMatchObject({ model: "@smol", thinking: "auto" });
});

test("Auto model eligibility follows durable first-turn state, not a prewarmed session", () => {
  expect(chatAutoModelAvailable(null)).toBe(false);
  expect(chatAutoModelAvailable({ state: "draft" })).toBe(true);
  expect(chatAutoModelAvailable({ state: "active" })).toBe(false);
  expect(chatAutoModelAvailable({ state: "archived" })).toBe(false);
  expect(chatAutoModelAvailable({ state: "draft", presentation: { auto_model: { model: main.id, thinking: "low", reason: "selected", snapshot_id: null, policy_revision: 1, selected_ms: 1, benchmark_backed: false } } })).toBe(false);
});

/** Exercise the production store methods without process-wide IPC mocks. */
async function storeHarness() {
  const source = await readFile(new URL("./store.svelte.ts", import.meta.url), "utf8");
  const defaultsStart = source.indexOf("  #refreshChatDefaults(");
  const defaultsEnd = source.indexOf("  async #sendPendingChat(", defaultsStart);
  const settingsStart = source.indexOf("  setModel(");
  const settingsEnd = source.indexOf("  compact(", settingsStart);
  const registrationStart = source.indexOf("  #ensureMachineStreams(");
  const registrationEnd = source.indexOf("  #forgetMachine(", registrationStart);
  const streamStart = source.indexOf("  async #openStream(");
  const streamEnd = source.indexOf("  #applyShell(", streamStart);
  const applySettingsStart = source.indexOf("  #applySettings(");
  const applySettingsEnd = source.indexOf("  async readSettings(", applySettingsStart);
  const admissionStart = source.indexOf("  async #onOpen(");
  const admissionEnd = source.indexOf("  async send(", admissionStart);
  const sendStart = source.indexOf('    if (!open || open.view || open.snapshot.thread.state === "archived" || !this.isConnected(open.machineId)) return false;', admissionEnd);
  const sendEnd = source.indexOf("\n  interrupt(", sendStart);
  expect(defaultsStart).toBeGreaterThan(0);
  expect(defaultsEnd).toBeGreaterThan(defaultsStart);
  expect(settingsEnd).toBeGreaterThan(settingsStart);
  expect(registrationStart).toBeGreaterThan(0);
  expect(registrationEnd).toBeGreaterThan(registrationStart);
  expect(streamEnd).toBeGreaterThan(streamStart);
  expect(applySettingsEnd).toBeGreaterThan(applySettingsStart);
  const helpers = new URL("./chat-defaults.ts", import.meta.url).href;
  const router = new URL("./stream-router.ts", import.meta.url).href;
  const optimistic = new URL("./optimistic.ts", import.meta.url).href;
  const optimisticStart = source.indexOf("  #reconcileOptimistic(");
  const optimisticEnd = source.indexOf("  /**", optimisticStart);
  const code = `
    import { AUTO_MODEL, chatAutoModelAvailable, chatEffort, chatSettingsForCatalog, chatSettingsForModel, nativeEffort, newChatSettings } from ${JSON.stringify(helpers)};
    import { StreamRouter } from ${JSON.stringify(router)};
    import { beginSend, pendingItem, reconcileSends, canRestoreDraft, projectSettings, reconcileSettings, revertOperation, reconcileAnswers, reconcileMessageQueue } from ${JSON.stringify(optimistic)};
    let commands = [], modelGate = null, effortGate = null, settingsGate = null, settingsFailure = null;
    let streamRouter, opened = [], nextStream = 1, publication = 0;
    const toasts = { push() {} };
    const isSnoozed = () => false;
    const prepareThreadReferences = async text => ({ text, capturedOnly: [] });
    const formatContextDelivery = text => text;
    const observeTimelineOrder = () => {};
    async function clientCall(machine, command) {
      commands.push({ machine, ...command });
      if (command.command === "session.set_model" && modelGate) await modelGate;
      if (command.command === "session.set_thinking" && effortGate) await effortGate;
      return { result: command.command === "turns.send" ? { turn_id: command.turn_id } : null };
    }
    class Harness {
      #selectionRevision = 0;
      #sessionSettingsChanges = new Map();
      #pendingSends = [];
      #queueAdmissions = new Map();
      #sendAcknowledgements = new Map();
      #cancellingSends = {};
      #upsertItem() {}
      #settingOverrides = {};
      #messageQueueOverrides = {};
      #answeredInputs = {};
      draft = { text: "", images: [], textVersion: 0, imagesVersion: 0, loading: false };
      get composerKey() { return this.pendingChat?.key ?? (this.open ? this.open.key + "#" + (this.open.snapshot.thread.binding_id ?? "") : ""); }
      get composerSettings() { return this.pendingChat?.settings ?? (this.open ? projectSettings(this.open.snapshot.thread.settings, this.#settingOverrides[this.open.key] ?? []) : null); }
      composerDraft() { return this.draft; }
      setComposerText(draft, text) { draft.text = text; draft.textVersion++; }
      setComposerImages(draft, images) { draft.images = images; draft.imagesVersion++; }
      #chatDefaults = new WeakMap();
      #machineStreams = new Map();
      #threadStreams = null;
      #seenForgeUpgrades = new Set();
      servers = {
        local: { projects: {}, threads: {}, generation: 1, info: null, synced: false, infoReady: false, settingsReady: false, loadingError: null },
        remote: { projects: {}, threads: {}, generation: 1, info: null, synced: false, infoReady: false, settingsReady: false, loadingError: null },
      };
      settings = { local: { omp: { default_profile: "local-profile", model_thinking: { "openai/main": "high" } } }, remote: { omp: { default_profile: "remote-profile" } } };
      connected = { local: true, remote: true };
      pendingChat = null;
      #open = null;
      get open() { return this.#open; }
      set open(value) {
        if (value) { value.snapshot.items ??= []; value.snapshot.live.queue ??= { steering: [], follow_up: [] }; }
        this.#open = value;
      }
      opening = null;
      closing = false;
      inboxesReady = true;
      inbox = [];
      view = "inbox";
      errors = [];
      isConnected(machine) { return this.connected[machine] ?? false; }
      project(machine, id) { return this.servers[machine]?.projects[id]; }
      async readSettings(machine) {
        if (settingsGate) await settingsGate;
        if (settingsFailure) throw settingsFailure;
        return this.settings[machine];
      }
      closeThread() { this.#selectionRevision++; this.pendingChat = null; this.open = null; }
      focusComposer() {}
      #fail(error) { this.errors.push(error); }
      machineLabel(machine) { return machine; }
      #applyShell() {}
      #captureShell() {}
      ${source.slice(optimisticStart, optimisticEnd)}
      ${source.slice(admissionStart, admissionEnd)}
      ${source.slice(registrationStart, registrationEnd)}
      ${source.slice(streamStart, streamEnd)}
      ${source.slice(applySettingsStart, applySettingsEnd)}
      ${source.slice(defaultsStart, defaultsEnd)}
      ${source.slice(settingsStart, settingsEnd)}
      async send(text, delivery = "prompt", images = []) {
        const open = this.open;
        ${source.slice(sendStart, sendEnd)}
      receive(machine, catalog) {
        const profile = this.settings[machine].omp.default_profile;
        const stream = opened.findLast(value => value.machine === machine && value.request.stream === "server");
        if (!stream) throw new Error("No production server stream was initialized for " + machine);
        return streamRouter.route({ machine_id: machine, stream_id: stream.id, event: { kind: "items", items: [{ stream: "server", item: {
          server_id: "catalog-server-" + machine, source_revision: "catalog-source-" + ++publication, publication: "full",
          model_catalogs: catalog ? { [profile]: catalog } : {}, forges: [], forge_approval_inputs: [], forge_approval_revision: 0,
          agent_protocol_version: 1, agents: [], arch: "arm64", checked_ms: 1, database: { head: 0, schema_version: 1 },
          home: "/isolated", hostname: machine, omp_setup: { state: "ready" }, os: "macos", server_version: "fixture",
          started_ms: 1, terminal_editors: [], ui_api_version: 1, wire_version: 1,
        } }] } });
      }
      async initialize() {
        for (const machine of Object.keys(this.servers)) this.#ensureMachineStreams(machine);
        await Promise.all(Object.keys(this.servers).map(machine => this.receive(machine, null)));
      }
    }
    export async function create() {
      commands = []; modelGate = null; effortGate = null; settingsGate = null; settingsFailure = null;
      opened = []; nextStream = 1; publication = 0;
      streamRouter = new StreamRouter(async (machine, request) => {
        const id = nextStream++;
        opened.push({ machine, request, id });
        return id;
      }, async () => null);
      const store = new Harness();
      await store.initialize();
      return {
        store, commands,
        modelGate(gate) { modelGate = gate; },
        effortGate(gate) { effortGate = gate; },
        settingsGate(gate) { settingsGate = gate; },
        failSettings(error) { settingsFailure = error; },
      };
    }
  `;
  const javascript = new Bun.Transpiler({ loader: "ts" }).transformSync(code);
  return (await import(`data:text/javascript;base64,${Buffer.from(javascript).toString("base64")}`)).create();
}

test("beginChat reads the latest catalog after settings and persists Main/global default, ignoring model_thinking", async () => {
  const harness = await storeHarness();
  const gate = Promise.withResolvers<void>();
  harness.settingsGate(gate.promise);
  const beginning = harness.store.beginChat("local");
  harness.store.receive("local", { ...catalog, default_effort: "low" });
  gate.resolve();
  expect(await beginning).toBe(true);
  expect(harness.store.pendingChat.settings).toMatchObject({ model: "@default", thinking: "low", profile: "local-profile" });
});

test("late ServerInfo updates the actual draft settings and preserves explicit model and Auto", async () => {
  const harness = await storeHarness();
  await harness.store.beginChat("local");
  expect(harness.store.pendingChat.settings).toMatchObject({ model: null, thinking: "auto" });
  harness.store.receive("local", { ...catalog, default_effort: "high" });
  expect(harness.store.pendingChat.settings).toMatchObject({ model: "@default", thinking: "high" });
  await harness.store.setModel("@smol");
  expect(harness.store.pendingChat.settings).toMatchObject({ model: "@smol", thinking: "auto" });
  harness.store.receive("local", { ...catalog, default_effort: "low" });
  expect(harness.store.pendingChat.settings).toMatchObject({ model: "@smol", thinking: "auto" });

  const explicitBeforeCatalog = await storeHarness();
  await explicitBeforeCatalog.store.beginChat("local");
  await explicitBeforeCatalog.store.setModel(main.id);
  await explicitBeforeCatalog.store.setThinking("auto");
  explicitBeforeCatalog.store.receive("local", { ...catalog, default_effort: "high" });
  expect(explicitBeforeCatalog.store.pendingChat.settings).toMatchObject({ model: main.id, thinking: "auto" });
});

test("policy refresh persists Auto in the draft when a saved concrete effort becomes disabled", async () => {
  const harness = await storeHarness();
  harness.store.receive("local", { ...catalog, default_effort: "high" });
  await harness.store.beginChat("local");
  harness.store.receive("local", { ...catalog, default_effort: "high", models: [{ ...main, thinking_levels: ["low"] }, small] });
  expect(harness.store.pendingChat.settings.thinking).toBe("auto");
  await harness.store.setThinking("high");
  expect(harness.store.pendingChat.settings.thinking).toBe("auto");
});

test("host switching keeps valid choices, normalizes invalid effort, and follows untouched destination defaults", async () => {
  const harness = await storeHarness();
  harness.store.receive("local", { ...catalog, default_effort: "high" });
  harness.store.receive("remote", { ...catalog, default_effort: "low", models: [{ ...main, thinking_levels: ["none", "low"] }, small], roles: [{ name: "default", model: small.id, selector: small.id }, catalog.roles[1]] });
  await harness.store.beginChat("local");
  expect(await harness.store.setChatMachine("remote")).toBe(true);
  expect(harness.store.pendingChat.settings).toMatchObject({ model: "@default", thinking: "low", profile: "remote-profile" });
  await harness.store.setChatMachine("local");
  await harness.store.setModel(main.id);
  await harness.store.setThinking("high");
  await harness.store.setApproval("never");
  const chat = harness.store.pendingChat;
  const identity = chat.key;
  await harness.store.setChatMachine("remote");
  expect(harness.store.pendingChat).toBe(chat);
  expect(chat.key).toBe(identity);
  expect(chat.settings).toMatchObject({ model: main.id, thinking: "auto", approval: "never", profile: "remote-profile" });
  await harness.store.setThinking("low");
  await harness.store.setChatMachine("local");
  expect(chat.settings).toMatchObject({ model: main.id, thinking: "low", approval: "never" });
});

test("new chat approval stays inherited across catalogs and hosts until explicitly selected", async () => {
  const harness = await storeHarness();
  harness.store.receive("local", catalog);
  harness.store.receive("remote", catalog);
  await harness.store.beginChat("local");
  expect(harness.store.pendingChat.settings.approval).toBe("agent_default");
  harness.store.receive("local", { ...catalog, fetched_ms: 2 });
  await harness.store.setChatMachine("remote");
  expect(harness.store.pendingChat.settings.approval).toBe("agent_default");
  expect(await harness.store.setApproval("always_ask")).toBe(true);
  harness.store.receive("remote", { ...catalog, fetched_ms: 3 });
  await harness.store.setChatMachine("local");
  expect(harness.store.pendingChat.settings.approval).toBe("always_ask");
  expect(harness.commands).toEqual([]);
});

test("late Auto defaults select Auto until a manual toggle choice is saved", async () => {
  const harness = await storeHarness();
  await harness.store.beginChat("local");
  harness.store.receive("local", { ...catalog, auto_model_enabled: true });
  expect(harness.store.pendingChat.settings).toMatchObject({ model: AUTO_MODEL, thinking: "auto" });
  expect(await harness.store.setModel("@default")).toBe(true);
  harness.store.receive("local", { ...catalog, auto_model_enabled: true, fetched_ms: 2 });
  expect(harness.store.pendingChat.settings.model).toBe("@default");
  expect(await harness.store.setModel(AUTO_MODEL)).toBe(true);
  harness.store.receive("local", { ...catalog, auto_model_enabled: true, fetched_ms: 3 });
  expect(harness.store.pendingChat.settings).toMatchObject({ model: AUTO_MODEL, thinking: "auto" });
});

test("late Auto default disables inherited Prewalk for the pending thread", async () => {
  const harness = await storeHarness();
  await harness.store.beginChat("local");
  harness.store.receive("local", { ...catalog, auto_model_enabled: true, auto_model_default_for_new_threads: true,
    prewalk: { enabled: true, target: "@smol" } });
  expect(harness.store.pendingChat.settings).toMatchObject({ model: AUTO_MODEL, prewalk: { enabled: false } });
  expect(await harness.store.setModel("@default")).toBe(true);
  harness.store.receive("local", { ...catalog, prewalk: { enabled: true, target: "@smol" }, fetched_ms: 2 });
  expect(harness.store.pendingChat.settings).toMatchObject({ model: "@default", prewalk: { enabled: false } });
});

test("an explicit pending Auto model survives catalog arrival, removal, refresh and machine switching", async () => {
  const harness = await storeHarness();
  await harness.store.beginChat("local");
  expect(await harness.store.setModel(AUTO_MODEL)).toBe(true);
  await harness.store.setThinking("high");
  expect(harness.store.pendingChat.settings).toMatchObject({ model: AUTO_MODEL, thinking: "auto" });
  const chat = harness.store.pendingChat;
  harness.store.receive("local", { ...catalog, default_effort: "high" });
  harness.store.receive("local", { ...catalog, models: [], roles: [], refreshing: true, fetched_ms: null });
  harness.store.receive("local", { ...catalog, models: [], roles: [], refreshing: false });
  expect(chat.settings.model).toBe(AUTO_MODEL);
  expect(await harness.store.setChatMachine("remote")).toBe(true);
  harness.store.receive("remote", { ...catalog, default_effort: "high" });
  expect(harness.store.pendingChat).toBe(chat);
  expect(chat.settings).toMatchObject({ model: AUTO_MODEL, thinking: "auto", profile: "remote-profile" });
  expect(harness.commands).toEqual([]);
  expect(await harness.store.setModel("@smol")).toBe(true);
  harness.store.receive("remote", catalog);
  expect(chat.settings).toMatchObject({ model: "@smol", thinking: "auto" });
});

test("offline or failed host changes preserve the selected settings and issue no mutation", async () => {
  const harness = await storeHarness();
  harness.store.receive("local", catalog);
  await harness.store.beginChat("local");
  const settings = { ...harness.store.pendingChat.settings };
  harness.store.connected.remote = false;
  expect(await harness.store.setChatMachine("remote")).toBe(false);
  harness.store.connected.local = false;
  expect(await harness.store.setModel(small.id)).toBe(false);
  expect(await harness.store.setThinking("high")).toBe(false);
  expect(harness.store.pendingChat.settings).toEqual(settings);
  expect(harness.commands).toEqual([]);
  harness.store.connected.local = true;
  harness.store.connected.remote = true;
  harness.failSettings(new Error("settings unavailable"));
  expect(await harness.store.setChatMachine("remote")).toBe(false);
  expect(harness.store.pendingChat.machineId).toBe("local");
  expect(harness.store.pendingChat.settings).toEqual(settings);
});

test("model and effort commands serialize with atomic model fallback and canonical no-thinking submission", async () => {
  const harness = await storeHarness();
  harness.store.receive("local", catalog);
  harness.store.open = { key: "local/thread", id: "thread", machineId: "local", view: null, notices: [], snapshot: { thread: { revision: 1, state: "active", settings: { approval: "agent_default", profile: "local-profile", model: main.id, thinking: "high" } }, live: { process: "live" } } };
  const gate = Promise.withResolvers<void>();
  harness.modelGate(gate.promise);
  const model = harness.store.setModel(small.id);
  const effort = harness.store.setThinking("high");
  expect(harness.commands.map((command: UiCommand) => command.command)).toEqual(["session.set_model"]);
  gate.resolve();
  expect(await model).toBe(true);
  expect(await effort).toBe(true);
  expect(harness.commands).toMatchObject([{ command: "session.set_model", model: small.id }, { command: "session.set_thinking", level: "auto" }]);
  expect(harness.store.composerSettings).toMatchObject({ model: small.id, thinking: "auto" });
  harness.modelGate(null);
  await harness.store.setModel(main.id);
  await harness.store.setThinking("none");
  expect(harness.commands.at(-1)).toMatchObject({ command: "session.set_thinking", level: "off" });
  expect(harness.store.composerSettings.thinking).toBe("off");
});
test("a message preserves call ordering without waiting for model and effort acknowledgements", async () => {
  const harness = await storeHarness();
  harness.store.receive("local", catalog);
  harness.store.open = { key: "local/thread", id: "thread", machineId: "local", view: null, notices: [], snapshot: { thread: { revision: 1, state: "active", settings: { approval: "agent_default", profile: "local-profile", model: main.id, thinking: "high" } }, live: { process: "live" } } };
  const modelGate = Promise.withResolvers<void>();
  const effortGate = Promise.withResolvers<void>();
  harness.modelGate(modelGate.promise);
  harness.effortGate(effortGate.promise);
  const model = harness.store.setModel(small.id);
  const sent = harness.store.send("next prompt");
  const effort = harness.store.setThinking("low");
  modelGate.resolve();
  await model;
  await Promise.resolve();
  expect(harness.commands.map((command: UiCommand) => command.command)).toEqual(["session.set_model", "session.set_thinking", "turns.send"]);
  effortGate.resolve();
  expect(await effort).toBe(true);
  expect(await sent).toBe(true);
  expect(harness.commands.map((command: UiCommand) => command.command)).toEqual(["session.set_model", "session.set_thinking", "turns.send"]);
});

test("an effort queued behind a model change never reaches a superseded thread", async () => {
  const harness = await storeHarness();
  harness.store.receive("local", catalog);
  harness.store.open = { key: "local/thread", id: "thread", machineId: "local", view: null, notices: [], snapshot: { thread: { revision: 1, state: "active", settings: { approval: "agent_default", profile: "local-profile", model: main.id, thinking: "high" } }, live: { process: "live" } } };
  const gate = Promise.withResolvers<void>();
  harness.modelGate(gate.promise);
  const model = harness.store.setModel(small.id);
  const effort = harness.store.setThinking("low");
  const sent = harness.store.send("not for another thread");
  harness.store.open = null;
  gate.resolve();
  expect(await model).toBe(true);
  expect(await effort).toBe(false);
  expect(await sent).toBe(false);
  expect(harness.commands.map((command: UiCommand) => command.command)).toEqual(["session.set_model"]);
});

test("resumed null-model threads validate effort against the live model and reject offline changes", async () => {
  const harness = await storeHarness();
  harness.store.receive("local", catalog);
  harness.store.open = { key: "local/thread", id: "thread", machineId: "local", view: null, notices: [], snapshot: { thread: { revision: 1, state: "active", settings: { approval: "agent_default", profile: "local-profile", model: null, thinking: null } }, live: { process: "live", session: { model: { id: small.id } } } } };
  await harness.store.setThinking("high");
  expect(harness.commands.at(-1)).toMatchObject({ command: "session.set_thinking", level: "auto" });
  harness.store.connected.local = false;
  expect(await harness.store.setModel(main.id)).toBe(false);
  expect(await harness.store.setThinking("low")).toBe(false);
  expect(harness.commands).toHaveLength(1);
});

test("null-model thread effort uses retained Prewalk implementation rather than live planning", async () => {
  const harness = await storeHarness();
  harness.store.receive("local", catalog);
  harness.store.open = { key: "local/thread", id: "thread", machineId: "local", view: null, notices: [], snapshot: {
    thread: { revision: 1, state: "active", settings: { approval: "agent_default", profile: "local-profile", model: null, thinking: "high" } },
    live: { process: "live", session: { model: { id: small.id } }, statuses: [{ key: "noli.prewalk-implementation", text: main.id }] },
  } };
  expect(await harness.store.setThinking("high")).toBe(true);
  expect(harness.commands.at(-1)).toMatchObject({ command: "session.set_thinking", level: "high" });
});

test("started threads reject Auto without an RPC while manual changes retain original decision", async () => {
  const harness = await storeHarness();
  harness.store.receive("local", catalog);
  const decision = { model: main.id, thinking: "high", reason: "original choice", snapshot_id: "snapshot", policy_revision: 3, selected_ms: 1, benchmark_backed: true };
  harness.store.open = { key: "local/thread", id: "thread", machineId: "local", view: null, notices: [], snapshot: { thread: { revision: 1, state: "active", presentation: { auto_model: decision }, settings: { approval: "agent_default", profile: "local-profile", model: main.id, thinking: "high" } }, live: { process: "live" } } };
  expect(await harness.store.setModel(AUTO_MODEL)).toBe(false);
  expect(harness.commands).toEqual([]);
  expect(await harness.store.setModel(small.id)).toBe(true);
  expect(harness.store.open.snapshot.thread.presentation.auto_model).toBe(decision);
  expect(harness.store.composerSettings.model).toBe(small.id);
});

test("an Auto change queued before a first turn is dropped if the thread starts meanwhile", async () => {
  const harness = await storeHarness();
  harness.store.receive("local", catalog);
  harness.store.open = { key: "local/thread", id: "thread", machineId: "local", view: null, notices: [], snapshot: { thread: { revision: 1, state: "draft", settings: { approval: "agent_default", profile: "local-profile", model: main.id, thinking: "high" } }, live: { process: "not_running" } } };
  const gate = Promise.withResolvers<void>();
  harness.modelGate(gate.promise);
  const manual = harness.store.setModel(small.id);
  const auto = harness.store.setModel(AUTO_MODEL);
  harness.store.open.snapshot.thread.state = "active";
  gate.resolve();
  expect(await manual).toBe(true);
  expect(await auto).toBe(false);
  expect(harness.commands).toMatchObject([{ command: "session.set_model", model: small.id }]);
  expect(harness.commands).toHaveLength(1);
  harness.modelGate(null);
  expect(await harness.store.send("first turn already started; continue manually")).toBe(true);
  expect(harness.commands.at(-1)).toMatchObject({ command: "turns.send" });
});

test("a prewarmed draft can save Auto and its effort without resolving a concrete model", async () => {
  const harness = await storeHarness();
  harness.store.receive("local", catalog);
  harness.store.open = { key: "local/thread", id: "thread", machineId: "local", view: null, notices: [], snapshot: { thread: { revision: 1, state: "draft", binding_id: "warmed", settings: { approval: "agent_default", profile: "local-profile", model: main.id, thinking: "high" } }, live: { process: "live", session: { model: { id: main.id } } } } };
  expect(await harness.store.setModel(AUTO_MODEL)).toBe(true);
  expect(harness.store.composerSettings).toMatchObject({ model: AUTO_MODEL, thinking: "auto" });
  expect(await harness.store.setThinking("high")).toBe(true);
  expect(harness.commands).toMatchObject([{ command: "session.set_model", model: AUTO_MODEL }, { command: "session.set_thinking", level: "auto" }]);
});


/** Compile the actual picker derivations so assertions exercise the visible consumer. */
async function controlsHarness(seed: object) {
  const source = await readFile(new URL("./components/SessionControls.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  const thread = $derived(");
  const end = source.indexOf("  function closePicker(", start);
  const chooseStart = source.indexOf("  async function toggleAutoModel(", end);
  const chooseEnd = source.indexOf("  function dismissApproval(", chooseStart);
  expect(end).toBeGreaterThan(start);
  const helpers = new URL("./chat-defaults.ts", import.meta.url).href;
  const roles = new URL("./model-roles.ts", import.meta.url).href;
  const composer = import.meta.resolve("@melonsmasher/noli-presentation/composer");
  const brand = import.meta.resolve("@melonsmasher/noli-presentation/brand");
  const nativeSettings = new URL("./native-settings.ts", import.meta.url).href;
  const labels = new URL("./labels.ts", import.meta.url).href;
  const code = `
    import { AUTO_MODEL, AUTO_EFFORT as AUTO, allowedChatEffort, canonicalEffort, chatAutoModelAvailable, chatEfforts, chatModel } from ${JSON.stringify(helpers)};
    import { MODEL_ROLES } from ${JSON.stringify(roles)};
    import { fuzzyFilter } from ${JSON.stringify(composer)};
    import { markFor, modelIdentity } from ${JSON.stringify(brand)};
    import { nativeApprovalMode, resolveApprovalMode } from ${JSON.stringify(nativeSettings)};
    import { APPROVAL_DESCRIPTION, APPROVAL_LABEL, APPROVAL_MODES } from ${JSON.stringify(labels)};
    export function mount(seed) {
      let api;
      const dispose = $effect.root(() => {
        const store = $state(seed);
        store.settingPending = () => false;
        const compactNumber = number => String(number);
        const gatewayFor = () => ({ get policy() { return store.gatewayPolicy; }, watch() { return () => {}; } });
        const nativeLoads = [];
        class NativeSettingsController {
          get snapshot() { return store.nativeSettings; }
          get loading() { return store.nativeLoading ?? false; }
          get error() { return store.nativeError ?? ""; }
          load(machine, profile) { nativeLoads.push({ machine, profile }); }
        }
        const prefs = {
          sort: "custom",
          visible(profile, models) { return models; },
          sorted(profile, models) { return models; },
        };
        ${source.slice(start, end).replace("$props.id()", JSON.stringify("test-context"))}
        function closePicker() { openPicker = null; query = ""; }
        ${source.slice(chooseStart, chooseEnd)}
        api = {
          snapshot() { return { pickers, currentIdentity, currentThinking, selectedThinkingIcon, configuredModelId, canAutoModel, prewalkRoleOptions, prewalkChoiceLabel, prewalkEnabled, effectiveAutoCompaction, autoCompactionChoice, effectiveExtendedContext, extendedContextChoice, autoCompactionLabel, extendedContextLabel, prewalkEnabledChoice, autoPrewalkDisabled, contextModelLabel, currentApproval, savedApproval: store.composerSettings.approval, nativeLoads }; },
          pane(value) { pane = value; },
          search(value) { query = value; },
          thinking(value) { store.composerSettings.thinking = value; },
          model(value) { store.composerSettings.model = value; },
          contextOverrides(autoCompaction, prewalk) { store.composerSettings.auto_compaction = autoCompaction; store.composerSettings.prewalk = prewalk; },
          extendedContext(value) { store.composerSettings.extended_context = value; },
          toggleAutoModel,
          approval(value) { store.composerSettings.approval = value; },
          approvalDefault(value) { store.nativeSettings = value === undefined ? null : { settings: [{ key: "tools.approvalMode", value }] }; },
          chooseApproval(value) { choose("approval", value); },
          approvalFailure(loading, error) { store.nativeSettings = null; store.nativeLoading = loading; store.nativeError = error; },
          offline(value) { store.connected = !value; },
          catalog(value) { store.servers.local.info.model_catalogs.native = value; },
          policy(value, extendedContext = false) { store.gatewayPolicy = value === null ? null : { policy: { auto_compaction: value, extended_context: extendedContext }, fleet_policy: { auto_compaction: !value, extended_context: !extendedContext } }; },
          thread(value) { store.openSummary = value; },
          live(value) { store.live = value; },
        };
      });
      return { api: () => api, dispose };
    }
  `;
  const javascript = new Bun.Transpiler({ loader: "ts" }).transformSync(code);
  const compiled = compileModule(javascript, { filename: "effort-controls.svelte.js", generate: "client", dev: false }).js.code;
  const internal = new URL("../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const { flush } = await import(internal);
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const mounted = module.mount(seed);
  flush();
  return { api: mounted.api(), dispose: mounted.dispose, flush };
}

function controlsSeed(catalog: ModelCatalog, thinking: string | null = null, live = false) {
  return {
    pendingChat: live ? null : { sending: false },
    open: live ? { view: null } : null,
    openSummary: live ? { state: "active" } : null,
    composerSettings: { approval: "agent_default", profile: "native", model: main.id, thinking, auto_compaction: null, extended_context: null } as ThreadSettings,
    composerMachineId: "local", openReadOnly: false, connected: true,
    live: live ? { process: "live", session: { model: { id: main.id, name: main.name }, thinking: "high" }, running_tools: [], subagents: [] } : null,
    settings: { local: { omp: { default_profile: "native", model_thinking: { [main.id]: "high" } } } },
    servers: { local: { info: { model_catalogs: { native: catalog } } } },
    gatewayPolicy: null as { policy: { auto_compaction: boolean; extended_context: boolean }; fleet_policy: { auto_compaction: boolean; extended_context: boolean } } | null,
    nativeSettings: { settings: [{ key: "tools.approvalMode", value: "yolo" }] },
    nativeLoading: false, nativeError: "",
    watchSettings() { return () => {}; },
    isConnected() { return this.connected; },
    can() { return true; },
    setApproval(approval: ThreadSettings["approval"]) { this.composerSettings.approval = approval; },
    setModel(model: string) {
      this.composerSettings = chatSettingsForModel(this.composerSettings, this.servers.local.info.model_catalogs.native, model);
      return Promise.resolve(true);
    },
  };
}

for (const [native, value, display] of [["yolo", "never", "Yolo"], ["write", "writes_only", "Write"], ["always-ask", "always_ask", "Always ask"]] as const) {
  test(`composer resolves inherited ${display} to a concrete display and selected row`, async () => {
    const seed = controlsSeed(catalog);
    seed.nativeSettings.settings[0]!.value = native;
    const mounted = await controlsHarness(seed);
    try {
      const state = mounted.api.snapshot();
      expect(state.pickers[2]).toMatchObject({ value, display });
      expect(state.pickers[2].options.map((option: { value: string }) => option.value)).toEqual(["always_ask", "writes_only", "never"]);
      expect(state.pickers[2].options.filter((option: { value: string }) => option.value === state.pickers[2].value)).toHaveLength(1);
      expect(state.pickers[2].options.every((option: { detail: string }) => option.detail.length > 0)).toBe(true);
      expect(state.savedApproval).toBe("agent_default");
      expect(state.nativeLoads).toEqual([{ machine: "local", profile: "native" }]);
    } finally { mounted.dispose(); }
  });
}

test("inherited composer approval follows default changes until a concrete choice", async () => {
  const mounted = await controlsHarness(controlsSeed(catalog));
  try {
    mounted.api.approvalDefault("write"); mounted.flush();
    expect(mounted.api.snapshot().pickers[2]).toMatchObject({ value: "writes_only", display: "Write" });
    expect(mounted.api.snapshot().savedApproval).toBe("agent_default");
    // Choosing the already checked inherited row still makes an explicit override.
    mounted.api.chooseApproval("writes_only"); mounted.flush();
    mounted.api.approvalDefault("always-ask"); mounted.flush();
    expect(mounted.api.snapshot()).toMatchObject({ currentApproval: "writes_only", savedApproval: "writes_only" });
    expect(mounted.api.snapshot().nativeLoads).toHaveLength(1);
    mounted.api.chooseApproval("agent_default"); mounted.flush();
    expect(mounted.api.snapshot().savedApproval).toBe("writes_only");
    mounted.api.offline(true); mounted.flush();
    expect(mounted.api.snapshot().pickers[2]).toMatchObject({ value: "writes_only", disabled: true });
  } finally { mounted.dispose(); }
});

test("existing explicit composer approval survives native default changes and failures", async () => {
  for (const approval of ["always_ask", "writes_only", "never"] as const) {
    const seed = controlsSeed(catalog);
    seed.composerSettings.approval = approval;
    const mounted = await controlsHarness(seed);
    try {
      mounted.api.approvalDefault("always-ask"); mounted.flush();
      expect(mounted.api.snapshot()).toMatchObject({ currentApproval: approval, savedApproval: approval });
      mounted.api.approvalFailure(false, "Offline"); mounted.flush();
      expect(mounted.api.snapshot()).toMatchObject({ currentApproval: approval, savedApproval: approval });
    } finally { mounted.dispose(); }
  }
});

test("missing approval metadata never assumes Yolo or checks a concrete row", async () => {
  const mounted = await controlsHarness(controlsSeed(catalog));
  try {
    mounted.api.approvalFailure(true, ""); mounted.flush();
    expect(mounted.api.snapshot().pickers[2]).toMatchObject({ value: null, display: "Loading approval…" });
    mounted.api.approvalFailure(false, "Native settings unavailable"); mounted.flush();
    expect(mounted.api.snapshot().pickers[2]).toMatchObject({ value: null, display: "Approval unavailable", disabled: false });
    expect(mounted.api.snapshot().savedApproval).toBe("agent_default");
    mounted.api.approvalDefault("unsupported"); mounted.flush();
    expect(mounted.api.snapshot().currentApproval).toBeNull();
    mounted.api.chooseApproval("always_ask"); mounted.flush();
    expect(mounted.api.snapshot().savedApproval).toBe("always_ask");
  } finally { mounted.dispose(); }
});

test("live reported approval takes precedence without changing the persisted choice", async () => {
  const seed = controlsSeed(catalog, null, true);
  seed.composerSettings.approval = "never";
  const mounted = await controlsHarness(seed);
  try {
    mounted.api.live({ process: "live", session: { approvalMode: "always-ask" }, running_tools: [], subagents: [] }); mounted.flush();
    expect(mounted.api.snapshot()).toMatchObject({ currentApproval: "always_ask", savedApproval: "never" });
    mounted.api.live({ process: "not_running", session: { approvalMode: "always-ask" }, running_tools: [], subagents: [] }); mounted.flush();
    expect(mounted.api.snapshot().currentApproval).toBe("never");
  } finally { mounted.dispose(); }
});

test("composer menus remove OMP defaults and disabled saved rows while keeping roles and favorites", async () => {
  const restricted = { ...catalog, favorites: [main.id], default_effort: "high", models: [{ ...main, thinking_levels: ["low"] }, small] };
  const mounted = await controlsHarness(controlsSeed(restricted, "high"));
  try {
    expect(mounted.api.snapshot().pickers[0].options.filter((option: { disabled?: boolean }) => !option.disabled).map((option: { value: string }) => option.value)).toEqual(["@default", "@smol"]);
    expect(mounted.api.snapshot().pickers[1]).toMatchObject({ value: "auto", display: "Auto", options: [{ value: "auto" }, { value: "low" }] });
    mounted.api.pane("favorites"); mounted.flush();
    expect(mounted.api.snapshot().pickers[0].options.map((option: { value: string }) => option.value)).toEqual([main.id]);
    mounted.api.pane("provider:anthropic"); mounted.flush();
    expect(mounted.api.snapshot().pickers[0].options.map((option: { value: string }) => option.value)).toEqual([small.id]);
    mounted.api.pane("roles"); mounted.flush();
    expect(mounted.api.snapshot().pickers[0].options.filter((option: { disabled?: boolean }) => !option.disabled).map((option: { value: string }) => option.value)).toEqual(["@default", "@smol"]);
    mounted.api.model("@smol"); mounted.flush();
    expect(mounted.api.snapshot().pickers[0]).toMatchObject({ value: "@smol", display: MODEL_ROLES.find(role => role.name === "smol")!.label });
    mounted.api.search("Main model"); mounted.flush();
    expect(mounted.api.snapshot().pickers[0].options[0]).toMatchObject({ value: main.id, destination: "favorites" });
  } finally { mounted.dispose(); }
});

test("older null effort uses the supported global default and Auto keeps its live effort icon offline", async () => {
  const mounted = await controlsHarness(controlsSeed({ ...catalog, default_effort: "low" }, null, true));
  try {
    expect(mounted.api.snapshot()).toMatchObject({ currentThinking: "low", selectedThinkingIcon: "low" });
    mounted.api.thinking("auto"); mounted.flush();
    expect(mounted.api.snapshot()).toMatchObject({ currentThinking: "auto", selectedThinkingIcon: "high" });
    mounted.api.offline(true); mounted.flush();
    expect(mounted.api.snapshot().pickers.every((picker: { disabled: boolean }) => picker.disabled)).toBe(true);
    expect(mounted.api.snapshot().pickers[1].display).toBe("Auto");
  } finally { mounted.dispose(); }
});

test("empty catalog leaves manual roles disabled while a pending chat can select Auto", async () => {
  const seed = controlsSeed({ ...catalog, models: [], roles: [] }, "auto");
  seed.composerSettings.model = null;
  const mounted = await controlsHarness(seed);
  try {
    expect(mounted.api.snapshot().pickers[0].display).toBe("Select model");
    expect(mounted.api.snapshot().pickers[0].options.filter((option: { disabled?: boolean }) => !option.disabled)).toEqual([]);
    await mounted.api.toggleAutoModel(true); mounted.flush();
    expect(mounted.api.snapshot().pickers[0]).toMatchObject({ value: AUTO_MODEL, options: [{ value: AUTO_MODEL }] });
    expect(mounted.api.snapshot().pickers[1]).toMatchObject({ display: "With model", options: [{ value: "auto" }] });
  } finally { mounted.dispose(); }
});

test("native off displays canonical None without a duplicate off option", async () => {
  const mounted = await controlsHarness(controlsSeed(catalog, "off"));
  try {
    expect(mounted.api.snapshot().pickers[1]).toMatchObject({ value: "none", display: "None" });
    expect(mounted.api.snapshot().pickers[1].options.map((option: { value: string }) => option.value)).toEqual(["auto", "none", "low", "high"]);
  } finally { mounted.dispose(); }
});

test("pending Auto is distinct from per-request effort and started threads remove model Auto", async () => {
  const mounted = await controlsHarness(controlsSeed(catalog, "high"));
  try {
    mounted.api.model(AUTO_MODEL); mounted.flush();
    expect(mounted.api.snapshot().pickers[0].value).toBe(AUTO_MODEL);
    expect(mounted.api.snapshot().pickers[1].options.map((option: { value: string }) => option.value)).toEqual(["auto"]);
    expect(mounted.api.snapshot().configuredModelId).toBeNull();
  } finally { mounted.dispose(); }
  const started = await controlsHarness(controlsSeed(catalog, "auto", true));
  try {
    expect(started.api.snapshot().pickers[0].options.some((option: { value: string }) => option.value === AUTO_MODEL)).toBe(false);
    expect(started.api.snapshot().pickers[1].options[0].value).toBe("auto");
  } finally { started.dispose(); }
});

test("dock and Prewalk expose only fixed roles and require the effective catalog before selection", async () => {
  const configured = { ...catalog, roles: [...catalog.roles, { name: "custom", model: main.id, selector: main.id }] };
  const mounted = await controlsHarness(controlsSeed({ ...configured, fetched_ms: null }));
  try {
    expect(mounted.api.snapshot().pickers[0].options.filter((option: { value: string }) => option.value.startsWith("@")).map((option: { value: string }) => option.value)).toEqual(MODEL_ROLES.map(role => `@${role.name}`));
    expect(mounted.api.snapshot().pickers[0].options.filter((option: { value: string }) => option.value.startsWith("@")).every((option: { disabled?: boolean }) => option.disabled)).toBe(true);
    expect(mounted.api.snapshot().prewalkRoleOptions.every((role: { available: boolean }) => !role.available)).toBe(true);
    mounted.api.catalog(configured); mounted.flush();
    expect(mounted.api.snapshot().pickers[0].options.filter((option: { value: string; disabled?: boolean }) => option.value.startsWith("@") && !option.disabled).map((option: { value: string }) => option.value)).toEqual(["@default", "@smol"]);
    expect(mounted.api.snapshot().prewalkRoleOptions.filter((role: { available: boolean }) => role.available).map((role: { value: string }) => role.value)).toEqual(["@default", "@smol"]);
    mounted.api.search("@smol"); mounted.flush();
    expect(mounted.api.snapshot().pickers[0].options[0].value).toBe("@smol");
    mounted.api.search("@custom"); mounted.flush();
    expect(mounted.api.snapshot().pickers[0].options.some((option: { value: string }) => option.value === "@custom")).toBe(false);
  } finally { mounted.dispose(); }
});

test("dock exposes Review and configured council members without enabling unset council roles", async () => {
  const configured = { ...catalog, roles: [...catalog.roles,
    { name: "review", model: small.id, selector: small.id, thinking: "low" },
    { name: "council-2", model: main.id, selector: main.id },
  ] };
  const mounted = await controlsHarness(controlsSeed(configured));
  try {
    const options = mounted.api.snapshot().pickers[0].options;
    for (const role of ["review", "council-2"]) {
      expect(options.find((option: { value: string }) => option.value === `@${role}`)?.disabled).not.toBe(true);
    }
    for (const role of ["council-1", "council-3"]) {
      expect(options.find((option: { value: string }) => option.value === `@${role}`)?.disabled).toBe(true);
    }
    mounted.api.model("@review"); mounted.flush();
    expect(mounted.api.snapshot().configuredModelId).toBe(small.id);
    expect(chatModel(configured, "@council-1")).toBeNull();
  } finally { mounted.dispose(); }
});


test("a prewarmed draft keeps Auto selectable without advertising unsupported manual switches", async () => {
  const seed = controlsSeed(catalog, "auto", true);
  seed.openSummary = { state: "draft" };
  seed.can = () => false;
  const mounted = await controlsHarness(seed);
  try {
    expect(mounted.api.snapshot().pickers[0].disabled).toBe(false);
    expect(mounted.api.snapshot().pickers[0].options.filter((option: { disabled?: boolean }) => !option.disabled)).toEqual([]);
    await mounted.api.toggleAutoModel(true); mounted.flush();
    expect(mounted.api.snapshot().pickers[0].options.map((option: { value: string }) => option.value)).toEqual([AUTO_MODEL]);
    mounted.api.thread({ state: "active" }); mounted.flush();
    expect(mounted.api.snapshot().pickers[0].disabled).toBe(true);
    expect(mounted.api.snapshot().pickers[0].options.some((option: { value: string }) => option.value === AUTO_MODEL)).toBe(false);
  } finally { mounted.dispose(); }
});

test("temporary Prewalk planning retains implementation model, role and effort without changing live context policy", async () => {
  const seed = controlsSeed(catalog, "high", true);
  const mounted = await controlsHarness(seed);
  try {
    mounted.api.live({ process: "live", session: { model: { id: small.id, name: small.name }, thinking: "low" }, running_tools: [], subagents: [],
      statuses: [{ key: "noli.prewalk-active", text: small.id }, { key: "noli.prewalk-implementation", text: main.id }] });
    mounted.flush();
    expect(mounted.api.snapshot().pickers[0]).toMatchObject({ value: main.id, display: main.name });
    expect(mounted.api.snapshot()).toMatchObject({ currentThinking: "high", selectedThinkingIcon: "high", contextModelLabel: small.name });
    mounted.api.thinking("auto"); mounted.api.model("@default"); mounted.flush();
    expect(mounted.api.snapshot().pickers[0]).toMatchObject({ value: "@default", display: MODEL_ROLES.find(role => role.name === "default")!.label });
    expect(mounted.api.snapshot().selectedThinkingIcon).toBe("auto");
    mounted.api.live({ process: "live", session: { model: { id: small.id, name: small.name }, thinking: "low" }, running_tools: [], subagents: [], statuses: [] });
    mounted.flush();
    expect(mounted.api.snapshot().pickers[0]).toMatchObject({ value: small.id, display: small.name });
    expect(mounted.api.snapshot().selectedThinkingIcon).toBe("low");
  } finally { mounted.dispose(); }
});

for (const enabled of [true, false]) {
  test(`dock auto-compaction follows machine policy ${enabled} until a thread override`, async () => {
    const policyCatalog = (value: boolean): ModelCatalog => ({
      ...catalog,
      prewalk: { enabled: value, target: "@smol" },
      models: [{ ...main, context_pricing: { above_tokens: 100000, fetched_ms: null, pricing: "tiered", provenance: "bundled", source: "fixture", stale: false } }, small],
    });
    const mounted = await controlsHarness(controlsSeed(policyCatalog(enabled)));
    try {
      expect(mounted.api.snapshot()).toMatchObject({ effectiveAutoCompaction: true, autoCompactionChoice: null });
      mounted.api.policy(enabled); mounted.flush();
      expect(mounted.api.snapshot()).toMatchObject({ effectiveAutoCompaction: enabled, prewalkEnabled: enabled, autoCompactionChoice: null, prewalkEnabledChoice: null });
      mounted.api.catalog(policyCatalog(!enabled)); mounted.api.policy(!enabled); mounted.flush();
      expect(mounted.api.snapshot()).toMatchObject({ effectiveAutoCompaction: !enabled, prewalkEnabled: !enabled, autoCompactionChoice: null, prewalkEnabledChoice: null });
      // Pinning the resolved value must survive later machine default changes.
      mounted.api.contextOverrides(!enabled, { enabled: !enabled, target: null }); mounted.flush();
      mounted.api.catalog(policyCatalog(enabled)); mounted.api.policy(enabled); mounted.flush();
      expect(mounted.api.snapshot()).toMatchObject({ effectiveAutoCompaction: !enabled, prewalkEnabled: !enabled });
      mounted.api.catalog(null); mounted.api.policy(null); mounted.flush();
      expect(mounted.api.snapshot()).toMatchObject({ effectiveAutoCompaction: !enabled, prewalkEnabled: !enabled });
      mounted.api.contextOverrides(null, null); mounted.flush();
      expect(mounted.api.snapshot()).toMatchObject({ effectiveAutoCompaction: true, prewalkEnabled: false });
    } finally { mounted.dispose(); }
  });
}

for (const autoCompaction of [true, false]) for (const extendedContext of [true, false]) {
  test(`dock context choices independently inherit and override machine policy ${autoCompaction}/${extendedContext}`, async () => {
    const mounted = await controlsHarness(controlsSeed(catalog));
    try {
      expect(mounted.api.snapshot()).toMatchObject({ effectiveAutoCompaction: true, effectiveExtendedContext: false, extendedContextChoice: null });
      mounted.api.policy(autoCompaction, extendedContext); mounted.flush();
      expect(mounted.api.snapshot()).toMatchObject({ effectiveAutoCompaction: autoCompaction, effectiveExtendedContext: extendedContext });
      mounted.api.extendedContext(!extendedContext); mounted.flush();
      expect(mounted.api.snapshot()).toMatchObject({ effectiveAutoCompaction: autoCompaction, effectiveExtendedContext: !extendedContext });
      mounted.api.contextOverrides(!autoCompaction, null); mounted.flush();
      expect(mounted.api.snapshot()).toMatchObject({ effectiveAutoCompaction: !autoCompaction, effectiveExtendedContext: !extendedContext });
      mounted.api.policy(!autoCompaction, extendedContext); mounted.flush();
      expect(mounted.api.snapshot()).toMatchObject({ effectiveAutoCompaction: !autoCompaction, effectiveExtendedContext: !extendedContext,
        autoCompactionLabel: !autoCompaction ? "On" : "Off", extendedContextLabel: !extendedContext ? "On" : "Off" });
      mounted.api.policy(null); mounted.flush();
      expect(mounted.api.snapshot()).toMatchObject({ effectiveAutoCompaction: !autoCompaction, effectiveExtendedContext: !extendedContext });
      mounted.api.extendedContext(null); mounted.flush();
      expect(mounted.api.snapshot()).toMatchObject({ effectiveAutoCompaction: !autoCompaction, effectiveExtendedContext: false });
    } finally { mounted.dispose(); }
  });
}

test("Auto disables inherited Prewalk and preserves its independent context controls", async () => {
  const seed = controlsSeed({ ...catalog, prewalk: { enabled: true, target: "@smol" } }, "auto");
  seed.composerSettings.model = AUTO_MODEL;
  const mounted = await controlsHarness(seed);
  try {
    expect(mounted.api.snapshot()).toMatchObject({ autoPrewalkDisabled: true, prewalkChoiceLabel: "Off" });
    mounted.api.model(main.id); mounted.api.thread({ state: "active", presentation: { auto_model: { model: main.id } } }); mounted.flush();
    expect(mounted.api.snapshot()).toMatchObject({ autoPrewalkDisabled: true, prewalkChoiceLabel: "Off" });
  } finally { mounted.dispose(); }
});

test("Auto dock mark follows its decision, live fallback, and catalog refresh", async () => {
  const seed = controlsSeed(catalog);
  seed.composerSettings.model = AUTO_MODEL;
  const mounted = await controlsHarness(seed);
  try {
    expect(mounted.api.snapshot().currentIdentity).toBeNull();
    mounted.api.live({ process: "live", session: { model: { id: main.id, name: main.name } }, running_tools: [], subagents: [] }); mounted.flush();
    expect(mounted.api.snapshot().currentIdentity).toBeNull(); // Prewarming is not an Auto decision.
    mounted.api.live(null);
    mounted.api.thread({ state: "active", presentation: { auto_model: { model: "noli-codex/new-model" } } }); mounted.flush();
    expect(mounted.api.snapshot().currentIdentity).toMatchObject({ marks: ["codex"], short: "new-model", full: "noli-codex/new-model" });
    expect(mounted.api.snapshot().pickers[0]).toMatchObject({ display: "Auto Inference", accessibleLabel: "Model: Auto Inference · noli-codex/new-model" });
    mounted.api.live({ process: "live", session: { model: { id: "noli-anthropic/new-model", name: "Live fallback" } }, running_tools: [], subagents: [] }); mounted.flush();
    expect(mounted.api.snapshot().currentIdentity).toMatchObject({ marks: ["claude"], short: "Live fallback" });
    mounted.api.catalog({ ...catalog, models: [{ ...main, id: "noli-anthropic/new-model", provider: "Reported provider" }] }); mounted.flush();
    expect(mounted.api.snapshot().currentIdentity).toMatchObject({ marks: ["claude"], short: main.name });
    mounted.api.live(null); mounted.api.thread({ state: "active" }); mounted.flush();
    expect(mounted.api.snapshot().currentIdentity).toBeNull();
  } finally { mounted.dispose(); }
});

test("role-routed dock models retain concrete provider marks in the trigger and picker", async () => {
  const claude: ModelOption = {
    ...small, id: "noli-anthropic/claude-opus-5-5", name: "Claude Opus 5.5", provider: "Anthropic",
  };
  const roleCatalog: ModelCatalog = {
    ...catalog, models: [main, claude],
    roles: [{ name: "default", model: claude.id, selector: claude.id }],
  };
  const seed = controlsSeed(roleCatalog, null, true);
  seed.composerSettings.model = "@default";
  seed.live!.session.model = { id: "noli-role-64656661756c74/claude-opus-5-5", name: claude.name };
  const mounted = await controlsHarness(seed);
  try {
    expect(mounted.api.snapshot().currentIdentity).toMatchObject({ marks: ["claude"], short: "Opus 5.5", full: "Claude Opus 5.5" });
    expect(mounted.api.snapshot().pickers[0].options.find((option: { value: string }) => option.value === "@default")?.provider).toBe("Anthropic");
    mounted.api.pane("provider:Anthropic"); mounted.flush();
    expect(mounted.api.snapshot().pickers[0].options.find((option: { value: string }) => option.value === claude.id)?.provider).toBe("Anthropic");
    // A model served by several provider families keeps one mark per distinct mark: Claude is Claude on each.
    mounted.api.catalog({ ...roleCatalog, models: [main, { ...claude, provider: "Anthropic, OpenAI" }] }); mounted.flush();
    expect(mounted.api.snapshot().currentIdentity.marks).toEqual(["claude"]);
    // A role policy update must not relabel the still-running concrete model.
    mounted.api.catalog({ ...roleCatalog, roles: [{ name: "default", model: main.id, selector: main.id }] }); mounted.flush();
    expect(mounted.api.snapshot().currentIdentity).toMatchObject({ marks: ["claude"], full: "Claude Opus 5.5" });
    expect(chatModel(roleCatalog, "other-provider/claude-opus-5-5")).toBeNull();
    expect(chatModel(roleCatalog, "noli-role-64656661756c74/missing-model")).toBeNull();
    // A managed model whose serving transport changed (Codex subscription to
    // OpenAI API key) is still the same model.
    expect(chatModel(roleCatalog, `noli-openai-responses/${claude.id.slice(claude.id.indexOf("/") + 1)}`)).toBe(claude);
  } finally { mounted.dispose(); }
});

test("the model trigger shows the mark and short name, with the full name in its tooltip and accessible label", async () => {
  const claude: ModelOption = { ...small, id: "noli-anthropic/claude-opus-5-5", name: "Claude Opus 5.5", provider: "Anthropic" };
  const codex: ModelOption = { ...main, id: "noli-codex/gpt-6.2-sol", name: "GPT-6.2 Sol", provider: "OpenAI" };
  const api: ModelOption = { ...codex, id: "noli-openai-responses/gpt-6.2-sol" };
  const seed = controlsSeed({ ...catalog, models: [claude, codex, api], roles: [{ name: "default", model: claude.id, selector: claude.id, thinking: "high" }] });
  seed.composerSettings.model = claude.id;
  const mounted = await controlsHarness(seed);
  const option = (value: string) => mounted.api.snapshot().pickers[0].options.find((entry: { value: string }) => entry.value === value);
  try {
    expect(mounted.api.snapshot().pickers[0]).toMatchObject({ display: "Opus 5.5", tooltip: "Claude Opus 5.5", accessibleLabel: "Model: Claude Opus 5.5" });
    expect(mounted.api.snapshot().currentIdentity.marks).toEqual(["claude"]);
    // Role rows name their model by its short label beside its mark.
    expect(option("@default")).toMatchObject({ detail: "@default · Opus 5.5 · High", marks: ["claude"], title: "Main · Claude Opus 5.5" });
    mounted.api.model(codex.id); mounted.flush();
    expect(mounted.api.snapshot().pickers[0]).toMatchObject({ display: "Sol 6.2", tooltip: "GPT-6.2 Sol", accessibleLabel: "Model: GPT-6.2 Sol" });
    expect(mounted.api.snapshot().currentIdentity.marks).toEqual(["codex"]);
    // The same model on a Codex subscription and an OpenAI API key: Codex for one, OpenAI only for the API key.
    mounted.api.pane("provider:OpenAI"); mounted.flush();
    expect(option(codex.id)).toMatchObject({ label: "Sol 6.2", title: "GPT-6.2 Sol", marks: ["codex"] });
    expect(option(api.id)).toMatchObject({ label: "Sol 6.2", title: "GPT-6.2 Sol", marks: ["openai"] });
    // Search still matches the full name.
    mounted.api.search("Claude Opus"); mounted.flush();
    expect(option(claude.id)).toMatchObject({ label: "Opus 5.5", marks: ["claude"] });
  } finally { mounted.dispose(); }
});

test("composer Auto toggle persists Main when Off and shows only Auto when On", async () => {
  const seed = controlsSeed({ ...catalog, auto_model_enabled: true });
  seed.composerSettings = newChatSettings("native", seed.servers.local.info.model_catalogs.native);
  const mounted = await controlsHarness(seed);
  try {
    expect(mounted.api.snapshot().pickers[0]).toMatchObject({ value: AUTO_MODEL, display: "Auto Inference", options: [{ value: AUTO_MODEL }] });
    mounted.api.search("Main model"); mounted.flush();
    expect(mounted.api.snapshot().pickers[0].options.map((option: { value: string }) => option.value)).toEqual([AUTO_MODEL]);
    await mounted.api.toggleAutoModel(false); mounted.flush();
    expect(mounted.api.snapshot().pickers[0]).toMatchObject({ value: "@default", display: MODEL_ROLES.find(role => role.name === "default")!.label });
    expect(mounted.api.snapshot().pickers[0].options.filter((option: { disabled?: boolean }) => !option.disabled).map((option: { value: string }) => option.value)).toEqual(["@default", "@smol"]);
    mounted.api.pane("provider:openai"); mounted.flush();
    expect(mounted.api.snapshot().pickers[0].options.map((option: { value: string }) => option.value)).toEqual([main.id]);
    await mounted.api.toggleAutoModel(true); mounted.flush();
    expect(mounted.api.snapshot().pickers[0]).toMatchObject({ value: AUTO_MODEL, options: [{ value: AUTO_MODEL }] });
    expect(mounted.api.snapshot().currentThinking).toBe("auto");
    mounted.api.offline(true); mounted.flush();
    await mounted.api.toggleAutoModel(false); mounted.flush();
    expect(mounted.api.snapshot().pickers[0].value).toBe(AUTO_MODEL);
  } finally { mounted.dispose(); }
});

for (const [field, setter, command, other] of [
  ["auto_compaction", "setAutoCompaction", "session.set_auto_compaction", "extended_context"],
  ["extended_context", "setExtendedContext", "session.set_extended_context", "auto_compaction"],
] as const) {
  test(`${field} saves independent draft and thread overrides through its native command`, async () => {
    const harness = await storeHarness();
    harness.store.pendingChat = { machineId: "local", sending: false, switching: false, threadId: null,
      settings: { approval: "agent_default", auto_compaction: null, extended_context: null } };
    const draft = harness.store.pendingChat;
    for (const enabled of [false, true]) {
      expect(await harness.store[setter](enabled)).toBe(true);
      expect(harness.store.pendingChat).toBe(draft);
      expect(draft.settings[field]).toBe(enabled);
      expect(draft.settings[other]).toBeNull();
    }
    expect(harness.commands).toEqual([]);
    harness.store.pendingChat = null;
    harness.store.open = { key: "local/thread", id: "thread", machineId: "local", view: null,
      snapshot: { live: { process: "not_running", queue: { steering: [], follow_up: [] } }, thread: { revision: 1, state: "active", settings: { approval: "agent_default", auto_compaction: null, extended_context: null } } } };
    for (const enabled of [false, true]) {
      expect(await harness.store[setter](enabled)).toBe(true);
      expect(harness.commands.at(-1)).toMatchObject({ command, thread_id: "thread", enabled });
      expect(harness.store.composerSettings[field]).toBe(enabled);
      expect(harness.store.open.snapshot.thread.settings[other]).toBeNull();
    }
    harness.store.connected.local = false;
    expect(await harness.store[setter](false)).toBe(false);
    expect(harness.commands).toHaveLength(2);
  });
}
