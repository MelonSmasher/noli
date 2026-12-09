import type { ModelRuleDto, ModelView, PolicyScope, RoleRouteDto, RoutingPolicyDto } from "@melonsmasher/noli-contracts";

export function pointerPart(value: string): string {
  return value.replaceAll("~", "~0").replaceAll("/", "~1");
}
export const modelField = (selector: string): string => `models/${pointerPart(selector)}`;
export const favoriteField = (model: string): string => `favorite_models/${pointerPart(model)}`;
export const accountField = (id: string, field: string): string => `accounts/${pointerPart(id)}/${field}`;
export const familySelector = (family: string, model: string): string => `${family}/${model}`;
export const sourceSelector = (account: string, model: string): string => `account:${account}/${model}`;

export const EFFORT_LEVELS = ["none", "minimal", "low", "medium", "high", "xhigh", "max"] as const;
export const EFFORT_LABEL: Record<string, string> = { auto: "Auto", none: "Off", minimal: "Minimal", low: "Low", medium: "Medium", high: "High", xhigh: "Extra high", max: "Max" };

/** Model rules are signed as a whole; availability edits must retain all other fields. */
export function updateModelRule(existing: ModelRuleDto | undefined, patch: Partial<ModelRuleDto>): ModelRuleDto {
  return {
    alias: null, display_name: null, hidden: false, max_concurrent: null, native_tools: null,
    capabilities: null, payload_defaults: {}, payload_overrides: {}, payload_filters: [], effort_map: {}, disabled_efforts: [],
    ...existing, ...patch,
  };
}

/** A narrower source rule cannot undo a broader model/family disable. */
export function modelBlocked(policy: RoutingPolicyDto, model: string, family?: string, account?: string): boolean {
  const names = [model, ...(family ? [familySelector(family, model)] : []), ...(account ? [sourceSelector(account, model)] : [])];
  return Object.entries(policy.models).some(([pattern, rule]) => rule?.hidden && names.some(name => selectorMatches(pattern, name)));
}

function selectorMatches(pattern: string, name: string): boolean {
  const parts = pattern.split("*");
  if (parts.length === 1) return pattern === name;
  let cursor = 0;
  for (let index = 0; index < parts.length; index++) {
    const part = parts[index]!;
    const found = name.indexOf(part, cursor);
    if (found < 0 || index === 0 && found !== 0) return false;
    cursor = found + part.length;
  }
  return pattern.endsWith("*") || name.endsWith(parts.at(-1)!);
}

/** Local effort controls cannot undo restrictions from another matching rule. */
export function effortAvailability(policy: RoutingPolicyDto, selector: string, supported: readonly string[] = EFFORT_LEVELS, aliases: readonly string[] = []): { level: string; disabled: boolean; blockedBy: string[] }[] {
  const names = [selector, ...aliases];
  const broader = Object.entries(policy.models).filter(([pattern]) => pattern !== selector && names.some(name => selectorMatches(pattern, name)));
  return EFFORT_LEVELS.filter(level => supported.includes(level)).map(level => {
    const blockedBy = broader.filter(([, rule]) => rule?.disabled_efforts?.includes(level)).map(([pattern]) => pattern);
    return { level, disabled: blockedBy.length > 0 || (policy.models[selector]?.disabled_efforts?.includes(level) ?? false), blockedBy };
  });
}

/** Effort toggles edit the signed model rule without changing model availability or metadata. */
export function setEffortEnabled(existing: ModelRuleDto | undefined, level: string, enabled: boolean): ModelRuleDto {
  if (!EFFORT_LEVELS.some(candidate => candidate === level)) return updateModelRule(existing, {});
  const disabled = new Set(existing?.disabled_efforts ?? []);
  if (enabled) disabled.delete(level); else disabled.add(level);
  return updateModelRule(existing, { disabled_efforts: EFFORT_LEVELS.filter(candidate => disabled.has(candidate)) });
}

/** A shortcut (`default`, `opus`) is a name for another listed model, never a choice of its own. */
export function isShortcut(model: ModelView | undefined): boolean {
  return model?.metadata?.visibility === "shortcut";
}

/** Models a route, plan or dispatcher may choose: enabled, serving and not a shortcut. */
export function selectableModels(models: ModelView[]): ModelView[] {
  return models.filter(model => model.enabled && !isShortcut(model) && !(model.status ?? "").startsWith("Not available"));
}

export function commonEfforts(route: RoleRouteDto, models: ModelView[]): string[] {
  const chain = [route.primary, ...route.fallbacks];
  function levels(id: string): string[] {
    const model = models.find(model => model.id === id);
    return model?.allowed_reasoning_levels ?? model?.reasoning_levels ?? [];
  }
  return levels(chain[0]!).filter(level => chain.every(id => levels(id).includes(level)));
}

/** Fleet/local policy documents never share a cache slot or accept another target's response. */
export function scopeKey(machine: string, scope: PolicyScope): string {
  return `${machine}\0${scope.scope === "machine" ? `machine:${scope.machine_id}` : scope.scope}`;
}
export function matchesScope(actual: PolicyScope, requested: PolicyScope): boolean {
  if (requested.scope === "this_machine") return actual.scope === "this_machine" || actual.scope === "machine";
  return actual.scope === requested.scope && (actual.scope !== "machine" || requested.scope === "machine" && actual.machine_id === requested.machine_id);
}
export class ScopedRequests {
  #generation = 0;
  #key = "";
  begin(key: string): number { this.#key = key; return ++this.#generation; }
  accepts(key: string, generation: number): boolean { return key === this.#key && generation === this.#generation; }
}

/** Gateway models have a provider-qualified picker id, distinct from their routing selector. */
export function pickerIds(model: string, options: { id: string }[]): string[] {
  const matches = [...new Set(options.filter(option => option.id === model || option.id.slice(option.id.indexOf("/") + 1) === model).map(option => option.id))];
  const qualified = matches.filter(id => id !== model);
  return qualified.length ? qualified : matches.length ? matches : [model];
}
