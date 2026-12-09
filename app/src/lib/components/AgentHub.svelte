<script lang="ts">
  import { onMount } from "svelte";
  import type { SubagentInfo } from "@melonsmasher/noli-contracts";
  import { subagents } from "$lib/subagents.svelte";
  import { heldWhileHidden, provideSurfaceVisibility } from "$lib/surface";
  import { agentStatus, agentTotals, agentTree, isActive, agentActivity, agentName, statusLabel, formatDuration } from "@melonsmasher/noli-presentation/timeline";
  import { compactNumber, tokens, totalTokens } from "@melonsmasher/noli-presentation/metrics";
  import { modelIdentity } from "@melonsmasher/noli-presentation/brand";
  import { store } from "$lib/store.svelte";
  import { gatewayFor } from "$lib/gateway.svelte";
  import Icon from "./Icon.svelte";
  import ProviderMark from "./gateway/ProviderMark.svelte";
  import SubagentAvatar from "./SubagentAvatar.svelte";
  import StateMessage from "./loading/StateMessage.svelte";

  // Roster counters stay local; conversation token totals come from the Gateway ledger.
  let { onclose, visible = true }: { onclose: () => void; visible?: boolean } = $props();
  provideSurfaceVisibility(() => visible);
  let hub = $state<HTMLElement | null>(null);
  let query = $state("");
  let grouping = $state<"flat" | "parent">("flat");
  onMount(() => { hub?.focus({ preventScroll: true }); });

  // The roster is immutable and keeps unchanged rows' identities, so a progress
  // event re-renders only the agents it changed. Never snapshot it: that clones
  // every agent on every event.
  const present = heldWhileHidden<{ all: SubagentInfo[]; rootLive: boolean }>(() => visible);
  const observation = $derived(present(() => ({ all: subagents.all, rootLive: subagents.rootLive })));
  const all = $derived(observation.all);
  // Its own boolean signal: rows must not re-derive because `observation` was rebuilt.
  const rootLive = $derived(observation.rootLive);
  const byId = $derived(new Map(all.map(agent => [agent.id, agent])));
  const agents = $derived(all.filter(agent => agent.kind !== "main"));
  const running = $derived(agents.filter(agent => isActive(agentStatus(agent, rootLive))));
  const totals = $derived(agentTotals(agents));
  $effect(() => store.open ? gatewayFor(store.open.machineId).watch() : undefined);
  const ledger = $derived(store.open ? gatewayFor(store.open.machineId).live?.threads.find(thread => thread.thread_id === store.open?.id)?.totals ?? null : null);
  const ledgerTokens = $derived(ledger ? totalTokens(ledger) : null);
  const needle = $derived(query.trim().toLowerCase());
  function matches(agent: SubagentInfo): boolean {
    if (!needle) return true;
    const parent = agent.parent_id ? byId.get(agent.parent_id) : undefined;
    return [agent.agent, agent.id, agent.task, agent.description, agent.model, agent.last_intent, agent.current_tool, agentStatus(agent, rootLive), parent?.agent]
      .some(value => value?.toLowerCase().includes(needle));
  }
  const filtered = $derived(agents.filter(matches));
  // Rows are the agents themselves, so each block items keep their identity and a
  // progress event re-renders only the agents it changed. Depth lives beside them.
  const tree = $derived(grouping === "parent" ? agentTree(agents) : null);
  const depths = $derived(new Map(tree?.map(row => [row.agent.id, row.depth])));
  const rows = $derived.by(() => {
    if (!tree) return filtered;
    const keep = new Set(filtered.map(agent => agent.id));
    return tree.flatMap(row => keep.has(row.agent.id) ? [row.agent] : []);
  });
  const runningRows = $derived(rows.filter(agent => isActive(agentStatus(agent, rootLive))));
  const finishedRows = $derived(rows.filter(agent => !isActive(agentStatus(agent, rootLive))).sort((a, b) => Number(failed(b)) - Number(failed(a))));
  function failed(agent: SubagentInfo) {
    const status = agentStatus(agent, rootLive);
    return status === "failed" || status === "stopped";
  }
  function outcome(agent: SubagentInfo) {
    // report() only consults already available reports/history; never fetch each row.
    // The section and status dot already say it finished; only failures name their status.
    const activity = agentActivity(agent, subagents.report(agent.id), rootLive);
    if (!failed(agent)) return activity;
    const label = statusLabel(agentStatus(agent, rootLive));
    return activity ? `${label}: ${activity}` : label;
  }
  function parentName(agent: SubagentInfo) {
    const parent = agent.parent_id ? byId.get(agent.parent_id) : undefined;
    return parent && parent.kind !== "main" ? agentName(parent) : "Main";
  }
  // The tree shows who started each agent, so the column only appears in the flat list.
  const columns = $derived(grouping === "flat" ? 8 : 7);

  // Lane-coordination threads list 1,000+ agents. Only rows near the viewport are
  // mounted: painting every row on each roster event made the page lag. Each row is
  // one line, so a spacer of `rows × pitch` stands in for the unmounted ones.
  const OVERSCAN = 10;
  let scroller = $state<HTMLElement | null>(null);
  let runningHead = $state<HTMLElement | null>(null);
  let finishedHead = $state<HTMLElement | null>(null);
  let view = $state({ top: 0, height: 900, pitch: 50, running: 0, finished: 0 });
  let frame = 0;
  function measure() {
    frame = 0;
    const el = scroller;
    if (!el || !el.clientHeight) return;
    const origin = el.getBoundingClientRect().top - el.scrollTop;
    // Consecutive rows of one section give the exact pitch, borders included.
    let pitch = view.pitch;
    for (const body of el.querySelectorAll("tbody")) {
      const rows = body.querySelectorAll("tr[data-agent-id]");
      if (rows.length > 1) { pitch = (rows[rows.length - 1]!.getBoundingClientRect().top - rows[0]!.getBoundingClientRect().top) / (rows.length - 1); break; }
    }
    const next = { top: el.scrollTop, height: el.clientHeight, pitch,
      running: runningHead ? runningHead.getBoundingClientRect().bottom - origin : 0,
      finished: finishedHead ? finishedHead.getBoundingClientRect().bottom - origin : 0 };
    if (Object.entries(next).some(([key, value]) => Math.abs(view[key as keyof typeof view] - value) > 0.5)) view = next;
  }
  function schedule() { if (!frame) frame = requestAnimationFrame(measure); }
  $effect(() => {
    const el = scroller;
    if (!el) return;
    el.addEventListener("scroll", schedule, { passive: true });
    const resize = new ResizeObserver(schedule);
    resize.observe(el);
    return () => { el.removeEventListener("scroll", schedule); resize.disconnect(); cancelAnimationFrame(frame); frame = 0; };
  });
  // Section headings move when counts, the filter note or grouping change.
  $effect(() => { void [runningRows.length, finishedRows.length, needle, grouping]; schedule(); });
  function windowed(count: number, top: number) {
    const start = Math.min(count, Math.max(0, Math.floor((view.top - top) / view.pitch) - OVERSCAN));
    return { start, end: Math.min(count, Math.max(start, Math.ceil((view.top + view.height - top) / view.pitch) + OVERSCAN)) };
  }
  const runningWindow = $derived(windowed(runningRows.length, view.running));
  const finishedWindow = $derived(windowed(finishedRows.length, view.finished));
  function keydown(event: KeyboardEvent) {
    if (event.defaultPrevented || event.isComposing || event.key !== "Escape" || hub?.closest("[hidden]")) return;
    if (event.target instanceof Element && event.target.closest("dialog, [role=\"dialog\"], [role=\"alertdialog\"], select")) return;
    if (event.target instanceof HTMLInputElement && event.target.value) { event.target.value = ""; query = ""; return; }
    event.preventDefault();
    event.stopPropagation();
    onclose();
  }
</script>

<svelte:window onkeydown={keydown} />

{#snippet agentRows(sectionRows: SubagentInfo[], range: { start: number; end: number })}
  {#if range.start}<tr class="spacer" aria-hidden="true"><td colspan={columns} style:height="{range.start * view.pitch}px"></td></tr>{/if}
  {#each sectionRows.slice(range.start, range.end) as agent (agent.id)}
    {@const status = agentStatus(agent, rootLive)}
    {@const active = isActive(status)}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex a11y_no_noninteractive_element_interactions (A whole comparison row opens the agent, with equivalent keyboard activation.) -->
    <tr tabindex="0" aria-label={`Open ${agentName(agent)}`} data-agent-id={agent.id}
      onclick={() => subagents.open(agent.id)} onkeydown={(event) => { if (event.key === "Enter" || event.key === " ") { event.preventDefault(); subagents.open(agent.id); } }}>
      <td class="status-cell"><span class="status-dot" class:active class:failed={failed(agent)} class:finished={status === "done"} role="img" aria-label={statusLabel(status)}></span></td>
      <th scope="row"><div class="identity" style:--depth={depths.get(agent.id) ?? 0}><SubagentAvatar {agent} size={25} status={null} /><span class="agent-name">{agentName(agent)}</span>{#if agent.model}{@const model = modelIdentity({ id: agent.model })}<span class="model" data-tooltip={agent.model}>{#if model.mark}<ProviderMark provider={model.mark} size={13} bare />{/if}<span class="model-label">{model.short}</span></span>{/if}</div></th>
      <td class="doing" class:failed={failed(agent)}>{#if active}{#if agent.current_tool}<code>{agent.current_tool}</code>{/if}<span>{agentActivity(agent, null, rootLive)}</span>{:else}<span>{outcome(agent)}</span>{/if}</td>
      {#if grouping === "flat"}<td class="parent">{parentName(agent)}</td>{/if}
      <td class="number">{compactNumber(agent.tool_count)}</td>
      <td class="number">{compactNumber(agent.tokens)}</td>
      <td class="number elapsed">{formatDuration(agent.duration_ms)}</td>
      <td class="row-caret" aria-hidden="true">›</td>
    </tr>
  {/each}
  {#if range.end < sectionRows.length}<tr class="spacer" aria-hidden="true"><td colspan={columns} style:height="{(sectionRows.length - range.end) * view.pitch}px"></td></tr>{/if}
{/snippet}

<section id="agent-workspace" class="agent-hub" bind:this={hub} tabindex="-1" aria-label="Agents" hidden={!visible}>
  {#if subagents.error}<StateMessage failed title="Could not load agents" detail={subagents.error} />{/if}
  {#if subagents.readonlyReason}<p class="banner">{subagents.readonlyReason}</p>{/if}
  <div class="page-body" bind:this={scroller}>
    <div class="toolbar">
      <p class="summary" aria-label="Recorded agent totals"><strong>{agents.length} {agents.length === 1 ? "agent" : "agents"}</strong><span class="running-count"><span class="status-dot active" aria-hidden="true"></span>{running.length} running</span><span>{agents.length - running.length} finished</span><span>{compactNumber(totals.tools)} tool calls</span><span>{ledgerTokens ? tokens(ledgerTokens) : "—"} tokens</span><span>{formatDuration(totals.duration)} agent time</span></p>
      <label class="search"><Icon name="search" size={15} /><input type="search" bind:value={query} placeholder="Find an agent or task…" aria-label="Filter agents" /></label>
      <div class="toggle" role="group" aria-label="Roster grouping">
        <button type="button" aria-pressed={grouping === "flat"} onclick={() => { grouping = "flat"; }}><Icon name="list" size={14} />Flat</button>
        <button type="button" aria-pressed={grouping === "parent"} onclick={() => { grouping = "parent"; }}><Icon name="branch" size={14} />By parent</button>
      </div>
    </div>
    {#if query && rows.length}<p class="note" role="status">{filtered.length} of {agents.length} match</p>{/if}
    {#if !rows.length}
      <StateMessage title={query ? "No matching agents" : "No agents observed yet"}>
        {#snippet actions()}{#if query}<button type="button" class="btn ghost" onclick={() => { query = ""; }}>Show all agents</button>{/if}{/snippet}
      </StateMessage>
    {:else}
      <div class="table-scroll">
        <table aria-label="Agents">
          <colgroup><col class="status-col" /><col class="identity-col" /><col class="doing-col" />{#if grouping === "flat"}<col class="parent-col" />{/if}<col /><col /><col /><col /></colgroup>
          <thead><tr><th scope="col"><span class="visually-hidden">Status</span></th><th scope="col">Agent</th><th scope="col">Doing now</th>{#if grouping === "flat"}<th scope="col">Started by</th>{/if}<th scope="col">Tools</th><th scope="col">Tokens</th><th scope="col">Elapsed</th><th scope="col"><span class="visually-hidden">Open</span></th></tr></thead>
          <tbody aria-label="Running"><tr class="section-row" bind:this={runningHead}><th colspan={columns} scope="colgroup">Running <span>{runningRows.length}</span></th></tr>{@render agentRows(runningRows, runningWindow)}{#if !runningRows.length}<tr class="section-empty"><td colspan={columns}>No running agents</td></tr>{/if}</tbody>
          <tbody aria-label="Finished"><tr class="section-row" bind:this={finishedHead}><th colspan={columns} scope="colgroup">Finished <span>{finishedRows.length}</span></th></tr>{@render agentRows(finishedRows, finishedWindow)}{#if !finishedRows.length}<tr class="section-empty"><td colspan={columns}>No finished agents</td></tr>{/if}</tbody>
        </table>
      </div>
    {/if}
  </div>
</section>

<style>
  .agent-hub { display: flex; flex: 1; flex-direction: column; min-width: 0; min-height: 0; overflow: hidden; background: var(--bg); outline: none; container-type: inline-size; }
  .agent-hub[hidden] { display: none; }
  .banner { margin: 0; padding: 8px 16px; border-bottom: 1px solid var(--border); color: var(--muted); font-size: var(--fs-sm); }
  .toolbar { display: flex; flex-wrap: wrap; gap: 14px; align-items: center; margin-bottom: 16px; }
  .summary { display: flex; flex: 1 1 auto; flex-wrap: wrap; align-items: center; gap: 8px 20px; margin: 0; color: var(--muted); font-size: var(--fs-sm); font-variant-numeric: tabular-nums; }
  .summary strong { color: var(--text); font-size: var(--fs-lg); font-weight: 600; }
  .running-count { display: inline-flex; align-items: center; gap: 8px; color: var(--text-2); }
  .search { display: flex; align-items: center; gap: 8px; color: var(--muted); min-width: 175px; height: 30px; border: 1px solid var(--border); border-radius: var(--radius); padding: 0 10px; background: var(--panel); }
  .search:focus-within { border-color: var(--accent); }
  .search input { border: 0; outline: none; background: transparent; min-width: 0; width: 100%; font-size: var(--fs-sm); color: var(--text); }
  .toggle { display: flex; gap: 2px; padding: 3px; border: 1px solid var(--border); border-radius: var(--radius); flex-shrink: 0; }
  .toggle button { display: flex; align-items: center; gap: 6px; min-height: 24px; padding: 2px 9px; border: 0; background: transparent; border-radius: var(--radius-sm); color: var(--muted); font-size: var(--fs-xs); cursor: pointer; }
  .toggle button[aria-pressed="true"] { color: var(--text); background: var(--panel-active); }
  .toggle button:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }
  .note { color: var(--muted); font-size: var(--fs-xs); margin: 0 0 10px; }
  .table-scroll { overflow-x: auto; }
  table { width: 100%; min-width: 760px; border-collapse: collapse; table-layout: fixed; font-size: var(--fs-sm); }
  .status-col { width: 28px; } .identity-col { width: 29%; } .doing-col { width: 35%; } .parent-col { width: 11%; }
  col:nth-last-child(4), col:nth-last-child(3) { width: 65px; } col:nth-last-child(2) { width: 78px; } col:last-child { width: 22px; }
  th, td { padding: 12px 10px; text-align: left; border-bottom: 1px solid var(--border); font-weight: 400; }
  thead th { padding-block: 8px; color: var(--muted); font-size: var(--fs-xs); }
  tbody tr[tabindex] { cursor: pointer; }
  tbody tr[tabindex]:hover { background: var(--panel-hover); }
  tbody tr[tabindex]:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .identity { display: flex; align-items: center; gap: 10px; padding-left: calc(var(--depth) * 22px); min-width: 0; }
  .agent-name { min-width: 0; color: var(--text); font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .model { display: inline-flex; align-items: center; gap: 5px; flex: 0 1 auto; min-width: 0; max-width: 50%; color: var(--muted); font-size: var(--fs-xs); white-space: nowrap; }
  .model-label { overflow: hidden; text-overflow: ellipsis; }
  .doing { color: var(--text-2); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .doing code { margin-right: 10px; font: var(--fs-xs) var(--mono); }
  .doing.failed { color: var(--bad); }
  .parent, .elapsed, .row-caret { color: var(--muted); }
  .parent { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .number { font-variant-numeric: tabular-nums; white-space: nowrap; }
  .status-dot { display: inline-block; width: 7px; height: 7px; border-radius: 50%; background: var(--faint); flex-shrink: 0; }
  .status-dot.active { background: var(--accent-strong); box-shadow: 0 0 0 3px var(--accent-soft); }
  .status-dot.finished { background: var(--ok); }
  .status-dot.failed { background: var(--bad); }
  .section-row th { padding: 22px 10px 9px; border-bottom: 0; color: var(--text-2); font-size: var(--fs-sm); font-weight: 500; }
  .section-row span { margin-left: 6px; color: var(--muted); font-variant-numeric: tabular-nums; }
  .section-empty td { color: var(--muted); }
  .spacer td { padding: 0; border: 0; }
  @container (max-width: 1100px) { .summary { flex-basis: 100%; } .search { flex: 1; } }
  @container (max-width: 800px) { .model { display: none; } }
</style>
