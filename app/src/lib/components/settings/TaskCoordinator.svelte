<script lang="ts">
  import { untrack } from "svelte";
  import { clientCall } from "$lib/api";
  import { store } from "$lib/store.svelte";
  import { settingsScope as scope } from "$lib/settings-scope.svelte";
  import { styledSelect } from "$lib/styled-select";
  import { canTakeOver, concurrentDomains, domainState, repositoryKey, selectionKey } from "$lib/task-coordination";
  import type { ForgeRepositoryRef, PreferenceChange, PreferenceScope as Scope, TaskCoordinationObservation, TaskCoordinationRequest, TaskCoordinationSnapshot, TaskCoordinatorSelection, TaskDomainCreation } from "@melonsmasher/noli-contracts";
  import PreferenceScope from "./PreferenceScope.svelte";
  import SettingsSection from "./SettingsSection.svelte";

  const machineId = $derived(scope.machineId);
  const connected = $derived(store.isConnected(machineId));
  const repositories = $derived.by(() => {
    const values = new Map<string, { repository: ForgeRepositoryRef; label: string }>();
    for (const project of Object.values(store.servers[machineId]?.projects ?? {})) {
      if (!project.repository?.origin || !project.repository.stable) continue;
      const repository = { origin: project.repository.origin, id: project.repository.stable };
      values.set(repositoryKey(repository), { repository, label: project.repository.path });
    }
    return [...values.values()];
  });
  let repositoryId = $state("");
  const repository = $derived(repositories.find(value => repositoryKey(value.repository) === repositoryId)?.repository);
  const entry = $derived(scope.preferences?.entries.find(value => value.key.field === "task_coordinator" && repository && repositoryKey(value.key.repository) === repositoryKey(repository)));
  let open = $state(false);
  let snapshot = $state<TaskCoordinationSnapshot | null>(null);
  let busy = $state(false);
  let loading = $state(false);
  let error = $state("");
  let name = $state("");
  let overlap = $state(false);
  let creationId = $state(crypto.randomUUID());
  let generation = 0;
  const server = $derived(store.servers[machineId]);
  const ownerStamp = $derived(JSON.stringify([machineId, scope.target, repositoryId, server?.generation, server?.info?.server_id, connected]));
  const owner = $derived({ server, stamp: ownerStamp });
  const unavailable = $derived(busy || loading || !connected || !scope.preferencesReady || !repository);
  const selected = $derived(snapshot?.selected);
  const selectedObservation = $derived(snapshot?.domains.find(value => selected && selectionKey(value.status.domain.selection) === selectionKey(selected)));

  async function reload(clearError = true) {
    if (!repository || !connected || !open) return;
    const epoch = ++generation;
    const key = owner;
    const target = repository;
    loading = true; if (clearError) error = "";
    try {
      const response = (await clientCall(machineId, { command: "tasks.coordination", request: { type: "inspect", repository: target } })).result;
      if (epoch !== generation || key !== owner) return;
      if (response.type !== "snapshot") throw new Error("Unexpected coordinator response.");
      snapshot = response.value;
    } catch (cause) {
      if (epoch === generation && key === owner) error = cause instanceof Error ? cause.message : String(cause);
    } finally { if (epoch === generation && key === owner) loading = false; }
  }

  $effect(() => {
    const first = repositories[0];
    if (!repositories.some(value => repositoryKey(value.repository) === repositoryId)) repositoryId = first ? repositoryKey(first.repository) : "";
  });
  $effect.pre(() => {
    owner; open; scope.preferences?.revision;
    untrack(() => {
      generation++; snapshot = null; busy = false; loading = false; error = ""; overlap = false;
      creationId = crypto.randomUUID(); name = "";
      if (open && repository && connected) void reload();
    });
    return () => { generation++; };
  });

  async function change(change: PreferenceChange, target: Scope = scope.preferenceScope) {
    if (unavailable || !repository || target === "fleet" && !scope.preferences?.sync.group_id) return;
    const epoch = generation;
    const key = owner;
    const current = () => epoch === generation && key === owner && store.preferencesCurrent(machineId);
    busy = true; error = "";
    try {
      const outcome = await store.applyPreferences(machineId, target, [{ key: { field: "task_coordinator", repository }, change }], "Repository coordinator", current);
      if (current() && outcome !== "ok") error = "Could not save the coordinator. Refresh before retrying.";
    } catch (cause) { if (current()) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (current()) { busy = false; void reload(false); } }
  }

  async function perform(request: TaskCoordinationRequest, choose = false) {
    if (unavailable || !repository) return;
    const epoch = generation;
    const key = owner;
    const id = machineId;
    const target = repository;
    const current = () => epoch === generation && key === owner && store.preferencesCurrent(id);
    busy = true; error = "";
    try {
      const response = (await clientCall(id, { command: "tasks.coordination", request })).result;
      if (!current()) return;
      if (choose) {
        if (response.type !== "status") throw new Error("The coordinator did not return its domain.");
        const outcome = await store.applyPreferences(id, scope.preferenceScope, [{ key: { field: "task_coordinator", repository: target }, change: { mode: "set", value: { field: "task_coordinator", value: response.value.domain.selection } } }], "Repository coordinator", current);
        if (current() && outcome !== "ok") error = "The domain was created, but could not be selected. Refresh and select the existing domain.";
      }
    } catch (cause) { if (current()) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (current()) { busy = false; void reload(false); } }
  }

  function create(creation: TaskDomainCreation) {
    if (!repository || !name.trim()) return;
    void perform({ type: "create", repository, request_id: creationId, name: name.trim(), creation }, true);
  }

  function stopAdmissions(observation: TaskCoordinationObservation) {
    if (!repository) return;
    void perform({ type: "stop_admissions", repository, selection: observation.status.domain.selection, expected_revision: observation.status.domain.revision });
  }

  function stopWriter(observation: TaskCoordinationObservation) {
    const writer = observation.status.writer;
    if (!repository || !writer) return;
    void perform({ type: "stop_writer", repository, selection: observation.status.domain.selection, attempt_id: writer.association.attempt_id, expected_revision: writer.admission.revision });
  }

  function select(selection: TaskCoordinatorSelection | null) {
    void change({ mode: "set", value: { field: "task_coordinator", value: selection } });
  }
</script>

<SettingsSection id="repository-coordinator" title="Repository coordinator" description="Optional. Lets one machine at a time write to a repository." collapsed={!open}>
  {#snippet headerAction()}<button class="btn ghost sm" type="button" aria-expanded={open} onclick={() => (open = !open)}>{open ? "Hide" : "Show"}</button>{/snippet}
    {#if open}
    <div class="pane">
      {#if !connected}<p class="hint" role="status">Connect a machine to manage coordination.</p>
      {:else if !repositories.length}<p class="hint">Connect a project's native GitHub or GitLab repository first.</p>
      {:else}
        <div class="row">
          <label class="repository">Repository<select class="select" use:styledSelect bind:value={repositoryId} disabled={busy}>
            {#each repositories as value (repositoryKey(value.repository))}<option value={repositoryKey(value.repository)}>{value.label}</option>{/each}
          </select></label>
          <button class="btn ghost sm" disabled={busy || loading} onclick={() => void reload()}>Refresh</button>
        </div>
        {#if loading}<p class="hint" role="status">Loading known domains…</p>{/if}
        {#if snapshot}
          <div class="row">
            <span>{selected ? `Coordinator: ${selected.name}` : "Local-only admission"}</span>
            <PreferenceScope {entry} label="repository coordinator" scope={scope.preferenceScope} disabled={unavailable} fleetDisabled={!scope.preferences?.sync.group_id} onchange={(value, target) => void change(value, target)} />
          </div>
          {#if snapshot.conflict}<p class="error" role="alert">Coordinator settings conflict. Default admissions are blocked until you choose a domain.</p>{/if}
          {#if concurrentDomains(snapshot)}<p class="warning" role="status">These domains may run at the same time. Stop old work or keep them separate.</p>{/if}
          {#each snapshot.unavailable_domains as value (selectionKey(value))}
            <p class="warning">{value.name} is unreachable. Domain <span class="identity">{value.domain_id}</span> on <span class="identity">{value.coordinator_id}</span>. No delegated default admission.</p>
          {/each}
          {#each snapshot.domains as observation (selectionKey(observation.status.domain.selection))}
            {@const domain = observation.status.domain}
            {@const writer = observation.status.writer}
            <article class="domain" aria-label={`Coordination domain ${domain.selection.name}`}>
              <strong>{domain.selection.name}</strong>
              <p class="hint">{domainState(observation)}</p>
              <p class="hint">{observation.reachable ? "Observed" : "Cached"} {new Date(observation.observed_ms).toLocaleString()}</p>
              <dl><dt>Domain</dt><dd>{domain.selection.domain_id}</dd><dt>Coordinator</dt><dd>{domain.selection.coordinator_id}</dd></dl>
              {#if domain.predecessor}<p class="hint">{domain.transition === "separate" ? "Separate from" : "Verified stop of"} {domain.predecessor.name}. The domains are not a shared owner.</p>{/if}
              {#if writer}
                <dl><dt>Attempt</dt><dd>{writer.association.attempt_id}</dd><dt>Controller</dt><dd>{writer.controller_id}</dd><dt>State</dt><dd>{writer.admission.state.replaceAll("_", " ")}</dd></dl>
              {/if}
              <div class="actions">
                {#if !selected || selectionKey(selected) !== selectionKey(domain.selection)}<button class="btn sm" disabled={unavailable || !observation.reachable || domain.stopped_ms !== null} onclick={() => select(domain.selection)}>Use this domain</button>{/if}
                <button class="btn sm" disabled={unavailable || !observation.reachable || domain.stopped_ms !== null} onclick={() => stopAdmissions(observation)}>Stop admissions</button>
                {#if writer}<button class="btn sm" disabled={unavailable || !observation.reachable} onclick={() => stopWriter(observation)}>Stop writer</button>{/if}
              </div>
            </article>
          {/each}
          {#if selected}<button class="btn ghost sm" disabled={unavailable || !canTakeOver(selectedObservation)} onclick={() => select(null)}>Use local-only admission</button>{/if}
          <div class="create">
            <label>Coordinator name<input class="input" bind:value={name} maxlength={80} disabled={unavailable} oninput={() => { creationId = crypto.randomUUID(); }} /></label>
            <p class="hint">Create on {store.machineLabel(machineId)}. {scope.fleet ? "Fleet selection keeps machine overrides." : "Only this machine's selection changes."}</p>
            {#if selected}
              <button class="btn sm" disabled={unavailable || !name.trim() || !canTakeOver(selectedObservation)} onclick={() => { if (selected) create({ mode: "takeover", predecessor: selected }); }}>Take over after verified stop</button>
              <label class="acknowledge"><input type="checkbox" bind:checked={overlap} disabled={unavailable} />The old domain may keep running. Create a separate domain.</label>
              <button class="btn sm" disabled={unavailable || !name.trim() || !overlap} onclick={() => { if (selected) create({ mode: "separate", predecessor: selected, acknowledge_overlap: true }); }}>Create separate domain</button>
            {:else}
              <button class="btn sm" disabled={unavailable || !name.trim() || !!snapshot.domains.length || !!snapshot.unavailable_domains.length} onclick={() => create({ mode: "initial" })}>Create coordinator</button>
            {/if}
          </div>
        {/if}
      {/if}
      {#if error}<p class="error" role="alert">{error}</p>{/if}
    </div>
    {/if}
</SettingsSection>

<style>
  .pane { padding: 4px 16px 12px; }
  .row, .actions { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; }
  .row { margin-block: 12px; }
  label { display: grid; gap: 6px; font-size: var(--fs-sm); }
  .repository { flex: 1; min-width: 0; }
  .select { max-width: 100%; }
  .hint { color: var(--muted); font-size: var(--fs-sm); line-height: 1.5; }
  .domain { padding-block: 12px; border-bottom: 1px solid var(--border); }
  .domain strong { font-size: var(--fs-sm); font-weight: 500; }
  dl { display: grid; grid-template-columns: max-content minmax(0, 1fr); gap: 4px 12px; font-size: var(--fs-sm); }
  dt { color: var(--muted); }
  dd { margin: 0; overflow-wrap: anywhere; }
  .identity { overflow-wrap: anywhere; }
  .create { display: grid; justify-items: start; gap: 10px; margin-top: 16px; }
  .acknowledge { display: flex; align-items: start; line-height: 1.5; }
  .error { color: var(--bad); font-size: var(--fs-sm); }
  .warning { font-size: var(--fs-sm); line-height: 1.5; }
  @media (max-width: 640px) { .repository { flex-basis: 100%; } dl { grid-template-columns: 1fr; } dd { margin-bottom: 6px; } .create, .create label { width: 100%; } }
</style>
