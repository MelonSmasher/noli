import { AUTO_EFFORT_CHOICE_ID, type EnvironmentId, type ServerConfig } from "@noli/contracts";
import { Atom } from "effect/reactivity";

type ServerProviderEntry = ServerConfig["providers"][number];

/** Drops the Auto effort choice, which only sends the model's default level while the setting is off. */
function withoutAutoEffortChoice(provider: ServerProviderEntry): ServerProviderEntry {
  const models = modelsWithoutAuto(provider.models);
  // A folder's own models replace the machine's in its threads.
  let snapshotsChanged = false;
  const workspaceSnapshots = (provider.workspaceSnapshots ?? []).map((snapshot) => {
    const own = snapshot.models && modelsWithoutAuto(snapshot.models);
    if (own === snapshot.models) return snapshot;
    snapshotsChanged = true;
    return { ...snapshot, models: own };
  });
  if (models === provider.models && !snapshotsChanged) return provider;
  return { ...provider, models, ...(snapshotsChanged ? { workspaceSnapshots } : {}) };
}

function modelsWithoutAuto(models: ServerProviderEntry["models"]): ServerProviderEntry["models"] {
  let changed = false;
  const stripped = models.map((model) => {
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
  return changed ? stripped : models;
}

/** The environment's providers, without the Auto effort choice while its Labs setting is off. */
export function autoEffortProvidersAtom(
  rawProvidersAtom: (environmentId: EnvironmentId) => Atom.Atom<ServerConfig["providers"] | null>,
  settingsValueAtom: (environmentId: EnvironmentId) => Atom.Atom<ServerConfig["settings"] | null>,
) {
  return Atom.family((environmentId: EnvironmentId) => {
    // Keeps each provider's identity while it does not change.
    const stripped = new WeakMap<ServerProviderEntry, ServerProviderEntry>();
    const enabledAtom = Atom.make(
      (get) => get(settingsValueAtom(environmentId))?.autoEffortEnabled === true,
    ).pipe(Atom.withLabel(`environment-data:server:auto-effort-enabled:${environmentId}`));
    return Atom.make((get) => {
      const providers = get(rawProvidersAtom(environmentId));
      if (providers === null || get(enabledAtom)) return providers;
      let changed = false;
      const next = providers.map((provider) => {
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
