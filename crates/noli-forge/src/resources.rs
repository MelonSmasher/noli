//! Handle validation for native reads and model/UI consumers. A URL is never an API target.

use noli_ui_api::{ForgeAccountId, ForgeAccountPermission, ForgeCacheContext,
    ForgeFeatureSupport, ForgeKind, ForgeOrigin, ForgeResource, ForgeResourceAccess,
    ForgeResourceFeature, ForgeResourceHandle, ForgeResourceId,
    ForgeResourceKind, StableRepositoryId};
use crate::ForgeError;

fn input(message: &str) -> ForgeError { ForgeError::Input(message.to_owned()) }

/// Feature support is separate from permissions. Unknown is never treated as allowed.
pub fn require_feature(provider: ForgeKind, access: &ForgeResourceAccess) -> Result<(), ForgeError> {
    if matches!((provider, access.feature),
        (ForgeKind::Gitlab, ForgeResourceFeature::GithubProjectFields | ForgeResourceFeature::GithubDraftRelease)
        | (ForgeKind::Github, ForgeResourceFeature::GitlabBoardLists | ForgeResourceFeature::GitlabConfidentialIssue)) {
        return Err(ForgeError::Unsupported("This feature belongs to the other forge provider.".into()));
    }
    match &access.support {
        ForgeFeatureSupport::Supported => {},
        ForgeFeatureSupport::Unsupported { reason } => return Err(ForgeError::Unsupported(reason.clone())),
        ForgeFeatureSupport::Unknown { .. } => return Err(ForgeError::Unsupported("Feature support has not been confirmed for this deployment.".into())),
    }
    match &access.permission {
        ForgeAccountPermission::Allowed => Ok(()),
        ForgeAccountPermission::Denied { reason } => Err(ForgeError::PermissionDenied(reason.clone())),
        ForgeAccountPermission::Unknown { .. } => Err(ForgeError::PermissionDenied("Acting account permission has not been confirmed.".into())),
    }
}

pub fn validate_handle(origin: &ForgeOrigin, context: &ForgeCacheContext, handle: &ForgeResourceHandle) -> Result<(), ForgeError> {
    crate::origins::validate_origin(origin)?;
    if context.repository.origin != origin.id || context.repository.id.provider() != origin.provider
        || context.origin_revision != origin.revision || context.ca_policy != origin.ca_policy {
        return Err(input("Resource context does not match the current deployment and trust policy."));
    }
    handle.validate_for(context).map_err(input)
}

pub fn validate_resource(origin: &ForgeOrigin, context: &ForgeCacheContext, resource: &ForgeResource) -> Result<(), ForgeError> {
    validate_handle(origin, context, &resource.handle)?;
    resource.validate_for(context).map_err(input)
}

/// Construct handles only from provider-returned identity, never by parsing user URL authority.
pub fn resource_handle(origin: &ForgeOrigin, account: &ForgeAccountId, repository: &StableRepositoryId,
    kind: ForgeResourceKind, resource: ForgeResourceId, canonical_web_url: String) -> Result<ForgeResourceHandle, ForgeError> {
    let handle = ForgeResourceHandle { origin: origin.id.clone(), account: account.clone(), repository: repository.clone(), kind, resource, web_url: canonical_web_url };
    let context = ForgeCacheContext { repository: handle.repository_ref(), account: account.clone(), authorization_generation: 1,
        binding_generation: None, origin_revision: origin.revision, ca_policy: origin.ca_policy.clone() };
    validate_handle(origin, &context, &handle)?;
    Ok(handle)
}

/// Native readers return observations; only the actor/context-fenced cache can confirm freshness.
#[derive(Debug)]
pub enum ResourceFetch {
    Modified { resource: ForgeResource, validators: noli_ui_api::ForgeValidators, fetched_ms: i64 },
    NotModified { checked_ms: i64 },
}

fn observed_ms() -> Result<i64, ForgeError> {
    let elapsed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| ForgeError::Failed("System clock predates the Unix epoch.".into()))?;
    i64::try_from(elapsed.as_millis()).map_err(|_| ForgeError::Failed("System clock is out of range.".into()))
}
fn timestamp(value: &str) -> Result<i64, ForgeError> {
    crate::parse_time_ms(value).ok_or_else(|| ForgeError::Failed("Forge returned an invalid resource timestamp.".into()))
}
fn optional_timestamp(value: Option<&str>) -> Result<Option<i64>, ForgeError> { value.map(timestamp).transpose() }

#[derive(serde::Deserialize)]
struct GithubUser { id: u64, login: String, name: Option<String> }
impl From<GithubUser> for noli_ui_api::ForgeUser {
    fn from(value: GithubUser) -> Self { Self { id: value.id.to_string(), login: value.login, display_name: value.name } }
}
#[derive(serde::Deserialize)]
struct GitlabUser { id: u64, username: String, name: Option<String> }
impl From<GitlabUser> for noli_ui_api::ForgeUser {
    fn from(value: GitlabUser) -> Self { Self { id: value.id.to_string(), login: value.username, display_name: value.name } }
}
#[derive(serde::Deserialize)]
struct GithubRepositoryId { id: u64, node_id: String }
impl GithubRepositoryId {
    fn repository_ref(self, origin: &ForgeOrigin) -> noli_ui_api::ForgeRepositoryRef {
        noli_ui_api::ForgeRepositoryRef { origin: origin.id.clone(), id: StableRepositoryId::Github { repository_id: self.id.to_string(), node_id: self.node_id } }
    }
}
#[derive(serde::Deserialize)]
struct GithubReviewRef {
    #[serde(rename = "ref")]
    git_ref: String,
    sha: String,
    repo: Option<GithubRepositoryId>,
}
#[derive(serde::Deserialize)]
struct GithubAutoMerge {
    enabled_by: GithubUser, merge_method: noli_ui_api::GithubMergeMethod,
    commit_title: String, commit_message: String,
}
#[derive(serde::Deserialize)]
struct GithubPull {
    id: u64, node_id: String, number: u64, html_url: String, title: String, body: Option<String>,
    user: Option<GithubUser>, state: noli_ui_api::GithubReviewState, draft: bool,
    head: GithubReviewRef, base: GithubReviewRef, merged: bool,
    merge_commit_sha: Option<String>, mergeable: Option<bool>, auto_merge: Option<GithubAutoMerge>,
    created_at: String, updated_at: String, merged_at: Option<String>, closed_at: Option<String>,
}
#[derive(serde::Deserialize)]
struct GitlabMerge {
    id: u64, iid: u64, target_project_id: u64, source_project_id: Option<u64>,
    web_url: String, title: String, description: Option<String>, author: GitlabUser,
    source_branch: String, target_branch: String, sha: Option<String>, draft: bool,
    state: noli_ui_api::GitlabReviewState, detailed_merge_status: String,
    merge_commit_sha: Option<String>, squash_commit_sha: Option<String>,
    blocking_discussions_resolved: bool, should_remove_source_branch: Option<bool>,
    merge_when_pipeline_succeeds: bool,
    created_at: String, updated_at: String, merged_at: Option<String>, closed_at: Option<String>,
}

async fn review_request(
    client: &(impl crate::transport::ForgeRequester + ?Sized), context: &ForgeCacheContext,
    number: &str, validators: &noli_ui_api::ForgeValidators, cancel: &tokio_util::sync::CancellationToken,
) -> Result<crate::transport::ApiResponse, ForgeError> {
    let origin = client.origin();
    crate::origins::validate_origin(origin)?;
    if context.repository.origin != origin.id || context.repository.id.provider() != origin.provider
        || context.origin_revision != origin.revision || context.ca_policy != origin.ca_policy {
        return Err(input("Review request does not match its authorized deployment context."));
    }
    if number.is_empty() || number.len() > 40 || number.starts_with('0') || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err(input("Review numbers must be positive decimal strings."));
    }
    let path = match &context.repository.id {
        StableRepositoryId::Gitlab { project_id } => format!("projects/{project_id}/merge_requests/{number}"),
        StableRepositoryId::Github { .. } => {
            let resolved = crate::origins::resolve_repository(client, crate::origins::RepositorySelector::Stable(context.repository.id.clone()), cancel).await?;
            if resolved.repository.repository != context.repository { return Err(input("Repository resolution changed the stable review target.")); }
            let (owner, repository) = resolved.repository.path.split_once('/').filter(|(_, r)| !r.contains('/'))
                .ok_or_else(|| input("Invalid native GitHub repository path."))?;
            format!("repos/{}/{}/pulls/{number}",
                percent_encoding::utf8_percent_encode(owner, percent_encoding::NON_ALPHANUMERIC),
                percent_encoding::utf8_percent_encode(repository, percent_encoding::NON_ALPHANUMERIC))
        },
    };
    let mut request = crate::transport::ApiRequest::get(path);
    request.max_bytes = 1024 * 1024;
    request.validators = crate::transport::Validators { etag: validators.etag.clone(), last_modified: validators.last_modified.clone() };
    client.request(request, cancel).await
}

fn review_body(origin: &ForgeOrigin, context: &ForgeCacheContext, number: &str, response: &crate::transport::ApiResponse) -> Result<ForgeResource, ForgeError> {
    use noli_ui_api::{ForgeExtension, ForgeResourceData, ForgeRepositoryRef, ReviewResource};
    let resource = match origin.provider {
        ForgeKind::Github => {
            let value: GithubPull = response.json()?;
            if value.number.to_string() != number || value.base.repo.map(|r| r.repository_ref(origin)).as_ref() != Some(&context.repository) {
                return Err(input("Native pull request returned another repository or number."));
            }
            let handle = resource_handle(origin, &context.account, &context.repository.id, ForgeResourceKind::Review,
                ForgeResourceId::Github { id: value.id.to_string(), node_id: Some(value.node_id.clone()), number: Some(value.number.to_string()) }, value.html_url)?;
            ForgeResource { handle, data: ForgeResourceData::Review(ReviewResource {
                title: value.title, body: value.body, author: value.user.map(Into::into),
                head_repository: value.head.repo.map(|r| r.repository_ref(origin)), head_ref: value.head.git_ref,
                head_sha: Some(value.head.sha), target_ref: value.base.git_ref, draft: value.draft,
                created_ms: timestamp(&value.created_at)?, updated_ms: timestamp(&value.updated_at)?,
                extension: ForgeExtension::Github(noli_ui_api::GithubReview { node_id: value.node_id, state: value.state,
                    merged: value.merged, merge_commit_sha: value.merge_commit_sha, mergeable: value.mergeable,
                    // The REST pull endpoint does not expose GraphQL's reviewDecision.
                    review_decision: None, auto_merge: value.auto_merge.map(|v| noli_ui_api::GithubAutoMerge {
                        enabled_by: v.enabled_by.into(), merge_method: v.merge_method, commit_title: v.commit_title, commit_message: v.commit_message }),
                    merged_ms: optional_timestamp(value.merged_at.as_deref())?, closed_ms: optional_timestamp(value.closed_at.as_deref())?,
                }),
            }) }
        },
        ForgeKind::Gitlab => {
            let value: GitlabMerge = response.json()?;
            if value.iid.to_string() != number || value.target_project_id.to_string() != context.repository.id.provider_id() {
                return Err(input("Native merge request returned another project or number."));
            }
            let handle = resource_handle(origin, &context.account, &context.repository.id, ForgeResourceKind::Review,
                ForgeResourceId::Gitlab { id: value.id.to_string(), number: Some(value.iid.to_string()) }, value.web_url)?;
            ForgeResource { handle, data: ForgeResourceData::Review(ReviewResource {
                title: value.title, body: value.description, author: Some(value.author.into()),
                head_repository: value.source_project_id.map(|id| ForgeRepositoryRef { origin: origin.id.clone(), id: StableRepositoryId::Gitlab { project_id: id.to_string() } }),
                head_ref: value.source_branch, head_sha: value.sha, target_ref: value.target_branch, draft: value.draft,
                created_ms: timestamp(&value.created_at)?, updated_ms: timestamp(&value.updated_at)?,
                extension: ForgeExtension::Gitlab(noli_ui_api::GitlabReview { state: value.state, detailed_merge_status: value.detailed_merge_status,
                    merge_commit_sha: value.merge_commit_sha, squash_commit_sha: value.squash_commit_sha,
                    blocking_discussions_resolved: value.blocking_discussions_resolved, remove_source_branch: value.should_remove_source_branch,
                    merge_when_pipeline_succeeds: value.merge_when_pipeline_succeeds,
                    merged_ms: optional_timestamp(value.merged_at.as_deref())?, closed_ms: optional_timestamp(value.closed_at.as_deref())?,
                }),
            }) }
        },
    };
    validate_resource(origin, context, &resource)?;
    Ok(resource)
}

/// Resolve a review number only in the explicitly authorized stable repository.
pub async fn resolve_review(client: &(impl crate::transport::ForgeRequester + ?Sized), context: &ForgeCacheContext,
    number: &str, cancel: &tokio_util::sync::CancellationToken) -> Result<ResourceFetch, ForgeError> {
    let response = review_request(client, context, number, &noli_ui_api::ForgeValidators::default(), cancel).await?;
    if response.status != 200 { return Err(ForgeError::Failed("Review resolution requires a complete200 response.".into())); }
    let resource = review_body(client.origin(), context, number, &response)?;
    Ok(ResourceFetch::Modified { resource, validators: noli_ui_api::ForgeValidators { etag: response.validators.etag, last_modified: response.validators.last_modified }, fetched_ms: observed_ms()? })
}

/// Reads use provider IDs and numbers, never the handle's display URL as API authority.
pub async fn read_review(client: &(impl crate::transport::ForgeRequester + ?Sized), context: &ForgeCacheContext,
    handle: &ForgeResourceHandle, validators: &noli_ui_api::ForgeValidators,
    cancel: &tokio_util::sync::CancellationToken) -> Result<ResourceFetch, ForgeError> {
    validate_handle(client.origin(), context, handle)?;
    if handle.kind != ForgeResourceKind::Review { return Err(ForgeError::Unsupported("This native reader accepts pull/merge request handles only.".into())); }
    let number = match &handle.resource {
        ForgeResourceId::Github { number: Some(n), .. } | ForgeResourceId::Gitlab { number: Some(n), .. } => n,
        _ => return Err(input("Review handle has no native review number.")),
    };
    let response = review_request(client, context, number, validators, cancel).await?;
    if response.status == 304 {
        if validators.etag.is_none() && validators.last_modified.is_none() { return Err(input("Unsolicited304 response has no conditional body.")); }
        return Ok(ResourceFetch::NotModified { checked_ms: observed_ms()? });
    }
    if response.status != 200 { return Err(ForgeError::Failed("Review read requires a complete200 or conditional304 response.".into())); }
    let resource = review_body(client.origin(), context, number, &response)?;
    if !resource.handle.same_resource(handle) { return Err(input("Native review provider identity changed.")); }
    Ok(ResourceFetch::Modified { resource, validators: noli_ui_api::ForgeValidators { etag: response.validators.etag, last_modified: response.validators.last_modified }, fetched_ms: observed_ms()? })
}

/// This URI carries a handle, not API authority. The receiving thread reauthorizes it.
pub fn resource_link(context: &ForgeCacheContext, handle: &ForgeResourceHandle) -> Result<String, ForgeError> {
    handle.validate_for(context).map_err(input)?;
    let payload = serde_json::to_string(handle).map_err(|_| input("Resource handle cannot be encoded."))?;
    if payload.len() > 16 * 1024 { return Err(input("Resource handle exceeds the action link limit.")); }
    let query = url::form_urlencoded::Serializer::new(String::new()).append_pair("handle", &payload).finish();
    Ok(format!("noli-forge:resource?{query}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_support_and_account_permission_are_not_interchangeable() {
        let mut access = ForgeResourceAccess { feature: ForgeResourceFeature::GithubProjectFields,
            support: ForgeFeatureSupport::Supported, permission: ForgeAccountPermission::Allowed };
        assert!(matches!(require_feature(ForgeKind::Gitlab, &access), Err(ForgeError::Unsupported(_))));
        assert!(require_feature(ForgeKind::Github, &access).is_ok());
        access.permission = ForgeAccountPermission::Denied { reason: "Projects permission missing".into() };
        assert!(matches!(require_feature(ForgeKind::Github, &access), Err(ForgeError::PermissionDenied(_))));
        access.support = ForgeFeatureSupport::Unknown { reason: "Not probed".into() };
        assert!(matches!(require_feature(ForgeKind::Github, &access), Err(ForgeError::Unsupported(_))));
    }

    fn response(value: serde_json::Value) -> crate::transport::ApiResponse {
        crate::transport::ApiResponse { status: 200, headers: reqwest::header::HeaderMap::new(),
            body: crate::transport::ApiBody::Bytes(serde_json::to_vec(&value).expect("fixture JSON")),
            validators: crate::transport::Validators::default(), truncation: None }
    }

    #[test]
    fn native_merge_preserves_large_ids_nulls_and_fails_unknown_or_mismatched_data() {
        let origin = crate::origins::default_origin(ForgeKind::Gitlab, "https://git.example").expect("origin");
        let context = ForgeCacheContext { repository: noli_ui_api::ForgeRepositoryRef { origin: origin.id.clone(),
            id: StableRepositoryId::Gitlab { project_id: "9007199254740993".into() } },
            account: ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()), authorization_generation: 1,
            binding_generation: Some(1), origin_revision: origin.revision, ca_policy: None };
        let mut value = serde_json::json!({"id":9007199254740997u64,"iid":17,"target_project_id":9007199254740993u64,
            "source_project_id":null,"web_url":"https://git.example/group/project/-/merge_requests/17",
            "title":"Review","description":null,"author":{"id":9007199254740999u64,"username":"actor","name":null},
            "source_branch":"feature","target_branch":"main","sha":null,"draft":true,"state":"opened",
            "detailed_merge_status":"checking","merge_commit_sha":null,"squash_commit_sha":null,
            "blocking_discussions_resolved":false,"should_remove_source_branch":null,"merge_when_pipeline_succeeds":false,
            "created_at":"2026-10-11T10:00:00Z","updated_at":"2026-10-11T11:00:00Z","merged_at":null,"closed_at":null});
        let resource = review_body(&origin, &context, "17", &response(value.clone())).expect("typed review");
        assert!(matches!(&resource.handle.resource, ForgeResourceId::Gitlab { id, number: Some(number) } if id == "9007199254740997" && number == "17"));
        let link = resource_link(&context, &resource.handle).expect("handle action");
        let uri = url::Url::parse(&link).expect("action URI");
        assert_eq!(uri.scheme(), "noli-forge");
        assert_eq!(uri.path(), "resource");
        let payload = uri.query_pairs().find(|(key, _)| key == "handle").expect("handle payload").1;
        let decoded: ForgeResourceHandle = serde_json::from_str(&payload).expect("typed handle");
        assert_eq!(decoded, resource.handle);
        let mut wrong_actor = decoded; wrong_actor.account = ForgeAccountId("019a12a0-0000-7000-8000-000000000002".into());
        assert!(resource_link(&context, &wrong_actor).is_err());
        let noli_ui_api::ForgeResourceData::Review(review) = resource.data else { panic!("review body"); };
        assert_eq!(review.body, None); assert_eq!(review.head_repository, None); assert_eq!(review.head_sha, None);
        assert_eq!(review.author.expect("author").id, "9007199254740999");
        value["state"] = "invented".into();
        assert!(review_body(&origin, &context, "17", &response(value.clone())).is_err());
        value["state"] = "opened".into(); value["target_project_id"] = 7.into();
        assert!(review_body(&origin, &context, "17", &response(value)).is_err());
    }

    #[test]
    fn native_pull_retains_deleted_fork_and_unknown_mergeability() {
        let origin = crate::origins::default_origin(ForgeKind::Github, "https://github.example").expect("origin");
        let context = ForgeCacheContext { repository: noli_ui_api::ForgeRepositoryRef { origin: origin.id.clone(),
            id: StableRepositoryId::Github { repository_id: "9007199254740993".into(), node_id: "repository-node".into() } },
            account: ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()), authorization_generation: 1,
            binding_generation: Some(1), origin_revision: origin.revision, ca_policy: None };
        let mut value = serde_json::json!({"id":9007199254740997u64,"node_id":"review-node","number":17,
            "html_url":"https://github.example/group/project/pull/17","title":"Review","body":null,"user":null,
            "state":"open","draft":true,"head":{"ref":"topic","sha":"native-head","repo":null},
            "base":{"ref":"main","sha":"native-base","repo":{"id":9007199254740993u64,"node_id":"repository-node"}},
            "merged":false,"merge_commit_sha":null,"mergeable":null,
            "auto_merge":{"enabled_by":{"id":9007199254740999u64,"login":"actor","name":null},"merge_method":"squash","commit_title":"Native title","commit_message":"Native message"},
            "created_at":"2026-10-11T10:00:00Z","updated_at":"2026-10-11T11:00:00Z","merged_at":null,"closed_at":null});
        let resource = review_body(&origin, &context, "17", &response(value.clone())).expect("typed pull");
        let noli_ui_api::ForgeResourceData::Review(review) = resource.data else { panic!("review body"); };
        assert_eq!(review.head_repository, None); assert_eq!(review.author, None); assert_eq!(review.body, None);
        assert_eq!(review.head_sha.as_deref(), Some("native-head"));
        let noli_ui_api::ForgeExtension::Github(extension) = review.extension else { panic!("GitHub extension"); };
        assert_eq!(extension.mergeable, None);
        let automatic = extension.auto_merge.expect("native automatic merge configuration");
        assert_eq!(automatic.enabled_by.id, "9007199254740999");
        assert_eq!(automatic.merge_method, noli_ui_api::GithubMergeMethod::Squash);
        assert_eq!(automatic.commit_message, "Native message");
        value["base"]["repo"]["node_id"] = "another-repository-node".into();
        assert!(review_body(&origin, &context, "17", &response(value)).is_err());
    }
}
