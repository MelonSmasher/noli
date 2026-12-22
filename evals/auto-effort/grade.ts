import { effortRank } from "@noli/contracts";

import { AUTO_EFFORT_MIN_CONFIDENCE, capLevel } from "../../apps/server/src/routing/AutoEffort.ts";

/** What a Claude model offers. */
export const LEVELS = ["low", "medium", "high", "xhigh", "max"];

export interface EffortRating {
  readonly effort: string;
  readonly confidence: number;
}

/** `unsure` is a rating the turn ignores, with no earlier level to keep. */
export type EffortGrade = "right" | "too-low" | "too-high" | "unsure" | "failed";

/** Grades the level the turn would run at: the rating, or the thread's last level when unsure. */
export const gradeRating = (
  accept: ReadonlyArray<string>,
  rating: EffortRating | undefined,
  previousLevel?: string,
): EffortGrade => {
  if (rating === undefined || effortRank(rating.effort) < 0) return "failed";
  const level =
    rating.confidence < AUTO_EFFORT_MIN_CONFIDENCE
      ? previousLevel
      : // The default "Highest automatic effort".
        capLevel(LEVELS, rating.effort, "xhigh");
  if (level === undefined) return "unsure";
  if (accept.includes(level)) return "right";
  return effortRank(level) < Math.min(...accept.map(effortRank)) ? "too-low" : "too-high";
};

/** A case fails when half or more of its samples are not right. */
export const caseFails = (grades: ReadonlyArray<EffortGrade>): boolean =>
  grades.filter((grade) => grade !== "right").length * 2 >= grades.length;

/** Nearest-rank percentile of `values`; undefined when there are none. */
export const percentile = (values: ReadonlyArray<number>, share: number): number | undefined =>
  values.toSorted((left, right) => left - right)[Math.max(0, Math.ceil(values.length * share) - 1)];
