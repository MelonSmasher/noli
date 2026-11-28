<script lang="ts">
  import { untrack } from "svelte";
  import { store } from "$lib/store.svelte";
  import { clientCall, readForgeIssues, issueDrafts, readIssueWrite, UiError } from "$lib/api";
  import { IssueReader, defaultIssueQuery, issueFetchLabel, issueHandleKey, issueNumber, type IssueReadSelection } from "$lib/forge-issues";
  import type { ForgeIssue, ForgeIssueQuery, ForgeIssuesResponse, ForgeIssueMetadataKind, ForgeIssueFilterOption, SavedForgeIssueFilter, ForgeIssueMutation, ForgeIssueDraft, ForgeIssueWriteSnapshot, ForgeResourceHandle, ForgeIssueTimelineEntry, ForgeMilestoneFilter } from "@melonsmasher/noli-contracts";
  import MilestoneList from "./MilestoneList.svelte";
  import IssuePane from "./IssuePane.svelte";
  import BoardPane from "./BoardPane.svelte";
  import { groupIssuePage } from "$lib/forge-boards";
  import IssueEditor from "./IssueEditor.svelte";
  import { issueDraftSnapshot, issueRepositoryTarget, issueActionTitle, type IssueAction } from "$lib/forge-issue-writes";
  import Icon from "../Icon.svelte";
  import { styledSelect } from "$lib/styled-select";
  import ForgeApprovalQueue from "../ForgeApprovalQueue.svelte";
  import ReleasePane from "../releases/ReleasePane.svelte";
  import { releaseApprovalSubject } from "$lib/forge-releases";
  import TaskDispatcherStatus from "./TaskDispatcherStatus.svelte";
  import TaskSchedules from "./TaskSchedules.svelte";
  import { settingsScope } from "$lib/settings-scope.svelte";
  import { readProjectConnections, deploymentHost, forgeAccessLinks } from "$lib/forge-connections";
  import { forgeSetup } from "$lib/forge-setup.svelte";
  import { issueState, withIssueState, issueSort, withIssueSort, initials, issueMilestone, withIssueMilestone, withoutSearchConstraints, milestoneTitles, milestoneFilterValue, milestoneFilterFrom, type MilestoneFilter } from "./tasks-browser";
  import MilestoneMark from "./MilestoneMark.svelte";
  import type { ForgeProjectConnection } from "@melonsmasher/noli-contracts";
  import Skeleton from "../loading/Skeleton.svelte";
  import ProgressLine from "../loading/ProgressLine.svelte";

  let accountId = $state("");
  let accountBusy = $state(false);
  let accountError = $state("");
  let searchText = $state("");
  let connecting = $state(false);
  let projectConnection = $state<ForgeProjectConnection | null>(null);
  let connectionBusy = $state(false);
  let connectionError = $state("");
  let connectionRevision = $state(0);
  let bindingState = $state<"loading" | "missing" | "acquired" | "unknown">("loading");
  let bindingRevision = $state(0);
  let mounted = true;
  $effect(() => () => { mounted = false; reader.reset(null); });
  let approvalQueue = $state<{ reveal: (operationId: string) => Promise<boolean> }>();
  let inspectAttemptId = $state<string | null>(null);
  let draft = $state<ForgeIssueQuery>(defaultIssueQuery("github"));
  let applied = $state<ForgeIssueQuery>(defaultIssueQuery("github"));
  let page = $state(1);
  let selected = $state<ForgeIssue | null>(null);
  let result = $state<ForgeIssuesResponse | null>(null);
  let boardOpen = $state(false);
  let section = $state<"issues" | "milestones" | "releases" | "schedules">("issues");
  let milestoneState = $state<ForgeMilestoneFilter>("open");
  let milestonePage = $state(1);
  let milestoneRevision = $state(0);
  let milestones = $state<ForgeIssuesResponse | null>(null);
  let milestonesLoaded = $state("");
  let milestonesLoading = $state(false);
  let milestonesError = $state("");
  let useThreadWorkspace = $state(false);
  let groupBy = $state("");
  let error = $state("");
  let loading = $state(false);
  let detailRevision = $state(0);
  let offline = $state(false);
  let revision = $state(0);
  let filterName = $state("");
  let savedName = $state("");
  let metadata = $state<Record<ForgeIssueMetadataKind, ForgeIssueFilterOption[]>>({ labels: [], milestones: [], assignees: [] });
  let metadataPages = $state<Record<ForgeIssueMetadataKind, number | null>>({ labels: 1, milestones: 1, assignees: 1 });
  let metadataBusy = $state<ForgeIssueMetadataKind | null>(null);
  let metadataError = $state("");
  let editor = $state<{ key: string; target: ForgeResourceHandle; initial: ForgeIssueMutation; base: ForgeIssueWriteSnapshot | null; saved: ForgeIssueDraft | null } | null>(null);
  let draftsOpen = $state(false);
  let localDrafts = $state<ForgeIssueDraft[]>([]);
  let draftAfter = $state<string | null>(null);
  let draftBusy = $state(false);
  const reader = new IssueReader(readForgeIssues, () => selectionAcquisition);
  let selectionGeneration = 0;
  function nextSelection(): number { reader.invalidate("navigation"); return ++selectionGeneration; }
  function selectIssue(issue: ForgeIssue): void { nextSelection(); editor = null; inspectAttemptId = null; selected = issue; }
  function changePage(value: number): void { nextSelection(); page = value; }
  function refresh(useCache: boolean): void { nextSelection(); offline = useCache; revision++; }
  const taskTarget = $derived(store.tasksProject ?? (store.open && store.openSummary?.project_id ? { machineId: store.open.machineId, projectId: store.openSummary.project_id } : null));
  const machineId = $derived(taskTarget?.machineId ?? "");
  const project = $derived(taskTarget ? store.servers[machineId]?.projects[taskTarget.projectId] : undefined);
  const choice = $derived(project ? { machineId, project } : null);
  const rawIdentity = $derived(project?.repository);
  const identity = $derived(rawIdentity?.origin && rawIdentity.stable ? rawIdentity : rawIdentity && projectConnection?.status.state === "connected" ? { ...rawIdentity, origin: projectConnection.status.repository.origin, stable: projectConnection.status.repository.id } : rawIdentity);
  const repository = $derived(project?.is_git === false ? null : identity?.origin && identity.stable ? { origin: identity.origin, id: identity.stable } : projectConnection?.status.state === "connected" ? projectConnection.status.repository : null);
  const queryState = $derived(issueState(draft));
  const querySort = $derived(issueSort(draft));
  const queryMilestone = $derived(issueMilestone(draft));
  const connected = $derived(!!machineId && store.isConnected(machineId));
  const accounts = $derived(store.servers[machineId]?.info?.forges.find(connection => connection.origin.id === repository?.origin)?.accounts.filter(account => account.state === "ready") ?? []);
  const originAccounts = $derived(store.servers[machineId]?.info?.forges.find(connection => connection.origin.id === repository?.origin)?.accounts ?? []);
  const needsReconnect = $derived(originAccounts.some(account => account.state === "needs_sign_in"));
  const actor = $derived(accounts.find(account => account.id === accountId));
  const repositoryHost = $derived(projectConnection?.host ?? deploymentHost(store.servers[machineId]?.info?.forges.find(connection => connection.origin.id === repository?.origin)?.origin.web_base ?? identity?.web_url ?? repository?.origin ?? ""));
  // GitHub App explanations end with install/configure links; show them as actions.
  const forgeWebBase = $derived(store.servers[machineId]?.info?.forges.find(connection => connection.origin.id === (projectConnection?.origin ?? identity?.origin))?.origin.web_base);
  const connectionAccess = $derived(forgeAccessLinks(connectionError, forgeWebBase));
  const accountAccess = $derived(forgeAccessLinks(accountError, forgeWebBase));
  const unavailableAccess = $derived(forgeAccessLinks(projectConnection?.status.state === "unavailable" ? projectConnection.status.message : "", forgeWebBase));
  const dispatcherPreference = $derived(store.preferences[machineId]?.entries.find(entry => entry.key.field === "task_dispatcher" && entry.key.repository === identity?.key)?.effective);
  const automaticStart = $derived(!store.preferencesCurrent(machineId) ? "Loading" : dispatcherPreference?.field === "task_dispatcher" && dispatcherPreference.value.enabled ? "On" : "Off");
  const selection = $derived<IssueReadSelection | null>(repository && actor ? { machineId, owner: { type: "repository", repository, account: actor.id }, connectionGeneration: store.servers[machineId]?.generation ?? 0, authorizationGeneration: actor.authorization_generation } : null);
  const forgeStamp = $derived(JSON.stringify(store.servers[machineId]?.info?.forges ?? []));
  const selectionKey = $derived(JSON.stringify([taskTarget?.projectId, selection, forgeStamp, store.servers[machineId]?.info?.server_id]));
  const sourceKey = $derived(JSON.stringify([machineId, taskTarget?.projectId, repository, store.servers[machineId]?.generation, store.servers[machineId]?.info?.server_id, forgeStamp]));
  const authorityPublication = $derived(store.servers[machineId]?.info?.forges);
  const openWorkspace = $derived(store.open?.machineId === machineId && store.openSummary?.project_id === choice?.project.id ? store.open : null);
  const releaseSelection = $derived<IssueReadSelection | null>(selection && useThreadWorkspace && openWorkspace
    ? { ...selection, owner: { type: "thread", thread_id: openWorkspace.id } } : selection);
  const approvalSubject = $derived(section === "releases" && releaseSelection
    ? releaseApprovalSubject(releaseSelection.owner)
    : repository ? { kind: "repository_human" as const, repository } : null);
  const sourceScope = $derived({ key: sourceKey, server: store.servers[machineId], publication: authorityPublication });
  const selectionScope = $derived({ key: selectionKey, server: store.servers[machineId], publication: authorityPublication });
  const sourceAcquisition = $derived({ scope: sourceScope, connected });
  const selectionAcquisition = $derived({ scope: selectionScope, connected });
  const forgeAcquired = $derived(authorityPublication !== undefined);
  const projectStamp = $derived(JSON.stringify([store.servers[machineId]?.generation, store.servers[machineId]?.info?.server_id, project?.is_git, rawIdentity]));
  const projectScope = $derived({ target: taskTarget, server: store.servers[machineId], publication: authorityPublication, stamp: projectStamp });
  const projectAcquisition = $derived({ scope: projectScope, connected });
  function sourceCurrent(scope: typeof sourceAcquisition) { return mounted && connected && scope === sourceAcquisition; }
  function selectionCurrent(scope: typeof selectionAcquisition) { return mounted && connected && scope === selectionAcquisition; }
  const issues = $derived(result?.snapshot.data.type === "list" ? result.snapshot.data.value : null);
  const issueGroups = $derived(groupIssuePage(issues?.items ?? [], groupBy));
  const milestoneChoices = $derived(milestoneTitles(metadata.milestones, issues?.items ?? [], queryMilestone));
  const saved = $derived.by(() => {
    const value = store.preferences[machineId]?.entries.find(entry => entry.key.field === "issue_filters")?.effective;
    return value?.field === "issue_filters" ? value.value : [];
  });
  $effect(() => { if (!taskTarget) store.view = "inbox"; });
  $effect.pre(() => { projectScope; projectConnection = null; connectionError = ""; connectionBusy = false; connectionRevision = 0; });

  $effect.pre(() => {
    sourceScope;
    accountId = ""; accountError = ""; accountBusy = false; connecting = false; bindingState = "loading";
  });
  $effect(() => {
    const scope = sourceAcquisition;
    const projectOwner = projectAcquisition;
    bindingRevision;
    if (!machineId || !repository || !connected || !forgeAcquired) return;
    const machine = machineId; const repo = repository;
    let active = true;
    const current = () => active && sourceCurrent(scope) && projectOwner === projectAcquisition;
    untrack(() => { if (bindingState !== "acquired") bindingState = "loading"; });
    accountBusy = true; accountError = "";
    void (async () => {
      try {
        let response;
        try { response = await clientCall(machine, { command: "forge", request: { op: "cache_context", repository: repo } }); }
        catch (reason) {
          if (!(reason instanceof UiError) || reason.code !== "forge_actor_missing") throw reason;
          if (!current()) return;
          connecting = true;
          const connections = await readProjectConnections(machine, true);
          const connection = connections.find(value => value.project_id === taskTarget?.projectId);
          if (current() && connection?.status.state !== "connected") projectConnection = connection ?? null;
          if (!current()) return;
          response = await clientCall(machine, { command: "forge", request: { op: "cache_context", repository: repo } });
        }
        if (!current()) return;
        if (response.result.op !== "cache_context") throw new Error("The account binding could not be confirmed.");
        accountId = response.result.result.account; bindingState = "acquired";
      } catch (reason) {
        if (!current()) return;
        if (reason instanceof UiError && reason.code === "forge_actor_missing") { accountId = ""; bindingState = "missing"; }
        else { bindingState = "unknown"; accountError = reason instanceof Error ? reason.message : String(reason); }
      } finally { if (current()) { accountBusy = false; connecting = false; } }
    })();
    return () => { active = false; };
  });
  $effect(() => {
    const acquisition = projectAcquisition;
    const target = taskTarget;
    const force = connectionRevision > 0;
    const knownRepository = !!(rawIdentity?.origin && rawIdentity.stable);
    if (!target || !connected || project?.is_git === false || knownRepository && !force) return;
    let active = true;
    const current = () => active && mounted && connected && acquisition === projectAcquisition;
    connectionBusy = true; connectionError = "";
    void (async () => {
      try {
        let connections = await readProjectConnections(target.machineId, force);
        if (!current()) return;
        let connection = connections.find(value => value.project_id === target.projectId);
        if (!connection && !force) {
          connections = await readProjectConnections(target.machineId, true);
          if (!current()) return;
          connection = connections.find(value => value.project_id === target.projectId);
        }
        projectConnection = connection ?? null;
        if (knownRepository && connection?.status.state === "connected") bindingRevision++;
      } catch (reason) { if (current()) connectionError = reason instanceof Error ? reason.message : String(reason); }
      finally { if (current()) connectionBusy = false; }
    })();
    return () => { active = false; };
  });
  $effect.pre(() => {
    if (!connected) { reader.invalidate("list"); reader.invalidate("navigation"); loading = false; accountBusy = false; metadataBusy = null; draftBusy = false; editor = null; boardOpen = false; }
  });
  $effect(() => {
    if (!machineId) return;
    return store.watchPreferences(machineId);
  });
  $effect.pre(() => {
    selectionScope;
    nextSelection();
    reader.reset(selection);
    result = null; selected = null; inspectAttemptId = null; error = ""; page = 1; offline = false;
    boardOpen = false; groupBy = "";
    milestones = null; milestonesLoaded = ""; milestonesLoading = false; milestonesError = ""; milestoneState = "open"; milestonePage = 1;
    editor = null; localDrafts = []; draftsOpen = false; draftAfter = null; draftBusy = false;
    metadata = { labels: [], milestones: [], assignees: [] };
    metadataPages = { labels: 1, milestones: 1, assignees: 1 };
    searchText = "";
    const query = defaultIssueQuery(identity?.forge === "gitlab" ? "gitlab" : "github");
    draft = query;
    applied = structuredClone(query);
    metadataBusy = null; metadataError = "";
    return () => reader.reset(null);
  });
  $effect(() => {
    const scope = selectionAcquisition; revision;
    const query = applied; const ordinal = page; const useCache = offline;
    if (!selection || !connected) return;
    const generation = nextSelection();
    let current = true;
    loading = true; error = "";
    void reader.read("list", { action: "list", query, page: ordinal }, useCache).then(value => {
      if (!current || !selectionCurrent(scope) || !value) return;
      result = value;
      detailRevision++;
      if (generation === selectionGeneration) selected = value.snapshot.data.type === "list" ? value.snapshot.data.value.items[0] ?? null : null;
    }).catch(reason => { if (current && selectionCurrent(scope)) { result = null; error = reason instanceof Error ? reason.message : String(reason); } }).finally(() => { if (current && selectionCurrent(scope)) loading = false; });
    return () => { current = false; };
  });

  async function selectAccount(id: string) {
    if (!mounted || !repository || !connected || accountBusy || (bindingState !== "missing" && bindingState !== "acquired")) return;
    nextSelection();
    const scope = sourceAcquisition;
    const repo = repository;
    accountBusy = true; accountError = ""; accountId = "";
    try {
      const response = await clientCall(machineId, { command: "forge", request: { op: "bind_repository", repository: repo, account: id } });
      if (sourceCurrent(scope) && response.result.op === "bind_repository") { accountId = response.result.result.account; bindingState = "acquired"; }
    } catch (reason) { if (sourceCurrent(scope)) { bindingState = "unknown"; accountError = reason instanceof Error ? reason.message : String(reason); } }
    finally { if (sourceCurrent(scope)) accountBusy = false; }
  }
  async function loadMetadata(kind: ForgeIssueMetadataKind) {
    const ordinal = metadataPages[kind];
    if (!ordinal || metadataBusy || !selection || !connected || !mounted) return;
    const scope = selectionAcquisition;
    metadataBusy = kind; metadataError = "";
    try {
      const response = await reader.read(`metadata:${kind}`, { action: "metadata", kind, page: ordinal }, offline);
      if (!selectionCurrent(scope) || !response || response.snapshot.data.type !== "metadata") return;
      const value = response.snapshot.data.value;
      metadata[kind] = [...new Map([...metadata[kind], ...value.items].map(option => [option.id, option])).values()];
      metadataPages[kind] = value.next_page ?? null;
      if (value.truncated) metadataError = "More filter values exist. Narrow the search or use an exact filter in advanced options.";
    } catch (reason) { if (selectionCurrent(scope)) metadataError = reason instanceof Error ? reason.message : String(reason); }
    finally { if (selectionCurrent(scope)) metadataBusy = null; }
  }
  async function loadFilterOptions() {
    const scope = selectionAcquisition;
    for (const kind of ["labels", "milestones", "assignees"] as const) {
      if (!selectionCurrent(scope)) return;
      if (!metadata[kind].length && metadataPages[kind]) await loadMetadata(kind);
    }
  }
  async function openIssue(handle: ForgeIssue["handle"], attemptId: string | null = null) {
    if (!connected || !mounted) return;
    const scope = selectionAcquisition;
    const generation = nextSelection();
    editor = null; inspectAttemptId = attemptId;
    const found = issues?.items.find(value => issueHandleKey(value.handle) === issueHandleKey(handle));
    if (found) { selected = found; return; }
    try {
      const response = await reader.read("navigation", { action: "detail", handle }, offline);
      if (selectionCurrent(scope) && generation === selectionGeneration && response?.snapshot.data.type === "detail") selected = response.snapshot.data.value;
    } catch (reason) { if (selectionCurrent(scope) && generation === selectionGeneration) error = reason instanceof Error ? reason.message : String(reason); }
  }
  function applyFilter() {
    nextSelection();
    const query = structuredClone($state.snapshot(draft));
    if (query.provider === "github" && searchText.trim()) query.qualifiers = `${query.qualifiers} ${searchText.trim()}`.trim();
    applied = query; page = 1; revision++;
  }
  /** A control replaces its constraint in the effective query, so the same native qualifiers leave the search text first. */
  function clearSearchConstraints(constraints: { state?: boolean; milestone?: boolean }) { if (draft.provider === "github") searchText = withoutSearchConstraints(searchText, constraints); }
  function setState(value: "open" | "closed" | "all") { clearSearchConstraints({ state: true }); draft = withIssueState(draft, value); applyFilter(); }
  function setMilestone(value: MilestoneFilter) { clearSearchConstraints({ milestone: true }); draft = withIssueMilestone(draft, value); applyFilter(); }
  // Lazy: nothing is read until the Milestones tab is open, and returning to it reuses the loaded page.
  $effect(() => {
    const scope = selectionAcquisition;
    const key = JSON.stringify([milestoneState, milestonePage, milestoneRevision, offline]);
    const read = { action: "milestones" as const, state: milestoneState, page: milestonePage };
    const useCache = offline;
    if (section !== "milestones" || !selection || !connected || untrack(() => milestonesLoaded) === key) return;
    let current = true;
    milestonesLoading = true; milestonesError = "";
    void reader.read("milestones", read, useCache).then(value => {
      if (!current || !selectionCurrent(scope) || !value) return;
      milestones = value; milestonesLoaded = key;
    }).catch(reason => { if (current && selectionCurrent(scope)) milestonesError = reason instanceof Error ? reason.message : String(reason); })
      .finally(() => { if (current && selectionCurrent(scope)) milestonesLoading = false; });
    return () => { current = false; };
  });
  function showMilestones(state: ForgeMilestoneFilter) { milestoneState = state; milestonePage = 1; }
  /** Opens Issues filtered to this milestone, including closed issues. */
  function openMilestone(title: string) {
    section = "issues";
    clearSearchConstraints({ state: true, milestone: true });
    draft = withIssueState(withIssueMilestone(draft, { kind: "title", title }), "all");
    applyFilter();
  }
  function listKey(event: KeyboardEvent) {
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    const rows = issueGroups.flatMap(group => group.items);
    if (!rows.length) return;
    event.preventDefault();
    const index = rows.findIndex(value => selected && issueHandleKey(value.handle) === issueHandleKey(selected.handle));
    const next = Math.max(0, Math.min(rows.length - 1, index + (event.key === "ArrowDown" ? 1 : -1)));
    const issue = rows[next];
    if (issue) selectIssue(issue);
    const list = event.currentTarget instanceof HTMLElement ? event.currentTarget.closest(".issue-list") : null;
    const buttons = list?.querySelectorAll<HTMLButtonElement>(".issue-row");
    buttons?.[next]?.focus();
  }
  function pickMetadata(kind: ForgeIssueMetadataKind, id: string) {
    const option = metadata[kind].find(value => value.id === id);
    if (!option) return;
    if (kind === "milestones") { clearSearchConstraints({ milestone: true }); draft = withIssueMilestone(draft, { kind: "title", title: option.name }); }
    else if (draft.provider === "github") {
      const qualifier = kind === "labels" ? "label" : "assignee";
      draft.qualifiers = `${draft.qualifiers} ${qualifier}:${JSON.stringify(option.name)}`.trim();
    } else if (kind === "labels") draft.labels = [...new Set([...draft.labels, option.name])];
    else draft.assignee_id = option.id;
  }
  async function saveFilters(filters: SavedForgeIssueFilter[]) {
    if (!connected || !mounted || !selection) return;
    const scope = selectionAcquisition;
    await store.applyPreferences(machineId, "this_machine", [{ key: { field: "issue_filters" }, change: { mode: "set", value: { field: "issue_filters", value: filters } } }], "Saved issue filters", () => selectionCurrent(scope));
  }
  async function showDrafts(after: string | null = null) {
    if (!selection || draftBusy || !connected || !mounted) return;
    const scope = selectionAcquisition;
    draftBusy = true; error = ""; draftsOpen = true;
    try {
      const response = await issueDrafts(selection.machineId, selection.owner, { op: "list", after });
      if (!selectionCurrent(scope) || response.op !== "list") return;
      localDrafts = after ? [...localDrafts, ...response.data.drafts] : response.data.drafts;
      draftAfter = response.data.next ?? null;
    } catch (reason) { if (selectionCurrent(scope)) error = reason instanceof Error ? reason.message : String(reason); }
    finally { if (selectionCurrent(scope)) draftBusy = false; }
  }
  async function deleteDraft(saved: ForgeIssueDraft) {
    if (!selection || draftBusy || !connected || !mounted) return;
    const scope = selectionAcquisition;
    draftBusy = true;
    try {
      await issueDrafts(selection.machineId, selection.owner, { op: "delete", id: saved.id, expected_revision: saved.revision });
      if (selectionCurrent(scope)) { localDrafts = localDrafts.filter(value => value.id !== saved.id); if (editor?.saved?.id === saved.id) editor = null; }
    } catch (reason) { if (selectionCurrent(scope)) error = reason instanceof Error ? reason.message : String(reason); }
    finally { if (selectionCurrent(scope)) draftBusy = false; }
  }
  function createIssue() {
    if (!identity || !actor || !connected || !mounted) return;
    nextSelection();
    try { editor = { key: crypto.randomUUID(), target: issueRepositoryTarget(identity, actor.id), initial: { action: "create", title: "", body: "" }, base: null, saved: null }; }
    catch (reason) { error = reason instanceof Error ? reason.message : String(reason); }
  }
  function editIssue(action: IssueAction, issue: ForgeIssue) {
    if (!connected || !mounted) return;
    nextSelection();
    const base = issueDraftSnapshot(issue);
    let initial: ForgeIssueMutation;
    switch (action) {
      case "edit": initial = { action: "edit", title: base.title, body: base.body }; break;
      case "comment": initial = { action: "comment", body: "" }; break;
      case "add_labels": initial = { action: "add_labels", labels: [] }; break;
      case "remove_label": initial = { action: "remove_label", label: base.labels[0] ?? "" }; break;
      case "assignees": initial = { action: "assignees", users: base.assignees }; break;
      case "milestone": initial = { action: "milestone", milestone: base.milestone }; void loadMetadata("milestones"); break;
      case "close": case "reopen": initial = { action: "state", closed: action === "close" }; break;
      case "add_sub_issue": {
        const child = issues?.items.find(value => issueHandleKey(value.handle) !== issueHandleKey(issue.handle));
        if (!child) { error = "Search for the child issue in this repository, then choose Add child issue."; return; }
        initial = { action: "add_sub_issue", child: child.handle }; break;
      }
    }
    editor = { key: crypto.randomUUID(), target: issue.handle, initial, base, saved: null };
  }
  async function editComment(entry: ForgeIssueTimelineEntry, issue: ForgeIssue) {
    if (!selection || offline || !connected || !mounted || entry.author?.id !== actor?.user_id) return;
    const scope = selectionAcquisition;
    const generation = nextSelection();
    try {
      const observed = await readIssueWrite(selection.machineId, selection.owner, issue.handle, true);
      if (!selectionCurrent(scope) || generation !== selectionGeneration) return;
      const comment = observed.comments?.find(value => "id" in value.handle.resource && value.handle.resource.id === entry.id);
      if (!comment || comment.author_id !== actor?.user_id) throw new Error("This comment is no longer editable by the selected account.");
      editor = { key: crypto.randomUUID(), target: issue.handle, initial: { action: "edit_own_comment", comment: comment.handle, body: comment.body, expected_body: comment.body, expected_updated_at: comment.updated_at }, base: observed.snapshot, saved: null };
    } catch (reason) { if (selectionCurrent(scope) && generation === selectionGeneration) error = reason instanceof Error ? reason.message : String(reason); }
  }
  function openTaskSettings() {
    if (!choice || !settingsScope.select(machineId)) return;
    store.settingsRepository = { machineId, projectId: choice.project.id };
    store.settingsSection = "tasks";
    store.view = "settings";
  }
  function revealApproval(operationId: string) { void approvalQueue?.reveal(operationId); }
  function openForgeSettings() { forgeSetup.open({ host: repositoryHost || undefined, machineId: machineId || undefined }); }
</script>

<section class="tasks" class:issues-section={section === "issues"} aria-label="Tasks">
  <header class="toolbar">
    <div class="segmented sections" aria-label="Task sections">{#each ["issues", "milestones", "releases", "schedules"] as tab}<button aria-pressed={section === tab} onclick={() => section = tab as typeof section}>{tab.charAt(0).toUpperCase() + tab.slice(1)}</button>{/each}</div>
    <select class="section-select" use:styledSelect aria-label="Task section" bind:value={section}><option value="issues">Issues</option><option value="milestones">Milestones</option><option value="releases">Releases</option><option value="schedules">Schedules</option></select>
    <span class="spacer"></span>
    {#if section === "issues" && choice && identity}
      <details class="task-menu automatic-menu"><summary class="automatic-chip" aria-label={`Automatic start ${automaticStart.toLowerCase()}`}><span class:on={automaticStart === "On"} class="status-dot"></span><span class="automatic-label">Automatic start </span>{automaticStart.toLowerCase()}<Icon name="chevron" /></summary><div class="menu-surface automatic-surface"><button class="btn ghost sm" disabled={settingsScope.busy} onclick={openTaskSettings}>Automatic start settings</button>{#key `${machineId}:${choice.project.id}:${identity.key}`}<TaskDispatcherStatus {machineId} projectId={choice.project.id} knownIssues={issues?.items ?? []} onissue={(handle, attemptId) => void openIssue(handle, attemptId)} />{/key}</div></details>
    {/if}
    {#if section === "issues" && result}<span class="updated" class:stale={result.snapshot.freshness.state === "stale"} data-tooltip={issueFetchLabel(result.snapshot)}>Updated {new Date(result.snapshot.fetched_ms).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })}{result.snapshot.freshness.state === "stale" ? " (cached)" : ""}</span>{/if}
    {#if actor}<div class="account-chip" class:multiple-accounts={accounts.length > 1}>
      {#if accounts.length > 1}<details class="task-menu"><summary aria-label={`Acting account: ${actor.login}`}><span class="avatar">{initials(actor.login)}</span><span>{actor.login}</span><Icon name="chevron" /></summary><div class="menu-surface account-menu"><p>Acting account</p>{#each accounts as account (account.id)}<button disabled={!connected || accountBusy || bindingState !== "acquired"} aria-pressed={account.id === accountId} onclick={() => void selectAccount(account.id)}><span class="avatar">{initials(account.login)}</span>{account.login}{#if account.id === accountId}<Icon name="check" />{/if}</button>{/each}</div></details>{:else}<span class="avatar">{initials(actor.login)}</span><span>{actor.login}</span>{/if}
    </div>{/if}
    {#if section === "issues"}<button class="btn ghost icon-button" aria-label="Refresh issues" data-tooltip="Refresh issues" disabled={!selection || !connected || loading} onclick={() => refresh(false)}><Icon name="refresh" /></button><button class="btn primary sm new-issue" disabled={!selection || !connected} onclick={createIssue}><Icon name="plus" />New issue</button>{/if}
    {#if section === "issues" && loading && result}<ProgressLine label="Refreshing issues…" />{/if}
  </header>
  {#if section === "schedules" && taskTarget}{#key `${taskTarget.machineId}:${taskTarget.projectId}`}<TaskSchedules initialMachineId={machineId} projectScope={taskTarget} />{/key}
  {:else if !connected && !actor}<div class="notice" role="status">{store.machineLabel(machineId)} is offline. Reconnect to see this project’s issues.</div>
  {:else if !repository}
    <div class="empty setup-empty">
      <span class="empty-mark"><Icon name={project?.is_git === false ? "clock" : identity?.forge === "gitlab" ? "gitlab" : identity?.forge === "github" ? "github" : "tasks"} /></span>
      {#if project?.is_git === false}<h2>Schedule work for this project</h2><p>{project.name} isn’t a Git repository, so only schedules are available.</p><button class="btn primary" onclick={() => section = "schedules"}>Open schedules</button>
      {:else if connectionBusy}<h2>Connecting {project?.name ?? "project"}…</h2><p role="status">Loading this project’s Git remote…</p>
      {:else if connectionError}<h2>Couldn’t connect this project</h2><p role="alert">{connectionAccess.text}</p>{#each connectionAccess.links as link (link.url)}<button class="btn primary" onclick={() => void store.openLink(link.url)}>{link.label}</button>{/each}<button class="btn" onclick={() => connectionRevision++}>Retry</button>
      {:else if projectConnection?.status.state === "needs_account"}<h2>Connect {repositoryHost}</h2><p>Add an account to see issues for {project?.name}. Noli connects this project’s repository automatically.</p><button class="btn primary" onclick={openForgeSettings}>Add account for {repositoryHost}</button>
      {:else if projectConnection?.status.state === "unknown_host"}<h2>Connect {repositoryHost}</h2><p>This project’s Git host isn’t connected to Noli yet.</p><button class="btn primary" onclick={openForgeSettings}>Connect {repositoryHost}</button>
      {:else if projectConnection?.status.state === "unavailable"}<h2>Repository unavailable</h2><p role="alert">{unavailableAccess.text}</p>{#each unavailableAccess.links as link (link.url)}<button class="btn primary" onclick={() => void store.openLink(link.url)}>{link.label}</button>{/each}<button class="btn" onclick={() => connectionRevision++}>Retry</button>
      {:else if projectConnection?.status.state === "no_remote"}<h2>No Git remote yet</h2><p>Add a GitHub or GitLab remote to {project?.name ?? "this project"} to see its issues and releases. You can still schedule work without one.</p><button class="btn" onclick={() => section = "schedules"}>Open schedules</button>
      {:else}<h2>Connecting {project?.name ?? "project"}…</h2><p role="status">Resolving this project’s repository.</p><button class="btn" onclick={() => connectionRevision++}>Retry</button>{/if}
    </div>
  {:else if !forgeAcquired || accountBusy || connecting || connectionBusy}<div class="empty connecting" role="status"><span class="spinner"></span><h2>Connecting {identity?.path}…</h2><p>Finding the right account for this repository.</p></div>
  {:else if bindingState === "unknown" && !actor}<div class="empty"><h2>Couldn’t connect this repository</h2><p role="alert">{accountAccess.text}</p>{#each accountAccess.links as link (link.url)}<button class="btn primary" onclick={() => void store.openLink(link.url)}>{link.label}</button>{/each}<button class="btn" disabled={!connected || accountBusy} onclick={() => bindingRevision++}>Try again</button></div>
  {:else if !actor && connectionError}<div class="empty setup-empty"><h2>Couldn’t connect this project</h2><p role="alert">{connectionAccess.text}</p>{#each connectionAccess.links as link (link.url)}<button class="btn primary" onclick={() => void store.openLink(link.url)}>{link.label}</button>{/each}<button class="btn" onclick={() => connectionRevision++}>Retry</button></div>
  {:else if !actor && projectConnection?.status.state === "unavailable"}<div class="empty setup-empty"><h2>Repository unavailable</h2><p role="alert">{unavailableAccess.text}</p>{#each unavailableAccess.links as link (link.url)}<button class="btn primary" onclick={() => void store.openLink(link.url)}>{link.label}</button>{/each}<button class="btn" onclick={() => connectionRevision++}>Retry</button></div>
  {:else if !actor && projectConnection?.status.state === "unknown_host"}<div class="empty setup-empty"><h2>Connect {repositoryHost}</h2><p>This project’s Git host isn’t connected to Noli yet.</p><button class="btn primary" onclick={openForgeSettings}>Connect {repositoryHost}</button></div>
  {:else if !actor}<div class="empty setup-empty"><span class="empty-mark"><Icon name={identity?.forge === "gitlab" ? "gitlab" : "github"} /></span><h2>{needsReconnect ? "Sign in again" : `Connect ${repositoryHost}`}</h2><p>{needsReconnect ? "Your account needs to sign in again before Noli can access this repository." : `Add an account for ${repositoryHost} to see issues in ${identity?.path}. Noli connects the repository automatically.`}</p><button class="btn primary" onclick={openForgeSettings}>Add account for {repositoryHost}</button></div>
  {:else}
    {#if accountError}<p class="error" role="alert">Could not confirm this repository's account. {accountError}<button class="btn sm" disabled={!connected || accountBusy} onclick={() => bindingRevision++}>Retry account lookup</button></p>{/if}
    {#if !connected}<div class="notice" role="status">{store.machineLabel(machineId)} is offline. Showing last observed issues and attempt history. Reconnect to make changes.</div>{/if}
    {#if section === "milestones"}
      <MilestoneList response={milestones} state={milestoneState} page={milestonePage} loading={milestonesLoading} error={milestonesError} onstate={showMilestones} onpage={value => milestonePage = value} onrefresh={() => milestoneRevision++} onopen={openMilestone} />
    {:else if section === "releases"}
      {#if openWorkspace}<label class="toolbar"><input type="checkbox" bind:checked={useThreadWorkspace} />Use open task workspace for local tag signing and push</label>{/if}
      <ReleasePane selection={releaseSelection} {connected} publication={authorityPublication} onprepared={revealApproval} />
    {:else}
    {#if boardOpen && selection}{#key selectionKey}<BoardPane {selection} {offline} onprepared={revealApproval} onissue={handle => { if (handle.kind === "issue") void openIssue(handle); else void store.openLink(handle.web_url); }} />{/key}{/if}
    {#if error}<p class="error" role="alert">{error}</p>{/if}
    {#if draftsOpen}<section class="draft-list" aria-label="Local issue drafts"><p>Saved on {store.machineLabel(machineId)}. Drafts never send automatically.</p>
      {#each localDrafts as saved (saved.id)}<div class="draft-row"><button class="btn sm" onclick={() => { nextSelection(); editor = { key: saved.id, target: saved.content.target, initial: saved.content.mutation, base: saved.content.base ?? null, saved }; }}>{issueActionTitle(saved.content.mutation)}{saved.content.mutation.action === "create" ? `: ${saved.content.mutation.title}` : ""}</button><time datetime={new Date(saved.updated_ms).toISOString()}>{new Date(saved.updated_ms).toLocaleString()}</time><button class="btn sm" disabled={draftBusy} onclick={() => void deleteDraft(saved)}>Delete draft</button></div>{/each}
      {#if !localDrafts.length && !draftBusy}<p>No saved drafts.</p>{/if}{#if draftAfter}<button class="btn sm" disabled={draftBusy} onclick={() => void showDrafts(draftAfter)}>More drafts</button>{/if}
    </section>{/if}
    <div class="browser" aria-busy={loading}>
      <div class="issue-list" role="group" aria-label="Issues">
    <div class="issue-toolbar">
    <form class="filters" onsubmit={event => { event.preventDefault(); applyFilter(); }}>
      <div class="search-field"><Icon name="search" />{#if draft.provider === "github"}<input class="input" aria-label="Search GitHub issues" bind:value={searchText} placeholder="Search issues…" maxlength="2048" />{:else}<input class="input" aria-label="GitLab issue search" bind:value={draft.search} placeholder="Search issues…" maxlength="2048" />{/if}<button class="search-submit" type="submit" disabled={!selection || loading} aria-label="Search issues">↵</button></div>
      <select class="state-filter" use:styledSelect aria-label="Issue state" value={queryState} onchange={event => setState(event.currentTarget.value as "open" | "closed" | "all")}><option value="open">Open</option><option value="closed">Closed</option><option value="all">All states</option></select>
      <details class="task-menu filter-popover" ontoggle={event => { if (event.currentTarget.open) void loadFilterOptions(); }}><summary class="toolbar-summary">Filters<Icon name="chevron" /></summary><div class="menu-surface filter-options">
        <div class="filter-heading"><strong>Filters</strong><button class="btn sm primary" type="submit">Apply filters</button></div>
      <!-- Choices come from the loaded page and one lazily loaded repository milestone page, never per-issue reads. -->
      <div class="milestone-filter" onfocusin={() => { if (!metadata.milestones.length) void loadMetadata("milestones"); }}><MilestoneMark /><select class="milestone-select" use:styledSelect aria-label="Milestone filter" value={milestoneFilterValue(queryMilestone)} onchange={event => setMilestone(milestoneFilterFrom(event.currentTarget.value))}><option value="">All milestones</option><option value="none">No milestone</option>{#each milestoneChoices as title (title)}<option value={`title:${title}`}>{title}</option>{/each}</select></div>
        <label>Group this page<select use:styledSelect bind:value={groupBy}><option value="">None</option><option value="state">State</option><option value="labels">Labels</option><option value="milestone">Milestone</option></select></label>
        {#if draft.provider === "github"}<label class="exact-query">Search qualifiers<textarea class="input" aria-label="GitHub search qualifiers" bind:value={draft.qualifiers} placeholder='is:open label:bug assignee:@me sort:updated-desc' maxlength="2048" rows="3"></textarea></label><p class="filter-help">Any GitHub search qualifiers; added to your filters.</p>{/if}
        {#if draft.provider === "github"}<label>Order<select use:styledSelect value={querySort.field} onchange={event => draft = withIssueSort(draft, event.currentTarget.value, querySort.direction)}><option value="updated">Updated</option><option value="created">Created</option><option value="comments">Comments</option></select></label><label>Direction<select use:styledSelect value={querySort.direction} onchange={event => draft = withIssueSort(draft, querySort.field, event.currentTarget.value)}><option value="desc">Descending</option><option value="asc">Ascending</option></select></label>{/if}
        {#each ["labels", "milestones", "assignees"] as kind}
          {@const field = kind as ForgeIssueMetadataKind}
          <label>{field === "labels" ? "Labels" : field === "milestones" ? "Milestone" : "Assignee"}<select use:styledSelect aria-label={`Choose ${field === "labels" ? "label" : field === "milestones" ? "milestone" : "assignee"}`} value="" onchange={event => pickMetadata(field, event.currentTarget.value)}><option value="">Choose…</option>{#each metadata[field] as value (value.id)}<option value={value.id}>{value.name}</option>{/each}</select></label>
          <button class="btn sm" type="button" disabled={!selection || metadataBusy !== null || metadataPages[field] === null} onclick={() => void loadMetadata(field)}>{metadata[field].length ? "Next values" : "Load values"}</button>
        {/each}
        {#if draft.provider === "gitlab"}
          {#if draft.labels.length}<div class="selected-filters">{#each draft.labels as label}<button class="btn sm" type="button" aria-label={`Remove label filter ${label}`} onclick={() => { if (draft.provider === "gitlab") draft.labels = draft.labels.filter(value => value !== label); }}>{label} ×</button>{/each}</div>{/if}
          {#if draft.milestone}<button class="btn sm" type="button" onclick={() => { if (draft.provider === "gitlab") draft.milestone = null; }}>Clear milestone: {draft.milestone}</button>{/if}
          {#if draft.assignee_id}<button class="btn sm" type="button" onclick={() => { if (draft.provider === "gitlab") draft.assignee_id = null; }}>Clear assignee: {metadata.assignees.find(value => draft.provider === "gitlab" && value.id === draft.assignee_id)?.name ?? "Selected assignee"}</button>{/if}
          <details><summary>Advanced exact filters</summary><p>Use exact values when they are not available in the pickers. Author lookup is not available here.</p>
            <label>Labels<input class="input" value={draft.labels.join(",")} onchange={event => { if (draft.provider === "gitlab") draft.labels = event.currentTarget.value.split(",").filter(Boolean); }} /></label>
            <label>Milestone<input class="input" value={draft.milestone ?? ""} onchange={event => { if (draft.provider === "gitlab") draft.milestone = event.currentTarget.value || null; }} /></label>
            <label>Assignee ID<input class="input" inputmode="numeric" value={draft.assignee_id ?? ""} onchange={event => { if (draft.provider === "gitlab") draft.assignee_id = event.currentTarget.value || null; }} /></label>
            <label>Author ID<input class="input" inputmode="numeric" value={draft.author_id ?? ""} onchange={event => { if (draft.provider === "gitlab") draft.author_id = event.currentTarget.value || null; }} /></label>
          </details>
          <label>Confidential<select use:styledSelect value={draft.confidential === null ? "all" : String(draft.confidential)} onchange={event => { if (draft.provider === "gitlab") draft.confidential = event.currentTarget.value === "all" ? null : event.currentTarget.value === "true"; }}><option value="all">Any</option><option value="true">Confidential</option><option value="false">Public</option></select></label>
          <label>Order<select use:styledSelect bind:value={draft.order_by}><option value="updated_at">Updated</option><option value="created_at">Created</option><option value="due_date">Due date</option><option value="title">Title</option></select></label>
          <label>Direction<select use:styledSelect bind:value={draft.sort}><option value="desc">Descending</option><option value="asc">Ascending</option></select></label>
        {/if}
        {#if metadataError}<p class="error" role="alert">{metadataError}</p>{/if}
      </div></details>
    </form>
    <details class="task-menu saved-popover"><summary class="toolbar-summary">Saved filters<Icon name="chevron" /></summary><div class="menu-surface saved">
      <select use:styledSelect aria-label="Saved issue filters" bind:value={savedName} onchange={() => { const filter = saved.find(value => value.name === savedName); if (filter) { searchText = ""; draft = structuredClone($state.snapshot(filter.query)); applyFilter(); } }}><option value="">Choose a saved filter</option>{#each saved.filter(value => value.query.provider === draft.provider) as filter (filter.name)}<option value={filter.name}>{filter.name}</option>{/each}</select>
      <input class="input" aria-label="Filter name" placeholder="Name this filter…" maxlength="80" bind:value={filterName} />
      <button class="btn primary sm" disabled={!filterName.trim() || !store.preferencesCurrent(machineId) || saved.length >= 30} onclick={() => { const query = structuredClone($state.snapshot(draft)); if (query.provider === "github" && searchText.trim()) query.qualifiers = `${query.qualifiers} ${searchText.trim()}`.trim(); void saveFilters([...saved.filter(value => value.name !== filterName.trim()), { name: filterName.trim(), query }]); }}>Save filter on this machine</button>
      {#if savedName}<button class="btn ghost sm" onclick={() => { void saveFilters(saved.filter(value => value.name !== savedName)); savedName = ""; }}>Delete saved filter</button>{/if}
    </div></details>
    <details class="task-menu overflow-popover"><summary class="toolbar-summary" aria-label="More issue views">•••</summary><div class="menu-surface overflow-menu"><button disabled={!selection || !connected} aria-pressed={boardOpen} onclick={() => boardOpen = !boardOpen}><Icon name="layers" />Boards</button><button disabled={!selection || !connected || draftBusy} aria-pressed={draftsOpen} onclick={() => { if (draftsOpen) draftsOpen = false; else void showDrafts(); }}><Icon name="list" />Local drafts</button><button disabled={!selection || !connected || (loading && offline)} aria-pressed={offline} onclick={() => refresh(true)}><Icon name="clock" />Cached / offline view</button></div></details>
    </div>
        {#if loading && !issues}<div class="skeleton-list loading-delay" aria-busy="true"><span class="sr-only" role="status">Loading issues…</span>{#each [1, 2, 3, 4, 5, 6, 7] as row}<div class="skeleton-row"><Skeleton width={`${65 + row * 4}%`} height="12px" /><Skeleton width="32%" height="9px" /></div>{/each}</div>{:else if issues && !issues.items.length}<div class="list-empty"><Icon name="check" /><h3>No matching issues</h3><p>Try another search or change your filters.</p></div>{/if}
        {#each issueGroups as group (group.key)}
          {#if group.key}<h3 class="group-label">{group.key}</h3>{/if}
          {#each group.items as issue (issueHandleKey(issue.handle))}
            <button class="issue-row" class:chosen={!!selected && issueHandleKey(selected.handle) === issueHandleKey(issue.handle)} aria-pressed={!!selected && issueHandleKey(selected.handle) === issueHandleKey(issue.handle)} onkeydown={listKey} onclick={() => selectIssue(issue)}>
              <span class="issue-content"><span class="title">{issue.title}</span><span class="row-meta"><span class="number">#{issueNumber(issue.handle)}</span><time datetime={new Date(issue.updated_ms).toISOString()} data-tooltip={`Updated ${new Date(issue.updated_ms).toLocaleString()}`}>{new Date(issue.updated_ms).toLocaleDateString(undefined, { month: "short", day: "numeric" })}</time></span></span>
            </button>
          {/each}
        {/each}
        {#if issues}<nav class="paging" aria-label="Issue pages"><button class="btn sm" disabled={page <= 1 || loading} onclick={() => changePage(page - 1)}>Previous</button><span>Page {page}</span><button class="btn sm" disabled={!issues.next_page || loading} onclick={() => { if (issues.next_page) changePage(issues.next_page); }}>Next</button></nav>{/if}
        {#if issues?.truncated}<p class="notice">Results are limited. Narrow the filters to find more issues.</p>{/if}
      </div>
      <div class="pane">{#if editor && selection}{#key `${selectionKey}:${editor.key}`}<IssueEditor {selection} target={editor.target} initial={editor.initial} base={editor.base} saved={editor.saved} {offline} children={issues?.items ?? []} {metadata} onprepared={revealApproval} onclose={() => editor = null} onsaved={() => { if (draftsOpen) void showDrafts(); }} />{/key}{:else if selected && selection && choice}{#key `${selectionKey}:${choice.project.id}:${issueHandleKey(selected.handle)}:${detailRevision}`}<IssuePane {selection} projectId={choice.project.id} issue={selected} {offline} {inspectAttemptId} actorId={actor?.user_id} onprepared={revealApproval} onaction={connected ? editIssue : undefined} oneditcomment={connected ? (entry, issue) => void editComment(entry, issue) : undefined} onissue={handle => void openIssue(handle)} />{/key}{:else if loading}<div class="detail-skeleton loading-delay" aria-busy="true"><span class="sr-only" role="status">Loading issue…</span><div class="skeleton-header"><Skeleton width="78%" height="24px" /><Skeleton width="38%" height="12px" /></div>{#each [1, 2, 3, 4, 5] as row}<Skeleton width={`${94 - row * 5}%`} height="13px" />{/each}</div>{:else}<p class="empty">Select an issue to read its discussion.</p>{/if}</div>
    </div>
    {/if}
  {/if}
  {#if approvalSubject && machineId}
    {#key `${machineId}:${JSON.stringify(approvalSubject)}`}
      <ForgeApprovalQueue bind:this={approvalQueue} {machineId} subject={approvalSubject} actingAccount={actor?.id ?? null} available={connected && !!actor} />
    {/key}
  {/if}
</section>

<style>
  /* Inline-size containment removes content from intrinsic width; as a flex item the page needs an explicit basis. */
  .tasks { container:tasks / inline-size; flex:1 1 0; display:flex; flex-direction:column; min-width:0; min-height:0; height:100%; overflow:auto; color:var(--text); background:var(--panel); }.tasks.issues-section { overflow:hidden; }
  .toolbar { position:relative; display:flex; align-items:center; flex-wrap:nowrap; gap:10px; padding:10px 16px; border-bottom:1px solid var(--border); flex-shrink:0; }
  .spacer { flex:1; } button,summary,input,textarea { font:inherit; }
  button:focus-visible,summary:focus-visible { outline:2px solid var(--accent); outline-offset:3px; }
  .segmented { display:flex; align-items:center; padding:3px; border-radius:var(--radius); background:var(--bg); border:1px solid var(--border); }
  .segmented button { border:0; background:none; border-radius:calc(var(--radius) - 2px); padding:6px 11px; color:var(--muted); font-size:12px; cursor:pointer; white-space:nowrap; }
  .segmented button[aria-pressed="true"] { background:var(--panel-raised); color:var(--text); box-shadow:0 1px 3px color-mix(in srgb,var(--text) 8%,transparent); }
  .task-menu { position:relative; min-width:0; } summary { display:flex; align-items:center; gap:7px; cursor:pointer; list-style:none; font-size:12px; border-radius:var(--radius); } summary::-webkit-details-marker { display:none; }
  .task-menu > .menu-surface { position:absolute; top:calc(100% + 8px); left:0; z-index:30; box-sizing:border-box; border:1px solid var(--border); border-radius:var(--radius-lg); box-shadow:0 12px 36px color-mix(in srgb,var(--text) 12%,transparent); background:var(--panel-raised); }
  .account-menu button,.overflow-menu button { display:flex; align-items:center; gap:10px; width:100%; border:0; background:transparent; text-align:left; border-radius:var(--radius); color:var(--text); padding:10px; cursor:pointer; font-size:12px; }
  .account-menu button:hover,.overflow-menu button:hover { background:var(--panel-hover); }
  .account-chip,.account-chip summary { display:flex; align-items:center; gap:6px; font-size:11px; color:var(--muted); }.avatar { display:inline-flex; align-items:center; justify-content:center; width:23px; height:23px; border-radius:50%; flex-shrink:0; background:var(--panel-hover); color:var(--text-2); font-size:9px; font-weight:600; }.account-menu { width:220px; padding:6px; }.account-menu p { margin:7px 10px; font-size:10px; color:var(--muted); }.icon-button { padding:7px; }
  .automatic-chip { display:inline-flex; align-items:center; gap:5px; padding:4px 8px; border:1px solid var(--border); border-radius:20px; background:transparent; color:var(--muted); font-size:10px; cursor:pointer; }.automatic-chip :global(svg) { width:10px; height:10px; }.status-dot { height:5px; width:5px; border-radius:50%; background:var(--muted); }.status-dot.on { background:var(--ok); }.section-select { display:none; }
  .issue-toolbar { position:sticky; top:0; z-index:5; display:flex; align-items:center; flex-wrap:wrap; gap:6px; padding:10px 12px; border-bottom:1px solid var(--border); background:var(--panel); }.filters { display:contents; }
  .search-field { display:flex; align-items:center; gap:6px; flex:1 1 calc(100% - 100px); min-width:120px; padding:4px 7px; border:1px solid var(--border); border-radius:var(--radius); background:var(--bg); color:var(--muted); }.search-field input { flex:1; min-width:0; width:100%; border:0; padding:3px 0; background:transparent; box-shadow:none; font-size:12px; }.search-submit { background:none; border:0; color:var(--muted); cursor:pointer; }
  .toolbar-summary { padding:8px; white-space:nowrap; color:var(--muted); }.toolbar-summary:hover { background:var(--panel-hover); color:var(--text); }.toolbar-summary :global(svg) { width:10px; height:10px; }
  .milestone-filter { display:flex; align-items:center; gap:6px; min-width:0; color:var(--muted); }.milestone-select { height:32px; max-width:200px; font-size:12px; }
  .filter-options { display:flex; flex-direction:column; gap:12px; width:250px; max-width:calc(100cqw - 36px); max-height:min(560px,65dvh); overflow:auto; padding:16px; }.filter-heading { display:flex; align-items:center; justify-content:space-between; font-size:13px; }
  label { display:flex; justify-content:space-between; align-items:center; gap:8px; min-width:0; font-size:12px; color:var(--muted); } label .input,label select { min-width:0; max-width:65%; }.filter-options details { font-size:12px; }.filter-options details label { margin-top:10px; }.filter-options details summary { color:var(--text); font-size:12px; }
  .exact-query { flex-direction:column; align-items:stretch; }.exact-query textarea { width:100%; max-width:100%; resize:vertical; box-sizing:border-box; }.filter-help,.filter-options p { margin:0; font-size:11px; line-height:1.5; color:var(--muted); }.selected-filters { display:flex; flex-wrap:wrap; gap:4px; }
  .saved { width:260px; padding:14px; display:flex; flex-direction:column; gap:10px; }.saved input,.saved select { box-sizing:border-box; width:100%; min-width:0; }.filter-popover > .menu-surface { left:auto; right:0; } .overflow-popover > .menu-surface { left:auto; right:0; width:215px; padding:6px; }
  .browser { display:grid; grid-template-columns:300px minmax(0,1fr); min-height:0; flex:1 1 0; overflow:hidden; }.issue-list,.pane { overflow:auto; min-height:0; min-width:0; }.issue-list { border-right:1px solid var(--border); }.pane { display:flex; flex-direction:column; }
  .group-label { margin:0; padding:14px 18px 8px; color:var(--muted); font-size:11px; font-weight:600; background:var(--bg); overflow-wrap:anywhere; }
  .issue-row { display:flex; width:100%; padding:12px 16px; text-align:left; border:0; border-bottom:1px solid var(--border); background:transparent; color:inherit; cursor:pointer; }.issue-row:hover { background:var(--panel-hover); }.issue-row.chosen { background:var(--panel-active); box-shadow:inset 3px 0 var(--accent-strong); }.issue-row:focus-visible { outline:2px solid var(--accent); outline-offset:-3px; }
  .issue-content { flex:1; min-width:0; }.title { display:block; white-space:nowrap; overflow:hidden; text-overflow:ellipsis; line-height:1.5; font-size:13px; font-weight:500; }.row-meta { display:flex; align-items:center; gap:9px; margin-top:5px; color:var(--muted); font-size:11px; font-variant-numeric:tabular-nums; }
  time { white-space:nowrap; font-variant-numeric:tabular-nums; }
  .sr-only { position:absolute; width:1px; height:1px; overflow:hidden; clip-path:inset(50%); white-space:nowrap; }
  .paging { display:flex; justify-content:space-between; align-items:center; padding:14px 18px; font-size:11px; color:var(--muted); }.empty { padding:40px 28px; color:var(--muted); font-size:13px; line-height:1.6; }.empty h2 { font-size:20px; line-height:1.3; letter-spacing:-.025em; color:var(--text); font-weight:600; }.empty p { max-width:440px; }
  .setup-empty,.connecting { display:flex; align-items:center; justify-content:center; flex-direction:column; text-align:center; flex:1; padding-block:64px; }.setup-empty h2 { margin:18px 0 0; }.setup-empty > p { margin:12px 0 22px; }.empty-mark { width:52px; height:52px; display:grid; place-items:center; background:var(--accent-soft); color:var(--accent); border-radius:16px; }.empty-mark :global(svg) { width:25px; height:25px; }
  .list-empty { display:flex; flex-direction:column; align-items:center; text-align:center; padding:50px 20px; color:var(--muted); }.list-empty h3 { font-size:13px; color:var(--text); margin-bottom:0; }.list-empty p { font-size:12px; }
  .notice { padding:9px 22px; font-size:10px; color:var(--muted); flex-shrink:0; }.stale { background:var(--warn-soft); color:var(--text); }.error { margin:0; padding:10px 18px; color:var(--bad); font-size:12px; }
  .draft-list { padding:12px 22px; border-bottom:1px solid var(--border); font-size:12px; max-height:240px; overflow:auto; flex-shrink:0; }.draft-row { display:flex; flex-wrap:wrap; align-items:center; gap:8px; padding:5px 0; }.draft-row time { color:var(--muted); margin-left:auto; }
  .skeleton-row { display:grid; gap:12px; padding:18px 16px; border-bottom:1px solid var(--border); }
  .detail-skeleton { display:grid; align-content:start; gap:16px; padding:24px; }.skeleton-header { display:grid; gap:16px; padding-bottom:24px; margin-bottom:8px; border-bottom:1px solid var(--border); }
  .updated { color:var(--muted); white-space:nowrap; font-size:11px; font-variant-numeric:tabular-nums; }.automatic-surface { width:360px; max-width:calc(100cqw - 28px); padding:10px; }.automatic-menu > .menu-surface { left:auto; right:0; }.automatic-chip { white-space:nowrap; }.sections button { padding:5px 8px; font-size:11px; }.state-filter { width:82px; font-size:11px; }.filter-popover > .menu-surface { left:0; right:auto; }.saved-popover > .menu-surface { left:0; }.milestone-select { max-width:190px; }.toolbar-summary { padding:5px 6px; font-size:11px; }.account-chip > span:last-child { display:none; }
  @container tasks (max-width:1000px) { .account-chip:not(.multiple-accounts) { display:none; }.multiple-accounts summary > span:not(.avatar) { display:none; }.account-chip .menu-surface { left:auto; right:0; }.toolbar { gap:7px; padding-inline:12px; }.browser { grid-template-columns:280px minmax(0,1fr); } }
  @container tasks (max-width:760px) { .toolbar { gap:6px; overflow:visible; }.sections { min-width:0; }.sections button { padding:5px; font-size:10px; }.updated { display:none; }.spacer { min-width:0; }.automatic-chip { font-size:10px; padding:4px 6px; }.new-issue { white-space:nowrap; }.browser { grid-template-columns:1fr; grid-template-rows:minmax(150px,28%) minmax(0,1fr); }.issue-list { border-right:0; border-bottom:1px solid var(--border); }.setup-empty { padding:36px 20px; } }
  @container tasks (max-width:600px) { .sections { display:none; }.section-select { display:block; width:110px; }.automatic-label { display:none; }.automatic-surface { right:-80px; }.new-issue :global(svg) { display:none; }.new-issue { padding-inline:8px; } }
</style>
