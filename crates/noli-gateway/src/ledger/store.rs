//! SQLite ownership and migration boundary. The dedicated writer owns the only
//! mutable connection; asynchronous callers await an acknowledgement, not a lock.
//! Read-only queries use a separate pool of WAL readers.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use parking_lot::RwLock;
use noli_sqlite::ReadPool;
use rusqlite::{Connection, OptionalExtension, params};
use rusqlite_migration::{M, Migrations};
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::oneshot;

use crate::accounts::{AccountRecord, AccountStore};
use crate::auth::SecretRef;
use crate::canonical::{Count, UsageReport};
use crate::ids::{AccountId, AttemptId, MachineId, PolicyId};
use crate::policy::RoutingPolicy;
use crate::provider::{Channel, DiscoveredModel};
use crate::store::StoreError;
use crate::provider::openai::reasoning::{Fingerprint, ReplayBinding, StoredBinding};

// Append-only, in merge order. Never reserve a slot with a no-op migration.
const MIGRATIONS: &[M<'static>] = &[M::up(include_str!("../../migrations/0001_gateway.sql"))];

fn reasoning_needs_write(conn: &Connection, keys: &[Fingerprint], caller: Fingerprint, origin: &str, now: i64) -> Result<bool, StoreError> {
    let mut query = conn.prepare("SELECT caller_fingerprint,origin_json,poisoned,created_ms FROM reasoning_provenance WHERE fingerprint=?1").map_err(database)?;
    for key in keys {
        let row = query.query_row([key.as_slice()], |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?, row.get::<_, bool>(2)?, row.get::<_, i64>(3)?))).optional().map_err(database)?;
        if row.is_none_or(|(old_caller, old_origin, poisoned, at)| poisoned || old_caller != caller || old_origin != origin || now.saturating_sub(at) > 86_400_000) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Missing fingerprints are `None`; collision tombstones have no binding.
fn read_reasoning(conn: &Connection, keys: Vec<Fingerprint>) -> Result<Vec<Option<StoredBinding>>, StoreError> {
    let mut query = conn.prepare("SELECT caller_fingerprint, origin_json, poisoned, created_ms FROM reasoning_provenance WHERE fingerprint=?1").map_err(database)?;
    keys.into_iter().map(|key| {
        let row = query.query_row([key.as_slice()], |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?, row.get::<_, bool>(2)?, row.get::<_, i64>(3)?))).optional().map_err(database)?;
        row.map(|(caller, origin, poisoned, created_ms)| {
            let binding = if poisoned { None } else {
                Some(ReplayBinding {
                    caller: Some(caller.try_into().map_err(|_| StoreError::Corrupt("reasoning caller fingerprint".into()))?),
                    origin: decode(&origin)?,
                })
            };
            Ok(StoredBinding { binding, created_ms })
        }).transpose()
    }).collect()
}

/// Latest supported SQLite user_version.
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

type Accounts = Arc<RwLock<BTreeMap<AccountId, AccountRecord>>>;
/// Runs after the writer has published derived state for the job's commit.
type Ack = Box<dyn FnOnce() + Send>;
type Job = Box<dyn FnOnce(&mut Writer) -> Option<Ack> + Send>;

pub(super) struct Writer {
    pub conn: Connection,
    pub open_attempts: BTreeSet<AttemptId>,
    pub first_bytes: BTreeMap<AttemptId, i64>,
    catalog_changed: bool,
}

/// The latest discovery result with the last-good model list retained on failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogSnapshot {
    /// Account whose provider was queried.
    pub account: AccountId,
    /// Time of the latest discovery attempt.
    pub fetched_ms: i64,
    /// Whether the latest discovery succeeded.
    pub ok: bool,
    /// Time of the last successful discovery, if any.
    pub last_good_ms: Option<i64>,
    /// Last successfully discovered models, or empty before the first success.
    pub models: Vec<DiscoveredModel>,
}

/// One unified policy document and its compare-and-swap revision.
#[derive(Debug, Clone, PartialEq)]
pub struct PolicySnapshot {
    /// Stable UUIDv7 identity, retained across edits and restarts.
    pub id: PolicyId,
    /// Monotonically increasing revision.
    pub revision: u64,
    /// The policy shared by Gateway and managed OMP projections.
    pub policy: RoutingPolicy,
}


/// Committed replication inputs, excluding receipt bookkeeping. Consumers may
/// additionally depend on account revisions, which include quota/account churn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplicaInputs {
    pub journal: u64,
    pub grants: u64,
    pub secrets: u64,
    pub telemetry: u64,
    pub outbox: u64,
}

fn load_replica_inputs(conn: &Connection) -> Result<ReplicaInputs, StoreError> {
    conn.query_row("SELECT journal,grants,secrets,telemetry,outbox FROM replica_input_revision WHERE singleton=1", [], |row| {
        Ok(ReplicaInputs { journal: row.get(0)?, grants: row.get(1)?, secrets: row.get(2)?, telemetry: row.get(3)?, outbox: row.get(4)? })
    }).map_err(database)
}

/// Persistent Gateway metadata and request ledger at `gateway/gateway.db`.
///
/// WAL + NORMAL preserves acknowledged transactions across process crashes,
/// including SIGKILL. It does not promise durability through power loss.
/// Drop the final owner to drain accepted commands and join the writer.
///
/// Writes run on one serialized writer thread. Pure reads use a bounded pool
/// of read-only WAL connections ([`GatewayStore::read`]), so analytics and
/// replication scans never wait in, or delay, the writer queue. The policy
/// document is published to memory by the writer after each commit that
/// touched `policies`, so routing never needs a database round trip.
pub struct GatewayStore {
    path: PathBuf,
    sender: Option<mpsc::Sender<Job>>,
    thread: Option<JoinHandle<()>>,
    accounts: Accounts,
    revision: Arc<AtomicU64>,
    catalog_generation: Arc<tokio::sync::watch::Sender<u64>>,
    usage_changed: tokio::sync::Notify,
    policy: Arc<RwLock<PolicySnapshot>>,
    usage_revision: Arc<tokio::sync::watch::Sender<u64>>,
    account_revision: Arc<tokio::sync::watch::Sender<u64>>,
    quota: Arc<parking_lot::Mutex<crate::quota::QuotaCache>>,
    passive_outbox: crate::quota::PassiveOutbox,
    reasoning_revision: Arc<AtomicU64>,
    reads: Arc<ReadPool>,
    queue_depth: Arc<AtomicUsize>,
    queue_warned_ms: AtomicU64,
    writer_jobs: AtomicU64,
    reader_jobs: AtomicU64,
    replica_inputs: Arc<RwLock<Option<ReplicaInputs>>>,
    /// Runs WAL checkpoints off the writer thread (PERFORMANCE.md section 5,
    /// #285). Held for its thread; dropped after the writer thread is joined.
    #[cfg_attr(not(test), allow(dead_code))]
    checkpoints: noli_sqlite::Checkpointer,
}

/// Tables whose committed changes alter usage totals. Fleet usage tables are
/// `WITHOUT ROWID` (no update hook), so their writers also maintain the rowid
/// `usage_caller_requests` projection, which is watched instead.
const USAGE_TABLES: &[&str] = &[
    "requests",
    "attempts",
    "usage_hourly",
    "usage_daily",
    "usage_caller_requests",
    "usage_projection_meta",
    "usage_account_identity",
    "usage_account_identity_revision",
];
/// Tables whose committed changes alter account views: records, catalog
/// snapshots, quota/credit/plan observations and (below) the routing policy,
/// which carries per-account rules. Quota history is excluded;
/// it only changes together with `quota_observations`.
const ACCOUNT_TABLES: &[&str] = &[
    "accounts",
    "catalog_snapshots",
    "quota_observations",
    "quota_credit_observations",
    "quota_account_metadata",
    "quota_window_absence",
];
const DIRTY_POLICY: u8 = 1;
const DIRTY_USAGE: u8 = 2;
const DIRTY_ANY: u8 = 4;
const DIRTY_ACCOUNT: u8 = 8;
const DIRTY_REASONING: u8 = 16;
const DIRTY_REPLICA: u8 = 32;

fn dirty_bit(table: &str) -> u8 {
    if table == "replica_input_revision" { return DIRTY_REPLICA; }
    if table == "policies" {
        DIRTY_POLICY | DIRTY_ACCOUNT
    } else if table == "reasoning_provenance_revision" {
        // reasoning_provenance is WITHOUT ROWID (invisible to the hook); its
        // update/delete triggers bump this rowid singleton.
        DIRTY_REASONING
    } else if USAGE_TABLES.contains(&table) {
        DIRTY_USAGE
    } else if ACCOUNT_TABLES.contains(&table) {
        DIRTY_ACCOUNT
    } else {
        0
    }
}

/// Maximum concurrent read-only connections. Reads are short scans; more
/// connections would only multiply page-cache memory.
const MAX_READERS: usize = 4;

/// Opens one of the Gateway's read-only WAL connections for pure reads.
fn connect(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    configure_cache(&conn)?;
    conn.pragma_update(None, "query_only", true)?;
    Ok(conn)
}

/// Runs `op` on a leased reader. The lease admits it for the whole
/// operation, and only once it has a connection, so a read waiting for one
/// never holds the checkpointer back. Errors, panics and abandoned
/// transactions cannot leak a pool slot.
fn pooled<R>(
    reads: &ReadPool,
    op: impl FnOnce(&Connection) -> Result<R, StoreError>,
) -> Result<R, StoreError> {
    let lease = reads.acquire().map_err(database)?;
    op(&lease)
}

impl std::fmt::Debug for GatewayStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl GatewayStore {
    /// Whether [`Self::open`] will run migrations. Best effort and read-only:
    /// it only labels startup progress, so any failure reports `false`.
    pub fn needs_migration(data_dir: impl AsRef<Path>) -> bool {
        let path = data_dir.as_ref().join("gateway").join("gateway.db");
        path.exists()
            && Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .ok()
                .and_then(|conn| Migrations::from_slice(MIGRATIONS).pending_migrations(&conn).ok())
                .is_some_and(|pending| pending > 0)
    }

    /// Opens and migrates the database. Recovery is explicit, before admitting
    /// new work; the server calls [`super::Ledger::recover`] during startup.
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Self, StoreError> {
        let dir = data_dir.as_ref().join("gateway");
        std::fs::create_dir_all(&dir).map_err(database)?;
        let path = dir.join("gateway.db");
        let mut conn = Connection::open(&path).map_err(database)?;
        configure(&conn)?;
        migrate(&mut conn, &path, &Migrations::from_slice(MIGRATIONS))?;
        {
            let tx = conn.transaction().map_err(database)?;
            crate::pricing::feed::pin_native_defaults(&tx, crate::pricing::feed::now_ms())?;
            tx.commit().map_err(database)?;
        }
        let accounts = Arc::new(RwLock::new(load_accounts(&conn)?));
        let quota = Arc::new(parking_lot::Mutex::new(crate::quota::load_cache(&conn)?));
        // Materialize the initial policy once, so even an unedited policy has
        // a stable identity across restarts and later sync publication.
        if conn
            .query_row("SELECT count(*) FROM policies", [], |r| r.get::<_, i64>(0))
            .map_err(database)?
            == 0
        {
            conn.execute(
                "INSERT INTO policies (id, revision, policy_json) VALUES (?1, 0, ?2)",
                params![
                    PolicyId::generate().as_str(),
                    json(&RoutingPolicy::default())?
                ],
            )
            .map_err(database)?;
        }
        let policy = Arc::new(RwLock::new(load_policy(&conn)?));
        let open_attempts = conn
            .prepare("SELECT id FROM attempts WHERE status = 'open'")
            .map_err(database)?
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(database)?
            .map(|id| id.map(AttemptId::new))
            .collect::<Result<BTreeSet<_>, _>>()
            .map_err(database)?;
        let dirty = Arc::new(AtomicU8::new(0));
        let committed = Arc::new(AtomicU8::new(0));
        let hook = dirty.clone();
        conn.update_hook(Some(move |_: rusqlite::hooks::Action, _: &str, table: &str, _: i64| {
            let bit = dirty_bit(table) | DIRTY_ANY;
            if bit != 0 {
                hook.fetch_or(bit, Ordering::Relaxed);
            }
        }))
        .map_err(database)?;
        let pending = dirty.clone();
        let commits = committed.clone();
        conn.commit_hook(Some(move || {
            commits.fetch_or(pending.swap(0, Ordering::AcqRel) | DIRTY_ANY, Ordering::Release);
            false
        })).map_err(database)?;
        let pending = dirty.clone();
        conn.rollback_hook(Some(move || { pending.store(0, Ordering::Release); })).map_err(database)?;
        // Checkpoints move to their own connection and thread; the writer's
        // WAL hook only asks. Durability (`synchronous=NORMAL`) is unchanged.
        // Pure reads lease connections from `reads`, which the checkpointer
        // closes only to reclaim a WAL past its high-water mark.
        noli_sqlite::configure_writer(&mut conn).map_err(database)?;
        let reads = ReadPool::new(path.clone(), MAX_READERS, Box::new(connect));
        let checkpoints = noli_sqlite::Checkpointer::start(&path, "gateway-checkpoint", Some(Arc::clone(&reads))).map_err(database)?;
        let writer_checkpoints = Arc::clone(checkpoints.checkpoints());
        let (sender, receiver) = mpsc::channel::<Job>();
        let revision = Arc::new(AtomicU64::new(0));
        let catalog_generation = Arc::new(tokio::sync::watch::Sender::new(0u64));
        let published_catalog = catalog_generation.clone();
        let written = revision.clone();
        let reasoning_revision = Arc::new(AtomicU64::new(0));
        let published_reasoning = reasoning_revision.clone();
        let usage_revision = Arc::new(tokio::sync::watch::Sender::new(0u64));
        let published_usage = usage_revision.clone();
        let account_revision = Arc::new(tokio::sync::watch::Sender::new(0u64));
        let published_accounts = account_revision.clone();
        let published_policy = policy.clone();
        let replica_inputs = Arc::new(RwLock::new(Some(load_replica_inputs(&conn)?)));
        let published_replica = replica_inputs.clone();
        let queue_depth = Arc::new(AtomicUsize::new(0));
        let queued = queue_depth.clone();
        let thread = std::thread::Builder::new()
            .name("gateway-db".into())
            .spawn(move || {
                noli_sqlite::bind_writer(Some(writer_checkpoints));
                let mut writer = Writer {
                    conn,
                    open_attempts,
                    first_bytes: BTreeMap::new(),
                    catalog_changed: false,
                };
                let mut replica_warning_at: Option<std::time::Instant> = None;
                for job in receiver {
                    let before = writer.conn.total_changes();
                    let ack = job(&mut writer);
                    let changed = committed.swap(0, Ordering::AcqRel);
                    if changed & DIRTY_ANY != 0 && writer.conn.total_changes() != before {
                        written.fetch_add(1, Ordering::Release);
                    }
                    // Publish derived state before acknowledging, so a caller
                    // that observed its write also observes its consequences.
                    if changed & DIRTY_POLICY != 0 {
                        match load_policy(&writer.conn) {
                            Ok(snapshot) => {
                                let policy_changed = {
                                    let mut current = published_policy.write();
                                    let changed = current.policy != snapshot.policy;
                                    *current = snapshot;
                                    changed
                                };
                                writer.catalog_changed |= policy_changed;
                            }
                            Err(error) => tracing::warn!(%error, "Gateway policy reload failed"),
                        }
                    }
                    if changed & DIRTY_USAGE != 0 {
                        published_usage.send_modify(|revision| *revision = revision.wrapping_add(1));
                    }
                    if changed & DIRTY_ACCOUNT != 0 {
                        published_accounts.send_modify(|revision| *revision = revision.wrapping_add(1));
                    }
                    if changed & DIRTY_REASONING != 0 {
                        published_reasoning.fetch_add(1, Ordering::Release);
                    }
                    if changed & DIRTY_REPLICA != 0 || published_replica.read().is_none() {
                        match load_replica_inputs(&writer.conn) {
                            Ok(inputs) => {
                                *published_replica.write() = Some(inputs);
                            }
                            Err(error) => {
                                *published_replica.write() = None;
                                let now = std::time::Instant::now();
                                if replica_warning_at.is_none_or(|last| now.duration_since(last) >= Duration::from_secs(60)) {
                                    tracing::warn!(%error, "Gateway replica inputs reload failed; replication gates are unavailable until reload succeeds");
                                    replica_warning_at = Some(now);
                                }
                            }
                        }
                    }
                    // A catalog wake can drive account and policy publication.
                    // Both committed views must be visible before it fires.
                    if std::mem::take(&mut writer.catalog_changed) {
                        advance_catalog_generation(&published_catalog);
                    }
                    queued.fetch_sub(1, Ordering::Release);
                    if let Some(ack) = ack {
                        ack();
                    }
                }
            })
            .map_err(database)?;
        Ok(Self {
            reads,
            path,
            sender: Some(sender),
            thread: Some(thread),
            accounts,
            revision,
            catalog_generation,
            usage_changed: tokio::sync::Notify::new(),
            policy,
            usage_revision,
            account_revision,
            quota,
            passive_outbox: crate::quota::PassiveOutbox::default(),
            reasoning_revision,
            queue_depth,
            queue_warned_ms: AtomicU64::new(0),
            writer_jobs: AtomicU64::new(0),
            reader_jobs: AtomicU64::new(0),
            replica_inputs,
            checkpoints,
        })
    }

    /// In-process catalog inputs, excluding usage and account update timestamps.
    pub fn catalog_generation(&self) -> u64 {
        *self.catalog_generation.borrow()
    }

    /// Wakes consumers after an input to the local catalog has changed.
    pub fn subscribe_catalog_generation(&self) -> tokio::sync::watch::Receiver<u64> {
        self.catalog_generation.subscribe()
    }

    /// Advances the catalog generation after an in-memory catalog input changed.
    pub fn bump_catalog_generation(&self) {
        advance_catalog_generation(&self.catalog_generation);
    }

    /// The database path (not a connection to share between async tasks).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Changes to persisted state, for inexpensive latest-state coalescing.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    /// Accepted writer jobs and pooled read jobs, for bounded-work diagnostics.
    pub fn job_counts(&self) -> (u64, u64) {
        (self.writer_jobs.load(Ordering::Relaxed), self.reader_jobs.load(Ordering::Relaxed))
    }

    /// Memory-only invalidation inputs, published before writer acknowledgement.
    /// A failed reload poisons the snapshot rather than exposing stale counters.
    pub fn replica_inputs(&self) -> Result<ReplicaInputs, StoreError> {
        self.replica_inputs.read().as_ref().copied().ok_or_else(|| StoreError::Corrupt("replica inputs reload failed".into()))
    }

    /// Committed changes to usage totals (local ledger, rollups, and the
    /// caller-request projection fed by fleet usage). Unrelated writes, such as
    /// telemetry, replication bookkeeping or catalog refreshes, never advance it.
    pub fn usage_revision(&self) -> u64 {
        *self.usage_revision.borrow()
    }

    /// Wakes when [`Self::usage_revision`] advances.
    pub fn subscribe_usage_revision(&self) -> tokio::sync::watch::Receiver<u64> {
        self.usage_revision.subscribe()
    }

    /// Committed changes to account views: account records, catalog
    /// snapshots, the routing policy (published first), and quota, credit,
    /// plan or absence observations. Unchanged observations, usage, telemetry
    /// and replication never advance it.
    /// Staleness is time-based, so a view showing it needs its own deadline.
    pub fn account_revision(&self) -> u64 {
        *self.account_revision.borrow()
    }

    /// Wakes when [`Self::account_revision`] advances.
    pub fn subscribe_account_revision(&self) -> tokio::sync::watch::Receiver<u64> {
        self.account_revision.subscribe()
    }

    /// Advances when reasoning evidence is updated or deleted (collision
    /// tombstones, renewal, retention); inserts of new evidence never do.
    pub(crate) fn reasoning_revision(&self) -> u64 {
        self.reasoning_revision.load(Ordering::Acquire)
    }

    /// Committed quota and credit rows, published by the writer.
    pub(crate) fn quota_cache(&self) -> &Arc<parking_lot::Mutex<crate::quota::QuotaCache>> {
        &self.quota
    }

    /// An account's provider family, without cloning its record.
    pub(crate) fn account_family(&self, account: &AccountId) -> Option<crate::provider::ProviderFamily> {
        self.accounts.read().get(account).map(|row| row.family)
    }

    /// Whether an official client composes this account's requests (a native
    /// subscription) rather than Noli sending them directly; `None` once removed.
    pub(crate) fn account_official_client(&self, account: &AccountId) -> Option<bool> {
        self.accounts.read().get(account).map(|row| crate::auth::native::supported(row.family, &row.channel))
    }

    /// This machine's latest header-derived Claude observations awaiting
    /// fleet sharing (coalesced per account by the server's sender).
    pub fn passive_outbox(&self) -> &crate::quota::PassiveOutbox {
        &self.passive_outbox
    }

    /// Wakes publication after a terminal attempt commits its durable outbox row.
    pub fn usage_changed(&self) -> &tokio::sync::Notify {
        &self.usage_changed
    }

    /// Runs a read-only query on a pooled WAL reader, off the writer queue.
    /// Each call sees the latest committed snapshot; writes are rejected.
    pub async fn read<R: Send + 'static>(
        &self,
        op: impl FnOnce(&Connection) -> Result<R, StoreError> + Send + 'static,
    ) -> Result<R, StoreError> {
        self.reader_jobs.fetch_add(1, Ordering::Relaxed);
        let reads = self.reads.clone();
        tokio::task::spawn_blocking(move || pooled(&reads, op))
            .await
            .map_err(|_| StoreError::Closed)?
    }

    /// Synchronous counterpart of [`Self::read`]; runs on the calling thread.
    pub fn read_blocking<R>(
        &self,
        op: impl FnOnce(&Connection) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        self.reader_jobs.fetch_add(1, Ordering::Relaxed);
        pooled(&self.reads, op)
    }

    /// Accepted writer jobs, including the currently executing job.
    pub fn queue_depth(&self) -> usize {
        self.queue_depth.load(Ordering::Acquire)
    }

    fn enqueue(&self, job: Job) -> Result<(), StoreError> {
        let sender = self.sender.as_ref().ok_or(StoreError::Closed)?;
        self.writer_jobs.fetch_add(1, Ordering::Relaxed);
        let depth = self.queue_depth.fetch_add(1, Ordering::AcqRel) + 1;
        if sender.send(job).is_err() {
            self.queue_depth.fetch_sub(1, Ordering::Release);
            return Err(StoreError::Closed);
        }
        if depth > 64 {
            let now = crate::pricing::feed::now_ms().max(0) as u64;
            let last = self.queue_warned_ms.load(Ordering::Relaxed);
            if now.saturating_sub(last) >= 60_000
                && self.queue_warned_ms.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok()
            {
                tracing::warn!(depth, "Gateway writer queue is backed up");
            }
        }
        Ok(())
    }

    pub(super) async fn call<R: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Writer) -> Result<R, StoreError> + Send + 'static,
    ) -> Result<R, StoreError> {
        let (tx, rx) = oneshot::channel();
        self.enqueue(Box::new(move |writer| {
            // A caller that stopped waiting before this job started has the
            // same outcome as one cancelled before enqueueing: nothing ran.
            if tx.is_closed() {
                return None;
            }
            let result = op(writer);
            Some(Box::new(move || {
                let _ = tx.send(result);
            }))
        }))?;
        rx.await.map_err(|_| StoreError::Closed)?
    }

    pub(super) fn call_blocking<R: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Writer) -> Result<R, StoreError> + Send + 'static,
    ) -> Result<R, StoreError> {
        self.submit_job(op)?.wait()
    }

    fn submit_job<R: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Writer) -> Result<R, StoreError> + Send + 'static,
    ) -> Result<Submitted<R>, StoreError> {
        // std's receiver is deliberate: Tokio blocking_recv panics when the
        // synchronous AccountStore/recover contract is called inside a runtime.
        let (tx, rx) = mpsc::sync_channel(1);
        self.enqueue(Box::new(move |writer| {
            let result = op(writer);
            Some(Box::new(move || {
                let _ = tx.send(result);
            }))
        }))?;
        Ok(Submitted(rx))
    }

    /// Orders a write on the writer queue now and returns its acknowledgement.
    /// Submitting is a channel send, so a caller may submit under a short lock
    /// to fix write order, then [`Submitted::wait`] after releasing it. The
    /// job runs even if the acknowledgement is dropped.
    pub fn submit<R: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Connection) -> Result<R, StoreError> + Send + 'static,
    ) -> Result<Submitted<R>, StoreError> {
        self.submit_job(move |writer| op(&mut writer.conn))
    }

    pub(super) fn buffer(&self, op: impl FnOnce(&mut Writer) + Send + 'static) {
        let _ = self.enqueue(Box::new(move |writer| {
            op(writer);
            None
        }));
    }

    /// Runs a store extension on the writer with an async acknowledgement.
    /// The operation owns its transaction and must commit before returning.
    /// Extensions must not modify accounts or open ledger rows behind their
    /// caches; use the typed APIs for those tables. Never call back into this
    /// store from the operation (the writer is non-reentrant).
    pub async fn write<R: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Connection) -> Result<R, StoreError> + Send + 'static,
    ) -> Result<R, StoreError> {
        self.call(move |writer| op(&mut writer.conn)).await
    }

    /// Synchronous counterpart for startup and synchronous store contracts.
    pub fn write_blocking<R: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Connection) -> Result<R, StoreError> + Send + 'static,
    ) -> Result<R, StoreError> {
        self.call_blocking(move |writer| op(&mut writer.conn))
    }

    /// Looks up authenticated replay evidence in one committed read on the
    /// blocking pool. Missing fingerprints are `None`; tombstones have no
    /// binding.
    pub(crate) async fn reasoning_bindings(
        &self,
        keys: Vec<Fingerprint>,
    ) -> Result<Vec<Option<StoredBinding>>, StoreError> {
        self.read(move |conn| read_reasoning(conn, keys)).await
    }

    /// Atomically acknowledges upstream fingerprints before the transport may
    /// publish their opaque bytes. Collisions are durable tombstones, never
    /// last-writer-wins rebinding. No ciphertext or credential enters this API.
    pub(crate) async fn remember_reasoning(
        &self,
        keys: Vec<Fingerprint>,
        binding: ReplayBinding,
    ) -> Result<bool, StoreError> {
        let caller = binding.caller.ok_or_else(|| StoreError::Corrupt("missing authenticated reasoning caller".into()))?;
        let origin = json(&binding.origin)?;
        let now = crate::pricing::feed::now_ms();
        let pending = keys.clone();
        let expected = origin.clone();
        let needs_write = self.read(move |conn| {
            reasoning_needs_write(conn, &pending, caller, &expected, now)
        }).await?;
        if !needs_write { return Ok(true); }
        self.write(move |conn| {
            let tx = conn.transaction().map_err(database)?;
            let mut valid = true;
            {
                let mut insert = tx.prepare("INSERT INTO reasoning_provenance(fingerprint,caller_fingerprint,origin_json,created_ms) VALUES (?1,?2,?3,?4) ON CONFLICT(fingerprint) DO UPDATE SET poisoned=CASE WHEN reasoning_provenance.caller_fingerprint != excluded.caller_fingerprint OR reasoning_provenance.origin_json != excluded.origin_json THEN 1 ELSE reasoning_provenance.poisoned END,created_ms=MAX(reasoning_provenance.created_ms,excluded.created_ms) WHERE reasoning_provenance.caller_fingerprint != excluded.caller_fingerprint OR reasoning_provenance.origin_json != excluded.origin_json OR reasoning_provenance.created_ms<?4-86400000").map_err(database)?;
                let mut query = tx.prepare("SELECT poisoned FROM reasoning_provenance WHERE fingerprint=?1").map_err(database)?;
                for key in keys {
                    insert.execute(params![key.as_slice(), caller.as_slice(), &origin, now]).map_err(database)?;
                    valid &= !query.query_row([key.as_slice()], |row| row.get::<_, bool>(0)).map_err(database)?;
                }
            }
            tx.commit().map_err(database)?;
            Ok(valid)
        }).await
    }

    /// Authenticated full-history replay renews evidence at most once a day.
    /// Callers submit this only when their evidence is due; the SQL guard
    /// keeps a racing duplicate a no-op.
    pub(crate) fn renew_reasoning(&self, keys: Vec<Fingerprint>, binding: &ReplayBinding) -> Result<Submitted<()>, StoreError> {
        let caller = binding.caller.ok_or(StoreError::Closed)?;
        let origin = json(&binding.origin)?;
        let now = crate::pricing::feed::now_ms();
        self.submit(move |conn| {
            let tx = conn.transaction().map_err(database)?;
            for key in keys {
                tx.execute("UPDATE reasoning_provenance SET created_ms=?4 WHERE fingerprint=?1 AND caller_fingerprint=?2 AND origin_json=?3 AND poisoned=0 AND created_ms<?4-86400000", params![key.as_slice(), caller.as_slice(), origin, now]).map_err(database)?;
            }
            tx.commit().map_err(database)
        })
    }

    /// Called by hourly retention. Full-history replay survives fresh sockets
    /// and restarts for 365 days since authenticated observation or replay;
    /// successful replay renews that window. Collision tombstones never expire.
    pub async fn prune_reasoning(&self, now_ms: i64) -> Result<usize, StoreError> {
        self.write(move |conn| {
            conn.execute("DELETE FROM reasoning_provenance WHERE poisoned=0 AND created_ms<?1", [now_ms.saturating_sub(365 * 86_400_000)]).map_err(database)
        }).await
    }

    /// Reads committed usage, including each counter's original quality.
    /// An open attempt has unknown counters; a missing attempt returns `None`.
    pub fn attempt_usage(&self, attempt: &AttemptId) -> Result<Option<UsageReport>, StoreError> {
        let attempt = attempt.clone();
        self.read_blocking(move |conn| {
            let mut statement = conn.prepare("SELECT input, input_quality, output, output_quality, cache_read, cache_read_quality, cache_write, cache_write_quality, cache_write_5m, cache_write_5m_quality, cache_write_1h, cache_write_1h_quality, reasoning, reasoning_quality, images, images_quality, web_search_calls, web_search_calls_quality FROM attempts WHERE id = ?1").map_err(database)?;
            let mut rows = statement.query([attempt.as_str()]).map_err(database)?;
            rows.next().map_err(database)?.map(|row| {
                Ok(UsageReport {
                    input: read_count(row, 0)?,
                    output: read_count(row, 2)?,
                    cache_read: read_count(row, 4)?,
                    cache_write: read_count(row, 6)?,
                    cache_write_5m: read_count(row, 8)?,
                    cache_write_1h: read_count(row, 10)?,
                    reasoning: read_count(row, 12)?,
                    images: read_count(row, 14)?,
                    web_search_calls: read_count(row, 16)?,
                })
            }).transpose()
        })
    }

    /// Reads the retained discovery snapshot for an account.
    pub fn catalog_snapshot(
        &self,
        account: &AccountId,
    ) -> Result<Option<CatalogSnapshot>, StoreError> {
        let account = account.clone();
        self.read_blocking(move |conn| {
            let row = conn.query_row("SELECT fetched_ms, ok, last_good_ms, models_json FROM catalog_snapshots WHERE account_id = ?1", [account.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, String>(3)?))).optional().map_err(database)?;
            row.map(|(fetched_ms, ok, last_good_ms, models)| Ok(CatalogSnapshot { account, fetched_ms, ok, last_good_ms, models: decode(&models)? })).transpose()
        })
    }

    /// Records successful discovery, or a failed attempt without replacing the
    /// last-good models. Older completions cannot overwrite a newer snapshot.
    pub fn save_catalog_snapshot(
        &self,
        account: &AccountId,
        fetched_ms: i64,
        models: Option<Vec<DiscoveredModel>>,
    ) -> Result<(), StoreError> {
        self.save_catalog_snapshot_guarded(account, fetched_ms, models, || Ok(Some(()))).map(|_| ())
    }

    /// The caller's nonblocking permit is acquired by the executing writer,
    /// never while queuing. False means the source changed or was busy.
    pub fn save_catalog_snapshot_guarded<G: Send + 'static>(
        &self,
        account: &AccountId,
        fetched_ms: i64,
        models: Option<Vec<DiscoveredModel>>,
        permit: impl FnOnce() -> Result<Option<G>, StoreError> + Send + 'static,
    ) -> Result<bool, StoreError> {
        let account = account.clone();
        let ok = models.is_some();
        let encoded = json(&models.unwrap_or_default())?;
        self.call_blocking(move |writer| {
            let Some(_permit) = permit()? else { return Ok(false); };
            let tx = writer.conn.transaction().map_err(database)?;
            let conn = &tx;
            let previous: Option<String> = conn.query_row("SELECT models_json FROM catalog_snapshots WHERE account_id=?1", [account.as_str()], |row| row.get(0)).optional().map_err(database)?;
            let changed = if previous.is_some() && (!ok || previous.as_deref() == Some(encoded.as_str())) {
                conn.execute("UPDATE catalog_snapshots SET fetched_ms=?2,ok=?3,last_good_ms=CASE WHEN ?3 THEN ?2 ELSE last_good_ms END WHERE account_id=?1 AND ?2>=fetched_ms AND (?2!=fetched_ms OR ?3!=ok OR (?3 AND last_good_ms IS NOT ?2))", params![account.as_str(), fetched_ms, ok]).map_err(database)?
            } else {
                conn.execute("INSERT INTO catalog_snapshots (account_id,fetched_ms,ok,last_good_ms,models_json) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(account_id) DO UPDATE SET fetched_ms=excluded.fetched_ms,ok=excluded.ok,last_good_ms=excluded.last_good_ms,models_json=excluded.models_json WHERE excluded.fetched_ms>=catalog_snapshots.fetched_ms", params![account.as_str(), fetched_ms, ok, ok.then_some(fetched_ms), encoded]).map_err(database)?
            };
            if changed != 0 && ok && previous.as_deref() != Some(encoded.as_str()) {
                crate::pricing::feed::pin_native_defaults(conn, fetched_ms)?;
            }
            tx.commit().map_err(database)?;
            // Newer success changes freshness by contract, even for identical
            // models; update only metadata and leave model bytes untouched.
            writer.catalog_changed |= changed != 0;
            Ok(true)
        })
    }

    /// The one unified policy and revision, as last committed. The writer
    /// republishes it after every commit that touched `policies`.
    pub fn policy(&self) -> Result<PolicySnapshot, StoreError> {
        Ok(self.policy.read().clone())
    }

    /// Constant-time committed policy generation without cloning the document.
    pub fn policy_revision(&self) -> u64 {
        self.policy.read().revision
    }

    /// Reads the committed policy in place, for callers that need one rule
    /// rather than a clone of the whole document. Keep `read` short.
    pub fn with_policy<R>(&self, read: impl FnOnce(&PolicySnapshot) -> R) -> R {
        read(&self.policy.read())
    }

    /// Replaces the unified policy only if its revision still matches.
    /// Credential-bearing policy overrides belong in the vault, not SQLite.
    pub fn set_policy(
        &self,
        expected: u64,
        policy: RoutingPolicy,
    ) -> Result<PolicySnapshot, StoreError> {
        validate_policy(&policy)?;
        self.write_blocking(move |conn| {
            let tx = conn.transaction().map_err(database)?;
            let current = load_policy(&tx)?;
            if current.revision != expected {
                return Err(StoreError::Database("policy revision conflict".into()));
            }
            let revision = expected
                .checked_add(1)
                .ok_or_else(|| StoreError::Database("policy revision exhausted".into()))?;
            tx.execute(
                "UPDATE policies SET revision = ?1, policy_json = ?2 WHERE id = ?3",
                params![
                    sqlite_integer(revision)?,
                    json(&policy)?,
                    current.id.as_str()
                ],
            )
            .map_err(database)?;
            tx.commit().map_err(database)?;
            Ok(PolicySnapshot {
                id: current.id,
                revision,
                policy,
            })
        })
    }
    /// Updates provider-reported plan metadata without changing credential generations.
    pub fn observe_account_plan(
        &self,
        account: &AccountId,
        plan: &str,
        observed_ms: i64,
    ) -> Result<(), StoreError> {
        self.observe_account_plan_guarded(account, plan, observed_ms, || Ok(Some(())))
    }

    /// Credential-derived metadata checks its permit at the durable owner.
    /// A permit must not perform I/O, await, or wait for another writer job.
    pub fn observe_account_plan_guarded<G: Send + 'static>(
        &self,
        account: &AccountId,
        plan: &str,
        observed_ms: i64,
        permit: impl FnOnce() -> Result<Option<G>, StoreError> + Send + 'static,
    ) -> Result<(), StoreError> {
        self.observe_account_plan_fenced(account, plan, observed_ms, move |_| permit())
    }

    /// Fleet callers validate signed metadata with this writer's connection;
    /// the permit must not open or wait for another store operation.
    pub(crate) fn observe_account_plan_fenced<G: Send + 'static>(
        &self,
        account: &AccountId,
        plan: &str,
        observed_ms: i64,
        permit: impl FnOnce(&Connection) -> Result<Option<G>, StoreError> + Send + 'static,
    ) -> Result<(), StoreError> {
        if plan.trim().is_empty() || plan.len() > 128
            || plan.chars().any(char::is_control) || observed_ms < 0
        {
            return Err(StoreError::Corrupt("invalid account plan metadata".into()));
        }
        let account = account.clone();
        let plan = plan.to_owned();
        let accounts = self.accounts.clone();
        self.call_blocking(move |writer| {
            let Some(_permit) = permit(&writer.conn)? else { return Ok(()); };
            // Only writer jobs mutate the cache, so a snapshot taken here
            // stays current; readers never wait for this commit.
            let Some(current) = accounts.read().get(&account).map(|record| record.plan.clone()) else { return Ok(()); };
            let tx = writer.conn.transaction().map_err(database)?;
            let changed = tx.execute(
                "INSERT INTO quota_account_metadata(account_id,plan,observed_ms) VALUES (?1,?2,?3) ON CONFLICT(account_id) DO UPDATE SET plan=excluded.plan,observed_ms=excluded.observed_ms WHERE excluded.observed_ms>quota_account_metadata.observed_ms",
                params![account.as_str(), plan, observed_ms],
            ).map_err(database)?;
            if changed == 0 { return Ok(()); }
            let plan_changed = current.as_deref() != Some(plan.as_str());
            if plan_changed {
                tx.execute("UPDATE accounts SET plan=?2 WHERE id=?1", params![account.as_str(), plan]).map_err(database)?;
            }
            tx.commit().map_err(database)?;
            if plan_changed {
                if let Some(record) = accounts.write().get_mut(&account) {
                    record.plan = Some(plan);
                }
                writer.catalog_changed = true;
            }
            Ok(())
        })
    }
    fn upsert_permitted(&self, record: AccountRecord, email: Option<String>, predicate: impl FnOnce() -> bool + Send + 'static) -> Result<bool, StoreError> {
        validate_channel(&record.channel)?;
        if record.secret != SecretRef::for_account(&record.id) {
            return Err(StoreError::Corrupt(
                "account credential reference mismatch".into(),
            ));
        }
        let email = email.as_deref().and_then(crate::accounts::normalize_account_email);
        let accounts = self.accounts.clone();
        self.call_blocking(move |writer| {
            if !predicate() { return Ok(false); }
            // Only writer jobs mutate the cache: compare under a short read
            // lock, commit, then publish under a short write lock.
            let previous = accounts.read().get(&record.id).cloned();
            let previous = previous.as_ref();
            let account_changed = previous != Some(&record);
            let catalog_changed = previous.is_none_or(|previous| {
                // Preserve all metadata, endpoint and security changes. Only
                // updated_ms is observation bookkeeping, not a catalog input.
                previous.family != record.family
                    || previous.channel != record.channel
                    || previous.label != record.label
                    || previous.plan != record.plan
                    || previous.secret != record.secret
                    || previous.state != record.state
                    || previous.origin != record.origin
                    || previous.sync != record.sync
                    || previous.created_ms != record.created_ms
            });
            let tx = writer.conn.transaction().map_err(database)?;
            let family = json(&record.family)?;
            if account_changed {
                tx.execute("INSERT INTO accounts (id, family, channel_json, label, plan, secret_ref, state, origin_machine, sync_scope, created_ms, updated_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) ON CONFLICT(id) DO UPDATE SET family = excluded.family, channel_json = excluded.channel_json, label = excluded.label, plan = excluded.plan, secret_ref = excluded.secret_ref, state = excluded.state, origin_machine = excluded.origin_machine, sync_scope = excluded.sync_scope, created_ms = excluded.created_ms, updated_ms = excluded.updated_ms", params![record.id.as_str(), family, json(&record.channel)?, record.label, record.plan, record.secret.as_str(), json(&record.state)?, record.origin.as_str(), json(&record.sync)?, record.created_ms, record.updated_ms]).map_err(database)?;
            }
            // The enum's JSON string is stored without quotes in reporting keys.
            // A normal metadata update cannot replace an authenticated email.
            tx.execute(
                "INSERT INTO usage_account_identity(account_id,provider,email,label) VALUES (?1,?2,?3,?4) ON CONFLICT(account_id) DO UPDATE SET provider=excluded.provider,email=CASE WHEN excluded.provider=usage_account_identity.provider THEN COALESCE(excluded.email,usage_account_identity.email) ELSE excluded.email END,label=excluded.label WHERE excluded.provider IS NOT usage_account_identity.provider OR excluded.label IS NOT usage_account_identity.label OR (excluded.email IS NOT NULL AND excluded.email IS NOT usage_account_identity.email)",
                params![record.id.as_str(), family.trim_matches('"'), email, record.label],
            ).map_err(database)?;
            tx.commit().map_err(database)?;
            // Publish only after SQLite has committed, on the same serialized
            // writer, so racing upserts cannot regress the memory view.
            if account_changed {
                accounts.write().insert(record.id.clone(), record);
            }
            writer.catalog_changed |= catalog_changed;
            Ok(true)
        })
    }
}


/// Acknowledgement of a write ordered by [`GatewayStore::submit`].
#[must_use = "dropping the acknowledgement does not cancel the write, but loses its result"]
#[derive(Debug)]
pub struct Submitted<R>(mpsc::Receiver<Result<R, StoreError>>);

impl<R> Submitted<R> {
    /// Blocks until the writer has committed (or failed) the job.
    pub fn wait(self) -> Result<R, StoreError> {
        self.0.recv().map_err(|_| StoreError::Closed)?
    }
}

impl Drop for GatewayStore {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl AccountStore for GatewayStore {
    fn list(&self) -> Vec<AccountRecord> {
        let mut records: Vec<_> = self.accounts.read().values().cloned().collect();
        records.sort_unstable_by(|a, b| (a.created_ms, &a.id).cmp(&(b.created_ms, &b.id)));
        records
    }

    fn get(&self, id: &AccountId) -> Option<AccountRecord> {
        self.accounts.read().get(id).cloned()
    }

    fn upsert(&self, record: AccountRecord) -> Result<(), StoreError> {
        self.upsert_permitted(record, None, || true).map(|_| ())
    }

    fn upsert_with_identity(&self, record: AccountRecord, email: Option<String>) -> Result<(), StoreError> {
        self.upsert_permitted(record, email, || true).map(|_| ())
    }

    fn upsert_if(&self, record: AccountRecord, predicate: Arc<dyn Fn() -> bool + Send + Sync>) -> Result<bool, StoreError> {
        self.upsert_permitted(record, None, move || predicate())
    }

    fn subscribe_account_revision(&self) -> tokio::sync::watch::Receiver<u64> {
        GatewayStore::subscribe_account_revision(self)
    }

    fn remove(&self, id: &AccountId) -> Result<(), StoreError> {
        let id = id.clone();
        let accounts = self.accounts.clone();
        let quota = self.quota.clone();
        self.call_blocking(move |writer| {
            let changed = writer.conn.execute("DELETE FROM accounts WHERE id = ?1", [id.as_str()])
                .map_err(database)?;
            accounts.write().remove(&id);
            // Quota rows cascade with the account.
            quota.lock().remove(&id);
            writer.catalog_changed |= changed != 0;
            Ok(())
        })
    }
}

fn advance_catalog_generation(generation: &tokio::sync::watch::Sender<u64>) {
    generation.send_modify(|current| *current = current.wrapping_add(1));
}

fn load_policy(conn: &Connection) -> Result<PolicySnapshot, StoreError> {
    let (id, revision, policy): (String, i64, String) = conn
        .query_row("SELECT id, revision, policy_json FROM policies", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(database)?;
    Ok(PolicySnapshot {
        id: PolicyId::new(id),
        revision: u64::try_from(revision)
            .map_err(|_| StoreError::Corrupt("negative policy revision".into()))?,
        policy: decode(&policy)?,
    })
}

fn load_accounts(conn: &Connection) -> Result<BTreeMap<AccountId, AccountRecord>, StoreError> {
    let mut stmt = conn.prepare("SELECT id, family, channel_json, label, plan, secret_ref, state, origin_machine, sync_scope, created_ms, updated_ms FROM accounts").map_err(database)?;
    let mut rows = stmt.query([]).map_err(database)?;
    let mut result = BTreeMap::new();
    while let Some(row) = rows.next().map_err(database)? {
        let text = |index| row.get::<_, String>(index).map_err(database);
        let id = AccountId::new(text(0)?);
        let reference = text(5)?;
        let secret = SecretRef::for_account(&id);
        if secret.as_str() != reference {
            return Err(StoreError::Corrupt(
                "account credential reference mismatch".into(),
            ));
        }
        let record = AccountRecord {
            id: id.clone(),
            family: decode(&text(1)?)?,
            channel: decode(&text(2)?)?,
            label: text(3)?,
            plan: row.get(4).map_err(database)?,
            secret,
            state: decode(&text(6)?)?,
            origin: MachineId::new(text(7)?),
            sync: decode(&text(8)?)?,
            created_ms: row.get(9).map_err(database)?,
            updated_ms: row.get(10).map_err(database)?,
        };
        validate_channel(&record.channel)?;
        result.insert(id, record);
    }
    Ok(result)
}

pub(super) fn validate_channel(channel: &Channel) -> Result<(), StoreError> {
    if let Channel::Custom { base_url } = channel {
        validate_url(base_url)?;
    }
    Ok(())
}

fn validate_url(url: &url::Url) -> Result<(), StoreError> {
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(StoreError::Corrupt(
            "endpoint credentials and query material cannot be stored in gateway metadata".into(),
        ));
    }
    Ok(())
}

fn validate_policy(policy: &RoutingPolicy) -> Result<(), StoreError> {
    if policy.default_effort != "auto"
        && policy.default_effort.parse::<crate::canonical::Effort>().is_err()
    {
        return Err(StoreError::Corrupt("Invalid default effort.".into()));
    }
    for rule in policy.accounts.values() {
        if !rule.headers.is_empty() {
            return Err(StoreError::Corrupt(
                "credential-bearing headers must stay in the vault".into(),
            ));
        }
        if let Some(crate::provider::ProxySpec::Url(url)) = &rule.proxy {
            validate_url(url)?;
        }
    }
    Ok(())
}

pub(crate) fn read_count(row: &rusqlite::Row<'_>, column: usize) -> Result<Count, StoreError> {
    let value: Option<i64> = row.get(column).map_err(database)?;
    let quality = row
        .get_ref(column + 1)
        .map_err(database)?
        .as_str()
        .map_err(database)?;
    match (value, quality) {
        (None, "unknown") => Ok(Count::Unknown),
        (Some(value), "reported") if value >= 0 => Ok(Count::Reported(value as u64)),
        (Some(value), "estimated") if value >= 0 => Ok(Count::Estimated(value as u64)),
        _ => Err(StoreError::Corrupt("invalid stored usage counter".into())),
    }
}

pub(super) fn json(value: &impl Serialize) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|_| StoreError::Corrupt("record encoding failed".into()))
}
fn decode<T: DeserializeOwned>(value: &str) -> Result<T, StoreError> {
    serde_json::from_str(value).map_err(|_| StoreError::Corrupt("record decoding failed".into()))
}
pub(super) fn database(error: impl std::fmt::Display) -> StoreError {
    StoreError::Database(error.to_string())
}

/// Page cache, memory map and in-memory temporary storage for every
/// connection. Defaults (2 MiB cache, no mmap, temp files on disk) made each
/// usage scan re-read the database through `pread` and spill sorts to disk.
fn configure_cache(conn: &Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "cache_size", -32_768)?;
    conn.pragma_update(None, "mmap_size", 268_435_456_i64)?;
    conn.pragma_update(None, "temp_store", "memory")
}

fn configure(conn: &Connection) -> Result<(), StoreError> {
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(database)?;
    configure_cache(conn).map_err(database)?;
    conn.pragma_update(None, "foreign_keys", true)
        .map_err(database)?;
    conn.pragma_update_and_check(None, "journal_mode", "wal", |_| Ok(()))
        .map_err(database)?;
    conn.pragma_update(None, "synchronous", "normal")
        .map_err(database)?;
    conn.pragma_update(None, "secure_delete", true)
        .map_err(database)?;
    Ok(())
}

fn migrate(
    conn: &mut Connection,
    path: &Path,
    migrations: &Migrations<'_>,
) -> Result<(), StoreError> {
    let current: u32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(database)?;
    let pending = migrations.pending_migrations(conn).map_err(database)?;
    if pending < 0 {
        return Err(StoreError::Database(
            "database schema is newer than this Gateway".into(),
        ));
    }
    if pending == 0 {
        return Ok(());
    }
    let objects: i64 = conn
        .query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))
        .map_err(database)?;
    if objects > 0 {
        backup(conn, &backup_path(path, current))?;
    }
    migrations.to_latest(conn).map_err(database)?;
    if objects > 0 {
        noli_sqlite::prune_migration_backups(path, &backup_path(path, current));
    }
    Ok(())
}

/// Name of the consistent database snapshot written before upgrading version N.
pub fn backup_path(db: &Path, from: u32) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(format!(".pre-migration-v{from}"));
    PathBuf::from(name)
}

fn backup(conn: &Connection, target: &Path) -> Result<(), StoreError> {
    let mut tmp = target.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    match std::fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(database(error)),
    }
    let tmp_text = tmp
        .to_str()
        .ok_or_else(|| StoreError::Database("backup path is not valid UTF-8".into()))?;
    conn.execute("VACUUM INTO ?1", [tmp_text])
        .map_err(database)?;
    std::fs::rename(tmp, target).map_err(database)?;
    Ok(())
}

pub(super) fn sqlite_integer(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value)
        .map_err(|_| StoreError::Corrupt("counter exceeds SQLite integer range".into()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// PERFORMANCE.md section 5: the writer is WAL with `synchronous=NORMAL`
    /// and no automatic checkpoint; readers are read-only and `query_only`.
    #[test]
    fn writer_keeps_its_durability_and_readers_are_query_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = GatewayStore::open(dir.path()).unwrap();
        let (mode, synchronous, checkpoint) = store.write_blocking(|conn| {
            let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).map_err(database)?;
            let synchronous: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).map_err(database)?;
            let checkpoint: i64 = conn.query_row("PRAGMA wal_autocheckpoint", [], |r| r.get(0)).map_err(database)?;
            Ok((mode, synchronous, checkpoint))
        }).unwrap();
        assert_eq!((mode.as_str(), synchronous, checkpoint), ("wal", 1, 0));
        let query_only = store.read_blocking(|conn| {
            assert!(conn.execute_batch("CREATE TABLE scratch(x)").is_err(), "a reader refuses writes");
            conn.query_row("PRAGMA query_only", [], |r| r.get::<_, bool>(0)).map_err(database)
        }).unwrap();
        assert!(query_only, "readers are query_only");
    }

    /// One writer job that commits `bytes` of payload.
    fn ballast(store: &GatewayStore, bytes: usize) {
        store.write_blocking(move |conn| {
            conn.execute_batch("CREATE TABLE IF NOT EXISTS ballast(payload BLOB)").map_err(database)?;
            conn.execute("INSERT INTO ballast(payload) VALUES (randomblob(?1))", [bytes as i64]).map_err(database)?;
            Ok(())
        }).unwrap();
    }

    fn pooled_read(store: &GatewayStore) -> i64 {
        store.read_blocking(|conn| conn.query_row("SELECT count(*) FROM policies", [], |r| r.get(0)).map_err(database)).unwrap()
    }

    /// A checkpoint runs on its own connection and thread: with it held,
    /// writer jobs and pooled reads still complete (#285). With the writer's
    /// automatic checkpoint, it ran inside the job whose commit crossed 1000
    /// WAL pages, on the writer thread.
    #[test]
    fn writer_jobs_and_reads_continue_while_a_checkpoint_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let checkpoints = Arc::clone(store.checkpoints.checkpoints());
        let (entered_tx, entered) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        checkpoints.hold_next_for_test(Box::new(move || {
            let _ = entered_tx.send(());
            let _ = released.recv_timeout(Duration::from_secs(30));
        }));
        // About 50 WAL pages per 200 KiB job: past 1000 pages within 40.
        let mut jobs = 0;
        loop {
            if entered.try_recv().is_ok() {
                break;
            }
            if checkpoints.pending() {
                entered.recv_timeout(Duration::from_secs(10)).expect("the checkpointer took the request");
                break;
            }
            assert!(jobs < 40, "the writer never requested a checkpoint");
            ballast(&store, 200 << 10);
            jobs += 1;
        }
        assert_eq!(checkpoints.runs(), 0, "the checkpoint is held");
        let (done, finished) = mpsc::channel();
        let worker = std::thread::spawn({
            let store = Arc::clone(&store);
            move || {
                for _ in 0..3 {
                    ballast(&store, 200 << 10);
                }
                let _ = done.send(pooled_read(&store));
            }
        });
        let progressed = finished.recv_timeout(Duration::from_secs(10));
        release.send(()).unwrap();
        worker.join().unwrap();
        assert_eq!(progressed.expect("writer jobs and reads waited for the held checkpoint"), 1);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while checkpoints.runs() == 0 {
            assert!(std::time::Instant::now() < deadline, "the released checkpoint never ran");
            std::thread::sleep(Duration::from_millis(10));
        }
        let rows: i64 = store.read_blocking(|conn| conn.query_row("SELECT count(*) FROM ballast", [], |r| r.get(0)).map_err(database)).unwrap();
        assert_eq!(rows, jobs + 3);
    }

    #[derive(Default)]
    struct Gate {
        armed: bool,
        entered: bool,
        released: bool,
    }

    static GATE: parking_lot::Mutex<Gate> = parking_lot::Mutex::new(Gate { armed: false, entered: false, released: false });
    static GATE_CHANGED: parking_lot::Condvar = parking_lot::Condvar::new();

    /// A WAL hook for the writer: SQLite runs it inside the commit, after the
    /// WAL append, where the automatic checkpoint ran. Armed, it holds the
    /// commit there until released.
    fn gated_commit(_: &rusqlite::hooks::Wal, _pages: std::ffi::c_int) -> rusqlite::Result<()> {
        let mut gate = GATE.lock();
        if gate.armed {
            gate.armed = false;
            gate.entered = true;
            GATE_CHANGED.notify_all();
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while !gate.released && !GATE_CHANGED.wait_until(&mut gate, deadline).timed_out() {}
        }
        Ok(())
    }

    /// Pooled reads never wait for the writer: one completes while a writer
    /// commit is held inside SQLite.
    #[test]
    fn reads_complete_while_a_writer_commit_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        store.write_blocking(|conn| {
            conn.wal_hook(Some(gated_commit));
            Ok(())
        }).unwrap();
        *GATE.lock() = Gate { armed: true, ..Gate::default() };
        let writer = std::thread::spawn({
            let store = Arc::clone(&store);
            move || ballast(&store, 1024)
        });
        {
            let mut gate = GATE.lock();
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !gate.entered && !GATE_CHANGED.wait_until(&mut gate, deadline).timed_out() {}
            assert!(gate.entered, "the commit reached its WAL hook");
        }
        let (done, read) = mpsc::channel();
        let reader = std::thread::spawn({
            let store = Arc::clone(&store);
            move || { let _ = done.send(pooled_read(&store)); }
        });
        let completed = read.recv_timeout(Duration::from_secs(2));
        let acknowledged = writer.is_finished();
        GATE.lock().released = true;
        GATE_CHANGED.notify_all();
        writer.join().unwrap();
        reader.join().unwrap();
        assert!(!acknowledged, "the writer job finished while its commit was held");
        assert_eq!(completed.expect("a pooled read waited for the writer's held commit"), 1);
    }

    /// Whether another thread can close the pool within 100 ms, as the
    /// checkpointer does to reclaim an oversized WAL.
    fn pool_closes(reads: &Arc<ReadPool>) -> bool {
        let reads = Arc::clone(reads);
        std::thread::spawn(move || reads.close_for_test(Duration::from_millis(100)).is_some()).join().unwrap()
    }

    /// Every pooled read, blocking or async, holds its lease for its whole
    /// operation: while one runs the checkpointer cannot close the pool, and
    /// once reads return it can (PERFORMANCE.md section 5).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pooled_read_holds_the_gate_for_its_whole_operation() {
        let dir = tempfile::tempdir().unwrap();
        let store = GatewayStore::open(dir.path()).unwrap();
        let reads = Arc::clone(&store.reads);
        let blocking = store.read_blocking(|conn| {
            conn.query_row("SELECT count(*) FROM policies", [], |r| r.get::<_, i64>(0)).map_err(database)?;
            Ok(pool_closes(&reads))
        }).unwrap();
        let pooled = store.read({
            let reads = Arc::clone(&reads);
            move |conn| {
                conn.query_row("SELECT count(*) FROM policies", [], |r| r.get::<_, i64>(0)).map_err(database)?;
                Ok(pool_closes(&reads))
            }
        }).await.unwrap();
        assert!(!blocking, "the pool closed during a blocking read");
        assert!(!pooled, "the pool closed during an async read");
        assert!(pool_closes(&reads), "the pool closes once reads return");
    }

    /// Reads beyond the pool's connections wait for one without holding the
    /// checkpointer back: the pool closes once the leased reads return, and
    /// every waiting read completes once it reopens.
    #[test]
    fn reads_beyond_the_pool_size_never_hold_reclamation_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let readers: Vec<_> = (0..MAX_READERS * 3)
            .map(|_| {
                let store = Arc::clone(&store);
                std::thread::spawn(move || store.read_blocking(|conn| {
                    conn.query_row("SELECT count(*) FROM policies", [], |r| r.get::<_, i64>(0)).map_err(database)?;
                    std::thread::sleep(Duration::from_millis(100));
                    Ok(())
                }))
            })
            .collect();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(store.reads.leased_for_test(), MAX_READERS, "the other reads wait for a connection");
        // Admitted reads take 100 ms; waiting ones would hold it for 300 ms more.
        let started = std::time::Instant::now();
        let closed = store.reads.close_for_test(Duration::from_secs(2)).expect("the pool closed");
        let waited = started.elapsed();
        assert_eq!(store.reads.leased_for_test(), 0, "no waiting read was admitted while closed");
        drop(closed);
        for reader in readers {
            reader.join().unwrap().unwrap();
        }
        assert!(waited < Duration::from_millis(250), "closing waited {waited:?} for reads that only wanted a connection");
    }

    /// Writer jobs that read before they write, as `begin_request` and
    /// `finish_request` do, never fail while escalations reclaim the WAL
    /// under overlapping pooled reads: the escalation's `TRUNCATE` holds the
    /// WAL write lock, and a deferred transaction that has read first could
    /// not wait for it (`database is locked`, #287 integration). The writer
    /// begins `IMMEDIATE` and waits instead.
    #[test]
    fn read_then_write_jobs_never_fail_while_the_wal_is_reclaimed() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let checkpoints = Arc::clone(store.checkpoints.checkpoints());
        checkpoints.set_high_water_for_test(1 << 20);
        store.write_blocking(|conn| conn.execute_batch("CREATE TABLE ballast(payload BLOB)").map_err(database)).unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let readers: Vec<_> = (0..MAX_READERS)
            .map(|_| {
                let (store, stop) = (Arc::clone(&store), Arc::clone(&stop));
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Acquire) {
                        store.read_blocking(|conn| {
                            conn.execute_batch("BEGIN").map_err(database)?;
                            conn.query_row("SELECT count(*) FROM ballast", [], |r| r.get::<_, i64>(0)).map_err(database)?;
                            std::thread::sleep(Duration::from_millis(3));
                            conn.execute_batch("COMMIT").map_err(database)
                        }).unwrap();
                    }
                })
            })
            .collect();
        let mut failures = Vec::new();
        // Each job pauses between its read and its write, as one computing
        // its update does, so a deferred one is caught mid-way.
        for _ in 0..300 {
            let result = store.write_blocking(|conn| {
                let tx = conn.transaction().map_err(database)?;
                tx.query_row("SELECT count(*) FROM ballast", [], |r| r.get::<_, i64>(0)).map_err(database)?;
                std::thread::sleep(Duration::from_millis(2));
                tx.execute("INSERT INTO ballast(payload) VALUES (randomblob(65536))", []).map_err(database)?;
                tx.commit().map_err(database)
            });
            if let Err(error) = result {
                failures.push(error.to_string());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        stop.store(true, Ordering::Release);
        for reader in readers {
            reader.join().unwrap();
        }
        assert!(failures.is_empty(), "{} writer jobs failed: {:?}; {checkpoints:?}", failures.len(), &failures[..failures.len().min(3)]);
        assert!(checkpoints.reclaims() > 0, "the WAL was reclaimed meanwhile: {checkpoints:?}");
    }

    /// Measurement for #285, not a gate: writer job latency while jobs commit
    /// 200 KiB each, so a checkpoint is due every 1000 WAL pages (about
    /// 4 MiB). Run it on the disk being measured (`TMPDIR`), for example under
    /// a disk-write loop:
    /// `cargo test -p noli-gateway --lib writer_job_latency_behind_checkpoints -- --ignored --nocapture`.
    #[test]
    #[ignore = "measurement: run on a loaded disk with --nocapture"]
    fn writer_job_latency_behind_checkpoints() {
        const JOBS: usize = 120;
        let dir = tempfile::tempdir().unwrap();
        let store = GatewayStore::open(dir.path()).unwrap();
        let mut jobs = Vec::with_capacity(JOBS);
        for _ in 0..JOBS {
            let started = std::time::Instant::now();
            ballast(&store, 200 << 10);
            jobs.push(started.elapsed());
        }
        jobs.sort();
        let at = |q: f64| jobs[((jobs.len() - 1) as f64 * q).round() as usize];
        let slow = jobs.iter().filter(|d| **d >= Duration::from_millis(50)).count();
        eprintln!(
            "writer jobs: n={} p50={:?} p90={:?} p99={:?} max={:?} >=50ms={slow}",
            jobs.len(), at(0.5), at(0.9), at(0.99), at(1.0),
        );
        // Checkpoints on a loaded disk outlast the burst; report once they settle.
        let burst = std::time::Instant::now();
        let checkpoints = store.checkpoints.checkpoints();
        while (checkpoints.pending() || checkpoints.runs() == 0) && burst.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_secs(2));
        let wal = std::fs::metadata(dir.path().join("gateway/gateway.db-wal")).map_or(0, |m| m.len());
        eprintln!("{:?} after the burst: {} checkpoints, WAL file {wal} bytes", burst.elapsed(), checkpoints.runs());
    }

    #[test]
    fn failed_upgrade_preserves_old_version_rows_and_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gateway.db");
        let mut conn = Connection::open(&path).unwrap();
        configure(&conn).unwrap();
        conn.execute_batch("CREATE TABLE sample(value TEXT);")
            .unwrap();
        conn.execute("INSERT INTO sample VALUES ('retained')", [])
            .unwrap();
        let bad = Migrations::new(vec![M::up(
            "CREATE TABLE temporary_upgrade(value TEXT); INSERT INTO missing_table VALUES (1);",
        )]);
        assert!(migrate(&mut conn, &path, &bad).is_err());
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name = 'temporary_upgrade'",
                [],
                |r| r.get::<_, u32>(0)
            )
            .unwrap(),
            0
        );
        let backup = Connection::open(backup_path(&path, 0)).unwrap();
        assert_eq!(
            backup
                .query_row("SELECT value FROM sample", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "retained"
        );
        let good = Migrations::new(vec![M::up(
            "ALTER TABLE sample ADD COLUMN enabled INTEGER NOT NULL DEFAULT 1;",
        )]);
        migrate(&mut conn, &path, &good).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row("SELECT value, enabled FROM sample", [], |r| Ok((
                r.get::<_, String>(0)?,
                r.get::<_, bool>(1)?
            )))
            .unwrap(),
            ("retained".into(), true)
        );
    }
}
