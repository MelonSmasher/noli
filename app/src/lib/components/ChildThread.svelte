<script lang="ts">
  import type { Snippet } from "svelte";
  import { tick } from "svelte";
  import { subagents } from "$lib/subagents.svelte";
  import { store } from "$lib/store.svelte";
  import { agentStatus, agentTitle, isActive, statusLabel, type ConversationItem } from "@melonsmasher/noli-presentation/timeline";
  import { compactNumber } from "@melonsmasher/noli-presentation/metrics";
  import { heldWhileHidden } from "$lib/surface";
  import ThreadView from "./ThreadView.svelte";
  import SubagentAvatar from "./SubagentAvatar.svelte";
  import SubagentReport from "./SubagentReport.svelte";
  import Skeleton from "./loading/Skeleton.svelte";
  import StateMessage from "./loading/StateMessage.svelte";
  import Icon from "./Icon.svelte";
  let { visible = true, sessionDock }: { visible?: boolean; sessionDock?: Snippet } = $props();
  let view = $state<ThreadView | null>(null);
  let expandedBrief = $state<string | null>(null);
  let openReport = $state<string | null>(null);
  let requestedReport = $state<string | null>(null);
  let loadingReport = $state<string | null>(null);
  const selected = $derived(subagents.selected);
  const record = $derived(subagents.child);
  const pages = $derived(selected ? subagents.pages(selected.id) : []);
  const composer = $derived(subagents.composer);
  const selectedStatus = $derived(selected ? agentStatus(selected, subagents.rootLive) : "unknown");
  const stateWord = $derived(selectedStatus === "done" ? "Finished" : isActive(selectedStatus) ? "Working" : statusLabel(selectedStatus));
  const parent = $derived(subagents.all.find(agent => agent.id === selected?.parent_id));
  const brief = $derived(selected?.task?.trim() || selected?.description?.trim() || "");
  const report = $derived(selected ? subagents.report(selected.id) : null);
  const reportAction = $derived(selected && ["done", "failed", "stopped"].includes(selectedStatus));
  const present = heldWhileHidden<ConversationItem[]>(() => visible);
  const items = $derived(present(() => selected ? subagents.timeline(selected.id) : [], selected?.id, () => []));
  async function toggleReport() {
    const id = selected?.id;
    if (!id) return;
    openReport = openReport === id ? null : id;
    if (openReport !== id || report || loadingReport === id) return;
    loadingReport = id;
    try { await subagents.loadReport(id); }
    finally { if (loadingReport === id) loadingReport = null; requestedReport = id; }
  }
  async function latest() {
    subagents.jumpLatest();
    await tick();
    view?.scrollToBottom();
  }
  export function sendFromShortcut() { view?.sendFromShortcut(); }
</script>

{#snippet header()}
  <div class="child-header">
    {#if selected}
      <div class="child-heading">
        <SubagentAvatar agent={selected} size={32} status={null} />
        <h2>{agentTitle(selected)}</h2>
        <span class="state" class:working={isActive(selectedStatus)} class:failed={selectedStatus === "failed" || selectedStatus === "stopped"}>{stateWord}</span>
        <div class="actions">
          {#if reportAction}<button class="btn ghost sm" type="button" aria-expanded={openReport === selected.id} onclick={toggleReport}>{openReport === selected.id ? "Close report" : "Open report"}</button>{/if}
          {#if subagents.canKill(selected)}<button class="btn danger sm" type="button" onclick={() => selected && subagents.kill(selected)}><Icon name="x" size={12} />Stop agent</button>{/if}
        </div>
      </div>
      <dl class="meta">
        <div><dt>Role</dt><dd>{selected.agent || selected.kind || "Agent"}</dd></div>
        <div><dt>Started by</dt><dd>{parent && parent.kind !== "main" ? parent.agent || agentTitle(parent) : "Main"}</dd></div>
        <div><dt>Tools</dt><dd>{compactNumber(selected.tool_count)}</dd></div>
        {#if isActive(selectedStatus) && (selected.current_tool || selected.last_intent)}<div class="doing"><dt>Doing now</dt><dd>{#if selected.current_tool}<code>{selected.current_tool}</code>{/if}{#if selected.last_intent}<span>{selected.last_intent}</span>{/if}</dd></div>{/if}
      </dl>
      {#if brief}
        <div class="brief"><span class="brief-label">Task</span><p class:collapsed={expandedBrief !== selected.id}>{brief}</p><button type="button" aria-expanded={expandedBrief === selected.id} onclick={() => { expandedBrief = expandedBrief === selected.id ? null : selected.id; }}>{expandedBrief === selected.id ? "Show less" : "Show full brief"}</button></div>
      {/if}
      {#if openReport === selected.id}
        <div class="agent-report">
          {#if report}<SubagentReport source={report} />
          {:else if loadingReport === selected.id}<div class="loading-delay" aria-busy="true"><span class="visually-hidden" role="status">Loading agent report</span><Skeleton width="85%" /><Skeleton width="60%" /></div>
          {:else if subagents.outputError(selected.id)}<StateMessage failed title="Could not load agent report" detail={subagents.outputError(selected.id) ?? undefined} />
          {:else if requestedReport === selected.id}<StateMessage title="No report was recorded for this agent" detail={subagents.readonlyReason ?? undefined} />{/if}
        </div>
      {/if}
    {/if}
  </div>
{/snippet}
{#snippet status()}
  {#if record?.error}<StateMessage failed title="Could not load agent conversation" detail={record.error} />{/if}
  {#if record?.loading && !pages.length}
    <div class="conversation-loading loading-delay" aria-busy="true"><span class="visually-hidden" role="status">Loading agent conversation</span><div class="message-skeleton"><Skeleton width="72%" height="14px" /><Skeleton width="94%" height="14px" /><Skeleton width="63%" height="14px" /></div><div class="message-skeleton"><Skeleton width="48%" height="14px" /><Skeleton width="86%" height="14px" /></div></div>
  {/if}
  {#if selected && !record?.loading && !pages.length && !record?.error}<StateMessage title={store.openOffline ? "No agent history saved on this device" : "No agent output yet"} detail={store.openOffline ? "Reconnect to load the recorded conversation." : "The agent's conversation will appear here."} />{/if}
{/snippet}
{#if selected && composer}
  {#key selected.id}
    <ThreadView bind:this={view} child={composer} childItems={items} {visible} {sessionDock} childHeader={header} childStatus={status}
      onChildScroll={(atBottom) => { if (record) record.atBottom = atBottom; }} childJump={record?.atBottom === false} onChildJump={latest} />
  {/key}
{:else}
  <div class="missing">{@render header()}<StateMessage title="Agent identity unavailable" detail="This agent is not available in the recorded roster.">{#snippet actions()}<button class="btn" type="button" onclick={() => subagents.open(null)}>Back to conversation</button>{/snippet}</StateMessage></div>
{/if}

<style>
  .child-header { flex-shrink: 0; padding: 16px 28px; border-bottom: 1px solid var(--border); background: var(--bg); }
  button:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .child-heading { display: flex; align-items: center; gap: 12px; flex-wrap: wrap; }
  h2 { min-width: 0; margin: 0; font-size: var(--fs-lg); font-weight: 600; overflow-wrap: anywhere; }
  .state { color: var(--muted); font-size: var(--fs-xs); }
  .state.working { color: var(--accent-strong); }
  .state.failed { color: var(--bad); }
  .actions { display: flex; align-items: center; gap: 8px; margin-left: auto; }
  .meta { display: flex; align-items: baseline; flex-wrap: wrap; gap: 8px 24px; margin: 12px 0 0; font-size: var(--fs-xs); }
  .meta div { display: flex; align-items: baseline; gap: 10px; min-width: 0; }
  dt, .brief-label { color: var(--muted); }
  dd { margin: 0; color: var(--text-2); font-variant-numeric: tabular-nums; }
  .doing dd { display: flex; flex-wrap: wrap; gap: 8px; overflow-wrap: anywhere; }
  code { font: var(--fs-xs) var(--mono); }
  .brief { display: flex; align-items: baseline; gap: 12px; margin-top: 14px; padding: 10px 12px; background: var(--panel); border-radius: var(--radius); font-size: var(--fs-sm); line-height: 1.5; }
  .brief p { flex: 1; min-width: 0; margin: 0; white-space: pre-wrap; overflow-wrap: anywhere; color: var(--text-2); }
  .brief p.collapsed { display: -webkit-box; -webkit-box-orient: vertical; -webkit-line-clamp: 2; line-clamp: 2; overflow: hidden; }
  .brief button { flex-shrink: 0; padding: 0; border: 0; background: none; color: var(--muted); font-size: var(--fs-xs); cursor: pointer; }
  .brief button:hover { color: var(--text); }
  .agent-report { margin-top: 12px; padding-top: 12px; border-top: 1px solid var(--border); max-height: 35vh; overflow: auto; font-size: var(--fs-sm); }
  .agent-report .loading-delay, .message-skeleton { display: flex; flex-direction: column; gap: 10px; }
  .conversation-loading { display: flex; flex-direction: column; gap: 30px; padding-block: 20px; }
  .message-skeleton { padding: 16px; border: 1px solid var(--border); border-radius: var(--radius); }
  .missing { flex: 1; padding: 24px; }
  @media (max-width: 600px) { .child-header { padding: 10px 14px; } .brief { flex-wrap: wrap; } .brief p { flex-basis: calc(100% - 50px); } .brief button { margin-left: 36px; } }
</style>
