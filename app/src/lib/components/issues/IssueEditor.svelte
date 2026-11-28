<script lang="ts">
  import { untrack } from "svelte";
  import { store } from "$lib/store.svelte";
  import { issueDrafts, prepareIssueWrite, readIssueWrite } from "$lib/api";
  import { approvalSubject, canDraftIssue, editableIssueBody, issueActionTitle, issueProposal, sortedIssueValues } from "$lib/forge-issue-writes";
  import { issueHandleKey, type IssueReadSelection } from "$lib/forge-issues";
  import type { ForgeIssue, ForgeIssueDraft, ForgeIssueDraftRebase, ForgeIssueFilterOption, ForgeIssueMutation, ForgeIssueWriteSnapshot, ForgeResourceHandle } from "@melonsmasher/noli-contracts";
  import { styledSelect } from "$lib/styled-select";

  let { selection, target, initial, base, saved = null, offline, children = [], metadata, onclose, onsaved, onprepared }: {
    selection: IssueReadSelection; target: ForgeResourceHandle; initial: ForgeIssueMutation; base: ForgeIssueWriteSnapshot | null;
    saved?: ForgeIssueDraft | null; offline: boolean; children?: ForgeIssue[];
    metadata: { labels: ForgeIssueFilterOption[]; milestones: ForgeIssueFilterOption[]; assignees: ForgeIssueFilterOption[] };
    onclose: () => void; onsaved: () => void; onprepared?: (operationId: string) => void;
  } = $props();
  let title = $derived("title" in initial ? initial.title ?? "" : "");
  let body = $derived("body" in initial ? editableIssueBody(initial.body ?? "") : "");
  let values = $derived(initial.action === "add_labels" ? initial.labels.join(", ") : initial.action === "assignees" ? initial.users.join(", ") : "");
  let label = $derived(initial.action === "remove_label" ? initial.label : "");
  let milestone = $derived(initial.action === "milestone" ? initial.milestone ?? "" : "");
  let child = $state("");
  let draft = $derived<ForgeIssueDraft | null>(saved);
  let preview = $state<ForgeIssueDraftRebase | null>(null);
  let reviewed = $state.raw<{ mutation: ForgeIssueMutation; current: ForgeIssueWriteSnapshot | null; key: string; source: typeof source } | null>(null);
  let busy = $state(false);
  let error = $state("");
  let status = $state("");
  let requested = $state(false);
  let alive = true;
  $effect(() => () => { alive = false; });
  const inputKey = $derived(JSON.stringify([title, body, values, label, milestone, child]));
  const server = $derived(store.servers[selection.machineId]);
  const publication = $derived(server?.info?.forges);
  const accounts = $derived(publication?.flatMap(connection => connection.accounts));
  const threadOwner = $derived(selection.owner.type === "thread" ? store.open : null);
  const sourceKey = $derived(JSON.stringify([selection, target, offline, server?.generation, server?.info?.server_id, publication, store.isConnected(selection.machineId),
    selection.owner.type === "thread" ? [store.open?.key, store.openSummary?.binding_id, store.openReadOnly, store.viewingSuperseded, store.closing, store.workspaceGit?.target, store.workspaceGit?.head] : null]));
  const source = $derived({ key: sourceKey, server, publication, accounts, threadOwner });
  const ownerAvailable = $derived(selection.owner.type !== "thread" || store.open?.machineId === selection.machineId && store.open.id === selection.owner.thread_id && !store.openReadOnly && !store.viewingSuperseded && !store.closing);
  const authorityReady = $derived(ownerAvailable && store.isConnected(selection.machineId) && publication?.some(connection => connection.origin.id === target.origin && connection.accounts.some(account => account.id === target.account && account.authorization_generation === selection.authorizationGeneration && account.state === "ready")));
  const ready = $derived(authorityReady && !offline && !requested && (initial.action === "comment" || reviewed?.key === inputKey && reviewed.source === source));
  const heading = $derived(issueActionTitle(initial));
  $effect.pre(() => {
    void source;
    untrack(() => { reviewed = null; preview = null; busy = false; error = ""; status = ""; });
  });

  function assigneeValue(value: ForgeIssueFilterOption): string { return target.repository.provider === "github" ? value.name : value.id; }
  function toggleAssignee(value: string, selected: boolean) {
    const users = sortedIssueValues(values.split(","));
    values = (selected ? sortedIssueValues([...users, value]) : users.filter(user => user !== value)).join(", ");
  }
  function mutation(): ForgeIssueMutation {
    switch (initial.action) {
      case "create": return { action: "create", title: title.trim(), body };
      case "edit": return { action: "edit", title: title.trim(), body };
      case "comment": return { action: "comment", body };
      case "edit_own_comment": return { ...initial, body };
      case "add_labels": return { action: "add_labels", labels: sortedIssueValues(values.split(",")) };
      case "remove_label": return { action: "remove_label", label };
      case "assignees": return { action: "assignees", users: sortedIssueValues(values.split(",")) };
      case "milestone": return { action: "milestone", milestone: milestone || null };
      case "state": case "delete_own_comment": case "lock": case "subscription": case "close": case "github": case "gitlab": case "lifecycle": case "upload_attachment": case "delete_own_attachment": return initial;
      case "add_sub_issue": {
        const selected = children.find(issue => JSON.stringify(issue.handle.resource) === child);
        if (!selected) throw new Error("Choose a child issue from this repository.");
        return { action: "add_sub_issue", child: selected.handle };
      }
    }
  }
  async function save(): Promise<ForgeIssueDraft | null> {
    const captured = source;
    const payload = mutation();
    if (!canDraftIssue(payload)) throw new Error("This operation cannot be saved as an offline draft.");
    const response = await issueDrafts(selection.machineId, selection.owner, { op: "save", id: draft?.id ?? crypto.randomUUID(), expected_revision: draft?.revision ?? null, content: { target, mutation: payload, base } });
    if (!alive || captured !== source) return null;
    if (response.op !== "saved") throw new Error("The server did not save the draft.");
    draft = response.data; onsaved();
    return response.data;
  }
  async function saveLocally() {
    const captured = source;
    busy = true; error = "";
    try { if (await save()) status = "Saved on this machine."; }
    catch (reason) { if (alive && captured === source) error = reason instanceof Error ? reason.message : String(reason); }
    finally { if (alive && captured === source) busy = false; }
  }
  async function captureReview() {
    const key = inputKey, captured = source;
    let payload = mutation();
    let current: ForgeIssueWriteSnapshot | null = null;
    if (draft) {
      const latest = await save();
      if (!latest || !alive || captured !== source || inputKey !== key) return null;
      const response = await issueDrafts(selection.machineId, selection.owner, { op: "rebase", id: latest.id, expected_revision: latest.revision });
      if (!alive || captured !== source || inputKey !== key) return null;
      if (response.op !== "rebased") throw new Error("The server did not return a draft comparison.");
      preview = response.data; current = response.data.current ?? null; payload = response.data.mutation;
    } else if (payload.action !== "create") {
      const response = await readIssueWrite(selection.machineId, selection.owner, target, payload.action === "edit_own_comment");
      if (!alive || captured !== source || inputKey !== key) return null;
      if (response.context.account !== target.account || response.context.authorization_generation !== selection.authorizationGeneration || JSON.stringify(response.context.repository.id) !== JSON.stringify(target.repository) || response.context.repository.origin !== target.origin) throw new Error("The acting account changed. Reopen the issue.");
      current = response.snapshot;
      if (payload.action === "edit_own_comment") {
        const id = "id" in payload.comment.resource ? payload.comment.resource.id : null;
        const observed = response.comments?.find(comment => "id" in comment.handle.resource && comment.handle.resource.id === id);
        if (!observed) throw new Error("The comment is no longer visible. Reload the discussion.");
        if (observed.body !== payload.expected_body) status = "The comment changed upstream. Compare its current text below before requesting approval.";
        payload = { ...payload, expected_body: observed.body, expected_updated_at: observed.updated_at };
      }
    }
    if (!alive || captured !== source || inputKey !== key) return null;
    reviewed = { mutation: payload, current, key, source: captured };
    return reviewed;
  }
  async function review() {
    if (offline || !authorityReady || busy || requested) return;
    const captured = source;
    busy = true; error = ""; status = ""; reviewed = null; preview = null;
    try { await captureReview(); }
    catch (reason) { if (alive && captured === source) error = reason instanceof Error ? reason.message : String(reason); }
    finally { if (alive && captured === source) busy = false; }
  }
  async function requestApproval() {
    if (!ready || busy) return;
    const captured = source;
    busy = true; error = "";
    try {
      const proposal = initial.action === "comment" ? await captureReview() : reviewed;
      if (!alive || captured !== source || !proposal || proposal.source !== captured || proposal.key !== inputKey) return;
      requested = true;
      const response = await prepareIssueWrite(selection.machineId, approvalSubject(selection.owner), issueProposal(target, proposal.mutation, proposal.current));
      if (!alive || captured !== source) return;
      if (response.op !== "approval") throw new Error("Open approval history to check whether this request was saved.");
      const operation = response.data.operation;
      if (operation.identity.context.account !== target.account || operation.identity.context.authorization_generation !== selection.authorizationGeneration || issueHandleKey(operation.identity.target) !== issueHandleKey(target) || operation.identity.target.web_url !== target.web_url) throw new Error("The acting account changed. Check approval history.");
      status = "Waiting for approval.";
      onprepared?.(operation.identity.operation_id);
    } catch (reason) { if (alive && captured === source) error = `${reason instanceof Error ? reason.message : String(reason)}${requested ? " Check approval history before requesting this operation again." : ""}`; }
    finally { if (alive && captured === source) busy = false; }
  }
</script>

<section class="issue-editor" aria-label={heading} aria-busy={busy}>
  <header><h2>{heading}</h2><button class="btn sm" disabled={busy} onclick={onclose}>Back to issue</button></header>
  {#if offline}<p class="muted">Offline draft. Save locally, then reconnect to request approval.</p>{/if}
  <form onsubmit={event => { event.preventDefault(); void (initial.action === "comment" ? requestApproval() : review()); }}>
    <fieldset disabled={busy || requested}>
      {#if initial.action === "create" || initial.action === "edit"}<label>Title<input class="input" bind:value={title} maxlength="1024" required /></label>{/if}
      {#if "body" in initial}<label>{initial.action === "comment" || initial.action === "edit_own_comment" ? "Comment" : "Description"}<textarea class="input" rows="10" bind:value={body} maxlength="131072"></textarea></label>{/if}
      {#if initial.action === "add_labels"}<label>Labels to add<input class="input" bind:value={values} list="issue-label-values" placeholder="bug, triage" /></label><datalist id="issue-label-values">{#each metadata.labels as value}<option value={value.name}></option>{/each}</datalist><p class="muted">Unrelated labels are kept, including labels added upstream while you edit.</p>{/if}
      {#if initial.action === "remove_label"}<label>Label to remove<select use:styledSelect bind:value={label}><option value="" disabled>Choose label</option>{#each base?.labels ?? [] as value}<option value={value}>{value}</option>{/each}</select></label>{/if}
      {#if initial.action === "assignees"}
        <fieldset><legend>Assignees</legend>{#each metadata.assignees as value}<label class="assignee"><input type="checkbox" checked={sortedIssueValues(values.split(",")).includes(assigneeValue(value))} onchange={event => toggleAssignee(assigneeValue(value), event.currentTarget.checked)} />{value.name}</label>{/each}</fieldset>
        {#if !metadata.assignees.length}<p class="muted">No assignee choices loaded. Use advanced identities to set assignees.</p>{/if}
        <details><summary>Advanced identities</summary><label>{target.repository.provider === "github" ? "Assignee logins" : "Assignee IDs"}<input class="input" bind:value={values} /></label><p class="muted">Comma-separated. Leave empty to clear assignees. Identities outside the loaded choices remain unchanged.</p></details>
      {/if}
      {#if initial.action === "milestone"}<label>Milestone<select use:styledSelect bind:value={milestone}><option value="">No milestone</option>{#if milestone && !metadata.milestones.some(value => value.id === milestone)}<option value={milestone}>Milestone {milestone}</option>{/if}{#each metadata.milestones as value}<option value={value.id}>{value.name}</option>{/each}</select></label>{/if}
      {#if initial.action === "add_sub_issue"}<label>Child issue<select use:styledSelect bind:value={child}><option value="" disabled>Choose issue</option>{#each children.filter(issue => JSON.stringify(issue.handle.resource) !== JSON.stringify(target.resource)) as issue}<option value={JSON.stringify(issue.handle.resource)}>{issue.title}</option>{/each}</select></label><p class="muted">Choose from the current issue search. Existing children are kept.</p>{/if}
    </fieldset>
    {#if preview}<div class="comparison"><h3>Draft rebase</h3><p>{preview.changed_upstream.length ? `Changed upstream: ${preview.changed_upstream.join(", ")}.` : "No draft fields changed upstream."}</p>{#if preview.conflicting_fields.length}<p role="status">Review your replacement for: {preview.conflicting_fields.join(", ")}.</p>{/if}</div>{/if}
    {#if reviewed && reviewed.key === inputKey && reviewed.source === source && initial.action !== "comment"}<div class="comparison"><h3>Current upstream</h3>
      {#if reviewed.mutation.action === "edit_own_comment"}<pre>{reviewed.mutation.expected_body}</pre>
      {:else if reviewed.current}
        {#if initial.action === "edit"}<p>{reviewed.current.title}</p><pre>{reviewed.current.body}</pre>{/if}
        {#if initial.action === "add_labels" || initial.action === "remove_label"}<p>{reviewed.current.labels.join(", ") || "No labels"}</p>{/if}
        {#if initial.action === "assignees"}<p>{reviewed.current.assignees.join(", ") || "Unassigned"}</p>{/if}
        {#if initial.action === "milestone"}<p>{metadata.milestones.find(value => value.id === reviewed?.current?.milestone)?.name ?? reviewed.current.milestone ?? "No milestone"}</p>{/if}
        {#if initial.action === "state"}<p>{reviewed.current.closed ? "Closed" : "Open"}</p>{/if}
        {#if initial.action === "add_sub_issue"}<p>{reviewed.current.title}</p>{/if}
      {:else}<p>A new issue will be created in the selected repository.</p>{/if}
    </div>{/if}
    {#if error}<p class="error" role="alert">{error}</p>{/if}
    {#if status}<p class="status" role="status">{status}</p>{/if}
    <footer>
      {#if canDraftIssue(initial)}<button class="btn sm" type="button" disabled={busy || requested} onclick={() => void saveLocally()}>Save local draft</button>{/if}
      {#if initial.action !== "comment"}<button class="btn sm" type="submit" disabled={busy || offline || !authorityReady || requested}>Review changes</button>{/if}
      <button class="btn sm" type={initial.action === "comment" ? "submit" : "button"} disabled={busy || !ready} onclick={initial.action === "comment" ? undefined : () => void requestApproval()}>Request approval</button>
    </footer>
  </form>
</section>

<style>
  .issue-editor { max-width:900px; margin:0 auto; padding:22px 28px; font-size:13px; }
  header,footer { display:flex; align-items:center; flex-wrap:wrap; gap:8px; } header { justify-content:space-between; } h2 { font-size:18px; margin:0; } h3 { font-size:13px; margin:0 0 8px; }
  fieldset { border:0; margin:0; padding:0; min-width:0; } label { display:grid; gap:6px; margin:14px 0; } input,textarea,select { width:100%; min-width:0; box-sizing:border-box; } textarea { resize:vertical; line-height:1.5; }
  .assignee { display:flex; align-items:center; gap:8px; margin:8px 0; } .assignee input { width:auto; } summary { cursor:pointer; }
  .muted { color:var(--muted); font-size:12px; } .comparison { border-top:1px solid var(--border); padding:14px 0; overflow-wrap:anywhere; } pre { white-space:pre-wrap; font:inherit; max-height:240px; overflow:auto; }
  .error { color:var(--bad); } .status { overflow-wrap:anywhere; } footer { margin-top:16px; } button:focus-visible,input:focus-visible,textarea:focus-visible,select:focus-visible { outline:2px solid var(--accent); outline-offset:2px; }
  @media(max-width:760px) { .issue-editor { padding:18px; } }
</style>
