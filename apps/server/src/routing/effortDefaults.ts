/** What `auto` effort is when nothing rates the task: the model's own default level. */
import {
  AUTO_EFFORT_CHOICE_ID,
  type ModelSelection,
  type SelectProviderOptionDescriptor,
  type ServerProvider,
} from "@noli/contracts";

/** The model's reasoning control named by the selection's option, when it offers Auto. */
export const reasoningDescriptorFor = (
  providers: ReadonlyArray<ServerProvider>,
  selection: ModelSelection,
  optionId: string,
): SelectProviderOptionDescriptor | undefined => {
  const provider = providers.find((candidate) => candidate.instanceId === selection.instanceId);
  const model = provider?.models.find(
    (candidate) =>
      candidate.slug === selection.model || candidate.aliases?.includes(selection.model) === true,
  );
  const descriptor = model?.capabilities?.optionDescriptors?.find(
    (candidate) => candidate.id === optionId,
  );
  return descriptor?.type === "select" ? descriptor : undefined;
};

/** The level the harness uses when none is chosen: its marked default, else its current value. */
export const modelDefaultLevel = (descriptor: SelectProviderOptionDescriptor): string | undefined =>
  descriptor.options.find(
    (option) => option.isDefault === true && option.id !== AUTO_EFFORT_CHOICE_ID,
  )?.id ??
  (descriptor.currentValue === AUTO_EFFORT_CHOICE_ID ? undefined : descriptor.currentValue);

/** For a one-off model call, such as text generation, `auto` is the model's default level. */
export const withModelDefaultEffort = (
  selection: ModelSelection,
  providers: ReadonlyArray<ServerProvider>,
): ModelSelection => {
  const option = selection.options?.find((entry) => entry.value === AUTO_EFFORT_CHOICE_ID);
  if (option === undefined) return selection;
  const descriptor = reasoningDescriptorFor(providers, selection, option.id);
  const level = descriptor === undefined ? undefined : modelDefaultLevel(descriptor);
  return {
    ...selection,
    options: (selection.options ?? []).flatMap((entry) =>
      entry.id !== option.id
        ? [entry]
        : level === undefined
          ? []
          : [{ id: entry.id, value: level }],
    ),
  };
};
