//! The checkpointer keeps the WAL bounded while reads keep overlapping, and
//! finishes a checkpoint that was busy or failed without waiting for another
//! commit (#275 review findings). Reads lease connections from the store's
//! [`ReadPool`], as Core's and the Gateway's pooled reads do.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, mpsc};
use std::time::{Duration, Instant};

use noli_sqlite::{Checkpointer, Checkpoints, GATE_WAIT, ReadPool, bind_writer, configure_writer, preempting};
use rusqlite::{Connection, OpenFlags};

struct Store {
    writer: Connection,
    checkpointer: Checkpointer,
    readers: Arc<ReadPool>,
    wal: PathBuf,
}

fn pool(path: &Path, size: usize) -> Arc<ReadPool> {
    ReadPool::new(path.to_owned(), size, Box::new(|path| {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "query_only", true)?;
        Ok(conn)
    }))
}

/// A store's writer: WAL, `synchronous=NORMAL`, checkpoints off the writer,
/// bound on this thread, and a pool of `size` read connections, which the
/// checkpointer closes to reclaim the WAL when `gated`.
fn store(dir: &Path, size: usize, gated: bool) -> Store {
    let path = dir.join("store.db");
    let mut writer = Connection::open(&path).unwrap();
    writer.busy_timeout(Duration::from_secs(5)).unwrap();
    writer.pragma_update_and_check(None, "journal_mode", "wal", |_| Ok(())).unwrap();
    writer.pragma_update(None, "synchronous", "normal").unwrap();
    writer.execute_batch("CREATE TABLE ballast(payload BLOB)").unwrap();
    configure_writer(&mut writer).unwrap();
    let readers = pool(&path, size);
    let checkpointer = Checkpointer::start(&path, "test-checkpoint", gated.then(|| Arc::clone(&readers))).unwrap();
    bind_writer(Some(Arc::clone(checkpointer.checkpoints())));
    Store { writer, checkpointer, readers, wal: dir.join("store.db-wal") }
}

fn commit(writer: &Connection, bytes: i64) {
    writer.execute("INSERT INTO ballast(payload) VALUES (randomblob(?1))", [bytes]).unwrap();
}

fn wal_size(wal: &Path) -> i64 {
    std::fs::metadata(wal).map_or(0, |m| i64::try_from(m.len()).unwrap())
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// One pooled read holding its transaction for `hold`.
fn read(readers: &ReadPool, hold: Duration) {
    let lease = readers.acquire().unwrap();
    lease.execute_batch("BEGIN").unwrap();
    lease.query_row("SELECT count(*) FROM ballast", [], |r| r.get::<_, i64>(0)).unwrap();
    std::thread::sleep(hold);
    lease.execute_batch("COMMIT").unwrap();
}

/// Readers that each hold a read transaction for `hold`, the `n`th starting
/// after `n * stagger`, so they overlap continuously. Each returns how long
/// each of its reads waited for admission.
fn readers(store: &Store, stop: &Arc<AtomicBool>, hold: Duration, stagger: Duration) -> Vec<std::thread::JoinHandle<Vec<Duration>>> {
    let count = u32::try_from(hold.as_millis() / stagger.as_millis().max(1)).unwrap().max(1) + 1;
    (0..count)
        .map(|n| {
            let (stop, readers) = (Arc::clone(stop), Arc::clone(&store.readers));
            std::thread::spawn(move || {
                std::thread::sleep(stagger * n);
                let mut admissions = Vec::new();
                while !stop.load(Ordering::Acquire) {
                    let asked = Instant::now();
                    let lease = readers.acquire().unwrap();
                    admissions.push(asked.elapsed());
                    lease.execute_batch("BEGIN").unwrap();
                    lease.query_row("SELECT count(*) FROM ballast", [], |r| r.get::<_, i64>(0)).unwrap();
                    std::thread::sleep(hold);
                    lease.execute_batch("COMMIT").unwrap();
                }
                admissions
            })
        })
        .collect()
}

/// Commits `count` 200 KiB rows. Whenever the WAL file is past
/// `high_water`, it waits for the checkpointer to reset it before the next
/// large commit, so the test depends on reclamation succeeding while the
/// readers overlap, not on the disk keeping up with the writer. Meanwhile it
/// keeps committing 4 KiB every 5 ms: writes that never pause leave the WAL
/// never fully copied, so new reads keep taking places in it, as in
/// production. Returns the largest WAL seen and how many resets it waited
/// for.
fn write_through_reclaims(store: &Store, count: usize, high_water: i64) -> (i64, usize) {
    let checkpoints: &Checkpoints = store.checkpointer.checkpoints();
    let (mut largest, mut waited) = (0, 0);
    for _ in 0..count {
        // Taken before the commit and the size it observes, so a reset
        // completed in between is not mistaken for the baseline.
        let reclaims = checkpoints.reclaims();
        commit(&store.writer, 200 << 10);
        let size = wal_size(&store.wal);
        largest = largest.max(size);
        if size > high_water {
            let deadline = Instant::now() + Duration::from_secs(30);
            while checkpoints.reclaims() == reclaims {
                assert!(
                    Instant::now() < deadline,
                    "the WAL ({} bytes) was never reset while the readers overlapped: {checkpoints:?}",
                    wal_size(&store.wal),
                );
                commit(&store.writer, 4 << 10);
                largest = largest.max(wal_size(&store.wal));
                std::thread::sleep(Duration::from_millis(5));
            }
            waited += 1;
        }
    }
    (largest, waited)
}

fn percentile(samples: &mut [Duration], q: f64) -> Duration {
    samples.sort();
    samples[((samples.len() - 1) as f64 * q).round() as usize]
}

/// Overlapping reads of `hold` keep the WAL pinned however often a plain
/// checkpoint runs: one of them is always in it. Each time the WAL passes
/// its high-water mark the checkpointer closes the pool, new reads wait
/// while the leased ones finish, and the WAL is reset; reads wait for
/// admission only while the pool is closed: for the drain (at most
/// `GATE_WAIT`) and the copy of what was committed meanwhile, with its two
/// syncs, which disk load stretches. Reads that must not wait for that
/// (Stop, acceptance) preempt; see `a_preempting_read_never_waits_for_reclamation`.
fn the_wal_is_reset_while_reads_overlap(hold: Duration, stagger: Duration) {
    const HIGH_WATER: i64 = 20 << 20;
    let dir = tempfile::tempdir().unwrap();
    // Larger than the overlapping readers, so the pool's size is not what spaces them.
    let store = store(dir.path(), 16, true);
    store.checkpointer.checkpoints().set_high_water_for_test(HIGH_WATER);
    let stop = Arc::new(AtomicBool::new(false));
    let readers = readers(&store, &stop, hold, stagger);
    // 60 MB of commits, three times the high-water mark.
    let (largest, resets) = write_through_reclaims(&store, 300, HIGH_WATER);
    stop.store(true, Ordering::Release);
    let mut admissions: Vec<Duration> = readers.into_iter().flat_map(|reader| reader.join().unwrap()).collect();
    let checkpoints = store.checkpointer.checkpoints();
    let (p50, p99, max) = (percentile(&mut admissions, 0.5), percentile(&mut admissions, 0.99), percentile(&mut admissions, 1.0));
    eprintln!(
        "{hold:?} reads every {stagger:?}: largest WAL {largest} bytes, {resets} resets waited for; {checkpoints:?}; {} reads, admission p50 {p50:?} p99 {p99:?} max {max:?}",
        admissions.len(),
    );
    assert!(resets >= 2, "the writer crossed the high-water mark at least twice: {resets}");
    assert!(largest < 2 * HIGH_WATER, "the WAL grew to {largest} bytes, past twice its high-water mark");
    // Reads wait only while an escalation holds the pool closed (for the
    // drain and the `TRUNCATE`'s copy and syncs, which disk load stretches).
    let closure = checkpoints.longest_closure();
    assert!(max <= closure + Duration::from_millis(250), "a read waited {max:?} for admission; the pool was closed for at most {closure:?}");
    assert!(max < Duration::from_secs(10), "a read waited {max:?} for admission");
    assert!(p50 < Duration::from_millis(50), "most reads waited for admission: p50 {p50:?}");
}

/// Continuously overlapping 3 ms reads.
#[test]
fn the_wal_is_reset_while_short_reads_keep_overlapping() {
    the_wal_is_reset_while_reads_overlap(Duration::from_millis(3), Duration::from_millis(1));
}

/// 200 ms reads, one starting every 50 ms: a `RESTART` waiting 100 ms for
/// readers never found the WAL free (#275 review, 53 MB).
#[test]
fn the_wal_is_reset_while_long_reads_keep_overlapping() {
    the_wal_is_reset_while_reads_overlap(Duration::from_millis(200), Duration::from_millis(50));
}

/// A closing pool makes new reads wait, but a thread that already holds a
/// lease reads again at once, so a nested read cannot deadlock against an
/// escalation waiting for that same thread's outer read.
#[test]
fn a_nested_read_is_admitted_while_the_pool_is_closing() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path(), 4, false);
    let readers = &store.readers;
    let outer = readers.acquire().unwrap();
    std::thread::scope(|scope| {
        // The checkpointer's close: new reads wait while it waits 500 ms for the outer one.
        let closing = scope.spawn(|| readers.close_for_test(Duration::from_millis(500)).is_some());
        std::thread::sleep(Duration::from_millis(50));
        let other = scope.spawn(|| {
            let started = Instant::now();
            let _lease = readers.acquire().unwrap();
            started.elapsed()
        });
        let started = Instant::now();
        let inner = readers.acquire().unwrap();
        let nested = started.elapsed();
        drop(inner);
        assert!(nested < Duration::from_millis(100), "the nested read waited {nested:?}");
        assert!(!closing.join().unwrap(), "the close gave up: the outer read was still leased");
        let waited = other.join().unwrap();
        assert!(waited >= Duration::from_millis(300), "another thread's new read waited for the closing pool: {waited:?}");
    });
    drop(outer);
    assert!(readers.close_for_test(Duration::from_millis(100)).is_some(), "every lease returned");
}

/// Leases may drop in any order: a thread's later lease keeps its read
/// admitted after its first one drops, so the pool cannot close under it.
#[test]
fn a_read_stays_admitted_when_an_earlier_lease_drops_first() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path(), 4, false);
    let readers = &store.readers;
    let first = readers.acquire().unwrap();
    let second = readers.acquire().unwrap();
    drop(first);
    let closed = std::thread::scope(|scope| scope.spawn(|| readers.close_for_test(Duration::from_millis(200)).is_some()).join().unwrap());
    assert!(!closed, "the pool closed while the second lease was still held");
    drop(second);
    assert!(readers.close_for_test(Duration::from_millis(100)).is_some(), "every lease returned");
}

/// Reads waiting for a connection, beyond the pool's size, are not active
/// transactions: the pool closes as soon as the leased reads return, and the
/// waiting ones are admitted only once it reopens. Connection slots and
/// admission share one lock, so neither waits for the other.
#[test]
fn reads_waiting_for_a_connection_never_hold_the_pool_open() {
    const SIZE: usize = 2;
    const WAITING: usize = 4;
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path(), SIZE, false);
    let readers = &store.readers;
    let held = Barrier::new(SIZE + 1);
    let release = Barrier::new(SIZE + 1);
    let finished = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..SIZE {
            scope.spawn(|| {
                let lease = readers.acquire().unwrap();
                lease.execute_batch("BEGIN; SELECT count(*) FROM ballast;").unwrap();
                held.wait();
                release.wait();
                lease.execute_batch("COMMIT").unwrap();
            });
        }
        held.wait();
        for _ in 0..WAITING {
            scope.spawn(|| {
                read(readers, Duration::from_millis(1));
                finished.fetch_add(1, Ordering::SeqCst);
            });
        }
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(readers.leased_for_test(), SIZE, "the other reads wait for a connection");
        let (closed_tx, closed) = mpsc::channel();
        let closer = scope.spawn(move || {
            let started = Instant::now();
            let closed = readers.close_for_test(Duration::from_secs(5)).expect("the pool closed");
            closed_tx.send(started.elapsed()).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            let admitted = readers.leased_for_test();
            drop(closed);
            admitted
        });
        std::thread::sleep(Duration::from_millis(100));
        release.wait();
        let waited = closed.recv_timeout(Duration::from_secs(5)).expect("the close waited for reads that only wanted a connection");
        assert!(waited < Duration::from_secs(1), "closing took {waited:?}");
        assert_eq!(closer.join().unwrap(), 0, "no waiting read was admitted while the pool was closed");
    });
    assert_eq!(finished.load(Ordering::SeqCst), WAITING, "every waiting read finished once the pool reopened");
}

/// A preempting read (Stop, acceptance) passes a closed pool at once, even
/// when every connection is leased: it may open one beyond the pool's size.
#[test]
fn a_preempting_read_never_waits_for_reclamation() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path(), 1, false);
    let readers = &store.readers;
    std::thread::scope(|scope| {
        let (leased_tx, leased) = mpsc::channel();
        let release = Arc::new(AtomicBool::new(false));
        let holder = scope.spawn({
            let release = Arc::clone(&release);
            move || {
                let lease = readers.acquire().unwrap();
                leased_tx.send(()).unwrap();
                while !release.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                drop(lease);
            }
        });
        leased.recv().unwrap();
        // Closing: the leased read keeps it waiting, and new reads wait too.
        let closing = scope.spawn(|| readers.close_for_test(Duration::from_secs(2)).map(|closed| {
            std::thread::sleep(Duration::from_millis(300));
            drop(closed);
        }));
        std::thread::sleep(Duration::from_millis(50));
        let ordinary = scope.spawn(|| {
            let started = Instant::now();
            read(readers, Duration::ZERO);
            started.elapsed()
        });
        let started = Instant::now();
        preempting(|| read(readers, Duration::ZERO));
        let preempted = started.elapsed();
        release.store(true, Ordering::Release);
        holder.join().unwrap();
        assert!(closing.join().unwrap().is_some(), "the pool closed once the leased read returned");
        assert!(preempted < Duration::from_millis(100), "the preempting read waited {preempted:?}");
        let waited = ordinary.join().unwrap();
        assert!(waited >= Duration::from_millis(250), "an ordinary read waited for the closed pool: {waited:?}");
    });
}

/// The preemption reserve survives reuse: once a preempting read has opened
/// the extra connection and returned it, ordinary reads still lease at most
/// the pool's size, so the next preempting read finds it free (#275 review).
#[test]
fn ordinary_reads_never_consume_the_preemption_reserve() {
    const SIZE: usize = 2;
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path(), SIZE, false);
    let readers = &store.readers;
    let hold = |count: usize, release: &Arc<AtomicBool>| -> Vec<std::thread::JoinHandle<()>> {
        (0..count)
            .map(|_| {
                let (readers, release) = (Arc::clone(readers), Arc::clone(release));
                std::thread::spawn(move || {
                    let lease = readers.acquire().unwrap();
                    lease.execute_batch("BEGIN; SELECT count(*) FROM ballast;").unwrap();
                    while !release.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    lease.execute_batch("COMMIT").unwrap();
                })
            })
            .collect()
    };
    // Exercise the reserve: ordinary reads hold every ordinary connection.
    let release = Arc::new(AtomicBool::new(false));
    let first = hold(SIZE, &release);
    wait_for("the ordinary reads hold the pool", || readers.leased_for_test() == SIZE);
    preempting(|| read(readers, Duration::ZERO));
    assert_eq!(readers.open_for_test(), SIZE + 1, "the preempting read opened the reserve");
    release.store(true, Ordering::Release);
    first.into_iter().for_each(|reader| reader.join().unwrap());
    // Saturate ordinary reads with every connection idle, the reserve too.
    let release = Arc::new(AtomicBool::new(false));
    let second = hold(SIZE + 2, &release);
    wait_for("the ordinary reads hold the pool again", || readers.leased_for_test() == SIZE);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(readers.leased_for_test(), SIZE, "ordinary reads never lease the reserve");
    let started = Instant::now();
    preempting(|| read(readers, Duration::ZERO));
    let preempted = started.elapsed();
    release.store(true, Ordering::Release);
    second.into_iter().for_each(|reader| reader.join().unwrap());
    assert!(preempted < Duration::from_millis(100), "the second preempting read waited {preempted:?}");
    assert_eq!(readers.open_for_test(), SIZE + 1, "the pool never grew past its bound");
}

/// A leased read that outlasts [`GATE_WAIT`] makes the escalation give up
/// and reopen the pool. It retries after its backoff (`GATE_WAIT`, then
/// doubling), however many commits ask meanwhile, so a read breaking the
/// short-read rule can't keep new reads shut out; once that read ends, the
/// next escalation reclaims the WAL.
#[test]
fn an_escalation_that_reads_outlast_backs_off_however_many_commits_ask() {
    const HIGH_WATER: i64 = 1 << 20;
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path(), 4, true);
    let checkpoints = store.checkpointer.checkpoints();
    checkpoints.set_high_water_for_test(HIGH_WATER);
    let (entered, admitted) = mpsc::channel();
    let release = Arc::new(AtomicBool::new(false));
    let long_read = std::thread::spawn({
        let (readers, release) = (Arc::clone(&store.readers), Arc::clone(&release));
        move || {
            let lease = readers.acquire().unwrap();
            lease.execute_batch("BEGIN").unwrap();
            lease.query_row("SELECT count(*) FROM ballast", [], |r| r.get::<_, i64>(0)).unwrap();
            entered.send(()).unwrap();
            while !release.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
            }
            lease.execute_batch("COMMIT").unwrap();
        }
    });
    admitted.recv().unwrap();
    // Every commit past the first 1000 WAL pages asks for a checkpoint.
    let started = Instant::now();
    let mut timeouts = Vec::new();
    while timeouts.len() < 2 {
        assert!(started.elapsed() < Duration::from_secs(30), "two escalations never gave up: {checkpoints:?}");
        commit(&store.writer, 64 << 10);
        let seen = checkpoints.gate_timeouts();
        while timeouts.len() < seen {
            timeouts.push(Instant::now());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let apart = timeouts[1] - timeouts[0];
    release.store(true, Ordering::Release);
    long_read.join().unwrap();
    wait_for("the next escalation reclaimed the WAL once the long read ended", || {
        checkpoints.reclaims() > 0 && wal_size(&store.wal) <= HIGH_WATER
    });
    // Retrying at once on a commit request gives up again GATE_WAIT later.
    assert!(apart > GATE_WAIT * 3 / 2, "the second escalation began {apart:?} after the first gave up, not after its backoff");
}

/// A writer transaction that reads before it writes, as Gateway and Core
/// jobs do.
fn read_then_write(writer: &mut Connection) -> rusqlite::Result<()> {
    let tx = writer.transaction()?;
    tx.query_row("SELECT count(*) FROM ballast", [], |r| r.get::<_, i64>(0))?;
    tx.execute("INSERT INTO ballast(payload) VALUES (randomblob(1024))", [])?;
    tx.commit()
}

/// While another connection holds the WAL write lock, as an escalated
/// `TRUNCATE` does, a writer transaction begun deferred fails its first
/// write at once with `database is locked`: SQLite never runs the busy
/// handler inside a read transaction. Begun `IMMEDIATE`
/// ([`configure_writer`]), it waits with the writer's busy timeout and
/// commits (#285 integration failure).
#[test]
fn a_writer_transaction_waits_for_the_checkpointer_write_lock() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = store(dir.path(), 4, false);
    commit(&store.writer, 1024);
    let (held_tx, held) = mpsc::channel();
    let path = dir.path().join("store.db");
    let holder = std::thread::spawn(move || {
        let checkpoint = Connection::open(&path).unwrap();
        checkpoint.execute_batch("BEGIN IMMEDIATE").unwrap();
        held_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        checkpoint.execute_batch("COMMIT").unwrap();
    });
    held.recv().unwrap();
    let started = Instant::now();
    let result = read_then_write(&mut store.writer);
    let waited = started.elapsed();
    holder.join().unwrap();
    result.expect("the writer waited for the write lock instead of failing");
    assert!(waited >= Duration::from_millis(200), "the writer waited {waited:?} for the held lock");
}

/// The real escalation: while overlapping reads keep the WAL past its mark,
/// the checkpointer's `TRUNCATE`s take the WAL write lock between the
/// writer's transactions, and every read-then-write transaction of the
/// writer still commits. Each transaction pauses between its read and its
/// write, as a job computing its update does, so a deferred one is caught
/// mid-way by a `TRUNCATE`.
#[test]
fn writer_transactions_never_fail_while_the_wal_is_reclaimed() {
    const HIGH_WATER: i64 = 1 << 20;
    let dir = tempfile::tempdir().unwrap();
    let mut store = store(dir.path(), 4, true);
    store.checkpointer.checkpoints().set_high_water_for_test(HIGH_WATER);
    let stop = Arc::new(AtomicBool::new(false));
    let readers = readers(&store, &stop, Duration::from_millis(3), Duration::from_millis(1));
    let mut failures = Vec::new();
    for _ in 0..300 {
        let tx = store.writer.transaction().unwrap();
        let result = tx.query_row("SELECT count(*) FROM ballast", [], |r| r.get::<_, i64>(0))
            .and_then(|_| {
                std::thread::sleep(Duration::from_millis(2));
                tx.execute("INSERT INTO ballast(payload) VALUES (randomblob(?1))", [64 << 10])
            })
            .and_then(|_| tx.commit());
        if let Err(error) = result {
            failures.push(error.to_string());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    stop.store(true, Ordering::Release);
    readers.into_iter().for_each(|reader| { reader.join().unwrap(); });
    let checkpoints = store.checkpointer.checkpoints();
    assert!(failures.is_empty(), "{} writer transactions failed: {:?}; {checkpoints:?}", failures.len(), &failures[..failures.len().min(3)]);
    assert!(checkpoints.reclaims() > 0, "the WAL was reclaimed while the writer wrote: {checkpoints:?}");
}

/// A busy checkpoint (SQLite's `(1, -1, -1)`) or an error keeps the work
/// pending: the thread retries with backoff and completes it, with no
/// further commit to request it.
#[test]
fn a_busy_or_failed_checkpoint_completes_without_another_commit() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path(), 4, true);
    let checkpoints = store.checkpointer.checkpoints();
    let busy = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY), None);
    checkpoints.inject_for_test(vec![Ok((1, -1, -1)), Err(busy), Ok((1, -1, -1))]);
    // About 50 WAL pages per 200 KiB commit: past 1000 pages within 40.
    let mut commits = 0;
    while checkpoints.runs() == 0 && !checkpoints.pending() {
        assert!(commits < 40, "the writer never requested a checkpoint");
        commit(&store.writer, 200 << 10);
        commits += 1;
    }
    let requested_by = commits;
    wait_for("the busy and failed checkpoints were retried until one completed", || checkpoints.completed() > 0);
    assert_eq!(commits, requested_by, "no further commit requested it");
    assert!(checkpoints.runs() >= 4, "three injected results, then a real checkpoint: {}", checkpoints.runs());
}

/// Idle means idle: commits that leave the WAL under the threshold wake no
/// checkpoint.
#[test]
fn small_commits_never_wake_the_checkpointer() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path(), 4, true);
    for _ in 0..20 {
        commit(&store.writer, 1024);
    }
    std::thread::sleep(Duration::from_millis(50));
    assert!(!store.checkpointer.checkpoints().pending());
    assert_eq!(store.checkpointer.checkpoints().runs(), 0);
}
