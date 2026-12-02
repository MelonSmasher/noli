//! This device's server over its local socket (a Unix socket, or the
//! current-user named pipe derived from its path on Windows): either an
//! app-owned bundled server this process starts and stops, or an
//! independent one it only connects to. Desktop only: mobile clients never
//! start or own a server.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use noli_platform::ipc::{Endpoint, LocalStream};
use noli_platform::process::{ProcessGroup, Stop};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Child;

use super::{ByteStream, ConnectError, StageFn, Transport};
use crate::bundle::BundledServers;
use crate::state::ConnectStage;

async fn connect_local(endpoint: &Endpoint) -> Result<LocalStream, std::io::Error> {
    tokio::time::timeout(Duration::from_secs(5), noli_platform::ipc::connect(endpoint))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out"))?
}

/// Socket deadline for an owned server that shows no sign of startup work.
const SOCKET_DEADLINE: Duration = READINESS_BUDGET;
/// A beacon refreshed within this window proves startup work is still running.
/// The server refreshes every 2 s (`noli_server::instance::StartupBeacon`).
const BEACON_FRESH: Duration = Duration::from_secs(10);
/// Bounds a start that keeps its beacon alive but never opens its socket.
const STARTUP_CAP: Duration = Duration::from_secs(3600);

/// The stage a fresh `server.starting` naming `pid` reports. Its first line is
/// the PID, the optional second line the phase. Database migrations (minutes)
/// and waiting for a previous server to stop (under a minute) both run before
/// the socket is bound.
fn startup_beacon(server_dir: &std::path::Path, pid: Option<u32>) -> Option<ConnectStage> {
    let path = server_dir.join("server.starting");
    let text = noli_platform::fs::read_to_string(&path).ok()?;
    let mut lines = text.lines();
    let written = lines.next()?.trim().parse::<u32>().ok()?;
    if Some(written) != pid {
        return None;
    }
    let age = std::fs::metadata(&path).and_then(|meta| meta.modified()).ok()?.elapsed().ok()?;
    (age <= BEACON_FRESH).then(|| match lines.next().map(str::trim) {
        Some("upgrading_database") => ConnectStage::UpgradingDatabase,
        Some("waiting_for_previous_server") => ConnectStage::WaitingForPreviousServer,
        _ => ConnectStage::StartingServer,
    })
}

/// Why the owned server started as `launch` failed, from `server.error`
/// (lines: its PID, its `NOLI_OWNER_LAUNCH` id, the message;
/// `noli_server::instance::record_exit_reason`). The server writes it before
/// killing its own process group, so its exit status is only SIGKILL. The
/// launch id is unique to each spawn, so an earlier launch's reason is never
/// attributed to this one, even under a reused PID. Consumed once read.
async fn exit_reason(server_dir: &std::path::Path, launch: &str) -> Option<String> {
    let path = server_dir.join("server.error");
    let text = noli_platform::fs::read_to_string_async(&path).await.ok()?;
    let mut lines = text.splitn(3, '\n');
    let (_pid, written, message) = (lines.next()?, lines.next()?, lines.next()?);
    if written.trim() != launch {
        return None;
    }
    let _ = tokio::fs::remove_file(&path).await;
    let message = message.trim();
    let message = message.strip_prefix("noli-server: ").unwrap_or(message);
    (!message.is_empty()).then(|| message.to_owned())
}

/// Read the post-EOF result for this exact child. Exit status (even 0) is
/// not an acknowledgement; on Unix the server sweeps its own process group.
async fn drain_receipt(server_dir: &std::path::Path, launch: &str) -> std::io::Result<()> {
    let path = server_dir.join("server.drain");
    let missing = || std::io::Error::other(
        "The bundled server could not confirm a safe shutdown. Wait for it to reconnect, then retry the update. See logs/server.log if this persists.",
    );
    let mut text = String::new();
    noli_platform::fs::open_async(&path).await.map_err(|_| missing())?
        .take(64).read_to_string(&mut text).await.map_err(|_| missing())?;
    let (written, outcome) = text.split_once('\n').ok_or_else(missing)?;
    if launch.is_empty() || written != launch { return Err(missing()); }
    let _ = tokio::fs::remove_file(path).await;
    match outcome {
        "clean\n" => Ok(()),
        "unclean\n" => Err(std::io::Error::other(
            "The bundled server could not finish shutting down safely. Wait for it to reconnect, finish active agent and terminal work, then retry the update. See logs/server.log for details.",
        )),
        _ => Err(missing()),
    }
}

// ---------------------------------------------------------------------------
// This device
// ---------------------------------------------------------------------------

/// A local connection, explicitly either app-owned or connect-only.
/// Owned servers run in the foreground and receive EOF on their private
/// control pipe when the owner shuts down or crashes.
#[derive(Debug)]
pub struct LocalSocket {
    socket: Endpoint,
    owned: Option<OwnedLocal>,
}

#[derive(Debug)]
struct OwnedLocal {
    server_dir: PathBuf,
    data_dir: PathBuf,
    bundles: Arc<BundledServers>,
    child: tokio::sync::Mutex<Option<OwnedProcess>>,
    stopped: std::sync::atomic::AtomicBool,
    updating: std::sync::atomic::AtomicBool,
    stop: tokio::sync::Notify,
}

#[derive(Debug)]
struct OwnedProcess {
    process: Child,
    launch: String,
    /// The server and everything it starts, when this process started it
    /// directly. A Flatpak host server is in flatpak-spawn's group instead.
    group: Option<ProcessGroup>,
    // The host server PID differs from the sandbox flatpak-spawn PID. Obtain
    // it only from our private wrapper's pipe, never adopt server.pid itself.
    server_pid: Option<u32>,
}

async fn read_host_pid(output: impl AsyncRead + Unpin) -> std::io::Result<u32> {
    let mut output = output.take(12);
    let mut pid = 0_u32;
    let mut digits = 0;
    loop {
        let byte = output.read_u8().await?;
        if byte == b'\n' && digits > 0 && pid > 1 { return Ok(pid); }
        if !byte.is_ascii_digit() { return Err(std::io::Error::other("Invalid host PID handshake")); }
        pid = pid.checked_mul(10).and_then(|pid| pid.checked_add(u32::from(byte - b'0')))
            .ok_or_else(|| std::io::Error::other("Host PID overflow"))?;
        digits += 1;
    }
}

impl LocalSocket {
    /// Own a bundled foreground server. These paths must be private to the
    /// application, not an independently deployed server's directories.
    pub fn owned(server_dir: PathBuf, data_dir: PathBuf, bundles: Arc<BundledServers>) -> Self {
        Self {
            socket: Endpoint::new(server_dir.join("server.sock")),
            owned: Some(OwnedLocal {
                server_dir,
                data_dir,
                bundles,
                child: tokio::sync::Mutex::new(None),
                stopped: std::sync::atomic::AtomicBool::new(false),
                updating: std::sync::atomic::AtomicBool::new(false),
                stop: tokio::sync::Notify::new(),
            }),
        }
    }

    /// Connect to an independent server without starting or stopping it.
    pub fn connect_only(socket: PathBuf) -> Self {
        Self {
            socket: Endpoint::new(socket),
            owned: None,
        }
    }

    pub fn socket_path(&self) -> PathBuf {
        self.socket.path().to_owned()
    }

    pub(crate) fn update_fenced(&self) -> bool {
        self.owned.as_ref().is_some_and(|owned| owned.updating.load(std::sync::atomic::Ordering::SeqCst))
    }

    pub(crate) fn fence_update(&self) {
        if let Some(owned) = &self.owned {
            owned.updating.store(true, std::sync::atomic::Ordering::SeqCst);
            owned.stop.notify_one();
        }
    }

    /// EOF requests shutdown. Only the exited child's matching clean receipt
    /// acknowledges the drain; unlike ordinary quit this never sends a kill.
    pub(crate) async fn drain_for_update(&self, budget: Duration) -> std::io::Result<()> {
        let Some(owned) = &self.owned else { return Ok(()); };
        self.fence_update();
        let deadline = tokio::time::Instant::now() + budget;
        let timed_out = || std::io::Error::other("The bundled server did not acknowledge safe shutdown before the deadline.");
        let child = tokio::time::timeout_at(deadline, async { owned.child.lock().await.take() }).await.map_err(|_| timed_out())?;
        let Some(mut running) = child else {
            return Err(std::io::Error::other("The bundled server is not running. Wait for it to reconnect, then retry the update."));
        };
        running.process.stdin.take();
        match tokio::time::timeout_at(deadline, running.process.wait()).await {
            Ok(Ok(_)) => tokio::time::timeout_at(deadline, drain_receipt(&owned.server_dir, &running.launch))
                .await.map_err(|_| timed_out())?,
            waited => {
                // No replacement or force-kill. Normal reconnect can reap
                // and restart it after it finishes quiescing on its own.
                owned.child.lock().await.replace(running);
                Err(match waited { Ok(Err(error)) => error, _ => timed_out() })
            }
        }
    }

    pub(crate) fn resume_after_update(&self) {
        if let Some(owned) = &self.owned {
            owned.updating.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

async fn stop_local_child(child: &mut Option<OwnedProcess>) {
    if let Some(owned) = child.take() {
        let mut child = owned.process;
        // Closing the sole writer requests graceful shutdown. It also works
        // before the server has finished starting and cannot signal a reused PID.
        child.stdin.take();
        if tokio::time::timeout(Duration::from_secs(40), child.wait())
            .await
            .is_err()
        {
            tracing::warn!("owned local server exceeded graceful shutdown deadline");
            if let Some(group) = &owned.group {
                // The server and the agents and tools it started.
                let _ = group.stop(Stop::Kill);
            }
            let _ = child.kill().await;
        }
    }
}

#[async_trait]
impl Transport for LocalSocket {
    fn describe(&self) -> String {
        "this device".into()
    }

    async fn prepare(&self, stage: StageFn<'_>) -> Result<(), ConnectError> {
        let Some(owned) = &self.owned else {
            return Ok(());
        };
        let mut child = owned.child.lock().await;
        if self.update_fenced() {
            return Err(ConnectError::fatal("update_fence", "The app is preparing a desktop update."));
        }
        if owned.stopped.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ConnectError::fatal(
                "stopped",
                "Local server owner has stopped.",
            ));
        }
        if let Some(running) = child.as_mut() {
            match running.process.try_wait() {
                Ok(None) if running.process.stdin.is_some() => return Ok(()),
                Ok(None) => return Err(ConnectError::transient("local_draining", "The bundled server is still finishing its shutdown.")),
                Ok(Some(_)) => {
                    child.take();
                }
                Err(e) => {
                    stop_local_child(&mut child).await;
                    return Err(ConnectError::transient("start_failed", e.to_string()));
                }
            }
        }
        // Never adopt a process merely because it answers at our path.
        if connect_local(&self.socket).await.is_ok() {
            return Err(ConnectError::fatal(
                "server_in_use",
                "Another server is using the app's local socket.",
            ));
        }
        stage(ConnectStage::StartingServer);
        let bundle = owned
            .bundles
            .this_device()
            .map_err(|reason| ConnectError::fatal("no_bundle", reason))?;
        std::fs::create_dir_all(owned.server_dir.join("logs"))
            .map_err(|e| ConnectError::transient("start_failed", e.to_string()))?;
        let host = crate::flatpak::active();
        // An environment variable, not a flag: an older bundled server rejects
        // unknown flags.
        let launch = uuid::Uuid::new_v4().simple().to_string();
        let mut cmd = if host {
            let executable = crate::flatpak::host_path(&bundle)
                .map_err(|e| ConnectError::fatal("flatpak_host_unavailable", e.to_string()))?;
            let mut command = crate::flatpak::host_command();
            command.arg("--watch-bus")
                .arg(format!("--env=NOLI_SERVER_DIR={}", owned.server_dir.display()))
                .arg(format!("--env=NOLI_DATA_DIR={}", owned.data_dir.display()))
                .arg(format!("--env=NOLI_OWNER_LAUNCH={launch}"))
                .args(["/bin/sh", "-c", "printf '%s\\n' \"$$\"; exec \"$@\" >/dev/null", "noli-owned-server"])
                .arg(executable);
            tokio::process::Command::from(command)
        } else {
            let mut command = tokio::process::Command::new(&bundle);
            crate::appimage::clean_environment(command.as_std_mut());
            command.env("NOLI_SERVER_DIR", &owned.server_dir)
                .env("NOLI_DATA_DIR", &owned.data_dir)
                .env("NOLI_OWNER_LAUNCH", &launch);
            command
        };
        cmd.args(["serve", "--owner-stdin"])
            .stdin(Stdio::piped())
            .stdout(if host { Stdio::piped() } else { Stdio::null() })
            .stderr(Stdio::inherit());
        let (process, group) = if host {
            (cmd.spawn(), None)
        } else {
            // On Unix the server would also lead its own group before
            // starting agents; starting it as one lets Windows use a Job Object.
            match ProcessGroup::spawn(&mut cmd) {
                Ok((process, group)) => (Ok(process), Some(group)),
                Err(error) => (Err(error), None),
            }
        };
        let process = process.map_err(|e| ConnectError::transient("start_failed", e.to_string()))?;
        let server_pid = if host { None } else { process.id() };
        *child = Some(OwnedProcess { process, launch, group, server_pid });
        if host {
            let handshake = async {
                let stdout = child.as_mut().and_then(|running| running.process.stdout.take())
                    .ok_or_else(|| std::io::Error::other("Host PID pipe is missing"))?;
                read_host_pid(stdout).await
            };
            match tokio::time::timeout(Duration::from_secs(10), handshake).await {
                Ok(Ok(pid)) => {
                    if let Some(running) = child.as_mut() { running.server_pid = Some(pid); }
                }
                outcome => {
                    stop_local_child(&mut child).await;
                    let reason = match outcome {
                        Ok(Err(error)) => error.to_string(),
                        _ => "Host server PID handshake timed out".into(),
                    };
                    return Err(ConnectError::transient("flatpak_host_start_failed", reason));
                }
            }
        }
        let started = tokio::time::Instant::now();
        let cap = started + STARTUP_CAP;
        let mut deadline = started + SOCKET_DEADLINE;
        let mut shown = ConnectStage::StartingServer;
        let mut delays = readiness_backoff();
        loop {
            if self.update_fenced() {
                return Err(ConnectError::fatal("update_fence", "The app is preparing a desktop update."));
            }
            if owned.stopped.load(std::sync::atomic::Ordering::SeqCst) {
                stop_local_child(&mut child).await;
                return Err(ConnectError::fatal(
                    "stopped",
                    "Local server owner has stopped.",
                ));
            }
            if let Some(running) = child.as_mut() {
                match running.process.try_wait() {
                    Ok(Some(status)) => {
                        let reason = match exit_reason(&owned.server_dir, &running.launch).await {
                            Some(message) => format!("Owned server failed: {message}"),
                            None => format!("Owned server exited ({status}); see logs/server.log."),
                        };
                        child.take();
                        return Err(ConnectError::transient("start_failed", reason));
                    }
                    Err(e) => {
                        stop_local_child(&mut child).await;
                        return Err(ConnectError::transient("start_failed", e.to_string()));
                    }
                    Ok(None) => {
                        let pid_matches =
                            noli_platform::fs::read_to_string_async(owned.server_dir.join("server.pid"))
                                .await
                                .ok()
                                .and_then(|s| s.trim().parse::<u32>().ok())
                                == running.server_pid;
                        if pid_matches && connect_local(&self.socket).await.is_ok() {
                            return Ok(());
                        }
                    }
                }
            }
            let now = tokio::time::Instant::now();
            let beacon = startup_beacon(&owned.server_dir, child.as_ref().and_then(|running| running.server_pid));
            if let Some(phase) = beacon && phase != shown {
                shown = phase;
                stage(phase);
            }
            if now >= deadline && now < cap && beacon.is_some() {
                deadline = (now + BEACON_FRESH).min(cap);
            }
            if now >= deadline {
                stop_local_child(&mut child).await;
                return Err(ConnectError::transient(
                    "start_failed",
                    "Owned server did not open its socket; see logs/server.log.",
                ));
            }
            let delay = delays.next().unwrap_or(READINESS_MAX_DELAY);
            tokio::select! {
                () = tokio::time::sleep(delay) => {},
                () = owned.stop.notified() => {},
            }
        }
    }

    async fn connect(&self) -> Result<Box<dyn ByteStream>, ConnectError> {
        let stream = connect_local(&self.socket).await.map_err(|e| {
            ConnectError::transient(
                "server_unreachable",
                format!("Nothing answers on {}: {e}", self.socket),
            )
        })?;
        Ok(Box::new(stream))
    }

    async fn shutdown(&self) {
        if let Some(owned) = &self.owned {
            owned
                .stopped
                .store(true, std::sync::atomic::Ordering::SeqCst);
            owned.stop.notify_one();
            stop_local_child(&mut *owned.child.lock().await).await;
        }
    }
}

/// How long an owned server may take to open its socket.
const READINESS_BUDGET: Duration = Duration::from_secs(30);
const READINESS_MAX_DELAY: Duration = Duration::from_millis(250);

/// Readiness has no push signal from the server, so its pid file and socket
/// are polled with backoff: 25 ms doubling to 250 ms (about 130 probes over the
/// 30 s budget rather than 600 at a fixed 50 ms; readiness is noticed at most
/// 250 ms late).
fn readiness_backoff() -> impl Iterator<Item = Duration> {
    std::iter::successors(Some(Duration::from_millis(25)), |delay| Some((*delay * 2).min(READINESS_MAX_DELAY)))
}

#[cfg(test)]
mod flatpak_tests {
    use super::*;

    #[test]
    fn readiness_polling_backs_off_and_stays_bounded() {
        let delays: Vec<_> = readiness_backoff().take(7).map(|delay| delay.as_millis()).collect();
        assert_eq!(delays, [25, 50, 100, 200, 250, 250, 250], "doubling from 25 ms, capped at 250 ms");
        // Probes a server that never opens its socket gets in the 30 s budget.
        let mut elapsed = Duration::ZERO;
        let probes = readiness_backoff().take_while(|delay| { elapsed += *delay; elapsed <= READINESS_BUDGET }).count() + 1;
        assert!(probes <= 130, "{probes} probes, previously 600 at a fixed 50 ms");
    }

    #[tokio::test]
    async fn host_pid_handshake_is_bounded_and_strict() {
        for valid in [b"2\n".as_slice(), b"123456\n", b"4294967295\n"] {
            assert!(read_host_pid(valid).await.is_ok());
        }
        for invalid in [b"\n".as_slice(), b"0\n", b"1\n", b"-5\n", b"12x\n", b"4294967296\n", b"123", b"000000000000000000000000000000002\n"] {
            assert!(read_host_pid(invalid).await.is_err(), "{invalid:?}");
        }
        // Consume only our identity line, never subsequent server output.
        let mut output = b"42\nprivate-output".as_slice();
        assert_eq!(read_host_pid(&mut output).await.unwrap(), 42);
        assert_eq!(output, b"private-output");
    }

    #[tokio::test]
    async fn host_owner_shutdown_closes_stdin_without_signalling_announced_pid() {
        let mut independent = tokio::process::Command::new("/bin/sh")
            .args(["-c", "exec sleep 60"])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .kill_on_drop(true).spawn().unwrap();
        let process = tokio::process::Command::new("/bin/sh")
            .args(["-c", "while IFS= read -r line; do :; done"])
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
            .spawn().unwrap();
        // Announced IDs are readiness evidence only, not a signalling handle.
        let mut owned = Some(OwnedProcess { process, launch: String::new(), group: None, server_pid: independent.id() });
        tokio::time::timeout(Duration::from_secs(5), stop_local_child(&mut owned)).await.unwrap();
        assert!(owned.is_none());
        assert!(independent.try_wait().unwrap().is_none());
        independent.kill().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn update_drain_never_kills_a_stuck_child_or_stops_an_external_process() {
        let temp = tempfile::tempdir().unwrap();
        let start = || tokio::process::Command::new("/bin/sh")
            .args(["-c", "exec sleep 60"])
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true).spawn().unwrap();
        let mut external = start();
        let independent = LocalSocket::connect_only(temp.path().join("external.sock"));
        assert!(independent.drain_for_update(Duration::ZERO).await.is_ok());
        assert!(external.try_wait().unwrap().is_none());

        let socket = LocalSocket::owned(temp.path().into(), temp.path().into(), Arc::new(BundledServers::new(temp.path())));
        let slot = &socket.owned.as_ref().unwrap().child;
        let process = start();
        slot.lock().await.replace(OwnedProcess { server_pid: process.id(), process, launch: String::new(), group: None });
        assert!(socket.drain_for_update(Duration::from_millis(20)).await.is_err());
        assert!(socket.update_fenced());
        assert!(slot.lock().await.as_mut().unwrap().process.try_wait().unwrap().is_none());
        socket.resume_after_update();
        assert!(!socket.update_fenced());
        assert!(external.try_wait().unwrap().is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn update_drain_requires_its_own_clean_receipt_and_leaves_external_server_running() {
        let temp = tempfile::tempdir().unwrap();
        let mut external = tokio::process::Command::new("/bin/sh")
            .args(["-c", "while IFS= read -r line; do :; done"])
            .stdin(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let independent = LocalSocket::connect_only(temp.path().join("external.sock"));
        let socket = LocalSocket::owned(temp.path().into(), temp.path().into(), Arc::new(BundledServers::new(temp.path())));
        let slot = &socket.owned.as_ref().unwrap().child;
        for (script, expected_error) in [
            ("exit 0", Some("could not confirm a safe shutdown")),
            ("printf 'this-launch\\nunclean\\n' > server.drain", Some("could not finish shutting down safely")),
            ("printf 'earlier-launch\\nclean\\n' > server.drain", Some("could not confirm a safe shutdown")),
            ("printf 'this-launch\\nclean\\n' > server.drain; kill -KILL $$", None),
        ] {
            let process = tokio::process::Command::new("/bin/sh")
                .args(["-c", &format!("while IFS= read -r line; do :; done; {script}")])
                .current_dir(temp.path()).stdin(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
            slot.lock().await.replace(OwnedProcess { server_pid: external.id(), process, launch: "this-launch".into(), group: None });
            let result = socket.drain_for_update(Duration::from_secs(5)).await;
            if let Some(expected) = expected_error {
                assert!(result.unwrap_err().to_string().contains(expected), "{script}");
                // A quick retry before reconnect cannot skip a failed drain.
                assert!(socket.drain_for_update(Duration::from_secs(5)).await.unwrap_err().to_string().contains("is not running"));
            } else {
                result.unwrap();
            }
            assert!(slot.lock().await.is_none(), "the owned child was reaped");
            socket.resume_after_update();
            assert!(!socket.update_fenced());
            assert!(independent.drain_for_update(Duration::ZERO).await.is_ok());
            assert!(external.try_wait().unwrap().is_none());
        }
        assert!(!temp.path().join("server.drain").exists());
    }
}

#[cfg(test)]
mod startup_beacon_tests {
    use super::*;

    #[test]
    fn only_a_fresh_beacon_naming_the_spawned_child_extends_startup_and_reports_its_phase() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.starting");
        let starting = Some(ConnectStage::StartingServer);
        assert_eq!(startup_beacon(dir.path(), Some(41)), None, "no beacon");
        // Servers from before phases wrote only the PID.
        std::fs::write(&path, "41\n").unwrap();
        assert_eq!(startup_beacon(dir.path(), Some(41)), starting);
        std::fs::write(&path, "41\nupgrading_database\n").unwrap();
        assert_eq!(startup_beacon(dir.path(), Some(41)), Some(ConnectStage::UpgradingDatabase));
        std::fs::write(&path, "41\nwaiting_for_previous_server\n").unwrap();
        assert_eq!(startup_beacon(dir.path(), Some(41)), Some(ConnectStage::WaitingForPreviousServer));
        std::fs::write(&path, "41\nstarting\n").unwrap();
        assert_eq!(startup_beacon(dir.path(), Some(41)), starting);
        assert_eq!(startup_beacon(dir.path(), Some(42)), None, "another server's beacon");
        assert_eq!(startup_beacon(dir.path(), None), None, "unannounced child");
        let stale = std::time::SystemTime::now() - BEACON_FRESH - Duration::from_secs(1);
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(stale).unwrap();
        assert_eq!(startup_beacon(dir.path(), Some(41)), None, "a hung start stops refreshing");
    }

    #[tokio::test]
    async fn only_this_launchs_exit_reason_is_reported_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.error");
        assert_eq!(exit_reason(dir.path(), "launch-b").await, None, "no reason recorded");
        // The same PID (reused) but an earlier launch.
        std::fs::write(&path, "41\nlaunch-a\nnoli-server: an earlier server's failure\n").unwrap();
        assert_eq!(exit_reason(dir.path(), "launch-b").await, None, "an earlier launch's reason");
        assert!(path.exists(), "another launch's reason is left alone");
        std::fs::write(&path, "41\nlaunch-b\nnoli-server: the database could not be opened: disk I/O error\n").unwrap();
        assert_eq!(exit_reason(dir.path(), "launch-b").await.as_deref(), Some("the database could not be opened: disk I/O error"));
        assert!(!path.exists(), "a reported reason is consumed");
    }
}

/// [`LocalSocket::prepare`] against a scripted stand-in for the bundled server.
/// Unix only: the stand-ins are `sh` scripts.
#[cfg(all(test, unix))]
mod owned_start_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Fixture {
        _dir: tempfile::TempDir,
        server_dir: PathBuf,
        socket: LocalSocket,
    }

    /// Every stand-in accepts only `serve --owner-stdin`, the arguments every
    /// released server accepts, and rejects anything else as clap does, so a
    /// launch that an older bundled server would refuse fails these tests.
    const OLDER_SERVER_ARGUMENTS: &str = concat!(
        "if [ \"$#\" -ne 2 ] || [ \"$1\" != serve ] || [ \"$2\" != --owner-stdin ]; then\n",
        "  echo \"error: unexpected argument in: $*\" >&2; exit 2\n",
        "fi\n",
    );

    fn fixture(script: &str) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let bundles = dir.path().join("bundles");
        std::fs::create_dir(&bundles).unwrap();
        let (os, arch) = crate::bundle::normalize_platform(std::env::consts::OS, std::env::consts::ARCH).unwrap();
        let server = bundles.join(format!("noli-server-{os}-{arch}"));
        std::fs::write(&server, format!("#!/bin/sh\n{OLDER_SERVER_ARGUMENTS}cd \"$NOLI_SERVER_DIR\" || exit 1\n{script}")).unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
        let server_dir = dir.path().join("server");
        let socket = LocalSocket::owned(server_dir.clone(), dir.path().join("data"), Arc::new(BundledServers::new(bundles)));
        Fixture { _dir: dir, server_dir, socket }
    }

    #[tokio::test]
    async fn a_server_that_accepts_only_the_released_arguments_starts() {
        // A newer app launching an older bundled server, which knows no launch id.
        let fixture = fixture(concat!(
            "printf '%s\\n' $$ > server.pid\n",
            "while IFS= read -r line; do :; done\n",
        ));
        let server_dir = fixture.server_dir.clone();
        let listener = tokio::spawn(async move {
            while !server_dir.join("server.pid").exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            tokio::net::UnixListener::bind(server_dir.join("server.sock")).unwrap()
        });
        let prepared = tokio::time::timeout(Duration::from_secs(20), fixture.socket.prepare(&|_| {})).await.unwrap();
        assert_eq!(prepared, Ok(()));
        let _listener = listener.await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), fixture.socket.shutdown()).await.unwrap();
    }

    #[tokio::test]
    async fn a_server_waiting_for_its_predecessor_keeps_the_app_waiting_then_connects() {
        // Reports the wait as the real server does, then announces itself.
        let fixture = fixture(concat!(
            "printf '%s\\nwaiting_for_previous_server\\n' $$ > server.starting\n",
            "sleep 1\n",
            "printf '%s\\nstarting\\n' $$ > server.starting\n",
            "sleep 0.5\n",
            "printf '%s\\n' $$ > server.pid\n",
            "rm -f server.starting\n",
            "while IFS= read -r line; do :; done\n",
        ));
        // The test opens the socket for the script once it names itself.
        let server_dir = fixture.server_dir.clone();
        let listener = tokio::spawn(async move {
            while !server_dir.join("server.pid").exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            tokio::net::UnixListener::bind(server_dir.join("server.sock")).unwrap()
        });
        let stages = parking_lot::Mutex::new(Vec::new());
        let record = |stage: ConnectStage| stages.lock().push(stage);
        let prepared = tokio::time::timeout(Duration::from_secs(20), fixture.socket.prepare(&record)).await.unwrap();
        assert_eq!(prepared, Ok(()));
        assert_eq!(
            *stages.lock(),
            [ConnectStage::StartingServer, ConnectStage::WaitingForPreviousServer, ConnectStage::StartingServer],
        );
        let _listener = listener.await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), fixture.socket.shutdown()).await.unwrap();
    }

    #[tokio::test]
    async fn a_failed_start_reports_the_servers_reason_instead_of_its_sigkill() {
        // As `serve --owner-stdin` does: record the reason under its
        // `NOLI_OWNER_LAUNCH`, then SIGKILL its group.
        let fixture = fixture(concat!(
            "printf '%s\\n%s\\nnoli-server: the previous Noli server (pid 7) was still shutting down after 45 s\\n' $$ \"$NOLI_OWNER_LAUNCH\" > server.error\n",
            "kill -9 $$\n",
        ));
        let error = tokio::time::timeout(Duration::from_secs(20), fixture.socket.prepare(&|_| {})).await.unwrap().unwrap_err();
        assert_eq!(error.code, "start_failed");
        assert_eq!(error.reason, "Owned server failed: the previous Noli server (pid 7) was still shutting down after 45 s");
        assert!(!fixture.server_dir.join("server.error").exists());
        fixture.socket.shutdown().await;
    }

    #[tokio::test]
    async fn a_stale_reason_naming_the_same_pid_is_not_reported_for_a_new_launch() {
        // An earlier launch's reason under this very PID, then a kill without a new reason.
        let fixture = fixture(concat!(
            "printf '%s\\nan-earlier-launch\\nnoli-server: an earlier failure\\n' $$ > server.error\n",
            "kill -9 $$\n",
        ));
        let error = tokio::time::timeout(Duration::from_secs(20), fixture.socket.prepare(&|_| {})).await.unwrap().unwrap_err();
        assert_eq!(error.code, "start_failed");
        assert!(error.reason.starts_with("Owned server exited (signal: 9"), "{}", error.reason);
        assert!(fixture.server_dir.join("server.error").exists(), "another launch's reason is left alone");
        fixture.socket.shutdown().await;
    }
}
