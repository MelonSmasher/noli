<script lang="ts">
  import NewThreadSettings from "./NewThreadSettings.svelte";
  import SourceControlSettings from "./SourceControlSettings.svelte";
  import ForgeAccounts from "./ForgeAccounts.svelte";
  import Repositories from "./forge/Repositories.svelte";
  import TaskCoordinator from "./TaskCoordinator.svelte";
  import StorageSettings from "./StorageSettings.svelte";
  import NativeSettings from "./native/NativeSettings.svelte";
  import { settingsScope as scope } from "$lib/settings-scope.svelte";
  import { activeCatalog } from "$lib/settings-scope";
  import { openSetting } from "$lib/settings-navigation.svelte";
  import { store } from "$lib/store.svelte";
  import { clientCall } from "$lib/api";
  import { ciSelection } from "$lib/forge-ci";
  import { styledSelect } from "$lib/styled-select";
  import type { ForgeCiActionsResponse, ForgeCiInputPolicy, ForgeReadOwner, PreferenceChange, PreferenceKey, PreferenceScope as PolicyScope } from "@melonsmasher/noli-contracts";
  import PreferenceScope from "./PreferenceScope.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";

  const repositories = $derived(scope.ids.flatMap(machineId => Object.values(store.servers[machineId]?.projects ?? {})
    .filter(project => project.repository?.origin && project.repository.stable)
    .map(project => ({ machineId, project, key: JSON.stringify([machineId, project.id]) }))));
  const selectedRepository = $derived(store.settingsRepository
    ? repositories.find(value => value.machineId === store.settingsRepository?.machineId && value.project.id === store.settingsRepository?.projectId)
    : repositories.find(value => store.isConnected(value.machineId)) ?? repositories[0]);
  const machineId = $derived(selectedRepository?.machineId ?? scope.machineId);
  const repository = $derived(selectedRepository?.project.repository);
  const connected = $derived(store.isConnected(machineId));
  const preferencesReady = $derived(store.preferencesCurrent(machineId) && (!scope.fleet || !!store.preferences[machineId]?.sync.group_id));
  const source = $derived(JSON.stringify([machineId, scope.target, selectedRepository?.project.id, repository,
    store.servers[machineId]?.generation, store.servers[machineId]?.info?.server_id, store.servers[machineId]?.info?.forges, connected]));
  const acquisition = $derived({ stamp: source, server: store.servers[machineId],
    publication: store.servers[machineId]?.info?.forges });
  let ciOpen = $state(false);
  let ciBusy = $state(false);
  let ciError = $state("");
  let ciSaved = $state(false);
  let owner = $state<ForgeReadOwner | null>(null);
  let accountLabel = $state("");
  let options = $state<ForgeCiActionsResponse | null>(null);
  let workflowId = $state("");
  let policyName = $state("");
  let policyValues = $state("");
  let nonsecret = $state(false);
  let generation = 0;
  const github = $derived(repository?.stable?.provider === "github");
  const emptyPolicy: ForgeCiInputPolicy = { workflow_inputs: {}, pipeline_variables: {} };
  const inputKey = $derived<PreferenceKey | null>(options ? { field: "ci_input_policy",
    repository: { origin: options.target.origin, id: options.target.repository }, account: options.target.account } : null);
  const inputEntry = $derived.by(() => {
    const key = inputKey;
    if (!key || key.field !== "ci_input_policy") return undefined;
    return store.preferences[machineId]?.entries.find(entry => entry.key.field === "ci_input_policy"
      && entry.key.account === key.account && entry.key.repository.origin === key.repository.origin
      && JSON.stringify(entry.key.repository.id) === JSON.stringify(key.repository.id));
  });
  const inputPolicy = $derived.by(() => {
    if (!options) return null;
    const value = scope.fleet
      ? inputEntry?.conflict || inputEntry?.fleet?.mode !== "set" ? inputEntry?.default_value : inputEntry.fleet.value
      : inputEntry?.effective;
    return value?.field === "ci_input_policy" ? value.value : scope.fleet ? emptyPolicy : options.policy;
  });
  const permitted = $derived(github ? inputPolicy?.workflow_inputs[workflowId] ?? {} : inputPolicy?.pipeline_variables ?? {});

  $effect(() => { if (machineId) return store.watchPreferences(machineId); });

  $effect.pre(() => {
    acquisition; generation++; owner = null; options = null; ciBusy = false; ciError = ""; ciSaved = false;
    workflowId = ""; policyName = ""; policyValues = ""; nonsecret = false; accountLabel = "";
    return () => { generation++; };
  });
  async function inspectInputs() {
    if (!connected || !repository?.origin || !repository.stable || ciBusy || scope.busy) return;
    const current = acquisition; const token = ++generation;
    const identity = { origin: repository.origin, id: repository.stable };
    ciBusy = true; ciError = ""; ciSaved = false; owner = null; options = null;
    try {
      const binding = await clientCall(machineId, { command: "forge", request: { op: "cache_context", repository: identity } });
      if (token !== generation || current !== acquisition || !connected || binding.result.op !== "cache_context") return;
      const boundAccount = binding.result.result.account;
      const account = store.servers[machineId]?.info?.forges.find(value => value.origin.id === identity.origin)?.accounts
        .find(value => value.id === boundAccount && value.state === "ready");
      if (!account) throw new Error("Reconnect an account in Accounts to use this repository.");
      const capturedOwner: ForgeReadOwner = { type: "repository", repository: identity, account: account.id };
      const { result } = await clientCall(machineId, { command: "forge.ci_actions", owner: capturedOwner,
        request: { op: "inspect", selection: ciSelection(), workflow_id: null } });
      if (token !== generation || current !== acquisition || !connected) return;
      if (result.target.origin !== identity.origin || result.target.account !== capturedOwner.account
        || JSON.stringify(result.target.repository) !== JSON.stringify(identity.id)) throw new Error("CI inputs belong to another repository or account. Reload inputs.");
      const preferences = await store.readPreferences(machineId);
      if (token !== generation || current !== acquisition || !connected || !preferences) return;
      owner = capturedOwner; options = result; accountLabel = account.login;
    } catch (cause) { if (token === generation && current === acquisition) ciError = cause instanceof Error ? cause.message : String(cause); }
    finally { if (token === generation && current === acquisition) ciBusy = false; }
  }
  async function changeInputs(change: PreferenceChange, targetScope: PolicyScope) {
    if (!owner || !options || !inputKey || ciBusy || scope.busy || !connected || !preferencesReady) return;
    const current = acquisition; const token = ++generation; const target = options.target; const key = inputKey;
    const owned = () => token === generation && current === acquisition && connected && options?.target === target;
    ciBusy = true; ciError = ""; ciSaved = false;
    try {
      const outcome = await store.applyPreferences(machineId, targetScope, [{ key, change }], "CI inputs", owned);
      if (!owned()) return;
      if (outcome !== "ok") { ciError = "Could not save. Review the current preference before retrying."; return; }
      policyName = ""; policyValues = ""; nonsecret = false; ciSaved = true;
    } catch (cause) { if (owned()) ciError = cause instanceof Error ? cause.message : String(cause); }
    finally { if (owned()) ciBusy = false; }
  }
  function saveInput() {
    if (!inputPolicy || !nonsecret || !policyName.trim() || !policyValues.trim() || github && !workflowId) return;
    const policy: ForgeCiInputPolicy = $state.snapshot(inputPolicy);
    const choices = [...new Set(policyValues.split("\n").map(value => value.trim()).filter(Boolean))];
    if (github) (policy.workflow_inputs[workflowId] ??= {})[policyName.trim()] = choices;
    else policy.pipeline_variables[policyName.trim()] = choices;
    void changeInputs({ mode: "set", value: { field: "ci_input_policy", value: policy } }, scope.preferenceScope);
  }
  let nativeOpen = $state(false);
  const currentCatalog = $derived(activeCatalog(scope.settings, scope.catalogs));
  const commitRole = $derived(currentCatalog?.roles.find(role => role.name === "commit"));
  const commitModel = $derived(commitRole && (currentCatalog?.models.find(model => model.id === commitRole.model)?.name ?? commitRole.model ?? commitRole.selector));
</script>

<ForgeAccounts>
<Repositories />
<SourceControlSettings />
<NewThreadSettings />
<SettingsSection id="commit-route-summary" title="Commit messages">
  <SettingsRow title={commitModel || "Commit message model"} description={commitModel ? `Runtime selection reported by ${store.machineLabel(scope.machineId)}.` : "View the configured model and fallback chain."} labelled={false}>
    {#snippet control()}<button type="button" class="btn sm" onclick={() => openSetting("models", "commit-messages")}>Open commit route</button>{/snippet}
  </SettingsRow>
</SettingsSection>
<SettingsSection id="ci-inputs" title="CI inputs" description="Nonsecret values agents may pass when they start a workflow or pipeline." collapsed={!ciOpen} label="CI input policy">
  {#snippet headerAction()}<button class="btn ghost sm" type="button" aria-expanded={ciOpen} onclick={() => (ciOpen = !ciOpen)}>{ciOpen ? "Hide" : "Show"}</button>{/snippet}
    <SettingsRow title="Repository" controlId="ci-policy-repository">
      {#snippet control({ id })}
        <select {id} class="select" use:styledSelect value={selectedRepository?.key ?? ""} disabled={ciBusy || scope.busy || !repositories.length} onchange={event => { const selected = repositories.find(value => value.key === event.currentTarget.value); if (selected) store.settingsRepository = { machineId: selected.machineId, projectId: selected.project.id }; }}>
          {#if !selectedRepository}<option value="" disabled>Choose a repository</option>{/if}
          {#each repositories as value (value.key)}<option value={value.key}>{value.project.name} on {store.machineLabel(value.machineId)}</option>{/each}
        </select>
        <button type="button" class="btn ghost sm" disabled={!connected || !repository || ciBusy || scope.busy} onclick={inspectInputs}>{ciBusy ? "Loading…" : options ? "Refresh" : "Load inputs"}</button>
      {/snippet}
    </SettingsRow>
      {#if !connected}<SettingsNotice>Reconnect {store.machineLabel(machineId)} to change CI inputs.</SettingsNotice>
      {:else if !preferencesReady}<SettingsNotice>{scope.fleet && !store.preferences[machineId]?.sync.group_id ? "Connect fleet preferences to change the fleet default." : "Loading preferences…"}</SettingsNotice>{/if}
      {#if ciError}<SettingsNotice tone="bad">{ciError}</SettingsNotice>{/if}
      {#if options && owner}
      <div class="pane">
        <p class="muted">Permitted nonsecret values for {selectedRepository?.project.name}, using {accountLabel}.</p>
        <PreferenceScope entry={inputEntry} scope={scope.preferenceScope} label="CI inputs" disabled={ciBusy || scope.busy || !preferencesReady} fleetDisabled={!store.preferences[machineId]?.sync.group_id} onchange={(change, target) => void changeInputs(change, target)} />
        <form class="ci-input-form" onsubmit={event => { event.preventDefault(); saveInput(); }}>
          <fieldset disabled={ciBusy || scope.busy || !connected || !preferencesReady}>
            {#if github}<label>Workflow<select class="select" use:styledSelect bind:value={workflowId} onchange={() => { policyName = ""; policyValues = ""; nonsecret = false; ciSaved = false; }} required>
              <option value="" disabled>Choose a workflow</option>
              {#each options.workflows as workflow (workflow.id)}<option value={workflow.id}>{workflow.name}</option>{/each}
              {#each Object.keys(inputPolicy?.workflow_inputs ?? {}).filter(id => !options!.workflows.some(value => value.id === id)) as id (id)}<option value={id}>Saved workflow {id}, not currently listed</option>{/each}
            </select></label>{/if}
            {#if !github || workflowId}
              {#if Object.keys(permitted).length}<details><summary>Saved permitted values</summary><dl>{#each Object.entries(permitted) as [name, values] (name)}<dt>{name}</dt><dd>{values?.join(", ") || "None"}</dd>{/each}</dl></details>{/if}
              <label>{github ? "Input name" : "Variable name"}<input class="input" bind:value={policyName} list="ci-policy-names" autocomplete="off" spellcheck="false" maxlength="256" required oninput={() => { nonsecret = false; ciSaved = false; }} /></label>
              <datalist id="ci-policy-names">{#each Object.keys(permitted) as name (name)}<option value={name}></option>{/each}</datalist>
              <label>Permitted values<textarea class="input" bind:value={policyValues} autocomplete="off" spellcheck="false" maxlength="8192" rows="3" placeholder="One nonsecret value per line" required oninput={() => { nonsecret = false; ciSaved = false; }}></textarea></label>
              <label class="ci-confirm"><input type="checkbox" bind:checked={nonsecret} />These values contain no secrets.</label>
              <small>{scope.fleet ? "Fleet default. Local overrides stay in place." : `Override on ${store.machineLabel(machineId)}.`} Not a secret store.</small>
              <button class="btn sm" type="submit" disabled={!nonsecret}>{ciBusy ? "Saving…" : "Save permitted values"}</button>
            {/if}
          </fieldset>
        </form>
        {#if ciSaved}<p role="status">Permitted values saved.</p>{/if}
        <button class="btn ghost sm" type="button" disabled={ciBusy || scope.busy || !preferencesReady} onclick={() => void changeInputs({ mode: "set", value: { field: "ci_input_policy", value: emptyPolicy } }, scope.preferenceScope)}>Permit no inputs</button>
      </div>
      {/if}
</SettingsSection>
<TaskCoordinator />
<StorageSettings worktrees />
{#if !scope.fleet}
  <SettingsSection id="omp-git-tools" title="OMP Git tools" description="Oh My Pi's native Git settings on this machine." collapsed={!nativeOpen} label="Oh My Pi Git settings">
    {#snippet headerAction()}<button class="btn ghost sm" type="button" aria-expanded={nativeOpen} onclick={() => (nativeOpen = !nativeOpen)}>{nativeOpen ? "Hide" : "Show"}</button>{/snippet}
    {#if nativeOpen}<div class="pane"><NativeSettings profile={scope.settings?.omp?.default_profile ?? "default"} page="advanced" subset="git" /></div>{/if}
  </SettingsSection>
  <SourceControlSettings advancedOnly />
{/if}
</ForgeAccounts>

<style>
  .pane { padding: 12px 16px; }
  .ci-input-form { max-width: 560px; margin-top: 12px; }
  fieldset, .ci-input-form label { display: grid; gap: 6px; min-width: 0; }
  fieldset { border: 0; padding: 0; gap: 12px; }
  .ci-confirm { display: flex !important; align-items: center; }
  .ci-confirm input { width: auto; }
  input, select, textarea { min-width: 0; }
  small, .muted, dt { color: var(--muted); }
  p { font-size: var(--fs-sm); overflow-wrap: anywhere; }
  summary { cursor: pointer; font-size: var(--fs-sm); }
  summary:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
  dl { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: 6px 12px; font-size: var(--fs-sm); }
  dd { margin: 0; overflow-wrap: anywhere; }
</style>
