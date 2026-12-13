/**
 * Automatic effort and automatic model selection. Both are placeholders a resolver replaces
 * before any adapter runs a turn: `auto` as an effort value, and the reserved "Auto" selection
 * as a thread's model before its first launch.
 */
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import { TrimmedNonEmptyString } from "./baseSchemas.ts";
import type { ProviderOptionChoice, SelectProviderOptionDescriptor } from "./model.ts";
import { ModelSelection } from "./modelSelection.ts";
import { ProviderDriverKind, ProviderInstanceId } from "./providerInstance.ts";

/** The effort value that asks the server to pick a level; adapters never receive it. */
export const AUTO_EFFORT_CHOICE_ID = "auto";

const AUTO_EFFORT_CHOICE: ProviderOptionChoice = {
  id: AUTO_EFFORT_CHOICE_ID,
  label: "Auto",
  description: "Picks a level for each new task",
};

/** Puts Auto first among a reasoning control's levels. */
export const withAutoEffortChoice = (
  descriptor: SelectProviderOptionDescriptor,
): SelectProviderOptionDescriptor => ({
  ...descriptor,
  options: [
    AUTO_EFFORT_CHOICE,
    ...descriptor.options.filter((option) => option.id !== AUTO_EFFORT_CHOICE_ID),
  ],
});

/** Effort levels across harnesses, lowest first; a harness offers some of them. */
export const EFFORT_SCALE = ["none", "minimal", "low", "medium", "high", "xhigh", "max"] as const;
export type EffortScaleLevel = (typeof EFFORT_SCALE)[number];

/** OpenAI's `persistent` is its level above xhigh, so it ranks as max; harnesses still receive `persistent`. */
export const effortRank = (level: string): number =>
  EFFORT_SCALE.indexOf((level === "persistent" ? "max" : level) as EffortScaleLevel);

export const AutoEffortCap = Schema.Literals(["low", "medium", "high", "xhigh", "max"]);
export type AutoEffortCap = typeof AutoEffortCap.Type;

export const AutoEffortPolicy = Schema.Struct({
  /**
   * By the turn's driver; a driver without an entry is off until the user turns it on. While off,
   * `auto` is the model's default level and no judge runs.
   */
  enabled: Schema.Record(ProviderDriverKind, Schema.Boolean).pipe(
    Schema.withDecodingDefault(Effect.succeed({})),
  ),
  /** The highest level the judge may choose. */
  maxEffort: AutoEffortCap.pipe(Schema.withDecodingDefault(Effect.succeed("xhigh" as const))),
});
export type AutoEffortPolicy = typeof AutoEffortPolicy.Type;

export const AutoModelPolicy = Schema.Struct({
  /** New threads start on Auto. Off by default; Auto needs shipped benchmark data to choose. */
  forNewThreads: Schema.Boolean.pipe(Schema.withDecodingDefault(Effect.succeed(false))),
});
export type AutoModelPolicy = typeof AutoModelPolicy.Type;

/** "Auto" as a thread's model: a reserved selection no adapter has. */
export const AUTO_MODEL_INSTANCE_ID = ProviderInstanceId.make("auto");
export const AUTO_MODEL_SELECTION: ModelSelection = {
  instanceId: AUTO_MODEL_INSTANCE_ID,
  model: "auto",
};

export const isAutoModelSelection = (selection: { readonly instanceId: string }): boolean =>
  selection.instanceId === AUTO_MODEL_INSTANCE_ID;

/**
 * Why `auto` became this level: the judge chose it (`capped` when it chose above the highest
 * automatic level), or the model's default stood in.
 */
export const AutoEffortReason = Schema.Literals([
  "judged",
  "capped",
  /** Auto effort is off for this harness. */
  "disabled",
  /** Not a new task the user wrote, such as an automatic send or a delegated wake. */
  "not_a_new_task",
  /** Auto model chose this turn's effort with its model. */
  "auto_model_first_turn",
  "low_confidence",
  "no_opinion",
]);
export type AutoEffortReason = typeof AutoEffortReason.Type;

/** Set on a run whose selection asked for `auto` effort: the level sent instead, and why. */
export const OrchestrationV2RunAutoEffort = Schema.Struct({
  /** The reasoning control whose `auto` was replaced. */
  optionId: TrimmedNonEmptyString,
  /** The level sent; absent when the model's default is unknown and the harness chose. */
  level: Schema.optional(TrimmedNonEmptyString),
  reason: AutoEffortReason,
  confidence: Schema.optional(Schema.Number),
});
export type OrchestrationV2RunAutoEffort = typeof OrchestrationV2RunAutoEffort.Type;

/** Why Auto used the default selection instead of choosing. */
export const AutoModelFallbackReason = Schema.Literals([
  /** No longer sent: every build bundles measurements. Kept so older timeline rows still decode. */
  "no_benchmark_data",
  /** No signed-in model with quota left has a measured level. */
  "no_candidates",
  /** The judge was late, failed or gave an unreadable answer. */
  "judge_no_opinion",
  /** The judge named no listed candidate or gave no reason. */
  "judge_invalid",
  /** The chosen model or level stopped being available while the judge ran. */
  "choice_unavailable",
  /** The thread had already run, so Auto does not choose again. */
  "already_started",
]);
export type AutoModelFallbackReason = typeof AutoModelFallbackReason.Type;

/** Set on a thread's first run when its selection was Auto. */
export const OrchestrationV2AutoModelChoice = Schema.Struct({
  /** The concrete selection Auto stored on the thread. */
  selection: ModelSelection,
  outcome: Schema.Literals(["selected", "default"]),
  /** The judge's own short explanation, when it chose. */
  reason: Schema.optional(Schema.String.check(Schema.isMaxLength(1024))),
  fallbackReason: Schema.optional(AutoModelFallbackReason),
});
export type OrchestrationV2AutoModelChoice = typeof OrchestrationV2AutoModelChoice.Type;

/**
 * The selection a run was asked for: its sent selection with the replaced effort back to `auto`.
 * Comparing picks this way keeps a level Auto chose from reading as a model switch.
 */
export const pickedRunModelSelection = (run: {
  readonly modelSelection: ModelSelection;
  readonly autoEffort?: OrchestrationV2RunAutoEffort | undefined;
}): ModelSelection => {
  const autoEffort = run.autoEffort;
  if (autoEffort === undefined) return run.modelSelection;
  return {
    ...run.modelSelection,
    options: [
      ...(run.modelSelection.options ?? []).filter((option) => option.id !== autoEffort.optionId),
      { id: autoEffort.optionId, value: AUTO_EFFORT_CHOICE_ID },
    ],
  };
};
