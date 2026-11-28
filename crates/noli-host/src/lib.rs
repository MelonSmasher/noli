//! Runs commands and long-lived processes on this machine with the login
//! shell's captured environment.
//!
//! Every command runs non-interactively with the environment the user's
//! interactive shell would have. That environment (a whitelist: `PATH`,
//! `SSH_AUTH_SOCK`, `LANG`, `LC_*`, `HOMEBREW_*`, `XDG_*`, `MISE_*`) is
//! captured once per [`Host`] from `$SHELL -ilc` between random markers, so
//! shell start-up noise is ignored, then cached until [`Host::refresh_env`].
//! No interactive shell ever runs a requested program or carries a protocol
//! stream.
//!
//! Windows has no login shell: processes inherit the account's environment
//! from the system, so the capture is the same whitelist read from this
//! process's environment. It has no `sh` either: [`Host::list_folders`] reads
//! the folder natively and [`Host::facts`] asks the OS.

mod scripts;

use std::collections::HashSet;
use std::ffi::OsString;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use noli_platform::process::{ProcessGroup, Stop};
use noli_ui_api::FolderListing;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

/// How long capturing the login environment may take.
#[cfg(unix)]
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);
/// Budget for the small helper scripts (facts, folder listing).
const HELPER_TIMEOUT: Duration = Duration::from_secs(30);
const HELPER_OUTPUT: usize = 4 << 20;

/// This machine. Cheap to clone; clones share the cached environment.
#[derive(Debug, Clone)]
pub struct Host {
    inner: Arc<Inner>,
}

/// Whitelisted variables from the login environment, in capture order.
type LoginEnv = Arc<Vec<(String, String)>>;
type Capture = Arc<dyn Fn() -> std::pin::Pin<Box<dyn Future<Output = Vec<(String, String)>> + Send>> + Send + Sync>;

struct Inner {
    /// The current capture, run at most once by whichever caller needs it
    /// first; others await that same capture. `refresh_env` swaps in a new
    /// cell and never waits for one in flight. The mutex guards only the swap.
    env: std::sync::Mutex<Arc<tokio::sync::OnceCell<LoginEnv>>>,
    capture: Capture,
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inner").field("env", &self.env).finish_non_exhaustive()
    }
}

/// A command to run to completion.
#[derive(Debug, Clone)]
pub struct Exec {
    pub program: String,
    pub args: Vec<String>,
    /// Working directory; may start with `~`.
    pub cwd: Option<String>,
    /// Extra variables, added over the login environment.
    pub env: Vec<(String, String)>,
    pub stdin: Option<Vec<u8>>,
    pub timeout: Duration,
    /// Per stream; anything beyond is read and dropped.
    pub max_output: usize,
}

impl Exec {
    /// `program args…` with no cwd, env or stdin, a 30 s timeout and 4 MiB
    /// of output per stream.
    pub fn new(
        program: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            cwd: None,
            env: Vec::new(),
            stdin: None,
            timeout: HELPER_TIMEOUT,
            max_output: HELPER_OUTPUT,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    /// `None` when killed by a signal or the timeout.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    pub truncated: bool,
}

impl ExecOutput {
    pub fn success(&self) -> bool {
        self.code == Some(0) && !self.timed_out
    }
}

/// A long-lived process.
#[derive(Debug, Clone)]
pub struct Spawn {
    pub program: String,
    pub args: Vec<String>,
    /// Working directory; may start with `~`.
    pub cwd: Option<String>,
    /// Extra variables, added over the login environment.
    pub env: Vec<(String, String)>,
}

/// A process started by [`Host::spawn_group`] as the first process of its
/// own process group (Unix) or Job Object (Windows), so it and everything it
/// starts can be stopped together. Dropping it kills the whole group unless
/// the first process was already reaped.
#[derive(Debug)]
pub struct GroupChild {
    pub child: Child,
    group: ProcessGroup,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFacts {
    /// `macos`, `linux`, or `uname -s` lowercased.
    pub os: String,
    pub arch: String,
    pub hostname: String,
    pub home: String,
    pub omp_version: Option<String>,
    pub git_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    #[error("{0}")]
    Failed(String),
    #[error("{0}")]
    WorkingDirectory(String),
}

// Spawn reports ENOENT for either the executable or chdir. Inspect the cwd
// only after failure: successful commands incur no extra filesystem work.
fn check_working_directory(cwd: Option<&std::path::Path>) -> Result<(), HostError> {
    let Some(cwd) = cwd else { return Ok(()); };
    match std::fs::metadata(cwd) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(HostError::WorkingDirectory(format!("The working directory is not a directory: {}", cwd.display()))),
        Err(error) => Err(HostError::WorkingDirectory(format!("The working directory is unavailable: {} ({error})", cwd.display()))),
    }
}

impl Host {
    pub fn local() -> Host {
        // The cold shell capture contains concurrent output buffers; keep it off
        // every nested command's poll frame without allocating on cached reads.
        Host::with_capture(Arc::new(|| Box::pin(capture_local())))
    }

    fn with_capture(capture: Capture) -> Host {
        Host {
            inner: Arc::new(Inner {
                env: std::sync::Mutex::new(Arc::new(tokio::sync::OnceCell::new())),
                capture,
            }),
        }
    }

    fn env_cell(&self) -> std::sync::MutexGuard<'_, Arc<tokio::sync::OnceCell<LoginEnv>>> {
        self.inner.env.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Forgets the captured environment; the next command captures it again.
    /// Never waits for a capture in flight (that capture finishes for its own
    /// callers).
    pub async fn refresh_env(&self) {
        *self.env_cell() = Arc::new(tokio::sync::OnceCell::new());
    }

    /// The captured login environment (whitelisted variables only).
    pub async fn login_env(&self) -> Result<Arc<Vec<(String, String)>>, HostError> {
        let cell = Arc::clone(&self.env_cell());
        let env = cell.get_or_init(|| async {
            let env = Arc::new((self.inner.capture)().await);
            tracing::debug!(vars = env.len(), "captured login environment");
            env
        }).await;
        Ok(Arc::clone(env))
    }

    /// The login shell's `PATH`, or this process's when the capture found
    /// none.
    pub async fn login_path(&self) -> Result<OsString, HostError> {
        let env = self.login_env().await?;
        env.iter()
            .find(|(k, _)| k == "PATH")
            .map(|(_, v)| OsString::from(v))
            .or_else(|| std::env::var_os("PATH"))
            .ok_or_else(|| HostError::Failed("PATH is not set".into()))
    }

    /// Installed allowlisted terminal editors on the captured login PATH.
    /// Checks executable files only; editor processes are never started.
    pub async fn terminal_editors(&self) -> Result<Vec<String>, HostError> {
        let path = self.login_path().await?;
        Ok(["vim", "nvim"]
            .into_iter()
            .filter(|name| {
                std::env::split_paths(&path)
                    .any(|directory| noli_platform::fs::executable_in(&directory, name).is_some())
            })
            .map(str::to_owned)
            .collect())
    }

    /// Runs `program` non-interactively with the login environment. A
    /// program that isn't on `PATH` exits 127; the environment is captured
    /// again once before that is reported.
    pub async fn exec(&self, req: Exec) -> Result<ExecOutput, HostError> {
        if req.program.is_empty() {
            return Err(HostError::Failed("empty program name".into()));
        }
        match self.exec_once(&req).await? {
            Some(out) => Ok(out),
            None => {
                self.refresh_env().await;
                Ok(self.exec_once(&req).await?.unwrap_or_else(|| ExecOutput {
                    code: Some(127),
                    stdout: Vec::new(),
                    stderr: format!("noli-host: command not found: {}\n", req.program).into_bytes(),
                    timed_out: false,
                    truncated: false,
                }))
            }
        }
    }

    /// `None`: the program wasn't found.
    async fn exec_once(&self, req: &Exec) -> Result<Option<ExecOutput>, HostError> {
        let env = self.login_env().await?;
        let mut cmd = command(&req.program, &req.args, &env, &req.env);
        if let Some(cwd) = &req.cwd {
            cmd.current_dir(expand_home(cwd)?);
        }
        let child = match spawn_piped(&mut cmd, req.stdin.is_some()) {
            Ok(child) => child,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                check_working_directory(cmd.as_std().get_current_dir())?;
                return Ok(None);
            }
            Err(e) => return Err(HostError::Failed(format!("run {}: {e}", req.program))),
        };
        // Concurrent stream buffers otherwise inflate every enclosing RPC future.
        let out = Box::pin(collect(child, req.stdin.clone(), req.timeout, req.max_output)).await?;
        Ok(Some(out))
    }

    /// Starts a long-lived process with stdin, stdout and stderr piped and
    /// the login environment. The child is killed when dropped.
    pub async fn spawn(&self, req: Spawn) -> Result<Child, HostError> {
        Ok(self.spawn_retrying(&req, false).await?.0)
    }

    /// Starts a long-running command (a clone, say) with stdout and stderr
    /// piped for streaming, stdin closed and the login environment, as the
    /// first process of a new group. [`GroupChild::terminate`] stops it
    /// together with everything it started.
    pub async fn spawn_group(&self, req: Spawn) -> Result<GroupChild, HostError> {
        match self.spawn_retrying(&req, true).await? {
            (child, Some(group)) => Ok(GroupChild { child, group }),
            (_, None) => Err(HostError::Failed(format!("start {}: no process group", req.program))),
        }
    }

    /// Runs final approval after login environment admission without an intervening await or retry.
    pub async fn spawn_group_with_before_spawn(&self, req: Spawn,
        before_spawn: impl FnOnce() -> Result<(), HostError>) -> Result<GroupChild, HostError> {
        let env = self.login_env().await?;
        let mut cmd = command(&req.program, &req.args, &env, &req.env);
        check_working_directory(req.cwd.as_deref().map(std::path::Path::new))?;
        if let Some(cwd) = &req.cwd { cmd.current_dir(cwd); }
        before_spawn()?;
        let (child, group) = ProcessGroup::spawn(piped(&mut cmd, false))
            .map_err(|error| HostError::Failed(format!("start {}: {error}", req.program)))?;
        Ok(GroupChild { child, group })
    }

    /// Re-captures the environment once if the program isn't found.
    async fn spawn_retrying(&self, req: &Spawn, group: bool) -> Result<(Child, Option<ProcessGroup>), HostError> {
        match self.spawn_once(req, group).await? {
            Some(spawned) => Ok(spawned),
            None => {
                self.refresh_env().await;
                self.spawn_once(req, group).await?.ok_or_else(|| {
                    HostError::Failed(format!("{} was not found on PATH", req.program))
                })
            }
        }
    }

    /// `None`: the program wasn't found.
    async fn spawn_once(&self, req: &Spawn, group: bool) -> Result<Option<(Child, Option<ProcessGroup>)>, HostError> {
        let env = self.login_env().await?;
        let mut cmd = command(&req.program, &req.args, &env, &req.env);
        if let Some(cwd) = &req.cwd {
            cmd.current_dir(expand_home(cwd)?);
        }
        piped(&mut cmd, !group);
        let spawned = if group {
            ProcessGroup::spawn(&mut cmd).map(|(child, group)| (child, Some(group)))
        } else {
            cmd.spawn().map(|child| (child, None))
        };
        match spawned {
            Ok(spawned) => Ok(Some(spawned)),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                check_working_directory(cmd.as_std().get_current_dir())?;
                Ok(None)
            }
            Err(e) => Err(HostError::Failed(format!("start {}: {e}", req.program))),
        }
    }

    /// Folders directly inside `path` (`~` expanded), without dot-folders,
    /// sorted case-insensitively. Windows reads the folder natively (no
    /// `sh`) and also leaves out hidden and system folders.
    pub async fn list_folders(&self, path: &str) -> Result<FolderListing, HostError> {
        if path.contains('\0') {
            return Err(HostError::Failed("invalid path".into()));
        }
        #[cfg(windows)]
        {
            let path = path.to_owned();
            // Directory reads block; keep them off the async workers.
            tokio::task::spawn_blocking(move || windows_folders(&path))
                .await
                .map_err(|_| HostError::Failed("list folders: interrupted".into()))?
        }
        #[cfg(unix)]
        {
            let out = self
                .exec(Exec::new("sh", ["-c", scripts::LIST_FOLDERS, "sh", path]))
                .await?;
            if !out.success() {
                return Err(failed("list folders", &out));
            }
            scripts::parse_listing(&out.stdout)
                .ok_or_else(|| HostError::Failed("unexpected output from the folder listing".into()))
        }
    }

    /// OS, architecture, host name, home folder and the `omp` and `git`
    /// versions, in one command. Windows asks the OS and runs only the two
    /// `--version` probes, found on the login `PATH`.
    pub async fn facts(&self) -> Result<HostFacts, HostError> {
        #[cfg(windows)]
        let out = {
            let hostname = noli_platform::host::hostname()
                .map_err(|error| HostError::Failed(format!("read machine facts: host name: {error}")))?;
            let home = home_dir().ok_or_else(|| HostError::Failed("HOME is not set".into()))?;
            let (omp, git) = tokio::join!(self.version_line("omp"), self.version_line("git"));
            // The same key=value lines the Unix probe prints, so both share
            // one parser and its normalisation.
            let text = format!(
                "os=Windows\narch={}\nhostname={}\nhome={}\nomp={}\ngit={}\n",
                std::env::consts::ARCH,
                hostname.to_string_lossy(),
                home.display(),
                omp.unwrap_or_default(),
                git.unwrap_or_default(),
            );
            ExecOutput { code: Some(0), stdout: text.into_bytes(), stderr: Vec::new(), timed_out: false, truncated: false }
        };
        #[cfg(unix)]
        let out = self.exec(Exec::new("sh", ["-c", scripts::FACTS])).await?;
        if !out.success() {
            return Err(failed("read machine facts", &out));
        }
        scripts::parse_facts(&out.stdout)
            .ok_or_else(|| HostError::Failed("unexpected output from the machine probe".into()))
    }

    /// The first line `<program> --version` prints, the program found on the
    /// login `PATH` with `PATHEXT` (so `omp.cmd` counts); `None` when it is
    /// missing or fails.
    #[cfg(windows)]
    async fn version_line(&self, program: &str) -> Option<String> {
        let path = self.login_path().await.ok()?;
        let found = std::env::split_paths(&path).find_map(|directory| noli_platform::fs::executable_in(&directory, program))?;
        let out = self.exec(Exec::new(found.to_str()?, ["--version"])).await.ok()?;
        if !out.success() {
            return None;
        }
        String::from_utf8_lossy(&out.stdout).lines().next().map(str::trim).filter(|line| !line.is_empty()).map(str::to_owned)
    }
}

/// [`Host::list_folders`] on Windows: `~`, `~/…` and relative paths are
/// under the profile folder, as the Unix script puts them under `$HOME`.
#[cfg(windows)]
fn windows_folders(requested: &str) -> Result<FolderListing, HostError> {
    use std::os::windows::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
    let missing = || HostError::Failed(format!("list folders: No such folder: {requested}"));
    let home = || home_dir().ok_or_else(|| HostError::Failed("HOME is not set".into()));
    let folder = if requested == "~" {
        home()?
    } else if let Some(rest) = requested.strip_prefix("~/").or_else(|| requested.strip_prefix("~\\")) {
        home()?.join(rest)
    } else if Path::new(requested).is_absolute() {
        PathBuf::from(requested)
    } else {
        home()?.join(requested)
    };
    let folder = std::path::absolute(folder).map_err(|_| missing())?;
    let listing = std::fs::read_dir(&folder).map_err(|_| missing())?;
    // A path that isn't UTF-8 can't be shown or sent back.
    let path = folder.to_str().ok_or_else(missing)?.to_owned();
    let mut entries = Vec::new();
    for entry in listing.flatten() {
        let Ok(name) = entry.file_name().into_string() else { continue };
        if name.starts_with('.') {
            continue;
        }
        let full = entry.path();
        // Follows links, as the script's `[ -d ]` does.
        let Ok(metadata) = std::fs::metadata(&full) else { continue };
        if !metadata.is_dir() || metadata.file_attributes() & HIDDEN_OR_SYSTEM != 0 {
            continue;
        }
        let Some(text) = full.to_str() else { continue };
        entries.push(noli_ui_api::FolderEntry { name, path: text.to_owned(), is_git: full.join(".git").exists() });
    }
    scripts::sort_entries(&mut entries);
    let parent = folder.parent().and_then(Path::to_str).map(str::to_owned);
    Ok(FolderListing { path, parent, entries })
}

impl GroupChild {
    /// The process group ID (the leader's PID); `None` once the leader has
    /// been reaped.
    #[cfg(unix)]
    pub fn pgid(&self) -> Option<i32> {
        self.child.id().map(|_| self.group.id())
    }

    /// Asks the whole group to stop (SIGTERM; a console break on Windows),
    /// waits up to `grace` for the leader, then kills the group (catching
    /// anything that outlived the leader or ignored the request) and returns
    /// the leader's exit status. When the request can't be delivered (a
    /// Windows group without a shared console) the group is killed at once.
    pub async fn terminate(&mut self, grace: Duration) -> std::io::Result<ExitStatus> {
        if self.child.id().is_none() {
            return self.child.wait().await;
        }
        let asked = self.stop_group(Stop::Terminate);
        let exited = if asked {
            tokio::time::timeout(grace, self.child.wait()).await.ok()
        } else {
            None
        };
        self.stop_group(Stop::Kill);
        match exited {
            Some(status) => status,
            None => self.child.wait().await,
        }
    }

    /// Best effort: a group that is already gone is not an error. Whether the
    /// request was delivered. On Windows no break is sent once the leader has
    /// exited (`NotFound`); the kill that follows ends what is left.
    fn stop_group(&self, how: Stop) -> bool {
        match self.group.stop(how) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => {
                tracing::warn!(?how, error = %e, "stopping a process group failed");
                false
            }
        }
    }
}

impl Drop for GroupChild {
    fn drop(&mut self) {
        if self.child.id().is_some() {
            self.stop_group(Stop::Kill);
        }
    }
}

fn failed(what: &str, out: &ExecOutput) -> HostError {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let detail = stderr.trim();
    if out.timed_out {
        HostError::Failed(format!("{what}: timed out"))
    } else if detail.is_empty() {
        HostError::Failed(format!("{what}: exit code {:?}", out.code))
    } else {
        HostError::Failed(format!("{what}: {detail}"))
    }
}

fn expand_home(path: &str) -> Result<std::path::PathBuf, HostError> {
    let home = || home_dir().ok_or_else(|| HostError::Failed("HOME is not set".into()));
    if path == "~" {
        home()
    } else if let Some(rest) = path.strip_prefix("~/") {
        Ok(home()?.join(rest))
    } else {
        Ok(std::path::PathBuf::from(path))
    }
}

/// `$HOME` on Unix; the profile folder (`%USERPROFILE%`) on Windows.
fn home_dir() -> Option<std::path::PathBuf> {
    #[cfg(unix)]
    {
        std::env::var_os("HOME").map(std::path::PathBuf::from)
    }
    #[cfg(windows)]
    {
        std::env::home_dir()
    }
}

/// `program args…` with the login environment, then `extra`.
///
/// On Unix a bare name is resolved against the child's `PATH` here. Once
/// `PATH` is set, `std` starts with `posix_spawn` only a program it need not
/// search for; a name it has to search for is started with `fork`, which
/// copies this process's page tables and write-protects its memory, stalling
/// every other thread (PERFORMANCE.md section 4, issue #368). The child
/// still sees `program` as `argv[0]`. Like Go and Python, and unlike
/// `execvp`, a script with no `#!` line is not run through `sh`.
fn command(program: &str, args: &[String], login: &[(String, String)], extra: &[(String, String)]) -> Command {
    #[cfg(unix)]
    let mut cmd = match on_path(program, login, extra) {
        Some(path) => {
            let mut cmd = Command::new(path);
            cmd.arg0(program);
            cmd
        }
        None => Command::new(program),
    };
    #[cfg(not(unix))]
    let mut cmd = Command::new(program);
    cmd.args(args)
        .envs(login.iter().map(|(k, v)| (k, v)))
        .envs(extra.iter().map(|(k, v)| (k, v)));
    cmd
}

/// `program` as `execvp` finds it on the child's `PATH`: in the first entry
/// holding a file this process may execute. `None` leaves the search to the
/// child: `program` is already a path, nothing matched, or an entry is
/// relative and so searched from the child's working directory.
#[cfg(unix)]
fn on_path(program: &str, login: &[(String, String)], extra: &[(String, String)]) -> Option<std::path::PathBuf> {
    if program.contains('/') {
        return None;
    }
    // The child's `PATH`: the last one set wins, as in `command`.
    let path = extra.iter().rev().chain(login.iter().rev())
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| OsString::from(value))
        .or_else(|| std::env::var_os("PATH"))?;
    for directory in std::env::split_paths(&path) {
        if !directory.is_absolute() {
            return None;
        }
        if let Some(found) = noli_platform::fs::executable_in(&directory, program)
            && nix::unistd::access(&found, nix::unistd::AccessFlags::X_OK).is_ok()
        {
            return Some(found);
        }
    }
    None
}

/// Pipes stdout and stderr, pipes or closes stdin, and kills the child when
/// its handle drops.
fn piped(cmd: &mut Command, stdin: bool) -> &mut Command {
    cmd.stdin(if stdin { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
}

fn spawn_piped(cmd: &mut Command, stdin: bool) -> std::io::Result<Child> {
    piped(cmd, stdin).spawn()
}

/// Feeds `input`, reads both streams (keeping at most `max` bytes each) and
/// waits, killing the child at `limit`.
async fn collect(
    mut child: Child,
    input: Option<Vec<u8>>,
    limit: Duration,
    max: usize,
) -> Result<ExecOutput, HostError> {
    let writer = match (child.stdin.take(), input) {
        (Some(mut stdin), Some(input)) => Some(tokio::spawn(async move {
            // A child that exits without reading its input is not an error.
            let _ = stdin.write_all(&input).await;
            let _ = stdin.shutdown().await;
        })),
        _ => None,
    };
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(HostError::Failed("child output was not piped".into()));
    };
    let run = async {
        let (out, err, status) = tokio::join!(
            read_capped(stdout, max),
            read_capped(stderr, max),
            child.wait()
        );
        (out, err, status)
    };
    let result = tokio::time::timeout(limit, run).await;
    if let Some(writer) = writer {
        writer.abort();
    }
    match result {
        Ok(((stdout, t1), (stderr, t2), status)) => {
            let status = status.map_err(|e| HostError::Failed(format!("wait: {e}")))?;
            Ok(ExecOutput {
                code: status.code(),
                stdout,
                stderr,
                timed_out: false,
                truncated: t1 || t2,
            })
        }
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            Ok(ExecOutput {
                code: None,
                stdout: Vec::new(),
                stderr: Vec::new(),
                timed_out: true,
                truncated: false,
            })
        }
    }
}

async fn read_capped(mut reader: impl AsyncRead + Unpin, max: usize) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = max.saturating_sub(kept.len());
                if n > room {
                    truncated = true;
                }
                kept.extend_from_slice(&buf[..n.min(room)]);
            }
        }
    }
    (kept, truncated)
}

// ---------------------------------------------------------------------------
// Login environment capture
// ---------------------------------------------------------------------------

fn wanted(key: &str) -> bool {
    matches!(key, "PATH" | "SSH_AUTH_SOCK" | "LANG")
        || ["LC_", "HOMEBREW_", "XDG_", "MISE_"]
            .iter()
            .any(|p| key.starts_with(p))
}

/// The script run inside the user's shell. The marker words are split so
/// the literal markers never appear in the script text itself.
#[cfg(unix)]
fn capture_script(token: &str) -> String {
    format!(
        "printf '\\n%s%s\\0' __NOLI_ENV_BEGIN_ {token}; env -0; printf '%s%s\\0' __NOLI_ENV_END_ {token}"
    )
}

#[cfg(any(unix, test))]
fn parse_capture(stdout: &[u8], token: &str) -> Option<Vec<(String, String)>> {
    let begin = format!("__NOLI_ENV_BEGIN_{token}\0");
    let end = format!("__NOLI_ENV_END_{token}\0");
    let start = find(stdout, begin.as_bytes())? + begin.len();
    let body = &stdout[start..];
    let stop = find(body, end.as_bytes())?;
    let mut vars = Vec::new();
    for entry in body[..stop].split(|b| *b == 0) {
        let Ok(entry) = std::str::from_utf8(entry) else {
            continue;
        };
        if let Some((key, value)) = entry.split_once('=')
            && wanted(key)
            && valid_key(key)
            && !value.contains('\n')
        {
            vars.push((key.to_owned(), value.to_owned()));
        }
    }
    Some(vars)
}

#[cfg(any(unix, test))]
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// A portable shell variable name.
fn valid_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[cfg(unix)]
fn has_path(vars: &[(String, String)]) -> bool {
    vars.iter().any(|(k, v)| k == "PATH" && !v.is_empty())
}

/// `PATH`'s list separator.
const PATH_SEPARATOR: &str = if cfg!(windows) { ";" } else { ":" };

fn merge_path(first: &str, then: &str) -> String {
    let mut seen = HashSet::new();
    first
        .split(PATH_SEPARATOR)
        .chain(then.split(PATH_SEPARATOR))
        .filter(|p| !p.is_empty() && seen.insert(*p))
        .collect::<Vec<_>>()
        .join(PATH_SEPARATOR)
}

/// Select an executable inherited shell, or the current account's login shell.
/// GUI/service launches commonly omit `SHELL`; do not replace the account
/// configuration with `/bin/sh` in that case.
#[cfg(unix)]
pub fn login_shell() -> Option<OsString> {
    select_login_shell(std::env::var_os("SHELL"))
}

/// Windows accounts have no login shell; see the crate docs.
#[cfg(windows)]
pub fn login_shell() -> Option<OsString> {
    None
}

#[cfg(unix)]
fn select_login_shell(inherited: Option<OsString>) -> Option<OsString> {
    let executable = |shell: &std::path::Path| {
        shell.is_absolute() && shell.metadata().is_ok_and(|m| noli_platform::fs::is_executable(shell, &m))
    };
    inherited.filter(|s| executable(std::path::Path::new(s))).or_else(|| {
        nix::unistd::User::from_uid(nix::unistd::Uid::current())
            .ok().flatten().and_then(|user| executable(&user.shell).then(|| user.shell.into_os_string()))
    })
}

async fn capture_local() -> Vec<(String, String)> {
    let mut vars = login_vars().await;
    let inherited = std::env::var("PATH").unwrap_or_default();
    match vars.iter_mut().find(|(k, _)| k == "PATH") {
        Some((_, path)) => *path = merge_path(path, &inherited),
        None if !inherited.is_empty() => vars.push(("PATH".into(), inherited)),
        None => {}
    }
    vars
}

/// The whitelisted variables of the user's login shell.
#[cfg(unix)]
async fn login_vars() -> Vec<(String, String)> {
    let shell = login_shell();
    let mut vars = Vec::new();
    let mut attempts = Vec::new();
    if let Some(shell) = &shell {
        attempts.push((shell.as_os_str(), "-ilc"));
        attempts.push((shell.as_os_str(), "-lc"));
    } else {
        attempts.push((std::ffi::OsStr::new("/bin/sh"), "-lc"));
    }
    for (shell, flag) in attempts {
        if let Some(found) = capture_shell(shell, flag).await
            && has_path(&found)
        {
            vars = found;
            break;
        }
        tracing::warn!(?shell, flag, "login environment capture found no PATH");
    }
    // Bounded like the shell attempts: a hung launchctl must not hold every
    // command that waits for this capture.
    #[cfg(target_os = "macos")]
    if !has_path(&vars)
        && let Ok(Ok(out)) = tokio::time::timeout(CAPTURE_TIMEOUT, Command::new("launchctl")
            .args(["getenv", "PATH"])
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output())
            .await
    {
        let path = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !path.is_empty() {
            vars.push(("PATH".into(), path));
        }
    }
    vars
}

/// Runs the capture script in `shell` and parses its markers. Reading stops
/// at the end marker, not at end of file: start-up files can leave background
/// jobs holding the shell's output open after it exits (oh-my-zsh's
/// `1password` plugin regenerates completions with a disowned
/// `op completion zsh`), and those must not hold every command until the
/// capture times out. Nothing reads stderr, so it is not piped.
///
/// The shell is a private probe, so its whole process group ends with the
/// capture: a hung start-up job would otherwise outlive every capture, and
/// enough of them exhaust the account's process limit. Daemons that detach
/// into their own session (`ssh-agent`, `gpg-agent`) are not in the group.
#[cfg(unix)]
async fn capture_shell(shell: &std::ffi::OsStr, flag: &str) -> Option<Vec<(String, String)>> {
    let token = uuid::Uuid::now_v7().simple().to_string();
    let mut command = Command::new(shell);
    command
        .arg(flag)
        .arg(capture_script(&token))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let (mut child, group) = ProcessGroup::spawn(&mut command).ok()?;
    let end = format!("__NOLI_ENV_END_{token}\0");
    let read = match child.stdout.take() {
        Some(stdout) => tokio::time::timeout(CAPTURE_TIMEOUT, read_until(stdout, end.as_bytes(), 1 << 20)).await.ok(),
        None => None,
    };
    // The unreaped leader keeps the group ID from being reused until this
    // signal is sent; SIGKILL makes the reap below immediate.
    let _ = group.stop(Stop::Kill);
    let _ = child.wait().await;
    parse_capture(&read?, &token)
}

/// Reads until `marker` (non-empty) has arrived, end of file or `max` bytes.
#[cfg(unix)]
async fn read_until(mut reader: impl AsyncRead + Unpin, marker: &[u8], max: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    while kept.len() < max {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                // Only the new bytes and a marker-length overlap can complete it.
                let from = kept.len().saturating_sub(marker.len() - 1);
                kept.extend_from_slice(&buf[..n.min(max - kept.len())]);
                if find(&kept[from..], marker).is_some() {
                    break;
                }
            }
        }
    }
    kept
}

/// The whitelisted variables of this process: Windows gives every process
/// the account's environment, and has no login shell to ask. Names are
/// case-insensitive there, so `Path` is reported as `PATH`.
#[cfg(windows)]
async fn login_vars() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(key, value)| {
            let (mut key, value) = (key.into_string().ok()?, value.into_string().ok()?);
            if key.eq_ignore_ascii_case("PATH") {
                key = "PATH".into();
            }
            (wanted(&key) && valid_key(&key) && !value.contains('\n')).then_some((key, value))
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    /// PERFORMANCE.md section 3: a slow login-shell capture holds no lock.
    /// Refreshing returns at once; concurrent callers share one capture.
    #[tokio::test]
    async fn refresh_never_waits_for_a_capture_in_flight() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let runs = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let (counter, gate) = (Arc::clone(&runs), Arc::clone(&release));
        let host = Host::with_capture(Arc::new(move || {
            let (counter, gate) = (Arc::clone(&counter), Arc::clone(&gate));
            Box::pin(async move {
                let run = counter.fetch_add(1, Ordering::SeqCst) + 1;
                gate.acquire().await.unwrap().forget();
                vec![("PATH".into(), format!("/capture/{run}"))]
            })
        }));
        let first = tokio::spawn({ let host = host.clone(); async move { host.login_path().await } });
        let second = tokio::spawn({ let host = host.clone(); async move { host.login_path().await } });
        while runs.load(Ordering::SeqCst) == 0 { tokio::task::yield_now().await; }
        tokio::time::timeout(Duration::from_secs(1), host.refresh_env()).await
            .expect("refresh must not wait for the capture in flight");
        release.add_permits(1);
        assert_eq!(first.await.unwrap().unwrap(), "/capture/1");
        assert_eq!(second.await.unwrap().unwrap(), "/capture/1");
        assert_eq!(runs.load(Ordering::SeqCst), 1, "concurrent callers share one capture");
        release.add_permits(1);
        assert_eq!(host.login_path().await.unwrap(), "/capture/2", "refresh makes the next command capture again");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn terminal_editors_detect_executables_without_running_them() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let directory = std::env::temp_dir().join(format!("noli-editors-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let marker = directory.join("executed");
        let vim = directory.join("vim");
        std::fs::write(&vim, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
        std::fs::set_permissions(&vim, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir(directory.join("nvim")).unwrap();
        std::fs::write(directory.join("emacs"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(directory.join("emacs"), std::fs::Permissions::from_mode(0o755)).unwrap();

        let host = Host::local();
        *host.env_cell() = Arc::new(tokio::sync::OnceCell::new_with(Some(Arc::new(vec![(
            "PATH".into(),
            std::env::join_paths([&directory, &directory]).unwrap().into_string().unwrap(),
        )]))));
        assert_eq!(host.terminal_editors().await.unwrap(), ["vim"]);
        std::fs::remove_dir(directory.join("nvim")).unwrap();
        symlink(&vim, directory.join("nvim")).unwrap();
        assert_eq!(host.terminal_editors().await.unwrap(), ["vim", "nvim"]);
        std::fs::set_permissions(&vim, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(host.terminal_editors().await.unwrap().is_empty());
        std::fs::remove_file(&vim).unwrap();
        assert!(host.terminal_editors().await.unwrap().is_empty());
        assert!(!marker.exists(), "discovery must never execute an editor");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn capture_ignores_shell_noise_and_keeps_only_whitelisted_vars() {
        let token = "abc";
        let mut out = b"Welcome!\n__NOLI_ENV_BEGIN_wrong\0".to_vec();
        out.extend_from_slice(b"\n__NOLI_ENV_BEGIN_abc\0PATH=/a:/b\0SECRET_TOKEN=x\0LC_ALL=C\0HOMEBREW_PREFIX=/opt/h\0MULTI=a\nb\0__NOLI_ENV_END_abc\0trailing rc output");
        let vars = parse_capture(&out, token).expect("markers");
        assert_eq!(
            vars,
            vec![
                ("PATH".into(), "/a:/b".into()),
                ("LC_ALL".into(), "C".into()),
                ("HOMEBREW_PREFIX".into(), "/opt/h".into()),
            ]
        );
        assert!(parse_capture(b"no markers", token).is_none());
    }

    /// Start-up files may leave a background job holding the shell's output
    /// (oh-my-zsh's `1password` plugin and a hung `op completion zsh`). The
    /// capture ends with the shell, not with that job, and takes the job down
    /// with it rather than leaking one process per capture.
    #[cfg(unix)]
    #[tokio::test]
    async fn capture_ends_without_waiting_for_or_leaking_background_jobs() {
        use nix::sys::signal::kill;
        let directory = std::env::temp_dir().join(format!("noli-capture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let shell = directory.join("shell");
        let job = directory.join("job.pid");
        // Read the newly written fixture through sh; concurrent forks can inherit
        // its writer briefly, making direct execution fail with ETXTBSY.
        std::fs::write(&shell, format!("sleep 30 &\necho $! > '{}'\nexec /bin/sh -c \"$1\"\n", job.display())).unwrap();
        let started = tokio::time::Instant::now();
        let vars = capture_shell(std::ffi::OsStr::new("/bin/sh"), shell.to_str().unwrap()).await.expect("captured");
        assert!(started.elapsed() < Duration::from_secs(5), "capture waited {:?} for the background job", started.elapsed());
        assert!(has_path(&vars));
        let pid = nix::unistd::Pid::from_raw(std::fs::read_to_string(&job).unwrap().trim().parse().unwrap());
        // The killed, orphaned job is reaped by init shortly after it dies.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while kill(pid, None).is_ok() {
            if tokio::time::Instant::now() >= deadline {
                let _ = kill(pid, nix::sys::signal::Signal::SIGKILL);
                panic!("the capture leaked its background job");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn missing_or_invalid_inherited_shell_uses_account_login_shell() {
        let account = nix::unistd::User::from_uid(nix::unistd::Uid::current()).unwrap().unwrap();
        let selected = select_login_shell(None).expect("account has an executable login shell");
        assert_eq!(std::path::Path::new(&selected), account.shell);
        assert_eq!(select_login_shell(Some("/not/a/real/shell".into())), Some(selected));
        assert_eq!(select_login_shell(Some("/bin/sh".into())), Some("/bin/sh".into()));
        let status = std::process::Command::new(select_login_shell(None).unwrap()).args(["-lc", "exit 17"]).status().unwrap();
        assert_eq!(status.code(), Some(17));
    }

    #[test]
    fn merged_path_keeps_order_and_drops_duplicates() {
        let native = |path: &str| path.replace(':', PATH_SEPARATOR);
        assert_eq!(
            merge_path(&native("/x:/usr/bin:"), &native("/usr/bin:/y:/x")),
            native("/x:/usr/bin:/y")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn local_exec_runs_with_cwd_env_stdin_and_timeout() {
        let host = Host::local();
        let mut exec = Exec::new("sh", ["-c", "pwd; printf %s \"$K\"; cat"]);
        exec.cwd = Some("/".into());
        exec.env = vec![("K".into(), "v w".into())];
        exec.stdin = Some(b"in".to_vec());
        let out = host.exec(exec).await.expect("exec");
        assert!(out.success());
        assert_eq!(out.stdout, b"/\nv win");

        let mut slow = Exec::new("sleep", ["5"]);
        slow.timeout = Duration::from_millis(200);
        assert!(host.exec(slow).await.expect("exec").timed_out);

        let mut big = Exec::new("sh", ["-c", "yes | head -c 100000"]);
        big.max_output = 10;
        let out = host.exec(big).await.expect("exec");
        assert!(out.truncated && out.stdout.len() == 10);

        let missing = host
            .exec(Exec::new("noli-surely-missing-tool", Vec::<String>::new()))
            .await
            .expect("exec");
        assert_eq!(missing.code, Some(127));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn missing_working_directory_is_not_a_missing_program() {
        let host = Host::local();
        let missing = std::env::temp_dir().join(format!("noli-missing-cwd-{}", uuid::Uuid::new_v4()));
        let cwd = missing.to_str().unwrap().to_owned();
        let mut exec = Exec::new("/bin/sh", ["-c", "exit 0"]);
        exec.cwd = Some(cwd.clone());
        let error = host.exec(exec).await.expect_err("missing cwd must fail, not return exit 127");
        assert!(matches!(&error, HostError::WorkingDirectory(message) if message.contains(&cwd)));
        let spawn = Spawn { program: "/bin/sh".into(), args: vec!["-c".into(), "exit 0".into()], cwd: Some(cwd.clone()), env: vec![] };
        for error in [host.spawn(spawn.clone()).await.unwrap_err(), host.spawn_group(spawn).await.unwrap_err()] {
            assert!(matches!(&error, HostError::WorkingDirectory(message) if message.contains(&cwd)));
        }
        let file = missing.with_extension("file");
        std::fs::write(&file, "not a directory").unwrap();
        let mut exec = Exec::new("/bin/sh", ["-c", "exit 0"]);
        exec.cwd = Some(file.to_str().unwrap().into());
        assert!(matches!(host.exec(exec).await, Err(HostError::WorkingDirectory(_))));
        std::fs::remove_file(file).unwrap();
    }

    /// The host finds a bare program itself (issue #368), so it must choose
    /// the file the child's own `PATH` search would. Nothing written here is
    /// run: a sibling test starting a process while a file is open for
    /// writing makes running that file fail (`ETXTBSY`).
    #[cfg(unix)]
    #[test]
    fn a_bare_program_is_the_one_the_child_would_find() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        for (name, mode) in [("login", 0o755), ("request", 0o755), ("unusable", 0o644)] {
            let directory = root.path().join(name);
            std::fs::create_dir(&directory).unwrap();
            std::fs::write(directory.join("noli-probe"), "").unwrap();
            std::fs::set_permissions(directory.join("noli-probe"), std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let entry = |name: &str| root.path().join(name).to_str().unwrap().to_owned();
        let path = |value: String| vec![("PATH".to_owned(), value)];
        let login = path(format!("{}:{}", entry("unusable"), entry("login")));
        let probe = |name: &str| Some(root.path().join(name).join("noli-probe"));
        // A file that cannot be executed is passed over.
        assert_eq!(on_path("noli-probe", &login, &[]), probe("login"));
        // The request's `PATH` replaces the login `PATH`.
        assert_eq!(on_path("noli-probe", &login, &path(entry("request"))), probe("request"));
        // Left to the child: a relative entry is searched from its working
        // directory, a path is not searched for, and nothing matched.
        assert_eq!(on_path("noli-probe", &login, &path(format!("request:{}", entry("login")))), None);
        assert_eq!(on_path("login/noli-probe", &login, &[]), None);
        assert_eq!(on_path("noli-surely-missing-tool", &login, &[]), None);
    }

    /// Multi-call programs and usage messages read `argv[0]`.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_program_found_on_path_runs_under_the_name_it_was_asked_for() {
        let host = Host::with_capture(Arc::new(|| Box::pin(async { vec![("PATH".to_owned(), std::env::var("PATH").unwrap())] })));
        let out = host.exec(Exec::new("sh", ["-c", "printf %s \"$0\""])).await.unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "sh");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn terminate_kills_the_whole_process_group() {
        use nix::sys::signal::kill;
        use nix::unistd::Pid;
        use tokio::io::AsyncBufReadExt;

        let host = Host::local();
        let mut group = host
            .spawn_group(Spawn {
                program: "sh".into(),
                args: vec!["-c".into(), "sleep 30 & echo $!; sleep 30".into()],
                cwd: None,
                env: Vec::new(),
            })
            .await
            .expect("spawn");
        let leader = group.pgid().expect("running");
        let stdout = group.child.stdout.take().expect("stdout");
        let mut line = String::new();
        tokio::io::BufReader::new(stdout)
            .read_line(&mut line)
            .await
            .expect("read pid");
        let grandchild = Pid::from_raw(line.trim().parse().expect("pid"));
        assert!(kill(grandchild, None).is_ok(), "background child runs");

        let status = group
            .terminate(Duration::from_secs(2))
            .await
            .expect("terminate");
        assert!(status.code().is_none(), "leader killed by a signal");
        assert_eq!(group.pgid(), None);
        assert_eq!(
            kill(Pid::from_raw(leader), None),
            Err(nix::errno::Errno::ESRCH)
        );
        // The orphaned grandchild is reaped by init shortly after it dies.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while kill(grandchild, None).is_ok() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "background child survived"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn terminal_editors_detect_windows_executables_without_running_them() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("vim.exe"), b"MZ").unwrap();
        std::fs::write(directory.path().join("nvim.txt"), b"").unwrap();
        std::fs::create_dir(directory.path().join("nvim.exe")).unwrap();
        let host = Host::local();
        *host.env_cell() = Arc::new(tokio::sync::OnceCell::new_with(Some(Arc::new(vec![(
            "PATH".into(),
            std::env::join_paths([directory.path()]).unwrap().into_string().unwrap(),
        )]))));
        assert_eq!(host.terminal_editors().await.unwrap(), ["vim"]);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_login_environment_is_the_whitelisted_process_environment() {
        let vars = Host::local().login_env().await.unwrap();
        let path = vars.iter().find(|(key, _)| key == "PATH").map(|(_, value)| value.as_str());
        // The process PATH, de-duplicated in order like every captured PATH.
        let inherited = std::env::var("PATH").unwrap();
        assert_eq!(path, Some(merge_path(&inherited, "").as_str()));
        assert!(vars.iter().all(|(key, _)| wanted(key)), "only whitelisted variables: {vars:?}");
        assert!(login_shell().is_none());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_exec_and_group_terminate_stop_every_descendant() {
        let host = Host::local();
        let mut exec = Exec::new("cmd.exe", ["/d", "/c", "echo %K%& cd"]);
        let cwd = std::env::temp_dir();
        exec.cwd = Some(cwd.to_string_lossy().into_owned());
        exec.env = vec![("K".into(), "v".into())];
        let out = host.exec(exec).await.unwrap();
        assert!(out.success(), "{out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.starts_with("v\r\n"), "{stdout}");

        // PowerShell starts a descendant that stays in the job and reports its PID.
        let script = "$p = Start-Process -FilePath ping.exe -ArgumentList '-n','60','127.0.0.1' -WindowStyle Hidden -PassThru; Write-Output $p.Id; Wait-Process -Id $p.Id";
        let mut group = host
            .spawn_group(Spawn {
                program: "powershell.exe".into(),
                args: vec!["-NoProfile".into(), "-NonInteractive".into(), "-Command".into(), script.into()],
                cwd: None,
                env: Vec::new(),
            })
            .await
            .unwrap();
        let leader = group.child.id().unwrap();
        let stdout = group.child.stdout.take().unwrap();
        let mut line = String::new();
        tokio::io::AsyncBufReadExt::read_line(&mut tokio::io::BufReader::new(stdout), &mut line).await.unwrap();
        let descendant: u32 = line.trim().parse().unwrap();
        assert!(noli_platform::process::exists(descendant));
        let status = group.terminate(Duration::from_secs(2)).await.unwrap();
        assert_eq!(status.code(), Some(noli_platform::process::TERMINATED_EXIT_CODE as i32));
        assert!(!noli_platform::process::exists(leader));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while noli_platform::process::exists(descendant) {
            assert!(tokio::time::Instant::now() < deadline, "the descendant survived");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Listing a folder on Windows: visible sub-folders only (no files,
    /// dot-folders or hidden ones), sorted, Git checkouts marked, with its
    /// parent; `~` is the profile folder.
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_folder_listing_matches_the_unix_script() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["zeta", "Alpha", ".dot", "beta", "hidden"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        std::fs::create_dir(dir.path().join("beta").join(".git")).unwrap();
        std::fs::write(dir.path().join("file.txt"), b"").unwrap();
        let hidden = std::process::Command::new("attrib").arg("+h").arg(dir.path().join("hidden")).status().unwrap();
        assert!(hidden.success());
        let host = Host::local();
        let listing = host.list_folders(dir.path().to_str().unwrap()).await.unwrap();
        let root = std::path::absolute(dir.path()).unwrap();
        assert_eq!(listing.path, root.to_str().unwrap());
        assert_eq!(listing.parent.as_deref(), root.parent().and_then(|parent| parent.to_str()));
        let names: Vec<_> = listing.entries.iter().map(|entry| (entry.name.as_str(), entry.is_git)).collect();
        assert_eq!(names, [("Alpha", false), ("beta", true), ("zeta", false)]);
        assert_eq!(listing.entries[1].path, root.join("beta").to_str().unwrap());
        let home = host.list_folders("~").await.unwrap();
        assert_eq!(home.path, std::env::home_dir().unwrap().to_str().unwrap());
        let error = host.list_folders(&format!("{}\\missing", root.display())).await.unwrap_err();
        assert!(matches!(&error, HostError::Failed(message) if message.contains("No such folder")), "{error:?}");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_facts_come_from_the_os() {
        let facts = Host::local().facts().await.unwrap();
        assert_eq!(facts.os, "windows");
        assert_eq!(facts.arch, std::env::consts::ARCH);
        assert_eq!(facts.hostname, noli_platform::host::hostname().unwrap().to_string_lossy());
        assert_eq!(facts.home, std::env::home_dir().unwrap().display().to_string());
        // Git for Windows prints `git version 2.x.y.windows.n`; the runner has it.
        assert!(facts.git_version.as_deref().is_some_and(|version| version.starts_with('2')), "{facts:?}");
    }
}
