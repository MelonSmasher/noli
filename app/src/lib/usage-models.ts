import type { ModelOption } from "@melonsmasher/noli-contracts";

type ModelIdentity = { name: string; providers: string[] };

/** The ledger records upstream IDs; the picker also includes its transport prefix. */
export function usageModelIndex(models: readonly ModelOption[]): ReadonlyMap<string, ModelIdentity> {
  const exact = new Map<string, ModelIdentity>();
  const upstream = new Map<string, ModelIdentity>();
  for (const model of models) {
    const identity = { name: model.name, providers: model.provider.split(", ").filter(Boolean) };
    exact.set(model.id, identity);
    const id = model.id.slice(model.id.indexOf("/") + 1);
    const previous = upstream.get(id);
    if (previous) {
      // One upstream model can be served by several providers. Do not pretend
      // the aggregate row identifies which serving account handled each request.
      for (const provider of identity.providers) if (!previous.providers.includes(provider)) previous.providers.push(provider);
    } else upstream.set(id, { ...identity, providers: [...identity.providers] });
  }
  return new Map([...upstream, ...exact]);
}

/** Unknown/retired models retain their ID instead of an invented marketing name. */
export function usageModelIdentity(id: string, label: string, models: ReadonlyMap<string, ModelIdentity>): ModelIdentity {
  return models.get(id) ?? { name: label, providers: [] };
}
