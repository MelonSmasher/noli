<script lang="ts">
  import type { SubagentInfo } from "@melonsmasher/noli-contracts";
  import { subagents } from "$lib/subagents.svelte";
  import { SUBAGENT_STATUS, agentStatus, agentTotals, agentTree, groupStatus, groupTiming, isActive, statusCounts, statusSummary } from "@melonsmasher/noli-presentation/timeline";
  import { compactNumber } from "@melonsmasher/noli-presentation/metrics";
  import Icon from "./Icon.svelte";
  import StatusGlyph from "./StatusGlyph.svelte";
  import SubagentCard from "./SubagentCard.svelte";
  import SubagentElapsed from "./SubagentElapsed.svelte";
  import SubagentAvatar from "./SubagentAvatar.svelte";

  // Rows retain launch ids only; `all` supplies current progress and descendants.
  // Collapsed by default; the header carries the whole summary.
  let { agents, all }: { agents: Pick<SubagentInfo, "id">[]; all: SubagentInfo[] } = $props();
  const panelId = $props.id();
  let expanded = $state(false);
  const rootIds = $derived(agents.map(agent => agent.id));
  const rows = $derived(agentTree(all, rootIds));
  const members = $derived(rows.map(row => row.agent));
  const totals = $derived(agentTotals(members));
  const timing = $derived(groupTiming(members, subagents.rootLive));
  const settled = $derived(!members.some(agent => isActive(agentStatus(agent, subagents.rootLive))));
  const counts = $derived(statusCounts(members, subagents.rootLive));
  const attention = $derived(counts.some(row => row.status === "waiting_user"));
  const failed = $derived(counts.some(row => row.status === "failed"));
  const summary = $derived(statusSummary(members, subagents.rootLive));
  // One glyph for the group; the counts are words in the summary line (#315).
  const status = $derived(groupStatus(counts.map(row => SUBAGENT_STATUS[row.status])));
  const label = $derived(`${members.length} ${members.length === 1 ? "subagent" : "subagents"}${members.length > agents.length ? ` (${members.length - agents.length} nested)` : ""}`);
</script>

<div class="group" class:settled class:expanded class:attention>
  <button type="button" class="head activity-head" aria-expanded={expanded} aria-controls={panelId} aria-label={`${label}: ${summary}`} onclick={() => { expanded = !expanded; }}>
    <span class="activity-icon" aria-hidden="true"><Icon name="layers" size={16} /></span>
    <span class="activity-label">
      <!-- T3's stack: the first three members' avatars, then how many more. -->
      <span class="avatars" aria-hidden="true">
        {#each members.slice(0, 3) as agent (agent.id)}<SubagentAvatar {agent} size={18} status={null} />{/each}
        {#if members.length > 3}<span class="more">+{members.length - 3}</span>{/if}
      </span>
      <span class="text">
        <span class="title-line"><span class="label">{label}</span><span class="totals">{compactNumber(totals.tools)} tools</span></span>
        <span class="summary" class:bad={failed} class:info={!failed && !settled}>{summary}</span>
      </span>
      <span class="timer"><SubagentElapsed start={timing.start} duration={timing.duration} active={timing.active} /></span>
    </span>
    <!-- Only a state that needs the reader gets a glyph: never a done ✓. -->
    {#if status !== "done"}<StatusGlyph {status} label={summary} />{/if}
    <span class="caret activity-caret" aria-hidden="true"><Icon name="chevron" size={12} /></span>
  </button>
  {#if expanded}
    <div class="members" id={panelId}>
      {#each rows as row (row.agent.id)}
        <div class="member" style:--depth={row.depth}><SubagentCard agent={row.agent} {all} /></div>
      {/each}
    </div>
  {/if}
</div>

<style>
  .group { container-type: inline-size; min-width: 0; width: 100%; font-size: var(--fs-sm); transition: opacity 200ms ease; }
  .group.settled:not(.expanded) { opacity: .55; }
  .group.settled:not(.expanded):hover, .group.settled:not(.expanded):focus-within { opacity: 1; }
  .head { padding-block: 6px; border-radius: 9px; background: transparent; text-align: left; color: var(--text-2); cursor: pointer; }
  .head:hover { background: var(--panel-hover); color: var(--text); }
  .head:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .expanded .head { background: var(--panel-raised); border-color: var(--border); border-radius: 9px 9px 0 0; }
  .text { display: flex; flex-direction: column; gap: 2px; flex: 1; min-width: 0; }
  .title-line { display: flex; align-items: baseline; gap: 10px; min-width: 0; }
  .label { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: var(--fs-md); font-weight: 600; color: var(--text); }
  .summary { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--muted); font-size: var(--fs-xs); }
  /* A failure takes precedence over activity. */
  .summary.info { color: var(--info); }
  .summary.bad { color: var(--bad); }
  .avatars { display: inline-flex; align-items: center; flex-shrink: 0; }
  /* Each avatar overlaps the one before it, ringed in the row's background. */
  .avatars > :global(.avatar) + :global(.avatar) { margin-left: -6px; }
  .avatars > :global(.avatar) { box-shadow: 0 0 0 2px var(--bg), inset 0 0 0 1px color-mix(in srgb, var(--border-strong) 70%, transparent); }
  .more { margin-left: 4px; color: var(--muted); font: var(--fs-xs) var(--mono); font-variant-numeric: tabular-nums; }
  .attention:not(.expanded) .head { border-color: color-mix(in srgb, var(--warn) 45%, var(--border)); background: color-mix(in srgb, var(--warn) 5%, var(--bg)); }
  .totals { flex-shrink: 0; color: var(--faint); font: var(--fs-xs) var(--mono); font-variant-numeric: tabular-nums; }
  .timer { flex-shrink: 0; color: var(--muted); font: var(--fs-xs) var(--mono); font-variant-numeric: tabular-nums; }
  .group:not(.settled) .timer { color: var(--accent); }
  .caret { color: var(--faint); transition: transform 150ms ease; }
  .expanded .caret { transform: rotate(180deg); }
  .members { display: flex; flex-direction: column; gap: 2px; padding: 6px; border: 1px solid var(--border); border-top: 0; border-radius: 0 0 9px 9px; }
  .member { min-width: 0; margin-left: calc(var(--depth) * 26px); }
  @container (max-width: 600px) { .member { margin-left: calc(var(--depth) * 14px); } }
  @media (prefers-reduced-motion: reduce) { .group, .caret { transition: none; } }
</style>
