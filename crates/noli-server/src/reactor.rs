//! Background source-control refresh: for each inbox thread of a Git
//! project, fetch and read its branch status, find and re-read its pull or
//! merge requests, and settle it when the user's policy says so.
//!
//! Runs every `refresh_interval_secs` (0 turns it off), at startup, after a
//! turn ends and on `threads.refresh_remote`. At most four threads (so at
//! most four repositories) are refreshed at once; fetches of one repository
//! are shared, and providers that report a rate limit are left alone for a
//! while. The core journals a thread only when something visible changed.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use noli_core::{ChangeLinkRecord, CommandId, DecidedEvent, ProjectId, ThreadId};
use noli_forge::{
    ChangeKey, ForgeError, Runner, Schedule, SettleInput, SettlePolicy,
    discover_changes_with_context, fetch_change, remote_status,
    settle_decision,
};
use noli_ui_api::{self as ui, ChangeLinkSource};
use parking_lot::Mutex;
use tokio::sync::{Notify, Semaphore, mpsc};

use crate::runtime::{Failure, Result, Runtime};

/// Repositories refreshed at once.
const PARALLEL: usize = 4;
/// A change state broadcast to its threads is not broadcast again within this.
const BROADCAST_WINDOW: Duration = Duration::from_secs(60);
/// Even an unchanged repository is fully re-read this often. The stamp
/// ([`dependency_files`]) covers what the local reconcile reads, except: a
/// system Git config created where none existed (its path is
/// build-specific), changes to SSH config files matched only by an
/// `Include` glob, and a replaced `git` or `ssh` binary. This bounds how
/// stale an observation can be in those cases; every other change is seen
/// on the next refresh interval, as before.
const FULL_REREAD: Duration = Duration::from_secs(600);

/// A project's last successful local observation.
#[derive(Clone)]
struct Observed {
    at: Instant,
    /// Git config digest (`config_fingerprint`).
    config: u64,
    /// Reactor generation when the observation started.
    generation: u64,
    /// The project record after the observation published.
    revision: ui::Cursor,
    /// Whether a fresh provider default applied (it expires in memory).
    provider_default: bool,
    /// Everything the observation read, stamped before it read it.
    files: Vec<std::path::PathBuf>,
    stamp: GitStamp,
}

/// A per-project single flight: tickets order requests, runs complete them.
#[derive(Default)]
struct Flight {
    running: bool,
    /// The ticket of the run in progress (or of the last one).
    started: u64,
    requested: u64,
    completed: u64,
    /// A pending ticket bypasses caches.
    forced: bool,
    result: Option<std::result::Result<ui::Project, Failure>>,
    done: Arc<Notify>,
}

/// A copy of `error` for another caller sharing the same run: same class,
/// code and message as the leader's.
fn shared_failure(error: &Failure) -> Failure {
    use noli_core::CoreError as E;
    match error {
        Failure::Other { class, code, message } => Failure::other(*class, code, message.clone()),
        Failure::Agent(error) => Failure::Agent(error.clone()),
        Failure::ForgeRateLimited { message, retry_after_ms } => Failure::ForgeRateLimited { message: message.clone(), retry_after_ms: *retry_after_ms },
        Failure::Core(error) => match error {
            E::UnknownThread(id) => Failure::Core(E::UnknownThread(id.clone())),
            E::UnknownProject(id) => Failure::Core(E::UnknownProject(id.clone())),
            E::UnknownOperation(id) => Failure::Core(E::UnknownOperation(id.clone())),
            E::InvalidInput(message) => Failure::Core(E::InvalidInput(message.clone())),
            E::Corrupt(message) => Failure::Core(E::Corrupt(message.clone())),
            E::Conflict { code, message } => Failure::Core(E::Conflict { code, message: message.clone() }),
            // Storage-level errors carry no cloneable source; keep their
            // public class, code and message.
            other => Failure::other(other.class(), other.code(), other.to_ui("").message),
        },
    }
}

/// The leader's hold on its flight; if dropped unfinished (its caller was
/// cancelled), a waiting caller leads the next run.
struct Lead<'a> {
    reactor: &'a Reactor,
    project: &'a str,
    armed: bool,
}

impl Lead<'_> {
    fn finish(&mut self, started: u64, result: &Result<ui::Project>) {
        self.armed = false;
        let mut flights = self.reactor.flights.lock();
        let flight = flights.entry(self.project.to_owned()).or_default();
        flight.running = false;
        flight.completed = flight.completed.max(started);
        flight.result = Some(match result {
            Ok(project) => Ok(project.clone()),
            Err(error) => Err(shared_failure(error)),
        });
        flight.done.notify_waiters();
    }
}

impl Drop for Lead<'_> {
    fn drop(&mut self) {
        if !self.armed { return; }
        let mut flights = self.reactor.flights.lock();
        if let Some(flight) = flights.get_mut(self.project) {
            flight.running = false;
            flight.done.notify_waiters();
        }
    }
}

/// Metadata of every dependency file, plus the environment Git and SSH run
/// with. Equal stamps mean the local reconcile would read the same answers.
#[derive(Clone, Debug, PartialEq, Eq)]
struct GitStamp(Vec<Option<(std::time::SystemTime, u64)>>, Vec<(String, String)>);

fn git_stamp(files: &[std::path::PathBuf], env: Vec<(String, String)>) -> GitStamp {
    GitStamp(files.iter().map(|file| {
        std::fs::metadata(file).ok().and_then(|meta| Some((meta.modified().ok()?, meta.len())))
    }).collect(), env)
}

/// The variables that select Git and SSH configuration, as commands see them
/// (the login environment over this process's).
async fn git_environment(runtime: &Runtime) -> Option<Vec<(String, String)>> {
    let login = runtime.host.login_env().await.ok()?;
    let relevant = |key: &str| key.starts_with("GIT_") || matches!(key, "HOME" | "XDG_CONFIG_HOME" | "PATH");
    let mut env = std::env::vars().filter(|(key, _)| relevant(key)).collect::<std::collections::BTreeMap<_, _>>();
    env.extend(login.iter().filter(|(key, _)| relevant(key)).cloned());
    Some(env.into_iter().collect())
}

/// What a local reconcile of `paths` reads: per path the folder, `.git`,
/// `HEAD`, index, `packed-refs`, ref directories and each remote's `HEAD`;
/// every config file Git reported (`config_files`) plus the user and global
/// candidates and every `include`/`includeIf` target, present or not; and
/// the SSH config remote resolution reads.
fn dependency_files(paths: &[String], env: &[(String, String)], config_files: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
    use std::path::{Path, PathBuf};
    let var = |name: &str| env.iter().find(|(key, _)| key == name).map(|(_, value)| PathBuf::from(value));
    let relative = |base: &Path, text: &str| {
        let path = Path::new(text.trim());
        if path.is_absolute() { path.to_owned() } else { base.join(path) }
    };
    let home = var("HOME");
    let mut files: Vec<PathBuf> = Vec::new();
    let mut configs: Vec<PathBuf> = config_files.to_vec();
    for path in paths {
        let root = Path::new(path);
        let dot = root.join(".git");
        files.extend([root.to_owned(), dot.clone()]);
        // A linked worktree or submodule has a `.git` file naming its Git dir.
        let git_dir = match regular_text(&dot) {
            Some(text) => match text.strip_prefix("gitdir:") {
                Some(dir) => relative(root, dir),
                None => continue,
            },
            None => dot,
        };
        let common = regular_text(&git_dir.join("commondir"))
            .map_or_else(|| git_dir.clone(), |dir| relative(&git_dir, &dir));
        files.extend(["HEAD", "index", "commondir"].map(|name| git_dir.join(name)));
        configs.extend([git_dir.join("config.worktree"), common.join("config")]);
        files.extend(["packed-refs", "refs", "refs/heads", "refs/remotes"].map(|name| common.join(name)));
        if let Ok(remotes) = std::fs::read_dir(common.join("refs/remotes")) {
            let mut remotes = remotes.flatten().map(|entry| entry.path()).collect::<Vec<_>>();
            remotes.sort();
            for remote in remotes { files.push(remote.join("HEAD")); files.push(remote); }
        }
    }
    let xdg = var("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|home| home.join(".config")));
    configs.extend(xdg.map(|xdg| xdg.join("git/config")));
    configs.extend(home.as_ref().map(|home| home.join(".gitconfig")));
    configs.extend(["GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM"].iter().filter_map(|name| var(name)));
    configs.push(PathBuf::from("/etc/gitconfig"));
    // Includes, recursively, whether their condition currently holds or not.
    // Git reported its own parse of the include values it read (relative
    // ones resolved, `~/` left to expand here); the files are parsed too.
    let expand = |path: PathBuf| match (path.strip_prefix("~"), &home) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => path,
    };
    let mut seen = std::collections::HashSet::new();
    while let Some(config) = configs.pop() {
        let config = expand(config);
        if seen.len() > 64 || !seen.insert(config.clone()) { continue; }
        configs.extend(include_targets(&config));
        files.push(config);
    }
    // `ssh -G` resolves SSH remotes from these, following literal includes.
    let mut ssh_seen = std::collections::HashSet::new();
    if let Some(home) = &home {
        let ssh = home.join(".ssh");
        ssh_includes(&ssh.join("config"), &ssh, home, &mut ssh_seen, &mut files);
        files.push(ssh);
    }
    let system = PathBuf::from("/etc/ssh");
    ssh_includes(&system.join("ssh_config"), &system, home.as_deref().unwrap_or(Path::new("/")), &mut ssh_seen, &mut files);
    files.push(system.join("ssh_config.d"));
    files
}

/// `path` values of `[include]` and `[includeIf "…"]` sections, parsed as
/// Git does (quotes, escapes, trailing comments). `~/` is expanded by the
/// caller; relative paths are relative to the including file.
fn include_targets(config: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Some(text) = regular_text(config) else { return Vec::new(); };
    let mut include = false;
    let mut targets = Vec::new();
    for line in text.lines() {
        let line = line.trim_start();
        if let Some(section) = line.strip_prefix('[') {
            let name = section.split(|c: char| c == ']' || c.is_whitespace()).next().unwrap_or_default().to_ascii_lowercase();
            include = name == "include" || name == "includeif";
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue; };
        if !include || !key.trim().eq_ignore_ascii_case("path") { continue; }
        let value = git_value(value);
        if value.is_empty() { continue; }
        let target = std::path::Path::new(&value);
        targets.push(if target.is_absolute() || value.starts_with('~') { target.to_owned() }
            else { config.parent().unwrap_or(std::path::Path::new("/")).join(target) });
    }
    targets
}

/// A Git config value: quoted spans keep whitespace and comment characters,
/// `\"`, `\\`, `\n`, `\t`, `\b` are escapes, and `;`/`#` outside quotes
/// start a comment. Surrounding unquoted whitespace is dropped.
fn git_value(raw: &str) -> String {
    let mut value = String::new();
    let mut quoted = false;
    let mut space = String::new();
    let mut chars = raw.trim_start().chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => { value.push_str(&std::mem::take(&mut space)); quoted = !quoted; }
            '\\' => {
                value.push_str(&std::mem::take(&mut space));
                match chars.next() {
                    Some('n') => value.push('\n'),
                    Some('t') => value.push('\t'),
                    Some('b') => value.push('\u{8}'),
                    Some(other) => value.push(other),
                    None => {}
                }
            }
            ';' | '#' if !quoted => break,
            c if c.is_whitespace() && !quoted => space.push(c),
            c => { value.push_str(&std::mem::take(&mut space)); value.push(c); }
        }
    }
    value
}

/// A regular file's text; never opens a FIFO or device, which could block.
fn regular_text(path: &std::path::Path) -> Option<String> {
    std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file)?;
    noli_platform::fs::read_to_string(path).ok()
}

/// An SSH config file and its literal (glob-free) `Include` targets,
/// recursively; relative targets resolve against `base`, as SSH does.
fn ssh_includes(config: &std::path::Path, base: &std::path::Path, home: &std::path::Path,
    seen: &mut std::collections::HashSet<std::path::PathBuf>, files: &mut Vec<std::path::PathBuf>) {
    if seen.len() > 64 || !seen.insert(config.to_owned()) { return; }
    files.push(config.to_owned());
    let Some(text) = regular_text(config) else { return; };
    let targets = text.lines().filter_map(|line| {
        let (key, value) = line.trim().split_once(|c: char| c.is_whitespace() || c == '=')?;
        key.eq_ignore_ascii_case("include").then_some(value)
    }).flat_map(str::split_whitespace).map(|target| target.trim_matches('"'))
        .filter(|target| !target.contains(['*', '?', '['])).map(|target| match target.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None if target.starts_with('/') => target.into(),
            None => base.join(target),
        }).collect::<Vec<_>>();
    for target in targets { ssh_includes(&target, base, home, seen, files); }
}

type Slot<T> = Arc<tokio::sync::Mutex<Option<T>>>;
type Slots<K, T> = Mutex<HashMap<K, Slot<T>>>;
type ForgeResult<T> = std::result::Result<T, ForgeError>;

/// Lives for one sweep/request batch only. Local facts never cross a sweep.
#[derive(Default)]
struct Observations {
    workspaces: Slots<(u64, String, Option<String>, Option<String>), WorkspaceObservation>,
    discoveries: Slots<String, ForgeResult<Vec<ui::ChangeRequest>>>,
    changes: Slots<(u64, String, ChangeKey), ForgeResult<ui::ChangeRequest>>,
    clients: Slots<ui::ForgeRepositoryRef, ForgeResult<(crate::forge_accounts::AuthorizedForgeClient, ui::ForgeCacheContext)>>,
    ci: crate::forge_ci::NativeCiSweep,
}

impl Observations {
    async fn client(&self, runtime: &Runtime, identity: &ui::RepositoryIdentity)
        -> ForgeResult<(crate::forge_accounts::AuthorizedForgeClient, ui::ForgeCacheContext)> {
        let repository = identity.repository_ref().ok_or_else(|| ForgeError::Auth("Connect account in Forge settings.".into()))?;
        let slot = slot(&self.clients, repository.clone());
        let mut cached = slot.lock().await;
        if let Some(Ok((client, context))) = cached.as_ref() {
            client.ensure_current().await?;
            let known = runtime.core().forge_repository(&repository).map_err(|_| ForgeError::Failed("Native repository storage is unavailable.".into()))?;
            if known.as_ref().is_none_or(|known| known.path != identity.path || identity.web_url.as_deref() != Some(known.web_url.as_str())) {
                return Err(ForgeError::Conflict("The native repository identity changed.".into()));
            }
            return Ok((client.clone(), context.clone()));
        }
        let result = runtime.native_change_client(identity).await.map_err(crate::native_cutover::forge_error);
        if result.is_ok() { *cached = Some(result.clone()); }
        result
    }

    async fn read_change(&self, reactor: &Reactor, runtime: &Runtime, thread: &str,
        change: &ui::ChangeRequest, generation: u64, now: i64) -> ForgeResult<ui::ChangeRequest> {
        let key = ChangeKey::of(change);
        let identity = runtime.native_change_identity(thread, &key).await.map_err(crate::native_cutover::forge_error)?;
        let (client, context) = self.client(runtime, &identity).await?;
        client.ensure_current().await?;
        if runtime.native_change_identity(thread, &key).await.map_err(crate::native_cutover::forge_error)? != identity {
            return Err(ForgeError::Conflict("The review source changed during native authorization.".into()));
        }
        let slot = slot(&self.changes, (generation, format!("{context:?}"), key.clone()));
        let mut cached = slot.lock().await;
        let read = if let Some(read) = cached.as_ref() { read.clone() } else {
            let cancel = tokio_util::sync::CancellationToken::new();
            let _cancel_on_drop = cancel.clone().drop_guard();
            fetch_change(&client, &context, &identity, &key, change.link, now,
                (!change.url.is_empty()).then_some(change.url.as_str()), &cancel).await
        };
        client.ensure_current().await?;
        if runtime.native_change_identity(thread, &key).await.map_err(crate::native_cutover::forge_error)? != identity {
            return Err(ForgeError::Conflict("The review source changed during its native read.".into()));
        }
        reactor.limits.record(change.forge, &change.host, &read);
        if read.is_ok() { *cached = Some(read.clone()); }
        read.map(|mut read| { read.link = change.link; read })
    }
}

#[derive(Clone)]
struct WorkspaceObservation {
    status: Option<ui::GitRemoteStatus>,
    context: ForgeResult<(noli_forge::ReviewContext, u64)>,
}

#[derive(Clone)]
struct Discovery {
    at: Instant,
    context: String,
    config: u64,
    generation: u64,
}

fn slot<K: std::hash::Hash + Eq, T>(slots: &Slots<K, T>, key: K) -> Slot<T> {
    slots
        .lock()
        .entry(key)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None)))
        .clone()
}

fn context_key(context: &noli_forge::ReviewContext) -> String {
    // Full identities include provider, remote and HTTP scheme, not just branch.
    format!(
        "{:?}\n{:?}\n{}",
        context.target, context.head, context.branch
    )
}


pub struct Reactor {
    fetcher: noli_forge::Fetcher,
    limits: noli_forge::RateLimits,
    gate: Semaphore,
    requests: mpsc::UnboundedSender<String>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<String>>>,
    wake: Arc<Notify>,
    discovered: Mutex<HashMap<String, Discovery>>,
    refreshed: Mutex<HashMap<String, Instant>>,
    refresh_warnings: Mutex<HashMap<String, (String, Instant)>>,
    fresh_requests: Mutex<std::collections::HashSet<String>>,
    /// The last successful local observation of each project path. Short
    /// holds only.
    projects: Mutex<HashMap<String, Observed>>,
    /// One reconcile in flight per project; callers share its result.
    flights: Mutex<HashMap<String, Flight>>,
    /// Change states recently broadcast by [`Self::observed_change`].
    broadcast: Mutex<HashMap<ChangeKey, (ui::ChangeRequestState, Instant)>>,
    refreshing: tokio::sync::Mutex<()>,
    defaults: tokio::sync::Mutex<HashMap<String, (ui::RepositoryIdentity, Instant)>>,
    generation: AtomicU64,
    /// Automatic project-to-repository connection state; see `forge_auto_connect`.
    pub(crate) auto_connect: crate::forge_auto_connect::AutoConnect,
}

impl std::fmt::Debug for Reactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reactor").finish_non_exhaustive()
    }
}

impl Reactor {
    pub fn new() -> Self {
        let (requests, receiver) = mpsc::unbounded_channel();
        Self {
            fetcher: noli_forge::Fetcher::default(),
            limits: noli_forge::RateLimits::default(),
            gate: Semaphore::new(PARALLEL),
            requests,
            receiver: Mutex::new(Some(receiver)),
            wake: Arc::new(Notify::new()),
            discovered: Mutex::new(HashMap::new()),
            refreshed: Mutex::new(HashMap::new()),
            refresh_warnings: Mutex::new(HashMap::new()),
            fresh_requests: Mutex::new(std::collections::HashSet::new()),
            projects: Mutex::new(HashMap::new()),
            flights: Mutex::new(HashMap::new()),
            broadcast: Mutex::new(HashMap::new()),
            refreshing: tokio::sync::Mutex::new(()),
            defaults: tokio::sync::Mutex::new(HashMap::new()),
            generation: AtomicU64::new(0),
            auto_connect: crate::forge_auto_connect::AutoConnect::default(),
        }
    }


    /// Asks for a refresh of one thread soon (after a turn ends).
    pub fn request(&self, thread: &str) {
        let _ = self.requests.send(thread.to_owned());
    }

    /// Bypass provider cadence after user/agent activity, without forcing Git fetch.
    pub(crate) fn request_fresh(&self, thread: &str) {
        self.fresh_requests.lock().insert(thread.to_owned());
        self.request(thread);
    }

    /// A thread became an eligible owner again (unarchived): change states
    /// broadcast while it was not may concern it, so re-read it.
    pub(crate) fn eligibility_changed(&self, thread: &str) {
        self.broadcast.lock().clear();
        self.request_fresh(thread);
    }

    pub(crate) fn observation_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// A fresh provider observation is a hint; each owner still proves settlement itself.
    /// Threads sharing a change each observe its transition; the first
    /// broadcast already requested them all, so repeats within
    /// [`BROADCAST_WINDOW`] skip the scan of every thread.
    pub(crate) fn observed_change(&self, runtime: &Runtime, change: &ui::ChangeRequest) -> Result<()> {
        let key = ChangeKey::of(change);
        let now = Instant::now();
        {
            let mut broadcast = self.broadcast.lock();
            broadcast.retain(|_, (_, at)| now.duration_since(*at) < BROADCAST_WINDOW);
            if broadcast.get(&key).is_some_and(|(state, _)| *state == change.state) { return Ok(()); }
        }
        for thread in runtime.core().list_threads()? {
            if thread.state == ui::ThreadState::Archived {
                continue;
            }
            if thread.changes.iter().find(|old| ChangeKey::of(old) == key)
                .is_none_or(|old| old.state != change.state)
                && runtime.core().change_links(&ThreadId::new(&thread.id))?.iter()
                    .any(|link| !link.dismissed && link_matches(link, &key))
            {
                self.request_fresh(&thread.id);
            }
        }
        self.broadcast.lock().insert(key, (change.state, now));
        Ok(())
    }

    pub(crate) async fn context_current(
        &self,
        runtime: &Runtime,
        summary: &ui::ThreadSummary,
        context: &noli_forge::ReviewContext,
        config: u64,
        generation: u64,
    ) -> Result<bool> {
        let runner = runtime.runner();
        let path = &summary.workspace.path;
        let branch = crate::workspace::current_branch(&runtime.host, path).await?;
        let current = if branch.as_deref() == Some(context.branch.as_str())
            && config_fingerprint(&runner, path).await.map_err(Failure::forge)? == config
        {
            runtime.discover_forge_context(summary.project_id.as_deref(), path, &context.branch, None, None).await
                .is_ok_and(|current| current.head == context.head && current.target == context.target
                    && current.branch == context.branch && current.target_branch == context.target_branch
                    && current.publish_remote == context.publish_remote && current.candidates == context.candidates)
        } else { false };
        let current = current
            && config_fingerprint(&runner, path).await.map_err(Failure::forge)? == config
            && crate::workspace::current_branch(&runtime.host, path).await?.as_deref() == Some(context.branch.as_str());
        if !current || self.generation.load(Ordering::Acquire) != generation {
            self.discovered.lock().remove(&summary.id);
            self.refreshed.lock().remove(&summary.id);
            self.request_fresh(&summary.id);
            return Ok(false);
        }
        Ok(true)
    }

    #[cfg(test)]
    #[allow(clippy::expect_used)]
    pub(crate) fn take_test_requests(&self) -> mpsc::UnboundedReceiver<String> {
        self.receiver.lock().take().expect("test owns the reactor request receiver")
    }

    /// Re-reads the settings (the interval changed).
    pub fn wake(&self) {
        self.wake.notify_one();
    }
    pub(crate) fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.discovered.lock().clear();
        self.refreshed.lock().clear();
    }

    /// The background loop. Ends when the runtime is dropped.
    pub async fn run(runtime: Weak<Runtime>) {
        let Some(mut receiver) = runtime
            .upgrade()
            .and_then(|r| r.reactor.receiver.lock().take())
        else {
            return;
        };
        if let Some(rt) = runtime.upgrade() {
            tokio::spawn(async move { refresh_all(&rt).await });
        }
        let mut deadline = tokio::time::Instant::now();
        let mut interval = None;
        loop {
            let Some(rt) = runtime.upgrade() else { return };
            let secs = rt
                .core()
                .settings()
                .map(|(s, _)| s.refresh_interval_secs)
                .unwrap_or(60);
            if interval != Some(secs) {
                deadline = tokio::time::Instant::now() + Duration::from_secs(u64::from(secs));
                interval = Some(secs);
            }
            let wake = rt.reactor.wake.clone();
            drop(rt);
            let woken = wake.notified();
            let tick = async {
                if secs == 0 {
                    std::future::pending::<()>().await;
                } else {
                    tokio::time::sleep_until(deadline).await;
                }
            };
            tokio::select! {
                () = tick => {
                    deadline = tokio::time::Instant::now() + Duration::from_secs(u64::from(secs));
                    if let Some(rt) = runtime.upgrade() {
                        tokio::spawn(async move { refresh_all(&rt).await });
                    }
                }
                Some(thread) = receiver.recv() => {
                    if let Some(rt) = runtime.upgrade() {
                        let mut threads = vec![thread];
                        while let Ok(thread) = receiver.try_recv() {
                            if !threads.contains(&thread) { threads.push(thread); }
                        }
                        let threads = threads.into_iter().map(|thread| {
                            let fresh = rt.reactor.fresh_requests.lock().remove(&thread);
                            (thread, fresh)
                        }).collect();
                        tokio::spawn(async move { refresh_threads(&rt, threads).await; });
                    }
                }
                () = woken => { interval = None; }
            }
        }
    }

    /// Local project observations. Callers for one project share a single
    /// in-flight reconcile without holding any lock across its Git work; a
    /// forced caller waits for a run that starts after it asked. An
    /// unforced caller skips Git when the repository's files are unchanged
    /// (see [`git_stamp`]).
    pub(crate) async fn reconcile_project(
        &self,
        runtime: &Runtime,
        project_id: &str,
        force: bool,
    ) -> Result<ui::Project> {
        let project = runtime.project(project_id)?;
        if project.clone.is_some() {
            return Ok(project);
        }
        if !force && self.unchanged(runtime, &project).await {
            return Ok(project);
        }
        let ticket = {
            let mut flights = self.flights.lock();
            let flight = flights.entry(project_id.to_owned()).or_default();
            flight.forced |= force;
            // An unforced caller accepts the run in progress.
            let ticket = if flight.running && !force { flight.started } else { flight.started + 1 };
            flight.requested = flight.requested.max(ticket);
            ticket
        };
        loop {
            let done: Arc<Notify>;
            let notified;
            let lead = {
                let mut flights = self.flights.lock();
                let flight = flights.entry(project_id.to_owned()).or_default();
                if flight.completed >= ticket {
                    return match &flight.result {
                        Some(Ok(project)) => Ok(project.clone()),
                        Some(Err(error)) => Err(shared_failure(error)),
                        None => Err(Failure::internal("project.reconcile", "The reconcile result is missing.")),
                    };
                }
                if flight.running {
                    done = flight.done.clone();
                    // Created under the lock: the leader's notify cannot be missed.
                    notified = Some(done.notified());
                    None
                } else {
                    flight.running = true;
                    flight.started = flight.requested;
                    notified = None;
                    Some((flight.started, std::mem::take(&mut flight.forced)))
                }
            };
            if let Some((started, forced)) = lead {
                let mut lead = Lead { reactor: self, project: project_id, armed: true };
                let result = self.observe_project(runtime, project_id, forced).await;
                lead.finish(started, &result);
                return result;
            }
            if let Some(notified) = notified { notified.await; }
        }
    }

    /// The last observation still describes the project: it is under five
    /// seconds old, or it is under [`FULL_REREAD`] old and its generation,
    /// project record, provider default, dependency files and environment
    /// are unchanged.
    async fn unchanged(&self, runtime: &Runtime, project: &ui::Project) -> bool {
        let Some(observed) = self.projects.lock().get(&project.path).cloned() else { return false; };
        if observed.at.elapsed() < Duration::from_secs(5) { return true; }
        if observed.at.elapsed() >= FULL_REREAD
            || observed.generation != self.generation.load(Ordering::Acquire)
            || observed.revision != project.revision
            || self.provider_default(&project.path, project.repository.as_ref()).await != observed.provider_default
        {
            return false;
        }
        let Some(env) = git_environment(runtime).await else { return false; };
        let files = observed.files.clone();
        tokio::task::spawn_blocking(move || git_stamp(&files, env)).await.is_ok_and(|stamp| stamp == observed.stamp)
    }

    /// A provider-read default branch for this repository, fresh enough to
    /// win over the local `origin/HEAD`.
    async fn provider_default(&self, path: &str, repository: Option<&ui::RepositoryIdentity>) -> bool {
        self.defaults.lock().await.get(path).is_some_and(|(identity, at)| {
            repository.is_some_and(|current| current.same_repository(identity))
                && at.elapsed() < Duration::from_secs(300)
        })
    }

    /// One full local observation of a project, run by the flight's leader.
    async fn observe_project(&self, runtime: &Runtime, project_id: &str, force: bool) -> Result<ui::Project> {
        let project = runtime.project(project_id)?;
        if project.clone.is_some() {
            return Ok(project);
        }
        // A folder that is gone: the cleanup worker removes the project.
        let folder = project.path.clone();
        if tokio::task::spawn_blocking(move || crate::sources::folder_gone(&folder)).await.unwrap_or(false) {
            runtime.request_missing_project_check();
        }
        let previous = self.projects.lock().remove(&project.path);
        if force {
            self.invalidate();
        }
        let mut generation = self.generation.load(Ordering::Acquire);
        // Stamped before reading, so a change during the run is seen next time.
        let env = git_environment(runtime).await.unwrap_or_default();
        let stamped = match &previous {
            Some(previous) => previous.files.clone(),
            None => {
                let (paths, env) = (vec![project.path.clone()], env.clone());
                tokio::task::spawn_blocking(move || dependency_files(&paths, &env, &[])).await
                    .map_err(|error| Failure::internal("project.stamp", error.to_string()))?
            }
        };
        let (files, stamp_env) = (stamped.clone(), env.clone());
        let stamp = tokio::task::spawn_blocking(move || git_stamp(&files, stamp_env)).await
            .map_err(|error| Failure::internal("project.stamp", error.to_string()))?;
        let (is_git, mut default_branch) =
            crate::workspace::observe_git(&runtime.host, &project.path).await?;
        let runner = runtime.runner();
        let repository = if is_git {
            runtime.discover_forge_repository(project_id, &project.path).await
                .map_err(|error| {
                    Failure::other(
                        ui::ErrorClass::Workspace,
                        "git_discovery_failed",
                        error.to_string(),
                    )
                })?
        } else {
            None
        };
        let (config, config_files) = if is_git {
            config_observation(&runner, &project.path)
                .await
                .map_err(Failure::forge)?
        } else {
            (0, Vec::new())
        };
        if previous.is_some_and(|previous| previous.config != config) {
            self.invalidate();
            self.fetcher.invalidate().await;
            // This observation already reflects its own invalidation; any
            // other one since it started still forces the next re-read.
            if self.generation.load(Ordering::Acquire) == generation + 1 { generation += 1; }
        }
        let provider_default = self.provider_default(&project.path, repository.as_ref()).await;
        if is_git
            && repository == project.repository
            && (default_branch.is_none() || provider_default)
        {
            default_branch = project.default_branch.clone();
        }
        let mut events = Vec::new();
        if project.is_git != is_git || project.default_branch != default_branch {
            events.push(DecidedEvent::ProjectGitReconciled {
                project_id: ProjectId::new(project_id),
                is_git,
                default_branch,
            });
        }
        if project.repository != repository {
            events.push(DecidedEvent::ProjectRepositorySet {
                project_id: ProjectId::new(project_id),
                repository,
            });
            // A new or changed remote may name a repository that an existing account can open.
            runtime.schedule_forge_auto_connect();
        }
        if !events.is_empty() {
            runtime
                .core()
                .apply(None, &CommandId::generate(), events, Vec::new())?;
        }
        let threads = runtime.core().list_threads()?;
        let mut branches: HashMap<String, Option<String>> = HashMap::new();
        for thread in threads.iter().filter(|t| {
            t.project_id.as_deref() == Some(project_id)
                && t.workspace.kind == ui::WorkspaceKind::Checkout
        }) {
            let branch = if let Some(branch) = branches.get(&thread.workspace.path) {
                branch.clone()
            } else {
                let branch = if is_git {
                    crate::workspace::current_branch(&runtime.host, &thread.workspace.path).await?
                } else {
                    None
                };
                branches.insert(thread.workspace.path.clone(), branch.clone());
                branch
            };
            if thread.workspace.branch != branch {
                runtime.core().apply(
                    Some(&ThreadId::new(&thread.id)),
                    &CommandId::generate(),
                    vec![DecidedEvent::ThreadCheckoutObserved { branch }],
                    Vec::new(),
                )?;
                self.discovered.lock().remove(&thread.id);
                self.refreshed.lock().remove(&thread.id);
            }
        }
        let current = runtime.project(project_id)?;
        if project.repository != current.repository {
            for thread in threads
                .iter()
                .filter(|t| t.project_id.as_deref() == Some(project_id))
            {
                self.discovered.lock().remove(&thread.id);
                self.refreshed.lock().remove(&thread.id);
            }
        }
        let mut paths = vec![project.path.clone()];
        paths.extend(branches.into_keys().filter(|path| *path != project.path));
        paths.sort();
        paths.dedup();
        let files = tokio::task::spawn_blocking({
            let env = env.clone();
            move || dependency_files(&paths, &env, &config_files)
        }).await.map_err(|error| Failure::internal("project.stamp", error.to_string()))?;
        // A dependency first seen in this run (a new checkout, an included
        // config) is stamped now: a change to it during the run waits for
        // the next full re-read at the latest.
        let stamp = if files == stamped { stamp } else {
            let files = files.clone();
            tokio::task::spawn_blocking(move || git_stamp(&files, env)).await
                .map_err(|error| Failure::internal("project.stamp", error.to_string()))?
        };
        let provider_default = self.provider_default(&current.path, current.repository.as_ref()).await;
        self.projects.lock().insert(project.path, Observed {
            at: Instant::now(), config, generation, revision: current.revision, provider_default, files, stamp,
        });
        Ok(current)
    }

    /// Refreshes one thread. `force` fetches even if the last fetch is
    /// recent and re-reads every linked change.
    pub async fn refresh_thread(
        &self,
        runtime: &Arc<Runtime>,
        thread: &str,
        force: bool,
    ) -> Result<()> {
        if force {
            self.invalidate();
        }
        let result = self
            .refresh_observed(runtime, thread, force, force, &Observations::default())
            .await;
        if result.is_err() {
            self.discovered.lock().remove(thread);
            self.refreshed.lock().remove(thread);
        }
        result
    }

    async fn refresh_observed(
        &self,
        runtime: &Arc<Runtime>,
        thread: &str,
        force: bool,
        fresh: bool,
        observations: &Observations,
    ) -> Result<()> {
        let _permit = self.gate.acquire().await.map_err(|_| {
            Failure::other(
                ui::ErrorClass::Unavailable,
                "server.shutting_down",
                "The server is shutting down.",
            )
        })?;
        let core = runtime.core();
        let id = ThreadId::new(thread);
        let before = runtime.summary(thread)?;
        if before.state == ui::ThreadState::Archived {
            return Ok(());
        }
        if !fresh
            && quiet(&before, now_ms())
            && self
                .refreshed
                .lock()
                .get(thread)
                .is_some_and(|at| at.elapsed() < Schedule::CLOSED)
        {
            return Ok(());
        }
        let mut healthy = true;
        self.discovered
            .lock()
            .retain(|_, observation| observation.at.elapsed() <= Schedule::CLOSED);
        let project = if let Some(project_id) = &before.project_id {
            match runtime.reconcile_project(project_id, force).await {
                Ok(project) => Some(project),
                Err(error) => {
                    healthy = false;
                    tracing::debug!(thread_id = %thread, %error, "local reconciliation failed");
                    None
                }
            }
        } else {
            None
        };
        let generation = self.generation.load(Ordering::Acquire);
        let summary = runtime.summary(thread)?;
        let runner = runtime.runner();
        let now = now_ms();

        // Local facts are shared only by the same path/branch/default in this
        // batch. Dirty state never crosses distinct worktrees or sweeps.
        let workspace = if let Some(project) =
            project.as_ref().filter(|p| p.is_git && p.clone.is_none())
        {
            let key = (
                generation,
                summary.workspace.path.clone(),
                summary.workspace.branch.clone(),
                project.default_branch.clone(),
            );
            let slot = slot(&observations.workspaces, key);
            let mut cached = slot.lock().await;
            if cached.is_none() {
                // Owned worktree branch names identify ownership, not necessarily
                // the branch currently checked out by an agent's Git commands.
                // Review discovery follows Git HEAD without rewriting ownership.
                let branch = if summary.workspace.kind == ui::WorkspaceKind::Worktree {
                    crate::workspace::current_branch(&runtime.host, &summary.workspace.path).await?
                } else {
                    summary.workspace.branch.clone()
                };
                let status = remote_status(
                    &runner,
                    &self.fetcher,
                    &summary.workspace.path,
                    branch.as_deref(),
                    project.default_branch.as_deref(),
                    summary.git.as_ref(),
                    force,
                    now,
                )
                .await;
                let context = if let Some(branch) = branch.as_deref() {
                    let config = if summary.workspace.kind == ui::WorkspaceKind::Checkout
                        && summary.workspace.path == project.path
                    {
                        let cached = self.projects.lock().get(&project.path).map(|observed| observed.config);
                        cached.ok_or_else(|| {
                            ForgeError::Failed(
                                "Repository configuration observation is unavailable.".into(),
                            )
                        })
                    } else {
                        config_fingerprint(&runner, &summary.workspace.path).await
                    };
                    match config {
                        Ok(config) => {
                            runtime.discover_forge_context(summary.project_id.as_deref(), &summary.workspace.path, branch, None, None)
                                .await.map_err(|error| ForgeError::Failed(error.to_string()))
                                .map(|context| (context, config))
                        }
                        Err(error) => Err(error),
                    }
                } else {
                    Err(ForgeError::Input("The workspace has no branch.".into()))
                };
                *cached = Some(WorkspaceObservation { status, context });
            }
            cached.clone()
        } else {
            None
        };
        // Fetch is Git transport only: its failure stays visible in the
        // recorded status but says nothing about provider review state, so it
        // never suppresses review discovery or settlement. Unreadable local
        // Git still does.
        if let Some(status) = workspace
            .as_ref()
            .and_then(|workspace| workspace.status.as_ref())
        {
            core.record_git_status(&id, status)?;
        } else if workspace.is_some() {
            healthy = false;
        }

        // Provider reads retain their original timestamps. Revalidation ignores
        // unrelated journal output, never actual thread/project changes.
        let (settings, _) = core.settings()?;
        let schedule = Schedule {
            interval: Duration::from_secs(u64::from(settings.refresh_interval_secs.max(1))),
        };
        let links = core.change_links(&id)?;
        let (context, config) = match workspace.as_ref().map(|workspace| &workspace.context) {
            Some(Ok((context, config)))
                if healthy && project.as_ref().is_some_and(|p| p.repository.is_some()) =>
            {
                (Some(context), *config)
            }
            Some(Err(error)) => {
                healthy = false;
                tracing::debug!(%error, "review context unavailable");
                (None, 0)
            }
            _ => (None, 0),
        };
        if let (Some(project), Some(context)) = (project.as_ref(), context.as_ref()) {
            let mut defaults = self.defaults.lock().await;
            let due = force
                || defaults.get(&project.path).is_none_or(|(identity, at)| {
                    identity != &context.target || at.elapsed() >= Duration::from_secs(300)
                });
            if due {
                let mut identity = context.target.clone();
                let cancel = tokio_util::sync::CancellationToken::new();
                match runtime.refresh_forge_identity(&project.id, noli_core::ForgeRemoteDirection::Fetch, &mut identity, force, &cancel)
                    .await.map(|repository| repository.default_branch) {
                    Ok(Some(branch)) => {
                        let live = runtime.project(&project.id)?;
                        if live.default_branch.as_deref() != Some(branch.as_str()) {
                            if !self.context_current(runtime, &summary, context, config, generation).await? { return Ok(()); }
                            let Some(head) = publication_head(runtime, &summary, Some(project))?
                            else {
                                self.request_fresh(thread);
                                return Ok(());
                            };
                            let observed_head = head;
                            core.apply_at_head(
                                None,
                                &CommandId::generate(),
                                vec![DecidedEvent::ProjectGitReconciled {
                                    project_id: ProjectId::new(&project.id),
                                    is_git: true,
                                    default_branch: Some(branch),
                                }],
                                Vec::new(),
                                Some(observed_head),
                            )?;
                            // Our metadata write invalidates the context token too.
                            // Start a new refresh instead of relabeling stale reads.
                            defaults.insert(
                                project.path.clone(),
                                (context.target.clone(), Instant::now()),
                            );
                            self.request_fresh(thread);
                            return Ok(());
                        }
                        defaults.insert(
                            project.path.clone(),
                            (context.target.clone(), Instant::now()),
                        );
                    }
                    Ok(None) => {}
                    Err(error) => {
                        healthy = false;
                        tracing::debug!(%error, "repository default refresh failed");
                    }
                }
            }
        }
        if let Some(context) = context.as_ref()
            && !core.forge_review_context_matches(
                &id,
                project.as_ref().map(|project| ProjectId::new(&project.id)).as_ref(),
                &context.target,
                &context.head,
                &context.branch,
            )?
        {
            if !self.context_current(runtime, &summary, context, config, generation).await? { return Ok(()); }
            let Some(head) = publication_head(runtime, &summary, project.as_ref())? else {
                self.request_fresh(thread);
                return Ok(());
            };
            let observed_head = head;
            core.apply_at_head(
                Some(&id),
                &CommandId::generate(),
                vec![DecidedEvent::ThreadReviewContextObserved {
                    target_key: context.target.key.clone(),
                    head_key: context.head.key.clone(),
                    branch: context.branch.clone(),
                }],
                Vec::new(),
                Some(observed_head),
            )?;
            core.bind_forge_review_context(&id, &context.target, &context.head, &context.branch)?;
            self.discovered.lock().remove(thread);
            self.request_fresh(thread);
            return Ok(());
        }
        if let Some(context) = context.as_ref()
            && context.target.stable.is_some() && context.head.stable.is_some()
            && !core.has_forge_review_context(&id)? {
            if !self.context_current(runtime, &summary, context, config, generation).await? { return Ok(()); }
            core.bind_forge_review_context(&id, &context.target, &context.head, &context.branch)?;
        }
        if context
            .as_ref()
            .is_some_and(|context| context.target.forge.is_none())
        {
            healthy = false;
        }
        let candidate = settlement_candidate(runtime, &summary, &settings, now)?;
        if let Some(context) = context.as_ref()
            && self.should_discover(
                thread,
                context,
                config,
                &summary.changes,
                schedule.interval,
                fresh || candidate,
            )
            && context
                .target
                .forge
                .is_some_and(|forge| !self.limits.ready(forge, &context.target.host))
        {
            healthy = false;
        }
        if let Some(context) = context.as_ref()
            && let Some(project) = project.as_ref()
            && runtime.project(&project.id)?.default_branch.as_deref()
                != Some(context.branch.as_str())
            && let Some(forge) = context.target.forge
            && self.should_discover(
                thread,
                context,
                config,
                &summary.changes,
                schedule.interval,
                fresh || candidate,
            )
            && self.limits.ready(forge, &context.target.host)
        {
            let identity = &context.target;
            let discovery_key = context_key(context);
            let (client, native_context) = observations.client(runtime, identity).await.map_err(Failure::forge)?;
            client.ensure_current().await.map_err(Failure::forge)?;
            if !self.context_current(runtime, &summary, context, config, generation).await? { return Ok(()); }
            let batch_key = format!("{generation}:{config}:{discovery_key}:{native_context:?}");
            let discovery_slot = slot(&observations.discoveries, batch_key);
            let mut cached = discovery_slot.lock().await;
            if cached.is_none() {
                let cancel = tokio_util::sync::CancellationToken::new();
                let _cancel_on_drop = cancel.clone().drop_guard();
                let found = discover_changes_with_context(&client, &native_context, identity,
                    &context.head, &context.branch, now, &cancel).await;
                self.limits.record(forge, &identity.host, &found);
                *cached = Some(found);
            }
            let Some(found) = cached.as_ref() else {
                return Ok(());
            };
            match found {
                Ok(found) => {
                    client.ensure_current().await.map_err(Failure::forge)?;
                    if !self.context_current(runtime, &summary, context, config, generation).await? { return Ok(()); }
                    let Some(head) = publication_head(runtime, &summary, Some(project))? else {
                        self.request_fresh(thread);
                        return Ok(());
                    };
                    let observed_head = head;
                    let mut events = links
                        .iter()
                        .filter(|link| {
                            link.link == ChangeLinkSource::Branch
                                && !link.dismissed
                                && (Some(link.forge) != identity.forge
                                    || !link.host.eq_ignore_ascii_case(&identity.host)
                                    || !link.repository.eq_ignore_ascii_case(&identity.path)
                                    || summary.changes.iter().any(|change| {
                                        link_matches(link, &ChangeKey::of(change))
                                            && !change.head_branch.is_empty()
                                            && change.head_branch != context.branch
                                    }))
                        })
                        .map(|link| DecidedEvent::ChangeBranchRetired {
                            forge: link.forge,
                            host: link.host.clone(),
                            repository: link.repository.clone(),
                            number: link.number,
                        })
                        .collect::<Vec<_>>();
                    events.extend(
                        found
                            .iter()
                            .filter(|change| {
                                let key = ChangeKey::of(change);
                                !links.iter().any(|l| link_matches(l, &key))
                            })
                            .map(|change| DecidedEvent::ChangeLinked {
                                forge: change.forge,
                                host: change.host.clone(),
                                repository: change.repository.clone(),
                                number: change.number,
                                link: ChangeLinkSource::Branch,
                                url: Some(change.url.clone()),
                            })
                            .collect::<Vec<_>>(),
                    );
                    if !events.is_empty() {
                        core.apply_at_head(
                            Some(&id),
                            &CommandId::generate(),
                            events,
                            Vec::new(),
                            Some(observed_head),
                        )?;
                    }
                    let ci_owner = ui::ForgeReadOwner::Thread { thread_id: thread.to_owned() };
                    for change in found {
                        let key = ChangeKey::of(change);
                        if links.iter().any(|l| l.dismissed && link_matches(l, &key)) {
                            continue;
                        }
                        if !self.context_current(runtime, &summary, context, config, generation).await? { return Ok(()); }
                        let mut change = change.clone();
                        change.checks = match runtime.native_change_checks_in_sweep(&ci_owner, &change, &observations.ci).await {
                            Ok(checks) => checks,
                            Err(error) => {
                                healthy = false;
                                tracing::debug!(thread_id = %thread, %error, "native CI observation unavailable");
                                Some(ui::ChecksState::Pending)
                            },
                        };
                        client.ensure_current().await.map_err(Failure::forge)?;
                        if !self.context_current(runtime, &summary, context, config, generation).await? { return Ok(()); }
                        core.record_change_snapshot(&id, &change)?;
                        if summary.changes.iter().find(|old| ChangeKey::of(old) == key)
                            .is_none_or(|old| old.state != change.state)
                        { self.observed_change(runtime, &change)?; }
                        let slot = slot(&observations.changes, (generation, format!("{native_context:?}"), key));
                        let mut cached = slot.lock().await;
                        if cached.is_none() {
                            *cached = Some(Ok(change.clone()));
                        }
                    }
                    self.discovered.lock().insert(
                        thread.to_owned(),
                        Discovery {
                            at: Instant::now(),
                            context: discovery_key,
                            config,
                            generation,
                        },
                    );
                }
                Err(e) => {
                    healthy = false;
                    tracing::debug!(thread_id = %thread, error = %e, "change discovery failed")
                }
            }
            if !healthy {
                *cached = None;
            }
        }
        // Re-read linked changes that are due (and not just discovered).
        let current = runtime.summary(thread)?;
        if !healthy {
            self.discovered.lock().remove(thread);
        }
        // Terminal schedules are deliberately quiet. Before an otherwise eligible
        // settlement, prove every durable terminal link fresh instead of letting
        // an old manual merged link block settlement indefinitely.
        let settlement_candidate =
            healthy && settlement_candidate(runtime, &current, &settings, now)?;
        let freshness = i64::from(settings.refresh_interval_secs.max(1))
            .saturating_mul(2_000)
            .max(60_000);
        for change in &current.changes {
            let stale = change.synced_ms <= 0
                || change.synced_ms > now
                || now.saturating_sub(change.synced_ms) > freshness;
            if change.synced_ms == now
                || (!schedule.due(change, now, fresh) && !(settlement_candidate && stale))
            {
                continue;
            }
            if !self.limits.ready(change.forge, &change.host) {
                healthy = false;
                continue;
            }
            match observations
                .read_change(self, runtime, thread, change, generation, now)
                .await
            {
                Ok(mut fresh) => {
                    if let Some(context) = context.as_ref()
                        && !self.context_current(runtime, &summary, context, config, generation).await?
                    { return Ok(()); }
                    let key = ChangeKey::of(change);
                    let identity = runtime.native_change_identity(thread, &key).await?;
                    let (client, native_context) = observations.client(runtime, &identity).await.map_err(Failure::forge)?;
                    let ci_owner = ui::ForgeReadOwner::Repository { repository: native_context.repository, account: native_context.account };
                    fresh.checks = match runtime.native_change_checks_in_sweep(&ci_owner, &fresh, &observations.ci).await {
                        Ok(checks) => checks,
                        Err(error) => {
                            healthy = false;
                            tracing::debug!(thread_id = %thread, %error, "native CI observation unavailable");
                            Some(ui::ChecksState::Pending)
                        },
                    };
                    client.ensure_current().await.map_err(Failure::forge)?;
                    if let Some(context) = context.as_ref()
                        && !self.context_current(runtime, &summary, context, config, generation).await?
                    { return Ok(()); }
                    if runtime.native_change_identity(thread, &key).await? != identity {
                        self.request_fresh(thread);
                        return Ok(());
                    }
                    if self.generation.load(Ordering::Acquire) != generation {
                        self.request_fresh(thread);
                        return Ok(());
                    }
                    core.record_change_snapshot(&id, &fresh)?;
                    if change.state != fresh.state { self.observed_change(runtime, &fresh)?; }
                }
                Err(error) => {
                    healthy = false;
                    tracing::debug!(thread_id = %thread, %error, "change refresh failed");
                }
            }
        }
        if self.generation.load(Ordering::Acquire) != generation {
            self.discovered.lock().remove(thread);
            self.request_fresh(thread);
            return Ok(());
        }
        if let Some(context) = context.as_ref()
            && !self.context_current(runtime, &summary, context, config, generation).await?
        { return Ok(()); }

        // Settling.
        if !healthy {
            self.discovered.lock().remove(thread);
            self.refreshed.lock().remove(thread);
            return Ok(());
        }
        self.refreshed
            .lock()
            .insert(thread.to_owned(), Instant::now());
        let current = runtime.summary(thread)?;
        if current.state == ui::ThreadState::Draft
            || current.snoozed_until_ms.is_some_and(|until| until > now)
        {
            return Ok(());
        }
        let input = SettleInput {
            now_ms: now,
            latest_activity_ms: core.latest_user_activity_ms(&id)?,
            activity: current.activity,
            archived: current.state == ui::ThreadState::Archived,
            settlement: &current.settlement,
            changes: &current.changes,
            policy: SettlePolicy {
                on_merge: settings.auto_settle_on_merge,
                on_close: settings.auto_settle_on_close,
                after_days: settings.auto_settle_after_days,
            },
        };
        if let Some(reason) = settle_decision(&input)
            && runtime.settle_automatically(thread, reason,
                Some((generation, context.map(|context| (&summary, context, config))))).await?
        {
            tracing::info!(thread_id = %thread, ?reason, "thread settled automatically");
        }
        Ok(())
    }

    /// Empty/open branches use the configured interval; terminal branches use
    /// the existing 15-minute recovery cadence. Candidates bypass that quiet
    /// cadence to prove no new open review exists before settlement.
    #[allow(clippy::too_many_arguments)]
    fn should_discover(
        &self,
        thread: &str,
        context: &noli_forge::ReviewContext,
        config: u64,
        changes: &[ui::ChangeRequest],
        interval: Duration,
        force: bool,
    ) -> bool {
        let cadence = if !changes.is_empty()
            && changes
                .iter()
                .all(|change| change.state != ui::ChangeRequestState::Open)
        {
            Schedule::CLOSED
        } else {
            interval
        };
        force
            || self
                .discovered
                .lock()
                .get(thread)
                .is_none_or(|observation| {
                    observation.context != context_key(context)
                        || observation.config != config
                        || observation.generation != self.generation.load(Ordering::Acquire)
                        || observation.at.elapsed() + Duration::from_secs(2) >= cadence
                })
    }

    /// Reads one change for a manual link, so a typo fails before linking.
    pub async fn read_change(
        &self,
        runtime: &Runtime,
        thread: &str,
        key: &ChangeKey,
        web_url: Option<&str>,
    ) -> std::result::Result<ui::ChangeRequest, ForgeError> {
        let generation = self.generation.load(Ordering::Acquire);
        let read = runtime.native_fetch_change(thread, key, ChangeLinkSource::Manual, now_ms(), web_url)
            .await.map_err(crate::native_cutover::forge_error);
        if self.generation.load(Ordering::Acquire) != generation {
            return Err(ForgeError::Failed("Provider credentials or configuration changed during review read. Refresh again.".into()));
        }
        self.limits.record(key.forge, &key.host, &read);
        read
    }
}

fn link_matches(link: &ChangeLinkRecord, key: &ChangeKey) -> bool {
    link.forge == key.forge
        && link.number == key.number
        && link.host.eq_ignore_ascii_case(&key.host)
        && link.repository.eq_ignore_ascii_case(&key.repository)
}

/// Refreshes every inbox thread, at most [`PARALLEL`] at once.
pub async fn refresh_all(runtime: &Arc<Runtime>) {
    let Ok(_refresh) = runtime.reactor.refreshing.try_lock() else {
        return;
    };
    if let Ok(projects) = runtime.core().list_projects() {
        for project in projects {
            if let Err(error) = runtime.reconcile_project(&project.id, false).await {
                tracing::debug!(project_id = %project.id, %error, "project refresh failed");
            }
        }
    }
    // Connect projects before their threads read reviews through the selected account.
    if let Err(error) = runtime.forge_project_connections(false).await {
        tracing::debug!(%error, "automatic forge connection failed");
    }
    let threads = match runtime.core().list_threads() {
        Ok(threads) => threads,
        Err(e) => {
            tracing::error!(error = %e, "threads could not be read for refresh");
            return;
        }
    };
    refresh_threads(
        runtime,
        threads.into_iter().map(|thread| (thread.id, false)).collect(),
    )
    .await;
}

async fn refresh_threads(runtime: &Arc<Runtime>, threads: Vec<(String, bool)>) {
    let observations = Observations::default();
    let observations = &observations;
    let jobs = threads.iter().map(|(thread, fresh)| async move {
        if let Err(error) = runtime
            .reactor
            .refresh_observed(runtime, thread, false, *fresh, observations)
            .await
        {
            runtime.reactor.discovered.lock().remove(thread);
            runtime.reactor.refreshed.lock().remove(thread);
            if warn_refresh(&mut runtime.reactor.refresh_warnings.lock(), thread, &error.to_string(), Instant::now()) {
                tracing::warn!(thread_id = %thread, %error, "remote refresh failed");
            }
        } else {
            runtime.reactor.refresh_warnings.lock().remove(thread);
        }
    });
    futures::future::join_all(jobs).await;
}

fn warn_refresh(warnings: &mut HashMap<String, (String, Instant)>, thread: &str, error: &str, now: Instant) -> bool {
    if warnings.get(thread).is_some_and(|(previous, at)| previous == error && now.duration_since(*at) < Duration::from_secs(3600)) {
        return false;
    }
    warnings.insert(thread.into(), (error.into(), now));
    true
}

#[cfg(test)]
#[test]
fn repeated_refresh_warnings_are_hourly_per_thread_and_error() {
    let mut warnings = HashMap::new();
    let now = Instant::now();
    assert!(warn_refresh(&mut warnings, "a", "auth", now));
    assert!(!warn_refresh(&mut warnings, "a", "auth", now + Duration::from_secs(60)));
    assert!(warn_refresh(&mut warnings, "b", "auth", now + Duration::from_secs(60)));
    assert!(warn_refresh(&mut warnings, "a", "auth", now + Duration::from_secs(3600)));
    assert!(warn_refresh(&mut warnings, "a", "network", now + Duration::from_secs(3601)));
    warnings.remove("a");
    assert!(warn_refresh(&mut warnings, "a", "network", now + Duration::from_secs(3602)));
}

fn quiet(summary: &ui::ThreadSummary, now: i64) -> bool {
    summary.settlement.settled || summary.snoozed_until_ms.is_some_and(|until| until > now)
}

fn publication_head(
    runtime: &Runtime,
    observed: &ui::ThreadSummary,
    project: Option<&ui::Project>,
) -> Result<Option<ui::Cursor>> {
    let project_id = project.map(|project| ProjectId::new(&project.id));
    runtime
        .core()
        .observation_head(
            &ThreadId::new(&observed.id),
            observed.revision,
            project
                .zip(project_id.as_ref())
                .map(|(project, id)| (id, project.revision)),
        )
        .map_err(Into::into)
}

fn settlement_candidate(
    runtime: &Runtime,
    summary: &ui::ThreadSummary,
    settings: &noli_core::ServerSettings,
    now: i64,
) -> Result<bool> {
    Ok(summary.state == ui::ThreadState::Active
        && !quiet(summary, now)
        && settle_decision(&SettleInput {
            now_ms: now,
            latest_activity_ms: runtime
                .core()
                .latest_user_activity_ms(&ThreadId::new(&summary.id))?,
            activity: summary.activity,
            archived: false,
            settlement: &summary.settlement,
            changes: &summary.changes,
            policy: SettlePolicy {
                on_merge: settings.auto_settle_on_merge,
                on_close: settings.auto_settle_on_close,
                after_days: settings.auto_settle_after_days,
            },
        })
        .is_some())
}

pub(crate) async fn config_fingerprint(runner: &dyn Runner, path: &str) -> ForgeResult<u64> {
    Ok(config_observation(runner, path).await?.0)
}

/// The effective config digest, and the config files Git read for it (from
/// the same command, so stamping them costs no extra subprocess).
async fn config_observation(runner: &dyn Runner, path: &str) -> ForgeResult<(u64, Vec<std::path::PathBuf>)> {
    use std::hash::{Hash, Hasher};
    let failed = || ForgeError::Failed("Git configuration could not be observed.".into());
    let out = runner
        .run(noli_forge::Cmd::git(["config", "--null", "--show-origin", "--list"]).cwd(path))
        .await
        .map_err(|_| failed())?;
    if !out.success() || out.truncated {
        return Err(failed());
    }
    // `origin NUL key LF value NUL` per entry. The digest covers the entries
    // alone, exactly as `--null --list` prints them.
    let mut entries = Vec::with_capacity(out.stdout.len());
    let mut files = Vec::new();
    let mut fields = out.stdout.split(|byte| *byte == 0);
    while let (Some(origin), Some(entry)) = (fields.next(), fields.next()) {
        entries.extend_from_slice(entry);
        entries.push(0);
        if let Some(file) = origin.strip_prefix(b"file:") {
            let file = std::path::Path::new(std::str::from_utf8(file).map_err(|_| failed())?);
            let file = if file.is_absolute() { file.to_owned() } else { std::path::Path::new(path).join(file) };
            // Git's own parse of include values, kept even when the target
            // is missing (it would be read once created).
            if let Some((key, value)) = std::str::from_utf8(entry).ok().and_then(|entry| entry.split_once('\n'))
                && (key == "include.path" || key.starts_with("includeif.") && key.ends_with(".path"))
            {
                let target = std::path::Path::new(value);
                let target = if target.is_absolute() || value.starts_with('~') { target.to_owned() }
                    else { file.parent().unwrap_or(std::path::Path::new("/")).join(target) };
                if !files.contains(&target) { files.push(target); }
            }
            if !files.contains(&file) { files.push(file); }
        }
    }
    // Effective config includes global/includes, URL rewriting and worktree
    // overrides. Keep only its digest; never log configuration or credentials.
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    entries.hash(&mut hash);
    noli_forge::origins::ssh_context_fingerprint(runner, path).await?.hash(&mut hash);
    Ok((hash.finish(), files))
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

// Unix only: the reactor fixtures block on FIFOs.
#[cfg(all(test, unix))]
#[path = "reactor_tests.rs"]
mod tests;
