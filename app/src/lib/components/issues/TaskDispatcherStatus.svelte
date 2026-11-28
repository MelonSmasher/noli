<script lang="ts">
  import { clientCall } from "$lib/api";
  import { store } from "$lib/store.svelte";
  import { issueHandleKey, issueNumber } from "$lib/forge-issues";
  import type { ForgeIssue, ForgeResourceHandle, TaskDispatcherSnapshot, TaskDispatchState } from "@melonsmasher/noli-contracts";
  import Icon from "../Icon.svelte";

  let { machineId, projectId, knownIssues = [], onissue }: { machineId: string; projectId: string; knownIssues?: ForgeIssue[]; onissue: (handle: ForgeResourceHandle, attemptId: string | null) => void } = $props();
  let snapshot = $state<TaskDispatcherSnapshot | null>(null);
  let error = $state("");
  let busy = $state(false);
  let revision = $state(0);
  const connected = $derived(store.isConnected(machineId));
  const server = $derived(store.servers[machineId]);
  const publication = $derived(server?.info?.forges);
  const sourceStamp = $derived(JSON.stringify([machineId, projectId, server?.generation, server?.info?.server_id, publication, connected]));
  const source = $derived({ server, publication, stamp: sourceStamp });
  let mounted = true;
  $effect(() => () => { mounted = false; });
  function currentSource(captured: typeof source) { return mounted && connected && captured === source; }
  const labels: Record<TaskDispatchState, string> = {
    ineligible: "Not eligible", eligible: "Ready to start", waiting_for_dependency: "Waiting for dependency",
    waiting_for_capacity: "Waiting for capacity", waiting_for_budget: "Waiting for budget", admitting: "Starting",
    running: "Running", waiting_for_review: "Waiting for review", waiting_for_ci: "Waiting for CI",
    waiting_for_input: "Waiting for input", ready_to_merge: "Ready to merge", retryable_error: "Waiting to retry",
    reconciliation_required: "Needs reconciliation", stopped: "Stopped", completed: "Completed",
  };
  const visible = $derived(snapshot?.items.filter(item => item.state !== "ineligible") ?? []);
  /**
   * Pause/resume own the snapshot while in flight: a read answered meanwhile, or
   * started before a control finished, may predate it and is discarded. The
   * control's own reply is the authoritative snapshot.
   */
  let controlSeq = 0;
  let controlling: typeof source | null = null;
  $effect(() => {
    source; revision; store.preferences[machineId]?.revision; store.servers[machineId]?.projects[projectId]?.revision;
    if (!connected) return;
    const current = source;
    const controls = controlSeq;
    const owned = () => active && currentSource(current) && controls === controlSeq && controlling !== current;
    let active = true;
    void clientCall(machineId, { command: "tasks.dispatcher", project_id: projectId }).then(({ result }) => {
      if (owned()) { snapshot = result; error = ""; }
    }).catch(cause => { if (owned()) error = cause instanceof Error ? cause.message : String(cause); });
    return () => { active = false; };
  });
  $effect.pre(() => { source; snapshot = null; error = ""; busy = false; });

  /** Pause/resume shows its result at once; the reply replaces it and a failure restores the previous state with its error.
   * The controls stay disabled meanwhile: resume is fenced by the epoch only the reply supplies. */
  async function control(stop: boolean) {
    if (!snapshot || busy || !connected || !mounted) return;
    const current = source;
    const previous = $state.snapshot(snapshot);
    busy = true; error = "";
    controlSeq += 1;
    controlling = current;
    snapshot = { ...previous, stopped: stop };
    try {
      const response = stop
        ? await clientCall(machineId, { command: "tasks.dispatcher_stop", project_id: projectId })
        : await clientCall(machineId, { command: "tasks.dispatcher_resume", project_id: projectId, expected_epoch: previous.epoch });
      if (currentSource(current)) snapshot = response.result;
    } catch (cause) {
      if (currentSource(current)) {
        if (snapshot?.stopped === stop && snapshot.epoch === previous.epoch) snapshot = previous;
        error = cause instanceof Error ? cause.message : String(cause);
      }
    }
    finally {
      if (controlling === current) controlling = null;
      if (currentSource(current)) { controlSeq += 1; busy = false; }
    }
  }
</script>

<!-- Idle and enabled is already shown by the toolbar's automatic-start chip; this bar appears only for activity or problems. -->
{#if snapshot && (snapshot.stopped || visible.length || snapshot.error) || error}
  <details class="dispatcher-status" open={!!error || !!snapshot?.error || !!snapshot?.stopped || visible.some(item => item.state === "ready_to_merge" || item.state === "reconciliation_required" || item.state === "waiting_for_input")}>
    <summary><span class="activity-dot" class:paused={snapshot?.stopped}></span><span>{snapshot?.stopped ? "Automatic start paused" : visible.length ? `${visible.length} ${visible.length === 1 ? "issue" : "issues"} in progress` : "Automatic start needs attention"}</span><Icon name="chevron" /></summary>
    <section aria-label="Automatic Start status">
    <div class="status-toolbar">
      <button class="btn ghost sm" type="button" disabled={!connected || busy} onclick={() => revision++}><Icon name="refresh" />Refresh status</button>
      {#if snapshot?.stopped}
        <button class="btn sm" type="button" disabled={!connected || busy || !snapshot.enabled} onclick={() => void control(false)}>Resume automatic Start</button>
      {:else if snapshot}
        <button class="btn sm" type="button" disabled={!connected || busy} onclick={() => void control(true)}>Pause automatic Start</button>
      {/if}
    </div>
    {#if error}<p class="error" role="alert">{error}</p>{/if}
    {#if snapshot?.error}<p class="error" role="status">{snapshot.error}</p>{/if}
    {#if visible.length}
      <ul>
        {#each visible as item (`${item.issue.origin}/${item.issue.account}/${item.issue.repository.provider}/${JSON.stringify(item.issue.resource)}`)}
          {@const title = knownIssues.find(issue => issueHandleKey(issue.handle) === issueHandleKey(item.issue))?.title}
          <li data-state={item.state} data-attempt-id={item.attempt_id ?? undefined}><button class="issue-link" disabled={!connected || busy} onclick={() => onissue(item.issue, item.state === "ready_to_merge" ? item.attempt_id ?? null : null)}><span>#{issueNumber(item.issue)}{title ? ` ${title}` : " Issue"}</span><span class:attention={item.state === "ready_to_merge" || item.state === "reconciliation_required" || item.state === "waiting_for_input"}>{labels[item.state]}{item.state === "ready_to_merge" ? ", open review" : ""}</span></button>{#if item.detail}<small>{item.detail}</small>{/if}</li>
        {/each}
      </ul>
    {/if}
    {#if snapshot?.truncated}<p class="muted">Showing the first 256 issues.</p>{/if}
    {#if visible.some(item => item.state === "ready_to_merge")}<p class="muted">Ready to merge needs your attention. Noli will not merge or close it automatically.</p>{/if}
    {#if visible.some(item => item.state === "reconciliation_required")}<p class="muted">Unconfirmed work keeps its reservation. Open the issue to inspect its attempt before retrying.</p>{/if}
    </section>
  </details>
{/if}

<style>
  .dispatcher-status { flex-shrink:0; margin:10px 22px 0; border:1px solid var(--border); border-radius:var(--radius); font-size:11px; background:var(--bg); }
  summary { display:flex; align-items:center; gap:8px; padding:9px 12px; cursor:pointer; color:var(--muted); list-style:none; } summary::-webkit-details-marker { display:none; } summary :global(svg) { width:10px; height:10px; margin-left:auto; }.activity-dot { height:5px; width:5px; border-radius:50%; background:var(--ok); }.activity-dot.paused { background:var(--warn); }
  section { padding:0 12px 8px; }.status-toolbar { display:flex; flex-wrap:wrap; align-items:center; gap:8px; padding-top:5px; border-top:1px solid var(--border); }
  ul { list-style:none; padding:0; margin:6px 0; max-height:220px; overflow:auto; } li { padding:5px 0; border-bottom:1px solid var(--border); } li:last-child { border:0; }
  .issue-link { display:flex; align-items:center; justify-content:space-between; gap:12px; width:100%; border:0; background:none; padding:5px 0; text-align:left; font:inherit; color:inherit; cursor:pointer; }.issue-link span { overflow-wrap:anywhere; min-width:0; }.issue-link span:last-child { text-align:right; flex-shrink:0; font-size:10px; }
  .issue-link:focus-visible,summary:focus-visible { outline:2px solid var(--accent); outline-offset:2px; } li span:last-of-type { color:var(--muted); } li span.attention { color:var(--accent); }
  small { color:var(--muted); overflow-wrap:anywhere; font-size:10px; } p { max-width:70ch; font-size:10px; color:var(--muted); }.error { color:var(--bad); }
  @container tasks (max-width:760px) { .dispatcher-status { margin-inline:16px; }.issue-link { align-items:flex-start; }.issue-link span:last-child { max-width:45%; flex-shrink:1; } }
</style>
