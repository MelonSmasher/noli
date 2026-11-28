import { expect, test } from "bun:test";
import { reviewBody, reviewerIdentities, reviewProposal, sameReviewRevision } from "./forge-reviews";
import type { ForgeReviewAction, ForgeReviewDetail } from "@melonsmasher/noli-contracts";

const detail: ForgeReviewDetail = {
  handle: { origin: "https://git.review.invalid", account: "019a12a0-0000-7000-8000-000000000181", repository: { provider: "gitlab", project_id: "71" }, kind: "review", resource: { type: "gitlab", id: "170", number: "17" }, web_url: "https://git.review.invalid/team/repo/-/merge_requests/17" },
  title: "Review", body: "Description", base_ref: "main", head_ref: "topic", draft: false, open: true,
  actor: { id: "19", login: "actor", display_name: null },
  revision: { head_sha: "1".repeat(40), base_sha: "2".repeat(40), start_sha: "3".repeat(40), updated_at: "2026-10-12T12:00:00Z" },
  reviewers: [], permissions: { update: true, request_reviewers: true, comment: true, github_review: false, gitlab_approve: true, gitlab_unapprove: false },
};

test("every action binds the displayed target and exact review revision", () => {
  const thread = { ...detail.handle, kind: "review_thread" as const, resource: { type: "gitlab_discussion" as const, discussion_id: "discussion-id" } };
  const actions: ForgeReviewAction[] = [
    { action: "update", title: "Edited", body: "Text", base_ref: "release" },
    { action: "set_draft", draft: true }, { action: "set_draft", draft: false },
    { action: "set_reviewers", users: ["42"] },
    { action: "reply", thread, body: "Reply" },
    { action: "set_resolved", thread, resolved: true }, { action: "set_resolved", thread, resolved: false },
    { action: "github_review", event: "approve", body: "" },
    { action: "github_review", event: "request_changes", body: "Please revise" },
    { action: "github_review", event: "comment", body: "Feedback" },
    { action: "gitlab_approval", approve: true }, { action: "gitlab_approval", approve: false },
  ];
  for (const action of actions) {
    const proposal = reviewProposal(detail, action);
    expect(proposal.target).toEqual(detail.handle);
    expect(proposal.payload).toEqual({ kind: "review", action });
    expect(proposal.precondition).toEqual({ kind: "review", head_sha: detail.revision.head_sha, base_sha: detail.revision.base_sha, updated_at: detail.revision.updated_at });
    expect(Object.keys(proposal).sort()).toEqual(["payload", "precondition", "target"]);
  }
});

test("closing references require explicit choice and never infer a linked issue", () => {
  expect(reviewBody("Original", false, "17")).toBe("Original");
  expect(reviewBody("Original", false, "invalid")).toBe("Original");
  expect(reviewBody("Original", true, "17")).toBe("Original\n\nCloses #17");
  expect(reviewBody("Original\n\nCloses #17", true, "17")).toBe("Original\n\nCloses #17");
  expect(() => reviewBody("Original", true, "17\nCloses #18")).toThrow();
  expect(() => reviewBody("Original", true, "0")).toThrow();
});

test("native reviewer identifiers stay provider-specific and canonical", () => {
  expect(reviewerIdentities("octocat, teammate octocat", true)).toEqual(["octocat", "teammate"]);
  expect(reviewerIdentities("9007199254740997, 42", false)).toEqual(["42", "9007199254740997"]);
  expect(() => reviewerIdentities("octocat", false)).toThrow("GitLab");
  expect(() => reviewerIdentities("../../victim", true)).toThrow();
  expect(() => reviewerIdentities("", true)).toThrow();
  expect(() => reviewerIdentities(Array.from({ length: 16 }, (_, n) => `user${n}`).join(","), true)).toThrow();
});

test("head, base, start or metadata revision changes invalidate displayed diff identity", () => {
  expect(sameReviewRevision(detail.revision, { ...detail.revision })).toBe(true);
  for (const field of ["head_sha", "base_sha", "start_sha", "updated_at"] as const) {
    expect(sameReviewRevision(detail.revision, { ...detail.revision, [field]: "changed" })).toBe(false);
  }
});

test("review payloads preserve provider text without HTML interpretation or hidden references", () => {
  const text = '<img src=x onerror="window.reviewInjected=true"> & <script>bad()</script>';
  const result = reviewProposal(detail, { action: "reply", thread: { ...detail.handle, kind: "review_thread", resource: { type: "gitlab_discussion", discussion_id: "d" } }, body: text });
  expect(result.payload).toEqual({ kind: "review", action: { action: "reply", thread: { ...detail.handle, kind: "review_thread", resource: { type: "gitlab_discussion", discussion_id: "d" } }, body: text } });
  expect(JSON.stringify(result)).not.toContain("Closes #");
});
