//! Gateway domain grants supplement, and never replace, native sync membership.
use std::collections::BTreeMap;

use ed25519_dalek::VerifyingKey;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{ReplicaError, Result};

/// Independently revocable replication capabilities; Serve is legacy-only.
/// UsageProjects is internal: it inherits the Usage grant (see [`Domain::grant`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Domain {
    #[serde(rename = "gateway.policy")]
    Policy,
    #[serde(rename = "gateway.usage")]
    Usage,
    #[serde(rename = "gateway.secrets")]
    Secrets,
    #[serde(rename = "gateway.serve")]
    Serve,
    /// Signed project display metadata for usage rows.
    #[serde(rename = "gateway.usage_projects")]
    UsageProjects,
}

impl Domain {
    pub const ALL: [Self; 5] = [Self::Policy, Self::Usage, Self::Secrets, Self::Serve, Self::UsageProjects];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Policy => "gateway.policy",
            Self::Usage => "gateway.usage",
            Self::Secrets => "gateway.secrets",
            Self::Serve => "gateway.serve",
            Self::UsageProjects => "gateway.usage_projects",
        }
    }

    /// The durable grant authorizing this domain. UsageProjects describes
    /// usage rows and inherits exactly the Usage grant: it has no grant row of
    /// its own, so it can never be shared or withheld independently of Usage.
    pub const fn grant(self) -> Self {
        match self {
            Self::UsageProjects => Self::Usage,
            domain => domain,
        }
    }

    /// Commutative domains sign only their own-author predecessor and never
    /// depend on foreign application order.
    pub(crate) const fn commutative(self) -> bool {
        matches!(self, Self::Usage | Self::UsageProjects)
    }
}

/// Public identity already authorized by the host's native sync membership.
#[derive(Debug, Clone)]
pub struct Member {
    pub transport: String,
    pub author: String,
    pub key: VerifyingKey,
}

/// A point-in-time membership view. The host must hold its membership lock
/// until the journal transaction completes, including at application time.
#[derive(Debug, Clone)]
pub struct Authority {
    pub group: String,
    pub local_author: String,
    pub local_key: VerifyingKey,
    pub members: BTreeMap<String, Member>,
}

impl Authority {
    pub fn peer(&self, transport: &str) -> Result<&Member> {
        self.members
            .get(transport)
            .ok_or(ReplicaError::Unauthorized)
    }

    pub fn author(&self, author: &str) -> Result<&Member> {
        self.members
            .values()
            .find(|member| member.author == author)
            .ok_or(ReplicaError::Unauthorized)
    }

    pub(crate) fn authorize(
        &self,
        db: &Connection,
        author: &str,
        domain: Domain,
    ) -> Result<VerifyingKey> {
        if author == self.local_author {
            return Ok(self.local_key);
        }
        let member = self.author(author)?;
        require_grant(db, &member.transport, domain)?;
        Ok(member.key)
    }
}

/// Existing grants, including revocations, require no initialization writes.
pub fn defaults_missing(db: &Connection, authority: &Authority) -> Result<bool> {
    let mut query = db.prepare("SELECT COUNT(*) FROM replica_domain_grants WHERE peer=?1 AND domain IN ('gateway.policy','gateway.usage','gateway.secrets')")?;
    for peer in authority.members.keys() {
        if query.query_row([peer], |row| row.get::<_, usize>(0))? != 3 { return Ok(true); }
    }
    Ok(false)
}

/// Install default offers only for explicitly authorized native members.
/// INSERT OR IGNORE preserves independent domain revocations across restart,
/// exchange, and native membership reauthorization.
pub fn offer_defaults(db: &Connection, authority: &Authority, now_ms: i64) -> Result<()> {
    if !defaults_missing(db, authority)? { return Ok(()); }
    for peer in authority.members.keys() {
        for domain in [Domain::Policy, Domain::Usage, Domain::Secrets] {
            db.execute(
                "INSERT OR IGNORE INTO replica_domain_grants(peer,domain,granted_ms,revoked_ms) VALUES (?1,?2,?3,NULL)",
                params![peer, domain.as_str(), now_ms],
            )?;
        }
    }
    Ok(())
}

/// Only a target-local administrator may call this after explicit confirmation.
/// Inherited domains have no grant of their own and are rejected.
pub fn set_grant(
    db: &Connection,
    authority: &Authority,
    peer: &str,
    domain: Domain,
    granted: bool,
    now_ms: i64,
) -> Result<()> {
    authority.peer(peer)?;
    if domain.grant() != domain {
        return Err(ReplicaError::Invalid);
    }
    db.execute(
        "INSERT INTO replica_domain_grants(peer,domain,granted_ms,revoked_ms) VALUES (?1,?2,?3,?4)
         ON CONFLICT(peer,domain) DO UPDATE SET granted_ms=CASE WHEN ?4 IS NULL THEN ?3 ELSE granted_ms END,revoked_ms=?4",
        params![peer, domain.as_str(), now_ms, (!granted).then_some(now_ms)],
    )?;
    Ok(())
}

pub fn has_grant(db: &Connection, peer: &str, domain: Domain) -> Result<bool> {
    Ok(db
        .query_row(
            "SELECT revoked_ms IS NULL FROM replica_domain_grants WHERE peer=?1 AND domain=?2",
            params![peer, domain.grant().as_str()],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

pub fn require_grant(db: &Connection, peer: &str, domain: Domain) -> Result<()> {
    if has_grant(db, peer, domain)? {
        Ok(())
    } else {
        Err(ReplicaError::Unauthorized)
    }
}
