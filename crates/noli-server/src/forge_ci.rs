//! CI reads share the account lease, source authority and bounded resource cache.
use noli_forge::{ForgeError, forge_ci, resources, transport::ForgeRequester};
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use crate::runtime::{Failure, Result, Runtime};

type ChecksSlot = std::sync::Arc<tokio::sync::OnceCell<Option<ChecksState>>>;
type RepositorySlot = std::sync::Arc<RepositoryMemo>;
/// One CI observation per authorized review and one repository resolution per
/// authorized repository within a sweep. Callers for the same key share one
/// in-flight read; failures are not cached, so the next caller retries.
#[derive(Default)]
pub(crate) struct NativeCiSweep {
    entries: parking_lot::Mutex<std::collections::HashMap<String, ChecksSlot>>,
    repositories: parking_lot::Mutex<std::collections::HashMap<String, RepositorySlot>>,
}

/// The stable repository identity response, shared by every read in one sweep
/// for one authorized context (review resolution, CI root and head checks).
/// Single-flight: concurrent readers await the one in-flight request; no lock
/// is held across the network, and a failure is not cached.
#[derive(Default)]
pub(crate) struct RepositoryMemo {
    response: tokio::sync::OnceCell<(reqwest::header::HeaderMap, Vec<u8>, noli_forge::transport::Validators)>,
}

/// Same requester and bounds; a stable repository GET is served from the memo.
struct CiReader<'a, R: ?Sized> { inner: &'a R, endpoint: Option<String>, memo: Option<&'a RepositoryMemo> }
impl<'a, R: ForgeRequester + ?Sized> CiReader<'a, R> {
    fn new(inner: &'a R, context: &ForgeCacheContext, memo: Option<&'a RepositoryMemo>) -> Self {
        let endpoint = noli_forge::origins::repository_endpoint(inner.origin().provider, &noli_forge::origins::RepositorySelector::Stable(context.repository.id.clone())).ok();
        Self { inner, endpoint, memo }
    }
    fn memo_for(&self, request: &noli_forge::transport::ApiRequest) -> Option<&'a RepositoryMemo> {
        let endpoint = self.endpoint.as_deref()?;
        let key = request.rest_read_cache_key()?;
        let (path, query, _) = serde_json::from_str::<(String, Vec<(String, String)>, serde_json::Value)>(&key).ok()?;
        (path == endpoint && query.is_empty()).then_some(self.memo?)
    }
}
impl<R: ForgeRequester + ?Sized> ForgeRequester for CiReader<'_, R> {
    fn origin(&self) -> &ForgeOrigin { self.inner.origin() }
    fn native_account_evidence(&self, context: &ForgeCacheContext) -> std::result::Result<Option<noli_forge::transport::NativeAccountEvidence<'_>>, ForgeError> {
        self.inner.native_account_evidence(context)
    }
    async fn request(&self, request: noli_forge::transport::ApiRequest, cancel: &CancellationToken) -> std::result::Result<noli_forge::transport::ApiResponse, ForgeError> {
        let Some(memo) = self.memo_for(&request) else { return self.inner.request(request, cancel).await };
        let mut uncached = None;
        let cached = memo.response.get_or_try_init(|| async {
            let response = self.inner.request(request, cancel).await.map_err(Some)?;
            match (response.status, &response.truncation, &response.body) {
                (200, None, noli_forge::transport::ApiBody::Bytes(body)) => Ok((response.headers.clone(), body.clone(), response.validators.clone())),
                _ => { uncached = Some(response); Err(None) },
            }
        }).await;
        match cached {
            Ok((headers, body, validators)) => Ok(noli_forge::transport::ApiResponse { status: 200, headers: headers.clone(), body: noli_forge::transport::ApiBody::Bytes(body.clone()), validators: validators.clone(), truncation: None }),
            Err(Some(error)) => Err(error),
            Err(None) => uncached.ok_or_else(|| ForgeError::Failed("Repository response is unavailable.".into())),
        }
    }
}

fn origin_matches_authority(web_base: &str, authority: &str) -> bool {
    let Ok(origin) = reqwest::Url::parse(web_base) else { return false; };
    let Some(host) = origin.host_str() else { return false; };
    match origin.port() {
        Some(port) => authority.rsplit_once(':').is_some_and(|(name, value)| name.eq_ignore_ascii_case(host) && value.parse::<u16>() == Ok(port)),
        None => authority.eq_ignore_ascii_case(host),
    }
}

fn cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() { Err(Failure::forge(ForgeError::Cancelled("CI read cancelled.".into()))) } else { Ok(()) }
}
fn validate_observation(context: &ForgeCacheContext, data: &ForgeCiObservation) -> Result<()> {
    forge_ci::validate_selection(context,&data.selection).map_err(Failure::forge)?;
    for run in data.runs.iter().chain(data.selected_run.iter()) {
        run.handle.validate_for(context).map_err(|message| Failure::input("forge_ci_cache",message))?;
        if run.handle.kind != ForgeResourceKind::Pipeline || run.attempt == Some(0) || run.attempt.zip(run.latest_attempt).is_some_and(|(a,l)| a > l) { return Err(Failure::input("forge_ci_cache","Invalid cached run identity.")); }
    }
    for job in data.jobs.iter().chain(data.bridges.iter().map(|b| &b.job)) {
        job.handle.validate_for(context).map_err(|message| Failure::input("forge_ci_cache",message))?;
        job.run.validate_for(context).map_err(|message| Failure::input("forge_ci_cache",message))?;
        if job.handle.kind != ForgeResourceKind::Job || data.selected_run.as_ref().is_none_or(|run| !run.handle.same_resource(&job.run) || job.attempt != run.attempt) { return Err(Failure::input("forge_ci_cache","Cached job does not belong to the selected attempt.")); }
    }
    if let Some(current) = &data.current_run { current.validate_for(context).map_err(|message| Failure::input("forge_ci_cache",message))?; }
    for bridge in &data.bridges {
        if let Some(child) = &bridge.downstream {
            if let Some(handle) = &child.handle {
                if child.repository.as_ref() != Some(&handle.repository_ref()) { return Err(Failure::input("forge_ci_cache","Invalid downstream repository reference.")); }
                let child_context = ForgeCacheContext { repository:handle.repository_ref(), ..context.clone() };
                handle.validate_for(&child_context).map_err(|message| Failure::input("forge_ci_cache",message))?;
            }
        }
    }
    for check in &data.checks {
        let expected = if context.repository.id.provider() == ForgeKind::Gitlab && check.kind == ForgeCiCheckKind::ExternalStatus {
            if data.selection.review.is_none() { return Err(Failure::input("forge_ci_cache","External status checks require their owning merge request.")); }
            data.review_head_sha.as_ref()
        } else { data.selection.sha.as_ref() };
        if Some(&check.sha) != expected { return Err(Failure::input("forge_ci_cache","Cached check does not belong to its source commit.")); }
    }
    Ok(())
}

impl Runtime {
    pub async fn forge_ci_request(&self, owner: &ForgeReadOwner, request: ForgeCiRequest, cancel: &CancellationToken) -> Result<ForgeCiResponse> {
        self.forge_ci_request_with_priority(owner,request,noli_forge::transport::Priority::Interactive,cancel).await
    }
    pub(crate) async fn forge_ci_request_with_priority(&self, owner: &ForgeReadOwner, request: ForgeCiRequest, priority: noli_forge::transport::Priority, cancel: &CancellationToken) -> Result<ForgeCiResponse> {
        self.forge_ci_request_in_sweep(owner,request,priority,cancel,None).await
    }
    async fn forge_ci_request_in_sweep(&self, owner: &ForgeReadOwner, mut request: ForgeCiRequest, priority: noli_forge::transport::Priority, cancel: &CancellationToken, memo: Option<&RepositoryMemo>) -> Result<ForgeCiResponse> {
        if let Some(sha) = &mut request.selection.sha { sha.make_ascii_lowercase(); }
        let service = self.forge_accounts();
        let cache = service.resource_cache();
        if request.offline {
            let (authority, lease) = self.forge_cache_authority(owner).await?;
            let context = lease.context();
            forge_ci::validate_selection(context,&request.selection).map_err(Failure::forge)?;
            let key = format!("ci:v1:{}",serde_json::to_string(&(&request.selection,request.include_retried)).map_err(|_| Failure::input("forge_ci_key","Cannot encode CI selection."))?);
            cancelled(cancel)?;
            let snapshot = cache.read_collection::<ForgeCiObservation>(context,&key,true)?.ok_or_else(|| Failure::forge(ForgeError::NotFound("No cached CI observation exists for this selection and actor.".into())))?;
            validate_observation(context,&snapshot.data)?;
            self.ensure_forge_cache_authority(owner,&authority,&lease).await?;
            cancelled(cancel)?;
            return Ok(ForgeCiResponse { context:context.clone(),observation:snapshot.data,freshness:snapshot.freshness,fetched_ms:snapshot.fetched_ms });
        }
        let authority = self.forge_read_authority_with_priority(owner,priority,cancel).await?;
        let client = service.client_for_repository_with_priority(&authority.repository,priority,cancel).await.map_err(Failure::forge)?;
        let context = client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        let priority_reader=crate::runtime::forge_reads::PriorityRequester::new(&client,priority);
        let reader=CiReader::new(&priority_reader,&context,memo);
        forge_ci::validate_selection(&context,&request.selection).map_err(Failure::forge)?;
        let key = format!("ci:v1:{}",serde_json::to_string(&(&request.selection,request.include_retried)).map_err(|_| Failure::input("forge_ci_key","Cannot encode CI selection."))?);
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        let snapshot = {
            let observation = forge_ci::read(&reader,&context,&request,cancel).await;
            self.ensure_forge_read_authority_with_priority(owner,&authority,priority,cancel).await?;
            client.ensure_current().await.map_err(Failure::forge)?;
            cancelled(cancel)?;
            let observation = observation.map_err(Failure::forge)?;
            // Review heads can move while jobs/checks are read. Never publish the old head as current.
            if let Some(review) = &observation.selection.review {
                let fresh = resources::read_review(&reader,&context,review,&ForgeValidators::default(),cancel).await.map_err(Failure::forge)?;
                let resources::ResourceFetch::Modified { resource, .. } = fresh else { return Err(Failure::input("forge_ci_review","Review head could not be revalidated.")); };
                let ForgeResourceData::Review(review) = resource.data else { return Err(Failure::input("forge_ci_review","Review kind changed.")); };
                if review.head_sha != observation.review_head_sha { return Err(Failure::conflict("forge_ci_head_changed","Review head changed during CI inspection. Refresh to inspect the new commit.")); }
            }
            self.ensure_forge_read_authority_with_priority(owner,&authority,priority,cancel).await?;
            client.ensure_current().await.map_err(Failure::forge)?;
            if client.cache_context(&authority.repository).await.map_err(Failure::forge)? != context { return Err(Failure::conflict("forge_ci_context_changed","CI actor or repository binding changed.")); }
            cancelled(cancel)?;
            validate_observation(&context,&observation)?;
            cache.store_collection(&context,&key,observation,crate::reactor::now_ms(),ForgeValidators::default())?
        };
        self.ensure_forge_read_authority_with_priority(owner,&authority,priority,cancel).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        Ok(ForgeCiResponse { context,observation:snapshot.data,freshness:snapshot.freshness,fetched_ms:snapshot.fetched_ms })
    }

    /// Called by existing change-driven refreshes, never by a new timer.
    pub(crate) async fn native_change_checks(&self, owner: &ForgeReadOwner, change: &ChangeRequest) -> Result<Option<ChecksState>> {
        self.native_change_checks_in_sweep(owner,change,&NativeCiSweep::default()).await
    }

    pub(crate) async fn native_change_checks_in_sweep(&self, owner: &ForgeReadOwner, change: &ChangeRequest, sweep: &NativeCiSweep) -> Result<Option<ChecksState>> {
        let cancel = CancellationToken::new();
        let priority=noli_forge::transport::Priority::Watcher;
        let authority = self.forge_read_authority_with_priority(owner,priority,&cancel).await?;
        let client = self.forge_accounts().client_for_repository_with_priority(&authority.repository,priority,&cancel).await.map_err(Failure::forge)?;
        let context = client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        // One immutable provider observation per authorized review locator in this sweep.
        let key = serde_json::to_string(&(&context,change.forge,&change.host,&change.repository,change.number)).map_err(|error| Failure::internal("forge_ci_sweep",error.to_string()))?;
        let slot = sweep.entries.lock().entry(key).or_default().clone();
        let checks = *slot.get_or_try_init(|| async {
            self.ensure_forge_read_authority_with_priority(owner,&authority,priority,&cancel).await?;
            client.ensure_current().await.map_err(Failure::forge)?;
            let repository_key = serde_json::to_string(&context).map_err(|error| Failure::internal("forge_ci_sweep",error.to_string()))?;
            let memo = sweep.repositories.lock().entry(repository_key).or_default().clone();
            let priority_reader=crate::runtime::forge_reads::PriorityRequester::new(&client,priority);
            let reader=CiReader::new(&priority_reader,&context,Some(&memo));
            let resolved = noli_forge::origins::resolve_repository(&reader,noli_forge::origins::RepositorySelector::Stable(authority.repository.id.clone()),&cancel).await.map_err(Failure::forge)?;
            if change.forge != client.origin().provider || !origin_matches_authority(&client.origin().web_base,&change.host) || !resolved.repository.path.eq_ignore_ascii_case(&change.repository) || resolved.repository.repository != authority.repository {
                return Err(Failure::conflict("forge_ci_target_changed","Linked review does not belong to the authorized repository."));
            }
            let review = resources::resolve_review(&reader,&context,&change.number.to_string(),&cancel).await.map_err(Failure::forge)?;
            let resources::ResourceFetch::Modified { resource,.. } = review else { return Err(Failure::input("forge_ci_review","Native review identity is unavailable.")); };
            let ForgeResourceData::Review(review) = &resource.data else { return Err(Failure::input("forge_ci_review","Native review identity changed kind.")); };
            let head_sha = review.head_sha.clone();
            self.ensure_forge_read_authority_with_priority(owner,&authority,priority,&cancel).await?;
            client.ensure_current().await.map_err(Failure::forge)?;
            let response = self.forge_ci_request_in_sweep(owner,ForgeCiRequest { selection:ForgeCiSelection { review:Some(resource.handle),..Default::default() },include_retried:false,offline:false },priority,&cancel,Some(&memo)).await?;
            if response.observation.review_head_sha != head_sha { return Err(Failure::conflict("forge_ci_head_changed","Review head changed while deriving checks.")); }
            Ok(response.observation.summary)
        }).await?;
        // Every caller, including one served by another caller's read, rechecks its own authority.
        self.ensure_forge_read_authority_with_priority(owner,&authority,priority,&cancel).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        Ok(checks)
    }
}

#[cfg(test)]
mod tests {
    use super::origin_matches_authority;

    #[tokio::test]
    async fn sweep_reader_requests_the_repository_once_for_many_reviews() {
        use noli_forge::transport::{ApiBody, ApiRequest, ApiResponse, ForgeRequester};
        use noli_ui_api::*;
        struct Counting { origin: ForgeOrigin, paths: parking_lot::Mutex<Vec<String>> }
        impl ForgeRequester for Counting {
            fn origin(&self) -> &ForgeOrigin { &self.origin }
            async fn request(&self, request: ApiRequest, _: &tokio_util::sync::CancellationToken) -> Result<ApiResponse, noli_forge::ForgeError> {
                let (path, _, _): (String, serde_json::Value, serde_json::Value) = serde_json::from_str(&request.rest_read_cache_key().unwrap()).unwrap();
                self.paths.lock().push(path);
                Ok(ApiResponse { status: 200, headers: Default::default(), body: ApiBody::Bytes(b"{}".to_vec()), validators: Default::default(), truncation: None })
            }
        }
        let origin = noli_forge::origins::default_origin(ForgeKind::Gitlab, "https://git.example").unwrap();
        let context = ForgeCacheContext { repository: ForgeRepositoryRef { origin: origin.id.clone(), id: StableRepositoryId::Gitlab { project_id: "71".into() } },
            account: ForgeAccountId("0199d3a0-0000-7000-8000-000000000180".into()), authorization_generation: 1, binding_generation: Some(1), origin_revision: 1, ca_policy: None };
        let inner = Counting { origin, paths: Default::default() };
        let memo = super::RepositoryMemo::default();
        let cancel = tokio_util::sync::CancellationToken::new();
        // Three reviews in one repository, each resolving the repository in
        // review resolution, CI root and head revalidation.
        for review in 1..=3 {
            let reader = super::CiReader::new(&inner, &context, Some(&memo));
            for _ in 0..3 { reader.request(ApiRequest::get("projects/71"), &cancel).await.unwrap(); }
            reader.request(ApiRequest::get(format!("projects/71/merge_requests/{review}")), &cancel).await.unwrap();
        }
        let paths = inner.paths.lock();
        assert_eq!(paths.iter().filter(|path| *path == "projects/71").count(), 1, "one repository read per sweep");
        assert_eq!(paths.len(), 4, "every review read still reaches the provider");
    }

    #[tokio::test]
    async fn concurrent_sweep_readers_share_one_held_repository_request() {
        use noli_forge::transport::{ApiBody, ApiRequest, ApiResponse, ForgeRequester};
        use noli_ui_api::*;
        struct Held { origin: ForgeOrigin, calls: std::sync::atomic::AtomicUsize, release: tokio::sync::Semaphore }
        impl ForgeRequester for Held {
            fn origin(&self) -> &ForgeOrigin { &self.origin }
            async fn request(&self, _: ApiRequest, _: &tokio_util::sync::CancellationToken) -> Result<ApiResponse, noli_forge::ForgeError> {
                self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.release.acquire().await.unwrap().forget();
                Ok(ApiResponse { status: 200, headers: Default::default(), body: ApiBody::Bytes(b"{}".to_vec()), validators: Default::default(), truncation: None })
            }
        }
        let origin = noli_forge::origins::default_origin(ForgeKind::Gitlab, "https://git.example").unwrap();
        let context = ForgeCacheContext { repository: ForgeRepositoryRef { origin: origin.id.clone(), id: StableRepositoryId::Gitlab { project_id: "71".into() } },
            account: ForgeAccountId("0199d3a0-0000-7000-8000-000000000180".into()), authorization_generation: 1, binding_generation: Some(1), origin_revision: 1, ca_policy: None };
        let inner = Held { origin, calls: Default::default(), release: tokio::sync::Semaphore::new(0) };
        let memo = super::RepositoryMemo::default();
        let cancel = tokio_util::sync::CancellationToken::new();
        let (first, second) = (super::CiReader::new(&inner, &context, Some(&memo)), super::CiReader::new(&inner, &context, Some(&memo)));
        let (a, b, ()) = tokio::join!(first.request(ApiRequest::get("projects/71"), &cancel), second.request(ApiRequest::get("projects/71"), &cancel), async {
            for _ in 0..10 { tokio::task::yield_now().await; }
            assert_eq!(inner.calls.load(std::sync::atomic::Ordering::SeqCst), 1, "the second reader waits on the in-flight request");
            inner.release.add_permits(1);
        });
        assert!(a.is_ok() && b.is_ok());
        assert_eq!(inner.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn review_authority_preserves_custom_ports() {
        assert!(origin_matches_authority("https://git.example:8443/", "GIT.EXAMPLE:8443"));
        assert!(origin_matches_authority("https://127.0.0.1:49152/", "127.0.0.1:49152"));
        assert!(origin_matches_authority("https://[::1]:8443/", "[::1]:8443"));
        assert!(origin_matches_authority("https://git.example:443/", "git.example"));
        assert!(!origin_matches_authority("https://git.example:8443/", "git.example"));
        assert!(!origin_matches_authority("https://git.example:8443/", "git.example:9443"));
        assert!(!origin_matches_authority("https://git.example/", "git.example:8443"));
        assert!(!origin_matches_authority("https://[::1]:8443/", "[::1]:9443"));
    }

    #[test]
    fn cached_gitlab_checks_keep_distinct_source_and_pipeline_heads() {
        use noli_ui_api::*;
        let source = "1111111111111111111111111111111111111111";
        let pipeline = "2222222222222222222222222222222222222222";
        let context = ForgeCacheContext {
            repository: ForgeRepositoryRef { origin: ForgeOriginId("https://git.example".into()), id: StableRepositoryId::Gitlab { project_id: "71".into() } },
            account: ForgeAccountId("0199d3a0-0000-7000-8000-000000000180".into()),
            authorization_generation: 1, binding_generation: Some(1), origin_revision: 1, ca_policy: None,
        };
        let review = ForgeResourceHandle {
            origin: context.repository.origin.clone(), account: context.account.clone(), repository: context.repository.id.clone(),
            kind: ForgeResourceKind::Review, resource: ForgeResourceId::Gitlab { id: "170".into(), number: Some("17".into()) },
            web_url: "https://git.example/group/repo/-/merge_requests/17".into(),
        };
        let check = |kind, sha: &str| ForgeCiCheck {
            id: "902".into(), name: "Required check".into(), kind, app_id: None, suite_id: None, sha: sha.into(),
            status: "success".into(), conclusion: None, required: Some(true), ci_job: Some(false), web_url: None,
        };
        let mut data = ForgeCiObservation {
            selection: ForgeCiSelection { sha: Some(pipeline.into()), review: Some(review), ..Default::default() },
            review_head_sha: Some(source.into()), runs: vec![], selected_run: None, current_run: None,
            jobs: vec![], bridges: vec![], suites: vec![],
            checks: vec![check(ForgeCiCheckKind::ExternalStatus, source), check(ForgeCiCheckKind::CommitStatus, pipeline)],
            requirements: ForgeCiRequirements { complete: true, checks: vec![], pipeline_required: None },
            complete: true, limitations: vec![], summary: Some(ChecksState::Passing),
        };
        assert!(super::validate_observation(&context, &data).is_ok());
        data.checks[0].sha = pipeline.into();
        assert!(super::validate_observation(&context, &data).is_err());
        data.checks[0].sha = source.into();
        data.checks[1].sha = source.into();
        assert!(super::validate_observation(&context, &data).is_err());
        data.checks[1].sha = pipeline.into();
        data.review_head_sha = None;
        assert!(super::validate_observation(&context, &data).is_err());
        data.review_head_sha = Some(source.into());
        data.selection.review = None;
        assert!(super::validate_observation(&context, &data).is_err());
    }
}
