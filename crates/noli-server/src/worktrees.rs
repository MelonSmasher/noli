//! Conservative cleanup and recovery of Git-registered Noli worktrees.
//! Branches, durable history and saved workspace identities always survive.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use noli_core::WorktreeCleanupCandidate;
use noli_ui_api::{StorageCleanup, ThreadSummary, Workspace, WorkspaceKind};
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use noli_ui_api::Project;

use crate::runtime::{Failure, Result, Runtime};
use crate::workspace;

#[derive(Debug, Default)]
struct Registered {
    path: String,
    head: String,
    branch: Option<String>,
    locked: bool,
    prunable: bool,
}

fn refused(message: impl Into<String>) -> Failure {
    Failure::conflict("worktree_blocked", message)
}

fn project_adding() -> Failure {
    Failure::conflict("project_adding", "This folder is already being added as a project. Try again in a moment.")
}

/// Per-sweep default-branch tip by project ID, so each project's remote is
/// fetched at most once per sweep rather than once per worktree.
type IntegrationBases = std::collections::HashMap<String, std::result::Result<String, String>>;

#[derive(Default)]
pub(crate) struct CleanupWorker {
    requested: Arc<tokio::sync::Notify>,
    /// A project observation found its folder missing: check projects only.
    missing_projects: Arc<tokio::sync::Notify>,
    shutdown: CancellationToken,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Worktree paths being removed. Inserted and released under `projects_gate`;
    /// launch and terminal open (`restore_workspace`, also under it) refuse them.
    removing: Mutex<std::collections::HashSet<PathBuf>>,
    /// New thread worktrees being created and not yet published. Inserted and
    /// released under `projects_gate`; cleanup's final owner check (also under
    /// it) treats them as owners, so Git can create them outside the gate.
    creating: Mutex<std::collections::HashSet<PathBuf>>,
    /// Test hook: `projects_gate` waits begun by [`Runtime::lock_projects_resolved`].
    #[cfg(test)]
    pub(crate) gate_waits: std::sync::atomic::AtomicU64,
    /// Recreations of missing worktrees, which fence dispatcher occupancy.
    pub(crate) restorations: Restorations,
}

/// Releases a removal claim on every exit path.
pub(crate) struct RemovalClaim<'a> { worker: &'a CleanupWorker, path: PathBuf }
impl Drop for RemovalClaim<'_> {
    fn drop(&mut self) { self.worker.removing.lock().remove(&self.path); }
}

/// Releases a creation claim on every exit path. Drop it under
/// `projects_gate`, after publication or rollback.
pub(crate) struct CreationClaim<'a> { worker: &'a CleanupWorker, path: PathBuf }
impl Drop for CreationClaim<'_> {
    fn drop(&mut self) { self.worker.creating.lock().remove(&self.path); }
}

/// Counts recreations of missing worktrees (`recreate_managed_worktree`), so an
/// observation that a worktree was absent can be checked for staleness without
/// touching the filesystem. Each recreation counts as started before it creates
/// anything and as finished once it returns.
#[derive(Debug, Default)]
pub(crate) struct Restorations { started: std::sync::atomic::AtomicU64, finished: std::sync::atomic::AtomicU64 }

/// Marks a recreation finished on every exit path.
struct Restoring<'a>(&'a Restorations);
impl Drop for Restoring<'_> {
    fn drop(&mut self) { self.0.finished.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }
}

impl Restorations {
    fn begin(&self) -> Restoring<'_> {
        self.started.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Restoring(self)
    }

    /// Taken before observing presence: the count of recreations started so far,
    /// and whether all of them had finished. While one is in flight, a path it
    /// is recreating may still be absent, so no absent observation can be trusted.
    pub(crate) fn snapshot(&self) -> (u64, bool) {
        // `finished` first: if `started` then equals it, every recreation that had
        // started by that point had also finished.
        let finished = self.finished.load(std::sync::atomic::Ordering::SeqCst);
        let started = self.started.load(std::sync::atomic::Ordering::SeqCst);
        (started, started == finished)
    }

    /// Whether a recreation started after `snapshot` returned `started`.
    pub(crate) fn changed_since(&self, started: u64) -> bool {
        self.started.load(std::sync::atomic::Ordering::SeqCst) != started
    }
}

fn enabled(policy: &StorageCleanup) -> bool {
    policy.worktree_on_delete || policy.worktree_after_days.is_some()
        || policy.worktree_on_merge || policy.worktree_unchanged
}

fn old(candidate: &WorktreeCleanupCandidate, policy: &StorageCleanup, now: i64) -> bool {
    candidate.deleted_ms.is_none() && policy.worktree_after_days.is_some_and(|days| {
        candidate.activity_ms < now.saturating_sub(i64::from(days) * 86_400_000)
    })
}

// Only dependency directories may be discarded. A cache, .env, dataset,
// ignored file named node_modules, or any uncertain/truncated output is kept.
fn reproducible_ignored(bytes: &[u8]) -> bool {
    (bytes.is_empty() || bytes.ends_with(&[0])) && bytes.split(|byte| *byte == 0).all(|entry| {
        entry.is_empty() || std::str::from_utf8(entry).is_ok_and(|entry| {
            entry == "node_modules/" || entry.ends_with("/node_modules/")
        })
    })
}

pub(crate) fn resolved_location(raw: &Path) -> Result<PathBuf> {
    #[cfg(test)] let _held = crate::sources::identity_hold::reached(&raw.to_string_lossy());
    if !raw.is_absolute() || raw.components().any(|part| matches!(part, Component::ParentDir | Component::CurDir)) {
        return Err(refused("A workspace has an uncertain path identity."));
    }
    let mut ancestor = raw;
    let mut missing = Vec::new();
    loop {
        match crate::workspace::canonical_path(ancestor) {
            Ok(mut resolved) => {
                for component in missing.iter().rev() { resolved.push(component); }
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if std::fs::symlink_metadata(ancestor).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
                    return Err(refused("A workspace is a dangling symlink."));
                }
                missing.push(ancestor.file_name().ok_or_else(|| refused("A workspace cannot be resolved."))?);
                ancestor = ancestor.parent().ok_or_else(|| refused("A workspace cannot be resolved."))?;
            }
            Err(error) => return Err(Failure::workspace_io(error)),
        }
    }
}

/// Each path's [`resolved_location`] on the blocking pool; `None` for a path
/// that cannot be resolved (relative, `~` or a dangling link).
async fn resolve_locations<const N: usize>(paths: [&str; N]) -> Result<[Option<PathBuf>; N]> {
    let paths = paths.map(str::to_owned);
    tokio::task::spawn_blocking(move || paths.map(|path| resolved_location(Path::new(&path)).ok())).await
        .map_err(|_| Failure::internal("workspace.identity", "Workspace identity worker failed."))
}

// -z separates both fields and records; paths and lock reasons may contain
// literal newlines. Never use line parsing or Git's quoted text format.
fn parse_registered(bytes: &[u8]) -> Result<Vec<Registered>> {
    if !bytes.is_empty() && !bytes.ends_with(&[0]) {
        return Err(refused("Git returned an incomplete worktree inventory."));
    }
    let mut result = Vec::new();
    let mut record = Registered::default();
    for field in bytes.split(|byte| *byte == 0) {
        if field.is_empty() {
            if !record.path.is_empty() {
                result.push(std::mem::take(&mut record));
            }
            continue;
        }
        let field = std::str::from_utf8(field)
            .map_err(|_| refused("Git returned a worktree path that is not valid UTF-8."))?;
        if let Some(path) = field.strip_prefix("worktree ") {
            if !record.path.is_empty() {
                return Err(refused("Git returned a malformed worktree inventory."));
            }
            record.path = path.into();
        } else if let Some(head) = field.strip_prefix("HEAD ") {
            record.head = head.into();
        } else if let Some(branch) = field.strip_prefix("branch ") {
            record.branch = Some(branch.into());
        } else if field == "locked" || field.starts_with("locked ") {
            record.locked = true;
        } else if field == "prunable" || field.starts_with("prunable ") {
            record.prunable = true;
        }
    }
    Ok(result)
}

async fn checked(runtime: &Runtime, root: &str, args: &[&str]) -> Result<Vec<u8>> {
    let output = workspace::git_checked(&runtime.host, root, args).await?;
    if output.truncated {
        return Err(refused("Git output exceeded the safety limit; no cleanup was performed."));
    }
    Ok(output.stdout)
}

fn safe_component(value: &str) -> bool {
    let mut components = Path::new(value).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

fn suffix(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    (name.len() == 12 && name.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(name)
}

fn protected(path: &Path, owners: &[String]) -> Result<bool> {
    for owner in owners {
        let raw = Path::new(owner);
        if !raw.is_absolute() || raw.components().any(|part| matches!(part, Component::ParentDir)) {
            return Err(refused("A protected workspace has an uncertain path identity. Repair its project or thread before cleanup."));
        }
        if raw.starts_with(path) {
            return Ok(true);
        }
        // Missing owners still protect their resolved location. Walk up only
        // on NotFound; permission errors and symlink loops are never ignored.
        let mut ancestor = raw;
        let mut missing: Vec<&std::ffi::OsStr> = Vec::new();
        let resolved = loop {
            match crate::workspace::canonical_path(ancestor) {
                Ok(mut resolved) => {
                    for part in missing.iter().rev() {
                        resolved.push(part);
                    }
                    break resolved;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    // A dangling symlink's destination cannot be inferred.
                    if std::fs::symlink_metadata(ancestor).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
                        return Err(refused("A protected workspace is a dangling symlink. Restore it before cleanup."));
                    }
                    missing.push(ancestor.file_name().ok_or_else(|| refused("A protected workspace path could not be resolved."))?);
                    ancestor = ancestor.parent().ok_or_else(|| refused("A protected workspace path could not be resolved."))?;
                }
                Err(error) => return Err(refused(format!("Could not resolve a protected workspace path: {error}"))),
            }
        };
        if resolved.starts_with(path) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn canonical_directory(path: &Path) -> Result<PathBuf> {
    let metadata = std::fs::symlink_metadata(path).map_err(Failure::workspace_io)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(refused(format!("{} is missing, symlinked, or not a directory.", path.display())));
    }
    crate::workspace::canonical_path(path).map_err(Failure::workspace_io)
}

impl Runtime {
    /// Takes `projects_gate` with each of `paths` resolved for
    /// [`Self::ensure_not_cleaning`] before it (PERFORMANCE.md section 3), so
    /// the gate only compares in memory. Paths are resolved, on the blocking
    /// pool, only while a removal is pending. Removal claims are inserted only
    /// under the gate, so one claimed while a caller that resolved nothing
    /// awaited the gate makes it release the gate and resolve, once. An
    /// identity is `None` when no removal was pending as the gate was taken
    /// (none can start while it is held), or when the path cannot be resolved
    /// (relative or `~`; it is checked again once canonical).
    pub(crate) async fn lock_projects_resolved<const N: usize>(&self, paths: [&str; N])
        -> Result<(tokio::sync::OwnedMutexGuard<()>, [Option<PathBuf>; N])> {
        let pending = || !self.storage_cleanup.removing.lock().is_empty();
        let mut resolved = if pending() { Some(resolve_locations(paths).await?) } else { None };
        loop {
            #[cfg(test)]
            self.storage_cleanup.gate_waits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let gate = self.projects_gate.clone().lock_owned().await;
            match resolved {
                Some(identities) => return Ok((gate, identities)),
                None if !pending() => return Ok((gate, std::array::from_fn(|_| None))),
                None => {
                    drop(gate);
                    resolved = Some(resolve_locations(paths).await?);
                }
            }
        }
    }

    /// Refuses publishing an owner of a path that cleanup is removing, or of any
    /// path inside or containing it, compared by resolved location: `identity`
    /// comes from [`Self::lock_projects_resolved`], or is a canonical identity
    /// resolved before the gate; `None` passes. Compares in memory only. Call
    /// with `projects_gate` held, which orders this against claim insertion
    /// and release (`workspace_ready` is the exception; see its comment).
    pub(crate) fn ensure_not_cleaning(&self, identity: Option<&Path>) -> Result<()> {
        let Some(path) = identity else { return Ok(()); };
        if self.storage_cleanup.removing.lock().iter().any(|claim| path.starts_with(claim) || claim.starts_with(path)) {
            return Err(Failure::conflict("worktree_cleaning", "Automatic cleanup is removing this worktree. Try again in a moment; its branch is kept."));
        }
        Ok(())
    }

    /// Claims a worktree path for a removal that runs outside the gates, as the
    /// cleanup worker's own removal does. Call with `projects_gate` held, and
    /// drop the claim under it again once Git has finished.
    pub(crate) fn claim_worktree_removal(&self, raw: &str) -> Result<RemovalClaim<'_>> {
        let path = resolved_location(Path::new(raw))?;
        if !self.storage_cleanup.removing.lock().insert(path.clone()) {
            return Err(Failure::conflict("worktree_cleaning", "Automatic cleanup is removing this worktree. Try again in a moment; its branch is kept."));
        }
        Ok(RemovalClaim { worker: &self.storage_cleanup, path })
    }

    /// Claims the path of a new thread worktree while Git creates it outside
    /// `projects_gate`. Call with the gate held; drop the claim under it again
    /// once the thread is published or the worktree rolled back.
    pub(crate) fn claim_worktree_creation(&self, path: PathBuf) -> Result<CreationClaim<'_>> {
        if !self.storage_cleanup.creating.lock().insert(path.clone()) {
            return Err(Failure::conflict("worktree_blocked", "This thread's worktree is already being created."));
        }
        Ok(CreationClaim { worker: &self.storage_cleanup, path })
    }

    /// Claims a folder being added as a project while it is inspected and its
    /// first workspace created outside the gates. Same rules as
    /// [`Self::claim_worktree_creation`]; a concurrent add of the folder is refused.
    pub(crate) fn claim_project_folder(&self, path: PathBuf) -> Result<CreationClaim<'_>> {
        if !self.storage_cleanup.creating.lock().insert(path.clone()) {
            return Err(project_adding());
        }
        Ok(CreationClaim { worker: &self.storage_cleanup, path })
    }

    /// Whether a claimed path is, contains or lies inside `folder`. Claims are
    /// canonical; pass a canonical identity (`sources::folder_identity`),
    /// resolved before taking `projects_gate`. Call with the gate held, as
    /// claims are inserted and released under it.
    pub(crate) fn folder_claimed(&self, folder: &Path) -> bool {
        self.storage_cleanup.creating.lock().iter().any(|claim| claim.starts_with(folder) || folder.starts_with(claim))
    }

    /// Refuses a clone into, around or inside a folder that a local add has
    /// claimed; same rules as [`Self::folder_claimed`].
    pub(crate) fn ensure_unclaimed_folder(&self, folder: &Path) -> Result<()> {
        if self.folder_claimed(folder) { return Err(project_adding()); }
        Ok(())
    }

    pub(crate) fn request_storage_cleanup(&self) {
        self.storage_cleanup.requested.notify_one();
    }

    /// Asks the cleanup worker to remove projects whose folder is gone
    /// (`sources::remove_missing_projects`). Coalesces; memory only.
    pub(crate) fn request_missing_project_check(&self) {
        self.storage_cleanup.missing_projects.notify_one();
    }

    pub(crate) fn start_storage_cleanup(self: &Arc<Self>) {
        let mut task = self.storage_cleanup.task.lock();
        if task.is_some() || self.storage_cleanup.shutdown.is_cancelled() { return; }
        let weak = Arc::downgrade(self);
        let requested = self.storage_cleanup.requested.clone();
        let missing_projects = self.storage_cleanup.missing_projects.clone();
        let shutdown = self.storage_cleanup.shutdown.clone();
        *task = Some(tokio::spawn(async move {
            let mut hourly = tokio::time::interval(Duration::from_secs(3600));
            hourly.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                if weak.strong_count() == 0 { break; }
                let sweep = tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => break,
                    _ = requested.notified() => true,
                    _ = hourly.tick() => true,
                    _ = missing_projects.notified() => false,
                };
                let Some(runtime) = weak.upgrade() else { break; };
                crate::sources::remove_missing_projects(&runtime).await;
                if !sweep { continue; }
                let now = crate::reactor::now_ms();
                if let Err(error) = runtime.cleanup_worktrees(now).await {
                    tracing::warn!(error = %error, "automatic worktree cleanup failed");
                }
                if !runtime.storage_cleanup.shutdown.is_cancelled()
                    && let Err(error) = runtime.cleanup_storage_files(now).await {
                    tracing::warn!(error = %error, "automatic artifact/log cleanup failed");
                }
            }
        }));
    }

    pub(crate) async fn stop_storage_cleanup(&self) {
        self.storage_cleanup.shutdown.cancel();
        let task = self.storage_cleanup.task.lock().take();
        // Drain the in-flight sweep: never cancel Git in the middle of removal.
        if let Some(task) = task { let _ = task.await; }
    }

    /// The shared restorer owns cleanup admission and coalesces launch/terminal work.
    /// Temporary folders are retained; removed worktrees keep their branch/history.
    pub(crate) async fn restore_workspace_files(self: &Arc<Self>, summary: &ThreadSummary) -> Result<()> {
        let runtime = self.clone();
        let workspace = summary.workspace.clone();
        let thread = summary.id.clone();
        let has_project = summary.project_id.is_some();
        let ready = tokio::task::spawn_blocking(move || -> Result<bool> {
            if workspace.kind == WorkspaceKind::Temporary {
                crate::temporary_workspace::restore(&thread, &workspace, has_project)?;
                return Ok(true);
            }
            if runtime.workspace_ready(&workspace)? { return Ok(true); }
            if workspace::population_marker(&workspace.path).try_exists().map_err(Failure::workspace_io)? {
                return Err(refused("Submodule population was interrupted or rollback failed. Repair the fenced worktree before retrying; an incomplete checkout will not be launched."));
            }
            Ok(false)
        }).await.map_err(|_| Failure::internal("workspace.restore", "Workspace restoration worker failed."))??;
        if !ready { Box::pin(self.recreate_managed_worktree(summary)).await?; }
        Ok(())
    }

    /// Whether a thread's workspace can be used as it stands, without
    /// changing anything: any kind but a managed worktree, or a worktree that
    /// cleanup has not claimed and whose directory exists with its population
    /// finished. A missing or populating worktree must join the shared
    /// restoration owner before it can be used.
    ///
    /// `create_worktree` writes the population marker before the directory
    /// exists and removes it only once population finished, so the directory
    /// is read first: a marker absent after that proves that directory complete.
    /// A claim is inserted only under `terminal_gate` and `projects_gate`; a
    /// caller holding either sees every claim that could still be inserted.
    pub(crate) fn worktree_ready(&self, summary: &ThreadSummary) -> Result<bool> {
        self.workspace_ready(&summary.workspace)
    }

    fn workspace_ready(&self, workspace: &Workspace) -> Result<bool> {
        if workspace.kind != WorkspaceKind::Worktree { return Ok(true); }
        // A filesystem probe, never run under `projects_gate`: resolving here is fine.
        if !self.storage_cleanup.removing.lock().is_empty() {
            self.ensure_not_cleaning(resolved_location(Path::new(&workspace.path)).ok().as_deref())?;
        }
        match std::fs::symlink_metadata(Path::new(&workspace.path)) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() =>
                return Err(refused("The saved worktree has been replaced with a symlink or non-directory.")),
            Ok(_) => {},
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(Failure::workspace_io(error)),
        }
        Ok(!workspace::population_marker(&workspace.path).try_exists().map_err(Failure::workspace_io)?)
    }

    async fn recreate_managed_worktree(self: &Arc<Self>, summary: &ThreadSummary) -> Result<()> {
        let _restoring = self.storage_cleanup.restorations.begin();
        let runtime = self.clone();
        let project_id = summary.project_id.clone().ok_or_else(|| refused("A worktree requires a project."))?;
        let saved_path = summary.workspace.path.clone();
        let branch = summary.workspace.branch.clone().ok_or_else(|| refused("The saved worktree branch is missing."))?;
        let (project, root, path, branch, policy) = tokio::task::spawn_blocking(move || -> Result<_> {
            let project = runtime.project(&project_id)?;
            let root = runtime.managed_root(&project)?;
            let path = resolved_location(Path::new(&saved_path))?;
            let name = suffix(&path).ok_or_else(|| refused("The saved worktree path is not Noli-managed."))?;
            if path.parent() != Some(root.as_path()) || branch != format!("noli/{name}") {
                return Err(refused("The saved worktree branch/path identity is not Noli-managed."));
            }
            let policy = runtime.core().settings()?.0.submodule_policy;
            Ok((project, root, path, branch, policy))
        }).await.map_err(|_| Failure::internal("workspace.restore", "Workspace identity worker failed."))??;
        let reference = format!("refs/heads/{branch}");
        checked(self, &project.path, &["show-ref", "--verify", &reference]).await?;
        let registered = parse_registered(&checked(self, &project.path, &["worktree", "list", "--porcelain", "-z"]).await?)?;
        if registered.iter().any(|item| item.path == path.to_string_lossy() || item.branch.as_deref() == Some(reference.as_str())) {
            return Err(refused("The missing worktree still has Git registration, or its branch is checked out elsewhere. Repair it explicitly; Noli will not force or prune it."));
        }
        let managed = root.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            std::fs::create_dir_all(&managed).map_err(Failure::workspace_io)?;
            if canonical_directory(&managed)? != managed { return Err(refused("The managed directory changed identity.")); }
            Ok(())
        }).await.map_err(|_| Failure::internal("worktree_directory", "Could not prepare the managed worktree directory."))??;
        let path = path.to_str().ok_or_else(|| refused("The saved path is not valid UTF-8."))?;
        workspace::create_worktree(&self.host, &project.path, path,
            &["-c", "submodule.recurse=false", "worktree", "add", "--", path, &branch], None, policy).await?;
        Ok(())
    }

    /// Resolves the remote's current HEAD, then fetches exactly that branch, at
    /// most once per project per sweep. Local defaults/tracking refs are not proof
    /// of integration; the per-sweep result is.
    async fn freshly_integrated(&self, project: &Project, item: &Registered, bases: &mut IntegrationBases) -> Result<bool> {
        let base = match bases.get(&project.id) {
            Some(base) => base.clone(),
            None => {
                let base = self.fetch_integration_base(project).await.map_err(|error| error.to_string());
                bases.insert(project.id.clone(), base.clone());
                base
            },
        };
        let base = base.map_err(refused)?;
        let ancestor = workspace::git(&self.host, &item.path, &["merge-base", "--is-ancestor", &item.head, &base]).await?;
        if ancestor.truncated { return Err(refused("Git output exceeded its safety limit.")); }
        match ancestor.code {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(refused("Git could not establish default-branch integration.")),
        }
    }

    async fn fetch_integration_base(&self, project: &Project) -> Result<String> {
        let remotes = checked(self, &project.path, &["remote", "-v"]).await?;
        let remotes = std::str::from_utf8(&remotes).map_err(|_| refused("Remote names are not valid UTF-8."))?;
        let (remote, _) = noli_forge::pick_remote(remotes).ok_or_else(|| refused("There is no remote default branch."))?;
        if remote.starts_with('-') { return Err(refused("The primary remote name is unsafe.")); }
        let advertised = checked(self, &project.path, &["ls-remote", "--symref", "--", &remote, "HEAD"]).await?;
        let advertised = std::str::from_utf8(&advertised).map_err(|_| refused("The remote HEAD is not valid UTF-8."))?;
        let branch = advertised.lines().find_map(|line| {
            line.strip_prefix("ref: refs/heads/").and_then(|value| value.strip_suffix("\tHEAD"))
        }).ok_or_else(|| refused("The remote did not advertise a default branch."))?;
        let source = format!("refs/heads/{branch}");
        checked(self, &project.path, &["check-ref-format", &source]).await?;
        let tracking = format!("refs/remotes/{remote}/{branch}");
        let refspec = format!("+{source}:{tracking}");
        checked(self, &project.path, &["fetch", "--no-tags", "--no-auto-gc", "--", &remote, &refspec]).await?;
        let base = checked(self, &project.path, &["rev-parse", "--verify", &tracking]).await?;
        let base = std::str::from_utf8(&base).map_err(|_| refused("The default branch commit is invalid."))?.trim_end_matches('\n');
        Ok(base.to_owned())
    }

    async fn freshly_merged(&self, project: &Project, item: &Registered, now: i64)
        -> Result<Option<(crate::forge_accounts::AuthorizedForgeClient, noli_forge::ReviewContext)>> {
        let branch = item.branch.as_deref().unwrap_or_default().trim_start_matches("refs/heads/");
        let context = self.discover_current_forge_context(Some(&project.id), &item.path, branch).await?;
        let (client, actor) = self.native_change_client(&context.target).await?;
        let cancel = self.storage_cleanup.shutdown.child_token();
        let _cancel_on_drop = cancel.clone().drop_guard();
        let changes = noli_forge::discover_changes_with_context(&client, &actor, &context.target, &context.head, branch, now, &cancel)
            .await.map_err(|error| refused(format!("The branch's change request could not be refreshed: {error}")))?;
        client.ensure_current().await.map_err(Failure::forge)?;
        let current = self.discover_current_forge_context(Some(&project.id), &item.path, branch).await?;
        if current.target != context.target || current.head != context.head || current.branch != context.branch
            || current.target_branch != context.target_branch || current.publish_remote != context.publish_remote {
            return Err(refused("The worktree's native review source changed during cleanup."));
        }
        Ok(changes.iter().any(|change| change.head_branch == branch && change.state == noli_ui_api::ChangeRequestState::Merged).then_some((client, context)))
    }

    fn cleanup_blocked(&self, project: &Project, path: &Path, candidate: Option<&WorktreeCleanupCandidate>, all: &[WorktreeCleanupCandidate]) -> Result<bool> {
        let mut owners = self.core().list_projects()?.into_iter().map(|project| project.path).collect::<Vec<_>>();
        // Tombstones are not owners, but unresolved work/live processes still
        // own their cwd. Other threads protect shared and nested paths alike.
        owners.extend(all.iter().filter(|other| {
            other.deleted_ms.is_none() && candidate.is_none_or(|candidate| candidate.id != other.id)
                || other.pending_work
        }).map(|other| other.workspace.path.clone()));
        owners.extend(self.busy_workspace_paths(all));
        // A worktree being created has no thread yet; its creator owns it.
        owners.extend(self.storage_cleanup.creating.lock().iter().map(|path| path.to_string_lossy().into_owned()));
        owners.push(project.path.clone());
        Ok(protected(path, &owners)? || self.terminals.protects_path(path)?)
    }

    /// Whether `candidate` (the thread owning `path`, if any) still permits cleanup.
    fn cleanup_owner(&self, project: &Project, item: &Registered, candidate: Option<&WorktreeCleanupCandidate>, policy: &StorageCleanup, deleting: bool) -> bool {
        let deleted = candidate.is_none_or(|candidate| candidate.deleted_ms.is_some());
        let tombstone = candidate.is_some_and(|candidate| candidate.deleted_ms.is_some());
        if !deleting && !tombstone && (deleted && !policy.worktree_on_delete || !enabled(policy)) { return false; }
        !candidate.is_some_and(|candidate| candidate.project_id.as_deref() != Some(project.id.as_str()) || candidate.workspace.kind != WorkspaceKind::Worktree
            || candidate.pending_work || self.cleanup_thread_busy(&candidate.id)
            || !deleted && candidate.workspace.branch.as_deref() != item.branch.as_deref().and_then(|branch| branch.strip_prefix("refs/heads/")))
    }

    async fn cleanup_registered(self: &Arc<Self>, project: &Project, item: &Registered, now: i64, deleting: bool, bases: &mut IntegrationBases) -> Result<()> {
        // Eligibility (Git inspection, remote fetch, forge reads) runs without
        // any gate. Only the final owner re-check and `git worktree remove` run
        // under the gates, because removal must be atomic with the owner read
        // that thread publication, launch and terminal open also take.
        let initial = self.core().worktree_cleanup_candidates()?;
        let path = Path::new(&item.path);
        let matching = initial.iter().filter(|candidate| resolved_location(Path::new(&candidate.workspace.path)).is_ok_and(|owner| owner == path)).collect::<Vec<_>>();
        let active = matching.iter().filter(|candidate| candidate.deleted_ms.is_none()).copied().collect::<Vec<_>>();
        if active.len() > 1 { return Ok(()); }
        let candidate = active.first().copied().or_else(|| matching.first().copied()).cloned();
        let policy = self.core().settings()?.0.storage_cleanup;
        if !self.cleanup_owner(project, item, candidate.as_ref(), &policy, deleting) { return Ok(()); }
        if self.cleanup_blocked(project, path, candidate.as_ref(), &initial)? { return Ok(()); }
        let deleted = candidate.as_ref().is_none_or(|candidate| candidate.deleted_ms.is_some());
        let root = self.managed_root(project)?;
        self.inspect_worktree(project, &root, item, deleted).await?;
        let connected = if let Some(identity) = self.discover_forge_repository(&project.id, &project.path).await? {
            if identity.forge.is_some() { Some((identity.clone(), self.native_change_client(&identity).await?.0)) } else { None }
        } else { None };
        let mut merge_proof = None;
        let mut eligible = deleted || candidate.as_ref().is_some_and(|candidate| old(candidate, &policy, now));
        if !eligible && (policy.worktree_unchanged || policy.worktree_on_merge) {
            if !self.freshly_integrated(project, item, bases).await? { return Ok(()); }
            if !policy.worktree_unchanged && policy.worktree_on_merge { merge_proof = self.freshly_merged(project, item, now).await?; }
            eligible = policy.worktree_unchanged || merge_proof.is_some();
        }
        if !eligible || self.storage_cleanup.shutdown.is_cancelled() { return Ok(()); }
        // Re-inspect after the network checks, still without gates.
        let registered = parse_registered(&checked(self, &project.path, &["worktree", "list", "--porcelain", "-z"]).await?)?;
        let current = registered.iter().find(|current| current.path == item.path).ok_or_else(|| refused("The worktree registration disappeared."))?;
        if current.head != item.head { return Err(refused("The worktree HEAD changed during cleanup.")); }
        self.inspect_worktree(project, &root, current, deleted).await?;
        if let Some((identity, client)) = connected {
            client.ensure_current().await.map_err(Failure::forge)?;
            if self.discover_forge_repository(&project.id, &project.path).await?.as_ref() != Some(&identity) { return Ok(()); }
        }
        if let Some((client, expected)) = merge_proof {
            client.ensure_current().await.map_err(Failure::forge)?;
            let current = self.discover_current_forge_context(Some(&project.id), &item.path, &expected.branch).await?;
            if current.target != expected.target || current.head != expected.head || current.branch != expected.branch
                || current.target_branch != expected.target_branch || current.publish_remote != expected.publish_remote { return Ok(()); }
        }
        // Global order: terminal -> thread action -> projects -> profiles.
        // Launch uses action -> projects -> profiles; no path takes terminal
        // after action. Thread publication cannot race the final owner read.
        let claim = {
            let _terminal = self.terminal_gate.lock().await;
            let supervisor = candidate.as_ref().map(|candidate| self.supervisor(&candidate.id));
            let _action = match supervisor.as_ref() {
                Some(supervisor) => match supervisor.action.try_lock() { Ok(action) => Some(action), Err(_) => return Ok(()) },
                None => None,
            };
            let _projects = self.projects_gate.lock().await;
            let _profiles = self.profile_gate.lock().await;
            let latest = self.core().worktree_cleanup_candidates()?;
            let current_candidate = candidate.as_ref().and_then(|candidate| latest.iter().find(|current| current.id == candidate.id));
            if candidate.as_ref() != current_candidate || self.core().settings()?.0.storage_cleanup != policy
                || !self.cleanup_owner(project, item, current_candidate, &policy, deleting)
                || self.cleanup_blocked(project, path, current_candidate, &latest)? { return Ok(()); }
            // The claim replaces the gates for the removal itself: launch and
            // terminal open take `projects_gate` and refuse a claimed path.
            let claimed = resolved_location(path)?;
            if !self.storage_cleanup.removing.lock().insert(claimed.clone()) { return Ok(()); }
            RemovalClaim { worker: &self.storage_cleanup, path: claimed }
        };
        let removed = if deleted {
            checked(self, &project.path, &["worktree", "remove", "--force", "--", &item.path]).await
        } else {
            checked(self, &project.path, &["worktree", "remove", "--", &item.path]).await
        };
        // Fence: release the claim in projects-gate order, after Git finished.
        {
            let _projects = self.projects_gate.lock().await;
            drop(claim);
        }
        removed?;
        tracing::info!(project_id = %project.id, "automatic storage cleanup removed a worktree; branch retained");
        Ok(())
    }

    pub(crate) async fn cleanup_worktrees(self: &Arc<Self>, now: i64) -> Result<()> {
        let mut bases = IntegrationBases::new();
        for project in self.core().list_projects()? {
            if self.storage_cleanup.shutdown.is_cancelled() { break; }
            if !project.is_git || project.clone.is_some() { continue; }
            let root = match self.managed_root(&project) { Ok(root) => root, Err(error) => { tracing::debug!(error = %error, "worktree cleanup skipped project"); continue; } };
            let registered = match checked(self, &project.path, &["worktree", "list", "--porcelain", "-z"]).await.and_then(|bytes| parse_registered(&bytes)) {
                Ok(registered) => registered,
                Err(error) => { tracing::debug!(error = %error, "worktree cleanup could not inspect project"); continue; }
            };
            for item in registered {
                if self.storage_cleanup.shutdown.is_cancelled() { break; }
                if Path::new(&item.path).parent() != Some(root.as_path()) || suffix(Path::new(&item.path)).is_none() { continue; }
                if let Err(error) = self.cleanup_registered(&project, &item, now, false, &mut bases).await {
                    tracing::debug!(error = %error, "automatic cleanup retained worktree");
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn cleanup_deleted_worktree(self: &Arc<Self>, thread: &str) -> Result<()> {
        let candidates = self.core().worktree_cleanup_candidates()?;
        let Some(candidate) = candidates.iter().find(|candidate| candidate.id == thread && candidate.deleted_ms.is_some()
            && candidate.workspace.kind == WorkspaceKind::Worktree) else { return Ok(()); };
        let Some(project) = self.core().list_projects()?.into_iter().find(|project| Some(project.id.as_str()) == candidate.project_id.as_deref()) else { return Ok(()); };
        let registered = parse_registered(&checked(self, &project.path, &["worktree", "list", "--porcelain", "-z"]).await?)?;
        if let Some(item) = registered.iter().find(|item| item.path == candidate.workspace.path) {
            self.cleanup_registered(&project, item, crate::reactor::now_ms(), true, &mut IntegrationBases::new()).await?;
        }
        Ok(())
    }

    /// Removes the managed worktree directory of a project removed because
    /// its folder is gone. Its linked worktrees lost their repository with
    /// that folder, so Git can no longer inspect or remove them, and every
    /// thread that owned one is deleted.
    pub(crate) async fn remove_project_worktrees(self: &Arc<Self>, project: &Project) -> Result<()> {
        let (runtime, project) = (self.clone(), project.clone());
        tokio::task::spawn_blocking(move || {
            let root = runtime.managed_root(&project)?;
            match std::fs::remove_dir_all(&root) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(Failure::workspace_io(error)),
                _ => Ok(()),
            }
        }).await.map_err(|error| Failure::internal("project.worktrees", error.to_string()))?
    }

    fn managed_root(&self, project: &Project) -> Result<PathBuf> {
        if !safe_component(&project.id) {
            return Err(refused("The project identifier is not a safe directory name."));
        }
        let data = crate::workspace::canonical_path(&self.data_dir).map_err(Failure::workspace_io)?;
        let root = data.join("worktrees");
        if root.try_exists().map_err(Failure::workspace_io)? && canonical_directory(&root)? != root {
            return Err(refused("The managed worktree directory has changed identity."));
        }
        let project_root = root.join(&project.id);
        if project_root.try_exists().map_err(Failure::workspace_io)? && canonical_directory(&project_root)? != project_root {
            return Err(refused("The project's worktree directory has changed identity."));
        }
        Ok(project_root)
    }

    async fn inspect_worktree(&self, project: &Project, root: &Path, item: &Registered, deleted: bool) -> Result<()> {
        let path = Path::new(&item.path);
        if workspace::population_marker(&item.path).try_exists().map_err(Failure::workspace_io)? {
            return Err(refused("An interrupted worktree creation is fenced; repair it before cleanup."));
        }
        let name = suffix(path).ok_or_else(|| refused("This is not a Noli worktree directory."))?;
        if path.parent() != Some(root) || path.components().any(|part| matches!(part, Component::ParentDir | Component::CurDir)) {
            return Err(refused("This worktree is outside the project's managed directory."));
        }
        if !deleted && item.branch.as_deref() != Some(format!("refs/heads/noli/{name}").as_str()) {
            return Err(refused("The worktree branch no longer matches its Noli directory identity."));
        }
        if item.locked {
            return Err(refused("Git has locked this worktree. Unlock it explicitly before cleanup."));
        }
        if item.prunable {
            return Err(refused("Git reports missing worktree metadata. Repair the worktree; Noli will not prune it."));
        }
        if canonical_directory(path)? != path {
            return Err(refused("The worktree path has changed identity."));
        }
        let dot_git = std::fs::symlink_metadata(path.join(".git")).map_err(Failure::workspace_io)?;
        if !dot_git.is_file() || dot_git.file_type().is_symlink() {
            return Err(refused("This is not a linked worktree with a regular .git file."));
        }
        let common = checked(self, &project.path, &["rev-parse", "--path-format=absolute", "--git-common-dir"]).await?;
        let actual = checked(self, &item.path, &["rev-parse", "--path-format=absolute", "--git-common-dir"]).await?;
        if actual != common {
            return Err(refused("The worktree belongs to a different repository."));
        }
        let git_dir = checked(self, &item.path, &["rev-parse", "--absolute-git-dir"]).await?;
        let git_dir = std::str::from_utf8(git_dir.strip_suffix(b"\n").unwrap_or(&git_dir))
            .map_err(|_| refused("The worktree metadata path is not valid UTF-8."))?;
        let common_path = std::str::from_utf8(common.strip_suffix(b"\n").unwrap_or(&common))
            .map_err(|_| refused("The repository metadata path is not valid UTF-8."))?;
        let metadata_root = canonical_directory(&Path::new(common_path).join("worktrees"))?;
        let git_dir = Path::new(git_dir);
        if git_dir.parent() != Some(metadata_root.as_path()) || canonical_directory(git_dir)? != git_dir {
            return Err(refused("The linked worktree metadata has changed identity."));
        }
        let reverse = git_dir.join("gitdir");
        let reverse_metadata = std::fs::symlink_metadata(&reverse).map_err(Failure::workspace_io)?;
        if !reverse_metadata.is_file() || reverse_metadata.file_type().is_symlink() {
            return Err(refused("The worktree metadata back-reference is unsafe."));
        }
        let reverse = noli_platform::fs::read_to_string(reverse).map_err(Failure::workspace_io)?;
        if Path::new(reverse.strip_suffix('\n').unwrap_or(&reverse)) != path.join(".git") {
            return Err(refused("The Git metadata points at a different worktree."));
        }
        let head = checked(self, &item.path, &["rev-parse", "--verify", "HEAD"]).await?;
        if head.strip_suffix(b"\n").unwrap_or(&head) != item.head.as_bytes() {
            return Err(refused("The worktree HEAD changed while inspecting it. Refresh and try again."));
        }
        if deleted { return Ok(()); }
        let branch = checked(self, &item.path, &["symbolic-ref", "HEAD"]).await?;
        if branch.strip_suffix(b"\n").unwrap_or(&branch) != item.branch.as_deref().unwrap_or_default().as_bytes() {
            return Err(refused("The worktree branch changed while inspecting it."));
        }
        let tip = checked(self, &project.path, &["rev-parse", "--verify", item.branch.as_deref().unwrap_or_default()]).await?;
        if tip.strip_suffix(b"\n").unwrap_or(&tip) != item.head.as_bytes() {
            return Err(refused("The retained Noli branch no longer points at this worktree's HEAD."));
        }
        let status = checked(self, &item.path, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]).await?;
        if !status.is_empty() {
            return Err(refused("This worktree contains modified or untracked files."));
        }
        let ignored = checked(self, &item.path, &["ls-files", "--others", "--ignored", "--exclude-standard", "--directory", "-z"]).await?;
        if !reproducible_ignored(&ignored) {
            return Err(refused("This surviving thread contains ignored files that are not reproducible node_modules directories."));
        }
        Ok(())
    }

}

// Unix only: the fixtures run `git daemon` over inherited descriptors in
// process groups and use symbolic links (noli#304 ports them).
#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use noli_core::{Core, DecidedEvent, ProjectId, ThreadId};
    use noli_ui_api as ui;
    use crate::runtime::{RuntimeConfig, ServerIdentity};
    use crate::secrets::FileStore;

    struct Fixture {
        dir: tempfile::TempDir,
        runtime: Arc<Runtime>,
        project: Project,
        thread: ThreadSummary,
    }

    fn git(path: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git").args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args).current_dir(path).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn settings() -> ui::ThreadSettings {
        ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::AgentDefault, model: None, thinking: None, profile: None }
    }

    async fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let data = std::fs::canonicalize(dir.path()).unwrap();
        let folder = data.join("project with\nspace");
        std::fs::create_dir(&folder).unwrap();
        git(&folder, &["init", "-b", "main"]);
        std::fs::write(folder.join(".gitignore"), "node_modules/\n.env\n").unwrap();
        git(&folder, &["add", ".gitignore"]);
        git(&folder, &["commit", "-m", "initial"]);
        let runtime = Runtime::with_factory(Arc::new(Core::open(&data.join("noli.db")).unwrap()), RuntimeConfig {
            identity: ServerIdentity { server_id: "test".into(), server_version: "test".into(), started_ms: 0 },
            data_dir: data.clone(), host: noli_host::Host::local(),
            launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()), omp_path: None,
            secrets: Arc::new(FileStore::new(data.join("secrets.json"))), live: Arc::new(|_, _| {}),
        }, Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new()))).unwrap();
        let added = Box::pin(runtime.add_local_project(folder.to_str().unwrap(), false, settings())).await.unwrap();
        Fixture { dir, runtime, project: added.project, thread: added.thread.unwrap() }
    }

    struct GitDaemon {
        address: std::net::SocketAddr,
        stop: std::sync::mpsc::Sender<()>,
        worker: Option<std::thread::JoinHandle<std::io::Result<()>>>,
        children: Arc<parking_lot::Mutex<Vec<std::process::Child>>>,
        log: tempfile::NamedTempFile,
    }

    impl GitDaemon {
        fn start(data: &Path) -> Self {
            use std::os::unix::process::CommandExt;

            // `git daemon` owns a wrapper, not the daemon process itself.
            let executable = Path::new(&git(data, &["--exec-path"])).join("git-daemon");
            // Never release the reservation: inetd mode serves our accepted socket,
            // so another parallel fixture cannot claim the port before Git binds.
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let log = tempfile::NamedTempFile::new().unwrap();
            let stderr = log.reopen().unwrap();
            let children = Arc::new(parking_lot::Mutex::new(Vec::<std::process::Child>::new()));
            let owned = children.clone();
            let data = data.to_owned();
            let (stop, stopped) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                loop {
                    match stopped.try_recv() {
                        Ok(()) | Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(()),
                        Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    }
                    match listener.accept() {
                        Ok((stream, _)) => {
                            stream.set_nonblocking(false)?;
                            let input: std::os::fd::OwnedFd = stream.try_clone()?.into();
                            let output: std::os::fd::OwnedFd = stream.into();
                            let child = std::process::Command::new(&executable)
                                .args(["--inetd", "--export-all", "--verbose", "--log-destination=stderr"])
                                .arg(format!("--base-path={}", data.display()))
                                .stdin(std::process::Stdio::from(input))
                                .stdout(std::process::Stdio::from(output))
                                .stderr(stderr.try_clone()?).process_group(0).spawn()?;
                            eprintln!("git fixture {address}: owned inetd pid={} pgid={}", child.id(), child.id());
                            owned.lock().push(child);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            match stopped.recv_timeout(Duration::from_millis(10)) {
                                Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                            }
                        }
                        Err(error) => return Err(error),
                    }
                }
            });
            Self { address, stop, worker: Some(worker), children, log }
        }

        fn url(&self, repository: &str) -> String {
            format!("git://{}/{repository}", self.address)
        }

        async fn assert_ready(&self, repository: &str, expected_head: &str) {
            // A TCP connect proves only that some listener exists. Require a real
            // upload-pack exchange and the exact HEAD of this fixture instead.
            let url = self.url(repository);
            let result = tokio::time::timeout(Duration::from_secs(5),
                tokio::process::Command::new("git").args(["ls-remote", &url, "HEAD"])
                    .kill_on_drop(true).output()).await;
            let log = std::fs::read_to_string(self.log.path()).unwrap();
            assert!(!self.worker.as_ref().unwrap().is_finished(), "git fixture {url}: accept worker exited; {log}");
            let output = result.unwrap_or_else(|_| panic!("git fixture {url}: readiness timed out; {log}"))
                .unwrap_or_else(|error| panic!("git fixture {url}: readiness failed: {error}; {log}"));
            assert!(output.status.success(), "git fixture {url}: readiness status {}; {}; {log}",
                output.status, String::from_utf8_lossy(&output.stderr));
            assert_eq!(String::from_utf8(output.stdout).unwrap(), format!("{expected_head}\tHEAD\n"),
                "git fixture {url}: wrong repository identity; {log}");
            eprintln!("git fixture {url}: ready HEAD={expected_head}");
        }
    }

    impl Drop for GitDaemon {
        fn drop(&mut self) {
            let _ = self.stop.send(());
            if let Some(worker) = self.worker.take() {
                match worker.join() {
                    Ok(Ok(())) => {}
                    result => eprintln!("git fixture {}: accept worker failed: {result:?}", self.address),
                }
            }
            // Keep every root unreaped until its owned group is signalled, so
            // neither a wrapper nor upload-pack escapes and no PID can be reused.
            for child in self.children.lock().iter_mut() {
                let group = nix::unistd::Pid::from_raw(child.id() as i32);
                let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
                let _ = child.kill();
                eprintln!("git fixture {}: reaped pid={} status={:?}", self.address, child.id(), child.wait());
            }
            if std::thread::panicking() {
                eprintln!("git fixture {}: {}", self.address, std::fs::read_to_string(self.log.path()).unwrap_or_default());
            }
        }
    }

    // Use network transport: production never relaxes Git's file policy.
    async fn submodules(f: &Fixture, broken_nested: bool) -> GitDaemon {
        let data = std::fs::canonicalize(f.dir.path()).unwrap();
        let nested = data.join("nested");
        let top = data.join("top");
        for folder in [&nested, &top] {
            std::fs::create_dir(folder).unwrap();
            git(folder, &["init", "-b", "main"]);
            std::fs::write(folder.join("content"), "committed\n").unwrap();
            git(folder, &["add", "content"]);
            git(folder, &["commit", "-m", "content"]);
        }
        let daemon = GitDaemon::start(&data);
        git(&top, &["-c", "protocol.file.allow=always", "submodule", "add", nested.to_str().unwrap(), "nested"]);
        let nested_url = daemon.url(if broken_nested { "missing" } else { "nested" });
        git(&top, &["config", "-f", ".gitmodules", "submodule.nested.url", &nested_url]);
        git(&top, &["config", "-f", ".gitmodules", "submodule.nested.update", "none"]);
        git(&top, &["add", "."]);
        git(&top, &["commit", "-m", "nested submodule"]);
        let project = Path::new(&f.project.path);
        git(project, &["-c", "protocol.file.allow=always", "submodule", "add", top.to_str().unwrap(), "dependency"]);
        let top_url = daemon.url("top");
        git(project, &["config", "-f", ".gitmodules", "submodule.dependency.url", &top_url]);
        git(project, &["config", "submodule.dependency.url", &top_url]);
        git(project, &["config", "-f", ".gitmodules", "submodule.dependency.update", "none"]);
        git(project, &["add", "."]);
        git(project, &["commit", "-m", "top-level submodule"]);
        git(project, &["config", "submodule.recurse", "true"]);
        std::fs::write(project.join("dependency/content"), "checkout-local\n").unwrap();
        daemon.assert_ready("top", &git(&top, &["rev-parse", "HEAD"])).await;
        daemon.assert_ready("nested", &git(&nested, &["rev-parse", "HEAD"])).await;
        daemon
    }

    #[tokio::test]
    async fn git_daemon_retains_port_ownership_and_drop_reaps_only_its_sessions() {
        use std::io::Read;

        let first = fixture().await;
        let second = fixture().await;
        let daemon = submodules(&first, false).await;
        let survivor = submodules(&second, false).await;
        assert_ne!(daemon.address, survivor.address);
        assert!(std::net::TcpListener::bind(daemon.address).is_err(), "first fixture owns its port");
        assert!(std::net::TcpListener::bind(survivor.address).is_err(), "second fixture owns its port");

        // This is the old readiness bug's positive control: a daemon can exit
        // on a port collision while TCP connects to the foreign owner succeed.
        let collision = tokio::time::timeout(Duration::from_secs(5),
            tokio::process::Command::new("git")
                .args(["daemon", "--reuseaddr", "--export-all", "--listen=127.0.0.1"])
                .arg(format!("--port={}", daemon.address.port()))
                .kill_on_drop(true).output()).await.unwrap().unwrap();
        assert!(!collision.status.success(), "competing daemon cannot take the retained port");
        eprintln!("git fixture {}: rejected competing daemon status={} stderr={}", daemon.address,
            collision.status, String::from_utf8_lossy(&collision.stderr));

        // Leave a session waiting for its Git request so teardown must terminate
        // a live child, rather than merely reap completed readiness probes.
        let children = daemon.children.clone();
        let before = children.lock().len();
        let mut idle = std::net::TcpStream::connect(daemon.address).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while children.lock().len() == before {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        let owned_ids: Vec<_> = children.lock().iter().map(std::process::Child::id).collect();
        let idle_pid = nix::unistd::Pid::from_raw(*owned_ids.last().unwrap() as i32);
        assert_eq!(nix::unistd::getpgid(Some(idle_pid)).unwrap(), idle_pid, "idle session owns its process group");
        drop(daemon);
        for (child, id) in children.lock().iter_mut().zip(owned_ids) {
            assert_eq!(child.id(), id);
            assert!(child.try_wait().unwrap().is_some(), "owned child {id} was reaped");
        }
        idle.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        assert_eq!(idle.read(&mut [0]).unwrap(), 0, "owned idle connection closed");
        assert!(std::net::TcpListener::bind(survivor.address).is_err(), "survivor still owns its port");
        let top = std::fs::canonicalize(second.dir.path()).unwrap().join("top");
        survivor.assert_ready("top", &git(&top, &["rev-parse", "HEAD"])).await;
    }


    async fn submodule_policy(f: &Fixture, policy: ui::SubmodulePolicy) {
        Box::pin(f.runtime.apply_preferences(ui::PreferencesApply {
            expected: f.runtime.get_preferences().await.unwrap().revision,
            scope: ui::PreferenceScope::ThisMachine,
            edits: vec![ui::PreferenceEdit { key: ui::PreferenceKey::SubmodulePolicy, change: ui::PreferenceChange::Set(ui::PreferenceValue::SubmodulePolicy(policy)) }],
        })).await.unwrap();
    }

    #[tokio::test]
    async fn default_and_explicit_submodule_policies_populate_new_worktrees_without_touching_checkout() {
        let f = fixture().await;
        let _daemon = submodules(&f, false).await;
        for (policy, top, nested) in [
            (None, true, true),
            (Some(ui::SubmodulePolicy::Skip), false, false),
            (Some(ui::SubmodulePolicy::TopLevel), true, false),
            (Some(ui::SubmodulePolicy::Recursive), true, true),
        ] {
            if let Some(policy) = policy { submodule_policy(&f, policy).await; }
            let thread = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap();
            let root = Path::new(&thread.workspace.path);
            assert_eq!(root.join("dependency/content").exists(), top, "{policy:?}");
            assert_eq!(root.join("dependency/nested/content").exists(), nested, "{policy:?}");
            if top { assert_eq!(std::fs::read_to_string(root.join("dependency/content")).unwrap(), "committed\n"); }
            assert!(!workspace::population_marker(&thread.workspace.path).exists());
        }
        let checkout = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, false, None, settings())).await.unwrap();
        assert_eq!(checkout.workspace.kind, WorkspaceKind::Checkout);
        assert_eq!(checkout.workspace.path, f.project.path);
        assert_eq!(std::fs::read_to_string(Path::new(&f.project.path).join("dependency/content")).unwrap(), "checkout-local\n");
        assert!(!Path::new(&f.project.path).join("dependency/nested/content").exists());
        Box::pin(f.runtime.restore_workspace(&f.thread)).await.unwrap();
        assert!(!Path::new(&f.thread.workspace.path).join("dependency/content").exists());
    }

    #[tokio::test]
    async fn submodule_failure_rolls_back_new_worktree_and_branch() {
        let f = fixture().await;
        let _daemon = submodules(&f, true).await;
        submodule_policy(&f, ui::SubmodulePolicy::Recursive).await;
        let before = git(Path::new(&f.project.path), &["worktree", "list", "--porcelain"]);
        let branches = git(Path::new(&f.project.path), &["for-each-ref", "--format=%(refname)", "refs/heads"]);
        let threads = f.runtime.core().list_threads().unwrap();
        let error = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap_err();
        assert_eq!(error.to_ui("test").code, "git_failed");
        assert_eq!(before, git(Path::new(&f.project.path), &["worktree", "list", "--porcelain"]));
        assert_eq!(branches, git(Path::new(&f.project.path), &["for-each-ref", "--format=%(refname)", "refs/heads"]));
        assert_eq!(threads, f.runtime.core().list_threads().unwrap());
        let managed = std::fs::read_dir(std::fs::canonicalize(f.dir.path()).unwrap().join("worktrees").join(&f.project.id)).unwrap();
        assert_eq!(managed.count(), 1, "no failed checkout or fence is stranded");
        submodule_policy(&f, ui::SubmodulePolicy::TopLevel).await;
        let thread = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap();
        assert!(Path::new(&thread.workspace.path).join("dependency/content").exists());
    }

    #[tokio::test]
    async fn submodule_recovery_retries_population_and_preserves_saved_branch() {
        let f = fixture().await;
        let daemon = submodules(&f, false).await;
        let thread = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap();
        assert!(Path::new(&thread.workspace.path).join("dependency/nested/content").exists());
        git(Path::new(&f.project.path), &["worktree", "remove", "--force", "--force", "--", &thread.workspace.path]);
        Box::pin(f.runtime.restore_workspace(&thread)).await.unwrap();
        assert!(Path::new(&thread.workspace.path).join("dependency/nested/content").exists());
        git(Path::new(&f.project.path), &["worktree", "remove", "--force", "--force", "--", &thread.workspace.path]);
        let branch = thread.workspace.branch.as_deref().unwrap();
        drop(daemon);
        // Require a commit absent even from any reusable module object cache.
        let root = Path::new(&f.project.path);
        git(root, &["update-index", "--cacheinfo", "160000,1111111111111111111111111111111111111111,dependency"]);
        git(root, &["commit", "-m", "unavailable submodule commit"]);
        git(root, &["branch", "-f", branch, "HEAD"]);
        let head = git(root, &["rev-parse", branch]);
        for _ in 0..2 {
            assert!(Box::pin(f.runtime.restore_workspace(&thread)).await.is_err());
            assert!(!Path::new(&thread.workspace.path).exists(), "retry cannot accept partial population");
            assert!(!workspace::population_marker(&thread.workspace.path).exists());
            assert_eq!(head, git(Path::new(&f.project.path), &["rev-parse", branch]));
        }
        submodule_policy(&f, ui::SubmodulePolicy::Skip).await;
        Box::pin(f.runtime.restore_workspace(&thread)).await.unwrap();
        assert!(!Path::new(&thread.workspace.path).join("dependency/content").exists());
        std::fs::write(workspace::population_marker(&thread.workspace.path), "").unwrap();
        assert_eq!(Box::pin(f.runtime.restore_workspace(&thread)).await.unwrap_err().to_ui("test").code, "worktree_blocked");
    }

    async fn cloned_thread(f: &Fixture, project: &Project) -> ThreadSummary {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let current = f.runtime.project(&project.id).unwrap();
                match current.clone {
                    None => return f.runtime.core().list_threads().unwrap().into_iter()
                        .find(|thread| thread.project_id.as_deref() == Some(project.id.as_str())).unwrap(),
                    Some(ui::CloneProgress::Failed { error }) => panic!("clone failed: {error}"),
                    _ => tokio::time::sleep(Duration::from_millis(20)).await,
                }
            }
        }).await.unwrap()
    }

    #[tokio::test]
    async fn clone_first_thread_honors_saved_workspace_and_submodule_defaults() {
        let f = fixture().await;
        let _daemon = submodules(&f, false).await;
        let url = git(Path::new(&f.project.path), &["config", "submodule.dependency.url"]);
        submodule_policy(&f, ui::SubmodulePolicy::Recursive).await;
        for kind in [WorkspaceKind::Checkout, WorkspaceKind::Worktree] {
            Box::pin(f.runtime.apply_preferences(ui::PreferencesApply {
                expected: f.runtime.get_preferences().await.unwrap().revision,
                scope: ui::PreferenceScope::ThisMachine,
                edits: vec![ui::PreferenceEdit { key: ui::PreferenceKey::DefaultWorkspace, change: ui::PreferenceChange::Set(ui::PreferenceValue::DefaultWorkspace(kind)) }],
            })).await.unwrap();
            let destination = std::fs::canonicalize(f.dir.path()).unwrap().join(format!("clone-{kind:?}"));
            let added = Box::pin(crate::sources::add_project(&f.runtime, ui::ProjectSource::GitUrl {
                url: url.clone(), destination: destination.to_str().unwrap().into()
            }, settings())).await.unwrap();
            assert!(added.thread.is_none());
            let thread = cloned_thread(&f, &added.project).await;
            assert_eq!(thread.workspace.kind, kind);
            assert_eq!(Path::new(&thread.workspace.path).join("nested/content").exists(), kind == WorkspaceKind::Worktree);
            assert!(!destination.join("nested/content").exists(), "project checkout remains untouched");
        }
    }

    #[tokio::test]
    async fn clone_population_failure_is_reported_without_publishing_partial_thread() {
        let f = fixture().await;
        let _daemon = submodules(&f, true).await;
        submodule_policy(&f, ui::SubmodulePolicy::Recursive).await;
        let url = git(Path::new(&f.project.path), &["config", "submodule.dependency.url"]);
        let destination = std::fs::canonicalize(f.dir.path()).unwrap().join("clone-failure");
        let added = Box::pin(crate::sources::add_project(&f.runtime, ui::ProjectSource::GitUrl {
            url, destination: destination.to_str().unwrap().into()
        }, settings())).await.unwrap();
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(ui::CloneProgress::Failed { .. }) = f.runtime.project(&added.project.id).unwrap().clone { break; }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.unwrap();
        assert!(!f.runtime.core().list_threads().unwrap().iter().any(|thread| thread.project_id.as_deref() == Some(added.project.id.as_str())));
        assert_eq!(git(&destination, &["for-each-ref", "--format=%(refname)", "refs/heads/noli"]), "");
        let managed = std::fs::canonicalize(f.dir.path()).unwrap().join("worktrees").join(&added.project.id);
        assert_eq!(std::fs::read_dir(managed).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn workspace_defaults_persist_and_apply_to_first_thread_but_not_explicit_choice() {
        let f = fixture().await;
        assert_eq!(f.thread.workspace.kind, WorkspaceKind::Worktree);
        Box::pin(f.runtime.apply_preferences(ui::PreferencesApply {
            expected: f.runtime.get_preferences().await.unwrap().revision,
            scope: ui::PreferenceScope::ThisMachine,
            edits: vec![
                ui::PreferenceEdit { key: ui::PreferenceKey::DefaultWorkspace, change: ui::PreferenceChange::Set(ui::PreferenceValue::DefaultWorkspace(WorkspaceKind::Checkout)) },
                ui::PreferenceEdit { key: ui::PreferenceKey::SubmodulePolicy, change: ui::PreferenceChange::Set(ui::PreferenceValue::SubmodulePolicy(ui::SubmodulePolicy::Recursive)) },
            ],
        })).await.unwrap();
        let patched = f.runtime.settings().await.unwrap();
        assert_eq!(patched.default_workspace, WorkspaceKind::Checkout);
        assert_eq!(patched.submodule_policy, ui::SubmodulePolicy::Recursive);
        let reopened = Core::open(&f.dir.path().join("noli.db")).unwrap();
        assert_eq!(reopened.settings().unwrap().0.default_workspace, WorkspaceKind::Checkout);
        assert_eq!(reopened.settings().unwrap().0.submodule_policy, ui::SubmodulePolicy::Recursive);
        let folder = std::fs::canonicalize(f.dir.path()).unwrap().join("second-project");
        std::fs::create_dir(&folder).unwrap();
        git(&folder, &["init", "-b", "main"]);
        git(&folder, &["commit", "--allow-empty", "-m", "initial"]);
        let added = Box::pin(f.runtime.add_local_project(folder.to_str().unwrap(), false, settings())).await.unwrap();
        assert_eq!(added.thread.unwrap().workspace.kind, WorkspaceKind::Checkout);
        let explicit = Box::pin(f.runtime.create_thread(Some(&added.project.id), None, true, None, settings())).await.unwrap();
        assert_eq!(explicit.workspace.kind, WorkspaceKind::Worktree);
        Box::pin(f.runtime.apply_preferences(ui::PreferencesApply {
            expected: f.runtime.get_preferences().await.unwrap().revision,
            scope: ui::PreferenceScope::ThisMachine,
            edits: vec![ui::PreferenceEdit { key: ui::PreferenceKey::DefaultWorkspace, change: ui::PreferenceChange::Set(ui::PreferenceValue::DefaultWorkspace(WorkspaceKind::Worktree)) }],
        })).await.unwrap();
        let explicit = Box::pin(f.runtime.create_thread(Some(&added.project.id), None, false, None, settings())).await.unwrap();
        assert_eq!(explicit.workspace.kind, WorkspaceKind::Checkout);
        let plain = std::fs::canonicalize(f.dir.path()).unwrap().join("plain");
        std::fs::create_dir(&plain).unwrap();
        let added = Box::pin(f.runtime.add_local_project(plain.to_str().unwrap(), false, settings())).await.unwrap();
        assert_eq!(added.thread.unwrap().workspace.kind, WorkspaceKind::Checkout);
    }

    async fn policy(f: &Fixture, policy: StorageCleanup) {
        Box::pin(f.runtime.apply_preferences(ui::PreferencesApply {
            expected: f.runtime.get_preferences().await.unwrap().revision,
            scope: ui::PreferenceScope::ThisMachine,
            edits: vec![
                ui::PreferenceEdit { key: ui::PreferenceKey::WorktreeOnDelete, change: ui::PreferenceChange::Set(ui::PreferenceValue::WorktreeOnDelete(policy.worktree_on_delete)) },
                ui::PreferenceEdit { key: ui::PreferenceKey::WorktreeAfterDays, change: ui::PreferenceChange::Set(ui::PreferenceValue::WorktreeAfterDays(policy.worktree_after_days)) },
                ui::PreferenceEdit { key: ui::PreferenceKey::WorktreeOnMerge, change: ui::PreferenceChange::Set(ui::PreferenceValue::WorktreeOnMerge(policy.worktree_on_merge)) },
                ui::PreferenceEdit { key: ui::PreferenceKey::WorktreeUnchanged, change: ui::PreferenceChange::Set(ui::PreferenceValue::WorktreeUnchanged(policy.worktree_unchanged)) },
            ],
        })).await.unwrap();
        Box::pin(f.runtime.patch_settings(ui::SettingsPatch {
            storage_cleanup: Some(ui::LocalStorageCleanup {
                browser_artifacts_after_days: policy.browser_artifacts_after_days,
                logs_after_days: policy.logs_after_days,
            }),
            ..Default::default()
        })).await.unwrap();
    }

    async fn sweep(f: &Fixture, now: i64) { Box::pin(f.runtime.cleanup_worktrees(now)).await.unwrap(); }

    async fn deleted(f: &Fixture) -> ThreadSummary {
        let thread = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap();
        Box::pin(f.runtime.delete_thread(&thread.id)).await.unwrap();
        thread
    }

    /// #247: thread creation releases `projects_gate` while Git creates and
    /// populates its worktree, so other project operations and a cleanup sweep
    /// proceed. The new path is claimed before Git runs and released only
    /// after publication.
    #[tokio::test]
    async fn projects_gate_lock_worktree_creation_leaves_gate_free_and_cleanup_off_the_unpublished_worktree() {
        let f = fixture().await;
        submodule_policy(&f, ui::SubmodulePolicy::TopLevel).await;
        policy(&f, StorageCleanup { worktree_on_delete: true, ..Default::default() }).await;
        let id = ThreadId::generate();
        let path = workspace::new_worktree_path(&f.runtime.data_dir, &f.project.id, id.as_str());
        // Population runs after `git worktree add` registered the worktree.
        let held = workspace::git_hold::hold(&path, &["submodule"]);
        let creating = tokio::spawn({
            let (runtime, project) = (f.runtime.clone(), f.project.id.clone());
            async move { Box::pin(runtime.create_thread_identified(id, Some(&project), None, true, None, settings())).await }
        });
        held.entered("submodule").await;
        let checkout = tokio::time::timeout(Duration::from_secs(10), async {
            drop(f.runtime.projects_gate.lock().await);
            Box::pin(f.runtime.create_thread(Some(&f.project.id), None, false, None, settings())).await.unwrap()
        }).await.expect("projects_gate must be free while Git populates a new worktree");
        assert_eq!(checkout.workspace.kind, WorkspaceKind::Checkout);
        let registered = || git(Path::new(&f.project.path), &["worktree", "list", "--porcelain"]);
        assert!(path.is_dir() && registered().contains(path.to_str().unwrap()), "the worktree is registered before publication");
        assert!(f.runtime.storage_cleanup.creating.lock().contains(&path), "the path is claimed while Git runs");
        tokio::time::timeout(Duration::from_secs(20), sweep(&f, crate::reactor::now_ms())).await.expect("cleanup is not blocked by the creation");
        assert!(path.is_dir() && registered().contains(path.to_str().unwrap()), "cleanup removed an unpublished worktree");
        held.release("submodule");
        let thread = tokio::time::timeout(Duration::from_secs(20), creating).await.unwrap().unwrap().unwrap();
        assert_eq!(Path::new(&thread.workspace.path), path);
        assert!(f.runtime.worktree_ready(&thread).unwrap());
        assert!(f.runtime.storage_cleanup.creating.lock().is_empty(), "the creation claim is released after publication");
    }

    /// Between population (whose fence keeps cleanup off) and publication, a
    /// registered worktree has no thread. Cleanup's final owner check treats a
    /// claimed path as owned; without the claim it removes the worktree.
    #[tokio::test]
    async fn projects_gate_lock_cleanup_keeps_a_claimed_unpublished_worktree() {
        let f = fixture().await;
        policy(&f, StorageCleanup { worktree_on_delete: true, ..Default::default() }).await;
        let id = ThreadId::generate();
        let path = workspace::new_worktree_path(&f.runtime.data_dir, &f.project.id, id.as_str());
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let claim = {
            let _projects = f.runtime.projects_gate.lock().await;
            f.runtime.claim_worktree_creation(path.clone()).unwrap()
        };
        // Created and populated exactly as a new thread's worktree, not yet published.
        git(Path::new(&f.project.path), &["worktree", "add", "--no-track", "-b", &format!("noli/{name}"), path.to_str().unwrap(), "HEAD"]);
        sweep(&f, crate::reactor::now_ms()).await;
        assert!(path.is_dir(), "cleanup removed a claimed unpublished worktree");
        {
            let _projects = f.runtime.projects_gate.lock().await;
            drop(claim);
        }
        sweep(&f, crate::reactor::now_ms()).await;
        assert!(!path.exists(), "without the claim, cleanup removes the ownerless worktree");
    }

    /// A failed publication rolls the worktree back outside the gates and
    /// releases the creation claim afterwards.
    #[tokio::test]
    async fn projects_gate_lock_failed_publication_rolls_back_and_releases_the_claim() {
        let f = fixture().await;
        let id = ThreadId::generate();
        let path = workspace::new_worktree_path(&f.runtime.data_dir, &f.project.id, id.as_str());
        let duplicate_id = ThreadId::new(id.as_str());
        let held = workspace::git_hold::hold(Path::new(&f.project.path), &["add"]);
        let creating = tokio::spawn({
            let (runtime, project) = (f.runtime.clone(), f.project.id.clone());
            async move { Box::pin(runtime.create_thread_identified(id, Some(&project), None, true, None, settings())).await }
        });
        held.entered("add").await;
        // A concurrent creation of the same thread is refused, not raced.
        let duplicate = Box::pin(f.runtime.create_thread_identified(duplicate_id, Some(&f.project.id), None, true, None, settings())).await;
        assert!(matches!(duplicate, Err(Failure::Other { code: "worktree_blocked", .. })), "{duplicate:?}");
        // Cleanup claims the path while Git runs: publication must refuse it.
        let removal = f.runtime.claim_worktree_removal(path.to_str().unwrap()).unwrap();
        held.release("add");
        let failed = tokio::time::timeout(Duration::from_secs(20), creating).await.unwrap().unwrap();
        drop(removal);
        assert!(matches!(failed, Err(Failure::Other { code: "worktree_cleaning", .. })), "{failed:?}");
        assert!(!path.exists(), "the unpublished worktree was rolled back");
        assert!(!git(Path::new(&f.project.path), &["worktree", "list", "--porcelain"]).contains(path.to_str().unwrap()));
        assert!(f.runtime.storage_cleanup.creating.lock().is_empty(), "the creation claim is released after rollback");
    }

    /// #297: the cleanup check resolves a workspace's location before
    /// `projects_gate`, so a slow or stalled filesystem never holds the gate
    /// while a worktree removal is pending.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn projects_gate_lock_cleaning_check_resolves_before_the_gate() {
        let f = fixture().await;
        // Another worktree's pending removal makes the check resolve this one.
        let other = workspace::new_worktree_path(&f.runtime.data_dir, &f.project.id, ThreadId::generate().as_str());
        let removal = f.runtime.claim_worktree_removal(other.to_str().unwrap()).unwrap();
        let held = crate::sources::identity_hold::hold(&f.thread.workspace.path);
        let mutating = tokio::spawn({
            let (runtime, thread) = (f.runtime.clone(), f.thread.id.clone());
            async move { runtime.git_mutation(&thread).await.map(drop) }
        });
        held.entered().await;
        let gate = tokio::time::timeout(Duration::from_secs(10), f.runtime.projects_gate.lock()).await;
        // The hold's OS-thread watchdog bounds a regression that blocks a
        // worker under the gate, where Tokio's timeout may never fire.
        assert!(!held.expired(), "the workspace was resolved under projects_gate");
        drop(gate.expect("projects_gate must be free while a workspace is resolved"));
        held.release();
        tokio::time::timeout(Duration::from_secs(20), mutating).await.unwrap().unwrap().unwrap();
        drop(removal);
    }

    /// #297: a caller that found no removal pending resolves nothing, so a
    /// removal claimed while it awaited `projects_gate` makes it release the
    /// gate and resolve, off the gate as well, before comparing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn projects_gate_lock_cleaning_check_resolves_after_a_removal_claimed_during_the_wait() {
        let f = fixture().await;
        let waits = || f.runtime.storage_cleanup.gate_waits.load(std::sync::atomic::Ordering::SeqCst);
        let gate = f.runtime.projects_gate.lock().await;
        let before = waits();
        let mutating = tokio::spawn({
            let (runtime, thread) = (f.runtime.clone(), f.thread.id.clone());
            async move { runtime.git_mutation(&thread).await.map(drop) }
        });
        tokio::time::timeout(Duration::from_secs(20), async { while waits() == before { tokio::time::sleep(Duration::from_millis(10)).await; } })
            .await.expect("the mutation waits for the gate");
        // Cleanup claims the thread's worktree while the mutation waits.
        let removal = f.runtime.claim_worktree_removal(&f.thread.workspace.path).unwrap();
        let held = crate::sources::identity_hold::hold(&f.thread.workspace.path);
        drop(gate);
        held.entered().await;
        let free = tokio::time::timeout(Duration::from_secs(10), f.runtime.projects_gate.lock()).await;
        assert!(!held.expired(), "the workspace was resolved under projects_gate");
        drop(free.expect("projects_gate must be free while a workspace is resolved"));
        held.release();
        let refused = tokio::time::timeout(Duration::from_secs(20), mutating).await.unwrap().unwrap().unwrap_err();
        assert_eq!(refused.to_ui("test").code, "worktree_cleaning", "a Git mutation must not run in a worktree being removed");
        drop(removal);
    }

    fn second_repository(f: &Fixture, name: &str) -> PathBuf {
        let folder = std::fs::canonicalize(f.dir.path()).unwrap().join(name);
        std::fs::create_dir(&folder).unwrap();
        git(&folder, &["init", "-b", "main"]);
        git(&folder, &["commit", "--allow-empty", "-m", "initial"]);
        folder
    }

    fn projects_at(f: &Fixture, folder: &Path) -> usize {
        f.runtime.core().list_projects().unwrap().iter().filter(|project| Path::new(&project.path) == folder).count()
    }

    /// #269: adding a project inspects its folder (Git discovery) and creates
    /// its first workspace without `projects_gate` or `profile_gate`, so other
    /// project and profile operations complete meanwhile.
    #[tokio::test]
    async fn add_project_gates_lock_inspection_leaves_project_and_profile_operations_responsive() {
        let f = fixture().await;
        let folder = second_repository(&f, "inspected");
        let held = workspace::git_hold::hold(&folder, &["--show-toplevel"]);
        let adding = tokio::spawn({
            let (runtime, folder) = (f.runtime.clone(), folder.to_str().unwrap().to_owned());
            async move { Box::pin(runtime.add_local_project(&folder, false, settings())).await }
        });
        held.entered("--show-toplevel").await;
        let other = tokio::time::timeout(Duration::from_secs(10), async {
            drop(f.runtime.profile_gate.lock().await);
            drop(f.runtime.projects_gate.lock().await);
            // Takes both gates: profile for its environment, projects to publish.
            Box::pin(f.runtime.create_thread(Some(&f.project.id), None, false, None, settings())).await.unwrap()
        }).await.expect("project and profile operations must not wait for another project's folder inspection");
        assert_eq!(other.project_id.as_deref(), Some(f.project.id.as_str()));
        held.release("--show-toplevel");
        let added = tokio::time::timeout(Duration::from_secs(20), adding).await.unwrap().unwrap().unwrap();
        assert_eq!(Path::new(&added.project.path), folder);
        assert!(f.runtime.worktree_ready(&added.thread.unwrap()).unwrap());
        assert!(f.runtime.storage_cleanup.creating.lock().is_empty(), "claims are released after publication");
    }

    /// While an add of a folder is creating its first workspace outside the
    /// gates, a second add of the same folder is refused instead of publishing
    /// a duplicate project. Once the first is published, adding the folder
    /// again reuses its project, as before.
    #[tokio::test]
    async fn add_project_gates_lock_concurrent_duplicate_add_is_refused() {
        let f = fixture().await;
        let folder = second_repository(&f, "raced");
        let held = workspace::git_hold::hold(&folder, &["add"]);
        let first = tokio::spawn({
            let (runtime, folder) = (f.runtime.clone(), folder.to_str().unwrap().to_owned());
            async move { Box::pin(runtime.add_local_project(&folder, false, settings())).await }
        });
        held.entered("add").await;
        let duplicate = Box::pin(f.runtime.add_local_project(folder.to_str().unwrap(), false, settings())).await;
        assert!(matches!(duplicate, Err(Failure::Other { code: "project_adding", .. })), "{duplicate:?}");
        held.release("add");
        let first = tokio::time::timeout(Duration::from_secs(20), first).await.unwrap().unwrap().unwrap();
        assert_eq!(projects_at(&f, &folder), 1);
        let again = Box::pin(f.runtime.add_local_project(folder.to_str().unwrap(), false, settings())).await.unwrap();
        assert_eq!(again.project.id, first.project.id, "a later add reuses the published project");
        assert_eq!(projects_at(&f, &folder), 1);
        assert!(f.runtime.storage_cleanup.creating.lock().is_empty());
    }

    /// Review #269 P1: clone admission compares the destination's resolved
    /// identity with local-add claims, so a symlink alias of a folder being
    /// added is refused; cancelled-clone cleanup of that folder (cleanup works
    /// on the canonical folder a clone reserved, #282) treats the claimed
    /// folder as owned and never deletes the repository.
    #[tokio::test]
    async fn add_project_gates_lock_clone_through_a_symlink_alias_respects_the_claim() {
        let f = fixture().await;
        let folder = second_repository(&f, "aliased");
        let data = std::fs::canonicalize(f.dir.path()).unwrap();
        let alias = data.join("alias-parent");
        std::os::unix::fs::symlink(&data, &alias).unwrap();
        let aliased = alias.join("aliased");
        let held = workspace::git_hold::hold(&folder, &["add"]);
        let adding = tokio::spawn({
            let (runtime, folder) = (f.runtime.clone(), folder.to_str().unwrap().to_owned());
            async move { Box::pin(runtime.add_local_project(&folder, false, settings())).await }
        });
        held.entered("add").await;
        let cloned = Box::pin(crate::sources::add_project(&f.runtime, ui::ProjectSource::GitUrl {
            url: "https://example.invalid/aliased.git".into(), destination: aliased.to_str().unwrap().into(),
        }, settings())).await;
        assert!(matches!(cloned, Err(Failure::Other { code: "project_adding", .. })), "{cloned:?}");
        let reserved = crate::sources::folder_identity(aliased.to_str().unwrap());
        crate::sources::clean_cancelled(&f.runtime, &ProjectId::generate(), &reserved).await;
        assert!(folder.join(".git").is_dir(), "cancelled-clone cleanup removed a repository being added");
        held.release("add");
        let added = tokio::time::timeout(Duration::from_secs(20), adding).await.unwrap().unwrap().unwrap();
        assert_eq!(Path::new(&added.project.path), folder);
        assert_eq!(f.runtime.core().list_projects().unwrap().len(), 2, "no clone project was admitted");
    }

    #[tokio::test]
    async fn deletion_discards_all_worktree_files_with_cleanup_disabled_and_preserves_checkout() {
        let f = fixture().await;
        let thread = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap();
        let path = Path::new(&thread.workspace.path);
        std::fs::write(path.join(".gitignore"), "modified").unwrap();
        std::fs::write(path.join("notes"), "untracked").unwrap();
        std::fs::write(path.join(".env"), "ignored").unwrap();
        let branch = thread.workspace.branch.as_ref().unwrap();
        let before = git(Path::new(&f.project.path), &["rev-parse", &format!("refs/heads/{branch}")]);
        f.runtime.execute(ui::UiCommand::ThreadsDelete { thread_id: thread.id.clone() }).await.unwrap();
        // Delete replies after the tombstone; the worktree goes in the background.
        tokio::time::timeout(Duration::from_secs(20), async { while path.exists() { tokio::time::sleep(Duration::from_millis(20)).await; } }).await.unwrap();
        let checkout = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, false, None, settings())).await.unwrap();
        let keep = Path::new(&f.project.path).join("keep-local-file");
        std::fs::write(&keep, "checkout data").unwrap();
        f.runtime.execute(ui::UiCommand::ThreadsDelete { thread_id: checkout.id.clone() }).await.unwrap();
        assert_eq!(std::fs::read_to_string(keep).unwrap(), "checkout data");
        assert!(Path::new(&f.thread.workspace.path).is_dir());
        assert_eq!(before, git(Path::new(&f.project.path), &["rev-parse", &format!("refs/heads/{branch}")]));
        assert!(f.runtime.core().thread_deleted(&ThreadId::new(&thread.id)).unwrap());
        assert!(f.runtime.core().worktree_cleanup_candidates().unwrap().iter().any(|candidate| candidate.id == thread.id));
    }

    #[tokio::test]
    async fn auto_age_cleans_archived_threads_and_restores_agent_and_terminal_workspaces() {
        let f = fixture().await;
        let archived = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap();
        f.runtime.execute(ui::UiCommand::ThreadsArchive { thread_id: archived.id.clone() }).await.unwrap();
        // Archiving replies once the decision is durable; its stop runs afterwards
        // as an accepted effect, and cleanup keeps a worktree with pending work.
        f.runtime.wait_accepted_effects(&archived.id).await.unwrap();
        let branch = f.thread.workspace.branch.clone().unwrap();
        let head = git(Path::new(&f.thread.workspace.path), &["rev-parse", "HEAD"]);
        policy(&f, StorageCleanup { worktree_after_days: Some(8), ..Default::default() }).await;
        sweep(&f, crate::reactor::now_ms() + 9 * 86_400_000).await;
        assert!(!Path::new(&archived.workspace.path).exists());
        assert!(!Path::new(&f.thread.workspace.path).exists());
        Box::pin(f.runtime.send(&f.thread.id, "resume saved conversation".into(), vec![], ui::PromptDelivery::Prompt)).await.unwrap();
        f.runtime.wait_accepted_effects(&f.thread.id).await.unwrap();
        assert!(Path::new(&f.thread.workspace.path).is_dir());
        assert_eq!(git(Path::new(&f.thread.workspace.path), &["rev-parse", "HEAD"]), head);
        assert_eq!(f.runtime.summary(&f.thread.id).unwrap().workspace.branch.as_deref(), Some(branch.as_str()));
        let terminal_thread = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap();
        sweep(&f, crate::reactor::now_ms() + 9 * 86_400_000).await;
        assert!(!Path::new(&terminal_thread.workspace.path).exists());
        let ui::UiCommandResult::TerminalOpen(opened) = f.runtime.execute(ui::UiCommand::TerminalOpen { thread_id: terminal_thread.id.clone(), cols: 80, rows: 24, shell_integration: true }).await.unwrap() else { panic!("terminal result"); };
        assert!(Path::new(&terminal_thread.workspace.path).is_dir());
        // A live shell retains its cwd even without active input.
        sweep(&f, crate::reactor::now_ms() + 9 * 86_400_000).await;
        assert!(Path::new(&terminal_thread.workspace.path).is_dir());
        f.runtime.terminals.close(&opened.terminal_id).unwrap();
        f.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn automatic_cleanup_retains_locks_but_discards_deleted_files() {
        let f = fixture().await;
        policy(&f, StorageCleanup { worktree_on_delete: true, ..Default::default() }).await;
        for kind in ["locked"] {
            let thread = deleted(&f).await;
            let path = Path::new(&thread.workspace.path);
            match kind {
                "locked" => { git(Path::new(&f.project.path), &["worktree", "lock", &thread.workspace.path]); },
                _ => unreachable!(),
            }
            sweep(&f, crate::reactor::now_ms()).await;
            assert!(path.is_dir(), "{kind} must survive");
        }
        let dependencies = deleted(&f).await;
        let install = Path::new(&dependencies.workspace.path).join("node_modules/pkg");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join("reproducible.js"), "dependency").unwrap();
        sweep(&f, crate::reactor::now_ms()).await;
        assert!(!Path::new(&dependencies.workspace.path).exists());
        let artifacts = deleted(&f).await;
        let path = Path::new(&artifacts.workspace.path);
        std::fs::create_dir_all(path.join("target/debug")).unwrap();
        std::fs::write(path.join("target/debug/build-output"), "compiled output").unwrap();
        std::fs::write(path.join(".env"), "ignored local data").unwrap();
        std::fs::write(path.join(".gitignore"), "modified tracked file").unwrap();
        std::fs::write(path.join("notes"), "untracked local file").unwrap();
        sweep(&f, crate::reactor::now_ms()).await;
        assert!(!path.exists(), "deleted worktrees discard ignored output and local files");
    }

    #[tokio::test]
    async fn automatic_cleanup_protects_shared_paths_project_roots_and_live_idle_processes() {
        let f = fixture().await;
        policy(&f, StorageCleanup { worktree_after_days: Some(1), worktree_on_delete: true, ..Default::default() }).await;
        let shared = ThreadId::generate();
        f.runtime.core().apply(Some(&shared), &noli_core::CommandId::generate(), vec![DecidedEvent::ThreadCreated {
            project_id: Some(ProjectId::new(&f.project.id)), title: "shared".into(), workspace: f.thread.workspace.clone(), settings: settings(),
        }], vec![]).unwrap();
        sweep(&f, crate::reactor::now_ms() + 2 * 86_400_000).await;
        assert!(Path::new(&f.thread.workspace.path).is_dir());
        let root = deleted(&f).await;
        let registered = Box::pin(f.runtime.add_local_project(&root.workspace.path, false, settings())).await.unwrap();
        sweep(&f, crate::reactor::now_ms() + 2 * 86_400_000).await;
        assert!(Path::new(&registered.project.path).is_dir());
        let live = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap();
        Box::pin(f.runtime.send(&live.id, "hello".into(), vec![], ui::PromptDelivery::Prompt)).await.unwrap();
        sweep(&f, crate::reactor::now_ms() + 2 * 86_400_000).await;
        assert!(Path::new(&live.workspace.path).is_dir());
        f.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn unchanged_requires_fresh_default_ref_and_ancestor_not_just_same_tree() {
        let f = fixture().await;
        let remote = f.dir.path().join("remote.git");
        git(f.dir.path(), &["init", "--bare", "-b", "main", remote.to_str().unwrap()]);
        git(Path::new(&f.project.path), &["remote", "add", "origin", remote.to_str().unwrap()]);
        git(Path::new(&f.project.path), &["push", "origin", "main"]);
        policy(&f, StorageCleanup { worktree_unchanged: true, ..Default::default() }).await;
        let divergent = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap();
        git(Path::new(&divergent.workspace.path), &["commit", "--allow-empty", "-m", "unpublished history"]);
        // Seed a false/stale remote tracking ref: only a fresh fetch is proof.
        let false_tip = git(Path::new(&divergent.workspace.path), &["rev-parse", "HEAD"]);
        git(Path::new(&f.project.path), &["update-ref", "refs/remotes/origin/main", &false_tip]);
        sweep(&f, crate::reactor::now_ms()).await;
        assert!(!Path::new(&f.thread.workspace.path).exists(), "integrated clean branch removed");
        assert!(Path::new(&divergent.workspace.path).is_dir(), "same files with unintegrated history retained");
        git(Path::new(&f.project.path), &["remote", "set-url", "origin", f.dir.path().join("missing-remote").to_str().unwrap()]);
        let offline = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap();
        sweep(&f, crate::reactor::now_ms()).await;
        assert!(Path::new(&offline.workspace.path).is_dir(), "unrefreshable remote retained");
    }

    #[tokio::test]
    async fn restoration_refuses_missing_branch_stale_registration_and_symlink_identity() {
        let f = fixture().await;
        let path = Path::new(&f.thread.workspace.path);
        git(Path::new(&f.project.path), &["worktree", "remove", &f.thread.workspace.path]);
        let branch = f.thread.workspace.branch.as_deref().unwrap();
        git(Path::new(&f.project.path), &["branch", "-D", branch]);
        assert!(f.runtime.restore_workspace(&f.thread).await.is_err());
        assert!(!path.exists());
        git(Path::new(&f.project.path), &["branch", branch, "main"]);
        f.runtime.restore_workspace(&f.thread).await.unwrap();
        let moved = f.dir.path().join("preserved");
        std::fs::rename(path, &moved).unwrap();
        assert!(f.runtime.restore_workspace(&f.thread).await.is_err(), "registered missing tree must not be forced");
        #[cfg(unix)] {
            std::os::unix::fs::symlink(&moved, path).unwrap();
            assert!(f.runtime.restore_workspace(&f.thread).await.is_err());
            assert!(moved.is_dir());
        }
    }

    fn planned_attempt(project: &str) -> ui::TaskAttempt {
        let repository = ui::ForgeRepositoryRef { origin: ui::ForgeOriginId("https://github.com".into()),
            id: ui::StableRepositoryId::Github { repository_id: "17".into(), node_id: "R_17".into() } };
        let context = ui::ForgeCacheContext { repository: repository.clone(), account: ui::ForgeAccountId("019a5f00-0000-7000-8000-000000000001".into()),
            authorization_generation: 1, binding_generation: Some(1), origin_revision: 1, ca_policy: None };
        let issue = ui::ForgeResourceHandle { origin: repository.origin, account: context.account.clone(), repository: repository.id,
            kind: ui::ForgeResourceKind::Issue, web_url: "https://github.com/team/repo/issues/1".into(),
            resource: ui::ForgeResourceId::Github { id: "1".into(), node_id: Some("I_1".into()), number: Some("1".into()) } };
        let id = ui::TaskAttemptId(uuid::Uuid::new_v4().to_string());
        ui::TaskAttempt {
            role: ui::TaskAttemptRole::Writer,
            association: ui::TaskAssociation { attempt_id: id.clone(), issue: issue.clone(),
                provenance: ui::TaskIssueProvenance { issue, context, snapshot_revision: "fixture".into(), fetched_ms: 1 },
                machine_id: "test".into(), project_id: project.into(), thread_id: format!("thread-{}", id.as_str()), workspace: None },
            phase: ui::TaskSagaPhase::Reserved, revision: 0, base: "refs/heads/main".into(), base_oid: "a".repeat(40),
            branch: format!("noli/{}", id.as_str()), workspace_path: format!("/planned/{}", id.as_str()),
            branch_created: false, worktree_created: false, thread_created: false, seed_created: false, watcher_id: None,
            settings: settings(), created_ms: 1, updated_ms: 1, blocked_reason: None,
        }
    }

    #[tokio::test]
    async fn dispatcher_admission_counts_a_worktree_restored_after_occupancy_was_observed() {
        let f = fixture().await;
        let project = f.project.id.as_str();
        let core = f.runtime.core();
        git(Path::new(&f.project.path), &["worktree", "remove", &f.thread.workspace.path]);
        let reserve = |fence: &crate::task_dispatcher::WorkspaceFence, maximum: u32| {
            let candidate = planned_attempt(project);
            let result = core.task_attempt_reserve(&candidate, |tx, _| f.runtime.task_dispatcher_workspace_fence(tx, project, fence, maximum));
            let stored = core.task_attempt(&candidate.association.attempt_id).unwrap();
            assert_eq!(stored.is_some(), result.is_ok(), "a refused reservation rolls back its planned workspace");
            result
        };
        // The missing worktree is free, so its project has room for one planned workspace.
        let missing = f.runtime.task_dispatcher_observe_workspaces(project, false).await.unwrap();
        let free = core.task_dispatcher_workspace_count(project, &missing.presence).unwrap();
        let maximum = free + 1;
        // Start pauses after observing occupancy; the thread's worktree is restored meanwhile.
        f.runtime.restore_workspace(&f.thread).await.unwrap();
        assert!(Path::new(&f.thread.workspace.path).is_dir());
        // The stale observation alone would count `maximum` workspaces and admit.
        assert!(matches!(reserve(&missing, maximum), Err(noli_core::CoreError::Conflict { code: crate::task_dispatcher::WORKSPACES_RESTORED, .. })));
        // Observed again, the restored worktree and the planned one exceed the limit.
        let fresh = f.runtime.task_dispatcher_observe_workspaces(project, false).await.unwrap();
        assert!(matches!(reserve(&fresh, maximum), Err(noli_core::CoreError::InvalidInput(_))));
        assert!(reserve(&fresh, maximum + 1).is_ok());
        // A recreation in flight while occupancy is observed leaves no absent path trusted.
        git(Path::new(&f.project.path), &["worktree", "remove", &f.thread.workspace.path]);
        let restoring = f.runtime.storage_cleanup.restorations.begin();
        let observed = f.runtime.task_dispatcher_observe_workspaces(project, false).await.unwrap();
        drop(restoring);
        assert!(!observed.presence.has_absent());
        assert_eq!(core.task_dispatcher_workspace_count(project, &observed.presence).unwrap(), free + 2, "the missing worktree and the reserved attempt");
    }

    #[tokio::test]
    async fn cleanup_rechecks_owner_publication_and_does_not_wait_for_busy_action() {
        let f = fixture().await;
        let thread = deleted(&f).await;
        policy(&f, StorageCleanup { worktree_on_delete: true, ..Default::default() }).await;
        let gate = f.runtime.projects_gate.lock().await;
        let runtime = f.runtime.clone();
        let cleaning = tokio::spawn(async move { runtime.cleanup_worktrees(crate::reactor::now_ms()).await });
        tokio::task::yield_now().await;
        assert!(!cleaning.is_finished());
        f.runtime.core().apply(None, &noli_core::CommandId::generate(), vec![DecidedEvent::ProjectAdded {
            project_id: ProjectId::generate(), name: "new owner".into(), path: thread.workspace.path.clone(), is_git: true, default_branch: Some("main".into()),
        }], vec![]).unwrap();
        drop(gate);
        cleaning.await.unwrap().unwrap();
        assert!(Path::new(&thread.workspace.path).is_dir());
        let another = deleted(&f).await;
        let supervisor = f.runtime.supervisor(&another.id);
        let _action = supervisor.action.lock().await;
        sweep(&f, crate::reactor::now_ms()).await;
        assert!(Path::new(&another.workspace.path).is_dir());
    }

    /// `terminal.open` checks the worktree first without the action lock, so
    /// its final check under `terminal_gate` must see what happened since: a
    /// cleanup claim (inserted under that gate, as cleanup does) and a
    /// recreation still populating the directory under its restoration owner.
    #[tokio::test]
    async fn terminal_open_rechecks_cleanup_claims_and_population_under_the_gate() {
        let f = fixture().await;
        let thread = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap();
        let open = || {
            let runtime = f.runtime.clone();
            let id = thread.id.clone();
            tokio::spawn(async move { runtime.execute(ui::UiCommand::TerminalOpen { thread_id: id, cols: 80, rows: 24, shell_integration: true }).await })
        };
        // Past its first check, waiting for the gate, when cleanup claims the path.
        let gate = f.runtime.terminal_gate.lock().await;
        let opening = open();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let claimed = resolved_location(Path::new(&thread.workspace.path)).unwrap();
        assert!(f.runtime.storage_cleanup.removing.lock().insert(claimed.clone()));
        drop(gate);
        let refused = tokio::time::timeout(Duration::from_secs(10), opening).await.unwrap().unwrap().unwrap_err();
        assert_eq!(refused.to_ui("test").code, "worktree_cleaning", "a claimed worktree gets no shell");
        f.runtime.storage_cleanup.removing.lock().remove(&claimed);

        // A restoration owns this worktree while its checkout is still being populated.
        let supervisor = f.runtime.supervisor(&thread.id);
        let gate = f.runtime.terminal_gate.lock().await;
        let opening = open();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let population = supervisor.prepare_workspace().await.unwrap();
        let marker = workspace::population_marker(&thread.workspace.path);
        std::fs::write(&marker, "").unwrap();
        drop(gate);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!opening.is_finished(), "a partially populated worktree waits for its population");
        std::fs::remove_file(&marker).unwrap();
        drop(population);
        let ui::UiCommandResult::TerminalOpen(opened) = tokio::time::timeout(Duration::from_secs(10), opening).await.unwrap().unwrap().unwrap()
            else { panic!("terminal result") };
        f.runtime.terminals.close(&opened.terminal_id).unwrap();
    }

    #[tokio::test]
    async fn cold_launch_and_terminal_join_one_restoration_during_worktree_creation() {
        let f = fixture().await;
        let thread = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap();
        git(Path::new(&f.project.path), &["worktree", "remove", "--", &thread.workspace.path]);
        let held = workspace::git_hold::hold(Path::new(&f.project.path), &["add"]);
        let runtime = f.runtime.clone();
        let id = thread.id.clone();
        let launch = tokio::spawn(async move {
            let accepted = runtime.send(&id, "restore for a real prompt".into(), vec![], ui::PromptDelivery::Prompt).await?;
            runtime.wait_accepted_effects(&id).await?;
            Ok::<_, Failure>(accepted)
        });
        held.entered("add").await;
        let marker = workspace::population_marker(&thread.workspace.path);
        assert!(marker.exists(), "the durable fence must precede Git creation");
        let runtime = f.runtime.clone();
        let id = thread.id.clone();
        let mut terminal = tokio::spawn(async move {
            runtime.execute(ui::UiCommand::TerminalOpen { thread_id: id, cols: 80, rows: 24, shell_integration: true }).await
        });
        assert!(tokio::time::timeout(Duration::from_millis(200), &mut terminal).await.is_err(),
            "terminal waits for active population instead of reporting interrupted restoration");
        tokio::time::timeout(Duration::from_secs(2), async {
            let supervisor = f.runtime.supervisor(&thread.id);
            let _action = supervisor.action.lock().await;
            let _terminal = f.runtime.terminal_gate.lock().await;
            let _projects = f.runtime.projects_gate.lock().await;
        }).await.expect("Git restoration must not retain action or global gates");
        held.release("add");
        let accepted = tokio::time::timeout(Duration::from_secs(20), launch).await.unwrap().unwrap().unwrap();
        let item = f.runtime.core().timeline_item(&ThreadId::new(&thread.id), &format!("turn:{}", accepted.turn_id)).unwrap().unwrap();
        assert!(matches!(item.body, ui::TimelineBody::Prompt { state: ui::PromptState::Sent, .. }));
        let ui::UiCommandResult::TerminalOpen(opened) = tokio::time::timeout(Duration::from_secs(20), terminal).await.unwrap().unwrap().unwrap()
            else { panic!("terminal result") };
        f.runtime.terminals.close(&opened.terminal_id).unwrap();
        assert_eq!(held.calls("add"), 1, "launch and terminal must not duplicate Git work");
        assert!(!marker.exists());
        assert!(Path::new(&thread.workspace.path).is_dir());
    }

    #[tokio::test]
    async fn terminal_restoration_releases_action_before_git() {
        let f = fixture().await;
        let thread = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap();
        git(Path::new(&f.project.path), &["worktree", "remove", "--", &thread.workspace.path]);
        let held = workspace::git_hold::hold(Path::new(&f.project.path), &["add"]);
        let supervisor = f.runtime.supervisor(&thread.id);
        let action = supervisor.action.lock().await;
        let runtime = f.runtime.clone();
        let id = thread.id.clone();
        let mut terminal = tokio::spawn(async move {
            runtime.execute(ui::UiCommand::TerminalOpen { thread_id: id, cols: 80, rows: 24, shell_integration: true }).await
        });
        assert!(tokio::time::timeout(Duration::from_millis(200), &mut terminal).await.is_err());
        assert!(!Path::new(&thread.workspace.path).exists(), "restoration waits for the earlier mutation");
        drop(action);
        held.entered("add").await;
        tokio::time::timeout(Duration::from_secs(2), async {
            let _action = supervisor.action.lock().await;
            let _terminal = f.runtime.terminal_gate.lock().await;
            let _projects = f.runtime.projects_gate.lock().await;
        }).await.expect("terminal restoration releases action and global gates before Git");
        held.release("add");
        let ui::UiCommandResult::TerminalOpen(opened) = tokio::time::timeout(Duration::from_secs(20), terminal).await.unwrap().unwrap().unwrap()
            else { panic!("terminal result") };
        assert!(f.runtime.worktree_ready(&thread).unwrap());
        assert_eq!(held.calls("add"), 1);
        f.runtime.terminals.close(&opened.terminal_id).unwrap();
    }

    #[tokio::test]
    async fn project_adoption_is_refused_while_cleanup_removes_the_worktree() {
        let f = fixture().await;
        let thread = deleted(&f).await;
        policy(&f, StorageCleanup { worktree_on_delete: true, ..Default::default() }).await;
        let held = workspace::git_hold::hold(Path::new(&f.project.path), &["remove"]);
        let runtime = f.runtime.clone();
        let sweeping = tokio::spawn(async move { runtime.cleanup_worktrees(crate::reactor::now_ms()).await });
        held.entered("remove").await;
        let nested = format!("{}/nested", thread.workspace.path);
        for (path, create) in [(thread.workspace.path.as_str(), false), (nested.as_str(), true)] {
            let refused = Box::pin(f.runtime.add_local_project(path, create, settings())).await.unwrap_err();
            assert_eq!(refused.to_ui("test").code, "worktree_cleaning", "{path}");
        }
        // Git URL and native forge clones share the same gated publication.
        let refused = Box::pin(crate::sources::add_project(&f.runtime, ui::ProjectSource::GitUrl {
            url: "https://example.invalid/team/repo.git".into(), destination: format!("{}/clone", thread.workspace.path) }, settings())).await.unwrap_err();
        assert_eq!(refused.to_ui("test").code, "worktree_cleaning", "clone into a claimed worktree");
        assert!(!Path::new(&nested).exists(), "nothing is created inside a claimed worktree");
        held.release("remove");
        sweeping.await.unwrap().unwrap();
        assert!(!Path::new(&thread.workspace.path).exists());
        assert!(f.runtime.core().list_projects().unwrap().iter().all(|project| !project.path.starts_with(&thread.workspace.path)));
    }

    async fn merge_sweep(f: &Fixture, provider: &crate::runtime::settlement_smoke_tests::NativeProvider, thread: &ThreadSummary, merged: bool) -> usize {
        let calls = || std::fs::read_to_string(f.dir.path().join("provider-calls")).unwrap_or_default().lines().filter(|line| line.contains("/merge_requests?")).count();
        let before = calls();
        let review = serde_json::json!({"iid":1,"title":"Cleanup proof","web_url":format!("{}/test/repo/-/merge_requests/1",provider.origin.web_base),
            "state":if merged {"merged"} else {"opened"},"source_branch":thread.workspace.branch,"target_branch":"main","source_project_id":7,"target_project_id":7,
            "merged_at":if merged {Some("2026-10-01T03:43:57Z")} else {None},"closed_at":null,"draft":false});
        std::fs::write(f.dir.path().join("reviews.json"), serde_json::to_vec(&vec![review]).unwrap()).unwrap();
        let registered = parse_registered(&checked(&f.runtime, &f.project.path, &["worktree", "list", "--porcelain", "-z"]).await.unwrap()).unwrap();
        let item = registered.iter().find(|item| item.path == thread.workspace.path).unwrap();
        Box::pin(f.runtime.cleanup_registered(&f.project, item, crate::reactor::now_ms(), false, &mut IntegrationBases::new())).await.unwrap();
        calls() - before
    }

    #[tokio::test]
    async fn cleanup_fetches_once_per_sweep_without_holding_gates() {
        let f = fixture().await;
        let remote = f.dir.path().join("remote.git");
        git(f.dir.path(), &["init", "--bare", "-b", "main", remote.to_str().unwrap()]);
        git(Path::new(&f.project.path), &["remote", "add", "origin", remote.to_str().unwrap()]);
        git(Path::new(&f.project.path), &["push", "origin", "main"]);
        policy(&f, StorageCleanup { worktree_unchanged: true, ..Default::default() }).await;
        let second = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap();
        let held = workspace::git_hold::hold(Path::new(&f.project.path), &["fetch", "remove"]);
        let runtime = f.runtime.clone();
        let sweeping = tokio::spawn(async move { runtime.cleanup_worktrees(crate::reactor::now_ms()).await });
        held.entered("fetch").await;
        tokio::time::timeout(Duration::from_secs(2), async {
            let _terminal = f.runtime.terminal_gate.lock().await;
            let _projects = f.runtime.projects_gate.lock().await;
            let _profiles = f.runtime.profile_gate.lock().await;
        }).await.expect("the remote fetch must not hold the terminal, projects or profile gate");
        held.release("fetch");
        // Removal runs under a cleanup claim, not the global gates.
        held.entered("remove").await;
        tokio::time::timeout(Duration::from_secs(2), async {
            let _terminal = f.runtime.terminal_gate.lock().await;
            let _projects = f.runtime.projects_gate.lock().await;
            let _profiles = f.runtime.profile_gate.lock().await;
        }).await.expect("worktree removal must not hold the terminal, projects or profile gate");
        let claimed = [&f.thread, &second].into_iter().find(|thread| f.runtime.storage_cleanup.removing.lock().contains(Path::new(&thread.workspace.path))).unwrap();
        let refused = f.runtime.restore_workspace(claimed).await.unwrap_err();
        assert_eq!(refused.to_ui("test").code, "worktree_cleaning", "launch and terminal open refuse a claimed worktree");
        held.release("remove");
        sweeping.await.unwrap().unwrap();
        assert_eq!(held.calls("fetch"), 1, "one fetch per project per sweep, not one per worktree");
        assert!(!Path::new(&f.thread.workspace.path).exists());
        assert!(!Path::new(&second.workspace.path).exists());
    }

    #[tokio::test]
    async fn merged_cleanup_requires_fresh_merged_pr_and_default_branch_ancestor() {
        let f = fixture().await;
        let remote = f.dir.path().join("remote.git");
        git(f.dir.path(), &["init", "--bare", "-b", "main", remote.to_str().unwrap()]);
        git(Path::new(&f.project.path), &["remote", "add", "origin", remote.to_str().unwrap()]);
        git(Path::new(&f.project.path), &["push", "origin", "main"]);
        let provider = crate::runtime::settlement_smoke_tests::NativeProvider::start(f.dir.path().into(), noli_ui_api::ForgeKind::Gitlab).await;
        let web = format!("{}/test/repo", provider.origin.web_base);
        git(Path::new(&f.project.path), &["config", "noli.remote.origin.webUrl", &web]);
        git(Path::new(&f.project.path), &["config", "noli.remote.origin.provider", "gitlab"]);
        f.runtime.register_forge_ca_policy(provider.pem.as_bytes()).unwrap();
        f.runtime.configure_forge_origin(&provider.origin).unwrap();
        let account = f.runtime.forge_accounts().connect_token(&provider.origin.id, zeroize::Zeroizing::new("cutover-test-token".into()),
            noli_ui_api::ForgeCredentialScope::ThisMachine, &CancellationToken::new()).await.unwrap();
        let mut identity = f.runtime.discover_forge_repository(&f.project.id, &f.project.path).await.unwrap().unwrap();
        let resolved = f.runtime.resolve_forge_identity_for_account(&f.project.id, noli_core::ForgeRemoteDirection::Fetch, &mut identity, &account.id, &CancellationToken::new()).await.unwrap();
        f.runtime.forge_accounts().bind_repository(&resolved.repository, &account.id).unwrap();
        f.runtime.resolve_forge_identity_for_account(&f.project.id, noli_core::ForgeRemoteDirection::Push, &mut identity, &account.id, &CancellationToken::new()).await.unwrap();
        policy(&f, StorageCleanup { worktree_on_merge: true, ..Default::default() }).await;
        assert_eq!(merge_sweep(&f, &provider, &f.thread, false).await, 1);
        assert!(Path::new(&f.thread.workspace.path).is_dir(), "fresh open PR protects checkout");
        assert_eq!(merge_sweep(&f, &provider, &f.thread, true).await, 1);
        assert!(!Path::new(&f.thread.workspace.path).exists(), "fresh merged and integrated branch removed");
        let divergent = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap();
        git(Path::new(&divergent.workspace.path), &["commit", "--allow-empty", "-m", "not integrated"]);
        assert_eq!(merge_sweep(&f, &provider, &divergent, true).await, 0, "ancestor check precedes PR read");
        assert!(Path::new(&divergent.workspace.path).is_dir(), "merged metadata cannot discard unintegrated history");
        let disconnected = Box::pin(f.runtime.create_thread(Some(&f.project.id), None, true, None, settings())).await.unwrap();
        f.runtime.forge_accounts().logout(&account.id).await.unwrap();
        sweep(&f, crate::reactor::now_ms()).await;
        assert!(Path::new(&disconnected.workspace.path).is_dir(), "disconnected native host cannot delete an integrated worktree");
    }

    #[tokio::test]
    async fn serialized_worker_sweeps_at_start_setting_change_delete_and_drains_shutdown() {
        let f = fixture().await;
        let orphan = deleted(&f).await;
        policy(&f, StorageCleanup { worktree_on_delete: true, ..Default::default() }).await;
        f.runtime.start_storage_cleanup();
        f.runtime.start_storage_cleanup();
        tokio::time::timeout(Duration::from_secs(20), async {
            while Path::new(&orphan.workspace.path).exists() { tokio::time::sleep(Duration::from_millis(20)).await; }
        }).await.unwrap();
        let next = deleted(&f).await;
        tokio::time::timeout(Duration::from_secs(20), async {
            while Path::new(&next.workspace.path).exists() { tokio::time::sleep(Duration::from_millis(20)).await; }
        }).await.unwrap();
        policy(&f, StorageCleanup::default()).await;
        let disabled = deleted(&f).await;
        policy(&f, StorageCleanup { worktree_on_delete: true, ..Default::default() }).await;
        tokio::time::timeout(Duration::from_secs(20), async {
            while Path::new(&disabled.workspace.path).exists() { tokio::time::sleep(Duration::from_millis(20)).await; }
        }).await.unwrap();
        f.runtime.stop_storage_cleanup().await;
        assert!(f.runtime.storage_cleanup.task.lock().is_none());
        assert!(f.runtime.storage_cleanup.shutdown.is_cancelled());
    }

    #[test]
    fn ignored_files_allow_only_complete_dependency_directory_records() {
        assert!(reproducible_ignored(b"node_modules/\0packages/web/node_modules/\0"));
        for output in [b".env\0".as_slice(), b"node_modules\0", b"cache/node_modules/data\0", b"node_modules/"] {
            assert!(!reproducible_ignored(output));
        }
    }

    #[test]
    fn porcelain_z_preserves_spaces_and_newlines() {
        let records = parse_registered(b"worktree /tmp/a space\na newline\0HEAD abc\0branch refs/heads/noli/012345abcdef\0locked reason\nwith newline\0\0worktree /tmp/next\0HEAD def\0detached\0\0").unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].path, "/tmp/a space\na newline");
        assert!(records[0].locked);
        assert_eq!(records[1].head, "def");
        assert!(records[1].branch.is_none());
        assert!(parse_registered(b"worktree /tmp/truncated").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn protected_owners_resolve_aliases_and_missing_descendants() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&target, &alias).unwrap();
        let target = std::fs::canonicalize(target).unwrap();
        assert!(protected(&target, &[alias.to_str().unwrap().into()]).unwrap());
        assert!(protected(&target, &[alias.join("missing-child").to_str().unwrap().into()]).unwrap());
        assert!(protected(&target, &["relative-owner".into()]).is_err());
        let dangling = dir.path().join("dangling");
        std::os::unix::fs::symlink(dir.path().join("missing"), &dangling).unwrap();
        assert!(protected(&target, &[dangling.to_str().unwrap().into()]).is_err());
    }
}
