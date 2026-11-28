//! Immutable revisions on the saga's canonical attempt, with fenced observation commits.
use noli_ui_api::*;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};
use crate::{Core, CoreError, DecidedEvent, Result, ThreadId};
use crate::projection::Collector;

const SNAPSHOT_BYTES: usize = 256 * 1024;
fn invalid(message: &str) -> CoreError { CoreError::InvalidInput(message.into()) }
fn conflict() -> CoreError { CoreError::conflict("task_snapshot_changed", "The observation is stale. Fetch the current issue again.") }
fn encode<T: serde::Serialize>(value: &T) -> Result<String> { Ok(serde_json::to_string(value)?) }
fn decode<T: serde::de::DeserializeOwned>(row: &rusqlite::Row<'_>) -> rusqlite::Result<T> {
    serde_json::from_str(&row.get::<_, String>(0)?).map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))
}
fn status_in(conn: &Connection, id: &TaskAttemptId) -> Result<Option<TaskSnapshotStatus>> {
    Ok(conn.query_row("SELECT status_json FROM task_snapshot_heads WHERE attempt_id=?1", [id.as_str()], decode).optional()?)
}
fn snapshot_in(conn: &Connection, id: &TaskAttemptId, sequence: u64) -> Result<TaskIssueSnapshot> {
    Ok(conn.query_row("SELECT record_json FROM task_issue_snapshots WHERE attempt_id=?1 AND sequence=?2", params![id.as_str(), sequence], decode)?)
}
fn save_status(tx: &Transaction<'_>, status: &TaskSnapshotStatus) -> Result<()> {
    tx.execute("UPDATE task_snapshot_heads SET status_json=?2 WHERE attempt_id=?1", params![status.attempt_id.as_str(), encode(status)?])?;
    Ok(())
}
fn next(sequence: u64) -> Result<u64> {
    sequence.checked_add(1).filter(|n| *n <= i64::MAX as u64).ok_or_else(|| invalid("Snapshot sequence exhausted."))
}
fn current_context(tx:&Transaction<'_>, context:&ForgeCacheContext, permission_loss:bool) -> Result<()> {
    let account=crate::forge_accounts::account_on(tx,&context.account)?.ok_or_else(conflict)?;
    let origin=crate::forge_identity::origin_on(tx,&context.repository.origin)?.ok_or_else(conflict)?;
    let binding=if context.binding_generation.is_some() { crate::forge_accounts::binding_on(tx,&context.repository)? } else { None };
    if account.origin != context.repository.origin || account.authorization_generation != context.authorization_generation
        || (!permission_loss && account.state != ForgeAccountState::Ready)
        || origin.revision != context.origin_revision || origin.ca_policy != context.ca_policy
        || context.binding_generation.is_some_and(|generation|binding.as_ref().is_none_or(|value|value.generation != generation || value.account != context.account)) { return Err(conflict()); }
    Ok(())
}

/// Hash exactly the six specified fields. Set ordering has no semantic significance;
/// text, null versus empty, state and complete native metadata remain exact. The milestone
/// is the assignment only: its state and due date are milestone metadata, not issue changes.
pub fn task_snapshot_content(issue: &ForgeIssue) -> Result<(TaskSnapshotContent, TaskSnapshotRevision)> {
    if !["open", "opened", "closed"].contains(&issue.state.as_str()) { return Err(invalid("Unsupported issue state.")); }
    let milestone = issue.milestone.as_ref().map(|value| TaskSnapshotMilestone { id: value.id.clone(), title: value.title.clone() });
    let mut content = TaskSnapshotContent { title: issue.title.clone(), body: issue.body.clone(), labels: issue.labels.clone(), state: issue.state.clone(), assignees: issue.assignees.clone(), milestone };
    content.labels.sort_unstable(); content.labels.dedup();
    content.assignees.sort_unstable_by(|a,b| (&a.id, &a.login, &a.display_name).cmp(&(&b.id, &b.login, &b.display_name)));
    if content.assignees.windows(2).any(|w| w[0].id == w[1].id && w[0] != w[1]) { return Err(invalid("Conflicting native assignee metadata.")); }
    content.assignees.dedup();
    let bytes = serde_json::to_vec(&content)?;
    if bytes.len() > SNAPSHOT_BYTES { return Err(invalid("Issue snapshot exceeds 256 KiB.")); }
    let revision = TaskSnapshotRevision { updated_ms: issue.updated_ms, content_hash: format!("{:x}", Sha256::digest(bytes)) };
    Ok((content, revision))
}
pub fn task_snapshot_diff(before: &TaskSnapshotContent, after: &TaskSnapshotContent) -> Vec<TaskSnapshotFieldDiff> {
    let mut fields = Vec::with_capacity(6);
    macro_rules! field { ($name:ident, $variant:ident) => { if before.$name != after.$name { fields.push(TaskSnapshotFieldDiff::$variant { before: before.$name.clone(), after: after.$name.clone() }); } }; }
    field!(title, Title); field!(body, Body); field!(labels, Labels); field!(state, State); field!(assignees, Assignees); field!(milestone, Milestone);
    fields
}
fn make_snapshot(id: &TaskAttemptId, sequence: u64, issue: &ForgeIssue, context: &ForgeCacheContext, checked_ms: i64) -> Result<TaskIssueSnapshot> {
    issue.handle.validate_for(context).map_err(invalid)?;
    if issue.handle.kind != ForgeResourceKind::Issue || checked_ms < 0 { return Err(invalid("Invalid issue snapshot observation.")); }
    let (content, revision) = task_snapshot_content(issue)?;
    let snapshot = TaskIssueSnapshot { attempt_id: id.clone(), sequence, issue: issue.handle.clone(), revision, content, context: context.clone(), observed_ms: checked_ms };
    if encode(&snapshot)?.len() > SNAPSHOT_BYTES + 16 * 1024 { return Err(invalid("Issue snapshot metadata exceeds its bound.")); }
    Ok(snapshot)
}
fn insert_snapshot(tx: &Transaction<'_>, snapshot: &TaskIssueSnapshot) -> Result<()> {
    tx.execute("INSERT INTO task_issue_snapshots(attempt_id,sequence,record_json) VALUES(?1,?2,?3)", params![snapshot.attempt_id.as_str(), snapshot.sequence, encode(snapshot)?])?;
    Ok(())
}
fn publish_change(tx:&Transaction<'_>, out:&mut Collector, change:&TaskSnapshotChange) -> Result<()> {
    let seq=crate::store::append_decided(tx,out,Some(&ThreadId::new(&change.notice.thread_id)),None,change.observed_ms,&DecidedEvent::TaskSnapshotObserved {change:change.clone()})?;
    tx.execute("UPDATE task_snapshot_changes SET event_seq=?3 WHERE attempt_id=?1 AND sequence=?2 AND event_seq IS NULL",params![change.notice.attempt_id.as_str(),change.notice.sequence,seq])?;
    Ok(())
}
/// Runs in177's reservation hook, before branch/worktree/thread side effects.
pub fn task_snapshot_start_in(tx: &Transaction<'_>, attempt: &TaskAttempt, issue: &ForgeIssue, context: &ForgeCacheContext, checked_ms: i64) -> Result<TaskIssueSnapshot> {
    let canonical = crate::task_saga::load_in(tx, &attempt.association.attempt_id)?.ok_or_else(|| invalid("Snapshot requires a canonical task reservation."))?;
    if canonical.association != attempt.association || !attempt.association.issue.same_resource(&issue.handle)
        || &attempt.association.provenance.context != context { return Err(invalid("Start snapshot differs from its canonical association.")); }
    current_context(tx,context,false)?;
    let snapshot = make_snapshot(&attempt.association.attempt_id, 0, issue, context, checked_ms)?;
    if attempt.association.provenance.snapshot_revision != snapshot.revision.key() { return Err(invalid("Start snapshot revision differs from reservation provenance.")); }
    if status_in(tx, &snapshot.attempt_id)?.is_some() {
        let prior = snapshot_in(tx, &snapshot.attempt_id, 0)?;
        if prior.revision != snapshot.revision || prior.issue != snapshot.issue || prior.content != snapshot.content || prior.context != snapshot.context { return Err(invalid("The immutable start snapshot already differs.")); }
        return Ok(prior);
    }
    insert_snapshot(tx, &snapshot)?;
    let status = TaskSnapshotStatus { attempt_id: snapshot.attempt_id.clone(), sequence: 0, snapshot_sequence: 0, request_sequence: 0, context: context.clone(), availability: TaskSnapshotAvailability::Available, checked_ms };
    tx.execute("INSERT INTO task_snapshot_heads(attempt_id,status_json) VALUES(?1,?2)", params![snapshot.attempt_id.as_str(), encode(&status)?])?;
    Ok(snapshot)
}

impl Core {
    pub fn task_snapshot_status(&self, id: &TaskAttemptId) -> Result<Option<TaskSnapshotStatus>> { status_in(&*self.read()?, id) }
    pub fn task_snapshot(&self, id: &TaskAttemptId, sequence: u64) -> Result<TaskIssueSnapshot> { snapshot_in(&*self.read()?, id, sequence) }
    /// Capture before HTTP. Starting a newer request fences every older response,
    /// including requests started under an obsolete account authorization generation.
    pub fn task_snapshot_capture(&self, id: &TaskAttemptId, context: &ForgeCacheContext) -> Result<TaskSnapshotTicket> {
        let mut conn = self.conn(); let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let attempt = crate::task_saga::load_in(&tx, id)?.ok_or_else(|| invalid("Unknown task attempt."))?;
        if matches!(attempt.phase,TaskSagaPhase::Compensating|TaskSagaPhase::Compensated) { return Err(invalid("Issue observations require a retained, uncompensated canonical attempt.")); }
        let mut status = status_in(&tx,id)?.ok_or_else(|| invalid("Task start snapshot is missing."))?;
        attempt.association.issue.validate_for(context).map_err(invalid)?;
        current_context(&tx,context,true)?;
        status.request_sequence = next(status.request_sequence)?;
        status.context = context.clone();
        let ticket = TaskSnapshotTicket { attempt_id:id.clone(), expected_sequence:status.sequence, request_sequence:status.request_sequence, context:context.clone() };
        save_status(&tx,&status)?; tx.commit()?; Ok(ticket)
    }
    /// Commit only fresh, natively authorized observations. The server must recheck
    /// its owner/client lease immediately before this synchronous transaction.
    pub fn task_snapshot_observe(&self, observation: &TaskSnapshotObservation) -> Result<TaskSnapshotCommit> {
        let ticket = &observation.ticket;
        let outcome_hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&(&ticket.context,&observation.outcome))?));
        let mut conn = self.conn(); let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let receipt: Option<String> = tx.query_row("SELECT outcome_hash FROM task_snapshot_receipts WHERE attempt_id=?1 AND request_sequence=?2", params![ticket.attempt_id.as_str(),ticket.request_sequence], |row| row.get(0)).optional()?;
        if let Some(hash) = receipt {
            if hash != outcome_hash { return Err(invalid("An observation request cannot be rebound.")); }
            let status = status_in(&tx,&ticket.attempt_id)?.ok_or_else(|| invalid("Task start snapshot is missing."))?;
            // Replays report the current head, never restore an old availability state.
            tx.commit()?; return Ok(TaskSnapshotCommit { status,change:None });
        }
        let attempt = crate::task_saga::load_in(&tx,&ticket.attempt_id)?.ok_or_else(|| invalid("Unknown task attempt."))?;
        if matches!(attempt.phase,TaskSagaPhase::Compensating|TaskSagaPhase::Compensated) { return Err(conflict()); }
        let mut status = status_in(&tx,&ticket.attempt_id)?.ok_or_else(|| invalid("Task start snapshot is missing."))?;
        if status.sequence != ticket.expected_sequence || status.request_sequence != ticket.request_sequence || status.context != ticket.context || observation.checked_ms < status.checked_ms { return Err(conflict()); }
        current_context(&tx,&ticket.context,matches!(&observation.outcome,TaskSnapshotObserved::PermissionLost))?;
        let previous = snapshot_in(&tx,&ticket.attempt_id,status.snapshot_sequence)?;
        let mut lifecycle = Vec::with_capacity(3);
        let mut fields = Vec::new();
        let mut after_issue = previous.issue.clone();
        let mut revision = previous.revision.clone();
        match &observation.outcome {
            TaskSnapshotObserved::Issue { issue } | TaskSnapshotObserved::MovedIssue { issue, .. } => {
                let context = match &observation.outcome {
                    TaskSnapshotObserved::MovedIssue { source, context, .. } => {
                        if source != &attempt.association.issue || !source.same_resource(&previous.issue)
                            || context.account != ticket.context.account || context.repository.origin != ticket.context.repository.origin
                            || context.authorization_generation != ticket.context.authorization_generation { return Err(invalid("Invalid native move source or acting account.")); }
                        context
                    },
                    _ => &ticket.context,
                };
                if context != &ticket.context { current_context(&tx,context,false)?; }
                let snapshot = make_snapshot(&ticket.attempt_id,next(status.sequence)?,issue,context,observation.checked_ms)?;
                // Same native identity can move between repositories, never between actors/origins.
                let same_native = match (&previous.issue.resource,&issue.handle.resource) {
                    (ForgeResourceId::Github {id:a,node_id:an,..},ForgeResourceId::Github {id:b,node_id:bn,..}) => a == b && (an.is_none() || bn.is_none() || an == bn),
                    (ForgeResourceId::Gitlab {id:a,..},ForgeResourceId::Gitlab {id:b,..}) => a == b,
                    _ => false,
                };
                let moved = matches!(&observation.outcome, TaskSnapshotObserved::MovedIssue { .. });
                if !same_native && !matches!((&previous.issue.resource,&issue.handle.resource), (ForgeResourceId::Gitlab {..},ForgeResourceId::Gitlab {..})) { return Err(invalid("A move cannot replace GitHub native node identity.")); }
                if (!same_native && !moved) || previous.issue.origin != issue.handle.origin || previous.issue.account != issue.handle.account { return Err(invalid("An observation cannot rebind native task identity.")); }
                if same_native && snapshot.revision.updated_ms < previous.revision.updated_ms { return Err(conflict()); }
                if same_native {
                    crate::task_saga::reconcile_issue_in(&tx,&ticket.attempt_id,attempt.revision,&issue.handle,context,observation.checked_ms)?;
                } else {
                    //177 persists the target alias under the original canonical task key.
                    crate::task_saga::reconcile_moved_issue_in(&tx,&ticket.attempt_id,attempt.revision,&attempt.association.issue,&issue.handle,context,observation.checked_ms)?;
                }
                status.context = context.clone();
                fields = task_snapshot_diff(&previous.content,&snapshot.content);
                if !fields.is_empty() || previous.revision != snapshot.revision { lifecycle.push(TaskSnapshotLifecycle::Changed); }
                if previous.content.state != "closed" && snapshot.content.state == "closed" { lifecycle.push(TaskSnapshotLifecycle::Closed); }
                if previous.content.state == "closed" && snapshot.content.state != "closed" { lifecycle.push(TaskSnapshotLifecycle::Reopened); }
                if previous.issue.repository != snapshot.issue.repository || !same_native { lifecycle.push(TaskSnapshotLifecycle::Transferred); }
                if status.availability != TaskSnapshotAvailability::Available { lifecycle.push(TaskSnapshotLifecycle::Restored); }
                status.availability = TaskSnapshotAvailability::Available;
                after_issue = snapshot.issue.clone(); revision = snapshot.revision.clone();
                if previous.revision != snapshot.revision || previous.issue != snapshot.issue || !lifecycle.is_empty() {
                    status.snapshot_sequence = snapshot.sequence; insert_snapshot(&tx,&snapshot)?;
                }
            },
            TaskSnapshotObserved::Unavailable => {
                if status.availability != TaskSnapshotAvailability::Unavailable { lifecycle.push(TaskSnapshotLifecycle::Unavailable); }
                status.availability = TaskSnapshotAvailability::Unavailable;
            },
            TaskSnapshotObserved::PermissionLost => {
                if status.availability != TaskSnapshotAvailability::PermissionLost { lifecycle.push(TaskSnapshotLifecycle::PermissionLost); }
                status.availability = TaskSnapshotAvailability::PermissionLost;
            },
        }
        status.checked_ms = observation.checked_ms;
        let change = if lifecycle.is_empty() && status.snapshot_sequence == previous.sequence { None } else {
            status.sequence = next(status.sequence)?;
            let change = TaskSnapshotChange { notice:TaskSnapshotNotice { attempt_id:ticket.attempt_id.clone(),thread_id:attempt.association.thread_id.clone(),sequence:status.sequence,snapshot_sequence:status.snapshot_sequence,revision,lifecycle },before_revision:previous.revision,fields,before_issue:previous.issue,after_issue,observed_ms:observation.checked_ms };
            tx.execute("INSERT INTO task_snapshot_changes(attempt_id,sequence,record_json) VALUES(?1,?2,?3)",params![ticket.attempt_id.as_str(),status.sequence,encode(&change)?])?;
            crate::task_watchers::snapshot_notice_in(&tx,&change.notice)?;
            Some(change)
        };
        save_status(&tx,&status)?;
        let result = TaskSnapshotCommit { status,change };
        tx.execute("INSERT INTO task_snapshot_receipts(attempt_id,request_sequence,outcome_hash) VALUES(?1,?2,?3)",params![ticket.attempt_id.as_str(),ticket.request_sequence,outcome_hash])?;
        let mut out = Collector::default();
        if attempt.thread_created {
            if let Some(change) = &result.change {
                publish_change(&tx,&mut out,change)?;
            }
        }
        self.commit(tx,out,observation.checked_ms)?;
        Ok(result)
    }
    /// Publish observations retained before real thread creation. Replays append
    /// neither another event nor another diff, including after a crash/restart.
    pub fn task_snapshot_publish_pending(&self, id:&TaskAttemptId) -> Result<()> {
        let mut conn=self.conn(); let tx=conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let attempt=crate::task_saga::load_in(&tx,id)?.ok_or_else(||invalid("Unknown task attempt."))?;
        if !attempt.thread_created { return Err(invalid("Snapshot publication requires the actual saga thread.")); }
        let mut out=Collector::default();
        loop {
            let changes={
                let mut query=tx.prepare_cached("SELECT record_json FROM task_snapshot_changes WHERE attempt_id=?1 AND event_seq IS NULL ORDER BY sequence LIMIT 32")?;
                query.query_map([id.as_str()],decode::<TaskSnapshotChange>)?.collect::<rusqlite::Result<Vec<_>>>()?
            };
            if changes.is_empty() { break; }
            for change in changes { publish_change(&tx,&mut out,&change)?; }
        }
        self.commit(tx,out,attempt.updated_ms)?;
        Ok(())
    }
    /// Durable ordered events.185/179/190 own their consumer offsets and never
    /// synthesize instructions from the human diff projection.
    pub fn task_snapshot_notices(&self, id:&TaskAttemptId, after:u64) -> Result<Vec<TaskSnapshotNotice>> {
        let conn=self.read()?; let mut query=conn.prepare_cached("SELECT record_json FROM task_snapshot_changes WHERE attempt_id=?1 AND sequence>?2 ORDER BY sequence LIMIT 32")?;
        let changes=query.query_map(params![id.as_str(),after],decode::<TaskSnapshotChange>)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(changes.into_iter().map(|change|change.notice).collect())
    }
}
