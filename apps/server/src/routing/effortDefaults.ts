/** What `auto` effort is when nothing rates the task: the model's own default level. */
import {
  AUTO_EFFORT_CHOICE_ID,
  type ModelSelection,
  type SelectProviderOptionDescriptor,
  type ServerProvider,
} from "@noli/contracts";
import { DEFAULT_VARIANT_CHOICE_ID } from "@noli/shared/model";

/**
 * The model's reasoning control named by the selection's option, when it offers Auto. A folder's
 * own models replace the machine's, as they do in the composer; OpenCode's config can set both.
 */
export const reasoningDescriptorFor = (
  providers: ReadonlyArray<ServerProvider>,
  selection: ModelSelection,
  optionId: string,
  cwd?: string,
): SelectProviderOptionDescriptor | undefined => {
  const provider = providers.find((candidate) => candidate.instanceId === selection.instanceId);
  const folder = provider?.workspaceSnapshots?.find((snapshot) => snapshot.cwd === cwd);
  const model = (folder?.models ?? provider?.models)?.find(
    (candidate) =>
      candidate.slug === selection.model || candidate.aliases?.includes(selection.model) === true,
  );
  const descriptor = model?.capabilities?.optionDescriptors?.find(
    (candidate) => candidate.id === optionId,
  );
  return descriptor?.type === "select" ? descriptor : undefined;
};

/**
 * The level the harness uses when none is chosen: its marked default, else its current value.
 * OpenCode's marked variant is a guess, so there the choice that sends no variant wins.
 */
export const modelDefaultLevel = (descriptor: SelectProviderOptionDescriptor): string | undefined =>
  descriptor.options.find((option) => option.id === DEFAULT_VARIANT_CHOICE_ID)?.id ??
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
