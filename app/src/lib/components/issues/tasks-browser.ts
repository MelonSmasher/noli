import type { ForgeIssue, ForgeIssueFilterOption, ForgeIssueMilestone, ForgeIssueQuery, ForgeMilestoneProgress } from "@melonsmasher/noli-contracts";

export type IssueState = "open" | "closed" | "all";
// Match qualifiers only outside quoted strings; labels and free text can contain is:open.
const qualifier = /(?:[^\s"']|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')+/g;
export function issueState(query: ForgeIssueQuery): IssueState {
  if (query.provider === "gitlab") return query.state === "opened" ? "open" : query.state === "closed" ? "closed" : "all";
  const tokens: string[] = query.qualifiers.match(qualifier) ?? [];
  return tokens.includes("is:closed") || tokens.includes("state:closed") ? "closed" : tokens.includes("is:open") || tokens.includes("state:open") ? "open" : "all";
}
export function withIssueState(query: ForgeIssueQuery, state: IssueState): ForgeIssueQuery {
  if (query.provider === "gitlab") return { ...query, state: state === "open" ? "opened" : state };
  const tokens = (query.qualifiers.match(qualifier) ?? []).filter(token => !/^(?:is|state):(open|closed)$/.test(token));
  if (state !== "all") tokens.push(`is:${state}`);
  return { ...query, qualifiers: tokens.join(" ") };
}
export function issueSort(query: ForgeIssueQuery): { field: string; direction: string } {
  if (query.provider === "gitlab") return { field: query.order_by, direction: query.sort };
  const token = (query.qualifiers.match(qualifier) ?? []).find(value => /^sort:(updated|created|comments)-(asc|desc)$/.test(value));
  const [, field = "updated", direction = "desc"] = token?.match(/^sort:(updated|created|comments)-(asc|desc)$/) ?? [];
  return { field, direction };
}
export function withIssueSort(query: ForgeIssueQuery, field: string, direction: string): ForgeIssueQuery {
  if (query.provider === "gitlab") return { ...query, order_by: field, sort: direction };
  const tokens = (query.qualifiers.match(qualifier) ?? []).filter(token => !token.startsWith("sort:"));
  tokens.push(`sort:${field}-${direction}`);
  return { ...query, qualifiers: tokens.join(" ") };
}
/** One milestone per issue: every issue, issues without a milestone, or one exact milestone title. */
export type MilestoneFilter = { kind: "all" } | { kind: "none" } | { kind: "title"; title: string };
function unquote(value: string): string {
  if (value.length > 1 && value.startsWith('"') && value.endsWith('"')) { try { return JSON.parse(value) as string; } catch { return value.slice(1, -1); } }
  return value.length > 1 && value.startsWith("'") && value.endsWith("'") ? value.slice(1, -1) : value;
}
export function issueMilestone(query: ForgeIssueQuery): MilestoneFilter {
  // GitLab's `milestone` parameter takes a title, or `None` for issues without one.
  if (query.provider === "gitlab") return !query.milestone ? { kind: "all" } : query.milestone === "None" ? { kind: "none" } : { kind: "title", title: query.milestone };
  const tokens: string[] = query.qualifiers.match(qualifier) ?? [];
  const title = tokens.findLast(token => token.startsWith("milestone:"));
  return title ? { kind: "title", title: unquote(title.slice("milestone:".length)) } : tokens.includes("no:milestone") ? { kind: "none" } : { kind: "all" };
}
/** An issue has at most one milestone, so a new choice replaces any earlier milestone filter. */
export function withIssueMilestone(query: ForgeIssueQuery, filter: MilestoneFilter): ForgeIssueQuery {
  if (query.provider === "gitlab") return { ...query, milestone: filter.kind === "all" ? null : filter.kind === "none" ? "None" : filter.title };
  const tokens = (query.qualifiers.match(qualifier) ?? []).filter(token => !token.startsWith("milestone:") && token !== "no:milestone");
  if (filter.kind === "none") tokens.push("no:milestone");
  else if (filter.kind === "title") tokens.push(`milestone:${JSON.stringify(filter.title)}`);
  return { ...query, qualifiers: tokens.join(" ") };
}
/**
 * GitHub search text accepts native qualifiers too. Before a state or milestone control replaces its constraint,
 * the same qualifiers leave the search text, so the effective query keeps exactly the control's value.
 */
export function withoutSearchConstraints(text: string, constraints: { state?: boolean; milestone?: boolean }): string {
  let query: ForgeIssueQuery = { provider: "github", qualifiers: text };
  if (constraints.state) query = withIssueState(query, "all");
  if (constraints.milestone) query = withIssueMilestone(query, { kind: "all" });
  const kept = query.provider === "github" ? query.qualifiers : text;
  // Untouched text keeps its own spacing.
  return kept === (text.match(qualifier) ?? []).join(" ") ? text : kept;
}
/** Select values never collide with a milestone literally titled "none". */
export function milestoneFilterValue(filter: MilestoneFilter): string { return filter.kind === "title" ? `title:${filter.title}` : filter.kind === "none" ? "none" : ""; }
export function milestoneFilterFrom(value: string): MilestoneFilter { return value.startsWith("title:") ? { kind: "title", title: value.slice("title:".length) } : value === "none" ? { kind: "none" } : { kind: "all" }; }
/** Loaded repository milestones first, then any seen on the current page, then the applied one. No extra reads. */
export function milestoneTitles(options: ForgeIssueFilterOption[], issues: ForgeIssue[], current: MilestoneFilter): string[] {
  const titles = new Set(options.map(option => option.name));
  for (const title of issues.flatMap(issue => issue.milestone ? [issue.milestone.title] : []).sort((a, b) => a.localeCompare(b))) titles.add(title);
  if (current.kind === "title") titles.add(current.title);
  return [...titles];
}
/** A milestone due date is a calendar day (`YYYY-MM-DD`): format it without shifting it through the local time zone. */
export function milestoneDueLabel(date: string, now = new Date()): string {
  const [year = 0, month = 1, day = 1] = date.split("-").map(Number);
  return new Date(Date.UTC(year, month - 1, day)).toLocaleDateString(undefined, { timeZone: "UTC", month: "short", day: "numeric", ...(year === now.getFullYear() ? {} : { year: "numeric" }) });
}
/** An open milestone whose due day has passed in the viewer's calendar. */
export function milestoneOverdue(milestone: ForgeIssueMilestone, now = new Date()): boolean {
  const today = `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, "0")}-${String(now.getDate()).padStart(2, "0")}`;
  return milestone.state === "open" && !!milestone.due_date && milestone.due_date < today;
}
/** "7/12 issues · 58%"; an empty milestone is 0%. */
export function milestoneProgress(progress: ForgeMilestoneProgress): { percent: number; label: string } {
  const percent = progress.total ? Math.round((progress.closed / progress.total) * 100) : 0;
  return { percent, label: `${progress.closed}/${progress.total} ${progress.total === 1 ? "issue" : "issues"} · ${percent}%` };
}
export function relativeUpdated(timestamp: number, now = Date.now()): string {
  const minutes = Math.max(0, Math.floor((now - timestamp) / 60_000));
  if (minutes < 1) return "now";
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h`;
  const days = Math.floor(hours / 24);
  if (days < 30) return `${days}d`;
  return new Date(timestamp).toLocaleDateString(undefined, { month: "short", day: "numeric" });
}
export function initials(login: string): string {
  const words = login.trim().split(/[\s._-]+/).filter(Boolean);
  return (words.length > 1 ? `${words[0]?.charAt(0) ?? ""}${words[words.length - 1]?.charAt(0) ?? ""}` : login.slice(0, 2)).toUpperCase();
}
