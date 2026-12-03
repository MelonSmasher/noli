//! One server-owned conditional poller. Native execution stays in the ordinary supervisor.
use std::{collections::{HashMap,HashSet}, sync::{Arc,Weak}, time::Duration};
use noli_core::{ThreadId,forge_cache::ForgeResourceCache,task_watchers::WatchRecord};
use noli_forge::{ForgeError,transport::{ApiBody,ApiRequest,ApiResponse,ForgeRequester,Priority,Validators}};
use noli_ui_api::*;
use parking_lot::Mutex;
use serde::{Deserialize,Serialize};
use base64::Engine;
use futures::{stream::FuturesUnordered,StreamExt};
use tokio::sync::{Notify,watch};
use tokio_util::sync::CancellationToken;
use crate::{forge_accounts::AuthorizedForgeClient,runtime::{Failure,Result,Runtime}};

#[path = "task_watchers/native.rs"]
mod native;

pub(crate) struct WatchService {
    pub(super) shutdown:CancellationToken,
    changed:watch::Sender<u64>,
    kick:Notify,
    active:Mutex<HashMap<String,(Option<String>,CancellationToken)>>,
    /// Published with watch transitions; activity derivation never queries SQLite.
    waiting:Mutex<HashSet<String>>,
    /// Watch install, Resume, Pause and Stop requests, each one task from its
    /// commit to its settlement. Finished tasks leave the tracker on their own;
    /// shutdown closes it under `admission` and waits for the rest.
    requests:tokio_util::task::TaskTracker,
    /// Every started poller, so shutdown can wait for each to exit.
    workers:Mutex<Vec<tokio::task::JoinHandle<()>>>,
    admission:Mutex<()>,
    /// Bounds install and Resume requests between admission and settlement.
    /// Pause and Stop never take a slot, so they always preempt.
    validations:Arc<tokio::sync::Semaphore>,
    /// Startup recovery of interrupted validations. Every install and Resume
    /// awaits it before committing, so it never mistakes a live one for a leftover.
    recovery:tokio::sync::OnceCell<()>,
    #[cfg(test)]
    traversal_control:Mutex<Option<Arc<TaskWatchTraversalControl>>>,
    #[cfg(test)]
    sweeps:std::sync::atomic::AtomicU64,
    #[cfg(test)]
    probes:Mutex<HashMap<&'static str,Arc<TaskWatchProbe>>>,
}
impl WatchService {
    pub(super) fn new()->Self {Self {shutdown:CancellationToken::new(),changed:watch::channel(0).0,kick:Notify::new(),active:Mutex::new(HashMap::new()),waiting:Mutex::new(HashSet::new()),
        requests:tokio_util::task::TaskTracker::new(),workers:Mutex::new(Vec::new()),admission:Mutex::new(()),validations:Arc::new(tokio::sync::Semaphore::new(MAX_WATCH_VALIDATIONS)),recovery:tokio::sync::OnceCell::new(),
        #[cfg(test)] traversal_control:Mutex::new(None),#[cfg(test)] sweeps:std::sync::atomic::AtomicU64::new(0),#[cfg(test)] probes:Mutex::new(HashMap::new())}}
    pub(super) fn cancel_thread(&self,thread:&str) {
        self.waiting.lock().remove(thread);
        for (owner,cancel) in self.active.lock().values() {if owner.as_deref()==Some(thread) {cancel.cancel();}}
        self.kick.notify_one();
    }
    /// Cancels the pollers and waits for them and every owned watch request.
    pub(super) async fn stop(&self)->bool {
        let workers={let _admission=self.admission.lock();self.shutdown.cancel();self.requests.close();std::mem::take(&mut *self.workers.lock())};
        self.requests.wait().await;
        let mut stopped=true;
        for worker in workers {
            if let Err(error)=worker.await {tracing::warn!(%error,"watcher shutdown did not complete");stopped=false;}
        }
        stopped
    }
    #[cfg(test)]
    pub(super) fn owned_requests(&self)->(usize,usize) {(self.requests.len(),self.validations.available_permits())}
    /// Shrinks the validation bound to `slots` free slots.
    #[cfg(test)]
    pub(super) fn limit_validations(&self,slots:usize) {self.validations.forget_permits(self.validations.available_permits().saturating_sub(slots));}
    /// Holds the next install or Resume reaching `stage` until the probe is
    /// released or the service shuts down. "lock": before the action lock;
    /// "commit": inside the blocking commit, after Core committed; "validate":
    /// after the commit, before validation.
    #[cfg(test)]
    pub(super) fn hold(&self,stage:&'static str)->Arc<TaskWatchProbe> {
        let probe=Arc::new(TaskWatchProbe {entered:watch::channel(false).0,release:tokio::sync::Semaphore::new(0)});
        self.probes.lock().insert(stage,probe.clone());probe
    }
    #[cfg(test)]
    async fn reach(&self,stage:&'static str) {
        let probe=self.probes.lock().remove(stage);
        if let Some(probe)=probe {
            probe.entered.send_replace(true);
            tokio::select! {()=self.shutdown.cancelled()=>{},permit=probe.release.acquire()=>if let Ok(permit)=permit {permit.forget();}}
        }
    }
    #[cfg(test)]
    pub(super) fn sweep_count(&self)->u64 {self.sweeps.load(std::sync::atomic::Ordering::SeqCst)}
    #[cfg(test)]
    pub(super) fn kick_sweep(&self) {self.kick.notify_one();}
    #[cfg(test)]
    pub(super) fn polling(&self,id:&str)->bool {self.active.lock().contains_key(id)}
    pub(super) fn agent_waiting(&self,thread:&str)->bool {self.waiting.lock().contains(thread)}
}
#[cfg(test)]
pub(super) struct TaskWatchProbe {entered:watch::Sender<bool>,release:tokio::sync::Semaphore}
#[cfg(test)]
impl TaskWatchProbe {
    pub(super) async fn entered(&self) {
        let mut entered=self.entered.subscribe();
        tokio::time::timeout(Duration::from_secs(20),entered.wait_for(|entered|*entered)).await.expect("the watch request must reach its probe").expect("probe stays live");
    }
    pub(super) fn release(&self) {self.release.add_permits(1);}
}
/// Core is synchronous SQLite: watch storage work, including sweep and wake
/// coordination, runs on the blocking pool (PERFORMANCE.md §4).
async fn on_blocking<T:Send+'static>(work:impl FnOnce()->Result<T>+Send+'static)->Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|_|Failure::internal("task_watch_blocking","Watch storage work did not finish."))?
}
fn watch_inactive(summary:&ThreadSummary)->bool {summary.state==ThreadState::Archived || summary.settlement.settled}
fn interrupted()->Failure {Failure::other(ErrorClass::Unavailable,"task_watch_shutdown","Noli is shutting down, so this watch change was not kept.")}
fn validation_changed()->Failure {Failure::conflict("task_watch_changed","The watch changed while it was validated. Refresh and try again.")}
#[cfg(test)]
struct TaskWatchTraversalControl {
    candidates:tokio::sync::mpsc::Sender<(String,tokio::sync::oneshot::Sender<()>)>,
    refreshed:watch::Sender<u64>,
}
#[cfg(test)]
impl TaskWatchTraversalControl {
    // Only schedule the real wake future. This gate supplies no eligibility,
    // synchronization receipt, journal claim or native delivery substitute.
    async fn admit(&self,thread:&str,cancel:&CancellationToken)->bool {
        let (release,permit)=tokio::sync::oneshot::channel();
        tokio::select! {biased;()=cancel.cancelled()=>return false,result=self.candidates.send((thread.into(),release))=>if result.is_err() {return false;}}
        tokio::select! {biased;()=cancel.cancelled()=>false,result=permit=>result.is_ok()}
    }
}
/// Agent watches belong to the thread's selected repository and acting account,
/// like `noli_forge_write_v1`: a binding change stops them at the next poll.
fn read_owner(record:&WatchRecord)->ForgeReadOwner {
    match (&record.target,&record.thread_id) {
        (_,Some(thread)) if record.agent_until.is_some()=>ForgeReadOwner::Thread {thread_id:thread.clone()},
        (WatchTarget::Review{..}|WatchTarget::GitRef{..},_)|(_,None)=>ForgeReadOwner::Repository {repository:record.context.repository.clone(),account:record.context.account.clone()},
        (_,Some(thread))=>ForgeReadOwner::Thread {thread_id:thread.clone()},
    }
}
/// A fixed, provider-free reason for the notice that wakes an agent whose watch
/// paused or failed.
fn watch_failure_reason(error:&Failure)->&'static str {
    if failure_code(error)=="forge_auth" {return "the acting account can no longer read this repository or review";}
    match error.class() {
        ErrorClass::Auth=>"the acting account can no longer read this repository or review",
        ErrorClass::Conflict=>"the thread's forge repository, acting account or review changed",
        ErrorClass::Input=>"the watched review, ref or repository is unavailable",
        ErrorClass::Capability=>"the forge cannot provide complete evidence for this watch",
        _=>"the forge could not be observed",
    }
}
fn failure_code(error:&Failure)->&'static str {match error {Failure::Other{code,..}=>code,_=>""}}
/// The state a poll error outside the provider observation leaves a watch in.
/// Only a lost authorization or a real repository, account or owner change
/// ends it. A checkout caught mid-rebase (detached HEAD), a branch switch
/// between the authority checks of one poll and transport failures are
/// transient: the watch goes Offline with backoff, and an agent watch keeps
/// its thread Waiting. A real binding change fails `task_watch_context` on
/// the next poll.
fn poll_failure_state(owner:&ForgeReadOwner,error:&Failure)->WatchState {
    match failure_code(error) {
        "forge_branch_missing"=>WatchState::Offline,
        // A repository owner names its account, so a different binding is a change.
        "forge_context_changed" if matches!(owner,ForgeReadOwner::Thread{..})=>WatchState::Offline,
        "forge_auth"|"forge_permission_denied"|"forge_context_changed"|"task_watch_context"|"task_watch_project"|"task_watch_owner"
            |"forge_repository_missing"|"forge_source_missing"|"forge_actor_missing"|"forge_not_found"|"task_attempt_missing"=>WatchState::Paused,
        _ if matches!(error.class(),ErrorClass::Auth|ErrorClass::Input|ErrorClass::Capability)=>WatchState::Paused,
        _=>WatchState::Offline,
    }
}

pub(crate) struct TaskWatchReadGuard {
    watch:WatchRecord,
    authority:TaskWatchReadAuthority,
}
enum TaskWatchReadAuthority {
    Snapshot {guard:super::task_snapshots::TaskSnapshotReadGuard,sequence:u64},
    Forge {owner:ForgeReadOwner,source:super::forge_reads::ForgeReadAuthority,lease:crate::forge_accounts::ForgeCacheLease},
}

/// Request-scoped observation for the saga's local consequence boundary, not a
/// membership cache. The caller owns the attempt action lock through install.
pub(super) struct PreparedTaskWatch {
    attempt:TaskAttempt,
    admission:TaskAdmission,
    status:TaskSnapshotStatus,
    owner:ForgeReadOwner,
    authority:super::forge_reads::ForgeReadAuthority,
    client:AuthorizedForgeClient,
}
impl TaskWatchReadGuard {
    pub(crate) fn policy(&self)->(Option<WatchUntil>,Option<WatchOutcome>) {(self.watch.agent_until,self.watch.outcome)}
    pub(crate) fn context(&self)->&ForgeCacheContext {
        match &self.authority {TaskWatchReadAuthority::Snapshot{guard,..}=>guard.context(),TaskWatchReadAuthority::Forge{lease,..}=>lease.context()}
    }
    pub(crate) fn snapshot_reference(&self)->Option<(TaskAttemptId,u64)> {
        match &self.authority {TaskWatchReadAuthority::Snapshot{sequence,..}=>self.watch.attempt_id.clone().map(|id|(id,*sequence)),TaskWatchReadAuthority::Forge{..}=>None}
    }
}

const MAX_WATCH_BODY_BYTES:usize=512*1024;
const MAX_WATCH_HEADER_BYTES:usize=16*1024;
const MAX_IN_FLIGHT_WAKES:usize=2;
/// Install and Resume requests admitted at once; more are refused, not queued.
pub(super) const MAX_WATCH_VALIDATIONS:usize=32;
/// Retry cadence while wake events are pending (their owner may be busy) and the
/// floor between deadline sweeps, so a watch left due by a cancelled poll cannot spin.
const SWEEP_BACKSTOP:Duration=Duration::from_secs(5);
#[derive(Clone,Serialize,Deserialize)]
struct CachedResponse {body:String,headers:Vec<(String,String)>}
impl CachedResponse {
    fn response(self,validators:ForgeValidators)->std::result::Result<ApiResponse,ForgeError> {
        let mut headers=reqwest::header::HeaderMap::new();
        for (name,value) in self.headers {
            if !matches!(name.as_str(),"link"|"x-next-page"|"x-page"|"x-total-pages") {return Err(ForgeError::Failed("Invalid cached pagination header.".into()));}
            let name=reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(|_|ForgeError::Failed("Invalid cached response header.".into()))?;
            let value=reqwest::header::HeaderValue::from_str(&value).map_err(|_|ForgeError::Failed("Invalid cached response header.".into()))?;
            headers.append(name,value);
        }
        let body=base64::engine::general_purpose::STANDARD.decode(self.body).map_err(|_|ForgeError::Failed("Invalid cached response body.".into()))?;
        if body.len()>MAX_WATCH_BODY_BYTES {return Err(ForgeError::Failed("Invalid cached response size.".into()));}
        serde_json::from_slice::<serde::de::IgnoredAny>(&body).map_err(|_|ForgeError::Failed("Invalid cached JSON response.".into()))?;
        Ok(ApiResponse {status:200,headers,body:ApiBody::Bytes(body),validators:Validators {etag:validators.etag,last_modified:validators.last_modified},truncation:None})
    }
}
/// Native readers keep their provider identity checks. This wrapper only supplies shared budgets/cache.
/// One wrapper serves one poll; its repository identity read is reused by every
/// page and detail read in that poll rather than re-requested before each.
pub(crate) struct WatchClient<'a> {
    client:&'a AuthorizedForgeClient,cache:&'a ForgeResourceCache,context:&'a ForgeCacheContext,
    repository_endpoint:Option<String>,
    repository:Mutex<Option<(reqwest::header::HeaderMap,Vec<u8>,Validators)>>,
}
impl<'a> WatchClient<'a> {
    pub(crate) fn new(client:&'a AuthorizedForgeClient,cache:&'a ForgeResourceCache,context:&'a ForgeCacheContext)->Self {
        let repository_endpoint=noli_forge::origins::repository_endpoint(client.origin().provider,&noli_forge::origins::RepositorySelector::Stable(context.repository.id.clone())).ok();
        Self {client,cache,context,repository_endpoint,repository:Mutex::new(None)}
    }
    fn is_repository_read(&self,key:&str)->bool {
        self.repository_endpoint.as_deref().is_some_and(|endpoint| serde_json::from_str::<(String,serde_json::Value,serde_json::Value)>(key).is_ok_and(|(path,..)|path==endpoint))
    }
}
impl ForgeRequester for WatchClient<'_> {
    fn origin(&self)->&ForgeOrigin {self.client.origin()}
    fn native_account_evidence(&self, context: &ForgeCacheContext) -> std::result::Result<Option<noli_forge::transport::NativeAccountEvidence<'_>>, ForgeError> {
        self.client.native_account_evidence(context)
    }
    async fn request(&self,mut request:ApiRequest,cancel:&CancellationToken)->std::result::Result<ApiResponse,ForgeError> {
        self.client.ensure_current().await?;
        request.priority=Priority::Watcher;request.max_bytes=request.max_bytes.min(MAX_WATCH_BODY_BYTES);
        if request.is_graphql_read() {
            request.validators=Validators::default();
            let response=self.client.request(request,cancel).await?;
            self.client.ensure_current().await?;
            if cancel.is_cancelled() {return Err(ForgeError::Cancelled("Watch query cancelled.".into()));}
            if response.status!=200 || response.truncation.is_some() {return Err(ForgeError::Failed("Watch query requires a complete response.".into()));}
            serde_json::from_slice::<serde::de::IgnoredAny>(response.body.bytes()?).map_err(|_|ForgeError::Failed("Watcher requires valid JSON.".into()))?;
            return Ok(response);
        }
        let key=request.rest_read_cache_key().ok_or_else(||ForgeError::Input("Watchers only admit bounded native REST reads.".into()))?;
        let repository_read=self.is_repository_read(&key);
        let memo=if repository_read {self.repository.lock().clone()} else {None};
        if let Some((headers,body,validators))=memo {
            return Ok(ApiResponse {status:200,headers,body:ApiBody::Bytes(body),validators,truncation:None});
        }
        // The old byte-array representation keeps its own disposable key. A
        // new body must be observed before this private encoding can issue304.
        let key=format!("issues:watch:v2:{key}");
        let cache_error=|_|ForgeError::Failed("Native watcher cache is unavailable.".into());
        let ticket=self.cache.conditional_collection(self.context,&key).map_err(cache_error)?;
        request.validators=ticket.as_ref().map(|ticket|Validators {etag:ticket.validators().etag.clone(),last_modified:ticket.validators().last_modified.clone()}).unwrap_or_default();
        let response=self.client.request(request,cancel).await?;
        self.client.ensure_current().await?;
        if response.truncation.is_some() {return Err(ForgeError::Failed("Watcher requires a complete conditional response.".into()));}
        if cancel.is_cancelled() {return Err(ForgeError::Cancelled("Watch read cancelled.".into()));}
        let now=crate::reactor::now_ms();
        if response.status==304 {
            let ticket=ticket.ok_or_else(||ForgeError::Failed("Unsolicited watcher304.".into()))?;
            let cached=self.cache.confirm_collection_304::<CachedResponse>(self.context,&key,ticket,now).map_err(cache_error)?;
            let response=cached.data.response(cached.validators)?;
            if repository_read {*self.repository.lock()=Some((response.headers.clone(),response.body.bytes()?.to_vec(),response.validators.clone()));}
            self.client.ensure_current().await?;
            if cancel.is_cancelled() {return Err(ForgeError::Cancelled("Watch read cancelled.".into()));}
            return Ok(response);
        }
        if response.status!=200 || response.truncation.is_some() {return Err(ForgeError::Failed("Watcher requires a complete native response.".into()));}
        let body=response.body.bytes()?;
        if body.len()>MAX_WATCH_BODY_BYTES {return Err(ForgeError::Failed("Watcher response exceeds its bounded cache representation.".into()));}
        serde_json::from_slice::<serde::de::IgnoredAny>(body).map_err(|_|ForgeError::Failed("Watcher requires valid JSON.".into()))?;
        // Only pagination metadata survives. Set-Cookie and all authorization headers stay out.
        let pagination=["link","x-next-page","x-page","x-total-pages"];
        let header_bytes=pagination.iter().flat_map(|name|response.headers.get_all(*name).iter().map(move |value|name.len()+value.as_bytes().len())).sum::<usize>();
        if header_bytes>MAX_WATCH_HEADER_BYTES {return Err(ForgeError::Failed("Watcher pagination metadata exceeds its bounded cache representation.".into()));}
        let headers=pagination.into_iter().flat_map(|name|response.headers.get_all(name).iter().map(move |value|value.to_str().map(|value|(name.into(),value.into())))).collect::<std::result::Result<Vec<_>,_>>().map_err(|_|ForgeError::Failed("Invalid watcher pagination metadata.".into()))?;
        // Base64 is at most699052 bytes at the body cap, independent of JSON escapes
        // or UTF-8. The cache bounds the encoded watch key before I/O; bounded
        // pagination and validators leave the complete row below1MiB.
        let validators=ForgeValidators {etag:response.validators.etag.clone(),last_modified:response.validators.last_modified.clone()};
        let cached=CachedResponse {body:base64::engine::general_purpose::STANDARD.encode(body),headers};
        if repository_read {*self.repository.lock()=Some((response.headers.clone(),body.to_vec(),response.validators.clone()));}
        self.cache.store_collection(self.context,&key,cached,now,validators).map_err(cache_error)?;
        self.client.ensure_current().await?;
        if cancel.is_cancelled() {return Err(ForgeError::Cancelled("Watch read cancelled.".into()));}
        Ok(response)
    }
}

impl Runtime {
    pub(crate) fn task_watch_revision(&self)->watch::Receiver<u64> {self.task_watchers.changed.subscribe()}
    pub(super) fn start_task_watchers(self:&Arc<Self>) {
        // Recovery still seeds Waiting when the poller is already cancelled.
        let recovering=self.clone();
        self.task_watchers.workers.lock().push(tokio::spawn(async move {
            // Recovery also seeds the Waiting mirror: a thread whose agent watch
            // survived the restart reports Waiting before that watch's next poll.
            let wakes={let runtime=recovering.clone();tokio::task::spawn_blocking(move||{
                runtime.core().task_watch_recover_wakes()?;
                for thread in runtime.core().task_watch_agent_waiting_threads()? {runtime.publish_task_watches(&thread)?;}
                Ok::<(),Failure>(())
            }).await};
            if !matches!(wakes,Ok(Ok(()))) || recovering.task_watch_recovered().await.is_err() {tracing::warn!("Watcher recovery requires attention");return;}
            let runtime=Arc::downgrade(&recovering);drop(recovering);
            Self::run_task_watchers(runtime).await;
        }));
    }
    /// Startup recovery of interrupted validations, once, on the blocking pool,
    /// before the first sweep and before any install or Resume commits. No
    /// validation survives a restart: each is rolled back, so none is left
    /// validating or becomes eligible, and no live one is mistaken for a leftover.
    async fn task_watch_recovered(self:&Arc<Self>)->Result<()> {
        self.task_watchers.recovery.get_or_try_init(||async {
            #[cfg(test)]
            self.task_watchers.reach("recover").await;
            let runtime=self.clone();
            match tokio::task::spawn_blocking(move||runtime.core().task_watch_recover_validating()).await {
                Ok(Ok(_))=>Ok(()),
                _=>Err(Failure::internal("task_watch_recovery","Watch recovery requires attention.")),
            }
        }).await.map(|_|())
    }
    /// Runs a watch request, from its commit under the action lock to promotion
    /// or rollback, as one task the watcher service owns. The caller only awaits
    /// its result, so cancelling the request cannot strand a watch in
    /// `validating`; shutdown cancels the task and waits for it to settle. An
    /// install or Resume (`validating`) takes one of the bounded slots, refused
    /// at once when none is free, and commits only after startup recovery.
    async fn task_watch_owned<T:Send+'static>(self:&Arc<Self>,validating:bool,work:impl Future<Output=Result<T>>+Send+'static)->Result<T> {
        let slot=match validating {
            true=>Some(self.task_watchers.validations.clone().try_acquire_owned()
                .map_err(|_|Failure::other(ErrorClass::Unavailable,"task_watch_busy","Too many watch changes are being validated. Try again shortly."))?),
            false=>None,
        };
        let (sender,receiver)=tokio::sync::oneshot::channel();
        let runtime=self.clone();
        {
            // Checked under `admission`: `stop` cancels and closes the tracker under it.
            let _admission=self.task_watchers.admission.lock();
            if self.task_watchers.shutdown.is_cancelled() {return Err(interrupted());}
            self.task_watchers.requests.spawn(async move {
                let result=async {
                    if validating {
                        tokio::select! {biased;()=runtime.task_watchers.shutdown.cancelled()=>return Err(interrupted()),recovered=runtime.task_watch_recovered()=>recovered?}
                    }
                    work.await
                }.await;
                drop(slot);
                let _=sender.send(result);
            });
        }
        receiver.await.map_err(|_|interrupted())?
    }
    async fn run_task_watchers(runtime:Weak<Self>) {
        loop {
            let Some(runtime)=runtime.upgrade() else {return};
            let shutdown=runtime.task_watchers.shutdown.clone();
            if shutdown.is_cancelled() {return;}
            if let Err(_error)=runtime.task_watch_sweep().await {tracing::warn!("Watcher sweep could not commit its observation");}
            // Idle means idle: sleep until the next durable deadline, or until a
            // kick when nothing is scheduled. Every watch writer outside the sweep kicks.
            let next=runtime.task_watch_next_sweep().await.unwrap_or_else(|_error| {
                tracing::warn!("Watcher schedule could not be read");
                Some(SWEEP_BACKSTOP)
            });
            #[cfg(test)]
            runtime.task_watchers.sweeps.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
            tokio::select! {
                ()=shutdown.cancelled()=>return,
                ()=runtime.task_watchers.kick.notified()=>{},
                ()=async {match next {Some(delay)=>tokio::time::sleep(delay).await,None=>std::future::pending().await}}=>{},
            }
        }
    }
    /// Read once after a sweep, never per idle tick. Sleeps until the earliest
    /// due watch, pending wake candidate or finished agent watch to retire;
    /// wakes deferred by their budget wait.
    async fn task_watch_next_sweep(self:&Arc<Self>)->Result<Option<Duration>> {
        let runtime=self.clone();
        on_blocking(move||{
            let pending=runtime.core().task_watch_next_pending_ms()?;
            let due=runtime.core().task_watches_due(i64::MAX)?.first().map(|record|record.due_ms);
            let retire=runtime.core().task_watch_next_retirement_ms()?;
            let now=crate::reactor::now_ms();
            Ok(pending.into_iter().chain(due).chain(retire).min().map(|deadline| {
                Duration::from_millis(u64::try_from(deadline.saturating_sub(now)).unwrap_or(0)).max(SWEEP_BACKSTOP)
            }))
        }).await
    }
    async fn task_watch_sweep(self:&Arc<Self>)->Result<()> {
        // Finished agent watches leave first, a bounded batch per sweep; a
        // backlog is retired by the following sweeps. Retention never blocks polling.
        let runtime=self.clone();
        let retired=on_blocking(move||{
            for thread in runtime.core().task_watch_retire_agents(crate::reactor::now_ms())? {runtime.publish_task_watches(&thread)?;}
            Ok(())
        }).await;
        if retired.is_err() {tracing::warn!("Watcher retention requires attention");}
        let mut due=self.core_blocking(|core|Ok(core.task_watches_due(crate::reactor::now_ms())?)).await?.into_iter();
        let cancel=self.task_watchers.shutdown.child_token();
        let mut polls=tokio::task::JoinSet::new();
        let mut wakes=FuturesUnordered::new();
        let mut waking=HashSet::new();
        let mut pending=Vec::new().into_iter();
        let mut pending_after=None;
        let mut pending_exhausted=false;
        let mut pending_rewind=false;
        let mut failure=None;
        let mut refresh_at=tokio::time::Instant::now()+Duration::from_secs(5);
        let mut observation_epoch=0u64;
        // Two independent poll lanes and two wake futures in this worker. A held
        // supervisor never owns the completion loop or the other thread's action lock.
        let mut maps=vec![HashMap::new(),HashMap::new()];
        loop {
            let admission=async {
                // Futures need Send, not Sync. Keep exclusive ownership of this
                // worker's wake queue while admission awaits Core.
                let wakes=&mut wakes;
                self.task_watch_publish_completions().await?;
                if cancel.is_cancelled() {return Ok(());}
                while polls.len()<2 {
                    let Some(record)=due.next() else {break};
                    if self.task_watchers.active.lock().contains_key(&record.id) {continue;}
                    let mut observations=maps.pop().ok_or_else(||Failure::internal("task_watch_lane","Missing bounded poll lane."))?;
                    let runtime=self.clone();
                    let poll_cancel=cancel.child_token();
                    let epoch=observation_epoch;
                    self.task_watchers.active.lock().insert(record.id.clone(),(record.thread_id.clone(),poll_cancel.clone()));
                    polls.spawn(async move {
                        struct Active<'a> {service:&'a WatchService,id:&'a str}
                        impl Drop for Active<'_> {fn drop(&mut self) {self.service.active.lock().remove(self.id);}}
                        let active=Active {service:&runtime.task_watchers,id:&record.id};
                        let result=runtime.task_watch_poll(&record,&poll_cancel,&mut observations).await;
                        drop(active);
                        (record,poll_cancel,result,observations,epoch)
                    });
                }
                while !cancel.is_cancelled() && wakes.len()<MAX_IN_FLIGHT_WAKES {
                    let thread=match pending.next() {
                        Some(thread)=>thread,
                        None=>{
                            if pending_exhausted {
                                if !pending_rewind {break;}
                                pending_rewind=false;pending_after=None;
                            }
                            let after=pending_after.clone();
                            let page=self.core_blocking(move|core|Ok(core.task_watch_pending_threads(crate::reactor::now_ms(),after.as_deref())?)).await?;
                            if let Some(last)=page.last() {pending_after=Some(last.clone());}
                            pending_exhausted=page.is_empty();
                            pending=page.into_iter();
                            continue;
                        },
                    };
                    if waking.contains(&thread) {continue;}
                    waking.insert(thread.clone());
                    let wake_cancel=cancel.clone();
                    #[cfg(test)]
                    let traversal_control=self.task_watchers.traversal_control.lock().clone();
                    wakes.push(async move {
                        #[cfg(test)]
                        if let Some(control)=traversal_control {if !control.admit(&thread,&wake_cancel).await {return (thread,Ok(()));}}
                        let result=self.task_watch_wake(&thread,&wake_cancel).await;
                        (thread,result)
                    });
                }
                Ok(())
            }.await;
            if let Err(error)=admission {if failure.is_none() {failure=Some(error);}cancel.cancel();}
            if polls.is_empty() && wakes.is_empty() {break;}
            let completed=tokio::select! {
                ()=cancel.cancelled(),if !cancel.is_cancelled()=>Ok(()),
                Some(completed)=polls.join_next(),if !polls.is_empty()=>{
                    match completed {
                        Ok((record,poll_cancel,result,mut observations,epoch))=>{
                            if epoch!=observation_epoch {observations.clear();}
                            maps.push(observations);
                            let runtime=self.clone();
                            on_blocking(move||{
                                let failed=!poll_cancel.is_cancelled() && result.is_err();
                                if let Err(error)=&result && failed {runtime.task_watch_poll_failed(&record,error)?;}
                                // An unchanged observation moved only its deadline: nothing to publish.
                                let changed=failed || runtime.core().task_watch(&record.id)?.is_none_or(|current|current.revision!=record.revision);
                                if changed && let Some(thread)=record.thread_id.as_deref() {runtime.publish_task_watches(thread)?;}
                                Ok(())
                            }).await
                        },
                        Err(_)=>Err(Failure::internal("task_watch_poll","Native watch poll did not finish.")),
                    }
                },
                Some((thread,result))=wakes.next(),if !wakes.is_empty()=>{
                    waking.remove(&thread);
                    // One unavailable consumer must not cancel other admitted work.
                    if result.is_err() {tracing::warn!("Watcher wake requires attention");}
                    Ok(())
                },
                ()=self.task_watchers.kick.notified(),if !cancel.is_cancelled()=>{
                    // Refresh observations now, but finish this keyset pass before
                    // revisiting deferred owners or new owners behind its cursor.
                    pending_rewind=true;
                    #[cfg(test)]
                    if let Some(control)=self.task_watchers.traversal_control.lock().as_ref() {control.refreshed.send_modify(|revision|*revision=revision.saturating_add(1));}
                    observation_epoch=observation_epoch.wrapping_add(1);
                    for observations in &mut maps {observations.clear();}
                    refresh_at=tokio::time::Instant::now()+Duration::from_secs(5);
                    self.core_blocking(|core|Ok(core.task_watches_due(crate::reactor::now_ms())?)).await.map(|records| {due=records.into_iter();})
                },
                ()=tokio::time::sleep_until(refresh_at),if !cancel.is_cancelled()=>{
                    pending_rewind=true;
                    observation_epoch=observation_epoch.wrapping_add(1);
                    for observations in &mut maps {observations.clear();}
                    refresh_at=tokio::time::Instant::now()+Duration::from_secs(5);
                    self.core_blocking(|core|Ok(core.task_watches_due(crate::reactor::now_ms())?)).await.map(|records| {due=records.into_iter();})
                },
            };
            if let Err(error)=completed {if failure.is_none() {failure=Some(error);}cancel.cancel();}
            // Cancellation drains all futures. Pre-claim waits stop, but a claimed
            // native send finishes with its actual receipt and durable uncertainty.
        }
        failure.map_or(Ok(()),Err)
    }
    async fn task_watch_publish_completions(&self)->Result<()> {
        let after=self.core_blocking(|core|Ok(core.task_watch_event_head()?)).await?;
        self.task_watchers.changed.send_if_modified(|revision| {if *revision==after as u64 {false}else{*revision=after as u64;true}});
        Ok(())
    }
    async fn task_watch_dependencies(&self,reader:&WatchClient<'_>,context:&ForgeCacheContext,handle:&ForgeResourceHandle,cancel:&CancellationToken)->Result<WatchFact> {
        let (support,permission,targets)=noli_forge::task_watchers::issue_dependency_links(reader,context,handle,cancel).await.map_err(Failure::forge)?;
        let mut states=std::collections::BTreeMap::new();
        if matches!(support,ForgeFeatureSupport::Supported) && matches!(permission,ForgeAccountPermission::Allowed) {
            // Group targets by repository: one authority, client and repository
            // resolution per repository per poll, not per dependency.
            let mut by_repository=std::collections::BTreeMap::<String,(ForgeRepositoryRef,Vec<(String,ForgeResourceHandle)>)>::new();
            for (key,target) in targets {
                let repository=target.repository_ref();
                let group=serde_json::to_string(&repository).map_err(|_|Failure::internal("task_watch_dependency","Dependency repository cannot be encoded."))?;
                by_repository.entry(group).or_insert_with(||(repository,Vec::new())).1.push((key,target));
            }
            for (repository,targets) in by_repository.into_values() {
                // The relation permits discovery, not an account or repository authority switch.
                let owner=ForgeReadOwner::Repository {repository,account:context.account.clone()};
                let authority=self.forge_read_authority_with_priority(&owner,Priority::Watcher,cancel).await?;
                let accounts=self.forge_accounts();
                let client=accounts.client_for_repository_with_priority(&authority.repository,Priority::Watcher,cancel).await.map_err(Failure::forge)?;
                let target_context=client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
                let wrapped=WatchClient::new(&client,accounts.resource_cache(),&target_context);
                let mut observed=Vec::with_capacity(targets.len());
                for (key,target) in targets {
                    target.validate_for(&target_context).map_err(|message|Failure::input("task_watch_dependency",message))?;
                    let read=ForgeIssueRead::Detail {handle:target};
                    let response=noli_forge::forge_issues::read(&wrapped,&target_context,&read,cancel).await;
                    let state=match response {
                        Ok(data)=>{
                            noli_forge::forge_issues::validate_data(&target_context,&read,&data).map_err(Failure::forge)?;
                            let ForgeIssueData::Detail(issue)=data else {return Err(Failure::internal("task_watch_dependency","Dependency read returned another resource."))};
                            serde_json::json!({"availability":"available","state":issue.state})
                        },
                        Err(ForgeError::NotFound(_))=>serde_json::json!({"availability":"unavailable"}),
                        Err(ForgeError::Auth(_)|ForgeError::PermissionDenied(_))=>serde_json::json!({"availability":"permission_lost"}),
                        Err(error)=>return Err(Failure::forge(error)),
                    };
                    observed.push((key,state));
                }
                // States from this repository are accepted only if its authority held throughout.
                self.ensure_forge_read_authority_with_priority(&owner,&authority,Priority::Watcher,cancel).await?;
                client.ensure_current().await.map_err(Failure::forge)?;
                states.extend(observed);
            }
        }
        noli_forge::task_watchers::fact("dependencies",&(&support,&permission,&states),EventClass::IssueDependencies,AuthorRole::System,true,states.len().max(1) as u32).map_err(Failure::forge)
    }
    async fn task_watch_poll(self:&Arc<Self>,record:&WatchRecord,cancel:&CancellationToken,observations:&mut HashMap<String,std::result::Result<noli_forge::task_watchers::WatchObservation,ForgeError>>)->Result<()> {
        if let Some(thread)=record.thread_id.clone() {
            let (runtime,project)=(self.clone(),record.project_id.clone());
            let stopped=on_blocking(move||{
                let summary=runtime.summary(&thread)?;
                if summary.state==ThreadState::Archived || summary.settlement.settled || summary.project_id.as_deref()!=Some(&project) {
                    runtime.core().task_watch_cancel_thread(&thread)?;return Ok(true);
                }
                Ok(false)
            }).await?;
            if stopped {return Ok(());}
        } else {
            let (runtime,project)=(self.clone(),noli_core::ProjectId::new(&record.project_id));
            let project=on_blocking(move||Ok(runtime.core().project(&project)?)).await?;
            if project.repository.as_ref().and_then(RepositoryIdentity::repository_ref).as_ref()!=Some(&record.context.repository) {return Err(Failure::conflict("task_watch_project","Watched project repository changed."));}
        }
        if let WatchTarget::Attempt {attempt_id}=&record.target {
            let (runtime,record,attempt_id)=(self.clone(),record.clone(),attempt_id.clone());
            return on_blocking(move||{
                let attempt=runtime.core().task_attempt(&attempt_id)?.ok_or_else(||Failure::input("task_attempt_missing","Watched attempt no longer exists."))?;
                if Some(attempt.association.thread_id.as_str())!=record.thread_id.as_deref() {return Err(Failure::conflict("task_watch_owner","Attempt thread changed."));}
                let thread=ThreadId::new(&attempt.association.thread_id);
                let admission=runtime.core().task_admission(&attempt_id)?;
                let signals=(attempt.phase,runtime.core().has_live_inputs(&thread)?,runtime.core().task_watch_latest_prompt(&thread)?,admission.as_ref().map(|a|(a.state,a.revision)));
                let fact=noli_forge::task_watchers::fact("attempt_state",&signals,EventClass::AttemptState,AuthorRole::System,true,1).map_err(Failure::forge)?;
                runtime.core().task_watch_observe(&record,vec![fact],matches!(attempt.phase,TaskSagaPhase::Compensated),crate::reactor::now_ms())?;
                Ok(())
            }).await;
        }
        if let (WatchTarget::Issue{..},Some(attempt_id),Some(thread))=(&record.target,&record.attempt_id,&record.thread_id) {
            let result=self.task_snapshot_refresh_watched(thread,attempt_id,cancel).await?;
            let (runtime,followed)=(self.clone(),record.clone());
            let Some(current)=on_blocking(move||Ok(runtime.core().task_watch_follow_snapshot(&followed)?)).await? else {return Ok(())};
            if result.status.availability!=TaskSnapshotAvailability::Available {
                let runtime=self.clone();
                return on_blocking(move||{runtime.core().task_watch_observe(&current,vec![],false,crate::reactor::now_ms())?;Ok(())}).await;
            }
            let WatchTarget::Issue{handle}=&current.target else {unreachable!("snapshot follower only accepts issue watches")};
            let accounts=self.forge_accounts();
            let client=accounts.client_for_repository_with_priority(&current.context.repository,Priority::Watcher,cancel).await.map_err(Failure::forge)?;
            if client.cache_context(&current.context.repository).await.map_err(Failure::forge)?!=current.context {return Err(Failure::conflict("task_watch_context","Issue watcher authority changed."));}
            let reader=WatchClient::new(&client,accounts.resource_cache(),&current.context);
            let allowlist=self.task_watch_allowlist(&current.project_id).await?;
            let mut observed=noli_forge::task_watchers::issue_events(&reader,&current.context,handle,&allowlist,cancel).await.map_err(Failure::forge)?;
            observed.facts.push(self.task_watch_dependencies(&reader,&current.context,handle,cancel).await?);
            client.ensure_current().await.map_err(Failure::forge)?;
            // The attempt recheck, cancellation fence and observation run together.
            let (runtime,attempt_id,handle,cancel)=(self.clone(),attempt_id.clone(),handle.clone(),cancel.clone());
            return on_blocking(move||{
                let latest=runtime.core().task_attempt(&attempt_id)?.ok_or_else(||Failure::input("task_attempt_missing","Watched attempt disappeared."))?;
                if cancel.is_cancelled() || !latest.association.issue.same_resource(&handle) {return Ok(())}
                runtime.core().task_watch_observe(&current,observed.facts,false,crate::reactor::now_ms())?;
                Ok(())
            }).await;
        }
        let owner=read_owner(record);
        let authority=self.forge_read_authority_with_priority(&owner,Priority::Watcher,cancel).await?;
        let accounts=self.forge_accounts();
        let client=accounts.client_for_repository_with_priority(&authority.repository,Priority::Watcher,cancel).await.map_err(Failure::forge)?;
        let context=client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        if context!=record.context {return Err(Failure::conflict("task_watch_context","Watcher account or repository authorization changed."));}
        let reader=WatchClient::new(&client,accounts.resource_cache(),&context);
        if record.agent_until.is_some() {
            let previous=(!record.native_cursor.is_null()).then_some(&record.native_cursor);
            let observed=match &record.target {
                target if record.agent_until==Some(WatchUntil::PipelineSuccess)=>noli_forge::review_watch::read_pipeline_native(&reader,&context,target,previous,cancel).await,
                WatchTarget::Review {handle,..}=>noli_forge::review_watch::read_native(&reader,&context,handle,previous,record.agent_until==Some(WatchUntil::Ready),crate::reactor::now_ms(),cancel).await,
                WatchTarget::GitRef {git_ref,..}=>noli_forge::review_watch::read_ci_native(&reader,&context,git_ref,previous,cancel).await,
                WatchTarget::Ci {handle}=>noli_forge::review_watch::read_run_native(&reader,&context,handle,previous,cancel).await,
                _=>return Err(Failure::input("forge_watch_target","Agent watch requires a review, git ref, or exact pipeline.")),
            };
            self.ensure_forge_read_authority_with_priority(&owner,&authority,Priority::Watcher,cancel).await?;
            client.ensure_current().await.map_err(Failure::forge)?;
            let (runtime,record,cancel)=(self.clone(),record.clone(),cancel.clone());
            return on_blocking(move||{
                if cancel.is_cancelled() {return Ok(());}
                match observed {
                    Ok(value)=>{runtime.core().task_watch_observe_native(&record,noli_core::task_watchers::NativeWatchObservation {
                        cursor:value.cursor,checks_digest:value.checks_digest,green:value.green,
                        pipeline_failed:value.pipeline_failed,pipeline_link:value.pipeline_link,
                        unresolved_threads:value.unresolved_threads,behind:value.behind,dirty:value.dirty,merged:value.merged,closed:value.closed,
                        events:value.events.into_iter().map(|event|noli_core::task_watchers::NativeWatchEvent {key:event.key,class:event.class,summary:event.summary,link:event.link,needs_action:event.needs_action}).collect(),
                    },crate::reactor::now_ms())?;},
                    Err(ForgeError::Cancelled(_))=>{},
                    Err(error)=>{
                        let state=match error {ForgeError::Auth(_)|ForgeError::PermissionDenied(_)|ForgeError::NotFound(_)=>WatchState::Paused,ForgeError::Unsupported(_)|ForgeError::Input(_)=>WatchState::Failed,_=>WatchState::Offline};
                        runtime.core().task_watch_failure(&record,state,None,watch_failure_reason(&Failure::forge(error)),crate::reactor::now_ms())?;
                    },
                }
                Ok(())
            }).await;
        }
        let allowlist=self.task_watch_allowlist(&record.project_id).await?;
        let key=serde_json::to_string(&(&context,&record.target,&allowlist)).map_err(|_|Failure::internal("task_watch_key","Watch key cannot be encoded."))?;
        let observation=if let Some(observed)=observations.get(&key) {observed.clone()} else {
            let observed=match &record.target {
                WatchTarget::Issue{handle}=>match noli_forge::task_watchers::issue(&reader,&context,handle,&allowlist,cancel).await {
                    Ok(mut observed)=>{observed.facts.push(self.task_watch_dependencies(&reader,&context,handle,cancel).await?);Ok(observed)},
                    Err(error)=>Err(error),
                },
                WatchTarget::Ci{handle}=>noli_forge::task_watchers::ci(&reader,&context,handle,cancel).await,
                WatchTarget::Review{handle,classes}=>noli_forge::review_watch::read(&reader,&context,handle,classes,&allowlist,cancel).await.map(|observed|noli_forge::task_watchers::WatchObservation {facts:observed.facts,terminal:observed.terminal,issue:None}),
                WatchTarget::Backlog{query,..}=>noli_forge::task_watchers::backlog(&reader,&context,query,cancel).await,
                WatchTarget::GitRef{..}=>Err(ForgeError::Input("Git-ref watches require an agent policy.".into())),
                WatchTarget::Attempt{..}=>unreachable!("attempt observation returned above"),
            };
            if !matches!(observed,Err(ForgeError::Cancelled(_))) {observations.insert(key,observed.clone());}
            observed
        };
        self.ensure_forge_read_authority_with_priority(&owner,&authority,Priority::Watcher,cancel).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        let (runtime,record,cancel)=(self.clone(),record.clone(),cancel.clone());
        on_blocking(move||{
            if cancel.is_cancelled() {return Ok(());}
            let now=crate::reactor::now_ms();
            match observation {
                Ok(observed)=>{
                    runtime.core().task_watch_observe(&record,observed.facts,observed.terminal,now)?;
                },
                Err(error)=>{
                    let state=match error {
                        ForgeError::Auth(_)|ForgeError::PermissionDenied(_)|ForgeError::NotFound(_)=>WatchState::Paused,
                        ForgeError::Unsupported(_)|ForgeError::Input(_)=>WatchState::Failed,
                        ForgeError::Cancelled(_)=>return Ok(()),
                        _=>WatchState::Offline,
                    };
                    runtime.core().task_watch_failure(&record,state,None,watch_failure_reason(&Failure::forge(error)),now)?;
                }
            }
            Ok(())
        }).await
    }
    /// Records a poll that failed outside its provider observation (source,
    /// authority or client). Blocking: callers run it on the blocking pool.
    fn task_watch_poll_failed(&self,record:&WatchRecord,error:&Failure)->Result<()> {
        self.core().task_watch_failure(record,poll_failure_state(&read_owner(record),error),None,watch_failure_reason(error),crate::reactor::now_ms())?;
        Ok(())
    }
    async fn task_watch_allowlist(self:&Arc<Self>,project:&str)->Result<Vec<String>> {
        let (runtime,project)=(self.clone(),project.to_owned());
        on_blocking(move||Ok(runtime.core().task_watch_allowlist(&project)?)).await
    }
    fn task_watch_wake_eligible(&self,thread:&str,sup:&crate::runtime::Supervisor)->Result<bool> {
        let summary=self.summary(thread)?;
        let ready={
            let state=sup.state.lock();
            summary.state==ThreadState::Active && !summary.settlement.settled && summary.pending_finish.is_none()
                && summary.snoozed_until_ms.is_none_or(|until|until<=crate::reactor::now_ms())
                && state.live.process==ProcessState::Live && !state.busy() && !state.failed && !state.maintenance && !state.committing
                && state.live.session.as_ref().is_some_and(|session|session.activity==SessionActivity::Idle)
        };
        Ok(ready && !self.core().has_live_inputs(&ThreadId::new(thread))?)
    }
    async fn task_watch_wake(self:&Arc<Self>,thread:&str,cancel:&CancellationToken)->Result<()> {
        if cancel.is_cancelled() {return Ok(());}
        let (runtime,owner)=(self.clone(),thread.to_owned());
        let sup=on_blocking(move||runtime.thread_supervisor(&owner)).await?;
        // Native synchronization and delivery retain the existing per-thread
        // action serialization. No state/session guard crosses a Core wait.
        let Some(_action)=Self::try_lock_settled(&sup) else {return Ok(())};
        let (runtime,owner,supervisor)=(self.clone(),thread.to_owned(),sup.clone());
        if !on_blocking(move||runtime.task_watch_wake_eligible(&owner,&supervisor)).await? {return Ok(());}
        let synchronized=tokio::select! {biased;()=cancel.cancelled()=>return Ok(()),result=self.synchronize_if_available(thread,&sup)=>result?};
        if !synchronized {return Ok(());}
        let (runtime,owner,supervisor,cancel)=(self.clone(),thread.to_owned(),sup.clone(),cancel.clone());
        let wake=on_blocking(move||{
            if cancel.is_cancelled() || !runtime.task_watch_wake_eligible(&owner,&supervisor)? {return Ok(None);}
            let wake=runtime.core().task_watch_claim_wake(&owner,crate::reactor::now_ms())?;
            if wake.is_none() {runtime.publish_task_watches(&owner)?;}
            Ok(wake)
        }).await?;
        let Some(wake)=wake else {return Ok(())};
        // Each value is a locally generated ID, closed enum or count. No title, body, URL or label.
        // The human-facing origin carries the journal's bounded status and link
        // instead, so the timeline shows a system row, never this envelope.
        let sent=async {
            let summaries=wake.events.iter().map(|event|serde_json::json!({"watch_id":event.watch_id,"event_id":event.sequence,"class":event.event_class,"author_role":event.author_role,"count":event.count})).collect::<Vec<_>>();
            let text=serde_json::to_string(&summaries).map_err(|_|Failure::internal("task_watch_prompt","Watch summary encoding failed."))?;
            let origin=TurnOrigin::ForgeWatch {wake_id:wake.id.clone(),events:wake.events.iter().map(|event|WatchWakeEvent {
                watch_id:event.watch_id.clone(),event_id:event.sequence,class:event.event_class,count:event.count,
                summary:event.native.as_ref().map(|native|native.summary.clone()),
                link:event.native.as_ref().and_then(|native|native.link.clone()),
            }).collect()};
            self.send_locked(thread,&sup,text,Some(String::new()),Vec::new(),PromptDelivery::Prompt,true,Some(origin),None,None,None).await
        }.await;
        let (runtime,owner,delivered)=(self.clone(),thread.to_owned(),sent.is_ok());
        on_blocking(move||{
            runtime.core().task_watch_finish_wake(&wake.id,delivered)?;
            runtime.publish_task_watches(&owner)
        }).await?;
        sent.map(|_|())
    }
    fn publish_task_watches(&self,thread:&str)->Result<()> {
        let waiting=self.core().task_watch_agent_active(thread)?;
        {let mut threads=self.task_watchers.waiting.lock();if waiting {threads.insert(thread.into());} else {threads.remove(thread);}}
        let supervisor=self.sessions.lock().get(thread).cloned();
        if let Some(sup)=supervisor {self.refresh_activity_with(thread,&sup,None)?;}
        self.emit_live(thread,LiveEvent::TaskWatches {watches:self.core().task_watch_summaries(thread)?});
        self.refresh_forge_task(thread);Ok(())
    }
    pub(super) async fn task_watch_prepare(self:&Arc<Self>,request:&TaskWatcherInstall)->Result<PreparedTaskWatch> {
        let association=&request.association;
        let attempt=self.core().task_attempt(&association.attempt_id)?.ok_or_else(||Failure::input("task_attempt_missing","The task attempt no longer exists."))?;
        if &attempt.association!=association || !matches!(attempt.phase,TaskSagaPhase::Seed|TaskSagaPhase::Watcher|TaskSagaPhase::Active) {return Err(Failure::conflict("task_watch_association","The task association changed before watcher installation."));}
        let admission=self.core().task_admission(&association.attempt_id)?.ok_or_else(||Failure::conflict("task_admission_missing","The task has no durable admission."))?;
        if !matches!(admission.state,TaskAdmissionState::Reserved|TaskAdmissionState::Active) {return Err(Failure::conflict("task_watch_inactive","Stopped or uncertain attempts cannot install watchers."));}
        let status=self.core().task_snapshot_status(&association.attempt_id)?.ok_or_else(||Failure::conflict("task_snapshot_missing","Capture the current task issue before installing its watcher."))?;
        let repository=association.issue.repository_ref();
        let owner=ForgeReadOwner::Repository {repository:repository.clone(),account:association.issue.account.clone()};
        let cancel=self.omp_setup.shutdown.child_token();
        let authority=self.forge_read_authority_with_priority(&owner,Priority::Watcher,&cancel).await?;
        let client=self.forge_accounts().client_for_repository_with_priority(&repository,Priority::Watcher,&cancel).await.map_err(Failure::forge)?;
        let context=client.cache_context(&repository).await.map_err(Failure::forge)?;
        if context!=status.context || status.availability!=TaskSnapshotAvailability::Available {return Err(Failure::conflict("task_watch_context","The captured task issue is unavailable or belongs to another authorization."));}
        Ok(PreparedTaskWatch {attempt,admission,status,owner,authority,client})
    }

    /// Caller holds action -> projects -> profiles. These awaits only recapture
    /// local repository/account state; provider acquisition belongs in prepare.
    pub(super) async fn task_watch_install(self:&Arc<Self>,request:&TaskWatcherInstall,prepared:&PreparedTaskWatch)->Result<String> {
        let association=&request.association;
        if &prepared.attempt.association!=association
            || self.derive_forge_read_authority(&prepared.owner).await?!=prepared.authority {
            return Err(Failure::conflict("task_watch_context","The task repository source changed before watcher installation."));
        }
        prepared.client.ensure_current().await.map_err(Failure::forge)?;
        if self.omp_setup.shutdown.is_cancelled()
            || self.core().task_attempt(&association.attempt_id)?.as_ref()!=Some(&prepared.attempt)
            || self.core().task_admission(&association.attempt_id)?.as_ref()!=Some(&prepared.admission)
            || self.core().task_snapshot_status(&association.attempt_id)?.as_ref()!=Some(&prepared.status) {
            return Err(Failure::conflict("task_watch_context","The task phase, admission or snapshot changed before watcher installation."));
        }
        let context=&prepared.status.context;
        let now=crate::reactor::now_ms();
        self.core().task_watch_install(association,WatchTarget::Issue {handle:association.issue.clone()},context,now)?;
        self.core().task_watch_install(association,WatchTarget::Attempt {attempt_id:association.attempt_id.clone()},context,now)?;
        self.task_watchers.kick.notify_one();
        Ok(association.attempt_id.as_str().into())
    }
    pub(crate) async fn task_watch_remove(self:&Arc<Self>,attempt_id:&TaskAttemptId,id:&str)->Result<()> {
        if id!=attempt_id.as_str() {return Err(Failure::conflict("task_watch_owner","Watcher group belongs to another attempt."));}
        self.core().task_watches_remove_attempt(attempt_id)?;Ok(())
    }
    pub(crate) async fn task_watch_install_repository(self:&Arc<Self>,project_id:&str,target:WatchTarget,cancel:&CancellationToken)->Result<WatchRecord> {
        let repository=match &target {WatchTarget::Issue{handle}|WatchTarget::Ci{handle}=>handle.repository_ref(),WatchTarget::Backlog{repository,..}=>repository.clone(),_=>return Err(Failure::input("task_watch_target","Repository subscriptions require issue, CI or backlog resources."))};
        let project=self.core().project(&noli_core::ProjectId::new(project_id))?;
        if project.repository.as_ref().and_then(RepositoryIdentity::repository_ref).as_ref()!=Some(&repository) {return Err(Failure::conflict("task_watch_project","Resource does not belong to this project's repository."));}
        let binding=self.core().forge_actor_binding(&repository)?.ok_or_else(||Failure::input("task_watch_account","Select the project's acting account."))?;
        let owner=ForgeReadOwner::Repository {repository,account:binding.account};
        let authority=self.forge_read_authority_with_priority(&owner,Priority::Watcher,cancel).await?;
        let client=self.forge_accounts().client_for_repository_with_priority(&authority.repository,Priority::Watcher,cancel).await.map_err(Failure::forge)?;
        let context=client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        self.ensure_forge_read_authority_with_priority(&owner,&authority,Priority::Watcher,cancel).await?;
        if cancel.is_cancelled() {return Err(Failure::forge(ForgeError::Cancelled("Repository watch cancelled.".into())));}
        let current=self.core().project(&noli_core::ProjectId::new(project_id))?;
        if current.repository!=project.repository {return Err(Failure::conflict("task_watch_project","Project changed before watch installation."));}
        let watch=self.core().task_watch_install_owned(&WatchOwner {attempt_id:None,thread_id:None,project_id:project_id.into(),context},target,crate::reactor::now_ms())?;
        self.task_watchers.kick.notify_one();Ok(watch)
    }
    pub(crate) async fn task_watch_install_target(self:&Arc<Self>,thread:&str,target:WatchTarget)->Result<WatchSummary> {
        let sup=self.thread_supervisor(thread)?;
        let before=self.summary(thread)?;
        if watch_inactive(&before) {return Err(Failure::conflict("task_watch_inactive","Resume this thread before installing a watch."));}
        let project_id=before.project_id.clone().ok_or_else(||Failure::input("task_watch_project","Attach the thread to a repository project."))?;
        // Git source discovery, installation membership and the cache context run
        // without the thread's action lock. Under it, only the thread is rechecked
        // and a `validating` watch, which nothing polls or wakes, is committed; the
        // full source is validated again after the commit, without the lock.
        let cancel=self.task_watchers.shutdown.clone();
        let owner=ForgeReadOwner::Thread {thread_id:thread.into()};
        let authority=self.forge_read_authority_with_priority(&owner,Priority::Interactive,&cancel).await?;
        let client=self.forge_accounts().client_for_repository_with_priority(&authority.repository,Priority::Interactive,&cancel).await.map_err(Failure::forge)?;
        let context=client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        #[cfg(test)]
        self.task_watchers.reach("lock").await;
        let (runtime,thread)=(self.clone(),thread.to_owned());
        self.task_watch_owned(true,async move {
            let (record,inserted)={
                let _action=tokio::select! {biased;()=cancel.cancelled()=>return Err(interrupted()),action=sup.action.lock()=>action};
                let (store,thread)=(runtime.clone(),thread.clone());
                on_blocking(move||{
                    let summary=store.summary(&thread)?;
                    if watch_inactive(&summary) {return Err(Failure::conflict("task_watch_inactive","Resume this thread before installing a watch."));}
                    if summary.project_id!=before.project_id || summary.workspace!=before.workspace {
                        return Err(Failure::conflict("task_watch_context","The thread's repository source changed before watch installation."));
                    }
                    let attempt_id=match &target {WatchTarget::Attempt{attempt_id}=>{
                        let attempt=store.core().task_attempt(attempt_id)?.ok_or_else(||Failure::input("task_attempt_missing","Attempt no longer exists."))?;
                        if attempt.association.thread_id!=thread {return Err(Failure::conflict("task_watch_owner","Attempt belongs to another thread."));}Some(attempt_id.clone())
                    },WatchTarget::Review{..}=>store.core().task_attempt_for_thread(&thread)?.map(|attempt|attempt.association.attempt_id),_=>None};
                    let committed=store.core().task_watch_install_validating(&WatchOwner {attempt_id,thread_id:Some(thread.clone()),project_id,context},target,crate::reactor::now_ms())?;
                    #[cfg(test)]
                    tokio::runtime::Handle::current().block_on(store.task_watchers.reach("commit"));
                    Ok(committed)
                }).await?
            };
            // Only the request that inserted the watch promotes or removes it. Core
            // refuses an install while another validates, so one finding it stored
            // reports an already validated watch, changing nothing.
            runtime.task_watch_validate(&thread,&owner,&authority,&client,inserted.then(||record.clone()),&cancel).await?;
            runtime.task_watch_summary(&thread,&record.id)
        }).await
    }
    /// Validates a commit made under the action lock, without the lock: the full
    /// source derivation (branch, Git config and remotes, Core mappings,
    /// installation membership, acting account) must still yield the authority the
    /// commit used, and the client must still be current. `committed`, a
    /// `validating` watch this request committed, is then promoted to `active`
    /// (due now) or rolled back, both fenced on the generation its commit
    /// produced; a control in between wins and this returns `task_watch_changed`.
    /// Shutdown fails the validation, so the commit is rolled back.
    async fn task_watch_validate(self:&Arc<Self>,thread:&str,owner:&ForgeReadOwner,authority:&super::forge_reads::ForgeReadAuthority,
        client:&AuthorizedForgeClient,committed:Option<WatchRecord>,cancel:&CancellationToken)->Result<()> {
        let validated=async {
            #[cfg(test)]
            self.task_watchers.reach("validate").await;
            if cancel.is_cancelled() {return Err(interrupted());}
            match self.forge_read_authority_with_priority(owner,Priority::Interactive,cancel).await {
                Ok(current) if current==*authority=>client.ensure_current().await.map_err(Failure::forge),
                Ok(_)=>Err(Failure::conflict("task_watch_context","The repository source or acting account changed while the watch was committed. Try again.")),
                Err(error)=>Err(error),
            }
        };
        let validated=tokio::select! {biased;()=cancel.cancelled()=>Err(interrupted()),result=validated=>result};
        let Some(committed)=committed else {return validated};
        let (store,watched)=(self.clone(),thread.to_owned());
        let settled=on_blocking(move||{
            let core=store.core();
            match validated {
                Ok(())=>{core.task_watch_promote(&watched,&committed.id,committed.authority_generation,crate::reactor::now_ms())?;store.task_watchers.kick.notify_one();Ok(())},
                Err(error)=>{
                    // A control made meanwhile wins over the rollback, as over the promotion.
                    if !core.task_watch_reject_validation(&watched,&committed.id,committed.authority_generation)? {return Err(validation_changed());}
                    // A Resume rolled back to an eligible state must be scheduled again.
                    if matches!(committed.validating_from,Some(WatchState::Active|WatchState::Offline)) {store.task_watchers.kick.notify_one();}
                    Err(error)
                },
            }
        }).await;
        self.publish_task_watches(thread)?;
        settled
    }
    fn task_watch_summary(&self,thread:&str,id:&str)->Result<WatchSummary> {
        self.core().task_watch_summaries(thread)?.into_iter().find(|watch|watch.id==id)
            .ok_or_else(||Failure::conflict("task_watch_changed","The watch was removed meanwhile. Refresh and try again."))
    }
    ///173 calls this after native acknowledgment with its captured actor context.
    /// No supervisor action lock: reconciliation may already hold it.
    pub(crate) fn task_watch_install_created_review(&self,thread:&str,handle:ForgeResourceHandle,context:&ForgeCacheContext)->Result<Option<WatchRecord>> {
        let Some(attempt)=self.core().task_attempt_for_thread(thread)? else {return Ok(None)};
        let summary=self.summary(thread)?;
        if summary.state==ThreadState::Archived || summary.settlement.settled || attempt.phase!=TaskSagaPhase::Active || summary.project_id.as_deref()!=Some(attempt.association.project_id.as_str()) {return Err(Failure::conflict("task_watch_inactive","The task no longer permits review watches."));}
        handle.validate_for(context).map_err(|message|Failure::input("task_watch_context",message))?;
        if let Some(existing)=self.core().task_watch_review_for_attempt(thread,&attempt.association.attempt_id,&handle)? {return Ok(Some(existing));}
        let target=WatchTarget::Review {handle,classes:vec![ReviewWatchClass::Review,ReviewWatchClass::Comment,ReviewWatchClass::Checks,ReviewWatchClass::Conflict]};
        let record=self.core().task_watch_install_owned(&WatchOwner {attempt_id:Some(attempt.association.attempt_id),thread_id:Some(thread.into()),project_id:attempt.association.project_id,context:context.clone()},target,crate::reactor::now_ms())?;
        self.task_watchers.kick.notify_one();self.publish_task_watches(thread)?;Ok(Some(record))
    }
    pub(crate) async fn task_watch_control_request(self:&Arc<Self>,thread:&str,id:&str,action:WatchAction)->Result<WatchSummary> {
        let sup=self.thread_supervisor(thread)?;
        self.summary(thread)?;
        // Resume re-acquires provider authority without the thread's action lock.
        // It commits `validating`, fenced on the generation and state it decided
        // from so it never undoes a Stop or Pause made meanwhile, and promotes the
        // watch only after validating the source again, without the lock.
        let cancel=self.task_watchers.shutdown.clone();
        let resume=if action==WatchAction::Resume {
            let watch=self.core().task_watch(id)?.ok_or_else(||Failure::input("task_watch_missing","Watch no longer exists."))?;
            if watch.state==WatchState::Validating {return Err(Failure::conflict("task_watch_changed","The watch is already being validated."));}
            let owner=read_owner(&watch);let authority=self.forge_read_authority_with_priority(&owner,Priority::Interactive,&cancel).await?;
            let client=self.forge_accounts().client_for_repository_with_priority(&authority.repository,Priority::Interactive,&cancel).await.map_err(Failure::forge)?;
            if client.cache_context(&authority.repository).await.map_err(Failure::forge)?!=watch.context {return Err(Failure::conflict("task_watch_context","Reinstall this watch after the account or repository change."));}
            Some((owner,authority,client,(watch.authority_generation,watch.state)))
        } else {None};
        #[cfg(test)]
        self.task_watchers.reach("lock").await;
        let (runtime,thread,id)=(self.clone(),thread.to_owned(),id.to_owned());
        let validating=resume.is_some();
        self.task_watch_owned(validating,async move {
            let observed=resume.as_ref().map(|(..,observed)|*observed);
            let committed={
                let _action=tokio::select! {biased;()=cancel.cancelled()=>return Err(interrupted()),action=sup.action.lock()=>action};
                let (store,thread,id)=(runtime.clone(),thread.clone(),id.clone());
                on_blocking(move||{store.summary(&thread)?;Ok(store.core().task_watch_control(&thread,&id,action,observed)?)}).await?
            };
            match resume {
                Some((owner,authority,client,_))=>runtime.task_watch_validate(&thread,&owner,&authority,&client,Some(committed),&cancel).await?,
                None=>{runtime.task_watchers.cancel_thread(&thread);runtime.publish_task_watches(&thread)?;},
            }
            runtime.task_watch_summary(&thread,&id)
        }).await
    }
    pub(crate) async fn task_watch_target_for_thread(self:&Arc<Self>,thread:&str,id:&str,cancel:&CancellationToken)->Result<(WatchTarget,TaskWatchReadGuard)> {
        let mut watch=self.core().task_watch(id)?.ok_or_else(||Failure::input("task_watch_missing","Watch no longer exists."))?;
        // A validating watch's source is not yet confirmed, so it authorizes no read.
        if watch.thread_id.as_deref()!=Some(thread) || watch.state==WatchState::Validating || (watch.agent_until.is_none() && matches!(watch.state,WatchState::Cancelled|WatchState::Terminal)) {return Err(Failure::conflict("task_watch_scope","This watch does not authorize this thread's read."));}
        self.summary(thread)?;
        let authority=if let (WatchTarget::Issue{..},Some(attempt))=(&watch.target,&watch.attempt_id) {
            let guard=self.task_snapshot_capture_read_guard(thread,attempt,cancel).await?;
            let sequence=self.core().task_snapshot_status(attempt)?.ok_or_else(||Failure::input("task_snapshot_missing","Canonical snapshot no longer exists."))?.snapshot_sequence;
            watch=self.core().task_watch(id)?.ok_or_else(||Failure::input("task_watch_missing","Watch no longer exists."))?;
            watch=self.core().task_watch_follow_snapshot(&watch)?.ok_or_else(||Failure::conflict("task_watch_changed","Watch changed while resolving its resource."))?;
            TaskWatchReadAuthority::Snapshot {guard,sequence}
        } else {
            let owner=read_owner(&watch);
            let source=self.forge_read_authority(&owner).await?;
            let lease=self.forge_accounts().cache_lease_for_repository(&source.repository).await.map_err(Failure::forge)?;
            TaskWatchReadAuthority::Forge {owner,source,lease}
        };
        // Frontier hashes are polling state, not retained read authority.
        watch.frontier.clear();
        let guard=TaskWatchReadGuard {watch,authority};
        self.ensure_task_watch_read_guard(thread,&guard,cancel).await?;
        Ok((guard.watch.target.clone(),guard))
    }
    fn task_watch_read_guard_current(&self,thread:&str,guard:&TaskWatchReadGuard,cancel:&CancellationToken)->Result<()> {
        let summary=self.summary(thread)?;
        let current=self.core().task_watch(&guard.watch.id)?.ok_or_else(||Failure::input("task_watch_missing","Watch no longer exists."))?;
        if cancel.is_cancelled() || summary.state==ThreadState::Archived || summary.settlement.settled
            || current.thread_id.as_deref()!=Some(thread) || current.thread_id!=guard.watch.thread_id
            || current.project_id!=guard.watch.project_id || summary.project_id.as_deref()!=Some(current.project_id.as_str())
            || current.attempt_id!=guard.watch.attempt_id || current.authority_generation!=guard.watch.authority_generation
            || current.state!=guard.watch.state || (current.agent_until.is_none() && matches!(current.state,WatchState::Cancelled|WatchState::Terminal))
            || current.target!=guard.watch.target || current.context!=guard.watch.context || &current.context!=guard.context() {
            return Err(Failure::conflict("task_watch_changed","Watch ownership or read authority changed."));
        }
        Ok(())
    }
    pub(crate) async fn ensure_task_watch_read_guard(self:&Arc<Self>,thread:&str,guard:&TaskWatchReadGuard,cancel:&CancellationToken)->Result<()> {
        self.task_watch_read_guard_current(thread,guard,cancel)?;
        match &guard.authority {
            TaskWatchReadAuthority::Snapshot{guard:snapshot,..}=>self.ensure_task_snapshot_read_guard(thread,snapshot,cancel).await?,
            TaskWatchReadAuthority::Forge{owner,source,lease}=>{
                lease.ensure_current().await.map_err(Failure::forge)?;
                self.ensure_forge_read_authority(owner,source).await?;
                lease.ensure_current().await.map_err(Failure::forge)?;
            },
        }
        self.task_watch_read_guard_current(thread,guard,cancel)
    }
}

#[cfg(test)]
#[path = "task_watchers_tests.rs"]
mod tests;
