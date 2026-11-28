//! SQLite journal operations run on GatewayStore's single writer connection.
use std::collections::{BTreeMap, BTreeSet};

use ed25519_dalek::SigningKey;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::Value;

use super::domains::{Authority, offer_defaults, require_grant};
use super::exchange::{Envelope, MAX_PAGE_BYTES, MAX_PAGE_OPS};
use super::ops::{
    DomainAuthors, DomainFrontiers, Frontier, OpId, Operation, PolicyConflict, PolicyValue,
};
use super::{Domain, ReplicaError, Result};

const COLUMNS: &str = "author,seq,group_id,domain,key,payload_json,context_json,signature";

fn sql_seq(seq: u64) -> Result<i64> {
    i64::try_from(seq).map_err(|_| ReplicaError::Invalid)
}
fn row_seq(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(index)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
}

pub(crate) fn row_operation(row: &rusqlite::Row<'_>) -> rusqlite::Result<Operation> {
    fn json<T: serde::de::DeserializeOwned>(
        row: &rusqlite::Row<'_>,
        index: usize,
    ) -> rusqlite::Result<T> {
        serde_json::from_str(&row.get::<_, String>(index)?).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                index,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })
    }
    let domain: String = row.get(3)?;
    let domain = Domain::ALL
        .into_iter()
        .find(|candidate| candidate.as_str() == domain)
        .ok_or(rusqlite::Error::InvalidQuery)?;
    Ok(Operation {
        id: OpId {
            author: row.get(0)?,
            seq: row_seq(row, 1)?,
        },
        group: row.get(2)?,
        domain,
        key: row.get(4)?,
        payload: json(row, 5)?,
        context: json(row, 6)?,
        signature: row.get(7)?,
    })
}

pub fn operation(db: &Connection, id: &OpId) -> Result<Option<Operation>> {
    Ok(db
        .query_row(
            &format!("SELECT {COLUMNS} FROM replica_ops WHERE author=?1 AND seq=?2"),
            params![id.author, sql_seq(id.seq)?],
            row_operation,
        )
        .optional()?)
}

pub fn frontier(db: &Connection, domain: Domain) -> Result<Frontier> {
    let mut query =
        db.prepare("SELECT author,max_seq FROM replica_heads WHERE domain=?1")?;
    Ok(query
        .query_map([domain.as_str()], |row| Ok((row.get(0)?, row_seq(row, 1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn frontiers(db: &Connection) -> Result<DomainFrontiers> {
    Domain::ALL
        .into_iter()
        .map(|domain| Ok((domain, frontier(db, domain)?)))
        .collect()
}

/// Application context excludes foreign operations that were merely received.
/// Revoked authors cannot become new dependencies. Own sequence continuity is
/// retained separately so a receive frontier never skips an unseen operation.
fn append_context(db: &Connection, authority: &Authority, domain: Domain) -> Result<Frontier> {
    let mut context = Frontier::new();
    if !domain.commutative() {
        let mut query = db.prepare("SELECT o.author,o.seq,o.context_json FROM replica_ops o JOIN (SELECT author,MAX(seq) seq FROM replica_applied WHERE domain=?1 GROUP BY author) a ON a.author=o.author AND a.seq=o.seq WHERE o.domain=?1 AND o.group_id=?2")?;
        let mut rows = query.query(params![domain.as_str(), authority.group])?;
        while let Some(row) = rows.next()? {
            let author: String = row.get(0)?;
            if !authorized(db, authority, &author, domain)? {
                continue;
            }
            let seq = row_seq(row, 1)?;
            let observed: Frontier = serde_json::from_str(&row.get::<_, String>(2)?)?;
            for (author, seq) in observed.into_iter().chain(std::iter::once((author, seq))) {
                context
                    .entry(author)
                    .and_modify(|old| *old = (*old).max(seq))
                    .or_insert(seq);
            }
        }
    }
    let prior = prior(db, domain, &authority.local_author, &authority.group)?;
    if prior != 0 {
        if !domain.commutative() {
            let previous: String = db.query_row(
                "SELECT context_json FROM replica_ops WHERE author=?1 AND seq=?2",
                params![authority.local_author, sql_seq(prior)?],
                |row| row.get(0),
            )?;
            let previous: Frontier = serde_json::from_str(&previous)?;
            for (author, seq) in previous {
                context
                    .entry(author)
                    .and_modify(|old| *old = (*old).max(seq))
                    .or_insert(seq);
            }
        }
        context.insert(authority.local_author.clone(), prior);
    }
    Ok(context)
}

fn authorized(
    db: &Connection,
    authority: &Authority,
    author: &str,
    domain: Domain,
) -> Result<bool> {
    match authority.authorize(db, author, domain) {
        Ok(_) => Ok(true),
        Err(ReplicaError::Unauthorized) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether this machine must not sign a new operation yet. A journal that was
/// lost, or restored from an older copy, no longer knows which sequence
/// numbers this author already signed: a new operation would reuse one, or
/// break its own domain chain, and every member would refuse it. Members hold
/// what this author signed, so it signs nothing while
/// - it holds none of its own history and has not heard from a member yet: a
///   new machine and a lost journal look the same until then; or
/// - a member holds more of its own history than it does, in a domain that
///   member still offers. `receive` takes that history back.
///
/// Members this machine withholds every domain from cannot hold or return
/// its history and do not count; one with no grant rows yet is offered the
/// defaults.
pub fn signing_paused(db: &Connection, authority: &Authority) -> Result<bool> {
    if authority.members.is_empty() { return Ok(false); }
    let members = serde_json::to_string(&authority.members.keys().collect::<Vec<_>>())?;
    Ok(db.query_row(
        "WITH members(peer) AS (SELECT value FROM json_each(?1) m WHERE NOT EXISTS(SELECT 1 FROM replica_domain_grants g WHERE g.peer=m.value)
            OR EXISTS(SELECT 1 FROM replica_domain_grants g WHERE g.peer=m.value AND g.revoked_ms IS NULL))
        SELECT (NOT EXISTS(SELECT 1 FROM replica_heads WHERE author=?2)
                AND EXISTS(SELECT 1 FROM members)
                AND NOT EXISTS(SELECT 1 FROM replica_peer_domains d JOIN members m ON m.peer=d.peer)
                AND NOT EXISTS(SELECT 1 FROM replica_frontier f JOIN members m ON m.peer=f.peer))
            OR EXISTS(SELECT 1 FROM replica_frontier f JOIN members m ON m.peer=f.peer
                JOIN replica_peer_domains d ON d.peer=f.peer AND d.domain=f.domain
                WHERE f.author=?2 AND f.max_seq > COALESCE((SELECT h.max_seq FROM replica_heads h WHERE h.domain=f.domain AND h.author=?2),0))",
        params![members, authority.local_author],
        |row| row.get(0),
    )?)
}

/// Allocates the next author sequence and durably commits the signed operation.
/// The native identity is never generated or persisted in gateway.db.
pub fn append(
    db: &mut Connection,
    authority: &Authority,
    signer: &SigningKey,
    domain: Domain,
    key: String,
    payload: Value,
    now_ms: i64,
) -> Result<Operation> {
    append_with(
        db,
        authority,
        signer,
        domain,
        key,
        payload,
        now_ms,
        |_, _| Ok(()),
    )
}

/// Append and project under one commit. A failed projection leaves neither a signed op nor a receipt.
#[allow(clippy::too_many_arguments)]
pub fn append_with(
    db: &mut Connection,
    authority: &Authority,
    signer: &SigningKey,
    domain: Domain,
    key: String,
    payload: Value,
    now_ms: i64,
    project: impl FnOnce(&Transaction<'_>, &Operation) -> Result<()>,
) -> Result<Operation> {
    if signer.verifying_key() != authority.local_key {
        return Err(ReplicaError::Signature);
    }
    let tx = db.transaction()?;
    let op = append_in_transaction(&tx, authority, signer, domain, key, payload, now_ms)?;
    project(&tx, &op)?;
    tx.commit()?;
    Ok(op)
}

/// Allows a domain outbox and its signed journal operation to commit together.
pub fn append_in_transaction(
    tx: &Transaction<'_>,
    authority: &Authority,
    signer: &SigningKey,
    domain: Domain,
    key: String,
    payload: Value,
    now_ms: i64,
) -> Result<Operation> {
    if signer.verifying_key() != authority.local_key {
        return Err(ReplicaError::Signature);
    }
    if signing_paused(tx, authority)? {
        return Err(ReplicaError::Recovering);
    }
    offer_defaults(tx, authority, now_ms)?;
    let max = tx.query_row(
        "SELECT COALESCE(MAX(max_seq),0) FROM replica_heads WHERE author=?1",
        [&authority.local_author],
        |row| row_seq(row, 0),
    )?;
    let mut op = Operation {
        id: OpId {
            author: authority.local_author.clone(),
            seq: max.checked_add(1).ok_or(ReplicaError::Invalid)?,
        },
        group: authority.group.clone(),
        domain,
        key,
        payload,
        context: append_context(tx, authority, domain)?,
        signature: String::new(),
    };
    op.sign(signer)?;
    if op.encoded_len()? + 2 > MAX_PAGE_BYTES {
        return Err(ReplicaError::TooLarge);
    }
    insert(tx, &op, now_ms)?;
    Ok(op)
}

fn insert(db: &Connection, op: &Operation, now_ms: i64) -> Result<()> {
    if op.domain == Domain::Usage
        && matches!(
            super::usage::validate_operation(op)?,
            super::usage::UsageEvent::Attempt(_)
        )
    {
        let prior: Option<String> = db.query_row(
            "SELECT payload_json FROM replica_ops WHERE domain='gateway.usage' AND author=?1 AND key=?2 LIMIT 1",
            params![op.id.author, op.key], |row| row.get(0),
        ).optional()?;
        if let Some(prior) = prior {
            let prior: Value = serde_json::from_str(&prior)?;
            if prior != op.payload {
                return Err(ReplicaError::Equivocation);
            }
        }
    }
    db.execute("INSERT INTO replica_ops(author,seq,group_id,domain,key,payload_json,context_json,signature,received_ms) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![op.id.author, sql_seq(op.id.seq)?, op.group, op.domain.as_str(), op.key, serde_json::to_string(&op.payload)?, serde_json::to_string(&op.context)?, op.signature, now_ms])?;
    Ok(())
}

/// Read-only no-op probe over this peer's bounded receipts. A `true` result
/// only requests a writer pass; that pass revalidates everything atomically.
/// The host prepares membership defaults before using this probe on a reader.
pub fn receive_needed(db: &Connection, authority: &Authority, peer: &str, envelope: &Envelope) -> Result<bool> {
    // Non-empty envelopes must go to the writer, which validates once under
    // its current authorization fence. Do not repeat payload sizing here.
    if !envelope.operations.is_empty() { return Ok(true); }
    envelope.validate(authority, peer)?;
    receipt_changes_needed(db, peer, envelope)
}

fn receipt_changes_needed(db: &Connection, peer: &str, envelope: &Envelope) -> Result<bool> {
    let mut offered = DomainAuthors::new();
    for (domain, authors) in &envelope.authors {
        if super::domains::has_grant(db, peer, *domain)? {
            offered.insert(*domain, authors.clone());
        }
    }
    if peer_authors(db, peer)? != offered { return Ok(true); }
    // Exact, not only higher: a receipt that falls (a lost journal) must be stored too.
    let held = peer_frontier(db, peer)?;
    Ok(envelope.frontier.iter().filter(|(domain, _)| offered.contains_key(domain))
        .any(|(domain, frontier)| held.get(domain) != Some(frontier)))
}

/// Commit accepted operations, per-op rejection records and this transport's
/// offers atomically. A revoked forwarded author never poisons unrelated work.
/// Rejected ids do not advance receive frontiers; reauthorization can catch up.
/// A peer's receipt is what it holds now, not the most it ever held: a peer
/// whose journal was lost advertises less, and pages from the old receipt
/// would start past what it holds, so it could chain none of them.
pub fn receive(
    db: &mut Connection,
    authority: &Authority,
    peer: &str,
    envelope: &Envelope,
    now_ms: i64,
) -> Result<usize> {
    envelope.validate(authority, peer)?;
    if envelope.operations.is_empty() && !super::domains::defaults_missing(db, authority)? && !receipt_changes_needed(db, peer, envelope)? {
        return Ok(0);
    }
    let tx = db.transaction()?;
    offer_defaults(&tx, authority, now_ms)?;
    let mut inserted = 0;
    for op in &envelope.operations {
        require_grant(&tx, peer, op.domain)?;
        let key = match authority.authorize(&tx, &op.id.author, op.domain) {
            Ok(key) => key,
            Err(ReplicaError::Unauthorized) => {
                op.validate()?;
                tx.execute("INSERT OR IGNORE INTO replica_rejected(peer,domain,author,seq,received_ms) VALUES (?1,?2,?3,?4,?5)", params![peer, op.domain.as_str(), op.id.author, sql_seq(op.id.seq)?, now_ms])?;
                continue;
            }
            Err(error) => return Err(error),
        };
        if op.group != authority.group {
            return Err(ReplicaError::Unauthorized);
        }
        op.verify(&key)?;
        if op.domain == Domain::Usage && op.id.seq <= super::compaction::base(&tx, &op.id.author, &op.group)? {
            continue;
        }
        if let Some(existing) = operation(&tx, &op.id)? {
            if existing != *op {
                return Err(ReplicaError::Equivocation);
            }
            continue;
        }
        // Members echo this author's own operations only to a journal that is
        // behind them: it lost them. They carry this machine's own signature
        // (verified above) and keep their own chain; take them back.
        validate_context(&tx, op)?;
        insert(&tx, op, now_ms)?;
        inserted += 1;
    }
    let mut offered = Vec::new();
    for (domain, frontier) in &envelope.frontier {
        // Unshared domains cannot change receipts used by the sender.
        if !super::domains::has_grant(&tx, peer, *domain)? {
            continue;
        }
        offered.push(domain.as_str());
        tx.execute(
            "INSERT INTO replica_peer_domains(peer,domain,authors_json) VALUES (?1,?2,?3) ON CONFLICT(peer,domain) DO UPDATE SET authors_json=excluded.authors_json WHERE authors_json<>excluded.authors_json",
            params![peer, domain.as_str(), serde_json::to_string(envelope.authors.get(domain).ok_or(ReplicaError::Invalid)?)?],
        )?;
        tx.execute(
            "DELETE FROM replica_frontier WHERE peer=?1 AND domain=?2 AND author NOT IN (SELECT value FROM json_each(?3))",
            params![peer, domain.as_str(), serde_json::to_string(&frontier.keys().collect::<Vec<_>>())?],
        )?;
        for (author, seq) in frontier {
            tx.execute("INSERT INTO replica_frontier(peer,domain,author,max_seq) VALUES (?1,?2,?3,?4) ON CONFLICT(peer,domain,author) DO UPDATE SET max_seq=excluded.max_seq WHERE excluded.max_seq<>max_seq",
                params![peer, domain.as_str(), author, sql_seq(*seq)?])?;
        }
    }
    tx.execute("DELETE FROM replica_peer_domains WHERE peer=?1 AND domain NOT IN (SELECT value FROM json_each(?2))", params![peer, serde_json::to_string(&offered)?])?;
    tx.commit()?;
    Ok(inserted)
}

fn validate_context(db: &Connection, op: &Operation) -> Result<()> {
    // Foreign entries are the authorized writer's signed observations, not
    // transferable grants or a demand to obtain/apply that author's payload.
    // Enforce only the author's gap-free domain chain for durable max receipts.
    let prior = prior(db, op.domain, &op.id.author, &op.group)?;
    if prior >= op.id.seq || op.context.get(&op.id.author).copied().unwrap_or(0) != prior {
        return Err(ReplicaError::MissingContext);
    }
    if !op.domain.commutative() && prior != 0 {
        let previous: String = db.query_row(
            "SELECT context_json FROM replica_ops WHERE author=?1 AND seq=?2",
            params![op.id.author, sql_seq(prior)?],
            |row| row.get(0),
        )?;
        let previous: Frontier = serde_json::from_str(&previous)?;
        if previous
            .iter()
            .any(|(author, seq)| op.context.get(author).copied().unwrap_or(0) < *seq)
        {
            return Err(ReplicaError::Invalid);
        }
    }
    Ok(())
}

pub(crate) fn prior(db: &Connection, domain: Domain, author: &str, group: &str) -> Result<u64> {
    Ok(db.query_row(
        "SELECT MAX(COALESCE((SELECT MAX(seq) FROM replica_ops WHERE domain=?1 AND author=?2 AND group_id=?3),0),COALESCE((SELECT through_seq FROM replica_usage_bases WHERE ?1='gateway.usage' AND author=?2 AND group_id=?3),0))",
        params![domain.as_str(), author, group],
        |row| row_seq(row, 0),
    )?)
}

/// Apply a consumer effect and receipt in the SAME SQLite transaction. External
/// side effects need a transactional outbox, never a callback that acknowledges
/// first. Authorization and signature are rechecked even for duplicate apply.
pub fn apply_with(
    db: &mut Connection,
    authority: &Authority,
    id: &OpId,
    apply: impl FnOnce(&Transaction<'_>, &Operation) -> Result<()>,
) -> Result<bool> {
    let tx = db.transaction()?;
    let applied = apply_in_transaction(&tx, authority, id, apply)?;
    tx.commit()?;
    Ok(applied)
}

/// One durable commit per pass, with the same per-operation rollback boundary.
/// A rejected operation rolls back only its own projection; earlier receipts
/// still commit before the error is returned, as with individual apply calls.
pub fn apply_batch(
    db: &mut Connection,
    authority: &Authority,
    ids: &[OpId],
    mut apply: impl FnMut(&Transaction<'_>, &Operation) -> Result<()>,
) -> Result<usize> {
    if ids.is_empty() { return Ok(0); }
    let tx = db.transaction()?;
    let mut count = 0;
    for id in ids {
        tx.execute_batch("SAVEPOINT replica_apply_op")?;
        match apply_in_transaction(&tx, authority, id, |tx, op| apply(tx, op)) {
            Ok(applied) => {
                tx.execute_batch("RELEASE replica_apply_op")?;
                count += usize::from(applied);
            }
            Err(error) => {
                tx.execute_batch("ROLLBACK TO replica_apply_op; RELEASE replica_apply_op")?;
                tx.commit()?;
                return Err(error);
            }
        }
    }
    tx.commit()?;
    Ok(count)
}

fn apply_in_transaction(
    tx: &Transaction<'_>,
    authority: &Authority,
    id: &OpId,
    apply: impl FnOnce(&Transaction<'_>, &Operation) -> Result<()>,
) -> Result<bool> {
    let op = operation(tx, id)?.ok_or(ReplicaError::Invalid)?;
    if op.group != authority.group {
        return Err(ReplicaError::Unauthorized);
    }
    op.verify(&authority.authorize(tx, &id.author, op.domain)?)?;
    let applied: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM replica_applied WHERE domain=?1 AND author=?2 AND seq=?3)",
        params![op.domain.as_str(), id.author, sql_seq(id.seq)?],
        |row| row.get(0),
    )?;
    if applied {
        return Ok(false);
    }
    apply(tx, &op)?;
    tx.execute(
        "INSERT INTO replica_applied(domain,author,seq) VALUES (?1,?2,?3)",
        params![op.domain.as_str(), id.author, sql_seq(id.seq)?],
    )?;
    Ok(true)
}

pub fn apply_builtin(db: &mut Connection, authority: &Authority, id: &OpId) -> Result<bool> {
    apply_with(db, authority, id, project_builtin)
}

/// Built-in durable projection; caller owns the transaction and receipt.
pub fn project_builtin(tx: &Transaction<'_>, op: &Operation) -> Result<()> {
    match op.domain {
        Domain::Policy => {
            if crate::policy::replicate::retired_operation(op)? {
                return Ok(());
            }
            let value: PolicyValue<serde::de::IgnoredAny> = PolicyValue::deserialize(&op.payload)?;
            let heads = candidates(tx, &value.profile, &op.key)?;
            // Concurrent heads remain visible, and late predecessors must not
            // resurrect after their successor was applied without that payload.
            let dominated = heads
                .iter()
                .any(|head| head.context.get(&op.id.author).copied().unwrap_or(0) >= op.id.seq);
            if dominated {
                return Ok(());
            }
            for head in heads {
                if op.context.get(&head.id.author).copied().unwrap_or(0) >= head.id.seq {
                    tx.execute("DELETE FROM replica_policy_heads WHERE profile=?1 AND key=?2 AND author=?3 AND seq=?4", params![value.profile, op.key, head.id.author, sql_seq(head.id.seq)?])?;
                }
            }
            tx.execute(
                "INSERT INTO replica_policy_heads(profile,key,author,seq) VALUES (?1,?2,?3,?4)",
                params![value.profile, op.key, op.id.author, sql_seq(op.id.seq)?],
            )?;
            Ok(())
        }
        Domain::Usage => super::usage::apply(tx, op),
        Domain::UsageProjects => super::projects::apply(tx, op),
        Domain::Serve => super::serve::ServeOffer::deserialize(&op.payload)?.validate(&op.key),
        Domain::Secrets => Err(ReplicaError::ConsumerRequired),
    }
}

pub fn pending(db: &Connection, domain: Domain, limit: usize) -> Result<Vec<OpId>> {
    let mut query = db.prepare("SELECT author,seq FROM replica_pending WHERE domain=?1 ORDER BY op_rowid LIMIT ?2")?;
    Ok(query
        .query_map(
            params![domain.as_str(), limit.min(MAX_PAGE_OPS) as i64],
            |row| {
                Ok(OpId {
                    author: row.get(0)?,
                    seq: row_seq(row, 1)?,
                })
            },
        )?
        .collect::<rusqlite::Result<_>>()?)
}

/// Bounded runnable queue. Receipt continuity is already checked; neither
/// commutative usage nor policy projection waits for foreign application.
pub fn ready(
    db: &Connection,
    authority: &Authority,
    domain: Domain,
    limit: usize,
) -> Result<Vec<OpId>> {
    ready_after(db, authority, domain, limit, None)
}

/// Page a runnable queue without letting consumer-deferred operations hide later work.
pub fn ready_after(
    db: &Connection,
    authority: &Authority,
    domain: Domain,
    limit: usize,
    after: Option<&OpId>,
) -> Result<Vec<OpId>> {
    let mut authors = vec![authority.local_author.as_str()];
    for member in authority.members.values() {
        if super::domains::has_grant(db, &member.transport, domain)? {
            authors.push(member.author.as_str());
        }
    }
    let mut query = db.prepare("SELECT p.author,p.seq FROM replica_pending p JOIN replica_ops o ON o.rowid=p.op_rowid
        WHERE p.domain=?1 AND o.group_id=?2 AND p.author IN (SELECT value FROM json_each(?3))
        AND (?5 IS NULL OR p.op_rowid > COALESCE((SELECT rowid FROM replica_ops WHERE author=?5 AND seq=?6),0))
        ORDER BY p.op_rowid LIMIT ?4")?;
    Ok(query
        .query_map(
            params![
                domain.as_str(),
                authority.group,
                serde_json::to_string(&authors)?,
                limit.min(MAX_PAGE_OPS) as i64,
                after.map(|id| id.author.as_str()),
                after.map(|id| sql_seq(id.seq)).transpose()?,
            ],
            |row| {
                Ok(OpId {
                    author: row.get(0)?,
                    seq: row_seq(row, 1)?,
                })
            },
        )?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn candidates(db: &Connection, profile: &str, key: &str) -> Result<Vec<Operation>> {
    let mut query = db.prepare("SELECT o.author,o.seq,o.group_id,o.domain,o.key,o.payload_json,o.context_json,o.signature FROM replica_ops o JOIN replica_policy_heads h ON h.author=o.author AND h.seq=o.seq WHERE h.profile=?1 AND h.key=?2 ORDER BY o.author,o.seq")?;
    Ok(query
        .query_map(params![profile, key], row_operation)?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn policy_conflicts(db: &Connection) -> Result<Vec<PolicyConflict>> {
    let mut query = db.prepare("SELECT profile,key FROM replica_policy_heads GROUP BY profile,key HAVING COUNT(*)>1 ORDER BY profile,key")?;
    let keys = query
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    keys.into_iter()
        .map(|(profile, field)| {
            Ok(PolicyConflict {
                candidates: candidates(db, &profile, &field)?,
                profile,
                field,
            })
        })
        .collect()
}

pub fn peer_frontier(db: &Connection, peer: &str) -> Result<DomainFrontiers> {
    let mut result = BTreeMap::new();
    for domain in Domain::ALL {
        let offered: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM replica_peer_domains WHERE peer=?1 AND domain=?2)",
            params![peer, domain.as_str()],
            |row| row.get(0),
        )?;
        if !offered {
            continue;
        }
        let mut query =
            db.prepare("SELECT author,max_seq FROM replica_frontier WHERE peer=?1 AND domain=?2")?;
        let values = query
            .query_map(params![peer, domain.as_str()], |row| {
                Ok((row.get(0)?, row_seq(row, 1)?))
            })?
            .collect::<rusqlite::Result<Frontier>>()?;
        result.insert(domain, values);
    }
    Ok(result)
}

pub fn peer_authors(db: &Connection, peer: &str) -> Result<DomainAuthors> {
    let mut authors = DomainAuthors::new();
    for domain in Domain::ALL {
        let encoded: Option<String> = db
            .query_row(
                "SELECT authors_json FROM replica_peer_domains WHERE peer=?1 AND domain=?2",
                params![peer, domain.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(encoded) = encoded {
            authors.insert(domain, serde_json::from_str::<BTreeSet<String>>(&encoded)?);
        }
    }
    Ok(authors)
}
