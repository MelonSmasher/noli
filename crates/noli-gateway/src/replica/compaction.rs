//! Usage-only signed bootstrap bases. Checkpoints are not journal operations:
//! author sequence allocation and the other domains' causal chains are unchanged.
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, Signer, SigningKey};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{Authority, Domain, Frontier, ReplicaError, Result, domains, journal, usage};
use crate::ledger::{
    aggregate::{self as core, Bucket, Resolution, Sum, Totals},
    retention,
};

pub const MAX_CHECKPOINT_BYTES: usize = 16 * 1024 * 1024;
const MAX_DECODED_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    pub author: String,
    pub group: String,
    pub through_seq: u64,
    /// Base64 Zstandard-compressed JSON; signatures cover the encoded bytes.
    pub payload: String,
    pub signature: String,
}

// Tuple rows avoid repeating field names for permanently retained contributions.
#[derive(Default, Serialize, Deserialize)]
struct Payload {
    rollups: Vec<(Resolution, i64, String, Totals)>,
    callers: Vec<(String, String, Option<String>, i64, PackedTotals)>,
}
#[derive(Serialize, Deserialize)]
struct PackedTotals([u64; 3], [[u64; 8]; 11], Vec<(u32, u64)>, Vec<(u32, u64)>, #[serde(default)] [u64; 2]);
impl PackedTotals {
    fn pack(t: &Totals) -> Self {
        let sums = [
            &t.input,
            &t.output,
            &t.cache_read,
            &t.cache_write,
            &t.reasoning,
            &t.cache_write_5m,
            &t.cache_write_1h,
            &t.images,
            &t.web_search_calls,
            &t.api,
            &t.subscription,
        ];
        Self(
            [t.requests, t.attempts, t.failures],
            sums.map(|s| {
                [
                    s.value,
                    s.known,
                    s.unknown,
                    s.estimated,
                    s.zero_by_contract,
                    s.not_applicable,
                    s.complete,
                    s.partial,
                ]
            }),
            t.ttft.iter().map(|(&a, &b)| (a, b)).collect(),
            t.latency.iter().map(|(&a, &b)| (a, b)).collect(),
            [t.api.pricing_partial, t.subscription.pricing_partial],
        )
    }
    fn unpack(&self) -> Totals {
        let mut t = Totals {
            requests: self.0[0],
            attempts: self.0[1],
            failures: self.0[2],
            ..Totals::default()
        };
        let sums = [
            &mut t.input,
            &mut t.output,
            &mut t.cache_read,
            &mut t.cache_write,
            &mut t.reasoning,
            &mut t.cache_write_5m,
            &mut t.cache_write_1h,
            &mut t.images,
            &mut t.web_search_calls,
            &mut t.api,
            &mut t.subscription,
        ];
        for (s, v) in sums.into_iter().zip(self.1) {
            *s = Sum {
                value: v[0],
                known: v[1],
                unknown: v[2],
                estimated: v[3],
                zero_by_contract: v[4],
                not_applicable: v[5],
                complete: v[6],
                partial: v[7],
                pricing_partial: 0,
            };
        }
        t.api.pricing_partial = self.4[0];
        t.subscription.pricing_partial = self.4[1];
        t.ttft = self.2.iter().copied().collect();
        t.latency = self.3.iter().copied().collect();
        t
    }
}

impl Checkpoint {
    fn signable(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "noli.gateway.replica.usage_checkpoint.v1",
            &self.author,
            &self.group,
            self.through_seq,
            &self.payload,
        ))?)
    }
    fn decode(&self) -> Result<Payload> {
        if self.payload.len() > MAX_CHECKPOINT_BYTES {
            return Err(ReplicaError::TooLarge);
        }
        let compressed = STANDARD
            .decode(&self.payload)
            .map_err(|_| ReplicaError::Invalid)?;
        let decoder = zstd::stream::read::Decoder::new(compressed.as_slice())
            .map_err(|_| ReplicaError::Invalid)?;
        let mut bytes = Vec::new();
        decoder
            .take(MAX_DECODED_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ReplicaError::Invalid)?;
        if bytes.len() as u64 > MAX_DECODED_BYTES {
            return Err(ReplicaError::TooLarge);
        }
        Ok(serde_json::from_slice(&bytes)?)
    }
    fn verify(&self, db: &Connection, authority: &Authority) -> Result<()> {
        if self.group != authority.group
            || !super::ops::identifier(&self.author)
            || self.through_seq == 0
            || self.through_seq > i64::MAX as u64
            || self.payload.len() > MAX_CHECKPOINT_BYTES
        {
            return Err(ReplicaError::Invalid);
        }
        let key = authority.authorize(db, &self.author, Domain::Usage)?;
        let mut bytes = [0; 64];
        if STANDARD
            .decode_slice(&self.signature, &mut bytes)
            .map_err(|_| ReplicaError::Signature)?
            != bytes.len()
        {
            return Err(ReplicaError::Signature);
        }
        key.verify_strict(&self.signable()?, &Signature::from_bytes(&bytes))
            .map_err(|_| ReplicaError::Signature)
    }
}

pub fn set_capability(
    db: &Connection,
    authority: &Authority,
    peer: &str,
    supported: bool,
) -> Result<()> {
    authority.peer(peer)?;
    db.execute("INSERT INTO replica_compaction_peers(peer,supported) VALUES (?1,?2) ON CONFLICT(peer) DO UPDATE SET supported=excluded.supported WHERE supported<>excluded.supported", params![peer,supported])?;
    Ok(())
}
pub fn capable(db: &Connection, peer: &str) -> Result<bool> {
    Ok(db
        .query_row(
            "SELECT supported FROM replica_compaction_peers WHERE peer=?1",
            [peer],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(false))
}
pub fn enabled(db: &Connection, authority: &Authority) -> Result<bool> {
    for peer in authority.members.keys() {
        if domains::has_grant(db, peer, Domain::Usage)? && !capable(db, peer)? {
            return Ok(false);
        }
    }
    Ok(true)
}
pub(crate) fn base(db: &Connection, author: &str, group: &str) -> Result<u64> {
    Ok(db
        .query_row(
            "SELECT through_seq FROM replica_usage_bases WHERE author=?1 AND group_id=?2",
            params![author, group],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0) as u64)
}
pub fn checkpoint(db: &Connection, author: &str) -> Result<Option<Checkpoint>> {
    Ok(db.query_row("SELECT author,group_id,through_seq,payload_json,signature FROM replica_usage_checkpoints WHERE author=?1",[author], |r|Ok(Checkpoint {author:r.get(0)?,group:r.get(1)?,through_seq:r.get::<_,i64>(2)? as u64,payload:r.get(3)?,signature:r.get(4)?})).optional()?)
}
fn store(db: &Connection, c: &Checkpoint, now: i64) -> Result<()> {
    if let Some(old) = checkpoint(db, &c.author)?
        && old.through_seq == c.through_seq
    {
        if old != *c {
            return Err(ReplicaError::Equivocation);
        }
        return Ok(());
    }
    db.execute("INSERT INTO replica_usage_checkpoints(author,group_id,through_seq,payload_json,signature,received_ms) VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(author) DO UPDATE SET group_id=excluded.group_id,through_seq=excluded.through_seq,payload_json=excluded.payload_json,signature=excluded.signature,received_ms=excluded.received_ms WHERE excluded.through_seq>through_seq",params![c.author,c.group,c.through_seq as i64,c.payload,c.signature,now])?;
    Ok(())
}
pub fn checkpoint_frontier(db: &Connection, authority: &Authority) -> Result<Frontier> {
    let mut stmt =
        db.prepare("SELECT author,through_seq FROM replica_usage_checkpoints WHERE group_id=?1")?;
    Ok(stmt
        .query_map([&authority.group], |r| {
            Ok((r.get(0)?, r.get::<_, i64>(1)? as u64))
        })?
        .collect::<rusqlite::Result<_>>()?)
}
/// Read-only probe; the writer still revalidates any requested acknowledgement.
pub fn acknowledgement_needed(db: &Connection, authority: &Authority, peer: &str, stored: &Frontier) -> Result<bool> {
    authority.peer(peer)?;
    domains::require_grant(db, peer, Domain::Usage)?;
    if !capable(db, peer)? || stored.len() > super::ops::MAX_AUTHORS { return Err(ReplicaError::Invalid); }
    let mut changed = false;
    for (author, seq) in stored {
        let seq = i64::try_from(*seq).map_err(|_| ReplicaError::Invalid)?;
        if !super::ops::identifier(author) || seq <= 0 { return Err(ReplicaError::Invalid); }
        let prior: i64 = db.query_row("SELECT through_seq FROM replica_checkpoint_frontier WHERE peer=?1 AND author=?2", params![peer, author], |row| row.get(0)).optional()?.unwrap_or(0);
        changed |= seq > prior;
    }
    Ok(changed)
}

pub fn acknowledge(
    db: &Connection,
    authority: &Authority,
    peer: &str,
    stored: &Frontier,
) -> Result<()> {
    if !acknowledgement_needed(db, authority, peer, stored)? { return Ok(()); }
    authority.peer(peer)?;
    domains::require_grant(db, peer, Domain::Usage)?;
    if !capable(db, peer)? || stored.len() > super::ops::MAX_AUTHORS {
        return Err(ReplicaError::Invalid);
    }
    for (author, seq) in stored {
        let seq = i64::try_from(*seq).map_err(|_| ReplicaError::Invalid)?;
        if !super::ops::identifier(author) || seq <= 0 {
            return Err(ReplicaError::Invalid);
        }
        db.execute("INSERT INTO replica_checkpoint_frontier(peer,author,through_seq) VALUES (?1,?2,?3) ON CONFLICT(peer,author) DO UPDATE SET through_seq=excluded.through_seq WHERE excluded.through_seq>through_seq",params![peer,author,seq])?;
    }
    Ok(())
}

/// Checkpoints may be forwarded only to a peer that explicitly negotiated them.
/// Caught-up members also receive newer checkpoints (store-only), so every
/// member can bootstrap new nodes and eventually delete its own covered copy.
pub fn outgoing(
    db: &Connection,
    authority: &Authority,
    peer: &str,
    known: &Frontier,
    stored: &Frontier,
) -> Result<Vec<Checkpoint>> {
    authority.peer(peer)?;
    if !capable(db, peer)? || !domains::has_grant(db, peer, Domain::Usage)? {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare(
        "SELECT author FROM replica_usage_checkpoints WHERE group_id=?1 ORDER BY author",
    )?;
    let authors = stmt
        .query_map([&authority.group], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    let mut bytes = 0;
    for author in authors {
        if authority.authorize(db, &author, Domain::Usage).is_err() {
            continue;
        }
        let c = checkpoint(db, &author)?.ok_or(ReplicaError::Invalid)?;
        let k = known.get(&author).copied().unwrap_or(0);
        if stored.get(&author).copied().unwrap_or(0) < c.through_seq
            && (k >= c.through_seq || k < base(db, &author, &authority.group)?)
        {
            let size = c.payload.len() + c.signature.len() + c.author.len() + c.group.len() + 128;
            if !out.is_empty() && bytes + size > MAX_CHECKPOINT_BYTES {
                break;
            }
            bytes += size;
            out.push(c);
        }
    }
    Ok(out)
}

/// A nonzero partial head cannot safely merge cumulative totals. Long-lived
/// nodes store the checkpoint for forwarding without applying its totals again.
pub fn receive(
    db: &mut Connection,
    authority: &Authority,
    peer: &str,
    checkpoints: &[Checkpoint],
    now: i64,
) -> Result<usize> {
    authority.peer(peer)?;
    domains::require_grant(db, peer, Domain::Usage)?;
    if !capable(db, peer)? {
        return Err(ReplicaError::Invalid);
    }
    if checkpoints.is_empty() { return Ok(0); }
    let tx = db.transaction()?;
    let mut merged = 0;
    for c in checkpoints {
        c.verify(&tx, authority)?;
        let head = journal::prior(&tx, Domain::Usage, &c.author, &c.group)?;
        if head != 0 && head < c.through_seq {
            return Err(ReplicaError::MissingContext);
        }
        if head == 0 {
            let p = c.decode()?;
            let cutoff = Bucket::Day.start(now.saturating_sub(retention::HOURLY_RETENTION_MS));
            for (mut resolution, mut start, key, totals) in p.rollups {
                let dimensions: (String, String, String, String, String) =
                    serde_json::from_str(&key)?;
                if dimensions.0 != c.author {
                    return Err(ReplicaError::Invalid);
                }
                if resolution == Resolution::Hour && start < cutoff {
                    resolution = Resolution::Day;
                    start = Bucket::Day.start(start);
                }
                retention::save(&tx, resolution, start, &key, &totals, true)
                    .map_err(|_| ReplicaError::Invalid)?;
            }
            let local: Option<String> = tx
                .query_row(
                    "SELECT local_machine FROM usage_projection_meta WHERE singleton=1",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            merge_callers(
                &tx,
                &c.author,
                local.as_deref().unwrap_or(&authority.local_author),
                p.callers,
            )?;
            tx.execute("INSERT INTO replica_heads(domain,author,max_seq) VALUES ('gateway.usage',?1,?2) ON CONFLICT(domain,author) DO UPDATE SET max_seq=MAX(max_seq,excluded.max_seq)",params![c.author,c.through_seq as i64])?;
            tx.execute("INSERT INTO replica_usage_bases(author,group_id,through_seq,received_ms) VALUES (?1,?2,?3,?4)",params![c.author,c.group,c.through_seq as i64,now])?;
            tx.execute(
                "UPDATE usage_projection_meta SET revision=revision+1 WHERE singleton=1",
                [],
            )?;
            merged += 1;
        }
        store(&tx, c, now)?;
    }
    tx.commit()?;
    Ok(merged)
}

fn merge_callers(
    db: &Connection,
    origin: &str,
    local: &str,
    callers: Vec<(String, String, Option<String>, i64, PackedTotals)>,
) -> Result<()> {
    let mut threads = BTreeSet::new();
    for (caller, id, thread, created, packed) in callers {
        if caller != local {
            continue;
        }
        let old: Option<Option<String>> = db
            .query_row(
                "SELECT thread_id FROM usage_caller_requests WHERE request_id=?1",
                [&id],
                |r| r.get(0),
            )
            .optional()?;
        let changed = db.execute("INSERT INTO usage_caller_requests(request_id,thread_id,origin,local_ledger,created_ms,totals_json) VALUES (?1,?2,?3,0,?4,?5) ON CONFLICT(request_id) DO UPDATE SET thread_id=excluded.thread_id,origin=excluded.origin,created_ms=excluded.created_ms,totals_json=excluded.totals_json WHERE usage_caller_requests.local_ledger=0 AND excluded.origin<usage_caller_requests.origin",params![id,thread,origin,created,serde_json::to_string(&packed.unpack())?])?;
        if changed != 0 {
            if let Some(Some(old)) = old {
                threads.insert(old);
            }
            if let Some(thread) = thread {
                threads.insert(thread);
            }
        }
    }
    for thread in threads {
        core::refresh_thread(db, &thread).map_err(|_| ReplicaError::Invalid)?;
    }
    Ok(())
}

/// Initialization may race bootstrap. Reapply request-keyed contributions after
/// the raw-ledger backfill, retaining local-ledger and first-origin precedence.
pub(crate) fn restore_callers(db: &Connection, local: &str) -> Result<()> {
    let mut stmt = db.prepare("SELECT c.author FROM replica_usage_checkpoints c JOIN replica_usage_bases b ON b.author=c.author AND b.group_id=c.group_id ORDER BY c.author")?;
    let authors = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for author in authors {
        let c = checkpoint(db, &author)?.ok_or(ReplicaError::Invalid)?;
        merge_callers(db, &author, local, c.decode()?.callers)?;
    }
    Ok(())
}

struct RequestOps {
    first: u64,
    last: u64,
    attempts: BTreeMap<String, usage::UsageRecord>,
    request: Option<usage::RequestRecord>,
    compacted: bool,
}

/// Called after hourly retention, with native membership and signing identity
/// pinned by the host. Rebuild only the newly covered prefix from signed ops;
/// aggregate tables may also contain compacted requests beyond that prefix.
pub fn emit(
    db: &mut Connection,
    authority: &Authority,
    signer: &SigningKey,
    now: i64,
) -> Result<Option<Checkpoint>> {
    if signer.verifying_key() != authority.local_key {
        return Err(ReplicaError::Signature);
    }
    let tx = db.transaction()?;
    domains::offer_defaults(&tx, authority, now)?;
    // A checkpoint signs this author's own prefix; a journal still taking its
    // history back from the fleet holds only part of it.
    if !enabled(&tx, authority)? || journal::signing_paused(&tx, authority)? {
        return Ok(None);
    }
    let previous = checkpoint(&tx, &authority.local_author)?;
    let from = previous.as_ref().map_or(0, |c| c.through_seq);
    let mut requests: BTreeMap<String, RequestOps> = BTreeMap::new();
    let mut stmt = tx.prepare("SELECT author,seq,group_id,domain,key,payload_json,context_json,signature FROM replica_ops WHERE domain='gateway.usage' AND author=?1 AND group_id=?2 AND seq>?3 ORDER BY seq")?;
    let rows = stmt.query_map(
        params![authority.local_author, authority.group, from as i64],
        journal::row_operation,
    )?;
    let mut through = from;
    for row in rows {
        let op = row?;
        through = op.id.seq;
        let event = usage::validate_operation(&op)?;
        let id = match &event {
            usage::UsageEvent::Attempt(v) => &v.record.request_id,
            usage::UsageEvent::Request(v) => &v.request_id,
        };
        let request = requests.entry(id.clone()).or_insert_with(|| RequestOps {
            first: op.id.seq,
            last: op.id.seq,
            attempts: BTreeMap::new(),
            request: None,
            compacted: false,
        });
        request.last = op.id.seq;
        match event {
            usage::UsageEvent::Attempt(mut v) => {
                crate::pricing::reprice::checkpoint_record(&tx, &mut v.record).map_err(|_| ReplicaError::Invalid)?;
                request.attempts.insert(v.attempt_id, v.record);
            }
            usage::UsageEvent::Request(v) => {
                request.request = Some(v.record);
            }
        }
    }
    drop(stmt);
    for (id, r) in &mut requests {
        let compacted: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM fleet_requests WHERE origin=?1 AND request_id=?2 AND compacted=1) AND NOT EXISTS(SELECT 1 FROM requests WHERE id=?2) AND NOT EXISTS(SELECT 1 FROM usage_request_outbox WHERE request_id=?2)",params![authority.local_author,id],|r|r.get(0))?;
        r.compacted = compacted
            && r.request
                .as_ref()
                .is_some_and(|v| v.attempts as usize == r.attempts.len());
        if !r.compacted {
            through = through.min(r.first.saturating_sub(1));
        }
    }
    // A complete request may straddle an earlier unready request. Move the cut
    // back until no request crosses it, then choose the last actual usage seq.
    loop {
        let prior = through;
        for r in requests.values() {
            if r.first <= through && r.last > through {
                through = through.min(r.first.saturating_sub(1));
            }
        }
        if prior == through {
            break;
        }
    }
    through = requests
        .values()
        .filter(|r| r.last <= through)
        .map(|r| r.last)
        .max()
        .unwrap_or(from);
    if through <= from {
        return Ok(None);
    }
    let mut payload = previous
        .as_ref()
        .map(Checkpoint::decode)
        .transpose()?
        .unwrap_or_default();
    let cutoff = Bucket::Day.start(now.saturating_sub(retention::HOURLY_RETENTION_MS));
    let mut rollups: BTreeMap<(Resolution, i64, String), Totals> = BTreeMap::new();
    for (mut resolution, mut start, key, totals) in payload.rollups {
        if resolution == Resolution::Hour && start < cutoff {
            resolution = Resolution::Day;
            start = Bucket::Day.start(start);
        }
        rollups
            .entry((resolution, start, key))
            .or_default()
            .merge(&totals);
    }
    for (id, r) in requests {
        if r.last > through {
            continue;
        }
        let record = r.request.ok_or(ReplicaError::Invalid)?;
        let mut attempts = r.attempts.into_values().collect::<Vec<_>>();
        attempts.sort_unstable_by_key(|a| a.n);
        let first = attempts.first();
        let created = first.map_or(record.created_ms, |a| a.created_ms);
        let caller = first.map_or(&record.caller, |a| &a.caller);
        let resolution = if created < cutoff {
            Resolution::Day
        } else {
            Resolution::Hour
        };
        let start = resolution.bucket().start(created);
        let mut caller_totals = Totals::default();
        if attempts.is_empty() {
            let key = serde_json::to_string(&(
                &authority.local_author,
                "",
                "",
                &record.model,
                "Not dispatched",
            ))?;
            let totals = Totals {
                requests: 1,
                ..Totals::default()
            };
            rollups
                .entry((resolution, start, key))
                .or_default()
                .merge(&totals);
            caller_totals.merge(&totals);
        } else {
            for (n, a) in attempts.iter().enumerate() {
                let mut totals = a.totals();
                if n + 1 == attempts.len() {
                    totals.requests = 1;
                }
                let key = serde_json::to_string(&(
                    &authority.local_author,
                    &a.account_id,
                    &a.provider,
                    &a.model,
                    &a.account_label,
                ))?;
                rollups
                    .entry((resolution, start, key))
                    .or_default()
                    .merge(&totals);
                caller_totals.merge(&totals);
            }
        }
        payload.callers.push((
            caller.machine.clone(),
            id,
            caller.thread.clone(),
            created,
            PackedTotals::pack(&caller_totals),
        ));
    }
    payload.rollups = rollups
        .into_iter()
        .map(|((r, s, k), t)| (r, s, k, t))
        .collect();
    let bytes = serde_json::to_vec(&payload)?;
    if bytes.len() as u64 > MAX_DECODED_BYTES {
        return Err(ReplicaError::TooLarge);
    }
    let compressed =
        zstd::stream::encode_all(bytes.as_slice(), 3).map_err(|_| ReplicaError::Invalid)?;
    let mut c = Checkpoint {
        author: authority.local_author.clone(),
        group: authority.group.clone(),
        through_seq: through,
        payload: STANDARD.encode(compressed),
        signature: String::new(),
    };
    if c.payload.len() > MAX_CHECKPOINT_BYTES {
        return Err(ReplicaError::TooLarge);
    }
    c.signature = STANDARD.encode(signer.sign(&c.signable()?).to_bytes());
    store(&tx, &c, now)?;
    tx.commit()?;
    Ok(Some(c))
}

/// Delete only applied, locally compacted usage history acknowledged by every
/// current usage member. The base weakens equivocation detection below its cut:
/// validly signed replays there are benign duplicates, never envelope failures.
pub fn prune(db: &mut Connection, authority: &Authority, now: i64) -> Result<usize> {
    let tx = db.transaction()?;
    domains::offer_defaults(&tx, authority, now)?;
    if !enabled(&tx, authority)? {
        return Ok(0);
    }
    let mut stmt = tx.prepare("SELECT author FROM replica_usage_checkpoints WHERE group_id=?1")?;
    let authors = stmt
        .query_map([&authority.group], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    let mut deleted = 0;
    for author in authors {
        let c = checkpoint(&tx, &author)?.ok_or(ReplicaError::Invalid)?;
        let mut acknowledged = true;
        for peer in authority.members.keys() {
            if !domains::has_grant(&tx, peer, Domain::Usage)? {
                continue;
            }
            let ack: i64 = tx.query_row("SELECT max_seq FROM replica_frontier WHERE peer=?1 AND domain='gateway.usage' AND author=?2",params![peer,author],|r|r.get(0)).optional()?.unwrap_or(0);
            let checkpoint_ack: i64 = tx.query_row("SELECT through_seq FROM replica_checkpoint_frontier WHERE peer=?1 AND author=?2",params![peer,author],|r|r.get(0)).optional()?.unwrap_or(0);
            if ack < c.through_seq as i64 || checkpoint_ack < c.through_seq as i64 {
                acknowledged = false;
                break;
            }
        }
        if !acknowledged {
            continue;
        }
        let live: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM fleet_attempts WHERE op_author=?1 AND op_seq<=?2) OR EXISTS(SELECT 1 FROM fleet_requests WHERE op_author=?1 AND op_seq<=?2) OR EXISTS(SELECT 1 FROM replica_pending WHERE domain='gateway.usage' AND author=?1 AND seq<=?2)",params![author,c.through_seq as i64],|r|r.get(0))?;
        if live {
            continue;
        }
        let received: i64 = tx.query_row("SELECT COALESCE(MAX(received_ms),?3) FROM replica_ops WHERE domain='gateway.usage' AND author=?1 AND seq<=?2",params![author,c.through_seq as i64,now],|r|r.get(0))?;
        tx.execute("INSERT INTO replica_usage_bases(author,group_id,through_seq,received_ms) VALUES (?1,?2,?3,?4) ON CONFLICT(author) DO UPDATE SET group_id=excluded.group_id,through_seq=excluded.through_seq,received_ms=MAX(received_ms,excluded.received_ms) WHERE excluded.through_seq>through_seq",params![author,authority.group,c.through_seq as i64,received])?;
        tx.execute(
            "DELETE FROM replica_applied WHERE domain='gateway.usage' AND author=?1 AND seq<=?2",
            params![author, c.through_seq as i64],
        )?;
        deleted += tx.execute("DELETE FROM replica_ops WHERE domain='gateway.usage' AND author=?1 AND group_id=?2 AND seq<=?3",params![author,authority.group,c.through_seq as i64])?;
    }
    tx.commit()?;
    Ok(deleted)
}

#[cfg(test)]
mod partial_cost_tests {
    use super::*;

    #[test]
    fn packed_caller_totals_preserve_partial_prices_and_read_retained_checkpoints() {
        let mut totals = Totals::default();
        totals.api.value = 42;
        totals.api.known = 1;
        totals.api.pricing_partial = 1;
        totals.subscription.value = 58;
        totals.subscription.known = 2;
        totals.subscription.pricing_partial = 2;
        let packed = PackedTotals::pack(&totals);
        let json = serde_json::to_string(&packed).unwrap();
        assert_eq!(serde_json::from_str::<PackedTotals>(&json).unwrap().unpack(), totals);
        let mut retained = serde_json::to_value(packed).unwrap();
        retained.as_array_mut().unwrap().pop();
        let legacy = serde_json::from_value::<PackedTotals>(retained).unwrap().unpack();
        assert_eq!(legacy.api.value, 42);
        assert_eq!(legacy.subscription.value, 58);
        assert_eq!(legacy.api.pricing_partial, 0);
        assert_eq!(legacy.subscription.pricing_partial, 0);
    }
}
