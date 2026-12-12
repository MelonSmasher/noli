import { AUTO_EFFORT_CHOICE_ID, type EnvironmentId, type ServerConfig } from "@noli/contracts";
import { Atom } from "effect/reactivity";

type ServerProviderEntry = ServerConfig["providers"][number];

/**
 * Drops the Auto effort choice. While auto effort is off for a harness, Auto only sends the
 * model's default level, so it is not offered.
 */
function withoutAutoEffortChoice(provider: ServerProviderEntry): ServerProviderEntry {
  let changed = false;
  const models = provider.models.map((model) => {
    const descriptors = model.capabilities?.optionDescriptors;
    if (
      model.capabilities == null ||
      descriptors === undefined ||
      !descriptors.some(
        (descriptor) =>
          descriptor.type === "select" &&
          descriptor.options.some((option) => option.id === AUTO_EFFORT_CHOICE_ID),
      )
    ) {
      return model;
    }
    changed = true;
    return {
      ...model,
      capabilities: {
        ...model.capabilities,
        optionDescriptors: descriptors.map((descriptor) => {
          if (descriptor.type !== "select") return descriptor;
          const options = descriptor.options.filter(
            (option) => option.id !== AUTO_EFFORT_CHOICE_ID,
          );
          if (descriptor.currentValue !== AUTO_EFFORT_CHOICE_ID) return { ...descriptor, options };
          const { currentValue: _auto, ...rest } = descriptor;
          return { ...rest, options };
        }),
      },
    };
  });
  return changed ? { ...provider, models } : provider;
}

/** The environment's providers with the Auto effort choice dropped for harnesses that have auto effort off. */
export function autoEffortProvidersAtom(
  rawProvidersAtom: (environmentId: EnvironmentId) => Atom.Atom<ServerConfig["providers"] | null>,
  settingsValueAtom: (environmentId: EnvironmentId) => Atom.Atom<ServerConfig["settings"] | null>,
) {
  const autoEffortEnabledAtom = Atom.family((environmentId: EnvironmentId) =>
    Atom.make(
      (get) => get(settingsValueAtom(environmentId))?.accountRouting.autoEffort.enabled ?? null,
    ).pipe(
      Atom.withEquality((a, b) => JSON.stringify(a) === JSON.stringify(b)),
      Atom.withLabel(`environment-data:server:auto-effort-enabled:${environmentId}`),
    ),
  );
  return Atom.family((environmentId: EnvironmentId) => {
    // Keeps each provider's identity while neither it nor the auto effort switches change.
    let stripped = new WeakMap<ServerProviderEntry, ServerProviderEntry>();
    let strippedFor: Readonly<Record<string, boolean>> | null = null;
    return Atom.make((get) => {
      const providers = get(rawProvidersAtom(environmentId));
      const enabled = get(autoEffortEnabledAtom(environmentId));
      if (providers === null) return null;
      if (enabled !== strippedFor) {
        stripped = new WeakMap();
        strippedFor = enabled;
      }
      let changed = false;
      const next = providers.map((provider) => {
        if (enabled?.[provider.driver] === true) return provider;
        let shown = stripped.get(provider);
        if (shown === undefined) {
          shown = withoutAutoEffortChoice(provider);
          stripped.set(provider, shown);
        }
        if (shown !== provider) changed = true;
        return shown;
      });
      return changed ? next : providers;
    }).pipe(Atom.withLabel(`environment-data:server:providers:${environmentId}`));
  });
}
