//! Durable slots prevent restarting an attempt from creating another comment.
//! Approval and transport remain the common172 service, not this journal.
use noli_ui_api::*;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};
use crate::{Core, CoreError, Result};
use crate::projection::Collector;

pub fn publication_marker(id: &TaskAttemptId, kind: PublicationKind) -> Result<String> {
    if uuid::Uuid::parse_str(id.as_str()).is_err() {
        return Err(CoreError::InvalidInput("Invalid canonical attempt ID.".into()));
    }
    Ok(format!("<!-- noli-attempt:{}:{} -->", id.as_str(), kind_name(kind)))
}
fn kind_name(kind: PublicationKind) -> &'static str {
    match kind { PublicationKind::Progress => "progress", PublicationKind::Outcome => "outcome" }
}
fn policy_name(policy: ProgressPolicy) -> &'static str {
    match policy { ProgressPolicy::Off => "off", ProgressPolicy::Ask => "ask", ProgressPolicy::ScopedGrant => "scoped_grant" }
}
fn status_name(status: PublicationStatus) -> Result<&'static str> {
    use PublicationStatus::*;
    Ok(match status {
        AwaitingApproval => "awaiting_approval", Denied => "denied", Pending => "pending",
        Published => "published", ReconciliationRequired => "reconciliation_required", Conflict => "conflict",
        Off | Unchanged => return Err(CoreError::InvalidInput("Transient publication status cannot be persisted.".into())),
    })
}
fn conflict(message: &str) -> CoreError { CoreError::conflict("task_publication", message) }
fn digest(body: &str) -> String { format!("{:x}", Sha256::digest(body.as_bytes())) }
fn json<T: serde::de::DeserializeOwned>(value: String, col: usize) -> rusqlite::Result<T> {
    serde_json::from_str(&value).map_err(|e| rusqlite::Error::FromSqlConversionFailure(col, rusqlite::types::Type::Text, Box::new(e)))
}
macro_rules! select_publication {
    ($suffix:literal) => { concat!("SELECT association_json,kind,revision,event_revision,status,desired_body,desired_digest,published_body,comment_json,author_id,command_id,operation_id,updated_ms,admission_revision FROM task_publications ", $suffix) };
}
fn decode(row: &rusqlite::Row<'_>) -> rusqlite::Result<TaskPublication> {
    let kind = match row.get::<_, String>(1)?.as_str() { "progress" => PublicationKind::Progress, "outcome" => PublicationKind::Outcome, _ => return Err(rusqlite::Error::InvalidQuery) };
    let status = match row.get::<_, String>(4)?.as_str() {
        "awaiting_approval" => PublicationStatus::AwaitingApproval, "denied" => PublicationStatus::Denied,
        "pending" => PublicationStatus::Pending, "published" => PublicationStatus::Published,
        "reconciliation_required" => PublicationStatus::ReconciliationRequired, "conflict" => PublicationStatus::Conflict,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(TaskPublication { association: json(row.get(0)?, 0)?, kind, revision: row.get(2)?, event_revision: row.get(3)?, status,
        desired_body: row.get(5)?, desired_digest: row.get(6)?, published_body: row.get(7)?,
        comment: row.get::<_, Option<String>>(8)?.map(|value| json(value, 8)).transpose()?, author_id: row.get(9)?,
        command_id: row.get(10)?, operation_id: row.get(11)?, updated_ms: row.get(12)?, admission_revision: row.get(13)? })
}
fn load(conn: &Connection, id: &TaskAttemptId, kind: PublicationKind) -> Result<Option<TaskPublication>> {
    Ok(conn.prepare_cached(select_publication!("WHERE attempt_id=?1 AND kind=?2"))?.query_row(params![id.as_str(), kind_name(kind)], decode).optional()?)
}
fn policy(conn: &Connection, id: &TaskAttemptId) -> Result<TaskProgressPolicy> {
    let value = conn.query_row("SELECT policy,revision FROM task_progress_policy WHERE attempt_id=?1", [id.as_str()], |row| {
        let policy = match row.get::<_, String>(0)?.as_str() {
            "off" => ProgressPolicy::Off, "ask" => ProgressPolicy::Ask, "scoped_grant" => ProgressPolicy::ScopedGrant,
            _ => return Err(rusqlite::Error::InvalidQuery),
        };
        Ok(TaskProgressPolicy { attempt_id: id.clone(), policy, revision: row.get(1)? })
    }).optional()?;
    Ok(value.unwrap_or(TaskProgressPolicy { attempt_id: id.clone(), policy: ProgressPolicy::Ask, revision: 0 }))
}
fn assert_association(conn: &Connection, association: &TaskAssociation) -> Result<TaskAttempt> {
    let encoded: String = conn.query_row("SELECT record_json FROM task_attempts WHERE attempt_id=?1", [association.attempt_id.as_str()], |row| row.get(0)).optional()?.ok_or_else(|| conflict("Unknown task attempt."))?;
    let attempt: TaskAttempt = serde_json::from_str(&encoded)?;
    if attempt.association != *association {
        return Err(conflict("Attempt account, origin, target or owning thread changed."));
    }
    Ok(attempt)
}
fn assert_active_association(conn: &Connection, association: &TaskAssociation) -> Result<()> {
    let attempt = assert_association(conn, association)?;
    if attempt.phase != TaskSagaPhase::Active { return Err(conflict("Attempt is not active.")); }
    Ok(())
}
fn assert_admission(conn: &Connection, id: &TaskAttemptId, revision: u64) -> Result<()> {
    let current: bool = conn.query_row("SELECT state='active' AND revision=?2 FROM task_admissions WHERE attempt_id=?1", params![id.as_str(), revision], |row| row.get(0)).optional()?.unwrap_or(false);
    if !current { return Err(conflict("Attempt admission changed or requires recovery.")); }
    Ok(())
}

fn matches_identity(slot: &TaskPublication, identity: &ForgeMutationIdentity) -> bool {
    let valid_body = match &identity.payload {
        ForgeMutationPayload::Issue { mutation: ForgeIssueMutation::Comment { body } } => slot.comment.is_none() && body == &slot.desired_body,
        ForgeMutationPayload::Issue { mutation: ForgeIssueMutation::EditOwnComment { comment, body, .. } } =>
            body == &slot.desired_body && slot.comment.as_ref().is_some_and(|prior| prior.same_resource(comment)),
        _ => false,
    };
    valid_body && identity.target.same_resource(&slot.association.issue)
        && identity.subject.thread_id() == Some(slot.association.thread_id.as_str())
        && identity.command_id == slot.command_id && identity.actor.account == slot.association.issue.account
        && identity.actor.origin == slot.association.issue.origin
}

/// Check new enrollment inside the common IMMEDIATE preparation transaction.
/// Receipt adoption stays separate: a real sent outcome can outlive Stop.
pub(crate) fn assert_prepare_in(tx: &rusqlite::Transaction<'_>, identity: &ForgeMutationIdentity) -> Result<()> {
    if !identity.command_id.starts_with("task-publication:") { return Ok(()); }
    let slot = tx.prepare_cached(select_publication!("WHERE command_id=?1"))?.query_row([&identity.command_id], decode).optional()?
        .ok_or_else(|| conflict("Publication command has no durable reservation."))?;
    assert_active_association(tx, &slot.association)?;
    assert_admission(tx, &slot.association.attempt_id, slot.admission_revision)?;
    if policy(tx, &slot.association.attempt_id)?.policy == ProgressPolicy::Off
        || !matches_identity(&slot, identity) || slot.desired_digest != digest(&slot.desired_body) {
        return Err(conflict("Publication policy, reserved target or body changed before enrollment."));
    }
    match (&slot.status, &slot.operation_id) {
        (PublicationStatus::AwaitingApproval, None) => {},
        (PublicationStatus::Pending, Some(operation)) => {
            let prior: Option<String> = tx.query_row("SELECT operation_id FROM forge_mutations WHERE command_id=?1", [&slot.command_id], |row| row.get(0)).optional()?;
            if prior.as_ref() != Some(operation) { return Err(conflict("Publication binding no longer names its command.")); }
            // The common prepare path still checks exact replay identity.
        },
        _ => return Err(conflict("Publication slot no longer permits approval enrollment.")),
    }
    Ok(())
}

/// Called by172 inside its existing IMMEDIATE claim transaction. No Core
/// re-entry, await or generic consumer predicate may split this check from send.
pub fn assert_send_in(tx: &rusqlite::Transaction<'_>, operation: &ForgeMutationRecord, authorization: &ForgeDispatchAuthorization) -> Result<()> {
    if !operation.identity.command_id.starts_with("task-publication:") { return Ok(()); }
    let publication = tx.prepare_cached(select_publication!("WHERE operation_id=?1"))?.query_row([&operation.identity.operation_id], decode).optional()?
        .ok_or_else(|| conflict("Publication is not bound to its durable slot."))?;
    assert_active_association(tx, &publication.association)?;
    assert_admission(tx, &publication.association.attempt_id, publication.admission_revision)?;
    let policy = policy(tx, &publication.association.attempt_id)?.policy;
    if publication.status != PublicationStatus::Pending || policy == ProgressPolicy::Off
        || operation.identity.command_id != publication.command_id
        || !operation.identity.target.same_resource(&publication.association.issue)
        || matches!(authorization, ForgeDispatchAuthorization::Grant { .. }) && policy != ProgressPolicy::ScopedGrant {
        return Err(conflict("Publication policy, exact target, slot or authorization changed before send."));
    }
    Ok(())
}

/// A durable reservation is returned even after denial or an uncertain receipt.
/// A changed event cannot silently replace an outstanding operation. A slot
/// whose operation is known unsent (cancelled while Prepared, including when
/// its native owner or approval deadline is gone) is `Replaced` by a fresh one.
#[derive(Debug, PartialEq, Eq)]
pub enum PublicationAdmission {
    Off, Unchanged, Reserved(TaskPublication), Existing(TaskPublication),
    /// `cancelled` names the operation this reservation cancelled, so its
    /// approval projection can be republished.
    Replaced { slot: TaskPublication, cancelled: Option<String> },
}

impl Core {
    pub fn task_progress_policy(&self, id: &TaskAttemptId) -> Result<TaskProgressPolicy> {
        if self.task_attempt(id)?.is_none() { return Err(conflict("Unknown task attempt.")); }
        policy(&*self.read()?, id)
    }
    /// The authenticated runtime owns who may change policy. ScopedGrant is a
    /// preference to use common172 grants, not itself an authorization grant.
    pub fn task_progress_set_policy(&self, association: &TaskAssociation, expected: u64, next: ProgressPolicy) -> Result<TaskProgressPolicy> {
        let mut conn = self.conn(); let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        assert_active_association(&tx, association)?;
        let prior = policy(&tx, &association.attempt_id)?;
        if prior.revision != expected { return Err(conflict("Progress policy changed. Reload it.")); }
        let revision = expected.checked_add(1).filter(|v| *v <= i64::MAX as u64).ok_or_else(|| conflict("Policy revision exhausted."))?;
        tx.execute("INSERT INTO task_progress_policy(attempt_id,policy,revision) VALUES(?1,?2,?3) ON CONFLICT(attempt_id) DO UPDATE SET policy=excluded.policy,revision=excluded.revision", params![association.attempt_id.as_str(), policy_name(next), revision])?;
        let mut out = Collector::default();
        out.touch_thread(&crate::ThreadId::new(&association.thread_id));
        self.commit(tx, out, crate::store::now_ms())?;
        Ok(TaskProgressPolicy { attempt_id: association.attempt_id.clone(), policy: next, revision })
    }
    pub fn task_publication_status(&self, id: &TaskAttemptId, kind: PublicationKind) -> Result<Option<TaskPublication>> {
        load(&*self.read()?, id, kind)
    }
    /// Reattach a receipt lost between common preparation and slot binding.
    pub fn task_publication_operation(&self, publication: &TaskPublication) -> Result<Option<ForgeMutationRecord>> {
        let id: Option<String> = self.read()?.query_row("SELECT operation_id FROM forge_mutations WHERE command_id=?1", [&publication.command_id], |row| row.get(0)).optional()?;
        id.map(|id| self.forge_mutation(&id)).transpose().map(Option::flatten)
    }
    pub fn task_publication_for_operation(&self, operation_id: &str) -> Result<Option<TaskPublication>> {
        Ok(self.read()?.prepare_cached(select_publication!("WHERE operation_id=?1"))?.query_row([operation_id], decode).optional()?)
    }
    /// Common172 receipt events can settle a slot after restart without a live
    /// agent, new credentials or another provider mutation. Evidence is the
    /// actual durable175 reconciliation receipt, not a fabricated observation.
    pub fn task_publication_apply_receipt(&self, operation: &ForgeMutationRecord, now_ms: i64) -> Result<Option<TaskPublication>> {
        if !operation.identity.command_id.starts_with("task-publication:") { return Ok(None); }
        if self.forge_mutation(&operation.identity.operation_id)?.as_ref() != Some(operation) {
            return Err(conflict("Publication receipt is not the current durable journal revision."));
        }
        let mut slot = match self.task_publication_for_operation(&operation.identity.operation_id)? {
            Some(slot) => slot,
            None => {
                let prior = self.conn().prepare_cached(select_publication!("WHERE command_id=?1"))?
                    .query_row([&operation.identity.command_id], decode).optional()?;
                let Some(prior) = prior else { return Ok(None); };
                self.task_publication_bind(&prior, operation, now_ms)?
            },
        };
        if matches!(slot.status, PublicationStatus::Published | PublicationStatus::Denied | PublicationStatus::Conflict) { return Ok(Some(slot)); }
        if operation.state == ForgeMutationState::Acknowledged {
            let next = match &operation.evidence {
                Some(ForgeMutationEvidence::Issue { evidence: ForgeIssueWriteEvidence::Text { result, author_id, marker, .. } }) =>
                    self.acknowledge_publication(&slot, operation, result, author_id, &format!("{}\n\n{}", slot.desired_body, marker), now_ms)?,
                Some(ForgeMutationEvidence::Issue { evidence: ForgeIssueWriteEvidence::CommentEdit { comment, body, author_id } }) =>
                    self.acknowledge_publication(&slot, operation, comment, author_id, body, now_ms)?,
                _ => return Err(conflict("Attempt receipt is not a reconciled comment operation.")),
            };
            return Ok(Some(next));
        }
        let next = match operation.state {
            ForgeMutationState::Prepared => match self.forge_approval(&operation.identity.operation_id)? {
                Some(approval) if approval.state == ForgeApprovalState::Denied => Some(PublicationStatus::Denied),
                Some(approval) if matches!(approval.state, ForgeApprovalState::Cancelled | ForgeApprovalState::Revoked)
                    || approval.binding.expires_ms <= now_ms => Some(PublicationStatus::Conflict),
                _ => None,
            },
            ForgeMutationState::Unknown => Some(PublicationStatus::ReconciliationRequired),
            ForgeMutationState::Failed | ForgeMutationState::Conflict => Some(PublicationStatus::Conflict),
            ForgeMutationState::Dispatched | ForgeMutationState::Acknowledged => None,
        };
        if let Some(next) = next.filter(|next| *next != slot.status) {
            slot = self.publication_update(&slot, next, slot.operation_id.as_deref(), None, None, None, now_ms)?;
        }
        Ok(Some(slot))
    }
    /// Called only for an observed changed event. Body is rendered from typed
    /// runtime state, never from a model-supplied publication instruction.
    pub fn task_publication_reserve(&self, association: &TaskAssociation, admission_revision: u64,
        kind: PublicationKind, event_revision: u64, body: &str, now_ms: i64) -> Result<PublicationAdmission> {
        let marker = publication_marker(&association.attempt_id, kind)?;
        if body.len() > 64 * 1024 || !body.ends_with(&marker) || body.matches("noli-attempt:").count() != 1 || body.contains("noli-op:")
            || body.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
            return Err(CoreError::InvalidInput("Invalid bounded attempt publication body.".into()));
        }
        if event_revision > i64::MAX as u64 { return Err(conflict("Event revision exhausted.")); }
        let mut conn = self.conn(); let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        assert_active_association(&tx, association)?;
        assert_admission(&tx, &association.attempt_id, admission_revision)?;
        if policy(&tx, &association.attempt_id)?.policy == ProgressPolicy::Off { return Ok(PublicationAdmission::Off); }
        let prior = load(&tx, &association.attempt_id, kind)?;
        let mut replaced = None;
        if let Some(prior) = &prior {
            if prior.association != *association { return Err(conflict("Publication belongs to a different captured target.")); }
            if event_revision < prior.event_revision { return Err(conflict("Stale progress event.")); }
            // The slot's actual operation, bound or not. Cancelling it here commits
            // with the replacement, so no pass can observe one without the other.
            let operation: Option<String> = tx.query_row("SELECT operation_id FROM forge_mutations WHERE command_id=?1", [&prior.command_id], |row| row.get(0)).optional()?;
            if let Some(operation) = operation {
                replaced = crate::forge_approvals::retire_unsent_on(&tx, &operation, now_ms)?
                    .map(|cancelled_now| cancelled_now.then_some(operation));
            }
            if replaced.is_none() && prior.desired_body == body {
                return Ok(if prior.status == PublicationStatus::Published { PublicationAdmission::Unchanged } else { PublicationAdmission::Existing(prior.clone()) });
            }
            if event_revision == prior.event_revision && prior.desired_body != body { return Err(conflict("One event revision cannot name different publication content.")); }
            if replaced.is_none() && !matches!(prior.status, PublicationStatus::Published | PublicationStatus::Denied) {
                return Ok(PublicationAdmission::Existing(prior.clone()));
            }
            // A denied or cancelled-before-dispatch creation is known not to have
            // sent. A published creation can only be replaced by editing its exact
            // upstream comment.
        }
        let revision = prior.as_ref().map_or(Some(0), |p| p.revision.checked_add(1)).filter(|r| *r <= i64::MAX as u64).ok_or_else(|| conflict("Publication revision exhausted."))?;
        let command = format!("task-publication:{}:{}:{}", association.attempt_id.as_str(), kind_name(kind), revision);
        tx.execute("INSERT INTO task_publications(attempt_id,kind,association_json,revision,event_revision,status,desired_body,desired_digest,command_id,updated_ms,admission_revision) VALUES(?1,?2,?3,?4,?5,'awaiting_approval',?6,?7,?8,?9,?10) ON CONFLICT(attempt_id,kind) DO UPDATE SET revision=excluded.revision,event_revision=excluded.event_revision,status=excluded.status,desired_body=excluded.desired_body,desired_digest=excluded.desired_digest,command_id=excluded.command_id,operation_id=NULL,updated_ms=excluded.updated_ms,admission_revision=excluded.admission_revision", params![association.attempt_id.as_str(), kind_name(kind), serde_json::to_string(association)?, revision, event_revision, body, digest(body), command, now_ms, admission_revision])?;
        let record = load(&tx, &association.attempt_id, kind)?.ok_or_else(|| CoreError::Corrupt("Reserved publication disappeared.".into()))?;
        let mut out = Collector::default();
        out.touch_thread(&crate::ThreadId::new(&association.thread_id));
        self.commit(tx, out, now_ms)?;
        Ok(match replaced {
            Some(cancelled) => PublicationAdmission::Replaced { slot: record, cancelled },
            None => PublicationAdmission::Reserved(record),
        })
    }
    /// Bind the actual common journal operation before any approval/send. A crash
    /// before this CAS recovers by the original durable command_id.
    pub fn task_publication_bind(&self, expected: &TaskPublication, operation: &ForgeMutationRecord, now_ms: i64) -> Result<TaskPublication> {
        let identity = &operation.identity;
        if !matches_identity(expected, identity)
            || self.forge_mutation(&identity.operation_id)?.as_ref() != Some(operation) {
            return Err(conflict("Prepared comment is not the actual reserved attempt operation."));
        }
        self.publication_update(expected, PublicationStatus::Pending, Some(&identity.operation_id), None, None, None, now_ms)
    }
    /// Denial is recorded only for a common approval that never dispatched.
    pub fn task_publication_denied(&self, expected: &TaskPublication, now_ms: i64) -> Result<TaskPublication> {
        if !matches!(expected.status, PublicationStatus::AwaitingApproval | PublicationStatus::Pending) {
            return Err(conflict("Only an unsent approval may become denied."));
        }
        self.publication_update(expected, PublicationStatus::Denied, expected.operation_id.as_deref(), None, None, None, now_ms)
    }
    pub fn task_publication_uncertain(&self, expected: &TaskPublication, conflict_observed: bool, now_ms: i64) -> Result<TaskPublication> {
        self.publication_update(expected, if conflict_observed { PublicationStatus::Conflict } else { PublicationStatus::ReconciliationRequired }, expected.operation_id.as_deref(), None, None, None, now_ms)
    }
    /// Adoption requires175's complete marker scan and172 journal acknowledgment.
    pub fn task_publication_acknowledged(&self, expected: &TaskPublication, operation: &ForgeMutationRecord,
        observed: &ForgeIssueCommentObservation, now_ms: i64) -> Result<TaskPublication> {
        self.acknowledge_publication(expected, operation, &observed.handle, &observed.author_id, &observed.body, now_ms)
    }
    fn acknowledge_publication(&self, expected: &TaskPublication, operation: &ForgeMutationRecord,
        comment: &ForgeResourceHandle, author_id: &str, observed_body: &str, now_ms: i64) -> Result<TaskPublication> {
        let valid_evidence = match &operation.evidence {
            Some(ForgeMutationEvidence::Issue { evidence: ForgeIssueWriteEvidence::Text { result, author_id: author, marker, .. } }) =>
                result.same_resource(comment) && author == author_id && observed_body == format!("{}\n\n{}", expected.desired_body, marker)
                    && marker == &format!("<!-- noli-op:{}:{} -->", operation.identity.operation_id, operation.identity.payload_digest),
            Some(ForgeMutationEvidence::Issue { evidence: ForgeIssueWriteEvidence::CommentEdit { comment: result, body, author_id: author } }) =>
                result.same_resource(comment) && author == author_id && body == &expected.desired_body && observed_body == body,
            _ => false,
        };
        if !valid_evidence || operation.state != ForgeMutationState::Acknowledged
            || expected.operation_id.as_deref() != Some(operation.identity.operation_id.as_str())
            || self.forge_mutation(&operation.identity.operation_id)?.as_ref() != Some(operation)
            || comment.kind != ForgeResourceKind::Comment || comment.account != expected.association.issue.account
            || comment.origin != expected.association.issue.origin || comment.repository != expected.association.issue.repository
            || author_id != operation.identity.actor.user_id || expected.comment.as_ref().is_some_and(|prior| !prior.same_resource(comment))
            || expected.author_id.as_deref().is_some_and(|prior| prior != author_id) {
            return Err(conflict("Reconciled comment lacks the exact journal evidence, target or author."));
        }
        self.publication_update(expected, PublicationStatus::Published, expected.operation_id.as_deref(), Some(comment), Some(author_id), Some(observed_body), now_ms)
    }
    fn publication_update(&self, expected: &TaskPublication, next: PublicationStatus, operation: Option<&str>, comment: Option<&ForgeResourceHandle>, author: Option<&str>, observed_body: Option<&str>, now_ms: i64) -> Result<TaskPublication> {
        let revision = expected.revision.checked_add(1).filter(|r| *r <= i64::MAX as u64).ok_or_else(|| conflict("Publication revision exhausted."))?;
        let mut conn = self.conn(); let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        assert_association(&tx, &expected.association)?;
        if load(&tx, &expected.association.attempt_id, expected.kind)?.as_ref() != Some(expected) { return Err(conflict("Publication changed. Reload its durable slot.")); }
        if next == PublicationStatus::Denied {
            let id = operation.ok_or_else(|| conflict("Denial requires an actual prepared approval."))?;
            let unsent_denial: bool = tx.query_row("SELECT m.state='prepared' AND a.state='denied' FROM forge_mutations m JOIN forge_approvals a USING(operation_id) WHERE m.operation_id=?1", [id], |row| row.get(0)).optional()?.unwrap_or(false);
            if !unsent_denial { return Err(conflict("Dispatched or unconfirmed operations cannot be treated as denied.")); }
        }
        tx.execute("UPDATE task_publications SET revision=?3,status=?4,operation_id=?5,comment_json=coalesce(?6,comment_json),author_id=coalesce(?7,author_id),published_body=coalesce(?9,published_body),updated_ms=?8 WHERE attempt_id=?1 AND kind=?2", params![expected.association.attempt_id.as_str(), kind_name(expected.kind), revision, status_name(next)?, operation, comment.map(serde_json::to_string).transpose()?, author, now_ms, observed_body])?;
        let record = load(&tx, &expected.association.attempt_id, expected.kind)?.ok_or_else(|| CoreError::Corrupt("Updated publication disappeared.".into()))?;
        let mut out = Collector::default();
        out.touch_thread(&crate::ThreadId::new(&expected.association.thread_id));
        self.commit(tx, out, now_ms)?;
        Ok(record)
    }
}

#[cfg(test)]
#[path = "task_progress_tests.rs"]
mod tests;
