//! Dispatcher reads reuse native actor authorization and the shared issue cache.
use std::sync::Arc;
use futures::StreamExt;
use noli_core::task_dispatcher::{DispatchControl, DispatchObservation};
use noli_ui_api::{ForgeAccountPermission, ForgeFeatureSupport, ForgeFreshness, ForgeIssue,
    ForgeIssueData, ForgeIssueRead, ForgeIssueRelationKind, ForgeIssuesRequest,
    ForgeReadOwner, ForgeResourceHandle};
use tokio_util::sync::CancellationToken;
use crate::runtime::{Failure, Result, Runtime};

pub(crate) struct DispatcherWorker {
    pub(crate) shutdown: CancellationToken,
    kick: tokio::sync::Notify,
    started: std::sync::atomic::AtomicBool,
    projects: parking_lot::Mutex<std::collections::BTreeSet<String>>,
}
impl Default for DispatcherWorker {
    fn default() -> Self {
        Self { shutdown: CancellationToken::new(), kick: tokio::sync::Notify::new(), started: std::sync::atomic::AtomicBool::new(false), projects: Default::default() }
    }
}
impl DispatcherWorker {
    pub(crate) fn policy_changed(&self, project: &str) {
        self.projects.lock().insert(project.into());
        self.kick.notify_one();
    }
}

#[derive(Default)]
struct DispatchCause {
    reconcile: bool,
    /// Re-observe every backlog issue (policy change, startup, scheduled retry).
    /// A backlog event alone re-observes only new or changed issues.
    refresh: bool,
    issues: Vec<ForgeResourceHandle>,
    attempts: std::collections::BTreeSet<noli_ui_api::TaskAttemptId>,
}
impl DispatchCause {
    fn observe(&mut self,event:&noli_ui_api::WatchEvent) {
        use noli_ui_api::{EventClass,WatchTarget};
        if event.event_class==EventClass::Comment {return;}
        match &event.target {
            WatchTarget::Backlog{..}=>self.reconcile=true,
            WatchTarget::Attempt{attempt_id}=>{self.attempts.insert(attempt_id.clone());},
            WatchTarget::Issue{handle}=>{
                if let Some(attempt)=&event.attempt_id {self.attempts.insert(attempt.clone());}
                if !self.issues.iter().any(|issue|issue.same_resource(handle)) {self.issues.push(handle.clone());}
            },
            WatchTarget::Review{..}|WatchTarget::Ci{..}|WatchTarget::GitRef{..}=>{if let Some(attempt)=&event.attempt_id {self.attempts.insert(attempt.clone());}},
        }
    }
    fn refresh(&mut self) { self.reconcile=true; self.refresh=true; }
}

/// Concurrent issue observations in one backlog reconciliation.
const OBSERVATION_CONCURRENCY: usize = 4;

/// Whether a listed issue needs a fresh native observation. `listed` is the
/// snapshot revision (updated time and content hash of state, labels,
/// assignees, milestone, title and body) computed from the list response, so
/// an edit with an unchanged timestamp is still a change. Blocked or unknown
/// dependencies can change without touching the issue, so they always re-read.
fn needs_observation(stored: Option<&DispatchObservation>, context: &noli_ui_api::ForgeCacheContext, listed: Option<&str>) -> bool {
    let Some(stored) = stored else { return true };
    &stored.context != context || listed != Some(stored.source_revision.as_str()) || stored.dependencies_closed != Some(true)
}

/// The reservation rolled back because a worktree was recreated after occupancy was observed.
pub(crate) const WORKSPACES_RESTORED: &str = "task_dispatcher_workspaces_restored";

/// Worktree presence for one admission, observed outside the Core lock. A path
/// observed absent stays trusted only while no worktree recreation has started
/// since (`worktrees::Restorations`); the reservation transaction checks that.
pub(crate) struct WorkspaceFence {
    pub(crate) presence: noli_core::task_dispatcher::WorkspacePresence,
    pub(crate) restorations: u64,
}

impl Runtime {
    /// Filesystem checks run on the blocking pool with no Core lock held.
    /// `present_only` counts every worktree as occupied, whatever is on disk.
    pub(crate) async fn task_dispatcher_observe_workspaces(&self, project_id: &str, present_only: bool) -> Result<WorkspaceFence> {
        let (restorations, settled) = self.storage_cleanup.restorations.snapshot();
        let (core, project) = (self.core().clone(), project_id.to_owned());
        let mut presence = tokio::task::spawn_blocking(move || core.task_dispatcher_workspace_presence(&project)).await
            .map_err(|_| Failure::internal("task_dispatcher_workspaces", "Workspace occupancy could not be read."))??;
        // A recreation in flight may not have created its worktree yet.
        if present_only || !settled { presence.trust_present_only(); }
        Ok(WorkspaceFence { presence, restorations })
    }

    /// Runs in the canonical reservation transaction, after its planned workspace
    /// was inserted: reads atomics and SQLite only, never the filesystem. A stale
    /// absent observation fails with `WORKSPACES_RESTORED` and no side effects.
    pub(crate) fn task_dispatcher_workspace_fence(&self, tx: &rusqlite::Transaction<'_>, project_id: &str, fence: &WorkspaceFence, maximum: u32) -> noli_core::Result<()> {
        if fence.presence.has_absent() && self.storage_cleanup.restorations.changed_since(fence.restorations) {
            return Err(noli_core::CoreError::Conflict { code: WORKSPACES_RESTORED, message: "A worktree was restored while admission was prepared.".into() });
        }
        if noli_core::task_dispatcher::workspace_count(tx, project_id, &fence.presence)? > maximum {
            return Err(noli_core::CoreError::InvalidInput("The project workspace limit was reached.".into()));
        }
        Ok(())
    }

    async fn task_dispatcher_control(&self, project_id: &str) -> Result<DispatchControl> {
        let project = self.project(project_id)?;
        let repository = project.repository.as_ref().ok_or_else(|| Failure::input("task_dispatcher_repository", "Connect a native repository before configuring automatic Start."))?;
        let mut control = self.core().task_dispatcher_control(project_id)?;
        control.policy = self.native_settings.task_dispatcher_policy(&repository.key).await
            .map_err(|message| Failure::internal("task_dispatcher_preferences", message))?;
        Ok(control)
    }

    pub(crate) async fn task_dispatcher_status(&self, project_id: &str) -> Result<noli_ui_api::TaskDispatcherSnapshot> {
        let project = self.project(project_id)?;
        let repository = project.repository.as_ref().ok_or_else(|| Failure::input("task_dispatcher_repository", "Connect a native repository before configuring automatic Start."))?;
        let policy = self.native_settings.task_dispatcher_policy(&repository.key).await
            .map_err(|message| Failure::internal("task_dispatcher_preferences", message))?;
        let mut snapshot = self.core().task_dispatcher_snapshot(project_id)?;
        snapshot.enabled = policy.enabled;
        snapshot.policy = policy;
        Ok(snapshot)
    }

    pub(crate) async fn task_dispatcher_stop_work(self: &Arc<Self>, project_id: &str) -> Result<noli_ui_api::TaskDispatcherSnapshot> {
        self.task_dispatcher_stop_attempts(project_id).await?;
        self.task_dispatcher_status(project_id).await
    }

    async fn task_dispatcher_stop_attempts(self: &Arc<Self>, project_id: &str) -> Result<()> {
        use noli_gateway::caller::{CallerKind, TokenRegistry};
        use noli_ui_api::{TaskAdmissionState, TaskDispatchState};
        self.project(project_id)?;
        let ids = self.core().task_dispatcher_stop(project_id)?;
        {
            // Every launch's gateway bind (`DispatcherFencedBinding`) re-reads the durable
            // Stop latch under this gate after minting: a bind finishing first is revoked
            // here, a later one sees the latch and drops its token.
            let _profiles = self.profile_gate.lock().await;
            let mut threads = std::collections::BTreeSet::new();
            for id in &ids {
                if let Some(attempt) = self.core().task_attempt(id)? { threads.insert(attempt.association.thread_id); }
            }
            self.gateway.tokens().revoke_where(&|identity| matches!(&identity.kind,
                CallerKind::ManagedSession { thread_id, .. } if threads.contains(thread_id)));
        }
        for id in ids {
            let Some(admission) = self.core().task_admission(&id)? else { continue; };
            let result = match admission.state {
                TaskAdmissionState::Reserved => self.task_compensate(project_id, &id).await.map(|_| ()),
                TaskAdmissionState::Stopped | TaskAdmissionState::Released => Ok(()),
                _ => self.task_attempt_stop(noli_ui_api::TaskAttemptStopRequest {
                    attempt_id: id.clone(), expected_revision: admission.revision,
                }).await.map(|_| ()),
            };
            if result.is_ok() {
                self.core().task_dispatcher_confirm_stopped(&id, crate::reactor::now_ms())?;
            } else if let Some((state, revision)) = self.core().task_dispatcher_attempt_state(&id)? {
                if !matches!(state, TaskDispatchState::Completed | TaskDispatchState::Stopped) {
                    self.core().task_dispatcher_transition(&id, revision, TaskDispatchState::ReconciliationRequired, crate::reactor::now_ms())?;
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn task_dispatcher_resume_work(self: &Arc<Self>, project_id: &str, epoch: u64) -> Result<noli_ui_api::TaskDispatcherSnapshot> {
        let control = self.task_dispatcher_control(project_id).await?;
        if !control.policy.enabled { return Err(Failure::input("task_dispatcher_disabled", "Enable automatic Start before resuming admissions.")); }
        self.core().task_dispatcher_configure(project_id, &control.policy)?;
        self.core().task_dispatcher_resume(project_id, epoch)?;
        self.task_dispatcher.projects.lock().insert(project_id.into());
        self.task_dispatcher.kick.notify_one();
        self.task_dispatcher_status(project_id).await
    }

    pub(crate) async fn task_dispatcher_gateway_scope(&self, thread: &str) -> Result<Option<noli_gateway::caller::TokenScope>> {
        let Some(budget) = self.core().task_dispatcher_thread_budget(thread)? else { return Ok(None); };
        let control = self.task_dispatcher_control(&budget.project_id).await?;
        if !control.policy.enabled || control.stopped {
            return Err(Failure::conflict("task_dispatcher_stopped", "Automatic Start is stopped for this repository."));
        }
        let (spent, complete) = self.task_dispatcher_usage(&budget, thread).await?;
        if !complete {
            return Err(Failure::conflict("task_dispatcher_accounting", "Gateway usage is incomplete. Automatic execution waits for accounting."));
        }
        self.core().task_dispatcher_account(&budget.attempt_id, Some(spent), true)?;
        let remaining = budget.usd_micros.saturating_sub(spent);
        if remaining == 0 || self.core().task_dispatcher_thread_budget(thread)?.as_ref() != Some(&budget) {
            return Err(Failure::conflict("task_dispatcher_budget", "Automatic execution reached its budget or was stopped."));
        }
        Ok(Some(noli_gateway::caller::TokenScope {
            models: Some([budget.model].into_iter().collect()), budget_usd_micros: Some(remaining),
            expires_ms: crate::reactor::now_ms().saturating_add(3_600_000),
        }))
    }

    async fn task_dispatcher_usage(&self, budget: &noli_core::task_dispatcher::DispatchRunBudget, thread: &str) -> Result<(u64, bool)> {
        use noli_gateway::ledger::aggregate::{Machines, Query};
        use noli_gateway::pricing::normalize::UsageCompleteness;
        let store = self.gateway.store().map_err(|error| Failure::internal("task_dispatcher_usage", error.to_string()))?.clone();
        let reader = crate::gateway::usage_reader(store, self.gateway.machine()?.clone());
        let query = Query { from_ms: budget.created_ms, to_ms: crate::reactor::now_ms().saturating_add(1),
            machines: Machines::Fleet, accounts: None, models: None, thread_id: Some(thread.into()), component: None };
        let totals = tokio::task::spawn_blocking(move || reader.overview(query)).await
            .map_err(|error| Failure::internal("task_dispatcher_usage", error.to_string()))?
            .map_err(|error| Failure::internal("task_dispatcher_usage", error.to_string()))?;
        let complete = totals.requests == 0 || totals.attempts > 0
            && totals.api.unknown == 0 && totals.subscription.unknown == 0
            && totals.api.completeness() == UsageCompleteness::Complete
            && totals.subscription.completeness() == UsageCompleteness::Complete;
        Ok((totals.api.value.saturating_add(totals.subscription.value), complete))
    }

    /// One backlog issue: native observation, stored projection and its watch.
    async fn task_dispatcher_observe_issue(self: &Arc<Self>, project_id: &str, issue: ForgeResourceHandle, cancel: &CancellationToken) -> Result<()> {
        let observation = self.task_dispatcher_observation(&issue, cancel).await?;
        self.core().task_dispatcher_observe(project_id, &observation)?;
        self.task_watch_install_repository(project_id, noli_ui_api::WatchTarget::Issue { handle: issue }, cancel).await?;
        Ok(())
    }

    /// A watcher supplies only the resource identity. Eligibility never comes from its
    /// wake text, the model, a cached UI selection, or provider prose.
    pub(crate) async fn task_dispatcher_observation(self: &Arc<Self>,
        issue: &ForgeResourceHandle, cancel: &CancellationToken) -> Result<DispatchObservation> {
        let owner = ForgeReadOwner::Repository { repository: issue.repository_ref(), account: issue.account.clone() };
        let authority = self.forge_read_authority_with_priority(&owner,noli_forge::transport::Priority::Watcher,cancel).await?;
        let response = self.forge_issues_request_with_priority(&owner, ForgeIssuesRequest {
            read: ForgeIssueRead::Detail { handle: issue.clone() }, offline: false,
        }, noli_forge::transport::Priority::Watcher, cancel).await?;
        if !matches!(response.snapshot.freshness, ForgeFreshness::Fresh { .. }) {
            return Err(Failure::conflict("task_dispatcher_stale", "Refresh the issue before automatic admission."));
        }
        let ForgeIssueData::Detail(detail) = response.snapshot.data else {
            return Err(Failure::internal("task_dispatcher_detail", "Issue read returned a different resource."));
        };
        let mut dependencies: Option<Vec<ForgeIssue>> = Some(Vec::new());
        let mut page = 1;
        loop {
            let relations = self.forge_issues_request_with_priority(&owner, ForgeIssuesRequest {
                read: ForgeIssueRead::Relations { handle: issue.clone(), kind: ForgeIssueRelationKind::BlockedBy, page }, offline: false,
            }, noli_forge::transport::Priority::Watcher, cancel).await?;
            if relations.context != response.context || !matches!(relations.snapshot.freshness, ForgeFreshness::Fresh { .. }) {
                return Err(Failure::conflict("task_dispatcher_actor", "Issue authorization changed during dependency reads."));
            }
            let ForgeIssueData::Relations(relations) = relations.snapshot.data else {
                return Err(Failure::internal("task_dispatcher_relations", "Dependency read returned a different resource."));
            };
            if !matches!(relations.support, ForgeFeatureSupport::Supported)
                || !matches!(relations.permission, ForgeAccountPermission::Allowed) || relations.page.truncated {
                dependencies = None;
                break;
            }
            for relation in relations.page.items {
                let dependency_owner = ForgeReadOwner::Repository {
                    repository: relation.target.repository_ref(), account: issue.account.clone(),
                };
                let dependency = self.forge_issues_request_with_priority(&dependency_owner, ForgeIssuesRequest {
                    read: ForgeIssueRead::Detail { handle: relation.target }, offline: false,
                }, noli_forge::transport::Priority::Watcher, cancel).await?;
                if !matches!(dependency.snapshot.freshness, ForgeFreshness::Fresh { .. }) {
                    dependencies = None;
                    break;
                }
                let ForgeIssueData::Detail(dependency) = dependency.snapshot.data else {
                    return Err(Failure::internal("task_dispatcher_dependency", "Dependency read returned a different resource."));
                };
                if let Some(items) = &mut dependencies { items.push(dependency); }
            }
            if dependencies.is_none() { break; }
            match relations.page.next_page {
                Some(next) => page = next,
                None => break,
            }
        }
        self.ensure_forge_read_authority_with_priority(&owner,&authority,noli_forge::transport::Priority::Watcher,cancel).await?;
        // Re-read the source after dependency pagination. A concurrent label, assignment,
        // milestone or state edit invalidates the complete observation rather than mixing it.
        let current = self.forge_issues_request_with_priority(&owner, ForgeIssuesRequest {
            read: ForgeIssueRead::Detail { handle: issue.clone() }, offline: false,
        }, noli_forge::transport::Priority::Watcher, cancel).await?;
        if current.context != response.context || !matches!(current.snapshot.freshness, ForgeFreshness::Fresh { .. })
            || current.snapshot.data != ForgeIssueData::Detail(detail.clone()) {
            return Err(Failure::conflict("task_dispatcher_changed", "Issue changed during selection; wait for its next observation."));
        }
        DispatchObservation::from_issue(response.context, &detail, dependencies.as_deref(), crate::reactor::now_ms())
            .map_err(Failure::from)
    }

    pub(super) fn start_task_dispatcher(self: &Arc<Self>) {
        if self.task_dispatcher.started.swap(true, std::sync::atomic::Ordering::AcqRel) { return; }
        let runtime = Arc::downgrade(self);
        tokio::spawn(async move {
            let Some(owner) = runtime.upgrade() else { return; };
            // Subscribe before reading durable queues; a concurrent event cannot be lost.
            let mut watches = owner.task_watch_revision();
            let mut schedules = owner.schedule_revision();
            let mut settings = owner.native_settings.preference_updates();
            let shutdown = owner.task_dispatcher.shutdown.clone();
            if owner.core().task_dispatcher_recover(crate::reactor::now_ms()).is_err() {
                tracing::warn!("Dispatcher recovery requires attention");
                return;
            }
            drop(owner);
            let mut refresh_all = true;
            loop {
                let Some(owner) = runtime.upgrade() else { return; };
                if shutdown.is_cancelled() { return; }
                if let Err(error) = owner.task_dispatcher_drain(refresh_all, &shutdown).await {
                    tracing::warn!(code = %error.to_ui("dispatcher").code, "Dispatcher event projection requires attention");
                }
                refresh_all = false;
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    result = watches.changed() => { if result.is_err() { return; } },
                    result = schedules.changed() => { if result.is_err() { return; } },
                    result = settings.changed() => { if result.is_err() { return; } },
                    () = owner.task_dispatcher.kick.notified() => {},
                }
            }
        });
    }

    pub(super) async fn task_dispatcher_drain(self: &Arc<Self>, refresh_all: bool, cancel: &CancellationToken) -> Result<()> {
        use noli_core::task_schedules::DueTarget;
        let mut causes=std::collections::BTreeMap::<String,DispatchCause>::new();
        // A compact sweep also catches compiled defaults, source changes and desired
        // policy whose projection failed before it could record a dirty callback.
        // Do not narrow this to preference wakes without covering those causes.
        for project in self.core().task_dispatcher_policy_projects()? {
            if cancel.is_cancelled() {return Ok(());}
            let stored=self.core().task_dispatcher_control(&project.project_id)?;
            let projected=self.native_settings.task_dispatcher_policy(&project.repository_key).await
                .map_err(|message| Failure::internal("task_dispatcher_preferences", message))?;
            if refresh_all || stored.policy!=projected {causes.entry(project.project_id).or_default().refresh();}
        }
        for project in std::mem::take(&mut *self.task_dispatcher.projects.lock()) {causes.entry(project).or_default().refresh();}
        let start=self.core().task_watch_consumer_cursor("dispatcher190")?;
        let head=self.core().task_watch_event_head()?;
        let mut cursor=start;
        while cursor<head {
            let events=self.core().task_watch_events(cursor,256)?;
            if events.is_empty() {break;}
            for event in events.into_iter().take_while(|event|event.sequence<=head) {
                cursor=event.sequence;
                if event.event_class==noli_ui_api::EventClass::Comment {continue;}
                if let Some(watch)=self.core().task_watch(&event.watch_id)? {causes.entry(watch.project_id).or_default().observe(&event);}
            }
        }
        let schedules=self.core().pending_dispatcher_schedule_due(&self.identity().server_id,256)?;
        for event in &schedules {
            if let DueTarget::Dispatcher {project_id,..}=&event.target {causes.entry(project_id.clone()).or_default().refresh();}
        }
        let mut reconciled=std::collections::BTreeSet::new();
        for (project,cause) in causes {
            let full=cause.reconcile;
            self.task_dispatcher_project_event(&project,cause,cancel).await?;
            if full {reconciled.insert(project);}
        }
        if cursor>start && !self.core().task_watch_ack("dispatcher190",start,cursor)? {
            return Err(Failure::conflict("task_dispatcher_cursor","Dispatcher event ownership changed."));
        }
        for event in schedules {self.core().ack_schedule_due(&event.id)?;}
        loop {
            let schedules=self.core().pending_dispatcher_schedule_due(&self.identity().server_id,256)?;
            if schedules.is_empty() {break;}
            for event in schedules {
                if let DueTarget::Dispatcher {project_id,..}=&event.target {
                    if reconciled.insert(project_id.clone()) {
                        self.task_dispatcher_project_event(project_id,DispatchCause {reconcile:true,refresh:true,..Default::default()},cancel).await?;
                    }
                }
                self.core().ack_schedule_due(&event.id)?;
            }
        }
        Ok(())
    }

    async fn task_dispatcher_project_event(self: &Arc<Self>, project: &str, cause: DispatchCause, cancel: &CancellationToken) -> Result<()> {
        if cancel.is_cancelled() { return Err(Failure::other(noli_ui_api::ErrorClass::Cancelled, "task_dispatcher_cancelled", "Dispatcher is shutting down.")); }
        let result = self.task_dispatcher_drive(project, cause, cancel).await;
        match result {
            Ok(()) => {},
            Err(error) => {
                let failure = error.to_ui("dispatcher");
                // Provider prose and URLs never enter dispatcher status or model wakes.
                let detail = match failure.class {
                    noli_ui_api::ErrorClass::Auth => "Reconnect the acting account, then resume automatic Start.",
                    noli_ui_api::ErrorClass::Transport | noli_ui_api::ErrorClass::Unavailable => "Automatic Start is waiting for the native service to recover.",
                    _ => "Automatic Start needs attention. Check the repository, model, branch and attempt state.",
                };
                self.core().task_dispatcher_error(project, Some(detail))?;
                if failure.class == noli_ui_api::ErrorClass::Auth {
                    self.task_dispatcher_stop_attempts(project).await?;
                } else if matches!(failure.retry, noli_ui_api::Retry::After { .. } | noli_ui_api::Retry::Reconnect | noli_ui_api::Retry::Now) {
                    let delay = match failure.retry { noli_ui_api::Retry::After { ms } => ms.max(60_000), _ => 60_000 };
                    let due = self.core().task_dispatcher_retry_due(project, delay, crate::reactor::now_ms())?;
                    self.core().upsert_dispatcher_wake(&self.identity().server_id, project, "recovery", due)?;
                    self.wake_schedules();
                }
            },
        }
        Ok(())
    }

    /// Drain and project-event frames hold only this pinned allocation. The per-project
    /// drive owns attempt, saga and observation state; constructed inline at each caller,
    /// unoptimized poll frames repeated it until the drain exhausted a 2 MiB stack.
    fn task_dispatcher_drive<'a>(self: &'a Arc<Self>, project_id: &'a str, cause: DispatchCause, cancel: &'a CancellationToken) -> impl Future<Output = Result<()>> + 'a {
        Box::pin(self.task_dispatcher_drive_project(project_id, cause, cancel))
    }

    async fn task_dispatcher_drive_project(self: &Arc<Self>, project_id: &str, mut cause: DispatchCause, cancel: &CancellationToken) -> Result<()> {
        use noli_ui_api::*;
        let project = self.project(project_id)?;
        let previous = self.core().task_dispatcher_control(project_id)?;
        let control = self.task_dispatcher_control(project_id).await?;
        self.core().task_dispatcher_configure(project_id, &control.policy)?;
        if !control.policy.enabled {
            if previous.policy.enabled || previous.stopped { self.task_dispatcher_stop_attempts(project_id).await?; }
            self.core().cancel_dispatcher_wake(&self.identity().server_id, project_id, "budget")?;
            self.core().cancel_dispatcher_wake(&self.identity().server_id, project_id, "recovery")?;
            return Ok(());
        }
        if control.stopped { return Ok(()); }
        for attempt_id in &cause.attempts {
            self.task_dispatcher_attempt_event(attempt_id,cancel).await?;
            if self.core().task_admission(attempt_id)?.is_some_and(|admission|matches!(admission.state,TaskAdmissionState::Stopped|TaskAdmissionState::Released))
                && self.core().task_dispatcher_can_admit(project_id)? {cause.reconcile=true;}
        }
        if !cause.reconcile {
            for issue in &cause.issues {
                let observation=self.task_dispatcher_observation(issue,cancel).await?;
                self.core().task_dispatcher_observe(project_id,&observation)?;
            }
            if cause.issues.is_empty() || !self.core().task_dispatcher_can_admit(project_id)? {return Ok(());}
        }
        let pending = self.core().task_dispatcher_pending(project_id)?;
        for (_,attempt_id) in &pending {
            if let Some(attempt_id)=attempt_id {if !cause.attempts.contains(attempt_id) {self.task_dispatcher_attempt_event(attempt_id,cancel).await?;}}
        }
        let repository = project.repository.as_ref().and_then(RepositoryIdentity::repository_ref)
            .ok_or_else(|| Failure::input("task_dispatcher_repository", "Connect this project's native repository."))?;
        let client = self.forge_accounts().client_for_repository_with_priority(&repository,noli_forge::transport::Priority::Watcher,cancel).await.map_err(Failure::forge)?;
        let context = client.cache_context(&repository).await.map_err(Failure::forge)?;
        self.core().task_dispatcher_reauthorize(project_id, &context, crate::reactor::now_ms())?;
        let owner = ForgeReadOwner::Repository { repository: repository.clone(), account: context.account.clone() };
        let query = match repository.id.provider() {
            ForgeKind::Github => ForgeIssueQuery::Github { qualifiers: "is:issue is:open sort:created-asc".into() },
            ForgeKind::Gitlab => ForgeIssueQuery::Gitlab { search: String::new(), state: "opened".into(), labels: vec![], milestone: None, assignee_id: None, author_id: None, confidential: None, order_by: "created_at".into(), sort: "asc".into() },
        };
        self.task_watch_install_repository(project_id, WatchTarget::Backlog { repository, query: query.clone() }, cancel).await?;
        // Read the entire bounded backlog before selecting. Never let page arrival order
        // choose a winner or admit from an incomplete/truncated repository observation.
        let mut issues = Vec::new();
        let mut page = 1;
        loop {
            let result = self.forge_issues_request_with_priority(&owner, ForgeIssuesRequest { read: ForgeIssueRead::List { query: query.clone(), page }, offline: false }, noli_forge::transport::Priority::Watcher, cancel).await?;
            if result.context != context || !matches!(result.snapshot.freshness, ForgeFreshness::Fresh { .. }) {
                return Err(Failure::conflict("task_dispatcher_stale", "Refresh native repository state before admission."));
            }
            let ForgeIssueData::List(list) = result.snapshot.data else { return Err(Failure::internal("task_dispatcher_list", "Expected native issues.")); };
            if list.truncated || issues.len().saturating_add(list.items.len()) > 1000 {
                return Err(Failure::input("task_dispatcher_backlog_limit", "The authoritative backlog exceeds the bounded dispatcher scope."));
            }
            for issue in list.items {
                let listed = noli_core::task_snapshots::task_snapshot_content(&issue).ok().map(|(_, revision)| revision.key());
                issues.push((issue.handle, listed));
            }
            match list.next_page { Some(next) if next > page && next <= FORGE_ISSUE_MAX_PAGES => page = next, None => break,
                _ => return Err(Failure::input("task_dispatcher_pages", "Native issue pagination is incomplete.")) }
        }
        for (issue, attempt_id) in pending {
            if attempt_id.is_none() && issue.account == context.account && issue.repository_ref() == context.repository
                && !issues.iter().any(|(candidate, _)| candidate.same_resource(&issue)) { issues.push((issue, None)); }
        }
        // Explicit dirty identities from this drain's issue events are always
        // observed, listed or not: a dependency can reopen without the issue changing.
        for issue in &cause.issues {
            if !issues.iter().any(|(candidate, _)| candidate.same_resource(issue)) { issues.push((issue.clone(), None)); }
        }
        // Otherwise observe only new, changed or disappeared issues unless this
        // pass must refresh all. Unchanged issues keep their observation and watch.
        let stored = if cause.refresh { Vec::new() } else {
            let (core, project_key) = (self.core().clone(), project_id.to_owned());
            let identities = issues.iter().map(|(issue, _)| issue.clone()).collect::<Vec<_>>();
            tokio::task::spawn_blocking(move || core.task_dispatcher_observations(&project_key, &identities)).await
                .map_err(|_| Failure::internal("task_dispatcher_observations", "Stored observations could not be read."))??
        };
        let mut changed = Vec::new();
        for (issue, listed) in issues {
            let previous = stored.iter().find(|stored| stored.issue.same_resource(&issue));
            let dirty = cause.issues.iter().any(|explicit| explicit.same_resource(&issue));
            if cause.refresh || dirty || needs_observation(previous, &context, listed.as_deref()) { changed.push(issue); }
        }
        let mut changed = changed.into_iter();
        let mut running = futures::stream::FuturesUnordered::new();
        loop {
            while running.len() < OBSERVATION_CONCURRENCY {
                let Some(issue) = changed.next() else { break; };
                running.push(self.task_dispatcher_observe_issue(project_id, issue, cancel));
            }
            let Some(observed) = running.next().await else { break; };
            observed?;
        }
        drop(running);
        let branches = self.project_branches(project_id).await?;
        let base = project.default_branch.as_ref().and_then(|name| branches.branches.iter().find(|branch| &branch.reference == name || &branch.name == name))
            .map(|branch| branch.reference.clone()).ok_or_else(|| Failure::input("task_dispatcher_base", "Choose the project's default branch before automatic Start."))?;
        loop {
            let mut workspaces = self.task_dispatcher_observe_workspaces(project_id, false).await?;
            let occupied = self.core().task_dispatcher_workspace_count(project_id, &workspaces.presence)?;
            let now = crate::reactor::now_ms();
            let Some(permit) = self.core().task_dispatcher_reserve_next(project_id, occupied, now)? else { break; };
            let request = TaskStartRequest { project_id: project_id.into(), issue: permit.issue.clone(), role: TaskAttemptRole::Writer, base: base.clone(),
                settings: ThreadSettings { approval: ApprovalMode::AlwaysAsk, model: Some(permit.model.clone()), thinking: None, auto_compaction: None, extended_context: None, prewalk: None, profile: None } };
            let maximum = control.policy.max_workspaces;
            let mut restored = 0;
            let result = loop {
                let result = self.task_start_admitted(request.clone(), |tx, attempt| {
                    // The canonical saga has inserted this planned workspace and holds the
                    // project gate. Count it here to fence concurrent manual reservations.
                    self.task_dispatcher_workspace_fence(tx, project_id, &workspaces, maximum)?;
                    noli_core::task_dispatcher::bind_permit(tx, &permit, attempt)
                }).await;
                // A worktree was recreated after occupancy was observed, so the reservation
                // rolled back and the permit is still unbound. Observe again; after a second
                // such race, count every worktree as occupied instead of chasing it.
                if matches!(&result, Err(Failure::Core(noli_core::CoreError::Conflict { code: WORKSPACES_RESTORED, .. }))) {
                    restored += 1;
                    workspaces = self.task_dispatcher_observe_workspaces(project_id, restored >= 2).await?;
                    continue;
                }
                break result;
            };
            match result {
                Ok(attempt) => self.task_dispatcher_attempt_event(&attempt.association.attempt_id, cancel).await?,
                Err(error) => {
                    if let Some(id) = self.core().task_dispatcher_permit_attempt(&permit)? {
                        if let Some((_, revision)) = self.core().task_dispatcher_attempt_state(&id)? {
                            self.core().task_dispatcher_transition(&id, revision, TaskDispatchState::ReconciliationRequired, now)?;
                        }
                    } else {
                        let failure = error.to_ui("dispatcher");
                        if let Retry::After { ms } = failure.retry {
                            // Bounded exponential backoff, never earlier than the provider's Retry-After.
                            let due = self.core().task_dispatcher_retry_due(project_id, ms, now)?;
                            self.core().task_dispatcher_retry(&permit, due, now)?;
                            self.core().upsert_dispatcher_wake(&self.identity().server_id, project_id, &permit.id, due)?;
                            self.wake_schedules();
                        } else { self.core().task_dispatcher_fail(&permit, now)?; }
                    }
                    return Err(error);
                },
            }
        }
        if self.core().task_dispatcher_waiting_for_budget(project_id)? {
            let now = crate::reactor::now_ms();
            self.core().upsert_dispatcher_wake(&self.identity().server_id, project_id, "budget", now.saturating_sub(now.rem_euclid(86_400_000)).saturating_add(86_400_000))?;
            self.wake_schedules();
        }
        self.core().task_dispatcher_error(project_id, None)?;
        Ok(())
    }

    async fn task_dispatcher_attempt_event(self: &Arc<Self>, id: &noli_ui_api::TaskAttemptId, cancel: &CancellationToken) -> Result<()> {
        use noli_ui_api::*;
        let Some((previous, mut revision)) = self.core().task_dispatcher_attempt_state(id)? else { return Ok(()); };
        let Some(attempt) = self.core().task_attempt(id)? else { return Ok(()); };
        let Some(admission) = self.core().task_admission(id)? else { return Ok(()); };
        let thread = &attempt.association.thread_id;
        // Invalidate old green evidence before an event's asynchronous native reads.
        if previous == TaskDispatchState::ReadyToMerge {
            self.core().task_dispatcher_transition(id, revision, TaskDispatchState::WaitingForInput, crate::reactor::now_ms())?;
            revision += 1;
        }
        if let Some(budget) = self.core().task_dispatcher_accounting_budget(id)? {
            let (spent, complete) = self.task_dispatcher_usage(&budget, thread).await?;
            self.core().task_dispatcher_account(id, Some(spent), complete)?;
        }
        if matches!(admission.state, TaskAdmissionState::Stopped | TaskAdmissionState::Released) {
            self.core().task_dispatcher_confirm_stopped(id, crate::reactor::now_ms())?;
            return Ok(());
        }
        if matches!(previous, TaskDispatchState::Stopped | TaskDispatchState::Completed) { return Ok(()); }
        let thread_id = noli_core::ThreadId::new(thread);
        let next = if attempt.phase != TaskSagaPhase::Active || admission.state != TaskAdmissionState::Active {
            TaskDispatchState::ReconciliationRequired
        } else if let Some(state) = self.core().task_dispatcher_native_state(&thread_id)? {
            state
        } else {
            let mut review = self.core().task_acceptance(id)?.map(|evidence| evidence.review);
            for watch in self.core().task_watch_summaries(thread)? {
                if watch.owner.attempt_id.as_ref() != Some(id) { continue; }
                let handle = match watch.target {
                    WatchTarget::Review { handle, .. } | WatchTarget::Ci { handle } if handle.kind == ForgeResourceKind::Review => handle,
                    _ => continue,
                };
                if review.as_ref().is_some_and(|selected| !selected.same_resource(&handle)) {
                    return Err(Failure::conflict("task_dispatcher_review", "Choose the task's authoritative review before automatic readiness observation."));
                }
                review = Some(handle);
            }
            if let Some(review) = review {
                let observed = self.forge_resources_request_with_priority(thread, ForgeResourcesRequest::Read { handle: review.clone(), offline: false }, noli_forge::transport::Priority::Watcher, cancel).await?;
                if !matches!(observed.snapshot.freshness, ForgeFreshness::Fresh { .. }) {
                    return Err(Failure::conflict("task_dispatcher_review_stale", "Fresh native review evidence is required."));
                }
                let ForgeResourceData::Review(detail) = observed.snapshot.resource.data else {
                    return Err(Failure::input("task_dispatcher_review", "Expected the attempt's native review."));
                };
                let head = detail.head_sha.as_deref().ok_or_else(|| Failure::conflict("task_dispatcher_review_head", "Native review head is unknown."))?;
                if detail.head_ref != attempt.branch {
                    return Err(Failure::conflict("task_dispatcher_review_branch", "The native review does not belong to this task branch."));
                }
                let readiness = self.forge_merge_readiness_with_priority(&ForgeReadOwner::Thread { thread_id: thread.clone() }, &review, head, &detail.target_ref, noli_forge::transport::Priority::Watcher, cancel).await?;
                let state = readiness_state(&readiness);
                if state == TaskDispatchState::ReadyToMerge {
                    //179 captures local HEAD and exact native commit/review/CI provenance.
                    // This is evidence, never a merge action or approval permission.
                    self.task_acceptance_observe_background(TaskAcceptanceRequest { attempt_id: id.clone(), review }).await?;
                }
                state
            } else { TaskDispatchState::WaitingForReview }
        };
        if next != previous || previous == TaskDispatchState::ReadyToMerge {
            self.core().task_dispatcher_transition(id, revision, next, crate::reactor::now_ms())?;
            self.task_progress_changed(thread)?;
        }
        Ok(())
    }
}

fn readiness_state(readiness: &noli_ui_api::ForgeMergeReadiness) -> noli_ui_api::TaskDispatchState {
    use noli_ui_api::{ForgeMergeReadiness as Readiness, TaskDispatchState as State};
    match readiness {
        Readiness::Ready { .. } => State::ReadyToMerge,
        Readiness::Blocked { checks_ready: false, .. } => State::WaitingForCi,
        Readiness::Blocked { approvals_ready: false, .. } => State::WaitingForReview,
        Readiness::Blocked { .. } | Readiness::Unknown { .. } => State::WaitingForInput,
    }
}

#[cfg(test)]
#[path = "task_dispatcher_tests.rs"]
mod tests;
