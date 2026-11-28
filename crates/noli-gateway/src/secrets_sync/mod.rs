//! End-to-end encrypted credentials and deterministic refresh ownership.
//!
//! Plain credentials cannot be passed to the journal's serialization boundary:
//! ```compile_fail
//! use noli_gateway::auth::SecretMaterial;
//! fn replicate(secret: &SecretMaterial) { let _ = serde_json::to_value(secret); }
//! ```
pub mod lease;
pub mod seal;

use crate::replica::{Authority, Domain, Operation, ReplicaError, domains, journal};
use lease::Lease;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use schemars::JsonSchema;
use seal::{SecretEnvelope, Version};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, thiserror::Error)]
pub enum SyncError {
    #[error("invalid credential sync record")]
    Invalid,
    #[error("credential encryption failed")]
    Crypto,
    #[error("this machine is not a credential recipient")]
    NotRecipient,
}
pub type Result<T, E = SyncError> = std::result::Result<T, E>;
/// Closed domain payload: only public keys, leases, ciphertext and status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SecretOp {
    Key {
        instance_id: String,
        public_key: [u8; 32],
    },
    Lease(Lease),
    Envelope(SecretEnvelope),
    /// A permanent deletion, or withdrawal retaining only the signed author.
    Withdraw {
        account_id: String,
        version: Version,
        /// Absent only in historical v11 operations; never emitted by current writers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        generation: Option<crate::replica::OpId>,
        retain_local: bool,
    },
    /// Only the retaining author can authorize sharing a withdrawn generation again.
    Reenable {
        account_id: String,
        withdrawal: crate::replica::OpId,
    },
    NeedsSignIn {
        account_id: String,
        version: Version,
        holder: String,
    },
    Grant {
        instance_id: String,
        granted: bool,
    },
}
impl SecretOp {
    pub fn key(&self) -> String {
        match self {
            Self::Key { instance_id, .. } => format!("key.{instance_id}"),
            Self::Lease(lease) => format!("lease.{}", lease.account_id),
            Self::Envelope(envelope) => format!("account.{}", envelope.account_id),
            Self::Withdraw { account_id, .. } => format!("withdraw.{account_id}"),
            Self::Reenable { account_id, .. } => format!("reenable.{account_id}"),
            Self::NeedsSignIn { account_id, .. } => format!("status.{account_id}"),
            Self::Grant { instance_id, .. } => format!("grant.{instance_id}"),
        }
    }
    pub fn validate(&self, author: &str, key: &str) -> Result<()> {
        if self.key() != key {
            return Err(SyncError::Invalid);
        }
        match self {
            Self::Grant { instance_id, .. } => {
                if !crate::replica::ops::identifier(instance_id) || instance_id == author {
                    return Err(SyncError::Invalid);
                }
            }
            Self::Key {
                instance_id,
                public_key,
            } => {
                if instance_id != author || *public_key == [0; 32] {
                    return Err(SyncError::Invalid);
                }
            }
            Self::Lease(lease) => {
                lease.validate()?;
                if lease.holder != author {
                    return Err(SyncError::Invalid);
                }
            }
            Self::Envelope(envelope) => {
                if envelope.author != author
                    || !valid_account_id(&envelope.account_id)
                    || envelope.version.epoch == 0
                    || envelope.version.sequence == 0
                    || envelope.recipients.is_empty()
                    || envelope.recipients.len() > crate::replica::ops::MAX_AUTHORS
                    || envelope.ciphertext.len() < 16
                {
                    return Err(SyncError::Invalid);
                }
                let mut previous = None;
                for recipient in &envelope.recipients {
                    if !crate::replica::ops::identifier(&recipient.instance_id)
                        || previous.is_some_and(|p| p >= &recipient.instance_id)
                        || recipient.sealed_key.ciphertext.len() != 48
                    {
                        return Err(SyncError::Invalid);
                    }
                    previous = Some(&recipient.instance_id);
                }
            }
            Self::Withdraw {
                account_id,
                version,
                generation,
                ..
            } => {
                if !valid_account_id(account_id)
                    || generation.as_ref().is_some_and(|id| !valid_op_id(id))
                    || version.epoch == 0
                    || version.epoch >= i64::MAX as u64
                    || version.sequence == 0
                {
                    return Err(SyncError::Invalid);
                }
            }
            Self::Reenable {
                account_id,
                withdrawal,
            } => {
                if !valid_account_id(account_id) || !valid_op_id(withdrawal) {
                    return Err(SyncError::Invalid);
                }
            }
            Self::NeedsSignIn {
                account_id,
                version,
                holder,
            } => {
                if holder != author
                    || !valid_account_id(account_id)
                    || version.epoch == 0
                    || version.sequence == 0
                {
                    return Err(SyncError::Invalid);
                }
            }
        }
        Ok(())
    }
}

// Inference IDs remain bare UUIDs; native forge credentials use one explicit
// namespace. Do not admit nested prefixes or UUID URNs as another namespace.
fn valid_account_id(account: &str) -> bool {
    let id = account.strip_prefix("forge:").unwrap_or(account);
    !id.contains(':') && uuid::Uuid::parse_str(id).is_ok()
}

fn valid_op_id(id: &crate::replica::OpId) -> bool {
    crate::replica::ops::identifier(&id.author) && id.seq > 0 && id.seq <= i64::MAX as u64
}

/// Publish only changes to this machine's effective native/domain authorization.
/// The signed author sequence orders a later grant after its prior revocation.
pub fn set_local_grant(
    db: &mut Connection,
    authority: &Authority,
    signer: &ed25519_dalek::SigningKey,
    subject: &str,
    granted: bool,
) -> crate::replica::Result<()> {
    let value = SecretOp::Grant {
        instance_id: subject.into(),
        granted,
    };
    // Compare with the latest grant this machine signed, applied or not: a
    // journal that took its own history back from the fleet may not have
    // applied it yet, and the projection alone would sign it again.
    let old: Option<bool> = db
        .query_row(
            "SELECT json_extract(payload_json,'$.granted') FROM replica_ops WHERE domain=?1 AND author=?2 AND group_id=?3 AND key=?4 ORDER BY seq DESC LIMIT 1",
            params![Domain::Secrets.as_str(), authority.local_author, authority.group, value.key()],
            |row| row.get(0),
        )
        .optional()?;
    if old == Some(granted) {
        return Ok(());
    }
    let op = journal::append(
        db,
        authority,
        signer,
        Domain::Secrets,
        value.key(),
        serde_json::to_value(value)?,
        crate::auth::lifecycle::now_ms(),
    )?;
    match journal::apply_with(db, authority, &op.id, apply) {
        // An earlier grant still waits for its predecessors: this one stays
        // pending and applies after it, as `apply_pending` does.
        Ok(_) | Err(ReplicaError::MissingContext) => Ok(()),
        Err(error) => Err(error),
    }
}

pub fn recipients(
    db: &Connection,
    authority: &Authority,
) -> crate::replica::Result<BTreeMap<String, [u8; 32]>> {
    let mut query =
        db.prepare("SELECT author,public_key FROM secret_sync_keys WHERE group_id=?1")?;
    let entries = query.query_map([&authority.group], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
    })?;
    let mut result = BTreeMap::new();
    let revoked: std::collections::BTreeSet<_> = revocations(db, authority, false)?
        .into_iter()
        .map(|(author, _)| author)
        .collect();
    for entry in entries {
        let (author, bytes) = entry?;
        if !revoked.contains(&author) && authority.authorize(db, &author, Domain::Secrets).is_ok() {
            result.insert(author, bytes.try_into().map_err(|_| ReplicaError::Invalid)?);
        }
    }
    Ok(result)
}
pub fn leases(db: &Connection, group: &str) -> crate::replica::Result<Vec<Lease>> {
    let mut query = db.prepare("SELECT lease_json FROM secret_sync_leases WHERE group_id=?1")?;
    query
        .query_map([group], |row| row.get::<_, String>(0))?
        .map(|value| Ok(serde_json::from_str(&value?)?))
        .collect()
}
/// This machine handed the renewal right of one lease epoch to another machine.
/// Local and never replicated (migration 0031): the holder must not renew that
/// epoch again, even after a restart, while the receiver claims the next one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseRelease {
    pub account_id: String,
    pub epoch: u64,
    pub released_to: String,
    pub released_ms: i64,
}
pub fn lease_releases(db: &Connection, group: &str) -> crate::replica::Result<Vec<LeaseRelease>> {
    let mut query = db.prepare("SELECT account_id,epoch,released_to,released_ms FROM secret_sync_lease_releases WHERE group_id=?1")?;
    let rows = query.query_map([group], |row| Ok(LeaseRelease {
        account_id: row.get(0)?, epoch: row_number(row, 1)?, released_to: row.get(2)?, released_ms: row.get(3)?,
    }))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}
pub fn release_lease(db: &Connection, group: &str, release: &LeaseRelease) -> crate::replica::Result<()> {
    db.execute("INSERT INTO secret_sync_lease_releases(group_id,account_id,epoch,released_to,released_ms) VALUES (?1,?2,?3,?4,?5) \
        ON CONFLICT(group_id,account_id) DO UPDATE SET epoch=excluded.epoch,released_to=excluded.released_to,released_ms=excluded.released_ms \
        WHERE epoch IS NOT excluded.epoch OR released_to IS NOT excluded.released_to",
        params![group, release.account_id, sql_number(release.epoch)?, release.released_to, release.released_ms])?;
    Ok(())
}
pub fn clear_lease_release(db: &Connection, group: &str, account: &str) -> crate::replica::Result<()> {
    db.execute("DELETE FROM secret_sync_lease_releases WHERE group_id=?1 AND account_id=?2", params![group, account])?;
    Ok(())
}
pub fn head(
    db: &Connection,
    group: &str,
    account: &str,
) -> crate::replica::Result<Option<SecretEnvelope>> {
    let value: Option<String> = db
        .query_row(
            "SELECT envelope_json FROM secret_sync_heads WHERE group_id=?1 AND account_id=?2",
            params![group, account],
            |row| row.get(0),
        )
        .optional()?;
    value
        .map(|value| serde_json::from_str(&value).map_err(ReplicaError::from))
        .transpose()
}

/// Durable deletion barrier; retained even after an explicit fleet republication.
#[derive(Debug, Clone)]
pub struct Withdrawal {
    pub account_id: String,
    pub version: Version,
    pub retain_local: bool,
    pub operation: crate::replica::OpId,
    pub installed: bool,
}

pub fn withdrawals(db: &Connection, group: &str) -> crate::replica::Result<Vec<Withdrawal>> {
    let mut query = db.prepare("SELECT account_id,epoch,sequence,retain_local,author,seq,installed FROM secret_sync_withdrawals WHERE group_id=?1")?;
    query
        .query_map([group], |row| {
            Ok(Withdrawal {
                account_id: row.get(0)?,
                version: Version {
                    epoch: row_number(row, 1)?,
                    sequence: row_number(row, 2)?,
                },
                retain_local: row.get(3)?,
                operation: crate::replica::OpId {
                    author: row.get(4)?,
                    seq: row_number(row, 5)?,
                },
                installed: row.get(6)?,
            })
        })?
        .map(|row| row.map_err(ReplicaError::from))
        .collect()
}

pub fn withdrawal(
    db: &Connection,
    group: &str,
    account: &str,
) -> crate::replica::Result<Option<Withdrawal>> {
    db.query_row("SELECT epoch,sequence,retain_local,author,seq,installed FROM secret_sync_withdrawals WHERE group_id=?1 AND account_id=?2", params![group, account], |row| Ok(Withdrawal {
        account_id: account.into(),
        version: Version { epoch: row_number(row, 0)?, sequence: row_number(row, 1)? },
        retain_local: row.get(2)?,
        operation: crate::replica::OpId { author: row.get(3)?, seq: row_number(row, 4)? },
        installed: row.get(5)?,
    })).optional().map_err(ReplicaError::from)
}

pub fn head_id(
    db: &Connection,
    group: &str,
    account: &str,
) -> crate::replica::Result<Option<crate::replica::OpId>> {
    db.query_row(
        "SELECT author,seq FROM secret_sync_heads WHERE group_id=?1 AND account_id=?2",
        params![group, account],
        |row| {
            Ok(crate::replica::OpId {
                author: row.get(0)?,
                seq: row_number(row, 1)?,
            })
        },
    )
    .optional()
    .map_err(ReplicaError::from)
}

pub fn withdrawn_generation(
    db: &Connection,
    withdrawal: &Withdrawal,
) -> crate::replica::Result<crate::replica::OpId> {
    let op = journal::operation(db, &withdrawal.operation)?.ok_or(ReplicaError::Invalid)?;
    match serde_json::from_value(op.payload)? {
        SecretOp::Withdraw {
            generation: Some(generation),
            ..
        } => Ok(generation),
        // The projected, already-admitted v11 barrier itself is the authority
        // for its retaining author to finish deletion after an upgrade.
        SecretOp::Withdraw {
            generation: None, ..
        } if applied(db, &op.id)? => Ok(op.id),
        _ => Err(ReplicaError::Invalid),
    }
}

pub fn mark_installed(
    db: &Connection,
    group: &str,
    account: &str,
    generation: &crate::replica::OpId,
) -> crate::replica::Result<()> {
    db.execute("INSERT INTO secret_sync_installed(group_id,account_id,author,seq) VALUES (?1,?2,?3,?4) ON CONFLICT(group_id,account_id) DO UPDATE SET author=excluded.author,seq=excluded.seq", params![group, account, generation.author, sql_number(generation.seq)?])?;
    Ok(())
}

/// Generation membership is the account-specific control grant, not domain membership.
fn authorized_withdrawal(
    db: &Connection,
    op: &Operation,
    account: &str,
    generation: &crate::replica::OpId,
) -> crate::replica::Result<bool> {
    if !observes(op, generation) {
        return Ok(false);
    }
    let Some(source) = journal::operation(db, generation)? else {
        return Err(ReplicaError::MissingContext);
    };
    if source.group != op.group || source.domain != Domain::Secrets {
        return Ok(false);
    }
    let envelope = match serde_json::from_value(source.payload)? {
        SecretOp::Envelope(envelope) => envelope,
        SecretOp::Withdraw {
            account_id,
            generation: None,
            retain_local: true,
            ..
        } => {
            return Ok(account_id == account
                && source.id.author == op.id.author
                && applied(db, &source.id)?
                && withdrawal(db, &op.group, account)?
                    .is_some_and(|old| old.operation == source.id));
        }
        _ => return Ok(false),
    };
    Ok(envelope.account_id == account
        && observes(op, generation)
        && (generation.author == op.id.author
            || envelope
                .recipients
                .iter()
                .any(|r| r.instance_id == op.id.author)))
}

fn observes(op: &Operation, id: &crate::replica::OpId) -> bool {
    op.context.get(&id.author).is_some_and(|seq| *seq >= id.seq)
}

fn applied(db: &Connection, id: &crate::replica::OpId) -> crate::replica::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM replica_applied WHERE domain=?1 AND author=?2 AND seq=?3)",
        params![Domain::Secrets.as_str(), id.author, sql_number(id.seq)?],
        |row| row.get(0),
    )
    .map_err(ReplicaError::from)
}

/// Context orders effects on the same account (or non-account projection key).
/// Unrelated missing observations must not stall independent credentials/keys.
/// Check every pending predecessor, not only the context maximum: a later
/// unrelated receipt does not mean an earlier deferred effect was applied.
fn require_dependencies(db: &Connection, op: &Operation) -> crate::replica::Result<()> {
    let account = op
        .payload
        .get("account_id")
        .and_then(serde_json::Value::as_str);
    let mut query = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM replica_pending pending
        JOIN replica_ops predecessor ON predecessor.rowid=pending.op_rowid
        WHERE predecessor.group_id=?1 AND pending.domain=?2
        AND pending.author=?3 AND pending.seq<=?4
        AND (predecessor.key=?5 OR json_extract(predecessor.payload_json,'$.account_id')=?6))")?;
    for (author, seq) in &op.context {
        if query.query_row(
            params![
                op.group,
                Domain::Secrets.as_str(),
                author,
                sql_number(*seq)?,
                op.key,
                account
            ],
            |row| row.get::<_, bool>(0),
        )? {
            return Err(ReplicaError::MissingContext);
        }
    }
    Ok(())
}

pub fn reenabled(
    db: &Connection,
    group: &str,
    withdrawal: &Withdrawal,
) -> crate::replica::Result<Option<crate::replica::OpId>> {
    db.query_row("SELECT author,seq FROM secret_sync_reenabled WHERE group_id=?1 AND account_id=?2 AND withdrawal_author=?3 AND withdrawal_seq=?4", params![group, withdrawal.account_id, withdrawal.operation.author, sql_number(withdrawal.operation.seq)?], |row| Ok(crate::replica::OpId { author: row.get(0)?, seq: row_number(row, 1)? })).optional().map_err(ReplicaError::from)
}

fn follows_withdrawal(
    db: &Connection,
    op: &Operation,
    version: Version,
    withdrawal: &Withdrawal,
) -> crate::replica::Result<bool> {
    Ok(withdrawal.retain_local
        && version.epoch > withdrawal.version.epoch
        && observes(op, &withdrawal.operation)
        && reenabled(db, &op.group, withdrawal)?.is_some_and(|id| observes(op, &id)))
}
pub fn newer(version: Version, author: &str, old: Version, old_author: &str) -> bool {
    version.epoch > old.epoch
        || (version.epoch == old.epoch
            && (author < old_author || (author == old_author && version.sequence > old.sequence)))
}

/// The durable outbox holds only ciphertext. Its installed bit is acknowledged
/// after the fenced vault write; replay after a crash is safe and idempotent.
pub fn apply(tx: &Transaction<'_>, op: &Operation) -> crate::replica::Result<()> {
    if op.domain != Domain::Secrets {
        return Err(ReplicaError::Invalid);
    }
    let payload: SecretOp = serde_json::from_value(op.payload.clone())?;
    payload
        .validate(&op.id.author, &op.key)
        .map_err(|_| ReplicaError::Invalid)?;
    require_dependencies(tx, op)?;
    match payload {
        SecretOp::Key {
            instance_id,
            public_key,
        } => {
            tx.execute("INSERT INTO secret_sync_keys(group_id,author,public_key) VALUES (?1,?2,?3) ON CONFLICT(group_id,author) DO UPDATE SET public_key=excluded.public_key", params![op.group, instance_id, public_key.as_slice()])?;
        }
        SecretOp::Lease(lease) => {
            let old: Option<String> = tx
                .query_row(
                    "SELECT lease_json FROM secret_sync_leases WHERE group_id=?1 AND account_id=?2",
                    params![op.group, lease.account_id],
                    |row| row.get(0),
                )
                .optional()?;
            let old: Option<Lease> = old.map(|value| serde_json::from_str(&value)).transpose()?;
            if old.as_ref().is_none_or(|old| lease.outranks(old)) {
                tx.execute("INSERT INTO secret_sync_leases(group_id,account_id,lease_json) VALUES (?1,?2,?3) ON CONFLICT(group_id,account_id) DO UPDATE SET lease_json=excluded.lease_json", params![op.group, lease.account_id, serde_json::to_string(&lease)?])?;
            }
        }
        SecretOp::Envelope(envelope) => {
            if let Some(withdrawal) = withdrawal(tx, &op.group, &envelope.account_id)?
                && !follows_withdrawal(tx, op, envelope.version, &withdrawal)?
            {
                return Ok(());
            }
            if !lease_matches(
                tx,
                &op.group,
                &envelope.account_id,
                envelope.version.epoch,
                &envelope.author,
            )? {
                return Ok(());
            }
            if head(tx, &op.group, &envelope.account_id)?
                .as_ref()
                .is_none_or(|old| {
                    newer(envelope.version, &envelope.author, old.version, &old.author)
                })
            {
                tx.execute("INSERT INTO secret_sync_heads(group_id,account_id,author,seq,envelope_json,installed) VALUES (?1,?2,?3,?4,?5,0) ON CONFLICT(group_id,account_id) DO UPDATE SET author=excluded.author,seq=excluded.seq,envelope_json=excluded.envelope_json,installed=0", params![op.group, envelope.account_id, op.id.author, sql_number(op.id.seq)?, serde_json::to_string(&envelope)?])?;
                tx.execute("UPDATE secret_sync_withdrawals SET installed=1 WHERE group_id=?1 AND account_id=?2", params![op.group, envelope.account_id])?;
            }
        }
        SecretOp::Withdraw {
            account_id,
            version,
            retain_local,
            generation,
        } => {
            let previous = withdrawal(tx, &op.group, &account_id)?;
            if previous.as_ref().is_some_and(|old| old.operation == op.id) {
                return Ok(());
            }
            // Missing generation is accepted only as immutable v11 history. A new
            // generation-less operation cannot create or replace a barrier.
            let Some(generation) = generation else {
                return Ok(());
            };
            if !authorized_withdrawal(tx, op, &account_id, &generation)? {
                return Ok(());
            }
            let current = head_id(tx, &op.group, &account_id)?;
            let continuing = if let Some(old) = previous.as_ref() {
                old.retain_local
                    && old.operation.author == op.id.author
                    && observes(op, &old.operation)
                    && withdrawn_generation(tx, old)? == generation
            } else {
                false
            };
            if current.as_ref() != Some(&generation) && !(current.is_none() && continuing) {
                if !applied(tx, &generation)? {
                    return Err(ReplicaError::MissingContext);
                }
                return Ok(());
            }
            if previous.as_ref().is_some_and(|old| {
                !old.retain_local
                    || (retain_local
                        && !newer(version, &op.id.author, old.version, &old.operation.author))
            }) {
                return Ok(());
            }
            tx.execute("INSERT INTO secret_sync_withdrawals(group_id,account_id,epoch,sequence,retain_local,author,seq,installed) VALUES (?1,?2,?3,?4,?5,?6,?7,0) ON CONFLICT(group_id,account_id) DO UPDATE SET epoch=excluded.epoch,sequence=excluded.sequence,retain_local=excluded.retain_local,author=excluded.author,seq=excluded.seq,installed=0", params![op.group, account_id, sql_number(version.epoch)?, sql_number(version.sequence)?, retain_local, op.id.author, sql_number(op.id.seq)?])?;
            tx.execute(
                "DELETE FROM secret_sync_reenabled WHERE group_id=?1 AND account_id=?2",
                params![op.group, account_id],
            )?;
            tx.execute(
                "DELETE FROM secret_sync_heads WHERE group_id=?1 AND account_id=?2",
                params![op.group, account_id],
            )?;
            tx.execute(
                "DELETE FROM secret_sync_status WHERE group_id=?1 AND account_id=?2",
                params![op.group, account_id],
            )?;
        }
        SecretOp::Reenable {
            account_id,
            withdrawal: reference,
        } => {
            if reference.author != op.id.author || !observes(op, &reference) {
                return Ok(());
            }
            if !applied(tx, &reference)? {
                return Err(ReplicaError::MissingContext);
            }
            if let Some(barrier) = withdrawal(tx, &op.group, &account_id)?
                && barrier.retain_local
                && barrier.operation == reference
            {
                tx.execute("INSERT INTO secret_sync_reenabled(group_id,account_id,withdrawal_author,withdrawal_seq,author,seq) VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(group_id,account_id) DO UPDATE SET withdrawal_author=excluded.withdrawal_author,withdrawal_seq=excluded.withdrawal_seq,author=excluded.author,seq=excluded.seq", params![op.group, account_id, reference.author, sql_number(reference.seq)?, op.id.author, sql_number(op.id.seq)?])?;
            }
        }
        SecretOp::NeedsSignIn {
            account_id,
            version,
            holder,
        } => {
            if !lease_matches(tx, &op.group, &account_id, version.epoch, &holder)? {
                return Ok(());
            }
            let old: Option<(u64, String, u64)> = tx.query_row("SELECT epoch,holder,sequence FROM secret_sync_status WHERE group_id=?1 AND account_id=?2", params![op.group, account_id], |row| Ok((row_number(row, 0)?, row.get(1)?, row_number(row, 2)?))).optional()?;
            if old.is_none_or(|(epoch, author, sequence)| {
                newer(version, &holder, Version { epoch, sequence }, &author)
            }) {
                tx.execute("INSERT INTO secret_sync_status(group_id,account_id,epoch,holder,sequence,needs_sign_in,op_author,op_seq) VALUES (?1,?2,?3,?4,?5,1,?6,?7) ON CONFLICT(group_id,account_id) DO UPDATE SET epoch=excluded.epoch,holder=excluded.holder,sequence=excluded.sequence,op_author=excluded.op_author,op_seq=excluded.op_seq", params![op.group, account_id, sql_number(version.epoch)?, holder, sql_number(version.sequence)?, op.id.author, sql_number(op.id.seq)?])?;
            }
        }
        SecretOp::Grant {
            instance_id,
            granted,
        } => {
            tx.execute("INSERT INTO secret_sync_grants(group_id,subject,author,seq,granted,handled) VALUES (?1,?2,?3,?4,?5,0) ON CONFLICT(group_id,subject,author) DO UPDATE SET seq=excluded.seq,granted=excluded.granted,handled=0 WHERE excluded.seq>secret_sync_grants.seq", params![op.group, instance_id, op.id.author, sql_number(op.id.seq)?, granted])?;
        }
    }
    Ok(())
}

pub fn apply_pending(db: &mut Connection, authority: &Authority) -> crate::replica::Result<()> {
    domains::offer_defaults(db, authority, crate::auth::lifecycle::now_ms())?;
    loop {
        let mut after = None;
        let mut progress = false;
        loop {
            let ids = journal::ready_after(
                db,
                authority,
                Domain::Secrets,
                crate::replica::exchange::MAX_PAGE_OPS,
                after.as_ref(),
            )?;
            if ids.is_empty() {
                break;
            }
            for id in &ids {
                match journal::apply_with(db, authority, id, |tx, op| {
                    // Admission is continuing authority, not just a valid signature
                    // or an old grant to receive this account generation.
                    if op.id.author != authority.local_author
                        && revocations(tx, authority, false)?
                            .iter()
                            .any(|(author, _)| author == &op.id.author)
                    {
                        return Err(ReplicaError::Unauthorized);
                    }
                    apply(tx, op)
                }) {
                    Ok(applied) => progress |= applied,
                    Err(ReplicaError::MissingContext | ReplicaError::Unauthorized) => {}
                    Err(error) => return Err(error),
                }
            }
            after = ids.into_iter().last();
        }
        if !progress {
            break;
        }
    }
    Ok(())
}

pub fn sql_number(value: u64) -> crate::replica::Result<i64> {
    i64::try_from(value).map_err(|_| ReplicaError::Invalid)
}
pub fn row_number(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(index)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
}

fn lease_matches(
    db: &Connection,
    group: &str,
    account: &str,
    epoch: u64,
    holder: &str,
) -> crate::replica::Result<bool> {
    Ok(leases(db, group)?
        .iter()
        .any(|lease| lease.account_id == account && lease.epoch == epoch && lease.holder == holder))
}

/// Each issuer's newest signed grant supersedes its prior revocation. Independent
/// issuers retain their veto; a revoked issuer cannot impose an exclusion.
pub fn revocations(
    db: &Connection,
    authority: &Authority,
    pending_only: bool,
) -> crate::replica::Result<Vec<(String, crate::replica::OpId)>> {
    let mut query = db.prepare("SELECT subject,author,seq FROM secret_sync_grants WHERE group_id=?1 AND granted=0 AND (?2=0 OR handled=0)")?;
    let entries = query.query_map(params![authority.group, pending_only], |row| {
        Ok((
            row.get::<_, String>(0)?,
            crate::replica::OpId {
                author: row.get(1)?,
                seq: row_number(row, 2)?,
            },
        ))
    })?;
    let mut result = Vec::new();
    for entry in entries {
        let (revoked, id) = entry?;
        if let Ok(key) = authority.authorize(db, &id.author, Domain::Secrets) {
            journal::operation(db, &id)?
                .ok_or(ReplicaError::Invalid)?
                .verify(&key)?;
            result.push((revoked, id));
        }
    }
    Ok(result)
}
