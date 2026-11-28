import { describe, expect, test } from "bun:test";
import { approvalSubject, canDraftIssue, editableIssueBody, issueActionTitle, issueDraftSnapshot, issueProposal, issueRepositoryTarget, sortedIssueValues } from "./forge-issue-writes";
import type { ForgeIssue, ForgeIssueMutation, ForgeResourceHandle, ForgeIssueWriteSnapshot } from "@melonsmasher/noli-contracts";

const target: ForgeResourceHandle = { origin: "https://git.example.test", account: "account-a", repository: { provider: "gitlab", project_id: "71" }, kind: "issue", resource: { type: "gitlab", id: "170", number: "17" }, web_url: "https://git.example.test/group/repo/-/issues/17" };
const current: ForgeIssueWriteSnapshot = { title: "Current", body: "Current body", labels: ["external", "keep"], assignees: ["19"], milestone: "8", updated_at: "2026-10-11T12:00:00Z", closed: false };

describe("exact issue authoring", () => {
  test("repository browsing never fabricates thread identity", () => {
    const repository = { origin: target.origin, id: target.repository };
    expect(approvalSubject({ type: "repository", repository, account: target.account })).toEqual({ kind: "repository_human", repository });
    expect(approvalSubject({ type: "thread", thread_id: "real-thread" })).toEqual({ kind: "thread", thread_id: "real-thread" });
  });
  test("label intent is a delta and keeps the observed labels as context", () => {
    const mutation = { action: "add_labels" as const, labels: sortedIssueValues(["ready", "ready", " triage "]) };
    expect(issueProposal(target, mutation, current)).toEqual({ target, payload: { kind: "issue", mutation }, precondition: { kind: "labels", values: ["external", "keep"] } });
    expect(mutation.labels).toEqual(["ready", "triage"]);
  });
  test("close and hierarchy never become offline drafts", () => {
    expect(canDraftIssue({ action: "state", closed: true })).toBe(false);
    expect(canDraftIssue({ action: "state", closed: false })).toBe(false);
    expect(canDraftIssue({ action: "add_sub_issue", child: target })).toBe(false);
    expect(canDraftIssue({ action: "comment", body: "Local only" })).toBe(true);
    expect(() => issueProposal(target, { action: "state", closed: true }, null)).toThrow();
  });
  test("edits bind the fresh exact upstream timestamp", () => {
    const proposal = issueProposal(target, { action: "edit", title: "New", body: "Exact body" }, current);
    expect(proposal.precondition).toEqual({ kind: "updated_at", value: current.updated_at });
    expect(proposal.payload).toEqual({ kind: "issue", mutation: { action: "edit", title: "New", body: "Exact body" } });
  });
  test("known repository handle retains native identity and custom port", () => {
    expect(() => issueRepositoryTarget({ forge: "gitlab", host: "git.example.test", path: "group/repo", remote: "origin", key: "git.example.test/group/repo", origin: target.origin, stable: target.repository, web_url: null }, target.account)).toThrow();
    const handle = issueRepositoryTarget({ forge: "gitlab", host: "git.example.test", path: "group/repo", remote: "origin", key: "git.example.test/group/repo", origin: "https://git.example.test:9443", stable: target.repository, web_url: "https://git.example.test:9443/group/repo" }, target.account);
    expect(handle.web_url).toBe("https://git.example.test:9443/group/repo");
    expect(handle.resource).toEqual({ type: "gitlab", id: "71", number: null });
  });
  test("offline baseline uses actual cached native metadata", () => {
    const issue: ForgeIssue = { handle: target, title: "Before", body: "Text", state: "opened", author: null, assignees: [{ id: "19", login: "actor", display_name: null }], labels: ["keep"], milestone: { id: "8", title: "Tasks", state: "open", due_date: null }, created_ms: 0, updated_ms: 1, confidential: false, issue_type: "issue" };
    expect(issueDraftSnapshot(issue)).toEqual({ title: "Before", body: "Text", labels: ["keep"], assignees: ["19"], milestone: "8", updated_at: "1970-01-01T00:00:00.001Z", closed: false });
  });
  test("hidden operation marker is stripped without stripping attempt provenance", () => {
    const body = `Progress\n<!-- noli-attempt:attempt:progress -->\n\n<!-- noli-op:019a12a0-0000-7000-8000-000000000175:${"a".repeat(64)} -->`;
    expect(editableIssueBody(body)).toBe("Progress\n<!-- noli-attempt:attempt:progress -->");
    expect(editableIssueBody("<script>untrusted</script>")).toBe("<script>untrusted</script>");
  });
});

test("native lifecycle operations retain their labels and never become offline drafts", () => {
  const mutations: ForgeIssueMutation[] = [
    { action: "delete_own_comment", comment: target, expected_body: "Exact", expected_updated_at: current.updated_at },
    { action: "lock", locked: true, reason: null, expected_locked: false },
    { action: "subscription", subscribed: true, expected_subscribed: false },
    { action: "close", reason: "duplicate" },
    { action: "github", mutation: { action: "issue_type", issue_type: "TYPE", expected_type: null } },
    { action: "lifecycle", operation: { action: "delete", confirmed: true } },
    { action: "gitlab", mutation: { action: "create", issue_type: "incident", title: "Outage", body: "Investigating", fields: {} } },
    { action: "upload_attachment", asset: { selection_id: "a".repeat(64), name: "image.png", size: 10, content_type: "image/png", sha256: "b".repeat(64) } },
    { action: "delete_own_attachment", attachment_id: "17", expected_sha256: "b".repeat(64), confirmed: true },
  ];
  for (const mutation of mutations) { expect(canDraftIssue(mutation)).toBe(false); expect(issueActionTitle(mutation).length).toBeGreaterThan(0); }
  const repository: ForgeResourceHandle = { ...target, kind: "repository", resource: { type: "gitlab", id: "71", number: null } };
  expect(issueProposal(repository, mutations[6]!, null).precondition).toEqual({ kind: "create" });
});
