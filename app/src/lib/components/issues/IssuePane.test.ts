import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compileModule } from "svelte/compiler";
import * as issueHelpers from "../../forge-issues";
import * as attemptHelpers from "../../task-attempts";
import type { ForgeIssue, ForgeReadOwner, ForgeIssuesRequest } from "@melonsmasher/noli-contracts";

const issue: ForgeIssue = { handle: { origin: "https://git.example.test", account: "account", repository: { provider: "gitlab", project_id: "71" }, kind: "issue", resource: { type: "gitlab", id: "170", number: "17" }, web_url: "https://git.example.test/group/repo/-/issues/17" }, title: "Acquired issue", body: "Retained body", state: "opened", author: null, assignees: [], labels: [], milestone: null, created_ms: 0, updated_ms: 1, confidential: false, issue_type: "issue" };
const review = { ...issue.handle, kind: "review", resource: { type: "gitlab", id: "900", number: "90" }, web_url: "https://git.example.test/group/repo/-/merge_requests/90" };
// Only fields consumed by the production script are needed at this held native seam.
const history = { attempt: { association: { attempt_id: "attempt", thread_id: "review-thread", issue: issue.handle }, created_ms: 1, phase: "active" }, admission: { revision: 1, state: "active", role: "writer" }, acceptance: { review }, handoffs: [] };
interface Held { kind: string; machine: string; owner?: ForgeReadOwner; request?: ForgeIssuesRequest; resolve: (value: unknown) => void; reject: (reason: unknown) => void }

// Compile both production consumers. TaskAttempts itself creates the secondary-current callback.
async function consumer() {
  const source = await readFile(new URL("IssuePane.svelte", import.meta.url), "utf8");
  const attempts = await readFile(new URL("TaskAttempts.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  let detail ="), end = source.indexOf("</script>", start);
  const attemptStart = attempts.indexOf("  type MachineAuthority"), attemptEnd = attempts.indexOf("</script>", attemptStart);
  if (start < 0 || end < start || attemptStart < 0 || attemptEnd < attemptStart) throw new Error("Missing actual issue/attempt consumer scripts");
  const requests: Held[] = [];
  const hold = (kind: string, machine: string, owner?: ForgeReadOwner, request?: ForgeIssuesRequest) => {
    const { promise, resolve, reject } = Promise.withResolvers<unknown>(); requests.push({ kind, machine, owner, request, resolve, reject }); return promise;
  };
  const code = `import { tick, untrack } from "svelte";
  export function mount(hold, helpers, sample) {
    let api;
    const dispose = $effect.root(() => {
      const { IssueReader, issueHandleKey, relationVisible, ...unused } = helpers;
      const primary = "primary", secondary = "secondary", projectId = "project";
      let issue = $state(sample), offline = $state(false), selectionInspectId = $state(null);
      const selection = $derived({ machineId: primary, owner: { type: "repository", repository: { origin: issue.handle.origin, id: issue.handle.repository }, account: issue.handle.account }, connectionGeneration: 1, authorizationGeneration: 1 });
      const server = id => ({ generation: 1, info: { server_id: id + "-server", forges: [] }, threads: {} });
      const store = $state({ machines: [primary, secondary].map(id => ({ machine: { id, label: id, transport: { kind: "mesh", instance_id: id } }, state: { state: "connected" } })), servers: { primary: server(primary), secondary: server(secondary) }, view: "tasks", open: null, opening: null,
        isConnected: id => store.machines.find(item => item.machine.id === id)?.state.state === "connected",
        machineLabel: id => id, openLink: async () => {},
        openThread(machineId, id) { store.open = null; store.opening = { machineId, id, error: null }; return hold("registration", machineId); }
      });
      const readForgeIssues = (machine, owner, request) => hold("issues", machine, owner, request);
      ${source.slice(start, end)}
      function mountAttempts() {
        const machineId = primary;
        const issue = $derived(current.handle);
        const inspectAttemptId = $derived(selectionInspectId);
        const oninspect = inspectAttemptReview;
        const { admissionLabel, attemptKey, attemptRecoveryCommand, attemptRoleLabel, canResumeAttempt, canStop, holdsWriter, primaryAttemptAction, replaceAttemptPage } = helpers;
        const readAttemptPage = (machine) => hold("attempts", machine);
        const clientCall = (machine) => hold("attempt-control", machine), meshStatus = async () => ({ instance_id: "primary" });
        ${attempts.slice(attemptStart, attemptEnd)}
        return { state: () => ({ rows, latest, busy, loading }), stop: () => stop(rows[0], false) };
      }
      const attemptConsumer = mountAttempts();
      api = { changeTimeline, changeRelation,
        selectAttempt() { selectionInspectId = "attempt"; },
        replace(machine, kind) { if (kind === "server") store.servers[machine] = { ...store.servers[machine] }; else store.servers[machine].info.forges = []; },
        disconnect(machine) { store.machines.find(item => item.machine.id === machine).state.state = "disconnected"; },
        changeIssue() { issue = { ...issue, handle: { ...issue.handle, resource: { type: "gitlab", id: "171", number: "18" } } }; },
        changeView() { store.view = "inbox"; },
        changeOpening() { store.opening = { ...store.opening }; },
        snapshot(machineId = "secondary", id = "review-thread") { store.opening = null; store.open = { machineId, id }; },
        openingError(message) { store.opening.error = message; },
        replaceOpen() { store.open = { ...store.open }; },
        attempts: attemptConsumer,
        state: () => ({ detail, timeline, relations, errors, busy, timelineLoading, timelineError, relationBusy, pendingReview, reviewDestination, reviewOpeningError, current }) };
    });
    return { api: () => api, dispose };
  }`;
  const internal = new URL("../../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  // Preserve production's bare dependency reads before rune compilation.
  const js = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(code);
  const compiled = compileModule(js, { filename: "issue-review-boundary.svelte.js", generate: "client", dev: false }).js.code;
  // These runtime-compiled runes need the client runtime, not Bun's default server export.
  const { flush, tick } = await import(internal);
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const mounted = module.mount(hold, { ...issueHelpers, ...attemptHelpers }, issue);
  async function settle() { for (let turn = 0; turn < 4; turn++) { flush(); await Promise.resolve(); await tick(); } flush(); }
  try { await settle(); } catch (reason) { mounted.dispose(); throw reason; }
  const find = (kind: string, machine = "primary", action?: string) => {
    const held = requests.findLast(value => value.kind === kind && value.machine === machine && (!action || value.request?.read.action === action));
    if (!held) throw new Error(`Missing held ${kind}/${machine}/${action ?? "request"}`); return held;
  };
  let disposed = false;
  return { api: mounted.api(), requests, find, settle, dispose() { if (!disposed) { disposed = true; mounted.dispose(); } } };
}
function response(held: Held, type: string, value: unknown) {
  if (!held.owner || held.owner.type !== "repository") throw new Error("Expected repository read");
  return { owner: held.owner, context: { account: held.owner.account, repository: held.owner.repository, authorization_generation: 1 }, snapshot: { data: { type, value }, fetched_ms: 1, freshness: { state: "fresh" } } };
}

test("real TaskAttempts callback waits past registration for its exact opened thread snapshot", async () => {
  const c = await consumer();
  try {
    c.find("attempts", "secondary").resolve({ attempts: [history], next: null }); await c.settle();
    c.api.selectAttempt(); await c.settle();
    const registration = c.find("registration", "secondary");
    expect(c.api.state().pendingReview).not.toBeNull();
    expect(c.api.state().reviewDestination).toBeNull();
    registration.resolve(undefined); await c.settle();
    expect(c.api.state().pendingReview).not.toBeNull();
    expect(c.api.state().reviewDestination).toBeNull();
    c.api.snapshot(); await c.settle();
    expect(c.api.state().pendingReview).toBeNull();
    expect(c.api.state().reviewDestination).toMatchObject({ handle: review, machineId: "secondary", threadId: "review-thread" });
    c.api.replaceOpen(); await c.settle();
    expect(c.api.state().reviewDestination).toBeNull();
  } finally { c.dispose(); }
});

test("pending review rejects wrong snapshots, changed registration and revoked primary or secondary authority", async () => {
  for (const change of ["wrong-machine", "wrong-thread", "opening", "primary-server", "primary-forges", "secondary-server", "secondary-forges", "primary-disconnect", "secondary-disconnect", "issue", "view", "unmount"] as const) {
    const c = await consumer();
    try {
      c.find("attempts", "secondary").resolve({ attempts: [history], next: null }); await c.settle();
      c.api.selectAttempt(); await c.settle(); const registration = c.find("registration", "secondary");
      expect(c.api.state().pendingReview).not.toBeNull();
      if (change === "unmount") c.dispose();
      else if (change === "opening") c.api.changeOpening();
      else if (change === "issue") c.api.changeIssue();
      else if (change === "view") c.api.changeView();
      else if (change.endsWith("disconnect")) c.api.disconnect(change.startsWith("primary") ? "primary" : "secondary");
      else if (change.startsWith("primary-") || change.startsWith("secondary-")) c.api.replace(change.startsWith("primary") ? "primary" : "secondary", change.endsWith("server") ? "server" : "forges");
      else c.api.snapshot(change === "wrong-machine" ? "primary" : "secondary", change === "wrong-thread" ? "other-thread" : "review-thread");
      await c.settle();
      registration.resolve(undefined); await c.settle();
      c.api.snapshot(); await c.settle();
      expect(c.api.state().reviewDestination).toBeNull();
    } finally { c.dispose(); }
  }
});

test("current registration and stream opening failures are visible without opening a review", async () => {
  for (const failure of ["registration", "stream"] as const) {
    const c = await consumer();
    try {
      c.find("attempts", "secondary").resolve({ attempts: [history], next: null }); await c.settle();
      c.api.selectAttempt(); await c.settle();
      if (failure === "registration") c.find("registration", "secondary").reject(new Error("Registration refused"));
      else { c.find("registration", "secondary").resolve(undefined); c.api.openingError("Snapshot stream failed"); }
      await c.settle();
      expect(c.api.state().reviewOpeningError).toBe(failure === "registration" ? "Registration refused" : "Snapshot stream failed");
      expect(c.api.state().pendingReview).toBeNull(); expect(c.api.state().reviewDestination).toBeNull();
    } finally { c.dispose(); }
  }
});

test("held issue discussion cannot publish old data, errors or finally into a replacement discussion", async () => {
  for (const change of ["server", "forges"] as const) for (const failure of [false, true]) {
    const c = await consumer();
    try {
      const old = c.find("issues", "primary", "timeline");
      c.api.replace("primary", change); await c.settle();
      const fresh = c.find("issues", "primary", "timeline");
      if (failure) old.reject(new Error("obsolete discussion")); else old.resolve(response(old, "timeline", { items: [{ id: "private-old" }], next_page: null }));
      await c.settle();
      expect(c.api.state().timeline).toBeNull(); expect(c.api.state().timelineError).toBe(""); expect(c.api.state().timelineLoading).toBe(true);
      fresh.resolve(response(fresh, "timeline", { items: [{ id: "current-entry" }], next_page: null })); await c.settle();
      expect(c.api.state().timeline.snapshot.data.value.items[0].id).toBe("current-entry"); expect(c.api.state().timelineLoading).toBe(false);
      const current = c.api.changeTimeline(2); c.find("issues", "primary", "timeline").reject(new Error("current discussion failure")); await current; await c.settle();
      expect(c.api.state().timelineError).toBe("current discussion failure");
    } finally { c.dispose(); }
  }
});

test("unchanged-source disconnect keeps acquired issue detail, discussion and the same real attempt reader read-only", async () => {
  const c = await consumer();
  try {
    const detail = c.find("issues", "primary", "detail"), timeline = c.find("issues", "primary", "timeline");
    detail.resolve(response(detail, "detail", { ...issue, body: "Acquired detail" }));
    timeline.resolve(response(timeline, "timeline", { items: [{ id: "retained-comment" }], next_page: null }));
    c.find("attempts", "secondary").resolve({ attempts: [history], next: null }); await c.settle();
    const before = c.api.state(), rows = c.api.attempts.state().rows;
    expect(rows).toHaveLength(1);
    c.api.disconnect("primary"); c.api.disconnect("secondary"); await c.settle();
    expect(c.api.state().detail).toBe(before.detail); expect(c.api.state().timeline).toBe(before.timeline);
    expect(c.api.attempts.state().rows[0]).toBe(rows[0]); expect(c.api.attempts.state().latest).toBe(rows[0]);
    const count = c.requests.length;
    await c.api.changeTimeline(2); await c.api.changeRelation("children", 2); await c.api.attempts.stop();
    expect(c.requests).toHaveLength(count);
    c.api.replace("secondary", "server"); await c.settle();
    expect(c.api.attempts.state().rows).toEqual([]);
  } finally { c.dispose(); }
});

test("detached discussion and relation completions cannot publish errors or run stale finally", async () => {
  for (const failure of [false, true]) {
    const c = await consumer();
    try {
      const timelinePending = c.api.changeTimeline(2), timeline = c.find("issues", "primary", "timeline");
      const relationPending = c.api.changeRelation("children", 2), relation = c.find("issues", "primary", "relations");
      c.dispose();
      if (failure) { timeline.reject(new Error("detached timeline")); relation.reject(new Error("detached relation")); }
      else {
        timeline.resolve(response(timeline, "timeline", { items: [{ id: "detached-comment" }], next_page: null }));
        relation.resolve(response(relation, "relations", { page: { items: [{ title: "Detached child" }] } }));
      }
      await Promise.all([timelinePending, relationPending]); await c.settle();
      expect(c.api.state().timeline).toBeNull(); expect(c.api.state().relations).toEqual({});
      expect(c.api.state().timelineError).toBe(""); expect(c.api.state().errors).toEqual([]);
      expect(c.api.state().timelineLoading).toBe(true); expect(c.api.state().relationBusy).toBe("children");
    } finally { c.dispose(); }
  }
  const c = await consumer();
  try {
    const pending = c.api.changeRelation("children", 2), held = c.find("issues", "primary", "relations");
    held.resolve(response(held, "relations", { support: { state: "supported" }, permission: { state: "allowed" }, page: { items: [{ title: "Current child" }] } }));
    await pending; await c.settle();
    expect(c.api.state().relations.children.page.items[0].title).toBe("Current child");
    expect(c.api.state().relationBusy).toBeNull();
  } finally { c.dispose(); }
});

test("held review registration errors cannot appear after either source witness is replaced", async () => {
  for (const machine of ["primary", "secondary"]) {
    const c = await consumer();
    try {
      c.find("attempts", "secondary").resolve({ attempts: [history], next: null }); await c.settle();
      c.api.selectAttempt(); await c.settle();
      const registration = c.find("registration", "secondary");
      expect(c.api.state().pendingReview).not.toBeNull();
      c.api.replace(machine, "server"); await c.settle();
      registration.reject(new Error("obsolete private opening error")); await c.settle();
      expect(c.api.state().reviewOpeningError).toBe("");
      expect(c.api.state().pendingReview).toBeNull(); expect(c.api.state().reviewDestination).toBeNull();
    } finally { c.dispose(); }
  }
});
