//! Signed project display metadata for usage rows (`gateway.usage_projects`).
//!
//! Usage rows reference projects by the caller machine's own project id. That
//! machine (the operation author) publishes the project's display name,
//! canonical upstream repository key and compact icon as one operation per
//! changed project, keyed by project id. The signed author identity
//! (`Operation.id.author`) is the only origin: payloads carry no origin field
//! a forwarder could spoof.
//!
//! The domain inherits the Usage grant exactly (`Domain::grant`) and keeps its
//! own causal chain, so usage compaction and checkpoints are unaffected.
//!
//! `replica_usage_projects` (migration 0040) projects the newest applied
//! operation per (origin, project id) and references the journal payload
//! rather than storing it twice. Rows persist after a project is removed or an
//! origin is revoked: historical usage still names those projects, and
//! [`lookup`] filters origins by the CURRENT Usage grant instead of deleting
//! history. Superseded operations stay in the journal because peers need the
//! gap-free author chain; they grow with metadata edits, never with usage.
use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::SigningKey;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Authority, Domain, Operation, ReplicaError, Result, journal, ops::identifier};

/// Upper bound of one [`lookup`] batch.
pub const MAX_LOOKUP_KEYS: usize = 64;
/// Encoded `data:` URL bound of the published 32px thumbnail.
pub const MAX_ICON_DATA_URL_BYTES: usize = 16 * 1024;
/// The only published icon size: the default 32px square thumbnail.
pub const ICON_SIZE: u32 = 32;
pub const MAX_NAME_BYTES: usize = 512;
pub const MAX_REPOSITORY_KEY_BYTES: usize = 512;
const ICON_PREFIX: &str = "data:image/png;base64,";
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
const PNG_IEND: [u8; 12] = [0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82];

/// Display-safe project metadata: no filesystem paths, remote URLs,
/// credentials or thread content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectMetadata {
    pub name: String,
    /// The existing canonical normalized upstream key (`host/path`, lowercased).
    pub repository_key: Option<String>,
    pub icon: Option<ProjectIcon>,
}

/// The default 32px PNG thumbnail only; never full-size icon variants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectIcon {
    /// SHA-256 of the original source bytes, 64 lowercase hexadecimal digits.
    pub source_hash: String,
    /// `data:image/png;base64,…`, a 32×32 PNG of at most 16 KiB encoded.
    pub data_url: String,
}

pub fn validate_project_id(id: &str) -> bool {
    identifier(id)
}

impl ProjectMetadata {
    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty()
            || self.name.len() > MAX_NAME_BYTES
            || self.name.chars().any(char::is_control)
            || self.repository_key.as_deref().is_some_and(|key| !repository_key(key))
        {
            return Err(ReplicaError::Invalid);
        }
        self.icon.as_ref().map_or(Ok(()), ProjectIcon::validate)
    }
}

/// A normalized `host/path` key; rejects anything resembling a remote URL or
/// carrying user information, so a credential can never be replicated.
fn repository_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_REPOSITORY_KEY_BYTES
        && key.contains('/')
        && !key.starts_with('/')
        && !key.ends_with('/')
        && !key.contains("://")
        && !key.contains('@')
        && !key.chars().any(|c| c.is_whitespace() || c.is_control() || c.is_uppercase())
}

impl ProjectIcon {
    pub fn validate(&self) -> Result<()> {
        let hash = self.source_hash.as_bytes();
        if hash.len() != 64 || !hash.iter().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b)) {
            return Err(ReplicaError::Invalid);
        }
        if self.data_url.len() > MAX_ICON_DATA_URL_BYTES {
            return Err(ReplicaError::TooLarge);
        }
        let png = self
            .data_url
            .strip_prefix(ICON_PREFIX)
            .and_then(|encoded| STANDARD.decode(encoded).ok())
            .ok_or(ReplicaError::Invalid)?;
        if png_dimensions(&png) != Some((ICON_SIZE, ICON_SIZE)) || !png.ends_with(&PNG_IEND) {
            return Err(ReplicaError::Invalid);
        }
        Ok(())
    }
}

/// Signature, then IHDR as the first chunk (PNG requires it).
fn png_dimensions(png: &[u8]) -> Option<(u32, u32)> {
    let header = png.get(..24)?;
    if header[..8] != PNG_SIGNATURE || header[8..12] != 13u32.to_be_bytes() || &header[12..16] != b"IHDR" {
        return None;
    }
    let dimension = |at: usize| u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
    Some((dimension(16), dimension(20)))
}

/// The payload is the metadata alone; the key is the owning project id.
pub fn validate_operation(op: &Operation) -> Result<ProjectMetadata> {
    if op.domain != Domain::UsageProjects || !validate_project_id(&op.key) {
        return Err(ReplicaError::Invalid);
    }
    let metadata = ProjectMetadata::deserialize(&op.payload)?;
    metadata.validate()?;
    Ok(metadata)
}

/// The projected operation's group and metadata for one (origin, project).
fn current(db: &Connection, origin: &str, project: &str) -> Result<Option<(u64, String, ProjectMetadata)>> {
    let row = db
        .query_row(
            "SELECT p.seq,o.group_id,o.payload_json FROM replica_usage_projects p JOIN replica_ops o ON o.author=p.origin AND o.seq=p.seq WHERE p.origin=?1 AND p.project_id=?2",
            params![origin, project],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
        )
        .optional()?;
    let Some((seq, group, payload)) = row else { return Ok(None) };
    let seq = u64::try_from(seq).map_err(|_| ReplicaError::Invalid)?;
    Ok(Some((seq, group, serde_json::from_str(&payload)?)))
}

/// Moves the projection to `seq` if it is newer. Returns whether the displayed
/// metadata changed; an older or already-projected operation writes nothing.
fn project(tx: &Transaction<'_>, origin: &str, project_id: &str, seq: u64, metadata: &ProjectMetadata) -> Result<bool> {
    let seq_sql = i64::try_from(seq).map_err(|_| ReplicaError::Invalid)?;
    match current(tx, origin, project_id)? {
        Some((projected, _, _)) if projected >= seq => Ok(false),
        Some((_, _, old)) => {
            tx.execute(
                "UPDATE replica_usage_projects SET seq=?3 WHERE origin=?1 AND project_id=?2 AND seq<?3",
                params![origin, project_id, seq_sql],
            )?;
            Ok(old != *metadata)
        }
        None => {
            tx.execute(
                "INSERT INTO replica_usage_projects(origin,project_id,seq) VALUES (?1,?2,?3)",
                params![origin, project_id, seq_sql],
            )?;
            Ok(true)
        }
    }
}

/// Usage readers resolve names from this projection; wake them through the
/// usage revision (`GatewayStore::subscribe_usage_revision`).
fn bump_usage_revision(tx: &Transaction<'_>) -> Result<()> {
    tx.execute("UPDATE usage_projection_meta SET revision=revision+1 WHERE singleton=1", [])?;
    Ok(())
}

/// Receive consumer, called by `journal::project_builtin` inside the
/// operation's apply transaction: projection and receipt commit together.
pub fn apply(tx: &Transaction<'_>, op: &Operation) -> Result<()> {
    let metadata = validate_operation(op)?;
    if project(tx, &op.id.author, &op.key, op.id.seq, &metadata)? {
        bump_usage_revision(tx)?;
    }
    Ok(())
}

/// Signs and projects every changed local project in one transaction on the
/// caller's pinned replica connection. Unchanged values (same metadata already
/// published in this group) write nothing; so does the standalone policy
/// editor's unpaired `solo.` group, which is not a fleet. Every value is
/// validated before anything is written. Returns whether anything changed.
pub fn publish(
    db: &mut Connection,
    authority: &Authority,
    signer: &SigningKey,
    values: &[(String, ProjectMetadata)],
    now_ms: i64,
) -> Result<bool> {
    if signer.verifying_key() != authority.local_key {
        return Err(ReplicaError::Signature);
    }
    let mut ids = BTreeSet::new();
    for (id, metadata) in values {
        if !validate_project_id(id) || !ids.insert(id.as_str()) {
            return Err(ReplicaError::Invalid);
        }
        metadata.validate()?;
    }
    if values.is_empty() || authority.group.strip_prefix("solo.") == Some(authority.local_author.as_str()) {
        return Ok(false);
    }
    let tx = db.transaction()?;
    let mut published = false;
    let mut displayed = false;
    for (id, metadata) in values {
        if let Some((_, group, old)) = current(&tx, &authority.local_author, id)?
            && group == authority.group
            && old == *metadata
        {
            continue;
        }
        let op = journal::append_in_transaction(
            &tx,
            authority,
            signer,
            Domain::UsageProjects,
            id.clone(),
            serde_json::to_value(metadata)?,
            now_ms,
        )?;
        displayed |= project(&tx, &op.id.author, id, op.id.seq, metadata)?;
        tx.execute(
            "INSERT INTO replica_applied(domain,author,seq) VALUES (?1,?2,?3)",
            params![op.domain.as_str(), op.id.author, i64::try_from(op.id.seq).map_err(|_| ReplicaError::Invalid)?],
        )?;
        published = true;
    }
    if !published {
        // Only reads ran: ending the transaction writes nothing.
        return Ok(false);
    }
    if displayed {
        bump_usage_revision(&tx)?;
    }
    tx.commit()?;
    Ok(true)
}

/// Metadata for usage row keys `(origin author, project id)`, exact-key
/// primary-key reads only. Unknown rows and malformed keys have no result.
/// Only this machine's projects and origins CURRENTLY authorized for Usage are
/// returned; a revoked or departed origin's retained rows stay hidden.
pub fn lookup(
    db: &Connection,
    authority: &Authority,
    keys: &[(String, String)],
) -> Result<Vec<(String, String, ProjectMetadata)>> {
    if keys.len() > MAX_LOOKUP_KEYS {
        return Err(ReplicaError::TooLarge);
    }
    let mut visible = BTreeMap::<&str, bool>::new();
    let mut seen = BTreeSet::new();
    let mut query = db.prepare(
        "SELECT o.payload_json FROM replica_usage_projects p JOIN replica_ops o ON o.author=p.origin AND o.seq=p.seq WHERE p.origin=?1 AND p.project_id=?2",
    )?;
    let mut rows = Vec::new();
    for (origin, project) in keys {
        if !identifier(origin) || !validate_project_id(project) || !seen.insert((origin, project)) {
            continue;
        }
        let allowed = match visible.get(origin.as_str()) {
            Some(allowed) => *allowed,
            None => {
                let allowed = match authority.authorize(db, origin, Domain::UsageProjects) {
                    Ok(_) => true,
                    Err(ReplicaError::Unauthorized) => false,
                    Err(error) => return Err(error),
                };
                visible.insert(origin.as_str(), allowed);
                allowed
            }
        };
        if !allowed {
            continue;
        }
        if let Some(payload) = query
            .query_row(params![origin, project], |row| row.get::<_, String>(0))
            .optional()?
        {
            rows.push((origin.clone(), project.clone(), payload));
        }
    }
    let mut found = Vec::with_capacity(rows.len());
    for (origin, project, payload) in rows {
        found.push((origin, project, serde_json::from_str(&payload)?));
    }
    Ok(found)
}
