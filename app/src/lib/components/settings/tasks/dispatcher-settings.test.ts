import { expect, test } from "bun:test";
import { compileModule } from "svelte/compiler";
import { readFile } from "node:fs/promises";
import type { PreferenceChange, PreferenceScope, TaskDispatcherPolicy } from "@melonsmasher/noli-contracts";

const initialPolicy = (model: string | null = null, enabled = false): TaskDispatcherPolicy => ({
  enabled, model, assignment: { mode: "unassigned" }, required_labels: [], excluded_labels: [], milestone_id: null,
  max_concurrent: 2, max_workspaces: 3, max_starts_per_day: 10, daily_usd_micros: 5_000_000,
  attempt_usd_micros: 1_000_000, model_daily_usd_micros: {},
});
type Mutation = { scope: PreferenceScope; key: { field: string; repository: string }; change: PreferenceChange };

/** Execute the component's real rune script with only its transport and DOM boundary replaced. */
async function harness(seed = initialPolicy(), deferred?: Promise<"ok">) {
  const source = await readFile(new URL("../TaskDispatcherSettings.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  let policy = $state");
  const end = source.indexOf("</script>", start);
  expect(start).toBeGreaterThan(0);
  const code = `
    import { tick, untrack } from "svelte";
    export function mount(seed, mutate, calls) {
      let api;
      const dispose = $effect.root(() => {
        const machineId = "one", projectId = "project", repositoryKey = "git.example/org/repo";
        let expanded = $state(false);
        const name = "Repo", path = repositoryKey;
        const settingsScope = $state({ target: "one", preferenceScope: "this_machine", busy: false });
        const store = $state({
          servers: { one: { generation: 1, info: { server_id: "server", forges: [{ origin: { id: "origin" }, accounts: [{ id: "account", state: "ready", authorization_generation: 1 }] }] }, projects: { project: { repository: { origin: "origin", stable: "repo" } } } } },
          preferences: { one: { sync: { group_id: "fleet" }, entries: [] } },
          isConnected() { return true; }, preferencesCurrent() { return true; }, watchPreferences() { return () => {}; }, machineLabel() { return "One"; },
          applyPreferences(machine, scope, changes, context, owns) { return mutate(scope, changes[0], owns); }
        });
        const onexpand = () => expanded = true, oncollapse = () => expanded = false;
        const clientCall = async (machine, request) => request.command === "tasks.dispatcher" ? { result: { policy: seed } } : { result: { op: "cache_context", result: { account: "account" } } };
        const gatewayFor = () => ({ call: async () => [{ id: "native/model", name: "Model", enabled: true }] });
        const readForgeIssues = () => {};
        class IssueReader {
          reset() {}
          async read(key, request) { calls.push(request.kind); return { snapshot: { data: { type: "metadata", value: { items: [{ id: request.kind, name: request.kind === "labels" ? "ready" : "Choice" }], next_page: null } } } }; }
        }
        ${source.slice(start, end)}
        api = {
          toggle, save, cancel,
          model(value) { policy.model = value; },
          labels(required, excluded) { policy.required_labels = required; policy.excluded_labels = excluded; },
          capacity(value) { policy.max_concurrent = value; },
          assignment(value, id) { assignment = value; assignee = id; },
          expand() { expanded = true; },
          scope(value) { settingsScope.target = value; settingsScope.preferenceScope = value === "all" ? "fleet" : "this_machine"; },
          generation() { store.servers.one.generation++; },
          snapshot() { return { policy: $state.snapshot(policy), savedPolicy: $state.snapshot(savedPolicy), dirty, expanded, prompt, validation, saving, success, summary, metadata: $state.snapshot(metadata) }; }
        };
      });
      return { api: () => api, dispose };
    }
  `;
  const javascript = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(code);
  const compiled = compileModule(javascript, { filename: "dispatcher-settings.svelte.js", generate: "client", dev: false }).js.code;
  const internal = new URL("../../../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  // The compiled client rune module must share its client runtime, not Bun's server Svelte entry.
  const { flush } = await import(internal);
  // The tested component script is compiled at runtime; its data URL cannot be a static import.
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const mutations: Mutation[] = [];
  const metadataCalls: string[] = [];
  const mounted = module.mount(seed, async (scope: PreferenceScope, mutation: Omit<Mutation, "scope">, owns: () => boolean) => {
    mutations.push({ scope, ...mutation });
    if (deferred) await deferred;
    return owns() ? "ok" : null;
  }, metadataCalls);
  const settle = async () => { for (let step = 0; step < 16; step++) { await Promise.resolve(); flush(); } };
  flush(); await settle();
  return { api: mounted.api(), dispose: mounted.dispose, mutations, metadataCalls, settle };
}

test("enabling without a model opens the editor without saving; model selection saves the full policy", async () => {
  const h = await harness();
  try {
    await h.api.toggle(true); await h.settle();
    expect(h.mutations).toHaveLength(0);
    expect(h.api.snapshot()).toMatchObject({ expanded: true, prompt: true, dirty: true });
    h.api.save(); await h.settle();
    expect(h.api.snapshot().validation).toContain("Choose a model");
    h.api.model("native/model"); h.api.save(); await h.settle();
    expect(h.mutations).toHaveLength(1);
    expect(h.mutations[0]).toMatchObject({ scope: "this_machine", key: { field: "task_dispatcher", repository: "git.example/org/repo" }, change: { mode: "set", value: { field: "task_dispatcher", value: { enabled: true, model: "native/model" } } } });
    expect(h.api.snapshot()).toMatchObject({ dirty: false, success: true });
    expect(h.metadataCalls).toEqual(["labels", "milestones", "assignees"]);
  } finally { h.dispose(); }
});

test("row toggles save immediately in the selected scope and never save unsaved editor limits", async () => {
  const h = await harness(initialPolicy("native/model", true));
  try {
    h.api.capacity(7);
    await h.api.toggle(false); await h.settle();
    expect(h.mutations[0]?.change).toMatchObject({ value: { value: { enabled: false, max_concurrent: 2 } } });
    h.api.scope("all"); await h.settle();
    await h.api.toggle(true); await h.settle();
    expect(h.mutations[1]?.scope).toBe("fleet");
  } finally { h.dispose(); }
});

test("filters validate conflicts and assignees; cancel restores the saved draft", async () => {
  const h = await harness(initialPolicy("native/model"));
  try {
    h.api.expand(); h.api.labels(["ready"], ["ready"]); h.api.save(); await h.settle();
    expect(h.mutations).toHaveLength(0);
    expect(h.api.snapshot().validation).toContain("both required and excluded");
    h.api.labels(["ready"], []); h.api.assignment("user", ""); h.api.save(); await h.settle();
    expect(h.api.snapshot().validation).toContain("Choose an assignee");
    h.api.cancel(); await h.settle();
    expect(h.api.snapshot()).toMatchObject({ dirty: false, expanded: false, policy: { required_labels: [], excluded_labels: [], assignment: { mode: "unassigned" } } });
  } finally { h.dispose(); }
});

test("a late save cannot publish into another scope acquisition", async () => {
  const pending = Promise.withResolvers<"ok">();
  const h = await harness(initialPolicy("native/model"), pending.promise);
  try {
    const toggle = h.api.toggle(true); await h.settle();
    expect(h.api.snapshot().saving).toBe(true);
    h.api.scope("all"); await h.settle();
    pending.resolve("ok"); await toggle; await h.settle();
    expect(h.api.snapshot()).toMatchObject({ saving: false, success: false, savedPolicy: { enabled: false } });
  } finally { h.dispose(); }
});

test("repository rows deduplicate Fleet, honor machine scope and consume repository deep links", async () => {
  const source = await readFile(new URL("../TasksSettings.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  const repositories = $derived.by");
  const end = source.indexOf("  const settings = $derived", start);
  expect(start).toBeGreaterThan(0);
  const code = `
    export function mount() {
      let api;
      const dispose = $effect.root(() => {
        const scope = $state({ target: "all", get fleet() { return this.target === "all"; }, get connectedIds() { return this.fleet ? ["one", "two"] : [this.target]; } });
        const store = $state({ settingsRepository: null, servers: {
          one: { projects: { a: { id: "a", name: "First", repository: { key: "host/repo", origin: "origin", stable: "repo" } }, no: { id: "no", name: "Not connected", repository: null } } },
          two: { projects: { b: { id: "b", name: "Duplicate", repository: { key: "host/repo", origin: "origin", stable: "repo" } }, c: { id: "c", name: "Other", repository: { key: "host/other", origin: "origin", stable: "other" } } } }
        } });
        ${source.slice(start, end)}
        api = {
          snapshot() { return { rows: repositories.map(value => [value.machineId, value.project.id]), expandedRepository, request: store.settingsRepository }; },
          request(machineId, projectId) { store.settingsRepository = { machineId, projectId }; },
          scope(target) { scope.target = target; },
          collapse() { expandedRepository = null; }
        };
      });
      return { api: () => api, dispose };
    }
  `;
  const javascript = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(code);
  const compiled = compileModule(javascript, { filename: "task-repository-rows.svelte.js", generate: "client", dev: false }).js.code;
  const internal = new URL("../../../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  // Use the client runtime shared by the dynamically compiled rune script, not Bun's server entry.
  const { flush } = await import(internal);
  // This generated module URL is selected at runtime from the current component source.
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const mounted = module.mount();
  const api = mounted.api();
  try {
    flush();
    expect(api.snapshot().rows).toEqual([["one", "a"], ["two", "c"]]);
    api.request("two", "b"); flush();
    expect(api.snapshot()).toMatchObject({ expandedRepository: "host/repo", request: null });
    api.collapse(); flush();
    expect(api.snapshot().expandedRepository).toBeNull();
    api.scope("two"); flush();
    expect(api.snapshot().rows).toEqual([["two", "b"], ["two", "c"]]);
    api.request("two", "c"); flush();
    expect(api.snapshot().expandedRepository).toBe(JSON.stringify(["two", "c"]));
  } finally { mounted.dispose(); }
});
