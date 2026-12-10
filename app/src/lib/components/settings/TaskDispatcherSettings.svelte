<script lang="ts">
  import { tick, untrack } from "svelte";
  import { store } from "$lib/store.svelte";
  import { clientCall, readForgeIssues } from "$lib/api";
  import { gatewayFor } from "$lib/gateway.svelte";
  import { styledSelect } from "$lib/styled-select";
  import type { ModelView, PreferenceChange, PreferenceScope as Scope, TaskDispatcherPolicy, ForgeIssueFilterOption, ForgeIssueMetadataKind } from "@melonsmasher/noli-contracts";
  import PreferenceScope from "./PreferenceScope.svelte";
  import { settingsScope } from "$lib/settings-scope.svelte";
  import { IssueReader } from "$lib/forge-issues";
  import Icon from "../Icon.svelte";
  import LabelTokens from "./tasks/LabelTokens.svelte";
  import CapacityStepper from "./tasks/CapacityStepper.svelte";
  import SettingsLoading from "./SettingsLoading.svelte";
  import { isShortcut } from "../gateway/policy-form";

  let { machineId, projectId, repositoryKey, name, path, expanded, onexpand, oncollapse }: {
    machineId: string; projectId: string; repositoryKey: string; name: string; path: string;
    expanded: boolean; onexpand: () => void; oncollapse: () => void;
  } = $props();
  let policy = $state<TaskDispatcherPolicy | null>(null);
  let savedPolicy = $state<TaskDispatcherPolicy | null>(null);
  const modelBudget = $derived(policy?.model ? policy.model_daily_usd_micros[policy.model] : undefined);
  const targetScope = $derived(settingsScope.preferenceScope);
  let assignment = $state("unassigned");
  let assignee = $state("");
  let error = $state("");
  let validation = $state("");
  let prompt = $state(false);
  let success = $state(false);
  let loading = $state(false);
  let saving = $state(false);
  let reload = $state(0);
  let models = $state<ModelView[]>([]);
  let catalogError = $state("");
  let modelSelect = $state<HTMLSelectElement>();
  let row = $state<HTMLElement>();
  const availableModels = $derived(models.filter(model => model.enabled && !(model.status ?? "").startsWith("Not available")));
  const connected = $derived(store.isConnected(machineId));
  const repository = $derived(store.servers[machineId]?.projects[projectId]?.repository);
  const source = $derived(JSON.stringify([machineId, projectId, repositoryKey, repository, store.servers[machineId]?.generation,
    store.servers[machineId]?.info?.server_id, store.servers[machineId]?.info?.forges, settingsScope.target, connected]));
  const acquisition = $derived({ stamp: source, server: store.servers[machineId], publication: store.servers[machineId]?.info?.forges });
  const entry = $derived(store.preferences[machineId]?.entries.find(value => value.key.field === "task_dispatcher" && value.key.repository === repositoryKey));
  const fleetAvailable = $derived(!!store.preferences[machineId]?.sync.group_id);
  const preferencesReady = $derived(store.preferencesCurrent(machineId) && (targetScope !== "fleet" || fleetAvailable));
  const disabled = $derived(loading || saving || settingsScope.busy || !connected || !preferencesReady);
  const draft = $derived(policy ? { ...policy, assignment: assignment === "user" ? { mode: "user" as const, id: assignee.trim() } : assignment === "any" ? { mode: "any" as const } : { mode: "unassigned" as const } } : null);
  const dirty = $derived(JSON.stringify(draft) !== JSON.stringify(savedPolicy));
  const summary = $derived(!savedPolicy ? "Loading policy…" : !savedPolicy.enabled ? "Off" : `${models.find(model => model.id === savedPolicy?.model)?.name ?? savedPolicy.model ?? "No model"} · up to ${savedPolicy.max_concurrent} at once · $${(savedPolicy.daily_usd_micros / 1_000_000).toLocaleString(undefined, { maximumFractionDigits: 2 })}/day`);
  const reader = new IssueReader(readForgeIssues, () => store.servers[machineId]?.info?.forges);
  let metadata = $state<Record<ForgeIssueMetadataKind, ForgeIssueFilterOption[]>>({ labels: [], milestones: [], assignees: [] });
  let metadataPages = $state<Record<ForgeIssueMetadataKind, number | null>>({ labels: 1, milestones: 1, assignees: 1 });
  let metadataBusy = $state(false);
  let metadataReady = $state(false);
  let metadataError = $state("");

  function resetDraft(value: TaskDispatcherPolicy) {
    policy = structuredClone($state.snapshot(value));
    assignment = value.assignment.mode;
    assignee = value.assignment.mode === "user" ? value.assignment.id : "";
    validation = ""; prompt = false;
  }

  async function loadMetadata(kind: ForgeIssueMetadataKind) {
    const page = metadataPages[kind];
    if (!metadataReady || !page || metadataBusy) return;
    const current = acquisition;
    metadataBusy = true; metadataError = "";
    try {
      const result = await reader.read(`metadata:${kind}`, { action: "metadata", kind, page });
      if (acquisition !== current || result?.snapshot.data.type !== "metadata") return;
      const values = result.snapshot.data.value;
      metadata[kind] = [...metadata[kind], ...values.items.filter(value => !metadata[kind].some(existing => existing.id === value.id))];
      metadataPages[kind] = values.next_page ?? null;
      if (values.truncated) metadataError = "More choices are available below.";
    } catch (cause) { if (acquisition === current) metadataError = cause instanceof Error ? cause.message : String(cause); }
    finally { if (acquisition === current) metadataBusy = false; }
  }

  async function loadChoices() {
    const current = acquisition;
    for (const kind of ["labels", "milestones", "assignees"] as const) {
      if (acquisition !== current || !expanded) return;
      if (metadataPages[kind] === 1) await loadMetadata(kind);
    }
  }

  $effect(() => { if (machineId) return store.watchPreferences(machineId); });
  $effect(() => {
    acquisition; reload;
    if (!connected || !preferencesReady) return;
    const current = acquisition;
    const desired = targetScope === "fleet"
      ? entry?.conflict || entry?.fleet?.mode !== "set" ? entry?.default_value : entry.fleet.value
      : entry?.effective;
    let active = true;
    loading = true; error = "";
    void clientCall(machineId, { command: "tasks.dispatcher", project_id: projectId }).then(({ result }) => {
      if (!active || acquisition !== current) return;
      const value = desired?.field === "task_dispatcher" ? desired.value : result.policy;
      savedPolicy = structuredClone($state.snapshot(value));
      resetDraft(value);
    }).catch(cause => { if (active && acquisition === current) error = cause instanceof Error ? cause.message : String(cause); })
      .finally(() => { if (active && acquisition === current) loading = false; });
    return () => { active = false; };
  });
  $effect(() => {
    if (!expanded || !connected || !preferencesReady) return;
    const current = acquisition;
    let active = true;
    catalogError = "";
    void gatewayFor(machineId).call({ op: "catalog.list", scope: { scope: targetScope } })
      .then(catalog => { if (active && acquisition === current) models = catalog; })
      .catch(() => { if (active && acquisition === current) { models = []; catalogError = "Models unavailable. You can still turn off automatic start or change its limits."; } });
    return () => { active = false; };
  });
  $effect.pre(() => {
    acquisition; policy = null; savedPolicy = null; models = []; loading = false; saving = false; error = ""; catalogError = ""; success = false; prompt = false; validation = "";
    metadata = { labels: [], milestones: [], assignees: [] }; metadataPages = { labels: 1, milestones: 1, assignees: 1 };
    metadataReady = false; metadataBusy = false; metadataError = ""; reader.reset(null);
    if (!connected || !repository?.origin || !repository.stable) return;
    const current = acquisition; const identity = { origin: repository.origin, id: repository.stable };
    let active = true;
    void clientCall(machineId, { command: "forge", request: { op: "cache_context", repository: identity } }).then(({ result }) => {
      if (!active || acquisition !== current || result.op !== "cache_context") return;
      const boundAccount = result.result.account;
      const account = store.servers[machineId]?.info?.forges.find(value => value.origin.id === identity.origin)?.accounts
        .find(value => value.id === boundAccount && value.state === "ready");
      if (!account) { metadataError = "Connect an account in Source control to load issue choices."; return; }
      reader.reset({ machineId, owner: { type: "repository", repository: identity, account: account.id },
        connectionGeneration: store.servers[machineId]?.generation ?? 0, authorizationGeneration: account.authorization_generation });
      metadataReady = true;
    }).catch(() => { if (active && acquisition === current) metadataError = "Connect an account in Source control to load issue choices."; });
    return () => { active = false; reader.reset(null); };
  });
  $effect(() => { if (expanded && metadataReady) untrack(() => { void loadChoices(); }); });
  $effect(() => {
    if (expanded && row) row.scrollIntoView({ block: "nearest", behavior: "instant" });
  });

  $effect(() => {
    if (!expanded) untrack(() => { if (savedPolicy) resetDraft(savedPolicy); });
  });
  async function change(change: PreferenceChange, scope: Scope) {
    if (disabled) return false;
    const current = acquisition;
    saving = true; error = ""; success = false;
    try {
      const outcome = await store.applyPreferences(machineId, scope, [{ key: { field: "task_dispatcher", repository: repositoryKey }, change }], "Automatic start", () => acquisition === current);
      if (acquisition !== current) return false;
      if (outcome !== "ok") { error = "Could not save. Review the current policy before retrying."; return false; }
      if (change.mode === "set" && change.value.field === "task_dispatcher") {
        savedPolicy = structuredClone($state.snapshot(change.value.value)); resetDraft(change.value.value);
      } else reload++;
      success = true;
      return true;
    } catch (cause) { if (acquisition === current) error = cause instanceof Error ? cause.message : String(cause); return false; }
    finally { if (acquisition === current) saving = false; }
  }

  async function toggle(enabled: boolean) {
    if (!savedPolicy || disabled) return;
    if (enabled && !savedPolicy.model) {
      const current = acquisition;
      resetDraft(savedPolicy); policy!.enabled = true; prompt = true; success = false; onexpand();
      await tick(); await Promise.resolve();
      if (acquisition === current && expanded && policy?.enabled && !policy.model) modelSelect?.focus();
      return;
    }
    await change({ mode: "set", value: { field: "task_dispatcher", value: { ...$state.snapshot(savedPolicy), enabled } } }, targetScope);
  }

  function save() {
    if (!draft) return;
    validation = "";
    if (draft.enabled && !draft.model) validation = "Choose a model before turning on automatic start.";
    else if (draft.assignment.mode === "user" && !draft.assignment.id) validation = "Choose an assignee, or select Any assignment.";
    else if (draft.required_labels.some(label => draft.excluded_labels.includes(label))) validation = "A label cannot be both required and excluded.";
    else if (![ { value: draft.max_concurrent, max: 64 }, { value: draft.max_workspaces, max: 64 }, { value: draft.max_starts_per_day, max: 10000 } ].every(({ value, max }) => Number.isInteger(value) && value >= 1 && value <= max)) validation = "Use whole numbers within the capacity limits.";
    else if (![draft.daily_usd_micros, draft.attempt_usd_micros, ...Object.values(draft.model_daily_usd_micros).filter((value): value is number => value !== undefined)].every(value => Number.isFinite(value) && value >= 10000)) validation = "Budgets must be at least $0.01.";
    if (validation) { if (draft.enabled && !draft.model) modelSelect?.focus(); return; }
    void change({ mode: "set", value: { field: "task_dispatcher", value: $state.snapshot(draft) } }, targetScope);
  }

  function cancel() {
    if (savedPolicy) resetDraft(savedPolicy);
    error = ""; success = false; oncollapse();
  }
</script>

<article class="repository-row" class:expanded bind:this={row}>
  <div class="row-head">
    <button class="repository-button" type="button" aria-expanded={expanded} onclick={() => { if (expanded) cancel(); else { success = false; onexpand(); } }}>
      <span class="repository-mark"><Icon name="folder-git" size={20} /></span>
      <span class="repository-copy"><strong>{name}</strong><span class="repository-path">{path}</span><span class="policy-summary" class:on={savedPolicy?.enabled}>{summary}</span></span>
      <span class="chevron"><Icon name="chevron" size={14} /></span>
    </button>
    <span class="switch"><input type="checkbox" role="switch" aria-label={`Automatic start for ${name}`} checked={savedPolicy?.enabled ?? false} disabled={disabled || !savedPolicy} onchange={event => { const enabled = event.currentTarget.checked; event.currentTarget.checked = savedPolicy?.enabled ?? false; void toggle(enabled); }} /></span>
  </div>
  {#if success && !expanded}<p class="saved" role="status"><Icon name="check" size={14} /> Saved</p>{/if}
  {#if !connected}<p class="row-status" role="status">Reconnect {store.machineLabel(machineId)} to change automatic start.</p>
  {:else if !preferencesReady}<p class="row-status" role="status">{targetScope === "fleet" && !fleetAvailable ? "Connect fleet preferences to change automatic start." : "Loading preferences…"}</p>{/if}
  {#if error}<p class="error row-status" role="alert">{error} <button class="btn ghost sm" type="button" disabled={disabled} onclick={() => reload++}>Reload</button></p>{/if}
  {#if expanded && policy}
    <form onsubmit={event => { event.preventDefault(); save(); }}>
      <fieldset disabled={disabled}>
        <div class="editor-intro"><p>Never merges reviews or closes issues.</p><label class="draft-toggle">Automatic start <span class="switch"><input aria-label={`Enable automatic start for ${name}`} type="checkbox" role="switch" bind:checked={policy.enabled} /></span></label></div>
        <section class="editor-card" aria-label="Which issues"><h3>Which issues</h3><p class="hint">Only issues that match these choices can start.</p>
          <div class="columns">
            <LabelTokens label="Required labels" bind:values={policy.required_labels} suggestions={metadata.labels} loading={metadataBusy} more={!!metadataPages.labels && metadataReady} onmore={() => void loadMetadata("labels")} />
            <LabelTokens label="Excluded labels" bind:values={policy.excluded_labels} suggestions={metadata.labels} loading={metadataBusy} more={!!metadataPages.labels && metadataReady} onmore={() => void loadMetadata("labels")} />
            <label>Milestone<select class="select" use:styledSelect value={policy.milestone_id ?? ""} onchange={event => { policy!.milestone_id = event.currentTarget.value || null; }}><option value="">Any milestone</option>{#if policy.milestone_id && !metadata.milestones.some(value => value.id === policy!.milestone_id)}<option value={policy.milestone_id}>Saved milestone</option>{/if}{#each metadata.milestones as value (value.id)}<option value={value.id}>{value.name}</option>{/each}</select></label>
            <div class="assignment"><span>Assignment</span><div class="segmented" role="group" aria-label="Issue assignment">{#each [{ mode: "unassigned", label: "Unassigned" }, { mode: "user", label: "Assigned to" }, { mode: "any", label: "Any" }] as item}<button type="button" class:active={assignment === item.mode} aria-pressed={assignment === item.mode} onclick={() => assignment = item.mode}>{item.label}</button>{/each}</div></div>
            {#if assignment === "user"}<label>Assignee<select class="select" use:styledSelect bind:value={assignee}><option value="" disabled>Choose an assignee</option>{#if assignee && !metadata.assignees.some(value => value.id === assignee)}<option value={assignee}>Saved assignee</option>{/if}{#each metadata.assignees as value (value.id)}<option value={value.id}>{value.name}</option>{/each}</select></label>{/if}
          </div>
          <div class="metadata-actions">{#if metadataPages.milestones && metadataReady}<button class="btn ghost sm" type="button" disabled={metadataBusy} onclick={() => void loadMetadata("milestones")}>More milestones</button>{/if}{#if assignment === "user" && metadataPages.assignees && metadataReady}<button class="btn ghost sm" type="button" disabled={metadataBusy} onclick={() => void loadMetadata("assignees")}>More assignees</button>{/if}</div>
          {#if metadataError}<p class="hint" role="status">{metadataError} <button class="btn ghost sm" type="button" disabled={!metadataReady || metadataBusy} onclick={() => void loadChoices()}>Retry choices</button></p>{/if}
        </section>
        <section class="editor-card" aria-label="Model and capacity"><h3>Model &amp; capacity</h3>
          {#if prompt}<p class="prompt" role="status">Choose a model, then save to turn on automatic start.</p>{/if}
          <label>Model<select bind:this={modelSelect} class="select" use:styledSelect value={policy.model ?? ""} onchange={event => { policy!.model = event.currentTarget.value || null; prompt = false; }}><option value="">Choose a model</option>{#if policy.model && !availableModels.some(model => model.id === policy!.model)}<option value={policy.model}>{policy.model} (unavailable)</option>{/if}{#each availableModels.filter(model => !isShortcut(model) || model.id === policy!.model) as model}<option value={model.id}>{model.name}</option>{/each}</select></label>
          {#if catalogError}<p class="hint" role="status">{catalogError}</p>{/if}
          <div class="capacity"><CapacityStepper label="Concurrent attempts" bind:value={policy.max_concurrent} max={64} /><CapacityStepper label="Occupied workspaces" bind:value={policy.max_workspaces} max={64} /><CapacityStepper label="Starts per UTC day" bind:value={policy.max_starts_per_day} max={10000} /></div>
        </section>
        <section class="editor-card" aria-label="Budget"><h3>Budget</h3><div class="budgets">
          <label>Daily<span class="dollars"><span>$</span><input aria-label="Daily budget, USD" type="number" min="0.01" step="0.01" value={policy.daily_usd_micros / 1000000} oninput={event => { policy!.daily_usd_micros = Math.round(event.currentTarget.valueAsNumber * 1000000); }} /></span></label>
          <label>Per attempt<span class="dollars"><span>$</span><input aria-label="Per-attempt budget, USD" type="number" min="0.01" step="0.01" value={policy.attempt_usd_micros / 1000000} oninput={event => { policy!.attempt_usd_micros = Math.round(event.currentTarget.valueAsNumber * 1000000); }} /></span></label>
          <label>Selected model / day<span class="dollars"><span>$</span><input aria-label="Model daily budget, USD" type="number" min="0.01" step="0.01" value={modelBudget === undefined ? "" : modelBudget / 1000000} oninput={event => { if (!policy?.model) return; if (!event.currentTarget.value) delete policy.model_daily_usd_micros[policy.model]; else policy.model_daily_usd_micros[policy.model] = Math.round(event.currentTarget.valueAsNumber * 1000000); }} disabled={!policy.model} placeholder="Daily limit" /></span></label>
        </div><p class="hint">Requests stop once a cap is reached.</p>
        {#if policy.model && Object.keys(policy.model_daily_usd_micros).some(model => model !== policy!.model)}<details class="other-budgets"><summary>Other model budgets</summary>{#each Object.entries(policy.model_daily_usd_micros).filter(([model]) => model !== policy!.model) as [model, budget] (model)}<label>{models.find(value => value.id === model)?.name ?? model}<span class="dollars"><span>$</span><input aria-label={`Daily budget for ${model}, USD`} type="number" min="0.01" step="0.01" value={budget === undefined ? "" : budget / 1000000} oninput={event => { if (!event.currentTarget.value) delete policy!.model_daily_usd_micros[model]; else policy!.model_daily_usd_micros[model] = Math.round(event.currentTarget.valueAsNumber * 1000000); }} /></span></label>{/each}</details>{/if}
        </section>
      </fieldset>
      <footer class="editor-footer">
        {#if validation}<p class="error" role="alert">{validation}</p>{/if}
        <div class="footer-main"><span class="save-state" role="status">{#if saving}<span class="spinner sm"></span> Saving…{:else if success}<span class="saved"><Icon name="check" size={14} /> Saved</span>{:else if dirty}Unsaved changes{:else}No changes{/if}</span><div class="footer-actions"><button class="btn ghost sm" type="button" disabled={saving} onclick={cancel}>Cancel</button><button class="btn primary sm" type="submit" disabled={disabled || !dirty}>Save</button></div></div>
        <PreferenceScope {entry} scope={targetScope} label={`automatic start for ${name}`} disabled={disabled} fleetDisabled={!fleetAvailable} onchange={(value, scope) => void change(value, scope)} />
      </footer>
    </form>
  {:else if expanded && loading}<SettingsLoading label="Loading automatic start…" />{/if}
</article>

<style>
  .repository-row { min-width: 0; }
  .row-head { display: flex; align-items: center; gap: 16px; padding: 12px 16px; }
  .repository-button { display: flex; flex: 1; align-items: center; gap: 12px; min-width: 0; border: 0; padding: 0; text-align: left; background: transparent; color: var(--text); cursor: pointer; font: inherit; }
  .repository-mark { display: grid; place-items: center; width: 32px; height: 32px; border: 1px solid var(--border); border-radius: var(--radius); color: var(--muted); flex-shrink: 0; }
  .repository-copy { display: grid; gap: 4px; flex: 1; min-width: 0; }
  strong { font-size: var(--fs-md); font-weight: 500; overflow-wrap: anywhere; }
  .repository-path { color: var(--muted); font-size: var(--fs-xs); overflow-wrap: anywhere; }
  .policy-summary { color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; overflow-wrap: anywhere; }
  .policy-summary.on { color: var(--text-2); }
  .chevron { color: var(--muted); transform: rotate(-90deg); transition: transform .15s ease; }
  .expanded .chevron { transform: rotate(0deg); }
  form { border-top: 1px solid var(--border); }
  fieldset { display: grid; gap: 12px; border: 0; padding: 16px; min-width: 0; }
  .editor-intro { display: flex; align-items: center; justify-content: space-between; gap: 12px; flex-wrap: wrap; }
  .editor-intro p { margin: 0; color: var(--muted); font-size: var(--fs-xs); }
  .draft-toggle { display: flex; align-items: center; gap: 10px; }
  .editor-card { padding: 18px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--panel-raised); min-width: 0; }
  h3 { margin: 0 0 14px; font-size: var(--fs-sm); font-weight: 600; }
  label, .assignment { display: grid; gap: 8px; min-width: 0; font-size: var(--fs-sm); }
  .columns { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 16px; }
  .segmented { display: flex; border: 1px solid var(--border); border-radius: var(--radius); padding: 3px; min-height: 38px; }
  .segmented button { flex: 1; background: transparent; color: var(--muted); border: 0; border-radius: var(--radius-sm); padding: 5px; font: inherit; font-size: var(--fs-xs); cursor: pointer; }
  .segmented button.active { background: var(--accent-soft); color: var(--accent); }
  select { width: 100%; min-width: 0; }
  .capacity { display: grid; gap: 12px; margin-top: 18px; }
  .budgets { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 14px; }
  .dollars { display: flex; align-items: center; gap: 5px; border: 1px solid var(--border); border-radius: var(--radius); padding: 9px 10px; color: var(--muted); background: var(--panel); }
  .dollars:focus-within { outline: 2px solid var(--accent); outline-offset: 1px; }
  .dollars input { width: 100%; min-width: 0; padding: 0; border: 0; background: transparent; color: var(--text); font: inherit; outline: none; }
  .hint { color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; margin: 12px 0 0; }
  h3 + .hint { margin: -6px 0 16px; }
  .prompt { color: var(--accent); background: var(--accent-soft); padding: 10px; border-radius: var(--radius); font-size: var(--fs-sm); }
  .metadata-actions { display: flex; gap: 6px; flex-wrap: wrap; margin-top: 8px; }
  .other-budgets { margin-top: 16px; font-size: var(--fs-xs); }
  .other-budgets summary { cursor: pointer; color: var(--muted); }
  .other-budgets label { margin-top: 12px; }
  .editor-footer { position: sticky; bottom: -1px; z-index: 2; padding: 12px 18px; border-top: 1px solid var(--border); background: var(--panel); }
  .footer-main, .footer-actions { display: flex; align-items: center; justify-content: space-between; gap: 10px; }
  .save-state { color: var(--muted); font-size: var(--fs-xs); }
  .saved { display: inline-flex; align-items: center; gap: 5px; color: var(--ok); font-size: var(--fs-xs); }
  .repository-row > .saved { margin: 0 16px 12px; }
  .row-status { margin: 0; padding: 0 16px 12px; font-size: var(--fs-xs); color: var(--muted); line-height: 1.5; }
  .error { color: var(--bad); font-size: var(--fs-sm); }
  button:focus-visible, summary:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
  @media (max-width: 640px) { .columns, .budgets { grid-template-columns: minmax(0, 1fr); } .row-head { padding: 14px; gap: 12px; } fieldset { padding: 12px; } .editor-card { padding: 14px; } .repository-mark { display: none; } .editor-footer { padding: 12px 14px; } }
  @media (prefers-reduced-motion: reduce) { .chevron { transition: none; } }
</style>
