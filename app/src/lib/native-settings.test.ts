import { expect, spyOn, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compileModule } from "svelte/compiler";
import type { NativeSetting } from "@melonsmasher/noli-contracts";
import { confirmMachineSave, filterSettings, inputValue, isGatewayManagedSetting, isModelSetting, nativeApprovalMode, parseSetting, resolveApprovalMode, settingPage, settingValue } from "./native-settings";

test("memory backend and other native enum selections persist as strings", () => {
  const setting = { key: "memory.backend", value_type: "enum", choices: ["off", "local", "hindsight"] } as NativeSetting;
  expect(parseSetting(setting, "hindsight")).toBe("hindsight");
  expect(parseSetting(setting, "off")).toBe("off");
});

test("model preferences move out of native categories without swallowing web fetch tools", () => {
  const setting = (key: string) => ({ key, value_type: "string", common: true, label: key, description: "" }) as NativeSetting;
  expect(isModelSetting(setting("defaultThinkingLevel"))).toBe(true);
  expect(isModelSetting(setting("temperature"))).toBe(true);
  expect(isGatewayManagedSetting(setting("auth.broker.url"))).toBe(true);
  expect(isGatewayManagedSetting(setting("providers.fetch"))).toBe(false);
  expect(settingPage(setting("providers.fetch"))).toBe("tools");
  expect(filterSettings([setting("defaultThinkingLevel"), setting("modelRoles"), setting("providers.anthropic"), setting("providers.fetch"), setting("memory.backend")], "advanced", "", true).map(item => item.key)).toEqual(["providers.fetch", "memory.backend"]);
});

test("native approval metadata maps only reported supported modes", () => {
  const expected = { "always-ask": "always_ask", write: "writes_only", yolo: "never" } as const;
  for (const [native, approval] of Object.entries(expected)) {
    const setting = { key: "tools.approvalMode", value: native } as NativeSetting;
    expect(nativeApprovalMode(native)).toBe(approval);
    expect(resolveApprovalMode("agent_default", setting)).toBe(approval);
    expect(resolveApprovalMode("agent_default", { ...setting, value: undefined, default: native })).toBe(approval);
    expect(resolveApprovalMode("always_ask", setting)).toBe("always_ask");
    expect(resolveApprovalMode("never", setting, native)).toBe(approval);
  }
  for (const unavailable of [undefined, null, "", "agent_default", "never", "always_ask", true]) expect(nativeApprovalMode(unavailable)).toBeNull();
  expect(resolveApprovalMode("agent_default", null)).toBeNull();
  expect(resolveApprovalMode("agent_default", { value: "unsupported", default: "yolo" } as NativeSetting)).toBeNull();
  expect(resolveApprovalMode("agent_default", { value: "yolo", sensitive: true } as NativeSetting)).toBeNull();
  expect(resolveApprovalMode("writes_only", null)).toBe("writes_only");
});

/** The real controller owns sharing and lifecycle; IPC is the only test seam. */
async function controllerHarness(dev = false) {
  const source = await readFile(new URL("./native-settings.svelte.ts", import.meta.url), "utf8");
  const start = source.indexOf("// Routing");
  expect(start).toBeGreaterThan(0);
  const rowSource = await readFile(new URL("./components/settings/native/SettingRow.svelte", import.meta.url), "utf8");
  const rowScript = rowSource.slice(rowSource.indexOf("<script lang=\"ts\">") + "<script lang=\"ts\">".length, rowSource.indexOf("</script>"))
    .replace(/^\s*import .*;$/gm, "").replace("$props()", "$state(seed)");
  const approvalSource = await readFile(new URL("./components/gateway/ApprovalDefault.svelte", import.meta.url), "utf8");
  const approvalScript = approvalSource.slice(approvalSource.indexOf("<script lang=\"ts\">") + "<script lang=\"ts\">".length, approvalSource.indexOf("</script>"))
    .replace(/^\s*import .*;$/gm, "").replace("$props()", "$state(seed)");
  const generationSource = await readFile(new URL("./components/gateway/NativeModelSettings.svelte", import.meta.url), "utf8");
  const generationScript = generationSource.slice(generationSource.indexOf("<script lang=\"ts\">") + "<script lang=\"ts\">".length, generationSource.indexOf("</script>"))
    .replace(/^\s*import .*;$/gm, "").replace("$props()", "$state(seed)");
  const toolReportSource = await readFile(new URL("./components/settings/ToolReportSettings.svelte", import.meta.url), "utf8");
  const toolReportScript = toolReportSource.slice(toolReportSource.indexOf("<script lang=\"ts\">") + "<script lang=\"ts\">".length, toolReportSource.indexOf("</script>"))
    .replace(/^\s*import .*;$/gm, "");
  const memorySource = await readFile(new URL("./components/settings/native/MemorySetup.svelte", import.meta.url), "utf8");
  const memoryScript = memorySource.slice(memorySource.indexOf("<script lang=\"ts\">") + "<script lang=\"ts\">".length, memorySource.indexOf("</script>"))
    .replace(/^\s*import .*;$/gm, "").replace("$props()", "$state(seed)");
  const code = `
    import { onDestroy, untrack } from "svelte";
    import { confirmMachineSave, inputValue, isGatewayManagedSetting, isModelSetting, parseSetting, requiresSettingTrust, settingValue, supportsSetting } from ${JSON.stringify(new URL("./native-settings.ts", import.meta.url).href)};
    import { nativeModelValue } from ${JSON.stringify(new URL("./components/gateway/native-model-form.ts", import.meta.url).href)};
    import { APPROVAL_DESCRIPTION, APPROVAL_LABEL } from ${JSON.stringify(new URL("./labels.ts", import.meta.url).href)};
    import { TOOL_REPORT_CHOICES, TOOL_REPORT_SETTING_KEY, toolReportConsent } from ${JSON.stringify(new URL("./components/settings/tool-report-settings.ts", import.meta.url).href)};
    const requests = [];
    const confirmations = [];
    let trusted = true;
    const window = { confirm(message) { confirmations.push(message); return trusted; } };
    // The preferences stream is the only reload signal for background native application.
    const store = $state({ preferences: {}, settings: {}, watchers: 0, watchPreferences() { store.watchers += 1; return () => { store.watchers -= 1; }; }, machineLabel(id) { return id; }, isConnected() { return true; } });
    export function publishSync(machineId, sync) { store.preferences[machineId] = { revision: "1", entries: [], sync }; }
    export function preferenceWatchers() { return store.watchers; }
    let pendingResponse = null, failure = null, gate = null;
    async function clientCall(machineId, command) {
      requests.push({ machineId, ...command });
      const result = pendingResponse, error = failure, waiting = gate;
      if (waiting) await waiting;
      if (error) throw error;
      return { result };
    }
    ${source.slice(start)}
    export function response(value) { pendingResponse = { kind: "settings", data: value }; failure = null; }
    export function fail(value) { failure = new Error(value); }
    export function hold(value) { gate = value; }
    export { requests };
    export { confirmations };
    export function trust(value) { trusted = value; }
    export function approval(seed) {
      let api;
      const dispose = $effect.root(() => {
        ${approvalScript}
        api = {
          snapshot() { return { selection, source, mode, blocked, error: controller.error, supportedModes }; },
          choose(value) { selection = value; return save({ op: "set", key, value }); },
        };
      });
      return { api: () => api, dispose };
    }
    export function generation(seed) {
      let api;
      const dispose = $effect.root(() => {
        ${generationScript}
        api = {
          snapshot() { return { drafts, error: controller.error }; },
          edit(key, value) { drafts[key] = value; },
          save(key) { return save(settings.find(setting => setting.key === key)); },
          refresh() { return controller.load(machineId, profile); },
        };
      });
      return { api: () => api, dispose };
    }
    export function row(seed) {
      let api;
      const dispose = $effect.root(() => {
        ${rowScript}
        api = {
          snapshot() { return { text, items, dirty, error, blocked, customized }; },
          edit(value) { text = value; dirty = true; },
          scope(value) { global = value; },
          update(value) { setting = value; },
          submit,
        };
      });
      return { api: () => api, dispose };
    }
    export function toolReport(ids) {
      let api;
      for (const id of ids) store.settings[id] = { omp: { default_profile: "native" } };
      const dispose = $effect.root(() => {
        const scope = $state({ ids, connectedIds: ids, offlineIds: [], target: ids.join(","), fleet: ids.length > 1, label: ids[0], busy: false, error: "", results: [], version: 0 });
        ${toolReportScript}
        api = {
          snapshot() { return { selection, saveError, disabled, results: scope.results, problems: machines.map(machine => machine.problem) }; },
          choose(value) { selection = value; return save(value); },
        };
      });
      return { api: () => api, dispose };
    }
    export function memorySetup(seed) {
      let api;
      const dispose = $effect.root(() => {
        ${memoryScript}
        api = {
          snapshot() { return { busy, error, notice }; },
          hindsight(url, scope) { backend = "hindsight"; apiUrl = url; bankId = ""; scoping = scope; return saveMemory(); },
          useSearch, controller,
        };
      });
      return { api: () => api, dispose };
    }
    export function watch(controller, machine, profile) {
      return $effect.root(() => { $effect(() => { void controller.load(machine, profile); }); });
    }
    export function observeSnapshot(controller, observe) {
      return $effect.root(() => { $effect(() => observe(controller.snapshot?.revision ?? null)); });
    }
  `;
  const javascript = new Bun.Transpiler({ loader: "ts" }).transformSync(code);
  const compiled = compileModule(javascript, { filename: "native-settings-controller.svelte.js", generate: "client", dev }).js.code;
  const internal = new URL("../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const svelte = new URL("../../node_modules/svelte/src/index-client.js", import.meta.url).href;
  // This test deliberately loads Svelte's client runtime beside a compiled data module.
  // Bun's default server export cannot provide the reactive module-loading boundary.
  const { flush } = await import(internal);
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte\/internal\/client['"]/g, JSON.stringify(internal)).replace(/['"]svelte['"]/g, JSON.stringify(svelte))).toString("base64")}`);
  return { ...module, flush };
}

test("first native snapshot initialization stays reactive without stale assignment warnings", async () => {
  const harness = await controllerHarness(true);
  const controller = new harness.NativeSettingsController();
  controller.machineId = "new-machine";
  controller.profile = "native";
  const revisions: (string | null)[] = [];
  const stop = harness.observeSnapshot(controller, (revision: string | null) => revisions.push(revision));
  const warning = spyOn(console, "warn").mockImplementation(() => {});
  try {
    harness.flush();
    harness.response({ profile: "native", revision: "1", settings: [] });
    await controller.load("new-machine", "native");
    harness.flush();
    harness.response({ profile: "native", revision: "2", settings: [] });
    await controller.load("new-machine", "native");
    harness.flush();
    expect(revisions).toEqual([null, "1", "2"]);
    expect(warning).not.toHaveBeenCalled();
  } finally {
    stop();
    controller.dispose();
    warning.mockRestore();
  }
});

test("native approval snapshots share saves without render-driven discovery", async () => {
  const harness = await controllerHarness();
  const composer = new harness.NativeSettingsController();
  const editor = new harness.NativeSettingsController();
  const snapshot = { profile: "native", revision: "1", settings: [{ key: "tools.approvalMode", value: "yolo", value_type: "enum", portable: true, status: "applied" }] };
  harness.response(snapshot);
  const stop = harness.watch(composer, "local", "native");
  try {
    harness.flush();
    await Promise.resolve(); await Promise.resolve();
    harness.flush();
    expect(harness.requests).toHaveLength(1);
    expect(resolveApprovalMode("agent_default", composer.snapshot.settings[0])).toBe("never");
    await editor.load("local", "native");
    harness.response({ ...snapshot, revision: "2", settings: [{ ...snapshot.settings[0], value: "write" }] });
    expect(await editor.apply("machine", { op: "set", key: "tools.approvalMode", value: "write" })).toBe(true);
    harness.flush();
    expect(resolveApprovalMode("agent_default", composer.snapshot.settings[0])).toBe("writes_only");
    expect(harness.requests).toHaveLength(3);
    const remote = new harness.NativeSettingsController();
    harness.response({ ...snapshot, settings: [{ ...snapshot.settings[0], value: "always-ask" }] });
    await remote.load("remote", "native");
    expect(resolveApprovalMode("agent_default", remote.snapshot.settings[0])).toBe("always_ask");
    expect(resolveApprovalMode("agent_default", composer.snapshot.settings[0])).toBe("writes_only");
  } finally { stop(); }
});

test("late controller reads cannot overwrite an overlapping saved approval default", async () => {
  const harness = await controllerHarness();
  const reader = new harness.NativeSettingsController();
  const editor = new harness.NativeSettingsController();
  const snapshot = { profile: "native", revision: "1", settings: [{ key: "tools.approvalMode", value: "yolo", value_type: "enum", portable: true, status: "applied" }] };
  harness.response(snapshot);
  await editor.load("local", "native");
  const gate = Promise.withResolvers<void>();
  harness.hold(gate.promise);
  const loading = reader.load("local", "native");
  harness.hold(null);
  harness.response({ ...snapshot, revision: "2", settings: [{ ...snapshot.settings[0], value: "always-ask" }] });
  await editor.apply("machine", { op: "set", key: "tools.approvalMode", value: "always-ask" });
  gate.resolve(); await loading;
  expect(resolveApprovalMode("agent_default", reader.snapshot.settings[0])).toBe("always_ask");
  harness.fail("Native settings unavailable");
  await reader.load("local", "native");
  expect(reader.snapshot).toBeNull();
  expect(reader.error).toBe("Native settings unavailable");
});

test("scoped setting inputs show defaults without copying machine overrides into Global", () => {
  const setting = { key: "feature.enabled", value_type: "boolean", default: true, value: false, machine: false, global: true } as NativeSetting;
  expect(inputValue(setting)).toBe("false");
  expect(inputValue(setting, true)).toBe("true");
  expect(inputValue({ ...setting, value: null })).toBe("true");
  expect(settingValue({ ...setting, global: null }, true)).toBe(true);
  expect(inputValue({ ...setting, sensitive: true })).toBe("");
});

test("structured inputs enforce container types and native enum vocabulary", () => {
  const array = { value_type: "array", choices: ["model", "context"] } as NativeSetting;
  expect(parseSetting(array, '["model", "context"]')).toEqual(["model", "context"]);
  for (const text of ['"model"', '{}', 'null']) expect(() => parseSetting(array, text)).toThrow("Enter a JSON array");
  const record = { value_type: "record" } as NativeSetting;
  expect(parseSetting(record, '{"high": 8192}')).toEqual({ high: 8192 });
  for (const text of ['[]', 'null', 'false']) expect(() => parseSetting(record, text)).toThrow("Enter a JSON object");
  expect(() => parseSetting({ value_type: "enum", choices: ["off", "local"] } as NativeSetting, "unsupported")).toThrow("Choose a supported value");
  expect(parseSetting({ value_type: "number" } as NativeSetting, "2.5")).toBe(2.5);
  for (const text of ["", "Infinity", "NaN"]) expect(() => parseSetting({ value_type: "number" } as NativeSetting, text)).toThrow("finite number");
});

test("search role remains a native tools preference rather than a chat routing control", () => {
  const setting = { key: "modelRoles.web", category: "models", value_type: "enum", common: true, label: "Search", description: "" } as NativeSetting;
  expect(isModelSetting(setting)).toBe(false);
  expect(isGatewayManagedSetting(setting)).toBe(false);
  expect(settingPage(setting)).toBe("tools");
  expect(filterSettings([setting], "advanced", "Search", true)).toEqual([setting]);
  expect(isModelSetting({ key: "minP" } as NativeSetting)).toBe(true);
});

test("a machine save accepted for background application is confirmed", () => {
  // The server's reply to an accepted save: the native file is not written yet.
  const change = { op: "set", key: "modelRoles.web", value: "web/searxng" } as const;
  const pending = { key: "modelRoles.web", value_type: "enum", status: "pending", source: "machine", value: null, saved: null, machine: "web/searxng", machine_override: true } as unknown as NativeSetting;
  expect(confirmMachineSave(pending, change)).toBe("web/searxng");
  expect(confirmMachineSave({ ...pending, status: "applied", value: "web/searxng", saved: "web/searxng" }, change)).toBe("web/searxng");
  expect(confirmMachineSave({ ...pending, source: "project", value: "web/exa" }, change)).toBe("web/exa");
  expect(() => confirmMachineSave({ ...pending, machine: "web/exa" }, change)).toThrow("not persisted");
  expect(() => confirmMachineSave({ ...pending, machine: null, default: "web/searxng" }, change)).toThrow("not persisted");
  expect(() => confirmMachineSave({ ...pending, status: "incompatible", error: "Rejected by the installed runtime." }, change)).toThrow("Rejected by the installed runtime.");
});

test("memory setup saves each field and the search provider while earlier saves are still applying", async () => {
  const harness = await controllerHarness();
  const setting = (key: string, value: unknown) => ({ key, value_type: "string", value, saved: value, default: null, status: "applied", source: "machine", portable: true, choices: [], candidates: [], machine_override: false, global_override: false });
  const keys = { "hindsight.apiUrl": "https://memory.example", "hindsight.bankId": null, "hindsight.scoping": "per-project-tagged", "memory.backend": "hindsight", "modelRoles.web": "web/searxng" };
  harness.response({ profile: "native", revision: "1", settings: Object.keys(keys).map(key => setting(key, null)) });
  const mounted = harness.memorySetup({ machineId: "memory-machine", profile: "native" });
  const settle = async () => { for (let index = 0; index < 8; index++) { harness.flush(); await Promise.resolve(); } };
  try {
    await settle();
    // Every save is accepted and applied in the background, so each one starts a follow-up reload.
    harness.response({ profile: "native", revision: "2", settings: Object.entries(keys).map(([key, value]) => ({ ...setting(key, null), status: "pending", machine: value, machine_override: true })) });
    await mounted.api().hindsight("https://memory.example", "per-project-tagged"); await settle();
    expect(mounted.api().snapshot()).toMatchObject({ busy: false, error: "", notice: "Saved. Start a new session to use it." });
    await mounted.api().useSearch("searxng"); await settle();
    expect(mounted.api().snapshot()).toMatchObject({ busy: false, error: "", notice: "SearXNG selected. Start a new session to use it." });
    // The followed save's status changes while the next save's read is in flight: its newer follow-up read must not block that save.
    const read = Promise.withResolvers<void>(), followUp = Promise.withResolvers<void>();
    harness.hold(read.promise);
    const saving = mounted.api().useSearch("searxng"); await settle();
    harness.hold(followUp.promise);
    harness.publishSync("memory-machine", { group_id: null, pending_profiles: [], pending_keys: [], application_errors: {} }); await settle();
    // The save's own read answers first; the newer follow-up read is still outstanding.
    harness.hold(null); read.resolve(); await saving; await settle();
    followUp.resolve(); await settle();
    expect(mounted.api().snapshot()).toMatchObject({ busy: false, error: "", notice: "SearXNG selected. Start a new session to use it." });
    const applied = harness.requests.filter((request: { machineId: string; request: { action: string } }) => request.machineId === "memory-machine" && request.request.action === "apply");
    expect(applied.map((request: { request: { changes: { key: string }[] } }) => request.request.changes[0]!.key)).toEqual(["hindsight.apiUrl", "hindsight.bankId", "hindsight.scoping", "memory.backend", "modelRoles.web", "modelRoles.web"]);
  } finally { mounted.api().controller.dispose(); mounted.dispose(); }
});

test("failed auto-save toggles restore native state while text drafts remain retryable", async () => {
  const harness = await controllerHarness();
  const seed = { setting: { key: "feature.enabled", value_type: "boolean", value: true, machine_override: false, global_override: false, portable: true, choices: [], candidates: [] }, local: true, save: async () => false, resolve: async () => false };
  const mounted = harness.row(seed);
  try {
    harness.flush();
    const row = mounted.api();
    row.edit("false");
    await row.submit(); harness.flush();
    expect(row.snapshot()).toMatchObject({ text: "true", dirty: false, error: "The change was not applied. Review the native error and retry." });
    row.update({ ...seed.setting, value_type: "string", value: "old" }); harness.flush();
    row.edit("new");
    await row.submit(); harness.flush();
    expect(row.snapshot()).toMatchObject({ text: "new", dirty: true });
    row.update({ ...seed.setting, value_type: "string", value: "old" }); harness.flush();
    expect(row.snapshot()).toMatchObject({ text: "new", dirty: true });
    row.update({ ...seed.setting, value_type: "array", value: ["machine"], global: ["fleet"] }); harness.flush();
    row.scope(true); harness.flush();
    expect(row.snapshot().items).toEqual(["fleet"]);
    row.update({ ...seed.setting, value_type: "string", value: null, machine_override: true }); harness.flush();
    expect(row.snapshot().customized).toBe(true);
    row.update({ ...seed.setting, value_type: "unsupported" }); harness.flush();
    expect(row.snapshot().blocked).toBe(true);
  } finally { mounted.dispose(); }
});

test("switching target during a save releases the new editor and ignores the stale completion", async () => {
  const harness = await controllerHarness();
  const controller = new harness.NativeSettingsController();
  const snapshot = { profile: "native", revision: "1", settings: [{ key: "tools.approvalMode", value: "yolo", value_type: "enum", portable: true, status: "applied" }] };
  harness.response(snapshot); await controller.load("local", "native");
  const gate = Promise.withResolvers<void>();
  harness.hold(gate.promise);
  const saving = controller.apply("machine", { op: "set", key: "tools.approvalMode", value: "write" });
  expect(controller.saving).toBe(true);
  const requestsBeforeReload = harness.requests.length;
  await controller.load("local", "native");
  expect(controller.saving).toBe(true);
  expect(harness.requests).toHaveLength(requestsBeforeReload);
  harness.hold(null);
  harness.response({ ...snapshot, profile: "other", revision: "2" });
  await controller.load("remote", "other");
  expect(controller.saving).toBe(false);
  expect(await controller.apply("machine", { op: "set", key: "tools.approvalMode", value: "always-ask" })).toBe(true);
  gate.resolve(); expect(await saving).toBe(false);
  expect(controller.snapshot.profile).toBe("other");
  expect(controller.saving).toBe(false);
  expect(harness.requests.at(-1)).toMatchObject({ machineId: "remote", profile: "other", request: { action: "apply", expected: "2" } });
});

test("save failures preserve snapshots and native application errors are not successes", async () => {
  const harness = await controllerHarness();
  const controller = new harness.NativeSettingsController();
  const snapshot = { profile: "native", revision: "1", settings: [{ key: "tools.approvalMode", value: "yolo", value_type: "enum", portable: true, status: "applied" }] };
  harness.response(snapshot); await controller.load("local", "native");
  harness.fail("Settings changed; refresh before saving.");
  expect(await controller.apply("machine", { op: "set", key: "tools.approvalMode", value: "write" })).toBe(false);
  expect(controller.snapshot.revision).toBe("1");
  expect(controller.error).toBe("Settings changed; refresh before saving.");
  expect(controller.saving).toBe(false);
  harness.response({ ...snapshot, revision: "2", settings: [{ ...snapshot.settings[0], status: "incompatible", error: "Native validation or write failed; desired state is retained for retry." }] });
  expect(await controller.apply("machine", { op: "set", key: "tools.approvalMode", value: "write" })).toBe(false);
  expect(controller.snapshot.revision).toBe("2");
  expect(controller.error).toContain("desired state is retained");
  harness.response({ ...snapshot, revision: "3", settings: [{ ...snapshot.settings[0], value_type: "unsupported" }] });
  await controller.load("local", "native");
  const requests = harness.requests.length;
  expect(await controller.apply("machine", { op: "set", key: "tools.approvalMode", value: "write" })).toBe(false);
  expect(harness.requests).toHaveLength(requests);
});

async function pendingHarness() {
  const harness = await controllerHarness();
  const controller = new harness.NativeSettingsController();
  const setting = { key: "notifications.enabled", value: false, value_type: "boolean", portable: true, status: "applied" };
  harness.response({ profile: "native", revision: "1", settings: [setting] });
  await controller.load("local", "native");
  const reads = () => harness.requests.filter((request: { request?: { action?: string } }) => request.request?.action === "settings").length;
  const settle = async () => { for (let index = 0; index < 8; index++) { harness.flush(); await Promise.resolve(); } };
  const pending = { profile: "native", revision: "2", settings: [{ ...setting, value: true, status: "pending" }] };
  return { harness, controller, setting, reads, settle, pending };
}

test("an accepted pending save reloads when its own setting finishes, even while other work in the profile stays pending", async () => {
  const { harness, controller, setting, reads, settle, pending } = await pendingHarness();
  harness.publishSync("local", { group_id: null, pending_profiles: ["native"], pending_keys: ["native:other"], application_errors: {} });
  harness.response(pending);
  expect(await controller.apply("machine", { op: "set", key: "notifications.enabled", value: true })).toBe(true);
  expect(controller.error).toBe("");
  expect(harness.preferenceWatchers()).toBe(1);
  // The read right after subscribing has run; still pending.
  await settle();
  expect(harness.preferenceWatchers()).toBe(1);
  const before = reads();
  harness.publishSync("local", { group_id: null, pending_profiles: ["native"], pending_keys: ["native:other", "native:notifications.enabled"], application_errors: {} });
  await settle();
  // Another profile's change does not concern this editor.
  harness.publishSync("local", { group_id: null, pending_profiles: ["native", "other"], pending_keys: ["native:other", "native:notifications.enabled", "other:x"], application_errors: { "other:x": "failed" } });
  await settle();
  expect(reads()).toBe(before + 1);
  // This key finishes while `native:other` keeps the profile pending.
  harness.response({ profile: "native", revision: "3", settings: [{ ...setting, value: true, status: "applied" }] });
  harness.publishSync("local", { group_id: null, pending_profiles: ["native", "other"], pending_keys: ["native:other", "other:x"], application_errors: { "other:x": "failed" } });
  await settle();
  expect(reads()).toBe(before + 2);
  expect(controller.snapshot.settings[0].status).toBe("applied");
  expect(harness.preferenceWatchers()).toBe(0);
});

test("a background application failure shows as incompatible with its error", async () => {
  const { harness, controller, setting, settle, pending } = await pendingHarness();
  harness.publishSync("local", { group_id: null, pending_profiles: ["native"], application_errors: {} });
  harness.response(pending);
  expect(await controller.apply("machine", { op: "set", key: "notifications.enabled", value: true })).toBe(true);
  await settle();
  harness.response({ profile: "native", revision: "3", settings: [{ ...setting, value: true, status: "incompatible", error: "Native validation failed." }] });
  harness.publishSync("local", { group_id: null, pending_profiles: ["native"], application_errors: { "native:notifications.enabled": "Native validation failed." } });
  await settle();
  expect(controller.snapshot.settings[0].status).toBe("incompatible");
  expect(controller.error).toBe("Native validation failed.");
  expect(harness.preferenceWatchers()).toBe(0);
});

test("an application finished before the first watcher flush is still observed", async () => {
  const { harness, controller, setting, settle, pending } = await pendingHarness();
  harness.publishSync("local", { group_id: null, pending_profiles: ["native"], pending_keys: ["native:notifications.enabled"], application_errors: {} });
  harness.response(pending);
  expect(await controller.apply("machine", { op: "set", key: "notifications.enabled", value: true })).toBe(true);
  // The read after subscribing saw it pending; it completes and is published before any effect flush.
  harness.response({ profile: "native", revision: "3", settings: [{ ...setting, value: true, status: "applied" }] });
  harness.publishSync("local", { group_id: null, pending_profiles: [], pending_keys: [], application_errors: {} });
  await settle();
  expect(controller.snapshot.settings[0].status).toBe("applied");
  expect(harness.preferenceWatchers()).toBe(0);
});

test("disposal and target changes release a pending application's preferences watch without server events", async () => {
  const { harness, controller, setting, settle, pending } = await pendingHarness();
  harness.publishSync("local", { group_id: null, pending_profiles: ["native"], application_errors: {} });
  harness.response(pending);
  expect(await controller.apply("machine", { op: "set", key: "notifications.enabled", value: true })).toBe(true);
  await settle();
  expect(harness.preferenceWatchers()).toBe(1);
  controller.dispose();
  expect(harness.preferenceWatchers()).toBe(0);
  harness.response({ profile: "native", revision: "1", settings: [setting] });
  await controller.load("local", "native");
  harness.response(pending);
  expect(await controller.apply("machine", { op: "set", key: "notifications.enabled", value: true })).toBe(true);
  await settle();
  expect(harness.preferenceWatchers()).toBe(1);
  harness.response({ profile: "other", revision: "1", settings: [setting] });
  await controller.load("local", "other");
  expect(harness.preferenceWatchers()).toBe(0);
});

const toolReportSetting = { key: "dev.autoqaConsent", value_type: "enum", choices: ["granted", "denied", "unset"], default: "unset", portable: true, status: "applied", source: "default", machine_override: false, global_override: false, candidates: [] };

async function toolReportHarness(ids: string[], previous: string) {
  const harness = await controllerHarness();
  harness.response({ profile: "native", revision: "1", settings: [{ ...toolReportSetting, value: previous }] });
  const mounted = harness.toolReport(ids);
  const settle = async () => { for (let index = 0; index < 8; index++) { harness.flush(); await Promise.resolve(); } };
  await settle();
  expect(mounted.api().snapshot()).toMatchObject({ selection: previous, disabled: false });
  return { harness, mounted, settle };
}

test("tool-report saves the server accepted report saved on one and on all machines", async () => {
  // An accepted save keeps the previous effective value until OMP applies it in the background;
  // a default-valued save may also be elided from the native file once applied.
  const accepted = (previous: string, value: string) => ({ ...toolReportSetting, value: previous, machine: value, machine_override: true, source: "machine", status: "pending" });
  const elided = (_previous: string, value: string) => ({ ...toolReportSetting, value: null, machine: value, machine_override: true, source: "machine", status: "applied" });
  const cases = [["unset", "granted", accepted], ["granted", "denied", accepted], ["granted", "unset", accepted], ["denied", "unset", elided]] as const;
  for (const machines of [["one"], ["one", "two"]]) for (const [previous, value, response] of cases) {
    const ids = machines.map(id => `tool-report-${id}-${machines.length}-${previous}-${value}-${response.name}`);
    const { harness, mounted, settle } = await toolReportHarness(ids, previous);
    try {
      harness.response({ profile: "native", revision: "2", settings: [response(previous, value)] });
      await mounted.api().choose(value); await settle();
      const snapshot = mounted.api().snapshot();
      expect(snapshot.results.map((result: { id: string; status: string }) => [result.id, result.status])).toEqual(ids.map(id => [id, "saved"]));
      expect(snapshot).toMatchObject({ selection: value, saveError: "" });
      expect(snapshot.problems).toEqual(ids.map(() => ""));
    } finally { mounted.dispose(); }
  }
});

test("a tool-report save the native runtime rejects reports the server's reason", async () => {
  const ids = ["tool-report-rejected-a", "tool-report-rejected-b"];
  const { harness, mounted, settle } = await toolReportHarness(ids, "unset");
  try {
    harness.response({ profile: "native", revision: "2", settings: [{ ...toolReportSetting, value: "unset", machine: "granted", machine_override: true, source: "machine", status: "incompatible", error: "Native validation failed." }] });
    await mounted.api().choose("granted"); await settle();
    const snapshot = mounted.api().snapshot();
    expect(snapshot.results.map((result: { status: string; message: string }) => [result.status, result.message])).toEqual(ids.map(() => ["failed", "Native validation failed."]));
    expect(snapshot).toMatchObject({ selection: "unset", saveError: `${ids.join(", ")}: Native validation failed.` });
  } finally { mounted.dispose(); }
});

test("approval selectors restore the applied choice after a failed save", async () => {
  const harness = await controllerHarness();
  const setting = { key: "tools.approvalMode", value: "yolo", default: "yolo", value_type: "enum", choices: ["always-ask", "write", "yolo"], portable: true, status: "applied", machine_override: false, global_override: false };
  harness.response({ profile: "native", revision: "1", settings: [setting] });
  const mounted = harness.approval({ machineId: "local", profile: "native", fleet: false });
  try {
    harness.flush(); await Promise.resolve(); await Promise.resolve(); harness.flush();
    const approval = mounted.api();
    expect(approval.snapshot()).toMatchObject({ selection: "yolo", blocked: false });
    harness.fail("Settings changed; refresh before saving.");
    await approval.choose("write"); harness.flush();
    expect(approval.snapshot()).toMatchObject({ selection: "yolo", error: "Settings changed; refresh before saving." });
    harness.response({ profile: "native", revision: "2", settings: [{ ...setting, value: "write", machine_override: true }] });
    await approval.choose("write"); harness.flush();
    expect(approval.snapshot().selection).toBe("write");
  } finally { mounted.dispose(); }
});

test("new executable values require confirmation and remote rows never submit them", async () => {
  const harness = await controllerHarness();
  const controller = new harness.NativeSettingsController();
  const setting = { key: "feature.reference", value: "safe", value_type: "string", portable: true, choices: [], candidates: [], status: "applied", requires_trust: false };
  harness.response({ profile: "native", revision: "1", settings: [setting] });
  await controller.load("local", "native");
  harness.trust(false);
  const before = harness.requests.length;
  expect(await controller.apply("machine", { op: "set", key: setting.key, value: "!run-command" })).toBe(false);
  expect(harness.requests).toHaveLength(before);
  expect(harness.confirmations).toHaveLength(1);
  harness.trust(true);
  expect(await controller.apply("machine", { op: "set", key: setting.key, value: "!run-command" })).toBe(true);
  expect(harness.requests.at(-1).request.trust).toBe(true);
  const writes: unknown[] = [];
  const mounted = harness.row({ setting, local: false, save: async (value: unknown) => { writes.push(value); return true; }, resolve: async () => false });
  try {
    harness.flush();
    const row = mounted.api();
    row.edit("!run-command"); await row.submit(); harness.flush();
    expect(writes).toHaveLength(0);
    expect(row.snapshot().error).toContain("execution machine");
  } finally { mounted.dispose(); }
});

test("generation saves preserve unrelated drafts and keep failed edits retryable", async () => {
  const harness = await controllerHarness();
  const settings = ["temperature", "topP"].map(key => ({ key, value_type: "number", value: 0.5, default: -1, portable: true, status: "applied", candidates: [], machine_override: false, global_override: false }));
  harness.response({ profile: "native", revision: "1", settings });
  const mounted = harness.generation({ machineId: "local", profile: "native", fleet: false });
  try {
    harness.flush(); await Promise.resolve(); await Promise.resolve(); harness.flush();
    const generation = mounted.api();
    generation.edit("temperature", 0.2);
    generation.edit("topP", 0.9);
    harness.response({ profile: "native", revision: "2", settings: settings.map(setting => ({ ...setting, value: setting.key === "temperature" ? 0.2 : setting.value })) });
    await generation.save("temperature"); harness.flush();
    expect(generation.snapshot().drafts).toEqual({ temperature: 0.2, topP: 0.9 });
    harness.fail("Native settings validation or persistence failed.");
    await generation.save("topP"); harness.flush();
    expect(generation.snapshot()).toMatchObject({ drafts: { topP: 0.9 }, error: "Native settings validation or persistence failed." });
  } finally { mounted.dispose(); }
});

test("an Apply reply that arrives after disposal starts no follower and no reload", async () => {
  const { harness, controller, reads, settle, pending } = await pendingHarness();
  harness.publishSync("local", { group_id: null, pending_profiles: ["native"], pending_keys: ["native:notifications.enabled"], application_errors: {} });
  const gate = Promise.withResolvers<void>();
  harness.hold(gate.promise);
  harness.response(pending);
  const applying = controller.apply("machine", { op: "set", key: "notifications.enabled", value: true });
  await Promise.resolve();
  controller.dispose();
  const before = reads();
  gate.resolve();
  harness.hold(null);
  expect(await applying).toBe(false);
  await settle();
  harness.publishSync("local", { group_id: null, pending_profiles: [], pending_keys: [], application_errors: {} });
  await settle();
  expect(harness.preferenceWatchers()).toBe(0);
  expect(reads()).toBe(before);
  expect(controller.saving).toBe(false);
});
