//! Local server lifecycle and app-owned mesh enrollment/pairing commands.

use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use noli_server::paths::ServerPaths;
use noli_server::{Config, SERVER_VERSION, instance, secrets};
use noli_ui_api::SecretStoreKind;

#[cfg(unix)]
mod ssh_proxy;

/// How long `start` waits for the socket, and `stop` for the exit.
const START_TIMEOUT: Duration = Duration::from_secs(30);
const STOP_TIMEOUT: Duration = Duration::from_secs(40);

#[derive(Debug, Parser)]
#[command(
    name = "noli-server",
    about = "Runs this machine's Noli server.",
    disable_version_flag = true
)]
struct Cli {
    /// Prints `noli-server <version>`.
    #[arg(long)]
    version: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Carries raw SSH stdin/stdout through the private mesh helper only.
    SshProxy {
        #[arg(long)]
        control: std::path::PathBuf,
        #[arg(long)]
        instance: String,
    },
    /// Runs the server in the foreground until SIGTERM or SIGINT.
    Serve {
        /// `keychain` or `file`. Default: keychain on macOS, file on Linux.
        /// Also `NOLI_SECRET_STORE`.
        #[arg(long)]
        secret_store: Option<String>,
        /// Set by `start`: leave the caller's session (and terminal) first.
        #[arg(long, hide = true)]
        detached: bool,
        /// App-owned mode: shut down gracefully when the stdin control pipe closes.
        #[arg(long, hide = true, conflicts_with = "detached")]
        owner_stdin: bool,
    },
    /// Starts the server in the background unless it is running, then
    /// prints its socket path.
    Start {
        #[arg(long)]
        secret_store: Option<String>,
    },
    /// Stops the running server and waits for it to exit.
    Stop,
    /// Prints the server's state as JSON.
    Status,
    /// Preview unused Noli-owned Oh My Pi state; the local server must be stopped.
    /// Apply quarantines files for recovery and removes obsolete live metadata.
    OmpCleanup {
        /// Explicitly apply the previewed policy. Without this flag, no state is changed.
        #[arg(long)]
        apply: bool,
    },
    /// Manage this instance's Tailscale connection and directional pairings.
    /// Requires the local server to be running. Never targets another host's control socket.
    Mesh {
        #[command(subcommand)]
        command: MeshCommand,
    },
}

#[derive(Debug, Subcommand)]
enum MeshCommand {
    /// Show local networking, discovered peers, and both pairing directions.
    Status,
    /// Begin interactive Tailscale enrollment; print its system-browser URL.
    Login,
    /// Disable networking, close tunnels, and retain pairings for reconnection.
    Disconnect,
    /// Clear local Tailscale credentials and caches, rotate identity, and remove all pairings.
    Logout,
    /// Refresh reachable Noli peers without granting access.
    Discover,
    /// Print a QR code a phone scans to pick this server (stdout: its payload).
    /// It grants nothing: compare the emoji and `approve` the phone's request
    /// here as usual. Valid for 10 minutes.
    Hint,
    /// Request control of a discovered server; compare the emoji on both devices.
    Pair { peer_id: String },
    /// Confirm the outgoing request once the target server's emoji match these.
    Confirm { request_id: String },
    /// Allow the incoming controller after comparing its emoji on both devices.
    Approve {
        request_id: String,
        /// Also let it sync fleet settings, provider accounts and forge
        /// accounts with this server once it confirms the pairing. Only for
        /// your own computers; phones never sync the fleet.
        #[arg(long)]
        fleet_sync: bool,
    },
    /// Cancel or deny a pending request; creates no grant.
    Reject { request_id: String },
    /// Revoke a controller and immediately close its active tunnels.
    Revoke { controller_id: String },
    /// Forget a server this instance controls; reverse authorization is unchanged.
    Forget { instance_id: String },
    /// List paired devices and whether each syncs fleet credentials and settings
    /// with this server. Controllers paired after noli#205 sync only if allowed here.
    Replicas,
    /// Allow (`--allow`) or stop (`--deny`) one paired controller syncing fleet
    /// credentials and settings. Phones never need this; they only control.
    Replica {
        controller_id: String,
        #[arg(long, conflicts_with = "deny", required_unless_present = "deny")]
        allow: bool,
        #[arg(long)]
        deny: bool,
    },
}

/// Pairing goes to the mesh helper; replica decisions belong to the running server.
enum MeshAction {
    Helper(noli_mesh::MeshRequest),
    /// `None` lists; `Some((controller, replicate))` decides.
    Replica(Option<(String, bool)>),
    /// Approves a pairing request and allows the controller's fleet sync.
    ApproveFleetSync(String),
    /// Reads status only; changes nothing.
    Hint,
}

impl From<MeshCommand> for MeshAction {
    fn from(command: MeshCommand) -> Self {
        use noli_mesh::MeshRequest;
        Self::Helper(match command {
            MeshCommand::Status => MeshRequest::Status,
            MeshCommand::Login => MeshRequest::Login,
            MeshCommand::Disconnect => MeshRequest::Disconnect,
            MeshCommand::Logout => MeshRequest::Logout,
            MeshCommand::Discover => MeshRequest::Discover,
            MeshCommand::Hint => return Self::Hint,
            MeshCommand::Pair { peer_id } => MeshRequest::PairStart { peer_id },
            MeshCommand::Confirm { request_id } => MeshRequest::PairConfirm { request_id },
            MeshCommand::Approve { request_id, fleet_sync: true } => return Self::ApproveFleetSync(request_id),
            MeshCommand::Approve { request_id, fleet_sync: false } => MeshRequest::PairApprove { request_id },
            MeshCommand::Reject { request_id } => MeshRequest::PairReject { request_id },
            MeshCommand::Revoke { controller_id } => MeshRequest::Revoke { controller_id },
            MeshCommand::Forget { instance_id } => MeshRequest::Forget { instance_id },
            MeshCommand::Replicas => return Self::Replica(None),
            MeshCommand::Replica { controller_id, allow, .. } => return Self::Replica(Some((controller_id, allow))),
        })
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.version {
        println!("noli-server {SERVER_VERSION}");
        return ExitCode::SUCCESS;
    }
    // A ProxyCommand does not need server state or even HOME. Keep its stdout
    // exclusively for the SSH stream, including all setup failure paths.
    if let Some(Command::SshProxy { control, instance }) = cli.command {
        #[cfg(unix)]
        return match ssh_proxy::run(control, instance) {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => fail(&message),
        };
        // The proxy relays a half-closed stream over a Unix socket; the
        // Windows Mesh helper relay is noli#303/#304.
        #[cfg(windows)]
        {
            let _ = (control, instance);
            return fail("noli-server: SSH proxying is not available on Windows yet");
        }
    }
    let paths = match ServerPaths::from_env() {
        Ok(paths) => paths,
        Err(e) => return fail(&format!("noli-server: {e}")),
    };
    let result = match cli.command {
        Some(Command::SshProxy { .. }) => unreachable!("handled before server paths"),
        None => {
            eprintln!("noli-server: choose serve, start, stop, status, omp-cleanup or mesh (see --help)");
            return ExitCode::from(2);
        }
        Some(Command::Serve {
            secret_store,
            detached,
            owner_stdin,
        }) => {
            // Unix: a new session, so the server outlives the caller's
            // terminal. Windows: `start` already created it detached from the
            // console (DETACHED_PROCESS).
            #[cfg(unix)]
            if detached && let Err(e) = nix::unistd::setsid() {
                return fail(&format!("noli-server: setsid: {e}"));
            }
            // flatpak-spawn already creates a session/group leader; setpgid on
            // that process fails with EPERM even though isolation is established.
            // Windows: the owning app started this server in its own Job Object.
            #[cfg(unix)]
            if owner_stdin && nix::unistd::getpgrp() != nix::unistd::getpid() {
                // Isolate this app server before starting threads or agents.
                if let Err(e) = nix::unistd::setpgid(
                    nix::unistd::Pid::from_raw(0),
                    nix::unistd::Pid::from_raw(0),
                ) {
                    return fail(&format!("noli-server: owner process group: {e}"));
                }
            }
            #[cfg(windows)]
            let _ = detached;
            let reason_paths = owner_stdin.then(|| paths.clone());
            let launch = std::env::var("NOLI_OWNER_LAUNCH").unwrap_or_default();
            let result = refuse_elevated()
                .and_then(|()| secret_kind(secret_store))
                .and_then(|kind| serve(paths, kind, owner_stdin));
            if let Some(reason_paths) = reason_paths {
                if let Err(message) = &result {
                    eprintln!("{message}");
                    tracing::error!(%message, "server failed");
                    // The owner otherwise sees only the SIGKILL below.
                    if let Err(error) = instance::record_exit_reason(&reason_paths, &launch, message) {
                        tracing::warn!(%error, "exit reason could not be recorded");
                    }
                }
                if let Ok(Some(clean)) = &result
                    && !launch.is_empty()
                    && let Err(error) = instance::record_drain_receipt(&reason_paths, &launch, *clean)
                {
                    tracing::warn!(%error, "shutdown receipt could not be recorded");
                }
                // Also cover startup errors and timeout: the app may be dead.
                // History and OMP reap complete during graceful serve shutdown.
                // Remove lingering tool descendants atomically with this server.
                // On Windows the owning app's Job Object ends them when this
                // server exits.
                #[cfg(unix)]
                let _ = nix::sys::signal::killpg(
                    nix::unistd::getpgrp(),
                    nix::sys::signal::Signal::SIGKILL,
                );
            }
            result.map(drop)
        }
        Some(Command::Start { secret_store }) => {
            refuse_elevated().and_then(|()| secret_kind(secret_store)).and_then(|kind| start(&paths, kind))
        }
        Some(Command::Stop) => stop(&paths),
        Some(Command::Status) => status(&paths),
        Some(Command::OmpCleanup { apply }) => noli_server::omp_cleanup::run(&paths, apply)
            .and_then(|report| serde_json::to_string_pretty(&report).map_err(|_| "Cannot encode cleanup report".into()))
            .map(|report| println!("{report}")),
        Some(Command::Mesh { command }) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())
            .and_then(|runtime| match command.into() {
                MeshAction::Helper(request) => runtime.block_on(noli_server::mesh::command(&paths, request)),
                MeshAction::Replica(change) => runtime.block_on(noli_server::mesh::replica_command(&paths, change)),
                MeshAction::ApproveFleetSync(request_id) => runtime.block_on(noli_server::mesh::approve_fleet_sync_command(&paths, request_id)),
                MeshAction::Hint => runtime.block_on(noli_server::mesh::hint_command(&paths)),
            }),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => fail(&message),
    }
}

fn fail(message: &str) -> ExitCode {
    eprintln!("{message}");
    ExitCode::FAILURE
}

/// A Windows server never runs elevated (see `noli_server::elevation`).
fn refuse_elevated() -> Result<(), String> {
    #[cfg(windows)]
    {
        noli_server::elevation::refuse_elevated().map_err(|error| error.to_string())
    }
    #[cfg(unix)]
    {
        Ok(())
    }
}

fn secret_kind(flag: Option<String>) -> Result<SecretStoreKind, String> {
    let chosen = flag.or_else(|| {
        std::env::var("NOLI_SECRET_STORE")
            .ok()
            .filter(|v| !v.is_empty())
    });
    match chosen {
        None => Ok(secrets::default_kind()),
        Some(text) => secrets::parse_kind(&text).ok_or_else(|| {
            format!("noli-server: unknown secret store {text:?} (keychain or file)")
        }),
    }
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // PanicHookInfo's Display includes both the payload and source location.
        if std::env::var_os("RUST_BACKTRACE").is_some_and(|value| value != "0") {
            tracing::error!(panic = %info, backtrace = %std::backtrace::Backtrace::force_capture(), "server panicked");
        } else {
            tracing::error!(panic = %info, "server panicked");
        }
        previous(info);
    }));
}

fn serve(
    paths: ServerPaths,
    secret_store: SecretStoreKind,
    owner_stdin: bool,
) -> Result<Option<bool>, String> {
    let log = noli_diagnostics::RotatingLog::open(&paths.log_file(), 16 * 1024 * 1024, 3)
        .map_err(|e| format!("noli-server: could not open log: {e}"))?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("NOLI_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_ansi(false)
        .with_writer(move || log.clone())
        .init();
    install_panic_hook();
    // A dedicated reader avoids Tokio's blocking stdin task preventing runtime
    // teardown on SIGTERM. The control writer belongs only to the app; EOF is
    // delivered by Unix even if the app is killed or crashes.
    let (owner_gone, owner_closed) = tokio::sync::oneshot::channel();
    if owner_stdin {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut input = std::io::stdin().lock();
            let mut buffer = [0_u8; 64];
            let eof = loop {
                match input.read(&mut buffer) {
                    Ok(0) => break true,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break false,
                    Ok(_) => {}
                }
            };
            let _ = owner_gone.send(eof);
        });
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("noli-server: {e}"))?;
    runtime.block_on(async move {
        // Install handlers before startup publishes its socket. A service
        // manager may stop us as soon as that readiness endpoint accepts.
        let mut signals = noli_platform::signal::ShutdownSignals::install()
            .map_err(|e| format!("noli-server: {e}"))?;
        #[cfg(windows)]
        let stop_paths = paths.clone();
        let running = noli_server::start(Config {
            paths,
            secret_store,
            limits: noli_wire::Limits::DEFAULT,
            agent: None,
        })
        .await
        .map_err(|e| format!("noli-server: {e}"))?;
        // Windows has no SIGTERM, and a detached server gets no console
        // events: `noli-server stop` asks over a private pipe instead. Bound
        // only now that this server holds the instance lock.
        #[cfg(windows)]
        let stop_requested = async {
            match noli_server::stop_request::StopListener::bind(&stop_paths) {
                Ok(listener) => listener.requested().await,
                Err(error) => {
                    tracing::error!(%error, "`noli-server stop` can't reach this server");
                    std::future::pending().await
                }
            }
        };
        #[cfg(unix)]
        let stop_requested = std::future::pending::<()>();
        let owner_eof = tokio::select! {
            signal = signals.recv() => { tracing::info!(signal, "shutdown requested"); false }
            result = owner_closed, if owner_stdin => {
                tracing::info!("app owner disconnected");
                matches!(result, Ok(true))
            }
            () = stop_requested => { tracing::info!("stop requested"); false }
        };
        running.shutdown();
        if owner_stdin {
            let drained = tokio::time::timeout(Duration::from_secs(35), running.wait_for_drain()).await;
            if owner_eof {
                // Owner-initiated quits must not create a crash reason. An
                // incomplete shutdown still denies the updater's handoff.
                let clean = match drained {
                    Ok(Ok(clean)) => clean,
                    Ok(Err(error)) => { tracing::warn!(%error, "owner shutdown failed"); false }
                    Err(_) => { tracing::warn!("owner shutdown exceeded 35 seconds"); false }
                };
                Ok(Some(clean))
            } else {
                drained.map_err(|_| "noli-server: graceful shutdown exceeded 35 seconds".to_owned())?
                    .map(|_| None).map_err(|e| format!("noli-server: {e}"))
            }
        } else {
            running.wait().await.map(|()| None).map_err(|e| format!("noli-server: {e}"))
        }
    })
}

/// Re-runs this binary as `serve`, detached: a new session, stdin from
/// /dev/null, output to the log file. Returns once the socket accepts.
fn start(paths: &ServerPaths, secret_store: SecretStoreKind) -> Result<(), String> {
    let socket = paths.socket();
    if instance::running(paths)
        .map_err(|e| format!("noli-server: {e}"))?
        .is_some()
    {
        wait_for_socket(paths)?;
        println!("{}", socket.display());
        return Ok(());
    }
    paths.create().map_err(|e| format!("noli-server: {e}"))?;
    let exe = std::env::current_exe().map_err(|e| format!("noli-server: {e}"))?;
    let kind = match secret_store {
        SecretStoreKind::Keychain => "keychain",
        SecretStoreKind::File => "file",
    };
    let mut command = std::process::Command::new(exe);
    command
        .args(["serve", "--detached", "--secret-store", kind])
        .env("NOLI_SERVER_DIR", &paths.dir)
        .env("NOLI_DATA_DIR", &paths.data)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit());
    // Windows: no console, so closing the caller's window doesn't end it.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        command.creation_flags(DETACHED_PROCESS);
        // Only the handles set above: otherwise the server keeps the pipe a
        // caller reads `start`'s output from, and the caller hangs until the
        // server stops.
        noli_platform::process::disinherit_std_handles().map_err(|e| format!("noli-server: {e}"))?;
    }
    // The child calls setsid() itself (`--detached`) on Unix, so it outlives
    // the caller's terminal or SSH session.
    let mut child = command
        .spawn()
        .map_err(|e| format!("noli-server: could not start: {e}"))?;
    let deadline = std::time::Instant::now() + START_TIMEOUT;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "noli-server: the server exited ({status}); see {}",
                paths.log_file().display()
            ));
        }
        if connects(&socket) && instance::running(paths).ok().flatten().is_some() {
            println!("{}", socket.display());
            return Ok(());
        }
        if std::time::Instant::now() > deadline {
            return Err(format!(
                "noli-server: the server didn't open {} in time; see {}",
                socket.display(),
                paths.log_file().display()
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn connects(socket: &std::path::Path) -> bool {
    noli_platform::ipc::Endpoint::new(socket).accepting()
}

fn wait_for_socket(paths: &ServerPaths) -> Result<(), String> {
    let deadline = std::time::Instant::now() + START_TIMEOUT;
    while !connects(&paths.socket()) {
        if std::time::Instant::now() > deadline {
            return Err(format!(
                "noli-server: a server is running but {} doesn't answer",
                paths.socket().display()
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

fn stop(paths: &ServerPaths) -> Result<(), String> {
    let Some(pid) = instance::running(paths).map_err(|e| format!("noli-server: {e}"))? else {
        return Ok(());
    };
    let pid = pid
        .ok_or_else(|| "noli-server: a server is running but its pid file is missing".to_owned())?;
    // Windows: ask over the server's private stop endpoint (see
    // `noli_server::stop_request`); it may still be binding it just after
    // start.
    #[cfg(windows)]
    {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("noli-server: {e}"))?;
        let deadline = std::time::Instant::now() + STOP_TIMEOUT;
        loop {
            // The whole exchange is bounded: a listener that accepts and
            // never answers must not hold `stop` past its deadline.
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            match runtime.block_on(noli_server::stop_request::request(paths, remaining)) {
                Ok(()) => break,
                Err(_) if instance::running(paths).ok().flatten().is_none() => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut || std::time::Instant::now() > deadline => return Err(format!("noli-server: could not ask pid {pid} to stop: {e}")),
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
        let deadline = std::time::Instant::now() + STOP_TIMEOUT;
        while instance::running(paths).ok().flatten().is_some() {
            if std::time::Instant::now() > deadline {
                return Err(format!("noli-server: pid {pid} didn't stop in time"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGTERM)
            .map_err(|e| format!("noli-server: could not signal pid {pid}: {e}"))?;
        let deadline = std::time::Instant::now() + STOP_TIMEOUT;
        while instance::running(paths).ok().flatten().is_some() {
            if std::time::Instant::now() > deadline {
                return Err(format!("noli-server: pid {pid} didn't stop in time"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }
}

fn status(paths: &ServerPaths) -> Result<(), String> {
    let running = instance::running(paths).map_err(|e| format!("noli-server: {e}"))?;
    let server_id = noli_platform::fs::read_to_string(paths.server_id())
        .ok()
        .map(|s| s.trim().to_owned());
    let value = serde_json::json!({
        "running": running.is_some(),
        "pid": running.flatten(),
        "socket": paths.socket(),
        "accepting": running.is_some() && connects(&paths.socket()),
        "server_id": server_id,
        "server_dir": paths.dir,
        "data_dir": paths.data,
        "version": SERVER_VERSION,
    });
    let mut out = std::io::stdout().lock();
    writeln!(out, "{value}").map_err(|e| format!("noli-server: {e}"))
}

#[cfg(test)]
mod logging_tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    #[test]
    fn panic_hook_logs_to_rotating_file_and_chains_previous_hook() {
        // Hooks and subscribers are process-global. Exercise them in isolated
        // test subprocesses rather than modifying other tests' logging state.
        if let Some(path) = std::env::var_os("NOLI_TEST_PANIC_LOG") {
            let path = std::path::PathBuf::from(path);
            let log = noli_diagnostics::RotatingLog::open(&path, 64 * 1024, 3).unwrap();
            tracing_subscriber::fmt().with_ansi(false).with_writer(move || log.clone()).init();
            std::panic::set_hook(Box::new(|_| eprintln!("previous panic hook called")));
            super::install_panic_hook();
            let result = std::panic::catch_unwind(|| panic!("rotating panic evidence"));
            assert!(result.is_err());
            let logged = std::fs::read_to_string(path).unwrap();
            assert!(logged.contains("server panicked"));
            assert!(logged.contains("rotating panic evidence"));
            assert!(logged.contains("main.rs:"));
            assert_eq!(logged.contains("backtrace="), std::env::var_os("RUST_BACKTRACE").is_some_and(|value| value != "0"));
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        for backtrace in ["0", "1"] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "logging_tests::panic_hook_logs_to_rotating_file_and_chains_previous_hook", "--nocapture"])
                .env("NOLI_TEST_PANIC_LOG", dir.path().join(format!("panic-{backtrace}.log")))
                .env("RUST_BACKTRACE", backtrace)
                .output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            assert!(String::from_utf8_lossy(&output.stderr).contains("previous panic hook called"));
        }
    }
}
