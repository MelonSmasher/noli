<script lang="ts">
  import { providerError } from "@melonsmasher/noli-presentation/timeline";
  import { timelineState } from "$lib/timeline-state";
  import { openDiagnostics } from "$lib/diagnostics-navigation.svelte";
  import { settingsScope } from "$lib/settings-scope.svelte";
  import Icon from "./Icon.svelte";
  /** `id` keeps the disclosure open across windowed remounts of its row. `detailsOnly` omits the
   *  headline, for a divider that already names the cause (an interrupted run). */
  let { error, retryable = false, id, machineId, threadId, detailsOnly = false }: { error: string; retryable?: boolean; id: string; machineId?: string; threadId?: string; detailsOnly?: boolean } = $props();
  const parsed = $derived(providerError(error));
  const title = $derived(parsed?.message ?? error.trim().split(/\r?\n/).find(Boolean) ?? "Turn failed");
  const timeline = timelineState();
</script>

<!-- T3's error row: the message is the headline; how to retry and the details sit beneath it. -->
<div class="error-event" class:details-only={detailsOnly} role="group" aria-label="Error">
  {#if !detailsOnly}
    <div class="headline">
      <span class="category-icon"><Icon name="warn" size={16} /></span>
      <span class="title">{title}</span>
    </div>
  {/if}
  {#if parsed?.retry || retryable}
    <p class="beneath">{#if parsed?.retry}{parsed.retry}{/if}{#if parsed?.retry && retryable}{" "}{/if}{#if retryable}You can send again to retry.{/if}</p>
  {/if}
  <details class="beneath" bind:open={() => timeline.open.has(`error:${id}`), (value) => { if (value) timeline.open.add(`error:${id}`); else timeline.open.delete(`error:${id}`); }}>
    <!-- Update retained state before resize/windowing effects can restore the
         previous value while the browser's asynchronous toggle event is pending. -->
    <summary onclick={(event) => {
      event.preventDefault();
      const key = `error:${id}`;
      if (timeline.open.has(key)) timeline.open.delete(key);
      else timeline.open.add(key);
    }}>
      <span>Details</span>
      <span class="caret"><Icon name="chevron" size={12} /></span>
    </summary>
    <div class="detail-body">
      <div class="detail-label">Original diagnostic</div>
      <pre>{error}</pre>
      {#if machineId && threadId}
        <a class="diagnostics-link" href="#diagnostics" aria-disabled={settingsScope.busy} onclick={(event) => { event.preventDefault(); if (!settingsScope.busy && machineId && threadId) openDiagnostics(machineId, threadId); }}>View diagnostics</a>
      {/if}
    </div>
  </details>
</div>

<style>
  .error-event { width: 100%; min-width: 0; padding: 2px; }
  .headline { display: flex; align-items: flex-start; gap: 6px; min-width: 0; }
  .category-icon { display: inline-flex; flex-shrink: 0; justify-content: center; width: 24px; padding-top: 3px; color: var(--bad); }
  .title { flex: 1; min-width: 0; overflow-wrap: anywhere; color: var(--bad); font-size: 14px; font-weight: 500; line-height: 1.6; }
  /* Beneath the headline, indented to its label. */
  .beneath { margin: 2px 0 0 30px; }
  /* Under a centred divider: the disclosure centres too. */
  .details-only { text-align: center; }
  .details-only .beneath { margin-left: 0; }
  .details-only .detail-body { text-align: left; }
  p.beneath { color: var(--text-2); font-size: 14px; line-height: 1.6; }
  summary { display: inline-flex; align-items: center; gap: 4px; padding: 2px 0; border-radius: var(--radius-sm); color: var(--muted); font-size: var(--fs-xs); cursor: pointer; list-style: none; }
  summary::-webkit-details-marker { display: none; }
  summary:hover { color: var(--text); }
  summary:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .caret { display: inline-flex; transform: rotate(-90deg); transition: transform 200ms ease; }
  details[open] > summary .caret { transform: none; }
  .detail-body { padding: 8px 0 4px; overflow-wrap: anywhere; line-height: 1.5; font-size: var(--fs-sm); }
  .detail-label { color: var(--muted); font-size: var(--fs-xs); margin-bottom: 8px; }
  pre { white-space: pre-wrap; overflow-wrap: anywhere; font: var(--fs-xs)/1.5 var(--mono); margin: 0; }
  .diagnostics-link { display: inline-block; margin-top: 12px; color: var(--accent); }
  .diagnostics-link[aria-disabled="true"] { opacity: .65; cursor: default; }
  .diagnostics-link:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
  @media (prefers-reduced-motion: reduce) { .caret { transition: none; } }
</style>
