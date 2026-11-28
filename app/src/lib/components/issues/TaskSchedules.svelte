<script lang="ts">
  import { untrack } from "svelte";
  import { store } from "$lib/store.svelte";
  import { clientCall } from "$lib/api";
  import { styledSelect } from "$lib/styled-select";
  import { MODEL_ROLES } from "$lib/model-roles";
  import { APPROVAL_LABEL, APPROVAL_MODES } from "$lib/labels";
  import { NativeSettingsController } from "$lib/native-settings.svelte";
  import { resolveApprovalMode } from "$lib/native-settings";
  import type { ScheduleRequest, ScheduleResponse, ScheduleHistoryCursor, ScheduleSpec, ScheduleTiming, TaskSchedule, ScheduleRun } from "@melonsmasher/noli-contracts";

  let { initialMachineId = "", projectScope }: { initialMachineId?: string; projectScope?: { machineId: string; projectId: string } } = $props();
  let machineId = $state(untrack(() => projectScope?.machineId ?? (initialMachineId || store.open?.machineId || store.machines[0]?.machine.id || "")));
  let ownerMachineId = $state("");
  let goalBudgetSupport = $state("");
  let schedules = $state<TaskSchedule[]>([]);
  let selected = $state<TaskSchedule | null>(null);
  let editing = $state(false);
  let busy = $state(false);
  let error = $state("");
  let runs = $state<ScheduleRun[]>([]);
  let next = $state<number[]>([]);
  let historyCursor = $state<ScheduleHistoryCursor | null>(null);
  let historyBusy = $state(false);
  let historySequence = 0;
  let listSequence = 0;
  let generation = 0;
  let deleting = $state<{ id: string; revision: number } | null>(null);
  let timingKind = $state<ScheduleTiming["kind"]>("daily");
  let onceInstant = $state(Date.now() + 3600_000);
  const once = $derived(localDateTime(onceInstant));
  let onceError = $state("");
  const localZone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const supportedZones = (Intl as typeof Intl & { supportedValuesOf?: (key: string) => string[] }).supportedValuesOf?.("timeZone") ?? [localZone, "UTC"];
  let intervalMinutes = $state(60);
  let timezone = $state(Intl.DateTimeFormat().resolvedOptions().timeZone);
  let localTime = $state("09:00");
  let fold = $state<"earlier" | "later">("earlier");
  let gap = $state<"skip" | "shift_forward">("skip");
  let anchor = $state(Date.now());
  const connected = $derived(!!machineId && store.isConnected(machineId));
  const projects = $derived(Object.values(store.servers[machineId]?.projects ?? {}).filter(project => !projectScope || project.id === projectScope.projectId));
  const server = $derived(store.servers[machineId]);
  const acquisitionStamp = $derived(JSON.stringify([machineId, projectScope?.projectId, server?.generation, server?.info?.server_id, connected]));
  const acquisition = $derived({ server, stamp: acquisitionStamp });
  let spec = $state<ScheduleSpec>(untrack(() => defaults(machineId)));
  const activeProfile = $derived(store.settings[machineId]?.omp?.default_profile ?? "default");
  const environmentName = $derived(store.settings[machineId]?.omp?.profiles?.find(profile => profile.id === (spec.settings.profile ?? activeProfile))?.name ?? (spec.settings.profile && spec.settings.profile !== activeProfile ? "Original environment" : "Machine environment"));
  const catalog = $derived(server?.info?.model_catalogs?.[spec.settings.profile ?? activeProfile]);
  // An inherited (`agent_default`) schedule shows the machine's resolved OMP approval mode.
  const approvalController = new NativeSettingsController();
  const approvalSetting = $derived(approvalController.snapshot?.settings.find(setting => setting.key === "tools.approvalMode"));
  const shownApproval = $derived(resolveApprovalMode(spec.settings.approval, approvalSetting));
  $effect(() => {
    const profile = spec.settings.profile ?? activeProfile;
    if (!machineId) return;
    approvalController.machineId = machineId;
    approvalController.profile = profile;
    if (connected) void approvalController.load(machineId, profile);
  });
  const modelChoices = $derived(catalog?.models ?? []);
  const roleChoices = $derived(MODEL_ROLES.filter(role => catalog?.roles.some(value => value.name === role.name)));
  const zoneChoices = $derived([...new Set([timezone, localZone, "UTC", ...supportedZones])]);
  const timingStamp = $derived(JSON.stringify([timingKind, onceInstant, intervalMinutes, anchor, timezone, localTime, fold, gap]));
  $effect.pre(() => { void timingStamp; next = []; });
  $effect.pre(() => { if (projectScope) machineId = projectScope.machineId; });

  function defaults(machine: string): ScheduleSpec {
    return { name: "", machine_id: machine, project_id: projectScope?.projectId ?? null, worktree: !!projectScope && projects.some(project => project.id === projectScope?.projectId && project.is_git), base: null,
      settings: { approval: "agent_default", model: null, thinking: null, profile: null, prewalk: null, auto_compaction: null, extended_context: null },
      prompt: "", timing: { kind: "daily", timezone: Intl.DateTimeFormat().resolvedOptions().timeZone, hour: 9, minute: 0, fold: "earlier", gap: "skip" },
      missed: "skip", lateness_ms: 60_000, max_runs_per_day: 1, max_runtime_ms: 3600_000, goal_token_budget: null };
  }
  function localDateTime(at: number): string {
    const date = new Date(at);
    return new Date(at - date.getTimezoneOffset() * 60_000).toISOString().slice(0, -1);
  }
  function changeOnce(value: string, exact = false) {
    const at = Date.parse(value);
    const normalized = value.length === 16 ? `${value}:00.000` : value.includes(".") ? value.replace(/\.(\d{1,3})$/, (_, fraction: string) => `.${fraction.padEnd(3, "0")}`) : `${value}.000`;
    if (!Number.isFinite(at) || (exact ? !/(?:Z|[+-]\d{2}:\d{2})$/i.test(value) : localDateTime(at) !== normalized)) {
      onceError = exact ? "Enter a timestamp with Z or an explicit UTC offset." : "This local time does not exist. Choose another time or enter an explicit offset.";
      return;
    }
    if (!exact) {
      const chosenOffset = new Date(at).getTimezoneOffset();
      for (let hour = -36; hour <= 36; hour++) {
        const otherOffset = new Date(at + hour * 3600_000).getTimezoneOffset();
        const alternative = at + (otherOffset - chosenOffset) * 60_000;
        if (alternative !== at && localDateTime(alternative) === normalized) {
          onceError = "This local time occurs twice. Choose an explicit UTC offset in Exact time with offset.";
          return;
        }
      }
    }
    onceError = ""; onceInstant = at;
  }
  function timing(): ScheduleTiming {
    if (timingKind === "once") return { kind: "once", at_ms: onceInstant };
    if (timingKind === "interval") return { kind: "interval", anchor_ms: anchor, every_ms: intervalMinutes * 60_000 };
    const [hour, minute] = localTime.split(":");
    return { kind: "daily", timezone, hour: Number(hour), minute: Number(minute), fold, gap };
  }
  async function request(request: ScheduleRequest): Promise<ScheduleResponse> {
    return (await clientCall(machineId, { command: "tasks.schedules", request })).result;
  }
  function fail(reason: unknown) { error = reason instanceof Error ? reason.message : String(reason); }
  async function refresh() {
    const scope = acquisition;
    const sequence = ++listSequence;
    try {
      const value = await request({ action: "list" });
      if (scope === acquisition && sequence === listSequence && value.kind === "list") {
        schedules = projectScope ? value.schedules.filter(schedule => schedule.spec.project_id === projectScope?.projectId) : value.schedules; ownerMachineId = value.machine_id; goalBudgetSupport = value.goal_budget_support;
        if (selected && !editing) selected = schedules.find(item => item.id === selected!.id) ?? null;
      }
    } catch (reason) { if (scope === acquisition && sequence === listSequence) fail(reason); }
  }
  $effect.pre(() => {
    void acquisition; generation++;
    schedules = []; selected = null; runs = []; editing = false; deleting = null; error = ""; busy = false; next = []; ownerMachineId = ""; goalBudgetSupport = "";
    historySequence++; listSequence++; historyCursor = null;
    historyBusy = false;
    if (!connected) return;
    void refresh();
    const stop = store.watchSettings(machineId);
    return () => { generation++; historySequence++; listSequence++; stop(); };
  });
  function edit(schedule: TaskSchedule | null) {
    if (projectScope && schedule && schedule.spec.project_id !== projectScope.projectId) return;
    historySequence++; historyBusy = false; selected = schedule; editing = true; deleting = null; runs = []; historyCursor = null; next = []; error = "";
    onceError = "";
    spec = schedule ? structuredClone($state.snapshot(schedule.spec)) : defaults(ownerMachineId);
    if (!schedule) spec.settings.profile = store.settings[machineId]?.omp?.default_profile ?? null;
    const value = spec.timing; timingKind = value.kind;
    if (value.kind === "once") onceInstant = value.at_ms;
    if (value.kind === "interval") { intervalMinutes = value.every_ms / 60_000; anchor = value.anchor_ms; }
    if (value.kind === "daily") { timezone = value.timezone; localTime = `${String(value.hour).padStart(2,"0")}:${String(value.minute).padStart(2,"0")}`; fold = value.fold; gap = value.gap; }
  }
  async function perform(action: ScheduleRequest) {
    if (!connected || busy) return;
    if (projectScope && action.action === "save" && (action.spec.project_id !== projectScope.projectId || action.spec.machine_id !== ownerMachineId)) return;
    if (projectScope && "id" in action && action.id && !schedules.some(schedule => schedule.id === action.id)) return;
    if ((action.action === "save" || action.action === "preview") && timingKind === "once" && onceError) return;
    const scope = acquisition; const epoch = generation; const previewTiming = timingStamp; busy = true; error = "";
    try {
      const value = await request(action);
      if (scope !== acquisition || epoch !== generation) return;
      if (value.kind === "schedule") { selected = value.schedule.deleted || projectScope && value.schedule.spec.project_id !== projectScope.projectId ? null : value.schedule; editing = false; deleting = null; }
      if (value.kind === "preview" && previewTiming === timingStamp) next = value.next_ms;
      if (value.kind === "history") { runs = value.runs; editing = false; }
      if (value.kind === "run" && selected) await history(selected);
      if (scope === acquisition && epoch === generation) await refresh();
    } catch (reason) { if (scope === acquisition && epoch === generation) fail(reason); }
    finally { if (scope === acquisition && epoch === generation) busy = false; }
  }
  async function history(schedule: TaskSchedule, older = false) {
    if (projectScope && schedule.spec.project_id !== projectScope.projectId) return;
    if (!connected || (older && (historyCursor === null || historyBusy))) return;
    const scope = acquisition;
    const sequence = ++historySequence;
    historyBusy = true;
    const before = older ? historyCursor : null;
    if (!older) { selected = schedule; runs = []; editing = false; historyCursor = null; }
    error = "";
    try {
      const value = await request({ action: "history", schedule_id: schedule.id, before, limit: 100 });
      if (scope !== acquisition || sequence !== historySequence || selected?.id !== schedule.id || value.kind !== "history") return;
      runs = older ? [...runs, ...value.runs] : value.runs;
      historyCursor = value.next_cursor ?? null;
    } catch (reason) { if (scope === acquisition && sequence === historySequence) fail(reason); }
    finally { if (scope === acquisition && sequence === historySequence) historyBusy = false; }
  }
  const time = (value: number | null | undefined) => value == null ? "Not observed" : new Date(value).toLocaleString();
  const costCaveats = $derived([...new Set(runs.map(run => run.cost_caveat).filter(Boolean))]);
</script>

<section class="schedules" aria-label="Scheduled tasks">
  <div class="toolbar">
    {#if !projectScope}<label>Execution machine<select use:styledSelect bind:value={machineId} disabled={busy}>{#each store.machines as { machine } (machine.id)}<option value={machine.id}>{store.machineLabel(machine.id)}</option>{/each}</select></label>{/if}
    <button class="btn sm" disabled={!connected || busy || !ownerMachineId} onclick={() => edit(null)}>New schedule</button>
    <button class="btn sm" disabled={!connected || busy} onclick={() => void refresh()}>Refresh</button>
  </div>
  <p class="policy">Runs on {store.machineLabel(machineId)}, even when Noli is closed.</p>
  {#if !connected}<p role="status">{store.machineLabel(machineId)} is offline. Reconnect to manage its schedules.</p>{/if}
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  <div class="layout">
    <div class="list">
      {#if connected && !schedules.length}<p>{projectScope ? "No schedules for this project." : "No schedules on this machine."}</p>{/if}
      {#each schedules as schedule (schedule.id)}
        <div class="row" class:chosen={selected?.id === schedule.id}>
          <button class="name" disabled={!connected || busy} onclick={() => void history(schedule)}>{schedule.spec.name}<small>{schedule.paused ? "Paused" : schedule.next_ms == null ? "No future run" : `Next ${time(schedule.next_ms)}`}</small></button>
          <div class="actions">
            <button class="btn sm" disabled={!connected || busy} onclick={() => edit(schedule)}>Edit</button>
            <button class="btn sm" disabled={!connected || busy} onclick={() => void perform({ action: schedule.paused ? "resume" : "pause", id: schedule.id, expected_revision: schedule.revision })}>{schedule.paused ? "Resume" : "Pause"}</button>
            <button class="btn sm" disabled={!connected || busy} onclick={() => void perform({ action: "run_now", id: schedule.id, expected_revision: schedule.revision })}>Run now</button>
            {#if deleting?.id === schedule.id && deleting.revision === schedule.revision}<span>Delete {schedule.spec.name}?</span><button class="btn sm danger" disabled={!connected || busy} onclick={() => void perform({ action: "delete", id: schedule.id, expected_revision: schedule.revision })}>Delete schedule</button><button class="btn sm" disabled={busy} onclick={() => deleting = null}>Cancel</button>{:else}<button class="btn sm" disabled={!connected || busy} onclick={() => deleting = { id: schedule.id, revision: schedule.revision }}>Delete</button>{/if}
          </div>
        </div>
      {/each}
    </div>
    <div class="detail">
      {#if editing}
        <form onsubmit={event => { event.preventDefault(); void perform({ action: "save", id: selected?.id ?? null, expected_revision: selected?.revision ?? null, spec: { ...$state.snapshot(spec), timing: timing() } }); }}>
          <fieldset disabled={!connected || busy}>
            <label>Name<input class="input" bind:value={spec.name} required maxlength="200" /></label>
            {#if !projectScope}<label>Project<select use:styledSelect value={spec.project_id ?? ""} onchange={event => { spec.project_id = event.currentTarget.value || null; spec.worktree = !!spec.project_id && projects.find(project => project.id === spec.project_id)?.is_git === true; spec.base = null; }}><option value="">Temporary workspace</option>{#each projects as project (project.id)}<option value={project.id}>{project.name}</option>{/each}</select></label>{/if}
            {#if spec.project_id}<label>Workspace<select use:styledSelect bind:value={spec.worktree}><option value={true}>New isolated worktree</option><option value={false}>Current checkout, reservation required</option></select></label>{#if spec.worktree}<label>Git base<input class="input" value={spec.base ?? ""} placeholder="Current HEAD" onchange={event => spec.base = event.currentTarget.value || null} /></label>{/if}{/if}
            <details class="wide"><summary>Agent settings</summary><div class="advanced-fields">
            <p class="policy wide">Agent environment: {environmentName}{spec.settings.profile && spec.settings.profile !== activeProfile ? ". Keeps its original environment." : ""}</p>
            <label>Model<select use:styledSelect value={spec.settings.model ?? ""} onchange={event => spec.settings.model = event.currentTarget.value || null}><option value="">Machine default</option>{#if spec.settings.model && !modelChoices.some(model => model.id === spec.settings.model) && !roleChoices.some(role => `@${role.name}` === spec.settings.model)}<option value={spec.settings.model}>{spec.settings.model} (not in current catalog)</option>{/if}{#each roleChoices as role}<option value={`@${role.name}`}>{role.name} role</option>{/each}{#each modelChoices as model (model.id)}<option value={model.id}>{model.name}</option>{/each}</select></label>
            <label>Effort<select use:styledSelect value={spec.settings.thinking ?? ""} onchange={event => spec.settings.thinking = event.currentTarget.value || null}><option value="">Machine default</option>{#if spec.settings.thinking && !["auto", "off", "minimal", "low", "medium", "high", "xhigh"].includes(spec.settings.thinking)}<option value={spec.settings.thinking}>{spec.settings.thinking}</option>{/if}{#each ["auto", "off", "minimal", "low", "medium", "high", "xhigh"] as effort}<option value={effort}>{effort === "auto" ? "Auto" : effort}</option>{/each}</select></label>
            <label>Permissions<select use:styledSelect value={shownApproval ?? ""} onchange={event => { if (event.currentTarget.value) spec.settings.approval = event.currentTarget.value as typeof APPROVAL_MODES[number]; }}>{#if !shownApproval}<option value="" disabled>{approvalController.loading ? "Loading…" : "Unavailable"}</option>{/if}{#each APPROVAL_MODES as mode}<option value={mode}>{APPROVAL_LABEL[mode]}</option>{/each}</select></label>
            </div></details>
            <label class="wide">Prompt<textarea class="input" rows="5" bind:value={spec.prompt} required></textarea></label>
            <label>When<select use:styledSelect bind:value={timingKind}><option value="once">One shot</option><option value="daily">Daily local time</option><option value="interval">Fixed interval</option></select></label>
            {#if timingKind === "once"}<label>Local date and time<input class="input" type="datetime-local" step="0.001" value={once} onchange={event => changeOnce(event.currentTarget.value)} required /></label><p class="policy">{localZone}. {new Date(onceInstant).toLocaleString(undefined, { timeZoneName: "shortOffset" })}</p><details class="wide"><summary>Exact time with offset</summary><label>Timestamp<input class="input" value={new Date(onceInstant).toISOString()} onchange={event => changeOnce(event.currentTarget.value, true)} /></label><p class="policy">Use an explicit offset to choose either occurrence of a repeated local time.</p></details>{#if onceError}<p class="wide error" role="alert">{onceError}</p>{/if}
            {:else if timingKind === "interval"}<label>Every, minutes<input class="input" type="number" min="1" bind:value={intervalMinutes} required /></label>
            {:else}<label>Local time<input class="input" type="time" bind:value={localTime} required /></label><label>Time zone<select use:styledSelect bind:value={timezone}>{#each zoneChoices as zone}<option value={zone}>{zone}</option>{/each}</select></label>
              <details class="wide"><summary>Daylight saving time</summary><div class="advanced-fields"><label>Repeated time<select use:styledSelect bind:value={fold}><option value="earlier">First occurrence only</option><option value="later">Second occurrence only</option></select></label><label>Missing time<select use:styledSelect bind:value={gap}><option value="skip">Skip that day</option><option value="shift_forward">Shift forward by DST gap</option></select></label></div></details>
            {/if}
            <label>After downtime<select use:styledSelect bind:value={spec.missed}><option value="skip">Skip missed runs</option><option value="coalesce">Run once, skip the backlog</option></select></label>
            <details class="wide"><summary>Execution limits</summary><div class="advanced-fields">
            <label>Late after, seconds<input class="input" type="number" min="1" max="86400" value={spec.lateness_ms / 1000} onchange={event => spec.lateness_ms = Number(event.currentTarget.value) * 1000} /></label>
            <label>Runs per UTC day<input class="input" type="number" min="1" max="1000" bind:value={spec.max_runs_per_day} /></label>
            <label>Stop after, minutes<input class="input" type="number" min="1" max="1440" value={spec.max_runtime_ms / 60000} onchange={event => spec.max_runtime_ms = Number(event.currentTarget.value) * 60000} /></label>
            <label>Goal token budget, optional<input class="input" type="number" min="1" max="9007199254740991" step="1" value={spec.goal_token_budget ?? ""} placeholder="Ordinary prompt" onchange={event => spec.goal_token_budget = event.currentTarget.value === "" ? null : Number(event.currentTarget.value)} /></label>
            {#if spec.goal_token_budget != null}<p class="policy">Runs without goal support are refused. Paused goals don't resume on their own.</p>{#if goalBudgetSupport}<details class="wide"><summary>Goal support details</summary><p class="policy">{goalBudgetSupport}</p></details>{/if}{/if}
            </div></details>
            <details class="wide"><summary>Run behavior</summary><p class="policy">Runs never overlap. To stop an active run, stop it in its thread.</p></details>
            <div class="wide actions"><button class="btn" type="submit" disabled={timingKind === "once" && !!onceError}>Save schedule</button><button class="btn" type="button" disabled={timingKind === "once" && !!onceError} onclick={() => void perform({ action: "preview", timing: timing(), after_ms: Date.now() })}>Preview next runs</button><button class="btn" type="button" onclick={() => editing = false}>Cancel</button></div>
            {#if next.length}<ul class="wide">{#each next as value}<li>{time(value)}</li>{/each}</ul>{/if}
          </fieldset>
        </form>
      {:else if selected}
        <div class="actions"><span>{selected.spec.name}</span><button class="btn sm" disabled={busy || !connected} onclick={() => void history(selected!)}>Refresh history</button></div>
        <p class="policy">Finished is when this machine observed the outcome.</p>
        {#each costCaveats as caveat}<p class="policy">{caveat}</p>{/each}
        {#if historyBusy}<p role="status">Loading run history…</p>{:else if !runs.length}<p>No recorded runs.</p>{/if}
        {#each runs as run (run.id)}
          <article class="run"><strong>{run.manual ? "Manual" : "Scheduled"}: {run.state.replaceAll("_", " ")}</strong>
            <dl><dt>Scheduled</dt><dd>{time(run.scheduled_ms)}</dd><dt>Started</dt><dd>{time(run.started_ms)}</dd><dt>Finished</dt><dd>{time(run.ended_ms)}</dd><dt>Observed API cost</dt><dd>{run.observed_cost_usd == null ? "Unavailable" : `$${run.observed_cost_usd.toFixed(4)}`}</dd></dl>
            <details><summary>Run details</summary>{#if run.detail}<p>{run.detail}</p>{/if}<dl><dt>Machine</dt><dd>{store.machineLabel(machineId)}</dd><dt>Schedule revision</dt><dd>{run.schedule_revision}</dd><dt>Recorded</dt><dd>{time(run.recorded_ms)}</dd><dt>Run</dt><dd>{run.id}</dd><dt>Thread</dt><dd>{run.thread_id}</dd><dt>Command</dt><dd>{run.command_id}</dd><dt>Turn</dt><dd>{run.turn_id}</dd><dt>Session binding</dt><dd>{run.native_binding_id ?? "Not observed"}</dd><dt>Goal</dt><dd>{run.native_goal_id ?? "Not observed"}</dd></dl></details>
            <button class="btn sm" disabled={!connected || run.started_ms == null} onclick={() => { store.view = "inbox"; void store.openThread(machineId, run.thread_id); }}>Open thread</button>
          </article>
        {/each}
        {#if historyCursor !== null}<button class="btn sm" disabled={busy || historyBusy || !connected} onclick={() => void history(selected!, true)}>Older runs</button>{/if}
      {:else}<p>Select a schedule to inspect its run history.</p>{/if}
    </div>
  </div>
</section>

<style>
  .schedules { container:schedules / inline-size; min-height:300px; flex:1 0 300px; display:flex; flex-direction:column; color:var(--text); }
  .toolbar,.actions { display:flex; align-items:center; flex-wrap:wrap; gap:8px; }
  .toolbar { padding:10px 16px; border-bottom:1px solid var(--border); }
  .policy { color:var(--muted); font-size:12px; line-height:1.5; }
  .schedules > p { margin:8px 16px; }
  .layout { display:grid; grid-template-columns:minmax(220px,34%) minmax(0,1fr); flex:1; min-height:240px; }
  .list,.detail { overflow:auto; min-width:0; padding:12px 16px; }
  .list { border-right:1px solid var(--border); }
  .row { padding:10px 0; border-bottom:1px solid var(--border); }
  .name { display:block; text-align:left; width:100%; background:none; border:0; color:inherit; padding:4px 0 10px; }
  small { display:block; color:var(--muted); margin-top:4px; }
  .chosen .name { color:var(--accent); }
  fieldset { border:0; padding:0; margin:0; display:grid; grid-template-columns:1fr 1fr; gap:12px; min-width:0; }
  label { display:flex; flex-direction:column; gap:5px; font-size:12px; min-width:0; }
  input,select,textarea { max-width:100%; min-width:0; }
  .wide { grid-column:1/-1; }
  .advanced-fields { display: grid; grid-template-columns: 1fr 1fr; gap: 12px; padding-top: 10px; }
  .run { border-bottom:1px solid var(--border); padding:14px 0; overflow-wrap:anywhere; font-size:12px; }
  dl { display:grid; grid-template-columns:auto 1fr; gap:4px 12px; } dt { color:var(--muted); } dd { margin:0; }
  .error { color:var(--bad); }
  .danger { color:var(--bad); }
  summary { cursor: pointer; }
  button:focus-visible, summary:focus-visible, input:focus-visible, textarea:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  @container schedules (max-width:720px) { .layout { display:block; } .list,.detail { overflow:visible; } .list { border-right:0; } fieldset,.advanced-fields { grid-template-columns:1fr; } }
</style>
