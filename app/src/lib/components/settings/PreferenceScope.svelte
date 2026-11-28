<script lang="ts">
  import type { PreferenceChange, PreferenceDesired, PreferenceEntry, PreferenceScope } from "@melonsmasher/noli-contracts";
  import { TASK_DISMISS_DELAYS } from "@melonsmasher/noli-presentation/timeline";

  let { entry, scope, label, disabled = false, fleetDisabled = false, onchange }: {
    entry: PreferenceEntry | undefined;
    scope: PreferenceScope;
    label?: string;
    disabled?: boolean;
    fleetDisabled?: boolean;
    onchange: (change: PreferenceChange, scope: PreferenceScope) => void;
  } = $props();
  let optionsOpen = $state(false);

  const local = $derived(scope === "this_machine");
  const selected = $derived(local ? entry?.local : entry?.fleet);
  const fieldName = $derived(label ?? (entry?.key.field === "forge_registration" ? `browser sign-in app for ${entry.key.origin}` : entry?.key.field.replaceAll("_", " ") ?? "remote branch"));
  const source = $derived(local
    ? entry?.local?.mode === "default" ? "Default on this machine" : entry?.local ? "Changed on this machine" : null
    : entry?.fleet?.mode === "set" ? "Set for all machines" : null);

  function optionsKeydown(event: KeyboardEvent) {
    if (event.key !== "Escape") return;
    event.preventDefault();
    event.stopPropagation();
    optionsOpen = false;
    (event.currentTarget as HTMLElement).closest("details")?.querySelector("summary")?.focus();
  }

  function describe(desired: PreferenceDesired): string {
    if (desired.mode === "default") return "Default";
    if (desired.value.field === "forge_registration") {
      const registration = desired.value.value;
      if (!registration) return "Browser sign-in disabled";
      const provider = registration.provider === "github" ? "GitHub" : "GitLab";
      return registration.provider === "gitlab"
        ? `${provider} client ${registration.client_id}, redirect ${registration.redirect_uri}`
        : `${provider} client ${registration.client_id}`;
    }
    if (desired.value.field === "task_coordinator") {
      const coordinator = desired.value.value;
      return coordinator ? `${coordinator.name}, domain ${coordinator.domain_id}, coordinator ${coordinator.coordinator_id}` : "Local-only admission";
    }
    if (desired.value.field === "issue_filters") {
      return desired.value.value.map(filter => `${filter.name}: ${JSON.stringify(filter.query)}`).join("; ") || "No saved filters";
    }
    if (desired.value.field === "task_dispatcher") return JSON.stringify(desired.value.value);
    if (desired.value.field === "ci_input_policy") {
      const policy = desired.value.value;
      const inputs = Object.values(policy.workflow_inputs).reduce((count, workflow) => count + (workflow ? Object.keys(workflow).length : 0), 0);
      const variables = Object.keys(policy.pipeline_variables).length;
      const parts: string[] = [];
      if (inputs) parts.push(`${inputs} workflow input${inputs === 1 ? "" : "s"}`);
      if (variables) parts.push(`${variables} pipeline variable${variables === 1 ? "" : "s"}`);
      return parts.join(", ") || "No caller-supplied inputs";
    }
    const value = desired.value.value;
    if (value === null) return "Off";
    if (typeof value === "boolean") return value ? "On" : "Off";
    if (typeof value === "number") {
      if (desired.value.field === "task_dismissal") return TASK_DISMISS_DELAYS.find(option => option.seconds === value)?.label ?? `${value} seconds`;
      if (desired.value.field === "refresh_interval_secs") return value === 0 ? "Off" : `${value} seconds`;
      return `${value} days`;
    }
    return desired.value.field === "submodule_policy" ? String(value).replaceAll("_", " ") : String(value);
  }
</script>

<div class="preference-scope">
  {#if source}
    <span>{source}</span>
    <button type="button" aria-label={`Reset ${fieldName}`} disabled={disabled || !local && fleetDisabled} onclick={() => { optionsOpen = false; onchange({ mode: local ? "inherit" : "default" }, scope); }}>Reset</button>
  {/if}
  {#if local || !source}
  <details class="options" open={optionsOpen}>
    <summary aria-label={`More options for ${fieldName}`} onkeydown={optionsKeydown} onclick={event => { event.preventDefault(); optionsOpen = !optionsOpen; }}>•••</summary>
    <div class="option-actions">
      <button type="button" aria-label={`Use default for ${fieldName}`} disabled={disabled || !local && fleetDisabled || selected?.mode === "default"} onkeydown={optionsKeydown} onclick={() => { optionsOpen = false; onchange({ mode: "default" }, scope); }}>Use default</button>
      {#if local && !source}
        <button type="button" aria-label={`Inherit fleet for ${fieldName}`} disabled={disabled || !entry?.local} onkeydown={optionsKeydown} onclick={() => { optionsOpen = false; onchange({ mode: "inherit" }, scope); }}>Inherit fleet</button>
      {/if}
    </div>
  </details>
  {/if}
  {#if entry?.conflict}
    <details class="conflict">
      <summary>Resolve fleet conflict</summary>
      <div class="candidates">
        {#each entry.candidates as candidate (`${candidate.author}:${candidate.sequence}`)}
          <span class="candidate-value">{describe(candidate.desired)}<small>{candidate.author}</small></span>
          <button type="button" aria-label={`Use ${describe(candidate.desired)} from ${candidate.author} for ${fieldName}`} disabled={disabled || fleetDisabled} onclick={() => onchange(candidate.desired, "fleet")}>Use this value</button>
        {/each}
        <span class="fallback">{local && entry.local ? "This machine keeps its override." : entry.key.field === "task_coordinator" ? "Default admissions are blocked until this conflict is resolved." : entry.key.field === "forge_registration" ? "Browser sign-in is disabled until resolved." : "Using the default until resolved."}</span>
      </div>
    </details>
  {/if}
</div>

<style>
  .preference-scope { display: flex; flex-wrap: wrap; align-items: baseline; gap: 4px 10px; margin-top: 5px; font-size: var(--fs-xs); font-weight: 400; color: var(--muted); }
  button { padding: 0; border: 0; background: transparent; color: var(--text-2); font: inherit; cursor: pointer; text-decoration: underline; text-underline-offset: 3px; }
  button:hover:not(:disabled), summary:hover { color: var(--accent); }
  button:disabled { opacity: .5; cursor: default; text-decoration: none; }
  button:focus-visible, summary:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
  .conflict { flex-basis: 100%; color: var(--warn); }
  summary { cursor: pointer; width: fit-content; color: var(--text-2); }
  .options { position: relative; }
  .options summary { opacity: 0; list-style: none; padding: 0 5px; border-radius: var(--radius-sm); color: var(--muted); letter-spacing: 1px; }
  :global(.settings-row:hover) .options summary, :global(.settings-row:focus-within) .options summary,
  .preference-scope:hover .options summary, .preference-scope:focus-within .options summary,
  .options[open] summary, .options summary:focus-visible { opacity: 1; }
  @media (hover: none) { .options summary { opacity: 1; } }
  .options summary::-webkit-details-marker { display: none; }
  .options summary:hover { background: var(--panel-hover); color: var(--text); }
  .option-actions { position: absolute; z-index: 10; top: calc(100% + 4px); left: 0; display: grid; gap: 10px; min-width: 130px; padding: 10px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--panel-raised); }
  .option-actions button { text-align: left; white-space: nowrap; }
  .candidates { display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: baseline; gap: 8px 14px; padding: 8px 0; max-width: 440px; }
  .candidate-value { color: var(--text-2); overflow-wrap: anywhere; }
  small { display: block; color: var(--muted); font: inherit; }
  .fallback { grid-column: 1 / -1; }
  @media (max-width: 420px) { .candidates { grid-template-columns: minmax(0, 1fr); } .candidates button { justify-self: start; margin-bottom: 4px; } }
</style>
