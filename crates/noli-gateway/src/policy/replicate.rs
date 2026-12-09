//! Policy journal consumer and zero-setup solo-to-fleet publication.
use super::settings;
use crate::replica::{
    Authority, Domain, Operation, ReplicaError, journal,
    ops::{DesiredValue, PolicyValue},
};
use ed25519_dalek::SigningKey;
use rusqlite::{Connection, params};
use serde::Deserialize;

pub fn solo_group(author: &str) -> String {
    format!("solo.{author}")
}

/// Called under the native membership lock, before editing or exchanging.
/// Solo operations retain their signatures/history but are never offered to peers.
/// Publication is restart-safe: an already-signed equal group head is reused.
/// A journal taking its own history back from the fleet signs nothing yet
/// (`journal::signing_paused`); a later call publishes.
pub fn promote(
    db: &mut Connection,
    authority: &Authority,
    signer: &SigningKey,
    now_ms: i64,
) -> crate::replica::Result<()> {
    let solo = solo_group(&authority.local_author);
    if authority.group == solo {
        return Ok(());
    }
    let fields = {
        let mut query=db.prepare("SELECT h.profile,h.key FROM replica_policy_heads h JOIN replica_ops o ON o.author=h.author AND o.seq=h.seq WHERE o.group_id=?1 AND o.author=?2 ORDER BY h.profile,h.key")?;
        query
            .query_map(params![solo, authority.local_author], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    if fields.is_empty() || journal::signing_paused(db, authority)? {
        return Ok(());
    }
    for (profile, field) in fields {
        // Joining members have not advertised that they accept these fields
        // yet; the solo choice stays effective here until re-set for the fleet.
        if settings::needs_fleet_capability(&field) {
            continue;
        }
        let heads = journal::candidates(db, &profile, &field)?;
        let Some(local) = heads
            .iter()
            .find(|head| head.group == solo && head.id.author == authority.local_author)
        else {
            continue;
        };
        if !heads.iter().any(|head| {
            head.group == authority.group
                && head.id.author == authority.local_author
                && head.payload == local.payload
        }) {
            let value: PolicyValue = serde_json::from_value(local.payload.clone())?;
            append(
                db,
                authority,
                signer,
                value.profile,
                field.clone(),
                value.desired,
                now_ms,
            )?;
        }
        db.execute("DELETE FROM replica_policy_heads WHERE profile=?1 AND key=?2 AND author=?3 AND seq IN (SELECT seq FROM replica_ops WHERE group_id=?4 AND author=?3)",params![profile,field,authority.local_author,solo])?;
    }
    Ok(())
}

/// Retired signed history remains verifiable and acknowledged, but never projected.
/// `/cost_context/*` was replaced by native auto-compaction (`/auto_compaction`).
pub(crate) fn retired_operation(op: &Operation) -> crate::replica::Result<bool> {
    if op.domain != Domain::Policy
        || op.key != "/subagents_share_account" && !op.key.starts_with("/cost_context/")
    {
        return Ok(false);
    }
    let value: PolicyValue = PolicyValue::deserialize(&op.payload)?;
    if matches!(&value.desired, DesiredValue::Set(value) if !value.is_boolean()) {
        return Err(ReplicaError::Invalid);
    }
    // Reuse the same profile/boolean validation without admitting the retired
    // path to new local settings or changing the immutable signed payload.
    settings::validate_edit(
        &value.profile,
        "/keep_conversations_together",
        &value.desired,
    )
    .map_err(|_| ReplicaError::Invalid)?;
    Ok(true)
}

pub fn validate_operation(op: &Operation) -> crate::replica::Result<()> {
    if op.domain != Domain::Policy {
        return Err(ReplicaError::Invalid);
    }
    if retired_operation(op)? {
        return Ok(());
    }
    let value: PolicyValue = PolicyValue::deserialize(&op.payload)?;
    if settings::unknown_field(&op.key) {
        // A newer machine's setting: keep its chain flowing, apply it once known.
        return settings::validate_unknown_edit(&value.profile, &op.key, &value.desired)
            .map_err(|_| ReplicaError::Invalid);
    }
    if settings::canonical_field(&op.key).map_err(|_| ReplicaError::Invalid)? != op.key
        || settings::local_only(&op.key, &value.desired).map_err(|_| ReplicaError::Invalid)?
    {
        return Err(ReplicaError::Invalid);
    }
    settings::validate_edit(&value.profile, &op.key, &value.desired)
        .map_err(|_| ReplicaError::Invalid)
}

pub fn append(
    db: &mut Connection,
    authority: &Authority,
    signer: &SigningKey,
    profile: String,
    field: String,
    desired: DesiredValue,
    now_ms: i64,
) -> crate::replica::Result<Operation> {
    settings::validate_edit(&profile, &field, &desired).map_err(|_| ReplicaError::Invalid)?;
    if settings::local_only(&field, &desired).map_err(|_| ReplicaError::Invalid)? {
        return Err(ReplicaError::Invalid);
    }
    journal::append_with(
        db,
        authority,
        signer,
        Domain::Policy,
        field,
        serde_json::to_value(PolicyValue { profile, desired })?,
        now_ms,
        |tx, op| {
            journal::project_builtin(tx, op)?;
            tx.execute(
                "INSERT INTO replica_applied(domain,author,seq) VALUES (?1,?2,?3)",
                params![
                    op.domain.as_str(),
                    op.id.author,
                    i64::try_from(op.id.seq).map_err(|_| ReplicaError::Invalid)?
                ],
            )?;
            settings::materialize(tx, &authority.local_author, true)
                .map_err(|_| ReplicaError::Invalid)?;
            Ok(())
        },
    )
}

/// Seed exactly once, only before any explicit role choice, preserving signed causality.
pub fn seed_default(
    db: &mut Connection,
    authority: &Authority,
    signer: &SigningKey,
    model: super::ModelRef,
    now_ms: i64,
) -> crate::replica::Result<bool> {
    let policy = settings::snapshot(db, &authority.local_author)
        .map_err(|_| ReplicaError::Invalid)?
        .policy;
    let explicit: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM replica_policy_heads WHERE key LIKE '/roles/%' AND (profile='fleet' OR profile=?1))",
        [format!("machine:{}", authority.local_author)],
        |row| row.get(0),
    )?;
    // A journal still taking its own history back from the fleet may also be
    // missing the fleet's roles: seed nothing over them, and never fail
    // routing while it recovers.
    if !policy.roles.is_empty() || explicit || journal::signing_paused(db, authority)? {
        return Ok(false);
    }
    let route = super::RoleRoute {
        primary: model,
        effort: None,
        fallbacks: Vec::new(),
    };
    journal::append_with(
        db,
        authority,
        signer,
        Domain::Policy,
        "/roles/default".into(),
        serde_json::to_value(PolicyValue {
            profile: "fleet".into(),
            desired: DesiredValue::Set(serde_json::to_value(route)?),
        })?,
        now_ms,
        |tx, op| {
            journal::project_builtin(tx, op)?;
            tx.execute(
                "INSERT INTO replica_applied(domain,author,seq) VALUES (?1,?2,?3)",
                params![
                    op.domain.as_str(),
                    op.id.author,
                    i64::try_from(op.id.seq).map_err(|_| ReplicaError::Invalid)?
                ],
            )?;
            tx.execute(
                "INSERT INTO routing_role_suggestions(role,author,seq) VALUES ('default',?1,?2)",
                params![
                    op.id.author,
                    i64::try_from(op.id.seq).map_err(|_| ReplicaError::Invalid)?
                ],
            )?;
            settings::materialize(tx, &authority.local_author, true)
                .map_err(|_| ReplicaError::Invalid)?;
            Ok(())
        },
    )?;
    Ok(true)
}
