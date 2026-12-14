import {
  AUTO_EFFORT_CHOICE_ID,
  type ModelSelection,
  type OrchestrationV2Run,
  type ProviderOptionDescriptor,
  type ProviderOptionSelection,
  type RunId,
} from "@noli/contracts";
import { getDescriptorStringValue, isReasoningSelect } from "@noli/client-runtime/model-traits";
import { getProviderOptionCurrentLabel, getProviderOptionDescriptors } from "@noli/shared/model";

import { EFFORT_RAINBOW_RANK, type EffortRank, effortRankForLevels } from "~/brand/effort";
import type { ProviderInstanceEntry } from "../../providerInstances";
import { getProviderModelCapabilities } from "../../providerModels";
import { resolveEffortGlyph } from "./EffortGlyph";

export type EffortRun = Pick<OrchestrationV2Run, "providerInstanceId" | "modelSelection"> &
  Partial<Pick<OrchestrationV2Run, "autoEffort">>;

export interface RunEffort {
  readonly descriptor: Extract<ProviderOptionDescriptor, { type: "select" }>;
  readonly current: string;
  readonly label: string;
  /** Auto chose this level for the run. */
  readonly auto: boolean;
}

/** The other reasons mean the model's default stood in, not a level Auto chose. */
const AUTO_CHOSE = new Set(["judged", "capped", "auto_model_first_turn"]);

/** Auto effort is sent as the level the judge chose; show that level, not "auto". */
function effectiveOptions(
  selection: ModelSelection,
  autoEffort: OrchestrationV2Run["autoEffort"],
): ReadonlyArray<ProviderOptionSelection> | undefined {
  const level = autoEffort?.level;
  if (autoEffort === undefined || level === undefined) return selection.options;
  const options = selection.options ?? [];
  const replaced = options.some((option) => option.id === autoEffort.optionId);
  return replaced
    ? options.map((option) =>
        option.id === autoEffort.optionId ? { id: option.id, value: level } : option,
      )
    : [...options, { id: autoEffort.optionId, value: level }];
}

/** The reasoning level a run used, read against its account's model. */
export function resolveRunEffort(run: EffortRun, entry: ProviderInstanceEntry): RunEffort | null {
  const selection = run.modelSelection;
  const options = effectiveOptions(selection, run.autoEffort);
  const descriptor =
    getProviderOptionDescriptors({
      caps: getProviderModelCapabilities(entry.models, selection.model, entry.driverKind),
      selections: options,
    }).find(isReasoningSelect) ?? null;
  if (descriptor === null) return null;
  // The picker turns a prompt-injected level such as Ultrathink into the default; the run sent it.
  const stated = options?.find((option) => option.id === descriptor.id)?.value;
  const injected =
    typeof stated === "string" && descriptor.promptInjectedValues?.includes(stated) ? stated : null;
  const current = injected ?? getDescriptorStringValue(descriptor);
  if (current === null) return null;
  return {
    // Auto is not a step on the scale; leaving it in would shift every level's fill.
    descriptor: {
      ...descriptor,
      options: descriptor.options.filter((option) => option.id !== AUTO_EFFORT_CHOICE_ID),
    },
    current,
    label:
      (injected === null
        ? getProviderOptionCurrentLabel(descriptor)
        : descriptor.options.find((option) => option.id === injected)?.label) ?? current,
    auto:
      run.autoEffort?.level !== undefined &&
      AUTO_CHOSE.has(run.autoEffort.reason) &&
      current !== AUTO_EFFORT_CHOICE_ID,
  };
}

/**
 * How full the brain draws for a level. Levels named above the scale (Max, Ultra, Ultracode,
 * Ultrathink) are its top; Default and unreadable levels leave the brain empty.
 */
export function runEffortRank(effort: RunEffort | null): EffortRank {
  if (effort === null) return 0;
  const glyph = resolveEffortGlyph(effort.descriptor, effort.current);
  if (glyph === null) return 0;
  if (glyph.special !== null) return effort.current === "default" ? 0 : EFFORT_RAINBOW_RANK;
  return effortRankForLevels(glyph.count, glyph.filled);
}

type RankedRun = EffortRun & Pick<OrchestrationV2Run, "id">;

const EMPTY_RANKS: ReadonlyMap<RunId, EffortRank> = new Map();

function effortSignature(runs: ReadonlyArray<RankedRun>): string {
  let signature = "";
  for (const run of runs) {
    signature += `${run.id}\u0000${run.providerInstanceId}\u0000${run.modelSelection.model}\u0000`;
    for (const option of run.modelSelection.options ?? []) {
      signature += `${option.id}=${String(option.value)};`;
    }
    signature += `\u0000${run.autoEffort?.optionId ?? ""}=${run.autoEffort?.level ?? ""}\u0001`;
  }
  return signature;
}

/**
 * Each run's brain rank. Runs are republished on every stream event, so the map keeps its identity
 * until a run's model, options or Auto's level change, and rows reading it stay put.
 */
export function createRunEffortRanksProjector() {
  let sourceRuns: ReadonlyArray<RankedRun> | null = null;
  let sourceEntries: ReadonlyArray<ProviderInstanceEntry> | null = null;
  let signature = "";
  let value = EMPTY_RANKS;
  return (
    runs: ReadonlyArray<RankedRun>,
    entries: ReadonlyArray<ProviderInstanceEntry>,
  ): ReadonlyMap<RunId, EffortRank> => {
    if (runs === sourceRuns && entries === sourceEntries) return value;
    const nextSignature = effortSignature(runs);
    if (entries !== sourceEntries || nextSignature !== signature) {
      const ranks = new Map<RunId, EffortRank>();
      for (const run of runs) {
        const entry = entries.find((candidate) => candidate.instanceId === run.providerInstanceId);
        const rank = entry ? runEffortRank(resolveRunEffort(run, entry)) : 0;
        if (rank > 0) ranks.set(run.id, rank);
      }
      value = ranks.size === 0 ? EMPTY_RANKS : ranks;
      signature = nextSignature;
    }
    sourceRuns = runs;
    sourceEntries = entries;
    return value;
  };
}
