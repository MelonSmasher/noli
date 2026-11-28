//! Local admission keeps uncertain writers reserved across restart.
use crate::{Core, CoreError};
use noli_ui_api::{TaskAdmission, TaskAdmissionState as State, TaskAssociation, TaskAttemptId, TaskAttemptRole as Role};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};

type Result<T, E = CoreError> = std::result::Result<T, E>;
fn conflict(message: &str) -> CoreError { CoreError::conflict("task_admission", message) }
fn role_name(role: Role) -> &'static str { match role { Role::Writer => "writer", Role::Reviewer => "reviewer", Role::Researcher => "researcher" } }
fn state_name(state: State) -> &'static str { match state { State::Reserved => "reserved", State::Active => "active", State::Stopping => "stopping", State::RecoveryRequired => "recovery_required", State::Stopped => "stopped", State::Released => "released" } }
fn decode(row: &rusqlite::Row<'_>) -> rusqlite::Result<TaskAdmission> {
    let role = match row.get::<_, String>(1)?.as_str() { "writer" => Role::Writer, "reviewer" => Role::Reviewer, "researcher" => Role::Researcher, _ => return Err(rusqlite::Error::InvalidQuery) };
    let state = match row.get::<_, String>(2)?.as_str() { "reserved" => State::Reserved, "active" => State::Active, "stopping" => State::Stopping, "recovery_required" => State::RecoveryRequired, "stopped" => State::Stopped, "released" => State::Released, _ => return Err(rusqlite::Error::InvalidQuery) };
    Ok(TaskAdmission { attempt_id: TaskAttemptId(row.get(0)?), role, state, revision: row.get(3)?, created_ms: row.get(4)?, updated_ms: row.get(5)? })
}
const SELECT: &str = "SELECT attempt_id,role,state,revision,created_ms,updated_ms FROM task_admissions";
pub fn load(conn: &Connection, id: &TaskAttemptId) -> Result<Option<TaskAdmission>> {
    Ok(conn.prepare_cached(&format!("{SELECT} WHERE attempt_id=?1"))?.query_row([id.as_str()], decode).optional()?)
}
fn valid_key(value: &str) -> bool { !value.is_empty() && value.len() <= 8192 && !value.chars().any(char::is_control) }

/// A decoded request is immutable independently of resolved profile/model defaults.
/// Legacy handoffs cannot prove omitted settings, so never infer their identity.
pub(crate) fn continue_attempt_in(conn: &Connection, request: &noli_ui_api::TaskContinueRequest) -> Result<Option<noli_ui_api::TaskAttempt>> {
    let row: Option<(String, Option<String>)> = conn.query_row(
        "SELECT destination_attempt_id,continue_request_json FROM task_handoffs WHERE handoff_id=?1",
        [&request.handoff_id], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
    let Some((destination, json)) = row else { return Ok(None); };
    let json = json.ok_or_else(|| CoreError::conflict("task_continue_identity_missing", "This legacy handoff has no exact submitted Start identity. Resume its destination explicitly; do not create another continuation with this ID."))?;
    let original: noli_ui_api::TaskContinueRequest = serde_json::from_str(&json)?;
    if original != *request { return Err(CoreError::conflict("task_continue_identity", "This continuation ID already identifies a different start request.")); }
    let json: String = conn.query_row("SELECT record_json FROM task_attempts WHERE attempt_id=?1", [&destination], |row| row.get(0))?;
    Ok(Some(serde_json::from_str(&json)?))
}

/// Runs in the reservation transaction after its immutable handoff is inserted.
pub fn record_continue_in(tx: &Transaction<'_>, request: &noli_ui_api::TaskContinueRequest, destination: &TaskAttemptId) -> Result<()> {
    let json = serde_json::to_string(request)?;
    let changed = tx.execute("UPDATE task_handoffs SET continue_request_json=?1 WHERE handoff_id=?2 AND destination_attempt_id=?3 AND source_attempt_id=?4 AND peer_machine_id=?5 AND continue_request_json IS NULL",
        params![json, request.handoff_id, destination.as_str(), request.source_attempt_id.as_str(), request.source_machine_id])?;
    if changed != 1 { return Err(conflict("Continuation identity must be captured with its original reservation.")); }
    Ok(())
}

/// Called by the canonical saga after inserting its attempt, before filesystem work.
/// The caller must hold an IMMEDIATE transaction; coordinator domain checks belong
/// in that same transaction, not in a preflight request.
pub fn reserve_in(tx: &Transaction<'_>, id: &TaskAttemptId, task_key: &str, workspace_key: &str, role: Role, now_ms: i64) -> Result<TaskAdmission> {
    let attempt = crate::task_saga::load_in(tx, id)?.ok_or_else(|| conflict("Local admission requires its canonical saga attempt."))?;
    if crate::task_saga::resolve_task_key_in(tx, &attempt.association.issue)? != task_key || attempt.role != role { return Err(conflict("Admission task identity or role differs from its saga.")); }
    let delegated: Option<String> = tx.query_row("SELECT association_json FROM task_admission_delegations WHERE attempt_id=?1", [id.as_str()], |r| r.get(0)).optional()?;
    if let Some(json) = delegated {
        let association: TaskAssociation = serde_json::from_str(&json)?;
        let admission = load(tx, id)?.ok_or_else(|| conflict("Delegated admission missing."))?;
        if !association.same_attempt(&attempt.association) || admission.role != role { return Err(conflict("Local execution differs from its delegated admission.")); }
        return Ok(admission);
    }
    reserve_slot_in(tx, id, task_key, workspace_key, role, now_ms)
}

fn reserve_slot_in(tx: &Transaction<'_>, id: &TaskAttemptId, task_key: &str, workspace_key: &str, role: Role, now_ms: i64) -> Result<TaskAdmission> {
    if !valid_key(id.as_str()) || !valid_key(task_key) || !valid_key(workspace_key) { return Err(CoreError::InvalidInput("Invalid task admission identity.".into())); }
    if let Some(prior) = load(tx, id)? {
        let same: bool = tx.query_row("SELECT task_key=?2 AND workspace_key=?3 AND role=?4 FROM task_admissions WHERE attempt_id=?1", params![id.as_str(), task_key, workspace_key, role_name(role)], |row| row.get(0))?;
        if !same { return Err(conflict("An attempt cannot change role or admission scope.")); }
        return Ok(prior);
    }
    if role == Role::Writer {
        let writer: Option<String> = tx.query_row("SELECT attempt_id FROM task_admissions WHERE task_key=?1 AND workspace_key=?2 AND role='writer' AND state IN ('reserved','active','stopping','recovery_required')", params![task_key, workspace_key], |row| row.get(0)).optional()?;
        if writer.is_some() { return Err(CoreError::conflict("task_writer_exists", "This task already has a local writer. Stop that attempt before taking over, or deliberately choose a parallel role.")); }
    }
    tx.execute("INSERT INTO task_admissions(attempt_id,task_key,workspace_key,role,state,created_ms,updated_ms) VALUES(?1,?2,?3,?4,'reserved',?5,?5)", params![id.as_str(), task_key, workspace_key, role_name(role), now_ms])?;
    load(tx, id)?.ok_or_else(|| CoreError::Corrupt("Reserved admission disappeared.".into()))
}

/// Coordinator-owned admissions use the same CAS table, without creating a
/// locally runnable saga for a remote machine's project.
#[allow(clippy::too_many_arguments)]
pub fn reserve_delegated_in(tx: &Transaction<'_>, association: &TaskAssociation, domain_id: &str, controller_id: &str, coordinator_id: &str, role: Role, now_ms: i64) -> Result<TaskAdmission> {
    association.issue.validate_for(&association.provenance.context).map_err(|e| CoreError::InvalidInput(e.into()))?;
    if [domain_id, controller_id, coordinator_id].into_iter().any(|value| !valid_key(value)) { return Err(conflict("Invalid delegated admission provenance.")); }
    if let Some(local) = crate::task_saga::load_in(tx, &association.attempt_id)?
        && !local.association.same_attempt(association) { return Err(conflict("Local and delegated attempt associations differ.")); }
    let json = serde_json::to_string(association)?;
    if json.len() > 65536 { return Err(CoreError::InvalidInput("Delegated association exceeds 64 KiB.".into())); }
    let existing: Option<(String,String,String,String)> = tx.query_row("SELECT association_json,domain_id,controller_id,coordinator_id FROM task_admission_delegations WHERE attempt_id=?1", [association.attempt_id.as_str()], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
    if let Some((a,d,c,h)) = &existing {
        let original: TaskAssociation = serde_json::from_str(a)?;
        if !original.same_attempt(association) || d != domain_id || c != controller_id || h != coordinator_id { return Err(conflict("Delegated admission provenance is immutable.")); }
    }
    let repository_key = serde_json::to_string(&("domain_repository", &association.issue.origin, association.issue.repository.provider(), association.issue.repository.provider_id()))?;
    let workspace_key = serde_json::to_string(&("domain", coordinator_id, domain_id))?;
    if existing.is_none() && let Some(prior) = load(tx, &association.attempt_id)? {
        let local = crate::task_saga::load_in(tx, &association.attempt_id)?.ok_or_else(|| conflict("Admission identity already belongs to another owner."))?;
        if prior.state != State::Reserved || prior.role != role || local.role != role || local.phase != noli_ui_api::TaskSagaPhase::Reserved || local.branch_created || local.worktree_created || local.thread_created || local.seed_created { return Err(conflict("Only an untouched local reservation can join a coordinator domain.")); }
        tx.execute("UPDATE task_admissions SET task_key=?2,workspace_key=?3,revision=revision+1,updated_ms=?4 WHERE attempt_id=?1 AND state='reserved'", params![association.attempt_id.as_str(), repository_key, workspace_key, now_ms])?;
    }
    let admission = reserve_slot_in(tx, &association.attempt_id, &repository_key, &workspace_key, role, now_ms)?;
    if existing.is_none() { tx.execute("INSERT INTO task_admission_delegations(attempt_id,association_json,domain_id,controller_id,coordinator_id) VALUES(?1,?2,?3,?4,?5)", params![association.attempt_id.as_str(), json, domain_id, controller_id, coordinator_id])?; }
    Ok(admission)
}

/// Call only after authenticated controller status verifies the exact stopped
/// admission and canonical association. Mesh reachability alone is not evidence.
pub fn confirm_delegated_stop_in(tx: &Transaction<'_>, id: &TaskAttemptId, expected_revision: u64, now_ms: i64) -> Result<TaskAdmission> {
    let delegated: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM task_admission_delegations WHERE attempt_id=?1)", [id.as_str()], |r| r.get(0))?;
    let admission = load(tx, id)?.ok_or_else(|| conflict("Unknown delegated admission."))?;
    if !delegated || admission.revision != expected_revision { return Err(conflict("Delegated admission changed.")); }
    if !admission.state.holds_slot() { return Ok(admission); }
    transition_in(tx, &admission, State::Stopped, now_ms)
}

fn transition_in(tx: &Transaction<'_>, expected: &TaskAdmission, next: State, now_ms: i64) -> Result<TaskAdmission> {
    let revision = i64::try_from(expected.revision).ok().and_then(|r| r.checked_add(1)).ok_or_else(|| conflict("Admission revision exhausted."))?;
    let changed = tx.execute("UPDATE task_admissions SET state=?1,revision=?2,updated_ms=?3 WHERE attempt_id=?4 AND revision=?5 AND state=?6 AND role=?7", params![state_name(next), revision, now_ms, expected.attempt_id.as_str(), expected.revision, state_name(expected.state), role_name(expected.role)])?;
    if changed != 1 { return Err(conflict("Attempt admission changed. Refresh before retrying.")); }
    load(tx, &expected.attempt_id)?.ok_or_else(|| CoreError::Corrupt("Transitioned admission disappeared.".into()))
}

/// Saga activation and compensation share the saga's transaction.
pub fn activate_in(tx: &Transaction<'_>, id: &TaskAttemptId, now_ms: i64) -> Result<TaskAdmission> {
    let admission = load(tx, id)?.ok_or_else(|| conflict("Attempt has no admission."))?;
    match admission.state {
        State::Active => Ok(admission),
        State::Reserved => transition_in(tx, &admission, State::Active, now_ms),
        _ => Err(conflict("Stopped or uncertain attempts cannot be activated.")),
    }
}
/// Only a fully compensated canonical saga may release a pre-start reservation.
pub fn release_in(tx: &Transaction<'_>, id: &TaskAttemptId, now_ms: i64) -> Result<TaskAdmission> {
    let admission = load(tx, id)?.ok_or_else(|| conflict("Attempt has no admission."))?;
    match admission.state {
        State::Released => Ok(admission),
        State::Reserved => transition_in(tx, &admission, State::Released, now_ms),
        _ => Err(conflict("A started attempt requires a verified runtime stop.")),
    }
}

impl Core {
    pub fn task_continue_attempt(&self, request: &noli_ui_api::TaskContinueRequest) -> Result<Option<noli_ui_api::TaskAttempt>> {
        continue_attempt_in(&*self.read()?, request)
    }
    pub fn task_admission(&self, id: &TaskAttemptId) -> Result<Option<TaskAdmission>> { load(&*self.read()?, id) }
    pub fn task_admission_for_thread(&self, thread: &str) -> Result<Option<TaskAdmission>> {
        let conn = self.read()?;
        let id: Option<String> = conn.query_row("SELECT attempt_id FROM task_attempts WHERE thread_id=?1", [thread], |r| r.get(0)).optional()?;
        id.map(|id| load(&conn, &TaskAttemptId(id))?.ok_or_else(|| conflict("Task thread is missing its durable admission."))).transpose()
    }

    pub fn task_attempt_history_page(&self, request: &noli_ui_api::TaskAttemptListRequest) -> Result<noli_ui_api::TaskAttemptPage> {
        let attempts = {
            let conn = self.read()?;
            let mut statement = conn.prepare_cached("SELECT record_json FROM task_attempts WHERE task_key=?1 AND attempt_id<?2 ORDER BY attempt_id DESC LIMIT 17")?;
            let rows = statement.query_map(params![crate::task_saga::resolve_task_key_in(&conn, &request.issue)?, request.before.as_ref().map_or("~", |id| id.as_str())], |r| r.get::<_, String>(0))?;
            rows.map(|row| serde_json::from_str::<noli_ui_api::TaskAttempt>(&row?).map_err(CoreError::from)).collect::<Result<Vec<_>>>()?
        };
        let next = (attempts.len() > 16).then(|| attempts[15].association.attempt_id.clone());
        let mut history = Vec::with_capacity(attempts.len().min(16));
        for attempt in attempts.into_iter().take(16) {
            let id = &attempt.association.attempt_id;
            let admission = self.task_admission(id)?.ok_or_else(|| conflict("Task attempt is missing its durable admission."))?;
            let handoffs = self.task_handoffs(id)?;
            let acceptance = self.task_acceptance(id)?;
            let snapshot = self.task_snapshot_status(id)?;
            let lifecycle = self.task_snapshot_notices(id, snapshot.as_ref().map_or(0, |s| s.sequence.saturating_sub(32)))?;
            history.push(noli_ui_api::TaskAttemptHistory { attempt, admission, handoffs, acceptance, snapshot, lifecycle });
        }
        Ok(noli_ui_api::TaskAttemptPage { attempts: history, next })
    }

    /// Stop intent is durable before touching the adapter. A failure leaves the slot held.
    pub fn task_admission_begin_stop(&self, id: &TaskAttemptId, expected_revision: u64, now_ms: i64) -> Result<TaskAdmission> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let admission = load(&tx, id)?.ok_or_else(|| conflict("Attempt has no admission."))?;
        if admission.revision != expected_revision { return Err(conflict("Attempt admission changed. Refresh before stopping.")); }
        if !matches!(admission.state, State::Active | State::RecoveryRequired | State::Stopping) { return Err(conflict("Only started attempts can be stopped. Reserved attempts must finish or compensate their saga.")); }
        let result = if admission.state == State::Stopping { admission } else { transition_in(&tx, &admission, State::Stopping, now_ms)? };
        tx.commit()?;
        Ok(result)
    }

    /// Runtime calls this only after the exact owning supervisor is stopped and
    /// future dispatch on that thread has been fenced. An abort request is not proof.
    pub fn task_admission_confirm_stop(&self, expected: &TaskAdmission, now_ms: i64) -> Result<TaskAdmission> {
        if expected.state != State::Stopping { return Err(conflict("No durable stop intent exists.")); }
        let mut conn = self.conn(); let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = transition_in(&tx, expected, State::Stopped, now_ms)?;
        crate::task_saga::release_start_in(&tx, &expected.attempt_id)?;
        tx.commit()?;
        Ok(result)
    }

    /// Recovery never frees a slot on age or connectivity. Saga-reserved rows remain
    /// reserved so the saga can resume its own compensable operations.
    pub fn task_admission_recover(&self, now_ms: i64) -> Result<usize> {
        Ok(self.conn().execute("UPDATE task_admissions SET state='recovery_required',revision=revision+1,updated_ms=?1 WHERE state IN ('active','stopping') AND revision<9223372036854775807", [now_ms])?)
    }

    pub fn task_admission_assert_active(&self, id: &TaskAttemptId, revision: u64) -> Result<TaskAdmission> {
        let admission = load(&*self.read()?, id)?.ok_or_else(|| conflict("Attempt has no admission."))?;
        if admission.state != State::Active || admission.revision != revision { return Err(conflict("Attempt is stopped, uncertain, or no longer owns this admission revision.")); }
        Ok(admission)
    }

    pub fn task_acceptance(&self, id: &TaskAttemptId) -> Result<Option<noli_ui_api::TaskAcceptanceProvenance>> {
        let json: Option<String> = self.read()?.query_row("SELECT record_json FROM task_acceptance_provenance WHERE attempt_id=?1", [id.as_str()], |r| r.get(0)).optional()?;
        json.map(|value| serde_json::from_str(&value).map_err(CoreError::from)).transpose()
    }

    /// Called with provider-observed data, never arbitrary model claims. The
    /// runtime owns observation authority; this transaction fences its identity.
    pub fn task_acceptance_record(&self, evidence: &noli_ui_api::TaskAcceptanceProvenance) -> Result<()> {
        use noli_ui_api::ForgeResourceKind;
        let json = serde_json::to_string(evidence)?;
        if evidence.commits.is_empty() || evidence.commits.len() > 64 || evidence.ci_runs.is_empty() || evidence.ci_runs.len() > 64 || json.len() > 262144 { return Err(CoreError::InvalidInput("Acceptance requires bounded commit, review and CI evidence.".into())); }
        let mut conn = self.conn(); let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let attempt = crate::task_saga::load_in(&tx, &evidence.attempt_id)?.ok_or_else(|| conflict("Unknown acceptance attempt."))?;
        let admission = load(&tx, &evidence.attempt_id)?.ok_or_else(|| conflict("Unknown acceptance admission."))?;
        if admission.state != State::Active || admission.revision != evidence.admission_revision { return Err(conflict("Acceptance observation belongs to a stale admission.")); }
        let context = &attempt.association.provenance.context;
        evidence.review.validate_for(context).map_err(|e| CoreError::InvalidInput(e.into()))?;
        if evidence.review.kind != ForgeResourceKind::Review { return Err(conflict("Acceptance review is not a review resource.")); }
        let sha = |value: &str| matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit());
        for commit in &evidence.commits {
            if commit.repository != context.repository || !sha(&commit.sha) || commit.web_url.is_empty() || commit.web_url.len() > 8192 || commit.web_url.chars().any(char::is_control) { return Err(conflict("Acceptance commit differs from the attempt repository or lacks a full SHA.")); }
        }
        for run in &evidence.ci_runs {
            run.run.validate_for(context).map_err(|e| CoreError::InvalidInput(e.into()))?;
            if !matches!(run.run.kind, ForgeResourceKind::Pipeline | ForgeResourceKind::Job) || !sha(&run.head_sha) || !sha(&run.run_sha) || run.attempt == Some(0) || !evidence.commits.iter().any(|commit| commit.sha == run.head_sha) || !matches!(run.conclusion.as_str(), "success" | "passed") || run.observed_ms > evidence.observed_ms { return Err(conflict("Acceptance CI must be observed successful on an accepted commit.")); }
        }
        tx.execute("INSERT INTO task_acceptance_provenance(attempt_id,admission_revision,record_json,observed_ms) VALUES(?1,?2,?3,?4) ON CONFLICT(attempt_id) DO UPDATE SET admission_revision=excluded.admission_revision,record_json=excluded.record_json,observed_ms=excluded.observed_ms WHERE excluded.observed_ms>=task_acceptance_provenance.observed_ms", params![evidence.attempt_id.as_str(), evidence.admission_revision, json, evidence.observed_ms])?;
        tx.commit()?;
        Ok(())
    }

    pub fn task_handoffs(&self, id: &TaskAttemptId) -> Result<Vec<noli_ui_api::TaskHandoffDelivery>> {
        let conn = self.read()?;
        let mut statement = conn.prepare_cached("SELECT record_json,peer_machine_id,peer_recorded FROM task_handoffs WHERE source_attempt_id=?1 OR destination_attempt_id=?1 ORDER BY created_ms,handoff_id LIMIT 64")?;
        let rows = statement.query_map([id.as_str()], |r| Ok((r.get::<_, String>(0)?,r.get::<_, String>(1)?,r.get::<_, bool>(2)?)))?;
        rows.map(|row| { let (json,peer_machine_id,peer_recorded) = row?; Ok(noli_ui_api::TaskHandoffDelivery { handoff: serde_json::from_str(&json)?, peer_machine_id, peer_recorded }) }).collect()
    }

    pub fn task_handoff(&self, id: &str) -> Result<Option<noli_ui_api::TaskHandoffDelivery>> {
        let row: Option<(String,String,bool)> = self.read()?.query_row("SELECT record_json,peer_machine_id,peer_recorded FROM task_handoffs WHERE handoff_id=?1", [id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
        row.map(|(json,peer_machine_id,peer_recorded)| Ok(noli_ui_api::TaskHandoffDelivery { handoff: serde_json::from_str(&json)?, peer_machine_id, peer_recorded })).transpose()
    }

    pub fn task_handoff_acknowledge(&self, id: &str, peer: &str) -> Result<()> {
        if self.conn().execute("UPDATE task_handoffs SET peer_recorded=1 WHERE handoff_id=?1 AND peer_machine_id=?2", params![id,peer])? != 1 { return Err(conflict("Handoff acknowledgment names a different peer.")); }
        Ok(())
    }

    /// Persist the same immutable edge at either endpoint. Cross-machine callers
    /// must verify the peer association before calling this storage operation.
    pub fn task_handoff_record(&self, local: &TaskAttemptId, handoff: &noli_ui_api::TaskHandoff, peer_machine_id: &str, peer_recorded: bool) -> Result<()> {
        let mut conn = self.conn(); let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        record_handoff_in(&tx, local, handoff, peer_machine_id, peer_recorded)?;
        tx.commit()?;
        Ok(())
    }
}

/// The canonical saga calls this inside its reservation transaction, before
/// worktree creation or native dispatch. Failed continuation keeps its edge.
pub fn record_handoff_in(tx: &Transaction<'_>, local: &TaskAttemptId, handoff: &noli_ui_api::TaskHandoff, peer_machine_id: &str, peer_recorded: bool) -> Result<()> {
        use noli_ui_api::TaskHandoffContext;
        if !valid_key(peer_machine_id) { return Err(conflict("Handoff peer identity is missing.")); }
        if uuid::Uuid::parse_str(&handoff.handoff_id).is_err() || handoff.source.association.attempt_id == handoff.destination.association.attempt_id || handoff.source.association.thread_id == handoff.destination.association.thread_id { return Err(conflict("A handoff must link distinct attempt histories.")); }
        let json = serde_json::to_string(handoff)?;
        if json.len() > 131072 { return Err(CoreError::InvalidInput("Handoff provenance exceeds 128 KiB.".into())); }
        if crate::task_saga::resolve_task_key_in(&tx, &handoff.source.association.issue)? != crate::task_saga::resolve_task_key_in(&tx, &handoff.destination.association.issue)? { return Err(conflict("A handoff must continue the same upstream issue.")); }
        let attempt = crate::task_saga::load_in(&tx, local)?.ok_or_else(|| conflict("Unknown local handoff attempt."))?;
        let source = local == &handoff.source.association.attempt_id;
        let endpoint = if source { &handoff.source } else { &handoff.destination };
        if !endpoint.association.same_attempt(&attempt.association) { return Err(conflict("Handoff endpoint differs from its canonical local association.")); }
        if let TaskHandoffContext::Reference { reference_id } = &handoff.context {
            let grant_json: Option<String> = tx.query_row("SELECT grant_json FROM context_references WHERE reference_id=?1 AND issued=?2 AND revoked=0", params![reference_id, source], |r| r.get(0)).optional()?;
            let grant: noli_ui_api::ThreadReferenceGrant = serde_json::from_str(&grant_json.ok_or_else(|| conflict("Handoff context requires an existing scoped reference."))?)?;
            if grant.source.server_id != handoff.source.server_id || grant.source.thread_id != handoff.source.association.thread_id || grant.destination.server_id != handoff.destination.server_id || grant.destination.thread_id != handoff.destination.association.thread_id { return Err(conflict("Handoff reference belongs to different histories.")); }
        }
        if source && let Some(revision) = handoff.source_stop_revision {
            let admission = load(&tx, local)?.ok_or_else(|| conflict("Source admission missing."))?;
            if admission.state != State::Stopped || admission.revision != revision { return Err(conflict("Source stop evidence is not current.")); }
        }
        let prior: Option<(String,String)> = tx.query_row("SELECT record_json,peer_machine_id FROM task_handoffs WHERE handoff_id=?1", [&handoff.handoff_id], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
        if let Some((prior, peer)) = prior {
            if prior != json || peer != peer_machine_id { return Err(conflict("Handoff provenance is immutable.")); }
        } else {
            let count: i64 = tx.query_row("SELECT count(*) FROM task_handoffs WHERE local_attempt_id=?1", [local.as_str()], |r| r.get(0))?;
            if count >= 64 { return Err(conflict("This attempt has reached its handoff history bound.")); }
            tx.execute("INSERT INTO task_handoffs(handoff_id,local_attempt_id,source_server,source_attempt_id,destination_server,destination_attempt_id,record_json,created_ms,peer_machine_id,peer_recorded) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)", params![handoff.handoff_id, local.as_str(), handoff.source.server_id, handoff.source.association.attempt_id.as_str(), handoff.destination.server_id, handoff.destination.association.attempt_id.as_str(), json, handoff.created_ms, peer_machine_id, peer_recorded])?;
        }
    Ok(())
}
