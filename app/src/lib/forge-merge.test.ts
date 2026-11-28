import { describe, expect, test } from "bun:test";
import { mergeProposal } from "./forge-merge";
import type { ForgeMergeAction, ForgeMergePreview, ForgeResourceHandle } from "@melonsmasher/noli-contracts";

const target: ForgeResourceHandle = {
  origin: "https://github.example", account: "account-182", repository: { provider: "github", repository_id: "71", node_id: "repo-node" },
  kind: "review", resource: { type: "github", id: "170", node_id: "review-node", number: "17" }, web_url: "https://github.example/group/repo/pull/17",
};
const action: ForgeMergeAction = { head_sha: "1".repeat(40), target_ref: "main", method: "squash", mode: "merge" };
function preview(): ForgeMergePreview {
  return {
    target, actor: { id: "19", login: "acting-account", display_name: null }, blockers: [],
    snapshot: {
      action, revision: { head_sha: action.head_sha, target_ref: "main", target_sha: "2".repeat(40), head_ref: "feature", head_repository_id: "71" },
      protection_digest: "a".repeat(64), approval_digest: "b".repeat(64), required_approvals: 1,
      requirements: { complete: true, checks: [], pipeline_required: false }, checks: [], ci_digest: "c".repeat(64), synthetic: null, actor_id: "19",
    },
  };
}

describe("explicit merge approval proposal", () => {
  test("captures exact preview, never a dispatch or grant", () => {
    expect(mergeProposal(preview(), target, action)).toEqual({ target, payload: { kind: "merge", action }, precondition: { kind: "exact_merge", snapshot: preview().snapshot } });
  });
  test("stale head, target, method and enqueue cannot reuse a preview", () => {
    for (const altered of [
      { ...action, head_sha: "3".repeat(40) }, { ...action, target_ref: "production" },
      { ...action, method: "merge" as const }, { ...action, mode: "enqueue" as const },
    ]) expect(() => mergeProposal(preview(), target, altered)).toThrow("Refresh");
  });
  test("blocks protection failure and actor or repository substitution", () => {
    expect(() => mergeProposal({ ...preview(), blockers: ["Unknown required checks"] }, target, action)).toThrow();
    expect(() => mergeProposal(preview(), { ...target, account: "other-account" }, action)).toThrow();
    expect(() => mergeProposal(preview(), { ...target, repository: { provider: "github", repository_id: "72", node_id: "other-repository" } }, action)).toThrow();
  });
  test("unknown rules and mismatched acting identity never prepare even without a blocker string", () => {
    const unknown = preview(); unknown.snapshot.requirements.complete = false;
    expect(() => mergeProposal(unknown, target, action)).toThrow();
    const changedActor = preview(); changedActor.snapshot.actor_id = "20";
    expect(() => mergeProposal(changedActor, target, action)).toThrow();
    const unknownProtection = preview(); unknownProtection.snapshot.protection_digest = "";
    expect(() => mergeProposal(unknownProtection, target, action)).toThrow();
  });
});
