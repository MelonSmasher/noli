<script lang="ts">
  import type { ForgeIssuesResponse, ForgeMilestoneFilter } from "@melonsmasher/noli-contracts";
  import { issueFetchLabel } from "$lib/forge-issues";
  import Icon from "../Icon.svelte";
  import MilestoneMark from "./MilestoneMark.svelte";
  import { milestoneDueLabel, milestoneOverdue, milestoneProgress } from "./tasks-browser";

  let { response, state, page, loading, error, onstate, onpage, onrefresh, onopen }: {
    response: ForgeIssuesResponse | null; state: ForgeMilestoneFilter; page: number; loading: boolean; error: string;
    onstate: (state: ForgeMilestoneFilter) => void; onpage: (page: number) => void; onrefresh: () => void; onopen: (title: string) => void;
  } = $props();
  const milestones = $derived(response?.snapshot.data.type === "milestones" ? response.snapshot.data.value : null);
</script>

<section class="milestones" aria-label="Milestones" aria-busy={loading}>
  <div class="milestone-toolbar">
    <div class="segmented" aria-label="Milestone state">{#each ["open", "closed", "all"] as value}<button type="button" aria-pressed={state === value} onclick={() => onstate(value as ForgeMilestoneFilter)}>{value.charAt(0).toUpperCase() + value.slice(1)}</button>{/each}</div>
    <span class="spacer"></span>
    {#if response}<span class:stale={response.snapshot.freshness.state === "stale"} class="freshness" role="status">{issueFetchLabel(response.snapshot)}</span>{/if}
    <button class="btn ghost icon-button" aria-label="Refresh milestones" data-tooltip="Refresh milestones" disabled={loading} onclick={onrefresh}><Icon name="refresh" /></button>
  </div>
  {#if error}<p class="error" role="alert">{error} <button class="btn sm" onclick={onrefresh}>Retry</button></p>{/if}
  {#if loading && !milestones}<p class="muted" role="status">Loading milestones…</p>{/if}
  {#if milestones && !milestones.items.length}<div class="list-empty"><MilestoneMark /><h3>No {state === "all" ? "" : `${state} `}milestones</h3></div>{/if}
  {#if milestones}<ul>
    {#each milestones.items as item (item.milestone.id)}
      {@const milestone = item.milestone}
      {@const overdue = milestoneOverdue(milestone)}
      {@const progress = item.progress ? milestoneProgress(item.progress) : null}
      <li><button class="milestone-row" onclick={() => onopen(milestone.title)} data-tooltip={`Show issues in ${milestone.title}`}>
        <span class="heading"><MilestoneMark /><span class="title">{milestone.title}</span><span class="state" class:closed={milestone.state === "closed"}>{milestone.state === "closed" ? "Closed" : "Open"}</span></span>
        <span class="due" class:overdue>{#if milestone.due_date}{overdue ? "Overdue ·" : "Due"} {milestoneDueLabel(milestone.due_date)}{:else}No due date{/if}</span>
        {#if progress && item.progress}<span class="progress"><span class="bar" role="progressbar" aria-label={`${milestone.title} progress`} aria-valuemin={0} aria-valuemax={item.progress.total} aria-valuenow={item.progress.closed} aria-valuetext={progress.label}><span style={`width:${progress.percent}%`}></span></span><span class="count">{progress.label}</span></span>
        {:else}<span class="count muted">Progress unavailable</span>{/if}
      </button></li>
    {/each}
  </ul>
  {#if page > 1 || milestones.next_page}<nav class="paging" aria-label="Milestone pages"><button class="btn sm" disabled={page <= 1 || loading} onclick={() => onpage(page - 1)}>Previous</button><span>Page {page}</span><button class="btn sm" disabled={!milestones.next_page || loading} onclick={() => { if (milestones.next_page) onpage(milestones.next_page); }}>Next</button></nav>{/if}
  {#if milestones.truncated}<p class="notice">More milestones exist than Noli lists. Open the repository upstream to see them all.</p>{/if}{/if}
</section>

<!-- Colors pass contrast in both bundled appearances (MilestoneList.test.ts): small text uses --text (Evergruv
     light --muted, --bad and --ok are below 4.5:1 on the panel); the progress fill is mixed toward --text for 3:1 on its track. -->
<style>
  .milestones { flex:1 0 auto; padding:0 22px 24px; }
  .milestone-toolbar { display:flex; align-items:center; gap:10px; padding:14px 0; border-bottom:1px solid var(--border); }.spacer { flex:1; }
  .segmented { display:flex; align-items:center; padding:3px; border-radius:var(--radius); background:var(--bg); border:1px solid var(--border); }
  .segmented button { border:0; background:none; border-radius:calc(var(--radius) - 2px); padding:6px 11px; color:var(--muted); font-size:12px; cursor:pointer; white-space:nowrap; }
  .segmented button[aria-pressed="true"] { background:var(--panel-raised); color:var(--text); box-shadow:0 1px 3px color-mix(in srgb,var(--text) 8%,transparent); }
  .freshness,.muted,.count { color:var(--text); font-size:11px; }.icon-button { padding:7px; }
  ul { list-style:none; margin:0; padding:0; }
  .milestone-row { display:grid; grid-template-columns:minmax(0,1fr) minmax(140px,auto) minmax(180px,34%); align-items:center; gap:18px; width:100%; padding:16px 4px; border:0; border-bottom:1px solid color-mix(in srgb,var(--border) 65%,transparent); background:transparent; color:inherit; font:inherit; text-align:left; cursor:pointer; }
  /* Half the theme hover tint keeps --text at 4.5:1 (Evergruv light --panel-hover alone gives 4.45:1). */
  .milestone-row:hover { background:color-mix(in srgb, var(--panel-hover) 50%, var(--panel)); }.milestone-row:focus-visible { outline:2px solid var(--accent); outline-offset:-3px; }
  .heading { display:flex; align-items:center; gap:8px; min-width:0; color:var(--muted); }.title { min-width:0; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; color:var(--text); font-size:13px; font-weight:500; }
  .state { flex-shrink:0; border-radius:20px; padding:2px 8px; font-size:10px; color:var(--text); border:1px solid color-mix(in srgb, var(--ok) 40%, var(--text)); }.state.closed { border-color:var(--border-strong); }
  .due { font-size:11px; color:var(--text); white-space:nowrap; }.due.overdue { font-weight:600; }
  /* Decorative only: the word "Overdue" carries the meaning. */
  .due.overdue::before { content:""; display:inline-block; width:6px; height:6px; margin-right:6px; border-radius:50%; background:var(--bad); vertical-align:middle; }
  .progress { display:flex; align-items:center; gap:10px; min-width:0; }.bar { flex:1; height:6px; min-width:60px; border-radius:3px; background:var(--bg); border:1px solid var(--border); overflow:hidden; }.bar > span { display:block; height:100%; background:color-mix(in srgb, var(--ok) 40%, var(--text)); }.count { white-space:nowrap; font-variant-numeric:tabular-nums; }
  .list-empty { display:flex; flex-direction:column; align-items:center; padding:50px 20px; color:var(--muted); }.list-empty h3 { font-size:13px; color:var(--text); }
  .paging { display:flex; justify-content:space-between; align-items:center; padding:14px 4px; font-size:11px; color:var(--text); }.notice { font-size:11px; color:var(--text); }.error { color:var(--bad); font-size:12px; }
  button:focus-visible { outline:2px solid var(--accent); outline-offset:3px; }
  @container tasks (max-width:760px) { .milestones { padding:0 16px 20px; }.milestone-row { grid-template-columns:1fr; gap:8px; } }
</style>
