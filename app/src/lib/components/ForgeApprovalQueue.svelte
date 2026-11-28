<script lang="ts">
  import { tick, untrack } from "svelte";
  import { clientCall } from "$lib/api";
  import { store } from "$lib/store.svelte";
  import { approvalSubjectKey, approvalUnavailable, oldestLiveInput, type ApprovalContext, type InputRoute } from "@melonsmasher/noli-presentation/forge";
  import type { ForgeApprovalInput, ForgeApprovalSubject, ForgeMutationCursor, InputAnswer } from "@melonsmasher/noli-contracts";
  import InputDock from "./InputDock.svelte";
  import InputCard from "./InputCard.svelte";
  import { provideTimelineState } from "$lib/timeline-state";

  let { machineId, subject, available = true, actingAccount }: { machineId: string; subject: ForgeApprovalSubject; available?: boolean; actingAccount?: string | null } = $props();
  provideTimelineState();
  const scopeKey = $derived(JSON.stringify([machineId, approvalSubjectKey(subject)]));
  const connected = $derived(store.isConnected(machineId));
  const server = $derived(store.servers[machineId]);
  const publication = $derived(server?.info?.forges);
  const authorityStamp = $derived(JSON.stringify([scopeKey, actingAccount, server?.generation, server?.info?.server_id, publication]));
  const authority = $derived({ server, publication, stamp: authorityStamp });
  let acquired = $state.raw<typeof authority | null>(null);
  const inputs = $derived(store.forgeApprovalInputs(machineId, subject).filter(matchesAccount));
  const visibleInputs = $derived(inputs.filter(publishedInput));
  const pending = $derived(visibleInputs.filter(input => input.body.kind === "input" && input.body.state === "live"));
  const oldest = $derived(oldestLiveInput([], visibleInputs, subject));
  const context = $derived<ApprovalContext>({ machineId, subject, available: available && connected && actingAccount !== null && acquired === authority });
  const route = $derived<InputRoute>({ ...context, answer });
  let historyOpen = $state(false);
  let history = $state<ForgeApprovalInput[]>([]);
  let cursor = $state<ForgeMutationCursor | null>(null);
  let loading = $state(false);
  let error = $state("");
  let generation = 0;
  let reloadNeeded = false;
  let historySummary = $state<HTMLElement>();
  let dockElement = $state<HTMLElement>();
  type RevealIntent = { operationId: string; authority: typeof authority; epoch: number; resolve: (revealed: boolean) => void };
  let revealIntent = $state.raw<RevealIntent | null>(null);
  // Promise ownership must not read the rune's pre-write value during teardown.
  let pendingReveal: RevealIntent | null = null;
  let disposed = false;

  $effect.pre(() => () => {
    disposed = true;
    if (pendingReveal) finishReveal(pendingReveal, false);
  });
  const unavailableReason = $derived(!connected ? `Reconnect ${store.machineLabel(machineId)} to answer.` : actingAccount === null ? "Choose the acting account to answer." : "This approval is unavailable for the current selection.");

  function matchesAccount(input: ForgeApprovalInput) {
    if (actingAccount === undefined) return true;
    return actingAccount !== null && input.body.kind === "input" && input.body.prompt.kind === "forge_approval" && input.body.prompt.approval.operation.identity.actor.account === actingAccount;
  }
  function publishedInput(input: ForgeApprovalInput) {
    if (input.body.kind !== "input" || input.body.prompt.kind !== "forge_approval") return false;
    const binding = input.body.prompt.approval.approval.binding;
    if (binding.owner.server_id !== server?.info?.server_id || approvalSubjectKey(binding.owner.subject) !== approvalSubjectKey(subject)) return false;
    const { actor, context: partition, subject: operationSubject, target } = input.body.prompt.approval.operation.identity;
    const forge = publication?.find(forge => forge.origin.id === actor.origin);
    const account = forge?.accounts.find(account => account.id === actor.account);
    if (!account || account.state !== "ready" || account.authorization_generation !== actor.authorization_generation || account.origin !== actor.origin || account.user_id !== actor.user_id || account.login !== actor.login) return false;
    if (partition.account !== actor.account || partition.authorization_generation !== actor.authorization_generation || (partition.binding_generation ?? null) !== (actor.binding_generation ?? null) || partition.repository.origin !== actor.origin || partition.origin_revision !== forge?.origin.revision) return false;
    const repositoryKey = approvalSubjectKey({ kind: "repository_human", repository: partition.repository });
    if (target.account !== actor.account || approvalSubjectKey({ kind: "repository_human", repository: { origin: target.origin, id: target.repository } }) !== repositoryKey) return false;
    if (approvalSubjectKey(operationSubject) !== approvalSubjectKey(subject)) return false;
    if (subject.kind !== "thread" && repositoryKey !== approvalSubjectKey({ kind: "repository_human", repository: subject.repository })) return false;
    return true;
  }
  function currentOperation(operationId: string) {
    if (!context.available) return null;
    const input = visibleInputs.find(input => input.body.kind === "input" && input.body.prompt.kind === "forge_approval" && input.body.prompt.approval.operation.identity.operation_id === operationId);
    if (!input || input.body.kind !== "input" || input.body.state !== "live" || input.body.prompt.kind !== "forge_approval" || approvalUnavailable(input.body.prompt.approval, Date.now())) return null;
    return input.body;
  }
  function finishReveal(intent: RevealIntent, revealed: boolean) {
    if (pendingReveal !== intent) return;
    pendingReveal = null;
    if (!disposed) revealIntent = null;
    intent.resolve(revealed);
  }
  export function reveal(operationId: string): Promise<boolean> {
    if (disposed) return Promise.resolve(false);
    if (pendingReveal) finishReveal(pendingReveal, false);
    if (!operationId || !context.available) return Promise.resolve(false);
    const { promise, resolve } = Promise.withResolvers<boolean>();
    const intent = { operationId, authority, epoch: generation, resolve };
    pendingReveal = intent;
    revealIntent = intent;
    return promise;
  }
  async function focusReveal(intent: RevealIntent) {
    await tick();
    if (disposed || pendingReveal !== intent) return;
    if (intent.authority !== authority || acquired !== intent.authority || intent.epoch !== generation || !currentOperation(intent.operationId) || !oldest || oldest.prompt.kind !== "forge_approval" || !currentOperation(oldest.prompt.approval.operation.identity.operation_id)) { finishReveal(intent, false); return; }
    const button = dockElement?.querySelector<HTMLButtonElement>("button.primary:not(:disabled), button:not(:disabled)");
    if (!button || !dockElement?.isConnected) { finishReveal(intent, false); return; }
    dockElement.scrollIntoView({ block: "nearest" });
    button.focus({ preventScroll: true });
    finishReveal(intent, true);
  }
  // Only a local prepare can create an intent. Remote journal updates may fulfil it.
  $effect(() => {
    const intent = revealIntent;
    const currentInputs = inputs;
    if (disposed || !intent || pendingReveal !== intent) return;
    const captured = authority;
    const canReveal = context.available;
    const head = oldest;
    const present = currentInputs.find(input => input.body.kind === "input" && input.body.prompt.kind === "forge_approval" && input.body.prompt.approval.operation.identity.operation_id === intent.operationId);
    untrack(() => {
      if (intent.authority !== captured || acquired !== captured || intent.epoch !== generation || !canReveal) { finishReveal(intent, false); return; }
      if (!present) return;
      if (!currentOperation(intent.operationId)) { finishReveal(intent, false); return; }
      if (head) void focusReveal(intent);
    });
  });

  async function answer(requestId: string, answer: InputAnswer): Promise<boolean> {
    if (!context.available || !oldest || oldest.request_id !== requestId || oldest.prompt.kind !== "forge_approval" || !currentOperation(oldest.prompt.approval.operation.identity.operation_id)) return false;
    const source = inputs.find(input => input.body.kind === "input" && input.body.request_id === requestId);
    if (!source || source.body.kind !== "input" || source.body.prompt.kind !== "forge_approval") return false;
    const captured = authority;
    const epoch = generation;
    const binding = JSON.stringify(source.body.prompt.approval.approval.binding);
    const current = () => {
      if (epoch !== generation || captured !== authority || acquired !== captured || !context.available || !publishedInput(source)) return false;
      const replacement = inputs.find(input => input.body.kind === "input" && input.body.request_id === requestId);
      // A legitimate decision may already have removed or resolved its canonical input.
      return !replacement || (replacement.body.kind === "input" && replacement.body.prompt.kind === "forge_approval" && JSON.stringify(replacement.body.prompt.approval.approval.binding) === binding);
    };
    const accepted = await store.answerForgeApproval(machineId, subject, requestId, answer, current);
    return current() && accepted;
  }

  async function loadHistory(append = false) {
    if (!connected || actingAccount === null || acquired !== authority) return;
    if (loading) { reloadNeeded = true; return; }
    const epoch = generation;
    const captured = authority;
    loading = true;
    error = "";
    try {
      const { result } = await clientCall(machineId, { command: "forge.approvals", subject, request: { op: "history", cursor: append ? cursor : null } });
      if (epoch !== generation || captured !== authority || acquired !== captured) return;
      if (result.op !== "history") throw new Error("The server did not return approval history.");
      const values = result.data.inputs.filter(matchesAccount);
      history = append ? [...history, ...values.filter(input => {
        const body = input.body;
        return body.kind === "input" && !history.some(prior => prior.body.kind === "input" && prior.body.request_id === body.request_id);
      })] : values;
      cursor = result.data.next ?? null;
    } catch (cause) {
      if (epoch === generation && captured === authority && acquired === captured) error = cause instanceof Error ? cause.message : "Could not load approval history.";
    } finally {
      if (epoch === generation && captured === authority && acquired === captured) {
        loading = false;
        if (reloadNeeded) { reloadNeeded = false; void loadHistory(); }
      }
    }
  }

  // A dropped connection keeps the same owner's read-only history. A new source does not.
  $effect.pre(() => {
    const captured = authority;
    untrack(() => {
      if (pendingReveal) finishReveal(pendingReveal, false);
      generation++;
      acquired = captured;
      historyOpen = false;
      history = [];
      cursor = null;
      error = "";
      loading = false;
      reloadNeeded = false;
    });
    return () => { generation++; if (pendingReveal) finishReveal(pendingReveal, false); };
  });
  $effect.pre(() => {
    void connected;
    untrack(() => {
      if (pendingReveal) finishReveal(pendingReveal, false);
      generation++;
      loading = false;
      reloadNeeded = false;
    });
  });
  $effect(() => {
    const revision = store.servers[machineId]?.info?.forge_approval_revision;
    void revision;
    void authority;
    if (historyOpen && connected) untrack(() => { void loadHistory(); });
  });
</script>

{#key authority}
<div class="approval-queue">
  {#if oldest}
    {#if pending.length > 1}<p class="waiting" role="status">{pending.length} approvals waiting</p>{/if}
    <div bind:this={dockElement}><InputDock body={oldest} {route} {unavailableReason} onresolved={() => { if (historySummary?.isConnected) historySummary.focus(); }} /></div>
  {/if}
  <details class="history" bind:open={historyOpen}>
    <summary bind:this={historySummary}>Approval history</summary>
    {#if historyOpen}
      <div class="history-actions"><button class="btn sm" type="button" disabled={!connected || actingAccount === null || loading} onclick={() => loadHistory()}>Refresh history</button>{#if loading}<span role="status">Loading approvals…</span>{/if}</div>
      {#if !connected}<p>Offline. Showing previously loaded approvals.</p>{/if}
      {#if error}<p class="error" role="alert">{error}</p>{/if}
      {#if actingAccount === null}<p>Choose the acting account to see its approvals.</p>
      {:else if !loading && !error && connected && !history.length}<p>No approval history for this repository.</p>{/if}
      {#each history as input}
        {#if input.body.kind === "input"}<InputCard body={input.body} {context} />{/if}
      {/each}
      {#if cursor}<button class="btn sm" type="button" disabled={!connected || actingAccount === null || loading} onclick={() => loadHistory(true)}>Load more approvals</button>{/if}
    {/if}
  </details>
</div>
{/key}

<style>
  .approval-queue { position:sticky; bottom:0; z-index:5; flex-shrink:0; min-width:0; max-height:min(38vh, 320px); overflow:auto; padding:8px 16px; border-top:1px solid var(--border); background:var(--panel); }
  .waiting { margin: 0 0 6px; color: var(--muted); font-size: var(--fs-xs); }
  .history { margin-top: 8px; color: var(--muted); font-size: var(--fs-sm); }
  summary { cursor: pointer; width: fit-content; }
  .history-actions { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; margin: 8px 0; }
  p { overflow-wrap: anywhere; }
  .error { color: var(--bad); }
  button:focus-visible, summary:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
</style>
