import type { ForgeApprovalAnswer, ForgeApprovalBinding, ForgeApprovalInput, ForgeApprovalRecord, ForgeApprovalsResponse, ForgeApprovalSubject, ForgeApprovalTier, ForgeApprovalView, ForgeBoardListScope, ForgeBoardMutation, ForgeCiAction, ForgeIssueMutation, ForgeMergeSnapshot, ForgeMutationIdentity, ForgeMutationPrecondition, ForgeProjectField, ForgeProjectValue, ForgeReleaseAssetDigest, ForgeReleaseWrite, ForgeResourceHandle, ForgeReviewAction, ForgeSelectedReleaseAsset, ForgeWriteGrantRecord, InputAnswer, StableRepositoryId, TimelineBody, TimelineItem } from "@melonsmasher/noli-contracts";
import type { ForgeGitlabIssueFields, ForgeWorkItemMutation, ForgeWorkItemWidgetInput } from "@melonsmasher/noli-contracts";
import { resourceIdentifier, resourceLabel } from "./resource-labels";
import { reviewExtraFields, reviewExtraLabel } from "./review-actions";

export type InputBody = Extract<TimelineBody, { kind: "input" }>;
export interface ApprovalField { label: string; values: string[]; before?: string[] }

/** UI routing only. Server-side subject and caller checks remain authoritative. */
export interface ApprovalContext { machineId: string; subject: ForgeApprovalSubject; available: boolean }
export interface InputRoute extends ApprovalContext { answer: (requestId: string, answer: InputAnswer) => Promise<boolean> }
export function approvalSubjectKey(subject: ForgeApprovalSubject): string {
  if (subject.kind === "thread") return JSON.stringify([subject.kind, subject.thread_id]);
  const { origin, id } = subject.repository;
  return JSON.stringify([subject.kind, origin, id.provider, id.provider === "github" ? id.repository_id : id.project_id, id.provider === "github" ? id.node_id : null]);
}

/** Every live input of a subject. The canonical approval projection supersedes timeline copies. */
function* liveInputs(items: readonly Pick<TimelineItem, "body" | "created_ms">[], approvals: readonly ForgeApprovalInput[] | undefined, subject: ForgeApprovalSubject): Generator<{ body: InputBody; created: number }> {
  for (const item of items) {
    if (item.body.kind !== "input" || item.body.state !== "live" || (approvals && item.body.prompt.kind === "forge_approval")) continue;
    yield { body: item.body, created: item.created_ms };
  }
  const key = approvalSubjectKey(subject);
  for (const input of approvals ?? []) {
    if (approvalSubjectKey(input.subject) !== key || input.body.kind !== "input" || input.body.state !== "live") continue;
    yield { body: input.body, created: input.created_ms };
  }
}

/** The oldest live input: the one the message dock prompts for. */
export function oldestLiveInput(items: readonly Pick<TimelineItem, "body" | "created_ms">[], approvals: readonly ForgeApprovalInput[] | undefined, subject: ForgeApprovalSubject): InputBody | null {
  let body: InputBody | null = null;
  let created = Infinity;
  for (const input of liveInputs(items, approvals, subject)) if (input.created < created) ({ body, created } = input);
  return body;
}

/** How many live inputs are queued in the message dock, including the one it shows. */
export function liveInputCount(items: readonly Pick<TimelineItem, "body" | "created_ms">[], approvals: readonly ForgeApprovalInput[] | undefined, subject: ForgeApprovalSubject): number {
  let count = 0;
  for (const _ of liveInputs(items, approvals, subject)) count++;
  return count;
}

/** A specific queued prompt, so the dock can show it ahead of older ones when the user asks. */
export function liveInputFor(items: readonly Pick<TimelineItem, "body" | "created_ms">[], approvals: readonly ForgeApprovalInput[] | undefined, subject: ForgeApprovalSubject, requestId: string): InputBody | null {
  for (const input of liveInputs(items, approvals, subject)) if (input.body.request_id === requestId) return input.body;
  return null;
}

/** Reveal control characters without interpreting provider text as markup or instructions. */
export function approvalText(value: string): string {
  return value.replace(/[\u0000-\u0008\u000b-\u001f\u007f-\u009f\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g, character => `\\u${character.charCodeAt(0).toString(16).padStart(4, "0")}`);
}

export function grantStatus(record: ForgeWriteGrantRecord, now: number): string {
  if (record.revoked) return "Revoked";
  if (record.grant.expires_ms <= now) return "Expired";
  if (record.consumed >= record.grant.max_operations) return "Exhausted";
  return "Active";
}

export const approvalTierLabel: Record<ForgeApprovalTier, string> = {
  low_impact: "Low impact", operation: "Per-operation approval", highest: "Highest risk", destructive: "Destructive",
};

export function repositoryIdentifier(repository: StableRepositoryId): string {
  return repository.provider === "github" ? `GitHub repository ${repository.repository_id}` : `GitLab project ${repository.project_id}`;
}

export function approvalOperationLabel(payload: ForgeMutationIdentity["payload"]): string {
  switch (payload.kind) {
    case "comment": return "Post comment";
    case "create_issue": return "Create issue";
    case "create_review": return "Create review";
    case "set_labels": return "Replace labels";
    case "set_assignees": return "Replace assignees";
    case "set_fields": return "Update fields";
    case "merge": return payload.action.mode === "enqueue" ? "Add review to merge queue" : "Merge review";
    case "historical_merge": return "Historical merge";
    case "issue": return issueOperationLabel(payload.mutation);
    case "work_item": return ({ create: "Create work item", update: "Update work item", delete: "Delete work item" } as const)[payload.mutation.action];
    case "review": return reviewOperationLabel(payload.action);
    case "ci": return payload.action.action === "set_workflow_enabled" ? (payload.action.enabled ? "Enable workflow" : "Disable workflow") : CI_LABELS[payload.action.action];
    case "release": return RELEASE_LABELS[payload.operation.action];
    case "repository_admin": return REPOSITORY_ADMIN_LABELS[payload.operation.action];
    case "distribution": return distributionLabel(payload.operation);
    case "board": return payload.mutation.action === "project_field" ? "Update project field" : "Move board item";
    case "metadata": return METADATA_LABELS[payload.mutation.action];
    case "projects": return PROJECT_LABELS[payload.operation.action];
    case "decompose": return "Create and link child issues";
    case "variables": return `${payload.operation.action === "create" ? "Create" : payload.operation.action === "update" ? "Update" : "Delete"} ${payload.operation.target.kind}`;
  }
}

/** Plain text only. These rows never supply decision or grant fields. */
export function approvalPayloadFields(payload: ForgeMutationIdentity["payload"], expected: ForgeMutationPrecondition): ApprovalField[] {
  switch (payload.kind) {
    case "comment": return [field("Comment", payload.body)];
    case "create_issue": return [field("Title", payload.title), field("Body", payload.body)];
    case "create_review": return [field("Title", payload.title), field("Body", payload.body), field("Head repository", repositoryIdentifier(payload.head_repository)), field("Head branch", payload.head_ref), field("Target branch", payload.base_ref), field("Draft", payload.draft ? "Yes" : "No")];
    case "set_labels": return [{ label: "Labels", values: payload.labels, ...(expected.kind === "labels" ? { before: expected.values } : {}) }];
    case "set_assignees": return [{ label: "Assignees", values: payload.users, ...(expected.kind === "assignees" ? { before: expected.values } : {}) }];
    case "set_fields": return [...(payload.title != null ? [field("Title", payload.title)] : []), ...(payload.body != null ? [field("Body", payload.body)] : [])];
    case "merge": return [field("Head commit", payload.action.head_sha), field("Target branch", payload.action.target_ref), field("Merge method", payload.action.method.replaceAll("_", " ")), field("Mode", payload.action.mode === "enqueue" ? "Add to merge queue" : "Merge now")];
    case "historical_merge": return [field("Head commit", payload.head_sha), field("Historical record", "This legacy merge intent cannot authorize a new send")];
    case "issue": return issueFields(payload.mutation);
    case "work_item": return workItemFields(payload.mutation);
    case "review": return reviewFields(payload.action);
    case "ci": return ciFields(payload.action);
    case "release": return releaseFields(payload.operation);
    case "repository_admin": {
      const operation = payload.operation;
      const old = expected.kind === "repository_admin" ? expected.snapshot : null;
      return Object.entries(operation).filter(([key]) => key !== "action").map(([key, value]) => ({
        label: key.replaceAll("_", " "),
        values: [value == null ? "None" : typeof value === "string" ? value : JSON.stringify(value)],
        ...(old && key in old ? { before: [String(old[key as keyof typeof old])] } : {}),
      })).concat([{ label: "Approval", values: ["A separate human approval for this operation only. No reusable grant or Yolo approval."] }]);
    }
    case "distribution": return distributionFields(payload.operation);
    case "board": return boardFields(payload.mutation);
    case "metadata": return nativeManagementFields(payload.mutation);
    case "projects": return nativeManagementFields(payload.operation);
    case "decompose": return payload.batch.items.flatMap((item, index) => [field(`Child ${index + 1} ID`, item.item_id), field(`Child ${index + 1} title`, item.title), field(`Child ${index + 1} body`, item.body)]);
    case "variables": {
      const { target, flags } = payload.operation;
      const scope = target.scope.kind === "gitlab_project" ? "GitLab project"
        : target.scope.kind === "gitlab_group" ? `GitLab group ${target.scope.group_id}`
        : target.scope.kind === "gitlab_instance" ? "GitLab instance"
        : target.scope.kind === "github_organization" ? `GitHub organization ${target.scope.organization}`
        : target.scope.kind === "github_repository" ? "GitHub repository"
        : `GitHub environment ${target.scope.environment}`;
      return [field("Key", target.key), field("Scope", scope), field("Kind", target.kind === "secret" ? "Secret" : "Variable"),
        field("Protected", flags.protected ? "Yes" : "No"), field("Masked", flags.masked ? "Yes" : "No"),
        field("Hidden", flags.hidden ? "Yes" : "No"), field("Raw", flags.raw ? "Yes" : "No"),
        field("Environment scope", flags.environment_scope), field("Description", flags.description ?? "None"),
        ...(flags.visibility ? [field("Visibility", flags.visibility), { label: "Selected repositories", values: flags.selected_repository_ids?.length ? flags.selected_repository_ids : ["None"] }] : []),
        ...(payload.operation.action === "delete" ? [] : [field("Value source", "Selected file; value is never displayed")])];
    }
  }
}

type DistributionWrite = Extract<ForgeMutationIdentity["payload"], { kind: "distribution" }>["operation"];
function distributionLabel(operation: DistributionWrite): string {
  switch (operation.action) {
    case "upload_package": return "Upload package file";
    case "delete_package": return "Delete package version";
    case "delete_package_file": return "Delete package file";
    case "upload_container": return "Upload container image";
    case "delete_container": return "Delete container repository";
    case "delete_container_tag": return "Delete container image version";
    case "create_secure_file": return "Create secure file";
    case "delete_secure_file": return "Delete secure file";
    case "fetch_package": return "Fetch private package with native credentials";
    case "fetch_artifact_package": return "Fetch package from GitLab Artifact Registry";
  }
}
function distributionFields(operation: DistributionWrite): ApprovalField[] {
  const selected = (file: ForgeSelectedReleaseAsset) => [field("Selected file", file.name), field("Bytes", String(file.size)), field("SHA-256", file.sha256), field("Private selection", file.selection_id)];
  switch (operation.action) {
    case "upload_package": return [field("Package format", operation.kind), field("Package", operation.name), field("Version", operation.version), ...selected(operation.file)];
    case "delete_package": return [field("Package", operation.name), field("Version", operation.version), field("Native version ID", operation.package_id), field("Observed revision", operation.expected_digest)];
    case "delete_package_file": return Object.entries(operation.file).map(([label, value]) => field(label, value));
    case "upload_container": return [field("Repository", operation.repository_id), field("Tag", operation.tag), ...selected(operation.manifest), ...operation.blobs.flatMap(selected)];
    case "delete_container": return [field("Repository", operation.repository_id), field("Observed revision", operation.expected_digest)];
    case "delete_container_tag": return [field("Repository", operation.repository_id), field("Tag or native version ID", operation.tag), field("Image SHA-256", operation.digest)];
    case "create_secure_file": return [...selected(operation.file), field("Content", "Private file contents are never included in this request")];
    case "delete_secure_file": return [field("Secure file", operation.name), field("Native ID", operation.id), field("SHA-256", operation.sha256)];
    case "fetch_package": return [field("Package manager", operation.manager), field("Package", operation.package), field("Exact version", operation.version), field("Credential use", "Selected Noli account, private stdin only; scripts disabled; child output discarded")];
    case "fetch_artifact_package": return [field("Package manager", operation.manager), field("Package", operation.package), field("Exact version", operation.version), field("Credential use", "Configured GitLab Artifact Registry only; fresh 15-minute audience token through private stdin; scripts disabled; child output discarded")];
  }
}

export function approvalExpectedFields(expected: ForgeMutationPrecondition): ApprovalField[] {
  switch (expected.kind) {
    case "create": return [{ label: "Expected state", values: ["Create a new resource"] }];
    case "metadata": return [field("Expected metadata", "The exact native snapshots shown in this operation, or absence before creation")];
    case "projects": return [field("Expected project state", "The exact native project, field, item, board or list snapshots shown in this operation")];
    case "review_creation": {
      const selection = expected.selection;
      const repository = (label: string, value: typeof selection.head): ApprovalField => ({ label, values: [value.origin ?? value.host, value.path, `Remote: ${value.remote}`, ...(value.stable ? [repositoryIdentifier(value.stable)] : [])] });
      return [field("Selected checkout", selection.workspace_path), field("Selected branch", selection.branch), repository("Selected target repository", selection.target), repository("Selected head repository", selection.head), field("Publish remote", selection.publish_remote ?? "None selected")];
    }
    case "review": return [field("Expected head", expected.head_sha), field("Expected base", expected.base_sha), field("Expected last update", expected.updated_at)];
    case "ci": return [field("Expected CI state", "The run, job, attempt, ref and commit shown in this operation")];
    case "distribution": return [field("Expected distribution state", "The exact revisions, versions and checksums shown in this operation")];
    case "exact_merge": return mergeFields(expected.snapshot);
    case "updated_at": return [{ label: "Expected last update", values: [expected.value] }];
    case "head": return [
      { label: "Expected head", values: [expected.sha] },
      ...(expected.expected ? [
        { label: "Expected head repository", values: [expected.expected.head_repository.origin, repositoryIdentifier(expected.expected.head_repository.id)] },
        { label: "Expected head branch", values: [expected.expected.head_ref] },
        { label: "Expected target branch", values: [expected.expected.target_ref] },
      ] : [{ label: "Expected branches", values: ["Not recorded in this historical operation"] }]),
    ];
    case "labels": return [{ label: "Expected labels", values: expected.values }];
    case "assignees": return [{ label: "Expected assignees", values: expected.values }];
    case "release_local": return [field("Selected checkout", expected.workspace_path), field("Signing configuration digest", expected.signing_configuration_digest)];
    case "variables": return [field("Approval", "An authenticated human must approve this exact variable or secret change")];
    case "repository_admin": return [
      field("Old repository", repositoryIdentifier(expected.snapshot.repository)), field("Old path", expected.snapshot.path),
      field("Old description", expected.snapshot.description), field("Old visibility", expected.snapshot.visibility),
      field("Old default branch", expected.snapshot.default_branch), field("Old archived state", String(expected.snapshot.archived)),
      field("Old operation state", expected.snapshot.operation_state),
    ];
  }
}

const METADATA_LABELS: Record<Extract<ForgeMutationIdentity["payload"], { kind: "metadata" }>["mutation"]["action"], string> = {
  create_label: "Create label", edit_label: "Edit label", delete_label: "Delete label", clone_label: "Clone label",
  create_milestone: "Create milestone", edit_milestone: "Edit milestone", delete_milestone: "Delete milestone",
};

const PROJECT_LABELS: Record<Extract<ForgeMutationIdentity["payload"], { kind: "projects" }>["operation"]["action"], string> = {
  create: "Create project", copy: "Copy project", edit: "Edit project", template: "Set project template", delete: "Delete project",
  field_create: "Create project field", field_delete: "Delete project field", item_add: "Add project item", item_create: "Create draft project item",
  item_archive: "Set project item archive state", item_delete: "Delete project item", item_edit: "Edit draft project item", item_field: "Edit project item field",
  repository_link: "Set project repository link", team_link: "Set project team link",
  board_create: "Create issue board", board_edit: "Edit issue board", board_delete: "Delete issue board",
  list_create: "Create board list", list_edit: "Edit board list", list_delete: "Delete board list",
};

/** Native management snapshots stay complete and escaped in the existing details rows. */
function nativeManagementFields(operation: { action: string }): ApprovalField[] {
  return Object.entries(operation).filter(([key]) => key !== "action").map(([key, value]) => field(
    key.replaceAll("_", " ").replace(/^./, letter => letter.toUpperCase()),
    typeof value === "string" ? value : JSON.stringify(value, null, 2),
  ));
}

/** A presentation fence, not authorization. The server revalidates every answer. */
export function approvalUnavailable(view: ForgeApprovalView, now: number): string | null {
  const { operation, approval } = view;
  if (approval.binding.operation_id !== operation.identity.operation_id) return "The approval no longer matches this operation. Wait for a refreshed request.";
  if (approval.state !== "pending") return approvalStateLabel(view);
  if (operation.state !== "prepared") return "This operation is no longer awaiting approval.";
  if (approval.binding.prepared_revision !== operation.revision || !samePrincipal(approval.binding.owner.principal, operation.identity.owner)) return "The approval changed. Wait for a refreshed request.";
  if (approval.binding.expires_ms <= now) return "This approval expired. Request a new approval.";
  return null;
}

/** Where an approval stands, in plain words; failures and uncertain outcomes stay explicit (#313). */
export function approvalStateLabel(view: ForgeApprovalView): string {
  switch (view.approval.state) {
    case "pending": return "Waiting for your approval";
    case "approved": return view.approval.receipt?.policy === "yolo" ? "Approved automatically by Yolo mode. Waiting to send it" : "Approved. Waiting to send it";
    case "denied": return "Denied";
    case "cancelled": return "Cancelled";
    case "revoked": return "Approval withdrawn";
    case "consumed":
      switch (view.operation.state) {
        case "acknowledged": return view.operation.evidence ? "Done. The forge confirmed it" : "Sent, but the forge didn't confirm it. It may not have happened";
        case "failed": return "Couldn't make this change";
        case "conflict": return "Didn't send it. The target changed after approval";
        case "unknown": return "Sent, but the outcome is unknown. It may not have happened";
        default: return "Sending it to the forge";
      }
  }
}

export function forgeDecision(view: ForgeApprovalView, approve: boolean, destructiveConfirmed: boolean, now: number): InputAnswer | null {
  if (approvalUnavailable(view, now)) return null;
  const { operation_id, digest, tier } = view.approval.binding;
  if (approve && tier === "destructive" && !destructiveConfirmed) return null;
  return { kind: "forge_approval", answer: {
    operation_id, digest,
    decision: approve ? { decision: "approve", destructive_confirmation: tier === "destructive" ? { operation_id, digest } : null } : { decision: "deny" },
  } };
}

function samePrincipal(left: ForgeMutationIdentity["owner"], right: ForgeMutationIdentity["owner"]): boolean {
  if (left.kind === "rpc") return right.kind === "rpc" && left.session_id === right.session_id;
  return right.kind === "native" && left.binding_id === right.binding_id && left.native_session_id === right.native_session_id && left.process_generation === right.process_generation;
}

/** Compare complete immutable protocol values without depending on JSON property order. */
function sameApprovalValue(left: unknown, right: unknown): boolean {
  if (left === right) return true;
  if (!left || !right || typeof left !== "object" || typeof right !== "object" || Array.isArray(left) !== Array.isArray(right)) return false;
  const a = left as Record<string, unknown>, b = right as Record<string, unknown>;
  const keys = Object.keys(a);
  return keys.length === Object.keys(b).length && keys.every(key => Object.hasOwn(b, key) && sameApprovalValue(a[key], b[key]));
}

/** Receipt checks never manufacture authorization or require a still-pending input. */
export function forgeDecisionConfirmed(binding: ForgeApprovalBinding, answer: ForgeApprovalAnswer, record: ForgeApprovalRecord): boolean {
  const receipt = record.receipt;
  if (!receipt || !sameApprovalValue(binding, record.binding) || !sameApprovalValue(answer, receipt.answer)) return false;
  const user = receipt.user, owner = binding.owner;
  // Native requests may be answered by another authenticated RPC user of this scope.
  if (user.principal.kind !== "rpc" || !user.principal.session_id || user.server_id !== owner.server_id || user.machine_id !== owner.machine_id || !sameApprovalValue(user.subject, owner.subject)) return false;
  if (owner.controller && user.controller && !sameApprovalValue(owner.controller, user.controller)) return false;
  if (answer.decision.decision === "deny") return record.state === "denied";
  // An exact approval receipt survives consumption, later revocation or cancellation.
  return ["approved", "consumed", "revoked", "cancelled"].includes(record.state);
}

/** The existing store supplies transport and reporting; every escape checks its caller. */
export async function submitForgeApprovalDecision(
  view: ForgeApprovalView,
  answer: InputAnswer,
  current: () => boolean,
  send: (answer: ForgeApprovalAnswer) => Promise<ForgeApprovalsResponse>,
  report: (error: unknown) => void,
): Promise<boolean> {
  if (!current() || answer.kind !== "forge_approval") return false;
  const expected = forgeDecision(view, answer.answer.decision.decision === "approve", answer.answer.decision.decision === "approve" && !!answer.answer.decision.destructive_confirmation, Date.now());
  if (!expected || expected.kind !== "forge_approval" || !sameApprovalValue(expected.answer, answer.answer)) return false;
  // Rune-backed input objects can change while a response is held. Capture plain values.
  const binding: ForgeApprovalBinding = JSON.parse(JSON.stringify(view.approval.binding));
  const submitted: ForgeApprovalAnswer = JSON.parse(JSON.stringify(answer.answer));
  if (!current()) return false;
  try {
    const result = await send(submitted);
    if (!current()) return false;
    if (result.op !== "decision" || !forgeDecisionConfirmed(binding, submitted, result.data)) throw new Error("The server did not confirm this exact approval decision.");
    return current();
  } catch (error) {
    if (current()) report(error);
    return false;
  }
}

/** Scope responses to the exact queue item, including replacement under the same request ID. */
export function inputDecisionKey(machineId: string | undefined, threadId: string | undefined, body: InputBody): string {
  const binding = body.prompt.kind === "forge_approval" ? body.prompt.approval.approval.binding : null;
  return JSON.stringify([machineId, threadId, body.request_id, binding?.operation_id, binding?.digest]);
}

function field(label: string, value: string | undefined): ApprovalField { return { label, values: [value ?? "Not recorded"] }; }
function handleField(label: string, handle: ForgeResourceHandle): ApprovalField {
  return { label, values: [`${resourceLabel(handle)} ${resourceIdentifier(handle)}`, handle.origin, repositoryIdentifier(handle.repository), handle.web_url] };
}

function issueOperationLabel(mutation: ForgeIssueMutation): string {
  switch (mutation.action) {
    case "upload_attachment": return "Upload issue attachment";
    case "delete_own_attachment": return "Delete own issue attachment";
    case "gitlab": {
      const change = mutation.mutation;
      switch (change.action) {
        case "create": return change.issue_type === "incident" ? "Create incident" : "Create issue";
        case "update": return change.issue_type === "incident" ? "Edit incident" : "Edit issue";
        case "delete_incident": return "Delete incident";
        case "time_tracking": return `Change issue time tracking: ${change.change.action.replaceAll("_", " ")}`;
        case "link": return "Link issues";
      }
    }
    case "create": return "Create issue";
    case "edit": return "Edit issue";
    case "comment": return "Post comment";
    case "edit_own_comment": return "Edit own comment";
    case "delete_own_comment": return "Delete own comment";
    case "lock": return mutation.locked ? "Lock issue discussion" : "Unlock issue discussion";
    case "subscription": return mutation.subscribed ? "Subscribe to issue" : "Unsubscribe from issue";
    case "close": return "Close issue";
    case "github": return `Change GitHub issue ${mutation.mutation.action.replaceAll("_", " ")}`;
    case "lifecycle": {
      switch (mutation.operation.action) {
        case "delete": return "Delete issue";
        case "pin": return mutation.operation.pinned ? "Pin issue" : "Unpin issue";
        case "transfer": return "Transfer issue";
        case "create_development_branch": return "Create linked development branch";
        case "duplicate": return mutation.operation.marked ? "Mark duplicate issue" : "Unmark duplicate issue";
      }
    }
    case "add_labels": return "Add labels";
    case "remove_label": return "Remove label";
    case "assignees": return "Replace assignees";
    case "milestone": return "Change milestone";
    case "add_sub_issue": return "Add sub-issue";
    case "state": return mutation.closed ? "Close issue" : "Reopen issue";
  }
}
function issueFields(mutation: ForgeIssueMutation): ApprovalField[] {
  switch (mutation.action) {
    case "upload_attachment": return assetFields(mutation.asset, "Attachment");
    case "delete_own_attachment": return [field("Attachment ID", mutation.attachment_id), field("Expected SHA-256", mutation.expected_sha256), field("Deletion", "Permanently delete the acting account's attachment")];
    case "gitlab": {
      const change = mutation.mutation;
      switch (change.action) {
        case "create": return [field("Issue type", change.issue_type), field("Title", change.title), field("Body", change.body), ...gitlabFields(change.fields)];
        case "update": return [field("Issue type", change.issue_type), ...(change.title != null ? [field("Title", change.title)] : []), ...(change.body != null ? [field("Body", change.body)] : []), ...gitlabFields(change.fields)];
        case "delete_incident": return [field("Deletion", "Permanently delete this incident")];
        case "link": return [handleField("Linked issue", change.target), field("Relationship", change.link_type)];
        case "time_tracking": return [field("Issue type", change.issue_type), field("Time operation", change.change.action), field("Expected estimate seconds", String(change.expected_estimate)), field("Expected spent seconds", String(change.expected_spent)), ...("seconds" in change.change ? [field("Seconds", String(change.change.seconds))] : []), ...(change.change.action === "spend" && change.change.summary != null ? [field("Summary", change.change.summary)] : [])];
      }
    }
    case "create": return [field("Title", mutation.title), field("Body", mutation.body)];
    case "edit": return [...(mutation.title != null ? [field("Title", mutation.title)] : []), ...(mutation.body != null ? [field("Body", mutation.body)] : [])];
    case "comment": return [field("Comment", mutation.body)];
    case "edit_own_comment": return [handleField("Comment", mutation.comment), { label: "Body", values: [mutation.body], before: [mutation.expected_body] }, field("Expected last update", mutation.expected_updated_at)];
    case "delete_own_comment": return [handleField("Comment", mutation.comment), field("Expected body", mutation.expected_body), field("Expected last update", mutation.expected_updated_at)];
    case "lock": return [{ label: "Discussion locked", values: [String(mutation.locked)], before: [String(mutation.expected_locked)] }, field("Lock reason", mutation.reason ?? "None")];
    case "subscription": return [{ label: "Acting account subscribed", values: [String(mutation.subscribed)], before: [String(mutation.expected_subscribed)] }];
    case "close": return [field("Close reason", mutation.reason)];
    case "github": {
      const change = mutation.mutation;
      switch (change.action) {
        case "issue_type": return [{ label: "Issue type ID", values: [change.issue_type ?? "None"], before: [change.expected_type ?? "None"] }];
        case "parent": return [...(change.parent ? [handleField("Parent", change.parent)] : [field("Parent", "Remove parent")]), ...(change.expected_parent ? [handleField("Expected parent", change.expected_parent)] : [field("Expected parent", "None")])];
        case "sub_issue": return [handleField("Sub-issue", change.child), field("Membership", change.present ? "Add" : "Remove"), field("Expected membership", String(change.expected_present))];
        case "dependency": return [handleField("Related issue", change.issue), field("Direction", change.direction), field("Relationship", change.present ? "Add" : "Remove"), field("Expected relationship", String(change.expected_present))];
        case "project": return [field("Project ID", change.project_id), field("Membership", change.present ? "Add" : "Remove"), field("Expected membership", String(change.expected_present))];
      }
    }
    case "lifecycle": {
      const operation = mutation.operation;
      switch (operation.action) {
        case "delete": return [field("Deletion", "Permanently delete this issue")];
        case "pin": return [field("Pinned", String(operation.pinned))];
        case "transfer": return [field("Destination repository", repositoryIdentifier(operation.repository))];
        case "create_development_branch": return [field("Branch", operation.name), field("Exact base commit", operation.oid)];
        case "duplicate": return [handleField("Canonical issue", operation.canonical), field("Duplicate relationship", operation.marked ? "Mark" : "Unmark")];
      }
    }
    case "add_labels": return [{ label: "Labels to add", values: mutation.labels }];
    case "remove_label": return [field("Label to remove", mutation.label)];
    case "assignees": return [{ label: "Assignees", values: mutation.users }];
    case "milestone": return [field("Milestone", mutation.milestone ?? "Clear milestone")];
    case "add_sub_issue": return [handleField("Sub-issue", mutation.child)];
    case "state": return [field("State", mutation.closed ? "Closed" : "Open")];
  }
}

function gitlabFields(fields: ForgeGitlabIssueFields): ApprovalField[] {
  const labels: Record<keyof ForgeGitlabIssueFields, string> = { confidential: "Confidential", due_date: "Due date", weight: "Weight", assignee_ids: "Assignee IDs", labels: "Labels", milestone_id: "Milestone ID", epic_id: "Epic ID", merge_request_to_resolve_discussions_of: "Merge request discussions to resolve" };
  return Object.entries(labels).flatMap(([key, label]) => {
    const value = fields[key as keyof ForgeGitlabIssueFields];
    if (value == null) return [];
    return [{ label, values: Array.isArray(value) ? (value.length ? value.map(String) : ["Clear"]) : [value === "" ? "Clear" : String(value)] }];
  });
}

function reviewOperationLabel(action: ForgeReviewAction): string {
  switch (action.action) {
    case "update": return "Edit review";
    case "set_draft": return action.draft ? "Mark as draft" : "Mark ready for review";
    case "set_reviewers": return "Request reviewers";
    case "reply": return "Reply to review thread";
    case "set_resolved": return action.resolved ? "Resolve review thread" : "Reopen review thread";
    case "github_review": return action.event === "approve" ? "Approve review" : action.event === "request_changes" ? "Request changes" : "Submit review comment";
    case "gitlab_approval": return action.approve ? "Approve merge request" : "Withdraw merge request approval";
    case "lifecycle": case "comment": return reviewExtraLabel(action);
  }
}
function reviewFields(action: ForgeReviewAction): ApprovalField[] {
  switch (action.action) {
    case "update": return [...(action.title != null ? [field("Title", action.title)] : []), ...(action.body != null ? [field("Body", action.body)] : []), ...(action.base_ref != null ? [field("Target branch", action.base_ref)] : [])];
    case "set_draft": return [field("Draft", action.draft ? "Yes" : "No")];
    case "set_reviewers": return [{ label: "Reviewers", values: action.users }];
    case "reply": return [handleField("Review thread", action.thread), field("Reply", action.body)];
    case "set_resolved": return [handleField("Review thread", action.thread), field("Resolved", action.resolved ? "Yes" : "No")];
    case "github_review": return [field("Review decision", action.event.replaceAll("_", " ")), field("Body", action.body)];
    case "gitlab_approval": return [field("Approval", action.approve ? "Approve" : "Withdraw approval")];
    case "lifecycle": case "comment": return reviewExtraFields(action);
  }
}

const CI_LABELS: Record<ForgeCiAction["action"], string> = {
  trigger_workflow: "Start workflow", trigger_pipeline: "Start pipeline", cancel_run: "Cancel run", cancel_job: "Cancel job",
  retry_run: "Retry run", retry_job: "Retry job", play_job: "Run manual job", approve_environment: "Approve environment",
  set_workflow_enabled: "Change workflow availability", delete_run: "Delete run or pipeline", force_cancel_run: "Force-cancel run", force_cancel_job: "Force-cancel job",
  retry_run_debug: "Retry run with debug logging", retry_job_debug: "Retry job with debug logging",
  delete_cache: "Delete CI cache",
  play_schedule: "Run existing pipeline schedule",
};
function ciFields(action: ForgeCiAction): ApprovalField[] {
  if (action.action === "trigger_workflow") return [field("Workflow", action.workflow_id), field("Git ref", action.git_ref), field("Commit", action.sha), field("Workflow declaration commit", action.declaration_sha), ...Object.entries(action.inputs).map(([name, value]) => field(`Input: ${name}`, value))];
  if (action.action === "trigger_pipeline") return [field("Git ref", action.git_ref), field("Commit", action.sha), field("Pipeline source", action.trigger?.kind === "private_token" ? "Trigger API with private human token selection" : "Pipeline API"), ...Object.entries(action.variables).map(([name, value]) => field(`Variable: ${name}`, value)), ...Object.entries(action.inputs ?? {}).map(([name, value]) => field(`Input: ${name} (${Array.isArray(value) ? "array" : typeof value})`, Array.isArray(value) ? JSON.stringify(value) : String(value)))];
  if (action.action === "set_workflow_enabled") return [field("Workflow", action.workflow.id), field("Name", action.workflow.name), field("Path", action.workflow.path), field("Current state", action.workflow.state), field("New state", action.enabled ? "Enabled" : "Disabled")];
  if (action.action === "delete_cache") return [handleField("Repository", action.cache.repository), field("Cache ID", action.cache.id), field("Cache key", action.cache.key), field("Git ref", action.cache.git_ref), field("Cache version", action.cache.version), field("Created at", action.cache.created_at), field("Cache bytes", String(action.cache.size_in_bytes))];
  if (action.action === "play_schedule") return [
    handleField("Repository", action.schedule.repository), field("Schedule ID", action.schedule.id),
    field("Description", action.schedule.description), field("Git ref", action.schedule.git_ref), field("Observed commit", action.schedule.sha),
    field("Active", action.schedule.active ? "Yes" : "No"), field("Cron", action.schedule.cron), field("Timezone", action.schedule.cron_timezone),
    field("Owner ID", action.schedule.owner_id), field("Owner", action.schedule.owner_login ?? action.schedule.owner_name ?? "Not reported"),
    { label: "Configured variables (values hidden)", values: action.schedule.variables.map(value => `${value.name} (${value.field_type})`) },
    { label: "Configured inputs (values hidden)", values: action.schedule.inputs.map(value => `${value.name} (${value.field_type})`) },
    field("Pipeline source", "Schedule, with its configured variables and inputs"),
    field("Receipt", "Acceptance only; GitLab creates the pipeline asynchronously. Configuration is rechecked before sending, not atomically pinned by GitLab."),
  ];
  const { run } = action;
  const rows = [handleField("Run", run.handle), field("Git ref", run.git_ref), field("Commit", run.sha), field("Run status", run.status), field("Selected attempt", run.attempt === null ? "Not reported" : String(run.attempt)), field("Latest attempt", run.latest_attempt === null ? "Not reported" : String(run.latest_attempt))];
  if ("job" in action) rows.push(handleField("Job", action.job.handle), handleField("Job run", action.job.run), field("Job status", action.job.status), field("Job attempt", action.job.attempt === null ? "Not reported" : String(action.job.attempt)));
  if (action.action === "retry_run" || action.action === "retry_run_debug") rows.push(field("Retry scope", action.failed_only ? "Failed jobs only" : "All jobs"));
  if (action.action === "retry_run_debug" || action.action === "retry_job_debug") rows.push(field("Debug logging", "Enabled. May expose sensitive runtime information."));
  if (action.action === "force_cancel_run" || action.action === "force_cancel_job") rows.push(field("Cancellation", "Provider force cancellation, distinct from normal cancel"));
  if (action.action === "approve_environment") rows.push(field("Environment ID", action.environment_id), field("Deployment ID", action.deployment_id ?? "Not reported"));
  return rows;
}

const RELEASE_LABELS: Record<ForgeReleaseWrite["action"], string> = {
  create: "Create release", edit: "Edit release", publish: "Publish release", upload_asset: "Upload release asset", delete_asset: "Delete release asset",
  delete_release: "Delete release", server_unsigned_tag: "Create unsigned server tag", delete_tag: "Delete tag", gitlab_release_link: "Add release asset link",
  gitlab_package_upload: "Upload package", gitlab_asset_link: "Add release asset link", local_tag: "Create local tag", push_tag: "Push tag",
};
function assetFields(asset: ForgeSelectedReleaseAsset | ForgeReleaseAssetDigest, prefix = "Asset"): ApprovalField[] {
  const rows = [field(`${prefix} name`, asset.name), field(`${prefix} bytes`, String(asset.size)), field(`${prefix} SHA-256`, asset.sha256)];
  if ("content_type" in asset) rows.push(field(`${prefix} content type`, asset.content_type));
  if ("selection_id" in asset) rows.push(field(`${prefix} selection`, asset.selection_id));
  return rows;
}
function releaseFields(operation: ForgeReleaseWrite): ApprovalField[] {
  const rows = [field("Tag", "tag" in operation ? operation.tag : operation.name), field("Target commit", operation.target_sha)];
  if ("release_id" in operation) rows.push(field("Release ID", operation.release_id));
  if ("expected_digest" in operation) rows.push(field("Expected release revision", operation.expected_digest));
  if ("content" in operation) rows.push(field("Name", operation.content.name), field("Body", operation.content.body), field("Draft", operation.content.draft ? "Yes" : "No"), field("Prerelease", operation.content.prerelease ? "Yes" : "No"));
  if ("content" in operation && operation.content.options) {
    const options = operation.content.options;
    if (options.make_latest != null) rows.push(field("Make latest release", options.make_latest === "true" ? "Yes" : "No"));
    if (options.discussion_category != null) rows.push(field("Discussion category", options.discussion_category));
    if (options.milestones != null) rows.push({ label: "Milestones", values: options.milestones.length ? options.milestones : ["Clear milestones"] });
    if (options.released_at != null) rows.push(field("Released at", options.released_at));
  }
  if ("asset" in operation) rows.push(...assetFields(operation.asset));
  if (operation.action === "publish") operation.assets.forEach((asset, index) => rows.push(...assetFields(asset, `Asset ${index + 1}`)));
  if (operation.action === "delete_asset") rows.push(field("Asset ID", operation.asset_id), field("Asset name", operation.name), field("Asset SHA-256", operation.sha256));
  if ("object_sha" in operation) rows.push(field("Tag object", operation.object_sha));
  if ("package_name" in operation) rows.push(field("Package", operation.package_name), field("Package version", operation.package_version));
  if (operation.action === "gitlab_release_link") rows.push(field("Link name", operation.name), field("Filename", operation.filename), field("Asset SHA-256", operation.sha256));
  if (operation.action === "gitlab_asset_link") {
    rows.push(field("Link name", operation.name), field("Link URL", operation.url), field("Link type", operation.link_type));
    if (operation.direct_asset_path != null) rows.push(field("Direct asset path", operation.direct_asset_path));
  }
  if (operation.action === "local_tag") rows.push(field("Tag message", operation.message), field("Signing", operation.signed ? "Use configured local signer" : "Unsigned"));
  if (operation.action === "server_unsigned_tag") rows.push(field("Signing", "Unsigned server tag"));
  if (operation.action === "push_tag") rows.push(field("Remote", operation.remote), field("Remote URL", operation.remote_url));
  return rows;
}

function projectValue(field: ForgeProjectField, value: ForgeProjectValue | null | undefined): string[] {
  if (!value) return [];
  const options = field.kind.type === "single_select" ? field.kind.options : field.kind.type === "iteration" ? field.kind.iterations : [];
  const option = options.find(option => option.id === value.value);
  return option ? [option.name, `Native value ID: ${value.value}`] : [value.value];
}
function boardScope(scope: ForgeBoardListScope): string {
  return scope.type === "label" ? `Label: ${scope.name}` : `${scope.type}: ${scope.id}`;
}
function boardFields(mutation: ForgeBoardMutation): ApprovalField[] {
  if (mutation.action === "project_field") return [field("Project ID", mutation.project_id), field("Field ID", mutation.field.id), { label: mutation.field.name, before: projectValue(mutation.field, mutation.expected), values: projectValue(mutation.field, mutation.value) }];
  return [field("Board ID", mutation.board_id), { label: "Source list", values: [mutation.source.name, mutation.source.id, boardScope(mutation.source.scope)] }, { label: "Target list", values: [mutation.target.name, mutation.target.id, boardScope(mutation.target.scope)] }, field("Scope change", mutation.source.scope.type === mutation.target.scope.type ? "Replace the source scope with the target scope" : "Keep the source scope and add the target scope")];
}

function mergeFields(snapshot: ForgeMergeSnapshot): ApprovalField[] {
  const revision = snapshot.revision;
  const rows = [field("Expected head", revision.head_sha), field("Expected target branch", revision.target_ref), field("Expected target commit", revision.target_sha), field("Expected head branch", revision.head_ref), field("Expected head repository ID", revision.head_repository_id), field("Expected merge method", snapshot.action.method.replaceAll("_", " ")), field("Expected merge mode", snapshot.action.mode), field("Required approvals", String(snapshot.required_approvals)), field("Protection digest", snapshot.protection_digest), field("Review approval digest", snapshot.approval_digest), field("CI digest", snapshot.ci_digest), field("Requirements complete", snapshot.requirements.complete ? "Yes" : "No"), field("Pipeline required", snapshot.requirements.pipeline_required === null ? "Unknown" : snapshot.requirements.pipeline_required ? "Yes" : "No")];
  for (const requirement of snapshot.requirements.checks) rows.push({ label: "Required check", values: [requirement.name, `App ID: ${requirement.app_id ?? "Not reported"}`, `Kind: ${requirement.kind ?? "Not reported"}`] });
  for (const check of snapshot.checks) rows.push({ label: `Check: ${check.name}`, values: [check.id, check.kind, check.sha, check.status, check.conclusion ?? "No conclusion", `Required: ${check.required === null ? "Unknown" : check.required ? "Yes" : "No"}`, `App ID: ${check.app_id ?? "Not reported"}`, `Suite ID: ${check.suite_id ?? "Not reported"}`] });
  if (snapshot.synthetic) {
    rows.push(field("Synthetic commit", snapshot.synthetic.sha), field("Synthetic head", snapshot.synthetic.head_sha), field("Synthetic target", snapshot.synthetic.target_sha), field("Queue entry", snapshot.synthetic.queue_entry_id ?? "Not reported"));
    if (snapshot.synthetic.pipeline) rows.push(handleField("Synthetic pipeline", snapshot.synthetic.pipeline));
  }
  return rows;
}

const REPOSITORY_ADMIN_LABELS: Record<Extract<ForgeMutationIdentity["payload"], {kind: "repository_admin"}>["operation"]["action"], string> = {
  create: "Create repository", fork: "Fork repository", edit: "Edit repository", rename: "Rename repository",
  archive: "Archive repository", unarchive: "Unarchive repository", delete: "Delete repository", transfer: "Transfer repository",
  sync: "Request repository synchronization", mirror: "Configure repository mirror", membership: "Change repository membership",
  autolink: "Change repository autolink", issue_tracker: "Configure repository issue links", catalog_publication: "Publish repository-backed skill",
};
function workItemFields(mutation: ForgeWorkItemMutation): ApprovalField[] {
  const scope = mutation.scope;
  const rows = [field("Work-item scope", `${scope.kind} ${scope.full_path}`), field("Native namespace ID", scope.kind === "project" ? scope.project_id : scope.group_id)];
  if (mutation.action === "delete") return [...rows, field("Permanent deletion", mutation.confirmed ? "Explicitly requested" : "Not confirmed")];
  if (mutation.action === "create") rows.push(field("Work-item type", mutation.type_id), field("Title", mutation.title));
  const fields = mutation.fields;
  if (fields.title != null) rows.push(field("Title", fields.title));
  if (fields.confidential != null) rows.push(field("Confidential", fields.confidential ? "Yes" : "No"));
  if (fields.closed != null) rows.push(field("State", fields.closed ? "Closed" : "Open"));
  return [...rows, ...(fields.widgets ?? []).flatMap(workItemWidgetFields)];
}
function workItemWidgetFields(widget: ForgeWorkItemWidgetInput): ApprovalField[] {
  const ids = (label: string, values: string[]): ApprovalField => ({ label, values: values.length ? values : ["None"] });
  switch (widget.widget) {
    case "description": return [field("Description", widget.description)];
    case "assignees": return [ids("Assignee IDs", widget.ids)];
    case "labels": return [ids("Add label IDs", widget.add), ids("Remove label IDs", widget.remove)];
    case "milestone": return [field("Milestone ID", widget.id ?? "Clear")];
    case "iteration": return [field("Iteration ID", widget.id ?? "Clear")];
    case "weight": return [field("Weight", widget.weight == null ? "Clear" : String(widget.weight))];
    case "health_status": return [field("Health status", widget.health_status ?? "Clear")];
    case "progress": return [field("Current value", String(widget.current_value)), ...(widget.start_value == null ? [] : [field("Start value", String(widget.start_value))]), ...(widget.end_value == null ? [] : [field("End value", String(widget.end_value))])];
    case "start_and_due_date": return [field("Start date", widget.start_date ?? "Clear"), field("Due date", widget.due_date ?? "Clear"), field("Fixed dates", widget.is_fixed ? "Yes" : "No")];
    case "color": return [field("Color", widget.color)];
    case "status": return [field("Status ID", widget.id)];
    case "hierarchy": return [field("Parent ID", widget.parent ?? "Detach parent"), ids("Add child IDs", widget.children)];
  }
}
