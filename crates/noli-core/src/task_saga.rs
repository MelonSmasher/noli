//! Canonical task reservation and phase CAS. Filesystem effects are reconciled separately.
use noli_ui_api::{ForgeResourceHandle, ForgeResourceId, ForgeResourceKind, TaskAttempt, TaskAttemptId, TaskSagaPhase};
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use crate::{Core, CoreError, Result};

/// Stable provider issue identity excludes account, repository path, URL and display number.
pub fn task_key(issue: &ForgeResourceHandle) -> Result<String> {
    if issue.kind != ForgeResourceKind::Issue { return Err(CoreError::InvalidInput("Start requires an issue.".into())); }
    let (provider, id) = match &issue.resource {
        ForgeResourceId::Github { id, .. } => ("github", id),
        ForgeResourceId::Gitlab { id, .. } => ("gitlab", id),
        _ => return Err(CoreError::InvalidInput("Start requires a native numeric issue identity.".into())),
    };
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) { return Err(CoreError::InvalidInput("Invalid native issue ID.".into())); }
    Ok(serde_json::to_string(&(&issue.origin, provider, id))?)
}
pub fn resolve_task_key_in(conn: &rusqlite::Connection, issue: &ForgeResourceHandle) -> Result<String> {
    let key = task_key(issue)?;
    Ok(conn.query_row("SELECT task_key FROM task_issue_aliases WHERE alias_key=?1", [&key], |row| row.get(0)).optional()?.unwrap_or(key))
}
fn phase(phase: TaskSagaPhase) -> &'static str {
    match phase {
        TaskSagaPhase::Reserved => "reserved", TaskSagaPhase::Branch => "branch",
        TaskSagaPhase::Worktree => "worktree", TaskSagaPhase::Thread => "thread",
        TaskSagaPhase::Seed => "seed", TaskSagaPhase::Watcher => "watcher",
        TaskSagaPhase::Active => "active", TaskSagaPhase::Compensating => "compensating",
        TaskSagaPhase::Compensated => "compensated",
    }
}
fn decode(row: &rusqlite::Row<'_>) -> rusqlite::Result<TaskAttempt> {
    let json: String = row.get(0)?;
    serde_json::from_str(&json).map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))
}
/// Unresolved attempts (not active or compensated) without the recovery marker `?1`.
/// Served by the partial `task_attempt_unsettled` index, so startup
/// reads only unresolved Starts, each awaiting Resume or Compensate, never the
/// attempt history; no cap, every such attempt is marked.
pub(crate) const UNMARKED_PENDING_ATTEMPTS: &str = "SELECT record_json FROM task_attempts WHERE phase NOT IN ('active','compensated') AND json_extract(record_json,'$.blocked_reason') IS NOT ?1 ORDER BY created_ms,attempt_id";
pub fn load_in(tx: &Transaction<'_>, id: &TaskAttemptId) -> Result<Option<TaskAttempt>> {
    Ok(tx.query_row("SELECT record_json FROM task_attempts WHERE attempt_id=?1", [id.as_str()], decode).optional()?)
}
/// Called only after verified stop or complete compensation, in the owner's transaction.
pub fn release_start_in(tx: &Transaction<'_>, id: &TaskAttemptId) -> Result<()> {
    tx.execute("UPDATE task_attempts SET start_slot=0 WHERE attempt_id=?1", [id.as_str()])?;
    Ok(())
}
/// Native snapshot observation only. A changed display number/repository may retain
/// a globally stable issue ID. Different native IDs require provider move evidence
/// and are deliberately not accepted by this same-ID operation.
pub fn reconcile_issue_in(tx: &Transaction<'_>, id: &TaskAttemptId, expected_revision: u64, issue: &ForgeResourceHandle, context: &noli_ui_api::ForgeCacheContext, now_ms: i64) -> Result<TaskAttempt> {
    issue.validate_for(context).map_err(|e| CoreError::InvalidInput(e.into()))?;
    let mut attempt = load_in(tx, id)?.ok_or_else(|| CoreError::InvalidInput("Unknown task attempt.".into()))?;
    if attempt.revision != expected_revision || task_key(&attempt.association.issue)? != task_key(issue)?
        || attempt.association.issue.account != issue.account || attempt.phase == TaskSagaPhase::Compensated {
        return Err(CoreError::conflict("task_transfer_changed", "The native issue or attempt changed during transfer reconciliation."));
    }
    if attempt.association.issue == *issue { return Ok(attempt); }
    attempt.association.issue = issue.clone();
    // Initial fetch provenance remains immutable.178 owns current observation context.
    attempt.revision = attempt.revision.checked_add(1).filter(|r| *r <= i64::MAX as u64)
        .ok_or_else(|| CoreError::Corrupt("Task revision overflow.".into()))?;
    attempt.updated_ms = now_ms;
    tx.execute("UPDATE task_attempts SET revision=?2,record_json=?3,updated_ms=?4 WHERE attempt_id=?1 AND revision=?5", params![id.as_str(), attempt.revision, serde_json::to_string(&attempt)?, now_ms, expected_revision])?;
    Ok(attempt)
}
/// The caller must supply provider-verified move evidence, never a user-selected target.
/// Both aliases retain the original task key; existing attempts are never merged.
pub fn reconcile_moved_issue_in(tx: &Transaction<'_>, id: &TaskAttemptId, expected_revision: u64, source: &ForgeResourceHandle, target: &ForgeResourceHandle, context: &noli_ui_api::ForgeCacheContext, now_ms: i64) -> Result<TaskAttempt> {
    target.validate_for(context).map_err(|e| CoreError::InvalidInput(e.into()))?;
    let mut attempt = load_in(tx, id)?.ok_or_else(|| CoreError::InvalidInput("Unknown task attempt.".into()))?;
    if attempt.revision != expected_revision || !attempt.association.issue.same_resource(source)
        || source.origin != target.origin || source.account != target.account || source.kind != target.kind
        || attempt.phase == TaskSagaPhase::Compensated {
        return Err(CoreError::conflict("task_transfer_changed", "The source issue changed during move reconciliation."));
    }
    let canonical: String = tx.query_row("SELECT task_key FROM task_attempts WHERE attempt_id=?1", [id.as_str()], |row| row.get(0))?;
    let target_key = task_key(target)?;
    let prior: Option<String> = tx.query_row("SELECT task_key FROM task_issue_aliases WHERE alias_key=?1", [&target_key], |row| row.get(0)).optional()?;
    if prior.as_ref().is_some_and(|key| key != &canonical) {
        return Err(CoreError::conflict("task_transfer_conflict", "The moved issue already belongs to another task. No attempts were merged."));
    }
    tx.execute("INSERT OR IGNORE INTO task_issue_aliases(alias_key,task_key) VALUES(?1,?2)", params![target_key, canonical])?;
    attempt.association.issue = target.clone();
    attempt.revision = attempt.revision.checked_add(1).filter(|r| *r <= i64::MAX as u64).ok_or_else(|| CoreError::Corrupt("Task revision overflow.".into()))?;
    attempt.updated_ms = now_ms;
    tx.execute("UPDATE task_attempts SET revision=?2,record_json=?3,updated_ms=?4 WHERE attempt_id=?1 AND revision=?5", params![id.as_str(), attempt.revision, serde_json::to_string(&attempt)?, now_ms, expected_revision])?;
    Ok(attempt)
}
fn transition(from: TaskSagaPhase, to: TaskSagaPhase) -> bool {
    use TaskSagaPhase::*;
    from == to || matches!((from, to), (Reserved, Branch) | (Branch, Worktree) | (Worktree, Thread) | (Thread, Seed) | (Seed, Watcher) | (Watcher, Active) | (Compensating, Compensated))
        || (to == Compensating && from != Compensated)
}
impl Core {
    pub fn task_attempt_for_thread(&self, thread_id: &str) -> Result<Option<TaskAttempt>> {
        Ok(self.read()?.query_row("SELECT record_json FROM task_attempts WHERE thread_id=?1", [thread_id], decode).optional()?)
    }
    pub fn task_attempt(&self, id: &TaskAttemptId) -> Result<Option<TaskAttempt>> {
        Ok(self.read()?.query_row("SELECT record_json FROM task_attempts WHERE attempt_id=?1", [id.as_str()], decode).optional()?)
    }
    pub fn task_attempts_for_issue(&self, issue: &ForgeResourceHandle) -> Result<Vec<TaskAttempt>> {
        let conn = self.read()?;
        let mut statement = conn.prepare_cached("SELECT record_json FROM task_attempts WHERE task_key=?1 ORDER BY created_ms DESC,attempt_id DESC LIMIT 100")?;
        Ok(statement.query_map([resolve_task_key_in(&conn, issue)?], decode)?.collect::<rusqlite::Result<_>>()?)
    }
    /// Startup recovery: marks every unresolved attempt with `reason` in one transaction.
    /// Attempts already carrying it are neither rewritten nor given a new revision.
    /// Returns the number marked.
    pub fn task_attempts_mark_interrupted(&self, reason: &str, now_ms: i64) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let attempts = tx.prepare_cached(UNMARKED_PENDING_ATTEMPTS)?.query_map([reason], decode)?.collect::<rusqlite::Result<Vec<_>>>()?;
        let marked = attempts.len();
        for mut attempt in attempts {
            let expected = attempt.revision;
            attempt.blocked_reason = Some(reason.into());
            attempt.updated_ms = now_ms;
            attempt.revision = expected.checked_add(1).filter(|r| *r <= i64::MAX as u64).ok_or_else(|| CoreError::Corrupt("Task revision overflow.".into()))?;
            tx.prepare_cached("UPDATE task_attempts SET revision=?2,record_json=?3,updated_ms=?4 WHERE attempt_id=?1 AND revision=?5")?
                .execute(params![attempt.association.attempt_id.as_str(), attempt.revision, serde_json::to_string(&attempt)?, now_ms, expected])?;
        }
        tx.commit()?;
        Ok(marked)
    }
    /// The admission hook runs after insertion in this same IMMEDIATE transaction.
    /// It may reject a writer conflict or a stopped dispatcher epoch with no side effects.
    pub fn task_attempt_reserve<F>(&self, candidate: &TaskAttempt, admit: F) -> Result<TaskAttempt>
    where F: FnOnce(&Transaction<'_>, &TaskAttempt) -> Result<()> {
        self.task_attempt_reserve_inner(candidate, None, admit)
    }

    /// Concurrent retries check the original request before the ordinary Start slot.
    pub fn task_attempt_reserve_continue<F>(&self, candidate: &TaskAttempt, request: &noli_ui_api::TaskContinueRequest, admit: F) -> Result<TaskAttempt>
    where F: FnOnce(&Transaction<'_>, &TaskAttempt) -> Result<()> {
        self.task_attempt_reserve_inner(candidate, Some(request), admit)
    }

    fn task_attempt_reserve_inner<F>(&self, candidate: &TaskAttempt, continuation: Option<&noli_ui_api::TaskContinueRequest>, admit: F) -> Result<TaskAttempt>
    where F: FnOnce(&Transaction<'_>, &TaskAttempt) -> Result<()> {
        let association = &candidate.association;
        association.issue.validate_for(&association.provenance.context).map_err(|e| CoreError::InvalidInput(e.into()))?;
        if association.provenance.issue != association.issue {
            return Err(CoreError::InvalidInput("Initial issue identity differs from captured provenance.".into()));
        }
        if candidate.phase != TaskSagaPhase::Reserved || candidate.revision != 0
            || uuid::Uuid::parse_str(association.attempt_id.as_str()).is_err()
            || association.thread_id.is_empty() || association.machine_id.is_empty()
            || association.workspace.is_some() || association.project_id.is_empty()
            || !(candidate.base.starts_with("refs/heads/") || candidate.base.starts_with("refs/remotes/"))
            || !matches!(candidate.base_oid.len(), 40 | 64) || !candidate.base_oid.bytes().all(|b| b.is_ascii_hexdigit())
            || candidate.branch_created || candidate.worktree_created || candidate.thread_created || candidate.seed_created || candidate.watcher_id.is_some() {
            return Err(CoreError::InvalidInput("Invalid initial task reservation.".into()));
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(request) = continuation
            && let Some(prior) = crate::task_admission::continue_attempt_in(&tx, request)? {
            tx.commit()?;
            return Ok(prior);
        }
        let key = resolve_task_key_in(&tx, &association.issue)?;
        tx.execute("INSERT OR IGNORE INTO task_issue_aliases(alias_key,task_key) VALUES(?1,?2)", params![task_key(&association.issue)?, key])?;
        let role = serde_json::to_string(&candidate.role)?;
        let prior = tx.query_row("SELECT record_json FROM task_attempts WHERE task_key=?1 AND project_id=?2 AND role=?3 AND start_slot=1", params![key, association.project_id, role], decode).optional()?;
        if let Some(prior) = prior {
            if continuation.is_some() { return Err(CoreError::conflict("task_writer_exists", "An existing attempt owns this Start slot; it is not this continuation.")); }
            tx.commit()?;
            return Ok(prior);
        }
        tx.execute("INSERT INTO task_attempts(attempt_id,task_key,project_id,thread_id,phase,revision,record_json,created_ms,updated_ms,role) VALUES(?1,?2,?3,?4,'reserved',0,?5,?6,?6,?7)", params![association.attempt_id.as_str(), key, association.project_id, association.thread_id, serde_json::to_string(candidate)?, candidate.created_ms, role])?;
        admit(&tx, candidate)?;
        tx.commit()?;
        Ok(candidate.clone())
    }
    pub fn task_attempt_advance<F>(&self, expected: u64, next: &TaskAttempt, commit: F) -> Result<TaskAttempt>
    where F: FnOnce(&Transaction<'_>, &TaskAttempt) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior = load_in(&tx, &next.association.attempt_id)?.ok_or_else(|| CoreError::InvalidInput("Unknown task attempt.".into()))?;
        if prior.revision != expected { return Err(CoreError::conflict("task_revision", "The task attempt changed. Reload it before continuing.")); }
        if prior.association != next.association && (prior.association.attempt_id != next.association.attempt_id
            || prior.association.issue != next.association.issue || prior.association.provenance != next.association.provenance
            || prior.association.machine_id != next.association.machine_id || prior.association.project_id != next.association.project_id
            || prior.association.thread_id != next.association.thread_id || prior.association.workspace.is_some()) {
            return Err(CoreError::InvalidInput("Task identity cannot be rebound by a saga transition.".into()));
        }
        if !transition(prior.phase, next.phase) || prior.role != next.role || prior.base != next.base || prior.base_oid != next.base_oid || prior.created_ms != next.created_ms || prior.settings != next.settings {
            return Err(CoreError::InvalidInput("Invalid task saga transition.".into()));
        }
        let resource_identity_changed = prior.branch != next.branch || prior.workspace_path != next.workspace_path;
        let ownership_regressed = (prior.branch_created && !next.branch_created) || (prior.worktree_created && !next.worktree_created)
            || (prior.thread_created && !next.thread_created) || (prior.seed_created && !next.seed_created)
            || (prior.watcher_id.is_some() && prior.watcher_id != next.watcher_id);
        let rank = match next.phase {
            TaskSagaPhase::Reserved => 0, TaskSagaPhase::Branch => 1, TaskSagaPhase::Worktree => 2,
            TaskSagaPhase::Thread => 3, TaskSagaPhase::Seed => 4, TaskSagaPhase::Watcher => 5,
            TaskSagaPhase::Active => 6, TaskSagaPhase::Compensating | TaskSagaPhase::Compensated => 0,
        };
        if ownership_regressed || (resource_identity_changed && (prior.phase != TaskSagaPhase::Reserved || prior.branch_created))
            || (rank >= 1 && !next.branch_created) || (rank >= 2 && !next.worktree_created)
            || (rank >= 3 && (!next.thread_created || next.association.workspace.is_none()))
            || (rank >= 4 && !next.seed_created) || (rank >= 5 && next.watcher_id.as_ref().is_none_or(String::is_empty))
            || next.association.workspace.as_ref().is_some_and(|workspace| workspace.path != next.workspace_path
                || workspace.branch.as_deref() != Some(next.branch.as_str()) || workspace.base.as_deref() != Some(next.base.as_str())
                || workspace.kind != noli_ui_api::WorkspaceKind::Worktree) {
            return Err(CoreError::InvalidInput("Saga phase lacks its durable resource ownership evidence.".into()));
        }
        let mut record = next.clone();
        record.revision = expected.checked_add(1).filter(|r| *r <= i64::MAX as u64).ok_or_else(|| CoreError::Corrupt("Task revision overflow.".into()))?;
        tx.execute("UPDATE task_attempts SET phase=?2,revision=?3,record_json=?4,updated_ms=?5 WHERE attempt_id=?1 AND revision=?6", params![record.association.attempt_id.as_str(), phase(record.phase), record.revision, serde_json::to_string(&record)?, record.updated_ms, expected])?;
        commit(&tx, &record)?;
        tx.commit()?;
        Ok(record)
    }
}
