<script lang="ts">
  import { onMount } from "svelte";
  import { slide } from "svelte/transition";
  import { store } from "$lib/store.svelte";
  import { subagents } from "$lib/subagents.svelte";
  import { surfaceVisibility } from "$lib/surface";
  import { pendingBackgroundWork, pendingWorkElapsed, progressAge, settlingStatus } from "@melonsmasher/noli-presentation/timeline";
  import { clockTime } from "$lib/format";
  import Icon from "./Icon.svelte";
  import StatusGlyph from "./StatusGlyph.svelte";

  const visible = surfaceVisibility();
  let pageVisible = $state(true);
  // Each appearance starts collapsed: the title and one-line preview. The
  // list and its Stop buttons are one click away.
  let expanded = $state(false);
  let now = $state(performance.now());
  let nowMs = $state(Date.now());
  const pending = $derived(pendingBackgroundWork(store.openSummary?.activity, store.live));
  const status = $derived(store.live?.work?.streaming || (store.openSummary?.activity !== "waiting" && ["running", "compacting", "retrying"].includes(store.live?.session?.activity ?? "")) ? null : settlingStatus(store.openSummary?.activity, store.live, now));
  const shown = $derived(pending !== null || status !== null);
  $effect(() => { store.viewKey; shown; expanded = false; });
  const quietAge = $derived(store.live ? progressAge(store.live, now) : null);
  let observedStarts = $state<Record<string, number>>({});
  let observedThread: string | undefined;
  $effect(() => {
    const thread = store.open?.key;
    const previous = observedThread === thread ? observedStarts : {};
    observedThread = thread;
    const starts: Record<string, number> = {};
    for (const item of pending?.items ?? []) if (item.startedMs === null) starts[item.id] = previous[item.id] ?? Date.now();
    if (Object.keys(starts).some(id => starts[id] !== previous[id]) || Object.keys(previous).length !== Object.keys(starts).length) observedStarts = starts;
  });
  onMount(() => {
    const change = () => { pageVisible = !document.hidden; };
    change();
    document.addEventListener("visibilitychange", change);
    return () => document.removeEventListener("visibilitychange", change);
  });
  $effect(() => {
    if (!visible() || !pageVisible || !shown) return;
    nowMs = Date.now();
    now = performance.now();
    const timer = setInterval(() => { nowMs = Date.now(); now = performance.now(); }, 1000);
    return () => clearInterval(timer);
  });
  const canStop = $derived(store.can("interrupt"));
  const cancelReason = $derived(store.live?.agent_controls?.capabilities["work.cancel"]?.available ? null : store.live?.agent_controls?.capabilities["work.cancel"]?.detail ?? "Background job cancellation is unavailable");
  let cancelling = $state<string | null>(null);

  async function cancel(id: string) {
    cancelling = id;
    try {
      await store.cancelJob(id);
    } finally {
      cancelling = null;
    }
  }

  function markDone() {
    const o = store.open;
    if (o && !store.viewingSuperseded && !store.openReadOnly && !store.openOffline && !store.closing) void store.settleThread(o.machineId, o.id);
  }
</script>

{#if shown}
  <div transition:slide={{ duration: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? 0 : 160 }}>
  <details class="settling" class:attention={status?.attention ?? false} bind:open={expanded}>
    <summary>
      <span class="work-icon"><Icon name="layers" size={16} /></span>
      <span class="title">{pending?.title ?? "Pending activity"}</span>
      <span class="preview">{pending ? pending.items.length > 1 ? pending.items.map(item => item.label).join(", ") : "" : status?.summary}</span>
      <!-- Attention is said in words, not only by colour or the glyph's name; the one glyph stays the waiting clock. -->
      {#if (!expanded || !pending?.items.length) && quietAge !== null}<span class="job-meta" class:attention-label={status?.attention ?? false}>{status?.attention ? `Needs attention · no progress for ${pendingWorkElapsed(0, quietAge)}` : `${pendingWorkElapsed(0, quietAge)} since progress`}</span>{/if}
      <StatusGlyph status={pending && !pending.waiting ? "running" : "waiting"} label={`${pending?.title ?? status?.summary ?? "Pending activity"}${status?.attention ? ". Needs attention: no progress for five minutes" : ""}`} />
      <span class="caret"><Icon name="chevron" size={12} /></span>
    </summary>
    <div class="body">
      <p>{pending?.explanation ?? status?.explanation}</p>
      {#if pending && status?.wait === "both"}<p>Queued input may also start another turn.</p>{/if}
      {#if status && (!pending || status.wait === "both")}<p class="reason">{status.summary}</p>{/if}
      {#if store.live?.work?.hidden_queued}
        <p>OMP has queued input not shown here; it may start another turn.</p>
      {/if}
      {#if pending?.items.length}
        <ul class="jobs">
          {#each pending.items as item (item.id)}
            <li>
              <div class="job-info">
                <span class="label">{item.label}</span>
                <span class="job-meta">{item.kind} · {pendingWorkElapsed(item.startedMs ?? observedStarts[item.id] ?? null, nowMs)}{item.startedMs === null ? " observed" : ` · started ${clockTime(item.startedMs)}`}</span>
              </div>
              {#if item.jobId}
                <button class="btn ghost sm" type="button" aria-label="Stop {item.label}" disabled={cancelling !== null || cancelReason !== null || store.viewingSuperseded || store.openReadOnly || store.openOffline || store.closing} data-tooltip={store.viewingSuperseded || store.openReadOnly ? "Read-only conversation" : store.openOffline ? "Machine offline" : cancelReason ?? "Stop only this job; the agent keeps its other work"} onclick={() => cancel(item.jobId!)}>
                  {cancelling === item.jobId ? "Stopping…" : "Stop"}
                </button>
              {:else if item.agent}
                <button class="btn ghost sm" type="button" aria-label="Stop subagent {item.label}" disabled={!subagents.canKill(item.agent)} data-tooltip="Permanently stop only this subagent" onclick={() => subagents.kill(item.agent!)}>Stop</button>
              {/if}
            </li>
          {/each}
        </ul>
        <p class="note">Stop ends one task; Stop agent ends everything.</p>
      {/if}
      {#if status?.attention}
        <p class="hint">No progress for five minutes. Work may still be running.</p>
      {/if}
      <div class="actions">
        <button class="btn ghost sm" type="button" disabled={!canStop} onclick={() => store.interrupt()} data-tooltip="Stop all agent work">Stop agent</button>
        {#if status?.stuck}
          <button class="btn ghost sm" type="button" disabled={store.viewingSuperseded || store.openReadOnly || store.openOffline || store.closing} onclick={markDone} data-tooltip="Stop work and settle">Mark done</button>
        {/if}
      </div>
    </div>
  </details>
  </div>
{/if}

<style>
  .settling {
    position: relative;
    min-width: 0;
    margin: 0 14px -22px;
    padding: 4px 4px 26px;
    border: 1px solid var(--composer-border);
    border-bottom: 0;
    border-radius: 18px 18px 0 0;
    background: color-mix(in srgb, var(--composer-bg) 70%, var(--bg));
    max-height: min(52vh, 460px);
    overflow-y: auto;
    color: var(--muted);
    font-size: var(--fs-sm);
  }
  summary { display: flex; align-items: center; gap: 10px; padding: 10px 12px; border-radius: 9px; cursor: pointer; list-style: none; min-width: 0; }
  summary::-webkit-details-marker { display: none; }
  summary:hover { background: var(--panel-hover); color: var(--text); }
  summary:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .work-icon, .caret { display: inline-flex; flex-shrink: 0; }
  .title { color: var(--text-2); font-weight: 500; overflow-wrap: anywhere; min-width: 0; }
  .preview { flex: 1; min-width: 0; overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
  .caret { margin-left: auto; transition: transform 150ms ease; }
  details[open] > summary .caret { transform: rotate(90deg); }
  .body { margin: 4px 0 8px 19px; padding: 8px 14px 12px 18px; border-left: 1px solid var(--border-strong); line-height: 1.6; overflow-wrap: anywhere; }
  p { margin: 0 0 10px; }
  .reason, .label { color: var(--text-2); }
  .jobs { list-style: none; margin: 12px 0; padding: 0; display: flex; flex-direction: column; gap: 10px; }
  .jobs li { display: flex; gap: 12px; align-items: center; min-width: 0; }
  .job-info { flex: 1; min-width: 0; display: flex; flex-direction: column; }
  .job-meta { color: var(--faint); font-size: var(--fs-xs); }
  .note { color: var(--faint); font-size: var(--fs-xs); }
  .hint, .attention-label { color: var(--warn); }
  .attention .work-icon { color: var(--warn); }
  .actions { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 12px; }
  @media (max-width: 600px) {
    summary { flex-wrap: wrap; }
    .preview { order: 1; flex-basis: 100%; padding-left: 26px; white-space: normal; }
    .body { margin-left: 12px; padding-left: 14px; }
  }
</style>
