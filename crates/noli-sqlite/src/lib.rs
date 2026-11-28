//! Off-writer WAL checkpoints and reader admission for Noli's SQLite stores
//! (PERFORMANCE.md section 5, "Connection architecture").
//!
//! SQLite's automatic checkpoint runs inside the commit that takes the WAL
//! past its threshold, on the writer, with the WAL and database fsyncs that a
//! `synchronous=NORMAL` commit otherwise never makes. Everything queued
//! behind that writer waits for them (#275, #285). A store instead calls
//! [`configure_writer`] on its writer connection and starts a
//! [`Checkpointer`]: the writer's WAL hook only asks the checkpointer's
//! thread, which checkpoints on its own connection.
//!
//! A store's pure reads lease connections from its [`ReadPool`] for the life
//! of their read transaction. When the WAL has passed its high-water mark,
//! the checkpointer closes the pool: new reads wait while the leased ones
//! finish, so the WAL that overlapping readers kept pinned can be reset.

use std::cell::{Cell, RefCell};
use std::ffi::c_int;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use rusqlite::hooks::Wal;
use rusqlite::{Connection, OpenFlags};

/// Retains one pre-migration backup per database: the newest, supplied as `keep`.
/// Older backups and abandoned `.tmp` copies are removed on a best-effort basis.
pub fn prune_migration_backups(db: &Path, keep: &Path) {
    let Some(name) = db.file_name() else {
        return;
    };
    let mut prefix = name.to_os_string();
    prefix.push(".pre-migration-v");
    let parent = db.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let mut warned = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(suffix) = name.as_encoded_bytes().strip_prefix(prefix.as_encoded_bytes()) else {
            continue;
        };
        let version = suffix.strip_suffix(b".tmp").unwrap_or(suffix);
        if version.is_empty() || !version.iter().all(u8::is_ascii_digit)
            || db.with_file_name(&name) == keep
        {
            continue;
        }
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        if let Err(error) = std::fs::remove_file(&path)
            && !warned
        {
            tracing::warn!(path = %path.display(), %error, "Failed to prune migration backup");
            warned = true;
        }
    }
}

/// WAL pages that request a checkpoint: SQLite's own automatic threshold.
pub const CHECKPOINT_PAGES: c_int = 1000;

/// A WAL file left larger than this after a burst is trimmed to it when
/// SQLite next reuses it (`journal_size_limit`).
pub const WAL_SIZE_LIMIT: i64 = 16 << 20;

/// A WAL file larger than this after a PASSIVE checkpoint escalates: the
/// checkpointer closes the [`ReadPool`], catches up and runs `TRUNCATE`. A
/// PASSIVE checkpoint never resets the WAL, and SQLite reuses it from the
/// start only when no reader is using it, so continuously overlapping readers
/// would otherwise let it grow without bound.
pub const WAL_HIGH_WATER: i64 = 4 * WAL_SIZE_LIMIT;

/// The longest the checkpointer waits, with the pool closed, for leased
/// reads to finish. New reads (except [`preempting`] ones) wait meanwhile, so
/// a read's admission waits at most this long plus the reclamation.
pub const GATE_WAIT: Duration = Duration::from_secs(1);

/// The longest an escalation spends catching up with the writer before it
/// closes the pool, and its pause when reads held a pass back.
const CATCH_UP: Duration = Duration::from_secs(1);
const CATCH_UP_PAUSE: Duration = Duration::from_millis(10);

/// The busy wait of an escalation's `TRUNCATE`, for the writer's
/// transaction and any [`preempting`] read. The catch-up before it copies
/// without blocking the writer, so the `TRUNCATE` holds the WAL write lock
/// only to copy what was committed since, sync and reset the file.
const ESCALATION_WAIT: Duration = Duration::from_millis(100);

/// The connection's busy wait for its PASSIVE checkpoints, which wait for no
/// lock but the checkpoint lock.
const BUSY_WAIT: Duration = Duration::from_secs(5);

/// First and longest wait before retrying (PERFORMANCE.md section 6): a
/// checkpoint that could not finish (busy, behind readers or the writer); an
/// error; an escalation that could not reclaim the WAL (busy behind the
/// writer, or writes outpacing it); an escalation whose leased reads
/// outlasted [`GATE_WAIT`].
/// Commit requests cut the first short, never the others. The last starts at
/// [`GATE_WAIT`], so reads that break the short-read rule cost new reads at
/// most half of each second, then less.
const RETRY_BEHIND: (Duration, Duration) = (Duration::from_millis(10), Duration::from_secs(1));
const RETRY_FAILED: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(30));
const RETRY_ESCALATION: (Duration, Duration) = (Duration::from_millis(100), Duration::from_secs(5));
const RETRY_GATE: (Duration, Duration) = (GATE_WAIT, Duration::from_secs(30));

thread_local! {
    /// The checkpoint requests of the writer connection this thread runs
    /// ([`bind_writer`]); read by [`wal_committed`] inside its commits.
    static WRITER: Cell<Option<Arc<Checkpoints>>> = const { Cell::new(None) };
}

/// Moves checkpoints off `conn`, a store's writer: no automatic checkpoint
/// (`wal_autocheckpoint=0`), a WAL hook that asks the checkpointer bound to
/// the committing thread ([`bind_writer`]) once the WAL reaches
/// [`CHECKPOINT_PAGES`], and [`WAL_SIZE_LIMIT`]. Durability is unchanged.
///
/// Its transactions (`Connection::transaction`, `unchecked_transaction`)
/// begin `IMMEDIATE`. An escalated `TRUNCATE` holds the WAL write lock on
/// the checkpointer's connection; a deferred transaction that read first
/// and then writes cannot wait for that lock (SQLite skips the busy handler
/// inside a read transaction, to avoid deadlock) and fails with `database is
/// locked`. Beginning `IMMEDIATE` takes the write lock up front, where the
/// writer's busy timeout waits for the checkpoint instead. A store's writer
/// is its only writer, so this costs nothing else.
pub fn configure_writer(conn: &mut Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "wal_autocheckpoint", 0)?;
    conn.pragma_update(None, "journal_size_limit", WAL_SIZE_LIMIT)?;
    conn.wal_hook(Some(wal_committed));
    conn.set_transaction_behavior(rusqlite::TransactionBehavior::Immediate);
    Ok(())
}

/// Binds the calling thread's writer commits to `checkpoints` and returns
/// the previous binding. A writer thread binds once; a mutex-guarded writer
/// binds while its guard is held and restores the previous binding on release.
pub fn bind_writer(checkpoints: Option<Arc<Checkpoints>>) -> Option<Arc<Checkpoints>> {
    WRITER.replace(checkpoints)
}

/// The writer's WAL hook. SQLite calls it inside each commit, once its frames
/// are in the WAL, with the WAL's size in pages. It replaces the automatic
/// checkpoint, which ran right here with its fsyncs: it only asks.
fn wal_committed(_: &Wal, pages: c_int) -> rusqlite::Result<()> {
    if pages >= CHECKPOINT_PAGES {
        WRITER.with(|cell| {
            let checkpoints = cell.take();
            if let Some(checkpoints) = &checkpoints {
                checkpoints.request();
            }
            cell.set(checkpoints);
        });
    }
    Ok(())
}

/// Opens one of a [`ReadPool`]'s read-only connections to the database at
/// the given path, with the store's settings.
pub type Connect = Box<dyn Fn(&Path) -> rusqlite::Result<Connection> + Send + Sync>;

/// A store's read-only connections for pure reads, and their admission.
///
/// Every pooled read holds a [`ReadLease`] for its whole read transaction,
/// and leases are what the checkpointer waits for: to reclaim a WAL past
/// [`WAL_HIGH_WATER`] it closes the pool, so new reads wait while the leased
/// ones finish (at most [`GATE_WAIT`]), then reopens it. A read waiting for a
/// connection or for the pool to reopen holds no lease, so it is never
/// counted as an active transaction, and connection slots and admission sit
/// under one lock, so neither can wait for the other. Reads must therefore
/// be short and synchronous: SQLite only, no other I/O, locks or awaiting
/// while a lease is held.
///
/// Two kinds of read pass a closed pool: a read on a thread that already
/// holds a lease of this pool (a nested read, which the closing checkpointer
/// is waiting for), and a read inside [`preempting`] (Stop, acceptance),
/// which never waits for reclamation and may open one connection beyond
/// the pool's size.
pub struct ReadPool {
    path: PathBuf,
    size: usize,
    connect: Connect,
    readers: Mutex<Readers>,
    changed: Condvar,
}

#[derive(Default)]
struct Readers {
    idle: Vec<Connection>,
    /// Connections open or opening, leased or idle.
    open: usize,
    /// Leases out: admitted reads.
    leased: usize,
    /// Leases of reads that don't preempt: at most the pool's size, so
    /// [`PREEMPTING_RESERVE`] connections stay free for preempting reads
    /// even once they are open and idle.
    ordinary: usize,
    /// Closers holding the pool closed (the checkpointer; tests).
    closers: usize,
}

/// Connections beyond the pool's size that only [`preempting`] reads use,
/// so one never waits for ordinary reads to return a connection: ordinary
/// reads lease at most the pool's size, idle or new, and every connection
/// counts against `size + PREEMPTING_RESERVE`.
const PREEMPTING_RESERVE: usize = 1;

thread_local! {
    /// The pools this thread holds leases of, once per lease.
    static LEASED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    /// Depth of [`preempting`] scopes on this thread.
    static PREEMPTING: Cell<usize> = const { Cell::new(0) };
}

/// Runs `read` with this thread's pooled reads preempting: they pass a pool
/// the checkpointer has closed to reclaim the WAL, so they never wait for
/// reclamation. For the few short reads that preemption and acceptance
/// depend on (Stop, Send acceptance); a read here may pin the WAL during a
/// reclamation, which then retries.
pub fn preempting<R>(read: impl FnOnce() -> R) -> R {
    struct Scope;
    impl Drop for Scope {
        fn drop(&mut self) {
            PREEMPTING.set(PREEMPTING.get() - 1);
        }
    }
    PREEMPTING.set(PREEMPTING.get() + 1);
    let _scope = Scope;
    read()
}

/// One admitted read ([`ReadPool::acquire`]): a connection, returned to the
/// pool on drop if it holds no transaction, and the admission the
/// checkpointer waits for. It stays on the thread that acquired it; leases
/// may drop in any order.
pub struct ReadLease<'a> {
    pool: &'a ReadPool,
    conn: Option<Connection>,
    /// Counted against the ordinary reads' share of the pool.
    ordinary: bool,
    _thread: PhantomData<*const ()>,
}

impl std::ops::Deref for ReadLease<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        match &self.conn {
            Some(conn) => conn,
            None => unreachable!("a lease holds its connection until it drops"),
        }
    }
}

impl std::fmt::Debug for ReadLease<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadLease").finish_non_exhaustive()
    }
}

/// The pool held closed ([`ReadPool::close`]); reopens it on drop.
#[derive(Debug)]
pub struct ClosedReads<'a> {
    pool: &'a ReadPool,
}

impl ReadPool {
    /// A pool of connections to `path`, opened lazily by `connect`: at most
    /// `size` for ordinary reads, plus [`PREEMPTING_RESERVE`] that only
    /// preempting reads use.
    pub fn new(path: PathBuf, size: usize, connect: Connect) -> Arc<Self> {
        Arc::new(Self { path, size, connect, readers: Mutex::new(Readers::default()), changed: Condvar::new() })
    }

    fn key(&self) -> usize {
        std::ptr::from_ref(self) as usize
    }

    /// Waits for admission and a connection, then leases it.
    pub fn acquire(&self) -> rusqlite::Result<ReadLease<'_>> {
        let key = self.key();
        let nested = LEASED.with(|leased| leased.borrow().contains(&key));
        let preempting = PREEMPTING.get() > 0;
        let mut readers = self.readers.lock();
        let opening = loop {
            let admitted = readers.closers == 0 || nested || preempting;
            if admitted && (preempting || readers.ordinary < self.size) {
                if let Some(conn) = readers.idle.pop() {
                    readers.leased += 1;
                    readers.ordinary += usize::from(!preempting);
                    break Some(conn);
                }
                if readers.open < self.size + PREEMPTING_RESERVE {
                    readers.open += 1;
                    readers.leased += 1;
                    readers.ordinary += usize::from(!preempting);
                    break None;
                }
            }
            self.changed.wait(&mut readers);
        };
        drop(readers);
        LEASED.with(|leased| leased.borrow_mut().push(key));
        let mut lease = ReadLease { pool: self, conn: opening, ordinary: !preempting, _thread: PhantomData };
        if lease.conn.is_none() {
            // Opened outside the lock; admitted already, so a closing
            // checkpointer waits for it like any other lease.
            lease.conn = Some((self.connect)(&self.path)?);
        }
        Ok(lease)
    }

    /// Closes the pool, waits at most `wait` for the leased reads to return,
    /// and holds it closed until the guard drops. `None`, with the pool open
    /// again, when leases outlasted the wait.
    fn close(&self, wait: Duration) -> Option<ClosedReads<'_>> {
        let deadline = Instant::now() + wait;
        let mut readers = self.readers.lock();
        readers.closers += 1;
        while readers.leased > 0 {
            if self.changed.wait_until(&mut readers, deadline).timed_out() && readers.leased > 0 {
                readers.closers -= 1;
                self.changed.notify_all();
                return None;
            }
        }
        Some(ClosedReads { pool: self })
    }

    /// Closes the pool as the checkpointer does: test support.
    #[doc(hidden)]
    pub fn close_for_test(&self, wait: Duration) -> Option<ClosedReads<'_>> {
        self.close(wait)
    }

    /// Leases out now: test support.
    #[doc(hidden)]
    pub fn leased_for_test(&self) -> usize {
        self.readers.lock().leased
    }

    /// Connections open now, leased or idle: test support.
    #[doc(hidden)]
    pub fn open_for_test(&self) -> usize {
        self.readers.lock().open
    }
}

impl std::fmt::Debug for ReadPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadPool").field("path", &self.path).field("size", &self.size).finish_non_exhaustive()
    }
}

impl Drop for ClosedReads<'_> {
    fn drop(&mut self) {
        self.pool.readers.lock().closers -= 1;
        self.pool.changed.notify_all();
    }
}

impl Drop for ReadLease<'_> {
    fn drop(&mut self) {
        let key = self.pool.key();
        LEASED.with(|leased| {
            let mut leased = leased.borrow_mut();
            if let Some(at) = leased.iter().rposition(|pool| *pool == key) {
                leased.remove(at);
            }
        });
        // Only a connection outside any transaction serves another read; one
        // still in a transaction closes here, ending it, outside the lock.
        let conn = self.conn.take().filter(|conn| conn.is_autocommit() && !std::thread::panicking());
        let mut readers = self.pool.readers.lock();
        readers.leased -= 1;
        readers.ordinary -= usize::from(self.ordinary);
        match conn {
            Some(conn) => readers.idle.push(conn),
            None => readers.open -= 1,
        }
        drop(readers);
        self.pool.changed.notify_all();
    }
}

/// One checkpoint's result: SQLite's `(busy, log, checkpointed)` row, or the
/// error it failed with.
type Outcome = rusqlite::Result<(i64, i64, i64)>;

/// Requests from a writer to its checkpointer thread.
pub struct Checkpoints {
    state: Mutex<State>,
    wake: Condvar,
    runs: AtomicUsize,
    completed: AtomicUsize,
    escalations: AtomicUsize,
    reclaims: AtomicUsize,
    gate_timeouts: AtomicUsize,
    /// Nanoseconds, the longest an escalation has kept new reads waiting.
    longest_closure: AtomicU64,
    high_water: AtomicI64,
    hold: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    injected: Mutex<Vec<Outcome>>,
}

impl std::fmt::Debug for Checkpoints {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Checkpoints")
            .field("runs", &self.runs())
            .field("completed", &self.completed())
            .field("escalations", &self.escalations())
            .field("reclaims", &self.reclaims())
            .field("gate_timeouts", &self.gate_timeouts())
            .field("longest_closure", &self.longest_closure())
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct State {
    requested: bool,
    stopped: bool,
}

impl Checkpoints {
    /// Coalesces: any number of requests before the thread wakes run one checkpoint.
    fn request(&self) {
        let mut state = self.state.lock();
        if !state.requested {
            state.requested = true;
            self.wake.notify_one();
        }
    }

    /// Checkpoints attempted so far.
    pub fn runs(&self) -> usize {
        self.runs.load(Ordering::SeqCst)
    }

    /// Checkpoints that left nothing past the threshold to retry.
    pub fn completed(&self) -> usize {
        self.completed.load(Ordering::SeqCst)
    }

    /// Checkpoints escalated past PASSIVE because the WAL passed its high-water mark.
    pub fn escalations(&self) -> usize {
        self.escalations.load(Ordering::SeqCst)
    }

    /// Escalations that reset the WAL.
    pub fn reclaims(&self) -> usize {
        self.reclaims.load(Ordering::SeqCst)
    }

    /// Escalations given up because leased reads outlasted [`GATE_WAIT`].
    pub fn gate_timeouts(&self) -> usize {
        self.gate_timeouts.load(Ordering::SeqCst)
    }

    /// The longest an escalation has kept the pool closed, so new reads
    /// waiting: its wait for leased reads plus the reclamation.
    pub fn longest_closure(&self) -> Duration {
        Duration::from_nanos(self.longest_closure.load(Ordering::SeqCst))
    }

    fn closed_for(&self, closure: Duration) {
        self.longest_closure.fetch_max(u64::try_from(closure.as_nanos()).unwrap_or(u64::MAX), Ordering::SeqCst);
    }

    /// Whether a request waits for the thread.
    pub fn pending(&self) -> bool {
        self.state.lock().requested
    }

    /// Runs `hold` on the checkpoint thread just before its next checkpoint;
    /// tests use it to hold a checkpoint in progress.
    #[doc(hidden)]
    pub fn hold_next_for_test(&self, hold: Box<dyn FnOnce() + Send>) {
        *self.hold.lock() = Some(hold);
    }

    /// Replaces the results of the next checkpoints, in order, without
    /// running them; tests use it for busy and failing checkpoints.
    #[doc(hidden)]
    pub fn inject_for_test(&self, outcomes: Vec<rusqlite::Result<(i64, i64, i64)>>) {
        let mut injected = self.injected.lock();
        *injected = outcomes;
        injected.reverse();
    }

    /// Lowers the high-water mark; tests use it to escalate on small WALs.
    #[doc(hidden)]
    pub fn set_high_water_for_test(&self, bytes: i64) {
        self.high_water.store(bytes, Ordering::SeqCst);
    }
}

/// Why a [`Checkpointer`] did not start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("could not open the checkpoint connection: {0}")]
    Open(#[from] rusqlite::Error),
    #[error("could not start the checkpoint thread: {0}")]
    Spawn(#[source] std::io::Error),
}

/// A dedicated thread with its own connection that runs
/// `wal_checkpoint(PASSIVE)` when its writer reports the WAL has reached
/// [`CHECKPOINT_PAGES`]. Idle otherwise: no timer, no database access.
///
/// A checkpoint that could not finish (busy, or frames left behind readers
/// or the writer) is retried after 10 ms, doubling to 1 s, until one does;
/// an error is retried after 1 s, doubling to 30 s. When the WAL file has
/// passed [`WAL_HIGH_WATER`] after a PASSIVE checkpoint, it escalates: it
/// catches up with PASSIVE passes, closes the store's [`ReadPool`] and waits
/// at most [`GATE_WAIT`] for leased reads to finish; with no reader left in
/// the WAL, a `TRUNCATE` copies the rest and resets the WAL, and the pool
/// reopens. An escalation that could not reset the WAL
/// is retried after 100 ms, doubling to 5 s; one whose leased reads outlasted
/// [`GATE_WAIT`], after 1 s, doubling to 30 s. Commits never cut those waits
/// short. Dropping it waits for a checkpoint in progress.
pub struct Checkpointer {
    shared: Arc<Checkpoints>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl std::fmt::Debug for Checkpointer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Checkpointer").field("checkpoints", &self.shared).finish_non_exhaustive()
    }
}

impl Checkpointer {
    /// Opens the checkpoint connection to the WAL database at `path` and
    /// starts its thread, named `thread`. `readers` is the store's pool of
    /// read connections, which an escalation closes; without one it closes
    /// nothing.
    pub fn start(path: &Path, thread: &str, readers: Option<Arc<ReadPool>>) -> Result<Self, StartError> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        conn.busy_timeout(BUSY_WAIT)?;
        // The checkpointing connection's level decides the checkpoint's syncs:
        // the WAL before it is copied back and the database after, exactly as
        // the writer's automatic checkpoint did.
        conn.pragma_update(None, "synchronous", "normal")?;
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        let shared = Arc::new(Checkpoints {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
            runs: AtomicUsize::new(0),
            completed: AtomicUsize::new(0),
            escalations: AtomicUsize::new(0),
            reclaims: AtomicUsize::new(0),
            gate_timeouts: AtomicUsize::new(0),
            longest_closure: AtomicU64::new(0),
            high_water: AtomicI64::new(WAL_HIGH_WATER),
            hold: Mutex::new(None),
            injected: Mutex::new(Vec::new()),
        });
        let worker = Worker { conn, wal: PathBuf::from(wal), readers, shared: Arc::clone(&shared) };
        let thread = std::thread::Builder::new()
            .name(thread.into())
            .spawn(move || worker.run())
            .map_err(StartError::Spawn)?;
        Ok(Self { shared, thread: Some(thread) })
    }

    /// The requests a writer binds with [`bind_writer`].
    pub fn checkpoints(&self) -> &Arc<Checkpoints> {
        &self.shared
    }
}

impl Drop for Checkpointer {
    fn drop(&mut self) {
        {
            let mut state = self.shared.state.lock();
            state.stopped = true;
            self.shared.wake.notify_one();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn checkpoint(conn: &Connection, mode: &str) -> Outcome {
    conn.query_row(&format!("PRAGMA wal_checkpoint({mode})"), [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
}

/// Whether a checkpoint left nothing to retry: it ran (not busy), and any
/// frames it could not copy back are under the request threshold.
fn finished(outcome: &Outcome) -> bool {
    matches!(outcome, Ok((0, log, copied)) if *log >= 0 && (copied >= log || *log < i64::from(CHECKPOINT_PAGES)))
}

fn wal_size(wal: &Path) -> i64 {
    std::fs::metadata(wal).map_or(0, |m| i64::try_from(m.len()).unwrap_or(i64::MAX))
}

/// What the thread does next.
enum Next {
    /// Wait for a request.
    Idle,
    /// Retry after this delay, or sooner on a request.
    Soon(Duration),
    /// Retry after this delay; requests wait for it.
    After(Duration),
}

struct Worker {
    conn: Connection,
    wal: PathBuf,
    readers: Option<Arc<ReadPool>>,
    shared: Arc<Checkpoints>,
}

impl Worker {
    fn run(self) {
        let shared = &self.shared;
        let mut next = Next::Idle;
        // The current streaks, each warned about once.
        let mut failing = false;
        let mut gate_blocked = false;
        // Delays of the current retry streaks, to double.
        let (mut behind, mut failed, mut escalation) = (None, None, None);
        loop {
            {
                let mut state = shared.state.lock();
                let (deadline, requests_wait) = match next {
                    Next::Idle => (None, false),
                    Next::Soon(delay) => (Some(Instant::now() + delay), false),
                    Next::After(delay) => (Some(Instant::now() + delay), true),
                };
                loop {
                    if state.stopped {
                        return;
                    }
                    if state.requested && !requests_wait {
                        break;
                    }
                    match deadline {
                        Some(deadline) => {
                            if shared.wake.wait_until(&mut state, deadline).timed_out() {
                                break;
                            }
                        }
                        None => shared.wake.wait(&mut state),
                    }
                }
                state.requested = false;
            }
            let hold = shared.hold.lock().take();
            if let Some(hold) = hold {
                hold();
            }
            let injected = shared.injected.lock().pop();
            // An escalation's retry range: it never yields to commit requests.
            let (outcome, escalated) = match injected {
                Some(outcome) => (outcome, None),
                None => {
                    // PASSIVE never waits for readers or the writer, and never blocks them.
                    let outcome = checkpoint(&self.conn, "PASSIVE");
                    if wal_size(&self.wal) > shared.high_water.load(Ordering::SeqCst) {
                        shared.escalations.fetch_add(1, Ordering::SeqCst);
                        match self.escalate() {
                            Some(outcome) => {
                                gate_blocked = false;
                                (outcome, Some(RETRY_ESCALATION))
                            }
                            None => {
                                shared.gate_timeouts.fetch_add(1, Ordering::SeqCst);
                                // Once per streak of escalations that leased reads outlasted.
                                if !gate_blocked {
                                    gate_blocked = true;
                                    tracing::warn!(
                                        wal_bytes = wal_size(&self.wal),
                                        "SQLite WAL is past its high-water mark and leased reads did not finish within {GATE_WAIT:?}; retrying",
                                    );
                                }
                                (Ok((1, -1, -1)), Some(RETRY_GATE))
                            }
                        }
                    } else {
                        (outcome, None)
                    }
                }
            };
            shared.runs.fetch_add(1, Ordering::SeqCst);
            if let Err(error) = &outcome {
                // Once per failing streak.
                if !failing {
                    failing = true;
                    tracing::warn!(%error, "SQLite WAL checkpoint failed");
                }
            } else {
                failing = false;
            }
            next = if finished(&outcome) {
                (behind, failed, escalation) = (None, None, None);
                shared.completed.fetch_add(1, Ordering::SeqCst);
                Next::Idle
            } else if let Some(range) = escalated {
                let delay = backoff(escalation, range);
                escalation = Some(delay);
                Next::After(delay)
            } else if outcome.is_err() {
                let delay = backoff(failed, RETRY_FAILED);
                failed = Some(delay);
                Next::After(delay)
            } else {
                let delay = backoff(behind, RETRY_BEHIND);
                behind = Some(delay);
                Next::Soon(delay)
            };
        }
    }

    /// Closes the pool (new reads wait, leased ones finish within
    /// [`GATE_WAIT`]), reclaims the WAL and reopens the pool. `None` when
    /// leased reads outlasted the wait; the pool is open again either way.
    fn escalate(&self) -> Option<Outcome> {
        self.catch_up();
        let Some(readers) = &self.readers else { return Some(self.reclaim()) };
        let closing = Instant::now();
        let Some(closed) = readers.close(GATE_WAIT) else {
            self.shared.closed_for(closing.elapsed());
            return None;
        };
        let outcome = self.reclaim();
        drop(closed);
        self.shared.closed_for(closing.elapsed());
        Some(outcome)
    }

    /// Before closing the pool, PASSIVE passes copy what the writer has
    /// committed, without blocking reads or the writer, until fewer than
    /// [`CHECKPOINT_PAGES`] frames are left or [`CATCH_UP`] has passed. A
    /// pass that copied nothing was held back by reads (one that reads only
    /// the database file blocks any copy); those are short, so the next pass
    /// waits a moment for them. The copy left for the closed pool stays
    /// small.
    fn catch_up(&self) {
        let started = Instant::now();
        let mut copied = None;
        loop {
            let Ok((_, log, now)) = checkpoint(&self.conn, "PASSIVE") else { return };
            if log - now < i64::from(CHECKPOINT_PAGES) || started.elapsed() >= CATCH_UP {
                return;
            }
            if copied == Some(now) {
                std::thread::sleep(CATCH_UP_PAUSE);
            }
            copied = Some(now);
        }
    }

    /// With no pooled read left in the WAL, `TRUNCATE` copies what was
    /// committed since the catch-up, syncs, and resets the WAL. It holds the
    /// WAL write lock meanwhile, so commits wait for that copy and its two
    /// syncs, as they waited for every automatic checkpoint before (#275),
    /// now only past the high-water mark. The pool stays closed throughout:
    /// a read admitted before the WAL is fully copied would pin it again.
    fn reclaim(&self) -> Outcome {
        self.conn.busy_timeout(ESCALATION_WAIT)?;
        let outcome = checkpoint(&self.conn, "TRUNCATE");
        self.conn.busy_timeout(BUSY_WAIT)?;
        if matches!(outcome, Ok((0, ..))) {
            self.shared.reclaims.fetch_add(1, Ordering::SeqCst);
        }
        outcome
    }
}

fn backoff(previous: Option<Duration>, (first, longest): (Duration, Duration)) -> Duration {
    previous.map_or(first, |delay| (delay * 2).clamp(first, longest))
}
