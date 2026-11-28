<script lang="ts">
  import { store } from "$lib/store.svelte";
  import type { ForgeApprovalView, InputAnswer } from "@melonsmasher/noli-contracts";
  import { approvalExpectedFields, approvalOperationLabel, approvalPayloadFields, approvalStateLabel, approvalText, approvalTierLabel, approvalUnavailable, forgeDecision, repositoryIdentifier, approvalSubjectKey, type ApprovalContext, resourceIdentifier, resourceLabel } from "@melonsmasher/noli-presentation/forge";

  let { view, context, disabled = false, onanswer }: {
    view: ForgeApprovalView;
    context?: ApprovalContext;
    disabled?: boolean;
    onanswer?: (answer: InputAnswer) => Promise<boolean>;
  } = $props();
  const identity = $derived(view.operation.identity);
  const binding = $derived(view.approval.binding);
  const fields = $derived(approvalPayloadFields(identity.payload, identity.precondition));
  const expected = $derived(approvalExpectedFields(identity.precondition));
  const key = $derived(`${binding.operation_id}:${binding.digest}`);
  const location = $derived(context && approvalSubjectKey(context.subject) === approvalSubjectKey(binding.owner.subject) ? context.machineId
    : binding.owner.subject.kind === "thread" && store.open?.id === binding.owner.subject.thread_id ? store.open.machineId : null);
  const originName = $derived(location ? store.servers[location]?.info?.forges.find(connection => connection.origin.id === identity.actor.origin && connection.origin.revision === identity.context.origin_revision)?.origin.web_base : null);
  // The adapter verified this subagent against the live native session; the digest covers it.
  const requester = $derived(binding.owner.principal.kind === "native" ? (binding.owner.principal.requester ?? null) : undefined);
  let confirmed = $state(false);
  let now = $state(Date.now());
  const unavailable = $derived(approvalUnavailable(view, now));

  $effect(() => {
    void key;
    confirmed = false;
  });
  $effect(() => {
    const expires = binding.expires_ms;
    let timer: ReturnType<typeof setTimeout>;
    function update() {
      const current = Date.now();
      now = current;
      if (expires > current) timer = setTimeout(update, Math.min(expires - current + 1, 2_147_483_647));
    }
    update();
    return () => clearTimeout(timer);
  });

  async function decide(approve: boolean) {
    if (disabled || !onanswer) return;
    const answer = forgeDecision(view, approve, confirmed, Date.now());
    if (answer) await onanswer(answer);
  }
</script>

<div class="forge-approval" data-forge-operation={binding.operation_id} data-forge-digest={binding.digest}>
  <div class="operation"><span>{approvalOperationLabel(identity.payload)}</span><span class="tier" class:danger={binding.tier === "destructive" || binding.tier === "highest"}>{approvalTierLabel[binding.tier]}</span></div>
  <dl class="identity">
    <dt>Acting account</dt><dd><bdi>{approvalText(identity.actor.login)}</bdi></dd>
    {#if requester !== undefined}<dt>Requested by</dt><dd>{#if requester}Subagent <bdi>{approvalText(requester)}</bdi>{:else}Main agent{/if}</dd>{/if}
    <dt>Origin</dt><dd><bdi>{approvalText(originName ?? "Origin unavailable")}</bdi></dd>
    <dt>Target</dt><dd><bdi>{resourceLabel(identity.target)} {approvalText(resourceIdentifier(identity.target))}</bdi><span class="secondary">{repositoryIdentifier(identity.target.repository)}</span><span class="secondary destination">{approvalText(identity.target.web_url)}</span></dd>
    {#each expected as field}
      <dt>{field.label}</dt><dd>{#if field.values.length}<ul>{#each field.values as value}<li>{approvalText(value) || "(empty)"}</li>{/each}</ul>{:else}None{/if}</dd>
    {/each}
  </dl>
  <dl class="payload" aria-label="Proposed changes">
    {#each fields as field}
      <dt>{approvalText(field.label)}</dt>
      <dd>
        {#if field.before}
          <div class="previous"><span class="change-label">Before</span>{#if field.before.length}<ul>{#each field.before as value}<li>{approvalText(value) || "(empty)"}</li>{/each}</ul>{:else}<span>None</span>{/if}</div>
          <span class="change-label">After</span>
        {/if}
        {#if field.values.length}<ul>{#each field.values as value}<li class="proposed">{approvalText(value) || "(empty)"}</li>{/each}</ul>{:else}<span>None</span>{/if}
      </dd>
    {/each}
  </dl>
  {#if onanswer}
    {#if unavailable}
      <p class="status" role="status">{unavailable}</p>
    {:else}
      {#if binding.tier === "destructive"}
        <label class="confirmation"><input type="checkbox" bind:checked={confirmed} {disabled} />I confirm this destructive operation on the target shown above.</label>
      {/if}
      <div class="choices">
        <button class="btn sm" type="button" {disabled} onclick={() => decide(false)}>Deny</button>
        <button class="btn sm" class:danger={binding.tier === "destructive" || binding.tier === "highest"} class:primary={binding.tier !== "destructive" && binding.tier !== "highest"} type="button" disabled={disabled || (binding.tier === "destructive" && !confirmed)} onclick={() => decide(true)}>{binding.tier === "destructive" ? "Confirm and approve" : "Approve once"}</button>
      </div>
    {/if}
  {:else}
    <p class="status">{approvalStateLabel(view)}</p>
  {/if}
  <details class="receipt">
    <summary>Approval details</summary>
    <dl>
      <dt>Operation ID</dt><dd>{binding.operation_id}</dd>
      <dt>User ID</dt><dd>{approvalText(identity.actor.user_id)}</dd>
      <dt>Account ID</dt><dd>{identity.actor.account}</dd>
      <dt>Origin ID</dt><dd>{identity.actor.origin}</dd>
      <dt>Origin revision</dt><dd>{identity.context.origin_revision}</dd>
      {#if view.operation.detail}<dt>Operation detail</dt><dd>{approvalText(view.operation.detail)}</dd>{/if}
      <dt>Approval digest</dt><dd>{binding.digest}</dd>
      <dt>Expires</dt><dd>{new Date(binding.expires_ms).toLocaleString()}</dd>
      {#if view.approval.receipt}<dt>Decision recorded</dt><dd>{new Date(view.approval.receipt.decided_ms).toLocaleString()}</dd>{/if}
      {#if view.approval.receipt?.policy === "yolo"}<dt>Decided by</dt><dd>Yolo approval mode</dd>{/if}
      {#if view.approval.authorization?.kind === "grant"}<dt>Grant used</dt><dd>{view.approval.authorization.grant_id}</dd>{/if}
    </dl>
  </details>
</div>

<style>
  .forge-approval { min-width: 0; padding: 0 4px; color: var(--text); font-size: var(--fs-sm); }
  .operation { display: flex; align-items: baseline; flex-wrap: wrap; gap: 4px 12px; font-weight: 500; }
  .tier { color: var(--muted); font-size: var(--fs-xs); margin-left: auto; }
  .tier.danger { color: var(--warn); }
  dl { display: grid; grid-template-columns: minmax(0, 8em) minmax(0, 1fr); gap: 6px 12px; margin: 10px 0; }
  dt { color: var(--muted); overflow-wrap: anywhere; }
  dd { margin: 0; min-width: 0; white-space: pre-wrap; overflow-wrap: anywhere; unicode-bidi: plaintext; }
  .secondary { display: block; color: var(--muted); font-size: var(--fs-xs); }
  .destination { margin-top: 2px; }
  ul { list-style: none; margin: 0; padding: 0; }
  li + li { margin-top: 3px; }
  .payload { border-block: 1px solid var(--border); padding-block: 10px; }
  .payload dd { max-height: 15rem; overflow: auto; }
  .proposed { border-left: 2px solid var(--accent); padding-left: 8px; }
  .previous { color: var(--muted); margin-bottom: 8px; }
  .change-label { display: block; color: var(--muted); font-size: var(--fs-xs); margin-bottom: 2px; }
  .status { margin: 8px 0; overflow-wrap: anywhere; }
  .choices { display: flex; flex-wrap: wrap; gap: 6px; margin: 10px 0; }
  .choices .btn { border-radius: 999px; }
  .confirmation { display: flex; gap: 8px; align-items: flex-start; margin: 10px 0; }
  .confirmation input { flex-shrink: 0; margin-top: 3px; }
  .receipt { color: var(--muted); margin-top: 8px; font-size: var(--fs-xs); }
  summary { cursor: pointer; width: fit-content; }
  button:focus-visible, summary:focus-visible, input:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
  @media (max-width: 520px) {
    dl { grid-template-columns: minmax(0, 1fr); gap: 3px; }
    dd + dt { margin-top: 5px; }
    .tier { margin-left: 0; }
  }
</style>
