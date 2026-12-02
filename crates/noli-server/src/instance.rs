//! One server per server dir: an exclusive lock on `server.lock` (`flock` on
//! Unix, `LockFileEx` on Windows, through [`LockedFile`]), held for the life
//! of the process, and `server.pid` naming the holder. The lock, not the pid
//! file, decides: a crashed server leaves a stale pid file but never a held
//! lock.

use std::fs::File;
use std::path::Path;
use std::time::Duration;

use noli_platform::fs::LockedFile;

use crate::paths::ServerPaths;

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("another Noli server ({}) is already running for this directory", pid_text(.pid))]
    Running { pid: Option<i32> },
    #[error("the previous Noli server ({}) was still shutting down after {} s", pid_text(.pid), .waited.as_secs())]
    StillStopping { pid: Option<i32>, waited: Duration },
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

fn pid_text(pid: &Option<i32>) -> String {
    pid.map_or_else(|| "pid unknown".to_owned(), |pid| format!("pid {pid}"))
}

/// How long a starting server waits for a previous server that is still
/// shutting down. An app-owned server's graceful shutdown is capped at 35 s
/// before it kills its process group, and `noli-server stop` waits 40 s.
pub const PREVIOUS_SERVER_WAIT: Duration = Duration::from_secs(45);
/// Lock probes while waiting: at most 450 over the whole wait.
const PREVIOUS_SERVER_POLL: Duration = Duration::from_millis(100);

/// Held while this process is the server.
#[derive(Debug)]
pub struct InstanceLock {
    // Fields drop in order: the data lock is released before `server.lock`,
    // so a free `server.lock` never leaves this server's data lock held.
    _data_lock: LockedFile,
    _lock: LockedFile,
    pidfile: std::path::PathBuf,
}

impl InstanceLock {
    pub fn acquire(paths: &ServerPaths) -> Result<Self, LockError> {
        let Some(data_lock) = LockedFile::try_lock(open(&paths.data.join("omp-cleanup.lock"))?, false)? else {
            return Err(LockError::Running { pid: read_pid(paths) });
        };
        let Some(lock) = LockedFile::try_lock(open(&paths.lock())?, false)? else {
            return Err(LockError::Running { pid: read_pid(paths) });
        };
        let pid = std::process::id().to_string();
        crate::paths::write_atomic(&paths.pidfile(), format!("{pid}\n").as_bytes(), 0o600)?;
        Ok(Self {
            _data_lock: data_lock,
            _lock: lock,
            pidfile: paths.pidfile(),
        })
    }

    /// [`InstanceLock::acquire`] for a server about to start, which also gets
    /// the [`Startup`] gate: only its holder writes `server.starting`, from
    /// before the instance lock is taken until the socket accepts, so no other
    /// starting process can overwrite or remove its beacon. A second start
    /// while one is starting or waiting is refused at once.
    ///
    /// A previous server still shutting down is waited for, up to `wait`: it
    /// holds `server.lock`, but its socket no longer accepts and it is not
    /// starting. An app quit closes the owner pipe and the app exits at once,
    /// while its server can take seconds to stop agents. Meanwhile the beacon
    /// reports [`StartupPhase::WaitingForPreviousServer`]. A holder that is
    /// serving or starting is another live server and is refused at once.
    /// Blocks; call it from a blocking thread.
    pub fn acquire_for_startup(paths: &ServerPaths, wait: Duration) -> Result<(Self, Startup), LockError> {
        let deadline = std::time::Instant::now() + wait;
        let Some(gate) = LockedFile::try_lock(open(&paths.startup_gate())?, false)? else {
            return Err(LockError::Running { pid: beacon_pid(paths) });
        };
        let mut startup = Startup { beacon: None, _gate: gate, paths: paths.clone() };
        loop {
            match Self::acquire(paths) {
                Err(LockError::Running { .. }) => {}
                acquired => return acquired.map(|lock| (lock, startup)),
            }
            let own = startup.beacon.as_ref().map(|beacon| beacon.token.as_str());
            let pid = match holder(paths, own)? {
                // Released between the failed acquisition and the probe.
                Holder::Released => {
                    if std::time::Instant::now() >= deadline {
                        return Err(LockError::StillStopping { pid: None, waited: wait });
                    }
                    continue;
                }
                Holder::Live(pid) => return Err(LockError::Running { pid }),
                Holder::Stopping(pid) => pid,
            };
            if std::time::Instant::now() >= deadline {
                return Err(LockError::StillStopping { pid, waited: wait });
            }
            if startup.beacon.is_none() {
                tracing::info!(pid, "waiting for the previous server to finish shutting down");
                startup.report(StartupPhase::WaitingForPreviousServer);
            }
            std::thread::sleep(PREVIOUS_SERVER_POLL);
        }
    }
}

/// Who holds this server directory after an acquisition failed.
enum Holder {
    /// Nothing any more: acquire again.
    Released,
    /// A server that accepts or is starting, or another server directory's
    /// server holding the shared data lock.
    Live(Option<i32>),
    /// A server holding `server.lock` whose socket refuses connections and
    /// that is not starting. The socket closes as soon as shutdown begins.
    Stopping(Option<i32>),
}

fn holder(paths: &ServerPaths, own: Option<&str>) -> std::io::Result<Holder> {
    let Some(pid) = running(paths)? else {
        let data = paths.data.join("omp-cleanup.lock");
        return Ok(if held(&data)? { Holder::Live(None) } else { Holder::Released });
    };
    // This process holds the gate, so another fresh beacon comes from a
    // starting server that predates the gate.
    Ok(if listening(&paths.socket()) || starting(paths, pid, own) { Holder::Live(pid) } else { Holder::Stopping(pid) })
}

/// Whether something listens on `socket`. The probe never blocks: a listener
/// that never accepts (its backlog full) cannot hold up the wait.
fn listening(socket: &Path) -> bool {
    noli_platform::ipc::Endpoint::new(socket).accepting()
}

#[cfg(all(test, unix))]
fn connect_nonblocking(socket: &Path) -> nix::Result<std::os::fd::OwnedFd> {
    use nix::fcntl::{FcntlArg, OFlag, fcntl};
    use nix::sys::socket::{AddressFamily, SockFlag, SockType, UnixAddr, connect, socket as open_socket};
    use std::os::fd::AsRawFd;
    let fd = open_socket(AddressFamily::Unix, SockType::Stream, SockFlag::empty(), None)?;
    let flags = OFlag::from_bits_truncate(fcntl(&fd, FcntlArg::F_GETFL)?);
    fcntl(&fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    connect(fd.as_raw_fd(), &UnixAddr::new(socket)?)?;
    Ok(fd)
}

/// A startup beacon naming `pid`, other than this process's own `own`, and
/// refreshed within the owning client's staleness window.
fn starting(paths: &ServerPaths, pid: Option<i32>, own: Option<&str>) -> bool {
    let path = paths.startup_beacon();
    let Ok(text) = noli_platform::fs::read_to_string(&path) else { return false };
    let mut lines = text.lines().map(str::trim);
    let named = lines.next().and_then(|line| line.parse::<i32>().ok());
    let token = lines.nth(1);
    pid.is_some() && named == pid && (own.is_none() || token != own)
        && std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age <= BEACON_FRESH)
}

fn beacon_pid(paths: &ServerPaths) -> Option<i32> {
    noli_platform::fs::read_to_string(paths.startup_beacon()).ok()?.lines().next()?.trim().parse().ok()
}

/// Records why this server is exiting for its owning app, which otherwise sees
/// only the SIGKILL that takes down the server's process group. The lines are
/// this PID, the owner's launch id (`NOLI_OWNER_LAUNCH`) and the message
/// (`noli_client::transport`).
pub fn record_exit_reason(paths: &ServerPaths, launch: &str, message: &str) -> std::io::Result<()> {
    let contents = format!("{}\n{launch}\n{message}\n", std::process::id());
    crate::paths::write_atomic(&paths.exit_reason(), contents.as_bytes(), 0o600)
}

/// Owner-stdin EOF receipt read by `noli_client::transport::local` after the
/// process exits. `server.drain` is separate from crash diagnostics: it holds
/// the launch id and `clean` or `unclean`, one line each, written before the
/// process-group sweep (which prevents using the exit status on Unix).
pub fn record_drain_receipt(paths: &ServerPaths, launch: &str, clean: bool) -> std::io::Result<()> {
    let outcome = if clean { "clean" } else { "unclean" };
    crate::paths::write_atomic(&paths.dir.join("server.drain"), format!("{launch}\n{outcome}\n").as_bytes(), 0o600)
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.pidfile);
    }
}

fn open(path: &Path) -> std::io::Result<File> {
    noli_platform::fs::PrivateOpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

/// The running server's pid, or `None` when no server holds the lock.
pub fn running(paths: &ServerPaths) -> std::io::Result<Option<Option<i32>>> {
    Ok(held(&paths.lock())?.then(|| read_pid(paths)))
}

fn held(path: &Path) -> std::io::Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    // Nobody holds it when the probe gets it; dropping the probe releases it.
    Ok(LockedFile::try_lock(open(path)?, true)?.is_none())
}

fn read_pid(paths: &ServerPaths) -> Option<i32> {
    noli_platform::fs::read_to_string(paths.pidfile())
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// How often a starting server proves it is alive. The owning client
/// (`noli_client::transport`) treats a beacon older than 10 s as stale.
const BEACON_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);
/// The owning client's staleness window (`noli_client::transport::BEACON_FRESH`).
const BEACON_FRESH: Duration = Duration::from_secs(10);

/// What a starting server is doing; the second line of `server.starting`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupPhase {
    Starting,
    /// A Noli or Gateway database has pending migrations.
    UpgradingDatabase,
    /// The previous server for this directory is still shutting down.
    WaitingForPreviousServer,
}

impl StartupPhase {
    fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::UpgradingDatabase => "upgrading_database",
            Self::WaitingForPreviousServer => "waiting_for_previous_server",
        }
    }
}

/// The right to publish `server.starting`, held by one starting server from
/// before it takes the instance lock until its socket accepts; see
/// [`InstanceLock::acquire_for_startup`]. Dropping it removes the beacon,
/// then releases the gate.
pub struct Startup {
    beacon: Option<StartupBeacon>,
    _gate: LockedFile,
    paths: ServerPaths,
}

impl std::fmt::Debug for Startup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Startup").field("beacon", &self.beacon.is_some()).finish_non_exhaustive()
    }
}

impl Startup {
    /// Publishes `phase`, replacing the previous one without removing the
    /// file, so the beacon never lapses. Writes; call from a blocking thread.
    pub fn report(&mut self, phase: StartupPhase) {
        let reported = match &self.beacon {
            Some(beacon) => beacon.set_phase(phase),
            None => StartupBeacon::start(&self.paths, phase).map(|beacon| self.beacon = Some(beacon)),
        };
        if let Err(error) = reported {
            tracing::warn!(%error, "startup beacon unavailable");
        }
    }
}

/// Names this process and its phase in `server.starting` and refreshes its
/// mtime while pre-socket startup (database migrations and their backups)
/// runs, so the owning client keeps waiting instead of killing a slow but live
/// start, and can say why. The third line is a token unique to this beacon:
/// it refreshes and removes the file only while the file still carries it.
/// Dropping it, after the socket is bound or on a startup error, stops the
/// refresh and removes the file.
pub struct StartupBeacon {
    stop: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    path: std::path::PathBuf,
    token: String,
}

impl std::fmt::Debug for StartupBeacon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartupBeacon").field("path", &self.path).finish_non_exhaustive()
    }
}

impl StartupBeacon {
    pub fn start(paths: &ServerPaths, phase: StartupPhase) -> std::io::Result<Self> {
        let path = paths.startup_beacon();
        let token = uuid::Uuid::new_v4().simple().to_string();
        write_beacon(&path, phase, &token)?;
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let (touched, owner) = (path.clone(), token.clone());
        let thread = std::thread::Builder::new()
            .name("noli-startup-beacon".into())
            .spawn(move || {
                while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(BEACON_INTERVAL) {
                    if !owns(&touched, &owner) {
                        tracing::warn!("startup beacon was replaced; no longer refreshing it");
                        break;
                    }
                    let touch = noli_platform::fs::open_options()
                        .write(true)
                        .open(&touched)
                        .and_then(|file| file.set_modified(std::time::SystemTime::now()));
                    if let Err(error) = touch {
                        tracing::warn!(%error, "startup beacon could not be refreshed");
                    }
                }
            })?;
        Ok(Self { stop: Some(stop), thread: Some(thread), path, token })
    }

    fn set_phase(&self, phase: StartupPhase) -> std::io::Result<()> {
        write_beacon(&self.path, phase, &self.token)
    }
}

fn write_beacon(path: &Path, phase: StartupPhase, token: &str) -> std::io::Result<()> {
    let contents = format!("{}\n{}\n{token}\n", std::process::id(), phase.as_str());
    crate::paths::write_atomic(path, contents.as_bytes(), 0o600)
}

/// Whether `path` is the beacon this process wrote with `token`.
fn owns(path: &Path, token: &str) -> bool {
    let Ok(text) = noli_platform::fs::read_to_string(path) else { return false };
    let mut lines = text.lines();
    lines.next().and_then(|pid| pid.trim().parse::<u32>().ok()) == Some(std::process::id())
        && lines.nth(1).map(str::trim) == Some(token)
}

impl Drop for StartupBeacon {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if owns(&self.path, &self.token) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_second_server_is_refused_until_the_first_releases() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServerPaths::new(dir.path().into(), dir.path().into());
        assert_eq!(running(&paths).expect("probe"), None);
        let first = InstanceLock::acquire(&paths).expect("first");
        let me = i32::try_from(std::process::id()).ok();
        match InstanceLock::acquire(&paths) {
            Err(LockError::Running { pid }) => assert_eq!(pid, me),
            other => panic!("second lock: {other:?}"),
        }
        assert_eq!(running(&paths).expect("probe"), Some(me));
        drop(first);
        assert!(!paths.pidfile().exists(), "pid file removed with the lock");
        assert_eq!(running(&paths).expect("probe"), None);
        // A stale pid file from a crash doesn't block the next start.
        std::fs::write(paths.pidfile(), "999999\n").expect("stale pid");
        InstanceLock::acquire(&paths).expect("after a crash");
    }

    fn beacon_lines(paths: &ServerPaths) -> Option<Vec<String>> {
        Some(std::fs::read_to_string(paths.startup_beacon()).ok()?.lines().map(str::to_owned).collect())
    }

    #[test]
    fn startup_beacon_names_this_process_stays_fresh_and_is_removed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServerPaths::new(dir.path().into(), dir.path().into());
        let beacon = StartupBeacon::start(&paths, StartupPhase::UpgradingDatabase).expect("beacon");
        let path = paths.startup_beacon();
        let lines = beacon_lines(&paths).expect("beacon");
        assert_eq!(lines[..2], [std::process::id().to_string(), "upgrading_database".into()]);
        assert_eq!(lines[2], beacon.token);
        let backdated = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::options().write(true).open(&path).expect("open").set_modified(backdated).expect("backdate");
        std::thread::sleep(BEACON_INTERVAL + std::time::Duration::from_millis(500));
        let refreshed = std::fs::metadata(&path).expect("metadata").modified().expect("mtime");
        assert!(refreshed > backdated + std::time::Duration::from_secs(50), "beacon was not refreshed");
        drop(beacon);
        assert!(!path.exists(), "beacon removed once startup ends");
    }

    #[test]
    fn a_beacon_another_writer_replaced_is_neither_refreshed_nor_removed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServerPaths::new(dir.path().into(), dir.path().into());
        let beacon = StartupBeacon::start(&paths, StartupPhase::WaitingForPreviousServer).expect("beacon");
        // Same PID (another thread here, or a reused PID), different token.
        let theirs = format!("{}\nstarting\nsomeone-else\n", std::process::id());
        std::fs::write(paths.startup_beacon(), &theirs).expect("replace");
        let backdated = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::options().write(true).open(paths.startup_beacon()).expect("open").set_modified(backdated).expect("backdate");
        std::thread::sleep(BEACON_INTERVAL + std::time::Duration::from_millis(500));
        let mtime = std::fs::metadata(paths.startup_beacon()).expect("metadata").modified().expect("mtime");
        assert!(mtime < backdated + std::time::Duration::from_secs(1), "another writer's beacon was refreshed");
        drop(beacon);
        assert_eq!(std::fs::read_to_string(paths.startup_beacon()).expect("kept"), theirs);
    }

    fn me() -> Option<i32> {
        i32::try_from(std::process::id()).ok()
    }

    #[test]
    fn a_previous_server_shutting_down_is_waited_for_behind_a_beacon() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServerPaths::new(dir.path().into(), dir.path().into());
        // Holds the lock with its socket closed and no beacon: shutting down.
        let previous = InstanceLock::acquire(&paths).expect("previous");
        let beacon = paths.startup_beacon();
        let started = std::time::Instant::now();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(1));
            let waiting = std::fs::read_to_string(beacon).ok();
            drop(previous);
            waiting
        });
        let (lock, mut startup) = InstanceLock::acquire_for_startup(&paths, Duration::from_secs(10)).expect("after the previous server stops");
        assert!(started.elapsed() >= Duration::from_secs(1));
        let waiting = release.join().expect("release").expect("waiting beacon");
        assert!(waiting.starts_with(&format!("{}\nwaiting_for_previous_server\n", std::process::id())), "{waiting}");
        assert_eq!(running(&paths).expect("probe"), Some(me()));
        // The beacon never lapses between waiting and starting.
        assert_eq!(beacon_lines(&paths).expect("still published")[1], "waiting_for_previous_server");
        startup.report(StartupPhase::Starting);
        assert_eq!(beacon_lines(&paths).expect("starting")[1], "starting");
        drop(startup);
        assert!(!paths.startup_beacon().exists(), "the beacon goes once the socket is bound");
        drop(lock);
    }

    #[test]
    fn a_previous_server_that_never_stops_is_reported_after_the_wait() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServerPaths::new(dir.path().into(), dir.path().into());
        let _previous = InstanceLock::acquire(&paths).expect("previous");
        let started = std::time::Instant::now();
        match InstanceLock::acquire_for_startup(&paths, Duration::from_secs(1)) {
            Err(error @ LockError::StillStopping { .. }) => assert_eq!(
                error.to_string(),
                format!("the previous Noli server (pid {}) was still shutting down after 1 s", std::process::id()),
            ),
            other => panic!("expected a timeout: {other:?}"),
        }
        let waited = started.elapsed();
        assert!(waited >= Duration::from_secs(1) && waited < Duration::from_secs(5), "{waited:?}");
        assert!(!paths.startup_beacon().exists(), "the waiting beacon goes with the failed start");
    }

    #[test]
    fn simultaneous_starts_leave_one_waiter_and_the_winners_beacon_intact() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServerPaths::new(dir.path().into(), dir.path().into());
        let previous = InstanceLock::acquire(&paths).expect("previous");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let (results, outcomes) = std::sync::mpsc::channel();
        let (proceed, gate) = std::sync::mpsc::channel::<()>();
        let gate = std::sync::Arc::new(parking_lot::Mutex::new(gate));
        let starts: Vec<_> = (0..2).map(|_| {
            let (paths, barrier, results, gate) = (paths.clone(), barrier.clone(), results.clone(), gate.clone());
            std::thread::spawn(move || {
                barrier.wait();
                match InstanceLock::acquire_for_startup(&paths, Duration::from_secs(10)) {
                    Ok((lock, mut startup)) => {
                        // Startup continues after the lock, gated by the test.
                        startup.report(StartupPhase::UpgradingDatabase);
                        results.send(Ok(())).expect("send");
                        let _ = gate.lock().recv();
                        drop(startup);
                        drop(lock);
                    }
                    Err(error) => results.send(Err(error)).expect("send"),
                }
            })
        }).collect();
        // The second start is refused at once and writes nothing.
        let refused = outcomes.recv_timeout(Duration::from_secs(5)).expect("one start is refused at once");
        assert!(matches!(refused, Err(LockError::Running { .. })), "{refused:?}");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let waiting = loop {
            if let Some(lines) = beacon_lines(&paths) { break lines; }
            assert!(std::time::Instant::now() < deadline, "the waiter published no beacon");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(waiting[1], "waiting_for_previous_server");
        drop(previous);
        let won = outcomes.recv_timeout(Duration::from_secs(5)).expect("the waiter starts");
        assert!(won.is_ok(), "{won:?}");
        assert_eq!(beacon_lines(&paths).expect("the winner's beacon"), [waiting[0].clone(), "upgrading_database".into(), waiting[2].clone()]);
        // A start during the winner's gated startup is refused and leaves its beacon.
        assert!(matches!(InstanceLock::acquire_for_startup(&paths, Duration::from_secs(10)), Err(LockError::Running { .. })));
        std::thread::sleep(BEACON_INTERVAL + Duration::from_millis(500));
        assert!(starting(&paths, me(), None), "the winner's beacon is still published and fresh");
        proceed.send(()).expect("proceed");
        for start in starts {
            start.join().expect("start");
        }
        assert!(!paths.startup_beacon().exists());
    }

    #[test]
    fn a_serving_or_starting_server_is_refused_at_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServerPaths::new(dir.path().into(), dir.path().into());
        let started = std::time::Instant::now();
        let held = InstanceLock::acquire(&paths).expect("held");
        // Serving: its socket accepts connections.
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let entered = runtime.enter();
        let listener = noli_platform::ipc::LocalListener::bind(noli_platform::ipc::Endpoint::new(paths.socket())).expect("bind");
        match InstanceLock::acquire_for_startup(&paths, Duration::from_secs(10)) {
            Err(error @ LockError::Running { .. }) => assert_eq!(
                error.to_string(),
                format!("another Noli server (pid {}) is already running for this directory", std::process::id()),
            ),
            other => panic!("expected a refusal: {other:?}"),
        }
        drop(listener);
        drop(entered);
        let _ = std::fs::remove_file(paths.socket());
        // Starting (a server predating the gate): a fresh beacon names the holder.
        std::fs::write(paths.pidfile(), "4242\n").expect("pid");
        std::fs::write(paths.startup_beacon(), "4242\nstarting\n").expect("beacon");
        assert!(matches!(
            InstanceLock::acquire_for_startup(&paths, Duration::from_secs(10)),
            Err(LockError::Running { pid: Some(4242) }),
        ));
        drop(held);
        // Only the data lock is held: another server shares the data directory.
        let other = ServerPaths::new(dir.path().join("other"), dir.path().into());
        std::fs::create_dir(&other.dir).expect("other dir");
        let _other = InstanceLock::acquire(&other).expect("other");
        assert!(matches!(
            InstanceLock::acquire_for_startup(&paths, Duration::from_secs(10)),
            Err(LockError::Running { .. }),
        ));
        assert!(started.elapsed() < Duration::from_secs(5), "a live server was waited for");
    }

    #[test]
    fn a_released_holder_is_acquired_again_not_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServerPaths::new(dir.path().into(), dir.path().into());
        // A holder gone between the failed acquisition and the probe.
        assert!(matches!(holder(&paths, None), Ok(Holder::Released)));
        // Dropping a lock releases the data lock first, so this server's
        // `server.lock` is never free while its data lock is still held.
        let lock = InstanceLock::acquire(&paths).expect("lock");
        assert!(matches!(holder(&paths, None), Ok(Holder::Stopping(_))));
        drop(lock);
        assert!(matches!(holder(&paths, None), Ok(Holder::Released)));
    }

    // Unix only: it fills a socket backlog; a pipe has no backlog to fill.
    #[cfg(unix)]
    #[test]
    fn a_listener_that_never_accepts_cannot_hold_up_the_wait() {
        use nix::sys::socket::{AddressFamily, Backlog, SockFlag, SockType, UnixAddr, bind, listen, socket};
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServerPaths::new(dir.path().into(), dir.path().into());
        let _held = InstanceLock::acquire(&paths).expect("held");
        let listener = socket(AddressFamily::Unix, SockType::Stream, SockFlag::empty(), None).expect("socket");
        bind(listener.as_raw_fd(), &UnixAddr::new(&paths.socket()).expect("addr")).expect("bind");
        listen(&listener, Backlog::new(0).expect("backlog")).expect("listen");
        // Fill its backlog; it never accepts.
        let mut pending = Vec::new();
        while pending.len() < 1024 && let Ok(fd) = connect_nonblocking(&paths.socket()) {
            pending.push(fd);
        }
        let started = std::time::Instant::now();
        let _ = listening(&paths.socket());
        assert!(started.elapsed() < Duration::from_secs(1), "the probe blocked");
        let outcome = InstanceLock::acquire_for_startup(&paths, Duration::from_secs(1));
        assert!(matches!(outcome, Err(LockError::Running { .. } | LockError::StillStopping { .. })), "{outcome:?}");
        assert!(started.elapsed() < Duration::from_secs(5), "the wait outlasted its deadline");
    }

    #[test]
    fn an_exit_reason_names_this_process_and_launch() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServerPaths::new(dir.path().into(), dir.path().into());
        record_exit_reason(&paths, "launch-1", "noli-server: the database could not be opened").expect("record");
        assert_eq!(
            std::fs::read_to_string(paths.exit_reason()).expect("read"),
            format!("{}\nlaunch-1\nnoli-server: the database could not be opened\n", std::process::id()),
        );
    }
}
