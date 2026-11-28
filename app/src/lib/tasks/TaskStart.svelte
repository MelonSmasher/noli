<script lang="ts">
  import { clientCall } from "$lib/api";
  import type { ForgeResourceHandle, ProjectBranches, TaskAttempt, TaskAttemptRole, TaskStartRequest } from "@melonsmasher/noli-contracts";
  import { store } from "$lib/store.svelte";
  import { newChatSettings } from "$lib/chat-defaults";
  import { preferredBase } from "$lib/remote-branch-preferences";
  import { styledSelect } from "$lib/styled-select";

  let { machineId, projectId, issue, startAttempt, onStarted, onRecovery, onOpenThread }: {
    machineId: string; projectId: string; issue: ForgeResourceHandle;
    startAttempt?: (request: TaskStartRequest) => Promise<TaskAttempt>;
    onStarted?: (attempt: TaskAttempt) => Promise<void>;
    onRecovery: () => void;
    onOpenThread?: (threadId: string) => void;
  } = $props();
  let branches = $state<ProjectBranches | null>(null);
  let base = $state("");
  let role = $state<TaskAttemptRole>("writer");
  let busy = $state(false);
  let loading = $state(true);
  let error = $state("");
  let generation = 0;
  const identity = $derived(JSON.stringify([machineId, projectId, issue, store.servers[machineId]?.generation, store.servers[machineId]?.info?.server_id, store.servers[machineId]?.info?.forges]));
  let reload = $state(0);
  const connected = $derived(store.isConnected(machineId));
  const server = $derived(store.servers[machineId]);
  const publication = $derived(server?.info?.forges);
  const authority = $derived({ server, publication, identity, connected });

  $effect.pre(() => {
    const captured = authority;
    reload;
    connected;
    const current = ++generation;
    const machine = machineId;
    const project = projectId;
    branches = null; base = ""; role = "writer"; error = ""; loading = true; busy = false;
    const stopSettings = store.watchSettings(machine);
    if (connected) {
      void store.listBranches(machine, project).then(list => {
        if (current !== generation || captured !== authority) return;
        branches = list;
        const source = store.projects.find(p => p.machineId === machine && p.project.id === project)?.project;
        const preference = source?.repository?.key ? store.settings[machine]?.remote_branch_preferences?.[source.repository.key] : undefined;
        base = preferredBase(list, source?.default_branch ?? null, preference) ?? "";
      }).catch(reason => {
        if (current === generation && captured === authority) error = reason instanceof Error ? reason.message : String(reason);
      }).finally(() => { if (current === generation && captured === authority) loading = false; });
    } else { loading = false; }
    return () => { generation++; stopSettings(); };
  });

  async function open(attempt: TaskAttempt) {
    if (onOpenThread) onOpenThread(attempt.association.thread_id);
    else {
      store.view = "inbox";
      await store.openThread(machineId, attempt.association.thread_id);
    }
  }
  async function act() {
    if (busy || !connected) return;
    const current = generation;
    const captured = authority;
    const machine = machineId;
    const project = projectId;
    const handle = issue;
    busy = true; error = "";
    try {
      const profile = store.settings[machine]?.omp?.default_profile ?? "default";
      const settings = newChatSettings(profile, store.servers[machine]?.info?.model_catalogs?.[profile] ?? null);
      const request: TaskStartRequest = { project_id: project, issue: handle, role, base, settings };
      const result = startAttempt ? await startAttempt(request) : (await clientCall(machine, { command: "tasks.start", request })).result;
      if (current !== generation || captured !== authority) return;
      if (onStarted) await onStarted(result);
      if (current !== generation || captured !== authority) return;
      if (result.thread_created) await open(result);
    } catch (reason) {
      if (current === generation && captured === authority) {
        error = reason instanceof Error ? reason.message : String(reason);
        onRecovery();
      }
    } finally { if (current === generation && captured === authority) busy = false; }
  }
</script>

<section class="task-start" aria-label="Start task" aria-busy={loading || busy}>
  <div class="controls">
    <label>Base branch
      <select use:styledSelect bind:value={base} disabled={loading || busy || !connected}>
        <option value="" disabled>Choose a branch</option>
        {#each branches?.branches ?? [] as branch (branch.reference)}<option value={branch.reference}>{branch.name}</option>{/each}
      </select>
    </label>
    <label>Role
      <select use:styledSelect bind:value={role} disabled={busy || !connected}>
        <option value="writer">Writer</option><option value="reviewer">Reviewer</option><option value="researcher">Researcher</option>
      </select>
    </label>
    <button class="btn primary sm" disabled={!base || busy || loading || !connected || !store.settings[machineId]} onclick={() => void act()}>{busy ? "Working" : "Start task"}</button>
  </div>
  {#if !connected}<p class="muted">Reconnect to start a task.</p>{/if}
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  {#if error}<button class="btn sm" disabled={busy || !connected} onclick={() => { reload++; onRecovery(); }}>Reload attempts</button>{/if}
</section>

<style>
  .task-start { border-block:1px solid var(--border); padding:12px 0; margin:12px 0; font-size:12px; }
  .controls { display:flex; flex-wrap:wrap; gap:8px; align-items:end; }
  label { display:grid; gap:4px; color:var(--muted); min-width:0; }
  select { max-width:100%; min-width:140px; }
  .error { color:var(--bad); overflow-wrap:anywhere; }
  .muted { color:var(--muted); }
  button:focus-visible,select:focus-visible { outline:2px solid var(--accent); outline-offset:2px; }
  @container tasks (max-width:520px) { .controls label { flex:1 1 140px; } select { width:100%; min-width:0; } }
</style>
