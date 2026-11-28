//! Pull/merge requests: discovery by branch, reading one by number, manual
//! references, refresh schedule and per-host rate-limit backoff.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use noli_ui_api::{
    ChangeLinkSource, ChangeRequest, ChangeRequestState, ForgeCacheContext, ForgeKind, RepositoryIdentity,
    ForgeResourceHandle, ForgeResourceId, ForgeResourceKind,
};
use parking_lot::Mutex;
use serde::Deserialize;

use crate::ForgeError;
use crate::identity::parse_remote_url;
use crate::lookup::{encode_component, require_host};
use crate::remote::Backoff;
use crate::transport::{ApiRequest, ForgeRequester, Priority, request_rest_page};
use tokio_util::sync::CancellationToken;

/// Identifies one change request across refreshes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ChangeKey {
    pub forge: ForgeKind,
    /// Lowercased.
    pub host: String,
    /// Provider path, as the provider spells it.
    pub repository: String,
    pub number: u64,
}


impl ChangeKey {
    pub fn of(change: &ChangeRequest) -> Self {
        Self {
            forge: change.forge,
            host: change.host.to_ascii_lowercase(),
            repository: change.repository.clone(),
            number: change.number,
        }
    }

    pub fn matches(&self, change: &ChangeRequest) -> bool {
        self.forge == change.forge
            && self.number == change.number
            && self.host.eq_ignore_ascii_case(&change.host)
            && self.repository.eq_ignore_ascii_case(&change.repository)
    }
}

/// A manual link reference, resolved to a key.
pub type ChangeRef = ChangeKey;

/// Milliseconds since the epoch from an RFC 3339 timestamp with an offset.
pub fn parse_time_ms(text: &str) -> Option<i64> {
    let ts: jiff::Timestamp = text.trim().parse().ok()?;
    let ms = ts.as_millisecond();
    (ms > 0).then_some(ms)
}

/// Provider preconditions compare full-precision instants, not offset spelling or rounded display time.
/// Malformed timestamps never satisfy a precondition, even when their text is identical.
pub(crate) fn same_timestamp(left: &str, right: &str) -> bool {
    match (left.trim().parse::<jiff::Timestamp>(), right.trim().parse::<jiff::Timestamp>()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Resolves a pasted PR/MR URL, or a number (`12`, `#12`, `!12`) in the
/// thread's own repository.
pub fn parse_change_reference(
    reference: &str,
    own: Option<&RepositoryIdentity>,
) -> Result<ChangeRef, ForgeError> {
    let reference = reference.trim();
    let bare = reference.trim_start_matches(['#', '!']);
    if let Ok(number) = bare.parse::<u64>() {
        if number == 0 { return Err(ForgeError::Input("Review numbers must be positive.".into())); }
        let own = own.ok_or_else(|| {
            ForgeError::Input("This thread's project has no repository; paste the full URL.".into())
        })?;
        let forge = own.forge.ok_or_else(|| {
            ForgeError::Input(
                "This repository's provider isn't supported; paste the full URL.".into(),
            )
        })?;
        let (host, repository) = change_context(forge, &own.host, &own.path)?;
        return Ok(ChangeKey {
            forge,
            host,
            repository,
            number,
        });
    }
    let invalid = || ForgeError::Input("Paste a pull or merge request URL, or its number.".into());
    if !reference.starts_with("http://") && !reference.starts_with("https://") {
        return Err(invalid());
    }
    let loc = parse_remote_url(reference).ok_or_else(invalid)?;
    let parts: Vec<&str> = loc.path.split('/').collect();
    let number = |s: &str| s.parse::<u64>().ok().filter(|number| *number > 0).ok_or_else(invalid);
    let (forge, repository, n) = if let Some(i) = parts.iter().position(|p| *p == "-")
        && parts.get(i + 1) == Some(&"merge_requests")
    {
        (
            ForgeKind::Gitlab,
            parts[..i].join("/"),
            number(parts.get(i + 2).ok_or_else(invalid)?)?,
        )
    } else if let Some(i) = parts.iter().rposition(|part| *part == "pull") && i >= 2 {
        (ForgeKind::Github, parts[..i].join("/"), number(parts.get(i + 1).ok_or_else(invalid)?)?)
    } else {
        return Err(invalid());
    };
    if repository.is_empty() {
        return Err(invalid());
    }
    let (host, repository) = change_context(forge, &loc.host, &repository)?;
    let repository = own.filter(|own| own.forge == Some(forge) && own.host.eq_ignore_ascii_case(&host)
        && own.web_url.as_deref().and_then(parse_remote_url).is_some_and(|url| url.path.eq_ignore_ascii_case(&repository)))
        .map_or(repository, |own| own.path.clone());
    Ok(ChangeKey {
        forge,
        host,
        repository,
        number: n,
    })
}

fn change_context(
    forge: ForgeKind,
    host: &str,
    repository: &str,
) -> Result<(String, String), ForgeError> {
    require_host(forge, host)?;
    Ok((host.to_ascii_lowercase(), repository.to_owned()))
}

/// Open first, then by number, newest first.
pub fn sort_changes(changes: &mut [ChangeRequest]) {
    changes.sort_by(|a, b| {
        (b.state == ChangeRequestState::Open)
            .cmp(&(a.state == ChangeRequestState::Open))
            .then(b.number.cmp(&a.number))
    });
}

/// Reads only the explicitly authorized stable repository. No credentials or
/// provider are inferred from a remote URL.
fn review_endpoint(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext,
    identity: &RepositoryIdentity) -> Result<String, ForgeError> {
    let origin = client.origin();
    crate::origins::validate_origin(origin)?;
    if identity.repository_ref().as_ref() != Some(&context.repository)
        || context.repository.origin != origin.id || context.repository.id.provider() != origin.provider
        || identity.forge != Some(origin.provider) || context.origin_revision != origin.revision
        || context.ca_policy != origin.ca_policy {
        return Err(ForgeError::Auth("Connect the repository's current native acting account.".into()));
    }
    let web = identity.web_url.as_deref().ok_or_else(|| ForgeError::Input("Repository has no native web identity.".into()))?;
    if crate::origins::repository_path(origin, web)? != identity.path {
        return Err(ForgeError::Conflict("Repository path changed during native discovery.".into()));
    }
    Ok(match &context.repository.id {
        noli_ui_api::StableRepositoryId::Gitlab { project_id } => format!("projects/{}/merge_requests", encode_component(project_id)),
        noli_ui_api::StableRepositoryId::Github { .. } => {
            let (owner, repo) = identity.path.split_once('/').filter(|(_, repo)| !repo.contains('/'))
                .ok_or_else(|| ForgeError::Input("Invalid GitHub repository path.".into()))?;
            format!("repos/{}/{}/pulls", encode_component(owner), encode_component(repo))
        },
    })
}

pub async fn discover_changes(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext,
    identity: &RepositoryIdentity, branch: &str, now_ms: i64, cancel: &CancellationToken,
) -> Result<Vec<ChangeRequest>, ForgeError> {
    discover_changes_with_context(client, context, identity, identity, branch, now_ms, cancel).await
}

/// Complete exact-head discovery. A truncated listing cannot prove absence of
/// an open review and is never published or used for settlement.
pub async fn discover_changes_with_context(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext,
    identity: &RepositoryIdentity, head: &RepositoryIdentity, branch: &str, now_ms: i64,
    cancel: &CancellationToken,
) -> Result<Vec<ChangeRequest>, ForgeError> {
    let endpoint = review_endpoint(client, context, identity)?;
    let head_ref = head.repository_ref().filter(|head| head.origin == context.repository.origin
        && head.id.provider() == context.repository.id.provider())
        .ok_or_else(|| ForgeError::Input("Connect the review head on the same native deployment.".into()))?;
    if branch.is_empty() { return Err(ForgeError::Input("Review discovery requires an attached branch.".into())); }
    let mut request = ApiRequest::get(endpoint);
    request.priority = Priority::Watcher;
    request.query.push(("state".into(), "all".into()));
    match client.origin().provider {
        ForgeKind::Github => {
            let owner = head.path.split_once('/').map(|(owner, _)| owner)
                .ok_or_else(|| ForgeError::Input("Invalid review head repository.".into()))?;
            request.query.push(("head".into(), format!("{owner}:{branch}")));
        },
        ForgeKind::Gitlab => request.query.push(("source_branch".into(), branch.into())),
    }
    let mut found = Vec::new();
    let mut page = 1;
    loop {
        let response = request_rest_page::<serde_json::Value>(client, request.clone(), "", page, 50, cancel).await?;
        if response.truncated { return Err(ForgeError::Failed("Review discovery exceeded its complete pagination bound.".into())); }
        for value in response.items {
            let (change, source) = native_change(client, context, identity, value, now_ms)?;
            if source.as_deref() == Some(head_ref.id.provider_id()) && change.head_branch == branch { found.push(change); }
        }
        let Some(next) = response.next_page else { break; };
        page = next;
    }
    sort_changes(&mut found);
    if found.iter().any(|change| change.state == ChangeRequestState::Open) {
        found.retain(|change| change.state == ChangeRequestState::Open);
    } else { found.truncate(1); }
    Ok(found)
}

/// Reads one review under the same actor and repository context as discovery.
pub async fn fetch_change(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext,
    identity: &RepositoryIdentity, key: &ChangeKey, link: ChangeLinkSource, now_ms: i64,
    web_url: Option<&str>, cancel: &CancellationToken,
) -> Result<ChangeRequest, ForgeError> {
    let endpoint = review_endpoint(client, context, identity)?;
    if key.number == 0 || key.forge != client.origin().provider || !key.host.eq_ignore_ascii_case(&identity.host)
        || !key.repository.eq_ignore_ascii_case(&identity.path) {
        return Err(ForgeError::Input("Review does not belong to the authorized native repository.".into()));
    }
    if let Some(url) = web_url { validate_review_url(client, identity, key.number, url)?; }
    let response = client.request(ApiRequest::get(format!("{endpoint}/{}", key.number)), cancel).await?;
    if response.status != 200 { return Err(ForgeError::Failed("Review read requires a complete response.".into())); }
    let (mut change, _) = native_change(client, context, identity, response.json()?, now_ms)?;
    if change.number != key.number { return Err(ForgeError::Failed("Provider returned a different review.".into())); }
    change.link = link;
    Ok(change)
}

/// Find the exact provider object acknowledged by the durable creation journal.
/// GitLab's global ID is not its repository-local MR number.
/// Returns its canonical native handle from the same correlated provider object.
pub async fn fetch_created_change(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext,
    identity: &RepositoryIdentity, head: &RepositoryIdentity, record: &noli_ui_api::ForgeMutationRecord,
    now_ms: i64, cancel: &CancellationToken,
) -> Result<(ChangeRequest, ForgeResourceHandle), ForgeError> {
    use noli_ui_api::{ForgeMutationEvidence, ForgeMutationPayload, ForgeMutationState};
    let invalid = || ForgeError::Conflict("Created review evidence no longer identifies one exact native review.".into());
    let ForgeMutationPayload::CreateReview { head_repository, head_ref, base_ref, .. } = &record.identity.payload else { return Err(invalid()); };
    let Some(ForgeMutationEvidence::Text { native_id, author_id, marker, .. }) = &record.evidence else { return Err(invalid()); };
    if record.state != ForgeMutationState::Acknowledged || record.identity.context != *context
        || record.identity.target.origin != context.repository.origin || record.identity.target.repository != context.repository.id
        || head.origin.as_ref() != Some(&context.repository.origin) || head.stable.as_ref() != Some(head_repository)
    { return Err(invalid()); }
    let native_id = native_id.parse::<u64>().map_err(|_| invalid())?;
    let author_id = author_id.parse::<u64>().map_err(|_| invalid())?;
    let mut request = ApiRequest::get(review_endpoint(client, context, identity)?);
    request.query.push(("state".into(), "all".into()));
    match client.origin().provider {
        ForgeKind::Github => {
            let owner = head.path.split_once('/').map(|(owner, _)| owner).ok_or_else(invalid)?;
            request.query.push(("head".into(), format!("{owner}:{head_ref}")));
        },
        ForgeKind::Gitlab => request.query.push(("source_branch".into(), head_ref.clone())),
    }
    let mut found = None;
    let mut page = 1;
    loop {
        let response = request_rest_page::<serde_json::Value>(client, request.clone(), "", page, 50, cancel).await?;
        if response.truncated { return Err(invalid()); }
        for value in response.items {
            if value["id"].as_u64() != Some(native_id) { continue; }
            let (author, body) = match client.origin().provider {
                ForgeKind::Github => (&value["user"]["id"], &value["body"]),
                ForgeKind::Gitlab => (&value["author"]["id"], &value["description"]),
            };
            if author.as_u64() != Some(author_id)
                || !body.as_str().is_some_and(|body| body.contains(marker)) { return Err(invalid()); }
            let node_id = if client.origin().provider == ForgeKind::Github {
                Some(value["node_id"].as_str().filter(|id| !id.is_empty()).ok_or_else(invalid)?.to_owned())
            } else { None };
            let (mut change, source) = native_change(client, context, identity, value, now_ms)?;
            if source.as_deref() != Some(head_repository.provider_id()) || change.head_branch != *head_ref
                || change.base_branch != *base_ref || found.is_some() { return Err(invalid()); }
            change.link = ChangeLinkSource::Manual;
            let resource = match client.origin().provider {
                ForgeKind::Github => ForgeResourceId::Github { id: native_id.to_string(), node_id, number: Some(change.number.to_string()) },
                ForgeKind::Gitlab => ForgeResourceId::Gitlab { id: native_id.to_string(), number: Some(change.number.to_string()) },
            };
            let handle = crate::resources::resource_handle(client.origin(), &context.account, &context.repository.id,
                ForgeResourceKind::Review, resource, change.url.clone())?;
            crate::resources::validate_handle(client.origin(), context, &handle)?;
            found = Some((change, handle));
        }
        let Some(next) = response.next_page else { break; };
        page = next;
    }
    found.ok_or_else(invalid)
}

fn validate_review_url(client: &(impl ForgeRequester + ?Sized), identity: &RepositoryIdentity,
    number: u64, url: &str) -> Result<(), ForgeError> {
    let path = crate::origins::repository_path(client.origin(), url)?;
    let suffix = match client.origin().provider { ForgeKind::Github => format!("/pull/{number}"), ForgeKind::Gitlab => format!("/-/merge_requests/{number}") };
    if path != format!("{}{suffix}", identity.path) {
        return Err(ForgeError::Failed("Provider returned a review outside the selected repository.".into()));
    }
    Ok(())
}

#[derive(Deserialize)]
struct GithubRepository { id: u64, node_id: String }
#[derive(Deserialize)]
struct GithubBranch { #[serde(rename = "ref")] name: String, repo: Option<GithubRepository> }
#[derive(Deserialize)]
struct GithubReview {
    number: u64, title: String, html_url: String, state: String, draft: bool,
    head: GithubBranch, base: GithubBranch, merged_at: Option<String>, closed_at: Option<String>,
}
#[derive(Deserialize)]
struct GitlabReview {
    iid: u64, title: String, web_url: String, state: String,
    #[serde(default)] draft: bool,
    #[serde(default)] work_in_progress: bool,
    source_branch: String, target_branch: String, source_project_id: Option<u64>, target_project_id: u64,
    merged_at: Option<String>, closed_at: Option<String>,
}

fn native_change(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext,
    identity: &RepositoryIdentity, value: serde_json::Value, now_ms: i64,
) -> Result<(ChangeRequest, Option<String>), ForgeError> {
    let malformed = || ForgeError::Failed("The provider returned incomplete review identity or state.".into());
    let timestamp = |value: Option<String>| value.map(|value| parse_time_ms(&value).ok_or_else(malformed)).transpose();
    let (number, title, url, state, draft, head_branch, base_branch, source, merged_ms, closed_ms) = match &context.repository.id {
        noli_ui_api::StableRepositoryId::Github { repository_id, node_id } => {
            let review: GithubReview = serde_json::from_value(value).map_err(|_| malformed())?;
            let base = review.base.repo.ok_or_else(malformed)?;
            if base.id.to_string() != *repository_id || base.node_id != *node_id { return Err(malformed()); }
            let merged = timestamp(review.merged_at)?;
            let state = match review.state.as_str() {
                "closed" if merged.is_some() => ChangeRequestState::Merged,
                "closed" => ChangeRequestState::Closed,
                "open" if merged.is_none() => ChangeRequestState::Open,
                _ => return Err(malformed()),
            };
            (review.number, review.title, review.html_url, state, review.draft, review.head.name, review.base.name,
                review.head.repo.map(|repo| repo.id.to_string()), merged, timestamp(review.closed_at)?)
        },
        noli_ui_api::StableRepositoryId::Gitlab { project_id } => {
            let review: GitlabReview = serde_json::from_value(value).map_err(|_| malformed())?;
            if review.target_project_id.to_string() != *project_id { return Err(malformed()); }
            let state = match review.state.as_str() { "merged" => ChangeRequestState::Merged,
                "closed" => ChangeRequestState::Closed, "opened" | "locked" => ChangeRequestState::Open, _ => return Err(malformed()) };
            (review.iid, review.title, review.web_url, state, review.draft || review.work_in_progress,
                review.source_branch, review.target_branch, review.source_project_id.map(|id| id.to_string()),
                timestamp(review.merged_at)?, timestamp(review.closed_at)?)
        },
    };
    if number == 0 || head_branch.is_empty() || base_branch.is_empty() { return Err(malformed()); }
    validate_review_url(client, identity, number, &url)?;
    Ok((ChangeRequest { forge: client.origin().provider, host: identity.host.to_ascii_lowercase(), repository: identity.path.clone(),
        number, url, title, state, draft, head_branch, base_branch, checks: None, link: ChangeLinkSource::Branch,
        merged_ms, closed_ms: (state == ChangeRequestState::Closed).then_some(closed_ms).flatten(), synced_ms: now_ms }, source))
}


// -- Refresh schedule ---------------------------------------------------------

/// When a linked change is read again.
#[derive(Debug, Clone, Copy)]
pub struct Schedule {
    /// The background refresh interval (open changes).
    pub interval: Duration,
}

impl Schedule {
    pub const CLOSED: Duration = Duration::from_secs(15 * 60);

    /// Open: every interval. Closed: every 15 minutes (it can reopen).
    /// Merged: never, unless the user asked.
    pub fn due(&self, change: &ChangeRequest, now_ms: i64, requested: bool) -> bool {
        if requested {
            return true;
        }
        let age = Duration::from_millis(
            u64::try_from(now_ms.saturating_sub(change.synced_ms)).unwrap_or(0),
        );
        match change.state {
            ChangeRequestState::Merged => false,
            ChangeRequestState::Closed => age >= Self::CLOSED,
            // A little slack so a tick that lands just early still counts.
            ChangeRequestState::Open => age + Duration::from_secs(2) >= self.interval,
        }
    }
}

/// Per-host backoff after a provider reports a rate limit.
#[derive(Debug, Default)]
pub struct RateLimits {
    hosts: Mutex<HashMap<(ForgeKind, String), Backoff>>,
}

impl RateLimits {
    pub fn ready(&self, forge: ForgeKind, host: &str) -> bool {
        self.hosts
            .lock()
            .get(&(forge, host.to_ascii_lowercase()))
            .is_none_or(|b| b.ready(Instant::now()))
    }

    /// Records the outcome of a provider call.
    pub fn record<T>(&self, forge: ForgeKind, host: &str, result: &Result<T, ForgeError>) {
        let key = (forge, host.to_ascii_lowercase());
        let mut hosts = self.hosts.lock();
        match result {
            Err(ForgeError::RateLimited { retry_after_ms, .. }) => {
                hosts.entry(key).or_default().fail(Instant::now(), retry_after_ms.map(std::time::Duration::from_millis))
            }
            Ok(_) => {
                hosts.remove(&key);
            }
            Err(_) => {}
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_preconditions_preserve_full_precision_and_fail_closed() {
        let equivalent = ["2026-10-17T11:25:30.590Z", "2026-10-17T11:25:30.590+00:00", "2026-10-17T07:25:30.590-04:00"];
        for left in equivalent {
            for right in equivalent { assert!(same_timestamp(left, right)); }
            assert!(!same_timestamp(left, "2026-10-17T11:25:30.590000001Z"));
            assert!(!same_timestamp(left, "2026-10-17T11:25:30.591Z"));
        }
        for invalid in ["", "invalid", "2026-10-17T11:25:30.590"] {
            assert!(!same_timestamp(invalid, invalid));
            assert!(!same_timestamp(equivalent[0], invalid));
        }
    }



    fn own(forge: ForgeKind, host: &str, path: &str) -> RepositoryIdentity {
        RepositoryIdentity { origin: None, stable: None, forge: Some(forge),
        host: host.into(),
        path: path.into(),
        remote: "origin".into(),
        key: format!("{host}/{path}").to_lowercase(),
        web_url: Some(format!("https://{host}/{path}")), }
    }

    #[test]
    fn change_references() {
        let gh = own(ForgeKind::Github, "github.com", "ExampleOrg/omp-noli");
        let k = parse_change_reference("#1", Some(&gh)).unwrap();
        assert_eq!(
            (k.forge, k.repository.as_str(), k.number),
            (ForgeKind::Github, "ExampleOrg/omp-noli", 1)
        );
        assert!(parse_change_reference("12", None).is_err());

        let k = parse_change_reference(
            "https://git.example.com/group/sub/proj/-/merge_requests/12",
            None,
        )
        .unwrap();
        assert_eq!(
            (k.forge, k.host.as_str(), k.repository.as_str(), k.number),
            (ForgeKind::Gitlab, "git.example.com", "group/sub/proj", 12)
        );

        let k = parse_change_reference("https://github.com/o/r/pull/3/files", None).unwrap();
        assert_eq!(
            (k.forge, k.repository.as_str(), k.number),
            (ForgeKind::Github, "o/r", 3)
        );


        assert!(parse_change_reference("https://example.com/o/r", None).is_err());
        assert!(parse_change_reference("not a ref", Some(&gh)).is_err());
    }

    fn change(state: ChangeRequestState, synced_ms: i64) -> ChangeRequest {
        ChangeRequest {
            forge: ForgeKind::Github,
            host: "github.com".into(),
            repository: "o/r".into(),
            number: 1,
            url: String::new(),
            title: String::new(),
            state,
            draft: false,
            head_branch: "f".into(),
            base_branch: "main".into(),
            checks: None,
            link: ChangeLinkSource::Branch,
            merged_ms: None,
            closed_ms: None,
            synced_ms,
        }
    }

    #[test]
    fn refresh_schedule_by_state() {
        let s = Schedule {
            interval: Duration::from_secs(60),
        };
        let min = 60_000;
        assert!(!s.due(&change(ChangeRequestState::Open, 0), 30_000, false));
        assert!(s.due(&change(ChangeRequestState::Open, 0), min, false));
        assert!(!s.due(&change(ChangeRequestState::Closed, 0), 14 * min, false));
        assert!(s.due(&change(ChangeRequestState::Closed, 0), 15 * min, false));
        assert!(!s.due(&change(ChangeRequestState::Merged, 0), 1_000 * min, false));
        assert!(s.due(&change(ChangeRequestState::Merged, 0), 1, true));
    }

    #[test]
    fn open_changes_sort_first_then_newest() {
        let mut v = vec![
            ChangeRequest {
                number: 3,
                ..change(ChangeRequestState::Merged, 0)
            },
            ChangeRequest {
                number: 1,
                ..change(ChangeRequestState::Open, 0)
            },
            ChangeRequest {
                number: 2,
                ..change(ChangeRequestState::Open, 0)
            },
        ];
        sort_changes(&mut v);
        assert_eq!(v.iter().map(|c| c.number).collect::<Vec<_>>(), [2, 1, 3]);
    }

    #[test]
    fn rate_limits_back_off_per_host() {
        let limits = RateLimits::default();
        limits.record::<()>(
            ForgeKind::Github,
            "github.com",
            &Err(ForgeError::RateLimited { message: "x".into(), retry_after_ms: None }),
        );
        assert!(!limits.ready(ForgeKind::Github, "GitHub.com"));
        assert!(limits.ready(ForgeKind::Github, "ghe.example.com"));
        limits.record(ForgeKind::Github, "github.com", &Ok(()));
        assert!(limits.ready(ForgeKind::Github, "github.com"));
    }

    #[test]
    fn time_parsing_rejects_missing_offsets_and_year_one() {
        assert_eq!(
            parse_time_ms("2026-10-01T03:43:57Z"),
            Some(1_790_826_237_000)
        );
        assert_eq!(parse_time_ms("2026-10-01T03:43:57"), None);
        assert_eq!(parse_time_ms("0001-01-01T00:00:00Z"), None);
        assert_eq!(parse_time_ms(""), None);
    }
}
