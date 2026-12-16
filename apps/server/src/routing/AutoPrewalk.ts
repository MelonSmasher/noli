/**
 * Automatic prewalk (plan §6.6). The judge that rates a new task's effort also routes it, with
 * OMP's three routes; a `prewalk` route at 0.70 or more arms the turn as Plan first would, or
 * offers Plan first in `suggest`. A manual choice, Auto model and Antigravity are never armed.
 */
import {
  AUTO_EFFORT_CHOICE_ID,
  type AutoPrewalkMode,
  type ModelSelection,
  type OrchestrationV2Run,
  type OrchestrationV2RunPrewalk,
  PREWALK_PLANNER_DRIVERS,
  type PrewalkPolicy,
} from "@noli/contracts";
import { modelSelectionsEqual } from "@noli/shared/model";

/** OMP's auto-prewalk threshold; below it the turn runs as sent. */
export const AUTO_PREWALK_THRESHOLD = 0.7;

/**
 * `prewalk`: plan first, then implement on the cheaper model; `primary`: the thread's model does
 * it directly; `direct`: a question or a trivial edit that needs no plan.
 */
export const PREWALK_ROUTES = ["prewalk", "primary", "direct"] as const;
export type PrewalkRoute = (typeof PREWALK_ROUTES)[number];

/** A turn the judge may route, and the prewalk it gets if it is armed. */
export interface AutoPrewalkCandidate {
  readonly mode: Exclude<AutoPrewalkMode, "off">;
  readonly armed: OrchestrationV2RunPrewalk;
  /**
   * The plan runs on another model than the turn's, whose session is already open: the turn is
   * restarted as Plan first rather than armed in place.
   */
  readonly restart: boolean;
}

/** The judge routed the turn to plan first: `on` arms `armed`, `suggest` offers it. */
export interface AutoPrewalkOutcome extends AutoPrewalkCandidate {
  readonly probability: number;
}

/** The selection the turn was sent with: "any account" before routing, `auto` before rating. */
export const requestedSelection = (run: OrchestrationV2Run): ModelSelection => ({
  ...run.modelSelection,
  instanceId: run.accountRoute?.requestedInstanceId ?? run.modelSelection.instanceId,
  ...(run.modelSelection.options === undefined
    ? {}
    : {
        options: run.modelSelection.options.map((option) =>
          option.id === run.autoEffort?.optionId
            ? { id: option.id, value: AUTO_EFFORT_CHOICE_ID }
            : option,
        ),
      }),
});

/**
 * Whether the user chose this turn's model or effort: it differs from the last turn the user
 * sent. A thread's first turn keeps the composer's selection, so it is not a choice.
 */
export const choseSelectionForTurn = (
  runs: ReadonlyArray<OrchestrationV2Run>,
  run: OrchestrationV2Run,
): boolean => {
  const previous = runs
    .filter(
      (candidate) =>
        candidate.ordinal < run.ordinal &&
        candidate.status !== "rolled_back" &&
        candidate.status !== "queued" &&
        candidate.fallback === undefined &&
        candidate.prewalk?.phase !== "implement",
    )
    .toSorted((left, right) => right.ordinal - left.ordinal)[0];
  return (
    previous !== undefined &&
    !modelSelectionsEqual(requestedSelection(previous), requestedSelection(run))
  );
};

/** The turn's prewalk if the judge routes it there, or undefined when it may not be armed. */
export const autoPrewalkCandidate = (input: {
  readonly policy: PrewalkPolicy;
  readonly run: OrchestrationV2Run;
  readonly runs: ReadonlyArray<OrchestrationV2Run>;
  /** The driver of the turn's instance. */
  readonly driver: string | undefined;
  readonly newUserTask: boolean;
}): AutoPrewalkCandidate | undefined => {
  const { policy, run } = input;
  if (
    policy.auto === "off" ||
    !input.newUserTask ||
    run.prewalk !== undefined ||
    input.runs.some((candidate) => candidate.autoModel !== undefined) ||
    run.autoModel !== undefined ||
    // Antigravity has no plan mode: armed, it would implement while it "plans".
    input.driver === undefined ||
    !PREWALK_PLANNER_DRIVERS.includes(input.driver) ||
    choseSelectionForTurn(input.runs, run)
  ) {
    return undefined;
  }
  const own = requestedSelection(run);
  const from = policy.from ?? own;
  return {
    mode: policy.auto,
    armed: { phase: "plan", from, into: policy.into ?? own },
    restart: from.instanceId !== own.instanceId || from.model !== own.model,
  };
};

/** The route's effect: none below the threshold, for another route, or for an unreadable one. */
export const autoPrewalkOutcome = (
  candidate: AutoPrewalkCandidate,
  route: string,
  probability: number,
): AutoPrewalkOutcome | undefined =>
  route === "prewalk" &&
  Number.isFinite(probability) &&
  probability >= AUTO_PREWALK_THRESHOLD &&
  probability <= 1
    ? { ...candidate, probability }
    : undefined;
