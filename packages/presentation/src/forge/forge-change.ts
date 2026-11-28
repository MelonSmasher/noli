import type { ForgeApprovalView, ForgeCiAction, ForgeDistributionWrite, ForgeIssueMutation, ForgeMutationRecord, ForgeReleaseWrite, ForgeResourceHandle, ForgeReviewAction, StableRepositoryId } from "@melonsmasher/noli-contracts";
import { approvalText, type InputBody } from "./forge-approval";
import { resourceIdentifier } from "./resource-labels";
import { reviewExtraLabel } from "./review-actions";
import { FORGE_STATUS, type StatusKind } from "../timeline/status";
import { lowerFirst, tensed, type Tense } from "../timeline/wording";

// A forge write as the timeline records it: the actual change, named from the
// operation's typed payload and evidence, in the tense of its outcome (#313).
// Read-only; decisions are made in the message dock, never on these rows.

export type ForgeProvider = StableRepositoryId["provider"];
/** Where a forge write stands, from the timeline's point of view. */
export type ForgeOutcome = "awaiting" | "approved" | "sending" | "confirmed" | "unknown" | "failed" | "conflict" | "denied" | "cancelled" | "revoked" | "expired";
/** The resource a change names; chips show its kind and `identifier` (!15, #245, v1.2). `href` only when it is a canonical web URL. */
export interface ForgeChangeReference { text: string; href: string | null; handle: ForgeResourceHandle; identifier: string }
export type ForgeChangePart = string | ForgeChangeReference;
export interface ForgeChange {
  provider: ForgeProvider;
  /** The full sentence as plain text: "Merging MR !15", "Created issue #245", "Couldn't merge MR !15". */
  text: string;
  /** The same sentence with its resource reference kept separate for linking. */
  parts: ForgeChangePart[];
  /** The imperative a decision asks about: "Merge MR !15". */
  request: string;
  outcome: ForgeOutcome;
  status: StatusKind;
  /** The status glyph's name: the sentence, plus why it stopped or failed. */
  description: string;
  /** Decided by Yolo approval mode or a bounded grant, without a person answering. */
  automatic: boolean;
}

export const FORGE_PROVIDER_NAME: Readonly<Record<ForgeProvider, string>> = { github: "GitHub", gitlab: "GitLab" };

/** The sentence's tense for each outcome: in progress until the forge confirms it. */
export const FORGE_TENSE: Readonly<Record<ForgeOutcome, Exclude<Tense, "request">>> = {
  awaiting: "progressive", approved: "progressive", sending: "progressive", confirmed: "past", unknown: "unknown",
  failed: "failed", conflict: "failed", denied: "stopped", cancelled: "stopped", revoked: "stopped", expired: "stopped",
};
/** Why a write did not happen, for the glyph and the expanded details. */
const REASON: Partial<Record<ForgeOutcome, string>> = {
  unknown: "The forge didn't confirm the outcome", conflict: "The target changed after approval",
  denied: "Denied", cancelled: "Cancelled", revoked: "Approval withdrawn", expired: "Approval expired",
};

/** Typed approval state first, then the operation's own journal state. */
export function forgeOutcome(body: InputBody, view: ForgeApprovalView): ForgeOutcome {
  const { approval, operation } = view;
  switch (approval.state) {
    case "pending": return body.state === "live" ? "awaiting" : body.state === "expired" ? "expired" : "cancelled";
    case "denied": case "cancelled": case "revoked": return approval.state;
    case "approved": case "consumed":
      switch (operation.state) {
        case "prepared": return approval.state === "approved" ? "approved" : "sending";
        case "dispatched": return "sending";
        case "acknowledged": return operation.evidence ? "confirmed" : "unknown";
        case "failed": case "conflict": case "unknown": return operation.state;
      }
  }
}

/**
 * Names one forge approval input's change. Pure: rows cache it per durable item.
 * `outcome` overrides the recorded one, as when a pending copy expires locally.
 */
export function forgeChange(body: InputBody, outcome?: ForgeOutcome): ForgeChange | null {
  if (body.prompt.kind !== "forge_approval") return null;
  const view = body.prompt.approval;
  const shown = outcome ?? forgeOutcome(body, view);
  const parts = changeParts(view.operation, FORGE_TENSE[shown]);
  const text = plainText(parts);
  const request = plainText(changeParts(view.operation, "request"));
  const reason = shown === "failed" ? view.operation.detail ? approvalText(view.operation.detail) : null : REASON[shown];
  return {
    provider: view.operation.identity.target.repository.provider, parts, text, request, outcome: shown, status: FORGE_STATUS[shown],
    description: shown === "awaiting" ? `Waiting for your approval to ${lowerFirst(request)}` : reason ? `${text}. ${reason}` : text,
    automatic: view.approval.receipt?.policy === "yolo" || view.approval.authorization?.kind === "grant",
  };
}

function plainText(parts: ForgeChangePart[]): string {
  return parts.map(part => typeof part === "string" ? part : part.text).join("");
}

/** The canonical result resource, mirroring the server's `result_handle` (noli-server forge_write_tools.rs). */
export function forgeResultHandle(operation: ForgeMutationRecord): ForgeResourceHandle | null {
  const evidence = operation.evidence;
  if (operation.state !== "acknowledged" || !evidence) return null;
  switch (evidence.kind) {
    case "text": return evidence.result ?? null;
    case "issue":
      switch (evidence.evidence.kind) {
        case "text": return evidence.evidence.result;
        case "comment_edit": return evidence.evidence.comment;
        case "sub_issue": return evidence.evidence.child;
        case "gitlab": return evidence.evidence.evidence.kind === "created" ? evidence.evidence.evidence.result : operation.identity.target;
        case "lifecycle": return evidence.evidence.evidence.kind === "transferred" ? evidence.evidence.evidence.result : operation.identity.target;
        default: return operation.identity.target;
      }
    case "work_item": return evidence.evidence.kind === "present" ? evidence.evidence.item.handle : null;
    case "ci":
      switch (evidence.evidence.kind) {
        case "schedule_play_accepted": return null;
        case "cancelled": case "force_cancelled": return evidence.evidence.job ?? evidence.evidence.run;
        case "retried": return evidence.evidence.new_job ?? evidence.evidence.run;
        case "played": return evidence.evidence.job;
        case "cache_deleted": return evidence.evidence.cache.repository;
        case "workflow_enabled": return operation.identity.target;
        default: return evidence.evidence.run;
      }
    case "release_operation": return evidence.result ?? null;
    case "repository_admin": return evidence.evidence.result ?? null;
    case "review": case "exact_merge": case "board": case "labels": case "assignees": case "fields": return operation.identity.target;
    default: return null;
  }
}

/** A native reference's noun and identifier: issue #12, MR !34, PR #34, job 7176, release v1.2, comment. */
function referenceName(handle: ForgeResourceHandle): [noun: string, identifier: string] {
  const id = approvalText(resourceIdentifier(handle));
  const gitlab = handle.repository.provider === "gitlab";
  switch (handle.kind) {
    case "issue": return ["issue", `#${id}`];
    case "work_item": return ["work item", `#${id}`];
    case "review": return gitlab ? ["MR", `!${id}`] : ["PR", `#${id}`];
    case "pipeline": return gitlab ? ["pipeline", `#${id}`] : ["run", id];
    case "job": return ["job", id];
    case "release": return ["release", id];
    case "tag": return ["tag", id];
    case "milestone": return ["milestone", id];
    case "label": return ["label", id];
    case "comment": return ["comment", ""];
    case "review_thread": return ["review thread", ""];
    case "project_item": return ["board item", ""];
    case "repository": return ["repository", ""];
  }
}
const joined = ([noun, identifier]: [string, string]) => identifier ? `${noun} ${identifier}` : noun;

/** Short native reference: issue #12, MR !34, PR #34, job 7176, release v1.2. */
export function forgeReferenceText(handle: ForgeResourceHandle): string {
  return joined(referenceName(handle));
}

function reference(handle: ForgeResourceHandle, name = referenceName(handle)): ForgeChangeReference {
  let href: string | null = null;
  try {
    const url = new URL(handle.web_url);
    if ((url.protocol === "https:" || url.protocol === "http:") && !url.username && !url.password) href = url.href;
  } catch { /* No canonical link for an unparsable URL. */ }
  return { text: joined(name), href, handle, identifier: name[1] };
}
function quoted(value: string): string {
  const text = approvalText(value.replace(/\s+/g, " ").trim());
  return `‘${text.length > 60 ? `${text.slice(0, 59)}…` : text}’`;
}

/** An imperative phrase ("Merge", "Comment on") in the change's tense. */
type Phrase = string;
type On = (phrase: Phrase, handle?: ForgeResourceHandle, suffix?: string) => ForgeChangePart[];
type Plain = (phrase: Phrase, rest: string) => ForgeChangePart[];

function changeParts(operation: ForgeMutationRecord, tense: Tense): ForgeChangePart[] {
  const { payload, target } = operation.identity;
  const done = tense === "past";
  const result = done ? forgeResultHandle(operation) : null;
  const on: On = (phrase, handle = target, suffix) => [`${tensed(phrase, tense)} `, reference(handle), ...(suffix ? [suffix] : [])];
  const plain: Plain = (phrase, rest) => [`${tensed(phrase, tense)} ${rest}`];
  // A creation names its result when the forge confirmed one, otherwise its title.
  const created = (phrase: Phrase, kind: "issue" | "review", title: string) => result?.kind === kind ? on(phrase, result)
    : plain(phrase, `${kind === "issue" ? "issue" : target.repository.provider === "gitlab" ? "MR" : "PR"} ${quoted(title)}`);
  switch (payload.kind) {
    case "issue": {
      if (payload.mutation.action === "create") return created("Create", "issue", payload.mutation.title);
      if (payload.mutation.action === "gitlab" && payload.mutation.mutation.action === "create") {
        const change = payload.mutation.mutation;
        return result?.kind === "issue" ? on("Create", result, change.issue_type === "incident" ? " (incident)" : "") : plain("Create", `${change.issue_type} ${quoted(change.title)}`);
      }
      return issueParts(payload.mutation, on);
    }
    case "work_item": {
      if (payload.mutation.action === "create") return result?.kind === "work_item" ? on("Create", result) : plain("Create", `work item ${quoted(payload.mutation.title)} in ${approvalText(payload.mutation.scope.full_path)}`);
      return payload.mutation.action === "delete" ? on("Delete") : on("Update");
    }
    case "review": return reviewParts(payload.action, on);
    case "ci": return ciParts(payload.action, on, plain);
    case "release": return releaseParts(payload.operation, tense, result);
    case "repository_admin": {
      const action = payload.operation;
      const name = result ?? target;
      switch (action.action) {
        case "create": return on("Create", name, ` ${approvalText(`${action.namespace}/${action.name}`)}`);
        case "fork": return on("Fork", name, ` ${approvalText(`${action.namespace}/${action.name}`)}`);
        case "edit": return on("Edit", name);
        case "rename": return on("Rename", name, ` to ${approvalText(action.name)}`);
        case "archive": return on("Archive", name);
        case "unarchive": return on("Unarchive", name);
        case "delete": return on("Request deletion of", name);
        case "transfer": return on("Transfer", name, ` to ${approvalText(action.namespace)}`);
        case "sync": return on("Request synchronization of", name);
        case "mirror": return on("Configure mirroring for", name);
        case "membership": return on("Change membership of", name, ` for ${approvalText(action.user)}`);
        case "autolink": return on("Change autolinks on", name);
        case "issue_tracker": return on("Configure issue links on", name);
        case "catalog_publication": return on("Publish skill to", name, ` at ${approvalText(action.git_ref)}:${approvalText(action.path)}`);
      }
    }
    case "distribution": return distributionParts(payload.operation, tense);
    case "board": return payload.mutation.action === "project_field"
      ? on(`Set ${quoted(payload.mutation.field.name)} on`)
      : on("Move", target, ` to ${quoted(payload.mutation.target.name)}`);
    case "metadata": {
      const mutation = payload.mutation;
      switch (mutation.action) {
        case "create_label": return plain("Create", `label ${quoted(mutation.fields.name)}`);
        case "edit_label": return plain("Edit", `label ${quoted(mutation.fields.name)}`);
        case "delete_label": return plain("Delete", `label ${quoted(mutation.expected.fields.name)}`);
        case "clone_label": return plain("Clone", `label ${quoted(mutation.name)}`);
        case "create_milestone": return plain("Create", `milestone ${quoted(mutation.fields.title)}`);
        case "edit_milestone": return plain("Edit", `milestone ${quoted(mutation.fields.title)}`);
        case "delete_milestone": return plain("Delete", `milestone ${quoted(mutation.expected.fields.title)}`);
      }
    }
    case "projects": {
      const operation = payload.operation;
      switch (operation.action) {
        case "create": return plain("Create", `project ${quoted(operation.title)}`);
        case "copy": return plain("Copy", `project ${quoted(operation.source.settings.title)} as ${quoted(operation.title)}`);
        case "edit": return plain(operation.settings.closed !== operation.expected.settings.closed
          ? operation.settings.closed ? "Close" : "Reopen" : "Edit", `project ${quoted(operation.settings.title)}`);
        case "template": return plain(operation.template ? "Mark" : "Unmark", `project ${quoted(operation.expected.settings.title)} as template`);
        case "delete": return plain("Delete", `project ${quoted(operation.expected.settings.title)}`);
        case "field_create": return plain("Create", `project field ${quoted(operation.name)}`);
        case "field_delete": return plain("Delete", `project field ${quoted(operation.expected.type === "custom" ? operation.expected.field.name : operation.expected.name)}`);
        case "item_add": return plain("Add", `item ${approvalText(operation.content_id)} to project ${quoted(operation.project.settings.title)}`);
        case "item_create": return plain("Create", `draft item ${quoted(operation.title)}`);
        case "item_archive": return plain(operation.archived ? "Archive" : "Unarchive", `project item ${approvalText(operation.expected.id)}`);
        case "item_delete": return plain("Delete", `project item ${approvalText(operation.expected.id)}`);
        case "item_edit": return plain("Edit", `draft item ${quoted(operation.title)}`);
        case "item_field": return plain(operation.value == null ? "Clear" : "Update", `project item ${approvalText(operation.expected.id)} field ${quoted(operation.field.type === "custom" ? operation.field.field.name : operation.field.name)}`);
        case "repository_link": return on(operation.linked ? `Link project ${quoted(operation.expected.settings.title)} to` : `Unlink project ${quoted(operation.expected.settings.title)} from`);
        case "team_link": return plain(operation.linked ? "Link" : "Unlink", `project ${quoted(operation.expected.settings.title)} ${operation.linked ? "to" : "from"} team ${quoted(operation.team.slug)}`);
        case "board_create": return plain("Create", `board ${quoted(operation.settings.name)}`);
        case "board_edit": return plain("Edit", `board ${quoted(operation.settings.name)}`);
        case "board_delete": return plain("Delete", `board ${quoted(operation.expected.settings.name)}`);
        case "list_create": return plain("Create", `list on board ${quoted(operation.board.settings.name)}`);
        case "list_edit": return plain("Edit", `board list ${approvalText(operation.expected.id)}`);
        case "list_delete": return plain("Delete", `board list ${approvalText(operation.expected.id)}`);
      }
    }
    case "decompose": {
      const children = payload.batch.items.length === 1 ? "1 child issue" : `${payload.batch.items.length} child issues`;
      return on(`Create ${children} under`);
    }
    case "variables": return plain(payload.operation.action === "create" ? "Create"
      : payload.operation.action === "update" ? "Update" : "Delete",
      `${payload.operation.target.kind} ${approvalText(payload.operation.target.key)}`);
    case "comment": return on("Comment on");
    case "create_issue": return created("Create", "issue", payload.title);
    case "create_review": return created("Open", "review", payload.title);
    case "set_labels": return on("Set labels on");
    case "set_assignees": return on("Set assignees on");
    case "set_fields": return on("Edit");
    case "merge": return payload.action.mode === "enqueue" ? on("Queue", target, " to merge") : on("Merge");
    case "historical_merge": return on("Merge");
  }
}

function issueParts(mutation: Exclude<ForgeIssueMutation, { action: "create" }>, on: On): ForgeChangePart[] {
  switch (mutation.action) {
    case "upload_attachment": return on("Upload an attachment to");
    case "delete_own_attachment": return on("Delete an attachment from");
    case "gitlab": {
      const change = mutation.mutation;
      switch (change.action) {
        case "create": return on(change.issue_type === "incident" ? "Create incident" : "Create");
        case "update": return on(change.issue_type === "incident" ? "Edit incident" : "Edit");
        case "delete_incident": return on("Delete incident");
        case "link": return on("Link", change.target, ` as ${change.link_type.replaceAll("_", " ")}`);
        case "time_tracking": {
          switch (change.change.action) {
            case "estimate": return on("Set the time estimate on");
            case "spend": return on("Record spent time on");
            case "reset_estimate": return on("Reset the time estimate on");
            case "reset_spent": return on("Reset spent time on");
          }
        }
      }
    }
    case "edit": return on("Edit");
    case "comment": return on("Comment on");
    case "edit_own_comment": return on("Edit a comment on");
    case "delete_own_comment": return on("Delete a comment on");
    case "lock": return mutation.locked ? on("Lock discussion on") : on("Unlock discussion on");
    case "subscription": return mutation.subscribed ? on("Subscribe to") : on("Unsubscribe from");
    case "close": return on("Close", undefined, ` as ${mutation.reason.replaceAll("_", " ")}`);
    case "github": {
      switch (mutation.mutation.action) {
        case "issue_type": return on("Change the issue type on");
        case "parent": return on("Change the parent of");
        case "sub_issue": return mutation.mutation.present ? on("Add a sub-issue to") : on("Remove a sub-issue from");
        case "dependency": return mutation.mutation.present ? on("Add a dependency to") : on("Remove a dependency from");
        case "project": return mutation.mutation.present ? on("Add project membership to") : on("Remove project membership from");
      }
    }
    case "lifecycle": {
      switch (mutation.operation.action) {
        case "delete": return on("Delete");
        case "pin": return mutation.operation.pinned ? on("Pin") : on("Unpin");
        case "transfer": return on("Transfer");
        case "create_development_branch": return on("Create a linked development branch for");
        case "duplicate": return mutation.operation.marked ? on("Mark duplicate") : on("Unmark duplicate");
      }
    }
    case "add_labels": {
      const labels = mutation.labels.length === 1 ? `label ${quoted(mutation.labels[0]!)}` : `${mutation.labels.length} labels`;
      return on(`Add ${labels} to`);
    }
    case "remove_label": return on(`Remove label ${quoted(mutation.label)} from`);
    case "assignees": return on("Set assignees on");
    case "milestone": {
      if (mutation.milestone == null) return on("Clear the milestone on");
      return on(`Set milestone${mutation.title ? ` ${quoted(mutation.title)}` : ""} on`);
    }
    case "add_sub_issue": return on("Add", mutation.child, " as a sub-issue");
    case "state": return mutation.closed ? on("Close") : on("Reopen");
  }
}

function reviewParts(action: ForgeReviewAction, on: On): ForgeChangePart[] {
  switch (action.action) {
    case "update": return on("Edit");
    case "set_draft": return on("Mark", undefined, action.draft ? " as draft" : " ready for review");
    case "set_reviewers": return on("Request reviewers on");
    case "reply": return on("Reply on");
    case "set_resolved": return action.resolved ? on("Resolve a thread on") : on("Reopen a thread on");
    case "github_review": return action.event === "approve" ? on("Approve") : action.event === "request_changes" ? on("Request changes on") : on("Review");
    case "gitlab_approval": return action.approve ? on("Approve") : on("Withdraw approval on");
    case "lifecycle": case "comment": return on(reviewExtraLabel(action));
  }
}

function ciParts(action: ForgeCiAction, on: On, plain: Plain): ForgeChangePart[] {
  switch (action.action) {
    case "trigger_workflow": return plain("Start", `workflow ${quoted(action.workflow_id)} on ${approvalText(action.git_ref)}`);
    case "trigger_pipeline": return plain("Start", `${action.trigger?.kind === "private_token" ? "trigger-token pipeline" : "pipeline"} on ${approvalText(action.git_ref)}`);
    case "play_schedule": return plain("Request", `run of schedule ${approvalText(action.schedule.id)} ${quoted(action.schedule.description)} on ${approvalText(action.schedule.git_ref)}`);
    case "set_workflow_enabled": return plain(action.enabled ? "Enable" : "Disable", `workflow ${quoted(action.workflow.id)}`);
    case "delete_run": return on("Delete", action.run.handle);
    case "force_cancel_run": return on("Force-cancel", action.run.handle);
    case "force_cancel_job": return on("Force-cancel", action.job.handle);
    case "retry_run_debug": return on(action.failed_only ? "Retry failed jobs with debug logging in" : "Retry with debug logging", action.run.handle);
    case "retry_job_debug": return on("Retry with debug logging", action.job.handle);
    case "cancel_run": return on("Cancel", action.run.handle);
    case "cancel_job": return on("Cancel", action.job.handle);
    case "retry_run": return on(action.failed_only ? "Retry failed jobs in" : "Retry", action.run.handle);
    case "retry_job": return on("Retry", action.job.handle);
    case "play_job": return on("Run", action.job.handle);
    case "approve_environment": return on("Approve a deployment in", action.run.handle);
    case "delete_cache": return plain("Delete", `CI cache ${approvalText(action.cache.id)} ${quoted(action.cache.key)} on ${approvalText(action.cache.git_ref)}`);
  }
}

function distributionParts(operation: ForgeDistributionWrite, tense: Tense): ForgeChangePart[] {
  const named = (phrase: Phrase, kind: string, name: string): ForgeChangePart[] => [`${tensed(phrase, tense)} ${kind} ${quoted(name)}`];
  switch (operation.action) {
    case "upload_package": return named("Upload", "package", `${operation.name} ${operation.version}`);
    case "delete_package": return named("Delete", "package", `${operation.name} ${operation.version}`);
    case "delete_package_file": return named("Delete", "package file", operation.file.resource === "package" ? operation.file.filename : operation.file.resource === "secure_file" ? operation.file.name : operation.file.digest);
    case "upload_container": return named("Upload", "container", `${operation.repository_id}:${operation.tag}`);
    case "delete_container": return named("Delete", "container repository", operation.repository_id);
    case "delete_container_tag": return named("Delete", "container image", `${operation.repository_id}:${operation.tag}`);
    case "create_secure_file": return named("Create", "secure file", operation.file.name);
    case "delete_secure_file": return named("Delete", "secure file", operation.name);
    case "fetch_package": return named("Fetch", "package", `${operation.package} ${operation.version}`);
    case "fetch_artifact_package": return named("Fetch", "Artifact Registry package", `${operation.package} ${operation.version}`);
  }
}

function releaseParts(operation: ForgeReleaseWrite, tense: Tense, result: ForgeResourceHandle | null): ForgeChangePart[] {
  const tag = approvalText("tag" in operation ? operation.tag : operation.name);
  // Releases and tags are named by their tag; the confirmed result supplies the link.
  const named = (phrase: Phrase, noun: "release" | "tag" | "local tag", before = ""): ForgeChangePart[] => {
    const linked = result?.kind === noun ? reference(result, [noun, tag]) : null;
    return [`${tensed(phrase, tense)} ${before}`, linked?.href ? linked : `${noun} ${tag}`];
  };
  switch (operation.action) {
    case "create": return named("Create", "release");
    case "edit": return named("Edit", "release");
    case "publish": return named("Publish", "release");
    case "upload_asset": return named("Upload", "release", `${quoted(operation.asset.name)} to `);
    case "delete_asset": return named("Delete", "release", `${quoted(operation.name)} from `);
    case "delete_release": return named("Delete", "release");
    case "server_unsigned_tag": return named("Create", "tag");
    case "delete_tag": return named("Delete", "tag");
    case "gitlab_release_link": return named("Link", "release", `${quoted(operation.name)} to `);
    case "gitlab_asset_link": return named("Link", "release", `${quoted(operation.name)} to `);
    case "gitlab_package_upload": return [`${tensed("Upload", tense)} package ${quoted(`${operation.package_name} ${operation.package_version}`)}`];
    case "local_tag": return named("Create", "local tag");
    case "push_tag": return named("Push", "tag");
  }
}
