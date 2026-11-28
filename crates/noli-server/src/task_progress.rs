//! Progress content comes from observed state, not provider bodies or model text.
use noli_core::{CommandId, task_progress::{publication_marker, PublicationAdmission}};
use noli_ui_api::*;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use super::{Failure, Result, Runtime};
use super::forge_approvals::ForgeApprovalAuthority;

// Temporary qualification probe. Registration is scoped to one disposable
// fixture directory, and none of this storage/output exists in release builds.
#[cfg(test)]
pub(super) mod action_probe {
    use std::{collections::HashMap, path::{Path, PathBuf}, sync::{Arc, LazyLock}};
    use parking_lot::Mutex;
    use tokio::sync::{Semaphore, watch};
    use super::{Failure, Runtime};

    const MAX_EVENTS: usize = 256;
    const MAX_WORKERS: usize = 64;
    type Outcome = std::result::Result<(), String>;
    #[derive(Clone, Debug)]
    enum State { Enrolled, Running, Finished(Outcome) }
    pub(crate) struct Worker { start: Semaphore, state: watch::Sender<State> }
    impl Worker {
        pub(crate) fn release(&self) { self.start.add_permits(1); }
        pub(crate) fn has_started(&self) -> bool { !matches!(*self.state.borrow(), State::Enrolled) }
        pub(crate) async fn started(&self) {
            let mut state = self.state.subscribe();
            state.wait_for(|state| !matches!(state, State::Enrolled)).await.expect("worker observation stays live");
        }
        pub(crate) async fn finished(&self) -> Outcome {
            let mut state = self.state.subscribe();
            let done = state.wait_for(|state| matches!(state, State::Finished(_))).await.expect("worker observation stays live").clone();
            match done { State::Finished(result) => result, _ => unreachable!() }
        }
        pub(super) async fn begin(&self) {
            self.start.acquire().await.expect("test start gate stays open").forget();
            self.state.send_replace(State::Running);
        }
        pub(super) fn complete(&self, result: Outcome) { self.state.send_replace(State::Finished(result)); }
    }
    pub(crate) struct Boundary { entered: watch::Sender<bool>, passed: watch::Sender<bool>, release: Semaphore }
    impl Boundary {
        pub(crate) async fn entered(&self) {
            let mut entered = self.entered.subscribe();
            entered.wait_for(|entered| *entered).await.expect("boundary observation stays live");
        }
        pub(crate) fn has_passed(&self) -> bool { *self.passed.borrow() }
        pub(crate) fn release(&self) { self.release.add_permits(1); }
    }
    struct Fixture {
        events: Mutex<usize>, workers: Mutex<Vec<Arc<Worker>>>, pause_new: bool,
        boundaries: Mutex<HashMap<&'static str, Arc<Boundary>>>,
    }
    static FIXTURES: LazyLock<Mutex<HashMap<PathBuf, Arc<Fixture>>>> = LazyLock::new(Default::default);
    pub(crate) struct Registration { root: PathBuf, fixture: Arc<Fixture> }
    pub(crate) fn register(root: &Path) -> Registration { register_with(root, false) }
    pub(crate) fn register_held(root: &Path) -> Registration { register_with(root, true) }
    fn register_with(root: &Path, pause_new: bool) -> Registration {
        let fixture = Arc::new(Fixture { events: Mutex::new(0), workers: Mutex::new(Vec::new()), pause_new, boundaries: Mutex::new(HashMap::new()) });
        assert!(FIXTURES.lock().insert(root.to_owned(), fixture.clone()).is_none(), "one observer per disposable fixture");
        Registration { root: root.to_owned(), fixture }
    }
    impl Registration {
        pub(crate) fn workers(&self) -> Vec<Arc<Worker>> { self.fixture.workers.lock().clone() }
        pub(crate) fn arm(&self, stage: &'static str) -> Arc<Boundary> {
            assert!(matches!(stage, "before-prepare" | "after-prepare" | "slot-reserve" | "slot-recheck"));
            let gate = Arc::new(Boundary { entered: watch::channel(false).0, passed: watch::channel(false).0, release: Semaphore::new(0) });
            assert!(self.fixture.boundaries.lock().insert(stage, gate.clone()).is_none());
            gate
        }
        pub(crate) async fn drain(&self) -> Vec<Outcome> {
            loop {
                let workers = self.workers();
                for worker in &workers { worker.release(); }
                for worker in &workers { let _ = worker.finished().await; }
                let current = self.workers();
                if current.len() == workers.len() {
                    let mut outcomes = Vec::with_capacity(current.len());
                    for worker in current { outcomes.push(worker.finished().await); }
                    return outcomes;
                }
            }
        }
    }
    impl Drop for Registration {
        fn drop(&mut self) {
            FIXTURES.lock().remove(&self.root);
            for worker in self.workers() { worker.release(); }
            for gate in self.fixture.boundaries.lock().values() { gate.release(); }
        }
    }
    pub(super) fn enroll(runtime: &Runtime) -> Option<Arc<Worker>> {
        let fixture = FIXTURES.lock().get(&runtime.data_dir).cloned()?;
        let mut workers = fixture.workers.lock();
        assert!(workers.len() < MAX_WORKERS, "bounded publication cohort exceeded");
        let worker = Arc::new(Worker { start: Semaphore::new(usize::from(!fixture.pause_new)), state: watch::channel(State::Enrolled).0 });
        workers.push(worker.clone());
        Some(worker)
    }
    /// A held fixture also holds coalesced republication passes, as it holds new workers.
    pub(super) fn holds_repeats(runtime: &Runtime) -> bool {
        FIXTURES.lock().get(&runtime.data_dir).is_some_and(|fixture| fixture.pause_new)
    }
    /// Whether the thread still has a running worker or retained failure/backoff state.
    pub(crate) fn coalesce_state(thread: &str) -> (bool, bool) { (super::coalesce::running(thread), super::coalesce::retained(thread)) }
    pub(super) async fn pause(runtime: &Runtime, stage: &'static str) {
        let gate = FIXTURES.lock().get(&runtime.data_dir).and_then(|fixture| fixture.boundaries.lock().get(stage).cloned());
        if let Some(gate) = gate && !gate.entered.send_replace(true) {
            gate.release.acquire().await.expect("boundary gate stays open").forget();
            gate.passed.send_replace(true);
        }
    }
    /// The same boundary for a blocking-pool job, before it touches Core.
    pub(super) fn pause_blocking(runtime: &Runtime, stage: &'static str) {
        tokio::runtime::Handle::current().block_on(pause(runtime, stage));
    }
    pub(super) fn stage(runtime: &Runtime, thread: &str, stage: &'static str, error: Option<&Failure>) {
        let Some(fixture) = FIXTURES.lock().get(&runtime.data_dir).cloned() else { return; };
        let mut sequence = fixture.events.lock();
        if *sequence >= MAX_EVENTS { return; }
        *sequence += 1;
        let error = error.map(|error| error.to_string().chars().take(256).collect::<String>());
        eprintln!("SAGA_PROGRESS_PROBE seq={} task={:?} thread={} stage={} error={:?} limit_reached={}",
            sequence, tokio::task::try_id(), thread, stage, error, *sequence == MAX_EVENTS);
    }
}

/// One publication worker per thread plus a dirty flag. A notification while
/// the worker runs only marks the thread dirty; the worker publishes the then
/// current state once more. Failure count, retry deadline and the warning
/// latch survive worker exits, so a later notification still waits for the
/// backoff and a streak warns once. Idle failure state is bounded.
mod coalesce {
    use std::{collections::HashMap, sync::LazyLock, time::{Duration, Instant}};
    use parking_lot::Mutex;
    const RETAINED: usize = 1024;
    #[derive(Default)]
    struct Progress { running: bool, dirty: bool, failures: u32, retry_at: Option<Instant>, warned: bool }
    static PROGRESS: LazyLock<Mutex<HashMap<String, Progress>>> = LazyLock::new(Default::default);
    fn wait(entry: &Progress) -> Duration { entry.retry_at.map_or(Duration::ZERO, |at| at.saturating_duration_since(Instant::now())) }
    /// The delay before the first pass when the caller must start the worker;
    /// `None` when the running worker will republish.
    pub(super) fn request(thread: &str) -> Option<Duration> {
        let mut all = PROGRESS.lock();
        if !all.contains_key(thread) && all.len() >= RETAINED { all.retain(|_, entry| entry.running); }
        let entry = all.entry(thread.to_owned()).or_default();
        if entry.running { entry.dirty = true; return None; }
        entry.running = true;
        Some(wait(entry))
    }
    /// Starts one publication pass: clears the dirty flag.
    pub(super) fn begin(thread: &str) {
        if let Some(entry) = PROGRESS.lock().get_mut(thread) { entry.dirty = false; }
    }
    /// Records the pass. Returns whether to warn (first failure of a streak) and,
    /// when the thread became dirty meanwhile, the delay before the next pass.
    pub(super) fn finish(thread: &str, ok: bool) -> (bool, Option<Duration>) {
        let mut all = PROGRESS.lock();
        let Some(entry) = all.get_mut(thread) else { return (false, None) };
        let notify = !ok && !entry.warned;
        if ok { *entry = Progress { running: true, dirty: entry.dirty, ..Default::default() }; }
        else {
            entry.failures = entry.failures.saturating_add(1);
            entry.warned = true;
            entry.retry_at = Some(Instant::now() + Duration::from_secs(1u64 << entry.failures.min(6)).min(Duration::from_secs(60)));
        }
        if entry.dirty { return (notify, Some(wait(entry))); }
        entry.running = false;
        if entry.failures == 0 { all.remove(thread); }
        (notify, None)
    }
    /// The worker ended without finishing (cancelled or held by a test fixture).
    pub(super) fn abandon(thread: &str) {
        let mut all = PROGRESS.lock();
        if let Some(entry) = all.get_mut(thread) {
            entry.running = false;
            if entry.failures == 0 { all.remove(thread); }
        }
    }
    #[cfg(test)]
    pub(super) fn running(thread: &str) -> bool { PROGRESS.lock().get(thread).is_some_and(|entry| entry.running) }
    #[cfg(test)]
    pub(super) fn retained(thread: &str) -> bool { PROGRESS.lock().contains_key(thread) }
}

pub(crate) fn render_progress(association: &TaskAssociation, activity: ThreadActivity, role: TaskAttemptRole, dispatch: Option<TaskDispatchState>) -> Result<String> {
    let activity_status = match activity {
        ThreadActivity::Idle => "Waiting for the next instruction",
        ThreadActivity::Starting => "Starting",
        ThreadActivity::Running => "Working",
        ThreadActivity::Waiting => "Waiting for background work",
        ThreadActivity::Settling => "Waiting for background work",
        ThreadActivity::NeedsInput => "Waiting for input",
        ThreadActivity::Failed => "Stopped after an error",
    };
    let status = if activity == ThreadActivity::Idle {
        match dispatch {
            Some(TaskDispatchState::WaitingForReview) => "Waiting for review",
            Some(TaskDispatchState::WaitingForCi) => "Waiting for CI",
            Some(TaskDispatchState::WaitingForInput) => "Waiting for input",
            Some(TaskDispatchState::WaitingForDependency) => "Waiting for a dependency",
            Some(TaskDispatchState::WaitingForCapacity) => "Waiting for capacity",
            Some(TaskDispatchState::WaitingForBudget) => "Waiting for budget",
            Some(TaskDispatchState::ReadyToMerge) => "Ready for merge review",
            Some(TaskDispatchState::RetryableError) => "Waiting for dispatcher retry",
            Some(TaskDispatchState::ReconciliationRequired) => "Waiting for reconciliation",
            Some(TaskDispatchState::Stopped) => "Dispatcher stopped",
            Some(TaskDispatchState::Completed) => "Dispatcher completed; verify upstream state",
            Some(TaskDispatchState::Ineligible | TaskDispatchState::Eligible | TaskDispatchState::Admitting | TaskDispatchState::Running) | None => activity_status,
        }
    } else { activity_status };
    let role = match role { TaskAttemptRole::Writer => "Writer", TaskAttemptRole::Reviewer => "Reviewer", TaskAttemptRole::Researcher => "Researcher" };
    Ok(format!("Noli attempt `{}`\n\n{role}: {status}.\n\nThis is attempt progress, not issue completion.\n\n{}", association.attempt_id.as_str(), publication_marker(&association.attempt_id, PublicationKind::Progress)?))
}
fn invalid(message: &str) -> Failure { Failure::input("task_progress_evidence", message) }
fn safe_link(issue: &ForgeResourceHandle, value: &str) -> Result<String> {
    let root = reqwest::Url::parse(&issue.web_url).map_err(|_| invalid("Issue web origin is invalid."))?;
    let url = reqwest::Url::parse(value).map_err(|_| invalid("Evidence URL is invalid."))?;
    if !matches!(url.scheme(), "http" | "https") || url.scheme() != root.scheme() || url.host_str() != root.host_str()
        || url.port_or_known_default() != root.port_or_known_default() || !url.username().is_empty() || url.password().is_some()
        || url.query().is_some() || value.chars().any(char::is_control) {
        return Err(invalid("Evidence URL does not belong to the observed forge web origin."));
    }
    // Native destination is retained. Escape Markdown delimiters, not labels
    // supplied by upstream titles, log contents or agent output.
    Ok(url.as_str().replace('(', "%28").replace(')', "%29").replace('<', "%3C").replace('>', "%3E"))
}
pub(crate) fn render_outcome(association: &TaskAssociation, evidence: &TaskAcceptanceProvenance) -> Result<String> {
    if evidence.attempt_id != association.attempt_id || evidence.commits.is_empty() || evidence.ci_runs.is_empty()
        || evidence.review.kind != ForgeResourceKind::Review || evidence.review.origin != association.issue.origin
        || evidence.review.account != association.issue.account || evidence.review.repository != association.issue.repository {
        return Err(invalid("Outcome requires this attempt's observed review, commit and CI evidence."));
    }
    let mut body = format!("Noli attempt `{}`\n\nEvidence available for review.\n\n- [Review]({})\n", association.attempt_id.as_str(), safe_link(&association.issue, &evidence.review.web_url)?);
    // The canonical179 producer already checks native review head and CI outcome.
    // Sorting means presentation does not change for an equivalent reordered set.
    let mut commits: Vec<_> = evidence.commits.iter().collect();
    commits.sort_by(|a, b| a.sha.cmp(&b.sha)); commits.dedup_by(|a, b| a.sha == b.sha && a.repository == b.repository);
    for commit in commits {
        if commit.repository != association.issue.repository_ref() || !matches!(commit.sha.len(), 40 | 64) || !commit.sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid("Commit evidence does not belong to the attempt repository."));
        }
        body.push_str(&format!("- [Commit `{}`]({})\n", commit.sha, safe_link(&association.issue, &commit.web_url)?));
    }
    let mut runs: Vec<_> = evidence.ci_runs.iter().collect();
    runs.sort_by(|a, b| a.run.web_url.cmp(&b.run.web_url)); runs.dedup_by(|a, b| a.run.same_resource(&b.run));
    for run in runs {
        if run.run.kind != ForgeResourceKind::Pipeline || run.run.origin != association.issue.origin || run.run.account != association.issue.account
            || run.run.repository != association.issue.repository || !matches!(run.conclusion.as_str(), "success" | "successful" | "passed") {
            return Err(invalid("CI evidence is not an observed successful run for this attempt."));
        }
        body.push_str(&format!("- [CI run]({})\n", safe_link(&association.issue, &run.run.web_url)?));
    }
    body.push_str("\nAgent completion does not close this issue. Closure requires a confirmed upstream closing merge or an approved close.\n\n");
    body.push_str(&publication_marker(&association.attempt_id, PublicationKind::Outcome)?);
    if body.len() > 64 * 1024 { return Err(invalid("Outcome evidence exceeds the publication bound.")); }
    Ok(body)
}

/// Input is175's complete, parent-checked native scan. Absence is not authority
/// to replay a previously dispatched or uncertain create operation.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MarkerObservation<'a> { Absent, Present(&'a ForgeIssueCommentObservation), Conflict }
pub(crate) fn reconcile_marker<'a>(publication: &TaskPublication, actor_id: &str, comments: &'a [ForgeIssueCommentObservation]) -> Result<MarkerObservation<'a>> {
    let marker = publication_marker(&publication.association.attempt_id, publication.kind)?;
    let mut matching = comments.iter().filter(|comment| comment.body.contains(&marker));
    let Some(comment) = matching.next() else { return Ok(MarkerObservation::Absent); };
    if matching.next().is_some() || comment.body.matches(&marker).count() != 1 || comment.author_id != actor_id
        || publication.author_id.as_ref().is_some_and(|author| author != actor_id)
        || comment.handle.account != publication.association.issue.account || comment.handle.origin != publication.association.issue.origin
        || comment.handle.repository != publication.association.issue.repository || comment.handle.kind != ForgeResourceKind::Comment
        || publication.comment.as_ref().is_some_and(|prior| !prior.same_resource(&comment.handle)) {
        return Ok(MarkerObservation::Conflict);
    }
    Ok(MarkerObservation::Present(comment))
}
/// Editing preserves only the stable attempt marker.175 checks the full native
/// previous body and timestamp;172 still binds the exact new edit operation.
pub(crate) fn publication_mutation(publication: &TaskPublication, observed: MarkerObservation<'_>) -> Result<ForgeIssueMutation> {
    match observed {
        MarkerObservation::Conflict => Err(Failure::conflict("task_progress_marker", "Attempt marker is ambiguous or belongs to another author. No comment was sent.")),
        MarkerObservation::Present(comment) if publication.comment.as_ref().is_some_and(|prior| prior.same_resource(&comment.handle))
            && publication.published_body.as_deref() == Some(comment.body.as_str()) => Ok(ForgeIssueMutation::EditOwnComment {
                comment: comment.handle.clone(), body: publication.desired_body.clone(), expected_body: comment.body.clone(), expected_updated_at: comment.updated_at.clone(),
            }),
        MarkerObservation::Present(_) => Err(Failure::conflict("task_progress_edited", "The attempt comment was changed upstream or lacks its original receipt. Review it without overwriting it.")),
        MarkerObservation::Absent if publication.comment.is_none() && publication.operation_id.is_none() && publication.status == PublicationStatus::AwaitingApproval =>
            Ok(ForgeIssueMutation::Comment { body: publication.desired_body.clone() }),
        MarkerObservation::Absent => Err(Failure::conflict("task_progress_receipt", "The existing attempt comment or receipt is not confirmed. Reconcile without creating another comment.")),
    }
}

fn now() -> i64 { crate::reactor::now_ms() }
/// The thread's action lock, unless the pass is cancelled first. Runtime
/// shutdown holds action locks while it stops agents, so a pass waiting here
/// ends at once instead of after the Stop.
async fn publication_action<'a>(supervisor: &'a super::Supervisor, authority: &ForgeApprovalAuthority) -> Result<tokio::sync::MutexGuard<'a, ()>> {
    tokio::select! {
        biased;
        () = authority.cancellation().cancelled() => Err(invalid("Task publication owner changed.")),
        guard = supervisor.action.lock() => Ok(guard),
    }
}
impl Runtime {
    fn progress_attempt(&self, thread: &str, id: &TaskAttemptId) -> Result<TaskAttempt> {
        let attempt = self.core().task_attempt(id)?.ok_or_else(|| invalid("Unknown attempt."))?;
        let summary = self.summary(thread)?;
        if attempt.association.thread_id != thread || summary.project_id.as_deref() != Some(attempt.association.project_id.as_str())
            || summary.workspace.path != attempt.workspace_path {
            return Err(Failure::conflict("task_progress_owner", "The attempt no longer belongs to this thread and workspace."));
        }
        Ok(attempt)
    }
    pub(crate) async fn task_progress_request(self: &Arc<Self>, thread: &str, caller: &crate::rpc::Caller,
        request: TaskProgressRequest, cancel: &CancellationToken) -> Result<TaskProgressResponse> {
        let scope = if matches!(&request, TaskProgressRequest::Status { .. }) { Scope::Read } else { Scope::Operate };
        if !caller.scopes.contains(&scope) { return Err(Failure::other(ErrorClass::Auth, "task_progress_scope", "This session cannot change attempt publication policy.")); }
        let authority = self.user_forge_approval_authority(thread, caller, cancel).await?;
        match request {
            TaskProgressRequest::Status { attempt_id, kind } => {
                self.progress_attempt(thread, &attempt_id)?;
                self.check_forge_approval_authority(&authority).await?;
                let admission = self.core().task_admission(&attempt_id)?.ok_or_else(|| invalid("Attempt admission is missing."))?;
                let mut publication = self.core().task_publication_status(&attempt_id, kind)?;
                let operation = if let Some(slot) = &publication {
                    if let Some(record) = self.core().task_publication_operation(slot)? {
                        // Read adopts only a durable receipt. It never sends, wakes
                        // an agent or guesses a missing provider result after restart.
                        publication = self.core().task_publication_apply_receipt(&record, now())?;
                        Some(self.core().forge_approval_view(&record.identity.operation_id)?)
                    } else { None }
                } else { None };
                self.check_forge_approval_authority(&authority).await?;
                Ok(TaskProgressResponse::Status { policy: self.core().task_progress_policy(&attempt_id)?, publication,
                    operation, admission, acceptance: self.core().task_acceptance(&attempt_id)? })
            },
            TaskProgressRequest::SetPolicy { attempt_id, expected_revision, policy } => {
                let attempt = self.progress_attempt(thread, &attempt_id)?;
                self.check_forge_approval_authority(&authority).await?;
                let policy = self.core().task_progress_set_policy(&attempt.association, expected_revision, policy)?;
                self.core().touch_thread(&noli_core::ThreadId::new(thread))?;
                self.task_progress_changed(thread)?;
                Ok(TaskProgressResponse::Policy { policy })
            },
        }
    }
    fn task_publication_after_prepare(&self, mut reserved: TaskPublication, operation: &ForgeMutationRecord) -> Result<TaskPublication> {
        let mut current = self.core().task_publication_status(&reserved.association.attempt_id, reserved.kind)?
            .ok_or_else(|| invalid("Prepared publication lost its reserved slot."))?;
        if operation.identity.command_id != reserved.command_id
            || self.core().task_publication_operation(&current)?.as_ref() != Some(operation) {
            return Err(invalid("Prepared publication no longer names its exact journal operation."));
        }
        if current.operation_id.is_none() {
            if current != reserved { return Err(invalid("Unbound publication reservation changed during preparation.")); }
            return Ok(self.core().task_publication_bind(&current, operation, now())?);
        }
        // The common prepare callback synchronously binds before returning.
        // Only that exact one-step transition may be adopted; all other CAS
        // changes remain conflicts, not a reason to hide a worker failure.
        if current.operation_id.as_deref() != Some(operation.identity.operation_id.as_str()) {
            return Err(invalid("Publication binding changed during preparation."));
        }
        let operation_id = current.operation_id.take();
        reserved.revision = reserved.revision.checked_add(1).ok_or_else(|| invalid("Publication revision exhausted."))?;
        reserved.status = PublicationStatus::Pending;
        reserved.operation_id = None;
        reserved.updated_ms = current.updated_ms;
        if current != reserved { return Err(invalid("Publication binding changed during preparation.")); }
        current.operation_id = operation_id;
        Ok(current)
    }
    ///177/179/190 call this only after a committed observed state/evidence event.
    /// Captures the real main binding, never an RPC session or model-provided ID.
    pub(crate) fn task_progress_changed(self: &Arc<Self>, thread: &str) -> Result<()> {
        let Some(attempt) = self.core().task_attempt_for_thread(thread)? else { return Ok(()); };
        // The agent's tail reminder follows the same task changes; unchanged state writes nothing.
        self.refresh_forge_task(thread);
        if attempt.phase != TaskSagaPhase::Active || self.core().task_progress_policy(&attempt.association.attempt_id)?.policy == ProgressPolicy::Off { return Ok(()); }
        let Some(binding) = self.core().active_binding(&noli_core::ThreadId::new(thread))? else { return Ok(()); };
        let supervisor = self.supervisor(thread);
        if self.attachment_owner(thread, &supervisor, &binding.session).is_err() { return Ok(()); }
        let runtime = Arc::clone(self); let thread = thread.to_owned();
        // Runtime shutdown ends the worker: before each pass, inside it (the
        // authority checks this token before every provider step) and while
        // it waits for a retry.
        let shutdown = self.omp_setup.shutdown.child_token();
        let Some(first) = coalesce::request(&thread) else { return Ok(()); };
        #[cfg(test)]
        let probe = action_probe::enroll(self);
        tokio::spawn(async move {
            struct Abandon<'a>(&'a str, bool);
            impl Drop for Abandon<'_> { fn drop(&mut self) { if !self.1 { coalesce::abandon(self.0); } } }
            let mut abandon = Abandon(&thread, false);
            #[cfg(test)]
            if let Some(probe) = &probe { probe.begin().await; }
            #[cfg(test)]
            let mut observed = Ok(());
            let mut delay = first;
            loop {
                if !delay.is_zero() { let _ = tokio::time::timeout(delay, shutdown.cancelled()).await; }
                if shutdown.is_cancelled() { coalesce::abandon(&thread); break; }
                coalesce::begin(&thread);
                #[cfg(test)]
                action_probe::stage(&runtime, &thread, "publication-gate-wait", None);
                // Ordering is the single worker plus the durable reservation CAS.
                // This test-only fence lets fixtures pause publication.
                #[cfg(test)]
                let publication = supervisor.task_publication.lock().await;
                #[cfg(test)]
                action_probe::stage(&runtime, &thread, "publication-gate-acquired", None);
                let cancel = shutdown.child_token();
                let result: Result<()> = async {
                    #[cfg(test)]
                    action_probe::stage(&runtime, &thread, "native-authority-await", None);
                    let authority = runtime.native_forge_approval_authority(&thread, Arc::clone(&supervisor), &binding.session, &cancel).await?;
                    #[cfg(test)]
                    action_probe::stage(&runtime, &thread, "native-authority-ready", None);
                    runtime.publish_task_state(&thread, &authority, &cancel).await
                }.await;
                #[cfg(test)]
                drop(publication);
                #[cfg(test)]
                action_probe::stage(&runtime, &thread, "publication-finished", result.as_ref().err());
                #[cfg(test)]
                if observed.is_ok() { observed = result.as_ref().map(|_| ()).map_err(|error| error.to_string()); }
                // A pass cut short by shutdown is neither a failure nor a retry.
                if shutdown.is_cancelled() { coalesce::abandon(&thread); break; }
                let (notify, next) = coalesce::finish(&thread, result.is_ok());
                if let Err(error) = &result && notify {
                    tracing::warn!(error=%error, "attempt publication requires reconciliation");
                    runtime.emit_live(&thread, LiveEvent::Notice { level: NoticeLevel::Warning,
                        message: "Attempt publication needs attention. Check its approval or reconciliation status.".into(), source: None });
                }
                let Some(next) = next else { break };
                #[cfg(test)]
                if action_probe::holds_repeats(&runtime) { coalesce::abandon(&thread); break; }
                delay = next;
            }
            abandon.1 = true;
            #[cfg(test)]
            {
                action_probe::stage(&runtime, &thread, "publication-gate-released", None);
                if let Some(probe) = probe { probe.complete(observed); }
            }
        });
        Ok(())
    }
    /// Common approval/receipt events wake the existing native owner. Publication
    /// stays serialized separately from foreground actions and cannot bypass172 claim.
    pub(crate) fn task_progress_operation_changed(self: &Arc<Self>, operation_id: &str) -> Result<()> {
        if let Some(operation) = self.core().forge_mutation(operation_id)? {
            if let Some(publication) = self.core().task_publication_apply_receipt(&operation, now())? {
                self.core().touch_thread(&noli_core::ThreadId::new(&publication.association.thread_id))?;
                // Unknown receipts remain visible but do not schedule their own
                // reconciliation loop. Only a decision or confirmed receipt wakes.
                if matches!(operation.state, ForgeMutationState::Prepared | ForgeMutationState::Acknowledged) {
                    self.task_progress_changed(&publication.association.thread_id)?;
                }
            }
        }
        Ok(())
    }
    async fn publish_task_state(self: &Arc<Self>, thread: &str, authority: &ForgeApprovalAuthority, cancel: &CancellationToken) -> Result<()> {
        let supervisor = self.supervisor(thread);
        let (attempt, admission, event_revision, progress) = {
            let _action = publication_action(&supervisor, authority).await?;
            let Some(attempt) = self.core().task_attempt_for_thread(thread)? else { return Ok(()); };
            let attempt = self.progress_attempt(thread, &attempt.association.attempt_id)?;
            let Some(admission) = self.core().task_admission(&attempt.association.attempt_id)? else { return Ok(()); };
            if admission.state != TaskAdmissionState::Active { return Ok(()); }
            self.check_task_publication_owner(&supervisor, &attempt, admission.revision, authority)?;
            // Activity-only notifications retain ownership revision. Capture the
            // durable event and rendered body together before any provider wait.
            let event_revision = self.core().head()?.0;
            let summary = self.summary(thread)?;
            let dispatch = self.core().task_dispatcher_attempt_state(&attempt.association.attempt_id)?.map(|(state, _)| state);
            let progress = render_progress(&attempt.association, summary.activity, admission.role, dispatch)?;
            (attempt, admission, event_revision, progress)
        };
        self.publish_task_comment(&attempt, admission.revision, PublicationKind::Progress, event_revision, &progress, authority, cancel).await?;
        if let Some(evidence) = self.core().task_acceptance(&attempt.association.attempt_id)? {
            if evidence.admission_revision != admission.revision { return Ok(()); }
            let body = render_outcome(&attempt.association, &evidence)?;
            let revision = u64::try_from(evidence.observed_ms).map_err(|_| invalid("Outcome observation time is invalid."))?;
            self.publish_task_comment(&attempt, admission.revision, PublicationKind::Outcome, revision, &body, authority, cancel).await?;
        }
        Ok(())
    }
    // Called only inside short foreground action sections. Shared approval and
    // final-send code independently rechecks source/account and native ownership
    // after its own awaits; the atomic172 claim also checks admission and policy.
    fn check_task_publication_owner(&self, supervisor: &super::Supervisor, attempt: &TaskAttempt, admission_revision: u64,
        authority: &ForgeApprovalAuthority) -> Result<()> {
        self.check_task_publication_owner_of(supervisor, attempt, admission_revision, authority.owner(), authority.cancellation())
    }
    fn check_task_publication_owner_of(&self, supervisor: &super::Supervisor, attempt: &TaskAttempt, admission_revision: u64,
        owner: &ForgeApprovalOwner, cancellation: &CancellationToken) -> Result<()> {
        let thread = &attempt.association.thread_id;
        let ForgeMutationOwner::Native { binding_id, native_session_id, process_generation, .. } = &owner.principal else {
            return Err(invalid("Task publication requires its captured native owner."));
        };
        if cancellation.is_cancelled() || owner.subject.thread_id() != Some(thread.as_str()) {
            return Err(invalid("Task publication owner changed."));
        }
        let (binding, generation) = self.attachment_owner(thread, supervisor, &noli_protocol::NativeSessionId::new(native_session_id))?;
        if binding.as_str() != binding_id || generation != *process_generation {
            return Err(invalid("Task publication native binding changed."));
        }
        let current = self.progress_attempt(thread, &attempt.association.attempt_id)?;
        if current.association != attempt.association || current.phase != TaskSagaPhase::Active {
            return Err(invalid("Task publication association changed."));
        }
        self.core().task_admission_assert_active(&attempt.association.attempt_id, admission_revision)?;
        Ok(())
    }
    /// The owner check without Core work under `action` (§3, §4). Durable reads
    /// (binding, attempt, admission and the publication slot) run on the blocking
    /// pool; `action` then covers only an in-memory check that the supervisor's
    /// process generation and binding still equal the captured owner. Returns
    /// the slot as read durably.
    async fn recheck_task_publication_owner(self: &Arc<Self>, supervisor: &Arc<super::Supervisor>, attempt: &TaskAttempt,
        admission_revision: u64, kind: PublicationKind, authority: &ForgeApprovalAuthority, probe: &'static str) -> Result<Option<TaskPublication>> {
        #[cfg(not(test))]
        let _ = probe;
        let (runtime, durable_supervisor, durable_attempt) = (Arc::clone(self), Arc::clone(supervisor), attempt.clone());
        let (owner, cancellation) = (authority.owner().clone(), authority.cancellation().clone());
        let slot = tokio::task::spawn_blocking(move || {
            // The test boundary is on the blocking pool, before the reads.
            #[cfg(test)]
            action_probe::pause_blocking(&runtime, probe);
            runtime.check_task_publication_owner_of(&durable_supervisor, &durable_attempt, admission_revision, &owner, &cancellation)?;
            Ok::<_, Failure>(runtime.core().task_publication_status(&durable_attempt.association.attempt_id, kind)?)
        }).await.map_err(|_| Failure::internal("task_progress_owner", "Attempt publication owner check stopped."))??;
        let _action = publication_action(supervisor, authority).await?;
        let ForgeMutationOwner::Native { binding_id, process_generation, .. } = &authority.owner().principal else {
            return Err(invalid("Task publication requires its captured native owner."));
        };
        let state = supervisor.state.lock();
        if authority.cancellation().is_cancelled() || state.generation != *process_generation
            || state.binding.as_ref().is_none_or(|binding| binding.as_str() != binding_id)
            || state.live.process != ProcessState::Live || state.starting || state.branching {
            return Err(invalid("Task publication native binding changed."));
        }
        Ok(slot)
    }

    async fn publish_task_comment(self: &Arc<Self>, attempt: &TaskAttempt, admission_revision: u64, kind: PublicationKind,
        event_revision: u64, body: &str, authority: &ForgeApprovalAuthority, cancel: &CancellationToken) -> Result<()> {
        // One pass can reconcile an older pending event; the second publishes
        // the actual new state. No timer, unbounded retry or provider replay.
        for _ in 0..2 {
            #[cfg(test)]
            action_probe::stage(self, &attempt.association.thread_id, "publication-authority-await", None);
            self.check_forge_approval_authority(authority).await?;
            #[cfg(test)]
            action_probe::stage(self, &attempt.association.thread_id, "slot-reserve", None);
            let thread = &attempt.association.thread_id;
            let supervisor = self.supervisor(thread);
            // The reservation (which may cancel a dead owner's approval) is one
            // IMMEDIATE Core transaction on the blocking pool, outside `action`.
            self.recheck_task_publication_owner(&supervisor, attempt, admission_revision, kind, authority, "slot-precheck").await?;
            let admission = {
                let runtime = Arc::clone(self);
                let (association, body) = (attempt.association.clone(), body.to_owned());
                tokio::task::spawn_blocking(move || {
                    #[cfg(test)]
                    action_probe::pause_blocking(&runtime, "slot-reserve");
                    runtime.core().task_publication_reserve(&association, admission_revision, kind, event_revision, &body, now())
                }).await.map_err(|_| Failure::internal("task_progress_reserve", "Attempt publication reservation stopped."))??
            };
            let (mut slot, cancelled) = match admission {
                PublicationAdmission::Off | PublicationAdmission::Unchanged => return Ok(()),
                PublicationAdmission::Reserved(slot) | PublicationAdmission::Existing(slot) => (slot, None),
                // A prior owner's unsent approval was cancelled: a fresh one follows.
                PublicationAdmission::Replaced { slot, cancelled } => (slot, cancelled),
            };
            // The cancellation committed regardless of what follows; show it.
            if let Some(operation_id) = cancelled {
                let runtime = Arc::clone(self);
                tokio::task::spawn_blocking(move || runtime.publish_forge_approval_operation(&operation_id)).await
                    .map_err(|_| Failure::internal("task_progress_publish", "Approval projection stopped."))??;
            }
            if self.recheck_task_publication_owner(&supervisor, attempt, admission_revision, kind, authority, "slot-recheck").await?.as_ref() != Some(&slot) {
                return Err(invalid("Attempt publication changed during reservation. It will be retried."));
            }
            #[cfg(test)]
            action_probe::stage(self, &attempt.association.thread_id, "slot-reserved", None);
            if matches!(slot.status, PublicationStatus::Denied | PublicationStatus::Conflict) { return Ok(()); }
            #[cfg(test)]
            action_probe::stage(self, thread, "mutation-client-await", None);
            let client = self.mutation_client(thread, cancel).await?;
            #[cfg(test)]
            action_probe::stage(self, thread, "mutation-client-ready", None);
            let context = client.client.cache_context(&attempt.association.issue.repository_ref()).await.map_err(Failure::forge)?;
            #[cfg(test)]
            action_probe::stage(self, thread, "client-context-ready", None);
            if context.account != attempt.association.issue.account || client.client.acting_identity().origin != attempt.association.issue.origin {
                return Err(Failure::conflict("task_progress_actor", "Reconnect the attempt's original acting account and origin."));
            }
            #[cfg(test)]
            action_probe::stage(self, thread, "slot-operation", None);
            let mut operation = self.core().task_publication_operation(&slot)?;
            if let Some(record) = &operation {
                if slot.operation_id.is_none() { slot = self.core().task_publication_bind(&slot, record, now())?; }
            } else {
                #[cfg(test)]
                action_probe::stage(self, thread, "comments-read-await", None);
                let comments = noli_forge::issue_writes::comments(&client, &context, &attempt.association.issue, cancel).await.map_err(Failure::forge)?;
                #[cfg(test)]
                action_probe::stage(self, thread, "comments-read-ready", None);
                {
                    let supervisor = self.supervisor(thread);
                    let _action = publication_action(&supervisor, authority).await?;
                    self.check_task_publication_owner(&supervisor, attempt, admission_revision, authority)?;
                    if self.core().task_progress_policy(&attempt.association.attempt_id)?.policy == ProgressPolicy::Off { return Ok(()); }
                }
                let observed = reconcile_marker(&slot, &client.client.acting_identity().user_id, &comments)?;
                let mutation = match publication_mutation(&slot, observed) {
                    Ok(mutation) => mutation,
                    Err(error) => { self.core().task_publication_uncertain(&slot, true, now())?; return Err(error); },
                };
                #[cfg(test)]
                action_probe::stage(self, thread, "issue-observation-await", None);
                let issue = noli_forge::issue_writes::observe(&client, &context, &attempt.association.issue, cancel).await.map_err(Failure::forge)?;
                #[cfg(test)]
                action_probe::stage(self, thread, "issue-observation-ready", None);
                client.ensure_current(cancel).await?;
                #[cfg(test)]
                action_probe::stage(self, thread, "client-current-ready", None);
                {
                    let supervisor = self.supervisor(thread);
                    let _action = publication_action(&supervisor, authority).await?;
                    self.check_task_publication_owner(&supervisor, attempt, admission_revision, authority)?;
                    if self.core().task_progress_policy(&attempt.association.attempt_id)?.policy == ProgressPolicy::Off { return Ok(()); }
                }
                #[cfg(test)]
                action_probe::stage(self, thread, "approval-current-await", None);
                self.check_forge_approval_authority(authority).await?;
                #[cfg(test)]
                action_probe::stage(self, thread, "approval-prepare-await", None);
                #[cfg(test)]
                action_probe::pause(self, "before-prepare").await;
                let view = self.prepare_forge_approval(authority, &CommandId::new(&slot.command_id), ForgeWriteProposal {
                    target: attempt.association.issue.clone(), payload: ForgeMutationPayload::Issue { mutation },
                    precondition: ForgeMutationPrecondition::UpdatedAt { value: issue.updated_at },
                }, now().saturating_add(60 * 60 * 1000)).await?;
                #[cfg(test)]
                action_probe::stage(self, thread, "approval-prepare-ready", None);
                #[cfg(test)]
                action_probe::pause(self, "after-prepare").await;
                #[cfg(test)]
                action_probe::stage(self, thread, "slot-bind", None);
                {
                    let supervisor = self.supervisor(thread);
                    let _action = publication_action(&supervisor, authority).await?;
                    self.check_task_publication_owner(&supervisor, attempt, admission_revision, authority)?;
                    slot = self.task_publication_after_prepare(slot, &view.operation)?;
                }
                operation = Some(view.operation);
            }
            let mut operation = operation.ok_or_else(|| Failure::internal("task_progress_operation", "Prepared attempt operation disappeared."))?;
            if matches!(operation.state, ForgeMutationState::Dispatched | ForgeMutationState::Unknown) {
                #[cfg(test)]
                action_probe::stage(self, thread, "mutation-reconcile-await", None);
                operation = self.reconcile_mutation_with(&client, operation, cancel).await?;
                #[cfg(test)]
                action_probe::stage(self, thread, "mutation-reconcile-ready", None);
            }
            if operation.state == ForgeMutationState::Prepared {
                let approval = self.core().forge_approval(&operation.identity.operation_id)?.ok_or_else(|| invalid("Attempt operation has no approval record."))?;
                if approval.state == ForgeApprovalState::Denied { self.core().task_publication_denied(&slot, now())?; return Ok(()); }
                if matches!(approval.state, ForgeApprovalState::Cancelled | ForgeApprovalState::Revoked) {
                    self.core().task_publication_uncertain(&slot, true, now())?; return Ok(());
                }
                let authorization = {
                    let supervisor = self.supervisor(thread);
                    let _action = publication_action(&supervisor, authority).await?;
                    self.check_task_publication_owner(&supervisor, attempt, admission_revision, authority)?;
                    let policy = self.core().task_progress_policy(&attempt.association.attempt_id)?.policy;
                    if policy == ProgressPolicy::Off { return Ok(()); }
                    if approval.state == ForgeApprovalState::Approved { Some(ForgeDispatchAuthorization::Approval) }
                    else if policy == ProgressPolicy::ScopedGrant { self.progress_grant(authority, &operation)? } else { None }
                };
                let Some(authorization) = authorization else { return Ok(()); };
                // Actual172 dispatch repeats provider preconditions after transport
                // admission and atomically validates0030 policy/admission in claim.
                #[cfg(test)]
                action_probe::stage(self, thread, "mutation-dispatch-await", None);
                operation = self.dispatch_forge_mutation(authority, &operation, &authorization, cancel).await?;
                #[cfg(test)]
                action_probe::stage(self, thread, "mutation-dispatch-ready", None);
            }
            #[cfg(test)]
            action_probe::stage(self, thread, "slot-status", None);
            slot = self.core().task_publication_status(&attempt.association.attempt_id, kind)?
                .ok_or_else(|| Failure::internal("task_progress_slot", "Attempt publication disappeared."))?;
            match operation.state {
                ForgeMutationState::Acknowledged => {
                    if slot.status == PublicationStatus::Published {
                        if slot.desired_body == body { return Ok(()); }
                        continue;
                    }
                    #[cfg(test)]
                    action_probe::stage(self, thread, "receipt-comments-await", None);
                    let comments = noli_forge::issue_writes::comments(&client, &context, &attempt.association.issue, cancel).await.map_err(Failure::forge)?;
                    #[cfg(test)]
                    action_probe::stage(self, thread, "receipt-comments-ready", None);
                    self.check_forge_approval_authority(authority).await?;
                    #[cfg(test)]
                    action_probe::stage(self, thread, "receipt-client-current-await", None);
                    client.ensure_current(cancel).await?;
                    #[cfg(test)]
                    action_probe::stage(self, thread, "receipt-current-ready", None);
                    match reconcile_marker(&slot, &operation.identity.actor.user_id, &comments)? {
                        MarkerObservation::Present(observed) => { self.core().task_publication_acknowledged(&slot, &operation, observed, now())?; },
                        _ => { self.core().task_publication_uncertain(&slot, true, now())?; return Ok(()); },
                    }
                    if slot.desired_body == body { return Ok(()); }
                },
                ForgeMutationState::Failed | ForgeMutationState::Conflict => { self.core().task_publication_uncertain(&slot, true, now())?; return Ok(()); },
                ForgeMutationState::Dispatched | ForgeMutationState::Unknown => {
                    if slot.status != PublicationStatus::ReconciliationRequired { self.core().task_publication_uncertain(&slot, false, now())?; }
                    return Ok(());
                },
                ForgeMutationState::Prepared => return Ok(()),
            }
        }
        Ok(())
    }
    fn progress_grant(&self, authority: &ForgeApprovalAuthority, operation: &ForgeMutationRecord) -> Result<Option<ForgeDispatchAuthorization>> {
        let mut after = None;
        for _ in 0..32 {
            let page = self.core().forge_write_grants_for_subject(&operation.identity.subject, after.as_deref())?;
            for record in page.grants {
                let grant = record.grant;
                if !record.revoked && record.consumed < grant.max_operations && grant.expires_ms > now()
                    && grant.owner == *authority.owner() && grant.actor == operation.identity.actor && grant.context == operation.identity.context
                    && grant.class == ForgeWriteClass::Comment && grant.resources.iter().any(|resource| resource.same_resource(&operation.identity.target)) {
                    return Ok(Some(ForgeDispatchAuthorization::Grant { grant_id: grant.grant_id }));
                }
            }
            after = page.next;
            if after.is_none() { return Ok(None); }
        }
        Ok(None)
    }
}

#[cfg(test)]
#[path = "task_progress_tests.rs"]
mod tests;
