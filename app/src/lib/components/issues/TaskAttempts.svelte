<script lang="ts">
  import { untrack, type Snippet } from "svelte";
  import { clientCall, meshStatus, readAttemptPage } from "$lib/api";
  import { store, type ServerState } from "$lib/store.svelte";
  import { admissionLabel, attemptKey, attemptRecoveryCommand, attemptRoleLabel, canResumeAttempt, canStop, holdsWriter, primaryAttemptAction, replaceAttemptPage, type FleetAttempt } from "$lib/task-attempts";
  import { taskAttemptStatus } from "@melonsmasher/noli-presentation/timeline";
  import StatusGlyph from "../StatusGlyph.svelte";
  import type { ForgeResourceHandle, TaskAttempt, TaskHandoffDelivery, TaskStartRequest } from "@melonsmasher/noli-contracts";
  import TaskStart from "$lib/tasks/TaskStart.svelte";
  import TaskProgressControls from "$lib/tasks/TaskProgressControls.svelte";

  let { machineId, projectId, issue, header, inspectAttemptId = null, oninspect }: {
    machineId: string; projectId: string; issue: ForgeResourceHandle; header?: Snippet<[Snippet, Snippet]>;
    inspectAttemptId?: string | null;
    oninspect?: (handle: ForgeResourceHandle, machineId: string, threadId: string, current: () => boolean) => void;
  } = $props();
  type MachineAuthority = { server: ServerState | undefined; publication: NonNullable<ServerState["info"]>["forges"] | undefined; stamp: string };
  type OwnedAttempt = FleetAttempt & { authority: MachineAuthority };
  let startOpen = $state(false);
  let rows = $state.raw<OwnedAttempt[]>([]);
  let errors = $state<Record<string, string>>({});
  let next = $state<Record<string, string | null>>({});
  let loading = $state<Record<string, boolean>>({});
  let busy = $state<string | null>(null);
  let error = $state("");
  let confirmStop = $state<string | null>(null);
  let compensation = $state<string | null>(null);
  let continuation = $state.raw<OwnedAttempt | null>(null);
  let continuationId = "";
  let refresh = $state(0);
  let startElement: HTMLElement;
  let generation = 0;
  let priorScope = "";
  let errorOwner: { machineId: string; authority: MachineAuthority } | null = null;
  let observedAuthorities = $state.raw<Record<string, MachineAuthority>>({});
  const scope = $derived(JSON.stringify([machineId, projectId, issue]));
  const connections = $derived(JSON.stringify(store.machines.map(({ machine, state }) => [machine.id, state.state, store.servers[machine.id]?.generation, store.servers[machine.id]?.info?.server_id, store.servers[machine.id]?.info?.forges])));
  const authorities = $derived.by(() => Object.fromEntries(store.machines.map(({ machine }) => {
    const server = store.servers[machine.id];
    const publication = server?.info?.forges;
    return [machine.id, { server, publication, stamp: JSON.stringify([scope, server?.generation, server?.info?.server_id, publication]) }];
  })) as Record<string, MachineAuthority>);
  const authority = $derived({ scope, connections, authorities });
  const startServer = $derived(store.servers[machineId]);
  const startAuthority = $derived({ server: startServer, publication: startServer?.info?.forges, stamp: JSON.stringify([scope, startServer?.generation, startServer?.info?.server_id, startServer?.info?.forges]), continuation: continuation?.authority });
  const latest = $derived(rows.find(row => owns(row)) ?? null);
  const requestedAttempt = $derived(inspectAttemptId ? rows.find(row => owns(row) && row.history.attempt.association.attempt_id === inspectAttemptId) : undefined);
  const requestedReviewIsCurrent = $derived.by(() => {
    const review = requestedAttempt?.history.acceptance?.review;
    return !!review && review.origin === issue.origin && review.account === issue.account && JSON.stringify(review.repository) === JSON.stringify(issue.repository);
  });
  let inspected = $state.raw<{ id: string; authority: MachineAuthority; review: string } | null>(null);

  function peerLabel(delivery: TaskHandoffDelivery, incoming: boolean) {
    const endpoint = incoming ? delivery.handoff.source : delivery.handoff.destination;
    return store.machines.find(({ machine }) => store.servers[machine.id]?.info?.server_id === endpoint.server_id)?.machine.label ?? "another machine";
  }
  function openHistory(row: OwnedAttempt) {
    if (!owns(row)) return;
    store.view = "inbox"; void store.openThread(row.machineId, row.history.attempt.association.thread_id);
  }
  function selectStop(row: OwnedAttempt) { if (owns(row) && store.isConnected(row.machineId)) confirmStop = attemptKey(row); }
  function selectRemoval(row: OwnedAttempt) { if (owns(row) && store.isConnected(row.machineId)) compensation = attemptKey(row); }

  $effect.pre(() => {
    const id = inspectAttemptId;
    untrack(() => { if (inspected?.id !== id) inspected = null; });
  });
  $effect(() => {
    const row = requestedAttempt;
    const id = inspectAttemptId;
    const callback = oninspect;
    const review = row?.history.acceptance?.review;
    if (!id || !row || !review || !callback || !store.isConnected(row.machineId)) return;
    if (!requestedReviewIsCurrent) return;
    const stamp = JSON.stringify(review);
    untrack(() => {
      if (inspected?.id === id && inspected.authority === row.authority && inspected.review === stamp) return;
      inspected = { id, authority: row.authority, review: stamp };
      callback(review, row.machineId, row.history.attempt.association.thread_id, () => {
        const current = requestedAttempt;
        return inspectAttemptId === id && !!current && current.authority === row.authority && JSON.stringify(current.history.acceptance?.review) === stamp && owns(row) && store.isConnected(row.machineId);
      });
    });
  });

  function sameAuthority(left: MachineAuthority | undefined, right: MachineAuthority | undefined) {
    return !!left && !!right && left.server === right.server && left.publication === right.publication && left.stamp === right.stamp;
  }
  function owns(row: OwnedAttempt) { return row.authority === observedAuthorities[row.machineId] && sameAuthority(row.authority, authorities[row.machineId]); }
  function pageRows(id: string, serverId: string, page: Parameters<typeof replaceAttemptPage>[3], append: boolean, captured: MachineAuthority) {
    rows = replaceAttemptPage(rows, id, serverId, page, append).map(row => row.machineId === id ? { ...row, authority: captured } : row as OwnedAttempt);
  }

  // Connectivity alone does not revoke last-observed history. Source replacement does.
  $effect.pre(() => {
    const currentScope = scope;
    const currentAuthorities = authorities;
    untrack(() => {
      const acquired = Object.fromEntries(Object.entries(currentAuthorities).map(([id, current]) => {
        const previous = observedAuthorities[id];
        return [id, previous && sameAuthority(previous, current) ? previous : current];
      }));
      if (priorScope !== currentScope) {
        rows = []; continuation = null; continuationId = ""; error = ""; errorOwner = null; busy = null; confirmStop = null; compensation = null;
        errors = {}; next = {}; loading = {}; priorScope = currentScope;
      }
      rows = rows.filter(row => row.authority === acquired[row.machineId]);
      if (continuation && continuation.authority !== acquired[continuation.machineId]) { continuation = null; continuationId = ""; }
      if (confirmStop && !rows.some(row => attemptKey(row) === confirmStop)) confirmStop = null;
      if (compensation && !rows.some(row => attemptKey(row) === compensation)) compensation = null;
      if (busy && !rows.some(row => attemptKey(row) === busy)) busy = null;
      if (errorOwner && errorOwner.authority !== acquired[errorOwner.machineId]) { error = ""; errorOwner = null; }
      const unchanged = (id: string) => sameAuthority(observedAuthorities[id], currentAuthorities[id]);
      errors = Object.fromEntries(Object.entries(errors).filter(([id]) => observedAuthorities[id] && unchanged(id)));
      next = Object.fromEntries(Object.entries(next).filter(([id]) => observedAuthorities[id] && unchanged(id)));
      loading = Object.fromEntries(Object.entries(loading).filter(([id]) => observedAuthorities[id] && unchanged(id)));
      observedAuthorities = acquired;
    });
  });

  $effect(() => {
    const captured = authority;
    const currentScope = scope;
    connections; refresh;
    const epoch = ++generation;
    if (priorScope !== currentScope) return;
    untrack(() => { busy = null; loading = {}; });
    const handle = issue;
    for (const { machine, state } of store.machines) {
      if (state.state !== "connected") continue;
      const id = machine.id;
      const acquired = observedAuthorities[id];
      const serverId = acquired?.server?.info?.server_id;
      if (!serverId || !sameAuthority(acquired, authorities[id])) continue;
      untrack(() => { delete errors[id]; delete next[id]; loading[id] = true; });
      void readAttemptPage(id, handle, null).then(page => {
        if (generation === epoch && captured === authority && sameAuthority(acquired, authorities[id])) { pageRows(id, serverId, page, false, acquired); next[id] = page.next ?? null; }
      }).catch(reason => {
        if (generation === epoch && captured === authority && sameAuthority(acquired, authorities[id])) { errors[id] = reason instanceof Error ? reason.message : String(reason); rows = rows.filter(row => row.machineId !== id); }
      }).finally(() => { if (generation === epoch && captured === authority && sameAuthority(acquired, authorities[id])) loading[id] = false; });
    }
    return () => { generation++; };
  });

  async function more(id: string) {
    const before = next[id];
    const acquired = observedAuthorities[id];
    const serverId = store.servers[id]?.info?.server_id;
    if (!before || !acquired || !serverId || loading[id] || !store.isConnected(id)) return;
    const epoch = generation;
    const captured = authority;
    loading[id] = true;
    try {
      const page = await readAttemptPage(id, issue, before);
      if (epoch === generation && captured === authority && sameAuthority(acquired, authorities[id])) { pageRows(id, serverId, page, true, acquired); next[id] = page.next ?? null; }
    } catch (reason) { if (epoch === generation && captured === authority && sameAuthority(acquired, authorities[id])) errors[id] = reason instanceof Error ? reason.message : String(reason); }
    finally { if (epoch === generation && captured === authority && sameAuthority(acquired, authorities[id])) loading[id] = false; }
  }
  function chooseContinuation(row: OwnedAttempt) {
    if (!owns(row) || !store.isConnected(row.machineId)) return;
    continuation = row; continuationId = crypto.randomUUID(); error = ""; errorOwner = null;
    startOpen = true;
    startElement?.focus();
  }
  async function stop(row: OwnedAttempt, takeOver: boolean) {
    if (busy || !owns(row) || !store.isConnected(row.machineId)) return;
    const epoch = generation;
    const captured = authority;
    busy = attemptKey(row); error = ""; errorOwner = { machineId: row.machineId, authority: row.authority };
    try {
      const { result } = await clientCall(row.machineId, { command: "tasks.attempt_stop", request: { attempt_id: row.history.attempt.association.attempt_id, expected_revision: row.history.admission.revision } });
      if (epoch !== generation || captured !== authority || !owns(row)) return;
      if (result.state !== "stopped" || result.attempt_id !== row.history.attempt.association.attempt_id) throw new Error("Stop is not confirmed. Refresh this attempt before continuing.");
      confirmStop = null; if (takeOver) chooseContinuation(row); refresh++;
    } catch (reason) { if (epoch === generation && captured === authority && owns(row)) { error = reason instanceof Error ? reason.message : String(reason); refresh++; } }
    finally { if (epoch === generation && captured === authority && owns(row)) busy = null; }
  }
  async function start(request: TaskStartRequest): Promise<TaskAttempt> {
    const source = continuation;
    if (!source) return (await clientCall(machineId, { command: "tasks.start", request })).result;
    const sourceMachine = store.machines.find(view => view.machine.id === source.machineId)?.machine;
    if (!owns(source) || !sourceMachine || !store.isConnected(source.machineId)) throw new Error("Connect the source machine before starting this continuation.");
    const epoch = generation;
    const captured = authority;
    const targetMachine = machineId;
    const handoffId = continuationId;
    const peer = source.machineId === targetMachine ? source.serverId : sourceMachine.transport.kind === "mesh" ? sourceMachine.transport.instance_id : (await meshStatus()).instance_id;
    if (epoch !== generation || captured !== authority || !owns(source) || continuation !== source || handoffId !== continuationId) throw new Error("The task selection changed before continuation started.");
    const { result } = await clientCall(targetMachine, { command: "tasks.continue", request: { handoff_id: handoffId, source_machine_id: peer, source_attempt_id: source.history.attempt.association.attempt_id, start: request } });
    if (epoch !== generation || captured !== authority || !owns(source) || continuation !== source || handoffId !== continuationId) throw new Error("The task selection changed. The new attempt remains in its machine's history.");
    refresh++;
    if (result.peer_error) throw new Error(`The new attempt was created. Its source link is pending: ${result.peer_error}`);
    continuation = null; continuationId = "";
    return result.attempt;
  }
  async function retryLink(row: OwnedAttempt, delivery: TaskHandoffDelivery) {
    if (busy || !owns(row) || !store.isConnected(row.machineId)) return;
    const epoch = generation;
    const captured = authority;
    busy = attemptKey(row); error = ""; errorOwner = { machineId: row.machineId, authority: row.authority };
    try {
      await clientCall(row.machineId, { command: "tasks.handoff", request: { handoff_id: delivery.handoff.handoff_id, source_machine_id: delivery.peer_machine_id, source_attempt_id: delivery.handoff.source.association.attempt_id, destination_attempt_id: delivery.handoff.destination.association.attempt_id, context: delivery.handoff.context } });
      if (epoch === generation && captured === authority && owns(row)) refresh++;
    } catch (reason) { if (epoch === generation && captured === authority && owns(row)) error = reason instanceof Error ? reason.message : String(reason); }
    finally { if (epoch === generation && captured === authority && owns(row)) busy = null; }
  }
  async function recordAcceptance(row: OwnedAttempt, number: number) {
    if (busy || !owns(row) || !store.isConnected(row.machineId)) return;
    const epoch = generation;
    const captured = authority;
    busy = attemptKey(row); error = ""; errorOwner = { machineId: row.machineId, authority: row.authority };
    try {
      const thread = row.history.attempt.association.thread_id;
      const { result: review } = await clientCall(row.machineId, { command: "forge.resources", thread_id: thread, request: { action: "resolve_review", number: String(number) } });
      if (epoch !== generation || captured !== authority || !owns(row)) return;
      await clientCall(row.machineId, { command: "tasks.acceptance_observe", request: { attempt_id: row.history.attempt.association.attempt_id, review: review.snapshot.resource.handle } });
      if (epoch === generation && captured === authority && owns(row)) refresh++;
    } catch (reason) { if (epoch === generation && captured === authority && owns(row)) error = reason instanceof Error ? reason.message : String(reason); }
    finally { if (epoch === generation && captured === authority && owns(row)) busy = null; }
  }
  async function recover(row: OwnedAttempt, action: "resume" | "compensate") {
    const command = attemptRecoveryCommand(row.history, action);
    if (!command || busy || !owns(row) || !store.isConnected(row.machineId)) return;
    const epoch = generation;
    const captured = authority;
    busy = attemptKey(row); error = ""; errorOwner = { machineId: row.machineId, authority: row.authority };
    try {
      const { result } = await clientCall(row.machineId, { command, project_id: row.history.attempt.association.project_id, attempt_id: row.history.attempt.association.attempt_id });
      if (epoch === generation && captured === authority && owns(row)) {
        compensation = null; refresh++;
        if (action === "resume" && result.thread_created) { store.view = "inbox"; await store.openThread(row.machineId, result.association.thread_id); }
      }
    } catch (reason) {
      if (epoch === generation && captured === authority && owns(row)) { error = reason instanceof Error ? reason.message : String(reason); refresh++; }
    } finally { if (epoch === generation && captured === authority && owns(row)) busy = null; }
  }
</script>

{#snippet startControls()}
  <details class="start-menu" bind:open={startOpen}><summary class="btn primary sm">Start thread</summary><div bind:this={startElement} tabindex="-1" class="start-controls">
    {#if latest}<p class="latest" role="status">{admissionLabel(latest.history)} on {store.machineLabel(latest.machineId)}{store.isConnected(latest.machineId) ? "" : ". Last observed offline"}.</p>
    {:else if Object.values(loading).some(Boolean)}<p class="muted" role="status">Loading task status…</p>
    {:else}<p class="muted">{Object.keys(errors).length ? "Task status unavailable." : "No observed attempts."}</p>{/if}
    {#if continuation}
      <div class="continuation" role="status">
        <span>Continue from {store.machineLabel(continuation.machineId)}. {attemptRoleLabel[continuation.history.admission.role]} attempt.</span>
        <span>Starts a separate history. No transcript is copied.</span>
        {#if holdsWriter(continuation.history)}<span>The source may still be running. Stop it first if you need to avoid overlapping work.</span>{/if}
        <button class="btn sm" onclick={() => { continuation = null; continuationId = ""; }}>Cancel continuation</button>
      </div>
    {/if}
    {#key startAuthority}
      <TaskStart {machineId} {projectId} {issue} startAttempt={start} onStarted={async () => { refresh++; }} onRecovery={() => refresh++} />
    {/key}
  </div></details>
{/snippet}

{#snippet attemptHistory()}
<section class="attempts" aria-label="Task attempts">
  <div class="heading"><h2>Threads and attempts</h2><button class="btn ghost sm" disabled={!!busy} onclick={() => refresh++}>Refresh</button></div>
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  {#if inspectAttemptId && !requestedAttempt && !Object.values(loading).some(Boolean)}<p class="muted" role="status">This attempt is not in the loaded history. Load older attempts or refresh.</p>
  {:else if requestedAttempt && !requestedAttempt.history.acceptance}<p class="muted" role="status">No review is recorded for this attempt. Open its history to find the review.</p>
  {:else if requestedAttempt && !requestedReviewIsCurrent}<p class="muted" role="status">This review belongs to another account or repository. Open the attempt's history to find it.</p>
  {:else if requestedAttempt && !store.isConnected(requestedAttempt.machineId)}<p class="muted" role="status">Reconnect {store.machineLabel(requestedAttempt.machineId)} to open its review.</p>{/if}
  {#each store.machines as { machine, state } (machine.id)}
    {#if state.state !== "connected"}<p class="muted">{machine.label}: offline. {rows.some(row => row.machineId === machine.id) ? "Last observed attempts remain below." : "No retained attempts."}</p>
    {:else if loading[machine.id]}<p class="muted" role="status">Loading attempts from {machine.label}.</p>
    {:else if errors[machine.id]}<p class="error" role="status">{machine.label}: {errors[machine.id]}</p>{/if}
  {/each}
  {#if !rows.length && !Object.values(loading).some(Boolean)}<p class="muted">No attempts are available from the connected machines.</p>{/if}
  <ol>
    {#each rows as row (attemptKey(row))}
      {@const attempt = row.history.attempt}
      {@const online = owns(row) && store.isConnected(row.machineId)}
      {@const summary = store.servers[row.machineId]?.threads[attempt.association.thread_id]}
      {@const primary = primaryAttemptAction(row.history)}
      <li>
        <div class="row-heading"><strong>{attemptRoleLabel[row.history.admission.role]}</strong><span>{store.machineLabel(row.machineId)}</span><time datetime={new Date(attempt.created_ms).toISOString()}>{new Date(attempt.created_ms).toLocaleString()}</time></div>
        {#if attempt.thread_created}<button class="thread-link" disabled={!owns(row)} onclick={() => openHistory(row)}>{summary?.title ?? "Open thread"}</button>{/if}
        <p class="state" role="status"><StatusGlyph status={taskAttemptStatus(row.history)} label={admissionLabel(row.history)} />{admissionLabel(row.history)}{online ? "" : ". Last observed offline"}</p>
        <div class="actions">
          {#if primary === "stop"}<button class="btn sm" disabled={!online || !!busy} onclick={() => selectStop(row)}>Stop</button>
          {:else if primary === "resume"}<button class="btn sm" disabled={!online || !!busy} onclick={() => void recover(row, "resume")}>Resume</button>
          {:else if primary === "cancel"}<button class="btn sm" disabled={!online || !!busy} onclick={() => selectRemoval(row)}>Cancel creation</button>
          {:else if primary === "compensate"}<button class="btn sm" disabled={!online || !!busy} onclick={() => selectRemoval(row)}>Finish removing</button>
          {:else if primary === "continue"}<button class="btn sm" disabled={!online || !!busy} onclick={() => chooseContinuation(row)}>Continue from here</button>
          {:else if attempt.thread_created}<button class="btn sm" disabled={!owns(row)} onclick={() => openHistory(row)}>Open history</button>{/if}
        </div>
        {#if confirmStop === attemptKey(row)}
          <div class="confirmation" role="group" aria-label="Confirm Stop">
            <span>Stop this attempt's running process? Its history and worktree are kept.</span>
            <div class="actions"><button class="btn danger sm" disabled={!online || !!busy} onclick={() => void stop(row, false)}>Stop attempt</button>
            <button class="btn sm" disabled={!online || !!busy} onclick={() => void stop(row, true)}>Stop and continue</button>
            <button class="btn sm" disabled={!!busy} onclick={() => confirmStop = null}>Keep running</button></div>
          </div>
        {/if}
        {#if compensation === attemptKey(row)}
          <div class="confirmation" role="group" aria-label="Confirm removal">
            <span>Remove only unused resources created for this attempt? Existing history and used resources are kept.</span>
            <div class="actions"><button class="btn danger sm" disabled={!online || !!busy} onclick={() => void recover(row, "compensate")}>Remove unused attempt</button>
            <button class="btn sm" disabled={!!busy} onclick={() => compensation = null}>Keep</button></div>
          </div>
        {/if}
        {#if attempt.blocked_reason}<p class="error">{attempt.blocked_reason}</p>{/if}
        <details class="more">
          <summary>More</summary>
          <div class="actions">
            {#if attempt.thread_created && primary !== "history"}<button class="btn sm" disabled={!owns(row)} onclick={() => openHistory(row)}>Open history</button>{/if}
            {#if primary !== "continue"}<button class="btn sm" disabled={!online || !!busy} onclick={() => chooseContinuation(row)}>Continue from here</button>{/if}
            {#if canResumeAttempt(row.history) && primary !== "resume"}<button class="btn sm" disabled={!online || !!busy} onclick={() => void recover(row, "resume")}>Resume</button>{/if}
            {#if attempt.phase !== "active" && attempt.phase !== "compensated" && primary !== "cancel" && primary !== "compensate"}<button class="btn sm" disabled={!online || !!busy} onclick={() => selectRemoval(row)}>Remove unused attempt</button>{/if}
            {#if canStop(row.history) && primary !== "stop"}<button class="btn sm" disabled={!online || !!busy} onclick={() => selectStop(row)}>Stop</button>{/if}
          </div>
          {#if row.history.snapshot?.availability !== "available" && row.history.snapshot}<p class="muted">Upstream issue: {row.history.snapshot.availability.replaceAll("_", " ")}.</p>{/if}
          {#if row.history.lifecycle.length}<p class="muted">Latest upstream change: {row.history.lifecycle.at(-1)!.lifecycle.join(", ").replaceAll("_", " ")}.</p>{/if}
          {#each row.history.handoffs as delivery (delivery.handoff.handoff_id)}
            {@const incoming = delivery.handoff.destination.association.attempt_id === attempt.association.attempt_id}
            <div class="provenance">
              <p>{incoming ? "Continued from" : "Continued on"} {peerLabel(delivery, incoming)}. {delivery.peer_recorded ? "History link recorded on both machines." : "Link pending."}</p>
              <p>{delivery.handoff.context.type === "reference" ? "Includes a scoped context reference." : "History link only. No transcript was copied."} {delivery.handoff.source_stop_revision == null ? "Source stop not confirmed. The source may still be running." : "Source stop confirmed."}</p>
              {#if !delivery.peer_recorded}<button class="btn sm" disabled={!online || !!busy} onclick={() => void retryLink(row, delivery)}>Retry link</button>{/if}
              <details><summary>Link details</summary><p>Source attempt: {delivery.handoff.source.association.attempt_id}</p><p>Destination attempt: {delivery.handoff.destination.association.attempt_id}</p><p>Peer: {delivery.peer_machine_id}</p></details>
            </div>
          {/each}
          {#if row.history.acceptance}
            <div class="evidence"><span>Acceptance evidence recorded</span><button class="btn sm" onclick={() => { if (owns(row)) void store.openLink(row.history.acceptance!.review.web_url); }}>Open review</button>
              {#each row.history.acceptance.commits as commit}<button class="btn sm" onclick={() => { if (owns(row)) void store.openLink(commit.web_url); }}>Commit {commit.sha.slice(0, 12)}</button>{/each}
              {#each row.history.acceptance.ci_runs as run}<button class="btn sm" onclick={() => { if (owns(row)) void store.openLink(run.run.web_url); }}>CI {run.conclusion}{run.attempt === null ? "" : `, attempt ${run.attempt}`}</button>{/each}
            </div>
          {/if}
          {#if online && row.history.admission.state === "active"}
            {#each summary?.changes ?? [] as review}<button class="btn sm" disabled={!!busy} onclick={() => void recordAcceptance(row, review.number)}>Record acceptance from review #{review.number}</button>{/each}
            <TaskProgressControls machineId={row.machineId} threadId={attempt.association.thread_id} attemptId={attempt.association.attempt_id} />
          {/if}
          <details><summary>Attempt details</summary><p>Attempt: {attempt.association.attempt_id}</p><p>Creation step: {attempt.phase.replaceAll("_", " ")}</p></details>
        </details>
      </li>
    {/each}
  </ol>
  {#each Object.entries(next) as [id, cursor]}{#if cursor}<button class="btn sm" disabled={loading[id] || !store.isConnected(id)} onclick={() => void more(id)}>Older attempts on {store.machineLabel(id)}</button>{/if}{/each}
</section>
{/snippet}
{#if header}{@render header(startControls, attemptHistory)}{:else}{@render startControls()}{@render attemptHistory()}{/if}

<style>
  .attempts { container-type:inline-size; font-size:12px; min-width:0; }
  .heading,.row-heading,.actions,.evidence { display:flex; flex-wrap:wrap; align-items:center; gap:8px; }
  .heading { justify-content:space-between; gap:4px; } h2 { font-size:11px; font-weight:500; color:var(--muted); margin:0; }.heading .btn { font-size:10px; padding:3px; }
  ol { list-style:none; padding:0; margin:0; } li { border-top:1px solid var(--border); padding:14px 0; overflow-wrap:anywhere; }
  .row-heading time { margin-left:auto; color:var(--muted); font-size:11px; } .row-heading strong { font-weight:600; }
  .state { display:flex; align-items:center; gap:6px; margin:8px 0; } .state :global(.status-glyph) { margin-left:0; } .muted,.provenance { color:var(--muted); line-height:1.5; }
  .continuation { display:grid; justify-items:start; gap:6px; padding:10px; background:var(--accent-soft); border-radius:4px; }
  .error { color:var(--bad); overflow-wrap:anywhere; } .evidence { margin-block:10px; }
  .start-menu { position:relative; }.start-menu > summary { list-style:none; white-space:nowrap; }.start-menu > summary::-webkit-details-marker { display:none; }.start-controls { position:absolute; right:0; top:calc(100% + 8px); z-index:20; min-width:0; width:380px; max-width:calc(100cqw - 32px); box-sizing:border-box; padding:16px; background:var(--panel-raised); border:1px solid var(--border-strong); border-radius:var(--radius); font-size:12px; }.thread-link { display:block; padding:8px 0 0; color:var(--text); border:0; background:none; text-align:left; cursor:pointer; font:inherit; overflow-wrap:anywhere; }
  .latest { margin:6px 0; }
  .confirmation { display:grid; gap:8px; margin-block:10px; padding:10px; border:1px solid var(--border); border-radius:var(--radius-sm); }
  .more { margin-top:10px; }
  .more > .actions { margin-block:10px; }
  summary { cursor:pointer; width:fit-content; }
  summary:focus-visible { outline:2px solid var(--accent); outline-offset:2px; }
  button:focus-visible,.start-controls:focus-visible { outline:2px solid var(--accent); outline-offset:2px; }
  @container(max-width:520px) { .row-heading time { flex-basis:100%; margin-left:0; } .actions { align-items:flex-start; } }
</style>
