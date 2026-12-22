/**
 * Automatic effort: `auto` as an effort value, a placeholder a resolver replaces before any adapter
 * runs a turn.
 */
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import { TrimmedNonEmptyString } from "./baseSchemas.ts";
import type { ProviderOptionChoice, SelectProviderOptionDescriptor } from "./model.ts";
import { ModelSelection } from "./modelSelection.ts";
import { ProviderInstanceId } from "./providerInstance.ts";

/** The effort value that asks the server to pick a level; adapters never receive it. */
export const AUTO_EFFORT_CHOICE_ID = "auto";

const AUTO_EFFORT_CHOICE: ProviderOptionChoice = {
  id: AUTO_EFFORT_CHOICE_ID,
  label: "Auto effort",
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

/** Read only while the `autoEffortEnabled` setting is on. */
export const AutoEffortPolicy = Schema.Struct({
  /** New threads start on Auto effort instead of the level saved with their model. */
  forNewThreads: Schema.Boolean.pipe(Schema.withDecodingDefault(Effect.succeed(false))),
  /** The highest level the judge may choose. */
  maxEffort: AutoEffortCap.pipe(Schema.withDecodingDefault(Effect.succeed("xhigh" as const))),
  /** Asked when the routing policy's judge cannot answer, or is slow to. */
  judgeFallback: Schema.optionalKey(ModelSelection),
});
export type AutoEffortPolicy = typeof AutoEffortPolicy.Type;

/**
 * "Auto" as a thread's model, which Noli no longer offers. An older client or a thread it left on
 * Auto can still name it; the server runs those on the default model.
 */
export const RETIRED_AUTO_MODEL_INSTANCE_ID = ProviderInstanceId.make("auto");

/**
 * Why `auto` became this level: the judge chose it (`capped` when it chose above the highest
 * automatic level), or nothing rated the turn and the thread's last level or the model's default
 * stood in; `kept` on the run says which.
 */
export const AutoEffortReason = Schema.Literals([
  "judged",
  "capped",
  /** Auto effort is off. */
  "disabled",
  /** Not a new task the user wrote, such as an automatic send or a delegated wake. */
  "not_a_new_task",
  /** No longer sent: Auto chose this turn's effort with its model. Kept so older runs still decode. */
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
  /** The thread's last automatic level stood in, not the model's default. */
  kept: Schema.optional(Schema.Literal(true)),
});
export type OrchestrationV2RunAutoEffort = typeof OrchestrationV2RunAutoEffort.Type;

/** Whether Auto effort chose the run's level, on that run or an earlier one; else a default stood in. */
export const autoChoseLevel = (autoEffort: OrchestrationV2RunAutoEffort): boolean =>
  autoEffort.kept === true ||
  autoEffort.reason === "judged" ||
  autoEffort.reason === "capped" ||
  autoEffort.reason === "auto_model_first_turn";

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
