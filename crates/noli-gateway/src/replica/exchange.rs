//! Bounded deltas over an authenticated Mesh-only host transport.
use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::domains::{Authority, has_grant};
use super::journal::{frontier, row_operation};
use super::ops::{DomainAuthors, DomainFrontiers, MAX_AUTHORS, Operation, identifier};
use super::{Domain, ReplicaError, Result};

pub const MAX_PAGE_OPS: usize = 256;
pub const MAX_PAGE_BYTES: usize = 1024 * 1024;
pub const PROTOCOL: u32 = 1;

/// The opaque GatewaySyncPayload contains exactly this envelope. Both directions
/// carry durable receive frontiers and optional bounded operations; transport
/// identity, never a claimed sender string, selects the membership grant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub protocol: u32,
    pub group: String,
    pub sender: String,
    pub frontier: DomainFrontiers,
    /// Original authors this peer currently accepts in each offered domain.
    /// These offers are transport-authenticated, never replicated authority.
    pub authors: DomainAuthors,
    pub operations: Vec<Operation>,
    pub more: bool,
}

impl Envelope {
    pub fn validate(&self, authority: &Authority, peer: &str) -> Result<()> {
        let member = authority.peer(peer)?;
        if self.protocol != PROTOCOL {
            return Err(ReplicaError::Invalid);
        }
        if self.group != authority.group || self.sender != member.author {
            return Err(ReplicaError::Unauthorized);
        }
        if self.authors.keys().ne(self.frontier.keys()) {
            return Err(ReplicaError::Invalid);
        }
        for authors in self.authors.values() {
            if authors.len() > MAX_AUTHORS || authors.iter().any(|author| !identifier(author)) {
                return Err(ReplicaError::Invalid);
            }
        }
        for values in self.frontier.values() {
            if values.len() > MAX_AUTHORS
                || values
                    .iter()
                    .any(|(author, seq)| !identifier(author) || *seq == 0 || *seq > i64::MAX as u64)
            {
                return Err(ReplicaError::Invalid);
            }
        }
        let mut sizes = BTreeMap::<Domain, (usize, usize)>::new();
        for op in &self.operations {
            let (count, bytes) = sizes.entry(op.domain).or_insert((0, 2));
            *bytes += op.encoded_len()? + usize::from(*count > 0);
            *count += 1;
            if *count > MAX_PAGE_OPS || *bytes > MAX_PAGE_BYTES {
                return Err(ReplicaError::TooLarge);
            }
        }
        Ok(())
    }
}

/// Per-author ordered pages. Foreign causal observations never require relaying
/// a revoked author's payload. Fresh recipient author offers prevent rejected
/// history from consuming every bounded page and starving a live author.
pub fn page(
    db: &Connection,
    authority: &Authority,
    peer: &str,
    known: &DomainFrontiers,
    accepted: &DomainAuthors,
) -> Result<Envelope> {
    authority.peer(peer)?;
    let mut envelope = Envelope {
        protocol: PROTOCOL,
        group: authority.group.clone(),
        sender: authority.local_author.clone(),
        frontier: BTreeMap::new(),
        authors: author_offers(db, authority, peer)?,
        operations: Vec::new(),
        more: false,
    };
    for domain in Domain::ALL {
        if !has_grant(db, peer, domain)? {
            continue;
        }
        envelope.frontier.insert(domain, frontier(db, domain)?);
        // Missing domain means the receiver did not offer it (or this is the
        // initial handshake), NOT an empty history to fill unsolicited.
        if !known.contains_key(&domain) {
            continue;
        }
        let mut delivered = known.get(&domain).cloned().unwrap_or_default();
        // Seek each accepted author's missing sequence range. Merge only rowids
        // before loading payloads, preserving the old journal insertion order.
        // Receive enforces increasing seq within each author's domain chain,
        // so its sequence order is also its rowid order.
        let mut candidates = Vec::new();
        let mut query = db.prepare("SELECT rowid FROM replica_ops INDEXED BY replica_ops_domain WHERE domain=?1 AND author=?2 AND seq>?3 AND group_id=?4 ORDER BY seq LIMIT ?5")?;
        if let Some(authors) = accepted.get(&domain) {
            for author in authors {
                if authority.authorize(db, author, domain).is_err() { continue; }
                let seq = delivered.get(author).copied().unwrap_or(0);
                let seq = i64::try_from(seq).unwrap_or(i64::MAX);
                candidates.extend(query.query_map(rusqlite::params![domain.as_str(), author, seq, authority.group, (MAX_PAGE_OPS + 1) as i64], |row| row.get::<_, i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?);
            }
        }
        candidates.sort_unstable();
        let mut query = db.prepare("SELECT author,seq,group_id,domain,key,payload_json,context_json,signature FROM replica_ops WHERE rowid=?1")?;
        let mut count = 0;
        let mut bytes = 2;
        for rowid in candidates {
            // Candidate predicates already enforce group, author, grant and
            // sequence. The lookahead only establishes `more`; never parse it.
            if count == MAX_PAGE_OPS { envelope.more = true; break; }
            let op = query.query_row([rowid], row_operation)?;
            if op.context.get(&op.id.author).copied().unwrap_or(0)
                > delivered.get(&op.id.author).copied().unwrap_or(0)
            {
                return Err(ReplicaError::MissingContext);
            }
            let next_bytes = bytes + op.encoded_len()? + usize::from(count > 0);
            if next_bytes > MAX_PAGE_BYTES {
                envelope.more = true;
                break;
            }
            bytes = next_bytes;
            count += 1;
            delivered.insert(op.id.author.clone(), op.id.seq);
            envelope.operations.push(op);
        }
    }
    Ok(envelope)
}

pub fn author_offers(db: &Connection, authority: &Authority, peer: &str) -> Result<DomainAuthors> {
    authority.peer(peer)?;
    let mut offers = DomainAuthors::new();
    for domain in Domain::ALL {
        if !has_grant(db, peer, domain)? {
            continue;
        }
        let mut authors = BTreeSet::from([authority.local_author.clone()]);
        for member in authority.members.values() {
            if has_grant(db, &member.transport, domain)? {
                authors.insert(member.author.clone());
            }
        }
        if authors.len() > MAX_AUTHORS {
            return Err(ReplicaError::TooLarge);
        }
        offers.insert(domain, authors);
    }
    Ok(offers)
}
