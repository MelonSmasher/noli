import { expect, test } from "bun:test";
import { compileModule } from "svelte/compiler";
import { readFile } from "node:fs/promises";
import type { ForgeCiResponse, ForgeCiRun, ForgeCiSelection, ForgeMutationIdentity, ForgeResourceHandle, ForgeWriteProposal, ProgressPolicy } from "@melonsmasher/noli-contracts";
import * as reviews from "../forge-reviews";
import * as resources from "../forge-resources";
import * as issues from "../forge-issues";
import * as writes from "../forge-issue-writes";
import * as boards from "../forge-boards";
import * as approvals from "@melonsmasher/noli-presentation/forge";
import * as ci from "../forge-ci";
import * as ciActions from "../forge-ci-actions";
import { recordUiFailure } from "../ui-diagnostics";

interface HeldReply { args: unknown[]; promise: Promise<unknown>; resolve: (value: unknown) => void; reject: (reason: unknown) => void }
type Consumer = "review" | "resource" | "issue" | "board" | "release" | "progress" | "grants" | "create" | "ci" | "explorer";

interface TestHandle { origin: string; account: string; repository: { provider: string; project_id?: string; repository_id?: string; node_id?: string }; kind: string; resource: { type: string; id: string; number: string | null; node_id?: string }; web_url: string }
interface TestIdentity { origin: string; stable: TestHandle["repository"]; remote: string; forge: string; web_url: string }
type TestReadOwner = { type: "thread"; thread_id: string } | { type: "repository"; repository: { origin: string; id: TestHandle["repository"] }; account: string };
interface Fixture {
  handle: TestHandle; repositoryHandle: TestHandle;
  selection: { machineId: string; owner: TestReadOwner; connectionGeneration: number; authorizationGeneration: number };
  context: { repository: { origin: string; id: TestHandle["repository"] }; account: string; authorization_generation: number; binding_generation: number; origin_revision: number; cache_policy: null };
  publication: Array<{ origin: { id: string; revision: number; web_base: string; name: string }; accounts: Array<{ id: string; origin: string; user_id: string; authorization_generation: number; state: string; login: string; actor: { id: string; login: string } }> }>;
  workspace: { target: TestIdentity; remotes: Array<{ name: string; push_url: string; identity: TestIdentity }>; branch: string; head: string; upstream: string; default_branch: string };
  detail: { handle: TestHandle; title: string; body: string; base_ref: string; head_ref: string; draft: boolean; open: boolean; actor: { id: string; login: string }; revision: { head_sha: string; base_sha: string; start_sha: string; updated_at: string }; reviewers: Array<{ id: string; login: string; display_name: string }>; permissions: { update: boolean; request_reviewers: boolean; comment: boolean } };
}
interface ConsumerState {
  error: string | null; data?: unknown; feedback?: string; replies?: unknown; title?: string; reviewers?: string; people?: unknown[]; peopleBusy?: boolean;
  closed?: number; prepared?: unknown[]; policy?: unknown; loading?: boolean; saving?: boolean; grants?: unknown[]; notice?: string; action?: string | null;
  selected?: { tag: string } | null; observedTag?: unknown; currentTag?: { name: string } | null; objectSha?: string; remote?: string; remoteUrl?: string;
  accountState?: string; submitting?: boolean;
  privateSelection?: string; triggerToken?: string; configResult?: unknown;
}
interface CommonConsumerApi {
  state(): ConsumerState;
  replaceServer(): void; publish(): void; replaceAccount(): void; revokeAccount(): void;
  rebind(): void; replaceThread(): void; leave(): void; disconnect(): void;
  head(): void; binding(): void; activity(): void; approvalRevision(): void;
}
interface ConsumerMethods {
  review: { read(): unknown; selectReviewer(value: { id: string; name: string }, checked: boolean): void; requestReviewers(): unknown; loadPeople(): unknown; feedback(value: string): void };
  resource: { read(): unknown; link(): unknown; prepare(proposal: ForgeWriteProposal): unknown };
  issue: { read(): unknown; prepare(): unknown };
  board: { choose(id: { provider: string; id: string }): unknown; editItem(item: { handle: TestHandle; updated_at: string; fields: unknown[]; title: string }): void; prepare(): unknown; outcome(): unknown };
  release: { read(): unknown; open(value: ReturnType<typeof release>): unknown; link(): unknown; prepare(): unknown; deleteTag(): unknown; prefill(): void; newRelease(): void };
  progress: { save(value: ProgressPolicy): unknown };
  grants: { expand(): void; read(): unknown; issue(): unknown; revoke(id: string): unknown; unavailable(): void };
  create: { prepare(): unknown };
  ci: { read(): unknown; prepare(): unknown; unavailable(): void; replaceContext(): void; replacePartition(): void; selectPrivate(secret: string): unknown; revokePrivate(): unknown; triggerInputs(values: Record<string,string>): unknown; config(): unknown };
  explorer: { link(url: string): unknown; globalLink(url: string): unknown; select(value: ForgeCiSelection): unknown; replaceContext(): void; replaceOwner(): void; replaceSelection(): void; unavailable(): void };
}
type ConsumerApi<K extends Consumer> = CommonConsumerApi & ConsumerMethods[K];
interface Mounted<K extends Consumer = Consumer> { kind: K; api: ConsumerApi<K>; requests: HeldReply[]; globalToasts: unknown[]; settle: () => Promise<void>; dispose: () => void; fixture: Fixture }

const commonMethods = ["state", "replaceServer", "publish", "replaceAccount", "revokeAccount", "rebind", "replaceThread", "leave", "disconnect", "head", "binding", "activity", "approvalRevision"] as const satisfies ReadonlyArray<keyof CommonConsumerApi>;
const consumerMethods = {
  review: ["read", "selectReviewer", "requestReviewers", "loadPeople", "feedback"],
  resource: ["read", "link", "prepare"], issue: ["read", "prepare"],
  board: ["choose", "editItem", "prepare", "outcome"],
  release: ["read", "open", "link", "prepare", "deleteTag", "prefill", "newRelease"],
  progress: ["save"], grants: ["expand", "read", "issue", "revoke", "unavailable"],
  create: ["prepare"],
  ci: ["read", "prepare", "unavailable", "replaceContext", "replacePartition", "selectPrivate", "revokePrivate", "triggerInputs", "config"],
  explorer: ["link", "globalLink", "select", "replaceContext", "replaceOwner", "replaceSelection", "unavailable"],
} as const satisfies { [K in Consumer]: ReadonlyArray<keyof ConsumerMethods[K]> };

function method(value: unknown, name: string): (...args: unknown[]) => unknown {
  if (!value || typeof value !== "object") throw new Error(`Missing consumer object for ${name}`);
  const fn: unknown = Reflect.get(value, name);
  if (typeof fn !== "function") throw new Error(`Missing consumer method ${name}`);
  return (...args) => Reflect.apply(fn, value, args);
}

function assertConsumerState(value: unknown): asserts value is ConsumerState {
  if (!value || typeof value !== "object" || !("error" in value) || value.error !== null && typeof value.error !== "string") throw new Error("Invalid consumer error state");
  for (const key of ["feedback", "title", "reviewers", "notice", "objectSha", "remote", "remoteUrl", "accountState"] as const) {
    const field: unknown = Reflect.get(value, key);
    if (field !== undefined && typeof field !== "string") throw new Error(`Invalid consumer ${key} state`);
  }
  for (const key of ["peopleBusy", "loading", "saving", "submitting"] as const) {
    const field: unknown = Reflect.get(value, key);
    if (field !== undefined && typeof field !== "boolean") throw new Error(`Invalid consumer ${key} state`);
  }
  for (const key of ["people", "prepared", "grants"] as const) {
    const field: unknown = Reflect.get(value, key);
    if (field !== undefined && !Array.isArray(field)) throw new Error(`Invalid consumer ${key} state`);
  }
  for (const [key, label] of [["selected", "tag"], ["currentTag", "name"]] as const) {
    const field: unknown = Reflect.get(value, key);
    if (field !== undefined && field !== null && (typeof field !== "object" || typeof Reflect.get(field, label) !== "string")) throw new Error(`Invalid consumer ${key} state`);
  }
  const closed: unknown = Reflect.get(value, "closed"), action: unknown = Reflect.get(value, "action");
  if (closed !== undefined && typeof closed !== "number" || action !== undefined && action !== null && typeof action !== "string") throw new Error("Invalid consumer outcome state");
}

function assertConsumerApi<K extends Consumer>(value: unknown, kind: K): asserts value is ConsumerApi<K> {
  for (const name of [...commonMethods, ...consumerMethods[kind]]) method(value, name);
  assertConsumerState(method(value, "state")());
}

function assertConsumer<K extends Consumer>(value: Mounted, kind: K): asserts value is Mounted<K> {
  if (value.kind !== kind) throw new Error(`Expected ${kind} consumer, got ${value.kind}`);
}

function deferred(args: unknown[]): HeldReply {
  let resolve!: (value: unknown) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<unknown>((yes, no) => { resolve = yes; reject = no; });
  return { args, promise, resolve, reject };
}

function fixture(): Fixture {
  const origin = "https://forge.example", account = "019a12a0-0000-7000-8000-000000000181";
  const repository = { provider: "gitlab", project_id: "71" };
  const handle = { origin, account, repository, kind: "issue", resource: { type: "gitlab", id: "170", number: "17" }, web_url: `${origin}/team/repo/-/issues/17` };
  const repositoryHandle = { ...handle, kind: "repository", resource: { type: "gitlab", id: "71", number: null }, web_url: `${origin}/team/repo` };
  const identity = { origin, stable: repository, remote: "origin", forge: "gitlab", web_url: repositoryHandle.web_url };
  const selection: Fixture["selection"] = { machineId: "machine", owner: { type: "thread", thread_id: "thread" }, connectionGeneration: 1, authorizationGeneration: 1 };
  const context = { repository: { origin, id: repository }, account, authorization_generation: 1, binding_generation: 1, origin_revision: 1, cache_policy: null };
  const publication = [{ origin: { id: origin, revision: 1, web_base: origin, name: "Forge" }, accounts: [{ id: account, origin, user_id: "19", authorization_generation: 1, state: "ready", login: "actor", actor: { id: "19", login: "actor" } }] }];
  const workspace = { target: identity, remotes: [{ name: "origin", push_url: "ssh://git@forge.example/team/repo.git", identity }], branch: "topic", head: "1".repeat(40), upstream: "origin/topic", default_branch: "main" };
  const review = { ...handle, kind: "review", web_url: `${origin}/team/repo/-/merge_requests/17` };
  const detail = { handle: review, title: "Private title", body: "Private body", base_ref: "main", head_ref: "topic", draft: false, open: true, actor: { id: "19", login: "actor" }, revision: { head_sha: "1".repeat(40), base_sha: "2".repeat(40), start_sha: "3".repeat(40), updated_at: "2026-10-12T12:00:00Z" }, reviewers: [{ id: "42", login: "alice", display_name: "Alice" }], permissions: { update: true, request_reviewers: true, comment: true } };
  return { handle, repositoryHandle, selection, context, publication, workspace, detail };
}

function approvalView(f: Fixture, state = "pending", mutation = "prepared", target = f.handle) {
  const principal: ForgeMutationIdentity["owner"] = { kind: "rpc", session_id: "fixture-session" };
  return {
    approval: { binding: { operation_id: "operation", digest: "digest", created_ms: 1, expires_ms: 8_000_000_000_000, prepared_revision: 1, tier: "operation", owner: { server_id: "server", subject: { kind: "thread", thread_id: "thread" }, principal } }, state },
    operation: { identity: { operation_id: "operation", command_id: "command", owner: principal, context: f.context, target, subject: { kind: "thread", thread_id: "thread" }, actor: { account: f.context.account, origin: f.handle.origin, user_id: "19", login: "actor", authorization_generation: 1, binding_generation: 1 }, payload: { kind: "issue", mutation: { action: "comment", body: "Comment" } }, precondition: { kind: "updated_at", value: "2026-10-12T12:00:00Z" } }, revision: 1, state: mutation, evidence: null },
    grant_class: "issue_comment",
  };
}
function boardView(f: Fixture, state = "pending", mutation = "prepared") {
  const view = approvalView(f, state, mutation);
  return { ...view, operation: { ...view.operation, identity: { ...view.operation.identity, payload: { kind: "board", mutation: { action: "move", board_id: "1", source: { id: "1", name: "First", scope: { type: "label", name: "First" } }, target: { id: "2", name: "Second", scope: { type: "label", name: "Second" } } } } } } };
}
function releaseView(f: Fixture) {
  const view = approvalView(f, "pending", "prepared", f.repositoryHandle);
  return { ...view, operation: { ...view.operation, identity: { ...view.operation.identity, payload: { kind: "release", operation: { action: "server_unsigned_tag", name: "v3", target_sha: "1".repeat(40) } }, precondition: { kind: "create" } } } };
}
function snapshot(f: Fixture, type: string, value: unknown) {
  return { owner: f.selection.owner, context: f.context, snapshot: { data: { type, value }, freshness: { state: "fresh" }, fetched_ms: 1 } };
}
function reviewResponse(f: Fixture) {
  return { result: { context: f.context, snapshot: { data: { kind: "detail", data: f.detail }, freshness: { state: "fresh" }, fetched_ms: 1 } } };
}
function resourceResponse(f: Fixture) {
  return { resource: { handle: f.handle, data: { kind: "issue", data: { title: "Private title", body: "Private body" } } }, freshness: { state: "fresh" }, fetched_ms: 1 };
}
function statusResponse() {
  return { result: { type: "status", policy: { revision: 1, policy: "ask" }, admission: { revision: 1, state: "active" }, publication: null, operation: null } };
}

const scripts: Record<Consumer, [string, string]> = {
  review: ["ForgeReview.svelte", "  let detail ="], resource: ["ForgeResourceDetails.svelte", "  let snapshot ="],
  issue: ["issues/IssueEditor.svelte", "  let title ="], board: ["issues/BoardPane.svelte", "  let choices ="],
  release: ["releases/ReleasePane.svelte", "  const reader ="], progress: ["../tasks/TaskProgressControls.svelte", "  let policy ="],
  grants: ["ForgeGrants.svelte", "  let expanded ="], create: ["CreateReviewDialog.svelte", "  const owner ="],
  ci: ["ForgeCiControls.svelte", "  let open ="],
  explorer: ["ForgeCiExplorer.svelte", "  let response ="],
};

function productionBlock(source: string, marker: string, closer = "\n}"): string {
  const start = source.indexOf(marker), end = source.indexOf(closer, start);
  if (start < 0 || end < start) throw new Error(`Missing production block ${marker}`);
  return source.slice(start, end + closer.length);
}

// Compile the real production scripts and pure helpers; only transport and DOM lifecycle are seams.
async function consumer<K extends Consumer>(kind: K, f = fixture()): Promise<Mounted<K>> {
  const [filename, marker] = scripts[kind];
  const source = await readFile(new URL(filename, import.meta.url), "utf8");
  const start = source.indexOf(marker), end = source.indexOf("</script>", start);
  if (start < 0 || end < start) throw new Error(`Missing consumer script in ${filename}`);
  const releaseSource = kind === "release" ? await readFile(new URL("../forge-releases.ts", import.meta.url), "utf8") : "";
  const releaseHelpers = releaseSource.slice(releaseSource.indexOf("export class ReleaseReader")).replace(/^export /gm, "");
  const errorSource = kind === "create" || kind === "explorer" ? await readFile(new URL("../api.ts", import.meta.url), "utf8") : "";
  const errorStart = errorSource.indexOf("export class UiError");
  const errorClass = errorStart < 0 ? "" : errorSource.slice(errorStart, errorSource.indexOf("\n}\n", errorStart) + 2).replace(/^export /, "");
  let nativeLinkApi = "", storeLink = "", toastError = "";
  if (kind === "explorer") {
    const helpersStart = errorSource.indexOf("const ERROR_CLASSES"), shellStart = errorSource.indexOf("async function shell");
    if (helpersStart < 0 || shellStart < helpersStart) throw new Error("Missing native error conversion");
    nativeLinkApi = errorSource.slice(helpersStart, shellStart) + productionBlock(errorSource, "async function shell") + "\n" + productionBlock(errorSource, "export function openLink").replace(/^export /, "");
    storeLink = productionBlock(await readFile(new URL("../store.svelte.ts", import.meta.url), "utf8"), "  async openLink(", "\n  }");
    toastError = productionBlock(await readFile(new URL("../toasts.svelte.ts", import.meta.url), "utf8"), "  error(err:", "\n  }");
  }
  const requests: HeldReply[] = [];
  const globalToasts: unknown[] = [];
  const exposers: Record<Consumer, string> = {
    review: 'read: refresh, selectReviewer, requestReviewers, loadPeople, feedback(value) { feedback = value; replies = { old: value }; title = value; }, state() { return { data: detail, error, busy, feedback, replies, title, reviewers, people, peopleBusy, peopleError, closed, prepared }; }',
    resource: 'read: load, link: openSource, prepare: prepareReview, state() { return { data: snapshot, error, busy, closed, prepared }; }',
    issue: 'read: review, prepare: requestApproval, state() { return { reviewed, error, busy, status, prepared }; }',
    board: 'choose(id) { selected = JSON.stringify(id); return chooseBoard(); }, editItem(item) { edit = item; targetList = "2"; }, prepare: propose, outcome: checkOutcome, state() { return { pending, pendingApproval, error, notice, busy, reconciling, prepared }; }',
    release: 'read: load, open, link: openUpstream, prepare: () => propose({ action: "server_unsigned_tag", name: "v3", target_sha: "1".repeat(40) }), deleteTag: deleteObservedTag, prefill: prefillRemote, newRelease, state() { return { selected, observedTag, currentTag, objectSha, remote, remoteUrl, error, busy, notice, prepared }; }',
    progress: 'save, state() { return { policy, progress, outcome, admission, acceptance, error, saving, loading }; }',
    grants: 'expand() { expanded = true; }, read: load, issue, revoke: id => mutate(id, { op: "revoke_grant", grant_id: id }, "Revoked"), state() { return { grants, notice, error, loading, action, expanded }; }',
    create: 'prepare: () => submit({ preventDefault() {} }), state() { return { accountState, accountNotice, error, submitting, closed, prepared }; }',
    ci: 'read: inspect, prepare: () => propose({ action: "trigger_pipeline", git_ref: "main", sha: "1".repeat(40), variables: {} }), selectPrivate(secret) { triggerMode = "private_token"; triggerId = "88"; triggerToken = secret; return selectPrivateTrigger(); }, revokePrivate: revokeSelectedTrigger, triggerInputs(selected) { inputValues = selected; return trigger(); }, config: () => readConfig({kind:"config"}), state() { return { options, operation, approval, error, busy, prepared, privateSelection, triggerToken, configResult }; }',
    explorer: 'link: openSource, globalLink: url => store.openLink(url), select, replaceContext() { context = { ...context }; }, replaceOwner() { context = { ...context, owner: { type: "thread", thread_id: "other" } }; }, replaceSelection() { context = { ...context, selection: { git_ref: "next" } }; }, unavailable() { store.openReadOnly = true; }, state() { return { error, data: response, busy }; }',
  };
  const code = `
    import { tick, untrack } from "svelte";
    export function mount(send, helpers, f, recordToast) {
      let api;
      const mountHooks = [];
      const destroyHooks = [];
      const onDestroy = fn => destroyHooks.push(fn);
      const onMount = fn => mountHooks.push(fn);
      const dispose = $effect.root(() => {
        const { reviewProposal, reviewBody, reviewerIdentities, isForgeResourceOwner, resourceLabel, resourceIdentifier, freshnessText,
          approvalSubject, canDraftIssue, editableIssueBody, issueActionTitle, issueProposal, sortedIssueValues, issueHandleKey, issueNumber,
          issueFetchLabel, BoardReader, fieldValueLabel, groupBoardItems, projectFieldValue, approvalSubjectKey, approvalUnavailable,
          approvalText, grantStatus, repositoryIdentifier, ciIdentity, ciSelection, ciApprovalSubject, ciControls, recordUiFailure } = helpers;
        const machineId = "machine", threadId = "thread", attemptId = "attempt";
        const handle = ${kind === "review" ? "f.detail.handle" : "f.handle"};
        let transportOnline = $state(true);
        const serverValue = forges => ({ generation: 1, info: { server_id: "server", forges, forge_approval_revision: 1 }, threads: { thread: { revision: 1, activity: [] } } });
        const store = $state({ servers: { machine: serverValue(f.publication) }, open: { machineId, id: threadId, key: "owner" }, openSummary: { binding_id: "binding", title: "Review" }, workspaceGit: f.workspace, openReadOnly: false, viewingSuperseded: false, closing: false,
          isConnected: () => transportOnline, ${kind === "explorer" ? storeLink : 'openLink: (...args) => send("link", ...args)'}, runGitAction: (...args) => send("git", ...args), gitBusy: false });
        const clientCall = send, readForgeResource = send, readForgeIssues = send, readForgeReleases = send;
        const readForgeBoards = (...args) => send("board.read", ...args);
        const readIssueWrite = (...args) => send("issue.read", ...args), prepareIssueWrite = (...args) => send("issue.prepare", ...args), issueDrafts = (...args) => send("issue.draft", ...args);
        ${kind === "explorer" ? 'const invoke = (command, args) => send(command, args);' : 'const openLink = (...args) => send("link", ...args);'}
        const window = { confirm: () => true }, document = { activeElement: null };
        const HTMLElement = class {};
        const settingsScope = { select() {} };
        ${errorClass}
        ${nativeLinkApi}
        let closed = 0, prepared = [];
        const onclose = () => closed++, onprepared = operation => prepared.push(operation), onpending = () => prepared.push("native"), onsaved = () => {}, onissue = () => {};
        const onprepare = (...args) => send("review.prepare", ...args);
        const toasts = { push(value) { prepared.push("toast"); recordToast(value); }, ${toastError} };
        ${["issue", "board", "release"].includes(kind) ? "let selection = $state(f.selection);" : ""}
        ${["review", "issue", "board"].includes(kind) ? "let offline = $state(false);" : ""}
        ${kind === "issue" ? 'const target = handle, initial = { action: "comment", body: "Comment" }, base = null, saved = null, children = [], metadata = { labels: [], milestones: [], assignees: [] };' : ""}
        ${kind === "release" ? "const connected = $derived(store.isConnected(machineId)); const publication = $derived(store.servers.machine.info.forges);" : ""}
        ${kind === "grants" ? 'let context = $state({ machineId, subject: { kind: "thread", thread_id: threadId }, available: true }); let view = $state(f.view); let disabled = $state(false);' : ""}
        ${kind === "ci" ? 'let context = $state({ machineId, owner: f.selection.owner, selection: { git_ref: "main", sha: "1".repeat(40) } }); let partition = $state(f.context); const run = undefined, job = undefined, freshness = { state: "fresh" }, onchanged = undefined;' : ""}
        ${kind === "explorer" ? 'let context = $state({ machineId, owner: f.selection.owner, selection: { git_ref: "main", sha: "1".repeat(40) } }); const onselect = undefined, onresource = undefined;' : ""}
        ${releaseHelpers}
        ${source.slice(start, end)}
        api = {
          replaceServer() { store.servers.machine = serverValue(store.servers.machine.info.forges); },
          publish() { store.servers.machine.info.forges = structuredClone(f.publication); },
          replaceAccount() { const accounts = store.servers.machine.info.forges[0].accounts; accounts[0] = { ...accounts[0] }; },
          revokeAccount() { store.servers.machine.info.forges[0].accounts[0].authorization_generation++; },
          rebind() { store.workspaceGit.target = { ...store.workspaceGit.target, remote: "other" }; },
          replaceThread() { store.open = { ...store.open }; },
          leave() { store.open = { machineId: "other", id: "other", key: "other" }; },
          disconnect() { transportOnline = false; },
          head() { store.workspaceGit.head = "2".repeat(40); },
          binding() { store.openSummary.binding_id = "new-binding"; },
          activity() { store.servers.machine.threads.thread.revision++; },
          approvalRevision() { store.servers.machine.info.forge_approval_revision++; },
          ${kind === "grants" ? "unavailable() { context.available = false; }," : ""}
          ${kind === "ci" ? 'unavailable() { store.openReadOnly = true; }, replaceContext() { context = { ...context }; }, replacePartition() { partition = { ...partition }; },' : ""}
          ${exposers[kind]}
        };
      });
      const cleanups = mountHooks.map(fn => fn()).filter(fn => typeof fn === "function");
      let disposed = false;
      return { api: () => api, dispose() { if (disposed) return; disposed = true; cleanups.forEach(fn => fn()); destroyHooks.forEach(fn => fn()); dispose(); } };
    }
  `;
  // Preserve bare dependency reads until Svelte compiles them into reactive accesses.
  const js = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(code);
  const compiled = compileModule(js, { filename: `${filename}.authority.svelte.js`, generate: "client", dev: false }).js.code;
  const internal = new URL("../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const runtime: unknown = await import(internal);
  const flush = method(runtime, "flush"), tick = method(runtime, "tick");
  // The compiled production script has a runtime data: URL; no static import can name it.
  const module: unknown = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const mounted = method(module, "mount")((...args: unknown[]) => { const value = deferred(args); requests.push(value); return value.promise; }, { ...reviews, ...resources, ...issues, ...writes, ...boards, ...approvals, ...ci, ...ciActions, recordUiFailure }, { ...f, view: approvalView(f) }, (value: unknown) => { globalToasts.push(value); });
  const api = method(mounted, "api")(), dispose = method(mounted, "dispose");
  assertConsumerApi(api, kind);
  const state = method(api, "state");
  api.state = () => { const value = state(); assertConsumerState(value); return value; };
  async function settle() { for (let i = 0; i < 3; i++) { flush(); await Promise.resolve(); await tick(); } flush(); }
  await settle();
  return { kind, api, requests, globalToasts, settle, dispose: () => { dispose(); }, fixture: f };
}
function latest(m: Mounted, command?: string, action?: string) {
  const call = m.requests.findLast(call => {
    if (!command) return true;
    if (call.args[0] === command) return true;
    const envelope = call.args[1];
    if (!envelope || typeof envelope !== "object" || !("command" in envelope) || envelope.command !== command || !("request" in envelope)) return false;
    const request = envelope.request;
    if (!action) return true;
    if (!request || typeof request !== "object") return false;
    return "op" in request && request.op === action || "type" in request && request.type === action
      || "read" in request && !!request.read && typeof request.read === "object" && "action" in request.read && request.read.action === action;
  });
  if (!call) throw new Error(`Missing ${command ?? "consumer"} request ${action ?? ""}`);
  return call;
}

for (const kind of ["review", "resource"] as const) {
  test(`${kind} clears private content and rejects held success after an identical raw server replacement`, async () => {
    const m = await consumer(kind);
    const response = () => kind === "review" ? reviewResponse(m.fixture) : resourceResponse(m.fixture);
    try {
      latest(m).resolve(response()); await m.settle();
      expect(m.api.state().data).not.toBeNull();
      if (kind === "review") { assertConsumer(m, "review"); m.api.feedback("Private feedback"); }
      const pending = m.api.read(); await m.settle(); const old = latest(m);
      m.api.replaceServer(); await m.settle();
      expect(m.api.state().data).toBeNull();
      if (kind === "review") expect(m.api.state()).toMatchObject({ feedback: "", replies: {}, title: "" });
      old.resolve(response()); await pending; await m.settle();
      expect(m.api.state().data).toBeNull(); expect(m.api.state().closed).toBe(0);
    } finally { m.dispose(); }
  });
  for (const change of ["publish", "replaceAccount", "rebind", "replaceThread", "leave", "disconnect", "dispose"] as const) {
    test(`${kind} rejects held errors after ${change}`, async () => {
      const m = await consumer(kind);
      try {
        const pending = m.api.read(); await m.settle(); const old = latest(m);
        if (change === "dispose") m.dispose(); else { m.api[change](); await m.settle(); }
        old.reject(new Error("Obsolete private error")); await pending; await m.settle();
        expect(m.api.state().error).not.toContain("Obsolete");
      } finally { m.dispose(); }
    });
  }
}

for (const change of ["replaceServer", "publish", "replaceAccount", "revokeAccount", "disconnect", "dispose"] as const) {
  for (const rejected of [false, true]) {
    test(`progress discards held status ${rejected ? "failure" : "success"} after ${change}`, async () => {
      const m = await consumer("progress");
      try {
        const old = m.requests.slice();
        if (change === "dispose") m.dispose(); else { m.api[change](); await m.settle(); }
        for (const call of old) rejected ? call.reject(new Error("Obsolete status")) : call.resolve(statusResponse());
        await m.settle();
        expect(m.api.state().policy).toBeNull(); expect(m.api.state().error).not.toContain("Obsolete");
        if (change !== "dispose" && change !== "disconnect") expect(m.api.state().loading).toBe(true);
      } finally { m.dispose(); }
    });
    test(`progress discards held policy ${rejected ? "failure" : "success"} after ${change}`, async () => {
      const m = await consumer("progress");
      try {
        m.requests.forEach(call => call.resolve(statusResponse())); await m.settle();
        const pending = m.api.save("off"), old = latest(m, "task.progress", "set_policy");
        if (change === "dispose") m.dispose(); else { m.api[change](); await m.settle(); }
        rejected ? old.reject(new Error("Obsolete policy")) : old.resolve({ result: { type: "policy", policy: { revision: 2, policy: "off" } } });
        await pending; await m.settle();
        expect(m.api.state().error).not.toContain("Obsolete");
        if (change !== "dispose") { expect(m.api.state().policy).toBeNull(); expect(m.api.state().saving).toBe(false); }
      } finally { m.dispose(); }
    });
  }
}

test("GitLab reviewer replacement preserves Alice when Bob is added and keeps exact review preconditions", async () => {
  const m = await consumer("review");
  try {
    latest(m).resolve(reviewResponse(m.fixture)); await m.settle();
    expect(m.api.state().reviewers).toBe("42");
    m.api.selectReviewer({ id: "57", name: "Bob" }, true); m.api.requestReviewers(); await m.settle();
    const call = latest(m, "review.prepare");
    expect(call.args[1]).toEqual({ target: m.fixture.detail.handle, payload: { kind: "review", action: { action: "set_reviewers", users: ["42", "57"] } }, precondition: { kind: "review", head_sha: m.fixture.detail.revision.head_sha, base_sha: m.fixture.detail.revision.base_sha, updated_at: m.fixture.detail.revision.updated_at } });
    call.resolve(undefined); await m.settle();
  } finally { m.dispose(); }
});

for (const change of ["replaceServer", "publish", "replaceAccount", "replaceThread", "rebind", "head", "binding", "disconnect", "dispose"] as const) {
  for (const rejected of [false, true]) {
    test(`comment prepare rejects held ${rejected ? "failure" : "success"} after ${change}`, async () => {
      const m = await consumer("issue");
      try {
        const pending = m.api.prepare();
        latest(m, "issue.read").resolve({ context: m.fixture.context, snapshot: { title: "Issue", body: "Body", labels: [], assignees: [], milestone: null, updated_at: "2026-10-12T12:00:00Z", closed: false } }); await m.settle();
        const old = latest(m, "issue.prepare");
        expect(old.args[3]).toMatchObject({ payload: { kind: "issue", mutation: { action: "comment", body: "Comment" } }, precondition: { kind: "updated_at", value: "2026-10-12T12:00:00Z" } });
        if (change === "dispose") m.dispose(); else { m.api[change](); await m.settle(); }
        rejected ? old.reject(new Error("Obsolete preparation")) : old.resolve({ op: "approval", data: approvalView(m.fixture) });
        await pending; await m.settle();
        expect(m.api.state().prepared).toEqual([]); expect(m.api.state().error).not.toContain("Obsolete");
      } finally { m.dispose(); }
    });
  }
}

test("comment captures upstream precondition and prepares in one current request, without sending", async () => {
  const m = await consumer("issue");
  try {
    const pending = m.api.prepare();
    latest(m, "issue.read").resolve({ context: m.fixture.context, snapshot: { updated_at: "2026-10-12T12:00:00Z", labels: [], assignees: [] } }); await m.settle();
    latest(m, "issue.prepare").resolve({ op: "approval", data: approvalView(m.fixture) }); await pending; await m.settle();
    expect(m.api.state().prepared).toEqual(["operation"]);
    expect(m.requests.map(call => call.args[0])).toEqual(["issue.read", "issue.prepare"]);
  } finally { m.dispose(); }
});

async function readyBoard(m: Mounted<"board">) {
  const f = m.fixture, id = { provider: "gitlab", id: "1" };
  latest(m).resolve(snapshot(f, "boards", { items: [{ id, name: "Board" }], next: null, truncated: false })); await m.settle();
  const pending = m.api.choose(id);
  latest(m).resolve(snapshot(f, "definition", { provider: "gitlab", board_id: "1", can_update: true, lists: [{ id: "1", name: "First", scope: { type: "label", name: "First" } }, { id: "2", name: "Second", scope: { type: "label", name: "Second" } }] })); await m.settle();
  const item = { handle: f.handle, updated_at: "2026-10-12T12:00:00Z", fields: [], title: "Issue" };
  latest(m).resolve(snapshot(f, "items", { items: [item], next: null, truncated: false })); await pending; await m.settle();
  m.api.editItem(item);
}

for (const change of ["replaceServer", "publish", "replaceAccount", "replaceThread", "rebind", "head", "binding", "disconnect", "dispose"] as const) {
  test(`board local preparation never reveals after ${change}`, async () => {
    const m = await consumer("board");
    try {
      await readyBoard(m);
      const pending = m.api.prepare(), old = latest(m, "forge.approvals", "prepare");
      if (change === "dispose") m.dispose(); else { m.api[change](); await m.settle(); }
      old.resolve({ result: { op: "approval", data: boardView(m.fixture) } }); await pending; await m.settle();
      expect(m.api.state().prepared).toEqual([]);
    } finally { m.dispose(); }
  });
}
for (const [decision, expected] of [["pending", /waiting/i], ["approved", /\bapproved\b/i], ["denied", /\bdenied\b/i], ["cancelled", /\bcancelled\b/i], ["revoked", /\brevoked\b/i], ["expired", /\bexpired\b/i]] as const) {
  test(`board uses exact approval ${decision}, not the unchanged Prepared mutation`, async () => {
    const m = await consumer("board");
    try {
      await readyBoard(m);
      const initial = boardView(m.fixture);
      if (decision === "expired") initial.approval.binding.expires_ms = 1;
      const prepared = m.api.prepare(); latest(m, "forge.approvals", "prepare").resolve({ result: { op: "approval", data: initial } }); await prepared; await m.settle();
      const view = boardView(m.fixture, decision === "expired" ? "pending" : decision);
      if (decision === "expired") view.approval.binding.expires_ms = 1;
      latest(m, "forge.approvals", "read").resolve({ result: { op: "approval", data: view } }); await m.settle();
      expect(m.api.state()).toMatchObject({ pending: { state: "prepared" }, pendingApproval: { state: decision === "expired" ? "pending" : decision } });
      expect(m.api.state().notice).toMatch(expected);
      expect(m.api.state().prepared).toEqual(["operation"]);
      expect(m.requests.some(call => {
        const envelope = call.args[1];
        return !!envelope && typeof envelope === "object" && "request" in envelope && !!envelope.request && typeof envelope.request === "object" && "op" in envelope.request && envelope.request.op === "reconcile";
      })).toBe(false);
    } finally { m.dispose(); }
  });
}

test("board confirms a dispatched result only with exact-operation acknowledged evidence", async () => {
  const m = await consumer("board");
  try {
    await readyBoard(m);
    const prepared = m.api.prepare(); latest(m, "forge.approvals", "prepare").resolve({ result: { op: "approval", data: boardView(m.fixture) } }); await prepared; await m.settle();
    const view = boardView(m.fixture, "approved", "dispatched");
    latest(m, "forge.approvals", "read").resolve({ result: { op: "approval", data: view } }); await m.settle();
    latest(m, "forge.approvals", "reconcile").resolve({ result: { op: "operation", data: { ...view.operation, state: "acknowledged", evidence: { kind: "board", value: { action: "move", board_id: "1", source: { type: "label", name: "First" }, target: { type: "label", name: "Second" } } } } } }); await m.settle();
    expect(m.api.state()).toMatchObject({ pending: { state: "acknowledged", evidence: { kind: "board" } } });
    expect(m.api.state().notice).toMatch(/\bchanged\b/i); expect(m.api.state().prepared).toEqual(["operation"]);
    expect(latest(m, "board.read").args[3]).toMatchObject({ read: { action: "items" } });
  } finally { m.dispose(); }
});

for (const change of ["replaceServer", "publish", "replaceAccount", "replaceThread", "unavailable", "disconnect", "dispose"] as const) {
  for (const action of ["read", "issue", "revoke"] as const) {
    for (const rejected of [false, true]) {
      test(`grant ${action} rejects held ${rejected ? "failure" : "success"} after ${change}`, async () => {
        const m = await consumer("grants");
        try {
          const pending = action === "read" ? m.api.read() : action === "issue" ? m.api.issue() : m.api.revoke("grant");
          const old = latest(m, "forge.approvals", action === "read" ? "list_grants" : action === "issue" ? "issue_grant" : "revoke_grant");
          if (change === "dispose") m.dispose(); else { m.api[change](); await m.settle(); }
          const grant = { grant_id: "grant", source_operation_id: "operation", source_digest: "digest" };
          const result = action === "read" ? { op: "grants", data: { items: [{ grant }], next: null } } : action === "issue" ? { op: "grant", data: { grant } } : { op: "revoked", grant_id: "grant" };
          rejected ? old.reject(new Error("Obsolete grant")) : old.resolve({ result });
          if (pending) await pending; await m.settle();
          expect(m.api.state().grants).toEqual([]); expect(m.api.state().notice).toBe(""); expect(m.api.state().error).not.toContain("Obsolete");
        } finally { m.dispose(); }
      });
    }
  }
}

async function readyRelease(m: Mounted<"release">) {
  const f = m.fixture;
  latest(m).resolve(snapshot(f, "capabilities", { repository: f.repositoryHandle, capabilities: ["create", "server_unsigned_tag", "delete_tag"].map(capability => ({ capability, support: { state: "supported" }, permission: { state: "allowed" } })) })); await m.settle();
  latest(m).resolve(snapshot(f, "list", { items: [], next_page: null, truncated: false })); await m.settle();
  latest(m, "forge.release_assets").resolve({ result: { state: "handovers", assets: [] } }); await m.settle();
}
function release(f: Fixture, tag: string) {
  const handle = { ...f.repositoryHandle, kind: "release", resource: { type: "gitlab", id: tag, number: null }, web_url: `${f.repositoryHandle.web_url}/-/releases/${tag}` };
  return { id: tag, tag, target_sha: "1".repeat(40), name: tag, body: "Notes", draft: false, prerelease: false, assets: [], assets_complete: true, handle };
}
async function openRelease(m: Mounted<"release">, tag: string) {
  const value = release(m.fixture, tag), pending = m.api.open(value);
  latest(m).resolve(snapshot(m.fixture, "detail", value)); await m.settle();
  latest(m).resolve(snapshot(m.fixture, "tag", { handle: { ...value.handle, kind: "tag" }, name: tag, target_sha: value.target_sha, object_sha: "2".repeat(40), signature: "verified", protected: true })); await m.settle();
  latest(m).resolve(snapshot(m.fixture, "assets", { items: [], next_page: null, truncated: false })); await pending; await m.settle();
}
for (const change of ["replaceServer", "publish", "replaceAccount", "replaceThread", "rebind", "head", "binding", "disconnect", "dispose"] as const) {
  for (const rejected of [false, true]) {
    test(`release local preparation rejects held ${rejected ? "failure" : "success"} after ${change}`, async () => {
      const m = await consumer("release");
      try {
        await readyRelease(m);
        const pending = m.api.prepare(), old = latest(m, "forge.approvals", "prepare");
        if (change === "dispose") m.dispose(); else { m.api[change](); await m.settle(); }
        rejected ? old.reject(new Error("Obsolete release")) : old.resolve({ result: { op: "approval", data: releaseView(m.fixture) } });
        await pending; await m.settle();
        expect(m.api.state().prepared).toEqual([]); expect(m.api.state().error).not.toContain("Obsolete");
      } finally { m.dispose(); }
    });
  }
}

test("failed B tag read cannot retain A signature, protection, object or deletion proposal", async () => {
  const m = await consumer("release");
  try {
    await readyRelease(m); await openRelease(m, "v1");
    expect(m.api.state().currentTag).toMatchObject({ name: "v1" });
    const b = release(m.fixture, "v2"), pending = m.api.open(b);
    expect(m.api.state().objectSha).toBe(""); expect(m.api.state().currentTag).toBeNull();
    latest(m).resolve(snapshot(m.fixture, "detail", b)); await m.settle();
    latest(m).reject(new Error("Tag read failed")); await pending; await m.settle();
    expect(m.api.state().selected).toMatchObject({ tag: "v2" }); expect(m.api.state().observedTag).toBeNull(); expect(m.api.state().currentTag).toBeNull(); expect(m.api.state().objectSha).toBe("");
    const count = m.requests.length; m.api.deleteTag(); await m.settle(); expect(m.requests.length).toBe(count);
  } finally { m.dispose(); }
});

for (const count of [1, 2]) {
  test(`release push default uses ${count === 1 ? "the proven sole compatible remote" : "no list-order guess"}`, async () => {
    const f = fixture(); f.workspace.target.remote = "missing";
    f.workspace.remotes = Array.from({ length: count }, (_, index) => ({ name: `remote${index}`, push_url: `ssh://git@forge.example/team/repo${index}.git`, identity: { ...f.workspace.target, remote: `remote${index}` } }));
    const m = await consumer("release", f);
    try {
      await readyRelease(m); m.api.prefill();
      expect(m.api.state().remote).toBe(count === 1 ? "remote0" : "");
      expect(m.api.state().remoteUrl).toBe(count === 1 ? f.workspace.remotes[0]!.push_url : "");
    } finally { m.dispose(); }
  });
}

for (const change of ["replaceServer", "publish", "replaceAccount", "replaceThread", "rebind", "head", "binding", "disconnect", "dispose"] as const) {
  for (const rejected of [false, true]) {
    test(`review creation rejects held ${rejected ? "failure" : "success"} after ${change}`, async () => {
      const m = await consumer("create");
      try {
        latest(m).resolve({ result: { op: "cache_context", result: m.fixture.context } }); await m.settle();
        expect(m.api.state().accountState).toBe("ready");
        const pending = m.api.prepare(), old = latest(m, "git");
        if (change === "dispose") m.dispose(); else { m.api[change](); await m.settle(); }
        rejected ? old.reject(new Error("Obsolete creation")) : old.resolve({ approval: { operation_id: "operation" } });
        await pending; await m.settle();
        expect(m.api.state().prepared).toEqual([]); expect(m.api.state().error ?? "").not.toContain("Obsolete");
        if (change !== "dispose") expect(m.api.state().submitting).toBe(false);
      } finally { m.dispose(); }
    });
  }
}

for (const kind of ["resource", "release"] as const) {
  for (const change of ["replaceServer", "publish", "replaceAccount", "replaceThread", "rebind", "leave", "dispose"] as const) {
    test(`${kind} discards source-link errors after ${change}`, async () => {
      const m = await consumer(kind);
      try {
        let pending: unknown;
        if (kind === "release") {
          assertConsumer(m, "release"); await readyRelease(m); await openRelease(m, "v1"); pending = m.api.link();
        } else {
          assertConsumer(m, "resource"); pending = m.api.link();
        }
        const old = latest(m, "link");
        if (change === "dispose") m.dispose(); else { m.api[change](); await m.settle(); }
        old.reject(new Error("Obsolete link failure")); await pending; await m.settle();
        expect(m.api.state().error).not.toContain("Obsolete");
      } finally { m.dispose(); }
    });
  }
}

test("release source-link error is discarded after selecting another release", async () => {
  const m = await consumer("release");
  try {
    await readyRelease(m); await openRelease(m, "v1");
    const pending = m.api.link(), old = latest(m, "link");
    m.api.newRelease(); old.reject(new Error("Obsolete selected-release link")); await pending; await m.settle();
    expect(m.api.state().error).not.toContain("Obsolete");
  } finally { m.dispose(); }
});

function ciView(f: Fixture) {
  const view = approvalView(f, "pending", "prepared", f.repositoryHandle);
  const subject = { kind: "thread", thread_id: "thread" };
  return {
    ...view,
    approval: { ...view.approval, binding: { ...view.approval.binding, owner: { server_id: "server", subject } } },
    operation: { ...view.operation, identity: { ...view.operation.identity, subject,
      actor: { account: f.context.account, origin: f.handle.origin, user_id: "19", login: "actor", authorization_generation: 1, binding_generation: 1 },
      payload: { kind: "ci", action: { action: "trigger_pipeline", git_ref: "main", sha: "1".repeat(40), variables: {} } }, precondition: { kind: "ci" } } },
  };
}
async function readyCi(m: Mounted<"ci">) {
  const pending = m.api.read();
  latest(m, "forge.ci_actions", "inspect").resolve({ result: { target: m.fixture.repositoryHandle, policy: { pipeline_variables: {} }, workflow: null } });
  await pending; await m.settle();
}
for (const change of ["replaceServer", "publish", "replaceAccount", "revokeAccount", "replaceThread", "replaceContext", "replacePartition", "rebind", "head", "binding", "unavailable", "disconnect", "dispose"] as const) {
  for (const rejected of [false, true]) {
    test(`CI inspection rejects held ${rejected ? "failure" : "success"} after ${change}`, async () => {
      const m = await consumer("ci");
      try {
        const pending = m.api.read(), old = latest(m, "forge.ci_actions", "inspect");
        if (change === "dispose") m.dispose(); else { m.api[change](); await m.settle(); }
        rejected ? old.reject(new Error("Obsolete CI inspection")) : old.resolve({ result: { target: m.fixture.repositoryHandle, policy: { pipeline_variables: {} }, workflow: null } });
        await pending; await m.settle();
        expect(m.api.state()).toMatchObject({ options: null, prepared: [] }); expect(m.api.state().error).not.toContain("Obsolete");
      } finally { m.dispose(); }
    });
    test(`CI preparation rejects held ${rejected ? "failure" : "success"} after ${change}`, async () => {
      const m = await consumer("ci");
      try {
        await readyCi(m);
        const pending = m.api.prepare(), old = latest(m, "forge.approvals", "prepare");
        expect(old.args[1]).toMatchObject({ subject: { kind: "thread", thread_id: "thread" }, request: { op: "prepare", proposal: { target: m.fixture.repositoryHandle, payload: { kind: "ci", action: { action: "trigger_pipeline", git_ref: "main", sha: "1".repeat(40), variables: {} } }, precondition: { kind: "ci" } } } });
        if (change === "dispose") m.dispose(); else { m.api[change](); await m.settle(); }
        rejected ? old.reject(new Error("Obsolete CI preparation")) : old.resolve({ result: { op: "approval", data: ciView(m.fixture) } });
        await pending; await m.settle();
        expect(m.api.state().prepared).toEqual([]); expect(m.api.state().error).not.toContain("Obsolete");
      } finally { m.dispose(); }
    });
  }
}
test("current CI preparation reveals only its exact canonical actor, context and target", async () => {
  const m = await consumer("ci");
  try {
    await readyCi(m);
    const pending = m.api.prepare(); latest(m, "forge.approvals", "prepare").resolve({ result: { op: "approval", data: ciView(m.fixture) } });
    await pending; await m.settle(); expect(m.api.state().prepared).toEqual(["operation"]);
  } finally { m.dispose(); }
});
for (const changed of ["actor", "context", "target", "payload", "subject"] as const) {
  test(`CI rejects an approval with another ${changed}`, async () => {
    const m = await consumer("ci");
    try {
      await readyCi(m);
      const pending = m.api.prepare(), view = ciView(m.fixture);
      if (changed === "actor") view.operation.identity.actor.user_id = "99";
      if (changed === "context") view.operation.identity.context = { ...view.operation.identity.context, binding_generation: 99 };
      if (changed === "target") view.operation.identity.target = { ...view.operation.identity.target, web_url: "https://forge.example/other" };
      if (changed === "payload") view.operation.identity.payload.action.sha = "9".repeat(40);
      if (changed === "subject") view.operation.identity.subject.thread_id = "other";
      latest(m, "forge.approvals", "prepare").resolve({ result: { op: "approval", data: view } }); await pending; await m.settle();
      expect(m.api.state().prepared).toEqual([]); expect(m.api.state().error).toBeTruthy();
    } finally { m.dispose(); }
  });
}

test("GitHub reviewer requests add Bob without turning the current Alice request into a replacement draft", async () => {
  const f = fixture(), repository = { provider: "github", repository_id: "71", node_id: "R_repo" };
  f.detail.handle.repository = repository; f.context.repository.id = repository;
  const m = await consumer("review", f);
  try {
    latest(m).resolve(reviewResponse(f)); await m.settle(); expect(m.api.state().reviewers).toBe("");
    m.api.selectReviewer({ id: "57", name: "bob" }, true); m.api.requestReviewers(); await m.settle();
    expect(latest(m, "review.prepare").args[1]).toMatchObject({ payload: { kind: "review", action: { action: "set_reviewers", users: ["bob"] } } });
    latest(m, "review.prepare").resolve(undefined); await m.settle();
  } finally { m.dispose(); }
});

test("progress mismatched status revisions stay Unknown rather than accepting saved Ask", async () => {
  const m = await consumer("progress");
  try {
    const a = statusResponse(), b = statusResponse(); b.result.policy.revision = 2;
    m.requests[0]!.resolve(a); m.requests[1]!.resolve(b); await m.settle();
    expect(m.api.state().policy).toBeNull(); expect(m.api.state().error).toBeTruthy();
  } finally { m.dispose(); }
});

for (const change of ["replaceServer", "publish", "replaceAccount", "replaceThread", "head", "binding", "disconnect", "dispose"] as const) {
  for (const rejected of [false, true]) {
    test(`comment upstream capture rejects held ${rejected ? "failure" : "success"} after ${change}`, async () => {
      const m = await consumer("issue");
      try {
        const pending = m.api.prepare(), old = latest(m, "issue.read");
        if (change === "dispose") m.dispose(); else { m.api[change](); await m.settle(); }
        rejected ? old.reject(new Error("Obsolete upstream read")) : old.resolve({ context: m.fixture.context, snapshot: { updated_at: "2026-10-12T12:00:00Z" } });
        await pending; await m.settle();
        expect(m.requests.some(call => call.args[0] === "issue.prepare")).toBe(false);
        expect(m.api.state().prepared).toEqual([]); expect(m.api.state().error).not.toContain("Obsolete");
      } finally { m.dispose(); }
    });
  }
}

for (const change of ["replaceServer", "publish", "replaceAccount", "replaceThread", "head", "binding", "disconnect", "dispose"] as const) {
  for (const rejected of [false, true]) {
    test(`board exact outcome read rejects held ${rejected ? "failure" : "success"} after ${change}`, async () => {
      const m = await consumer("board");
      try {
        await readyBoard(m);
        const prepared = m.api.prepare(); latest(m, "forge.approvals", "prepare").resolve({ result: { op: "approval", data: boardView(m.fixture) } }); await prepared; await m.settle();
        const old = latest(m, "forge.approvals", "read");
        if (change === "dispose") m.dispose(); else { m.api[change](); await m.settle(); }
        rejected ? old.reject(new Error("Obsolete board outcome")) : old.resolve({ result: { op: "approval", data: boardView(m.fixture, "denied") } }); await m.settle();
        expect(m.api.state().notice).not.toContain("Approval denied"); expect(m.api.state().error).not.toContain("Obsolete");
        expect(m.api.state().prepared).toEqual(["operation"]);
      } finally { m.dispose(); }
    });
  }
}
test("board acknowledgement without evidence never says Changed", async () => {
  const m = await consumer("board");
  try {
    await readyBoard(m);
    const prepared = m.api.prepare(); latest(m, "forge.approvals", "prepare").resolve({ result: { op: "approval", data: boardView(m.fixture) } }); await prepared; await m.settle();
    latest(m, "forge.approvals", "read").resolve({ result: { op: "approval", data: boardView(m.fixture, "consumed", "acknowledged") } }); await m.settle();
    expect(m.api.state()).toMatchObject({ pending: { state: "acknowledged", evidence: null } });
    expect(m.api.state().notice).toMatch(/\bunknown\b/i); expect(m.api.state().notice).not.toMatch(/\bchanged\b/i);
    expect(m.api.state().prepared).toEqual(["operation"]);
  } finally { m.dispose(); }
});
test("board rejects a different canonical approval binding even for the same operation ID", async () => {
  const m = await consumer("board");
  try {
    await readyBoard(m);
    const prepared = m.api.prepare(); latest(m, "forge.approvals", "prepare").resolve({ result: { op: "approval", data: boardView(m.fixture) } }); await prepared; await m.settle();
    const before = m.api.state().notice;
    const view = boardView(m.fixture, "approved"); view.approval.binding.digest = "other-digest";
    latest(m, "forge.approvals", "read").resolve({ result: { op: "approval", data: view } }); await m.settle();
    expect(m.api.state().notice).toBe(before); expect(m.api.state().error).toBeTruthy();
  } finally { m.dispose(); }
});

for (const change of ["replaceThread", "leave", "head", "binding"] as const) {
  test(`repository CI keeps its acquired partition across unrelated native ${change}`, async () => {
    const f = fixture(); f.selection.owner = { type: "repository", repository: f.context.repository, account: f.context.account };
    const m = await consumer("ci", f);
    try {
      await readyCi(m);
      const pending = m.api.prepare(), old = latest(m, "forge.approvals", "prepare");
      const subject = { kind: "repository_human", repository: f.context.repository };
      expect(old.args[1]).toMatchObject({ subject });
      m.api[change](); await m.settle();
      const view = ciView(f);
      const result = { ...view, approval: { ...view.approval, binding: { ...view.approval.binding, owner: { server_id: "server", subject } } }, operation: { ...view.operation, identity: { ...view.operation.identity, subject } } };
      old.resolve({ result: { op: "approval", data: result } }); await pending; await m.settle();
      expect(m.api.state().prepared).toEqual(["operation"]);
    } finally { m.dispose(); }
  });
}

test("release current tag deletion prepares only the selected exact observation", async () => {
  const m = await consumer("release");
  try {
    await readyRelease(m); await openRelease(m, "v1");
    m.api.deleteTag(); await m.settle();
    expect(latest(m, "forge.approvals", "prepare").args[1]).toMatchObject({ request: { op: "prepare", proposal: { target: m.fixture.repositoryHandle, payload: { kind: "release", operation: { action: "delete_tag", name: "v1", target_sha: "1".repeat(40), object_sha: "2".repeat(40), confirmed: true } } } } });
  } finally { m.dispose(); }
});

function explorerFixture(f: Fixture): { response: ForgeCiResponse; urls: Record<"run" | "job" | "downstream", string> } {
  const projectId = f.repositoryHandle.repository.project_id;
  if (f.repositoryHandle.repository.provider !== "gitlab" || !projectId) throw new Error("Explorer fixture requires its captured GitLab repository");
  const repository = { provider: "gitlab", project_id: projectId } as const;
  const base = { origin: f.handle.origin, account: f.handle.account, repository };
  const runHandle: ForgeResourceHandle = { ...base, kind: "pipeline", resource: { type: "gitlab", id: "901", number: null }, web_url: `${f.repositoryHandle.web_url}/-/pipelines/901` };
  const jobHandle: ForgeResourceHandle = { ...base, kind: "job", resource: { type: "gitlab", id: "902", number: null }, web_url: `${f.repositoryHandle.web_url}/-/jobs/902` };
  const run: ForgeCiRun = { handle: runHandle, name: "Build", git_ref: "main", sha: "1".repeat(40), event: "push", status: "success", referenced_workflows: [] };
  const job = { handle: jobHandle, run: runHandle, name: "Compile", status: "success", allow_failure: false, retried: false, steps: [] };
  const downstream = { id: "903", git_ref: "main", sha: "1".repeat(40), status: "success", web_url: `${f.handle.origin}/other/repo/-/pipelines/903` };
  const response: ForgeCiResponse = {
    context: { ...f.context, repository: { origin: f.handle.origin, id: repository } }, fetched_ms: 1, freshness: { state: "fresh", checked_ms: 1 },
    observation: { runs: [run], selected_run: run, jobs: [job], bridges: [{ job, downstream }], checks: [], suites: [], limitations: [], complete: true, requirements: { checks: [], complete: true }, selection: { run: runHandle, git_ref: run.git_ref, sha: run.sha } },
  };
  return { response, urls: { run: run.handle.web_url, job: job.handle.web_url, downstream: downstream.web_url } };
}

function nativeLinkFailure(message: string) {
  return { class: "transport", code: "browser.unavailable", message, correlation_id: "native-link-test", retry: { kind: "never" } };
}

async function readyExplorer(m: Mounted<"explorer">) {
  const observed = explorerFixture(m.fixture);
  latest(m, "forge.ci").resolve({ result: observed.response }); await m.settle();
  expect(m.api.state().data).toEqual(observed.response);
  return observed;
}

// The same native failure must reach the real store/toast handler before testing
// the explorer's raw-API path. An inert global sink cannot pass this control.
async function proveGlobalLinkSink(m: Mounted<"explorer">) {
  const url = `${m.fixture.handle.origin}/global-link-positive`, failure = nativeLinkFailure("global-native-link-failure");
  const pending = m.api.globalLink(url), held = latest(m, "links_open");
  expect(held.args).toEqual(["links_open", { url }]);
  held.reject(failure); await pending; await m.settle();
  expect(m.globalToasts).toEqual([{ level: "error", message: expect.stringContaining(failure.message), detail: `${failure.class}/${failure.code}` }]);
  m.globalToasts.length = 0;
}

for (const source of ["run", "job", "downstream"] as const) {
  for (const failure of [false, true]) {
    test(`explorer ${source} uses the native link API and preserves current ${failure ? "error visibility" : "success"} without a global toast`, async () => {
      const m = await consumer("explorer");
      try {
        const observed = await readyExplorer(m); await proveGlobalLinkSink(m);
        const url = observed.urls[source], pending = m.api.link(url), held = latest(m, "links_open");
        expect(held.args).toEqual(["links_open", { url }]);
        const rejected = nativeLinkFailure(`current-${source}-native-link-failure`);
        if (failure) held.reject(rejected); else held.resolve(null);
        await pending; await m.settle();
        expect(m.api.state().error).toBe(failure ? rejected.message : "");
        expect(m.api.state().data).toEqual(observed.response);
        expect(m.globalToasts).toEqual([]);
      } finally { m.dispose(); }
    });
  }
  for (const change of ["replaceServer", "publish", "replaceContext", "replaceThread", "replaceOwner", "replaceSelection", "select", "leave", "unavailable", "disconnect", "dispose"] as const) {
    for (const failure of [false, true]) {
      test(`explorer ${source} rejects held native link ${failure ? "error" : "success"} after ${change}, including global toast bypass`, async () => {
        const m = await consumer("explorer");
        try {
          const observed = await readyExplorer(m); await proveGlobalLinkSink(m);
          const url = observed.urls[source], pending = m.api.link(url), held = latest(m, "links_open");
          expect(held.args).toEqual(["links_open", { url }]);
          if (change === "dispose") m.dispose();
          else if (change === "select") { await m.api.select({ git_ref: "next" }); await m.settle(); }
          else { m.api[change](); await m.settle(); }
          const current = m.api.state();
          const rejected = nativeLinkFailure(`obsolete-${source}-${change}-native-link-failure`);
          if (failure) held.reject(rejected); else held.resolve(null);
          await pending; await m.settle();
          expect(m.api.state().error).toBe(current.error);
          expect(m.api.state().error).not.toContain(rejected.message);
          expect(m.api.state().data).toEqual(current.data);
          expect(m.globalToasts).toEqual([]);
        } finally { m.dispose(); }
      });
    }
  }
}

test("explorer retains a current malformed native IPC error through the real shell conversion", async () => {
  const m = await consumer("explorer");
  try {
    const observed = await readyExplorer(m); await proveGlobalLinkSink(m);
    const pending = m.api.link(observed.urls.run), held = latest(m, "links_open");
    held.reject(new Error("current-native-ipc-failure")); await pending; await m.settle();
    expect(m.api.state().error).toBe("current-native-ipc-failure");
    expect(m.globalToasts).toEqual([]);
  } finally { m.dispose(); }
});

test("CI private token enters only human selection while typed pipeline inputs retain native types", async () => {
  const m = await consumer("ci");
  try {
    const inspected = m.api.read();
    latest(m, "forge.ci_actions", "inspect").resolve({ result: { target: m.fixture.repositoryHandle, policy: { pipeline_variables: {} }, workflow: null,
      pipeline_inputs: [{name:"mode",required:false,input_type:{kind:"string"},permitted_values:["safe"]},{name:"dry_run",required:false,input_type:{kind:"boolean"},permitted_values:["true"]},{name:"count",required:false,input_type:{kind:"number"},permitted_values:["3"]},{name:"rules",required:false,input_type:{kind:"array"},permitted_values:['["fast",3,true,{"if":"$CI_COMMIT_BRANCH"}]']}] } });
    await inspected; await m.settle();
    const secret = "human-only-trigger-canary";
    const selected = m.api.selectPrivate(secret), request = latest(m, "forge", "select_ci_trigger");
    expect(m.api.state().triggerToken).toBe("");
    expect(request.args[1]).toMatchObject({ request: {op:"select_ci_trigger",trigger_id:"88",token:secret,git_ref:"main",sha:"1".repeat(40)} });
    request.resolve({result:{op:"select_ci_trigger",result:{selection_id:"opaque-private-selection",expires_ms:Date.now()+60_000}}});
    await selected; await m.settle();
    expect(m.api.state().privateSelection).toBe("opaque-private-selection");
    m.api.triggerInputs({mode:"safe",dry_run:"true",count:"3",rules:'["fast",3,true,{"if":"$CI_COMMIT_BRANCH"}]'});
    const approval = latest(m,"forge.approvals","prepare");
    expect(approval.args[1]).toMatchObject({request:{proposal:{payload:{kind:"ci",action:{action:"trigger_pipeline",inputs:{mode:"safe",dry_run:true,count:3,rules:["fast",3,true,{if:"$CI_COMMIT_BRANCH"}]},trigger:{kind:"private_token",selection_id:"opaque-private-selection"}}}}}});
    expect(JSON.stringify(approval.args)).not.toContain(secret);
    approval.reject(new Error("Fixture preparation ended")); await m.settle();
  } finally { m.dispose(); }
});

test("CI stale private selection success is revoked without revealing it in the replacement context", async () => {
  const m = await consumer("ci");
  try {
    await readyCi(m);
    const selected = m.api.selectPrivate("private-stale-canary"), request = latest(m,"forge","select_ci_trigger");
    m.api.replaceAccount(); await m.settle();
    request.resolve({result:{op:"select_ci_trigger",result:{selection_id:"stale-private-selection",expires_ms:Date.now()+60_000}}});
    await selected; await m.settle();
    expect(m.api.state().privateSelection).toBe("");
    expect(m.api.state().triggerToken).toBe("");
    const revoke = latest(m,"forge","revoke_ci_trigger");
    expect(revoke.args[1]).toMatchObject({request:{op:"revoke_ci_trigger",selection_id:"stale-private-selection"}});
    revoke.resolve({result:{op:"revoke_ci_trigger"}}); await m.settle();
  } finally { m.dispose(); }
});

test("CI config reply is discarded after its selected account changes", async () => {
  const m = await consumer("ci");
  try {
    await readyCi(m);
    const pending = m.api.config(), request = latest(m,"forge.ci_actions","config");
    m.api.replaceAccount(); await m.settle();
    request.resolve({result:{target:m.fixture.repositoryHandle,config:{git_ref:"main",sha:"1".repeat(40),path:".gitlab-ci.yml",mode:{kind:"config"},content:"private repository config",valid:null,errors:[],warnings:[],jobs:[]}}});
    await pending; await m.settle();
    expect(m.api.state().configResult).toBeNull();
    expect(m.api.state().error).toBe("");
  } finally { m.dispose(); }
});

for (const changed of [false, true]) {
  test(`CI ${changed ? "rejects altered" : "accepts equivalent"} structured array approval values`, async () => {
    const m = await consumer("ci");
    try {
      const inspected = m.api.read();
      latest(m, "forge.ci_actions", "inspect").resolve({ result: { target: m.fixture.repositoryHandle, policy: {pipeline_variables:{}}, workflow:null,
        pipeline_inputs:[{name:"rules",required:true,input_type:{kind:"array"},permitted_values:['[{"if":"branch","when":"always"},3]']}] } });
      await inspected; await m.settle();
      m.api.triggerInputs({rules:'[{"if":"branch","when":"always"},3]'});
      const request = latest(m,"forge.approvals","prepare"), view = ciView(m.fixture);
      const action = {action:"trigger_pipeline",git_ref:"main",sha:"1".repeat(40),variables:{},inputs:{rules:[{when:"always",if:"branch"},changed ? "3" : 3]},trigger:{kind:"api"}};
      request.resolve({result:{op:"approval",data:{...view,operation:{...view.operation,identity:{...view.operation.identity,payload:{kind:"ci",action}}}}}});
      await m.settle();
      expect(m.api.state().prepared).toEqual(changed ? [] : ["operation"]);
      expect(Boolean(m.api.state().error)).toBe(changed);
    } finally { m.dispose(); }
  });
}
