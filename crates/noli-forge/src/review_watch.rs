//! PR/MR source for the shared conditional watcher. No timer, admission or credential store.
mod native;
pub use native::{read_native, read_ci_native, read_run_native, read_pipeline_native, NativeReviewEvent, NativeReviewObservation};
use std::collections::BTreeMap;
use noli_ui_api::*;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, resources, transport::{ApiRequest, ForgeRequester, request_rest_page}};

type Result<T, E = ForgeError> = std::result::Result<T, E>;
const MAX_FACTS: usize = 2048;
const MAX_AUTHORS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewWatchObservation {
    pub facts: Vec<WatchFact>,
    pub terminal: bool,
}

fn failed(message: &str) -> ForgeError { ForgeError::Failed(message.into()) }
fn input(message: &str) -> ForgeError { ForgeError::Input(message.into()) }
fn hash(parts: &[&str]) -> String {
    let mut digest = Sha256::new();
    for part in parts { digest.update((part.len() as u64).to_be_bytes()); digest.update(part.as_bytes()); }
    format!("{:x}", digest.finalize())
}
fn fact(key: &[&str], state: &[&str], class: EventClass, role: AuthorRole, actionable: bool) -> WatchFact {
    WatchFact { key: hash(key), digest: hash(state), class, role, count: 1, actionable }
}
fn encode(value: &str) -> String { percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string() }
fn native_id(value: &Value, key: &str) -> Result<String> {
    let id = value[key].as_u64().filter(|v| *v > 0).map(|v| v.to_string())
        .ok_or_else(|| failed("Watch observation omitted a native identity."))?;
    Ok(id)
}
async fn object(client: &(impl ForgeRequester + ?Sized), path: String, cancel: &CancellationToken) -> Result<Value> {
    let mut request = ApiRequest::get(path);
    request.max_bytes = 1024 * 1024;
    let response = client.request(request, cancel).await?;
    if response.status != 200 || response.truncation.is_some() { return Err(failed("Watch observation requires a complete native response.")); }
    response.json()
}
async fn review_resource(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, handle: &ForgeResourceHandle, cancel: &CancellationToken) -> Result<ReviewResource> {
    match resources::read_review(client, context, handle, &ForgeValidators::default(), cancel).await? {
        resources::ResourceFetch::Modified { resource: ForgeResource { data: ForgeResourceData::Review(review), .. }, .. } => Ok(review),
        _ => Err(failed("Watch review did not return a native body.")),
    }
}
fn lifecycle(review: &ReviewResource) -> (bool, Option<bool>) {
    match &review.extension {
        ForgeExtension::Github(value) => (value.merged || value.state == GithubReviewState::Closed, value.mergeable.map(|v| !v)),
        ForgeExtension::Gitlab(value) => (matches!(value.state, GitlabReviewState::Closed | GitlabReviewState::Merged), match value.detailed_merge_status.as_str() {
            "conflict" => Some(true),
            "mergeable" => Some(false),
            _ => None,
        }),
    }
}

/// Fresh native membership is required. Author association, authorship and display names are not write access.
async fn author_role(client: &(impl ForgeRequester + ?Sized), base: &str, author: &ForgeUser, roles: &mut BTreeMap<String, AuthorRole>, allowlist: &[String], cancel: &CancellationToken) -> Result<AuthorRole> {
    if let Some(role) = roles.get(&author.id) { return Ok(*role); }
    if roles.len() >= MAX_AUTHORS { return Err(failed("Watch author verification exceeded its bounded read limit.")); }
    let github = client.origin().provider == ForgeKind::Github;
    let path = if github { format!("{base}/collaborators/{}/permission", encode(&author.login)) }
        else { format!("{base}/members/all/{}", encode(&author.id)) };
    let role = match object(client, path, cancel).await {
        Ok(value) => {
            let identity = if github { &value["user"] } else { &value };
            if native_id(identity, "id")? != author.id { return Err(input("Watch author identity changed during permission verification.")); }
            let writer = if github { matches!(value["permission"].as_str(), Some("write" | "admin" | "maintain")) }
                else { value["access_level"].as_u64().is_some_and(|level| level >= 30) };
            if writer { AuthorRole::VerifiedWriter } else { AuthorRole::Unknown }
        },
        Err(ForgeError::NotFound(_) | ForgeError::PermissionDenied(_) | ForgeError::Unsupported(_)) => AuthorRole::Unknown,
        Err(error) => return Err(error),
    };
    let role = if role == AuthorRole::Unknown && allowlist.contains(&author.id) { AuthorRole::Allowlisted } else { role };
    roles.insert(author.id.clone(), role);
    Ok(role)
}

/// Uses native180 and181 readers under the caller's scoped requester. The shared185
/// requester owns conditional bodies and provider budgets; only a complete sweep advances its frontier.
pub async fn read(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, handle: &ForgeResourceHandle, classes: &[ReviewWatchClass], allowlist: &[String], cancel: &CancellationToken) -> Result<ReviewWatchObservation> {
    resources::validate_handle(client.origin(), context, handle)?;
    if handle.kind != ForgeResourceKind::Review || classes.is_empty() || classes.len() > 4 {
        return Err(input("Select a review and at least one unique watch class."));
    }
    for (index, class) in classes.iter().enumerate() {
        if classes[..index].contains(class) { return Err(input("Watch classes must be unique.")); }
    }
    let before = review_resource(client, context, handle, cancel).await?;
    let (terminal, mut conflict) = lifecycle(&before);
    if terminal { return Ok(ReviewWatchObservation { facts: vec![], terminal: true }); }
    let head = before.head_sha.as_deref().filter(|sha| matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| failed("Watch review head is not available."))?;
    let mut facts = Vec::new();
    if classes.contains(&ReviewWatchClass::Conflict) {
        if conflict.is_none() && client.origin().provider == ForgeKind::Gitlab {
            let (ForgeResourceId::Gitlab { id, number: Some(number) }, StableRepositoryId::Gitlab { project_id }) = (&handle.resource, &context.repository.id)
                else { return Err(input("Conflict observation requires a native merge request.")); };
            let value = object(client, format!("projects/{project_id}/merge_requests/{number}"), cancel).await?;
            if native_id(&value, "id")? != *id || value["sha"].as_str() != Some(head) { return Err(ForgeError::Conflict("Merge request changed during conflict observation.".into())); }
            conflict = value["has_conflicts"].as_bool();
        }
        if let Some(conflict) = conflict {
            facts.push(fact(&["conflict", head], &[if conflict { "conflict" } else { "clear" }], EventClass::ReviewConflict, AuthorRole::System, conflict));
        } else {
            return Err(ForgeError::Conflict("Review mergeability is not yet known; retain the previous watch frontier.".into()));
        }
    }
    if classes.contains(&ReviewWatchClass::Checks) {
        let observation = crate::forge_ci::read(client, context, &ForgeCiRequest {
            selection: ForgeCiSelection { review: Some(handle.clone()), ..Default::default() },
            include_retried: false, offline: false,
        }, cancel).await?;
        facts.extend(check_facts(&observation, head)?);
    }
    if classes.contains(&ReviewWatchClass::Review) || classes.contains(&ReviewWatchClass::Comment) {
        let resolved = crate::origins::resolve_repository(client, crate::origins::RepositorySelector::Stable(context.repository.id.clone()), cancel).await?;
        if resolved.repository.repository != context.repository { return Err(input("Watch repository changed.")); }
        let base = match &context.repository.id {
            StableRepositoryId::Github { .. } => {
                let (owner, name) = resolved.repository.path.split_once('/').filter(|(_, name)| !name.contains('/')).ok_or_else(|| input("Invalid native repository path."))?;
                format!("repos/{}/{}", encode(owner), encode(name))
            },
            StableRepositoryId::Gitlab { project_id } => format!("projects/{project_id}"),
        };
        let number = match &handle.resource {
            ForgeResourceId::Github { number: Some(number), .. } | ForgeResourceId::Gitlab { number: Some(number), .. } => number,
            _ => return Err(input("Review has no native number.")),
        };
        let mut roles = BTreeMap::new();
        if classes.contains(&ReviewWatchClass::Review) {
            review_facts(client, &base, number, head, &mut roles, &mut facts, allowlist, cancel).await?;
        }
        if classes.contains(&ReviewWatchClass::Comment) {
            comment_facts(client, context, handle, &base, &mut roles, &mut facts, allowlist, cancel).await?;
            if client.origin().provider == ForgeKind::Github {
                conversation_facts(client, &base, number, &mut roles, &mut facts, allowlist, cancel).await?;
            }
        }
    }
    let after = review_resource(client, context, handle, cancel).await?;
    if before.head_sha != after.head_sha || before.updated_ms != after.updated_ms || lifecycle(&before) != lifecycle(&after) {
        return Err(ForgeError::Conflict("Review changed during the watch observation.".into()));
    }
    if facts.len() > MAX_FACTS { return Err(failed("Review watch exceeded its bounded frontier.")); }
    facts.sort_by(|a, b| a.key.cmp(&b.key));
    if facts.windows(2).any(|pair| pair[0].key == pair[1].key) { return Err(failed("Review watch returned duplicate native identities.")); }
    Ok(ReviewWatchObservation { facts, terminal: false })
}

fn attention(status: &str, conclusion: Option<&str>) -> bool {
    matches!(conclusion.unwrap_or(status), "failure" | "failed" | "error" | "timed_out" | "action_required" | "manual" | "blocked" | "canceled" | "cancelled")
}

/// Stable native identities, not names or text, form the frontier. Successful and
/// pending observations are retained silently so a later failure can wake again.
pub fn check_facts(observation: &ForgeCiObservation, head: &str) -> Result<Vec<WatchFact>> {
    if !observation.complete || observation.review_head_sha.as_deref() != Some(head) {
        return Err(failed("Review checks are incomplete or belong to an obsolete head."));
    }
    let run_sha = observation.selected_run.as_ref().map(|run| run.sha.as_str())
        .or(observation.selection.sha.as_deref()).unwrap_or(head);
    let mut facts = Vec::new();
    for check in &observation.checks {
        let expected_sha = if check.kind == ForgeCiCheckKind::ExternalStatus { head } else { run_sha };
        if check.sha != expected_sha { return Err(input("Check belongs to a different commit.")); }
        // GitLab exposes jobs again as commit statuses. Keep allow-failure and
        // retry semantics from the typed job rather than waking through its alias.
        let suppressed_job = check.ci_job == Some(true) && observation.jobs.iter().any(|job| {
            matches!(&job.handle.resource, ForgeResourceId::Gitlab { id, .. } if id == &check.id)
                && (job.allow_failure || job.retried)
        });
        let kind = match check.kind { ForgeCiCheckKind::CheckRun => "check_run", ForgeCiCheckKind::CommitStatus => "commit_status", ForgeCiCheckKind::ExternalStatus => "external_status" };
        facts.push(fact(&["check", head, kind, &check.id], &[&check.status, check.conclusion.as_deref().unwrap_or(""), if suppressed_job { "suppressed" } else { "current" }], EventClass::CiState, AuthorRole::System, !suppressed_job && attention(&check.status, check.conclusion.as_deref())));
    }
    if let Some(run) = &observation.selected_run {
        if run.attempt != run.latest_attempt { return Err(input("Watch cannot observe an older CI attempt.")); }
        for job in observation.jobs.iter().chain(observation.bridges.iter().map(|bridge| &bridge.job)) {
            if job.retried || !job.run.same_resource(&run.handle) || job.attempt != run.attempt { continue; }
            let identity = serde_json::to_string(&job.handle.resource).map_err(|_| failed("Invalid native job identity."))?;
            facts.push(fact(&["job", head, &identity], &[&job.status, job.conclusion.as_deref().unwrap_or(""), if job.allow_failure { "allowed_failure" } else { "required_failure" }], EventClass::CiState, AuthorRole::System, !job.allow_failure && attention(&job.status, job.conclusion.as_deref())));
        }
    }
    Ok(facts)
}

async fn review_facts(client: &(impl ForgeRequester + ?Sized), base: &str, number: &str, head: &str, roles: &mut BTreeMap<String, AuthorRole>, facts: &mut Vec<WatchFact>, allowlist: &[String], cancel: &CancellationToken) -> Result<()> {
    if client.origin().provider == ForgeKind::Github {
        for page in 1..=4 {
            let result = request_rest_page::<Value>(client, ApiRequest::get(format!("{base}/pulls/{number}/reviews")), "", page, 50, cancel).await?;
            if result.truncated || (page == 4 && result.next_page.is_some()) { return Err(failed("Review decisions exceeded their bounded read limit.")); }
            for value in result.items {
                if value["commit_id"].as_str() != Some(head) { continue; }
                let state = value["state"].as_str().ok_or_else(|| failed("Review decision state is missing."))?;
                let id = native_id(&value, "id")?;
                let user = &value["user"];
                let author = ForgeUser { id: native_id(user, "id")?, login: user["login"].as_str().ok_or_else(|| failed("Review author is missing."))?.into(), display_name: None };
                let role = author_role(client, base, &author, roles, allowlist, cancel).await?;
                facts.push(fact(&["review", &id], &[state], EventClass::ReviewState, role, matches!(state, "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED")));
            }
            if result.next_page.is_none() { break; }
        }
    } else {
        let value = object(client, format!("{base}/merge_requests/{number}/approvals"), cancel).await?;
        let approvals = value["approved_by"].as_array().ok_or_else(|| failed("Merge request approvals are unavailable."))?;
        if approvals.len() > MAX_AUTHORS { return Err(failed("Merge request approvals exceeded their bounded read limit.")); }
        for approval in approvals {
            let user = &approval["user"];
            let author = ForgeUser { id: native_id(user, "id")?, login: user["username"].as_str().ok_or_else(|| failed("Approval author is missing."))?.into(), display_name: None };
            let role = author_role(client, base, &author, roles, allowlist, cancel).await?;
            facts.push(fact(&["approval", head, &author.id], &["approved"], EventClass::ReviewState, role, true));
        }
    }
    Ok(())
}

async fn comment_facts(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, handle: &ForgeResourceHandle, base: &str, roles: &mut BTreeMap<String, AuthorRole>, facts: &mut Vec<WatchFact>, allowlist: &[String], cancel: &CancellationToken) -> Result<()> {
    let mut cursor = None;
    for page in 1..=4 {
        let ForgeReviewData::Threads(result) = crate::reviews::read(client, context, &ForgeReviewRead::Threads { handle: handle.clone(), page, cursor }, cancel).await?
            else { return Err(failed("Review threads returned another observation.")); };
        if result.truncated || (page == 4 && result.next_page.is_some()) { return Err(failed("Review discussions exceeded their bounded read limit.")); }
        for thread in result.items {
            if thread.comments_truncated { return Err(failed("Review comments are incomplete.")); }
            for comment in thread.comments {
                let role = if let Some(author) = comment.author.as_ref() { author_role(client, base, author, roles, allowlist, cancel).await? } else { AuthorRole::Unknown };
                // Body is fingerprinted for edit detection and is never emitted in a wake.
                facts.push(fact(&["comment", &comment.id], &[&comment.body, if thread.resolved { "resolved" } else { "unresolved" }, if thread.outdated { "outdated" } else { "current" }], EventClass::Comment, role, !thread.resolved && !thread.outdated));
            }
        }
        if result.next_page.is_none() { break; }
        cursor = result.next_cursor;
    }
    Ok(())
}

async fn conversation_facts(client: &(impl ForgeRequester + ?Sized), base: &str, number: &str, roles: &mut BTreeMap<String, AuthorRole>, facts: &mut Vec<WatchFact>, allowlist: &[String], cancel: &CancellationToken) -> Result<()> {
    for page in 1..=4 {
        let result = request_rest_page::<Value>(client, ApiRequest::get(format!("{base}/issues/{number}/comments")), "", page, 50, cancel).await?;
        if result.truncated || (page == 4 && result.next_page.is_some()) { return Err(failed("Review conversation exceeded its bounded read limit.")); }
        for comment in result.items {
            let id = native_id(&comment, "id")?;
            let body = comment["body"].as_str().ok_or_else(|| failed("Review comment body is missing."))?;
            let user = &comment["user"];
            let role = if user.is_null() { AuthorRole::Unknown } else {
                let author = ForgeUser { id: native_id(user, "id")?, login: user["login"].as_str().ok_or_else(|| failed("Review comment author is missing."))?.into(), display_name: None };
                author_role(client, base, &author, roles, allowlist, cancel).await?
            };
            facts.push(fact(&["conversation", &id], &[body], EventClass::Comment, role, true));
        }
        if result.next_page.is_none() { break; }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
