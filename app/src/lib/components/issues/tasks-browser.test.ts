import { expect, test } from "bun:test";
import { issueState, withIssueState, issueSort, withIssueSort, relativeUpdated, initials, issueMilestone, withIssueMilestone, withoutSearchConstraints, milestoneFilterValue, milestoneFilterFrom, milestoneTitles, milestoneDueLabel, milestoneOverdue, milestoneProgress } from "./tasks-browser";
import { defaultIssueQuery } from "$lib/forge-issues";
import type { ForgeIssueQuery } from "@melonsmasher/noli-contracts";

test("state switching preserves exact and quoted GitHub qualifiers", () => {
  const query = { provider: "github" as const, qualifiers: 'is:open label:"status is:open urgent" assignee:@me milestone:"First release" sort:updated-desc' };
  const closed = withIssueState(query, "closed");
  expect(closed).toEqual({ provider: "github", qualifiers: 'label:"status is:open urgent" assignee:@me milestone:"First release" sort:updated-desc is:closed' });
  expect(issueState(closed)).toBe("closed");
  expect(issueState(withIssueState(closed, "all"))).toBe("all");
  expect(issueState({ provider: "github", qualifiers: 'label:"is:closed"' })).toBe("all");
  expect(withIssueState({ provider: "github", qualifiers: "state:open label:bug" }, "closed")).toEqual({ provider: "github", qualifiers: "label:bug is:closed" });
});

test("GitLab state controls change state without touching search or other filters", () => {
  const query = { ...defaultIssueQuery("gitlab"), provider: "gitlab" as const, search: "login", labels: ["bug"], order_by: "updated_at", sort: "desc", state: "opened" };
  expect(withIssueState(query, "closed")).toEqual({ ...query, state: "closed" });
  expect(withIssueState(query, "open")).toEqual(query);
  expect(issueState(withIssueState(query, "all"))).toBe("all");
});

test("sort controls retain the rest of the provider query", () => {
  const query = { provider: "github" as const, qualifiers: 'label:"has sort:created-asc inside" is:open sort:updated-desc' };
  const sorted = withIssueSort(query, "created", "asc");
  expect(sorted).toEqual({ provider: "github", qualifiers: 'label:"has sort:created-asc inside" is:open sort:created-asc' });
  expect(issueSort(sorted)).toEqual({ field: "created", direction: "asc" });
  expect(issueSort(defaultIssueQuery("github"))).toEqual({ field: "updated", direction: "desc" });
});

test("milestone filter round-trips native GitHub qualifiers and GitLab parameters", () => {
  const github = { provider: "github" as const, qualifiers: `label:"milestone:not this" is:open milestone:'Old' sort:updated-desc` };
  expect(issueMilestone(github)).toEqual({ kind: "title", title: "Old" });
  const titled = withIssueMilestone(github, { kind: "title", title: 'Sprint "5"' });
  expect(titled.provider === "github" && titled.qualifiers).toBe(`label:"milestone:not this" is:open sort:updated-desc milestone:"Sprint \\"5\\""`);
  expect(issueMilestone(titled)).toEqual({ kind: "title", title: 'Sprint "5"' });
  const none = withIssueMilestone(titled, { kind: "none" });
  expect(none).toEqual({ provider: "github", qualifiers: `label:"milestone:not this" is:open sort:updated-desc no:milestone` });
  expect(issueMilestone(none)).toEqual({ kind: "none" });
  expect(withIssueMilestone(none, { kind: "all" })).toEqual({ provider: "github", qualifiers: `label:"milestone:not this" is:open sort:updated-desc` });
  expect(issueMilestone({ provider: "github", qualifiers: "-milestone:Old" })).toEqual({ kind: "all" });
  const gitlab: Extract<ForgeIssueQuery, { provider: "gitlab" }> = { provider: "gitlab", search: "", state: "opened", labels: ["bug"], milestone: null, assignee_id: null, author_id: null, confidential: null, order_by: "updated_at", sort: "desc" };
  expect(issueMilestone(gitlab)).toEqual({ kind: "all" });
  expect(withIssueMilestone(gitlab, { kind: "title", title: "None of these" })).toEqual({ ...gitlab, milestone: "None of these" });
  expect(withIssueMilestone(gitlab, { kind: "none" })).toEqual({ ...gitlab, milestone: "None" });
  expect(issueMilestone({ ...gitlab, milestone: "None" })).toEqual({ kind: "none" });
  expect(withIssueMilestone({ ...gitlab, milestone: "Sprint" }, { kind: "all" })).toEqual(gitlab);
  for (const filter of [{ kind: "all" }, { kind: "none" }, { kind: "title", title: "none" }, { kind: "title", title: "" }] as const) expect(milestoneFilterFrom(milestoneFilterValue(filter))).toEqual(filter);
});

test("milestone choices reuse loaded options and the current page without duplicates", () => {
  const issue = (title: string | null) => ({ milestone: title ? { id: title, title } : null }) as Parameters<typeof milestoneTitles>[1][number];
  const options = [{ id: "2", name: "Sprint 6", description: null }, { id: "1", name: "Sprint 5", description: null }];
  expect(milestoneTitles(options, [issue("Backlog"), issue(null), issue("Sprint 5"), issue("Alpha")], { kind: "title", title: "Applied" })).toEqual(["Sprint 6", "Sprint 5", "Alpha", "Backlog", "Applied"]);
  expect(milestoneTitles([], [], { kind: "none" })).toEqual([]);
});

test("row metadata is concise and handles future timestamps", () => {
  const now = Date.UTC(2026, 9, 14);
  expect(relativeUpdated(now + 1_000, now)).toBe("now");
  expect(relativeUpdated(now - 120_000, now)).toBe("2m");
  expect(relativeUpdated(now - 7_200_000, now)).toBe("2h");
  expect(relativeUpdated(now - 172_800_000, now)).toBe("2d");
  expect(initials("alex-smith")).toBe("AS");
  expect(initials("noli")).toBe("NO");
});

test("milestone due dates are calendar days, never shifted by the local time zone", () => {
  const now = new Date(Date.UTC(2026, 9, 16, 12));
  expect(milestoneDueLabel("2026-11-01", now)).toBe(new Date(Date.UTC(2026, 10, 1)).toLocaleDateString(undefined, { timeZone: "UTC", month: "short", day: "numeric" }));
  expect(milestoneDueLabel("2027-01-01", now)).toBe(new Date(Date.UTC(2027, 0, 1)).toLocaleDateString(undefined, { timeZone: "UTC", month: "short", day: "numeric", year: "numeric" }));
});

test("milestone overdue uses the viewer's calendar day and never marks closed or undated milestones", () => {
  const now = new Date(2026, 9, 16, 9);
  const milestone = (due_date: string | null, state: "open" | "closed" = "open") => ({ id: "1", title: "Sprint", state, due_date });
  expect(milestoneOverdue(milestone("2026-10-15"), now)).toBe(true);
  expect(milestoneOverdue(milestone("2026-10-16"), now)).toBe(false);
  expect(milestoneOverdue(milestone("2026-10-15", "closed"), now)).toBe(false);
  expect(milestoneOverdue(milestone(null), now)).toBe(false);
});

test("milestone progress shows closed out of total with a rounded percentage", () => {
  expect(milestoneProgress({ total: 12, closed: 7 })).toEqual({ percent: 58, label: "7/12 issues · 58%" });
  expect(milestoneProgress({ total: 1, closed: 1 })).toEqual({ percent: 100, label: "1/1 issue · 100%" });
  expect(milestoneProgress({ total: 0, closed: 0 })).toEqual({ percent: 0, label: "0/0 issues · 0%" });
});

test("search text sheds only the constraint a control replaces", () => {
  const text = 'is:closed  milestone:"Old" label:"is:open" login';
  expect(withoutSearchConstraints(text, { state: true, milestone: true })).toBe('label:"is:open" login');
  expect(withoutSearchConstraints(text, { milestone: true })).toBe('is:closed label:"is:open" login');
  expect(withoutSearchConstraints("no:milestone state:open x", { state: true })).toBe("no:milestone x");
  expect(withoutSearchConstraints("login   failure", { state: true, milestone: true })).toBe("login   failure");
});
