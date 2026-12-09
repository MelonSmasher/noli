import type { ModelCatalog, ModelOption, ThreadSettings, ThreadSummary } from "@melonsmasher/noli-contracts";

export const AUTO_MODEL = "auto";
export const AUTO_EFFORT = "auto";

/** Picker/global policy spelling differs from OMP's native no-thinking ABI. */
export function canonicalEffort(effort: string): string {
  return effort === "off" ? "none" : effort;
}

export function nativeEffort(effort: string): string {
  return effort === "none" ? "off" : effort;
}

export interface ChatChoices {
  model: boolean;
  thinking: boolean;
}

/** Draft is durable first-turn eligibility, even if a native session was prewarmed. */
export function chatAutoModelAvailable(thread: Pick<ThreadSummary, "state" | "presentation"> | null | undefined): boolean {
  return thread?.state === "draft" && !thread.presentation?.auto_model;
}

export function chatModel(catalog: ModelCatalog | null, selection: string | null | undefined): ModelOption | null {
  const id = selection?.startsWith("@")
    ? catalog?.roles.find((role) => `@${role.name}` === selection)?.model
    : selection ?? catalog?.roles.find((role) => role.name === "default")?.model;
  const exact = catalog?.models.find((model) => model.id === id);
  if (exact) return exact;
  // Live OMP roles use a private provider id; the public catalog keeps the
  // concrete provider. A managed model's transport provider also follows the
  // accounts serving it (Codex subscription or OpenAI API key). Match the
  // model id, not the provider.
  const separator = id?.indexOf("/") ?? -1;
  if (!id?.startsWith("noli-") || separator === -1) return null;
  const modelId = id.slice(separator + 1);
  return catalog?.models.find((model) => model.id.slice(model.id.indexOf("/") + 1) === modelId) ?? null;
}

/** The catalog already excludes disabled concrete efforts; Auto is never excluded. */
export function chatEfforts(model: ModelOption | null): string[] {
  return [AUTO_EFFORT, ...(model?.thinking_levels.map(canonicalEffort).filter((effort) => effort !== AUTO_EFFORT) ?? [])];
}

export function allowedChatEffort(model: ModelOption | null, effort: string | null | undefined): string {
  const canonical = canonicalEffort(effort ?? AUTO_EFFORT);
  if (model && !model.reasoning && canonical === "none") return canonical;
  return canonical === AUTO_EFFORT || model?.thinking_levels.some((level) => canonicalEffort(level) === canonical)
    ? canonical
    : AUTO_EFFORT;
}

export function chatEffort(catalog: ModelCatalog | null, model: string | null | undefined, effort: string | null | undefined): string {
  return allowedChatEffort(chatModel(catalog, model), effort ?? catalog?.default_effort ?? AUTO_EFFORT);
}

/** Resolve first-load/host defaults, or just reconcile a previously selected draft. */
export function chatSettingsForCatalog(
  settings: ThreadSettings,
  catalog: ModelCatalog | null,
  choices: ChatChoices,
  applyDefaults = false,
): ThreadSettings {
  const keepModel = (!applyDefaults || choices.model) && !!settings.model &&
    (settings.model === AUTO_MODEL || !catalog || (catalog.refreshing && catalog.models.length === 0) || !!chatModel(catalog, settings.model));
  const model = keepModel ? settings.model ?? null
    : applyDefaults && !choices.model && catalog?.auto_model_enabled && (catalog.auto_model_default_for_new_threads ?? true) ? AUTO_MODEL
    : chatModel(catalog, null) ? "@default" : null;
  const thinking = applyDefaults && !choices.thinking
    ? catalog?.default_effort ?? AUTO_EFFORT
    : settings.thinking ?? catalog?.default_effort ?? AUTO_EFFORT;
  // Missing catalog data is not evidence that an explicit saved choice is invalid.
  const effort = model === AUTO_MODEL ? AUTO_EFFORT
    : catalog && !(catalog.refreshing && catalog.models.length === 0 && keepModel)
      ? chatEffort(catalog, model, thinking)
      : canonicalEffort(thinking);
  return { ...settings, model, thinking: nativeEffort(effort),
    ...(model === AUTO_MODEL ? { prewalk: { ...settings.prewalk, enabled: false } } : {}) };
}

export function newChatSettings(profile: string, catalog: ModelCatalog | null): ThreadSettings {
  return chatSettingsForCatalog(
    { approval: "agent_default", model: null, thinking: AUTO_EFFORT, profile, auto_compaction: null, extended_context: null },
    catalog,
    { model: false, thinking: false },
    true,
  );
}

/** A model switch retains the selected/default effort only if the destination allows it. */
export function chatSettingsForModel(settings: ThreadSettings, catalog: ModelCatalog | null, model: string | null): ThreadSettings {
  const effort = model === AUTO_MODEL ? AUTO_EFFORT
    : catalog
      ? chatEffort(catalog, model, settings.thinking)
      : canonicalEffort(settings.thinking ?? AUTO_EFFORT);
  return { ...settings, model, thinking: nativeEffort(effort),
    ...(model === AUTO_MODEL ? { prewalk: { ...settings.prewalk, enabled: false } } : {}) };
}
