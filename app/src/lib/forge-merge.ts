import type { ForgeMergeAction, ForgeMergePreview, ForgeResourceHandle, ForgeWriteProposal } from "@melonsmasher/noli-contracts";

export function sameMergeTarget(a: ForgeResourceHandle, b: ForgeResourceHandle): boolean {
  return a.origin === b.origin && a.account === b.account && a.kind === "review" && b.kind === "review"
    && JSON.stringify(a.repository) === JSON.stringify(b.repository) && JSON.stringify(a.resource) === JSON.stringify(b.resource);
}

export function mergeProposal(preview: ForgeMergePreview, target: ForgeResourceHandle, action: ForgeMergeAction): ForgeWriteProposal {
  if (preview.blockers.length || !preview.snapshot.requirements.complete || !sameMergeTarget(preview.target, target)
    || preview.actor.id !== preview.snapshot.actor_id || !preview.snapshot.protection_digest || !preview.snapshot.approval_digest || !preview.snapshot.ci_digest
    || preview.snapshot.revision.head_sha !== action.head_sha || preview.snapshot.revision.target_ref !== action.target_ref
    || JSON.stringify(preview.snapshot.action) !== JSON.stringify(action)) {
    throw new Error("The merge preview changed. Refresh before requesting approval.");
  }
  return { target, payload: { kind: "merge", action }, precondition: { kind: "exact_merge", snapshot: preview.snapshot } };
}
