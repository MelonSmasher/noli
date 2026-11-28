<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { clientCall, clientDiagnosticsGet, clientDiagnosticsCapture, clientDiagnosticsExport, saveTextFile } from "$lib/api";
  import type { DiagnosticsFilter, DiagnosticsReport, DiagnosticsSubsystem } from "@melonsmasher/noli-contracts";
  import { DIAGNOSTICS_OPERATIONS, DIAGNOSTICS_SUBSYSTEMS, diagnosticsFilter } from "$lib/diagnostics";
  import { diagnosticsNavigation } from "$lib/diagnostics-navigation.svelte";
  import { settingsScope as scope } from "$lib/settings-scope.svelte";
  import { store } from "$lib/store.svelte";
  import { styledSelect } from "$lib/styled-select";
  import Icon from "../Icon.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import SettingsLoading from "./SettingsLoading.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";
  import SettingsEmpty from "./SettingsEmpty.svelte";

  // Each visit starts on the selected machine's server report, as before the source was shared.
  diagnosticsNavigation.source = "server";
  const source = $derived<"server" | "client">(diagnosticsNavigation.source);
  let since = $state("");
  let until = $state("");
  let threadId = $state("");
  let subsystem = $state<DiagnosticsSubsystem | "">("");
  let limit = $state(250);
  let duration = $state(15);
  let report = $state<DiagnosticsReport | null>(null);
  let applied = $state<DiagnosticsFilter | null>(null);
  let appliedKey = $state("");
  let busy = $state<"load" | "capture" | "copy" | "download" | null>(null);
  let error = $state("");
  let notice = $state("");
  let captureUntil = $state<number | null>(null);
  let captureKnown = $state(false);
  let now = $state(Date.now());
  let root = $state<HTMLElement>();
  let generation = 0;
  const machineId = $derived(scope.fleet ? null : scope.target);
  const connected = $derived(!!machineId && store.isConnected(machineId));
  const available = $derived(source === "client" || connected);
  const draftKey = $derived(JSON.stringify([since, until, threadId, subsystem, limit]));
  const dirty = $derived(draftKey !== appliedKey);
  const threads = $derived(machineId ? Object.values(store.servers[machineId]?.threads ?? {}).sort((a, b) => (a.title || a.id).localeCompare(b.title || b.id)) : []);
  const capturing = $derived(captureUntil !== null && captureUntil > now);

  onMount(() => {
    const timer = window.setInterval(() => { now = Date.now(); }, 1000);
    if (diagnosticsNavigation.focus) root?.focus({ preventScroll: true });
    return () => window.clearInterval(timer);
  });
  $effect(() => {
    const target = machineId, online = available, selectedSource = source, focus = diagnosticsNavigation.focus;
    untrack(() => {
      generation++;
      report = null; applied = null; appliedKey = ""; busy = null; error = ""; notice = "";
      captureUntil = null; captureKnown = false;
      since = ""; until = ""; subsystem = ""; limit = 250;
      threadId = focus?.machineId === target ? focus.threadId : "";
      if ((target || selectedSource === "client") && online) void load();
    });
    return () => { generation++; };
  });

  async function load() {
    if (!available || busy) return;
    let filter: DiagnosticsFilter;
    try { filter = diagnosticsFilter(since, until, threadId, subsystem, limit); }
    catch (cause) { error = cause instanceof Error ? cause.message : String(cause); return; }
    const target = machineId, selectedSource = source, key = draftKey, request = ++generation;
    busy = "load"; error = ""; notice = "";
    try {
      const result = selectedSource === "client" ? await clientDiagnosticsGet(filter) : (await clientCall(target!, { command: "diagnostics.get", filter })).result;
      if (request !== generation) return;
      report = result; applied = filter; appliedKey = key;
      captureUntil = result.capture_until_ms ?? null; captureKnown = true;
    } catch (cause) {
      if (request === generation) error = cause instanceof Error ? cause.message : String(cause);
    } finally { if (request === generation) busy = null; }
  }

  async function capture(minutes: number) {
    if (!available || busy) return;
    const target = machineId, selectedSource = source, request = ++generation;
    busy = "capture"; error = ""; notice = "";
    try {
      const result = selectedSource === "client" ? await clientDiagnosticsCapture(minutes) : (await clientCall(target!, { command: "diagnostics.capture", duration_minutes: minutes })).result;
      if (request !== generation) return;
      captureUntil = result.capture_until_ms ?? null; captureKnown = true;
      // Capture returns an unfiltered report. Keep the viewer's current filter authoritative.
      if (report) report = { ...report, capture_until_ms: result.capture_until_ms };
      const filter = applied ?? diagnosticsFilter(since, until, threadId, subsystem, limit);
      const filtered = selectedSource === "client" ? await clientDiagnosticsGet(filter) : (await clientCall(target!, { command: "diagnostics.get", filter })).result;
      if (request !== generation) return;
      report = filtered;
      if (!applied) { applied = filter; appliedKey = draftKey; }
      notice = minutes ? "Verbose metadata capture started on the selected source." : "Verbose metadata capture stopped. Standard diagnostics remain on.";
      now = Date.now();
    } catch (cause) {
      if (request === generation) error = cause instanceof Error ? cause.message : String(cause);
    } finally { if (request === generation) busy = null; }
  }

  async function exportReport(action: "copy" | "download") {
    if (!available || !applied || !report || dirty || busy) return;
    const target = machineId, selectedSource = source, filter = applied, request = ++generation;
    busy = action; error = ""; notice = "";
    try {
      const result = selectedSource === "client" ? await clientDiagnosticsExport(filter) : (await clientCall(target!, { command: "diagnostics.export", filter })).result;
      if (request !== generation) return;
      report = result;
      captureUntil = result.capture_until_ms ?? null; captureKnown = true;
      const json = JSON.stringify(result, null, 2);
      if (action === "copy") {
        await navigator.clipboard.writeText(json);
        if (request === generation) notice = "Filtered redacted report copied.";
      } else {
        const saved = await saveTextFile("diagnostics", json);
        if (request === generation) notice = saved ? "Filtered redacted report saved." : "Report export cancelled.";
      }
    } catch (cause) {
      if (request === generation) error = cause instanceof Error ? cause.message : String(cause);
    } finally { if (request === generation) busy = null; }
  }
</script>

<div class="diagnostics" role="region" aria-label="Diagnostics" tabindex="-1" bind:this={root}>
  <SettingsSection id="diagnostics-source" title="Source" description="Troubleshooting logs kept on each machine.">
    <SettingsRow title="Diagnostics source" controlId="diagnostics-source-select">
      {#snippet control({ id })}<select {id} use:styledSelect class="select" bind:value={diagnosticsNavigation.source} aria-label="Diagnostics source"><option value="server">Selected machine server</option><option value="client">This device client</option></select>{/snippet}
      {#snippet status()}{#if source === "client"}This device's app logs only.{/if}{/snippet}
    </SettingsRow>
    {#if !machineId && source === "server"}
      <SettingsNotice>Choose one machine above to inspect its diagnostics.</SettingsNotice>
    {:else if !available}
      <SettingsNotice tone="bad">{scope.label} is disconnected. Reconnect to view its diagnostics.</SettingsNotice>
    {/if}
  </SettingsSection>
  {#if machineId || source !== "server"}
    <SettingsSection id="diagnostics-capture" title="Verbose metadata" description="Temporarily logs extra timing details. Never includes conversation content.">
      {#snippet titleAction()}<span class="chip" class:ok={capturing}>{capturing ? "Capturing" : captureKnown ? "Standard logging" : "Status unavailable"}</span>{/snippet}
      <SettingsRow title="Capture duration" controlId="diagnostics-capture-duration">
        {#snippet control({ id })}
          <select {id} use:styledSelect class="select duration-select" bind:value={duration} disabled={!available || !!busy} aria-label="Verbose metadata capture duration"><option value={5}>5 minutes</option><option value={15}>15 minutes</option><option value={30}>30 minutes</option></select>
          <button class="btn sm" type="button" disabled={!available || !!busy} onclick={() => capture(duration)}>{capturing ? "Extend capture" : "Start capture"}</button>
          <button class="btn ghost sm" type="button" disabled={!available || !!busy} onclick={() => capture(0)}>Stop capture</button>
        {/snippet}
        {#snippet status()}<span role="status">{#if capturing && captureUntil}{Math.ceil((captureUntil - now) / 60000)} minutes remaining.{:else if captureUntil}Capture expired.{:else if captureKnown}Off.{:else}Status unavailable.{/if}</span>{/snippet}
      </SettingsRow>
    </SettingsSection>

    <SettingsSection id="diagnostics-timeline" title="Event timeline" description="Times are local. Leave dates blank for all history.">
      <div class="pane">
    <form class="filters" onsubmit={event => { event.preventDefault(); void load(); }}>
      <fieldset disabled={!available || !!busy}>
        <legend class="sr-only">Diagnostics filters</legend>
        <label>Since<input class="input" type="datetime-local" bind:value={since} /></label>
        <label>Until<input class="input" type="datetime-local" bind:value={until} /></label>
        <label class="thread-filter">Thread<select use:styledSelect class="select" bind:value={threadId} aria-label="Filter diagnostics by thread"><option value="">All threads</option>{#if threadId && !threads.some(thread => thread.id === threadId)}<option value={threadId}>Selected thread · {threadId}</option>{/if}{#each threads as thread (thread.id)}<option value={thread.id}>{thread.title || thread.id}</option>{/each}</select></label>
        <label>Subsystem<select use:styledSelect class="select" bind:value={subsystem} aria-label="Filter diagnostics by subsystem"><option value="">All subsystems</option>{#each Object.entries(DIAGNOSTICS_SUBSYSTEMS) as [value, label]}<option {value}>{label}</option>{/each}</select></label>
        <label>Event limit<select use:styledSelect class="select" bind:value={limit} aria-label="Diagnostics event limit"><option value={100}>100 events</option><option value={250}>250 events</option><option value={1000}>1,000 events</option></select></label>
        <button class="btn sm" type="submit"><Icon name="refresh" size={13} />{busy === "load" ? "Loading…" : dirty && report ? "Apply filters" : "Refresh"}</button>
      </fieldset>
    </form>
      </div>
      {#if dirty && report}<SettingsNotice>Filters changed. Apply them to update.</SettingsNotice>{/if}
      {#if error}<SettingsNotice tone="bad">Diagnostics request failed: {error}</SettingsNotice>{/if}
      {#if notice}<SettingsNotice>{notice}</SettingsNotice>{/if}
      {#if busy === "load" && !report}<SettingsLoading label="Loading diagnostics…" />{/if}
      {#if report}
        <div class="pane report-summary">
          <p role="status">{report.events.length} events returned.{#if report.truncated} Truncated; narrow the range or raise the limit.{/if}</p>
          <p class="muted">Retention limits: {Math.round(report.retention.max_age_ms / 86400000)} days, {Math.round(report.retention.max_bytes / 1048576)} MiB, {report.retention.max_events.toLocaleString()} events. Oldest available: {report.retention.oldest_available_ms == null ? "none recorded" : new Date(report.retention.oldest_available_ms).toLocaleString()}.</p>
        </div>
        {#if !report.events.length}<SettingsEmpty icon="clock" title="No retained events match these filters" description="Try a wider time range." />{:else}
        <ol class="events" aria-label="Diagnostic event timeline">
          {#each report.events as event, index (index)}
            <li><details>
              <summary>
                <time datetime={new Date(event.timestamp_ms).toISOString()}>{new Date(event.timestamp_ms).toLocaleString()}</time>
                <span class="event-heading"><strong>{event.command_name ?? DIAGNOSTICS_OPERATIONS[event.operation]}</strong><small>{DIAGNOSTICS_SUBSYSTEMS[event.subsystem]} · {event.layer}{#if event.attempt_number != null} · attempt {event.attempt_number}{/if}</small></span>
                <span class="outcome" class:bad={event.outcome === "failed"} class:ok={event.outcome === "succeeded"}>{event.outcome}</span>
                {#if event.duration_ms != null}<span class="duration">{event.duration_ms.toLocaleString()} ms</span>{/if}
                <Icon name="chevron" size={12} />
              </summary>
              <dl>
                <dt>Timestamp UTC</dt><dd>{new Date(event.timestamp_ms).toISOString()}</dd>
                <dt>Operation</dt><dd>{event.operation}</dd>
                <dt>Command</dt><dd>{event.command_name ?? "Not recorded"}</dd>
                <dt>Layer</dt><dd>{event.layer}</dd>
                <dt>Connection stage</dt><dd>{event.connection_stage ?? "Not recorded"}</dd>
                <dt>Correlation ID</dt><dd>{event.correlation_id ?? "Not recorded"}</dd>
                <dt>Machine ID</dt><dd>{event.machine_id ?? "Not recorded"}</dd>
                <dt>Thread ID</dt><dd>{event.thread_id ?? "Not recorded"}</dd>
                <dt>Request ID</dt><dd>{event.request_id ?? "Not recorded"}</dd>
                <dt>Attempt ID</dt><dd>{event.attempt_id ?? "Not recorded"}</dd>
                <dt>Binding ID</dt><dd>{event.binding_id ?? "Not recorded"}</dd>
                <dt>Upstream response ID</dt><dd>{event.upstream_response_id ?? "Not recorded"}</dd>
                <dt>Error class</dt><dd>{event.error_class ?? "Not recorded"}</dd>
                <dt>Failure kind</dt><dd>{event.failure_kind ?? "Not recorded"}</dd>
                <dt>Timeout phase</dt><dd>{event.timeout_phase ?? "Not recorded"}</dd>
                <dt>Status evidence</dt><dd>{event.status?.source ?? "unknown"}</dd>
                <dt>HTTP status</dt><dd>{event.status?.http_status ?? "Not recorded"}</dd>
                <dt>Upstream reported status</dt><dd>{event.status?.reported_status ?? "Not recorded"}</dd>
                <dt>Upstream phase</dt><dd>{event.status?.upstream_phase ?? "Not recorded"}</dd>
                <dt>Upstream event</dt><dd>{event.status?.upstream_event ?? "Not recorded"}</dd>
                <dt>Upstream code</dt><dd>{event.status?.upstream_code ?? "Not recorded"}</dd>
                <dt>Upstream error type</dt><dd>{event.status?.upstream_error_type ?? "Not recorded"}</dd>
                <dt>Transport category</dt><dd>{event.status?.transport_category ?? "Not recorded"}</dd>
                <dt>WebSocket close code</dt><dd>{event.status?.websocket_close_code ?? "Not recorded"}</dd>
                <dt>Retry at this layer</dt><dd>{event.retry ? "Recorded" : "Not recorded"}</dd>
                <dt>Fallback at this layer</dt><dd>{event.fallback ? "Recorded" : "Not recorded"}</dd>
                <dt>Output delivered</dt><dd>{event.delivered_output == null ? "Not recorded" : event.delivered_output ? "Yes" : "No"}</dd>
              </dl>
              {#if event.status?.source === "inferred"}<p class="evidence-note">Inferred status is diagnostic evidence, not a status reported by the provider.</p>{/if}
            </details></li>
          {/each}
        </ol>
        {/if}
      {:else if !busy && available && !error}<SettingsEmpty icon="refresh" title="No report has loaded" description="Refresh to request diagnostics from the selected source." />{/if}
    </SettingsSection>

    <SettingsSection id="diagnostics-report" title="Redacted report" description="Exports the events matching your filters.">
      <div class="pane">
    <details class="report-fields"><summary>What's included</summary>
      <p>Event metadata such as timing, outcome and hashed IDs.</p>
      <p>Never included: prompts, conversation text, credentials, request bodies or file paths.</p>
    </details>
      </div>
      <SettingsRow title="Export" labelled={false}>
        {#snippet control()}
    <div class="export-controls"><button class="btn sm" type="button" disabled={!available || !report || dirty || !!busy} onclick={() => exportReport("copy")}>{busy === "copy" ? "Copying…" : "Copy report"}</button><button class="btn sm" type="button" disabled={!available || !report || dirty || !!busy} onclick={() => exportReport("download")}><Icon name="download" size={13} />{busy === "download" ? "Downloading…" : "Download JSON"}</button></div>
        {/snippet}
      </SettingsRow>
    </SettingsSection>
  {/if}
</div>

<style>
  .diagnostics { display: flex; flex-direction: column; gap: 32px; min-width: 0; outline: none; }
  .pane { padding: 12px 16px; }
  .export-controls { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; }
  .duration-select { width: 140px !important; }
  .filters label { display: flex; flex-direction: column; gap: 5px; min-width: 0; font-size: var(--fs-sm); color: var(--text-2); }
  .report-summary, .evidence-note, .report-fields { font-size: var(--fs-sm); }
  .report-summary p { margin: 0 0 4px; }
  .filters fieldset { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 12px; padding: 0; border: 0; margin: 0; min-width: 0; }
  .sr-only { position: absolute; width: 1px; height: 1px; padding: 0; overflow: hidden; clip-path: inset(50%); white-space: nowrap; }
  .filters .input { min-width: 0; width: 100%; }
  .filters button { justify-self: start; align-self: end; }
  .filters label :global(.styled-select-trigger) { min-width: 0; max-width: 100%; width: 100%; }
  .events { list-style: none; padding: 0; margin: 0; }
  .events li + li { border-top: 1px solid var(--border); }
  .events summary { display: flex; align-items: center; gap: 12px; padding: 10px 16px; cursor: pointer; list-style: none; font-size: var(--fs-sm); }
  .events summary::-webkit-details-marker { display: none; }
  summary:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .events summary:hover { background: var(--panel-hover); }
  time { flex: 0 0 145px; color: var(--muted); font-size: var(--fs-xs); }
  .event-heading { flex: 1; min-width: 0; overflow-wrap: anywhere; }
  .event-heading strong { display: block; font-weight: 500; }
  .event-heading small { color: var(--muted); }
  .outcome { color: var(--text-2); }
  .bad { color: var(--bad); }
  .ok { color: var(--ok); }
  .duration { color: var(--muted); min-width: 55px; text-align: right; font-size: var(--fs-xs); }
  dl { display: grid; grid-template-columns: 145px minmax(0, 1fr); gap: 6px 12px; margin: 0; padding: 12px; background: var(--panel); font-size: var(--fs-sm); }
  dt { color: var(--muted); }
  dd { margin: 0; overflow-wrap: anywhere; }
  .evidence-note { margin: 10px 12px; color: var(--warn); }
  .report-fields { color: var(--muted); }
  .report-fields summary { cursor: pointer; color: var(--text-2); }
  .report-fields p { max-width: 78ch; }
  @media (max-width: 700px) {
    .events summary { flex-wrap: wrap; gap: 6px 10px; }
    time { flex-basis: 100%; }
    .event-heading { flex-basis: 50%; }
    dl { grid-template-columns: 110px minmax(0, 1fr); }
  }
  @media (max-width: 440px) {
    .filters fieldset { grid-template-columns: minmax(0, 1fr); }
    dl { grid-template-columns: minmax(0, 1fr); }
    dd { margin-bottom: 6px; }
  }
</style>
