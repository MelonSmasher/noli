import { IssueTrackerKind, threadIssueKeyOf, type IssueSummary } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import { composerIssueMatches } from "./composerIssueMatches";

const issue = (key: string, title: string, tracker = "github"): IssueSummary => ({
  tracker: IssueTrackerKind.make(tracker),
  host: "github.com",
  scope: "acme/app",
  key,
  displayKey: `#${key}`,
  title,
  url: `https://github.com/acme/app/issues/${key}`,
  author: null,
  state: { category: "open", name: "Open" },
  createdAt: "2026-12-01T00:00:00.000Z",
  updatedAt: "2026-12-01T00:00:00.000Z",
  closedAt: null,
  assignees: [],
  labels: [],
  commentCount: 0,
});

describe("composerIssueMatches", () => {
  it("puts the linked issue, then the exact key, ahead of the tracker's order", () => {
    const linked = issue("7", "Login loops");
    const rows = composerIssueMatches({
      entries: [issue("120", "Retry 12 times"), issue("12", "Checkout fails"), linked],
      exact: null,
      query: "12",
      searchedByTracker: () => true,
      linkedKeys: new Set([threadIssueKeyOf(linked)]),
      limit: 10,
    });
    expect(rows.map((row) => row.key)).toEqual(["7", "12", "120"]);
  });

  it("adds an exact read once and filters rows the tracker did not search", () => {
    const exact = issue("12", "Checkout fails");
    const rows = composerIssueMatches({
      entries: [
        issue("3", "Unrelated"),
        issue("12", "Checkout fails"),
        issue("40", "Fix 12px gap"),
      ],
      exact,
      query: "12",
      searchedByTracker: () => false,
      linkedKeys: new Set(),
      limit: 10,
    });
    expect(rows.map((row) => row.key)).toEqual(["12", "40"]);
  });
});
