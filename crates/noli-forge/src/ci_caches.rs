//! Repository-scoped cache reads and exact-ID deletion. GitLab runner caches are
//! not artifacts and its cache-index reset is not object deletion.
use noli_ui_api::*;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, resources, transport::{ApiRequest, ApiResponse, ForgeRequester, MutationMethod, request_rest_page}};

type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn invalid(message: &str) -> ForgeError { ForgeError::Input(message.into()) }
fn stale(message: &str) -> ForgeError { ForgeError::Conflict(message.into()) }
fn unsupported() -> ForgeError { ForgeError::Unsupported("GitLab exposes no native cache-object listing or exact-object deletion API. Clearing runner caches changes a cache index and does not delete stored objects; runner/storage administration is not performed by Noli.".into()) }
fn enc(value: &str) -> String { percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string() }
fn bounded(value: &str) -> bool { !value.is_empty() && value.len() <= 1024 && !value.chars().any(char::is_control) }
fn native(value: &str) -> bool { !value.starts_with('0') && value.bytes().all(|c| c.is_ascii_digit()) && value.parse::<u64>().is_ok_and(|n| n > 0) }

pub fn validate_selection(ctx: &ForgeCacheContext, cache: &ForgeCiCache) -> Result<()> {
    cache.repository.validate_for(ctx).map_err(invalid)?;
    let exact_repository = match (&ctx.repository.id, &cache.repository.resource) {
        (StableRepositoryId::Github { repository_id, node_id }, ForgeResourceId::Github { id, node_id: Some(actual), number: None }) => repository_id == id && node_id == actual,
        _ => false,
    };
    if cache.repository.kind != ForgeResourceKind::Repository || !exact_repository || !native(&cache.id)
        || !bounded(&cache.key) || !bounded(&cache.git_ref) || !bounded(&cache.version)
        || crate::parse_time_ms(&cache.created_at).is_none() {
        return Err(invalid("Cache selection requires its exact repository, native ID, key, ref, version and creation time."));
    }
    Ok(())
}

async fn root(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, cancel: &CancellationToken) -> Result<(String, ForgeResourceHandle)> {
    if ctx.repository.origin != client.origin().id || ctx.origin_revision != client.origin().revision
        || ctx.ca_policy != client.origin().ca_policy || ctx.repository.id.provider() != client.origin().provider {
        return Err(stale("Cache origin or trust context changed."));
    }
    if client.origin().provider != ForgeKind::Github { return Err(unsupported()); }
    let resolved = crate::origins::resolve_repository(client, crate::origins::RepositorySelector::Stable(ctx.repository.id.clone()), cancel).await?;
    if resolved.repository.repository != ctx.repository { return Err(stale("Cache repository changed.")); }
    let (owner, name) = resolved.repository.path.split_once('/').filter(|(_, name)| !name.contains('/')).ok_or_else(|| invalid("Invalid native repository path."))?;
    let path = format!("repos/{}/{}", enc(owner), enc(name));
    let StableRepositoryId::Github { repository_id, node_id } = &ctx.repository.id else { return Err(unsupported()); };
    let handle = resources::resource_handle(client.origin(), &ctx.account, &ctx.repository.id, ForgeResourceKind::Repository,
        ForgeResourceId::Github { id: repository_id.clone(), node_id: Some(node_id.clone()), number: None }, resolved.repository.web_url)?;
    Ok((path, handle))
}
fn decode(repository: &ForgeResourceHandle, value: &Value, ctx: &ForgeCacheContext) -> Result<ForgeCiCache> {
    let text = |name| value[name].as_str().map(str::to_owned).ok_or_else(|| invalid("Native cache response omitted a required field."));
    let cache = ForgeCiCache { repository: repository.clone(), id: value["id"].as_u64().filter(|id| *id > 0).ok_or_else(|| invalid("Native cache has no exact ID."))?.to_string(),
        key: text("key")?, git_ref: text("ref")?, version: text("version")?, created_at: text("created_at")?,
        size_in_bytes: value["size_in_bytes"].as_u64().ok_or_else(|| invalid("Native cache has no exact size."))? };
    validate_selection(ctx, &cache)?;
    Ok(cache)
}
async fn list(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, base: &str, repository: &ForgeResourceHandle,
    page: u32, key: Option<&str>, git_ref: Option<&str>, cancel: &CancellationToken) -> Result<ForgeCiCachesResponse> {
    let mut request = ApiRequest::get(format!("{base}/actions/caches"));
    for (name, value) in [("key", key), ("ref", git_ref)] {
        if let Some(value) = value {
            if !bounded(value) { return Err(invalid("Cache filters must be bounded nonempty strings.")); }
            request.query.push((name.into(), value.into()));
        }
    }
    request.query.extend([("sort".into(), "created_at".into()), ("direction".into(), "asc".into())]);
    let number = page;
    let page = request_rest_page::<Value>(client, request, "/actions_caches", number, 50, cancel).await?;
    let total = page.reported_total.ok_or_else(|| invalid("Native cache list omitted its total count."))?;
    let consumed = u64::from(number - 1) * 50 + page.items.len() as u64;
    if total < consumed || total > consumed && page.next_page.is_none() && !page.truncated {
        return Err(invalid("Native cache count and continuation disagree."));
    }
    let mut seen = std::collections::HashSet::with_capacity(page.items.len());
    let caches = page.items.iter().map(|value| {
        let cache = decode(repository, value, ctx)?;
        if !seen.insert(cache.id.clone()) { return Err(invalid("Native cache page repeated an object ID.")); }
        Ok(cache)
    }).collect::<Result<Vec<_>>>()?;
    Ok(ForgeCiCachesResponse::List { repository: repository.clone(), caches, total_count: total, next_page: page.next_page,
        incomplete: page.truncated || page.next_page.is_some() })
}
async fn exact(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, base: &str, repository: &ForgeResourceHandle,
    expected: &ForgeCiCache, cancel: &CancellationToken) -> Result<ForgeCiCache> {
    validate_selection(ctx, expected)?;
    resources::validate_handle(client.origin(), ctx, &expected.repository)?;
    if !repository.same_resource(&expected.repository) { return Err(stale("Cache repository selection changed.")); }
    let mut selected = None;
    let mut page = 1;
    let mut count = None;
    let mut seen = std::collections::HashSet::new();
    loop {
        let ForgeCiCachesResponse::List { caches, total_count, next_page, incomplete, .. } = list(client, ctx, base, repository, page, Some(&expected.key), Some(&expected.git_ref), cancel).await? else { unreachable!() };
        if total_count > 1000 { return Err(ForgeError::Unsupported("Cache selection exceeds the native collection bound.".into())); }
        if count.is_some_and(|count| count != total_count) { return Err(stale("Cache collection changed during selection. Refresh before deletion.")); }
        count = Some(total_count);
        for cache in caches {
            if !seen.insert(cache.id.clone()) { return Err(stale("Native cache collection repeated an object across pages.")); }
            if cache.id == expected.id {
                if selected.is_some() { return Err(stale("Cache ID is ambiguous in the native collection.")); }
                selected = Some(cache);
            }
        }
        if let Some(next) = next_page { page = next; }
        else {
            if incomplete { return Err(ForgeError::Unsupported("Cache selection cannot be established from an incomplete native collection.".into())); }
            if seen.len() as u64 != total_count { return Err(stale("Native cache collection omitted objects during selection.")); }
            break;
        }
    }
    let actual = selected.ok_or_else(|| stale("Selected cache is no longer present. Refresh before deletion."))?;
    // Access timestamps are deliberately excluded: reading a cache is not a new object.
    if actual.id != expected.id || actual.key != expected.key || actual.git_ref != expected.git_ref || actual.version != expected.version
        || actual.created_at != expected.created_at || actual.size_in_bytes != expected.size_in_bytes {
        return Err(stale("Selected cache identity or metadata changed. Refresh before deletion."));
    }
    Ok(actual)
}

pub async fn read(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, request: &ForgeCiCachesRequest, cancel: &CancellationToken) -> Result<ForgeCiCachesResponse> {
    let (base, repository) = root(client, ctx, cancel).await?;
    match request {
        ForgeCiCachesRequest::List { page, key, git_ref } => list(client, ctx, &base, &repository, *page, key.as_deref(), git_ref.as_deref(), cancel).await,
        ForgeCiCachesRequest::Detail { cache } => Ok(ForgeCiCachesResponse::Detail { cache: exact(client, ctx, &base, &repository, cache, cancel).await? }),
    }
}

/// Read-only preparation runs before approval and again after transport admission.
/// The only destructive endpoint is DELETE by immutable native cache ID.
pub async fn prepare_delete(client: &(impl ForgeRequester + ?Sized), ctx: &ForgeCacheContext, target: &ForgeResourceHandle,
    cache: &ForgeCiCache, cancel: &CancellationToken) -> Result<ApiRequest> {
    if client.origin().provider != ForgeKind::Github { return Err(unsupported()); }
    validate_selection(ctx, cache)?;
    resources::validate_handle(client.origin(), ctx, target)?;
    if !target.same_resource(&cache.repository) { return Err(invalid("Cache deletion target differs from its selected repository.")); }
    let (base, repository) = root(client, ctx, cancel).await?;
    let mut request = ApiRequest::get(base.clone()); request.max_bytes = 1024 * 1024;
    let response = client.request(request, cancel).await?;
    if response.status != 200 { return Err(stale("Cache permission check needs a complete native repository response.")); }
    let value: Value = response.json()?;
    if value["id"].as_u64().map(|id| id.to_string()).as_deref() != Some(ctx.repository.id.provider_id())
        || value["node_id"].as_str() != match &ctx.repository.id { StableRepositoryId::Github { node_id, .. } => Some(node_id.as_str()), _ => None } {
        return Err(stale("Cache repository identity changed during permission inspection."));
    }
    if value["permissions"]["push"].as_bool() != Some(true) {
        return Err(ForgeError::PermissionDenied("Native repository did not confirm cache write access for this account.".into()));
    }
    exact(client, ctx, &base, &repository, cache, cancel).await?;
    Ok(ApiRequest::mutation(MutationMethod::Delete, format!("{base}/actions/caches/{}", cache.id), None))
}

pub fn receipt(origin: &ForgeOrigin, ctx: &ForgeCacheContext, cache: &ForgeCiCache, response: &ApiResponse) -> Result<ForgeCiActionEvidence> {
    validate_selection(ctx, cache)?;
    resources::validate_handle(origin, ctx, &cache.repository)?;
    if origin.provider != ForgeKind::Github || response.status != 204 || response.truncation.is_some() {
        return Err(ForgeError::UnknownOutcome("Cache deletion has no exact native 204 receipt. It will not be replayed.".into()));
    }
    Ok(ForgeCiActionEvidence::CacheDeleted { cache: cache.clone() })
}
