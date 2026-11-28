<script lang="ts">
  import { tick, untrack } from "svelte";
  import { clientCall, openLink } from "$lib/api";
  import { store } from "$lib/store.svelte";
  import { ciIdentity, ciSelection, ciState, ciTone, type ForgeCiExplorerProps, type ForgeCiSelection } from "$lib/forge-ci";
  import type { ForgeCiResponse, ForgeCiRun, ForgeCiJob } from "@melonsmasher/noli-contracts";
  import ForgeCiDataPanel from "./ForgeCiDataPanel.svelte";
  import ForgeCiControls from "./ForgeCiControls.svelte";
  import StatusGlyph from "./StatusGlyph.svelte";
  import { ciStatus } from "@melonsmasher/noli-presentation/timeline";

  let { context, onselect, onresource, onprepared }: ForgeCiExplorerProps = $props();
  let response = $state<ForgeCiResponse | null>(null);
  let selection = $state(ciSelection());
  let includeRetried = $state(false);
  let busy = $state(false);
  let error = $state("");
  let refInput = $state("");
  let attemptInput = $state(1);
  let generation = 0;
  let expandedJobs = $state<Record<string, boolean>>({});
  const connected = $derived(store.isConnected(context.machineId));
  const authorityPublication = $derived(store.servers[context.machineId]?.info?.forges);
  const thread = $derived(context.owner.type === "thread" ? store.open : null);
  const ownerAvailable = $derived(context.owner.type !== "thread" || thread?.machineId === context.machineId
    && thread.id === context.owner.thread_id && !store.openReadOnly && !store.viewingSuperseded && !store.closing);
  const ownerStamp = $derived(JSON.stringify([context.machineId, context.owner, context.selection,
    store.servers[context.machineId]?.generation, store.servers[context.machineId]?.info?.server_id,
    store.servers[context.machineId]?.info?.forges,
    context.owner.type === "thread" ? [store.openSummary?.binding_id, store.workspaceGit?.head, store.workspaceGit?.target] : null, ownerAvailable]));
  const authority = $derived({ server: store.servers[context.machineId], publication: authorityPublication,
    context, owner: context.owner, thread, stamp: ownerStamp });
  const observation = $derived(response?.observation);
  const inspectionContext = $derived({ ...context, selection: observation?.selection ?? selection });
  const run = $derived(observation?.selected_run);
  const historical = $derived(!!run && run.attempt != null && run.attempt !== run.latest_attempt);
  const externalChecks = $derived(observation?.checks.filter(check => check.ci_job === false) ?? []);
  const workflowChecks = $derived(observation?.checks.filter(check => check.ci_job === true) ?? []);
  const unclassifiedChecks = $derived(observation?.checks.filter(check => check.ci_job == null) ?? []);
  const stages = $derived.by(() => {
    const grouped = new Map<string, ForgeCiJob[]>();
    for (const job of observation?.jobs ?? []) {
      const stage = job.stage ?? "Jobs";
      const group = grouped.get(stage);
      if (group) group.push(job); else grouped.set(stage, [job]);
    }
    return [...grouped].map(([name, jobs]) => ({ name, jobs }));
  });
  const github = $derived(response?.context.repository.id.provider === "github");

  $effect.pre(() => {
    authority;
    const online = connected;
    generation++; response = null; error = ""; busy = false;
    expandedJobs = {};
    selection = ciSelection(context.selection);
    includeRetried = false;
    refInput = context.selection?.sha ?? context.selection?.git_ref ?? "";
    if (online && ownerAvailable) untrack(() => { void load(false); });
    return () => { generation++; };
  });

  async function load(offline: boolean, next = selection) {
    const token = ++generation;
    const owner = authority;
    const machine = context.machineId;
    const publication = authorityPublication;
    response = null; error = "";
    expandedJobs = {};
    if (!connected || !ownerAvailable) { busy = false; return; }
    busy = true;
    try {
      const { result } = await clientCall(machine, { command: "forge.ci", owner: context.owner, request: { selection: next, include_retried: includeRetried, offline } });
      if (token !== generation || owner !== authority || publication !== authorityPublication || !connected || !ownerAvailable) return;
      response = result;
      selection = next;
      attemptInput = result.observation.selected_run?.attempt ?? 1;
    } catch (cause) {
      if (token === generation && owner === authority && publication === authorityPublication && connected && ownerAvailable) error = cause instanceof Error ? cause.message : "Could not read CI.";
    } finally {
      if (token === generation && owner === authority && publication === authorityPublication && connected && ownerAvailable) busy = false;
    }
  }
  function refreshAfterAction() { void load(false); }
  async function select(next: ForgeCiSelection) {
    if (!connected || !ownerAvailable) return;
    const before = generation;
    selection = ciSelection(next);
    onselect?.(selection);
    await tick();
    if (before === generation && connected && ownerAvailable) void load(false, selection);
  }
  function selectRun(value: ForgeCiRun) {
    select({ review: selection.review, sha: value.sha, git_ref: value.git_ref, run: value.handle });
  }
  async function openSource(url: string) {
    if (!connected || !ownerAvailable) return;
    const captured = authority;
    const epoch = generation;
    try { await openLink(url); }
    catch (cause) { if (epoch === generation && captured === authority && connected && ownerAvailable) error = cause instanceof Error ? cause.message : "Could not open the source."; }
  }
</script>

<!-- The timeline's status glyphs (#315), beside the forge's own state words. -->
{#snippet ciStateText(status: string, conclusion?: string | null)}
  <span class="ci-state {ciTone(status, conclusion)}"><StatusGlyph status={ciStatus(status, conclusion)} label={ciState(status, conclusion)} />{ciState(status, conclusion)}</span>
{/snippet}

<section class="ci-explorer" aria-label="CI explorer" aria-busy={busy}>
  <div class="ci-toolbar" aria-label="CI toolbar">
  <form class="ci-inspection" onsubmit={event => { event.preventDefault(); const value = refInput.trim(); select(/^(?:[a-f\d]{40}|[a-f\d]{64})$/i.test(value) ? { sha: value.toLowerCase() } : { git_ref: value || null }); }}>
    <label class="ci-source">Commit or ref<input aria-label="CI commit or ref" bind:value={refInput} placeholder="All repository runs" /></label>
    <button class="btn sm" type="submit" disabled={busy || !connected}>Inspect</button>
    <button class="btn ghost sm" type="button" disabled={busy || !connected} onclick={() => load(false)}>Refresh</button>
    <button class="btn ghost sm" type="button" disabled={busy || !connected} onclick={() => load(true)}>Cached</button>
  </form>
    {#if response && observation}<ForgeCiControls context={inspectionContext} partition={response.context} freshness={response.freshness} onchanged={refreshAfterAction} {onprepared} />{/if}
  </div>
  {#if !connected}<p role="status">Connect this machine to inspect CI.</p>{/if}
  {#if busy}<p role="status">Loading CI…</p>{/if}
  {#if error}<p class="failure" role="alert">{error}</p>{/if}
  {#if response && observation}
    <div class="ci-freshness" role="status">
      {response.freshness.state === "fresh" ? "Checked" : "Cached, not current"} {new Date(response.fetched_ms).toLocaleString()}
      {#if !observation.complete}<span>Incomplete collection</span>{/if}
    </div>
    <div class="ci-layout">
      <nav class="ci-runs" aria-label="Workflow runs and pipelines">
        {#each observation.runs as item (ciIdentity(item.handle))}
          <button class="ci-run" class:selected={run && ciIdentity(run.handle) === ciIdentity(item.handle)} type="button" aria-current={run && ciIdentity(run.handle) === ciIdentity(item.handle) ? "true" : undefined} onclick={() => selectRun(item)}>
            <strong>{item.name}</strong>{@render ciStateText(item.status, item.conclusion)}
            <small>{item.git_ref} <code>{item.sha.slice(0, 10)}</code></small>
            {#if item.event}<small>{item.event}</small>{/if}
          </button>
        {:else}<p>No runs in this selection.</p>{/each}
      </nav>
      <div class="ci-detail">
        {#if run}
          <header class="ci-run-head">
            <h3>{run.name}</h3>
            {@render ciStateText(run.status, run.conclusion)}
            <button class="btn ghost sm" type="button" onclick={() => openSource(run.handle.web_url)}>Open source</button>
            {#if onresource}<button class="btn ghost sm" type="button" onclick={() => onresource?.(run.handle)}>Inspect resource</button>{/if}
            <ForgeCiControls context={inspectionContext} partition={response.context} {run} freshness={response.freshness} onchanged={refreshAfterAction} {onprepared} />
          </header>
          <dl class="ci-source-info"><dt>Commit</dt><dd><code>{run.sha}</code></dd><dt>Ref</dt><dd>{run.git_ref || "No branch"}</dd><dt>Event</dt><dd>{run.event || "Not reported"}</dd>{#if observation.review_head_sha && observation.review_head_sha !== run.sha}<dt>Review head</dt><dd><code>{observation.review_head_sha}</code></dd>{/if}</dl>
          {#if !github && run.status === "manual" && observation.jobs.some(job => job.status === "manual" && !job.allow_failure)}<p class="pending">Blocked by a manual job</p>{/if}
          {#if run.referenced_workflows.length}
            <section class="ci-stage" aria-label="Reusable workflows"><h4>Reusable workflows</h4>
              {#each run.referenced_workflows as workflow}<p><code>{workflow.path}</code> · <code>{workflow.sha}</code>{#if workflow.git_ref} · {workflow.git_ref}{/if}</p>{/each}
            </section>
          {/if}
          {#if github && run.attempt != null}
            <form class="ci-attempt" onsubmit={event => { event.preventDefault(); select({ ...selection, sha: run!.sha, git_ref: run!.git_ref, run: run!.handle, attempt: attemptInput }); }}>
              <label>Attempt <input type="number" min="1" max={run.latest_attempt ?? run.attempt} step="1" bind:value={attemptInput} required /></label>
              <button class="btn ghost sm" type="submit" disabled={busy}>Inspect attempt</button>
              {#if historical}<button class="btn ghost sm" type="button" disabled={busy} onclick={() => select({ ...selection, attempt: null })}>Latest attempt</button>{/if}
              <span class:historical>{historical ? `Historical attempt ${run.attempt}. Latest observed: ${run.latest_attempt}.` : `Latest observed attempt ${run.attempt}`}</span>
            </form>
          {:else if !github}
            <label class="ci-retried"><input type="checkbox" checked={includeRetried} onchange={event => { includeRetried = event.currentTarget.checked; void load(false); }} />Show retried jobs</label>
          {/if}
          {#each stages as stage (stage.name)}
            <section class="ci-stage" aria-label={stage.name}>
              <h4>{stage.name}</h4>
              {#each stage.jobs as job (ciIdentity(job.handle))}
                {@const key = ciIdentity(job.handle)}
                <details class="ci-job" open={expandedJobs[key] ?? false} ontoggle={event => { expandedJobs[key] = event.currentTarget.open; }}>
                  <summary><span>{job.name}</span>{@render ciStateText(job.status, job.conclusion)}{#if job.retried}<span class="historical">Retried, historical</span>{/if}{#if job.allow_failure}<span>Allowed failure</span>{:else if job.status === "manual"}<span>Blocking manual job</span>{/if}</summary>
                  {#if expandedJobs[key]}
                    {#if job.failure_reason}<p>{job.failure_reason.replaceAll("_", " ")}</p>{/if}
                    {#if job.steps.length}<ol class="ci-steps">{#each job.steps as step (step.number)}<li value={step.number}><span>{step.name}</span>{@render ciStateText(step.status, step.conclusion)}</li>{/each}</ol>{/if}
                    <ForgeCiControls context={inspectionContext} partition={response.context} {run} {job} freshness={response.freshness} onchanged={refreshAfterAction} {onprepared} />
                    <ForgeCiDataPanel context={inspectionContext} {run} {job} freshness={response.freshness} />
                    <button class="btn ghost sm" type="button" onclick={() => openSource(job.handle.web_url)}>Open job</button>
                  {/if}
                </details>
              {/each}
            </section>
          {:else}<p>No jobs reported for this run.</p>{/each}
          {#if observation.bridges.length}
            <section class="ci-stage" aria-label="Downstream pipelines"><h4>Downstream pipelines</h4>
              {#each observation.bridges as bridge (ciIdentity(bridge.job.handle))}
                <div class="ci-bridge"><strong>{bridge.job.name}</strong><span>{ciState(bridge.job.status)}</span>{#if bridge.job.allow_failure}<span>Allowed failure</span>{/if}
                  {#if bridge.downstream}
                    <span>Pipeline #{bridge.downstream.id} <code>{bridge.downstream.sha.slice(0, 10)}</code> {ciState(bridge.downstream.status)}</span>
                    {#if bridge.downstream.handle && JSON.stringify(bridge.downstream.repository) === JSON.stringify(response.context.repository)}
                      <button class="btn ghost sm" type="button" onclick={() => select({ sha: bridge.downstream!.sha, git_ref: bridge.downstream!.git_ref, run: bridge.downstream!.handle })}>Inspect pipeline</button>
                    {:else}<span>{bridge.downstream.repository ? "Separate repository authorization required" : "Provider did not report downstream repository identity"}</span>{/if}
                    <button class="btn ghost sm" type="button" onclick={() => openSource(bridge.downstream!.web_url)}>Open downstream source</button>
                  {:else}<span>No downstream pipeline created</span>{/if}
                </div>
              {/each}
            </section>
          {/if}
        {:else}<p>Select a run to inspect its jobs.</p>{/if}
        <section class="ci-stage" aria-label="External status checks">
          <h4>External status checks</h4>
          {#if !observation.requirements.complete}<p>Required checks are unknown or incomplete. This commit is not confirmed passing.</p>{/if}
          {#each externalChecks as check (`${check.kind}:${check.id}`)}
            <div class="ci-check"><strong>{check.name}</strong>{@render ciStateText(check.status, check.conclusion)}<span>{check.required === true ? "Required" : check.required === false ? "Not required" : "Requiredness unknown"}</span></div>
          {:else}<p>No external statuses reported.</p>{/each}
          {#each observation.requirements.checks.filter(required => !observation.checks.some(check => check.name === required.name && (!required.app_id || check.app_id === required.app_id) && (!required.kind || check.kind === required.kind))) as missing}
            <div class="ci-check"><strong>{missing.name}</strong><span>Required, not reported</span></div>
          {/each}
        </section>
        {#if unclassifiedChecks.length}
          <details class="ci-stage"><summary>Other commit statuses</summary><p>The provider has not identified these as CI jobs or external checks.</p>
            {#each unclassifiedChecks as check (`${check.kind}:${check.id}`)}<div class="ci-check"><strong>{check.name}</strong><span>{ciState(check.status, check.conclusion)}</span><span>{check.required === true ? "Required" : check.required === false ? "Not required" : "Requiredness unknown"}</span></div>{/each}
          </details>
        {/if}
        {#if workflowChecks.length || observation.suites.length}
          <details class="ci-stage"><summary>Workflow checks and suites</summary>
            {#if historical}<p>Commit checks describe the latest provider observations, not this historical attempt.</p>{/if}
            {#each workflowChecks as check (check.id)}<div class="ci-check"><strong>{check.name}</strong><span>{ciState(check.status, check.conclusion)}</span><span>{check.required === true ? "Required" : check.required === false ? "Not required" : "Requiredness unknown"}</span></div>{/each}
            {#each observation.suites as suite (suite.id)}<div class="ci-check"><span>{suite.app_name ?? "Check suite"} #{suite.id}</span><span>{ciState(suite.status, suite.conclusion)}</span></div>{/each}
          </details>
        {/if}
        {#if observation.limitations.length}<ul class="ci-limitations">{#each [...new Set(observation.limitations)] as limitation}<li>{limitation}</li>{/each}</ul>{/if}
      </div>
    </div>
  {/if}
</section>

<style>
  .ci-explorer { color: var(--text); font-size: var(--fs-sm); container-type: inline-size; }
  .ci-toolbar, .ci-inspection, .ci-run-head, .ci-attempt, .ci-freshness { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .ci-inspection { flex: 1; min-width: 0; }
  .ci-toolbar { padding: 10px 0; }
  .ci-source { display: flex; align-items: center; gap: 8px; flex: 1; min-width: 180px; }
  input:not([type="checkbox"]) { min-width: 0; padding: 5px 8px; border: 1px solid var(--border); border-radius: var(--radius-sm); color: var(--text); background: var(--bg); font: inherit; }
  .ci-source input { flex: 1; }
  .ci-attempt input { width: 64px; }
  .ci-freshness { color: var(--muted); padding-bottom: 8px; font-size: var(--fs-xs); }
  .ci-layout { display: grid; grid-template-columns: minmax(150px, 28%) minmax(0, 1fr); border-top: 1px solid var(--border); }
  .ci-runs { border-right: 1px solid var(--border); max-height: 60vh; overflow: auto; }
  .ci-run { display: flex; flex-direction: column; gap: 4px; width: 100%; padding: 10px; text-align: left; background: transparent; color: var(--text); border: 0; border-bottom: 1px solid var(--border); cursor: pointer; }
  .ci-run.selected { background: var(--panel-active); }
  .ci-run:hover { background: var(--panel-hover); }
  .ci-run small { color: var(--muted); overflow-wrap: anywhere; }
  .ci-detail { padding: 12px; min-width: 0; max-height: 65vh; overflow: auto; }
  h3, h4 { margin: 0; font-size: inherit; font-weight: 600; }
  .ci-run-head h3 { margin-right: auto; overflow-wrap: anywhere; }
  .ci-source-info { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: 4px 12px; }
  dt, .historical { color: var(--muted); }
  .pending { color: var(--warn); }
  dd { margin: 0; overflow-wrap: anywhere; }
  .ci-stage { border-top: 1px solid var(--border); margin-top: 12px; padding-top: 10px; }
  .ci-stage h4 { padding-bottom: 6px; }
  .ci-job { padding: 7px 0; }
  summary { cursor: pointer; }
  .ci-job summary { display: flex; flex-wrap: wrap; gap: 6px 12px; }
  .ci-job summary > span:first-child { flex: 1; min-width: 120px; }
  .ci-check, .ci-bridge { display: flex; flex-wrap: wrap; align-items: center; gap: 8px 12px; padding: 7px 0; }
  .ci-check strong { flex: 1; min-width: 120px; }
  .ci-steps { padding-left: 24px; }
  .ci-steps li { padding: 4px 0; }
  .ci-steps li span + span { margin-left: 12px; }
  .ci-retried { display: inline-flex; align-items: center; gap: 6px; }
  .ci-limitations, p { color: var(--muted); line-height: 1.5; overflow-wrap: anywhere; }
  .success { color: var(--ok); }
  .failure { color: var(--bad); }
  .ci-state { display: inline-flex; align-items: center; gap: 4px; }
  .ci-state :global(.status-glyph) { margin-left: 0; }
  button:focus-visible, summary:focus-visible, input:focus-visible { outline: 2px solid var(--text-2); outline-offset: 2px; }
  @container (max-width: 520px) { .ci-layout { grid-template-columns: 1fr; } .ci-runs { max-height: 180px; border-right: 0; border-bottom: 1px solid var(--border); } .ci-detail { padding: 12px 0; } }
</style>
