//! PERFORMANCE.md sections 3 and 5 for Core: pure reads never wait for the
//! writer's commit. A commit that takes the WAL past 1000 pages runs SQLite's
//! automatic checkpoint, with WAL and database fsyncs, while the writer's
//! connection lock is held (#275).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use noli_protocol::{
    AgentEvent, ContentBlock, EntryContent, HistoryEntry, NativeEntryId, NativeSessionId,
    ResumeHandle,
};
use noli_ui_api::{ApprovalMode, ThreadSettings, Workspace, WorkspaceKind};
use parking_lot::{Condvar, Mutex};
use rusqlite::hooks::Wal;

use crate::{BindingId, CommandId, Core, DecidedEvent, ObservedEvent, ThreadId};

fn bound_thread(core: &Core, id: &str) -> (ThreadId, BindingId) {
    let thread = ThreadId::new(id);
    core.apply(Some(&thread), &CommandId::generate(), vec![DecidedEvent::ThreadCreated {
        project_id: None,
        workspace: Workspace { kind: WorkspaceKind::Temporary, path: format!("/tmp/{id}"), branch: None, base: None },
        title: id.into(),
        settings: ThreadSettings {
            approval: ApprovalMode::AgentDefault, model: None, thinking: None, profile: None,
            auto_compaction: None, extended_context: None, prewalk: None,
        },
    }], Vec::new()).unwrap();
    let binding = BindingId::new(format!("b-{id}"));
    core.decide(&thread, &[DecidedEvent::BindingActivated {
        binding_id: binding.clone(), session: NativeSessionId::new("s"),
        handle: ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
    }]).unwrap();
    (thread, binding)
}

/// One assistant history entry of `bytes` text, as a native turn records it.
fn entry(binding: &BindingId, n: usize, bytes: usize) -> ObservedEvent {
    ObservedEvent {
        binding_id: binding.clone(),
        generation: None,
        event: AgentEvent::HistoryAppended { entry: HistoryEntry {
            id: NativeEntryId::new(format!("entry-{n}")),
            parent: n.checked_sub(1).map(|p| NativeEntryId::new(format!("entry-{p}"))),
            timestamp_ms: None,
            content: EntryContent::AssistantMessage {
                blocks: vec![ContentBlock::Text { text: "x".repeat(bytes) }],
                model: None, response_id: None, stop: None, error: None, usage: None,
            },
        } },
    }
}

/// The pure reads a UI makes while a thread runs: its summary, the inbox,
/// the server settings and the journal head.
fn ui_reads(core: &Core, thread: &ThreadId) {
    core.thread(thread).unwrap();
    core.list_threads().unwrap();
    core.settings().unwrap();
    core.head().unwrap();
}

#[derive(Default)]
struct Gate {
    armed: bool,
    entered: bool,
    released: bool,
}

static GATE: Mutex<Gate> = Mutex::new(Gate { armed: false, entered: false, released: false });
static GATE_CHANGED: Condvar = Condvar::new();

/// A WAL hook for the writer: SQLite runs it inside the commit, after the
/// WAL append and before the commit returns, where the automatic checkpoint
/// and its syncs used to run. Armed, it holds the commit there until released.
fn gated_commit(_: &Wal, _pages: std::ffi::c_int) -> rusqlite::Result<()> {
    let mut gate = GATE.lock();
    if gate.armed {
        gate.armed = false;
        gate.entered = true;
        GATE_CHANGED.notify_all();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !gate.released && !GATE_CHANGED.wait_until(&mut gate, deadline).timed_out() {}
    }
    Ok(())
}

#[test]
fn reads_complete_while_a_writer_commit_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(Core::open(&dir.path().join("core.db")).unwrap());
    let (thread, binding) = bound_thread(&core, "gated");
    core.conn().wal_hook(Some(gated_commit));
    *GATE.lock() = Gate { armed: true, ..Gate::default() };
    let writer = std::thread::spawn({
        let (core, thread) = (Arc::clone(&core), thread.clone());
        move || core.record_observed(&thread, &[entry(&binding, 0, 1024)])
    });
    {
        let mut gate = GATE.lock();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !gate.entered && !GATE_CHANGED.wait_until(&mut gate, deadline).timed_out() {}
        assert!(gate.entered, "the commit reached its WAL hook");
    }
    let (done, read) = std::sync::mpsc::channel();
    let reader = std::thread::spawn({
        let (core, thread) = (Arc::clone(&core), thread.clone());
        move || {
            let started = Instant::now();
            ui_reads(&core, &thread);
            let _ = done.send(started.elapsed());
        }
    });
    let waited = read.recv_timeout(Duration::from_secs(2));
    let acknowledged = writer.is_finished();
    GATE.lock().released = true;
    GATE_CHANGED.notify_all();
    writer.join().unwrap().unwrap();
    reader.join().unwrap();
    assert!(!acknowledged, "the commit acknowledged while it was held");
    let waited = waited.expect("a Core read waited for the writer's held commit");
    eprintln!("UI reads completed in {waited:?} while the writer's commit was held");
    // After the commit, reads see it.
    let (_, items, _, _) = core.snapshot(&thread).unwrap();
    assert_eq!(items.len(), 1);
}

/// Every pooled read holds its lease for its whole transaction: while one is
/// open the checkpointer cannot close the pool, and once it ends it can.
#[test]
fn a_read_holds_the_gate_for_its_whole_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(&dir.path().join("core.db")).unwrap();
    let reads = core.reads_for_test().expect("a file-backed Core pools its reads");
    let read = core.read().unwrap();
    crate::journal::head(&read).unwrap();
    let closing = std::thread::scope(|scope| scope.spawn(|| reads.close_for_test(Duration::from_millis(100)).is_some()).join().unwrap());
    assert!(!closing, "the pool closed while a read was open");
    drop(read);
    assert!(reads.close_for_test(Duration::from_millis(100)).is_some(), "the pool closed once the read ended");
}

/// While the checkpointer holds the pool closed to reclaim the WAL, an
/// ordinary read waits and a preempting one (Stop, acceptance) does not.
#[test]
fn a_preempting_read_passes_a_closed_pool() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(&dir.path().join("core.db")).unwrap();
    let reads = core.reads_for_test().unwrap();
    let closed = reads.close_for_test(Duration::from_secs(1)).expect("no read is open");
    std::thread::scope(|scope| {
        let ordinary = scope.spawn(|| { crate::journal::head(&core.read().unwrap()).unwrap(); });
        let started = Instant::now();
        core.preempting(|| crate::journal::head(&core.read().unwrap()).unwrap());
        let preempted = started.elapsed();
        std::thread::sleep(Duration::from_millis(200));
        assert!(!ordinary.is_finished(), "an ordinary read waits while the pool is closed");
        drop(closed);
        ordinary.join().unwrap();
        assert!(preempted < Duration::from_millis(200), "the preempting read waited {preempted:?}");
    });
}

/// Durability is the writer's `synchronous=NORMAL` in WAL mode; checkpoints
/// moved off the writer (no automatic checkpoint there). Readers cannot write.
#[test]
fn readers_cannot_write_and_the_writer_keeps_its_durability() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(&dir.path().join("core.db")).unwrap();
    {
        let conn = core.conn();
        let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        let synchronous: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
        let checkpoint: i64 = conn.query_row("PRAGMA wal_autocheckpoint", [], |r| r.get(0)).unwrap();
        assert_eq!((mode.as_str(), synchronous, checkpoint), ("wal", 1, 0));
    }
    let read = core.read().unwrap();
    let query_only: bool = read.query_row("PRAGMA query_only", [], |r| r.get(0)).unwrap();
    assert!(query_only, "readers are query_only");
    assert!(read.execute_batch("CREATE TABLE scratch(x)").is_err(), "a reader refuses writes");
}

/// A checkpoint runs on its own connection and thread: with it held, the
/// writer still commits and reads still complete. Before #275 the checkpoint
/// ran inside the commit that crossed 1000 WAL pages, under the writer's lock.
#[test]
fn commits_and_reads_continue_while_a_checkpoint_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(Core::open(&dir.path().join("core.db")).unwrap());
    let (thread, binding) = bound_thread(&core, "checkpointed");
    let checkpoints = core.checkpoints().expect("a file-backed Core checkpoints");
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    checkpoints.hold_next_for_test(Box::new(move || {
        let _ = entered_tx.send(());
        let _ = released.recv_timeout(Duration::from_secs(30));
    }));
    // About 50 WAL pages per 200 KiB entry: past 1000 pages within 40.
    let mut written = 0;
    while entered.try_recv().is_err() {
        assert!(written < 40, "the writer never requested a checkpoint");
        core.record_observed(&thread, &[entry(&binding, written, 200 << 10)]).unwrap();
        written += 1;
        if checkpoints.pending() || checkpoints.runs() > 0 {
            entered.recv_timeout(Duration::from_secs(10)).expect("the checkpointer took the request");
            break;
        }
    }
    assert_eq!(checkpoints.runs(), 0, "the checkpoint is held");
    let (done, finished) = std::sync::mpsc::channel();
    let worker = std::thread::spawn({
        let (core, thread, binding) = (Arc::clone(&core), thread.clone(), binding.clone());
        move || {
            for n in written..written + 3 {
                core.record_observed(&thread, &[entry(&binding, n, 200 << 10)]).unwrap();
            }
            ui_reads(&core, &thread);
            let _ = done.send(());
        }
    });
    let progressed = finished.recv_timeout(Duration::from_secs(10));
    release.send(()).unwrap();
    worker.join().unwrap();
    progressed.expect("commits and reads waited for the held checkpoint");
    let deadline = Instant::now() + Duration::from_secs(10);
    while checkpoints.runs() == 0 {
        assert!(Instant::now() < deadline, "the released checkpoint never ran");
        std::thread::sleep(Duration::from_millis(10));
    }
    let (_, items, _, _) = core.snapshot(&thread).unwrap();
    assert_eq!(items.len(), written + 3);
}

/// Idle means idle: commits that leave the WAL under the threshold wake no
/// checkpoint.
#[test]
fn small_commits_never_wake_the_checkpointer() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(&dir.path().join("core.db")).unwrap();
    let (thread, binding) = bound_thread(&core, "idle");
    for n in 0..20 {
        core.record_observed(&thread, &[entry(&binding, n, 1024)]).unwrap();
    }
    let checkpoints = core.checkpoints().expect("a file-backed Core checkpoints");
    assert!(!checkpoints.pending());
    assert_eq!(checkpoints.runs(), 0);
}

/// One read is one snapshot: a commit made while it runs is invisible to it
/// and visible to the next read.
#[test]
fn a_read_sees_one_snapshot_while_the_writer_commits() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(&dir.path().join("core.db")).unwrap();
    let read = core.read().unwrap();
    let before = crate::journal::head(&read).unwrap();
    bound_thread(&core, "during");
    assert_eq!(crate::journal::head(&read).unwrap(), before);
    drop(read);
    assert!(core.head().unwrap() > before);
}

/// An in-memory database has one connection, so its reads use the writer's.
/// Debug builds still refuse a read that changes rows.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "a Core read changed rows")]
fn in_memory_reads_use_the_writer_and_change_no_rows() {
    let core = Core::open_in_memory().unwrap();
    core.conn().execute_batch("CREATE TEMP TABLE scratch(x)").unwrap();
    let read = core.read().unwrap();
    read.execute("INSERT INTO scratch VALUES(1)", []).unwrap();
}

/// Measurement for #275, not a gate: commit latency and how long Core reads
/// wait while a writer records 200 KiB history entries. Every 1000 WAL pages
/// (about 4 MiB) a checkpoint syncs the WAL and the database; before #275 it
/// ran inside the writer's commit. Run it on the disk being measured
/// (`TMPDIR`), for example under a disk-write loop:
/// `cargo test -p noli-core --lib read_pool_tests::read_wait_behind_commit_syncs -- --ignored --nocapture`.
#[test]
#[ignore = "measurement: run on a loaded disk with --nocapture"]
fn read_wait_behind_commit_syncs() {
    const ENTRIES: usize = 120;
    const ENTRY_BYTES: usize = 200 << 10;
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(Core::open(&dir.path().join("core.db")).unwrap());
    let (thread, binding) = bound_thread(&core, "measured");
    let stop = Arc::new(AtomicBool::new(false));
    let writer = std::thread::spawn({
        let (core, thread, binding, stop) = (Arc::clone(&core), thread.clone(), binding.clone(), Arc::clone(&stop));
        move || {
            let mut commits = Vec::with_capacity(ENTRIES);
            for n in 0..ENTRIES {
                let started = Instant::now();
                core.record_observed(&thread, &[entry(&binding, n, ENTRY_BYTES)]).unwrap();
                commits.push(started.elapsed());
            }
            stop.store(true, Ordering::Release);
            commits
        }
    });
    let mut reads = Vec::new();
    while !stop.load(Ordering::Acquire) {
        let started = Instant::now();
        ui_reads(&core, &thread);
        reads.push(started.elapsed());
        std::thread::sleep(Duration::from_millis(5));
    }
    let commits = writer.join().unwrap();
    let report = |label: &str, mut samples: Vec<Duration>| {
        samples.sort();
        let at = |q: f64| samples[((samples.len() - 1) as f64 * q).round() as usize];
        let slow = samples.iter().filter(|d| **d >= Duration::from_millis(50)).count();
        eprintln!(
            "{label}: n={} p50={:?} p90={:?} p99={:?} max={:?} >=50ms={slow}",
            samples.len(), at(0.5), at(0.9), at(0.99), at(1.0),
        );
    };
    report("commit", commits);
    report("UI reads", reads);
    let wal = || std::fs::metadata(dir.path().join("core.db-wal")).map_or(0, |m| m.len());
    let runs = || core.checkpoints().map_or(0, |c| c.runs());
    eprintln!("after the burst: {} checkpoints, WAL file {} bytes", runs(), wal());
    // Catch-up retries finish the copy; the next commit then reuses the WAL
    // and trims the file. A small commit every 500 ms looks for that.
    let burst = Instant::now();
    let mut n = ENTRIES;
    while wal() > 16 << 20 && burst.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(500));
        core.record_observed(&thread, &[entry(&binding, n, 1024)]).unwrap();
        n += 1;
    }
    eprintln!("WAL file {} bytes {:?} after the burst; {} checkpoints", wal(), burst.elapsed(), runs());
}
