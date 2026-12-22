import {
  AUTO_EFFORT_CHOICE_ID,
  type ModelSelection,
  type ServerProvider,
  type ServerSettings,
} from "@noli/contracts";

/** The model's reasoning control that offers Auto effort, if it has one. */
export const autoEffortOptionId = (
  providers: ReadonlyArray<Pick<ServerProvider, "instanceId" | "models">>,
  selection: ModelSelection,
): string | undefined =>
  providers
    .find((provider) => provider.instanceId === selection.instanceId)
    ?.models.find(
      (model) =>
        model.slug === selection.model || model.aliases?.includes(selection.model) === true,
    )
    ?.capabilities?.optionDescriptors?.find(
      (descriptor) =>
        descriptor.type === "select" &&
        descriptor.options.some((option) => option.id === AUTO_EFFORT_CHOICE_ID),
    )?.id;

/** A new thread's selection: on Auto effort when that is the default effort and the model offers it. */
export const withDefaultAutoEffort = (
  selection: ModelSelection,
  settings: Pick<ServerSettings, "autoEffortEnabled" | "accountRouting">,
  providers: ReadonlyArray<Pick<ServerProvider, "instanceId" | "models">>,
): ModelSelection => {
  if (!settings.autoEffortEnabled || !settings.accountRouting.autoEffort.forNewThreads) {
    return selection;
  }
  const optionId = autoEffortOptionId(providers, selection);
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
