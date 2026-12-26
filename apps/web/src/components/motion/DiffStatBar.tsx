import { cn } from "~/lib/utils";
import { ICON_DOT_RADIUS } from "@noli/shared/brand/braille";
import { DIFF_STAT_CELLS, diffStatSplit } from "@noli/shared/brand/meter";
import { BrailleColumns } from "./BrailleMeter";

/**
 * Five braille cells beside a diff's +/- counts: the additions' share lit in the diff addition ink, the
 * deletions' in the deletion ink (both follow the diff colour scheme). Decorative; the counts beside it carry the numbers.
 */
export function DiffStatBar({
  additions,
  deletions,
  className,
}: {
  additions: number;
  deletions: number;
  className?: string;
}) {
  const split = diffStatSplit(additions, deletions);
  return (
    <BrailleColumns
      data-diff-stat-bar=""
      fills={Array.from({ length: DIFF_STAT_CELLS * 2 }, (_, column) =>
        column < split.additions
          ? "var(--diff-addition)"
          : column < split.additions + split.deletions
            ? "var(--diff-deletion)"
            : null,
      )}
      dotRadius={ICON_DOT_RADIUS}
      className={cn("self-center", className)}
    />
  );
}
