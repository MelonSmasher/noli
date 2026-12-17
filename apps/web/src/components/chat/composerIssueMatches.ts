import { threadIssueKeyOf, type IssueSummary } from "@noli/contracts";

/**
 * The `!` menu's rows: an exact read first, then the listing, deduplicated by issue. Rows from a
 * tracker that did not search for the text itself must match it here. The exact key leads, as `#`
 * does, then issues linked to the thread, then keys that start with the text, in listing order.
 */
export function composerIssueMatches(input: {
  readonly entries: ReadonlyArray<IssueSummary>;
  readonly exact: IssueSummary | null;
  readonly query: string;
  readonly searchedByTracker: (entry: IssueSummary) => boolean;
  readonly linkedKeys: ReadonlySet<string>;
  readonly limit: number;
}): IssueSummary[] {
  const needle = input.query.trim().toLowerCase().replace(/^#/, "");
  const keyOf = (entry: IssueSummary) => entry.displayKey.toLowerCase().replace(/^#/, "");
  const rank = (entry: IssueSummary) =>
    keyOf(entry) === needle
      ? 0
      : input.linkedKeys.has(threadIssueKeyOf(entry))
        ? 1
        : keyOf(entry).startsWith(needle)
          ? 2
          : 3;
  const seen = new Set<string>();
  const rows: IssueSummary[] = [];
  for (const entry of input.exact === null ? input.entries : [input.exact, ...input.entries]) {
    const key = threadIssueKeyOf(entry);
    if (seen.has(key)) continue;
    if (
      entry !== input.exact &&
      !input.searchedByTracker(entry) &&
      !keyOf(entry).startsWith(needle) &&
      !entry.title.toLowerCase().includes(needle)
    ) {
      continue;
    }
    seen.add(key);
    rows.push(entry);
  }
  return rows
    .map((entry, index) => ({ entry, index, rank: rank(entry) }))
    .sort((left, right) => left.rank - right.rank || left.index - right.index)
    .slice(0, input.limit)
    .map(({ entry }) => entry);
}
