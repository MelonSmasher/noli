import { expect, test } from "bun:test";
import type { ForgeApprovalView, ForgeMutationEvidence, ForgeMutationIdentity, ForgeMutationRecord, ForgeResourceHandle, TimelineItem } from "@melonsmasher/noli-contracts";
import { forgeChange, forgeResultHandle, type ForgeProvider } from "./forge-change";
import { liveInputCount, oldestLiveInput, type InputBody } from "./forge-approval";
import { FORGE_STATUS, RowDerivationCache, activityCategory, conversationRows, isForgeChangeEntry, rowText } from "../timeline";

const account = "019a12a0-0000-7000-8000-000000000001";
const origins: Record<ForgeProvider, string> = { gitlab: "https://git.example.test", github: "https://github.com" };
const repositories = { gitlab: { provider: "gitlab", project_id: "172" }, github: { provider: "github", repository_id: "172", node_id: "R_172" } } as const;
type Payload = ForgeMutationIdentity["payload"];

function handle(provider: ForgeProvider, kind: ForgeResourceHandle["kind"], id: string, number: string | null = id): ForgeResourceHandle {
  const origin = origins[provider];
  const resource = kind === "release" ? (provider === "gitlab" ? { type: "gitlab_release", tag_name: id } as const : { type: "github", id: "9", number: null, node_id: null } as const)
    : kind === "tag" ? { type: `${provider}_tag`, name: id } as const
    : provider === "gitlab" ? { type: "gitlab", id: `9${id}`, number } as const : { type: "github", id: `9${id}`, number, node_id: null } as const;
  return { origin, account, repository: repositories[provider], kind, resource: resource as ForgeResourceHandle["resource"], web_url: `${origin}/group/repo/-/${kind}/${id}` };
}
function view(provider: ForgeProvider, payload: Payload, target: ForgeResourceHandle, state: Partial<ForgeMutationRecord> = {}, approval: Partial<ForgeApprovalView["approval"]> = {}): ForgeApprovalView {
  const repository = { origin: origins[provider], id: repositories[provider] };
  const subject = { kind: "thread", thread_id: "thread" } as const;
  const principal = { kind: "native", binding_id: "binding", native_session_id: "native", process_generation: 1 } as const;
  return {
    grant_class: null,
    operation: {
      identity: { operation_id: "operation", command_id: "command", subject, owner: principal, actor: { origin: origins[provider], account, user_id: "19", login: "MelonSmasher", authorization_generation: 1, binding_generation: 1 }, context: { repository, account, authorization_generation: 1, binding_generation: 1, origin_revision: 1, ca_policy: null }, target, payload, payload_digest: "payload", precondition: { kind: "create" } },
      state: "prepared", revision: 1, created_ms: 1, updated_ms: 1, evidence: null, detail: null, ...state,
    },
    approval: { binding: { operation_id: "operation", digest: "digest", owner: { server_id: "server", machine_id: "machine", subject, controller: null, principal }, prepared_revision: 1, tier: "operation", created_ms: 1, expires_ms: 9e15 }, state: "pending", receipt: null, consumed_ms: null, authorization: null, ...approval },
  };
}
function body(approval: ForgeApprovalView, state: InputBody["state"] = "live"): InputBody {
  return { kind: "input", request_id: `forge-approval:${approval.operation.identity.operation_id}`, title: "Approve forge change", prompt: { kind: "forge_approval", approval }, state, answer: null };
}
const consumed = (evidence: ForgeMutationEvidence | null = { kind: "labels", values: [] }) => ({ state: { state: "acknowledged" as const, evidence }, approval: { state: "consumed" as const } });
const confirmed = (provider: ForgeProvider, payload: Payload, target: ForgeResourceHandle, evidence?: ForgeMutationEvidence | null) => {
  const { state, approval } = consumed(evidence);
  return forgeChange(body(view(provider, payload, target, state, approval), "answered"))!;
};
/** A pending write's request: the imperative the dock asks about ("Merge MR !15"). */
const intended = (provider: ForgeProvider, payload: Payload, target: ForgeResourceHandle) => { const change = forgeChange(body(view(provider, payload, target)))!; return { ...change, text: change.request }; };

const run = (provider: ForgeProvider) => ({ handle: handle(provider, "pipeline", "880"), git_ref: "main", sha: "a".repeat(40), status: "failed", event: "push", attempt: 1, latest_attempt: 1 }) as never;
const job = (provider: ForgeProvider) => ({ handle: handle(provider, "job", "7176"), run: handle(provider, "pipeline", "880"), status: "failed", attempt: 1, name: "test" }) as never;
const release = { tag: "v1.2", target_sha: "b".repeat(40) };
const content = { name: "v1.2", body: "Notes", draft: false, prerelease: false };
const asset = { name: "noli.dmg", size: 1, sha256: "c".repeat(64), content_type: "application/octet-stream", selection_id: "s" };
const projectItemField = (value: { type: "text"; value: string } | null): Payload => ({
  kind: "projects",
  operation: {
    action: "item_field",
    project: { id: "PVT_1", number: "1", owner: { id: "U_1", login: "actor", kind: "user" }, settings: { title: "Roadmap", description: "", readme: "", public: false, closed: false, template: false }, updated_at: "t", can_update: true, repositories: [], teams: [] },
    expected: { id: "PVTI_1", project_id: "PVT_1", updated_at: "t", archived: false, content: { type: "draft", id: "DI_1", title: "Draft", body: "" }, fields: [], native_fields: [] },
    field: { type: "custom", field: { id: "PVTF_1", name: "Status", kind: { type: "text" } }, updated_at: "t" },
    value,
  },
});
const variableFlags = { protected: false, masked: false, hidden: false, raw: false, environment_scope: "*", description: null };

// [payload, target kind, intended text, confirmed text]; {ref} is the target's native reference.
type Case = [string, (provider: ForgeProvider) => Payload, ForgeResourceHandle["kind"], string, string];
const cases: Case[] = [
  ["issue edit", () => ({ kind: "issue", mutation: { action: "edit", title: "New" } }), "issue", "Edit {ref}", "Edited {ref}"],
  ["issue comment", () => ({ kind: "issue", mutation: { action: "comment", body: "Hi" } }), "issue", "Comment on {ref}", "Commented on {ref}"],
  ["edit own comment", p => ({ kind: "issue", mutation: { action: "edit_own_comment", body: "B", comment: handle(p, "comment", "5"), expected_body: "A", expected_updated_at: "t" } }), "issue", "Edit a comment on {ref}", "Edited a comment on {ref}"],
  ["delete own comment", p => ({ kind: "issue", mutation: { action: "delete_own_comment", comment: handle(p, "comment", "5"), expected_body: "A", expected_updated_at: "t" } }), "issue", "Delete a comment on {ref}", "Deleted a comment on {ref}"],
  ["lock", () => ({ kind: "issue", mutation: { action: "lock", locked: true, expected_locked: false, reason: null } }), "issue", "Lock discussion on {ref}", "Locked discussion on {ref}"],
  ["unlock", () => ({ kind: "issue", mutation: { action: "lock", locked: false, expected_locked: true, reason: null } }), "issue", "Unlock discussion on {ref}", "Unlocked discussion on {ref}"],
  ["subscribe", () => ({ kind: "issue", mutation: { action: "subscription", subscribed: true, expected_subscribed: false } }), "issue", "Subscribe to {ref}", "Subscribed to {ref}"],
  ["unsubscribe", () => ({ kind: "issue", mutation: { action: "subscription", subscribed: false, expected_subscribed: true } }), "issue", "Unsubscribe from {ref}", "Unsubscribed from {ref}"],
  ["close reason", () => ({ kind: "issue", mutation: { action: "close", reason: "not_planned" } }), "issue", "Close {ref} as not planned", "Closed {ref} as not planned"],
  ["issue type", () => ({ kind: "issue", mutation: { action: "github", mutation: { action: "issue_type", issue_type: "TYPE", expected_type: null } } }), "issue", "Change the issue type on {ref}", "Changed the issue type on {ref}"],
  ["issue parent", () => ({ kind: "issue", mutation: { action: "github", mutation: { action: "parent", parent: null, expected_parent: null } } }), "issue", "Change the parent of {ref}", "Changed the parent of {ref}"],
  ["sub-issue removal", p => ({ kind: "issue", mutation: { action: "github", mutation: { action: "sub_issue", child: handle(p, "issue", "18"), present: false, expected_present: true } } }), "issue", "Remove a sub-issue from {ref}", "Removed a sub-issue from {ref}"],
  ["dependency removal", p => ({ kind: "issue", mutation: { action: "github", mutation: { action: "dependency", issue: handle(p, "issue", "18"), direction: "blocked_by", present: false, expected_present: true } } }), "issue", "Remove a dependency from {ref}", "Removed a dependency from {ref}"],
  ["project membership", () => ({ kind: "issue", mutation: { action: "github", mutation: { action: "project", project_id: "PROJECT", present: true, expected_present: false } } }), "issue", "Add project membership to {ref}", "Added project membership to {ref}"],
  ["add one label", () => ({ kind: "issue", mutation: { action: "add_labels", labels: ["bug"] } }), "issue", "Add label ‘bug’ to {ref}", "Added label ‘bug’ to {ref}"],
  ["add labels", () => ({ kind: "issue", mutation: { action: "add_labels", labels: ["bug", "ui"] } }), "issue", "Add 2 labels to {ref}", "Added 2 labels to {ref}"],
  ["remove label", () => ({ kind: "issue", mutation: { action: "remove_label", label: "bug" } }), "issue", "Remove label ‘bug’ from {ref}", "Removed label ‘bug’ from {ref}"],
  ["assignees", () => ({ kind: "issue", mutation: { action: "assignees", users: ["a"] } }), "issue", "Set assignees on {ref}", "Set assignees on {ref}"],
  ["milestone", () => ({ kind: "issue", mutation: { action: "milestone", milestone: "4", number: "2", title: "Gateway" } }), "issue", "Set milestone ‘Gateway’ on {ref}", "Set milestone ‘Gateway’ on {ref}"],
  ["clear milestone", () => ({ kind: "issue", mutation: { action: "milestone", milestone: null } }), "issue", "Clear the milestone on {ref}", "Cleared the milestone on {ref}"],
  ["sub-issue", p => ({ kind: "issue", mutation: { action: "add_sub_issue", child: handle(p, "issue", "30") } }), "issue", "Add issue #30 as a sub-issue", "Added issue #30 as a sub-issue"],
  ["close", () => ({ kind: "issue", mutation: { action: "state", closed: true } }), "issue", "Close {ref}", "Closed {ref}"],
  ["reopen", () => ({ kind: "issue", mutation: { action: "state", closed: false } }), "issue", "Reopen {ref}", "Reopened {ref}"],
  ["review update", () => ({ kind: "review", action: { action: "update", title: "T" } }), "review", "Edit {ref}", "Edited {ref}"],
  ["draft", () => ({ kind: "review", action: { action: "set_draft", draft: true } }), "review", "Mark {ref} as draft", "Marked {ref} as draft"],
  ["ready", () => ({ kind: "review", action: { action: "set_draft", draft: false } }), "review", "Mark {ref} ready for review", "Marked {ref} ready for review"],
  ["reviewers", () => ({ kind: "review", action: { action: "set_reviewers", users: ["a"] } }), "review", "Request reviewers on {ref}", "Requested reviewers on {ref}"],
  ["reply", p => ({ kind: "review", action: { action: "reply", body: "B", thread: handle(p, "review_thread", "d1") } }), "review", "Reply on {ref}", "Replied on {ref}"],
  ["resolve", p => ({ kind: "review", action: { action: "set_resolved", resolved: true, thread: handle(p, "review_thread", "d1") } }), "review", "Resolve a thread on {ref}", "Resolved a thread on {ref}"],
  ["unresolve", p => ({ kind: "review", action: { action: "set_resolved", resolved: false, thread: handle(p, "review_thread", "d1") } }), "review", "Reopen a thread on {ref}", "Reopened a thread on {ref}"],
  ["github approve", () => ({ kind: "review", action: { action: "github_review", event: "approve", body: "" } }), "review", "Approve {ref}", "Approved {ref}"],
  ["github request changes", () => ({ kind: "review", action: { action: "github_review", event: "request_changes", body: "" } }), "review", "Request changes on {ref}", "Requested changes on {ref}"],
  ["github comment review", () => ({ kind: "review", action: { action: "github_review", event: "comment", body: "" } }), "review", "Review {ref}", "Reviewed {ref}"],
  ["gitlab approve", () => ({ kind: "review", action: { action: "gitlab_approval", approve: true } }), "review", "Approve {ref}", "Approved {ref}"],
  ["gitlab unapprove", () => ({ kind: "review", action: { action: "gitlab_approval", approve: false } }), "review", "Withdraw approval on {ref}", "Withdrew approval on {ref}"],
  ["trigger workflow", () => ({ kind: "ci", action: { action: "trigger_workflow", workflow_id: "ci.yml", git_ref: "main", sha: "a", declaration_sha: "a", inputs: {} } }), "repository", "Start workflow ‘ci.yml’ on main", "Started workflow ‘ci.yml’ on main"],
  ["trigger pipeline", () => ({ kind: "ci", action: { action: "trigger_pipeline", git_ref: "main", sha: "a", variables: {} } }), "repository", "Start pipeline on main", "Started pipeline on main"],
  ["private trigger pipeline", () => ({ kind: "ci", action: { action: "trigger_pipeline", git_ref: "main", sha: "a", variables: {}, trigger: {kind:"private_token",selection_id:"opaque-private-selection"} } }), "repository", "Start trigger-token pipeline on main", "Started trigger-token pipeline on main"],
  ["cancel run", p => ({ kind: "ci", action: { action: "cancel_run", run: run(p) } }), "pipeline", "Cancel {run}", "Cancelled {run}"],
  ["cancel job", p => ({ kind: "ci", action: { action: "cancel_job", run: run(p), job: job(p) } }), "job", "Cancel job 7176", "Cancelled job 7176"],
  ["retry run", p => ({ kind: "ci", action: { action: "retry_run", run: run(p), failed_only: false } }), "pipeline", "Retry {run}", "Retried {run}"],
  ["retry failed", p => ({ kind: "ci", action: { action: "retry_run", run: run(p), failed_only: true } }), "pipeline", "Retry failed jobs in {run}", "Retried failed jobs in {run}"],
  ["delete run", p => ({ kind: "ci", action: { action: "delete_run", run: run(p) } }), "pipeline", "Delete {run}", "Deleted {run}"],
  ["force cancel run", p => ({ kind: "ci", action: { action: "force_cancel_run", run: run(p) } }), "pipeline", "Force-cancel {run}", "Force-cancelled {run}"],
  ["force cancel job", p => ({ kind: "ci", action: { action: "force_cancel_job", run: run(p), job: job(p) } }), "job", "Force-cancel job 7176", "Force-cancelled job 7176"],
  ["debug retry", p => ({ kind: "ci", action: { action: "retry_run_debug", run: run(p), failed_only: false } }), "pipeline", "Retry with debug logging {run}", "Retried with debug logging {run}"],
  ["debug retry failed", p => ({ kind: "ci", action: { action: "retry_run_debug", run: run(p), failed_only: true } }), "pipeline", "Retry failed jobs with debug logging in {run}", "Retried failed jobs with debug logging in {run}"],
  ["debug retry job", p => ({ kind: "ci", action: { action: "retry_job_debug", run: run(p), job: job(p) } }), "job", "Retry with debug logging job 7176", "Retried with debug logging job 7176"],
  ["enable workflow", () => ({ kind: "ci", action: { action: "set_workflow_enabled", workflow: { id: "42", name: "CI", path: ".github/workflows/ci.yml", state: "disabled_manually" }, enabled: true } }), "repository", "Enable workflow ‘42’", "Enabled workflow ‘42’"],
  ["disable workflow", () => ({ kind: "ci", action: { action: "set_workflow_enabled", workflow: { id: "42", name: "CI", path: ".github/workflows/ci.yml", state: "active" }, enabled: false } }), "repository", "Disable workflow ‘42’", "Disabled workflow ‘42’"],
  ["retry job", p => ({ kind: "ci", action: { action: "retry_job", run: run(p), job: job(p) } }), "job", "Retry job 7176", "Retried job 7176"],
  ["play job", p => ({ kind: "ci", action: { action: "play_job", run: run(p), job: job(p) } }), "job", "Run job 7176", "Ran job 7176"],
  ["approve environment", p => ({ kind: "ci", action: { action: "approve_environment", run: run(p), environment_id: "1", deployment_id: null } }), "pipeline", "Approve a deployment in {run}", "Approved a deployment in {run}"],
  ["delete cache", p => ({ kind: "ci", action: { action: "delete_cache", cache: { repository: handle(p, "repository", "172"), id: "91", key: "build", git_ref: "refs/heads/main", version: "v1", created_at: "2026-01-01T00:00:00Z", size_in_bytes: 1024 } } }), "repository", "Delete CI cache 91 ‘build’ on refs/heads/main", "Deleted CI cache 91 ‘build’ on refs/heads/main"],
  ["release create", () => ({ kind: "release", operation: { action: "create", ...release, content } }), "repository", "Create release v1.2", "Created release v1.2"],
  ["release edit", () => ({ kind: "release", operation: { action: "edit", ...release, content, release_id: "1", expected_digest: "d" } }), "release", "Edit release v1.2", "Edited release v1.2"],
  ["release publish", () => ({ kind: "release", operation: { action: "publish", ...release, release_id: "1", expected_digest: "d", assets: [] } }), "release", "Publish release v1.2", "Published release v1.2"],
  ["upload asset", () => ({ kind: "release", operation: { action: "upload_asset", ...release, release_id: "1", asset } }), "release", "Upload ‘noli.dmg’ to release v1.2", "Uploaded ‘noli.dmg’ to release v1.2"],
  ["delete asset", () => ({ kind: "release", operation: { action: "delete_asset", ...release, release_id: "1", asset_id: "2", name: "noli.dmg", sha256: "c", confirmed: true } }), "release", "Delete ‘noli.dmg’ from release v1.2", "Deleted ‘noli.dmg’ from release v1.2"],
  ["delete release", () => ({ kind: "release", operation: { action: "delete_release", ...release, release_id: "1", expected_digest: "d", assets: [], confirmed: true } }), "release", "Delete release v1.2", "Deleted release v1.2"],
  ["server tag", () => ({ kind: "release", operation: { action: "server_unsigned_tag", name: "v1.2", target_sha: "b" } }), "repository", "Create tag v1.2", "Created tag v1.2"],
  ["delete tag", () => ({ kind: "release", operation: { action: "delete_tag", name: "v1.2", target_sha: "b", object_sha: "o", confirmed: true } }), "tag", "Delete tag v1.2", "Deleted tag v1.2"],
  ["release link", () => ({ kind: "release", operation: { action: "gitlab_release_link", ...release, name: "macOS", filename: "noli.dmg", package_name: "noli", package_version: "1.2", sha256: "c" } }), "release", "Link ‘macOS’ to release v1.2", "Linked ‘macOS’ to release v1.2"],
  ["package upload", () => ({ kind: "release", operation: { action: "gitlab_package_upload", ...release, asset, package_name: "noli", package_version: "1.2" } }), "repository", "Upload package ‘noli 1.2’", "Uploaded package ‘noli 1.2’"],
  ["arbitrary release link", () => ({ kind: "release", operation: { action: "gitlab_asset_link", ...release, name: "manual.pdf", url: "https://downloads.example.test/manual.pdf", link_type: "other" } }), "release", "Link ‘manual.pdf’ to release v1.2", "Linked ‘manual.pdf’ to release v1.2"],
  ["distribution upload", () => ({ kind: "distribution", operation: { action: "upload_package", kind: "generic", name: "noli", version: "1.2", file: asset } }), "repository", "Upload package ‘noli 1.2’", "Uploaded package ‘noli 1.2’"],
  ["distribution delete", () => ({ kind: "distribution", operation: { action: "delete_package", kind: "generic", package_id: "4", name: "noli", version: "1.2", expected_digest: "d", confirmed: true } }), "repository", "Delete package ‘noli 1.2’", "Deleted package ‘noli 1.2’"],
  ["distribution file delete", () => ({ kind: "distribution", operation: { action: "delete_package_file", file: { resource: "package", package_id: "4", file_id: "5", name: "noli", version: "1.2", filename: "noli.zip", sha256: "c" }, confirmed: true } }), "repository", "Delete package file ‘noli.zip’", "Deleted package file ‘noli.zip’"],
  ["container upload", () => ({ kind: "distribution", operation: { action: "upload_container", repository_id: "image", tag: "v1", manifest: asset, blobs: [] } }), "repository", "Upload container ‘image:v1’", "Uploaded container ‘image:v1’"],
  ["container delete", () => ({ kind: "distribution", operation: { action: "delete_container", repository_id: "image", expected_digest: "d", confirmed: true } }), "repository", "Delete container repository ‘image’", "Deleted container repository ‘image’"],
  ["container tag delete", () => ({ kind: "distribution", operation: { action: "delete_container_tag", repository_id: "image", tag: "v1", digest: "sha256:abc", confirmed: true } }), "repository", "Delete container image ‘image:v1’", "Deleted container image ‘image:v1’"],
  ["secure file create", () => ({ kind: "distribution", operation: { action: "create_secure_file", file: asset } }), "repository", "Create secure file ‘noli.dmg’", "Created secure file ‘noli.dmg’"],
  ["secure file delete", () => ({ kind: "distribution", operation: { action: "delete_secure_file", id: "9", name: "credentials.bin", sha256: "c", confirmed: true } }), "repository", "Delete secure file ‘credentials.bin’", "Deleted secure file ‘credentials.bin’"],
  ["private package fetch", () => ({ kind: "distribution", operation: { action: "fetch_package", manager: "npm", package: "@team/app", version: "1.2.3" } }), "repository", "Fetch package ‘@team/app 1.2.3’", "Fetched package ‘@team/app 1.2.3’"],
  ["artifact package fetch", () => ({ kind: "distribution", operation: { action: "fetch_artifact_package", manager: "npm", package: "@team/app", version: "1.2.3" } }), "repository", "Fetch Artifact Registry package ‘@team/app 1.2.3’", "Fetched Artifact Registry package ‘@team/app 1.2.3’"],
  ["local tag", () => ({ kind: "release", operation: { action: "local_tag", name: "v1.2", target_sha: "b", message: "m", signed: true } }), "repository", "Create local tag v1.2", "Created local tag v1.2"],
  ["push tag", () => ({ kind: "release", operation: { action: "push_tag", name: "v1.2", target_sha: "b", object_sha: "o", remote: "origin", remote_url: "u" } }), "repository", "Push tag v1.2", "Pushed tag v1.2"],
  ["project field", () => ({ kind: "board", mutation: { action: "project_field", project_id: "p", field: { id: "f", name: "Status", kind: { type: "text" } }, value: { type: "text", value: "Done" } } }), "issue", "Set ‘Status’ on {ref}", "Set ‘Status’ on {ref}"],
  ["board move", () => ({ kind: "board", mutation: { action: "move", board_id: "b", source: { id: "1", name: "Doing", scope: { type: "label", name: "doing" } }, target: { id: "2", name: "Done", scope: { type: "label", name: "done" } } } }), "issue", "Move {ref} to ‘Done’", "Moved {ref} to ‘Done’"],
  ["decompose", () => ({ kind: "decompose", batch: { items: [{ item_id: "a", title: "A", body: "" }, { item_id: "b", title: "B", body: "" }] } } as Payload), "issue", "Create 2 child issues under {ref}", "Created 2 child issues under {ref}"],
  ["create label", () => ({ kind: "metadata", mutation: { action: "create_label", scope: { scope: "repository" }, fields: { name: "Release", color: "abcdef", description: "", priority: null } } }), "repository", "Create label ‘Release’", "Created label ‘Release’"],
  ["create milestone", () => ({ kind: "metadata", mutation: { action: "create_milestone", scope: { scope: "repository" }, fields: { title: "Autumn", description: "", due_date: null, start_date: null, closed: false } } }), "repository", "Create milestone ‘Autumn’", "Created milestone ‘Autumn’"],
  ["create project", () => ({ kind: "projects", operation: { action: "create", owner: { id: "U_1", login: "actor", kind: "user" }, title: "Roadmap" } }), "repository", "Create project ‘Roadmap’", "Created project ‘Roadmap’"],
  ["create board", () => ({ kind: "projects", operation: { action: "board_create", settings: { name: "Sprint", scope: { labels: [], milestone_id: null, assignee_id: null, iteration_id: null, weight: null }, hide_backlog_list: false, hide_closed_list: false } } }), "repository", "Create board ‘Sprint’", "Created board ‘Sprint’"],
  ["set draft item field", () => projectItemField({ type: "text", value: "Done" }), "repository", "Update project item PVTI_1 field ‘Status’", "Updated project item PVTI_1 field ‘Status’"],
  ["clear draft item field", () => projectItemField(null), "repository", "Clear project item PVTI_1 field ‘Status’", "Cleared project item PVTI_1 field ‘Status’"],
  ["create variable", p => ({ kind: "variables", operation: { action: "create", target: { scope: { kind: p === "gitlab" ? "gitlab_project" : "github_repository" }, kind: "variable", key: "DEPLOY_REGION" }, flags: variableFlags, selection_id: "selected-value" } }), "repository", "Create variable DEPLOY_REGION", "Created variable DEPLOY_REGION"],
  ["update secret", p => ({ kind: "variables", operation: { action: "update", target: { scope: { kind: p === "gitlab" ? "gitlab_project" : "github_repository" }, kind: "secret", key: "DEPLOY_TOKEN" }, flags: variableFlags, selection_id: "selected-value" } }), "repository", "Update secret DEPLOY_TOKEN", "Updated secret DEPLOY_TOKEN"],
  ["delete variable", p => ({ kind: "variables", operation: { action: "delete", target: { scope: { kind: p === "gitlab" ? "gitlab_project" : "github_repository" }, kind: "variable", key: "DEPLOY_REGION" }, flags: variableFlags } }), "repository", "Delete variable DEPLOY_REGION", "Deleted variable DEPLOY_REGION"],
  ["comment", () => ({ kind: "comment", body: "Hi" }), "issue", "Comment on {ref}", "Commented on {ref}"],
  ["set labels", () => ({ kind: "set_labels", labels: ["a"] }), "issue", "Set labels on {ref}", "Set labels on {ref}"],
  ["set assignees", () => ({ kind: "set_assignees", users: ["a"] }), "issue", "Set assignees on {ref}", "Set assignees on {ref}"],
  ["set fields", () => ({ kind: "set_fields", title: "T" }), "review", "Edit {ref}", "Edited {ref}"],
  ["merge", () => ({ kind: "merge", action: { mode: "merge", method: "squash", head_sha: "a", target_ref: "main" } } as Payload), "review", "Merge {ref}", "Merged {ref}"],
  ["merge queue", () => ({ kind: "merge", action: { mode: "enqueue", method: "merge", head_sha: "a", target_ref: "main" } } as Payload), "review", "Queue {ref} to merge", "Queued {ref} to merge"],
  ["historical merge", () => ({ kind: "historical_merge", head_sha: "a" }), "review", "Merge {ref}", "Merged {ref}"],
];

test("every operation kind names its change on both forges, intended and confirmed", () => {
  for (const provider of ["gitlab", "github"] as const) {
    const refs: Record<string, string> = { issue: "issue #17", review: provider === "gitlab" ? "MR !17" : "PR #17", pipeline: provider === "gitlab" ? "pipeline #880" : "run 880", job: "job 7176", release: "release v1.2", tag: "tag v1.2", repository: "repository" };
    for (const [name, payload, kind, present, past] of cases) {
      const target = kind === "job" ? handle(provider, "job", "7176") : kind === "pipeline" ? handle(provider, "pipeline", "880") : handle(provider, kind, kind === "release" || kind === "tag" ? "v1.2" : "17");
      const fill = (text: string) => text.replace("{ref}", refs[kind]!).replace("{run}", refs.pipeline!);
      expect([name, provider, intended(provider, payload(provider), target).text]).toEqual([name, provider, fill(present)]);
      expect([name, provider, confirmed(provider, payload(provider), target).text]).toEqual([name, provider, fill(past)]);
    }
  }
});

test("creations name the forge's result when confirmed and their title otherwise", () => {
  for (const provider of ["gitlab", "github"] as const) {
    const repo = handle(provider, "repository", "172");
    const issue = handle(provider, "issue", "245");
    const review = handle(provider, "review", "284");
    const create = { kind: "issue", mutation: { action: "create", title: "Fix the dock", body: "" } } as const;
    expect(intended(provider, create, repo).text).toBe("Create issue ‘Fix the dock’");
    const created = confirmed(provider, create, repo, { kind: "issue", evidence: { kind: "text", result: issue, native_id: "9", author_id: "19", marker: "m" } });
    expect(created.text).toBe("Created issue #245");
    expect(created.parts).toEqual(["Created ", { text: "issue #245", href: issue.web_url, handle: issue, identifier: "#245" }]);
    expect(confirmed(provider, { kind: "create_issue", title: "Legacy", body: "" }, repo, { kind: "text", native_id: "9", author_id: "19", marker: "m", result: null }).text).toBe("Created issue ‘Legacy’");
    const open = { kind: "create_review", title: "Rows", body: "", base_ref: "staging", head_ref: "ui", head_repository: repositories[provider], draft: false } as const;
    expect(intended(provider, open, repo).text).toBe(`Open ${provider === "gitlab" ? "MR" : "PR"} ‘Rows’`);
    const opened = confirmed(provider, open, repo, { kind: "text", native_id: "9", author_id: "19", marker: "m", result: review });
    expect(opened.text).toBe(provider === "gitlab" ? "Opened MR !284" : "Opened PR #284");
    expect(opened.parts[1]).toMatchObject({ handle: review, identifier: provider === "gitlab" ? "!284" : "#284" });
    const releaseHandle = handle(provider, "release", "v1.2");
    const published = confirmed(provider, { kind: "release", operation: { action: "create", ...release, content } }, repo, { kind: "release_operation", native_id: "9", tag: "v1.2", target_sha: "b", result: releaseHandle });
    // A GitHub release's native id is not its tag; the chip still names the tag.
    expect(published.parts).toEqual(["Created ", { text: "release v1.2", href: releaseHandle.web_url, handle: releaseHandle, identifier: "v1.2" }]);
    expect(intended(provider, { kind: "release", operation: { action: "create", ...release, content } }, repo).parts).toEqual(["Creating ", "release v1.2"]);
  }
});

test("references link only canonical web URLs and escape provider text", () => {
  const issue = handle("gitlab", "issue", "17");
  expect(intended("gitlab", { kind: "comment", body: "" }, issue).parts).toEqual(["Commenting on ", { text: "issue #17", href: issue.web_url, handle: issue, identifier: "#17" }]);
  const unsafe = { ...issue, web_url: "javascript:alert(1)" };
  expect(intended("gitlab", { kind: "comment", body: "" }, unsafe).parts[1]).toEqual({ text: "issue #17", href: null, handle: unsafe, identifier: "#17" });
  expect(intended("gitlab", { kind: "issue", mutation: { action: "remove_label", label: "a\u202eb" } }, issue).text).toBe("Remove label ‘a\\u202eb’ from issue #17");
});

test("each outcome has a tense, a status kind and an honest description (#313, #315)", () => {
  const target = handle("gitlab", "issue", "17");
  const payload: Payload = { kind: "comment", body: "" };
  const outcome = (state: Partial<ForgeMutationRecord>, approval: Partial<ForgeApprovalView["approval"]>, input: InputBody["state"] = "answered") => {
    const change = forgeChange(body(view("gitlab", payload, target, state, approval), input))!;
    return [change.outcome, change.text, change.status, change.description];
  };
  expect(outcome({}, {}, "live")).toEqual(["awaiting", "Commenting on issue #17", "waiting", "Waiting for your approval to comment on issue #17"]);
  expect(outcome({}, {}, "expired")).toEqual(["expired", "Didn't comment on issue #17", "stopped", "Didn't comment on issue #17. Approval expired"]);
  expect(outcome({}, { state: "approved" })).toEqual(["approved", "Commenting on issue #17", "running", "Commenting on issue #17"]);
  expect(outcome({ state: "dispatched" }, { state: "consumed" })).toEqual(["sending", "Commenting on issue #17", "running", "Commenting on issue #17"]);
  expect(outcome({ state: "acknowledged", evidence: { kind: "labels", values: [] } }, { state: "consumed" })).toEqual(["confirmed", "Commented on issue #17", "done", "Commented on issue #17"]);
  expect(outcome({ state: "acknowledged" }, { state: "consumed" })).toEqual(["unknown", "May not have commented on issue #17", "unknown", "May not have commented on issue #17. The forge didn't confirm the outcome"]);
  expect(outcome({ state: "unknown" }, { state: "consumed" })).toEqual(["unknown", "May not have commented on issue #17", "unknown", "May not have commented on issue #17. The forge didn't confirm the outcome"]);
  expect(outcome({ state: "failed", detail: "422 Unprocessable" }, { state: "consumed" })).toEqual(["failed", "Couldn't comment on issue #17", "failed", "Couldn't comment on issue #17. 422 Unprocessable"]);
  expect(outcome({ state: "conflict" }, { state: "consumed" })).toEqual(["conflict", "Couldn't comment on issue #17", "failed", "Couldn't comment on issue #17. The target changed after approval"]);
  expect(outcome({}, { state: "denied" })).toEqual(["denied", "Didn't comment on issue #17", "stopped", "Didn't comment on issue #17. Denied"]);
  expect(outcome({}, { state: "cancelled" }, "cancelled")).toEqual(["cancelled", "Didn't comment on issue #17", "stopped", "Didn't comment on issue #17. Cancelled"]);
  expect(outcome({}, { state: "revoked" }, "cancelled")).toEqual(["revoked", "Didn't comment on issue #17", "stopped", "Didn't comment on issue #17. Approval withdrawn"]);
});

test("merge rows read as a sentence in every state, and the dock keeps the request", () => {
  const target = handle("gitlab", "review", "15");
  const merge: Payload = { kind: "merge", action: { mode: "merge" } } as never;
  const text = (state: Partial<ForgeMutationRecord>, approval: Partial<ForgeApprovalView["approval"]>, input: InputBody["state"] = "answered") => forgeChange(body(view("gitlab", merge, target, state, approval), input))!;
  expect(text({}, {}, "live").text).toBe("Merging MR !15");
  expect(text({}, {}, "live").request).toBe("Merge MR !15");
  expect(text({ state: "acknowledged", evidence: { kind: "merge" } as never }, { state: "consumed" }).text).toBe("Merged MR !15");
  expect(text({ state: "failed" }, { state: "consumed" }).text).toBe("Couldn't merge MR !15");
  expect(text({}, { state: "denied" }).text).toBe("Didn't merge MR !15");
  expect(text({ state: "unknown" }, { state: "consumed" }).text).toBe("May not have merged MR !15");
});

test("forge provider follows the target repository; Yolo and grants are automatic, ask mode is not", () => {
  const payload: Payload = { kind: "comment", body: "" };
  expect(intended("gitlab", payload, handle("gitlab", "issue", "1")).provider).toBe("gitlab");
  expect(intended("github", payload, handle("github", "issue", "1")).provider).toBe("github");
  const decided = (approval: Partial<ForgeApprovalView["approval"]>) => forgeChange(body(view("gitlab", payload, handle("gitlab", "issue", "1"), { state: "acknowledged", evidence: { kind: "labels", values: [] } }, { state: "consumed", ...approval }), "answered"))!;
  const receipt = (policy: "yolo" | null) => ({ answer: { operation_id: "operation", digest: "digest", decision: { decision: "approve" as const, destructive_confirmation: null } }, decided_ms: 1, policy, user: view("gitlab", payload, handle("gitlab", "issue", "1")).approval.binding.owner });
  expect(decided({ receipt: receipt("yolo"), authorization: { kind: "approval" } }).automatic).toBe(true);
  expect(decided({ authorization: { kind: "grant", grant_id: "g" } }).automatic).toBe(true);
  expect(decided({ receipt: receipt(null), authorization: { kind: "approval" } }).automatic).toBe(false);
  expect(intended("gitlab", payload, handle("gitlab", "issue", "1")).automatic).toBe(false);
});

test("result handles mirror the server's canonical result", () => {
  const target = handle("gitlab", "job", "7176");
  const record = (evidence: ForgeMutationEvidence, state: ForgeMutationRecord["state"] = "acknowledged") => view("gitlab", { kind: "comment", body: "" }, target, { state, evidence }).operation;
  const newJob = handle("gitlab", "job", "7177");
  expect(forgeResultHandle(record({ kind: "ci", evidence: { kind: "retried", run: handle("gitlab", "pipeline", "880"), new_job: newJob } }))).toEqual(newJob);
  expect(forgeResultHandle(record({ kind: "ci", evidence: { kind: "force_cancelled", run: handle("gitlab", "pipeline", "880"), job: newJob } }))).toEqual(newJob);
  expect(forgeResultHandle(record({ kind: "ci", evidence: { kind: "workflow_enabled", workflow: {id: "42", name: "CI", path: ".github/workflows/ci.yml", state: "active"}, enabled: false } }))).toEqual(target);
  expect(forgeResultHandle(record({ kind: "labels", values: [] }))).toEqual(target);
  expect(forgeResultHandle(record({ kind: "text", author_id: "a", marker: "m", native_id: "1" }))).toBeNull();
  expect(forgeResultHandle(record({ kind: "labels", values: [] }, "failed"))).toBeNull();
});

function timelineItem(id: string, item: TimelineItem["body"], created = 1): TimelineItem {
  return { id, binding_id: "binding", entry_id: `entry-${id}`, turn_id: "turn", on_path: true, created_ms: created, body: item };
}
function withOperation(approval: ForgeApprovalView, id: string): ForgeApprovalView {
  return { ...approval, operation: { ...approval.operation, identity: { ...approval.operation.identity, operation_id: id } }, approval: { ...approval.approval, binding: { ...approval.approval.binding, operation_id: id } } };
}

test("forge writes are chronological rows in their turn's activity; a prompt starts a new run", () => {
  const target = handle("gitlab", "issue", "219");
  const done = view("gitlab", { kind: "comment", body: "" }, target, { state: "acknowledged", evidence: { kind: "labels", values: [] } }, { state: "consumed" });
  const items = [
    timelineItem("prompt-1", { kind: "prompt", delivery: "prompt", state: "sent", text: "Triage" }),
    timelineItem("tools", { kind: "assistant", aborted: false, model: null, blocks: [{ type: "tool_call", call_id: "c1", name: "forge", arguments: {}, result: { text: "ok", is_error: false } }] }),
    ...[1, 2, 3].map(n => timelineItem(`forge-${n}`, body(withOperation(done, `op-${n}`), "answered"))),
    timelineItem("awaiting", body(withOperation(view("gitlab", { kind: "issue", mutation: { action: "state", closed: true } }, target), "op-4"))),
    timelineItem("prompt-2", { kind: "prompt", delivery: "prompt", state: "sent", text: "More" }),
    timelineItem("forge-5", body(withOperation(done, "op-5"), "answered")),
  ];
  const rows = conversationRows(items);
  expect(rows.map(row => row.kind)).toEqual(["message", "activity", "message", "activity"]);
  if (rows[1]?.kind !== "activity") throw new Error("Missing activity");
  const entries = rows[1].entries;
  expect(entries.map(activityCategory)).toEqual(["tools", "forge", "forge", "forge", "forge"]);
  expect(entries.slice(1).every(isForgeChangeEntry)).toBe(true);
  expect(entries.slice(1).map(entry => entry.kind === "item" ? entry.label : "")).toEqual(["Commented on issue #219", "Commented on issue #219", "Commented on issue #219", "Closing issue #219"]);
  // Find and copy read the work group's summary, and a lone change's sentence; the glyph, not a trailing word, carries the state.
  expect(rowText(rows[1])).toBe("Used 1 tool and proposed 4 forge changes");
  expect(rowText(rows[3]!)).toBe("Commented on issue #219");
});

test("durable forge rows are derived once and re-derived only when their item changes", () => {
  const target = handle("github", "issue", "1");
  const cache = new RowDerivationCache();
  const other = timelineItem("prompt", { kind: "prompt", delivery: "prompt", state: "sent", text: "Go" });
  const first = timelineItem("forge", body(view("github", { kind: "comment", body: "" }, target)));
  const before = conversationRows([other, first], [], [], undefined, cache);
  expect([cache.derived, cache.reused]).toEqual([2, 0]);
  expect(conversationRows([other, first], [], [], undefined, cache)[1]).toEqual(before[1]!);
  expect([cache.derived, cache.reused]).toEqual([2, 2]);
  // The server replaces the item when its outcome changes: only that item is derived again.
  const resolved = timelineItem("forge", body(view("github", { kind: "comment", body: "" }, target, { state: "acknowledged", evidence: { kind: "labels", values: [] } }, { state: "consumed" }), "answered"));
  const after = conversationRows([other, resolved], [], [], undefined, cache);
  expect([cache.derived, cache.reused]).toEqual([3, 3]);
  expect(after[1]?.kind === "activity" && after[1].entries[0]?.kind === "item" && after[1].entries[0].change?.outcome).toBe("confirmed");
});

test("the dock queues every live prompt, oldest first, and advances after an answer", () => {
  const target = handle("gitlab", "issue", "1");
  const subject = { kind: "thread", thread_id: "thread" } as const;
  const approval = (id: string, created: number) => ({ subject, created_ms: created, body: body(withOperation(view("gitlab", { kind: "comment", body: "" }, target), id)) });
  const question = timelineItem("question", { kind: "input", request_id: "q", title: "Which?", prompt: { kind: "confirm", message: "Sure?" }, state: "live", answer: null }, 30);
  const approvals = [approval("second", 20), approval("first", 10)];
  expect(liveInputCount([question], approvals, subject)).toBe(3);
  expect(oldestLiveInput([question], approvals, subject)?.request_id).toBe("forge-approval:first");
  const answered = [approvals[0]!, { ...approvals[1]!, body: { ...approvals[1]!.body, state: "answered" as const } }];
  expect(liveInputCount([question], answered, subject)).toBe(2);
  expect(oldestLiveInput([question], answered, subject)?.request_id).toBe("forge-approval:second");
  // Yolo and grants never create a live prompt: nothing is docked.
  expect(liveInputCount([], [{ ...approvals[0]!, body: { ...approvals[0]!.body, state: "answered" } }], subject)).toBe(0);
});

test("repository administration keeps asynchronous acceptance separate from completion", () => {
  for (const provider of ["github","gitlab"] as const) {
    const target=handle(provider,"repository","172",null);
    const evidence: ForgeMutationEvidence={kind:"repository_admin",evidence:{operation_id:"operation",payload_digest:"payload",actor_id:"19",observed_state:'{"accepted":true}',result:target}};
    const sync: Payload={kind:"repository_admin",operation:{action:"sync",branch:provider==="github"?"main":null}};
    const pending=intended(provider,sync,target);
    expect(pending.text).toBe("Request synchronization of repository");expect(pending.outcome).toBe("awaiting");
    const accepted=confirmed(provider,sync,target,evidence);
    expect(accepted.text).toBe("Requested synchronization of repository");expect(accepted.automatic).toBe(false);
    const deletion=confirmed(provider,{kind:"repository_admin",operation:{action:"delete"}},target,{...evidence,evidence:{...evidence.evidence,result:null}});
    expect(deletion.text).toBe("Requested deletion of repository");
    const operation=view(provider,sync,target,{state:"acknowledged",evidence}).operation;
    expect(forgeResultHandle(operation)).toEqual(target);
  }
});
test("incident creation and transfers name the native result instead of the old repository", () => {
  const target = handle("gitlab", "repository", "172");
  const result = handle("gitlab", "issue", "219");
  const payload: Payload = { kind: "issue", mutation: { action: "gitlab", mutation: { action: "create", issue_type: "incident", title: "Outage", body: "Investigating", fields: {} } } };
  const change = confirmed("gitlab", payload, target, { kind: "issue", evidence: { kind: "gitlab", evidence: { kind: "created", result, marker: "marker", author_id: "19" } } });
  expect(change.text).toContain("Created issue #219 (incident)");
  const transferred = view("gitlab", { kind: "issue", mutation: { action: "lifecycle", operation: { action: "transfer", repository: { provider: "gitlab", project_id: "999" }, confirmed: true } } }, result, { state: "acknowledged", evidence: { kind: "issue", evidence: { kind: "lifecycle", evidence: { kind: "transferred", result: { ...result, repository: { provider: "gitlab", project_id: "999" } } } } } });
  expect(forgeResultHandle(transferred.operation)?.repository).toEqual({ provider: "gitlab", project_id: "999" });
});

test("duplicate close reason is not mislabeled as not planned", () => {
  expect(intended("github", { kind: "issue", mutation: { action: "close", reason: "duplicate" } }, handle("github", "issue", "17")).text).toBe("Close issue #17 as duplicate");
});
