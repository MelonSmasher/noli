<script lang="ts">
  import type { ForgeMutationRecord, ForgeResourceHandle } from "@melonsmasher/noli-contracts";
  import { resourceIdentifier, resourceLabel, approvalOperationLabel, approvalPayloadFields, approvalExpectedFields, approvalText } from "@melonsmasher/noli-presentation/forge";
  let { threadId, operations, onreconcile, onresource, onhistory }: {
    threadId: string;
    operations: ForgeMutationRecord[];
    onreconcile: (operationId: string) => Promise<void>;
    onresource?: (handle: ForgeResourceHandle) => void;
    onhistory?: (handle: ForgeResourceHandle) => void;
  } = $props();
  let busy = $state<string[]>([]);
  let errors = $state<Record<string, string>>({});
  let expanded = $state<Record<string, boolean>>({});
  let generation = 0;
  $effect(() => { void threadId; generation++; busy = []; errors = {}; expanded = {}; return () => { generation++; }; });
  const visible = $derived(operations.filter(operation => operation.identity.subject.kind === "thread" && operation.identity.subject.thread_id === threadId));
  function status(operation: ForgeMutationRecord): string {
    switch (operation.state) {
      case "prepared": return "Awaiting approval";
      case "dispatched": return "Awaiting confirmation";
      case "acknowledged": return operation.evidence ? "Confirmed" : "Outcome unknown";
      case "failed": return "Not sent";
      case "conflict": return "Conflict";
      case "unknown": return "Outcome unknown";
    }
  }
  async function reconcile(id: string) {
    const current = generation;
    if (busy.includes(id)) return;
    busy = [...busy, id];
    errors = { ...errors, [id]: "" };
    try { await onreconcile(id); }
    catch (cause) {
      if (current === generation) errors = { ...errors, [id]: cause instanceof Error ? cause.message : "Could not check the forge. The outcome is still unknown." };
    } finally { if (current === generation) busy = busy.filter(value => value !== id); }
  }
</script>

{#if visible.length}
  <ul class="operations" aria-label="Forge operations">
    {#each visible as operation (operation.identity.operation_id)}
      {@const attention = operation.state === "unknown" || operation.state === "conflict" || (operation.state === "acknowledged" && !operation.evidence)}
      <li class:attention>
        <div class="operation">
          <span class="name">{approvalOperationLabel(operation.identity.payload)}</span>
          <span class="status" role="status">{status(operation)}</span>
          {#if operation.state === "unknown" || operation.state === "dispatched"}
            <button class="btn sm" type="button" disabled={busy.includes(operation.identity.operation_id)} onclick={() => reconcile(operation.identity.operation_id)} data-tooltip="Check the forge without sending this operation again">
              {busy.includes(operation.identity.operation_id) ? "Loading outcome…" : "Check outcome"}
            </button>
          {/if}
          {#if operation.state === "conflict" && onresource}
            <button class="btn sm" type="button" onclick={() => onresource?.(operation.identity.target)}>Review resource</button>
          {/if}
        </div>
        <div class="context">
          {#if onresource}
            <button class="resource" type="button" onclick={() => onresource?.(operation.identity.target)}>{resourceLabel(operation.identity.target)} {resourceIdentifier(operation.identity.target)}</button>
          {:else}
            <span>{resourceLabel(operation.identity.target)} {resourceIdentifier(operation.identity.target)}</span>
          {/if}
          <span>by {operation.identity.actor.login}</span>
          {#if onhistory}<button class="resource" type="button" onclick={() => onhistory?.(operation.identity.target)}>History</button>{/if}
        </div>
        {#if operation.detail}<p class="detail">{operation.detail}</p>{/if}
        {#if errors[operation.identity.operation_id]}<p class="error" role="alert">{errors[operation.identity.operation_id]}</p>{/if}
        <details ontoggle={(event) => { expanded[operation.identity.operation_id] = event.currentTarget.open; }}>
          <summary>Operation details</summary>
          {#if expanded[operation.identity.operation_id]}<dl>
          <dt>Operation</dt><dd>{operation.identity.operation_id}</dd>
          <dt>Prepared</dt><dd>{new Date(operation.created_ms).toLocaleString()}</dd>
          <dt>Last checked</dt><dd>{new Date(operation.updated_ms).toLocaleString()}</dd>
          <dt>Payload digest</dt><dd>{operation.identity.payload_digest}</dd>
          {#each approvalPayloadFields(operation.identity.payload, operation.identity.precondition) as field}
            <dt>{field.label}</dt><dd>{#each field.values as value}<pre>{approvalText(value)}</pre>{/each}</dd>
          {/each}
          {#each approvalExpectedFields(operation.identity.precondition) as field}
            <dt>{field.label}</dt><dd>{#each field.values as value}<pre>{approvalText(value)}</pre>{/each}</dd>
          {/each}
          <dt>Acting account</dt><dd>{approvalText(operation.identity.actor.login)}<br />{operation.identity.actor.account}<br />{operation.identity.actor.origin}</dd>
          {#if operation.evidence?.kind === "review"}
            <dt>Confirmed head</dt><dd>{operation.evidence.receipt.head_sha}</dd>
            {#if operation.evidence.receipt.native_id}<dt>Provider receipt</dt><dd>{operation.evidence.receipt.native_id}</dd>{/if}
            <dt>Provider actor</dt><dd>{operation.evidence.receipt.actor_id}</dd>
          {:else if operation.evidence}<dt>Evidence</dt><dd><pre>{JSON.stringify(operation.evidence, null, 2)}</pre></dd>{/if}
          </dl>{/if}
        </details>
      </li>
    {/each}
  </ul>
{/if}

<style>
  .operations { list-style: none; padding: 0; margin: 0; font-size: var(--fs-sm); color: var(--text); }
  li { padding: 8px 0 8px 10px; border-left: 2px solid transparent; }
  li + li { border-top: 1px solid var(--border); }
  li.attention { border-left-color: var(--warn); }
  .operation { display: flex; align-items: baseline; gap: 8px; flex-wrap: wrap; }
  .name { font-weight: 500; overflow-wrap: anywhere; }
  .status { margin-left: auto; color: var(--muted); }
  .attention .status { color: var(--text); font-weight: 600; }
  .context, summary { color: var(--muted); font-size: var(--fs-xs); }
  .context { display: flex; gap: 6px; flex-wrap: wrap; margin-top: 3px; overflow-wrap: anywhere; }
  .resource { padding: 0; border: 0; background: none; color: inherit; font: inherit; text-decoration: underline; cursor: pointer; text-align: left; }
  .resource:focus-visible { outline: 2px solid var(--text); outline-offset: 2px; }
  .detail, .error { margin: 5px 0 0; max-width: 72ch; overflow-wrap: anywhere; }
  .error { color: var(--bad); }
  details { margin-top: 4px; }
  summary { cursor: pointer; }
  dl { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: 4px 10px; margin: 8px 0; }
  dt { color: var(--muted); }
  dd { margin: 0; overflow-wrap: anywhere; }
  pre { white-space: pre-wrap; margin: 0; font-size: inherit; }
</style>
