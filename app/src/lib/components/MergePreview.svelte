<script lang="ts">
  import { untrack } from "svelte";
  import { clientCall } from "$lib/api";
  import { store } from "$lib/store.svelte";
  import { styledSelect } from "$lib/styled-select";
  import { mergeProposal } from "$lib/forge-merge";
  import type { ForgeMergeAction, ForgeMergeMethod, ForgeMergeMode, ForgeMergePreview, ForgeReadOwner, ForgeReviewDetail } from "@melonsmasher/noli-contracts";

  let { detail, machineId, owner, disabled = false, onprepared }: {
    detail: ForgeReviewDetail; machineId: string; owner: ForgeReadOwner; disabled?: boolean; onprepared: () => void;
  } = $props();
  let method = $state<ForgeMergeMethod>("squash");
  let mode = $state<ForgeMergeMode>("merge");
  let preview = $state<ForgeMergePreview | null>(null);
  let busy = $state(false);
  let error = $state("");
  let pending = $state<string | null>(null);
  let generation = 0;
  const connected = $derived(store.isConnected(machineId));
  const server = $derived(store.servers[machineId]);
  const publication = $derived(server?.info?.forges);
  const accounts = $derived(publication?.flatMap(connection => connection.accounts));
  const threadOwner = $derived(owner.type === "thread" ? store.open : null);
  const authorityStamp = $derived(JSON.stringify([detail.handle, owner, server?.generation, server?.info?.server_id, publication, store.workspaceGit?.target]));
  const authority = $derived({ server, publication, accounts, threadOwner, stamp: authorityStamp });
  const action = $derived<ForgeMergeAction>({ head_sha: detail.revision.head_sha, target_ref: detail.base_ref, method, mode });
  const unavailable = $derived(disabled || !connected || !detail.open || detail.draft || busy || !!pending);
  const github = $derived(detail.handle.repository.provider === "github");
  const methods = $derived<ForgeMergeMethod[]>(github ? ["squash", "merge", "rebase"] : ["squash", "merge", "fast_forward"]);
  const labels: Record<ForgeMergeMethod, string> = { squash: "Squash", merge: "Merge commit", rebase: "Rebase", fast_forward: "Fast-forward" };

  $effect.pre(() => {
    void authority; void detail; void owner; void machineId; void connected; void disabled; void action;
    untrack(() => { generation++; preview = null; busy = false; error = ""; pending = null; });
    return () => { generation++; };
  });
  async function refresh() {
    if (unavailable) return;
    const token = ++generation;
    const captured = authority;
    const selected = action;
    preview = null; busy = true; error = "";
    try {
      const { result } = await clientCall(machineId, { command: "forge.merge_preview", owner, request: { target: detail.handle, action: selected } });
      if (token !== generation || captured !== authority || disabled || !connected) return;
      preview = result;
    } catch (cause) { if (token === generation && captured === authority) error = cause instanceof Error ? cause.message : "Could not read merge protections."; }
    finally { if (token === generation && captured === authority) busy = false; }
  }
  async function requestApproval() {
    if (unavailable || !preview) return;
    const token = ++generation;
    const captured = authority;
    busy = true; error = "";
    try {
      const proposal = mergeProposal(preview, detail.handle, action);
      const subject = owner.type === "thread" ? { kind: "thread" as const, thread_id: owner.thread_id }
        : { kind: "repository_human" as const, repository: owner.repository };
      const { result } = await clientCall(machineId, { command: "forge.approvals", subject, request: { op: "prepare", proposal } });
      if (token !== generation || captured !== authority || disabled || !connected) return;
      if (result.op !== "approval") throw new Error("The merge approval was not prepared.");
      pending = result.data.operation.identity.operation_id;
      preview = null;
      onprepared();
    } catch (cause) {
      if (token === generation && captured === authority) { preview = null; error = cause instanceof Error ? cause.message : "Could not prepare merge approval. Refresh before trying again."; }
    } finally { if (token === generation && captured === authority) busy = false; }
  }
</script>

<section aria-label="Merge preview" aria-busy={busy}>
  <div class="actions">
    <label>Action<select use:styledSelect bind:value={mode} disabled={unavailable}>
      <option value="merge">Merge now</option><option value="enqueue">{github ? "Add to merge queue" : "Add to merge train"}</option>
    </select></label>
    <label>Method<select use:styledSelect bind:value={method} disabled={unavailable}>{#each methods as value}<option value={value}>{labels[value]}</option>{/each}</select></label>
    <button class="btn sm" type="button" disabled={unavailable} onclick={refresh}>Preview {mode === "merge" ? "merge" : "enqueue"}</button>
  </div>
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  {#if !connected}<p role="status">Reconnect to inspect merge protections.</p>{/if}
  {#if preview}
    <p>{preview.actor.login} will {mode === "merge" ? "merge into" : "enqueue for"} <strong>{preview.snapshot.revision.target_ref}</strong> using {labels[method].toLowerCase()}.</p>
    <p class="revision">Head <code>{preview.snapshot.revision.head_sha}</code></p>
    {#if preview.snapshot.requirements.complete}<p>{preview.snapshot.required_approvals} required approvals. {preview.snapshot.requirements.checks.length} required checks.</p>
    {:else}<p role="status">Required protections and checks unknown. Refresh before merging.</p>{/if}
    <details><summary>Protection and checks</summary>
      <dl><dt>Target commit</dt><dd><code>{preview.snapshot.revision.target_sha}</code></dd><dt>Protection</dt><dd><code>{preview.snapshot.protection_digest}</code></dd><dt>Approvals</dt><dd><code>{preview.snapshot.approval_digest}</code></dd><dt>Check evidence</dt><dd><code>{preview.snapshot.ci_digest}</code></dd></dl>
      {#if !preview.snapshot.requirements.complete}<p role="status">Required protections are unknown. Refresh before requesting approval.</p>{/if}
      {#each preview.snapshot.requirements.checks as check}<p>Required: {check.name}{check.app_id ? `, app ${check.app_id}` : ""}</p>{/each}
      {#each preview.snapshot.checks as check (`${check.kind}:${check.id}`)}<p>{check.name}: {check.conclusion ?? check.status}. <code>{check.sha}</code></p>{/each}
    </details>
    {#if preview.snapshot.synthetic}<p class="revision">Verified CI revision <code>{preview.snapshot.synthetic.sha}</code></p>{/if}
    {#if preview.blockers.length}
      <ul aria-label="Merge blockers">{#each preview.blockers as blocker}<li>{blocker}</li>{/each}</ul>
    {:else}
      <p role="status">{preview.snapshot.requirements.complete && preview.actor.id === preview.snapshot.actor_id ? "Ready to request approval. Nothing merges automatically." : "Merge authority is not confirmed. Refresh the preview."}</p>
      {#if mode === "enqueue"}<p>The provider merges queued changes when its protections pass.</p>{/if}
      <button class="btn sm" type="button" disabled={unavailable || !preview.snapshot.requirements.complete || preview.actor.id !== preview.snapshot.actor_id} onclick={requestApproval}>Request approval</button>
    {/if}
  {/if}
  {#if pending}<p role="status">Merge approval requested. Nothing has been sent to the forge.</p>{/if}
</section>

<style>
  section { margin-top: 12px; border-top: 1px solid var(--border); padding-top: 12px; }
  .actions { display: flex; flex-wrap: wrap; align-items: end; gap: 8px; }
  label { display: grid; gap: 4px; font-size: var(--fs-sm); }
  select { min-width: 0; max-width: 100%; }
  p, li { font-size: var(--fs-sm); overflow-wrap: anywhere; }
  .revision { color: var(--muted); }
  code { overflow-wrap: anywhere; }
  .error { color: var(--bad); white-space: pre-wrap; }
  dl { display: grid; grid-template-columns: max-content minmax(0, 1fr); gap: 4px 12px; font-size: var(--fs-sm); }
  dt { color: var(--muted); } dd { margin: 0; overflow-wrap: anywhere; }
  summary { cursor: pointer; font-size: var(--fs-sm); }
  :focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  @media (max-width: 520px) { dl { grid-template-columns: 1fr; } }
</style>
