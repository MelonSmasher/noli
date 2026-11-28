//! Machine-local, payload-free diagnostics. Capture is deliberately memory-only.
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::mpsc;
use std::sync::Arc;
use noli_ui_api::*;
use parking_lot::{Condvar, Mutex};
use sha2::{Digest, Sha256};
use hmac::{Hmac, Mac};
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct DiagnosticsError { pub class: ErrorClass, pub code: &'static str, message: &'static str }
impl DiagnosticsError {
    fn other(class: ErrorClass, code: &'static str, message: &'static str) -> Self { Self { class, code, message } }
    fn input(code: &'static str, message: &'static str) -> Self { Self::other(ErrorClass::Input, code, message) }
}
pub type Result<T, E = DiagnosticsError> = std::result::Result<T, E>;
/// Rate-limits a repeated warning (PERFORMANCE.md section 10): log a failure
/// when it starts or changes, then at most hourly until it recovers.
#[derive(Debug, Default)]
pub struct RepeatedFailure(Mutex<Option<(String, std::time::Instant, u64)>>);
impl RepeatedFailure {
    const INTERVAL: std::time::Duration = std::time::Duration::from_secs(3600);
    /// `Some(suppressed)` when `failure` should be logged now, with the
    /// number of identical repeats since its last line.
    pub fn failed(&self, failure: &str) -> Option<u64> {
        let mut last = self.0.lock();
        let now = std::time::Instant::now();
        match last.as_mut() {
            Some((text, at, suppressed)) if text == failure && now.duration_since(*at) < Self::INTERVAL => {
                *suppressed += 1;
                None
            }
            Some((text, at, suppressed)) if text == failure => {
                *at = now;
                Some(std::mem::take(suppressed))
            }
            _ => {
                *last = Some((failure.to_owned(), now, 0));
                Some(0)
            }
        }
    }
    /// Whether this ends a failure (a recovery worth one line).
    pub fn recovered(&self) -> bool { self.0.lock().take().is_some() }
}


mod rotating;
pub use rotating::RotatingLog;
const READ_SLOW_MS: usize = 250;
const READ_SUMMARY_MS: i64 = 60_000;

struct ReadSample {
    command: DiagnosticsCommandName,
    layer: DiagnosticsLayer,
    since_ms: i64,
    durations: [u64; READ_SLOW_MS],
}
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadSummary {
    timestamp_ms: i64, since_ms: i64, command_name: DiagnosticsCommandName,
    layer: DiagnosticsLayer, count: u64, p50_ms: u64, max_ms: u64,
}
impl ReadSample {
    fn summary(&self, now: i64) -> ReadSummary {
        let count = self.durations.iter().sum::<u64>();
        let mut cumulative = 0;
        let p50 = self.durations.iter().position(|n| { cumulative += n; cumulative >= count.div_ceil(2) }).unwrap_or(0);
        ReadSummary { timestamp_ms: now, since_ms: self.since_ms, command_name: self.command,
            layer: self.layer, count, p50_ms: p50 as u64,
            max_ms: self.durations.iter().rposition(|n| *n != 0).unwrap_or(0) as u64 }
    }
}
fn sampled_read(event: &DiagnosticsEvent) -> bool {
    event.outcome == DiagnosticsOutcome::Succeeded
        && event.duration_ms.is_some_and(|ms| ms < READ_SLOW_MS as u64)
        && matches!(event.operation, DiagnosticsOperation::RpcRead | DiagnosticsOperation::ClientCall)
        && matches!(event.command_name, Some(DiagnosticsCommandName::AgentsOutput | DiagnosticsCommandName::AgentsList
            | DiagnosticsCommandName::CommandsStatus | DiagnosticsCommandName::ServerInfo | DiagnosticsCommandName::ContextReferenceStatus))
}

pub const MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;
pub const MAX_EVENTS: usize = 4096;
pub const SEGMENT_BYTES: u64 = 256 * 1024;
pub const SEGMENTS: usize = 4;
pub const MAX_EXPORT_EVENTS: usize = 1000;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredEvent<E> { version: u32, event: E, mac: String }


fn digest_from_hex(value: &str) -> Option<[u8; 32]> {
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) { return None; }
    let mut digest = [0; 32];
    for (n, byte) in digest.iter_mut().enumerate() { *byte = u8::from_str_radix(&value[n*2..n*2+2], 16).ok()?; }
    Some(digest)
}
fn event_mac(key: &[u8; 32], event: &[u8]) -> Result<Hmac<Sha256>> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(storage_error)?;
    mac.update(b"noli-diagnostics-envelope-v1\0");
    mac.update(event);
    Ok(mac)
}

fn token_mac(key: &[u8; 32], digest: &[u8]) -> Hmac<Sha256> {
    // HMAC-SHA256 accepts keys of any length, including this fixed 32-byte key.
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap_or_else(|_| unreachable!("HMAC-SHA256 accepts a 32-byte key"));
    mac.update(b"noli-diagnostics-token-v1\0");
    mac.update(digest);
    mac
}
fn authenticated_token(key: &[u8; 32], token: &str) -> bool {
    let Some(digest) = token.strip_prefix("dg_").and_then(digest_from_hex) else { return false; };
    token_mac(key, &digest[..16]).verify_truncated_left(&digest[16..]).is_ok()
}
/// In-memory diagnostics. Callers read and update this under a short lock;
/// every file write happens on the `noli-diagnostics` writer thread.
struct State {
    events: VecDeque<DiagnosticsEvent>,
    event_bytes: VecDeque<usize>,
    retained_bytes: usize,
    disk_expiry_ms: Option<i64>,
    capture_until_ms: Option<i64>,
    storage_failed: bool,
    reads: Vec<ReadSample>,
    /// The writer has merged the history on disk into `events`.
    loaded: bool,
    /// The sequence of the next append.
    next_seq: u64,
    /// File work for the writer, in sequence order: enqueued under this lock
    /// together with the memory update it persists.
    queue: VecDeque<Job>,
    /// Count and encoded bytes of the queued appends, and count of queued
    /// read summaries.
    queued_appends: usize,
    queued_bytes: usize,
    queued_summaries: usize,
    /// The writer fell behind: queued appends were replaced by one rewrite of
    /// the retained history from memory (never a silent drop).
    rewrite: bool,
    /// Times appends spilled into a rewrite, for diagnosis and tests.
    spills: u64,
    /// An explicit retention pass (`maintain`) is due.
    prune: bool,
    /// Requests issued and requests the writer has finished, for barriers.
    requested: u64,
    completed: u64,
    /// `close` began: records are rejected and the writer exits once drained.
    closing: bool,
    /// `close` finished: the writer drained and was joined. Every concurrent
    /// `close` waits for this.
    closed: bool,
    /// Holds the writer until released, standing in for a slow disk.
    #[cfg(test)]
    gate: Option<mpsc::Receiver<()>>,
    /// Signalled once a durable report has taken its snapshot and ticket.
    #[cfg(test)]
    snapshot_taken: Option<mpsc::Sender<()>>,
}
struct Shared {
    dir: PathBuf,
    key: [u8; 32],
    state: Mutex<State>,
    /// Wakes the writer when `requested` moves past `completed` or on close.
    work: Condvar,
    /// Signalled when the history loads and whenever `completed` moves.
    done: Condvar,
}
/// File work queued for the writer thread.
enum Job {
    Append { seq: u64, bytes: Vec<u8> },
    Summary(Vec<u8>),
}
/// Bounds queued appends (count and bytes). Beyond either, they spill into a
/// rewrite from the bounded in-memory history, so callers never wait for the
/// disk and nothing still retained is lost.
const QUEUED_JOBS: usize = 1024;
const QUEUED_BYTES: usize = SEGMENT_BYTES as usize * SEGMENTS;
/// Bounds queued read summaries. Beyond it, due samples stay in memory and
/// keep accumulating (their histograms merge), so a summary covers a longer
/// window instead of growing the queue; counts are never lost.
const QUEUED_SUMMARIES: usize = 64;

/// Payload-free diagnostics. `record` updates memory and queues the file
/// write without ever waiting for the disk: callers on async workers never do
/// file I/O (PERFORMANCE.md section 4). `flush`, `maintain`, `report_durable`
/// and `close` are the blocking barriers; call them off async workers.
pub struct DiagnosticsLog {
    shared: Arc<Shared>,
    writer: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl std::fmt::Debug for DiagnosticsLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiagnosticsLog").finish_non_exhaustive()
    }
}

impl Drop for DiagnosticsLog {
    /// Drains queued writes and joins the writer.
    fn drop(&mut self) {
        let _ = self.close();
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis().min(i64::MAX as u128) as i64)
}

fn storage_error(_: impl std::fmt::Display) -> DiagnosticsError {
    DiagnosticsError::other(ErrorClass::Storage, "diagnostics.storage", "Diagnostic storage is unavailable.")
}
fn closed_error() -> DiagnosticsError {
    DiagnosticsError::other(ErrorClass::Unavailable, "diagnostics.closed", "Diagnostics are closed for shutdown.")
}
fn private_file(path: &Path, append: bool) -> std::io::Result<File> {
    noli_platform::fs::PrivateOpenOptions::new().create(true).write(true).append(append).truncate(!append).open(path)
}
impl DiagnosticsLog {
    pub fn open(data_dir: &Path) -> Result<Self> {
        let dir = data_dir.join("diagnostics");
        fs::create_dir_all(&dir).map_err(storage_error)?;
        noli_platform::fs::set_private(&dir).map_err(storage_error)?;
        let key_path = dir.join("key");
        let mut key = [0; 32];
        match noli_platform::fs::open(&key_path) {
            Ok(mut file) => file.read_exact(&mut key).map_err(storage_error)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                getrandom::fill(&mut key).map_err(storage_error)?;
                private_file(&key_path, false).and_then(|mut f| f.write_all(&key)).map_err(storage_error)?;
            }
            Err(error) => return Err(storage_error(error)),
        }
        noli_platform::fs::set_private(&key_path).map_err(storage_error)?;
        let shared = Arc::new(Shared { dir, key, work: Condvar::new(), done: Condvar::new(), state: Mutex::new(State {
            events: VecDeque::new(), event_bytes: VecDeque::new(), retained_bytes: 0,
            disk_expiry_ms: None, capture_until_ms: None, storage_failed: false,
            reads: Vec::new(), loaded: false, next_seq: 1,
            queue: VecDeque::new(), queued_appends: 0, queued_bytes: 0, queued_summaries: 0, rewrite: false, spills: 0, prune: false,
            requested: 0, completed: 0, closing: false, closed: false,
            #[cfg(test)]
            gate: None,
            #[cfg(test)]
            snapshot_taken: None,
        }) });
        // Reading, authenticating and compacting retained history is file work:
        // it runs on the writer thread, never on the caller (the native shell
        // opens this during setup on its main thread).
        let writer_shared = Arc::clone(&shared);
        let writer = std::thread::Builder::new().name("noli-diagnostics".into())
            .spawn(move || Writer::run(&writer_shared))
            .map_err(storage_error)?;
        Ok(Self { shared, writer: Mutex::new(Some(writer)) })
    }

    /// A keyed stable identifier, not a truncated or syntactically cleaned ID.
    pub fn token(&self, raw: &str) -> String {
        let mut hash = Sha256::new();
        hash.update(self.shared.key);
        hash.update((raw.len() as u64).to_le_bytes());
        hash.update(raw.as_bytes());
        let digest = hash.finalize();
        let authentication = token_mac(&self.shared.key, &digest[..16]).finalize().into_bytes();
        let mut token = String::with_capacity(67);
        token.push_str("dg_");
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for byte in digest[..16].iter().chain(authentication[..16].iter()) {
            token.push(HEX[(byte >> 4) as usize] as char);
            token.push(HEX[(byte & 15) as usize] as char);
        }
        token
    }
    pub fn is_exported_token(&self, token: &str) -> bool { authenticated_token(&self.shared.key, token) }
    pub fn event(&self, subsystem: DiagnosticsSubsystem, layer: DiagnosticsLayer, operation: DiagnosticsOperation, outcome: DiagnosticsOutcome) -> DiagnosticsEvent {
        DiagnosticsEvent { timestamp_ms: now_ms(), subsystem, layer, operation, command_name: None, outcome,
            correlation_id: None, thread_id: None, request_id: None, attempt_id: None,
            binding_id: None, upstream_response_id: None, machine_id: None,
            duration_ms: None, error_class: None, failure_kind: None, timeout_phase: None, connection_stage: None, status: None, attempt_number: None,
            retry: false, fallback: false, delivered_output: None }
    }
    pub fn command_event(&self, layer: DiagnosticsLayer, command: &UiCommand, outcome: DiagnosticsOutcome) -> DiagnosticsEvent {
        let meta = command.meta();
        let operation = if layer == DiagnosticsLayer::Client { DiagnosticsOperation::ClientCall } else {
            match meta.effect { Effect::Read => DiagnosticsOperation::RpcRead, Effect::Mutate => DiagnosticsOperation::RpcMutate,
                Effect::Refresh => DiagnosticsOperation::RpcRefresh, Effect::Ephemeral => DiagnosticsOperation::RpcEphemeral }
        };
        let subsystem = if layer == DiagnosticsLayer::Client { DiagnosticsSubsystem::Client }
            else if meta.name.starts_with("gateway") { DiagnosticsSubsystem::Gateway }
            else if meta.name.starts_with("omp.sync") || meta.name.starts_with("context.reference") { DiagnosticsSubsystem::Mesh }
            else if meta.name.starts_with("omp.") || meta.name.starts_with("session.") || meta.name.starts_with("turns.") || meta.name.starts_with("agents.") { DiagnosticsSubsystem::Native }
            else if meta.name == "workspace.search_files" || meta.name == "workspace.context" { DiagnosticsSubsystem::Editor }
            else if meta.name.starts_with("workspace.") || meta.name == "threads.refresh_remote" || meta.name == "threads.link_change" { DiagnosticsSubsystem::Forge }
            else { DiagnosticsSubsystem::Rpc };
        let mut event = self.event(subsystem, layer, operation, outcome);
        event.command_name = DiagnosticsCommandName::from_name(meta.name);
        if let Target::Thread(id) = meta.target { event.thread_id = Some(self.token(&id)); }
        event
    }
    pub fn record_command(&self, layer: DiagnosticsLayer, command: &UiCommand, elapsed_ms: u64, error: Option<&UiError>) -> Result<()> {
        let mut event = self.command_event(layer, command, match error {
            None => DiagnosticsOutcome::Succeeded,
            Some(error) if error.class == ErrorClass::Cancelled => DiagnosticsOutcome::Cancelled,
            Some(_) => DiagnosticsOutcome::Failed,
        });
        event.duration_ms = Some(elapsed_ms);
        if let Some(error) = error {
            event.error_class = Some(error.class);
            event.correlation_id = Some(self.token(&error.correlation_id));
        }
        self.record(event)
    }
    pub fn verbose(&self) -> bool { self.verbose_at(now_ms()) }
    fn verbose_at(&self, now: i64) -> bool {
        let mut state = self.shared.state.lock();
        if state.capture_until_ms.is_some_and(|until| until <= now) { state.capture_until_ms = None; }
        state.capture_until_ms.is_some()
    }
    pub fn capture(&self, minutes: u32) -> Result<()> {
        if minutes > 30 { return Err(DiagnosticsError::input("diagnostics.duration", "Capture must be between 0 and 30 minutes.")); }
        self.shared.state.lock().capture_until_ms = (minutes != 0).then(|| now_ms().saturating_add(i64::from(minutes) * 60_000));
        Ok(())
    }
    /// Records `event` in memory and queues its file write. Never waits for
    /// the disk. Storage failures surface on later calls and barriers.
    pub fn record(&self, mut event: DiagnosticsEvent) -> Result<()> {
        let now = now_ms();
        if event.timestamp_ms < 0 || event.timestamp_ms > now {
            return Err(DiagnosticsError::input("diagnostics.timestamp", "Diagnostic timestamps must be valid observed times."));
        }
        // Redaction and the authenticated envelope are CPU work: outside the lock.
        let sampled = sampled_read(&event);
        let encoded = if sampled { None } else {
            self.redact(&mut event);
            Some(encoded_event(&self.shared.key, &event)?)
        };
        let mut state = self.shared.state.lock();
        if state.closing { return Err(closed_error()); }
        if state.storage_failed { return Err(storage_error("write failure")); }
        if let Err(error) = self.flush_reads(&mut state, now) {
            state.storage_failed = true;
            return Err(error);
        }
        match encoded {
            None => if let Some(command) = event.command_name {
                let index = state.reads.iter().position(|sample| sample.command == command && sample.layer == event.layer)
                    .unwrap_or_else(|| {
                        state.reads.push(ReadSample { command, layer: event.layer, since_ms: now, durations: [0; READ_SLOW_MS] });
                        state.reads.len() - 1
                    });
                state.reads[index].durations[event.duration_ms.unwrap_or(0) as usize] += 1;
            },
            Some(_) if event.timestamp_ms <= now.saturating_sub(MAX_AGE_MS) => {}
            Some(bytes) => {
                let seq = state.next_seq;
                state.next_seq += 1;
                state.disk_expiry_ms = Some(state.disk_expiry_ms.unwrap_or(i64::MAX).min(event.timestamp_ms.saturating_add(MAX_AGE_MS)));
                state.events.push_back(event);
                state.event_bytes.push_back(bytes.len());
                state.retained_bytes += bytes.len();
                let oldest = now.saturating_sub(MAX_AGE_MS);
                while state.events.len() > MAX_EVENTS || state.retained_bytes > SEGMENT_BYTES as usize * SEGMENTS
                    || state.events.front().is_some_and(|e| e.timestamp_ms < oldest) {
                    state.events.pop_front();
                    state.retained_bytes -= state.event_bytes.pop_front().unwrap_or(0);
                }
                Self::enqueue(&mut state, Job::Append { seq, bytes });
            }
        }
        drop(state);
        self.shared.work.notify_one();
        Ok(())
    }
    /// Queues `job` in sequence order. A writer this far behind gets its
    /// queued appends replaced by one rewrite of the retained history.
    fn enqueue(state: &mut State, job: Job) {
        match &job {
            Job::Append { bytes, .. } => {
                state.queued_appends += 1;
                state.queued_bytes += bytes.len();
            }
            Job::Summary(_) => state.queued_summaries += 1,
        }
        state.queue.push_back(job);
        state.requested += 1;
        if state.queued_appends > QUEUED_JOBS || state.queued_bytes > QUEUED_BYTES {
            state.queue.retain(|job| !matches!(job, Job::Append { .. }));
            state.queued_appends = 0;
            state.queued_bytes = 0;
            state.rewrite = true;
            state.spills += 1;
        }
    }
    fn flush_reads(&self, state: &mut State, now: i64) -> Result<()> {
        let mut index = 0;
        while index < state.reads.len() {
            if now.saturating_sub(state.reads[index].since_ms) < READ_SUMMARY_MS { index += 1; continue; }
            // A writer this far behind: the sample keeps accumulating until
            // there is room, so its summary covers a longer window.
            if state.queued_summaries >= QUEUED_SUMMARIES { break; }
            let summary = state.reads[index].summary(now);
            Self::enqueue(state, Job::Summary(encoded_event(&self.shared.key, &summary)?));
            state.reads.swap_remove(index);
        }
        Ok(())
    }
    fn redact(&self, event: &mut DiagnosticsEvent) {
        event.duration_ms = event.duration_ms.map(|duration| duration.min(MAX_AGE_MS as u64));
        // A caller cannot accidentally persist arbitrary freeform identifiers.
        for id in [&mut event.correlation_id, &mut event.thread_id, &mut event.request_id,
            &mut event.attempt_id, &mut event.binding_id, &mut event.upstream_response_id, &mut event.machine_id] {
            if let Some(raw) = id.as_ref() {
                let generated = authenticated_token(&self.shared.key, raw);
                if !generated { *id = Some(self.token(raw)); }
            }
        }
    }
    pub fn report(&self, filter: &DiagnosticsFilter) -> Result<DiagnosticsReport> {
        self.report_with(filter, Vec::new(), false)
    }
    /// The in-memory report. Waits only for the first history load (once, at
    /// startup); it never waits for queued writes. A storage failure the writer
    /// has already reported fails it.
    pub fn report_with(&self, filter: &DiagnosticsFilter, additional: Vec<DiagnosticsEvent>, truncated: bool) -> Result<DiagnosticsReport> {
        let (events, capture_until_ms, _) = self.snapshot(filter, additional)?;
        Ok(self.filtered_report(filter, events, capture_until_ms, truncated))
    }
    /// A report of durably written history, for exports: snapshots memory and
    /// the persistence ticket covering it in one critical section, waits for
    /// exactly those writes, and returns that snapshot (records arriving while
    /// it waits are neither included nor waited for). Fails if any write up
    /// to the snapshot failed. Blocking: call it off async workers.
    pub fn report_durable(&self, filter: &DiagnosticsFilter, additional: Vec<DiagnosticsEvent>, truncated: bool) -> Result<DiagnosticsReport> {
        let (events, capture_until_ms, ticket) = self.snapshot(filter, additional)?;
        self.wait_for(ticket)?;
        Ok(self.filtered_report(filter, events, capture_until_ms, truncated))
    }
    /// Current events (plus redacted `additional`), capture state, and the
    /// ticket of the last write requested for them, read atomically.
    fn snapshot(&self, filter: &DiagnosticsFilter, mut additional: Vec<DiagnosticsEvent>) -> Result<(Vec<DiagnosticsEvent>, Option<i64>, u64)> {
        validate_filter(filter)?;
        let now = now_ms();
        additional.retain(|event| event.timestamp_ms >= now.saturating_sub(MAX_AGE_MS) && event.timestamp_ms <= now);
        for event in &mut additional { self.redact(event); }
        self.verbose();
        let mut state = self.shared.state.lock();
        while !state.loaded { self.shared.done.wait(&mut state); }
        if state.storage_failed { return Err(storage_error("write failure")); }
        let oldest = now.saturating_sub(MAX_AGE_MS);
        let mut events = state.events.iter().filter(|event| event.timestamp_ms >= oldest && event.timestamp_ms <= now).cloned().collect::<Vec<_>>();
        let (capture_until_ms, ticket) = (state.capture_until_ms, state.requested);
        #[cfg(test)]
        if let Some(taken) = state.snapshot_taken.take() { let _ = taken.send(()); }
        drop(state);
        events.extend(additional);
        Ok((events, capture_until_ms, ticket))
    }
    /// Writes due read summaries and removes expired history from disk. Waits
    /// for the writer; call it from a blocking context.
    pub fn maintain(&self) -> Result<()> {
        self.verbose();
        let ticket = {
            let mut state = self.shared.state.lock();
            if state.closing { return Err(closed_error()); }
            if state.storage_failed { return Err(storage_error("write failure")); }
            if let Err(error) = self.flush_reads(&mut state, now_ms()) {
                state.storage_failed = true;
                return Err(error);
            }
            state.prune = true;
            state.requested += 1;
            state.requested
        };
        self.shared.work.notify_one();
        self.wait_for(ticket)
    }
    /// Waits until every write requested so far has finished. Errors if a
    /// write failed (failure is sticky). Blocking.
    pub fn flush(&self) -> Result<()> {
        let ticket = self.shared.state.lock().requested;
        self.wait_for(ticket)
    }
    /// Terminal: summarizes every read sample (however recent), rejects
    /// further records and maintenance, drains every queued write and joins the
    /// writer thread. Every concurrent or later call waits for that and returns
    /// the same outcome; reports still read memory afterwards. The desktop
    /// shell calls it before exit because its process exits without running
    /// destructors; dropping the log calls it too. Blocking.
    pub fn close(&self) -> Result<()> {
        {
            let mut state = self.shared.state.lock();
            if !state.closing {
                // Accumulated (possibly coalesced) read counts go out with the
                // shutdown, not with the process. Bounded: one sample per
                // command and layer.
                let now = now_ms();
                for sample in std::mem::take(&mut state.reads) {
                    match encoded_event(&self.shared.key, &sample.summary(now)) {
                        Ok(bytes) => Self::enqueue(&mut state, Job::Summary(bytes)),
                        Err(_) => state.storage_failed = true,
                    }
                }
                state.closing = true;
            }
        }
        self.shared.work.notify_all();
        let writer = self.writer.lock().take();
        let mut state = match writer {
            Some(writer) => {
                let joined = writer.join();
                let mut state = self.shared.state.lock();
                if joined.is_err() { state.storage_failed = true; }
                state.closed = true;
                self.shared.done.notify_all();
                state
            }
            None => self.shared.state.lock(),
        };
        while !state.closed { self.shared.done.wait(&mut state); }
        if state.storage_failed { Err(storage_error("write failure")) } else { Ok(()) }
    }
    fn wait_for(&self, ticket: u64) -> Result<()> {
        let mut state = self.shared.state.lock();
        while !state.storage_failed && (!state.loaded || state.completed < ticket) {
            self.shared.done.wait(&mut state);
        }
        if state.storage_failed { Err(storage_error("write failure")) } else { Ok(()) }
    }
    fn filtered_report(&self, filter: &DiagnosticsFilter, mut events: Vec<DiagnosticsEvent>, capture_until_ms: Option<i64>, mut truncated: bool) -> DiagnosticsReport {
        let oldest_available_ms = events.iter().map(|event| event.timestamp_ms).min();
        let thread = filter.thread_id.as_deref().map(|id| (self.token(id), self.is_exported_token(id).then_some(id)));
        events.retain(|event| filter.since_ms.is_none_or(|since| event.timestamp_ms >= since)
            && filter.until_ms.is_none_or(|until| event.timestamp_ms <= until)
            && filter.subsystem.is_none_or(|subsystem| event.subsystem == subsystem)
            && thread.as_ref().is_none_or(|(raw, exported)| event.thread_id.as_ref() == Some(raw) || exported.is_some_and(|token| event.thread_id.as_deref() == Some(token))));
        events.sort_by(|a,b| b.timestamp_ms.cmp(&a.timestamp_ms).then_with(|| a.request_id.cmp(&b.request_id)).then_with(|| a.attempt_number.cmp(&b.attempt_number)));
        let limit = filter.limit.unwrap_or(200) as usize;
        truncated |= events.len() > limit;
        events.truncate(limit);
        DiagnosticsReport { version: 1, events, capture_until_ms,
            retention: DiagnosticsRetention { max_age_ms: MAX_AGE_MS, max_bytes: SEGMENT_BYTES * SEGMENTS as u64 * 2,
                max_events: MAX_EVENTS as u32, oldest_available_ms }, truncated }
    }
}

fn encoded_event(key: &[u8; 32], event: &impl serde::Serialize) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(1024);
    bytes.extend_from_slice(b"{\"version\":1,\"event\":");
    let start = bytes.len();
    serde_json::to_writer(&mut bytes, event).map_err(storage_error)?;
    let mac = event_mac(key, &bytes[start..])?.finalize().into_bytes();
    bytes.extend_from_slice(b",\"mac\":\"");
    write!(&mut bytes, "{mac:x}").map_err(storage_error)?;
    bytes.extend_from_slice(b"\"}\n");
    Ok(bytes)
}

/// The only owner of the diagnostics files.
struct Writer {
    file: File,
    bytes: u64,
    summaries: RotatingLog,
    /// Appends up to this sequence are already in the last rewrite.
    persisted_through: u64,
}

impl Writer {
    fn run(shared: &Shared) {
        let mut writer = Self::load(shared);
        {
            let mut state = shared.state.lock();
            if writer.is_err() { state.storage_failed = true; }
            state.loaded = true;
        }
        shared.done.notify_all();
        let mut state = shared.state.lock();
        loop {
            #[cfg(test)]
            if let Some(gate) = state.gate.take() {
                drop(state);
                let _ = gate.recv();
                state = shared.state.lock();
                continue;
            }
            if state.completed == state.requested {
                if state.closing { break; }
                shared.work.wait(&mut state);
                continue;
            }
            // Take everything queued so far, in sequence order.
            let ticket = state.requested;
            let jobs = std::mem::take(&mut state.queue);
            state.queued_appends = 0;
            state.queued_bytes = 0;
            state.queued_summaries = 0;
            let rewrite = std::mem::take(&mut state.rewrite);
            let prune = std::mem::take(&mut state.prune);
            let failed = state.storage_failed;
            drop(state);
            // After a storage failure nothing more is written; requests still
            // complete so barriers return the (sticky) error.
            let result = match (&mut writer, failed) {
                (Ok(writer), false) => writer.process(shared, jobs, rewrite, prune),
                _ => Ok(()),
            };
            state = shared.state.lock();
            if result.is_err() { state.storage_failed = true; }
            state.completed = ticket;
            shared.done.notify_all();
        }
    }

    fn process(&mut self, shared: &Shared, jobs: VecDeque<Job>, rewrite: bool, prune: bool) -> Result<()> {
        // A spilled queue is replaced by the retained history: rewrite first,
        // then any append it already covers is skipped by sequence.
        if rewrite || prune { self.prune(shared, rewrite)?; }
        for job in jobs {
            match job {
                Job::Append { seq, bytes } => self.append(shared, seq, &bytes)?,
                Job::Summary(bytes) => self.summaries.write_all(&bytes).map_err(storage_error)?,
            }
        }
        Ok(())
    }

    /// Merges authenticated history into memory, older than anything recorded
    /// since open. Rewrites the files only when they hold something that must
    /// go: an expired, unauthenticated or unreadable line, more history than
    /// memory keeps, or a stale rewrite left by a stopped process.
    fn load(shared: &Shared) -> Result<Self> {
        let now = now_ms();
        let dir = &shared.dir;
        let key = &shared.key;
        let mut loaded = VecDeque::new();
        let mut dirty = false;
        // Bound reads even if a file was edited by another process. Unknown enum
        // values and extra fields fail closed; freeform stored IDs never escape.
        for n in (0..SEGMENTS).rev() {
            let file = match noli_platform::fs::open(dir.join(format!("events-{n}.jsonl"))) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(storage_error(error)),
            };
            dirty |= file.metadata().map_err(storage_error)?.len() > SEGMENT_BYTES;
            for line in BufReader::new(file.take(SEGMENT_BYTES)).split(b'\n') {
                let line = line.map_err(storage_error)?;
                match authenticated_event(key, &line, now)? {
                    Some(event) => loaded.push_back((event, line.len() + 1)),
                    None => dirty = true,
                }
                if loaded.len() > MAX_EVENTS { loaded.pop_front(); dirty = true; }
            }
        }
        dirty |= (0..SEGMENTS).any(|n| dir.join(format!("rewrite-{n}.jsonl")).exists());
        let file = private_file(&dir.join("events-0.jsonl"), true).map_err(storage_error)?;
        let bytes = file.metadata().map_err(storage_error)?.len();
        let summaries = RotatingLog::open(&dir.join("reads.log"), SEGMENT_BYTES, SEGMENTS).map_err(storage_error)?;
        {
            let mut state = shared.state.lock();
            let expiry = loaded.iter().map(|(event, _)| event.timestamp_ms.saturating_add(MAX_AGE_MS)).min();
            for (event, size) in loaded.into_iter().rev() {
                state.events.push_front(event);
                state.event_bytes.push_front(size);
                state.retained_bytes += size;
            }
            while state.events.len() > MAX_EVENTS || state.retained_bytes > SEGMENT_BYTES as usize * SEGMENTS {
                state.events.pop_front();
                state.retained_bytes -= state.event_bytes.pop_front().unwrap_or(0);
                dirty = true;
            }
            state.disk_expiry_ms = if dirty { Some(now) } else { [state.disk_expiry_ms, expiry].into_iter().flatten().min() };
        }
        let mut writer = Self { file, bytes, summaries, persisted_through: 0 };
        writer.prune(shared, false)?;
        Ok(writer)
    }

    fn append(&mut self, shared: &Shared, seq: u64, bytes: &[u8]) -> Result<()> {
        if seq <= self.persisted_through { return Ok(()); }
        if self.bytes + bytes.len() as u64 > SEGMENT_BYTES {
            for n in (1..SEGMENTS).rev() {
                let from = shared.dir.join(format!("events-{}.jsonl", n - 1));
                let to = shared.dir.join(format!("events-{n}.jsonl"));
                if from.exists() { fs::rename(from, to).map_err(storage_error)?; }
            }
            self.file = private_file(&shared.dir.join("events-0.jsonl"), false).map_err(storage_error)?;
            self.bytes = 0;
        }
        self.file.write_all(bytes).map_err(storage_error)?;
        self.bytes += bytes.len() as u64;
        Ok(())
    }

    /// Rewrites the files without expired events once the earliest one expires
    /// (or at once when `force`d by a spilled queue). Memory keeps every event,
    /// byte count and deadline until all fallible filesystem work finishes; a
    /// failed rewrite is sticky and never reads back as a healthy empty history.
    fn prune(&mut self, shared: &Shared, force: bool) -> Result<()> {
        let now = now_ms();
        let (retained, through) = {
            let state = shared.state.lock();
            if !force && state.disk_expiry_ms.is_none_or(|expiry| expiry > now) { return Ok(()); }
            let retained = state.events.iter().filter(|event| event.timestamp_ms > now.saturating_sub(MAX_AGE_MS)).cloned().collect::<Vec<_>>();
            // Every event recorded so far is in memory (or evicted); queued
            // appends up to here must not be written twice.
            (retained, state.next_seq - 1)
        };
        let dir = &shared.dir;
        let rewritten = (|| {
            for n in 0..SEGMENTS {
                match fs::remove_file(dir.join(format!("rewrite-{n}.jsonl"))) {
                    Ok(()) => {}, Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}, Err(e) => return Err(storage_error(e)),
                }
            }
            let mut file = private_file(&dir.join("rewrite-0.jsonl"), false).map_err(storage_error)?;
            let mut bytes = 0;
            for event in &retained {
                let encoded = encoded_event(&shared.key, event)?;
                if bytes + encoded.len() as u64 > SEGMENT_BYTES {
                    for n in (1..SEGMENTS).rev() {
                        let from = dir.join(format!("rewrite-{}.jsonl", n - 1));
                        if from.exists() { fs::rename(from, dir.join(format!("rewrite-{n}.jsonl"))).map_err(storage_error)?; }
                    }
                    file = private_file(&dir.join("rewrite-0.jsonl"), false).map_err(storage_error)?;
                    bytes = 0;
                }
                file.write_all(&encoded).map_err(storage_error)?;
                bytes += encoded.len() as u64;
            }
            for n in 0..SEGMENTS {
                let from = dir.join(format!("rewrite-{n}.jsonl"));
                let to = dir.join(format!("events-{n}.jsonl"));
                if from.exists() { fs::rename(from, to).map_err(storage_error)?; }
                else { match fs::remove_file(to) { Ok(()) => {}, Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}, Err(e) => return Err(storage_error(e)) } }
            }
            Ok((file, bytes))
        })();
        let (file, bytes) = match rewritten {
            Ok(rewritten) => rewritten,
            Err(error) => { shared.state.lock().storage_failed = true; return Err(error); }
        };
        self.file = file;
        self.bytes = bytes;
        self.persisted_through = through;
        let mut state = shared.state.lock();
        for _ in 0..state.events.len() {
            let Some(event) = state.events.pop_front() else { break; };
            let size = state.event_bytes.pop_front().unwrap_or(0);
            if event.timestamp_ms > now.saturating_sub(MAX_AGE_MS) {
                state.events.push_back(event);
                state.event_bytes.push_back(size);
            } else { state.retained_bytes -= size; }
        }
        state.disk_expiry_ms = state.events.iter().map(|event| event.timestamp_ms.saturating_add(MAX_AGE_MS)).min();
        Ok(())
    }
}

/// A stored line's event if it is current, authentic and carries only
/// authenticated identifiers; `None` for a line that must be dropped.
fn authenticated_event(key: &[u8; 32], line: &[u8], now: i64) -> Result<Option<DiagnosticsEvent>> {
    let Ok(stored) = serde_json::from_slice::<StoredEvent<DiagnosticsEvent>>(line) else {
        return Ok(None);
    };
    if stored.version != 1 {
        return Ok(None);
    }
    let Some(authentication) = digest_from_hex(&stored.mac) else {
        return Ok(None);
    };
    let canonical = serde_json::to_vec(&stored.event).map_err(storage_error)?;
    if event_mac(key, &canonical)?.verify_slice(&authentication).is_err() { return Ok(None); }
    let event = stored.event;
    if event.timestamp_ms < now.saturating_sub(MAX_AGE_MS) || event.timestamp_ms > now { return Ok(None); }
    if [&event.correlation_id, &event.thread_id, &event.request_id, &event.attempt_id, &event.binding_id, &event.upstream_response_id, &event.machine_id]
        .into_iter().any(|id| id.as_ref().is_some_and(|id| !authenticated_token(key, id))) { return Ok(None); }
    Ok(Some(event))
}
pub fn validate_filter(filter: &DiagnosticsFilter) -> Result<()> {
    if filter.limit.is_some_and(|limit| limit == 0 || limit as usize > MAX_EXPORT_EVENTS)
        || filter.since_ms.is_some_and(|since| since < 0)
        || filter.until_ms.is_some_and(|until| until < 0)
        || filter.since_ms.zip(filter.until_ms).is_some_and(|(since,until)| since > until)
        || filter.thread_id.as_ref().is_some_and(|id| id.len() > 4096) {
        return Err(DiagnosticsError::input("diagnostics.filter", "Invalid diagnostic filter or limit (1–1000)."));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
