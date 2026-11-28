//! Where projects come from: repository lookups, cloned projects (start,
//! progress, retry, cancel, recovery) and manually linked change requests.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use noli_core::{CommandId, DecidedEvent, ProjectId, ThreadId};
use noli_forge::ForgeError;
use noli_forge::transport::ForgeRequester;
use noli_ui_api as ui;
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use crate::runtime::{Failure, Result, Runtime};
use crate::workspace;

/// Running clones and partial-clone removals, by project id. Each reserves
/// its folder, by canonical identity, until it ends: no project is admitted
/// into a reserved folder.
#[derive(Debug, Default)]
pub struct Clones {
    running: Mutex<HashMap<String, Running>>,
    #[cfg(test)]
    pub(crate) hooks: TestHooks,
}

#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct TestHooks {
    /// Forge additions authorized so far, counted before `projects_gate`.
    pub authorized: std::sync::atomic::AtomicU64,
    /// When set, cancelled-clone removals wait for one permit each.
    pub removal: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    /// Cancelled-clone cleanup passes that resolved their identities and are
    /// about to take `projects_gate`.
    pub cleanup_resolved: std::sync::atomic::AtomicU64,
}

#[derive(Debug)]
struct Running {
    cancel: CancellationToken,
    folder: String,
}

impl Clones {
    /// A clone or a cancelled clone's removal owns this folder. `folder` is a
    /// [`folder_identity`], resolved before taking `projects_gate`; this only
    /// compares in memory (PERFORMANCE.md section 3).
    pub(crate) fn reserves(&self, folder: &str) -> bool {
        self.running.lock().values().any(|running| running.folder == folder)
    }
    /// Reserves `folder`, a [`folder_identity`] resolved by the caller.
    fn reserve(&self, project: &ProjectId, folder: String, cancel: CancellationToken) {
        self.running.lock().insert(project.to_string(), Running { cancel, folder });
    }
}

/// A folder's identity for reservations and ownership: its longest existing
/// ancestor, canonicalized as project folders are, plus the remaining
/// components normalized, so it is stable while missing parents are created.
/// Filesystem work: call it on the blocking pool ([`resolve_folder`]),
/// never under `projects_gate`.
pub(crate) fn folder_identity(path: &str) -> String {
    #[cfg(test)] let hold = identity_hold::reached(path);
    let components = Path::new(path).components().collect::<Vec<_>>();
    let (mut identity, rest) = (0..=components.len()).rev().find_map(|existing| {
        let prefix = components[..existing].iter().collect::<PathBuf>();
        workspace::canonical_path(&prefix).ok().map(|canonical| (canonical, &components[existing..]))
    }).unwrap_or_else(|| (PathBuf::new(), &components[..]));
    for component in rest {
        match component {
            Component::ParentDir => { identity.pop(); }
            Component::CurDir => {}
            other => identity.push(other),
        }
    }
    #[cfg(test)] if let Some(hold) = hold { hold.resolved.notify_one(); }
    identity.to_string_lossy().into_owned()
}

/// [`folder_identity`] on the blocking pool.
pub(crate) async fn resolve_folder(path: &str) -> Result<String> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || folder_identity(&path)).await
        .map_err(|_| Failure::internal("clone.destination", "The folder identity could not be resolved."))
}

/// Every project's folder identity by path, resolved on the blocking pool so
/// [`owned_by_project`] can compare them under `projects_gate`.
async fn resolve_project_folders(runtime: &Runtime) -> Result<HashMap<String, String>> {
    let paths = runtime.core().list_projects()?.into_iter().map(|project| project.path).collect::<Vec<_>>();
    tokio::task::spawn_blocking(move || paths.into_iter().map(|path| { let folder = folder_identity(&path); (path, folder) }).collect())
        .await.map_err(|_| Failure::internal("clone.cleanup_identity", "Project folders could not be resolved."))
}

/// Whether a project owns `folder`, by the same identity as reservations.
/// Compares in memory under `projects_gate`; `None` when a project was added
/// after `resolved` was taken, so the caller resolves again.
fn owned_by_project(runtime: &Runtime, folder: &str, resolved: &HashMap<String, String>) -> Result<Option<bool>> {
    let mut owned = false;
    for project in runtime.core().list_projects()? {
        let Some(identity) = resolved.get(&project.path) else { return Ok(None); };
        owned |= identity == folder;
    }
    Ok(Some(owned))
}

/// Test hook: holds the first [`folder_identity`] or
/// [`crate::worktrees::resolved_location`] of a path, standing in for a slow
/// or networked filesystem.
#[cfg(test)]
pub(crate) mod identity_hold {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, LazyLock};

    /// How long a hold lasts at most. An OS-thread watchdog, not a Tokio
    /// timer, releases it: a regression that blocks an async worker on the
    /// hold (under a gate) then fails the test instead of hanging it.
    const WATCHDOG: std::time::Duration = std::time::Duration::from_secs(60);

    #[derive(Default)]
    pub(crate) struct Hold {
        entered: tokio::sync::Notify,
        pub(super) resolved: tokio::sync::Notify,
        held: parking_lot::Mutex<bool>,
        released: parking_lot::Condvar,
        expired: AtomicBool,
    }
    impl Hold {
        fn release(&self) { *self.held.lock() = false; self.released.notify_all(); }
    }
    static HOLDS: LazyLock<parking_lot::Mutex<HashMap<String, Arc<Hold>>>> = LazyLock::new(Default::default);

    /// Unregisters and releases on drop, so no blocking job outlives a failed test.
    pub(crate) struct Registration { path: String, hold: Arc<Hold>, watchdog: Option<std::sync::mpsc::Sender<()>> }
    impl Registration {
        pub(crate) async fn entered(&self) {
            tokio::time::timeout(std::time::Duration::from_secs(20), self.hold.entered.notified()).await
                .expect("the folder identity was never resolved");
        }
        /// Waits until the held resolution has computed its identity.
        pub(crate) async fn resolved(&self) {
            tokio::time::timeout(std::time::Duration::from_secs(20), self.hold.resolved.notified()).await
                .expect("the held folder identity never finished");
        }
        pub(crate) fn release(&self) { self.hold.release(); }
        /// The watchdog had to release the hold: something waited on it.
        pub(crate) fn expired(&self) -> bool { self.hold.expired.load(Ordering::SeqCst) }
    }
    impl Drop for Registration {
        fn drop(&mut self) {
            self.release();
            drop(self.watchdog.take());
            let mut holds = HOLDS.lock();
            if holds.get(&self.path).is_some_and(|hold| Arc::ptr_eq(hold, &self.hold)) { holds.remove(&self.path); }
        }
    }

    pub(crate) fn hold(path: &str) -> Registration {
        let hold = Arc::new(Hold { held: parking_lot::Mutex::new(true), ..Hold::default() });
        HOLDS.lock().insert(path.into(), hold.clone());
        let (watchdog, stop) = std::sync::mpsc::channel::<()>();
        let watched = hold.clone();
        std::thread::spawn(move || {
            // Dropping the registration disconnects the channel.
            if stop.recv_timeout(WATCHDOG) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) && *watched.held.lock() {
                watched.expired.store(true, Ordering::SeqCst);
                watched.release();
            }
        });
        Registration { path: path.into(), hold, watchdog: Some(watchdog) }
    }

    pub(crate) fn reached(path: &str) -> Option<Arc<Hold>> {
        let hold = HOLDS.lock().remove(path)?;
        hold.entered.notify_one();
        let mut held = hold.held.lock();
        while *held { hold.released.wait(&mut held); }
        drop(held);
        Some(hold)
    }
}

fn reserved() -> Failure {
    Failure::conflict("project_exists", "A clone or cancelled clone still owns that folder.")
}

impl Failure {
    pub(crate) fn forge(e: ForgeError) -> Self {
        let class = match e {
            ForgeError::Input(_) | ForgeError::NotFound(_) => ui::ErrorClass::Input,
            ForgeError::Auth(_) => ui::ErrorClass::Capability,
            ForgeError::PermissionDenied(_) => ui::ErrorClass::Auth,
            ForgeError::Unsupported(_) => ui::ErrorClass::Capability,
            ForgeError::Conflict(_) | ForgeError::UnknownOutcome(_) => ui::ErrorClass::Conflict,
            ForgeError::MergeState(_) => ui::ErrorClass::Conflict,
            ForgeError::RateLimited { message, retry_after_ms } => return Self::ForgeRateLimited { message, retry_after_ms },
            ForgeError::Failed(_) => ui::ErrorClass::Transport,
            ForgeError::Unavailable(_) => ui::ErrorClass::Unavailable,
            ForgeError::Cancelled(_) => ui::ErrorClass::Conflict,
        };
        Self::other(class, e.code(), e.to_string())
    }
}

pub(crate) async fn lookup(runtime: &Runtime, origin: &ui::ForgeOriginId, account: &ui::ForgeAccountId, repository: &str) -> Result<ui::RepositoryInfo> {
    let configured = runtime.core().forge_origin(origin)?.ok_or_else(|| Failure::input("forge_origin_missing", "Configure the forge origin first."))?;
    let path = if repository.contains("://") {
        noli_forge::origins::repository_path(&configured, repository.trim()).map_err(Failure::forge)?
    } else { repository.trim().trim_matches('/').to_owned() };
    lookup_selected(runtime, origin, account, &noli_forge::origins::RepositorySelector::Path(path)).await.map(|(info, _)| info)
}

async fn lookup_selected(runtime: &Runtime, origin: &ui::ForgeOriginId, account: &ui::ForgeAccountId, selector: &noli_forge::origins::RepositorySelector) -> Result<(ui::RepositoryInfo, crate::forge_accounts::AuthorizedForgeClient)> {
    let client = runtime.forge_accounts().client_for_origin(origin, account).await.map_err(Failure::forge)?;
    let cancel = CancellationToken::new();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let found = match noli_forge::lookup(&client, selector, &cancel).await {
        Ok(found) => found,
        Err(error) => return Err(Failure::forge(client.explain_repository_not_found(error, selector, &cancel).await)),
    };
    client.ensure_current().await.map_err(Failure::forge)?;
    runtime.core().put_forge_repository(&found.resolved.repository, found.resolved.upstream.as_ref(), client.origin().revision)?;
    client.ensure_current().await.map_err(Failure::forge)?;
    let repository = found.resolved.repository;
    let info = ui::RepositoryInfo {
        forge: client.origin().provider, host: client.origin().web_base.clone(),
        name_with_owner: repository.path, web_url: repository.web_url,
        https_url: found.https_url, ssh_url: found.ssh_url, default_branch: repository.default_branch,
        repository: repository.repository, actor: client.acting_identity(),
    };
    Ok((info, client))
}

/// The home folder and whether it has `~/Developer`. The folder check runs
/// on the blocking pool.
async fn home_folder() -> Result<(PathBuf, bool)> {
    let home = crate::paths::home_dir()
        .filter(|home| home.is_absolute())
        .ok_or_else(|| Failure::input("no_home", "Choose a destination folder."))?;
    let has_developer = tokio::fs::metadata(home.join("Developer")).await.is_ok_and(|found| found.is_dir());
    Ok((home, has_developer))
}

/// Expands a leading `~` (alone, or before a separator) against the home
/// folder; the rest stays under it ([`crate::paths::under_home`]).
fn expand(path: &str, home: &Path) -> PathBuf {
    match path.strip_prefix('~') {
        Some("") => home.to_owned(),
        Some(rest) if rest.starts_with(std::path::is_separator) => crate::paths::under_home(home, &rest[1..]),
        _ => PathBuf::from(path),
    }
}

/// Resolves where a clone goes, as an absolute path. An empty destination
/// means the project folder from settings, else `~/Developer` if it exists,
/// else the home folder, plus `name`. Whether the folder is free is checked
/// by the clone itself. Windows takes drive and share paths (`D:\src\x`).
async fn resolve_destination(runtime: &Runtime, destination: &str, name: &str) -> Result<String> {
    let (home, has_developer) = home_folder().await?;
    let destination = if destination.trim().is_empty() {
        let (settings, _) = runtime.core().settings()?;
        let parent = match settings.project_base_dir.as_deref() {
            Some(dir) => expand(dir, &home),
            None if has_developer => home.join("Developer"),
            None => home,
        };
        parent.join(name)
    } else {
        expand(destination.trim(), &home)
    };
    // `Path` drops a trailing `.`, so the last name is checked as typed.
    let text = destination.to_str().ok_or_else(|| Failure::input("invalid_path", "The destination is not valid UTF-8."))?;
    let leaf = text.trim_end_matches(std::path::is_separator).rsplit(std::path::is_separator).next().unwrap_or_default();
    if !destination.is_absolute() || destination.parent().is_none() || leaf.is_empty() || leaf == "." || leaf == ".." {
        return Err(Failure::input(
            "invalid_path",
            "Choose an absolute destination folder.",
        ));
    }
    if destination.components().any(|part| part == Component::ParentDir) {
        return Err(Failure::input(
            "invalid_path",
            "The destination can't contain `..`.",
        ));
    }
    Ok(text.trim_end_matches(std::path::is_separator).to_owned())
}

pub(crate) async fn add_project(
    runtime: &Arc<Runtime>,
    source: ui::ProjectSource,
    settings: ui::ThreadSettings,
) -> Result<ui::ProjectAdded> {
    let settings = runtime.initial_settings(settings)?;
    let (url, destination, name, actor) = match source {
        ui::ProjectSource::LocalFolder { path, create } => {
            return runtime.add_local_project(&path, create, settings).await;
        }
        ui::ProjectSource::GitUrl { url, destination } => {
            let url = url.trim().to_owned();
            let name = noli_forge::clone_directory_name(&url).ok_or_else(|| {
                Failure::input(
                    "invalid_url",
                    "Enter a Git URL (https, ssh or user@host:path).",
                )
            })?;
            (url, destination, name, None)
        }
        ui::ProjectSource::Forge {
            repository,
            account,
            protocol,
            destination,
        } => {
            let (info, client) = lookup_selected(runtime, &repository.origin, &account, &noli_forge::origins::RepositorySelector::Stable(repository.id.clone())).await?;
            let url = match protocol {
                ui::CloneProtocol::Ssh => info.ssh_url.clone(),
                ui::CloneProtocol::Https => info.https_url.clone(),
            }
            .ok_or_else(|| {
                Failure::input(
                    "no_clone_url",
                    "The provider has no clone URL for that protocol.",
                )
            })?;
            let name = info
                .name_with_owner
                .rsplit('/')
                .next()
                .unwrap_or(&info.name_with_owner)
                .to_owned();
            (url, destination, name, Some((info.repository, client)))
        }
    };
    let path = resolve_destination(runtime, &destination, &name).await?;
    let project_exists = || Failure::conflict("project_exists", "A project already uses that folder.");
    if runtime.core().project_by_path(&path)?.is_some() { return Err(project_exists()); }
    let native_binding = if let Some((repository, client)) = actor {
        let locator = noli_forge::parse_remote_url(&url).ok_or_else(|| Failure::input("invalid_url", "The provider returned an invalid clone URL."))?.key();
        client.ensure_current().await.map_err(Failure::forge)?;
        Some((repository, locator, client))
    } else { None };
    // Filesystem identity (symlinks, `/var` → `/private/var`) is resolved
    // before the gate; the gate only compares it with reservations and
    // local-add claims (PERFORMANCE.md section 3). From then on the resolved
    // folder, not `path`, is the clone's folder: it is reserved, published as
    // the project's path and cloned into, so retargeting a symlink in `path`
    // later cannot redirect any of that to a folder this check never saw.
    let folder = resolve_folder(&path).await?;
    #[cfg(test)]
    runtime.clones.hooks.authorized.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let project_id = ProjectId::generate();
    let cancel = CancellationToken::new();
    let mut reservation = Reservation::new(&runtime.clones, &project_id);
    let _gate = runtime.projects_gate.lock().await;
    runtime.ensure_not_cleaning(Some(Path::new(&folder)))?;
    if runtime.core().project_by_path(&path)?.is_some() || runtime.core().project_by_path(&folder)?.is_some() { return Err(project_exists()); }
    if runtime.clones.reserves(&folder) { return Err(reserved()); }
    // A local add holding this folder (under any spelling) publishes its
    // project after Git work.
    runtime.ensure_unclaimed_folder(std::path::Path::new(&folder))?;
    let native_binding = match native_binding {
        Some((repository, locator, client)) => {
            // The authorization may have changed while this waited for the
            // gate: binding checks only that the account is ready, so recheck
            // this client's generation, user, scopes and origin (in memory).
            client.ensure_current().await.map_err(Failure::forge)?;
            runtime.forge_accounts().bind_repository(&repository, &client.acting_identity().account).map_err(Failure::forge)?;
            Some((repository, locator))
        }
        None => None,
    };
    reservation.insert(folder.clone(), cancel.clone());
    let leaf = Path::new(&folder).file_name().and_then(|leaf| leaf.to_str()).map_or(name, str::to_owned);
    runtime.core().apply(
        None,
        &CommandId::generate(),
        vec![
            DecidedEvent::ProjectAdded {
                project_id: project_id.clone(),
                name: leaf,
                path: folder.clone(),
                is_git: false,
                default_branch: None,
            },
            DecidedEvent::ProjectCloneStarted {
                project_id: project_id.clone(),
                url: url.clone(),
                settings,
            },
        ],
        Vec::new(),
    )?;
    if let Some((repository, locator_key)) = native_binding {
        for direction in [noli_core::ForgeRemoteDirection::Fetch, noli_core::ForgeRemoteDirection::Push] {
            runtime.core().bind_forge_remote(&noli_core::ForgeRemoteBinding {
                project_id: project_id.clone(), remote: "origin".into(), direction,
                locator_key: locator_key.clone(), origin: repository.origin.clone(), stable: Some(repository.id.clone()),
            })?;
        }
    }
    // The clone task owns the reservation from here.
    reservation.hand_over();
    spawn_clone(runtime, &project_id, url, folder, cancel, false);
    Ok(ui::ProjectAdded {
        project: runtime.core().project(&project_id)?,
        thread: None,
    })
}

fn folder_moved() -> Failure {
    Failure::conflict("folder_changed", "The clone's saved folder path no longer resolves to itself (it goes through a link), so Noli won't clone into it. Cancel the clone to remove the project; Noli leaves that folder on disk. Then add the project again.")
}

/// A reservation this operation inserted and has not yet handed to a clone
/// task. Released on every early return; never removes a reservation it did
/// not insert.
struct Reservation<'a> { clones: &'a Clones, project: &'a ProjectId, held: bool }
impl<'a> Reservation<'a> {
    fn new(clones: &'a Clones, project: &'a ProjectId) -> Self { Self { clones, project, held: false } }
    /// Call under `projects_gate`, after checking the folder is unreserved.
    fn insert(&mut self, folder: String, cancel: CancellationToken) {
        self.clones.reserve(self.project, folder, cancel);
        self.held = true;
    }
    fn hand_over(mut self) { self.held = false; }
}
impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if self.held { self.clones.running.lock().remove(self.project.as_str()); }
    }
}

/// Clones `url` into `folder` (canonical, reserved by the caller with
/// `cancel`) in the background; `clean` first removes a partial clone left
/// by an earlier attempt. Failures land on the project. The task releases
/// the reservation.
fn spawn_clone(runtime: &Arc<Runtime>, project: &ProjectId, url: String, folder: String, cancel: CancellationToken, clean: bool) {
    let runtime = runtime.clone();
    let project = project.clone();
    tokio::spawn(async move {
        let result = run_clone(&runtime, &project, &url, &folder, clean, &cancel).await;
        if let Err(e) = result {
            tracing::warn!(project_id = %project, error = %e, "clone failed");
        }
        release_clone(&runtime, &project, &folder).await;
    });
}

/// Ends a clone task's reservation. Decided under the reservation lock, as
/// cancellation is: a cancel in any phase, even after the clone ended,
/// removes the checkout while its folder stays reserved.
async fn release_clone(runtime: &Runtime, project: &ProjectId, folder: &str) {
    let cancelled = {
        let mut running = runtime.clones.running.lock();
        let cancelled = running.get(project.as_str()).is_some_and(|running| running.cancel.is_cancelled());
        if !cancelled { running.remove(project.as_str()); }
        cancelled
    };
    if cancelled {
        clean_cancelled(runtime, project, folder).await;
        runtime.clones.running.lock().remove(project.as_str());
    }
}

/// Removes a cancelled project's partial clone in the background, keeping
/// its canonical `folder` reserved meanwhile.
fn remove_in_background(runtime: &Arc<Runtime>, project: &ProjectId, folder: String) {
    runtime.clones.reserve(project, folder.clone(), CancellationToken::new());
    let runtime = runtime.clone();
    let project = project.clone();
    tokio::spawn(async move {
        clean_cancelled(&runtime, &project, &folder).await;
        runtime.clones.running.lock().remove(project.as_str());
    });
}

/// Where a cancellation records the folder it still has to remove, so a
/// restart finishes the removal.
fn cleanup_intent(runtime: &Runtime, project: &ProjectId) -> Result<std::path::PathBuf> {
    if project.as_str().is_empty() || !project.as_str().chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(Failure::input("invalid_project", "The project identifier is not a safe file name."));
    }
    Ok(runtime.data_dir.join("clone-cleanup").join(project.as_str()))
}

async fn record_cleanup(runtime: &Runtime, project: &ProjectId, path: &str) -> Result<()> {
    let file = cleanup_intent(runtime, project)?;
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        if let Some(dir) = file.parent() { crate::paths::create_private_dir(dir)?; }
        crate::paths::write_atomic(&file, path.as_bytes(), 0o600)
    })
    .await
    .map_err(|error| Failure::internal("clone.cleanup_task", error.to_string()))?
    .map_err(|error| Failure::internal("clone.cleanup_intent", error.to_string()))
}

async fn forget_cleanup(runtime: &Runtime, project: &ProjectId) {
    let Ok(file) = cleanup_intent(runtime, project) else { return; };
    let removed = tokio::task::spawn_blocking(move || match std::fs::remove_file(&file) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }).await;
    if !matches!(removed, Ok(Ok(()))) {
        tracing::warn!(project_id = %project, "cancelled clone cleanup record could not be removed");
    }
}

/// Attempts and first backoff of a cancelled-clone cleanup decision whose
/// identities kept changing; then the removal is deferred to the next start,
/// which finds its durable record (PERFORMANCE.md section 6).
const CLEANUP_ATTEMPTS: u32 = 5;
const CLEANUP_BACKOFF: std::time::Duration = std::time::Duration::from_millis(100);

/// What cleanup decided for a cancelled clone's folder.
enum Cleanup { Remove(Anchor), Owned, Moved, Gone }

/// A clone's canonical folder pinned for removal: its parent directory is
/// held open, so a parent later replaced by a link cannot redirect the
/// removal. Everything below runs on the blocking pool.
struct Anchor { parent: cap_std::fs::Dir, leaf: std::ffi::OsString }

enum Anchored { Pinned(Anchor), Missing, Moved }

/// Opens `folder`'s parent, then checks that `folder` still resolves to
/// itself and that its parent path names the opened directory (same device
/// and inode). From then on the handle, not the path, locates the folder.
fn anchor(folder: &str) -> std::io::Result<Anchored> {
    use noli_platform::fs::FileId;
    let path = std::path::Path::new(folder);
    let (Some(parent), Some(leaf)) = (path.parent(), path.file_name()) else { return Ok(Anchored::Moved) };
    let dir = match cap_std::fs::Dir::open_ambient_dir(parent, cap_std::ambient_authority()) {
        Ok(dir) => dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Anchored::Missing),
        Err(error) => return Err(error),
    };
    if folder_identity(folder) != folder { return Ok(Anchored::Moved); }
    let pinned = FileId::of(&dir.try_clone()?.into_std_file())?;
    if pinned != FileId::of_path(parent)? {
        return Ok(Anchored::Moved);
    }
    Ok(Anchored::Pinned(Anchor { parent: dir, leaf: leaf.to_owned() }))
}

impl Anchor {
    /// Removes the pinned folder if it is a partial clone: a directory (not
    /// a link) holding `.git`. Nothing is followed: the folder is opened and
    /// removed relative to the pinned parent without following links.
    fn remove_partial_clone(&self) -> std::io::Result<()> {
        use cap_fs_ext::DirExt as _;
        match self.parent.symlink_metadata(&self.leaf) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
            // A link or a file was never a clone.
            Ok(metadata) if !metadata.is_dir() => return Ok(()),
            Ok(_) => {}
        }
        // Closed before the removal: Windows can't remove a directory that is
        // still open without delete sharing.
        let is_clone = self.parent.open_dir_nofollow(&self.leaf)?.metadata(".git").is_ok_and(|metadata| metadata.is_dir());
        if !is_clone { return Ok(()); }
        self.parent.remove_dir_all(&self.leaf)
    }
}

async fn pin(folder: &str) -> Result<Anchored> {
    let folder = folder.to_owned();
    tokio::task::spawn_blocking(move || anchor(&folder)).await
        .map_err(|_| Failure::internal("clone.cleanup_anchor", "The clone folder could not be opened."))?
        .map_err(removal_failed)
}

fn removal_failed(error: std::io::Error) -> Failure {
    Failure::other(ui::ErrorClass::Workspace, "remove_failed", error.to_string())
}

/// Removes a cancelled clone's `folder` (the canonical folder it reserved),
/// unless a project owns it again or it no longer resolves to itself, and
/// then its cleanup record. A failed or deferred removal keeps the record for
/// restart.
pub(crate) async fn clean_cancelled(runtime: &Runtime, project: &ProjectId, folder: &str) {
    #[cfg(test)]
    {
        let gate = runtime.clones.hooks.removal.lock().clone();
        if let Some(gate) = gate { drop(gate.acquire().await); }
    }
    // The folder is reserved, so no admission starts now; the gate waits out
    // one that checked the reservation before it existed. Ownership compares
    // folder identities, not path spellings. A local add's claim also owns
    // the folder: it may be an existing repository being published. Every
    // identity is resolved before the gate; under it, comparison is in memory.
    // A decision to remove holds only if no project's identity changed while
    // the gate was awaited: they are resolved again off the gate. The folder
    // itself is pinned before the gate (its parent held open after checking
    // it still resolves to itself) and removed through that handle, so a
    // path changed later cannot redirect the removal.
    let decided: Result<Option<Cleanup>> = async {
        let mut backoff = CLEANUP_BACKOFF;
        for attempt in 0..CLEANUP_ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(backoff).await;
                backoff *= 2;
            }
            let anchor = match pin(folder).await? {
                Anchored::Pinned(anchor) => anchor,
                Anchored::Missing => return Ok(Some(Cleanup::Gone)),
                Anchored::Moved => return Ok(Some(Cleanup::Moved)),
            };
            let resolved = resolve_project_folders(runtime).await?;
            #[cfg(test)]
            runtime.clones.hooks.cleanup_resolved.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let owned = {
                let _gate = runtime.projects_gate.lock().await;
                if runtime.folder_claimed(std::path::Path::new(folder)) { Some(true) } else { owned_by_project(runtime, folder, &resolved)? }
            };
            match owned {
                // Keeping the folder is safe whatever changed meanwhile.
                Some(true) => return Ok(Some(Cleanup::Owned)),
                Some(false) if resolve_project_folders(runtime).await? == resolved => return Ok(Some(Cleanup::Remove(anchor))),
                // A project added or an identity changed meanwhile: decide again.
                _ => {}
            }
        }
        Ok(None)
    }.await;
    match decided {
        Ok(Some(Cleanup::Owned | Cleanup::Gone)) => {}
        Ok(Some(Cleanup::Moved)) => tracing::warn!(project_id = %project, "cancelled clone folder resolves elsewhere now; it is kept"),
        Ok(Some(Cleanup::Remove(anchor))) => {
            let removed = tokio::task::spawn_blocking(move || anchor.remove_partial_clone()).await;
            if !matches!(removed, Ok(Ok(()))) {
                let error = match removed { Ok(Err(error)) => error.to_string(), _ => "interrupted".to_owned() };
                tracing::warn!(project_id = %project, %error, "cancelled clone folder could not be removed");
                return;
            }
        }
        Ok(None) => {
            tracing::warn!(project_id = %project, "cancelled clone folder kept changing identity; its removal is deferred to the next start");
            return;
        }
        Err(error) => {
            tracing::warn!(project_id = %project, %error, "cancelled clone folder ownership could not be read");
            return;
        }
    }
    forget_cleanup(runtime, project).await;
}

async fn run_clone(
    runtime: &Arc<Runtime>,
    project: &ProjectId,
    url: &str,
    path: &str,
    clean: bool,
    cancel: &CancellationToken,
) -> Result<()> {
    // Once per distinct error, then at most hourly: progress ticks are frequent.
    let mut warned: Option<(String, std::time::Instant)> = None;
    let mut on_progress = |progress: ui::CloneProgress| {
        if let ui::CloneProgress::Running { detail, percent } = progress
            && let Err(e) =
                runtime
                    .core()
                    .record_clone_progress(project, detail.as_deref(), percent)
        {
            let error = e.to_string();
            if warned.as_ref().is_none_or(|(previous, at)| *previous != error || at.elapsed() >= std::time::Duration::from_secs(3600)) {
                tracing::warn!(%error, "clone progress could not be saved");
                warned = Some((error, std::time::Instant::now()));
            }
        }
    };
    let cloned = async {
        // An interrupted attempt leaves a partial checkout behind.
        if clean { remove_partial_clone(path).await?; }
        if cancel.is_cancelled() { return Ok(()); }
        match noli_forge::clone(&runtime.runner(), url, path, &mut on_progress, cancel).await {
            Err(ForgeError::Cancelled(_)) => Ok(()),
            Err(error) => Err(Failure::forge(error)),
            Ok(()) => finish_clone(runtime, project, cancel).await,
        }
    };
    let result = cloned.await;
    // A cancelled clone records nothing: its project is gone, and the task
    // that owns the reservation removes the checkout.
    if cancel.is_cancelled() {
        return Ok(());
    }
    if let Err(error) = &result {
        runtime.core().apply(
            None,
            &CommandId::generate(),
            vec![DecidedEvent::ProjectCloneFailed {
                project_id: project.clone(),
                error: error.to_string(),
            }],
            Vec::new(),
        )?;
    }
    result
}

/// Publishes a finished clone with its first thread. Git discovery and the
/// worktree creation run without global gates: until `ProjectCloneFinished`
/// the project is still cloning, so worktree cleanup skips it, no thread can
/// be created in it, and only cancellation can remove it. Cancellation and
/// publication are ordered by `projects_gate`, held only for the final
/// check and the commit.
async fn finish_clone(runtime: &Arc<Runtime>, project_id: &ProjectId, cancel: &CancellationToken) -> Result<()> {
    let core = runtime.core();
    let cancelled = || Failure::conflict("no_clone", "The clone was cancelled.");
    let spec = core.clone_spec(project_id)?.ok_or_else(cancelled)?;
    let project = core.project(project_id)?;
    let folder = workspace::project_folder(&runtime.host, &project.path, false).await?;
    let identity = runtime.discover_forge_repository(project_id.as_str(), &project.path).await?;
    if cancel.is_cancelled() { return Err(cancelled()); }
    let mut ready = project;
    ready.is_git = folder.is_git;
    ready.default_branch = folder.default_branch.clone();
    ready.clone = None;
    let thread_id = ThreadId::generate();
    let defaults = core.settings()?.0;
    let workspace = workspace::thread_workspace(
        &runtime.data_dir,
        &runtime.host,
        &ready,
        thread_id.as_str(),
        ready.is_git && defaults.default_workspace == ui::WorkspaceKind::Worktree,
        None,
        defaults.submodule_policy,
    )
    .await?;
    let published = {
        let _gate = runtime.projects_gate.lock().await;
        // The environment is resolved at publication: the profile gate is
        // never held across Git.
        let _profiles = runtime.profile_gate.lock().await;
        if cancel.is_cancelled() || core.clone_spec(project_id)?.is_none() || core.project(project_id)?.path != ready.path {
            Err(cancelled())
        } else {
            runtime.initial_settings(spec.settings).and_then(|settings| core.apply(
                Some(&thread_id),
                &CommandId::generate(),
                vec![
                    DecidedEvent::ProjectCloneFinished {
                        project_id: project_id.clone(),
                        is_git: folder.is_git,
                        default_branch: folder.default_branch,
                    },
                    DecidedEvent::ProjectRepositorySet {
                        project_id: project_id.clone(),
                        repository: identity,
                    },
                    DecidedEvent::ThreadCreated {
                        project_id: Some(project_id.clone()),
                        title: "New thread".into(),
                        workspace: workspace.clone(),
                        settings,
                    },
                ],
                Vec::new(),
            ).map_err(Failure::from))
        }
    };
    if let Err(error) = published {
        return Err(workspace::unpublished_workspace_failure(&runtime.host, &ready.path, &workspace, error).await);
    }
    core.record_clone_finished(project_id, &thread_id)?;
    runtime.reactor.request(thread_id.as_str());
    Ok(())
}

pub(crate) async fn retry_clone(runtime: &Arc<Runtime>, project_id: &str) -> Result<ui::Project> {
    let id = ProjectId::new(project_id);
    let not_failed = || Failure::conflict("clone_not_failed", "Only a failed clone can be retried.");
    runtime.core().clone_spec(&id)?.filter(|s| s.failed).ok_or_else(not_failed)?;
    let path = runtime.core().project(&id)?.path;
    checked_clone_folder(&path)?;
    // As in admission, the folder is resolved off the gate and only compared
    // under it. The clone and its publication use the project's stored path,
    // so that path must be the folder that is checked and reserved:
    // admission stores the resolved folder, and a path that resolves
    // elsewhere now is refused rather than cloned into.
    let folder = resolve_folder(&path).await?;
    if folder != path { return Err(folder_moved()); }
    let cancel = CancellationToken::new();
    let mut reservation = Reservation::new(&runtime.clones, &id);
    let spec = {
        let _gate = runtime.projects_gate.lock().await;
        // Rechecked after the resolution: one of two concurrent retries
        // starts the clone, and the reservation (keyed by the project) makes
        // the other, or a cancel, see it.
        let spec = runtime.core().clone_spec(&id)?.filter(|s| s.failed).ok_or_else(not_failed)?;
        if runtime.clones.running.lock().contains_key(id.as_str()) { return Err(not_failed()); }
        if runtime.clones.reserves(&folder) { return Err(reserved()); }
        reservation.insert(folder, cancel.clone());
        runtime.core().apply(
            None,
            &CommandId::generate(),
            vec![DecidedEvent::ProjectCloneStarted {
                project_id: id.clone(),
                url: spec.url.clone(),
                settings: spec.settings.clone(),
            }],
            Vec::new(),
        )?;
        spec
    };
    reservation.hand_over();
    // A clone interrupted by a restart leaves a partial checkout behind; the
    // clone task removes it first, and a failure lands on the project.
    spawn_clone(runtime, &id, spec.url, path, cancel, true);
    Ok(runtime.core().project(&id)?)
}

/// Replies once the project is removed. The partial checkout is removed in
/// the background, its folder reserved meanwhile; the removal is recorded
/// first so a restart completes it ([`recover_clones`]).
pub(crate) async fn cancel_clone(runtime: &Arc<Runtime>, project_id: &str) -> Result<()> {
    let id = ProjectId::new(project_id);
    let no_clone = || Failure::conflict("no_clone", "This project has no clone to cancel.");
    if runtime.core().clone_spec(&id)?.is_none() { return Err(no_clone()); }
    let path = runtime.core().project(&id)?.path;
    checked_clone_folder(&path)?;
    // Resolved before the gate, which only records the reservation. Only a
    // stored path that is its own canonical folder (as admission stores it)
    // is removed, and through that folder alone; a path through a link may
    // name another folder than the clone's by now, so that folder is kept.
    let folder = resolve_folder(&path).await?;
    let removable = folder == path;
    // Durable before anything is removed; harmless if the clone finishes
    // first, since removal skips a folder a project owns.
    if removable { record_cleanup(runtime, &id, &folder).await?; }
    let removed = {
        // Ordered with `finish_clone`'s publication: one of them wins.
        let _gate = runtime.projects_gate.lock().await;
        if runtime.core().clone_spec(&id)?.is_none() {
            None
        } else {
            runtime.core().apply(
                None,
                &CommandId::generate(),
                vec![DecidedEvent::ProjectRemoved { project_id: id.clone() }],
                Vec::new(),
            )?;
            // Cancelled under the reservation lock, so the clone task either
            // sees it before releasing the folder (and removes its own
            // canonical folder) or is already gone.
            let cancelled = runtime.clones.running.lock().get(project_id).map(|running| running.cancel.cancel()).is_some();
            match (cancelled, removable) {
                (true, _) => {}
                (false, true) => remove_in_background(runtime, &id, folder),
                (false, false) => tracing::warn!(project_id = %id, "cancelled clone's folder path resolves elsewhere; its folder is kept"),
            }
            Some(())
        }
    };
    if removed.is_none() {
        if removable { forget_cleanup(runtime, &id).await; }
        return Err(no_clone());
    }
    runtime.core().remove_forge_bindings(&id)?;
    Ok(())
}

/// A stored clone folder must be absolute (a drive or share path on
/// Windows) with no `..`.
fn checked_clone_folder(path: &str) -> Result<()> {
    let path = Path::new(path);
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(Failure::input(
            "invalid_path",
            "The clone folder is not absolute.",
        ));
    }
    Ok(())
}

/// Removes a partial clone (a folder holding `.git`) at the canonical
/// `folder`, through its pinned parent ([`anchor`]). A folder without `.git`
/// is left alone: it was never a clone. One that no longer resolves to
/// itself is refused.
async fn remove_partial_clone(folder: &str) -> Result<()> {
    checked_clone_folder(folder)?;
    let folder = folder.to_owned();
    tokio::task::spawn_blocking(move || match anchor(&folder)? {
        Anchored::Pinned(anchor) => anchor.remove_partial_clone(),
        Anchored::Missing => Ok(()),
        Anchored::Moved => Err(std::io::Error::other("the clone's folder no longer resolves to itself")),
    })
    .await
    .map_err(|_| Failure::internal("clone.remove", "The partial clone could not be removed."))?
    .map_err(removal_failed)
}

/// Clones that were running when the server stopped are marked failed,
/// ready to retry; cancelled clones whose removal did not finish are removed.
pub(crate) fn recover_clones(runtime: &Arc<Runtime>) {
    let interrupted = match runtime.core().interrupted_clones() {
        Ok(ids) => ids,
        Err(e) => {
            tracing::error!(error = %e, "interrupted clones could not be read");
            return;
        }
    };
    for id in interrupted {
        if runtime.clones.running.lock().contains_key(id.as_str()) {
            continue;
        }
        let result = runtime.core().apply(
            None,
            &CommandId::generate(),
            vec![DecidedEvent::ProjectCloneFailed {
                project_id: id,
                error: "The server stopped during the clone. Retry to start it again.".into(),
            }],
            Vec::new(),
        );
        if let Err(e) = result {
            tracing::error!(error = %e, "interrupted clone could not be marked failed");
        }
    }
    // Read at startup, before the server admits projects, so recovered
    // removals are reserved first. One small directory of short files;
    // no gate is held here.
    let directory = runtime.data_dir.join("clone-cleanup");
    let Ok(entries) = std::fs::read_dir(&directory) else { return; };
    for entry in entries.flatten() {
        let Ok(project) = entry.file_name().into_string() else { continue; };
        if project.contains(".tmp-") { continue; }
        let Ok(recorded) = noli_platform::fs::read_to_string(entry.path()) else { continue; };
        let project = ProjectId::new(project);
        if runtime.clones.running.lock().contains_key(project.as_str()) { continue; }
        // A record holds the canonical folder that was reserved. One that
        // resolves elsewhere now (or an older record of a path through a
        // link) may name another folder than the clone's: keep it.
        if folder_identity(&recorded) != recorded {
            tracing::warn!(project_id = %project, "recorded cancelled clone folder resolves elsewhere; it is kept");
            if let Err(error) = std::fs::remove_file(entry.path()) {
                tracing::warn!(project_id = %project, %error, "cancelled clone cleanup record could not be removed");
            }
            continue;
        }
        remove_in_background(runtime, &project, recorded);
    }
}

/// Whether a project's folder is certainly gone: nothing is at its path
/// while its parent directory is still there. A missing parent (an unmounted
/// volume, an unavailable network home) proves nothing, so the project is
/// kept, as on any other error. Filesystem work: blocking pool only.
pub(crate) fn folder_gone(path: &str) -> bool {
    let path = Path::new(path);
    matches!(std::fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
        && path.parent().is_some_and(Path::is_dir)
}

async fn blocking<R: Send + 'static>(work: impl FnOnce() -> Result<R> + Send + 'static) -> Result<R> {
    tokio::task::spawn_blocking(work).await
        .map_err(|error| Failure::internal("project.missing", error.to_string()))?
}

/// Removes every project whose folder is gone from this machine
/// ([`folder_gone`]), with everything that refers to it. Run by the storage
/// cleanup worker: at startup, hourly, and when a project observation finds
/// its folder missing. One projects read and one `stat` per project; a
/// project being cloned has its own lifecycle and is skipped.
pub(crate) async fn remove_missing_projects(runtime: &Arc<Runtime>) {
    let core = runtime.core().clone();
    let missing = blocking(move || Ok(core.list_projects()?.into_iter()
        .filter(|project| project.clone.is_none() && folder_gone(&project.path)).collect::<Vec<_>>())).await;
    let missing = match missing {
        Ok(missing) => missing,
        Err(error) => { tracing::warn!(error = %error, "project folders could not be checked"); return; }
    };
    for project in missing {
        match remove_missing_project(runtime, &project).await {
            Ok(true) => tracing::info!(project_id = %project.id, "removed a project whose folder no longer exists"),
            Ok(false) => {}
            Err(error) => tracing::warn!(project_id = %project.id, error = %error, "a project whose folder is gone could not be removed; the next check retries"),
        }
    }
}

/// Deletes the project's threads (as a user's delete does), then its
/// schedules, dispatcher state, forge bindings and the project itself, then
/// its managed worktrees, which lost their repository with the folder. Usage
/// and cost history is kept: the Gateway ledger and the signed project
/// catalog are not touched. Every step is repeatable, so an interrupted
/// removal is finished by the next check.
async fn remove_missing_project(runtime: &Arc<Runtime>, project: &ui::Project) -> Result<bool> {
    // Earlier removals may have waited for agents to stop. Do not act on
    // their old filesystem snapshot if this folder has returned meanwhile.
    let path = project.path.clone();
    if !blocking(move || Ok(folder_gone(&path))).await? { return Ok(false); }
    let id = ProjectId::new(&project.id);
    let threads = {
        let (core, id) = (runtime.core().clone(), id.clone());
        blocking(move || Ok(core.project_threads(&id)?)).await?
    };
    let mut ending = Vec::with_capacity(threads.len());
    for thread in &threads {
        match runtime.delete_thread(thread.as_str()).await {
            Ok(stopped) => ending.push((stopped, runtime.close_thread_terminals(thread.as_str()))),
            Err(Failure::Core(noli_core::CoreError::UnknownThread(_))) => {}
            Err(error) => return Err(error),
        }
    }
    let removed = {
        // Ordered with thread publication and clone admission: a thread
        // published since fails the removal, which the next check retries.
        let _gate = runtime.projects_gate.lock().await;
        let (core, id, path, machine) = (runtime.core().clone(), id.clone(), project.path.clone(), runtime.identity().server_id.clone());
        blocking(move || {
            match core.project(&id) {
                Ok(current) if current.clone.is_none() && current.path == path => {}
                Ok(_) | Err(noli_core::CoreError::UnknownProject(_)) => return Ok(None),
                Err(error) => return Err(error.into()),
            }
            let mut schedules = false;
            for schedule in core.task_schedules(&machine)? {
                if schedule.spec.project_id.as_deref() == Some(id.as_str()) {
                    core.set_task_schedule_state(&machine, &schedule.id, schedule.revision, true, true, crate::reactor::now_ms())?;
                    schedules = true;
                }
            }
            core.task_dispatcher_forget_project(&machine, id.as_str())?;
            core.remove_forge_bindings(&id)?;
            core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectRemoved { project_id: id }], Vec::new())?;
            Ok(Some(schedules))
        }).await?
    };
    let Some(schedules) = removed else { return Ok(false); };
    if schedules {
        runtime.notify_schedules();
        runtime.wake_schedules();
    }
    // Nothing may still run in a worktree when it is removed.
    for (stopped, terminals) in ending {
        let _ = terminals.await;
        let _ = stopped.await;
    }
    if let Err(error) = runtime.remove_project_worktrees(project).await {
        tracing::warn!(project_id = %project.id, error = %error, "a removed project's worktree directory could not be removed");
    }
    Ok(true)
}

/// Links a change request by URL or number, reading it first so a typo
/// fails before anything is linked.
pub(crate) async fn link_change(
    runtime: &Runtime,
    thread: &str,
    reference: &str,
) -> Result<ui::ThreadSummary> {
    let id = ThreadId::new(thread);
    let summary = runtime.summary(thread)?;
    let project_id = summary.project_id.as_deref().ok_or_else(|| {
        Failure::input("not_git", "A temporary workspace cannot link a Git change request.")
    })?;
    let project = match runtime.reconcile_project(project_id, true).await {
        Ok(project) => project,
        Err(error) if reference.starts_with("http://") || reference.starts_with("https://") => {
            tracing::debug!(%error, "manual URL linking does not require local Git discovery");
            runtime.project(project_id)?
        }
        Err(error) => return Err(error),
    };
    let key = noli_forge::parse_change_reference(reference, project.repository.as_ref())
        .map_err(Failure::forge)?;
    let canonical = project.repository.as_ref().and_then(|identity| identity.web_url.as_ref()).and_then(|base| {
        let suffix = match key.forge {
            ui::ForgeKind::Gitlab => format!("/-/merge_requests/{}", key.number),
            ui::ForgeKind::Github => format!("/pull/{}", key.number),
        };
        Some(format!("{}{suffix}", base.trim_end_matches('/')))
    });
    let web_url = if reference.starts_with("http://") || reference.starts_with("https://") {
        Some(reference)
    } else { canonical.as_deref() };
    let mut change = runtime
        .reactor
        .read_change(runtime, thread, &key, web_url)
        .await
        .map_err(Failure::forge)?;
    change.checks = match runtime.native_change_checks(&ui::ForgeReadOwner::Thread { thread_id:thread.into() }, &change).await {
        Ok(checks) => checks,
        Err(error) => {
            tracing::debug!(thread_id = %thread, %error, "native CI observation unavailable while linking");
            Some(ui::ChecksState::Pending)
        },
    };
    runtime.core().apply(
        Some(&id),
        &CommandId::generate(),
        vec![DecidedEvent::ChangeLinked {
            forge: key.forge,
            host: key.host.clone(),
            repository: change.repository.clone(),
            number: change.number,
            link: ui::ChangeLinkSource::Manual,
            url: Some(change.url.clone()),
        }],
        Vec::new(),
    )?;
    runtime.core().record_change_snapshot(&id, &change)?;
    runtime.reactor.observed_change(runtime, &change)?;
    runtime.reactor.request_fresh(thread);
    runtime.summary(thread)
}

// Tests whose fixtures are symbolic links are Unix only; the rest run on
// Windows too. Folders are canonicalized as admission does (no `\\?\`).
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::time::Duration;

    struct Fixture {
        runtime: Arc<Runtime>,
        dir: tempfile::TempDir,
    }

    fn fixture_in(dir: tempfile::TempDir) -> Fixture {
        let core = Arc::new(noli_core::Core::open(&dir.path().join("state.db")).unwrap());
        let runtime = Runtime::with_factory(core, crate::runtime::RuntimeConfig {
            identity: crate::runtime::ServerIdentity { server_id: "sources-tests".into(), server_version: "test".into(), started_ms: 0 },
            data_dir: dir.path().join("runtime"),
            host: noli_host::Host::local(),
            launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()),
            omp_path: None,
            secrets: Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json"))),
            live: Arc::new(|_, _| {}),
        }, Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new()))).unwrap();
        std::fs::create_dir_all(dir.path().join("runtime")).unwrap();
        Fixture { runtime, dir }
    }

    fn settings() -> ui::ThreadSettings {
        ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: None, thinking: None, profile: None }
    }

    /// A project mid-clone at `path` (a partial checkout), as `add_project` leaves it.
    fn cloning(f: &Fixture, path: &std::path::Path) -> ProjectId {
        std::fs::create_dir_all(path.join(".git")).unwrap();
        let id = ProjectId::generate();
        f.runtime.core().apply(None, &CommandId::generate(), vec![
            DecidedEvent::ProjectAdded { project_id: id.clone(), name: "partial".into(), path: path.to_string_lossy().into_owned(), is_git: false, default_branch: None },
            DecidedEvent::ProjectCloneStarted { project_id: id.clone(), url: "https://127.0.0.1:1/r.git".into(), settings: settings() },
        ], Vec::new()).unwrap();
        id
    }

    async fn gone(path: &std::path::Path) {
        tokio::time::timeout(Duration::from_secs(20), async {
            while path.exists() { tokio::time::sleep(Duration::from_millis(20)).await; }
        }).await.expect("removed");
    }

    async fn local_project(f: &Fixture, folder: &std::path::Path) -> ui::Project {
        std::fs::create_dir_all(folder).unwrap();
        let added = add_project(&f.runtime, ui::ProjectSource::LocalFolder { path: folder.to_string_lossy().into_owned(), create: false }, settings()).await.unwrap();
        Box::pin(f.runtime.create_thread(Some(&added.project.id), None, false, None, settings())).await.unwrap();
        added.project
    }

    /// A project whose folder was deleted is removed with its threads
    /// (archived ones too), schedules, dispatcher state and managed
    /// worktrees. A project still on disk is kept, and so is one whose parent
    /// folder is missing as well (an unmounted volume proves nothing). A
    /// second check with nothing gone writes nothing.
    #[tokio::test]
    async fn a_project_whose_folder_is_gone_is_removed_with_everything_that_refers_to_it() {
        const MACHINE: &str = "sources-tests";
        let f = fixture_in(tempfile::tempdir().unwrap());
        let core = f.runtime.core().clone();
        let root = workspace::canonical_path(f.dir.path()).unwrap();
        let deleted = local_project(&f, &root.join("deleted")).await;
        let kept = local_project(&f, &root.join("kept")).await;
        let unmounted = local_project(&f, &root.join("volume/inner")).await;
        let id = ProjectId::new(&deleted.id);
        let threads = core.project_threads(&id).unwrap();
        assert!(!threads.is_empty());
        core.decide(&threads[0], &[DecidedEvent::ThreadArchived]).unwrap();
        let now = crate::reactor::now_ms();
        let schedule = |project: &ui::Project| core.save_task_schedule(MACHINE, "test", None, None, &ui::ScheduleSpec {
            name: "Nightly".into(), machine_id: MACHINE.into(), project_id: Some(project.id.clone()), worktree: false, base: None, settings: settings(),
            prompt: "Scheduled prompt.".into(), timing: ui::ScheduleTiming::Once { at_ms: now + 3_600_000 }, missed: ui::MissedRunPolicy::Coalesce,
            lateness_ms: 60_000, max_runs_per_day: 2, max_runtime_ms: 60_000, goal_token_budget: None,
        }, now).unwrap();
        let (stale, live) = (schedule(&deleted), schedule(&kept));
        for project in [&deleted, &kept] {
            core.task_dispatcher_stop(&project.id).unwrap();
            core.upsert_dispatcher_wake(MACHINE, &project.id, "budget", now + 3_600_000).unwrap();
        }
        let worktrees = workspace::canonical_path(&f.runtime.data_dir).unwrap().join("worktrees");
        for project in [&deleted, &kept] {
            std::fs::create_dir_all(worktrees.join(&project.id).join("thread")).unwrap();
            std::fs::write(worktrees.join(&project.id).join("thread/file"), "x").unwrap();
        }
        std::fs::remove_dir_all(root.join("deleted")).unwrap();
        std::fs::remove_dir_all(root.join("volume")).unwrap();
        let before = core.head().unwrap();

        remove_missing_projects(&f.runtime).await;

        assert!(matches!(core.project(&id), Err(noli_core::CoreError::UnknownProject(_))));
        for thread in &threads { assert!(core.thread_deleted(thread).unwrap()); }
        assert!(core.journal_after(before, noli_core::JournalFilter::Shell, 100).unwrap().iter()
            .any(|entry| matches!(entry, noli_core::JournalEntry::ProjectRemoved { project_id, .. } if *project_id == id)));
        assert!(core.task_schedule(&stale.id).unwrap().deleted);
        assert!(!worktrees.join(&deleted.id).exists());
        let database = rusqlite::Connection::open(f.dir.path().join("state.db")).unwrap();
        let rows = |sql: &str, project: &str| database.query_row(sql, [project], |row| row.get::<_, i64>(0)).unwrap();
        for (sql, kept_rows) in [
            ("SELECT count(*) FROM task_dispatcher_projects WHERE project_id=?1", 1),
            ("SELECT count(*) FROM task_schedule_wakes WHERE project_id=?1", 1),
        ] {
            assert_eq!(rows(sql, &deleted.id), 0, "{sql}");
            assert_eq!(rows(sql, &kept.id), kept_rows, "{sql}");
        }
        for project in [&kept, &unmounted] {
            let project_id = ProjectId::new(&project.id);
            assert_eq!(core.project(&project_id).unwrap().path, project.path);
            assert!(!core.project_threads(&project_id).unwrap().is_empty());
        }
        assert!(!core.task_schedule(&live.id).unwrap().deleted);
        assert!(worktrees.join(&kept.id).join("thread/file").is_file());

        let settled = core.head().unwrap();
        remove_missing_projects(&f.runtime).await;
        assert_eq!(core.head().unwrap(), settled, "a check that finds nothing gone writes nothing");
    }

    #[tokio::test]
    async fn a_returned_project_folder_is_not_removed_from_a_stale_observation() {
        let f = fixture_in(tempfile::tempdir().unwrap());
        let folder = workspace::canonical_path(f.dir.path()).unwrap().join("returned");
        let project = local_project(&f, &folder).await;
        let id = ProjectId::new(&project.id);
        let threads = f.runtime.core().project_threads(&id).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(folder_gone(&project.path));
        std::fs::create_dir(&folder).unwrap();
        let before = f.runtime.core().head().unwrap();

        assert!(!remove_missing_project(&f.runtime, &project).await.unwrap());

        assert_eq!(f.runtime.core().project(&id).unwrap().path, project.path);
        for thread in threads { assert!(!f.runtime.core().thread_deleted(&thread).unwrap()); }
        assert_eq!(f.runtime.core().head().unwrap(), before);
    }

    /// Cancel replies after recording its cleanup durably; while removal is
    /// pending the folder is reserved, also against a local project spelled
    /// differently. A restart completes a recorded removal.
    #[tokio::test]
    async fn cancelled_clone_folder_stays_reserved_and_survives_restart() {
        let f = fixture_in(tempfile::tempdir().unwrap());
        // macOS temp paths are symlinked: the raw spelling differs from the canonical one.
        let raw = f.dir.path().join("partial");
        let canonical = workspace::canonical_path(f.dir.path()).unwrap().join("partial");
        // Admission stores the canonical folder as the project's path.
        let id = cloning(&f, &canonical);
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *f.runtime.clones.hooks.removal.lock() = Some(gate.clone());
        cancel_clone(&f.runtime, id.as_str()).await.unwrap();
        assert!(f.runtime.project(id.as_str()).is_err(), "the project is removed at once");
        assert_eq!(std::fs::read_to_string(cleanup_intent(&f.runtime, &id).unwrap()).unwrap(), canonical.to_string_lossy());
        for spelling in [raw.clone(), canonical.clone(), f.dir.path().join(".").join("partial")] {
            let error = add_project(&f.runtime, ui::ProjectSource::LocalFolder { path: spelling.to_string_lossy().into_owned(), create: false }, settings()).await.unwrap_err();
            assert_eq!(error.to_ui("test").code, "project_exists", "{spelling:?}");
        }
        assert!(canonical.exists(), "removal is still gated");
        gate.add_permits(1);
        gone(&canonical).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while cleanup_intent(&f.runtime, &id).unwrap().exists() || f.runtime.clones.reserves(&canonical.to_string_lossy()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("the record and the reservation are released");

        // A server that stopped before removing: the record alone suffices,
        // and the folder is reserved before `recover_clones` returns, so an
        // admission racing the recovery is refused.
        let restarted = fixture_in(tempfile::tempdir().unwrap());
        let left = workspace::canonical_path(restarted.dir.path()).unwrap().join("left-behind");
        std::fs::create_dir_all(left.join(".git")).unwrap();
        record_cleanup(&restarted.runtime, &ProjectId::new("0000-removed"), &left.to_string_lossy()).await.unwrap();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *restarted.runtime.clones.hooks.removal.lock() = Some(gate.clone());
        recover_clones(&restarted.runtime);
        let error = add_project(&restarted.runtime, ui::ProjectSource::LocalFolder { path: left.to_string_lossy().into_owned(), create: false }, settings()).await.unwrap_err();
        assert_eq!(error.to_ui("test").code, "project_exists");
        gate.add_permits(1);
        gone(&left).await;
    }

    /// A recorded removal whose folder a project owns again, under another
    /// spelling, keeps the folder and forgets the record.
    #[cfg(unix)]
    #[tokio::test]
    async fn recovery_keeps_a_folder_owned_under_an_equivalent_spelling() {
        let f = fixture_in(tempfile::tempdir().unwrap());
        let base = std::fs::canonicalize(f.dir.path()).unwrap();
        let canonical = base.join("owned");
        std::fs::create_dir_all(canonical.join(".git")).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&base, &link).unwrap();
        let owner = ProjectId::generate();
        f.runtime.core().apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectAdded {
            project_id: owner, name: "owned".into(), path: link.join("owned").to_string_lossy().into_owned(), is_git: true, default_branch: None,
        }], Vec::new()).unwrap();
        let removed = ProjectId::new("0000-recorded");
        record_cleanup(&f.runtime, &removed, &canonical.to_string_lossy()).await.unwrap();
        recover_clones(&f.runtime);
        tokio::time::timeout(Duration::from_secs(10), async {
            while cleanup_intent(&f.runtime, &removed).unwrap().exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
        }).await.expect("the record is forgotten");
        assert!(canonical.join(".git").is_dir(), "the owned folder is kept");
    }

    /// #282 review: an older cleanup record holding a path through a link is
    /// resolved once at startup; since it no longer names the folder that was
    /// reserved, the folder is kept, the fact logged and the record dropped.
    #[cfg(unix)]
    #[tokio::test]
    async fn recovery_keeps_the_folder_of_a_record_that_resolves_elsewhere() {
        let f = fixture_in(tempfile::tempdir().unwrap());
        let base = std::fs::canonicalize(f.dir.path()).unwrap();
        let (other, link) = (base.join("other"), base.join("link"));
        std::fs::create_dir_all(other.join("r/.git")).unwrap();
        std::fs::write(other.join("r/sentinel"), "keep").unwrap();
        std::os::unix::fs::symlink(&other, &link).unwrap();
        let removed = ProjectId::new("0000-legacy");
        record_cleanup(&f.runtime, &removed, &link.join("r").to_string_lossy()).await.unwrap();
        recover_clones(&f.runtime);
        assert!(!cleanup_intent(&f.runtime, &removed).unwrap().exists(), "the record is dropped");
        assert!(f.runtime.clones.running.lock().is_empty(), "nothing is reserved for removal");
        assert!(other.join("r/sentinel").is_file(), "the folder the record now names is kept");
    }

    /// Reservations keep one identity while missing parents (under a
    /// symlinked directory) are created by the clone.
    #[cfg(unix)]
    #[test]
    fn folder_identity_is_stable_across_created_parents() {
        let dir = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(dir.path()).unwrap().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let spelled = link.join("new-parent/./nested/repo");
        let before = folder_identity(&spelled.to_string_lossy());
        assert_eq!(before, real.join("new-parent/nested/repo").to_string_lossy());
        std::fs::create_dir_all(real.join("new-parent/nested/repo")).unwrap();
        assert_eq!(folder_identity(&spelled.to_string_lossy()), before);
        assert_eq!(folder_identity(&link.join("new-parent/nested/../nested/repo").to_string_lossy()), before);
    }

    /// A cancel that lands while a finished clone is being published wins
    /// over publication, and the checkout is removed.
    #[tokio::test]
    async fn cancel_during_finishing_removes_the_checkout() {
        let f = fixture_in(tempfile::tempdir().unwrap());
        let path = workspace::canonical_path(f.dir.path()).unwrap().join("finished");
        let id = cloning(&f, &path);
        std::fs::remove_dir(path.join(".git")).unwrap();
        assert!(std::process::Command::new("git").arg("-C").arg(&path).args(["init", "-q"]).status().unwrap().success());
        let cancel = CancellationToken::new();
        f.runtime.clones.reserve(&id, folder_identity(&path.to_string_lossy()), cancel.clone());
        // The clone's Git finished; cancellation arrives before publication.
        cancel_clone(&f.runtime, id.as_str()).await.unwrap();
        assert!(cancel.is_cancelled());
        assert!(finish_clone(&f.runtime, &id, &cancel).await.is_err(), "publication refuses a cancelled clone");
        assert!(f.runtime.core().list_threads().unwrap().is_empty());
        release_clone(&f.runtime, &id, &path.to_string_lossy()).await;
        assert!(!path.exists(), "the finished checkout of a cancelled clone is removed");
        assert!(!f.runtime.clones.reserves(&folder_identity(&path.to_string_lossy())));
    }

    /// #282: cancelled-clone cleanup resolves every project's folder identity
    /// before taking `projects_gate`, so a slow filesystem never holds the
    /// gate; under it, ownership is compared in memory.
    // Two workers: a regression that resolves under the gate on a worker
    // fails the gate check instead of stalling the only runtime thread.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn projects_gate_lock_cleanup_resolves_project_folders_before_the_gate() {
        let f = fixture_in(tempfile::tempdir().unwrap());
        let owned = workspace::canonical_path(f.dir.path()).unwrap().join("owned");
        std::fs::create_dir_all(owned.join(".git")).unwrap();
        f.runtime.core().apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectAdded {
            project_id: ProjectId::generate(), name: "owned".into(), path: owned.to_string_lossy().into_owned(), is_git: true, default_branch: None,
        }], Vec::new()).unwrap();
        // Canonical, as the reserved folder of a cancelled clone always is.
        let partial = workspace::canonical_path(f.dir.path()).unwrap().join("partial");
        std::fs::create_dir_all(partial.join(".git")).unwrap();
        let held = identity_hold::hold(&owned.to_string_lossy());
        let cleaning = tokio::spawn({
            let (runtime, partial) = (f.runtime.clone(), partial.to_string_lossy().into_owned());
            async move { clean_cancelled(&runtime, &ProjectId::generate(), &partial).await }
        });
        held.entered().await;
        let gate = tokio::time::timeout(Duration::from_secs(10), f.runtime.projects_gate.lock()).await;
        // The hold's OS-thread watchdog bounds a regression that blocks a
        // worker under the gate, where Tokio's timeout may never fire.
        assert!(!held.expired(), "project folders were resolved under projects_gate");
        drop(gate.expect("projects_gate must be free while project folders are resolved"));
        held.release();
        tokio::time::timeout(Duration::from_secs(20), cleaning).await.unwrap().unwrap();
        assert!(!partial.exists(), "the unowned partial clone is removed");
        assert!(owned.join(".git").is_dir(), "the owned folder is kept");
    }

    #[cfg(unix)]
    fn retarget(link: &std::path::Path, target: &std::path::Path) {
        std::fs::remove_file(link).unwrap();
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    async fn clone_failed(f: &Fixture, id: &str) {
        tokio::time::timeout(Duration::from_secs(20), async {
            while !matches!(f.runtime.project(id).unwrap().clone, Some(ui::CloneProgress::Failed { .. })) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("the clone fails");
    }

    /// #282 review: admission reserves, publishes and clones into the folder
    /// it resolved before `projects_gate`, never the destination path again,
    /// so retargeting a symlink in the destination during the gate wait (or
    /// any time after) cannot redirect the clone into a reserved folder.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn projects_gate_lock_admission_clones_into_the_folder_it_checked() {
        let f = fixture_in(tempfile::tempdir().unwrap());
        let base = std::fs::canonicalize(f.dir.path()).unwrap();
        let (first, second, link) = (base.join("first"), base.join("second"), base.join("link"));
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        std::os::unix::fs::symlink(&first, &link).unwrap();
        // A cancelled clone's pending removal owns `second/r`.
        let owned = folder_identity(&second.join("r").to_string_lossy());
        f.runtime.clones.reserve(&ProjectId::new("removing"), owned.clone(), CancellationToken::new());
        let gate = f.runtime.projects_gate.lock().await;
        let adding = tokio::spawn({
            let (runtime, destination) = (f.runtime.clone(), link.join("r").to_string_lossy().into_owned());
            async move { add_project(&runtime, ui::ProjectSource::GitUrl { url: "https://127.0.0.1:1/r.git".into(), destination }, settings()).await }
        });
        tokio::time::timeout(Duration::from_secs(20), async {
            while f.runtime.clones.hooks.authorized.load(std::sync::atomic::Ordering::SeqCst) == 0 { tokio::time::sleep(Duration::from_millis(10)).await; }
        }).await.expect("admission resolves its destination");
        // `link/r` resolved to `first/r`; while admission waits for the gate
        // it comes to name the reserved `second/r`.
        retarget(&link, &second);
        drop(gate);
        let added = tokio::time::timeout(Duration::from_secs(20), adding).await.unwrap().unwrap().unwrap();
        assert_eq!(std::path::Path::new(&added.project.path), first.join("r"), "the checked folder is the project's path");
        clone_failed(&f, &added.project.id).await;
        assert!(!second.join("r").exists(), "nothing is created in the reserved folder");
        assert!(f.runtime.clones.running.lock().get("removing").is_some_and(|running| running.folder == owned), "the owner keeps its reservation");
    }

    /// #282 review: a retry clones into the project's stored path, so that
    /// path must still be the folder it checks and reserves; one that now
    /// resolves elsewhere is refused before anything is reserved or removed.
    #[cfg(unix)]
    #[tokio::test]
    async fn retry_refuses_a_project_path_that_resolves_elsewhere() {
        let f = fixture_in(tempfile::tempdir().unwrap());
        let base = std::fs::canonicalize(f.dir.path()).unwrap();
        let (first, second, link) = (base.join("first"), base.join("second"), base.join("link"));
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir_all(second.join("r/.git")).unwrap();
        std::os::unix::fs::symlink(&second, &link).unwrap();
        let id = ProjectId::generate();
        f.runtime.core().apply(None, &CommandId::generate(), vec![
            DecidedEvent::ProjectAdded { project_id: id.clone(), name: "r".into(), path: link.join("r").to_string_lossy().into_owned(), is_git: false, default_branch: None },
            DecidedEvent::ProjectCloneStarted { project_id: id.clone(), url: "https://127.0.0.1:1/r.git".into(), settings: settings() },
            DecidedEvent::ProjectCloneFailed { project_id: id.clone(), error: "boom".into() },
        ], Vec::new()).unwrap();
        let error = retry_clone(&f.runtime, id.as_str()).await.unwrap_err();
        assert_eq!(error.to_ui("test").code, "folder_changed");
        assert!(f.runtime.clones.running.lock().is_empty(), "nothing is reserved");
        assert!(second.join("r/.git").is_dir(), "the folder the path now names is left alone");
        assert!(f.runtime.core().clone_spec(&id).unwrap().is_some_and(|spec| spec.failed), "the clone stays failed");
    }

    /// #282 review: a cleanup decision is kept only if no folder identity
    /// changed while cleanup waited for `projects_gate`: a project path
    /// retargeted to the cancelled folder meanwhile keeps it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn projects_gate_lock_cleanup_rechecks_identities_that_changed_during_the_gate_wait() {
        let f = fixture_in(tempfile::tempdir().unwrap());
        let base = std::fs::canonicalize(f.dir.path()).unwrap();
        let (cancelled, elsewhere, link) = (base.join("cancelled"), base.join("elsewhere"), base.join("link"));
        std::fs::create_dir_all(cancelled.join(".git")).unwrap();
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        f.runtime.core().apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectAdded {
            project_id: ProjectId::generate(), name: "link".into(), path: link.to_string_lossy().into_owned(), is_git: true, default_branch: None,
        }], Vec::new()).unwrap();
        let gate = f.runtime.projects_gate.lock().await;
        let cleaning = tokio::spawn({
            let (runtime, cancelled) = (f.runtime.clone(), cancelled.to_string_lossy().into_owned());
            async move { clean_cancelled(&runtime, &ProjectId::generate(), &cancelled).await }
        });
        tokio::time::timeout(Duration::from_secs(20), async {
            while f.runtime.clones.hooks.cleanup_resolved.load(std::sync::atomic::Ordering::SeqCst) == 0 { tokio::time::sleep(Duration::from_millis(10)).await; }
        }).await.expect("cleanup resolves the folders");
        // The project resolved to `elsewhere`; it now owns the cancelled folder.
        retarget(&link, &cancelled);
        drop(gate);
        tokio::time::timeout(Duration::from_secs(20), cleaning).await.unwrap().unwrap();
        assert!(cancelled.join(".git").is_dir(), "a folder a project owns is never removed");
    }

    /// #282 review: a local add uses the canonical path its inspection
    /// printed for every later step, so retargeting the symlink it was given
    /// cannot make it publish a folder a clone reserves.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn projects_gate_lock_local_add_publishes_the_folder_it_inspected() {
        let f = fixture_in(tempfile::tempdir().unwrap());
        let base = std::fs::canonicalize(f.dir.path()).unwrap();
        let (folder, reserved, link) = (base.join("plain"), base.join("reserved"), base.join("link"));
        std::fs::create_dir(&folder).unwrap();
        std::fs::create_dir(&reserved).unwrap();
        std::os::unix::fs::symlink(&folder, &link).unwrap();
        // A cancelled clone's pending removal owns `reserved`.
        f.runtime.clones.reserve(&ProjectId::new("removing"), folder_identity(&reserved.to_string_lossy()), CancellationToken::new());
        let adding = tokio::spawn({
            let (runtime, link) = (f.runtime.clone(), link.to_string_lossy().into_owned());
            async move { add_project(&runtime, ui::ProjectSource::LocalFolder { path: link, create: false }, settings()).await }
        });
        // Inspected: from the claim on, `link` comes to name the reserved folder.
        tokio::time::timeout(Duration::from_secs(20), async {
            while !f.runtime.folder_claimed(&folder) && !adding.is_finished() { tokio::time::sleep(Duration::from_millis(10)).await; }
        }).await.expect("the add claims the folder");
        retarget(&link, &reserved);
        let added = tokio::time::timeout(Duration::from_secs(20), adding).await.unwrap().unwrap().unwrap();
        assert_eq!(std::path::Path::new(&added.project.path), folder);
        assert_eq!(added.thread.map(|thread| thread.workspace.path).as_deref(), Some(folder.to_str().unwrap()));
        assert!(std::fs::read_dir(&reserved).unwrap().next().is_none(), "nothing is created in the reserved folder");
    }

    /// #282 review (reviewer's diagnostic): cancelling a clone whose stored
    /// path goes through a link, as clones admitted before canonical paths
    /// were stored have, never removes through that link. Here the link is
    /// retargeted after cancel resolved it; the folder it now names, with an
    /// unrelated file, must survive, and so does the folder it named before,
    /// which cannot be told apart from someone else's anymore.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancel_never_removes_through_a_retargeted_link() {
        let f = fixture_in(tempfile::tempdir().unwrap());
        let base = std::fs::canonicalize(f.dir.path()).unwrap();
        let (first, second, link) = (base.join("first"), base.join("second"), base.join("link"));
        std::fs::create_dir_all(first.join("r/.git")).unwrap();
        std::fs::create_dir_all(second.join("r/.git")).unwrap();
        std::fs::write(second.join("r/sentinel"), "unrelated").unwrap();
        std::os::unix::fs::symlink(&first, &link).unwrap();
        let stored = link.join("r").to_string_lossy().into_owned();
        let id = ProjectId::generate();
        f.runtime.core().apply(None, &CommandId::generate(), vec![
            DecidedEvent::ProjectAdded { project_id: id.clone(), name: "r".into(), path: stored.clone(), is_git: false, default_branch: None },
            DecidedEvent::ProjectCloneStarted { project_id: id.clone(), url: "https://127.0.0.1:1/r.git".into(), settings: settings() },
            DecidedEvent::ProjectCloneFailed { project_id: id.clone(), error: "boom".into() },
        ], Vec::new()).unwrap();
        let held = identity_hold::hold(&stored);
        let gate = f.runtime.projects_gate.lock().await;
        let cancelling = tokio::spawn({
            let (runtime, id) = (f.runtime.clone(), id.clone());
            async move { cancel_clone(&runtime, id.as_str()).await }
        });
        held.entered().await;
        held.release();
        held.resolved().await;
        // Cancel resolved `link/r` to `first/r`; `link` now names `second`.
        retarget(&link, &second);
        drop(gate);
        tokio::time::timeout(Duration::from_secs(20), cancelling).await.unwrap().unwrap().unwrap();
        assert!(f.runtime.project(id.as_str()).is_err(), "the project is removed");
        // Any background removal ends by releasing its reservation and record.
        tokio::time::timeout(Duration::from_secs(20), async {
            while !f.runtime.clones.running.lock().is_empty() || cleanup_intent(&f.runtime, &id).unwrap().exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("cleanup settles");
        assert!(second.join("r/sentinel").is_file(), "cancellation deleted the folder a retargeted link names");
        assert!(first.join("r/.git").is_dir(), "a folder reached through a link is kept");
    }

    /// #282 review: cleanup removes only the canonical folder it was given,
    /// and only while that path still resolves to itself.
    #[cfg(unix)]
    #[tokio::test]
    async fn cleanup_keeps_a_folder_whose_path_now_resolves_elsewhere() {
        let f = fixture_in(tempfile::tempdir().unwrap());
        let base = std::fs::canonicalize(f.dir.path()).unwrap();
        let (parent, other) = (base.join("parent"), base.join("other"));
        std::fs::create_dir_all(other.join("r/.git")).unwrap();
        std::fs::write(other.join("r/sentinel"), "unrelated").unwrap();
        // The canonical folder `parent/r` was reserved; `parent` was since
        // replaced by a link to another folder.
        std::os::unix::fs::symlink(&other, &parent).unwrap();
        let cancelled = parent.join("r").to_string_lossy().into_owned();
        let id = ProjectId::new("0000-moved");
        record_cleanup(&f.runtime, &id, &cancelled).await.unwrap();
        clean_cancelled(&f.runtime, &id, &cancelled).await;
        assert!(other.join("r/sentinel").is_file(), "the folder the link names is kept");
        assert!(!cleanup_intent(&f.runtime, &id).unwrap().exists(), "the decision is final");
    }

    /// #282 review (reviewer's diagnostic): the cancelled folder is pinned
    /// (its parent held open) before the gate and removed through that
    /// handle. Replacing its parent with a link after the last check, while
    /// cleanup re-resolves the projects, redirects nothing: the checked
    /// folder is removed and the folder the link names survives.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cleanup_removes_through_the_pinned_parent_when_it_is_replaced_by_a_link() {
        let f = fixture_in(tempfile::tempdir().unwrap());
        let base = std::fs::canonicalize(f.dir.path()).unwrap();
        let (parent, other, owner, saved) = (base.join("parent"), base.join("other"), base.join("owner"), base.join("saved-original"));
        std::fs::create_dir_all(parent.join("r/.git")).unwrap();
        std::fs::create_dir_all(other.join("r/.git")).unwrap();
        std::fs::create_dir_all(owner.join(".git")).unwrap();
        std::fs::write(other.join("r/sentinel"), "unrelated").unwrap();
        f.runtime.core().apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectAdded {
            project_id: ProjectId::generate(), name: "owner".into(), path: owner.to_string_lossy().into_owned(), is_git: true, default_branch: None,
        }], Vec::new()).unwrap();
        let folder = parent.join("r").to_string_lossy().into_owned();
        let id = ProjectId::new("0000-final-verification");
        f.runtime.clones.reserve(&id, folder.clone(), CancellationToken::new());
        record_cleanup(&f.runtime, &id, &folder).await.unwrap();
        let gate = f.runtime.projects_gate.lock().await;
        let cleaning = tokio::spawn({
            let (runtime, folder, id) = (f.runtime.clone(), folder.clone(), id.clone());
            async move { clean_cancelled(&runtime, &id, &folder).await }
        });
        tokio::time::timeout(Duration::from_secs(20), async {
            while f.runtime.clones.hooks.cleanup_resolved.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("cleanup checks the folder and the projects");
        // Hold the projects' re-resolution after the gate, past every check
        // of the cancelled folder's path.
        let held = identity_hold::hold(&owner.to_string_lossy());
        drop(gate);
        held.entered().await;
        std::fs::rename(&parent, &saved).unwrap();
        std::os::unix::fs::symlink(&other, &parent).unwrap();
        held.release();
        tokio::time::timeout(Duration::from_secs(20), cleaning).await.unwrap().unwrap();
        assert!(other.join("r/sentinel").is_file(), "cleanup followed a new link while its final project snapshot was being resolved");
        assert!(!saved.join("r").exists(), "the checked folder, now renamed, is the one removed");
        assert!(!held.expired());
    }

    /// #282 review: a retry rechecks the failed state under `projects_gate`
    /// after resolving its folder, so a retry that resolved while another
    /// started the clone never starts a second clone task.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retry_rechecks_the_failed_state_after_resolving_its_folder() {
        let f = fixture_in(tempfile::tempdir().unwrap());
        // Accepts connections and never answers, so the winning clone runs
        // until it is cancelled.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/r.git", listener.local_addr().unwrap());
        let path = workspace::canonical_path(f.dir.path()).unwrap().join("retried");
        let id = ProjectId::generate();
        f.runtime.core().apply(None, &CommandId::generate(), vec![
            DecidedEvent::ProjectAdded { project_id: id.clone(), name: "retried".into(), path: path.to_string_lossy().into_owned(), is_git: false, default_branch: None },
            DecidedEvent::ProjectCloneStarted { project_id: id.clone(), url, settings: settings() },
            DecidedEvent::ProjectCloneFailed { project_id: id.clone(), error: "boom".into() },
        ], Vec::new()).unwrap();
        let held = identity_hold::hold(&path.to_string_lossy());
        let first = tokio::spawn({
            let (runtime, id) = (f.runtime.clone(), id.clone());
            async move { retry_clone(&runtime, id.as_str()).await }
        });
        held.entered().await;
        retry_clone(&f.runtime, id.as_str()).await.expect("the competing retry starts the clone");
        let winner = f.runtime.clones.running.lock().get(id.as_str()).map(|running| running.cancel.clone()).expect("the winner reserves the folder");
        held.release();
        let error = tokio::time::timeout(Duration::from_secs(20), first).await.unwrap().unwrap().unwrap_err();
        assert_eq!(error.to_ui("test").code, "clone_not_failed");
        assert!(!held.expired());
        let current = f.runtime.clones.running.lock().get(id.as_str()).map(|running| running.cancel.clone()).expect("the winner keeps its reservation");
        assert!(!winner.is_cancelled() && !current.is_cancelled());
        winner.cancel();
        assert!(current.is_cancelled(), "the reservation is still the winner's");
        // The cancelled clone task ends and releases the reservation.
        tokio::time::timeout(Duration::from_secs(20), async {
            while f.runtime.clones.running.lock().contains_key(id.as_str()) { tokio::time::sleep(Duration::from_millis(10)).await; }
        }).await.expect("the winner's reservation is released");
        drop(listener);
    }

    /// Clone folders are native absolute paths: a drive or share path on
    /// Windows. The project takes the folder's own name, and retry and
    /// cancel accept the folder admission stored.
    #[tokio::test]
    async fn clone_commands_take_native_absolute_folders() {
        for (folder, ok) in [("relative/repo", false), ("/a/../b", false)] {
            assert_eq!(checked_clone_folder(folder).is_ok(), ok, "{folder}");
        }
        #[cfg(windows)]
        for (folder, ok) in [(r"C:\src\repo", true), (r"\\server\share\repo", true), (r"C:\src\..\repo", false), (r"\no-drive\repo", false), ("C:repo", false)] {
            assert_eq!(checked_clone_folder(folder).is_ok(), ok, "{folder}");
        }
        let f = fixture_in(tempfile::tempdir().unwrap());
        let folder = workspace::canonical_path(f.dir.path()).unwrap().join("named");
        // Nothing listens on port 1: each clone fails at once.
        let added = add_project(&f.runtime, ui::ProjectSource::GitUrl { url: "https://127.0.0.1:1/r.git".into(), destination: folder.to_string_lossy().into_owned() }, settings()).await.unwrap();
        assert_eq!(added.project.name, "named");
        assert_eq!(Path::new(&added.project.path), folder);
        let id = added.project.id;
        clone_failed(&f, &id).await;
        retry_clone(&f.runtime, &id).await.expect("retry takes the stored folder");
        clone_failed(&f, &id).await;
        cancel_clone(&f.runtime, &id).await.expect("cancel takes the stored folder");
        assert!(f.runtime.project(&id).is_err(), "the failed clone is dismissed");
    }
}
