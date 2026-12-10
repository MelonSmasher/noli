<script lang="ts">
  import { styledSelect } from "$lib/styled-select";
  import { inheritedRoleRoute, roleInheritanceLabel } from "$lib/model-roles";
  import type { AccountView, ModelView, RoleRouteDto, RoutingPolicyDto } from "@melonsmasher/noli-contracts";
  import { commonEfforts, EFFORT_LABEL, isShortcut, selectableModels } from "./policy-form";
  import Icon from "../Icon.svelte";

  let { definition, policy, fleetPolicy, models, accounts = [], fleet, overridden, disabled, expanded, id, repairId, onrepair, canReconnect, ontoggle, onsave, onreset }: {
    definition: { name: string; label: string; description: string };
    policy: RoutingPolicyDto;
    fleetPolicy: RoutingPolicyDto;
    models: ModelView[];
    accounts?: AccountView[];
    fleet: boolean;
    overridden: boolean;
    disabled: boolean;
    expanded: boolean;
    id: string;
    repairId?: (account: AccountView) => string;
    onrepair?: (account: AccountView) => void;
    canReconnect?: (account: AccountView) => boolean;
    ontoggle: () => void;
    onsave: (route: RoleRouteDto) => Promise<unknown>;
    onreset: (action: "inherit" | "default") => Promise<unknown>;
  } = $props();
  const role = $derived(definition.name);
  const ownRoute = $derived(policy.roles[role]);
  const route = $derived(inheritedRoleRoute(policy, role) ?? { primary: "", effort: null, fallbacks: [] });
  const roleEfforts = $derived(commonEfforts(route, models));
  const available = $derived(selectableModels(models));
  // A saved shortcut shows as the model it routes to.
  const choice = (modelId: string) => { const model = models.find(candidate => candidate.id === modelId); return isShortcut(model) ? model?.metadata?.variant_of ?? modelId : modelId; };
  const primaryChoice = $derived(choice(route.primary));
  const inheritedLabel = $derived(roleInheritanceLabel(role));
  const triggers = $derived(Object.entries(policy.switch_models_when ?? {}).filter(([, enabled]) => enabled).map(([key]) => key.replaceAll("_", " ")));
  const origin = $derived(overridden ? "Machine override" : ownRoute ? fleet ? "Fleet default" : "Inherits fleet default" : route.primary ? inheritedLabel : "Not configured");
  const steps = $derived((route.primary ? [route.primary, ...route.fallbacks] : []).map(modelId => {
    const model = models.find(candidate => candidate.id === modelId);
    const available = model?.sources.some(source => source.available);
    const blockers = available ? [] : [...new Set(model?.sources.map(source => source.unavailable_reason).filter(Boolean))];
    const repairs = available ? [] : accounts.filter(account => account.status.status === "needs_sign_in" && canReconnect?.(account) && model?.sources.some(source => source.enabled && source.account_id === account.id));
    const unresolved = isShortcut(model) && !model?.metadata?.variant_of;
    return { modelId, name: model ? unresolved ? `${model.name} (subscription shortcut)` : model.name : modelId, available, blockers, repairs, status: model?.status };
  }));

  async function save(next: RoleRouteDto) {
    const effort = next.effort && commonEfforts(next, models).includes(next.effort) ? next.effort : null;
    await onsave({ ...next, effort });
  }
  function move(index: number, delta: -1 | 1) {
    const fallbacks = [...route.fallbacks];
    [fallbacks[index], fallbacks[index + delta]] = [fallbacks[index + delta]!, fallbacks[index]!];
    void save({ ...route, fallbacks });
  }
</script>

<div class="role">
  <div class="route-header">
    <div><h3>{definition.label}</h3><small>{origin}</small></div>
    <button {id} class="btn ghost sm" type="button" aria-expanded={expanded} onclick={ontoggle}>{expanded ? "Close editor" : "Edit route"}</button>
  </div>
  {#if steps.length}
    <ol class="route-chain" aria-label={`${definition.label} route`}>
      {#each steps as step, index (step.modelId)}
        <li>
          <small>{index === 0 ? "Primary" : `Fallback ${index}`}</small>
          <strong>{step.name}</strong>
          <small>{step.available ? "Available at last check" : step.blockers.length ? step.blockers.join("; ") : step.status || "No available source reported"}</small>
          {#each step.repairs as account (account.id)}
            <button id={index === steps.findIndex(candidate => candidate.repairs.includes(account)) ? repairId?.(account) : undefined} class="btn ghost sm" type="button" onclick={() => onrepair?.(account)}>Review {account.label} sign-in</button>
          {/each}
        </li>
      {/each}
    </ol>
    <small class="route-condition">{route.effort && roleEfforts.includes(route.effort) ? EFFORT_LABEL[route.effort] ?? route.effort : route.effort ? "Auto · saved effort unavailable" : "Uses default effort"}{route.fallbacks.length ? ` · ${triggers.length ? `Try fallback after ${triggers.join(", ")}` : "Fallback triggers off"}` : ""}</small>
  {:else}
    <p class="route-condition">{role.startsWith("council-") ? "Choose a model for this council slot." : "Choose a primary model to configure this route."}</p>
  {/if}
  {#if expanded}
    <div class="role-edit">
      <p class="role-note">{definition.description} <span class="native-role">@{role}</span></p>
      <div class="fields">
        <label>Model<select use:styledSelect class="select" aria-label={`${definition.label} role model`} value={primaryChoice} {disabled} onchange={event => void save({ ...route, primary: event.currentTarget.value, fallbacks: route.fallbacks.filter(id => choice(id) !== event.currentTarget.value) })}>
          {#if route.primary && !available.some(model => model.id === primaryChoice)}<option value={primaryChoice}>{steps[0]?.name ?? route.primary} · unavailable</option>{:else if !route.primary}<option value="" disabled>Choose a model</option>{/if}
          {#each available as model}<option value={model.id}>{model.name}</option>{/each}
        </select></label>
        <label>Thinking effort<select use:styledSelect class="select" aria-label={`${definition.label} thinking effort`} value={route.effort && !roleEfforts.includes(route.effort) ? "unavailable" : route.effort ?? ""} {disabled} onchange={event => void save({ ...route, effort: event.currentTarget.value || null })}>
          {#if route.effort && !roleEfforts.includes(route.effort)}<option value="unavailable" disabled>Auto · saved effort unavailable</option>{/if}
          <option value="">Use default effort</option>
          {#each roleEfforts as level}<option value={level}>{EFFORT_LABEL[level] ?? level}</option>{/each}
        </select></label>
      </div>
      <small>Effort must be enabled for the entire fallback chain. Unsupported saved effort uses Auto.</small>
      <div class="fallbacks">
        <span class="caption">Then try, in order</span>
        {#each route.fallbacks as fallback, index (fallback)}
          <div class="fallback-row"><span>{steps.find(step => step.modelId === fallback)?.name ?? fallback}</span>
            <button class="icon-btn" type="button" aria-label={`Move ${fallback} earlier`} disabled={disabled || index === 0} onclick={() => move(index, -1)}><Icon name="up" size={12} /></button>
            <button class="icon-btn down" type="button" aria-label={`Move ${fallback} later`} disabled={disabled || index === route.fallbacks.length - 1} onclick={() => move(index, 1)}><Icon name="up" size={12} /></button>
            <button class="icon-btn" type="button" aria-label={`Remove fallback ${fallback}`} {disabled} onclick={() => void save({ ...route, fallbacks: route.fallbacks.filter(id => id !== fallback) })}><Icon name="x" size={12} /></button>
          </div>
        {/each}
        <select use:styledSelect class="select" aria-label={`Add a fallback for ${definition.label}`} value="" {disabled} onchange={event => { if (event.currentTarget.value) void save({ ...route, fallbacks: [...route.fallbacks, event.currentTarget.value] }); event.currentTarget.value = ""; }}>
          <option value="">Add fallback…</option>
          {#each available.filter(model => model.id !== primaryChoice && !route.fallbacks.some(id => choice(id) === model.id)) as model}<option value={model.id}>{model.name}</option>{/each}
        </select>
      </div>
      {#if !fleet}
        <p class="inheritance">All machines: {fleetPolicy.roles[role]?.primary ?? inheritedLabel}
          {#if overridden}<button class="reset" type="button" {disabled} onclick={() => void onreset("inherit")}>Use fleet default</button>{/if}
        </p>
      {:else if role !== "default" && ownRoute}
        <button class="reset" type="button" {disabled} onclick={() => void onreset("default")}>{role.startsWith("council-") ? "Clear configuration" : inheritedLabel}</button>
      {/if}
    </div>
  {/if}
</div>

<style>
  .role { min-width: 0; padding: 14px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--panel); }
  .route-header { display: flex; align-items: start; justify-content: space-between; gap: 8px; flex-wrap: wrap; }
  .route-header h3 { margin: 0; font-size: 18px; font-weight: 600; }
  .route-chain { display: grid; gap: 6px; padding: 0; margin: 14px 0 10px; list-style: none; }
  .route-chain li { display: grid; justify-items: start; gap: 4px; padding: 8px 12px; border-inline-start: 2px solid var(--border-strong); background: var(--bg); overflow-wrap: anywhere; }
  .route-chain li:first-child { border-inline-start-color: var(--accent); }
  .route-condition { display: block; margin-block: 8px; color: var(--muted); }
  .role-edit { padding-top: 16px; border-top: 1px solid var(--border); }
  .role-note { margin: 0 0 12px; color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  .fields { display: grid; grid-template-columns: minmax(0, 2fr) minmax(0, 1fr); gap: 14px; margin-bottom: 8px; }
  label { display: flex; flex-direction: column; gap: 6px; font-size: var(--fs-xs); color: var(--muted); }
  small, .inheritance { color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  .select { min-height: 32px; height: 32px; font-size: var(--fs-sm); max-width: 100%; }
  .fallbacks { margin: 16px 0 12px; display: flex; flex-direction: column; gap: 6px; }
  .caption { color: var(--muted); font-size: var(--fs-xs); }
  .fallback-row { display: flex; gap: 6px; align-items: center; padding: 6px 8px; background: var(--bg); border-radius: var(--radius); font-size: var(--fs-sm); }
  .fallback-row span { flex: 1; min-width: 0; overflow-wrap: anywhere; }
  .down :global(svg) { transform: rotate(180deg); }
  .native-role { color: var(--muted); font-family: var(--mono); }
  .reset { display: block; padding: 0; border: 0; background: none; color: var(--accent); font-size: var(--fs-xs); margin-top: 5px; text-align: left; }
  .icon-btn { display: grid; place-items: center; width: 24px; height: 24px; border: 0; border-radius: var(--radius); background: transparent; color: var(--muted); }
  .icon-btn:hover:not(:disabled) { background: var(--panel-hover); color: var(--text); }
  .icon-btn:disabled { opacity: .3; }
  @media (max-width: 640px) { .role :global(button.btn), .role .select { min-height: 44px; } }
  @media (max-width: 640px) { .fields { grid-template-columns: minmax(0, 1fr); } }
</style>
