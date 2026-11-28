import type { ForgeReviewAction, ForgeReviewCommentRef, ForgeReviewCommentPosition } from "@melonsmasher/noli-contracts";
import type { ApprovalField } from "./forge-approval";

type Extra = Extract<ForgeReviewAction, { action: "lifecycle" | "comment" }>;
const row = (label: string, value: string | number | boolean | null | undefined): ApprovalField => ({ label, values: [value == null ? "Clear" : String(value)] });

/** The imperative phrase; forge-change.ts puts it in the change's tense. */
export function reviewExtraLabel(action: Extra): string {
  const change = action.change;
  switch (change.action) {
    case "set_state": return change.closed ? "Close" : "Reopen";
    case "delete": return action.action === "lifecycle" ? "Delete" : "Delete a comment on";
    case "set_locked": return change.locked ? "Lock discussion on" : "Unlock discussion on";
    case "update_branch": return "Update the source branch of";
    case "github_revert": case "gitlab_revert": return "Revert";
    case "set_subscription": return change.subscribed ? "Subscribe to" : "Unsubscribe from";
    case "set_todo": return change.pending ? "Add a to-do for" : "Complete a to-do for";
    case "set_labels": return "Set labels on";
    case "set_assignees": return "Set assignees on";
    case "set_milestone": return "Set milestone on";
    case "set_merge_options": return "Set merge options on";
    case "create": return "Comment on";
    case "edit": return "Edit a comment on";
    case "create_draft_review": return "Create a draft review on";
    case "edit_draft_review": return "Edit a draft review on";
    case "delete_draft_review": return "Delete a draft review on";
    case "publish_draft_review": return "Publish a draft review on";
    case "create_draft_note": return "Create a draft note on";
    case "edit_draft_note": return "Edit a draft note on";
    case "delete_draft_note": return "Delete a draft note on";
    case "publish_draft_note": return "Publish a draft note on";
    case "publish_drafts": return "Publish draft notes on";
  }
}

function positionFields(position: ForgeReviewCommentPosition | null | undefined): ApprovalField[] {
  if (position == null) return [row("Position", "Top-level")];
  if (position.provider === "github") return [row("Commit", position.commit_id), row("Path", position.path), row("Side", position.side), row("Line", position.line), ...(position.start_line == null ? [] : [row("Start line", position.start_line), row("Start side", position.start_side)])];
  return [row("Base SHA", position.base_sha), row("Start SHA", position.start_sha), row("Head SHA", position.head_sha), row("Old path", position.old_path), row("New path", position.new_path), row("Old line", position.old_line), row("New line", position.new_line)];
}
function referenceFields(reference: ForgeReviewCommentRef): ApprovalField[] {
  return [row("Comment kind", reference.kind), row("Native comment ID", reference.id), row("Pending review ID", reference.review_id), row("Expected body", reference.expected_body), row("Expected last update", reference.expected_updated_at), ...positionFields(reference.expected_position)];
}
export function reviewExtraFields(action: Extra): ApprovalField[] {
  const change = action.change;
  switch (change.action) {
    case "set_state": return [row("State", change.closed ? "Closed" : "Open")];
    case "delete": return action.action === "comment" && action.change.action === "delete" ? referenceFields(action.change.comment) : [row("Delete merge request", "Yes")];
    case "set_locked": return [row("Locked", change.locked), row("Lock reason", change.reason)];
    case "update_branch": return [row("Update source branch", "Pinned head")];
    case "github_revert": return [row("Title", change.title), row("Body", change.body), row("Draft", change.draft)];
    case "gitlab_revert": return [row("Target branch", change.branch), row("Expected target SHA", change.expected_target_sha)];
    case "set_subscription": return [row("Subscribed", change.subscribed)];
    case "set_todo": return [row("Pending to-do", change.pending), row("Native to-do ID", change.todo_id)];
    case "set_labels": return [{ label: "Labels", values: change.labels }];
    case "set_assignees": return [{ label: "Assignees", values: change.users }];
    case "set_milestone": return [row("Milestone", change.milestone)];
    case "set_merge_options": return Object.entries(change.options).map(([key, value]) => row(key.replaceAll("_", " "), typeof value === "object" && value !== null ? JSON.stringify(value) : value));
    case "create": return [row("Body", change.body), ...positionFields(change.position)];
    case "edit": return [...referenceFields(change.comment), row("Body", change.body)];
    case "create_draft_review": return [row("Body", change.body)];
    case "edit_draft_review": return [...referenceFields(change.review), row("Body", change.body)];
    case "delete_draft_review": return referenceFields(change.review);
    case "publish_draft_review": return [...referenceFields(change.review), row("Review decision", change.event), row("Body", change.body)];
    case "create_draft_note": return [...(change.review ? referenceFields(change.review) : []), row("Body", change.body), ...positionFields(change.position)];
    case "edit_draft_note": return [...referenceFields(change.note), row("Body", change.body)];
    case "delete_draft_note": case "publish_draft_note": return referenceFields(change.note);
    case "publish_drafts": return change.notes.flatMap((note, index) => [row("Draft index", index + 1), ...referenceFields(note)]);
  }
}
