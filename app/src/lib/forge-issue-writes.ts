import type { ForgeApprovalSubject, ForgeIssue, ForgeIssueMutation, ForgeIssueWriteSnapshot, ForgeMutationPrecondition, ForgeReadOwner, ForgeResourceHandle, ForgeWriteProposal, RepositoryIdentity } from "@melonsmasher/noli-contracts";
import { approvalOperationLabel } from "@melonsmasher/noli-presentation/forge";

export type IssueAction = "edit" | "comment" | "add_labels" | "remove_label" | "assignees" | "milestone" | "add_sub_issue" | "close" | "reopen";
export const sortedIssueValues = (values: string[]): string[] => [...new Set(values.map(value => value.trim()).filter(Boolean))].sort();
export function approvalSubject(owner: ForgeReadOwner): ForgeApprovalSubject {
  return owner.type === "thread" ? { kind: "thread", thread_id: owner.thread_id } : { kind: "repository_human", repository: owner.repository };
}
export function canDraftIssue(mutation: ForgeIssueMutation): boolean {
  switch (mutation.action) {
    case "create": case "edit": case "comment": case "edit_own_comment": case "add_labels": case "remove_label": case "assignees": case "milestone": return true;
    default: return false;
  }
}
export function issueDraftSnapshot(issue: ForgeIssue): ForgeIssueWriteSnapshot {
  return { title: issue.title, body: issue.body ?? "", labels: sortedIssueValues(issue.labels), assignees: sortedIssueValues(issue.assignees.map(user => issue.handle.repository.provider === "github" ? user.login : user.id)), milestone: issue.milestone?.id ?? null, updated_at: new Date(issue.updated_ms).toISOString(), closed: issue.state === "closed" };
}
/** Handles use known native repository IDs and destinations, not a parsed arbitrary URL. */
export function issueRepositoryTarget(identity: RepositoryIdentity, account: string): ForgeResourceHandle {
  if (!identity.origin || !identity.stable || !identity.web_url) throw new Error("Connect this repository in Forge settings before creating an issue.");
  const repository = identity.stable;
  return { origin: identity.origin, account, repository, kind: "repository", web_url: identity.web_url,
    resource: repository.provider === "github" ? { type: "github", id: repository.repository_id, node_id: repository.node_id, number: null } : { type: "gitlab", id: repository.project_id, number: null } };
}
export function issueProposal(target: ForgeResourceHandle, mutation: ForgeIssueMutation, current: ForgeIssueWriteSnapshot | null): ForgeWriteProposal {
  let precondition: ForgeMutationPrecondition;
  if (mutation.action === "create" || mutation.action === "gitlab" && mutation.mutation.action === "create") precondition = { kind: "create" };
  else {
    if (!current) throw new Error("Read the current issue before requesting approval.");
    if (mutation.action === "add_labels" || mutation.action === "remove_label") precondition = { kind: "labels", values: current.labels };
    else if (mutation.action === "assignees") precondition = { kind: "assignees", values: current.assignees };
    else precondition = { kind: "updated_at", value: current.updated_at };
  }
  return { target, payload: { kind: "issue", mutation }, precondition };
}
export function issueActionTitle(mutation: ForgeIssueMutation): string {
  switch (mutation.action) {
    case "create": return "New issue";
    case "edit": return "Edit issue";
    case "comment": return "Comment";
    case "edit_own_comment": return "Edit comment";
    case "add_labels": return "Add labels";
    case "remove_label": return "Remove label";
    case "assignees": return "Assignees";
    case "milestone": return "Milestone";
    case "add_sub_issue": return "Add child issue";
    case "state": return mutation.closed ? "Close issue" : "Reopen issue";
    default: return approvalOperationLabel({ kind: "issue", mutation });
  }
}
/** Existing hidden operation markers are not editable user content. New creates receive a fresh server marker. */
export function editableIssueBody(body: string): string {
  return body.replace(/\n\n<!-- noli-op:[0-9a-f-]{36}:[0-9a-f]{64} -->\s*$/, "");
}
