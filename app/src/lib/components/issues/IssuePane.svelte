<script lang="ts">
  import { tick } from "svelte";
  import type { Snippet } from "svelte";
  import { readForgeIssues } from "$lib/api";
  import { IssueReader, issueFetchLabel, issueHandleKey, issueNumber, relationVisible, type IssueReadSelection } from "$lib/forge-issues";
  import type { IssueAction } from "$lib/forge-issue-writes";
  import type { ForgeIssue, ForgeIssuesResponse, ForgeIssueRelationKind, ForgeIssueRelations, ForgeResourceHandle, ForgeIssueTimelineStream, ForgeIssueTimelineEntry } from "@melonsmasher/noli-contracts";
  import type { ForgeCiSelection } from "$lib/forge-ci";
  import ForgeCiExplorer from "$lib/components/ForgeCiExplorer.svelte";
  import TaskAttempts from "./TaskAttempts.svelte";
  import MilestoneMark from "./MilestoneMark.svelte";
  import { milestoneDueLabel } from "./tasks-browser";
  import Markdown from "../Markdown.svelte";
  import { store } from "$lib/store.svelte";
  import { styledSelect } from "$lib/styled-select";
  import ForgeResourceDetails from "../ForgeResourceDetails.svelte";
  import Icon from "../Icon.svelte";
  import Skeleton from "../loading/Skeleton.svelte";
  import ProgressLine from "../loading/ProgressLine.svelte";

  let { selection, projectId, issue, offline, onissue, onaction, oneditcomment, actorId, inspectAttemptId = null, onprepared }: { selection: IssueReadSelection; projectId: string; issue: ForgeIssue; offline: boolean; onissue: (handle: ForgeResourceHandle) => void; onaction?: (action: IssueAction, issue: ForgeIssue) => void; oneditcomment?: (entry: ForgeIssueTimelineEntry, issue: ForgeIssue) => void; actorId?: string; inspectAttemptId?: string | null; onprepared?: (operationId: string) => void } = $props();
  let detail = $state<ForgeIssuesResponse | null>(null);
  let timeline = $state<ForgeIssuesResponse | null>(null);
  let relations = $state<Partial<Record<ForgeIssueRelationKind, ForgeIssueRelations>>>({});
  let relationPages = $state<Partial<Record<ForgeIssueRelationKind, number>>>({});
  let hierarchyFresh = $state(false);
  let hierarchyAuthority = $state.raw<object | null>(null);
  let errors = $state<string[]>([]);
  let busy = $state(true);
  let timelinePage = $state(1);
  let timelineStream = $state<ForgeIssueTimelineStream>("discussion");
  let timelineLoading = $state(false);
  let timelineError = $state("");
  let displayedTimelineStream = $state<ForgeIssueTimelineStream>("discussion");
  let timelineRequest = $state({ page: 1, stream: "discussion" as ForgeIssueTimelineStream });
  let timelineGeneration = 0;
  let ciOpen = $state(false);
  let ciSelection = $state<ForgeCiSelection | undefined>();
  let relationBusy = $state<ForgeIssueRelationKind | null>(null);
  type ReviewDestination = { handle: ForgeResourceHandle; machineId: string; threadId: string; current: () => boolean };
  let reviewDestination = $state.raw<ReviewDestination | null>(null);
  let pendingReview = $state.raw<(ReviewDestination & { opening: typeof store.opening; opened: typeof store.open }) | null>(null);
  let reviewOpeningError = $state("");
  let mounted = true;
  $effect(() => () => { mounted = false; });
  const reader = new IssueReader(readForgeIssues, () => nativeAuthority);
  const current = $derived(detail?.snapshot.data.type === "detail" ? detail.snapshot.data.value : issue);
  const entries = $derived(timeline?.snapshot.data.type === "timeline" ? timeline.snapshot.data.value : null);
  const identity = $derived(JSON.stringify([selection, issue.handle, offline]));
  const authorityPublication = $derived(store.servers[selection.machineId]?.info?.forges);
  const nativeAuthority = $derived({ identity, publication: authorityPublication, server: store.servers[selection.machineId], generation: store.servers[selection.machineId]?.generation, serverId: store.servers[selection.machineId]?.info?.server_id, connected: store.isConnected(selection.machineId) });
  const headings: Record<ForgeIssueRelationKind, string> = { children: "Child issues", blocked_by: "Blocked by", blocking: "Blocking", related: "Related issues", reviews: "Linked reviews" };
  const hierarchy = $derived(relations.children);
  const canAddChild = $derived(!offline && !busy && hierarchyFresh && hierarchyAuthority === nativeAuthority && !!hierarchy && relationVisible(hierarchy) && hierarchy.write_permission?.state === "allowed" && nativeAuthority.connected && nativeAuthority.generation === selection.connectionGeneration);

  async function loadRelation(kind: ForgeIssueRelationKind, page: number) {
    const authority = nativeAuthority;
    if (kind === "children") { hierarchyFresh = false; hierarchyAuthority = null; }
    const result = await reader.read(`relations:${kind}`, { action: "relations", handle: issue.handle, kind, page }, offline);
    if (mounted && authority === nativeAuthority && result?.snapshot.data.type === "relations") {
      relations[kind] = result.snapshot.data.value; relationPages[kind] = page;
      if (kind === "children") { hierarchyFresh = result.snapshot.freshness.state === "fresh"; hierarchyAuthority = authority; }
    }
  }
  $effect.pre(() => {
    nativeAuthority;
    if (!nativeAuthority.connected) { busy = false; timelineLoading = false; relationBusy = null; hierarchyFresh = false; hierarchyAuthority = null; return; }
    reader.reset(selection);
    detail = null; timeline = null; relations = {}; relationPages = {}; errors = []; busy = true; ciOpen = false; ciSelection = undefined; timelinePage = 1;
    hierarchyFresh = false; hierarchyAuthority = null;
    timelineStream = "discussion";
    displayedTimelineStream = "discussion"; timelineError = ""; timelineGeneration++;
    let current = true;
    const started = performance.now();
    const handle = issue.handle;
    const kinds: ForgeIssueRelationKind[] = handle.repository.provider === "github" ? ["children", "blocked_by", "blocking"] : ["children", "related", "blocked_by", "blocking", "reviews"];
    const record = (reason: unknown) => { if (current) errors = [...errors, reason instanceof Error ? reason.message : String(reason)]; };
    const reads = [
      reader.read("detail", { action: "detail", handle }, offline).then(value => { if (current && value) detail = value; }).catch(record),
      changeTimeline(1, "discussion"),
      ...kinds.map(kind => loadRelation(kind, 1).catch(record)),
    ];
    void Promise.all(reads).then(async () => {
      if (!current) return;
      busy = false;
      await tick();
      await new Promise<void>(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
      if (current && detail && timeline && !errors.length && !timelineError) window.dispatchEvent(new CustomEvent("noli:issue-pane-ready", { detail: { durationMs: performance.now() - started, owner: JSON.stringify(selection), handle: issueHandleKey(handle), source: offline ? "cache" : "provider", fetchedMs: detail.snapshot.fetched_ms } }));
    });
    return () => { current = false; reader.reset(null); };
  });
  async function changeTimeline(page: number, stream: ForgeIssueTimelineStream = timelineStream) {
    if (!mounted || !nativeAuthority.connected) return;
    const authority = nativeAuthority; const generation = ++timelineGeneration;
    const current = () => mounted && authority === nativeAuthority && generation === timelineGeneration;
    timelineLoading = true; timelineError = ""; timelineRequest = { page, stream };
    try {
      const value = await reader.read("timeline", { action: "timeline", handle: issue.handle, stream, page }, offline);
      if (current() && value) { timeline = value; timelinePage = page; displayedTimelineStream = stream; }
    } catch (reason) { if (current()) timelineError = reason instanceof Error ? reason.message : String(reason); }
    finally { if (current()) timelineLoading = false; }
  }
  async function changeRelation(kind: ForgeIssueRelationKind, page: number) {
    if (!mounted || !nativeAuthority.connected) return;
    const authority = nativeAuthority;
    relationBusy = kind;
    try { await loadRelation(kind, page); }
    catch (reason) { if (mounted && authority === nativeAuthority) errors = [...errors, reason instanceof Error ? reason.message : String(reason)]; }
    finally { if (mounted && authority === nativeAuthority) relationBusy = null; }
  }
  function inspect(handle: ForgeResourceHandle) {
    if (handle.origin !== issue.handle.origin || handle.account !== issue.handle.account || JSON.stringify(handle.repository) !== JSON.stringify(issue.handle.repository)) {
      void store.openLink(handle.web_url);
    } else if (handle.kind === "review") { ciSelection = { review: handle }; ciOpen = true; }
    else if (handle.kind === "issue") onissue(handle);
    else void store.openLink(handle.web_url);
  }
  async function inspectAttemptReview(handle: ForgeResourceHandle, machineId: string, threadId: string, isCurrent: () => boolean) {
    const authority = nativeAuthority; const view = store.view;
    const current = () => mounted && authority === nativeAuthority && isCurrent() && !offline && store.view === view;
    if (!current()) return;
    reviewDestination = null; reviewOpeningError = "";
    const registration = store.openThread(machineId, threadId);
    const request = { handle, machineId, threadId, current, opening: store.opening, opened: store.open };
    pendingReview = request;
    try { await registration; }
    catch (reason) {
      if (pendingReview === request && current()) { pendingReview = null; reviewOpeningError = reason instanceof Error ? reason.message : String(reason); }
    }
  }
  $effect.pre(() => {
    const request = pendingReview;
    if (request) {
      if (!request.current()) pendingReview = null;
      else if (store.opening) {
        if (store.opening !== request.opening) pendingReview = null;
        else if (store.opening.error) { reviewOpeningError = store.opening.error; pendingReview = null; }
      } else if (store.open) {
        const opened = store.open;
        if (opened.machineId === request.machineId && opened.id === request.threadId && (!request.opened || request.opened === opened)) {
          reviewDestination = { handle: request.handle, machineId: request.machineId, threadId: request.threadId, current: () => request.current() && store.open === opened };
        }
        pendingReview = null;
      } else pendingReview = null;
    }
    if (reviewDestination && !reviewDestination.current()) reviewDestination = null;
  });
</script>

{#snippet issueContent(controls: Snippet, attempts: Snippet)}
<article class="issue-pane" aria-label={`Issue ${issueNumber(current.handle)}`} aria-busy={busy} data-issue-pane={issueHandleKey(issue.handle)}>
  <header class="detail-header">
    {#if busy && !detail}<div class="header-skeleton loading-delay" aria-busy="true"><span class="sr-only" role="status">Loading issue…</span><Skeleton width="75%" height="24px" /><Skeleton width="42%" height="12px" /></div>
    {:else}<div class="title-block"><h1>{current.title} <span class="issue-number">#{issueNumber(current.handle)}</span></h1><div class="metadata"><span class="state-pill" class:closed={current.state === "closed"}>{current.state === "closed" ? "Closed" : "Open"}</span><span>{current.author?.login ?? "Unknown author"} opened this on <time datetime={new Date(current.created_ms).toISOString()}>{new Date(current.created_ms).toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric" })}</time></span>{#each current.labels as label}<span class="label">{label}</span>{/each}</div></div>{/if}
    <div class="header-actions">{#if onaction}<button class="btn ghost sm" onclick={() => onaction?.("edit", current)}>Edit</button>{/if}<button class="btn ghost sm upstream" onclick={() => void store.openLink(current.handle.web_url)}>Open on {current.handle.repository.provider === "gitlab" ? "GitLab" : "GitHub"}</button>{@render controls()}</div>
    {#if busy}<ProgressLine label="Loading issue…" />{/if}
    {#if pendingReview}<p class="muted" role="status">Opening review…</p>{/if}
    {#if reviewOpeningError}<p class="error" role="alert">Could not open review. {reviewOpeningError}</p>{/if}
  </header>
  <div class="issue-layout">
  <div class="reading-region" role="region" aria-label="Issue body and discussion">
    {#if onaction}<div class="write-actions"><button class="btn ghost sm" onclick={() => onaction?.("comment", current)}>Comment</button><details><summary>More actions<Icon name="chevron" /></summary><div class="action-menu">
      <button class="btn sm" onclick={() => onaction?.("add_labels", current)}>Add labels</button><button class="btn sm" onclick={() => onaction?.("remove_label", current)}>Remove label</button><button class="btn sm" onclick={() => onaction?.("assignees", current)}>Assignees</button><button class="btn sm" onclick={() => onaction?.("milestone", current)}>Milestone</button>
      {#if canAddChild}<button class="btn sm" onclick={() => { if (canAddChild) onaction?.("add_sub_issue", current); }}>Add child issue</button>{:else if hierarchy?.support.state === "unknown" || hierarchy?.permission.state === "unknown" || (hierarchy?.support.state === "supported" && (!hierarchy.write_permission || hierarchy.write_permission.state === "unknown"))}<span class="muted" role="status">Permission to add child issues is not confirmed.</span>{:else if hierarchy?.write_permission?.state === "denied"}<span class="muted" role="status">{hierarchy.write_permission.reason}</span>{:else if hierarchy?.permission.state === "denied"}<span class="muted" role="status">{hierarchy.permission.reason}</span>{/if}
      <button class="btn sm" disabled={offline} onclick={() => onaction?.(current.state === "closed" ? "reopen" : "close", current)}>{current.state === "closed" ? "Reopen" : "Close"}</button>
    </div></details></div>{/if}
  {#each errors as error}<p class="error" role="alert">{error}</p>{/each}
  {#if busy && !detail}<div class="body-skeleton loading-delay" aria-busy="true"><span class="sr-only" role="status">Loading issue body…</span>{#each [1, 2, 3, 4, 5, 6] as row}<Skeleton width={`${98 - row * 4}%`} height="13px" />{/each}</div>{:else if current.body}<div class="body"><Markdown source={current.body} policy="provider" /></div>{/if}
  <section class="timeline" aria-label="Issue discussion" aria-busy={timelineLoading}><h2>Discussion</h2>
    {#if issue.handle.repository.provider === "gitlab"}<select use:styledSelect aria-label="Discussion and event stream" bind:value={timelineStream} onchange={() => void changeTimeline(1)}><option value="discussion">Comments and system notes</option><option value="labels">Label events</option><option value="milestones">Milestone events</option><option value="state">State events</option></select>{/if}
    {#if timeline}<p class:stale={timeline.snapshot.freshness.state === "stale"} class="freshness">{issueFetchLabel(timeline.snapshot)}</p>{/if}
    {#if timelineLoading}<div class="discussion-skeleton loading-delay" aria-busy="true"><p class="muted" role="status">Loading discussion…</p>{#each [1, 2, 3] as row}<div><Skeleton width="38%" height="11px" /><Skeleton width={`${95 - row * 6}%`} height="13px" /></div>{/each}</div>{/if}
    {#if timelineError}<p class="error" role="alert">{timelineError}</p><button class="btn sm" onclick={() => void changeTimeline(timelineRequest.page, timelineRequest.stream)}>Retry discussion</button>{/if}
    {#if timeline && displayedTimelineStream !== timelineStream}<p class="muted">Showing the last loaded discussion stream.</p>{/if}
    {#if entries && !entries.items.length}<p class="muted">No entries in this timeline.</p>{/if}
    {#each entries?.items ?? [] as entry (entry.id)}
      <div class="timeline-entry"><div class="event"><strong>{entry.author?.login ?? "System"}</strong><span>{entry.event.replaceAll("_", " ").replaceAll("-", " ")}</span><time datetime={new Date(entry.created_ms).toISOString()}>{new Date(entry.created_ms).toLocaleString()}</time></div>
        {#if entry.body}<Markdown source={entry.body} policy="provider" />{/if}
        {#if oneditcomment && actorId && entry.event === "commented" && entry.author?.id === actorId}<button class="btn sm" disabled={offline} onclick={() => oneditcomment?.(entry, current)}>Edit your comment</button>{/if}
        {#if entry.resource}<button class="related" onclick={() => inspect(entry.resource!)}>Open linked {entry.resource.kind} #{issueNumber(entry.resource)}</button>{/if}
        {#if entry.commit}<button class="related" onclick={() => { ciSelection = { sha: entry.commit!.sha }; ciOpen = true; }}>Inspect commit {entry.commit.sha.slice(0, 12)} and CI</button>{/if}
      </div>
    {/each}
    {#if entries}<nav class="paging" aria-label="Discussion pages"><button class="btn sm" aria-disabled={timelinePage <= 1 || timelineLoading} onclick={() => { if (timelinePage > 1 && !timelineLoading) void changeTimeline(timelinePage - 1, displayedTimelineStream); }}>Previous</button><span>Page {timelinePage}</span><button class="btn sm" aria-disabled={!entries.next_page || timelineLoading} onclick={() => { if (entries.next_page && !timelineLoading) void changeTimeline(entries.next_page, displayedTimelineStream); }}>Next</button></nav>{/if}
    {#if entries?.truncated}<p class="muted">Discussion is limited to 1,000 entries. Open upstream for older context.</p>{/if}
  </section>
  <details class="ci" bind:open={ciOpen}><summary>CI</summary>{#if ciOpen}<ForgeCiExplorer context={{ machineId: selection.machineId, owner: selection.owner, selection: ciSelection }} {onprepared} onselect={value => ciSelection = value} onresource={inspect} />{/if}</details>
  </div>
  <aside class="issue-rail" aria-label="Issue information">
    <section class="rail-field"><h2>Assignees</h2><p>{current.assignees.map(user => user.login).join(", ") || "Unassigned"}</p></section>
    <section class="rail-field"><h2>Milestone</h2>{#if current.milestone}<p><MilestoneMark />{current.milestone.title}</p>{#if current.milestone.due_date}<p class="muted">Due {milestoneDueLabel(current.milestone.due_date)}</p>{/if}{#if current.milestone.state === "closed"}<p class="muted">Closed</p>{/if}{:else}<p>None</p>{/if}</section>
    <section class="rail-field"><h2>Labels</h2><div class="labels">{#each current.labels as label}<span class="label">{label}</span>{:else}<span class="muted">None</span>{/each}</div></section>
    {@render attempts()}
  {#each Object.entries(relations) as [name, value]}
    {@const kind = name as ForgeIssueRelationKind}
    {#if value && relationVisible(value)}
      <section class="relations" aria-label={headings[kind]}><h2>{headings[kind]}</h2>
        {#if !value.page.items.length}<p class="muted">None</p>{/if}
        {#each value.page.items as relation (issueHandleKey(relation.target))}<button class="related" onclick={() => inspect(relation.target)}><span>#{issueNumber(relation.target)}</span>{relation.title}</button>{/each}
        {#if (relationPages[kind] ?? 1) > 1 || value.page.next_page}<nav class="paging" aria-label={`${headings[kind]} pages`}><button class="btn sm" disabled={(relationPages[kind] ?? 1) <= 1 || relationBusy !== null} onclick={() => void changeRelation(kind, (relationPages[kind] ?? 1) - 1)}>Previous</button><span>Page {relationPages[kind] ?? 1}</span><button class="btn sm" disabled={!value.page.next_page || relationBusy !== null} onclick={() => { if (value.page.next_page) void changeRelation(kind, value.page.next_page); }}>Next</button></nav>{/if}
        {#if value.page.truncated}<p class="muted">More relations exist. Open upstream to view the full hierarchy.</p>{/if}
      </section>
    {/if}
  {/each}
    <section class="rail-field"><h2>Visibility</h2><p>{current.confidential ? "Confidential" : "Not confidential"}</p></section>
  </aside>
  </div>
</article>
{/snippet}
<TaskAttempts machineId={selection.machineId} {projectId} issue={current.handle} header={issueContent} {inspectAttemptId} oninspect={inspectAttemptReview} />
{#if reviewDestination}<ForgeResourceDetails handle={reviewDestination.handle} machineId={reviewDestination.machineId} threadId={reviewDestination.threadId} onclose={() => reviewDestination = null} />{/if}

<style>
  .issue-pane { container:issue / inline-size; display:flex; flex-direction:column; flex:1 1 0; min-height:0; min-width:0; font-size:13px; }
  .detail-header { position:relative; display:flex; flex-wrap:wrap; align-items:flex-start; gap:14px; padding:22px 24px; border-bottom:1px solid var(--border); flex-shrink:0; }.title-block { flex:1 1 350px; min-width:0; } h1 { font-size:21px; font-weight:600; letter-spacing:-.025em; line-height:1.4; margin:0 0 10px; overflow-wrap:anywhere; }.issue-number { color:var(--muted); font-weight:400; font-variant-numeric:tabular-nums; }.header-actions { display:flex; align-items:center; flex-wrap:wrap; gap:7px; margin-left:auto; }.header-actions .btn { white-space:nowrap; }
  .metadata,.event { display:flex; align-items:center; flex-wrap:wrap; gap:8px; color:var(--muted); font-size:11px; }.state-pill { display:inline-flex; border:1px solid var(--ok); color:var(--ok); border-radius:20px; padding:2px 8px; }.state-pill.closed { color:var(--muted); border-color:var(--border-strong); }
  .issue-layout { display:grid; grid-template-columns:minmax(0,1fr) 230px; min-height:0; flex:1 1 0; }.reading-region { overflow:auto; min-height:0; min-width:0; padding:18px 24px 40px; }.reading-region > .body,.reading-region > .timeline { max-width:72ch; }.body { overflow-wrap:anywhere; line-height:1.65; }.issue-rail { overflow:auto; min-height:0; min-width:0; border-left:1px solid var(--border); padding:22px 18px; font-size:12px; }.rail-field { margin-bottom:22px; }.rail-field p { margin:7px 0; overflow-wrap:anywhere; display:flex; align-items:center; gap:6px; } h2 { font-size:12px; font-weight:500; margin:0 0 12px; }.rail-field h2,.relations h2 { color:var(--muted); font-size:11px; }.labels { display:flex; flex-wrap:wrap; gap:5px; }.label { display:inline-block; background:var(--panel-hover); color:var(--text-2); border-radius:var(--radius-sm); padding:2px 6px; font-size:11px; }
  .relations { margin:22px 0; }.timeline,.ci { border-top:1px solid var(--border); margin-top:24px; padding-top:18px; }.related { display:flex; gap:6px; width:100%; text-align:left; padding:6px 0; border:0; background:none; color:var(--text-2); font:inherit; cursor:pointer; overflow-wrap:anywhere; }.related span { color:var(--muted); }
  .timeline-entry { padding:18px 0; border-bottom:1px solid var(--border); overflow-wrap:anywhere; }.event { margin-bottom:10px; }.event strong { color:var(--text); font-weight:500; }.event time { font-variant-numeric:tabular-nums; }.paging { display:flex; align-items:center; justify-content:space-between; flex-wrap:wrap; gap:6px; margin-top:12px; font-size:11px; }button[aria-disabled="true"] { opacity:.5; cursor:default; }
  .freshness,.muted { color:var(--muted); font-size:11px; }.stale { color:var(--warn); }.error { color:var(--bad); font-size:12px; }.ci summary { cursor:pointer; font-weight:500; }button:focus-visible,summary:focus-visible,.reading-region:focus-visible { outline:2px solid var(--accent); outline-offset:-2px; }
  .write-actions { display:flex; align-items:center; gap:7px; margin-bottom:18px; }.write-actions details { position:relative; }.write-actions summary { display:flex; align-items:center; gap:5px; cursor:pointer; padding:6px; list-style:none; color:var(--muted); font-size:11px; }.write-actions summary::-webkit-details-marker { display:none; }.write-actions summary :global(svg) { width:10px; height:10px; }.action-menu { position:absolute; z-index:10; left:0; top:calc(100% + 6px); display:flex; flex-direction:column; gap:5px; width:210px; max-width:calc(100cqw - 48px); border:1px solid var(--border); border-radius:var(--radius); padding:8px; background:var(--panel-raised); }.action-menu .btn { text-align:left; }
  .header-skeleton { display:grid; gap:16px; flex:1 1 350px; }.body-skeleton { display:grid; gap:16px; padding-block:12px 36px; }.discussion-skeleton { display:grid; gap:22px; }.discussion-skeleton > div { display:grid; gap:12px; }.sr-only { position:absolute; width:1px; height:1px; overflow:hidden; clip-path:inset(50%); white-space:nowrap; }
  @container issue (max-width:700px) { .detail-header { padding:18px; gap:10px; }h1 { font-size:19px; }.header-actions { margin-left:0; }.issue-layout { grid-template-columns:1fr; grid-template-rows:auto minmax(0,1fr); }.issue-rail { grid-row:1; display:flex; flex-wrap:wrap; gap:18px; border-left:0; border-bottom:1px solid var(--border); max-height:160px; padding:14px 18px; }.rail-field { margin:0; min-width:110px; }.issue-rail > :global(.attempts) { flex:1 1 200px; }.relations { margin:0; min-width:140px; }.reading-region { padding:18px; } }
</style>
