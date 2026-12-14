import {
  ANY_ACCOUNT_DRIVERS,
  accountIdOfInstance,
  anyAccountInstanceId,
  PROVIDER_DISPLAY_NAMES,
  type ServerProvider,
  type ServerProviderModel,
} from "@noli/contracts";

const cache = new WeakMap<ReadonlyArray<ServerProvider>, ReadonlyArray<ServerProvider>>();

const rank = (provider: ServerProvider) =>
  (provider.enabled ? 0 : 4) +
  (provider.auth.status === "authenticated" ? 0 : 2) +
  (provider.status === "ready" ? 0 : 1);

/**
 * Adds the "Any <provider> account" instance for each harness with at least one account, so
 * pickers and selection checks see it like any other instance. It shows the best account's state
 * and every model an enabled account offers; it has no usage of its own and never reaches an
 * adapter, because the router maps it to a real account per turn.
 */
export const withAnyAccountProviders = (
  providers: ReadonlyArray<ServerProvider>,
): ReadonlyArray<ServerProvider> => {
  const cached = cache.get(providers);
  if (cached !== undefined) return cached;
  const virtual = ANY_ACCOUNT_DRIVERS.flatMap((driver) => {
    const instanceId = anyAccountInstanceId(driver);
    if (providers.some((provider) => provider.instanceId === instanceId)) return [];
    const members = providers
      .filter(
        (provider) =>
          provider.driver === driver && accountIdOfInstance(provider.instanceId) !== undefined,
      )
      .toSorted((a, b) => rank(a) - rank(b));
    const lead = members[0];
    if (lead === undefined) return [];
    const models = new Map<string, ServerProviderModel>();
    for (const member of members) {
      if (!member.enabled) continue;
      for (const model of member.models) {
        if (!models.has(model.slug)) models.set(model.slug, model);
      }
    }
    const {
      runtimePaths: _runtimePaths,
      usageLimits: _usageLimits,
      updateState: _updateState,
      accentColor: _accentColor,
      badgeLabel: _badgeLabel,
      ...shared
    } = lead;
    return [
      {
        ...shared,
        instanceId,
        displayName: `Any ${PROVIDER_DISPLAY_NAMES[driver] ?? driver} account`,
        enabled: members.some((member) => member.enabled),
        models: lead.enabled ? [...models.values()] : lead.models,
      } satisfies ServerProvider,
    ];
  });
  const result = virtual.length === 0 ? providers : [...virtual, ...providers];
  cache.set(providers, result);
  return result;
};
