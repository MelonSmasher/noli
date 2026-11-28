import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compileModule } from "svelte/compiler";
import { UiError } from "../../api";
import * as issueHelpers from "../../forge-issues";
import { groupIssuePage } from "../../forge-boards";
import { issueDraftSnapshot, issueRepositoryTarget } from "../../forge-issue-writes";
import type { ForgeIssue, ForgeReadOwner, ForgeProjectConnection } from "@melonsmasher/noli-contracts";
import * as browserHelpers from "./tasks-browser";

const issue: ForgeIssue = { handle: { origin: "https://git.example.test", account: "account", repository: { provider: "gitlab", project_id: "71" }, kind: "issue", resource: { type: "gitlab", id: "170", number: "17" }, web_url: "https://git.example.test/group/repo/-/issues/17" }, title: "Acquired issue", body: "Acquired body", state: "opened", author: null, assignees: [], labels: [], milestone: null, created_ms: 0, updated_ms: 1, confidential: false, issue_type: "issue" };
interface Held { kind: string; request: { read?: { action: string }; op?: string; machineId?: string }; owner?: ForgeReadOwner; current?: () => boolean; resolve: (value: unknown) => void; reject: (reason: unknown) => void }
const binding = { result: { op: "cache_context", result: { account: "account" } } };
const bound = { result: { op: "bind_repository", result: { account: "account" } } };

// Isolated native seams, actual production runes, and the real IssueReader. No module mocks.
async function consumer(withInfo = true) {
  const source = await readFile(new URL("TasksView.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  let accountId ="), end = source.indexOf("</script>", start);
  if (start < 0 || end < start) throw new Error("Missing TasksView consumer script");
  const requests: Held[] = [];
  const hold = (kind: string, request: Held["request"], owner?: ForgeReadOwner, current?: () => boolean) => {
    const { promise, resolve, reject } = Promise.withResolvers<unknown>(); requests.push({ kind, request, owner, current, resolve, reject }); return promise;
  };
  const code = `import { untrack } from "svelte";
  export function mount(hold, helpers, issue, withInfo) {
    let api;
    const dispose = $effect.root(() => {
      const { UiError, IssueReader, defaultIssueQuery, issueHandleKey, groupIssuePage, issueDraftSnapshot, issueRepositoryTarget, issueState, withIssueState, issueSort, withIssueSort, issueMilestone, withIssueMilestone, withoutSearchConstraints, milestoneTitles } = helpers;
      const deploymentHost = value => { try { return new URL(value).host; } catch { return value; } };
      const forgeSetup = { open() {} };
      const readProjectConnections = (machine, refresh) => hold("connections", { op: refresh ? "refresh" : "cached", machineId: machine });
      let online = $state(true);
      const info = () => ({ server_id: "server", forges: [{ origin: { id: issue.handle.origin }, accounts: [{ id: "account", login: "actor", state: "ready", authorization_generation: 1, user_id: "actor-user" }] }] });
      const store = $state({ view: "tasks", tasksProject: { machineId: "machine", projectId: "project" }, machines: [{ machine: { id: "machine" } }], servers: { machine: { generation: 1, info: withInfo ? info() : undefined, projects: { project: { id: "project", name: "Repo", repository: { key: "repo-key", forge: "gitlab", origin: issue.handle.origin, stable: issue.handle.repository, path: "group/repo", web_url: "https://git.example.test/group/repo" } } } } }, preferences: {}, open: null, openSummary: null, isConnected: () => online, machineLabel: id => id, preferencesCurrent: () => true, watchPreferences: () => () => {}, applyPreferences: (_machine, _scope, _changes, _label, current) => hold("preferences", {}, undefined, current) });
      const clientCall = (_machine, command) => hold("account", command.request);
      const readForgeIssues = (_machine, owner, request) => hold("issues", request, owner);
      const issueDrafts = (_machine, owner, request) => hold("drafts", request, owner);
      const readIssueWrite = () => hold("comment", {});
      const releaseApprovalSubject = () => null;
      const settingsScope = { select: () => true };
      ${source.slice(start, end)}
      api = { selectAccount, loadMetadata, openIssue, showDrafts, deleteDraft, editComment, saveFilters, createIssue, selectIssue, refresh, applyFilter, setState, setMilestone, pickMetadata, showMilestones, openMilestone,
        addMachine(id, path = "group/repo") { store.machines.push({ machine: { id } }); store.servers[id] = { ...store.servers.machine, projects: { project: { ...store.servers.machine.projects.project, repository: { ...store.servers.machine.projects.project.repository, path } } } }; },
        setTarget(machineId, projectId = "project") { store.tasksProject = { machineId, projectId }; },
        unresolveProject() { store.servers.machine.projects.project.repository.origin = null; store.servers.machine.projects.project.repository.stable = null; },
        markNonGit() { store.servers.machine.projects.project.is_git = false; store.servers.machine.projects.project.repository = null; },
        advanceProjectAuthority(kind) { if (kind === "generation") store.servers.machine.generation++; else if (kind === "server_id") store.servers.machine.info.server_id = "replacement-server"; else if (kind === "repository_key") store.servers.machine.projects.project.repository.key = "replacement-repository"; else store.servers.machine.projects.project.repository.stable = { provider: "gitlab", project_id: "72" }; },
        showSchedules() { section = "schedules"; },
        showSection(value) { section = value; }, refreshMilestones() { milestoneRevision++; },
        retryConnection() { connectionRevision++; },
        fallbackToThread() { store.tasksProject = null; store.open = { machineId: "machine", id: "thread" }; store.openSummary = { project_id: "project" }; },
        clearContext() { store.tasksProject = null; store.open = null; store.openSummary = null; },
        setQuery(value, text = "") { draft = value; searchText = text; },
        retry() { bindingRevision++; }, disconnect() { online = false; }, publish() { store.servers.machine.info = info(); },
        replace(kind) { if (kind === "server") store.servers.machine = { ...store.servers.machine }; else store.servers.machine.info.forges = structuredClone($state.snapshot(store.servers.machine.info.forges)); },
        retainedState: () => ({ accountId, accountBusy, accountError, result, selected, error, loading, metadata, metadataBusy, metadataError, localDrafts, draftBusy, editor }),
        state: () => ({ view: store.view, section, taskTarget, machineId, project, repository, projectConnection, connectionBusy, connectionError, applied, draft, searchText, connecting, actor, accountId, accountBusy, accountError, bindingState, forgeAcquired, selection, selectionKey, result, selected, error, loading, metadata, metadataBusy, metadataError, localDrafts, draftBusy, editor, queryMilestone, milestoneChoices, milestones, milestonesLoading, milestonesError }) };
    });
    return { api: () => api, dispose };
  }`;
  const internal = new URL("../../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  // Bare source/retry/refresh reads must survive until Svelte establishes their dependencies.
  const js = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(code);
  const compiled = compileModule(js, { filename: "workspace-boundary.svelte.js", generate: "client", dev: false }).js.code;
  // Runtime-selected compiled code must use the same client runtime as its effects.
  const { flush, tick } = await import(internal);
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const mounted = module.mount(hold, { ...issueHelpers, ...browserHelpers, UiError, groupIssuePage, issueDraftSnapshot, issueRepositoryTarget }, issue, withInfo);
  async function settle() { for (let turn = 0; turn < 4; turn++) { flush(); await Promise.resolve(); await tick(); } flush(); }
  try { await settle(); } catch (reason) { mounted.dispose(); throw reason; }
  const find = (kind: string, action?: string) => {
    const held = requests.findLast(value => value.kind === kind && (!action || value.request.read?.action === action || value.request.op === action));
    if (!held) throw new Error(`No held ${kind}/${action ?? "any"} request`); return held;
  };
  let disposed = false;
  return { api: mounted.api(), requests, find, settle, dispose() { if (!disposed) { disposed = true; mounted.dispose(); } } };
}
function response(held: Held, type: string, value: unknown) {
  if (!held.owner || held.owner.type !== "repository") throw new Error("Expected repository read");
  return { owner: held.owner, context: { account: held.owner.account, repository: held.owner.repository, authorization_generation: 1 }, snapshot: { data: { type, value }, freshness: { state: "fresh" }, fetched_ms: 1 } };
}
async function acquire(c: { find: (kind: string, action?: string) => Held; settle: () => Promise<void>; api: { state: () => { selected: ForgeIssue | null } } }) {
  c.find("account", "cache_context").resolve(binding); await c.settle();
  const list = c.find("issues", "list"); list.resolve(response(list, "list", { items: [issue], next_page: null })); await c.settle();
  expect(c.api.state().selected!.title).toBe("Acquired issue");
}

test("refresh retains the acquired issue and list until the replacement page arrives", async () => {
  const c = await consumer();
  try {
    await acquire(c);
    const before = c.api.state();
    c.api.refresh(false); await c.settle();
    expect(c.api.state().loading).toBe(true);
    expect(c.api.state().result).toBe(before.result);
    expect(c.api.state().selected).toBe(before.selected);
    const pending = c.find("issues", "list");
    pending.resolve(response(pending, "list", { items: [{ ...issue, title: "Updated issue" }], next_page: null }));
    await c.settle();
    expect(c.api.state().loading).toBe(false);
    expect(c.api.state().selected?.title).toBe("Updated issue");
  } finally { c.dispose(); }
});

test("unpublished forge state and unknown lookup failures cannot issue a competing account switch", async () => {
  const loading = await consumer(false);
  try {
    expect(loading.api.state().forgeAcquired).toBe(false);
    expect(loading.api.state().bindingState).toBe("loading");
    await loading.api.selectAccount("account"); expect(loading.requests).toEqual([]);
    loading.api.publish(); await loading.settle();
    expect(loading.find("account").request.op).toBe("cache_context");
  } finally { loading.dispose(); }
  for (const failure of [new Error("forge_actor_missing"), new UiError({ class: "transport", code: "connection_lost", message: "Transport failed", correlation_id: "test", retry: { kind: "never" } }), new UiError({ class: "storage", code: "storage_failed", message: "Storage failed", correlation_id: "test", retry: { kind: "never" } }), new UiError({ class: "auth", code: "sign_in_required", message: "Auth failed", correlation_id: "test", retry: { kind: "never" } })]) {
    const c = await consumer();
    try {
      c.find("account").reject(failure); await c.settle();
      expect(c.api.state().bindingState).toBe("unknown");
      expect(c.api.state().accountError).toBe(failure.message);
      const count = c.requests.length; await c.api.selectAccount("account"); expect(c.requests).toHaveLength(count);
      const lookups = c.requests.filter(request => request.kind === "account").length;
      c.api.retry(); await c.settle();
      expect(c.requests.filter(request => request.kind === "account")).toHaveLength(lookups + 1);
      c.find("account").resolve(binding); await c.settle();
      expect(c.api.state().actor.id).toBe("account");
    } finally { c.dispose(); }
  }
  const missing = await consumer();
  try {
    missing.find("account").reject(new UiError({ class: "auth", code: "forge_actor_missing", message: "No repository binding", correlation_id: "test", retry: { kind: "never" } })); await missing.settle();
    expect(missing.api.state().connecting).toBe(true);
    expect(missing.api.state().actor).toBeUndefined();
    const count = missing.requests.length;
    await missing.api.selectAccount("account"); expect(missing.requests).toHaveLength(count);
    missing.find("connections").resolve([]); await missing.settle();
    expect(missing.find("account").request.op).toBe("cache_context");
    missing.find("account").resolve(binding); await missing.settle();
    expect(missing.api.state().actor.id).toBe("account");
    expect(missing.requests.filter(request => request.kind === "connections")).toHaveLength(1);
  } finally { missing.dispose(); }
});

test("binding lookup and account switching reject raw replacements and unmount including stale finally", async () => {
  for (const operation of ["cache_context", "bind_repository"] as const) for (const change of ["server", "forges", "unmount"] as const) for (const failure of [false, true]) {
    const c = await consumer();
    try {
      let pending: Promise<void> | undefined;
      if (operation === "bind_repository") {
        c.find("account").resolve(binding); await c.settle();
        pending = c.api.selectAccount("account");
      }
      const old = c.find("account", operation);
      if (change === "unmount") c.dispose(); else { c.api.replace(change); await c.settle(); }
      if (failure) old.reject(new Error("obsolete binding")); else old.resolve(operation === "cache_context" ? binding : bound);
      await pending; await c.settle();
      expect(c.api.retainedState().accountId).toBe("");
      expect(c.api.retainedState().accountError).toBe("");
      expect(c.api.retainedState().accountBusy).toBe(true);
      if (change !== "unmount") {
        c.find("account", "cache_context").resolve(binding); await c.settle();
        expect(c.api.state().actor.id).toBe("account");
        expect(c.api.state().accountBusy).toBe(false);
      }
    } finally { c.dispose(); }
  }
});

test("issue list, navigation, metadata and drafts reject replaced acquisitions without losing new-owner busy flags", async () => {
  for (const change of ["server", "forges"] as const) for (const failure of [false, true]) {
    const c = await consumer();
    try {
      await acquire(c);
      c.api.refresh(false); await c.settle(); const list = c.find("issues", "list");
      const metadataPending = c.api.loadMetadata("labels"), metadata = c.find("issues", "metadata");
      const draftPending = c.api.showDrafts(), drafts = c.find("drafts");
      const other = { ...issue.handle, resource: { type: "gitlab", id: "171", number: "18" } };
      const navigationPending = c.api.openIssue(other), navigation = c.find("issues", "detail");
      c.api.replace(change); await c.settle();
      c.find("account").resolve(binding); await c.settle();
      const freshList = c.find("issues", "list");
      const freshMetadataPending = c.api.loadMetadata("labels"), freshMetadata = c.find("issues", "metadata");
      const freshDraftPending = c.api.showDrafts(), freshDraft = c.find("drafts");
      for (const held of [list, metadata, navigation, drafts]) {
        if (failure) held.reject(new Error("obsolete private read"));
        else if (held === drafts) held.resolve({ op: "list", data: { drafts: [{ id: "obsolete-draft" }], next: null } });
        else held.resolve(response(held, held === metadata ? "metadata" : held === navigation ? "detail" : "list", held === metadata ? { items: [{ id: "old", name: "Old" }], next_page: null } : held === navigation ? { ...issue, title: "Obsolete detail" } : { items: [{ ...issue, title: "Obsolete list" }] }));
      }
      await Promise.all([metadataPending, draftPending, navigationPending]); await c.settle();
      expect(c.api.state().result).toBeNull(); expect(c.api.state().selected).toBeNull();
      expect(c.api.state().error).toBe(""); expect(c.api.state().metadataError).toBe("");
      expect(c.api.state().metadata.labels).toEqual([]); expect(c.api.state().localDrafts).toEqual([]);
      expect(c.api.state().loading).toBe(true); expect(c.api.state().metadataBusy).toBe("labels"); expect(c.api.state().draftBusy).toBe(true);
      freshList.resolve(response(freshList, "list", { items: [issue] }));
      freshMetadata.resolve(response(freshMetadata, "metadata", { items: [{ id: "new", name: "Current" }], next_page: null }));
      freshDraft.resolve({ op: "list", data: { drafts: [{ id: "current-draft" }], next: null } });
      await Promise.all([freshMetadataPending, freshDraftPending]); await c.settle();
      expect(c.api.state().selected.title).toBe("Acquired issue"); expect(c.api.state().metadata.labels[0].id).toBe("new"); expect(c.api.state().localDrafts[0].id).toBe("current-draft");
      expect(c.api.state().loading).toBe(false); expect(c.api.state().metadataBusy).toBeNull(); expect(c.api.state().draftBusy).toBe(false);
    } finally { c.dispose(); }
  }
});

test("unmounted issue navigation, metadata, drafts and comment edit do not publish results or errors", async () => {
  for (const failure of [false, true]) {
    const c = await consumer();
    try {
      await acquire(c);
      const metadataPending = c.api.loadMetadata("labels"), metadata = c.find("issues", "metadata");
      const draftPending = c.api.showDrafts(), drafts = c.find("drafts");
      const navigationPending = c.api.openIssue({ ...issue.handle, resource: { type: "gitlab", id: "999", number: "99" } }), navigation = c.find("issues", "detail");
      const commentPending = c.api.editComment({ id: "comment", author: { id: "actor-user" } }, issue), comment = c.find("comment");
      c.dispose();
      for (const held of [metadata, drafts, navigation, comment]) {
        if (failure) held.reject(new Error("obsolete unmounted read"));
        else if (held === drafts) held.resolve({ op: "list", data: { drafts: [{ id: "private" }] } });
        else if (held === comment) held.resolve({ comments: [{ handle: { resource: { id: "comment" } }, author_id: "actor-user", body: "private" }], snapshot: {} });
        else held.resolve(response(held, held === metadata ? "metadata" : "detail", held === metadata ? { items: [{ id: "private" }] } : { ...issue, title: "Private" }));
      }
      await Promise.all([metadataPending, draftPending, navigationPending, commentPending]); await c.settle();
      expect(c.api.retainedState().selected.title).toBe("Acquired issue"); expect(c.api.retainedState().editor).toBeNull();
      expect(c.api.retainedState().metadata.labels).toEqual([]); expect(c.api.retainedState().localDrafts).toEqual([]);
      expect(c.api.retainedState().error).toBe(""); expect(c.api.retainedState().metadataError).toBe("");
      expect(c.api.retainedState().metadataBusy).toBe("labels"); expect(c.api.retainedState().draftBusy).toBe(true);
    } finally { c.dispose(); }
  }
});

test("same-source disconnect retains the issue owner and acquired list read-only; raw offline replacement revokes them", async () => {
  for (const replacement of ["server", "forges"] as const) {
    const c = await consumer();
    try {
      await acquire(c);
      const before = c.api.state(), owner = before.selection, key = before.selectionKey;
      c.api.disconnect(); await c.settle();
      expect(c.api.state().actor).toBe(before.actor); expect(c.api.state().selection).toBe(owner); expect(c.api.state().selectionKey).toBe(key);
      expect(c.api.state().selected).toBe(before.selected); expect(c.api.state().result).toBe(before.result);
      const count = c.requests.length;
      await c.api.selectAccount("account"); await c.api.showDrafts(); await c.api.loadMetadata("labels"); await c.api.openIssue(issue.handle); c.api.createIssue();
      expect(c.requests).toHaveLength(count); expect(c.api.state().editor).toBeNull();
      c.api.replace(replacement); await c.settle();
      expect(c.api.state().actor).toBeUndefined(); expect(c.api.state().selection).toBeNull(); expect(c.api.state().selected).toBeNull(); expect(c.api.state().result).toBeNull();
    } finally { c.dispose(); }
  }
});

test("current issue navigation and own-comment editing work, but replacement revokes an acquired comment read", async () => {
  for (const replacement of ["server", "forges"] as const) {
    const c = await consumer();
    try {
      await acquire(c);
      const handle = { ...issue.handle, resource: { type: "gitlab", id: "171", number: "18" } };
      const navigation = c.api.openIssue(handle), heldNavigation = c.find("issues", "detail");
      heldNavigation.resolve(response(heldNavigation, "detail", { ...issue, handle, title: "Current detail" }));
      await navigation; await c.settle();
      expect(c.api.state().selected.title).toBe("Current detail");
      const entry = { id: "comment", author: { id: "actor-user" } };
      const observed = { snapshot: { title: "Baseline" }, comments: [{ handle: { ...issue.handle, resource: { type: "gitlab", id: "comment", number: null } }, author_id: "actor-user", body: "Current own comment", updated_at: "2026-10-13T00:00:00Z" }] };
      const edit = c.api.editComment(entry, issue); c.find("comment").resolve(observed); await edit; await c.settle();
      expect(c.api.state().editor.initial).toMatchObject({ action: "edit_own_comment", body: "Current own comment", expected_body: "Current own comment" });
      const staleEdit = c.api.editComment(entry, issue), heldComment = c.find("comment");
      const save = c.api.saveFilters([]), preference = c.find("preferences");
      expect(preference.current!()).toBe(true);
      c.api.replace(replacement); await c.settle();
      // The production predicate passed to applyPreferences is held independently of its response.
      expect(preference.current!()).toBe(false);
      heldComment.resolve(observed); preference.resolve(undefined); await Promise.all([staleEdit, save]); await c.settle();
      expect(c.api.state().editor).toBeNull(); expect(c.api.state().error).toBe("");
    } finally { c.dispose(); }
  }
});

test("an unmounted list refresh cannot replace acquired rows or clear its pending loading flag", async () => {
  for (const failure of [false, true]) {
    const c = await consumer();
    try {
      await acquire(c);
      const previous = c.find("issues", "list");
      c.api.refresh(false); await c.settle();
      const held = c.find("issues", "list");
      expect(held).not.toBe(previous);
      const beforeDispose = c.api.state();
      expect(beforeDispose.loading).toBe(true);
      c.dispose();
      if (failure) held.reject(new Error("detached list failure"));
      else held.resolve(response(held, "list", { items: [{ ...issue, title: "Detached list" }] }));
      await c.settle();
      expect(c.api.retainedState().result).toBe(beforeDispose.result);
      expect(c.api.retainedState().error).toBe(beforeDispose.error);
      expect(c.api.retainedState().loading).toBe(beforeDispose.loading);
    } finally { c.dispose(); }
  }
});

test("missing accounts attempt automatic connection exactly once before offering setup", async () => {
  const c = await consumer();
  try {
    const missing = new UiError({ class: "auth", code: "forge_actor_missing", message: "Missing", correlation_id: "test", retry: { kind: "never" } });
    c.find("account").reject(missing); await c.settle();
    c.find("connections").resolve([]); await c.settle();
    c.find("account").reject(missing); await c.settle();
    expect(c.api.state().bindingState).toBe("missing");
    expect(c.api.state().accountBusy).toBe(false);
    expect(c.api.state().connecting).toBe(false);
    expect(c.requests.filter(request => request.kind === "connections")).toHaveLength(1);
    expect(c.requests.filter(request => request.kind === "account")).toHaveLength(2);
  } finally { c.dispose(); }
});

test("automatic connection cannot retry or publish after its machine acquisition is replaced", async () => {
  const c = await consumer();
  try {
    c.find("account").reject(new UiError({ class: "auth", code: "forge_actor_missing", message: "Missing", correlation_id: "test", retry: { kind: "never" } })); await c.settle();
    const connection = c.find("connections");
    c.api.replace("server"); await c.settle();
    const count = c.requests.length;
    connection.resolve([]); await c.settle();
    expect(c.requests).toHaveLength(count);
    expect(c.api.state().accountBusy).toBe(true);
    expect(c.api.state().accountId).toBe("");
  } finally { c.dispose(); }
});

test("Tasks stays on the originating project instead of discovering other repositories", async () => {
  const c = await consumer();
  try {
    c.api.addMachine("remote", "other/project"); await c.settle();
    expect(c.api.state().machineId).toBe("machine");
    expect(c.api.state().project.repository.path).toBe("group/repo");
    expect(c.requests.filter(value => value.kind === "connections")).toHaveLength(0);
    const old = c.find("account");
    c.api.setTarget("remote"); await c.settle();
    old.resolve(binding); await c.settle();
    expect(c.api.state().accountId).toBe("");
    expect(c.api.state().machineId).toBe("remote");
    expect(c.api.state().project.repository.path).toBe("other/project");
  } finally { c.dispose(); }
});

test("free search and state changes preserve exact GitHub qualifiers", async () => {
  const c = await consumer();
  try {
    await acquire(c);
    c.api.setQuery({ provider: "github", qualifiers: 'label:"help wanted" assignee:@me is:open' }, "login failure");
    c.api.setState("closed"); await c.settle();
    expect(c.api.state().applied.qualifiers).toBe('label:"help wanted" assignee:@me is:closed login failure');
    c.api.applyFilter(); await c.settle();
    expect(c.api.state().applied.qualifiers).toBe('label:"help wanted" assignee:@me is:closed login failure');
  } finally { c.dispose(); }
});

test("milestone filter offers milestones from the loaded page and applies one native milestone without per-issue reads", async () => {
  const c = await consumer();
  try {
    await acquire(c);
    const planned = (id: string, title: string): ForgeIssue => ({ ...issue, handle: { ...issue.handle, resource: { type: "gitlab", id, number: id } }, milestone: { id: `m${id}`, title, state: "open", due_date: "2026-11-01" } });
    c.api.refresh(false); await c.settle();
    const page = c.find("issues", "list");
    page.resolve(response(page, "list", { items: [planned("18", "Sprint 5"), planned("19", "Backlog"), planned("20", "Sprint 5"), issue], next_page: null })); await c.settle();
    expect(c.api.state().milestoneChoices).toEqual(["Backlog", "Sprint 5"]);
    expect(c.api.state().queryMilestone).toEqual({ kind: "all" });
    const lists = () => c.requests.filter(value => value.kind === "issues" && value.request.read?.action === "list");
    const before = lists().length;
    c.api.setMilestone({ kind: "title", title: "Sprint 5" }); await c.settle();
    expect(c.api.state().applied).toMatchObject({ provider: "gitlab", milestone: "Sprint 5", state: "opened" });
    expect(lists()).toHaveLength(before + 1);
    expect(c.find("issues", "list").request).toMatchObject({ read: { action: "list", page: 1, query: { milestone: "Sprint 5" } } });
    c.api.setMilestone({ kind: "none" }); await c.settle();
    expect(c.api.state().applied.milestone).toBe("None");
    expect(c.api.state().queryMilestone).toEqual({ kind: "none" });
    c.api.setMilestone({ kind: "all" }); await c.settle();
    expect(c.api.state().applied.milestone).toBeNull();
    // Browsing and filtering never fetch per-issue detail or the repository milestone list.
    expect(c.requests.filter(value => value.kind === "issues" && value.request.read?.action !== "list")).toEqual([]);
    c.api.setQuery({ provider: "github", qualifiers: 'is:open milestone:"Old release" label:bug' });
    c.api.setMilestone({ kind: "title", title: "Sprint 5" }); await c.settle();
    expect(c.api.state().applied.qualifiers).toBe('is:open label:bug milestone:"Sprint 5"');
    expect(c.api.state().queryMilestone).toEqual({ kind: "title", title: "Sprint 5" });
    c.api.setMilestone({ kind: "none" }); await c.settle();
    expect(c.api.state().applied.qualifiers).toBe("is:open label:bug no:milestone");
  } finally { c.dispose(); }
});

test("the Filters milestone picker replaces the milestone instead of stacking qualifiers", async () => {
  const c = await consumer();
  try {
    await acquire(c);
    const loading = c.api.loadMetadata("milestones"), held = c.find("issues", "metadata");
    held.resolve(response(held, "metadata", { items: [{ id: "51", name: "Sprint 5", description: null }, { id: "52", name: "Sprint 6", description: null }], next_page: null, truncated: false })); await loading; await c.settle();
    expect(c.api.state().milestoneChoices).toEqual(["Sprint 5", "Sprint 6"]);
    c.api.setQuery({ provider: "github", qualifiers: "is:open" });
    c.api.pickMetadata("milestones", "51"); c.api.pickMetadata("milestones", "52"); await c.settle();
    expect(c.api.state().draft.qualifiers).toBe('is:open milestone:"Sprint 6"');
  } finally { c.dispose(); }
});

test("Milestones loads lazily once, filters by state and opens Issues filtered to the milestone with closed issues", async () => {
  const c = await consumer();
  try {
    await acquire(c);
    const milestoneReads = () => c.requests.filter(value => value.kind === "issues" && value.request.read?.action === "milestones");
    expect(milestoneReads()).toHaveLength(0);
    c.api.showSection("milestones"); await c.settle();
    const held = c.find("issues", "milestones");
    expect(held.request as unknown).toEqual({ read: { action: "milestones", state: "open", page: 1 }, offline: false });
    const sprint = { milestone: { id: "51", title: "Sprint 12", state: "open", due_date: "2026-11-01" }, progress: { total: 12, closed: 7 } };
    held.resolve(response(held, "milestones", { items: [sprint], next_page: null, truncated: false })); await c.settle();
    expect(c.api.state().milestones.snapshot.data.value.items).toEqual([sprint]);
    // Leaving and returning reuses the loaded page; state changes and Refresh read again.
    c.api.showSection("issues"); await c.settle(); c.api.showSection("milestones"); await c.settle();
    expect(milestoneReads()).toHaveLength(1);
    c.api.showMilestones("closed"); await c.settle();
    expect(c.find("issues", "milestones").request.read as unknown).toEqual({ action: "milestones", state: "closed", page: 1 });
    c.api.refreshMilestones(); await c.settle();
    expect(milestoneReads()).toHaveLength(3);
    const lists = c.requests.filter(value => value.kind === "issues" && value.request.read?.action === "list").length;
    c.api.openMilestone("Sprint 12"); await c.settle();
    expect(c.api.state().section).toBe("issues");
    expect(c.api.state().applied).toMatchObject({ provider: "gitlab", milestone: "Sprint 12", state: "all" });
    expect(c.requests.filter(value => value.kind === "issues" && value.request.read?.action === "list")).toHaveLength(lists + 1);
    expect(c.find("issues", "list").request.read).toMatchObject({ page: 1, query: { milestone: "Sprint 12", state: "all" } });
    c.api.setQuery({ provider: "github", qualifiers: 'is:open milestone:"Old" label:bug' });
    c.api.openMilestone("Sprint 12"); await c.settle();
    expect(c.api.state().applied.qualifiers).toBe('label:bug milestone:"Sprint 12"');
  } finally { c.dispose(); }
});

test("native qualifiers typed in search text never stack with the milestone and state controls", async () => {
  const c = await consumer();
  try {
    await acquire(c);
    c.api.setQuery({ provider: "github", qualifiers: "is:open label:bug" }, 'is:closed milestone:"Old" login failure');
    c.api.openMilestone("Sprint 12"); await c.settle();
    // Exactly one milestone and no state qualifier (state = all); free text survives.
    expect(c.api.state().applied.qualifiers).toBe('label:bug milestone:"Sprint 12" login failure');
    expect(c.api.state().searchText).toBe("login failure");
    c.api.setQuery(c.api.state().draft, 'milestone:"Old" no:milestone login');
    c.api.setMilestone({ kind: "title", title: "Sprint 13" }); await c.settle();
    expect(c.api.state().applied.qualifiers).toBe('label:bug milestone:"Sprint 13" login');
    c.api.setQuery(c.api.state().draft, "state:open is:closed login");
    c.api.setState("open"); await c.settle();
    expect(c.api.state().applied.qualifiers).toBe('label:bug milestone:"Sprint 13" is:open login');
    c.api.loadMetadata("milestones"); const held = c.find("issues", "metadata");
    held.resolve(response(held, "metadata", { items: [{ id: "51", name: "Sprint 14", description: null }], next_page: null, truncated: false })); await c.settle();
    c.api.setQuery(c.api.state().draft, 'milestone:"Old" login');
    c.api.pickMetadata("milestones", "51"); c.api.applyFilter(); await c.settle();
    expect(c.api.state().applied.qualifiers).toBe('label:bug is:open milestone:"Sprint 14" login');
  } finally { c.dispose(); }
});

test("Tasks falls back to the open thread and returns to the inbox without a project context", async () => {
  const c = await consumer();
  try {
    c.api.fallbackToThread(); await c.settle();
    expect(c.api.state().taskTarget).toEqual({ machineId: "machine", projectId: "project" });
    expect(c.api.state().view).toBe("tasks");
    c.api.clearContext(); await c.settle();
    expect(c.api.state().view).toBe("inbox");
    expect(c.api.state().repository).toBeNull();
  } finally { c.dispose(); }
});

test("unconnected projects report only their own cached status and Retry refreshes it", async () => {
  for (const status of [{ state: "needs_account" }, { state: "unknown_host" }, { state: "unavailable", message: "Access denied" }, { state: "no_remote" }] as const) {
    const c = await consumer();
    try {
      c.api.unresolveProject(); await c.settle();
      const held = c.find("connections");
      expect(held.request).toMatchObject({ op: "cached", machineId: "machine" });
      const connection: ForgeProjectConnection = { project_id: "project", host: "git.example.test", origin: null, path: "group/repo", status };
      held.resolve([{ ...connection, project_id: "unrelated", host: "other.example.test" }, connection]); await c.settle();
      expect(c.api.state().projectConnection).toEqual(connection);
      expect(c.api.state().connectionBusy).toBe(false);
      expect(c.api.state().repository).toBeNull();
      c.api.retryConnection(); await c.settle();
      expect(c.find("connections").request.op).toBe("refresh");
    } finally { c.dispose(); }
  }
});

test("connected project discovery opens issues without waiting for project publication", async () => {
  const c = await consumer();
  try {
    c.api.unresolveProject(); await c.settle();
    c.find("connections").resolve([{ project_id: "project", host: "git.example.test", origin: issue.handle.origin, path: "group/repo", status: { state: "connected", repository: { origin: issue.handle.origin, id: issue.handle.repository }, account: "account" } }]); await c.settle();
    await acquire(c);
    expect(c.api.state().repository).toEqual({ origin: issue.handle.origin, id: issue.handle.repository });
  } finally { c.dispose(); }
});

test("project discovery cannot publish after a project switch", async () => {
  const c = await consumer();
  try {
    c.api.addMachine("remote"); c.api.unresolveProject(); await c.settle();
    const held = c.find("connections");
    c.api.setTarget("remote"); await c.settle();
    held.resolve([{ project_id: "project", host: "obsolete.example.test", status: { state: "unknown_host" } }]); await c.settle();
    expect(c.api.state().machineId).toBe("remote");
    expect(c.api.state().projectConnection).toBeNull();
    expect(c.api.state().connectionBusy).toBe(false);
  } finally { c.dispose(); }
});

test("non-Git projects do not resolve a forge repository and can open project schedules", async () => {
  const c = await consumer();
  try {
    c.api.markNonGit(); await c.settle();
    expect(c.api.state().repository).toBeNull();
    expect(c.api.state().selection).toBeNull();
    expect(c.api.state().connectionBusy).toBe(false);
    expect(c.requests.filter(value => value.kind === "connections")).toHaveLength(0);
    c.api.showSchedules(); await c.settle();
    expect(c.api.state().section).toBe("schedules");
    expect(c.api.state().taskTarget).toEqual({ machineId: "machine", projectId: "project" });
  } finally { c.dispose(); }
});

test("project discovery rejects obsolete completions after connection or repository identity changes", async () => {
  for (const kind of ["generation", "server_id", "repository_key", "repository_stable"]) for (const failure of [false, true]) {
    const c = await consumer();
    try {
      c.api.unresolveProject(); await c.settle();
      const obsolete = c.find("connections");
      c.api.advanceProjectAuthority(kind); await c.settle();
      const current = c.find("connections");
      expect(current).not.toBe(obsolete);
      if (failure) obsolete.reject(new Error("obsolete connection error"));
      else obsolete.resolve([{ project_id: "project", host: "obsolete.example.test", status: { state: "unknown_host" } }]);
      await c.settle();
      expect(c.api.state().projectConnection).toBeNull();
      expect(c.api.state().connectionError).toBe("");
      expect(c.api.state().connectionBusy).toBe(true);
      current.resolve([{ project_id: "project", host: "current.example.test", status: { state: "needs_account" } }]); await c.settle();
      expect(c.api.state().projectConnection.host).toBe("current.example.test");
      expect(c.api.state().connectionBusy).toBe(false);
    } finally { c.dispose(); }
  }
});

test("cached project connections retire when connection generation, server id, or repository identity changes", async () => {
  for (const kind of ["generation", "server_id", "repository_key", "repository_stable"]) {
    const c = await consumer();
    try {
      c.api.unresolveProject(); await c.settle();
      c.find("connections").resolve([{ project_id: "project", host: "git.example.test", status: { state: "connected", repository: { origin: issue.handle.origin, id: issue.handle.repository }, account: "account" } }]); await c.settle();
      await acquire(c);
      c.api.advanceProjectAuthority(kind); await c.settle();
      expect(c.api.state().projectConnection).toBeNull();
      expect(c.api.state().repository).toBeNull();
      expect(c.api.state().selection).toBeNull();
      expect(c.api.state().selected).toBeNull();
      expect(c.api.state().connectionBusy).toBe(true);
    } finally { c.dispose(); }
  }
});

test("automatic account discovery cannot restore a connection for an obsolete project identity", async () => {
  const c = await consumer();
  try {
    c.find("account").reject(new UiError({ class: "auth", code: "forge_actor_missing", message: "Missing", correlation_id: "test", retry: { kind: "never" } })); await c.settle();
    const obsolete = c.find("connections");
    c.api.advanceProjectAuthority("repository_key"); await c.settle();
    const count = c.requests.length;
    obsolete.resolve([{ project_id: "project", host: "obsolete.example.test", status: { state: "unknown_host" } }]); await c.settle();
    expect(c.api.state().projectConnection).toBeNull();
    expect(c.api.state().accountBusy).toBe(true);
    expect(c.requests).toHaveLength(count);
  } finally { c.dispose(); }
});
