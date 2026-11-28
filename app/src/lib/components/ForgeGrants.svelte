<script lang="ts">
  import { clientCall } from "$lib/api";
  import { untrack } from "svelte";
  import { store } from "$lib/store.svelte";
  import type { ForgeApprovalView, ForgeApprovalsRequest, ForgeWriteClass, ForgeWriteGrantRecord } from "@melonsmasher/noli-contracts";
  import { approvalSubjectKey, approvalText, approvalUnavailable, grantStatus, repositoryIdentifier, type ApprovalContext, resourceIdentifier, resourceLabel } from "@melonsmasher/noli-presentation/forge";

  let { view, context, disabled = false }: { view: ForgeApprovalView; context?: ApprovalContext; disabled?: boolean } = $props();
  let expanded = $state(false);
  let grants = $state<ForgeWriteGrantRecord[]>([]);
  let after = $state<string | null>(null);
  let loading = $state(false);
  let action = $state<string | null>(null);
  let error = $state("");
  let notice = $state("");
  let count = $state(3);
  let minutes = $state(15);
  let now = $state(Date.now());
  let generation = 0;
  let reloadNeeded = false;
  const location = $derived<ApprovalContext | null>(context ?? (store.open ? { machineId: store.open.machineId, subject: { kind: "thread", thread_id: store.open.id }, available: !store.open.view && store.open.snapshot.thread.state !== "archived" } : null));
  const subject = $derived(view.approval.binding.owner.subject);
  const sameSubject = $derived(!!location && approvalSubjectKey(location.subject) === approvalSubjectKey(subject));
  const locationKey = $derived(location ? JSON.stringify([location.machineId, approvalSubjectKey(location.subject)]) : null);
  const server = $derived(location ? store.servers[location.machineId] : undefined);
  const publication = $derived(server?.info?.forges);
  const accounts = $derived(publication?.flatMap(connection => connection.accounts));
  const threadOwner = $derived(subject.kind === "thread" ? store.open : null);
  const connectionGeneration = $derived(server?.generation);
  const online = $derived(!!location && store.isConnected(location.machineId));
  const writable = $derived(sameSubject && online && !!location?.available);
  const blocked = $derived(disabled || !writable || action !== null || loading);
  const eligible = $derived(view.grant_class != null && !approvalUnavailable(view, now));
  const requestKey = $derived(JSON.stringify([locationKey, view.approval.binding.operation_id, view.approval.binding.digest, connectionGeneration, server?.info?.server_id, publication, online, location?.available, sameSubject]));
  const authority = $derived({ key: requestKey, server, publication, accounts, location, threadOwner });
  const grantRevision = $derived(location ? store.servers[location.machineId]?.info?.forge_approval_revision : undefined);
  const operationRevision = $derived(`${view.approval.state}:${view.operation.revision}`);
  const classLabels: Record<ForgeWriteClass, string> = {
    comment: "Comments", labels: "Label changes", assignees: "Assignee changes", fields: "Field changes", create_issue: "Issue creation", create_review: "Review creation",
    review: "Review updates", merge: "Merges", close: "Closing", release: "Release changes", tag: "Tag changes", ci: "CI actions", manual_job: "Manual jobs",
    deployment_approval: "Deployment approvals", delete: "Deletion", ci_trigger: "CI triggers", ci_cancel: "CI cancellation", ci_retry: "CI retries", variables: "Variables and secrets",
    repository_admin: "Repository administration",
  };
  function originName(origin: string, revision: number) {
    return location && sameSubject ? store.servers[location.machineId]?.info?.forges.find(connection => connection.origin.id === origin && connection.origin.revision === revision)?.origin.web_base ?? "Origin unavailable" : "Origin unavailable";
  }

  async function request(request: ForgeApprovalsRequest) {
    const current = location;
    if (!current || !sameSubject || !online) throw new Error("Connect to this approval's machine to manage grants.");
    const captured = authority;
    const response = await clientCall(current.machineId, { command: "forge.approvals", subject, request });
    if (captured !== authority || !online) throw new Error("The connection changed. Refresh grants before continuing.");
    return response.result;
  }

  async function load(append = false) {
    if (!online || !sameSubject) return;
    if (loading) { reloadNeeded = true; return; }
    const epoch = generation, captured = authority;
    loading = true;
    error = "";
    try {
      const result = await request({ op: "list_grants", after: append ? after : null });
      if (epoch !== generation || captured !== authority) return;
      if (result.op !== "grants") throw new Error("The server did not return the grant list.");
      const page = result.data;
      grants = append ? [...grants, ...page.grants.filter(record => !grants.some(existing => existing.grant.grant_id === record.grant.grant_id))] : page.grants;
      after = page.next ?? null;
    } catch (cause) {
      if (epoch === generation && captured === authority) error = cause instanceof Error ? cause.message : "Could not load grants.";
    } finally {
      if (epoch === generation && captured === authority) {
        loading = false;
        if (reloadNeeded) { reloadNeeded = false; void load(); }
      }
    }
  }

  $effect.pre(() => {
    void authority;
    untrack(() => {
      generation++; grants = []; after = null; action = null; loading = false;
      reloadNeeded = false; error = ""; notice = ""; expanded = false;
    });
    return () => { generation++; };
  });
  $effect(() => {
    if (expanded && online) {
      void operationRevision;
      void grantRevision;
      untrack(() => { void load(); });
    }
  });
  $effect(() => {
    if (!expanded) return;
    const expiries = [view.approval.binding.expires_ms, ...grants.filter(record => !record.revoked).map(record => record.grant.expires_ms)];
    let timer: ReturnType<typeof setTimeout>;
    function update() {
      const current = Date.now();
      now = current;
      const next = Math.min(...expiries.filter(expiry => expiry > current));
      if (Number.isFinite(next)) timer = setTimeout(update, Math.min(next - current + 1, 2_147_483_647));
    }
    update();
    return () => clearTimeout(timer);
  });

  async function mutate(id: string, mutation: ForgeApprovalsRequest, message: string) {
    if (blocked) return;
    const epoch = generation, captured = authority;
    action = id;
    error = "";
    notice = "";
    try {
      const result = await request(mutation);
      if (epoch !== generation || captured !== authority) return;
      const confirmed = mutation.op === "issue_grant"
        ? result.op === "grant" && result.data.grant.source_operation_id === mutation.request.operation_id && result.data.grant.source_digest === mutation.request.digest
        : mutation.op === "revoke"
          ? result.op === "decision" && result.data.binding.operation_id === mutation.operation_id && result.data.state === "revoked"
          : mutation.op === "revoke_grant" && result.op === "revoked";
      if (!confirmed) throw new Error("The server did not confirm this grant change.");
      notice = message;
      await load();
    } catch (cause) {
      if (epoch === generation && captured === authority) error = cause instanceof Error ? cause.message : "The grant change was not confirmed. Refresh before trying again.";
    } finally { if (epoch === generation && captured === authority) action = null; }
  }

  function issue() {
    const now = Date.now();
    if (!eligible || approvalUnavailable(view, now)) { error = "This approval is no longer eligible for a grant. Refresh the request."; return; }
    if (!Number.isInteger(count) || count < 1 || count > 100 || !Number.isInteger(minutes) || minutes < 1 || minutes > 1440) { error = "Choose 1 to 100 operations and an expiry from 1 to 1440 minutes."; return; }
    const { operation_id, digest } = view.approval.binding;
    void mutate("issue", { op: "issue_grant", request: { operation_id, digest, max_operations: count, expires_ms: now + minutes * 60_000 } }, "Bounded grant created. Its count and expiry cannot be extended.");
  }
</script>

<details class="grants" ontoggle={(event) => { expanded = event.currentTarget.open; }} open={expanded}>
  <summary>Grants and revocation</summary>
  {#if expanded}
    {#if !online}<p>Connect to this machine to load current grants.</p>{/if}
    {#if view.approval.state === "approved"}
      <button class="btn sm" type="button" disabled={blocked} onclick={() => mutate("approval", { op: "revoke", operation_id: view.approval.binding.operation_id }, "Approval revoked. Operations already sent are not undone.")}>{action === "approval" ? "Revoking…" : "Revoke approval"}</button>
    {/if}
    {#if eligible}
      <p>Allow <strong>{view.grant_class ? classLabels[view.grant_class] : "this change"}</strong> on {resourceLabel(view.operation.identity.target)} {approvalText(resourceIdentifier(view.operation.identity.target))}, as <bdi>{approvalText(view.operation.identity.actor.login)}</bdi> on <bdi>{approvalText(originName(view.operation.identity.actor.origin, view.operation.identity.context.origin_revision))}</bdi>. Only this resource and operation class are included.</p>
      <p class="secondary">{repositoryIdentifier(view.operation.identity.context.repository.id)}. {subject.kind === "thread" ? "Thread actions only." : "Repository actions only."}</p>
      <details><summary>Scope details</summary><p>Account {view.operation.identity.actor.account}. User {approvalText(view.operation.identity.actor.user_id)}.</p><p>Origin {view.operation.identity.actor.origin}</p>{#if subject.kind === "thread"}<p>Thread {subject.thread_id}</p>{/if}</details>
      <div class="grant-form">
        <label>Operations<input type="number" min="1" max="100" step="1" bind:value={count} disabled={blocked} /></label>
        <label>Expires in minutes<input type="number" min="1" max="1440" step="1" bind:value={minutes} disabled={blocked} /></label>
        <button class="btn sm" type="button" disabled={blocked} onclick={issue}>{action === "issue" ? "Creating…" : "Create bounded grant"}</button>
      </div>
    {/if}
    {#if error}<p class="error" role="alert">{error}</p>{/if}
    {#if notice}<p role="status">{notice}</p>{/if}
    <div class="list-actions"><button class="btn sm" type="button" disabled={!online || loading || action !== null} onclick={() => load()}>Refresh grants</button>{#if loading}<span role="status">Loading grants…</span>{/if}</div>
    {#if !loading && !error && online && grants.length === 0}<p>No grants for this scope.</p>{/if}
    <ul class="grant-list" aria-label="Bounded grants">
      {#each grants as record (record.grant.grant_id)}
        {@const grant = record.grant}
        <li data-grant-id={grant.grant_id}>
          <div class="grant-heading"><span>{classLabels[grant.class]}</span><span>{grantStatus(record, now)}</span></div>
          <p><bdi>{approvalText(grant.actor.login)}</bdi> on <bdi>{approvalText(originName(grant.actor.origin, grant.context.origin_revision))}</bdi></p>
          {#each grant.resources as resource}<p>{resourceLabel(resource)} {approvalText(resourceIdentifier(resource))}<span class="secondary">{repositoryIdentifier(resource.repository)}</span></p>{/each}
          <p class="secondary">{grant.owner.subject.kind === "thread" ? "Thread actions only" : "Repository actions only"}</p>
          <details><summary>Grant details</summary><p>Account {grant.actor.account}. User {approvalText(grant.actor.user_id)}.</p><p>Origin {grant.actor.origin}</p><p>Grant {grant.grant_id}</p>{#if grant.owner.subject.kind === "thread"}<p>Thread {grant.owner.subject.thread_id}</p>{/if}</details>
          <p>{Math.max(0, grant.max_operations - record.consumed)} of {grant.max_operations} operations remaining. Expires {new Date(grant.expires_ms).toLocaleString()}.</p>
          {#if !record.revoked}<button class="btn sm" type="button" disabled={blocked} aria-label={`Revoke ${classLabels[grant.class].toLowerCase()} grant for ${approvalText(grant.actor.login)}`} onclick={() => mutate(grant.grant_id, { op: "revoke_grant", grant_id: grant.grant_id }, "Grant revoked. Queued operations can no longer use it; operations already sent are not undone.")}>{action === grant.grant_id ? "Revoking…" : "Revoke grant"}</button>{/if}
        </li>
      {/each}
    </ul>
    {#if after}<button class="btn sm" type="button" disabled={loading || !online || action !== null} onclick={() => load(true)}>Load more grants</button>{/if}
  {/if}
</details>

<style>
  .grants { margin: 10px 4px 0; font-size: var(--fs-xs); min-width: 0; }
  summary { color: var(--muted); cursor: pointer; width: fit-content; }
  p { margin: 8px 0; overflow-wrap: anywhere; unicode-bidi: plaintext; }
  .grant-form { display: flex; align-items: end; flex-wrap: wrap; gap: 8px; }
  label { display: flex; flex-direction: column; gap: 4px; color: var(--muted); }
  input { max-width: 10em; min-width: 0; padding: 5px 8px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--panel); color: var(--text); }
  .list-actions { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; margin: 8px 0; color: var(--muted); }
  .grant-list { list-style: none; padding: 0; margin: 0; }
  .grant-list li { padding: 10px 0; border-top: 1px solid var(--border); }
  .grant-heading { display: flex; flex-wrap: wrap; justify-content: space-between; gap: 5px; overflow-wrap: anywhere; }
  .secondary { display: block; color: var(--muted); }
  .error { color: var(--bad); }
  button:focus-visible, summary:focus-visible, input:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
</style>
