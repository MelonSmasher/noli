import {
  AUTO_EFFORT_CHOICE_ID,
  type ModelSelection,
  type ServerProvider,
  type ServerSettings,
} from "@noli/contracts";

type Providers = ReadonlyArray<
  Pick<ServerProvider, "instanceId" | "models"> &
    Partial<Pick<ServerProvider, "workspaceSnapshots">>
>;

export const onAutoEffort = (selection: ModelSelection): boolean =>
  selection.options?.some((option) => option.value === AUTO_EFFORT_CHOICE_ID) === true;

/**
 * The model's reasoning control that offers Auto effort, if it has one. A folder's own models
 * replace the machine's.
 */
export const autoEffortOptionId = (
  providers: Providers,
  selection: ModelSelection,
  cwd?: string | null,
): string | undefined => {
  const provider = providers.find((candidate) => candidate.instanceId === selection.instanceId);
  const folder = provider?.workspaceSnapshots?.find((snapshot) => snapshot.cwd === cwd);
  return (folder?.models ?? provider?.models)
    ?.find(
      (model) =>
        model.slug === selection.model || model.aliases?.includes(selection.model) === true,
    )
    ?.capabilities?.optionDescriptors?.find(
      (descriptor) =>
        descriptor.type === "select" &&
        descriptor.options.some((option) => option.id === AUTO_EFFORT_CHOICE_ID),
    )?.id;
};

/** A new thread's selection: on Auto effort when that is the default effort and the model offers it. */
export const withDefaultAutoEffort = (
  selection: ModelSelection,
  settings: Pick<ServerSettings, "autoEffortEnabled" | "accountRouting">,
  providers: Providers,
  cwd?: string | null,
): ModelSelection => {
  if (!settings.autoEffortEnabled || !settings.accountRouting.autoEffort.forNewThreads) {
    return selection;
  }
  const optionId = autoEffortOptionId(providers, selection, cwd);
  return optionId === undefined
    ? selection
    : {
        ...selection,
        options: [
          ...(selection.options ?? []).filter((option) => option.id !== optionId),
          { id: optionId, value: AUTO_EFFORT_CHOICE_ID },
        ],
      };
};
