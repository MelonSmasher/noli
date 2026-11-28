//! Domain records serialize with179 admissions in the same SQLite transaction.
//! Observations are never authority and a stopped domain can never reopen.
use crate::{Core, CoreError};
use noli_ui_api::{ForgeRepositoryRef, TaskAdmission, TaskAssociation, TaskAttemptId,
    TaskAttemptRole, TaskCoordinatedAttempt, TaskCoordinationDomain, TaskCoordinationObservation,
    TaskCoordinationStatus, TaskCoordinatorSelection, TaskDomainTransition};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

type Result<T, E = CoreError> = std::result::Result<T, E>;
fn conflict(message: &str) -> CoreError { CoreError::conflict("task_coordination", message) }
pub fn repository_key(repository: &ForgeRepositoryRef) -> Result<String> {
    if repository.origin.0.is_empty() || repository.origin.0.len() > 4096
        || repository.id.provider_id().is_empty() || repository.id.provider_id().len() > 256 {
        return Err(CoreError::InvalidInput("Invalid stable repository identity.".into()));
    }
    // GitHub node aliases do not create another admission namespace.
    Ok(serde_json::to_string(&(&repository.origin, repository.id.provider(), repository.id.provider_id()))?)
}
pub fn validate_selection(selection: &TaskCoordinatorSelection) -> Result<()> {
    if uuid::Uuid::parse_str(&selection.domain_id).is_err()
        || selection.coordinator_id.len() != 64
        || !selection.coordinator_id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || selection.name.trim() != selection.name || selection.name.is_empty() || selection.name.len() > 80
        || selection.name.chars().any(char::is_control) {
        return Err(CoreError::InvalidInput("Choose a named domain on a paired machine.".into()));
    }
    Ok(())
}
fn load(conn: &Connection, id: &str) -> Result<Option<TaskCoordinationDomain>> {
    let json: Option<String> = conn.query_row("SELECT record_json FROM task_coordination_domains WHERE domain_id=?1", [id], |row| row.get(0)).optional()?;
    json.map(|value| serde_json::from_str(&value).map_err(CoreError::from)).transpose()
}
fn require(conn: &Connection, repository: &ForgeRepositoryRef, selection: &TaskCoordinatorSelection) -> Result<TaskCoordinationDomain> {
    validate_selection(selection)?;
    let domain = load(conn, &selection.domain_id)?.ok_or_else(|| conflict("This coordinator does not own the selected domain."))?;
    if domain.selection != *selection || repository_key(&domain.repository)? != repository_key(repository)? {
        return Err(conflict("Repository or domain provenance changed. Reload coordination settings."));
    }
    Ok(domain)
}

fn delegated(conn: &Connection, id: &TaskAttemptId) -> Result<Option<TaskCoordinatedAttempt>> {
    let row: Option<(String, String, String, String)> = conn.query_row(
        "SELECT association_json,domain_id,controller_id,coordinator_id FROM task_admission_delegations WHERE attempt_id=?1",
        [id.as_str()], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional()?;
    let Some((json,domain_id,controller_id,coordinator_id)) = row else { return Ok(None); };
    let admission = crate::task_admission::load(conn, id)?.ok_or_else(|| CoreError::Corrupt("Delegated admission is missing.".into()))?;
    Ok(Some(TaskCoordinatedAttempt { domain_id,controller_id,coordinator_id,association: serde_json::from_str(&json)?,admission }))
}

fn status_in(conn: &Connection, repository: &ForgeRepositoryRef, selection: &TaskCoordinatorSelection) -> Result<TaskCoordinationStatus> {
    let domain = require(conn, repository, selection)?;
    let id: Option<String> = conn.query_row(
        "SELECT d.attempt_id FROM task_admission_delegations d JOIN task_admissions a USING(attempt_id) WHERE d.domain_id=?1 AND d.coordinator_id=?2 AND a.role='writer' AND a.state IN ('reserved','active','stopping','recovery_required') LIMIT 1",
        params![selection.domain_id,selection.coordinator_id], |row| row.get(0)).optional()?;
    let writer = id.map(|id| delegated(conn, &TaskAttemptId(id))).transpose()?.flatten();
    Ok(TaskCoordinationStatus { domain, writer })
}

impl Core {
    pub fn task_coordination_remember(&self, repository: &ForgeRepositoryRef, selection: &TaskCoordinatorSelection) -> Result<()> {
        validate_selection(selection)?;
        let key = repository_key(repository)?;
        let json = serde_json::to_string(selection)?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior: Option<(String, String)> = tx.query_row("SELECT repository_key,selection_json FROM task_coordination_known WHERE domain_id=?1", [&selection.domain_id], |row| Ok((row.get(0)?,row.get(1)?))).optional()?;
        if let Some(prior) = prior {
            if prior != (key, json) { return Err(conflict("A known domain cannot change repository, coordinator or name.")); }
        } else {
            tx.execute("INSERT INTO task_coordination_known(domain_id,repository_key,selection_json) VALUES(?1,?2,?3)", params![selection.domain_id,key,json])?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn task_coordination_replay(&self, selection: &TaskCoordinatorSelection, request_json: &str) -> Result<Option<TaskCoordinationDomain>> {
        let conn = self.read()?;
        let Some(domain) = load(&conn, &selection.domain_id)? else { return Ok(None); };
        let captured: String = conn.query_row("SELECT request_json FROM task_coordination_domains WHERE domain_id=?1", [&selection.domain_id], |row| row.get(0))?;
        if captured != request_json { return Err(conflict("This creation request already names a different domain.")); }
        Ok(Some(domain))
    }

    pub fn task_coordination_binding(&self, id: &TaskAttemptId) -> Result<Option<noli_ui_api::TaskCoordinationBinding>> {
        let value: Option<String> = self.read()?.query_row("SELECT record_json FROM task_coordination_bindings WHERE attempt_id=?1", [id.as_str()], |row| row.get(0)).optional()?;
        value.map(|json| serde_json::from_str(&json).map_err(CoreError::from)).transpose()
    }

    pub fn task_coordination_bind(&self, binding: &noli_ui_api::TaskCoordinationBinding) -> Result<noli_ui_api::TaskCoordinationBinding> {
        validate_selection(&binding.selection)?;
        let json = serde_json::to_string(binding)?;
        if json.len() > 65536 { return Err(CoreError::InvalidInput("Coordination binding exceeds 64 KiB.".into())); }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior: Option<String> = tx.query_row("SELECT record_json FROM task_coordination_bindings WHERE attempt_id=?1", [binding.association.attempt_id.as_str()], |row| row.get(0)).optional()?;
        if let Some(prior) = prior {
            let prior: noli_ui_api::TaskCoordinationBinding = serde_json::from_str(&prior)?;
            if prior.selection != binding.selection || prior.controller_id != binding.controller_id
                || !prior.association.same_attempt(&binding.association) { return Err(conflict("This attempt already belongs to another coordination domain. Reconcile or stop it before starting another.")); }
            return Ok(prior);
        }
        tx.execute("INSERT INTO task_coordination_bindings(attempt_id,repository_key,selection_json,record_json) VALUES(?1,?2,?3,?4)", params![binding.association.attempt_id.as_str(),repository_key(&binding.association.issue.repository_ref())?,serde_json::to_string(&binding.selection)?,json])?;
        tx.commit()?;
        Ok(binding.clone())
    }

    pub fn task_coordination_bound_domains(&self, repository: &ForgeRepositoryRef) -> Result<Vec<TaskCoordinatorSelection>> {
        let conn = self.read()?;
        let mut statement = conn.prepare_cached("SELECT selection_json FROM task_coordination_bindings WHERE repository_key=?1 UNION SELECT selection_json FROM task_coordination_known WHERE repository_key=?1 LIMIT 65")?;
        let rows = statement.query_map([repository_key(repository)?], |row| row.get::<_, String>(0))?;
        let mut selections = Vec::new();
        for row in rows { selections.push(serde_json::from_str(&row?)?); }
        if selections.len() > 64 { return Err(conflict("Too many bound domains to display safely.")); }
        Ok(selections)
    }
    pub fn task_coordination_status(&self, repository: &ForgeRepositoryRef, selection: &TaskCoordinatorSelection) -> Result<TaskCoordinationStatus> {
        status_in(&*self.read()?, repository, selection)
    }

    pub fn task_coordination_admit(&self, repository: &ForgeRepositoryRef, selection: &TaskCoordinatorSelection, association: &TaskAssociation, controller: &str, now_ms: i64) -> Result<TaskCoordinatedAttempt> {
        if repository_key(repository)? != repository_key(&association.issue.repository_ref())? {
            return Err(conflict("The attempt belongs to another repository."));
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let domain = require(&tx, repository, selection)?;
        if domain.stopped_ms.is_some() { return Err(conflict("This domain has stopped admissions. It cannot be reopened.")); }
        let admission = crate::task_admission::reserve_delegated_in(&tx, association, &selection.domain_id, controller, &selection.coordinator_id, TaskAttemptRole::Writer, now_ms)?;
        if !admission.state.holds_slot() { return Err(conflict("This attempt already stopped. Start a new linked attempt.")); }
        tx.commit()?;
        Ok(TaskCoordinatedAttempt { domain_id: selection.domain_id.clone(), coordinator_id: selection.coordinator_id.clone(), controller_id: controller.into(), association: association.clone(), admission })
    }

    pub fn task_coordination_attempt(&self, id: &TaskAttemptId) -> Result<Option<TaskCoordinatedAttempt>> {
        delegated(&*self.read()?, id)
    }

    /// Only the authenticated runtime path may supply the controller's observation.
    /// A UI acknowledgement, timeout, or lost Mesh session cannot free this slot.
    pub fn task_coordination_confirm_stop(&self, expected: &TaskCoordinatedAttempt, stopped: &TaskAdmission, association: &TaskAssociation, now_ms: i64) -> Result<TaskCoordinatedAttempt> {
        if stopped.state.holds_slot() || stopped.attempt_id != expected.association.attempt_id || !association.same_attempt(&expected.association) {
            return Err(conflict("The owning runtime has not verified this exact attempt stopped."));
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = delegated(&tx, &expected.association.attempt_id)?.ok_or_else(|| conflict("Unknown delegated attempt."))?;
        if current != *expected { return Err(conflict("Delegated attempt changed while its stop was checked.")); }
        let admission = crate::task_admission::confirm_delegated_stop_in(&tx, &expected.association.attempt_id, expected.admission.revision, now_ms)?;
        tx.commit()?;
        Ok(TaskCoordinatedAttempt { admission, ..current })
    }

    /// The runtime supplies an authenticated predecessor observation for takeover.
    /// A caller-supplied stop receipt is never accepted by the RPC handler.
    pub fn task_coordination_create(&self, domain: &TaskCoordinationDomain, request_json: &str, verified: Option<&TaskCoordinationStatus>) -> Result<TaskCoordinationDomain> {
        validate_selection(&domain.selection)?;
        let key = repository_key(&domain.repository)?;
        if domain.revision != 1 || domain.stopped_ms.is_some() || request_json.len() > 16384 {
            return Err(CoreError::InvalidInput("Invalid new coordination domain.".into()));
        }
        match (&domain.predecessor, domain.transition) {
            (None, TaskDomainTransition::Initial) => {},
            (Some(prior), TaskDomainTransition::Separate) if prior.domain_id != domain.selection.domain_id => { validate_selection(prior)?; },
            (Some(prior), TaskDomainTransition::VerifiedStop) if verified.is_some_and(|status|
                status.domain.selection == *prior && status.domain.repository == domain.repository
                && status.domain.stopped_ms.is_some() && status.writer.is_none()) => {},
            _ => return Err(conflict("Takeover requires a verified admission stop and no outstanding writer. Otherwise create a separate domain.")),
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(prior) = load(&tx, &domain.selection.domain_id)? {
            let captured: String = tx.query_row("SELECT request_json FROM task_coordination_domains WHERE domain_id=?1", [&domain.selection.domain_id], |row| row.get(0))?;
            if captured != request_json { return Err(conflict("This creation request already names a different domain.")); }
            return Ok(prior);
        }
        tx.execute("INSERT INTO task_coordination_domains(domain_id,repository_key,coordinator_id,request_json,record_json,revision,created_ms) VALUES(?1,?2,?3,?4,?5,1,?6)",
            params![domain.selection.domain_id,key,domain.selection.coordinator_id,request_json,serde_json::to_string(domain)?,domain.created_ms])?;
        tx.commit()?;
        Ok(domain.clone())
    }

    pub fn task_coordination_domain(&self, repository: &ForgeRepositoryRef, selection: &TaskCoordinatorSelection) -> Result<TaskCoordinationDomain> {
        require(&*self.read()?, repository, selection)
    }

    /// This closes admissions only. Previously admitted writers still hold their
    /// slots until their actual owning runtime reports a verified stop.
    pub fn task_coordination_stop(&self, repository: &ForgeRepositoryRef, selection: &TaskCoordinatorSelection, expected_revision: u64, now_ms: i64) -> Result<TaskCoordinationDomain> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut domain = require(&tx, repository, selection)?;
        if domain.stopped_ms.is_some() { return Ok(domain); }
        if domain.revision != expected_revision { return Err(conflict("Domain changed. Refresh before stopping admissions.")); }
        domain.revision = domain.revision.checked_add(1).filter(|revision| *revision <= i64::MAX as u64).ok_or_else(|| conflict("Domain revision exhausted."))?;
        domain.stopped_ms = Some(now_ms);
        tx.execute("UPDATE task_coordination_domains SET stopped_ms=?1,revision=?2,record_json=?3 WHERE domain_id=?4", params![now_ms,domain.revision,serde_json::to_string(&domain)?,selection.domain_id])?;
        tx.commit()?;
        Ok(domain)
    }

    pub fn task_coordination_domains(&self, repository: &ForgeRepositoryRef) -> Result<Vec<TaskCoordinationDomain>> {
        let conn = self.read()?;
        let mut statement = conn.prepare_cached("SELECT record_json FROM task_coordination_domains WHERE repository_key=?1 ORDER BY created_ms DESC,domain_id LIMIT 65")?;
        let values = statement.query_map([repository_key(repository)?], |row| row.get::<_, String>(0))?;
        let mut domains = Vec::new();
        for value in values { domains.push(serde_json::from_str(&value?)?); }
        if domains.len() > 64 { return Err(conflict("Too many coordination domains to display safely.")); }
        Ok(domains)
    }

    pub fn task_coordination_observe(&self, status: &TaskCoordinationStatus, now_ms: i64) -> Result<()> {
        validate_selection(&status.domain.selection)?;
        if status.writer.as_ref().is_some_and(|writer| writer.domain_id != status.domain.selection.domain_id
            || writer.coordinator_id != status.domain.selection.coordinator_id
            || writer.association.attempt_id != writer.admission.attempt_id) {
            return Err(CoreError::InvalidInput("Invalid coordinator writer provenance.".into()));
        }
        let encoded = serde_json::to_string(status)?;
        if encoded.len() > 128 * 1024 { return Err(CoreError::InvalidInput("Coordinator observation exceeds its byte bound.".into())); }
        self.conn().execute("INSERT INTO task_coordination_observations(domain_id,repository_key,coordinator_id,record_json,observed_ms) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(domain_id) DO UPDATE SET record_json=excluded.record_json,observed_ms=excluded.observed_ms WHERE task_coordination_observations.repository_key=excluded.repository_key AND task_coordination_observations.coordinator_id=excluded.coordinator_id",
            params![status.domain.selection.domain_id,repository_key(&status.domain.repository)?,status.domain.selection.coordinator_id,encoded,now_ms])?;
        Ok(())
    }

    pub fn task_coordination_observations(&self, repository: &ForgeRepositoryRef) -> Result<Vec<TaskCoordinationObservation>> {
        let conn = self.read()?;
        let mut statement = conn.prepare_cached("SELECT record_json,observed_ms FROM task_coordination_observations WHERE repository_key=?1 ORDER BY observed_ms DESC,domain_id LIMIT 65")?;
        let values = statement.query_map([repository_key(repository)?], |row| Ok((row.get::<_, String>(0)?,row.get::<_, i64>(1)?)))?;
        let mut observations = Vec::new();
        for value in values { let (json, observed_ms) = value?; observations.push(TaskCoordinationObservation { status: serde_json::from_str(&json)?, observed_ms, reachable: false }); }
        if observations.len() > 64 { return Err(conflict("Too many coordination domains to display safely.")); }
        Ok(observations)
    }
}

#[cfg(test)]
#[path = "task_coordination_tests.rs"]
mod tests;
