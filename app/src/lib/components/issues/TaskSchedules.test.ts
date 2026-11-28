import { expect, test } from "bun:test";
import { compileModule } from "svelte/compiler";
import { readFile } from "node:fs/promises";
import type { ScheduleHistoryCursor, ScheduleRequest } from "@melonsmasher/noli-contracts";

interface HeldRequest {
  request: ScheduleRequest;
  promise: Promise<unknown>;
  resolve: (value: unknown) => void;
  reject: (reason: unknown) => void;
}

// Compile the production consumer with a held native-request boundary, not a second paginator.
async function consumer(projectId?: string, isGit = true) {
  const source = await readFile(new URL("TaskSchedules.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  let machineId =");
  const end = source.indexOf("</script>", start);
  if (start < 0 || end < start) throw new Error("Missing schedule consumer script");
  const requests: HeldRequest[] = [];
  const code = `
    import { untrack } from "svelte";
    import { resolveApprovalMode } from ${JSON.stringify(new URL("../../native-settings.ts", import.meta.url).href)};
    // Approval display reads native settings through its own IPC; schedule requests are the seam under test.
    class NativeSettingsController { snapshot = null; loading = false; machineId = ""; profile = ""; async load() {} }
    const APPROVAL_MODES = ["always_ask", "writes_only", "never"];
    const APPROVAL_LABEL = { always_ask: "Always ask", writes_only: "Write", never: "Yolo" };
    export function mount(send, lockedProject, isGit) {
      let api;
      const dispose = $effect.root(() => {
        const initialMachineId = "machine";
        let projectScope = $state(lockedProject ? { machineId: "machine", projectId: lockedProject } : undefined);
        const serverValue = () => ({ generation: 1, info: { server_id: "server" }, projects: { project: { id: "project", name: "Repo", is_git: isGit }, other: { id: "other", name: "Other", is_git: true } } });
        const store = $state({ servers: { machine: serverValue() }, open: null, machines: [], settings: {}, isConnected: () => true, watchSettings: () => () => {} });
        const clientCall = send;
        ${source.slice(start, end)}
        api = { history, perform, refresh, edit, changeOnce, changeProject(id) { projectScope = { machineId: "machine", projectId: id }; }, cloneSpec() { return structuredClone($state.snapshot(spec)); }, replaceServer() { store.servers.machine = serverValue(); }, state() { return { machineId, schedules, selected, editing, spec, runs, historyCursor, historyBusy, error, ownerMachineId, once, onceInstant, onceError }; } };
      });
      return { api: () => api, dispose };
    }
  `;
  const js = new Bun.Transpiler({ loader: "ts" }).transformSync(code);
  const compiled = compileModule(js, { filename: "TaskSchedules.boundary.svelte.js", generate: "client", dev: false }).js.code;
  const internal = new URL("../../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const { flush, tick } = await import(internal);
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const mounted = module.mount((_machine: string, command: { request: ScheduleRequest }) => {
    const { promise, resolve, reject } = Promise.withResolvers<unknown>();
    requests.push({ request: command.request, promise, resolve, reject });
    return promise;
  }, projectId, isGit);
  async function settle() { flush(); await Promise.resolve(); await tick(); flush(); }
  await settle();
  requests[0]!.resolve({ result: { kind: "list", schedules: [], machine_id: "actual-native-machine", goal_budget_support: "Native refusal is recorded." } });
  await settle();
  return { api: mounted.api(), requests, settle, dispose: mounted.dispose };
}

const schedule = { id: "schedule", spec: { machine_id: "actual-native-machine" } };

test("schedule consumer traverses a shared-timestamp boundary using native compound cursors and actual exhaustion", async () => {
  const mounted = await consumer();
  try {
    const all = Array.from({ length: 250 }, (_, index) => ({ id: `run-${String(249 - index).padStart(3, "0")}`, recorded_ms: 1000 }));
    let before: ScheduleHistoryCursor | null = null;
    for (let offset = 0; offset < all.length; offset += 100) {
      const pending = mounted.api.history(schedule, offset > 0);
      const held = mounted.requests.at(-1)!;
      expect(held.request).toEqual({ action: "history", schedule_id: "schedule", before, limit: 100 });
      const runs = all.slice(offset, offset + 100);
      const last = runs.at(-1)!;
      const next_cursor = offset + 100 < all.length ? { recorded_ms: last.recorded_ms, run_id: last.id } : null;
      held.resolve({ result: { kind: "history", runs, next_cursor } });
      await pending; await mounted.settle();
      before = next_cursor;
    }
    expect(mounted.api.state().runs.map((run: { id: string }) => run.id)).toEqual(all.map(run => run.id));
    expect(mounted.api.state().historyCursor).toBeNull();
    const count = mounted.requests.length;
    await mounted.api.history(schedule, true);
    expect(mounted.requests.length).toBe(count);
  } finally { mounted.dispose(); }
});

test("a full terminal history page does not manufacture a continuation", async () => {
  const mounted = await consumer();
  try {
    const pending = mounted.api.history(schedule);
    mounted.requests.at(-1)!.resolve({ result: { kind: "history", runs: Array.from({ length: 100 }, (_, index) => ({ id: `run-${index}`, recorded_ms: 1000 })), next_cursor: null } });
    await pending; await mounted.settle();
    expect(mounted.api.state().historyCursor).toBeNull();
    const count = mounted.requests.length;
    await mounted.api.history(schedule, true);
    expect(mounted.requests.length).toBe(count);
  } finally { mounted.dispose(); }
});

test("schedule history rejects held success and error after an identical machine-server replacement", async () => {
  const mounted = await consumer();
  try {
    for (const outcome of ["success", "error"] as const) {
      const pending = mounted.api.history(schedule);
      const held = mounted.requests.at(-1)!;
      mounted.api.replaceServer(); await mounted.settle();
      expect(mounted.api.state().runs).toEqual([]);
      if (outcome === "success") held.resolve({ result: { kind: "history", runs: [{ id: "obsolete-private-run", recorded_ms: 1000 }], next_cursor: { recorded_ms: 1000, run_id: "obsolete-private-run" } } });
      else held.reject(new Error("Obsolete private history error"));
      await pending; await mounted.settle();
      expect(mounted.api.state().runs).toEqual([]);
      expect(mounted.api.state().historyCursor).toBeNull();
      expect(mounted.api.state().error).not.toContain("Obsolete");
    }
  } finally { mounted.dispose(); }
});

test("a held schedule mutation cannot start follow-up native reads after unmount", async () => {
  const mounted = await consumer();
  const pending = mounted.api.perform({ action: "run_now", id: "schedule", expected_revision: 1 });
  const held = mounted.requests.at(-1)!;
  const count = mounted.requests.length;
  mounted.dispose();
  held.resolve({ result: { kind: "run", run: { id: "run", recorded_ms: 1000 } } });
  await pending;
  expect(mounted.requests.length).toBe(count);
});

test("locked schedule lists and new defaults stay in the thread project", async () => {
  const mounted = await consumer("project");
  try {
    const pending = mounted.api.refresh();
    mounted.requests.at(-1)!.resolve({ result: { kind: "list", schedules: [{ id: "ours", spec: { project_id: "project" } }, { id: "other", spec: { project_id: "other" } }, { id: "temporary", spec: { project_id: null } }], machine_id: "actual-native-machine", goal_budget_support: "" } });
    await pending; await mounted.settle();
    expect(mounted.api.state().schedules.map((value: { id: string }) => value.id)).toEqual(["ours"]);
    mounted.api.edit(null);
    expect(mounted.api.state().spec).toMatchObject({ project_id: "project", machine_id: "actual-native-machine", worktree: true });
    expect(mounted.api.state().machineId).toBe("machine");
  } finally { mounted.dispose(); }
});

test("locked schedules cannot edit, inspect, or mutate another project", async () => {
  const mounted = await consumer("project");
  try {
    const count = mounted.requests.length;
    const other = { id: "other", spec: { project_id: "other", machine_id: "actual-native-machine" } };
    mounted.api.edit(other); await mounted.api.history(other);
    expect(mounted.api.state().editing).toBe(false);
    expect(mounted.api.state().selected).toBeNull();
    mounted.api.edit(null);
    const spec = mounted.api.cloneSpec();
    await mounted.api.perform({ action: "save", spec: { ...spec, project_id: "other" } });
    await mounted.api.perform({ action: "save", spec: { ...spec, machine_id: "another-machine" } });
    await mounted.api.perform({ action: "run_now", id: "other", expected_revision: 1 });
    expect(mounted.requests).toHaveLength(count);
  } finally { mounted.dispose(); }
});

test("project changes invalidate acquired schedule history on the same machine", async () => {
  const mounted = await consumer("project");
  try {
    const pending = mounted.api.history({ id: "ours", spec: { project_id: "project", machine_id: "actual-native-machine" } });
    const held = mounted.requests.at(-1)!;
    mounted.api.changeProject("other"); await mounted.settle();
    held.resolve({ result: { kind: "history", runs: [{ id: "obsolete-private-run" }], next_cursor: null } });
    await pending; await mounted.settle();
    expect(mounted.api.state().runs).toEqual([]);
    expect(mounted.api.state().selected).toBeNull();
    mounted.api.edit(null);
    expect(mounted.api.state().spec.project_id).toBe("other");
  } finally { mounted.dispose(); }
});

test("locked schedules save through the native mutation flow for Git and non-Git projects", async () => {
  for (const isGit of [true, false]) {
    const mounted = await consumer("project", isGit);
    try {
      mounted.api.edit(null);
      const spec = { ...mounted.api.cloneSpec(), name: "Daily project review", prompt: "Review this project" };
      expect(spec.worktree).toBe(isGit);
      const pending = mounted.api.perform({ action: "save", id: null, expected_revision: null, spec });
      const held = mounted.requests.at(-1)!;
      expect(held.request).toMatchObject({ action: "save", spec: { project_id: "project", machine_id: "actual-native-machine" } });
      const saved = { id: "ours", spec, deleted: false };
      held.resolve({ result: { kind: "schedule", schedule: saved } }); await mounted.settle();
      mounted.requests.at(-1)!.resolve({ result: { kind: "list", schedules: [saved], machine_id: "actual-native-machine", goal_budget_support: "" } });
      await pending; await mounted.settle();
      expect(mounted.api.state().selected.id).toBe("ours");
      expect(mounted.api.state().editing).toBe(false);
    } finally { mounted.dispose(); }
  }
});

test("one-shot date text follows later schedule selections and exact timestamp changes", async () => {
  const mounted = await consumer();
  const local = (at: number) => new Date(at - new Date(at).getTimezoneOffset() * 60_000).toISOString().slice(0, -1);
  try {
    for (const at of [2_000_000_000_000, 2_100_000_000_000]) {
      mounted.api.edit({ id: "one-shot", spec: { timing: { kind: "once", at_ms: at }, settings: {} } });
      expect(mounted.api.state().once).toBe(local(at));
    }
    const exact = "2040-06-01T10:15:30.123Z";
    mounted.api.changeOnce(exact, true);
    expect(mounted.api.state().onceInstant).toBe(Date.parse(exact));
    expect(mounted.api.state().once).toBe(local(Date.parse(exact)));
    const valid = mounted.api.state().once;
    mounted.api.changeOnce("not a timestamp", true);
    expect(mounted.api.state().once).toBe(valid);
    expect(mounted.api.state().onceError).not.toBe("");
  } finally { mounted.dispose(); }
});
