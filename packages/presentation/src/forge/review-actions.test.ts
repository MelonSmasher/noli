import { expect, test } from "bun:test";
import type { ForgeReviewAction } from "@melonsmasher/noli-contracts";
import { approvalOperationLabel, approvalPayloadFields } from "./forge-approval";
import { reviewExtraFields, reviewExtraLabel } from "./review-actions";

const position = { provider: "github", commit_id: "1".repeat(40), path: "src/<script>.rs", side: "right", line: 9, start_line: 7, start_side: "right" } as const;
const reference = { kind: "inline", id: "42", review_id: null, expected_body: "before <script>", expected_updated_at: "2026-10-17T00:00:00Z", expected_position: position } as const;

test("review approvals show exact comment ownership reference and pinned position", () => {
  const action: ForgeReviewAction = { action: "comment", change: { action: "edit", comment: reference, body: "after <img>" } };
  expect(approvalOperationLabel({ kind: "review", action })).toBe("Edit a comment on");
  const fields = approvalPayloadFields({ kind: "review", action }, { kind: "review", head_sha: position.commit_id, base_sha: "2".repeat(40), updated_at: "revision" });
  expect(fields).toContainEqual({ label: "Native comment ID", values: ["42"] });
  expect(fields).toContainEqual({ label: "Expected body", values: ["before <script>"] });
  expect(fields).toContainEqual({ label: "Commit", values: [position.commit_id] });
  expect(fields).toContainEqual({ label: "Path", values: [position.path] });
  expect(fields).toContainEqual({ label: "Body", values: ["after <img>"] });
});

test("lifecycle and draft outcomes name the real change without decision controls", () => {
  const actions: Extract<ForgeReviewAction, { action: "lifecycle" | "comment" }>[] = [
    { action: "lifecycle", change: { action: "set_state", closed: true } },
    { action: "lifecycle", change: { action: "set_state", closed: false } },
    { action: "lifecycle", change: { action: "delete" } },
    { action: "lifecycle", change: { action: "set_labels", labels: ["bug"] } },
    { action: "lifecycle", change: { action: "set_assignees", users: ["42"] } },
    { action: "lifecycle", change: { action: "set_milestone", milestone: null } },
    { action: "comment", change: { action: "create", body: "literal", position: null } },
    { action: "comment", change: { action: "delete", comment: reference } },
    { action: "comment", change: { action: "create_draft_review", body: "pending" } },
    { action: "comment", change: { action: "edit_draft_review", review: { ...reference, kind: "draft_review", expected_position: null }, body: "pending" } },
    { action: "comment", change: { action: "delete_draft_review", review: { ...reference, kind: "draft_review", expected_position: null } } },
    { action: "comment", change: { action: "publish_draft_review", review: { ...reference, kind: "draft_review", expected_position: null }, event: "comment", body: "publish" } },
    { action: "comment", change: { action: "create_draft_note", review: null, body: "pending", position: null } },
    { action: "comment", change: { action: "edit_draft_note", note: { ...reference, kind: "draft_note" }, body: "pending" } },
    { action: "comment", change: { action: "delete_draft_note", note: { ...reference, kind: "draft_note" } } },
    { action: "comment", change: { action: "publish_draft_note", note: { ...reference, kind: "draft_note" } } },
    { action: "comment", change: { action: "publish_drafts", notes: [{ ...reference, kind: "draft_note" }] } },
  ];
  for (const action of actions) {
    expect(reviewExtraLabel(action).length).toBeGreaterThan(0);
    expect(reviewExtraFields(action).length).toBeGreaterThan(0);
  }
  expect(reviewExtraLabel(actions[0]!)).toBe("Close");
  expect(reviewExtraLabel(actions[7]!)).toBe("Delete a comment on");
});

test("omitted native option fields preserve top-level and clear semantics", () => {
  const fields = reviewExtraFields({ action: "comment", change: { action: "create", body: "Top-level comment" } });
  expect(fields).toContainEqual({ label: "Position", values: ["Top-level"] });
  expect(reviewExtraFields({ action: "lifecycle", change: { action: "set_milestone" } })).toEqual([{ label: "Milestone", values: ["Clear"] }]);
  const singleLine = { ...position, start_line: undefined, start_side: undefined };
  expect(reviewExtraFields({ action: "comment", change: { action: "create", body: "Inline comment", position: singleLine } }).some(field => field.label === "Start line")).toBe(false);
});
