<script lang="ts">
  import { clientCall } from "$lib/api";
  import { store } from "$lib/store.svelte";
  import { CI_LOG_WINDOW, ciBytes, ciDataAvailability, ciModelExcerpt, type ForgeCiDataPanelProps } from "$lib/forge-ci-data";
  import { ciState } from "$lib/forge-ci";
  import type { ForgeCiDataAction, ForgeCiDataResponse, ForgeReadContentClass } from "@melonsmasher/noli-contracts";

  let { context, run, job, freshness }: ForgeCiDataPanelProps = $props();
  let response = $state<ForgeCiDataResponse | null>(null);
  let busy = $state(false);
  let error = $state("");
  let allowModel = $state(false);
  let inserted = $state(false);
  let generation = 0;
  let contentClass = $state<ForgeReadContentClass | null>(null);
  let expandedReports = $state<Record<number, boolean>>({});
  const connected = $derived(store.isConnected(context.machineId));
  const authority = $derived(store.servers[context.machineId]?.info?.forges);
  const stamp = $derived(JSON.stringify([context.machineId, context.owner, run.handle, run.sha, run.attempt, job.handle,
    store.servers[context.machineId]?.generation, store.servers[context.machineId]?.info?.server_id, authority,
    freshness, context.owner.type === "thread" ? [store.open?.id, store.workspaceGit?.target] : null]));
  const ready = $derived(connected && freshness.state === "fresh");
  const data = $derived(response?.data);
  const log = $derived(data?.type === "log" ? data.data : null);
  const reports = $derived(data?.type === "reports" ? data.data : null);
  const excerpt = $derived(response ? ciModelExcerpt(response) : null);
  const currentThread = $derived(context.owner.type === "thread" && store.open?.id === context.owner.thread_id && store.open?.machineId === context.machineId && !store.openReadOnly && !store.viewingSuperseded);
  const canInsert = $derived(currentThread && !!excerpt);
  $effect(() => {
    void stamp; void connected; void authority;
    generation++; response = null; busy = false; error = ""; allowModel = false; inserted = false; contentClass = null;
    expandedReports = {};
    return () => { generation++; };
  });
  async function load(action: ForgeCiDataAction) {
    if (!ready || busy) return;
    const token = ++generation;
    const owner = stamp;
    const publication = authority;
    busy = true; error = ""; response = null; allowModel = false; inserted = false; contentClass = null;
    expandedReports = {};
    try {
      const { result } = await clientCall(context.machineId, { command: "forge.ci_data", owner: context.owner,
        request: { selection: { run: run.handle, job: job.handle, sha: run.sha, attempt: run.attempt }, action } });
      if (token !== generation || owner !== stamp || publication !== authority || !ready) return;
      response = result;
      contentClass = action.type === "log" ? { type: "log" } : action.type === "reports" ? { type: "report", artifact_id: null } : action.type === "junit" ? { type: "report", artifact_id: action.artifact_id } : null;
    } catch (cause) {
      if (token === generation && owner === stamp && publication === authority) error = cause instanceof Error ? cause.message : "Could not read CI data.";
    } finally {
      if (token === generation && owner === stamp && publication === authority) busy = false;
    }
  }
  function range(start: number) {
    if (!Number.isSafeInteger(start) || start < 0) { error = "This log range is unavailable."; return; }
    void load({ type: "log", window: { type: "range", offset: start, length: CI_LOG_WINDOW } });
  }
  async function addToPrompt() {
    if (!allowModel || !canInsert || !excerpt || !response) return;
    const owner = stamp; const text = excerpt; const key = store.composerKey; const publication = authority; const token = generation;
    const draft = store.composerDraft(key);
    if (!await store.composerDraftReady(draft) || token !== generation || publication !== authority || owner !== stamp || key !== store.composerKey || !allowModel || !canInsert) return;
    store.setComposerText(draft, `${draft.text}${draft.text ? "\n\n" : ""}${text}`);
    inserted = true; allowModel = false;
  }
</script>

<section class="ci-data" aria-label={`Logs, artifacts and reports for ${job.name}`} aria-busy={busy}>
  <div class="actions" aria-label="CI data controls">
    <button class="btn ghost sm" type="button" disabled={!ready || busy} onclick={() => range(0)}>Log</button>
    <button class="btn ghost sm" type="button" disabled={!ready || busy} onclick={() => load({ type: "artifacts" })}>Artifacts</button>
    <button class="btn ghost sm" type="button" disabled={!ready || busy} onclick={() => load({ type: "reports" })}>Reports</button>
  </div>
  {#if !ready}<p class="muted">Refresh CI while connected before requesting data.</p>{/if}
  {#if busy}<p role="status">Loading CI data…</p>{/if}
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  {#if log}
    <div class="actions" aria-label="Log navigation">
      <button class="btn ghost sm" type="button" disabled={!ready || busy || log.offset === 0} onclick={() => range(Math.max(0, log.offset - CI_LOG_WINDOW))}>Previous</button>
      <button class="btn ghost sm" type="button" disabled={!ready || busy || log.bytes === 0 || log.total != null && log.offset + log.bytes >= log.total} onclick={() => range(log.offset + log.bytes)}>Next</button>
      <button class="btn ghost sm" type="button" disabled={!ready || busy} onclick={() => load({ type: "log", window: { type: "tail", length: CI_LOG_WINDOW } })}>Tail</button>
    </div>
    <p role="status">{ciDataAvailability(log.availability)}</p>
    <details><summary>Log range and limits</summary><p class="muted">Bytes {log.offset.toLocaleString()} through {(log.offset + log.bytes).toLocaleString()}{log.total == null ? ". Total size unknown." : ` of ${log.total.toLocaleString()}.`}
      {#if log.truncated}<strong>Truncated view.</strong>{/if} At most {ciBytes(CI_LOG_WINDOW)} per request.</p></details>
    {#if log.text}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex (This named read-only log needs keyboard focus for scrolling.) -->
      <pre class="log" role="region" tabindex="0" aria-label="Untrusted CI log range">{log.text}</pre>
    {/if}
    <p class="muted">{log.redaction}</p>
  {:else if data?.type === "artifacts"}
    {#if data.data.limitation}<p class="muted">{data.data.limitation}</p>{/if}
    {#if !data.data.complete}<p role="status">Artifact list is truncated.</p>{/if}
    <ul class="artifacts">
      {#each data.data.items as artifact (artifact.id)}
        <li><div><strong>{artifact.name}</strong><span>{ciBytes(artifact.bytes)}</span><span>{ciDataAvailability(artifact.availability)}</span></div>
          <small>{artifact.scope}{#if artifact.expires_ms != null} Expires {new Date(artifact.expires_ms).toLocaleString()}.{/if}</small>
          <div class="actions"><button class="btn ghost sm" type="button" disabled={!ready || busy || artifact.availability !== "available"} onclick={() => load({ type: "download_artifact", artifact_id: artifact.id })}>Download privately</button>
          <button class="btn ghost sm" type="button" disabled={!ready || busy || artifact.availability !== "available"} onclick={() => load({ type: "junit", artifact_id: artifact.id })}>Inspect JUnit</button></div>
        </li>
      {:else}<li>No artifacts exposed for this selection. Missing artifacts do not mean passing.</li>{/each}
    </ul>
    <details><summary>Download limits</summary><p class="muted">Saved privately, never extracted or run. Up to 32 MiB.</p></details>
  {:else if data?.type === "artifact"}
    <p role="status">{ciDataAvailability(data.data.artifact.availability)}</p>
    {#if data.data.ticket}
      <p>Saved privately: {data.data.artifact.name}. {ciBytes(data.data.expanded_bytes)} expanded across {data.data.entries.length} entries.</p>
      <p class="muted">Kept until {data.data.retained_until_ms ? new Date(data.data.retained_until_ms).toLocaleTimeString() : "cache cleanup"}. Never extracted or run.</p>
      <!-- svelte-ignore a11y_no_noninteractive_tabindex (This named read-only table needs keyboard focus for scrolling.) -->
      <div class="entry-list" role="region" tabindex="0" aria-label="Validated artifact entries"><table><thead><tr><th>Entry</th><th>Size</th></tr></thead><tbody>{#each data.data.entries as entry (entry.name)}<tr><td>{entry.name}{entry.directory ? "/" : ""}</td><td>{ciBytes(entry.bytes)}</td></tr>{/each}</tbody></table></div>
    {/if}
  {:else if reports}
    <p>{reports.source}</p><p role="status">{ciDataAvailability(reports.availability)}</p>
    {#if reports.passed === false}<p class="error">Failures reported.</p>{:else if reports.passed === true}<p>Reported tests passed.</p>{:else}<p>Passing is not established.</p>{/if}
    {#if !reports.complete}<p class="muted">Incomplete report.</p>{/if}
    {#if reports.limitation}<p class="muted">{reports.limitation}</p>{/if}
    <div class="report-list">{#each reports.items as item, index (index)}<details open={expandedReports[index] ?? false} ontoggle={event => { expandedReports[index] = event.currentTarget.open; }}><summary><span class:error={item.outcome === "failed"}>{ciState(item.outcome)}</span> {item.suite ? `${item.suite} / ` : ""}{item.name}</summary>
      {#if expandedReports[index]}{#if item.path}<p>{item.path}{item.line != null ? `:${item.line}` : ""}</p>{/if}{#if item.message}<pre>{item.message}</pre>{/if}{/if}</details>{/each}</div>
    <p class="muted">{reports.redaction}</p>
  {/if}
  {#if currentThread && contentClass}
    <p class="muted">Viewing this doesn't give the agent access; it must ask in the message dock.</p>
  {/if}
  {#if canInsert}
    <details class="excerpt-opt-in"><summary>Add an excerpt to the prompt</summary>
      <label><input type="checkbox" bind:checked={allowModel} />I reviewed this excerpt for secrets and want to add it to the prompt.</label>
      <button class="btn ghost sm" type="button" disabled={!allowModel || busy} onclick={addToPrompt}>Add excerpt to prompt</button>
      {#if inserted}<span role="status">Added to the draft. Nothing was sent.</span>{/if}
    </details>
  {/if}
</section>

<style>
  .ci-data { margin-top: 8px; border-top: 1px solid var(--border); padding-top: 8px; color: var(--text); font-size: var(--fs-sm); }
  .actions { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; }
  input:focus-visible, button:focus-visible, summary:focus-visible, [tabindex]:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  p { margin: 8px 0; overflow-wrap: anywhere; }
  .muted, small { color: var(--muted); }
  .error { color: var(--bad); }
  pre { white-space: pre-wrap; overflow-wrap: anywhere; tab-size: 4; font-family: var(--mono); font-size: var(--fs-xs); }
  .log { max-height: 320px; overflow: auto; padding: 10px; background: var(--bg); border: 1px solid var(--border); }
  .artifacts { list-style: none; margin: 0; padding: 0; }
  .artifacts li { padding: 8px 0; border-bottom: 1px solid var(--border); overflow-wrap: anywhere; }
  .artifacts li > div:first-child { display: flex; flex-wrap: wrap; gap: 6px 12px; }
  .entry-list, .report-list { max-height: 300px; overflow: auto; }
  table { width: 100%; border-collapse: collapse; text-align: left; }
  td, th { padding: 5px 8px; border-bottom: 1px solid var(--border); overflow-wrap: anywhere; }
  td:last-child, th:last-child { white-space: nowrap; text-align: right; }
  details { padding: 6px 0; border-bottom: 1px solid var(--border); }
  summary { cursor: pointer; overflow-wrap: anywhere; }
  .excerpt-opt-in label { display: block; margin: 8px 0; color: var(--muted); }
</style>
