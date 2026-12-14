import { cn } from "~/lib/utils";
import { DIFF_STAT_CELLS, diffStatSplit } from "~/brand/meter";
import { BrailleColumns } from "./BrailleMeter";

/**
 * Five braille cells beside a diff's +/- counts: the additions' share lit in the success ink, the
 * deletions' in the destructive ink. Decorative; the counts beside it carry the numbers.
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
          ? "var(--success)"
          : column < split.additions + split.deletions
            ? "var(--destructive)"
            : null,
      )}
      className={cn("self-center", className)}
    />
  );
}
