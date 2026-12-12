import type { PullRequestChangeBreakdown } from "@noli/contracts";
import { summarizeChangedFiles } from "@noli/shared/changedFileKind";
import type { ProviderFileStats } from "@noli/source-control-core/server/PullRequestProvider";

export function toChangeBreakdown(stats: ProviderFileStats): PullRequestChangeBreakdown {
  if (stats.truncated) return null;
  return summarizeChangedFiles(stats.files);
}
