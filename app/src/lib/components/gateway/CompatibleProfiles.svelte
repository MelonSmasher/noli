<script lang="ts">
  import SettingsSection from "../settings/SettingsSection.svelte";
  import SettingsRow from "../settings/SettingsRow.svelte";
  import SettingsNotice from "../settings/SettingsNotice.svelte";
  import { styledSelect } from "$lib/styled-select";
  import { gatewayFor } from "$lib/gateway.svelte";
  import { EFFORTS, newCompatibleModel, validateCompatible, type CompatibleEndpoint, type CompatibleModel, type Effort, type EffortEncoding } from "./compatible-form";
  let { machineId, fleet }: { machineId: string; fleet: boolean } = $props();
  let endpoints = $state<CompatibleEndpoint[]>([]);
  let editing = $state(false);
  let busy = $state(false);
  let error = $state("");
  let generation = 0;
  $effect(() => { machineId; fleet; generation++; editing = false; busy = false; error = ""; });
  const CAPABILITIES = [
    ["tools", "Function tools"], ["parallel_tools", "Parallel tools"], ["image_in", "Image input"],
    ["file_in", "File input"], ["audio_in", "Audio input"], ["image_out", "Image output"],
    ["structured_output", "Structured output"], ["prompt_cache", "Prompt caching"],
  ] as const;
  const CONTROLS = [["max_tokens", "Output limit"], ["temperature", "Temperature"], ["top_p", "Top P"], ["stop", "Stop sequences"], ["service_tier", "Service tier"]] as const;
  async function open() {
    const id = machineId, current = ++generation;
    busy = true; error = "";
    try {
      const configuration = await gatewayFor(id).call({ op: "compatible.get" });
      if (current !== generation || id !== machineId || fleet) return;
      const parsed: unknown = JSON.parse(configuration);
      if (!Array.isArray(parsed)) throw new Error("The machine returned an invalid endpoint profile list.");
      endpoints = parsed as CompatibleEndpoint[];
      editing = true;
    } catch (failure) { if (current === generation) error = failure instanceof Error ? failure.message : String(failure); }
    finally { if (current === generation) busy = false; }
  }
  async function save() {
    const id = machineId, current = ++generation;
    busy = true; error = "";
    try {
      validateCompatible(endpoints);
      await gatewayFor(id).call({ op: "compatible.set", configuration: JSON.stringify(endpoints) });
      if (current !== generation || id !== machineId || fleet) return;
      editing = false;
    } catch (failure) { if (current === generation) error = failure instanceof Error ? failure.message : String(failure); }
    finally { if (current === generation) busy = false; }
  }
  function setReasoning(model: CompatibleModel, enabled: boolean) {
    model.capabilities.reasoning = enabled;
    model.capabilities.efforts = enabled ? ["low", "medium", "high"] : [];
    model.capabilities.effort_mapping = enabled ? { levels: { low: { Level: "low" }, medium: { Level: "medium" }, high: { Level: "high" } }, budget_range: null } : null;
  }
  function setEffort(model: CompatibleModel, level: Effort, enabled: boolean) {
    const caps = model.capabilities;
    caps.efforts = EFFORTS.filter(item => item === level ? enabled : caps.efforts.includes(item));
    if (!caps.effort_mapping) caps.effort_mapping = { levels: {}, budget_range: null };
    if (enabled) caps.effort_mapping.levels[level] = { Level: level };
    else delete caps.effort_mapping.levels[level];
  }
  function setEncoding(model: CompatibleModel, level: Effort, kind: string) {
    const mapping = model.capabilities.effort_mapping!;
    mapping.levels[level] = kind === "budget" ? { Budget: mapping.budget_range?.[0] ?? 1024 } : kind === "disabled" ? "Disabled" : { Level: level };
  }
</script>

<SettingsSection id="compatible-endpoints" title="Compatible endpoint models" description="Only needed when automatic discovery gets an endpoint wrong. Stays on this machine.">
  {#if fleet}<SettingsNotice>Choose a machine to manage its endpoint profiles.</SettingsNotice>
  {:else if !editing}<SettingsRow title="Endpoint profiles" labelled={false}>{#snippet control()}<button class="btn sm" type="button" disabled={busy} onclick={() => void open()}>{busy ? "Loading…" : "Edit endpoint profiles"}</button>{/snippet}</SettingsRow>
  {:else}
    <fieldset class="pane" disabled={busy}>
      {#each endpoints as endpoint, index}
        <section class="endpoint">
          <div class="endpoint-head"><label>Endpoint URL<input class="input" type="url" bind:value={endpoint.base_url} placeholder="https://models.example.com/v1" /></label><button class="btn ghost sm" type="button" onclick={() => endpoints = endpoints.filter((_, item) => item !== index)}>Remove endpoint</button></div>
          {#each endpoint.models as model, modelIndex}
            <details class="model" open={!model.id}>
              <summary>{model.id || "New model"}<span>{model.protocol === "open_ai_responses" ? "Responses" : "Chat Completions"}</span></summary>
              <div class="fields"><label>Model ID<input class="input" bind:value={model.id} /></label><label>Protocol<select use:styledSelect class="select" bind:value={model.protocol}><option value="open_ai_chat">Chat Completions</option><option value="open_ai_responses">Responses</option></select></label><label>Context tokens<input class="input" type="number" min="1" step="1" value={model.capabilities.context_window ?? ""} oninput={event => model.capabilities.context_window = event.currentTarget.value ? Number(event.currentTarget.value) : null} placeholder="Unknown" /></label><label>Maximum output tokens<input class="input" type="number" min="1" step="1" value={model.capabilities.max_output_tokens ?? ""} oninput={event => model.capabilities.max_output_tokens = event.currentTarget.value ? Number(event.currentTarget.value) : null} placeholder="Unknown" /></label></div>
              <div class="checks">{#each CAPABILITIES as [key, label]}<label><input type="checkbox" role="switch" bind:checked={model.capabilities[key]} />{label}</label>{/each}</div>
              <h4>Accepted generation controls</h4><div class="checks">{#each CONTROLS as [key, label]}<label><input type="checkbox" role="switch" bind:checked={model.capabilities.controls[key]} />{label}</label>{/each}</div>
              <label class="reasoning"><input type="checkbox" role="switch" checked={model.capabilities.reasoning} onchange={event => setReasoning(model, event.currentTarget.checked)} />Reasoning / thinking</label>
              {#if model.capabilities.reasoning && model.capabilities.effort_mapping}
                <p>Choose supported effort levels and how each is sent upstream.</p>
                <div class="efforts">{#each EFFORTS as level}
                  {@const encoding = model.capabilities.effort_mapping.levels[level]}
                  <div class="effort"><label class="level"><input type="checkbox" role="switch" checked={model.capabilities.efforts.includes(level)} onchange={event => setEffort(model, level, event.currentTarget.checked)} />{level}</label>
                  {#if model.capabilities.efforts.includes(level)}<select use:styledSelect class="select" aria-label={`${level} encoding`} value={encoding === "Disabled" ? "disabled" : encoding && "Budget" in encoding ? "budget" : "level"} onchange={event => setEncoding(model, level, event.currentTarget.value)}><option value="level">Upstream effort</option><option value="budget">Token budget</option><option value="disabled">Disable reasoning</option></select>
                    {#if encoding && typeof encoding === "object" && "Level" in encoding}<select use:styledSelect class="select" aria-label={`${level} upstream effort`} value={encoding.Level} onchange={event => model.capabilities.effort_mapping!.levels[level] = { Level: event.currentTarget.value as Effort }}>{#each EFFORTS as upstream}<option value={upstream}>{upstream}</option>{/each}</select>
                    {:else if encoding && typeof encoding === "object" && "Budget" in encoding}<input class="input" aria-label={`${level} token budget`} type="number" min="1" step="1" value={encoding.Budget} oninput={event => model.capabilities.effort_mapping!.levels[level] = { Budget: Number(event.currentTarget.value) }} />{/if}
                  {/if}</div>
                {/each}</div>
                <div class="fields"><label>Minimum reasoning budget<input class="input" type="number" min="1" step="1" value={model.capabilities.effort_mapping.budget_range?.[0] ?? ""} oninput={event => { const range = model.capabilities.effort_mapping!.budget_range; model.capabilities.effort_mapping!.budget_range = event.currentTarget.value ? [Number(event.currentTarget.value), range?.[1] ?? 32768] : null; }} placeholder="Not supported" /></label><label>Maximum reasoning budget<input class="input" type="number" min="1" step="1" value={model.capabilities.effort_mapping.budget_range?.[1] ?? ""} oninput={event => { const range = model.capabilities.effort_mapping!.budget_range; model.capabilities.effort_mapping!.budget_range = event.currentTarget.value ? [range?.[0] ?? 1, Number(event.currentTarget.value)] : null; }} placeholder="Not supported" /></label></div>
              {/if}
              <button class="btn ghost sm" type="button" onclick={() => endpoint.models = endpoint.models.filter((_, item) => item !== modelIndex)}>Remove model</button>
            </details>
          {/each}
          <button class="btn ghost sm" type="button" onclick={() => endpoint.models.push(newCompatibleModel())}>Add model declaration</button>
        </section>
      {/each}
      <button class="btn ghost sm" type="button" onclick={() => endpoints.push({ base_url: "", models: [newCompatibleModel()] })}>Add endpoint</button>
      <div class="actions"><button class="btn sm" type="button" onclick={() => void save()}>Save profiles</button><button class="btn ghost sm" type="button" onclick={() => editing = false}>Cancel</button></div>
    </fieldset>
  {/if}
  {#if error}<SettingsNotice tone="bad">{error}</SettingsNotice>{/if}
</SettingsSection>
<style>
  summary { cursor: pointer; font-size: var(--fs-sm); font-weight: 500; }
  p { font-size: var(--fs-xs); line-height: 1.6; color: var(--muted); } fieldset { padding: 0; margin: 0; border: 0; min-width: 0; } .pane { padding: 12px 16px; }
  .endpoint { margin: 0 0 12px; padding: 14px; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--panel-raised); }
  .endpoint-head { display: flex; align-items: end; gap: 12px; } .endpoint-head label { flex: 1; }
  label { display: flex; flex-direction: column; gap: 5px; font-size: var(--fs-xs); color: var(--muted); }
  .fields { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 12px; margin: 14px 0; } input, select, :global(.styled-select-trigger) { min-width: 0; }
  .checks { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 10px; margin: 14px 0; }
  .checks label, .level, .reasoning { flex-direction: row; align-items: center; color: var(--text); } h4 { font-size: var(--fs-xs); font-weight: 500; margin: 18px 0 0; }
  .model { border-top: 1px solid var(--border); padding: 12px 0; margin-top: 12px; } .model summary { display: flex; justify-content: space-between; gap: 12px; overflow-wrap: anywhere; } summary span { font-size: var(--fs-xs); color: var(--muted); font-weight: 400; }
  .efforts { margin: 12px 0; } .effort { display: grid; grid-template-columns: 90px minmax(0, 1fr) minmax(0, 1fr); align-items: center; gap: 8px; margin: 6px 0; } .effort .select, .effort .input { font-size: var(--fs-xs); }
  .actions { display: flex; gap: 8px; margin-top: 16px; }
  @media (max-width: 600px) { .checks { grid-template-columns: repeat(2, minmax(0, 1fr)); } .endpoint-head { flex-wrap: wrap; } }
</style>
