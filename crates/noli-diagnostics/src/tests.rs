#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn event(log: &DiagnosticsLog, timestamp: i64, thread: &str) -> DiagnosticsEvent {
    let mut event = log.event(DiagnosticsSubsystem::Native, DiagnosticsLayer::Runtime, DiagnosticsOperation::AgentDispatch, DiagnosticsOutcome::Failed);
    event.timestamp_ms = timestamp;
    event.thread_id = Some(thread.into());
    event
}

#[test]
fn bounded_rotation_persists_private_versioned_events() {
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    for n in 0..8000 {
        let mut e = event(&log, now_ms(), "private-thread-secret");
        e.correlation_id = Some(format!("private-correlation-{n}"));
        log.record(e).unwrap();
    }
    log.flush().unwrap();
    let bytes: u64 = (0..SEGMENTS).map(|n| fs::metadata(log.shared.dir.join(format!("events-{n}.jsonl"))).map_or(0, |m|m.len())).sum();
    assert!(bytes <= SEGMENT_BYTES * SEGMENTS as u64);
    assert!(log.shared.state.lock().events.len() <= MAX_EVENTS);
    assert!(log.shared.state.lock().retained_bytes <= SEGMENT_BYTES as usize * SEGMENTS);
    let report = log.report(&DiagnosticsFilter {limit:Some(1000),..Default::default()}).unwrap();
    assert_eq!(report.events.len(),1000);
    assert!(report.truncated);
    let serialized = serde_json::to_string(&report).unwrap();
    assert!(!serialized.contains("private-thread-secret"));
    assert!(!serialized.contains("private-correlation"));
    let token = log.token("private-thread-secret");
    drop(log);
    let reopened = DiagnosticsLog::open(dir.path()).unwrap();
    assert_eq!(reopened.token("private-thread-secret"),token);
    assert!(!reopened.report(&DiagnosticsFilter::default()).unwrap().events.is_empty());
    let first = fs::read_to_string(reopened.shared.dir.join("events-0.jsonl")).unwrap();
    let value: serde_json::Value = serde_json::from_str(first.lines().next().unwrap()).unwrap();
    assert_eq!(value["version"], 1);
    assert!(value["event"].is_object());
    assert!(noli_platform::fs::is_private(&reopened.shared.dir).unwrap());
    assert!(noli_platform::fs::is_private(reopened.shared.dir.join("events-0.jsonl")).unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&reopened.shared.dir).unwrap().permissions().mode() & 0o777,0o700);
        assert_eq!(fs::metadata(reopened.shared.dir.join("events-0.jsonl")).unwrap().permissions().mode() & 0o777,0o600);
    }
}

#[test]
fn filters_are_inclusive_bounded_stable_and_accept_redacted_thread_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    let at = now_ms()-1000;
    for n in 0..5 { log.record(event(&log,at+n,"thread-a")).unwrap(); }
    log.record(event(&log,at+2,"thread-b")).unwrap();
    let mut filter = DiagnosticsFilter {since_ms:Some(at+1),until_ms:Some(at+3),thread_id:Some("thread-a".into()),subsystem:Some(DiagnosticsSubsystem::Native),limit:Some(10)};
    let report = log.report(&filter).unwrap();
    assert_eq!(report.events.iter().map(|e|e.timestamp_ms).collect::<Vec<_>>(),vec![at+3,at+2,at+1]);
    assert_eq!(report,log.report(&filter).unwrap());
    filter.thread_id=Some(log.token("thread-a"));
    assert_eq!(report,log.report(&filter).unwrap());
    filter.limit=Some(2);
    let shortened=log.report(&filter).unwrap();
    assert_eq!(shortened.events.len(),2);
    assert!(shortened.truncated);
    for invalid in [DiagnosticsFilter {limit:Some(0),..Default::default()}, DiagnosticsFilter {limit:Some(1001),..Default::default()},DiagnosticsFilter {since_ms:Some(-1),..Default::default()},DiagnosticsFilter {since_ms:Some(2),until_ms:Some(1),..Default::default()}] {
        assert_eq!(log.report(&invalid).unwrap_err().class,ErrorClass::Input);
    }
}

#[test]
fn capture_auto_expires_is_bounded_and_never_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    assert!(!log.verbose());
    assert_eq!(log.report(&DiagnosticsFilter::default()).unwrap().capture_until_ms,None);
    assert!(log.capture(31).is_err());
    log.capture(30).unwrap();
    let until = log.shared.state.lock().capture_until_ms.unwrap();
    assert!(log.verbose_at(until-1));
    assert!(!log.verbose_at(until));
    assert_eq!(log.shared.state.lock().capture_until_ms,None);
    log.capture(5).unwrap();
    log.capture(0).unwrap();
    assert!(!log.verbose());
    log.capture(5).unwrap();
    drop(log);
    assert!(!DiagnosticsLog::open(dir.path()).unwrap().verbose());
}

#[test]
fn expiry_removes_disk_bytes_not_only_report_rows() {
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    log.record(event(&log,now_ms(),"expired-thread")).unwrap();
    log.flush().unwrap();
    {
        let mut state=log.shared.state.lock();
        state.events.front_mut().unwrap().timestamp_ms=now_ms()-MAX_AGE_MS-1;
        state.disk_expiry_ms=Some(now_ms()-1);
    }
    log.maintain().unwrap(); // No read or new record triggers this cleanup.
    assert!(log.shared.state.lock().events.is_empty());
    assert_eq!(fs::metadata(log.shared.dir.join("events-0.jsonl")).unwrap().len(),0);
    log.record(event(&log,now_ms()-MAX_AGE_MS-1,"already-old")).unwrap();
    log.flush().unwrap();
    assert_eq!(fs::metadata(log.shared.dir.join("events-0.jsonl")).unwrap().len(),0);
}

#[test]
fn command_metadata_never_copies_error_text_or_correlation_ids() {
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    let command=UiCommand::WorkspaceDiff {thread_id:"private-thread".into(),path:"private-path".into()};
    let error=UiError {class:ErrorClass::Transport,code:"private-code".into(),message:"private-error".into(),correlation_id:"private-correlation".into(),retry:Retry::After {ms:42}};
    log.record_command(DiagnosticsLayer::Client,&command,9,Some(&error)).unwrap();
    let report=log.report(&DiagnosticsFilter::default()).unwrap();
    let e=&report.events[0];
    assert_eq!(e.command_name,Some(DiagnosticsCommandName::WorkspaceDiff));
    assert_eq!(e.error_class,Some(ErrorClass::Transport));
    assert!(!e.retry); // A retry recommendation is not evidence of a retry.
    assert_eq!(e.duration_ms,Some(9));
    assert!(!serde_json::to_string(&report).unwrap().contains("private"));
    assert_eq!(DiagnosticsCommandName::from_name("private-operation"),None);
}

#[test]
fn forged_times_and_durations_cannot_escape_safe_report_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    for timestamp in [-1, i64::MAX, now_ms()+60_000] {
        assert_eq!(log.record(event(&log,timestamp,"private-time")).unwrap_err().class,ErrorClass::Input);
    }
    let mut valid=event(&log,now_ms(),"private-valid");
    valid.duration_ms=Some(u64::MAX);
    let additional=vec![event(&log,i64::MIN,"private-negative"),event(&log,i64::MAX,"private-future"),valid];
    let report=log.report_with(&DiagnosticsFilter::default(),additional,false).unwrap();
    assert_eq!(report.events.len(),1);
    assert!(report.events[0].timestamp_ms>=0 && report.events[0].timestamp_ms<=now_ms());
    assert_eq!(report.events[0].duration_ms,Some(MAX_AGE_MS as u64));
    assert!(!serde_json::to_string(&report).unwrap().contains("private"));
}

#[test]
fn authenticated_envelopes_reject_token_shaped_secret_injections() {
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    let forged=format!("dg_{}", "736563726574".repeat(5)+"abcd");
    assert_eq!(forged.len(),67);
    assert!(!log.is_exported_token(&forged));
    log.record(event(&log,now_ms(),&forged)).unwrap();
    let safe=log.report(&DiagnosticsFilter::default()).unwrap();
    assert_eq!(safe.events[0].thread_id,Some(log.token(&forged)));
    assert_ne!(safe.events[0].thread_id.as_deref(),Some(forged.as_str()));
    log.flush().unwrap();
    let path=log.shared.dir.join("events-0.jsonl");
    let signed:serde_json::Value=serde_json::from_str(fs::read_to_string(&path).unwrap().lines().next().unwrap()).unwrap();
    let mut injected=String::new();
    for field in ["thread_id","binding_id","upstream_response_id","machine_id","correlation_id","request_id","attempt_id"] {
        let mut tampered=signed.clone();
        tampered["event"][field]=serde_json::json!(forged);
        injected.push_str(&tampered.to_string()); injected.push('\n');
    }
    let mut wrong_version = signed;
    wrong_version["version"] = serde_json::json!(2);
    injected.push_str(&wrong_version.to_string());
    injected.push('\n');
    drop(log);
    fs::write(path,injected).unwrap();
    let reopened=DiagnosticsLog::open(dir.path()).unwrap();
    assert!(reopened.report(&DiagnosticsFilter::default()).unwrap().events.is_empty());
}

#[test]
fn authenticated_tokens_survive_unbounded_mint_history_without_a_cache() {
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    let retained=log.token("kept-thread");
    let mut additional=Vec::new();
    for n in 0..1000 { additional.push(event(&log,now_ms(),&log.token(&format!("report-thread-{n}")))); }
    // Exceed the previous proposed cache capacity. No token cache exists.
    for n in 0..40_000 { let _=log.token(&format!("unrelated-{n}")); }
    assert!(log.is_exported_token(&retained));
    let before=additional.iter().map(|e|e.thread_id.clone()).collect::<Vec<_>>();
    let report=log.report_with(&DiagnosticsFilter {limit:Some(1000),..Default::default()},additional,false).unwrap();
    for expected in before { assert!(report.events.iter().any(|e|e.thread_id==expected)); }
    log.record(event(&log,now_ms(),&retained)).unwrap();
    let filter=DiagnosticsFilter {thread_id:Some(retained.clone()),..Default::default()};
    assert_eq!(log.report(&filter).unwrap().events[0].thread_id,Some(retained.clone()));
    drop(log);
    let reopened=DiagnosticsLog::open(dir.path()).unwrap();
    assert_eq!(reopened.token("kept-thread"),retained);
    assert_eq!(reopened.report(&filter).unwrap().events[0].thread_id,Some(retained));
}

#[test]
fn failed_compaction_preserves_state_and_reports_storage_failure_consistently() {
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    log.record(event(&log,now_ms(),"expired")).unwrap();
    log.record(event(&log,now_ms(),"retained")).unwrap();
    log.flush().unwrap();
    let expiry=now_ms()-1;
    {
        let mut state=log.shared.state.lock();
        state.events.front_mut().unwrap().timestamp_ms=now_ms()-MAX_AGE_MS-1;
        state.disk_expiry_ms=Some(expiry);
    }
    let old_bytes=log.shared.state.lock().retained_bytes;
    // Fail after writing and promoting events-0, not just before any IO.
    fs::create_dir(log.shared.dir.join("events-1.jsonl")).unwrap();
    assert_eq!(log.maintain().unwrap_err().class,ErrorClass::Storage);
    assert_eq!(log.shared.state.lock().events.len(),2);
    assert_eq!(log.shared.state.lock().retained_bytes,old_bytes);
    assert_eq!(log.shared.state.lock().disk_expiry_ms,Some(expiry));
    assert!(log.shared.state.lock().storage_failed);
    assert_eq!(log.report(&DiagnosticsFilter::default()).unwrap_err().class,ErrorClass::Storage);
    assert_eq!(log.maintain().unwrap_err().class,ErrorClass::Storage);
    assert_eq!(log.record(event(&log,now_ms(),"new")).unwrap_err().class,ErrorClass::Storage);
}

fn read_event(log: &DiagnosticsLog, duration: u64) -> DiagnosticsEvent {
    let mut event = log.event(DiagnosticsSubsystem::Native, DiagnosticsLayer::Dispatch, DiagnosticsOperation::RpcRead, DiagnosticsOutcome::Succeeded);
    event.command_name = Some(DiagnosticsCommandName::AgentsOutput);
    event.duration_ms = Some(duration);
    event
}

#[test]
fn fast_reads_do_not_evict_failures_and_have_authenticated_minute_summaries() {
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    log.record(event(&log, now_ms(), "slow-thread")).unwrap();
    for n in 0..1125 { log.record(read_event(&log, if n < 1000 { 2 } else { 249 })).unwrap(); }
    assert_eq!(log.report(&DiagnosticsFilter::default()).unwrap().events.len(), 1);
    log.flush().unwrap();
    let events = || fs::metadata(log.shared.dir.join("events-0.jsonl")).unwrap().len();
    let before = events();
    assert_eq!(log.shared.state.lock().reads.len(), 1);
    {
        let mut state = log.shared.state.lock();
        state.reads[0].since_ms = now_ms() - READ_SUMMARY_MS;
    }
    log.maintain().unwrap();
    assert_eq!(events(), before, "summaries go to reads.log, not the event segments");
    let bytes = fs::read(log.shared.dir.join("reads.log")).unwrap();
    let stored: StoredEvent<ReadSummary> = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(stored.version, 1);
    assert_eq!(stored.event.count, 1125);
    assert_eq!(stored.event.p50_ms, 2);
    assert_eq!(stored.event.max_ms, 249);
    let canonical = serde_json::to_vec(&stored.event).unwrap();
    event_mac(&log.shared.key, &canonical).unwrap().verify_slice(&digest_from_hex(&stored.mac).unwrap()).unwrap();
    log.record(read_event(&log, 2)).unwrap();
    log.maintain().unwrap();
    assert_eq!(fs::read(log.shared.dir.join("reads.log")).unwrap(), bytes);
}

#[test]
fn failures_cancellations_slow_reads_and_mutations_are_never_sampled() {
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    for outcome in [DiagnosticsOutcome::Failed, DiagnosticsOutcome::Cancelled] {
        let mut event = read_event(&log, 2);
        event.outcome = outcome;
        log.record(event).unwrap();
    }
    log.record(read_event(&log, 250)).unwrap();
    let mut mutate = read_event(&log, 2);
    mutate.operation = DiagnosticsOperation::RpcMutate;
    log.record(mutate).unwrap();
    let mut ordinary = read_event(&log, 2);
    ordinary.command_name = Some(DiagnosticsCommandName::WorkspaceDiff);
    log.record(ordinary).unwrap();
    let mut unknown_duration = read_event(&log, 2);
    unknown_duration.duration_ms = None;
    log.record(unknown_duration).unwrap();
    assert_eq!(log.report(&DiagnosticsFilter::default()).unwrap().events.len(), 6);
    assert!(log.shared.state.lock().reads.is_empty());
    drop(log);
    assert_eq!(DiagnosticsLog::open(dir.path()).unwrap().report(&DiagnosticsFilter::default()).unwrap().events.len(), 6);
}

/// Holds the writer thread, as a slow disk or fsync would, until released.
fn hold_writer(log: &DiagnosticsLog) -> mpsc::Sender<()> {
    let (release, gate) = mpsc::channel();
    log.shared.state.lock().gate = Some(gate);
    log.shared.work.notify_all();
    release
}

fn segments(log: &DiagnosticsLog) -> u64 {
    (0..SEGMENTS).map(|n| fs::metadata(log.shared.dir.join(format!("events-{n}.jsonl"))).map_or(0, |m| m.len())).sum()
}

#[test]
fn record_and_report_never_wait_for_file_writes() {
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    log.flush().unwrap();
    let release = hold_writer(&log);
    let started = std::time::Instant::now();
    for n in 0..200 { log.record(event(&log, now_ms(), &format!("thread-{n}"))).unwrap(); }
    assert_eq!(log.report(&DiagnosticsFilter { limit: Some(1000), ..Default::default() }).unwrap().events.len(), 200);
    assert!(started.elapsed() < std::time::Duration::from_secs(5), "callers waited for the writer");
    assert_eq!(segments(&log), 0, "nothing was written by callers");
    release.send(()).unwrap();
    log.flush().unwrap();
    let written = fs::read_to_string(log.shared.dir.join("events-0.jsonl")).unwrap();
    assert_eq!(written.lines().count(), 200);
}

/// Past the queue bound, appends spill into one rewrite from memory: callers
/// never wait for the disk and every event still retained reaches it.
#[test]
fn a_saturated_writer_spills_instead_of_blocking_or_dropping() {
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    log.flush().unwrap();
    let release = hold_writer(&log);
    let started = std::time::Instant::now();
    // Over the 1,024-append bound, within what four segments hold on disk.
    for n in 0..1500 { log.record(event(&log, now_ms(), &format!("thread-{n}"))).unwrap(); }
    assert!(started.elapsed() < std::time::Duration::from_secs(10), "record waited for a held writer");
    {
        let state = log.shared.state.lock();
        assert!(state.spills > 0, "the queue bound was reached");
        assert!(state.queue.len() <= QUEUED_JOBS && state.queued_bytes <= QUEUED_BYTES);
    }
    assert_eq!(segments(&log), 0);
    let retained: Vec<_> = log.shared.state.lock().events.iter().cloned().collect();
    assert_eq!(retained.len(), 1500, "nothing was evicted from memory");
    release.send(()).unwrap();
    log.close().unwrap();
    drop(log);
    let reopened = DiagnosticsLog::open(dir.path()).unwrap();
    reopened.flush().unwrap();
    assert_eq!(reopened.shared.state.lock().events.iter().cloned().collect::<Vec<_>>(), retained);
}

/// Files hold events in the order memory assigned them, whatever the
/// interleaving of concurrent producers.
#[test]
fn concurrent_producers_persist_in_assigned_order() {
    let dir = tempfile::tempdir().unwrap();
    let log = Arc::new(DiagnosticsLog::open(dir.path()).unwrap());
    let producers: Vec<_> = (0..8).map(|p| {
        let log = Arc::clone(&log);
        std::thread::spawn(move || for n in 0..100 {
            log.record(event(&log, now_ms(), &format!("producer-{p}-{n}"))).unwrap();
        })
    }).collect();
    for producer in producers { producer.join().unwrap(); }
    let recorded: Vec<_> = log.shared.state.lock().events.iter().cloned().collect();
    assert_eq!(recorded.len(), 800);
    drop(Arc::try_unwrap(log).unwrap());
    let reopened = DiagnosticsLog::open(dir.path()).unwrap();
    reopened.flush().unwrap();
    assert_eq!(reopened.shared.state.lock().events.iter().cloned().collect::<Vec<_>>(), recorded);
}

/// A queued write that fails is reported by the barrier, and by reports.
#[test]
fn barriers_report_a_queued_write_failure() {
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    log.flush().unwrap();
    // Rotation will try to move events-2 onto a non-empty directory.
    fs::write(log.shared.dir.join("events-2.jsonl"), "").unwrap();
    fs::create_dir(log.shared.dir.join("events-3.jsonl")).unwrap();
    fs::write(log.shared.dir.join("events-3.jsonl").join("keep"), "").unwrap();
    let release = hold_writer(&log);
    for n in 0..800 { log.record(event(&log, now_ms(), &format!("thread-{n}"))).unwrap(); }
    release.send(()).unwrap();
    assert_eq!(log.report_durable(&DiagnosticsFilter::default(), Vec::new(), false).unwrap_err().class, ErrorClass::Storage);
    assert_eq!(log.flush().unwrap_err().class, ErrorClass::Storage);
    assert_eq!(log.report(&DiagnosticsFilter::default()).unwrap_err().class, ErrorClass::Storage);
    assert_eq!(log.record(event(&log, now_ms(), "later")).unwrap_err().class, ErrorClass::Storage);
}

/// The desktop shell exits without destructors: `close` alone must leave every
/// queued event on disk, join the writer, and reject later records.
#[test]
fn close_is_terminal_drains_and_joins_before_exit() {
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    log.flush().unwrap();
    let release = hold_writer(&log);
    for n in 0..50 { log.record(event(&log, now_ms(), &format!("thread-{n}"))).unwrap(); }
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        release.send(()).unwrap();
    });
    log.close().unwrap();
    releaser.join().unwrap();
    assert!(log.writer.lock().is_none(), "the writer thread was joined");
    assert_eq!(log.record(event(&log, now_ms(), "after-close")).unwrap_err().code, "diagnostics.closed");
    assert_eq!(log.maintain().unwrap_err().code, "diagnostics.closed");
    log.close().unwrap();
    assert_eq!(log.report(&DiagnosticsFilter { limit: Some(1000), ..Default::default() }).unwrap().events.len(), 50);
    std::mem::forget(log); // No destructor runs, as on process exit.
    let reopened = DiagnosticsLog::open(dir.path()).unwrap();
    assert_eq!(reopened.report(&DiagnosticsFilter { limit: Some(1000), ..Default::default() }).unwrap().events.len(), 50);
}

/// A durable report returns the snapshot it waited for: records arriving
/// while it waits are neither included nor waited for.
#[test]
fn durable_reports_return_the_snapshot_whose_writes_they_waited_for() {
    let dir = tempfile::tempdir().unwrap();
    let log = Arc::new(DiagnosticsLog::open(dir.path()).unwrap());
    log.flush().unwrap();
    let release = hold_writer(&log);
    // Gate before recording: otherwise the snapshot's writes may already be durable.
    for n in 0..10 { log.record(event(&log, now_ms(), &format!("before-{n}"))).unwrap(); }
    let (taken, snapshot) = mpsc::channel();
    log.shared.state.lock().snapshot_taken = Some(taken);
    let reporting = std::thread::spawn({
        let log = Arc::clone(&log);
        move || log.report_durable(&DiagnosticsFilter { limit: Some(1000), ..Default::default() }, Vec::new(), false)
    });
    // Once the report has taken its snapshot, keep recording.
    snapshot.recv().unwrap();
    for n in 0..10 { log.record(event(&log, now_ms(), &format!("during-{n}"))).unwrap(); }
    assert!(!reporting.is_finished(), "the report waits for its writes");
    release.send(()).unwrap();
    let report = reporting.join().unwrap().unwrap();
    let before: Vec<_> = (0..10).map(|n| log.token(&format!("before-{n}"))).collect();
    assert_eq!(report.events.len(), 10);
    assert!(report.events.iter().all(|e| e.thread_id.as_ref().is_some_and(|id| before.contains(id))));
    let written = fs::read_to_string(log.shared.dir.join("events-0.jsonl")).unwrap().lines().count();
    assert!(written >= 10, "every event in the report is on disk");
}

/// A queued write that fails fails the durable report that covers it, even
/// while other records keep arriving.
#[test]
fn durable_reports_fail_on_a_queued_write_failure_under_concurrent_records() {
    let dir = tempfile::tempdir().unwrap();
    let log = Arc::new(DiagnosticsLog::open(dir.path()).unwrap());
    log.flush().unwrap();
    fs::write(log.shared.dir.join("events-2.jsonl"), "").unwrap();
    fs::create_dir(log.shared.dir.join("events-3.jsonl")).unwrap();
    fs::write(log.shared.dir.join("events-3.jsonl").join("keep"), "").unwrap();
    let release = hold_writer(&log);
    for n in 0..800 { log.record(event(&log, now_ms(), &format!("thread-{n}"))).unwrap(); }
    let producer = std::thread::spawn({
        let log = Arc::clone(&log);
        move || for n in 0..200 { let _ = log.record(event(&log, now_ms(), &format!("late-{n}"))); }
    });
    let reporting = std::thread::spawn({
        let log = Arc::clone(&log);
        move || log.report_durable(&DiagnosticsFilter::default(), Vec::new(), false)
    });
    std::thread::sleep(std::time::Duration::from_millis(20));
    release.send(()).unwrap();
    producer.join().unwrap();
    assert_eq!(reporting.join().unwrap().unwrap_err().class, ErrorClass::Storage);
}

/// Read summaries due while the writer is held never grow the queue past its
/// bound; the held samples keep accumulating, so no read is lost.
#[test]
fn a_held_writer_coalesces_due_read_summaries_and_close_drains_them() {
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    log.flush().unwrap();
    let release = hold_writer(&log);
    let rounds = 1000;
    for _ in 0..rounds {
        log.record(read_event(&log, 3)).unwrap();
        // Make the current sample due, so the next record flushes it.
        log.shared.state.lock().reads[0].since_ms = now_ms() - READ_SUMMARY_MS;
    }
    {
        let state = log.shared.state.lock();
        assert!(state.queued_summaries <= QUEUED_SUMMARIES, "{} summaries queued", state.queued_summaries);
        assert!(state.queue.len() <= QUEUED_SUMMARIES);
    }
    // A recent sample, not yet due, is drained by close too.
    log.record(read_event(&log, 4)).unwrap();
    release.send(()).unwrap();
    log.close().unwrap();
    drop(log);
    let reopened = DiagnosticsLog::open(dir.path()).unwrap();
    reopened.flush().unwrap();
    let total: u64 = fs::read_to_string(reopened.shared.dir.join("reads.log")).unwrap().lines()
        .map(|line| serde_json::from_str::<StoredEvent<ReadSummary>>(line).unwrap().event.count)
        .sum();
    assert_eq!(total, rounds + 1, "every read is counted in some summary");
}

/// Every concurrent close waits for the drain and join to finish.
#[test]
fn concurrent_closes_all_wait_for_shutdown_completion() {
    let dir = tempfile::tempdir().unwrap();
    let log = Arc::new(DiagnosticsLog::open(dir.path()).unwrap());
    log.flush().unwrap();
    let release = hold_writer(&log);
    for n in 0..20 { log.record(event(&log, now_ms(), &format!("thread-{n}"))).unwrap(); }
    let closes: Vec<_> = (0..2).map(|_| {
        let log = Arc::clone(&log);
        std::thread::spawn(move || log.close())
    }).collect();
    // Both are past the writer handoff: one joins, the other waits.
    while !log.shared.state.lock().closing || log.writer.lock().is_some() { std::thread::yield_now(); }
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert!(closes.iter().all(|close| !close.is_finished()), "no close returns before the drain");
    release.send(()).unwrap();
    for close in closes { close.join().unwrap().unwrap(); }
    assert!(log.shared.state.lock().closed);
    assert_eq!(fs::read_to_string(log.shared.dir.join("events-0.jsonl")).unwrap().lines().count(), 20,
        "each close returned only once everything was written");
}

#[test]
fn reopening_clean_history_does_not_rewrite_it() {
    use noli_platform::fs::FileId;
    let dir = tempfile::tempdir().unwrap();
    let log = DiagnosticsLog::open(dir.path()).unwrap();
    for n in 0..20 { log.record(event(&log, now_ms() - 1000 + n, "kept")).unwrap(); }
    drop(log);
    let path = dir.path().join("diagnostics/events-0.jsonl");
    let (inode, contents) = (FileId::of_path(&path).unwrap(), fs::read(&path).unwrap());
    let reopened = DiagnosticsLog::open(dir.path()).unwrap();
    assert_eq!(reopened.report(&DiagnosticsFilter::default()).unwrap().events.len(), 20);
    reopened.maintain().unwrap();
    assert_eq!(FileId::of_path(&path).unwrap(), inode, "unchanged history is not rewritten at launch");
    assert_eq!(fs::read(&path).unwrap(), contents);
}

#[test]
fn repeated_failures_log_once_per_change_until_recovery() {
    let limiter = RepeatedFailure::default();
    assert_eq!(limiter.failed("disk full"), Some(0));
    for _ in 0..100 { assert_eq!(limiter.failed("disk full"), None); }
    assert_eq!(limiter.failed("permission denied"), Some(0), "a different failure logs at once");
    assert!(limiter.recovered());
    assert!(!limiter.recovered());
    assert_eq!(limiter.failed("disk full"), Some(0), "a failure after recovery logs again");
}
