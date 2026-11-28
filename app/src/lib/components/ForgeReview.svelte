<script lang="ts">
  import { untrack } from "svelte";
  import { clientCall, readForgeIssues } from "$lib/api";
  import { store } from "$lib/store.svelte";
  import { reviewBody, reviewerIdentities, reviewProposal } from "$lib/forge-reviews";
  import type { ForgeIssueFilterOption, ForgeResourceHandle, ForgeReviewAction, ForgeReviewData, ForgeReviewDetail, ForgeReviewRead, ForgeWriteProposal } from "@melonsmasher/noli-contracts";
  import MergePreview from "./MergePreview.svelte";

  let { handle, machineId, threadId, offline, onprepare, onprepared }: {
    handle: ForgeResourceHandle; machineId: string; threadId: string; offline: boolean;
    onprepare: (proposal: ForgeWriteProposal) => Promise<void>; onprepared: () => void;
  } = $props();
  let detail = $state<ForgeReviewDetail | null>(null);
  let files = $state<Extract<ForgeReviewData, { kind: "files" }>["data"] | null>(null);
  let threads = $state<Extract<ForgeReviewData, { kind: "threads" }>["data"] | null>(null);
  let busy = $state(false);
  let error = $state("");
  let stale = $state(false);
  let fetched = $state("");
  let editing = $state(false);
  let title = $state("");
  let body = $state("");
  let base = $state("");
  let closeIssue = $state(false);
  let issue = $state("");
  let reviewers = $state("");
  let people = $state<ForgeIssueFilterOption[]>([]);
  let peoplePage = $state<number | null>(1);
  let peopleError = $state("");
  let peopleBusy = $state(false);
  let feedback = $state("");
  let replies = $state<Record<string, string>>({});
  let tab = $state<"files" | "threads">("files");
  let generation = 0;
  let peopleGeneration = 0;
  const github = $derived(handle.repository.provider === "github");
  const connected = $derived(store.isConnected(machineId));
  const server = $derived(store.servers[machineId]);
  const publication = $derived(server?.info?.forges);
  const accounts = $derived(publication?.flatMap(connection => connection.accounts));
  const threadOwner = $derived(store.open);
  const owner = $derived(store.open?.machineId === machineId && store.open?.id === threadId);
  const authorityStamp = $derived(JSON.stringify([handle, machineId, threadId, offline, connected,
    server?.generation, server?.info?.server_id, publication, store.workspaceGit?.target,
    store.openSummary?.binding_id, store.openReadOnly, store.viewingSuperseded]));
  const scope = $derived({ server, publication, accounts, threadOwner, stamp: authorityStamp });
  let acquired = $state.raw<typeof scope | null>(null);
  const current = () => acquired === scope && owner && connected;
  const canWrite = $derived(!!detail && acquired === scope && !busy && !stale && !offline && connected && owner && !store.openReadOnly && !store.viewingSuperseded);
  const reviewerChoices = $derived([...new Map([
    ...(detail?.reviewers ?? []).map(user => ({ id: user.id, name: user.login })), ...people,
  ].map(user => [user.id, user])).values()]);

  $effect.pre(() => {
    const captured = scope;
    const owns = owner;
    untrack(() => {
      generation++; detail = null; files = null; threads = null; stale = false; fetched = ""; error = ""; busy = false;
      peopleGeneration++;
      editing = false; title = ""; body = ""; base = ""; closeIssue = false; issue = ""; reviewers = ""; replies = {}; feedback = "";
      people = []; peoplePage = 1; peopleError = ""; peopleBusy = false;
      acquired = captured;
      if (owns) void refresh();
    });
    return () => { generation++; peopleGeneration++; };
  });
  async function request(read: ForgeReviewRead) {
    const { result } = await clientCall(machineId, { command: "forge.reviews", owner: { type: "thread", thread_id: threadId }, request: { read, offline } });
    if (result.context.account !== handle.account || result.context.repository.origin !== handle.origin || JSON.stringify(result.context.repository.id) !== JSON.stringify(handle.repository)) {
      throw new Error("The review account or repository changed. Reopen the review.");
    }
    return result.snapshot;
  }
  async function refresh() {
    const token = ++generation;
    const captured = scope;
    detail = null; files = null; threads = null; stale = false; error = ""; busy = false;
    if (!owner || !connected) return;
    busy = true;
    try {
      const snapshot = await request({ op: "detail", handle });
      if (token !== generation || captured !== scope || !current()) return;
      if (snapshot.data.kind !== "detail") throw new Error("The provider did not return the selected review.");
      detail = snapshot.data.data;
      stale = snapshot.freshness.state !== "fresh";
      fetched = new Date(snapshot.fetched_ms).toLocaleString();
      title = detail.title; body = detail.body; base = detail.base_ref;
      reviewers = github ? "" : detail.reviewers.map(user => user.id).sort().join(", ");
      editing = false; closeIssue = false; issue = ""; replies = {}; feedback = "";
    } catch (cause) { if (token === generation && captured === scope && current()) error = cause instanceof Error ? cause.message : "Could not read this review."; }
    finally { if (token === generation && captured === scope) busy = false; }
  }
  async function loadTab(selected: "files" | "threads", page = 1, cursor: string | null = null) {
    if (!detail || busy) return;
    const token = ++generation;
    const captured = scope;
    const revision = detail.revision;
    tab = selected; busy = true; error = "";
    try {
      const snapshot = await request(selected === "files" ? { op: "files", handle, revision, page } : { op: "threads", handle, page, cursor });
      if (token !== generation || captured !== scope || !current()) return;
      stale ||= snapshot.freshness.state !== "fresh";
      if (snapshot.data.kind === "files" && selected === "files") files = snapshot.data.data;
      else if (snapshot.data.kind === "threads" && selected === "threads") threads = snapshot.data.data;
      else throw new Error("The provider returned a different review page.");
    } catch (cause) {
      if (token === generation && captured === scope && current()) { stale = true; error = cause instanceof Error ? cause.message : "Could not read this revision. Refresh the review."; }
    } finally { if (token === generation && captured === scope) busy = false; }
  }
  async function propose(action: ForgeReviewAction) {
    if (!canWrite || !detail) return;
    const token = ++generation;
    const captured = scope;
    busy = true; error = "";
    try { await onprepare(reviewProposal(detail, action)); }
    catch (cause) { if (token === generation && captured === scope && current()) { stale = true; error = cause instanceof Error ? cause.message : "Could not request approval. Refresh before trying again."; } }
    finally { if (token === generation && captured === scope) busy = false; }
  }
  function save() {
    if (!detail) return;
    try {
      const nextBody = reviewBody(body, closeIssue, issue);
      void propose({ action: "update", title: title === detail.title ? null : title, body: nextBody === detail.body ? null : nextBody, base_ref: base === detail.base_ref ? null : base });
    } catch (cause) { error = cause instanceof Error ? cause.message : "Check the review fields."; }
  }
  function requestReviewers() {
    try { void propose({ action: "set_reviewers", users: reviewerIdentities(reviewers, github) }); }
    catch (cause) { error = cause instanceof Error ? cause.message : "Check the reviewer identities."; }
  }
  function personIdentity(person: ForgeIssueFilterOption) { return github ? person.name : person.id; }
  function selectReviewer(person: ForgeIssueFilterOption, selected: boolean) {
    const identity = personIdentity(person), users = reviewers.split(/[\s,]+/).filter(Boolean);
    reviewers = [...new Set(selected ? [...users, identity] : users.filter(user => user !== identity))].sort().join(", ");
  }
  async function loadPeople() {
    if (!canWrite || peopleBusy || !peoplePage) return;
    const captured = scope, page = peoplePage, token = peopleGeneration;
    peopleBusy = true; peopleError = "";
    try {
      const result = await readForgeIssues(machineId, { type: "thread", thread_id: threadId }, { read: { action: "metadata", kind: "assignees", page }, offline: false });
      if (token !== peopleGeneration || captured !== scope || !current()) return;
      if (result.context.account !== handle.account || result.context.repository.origin !== handle.origin || JSON.stringify(result.context.repository.id) !== JSON.stringify(handle.repository)) throw new Error("The acting account changed. Reopen the review.");
      if (result.snapshot.data.type !== "metadata") throw new Error("People choices are unavailable. Use advanced identities.");
      people = [...new Map([...people, ...result.snapshot.data.value.items].map(person => [person.id, person])).values()];
      peoplePage = result.snapshot.data.value.next_page ?? null;
      if (result.snapshot.data.value.truncated) peopleError = "More people may exist. Use advanced identities for someone outside these choices.";
    } catch (cause) { if (token === peopleGeneration && captured === scope) peopleError = cause instanceof Error ? cause.message : String(cause); }
    finally { if (token === peopleGeneration && captured === scope) peopleBusy = false; }
  }
</script>

<section class="review" aria-label={github ? "Pull request review" : "Merge request review"} aria-busy={busy}>
  {#if error}<p role="alert">{error}</p>{/if}
  {#if !connected}<p role="status">Reconnect the owning machine to read this review.</p>{/if}
  {#if busy}<p role="status">Loading review…</p>{/if}
  {#if detail && acquired === scope}
    <p class="muted">{detail.head_ref} into {detail.base_ref}. {!detail.open ? "Not open" : detail.draft ? "Draft" : "Ready for review"}.</p>
    <p class="muted" role="status">{stale || offline ? "Stale observation. " : ""}Fetched {fetched}. Acting as {detail.actor.login}.</p>
    <strong>{detail.title}</strong>
    <div class="actions">
      <button class="btn sm" type="button" disabled={busy} onclick={refresh}>Refresh review</button>
      {#if detail.permissions.update}
        <button class="btn sm" type="button" disabled={!canWrite} aria-expanded={editing} onclick={() => editing = !editing}>Edit review</button>
        {#if detail.open}<span class="approval-action"><span>{detail.draft ? "Mark ready" : "Convert to draft"}</span><button class="btn sm" type="button" aria-label={detail.draft ? "Request approval to mark ready" : "Request approval to convert to draft"} disabled={!canWrite} onclick={() => propose({ action: "set_draft", draft: !detail!.draft })}>Request approval</button></span>{/if}
      {/if}
    </div>
    {#if editing}
      <form onsubmit={event => { event.preventDefault(); save(); }}>
        <label>Title<input bind:value={title} maxlength="1024" required disabled={!canWrite} /></label>
        <label>Description<textarea bind:value={body} rows="6" maxlength="131072" disabled={!canWrite}></textarea></label>
        <label>Base branch<input bind:value={base} required disabled={!canWrite || !detail.open} /></label>
        <label class="check"><input type="checkbox" bind:checked={closeIssue} disabled={!canWrite} />Close an issue when merged</label>
        {#if closeIssue}<label>Issue number<input bind:value={issue} inputmode="numeric" pattern="[1-9][0-9]*" required disabled={!canWrite} /></label>{/if}
        <button class="btn sm" disabled={!canWrite || (title === detail.title && body === detail.body && base === detail.base_ref && !closeIssue)}>Request approval</button>
      </form>
    {:else if detail.body}<pre class="body">{detail.body}</pre>{/if}
    {#if detail.permissions.request_reviewers}
      <form class="reviewers" onsubmit={event => { event.preventDefault(); requestReviewers(); }}>
        <fieldset disabled={!canWrite}><legend>{github ? "Request reviewers" : "Reviewers"}</legend>{#each reviewerChoices as person (person.id)}<label class="check"><input type="checkbox" checked={reviewers.split(/[\s,]+/).includes(personIdentity(person))} onchange={event => selectReviewer(person, event.currentTarget.checked)} />{person.name}</label>{/each}</fieldset>
        {#if !github}<p class="muted">Replaces the requested reviewer set.</p>{/if}
        {#if peoplePage}<button class="btn sm" type="button" disabled={!canWrite || peopleBusy} onclick={() => void loadPeople()}>{peopleBusy ? "Loading people…" : people.length ? "More people" : "Load people"}</button>{/if}
        {#if peopleError}<p class="muted" role="status">{peopleError}</p>{/if}
        <details><summary>Advanced identities</summary><label>{github ? "Reviewer logins" : "Reviewer user IDs"}<input bind:value={reviewers} placeholder={github ? "octocat, teammate" : "42, 57"} disabled={!canWrite} /></label><p class="muted">Use exact identities for people outside the loaded choices.</p></details>
        <button class="btn sm" disabled={!canWrite || !reviewers.trim()}>Request approval</button>
      </form>
      {#if detail.reviewers.length}<p class="muted">Requested: {detail.reviewers.map(user => user.login).join(", ")}</p>{/if}
    {/if}
    <nav class="actions" aria-label="Review content">
      <button class="btn sm" type="button" aria-pressed={tab === "files"} disabled={busy} onclick={() => loadTab("files")}>Diff</button>
      <button class="btn sm" type="button" aria-pressed={tab === "threads"} disabled={busy} onclick={() => loadTab("threads")}>Threads</button>
    </nav>
    <p class="revision">Head <code>{detail.revision.head_sha}</code></p>
    {#if tab === "files" && files}
      {#each files.items as file (file.new_path)}
        <details class="file"><summary>{file.status}: {file.old_path !== file.new_path ? `${file.old_path} → ` : ""}{file.new_path}</summary>
          {#if file.unavailable}<p>This file's complete diff is unavailable from the provider.</p>{/if}
          {#if file.patch}
            <!-- svelte-ignore a11y_no_noninteractive_tabindex (This named read-only diff needs keyboard focus for scrolling.) -->
            <pre class="patch" role="region" tabindex="0" aria-label={`Diff for ${file.new_path}`}>{file.patch}</pre>
          {/if}
        </details>
      {:else}<p>No changed files in this page.</p>{/each}
      {#if files.truncated}<p role="status">The provider truncated this file list.</p>{/if}
      {#if files.next_page}<button class="btn sm" type="button" disabled={busy} onclick={() => loadTab("files", files!.next_page!)}>Next files</button>{/if}
    {:else if tab === "threads" && threads}
      {#each threads.items as thread (JSON.stringify(thread.handle.resource))}
        {@const key = JSON.stringify(thread.handle.resource)}
        <section class="thread" data-review-thread={key} aria-label={thread.path ?? "Discussion"}>
          <p class="muted">{thread.path ?? "Discussion"}{thread.line ? `:${thread.line}` : ""}{thread.outdated ? " · Earlier diff" : ""}{thread.resolved ? " · Resolved" : ""}</p>
          {#each thread.comments as comment (comment.id)}<div class="comment"><strong>{comment.author?.login ?? "Deleted account"}</strong><pre class="body">{comment.body}</pre></div>{/each}
          {#if thread.comments_truncated}<p role="status">More comments are available on the forge.</p>{/if}
          {#if thread.can_reply}<form onsubmit={event => { event.preventDefault(); void propose({ action: "reply", thread: thread.handle, body: replies[key] ?? "" }); }}>
            <label>Reply<textarea bind:value={replies[key]} rows="2" maxlength="131072" required disabled={!canWrite}></textarea></label>
            <button class="btn sm" disabled={!canWrite || !replies[key]?.trim()}>Request approval</button>
          </form>{/if}
          {#if thread.can_resolve || thread.can_unresolve}<div class="actions"><span>{thread.resolved ? "Unresolve thread" : "Resolve thread"}</span><button class="btn sm" type="button" disabled={!canWrite} onclick={() => propose({ action: "set_resolved", thread: thread.handle, resolved: !thread.resolved })}>Request approval</button></div>{/if}
        </section>
      {:else}<p>No review threads in this page.</p>{/each}
      {#if threads.truncated}<p role="status">This thread list reached its page limit.</p>{/if}
      {#if threads.next_page}<button class="btn sm" type="button" disabled={busy} onclick={() => loadTab("threads", threads!.next_page!, threads!.next_cursor)}>Next threads</button>{/if}
    {/if}
    {#if github && detail.permissions.comment}
      <label>Review feedback<textarea bind:value={feedback} rows="3" maxlength="131072" disabled={!canWrite}></textarea></label>
      <div class="actions">
        <span class="approval-action"><span>Comment</span><button class="btn sm" type="button" aria-label="Request approval to comment" disabled={!canWrite || !feedback.trim()} onclick={() => propose({ action: "github_review", event: "comment", body: feedback })}>Request approval</button></span>
        {#if detail.permissions.github_review}
          <span class="approval-action"><span>Approve review</span><button class="btn sm" type="button" aria-label="Request approval to approve review" disabled={!canWrite} onclick={() => propose({ action: "github_review", event: "approve", body: feedback })}>Request approval</button></span>
          <span class="approval-action"><span>Request changes</span><button class="btn sm" type="button" aria-label="Request approval to request changes" disabled={!canWrite || !feedback.trim()} onclick={() => propose({ action: "github_review", event: "request_changes", body: feedback })}>Request approval</button></span>
        {/if}
      </div>
    {:else if !github}
      <div class="actions">
        {#if detail.permissions.gitlab_approve === true}<span class="approval-action"><span>Approve merge request</span><button class="btn sm" type="button" aria-label="Request approval to approve merge request" disabled={!canWrite} onclick={() => propose({ action: "gitlab_approval", approve: true })}>Request approval</button></span>{/if}
        {#if detail.permissions.gitlab_unapprove === true}<span class="approval-action"><span>Remove my approval</span><button class="btn sm" type="button" aria-label="Request approval to remove my review approval" disabled={!canWrite} onclick={() => propose({ action: "gitlab_approval", approve: false })}>Request approval</button></span>{/if}
      </div>
      {#if detail.permissions.gitlab_approve === null}<p class="muted">Approval capability is not confirmed for this GitLab account and deployment.</p>{/if}
    {/if}
    <MergePreview {detail} {machineId} owner={{ type: "thread", thread_id: threadId }} disabled={!canWrite} {onprepared} />
  {/if}
</section>

<style>
  .review { display: grid; min-width: 0; gap: 10px; font-size: var(--fs-sm); }
  .review p { margin: 0; overflow-wrap: anywhere; }
  .muted { color: var(--text-2); }
  .actions { display: flex; flex-wrap: wrap; gap: 6px; }
  .approval-action { display:inline-flex; align-items:center; flex-wrap:wrap; gap:6px; }
  form, label { display: grid; gap: 6px; }
  form { gap: 10px; }
  input, textarea { min-width: 0; width: 100%; padding: 6px 8px; color: var(--text); background: var(--bg); border: 1px solid var(--border); border-radius: var(--radius-sm); }
  textarea { resize: vertical; }
  button { justify-self: start; }
  .check { display: flex; align-items: center; }
  fieldset { border:0; margin:0; padding:0; min-width:0; } legend { margin-bottom:6px; }
  .check input { width: auto; }
  .body { font: inherit; white-space: pre-wrap; overflow-wrap: anywhere; margin: 0; }
  .patch { overflow: auto; max-height: 50vh; font: var(--fs-sm)/1.5 var(--mono); tab-size: 4; }
  .revision { overflow-wrap: anywhere; }
  .thread, .file { min-width: 0; border-top: 1px solid var(--border); padding-top: 10px; }
  .thread { display: grid; gap: 10px; }
  .comment { padding-left: 10px; border-left: 2px solid var(--border); }
  summary { cursor: pointer; overflow-wrap: anywhere; }
  :focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  @media (max-width: 480px) { .actions button { flex: 1 1 auto; } }
</style>
