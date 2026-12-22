import type { ScopedProjectRef } from "@noli/contracts";
import { withDefaultAutoEffort } from "@noli/shared/autoEffort";
import { resolveProjectSettings } from "@noli/shared/projectSettings";
import { resolveNewThreadModelSelection } from "@noli/shared/usageLimits";

import { type DraftId, useComposerDraftStore } from "../composerDraftStore";
import { resolveProjectDefaultProviderModelSelection } from "../providerInstances";
import { readProject } from "../state/entities";
import { readEnvironment, readEnvironmentProviders } from "../state/environments";
import { hasExplicitComposerModelSelection } from "./chatThreadActions";

/** What a new thread in the project starts on: its default model, or the fallback while that is out. */
function newThreadModel(projectRef: ScopedProjectRef, hasStickyModel: boolean) {
  const project = readProject(projectRef);
  const settings = readEnvironment(projectRef.environmentId)?.serverConfig?.settings;
  const providers = readEnvironmentProviders(projectRef.environmentId) ?? [];
  const defaultSelection = settings
    ? resolveProjectSettings(settings, projectRef.projectId, project ?? undefined).settings
        .defaultModelSelection
    : (project?.defaultModelSelection ?? null);
  const resolution = resolveNewThreadModelSelection({
    defaultSelection:
      defaultSelection ??
      (hasStickyModel || !settings
        ? null
        : resolveProjectDefaultProviderModelSelection(providers, settings, projectRef.projectId)),
    fallbackSelection: settings?.fallbackModelSelection ?? null,
    providers,
    ...(settings ? { settings } : {}),
    projectId: projectRef.projectId,
    now: Date.now(),
  });
  return { defaultSelection, resolution };
}

/** Gives a draft that moved project or machine the model a new thread there would start with. */
export function seedDraftModelSelection(draftId: DraftId, projectRef: ScopedProjectRef): void {
  const store = useComposerDraftStore.getState();
  if (hasExplicitComposerModelSelection(store.getComposerDraft(draftId))) return;
  store.applyStickyState(draftId);
  const { defaultSelection, resolution } = newThreadModel(
    projectRef,
    useComposerDraftStore.getState().stickyActiveProvider !== null,
  );
  const selection = resolution.fallback ? resolution.selection : defaultSelection;
  if (selection) store.setModelSelection(draftId, selection, { replaceOptions: true });
  seedDefaultAutoEffort(draftId, projectRef);
}

/** Puts a new thread's model on Auto effort when that is the default effort on its machine. */
export function seedDefaultAutoEffort(draftId: DraftId, projectRef: ScopedProjectRef): void {
  const store = useComposerDraftStore.getState();
  const settings = readEnvironment(projectRef.environmentId)?.serverConfig?.settings;
  const draft = store.getComposerDraft(draftId);
  if (!settings || hasExplicitComposerModelSelection(draft)) return;
  const seeded = draft?.activeProvider
    ? draft.modelSelectionByProvider[draft.activeProvider]
    : newThreadModel(projectRef, false).resolution.selection;
  if (!seeded) return;
  const selection = withDefaultAutoEffort(
    seeded,
    settings,
    readEnvironmentProviders(projectRef.environmentId) ?? [],
    readProject(projectRef)?.workspaceRoot,
  );
  if (selection !== seeded) store.setModelSelection(draftId, selection, { replaceOptions: true });
}
