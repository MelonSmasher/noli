//! Server-local PTYs. Blocking PTY operations never run on a Tokio worker.
//!
//! Input is numbered. A `terminal.write` may arrive up to
//! [`TERMINAL_INPUT_WINDOW`] sequences ahead (concurrent requests aren't
//! ordered end to end); it is held and applied strictly in order. Each frame
//! is followed to the PTY: admitted (`accepted`), all bytes written
//! (`delivered`) and its response complete (`settled`: output was quiet for
//! twice the measured echo latency after delivery, or [`SETTLE_CAP`]
//! passed). In raw mode, where the PTY's input queue can be counted, a
//! frame's response clock starts only once the program has read it: until
//! then it stays unsettled, at most [`UNREAD_CAP`] after delivery (#322).
//! Elsewhere (cooked mode, Windows, a queue the platform can't count)
//! settlement keeps delivery timing. Output carries an echo fence, the highest sequence delivered
//! before the read that produced it, and the PTY's real termios is
//! reported, so a client can judge local echo predictions against the
//! actual shell rather than a fixed timer.
//!
//! Every state change bumps the terminal's pulse, which wakes attached
//! streams; the bounded output ring is their only backlog.
use std::collections::{BTreeMap, HashMap, VecDeque, hash_map::RandomState};
use std::ffi::OsString;
use std::hash::{BuildHasher, Hash, Hasher};
use std::io::Read;
use std::io::Write;
#[cfg(unix)]
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use noli_ui_api::{
    SnapshotReason, TERMINAL_INPUT_WINDOW, TerminalDiscipline, TerminalInputState, TerminalOpened,
    TerminalOutput, TerminalWritten,
};
use parking_lot::{Condvar, Mutex};
#[cfg(unix)]
use portable_pty::{Child, CommandBuilder, MasterPty, native_pty_system};
use portable_pty::PtySize;
use tokio::sync::watch;

use crate::runtime::{Failure, Result};

const OUTPUT_LIMIT: usize = 1024 * 1024;
const TERMINAL_LIMIT: usize = 16;
const INPUT_LIMIT: usize = 64 * 1024;
const QUEUE_LIMIT: usize = 256 * 1024;
const RECENT_INPUTS: usize = 64;
/// A delivered frame settles at the latest this long after delivery.
const SETTLE_CAP: Duration = Duration::from_millis(64);
/// Frames delivered within this of when the newest settlement record was
/// opened share it (see `Input::pend`): they settle at most this late.
const SETTLE_BUCKET: Duration = Duration::from_millis(1);
/// Longest a delivered frame stays unsettled, read or not. Bounds how long
/// a guess about input nothing reads stays unjudged.
const UNREAD_CAP: Duration = Duration::from_secs(1);
/// How often the writer counts the PTY's unread input while a raw frame's
/// read is unknown.
const UNREAD_POLL: Duration = Duration::from_millis(4);
/// Settlement records kept. Records past [`UNREAD_CAP`] are settled before
/// a new one opens, so at most cap/bucket + 1 can be pending; one more
/// spare means the cap below is never what drops a deadline.
const PENDING_SETTLE: usize = (UNREAD_CAP.as_millis() / SETTLE_BUCKET.as_millis()) as usize + 2;
/// The shortest quiet window that settles a frame.
const QUIET_FLOOR: Duration = Duration::from_millis(2);
/// Echo latency assumed until one is measured.
const ECHO_SEED: Duration = Duration::from_millis(5);
/// A delivery without output for this long measures nothing.
const ECHO_PROBE_LIMIT: Duration = Duration::from_secs(1);
/// Unused terminals with no attached stream are closed after this.
const LEASE: Duration = Duration::from_secs(120);
/// How long closing a terminal waits, after the hangup, for its shell to
/// exit before killing it. The hangup alone doesn't end `&` jobs: they run
/// in their own process groups, and the shell forwards SIGHUP to them as it
/// exits. A shell killed before it gets that far leaves its jobs running.
/// On a loaded host the shell can take seconds to be scheduled: on bombus at
/// load 40-50, the 500 ms this used to be left a job running in 1-2 of 20
/// test runs. It only bounds a shell that ignores or delays SIGHUP: the wait
/// ends when the shell exits.
const HANGUP_GRACE: Duration = Duration::from_secs(5);
/// Cooked mode as `stty sane` sets it, reported until termios is read.
const COOKED: TerminalDiscipline = TerminalDiscipline {
    canonical: true,
    echo: true,
    echo_erase: true,
    erase: Some(0x7f),
};

struct Input {
    bytes: VecDeque<u8>,
    /// Highest sequence admitted in order.
    sequence: u64,
    fenced: u64,
    recent: VecDeque<(u64, u64)>,
    hash: RandomState,
    failed: bool,
    /// Frames admitted ahead of `sequence + 1`: sequence → (fingerprint, data).
    held: BTreeMap<u64, (u64, Vec<u8>)>,
    held_bytes: usize,
    /// Bytes ever queued and ever written (or discarded by an interrupt).
    enqueued: u64,
    written: u64,
    /// Applied frames not yet completely written: (sequence, `enqueued` after it).
    frames: VecDeque<(u64, u64)>,
    /// The interrupt frame whose delivery settles everything it fenced.
    interrupt: Option<u64>,
    delivered: u64,
    /// `delivered`, published to the output reader after the write returned.
    published: Arc<AtomicU64>,
    /// Delivered frames not yet settled, oldest first.
    pending_settle: VecDeque<Pending>,
    /// Whether the writer can count the PTY's unread input
    /// ([`UnreadProbe`]): raw frames then wait to be read.
    probed: bool,
    /// Counts of the unread input taken (diagnostics; the polling budget).
    counts: u64,
    settled: u64,
    muted: u64,
    /// The last termios read.
    discipline: TerminalDiscipline,
    echo_latency: Duration,
    /// The latest echoing delivery still waiting for output read after it.
    echo_probe: Option<(u64, Instant)>,
    last_output_at: Option<Instant>,
}

/// A settlement record: delivered frames that settle together.
#[derive(Debug, Clone, Copy)]
struct Pending {
    /// The newest sequence in the record.
    sequence: u64,
    /// Where its bytes end in the input stream (`Input::enqueued` after it).
    end: u64,
    /// Its delivery time.
    at: Instant,
    /// When the record was opened.
    opened: Instant,
    consumed: Consumed,
}

/// Whether the program has read a settlement record's bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Consumed {
    /// Raw and not counted yet: it waits for the writer's next count.
    Unasked,
    /// Counted still in the PTY's input queue.
    Unread,
    /// Counted read at this time, or later: the response clock starts here.
    Read(Instant),
    /// Can't be told (cooked mode, no probe, a queue the platform can't
    /// count): settles by delivery timing.
    Untold,
}

/// What a count of the PTY's input queue says about the bytes written to it.
// Windows has no probe: only tests build the counted variants there.
#[cfg_attr(windows, allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Queue {
    /// Exactly this many written bytes are still unread.
    Exact(u64),
    /// At least this many are; more may still be on their way to the
    /// program (Linux's flip buffer, not counted while input is waiting).
    AtLeast(u64),
    /// The count can't be trusted.
    Unknown,
}

/// Counts the PTY's unread input. Owned and run by the writer thread.
type UnreadProbe = Box<dyn FnMut() -> Queue + Send>;

impl Default for Input {
    fn default() -> Self {
        Self {
            bytes: VecDeque::new(),
            sequence: 0,
            fenced: 0,
            recent: VecDeque::new(),
            hash: RandomState::new(),
            failed: false,
            held: BTreeMap::new(),
            held_bytes: 0,
            enqueued: 0,
            written: 0,
            frames: VecDeque::new(),
            interrupt: None,
            delivered: 0,
            published: Arc::new(AtomicU64::new(0)),
            pending_settle: VecDeque::new(),
            probed: false,
            counts: 0,
            settled: 0,
            muted: 0,
            discipline: COOKED,
            echo_latency: ECHO_SEED,
            echo_probe: None,
            last_output_at: None,
        }
    }
}

impl Input {
    fn accept(&mut self, sequence: u64, data: &[u8], interrupt: bool, now: Instant) -> Result<TerminalWritten> {
        if sequence == 0 { return Err(Failure::conflict("terminal.sequence", "Input sequence starts at one.")); }
        let mut hash = self.hash.build_hasher();
        interrupt.hash(&mut hash);
        data.hash(&mut hash);
        let fingerprint = hash.finish();
        if sequence <= self.sequence {
            if self.recent.iter().any(|entry| *entry == (sequence, fingerprint)) || sequence <= self.fenced {
                return Ok(TerminalWritten { sequence: self.sequence });
            }
            return Err(Failure::conflict("terminal.sequence", "Input sequence is stale or does not match the accepted input."));
        }
        let gap = sequence - self.sequence;
        // An interrupt may also skip every write in the window.
        let window = if interrupt { TERMINAL_INPUT_WINDOW + 1 } else { TERMINAL_INPUT_WINDOW };
        if gap > window {
            return Err(Failure::conflict("terminal.sequence", "Input is too far ahead of the admitted terminal sequence."));
        }
        if !interrupt && let Some((held, _)) = self.held.get(&sequence) {
            if *held == fingerprint { return Ok(TerminalWritten { sequence: self.sequence }); }
            return Err(Failure::conflict("terminal.sequence", "Input sequence does not match the held input."));
        }
        if self.failed { return Err(Failure::conflict("terminal.input_failed", "The PTY input stream has failed.")); }
        if interrupt {
            // Undelivered bytes are dropped from both totals' difference, so
            // later frames still end where the writer will count them.
            self.bytes.clear();
            self.held.clear();
            self.held_bytes = 0;
            self.frames.clear();
            self.written = self.enqueued;
            self.fenced = sequence - 1;
            self.interrupt = Some(sequence);
            self.apply(sequence, fingerprint, &[3], now);
            return Ok(TerminalWritten { sequence });
        }
        // Held frames can't drain until their predecessor arrives, so they
        // may only use the queue minus one maximum frame: the next
        // contiguous frame always fits once the PTY has drained `bytes`.
        // Total memory stays bounded by QUEUE_LIMIT either way.
        let limit = if gap > 1 { QUEUE_LIMIT - INPUT_LIMIT } else { QUEUE_LIMIT };
        if self.bytes.len() + self.held_bytes + data.len() > limit {
            return Err(Failure::conflict("terminal.backpressure", "Terminal input queue is full; retry the same sequence after draining."));
        }
        if gap > 1 {
            self.held.insert(sequence, (fingerprint, data.to_vec()));
            self.held_bytes += data.len();
            return Ok(TerminalWritten { sequence: self.sequence });
        }
        self.apply(sequence, fingerprint, data, now);
        while let Some((fingerprint, data)) = self.held.remove(&(self.sequence + 1)) {
            self.held_bytes -= data.len();
            self.apply(self.sequence + 1, fingerprint, &data, now);
        }
        Ok(TerminalWritten { sequence: self.sequence })
    }

    /// Queues an admitted frame for the writer.
    fn apply(&mut self, sequence: u64, fingerprint: u64, data: &[u8], now: Instant) {
        self.bytes.extend(data);
        self.enqueued += data.len() as u64;
        self.frames.push_back((sequence, self.enqueued));
        self.sequence = sequence;
        self.recent.push_back((sequence, fingerprint));
        if self.recent.len() > RECENT_INPUTS { self.recent.pop_front(); }
        // Nothing to write: delivered once the frames before it are.
        if data.is_empty() { self.retire(now, &mut || None); }
    }

    /// The writer wrote `count` bytes from the front of the queue. Returns
    /// whether a frame was thereby delivered. `sample` reads termios.
    fn wrote(&mut self, count: usize, now: Instant, sample: &mut dyn FnMut() -> Option<TerminalDiscipline>) -> bool {
        self.bytes.drain(..count);
        self.written += count as u64;
        self.retire(now, sample)
    }

    /// Marks every completely written frame delivered. `self.discipline`
    /// is the last termios read before the write (the writer reads it just
    /// before writing); `sample` reads it again after.
    fn retire(&mut self, now: Instant, sample: &mut dyn FnMut() -> Option<TerminalDiscipline>) -> bool {
        self.expire(now);
        let mut any = false;
        let mut hidden = false;
        while let Some(&(sequence, end)) = self.frames.front() {
            if end > self.written { break; }
            self.frames.pop_front();
            // Publish first: the fence is what a read can rely on.
            self.delivered = sequence;
            self.published.store(sequence, Ordering::Release);
            if !any {
                let before = self.discipline;
                if let Some(discipline) = sample() { self.discipline = discipline; }
                // Only a canonical no-echo PTY (a password prompt) echoes
                // nothing; raw-mode programs draw their own echo. The
                // program may switch modes in response to the input (`read`,
                // then `stty echo`) before the second read, so a frame is
                // muted when either read says nothing would echo it.
                hidden = [before, self.discipline].iter().any(|d| d.canonical && !d.echo);
            }
            any = true;
            self.pend(sequence, end, now);
            if hidden {
                self.muted = sequence;
            } else {
                self.echo_probe = Some((sequence, now));
            }
            if self.interrupt == Some(sequence) {
                self.interrupt = None;
                let fenced = self.fenced;
                self.settled = self.settled.max(fenced);
                self.pending_settle.retain(|pending| pending.sequence > fenced);
            }
        }
        // Unreachable with a monotonic clock (see PENDING_SETTLE). If it is
        // ever hit, the oldest record keeps its exact obligation and the
        // second oldest folds into the third: those frames settle late
        // (the third's deadline), never early, and no deadline is dropped
        // for the oldest.
        while self.pending_settle.len() > PENDING_SETTLE {
            if let Some(folded) = self.pending_settle.remove(1)
                && let Some(next) = self.pending_settle.get_mut(1)
            {
                next.sequence = next.sequence.max(folded.sequence);
                next.end = next.end.max(folded.end);
                if folded.consumed != Consumed::Untold { next.consumed = Consumed::Unasked; }
            }
        }
        any
    }

    /// Output was read. `fence` is what the reader saw delivered before the read.
    fn observe_output(&mut self, fence: u64, now: Instant) {
        self.last_output_at = Some(now);
        if let Some((sequence, at)) = self.echo_probe
            && fence >= sequence
        {
            self.echo_probe = None;
            let sample = now.saturating_duration_since(at);
            if sample <= ECHO_PROBE_LIMIT {
                self.echo_latency = (self.echo_latency * 3 + sample.min(SETTLE_CAP)) / 4;
            }
        }
    }

    /// Queues a delivered frame for settlement. Frames delivered within
    /// [`SETTLE_BUCKET`] of when the newest record was opened join it; the
    /// record keeps the newest sequence and its delivery time, so none
    /// settles early and the older ones settle at most one bucket late. The
    /// bucket is anchored where it opened, so steady input can't keep moving
    /// it. New bytes in a record make its read unknown again.
    fn pend(&mut self, sequence: u64, end: u64, now: Instant) {
        let consumed = if self.probed && !self.discipline.canonical { Consumed::Unasked } else { Consumed::Untold };
        match self.pending_settle.back_mut() {
            Some(last) if now.saturating_duration_since(last.opened) < SETTLE_BUCKET => {
                last.sequence = sequence;
                last.end = end;
                // Callers' clocks are read on different threads; never move
                // a deadline earlier.
                last.at = last.at.max(now);
                if !(last.consumed == Consumed::Untold && consumed == Consumed::Untold) {
                    last.consumed = Consumed::Unasked;
                }
            }
            _ => self.pending_settle.push_back(Pending { sequence, end, at: now, opened: now, consumed }),
        }
    }

    /// Whether a delivered frame waits for the writer to count the PTY's
    /// unread input. False at rest: the writer then sleeps until input.
    fn wants_count(&self) -> bool {
        self.probed && self.pending_settle.iter().any(|pending| matches!(pending.consumed, Consumed::Unasked | Consumed::Unread))
    }

    /// Applies a count of the PTY's input queue taken when `written` bytes
    /// had been written, to every record whose read is unknown. Returns
    /// whether any changed. In cooked mode the count says nothing about
    /// partial lines, and the kernel echoed the bytes as they arrived: those
    /// records fall back to delivery timing.
    fn observe_queue(&mut self, written: u64, queue: Queue, now: Instant) -> bool {
        let queue = if self.discipline.canonical { None } else { Some(queue) };
        let mut changed = false;
        let mut waited_through = None;
        for pending in self.pending_settle.iter_mut() {
            let next = match (pending.consumed, queue) {
                (Consumed::Read(_) | Consumed::Untold, _) => continue,
                (_, None) => Consumed::Untold,
                // Read by the program, or still in its queue.
                (consumed, Some(Queue::Exact(unread))) => {
                    if pending.end <= written.saturating_sub(unread) {
                        if consumed == Consumed::Unread { waited_through = Some(pending.sequence); }
                        Consumed::Read(now)
                    } else {
                        Consumed::Unread
                    }
                }
                // Only "still unread" can be told; the rest stays unknown.
                (consumed, Some(Queue::AtLeast(unread))) => {
                    if pending.end > written.saturating_sub(unread) { Consumed::Unread } else { consumed }
                }
                // A frame never seen unread can't be told; one seen unread
                // keeps waiting, at most until UNREAD_CAP.
                (Consumed::Unasked, Some(Queue::Unknown)) => Consumed::Untold,
                (consumed, Some(Queue::Unknown)) => consumed,
            };
            if next != pending.consumed {
                pending.consumed = next;
                changed = true;
            }
        }
        // Echo latency counts from the read: time spent unread is the
        // host's load, not the program's response.
        if let Some(through) = waited_through
            && let Some((sequence, at)) = self.echo_probe
            && sequence <= through
        {
            self.echo_probe = Some((sequence, at.max(now)));
        }
        changed
    }

    /// Whether the oldest record settles at `now` (`Ok`), or when it could
    /// (`Err`); `None` with nothing pending. Its response clock starts when
    /// the program read it, or at delivery when that can't be told. `quiet`
    /// is the quiet output that settles it before its cap, or `None` to
    /// apply the caps alone.
    fn front_due(&self, now: Instant, quiet: Option<Duration>) -> Option<std::result::Result<(), Instant>> {
        let pending = self.pending_settle.front()?;
        let hard = pending.at + UNREAD_CAP;
        if now >= hard { return Some(Ok(())); }
        let start = match pending.consumed {
            // The writer wakes the stream when it counts it read.
            Consumed::Unasked | Consumed::Unread => return Some(Err(hard)),
            Consumed::Read(at) => at.max(pending.at),
            Consumed::Untold => pending.at,
        };
        let cap = (start + SETTLE_CAP).min(hard);
        if now >= cap { return Some(Ok(())); }
        let Some(quiet) = quiet else { return Some(Err(cap)) };
        let silent = self.last_output_at.is_none_or(|out| now.saturating_duration_since(out) >= quiet);
        if now.saturating_duration_since(start) >= quiet && silent { return Some(Ok(())); }
        let quiet_at = self.last_output_at.map_or(start, |out| out.max(start)) + quiet;
        Some(Err(quiet_at.min(cap)))
    }

    fn settle_front(&mut self) {
        if let Some(pending) = self.pending_settle.pop_front() {
            self.settled = self.settled.max(pending.sequence);
        }
    }

    /// Settles frames past their cap, whether or not a stream asks: polling
    /// clients and streams without credit never call `settle`.
    fn expire(&mut self, now: Instant) {
        while let Some(Ok(())) = self.front_due(now, None) {
            self.settle_front();
        }
    }

    /// Settles delivered frames whose response is complete, and returns
    /// when the next one could settle.
    fn settle(&mut self, now: Instant) -> Option<Instant> {
        let quiet = (self.echo_latency * 2).clamp(QUIET_FLOOR, SETTLE_CAP);
        // Oldest first: a later delivery can't qualify before an earlier one.
        loop {
            match self.front_due(now, Some(quiet))? {
                Ok(()) => self.settle_front(),
                Err(at) => return Some(at),
            }
        }
    }
}

/// Counts the PTY's unread input once, off the input lock, and applies the
/// count. Returns whether a settlement record changed (the caller wakes
/// streams). A count raced by an interrupt (which drops written bytes) is
/// discarded.
fn count_unread(state: &Mutex<Input>, probe: &mut UnreadProbe) -> bool {
    let written = state.lock().written;
    let queue = probe();
    let mut input = state.lock();
    input.counts += 1;
    input.written == written && input.observe_queue(written, queue, Instant::now())
}

/// The writer thread's step while it has nothing to write. Settles records
/// past their caps first: no stream may ask (none attached, or one without
/// credit), and a frame must not wait past [`UNREAD_CAP`] or keep the count
/// going. Then, while a raw frame's read is unknown, counts the unread input
/// and waits at most [`UNREAD_POLL`]; otherwise sleeps until input or
/// shutdown. Returns when the caller should look at the queue again.
fn writer_idle(
    gate: &InputGate,
    mut queue: parking_lot::MutexGuard<'_, Input>,
    unread: &mut Option<UnreadProbe>,
    pulse: &watch::Sender<u64>,
    closed: &AtomicBool,
) {
    let settled = queue.settled;
    queue.expire(Instant::now());
    if queue.settled != settled {
        // Streams waiting on the pulse report the settlement.
        drop(queue);
        bump(pulse);
        return;
    }
    if let Some(probe) = unread.as_mut()
        && queue.wants_count()
    {
        drop(queue);
        if count_unread(&gate.state, probe) { bump(pulse); }
        let mut queue = gate.state.lock();
        if queue.bytes.is_empty() && queue.wants_count() && !closed.load(Ordering::Acquire) {
            gate.wake.wait_for(&mut queue, UNREAD_POLL);
        }
        return;
    }
    gate.wake.wait(&mut queue);
}

/// Reads the PTY's line discipline.
#[cfg(unix)]
fn discipline_of(fd: impl AsFd) -> Option<TerminalDiscipline> {
    use nix::sys::termios::{LocalFlags, SpecialCharacterIndices, tcgetattr};
    let termios = tcgetattr(fd).ok()?;
    let erase = termios.control_chars[SpecialCharacterIndices::VERASE as usize];
    Some(TerminalDiscipline {
        canonical: termios.local_flags.contains(LocalFlags::ICANON),
        echo: termios.local_flags.contains(LocalFlags::ECHO),
        echo_erase: termios.local_flags.contains(LocalFlags::ECHOE),
        erase: (erase != nix::libc::_POSIX_VDISABLE).then_some(erase),
    })
}

/// Windows consoles have no termios: input is always delivered as typed, and
/// the last known (cooked) discipline stands.
#[cfg(windows)]
fn discipline_of<T>(_handle: T) -> Option<TerminalDiscipline> {
    None
}

/// The PTY, the shell and this side's ends of the terminal: portable-pty on
/// Unix; a ConPTY whose shell runs in a Job Object on Windows.
#[cfg(unix)]
type Master = Box<dyn MasterPty + Send>;
#[cfg(windows)]
type Master = noli_platform::pty::PseudoConsole;
#[cfg(unix)]
type Shell = Box<dyn Child + Send + Sync>;
#[cfg(windows)]
type Shell = noli_platform::pty::ConsoleProcess;
#[cfg(unix)]
type PtyIo = filedescriptor::FileDescriptor;
#[cfg(windows)]
type PtyIo = std::fs::File;

/// A shell started on a new PTY, before its threads are.
struct Started {
    cwd: PathBuf,
    master: Master,
    child: Shell,
    reader: PtyIo,
    writer: PtyIo,
    shell_mark: Option<String>,
    mark_file: Option<PathBuf>,
    /// Counts the slave's unread input; `None` where it can't (Windows).
    unread: Option<UnreadProbe>,
}

#[cfg(unix)]
fn start_shell(cwd: &Path, path: Option<&OsString>, size: PtySize, prepared: Option<crate::shell_integration::Prepared>) -> Result<Started> {
    let cwd = std::fs::canonicalize(cwd).map_err(failure)?;
    let pair = native_pty_system().openpty(size).map_err(failure)?;
    let integrated = prepared.as_ref().and_then(|prepared| Some((crate::shell_integration::command(prepared)?, prepared.mark.clone())));
    let (mut command, shell_mark) = match integrated {
        Some((command, mark)) => (command, Some(mark)),
        None => {
            let shell = noli_host::login_shell().ok_or_else(|| Failure::input("terminal.shell", "No executable account login shell was found."))?;
            let mut command = CommandBuilder::new(shell);
            command.arg("-l");
            (command, None)
        }
    };
    let mark_file = prepared.map(|prepared| prepared.file);
    command.cwd(&cwd);
    command.env("TERM", "xterm-256color");
    if let Some(path) = path { command.env("PATH", path); }
    let source_fd = pair.master.as_raw_fd().ok_or_else(|| Failure::internal("terminal.fd", "PTY has no Unix descriptor."))?;
    let reader = filedescriptor::FileDescriptor::dup(&PtyFd(source_fd)).map_err(failure)?;
    let mut writer = filedescriptor::FileDescriptor::dup(&reader).map_err(failure)?;
    writer.set_non_blocking(true).map_err(failure)?;
    let child = pair.slave.spawn_command(command).map_err(failure)?;
    drop(pair.slave);
    let unread = pair.master.tty_name().map(unread_probe);
    Ok(Started { cwd, master: pair.master, child, reader, writer, shell_mark, mark_file, unread })
}

/// Windows accounts have no login shell, so there is no shell integration:
/// the shell is PowerShell (7, else Windows PowerShell) or `cmd.exe`, found
/// on the terminal's `PATH`.
#[cfg(windows)]
fn start_shell(cwd: &Path, path: Option<&OsString>, size: PtySize, prepared: Option<crate::shell_integration::Prepared>) -> Result<Started> {
    use std::ffi::OsStr;
    if let Some(prepared) = prepared { let _ = std::fs::remove_file(prepared.file); }
    // Not canonicalised: that gives a `\\?\` path, which `cmd.exe` refuses as
    // its working directory and which no longer matches the workspace path
    // the terminal protects.
    let cwd = std::path::absolute(cwd).map_err(failure)?;
    let search = path.cloned().or_else(|| std::env::var_os("PATH"));
    let shell = noli_platform::pty::default_shell(search.as_deref())
        .ok_or_else(|| Failure::input("terminal.shell", "No PowerShell or command prompt was found."))?;
    let powershell = shell.file_stem().is_some_and(|stem| stem.eq_ignore_ascii_case("pwsh") || stem.eq_ignore_ascii_case("powershell"));
    let args: &[&OsStr] = if powershell { &[OsStr::new("-NoLogo")] } else { &[] };
    let mut env = vec![(OsStr::new("TERM"), OsStr::new("xterm-256color"))];
    if let Some(path) = path { env.push((OsStr::new("PATH"), path.as_os_str())); }
    let (master, writer, reader) = noli_platform::pty::open(size.cols, size.rows).map_err(failure)?;
    let child = master.spawn(&shell, args, &cwd, &env).map_err(failure)?;
    // ConPTY input has no countable queue: settlement keeps delivery timing.
    Ok(Started { cwd, master, child, reader, writer, shell_mark: None, mark_file: None, unread: None })
}

/// Counts the input the slave's program hasn't read. The slave is opened
/// (`O_NOCTTY`, nonblocking, so it never becomes a controlling terminal)
/// at the first count and kept by the writer thread, which drops it when
/// the shell exits or the terminal stops; the reader doesn't rely on the
/// slave closing to see the end (it watches the child's exit).
///
/// - Linux: a write to the master lands in the slave's flip buffer, which a
///   kernel worker moves to the line discipline later; `FIONREAD` counts
///   only the line discipline's buffer. `poll` on the slave flushes that
///   work first when the buffer has nothing readable (`n_tty_poll`), so a
///   poll that finds nothing readable makes the count exact. When it finds
///   something readable it doesn't flush, and the count is a lower bound.
/// - macOS: a master write reaches the line discipline synchronously, and
///   `FIONREAD` is exact, except that in raw mode with `VTIME` 0 it reports
///   0 below `VMIN` (XNU `ttnread`): that case can't be counted.
/// - Elsewhere it can't be counted.
#[cfg(unix)]
fn unread_probe(slave: PathBuf) -> UnreadProbe {
    use std::os::unix::fs::OpenOptionsExt;
    let mut opened: Option<std::fs::File> = None;
    Box::new(move || {
        if opened.is_none() {
            opened = std::fs::OpenOptions::new().read(true)
                .custom_flags(nix::libc::O_NOCTTY | nix::libc::O_NONBLOCK).open(&slave).ok();
        }
        opened.as_ref().map_or(Queue::Unknown, count_queue)
    })
}

#[cfg(target_os = "linux")]
fn count_queue(slave: &std::fs::File) -> Queue {
    let fd = std::os::fd::AsRawFd::as_raw_fd(slave);
    let mut poll = [filedescriptor::pollfd { fd, events: filedescriptor::POLLIN, revents: 0 }];
    let Ok(_) = filedescriptor::poll(&mut poll, Some(Duration::ZERO)) else { return Queue::Unknown };
    let readable = poll[0].revents & filedescriptor::POLLIN != 0;
    match rustix::io::ioctl_fionread(slave) {
        Ok(unread) if readable => Queue::AtLeast(unread),
        Ok(unread) => Queue::Exact(unread),
        Err(_) => Queue::Unknown,
    }
}

#[cfg(target_os = "macos")]
fn count_queue(slave: &std::fs::File) -> Queue {
    use nix::sys::termios::{LocalFlags, SpecialCharacterIndices, tcgetattr};
    let Ok(termios) = tcgetattr(slave) else { return Queue::Unknown };
    let raw = !termios.local_flags.contains(LocalFlags::ICANON);
    let vmin = termios.control_chars[SpecialCharacterIndices::VMIN as usize];
    let vtime = termios.control_chars[SpecialCharacterIndices::VTIME as usize];
    if raw && vtime == 0 && vmin > 1 { return Queue::Unknown; }
    rustix::io::ioctl_fionread(slave).map_or(Queue::Unknown, Queue::Exact)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn count_queue(_slave: &std::fs::File) -> Queue {
    Queue::Unknown
}

fn bump(pulse: &watch::Sender<u64>) {
    pulse.send_modify(|v| *v = v.wrapping_add(1));
}

// Borrowed only during safe duplication; the MasterPty owns the source fd.
#[cfg(unix)]
struct PtyFd(i32);
#[cfg(unix)]
impl std::os::fd::AsRawFd for PtyFd {
    fn as_raw_fd(&self) -> i32 { self.0 }
}

pub(crate) struct Terminals {
    state: Mutex<Registry>,
    /// Where the shell-integration scripts live (`<data_dir>/shell-integration`).
    integration: PathBuf,
    /// Whether [`shell_integration::install`] succeeded, once per process.
    installed: std::sync::OnceLock<bool>,
    /// [`HANGUP_GRACE`]; tests set their own, so they don't depend on how
    /// fast the host runs a shell.
    hangup_grace: Duration,
}
#[derive(Default)]
struct Registry {
    stopped: bool,
    /// Slots `open` reserved while it spawns without the lock.
    opening: usize,
    entries: HashMap<String, Arc<Terminal>>,
    /// Removed from `entries`, still stopping: they keep protecting their cwd.
    closing: Vec<Arc<Terminal>>,
}
/// Terminals removed from the registry whose shells have not been stopped.
/// [`Terminals::stop_closing`] stops them without holding the registry lock.
#[must_use]
pub(crate) struct Closing(Vec<Arc<Terminal>>);
/// The input queue and the writer's wakeup.
#[derive(Default)]
struct InputGate {
    state: Mutex<Input>,
    wake: Condvar,
}
struct Terminal {
    thread_id: String,
    cwd: PathBuf,
    master: Arc<Mutex<Option<Master>>>,
    input: Arc<InputGate>,
    io: Arc<Mutex<Option<PtyIo>>>,
    child: Arc<Mutex<Shell>>,
    output: Arc<Mutex<Output>>,
    /// Notified, with `output` locked, when the shell's exit is recorded.
    exit_wake: Arc<Condvar>,
    /// How long [`Self::stop`] waits for the shell: [`HANGUP_GRACE`].
    hangup_grace: Duration,
    closed: Arc<AtomicBool>,
    last_used: Mutex<Instant>,
    /// Streams attached; an attached terminal is never reaped.
    attached: AtomicUsize,
    /// Bumped on output, input progress, exit and close.
    pulse: watch::Sender<u64>,
    waiter: Mutex<Option<std::thread::JoinHandle<bool>>>,
    writer: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// The shell-integration secret file, if the shell never read (and removed) it.
    mark_file: Option<PathBuf>,
}

#[derive(Default)]
struct Output {
    bytes: VecDeque<u8>,
    offset: u64,
    pending: Vec<u8>,
    /// Runs of appends with the same echo fence and line discipline.
    marks: VecDeque<Mark>,
    eof: bool,
    exited: bool,
}

/// Where a run of output ends, what input was delivered before it was read,
/// and the PTY's line discipline right after it was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mark {
    end: u64,
    fence: u64,
    discipline: TerminalDiscipline,
}

/// What [`Output::read_from`] found after a cursor.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Chunk {
    /// Nothing new.
    Empty,
    /// Output ending at `end`, with the echo fence of its last byte. All of
    /// it was read under `discipline`.
    Output { end: u64, data: String, fence: u64, discipline: TerminalDiscipline },
    /// The cursor can't be continued: everything retained, ending at `end`.
    Reset { reason: SnapshotReason, end: u64, data: String },
}

fn continuation(byte: u8) -> bool {
    byte & 0xc0 == 0x80
}

impl Output {
    /// Appends what one read returned. `fence` is the input sequence
    /// delivered before the read, `discipline` the termios read after it:
    /// a program changes termios before printing what follows, so it is
    /// never older than these bytes. Returns whether decoded output grew.
    fn append(&mut self, bytes: &[u8], eof: bool, fence: u64, discipline: TerminalDiscipline) -> bool {
        let previous_len = self.bytes.len();
        self.pending.extend_from_slice(bytes);
        let mut consumed = 0;
        while consumed < self.pending.len() {
            match std::str::from_utf8(&self.pending[consumed..]) {
                Ok(_) => { self.bytes.extend(&self.pending[consumed..]); consumed = self.pending.len(); }
                Err(error) => {
                    let valid = error.valid_up_to();
                    self.bytes.extend(&self.pending[consumed..consumed + valid]);
                    consumed += valid;
                    match error.error_len() {
                        Some(len) => { self.bytes.extend("\u{fffd}".as_bytes()); consumed += len; }
                        None if eof => { self.bytes.extend("\u{fffd}".as_bytes()); consumed = self.pending.len(); }
                        None => break,
                    }
                }
            }
        }
        // At most three incomplete UTF-8 bytes remain between reads.
        self.pending.drain(..consumed);
        let grown = self.bytes.len() - previous_len;
        self.offset += grown as u64;
        if grown > 0 {
            match self.marks.back_mut() {
                Some(mark) if mark.fence == fence && mark.discipline == discipline => mark.end = self.offset,
                _ => self.marks.push_back(Mark { end: self.offset, fence, discipline }),
            }
        }
        if self.bytes.len() > OUTPUT_LIMIT {
            let excess = self.bytes.len() - OUTPUT_LIMIT;
            self.bytes.drain(..excess);
        }
        while self.bytes.front().is_some_and(|b| continuation(*b)) { self.bytes.pop_front(); }
        let start = self.start();
        while self.marks.front().is_some_and(|mark| mark.end <= start) { self.marks.pop_front(); }
        self.eof |= eof;
        grown > 0
    }
    fn start(&self) -> u64 {
        self.offset - self.bytes.len() as u64
    }
    /// Index of the first retained byte after `after` (`after` within the ring).
    fn skip(&self, after: u64) -> usize {
        let mut skip = after.saturating_sub(self.start()) as usize;
        // A caller-supplied cursor in the middle of a code point advances to
        // the next boundary. Cursors returned by this API always are boundaries.
        while self.bytes.get(skip).is_some_and(|b| continuation(*b)) { skip += 1; }
        skip
    }
    fn text(&self, from: usize, to: usize) -> Result<String> {
        String::from_utf8(self.bytes.range(from..to).copied().collect()).map_err(failure)
    }
    fn read(&self, after: u64) -> Result<TerminalOutput> {
        if after > self.offset {
            return Err(Failure::input("terminal.cursor", "The output cursor is ahead of the terminal."));
        }
        let data = self.text(self.skip(after), self.bytes.len())?;
        Ok(TerminalOutput { data, offset: self.offset, exited: self.exited && self.eof, input_sequence: 0 })
    }
    /// At most `max` bytes (whole code points, at least one) after `after`,
    /// all read under one line discipline: a change splits the output.
    /// No cursor, a pruned one or one ahead of the output resets.
    fn read_from(&self, after: Option<u64>, max: usize) -> Result<Chunk> {
        let reason = match after {
            None => Some(SnapshotReason::Initial),
            Some(after) if after < self.start() => Some(SnapshotReason::Pruned),
            Some(after) if after > self.offset => Some(SnapshotReason::Ahead),
            Some(_) => None,
        };
        if let Some(reason) = reason {
            return Ok(Chunk::Reset { reason, end: self.offset, data: self.text(0, self.bytes.len())? });
        }
        let from = self.skip(after.unwrap_or_default());
        let len = self.bytes.len();
        if from >= len { return Ok(Chunk::Empty); }
        let start = self.start();
        // The run of marks sharing the first byte's discipline. Mark ends are
        // code-point boundaries (only whole code points are appended).
        let first = self.marks.partition_point(|mark| mark.end <= start + from as u64);
        let discipline = self.marks.get(first).map_or(COOKED, |mark| mark.discipline);
        let run_end = self.marks.iter().skip(first)
            .take_while(|mark| mark.discipline == discipline)
            .last()
            .map_or(len, |mark| (mark.end - start) as usize);
        let mut to = run_end.min(from.saturating_add(max.max(1)));
        while to > from && self.bytes.get(to).is_some_and(|b| continuation(*b)) { to -= 1; }
        if to == from {
            to += 1;
            while self.bytes.get(to).is_some_and(|b| continuation(*b)) { to += 1; }
        }
        let end = start + to as u64;
        let mark = self.marks.partition_point(|mark| mark.end < end);
        let fence = self.marks.get(mark).map_or(0, |mark| mark.fence);
        Ok(Chunk::Output { end, data: self.text(from, to)?, fence, discipline })
    }
}

/// A stream's hold on a terminal: while any exist, the lease never expires.
pub(crate) struct Attachment {
    terminal: Arc<Terminal>,
}

/// Input progress as a stream reports it. Its `discipline` is the last one
/// recorded; a stream reads the current one with [`Attachment::discipline`]
/// after reading output, so it is never older than that output.
pub(crate) struct InputReport {
    pub state: TerminalInputState,
    /// When a delivered frame could settle next.
    pub deadline: Option<Instant>,
    /// The output offset when `state` was taken: `state` describes output
    /// through it.
    pub through: u64,
}

impl Attachment {
    /// Changes after this call wake the receiver.
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.terminal.pulse.subscribe()
    }
    /// The terminal was closed (not a natural exit).
    pub(crate) fn closed(&self) -> bool {
        self.terminal.closed.load(Ordering::Acquire)
    }
    pub(crate) fn read_from(&self, after: Option<u64>, max: usize) -> Result<Chunk> {
        self.terminal.output.lock().read_from(after, max)
    }
    pub(crate) fn input_state(&self, now: Instant) -> InputReport {
        let mut input = self.terminal.input.state.lock();
        let deadline = input.settle(now);
        let state = TerminalInputState {
            accepted: input.sequence,
            delivered: input.delivered,
            settled: input.settled,
            muted: input.muted,
            discipline: input.discipline,
        };
        drop(input);
        let through = self.terminal.output.lock().offset;
        InputReport { state, deadline, through }
    }
    /// The PTY's line discipline now, read with tcgetattr (the last known
    /// one if the PTY is gone).
    pub(crate) fn discipline(&self) -> TerminalDiscipline {
        let mut input = self.terminal.input.state.lock();
        if let Some(fd) = self.terminal.io.lock().as_ref()
            && let Some(discipline) = discipline_of(fd)
        {
            input.discipline = discipline;
        }
        input.discipline
    }
    /// The shell exited and its output ends at `offset`.
    pub(crate) fn exited_and_drained(&self, offset: u64) -> bool {
        let output = self.terminal.output.lock();
        output.exited && output.eof && offset >= output.offset
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        // The lease restarts when the last stream goes, so a client that
        // reconnects within it finds its shell.
        *self.terminal.last_used.lock() = Instant::now();
        self.terminal.attached.fetch_sub(1, Ordering::AcqRel);
    }
}

fn failure(error: impl std::fmt::Display) -> Failure {
    Failure::internal("terminal.io", error.to_string())
}
fn size(cols: u16, rows: u16) -> Result<PtySize> {
    if cols == 0 || rows == 0 { return Err(Failure::input("terminal.size", "Terminal dimensions must be positive.")); }
    Ok(PtySize { cols, rows, pixel_width: 0, pixel_height: 0 })
}
impl Terminals {
    pub(crate) fn new(data_dir: &Path) -> Result<Arc<Self>> {
        Self::with_hangup_grace(data_dir, HANGUP_GRACE)
    }
    fn with_hangup_grace(data_dir: &Path, hangup_grace: Duration) -> Result<Arc<Self>> {
        let terminals = Arc::new(Self {
            state: Mutex::default(),
            integration: data_dir.join("shell-integration"),
            installed: std::sync::OnceLock::new(),
            hangup_grace,
        });
        let weak = Arc::downgrade(&terminals);
        std::thread::Builder::new().name("noli-pty-leases".into()).spawn(move || loop {
            std::thread::sleep(Duration::from_secs(5));
            let Some(terminals) = weak.upgrade() else { break; };
            if terminals.state.lock().stopped { break; }
            let expired = terminals.detach_where(|_, t| t.attached.load(Ordering::Acquire) == 0 && t.last_used.lock().elapsed() > LEASE);
            terminals.stop_closing(expired);
        }).map_err(failure)?;
        Ok(terminals)
    }
    #[cfg(test)]
    pub(crate) fn integration_root(&self) -> &Path { &self.integration }
    /// Prepares shell integration for one terminal: with `integrate` and a
    /// zsh, bash or fish login shell, installs the scripts (once per process)
    /// and writes a fresh secret to a private file. Blocking, and done before
    /// `terminal_gate` is taken: only spawning runs under it. `None` starts
    /// the shell without integration, also when the files can't be written.
    pub(crate) fn prepare(&self, integrate: bool) -> Option<crate::shell_integration::Prepared> {
        if !integrate { return None; }
        let installed = *self.installed.get_or_init(|| match crate::shell_integration::install(&self.integration) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%error, "terminal shell integration unavailable");
                false
            }
        });
        if !installed { return None; }
        let shell = noli_host::login_shell()?;
        crate::shell_integration::prepare(&self.integration, &shell)
            .inspect_err(|error| tracing::warn!(%error, "terminal shell integration unavailable for this terminal"))
            .ok()
            .flatten()
    }
    /// Blocking: spawns the shell, with integration when `prepared` (see
    /// [`Self::prepare`]); the result then carries its mark.
    pub(crate) fn open(&self, thread_id: &str, cwd: &Path, path: Option<&OsString>, cols: u16, rows: u16, prepared: Option<crate::shell_integration::Prepared>) -> Result<TerminalOpened> {
        let size = size(cols, rows)?;
        {
            let mut state = self.state.lock();
            if state.stopped { return Err(stopped()); }
            if state.entries.len() + state.opening >= TERMINAL_LIMIT { return Err(Failure::conflict("terminal.limit", "Close a terminal before opening another (limit 16).")); }
            state.opening += 1;
        }
        // The shell spawns without the registry lock, so other terminals stay
        // readable and closable meanwhile; the reserved slot keeps the limit.
        let mark_file = prepared.as_ref().map(|prepared| prepared.file.clone());
        let spawned = Self::spawn(thread_id, cwd, path, size, prepared, self.hangup_grace);
        let mut state = self.state.lock();
        state.opening -= 1;
        let (terminal, shell_mark) = match spawned {
            Ok(spawned) => spawned,
            Err(error) => {
                drop(state);
                if let Some(file) = mark_file { let _ = std::fs::remove_file(file); }
                return Err(error);
            }
        };
        if state.stopped {
            drop(state);
            terminal.stop();
            return Err(stopped());
        }
        let terminal_id = uuid::Uuid::new_v4().to_string();
        state.entries.insert(terminal_id.clone(), terminal);
        Ok(TerminalOpened { terminal_id, shell_mark })
    }
    /// Blocking: starts the shell on a new PTY, then its writer, reader and
    /// exit watcher threads.
    fn spawn(thread_id: &str, cwd: &Path, path: Option<&OsString>, size: PtySize, prepared: Option<crate::shell_integration::Prepared>, hangup_grace: Duration) -> Result<(Arc<Terminal>, Option<String>)> {
        if !cwd.is_dir() { return Err(Failure::input("terminal.workspace", "The thread workspace is missing.")); }
        let Started { cwd, master, child, mut reader, writer, shell_mark, mark_file, unread } = start_shell(cwd, path, size, prepared)?;
        #[cfg(unix)]
        let reader_fd = std::os::fd::AsRawFd::as_raw_fd(&reader);
        let output = Arc::new(Mutex::new(Output::default()));
        let child = Arc::new(Mutex::new(child));
        let input = Arc::new(InputGate::default());
        input.state.lock().probed = unread.is_some();
        let delivered = input.state.lock().published.clone();
        let io = Arc::new(Mutex::new(Some(writer)));
        let master = Arc::new(Mutex::new(Some(master)));
        let pulse = watch::Sender::new(0);
        let terminal = Arc::new(Terminal { thread_id: thread_id.to_owned(), cwd, master: master.clone(), input: input.clone(), io: io.clone(), child: child.clone(), output: output.clone(), exit_wake: Arc::default(), hangup_grace, closed: Arc::new(AtomicBool::new(false)), last_used: Mutex::new(Instant::now()), attached: AtomicUsize::new(0), pulse: pulse.clone(), waiter: Mutex::new(None), writer: Mutex::new(None), mark_file });
        let writer_closed = terminal.closed.clone();
        let writer_output = output.clone();
        let writer_pulse = pulse.clone();
        let mut unread = unread;
        let writer_thread = match std::thread::Builder::new().name("noli-pty-input".into()).spawn(move || {
            loop {
                let mut queue = input.state.lock();
                // `accept`, `stop` and the child's exit notify after changing
                // this state, and a check under the queue lock cannot miss it.
                if writer_closed.load(Ordering::Acquire) || writer_output.lock().exited { break; }
                if queue.bytes.is_empty() {
                    // Idle unless a raw frame's read is unknown: then count
                    // the unread input every UNREAD_POLL (a bounded backstop,
                    // at most UNREAD_CAP per frame), off the lock.
                    writer_idle(&input, queue, &mut unread, &writer_pulse, &writer_closed);
                    continue;
                }
                let mut io = io.lock();
                let Some(writer) = io.as_mut() else { break; };
                let chunk = queue.bytes.as_slices().0.len().min(4096);
                // Termios is read before a write that can complete a frame
                // as well as after it (see `Input::retire`).
                if queue.frames.front().is_some_and(|&(_, end)| end <= queue.written + chunk as u64)
                    && let Some(discipline) = discipline_of(&*writer)
                {
                    queue.discipline = discipline;
                }
                let (first, _) = queue.bytes.as_slices();
                // O_NONBLOCK makes this syscall bounded on Unix; the console
                // host always drains its input pipe on Windows. Keeping the
                // input gate across it makes cancellation atomic with
                // delivery; no active frame lives outside the queue's byte
                // budget.
                match writer.write(&first[..chunk]) {
                    Ok(0) => { queue.failed = true; break; },
                    Ok(count) => {
                        let fd = &*writer;
                        if queue.wrote(count, Instant::now(), &mut || discipline_of(fd)) {
                            drop(io);
                            drop(queue);
                            bump(&writer_pulse);
                        }
                    },
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {},
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        drop(io);
                        drop(queue);
                        std::thread::sleep(Duration::from_millis(2));
                    },
                    Err(_) => { queue.failed = true; break; },
                }
            }
            io.lock().take();
        }) { Ok(thread) => thread, Err(error) => { terminal.stop(); let _ = child.lock().wait(); return Err(failure(error)); } };
        *terminal.writer.lock() = Some(writer_thread);
        let read_output = output.clone();
        let read_input = terminal.input.clone();
        #[cfg(unix)]
        let reader_closed = terminal.closed.clone();
        let reader_pulse = pulse.clone();
        let reader_thread = match std::thread::Builder::new().name("noli-pty-output".into()).spawn(move || {
            let mut buffer = [0u8; 8192];
            // Bytes read since the child's exit was first seen. A background
            // job can keep the slave open and writing after the shell exits;
            // this bounds that tail without a wall-clock budget, which a
            // loaded machine can exhaust before the shell's last output is
            // read (#274).
            let mut exit_drain: Option<usize> = None;
            // Kept for when the PTY can no longer be queried (it hung up).
            let mut discipline = COOKED;
            loop {
                // Windows reads to the end instead: a console's output ends
                // when it is closed, and closing waits until what is left
                // has been read, so this reader must never stop first.
                #[cfg(unix)]
                {
                    if reader_closed.load(Ordering::Acquire) { break; }
                    let exited = read_output.lock().exited;
                    if exited && *exit_drain.get_or_insert(0) >= OUTPUT_LIMIT { break; }
                    let fd = reader_fd;
                    let mut poll = [filedescriptor::pollfd { fd, events: filedescriptor::POLLIN, revents: 0 }];
                    match filedescriptor::poll(&mut poll, Some(Duration::from_millis(100))) {
                        // The exit was seen before this poll began, and the
                        // poll flushes what the child wrote before exiting:
                        // nothing it printed is left. Whatever still holds
                        // the slave open has been quiet since.
                        Ok(0) if exited => break,
                        Ok(0) => continue,
                        Ok(_) => {},
                        Err(_) => break,
                    }
                }
                // Loaded before the read: everything through `fence` was in
                // the PTY before these bytes were read.
                let fence = delivered.load(Ordering::Acquire);
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        if let Some(drained) = exit_drain.as_mut() { *drained += count; }
                        // Read after the bytes: whatever mode the program set
                        // before printing them is already in effect.
                        if let Some(now) = discipline_of(&reader) { discipline = now; }
                        if read_output.lock().append(&buffer[..count], false, fence, discipline) {
                            read_input.state.lock().observe_output(fence, Instant::now());
                            bump(&reader_pulse);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
                    Err(_) => break, // Unix PTYs report EIO when the slave closes.
                }
            }
            read_output.lock().append(&[], true, delivered.load(Ordering::Acquire), discipline);
            bump(&reader_pulse);
        }) { Ok(thread) => thread, Err(error) => { terminal.stop(); let _ = child.lock().wait(); return Err(failure(error)); } };
        let waiter_input = terminal.input.clone();
        let exit_wake = terminal.exit_wake.clone();
        let waiter = match std::thread::Builder::new().name("noli-pty-child".into()).spawn(move || {
            let reaped = loop {
                let done = {
                    let mut child = child.lock();
                    match child.try_wait() {
                        result @ (Ok(Some(_)) | Err(_)) => {
                            output.lock().exited = true;
                            exit_wake.notify_all();
                            Some(result.is_ok())
                        }
                        Ok(None) => None,
                    }
                };
                if let Some(reaped) = done { break reaped; }
                std::thread::sleep(Duration::from_millis(20));
            };
            // The idle writer sleeps until notified; it checks exit under this lock.
            {
                let _queue = waiter_input.state.lock();
                waiter_input.wake.notify_one();
            }
            bump(&pulse);
            #[cfg(unix)]
            let read_finished = {
                let finished = reader_thread.join().is_ok();
                master.lock().take();
                finished
            };
            // Closing the console ends its output, once the reader has read
            // what is left: close first, then wait for the reader.
            #[cfg(windows)]
            let read_finished = {
                let console = master.lock().take();
                drop(console);
                reader_thread.join().is_ok()
            };
            reaped && read_finished
        }) { Ok(thread) => thread, Err(error) => { terminal.stop(); let _ = terminal.child.lock().wait(); return Err(failure(error)); } };
        *terminal.waiter.lock() = Some(waiter);
        Ok((terminal, shell_mark))
    }
    fn get(&self, id: &str) -> Result<Arc<Terminal>> {
        let terminal = self.state.lock().entries.get(id).cloned().ok_or_else(|| Failure::input("terminal.missing", "This terminal is closed or does not exist."))?;
        *terminal.last_used.lock() = Instant::now();
        Ok(terminal)
    }
    /// Holds the terminal's lease for a stream.
    pub(crate) fn attach(&self, id: &str) -> Result<Attachment> {
        let terminal = self.get(id)?;
        terminal.attached.fetch_add(1, Ordering::AcqRel);
        Ok(Attachment { terminal })
    }
    pub(crate) fn write(&self, id: &str, sequence: u64, data: &[u8]) -> Result<TerminalWritten> {
        if data.len() > INPUT_LIMIT { return Err(Failure::input("terminal.input_limit", "Terminal input is limited to 64 KiB per call.")); }
        let terminal = self.get(id)?;
        let written = {
            let mut input = terminal.input.state.lock();
            if terminal.closed.load(Ordering::Acquire) || terminal.output.lock().exited { return Err(Failure::conflict("terminal.exited", "The shell has exited.")); }
            input.accept(sequence, data, false, Instant::now())?
        };
        terminal.input.wake.notify_one();
        bump(&terminal.pulse);
        Ok(written)
    }
    pub(crate) fn interrupt(&self, id: &str, sequence: u64) -> Result<TerminalWritten> {
        let terminal = self.get(id)?;
        let written = {
            let mut input = terminal.input.state.lock();
            if terminal.closed.load(Ordering::Acquire) || terminal.output.lock().exited { return Err(Failure::conflict("terminal.exited", "The shell has exited.")); }
            if sequence <= input.sequence { return input.accept(sequence, &[3], true, Instant::now()); }
            let gap = sequence - input.sequence;
            if gap > TERMINAL_INPUT_WINDOW + 1 { return Err(Failure::conflict("terminal.sequence", "Interrupt must follow the accepted or pending input.")); }
            // Discard kernel-buffered paste as well as the bounded userspace suffix.
            // Deliver ETX through the line discipline: ISIG/VINTR remain authoritative,
            // so raw-mode applications receive byte 3 instead of unconditional SIGINT.
            #[cfg(unix)]
            {
                let slave_path = terminal.master.lock().as_ref().and_then(|master| master.tty_name())
                    .ok_or_else(|| Failure::conflict("terminal.exited", "The PTY is closed."))?;
                // Flushing the master would discard shell *output*, not pasted input.
                // Open the slave only for this operation; retaining it would defeat EOF
                // and controlling-terminal hangup when the shell/masters close.
                use std::os::unix::fs::OpenOptionsExt;
                let slave = std::fs::OpenOptions::new().read(true).write(true)
                    .custom_flags(nix::libc::O_NOCTTY | nix::libc::O_NONBLOCK).open(slave_path).map_err(failure)?;
                nix::sys::termios::tcflush(&slave, nix::sys::termios::FlushArg::TCIFLUSH).map_err(failure)?;
                drop(slave);
            }
            input.accept(sequence, &[3], true, Instant::now())?
        };
        terminal.input.wake.notify_one();
        bump(&terminal.pulse);
        Ok(written)
    }
    pub(crate) fn resize(&self, id: &str, cols: u16, rows: u16) -> Result<()> {
        let size = size(cols, rows)?;
        let terminal = self.get(id)?;
        if terminal.closed.load(Ordering::Acquire) { return Err(Failure::conflict("terminal.exited", "The shell has exited.")); }
        let master = terminal.master.lock();
        let master = master.as_ref().ok_or_else(|| Failure::conflict("terminal.exited", "The PTY is closed."))?;
        #[cfg(unix)]
        let resized = master.resize(size);
        #[cfg(windows)]
        let resized = master.resize(size.cols, size.rows);
        resized.map_err(failure)
    }
    pub(crate) fn read(&self, id: &str, after: u64) -> Result<TerminalOutput> {
        let terminal = self.get(id)?;
        let sequence = terminal.input.state.lock().sequence;
        let mut output = terminal.output.lock().read(after)?;
        output.input_sequence = sequence;
        Ok(output)
    }
    pub(crate) fn protects_path(&self, path: &Path) -> Result<bool> {
        // Retain protection while stop()/lease expiry is draining, too. The
        // child exit is the lifetime boundary, not an idle input/output stream.
        let state = self.state.lock();
        Ok(state.entries.values().chain(&state.closing).any(|terminal| {
            !terminal.output.lock().exited && terminal.cwd.starts_with(path)
        }))
    }
    /// Removes matching terminals from the registry; they stay in `closing`
    /// (protecting their cwd) until [`Self::stop_closing`] has stopped them.
    fn detach_where(&self, matches: impl Fn(&str, &Terminal) -> bool) -> Closing {
        let mut state = self.state.lock();
        let ids = state.entries.iter().filter(|(id, terminal)| matches(id, terminal)).map(|(id, _)| id.clone()).collect::<Vec<_>>();
        let detached = ids.iter().filter_map(|id| state.entries.remove(id)).collect::<Vec<_>>();
        state.closing.extend(detached.iter().cloned());
        Closing(detached)
    }
    /// Makes a thread's terminals unreachable at once. Cheap; stop them
    /// afterwards, off async workers, with [`Self::stop_closing`].
    pub(crate) fn detach_thread(&self, thread_id: &str) -> Closing {
        self.detach_where(|_, terminal| terminal.thread_id == thread_id)
    }
    /// Blocks while each shell hangs up (up to [`HANGUP_GRACE`] for one that
    /// ignores or delays SIGHUP), all at once. The registry lock is not held,
    /// so other terminals stay usable.
    pub(crate) fn stop_closing(&self, closing: Closing) {
        stop_all(&closing.0);
        self.state.lock().closing.retain(|kept| !closing.0.iter().any(|stopped| Arc::ptr_eq(kept, stopped)));
    }
    /// Makes one terminal unreachable at once; stop it with [`Self::stop_closing`].
    pub(crate) fn detach(&self, id: &str) -> Closing {
        self.detach_where(|candidate, _| candidate == id)
    }
    pub(crate) fn close(&self, id: &str) -> Result<()> {
        let closing = self.detach(id);
        self.stop_closing(closing);
        Ok(())
    }
    pub(crate) fn shutdown(&self) -> bool {
        let (entries, settled) = {
            let mut state = self.state.lock();
            state.stopped = true;
            // An open or close already running outside the registry owns its
            // own cleanup. Do not certify it on the strength of our own joins.
            let settled = state.opening == 0 && state.closing.is_empty();
            (std::mem::take(&mut state.entries), settled)
        };
        stop_all(&entries.into_values().collect::<Vec<_>>()) && settled
    }
}
/// Stops terminals side by side, so several that each wait out
/// [`HANGUP_GRACE`] cost one grace in all, not one each.
fn stop_all(terminals: &[Arc<Terminal>]) -> bool {
    match terminals {
        [] => true,
        [terminal] => terminal.stop(),
        terminals => {
            let stopped = AtomicBool::new(true);
            let result = &stopped;
            std::thread::scope(|scope| {
                for terminal in terminals {
                    let stop = move || { result.fetch_and(terminal.stop(), Ordering::Relaxed); };
                    if std::thread::Builder::new().name("noli-pty-stop".into()).spawn_scoped(scope, stop).is_err() {
                        stop();
                    }
                }
            });
            stopped.load(Ordering::Relaxed)
        }
    }
}
fn stopped() -> Failure {
    Failure::conflict("terminal.stopped", "The server is shutting down.")
}
impl Terminal {
    fn stop(&self) -> bool {
        if self.closed.swap(true, Ordering::AcqRel) { return false; }
        if let Some(file) = &self.mark_file { let _ = std::fs::remove_file(file); }
        self.input.state.lock().bytes.clear();
        self.input.wake.notify_one();
        self.io.lock().take();
        self.master.lock().take();
        let written = self.writer.lock().take().is_none_or(|writer| writer.join().is_ok());
        // The reader owns the final master duplicate and notices `closed` within
        // its 100 ms poll. Closing all masters lets the kernel hang up the terminal;
        // the shell then applies its normal job HUP policy. Deliberately detached,
        // disowned, or HUP-resistant jobs are user-owned and may survive.
        // No snapshot PID/PGID signalling: reaped/recycled descendants are not
        // lifetime-safe ownership handles.
        // Waits for the exit the child waiter records, at most the grace.
        let exited = {
            let deadline = Instant::now() + self.hangup_grace;
            let mut output = self.output.lock();
            while !output.exited && !self.exit_wake.wait_until(&mut output, deadline).timed_out() {}
            output.exited
        };
        if !exited {
            let mut child = self.child.lock();
            if !self.output.lock().exited {
                // Only the unreaped direct child is pinned by this gate.
                let _ = child.kill();
            }
        }
        let reaped = self.waiter.lock().take().is_some_and(|waiter| matches!(waiter.join(), Ok(true)));
        bump(&self.pulse);
        written && reaped
    }
}
impl Drop for Terminals {
    fn drop(&mut self) { self.shutdown(); }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> Option<TerminalDiscipline> { None }

    #[test]
    fn input_order_duplicates_backpressure_and_interrupt_fence() {
        let now = Instant::now();
        let mut input = Input::default();
        assert!(input.accept(0, b"x", false, now).is_err());
        assert!(input.accept(TERMINAL_INPUT_WINDOW + 1, b"x", false, now).is_err());
        let data = vec![b'x'; QUEUE_LIMIT];
        assert_eq!(input.accept(1, &data, false, now).unwrap().sequence, 1);
        assert_eq!(input.accept(1, &data, false, now).unwrap().sequence, 1);
        assert_eq!(input.bytes.len(), QUEUE_LIMIT);
        assert!(input.accept(1, b"different", false, now).is_err());
        assert!(input.accept(2, b"overflow", false, now).is_err());
        assert_eq!(input.sequence, 1);
        assert_eq!(input.accept(3, &[3], true, now).unwrap().sequence, 3);
        assert_eq!(input.bytes, VecDeque::from([3]));
        assert_eq!(input.accept(2, b"late canceled paste", false, now).unwrap().sequence, 3);
        assert_eq!(input.bytes, VecDeque::from([3]));
        assert!(input.accept(3, b"mismatched", false, now).is_err());
        for sequence in 4..100 { input.accept(sequence, b"", false, now).unwrap(); }
        assert_eq!(input.recent.len(), RECENT_INPUTS);
        assert!(input.accept(4, b"", false, now).is_err());
    }

    #[test]
    fn output_preserves_split_utf8_and_cursor_boundaries() {
        let mut output = Output::default();
        output.append(b"a\xe2", false, 0, COOKED);
        assert_eq!(output.read(0).unwrap().data, "a");
        assert_eq!(output.read(0).unwrap().offset, 1);
        output.append(b"\x82\xacb", false, 0, COOKED);
        let read = output.read(1).unwrap();
        assert_eq!(read.data, "€b");
        assert_eq!(read.offset, 5);
        assert_eq!(output.read(5).unwrap().data, "");
        assert_eq!(output.read(2).unwrap().data, "b");
        assert!(output.read(6).is_err());
        output.append(b"\xff\xe2", false, 0, COOKED);
        assert_eq!(output.read(5).unwrap().data, "\u{fffd}");
        output.append(b"", true, 0, COOKED);
        assert_eq!(output.read(8).unwrap().data, "\u{fffd}");
    }
    #[test]
    fn ring_retains_only_complete_codepoints_and_returns_stale_cursor_tail() {
        let mut output = Output::default();
        let text = "€".repeat(OUTPUT_LIMIT / 3 + 20);
        output.append(text.as_bytes(), false, 0, COOKED);
        let read = output.read(0).unwrap();
        assert_eq!(read.offset, text.len() as u64);
        assert_eq!(read.data, "€".repeat(OUTPUT_LIMIT / 3));
        assert!(output.bytes.len() <= OUTPUT_LIMIT);
        output.append(b"end", false, 0, COOKED);
        assert_eq!(output.read(read.offset).unwrap().data, "end");
        output.exited = true;
        assert!(!output.read(0).unwrap().exited);
        output.append(b"", true, 0, COOKED);
        assert!(output.read(0).unwrap().exited);
    }

    fn queued(input: &Input) -> Vec<u8> {
        input.bytes.iter().copied().collect()
    }

    #[test]
    fn input_reorder_window_admits_in_order_and_dedupes_held() {
        let now = Instant::now();
        let mut input = Input::default();
        assert_eq!(input.accept(3, b"c", false, now).unwrap().sequence, 0);
        assert_eq!(input.accept(2, b"b", false, now).unwrap().sequence, 0);
        assert!(input.bytes.is_empty(), "nothing applies before sequence 1");
        // A resent held frame matches; a different one conflicts.
        assert_eq!(input.accept(3, b"c", false, now).unwrap().sequence, 0);
        assert!(input.accept(3, b"x", false, now).is_err());
        assert_eq!(input.accept(1, b"a", false, now).unwrap().sequence, 3);
        assert_eq!(queued(&input), b"abc");
        assert!(input.held.is_empty());
        assert_eq!(input.held_bytes, 0);
        // Applied frames dedupe as before.
        assert_eq!(input.accept(2, b"b", false, now).unwrap().sequence, 3);
        assert!(input.accept(2, b"x", false, now).is_err());
        // The window bounds how far ahead a write may be.
        assert!(input.accept(3 + TERMINAL_INPUT_WINDOW + 1, b"far", false, now).is_err());
        assert_eq!(input.accept(3 + TERMINAL_INPUT_WINDOW, b"edge", false, now).unwrap().sequence, 3);
    }

    #[test]
    fn held_bytes_count_against_queue_limit_and_interrupt_discards_them() {
        let now = Instant::now();
        let mut input = Input::default();
        let frame = vec![b'x'; INPUT_LIMIT];
        input.accept(2, &frame, false, now).unwrap();
        input.accept(3, &frame, false, now).unwrap();
        input.accept(4, &frame, false, now).unwrap();
        assert_eq!(input.held_bytes, QUEUE_LIMIT - INPUT_LIMIT);
        let full = input.accept(5, b"y", false, now).unwrap_err();
        assert_eq!(full.to_ui("").code, "terminal.backpressure");
        // The interrupt may skip the whole window and drops what was held.
        let fence = TERMINAL_INPUT_WINDOW + 1;
        assert_eq!(input.accept(fence, &[3], true, now).unwrap().sequence, fence);
        assert!(input.held.is_empty());
        assert_eq!(input.held_bytes, 0);
        assert_eq!(queued(&input), [3]);
        assert_eq!(input.fenced, fence - 1);
        // Late frames it fenced are acknowledged and discarded.
        assert_eq!(input.accept(1, b"late", false, now).unwrap().sequence, fence);
        assert_eq!(input.accept(3, &frame, false, now).unwrap().sequence, fence);
        assert_eq!(queued(&input), [3]);
        assert!(input.accept(fence + TERMINAL_INPUT_WINDOW + 2, &[3], true, now).is_err());
    }

    #[test]
    fn held_frames_never_block_their_missing_predecessor() {
        let now = Instant::now();
        let mut input = Input::default();
        // Maximum frames 2.. arrive before 1 until held input is refused.
        let mut sequence = 2;
        while input.accept(sequence, &[b'0' + sequence as u8; INPUT_LIMIT], false, now).is_ok() {
            sequence += 1;
        }
        assert_eq!(sequence, 5, "held frames stop one maximum frame short of the queue");
        // The missing predecessor, at the maximum size, still fits.
        assert_eq!(input.accept(1, &[b'1'; INPUT_LIMIT], false, now).unwrap().sequence, 4);
        assert!(input.held.is_empty());
        assert_eq!(input.bytes.len(), QUEUE_LIMIT);
        // The writer drains them in sequence order.
        let mut order = Vec::new();
        while !input.bytes.is_empty() {
            order.push(input.bytes[0]);
            input.wrote(INPUT_LIMIT, now, &mut none);
        }
        assert_eq!(order, b"1234");
        assert_eq!(input.delivered, 4);
    }

    #[test]
    fn settlement_is_bounded_without_an_attached_stream() {
        let t0 = Instant::now();
        let mut input = Input::default();
        // A polling client: frames are delivered but `settle` is never called.
        for sequence in 1..=1_000u64 {
            let at = t0 + Duration::from_millis(sequence);
            input.accept(sequence, b"k", false, at).unwrap();
            input.wrote(1, at, &mut none);
            assert!(input.pending_settle.len() <= PENDING_SETTLE);
        }
        // Frames older than the cap settled as later ones were delivered.
        assert_eq!(input.settled, 1_000 - SETTLE_CAP.as_millis() as u64);
        // A burst within one instant is bounded too, and never settles early.
        let burst = t0 + Duration::from_secs(10);
        for sequence in 1_001..=1_200u64 {
            input.accept(sequence, b"k", false, burst).unwrap();
            input.wrote(1, burst, &mut none);
        }
        assert!(input.pending_settle.len() <= PENDING_SETTLE);
        assert_eq!(input.settled, 1_000);
        input.settle(burst + SETTLE_CAP);
        assert_eq!(input.settled, 1_200);
    }

    /// Runs `deliveries` (sequence = index + 1) with busy output and a
    /// stream settling after each, checking every frame's settlement against
    /// its own hard deadline: never before it, at most one bucket after.
    fn assert_settles_on_time(deliveries: &[Instant]) {
        let mut input = Input::default();
        // Newest sequence delivered at least `age` before `now`.
        let delivered_by = |now: Instant, age: Duration| {
            deliveries.iter().take_while(|at| **at + age <= now).count() as u64
        };
        for (index, now) in deliveries.iter().copied().enumerate() {
            let sequence = index as u64 + 1;
            input.accept(sequence, b"k", false, now).unwrap();
            input.wrote(1, now, &mut none);
            input.observe_output(sequence, now);
            input.settle(now);
            assert!(input.pending_settle.len() <= PENDING_SETTLE);
            assert!(input.settled <= delivered_by(now, SETTLE_CAP), "early at {sequence}");
            assert!(
                input.settled >= delivered_by(now, SETTLE_CAP + SETTLE_BUCKET),
                "late at {sequence}: {}", input.settled,
            );
        }
        assert!(input.settled >= deliveries.len() as u64 * 4 / 5, "{}", input.settled);
    }

    #[test]
    fn folded_settlements_keep_their_hard_deadline_under_busy_output() {
        let t0 = Instant::now();
        // A frame every 0.5 ms: more frames than records within one cap.
        assert_settles_on_time(&(1..=1_000u64).map(|s| t0 + Duration::from_micros(500 * s)).collect::<Vec<_>>());
        // Two frames at the start of every bucket, the second 0.1 ms in.
        assert_settles_on_time(&(0..600u64).flat_map(|k| {
            let start = t0 + SETTLE_BUCKET * k as u32;
            [start, start + Duration::from_micros(100)]
        }).collect::<Vec<_>>());
        // Uneven spacing straddling bucket edges.
        assert_settles_on_time(&(1..=1_000u64).map(|s| t0 + Duration::from_micros(s * 700 + (s % 3) * 290)).collect::<Vec<_>>());
    }

    #[test]
    fn settlement_waits_for_delivery_and_quiet_output() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut input = Input::default();
        input.accept(1, b"ab", false, t0).unwrap();
        // Admitted but not written: never settles, however long it waits.
        assert_eq!(input.settle(ms(500)), None);
        assert_eq!(input.settled, 0);
        // Delivered at 500; output keeps coming.
        assert!(!input.wrote(1, ms(500), &mut none), "half a frame is not delivered");
        assert!(input.wrote(1, ms(500), &mut none));
        assert_eq!(input.delivered, 1);
        assert_eq!(input.published.load(Ordering::Acquire), 1);
        for t in (502..564).step_by(2) {
            input.observe_output(1, ms(t));
            assert!(input.settle(ms(t)).is_some());
            assert_eq!(input.settled, 0, "busy output at {t} ms");
        }
        // The cap settles it 64 ms after delivery.
        assert_eq!(input.settle(ms(564)), None);
        assert_eq!(input.settled, 1);

        // Quiet output: echo latency moves towards 2 ms, so quiet = 2 × it.
        input.accept(2, b"c", false, ms(600)).unwrap();
        input.wrote(1, ms(600), &mut none);
        input.observe_output(2, ms(602));
        let quiet = (input.echo_latency * 2).clamp(QUIET_FLOOR, SETTLE_CAP);
        assert!(quiet < SETTLE_CAP);
        let deadline = input.settle(ms(603)).expect("pending");
        assert_eq!(deadline, (ms(602) + quiet).min(ms(664)));
        assert_eq!(input.settled, 1);
        assert_eq!(input.settle(deadline), None);
        assert_eq!(input.settled, 2);

        // An interrupt settles every sequence it fenced once its ETX is written.
        input.accept(3, b"never written", false, ms(700)).unwrap();
        input.accept(5, &[3], true, ms(701)).unwrap();
        assert_eq!(input.settle(ms(800)), None);
        assert_eq!(input.settled, 2);
        assert!(input.wrote(1, ms(800), &mut none));
        assert_eq!(input.delivered, 5);
        assert_eq!(input.settled, 4);
        input.settle(ms(900));
        assert_eq!(input.settled, 5);
    }

    // ---- settlement after the program read its input (#322) ----------------

    const EDITOR: TerminalDiscipline = TerminalDiscipline { canonical: false, echo: false, echo_erase: false, erase: Some(0x7f) };

    /// Raw mode with a probe: frames wait for the writer's counts.
    fn counted() -> Input {
        Input { probed: true, discipline: EDITOR, ..Input::default() }
    }

    fn deliver(input: &mut Input, sequence: u64, data: &[u8], at: Instant) {
        let discipline = input.discipline;
        input.accept(sequence, data, false, at).unwrap();
        assert!(input.wrote(data.len(), at, &mut || Some(discipline)));
    }

    fn quiet(input: &Input) -> Duration {
        (input.echo_latency * 2).clamp(QUIET_FLOOR, SETTLE_CAP)
    }

    #[test]
    fn raw_input_the_program_has_not_read_does_not_settle() {
        // On a loaded host the shell runs long after a key is delivered; its
        // echo comes after it reads the key, so the key can't settle before.
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut input = counted();
        deliver(&mut input, 1, b"k", t0);
        assert!(input.wants_count());
        // Not counted yet: it waits for the count.
        assert_eq!(input.settle(ms(100)), Some(t0 + UNREAD_CAP));
        assert!(input.observe_queue(1, Queue::Exact(1), ms(100)));
        for t in (100..=600).step_by(25) {
            assert_eq!(input.settle(ms(t)), Some(t0 + UNREAD_CAP), "{t} ms");
            assert_eq!(input.settled, 0, "unread at {t} ms");
        }
        // Read at 600 ms and echoed 3 ms later: the response clock and the
        // echo latency sample start at the read.
        let seed = input.echo_latency;
        assert!(input.observe_queue(1, Queue::Exact(0), ms(600)));
        assert!(!input.wants_count());
        assert!(input.settle(ms(602)).is_some());
        assert_eq!(input.settled, 0);
        input.observe_output(1, ms(603));
        assert!(input.echo_latency <= seed, "{:?}: measured from the read", input.echo_latency);
        let deadline = input.settle(ms(603)).expect("quiet pending");
        assert_eq!(deadline, ms(603) + quiet(&input));
        assert_eq!(input.settle(deadline), None);
        assert_eq!(input.settled, 1);

        // Without a probe (the rule before #322, and Windows): the cap
        // settles it 64 ms after delivery, whatever the program did.
        let mut old = Input { discipline: EDITOR, ..Input::default() };
        deliver(&mut old, 1, b"k", t0);
        assert!(!old.wants_count());
        old.settle(t0 + SETTLE_CAP);
        assert_eq!(old.settled, 1);
    }

    #[test]
    fn a_frame_never_read_settles_at_the_unread_cap_without_a_stream() {
        let t0 = Instant::now();
        let mut input = counted();
        deliver(&mut input, 1, b"x", t0);
        input.observe_queue(1, Queue::Exact(1), t0);
        input.expire(t0 + UNREAD_CAP - Duration::from_millis(1));
        assert_eq!(input.settled, 0);
        input.expire(t0 + UNREAD_CAP);
        assert_eq!(input.settled, 1);
        // Read just before the cap: the cap still holds.
        deliver(&mut input, 2, b"y", t0 + Duration::from_secs(2));
        input.observe_queue(2, Queue::Exact(0), t0 + Duration::from_secs(2) + UNREAD_CAP - Duration::from_millis(1));
        input.expire(t0 + Duration::from_secs(2) + UNREAD_CAP);
        assert_eq!(input.settled, 2);
    }

    #[test]
    fn new_bytes_in_a_record_make_its_read_unknown_again() {
        let t0 = Instant::now();
        let mut input = counted();
        deliver(&mut input, 1, b"a", t0);
        input.observe_queue(1, Queue::Exact(0), t0);
        assert!(!input.wants_count());
        // A second frame joins the same bucket while the program stops reading.
        deliver(&mut input, 2, b"b", t0 + Duration::from_micros(500));
        assert_eq!(input.pending_settle.len(), 1);
        assert!(input.wants_count(), "the joined bytes are counted again");
        assert_eq!(input.settle(t0 + Duration::from_millis(200)), Some(t0 + Duration::from_micros(500) + UNREAD_CAP));
        assert_eq!(input.settled, 0);
        input.observe_queue(2, Queue::Exact(1), t0 + Duration::from_millis(200));
        assert_eq!(input.settle(t0 + Duration::from_millis(300)), Some(t0 + Duration::from_micros(500) + UNREAD_CAP));
        assert_eq!(input.settled, 0);
    }

    #[test]
    fn a_count_applies_to_every_record_behind_the_head() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut input = counted();
        deliver(&mut input, 1, b"a", t0);
        deliver(&mut input, 2, b"b", ms(10));
        // Both waited unread; the program reads one at 500 ms, the other at 560 ms.
        input.observe_queue(2, Queue::Exact(2), ms(20));
        input.observe_queue(2, Queue::Exact(1), ms(500));
        input.observe_queue(2, Queue::Exact(0), ms(560));
        let q = quiet(&input);
        // The first settles a quiet window after its read; the second's
        // clock starts at its own read, not at its delivery.
        assert_eq!(input.settle(ms(560)), Some(ms(560) + q));
        assert_eq!(input.settled, 1);
        assert_eq!(input.settle(ms(560) + q), None);
        assert_eq!(input.settled, 2);
    }

    #[test]
    fn a_lower_bound_says_only_what_is_still_unread() {
        // Linux with input waiting: more may sit in the flip buffer, so a
        // count can't tell that anything was read.
        let t0 = Instant::now();
        let mut input = counted();
        deliver(&mut input, 1, b"a", t0);
        deliver(&mut input, 2, b"b", t0 + Duration::from_millis(5));
        input.observe_queue(2, Queue::AtLeast(1), t0 + Duration::from_millis(5));
        let states: Vec<_> = input.pending_settle.iter().map(|pending| pending.consumed).collect();
        assert_eq!(states, [Consumed::Unasked, Consumed::Unread]);
        assert!(input.settle(t0 + Duration::from_millis(500)).is_some());
        assert_eq!(input.settled, 0);
        input.observe_queue(2, Queue::Exact(0), t0 + Duration::from_millis(500));
        assert!(!input.wants_count());
    }

    #[test]
    fn an_uncountable_queue_keeps_delivery_timing() {
        // macOS raw mode below VMIN with VTIME 0 reports 0 unread whatever
        // waits: a frame never seen unread settles as before #322.
        let t0 = Instant::now();
        let mut input = counted();
        deliver(&mut input, 1, b"a", t0);
        input.observe_queue(1, Queue::Unknown, t0);
        assert!(!input.wants_count());
        input.settle(t0 + SETTLE_CAP);
        assert_eq!(input.settled, 1);
        // One already seen unread keeps waiting.
        deliver(&mut input, 2, b"b", t0 + Duration::from_secs(1));
        input.observe_queue(2, Queue::Exact(1), t0 + Duration::from_secs(1));
        input.observe_queue(2, Queue::Unknown, t0 + Duration::from_secs(1));
        assert!(input.settle(t0 + Duration::from_secs(1) + SETTLE_CAP).is_some());
        assert_eq!(input.settled, 1);
    }

    #[test]
    fn cooked_input_keeps_delivery_timing() {
        // The kernel echoes cooked input as it arrives, and the line waits in
        // the queue until Enter (Linux counts only complete lines there).
        let t0 = Instant::now();
        let mut input = Input { probed: true, ..Input::default() };
        deliver(&mut input, 1, b"ls", t0);
        assert!(!input.wants_count());
        input.settle(t0 + SETTLE_CAP);
        assert_eq!(input.settled, 1);
        // A raw frame counted after the program switched to cooked mode.
        input.discipline = EDITOR;
        deliver(&mut input, 2, b"x", t0 + Duration::from_secs(1));
        input.discipline = COOKED;
        input.observe_queue(2, Queue::Exact(1), t0 + Duration::from_secs(1));
        assert!(!input.wants_count());
        input.settle(t0 + Duration::from_secs(1) + SETTLE_CAP);
        assert_eq!(input.settled, 2);
    }

    #[test]
    fn unread_records_stay_bounded_and_keep_their_cap() {
        // A frame every 1 ms (and every 0.4 ms) that nothing reads: no frame
        // settles before UNREAD_CAP or more than one bucket after it.
        for step in [Duration::from_millis(1), Duration::from_micros(400)] {
            let t0 = Instant::now();
            let deliveries: Vec<Instant> = (0..2_500u32).map(|k| t0 + step * k).collect();
            let delivered_by = |now: Instant, age: Duration| deliveries.iter().take_while(|at| **at + age <= now).count() as u64;
            let mut input = counted();
            for (index, now) in deliveries.iter().copied().enumerate() {
                let sequence = index as u64 + 1;
                deliver(&mut input, sequence, b"k", now);
                input.observe_queue(sequence, Queue::Exact(sequence), now);
                input.settle(now);
                assert!(input.pending_settle.len() <= PENDING_SETTLE, "{} records", input.pending_settle.len());
                assert!(input.settled <= delivered_by(now, UNREAD_CAP), "early at {sequence}");
                assert!(input.settled >= delivered_by(now, UNREAD_CAP + SETTLE_BUCKET), "late at {sequence}: {}", input.settled);
            }
        }
    }

    #[test]
    fn nothing_is_counted_at_rest() {
        let t0 = Instant::now();
        let mut input = counted();
        assert!(!input.wants_count());
        deliver(&mut input, 1, b"a", t0);
        assert!(input.wants_count());
        input.observe_queue(1, Queue::Exact(0), t0);
        assert!(!input.wants_count());
        input.settle(t0 + SETTLE_CAP);
        assert!(input.pending_settle.is_empty());
        assert!(!input.wants_count());
    }

    /// The writer thread's idle loop as it runs (`writer_idle`), with nothing
    /// asking for settlement: no stream attached, or one holding the pulse
    /// without credit (it never calls `input_state`). A raw key nothing reads
    /// settles at UNREAD_CAP, the stream's pulse moves, and counting stops.
    #[test]
    fn unread_counting_stops_at_the_cap_without_a_stream_or_credit() {
        for stream in [false, true] {
            let gate = Arc::new(InputGate::default());
            {
                let mut input = gate.state.lock();
                input.probed = true;
                input.discipline = EDITOR;
            }
            let delivered = Instant::now();
            deliver(&mut gate.state.lock(), 1, b"k", delivered);
            let pulse = Arc::new(watch::Sender::new(0));
            let receiver = stream.then(|| pulse.subscribe());
            let closed = Arc::new(AtomicBool::new(false));
            let writer = {
                let (gate, pulse, closed) = (gate.clone(), pulse.clone(), closed.clone());
                std::thread::spawn(move || {
                    // The key stays in the input queue.
                    let mut unread: Option<UnreadProbe> = Some(Box::new(|| Queue::Exact(1)));
                    while !closed.load(Ordering::Acquire) {
                        let queue = gate.state.lock();
                        writer_idle(&gate, queue, &mut unread, &pulse, &closed);
                    }
                })
            };
            let until = delivered + UNREAD_CAP + Duration::from_secs(5);
            while gate.state.lock().settled < 1 {
                assert!(Instant::now() < until, "never settled (stream: {stream})");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(delivered.elapsed() >= UNREAD_CAP, "settled before the cap");
            if let Some(receiver) = &receiver {
                assert!(receiver.has_changed().unwrap(), "the stream is told");
            }
            let counted = gate.state.lock().counts;
            assert!(counted > 0);
            std::thread::sleep(UNREAD_POLL * 25);
            assert_eq!(gate.state.lock().counts, counted, "counting goes on after the cap (stream: {stream})");
            assert!(!gate.state.lock().wants_count());
            closed.store(true, Ordering::Release);
            {
                let _queue = gate.state.lock();
                gate.wake.notify_one();
            }
            writer.join().unwrap();
        }
    }

    /// A raw program on a real PTY that reads one byte each time the test
    /// writes a line to `gate` (a FIFO), and never otherwise. The shell holds
    /// the gate open read-write from before `NOLI_READY` until it exits, so
    /// its reads never see end-of-file. Reopening it per line ended the
    /// program (#331, #335): a child forked meanwhile by another test kept a
    /// copy of the test's write end, so the shell's next open returned at
    /// once and its read hit end-of-file when that copy closed.
    #[cfg(unix)]
    struct Gated {
        _dir: tempfile::TempDir,
        gate: PathBuf,
        master: Box<dyn MasterPty + Send>,
        writer: Box<dyn Write + Send>,
        child: Box<dyn Child + Send + Sync>,
        output: std::sync::mpsc::Receiver<Vec<u8>>,
        text: String,
    }

    #[cfg(unix)]
    impl Gated {
        fn start(stty: &str, read: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let gate = dir.path().join("gate");
            assert!(std::process::Command::new("mkfifo").arg(&gate).status().unwrap().success());
            let pair = native_pty_system().openpty(PtySize { rows: 24, cols: 80, pixel_width: 0, pixel_height: 0 }).unwrap();
            let mut command = CommandBuilder::new("/bin/sh");
            let script = format!("stty {stty}; exec 3<>\"$1\"; printf 'NOLI_%s' READY; while IFS= read -r _ <&3; do {read}; done");
            command.args(["-c", script.as_str(), "sh"]);
            command.arg(&gate);
            let child = pair.slave.spawn_command(command).unwrap();
            drop(pair.slave);
            let mut reader = pair.master.try_clone_reader().unwrap();
            let writer = pair.master.take_writer().unwrap();
            let (tx, output) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut buffer = [0u8; 4096];
                while let Ok(count) = reader.read(&mut buffer) {
                    if count == 0 || tx.send(buffer[..count].to_vec()).is_err() { break; }
                }
            });
            let mut gated = Self { _dir: dir, gate, master: pair.master, writer, child, output, text: String::new() };
            gated.receive("NOLI_READY");
            gated
        }
        fn probe(&self) -> UnreadProbe {
            unread_probe(self.master.tty_name().expect("the slave has a path"))
        }
        fn type_byte(&mut self) {
            self.writer.write_all(b"k").unwrap();
            self.writer.flush().unwrap();
        }
        /// Lets the program read once. Never waits: the non-blocking open
        /// fails at once when nothing holds the gate to read, as once the
        /// shell has exited.
        fn release(&mut self) {
            use std::os::unix::fs::OpenOptionsExt;
            let mut gate = std::fs::OpenOptions::new().write(true).custom_flags(nix::libc::O_NONBLOCK).open(&self.gate)
                .unwrap_or_else(|error| panic!("releasing the gate ({error}); shell: {:?}", self.child.try_wait()));
            gate.write_all(b"\n").unwrap();
        }
        fn receive(&mut self, until: &str) {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !self.text.contains(until) {
                let chunk = self.output.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or_else(|_| panic!("waiting for {until}: {:?}", self.text));
                self.text.push_str(&String::from_utf8_lossy(&chunk));
            }
        }
    }

    #[cfg(unix)]
    impl Drop for Gated {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// Waits until `probe` counts nothing unread.
    #[cfg(unix)]
    fn drained(probe: &mut UnreadProbe) {
        let until = Instant::now() + Duration::from_secs(10);
        while probe() != Queue::Exact(0) {
            assert!(Instant::now() < until, "never read: {:?}", probe());
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Finding 1 of !315's review: on Linux a key written to the master may
    /// still be in the slave's flip buffer, which `FIONREAD` doesn't count.
    /// Right after each write, while the program can't read, the probe must
    /// never count the key as read. A bare `FIONREAD` taken at the same
    /// moment is reported for comparison.
    #[cfg(unix)]
    #[test]
    fn a_count_right_after_a_write_never_says_the_key_was_read() {
        let mut gated = Gated::start("raw -echo", "dd bs=1 count=1 2>/dev/null >/dev/null");
        let mut probe = gated.probe();
        let slave = gated.master.tty_name().unwrap();
        let mut bare_zeros = 0;
        const KEYS: usize = 200;
        for key in 0..KEYS {
            gated.type_byte();
            use std::os::unix::fs::OpenOptionsExt;
            let bare = std::fs::OpenOptions::new().read(true).custom_flags(nix::libc::O_NOCTTY | nix::libc::O_NONBLOCK).open(&slave).ok()
                .and_then(|slave| rustix::io::ioctl_fionread(&slave).ok());
            if bare == Some(0) { bare_zeros += 1; }
            let counted = probe();
            assert!(matches!(counted, Queue::Exact(1) | Queue::AtLeast(1)), "key {key}: {counted:?}");
            gated.release();
            drained(&mut probe);
        }
        eprintln!("bare FIONREAD right after a write read 0 for {bare_zeros} of {KEYS} unread keys; the probe for none");
    }

    /// Finding 2 of !315's review: below VMIN with VTIME 0, macOS reports 0
    /// unread although a byte waits. The probe must not count it read.
    #[cfg(unix)]
    #[test]
    fn a_byte_waiting_below_vmin_is_not_counted_read() {
        let mut gated = Gated::start("-icanon -echo min 2 time 0", "dd bs=2 count=1 2>/dev/null >/dev/null");
        let mut probe = gated.probe();
        gated.type_byte();
        // The flip buffer (Linux) drains on its own; give it time to.
        std::thread::sleep(Duration::from_millis(50));
        let counted = probe();
        if cfg!(target_os = "macos") {
            assert_eq!(counted, Queue::Unknown);
        } else if cfg!(target_os = "linux") {
            assert!(matches!(counted, Queue::Exact(1) | Queue::AtLeast(1)), "{counted:?}");
        } else {
            assert_eq!(counted, Queue::Unknown);
        }
        // Still below VMIN after the release: the second byte lets it read.
        gated.type_byte();
        gated.release();
    }

    /// Finding 6 of !315's review: the program reads the key only when the
    /// test releases it, however the test is scheduled. Until then the key
    /// stays unsettled; read and echoed, it settles.
    #[cfg(unix)]
    #[test]
    fn a_key_the_program_reads_late_settles_after_it_is_read() {
        let mut gated = Gated::start("raw -echo", "dd bs=1 count=1 2>/dev/null");
        let mut probe = gated.probe();
        let state = Mutex::new(counted());
        state.lock().accept(1, b"k", false, Instant::now()).unwrap();
        gated.type_byte();
        let delivered = Instant::now();
        assert!(state.lock().wrote(1, delivered, &mut || Some(EDITOR)));
        // Settlement is asked at times 0-495 ms after delivery, whatever
        // the real clock does: only the count is real, and the gate holds it.
        for step in 0..100u32 {
            count_unread(&state, &mut probe);
            let mut input = state.lock();
            assert!(input.settle(delivered + Duration::from_millis(5) * step).is_some());
            assert_eq!(input.settled, 0, "settled unread, step {step}");
        }
        let consumed = || state.lock().pending_settle.front().map(|pending| pending.consumed);
        assert_eq!(consumed(), Some(Consumed::Unread));
        gated.release();
        gated.receive("READYk");
        let until = Instant::now() + Duration::from_secs(10);
        while !matches!(consumed(), Some(Consumed::Read(_))) {
            count_unread(&state, &mut probe);
            assert!(Instant::now() < until, "never counted read: {:?}", consumed());
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut input = state.lock();
        input.observe_output(1, Instant::now());
        assert_eq!(input.settle(Instant::now() + SETTLE_CAP), None);
        assert_eq!(input.settled, 1);
    }

    /// What counting costs: `NOLI_TERMINAL_PROBES` counts of a stalled raw
    /// PTY. Run with `--ignored --nocapture`.
    #[cfg(unix)]
    #[test]
    #[ignore = "measures the probe; run with --ignored --nocapture"]
    fn unread_probe_cost() {
        let mut gated = Gated::start("raw -echo", "dd bs=1 count=1 2>/dev/null >/dev/null");
        let mut probe = gated.probe();
        gated.type_byte();
        let probes: u32 = std::env::var("NOLI_TERMINAL_PROBES").ok().and_then(|v| v.parse().ok()).unwrap_or(20_000);
        let started = Instant::now();
        for _ in 0..probes { assert_ne!(probe(), Queue::Exact(0)); }
        let each = started.elapsed() / probes;
        let per_second = Duration::from_secs(1).as_nanos() / UNREAD_POLL.as_nanos();
        eprintln!(
            "unread probe: {each:?} each; a stalled terminal counts {per_second}/s = {:.2}% of one core; 16 stalled: {:.1}%",
            each.as_secs_f64() * per_second as f64 * 100.0,
            each.as_secs_f64() * per_second as f64 * 1600.0,
        );
        gated.release();
        drained(&mut probe);
        // An empty queue: Linux's poll then also flushes the flip buffer.
        let started = Instant::now();
        for _ in 0..probes { assert_eq!(probe(), Queue::Exact(0)); }
        eprintln!("unread probe of an empty queue: {:?} each", started.elapsed() / probes);
    }

    #[test]
    fn echo_fence_is_a_lower_bound() {
        let mut input = Input::default();
        let mut output = Output::default();
        let now = Instant::now();
        input.accept(1, b"a", false, now).unwrap();
        // The reader loaded the fence, then the frame was written, then the
        // read returned (with or without the echo): it reports the old fence.
        let fence = input.published.load(Ordering::Acquire);
        input.wrote(1, now, &mut none);
        output.append(b"a", false, fence, COOKED);
        let Chunk::Output { fence: seen, .. } = output.read_from(Some(0), 64).unwrap() else { panic!() };
        assert_eq!(seen, 0);
        // A later read reports the delivery.
        output.append(b"b", false, input.published.load(Ordering::Acquire), COOKED);
        let Chunk::Output { data, fence: seen, .. } = output.read_from(Some(0), 64).unwrap() else { panic!() };
        assert_eq!((data.as_str(), seen), ("ab", 1));
        // A chunk ending inside the first read keeps its fence.
        let Chunk::Output { fence: seen, .. } = output.read_from(Some(0), 1).unwrap() else { panic!() };
        assert_eq!(seen, 0);
        // Output read before delivery doesn't measure echo latency.
        assert_eq!(input.echo_latency, ECHO_SEED);
        input.observe_output(0, now + Duration::from_millis(40));
        assert_eq!(input.echo_latency, ECHO_SEED);
        input.observe_output(1, now + Duration::from_millis(1));
        assert!(input.echo_latency < ECHO_SEED);
    }

    #[test]
    fn muted_records_frames_delivered_with_echo_off() {
        let now = Instant::now();
        let mut input = Input::default();
        let password = TerminalDiscipline { canonical: true, echo: false, echo_erase: true, erase: Some(0x7f) };
        let editor = TerminalDiscipline { canonical: false, echo: false, echo_erase: false, erase: Some(0x7f) };
        input.accept(1, b"secret\n", false, now).unwrap();
        let mut samples = 0;
        input.wrote(7, now, &mut || { samples += 1; Some(password) });
        assert_eq!(samples, 1);
        assert_eq!((input.muted, input.discipline), (1, password));
        // A line editor runs raw without ECHO and draws its own echo. The
        // writer read its mode just before the write.
        input.accept(2, b"l", false, now).unwrap();
        input.discipline = editor;
        input.wrote(1, now, &mut || Some(editor));
        assert_eq!(input.muted, 1);
        assert_eq!(input.echo_probe.map(|p| p.0), Some(2));
        input.accept(3, b"s", false, now).unwrap();
        input.wrote(1, now, &mut || Some(COOKED));
        assert_eq!((input.muted, input.delivered), (1, 3));
        // One sample per write, however many frames it completes.
        input.accept(4, b"x", false, now).unwrap();
        input.accept(5, b"y", false, now).unwrap();
        let mut samples = 0;
        input.wrote(2, now, &mut || { samples += 1; Some(password) });
        assert_eq!((samples, input.muted), (1, 5));
    }

    /// Issue #245: `IFS= read -r value; stty echo` consumed hidden input and
    /// restored echo before the writer read termios after the write.
    #[test]
    fn muted_when_the_mode_changes_around_the_write() {
        let now = Instant::now();
        let mut input = Input::default();
        let password = TerminalDiscipline { canonical: true, echo: false, echo_erase: true, erase: Some(0x7f) };
        input.accept(1, b"dummy-hidden\n", false, now).unwrap();
        // Read before the write: the prompt is still hidden.
        input.discipline = password;
        input.wrote(13, now, &mut || Some(COOKED));
        assert_eq!((input.muted, input.discipline), (1, COOKED), "the hidden line was reported as echoed");
        assert_eq!(input.echo_probe, None, "no echo is expected for a hidden line");
        // Type-ahead into a prompt that turns ECHO off as it arrives.
        input.accept(2, b"x", false, now).unwrap();
        input.wrote(1, now, &mut || Some(password));
        assert_eq!(input.muted, 2);
        // Echo on both before and after: echoed, and probed.
        input.accept(3, b"y", false, now).unwrap();
        input.discipline = COOKED;
        input.wrote(1, now, &mut || Some(COOKED));
        assert_eq!(input.muted, 2);
        assert_eq!(input.echo_probe.map(|p| p.0), Some(3));
    }

    #[test]
    fn read_from_caps_on_utf8_boundary_and_resets_on_pruned_or_ahead() {
        let mut output = Output::default();
        output.append("a€b".as_bytes(), false, 7, COOKED);
        let out = |end, data: &str| Chunk::Output { end, data: data.into(), fence: 7, discipline: COOKED };
        // "a" is 1 byte, "€" 3: a 2-byte cap stops before the euro sign.
        assert_eq!(output.read_from(Some(0), 2).unwrap(), out(1, "a"));
        // A cap smaller than one code point still makes progress.
        assert_eq!(output.read_from(Some(1), 1).unwrap(), out(4, "€"));
        assert_eq!(output.read_from(Some(4), 64).unwrap(), out(5, "b"));
        assert_eq!(output.read_from(Some(5), 64).unwrap(), Chunk::Empty);
        assert_eq!(
            output.read_from(None, 1).unwrap(),
            Chunk::Reset { reason: SnapshotReason::Initial, end: 5, data: "a€b".into() },
        );
        assert_eq!(
            output.read_from(Some(6), 64).unwrap(),
            Chunk::Reset { reason: SnapshotReason::Ahead, end: 5, data: "a€b".into() },
        );
        let text = "x".repeat(OUTPUT_LIMIT);
        output.append(text.as_bytes(), false, 8, COOKED);
        let Chunk::Reset { reason, end, data } = output.read_from(Some(2), 64).unwrap() else { panic!() };
        assert_eq!((reason, end, data.len()), (SnapshotReason::Pruned, 5 + OUTPUT_LIMIT as u64, OUTPUT_LIMIT));
        assert_eq!(output.marks, VecDeque::from([Mark { end, fence: 8, discipline: COOKED }]), "marks are pruned with the ring");
    }

    #[test]
    fn output_splits_where_the_line_discipline_changes() {
        let password = TerminalDiscipline { canonical: true, echo: false, echo_erase: true, erase: Some(0x7f) };
        let mut output = Output::default();
        // An echoing line, then a prompt printed after `stty -echo`; the
        // fence is the same, so only the discipline separates them.
        output.append(b"$ sudo -k\r\n", false, 3, COOKED);
        output.append("Pass€: ".as_bytes(), false, 3, password);
        output.append(b"!", false, 3, password);
        let first = output.read_from(Some(0), 1 << 16).unwrap();
        assert_eq!(first, Chunk::Output { end: 11, data: "$ sudo -k\r\n".into(), fence: 3, discipline: COOKED });
        let second = output.read_from(Some(11), 1 << 16).unwrap();
        assert_eq!(second, Chunk::Output { end: 21, data: "Pass€: !".into(), fence: 3, discipline: password });
        // A cursor inside the echoing run still stops at the change.
        let Chunk::Output { end, discipline, .. } = output.read_from(Some(4), 1 << 16).unwrap() else { panic!() };
        assert_eq!((end, discipline), (11, COOKED));
        assert_eq!(output.read_from(Some(21), 64).unwrap(), Chunk::Empty);
    }

    /// Kills `pid` when dropped, so a failing test leaves nothing running.
    #[cfg(unix)]
    struct KillOnDrop(i32);
    #[cfg(unix)]
    impl Drop for KillOnDrop {
        fn drop(&mut self) { let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(self.0), nix::sys::signal::Signal::SIGKILL); }
    }
    #[cfg(unix)]
    fn alive(pid: i32) -> bool {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
    }
    /// How long these tests wait for a shell: a hang bound, not a budget.
    #[cfg(unix)]
    const SHELL_HANG: Duration = Duration::from_secs(60);

    /// Opens a terminal whose login shell execs `/bin/sh -c script pidfile`,
    /// and returns its ID and the two PIDs the script writes to `$0`.
    #[cfg(unix)]
    fn stand_in_shell(terminals: &Terminals, dir: &Path, script: &str) -> (String, [i32; 2]) {
        let pidfile = dir.join("pids");
        let opened = terminals.open("stand-in", dir, None, 80, 24, None).unwrap();
        terminals.write(&opened.terminal_id, 1, format!("exec /bin/sh -c '{script}' '{}'\n", pidfile.display()).as_bytes()).unwrap();
        let until = Instant::now() + SHELL_HANG;
        loop {
            let pids = std::fs::read_to_string(&pidfile).ok()
                .and_then(|pids| pids.split(' ').map(|pid| pid.parse().ok()).collect::<Option<Vec<i32>>>());
            if let Some(&[first, second]) = pids.as_deref() { return (opened.terminal_id, [first, second]); }
            assert!(Instant::now() < until, "the stand-in shell never started");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Stopping waits for a shell that is slow to hang up its `&` jobs, so
    /// they still get SIGHUP. The PTY hangup reaches only the shell and the
    /// foreground group; a job in its own process group, as an interactive
    /// shell starts `&` jobs, ends only when the shell forwards SIGHUP as it
    /// exits. This stand-in shell takes 1 s to, twice the 500 ms after which
    /// stop used to kill the shell. The grace is far longer than any host
    /// needs for that, so the wall clock never decides the outcome.
    #[cfg(unix)]
    #[test]
    fn stop_waits_for_a_shell_slow_to_hang_up_its_jobs() {
        const FORWARDS_LATE: &str = "trap \"sleep 1; kill -HUP \\$job; exit 0\" HUP; perl -MPOSIX -e \"setpgid(0, 0); exec @ARGV\" /bin/sh -c \"printf \\\"%s %s\\\" \\$\\$ \\$PPID > \\\"\\$0\\\"; exec sleep 600\" \"$0\" & job=$!; while :; do sleep 1; done";
        for shutdown in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let terminals = Terminals::with_hangup_grace(dir.path(), Duration::from_secs(120)).unwrap();
            let (id, [job, _shell]) = stand_in_shell(&terminals, dir.path(), FORWARDS_LATE);
            let _job = KillOnDrop(job);
            if shutdown { terminals.shutdown(); } else { terminals.close(&id).unwrap(); }
            // Stop returned once the shell exited, which it does after the kill.
            let until = Instant::now() + SHELL_HANG;
            while alive(job) {
                assert!(Instant::now() < until, "after {}, the job of a shell slow to hang up must still get SIGHUP", if shutdown { "shutdown" } else { "close" });
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    /// A shell that ignores the hangup is killed once the grace runs out, and
    /// not before.
    #[cfg(unix)]
    #[test]
    fn stop_kills_a_shell_that_outlasts_the_grace() {
        const IGNORES: &str = "trap \"\" HUP; printf \"%s %s\" $$ $$ > \"$0\"; while :; do sleep 1; done";
        let grace = Duration::from_millis(300);
        for shutdown in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let terminals = Terminals::with_hangup_grace(dir.path(), grace).unwrap();
            let (id, [shell, _]) = stand_in_shell(&terminals, dir.path(), IGNORES);
            let _shell = KillOnDrop(shell);
            let started = Instant::now();
            if shutdown { terminals.shutdown(); } else { terminals.close(&id).unwrap(); }
            assert!(started.elapsed() >= grace, "stop waits out the grace first");
            assert!(!alive(shell), "then kills the shell and reaps it");
        }
    }
}
