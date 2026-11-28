import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compileModule } from "svelte/compiler";
import { newChatSettings } from "../chat-defaults";
import { preferredBase } from "../remote-branch-preferences";

interface Held { kind: string; value?: unknown; resolve: (value: unknown) => void; reject: (reason: unknown) => void }

async function consumer() {
  const source = await readFile(new URL("TaskStart.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  let branches ="), end = source.indexOf("</script>", start);
  if (start < 0 || end < start) throw new Error("Missing task start consumer script");
  const requests: Held[] = [], opened: string[] = [];
  let recoveries = 0, started = 0;
  const hold = (kind: string, value?: unknown) => {
    const { promise, resolve, reject } = Promise.withResolvers<unknown>();
    requests.push({ kind, value, resolve, reject }); return promise;
  };
  const code = `export function mount(hold, helpers, callbacks) {
    let api;
    const dispose = $effect.root(() => {
      const { newChatSettings, preferredBase } = helpers;
      const machineId = "machine", projectId = "project", issue = { origin: "forge", account: "account", repository: { provider: "github", owner: "team", name: "repo" }, kind: "issue", resource: { type: "github", number: "1" } };
      let online = $state(true);
      const store = $state({ servers: { machine: { generation: 1, info: { server_id: "server", forges: [] } } }, settings: { machine: { omp: { default_profile: "default" } } }, projects: [], view: "tasks", isConnected: () => online, watchSettings: () => () => {}, listBranches: () => hold("branches"), openThread: (_machine, id) => { callbacks.open(id); return Promise.resolve(); } });
      const clientCall = (_machine, command) => hold("start", command);
      const startAttempt = undefined, onOpenThread = undefined;
      const onRecovery = callbacks.recover, onStarted = callbacks.started;
      ${source.slice(start, end)}
      api = { act, replace(kind) { if (kind === "server") store.servers.machine = { ...store.servers.machine }; else store.servers.machine.info.forges = []; }, disconnect() { online = false; }, state: () => ({ branches, base, busy, loading, error }) };
    });
    return { api: () => api, dispose };
  }`;
  // Preserve production's bare reload/connectivity reads before rune compilation.
  const js = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(code);
  const internal = new URL("../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const compiled = compileModule(js, { filename: "task-start-boundary.svelte.js", generate: "client", dev: false }).js.code;
  // Runtime-compiled runes must share the client runtime, not Bun's server entry.
  const { flush, tick } = await import(internal);
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const mounted = module.mount(hold, { newChatSettings, preferredBase }, { open: (id: string) => opened.push(id), recover: () => { recoveries++; }, started: () => { started++; return hold("onStarted"); } });
  async function settle() { for (let turn = 0; turn < 4; turn++) { flush(); await Promise.resolve(); await tick(); } flush(); }
  try { await settle(); } catch (reason) { mounted.dispose(); throw reason; }
  let disposed = false;
  return { api: mounted.api(), requests, opened, counts: () => ({ recoveries, started }), settle, dispose() { if (!disposed) { disposed = true; mounted.dispose(); } } };
}
const branches = { current: "refs/heads/main", branches: [{ name: "main", reference: "refs/heads/main", remote: false }] };
const attempt = { thread_created: true, association: { thread_id: "new-thread" } };

test("branch success, error and finally cannot affect a replacement Start owner or an unmounted one", async () => {
  for (const replacement of ["server", "forges", "unmount"] as const) for (const failure of [false, true]) {
    const c = await consumer();
    try {
      const old = c.requests[0]!;
      if (replacement === "unmount") c.dispose(); else { c.api.replace(replacement); await c.settle(); }
      if (failure) old.reject(new Error("obsolete branches")); else old.resolve(branches);
      await c.settle();
      expect(c.api.state().branches).toBeNull();
      expect(c.api.state().error).toBe("");
      expect(c.api.state().loading).toBe(true);
      if (replacement !== "unmount") {
        c.requests.at(-1)!.resolve(branches); await c.settle();
        expect(c.api.state().base).toBe("refs/heads/main");
        expect(c.api.state().loading).toBe(false);
      }
    } finally { c.dispose(); }
  }
});

test("held Start rejects obsolete attempts and failures without clearing a current Start's busy state", async () => {
  for (const replacement of ["server", "forges"] as const) for (const failure of [false, true]) {
    const c = await consumer();
    try {
      c.requests[0]!.resolve(branches); await c.settle();
      const pending = c.api.act(), old = c.requests.at(-1)!;
      expect(old.kind).toBe("start");
      expect(old.value).toMatchObject({ command: "tasks.start", request: { project_id: "project", base: "refs/heads/main", role: "writer" } });
      c.api.replace(replacement); await c.settle();
      c.requests.at(-1)!.resolve(branches); await c.settle();
      const current = c.api.act(), fresh = c.requests.at(-1)!;
      if (failure) old.reject(new Error("obsolete Start")); else old.resolve({ result: attempt });
      await pending; await c.settle();
      expect(c.counts()).toEqual({ recoveries: 0, started: 0 });
      expect(c.opened).toEqual([]);
      expect(c.api.state().busy).toBe(true);
      expect(c.api.state().error).toBe("");
      fresh.resolve({ result: attempt }); await c.settle();
      expect(c.counts().started).toBe(1);
      c.requests.at(-1)!.resolve(undefined); await current; await c.settle();
      expect(c.opened).toEqual(["new-thread"]);
      expect(c.api.state().busy).toBe(false);
    } finally { c.dispose(); }
  }
});

test("Start rechecks ownership after onStarted and exposes current failures through recovery", async () => {
  const c = await consumer();
  try {
    c.requests[0]!.resolve(branches); await c.settle();
    const pending = c.api.act(); c.requests.at(-1)!.resolve({ result: attempt }); await c.settle();
    const callback = c.requests.at(-1)!;
    expect(callback.kind).toBe("onStarted");
    c.api.replace("server"); await c.settle();
    callback.resolve(undefined); await pending; await c.settle();
    expect(c.opened).toEqual([]);
    c.requests.findLast(request => request.kind === "branches")!.resolve(branches); await c.settle();
    const failed = c.api.act(); c.requests.at(-1)!.reject(new Error("current Start failed")); await failed; await c.settle();
    expect(c.api.state().error).toBe("current Start failed");
    expect(c.counts().recoveries).toBe(1);
    expect(c.api.state().busy).toBe(false);
  } finally { c.dispose(); }
});

test("disconnect and unmount revoke pending Start navigation and recovery", async () => {
  for (const change of ["disconnect", "unmount"] as const) for (const failure of [false, true]) {
    const c = await consumer();
    try {
      c.requests[0]!.resolve(branches); await c.settle();
      const pending = c.api.act(), held = c.requests.at(-1)!;
      if (change === "unmount") c.dispose(); else { c.api.disconnect(); await c.settle(); }
      if (failure) held.reject(new Error("obsolete offline Start")); else held.resolve({ result: attempt });
      await pending; await c.settle();
      expect(c.opened).toEqual([]);
      expect(c.counts()).toEqual({ recoveries: 0, started: 0 });
      expect(c.api.state().error).toBe("");
    } finally { c.dispose(); }
  }
});
