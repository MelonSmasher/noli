<script lang="ts">
  import type { ModelRuleDto, RoutingPolicyDto } from "@melonsmasher/noli-contracts";
  import { EFFORT_LABEL, EFFORT_LEVELS, effortAvailability, modelField, setEffortEnabled } from "./policy-form";

  let { policy, fleetPolicy, selector, label, description, fleet, overridden, disabled, supported = EFFORT_LEVELS, aliases = [], compact = false, onsave, onreset }: {
    policy: RoutingPolicyDto;
    fleetPolicy: RoutingPolicyDto;
    selector: string;
    label: string;
    description: string;
    fleet: boolean;
    overridden: Set<string>;
    disabled: boolean;
    supported?: readonly string[];
    aliases?: readonly string[];
    compact?: boolean;
    onsave: (field: string, rule: ModelRuleDto) => Promise<void>;
    onreset: (field: string) => Promise<void>;
  } = $props();

  const field = $derived(modelField(selector));
  const levels = $derived(effortAvailability(policy, selector, supported, aliases));
  const fleetDisabled = $derived(effortAvailability(fleetPolicy, selector, supported, aliases).filter(level => level.disabled).map(level => EFFORT_LABEL[level.level]));
  function restriction(pattern: string): string {
    return pattern === "*" ? "all models" : pattern.endsWith("/*") ? `provider ${pattern.slice(0, -2)}` : pattern;
  }
</script>

<section class="effort-availability" class:compact aria-label={label} data-testid="effort-availability" data-selector={selector}>
  <div class="heading"><strong>{label}</strong>{#if !fleet}<span class="scope">{overridden.has(field) ? "Machine override" : "Follows All machines"}</span>{/if}</div>
  <p>{description}</p>
  <div class="levels">
    <div class="auto"><span>Auto</span><small>Always enabled</small></div>
    {#each levels as state (state.level)}
      <label class="check">
        <input type="checkbox" role="switch" aria-label={`Enable ${EFFORT_LABEL[state.level]} effort for ${label}`} checked={!state.disabled} disabled={disabled || state.blockedBy.length > 0} onchange={event => void onsave(field, setEffortEnabled(policy.models[selector], state.level, event.currentTarget.checked))} />
        <span>{EFFORT_LABEL[state.level]}{#if state.blockedBy.length}<small>Disabled by {state.blockedBy.map(restriction).join(", ")}</small>{/if}</span>
      </label>
    {/each}
  </div>
  {#if !levels.length}<p class="note">This model offers no explicit effort levels. Auto remains available.</p>{/if}
  {#if !fleet}
    <div class="inheritance"><span>All machines: {fleetDisabled.length ? `${fleetDisabled.join(", ")} disabled` : "All supported levels enabled"}</span>{#if overridden.has(field)}<button class="reset" type="button" {disabled} data-tooltip="Reset model rule" onclick={() => void onreset(field)}>Use All machines</button>{/if}</div>
  {/if}
</section>

<style>
  .effort-availability { min-width: 0; margin: 0; padding: 12px 16px; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--panel); }
  .effort-availability.compact { margin: 0; padding: 12px 0; border: 0; border-top: 1px solid var(--border); border-radius: 0; background: transparent; }
  .heading { display: flex; align-items: center; justify-content: space-between; gap: 12px; flex-wrap: wrap; }
  strong { color: var(--text); font-size: var(--fs-sm); font-weight: 500; }
  p { margin: 6px 0 12px; color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  .scope, small, .inheritance { color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  .levels { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 6px 20px; }
  .auto { display: flex; align-items: center; justify-content: space-between; gap: 8px; min-height: 28px; padding-right: 6px; color: var(--text); font-size: var(--fs-xs); }
  .check { display: flex; align-items: center; min-width: 0; min-height: 28px; gap: 8px; color: var(--text); font-size: var(--fs-xs); line-height: 1.5; cursor: pointer; }
  .check input { flex-shrink: 0; }
  .check span { display: flex; flex-direction: column; min-width: 0; overflow-wrap: anywhere; }
  .check:has(input:disabled) { color: var(--muted); cursor: default; }
  .inheritance { display: flex; align-items: center; gap: 8px 16px; flex-wrap: wrap; margin-top: 12px; }
  .reset { padding: 0; border: 0; background: none; color: var(--accent); font-size: var(--fs-xs); text-align: left; }
  .note { margin-bottom: 0; }
  @media (max-width: 640px) { .levels { grid-template-columns: minmax(0, 1fr); } }
</style>
