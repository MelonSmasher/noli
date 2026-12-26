import { modelMaker } from "@noli/shared/model";
import type { ProviderDriverKind } from "@noli/contracts";
import { resolveModelShortName } from "@noli/client-runtime/provider-clients";

export type ModelEsque = {
  slug: string;
  name: string;
  shortName?: string | undefined;
  subProvider?: string | undefined;
  aliases?: ReadonlyArray<string> | undefined;
  isDefault?: boolean | undefined;
  badge?: "new" | undefined;
  isLegacy?: boolean | undefined;
  isUnavailable?: boolean | undefined;
};

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** Drops a provider's name in front of a model's; `slug` tells a maker's own name from one. */
function stripLeadingQualifier(
  value: string,
  qualifier: string | null | undefined,
  slug: string,
): string {
  const trimmedQualifier = qualifier?.trim();
  if (!trimmedQualifier) {
    return value;
  }

  // "Mistral 5 Nano" under Mistral is the model's whole name, unlike "Mistral: 5 Nano".
  const separator = modelMaker(slug) === null ? "(?:\\s*[.:/-]\\s*|\\s+)" : "\\s*[:/]\\s*";
  const pattern = new RegExp(`^${escapeRegExp(trimmedQualifier)}${separator}`, "iu");
  return value.replace(pattern, "").trim() || value;
}

/**
 * The thread's model, for an icon of the provider instance it runs on. While a thread moves between
 * providers the two can differ for a moment, and one provider is never shown with another's model.
 */
export function modelOnInstance(
  selection: { readonly instanceId: string; readonly model: string },
  instanceId: string | null | undefined,
): string | undefined {
  return selection.instanceId === instanceId ? selection.model : undefined;
}

/** The model a subagent ran, or was given before it reported one. */
export function subagentModelId(
  agent:
    | {
        readonly executedModel?: string | null | undefined;
        readonly model: string | null;
        readonly modelSelection?: { readonly model: string } | null | undefined;
      }
    | null
    | undefined,
): string | undefined {
  return (agent?.executedModel ?? agent?.modelSelection?.model ?? agent?.model) || undefined;
}

export function getDisplayModelName(
  model: ModelEsque,
  options?: { preferShortName?: boolean },
): string {
  const name = options?.preferShortName && model.shortName ? model.shortName : model.name;
  return stripLeadingQualifier(name, model.subProvider, model.slug);
}

export function getTriggerDisplayModelName(
  model: ModelEsque,
  driverKind: ProviderDriverKind | null | undefined,
): string {
  const shortName = resolveModelShortName(model, driverKind);
  return getDisplayModelName({ ...model, shortName }, { preferShortName: true });
}
