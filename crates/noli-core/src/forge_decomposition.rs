//! Feature-specific decomposition bookkeeping. The approval engine owns authority.
//! All `_on` functions run inside its existing immediate transaction. None grants
//! permission from a caller-supplied digest or starts a provider request.
use noli_ui_api::*;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::{Core, CoreError, OperationId, Result};

fn changed(message: &str) -> CoreError { CoreError::conflict("forge_decomposition_changed", message) }

fn batch(parent: &ForgeMutationRecord) -> Result<&ForgeDecomposition> {
    let ForgeMutationPayload::Decompose { batch } = &parent.identity.payload else {
        return Err(changed("The parent is not a decomposition operation."));
    };
    batch.validate().map_err(|message| CoreError::InvalidInput(message.into()))?;
    if parent.identity.target.kind != ForgeResourceKind::Issue {
        return Err(changed("A decomposition requires an upstream parent issue."));
    }
    Ok(batch)
}

fn binding_on(conn: &Connection, parent: &ForgeMutationRecord, digest: &str, admitted: bool) -> Result<()> {
    let stored = crate::forge_mutations::load(conn, &parent.identity.operation_id)?
        .ok_or_else(|| changed("The decomposition parent is missing."))?;
    if stored.identity != parent.identity { return Err(changed("The decomposition parent changed.")); }
    let row: Option<(String, String, Option<i64>, bool)> = conn.query_row(
        "SELECT approval_digest,batch_json,admitted_ms,revoked FROM forge_decompositions WHERE operation_id=?1",
        [&parent.identity.operation_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).optional()?;
    let (actual, encoded, admitted_ms, revoked) = row.ok_or_else(|| changed("No approved decomposition binding exists."))?;
    if actual != digest || encoded != serde_json::to_string(batch(parent)?)? || revoked
        || (admitted && (admitted_ms.is_none() || !matches!(stored.state, ForgeMutationState::Dispatched | ForgeMutationState::Unknown))) {
        return Err(changed("The decomposition is unapproved, revoked, resolved or changed."));
    }
    Ok(())
}

/// Called alongside parent approval enrollment, before any approval or provider send.
pub(crate) fn enroll_on(conn: &Connection, parent: &ForgeMutationRecord, digest: &str) -> Result<()> {
    let batch = batch(parent)?;
    if parent.state != ForgeMutationState::Prepared || digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(changed("A prepared parent and exact approval digest are required."));
    }
    let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM forge_decompositions WHERE operation_id=?1)", [&parent.identity.operation_id], |row| row.get(0))?;
    if exists { return binding_on(conn, parent, digest, false); }
    conn.execute("INSERT INTO forge_decompositions(operation_id,approval_digest,batch_json) VALUES(?1,?2,?3)",
        params![parent.identity.operation_id, digest, serde_json::to_string(batch)?])?;
    for (ordinal, item) in batch.items.iter().enumerate() {
        for step in ["create", "link"] {
            conn.execute("INSERT INTO forge_decomposition_steps(parent_id,ordinal,item_id,step,operation_id) VALUES(?1,?2,?3,?4,?5)",
                params![parent.identity.operation_id, ordinal as i64, item.item_id, step, OperationId::generate().to_string()])?;
        }
    }
    Ok(())
}

/// Called only in the same transaction that consumes the exact parent approval.
/// Repeated activation is forbidden even if no network response was received.
pub(crate) fn activate_on(conn: &Connection, parent: &ForgeMutationRecord, digest: &str, now_ms: i64) -> Result<()> {
    binding_on(conn, parent, digest, false)?;
    let changed_rows = conn.execute("UPDATE forge_decompositions SET admitted_ms=?1 WHERE operation_id=?2 AND approval_digest=?3 AND admitted_ms IS NULL AND revoked=0",
        params![now_ms, parent.identity.operation_id, digest])?;
    if changed_rows != 1 { return Err(changed("The parent approval was already consumed.")); }
    Ok(())
}

pub(crate) fn revoke_on(conn: &Connection, parent_id: &str) -> Result<()> {
    conn.execute("UPDATE forge_decompositions SET revoked=1 WHERE operation_id=?1", [parent_id])?;
    Ok(())
}

fn step_id_on(conn: &Connection, parent_id: &str, ordinal: usize, step: ForgeDecompositionStep) -> Result<String> {
    Ok(conn.query_row("SELECT operation_id FROM forge_decomposition_steps WHERE parent_id=?1 AND ordinal=?2 AND step=?3",
        params![parent_id, ordinal as i64, step.as_str()], |row| row.get(0)).optional()?
        .ok_or_else(|| changed("The requested step is outside the approved ordered child list."))?)
}

fn child_on(conn: &Connection, parent: &ForgeMutationRecord, ordinal: usize) -> Result<ForgeResourceHandle> {
    let id = step_id_on(conn, &parent.identity.operation_id, ordinal, ForgeDecompositionStep::Create)?;
    let create = crate::forge_mutations::load(conn, &id)?.ok_or_else(|| changed("The child has not been created."))?;
    let Some(ForgeMutationEvidence::Issue { evidence: ForgeIssueWriteEvidence::Text { result, .. } }) = create.evidence else {
        return Err(changed("Parent linkage requires reconciled native creation evidence."));
    };
    if create.state != ForgeMutationState::Acknowledged || result.kind != ForgeResourceKind::Issue
        || result.origin != parent.identity.target.origin || result.account != parent.identity.target.account
        || result.repository != parent.identity.target.repository || result.same_resource(&parent.identity.target) {
        return Err(changed("The created child is not an acknowledged issue in the approved repository."));
    }
    result.validate_for(&parent.identity.context).map_err(|message| CoreError::InvalidInput(message.into()))?;
    Ok(result)
}

/// Builds no authority. This persists an exact step only within common authenticated
/// proposal preparation. Link targets come solely from the retained create receipt.
pub(crate) fn prepare_step_on(conn: &Connection, parent: &ForgeMutationRecord, digest: &str,
    ordinal: usize, step: ForgeDecompositionStep, proposed: &ForgeMutationIdentity, now_ms: i64) -> Result<ForgeMutationRecord> {
    binding_on(conn, parent, digest, false)?;
    let batch = batch(parent)?;
    let item = batch.items.get(ordinal).ok_or_else(|| changed("Unknown approved child index."))?;
    let id = step_id_on(conn, &parent.identity.operation_id, ordinal, step)?;
    let mut expected = parent.identity.clone();
    expected.operation_id = id;
    expected.command_id = format!("decomposition:{}:{ordinal}:{}", parent.identity.operation_id, step.as_str());
    expected.payload = ForgeMutationPayload::Issue { mutation: match step {
        ForgeDecompositionStep::Create => {
            proposed.target.validate_for(&parent.identity.context).map_err(|message| CoreError::InvalidInput(message.into()))?;
            if proposed.target.kind != ForgeResourceKind::Repository || proposed.target.repository != parent.identity.target.repository {
                return Err(changed("Child creation must target the approved native repository."));
            }
            expected.target = proposed.target.clone();
            expected.precondition = ForgeMutationPrecondition::Create;
            ForgeIssueMutation::Create { title: item.title.clone(), body: item.body.clone() }
        },
        ForgeDecompositionStep::Link => {
            if !matches!(&proposed.precondition, ForgeMutationPrecondition::UpdatedAt { value } if !value.is_empty()) {
                return Err(changed("Linkage requires a fresh native parent observation."));
            }
            expected.precondition = proposed.precondition.clone();
            ForgeIssueMutation::AddSubIssue { child: child_on(conn, parent, ordinal)? }
        },
    }};
    expected.payload_digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&expected.payload)?));
    if &expected != proposed { return Err(changed("A step cannot change the approved item, target, actor, owner or payload.")); }
    crate::forge_mutations::prepare_on(conn, &expected, now_ms)
}

/// Common final-send calls this after its live authority/expiry checks. The parent
/// consume and first step claim share that transaction and its final live fence.
pub(crate) fn claim_step_on(conn: &Connection, parent: &ForgeMutationRecord, digest: &str,
    ordinal: usize, step: ForgeDecompositionStep, expected: &ForgeMutationRecord, now_ms: i64) -> Result<ForgeMutationRecord> {
    binding_on(conn, parent, digest, true)?;
    if expected.state != ForgeMutationState::Prepared { return Err(changed("A sent or uncertain step cannot be replayed.")); }
    let prepared = prepare_step_on(conn, parent, digest, ordinal, step, &expected.identity, now_ms)?;
    if prepared != *expected { return Err(changed("The prepared decomposition step changed.")); }
    let revision = i64::try_from(expected.revision).ok().and_then(|value| value.checked_add(1))
        .ok_or_else(|| changed("The step revision is exhausted."))?;
    let count = conn.execute("UPDATE forge_mutations SET state='dispatched',revision=?1,updated_ms=?2 WHERE operation_id=?3 AND state='prepared' AND revision=?4 AND identity_json=?5",
        params![revision, now_ms, expected.identity.operation_id, revision - 1, serde_json::to_string(&expected.identity)?])?;
    if count != 1 { return Err(changed("Another sender already claimed the decomposition step.")); }
    crate::forge_mutations::load(conn, &expected.identity.operation_id)?.ok_or_else(|| changed("The claimed step disappeared."))
}

/// Derive the parent outcome only from persisted child outcomes. The common
/// caller holds its original-owner evidence-adoption fence through this transaction.
pub(crate) fn settle_on(conn: &Connection, parent: &ForgeMutationRecord, digest: &str, now_ms: i64) -> Result<ForgeMutationRecord> {
    let current = crate::forge_mutations::load(conn, &parent.identity.operation_id)?
        .ok_or_else(|| changed("The batch parent disappeared."))?;
    if current.identity != parent.identity { return Err(changed("The batch identity changed before evidence adoption.")); }
    if !matches!(current.state, ForgeMutationState::Dispatched | ForgeMutationState::Unknown) { return Ok(current); }
    let admission: Option<(bool, bool)> = conn.query_row(
        "SELECT d.admitted_ms IS NOT NULL,d.revoked OR json_extract(a.binding_json,'$.expires_ms')<=?3 FROM forge_decompositions d JOIN forge_approvals a USING(operation_id) WHERE d.operation_id=?1 AND d.approval_digest=?2",
        params![parent.identity.operation_id, digest, now_ms], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
    let Some((true, stopped)) = admission else { return Err(changed("The batch approval was not consumed.")); };
    let batch = batch(parent)?;
    let mut receipts = Vec::with_capacity(batch.items.len());
    let mut unknown = false;
    let mut failed = false;
    let mut pending = false;
    for (ordinal, item) in batch.items.iter().enumerate() {
        let create_id = step_id_on(conn, &parent.identity.operation_id, ordinal, ForgeDecompositionStep::Create)?;
        let link_id = step_id_on(conn, &parent.identity.operation_id, ordinal, ForgeDecompositionStep::Link)?;
        let create = crate::forge_mutations::load(conn, &create_id)?;
        let link = crate::forge_mutations::load(conn, &link_id)?;
        let create_state = create.as_ref().map(|record| record.state);
        let link_state = link.as_ref().map(|record| record.state);
        let create_failed = matches!(create_state, Some(ForgeMutationState::Failed | ForgeMutationState::Conflict));
        failed |= create_failed || matches!(link_state, Some(ForgeMutationState::Failed | ForgeMutationState::Conflict));
        unknown |= matches!(create_state, Some(ForgeMutationState::Dispatched | ForgeMutationState::Unknown))
            || matches!(link_state, Some(ForgeMutationState::Dispatched | ForgeMutationState::Unknown));
        pending |= matches!(create_state, None | Some(ForgeMutationState::Prepared))
            || (!create_failed && create_state == Some(ForgeMutationState::Acknowledged) && matches!(link_state, None | Some(ForgeMutationState::Prepared)));
        if create_state == Some(ForgeMutationState::Acknowledged) && link_state == Some(ForgeMutationState::Acknowledged) {
            let child = child_on(conn, parent, ordinal)?;
            if !matches!(link.as_ref().and_then(|record| record.evidence.as_ref()), Some(ForgeMutationEvidence::Issue { evidence: ForgeIssueWriteEvidence::SubIssue { child: linked } }) if linked.same_resource(&child)) {
                return Err(changed("An acknowledged link does not match its retained created child."));
            }
            receipts.push(ForgeDecompositionReceipt { item_id: item.item_id.clone(), create_operation_id: create_id, link_operation_id: link_id, child });
        }
    }
    if pending && !unknown && !stopped { return Ok(current); }
    let (state, evidence, detail) = if unknown {
        ("unknown", None, Some("At least one child step has an uncertain upstream outcome. Reconcile without replay."))
    } else if pending && stopped {
        ("conflict", None, Some("The batch was cancelled, revoked or expired before every step could send. Existing children and receipts were retained."))
    } else if failed {
        ("conflict", None, Some("At least one child creation or parent linkage failed. Inspect each item; successful children were retained."))
    } else if receipts.len() == batch.items.len() {
        ("acknowledged", Some(serde_json::to_string(&ForgeMutationEvidence::Decomposition { items: receipts })?), None)
    } else { return Err(changed("The batch has no complete acknowledged outcome.")); };
    conn.execute("UPDATE forge_mutations SET state=?1,revision=revision+1,updated_ms=?2,evidence_json=?3,detail=?4 WHERE operation_id=?5 AND revision=?6",
        params![state, now_ms, evidence, detail, parent.identity.operation_id, current.revision])?;
    crate::forge_mutations::load(conn, &parent.identity.operation_id)?.ok_or_else(|| changed("The settled batch disappeared."))
}

impl Core {
    /// Read-only durable mapping. Callers must authenticate the parent before exposing it.
    pub fn forge_decomposition_steps(&self, parent_id: &str) -> Result<Vec<ForgeDecompositionStepRecord>> {
        steps_on(&*self.read()?, parent_id)
    }
}

pub(crate) fn steps_on(conn: &Connection, parent_id: &str) -> Result<Vec<ForgeDecompositionStepRecord>> {
        let mut statement = conn.prepare_cached("SELECT ordinal,item_id,step,operation_id FROM forge_decomposition_steps WHERE parent_id=?1 ORDER BY ordinal,CASE step WHEN 'create' THEN 0 ELSE 1 END")?;
        let mut rows = statement.query([parent_id])?;
        let mut steps = Vec::new();
        while let Some(row) = rows.next()? {
            let ordinal: usize = row.get(0)?;
            let step = match row.get::<_, String>(2)?.as_str() {
                "create" => ForgeDecompositionStep::Create,
                "link" => ForgeDecompositionStep::Link,
                _ => return Err(CoreError::Corrupt("Invalid decomposition step.".into())),
            };
            let operation_id: String = row.get(3)?;
            let operation = crate::forge_mutations::load(conn, &operation_id)?;
            steps.push(ForgeDecompositionStepRecord { ordinal, item_id: row.get(1)?, step, operation_id, operation });
        }
        Ok(steps)
    }

