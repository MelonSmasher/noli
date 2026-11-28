//! Live, local Git discovery and explicit guarded mutations. No shell, implicit commit or force.
use std::sync::Arc;
use std::time::Duration;
use std::collections::HashMap;
use sha2::{Digest, Sha256};

const CONTEXT_FRESHNESS: Duration = Duration::from_secs(60);
/// Hard bound on reusing a context key from file stamps alone. Stamps cannot
/// see Git `include`/`includeIf` targets, an install-prefix system config, SSH
/// `Include` files or changes that preserve mtime, size, ctime and inode, so the
/// key is re-read with real subprocesses at least this often. In practice the
/// discovery refresh at `CONTEXT_FRESHNESS` re-reads it sooner.
const STAMP_REFRESH: Duration = Duration::from_secs(600);
/// A directory walk larger than this falls back to a full key read.
const STAMP_ENTRIES: usize = 512;
/// Reads of a repository context are made at most this many times when the
/// context changes while reading (an agent's or the reactor's `git fetch`, a
/// reactor invalidation) before `workspace_observation_changed` is reported.
pub(crate) const OBSERVATION_ATTEMPTS: u32 = 3;
/// Delay before the second read; doubled before each further one.
const OBSERVATION_BACKOFF: Duration = Duration::from_millis(50);
const OBSERVATION_CHANGED: &str = "workspace_observation_changed";

/// A read whose repository context changed underneath it. Transient: the
/// next read normally observes a context that holds still.
pub(crate) fn is_observation_changed(error: &Failure) -> bool {
    matches!(error, Failure::Other { code: OBSERVATION_CHANGED, .. })
}

/// The backoff before read `attempt + 1`, or `None` to return `result`. Only
/// a context change is retried; every retry re-reads everything, so no
/// returned result spans a change.
fn retry_after<T>(attempt: u32, result: &Result<T>) -> Option<Duration> {
    (attempt < OBSERVATION_ATTEMPTS && result.as_ref().is_err_and(is_observation_changed))
        .then(|| OBSERVATION_BACKOFF * 2u32.pow(attempt - 1))
}

/// (mtime s, mtime ns, ctime s, ctime ns, size, inode); `None` means absent.
type FileStamp = Option<(i64, i64, i64, i64, u64, u64)>;
/// Every file whose change can change a `ContextKey`, except the include
/// targets bounded by `STAMP_REFRESH`. The index is deliberately absent: the
/// key never reads it, and `git status` itself refreshes it.
type Stamp = Vec<(std::path::PathBuf, FileStamp)>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ContextKey {
    branch: Option<String>,
    paths: Vec<u8>,
    config: [u8; 32],
    refs: [u8; 32],
    project: Option<String>,
    origins: u64,
    generation: u64,
    ssh: [u8; 32],
}

#[derive(Debug, Clone)]
struct ContextObservation {
    key: ContextKey,
    at: tokio::time::Instant,
    /// Stamp captured before the last full key read, and when that read began.
    stamp: Option<Stamp>,
    keyed_at: tokio::time::Instant,
    default_branch: Option<String>,
    remotes: Vec<ui::GitRemote>,
    target: Option<ui::RepositoryIdentity>,
    error: Option<String>,
}

/// The reusable discovery for one checkout. `revision` fences publication.
#[derive(Debug, Default)]
struct ObservationSlot {
    revision: u64,
    observation: Option<ContextObservation>,
}

/// Per-checkout discovery cache. Status/contents are never cached. The slot is
/// a short synchronous section; Git runs outside it, and a read publishes only
/// if no other read for the same checkout published first.
#[derive(Debug, Default)]
pub(crate) struct GitObservations {
    slots: parking_lot::Mutex<HashMap<String, Arc<parking_lot::Mutex<ObservationSlot>>>>,
    /// Full key reads (Git config/refs and `ssh -G` subprocesses).
    #[cfg(test)]
    full_reads: std::sync::atomic::AtomicU64,
    /// Every `observe_workspace` call for a path: (path, start, end).
    #[cfg(test)]
    pub(crate) reads: parking_lot::Mutex<Vec<(String, tokio::time::Instant, tokio::time::Instant)>>,
    /// Reads that ended in `workspace_observation_changed`.
    #[cfg(test)]
    pub(crate) conflicts: std::sync::atomic::AtomicU64,
}

impl GitObservations {
    fn slot(&self, path: &str) -> Arc<parking_lot::Mutex<ObservationSlot>> {
        self.slots.lock().entry(path.to_owned()).or_default().clone()
    }
    fn snapshot(&self, path: &str) -> (Arc<parking_lot::Mutex<ObservationSlot>>, u64, Option<ContextObservation>) {
        let slot = self.slot(path);
        let (revision, observation) = { let current = slot.lock(); (current.revision, current.observation.clone()) };
        (slot, revision, observation)
    }
}

fn publish(slot: &parking_lot::Mutex<ObservationSlot>, started: u64, observation: Option<ContextObservation>) {
    let mut current = slot.lock();
    if current.revision == started {
        current.revision += 1;
        current.observation = observation;
    }
}

fn reusable(observation: &ContextObservation, key: &ContextKey, force: bool) -> bool {
    !force && observation.key == *key && observation.at.elapsed() < CONTEXT_FRESHNESS
}

/// The previous key's subprocess-derived fields still hold: every stamped file
/// is unchanged and the last full read is younger than `STAMP_REFRESH`.
fn stamp_reusable(previous: &ContextObservation, stamp: Option<&Stamp>, force: bool) -> bool {
    !force && stamp.is_some() && previous.stamp.as_ref() == stamp && previous.keyed_at.elapsed() < STAMP_REFRESH
}

/// `identity_only` stamps a directory whose mtime churns with unrelated work
/// (the checkout and its `.git` directory, rewritten by every index refresh) by
/// inode only. A linked worktree's `.git` gitfile is stamped in full.
fn file_stamp(path: &std::path::Path, identity_only: bool) -> Option<FileStamp> {
    let stamp = |m: &std::fs::Metadata| noli_platform::fs::Stamp::with_metadata(path, m, true).ok();
    match std::fs::metadata(path) {
        Ok(m) if identity_only && m.is_dir() => stamp(&m).map(|s| Some((0, 0, 0, 0, 0, s.id.inode))),
        Ok(m) => stamp(&m).map(|s| Some((s.modified.0, s.modified.1, s.changed.0, s.changed.1, s.size, s.id.inode))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

/// Blocking: reads only file metadata. `paths` is the previous key's
/// `rev-parse --git-dir --git-common-dir --show-toplevel` output. `None`
/// forces a full read.
fn read_stamp(workspace: &str, paths: &[u8], env: &[(String, String)]) -> Option<Stamp> {
    use std::path::{Path, PathBuf};
    let text = std::str::from_utf8(paths).ok()?;
    let mut lines = text.lines();
    let (git_dir, common, toplevel) = (PathBuf::from(lines.next()?), PathBuf::from(lines.next()?), PathBuf::from(lines.next()?));
    let var = |name: &str| env.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone()).or_else(|| std::env::var(name).ok());
    let home = var("HOME").map(PathBuf::from);
    let identities = [PathBuf::from(workspace), toplevel.join(".git")];
    let mut files: Vec<PathBuf> = vec![git_dir.join("HEAD"), git_dir.join("config.worktree"),
        common.join("config"), common.join("packed-refs"), common.join("refs")];
    match var("GIT_CONFIG_GLOBAL") {
        Some(global) => files.push(global.into()),
        None => {
            if let Some(home) = &home { files.push(home.join(".gitconfig")); }
            match var("XDG_CONFIG_HOME") {
                Some(xdg) => files.push(Path::new(&xdg).join("git/config")),
                None => if let Some(home) = &home { files.push(home.join(".config/git/config")); },
            }
        },
    }
    files.push(var("GIT_CONFIG_SYSTEM").map_or_else(|| PathBuf::from("/etc/gitconfig"), PathBuf::from));
    if let Some(home) = &home { files.push(home.join(".ssh/config")); }
    files.push("/etc/ssh/ssh_config".into());
    // Ref updates replace files inside these directories, changing their mtimes.
    let mut directories = vec![common.join("refs/remotes")];
    let mut visited = 0usize;
    while let Some(directory) = directories.pop() {
        files.push(directory.clone());
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        for entry in entries {
            // Every visited entry counts, so one huge ref directory is bounded too.
            visited += 1;
            if visited > STAMP_ENTRIES { return None; }
            let entry = entry.ok()?;
            if entry.file_type().ok()?.is_dir() { directories.push(entry.path()); }
        }
    }
    identities.into_iter().map(|path| (path, true)).chain(files.into_iter().map(|path| (path, false)))
        .map(|(path, identity_only)| file_stamp(&path, identity_only).map(|stamp| (path, stamp))).collect()
}
use noli_core::{CommandId, DecidedEvent, ThreadId};
use noli_forge::{Cmd, CmdOutput, Runner};
use noli_ui_api as ui;
use crate::runtime::{Failure, Result, Runtime};

async fn git(runner: &dyn Runner, dir: &str, args: &[&str]) -> Result<CmdOutput> {
    runner.run(Cmd::git(args.iter().copied()).cwd(dir).env("GIT_OPTIONAL_LOCKS", "0").timeout(Duration::from_secs(120))).await.map_err(|_| Failure::other(ui::ErrorClass::Workspace, "git_failed", "Git could not run. Check the workspace and Git installation."))
}
fn text(out: &CmdOutput) -> Option<String> {
    out.success().then(|| out.stdout_text().trim().to_owned()).filter(|s| !s.is_empty())
}
fn failed(action: &str) -> Failure {
    Failure::other(ui::ErrorClass::Workspace, "git_failed", format!("Git could not {action}. Check authentication, permissions and the repository. No force, reset or automatic rebase was attempted."))
}
fn sanitize_locator(raw: &str) -> String {
    // All URL userinfo and query/fragment content is omitted, including usernames.
    if let Some((scheme, rest)) = raw.split_once("://") {
        let rest = rest.split(['?', '#']).next().unwrap_or(rest);
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host = authority.rsplit('@').next().unwrap_or(authority);
        return format!("{scheme}://{host}/{path}");
    }
    raw.to_owned()
}

impl Runtime {
    pub(crate) async fn workspace_git_state(&self, thread: &str) -> Result<ui::WorkspaceGitState> {
        self.read_workspace_git(thread, false).await
    }

    async fn read_workspace_git(&self, thread: &str, force: bool) -> Result<ui::WorkspaceGitState> {
        let summary = self.summary(thread)?;
        let path = &summary.workspace.path;
        let (slot, started, mut observation) = self.git_observations.snapshot(path);
        let (mut attempt, mut restarted) = (1, false);
        let result = loop {
            let result = async {
                let mut status = crate::workspace::local_status(&self.host, path).await?;
                let registered = self.complete_git_context(summary.project_id.as_deref(), path, &mut status.git, &mut observation, force).await?;
                Ok((registered, status.git))
            }.await;
            let Some(result) = self.registered(result, &mut restarted) else { continue };
            let Some(delay) = retry_after(attempt, &result) else { break result };
            tokio::time::sleep(delay).await;
            attempt += 1;
        };
        publish(&slot, started, if result.is_ok() { observation } else { None });
        result
    }

    pub(crate) async fn observe_workspace(&self, path: &str) -> Result<(Vec<ui::FileChange>, String, ui::WorkspaceGitState)> {
        #[cfg(test)]
        let begun = tokio::time::Instant::now();
        let (slot, started, mut observation) = self.git_observations.snapshot(path);
        let (mut attempt, mut restarted) = (1, false);
        let result = loop {
            let result = async {
                let mut status = crate::workspace::local_status(&self.host, path).await?;
                let (changes, content_id) = crate::workspace::change_contents(&self.host, path, &mut status).await?;
                let project = self.core().project_by_path(path)?;
                let registered = self.complete_git_context(project.as_ref().map(|project| project.id.as_str()), path, &mut status.git, &mut observation, false).await?;
                Ok((registered, (changes, content_id, status.git)))
            }.await;
            let Some(result) = self.registered(result, &mut restarted) else { continue };
            let Some(delay) = retry_after(attempt, &result) else { break result };
            tokio::time::sleep(delay).await;
            attempt += 1;
        };
        publish(&slot, started, if result.is_ok() { observation } else { None });
        #[cfg(test)]
        self.git_observations.reads.lock().push((path.to_owned(), begun, tokio::time::Instant::now()));
        result
    }

    /// A read whose own association write registered a forge origin read the
    /// rest of the repository against the previous origin configuration, and
    /// its status may predate the key it would be checked against. It is
    /// restarted from status (`None`) once; a second registration counts as a
    /// context change.
    fn registered<T>(&self, result: Result<(bool, T)>, restarted: &mut bool) -> Option<Result<T>> {
        match result {
            Ok((true, _)) if !*restarted => { *restarted = true; None }
            Ok((true, _)) => Some(Err(self.observation_changed())),
            result => Some(result.map(|(_, value)| value)),
        }
    }

    fn observation_changed(&self) -> Failure {
        #[cfg(test)]
        self.git_observations.conflicts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Failure::conflict(OBSERVATION_CHANGED, "Repository context changed while reading; refresh again.")
    }

    async fn context_key(&self, path: &str, branch: Option<String>, project: Option<&str>) -> Result<ContextKey> {
        #[cfg(test)]
        self.git_observations.full_reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // Hash effective config in memory; never persist or log credential-bearing values.
        // These independent observations form one key, fenced by the second key
        // after discovery. Serial process startup alone exceeded the status budget
        // on macOS; overlap the bounded probes without reusing stale authority.
        let runner = self.runner();
        let (paths, config, refs, ssh, origins) = tokio::try_join!(
            crate::workspace::git_checked(&self.host, path, &["rev-parse", "--path-format=absolute", "--git-dir", "--git-common-dir", "--show-toplevel"]),
            crate::workspace::git_checked(&self.host, path, &["config", "--null", "--list"]),
            crate::workspace::git_checked(&self.host, path, &["for-each-ref", "--format=%(refname)%00%(objectname)%00%(symref)", "refs/remotes"]),
            async { noli_forge::origins::ssh_context_fingerprint(&runner, path).await.map_err(Failure::forge) },
            self.forge_origins_snapshot(),
        )?;
        Ok(ContextKey { branch, paths: paths.stdout, config: Sha256::digest(&config.stdout).into(), refs: Sha256::digest(&refs.stdout).into(),
            project: project.map(str::to_owned), origins: origins.1, generation: self.reactor.observation_generation(), ssh })
    }

    /// File-metadata stamp for a key read starting now; off the async worker.
    async fn context_stamp(&self, path: &str, paths: &[u8]) -> Option<Stamp> {
        let env = self.host.login_env().await.ok()?;
        let (path, paths) = (path.to_owned(), paths.to_vec());
        tokio::task::spawn_blocking(move || read_stamp(&path, &paths, &env)).await.ok().flatten()
    }

    /// Observe native authority without status/FileChanges or a reusable cache entry.
    pub(crate) async fn discover_current_forge_context(
        &self, project: Option<&str>, path: &str, branch: &str,
    ) -> Result<noli_forge::ReviewContext> {
        let mut attempt = 1;
        loop {
            let result = self.read_current_forge_context(project, path, branch).await;
            let Some(delay) = retry_after(attempt, &result) else { return result };
            tokio::time::sleep(delay).await;
            attempt += 1;
        }
    }

    async fn read_current_forge_context(
        &self, project: Option<&str>, path: &str, branch: &str,
    ) -> Result<noli_forge::ReviewContext> {
        let mut before = self.context_key(path, Some(branch.to_owned()), project).await?;
        let (mut context, configured) = self.observe_review_context(project, path, branch, None, None).await?;
        if configured {
            // This read's own association write registered a forge origin. The
            // key and discovery are this read's only inputs, so restarting it
            // means keying again after the write and rediscovering.
            before = self.context_key(path, Some(branch.to_owned()), project).await?;
            context = self.observe_review_context(project, path, branch, None, None).await?.0;
        }
        #[cfg(any(test, feature = "snapshot-profile"))]
        self.profile_wait_forge_authority().await;
        let branch = crate::workspace::current_branch(&self.host, path).await?;
        if self.context_key(path, branch, project).await? != before {
            return Err(self.observation_changed());
        }
        if let Some(project) = project {
            let (project, remote, key) = (noli_core::ProjectId::new(project), context.target.remote.clone(), context.target.key.clone());
            let binding = self.core_blocking(move |core| Ok(core.forge_remote_binding(&project, &remote,
                noli_core::ForgeRemoteDirection::Fetch, &key)?)).await?;
            if binding.as_ref().map(|binding| (&binding.origin, &binding.stable))
                != context.target.origin.as_ref().map(|origin| (origin, &context.target.stable)) {
                return Err(Failure::conflict("forge_context_changed", "The native repository association changed during discovery."));
            }
        }
        Ok(context)
    }
    /// Returns `true`, publishing nothing, when this read's own association
    /// write registered a forge origin; the caller restarts the whole read.
    async fn complete_git_context(&self, project: Option<&str>, path: &str, state: &mut ui::WorkspaceGitState,
        observation: &mut Option<ContextObservation>, force: bool) -> Result<bool> {
        if !state.is_git { *observation = None; return Ok(false); }
        // Unchanged stamps reuse the previous key's subprocess-derived fields
        // (paths, config, refs, ssh) without spawning Git or `ssh -G`. Branch,
        // project, origins and generation are in-memory and always current.
        let stamp = match observation.as_ref() {
            Some(previous) if !force => self.context_stamp(path, &previous.key.paths).await,
            _ => None,
        };
        let key = match observation.as_ref().filter(|previous| stamp_reusable(previous, stamp.as_ref(), force)) {
            Some(previous) => ContextKey { branch: state.branch.clone(), project: project.map(str::to_owned),
                origins: self.forge_origin_revision()?, generation: self.reactor.observation_generation(), ..previous.key.clone() },
            None => {
                let keyed_at = tokio::time::Instant::now();
                let key = self.context_key(path, state.branch.clone(), project).await?;
                if let Some(previous) = observation.as_mut().filter(|previous| previous.key == key) {
                    previous.stamp.clone_from(&stamp);
                    previous.keyed_at = keyed_at;
                }
                key
            },
        };
        if let Some(previous) = observation.as_ref().filter(|previous| reusable(previous, &key, force)) {
            state.default_branch.clone_from(&previous.default_branch);
            state.remotes.clone_from(&previous.remotes);
            state.target.clone_from(&previous.target);
            state.error.clone_from(&previous.error);
            return Ok(false);
        }
        *observation = None;
        if self.discover_git_context(project, path, state).await? {
            // The write moved the key's `origins` and `generation`, and the rest
            // of this read resolved remotes without the stored origin.
            return Ok(true);
        }
        // Don't publish a discovery read spanning an external branch/config/ref replacement.
        let branch = crate::workspace::current_branch(&self.host, path).await?;
        // This stamp precedes the full read below, so it certifies that read.
        let stamp = self.context_stamp(path, &key.paths).await;
        let keyed_at = tokio::time::Instant::now();
        if self.context_key(path, branch, project).await? != key {
            return Err(self.observation_changed());
        }
        *observation = Some(ContextObservation { key, at: tokio::time::Instant::now(), stamp, keyed_at,
            default_branch: state.default_branch.clone(), remotes: state.remotes.clone(),
            target: state.target.clone(), error: state.error.clone() });
        Ok(false)
    }

    /// Remotes, default branch and review target of the checkout. Returns
    /// whether its association writes registered or changed a forge origin.
    async fn discover_git_context(&self, project: Option<&str>, path: &str, state: &mut ui::WorkspaceGitState) -> Result<bool> {
        // Read after the key, so an origin change during discovery moves the final key.
        let origins = self.forge_origins()?;
        let runner = self.runner();
        let mut configured = false;
        state.remotes.clear();
        state.target = None;
        state.error = None;
        let (_, default_branch) = crate::workspace::observe_git(&self.host, path).await?;
        state.default_branch = default_branch;
        let names = crate::workspace::git_checked(&self.host, path, &["remote"]).await?;
        for name in String::from_utf8_lossy(&names.stdout).lines().filter(|s| !s.is_empty()) {
            let fetch = crate::workspace::git_checked(&self.host, path, &["remote", "get-url", "--", name]).await?;
            let push = crate::workspace::git_checked(&self.host, path, &["remote", "get-url", "--push", "--", name]).await?;
            let fetch = String::from_utf8_lossy(&fetch.stdout).trim().to_owned();
            let push = String::from_utf8_lossy(&push.stdout).trim().to_owned();
            let mut identity = noli_forge::mapped_identity(&runner, path, name, &fetch, &origins).await.map_err(Failure::forge)?;
            if let (Some(project), Some(identity)) = (project, identity.as_mut()) {
                configured |= self.observe_forge_identity(project, noli_core::ForgeRemoteDirection::Fetch, identity)?;
            }
            let web_url = identity.as_ref().and_then(|i| i.web_url.clone());
            state.remotes.push(ui::GitRemote { name: name.into(), fetch_url: sanitize_locator(&fetch), push_url: sanitize_locator(&push), identity, web_url });
        }
        if let Some(branch) = state.branch.as_deref() {
            match noli_forge::review_context(&runner, path, branch, &origins).await {
                Ok(mut context) => {
                    if let Some(project) = project { configured |= self.observe_forge_context(project, &mut context)?; }
                    state.default_branch = context.target_branch.or(state.default_branch.take()); state.target = Some(context.target);
                }
                Err(noli_forge::ForgeError::Input(_)) => state.error = Some("Review target is unavailable or ambiguous. Configure a provider or explicitly select a target remote.".into()),
                Err(error) => return Err(Failure::forge(error)),
            }
        }
        Ok(configured)
    }

    pub(crate) async fn refresh_workspace_git(&self, thread: &str) -> Result<ui::WorkspaceGitState> {
        let summary = self.summary(thread)?;
        if let Some(project) = summary.project_id.as_deref() { self.reconcile_project(project, true).await?; }
        self.read_workspace_git(thread, true).await
    }

    pub(crate) async fn git_action(self: &Arc<Self>, thread: &str, request: ui::GitActionRequest,
        caller: Option<(&crate::rpc::Caller, &CommandId)>) -> Result<ui::GitActionResult> {
        if request.action == ui::GitAction::CreateChange && caller.is_none() {
            return Err(Failure::other(ui::ErrorClass::Auth, "forge.authenticated_caller_required", "Creating a review requires an authenticated user session."));
        }
        let guard = self.git_mutation(thread).await?;
        let dir = &guard.summary.workspace.path;
        let state = self.read_workspace_git(thread, true).await?;
        preflight(&state, &request)?;
        let runner = self.runner();
        if matches!(request.action, ui::GitAction::Push | ui::GitAction::Fetch | ui::GitAction::Pull | ui::GitAction::CreateChange) {
            let remote = selected_remote(&state, &request)?;
            let args = if matches!(request.action, ui::GitAction::Push | ui::GitAction::CreateChange) {
                vec!["remote", "get-url", "--push", "--all", "--", remote.name.as_str()]
            } else { vec!["remote", "get-url", "--all", "--", remote.name.as_str()] };
            let urls = git(&runner, dir, &args).await?;
            if !urls.success() || urls.stdout_text().lines().count() != 1 {
                return Err(Failure::input("ambiguous_remote", "This remote has multiple destinations. Configure one exact destination before acting."));
            }
        }
        let mut proposal = None;
        let mut approval = None;
        let mut external_effect = false;
        let mut result: Result<()> = async {
            match request.action {
                ui::GitAction::Init => {
                    let out = git(&runner, dir, &["init", "--quiet"]).await?;
                    if !out.success() { return Err(failed("initialize this folder")); }
                }
                ui::GitAction::Fetch => {
                    let remote = selected_remote(&state, &request)?;
                    let out = git(&runner, dir, &["fetch", "--", &remote.name]).await?;
                    if !out.success() { return Err(failed("fetch this remote")); }
                }
                ui::GitAction::Push => {
                    let remote = selected_remote(&state, &request)?;
                    push(&runner, dir, &remote.name, state.branch.as_deref().unwrap_or_default()).await?;
                    external_effect = true;
                }
                ui::GitAction::Pull => {
                    let remote = selected_remote(&state, &request)?;
                    let branch = state.branch.as_deref().unwrap_or_default();
                    let merge_key = format!("branch.{branch}.merge");
                    let remote_key = format!("branch.{branch}.remote");
                    let tracking_remote = text(&git(&runner, dir, &["config", "--get", &remote_key]).await?);
                    let merge = text(&git(&runner, dir, &["config", "--get", &merge_key]).await?);
                    let source = if tracking_remote.as_deref() == Some(&remote.name) { merge.as_deref().and_then(|s| s.strip_prefix("refs/heads/")).unwrap_or(branch) } else { branch };
                    let out = git(&runner, dir, &["pull", "--ff-only", "--no-rebase", "--", &remote.name, source]).await?;
                    if !out.success() { return Err(failed("fast-forward this branch")); }
                }
                ui::GitAction::CreateChange => {
                    let branch = state.branch.as_deref().unwrap_or_default();
                    let selected_head = selected_remote(&state, &request)?;
                    let context = self.discover_forge_context(guard.summary.project_id.as_deref(), dir, branch,
                        request.target.as_ref().map(|target| target.remote.as_str()), Some(&selected_head.name)).await?;
                    let target = request.target.as_ref().unwrap_or(&context.target);
                    if !context.candidates.iter().chain(std::iter::once(&context.target)).any(|c| c == target) { return Err(Failure::input("invalid_target", "The selected target is no longer a configured repository. Refresh the dialog.")); }
                    let base = request.base.as_deref().or(context.target_branch.as_deref()).ok_or_else(|| Failure::input("missing_base", "Choose a target branch."))?;
                    check_branch(&runner, dir, base).await?;
                    let title = request.title.as_deref().filter(|s| !s.trim().is_empty()).ok_or_else(|| Failure::input("missing_title", "Enter a review title."))?;
                    if title.contains('\0') || request.body.as_deref().is_some_and(|b| b.contains('\0')) {
                        return Err(Failure::input("invalid_review_text", "Review title and body cannot contain NUL characters."));
                    }
                    if target.forge == Some(ui::ForgeKind::Github) && target.web_url.as_deref().is_some_and(|u| u.starts_with("http://")) {
                        return Err(Failure::input("unsupported_endpoint", "GitHub review creation requires HTTPS."));
                    }
                    if !matches!(target.forge, Some(ui::ForgeKind::Github | ui::ForgeKind::Gitlab)) { return Err(Failure::other(ui::ErrorClass::Capability, "review_creation_unsupported", "Review creation is supported for GitHub and GitLab only.")); }
                    if context.head.forge != target.forge || context.head.origin != target.origin || context.head.host != target.host || (context.head.same_repository(target) && branch == base) {
                        return Err(Failure::input("invalid_review_context", "Head and target must be on the same provider instance with distinct branches."));
                    }
                    let base_remote = &target.remote;
                    let base_ref = format!("refs/heads/{base}");
                    if !git(&runner, dir, &["ls-remote", "--exit-code", "--heads", "--", base_remote, &base_ref]).await?.success() {
                        return Err(Failure::input("missing_base", "The target branch does not exist on the selected target repository."));
                    }
                    if request.publish {
                        let remote = selected_remote(&state, &request)?;
                        // review_context resolves fetch/push split locators and mapped aliases.
                        // Re-mapping push alone would incorrectly replace a fork path with fetch path.
                        if context.publish_remote.as_deref() != Some(remote.name.as_str()) || context.head.remote != remote.name {
                            return Err(Failure::input("wrong_push_target", "The selected push destination differs from the resolved review head. Refresh the dialog."));
                        }
                        external_effect = true;
                        push(&runner, dir, &remote.name, branch).await?;
                    } else {
                        let remote = selected_head.name.as_str();
                        let destination = text(&git(&runner, dir, &["remote", "get-url", "--push", "--", remote]).await?).ok_or_else(|| failed("read push destination"))?;
                        let out = git(&runner, dir, &["ls-remote", "--exit-code", "--heads", "--", &destination, &format!("refs/heads/{branch}")]).await?;
                        let published = out.stdout_text().split_whitespace().next().map(str::to_owned);
                        let local = text(&git(&runner, dir, &["rev-parse", "HEAD"]).await?);
                        if !out.success() || published != local { return Err(Failure::input("unpublished_branch", "The review head is not published at this commit. Explicitly enable Publish or push first.")); }
                    }
                    // Prepare intent only after the explicit local Git publication checks.
                    // The native approval service owns final send; preparation is not creation.
                    let base = base.to_owned();
                    proposal = Some((context, title.to_owned(), request.body.clone().unwrap_or_default(), base, request.draft));
                }
            }
            Ok(())
        }.await;
        // Never retain the checkout mutation guard while opening an approval.
        drop(guard);
        if result.is_ok() && let Some((selected, title, body, base, draft)) = proposal {
            if let Some((caller, command)) = caller {
                let cancel = tokio_util::sync::CancellationToken::new();
                let _cancel_on_drop = cancel.clone().drop_guard();
                match self.prepare_human_review(thread, caller, command, &selected, title, body, base, draft, &cancel).await {
                    Ok(pending) => approval = Some(pending),
                    Err(error) => result = Err(error),
                }
            }
        }
        // Discovery runs even after a failed/partially completed operation.
        let refreshed = self.refresh_workspace_git(thread).await;
        match (result, refreshed) {
            (Ok(()), Ok(state)) => Ok(ui::GitActionResult { state, approval, error: None }),
            (Err(error), Ok(state)) if external_effect => Ok(ui::GitActionResult { state, approval, error: Some(format!("The branch may have been published, but review preparation did not finish: {} Inspect the branch before retrying.", error.to_ui("git").message)) }),
            (Err(error), Err(refresh_error)) if external_effect => Ok(ui::GitActionResult { state, approval, error: Some(format!("The branch publication outcome may be partial: {} Metadata refresh also failed: {} Inspect the branch before retrying.", error.to_ui("git").message, refresh_error.to_ui("git").message)) }),
            (Err(error), _) => Err(error),
            (Ok(()), Err(error)) => Ok(ui::GitActionResult { state, approval, error: Some(format!("The Git action completed, but metadata refresh failed: {}", error.to_ui("git").message)) }),
        }
    }

    pub(crate) async fn configure_forge(self: &Arc<Self>, thread: &str, remote: &str, forge: ui::ForgeKind, web_url: &str) -> Result<ui::WorkspaceGitState> {
        let guard = self.git_mutation(thread).await?;
        let runner = self.runner();
        let dir = &guard.summary.workspace.path;
        // Broken prior mappings must not prevent repairing them.
        let remotes = git(&runner, dir, &["remote"]).await?;
        if !remotes.success() || !remotes.stdout_text().lines().any(|name| name == remote) {
            return Err(Failure::input("invalid_remote", "Choose an existing remote."));
        }
        let loc = noli_forge::parse_remote_url(web_url).filter(|l| !l.path.is_empty()).ok_or_else(|| Failure::input("invalid_web_url", "Enter the complete HTTP(S) repository URL."))?;
        if !(web_url.starts_with("https://") || web_url.starts_with("http://")) || sanitize_locator(web_url) != web_url || loc.path.contains("/-/") { return Err(Failure::input("invalid_web_url", "Use a credential-free HTTP(S) repository URL without query or fragment.")); }
        let provider = match forge { ui::ForgeKind::Github => "github", ui::ForgeKind::Gitlab => "gitlab" };
        let origin = noli_forge::origins::origin_for_url(web_url, Some(forge), &self.forge_origins()?).map_err(Failure::forge)?
            .ok_or_else(|| Failure::input("unsupported_forge", "Choose an explicit supported forge origin."))?;
        let repository_path = noli_forge::origins::repository_path(&origin, web_url).map_err(Failure::forge)?;
        let identity = noli_forge::identity_from_url(remote, web_url, std::slice::from_ref(&origin))
            .ok_or_else(|| Failure::input("invalid_web_url", "Enter a valid repository endpoint."))?;
        noli_forge::parse_change_reference("1", Some(&identity)).map_err(Failure::forge)?;
        let segments = repository_path.split('/').collect::<Vec<_>>();
        if segments.len() < 2 || segments.iter().any(|s| s.is_empty() || *s == "." || *s == ".." || s.chars().any(char::is_whitespace)) || (forge == ui::ForgeKind::Github && segments.len() != 2) {
            return Err(Failure::input("invalid_web_url", "Enter the provider's complete owner/repository path."));
        }
        self.configure_forge_origin(&origin)?;
        // Write the endpoint before provider: interrupted mapping cannot enable a wrong host.
        for (key, value) in [(format!("noli.remote.{remote}.webUrl"), web_url), (format!("noli.remote.{remote}.provider"), provider)] {
            let out = git(&runner, dir, &["config", "--local", &key, value]).await?;
            if !out.success() { let _ = self.refresh_workspace_git(thread).await; return Err(failed("save the local provider mapping")); }
        }
        self.refresh_workspace_git(thread).await
    }
}

fn selected_remote<'a>(state: &'a ui::WorkspaceGitState, request: &ui::GitActionRequest) -> Result<&'a ui::GitRemote> {
    let remote = request.remote.as_deref().and_then(|name| state.remotes.iter().find(|r| r.name == name)).ok_or_else(|| Failure::input("missing_remote", "Select an existing destination remote explicitly."))?;
    let endpoint = if matches!(request.action, ui::GitAction::Push | ui::GitAction::CreateChange) { &remote.push_url } else { &remote.fetch_url };
    if request.expected_remote_url.as_deref() != Some(endpoint.as_str()) {
        return Err(Failure::conflict("remote_changed", "The displayed remote destination changed. Refresh before retrying."));
    }
    Ok(remote)
}
fn preflight(state: &ui::WorkspaceGitState, request: &ui::GitActionRequest) -> Result<()> {
    if request.action == ui::GitAction::Init {
        if state.is_git { return Err(Failure::conflict("already_git", "This folder is already a Git repository.")); }
        return Ok(());
    }
    if !state.is_git { return Err(Failure::input("not_git", "Initialize this folder as a Git repository first.")); }
    if request.expected_branch != state.branch { return Err(Failure::conflict("branch_changed", "The checked-out branch changed. Refresh before retrying.")); }
    if matches!(request.action, ui::GitAction::Push | ui::GitAction::Pull | ui::GitAction::CreateChange) && (!state.has_commits || state.branch.is_none()) { return Err(Failure::input("missing_branch", "This action requires a committed, checked-out branch.")); }
    if request.action == ui::GitAction::Pull && state.dirty { return Err(Failure::conflict("dirty_workspace", "Commit or stash local changes before pulling.")); }
    if request.action == ui::GitAction::Pull && request.expected_upstream != state.upstream {
        return Err(Failure::conflict("upstream_changed", "The branch upstream changed. Refresh and confirm the pull destination again."));
    }
    Ok(())
}
async fn check_branch(runner: &dyn Runner, dir: &str, branch: &str) -> Result<()> {
    if !git(runner, dir, &["check-ref-format", "--branch", branch]).await?.success() { return Err(Failure::input("invalid_branch", "Choose a valid branch name.")); }
    Ok(())
}
async fn push(runner: &dyn Runner, dir: &str, remote: &str, branch: &str) -> Result<()> {
    check_branch(runner, dir, branch).await?;
    let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
    let tracking = text(&git(runner, dir, &["config", "--get", &format!("branch.{branch}.remote")]).await?);
    // Publication consent covers this repository only, regardless of Git config.
    let args = if tracking.is_none() { vec!["push", "--recurse-submodules=no", "--set-upstream", "--", remote, &refspec] } else { vec!["push", "--recurse-submodules=no", "--", remote, &refspec] };
    if !git(runner, dir, &args).await?.success() { return Err(failed("push this branch (ordinary, non-force push)")); }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::runtime::{RuntimeConfig, ServerIdentity};

    fn fixture(dir: &tempfile::TempDir) -> Arc<Runtime> {
        let core = Arc::new(noli_core::Core::open(&dir.path().join("test.db")).expect("core"));
        Runtime::with_factory(core, RuntimeConfig {
            identity: ServerIdentity { server_id: "git-actions-test".into(), server_version: "test".into(), started_ms: 0 },
            data_dir: dir.path().into(), host: noli_host::Host::local(),
            launcher: Arc::new(noli_adapter_omp::LocalLauncher { binary: Some("/nonexistent/git-actions-test".into()), path: None }),
            omp_path: None, secrets: Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json"))), live: Arc::new(|_, _| {}),
        }, Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new()))).expect("runtime")
    }

    async fn ok(runner: &dyn Runner, dir: &str, args: &[&str]) {
        assert!(git(runner, dir, args).await.expect("git execution").success(), "Git setup/action failed: {args:?}");
    }

    fn request(state: &ui::WorkspaceGitState, action: ui::GitAction) -> ui::GitActionRequest {
        let remote = state.remotes.first();
        ui::GitActionRequest { action, remote: remote.map(|r| r.name.clone()), target: None, base: None, title: None, body: None, draft: false, publish: false, expected_branch: state.branch.clone(), expected_upstream: state.upstream.clone(), expected_remote_url: remote.map(|r| if matches!(action, ui::GitAction::Push | ui::GitAction::CreateChange) { r.push_url.clone() } else { r.fetch_url.clone() }) }
    }

    fn settings() -> ui::ThreadSettings {
        ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::AgentDefault, model: None, thinking: None, profile: None }
    }

    #[tokio::test(start_paused = true)]
    async fn context_reuse_expires_at_boundary_and_force_never_reuses() {
        let key = ContextKey { branch: Some("main".into()), paths: b"repo".to_vec(), config: [0;32], refs: [0;32], project: None, origins: 0, generation: 0, ssh: [0;32] };
        let stamp = Some(vec![(std::path::PathBuf::from("repo/.git/config"), Some((1, 0, 1, 0, 1, 1)))]);
        let observation = ContextObservation { key: key.clone(), at: tokio::time::Instant::now(), stamp: stamp.clone(), keyed_at: tokio::time::Instant::now(),
            default_branch: None, remotes: vec![], target: None, error: None };
        assert!(stamp_reusable(&observation, stamp.as_ref(), false));
        assert!(!stamp_reusable(&observation, stamp.as_ref(), true));
        assert!(!stamp_reusable(&observation, None, false), "an unreadable stamp forces a full read");
        let changed = Some(vec![(std::path::PathBuf::from("repo/.git/config"), Some((2, 0, 2, 0, 1, 2)))]);
        assert!(!stamp_reusable(&observation, changed.as_ref(), false));
        tokio::time::advance(CONTEXT_FRESHNESS - Duration::from_nanos(1)).await;
        assert!(reusable(&observation, &key, false));
        assert!(!reusable(&observation, &key, true));
        for field in 0..8 {
            let mut changed = key.clone();
            match field {
                0 => changed.branch = Some("other".into()),
                1 => changed.paths.push(0),
                2 => changed.config[0] = 1,
                3 => changed.refs[0] = 1,
                4 => changed.project = Some("other-project".into()),
                5 => changed.origins += 1,
                6 => changed.generation += 1,
                _ => changed.ssh[0] = 1,
            }
            assert!(!reusable(&observation, &changed, false), "context field {field}");
        }
        tokio::time::advance(Duration::from_nanos(1)).await;
        assert!(!reusable(&observation, &key, false));
        tokio::time::advance(STAMP_REFRESH - CONTEXT_FRESHNESS - Duration::from_nanos(1)).await;
        assert!(stamp_reusable(&observation, stamp.as_ref(), false));
        tokio::time::advance(Duration::from_nanos(1)).await;
        assert!(!stamp_reusable(&observation, stamp.as_ref(), false), "stamps never outlive the hard refresh bound");
    }

    #[tokio::test]
    async fn unchanged_repository_observation_spawns_no_context_subprocess() {
        use std::sync::atomic::Ordering::SeqCst;
        let temp = tempfile::tempdir().unwrap(); let runtime = fixture(&temp);
        let root = temp.path().join("repo"); std::fs::create_dir(&root).unwrap();
        let dir = root.to_str().unwrap(); let runner = runtime.runner();
        ok(&runner, dir, &["init", "--initial-branch=main"]).await;
        ok(&runner, dir, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "--allow-empty", "-m", "base"]).await;
        ok(&runner, dir, &["remote", "add", "origin", "https://github.com/owner/one.git"]).await;
        let reads = || runtime.git_observations.full_reads.load(SeqCst);
        runtime.observe_workspace(dir).await.unwrap();
        let first = reads();
        // Config, refs and `ssh -G` all run only inside a full key read.
        let held = crate::workspace::git_hold::count(&root, &["config", "for-each-ref", "rev-parse"]);
        for _ in 0..3 { runtime.observe_workspace(dir).await.unwrap(); }
        assert_eq!(reads(), first, "unchanged stamps spawn no Git config/ref or ssh subprocess");
        for command in ["config", "for-each-ref", "rev-parse"] { assert_eq!(held.calls(command), 0, "{command}"); }
        ok(&runner, dir, &["config", "--local", "noli.stamp", "changed"]).await;
        runtime.observe_workspace(dir).await.unwrap();
        let changed = reads();
        assert!(changed > first, "a repository config change forces a full read");
        runtime.observe_workspace(dir).await.unwrap();
        assert_eq!(reads(), changed, "the new state is stamped again");
        ok(&runner, dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]).await;
        runtime.observe_workspace(dir).await.unwrap();
        assert!(reads() > changed, "a remote ref change forces a full read");
    }

    #[test]
    fn stamp_walk_is_bounded_by_visited_entries() {
        let temp = tempfile::tempdir().unwrap();
        let (git_dir, top) = (temp.path().join(".git"), temp.path().to_owned());
        let origin = git_dir.join("refs/remotes/origin"); std::fs::create_dir_all(&origin).unwrap();
        let paths = format!("{}\n{}\n{}\n", git_dir.display(), git_dir.display(), top.display());
        for index in 0..10 { std::fs::write(origin.join(format!("b{index}")), "x").unwrap(); }
        assert!(read_stamp(top.to_str().unwrap(), paths.as_bytes(), &[]).is_some());
        for index in 10..(STAMP_ENTRIES + 1) { std::fs::write(origin.join(format!("b{index}")), "x").unwrap(); }
        assert!(read_stamp(top.to_str().unwrap(), paths.as_bytes(), &[]).is_none(), "many refs in one directory fall back to a full read");
    }

    #[tokio::test]
    async fn linked_worktree_gitfile_rewrite_in_place_forces_a_full_read() {
        use std::sync::atomic::Ordering::SeqCst;
        let temp = tempfile::tempdir().unwrap(); let runtime = fixture(&temp);
        let root = temp.path().join("repo"); std::fs::create_dir(&root).unwrap();
        let dir = root.to_str().unwrap(); let runner = runtime.runner();
        ok(&runner, dir, &["init", "--initial-branch=main"]).await;
        ok(&runner, dir, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "--allow-empty", "-m", "base"]).await;
        let linked = temp.path().join("linked"); let linked_dir = linked.to_str().unwrap();
        ok(&runner, dir, &["worktree", "add", "-b", "linked", linked_dir]).await;
        let reads = || runtime.git_observations.full_reads.load(SeqCst);
        runtime.observe_workspace(linked_dir).await.unwrap();
        runtime.observe_workspace(linked_dir).await.unwrap();
        let settled = reads();
        runtime.observe_workspace(linked_dir).await.unwrap();
        assert_eq!(reads(), settled, "an unchanged linked worktree is stamped");
        // Rewrite the gitfile in place: same inode and size, new mtime/ctime.
        let gitfile = linked.join(".git"); let content = std::fs::read(&gitfile).unwrap();
        let inode = noli_platform::fs::FileId::of_path(&gitfile).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        { use std::io::Write; let mut file = std::fs::OpenOptions::new().write(true).open(&gitfile).unwrap(); file.write_all(&content).unwrap(); }
        assert_eq!(noli_platform::fs::FileId::of_path(&gitfile).unwrap(), inode);
        runtime.observe_workspace(linked_dir).await.unwrap();
        assert!(reads() > settled, "an in-place gitfile rewrite forces a full read");
    }

    #[tokio::test]
    async fn create_review_requires_authenticated_rpc_before_any_git_action() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = fixture(&temp);
        let request = ui::GitActionRequest { action: ui::GitAction::CreateChange, remote: Some("origin".into()), target: None,
            base: Some("main".into()), title: Some("Review".into()), body: None, draft: true, publish: true,
            expected_branch: Some("feature".into()), expected_remote_url: None, expected_upstream: None };
        let before = runtime.core().head().unwrap();
        let error = runtime.execute(ui::UiCommand::WorkspaceGitAction { thread_id: "no-authenticated-owner".into(), request }).await.unwrap_err();
        assert_eq!(error.to_ui("test").code, "forge.authenticated_caller_required");
        assert_eq!(runtime.core().head().unwrap(), before, "unauthenticated creation cannot publish an intent or a review");
    }

    #[tokio::test]
    async fn workspace_observation_keeps_full_untracked_and_detects_same_stat_contents() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = fixture(&temp);
        let root = temp.path().join("checkout"); std::fs::create_dir(&root).unwrap();
        let dir = root.to_str().unwrap(); let runner = runtime.runner();
        ok(&runner, dir, &["init", "--initial-branch=main"]).await;
        ok(&runner, dir, &["config", "user.name", "Isolated Test"]).await;
        ok(&runner, dir, &["config", "user.email", "isolated@example.invalid"]).await;
        std::fs::write(root.join("tracked.txt"), "base\n").unwrap();
        ok(&runner, dir, &["add", "."]).await; ok(&runner, dir, &["commit", "-m", "initial"]).await;
        std::fs::create_dir(root.join("nested")).unwrap();
        std::fs::write(root.join("nested/one.txt"), "first\n").unwrap();
        std::fs::write(root.join("nested/two.txt"), "second\nthird\n").unwrap();
        std::fs::write(root.join("tracked.txt"), "edit\n").unwrap();
        let (files, content, state) = runtime.observe_workspace(dir).await.unwrap();
        assert_eq!(files.iter().map(|f| (f.path.as_str(), f.additions, f.deletions)).collect::<Vec<_>>(),
            [("tracked.txt",1,1),("nested/one.txt",1,0),("nested/two.txt",2,0)]);
        assert!(state.dirty); assert_eq!(state.branch.as_deref(), Some("main"));
        std::fs::write(root.join("tracked.txt"), "same\n").unwrap();
        let (next, next_content, _) = runtime.observe_workspace(dir).await.unwrap();
        assert_eq!(files, next); assert_ne!(content, next_content);
        std::fs::write(root.join("nested/one.txt"), "other\n").unwrap();
        let (last, last_content, _) = runtime.observe_workspace(dir).await.unwrap();
        assert_eq!(next, last); assert_ne!(next_content, last_content);
        ok(&runner, dir, &["add", "."]).await; ok(&runner, dir, &["commit", "-m", "change"]).await;
        let (clean, _, committed) = runtime.observe_workspace(dir).await.unwrap();
        assert!(clean.is_empty()); assert!(!committed.dirty); assert_ne!(committed.head, state.head);
        ok(&runner, dir, &["checkout", "--detach"]).await;
        assert!(runtime.observe_workspace(dir).await.unwrap().2.branch.is_none());
    }

    #[tokio::test]
    async fn workspace_context_invalidates_external_branch_remote_mapping_and_recovers_after_failure() {
        let temp = tempfile::tempdir().unwrap(); let runtime = fixture(&temp);
        let root = temp.path().join("repo"); std::fs::create_dir(&root).unwrap();
        let dir = root.to_str().unwrap(); let runner = runtime.runner();
        ok(&runner, dir, &["init", "--initial-branch=main"]).await;
        ok(&runner, dir, &["remote", "add", "origin", "https://github.com/owner/one.git"]).await;
        let first = runtime.observe_workspace(dir).await.unwrap().2;
        assert_eq!(first.target.as_ref().unwrap().path, "owner/one");
        ok(&runner, dir, &["symbolic-ref", "HEAD", "refs/heads/external"]).await;
        ok(&runner, dir, &["remote", "set-url", "origin", "https://github.com/owner/two.git"]).await;
        let second = runtime.observe_workspace(dir).await.unwrap().2;
        assert_eq!(second.branch.as_deref(), Some("external"));
        assert_eq!(second.target.as_ref().unwrap().path, "owner/two");
        ok(&runner, dir, &["config", "--local", "noli.remote.origin.webUrl", "https://forge.example/group/new"]).await;
        ok(&runner, dir, &["config", "--local", "noli.remote.origin.provider", "gitlab"]).await;
        let mapped = runtime.observe_workspace(dir).await.unwrap().2;
        assert_eq!(mapped.target.as_ref().unwrap().forge, Some(ui::ForgeKind::Gitlab));
        assert_eq!(mapped.target.as_ref().unwrap().path, "group/new");
        ok(&runner, dir, &["config", "--local", "noli.remote.origin.provider", "invalid"]).await;
        assert!(runtime.observe_workspace(dir).await.is_err());
        assert!(runtime.git_observations.slot(dir).lock().observation.is_none());
        ok(&runner, dir, &["config", "--local", "noli.remote.origin.provider", "gitlab"]).await;
        assert_eq!(runtime.observe_workspace(dir).await.unwrap().2.target, mapped.target);
        let moved = temp.path().join("moved"); std::fs::rename(&root, &moved).unwrap();
        assert!(runtime.observe_workspace(dir).await.is_err());
        assert!(runtime.git_observations.slot(dir).lock().observation.is_none());
        std::fs::rename(&moved, &root).unwrap();
        assert_eq!(runtime.observe_workspace(dir).await.unwrap().2.branch.as_deref(), Some("external"));
    }

    /// A project checkout whose remote maps to a self-hosted GitLab origin that
    /// nothing registered yet (github.com and gitlab.com are preregistered).
    async fn unregistered_forge_project(runtime: &Runtime, temp: &tempfile::TempDir, name: &str, web: &str) -> (String, String) {
        let root = std::fs::canonicalize(temp.path()).unwrap().join(name); std::fs::create_dir(&root).unwrap();
        let dir = root.to_str().unwrap().to_owned(); let runner = runtime.runner();
        ok(&runner, &dir, &["init", "--initial-branch=main"]).await;
        ok(&runner, &dir, &["remote", "add", "origin", &format!("{web}.git")]).await;
        ok(&runner, &dir, &["config", "--local", "noli.remote.origin.webUrl", web]).await;
        ok(&runner, &dir, &["config", "--local", "noli.remote.origin.provider", "gitlab"]).await;
        let project = noli_core::ProjectId::generate();
        runtime.core().apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectAdded {
            project_id: project.clone(), name: name.into(), path: dir.clone(), is_git: true, default_branch: Some("main".into()),
        }], vec![]).unwrap();
        (project.as_str().to_owned(), dir)
    }

    #[tokio::test]
    async fn first_project_observation_registering_its_forge_origin_is_not_a_conflict() {
        use std::sync::atomic::Ordering::SeqCst;
        let temp = tempfile::tempdir().unwrap(); let runtime = fixture(&temp);
        let conflicts = || runtime.git_observations.conflicts.load(SeqCst);
        let registered = |origin: &str| runtime.forge_origins().unwrap().iter().any(|registered| registered.id.0 == origin);
        let (_, dir) = unregistered_forge_project(&runtime, &temp, "workspace", "https://forge-one.example/group/one").await;
        assert!(!registered("https://forge-one.example"));
        let moved = || (runtime.reactor.observation_generation(), runtime.forge_origin_revision().unwrap());
        let before = moved();
        let state = runtime.observe_workspace(&dir).await.expect("the first observation of a forge remote succeeds").2;
        let after = moved();
        assert!(after.0 != before.0 && after.1 != before.1, "the observation's own origin registration moves both key fields");
        assert_eq!(conflicts(), 0, "its own write is never treated as a concurrent change");
        assert!(registered("https://forge-one.example"));
        assert_eq!(state.target.unwrap().origin.unwrap().0, "https://forge-one.example");
        assert_eq!(state.remotes[0].identity.as_ref().unwrap().origin.as_ref().unwrap().0, "https://forge-one.example");
        runtime.reactor.invalidate(); // Forces another discovery read.
        let generation = runtime.reactor.observation_generation();
        runtime.observe_workspace(&dir).await.unwrap();
        assert_eq!(moved(), (generation, after.1), "a registered origin is not written again");
        // Native authority discovery of a fresh project behaves the same way.
        let (project, dir) = unregistered_forge_project(&runtime, &temp, "authority", "https://forge-two.example/group/two").await;
        let context = runtime.discover_current_forge_context(Some(project.as_str()), &dir, "main").await
            .expect("the first authority discovery of a forge remote succeeds");
        assert_eq!(context.target.origin.unwrap().0, "https://forge-two.example");
        assert_eq!(conflicts(), 0);
    }

    #[tokio::test]
    async fn origin_registration_restarts_the_whole_read_so_a_concurrent_fetch_is_not_hidden() {
        use std::sync::atomic::Ordering::SeqCst;
        let temp = tempfile::tempdir().unwrap(); let runtime = fixture(&temp);
        let (_, dir) = unregistered_forge_project(&runtime, &temp, "upstream", "https://forge-one.example/group/one").await;
        let runner = runtime.runner();
        ok(&runner, &dir, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "--allow-empty", "-m", "base"]).await;
        ok(&runner, &dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]).await;
        ok(&runner, &dir, &["config", "branch.main.remote", "origin"]).await;
        ok(&runner, &dir, &["config", "branch.main.merge", "refs/heads/main"]).await;
        let fetched = text(&git(&runner, &dir, &["-c", "user.name=T", "-c", "user.email=t@example.invalid",
            "commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "upstream"]).await.unwrap()).unwrap();
        // Hold the first read's discovery, which runs after its status and its
        // first key and registers the origin.
        const DISCOVERY: &str = "--is-inside-work-tree";
        let held = crate::workspace::git_hold::hold(std::path::Path::new(&dir), &[DISCOVERY]);
        let pending = { let runtime = runtime.clone(); let dir = dir.clone(); tokio::spawn(async move { runtime.observe_workspace(&dir).await }) };
        held.entered(DISCOVERY).await;
        ok(&runner, &dir, &["update-ref", "refs/remotes/origin/main", &fetched]).await; // A concurrent `git fetch`.
        held.release(DISCOVERY);
        let state = pending.await.unwrap().unwrap().2;
        assert_eq!((state.upstream.as_deref(), state.ahead, state.behind), (Some("origin/main"), 0, 1),
            "the restarted read takes status again, after the fetch");
        assert_eq!(state.target.unwrap().origin.unwrap().0, "https://forge-one.example");
        assert_eq!(runtime.git_observations.conflicts.load(SeqCst), 0, "a self-inflicted restart is not a conflict");
    }

    #[tokio::test]
    async fn context_change_mid_read_is_retried_and_a_persistent_change_is_bounded() {
        use std::sync::atomic::Ordering::SeqCst;
        let temp = tempfile::tempdir().unwrap(); let runtime = fixture(&temp);
        let root = temp.path().join("repo"); std::fs::create_dir(&root).unwrap();
        let dir = root.to_str().unwrap().to_owned(); let runner = runtime.runner();
        ok(&runner, &dir, &["init", "--initial-branch=main"]).await;
        ok(&runner, &dir, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "--allow-empty", "-m", "base"]).await;
        ok(&runner, &dir, &["remote", "add", "origin", "https://github.com/owner/one.git"]).await;
        let conflicts = || runtime.git_observations.conflicts.load(SeqCst);
        let read = || { let runtime = runtime.clone(); let dir = dir.clone(); tokio::spawn(async move { runtime.observe_workspace(&dir).await }) };
        // Discovery's `git rev-parse --is-inside-work-tree` runs once per read,
        // between its two key reads. A concurrent `git fetch` moves remote
        // refs; a reactor invalidation moves the generation.
        const DISCOVERY: &str = "--is-inside-work-tree";
        for change in ["fetch", "reactor"] {
            runtime.reactor.invalidate(); // Forces a discovery read, not a reused one.
            let held = crate::workspace::git_hold::hold(&root, &[DISCOVERY]);
            let pending = read();
            held.entered(DISCOVERY).await;
            let before = conflicts();
            if change == "fetch" { ok(&runner, &dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]).await; } else { runtime.reactor.invalidate(); }
            held.release(DISCOVERY);
            let state = pending.await.unwrap().unwrap_or_else(|error| panic!("{change}: {error}")).2;
            assert_eq!(conflicts(), before + 1, "{change}: the read spanning the change was discarded and repeated");
            assert_eq!(state.target.unwrap().path, "owner/one");
            assert!(runtime.git_observations.slot(&dir).lock().observation.is_some());
        }
        // A context that changes during every read is reported after a bounded
        // number of reads, and nothing spanning a change is published.
        runtime.reactor.invalidate();
        let before = conflicts();
        let mut held = crate::workspace::git_hold::hold(&root, &[DISCOVERY]);
        let pending = read();
        for _ in 0..OBSERVATION_ATTEMPTS {
            held.entered(DISCOVERY).await;
            runtime.reactor.invalidate();
            drop(held);
            held = crate::workspace::git_hold::hold(&root, &[DISCOVERY]);
        }
        let error = pending.await.unwrap().expect_err("a context that never holds still is not published");
        drop(held);
        assert!(is_observation_changed(&error), "{error}");
        assert_eq!(conflicts(), before + u64::from(OBSERVATION_ATTEMPTS));
        assert!(runtime.git_observations.slot(&dir).lock().observation.is_none());
    }

    #[tokio::test]
    async fn concurrent_observation_does_not_wait_behind_a_held_git_child() {
        let temp = tempfile::tempdir().unwrap(); let runtime = fixture(&temp);
        let root = temp.path().join("repo"); std::fs::create_dir(&root).unwrap();
        let dir = root.to_str().unwrap().to_owned(); let runner = runtime.runner();
        ok(&runner, &dir, &["init", "--initial-branch=main"]).await;
        let held = crate::workspace::git_hold::hold(&root, &["status"]);
        let slow = { let runtime = runtime.clone(); let dir = dir.clone(); tokio::spawn(async move { runtime.observe_workspace(&dir).await.map(|_| ()) }) };
        held.entered("status").await;
        let fast = tokio::time::timeout(Duration::from_secs(10), runtime.observe_workspace(&dir)).await
            .expect("a second observation must not wait behind the held Git child").unwrap();
        assert_eq!(fast.2.branch.as_deref(), Some("main"));
        assert!(!slow.is_finished());
        held.release("status");
        slow.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn git_mutations_reject_projectless_and_archived_threads() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = fixture(&temp);
        let ui::UiCommandResult::ThreadsCreate(standalone) = runtime.execute(ui::UiCommand::ThreadsCreate { project_id: None, title: None, worktree: false, base: None, settings: settings() }).await.unwrap() else { panic!("thread"); };
        let state = runtime.workspace_git_state(&standalone.id).await.unwrap();
        assert_eq!(runtime.git_action(&standalone.id, request(&state, ui::GitAction::Init), None).await.unwrap_err().to_ui("test").code, "git_action_unavailable");
        let folder = temp.path().join("archived");
        std::fs::create_dir(&folder).unwrap();
        let added = crate::sources::add_project(&runtime, ui::ProjectSource::LocalFolder { path: folder.display().to_string(), create: false }, settings()).await.unwrap();
        let thread = added.thread.unwrap().id;
        let state = runtime.workspace_git_state(&thread).await.unwrap();
        runtime.execute(ui::UiCommand::ThreadsArchive { thread_id: thread.clone() }).await.unwrap();
        assert_eq!(runtime.git_action(&thread, request(&state, ui::GitAction::Init), None).await.unwrap_err().to_ui("test").code, "git_action_unavailable");
        assert!(!folder.join(".git").exists());
    }

    #[tokio::test]
    async fn explicit_git_actions_preserve_files_and_reject_stale_branch_remote_and_divergence() {
        let temp = tempfile::tempdir().expect("isolated folder");
        let runtime = fixture(&temp);
        let folder = temp.path().join("checkout");
        std::fs::create_dir(&folder).expect("folder");
        std::fs::write(folder.join("keep.txt"), "preserved").expect("user file");
        let added = crate::sources::add_project(&runtime, ui::ProjectSource::LocalFolder { path: folder.display().to_string(), create: false }, settings()).await.expect("project");
        let thread = added.thread.expect("thread").id;
        let state = runtime.workspace_git_state(&thread).await.expect("state");
        assert!(!state.is_git);
        let result = runtime.git_action(&thread, request(&state, ui::GitAction::Init), None).await.expect("initialize");
        assert!(result.state.is_git);
        assert!(!result.state.has_commits);
        assert!(result.state.remotes.is_empty());
        assert_eq!(std::fs::read_to_string(folder.join("keep.txt")).expect("preserved file"), "preserved");
        let runner = runtime.runner();
        let dir = folder.to_str().expect("UTF8");
        ok(&runner, dir, &["config", "user.name", "Isolated Test"]).await;
        ok(&runner, dir, &["config", "user.email", "isolated@example.invalid"]).await;
        ok(&runner, dir, &["add", "keep.txt"]).await;
        ok(&runner, dir, &["commit", "-m", "initial"]).await;
        ok(&runner, dir, &["branch", "-M", "main"]).await;
        let bare = temp.path().join("remote.git");
        ok(&runner, temp.path().to_str().unwrap(), &["init", "--bare", bare.to_str().unwrap()]).await;
        ok(&runner, dir, &["remote", "add", "origin", bare.to_str().unwrap()]).await;
        let state = runtime.workspace_git_state(&thread).await.unwrap();
        runtime.git_action(&thread, request(&state, ui::GitAction::Push), None).await.expect("ordinary push");
        assert_eq!(runtime.workspace_git_state(&thread).await.unwrap().upstream.as_deref(), Some("origin/main"));
        ok(&runner, dir, &["remote", "add", "alternate", bare.to_str().unwrap()]).await;
        let mut alternate = request(&runtime.workspace_git_state(&thread).await.unwrap(), ui::GitAction::Push);
        alternate.remote = Some("alternate".into());
        alternate.expected_remote_url = Some(bare.display().to_string());
        runtime.git_action(&thread, alternate, None).await.expect("explicit alternate push");
        assert_eq!(text(&git(&runner, dir, &["config", "--get", "branch.main.remote"]).await.unwrap()).as_deref(), Some("origin"));
        let mut stale = request(&state, ui::GitAction::Push);
        stale.expected_branch = Some("old".into());
        assert_eq!(runtime.git_action(&thread, stale, None).await.unwrap_err().to_ui("test").code, "branch_changed");
        let mut stale = request(&state, ui::GitAction::Push);
        stale.expected_remote_url = Some("other".into());
        assert_eq!(runtime.git_action(&thread, stale, None).await.unwrap_err().to_ui("test").code, "remote_changed");
        runtime.git_action(&thread, request(&state, ui::GitAction::Fetch), None).await.expect("fetch");
        let peer = temp.path().join("peer");
        ok(&runner, temp.path().to_str().unwrap(), &["clone", "--branch", "main", bare.to_str().unwrap(), peer.to_str().unwrap()]).await;
        let peer_dir = peer.to_str().unwrap();
        ok(&runner, peer_dir, &["config", "user.name", "Isolated Test"]).await;
        ok(&runner, peer_dir, &["config", "user.email", "isolated@example.invalid"]).await;
        std::fs::write(peer.join("remote.txt"), "remote change").unwrap();
        ok(&runner, peer_dir, &["add", "remote.txt"]).await;
        ok(&runner, peer_dir, &["commit", "-m", "remote change"]).await;
        ok(&runner, peer_dir, &["push", "origin", "main"]).await;
        let state = runtime.workspace_git_state(&thread).await.unwrap();
        let mut stale_pull = request(&state, ui::GitAction::Pull);
        stale_pull.expected_upstream = Some("origin/other".into());
        assert_eq!(runtime.git_action(&thread, stale_pull, None).await.unwrap_err().to_ui("test").code, "upstream_changed");
        runtime.git_action(&thread, request(&state, ui::GitAction::Pull), None).await.expect("fast forward");
        assert!(folder.join("remote.txt").exists());
        std::fs::write(folder.join("local.txt"), "local change").unwrap();
        ok(&runner, dir, &["add", "local.txt"]).await;
        ok(&runner, dir, &["commit", "-m", "local change"]).await;
        std::fs::write(peer.join("divergent.txt"), "divergent").unwrap();
        ok(&runner, peer_dir, &["add", "divergent.txt"]).await;
        ok(&runner, peer_dir, &["commit", "-m", "divergent change"]).await;
        ok(&runner, peer_dir, &["push", "origin", "main"]).await;
        let before = text(&git(&runner, dir, &["rev-parse", "HEAD"]).await.unwrap());
        let state = runtime.workspace_git_state(&thread).await.unwrap();
        assert!(runtime.git_action(&thread, request(&state, ui::GitAction::Pull), None).await.is_err());
        assert_eq!(before, text(&git(&runner, dir, &["rev-parse", "HEAD"]).await.unwrap()));
        assert!(runtime.git_action(&thread, request(&state, ui::GitAction::Push), None).await.is_err());
        assert!(text(&git(&runner, dir, &["config", "--local", "--get", "noli.remote.origin.provider"]).await.unwrap()).is_none());
        assert!(runtime.configure_forge(&thread, "origin", ui::ForgeKind::Github, "https://github.example/group/subgroup/repo").await.is_err());
        ok(&runner, dir, &["config", "--local", "noli.remote.origin.provider", "invalid-provider"]).await;
        runtime.configure_forge(&thread, "origin", ui::ForgeKind::Gitlab, "http://forge.example:8080/group/repo").await.expect("explicit local mapping");
        assert_eq!(text(&git(&runner, dir, &["config", "--local", "--get", "noli.remote.origin.webUrl"]).await.unwrap()).as_deref(), Some("http://forge.example:8080/group/repo"));
    }

    #[tokio::test]
    async fn push_never_publishes_submodules_despite_recursive_config() {
        for recursion in ["on-demand", "only"] {
            for tracked in [false, true] {
                let temp = tempfile::tempdir().unwrap();
                let runtime = fixture(&temp);
                let runner = runtime.runner();
                let root = temp.path().to_str().unwrap();
                let child_remote = temp.path().join("child.git");
                let parent_remote = temp.path().join("parent.git");
                let seed = temp.path().join("seed");
                let parent = temp.path().join("parent");
                for remote in [&child_remote, &parent_remote] {
                    ok(&runner, root, &["init", "--bare", "--initial-branch=main", remote.to_str().unwrap()]).await;
                }
                ok(&runner, root, &["init", "--initial-branch=main", seed.to_str().unwrap()]).await;
                let seed_dir = seed.to_str().unwrap();
                ok(&runner, seed_dir, &["config", "user.name", "Isolated Test"]).await;
                ok(&runner, seed_dir, &["config", "user.email", "isolated@example.invalid"]).await;
                std::fs::write(seed.join("child.txt"), "initial").unwrap();
                ok(&runner, seed_dir, &["add", "child.txt"]).await;
                ok(&runner, seed_dir, &["commit", "-m", "initial child"]).await;
                ok(&runner, seed_dir, &["push", child_remote.to_str().unwrap(), "main"]).await;
                let initial_child = text(&git(&runner, seed_dir, &["rev-parse", "HEAD"]).await.unwrap()).unwrap();
                ok(&runner, root, &["init", "--initial-branch=main", parent.to_str().unwrap()]).await;
                let dir = parent.to_str().unwrap();
                ok(&runner, dir, &["config", "user.name", "Isolated Test"]).await;
                ok(&runner, dir, &["config", "user.email", "isolated@example.invalid"]).await;
                ok(&runner, dir, &["-c", "protocol.file.allow=always", "submodule", "add", child_remote.to_str().unwrap(), "child"]).await;
                ok(&runner, dir, &["commit", "-m", "initial parent"]).await;
                ok(&runner, dir, &["remote", "add", "origin", parent_remote.to_str().unwrap()]).await;
                ok(&runner, dir, &["push", "--recurse-submodules=no", "origin", "main"]).await;
                if tracked {
                    ok(&runner, dir, &["branch", "--set-upstream-to=origin/main", "main"]).await;
                }
                let child = parent.join("child");
                let child_dir = child.to_str().unwrap();
                ok(&runner, child_dir, &["config", "user.name", "Isolated Test"]).await;
                ok(&runner, child_dir, &["config", "user.email", "isolated@example.invalid"]).await;
                std::fs::write(child.join("child.txt"), "unpublished child").unwrap();
                ok(&runner, child_dir, &["add", "child.txt"]).await;
                ok(&runner, child_dir, &["commit", "-m", "unpublished child"]).await;
                ok(&runner, dir, &["add", "child"]).await;
                ok(&runner, dir, &["commit", "-m", "update child pointer"]).await;
                let parent_head = text(&git(&runner, dir, &["rev-parse", "HEAD"]).await.unwrap()).unwrap();
                ok(&runner, dir, &["config", "push.recurseSubmodules", recursion]).await;
                push(&runner, dir, "origin", "main").await.unwrap();
                let published_child = text(&git(&runner, child_remote.to_str().unwrap(), &["rev-parse", "refs/heads/main"]).await.unwrap()).unwrap();
                assert_eq!(published_child, initial_child, "submodule published with {recursion}, tracked={tracked}");
                let published_parent = text(&git(&runner, parent_remote.to_str().unwrap(), &["rev-parse", "refs/heads/main"]).await.unwrap()).unwrap();
                assert_eq!(published_parent, parent_head, "parent not published with {recursion}, tracked={tracked}");
                assert_eq!(text(&git(&runner, dir, &["rev-parse", "--abbrev-ref", "@{upstream}"]).await.unwrap()).as_deref(), Some("origin/main"));
            }
        }
    }

    #[test]
    fn credentials_are_not_displayed() {
        assert_eq!(sanitize_locator("https://user:password@example.invalid/group/repo.git?token=secret#secret"), "https://example.invalid/group/repo.git");
    }
}
