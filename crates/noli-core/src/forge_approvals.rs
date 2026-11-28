//! Durable write authority. Consumption and the journal dispatch claim share one immediate
//! transaction. Every admission samples its clock after acquiring the writer. Live fences
//! run before commit and must not call Core; a rejected fence rolls back all local changes.
//! No capability here authorizes replay after a send or promotes a context reference to writes.
use noli_ui_api::{forge_approvals::*, *};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};
use crate::{Core, CoreError, Result};

pub const MAX_APPROVAL_LIFETIME_MS: i64 = 24 * 60 * 60 * 1000;
pub const MAX_GRANT_OPERATIONS: u32 = 100;

fn invalid(message: &str) -> CoreError { CoreError::InvalidInput(message.into()) }
fn changed(message: &str) -> CoreError { CoreError::conflict("forge_approval_changed", message) }
fn integer(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| invalid("Forge authority generation exceeds SQLite range."))
}
fn token(value: &str) -> bool { !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control) }
fn deadline(created: i64, expires: i64, now: i64) -> Result<()> {
    if created < 0 || now < created || expires <= now || expires.checked_sub(created).is_none_or(|v| v > MAX_APPROVAL_LIFETIME_MS) {
        return Err(changed("Forge write authority is expired or its hard deadline is invalid."));
    }
    Ok(())
}
fn owner_valid(owner: &ForgeApprovalOwner) -> Result<()> {
    let valid_subject = match &owner.subject {
        ForgeApprovalSubject::Thread { thread_id } => token(thread_id),
        ForgeApprovalSubject::RepositoryHuman { repository } =>
            matches!(owner.principal, ForgeMutationOwner::Rpc { .. }) && token(&repository.origin.0) && token(repository.id.provider_id()),
        ForgeApprovalSubject::Remote { grant, caller, repository } => {
            matches!(caller.subject, ForgeApprovalSubject::Thread { .. })
                && owner_valid(caller).is_ok() && caller.machine_id == grant.scope.peer
                && owner.server_id == grant.owner_server && owner.machine_id == grant.owner_machine
                && owner.controller.as_ref().is_some_and(|controller| controller.controller_id == grant.scope.peer
                    && controller.generation == grant.controller_generation)
                && grant.scope.repositories.contains(repository)
        },
    };
    if !token(&owner.server_id) || !token(&owner.machine_id) || !valid_subject {
        return Err(invalid("Missing server-derived forge write owner."));
    }
    if let Some(controller) = &owner.controller {
        if !token(&controller.controller_id) || !token(&controller.generation) { return Err(invalid("Invalid forge controller identity.")); }
    }
    let valid = match &owner.principal {
        ForgeMutationOwner::Rpc { session_id } => token(session_id),
        ForgeMutationOwner::Native { binding_id, native_session_id, process_generation, requester } =>
            token(binding_id) && token(native_session_id) && *process_generation >= 0
                && requester.as_deref().is_none_or(token),
    };
    if !valid { return Err(invalid("Invalid forge write principal.")); }
    Ok(())
}
fn controller_current(conn: &Connection, owner: &ForgeApprovalOwner) -> Result<bool> {
    let Some(controller) = &owner.controller else { return Ok(true); };
    let revoked: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM forge_approval_controller_revocations WHERE controller_id=?1 AND generation=?2)",
        params![controller.controller_id, controller.generation], |row| row.get(0))?;
    Ok(!revoked)
}
pub(crate) fn owner_current(conn: &Connection, owner: &ForgeApprovalOwner) -> Result<()> {
    owner_valid(owner)?;
    if let ForgeApprovalSubject::Remote { grant, .. } = &owner.subject {
        let current = crate::forge_proxy::grant_on(conn, &grant.grant_id)?.ok_or_else(|| changed("Unknown proxy grant."))?;
        if current.revoked_ms.is_some() || current.grant != **grant || !controller_current(conn, owner)? {
            return Err(changed("The remote owner grant or controller changed."));
        }
        return Ok(());
    }
    let thread = match &owner.subject {
        ForgeApprovalSubject::Thread { thread_id } => conn.query_row("SELECT EXISTS(SELECT 1 FROM threads WHERE id=?1 AND deleted_ms IS NULL AND state!='archived')", [thread_id], |row| row.get::<_, bool>(0))?,
        ForgeApprovalSubject::RepositoryHuman { .. } => true,
        ForgeApprovalSubject::Remote { .. } => unreachable!(),
    };
    if !thread || !native_owner_live(conn, owner)? || !controller_current(conn, owner)? { return Err(changed("The thread, native binding or controller no longer owns this operation.")); }
    Ok(())
}
/// A native principal lives only while its binding is active and its process
/// generation is the thread's latest. Both only move forward, so once false this
/// stays false: nobody can decide or send that owner's operations again.
fn native_owner_live(conn: &Connection, owner: &ForgeApprovalOwner) -> Result<bool> {
    Ok(match &owner.principal {
        ForgeMutationOwner::Rpc { .. } => true,
        ForgeMutationOwner::Native { binding_id, native_session_id, process_generation, .. } => conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM bindings WHERE thread_id=?1 AND id=?2 AND native_session_id=?3 AND state='active') AND coalesce((SELECT max(process_generation) FROM events WHERE thread_id=?1),0)=?4",
            params![owner.subject.thread_id(), binding_id, native_session_id, process_generation], |row| row.get(0))?,
    })
}
fn user_for(user: &ForgeApprovalOwner, owner: &ForgeApprovalOwner) -> Result<()> {
    owner_valid(user)?;
    if !matches!(user.principal, ForgeMutationOwner::Rpc { .. })
        || user.server_id != owner.server_id || user.machine_id != owner.machine_id || user.subject != owner.subject {
        return Err(changed("Only an authenticated user of the owning server, machine and thread can decide write authority."));
    }
    // Native requests belong to the server. An authenticated paired user may approve
    // those, but cannot adopt a request already pinned to another remote controller.
    if owner.controller.is_some() && user.controller.is_some() && user.controller != owner.controller {
        return Err(changed("The authenticated controller differs from the capability owner."));
    }
    Ok(())
}
fn account_current(conn: &Connection, actor: &ForgeActingIdentity, context: &ForgeCacheContext) -> Result<()> {
    if actor.account != context.account || actor.origin != context.repository.origin
        || actor.authorization_generation != context.authorization_generation || actor.binding_generation != context.binding_generation {
        return Err(changed("The acting account and repository authority differ."));
    }
    integer(actor.authorization_generation)?;
    integer(context.origin_revision)?;
    let account: Option<String> = conn.query_row("SELECT metadata FROM forge_accounts WHERE account_id=?1 AND state='ready' AND authorization_generation=?2",
        params![actor.account.0, integer(actor.authorization_generation)?], |row| row.get(0)).optional()?;
    let account: NativeForgeAccount = account.map(|json| serde_json::from_str(&json)).transpose()?.ok_or_else(|| changed("The acting account is no longer authorized."))?;
    let origin = crate::forge_identity::origin_on(conn, &actor.origin)?.ok_or_else(|| changed("The forge origin is no longer configured."))?;
    if account.origin != actor.origin || account.user_id != actor.user_id || account.login != actor.login
        || origin.revision != context.origin_revision || origin.ca_policy != context.ca_policy {
        return Err(changed("The acting account, origin or trust policy changed."));
    }
    Ok(())
}

fn authority_current(conn: &Connection, identity: &ForgeMutationIdentity, now_ms: i64) -> Result<()> {
    let actor = &identity.actor;
    let context = &identity.context;
    account_current(conn, actor, context)?;
    if let ForgeApprovalSubject::Remote { grant, caller, repository } = &identity.subject {
        if repository != &context.repository || actor.account != grant.scope.account
            || actor.authorization_generation != grant.authorization_generation
            || context.origin_revision != grant.origin_revision || context.binding_generation.is_some()
            || identity.owner != caller.principal {
            return Err(changed("The remote account or immutable source owner changed."));
        }
        crate::forge_proxy::authorize_on(conn, grant, &caller.machine_id, repository,
            &ForgeProxyOperation::Write { class: ForgeWriteClass::of(&identity.payload) }, now_ms)?;
        return Ok(());
    }
    binding_current(conn, actor, context)
}

fn binding_current(conn: &Connection, actor: &ForgeActingIdentity, context: &ForgeCacheContext) -> Result<()> {
    let Some(generation) = context.binding_generation else { return Err(changed("Writes require an explicit repository actor binding.")); };
    let current: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM forge_actor_bindings WHERE origin_id=?1 AND repository_id=?2 AND account_id=?3 AND generation=?4 AND reference=?5)",
        params![actor.origin.0, context.repository.id.provider_id(), actor.account.0, integer(generation)?, serde_json::to_string(&context.repository)?], |row| row.get(0))?;
    if !current { return Err(changed("The selected repository actor changed.")); }
    Ok(())
}

struct DigestWriter(Sha256);
impl std::io::Write for DigestWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

/// Versioned full-intent digest, not the journal's payload-only provider marker digest.
/// Fixed structs and BTreeMap CI inputs give a deterministic serialization.
pub fn approval_digest(record: &ForgeMutationRecord, owner: &ForgeApprovalOwner, created_ms: i64, expires_ms: i64) -> Result<String> {
    identity_digest(&record.identity, record.revision, owner, created_ms, expires_ms)
}

fn identity_digest(identity: &ForgeMutationIdentity, revision: u64, owner: &ForgeApprovalOwner, created_ms: i64, expires_ms: i64) -> Result<String> {
    let mut digest = DigestWriter(Sha256::new());
    serde_json::to_writer(&mut digest, &("noli-forge-approval-v1", identity, revision, owner, created_ms, expires_ms))?;
    Ok(format!("{:x}", digest.0.finalize()))
}
fn decode_approval(row: &rusqlite::Row<'_>) -> rusqlite::Result<(String, String, Option<String>, Option<i64>, Option<String>)> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
}
fn load(conn: &Connection, id: &str) -> Result<Option<ForgeApprovalRecord>> {
    let row = conn.query_row("SELECT a.binding_json,a.state,a.receipt_json,a.consumed_ms,c.authorization_json FROM forge_approvals a LEFT JOIN forge_write_claims c USING(operation_id) WHERE a.operation_id=?1", [id], decode_approval).optional()?;
    row.map(|(binding, state, receipt, consumed_ms, authorization)| {
        if (state == "consumed") != authorization.is_some() || consumed_ms.is_some() != authorization.is_some() {
            return Err(CoreError::Corrupt("Forge approval consumption lacks its durable claim receipt.".into()));
        }
        Ok(ForgeApprovalRecord {
            binding: serde_json::from_str(&binding)?,
            state: match state.as_str() {
                "pending" => ForgeApprovalState::Pending, "approved" => ForgeApprovalState::Approved,
                "denied" => ForgeApprovalState::Denied, "cancelled" => ForgeApprovalState::Cancelled,
                "revoked" => ForgeApprovalState::Revoked, "consumed" => ForgeApprovalState::Consumed,
                _ => return Err(CoreError::Corrupt("Invalid forge approval state.".into())),
            },
            receipt: receipt.map(|json| serde_json::from_str(&json)).transpose()?, consumed_ms,
            authorization: authorization.map(|json| serde_json::from_str(&json)).transpose()?,
        })
    }).transpose()
}
fn grant_on(conn: &Connection, id: &str) -> Result<Option<ForgeWriteGrantRecord>> {
    let row: Option<(String, i64, bool)> = conn.query_row("SELECT grant_json,consumed,revoked FROM forge_write_grants WHERE grant_id=?1", [id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).optional()?;
    row.map(|(json, consumed, revoked)| Ok(ForgeWriteGrantRecord {
        grant: serde_json::from_str(&json)?,
        consumed: u32::try_from(consumed).map_err(|_| CoreError::Corrupt("Invalid forge grant count.".into()))?, revoked,
    })).transpose()
}
fn complete_precondition(identity: &ForgeMutationIdentity) -> Result<()> {
    if let ForgeMutationPayload::RepositoryAdmin { operation } = &identity.payload {
        let ForgeMutationPrecondition::RepositoryAdmin { snapshot } = &identity.precondition else {
            return Err(changed("Repository administration requires captured native old state."));
        };
        if snapshot.repository != identity.context.repository.id || snapshot.path.is_empty() || snapshot.path.len() > 1024
            || snapshot.description.len() > 4096 || snapshot.default_branch.len() > 255 || snapshot.operation_state.len() > 32768
            || serde_json::from_str::<serde_json::Value>(&snapshot.operation_state).is_err() || operation.validate().is_err() {
            return Err(changed("Repository administration old state is incomplete or belongs to another target."));
        }
    }
    if let ForgeMutationPayload::Merge { action } = &identity.payload {
        let ForgeMutationPrecondition::ExactMerge { snapshot } = &identity.precondition else {
            return Err(changed("Merge approval requires captured native protection and CI evidence."));
        };
        if action != &snapshot.action || action.head_sha != snapshot.revision.head_sha
            || action.target_ref != snapshot.revision.target_ref || snapshot.actor_id != identity.actor.user_id
            || snapshot.revision.target_sha.is_empty() || snapshot.revision.head_repository_id.is_empty()
            || !snapshot.requirements.complete || snapshot.protection_digest.len() != 64
            || snapshot.approval_digest.len() != 64 || snapshot.ci_digest.len() != 64 {
            return Err(changed("The merge head, target, actor or required protection evidence differs."));
        }
    }
    Ok(())
}

fn exact(record: &ForgeMutationRecord, approval: &ForgeApprovalRecord, owner: &ForgeApprovalOwner, now: i64) -> Result<()> {
    complete_precondition(&record.identity)?;
    let binding = &approval.binding;
    if record.state != ForgeMutationState::Prepared || record.identity.operation_id != binding.operation_id
        || record.revision != binding.prepared_revision || owner != &binding.owner
        || record.identity.subject != owner.subject || binding.tier != ForgeWriteClass::of(&record.identity.payload).tier()
        || binding.digest != approval_digest(record, owner, binding.created_ms, binding.expires_ms)? {
        return Err(changed("The approved operation or its owner changed."));
    }
    deadline(binding.created_ms, binding.expires_ms, now)
}
fn approval_on(conn: &Connection, id: &str) -> Result<ForgeApprovalRecord> {
    load(conn, id)?.ok_or_else(|| changed("No immutable approval request exists for this operation."))
}
fn mutation_on(conn: &Connection, id: &str) -> Result<ForgeMutationRecord> {
    crate::forge_mutations::load(conn, id)?.ok_or_else(|| changed("Unknown forge operation."))
}
/// Approval input pages in creation order, resumed at the cursor
/// `(?4, ?5)`; `?2` keeps only live pending approvals at `?3`.
/// Every subject's approvals: walks `forge_mutations_created`.
pub(crate) const APPROVAL_INPUTS: &str = "SELECT m.operation_id,m.created_ms FROM forge_mutations m JOIN forge_approvals a USING(operation_id) WHERE (?2=0 OR (a.state='pending' AND json_extract(a.binding_json,'$.expires_ms')>?3)) AND (m.created_ms,m.operation_id)>(?4,?5) ORDER BY m.created_ms,m.operation_id LIMIT 33";
/// One subject's (`?1`) approvals: seeks `forge_approvals_subject`, so other
/// subjects' history costs nothing.
pub(crate) const APPROVAL_INPUTS_FOR_SUBJECT: &str = "SELECT a.operation_id,a.created_ms FROM forge_approvals a JOIN forge_mutations m USING(operation_id) WHERE a.owner_subject=?1 AND (?2=0 OR (a.state='pending' AND json_extract(a.binding_json,'$.expires_ms')>?3)) AND (a.created_ms,a.operation_id)>(?4,?5) ORDER BY a.created_ms,a.operation_id LIMIT 33";

fn enroll(conn: &Connection, record: &ForgeMutationRecord, owner: &ForgeApprovalOwner, expires_ms: i64, now: i64) -> Result<ForgeApprovalRecord> {
    complete_precondition(&record.identity)?;
    if let Some(prior) = load(conn, &record.identity.operation_id)? {
        if prior.binding.owner != *owner || prior.binding.expires_ms != expires_ms { return Err(changed("An approval request cannot be rebound or extended.")); }
        return Ok(prior);
    }
    if record.state != ForgeMutationState::Prepared { return Err(changed("Only an unsent operation can request approval.")); }
    deadline(now, expires_ms, now)?;
    let binding = ForgeApprovalBinding {
        operation_id: record.identity.operation_id.clone(), digest: approval_digest(record, owner, now, expires_ms)?,
        owner: owner.clone(), prepared_revision: record.revision, tier: ForgeWriteClass::of(&record.identity.payload).tier(), created_ms: now, expires_ms,
    };
    // `created_ms` copies the mutation's immutable creation time so a
    // subject's history pages from `forge_approvals_subject`.
    conn.execute("INSERT INTO forge_approvals(operation_id,binding_json,state,created_ms) VALUES(?1,?2,'pending',?3)", params![binding.operation_id, serde_json::to_string(&binding)?, record.created_ms])?;
    if matches!(&record.identity.payload, ForgeMutationPayload::Decompose { .. }) {
        crate::forge_decomposition::enroll_on(conn, record, &binding.digest)?;
    }
    Ok(ForgeApprovalRecord { binding, state: ForgeApprovalState::Pending, receipt: None, consumed_ms: None, authorization: None })
}

fn approval_view(operation: ForgeMutationRecord, approval: ForgeApprovalRecord) -> ForgeApprovalView {
    let class = ForgeWriteClass::of(&operation.identity.payload);
    let grant_class = (class.tier() == ForgeApprovalTier::LowImpact
        && matches!(operation.identity.target.kind, ForgeResourceKind::Issue | ForgeResourceKind::Review)
        && operation.state == ForgeMutationState::Prepared && approval.state == ForgeApprovalState::Pending).then_some(class);
    ForgeApprovalView { operation, approval, grant_class }
}

pub fn approval_input(view: ForgeApprovalView, now_ms: i64) -> ForgeApprovalInput {
    let approval = &view.approval;
    let state = match approval.state {
        ForgeApprovalState::Pending if now_ms < approval.binding.expires_ms => InputState::Live,
        ForgeApprovalState::Pending => InputState::Expired,
        ForgeApprovalState::Approved | ForgeApprovalState::Denied | ForgeApprovalState::Consumed => InputState::Answered,
        ForgeApprovalState::Cancelled | ForgeApprovalState::Revoked => InputState::Cancelled,
    };
    let answer = approval.receipt.as_ref().map(|receipt| match receipt.answer.decision {
        ForgeApprovalDecision::Approve { .. } => "Approved".to_owned(), ForgeApprovalDecision::Deny => "Denied".to_owned(),
    });
    ForgeApprovalInput {
        subject: view.operation.identity.subject.clone(), created_ms: approval.binding.created_ms,
        body: TimelineBody::Input {
            request_id: format!("forge-approval:{}", approval.binding.operation_id), title: "Approve forge change".into(),
            prompt: InputPrompt::ForgeApproval { approval: view }, state, answer,
        },
    }
}

fn batch_authority_on(conn: &Connection, expected: &ForgeMutationRecord, owner: &ForgeApprovalOwner,
    now_ms: i64, sending: bool) -> Result<(ForgeMutationRecord, ForgeApprovalRecord)> {
    let parent = mutation_on(conn, &expected.identity.operation_id)?;
    let approval = approval_on(conn, &parent.identity.operation_id)?;
    let binding = &approval.binding;
    if parent.identity != expected.identity || !matches!(&parent.identity.payload, ForgeMutationPayload::Decompose { .. })
        || binding.tier != ForgeApprovalTier::Operation
        || binding.digest != identity_digest(&parent.identity, binding.prepared_revision, &binding.owner, binding.created_ms, binding.expires_ms)? {
        return Err(changed("The approved decomposition identity changed."));
    }
    if owner != &binding.owner {
        if sending { return Err(changed("Only the exact batch owner may send a child operation.")); }
        user_for(owner, &binding.owner)?;
    }
    owner_current(conn, owner)?;
    authority_current(conn, &parent.identity, now_ms)?;
    if sending {
        deadline(binding.created_ms, binding.expires_ms, now_ms)?;
        let receipt = approval.receipt.as_ref().ok_or_else(|| changed("The batch requires its exact user approval."))?;
        if !controller_current(conn, &receipt.user)? { return Err(changed("The approving batch controller was revoked.")); }
        match approval.state {
            ForgeApprovalState::Approved => exact(&parent, &approval, owner, now_ms)?,
            ForgeApprovalState::Consumed if approval.authorization == Some(ForgeDispatchAuthorization::Approval)
                && matches!(parent.state, ForgeMutationState::Dispatched | ForgeMutationState::Unknown) => {},
            _ => return Err(changed("The batch approval is no longer eligible to send.")),
        }
    }
    Ok((parent, approval))
}

fn claim_on(tx: &rusqlite::Transaction<'_>, expected: &ForgeMutationRecord, owner: &ForgeApprovalOwner,
    authorization: &ForgeDispatchAuthorization, now_ms: i64, current: impl FnOnce() -> bool) -> Result<ForgeMutationRecord> {
    let revision = integer(expected.revision)?;
    revision.checked_add(1).ok_or_else(|| invalid("Mutation revision exhausted."))?;
    let record = mutation_on(tx, &expected.identity.operation_id)?;
    if record != *expected { return Err(changed("The journal operation changed before dispatch.")); }
    let approval = approval_on(tx, &record.identity.operation_id)?;
    exact(&record, &approval, owner, now_ms)?;
    owner_current(tx, owner)?;
    authority_current(tx, &record.identity, now_ms)?;
    crate::task_progress::assert_send_in(tx, &record, authorization)?;
    if let ForgeApprovalSubject::Remote { grant, caller, .. } = &record.identity.subject {
        crate::forge_proxy::record_provenance_on(tx, &record.identity.operation_id, grant, caller)?;
    }
    match authorization {
        ForgeDispatchAuthorization::Approval => {
            if approval.state != ForgeApprovalState::Approved { return Err(changed("This exact operation has not been approved.")); }
            let receipt = approval.receipt.as_ref().ok_or_else(|| changed("Missing approval receipt."))?;
            if matches!(&record.identity.payload, ForgeMutationPayload::RepositoryAdmin { .. })
                && (receipt.policy.is_some() || !matches!(&receipt.user.principal, ForgeMutationOwner::Rpc { .. })) {
                return Err(changed("Repository administration can consume only its exact human approval."));
            }
            if !controller_current(tx, &receipt.user)? { return Err(changed("The approving controller was revoked.")); }
        },
        ForgeDispatchAuthorization::Grant { grant_id } => {
            if approval.state != ForgeApprovalState::Pending { return Err(changed("A grant cannot override a decision, cancellation or consumed approval.")); }
            let stored = grant_on(tx, grant_id)?.ok_or_else(|| changed("Unknown bounded write grant."))?;
            let grant = &stored.grant;
            deadline(grant.created_ms, grant.expires_ms, now_ms)?;
            if stored.revoked || stored.consumed >= grant.max_operations || grant.owner != *owner
                || grant.actor != record.identity.actor || grant.context != record.identity.context
                || grant.class != ForgeWriteClass::of(&record.identity.payload) || grant.class.tier() != ForgeApprovalTier::LowImpact
                || !grant.resources.iter().any(|resource| resource.same_resource(&record.identity.target))
                || !controller_current(tx, &grant.issuer)? {
                return Err(changed("The bounded grant is revoked, exhausted or outside this operation's exact scope."));
            }
            tx.execute("UPDATE forge_write_grants SET consumed=consumed+1 WHERE grant_id=?1 AND revoked=0 AND consumed<?2", params![grant_id, i64::from(grant.max_operations)])?;
        },
    }
    if !current() { return Err(changed("The request was cancelled or its live owner was replaced.")); }
    tx.execute("UPDATE forge_approvals SET state='consumed',consumed_ms=?1 WHERE operation_id=?2", params![now_ms, record.identity.operation_id])?;
    tx.execute("INSERT INTO forge_write_claims(operation_id,digest,prepared_revision,authorization_json,claimed_ms) VALUES(?1,?2,?3,?4,?5)",
        params![record.identity.operation_id, approval.binding.digest, revision, serde_json::to_string(authorization)?, now_ms])?;
    let changed = tx.execute("UPDATE forge_mutations SET state='dispatched',revision=revision+1,updated_ms=?1 WHERE operation_id=?2 AND state='prepared' AND revision=?3", params![now_ms, record.identity.operation_id, revision])?;
    if changed != 1 { return Err(CoreError::conflict("forge_operation_changed", "The dispatch claim lost its journal revision.")); }
    mutation_on(tx, &record.identity.operation_id)
}

/// Callers decide who may cancel. Only a Prepared write is cancelled, so nothing
/// dispatched or uncertain is ever cancelled or made replaceable.
fn cancel_on(conn: &Connection, approval: &ForgeApprovalRecord, now_ms: i64) -> Result<ForgeApprovalRecord> {
    let operation_id = approval.binding.operation_id.as_str();
    if matches!(approval.state, ForgeApprovalState::Pending | ForgeApprovalState::Approved) {
        let record = mutation_on(conn, operation_id)?;
        if record.state != ForgeMutationState::Prepared { return Err(changed("A dispatched write cannot be cancelled or replayed.")); }
        integer(record.revision)?.checked_add(1).ok_or_else(|| invalid("Mutation revision exhausted."))?;
        conn.execute("UPDATE forge_approvals SET state='cancelled' WHERE operation_id=?1", [operation_id])?;
        conn.execute("UPDATE forge_mutations SET state='failed',revision=revision+1,updated_ms=?1,detail='Cancelled before dispatch.' WHERE operation_id=?2 AND state='prepared'", params![now_ms, operation_id])?;
    }
    if matches!(mutation_on(conn, operation_id)?.identity.payload, ForgeMutationPayload::Decompose { .. }) {
        crate::forge_decomposition::revoke_on(conn, operation_id)?;
    }
    approval_on(conn, operation_id)
}

/// Cancels a Prepared write that nobody can decide or send any more: the native
/// thread owner that enrolled it is gone, or its approval deadline passed.
/// Returns `Some(cancelled_now)` when the operation is known never to have been
/// sent: its approval was cancelled while the write was still Prepared, so it
/// holds no dispatch claim. Dispatched or uncertain writes are never cancelled
/// or reported unsent.
pub(crate) fn retire_unsent_on(conn: &Connection, operation_id: &str, now_ms: i64) -> Result<Option<bool>> {
    let Some(approval) = load(conn, operation_id)? else { return Ok(None); };
    let mut cancelled_now = false;
    if matches!(approval.state, ForgeApprovalState::Pending | ForgeApprovalState::Approved)
        && mutation_on(conn, operation_id)?.state == ForgeMutationState::Prepared {
        let owner = &approval.binding.owner;
        let owner_gone = matches!(owner.subject, ForgeApprovalSubject::Thread { .. }) && !native_owner_live(conn, owner)?;
        if owner_gone || approval.binding.expires_ms <= now_ms {
            cancel_on(conn, &approval, now_ms)?;
            cancelled_now = true;
        }
    }
    let unsent: bool = conn.query_row("SELECT a.state='cancelled' AND m.state='failed' AND NOT EXISTS(SELECT 1 FROM forge_write_claims c WHERE c.operation_id=a.operation_id) FROM forge_approvals a JOIN forge_mutations m USING(operation_id) WHERE a.operation_id=?1",
        [operation_id], |row| row.get(0))?;
    Ok(unsent.then_some(cancelled_now))
}

impl Core {
    /// Local storage work only. The callback must not call Core or perform network I/O.
    pub fn forge_native_owner_action<T>(&self, owner: &ForgeApprovalOwner, actor: &ForgeActingIdentity,
        context: &ForgeCacheContext, current: impl FnOnce() -> bool, action: impl FnOnce() -> T) -> Result<T> {
        if !matches!(owner.subject, ForgeApprovalSubject::Thread { .. }) || !matches!(owner.principal, ForgeMutationOwner::Native { .. }) {
            return Err(changed("A local main native owner is required for selected files."));
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        owner_current(&tx, owner)?;
        account_current(&tx, actor, context)?;
        binding_current(&tx, actor, context)?;
        if !current() { return Err(changed("The live native owner or selecting user ended.")); }
        let result = action();
        tx.commit()?;
        Ok(result)
    }

    /// Typed native ownership and the approval binding commit with the journal row.
    /// A crash cannot leave a native operation with only an RPC-shaped identity.
    pub fn forge_approval_prepare(&self, identity: &ForgeMutationIdentity, owner: &ForgeApprovalOwner, expires_ms: i64,
        clock: impl FnOnce() -> i64, current: impl FnOnce() -> bool) -> Result<ForgeApprovalView> {
        owner_valid(owner)?;
        if owner.subject != identity.subject || owner.principal != identity.owner {
            return Err(invalid("Journal identity differs from its RPC or native owner."));
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now_ms = clock();
        owner_current(&tx, owner)?;
        authority_current(&tx, identity, now_ms)?;
        crate::task_progress::assert_prepare_in(&tx, identity)?;
        let operation = crate::forge_mutations::prepare_on(&tx, identity, now_ms)?;
        let approval = enroll(&tx, &operation, owner, expires_ms, now_ms)?;
        if let ForgeApprovalSubject::Remote { grant, caller, .. } = &identity.subject {
            crate::forge_proxy::record_provenance_on(&tx, &operation.identity.operation_id, grant, caller)?;
        }
        if !current() { return Err(changed("The preparing live owner ended before enrollment committed.")); }
        tx.commit()?;
        Ok(approval_view(operation, approval))
    }

    /// Enroll an existing authenticated-user Prepared journal record without rewriting it.
    pub fn forge_approval_request(&self, expected: &ForgeMutationRecord, owner: &ForgeApprovalOwner, expires_ms: i64,
        clock: impl FnOnce() -> i64, current: impl FnOnce() -> bool) -> Result<ForgeApprovalRecord> {
        if !matches!(owner.principal, ForgeMutationOwner::Rpc { .. }) || owner.principal != expected.identity.owner
            || owner.subject != expected.identity.subject { return Err(changed("The preparing authenticated user does not own this operation.")); }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now_ms = clock();
        owner_current(&tx, owner)?;
        authority_current(&tx, &expected.identity, now_ms)?;
        if mutation_on(&tx, &expected.identity.operation_id)? != *expected { return Err(changed("The journal operation changed.")); }
        let approval = enroll(&tx, expected, owner, expires_ms, now_ms)?;
        if !current() { return Err(changed("The preparing live owner ended before enrollment committed.")); }
        tx.commit()?;
        Ok(approval)
    }

    pub fn forge_approval(&self, operation_id: &str) -> Result<Option<ForgeApprovalRecord>> { load(&*self.read()?, operation_id) }
    pub fn forge_write_grant(&self, grant_id: &str) -> Result<Option<ForgeWriteGrantRecord>> { grant_on(&*self.read()?, grant_id) }

    pub fn forge_approval_view(&self, operation_id: &str) -> Result<ForgeApprovalView> {
        let read = self.read()?;
        Ok(approval_view(mutation_on(&read, operation_id)?, approval_on(&read, operation_id)?))
    }

    pub fn forge_write_status_snapshot(&self, operation_id: &str) -> Result<(ForgeApprovalView, Vec<ForgeDecompositionStepRecord>)> {
        let read = self.read()?;
        let view = approval_view(mutation_on(&read, operation_id)?, approval_on(&read, operation_id)?);
        let steps = crate::forge_decomposition::steps_on(&read, operation_id)?;
        Ok((view, steps))
    }

    pub fn forge_approval_inputs(&self, subject: Option<&ForgeApprovalSubject>, cursor: Option<&ForgeMutationCursor>,
        pending_only: bool, now_ms: i64) -> Result<ForgeApprovalInputPage> {
        let read = self.read()?;
        let subject = subject.map(serde_json::to_string).transpose()?;
        let sql = if subject.is_some() { APPROVAL_INPUTS_FOR_SUBJECT } else { APPROVAL_INPUTS };
        let mut statement = read.prepare_cached(sql)?;
        let mut rows = statement.query(params![subject, pending_only, now_ms, cursor.map_or(-1, |c| c.created_ms), cursor.map_or("", |c| c.operation_id.as_str())])?;
        let mut inputs = Vec::with_capacity(32);
        let mut bytes = 0usize;
        let mut last = None;
        let mut more = false;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let created_ms = row.get(1)?;
            let input = approval_input(approval_view(mutation_on(&read, &id)?, approval_on(&read, &id)?), now_ms);
            let size = serde_json::to_vec(&input)?.len();
            if inputs.len() == 32 || (!inputs.is_empty() && bytes.saturating_add(size) > 1024 * 1024) { more = true; break; }
            bytes += size;
            inputs.push(input);
            last = Some(ForgeMutationCursor { created_ms, operation_id: id });
        }
        Ok(ForgeApprovalInputPage { inputs, next: if more { last } else { None } })
    }

    /// A server snapshot must not hide another subject behind the history page limit.
    pub fn forge_pending_approval_snapshot(&self, now_ms: i64) -> Result<(Vec<ForgeApprovalInput>, u64)> {
        let read = self.read()?;
        let revision: i64 = read.query_row("SELECT revision FROM forge_approval_projection WHERE singleton=1", [], |row| row.get(0))?;
        let revision = u64::try_from(revision).map_err(|_| invalid("Invalid approval projection revision."))?;
        let mut statement = read.prepare_cached("SELECT m.operation_id FROM forge_mutations m JOIN forge_approvals a USING(operation_id) WHERE a.state='pending' AND json_extract(a.binding_json,'$.expires_ms')>?1 ORDER BY m.created_ms,m.operation_id")?;
        let mut rows = statement.query([now_ms])?;
        let mut inputs = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            inputs.push(approval_input(approval_view(mutation_on(&read, &id)?, approval_on(&read, &id)?), now_ms));
        }
        Ok((inputs, revision))
    }

    pub fn forge_approval_revision(&self) -> Result<u64> {
        let revision: i64 = self.read()?.query_row("SELECT revision FROM forge_approval_projection WHERE singleton=1", [], |row| row.get(0))?;
        u64::try_from(revision).map_err(|_| invalid("Invalid approval projection revision."))
    }

    /// Bounded history includes exhausted, expired and revoked grants for truthful UI history.
    pub fn forge_write_grants_for_subject(&self, subject: &ForgeApprovalSubject, after: Option<&str>) -> Result<ForgeWriteGrantPage> {
        let conn = self.read()?;
        let mut statement = conn.prepare_cached("SELECT grant_json,consumed,revoked,length(CAST(grant_json AS BLOB))+2048 FROM forge_write_grants WHERE json_extract(grant_json,'$.owner.subject')=?1 AND grant_id>?2 ORDER BY grant_id LIMIT 33")?;
        let mut rows = statement.query(params![serde_json::to_string(subject)?, after.unwrap_or("")])?;
        let mut grants: Vec<ForgeWriteGrantRecord> = Vec::with_capacity(32);
        let mut bytes = 2048usize;
        while let Some(row) = rows.next()? {
            let size = usize::try_from(row.get::<_, i64>(3)?).map_err(|_| CoreError::Corrupt("Invalid forge grant row size.".into()))?;
            if grants.len() == 32 || bytes.saturating_add(size) > 1024 * 1024 {
                let next = grants.last().ok_or_else(|| CoreError::Corrupt("Forge grant exceeds the page byte bound.".into()))?.grant.grant_id.clone();
                return Ok(ForgeWriteGrantPage { grants, next: Some(next) });
            }
            bytes += size;
            grants.push(ForgeWriteGrantRecord {
                grant: serde_json::from_str(&row.get::<_, String>(0)?)?,
                consumed: u32::try_from(row.get::<_, i64>(1)?).map_err(|_| CoreError::Corrupt("Invalid forge grant count.".into()))?,
                revoked: row.get(2)?,
            });
        }
        Ok(ForgeWriteGrantPage { grants, next: None })
    }

    pub fn forge_approval_decide(&self, user: &ForgeApprovalOwner, answer: &ForgeApprovalAnswer,
        clock: impl FnOnce() -> i64, current: impl FnOnce() -> bool) -> Result<ForgeApprovalRecord> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now_ms = clock();
        let approval = approval_on(&tx, &answer.operation_id)?;
        user_for(user, &approval.binding.owner)?;
        owner_current(&tx, user)?;
        if answer.digest != approval.binding.digest { return Err(changed("The answer is for a different immutable operation.")); }
        if let Some(receipt) = &approval.receipt {
            if receipt.user == *user && receipt.answer == *answer {
                if !current() { return Err(changed("The deciding user ended before receipt replay.")); }
                return Ok(approval);
            }
            return Err(changed("The operation already has an immutable user decision."));
        }
        let operation = mutation_on(&tx, &answer.operation_id)?;
        exact(&operation, &approval, &approval.binding.owner, now_ms)?;
        owner_current(&tx, &approval.binding.owner)?;
        authority_current(&tx, &operation.identity, now_ms)?;
        if approval.state != ForgeApprovalState::Pending { return Err(changed("The approval is no longer awaiting an answer.")); }
        let state = match &answer.decision {
            ForgeApprovalDecision::Deny => "denied",
            ForgeApprovalDecision::Approve { destructive_confirmation } => {
                if approval.binding.tier == ForgeApprovalTier::Destructive {
                    if !destructive_confirmation.as_ref().is_some_and(|confirmation| confirmation.operation_id == answer.operation_id && confirmation.digest == answer.digest) {
                        return Err(changed("Destructive deletion needs confirmation of this exact operation."));
                    }
                } else if destructive_confirmation.is_some() { return Err(invalid("Unexpected destructive confirmation.")); }
                "approved"
            },
        };
        let receipt = ForgeApprovalReceipt { user: user.clone(), answer: answer.clone(), decided_ms: now_ms, policy: None };
        tx.execute("UPDATE forge_approvals SET state=?1,receipt_json=?2 WHERE operation_id=?3 AND state='pending'", params![state, serde_json::to_string(&receipt)?, answer.operation_id])?;
        let record = approval_on(&tx, &answer.operation_id)?;
        if !current() { return Err(changed("The deciding user ended before the decision committed.")); }
        tx.commit()?;
        Ok(record)
    }

    /// The owning thread's approval mode decides its own exact Pending operation.
    /// Only the binding's live native principal may invoke it; the receipt records
    /// that principal and the policy, never a fabricated authenticated user.
    pub fn forge_approval_policy_approve(&self, owner: &ForgeApprovalOwner, operation_id: &str, digest: &str,
        policy: ForgeApprovalPolicy, clock: impl FnOnce() -> i64, current: impl FnOnce() -> bool) -> Result<ForgeApprovalRecord> {
        if !matches!(owner.principal, ForgeMutationOwner::Native { .. }) || !matches!(owner.subject, ForgeApprovalSubject::Thread { .. }) {
            return Err(changed("Only the owning native thread principal can apply its approval mode."));
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now_ms = clock();
        let approval = approval_on(&tx, operation_id)?;
        if approval.binding.owner != *owner { return Err(changed("The approval mode belongs to a different operation owner.")); }
        if approval.binding.digest != digest { return Err(changed("The policy decision is for a different immutable operation.")); }
        if approval.state != ForgeApprovalState::Pending || approval.receipt.is_some() { return Err(changed("The approval is no longer awaiting an answer.")); }
        let operation = mutation_on(&tx, operation_id)?;
        if matches!(&operation.identity.payload, ForgeMutationPayload::Variables { .. }) {
            return Err(changed("Variables and secrets always require an authenticated human decision."));
        }
        if matches!(&operation.identity.payload, ForgeMutationPayload::RepositoryAdmin { .. }) {
            return Err(changed("Repository administration requires a separate authenticated human decision, never an approval policy."));
        }
        if matches!(&operation.identity.payload, ForgeMutationPayload::Distribution { .. }) {
            return Err(changed("Destructive and secret-bearing distribution operations require a human dock decision."));
        }
        exact(&operation, &approval, owner, now_ms)?;
        owner_current(&tx, owner)?;
        authority_current(&tx, &operation.identity, now_ms)?;
        let destructive_confirmation = (approval.binding.tier == ForgeApprovalTier::Destructive)
            .then(|| ForgeDestructiveConfirmation { operation_id: operation_id.into(), digest: digest.into() });
        let receipt = ForgeApprovalReceipt { user: owner.clone(), decided_ms: now_ms, policy: Some(policy),
            answer: ForgeApprovalAnswer { operation_id: operation_id.into(), digest: digest.into(), decision: ForgeApprovalDecision::Approve { destructive_confirmation } } };
        tx.execute("UPDATE forge_approvals SET state='approved',receipt_json=?1 WHERE operation_id=?2 AND state='pending'", params![serde_json::to_string(&receipt)?, operation_id])?;
        let record = approval_on(&tx, operation_id)?;
        if !current() { return Err(changed("The owning native call ended before the policy decision committed.")); }
        tx.commit()?;
        Ok(record)
    }

    /// Mint only from an exact Pending/Prepared source captured under this write lock.
    /// Existing immutable grants replay independently of later source decisions; replay
    /// never changes their scope, creation time, consumed count or revoked state.
    pub fn forge_write_grant_issue(&self, grant_id: &str, user: &ForgeApprovalOwner, request: &ForgeWriteGrantRequest,
        clock: impl FnOnce() -> i64, current: impl FnOnce() -> bool) -> Result<ForgeWriteGrantRecord> {
        if uuid::Uuid::parse_str(grant_id).is_err() || request.max_operations == 0 || request.max_operations > MAX_GRANT_OPERATIONS {
            return Err(invalid("A write grant needs a durable ID and a count between 1 and 100."));
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now_ms = clock();
        owner_current(&tx, user)?;
        if let Some(prior) = grant_on(&tx, grant_id)? {
            let grant = &prior.grant;
            user_for(user, &grant.owner)?;
            if grant.issuer != *user || grant.source_operation_id != request.operation_id || grant.source_digest != request.digest
                || grant.max_operations != request.max_operations || grant.expires_ms != request.expires_ms {
                return Err(changed("This grant ID already names a different immutable capability."));
            }
            if !current() { return Err(changed("The issuing user ended before grant replay.")); }
            return Ok(prior);
        }
        let approval = approval_on(&tx, &request.operation_id)?;
        let operation = mutation_on(&tx, &request.operation_id)?;
        if approval.binding.digest != request.digest || approval.state != ForgeApprovalState::Pending {
            return Err(changed("Only the exact still-pending operation can authorize a new grant."));
        }
        let owner = &approval.binding.owner;
        user_for(user, owner)?;
        exact(&operation, &approval, owner, now_ms)?;
        owner_current(&tx, owner)?;
        authority_current(&tx, &operation.identity, now_ms)?;
        let class = ForgeWriteClass::of(&operation.identity.payload);
        if class.tier() != ForgeApprovalTier::LowImpact || !matches!(operation.identity.target.kind, ForgeResourceKind::Issue | ForgeResourceKind::Review) {
            return Err(invalid("A bounded grant requires one low-impact class on its source issue or review."));
        }
        operation.identity.target.validate_for(&operation.identity.context).map_err(invalid)?;
        deadline(now_ms, request.expires_ms, now_ms)?;
        let grant = ForgeWriteGrant {
            grant_id: grant_id.into(), source_operation_id: request.operation_id.clone(), source_digest: request.digest.clone(),
            owner: owner.clone(), issuer: user.clone(), actor: operation.identity.actor, context: operation.identity.context,
            resources: vec![operation.identity.target], class, max_operations: request.max_operations,
            created_ms: now_ms, expires_ms: request.expires_ms,
        };
        let encoded = serde_json::to_string(&grant)?;
        if encoded.len() > 64 * 1024 { return Err(invalid("Forge grant exceeds its durable byte bound.")); }
        tx.execute("INSERT INTO forge_write_grants(grant_id,grant_json) VALUES(?1,?2)", params![grant_id, encoded])?;
        if !current() { return Err(changed("The issuing user ended before the grant committed.")); }
        tx.commit()?;
        Ok(ForgeWriteGrantRecord { grant, consumed: 0, revoked: false })
    }

    pub fn forge_write_grant_revoke(&self, user: &ForgeApprovalOwner, grant_id: &str, current: impl FnOnce() -> bool) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = grant_on(&tx, grant_id)?.ok_or_else(|| changed("Unknown write grant."))?;
        user_for(user, &record.grant.owner)?;
        owner_current(&tx, user)?;
        tx.execute("UPDATE forge_write_grants SET revoked=1 WHERE grant_id=?1", [grant_id])?;
        if !current() { return Err(changed("The revoking user ended before the mutation committed.")); }
        tx.commit()?;
        Ok(())
    }

    pub fn forge_approval_revoke(&self, user: &ForgeApprovalOwner, operation_id: &str, current: impl FnOnce() -> bool) -> Result<ForgeApprovalRecord> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let approval = approval_on(&tx, operation_id)?;
        user_for(user, &approval.binding.owner)?;
        owner_current(&tx, user)?;
        if matches!(approval.state, ForgeApprovalState::Pending | ForgeApprovalState::Approved) {
            tx.execute("UPDATE forge_approvals SET state='revoked' WHERE operation_id=?1", [operation_id])?;
        }
        if matches!(mutation_on(&tx, operation_id)?.identity.payload, ForgeMutationPayload::Decompose { .. }) {
            crate::forge_decomposition::revoke_on(&tx, operation_id)?;
        }
        let record = approval_on(&tx, operation_id)?;
        if !current() { return Err(changed("The revoking user ended before the mutation committed.")); }
        tx.commit()?;
        Ok(record)
    }

    /// Re-pairing must invoke this alongside existing reference-controller revocation.
    /// The immutable tombstone rejects late use of the same opaque pairing generation.
    pub fn forge_approval_revoke_controller(&self, controller: &ForgeApprovalController) -> Result<()> {
        if !token(&controller.controller_id) || !token(&controller.generation) { return Err(invalid("Invalid controller.")); }
        let generation = &controller.generation;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("INSERT OR IGNORE INTO forge_approval_controller_revocations(controller_id,generation) VALUES(?1,?2)", params![controller.controller_id, generation])?;
        tx.execute("UPDATE forge_write_grants SET revoked=1 WHERE revoked=0 AND json_extract(grant_json,'$.owner.controller.controller_id')=?1 AND json_extract(grant_json,'$.owner.controller.generation')=?2", params![controller.controller_id, generation])?;
        tx.execute("UPDATE forge_write_grants SET revoked=1 WHERE revoked=0 AND json_extract(grant_json,'$.issuer.controller.controller_id')=?1 AND json_extract(grant_json,'$.issuer.controller.generation')=?2", params![controller.controller_id, generation])?;
        tx.execute("UPDATE forge_approvals SET state='revoked' WHERE state IN ('pending','approved') AND json_extract(binding_json,'$.owner.controller.controller_id')=?1 AND json_extract(binding_json,'$.owner.controller.generation')=?2", params![controller.controller_id, generation])?;
        tx.execute("UPDATE forge_approvals SET state='revoked' WHERE state IN ('pending','approved') AND json_extract(receipt_json,'$.user.controller.controller_id')=?1 AND json_extract(receipt_json,'$.user.controller.generation')=?2", params![controller.controller_id, generation])?;
        tx.commit()?;
        Ok(())
    }

    /// Cancellation is terminal even when the originating process disappears before answering.
    pub fn forge_approval_cancel(&self, owner: &ForgeApprovalOwner, operation_id: &str, now_ms: i64) -> Result<ForgeApprovalRecord> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let approval = approval_on(&tx, operation_id)?;
        if approval.binding.owner != *owner { return Err(changed("Only the captured request owner can cancel it.")); }
        let record = cancel_on(&tx, &approval, now_ms)?;
        tx.commit()?;
        Ok(record)
    }

    pub fn forge_approval_transition(&self, owner: &ForgeApprovalOwner, expected: &ForgeMutationRecord,
        next: ForgeMutationState, evidence: Option<&ForgeMutationEvidence>, detail: Option<&str>,
        now_ms: i64, current: impl FnOnce() -> bool) -> Result<ForgeMutationRecord> {
        self.forge_mutation_transition_guarded(expected, next, evidence, detail, now_ms, |tx| {
            if expected.identity.subject != owner.subject {
                return Err(changed("The evidence reader does not own this subject."));
            }
            if expected.identity.owner != owner.principal {
                if !matches!(expected.state, ForgeMutationState::Dispatched | ForgeMutationState::Unknown)
                    || !matches!(next, ForgeMutationState::Acknowledged | ForgeMutationState::Conflict | ForgeMutationState::Unknown | ForgeMutationState::Failed) {
                    return Err(changed("Human evidence adoption cannot prepare or dispatch a write."));
                }
                let parent_id: Option<String> = tx.query_row("SELECT parent_id FROM forge_decomposition_steps WHERE operation_id=?1",
                    [&expected.identity.operation_id], |row| row.get(0)).optional()?;
                let approval_id = parent_id.as_deref().unwrap_or(&expected.identity.operation_id);
                let approval = approval_on(tx, approval_id)?;
                user_for(owner, &approval.binding.owner)?;
                if let Some(parent_id) = parent_id {
                    let parent = mutation_on(tx, &parent_id)?;
                    if parent.identity.owner != expected.identity.owner || parent.identity.subject != expected.identity.subject
                        || parent.identity.actor != expected.identity.actor || parent.identity.context != expected.identity.context {
                        return Err(changed("The decomposition child does not inherit its approved parent authority."));
                    }
                }
            }
            owner_current(tx, owner)?;
            authority_current(tx, &expected.identity, now_ms)?;
            if !current() { return Err(changed("The live owner ended before evidence adoption.")); }
            Ok(())
        })
    }

    /// Final local dispatch boundary. Run after provider precondition reads and transport
    /// admission, while Runtime holds the current native owner or RPC connection lifetime.
    /// The guard must only inspect already-held ownership/cancellation state, never Core.
    pub fn forge_approval_claim(&self, expected: &ForgeMutationRecord, owner: &ForgeApprovalOwner,
        authorization: &ForgeDispatchAuthorization, clock: impl FnOnce() -> i64, current: impl FnOnce() -> bool) -> Result<ForgeMutationRecord> {
        if matches!(&expected.identity.payload, ForgeMutationPayload::Decompose { .. }) {
            return Err(changed("A decomposition must claim its first exact child atomically with the parent."));
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let dispatched = claim_on(&tx, expected, owner, authorization, clock(), current)?;
        tx.commit()?;
        Ok(dispatched)
    }

    pub fn forge_decomposition_prepare_step(&self, parent: &ForgeMutationRecord, owner: &ForgeApprovalOwner,
        ordinal: usize, step: ForgeDecompositionStep, proposed: &ForgeMutationIdentity,
        clock: impl FnOnce() -> i64, current: impl FnOnce() -> bool) -> Result<ForgeMutationRecord> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now_ms = clock();
        let (parent, approval) = batch_authority_on(&tx, parent, owner, now_ms, true)?;
        let child = crate::forge_decomposition::prepare_step_on(&tx, &parent, &approval.binding.digest, ordinal, step, proposed, now_ms)?;
        if !current() { return Err(changed("The batch owner ended before child preparation committed.")); }
        tx.commit()?;
        Ok(child)
    }

    /// The first child consumes the parent approval and activates the batch in this same transaction.
    pub fn forge_decomposition_claim_step(&self, parent: &ForgeMutationRecord, owner: &ForgeApprovalOwner,
        ordinal: usize, step: ForgeDecompositionStep, expected: &ForgeMutationRecord,
        clock: impl FnOnce() -> i64, current: impl FnOnce() -> bool) -> Result<ForgeMutationRecord> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now_ms = clock();
        let (mut parent, approval) = batch_authority_on(&tx, parent, owner, now_ms, true)?;
        if approval.state == ForgeApprovalState::Approved {
            // The single live fence below covers parent consumption and the child claim.
            parent = claim_on(&tx, &parent, owner, &ForgeDispatchAuthorization::Approval, now_ms, || true)?;
            crate::forge_decomposition::activate_on(&tx, &parent, &approval.binding.digest, now_ms)?;
        }
        let child = crate::forge_decomposition::claim_step_on(&tx, &parent, &approval.binding.digest, ordinal, step, expected, now_ms)?;
        if !current() { return Err(changed("The batch owner ended before its final send claim committed.")); }
        tx.commit()?;
        Ok(child)
    }

    /// Revocation and expiry stop sends, not read-only adoption of already escaped effects.
    pub fn forge_decomposition_settle(&self, parent: &ForgeMutationRecord, owner: &ForgeApprovalOwner,
        clock: impl FnOnce() -> i64, current: impl FnOnce() -> bool) -> Result<ForgeMutationRecord> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now_ms = clock();
        let (parent, approval) = batch_authority_on(&tx, parent, owner, now_ms, false)?;
        let result = crate::forge_decomposition::settle_on(&tx, &parent, &approval.binding.digest, now_ms)?;
        if !current() { return Err(changed("The batch reader ended before evidence adoption committed.")); }
        tx.commit()?;
        Ok(result)
    }
}

#[cfg(test)]
mod admission_order_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::{cell::RefCell, sync::mpsc, time::Duration};

    thread_local! {
        static WRITER_WAIT: RefCell<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>> = const { RefCell::new(None) };
    }

    fn wait_for_writer(_: i32) -> bool {
        WRITER_WAIT.with(|slot| {
            let gate = slot.borrow(); let (entered, resume) = gate.as_ref().unwrap();
            entered.send(()).unwrap();
            resume.recv_timeout(Duration::from_secs(5)).is_ok()
        })
    }

    #[test]
    fn no_authority_clock_runs_before_sqlite_reports_writer_contention() {
        // The empty database is deliberate: only ordering before the first durable
        // lookup is under test. Integration tests exercise the deadline outcomes.
        for action in ["prepare", "request", "decide", "grant", "claim"] {
            let directory = tempfile::tempdir().unwrap(); let path = directory.path().join("state.db");
            let core = Core::open(&path).unwrap();
            core.conn().busy_handler(Some(wait_for_writer)).unwrap();
            let owner = ForgeApprovalOwner { server_id: "server".into(), machine_id: "machine".into(), subject: noli_ui_api::ForgeApprovalSubject::Thread { thread_id: "thread".into() }, controller: None,
                principal: ForgeMutationOwner::Rpc { session_id: "user".into() } };
            let origin = ForgeOriginId("https://approval.example.test".into()); let account = ForgeAccountId("account".into());
            let repository = ForgeRepositoryRef { origin: origin.clone(), id: StableRepositoryId::Gitlab { project_id: "172".into() } };
            let operation_id = crate::OperationId::generate().to_string();
            let payload = ForgeMutationPayload::Comment { body: "Clock ordering".into() };
            let payload_digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&payload).unwrap()));
            let identity = ForgeMutationIdentity { operation_id: operation_id.clone(), command_id: operation_id.clone(), subject: owner.subject.clone(), owner: owner.principal.clone(),
            actor: ForgeActingIdentity { origin: origin.clone(), account: account.clone(), user_id: "19".into(), login: "actor".into(), authorization_generation: 1, binding_generation: None },
            context: ForgeCacheContext { repository: repository.clone(), account: account.clone(), authorization_generation: 1, binding_generation: None, origin_revision: 1, ca_policy: None },
            target: ForgeResourceHandle { origin, account, repository: repository.id, kind: ForgeResourceKind::Issue,
                resource: ForgeResourceId::Gitlab { id: "170".into(), number: Some("17".into()) }, web_url: "https://approval.example.test/repo/-/issues/17".into() },
            payload, payload_digest,
            precondition: ForgeMutationPrecondition::UpdatedAt { value: "2026-10-12T00:00:00Z".into() }, };
            let record = ForgeMutationRecord { identity, state: ForgeMutationState::Prepared, revision: 0, created_ms: 100, updated_ms: 100, evidence: None, detail: None };
            let answer = ForgeApprovalAnswer { operation_id: operation_id.clone(), digest: "digest".into(), decision: ForgeApprovalDecision::Deny };
            let request = ForgeWriteGrantRequest { operation_id: operation_id.clone(), digest: "digest".into(), max_operations: 1, expires_ms: 200 };
            let (busy_tx, busy_rx) = mpsc::channel(); let (resume_tx, resume_rx) = mpsc::channel(); let (clock_tx, clock_rx) = mpsc::channel();
            let mut writer = rusqlite::Connection::open(&path).unwrap();
            let lock = writer.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
            let worker = std::thread::spawn(move || {
                WRITER_WAIT.with(|slot| *slot.borrow_mut() = Some((busy_tx, resume_rx)));
                let clock = || { clock_tx.send(()).unwrap(); 200 };
                match action {
                    "prepare" => core.forge_approval_prepare(&record.identity, &owner, 200, clock, || true).map(|_| ()),
                    "request" => core.forge_approval_request(&record, &owner, 200, clock, || true).map(|_| ()),
                    "decide" => core.forge_approval_decide(&owner, &answer, clock, || true).map(|_| ()),
                    "grant" => core.forge_write_grant_issue(&operation_id, &owner, &request, clock, || true).map(|_| ()),
                    "claim" => core.forge_approval_claim(&record, &owner, &ForgeDispatchAuthorization::Approval, clock, || true).map(|_| ()),
                    _ => unreachable!(),
                }
            });
            // SQLite itself confirms the worker reached BEGIN IMMEDIATE. An earlier
            // clock invocation is now observable regardless of thread scheduling.
            busy_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(clock_rx.try_recv(), Err(mpsc::TryRecvError::Empty), "{action} sampled before admission");
            lock.commit().unwrap(); resume_tx.send(()).unwrap();
            clock_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(worker.join().unwrap().is_err());
        }
    }
}
