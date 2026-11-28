<script lang="ts">
  import { clientCall } from "$lib/api";
  import { store } from "$lib/store.svelte";
  import { styledSelect } from "$lib/styled-select";
  import type { ForgeApprovalView, ProgressPolicy, TaskAcceptanceProvenance, TaskAdmission, TaskAttempt, TaskProgressPolicy, TaskPublication } from "@melonsmasher/noli-contracts";

  let { machineId, threadId, attemptId }: { machineId: string; threadId: string; attemptId: TaskAttempt["association"]["attempt_id"] } = $props();
  let policy = $state<TaskProgressPolicy | null>(null);
  let progress = $state<TaskPublication | null>(null);
  let outcome = $state<TaskPublication | null>(null);
  let progressOperation = $state<ForgeApprovalView | null>(null);
  let outcomeOperation = $state<ForgeApprovalView | null>(null);
  let admission = $state<TaskAdmission | null>(null);
  let acceptance = $state<TaskAcceptanceProvenance | null>(null);
  let saveGeneration = 0;
  let readGeneration = 0;
  let alive = true;
  $effect(() => () => { alive = false; readGeneration++; saveGeneration++; });
  let loading = $state(false);
  let saving = $state(false);
  let error = $state("");
  let refresh = $state(0);
  const connected = $derived(store.isConnected(machineId));
  const server = $derived(store.servers[machineId]);
  const publication = $derived(server?.info?.forges);
  const accounts = $derived(publication?.flatMap(connection => connection.accounts));
  const identity = $derived(JSON.stringify([machineId, threadId, attemptId, server?.generation, server?.info?.server_id, publication, connected]));
  const authority = $derived({ server, publication, accounts, stamp: identity });
  const observedRevision = $derived(JSON.stringify([
    store.servers[machineId]?.threads[threadId]?.revision,
    store.servers[machineId]?.threads[threadId]?.activity,
  ]));
  const labels: Record<TaskPublication["status"], string> = {
    off: "Off", unchanged: "Unchanged", awaiting_approval: "Awaiting approval", denied: "Denied",
    pending: "Awaiting approval or receipt", published: "Published", reconciliation_required: "Needs reconciliation", conflict: "Needs review",
  };
  $effect.pre(() => {
    void authority;
    saveGeneration++; readGeneration++;
    policy = null; progress = null; outcome = null; admission = null; acceptance = null;
    progressOperation = null; outcomeOperation = null; error = ""; saving = false; loading = false;
  });
  $effect(() => {
    const owner = authority;
    observedRevision;
    refresh;
    // Activity and operation changes refresh the same identity without clearing
    // its in-flight policy save or presenting a stale response as current.
    if (!connected) { loading = false; return; }
    const generation = ++readGeneration;
    loading = true; policy = null;
    void Promise.all([
      clientCall(machineId, { command: "task.progress", thread_id: threadId, request: { type: "status", attempt_id: attemptId, kind: "progress" } }),
      clientCall(machineId, { command: "task.progress", thread_id: threadId, request: { type: "status", attempt_id: attemptId, kind: "outcome" } }),
    ]).then(([a, b]) => {
      if (!alive || generation !== readGeneration || owner !== authority || a.result.type !== "status" || b.result.type !== "status") return;
      if (a.result.policy.revision !== b.result.policy.revision || a.result.admission.revision !== b.result.admission.revision) {
        error = "Attempt changed while loading. Refresh status.";
        return;
      }
      policy = a.result.policy; progress = a.result.publication ?? null; outcome = b.result.publication ?? null;
      progressOperation = a.result.operation ?? null; outcomeOperation = b.result.operation ?? null;
      admission = a.result.admission; acceptance = b.result.acceptance ?? null;
    }).catch(cause => { if (alive && generation === readGeneration && owner === authority) error = cause instanceof Error ? cause.message : String(cause); })
      .finally(() => { if (alive && generation === readGeneration && owner === authority) loading = false; });
    return () => { readGeneration++; };
  });
  async function save(value: ProgressPolicy) {
    if (!policy || saving || !connected || admission?.state !== "active") return;
    const owner = authority;
    const expected = policy.revision;
    const generation = ++saveGeneration;
    saving = true; error = "";
    try {
      const { result } = await clientCall(machineId, { command: "task.progress", thread_id: threadId,
        request: { type: "set_policy", attempt_id: attemptId, expected_revision: expected, policy: value } });
      if (alive && owner === authority && generation === saveGeneration && result.type === "policy") { policy = result.policy; refresh += 1; }
    } catch (cause) { if (alive && owner === authority && generation === saveGeneration) { error = cause instanceof Error ? cause.message : String(cause); refresh += 1; } }
    finally { if (alive && owner === authority && generation === saveGeneration) saving = false; }
  }
  function status(publication: TaskPublication | null, view: ForgeApprovalView | null) {
    if (!publication) return "Not published";
    if (publication.status === "published") return "Published";
    if (publication.status === "conflict") {
      if (view?.approval.state === "revoked") return "Approval revoked";
      if (view?.approval.state === "cancelled") return "Approval cancelled";
      if (view?.operation.state === "failed") return "Failed, needs review";
      return "Needs review";
    }
    if (view?.operation.state === "unknown") return "Needs reconciliation";
    if (view?.operation.state === "dispatched") return "Awaiting receipt";
    if (view?.operation.state === "acknowledged") return "Awaiting confirmed comment";
    if (view?.approval.state === "approved") return "Approved, awaiting send";
    return labels[publication.status];
  }
</script>

<div class="progress-controls" aria-label="Attempt upstream updates" aria-busy={loading || saving}>
  <div class="policy-row">
    <label>Upstream updates
      <select use:styledSelect value={policy?.policy ?? ""} disabled={!connected || !policy || admission?.state !== "active" || loading || saving}
        onchange={event => void save(event.currentTarget.value as ProgressPolicy)}>
        <option value="" disabled>Unknown</option>
        <option value="off">Off</option><option value="ask">Ask each time</option><option value="scoped_grant">Use scoped grant</option>
      </select>
    </label>
    <button class="btn ghost sm" type="button" disabled={!connected || loading || saving} onclick={() => refresh += 1}>Refresh status</button>
  </div>
  {#if !connected}<p class="muted">Connect this machine to view publication status.</p>
  {:else if loading}<p class="muted" role="status">Loading publication status...</p>
  {:else}
    <p class="statuses" role="status">Progress: {status(progress, progressOperation)}. Outcome: {status(outcome, outcomeOperation)}.</p>
    {#if policy?.policy === "off"}<p class="muted">Updates paused. Existing receipts are retained.</p>{/if}
    {#if admission && admission.state !== "active"}<p class="muted">Publication paused while this attempt is {admission.state.replaceAll("_", " ")}.</p>{/if}
    {#if acceptance}
      <p class="muted">{acceptance.admission_revision === admission?.revision ? "Review, commit and passing CI evidence observed." : "Evidence belongs to a prior admission. Observe the current review again."}</p>
    {:else if !outcome}<p class="muted">Outcome awaits an observed review, commit and passing CI.</p>{/if}
    {#if policy?.policy === "scoped_grant"}<p class="muted">Uses an existing bounded comment grant. Without one, each update needs approval.</p>{/if}
  {/if}
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  <p class="muted">Updates never close the issue.</p>
</div>

<style>
  .progress-controls { min-width: 0; font-size: var(--fs-sm); }
  .policy-row, label { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .policy-row { justify-content: space-between; }
  label { color: var(--text); }
  p { margin: 6px 0 0; overflow-wrap: anywhere; }
  .muted, .statuses { color: var(--muted); }
  .error { color: var(--bad); }
  select:focus-visible, button:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  @media (max-width: 480px) { label { flex-basis: 100%; } }
</style>
