//! Durable automatic-admission intent. Saga177 remains the only work owner.
use crate::{Core, CoreError};
use noli_ui_api::{ForgeCacheContext, ForgeIssue, ForgeResourceHandle, ForgeResourceId,
    ForgeResourceKind, TaskAttemptId, TaskDispatchAssignment, TaskDispatchItem,
    TaskDispatchState, TaskDispatcherPolicy, TaskDispatcherSnapshot};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

type Result<T, E = CoreError> = std::result::Result<T, E>;
const DAY_MS: i64 = 86_400_000;

/// Construct only from a fully revalidated scoped issue read and all dependency pages.
/// Unknown, denied, truncated or stale dependency reads are None, never an empty list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchObservation {
    pub context: ForgeCacheContext,
    pub issue: ForgeResourceHandle,
    pub source_revision: String,
    pub state: String,
    pub labels: Vec<String>,
    pub milestone_id: Option<String>,
    pub assignee_ids: Vec<String>,
    pub dependencies_closed: Option<bool>,
    pub created_ms: i64,
    pub checked_ms: i64,
}
impl DispatchObservation {
    pub fn from_issue(context: ForgeCacheContext, issue: &ForgeIssue,
        dependencies: Option<&[ForgeIssue]>, checked_ms: i64) -> Result<Self> {
        issue.handle.validate_for(&context).map_err(invalid)?;
        if issue.handle.kind != ForgeResourceKind::Issue || checked_ms < 0 {
            return Err(invalid("Dispatcher requires an authoritative issue observation."));
        }
        let dependencies_closed = dependencies.map(|items| items.iter().all(|dependency| {
            dependency.handle.kind == ForgeResourceKind::Issue
                && dependency.handle.origin == issue.handle.origin
                && dependency.handle.account == issue.handle.account
                && dependency.state == "closed"
        }));
        let (_, revision) = crate::task_snapshots::task_snapshot_content(issue)?;
        Ok(Self { context, issue: issue.handle.clone(), state: issue.state.clone(),
            labels: issue.labels.clone(), milestone_id: issue.milestone.as_ref().map(|m| m.id.clone()),
            assignee_ids: issue.assignees.iter().map(|user| user.id.clone()).collect(),
            dependencies_closed, created_ms: issue.created_ms, checked_ms, source_revision: revision.key() })
    }
    pub fn eligibility(&self, policy: &TaskDispatcherPolicy) -> TaskDispatchState {
        if !matches!(self.state.as_str(), "open" | "opened")
            || !policy.required_labels.iter().all(|label| self.labels.contains(label))
            || policy.excluded_labels.iter().any(|label| self.labels.contains(label))
            || policy.milestone_id.as_ref().is_some_and(|id| self.milestone_id.as_ref() != Some(id))
            || match &policy.assignment {
                TaskDispatchAssignment::Any => false,
                TaskDispatchAssignment::Unassigned => !self.assignee_ids.is_empty(),
                TaskDispatchAssignment::User { id } => !self.assignee_ids.contains(id),
            } { return TaskDispatchState::Ineligible; }
        if self.dependencies_closed != Some(true) { TaskDispatchState::WaitingForDependency }
        else { TaskDispatchState::Eligible }
    }
}

/// This is a budget hold, not ownership of a thread, worktree or issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchPermit {
    pub id: String,
    pub project_id: String,
    pub issue: ForgeResourceHandle,
    pub epoch: u64,
    pub item_revision: u64,
    pub model: String,
    pub usd_micros: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchRunBudget {
    pub attempt_id: TaskAttemptId,
    pub project_id: String,
    pub model: String,
    pub usd_micros: u64,
    pub created_ms: i64,
}

/// Internal policy and Stop fences, without the renderer's retained item history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchControl {
    pub policy: TaskDispatcherPolicy,
    pub epoch: u64,
    pub stopped: bool,
}

/// Policy discovery needs the current locator's preference key, not a renderer
/// Project or native repository observation. This is not admission authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchPolicyProject {
    pub project_id: String,
    pub repository_key: String,
}

fn invalid(message: impl Into<String>) -> CoreError { CoreError::InvalidInput(message.into()) }
fn conflict() -> CoreError { CoreError::conflict("task_dispatcher_changed", "Dispatcher state changed; refresh before continuing.") }
fn issue_key(issue: &ForgeResourceHandle) -> Result<String> {
    if issue.kind != ForgeResourceKind::Issue { return Err(invalid("Only upstream issues may be dispatched.")); }
    let (provider, id) = match &issue.resource {
        ForgeResourceId::Github { id, .. } => ("github", id),
        ForgeResourceId::Gitlab { id, .. } => ("gitlab", id),
        _ => return Err(invalid("Dispatcher needs a provider-native issue ID.")),
    };
    Ok(serde_json::to_string(&(&issue.origin, &issue.account, &issue.repository, provider, id))?)
}
fn state_name(state: TaskDispatchState) -> &'static str {
    use TaskDispatchState::*;
    match state {
        Ineligible => "ineligible", Eligible => "eligible", WaitingForDependency => "waiting_for_dependency",
        WaitingForCapacity => "waiting_for_capacity", WaitingForBudget => "waiting_for_budget",
        Admitting => "admitting", Running => "running", WaitingForReview => "waiting_for_review",
        WaitingForCi => "waiting_for_ci", WaitingForInput => "waiting_for_input", ReadyToMerge => "ready_to_merge",
        RetryableError => "retryable_error", ReconciliationRequired => "reconciliation_required",
        Stopped => "stopped", Completed => "completed",
    }
}
fn read_control(conn: &Connection, project: &str) -> Result<Option<DispatchControl>> {
    let row: Option<(String, u64, bool)> = conn.prepare_cached(
        "SELECT policy_json,epoch,stopped FROM task_dispatcher_projects WHERE project_id=?1")?
        .query_row([project], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).optional()?;
    row.map(|(json, epoch, stopped)| Ok(DispatchControl {
        policy: serde_json::from_str(&json)?, epoch, stopped,
    })).transpose()
}
fn control(conn: &Connection, project: &str) -> Result<(TaskDispatcherPolicy, u64, bool)> {
    let value = read_control(conn, project)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    Ok((value.policy, value.epoch, value.stopped))
}
fn set_state(conn: &Connection, project: &str, key: &str, state: TaskDispatchState, now: i64) -> Result<()> {
    conn.execute("UPDATE task_dispatcher_items SET state=?3,revision=revision+1,updated_ms=?4 WHERE project_id=?1 AND issue_key=?2 AND state<>?3",
        params![project, key, state_name(state), now])?;
    Ok(())
}

/// Worktree thread paths whose presence is checked on disk. Served by
/// `threads_project_worktrees`.
pub(crate) const WORKSPACE_THREAD_PATHS: &str =
    "SELECT DISTINCT workspace_path FROM threads WHERE project_id=?1 AND workspace_kind='worktree'";
/// Include manual work and interrupted canonical reservations, not just dispatcher holds.
/// Served by `threads_project_worktrees` and `task_attempt_project_phase`.
pub(crate) const WORKSPACE_OCCUPANCY: &str = "SELECT DISTINCT workspace_path,0 FROM threads WHERE project_id=?1 AND workspace_kind='worktree' UNION SELECT json_extract(record_json,'$.workspace_path'),1 FROM task_attempts a WHERE project_id=?1 AND phase<>'compensated' AND NOT EXISTS(SELECT 1 FROM threads t WHERE t.id=a.thread_id)";

/// Worktree presence observed on disk with no Core lock or transaction held.
/// Only a path observed absent counts as free; present and unobserved paths are
/// occupied. An absent observation can go stale when the worktree is recreated,
/// so the caller fences it (see `has_absent` and `trust_present_only`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspacePresence(std::collections::HashMap<String, bool>);
impl WorkspacePresence {
    /// Filesystem checks: call without the Core connection or a transaction.
    pub fn observe(paths: impl IntoIterator<Item = String>) -> Result<Self> {
        paths.into_iter().map(|path| {
            let present = match std::fs::symlink_metadata(&path) {
                Ok(_) => true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(_) => return Err(invalid("Workspace occupancy could not be read.")),
            };
            Ok((path, present))
        }).collect::<Result<_>>().map(Self)
    }

    /// Whether any path was observed absent, the only observation that can admit more.
    pub fn has_absent(&self) -> bool { self.0.values().any(|present| !present) }

    /// Drops absent observations, so every path counts as occupied.
    pub fn trust_present_only(&mut self) { self.0.retain(|_, present| *present); }
}

/// Counts occupied workspaces using presence observed before the caller took the lock,
/// so no filesystem access happens under the lock or inside a reservation transaction.
/// Only paths observed absent are free. A worktree thread that appeared after that
/// observation counts as occupied: an unchecked path never lets admission exceed the limit.
pub fn workspace_count(conn: &Connection, project: &str, presence: &WorkspacePresence) -> Result<u32> {
    let mut statement = conn.prepare_cached(WORKSPACE_OCCUPANCY)?;
    let mut rows = statement.query([project])?;
    let mut count = 0u32;
    while let Some(row) = rows.next()? {
        let path: String = row.get(0)?;
        let reserved: bool = row.get(1)?;
        if reserved || presence.0.get(&path) != Some(&false) { count = count.saturating_add(1); }
    }
    Ok(count)
}

/// Admission order, served by `task_dispatcher_items_order`
/// without sorting issue payloads.
pub(crate) const SNAPSHOT_ITEMS: &str = "SELECT issue_json,state,attempt_id,revision,updated_ms,detail FROM task_dispatcher_items WHERE project_id=?1 ORDER BY created_ms,issue_key LIMIT 257";
pub(crate) const PENDING_ITEMS: &str = "SELECT issue_json,attempt_id FROM task_dispatcher_items i WHERE project_id=?1 AND (state NOT IN ('ineligible','completed','stopped') OR EXISTS(SELECT 1 FROM task_dispatcher_reservations r WHERE r.attempt_id=i.attempt_id AND r.usage_complete=0)) ORDER BY created_ms,issue_key";

/// Current reservations only (PERFORMANCE.md section 5): budgets never read a
/// project's settled history. Served by partial indexes.
/// `INDEXED BY` because, without statistics, the planner prefers the
/// unique `attempt_id` index for `attempt_id IS NULL`, which covers every
/// unbound reservation of every project.
pub(crate) const ACTIVE_RESERVATIONS: &str = "SELECT count(*) FROM task_dispatcher_reservations WHERE project_id=?1 AND active=1";
pub(crate) const HELD_RESERVATIONS: &str = "SELECT count(*) FROM task_dispatcher_reservations INDEXED BY task_dispatcher_reservations_held WHERE project_id=?1 AND workspace_held=1 AND attempt_id IS NULL";
/// Today's reservations plus earlier ones still active or unsettled (the second
/// branch excludes today's, so no row is counted twice).
pub(crate) const BUDGET_RESERVATIONS: &str = "SELECT model,reserved_usd_micros,actual_usd_micros,usage_complete,day_start_ms,active,attempt_id FROM task_dispatcher_reservations WHERE project_id=?1 AND day_start_ms=?2 UNION ALL SELECT model,reserved_usd_micros,actual_usd_micros,usage_complete,day_start_ms,active,attempt_id FROM task_dispatcher_reservations WHERE project_id=?1 AND (active=1 OR usage_complete=0) AND day_start_ms<>?2";
/// Retention: holds that never bound an attempt and were released
/// at zero cost, older than the window. Budgets read only today's and open rows.
pub(crate) const RELEASED_RESERVATIONS_RETENTION: &str = "DELETE FROM task_dispatcher_reservations INDEXED BY task_dispatcher_reservations_released WHERE project_id=?1 AND attempt_id IS NULL AND active=0 AND usage_complete=1 AND day_start_ms<?2";
/// Retention: closed issues that never bound an attempt and have
/// not been observed within the window. A reopened issue is listed and observed again.
pub(crate) const CLOSED_ITEMS_RETENTION: &str = "DELETE FROM task_dispatcher_items WHERE project_id=?1 AND attempt_id IS NULL AND state='ineligible' AND observed_ms<?2 AND json_extract(observation_json,'$.state') NOT IN ('open','opened') AND NOT EXISTS(SELECT 1 FROM task_dispatcher_reservations r WHERE r.project_id=task_dispatcher_items.project_id AND r.issue_key=task_dispatcher_items.issue_key)";
const RETENTION_MS: i64 = 7 * DAY_MS;

/// Called inside the canonical saga reservation transaction.
/// Stop and the canonical reservation therefore have a single SQLite serialization order.
pub fn bind_permit(tx: &Transaction<'_>, permit: &DispatchPermit, attempt: &noli_ui_api::TaskAttempt) -> Result<()> {
    let (policy, epoch, stopped) = control(tx, &permit.project_id)?;
    let key = issue_key(&permit.issue)?;
    let valid: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM task_dispatcher_reservations r JOIN task_dispatcher_items i ON i.project_id=r.project_id AND i.issue_key=r.issue_key WHERE r.id=?1 AND r.project_id=?2 AND r.issue_key=?3 AND r.epoch=?4 AND r.item_revision=?5 AND r.active=1 AND r.attempt_id IS NULL AND i.revision=r.item_revision AND i.state='admitting')",
        params![permit.id, permit.project_id, key, permit.epoch, permit.item_revision], |row| row.get(0))?;
    if stopped || !policy.enabled || epoch != permit.epoch || !valid
        || policy.model.as_ref() != Some(&permit.model) || policy.attempt_usd_micros != permit.usd_micros
        || attempt.association.project_id != permit.project_id
        || !attempt.association.issue.same_resource(&permit.issue) { return Err(conflict()); }
    let observation: String = tx.query_row("SELECT observation_json FROM task_dispatcher_items WHERE project_id=?1 AND issue_key=?2", params![permit.project_id, key], |row| row.get(0))?;
    let observation: DispatchObservation = serde_json::from_str(&observation)?;
    if observation.source_revision != attempt.association.provenance.snapshot_revision
        || observation.context != attempt.association.provenance.context
        || observation.eligibility(&policy) != TaskDispatchState::Eligible { return Err(conflict()); }
    tx.execute("UPDATE task_dispatcher_reservations SET attempt_id=?2 WHERE id=?1", params![permit.id, attempt.association.attempt_id.as_str()])?;
    tx.execute("UPDATE task_dispatcher_items SET attempt_id=?3,revision=revision+1 WHERE project_id=?1 AND issue_key=?2", params![permit.project_id, key, attempt.association.attempt_id.as_str()])?;
    Ok(())
}

impl Core {
    /// Match fill_project's current repository presence: historical-only and retired
    /// providers are excluded; unresolved native IDs and custom hosts remain eligible
    /// for policy comparison. Native enrichment never changes the locator key.
    /// Actual reconciliation still loads and reauthorizes the affected project.
    pub fn task_dispatcher_policy_projects(&self) -> Result<Vec<DispatchPolicyProject>> {
        let conn = self.read()?;
        let mut statement = conn.prepare_cached("SELECT p.id,json_extract(f.repository,'$.forge'),json_extract(f.repository,'$.key') FROM projects p JOIN project_forge f ON f.project_id=p.id WHERE f.repository IS NOT NULL ORDER BY p.name,p.id")?;
        let mut rows = statement.query([])?;
        let mut projects = Vec::new();
        while let Some(row) = rows.next()? {
            match row.get_ref(1)? {
                rusqlite::types::ValueRef::Null => {}
                rusqlite::types::ValueRef::Text(b"github" | b"gitlab") => {}
                _ => return Err(invalid("Invalid current repository provider.")),
            }
            projects.push(DispatchPolicyProject { project_id: row.get(0)?, repository_key: row.get(2)? });
        }
        Ok(projects)
    }

    fn commit_dispatcher(&self, tx: Transaction<'_>, project: Option<&str>, attempt: Option<&TaskAttemptId>, now: i64) -> Result<()> {
        let mut changes = crate::projection::Collector::default();
        if let Some(project) = project {
            if tx.query_row("SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1)", [project], |row| row.get::<_, bool>(0))? {
                changes.touch_project(&crate::ProjectId::new(project));
            }
        }
        if let Some(attempt) = attempt {
            let owner: Option<(String, String)> = tx.query_row("SELECT a.thread_id,a.project_id FROM task_attempts a JOIN threads t ON t.id=a.thread_id WHERE a.attempt_id=?1 AND t.deleted_ms IS NULL", [attempt.as_str()], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
            if let Some((thread, project)) = owner {
                changes.touch_thread(&crate::ThreadId::new(thread));
                changes.touch_project(&crate::ProjectId::new(project));
            }
        }
        self.commit(tx, changes, now)?;
        Ok(())
    }

    /// Snapshots worktree paths in one read, then checks them on disk after it ends.
    pub fn task_dispatcher_workspace_presence(&self, project: &str) -> Result<WorkspacePresence> {
        let paths = self.read()?.prepare_cached(WORKSPACE_THREAD_PATHS)?
            .query_map([project], |row| row.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        WorkspacePresence::observe(paths)
    }

    pub fn task_dispatcher_workspace_count(&self, project: &str, presence: &WorkspacePresence) -> Result<u32> {
        workspace_count(&*self.read()?, project, presence)
    }

    /// An unconfigured project has the same disabled policy and fences as its snapshot.
    /// Admission transactions still require a configured row through `control`.
    pub fn task_dispatcher_control(&self, project: &str) -> Result<DispatchControl> {
        Ok(read_control(&*self.read()?, project)?.unwrap_or_else(|| DispatchControl {
            policy: TaskDispatcherPolicy::default(), epoch: 0, stopped: false,
        }))
    }

    pub fn task_dispatcher_waiting_for_budget(&self, project: &str) -> Result<bool> {
        Ok(self.read()?.prepare_cached("SELECT EXISTS(SELECT 1 FROM task_dispatcher_items WHERE project_id=?1 AND state='waiting_for_budget')")?
            .query_row([project], |row| row.get(0))?)
    }

    /// A read-only capacity hint. Admission still requires fresh ordered observations
    /// and reserve_next/bind_permit's transactional capacity and Stop checks.
    pub fn task_dispatcher_can_admit(&self, project:&str)->Result<bool> {
        let (policy,_,stopped)=control(&*self.read()?,project)?;
        if stopped || !policy.enabled {return Ok(false);}
        let presence=self.task_dispatcher_workspace_presence(project)?;
        let conn=self.read()?;
        let active:u32=conn.prepare_cached(ACTIVE_RESERVATIONS)?.query_row([project],|r|r.get(0))?;
        let held:u32=conn.prepare_cached(HELD_RESERVATIONS)?.query_row([project],|r|r.get(0))?;
        Ok(active<policy.max_concurrent && workspace_count(&conn,project,&presence)?.saturating_add(held)<policy.max_workspaces)
    }

    pub fn task_dispatcher_native_state(&self, thread: &crate::ThreadId) -> Result<Option<TaskDispatchState>> {
        use TaskDispatchState::*;
        Ok(self.read()?.query_row("SELECT EXISTS(SELECT 1 FROM input_requests WHERE thread_id=?1 AND state='live'),EXISTS(SELECT 1 FROM operations WHERE thread_id=?1 AND state='outcome_unknown'),(SELECT state FROM turns WHERE thread_id=?1 AND delivery='prompt' ORDER BY created_ms DESC,rowid DESC LIMIT 1)", [thread.as_str()], |row| {
            if row.get::<_, bool>(0)? { return Ok(Some(WaitingForInput)); }
            if row.get::<_, bool>(1)? { return Ok(Some(ReconciliationRequired)); }
            Ok(match row.get_ref(2)? {
                rusqlite::types::ValueRef::Null => Some(Admitting),
                value => match value.as_str().map_err(|error| rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(error)))? {
                    "pending" => Some(Admitting), "sent" => Some(Running), "completed" => None,
                    "interrupted" => Some(WaitingForInput), _ => Some(ReconciliationRequired),
                },
            })
        })?)
    }

    /// Internal work is not truncated by the bounded renderer snapshot.
    pub fn task_dispatcher_pending(&self, project: &str) -> Result<Vec<(ForgeResourceHandle, Option<TaskAttemptId>)>> {
        let conn = self.read()?;
        let mut statement = conn.prepare_cached(PENDING_ITEMS)?;
        let mut rows = statement.query([project])?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            items.push((serde_json::from_str(&row.get::<_, String>(0)?)?, row.get::<_, Option<String>>(1)?.map(TaskAttemptId)));
        }
        Ok(items)
    }

    /// Accounting metadata grants no execution authority and remains readable after Stop.
    pub fn task_dispatcher_accounting_budget(&self, attempt: &TaskAttemptId) -> Result<Option<DispatchRunBudget>> {
        Ok(self.read()?.query_row("SELECT project_id,model,reserved_usd_micros,created_ms FROM task_dispatcher_reservations WHERE attempt_id=?1", [attempt.as_str()], |row| {
            Ok(DispatchRunBudget { attempt_id: attempt.clone(), project_id: row.get(0)?, model: row.get(1)?, usd_micros: row.get(2)?, created_ms: row.get(3)? })
        }).optional()?)
    }

    pub fn task_dispatcher_error(&self, project: &str, error: Option<&str>) -> Result<()> {
        if error.is_some_and(|text| text.len() > 512) { return Err(invalid("Dispatcher status is too long.")); }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("UPDATE task_dispatcher_projects SET error=?2,retry_count=CASE WHEN ?2 IS NULL THEN 0 ELSE retry_count END WHERE project_id=?1", params![project, error])?;
        self.commit_dispatcher(tx, Some(project), None, crate::store::now_ms())
    }

    pub fn task_dispatcher_retry_due(&self, project: &str, minimum_delay_ms: u64, now: i64) -> Result<i64> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("UPDATE task_dispatcher_projects SET retry_count=min(retry_count+1,16) WHERE project_id=?1", [project])?;
        let count: u32 = tx.query_row("SELECT retry_count FROM task_dispatcher_projects WHERE project_id=?1", [project], |row| row.get(0))?;
        let delay = (60_000u64.saturating_mul(1u64 << count.saturating_sub(1).min(16))).min(3_600_000).max(minimum_delay_ms);
        tx.commit()?;
        Ok(now.saturating_add(i64::try_from(delay).unwrap_or(i64::MAX)))
    }

    pub fn task_dispatcher_permit_attempt(&self, permit: &DispatchPermit) -> Result<Option<TaskAttemptId>> {
        let id: Option<String> = self.read()?.query_row("SELECT attempt_id FROM task_dispatcher_reservations WHERE id=?1", [&permit.id], |row| row.get(0))?;
        Ok(id.map(TaskAttemptId))
    }

    pub fn task_dispatcher_fail(&self, permit: &DispatchPermit, now: i64) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.execute("UPDATE task_dispatcher_reservations SET active=0,workspace_held=0,usage_complete=1,actual_usd_micros=0 WHERE id=?1 AND active=1 AND attempt_id IS NULL", [&permit.id])? == 1 {
            set_state(&tx, &permit.project_id, &issue_key(&permit.issue)?, TaskDispatchState::WaitingForInput, now)?;
        }
        self.commit_dispatcher(tx, Some(&permit.project_id), None, now)?;
        Ok(())
    }

    /// Signed settings project here. A Stop latch is cleared only by explicit Resume.
    pub fn task_dispatcher_configure(&self, project: &str, policy: &TaskDispatcherPolicy) -> Result<()> {
        policy.validate().map_err(invalid)?;
        if project.is_empty() { return Err(invalid("Dispatcher requires a project.")); }
        let json = serde_json::to_string(policy)?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.execute("INSERT INTO task_dispatcher_projects(project_id,policy_json,stopped) VALUES(?1,?2,0) ON CONFLICT(project_id) DO UPDATE SET policy_json=excluded.policy_json,epoch=epoch+1 WHERE policy_json<>excluded.policy_json", params![project, json])? == 0 { return Ok(()); }
        // Unlinked holds cannot survive policy changes. They have not reached the saga.
        tx.execute("UPDATE task_dispatcher_reservations SET active=0,workspace_held=0,usage_complete=1,actual_usd_micros=0 WHERE project_id=?1 AND attempt_id IS NULL AND epoch<>(SELECT epoch FROM task_dispatcher_projects WHERE project_id=?1)", [project])?;
        tx.execute("UPDATE task_dispatcher_items SET state='eligible',revision=revision+1 WHERE project_id=?1 AND state='admitting' AND attempt_id IS NULL AND NOT EXISTS(SELECT 1 FROM task_dispatcher_reservations r WHERE r.project_id=?1 AND r.issue_key=task_dispatcher_items.issue_key AND r.active=1)", [project])?;
        self.commit_dispatcher(tx, Some(project), None, crate::store::now_ms())?;
        Ok(())
    }

    /// Returns linked attempts for cancellation through ordinary admission permissions.
    /// Waiting states remain durable; Stop never claims cancellation has completed.
    pub fn task_dispatcher_stop(&self, project: &str) -> Result<Vec<TaskAttemptId>> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO task_dispatcher_projects(project_id,policy_json,stopped) VALUES(?1,?2,1) ON CONFLICT(project_id) DO NOTHING", params![project, serde_json::to_string(&TaskDispatcherPolicy::default())?])?;
        tx.execute("UPDATE task_dispatcher_projects SET stopped=1,epoch=epoch+1 WHERE project_id=?1 AND stopped=0", [project])?;
        tx.execute("UPDATE task_dispatcher_reservations SET active=0,workspace_held=0,usage_complete=1,actual_usd_micros=0 WHERE project_id=?1 AND attempt_id IS NULL", [project])?;
        tx.execute("UPDATE task_dispatcher_items SET state='stopped',revision=revision+1 WHERE project_id=?1 AND state='admitting' AND attempt_id IS NULL", [project])?;
        let attempts = tx.prepare_cached("SELECT attempt_id FROM task_dispatcher_reservations WHERE project_id=?1 AND active=1 AND attempt_id IS NOT NULL ORDER BY created_ms,id")?
            .query_map([project], |row| Ok(TaskAttemptId(row.get(0)?)))?.collect::<std::result::Result<Vec<_>, _>>()?;
        self.commit_dispatcher(tx, Some(project), None, crate::store::now_ms())?;
        Ok(attempts)
    }

    pub fn task_dispatcher_resume(&self, project: &str, expected_epoch: u64) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.execute("UPDATE task_dispatcher_projects SET stopped=0,epoch=epoch+1 WHERE project_id=?1 AND epoch=?2 AND stopped=1", params![project, expected_epoch])? != 1 { return Err(conflict()); }
        self.commit_dispatcher(tx, Some(project), None, crate::store::now_ms())
    }

    pub fn task_dispatcher_reauthorize(&self, project: &str, context: &ForgeCacheContext, now: i64) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rows: Vec<(String, String)> = tx.prepare_cached("SELECT issue_key,observation_json FROM task_dispatcher_items WHERE project_id=?1 AND attempt_id IS NULL AND state<>'ineligible'")?
            .query_map([project], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<std::result::Result<_, _>>()?;
        for (key, json) in rows {
            let observation: DispatchObservation = serde_json::from_str(&json)?;
            if &observation.context == context { continue; }
            set_state(&tx, project, &key, TaskDispatchState::Ineligible, now)?;
            tx.execute("UPDATE task_dispatcher_reservations SET active=0,workspace_held=0,usage_complete=1,actual_usd_micros=0 WHERE project_id=?1 AND issue_key=?2 AND attempt_id IS NULL", params![project, key])?;
        }
        self.commit_dispatcher(tx, Some(project), None, now)
    }

    pub fn task_dispatcher_observe(&self, project: &str, observation: &DispatchObservation) -> Result<()> {
        observation.issue.validate_for(&observation.context).map_err(invalid)?;
        let key = issue_key(&observation.issue)?;
        let encoded = serde_json::to_string(observation)?;
        if encoded.len() > 64 * 1024 { return Err(invalid("Issue metadata exceeds the dispatcher observation limit.")); }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (policy, _, _) = control(&tx, project)?;
        let state = state_name(observation.eligibility(&policy));
        let changed = tx.execute("INSERT INTO task_dispatcher_items(project_id,issue_key,issue_json,observation_json,observed_ms,created_ms,state,updated_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?5) ON CONFLICT(project_id,issue_key) DO UPDATE SET issue_json=excluded.issue_json,observation_json=excluded.observation_json,observed_ms=excluded.observed_ms,state=CASE WHEN task_dispatcher_items.attempt_id IS NOT NULL THEN task_dispatcher_items.state WHEN task_dispatcher_items.retry_after_ms>excluded.observed_ms AND excluded.state='eligible' THEN 'retryable_error' ELSE excluded.state END,revision=task_dispatcher_items.revision+1,updated_ms=excluded.updated_ms WHERE excluded.observed_ms>task_dispatcher_items.observed_ms",
            params![project, key, serde_json::to_string(&observation.issue)?, encoded, observation.checked_ms, observation.created_ms, state])?;
        if changed != 0 {
            tx.execute("UPDATE task_dispatcher_reservations SET active=0,workspace_held=0,usage_complete=1,actual_usd_micros=0 WHERE project_id=?1 AND issue_key=?2 AND attempt_id IS NULL", params![project, key])?;
        }
        self.commit_dispatcher(tx, Some(project), None, observation.checked_ms)?;
        Ok(())
    }

    /// One transaction orders the queue and reserves budget/capacity. No timer or model call.
    /// Caller supplies actual occupied workspaces, including manual and non-dispatcher work.
    pub fn task_dispatcher_reserve_next(&self, project: &str, occupied_workspaces: u32, now: i64) -> Result<Option<DispatchPermit>> {
        if now < 0 { return Err(invalid("Invalid admission time.")); }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (policy, epoch, stopped) = control(&tx, project)?;
        if stopped || !policy.enabled { return Ok(None); }
        let model = policy.model.as_deref().ok_or_else(|| invalid("Choose a dispatcher model."))?;
        let day = now - now.rem_euclid(DAY_MS);
        // Retention rides on admission: two index range deletes, empty when nothing expired.
        tx.prepare_cached(RELEASED_RESERVATIONS_RETENTION)?.execute(params![project, day - RETENTION_MS])?;
        tx.prepare_cached(CLOSED_ITEMS_RETENTION)?.execute(params![project, now - RETENTION_MS])?;
        let active: u32 = tx.prepare_cached(ACTIVE_RESERVATIONS)?.query_row([project], |r| r.get(0))?;
        let held: u32 = tx.prepare_cached(HELD_RESERVATIONS)?.query_row([project], |r| r.get(0))?;
        let mut starts = 0u32;
        let mut spent = 0u64;
        let mut model_spent = 0u64;
        {
            let mut statement = tx.prepare_cached(BUDGET_RESERVATIONS)?;
            let mut rows = statement.query(params![project, day])?;
            while let Some(row) = rows.next()? {
                let reserved: u64 = row.get(1)?;
                let actual: Option<u64> = row.get(2)?;
                let complete: bool = row.get(3)?;
                let started: i64 = row.get(4)?;
                let active: bool = row.get(5)?;
                if started == day && (active || row.get::<_, Option<String>>(6)?.is_some()) { starts = starts.saturating_add(1); }
                // Unknown/open accounting never refunds a reservation. Previous-day unfinished
                // attempts retain a full hold today rather than gaining a midnight free pass.
                let charge = if complete && !active { actual.unwrap_or(reserved) }
                    else { reserved.max(actual.unwrap_or(0)) };
                spent = spent.saturating_add(charge);
                if row.get::<_, String>(0)? == model { model_spent = model_spent.saturating_add(charge); }
            }
        }
        let blocked = if active >= policy.max_concurrent || occupied_workspaces.saturating_add(held) >= policy.max_workspaces {
            Some(TaskDispatchState::WaitingForCapacity)
        } else if starts >= policy.max_starts_per_day || spent.saturating_add(policy.attempt_usd_micros) > policy.daily_usd_micros
            || policy.model_daily_usd_micros.get(model).is_some_and(|limit| model_spent.saturating_add(policy.attempt_usd_micros) > *limit) {
            Some(TaskDispatchState::WaitingForBudget)
        } else { None };
        let candidates: Vec<(String, String, u64)> = tx.prepare_cached("SELECT issue_key,observation_json,revision FROM task_dispatcher_items WHERE project_id=?1 AND attempt_id IS NULL AND state IN ('eligible','waiting_for_capacity','waiting_for_budget','stopped','retryable_error') AND (retry_after_ms IS NULL OR retry_after_ms<=?2) ORDER BY created_ms,issue_key")?
            .query_map(params![project, now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<std::result::Result<_, _>>()?;
        for (key, json, revision) in candidates {
            let observation: DispatchObservation = serde_json::from_str(&json)?;
            let eligibility = observation.eligibility(&policy);
            if eligibility != TaskDispatchState::Eligible { set_state(&tx, project, &key, eligibility, now)?; continue; }
            if let Some(state) = blocked { set_state(&tx, project, &key, state, now)?; continue; }
            let id = uuid::Uuid::new_v4().to_string();
            let revision = revision.checked_add(1).ok_or_else(conflict)?;
            tx.execute("INSERT INTO task_dispatcher_reservations(id,project_id,issue_key,epoch,item_revision,day_start_ms,model,reserved_usd_micros,created_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)", params![id, project, key, epoch, revision, day, model, policy.attempt_usd_micros, now])?;
            set_state(&tx, project, &key, TaskDispatchState::Admitting, now)?;
            let permit = DispatchPermit { id, project_id: project.into(), issue: observation.issue, epoch,
                item_revision: revision, model: model.into(), usd_micros: policy.attempt_usd_micros };
            self.commit_dispatcher(tx, Some(project), None, now)?;
            return Ok(Some(permit));
        }
        self.commit_dispatcher(tx, Some(project), None, now)?;
        Ok(None)
    }

    /// Only an unbound intent can be retried. Unknown saga outcomes retain their hold.
    pub fn task_dispatcher_retry(&self, permit: &DispatchPermit, retry_after: i64, now: i64) -> Result<()> {
        if retry_after <= now { return Err(invalid("Retry needs a future scheduled trigger.")); }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute("UPDATE task_dispatcher_reservations SET active=0,workspace_held=0,usage_complete=1,actual_usd_micros=0 WHERE id=?1 AND active=1 AND attempt_id IS NULL", [&permit.id])?;
        if changed != 1 { return Err(conflict()); }
        tx.execute("UPDATE task_dispatcher_items SET state='retryable_error',retry_after_ms=?3,revision=revision+1,updated_ms=?4 WHERE project_id=?1 AND issue_key=?2 AND attempt_id IS NULL", params![permit.project_id, issue_key(&permit.issue)?, retry_after, now])?;
        self.commit_dispatcher(tx, Some(&permit.project_id), None, now)?;
        Ok(())
    }

    /// Startup never replays a possibly admitted attempt or overwrites its waiting state.
    pub fn task_dispatcher_recover(&self, now: i64) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("UPDATE task_dispatcher_projects SET epoch=epoch+1", [])?;
        tx.execute("UPDATE task_dispatcher_reservations SET active=0,workspace_held=0,usage_complete=1,actual_usd_micros=0 WHERE attempt_id IS NULL", [])?;
        tx.execute("UPDATE task_dispatcher_items SET state=CASE WHEN attempt_id IS NULL THEN 'eligible' ELSE 'reconciliation_required' END,revision=revision+1,updated_ms=?1 WHERE state='admitting'", [now])?;
        tx.commit()?;
        Ok(())
    }

    /// Drops a removed project's dispatcher state and this machine's pending
    /// wakes for it. Call after `ProjectRemoved`; a project that never used
    /// automatic Start changes no row. Usage and cost history lives in the
    /// Gateway ledger and is not touched.
    pub fn task_dispatcher_forget_project(&self, machine: &str, project: &str) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Children first: reservations reference items, items the project row.
        tx.execute("DELETE FROM task_dispatcher_reservations WHERE project_id=?1", [project])?;
        tx.execute("DELETE FROM task_dispatcher_items WHERE project_id=?1", [project])?;
        tx.execute("DELETE FROM task_dispatcher_projects WHERE project_id=?1", [project])?;
        tx.execute("DELETE FROM task_schedule_wakes WHERE machine_id=?1 AND project_id=?2", params![machine, project])?;
        tx.commit()?;
        Ok(())
    }

    pub fn task_dispatcher_attempt_state(&self, attempt: &TaskAttemptId) -> Result<Option<(TaskDispatchState, u64)>> {
        let value: Option<(String, u64)> = self.read()?.prepare_cached("SELECT state,revision FROM task_dispatcher_items WHERE attempt_id=?1")?.query_row([attempt.as_str()], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        value.map(|(state, revision)| Ok((serde_json::from_value(serde_json::Value::String(state))?, revision))).transpose()
    }

    pub fn task_dispatcher_confirm_stopped(&self, attempt: &TaskAttemptId, now: i64) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stopped: bool = tx.prepare_cached("SELECT state IN ('stopped','released') FROM task_admissions WHERE attempt_id=?1")?.query_row([attempt.as_str()], |row| row.get(0))?;
        if !stopped { return Err(conflict()); }
        let changed = tx.prepare_cached("UPDATE task_dispatcher_items SET state='stopped',revision=revision+1,updated_ms=?2 WHERE attempt_id=?1 AND state<>'stopped'")?.execute(params![attempt.as_str(), now])?;
        tx.prepare_cached("UPDATE task_dispatcher_reservations SET active=0 WHERE attempt_id=?1")?.execute([attempt.as_str()])?;
        if changed > 0 { self.commit_dispatcher(tx, None, Some(attempt), now)?; } else { tx.commit()?; }
        Ok(())
    }

    /// An authoritative lifecycle event supplies the revision it observed. Provider events
    /// cannot regress completed attempts or make an uncertain attempt runnable again.
    pub fn task_dispatcher_transition(&self, attempt: &TaskAttemptId, expected_revision: u64,
        next: TaskDispatchState, now: i64) -> Result<()> {
        use TaskDispatchState::*;
        if !matches!(next, Admitting | Running | WaitingForReview | WaitingForCi | WaitingForInput
            | WaitingForDependency | ReadyToMerge | ReconciliationRequired | Stopped | Completed) {
            return Err(invalid("Invalid admitted dispatcher state."));
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.prepare_cached("UPDATE task_dispatcher_items SET state=?3,revision=revision+1,updated_ms=?4 WHERE attempt_id=?1 AND revision=?2 AND state NOT IN ('completed','stopped')")?.execute(params![attempt.as_str(), expected_revision, state_name(next), now])? != 1 { return Err(conflict()); }
        self.commit_dispatcher(tx, None, Some(attempt), now)
    }

    /// Gateway accounting is cumulative and monotonic. Unknown/partial cost retains the
    /// hold. Only the canonical admission's verified stop releases concurrency.
    pub fn task_dispatcher_account(&self, attempt: &TaskAttemptId, usd_micros: Option<u64>, complete: bool) -> Result<()> {
        if complete && usd_micros.is_none() || usd_micros.is_some_and(|value| value > i64::MAX as u64) {
            return Err(invalid("Complete Gateway accounting requires a bounded observed cost."));
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stopped: bool = tx.prepare_cached("SELECT state IN ('stopped','released') FROM task_admissions WHERE attempt_id=?1")?.query_row([attempt.as_str()], |row| row.get(0))?;
        if tx.prepare_cached("UPDATE task_dispatcher_reservations SET actual_usd_micros=CASE WHEN ?2 IS NULL THEN actual_usd_micros ELSE max(coalesce(actual_usd_micros,0),?2) END,usage_complete=max(usage_complete,?3),active=CASE WHEN ?4 THEN 0 ELSE active END WHERE attempt_id=?1")?.execute(params![attempt.as_str(), usd_micros, complete && stopped, stopped])? != 1 { return Err(conflict()); }
        tx.commit()?;
        Ok(())
    }

    /// Native Gateway binding looks up trusted thread association, never caller metadata.
    /// Manual attempts have no dispatcher budget row and keep ordinary session policy.
    pub fn task_dispatcher_thread_budget(&self, thread: &str) -> Result<Option<DispatchRunBudget>> {
        let conn = self.read()?;
        let row = conn.query_row("SELECT r.attempt_id,r.project_id,r.model,r.reserved_usd_micros,r.created_ms,r.active AND d.state='active' FROM task_dispatcher_reservations r JOIN task_attempts a ON a.attempt_id=r.attempt_id JOIN task_admissions d ON d.attempt_id=a.attempt_id WHERE a.thread_id=?1", [thread], |row| {
            Ok((DispatchRunBudget { attempt_id: TaskAttemptId(row.get(0)?), project_id: row.get(1)?, model: row.get(2)?, usd_micros: row.get(3)?, created_ms: row.get(4)? }, row.get::<_, bool>(5)?))
        }).optional()?;
        let Some((budget, active)) = row else { return Ok(None); };
        let (policy, _, stopped) = control(&conn, &budget.project_id)?;
        if stopped || !policy.enabled || !active { return Err(conflict()); }
        Ok(Some(budget))
    }

    pub fn task_dispatcher_snapshot(&self, project: &str) -> Result<TaskDispatcherSnapshot> {
        let conn = self.read()?;
        let stored = read_control(&conn, project)?;
        let configured = stored.is_some();
        let DispatchControl { policy, epoch, stopped } = stored.unwrap_or_else(|| DispatchControl {
            policy: TaskDispatcherPolicy::default(), epoch: 0, stopped: false,
        });
        let mut statement = conn.prepare_cached(SNAPSHOT_ITEMS)?;
        let mut rows = statement.query([project])?;
        let mut items = Vec::new();
        let mut truncated = false;
        while let Some(row) = rows.next()? {
            if items.len() == 256 { truncated = true; break; }
            let state: String = row.get(1)?;
            items.push(TaskDispatchItem { issue: serde_json::from_str(&row.get::<_, String>(0)?)?,
                state: serde_json::from_value(serde_json::Value::String(state))?,
                attempt_id: row.get::<_, Option<String>>(2)?.map(TaskAttemptId), revision: row.get(3)?,
                updated_ms: row.get(4)?, detail: row.get(5)? });
        }
        let error = if configured { conn.query_row("SELECT error FROM task_dispatcher_projects WHERE project_id=?1", [project], |row| row.get(0))? } else { None };
        Ok(TaskDispatcherSnapshot { project_id: project.into(), enabled: policy.enabled, policy, stopped, epoch, error, items, truncated })
    }

    /// Stored observations for the given unadmitted issues only, so a backlog
    /// reconciliation costs O(current backlog), never O(retained history).
    /// Batched lookups on the (project_id, issue_key) primary key.
    pub fn task_dispatcher_observations(&self, project: &str, issues: &[ForgeResourceHandle]) -> Result<Vec<DispatchObservation>> {
        const BATCH: usize = 200;
        let keys = issues.iter().map(issue_key).collect::<Result<Vec<_>>>()?;
        let conn = self.read()?;
        let mut found = Vec::new();
        for chunk in keys.chunks(BATCH) {
            let placeholders = (0..chunk.len()).map(|index| format!("?{}", index + 2)).collect::<Vec<_>>().join(",");
            let mut statement = conn.prepare(&format!("SELECT observation_json FROM task_dispatcher_items WHERE project_id=?1 AND issue_key IN ({placeholders}) AND attempt_id IS NULL"))?;
            let parameters = std::iter::once(&project as &dyn rusqlite::ToSql).chain(chunk.iter().map(|key| key as &dyn rusqlite::ToSql)).collect::<Vec<_>>();
            let rows = statement.query_map(parameters.as_slice(), |row| row.get::<_, String>(0))?;
            for row in rows { found.push(serde_json::from_str(&row?)?); }
        }
        Ok(found)
    }
}

#[cfg(test)]
#[path = "task_dispatcher_tests.rs"]
mod tests;
