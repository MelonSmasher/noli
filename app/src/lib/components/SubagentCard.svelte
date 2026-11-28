<script lang="ts">
  import type { SubagentInfo } from "@melonsmasher/noli-contracts";
  import { subagents } from "$lib/subagents.svelte";
  import { store } from "$lib/store.svelte";
  import { SUBAGENT_STATUS, agentDetail, agentStartMs, agentStatus, agentTitle, isActive, reportPreview, statusLabel, type WakeStatus } from "@melonsmasher/noli-presentation/timeline";
  import { clockTime } from "$lib/format";
  import { compactNumber } from "@melonsmasher/noli-presentation/metrics";
  import Icon from "./Icon.svelte";
  import SubagentReport from "./SubagentReport.svelte";
  import SubagentAvatar from "./SubagentAvatar.svelte";
  import SubagentElapsed from "./SubagentElapsed.svelte";
  import SubagentHoverCard from "./SubagentHoverCard.svelte";
  import StatusGlyph from "./StatusGlyph.svelte";

  // Timeline cards navigate to the child. Its header owns Stop and confirmation.
  let { agent: identity, all = subagents.all, compact = false, metrics = false, notification, onopen = (id: string) => subagents.open(id), hoverSide = "top" }: {
    agent: Pick<SubagentInfo, "id">; all?: SubagentInfo[]; compact?: boolean; metrics?: boolean;
    notification?: { status: WakeStatus; createdMs: number; report?: string };
    onopen?: (id: string) => void;
    hoverSide?: "top" | "bottom" | "left" | "right";
  } = $props();
  const agent = $derived(all.find(current => current.id === identity.id));
  const status = $derived(agent ? agentStatus(agent, subagents.rootLive) : "unknown");
  const active = $derived(isActive(status));
  const finished = $derived(status === "done" || status === "failed" || status === "stopped");
  const title = $derived(agent ? agentTitle(agent) : identity.id);
  const cachedReport = $derived(notification?.report ?? subagents.report(identity.id));
  const detail = $derived(agent ? agentDetail(agent, cachedReport, subagents.rootLive) : "");
  const rootModel = $derived(store.live?.session?.model);
  const differentModel = $derived(agent?.model && (rootModel
    ? agent.model !== rootModel.id && agent.model !== rootModel.name
    : agent.model !== store.openSummary?.settings.model));
  // A wake card reports how the run ended; a launch card, where the agent is now.
  const WAKE: Record<WakeStatus, string> = { done: "Finished its work", failed: "Failed", stopped: "Was stopped" };
  const glyph = $derived(notification ? { kind: SUBAGENT_STATUS[notification.status], label: WAKE[notification.status] } : { kind: SUBAGENT_STATUS[status], label: statusLabel(status) });
  const summary = $derived(`${glyph.label}${detail ? `. ${detail}` : ""}`);
  const summaryId = $props.id();

  let row = $state<HTMLElement | null>(null);
  let hovered = $state(false);
  let focused = $state(false);
  const anchor = $derived(hovered || focused ? row : null);

  let reportOpen = $state(false);
  let reportLoading = $state(false);
  let reportRequested = $state(false);
  async function toggleReport() {
    reportOpen = !reportOpen;
    if (!reportOpen || cachedReport || reportLoading) return;
    reportLoading = true;
    try { await subagents.loadReport(identity.id); }
    finally { reportLoading = false; reportRequested = true; }
  }
</script>

{#if agent}
<div class="subagent-card {status}" class:compact class:active class:settled={finished && !notification}>
  <div class="row" role="group" aria-label={title} bind:this={row}
    onpointerenter={(event) => { if (event.pointerType !== "touch") hovered = true; }}
    onpointerleave={() => { hovered = false; }}
    onfocusin={() => { focused = true; }}
    onfocusout={(event) => { if (!(event.relatedTarget instanceof Node) || !row?.contains(event.relatedTarget)) focused = false; }}>
    <a href={`#agent-${encodeURIComponent(agent.id)}`} class="open activity-head" data-agent-id={agent.id} aria-label={`Open ${title}`} aria-describedby={summaryId} onclick={(event) => { event.preventDefault(); onopen(agent.id); }} onkeydown={(event) => { if (event.key === " ") { event.preventDefault(); onopen(agent.id); } }}>
      <span id={summaryId} class="sr-only">{summary}</span>
      <span class="activity-icon"><SubagentAvatar {agent} size={compact ? 22 : 24} status={null} /></span>
      <span class="activity-label">
        <span class="text">
          <span class="title-line">
            <span class="title">{title}</span>
            {#if agent.agent && agent.agent !== title}<span class="agent-type">· {agent.agent}</span>{/if}
          </span>
          {#if detail}<span class="detail" class:failed={status === "failed"}>{detail}</span>{/if}
          {#if !compact && metrics}<span class="metrics"><span>{compactNumber(agent.tool_count)} tools</span>{#if differentModel}<span class="model">{agent.model}</span>{/if}</span>{/if}
        </span>
        <span class="trailing">
          {#if notification}<span class="when">{clockTime(notification.createdMs)}</span>
          {:else}<SubagentElapsed start={agentStartMs(agent)} duration={agent.duration_ms} {active} {compact} />{/if}
        </span>
      </span>
      <!-- A finished agent needs nothing from the reader: no done ✓ (its summary still says so). -->
      {#if glyph.kind !== "done"}<StatusGlyph status={glyph.kind} label={glyph.label} />{/if}
      <span class="chevron activity-caret" aria-hidden="true"><Icon name="chevron" size={12} /></span>
    </a>
  </div>
  {#if finished && !compact}
    <div class="report">
      <button type="button" class="report-toggle" aria-expanded={reportOpen} onclick={toggleReport}>
        <span class="caret" class:expanded={reportOpen}><Icon name="chevron" size={11} /></span>Report
        {#if !reportOpen && cachedReport && reportPreview(cachedReport) !== detail}<span class="report-hint">{reportPreview(cachedReport)}</span>{/if}
      </button>
      {#if reportOpen}
        <div class="report-body">
          {#if cachedReport}<SubagentReport source={cachedReport} />
          {:else if reportLoading}<p class="report-note" role="status"><span class="spinner sm"></span>Loading report…</p>
          {:else if subagents.readonlyReason}<p class="report-note">{subagents.readonlyReason}</p>
          {:else if subagents.outputError(agent.id)}<p class="report-note" role="alert">{subagents.outputError(agent.id)}</p>
          {:else if reportRequested}<p class="report-note">No report was recorded for this agent.</p>
          {:else}<p class="report-note">Report not loaded yet.</p>{/if}
        </div>
      {/if}
    </div>
  {/if}
</div>
{#if row}<SubagentHoverCard {agent} {anchor} side={hoverSide} />{/if}
{/if}

<style>
  .subagent-card { min-width: 0; width: 100%; font-size: var(--fs-sm); border-radius: 9px; transition: opacity 200ms ease; }
  .subagent-card.settled { opacity: .78; }
  .sr-only { position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; border: 0; }
  .subagent-card.settled:hover, .subagent-card.settled:focus-within { opacity: 1; }
  .row { position: relative; display: flex; align-items: stretch; min-width: 0; border-radius: 9px; }
  .open { flex: 1; padding-block: 6px; border-radius: 9px; background: transparent; text-align: left; text-decoration: none; color: var(--text-2); cursor: pointer; }
  .open:hover { background: var(--panel-hover); color: var(--text); }
  .open:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .active .open { border-color: color-mix(in srgb, var(--accent) 18%, transparent); }
  .compact .open { column-gap: 9px; padding: 5px 8px; border-radius: 7px; }
  .text { display: flex; flex-direction: column; gap: 2px; flex: 1; min-width: 0; }
  .title-line { display: flex; align-items: baseline; gap: 8px; min-width: 0; }
  .title { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-weight: 600; color: var(--text); font-size: var(--fs-md); }
  .agent-type { flex-shrink: 0; color: var(--faint); font-size: var(--fs-xs); font-weight: 400; }
  .compact .title { font-size: var(--fs-sm); font-weight: 500; }
  .detail.failed { color: var(--bad); }
  .detail { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--muted); font-size: var(--fs-xs); line-height: 1.4; }
  .active .detail { color: var(--text-2); }
  .metrics { display: flex; flex-wrap: wrap; gap: 4px 10px; color: var(--faint); font: var(--fs-xs) var(--mono); font-variant-numeric: tabular-nums; }
  .metrics .model { max-width: 160px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .trailing { min-width: 48px; text-align: right; flex-shrink: 0; color: var(--muted); font: var(--fs-xs) var(--mono); font-variant-numeric: tabular-nums; }
  .active .trailing { color: var(--accent); }
  .when { white-space: nowrap; }
  .chevron { color: var(--faint); transform: rotate(-90deg); transition: color 150ms ease; }
  .open:hover .chevron, .open:focus-visible .chevron { color: var(--text); }
  .report { margin: 0 12px 2px 43px; }
  .report-toggle { display: flex; align-items: center; gap: 6px; width: 100%; min-width: 0; padding: 3px 4px; border: 0; border-radius: 5px; background: transparent; color: var(--muted); font-size: var(--fs-xs); text-align: left; cursor: pointer; }
  .report-toggle:hover { color: var(--text); }
  .report-toggle:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }
  .caret { display: inline-flex; flex-shrink: 0; transform: rotate(-90deg); transition: transform 150ms ease; }
  .caret.expanded { transform: none; }
  .report-hint { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--faint); }
  .report-body { margin: 4px 0 6px; padding: 10px 12px; border: 1px solid var(--border); border-radius: 8px; background: color-mix(in srgb, var(--panel) 60%, transparent); font-size: var(--fs-sm); }
  .report-note { display: flex; align-items: center; gap: 8px; margin: 0; color: var(--muted); font-size: var(--fs-xs); }
  @media (max-width: 600px) { .report { margin-left: 12px; } .metrics .model { display: none; } }
  @media (prefers-reduced-motion: reduce) { .subagent-card, .caret, .chevron { transition: none; } }
</style>
