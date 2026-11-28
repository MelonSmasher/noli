import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compileModule } from "svelte/compiler";
import type { UiCommand } from "@melonsmasher/noli-contracts";

interface Held {
  command: Extract<UiCommand, { command: "tasks.dispatcher" | "tasks.dispatcher_stop" | "tasks.dispatcher_resume" }>;
  resolve: (value: unknown) => void;
  reject: (reason: unknown) => void;
}

// Only native requests are held. The source fences, effects and controls are production code.
async function consumer() {
  const source = await readFile(new URL("TaskDispatcherStatus.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  let snapshot ="), end = source.indexOf("</script>", start);
  if (start < 0 || end < start) throw new Error("Missing dispatcher consumer script");
  const requests: Held[] = [];
  const code = `export function mount(send) {
    let api;
    const dispose = $effect.root(() => {
      const machineId = "machine", projectId = "project";
      let online = $state(true);
      const store = $state({ servers: { machine: { generation: 1, info: { server_id: "server", forges: [] }, projects: { project: { revision: 1 } } } }, preferences: {}, isConnected: () => online });
      const clientCall = send;
      ${source.slice(start, end)}
      api = { control, refresh() { revision++; }, replace(kind) {
        if (kind === "server") store.servers.machine = { ...store.servers.machine };
        else store.servers.machine.info.forges = [];
      }, disconnect() { online = false; }, state: () => ({ snapshot, error, busy, visible }) };
    });
    return { api: () => api, dispose };
  }`;
  // Preserve the production source reset dependency before rune compilation.
  const js = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(code);
  const internal = new URL("../../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const compiled = compileModule(js, { filename: "dispatcher-boundary.svelte.js", generate: "client", dev: false }).js.code;
  // Runtime-compiled effects must share the client runtime rather than Bun's server entry.
  const { flush, tick } = await import(internal);
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const mounted = module.mount((_machine: string, command: Held["command"]) => {
    const { promise, resolve, reject } = Promise.withResolvers<unknown>();
    requests.push({ command, resolve, reject });
    return promise;
  });
  async function settle() { for (let turn = 0; turn < 4; turn++) { flush(); await Promise.resolve(); await tick(); } flush(); }
  try { await settle(); } catch (reason) { mounted.dispose(); throw reason; }
  let disposed = false;
  return { api: mounted.api(), requests, settle, dispose() { if (!disposed) { disposed = true; mounted.dispose(); } } };
}

const snapshot = (epoch: number, stopped = false) => ({ epoch, stopped, enabled: true, items: [{ state: "ready_to_merge", attempt_id: `attempt-${epoch}`, issue: { resource: { number: String(epoch) } } }], truncated: false });

test("dispatcher reads reject equal-valued raw replacements and unmount, while current reads publish rows and errors", async () => {
  for (const replacement of ["server", "forges", "unmount"] as const) {
    for (const failure of [false, true]) {
      const c = await consumer();
      try {
        const old = c.requests[0]!;
        if (replacement === "unmount") c.dispose(); else { c.api.replace(replacement); await c.settle(); }
        if (failure) old.reject(new Error("obsolete dispatcher failure")); else old.resolve({ result: snapshot(1) });
        await c.settle();
        expect(c.api.state().snapshot).toBeNull();
        expect(c.api.state().error).toBe("");
        expect(c.api.state().visible).toEqual([]);
        if (replacement !== "unmount") {
          c.requests.at(-1)!.resolve({ result: snapshot(2) }); await c.settle();
          expect(c.api.state().visible[0].attempt_id).toBe("attempt-2");
        }
      } finally { c.dispose(); }
    }
  }
  const c = await consumer();
  try {
    c.requests[0]!.reject(new Error("current dispatcher failure")); await c.settle();
    expect(c.api.state().error).toBe("current dispatcher failure");
  } finally { c.dispose(); }
});

test("Pause and Resume cannot overwrite a new dispatcher or clear its in-flight busy flag", async () => {
  for (const replacement of ["server", "forges"] as const) for (const stop of [true, false]) for (const failure of [false, true]) {
    const c = await consumer();
    try {
      c.requests[0]!.resolve({ result: snapshot(10, !stop) }); await c.settle();
      const pending = c.api.control(stop), old = c.requests.at(-1)!;
      expect(old.command).toEqual(stop ? { command: "tasks.dispatcher_stop", project_id: "project" } : { command: "tasks.dispatcher_resume", project_id: "project", expected_epoch: 10 });
      c.api.replace(replacement); await c.settle();
      c.requests.at(-1)!.resolve({ result: snapshot(20, !stop) }); await c.settle();
      const current = c.api.control(stop), fresh = c.requests.at(-1)!;
      if (failure) old.reject(new Error("obsolete control failure")); else old.resolve({ result: snapshot(11, stop) });
      await pending; await c.settle();
      expect(c.api.state().snapshot.epoch).toBe(20);
      expect(c.api.state().error).toBe("");
      expect(c.api.state().busy).toBe(true);
      fresh.resolve({ result: snapshot(21, stop) }); await current; await c.settle();
      expect(c.api.state().snapshot.stopped).toBe(stop);
      expect(c.api.state().snapshot.epoch).toBe(21);
      expect(c.api.state().busy).toBe(false);
    } finally { c.dispose(); }
  }
});

test("unmounted Pause and Resume completions neither publish nor run stale error/finally", async () => {
  for (const stop of [true, false]) for (const failure of [false, true]) {
    const c = await consumer();
    try {
      c.requests[0]!.resolve({ result: snapshot(1, !stop) }); await c.settle();
      const pending = c.api.control(stop), held = c.requests.at(-1)!;
      c.dispose();
      if (failure) held.reject(new Error("unmounted control failure")); else held.resolve({ result: snapshot(2, stop) });
      await pending; await c.settle();
      expect(c.api.state().snapshot.epoch).toBe(1);
      expect(c.api.state().error).toBe("");
      expect(c.api.state().busy).toBe(true);
    } finally { c.dispose(); }
  }
});

test("current Pause failure remains actionable and leaves the acquired dispatcher intact", async () => {
  const c = await consumer();
  try {
    c.requests[0]!.resolve({ result: snapshot(30) }); await c.settle();
    const pending = c.api.control(true);
    c.requests.at(-1)!.reject(new Error("Current Pause denied")); await pending; await c.settle();
    expect(c.api.state().snapshot.epoch).toBe(30);
    expect(c.api.state().error).toBe("Current Pause denied");
    expect(c.api.state().busy).toBe(false);
  } finally { c.dispose(); }
});

test("Pause shows at once and reads started before or during it cannot overwrite its result", async () => {
  for (const failure of [false, true]) {
    const c = await consumer();
    try {
      c.requests[0]!.resolve({ result: snapshot(40) }); await c.settle();
      // A read started before the control (held), then the control, then a read started during it.
      c.api.refresh(); await c.settle(); const before = c.requests.at(-1)!;
      const pending = c.api.control(true), held = c.requests.at(-1)!;
      expect(c.api.state().snapshot.stopped).toBe(true);
      c.api.refresh(); await c.settle(); const during = c.requests.at(-1)!;
      expect(during.command.command).toBe("tasks.dispatcher");
      before.resolve({ result: snapshot(40) }); during.resolve({ result: snapshot(40) }); await c.settle();
      expect(c.api.state().snapshot.stopped).toBe(true);
      if (failure) held.reject(new Error("Pause refused")); else held.resolve({ result: snapshot(41, true) });
      await pending; await c.settle();
      expect(c.api.state().snapshot).toMatchObject(failure ? { epoch: 40, stopped: false } : { epoch: 41, stopped: true });
      expect(c.api.state().error).toBe(failure ? "Pause refused" : "");
      expect(c.api.state().busy).toBe(false);
      // A read issued after the control settles is current again.
      c.api.refresh(); await c.settle();
      c.requests.at(-1)!.resolve({ result: snapshot(50, !failure) }); await c.settle();
      expect(c.api.state().snapshot.epoch).toBe(50);
    } finally { c.dispose(); }
  }
});
