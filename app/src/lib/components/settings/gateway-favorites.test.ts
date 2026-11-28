import { expect, test } from "bun:test";
import { compileModule } from "svelte/compiler";
import { readFile } from "node:fs/promises";
import type { PolicyScope } from "@melonsmasher/noli-contracts";
import { favoriteField } from "../gateway/policy-form";

type Policy = { favorite_models?: Record<string, boolean>; models: Record<string, unknown>; accounts: Record<string, unknown>; roles: Record<string, unknown>; schedule: string };
type Document = { revision: number; scope: PolicyScope; policy: Policy; fleet_policy: Policy; overrides: { field: string }[] };
type Request = { op: string; scope: PolicyScope; expected?: number; edit?: { action: string; field: string; value?: unknown } };
const id = "vendor/model~preview";
const fleetPolicy = (favorite: boolean): Policy => ({ favorite_models: { [id]: favorite }, models: {}, accounts: {}, roles: {}, schedule: "balanced" });
const document = (scope: PolicyScope, favorite: boolean, fleetFavorite = favorite, overridden = false): Document => ({
  revision: 1, scope, policy: fleetPolicy(favorite), fleet_policy: fleetPolicy(fleetFavorite), overrides: overridden ? [{ field: `/${favoriteField(id)}` }] : [],
});
const accounts = [
  { id: "openai-account", provider: "openai", provider_label: "OpenAI", enabled: true, models: [], synced: { kind: "fleet" }, status: { status: "ready" } },
  { id: "anthropic-account", provider: "anthropic", provider_label: "Anthropic", enabled: true, models: [], synced: { kind: "fleet" }, status: { status: "ready" } },
];
const sharedModel = {
  id, name: "Shared model", provider_label: "Shared", context: 128000, modalities: [], reasoning_levels: [], enabled: false, status: "Not available: disabled",
  sources: [
    { account_id: "openai-account", provider: "openai", enabled: false, available: false },
    { account_id: "anthropic-account", provider: "anthropic", enabled: false, available: false },
  ],
};

/** Compile the actual scoped policy loader, editor and list derivations. */
async function settingsHarness(initial: Document, onCall?: (machine: string, request: Request) => Promise<unknown> | undefined) {
  const source = await readFile(new URL("./GatewaySettings.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  const machineId = $derived(");
  const end = source.indexOf("  async function setModel(", start);
  expect(start).toBeGreaterThan(0); expect(end).toBeGreaterThan(start);
  const code = `
    import { tick, untrack } from "svelte";
    import { favoriteField, matchesScope, pickerIds, scopeKey, ScopedRequests } from ${JSON.stringify(new URL("../gateway/policy-form.ts", import.meta.url).href)};
    export function mount(seed, call) {
      let api;
      const dispose = $effect.root(() => {
        const state = $state(seed);
        const scope = state.scope;
        const mode = "routing", providerPage = "models", routingPage = "roles";
        const fleetPolicy = $derived(scope.fleet);
        const policyMachineId = $derived(scope.machineId), policyConnected = $derived(state.online);
        let limit = $state(30);
        let expandedModel = $state(null);
        const retired = () => false;
        const status = () => ({ tone: "ok" });
        const canReconnect = () => false;
        const store = { isConnected() { return state.online; } };
        const gatewayFor = machine => ({
          accounts: ${JSON.stringify(accounts)},
          policy: null, watch() { return () => {}; }, call(request) { return call(machine, request); },
        });
        const prefs = { hidden: {}, order: {}, sort: "custom", sorted(profile, options) { return options; }, isHidden() { return false; } };
        // The settings clock is irrelevant to favorites; never schedule real timers.
        const window = { document: { activeElement: null, body: {}, getElementById() { return null; } }, setInterval() { return 0; }, clearInterval() {} };
        class UiError extends Error {}
        ${source.slice(start, end).replace("const tabId = $props.id();", "const tabId = 'favorite-settings';")}
        api = {
          snapshot() { return { policy, models, displayed, saving, loading, overridden: [...overridden], error }; },
          toggle(model) { return edit(favoriteField(model), !(policy?.favorite_models?.[model] ?? false)); },
          edit, reload: load, disabled: fieldDisabled,
          inherit(model) { return edit(favoriteField(model), null, "inherit"); },
          filter(value) { filter = value; },
          provider(value) { selectedProvider = value; },
          select(machine, fleet) { scope.machineId = machine; scope.fleet = fleet; },
          offline(value) { state.online = !value; },
        };
      });
      return { api: () => api, dispose };
    }
  `;
  const javascript = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(code);
  const compiled = compileModule(javascript, { filename: "gateway-favorites.svelte.js", generate: "client", dev: false }).js.code;
  const internal = new URL("../../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  // This test intentionally loads the client runtime used by the generated rune module, not Bun’s server Svelte entry.
  const { flush } = await import(internal);
  // Rune code is compiled from the current component, so this module URL is runtime-generated.
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const documents: Record<string, Document> = { "one/fleet": initial };
  const requests: { machine: string; request: Request }[] = [];
  documents[`one/${initial.scope.scope}`] = initial;
  const mounted = module.mount({ online: true, scope: { machineId: "one", fleet: initial.scope.scope === "fleet", settings: null, models() { return []; } } }, async (machine: string, request: Request) => {
    requests.push({ machine, request });
    const override = onCall?.(machine, request);
    if (override) return override;
    if (request.op === "catalog.list") return [sharedModel];
    const doc = documents[`${machine}/${request.scope.scope}`]!;
    if (request.op === "policy.get") return doc;
    expect(request.op).toBe("policy.set"); expect(doc).toBeDefined();
    const favorite = request.edit!.action === "inherit" ? doc.fleet_policy.favorite_models?.[id] ?? false : request.edit!.value;
    const next = { ...doc, revision: doc.revision + 1, policy: { ...doc.policy, favorite_models: { ...doc.policy.favorite_models, [id]: favorite as boolean } }, overrides: request.scope.scope === "fleet" || request.edit!.action === "inherit" ? [] : [{ field: `/${request.edit!.field}` }] };
    documents[`${machine}/${request.scope.scope}`] = next;
    return next;
  });
  const settle = async () => { for (let step = 0; step < 8; step++) { await Promise.resolve(); flush(); } };
  flush(); await settle();
  return { api: mounted.api(), dispose: mounted.dispose, requests, documents, settle, flush };
}

test("favorites filter follows signed edits across providers without granting availability", async () => {
  const mounted = await settingsHarness(document({ scope: "fleet" }, false));
  try {
    expect(mounted.api.snapshot().displayed.map((model: { id: string }) => model.id)).toEqual([id]);
    mounted.api.filter("favorites"); mounted.flush();
    expect(mounted.api.snapshot().displayed).toEqual([]);
    mounted.api.filter("all"); mounted.flush();
    await mounted.api.toggle(id); await mounted.settle();
    expect(mounted.requests.filter(call => call.request.op === "policy.set")).toEqual([{ machine: "one", request: { op: "policy.set", expected: 1, scope: { scope: "fleet" }, edit: { action: "set", field: "favorite_models/vendor~1model~0preview", value: true } } }]);
    expect(mounted.api.snapshot().policy.models).toEqual({});
    expect(mounted.api.snapshot().models[0].enabled).toBe(false);
    mounted.api.filter("favorites"); mounted.flush();
    expect(mounted.api.snapshot().displayed.map((model: { id: string }) => model.id)).toEqual([id]);
    mounted.api.provider("openai"); mounted.flush(); mounted.api.filter("favorites"); mounted.flush();
    expect(mounted.api.snapshot().displayed.map((model: { id: string }) => model.id)).toEqual([id]);
    expect(mounted.api.snapshot().policy.favorite_models).toEqual({ [id]: true });
  } finally { mounted.dispose(); }
});

test("machine false overrides a fleet favorite and reset inherits the current fleet value", async () => {
  const mounted = await settingsHarness(document({ scope: "this_machine" }, true, true));
  try {
    await mounted.api.toggle(id); await mounted.settle();
    expect(mounted.requests.filter(call => call.request.op === "policy.set")[0]).toEqual({ machine: "one", request: { op: "policy.set", expected: 1, scope: { scope: "this_machine" }, edit: { action: "set", field: favoriteField(id), value: false } } });
    expect(mounted.api.snapshot().overridden).toEqual([favoriteField(id)]);
    mounted.api.filter("favorites"); mounted.flush();
    expect(mounted.api.snapshot().displayed).toEqual([]);
    mounted.documents["one/this_machine"]!.fleet_policy = fleetPolicy(false);
    await mounted.api.inherit(id); await mounted.settle();
    expect(mounted.requests.filter(call => call.request.op === "policy.set")[1]).toEqual({ machine: "one", request: { op: "policy.set", expected: 2, scope: { scope: "this_machine" }, edit: { action: "inherit", field: favoriteField(id) } } });
    expect(mounted.api.snapshot().overridden).toEqual([]);
    expect(mounted.api.snapshot().policy.favorite_models[id]).toBe(false);
    mounted.documents["one/this_machine"]!.fleet_policy = fleetPolicy(true);
    await mounted.api.inherit(id); await mounted.settle();
    expect(mounted.api.snapshot().policy.favorite_models[id]).toBe(true);
    expect(mounted.api.snapshot().displayed.map((model: { id: string }) => model.id)).toEqual([id]);
  } finally { mounted.dispose(); }
});

test("failed signed edits leave the favorite filter and scoped policy unchanged", async () => {
  const mounted = await settingsHarness(document({ scope: "fleet" }, false), (_machine, request) => request.op === "policy.set" ? Promise.reject(new Error("Favorite was not saved")) : undefined);
  try {
    mounted.api.filter("favorites"); mounted.flush();
    await mounted.api.toggle(id); await mounted.settle();
    expect(mounted.api.snapshot().policy.favorite_models[id]).toBe(false);
    expect(mounted.api.snapshot().displayed).toEqual([]);
    expect(mounted.api.snapshot().error).toBe("Favorite was not saved");
    expect(mounted.api.snapshot().saving).toBe(false);
  } finally { mounted.dispose(); }
});

test("scope changes clear prior favorite documents including returning to the same machine before reload", async () => {
  const pending = Promise.withResolvers<Document>();
  let block = false;
  const mounted = await settingsHarness(document({ scope: "fleet" }, true), (_machine, request) => block && request.op === "policy.get" ? pending.promise : undefined);
  try {
    mounted.documents["one/this_machine"] = document({ scope: "this_machine" }, false, true, true);
    mounted.api.select("one", false); await mounted.settle();
    mounted.api.filter("favorites"); mounted.flush();
    expect(mounted.api.snapshot().displayed).toEqual([]);
    block = true;
    mounted.api.select("one", true); mounted.flush();
    expect(mounted.api.snapshot().policy).toBeNull(); expect(mounted.api.snapshot().models).toEqual([]);
    pending.resolve(document({ scope: "fleet" }, false)); await mounted.settle();
    mounted.api.filter("favorites"); mounted.flush();
    expect(mounted.api.snapshot().displayed).toEqual([]);
  } finally { mounted.dispose(); }
});

test("stale favorite saves cannot replace a different machine or an ABA-returned document", async () => {
  const pending = Promise.withResolvers<Document>();
  const mounted = await settingsHarness(document({ scope: "fleet" }, false), (_machine, request) => request.op === "policy.set" ? pending.promise : undefined);
  try {
    const save = mounted.api.toggle(id);
    expect(mounted.api.snapshot().saving).toBe(true);
    await mounted.api.toggle(id);
    expect(mounted.requests.filter(call => call.request.op === "policy.set")).toHaveLength(1);
    mounted.documents["two/fleet"] = document({ scope: "fleet" }, false);
    mounted.api.select("two", true); await mounted.settle();
    expect(mounted.api.snapshot().policy.favorite_models[id]).toBe(false);
    mounted.api.select("one", true); await mounted.settle();
    pending.resolve({ ...document({ scope: "fleet" }, true), revision: 9 });
    await save; await mounted.settle();
    expect(mounted.api.snapshot().policy.favorite_models[id]).toBe(false);
    expect(mounted.api.snapshot().saving).toBe(false);
    mounted.api.offline(true); mounted.flush();
    expect(mounted.api.snapshot().policy).toBeNull();
    await mounted.api.toggle(id); await mounted.api.inherit(id);
    expect(mounted.requests.filter(call => call.request.op === "policy.set")).toHaveLength(1);
  } finally { mounted.dispose(); }
});

test("different fields stay interactive and serialize against acknowledged revisions", async () => {
  const first = Promise.withResolvers<Document>();
  const second = Promise.withResolvers<Document>();
  let writes = 0;
  const initial = document({ scope: "fleet" }, false);
  const mounted = await settingsHarness(initial, (_machine, request) => request.op === "policy.set" ? (++writes === 1 ? first.promise : second.promise) : undefined);
  try {
    const favorite = mounted.api.toggle(id);
    await mounted.settle();
    expect(mounted.api.disabled(favoriteField(id))).toBe(true);
    expect(mounted.api.disabled("schedule")).toBe(false);
    const schedule = mounted.api.edit("schedule", "fastest");
    await mounted.settle();
    expect(writes).toBe(1);
    expect(mounted.api.snapshot().policy.schedule).toBe("fastest");
    first.resolve({ ...initial, revision: 2, policy: fleetPolicy(true) });
    await favorite; await mounted.settle();
    expect(mounted.api.snapshot().policy.schedule).toBe("fastest");
    expect(mounted.api.disabled(favoriteField(id))).toBe(false);
    expect(mounted.api.disabled("schedule")).toBe(true);
    const requests = mounted.requests.filter(call => call.request.op === "policy.set");
    expect(requests.map(call => call.request.expected)).toEqual([1, 2]);
    second.resolve({ ...initial, revision: 3, policy: { ...fleetPolicy(true), schedule: "fastest" } });
    await schedule; await mounted.settle();
    expect(mounted.api.snapshot().policy.schedule).toBe("fastest");
    expect(mounted.api.snapshot().policy.favorite_models[id]).toBe(true);
    expect(mounted.api.snapshot().saving).toBe(false);
  } finally { mounted.dispose(); }
});

test("failed pending choices roll back and release their own field", async () => {
  const rejected = Promise.withResolvers<Document>();
  const mounted = await settingsHarness(document({ scope: "fleet" }, false), (_machine, request) => request.op === "policy.set" ? rejected.promise : undefined);
  try {
    const save = mounted.api.toggle(id);
    await mounted.settle();
    expect(mounted.api.snapshot().policy.favorite_models[id]).toBe(true);
    rejected.reject(new Error("Save rejected"));
    await save; await mounted.settle();
    expect(mounted.api.snapshot().policy.favorite_models[id]).toBe(false);
    expect(mounted.api.disabled(favoriteField(id))).toBe(false);
    expect(mounted.api.snapshot().error).toBe("Save rejected");
  } finally { mounted.dispose(); }
});

test("queued fields cannot leak across a machine ABA scope change", async () => {
  const pending = Promise.withResolvers<Document>();
  let writes = 0;
  const mounted = await settingsHarness(document({ scope: "fleet" }, false), (_machine, request) => request.op === "policy.set" ? (++writes, pending.promise) : undefined);
  try {
    const first = mounted.api.toggle(id);
    await mounted.settle();
    const queued = mounted.api.edit("schedule", "fastest");
    mounted.documents["two/fleet"] = document({ scope: "fleet" }, false);
    mounted.api.select("two", true); await mounted.settle();
    mounted.api.select("one", true); await mounted.settle();
    pending.resolve({ ...document({ scope: "fleet" }, true), revision: 9 });
    await Promise.all([first, queued]); await mounted.settle();
    expect(writes).toBe(1);
    expect(mounted.api.snapshot().policy.schedule).toBe("balanced");
    expect(mounted.api.snapshot().policy.favorite_models[id]).toBe(false);
    expect(mounted.api.snapshot().saving).toBe(false);
  } finally { mounted.dispose(); }
});

test("a field changed during background refresh waits for its new acknowledged revision", async () => {
  const refreshed = Promise.withResolvers<Document>();
  const written = Promise.withResolvers<Document>();
  let refreshing = false;
  const initial = document({ scope: "fleet" }, false);
  const mounted = await settingsHarness(initial, (_machine, request) => {
    if (refreshing && request.op === "policy.get") return refreshed.promise;
    if (request.op === "policy.set") return written.promise;
  });
  try {
    refreshing = true;
    const reload = mounted.api.reload();
    await mounted.settle();
    expect(mounted.api.snapshot().loading).toBe(true);
    expect(mounted.api.disabled(favoriteField(id))).toBe(false);
    const save = mounted.api.toggle(id);
    await mounted.settle();
    expect(mounted.api.snapshot().policy.favorite_models[id]).toBe(true);
    expect(mounted.requests.filter(call => call.request.op === "policy.set")).toEqual([]);
    refreshed.resolve({ ...initial, revision: 7 });
    await reload; await mounted.settle();
    expect(mounted.requests.filter(call => call.request.op === "policy.set")[0]?.request.expected).toBe(7);
    written.resolve({ ...initial, revision: 8, policy: fleetPolicy(true) });
    await save; await mounted.settle();
    expect(mounted.api.snapshot().policy.favorite_models[id]).toBe(true);
    expect(mounted.api.snapshot().saving).toBe(false);
  } finally { mounted.dispose(); }
});

test("pending favorites preserve model IDs that overlap object prototype keys", async () => {
  const pending = Promise.withResolvers<Document>();
  const initial = document({ scope: "fleet" }, false);
  const mounted = await settingsHarness(initial, (_machine, request) => request.op === "policy.set" ? pending.promise : undefined);
  try {
    const save = mounted.api.edit(favoriteField("__proto__"), true);
    await mounted.settle();
    expect(Object.hasOwn(mounted.api.snapshot().policy.favorite_models, "__proto__")).toBe(true);
    expect(mounted.api.snapshot().policy.favorite_models["__proto__"]).toBe(true);
    pending.resolve({ ...initial, revision: 2, policy: { ...initial.policy, favorite_models: Object.fromEntries([["__proto__", true]]) } });
    await save; await mounted.settle();
    expect(mounted.api.snapshot().policy.favorite_models["__proto__"]).toBe(true);
  } finally { mounted.dispose(); }
});
