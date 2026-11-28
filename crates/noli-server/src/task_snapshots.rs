//! Native snapshot reads derive issue authority from the persisted saga association.
use std::sync::Arc;
use noli_forge::{forge_issues, ForgeError};
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use crate::runtime::{Failure, Result, Runtime};

fn cancelled(cancel:&CancellationToken) -> Result<()> {
    if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Snapshot read cancelled.".into()))); }
    Ok(())
}
fn denied() -> Failure { Failure::input("task_snapshot_scope", "This attempt does not belong to the owning conversation.") }
/// Core is synchronous SQLite; snapshot refreshes run on async workers, including
/// the watcher sweep, so their storage work uses the blocking pool (PERFORMANCE.md §4).
async fn snapshot_store<T: Send + 'static>(runtime:&Arc<Runtime>, work:impl FnOnce(&Runtime) -> Result<T> + Send + 'static) -> Result<T> {
    let runtime=runtime.clone();
    tokio::task::spawn_blocking(move || work(&runtime)).await.map_err(|_| Failure::internal("task_snapshot_store", "Snapshot storage work did not finish."))?
}

/// Retained by187's native cursor. It owns the existing account cache lease for
/// the canonical issue target, which may differ from the thread's Git repository.
pub(crate) struct TaskSnapshotReadGuard {
    association:TaskAssociation,
    revision:u64,
    lease:crate::forge_accounts::ForgeCacheLease,
}
impl TaskSnapshotReadGuard {
    pub(crate) fn context(&self)->&ForgeCacheContext { self.lease.context() }
}

impl Runtime {
    /// The native host derives `thread` from its live caller, never model arguments.
    pub async fn task_snapshot_refresh(self:&Arc<Self>, thread:&str, id:&TaskAttemptId, cancel:&CancellationToken) -> Result<TaskSnapshotCommit> {
        self.task_snapshot_refresh_thread(thread,id,cancel,false).await
    }
    pub(crate) async fn task_snapshot_refresh_watched(self:&Arc<Self>, thread:&str, id:&TaskAttemptId, cancel:&CancellationToken) -> Result<TaskSnapshotCommit> {
        self.task_snapshot_refresh_thread(thread,id,cancel,true).await
    }
    async fn task_snapshot_refresh_thread(self:&Arc<Self>, thread:&str, id:&TaskAttemptId, cancel:&CancellationToken, watched:bool) -> Result<TaskSnapshotCommit> {
        cancelled(cancel)?;
        let (owner,attempt_id)=(thread.to_owned(),id.clone());
        let attempt=snapshot_store(self, move |runtime| {
            let attempt=runtime.core().task_attempt(&attempt_id)?.ok_or_else(denied)?;
            if attempt.association.thread_id != owner || !attempt.thread_created || attempt.phase != TaskSagaPhase::Active { return Err(denied()); }
            runtime.summary(&owner)?;
            Ok(attempt)
        }).await?;
        self.task_snapshot_refresh_owned(attempt,cancel,watched).await
    }
    /// Saga recovery owns a project and machine before a real thread exists.
    pub(crate) async fn task_snapshot_refresh_saga(self:&Arc<Self>, project_id:&str, id:&TaskAttemptId, cancel:&CancellationToken) -> Result<TaskSnapshotCommit> {
        cancelled(cancel)?;
        let attempt=self.core().task_attempt(id)?.ok_or_else(denied)?;
        if attempt.association.project_id != project_id || attempt.association.machine_id != self.identity.server_id
            || matches!(attempt.phase,TaskSagaPhase::Compensating|TaskSagaPhase::Compensated) { return Err(denied()); }
        self.project(project_id)?;
        if attempt.thread_created { self.summary(&attempt.association.thread_id)?; }
        self.task_snapshot_refresh_owned(attempt,cancel,false).await
    }
    async fn task_snapshot_refresh_owned(self:&Arc<Self>, attempt:TaskAttempt, cancel:&CancellationToken, watched:bool) -> Result<TaskSnapshotCommit> {
        let thread=noli_core::ThreadId::new(&attempt.association.thread_id);
        self.snapshot_refreshes.run(&thread,Box::pin(self.task_snapshot_refresh_serial(attempt,cancel,watched))).await
    }
    async fn task_snapshot_refresh_serial(self:&Arc<Self>, attempt:TaskAttempt, cancel:&CancellationToken, watched:bool) -> Result<TaskSnapshotCommit> {
        cancelled(cancel)?;
        let attempt_id=attempt.association.attempt_id.clone();
        let current=snapshot_store(self, move |runtime| runtime.core().task_attempt(&attempt_id)?.ok_or_else(denied)).await?;
        if current.association != attempt.association || current.phase != attempt.phase { return Err(Failure::conflict("task_snapshot_association", "The issue association or saga phase changed while waiting to read.")); }
        let id=&attempt.association.attempt_id;
        let repository=attempt.association.issue.repository_ref();
        let accounts=self.forge_accounts();
        let priority=if watched {noli_forge::transport::Priority::Watcher} else {noli_forge::transport::Priority::Interactive};
        let client=accounts.client_for_repository_with_priority(&repository,priority,cancel).await.map_err(Failure::forge)?;
        let context=client.cache_context(&repository).await.map_err(Failure::forge)?;
        attempt.association.issue.validate_for(&context).map_err(|message| Failure::input("task_snapshot_actor",message))?;
        cancelled(cancel)?;
        let (capture_id,capture_context)=(id.clone(),context.clone());
        let ticket=snapshot_store(self, move |runtime| Ok(runtime.core().task_snapshot_capture(&capture_id,&capture_context)?)).await?;
        let fetched = async {
            let wrapped=crate::runtime::task_watchers::WatchClient::new(&client,accounts.resource_cache(),&context);
            let located=if watched { forge_issues::locate_issue(&wrapped,&context,&attempt.association.issue,cancel).await? }
                else { forge_issues::locate_issue(&client,&context,&attempt.association.issue,cancel).await? };
            let target_repository=located.handle.repository_ref();
            let target_client=if target_repository != repository {
                Some(accounts.client_for_repository_with_priority(&target_repository,priority,cancel).await?)
            } else { None };
            let active=target_client.as_ref().unwrap_or(&client);
            let target_context=active.cache_context(&target_repository).await?;
            located.handle.validate_for(&target_context).map_err(|_| ForgeError::PermissionDenied("The moved issue requires the same acting account in its target repository.".into()))?;
            let issue=if let Some(issue)=located.observation { issue } else {
                let read=ForgeIssueRead::Detail {handle:located.handle};
                let wrapped=crate::runtime::task_watchers::WatchClient::new(active,accounts.resource_cache(),&target_context);
                let data=if watched { forge_issues::read(&wrapped,&target_context,&read,cancel).await? }
                    else { forge_issues::read(active,&target_context,&read,cancel).await? };
                forge_issues::validate_data(&target_context,&read,&data)?;
                let ForgeIssueData::Detail(issue)=data else { return Err(ForgeError::Failed("Native issue detail returned another resource.".into())); };
                issue
            };
            active.ensure_current().await?;
            Ok::<_,ForgeError>((issue,target_context,located.moved_from))
        }.await;
        // Do not commit private bytes from an old actor, origin configuration,
        // native association or cancellation epoch after any awaited operation.
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        let (attempt_id,expected)=(id.clone(),attempt.clone());
        snapshot_store(self, move |runtime| {
            let current=runtime.core().task_attempt(&attempt_id)?.ok_or_else(denied)?;
            if current.association != expected.association || current.phase != expected.phase { return Err(Failure::conflict("task_snapshot_association", "The issue association or saga phase changed during the read.")); }
            if current.thread_created { runtime.summary(&current.association.thread_id)?; }
            Ok(())
        }).await?;
        let outcome=match fetched {
            Ok((issue,target_context,moved_from)) => {
                if moved_from.is_some() || issue.handle.repository != attempt.association.issue.repository {
                    TaskSnapshotObserved::MovedIssue {source:attempt.association.issue,issue,context:target_context}
                } else { TaskSnapshotObserved::Issue {issue} }
            },
            Err(ForgeError::NotFound(_)) => TaskSnapshotObserved::Unavailable,
            Err(ForgeError::Auth(_) | ForgeError::PermissionDenied(_)) => TaskSnapshotObserved::PermissionLost,
            Err(error) => return Err(Failure::forge(error)),
        };
        let observation=TaskSnapshotObservation {ticket,checked_ms:crate::reactor::now_ms(),outcome};
        snapshot_store(self, move |runtime| Ok(runtime.core().task_snapshot_observe(&observation)?)).await
    }
    /// Historical immutable revisions are scoped untrusted tool results. Revalidate
    /// current resource permission even when a caller requests an older revision.
    pub async fn task_snapshot_read(self:&Arc<Self>, thread:&str, id:&TaskAttemptId, sequence:u64, cancel:&CancellationToken) -> Result<TaskIssueSnapshot> {
        self.task_snapshot_read_scoped(thread,id,sequence,cancel).await.map(|(snapshot,_)|snapshot)
    }
    pub(crate) async fn task_snapshot_read_scoped(self:&Arc<Self>, thread:&str, id:&TaskAttemptId, sequence:u64, cancel:&CancellationToken) -> Result<(TaskIssueSnapshot,TaskSnapshotReadGuard)> {
        let guard=self.task_snapshot_capture_read_guard(thread,id,cancel).await?;
        let snapshot=self.core().task_snapshot(id,sequence)?;
        if snapshot.issue.account != guard.context().account || snapshot.issue.origin != guard.context().repository.origin { return Err(denied()); }
        self.task_snapshot_read_guard_current(thread,&guard,cancel).await?;
        Ok((snapshot,guard))
    }
    ///185/187 can guard ID-only attempt/watch lookup without copying a snapshot body.
    pub(crate) async fn task_snapshot_capture_read_guard(self:&Arc<Self>, thread:&str, id:&TaskAttemptId, cancel:&CancellationToken) -> Result<TaskSnapshotReadGuard> {
        let result=self.task_snapshot_refresh(thread,id,cancel).await?;
        if result.status.availability != TaskSnapshotAvailability::Available { return Err(Failure::forge(ForgeError::PermissionDenied("This issue is not currently readable by the acting account.".into()))); }
        let attempt=self.core().task_attempt(id)?.ok_or_else(denied)?;
        if attempt.association.thread_id != thread || attempt.association.machine_id != self.identity.server_id || attempt.phase != TaskSagaPhase::Active { return Err(denied()); }
        let lease=self.forge_accounts().cache_lease_for_repository(&attempt.association.issue.repository_ref()).await.map_err(Failure::forge)?;
        let guard=TaskSnapshotReadGuard {association:attempt.association,revision:attempt.revision,lease};
        self.task_snapshot_read_guard_current(thread,&guard,cancel).await?;
        Ok(guard)
    }
    /// Revalidate provider permission as well as credential/session epochs before
    /// releasing any retained continuation. Historical snapshot bytes stay immutable.
    pub(crate) async fn ensure_task_snapshot_read_guard(self:&Arc<Self>, thread:&str, guard:&TaskSnapshotReadGuard, cancel:&CancellationToken) -> Result<()> {
        self.task_snapshot_read_guard_current(thread,guard,cancel).await?;
        let refreshed=self.task_snapshot_refresh(thread,&guard.association.attempt_id,cancel).await?;
        if refreshed.status.availability != TaskSnapshotAvailability::Available { return Err(Failure::forge(ForgeError::PermissionDenied("This issue is not currently readable by the acting account.".into()))); }
        self.task_snapshot_read_guard_current(thread,guard,cancel).await
    }
    async fn task_snapshot_read_guard_current(&self, thread:&str, guard:&TaskSnapshotReadGuard, cancel:&CancellationToken) -> Result<()> {
        cancelled(cancel)?;
        guard.lease.ensure_current().await.map_err(Failure::forge)?;
        let attempt=self.core().task_attempt(&guard.association.attempt_id)?.ok_or_else(denied)?;
        let status=self.core().task_snapshot_status(&guard.association.attempt_id)?.ok_or_else(denied)?;
        if attempt.revision != guard.revision || attempt.association != guard.association || attempt.association.thread_id != thread || attempt.phase != TaskSagaPhase::Active
            || status.availability != TaskSnapshotAvailability::Available || &status.context != guard.context()
            || attempt.association.issue.account != guard.context().account || attempt.association.issue.repository_ref() != guard.context().repository { return Err(denied()); }
        self.summary(thread)?;
        cancelled(cancel)
    }
    /// Browser detail reads also record changes for existing attempts, but never
    /// allocate an attempt, seed native instructions or act on an offline cache.
    pub(crate) fn task_snapshot_capture_for_issue(&self, issue:&ForgeResourceHandle, context:&ForgeCacheContext) -> Result<Vec<TaskSnapshotTicket>> {
        let mut tickets=Vec::new();
        for attempt in self.core().task_attempts_for_issue(issue)? {
            if !attempt.thread_created || attempt.phase != TaskSagaPhase::Active || !attempt.association.issue.same_resource(issue) { continue; }
            if self.core().task_snapshot_status(&attempt.association.attempt_id)?.is_some() {
                tickets.push(self.core().task_snapshot_capture(&attempt.association.attempt_id,context)?);
            }
        }
        Ok(tickets)
    }
    pub(crate) fn task_snapshot_observe_issue_read(&self, tickets:Vec<TaskSnapshotTicket>, fetched:&std::result::Result<ForgeIssueData,ForgeError>, checked_ms:i64) -> Result<()> {
        for ticket in tickets {
            let outcome=match fetched {
                Ok(ForgeIssueData::Detail(issue)) => TaskSnapshotObserved::Issue {issue:issue.clone()},
                Err(ForgeError::NotFound(_)) => TaskSnapshotObserved::Unavailable,
                Err(ForgeError::Auth(_) | ForgeError::PermissionDenied(_)) => TaskSnapshotObserved::PermissionLost,
                _ => continue,
            };
            match self.core().task_snapshot_observe(&TaskSnapshotObservation {ticket,checked_ms,outcome}) {
                Ok(_) => {},
                // A newer watcher/browser read supersedes this passive observation.
                // The valid browser response is still returned, with no stale diff.
                Err(noli_core::CoreError::Conflict {code:"task_snapshot_changed",..}) => {},
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}
