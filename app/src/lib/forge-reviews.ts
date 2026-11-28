import type { ForgeMutationPayload, ForgeMutationPrecondition, ForgeReviewAction, ForgeReviewDetail, ForgeReviewRevision, ForgeResourceHandle } from "@melonsmasher/noli-contracts";

export function sameReviewRevision(a: ForgeReviewRevision, b: ForgeReviewRevision): boolean {
  return a.head_sha === b.head_sha && a.base_sha === b.base_sha && a.start_sha === b.start_sha && a.updated_at === b.updated_at;
}
export function reviewProposal(detail: ForgeReviewDetail, action: ForgeReviewAction): {
  target: ForgeResourceHandle; payload: ForgeMutationPayload; precondition: ForgeMutationPrecondition;
} {
  return {
    target: detail.handle,
    payload: { kind: "review", action },
    precondition: { kind: "review", head_sha: detail.revision.head_sha, base_sha: detail.revision.base_sha, updated_at: detail.revision.updated_at },
  };
}
/** Closing references are an explicit author choice, never inferred from a task association. */
export function reviewBody(body: string, closeIssue: boolean, issue: string): string {
  if (!closeIssue) return body;
  if (!/^[1-9][0-9]*$/.test(issue)) throw new Error("Enter the issue number to close when this review merges.");
  const reference = `Closes #${issue}`;
  return body.split(/\r?\n/).includes(reference) ? body : `${body.trimEnd()}${body.trim() ? "\n\n" : ""}${reference}`;
}
export function reviewerIdentities(input: string, github: boolean): string[] {
  const values = [...new Set(input.split(/[\s,]+/).filter(Boolean))].sort();
  if (!values.length || values.length > 15) throw new Error("Choose between 1 and 15 reviewers.");
  if (values.some(value => github ? !/^[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,38})$/.test(value) : !/^[1-9][0-9]*$/.test(value))) {
    throw new Error(github ? "Use GitHub reviewer logins." : "Use GitLab reviewer user IDs.");
  }
  return values;
}
