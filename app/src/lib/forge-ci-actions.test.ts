import { expect, test } from "bun:test";
import { ciApprovalSubject, ciControls } from "./forge-ci-actions";
import type { ForgeCiJob, ForgeCiRun, ForgeFreshness } from "@melonsmasher/noli-contracts";

const fresh: ForgeFreshness = { state: "fresh", checked_ms: 1 };
function run(github = true): ForgeCiRun {
  return { handle: { origin: "https://forge.test", account: "actor", repository: github ? { provider: "github", repository_id: "71", node_id: "repo-node" } : { provider: "gitlab", project_id: "71" }, kind: "pipeline", resource: github ? { type: "github", id: "501", node_id: null, number: null } : { type: "gitlab", id: "501", number: null }, web_url: "https://forge.test/team/repo/actions/runs/501" }, name: "Build", sha: "1".repeat(40), git_ref: "topic", event: "push", status: "completed", conclusion: "failure", attempt: github ? 2 : null, latest_attempt: github ? 2 : null, suite_id: null, created_ms: 1, updated_ms: 2, referenced_workflows: [] };
}
function job(value: ForgeCiRun): ForgeCiJob {
  return { handle: { ...value.handle, kind: "job", resource: value.handle.repository.provider === "github" ? { type: "github", id: "802", node_id: null, number: null } : { type: "gitlab", id: "802", number: null } }, run: value.handle, name: "Deploy", stage: "deploy", status: "completed", conclusion: "failure", attempt: value.attempt, allow_failure: false, retried: false, failure_reason: null, steps: [] };
}
test("Historical attempts and cached observations never offer controls", () => {
  const value = run();
  expect(ciControls(value, undefined, { state: "stale", checked_ms: 1, reason: "offline" })).toEqual([]);
  expect(ciControls({ ...value, attempt: 1 }, undefined, fresh)).toEqual([]);
  expect(ciControls(value, { ...job(value), retried: true }, fresh)).toEqual([]);
});
test("GitHub run, failed-jobs and single-job retries remain distinct", () => {
  const value = run();
  expect(ciControls(value, undefined, fresh).map(control => control.action)).toEqual([{ action: "retry_run", run: value, failed_only: true }, { action: "retry_run", run: value, failed_only: false }]);
  const selected = job(value);
  expect(ciControls(value, selected, fresh).map(control => control.action)).toEqual([{ action: "retry_job", run: value, job: selected }]);
  expect(ciControls(value, { ...selected, status: "in_progress" }, fresh)).toEqual([]);
});
test("GitLab manual play is highest and never a retry or environment approval", () => {
  const value = run(false); const selected = { ...job(value), status: "manual" };
  const controls = ciControls(value, selected, fresh);
  expect(controls).toHaveLength(1);
  expect(controls[0]?.highest).toBe(true);
  expect(controls[0]?.action.action).toBe("play_job");
  expect(ciControls(value, { ...selected, status: "running" }, fresh)[0]?.destructive).toBe(true);
});
test("GitLab failed or canceled pipelines offer only failed-job retry", () => {
  for (const status of ["failed", "canceled"]) {
    const value = { ...run(false), status, conclusion: null };
    expect(ciControls(value, undefined, fresh).map(control => control.action)).toEqual([{ action: "retry_run", run: value, failed_only: true }]);
  }
  expect(ciControls({ ...run(false), status: "success", conclusion: null }, undefined, fresh)).toEqual([]);
});
test("Repository browsing keeps its human repository subject without inventing a thread", () => {
  const repository = { origin: "https://forge.test", id: { provider: "gitlab" as const, project_id: "71" } };
  expect(ciApprovalSubject({ type: "repository", repository, account: "actor" })).toEqual({ kind: "repository_human", repository });
  expect(ciApprovalSubject({ type: "thread", thread_id: "thread-184" })).toEqual({ kind: "thread", thread_id: "thread-184" });
});
