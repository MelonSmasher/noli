import type { ScopedProjectRef } from "@noli/contracts";
import { scopedThreadKey, scopeThreadRef } from "@noli/client-runtime/environment";
import { resolveProjectSettings } from "@noli/shared/projectSettings";
import { resolveNewThreadModelSelection } from "@noli/shared/usageLimits";

import { pickAutoModel } from "../components/chat/autoModelPicks";
import { type DraftId, useComposerDraftStore } from "../composerDraftStore";
import { resolveProjectDefaultProviderModelSelection } from "../providerInstances";
import { readProject } from "../state/entities";
import { readEnvironment, readEnvironmentProviders } from "../state/environments";
import { hasExplicitComposerModelSelection } from "./chatThreadActions";

/** Gives a draft that moved project or machine the model a new thread there would start with. */
export function seedDraftModelSelection(draftId: DraftId, projectRef: ScopedProjectRef): void {
  const store = useComposerDraftStore.getState();
  if (hasExplicitComposerModelSelection(store.getComposerDraft(draftId))) return;
  store.applyStickyState(draftId);
  const project = readProject(projectRef);
  const settings = readEnvironment(projectRef.environmentId)?.serverConfig?.settings;
  const providers = readEnvironmentProviders(projectRef.environmentId) ?? [];
  const threadId = store.getDraftSession(draftId)?.threadId;
  // "Auto for new threads" on the new machine, where its build can choose a model.
  if (
    threadId !== undefined &&
    settings?.accountRouting.autoModel.forNewThreads === true &&
    readEnvironment(projectRef.environmentId)?.serverConfig?.autoModel === true
  ) {
    pickAutoModel(scopedThreadKey(scopeThreadRef(projectRef.environmentId, threadId)));
  }
  const defaultSelection = settings
    ? resolveProjectSettings(settings, projectRef.projectId, project ?? undefined).settings
        .defaultModelSelection
    : (project?.defaultModelSelection ?? null);
  const resolution = resolveNewThreadModelSelection({
    defaultSelection:
      defaultSelection ??
      (useComposerDraftStore.getState().stickyActiveProvider !== null || !settings
        ? null
        : resolveProjectDefaultProviderModelSelection(providers, settings, projectRef.projectId)),
    fallbackSelection: settings?.fallbackModelSelection ?? null,
    providers,
    ...(settings ? { settings } : {}),
    projectId: projectRef.projectId,
    now: Date.now(),
  });
  const selection = resolution.fallback ? resolution.selection : defaultSelection;
  if (selection) store.setModelSelection(draftId, selection, { replaceOptions: true });
}
