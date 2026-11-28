//! Workspace and Git operations on this machine. The core owns paths and
//! worktrees; adapters receive only the resulting working directory. Git is
//! always a program with arguments, never a shell string.

use std::collections::{BinaryHeap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use cap_fs_ext::DirExt;
use cap_std::fs::Dir;
use sha2::{Digest, Sha256};

use noli_host::{Exec, ExecOutput, Host};
use noli_ui_api::{
    FileChange, FileChangeKind, FileDiff, GitBranch, Project, ProjectBranches, SubmodulePolicy,
    Workspace, WorkspaceFileSearch, WorkspaceKind,
};

use crate::runtime::host_failure;
use crate::runtime::{Failure, Result};

const GIT_TIMEOUT: Duration = Duration::from_secs(60);
const GIT_OUTPUT: usize = 32 << 20;
/// Untracked files counted at once, one Git each (bounds the fan-out).
const COUNT_PARALLEL: usize = 8;

const SEARCH_QUERY_BYTES: usize = 256;
const SEARCH_RESULTS: usize = 80;
const SEARCH_ENTRIES: usize = 20_000;
const SEARCH_DEPTH: usize = 24;
const SEARCH_PATH_BYTES: usize = 4096;
const SEARCH_TIME: Duration = Duration::from_millis(200);

/// Exact directory basenames excluded at every depth. This is intentionally
/// independent of Git/.gitignore: plain folders and projectless roots work too.
const SEARCH_SKIP_DIRS: &[&str] = &[
    ".git", ".hg", ".svn", "node_modules", "vendor", "target", "dist", "build",
    "generated", "coverage", ".next", ".nuxt", ".svelte-kit", ".turbo", ".cache",
    "__pycache__", ".venv", "venv",
];

/// Search filenames only. Every root component and descended directory is
/// descriptor-pinned without following links; file bodies are never opened.
pub(crate) fn search_files(root: &Path, query: &str) -> Result<WorkspaceFileSearch> {
    search_files_with_limits(root, query, SEARCH_ENTRIES, SEARCH_DEPTH, SEARCH_TIME)
}

fn search_files_with_limits(
    root: &Path,
    query: &str,
    entries: usize,
    depth: usize,
    time: Duration,
) -> Result<WorkspaceFileSearch> {
    if query.len() > SEARCH_QUERY_BYTES || query.contains('\0') {
        return Err(Failure::input(
            "workspace.search_query",
            "File search queries must be at most 256 UTF-8 bytes and contain no NUL.",
        ));
    }
    let mut search = FileSearch {
        query,
        started: Instant::now(),
        time,
        remaining: entries,
        depth,
        truncated: false,
        matches: BinaryHeap::with_capacity(SEARCH_RESULTS + 1),
    };
    let directory = search_root(root)?;
    search.walk(&directory, "", 0);
    let paths = search.matches.into_sorted_vec().into_iter().map(|matched| matched.path).collect();
    Ok(WorkspaceFileSearch { paths, truncated: search.truncated })
}

fn search_root(root: &Path) -> Result<Dir> {
    open_root_nofollow(root).map_err(|error| match error {
        RootError::NotCanonical => Failure::input("workspace.search_root", "The workspace root must be absolute and canonical."),
        RootError::Io(_) => Failure::other(
            noli_ui_api::ErrorClass::Workspace,
            "workspace.search_unavailable",
            "The thread workspace is missing, inaccessible, or contains a symbolic link.",
        ),
    })
}

/// Why [`open_root_nofollow`] refused a workspace root.
pub(crate) enum RootError {
    /// Relative, or with `.`/`..` in it.
    NotCanonical,
    /// Missing, unreadable, or a link (or junction) on the way.
    Io(std::io::Error),
}

/// The directory at the absolute, canonical `root`, opened from its anchor
/// one component at a time without following links. The anchor is `/` on
/// Unix, and the drive or share with its root on Windows (`C:\`,
/// `\\?\C:\`, `\\server\share\`).
pub(crate) fn open_root_nofollow(root: &Path) -> std::result::Result<Dir, RootError> {
    if !root.is_absolute() {
        return Err(RootError::NotCanonical);
    }
    let mut components = root.components();
    let mut anchor = PathBuf::new();
    for component in components.by_ref() {
        match component {
            Component::Prefix(_) => anchor.push(component),
            Component::RootDir => {
                anchor.push(component);
                break;
            }
            _ => return Err(RootError::NotCanonical),
        }
    }
    let mut directory = Dir::open_ambient_dir(&anchor, cap_std::ambient_authority()).map_err(RootError::Io)?;
    for component in components {
        let Component::Normal(name) = component else { return Err(RootError::NotCanonical) };
        directory = directory.open_dir_nofollow(name).map_err(RootError::Io)?;
    }
    Ok(directory)
}

#[derive(Eq, PartialEq, Ord, PartialOrd)]
struct RankedFile {
    // Category, match offset/gaps, directory depth, path length, lexical path.
    score: (u8, usize, usize, usize),
    path: String,
}

struct FileSearch<'a> {
    query: &'a str,
    started: Instant,
    time: Duration,
    remaining: usize,
    depth: usize,
    truncated: bool,
    matches: BinaryHeap<RankedFile>,
}

impl FileSearch<'_> {
    fn expired(&mut self) -> bool {
        if self.started.elapsed() >= self.time {
            self.truncated = true;
            true
        } else {
            false
        }
    }

    fn walk(&mut self, directory: &Dir, prefix: &str, depth: usize) {
        if self.expired() { return; }
        if self.remaining == 0 { self.truncated = true; return; }
        let entries = match directory.entries() {
            Ok(entries) => entries,
            Err(_) => { self.truncated = true; return; }
        };
        // Sorting each bounded directory makes traversal and rank tie breaks
        // independent of readdir order whenever its inventory fits the budget.
        let mut children = Vec::new();
        for entry in entries {
            if self.expired() { break; }
            if self.remaining == 0 { self.truncated = true; break; }
            self.remaining -= 1;
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => { self.truncated = true; continue; }
            };
            let name = entry.file_name();
            let Some(name) = name.to_str() else { self.truncated = true; continue; };
            if name.contains('\0') || name == "." || name == ".." || name.contains('/') {
                self.truncated = true;
                continue;
            }
            if prefix.len() + name.len() > SEARCH_PATH_BYTES {
                self.truncated = true;
                continue;
            }
            // file_type reports the link itself, never its target.
            let kind = match entry.file_type() {
                Ok(kind) => kind,
                Err(_) => { self.truncated = true; continue; }
            };
            if kind.is_symlink() || (!kind.is_file() && !kind.is_dir()) { continue; }
            if kind.is_dir() && SEARCH_SKIP_DIRS.contains(&name) { continue; }
            children.push((name.to_owned(), kind.is_dir()));
        }
        children.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        for (name, is_dir) in children {
            if self.expired() { break; }
            let mut path = String::with_capacity(prefix.len() + name.len() + usize::from(is_dir));
            path.push_str(prefix);
            path.push_str(&name);
            if is_dir {
                if depth >= self.depth || path.len() >= SEARCH_PATH_BYTES {
                    self.truncated = true;
                    continue;
                }
                let child = match directory.open_dir_nofollow(&name) {
                    Ok(child) => child,
                    Err(_) => { self.truncated = true; continue; }
                };
                path.push('/');
                self.walk(&child, &path, depth + 1);
            } else if let Some((category, cost)) = file_match(&path, &name, self.query) {
                let matched = RankedFile { score: (category, cost, depth, path.len()), path };
                if self.matches.len() < SEARCH_RESULTS {
                    self.matches.push(matched);
                } else {
                    self.truncated = true;
                    if self.matches.peek().is_some_and(|worst| &matched < worst) {
                        self.matches.pop();
                        self.matches.push(matched);
                    }
                }
            }
        }
    }
}

/// ASCII case-insensitive, otherwise literal Unicode text. No regex, glob,
/// shell, path resolution, or whitespace normalization of the query.
fn file_match(path: &str, basename: &str, query: &str) -> Option<(u8, usize)> {
    if query.is_empty() { return Some((7, 0)); }
    if basename.eq_ignore_ascii_case(query) { return Some((0, 0)); }
    if let Some(offset) = literal_offset(basename, query) {
        return Some((if offset == 0 { 1 } else { 2 }, offset));
    }
    if let Some(offset) = literal_offset(path, query) {
        return Some((if offset == 0 { 3 } else { 4 }, offset));
    }
    if let Some(cost) = fuzzy_cost(basename, query) { return Some((5, cost)); }
    fuzzy_cost(path, query).map(|cost| (6, cost))
}

fn literal_offset(text: &str, query: &str) -> Option<usize> {
    text.as_bytes().windows(query.len()).position(|window| window.eq_ignore_ascii_case(query.as_bytes()))
}

fn fuzzy_cost(text: &str, query: &str) -> Option<usize> {
    let mut characters = text.chars().enumerate();
    let mut first = None;
    let mut last = 0;
    let mut count = 0;
    for wanted in query.chars() {
        let (index, _) = characters.find(|(_, character)| character.eq_ignore_ascii_case(&wanted))?;
        first.get_or_insert(index);
        last = index;
        count += 1;
    }
    first.map(|first| first + (last - first + 1 - count))
}

/// The folder supplied for a project, inspected and canonicalized.
#[derive(Debug)]
pub(crate) struct ProjectFolder {
    pub path: String,
    pub name: String,
    pub is_git: bool,
    pub default_branch: Option<String>,
}

/// Inspects (and with `create`, makes and `git init`s) the folder at `path`:
/// absolute, or starting with `~` for the home folder. The filesystem work
/// runs on the blocking pool and Git is a program with arguments, so no
/// shell is needed on any platform.
pub(crate) async fn project_folder(host: &Host, path: &str, create: bool) -> Result<ProjectFolder> {
    let path = path.trim();
    if path.is_empty() || path.contains('\0') {
        return Err(Failure::input("invalid_path", "Enter a folder path."));
    }
    let requested = expand_home(path).ok_or_else(|| {
        Failure::input(
            "invalid_path",
            "Enter an absolute path or one starting with ~.",
        )
    })?;
    if create {
        let folder = requested.clone();
        worktree_fs(move || create_folder(&folder)).await?;
        let folder = requested
            .to_str()
            .ok_or_else(|| Failure::input("invalid_path", "The folder path is not valid UTF-8."))?;
        let init = git(host, folder, &["init", "-q"]).await?;
        if !init.success() {
            return Err(git_failure(&init));
        }
    }
    let resolved = worktree_fs(move || open_folder(&requested)).await?;
    let root = git(host, &resolved, &["rev-parse", "--show-toplevel"]).await?;
    let is_git = root.success();
    let path = if is_git {
        let top = String::from_utf8(root.stdout).map_err(|_| {
            Failure::input(
                "invalid_path",
                "The Git repository path is not valid UTF-8.",
            )
        })?;
        canonical(top.trim_end_matches('\n')).await?
    } else {
        resolved
    };
    let name = Path::new(&path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(&path)
        .to_owned();
    let default_branch = if is_git {
        let remote = git(
            host,
            &path,
            &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
        )
        .await?;
        let text = if remote.success() {
            String::from_utf8_lossy(&remote.stdout)
                .trim()
                .strip_prefix("origin/")
                .map(str::to_owned)
        } else {
            None
        };
        text.filter(|s| !s.is_empty())
    } else {
        None
    };
    Ok(ProjectFolder {
        path,
        name,
        is_git,
        default_branch,
    })
}

/// `path` with a leading `~` (alone, or before a separator) under the home
/// folder; `None` unless the result is absolute. Windows also takes `~\`
/// and needs a drive or share (`C:\…`, `\\server\share\…`).
fn expand_home(path: &str) -> Option<PathBuf> {
    let rest = if path == "~" {
        Some("")
    } else {
        path.strip_prefix('~').and_then(|rest| rest.strip_prefix(std::path::is_separator))
    };
    let expanded = match rest {
        Some(rest) => crate::paths::under_home(&crate::paths::home_dir()?, rest),
        None => PathBuf::from(path),
    };
    expanded.is_absolute().then_some(expanded)
}

/// A new, empty folder at `path` inside an existing one.
fn create_folder(path: &Path) -> Result<()> {
    let exists = || Failure::input("path_exists", "That path already exists.");
    if std::fs::symlink_metadata(path).is_ok() {
        return Err(exists());
    }
    // `Path` drops a trailing `.`, so the name is checked as typed.
    let text = path.as_os_str().to_string_lossy();
    let name = text.trim_end_matches(std::path::is_separator).rsplit(std::path::is_separator).next().unwrap_or("");
    let Some(parent) = path.parent().filter(|_| !name.is_empty() && name != "." && name != "..") else {
        return Err(Failure::input(
            "invalid_path",
            "Choose a folder name inside an existing folder.",
        ));
    };
    if !std::fs::metadata(parent).is_ok_and(|parent| parent.is_dir()) {
        return Err(Failure::input(
            "parent_missing",
            "The parent folder must exist.",
        ));
    }
    match std::fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Err(exists()),
        Err(error) => Err(workspace_failure("create the folder", &error.to_string(), None)),
    }
}

/// The existing folder at `path`, canonical (links resolved).
fn open_folder(path: &Path) -> Result<String> {
    let missing = |detail: &str| {
        Failure::input(
            "folder_missing",
            format!("The folder could not be opened: {detail}"),
        )
    };
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => {},
        Ok(_) => return Err(Failure::input("not_a_folder", "Choose a directory.")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(missing("it does not exist")),
        Err(error) => return Err(missing(&error.to_string())),
    }
    let resolved = canonical_path(path).map_err(|error| missing(&error.to_string()))?;
    resolved
        .into_os_string()
        .into_string()
        .map_err(|_| Failure::input("invalid_path", "The folder path is not valid UTF-8."))
}

/// The canonical form of `path`: links resolved, and on Windows without the
/// `\\?\` prefix whenever the plain form names the same file, so stored
/// paths stay readable and every tool (Git included) accepts them.
pub(crate) fn canonical_path(path: &Path) -> std::io::Result<PathBuf> {
    dunce::canonicalize(path)
}

async fn canonical(path: &str) -> Result<String> {
    let path = PathBuf::from(path);
    worktree_fs(move || {
        let resolved = canonical_path(&path)
            .map_err(|error| workspace_failure("resolve the folder", &error.to_string(), None))?;
        resolved
            .into_os_string()
            .into_string()
            .map_err(|_| Failure::input("invalid_path", "The folder path is not valid UTF-8."))
    })
    .await
}

/// The thread's working directory: the project checkout, or a new worktree
/// under `data_dir/worktrees/<project>/` starting from `base` (a full ref
/// listed by [`branches`]) or, without one, the checkout's `HEAD`. A
/// repository with no commit yet has nothing to branch from, so it uses the
/// checkout unless a base was asked for.
pub(crate) async fn thread_workspace(
    data_dir: &Path,
    host: &Host,
    project: &Project,
    thread_id: &str,
    worktree: bool,
    base: Option<&str>,
    submodule_policy: SubmodulePolicy,
) -> Result<Workspace> {
    let unborn =
        worktree && project.is_git && base.is_none() && !has_head(host, &project.path).await?;
    if !worktree || unborn {
        return Ok(Workspace {
            kind: WorkspaceKind::Checkout,
            path: project.path.clone(),
            branch: if project.is_git { current_branch(host, &project.path).await? } else { None },
            base: None,
        });
    }
    if !project.is_git {
        return Err(Failure::input(
            "not_git",
            "A worktree requires a Git project.",
        ));
    }
    let (start, base) = match base {
        Some(reference) => {
            let branch = listed_branch(host, project, reference).await?;
            (branch.reference.clone(), Some(branch.reference))
        }
        None => (
            "HEAD".to_owned(),
            current_branch(host, &project.path).await?,
        ),
    };
    let path = new_worktree_path(data_dir, &project.id, thread_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(Failure::workspace_io)?;
    }
    let path = path
        .to_str()
        .ok_or_else(|| Failure::input("invalid_path", "The workspace path is not valid UTF-8."))?
        .to_owned();
    let short = thread_id.rsplit('-').next().unwrap_or(thread_id);
    let branch = format!("noli/{short}");
    // `--no-track`: the thread's branch is new work, not a copy of `base`
    // that should push back to it.
    create_worktree(
        host,
        &project.path,
        &path,
        &["-c", "submodule.recurse=false", "worktree", "add", "--no-track", "-b", &branch, &path, &start],
        Some(&branch),
        submodule_policy,
    )
    .await?;
    Ok(Workspace {
        kind: WorkspaceKind::Worktree,
        path,
        branch: Some(branch),
        base,
    })
}

/// Where [`thread_workspace`] creates a new thread's worktree. UUID v7: the
/// suffix contains randomness (the prefix is time).
pub(crate) fn new_worktree_path(data_dir: &Path, project_id: &str, thread_id: &str) -> std::path::PathBuf {
    let short = thread_id.rsplit('-').next().unwrap_or(thread_id);
    data_dir.join("worktrees").join(project_id).join(short)
}

/// A durable fence: interrupted population must never look like a usable
/// existing worktree on the next launch. It lives outside the new checkout.
pub(crate) fn population_marker(path: &str) -> std::path::PathBuf {
    Path::new(path).with_extension("submodules-pending")
}

/// Test probe: the thread on which each population fence was made durable.
#[cfg(test)]
static FENCE_SYNC_THREADS: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashMap<std::path::PathBuf, std::thread::ThreadId>>> =
    std::sync::LazyLock::new(Default::default);

/// Workspace filesystem work (folders, worktrees, path checks) on the
/// blocking pool, never on an async worker (PERFORMANCE.md section 4).
async fn worktree_fs<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await
        .map_err(|_| Failure::internal("worktree.filesystem", "Worktree filesystem worker failed."))?
}

async fn remove_population_marker(marker: std::path::PathBuf) -> Result<()> {
    worktree_fs(move || std::fs::remove_file(marker).map_err(Failure::workspace_io)).await
}

/// Creates only a previously absent worktree. On population failure, discard
/// that checkout (including partially cloned submodules), never an existing
/// checkout. Recovery preserves its saved branch; fresh creation drops it.
pub(crate) async fn create_worktree(
    host: &Host,
    root: &str,
    path: &str,
    args: &[&str],
    new_branch: Option<&str>,
    policy: SubmodulePolicy,
) -> Result<()> {
    let checked_path = path.to_owned();
    worktree_fs(move || match std::fs::symlink_metadata(checked_path) {
        Ok(_) => Err(Failure::conflict("worktree_blocked", "The new worktree path already exists.")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Failure::workspace_io(error)),
    }).await?;
    if let Some(branch) = new_branch {
        let reference = format!("refs/heads/{branch}");
        let existing = git(host, root, &["show-ref", "--verify", "--quiet", &reference]).await?;
        match existing.code {
            Some(1) => {},
            Some(0) => return Err(Failure::conflict("worktree_blocked", "The new worktree branch already exists.")),
            _ => return Err(git_failure(&existing)),
        }
    }
    let marker = population_marker(path);
    let marker = worktree_fs(move || {
        let fence = noli_platform::fs::open_options().write(true).create_new(true).open(&marker)
            .map_err(Failure::workspace_io)?;
        fence.sync_all().map_err(Failure::workspace_io)?;
        #[cfg(test)] FENCE_SYNC_THREADS.lock().insert(marker.clone(), std::thread::current().id());
        Ok(marker)
    }).await?;
    if let Err(error) = git_checked(host, root, args).await {
        let failed_path = path.to_owned();
        let exists = worktree_fs(move || {
            if std::fs::symlink_metadata(&failed_path).is_ok() { return Ok(true); }
            match std::fs::symlink_metadata(&failed_path) {
                Err(io) if io.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(io) => Err(Failure::workspace_io(io)),
                Ok(_) => Err(Failure::conflict("worktree_blocked", "The failed creation path changed before rollback.")),
            }
        }).await?;
        if exists {
            if let Err(rollback) = rollback_worktree(host, root, path, new_branch).await {
                return Err(Failure::other(noli_ui_api::ErrorClass::Workspace, "workspace_rollback_failed",
                    format!("{error}; failed creation rollback failed: {rollback}")));
            }
        } else {
            if let Some(branch) = new_branch {
                let reference = format!("refs/heads/{branch}");
                let existing = git(host, root, &["show-ref", "--verify", "--quiet", &reference]).await?;
                match existing.code {
                    Some(0) => { git_checked(host, root, &["branch", "-D", "--", branch]).await?; },
                    Some(1) => {},
                    _ => return Err(git_failure(&existing)),
                }
            }
            remove_population_marker(marker).await?;
        }
        return Err(error);
    }
    let populated = match policy {
        SubmodulePolicy::Skip => Ok(()),
        SubmodulePolicy::TopLevel => git_checked(host, path, &["-c", "submodule.recurse=false", "submodule", "update", "--init", "--checkout"]).await.map(|_| ()),
        SubmodulePolicy::Recursive => git_checked(host, path, &["submodule", "update", "--init", "--checkout", "--recursive"]).await.map(|_| ()),
    };
    if let Err(error) = populated {
        if let Err(rollback) = rollback_worktree(host, root, path, new_branch).await {
            return Err(Failure::other(noli_ui_api::ErrorClass::Workspace, "submodules_failed",
                format!("{error}; worktree rollback failed: {rollback}. Repair the fenced worktree before retrying.")));
        }
        return Err(error);
    }
    if let Err(error) = remove_population_marker(marker).await {
        if let Err(rollback) = rollback_worktree(host, root, path, new_branch).await {
            return Err(Failure::other(noli_ui_api::ErrorClass::Workspace, "workspace_rollback_failed",
                format!("{error}; worktree rollback failed: {rollback}")));
        }
        return Err(error);
    }
    Ok(())
}

/// Only used for worktrees created by the current operation, before they are
/// handed to an agent or user. Force permits discarding partial submodules.
pub(crate) async fn rollback_worktree(host: &Host, root: &str, path: &str, new_branch: Option<&str>) -> Result<()> {
    git_checked(host, root, &["worktree", "remove", "--force", "--force", "--", path]).await?;
    if let Some(branch) = new_branch {
        git_checked(host, root, &["branch", "-D", "--", branch]).await?;
    }
    let marker = population_marker(path);
    worktree_fs(move || {
        if marker.exists() { std::fs::remove_file(marker).map_err(Failure::workspace_io)?; }
        Ok(())
    }).await
}

/// Publication failed before any thread owned the newly created checkout.
pub(crate) async fn unpublished_workspace_failure(host: &Host, root: &str, workspace: &Workspace, error: Failure) -> Failure {
    if workspace.kind == WorkspaceKind::Worktree
        && let Err(rollback) = rollback_worktree(host, root, &workspace.path, workspace.branch.as_deref()).await {
        return Failure::other(noli_ui_api::ErrorClass::Workspace, "workspace_rollback_failed",
            format!("{error}; unpublished worktree rollback failed: {rollback}"));
    }
    error
}

/// A branch [`branches`] lists, by full ref. Rejects anything else, so the
/// ref can never be read as an option or a revision expression, and a local
/// branch named like a remote one (`refs/heads/origin/main`) is never
/// confused with it.
async fn listed_branch(host: &Host, project: &Project, reference: &str) -> Result<GitBranch> {
    branches(host, project)
        .await?
        .branches
        .into_iter()
        .find(|b| b.reference == reference)
        .ok_or_else(|| {
            Failure::input(
                "unknown_branch",
                format!("Branch {reference} was not found."),
            )
        })
}

/// Local branches, then remote-tracking ones, each most recently committed
/// first. Remote `HEAD` aliases are omitted.
pub(crate) async fn branches(host: &Host, project: &Project) -> Result<ProjectBranches> {
    if !project.is_git {
        return Err(Failure::input(
            "not_git",
            "This project is not a Git repository.",
        ));
    }
    let out = git_checked(
        host,
        &project.path,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)%00%(committerdate:unix)%00%(symref)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .await?;
    let mut local = Vec::new();
    let mut remote_branches = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut fields = line.split('\0');
        let (Some(refname), Some(time), Some("")) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let committed_ms = time.parse::<i64>().unwrap_or(0) * 1000;
        let (name, remote) = if let Some(name) = refname.strip_prefix("refs/heads/") {
            (name, false)
        } else if let Some(name) = refname.strip_prefix("refs/remotes/") {
            (name, true)
        } else {
            continue;
        };
        let branch = GitBranch {
            reference: refname.to_owned(),
            name: name.to_owned(),
            remote,
            committed_ms,
        };
        if remote {
            remote_branches.push(branch)
        } else {
            local.push(branch)
        }
    }
    local.extend(remote_branches);
    let head = git(host, &project.path, &["symbolic-ref", "-q", "HEAD"]).await?;
    let current = head
        .success()
        .then(|| String::from_utf8_lossy(&head.stdout).trim().to_owned())
        .filter(|r| r.starts_with("refs/heads/"));
    Ok(ProjectBranches {
        project_id: project.id.clone(),
        current,
        branches: local,
    })
}

pub(crate) async fn current_branch(host: &Host, path: &str) -> Result<Option<String>> {
    let result = git(host, path, &["symbolic-ref", "--quiet", "--short", "HEAD"]).await?;
    match result.code {
        Some(0) => String::from_utf8(result.stdout).map(|branch| Some(branch.trim().to_owned()))
            .map_err(|_| Failure::input("git_output_invalid", "Git branch output was not UTF-8.")),
        Some(1) => Ok(None),
        _ => Err(git_failure(&result)),
    }
}

/// One fresh full-untracked status supplies both changes and local branch facts.
#[derive(Debug)]
pub(crate) struct LocalStatus {
    pub git: noli_ui_api::WorkspaceGitState,
    files: Vec<FileChange>,
}

pub(crate) async fn local_status(host: &Host, root: &str) -> Result<LocalStatus> {
    let out = git(host, root, &["status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all"]).await?;
    if !out.success() {
        // A missing/inaccessible directory is an error, not a non-Git observation.
        let (is_git, _) = observe_git(host, root).await?;
        if is_git { return Err(git_failure(&out)); }
        return Ok(LocalStatus { git: empty_git(), files: Vec::new() });
    }
    let mut state = empty_git();
    state.is_git = true;
    let mut files = Vec::new();
    let mut fields = out.stdout.split(|b| *b == 0);
    while let Some(field) = fields.next() {
        if let Some(value) = field.strip_prefix(b"# branch.oid ") {
            if value != b"(initial)" {
                state.head = Some(String::from_utf8_lossy(value).into_owned());
                state.has_commits = true;
            }
        } else if let Some(value) = field.strip_prefix(b"# branch.head ") {
            if value != b"(detached)" { state.branch = Some(String::from_utf8_lossy(value).into_owned()); }
        } else if let Some(value) = field.strip_prefix(b"# branch.upstream ") {
            state.upstream = Some(String::from_utf8_lossy(value).into_owned());
        } else if let Some(value) = field.strip_prefix(b"# branch.ab ") {
            let text = String::from_utf8_lossy(value);
            let mut counts = text.split_whitespace();
            state.ahead = counts.next().and_then(|v| v.strip_prefix('+')).and_then(|v| v.parse().ok()).unwrap_or(0);
            state.behind = counts.next().and_then(|v| v.strip_prefix('-')).and_then(|v| v.parse().ok()).unwrap_or(0);
        } else if let Some(path) = field.strip_prefix(b"? ") {
            files.push(FileChange { path: String::from_utf8_lossy(path).into_owned(), kind: FileChangeKind::Untracked, additions: 0, deletions: 0 });
        } else if matches!(field.first(), Some(b'1' | b'2' | b'u')) {
            let spaces = match field[0] { b'1' => 8, b'2' => 9, _ => 10 };
            let mut parts = field.splitn(spaces + 1, |b| *b == b' ');
            parts.next();
            let xy = parts.next().ok_or_else(|| Failure::input("git_output_invalid", "Git status record is incomplete."))?;
            let path = parts.last().ok_or_else(|| Failure::input("git_output_invalid", "Git status path is missing."))?;
            let renamed = field[0] == b'2';
            if renamed { fields.next().ok_or_else(|| Failure::input("git_output_invalid", "Git rename source is missing."))?; }
            let kind = if renamed { FileChangeKind::Renamed }
                else if xy.contains(&b'D') { FileChangeKind::Deleted }
                else if xy.contains(&b'A') { FileChangeKind::Added }
                else { FileChangeKind::Modified };
            files.push(FileChange { path: String::from_utf8_lossy(path).into_owned(), kind, additions: 0, deletions: 0 });
        }
    }
    state.dirty = !files.is_empty();
    Ok(LocalStatus { git: state, files })
}

fn empty_git() -> noli_ui_api::WorkspaceGitState {
    noli_ui_api::WorkspaceGitState { is_git: false, has_commits: false, head: None, branch: None,
        default_branch: None, upstream: None, ahead: 0, behind: 0, dirty: false, remotes: Vec::new(),
        target: None, error: None, checked_ms: crate::reactor::now_ms() }
}

/// Hash actual diff contents: same-size edits must still invalidate a selected diff.
pub(crate) async fn change_contents(host: &Host, root: &str, status: &mut LocalStatus) -> Result<(Vec<FileChange>, String)> {
    let mut digest = Sha256::new();
    if !status.files.is_empty() {
        let base = if status.git.has_commits { "HEAD" } else { "--cached" };
        let nums = git_checked(host, root, &["diff", "--numstat", "--patch", "--binary", "--no-ext-diff", "--no-textconv", "-z", base, "--"]).await?;
        digest.update(&nums.stdout);
        let stats = numstat(&nums.stdout);
        for file in &mut status.files {
            if let Some(&(add, del)) = stats.get(&file.path) { file.additions = add; file.deletions = del; }
        }
        let to_count: Vec<String> = status.files.iter().filter(|f| matches!(f.kind, FileChangeKind::Untracked)
            || (!status.git.has_commits && !matches!(f.kind, FileChangeKind::Deleted))).map(|f| f.path.clone()).collect();
        if !to_count.is_empty() {
            let counts = line_counts(host, root, &to_count, &mut digest).await?;
            for file in &mut status.files {
                if let Some(lines) = counts.get(&file.path) { file.additions = *lines; file.deletions = 0; }
            }
        }
    }
    Ok((std::mem::take(&mut status.files), format!("{:x}", digest.finalize())))
}

/// Lines in each new file, from `git diff --no-index --numstat` (binary
/// files count 0), one Git per file with a few at a time. Paths come from
/// `git status`, so they are inside the workspace; Git reads a symlink's
/// target text, never follows it.
async fn line_counts(host: &Host, root: &str, paths: &[String], digest: &mut Sha256) -> Result<HashMap<String, u32>> {
    let mut counts = HashMap::new();
    for batch in paths.chunks(COUNT_PARALLEL) {
        // `join_all` keeps the order, so the digest is the same for every run.
        for out in futures::future::join_all(batch.iter().map(|path| new_file_diff(host, root, path))).await {
            let out = out?;
            // --no-index exits 1 when the files differ.
            if !matches!(out.code, Some(0 | 1)) {
                return Err(git_failure(&out));
            }
            digest.update(&out.stdout);
            digest.update([0]);
            // The leading numstat record has the old and new paths, NUL-separated.
            let mut fields = out.stdout.split(|b| *b == 0);
            let (Some(stat), Some(_), Some(path)) = (fields.next(), fields.next(), fields.next()) else { continue };
            let added = String::from_utf8_lossy(stat).split('\t').next().and_then(|n| n.parse().ok()).unwrap_or(0);
            counts.insert(String::from_utf8_lossy(path).into_owned(), added);
        }
    }
    Ok(counts)
}

/// `git diff --no-index` of a new file against nothing: its numstat record,
/// then its patch.
async fn new_file_diff(host: &Host, root: &str, path: &str) -> Result<ExecOutput> {
    git(host, root, &["diff", "--no-index", "--numstat", "--patch", "--binary", "--no-ext-diff", "--no-textconv", "-z", "--", "/dev/null", path]).await
}

pub(crate) async fn diff(host: &Host, root: &str, relative: &str) -> Result<FileDiff> {
    check_relative(relative)?;
    ensure_inside(root, relative).await?;
    let head = has_head(host, root).await?;
    let tracked = git(host, root, &["ls-files", "--error-unmatch", "--", relative]).await?;
    let no_index = !head || !tracked.success();
    let result = if no_index {
        let path = workspace_path(root, relative);
        // A dangling link still exists: Git shows its target text.
        if !worktree_fs(move || Ok(std::fs::symlink_metadata(path).is_ok())).await? {
            return Err(Failure::input("file_missing", "The file no longer exists."));
        }
        git(
            host,
            root,
            &["diff", "--no-index", "--", "/dev/null", relative],
        )
        .await?
    } else {
        git(host, root, &["diff", "HEAD", "--", relative]).await?
    };
    // --no-index returns 1 when files differ.
    if !result.success() && !(no_index && result.code == Some(1)) {
        return Err(git_failure(&result));
    }
    let diff = String::from_utf8_lossy(&result.stdout).into_owned();
    let binary = diff.contains("Binary files ") || diff.contains("GIT binary patch");
    Ok(FileDiff {
        path: relative.to_owned(),
        diff: if binary { String::new() } else { diff },
        binary,
    })
}

/// Rejects empty and absolute paths and any `..` component. Paths are Git's,
/// `/`-separated; Windows also refuses `\` (another separator) and `:` (a
/// drive or an alternate data stream).
fn check_relative(relative: &str) -> Result<()> {
    let bad = relative.is_empty()
        || relative.starts_with('/')
        || relative.contains('\0')
        || (cfg!(windows) && relative.contains(['\\', ':']))
        || relative.split('/').any(|c| c == "..");
    if bad {
        return Err(Failure::input(
            "path_outside_workspace",
            "Choose a file inside the workspace.",
        ));
    }
    Ok(())
}

/// `root` joined with the checked, `/`-separated `relative` one component
/// at a time, so the separators are right even under a `\\?\` root.
fn workspace_path(root: &str, relative: &str) -> PathBuf {
    let mut path = PathBuf::from(root);
    path.extend(relative.split('/').filter(|part| !part.is_empty() && *part != "."));
    path
}

/// Resolves the nearest existing ancestor of `relative` under `root`
/// (following links, including one at the path itself) and refuses it
/// unless it is inside the resolved root. This catches a deleted file under
/// a linked parent too.
async fn ensure_inside(root: &str, relative: &str) -> Result<()> {
    let outside = || Failure::input(
        "path_outside_workspace",
        "The path points outside the workspace.",
    );
    let mut path = workspace_path(root, relative);
    let root = PathBuf::from(root);
    worktree_fs(move || {
        let root = std::fs::canonicalize(&root)
            .map_err(|error| workspace_failure("check the path", &error.to_string(), None))?;
        while std::fs::symlink_metadata(&path).is_err() {
            if !path.pop() {
                return Err(outside());
            }
        }
        let resolved = resolve_links(path).ok_or_else(outside)?;
        if resolved.starts_with(&root) { Ok(()) } else { Err(outside()) }
    })
    .await
}

/// Links a path may pass through before it counts as a loop, as Linux's
/// `ELOOP` limit.
const LINK_HOPS: usize = 40;

/// `path` with every link followed, as GNU `realpath` resolves it: only the
/// final component may be missing, so a dangling link resolves to where its
/// target would be. `None` for a loop or a missing parent.
fn resolve_links(mut path: PathBuf) -> Option<PathBuf> {
    for _ in 0..LINK_HOPS {
        if let Ok(resolved) = std::fs::canonicalize(&path) {
            return Some(resolved);
        }
        match std::fs::symlink_metadata(&path) {
            // A link to something missing: follow it by hand.
            Ok(found) if found.file_type().is_symlink() => {
                let target = std::fs::read_link(&path).ok()?;
                path = path.parent()?.join(target);
            }
            Ok(_) => return None,
            Err(_) => {
                let name = path.file_name()?.to_owned();
                return std::fs::canonicalize(path.parent()?).ok().map(|parent| parent.join(name));
            }
        }
    }
    None
}

fn numstat(data: &[u8]) -> HashMap<String, (u32, u32)> {
    let fields = data.split(|b| *b == 0).collect::<Vec<_>>();
    let mut out = HashMap::new();
    let mut i = 0;
    while i < fields.len() {
        let field = String::from_utf8_lossy(fields[i]);
        if fields[i].is_empty() { break; } // --numstat --patch separates stats with an empty record.
        i += 1;
        let mut parts = field.splitn(3, '\t');
        let add = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let del = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let Some(path) = parts.next() else { continue };
        let path = if path.is_empty() {
            // Rename: empty path, then old\0new\0.
            if i + 1 >= fields.len() {
                break;
            }
            let path = String::from_utf8_lossy(fields[i + 1]).into_owned();
            i += 2;
            path
        } else {
            path.to_owned()
        };
        out.insert(path, (add, del));
    }
    out
}


pub(crate) async fn observe_git(host: &Host, path: &str) -> Result<(bool, Option<String>)> {
    let probe = git(host, path, &["rev-parse", "--is-inside-work-tree"]).await?;
    if !probe.success() {
        let error = String::from_utf8_lossy(&probe.stderr);
        if error.contains("not a git repository") { return Ok((false, None)); }
        return Err(workspace_failure("observe Git repository", error.trim(), probe.code));
    }
    let head = git(host, path, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).await?;
    let default = if head.success() {
        String::from_utf8_lossy(&head.stdout).trim().strip_prefix("origin/").map(str::to_owned)
    } else { None };
    Ok((true, default))
}
async fn has_head(host: &Host, root: &str) -> Result<bool> {
    Ok(git(host, root, &["rev-parse", "--verify", "HEAD"])
        .await?
        .success())
}

/// Filenames are literal, not pathspec globs; prompts never become command
/// arguments. Git must not launch a pager or credential prompt.
fn git_env() -> Vec<(String, String)> {
    vec![
        ("GIT_LITERAL_PATHSPECS".into(), "1".into()),
        ("GIT_TERMINAL_PROMPT".into(), "0".into()),
        ("GIT_PAGER".into(), "cat".into()),
    ]
}

pub(crate) async fn git(host: &Host, root: &str, args: &[&str]) -> Result<ExecOutput> {
    #[cfg(test)]
    git_hold::enter(root, args).await;
    let mut exec = Exec::new("git", args.iter().copied());
    exec.cwd = Some(root.to_owned());
    exec.env = git_env();
    exec.timeout = GIT_TIMEOUT;
    exec.max_output = GIT_OUTPUT;
    let out = run(host, exec).await?;
    if out.code == Some(127) && out.stderr.starts_with(b"noli-host: command not found") {
        return Err(Failure::Other {
            class: noli_ui_api::ErrorClass::Workspace,
            code: "git_missing",
            message: "Git was not found on this machine.".into(),
        });
    }
    Ok(out)
}

pub(crate) async fn git_checked(host: &Host, root: &str, args: &[&str]) -> Result<ExecOutput> {
    let out = git(host, root, args).await?;
    if out.success() {
        Ok(out)
    } else {
        Err(git_failure(&out))
    }
}

/// Keep generated text on stdin, not in process arguments or a temporary file.
/// The commit records exactly the index the caller selected and described.
/// Older Git (Apple Git 2.37.1 on macOS 12, for one) applies the presentation
/// setting `diff.ignoreSubmodules=all` to commit's "anything staged?" check
/// and refuses a staged gitlink change, printing status to stdout and exiting
/// 1, so that setting is overridden for this command.
pub(crate) async fn commit_message(host: &Host, root: &str, message: String) -> Result<()> {
    let mut exec = Exec::new("git", ["-c", "diff.ignoreSubmodules=none", "commit", "--file=-"]);
    exec.cwd = Some(root.to_owned());
    exec.env = git_env();
    exec.stdin = Some(message.into_bytes());
    exec.timeout = GIT_TIMEOUT;
    exec.max_output = GIT_OUTPUT;
    let out = run(host, exec).await?;
    if out.success() { Ok(()) } else { Err(git_failure(&out)) }
}

async fn run(host: &Host, exec: Exec) -> Result<ExecOutput> {
    let out = host.exec(exec).await.map_err(host_failure)?;
    if out.timed_out {
        return Err(Failure::Other {
            class: noli_ui_api::ErrorClass::Workspace,
            code: "command_timeout",
            message: "A workspace command did not finish in time.".into(),
        });
    }
    if out.truncated {
        return Err(Failure::other(noli_ui_api::ErrorClass::Workspace, "git_output_limit", "Workspace observation exceeded its output limit; no partial state was accepted."));
    }
    Ok(out)
}

fn git_failure(out: &ExecOutput) -> Failure {
    Failure::Other {
        class: noli_ui_api::ErrorClass::Workspace,
        code: "git_failed",
        message: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
    }
}

fn workspace_failure(what: &str, stderr: &str, code: Option<i32>) -> Failure {
    let detail = if stderr.is_empty() {
        format!("exit code {code:?}")
    } else {
        stderr.to_owned()
    };
    Failure::Other {
        class: noli_ui_api::ErrorClass::Workspace,
        code: "workspace_failed",
        message: format!("Could not {what}: {detail}"),
    }
}

/// Test-only gate in front of a real Git subprocess. A registration holds the
/// first invocation of each named subcommand in one repository until released,
/// so lock-scope tests can prove which gates are free while Git is running.
#[cfg(test)]
pub(crate) mod git_hold {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, LazyLock};
    use parking_lot::Mutex;

    struct Step { command: &'static str, armed: AtomicBool, calls: AtomicUsize, entered: tokio::sync::Notify, release: tokio::sync::Semaphore }
    static HOLDS: LazyLock<Mutex<HashMap<PathBuf, Arc<Vec<Step>>>>> = LazyLock::new(Default::default);

    pub(crate) struct Registration { root: PathBuf, steps: Arc<Vec<Step>> }
    impl Registration {
        fn step(&self, command: &str) -> &Step {
            self.steps.iter().find(|step| step.command == command).unwrap_or_else(|| panic!("{command} is not held"))
        }
        pub(crate) async fn entered(&self, command: &str) {
            tokio::time::timeout(std::time::Duration::from_secs(20), self.step(command).entered.notified()).await
                .unwrap_or_else(|_| panic!("git {command} was never reached"));
        }
        pub(crate) fn release(&self, command: &str) { self.step(command).release.add_permits(1); }
        /// Every invocation of `command` in this repository, held or not.
        pub(crate) fn calls(&self, command: &str) -> usize { self.step(command).calls.load(Ordering::SeqCst) }
    }
    impl Drop for Registration {
        fn drop(&mut self) {
            HOLDS.lock().remove(&self.root);
            for step in self.steps.iter() { step.release.add_permits(1); }
        }
    }

    /// Count matching invocations without holding any of them.
    pub(crate) fn count(root: &Path, commands: &[&'static str]) -> Registration {
        let registration = hold(root, commands);
        for step in registration.steps.iter() { step.armed.store(false, Ordering::SeqCst); }
        registration
    }

    pub(crate) fn hold(root: &Path, commands: &[&'static str]) -> Registration {
        let steps = Arc::new(commands.iter().map(|command| Step {
            command, armed: AtomicBool::new(true), calls: AtomicUsize::new(0), entered: tokio::sync::Notify::new(), release: tokio::sync::Semaphore::new(0),
        }).collect::<Vec<_>>());
        let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
        assert!(HOLDS.lock().insert(root.clone(), steps.clone()).is_none(), "one git hold per repository");
        Registration { root, steps }
    }

    pub(super) async fn enter(root: &str, args: &[&str]) {
        let steps = {
            let holds = HOLDS.lock();
            if holds.is_empty() { return; }
            let root = std::fs::canonicalize(root).unwrap_or_else(|_| PathBuf::from(root));
            match holds.get(&root) { Some(steps) => steps.clone(), None => return }
        };
        for step in steps.iter().filter(|step| args.contains(&step.command)) {
            step.calls.fetch_add(1, Ordering::SeqCst);
            if !step.armed.swap(false, Ordering::SeqCst) { continue; }
            step.entered.notify_one();
            if let Ok(permit) = step.release.acquire().await { permit.forget(); }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn durable_worktree_filesystem_work_uses_the_blocking_pool() {
        let async_worker = std::thread::current().id();
        worktree_fs(move || {
            assert_ne!(std::thread::current().id(), async_worker, "durability work must not run on the async worker");
            let marker = tempfile::NamedTempFile::new().map_err(Failure::workspace_io)?;
            marker.as_file().sync_all().map_err(Failure::workspace_io)
        }).await.unwrap();
    }

    fn search(root: &Path, query: &str) -> WorkspaceFileSearch {
        search_files_with_limits(root, query, SEARCH_ENTRIES, SEARCH_DEPTH, Duration::from_secs(5))
            .expect("search")
    }

    fn write_file(root: &Path, path: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, "body must never be needed by filename search").expect("write");
    }

    #[test]
    fn file_search_preserves_spaces_dotfiles_and_literal_queries_without_git() {
        let root = temp();
        for path in ["docs/My notes [draft].md", ".env", ".config/settings.json", "a..b.txt", "café.md", "$(touch sentinel).txt"] {
            write_file(&root, path);
        }
        for (query, expected) in [
            ("My notes [draft]", "docs/My notes [draft].md"),
            (".env", ".env"),
            ("settings.json", ".config/settings.json"),
            ("café", "café.md"),
            ("$(touch sentinel)", "$(touch sentinel).txt"),
        ] {
            let result = search(&root, query);
            assert_eq!(result.paths, [expected], "{query}");
            assert!(!result.truncated);
        }
        assert_eq!(search(&root, "..").paths.first().map(String::as_str), Some("a..b.txt"));
        assert!(search(&root, "../outside").paths.is_empty());
        assert!(search(&root, "*.md").paths.is_empty(), "queries are not globs");
        assert!(search(&root, "docs").paths.iter().all(|path| !path.ends_with('/')));
        assert_eq!(search(&root, "").paths.len(), 6);
        assert!(!root.join("sentinel").exists());
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn file_search_ranks_exact_prefix_substring_path_then_fuzzy_deterministically() {
        let root = temp();
        // Deliberately create these in the opposite order from expected output.
        for path in ["src/zz.rs", "f-o-o.rs", "src/foo.rs", "foobar.rs", "afoo.rs", "foo"] {
            write_file(&root, path);
        }
        let expected = ["foo", "foobar.rs", "src/foo.rs", "afoo.rs", "f-o-o.rs"];
        assert_eq!(search(&root, "FOO").paths, expected);
        assert_eq!(search(&root, "foo").paths, expected);
        assert_eq!(search(&root, "src/foo").paths, ["src/foo.rs"]);
        assert_eq!(search(&root, "frs").paths, ["src/foo.rs", "afoo.rs", "f-o-o.rs", "foobar.rs"]);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn file_search_excludes_links_special_files_and_named_generated_directories() {
        let root = temp();
        let outside = temp();
        write_file(&outside, "secret.txt");
        write_file(&root, "safe/visible.txt");
        for name in SEARCH_SKIP_DIRS { write_file(&root, &format!("nested/{name}/hidden.txt")); }
        // A regular file with an excluded directory name remains searchable.
        write_file(&root, "vendor");
        link_dir(&outside, &root.join("escape"));
        link_dir(&root.join("safe"), &root.join("inside"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("secret.txt")).expect("link");
            nix::unistd::mkfifo(&root.join("fifo"), nix::sys::stat::Mode::S_IRUSR).expect("fifo");
        }
        let result = search(&root, "");
        assert_eq!(result.paths, ["vendor", "safe/visible.txt"]);
        assert!(!result.truncated);
        // Windows: the `\\?\` form of the root searches the same tree.
        assert_eq!(search(&std::fs::canonicalize(&root).expect("canonical"), "").paths, result.paths);
        assert!(search_files(&root.join("escape"), "").is_err());
        assert!(search_files(&root.join("escape").join("child"), "").is_err());
        assert!(search_files(&root.join("missing"), "").is_err());
        assert!(search_files(Path::new("relative"), "").is_err());
        std::fs::remove_dir_all(root).expect("cleanup");
        std::fs::remove_dir_all(outside).expect("cleanup");
    }

    #[test]
    fn file_search_bounds_query_results_entries_depth_time_and_paths() {
        let root = temp();
        for index in 0..SEARCH_RESULTS + 5 { write_file(&root, &format!("file-{index:03}.txt")); }
        let result = search(&root, "");
        assert_eq!(result.paths.len(), SEARCH_RESULTS);
        assert_eq!(result.paths.first().map(String::as_str), Some("file-000.txt"));
        assert_eq!(result.paths.last().map(String::as_str), Some("file-079.txt"));
        assert!(result.truncated);
        let capped = search_files_with_limits(&root, "", 3, SEARCH_DEPTH, Duration::from_secs(5)).expect("cap");
        assert!(capped.paths.len() <= 3);
        assert!(capped.truncated);
        let timed = search_files_with_limits(&root, "", SEARCH_ENTRIES, SEARCH_DEPTH, Duration::ZERO).expect("time");
        assert!(timed.paths.is_empty() && timed.truncated);
        assert!(search_files(&root, &"é".repeat(129)).is_err());
        assert!(search_files(&root, "nul\0query").is_err());
        assert!(search_files_with_limits(&root, &"a".repeat(256), 0, 0, Duration::ZERO).is_ok());
        std::fs::remove_dir_all(root).expect("cleanup");

        let root = temp();
        write_file(&root, "root.txt");
        write_file(&root, "one/visible.txt");
        write_file(&root, "one/two/hidden.txt");
        let shallow = search_files_with_limits(&root, "", SEARCH_ENTRIES, 1, Duration::from_secs(5)).expect("depth");
        assert_eq!(shallow.paths, ["root.txt", "one/visible.txt"]);
        assert!(shallow.truncated);
        // Long relative names stay bounded even on filesystems permitting long
        // descriptor-relative paths beyond their ambient PATH_MAX.
        let mut directory = search_root(&root).expect("root");
        for _ in 0..18 {
            let name = "x".repeat(240);
            directory.create_dir(&name).expect("mkdir");
            directory = directory.open_dir_nofollow(&name).expect("child");
        }
        directory.write("long.txt", b"body").expect("write");
        let bounded = search(&root, "");
        assert!(bounded.paths.iter().all(|path| path.len() <= SEARCH_PATH_BYTES));
        assert!(!bounded.paths.iter().any(|path| path.ends_with("long.txt")));
        assert!(bounded.truncated);
        // Windows can't delete a folder this handle still holds open.
        drop(directory);
        std::fs::remove_dir_all(root).expect("cleanup");
    }
    /// A new folder by its canonical path, as a user types it (no `\\?\` on
    /// Windows, which Git can't take as a working directory).
    fn temp() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("noli-ws-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        canonical_path(&dir).expect("canonical")
    }

    /// A directory link: a symbolic link on Unix, a junction (no privilege
    /// needed) on Windows.
    fn link_dir(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).expect("link");
        #[cfg(windows)]
        {
            let made = std::process::Command::new("cmd").arg("/c").arg("mklink").arg("/J")
                .arg(dunce::simplified(link)).arg(dunce::simplified(target)).output().expect("mklink");
            assert!(made.status.success(), "{made:?}");
        }
    }

    #[tokio::test]
    async fn path_checks_reject_escapes_through_dots_and_links() {
        let root = temp();
        let outside = temp();
        std::fs::create_dir(root.join("dir")).expect("mkdir");
        link_dir(&outside, &root.join("out"));
        link_dir(&root.join("dir"), &root.join("in"));
        // Dangling links: `lnk` to a missing file outside, `pending` to a
        // missing file inside (through `in`, so followed twice), `loop` to
        // itself.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(outside.join("f"), root.join("lnk")).expect("link");
            symlink("in/missing.txt", root.join("pending")).expect("link");
            symlink("loop", root.join("loop")).expect("link");
        }
        let root_s = root.to_str().expect("utf8");
        for bad in ["", "/etc/passwd", "../x", "dir/../../x"] {
            assert!(check_relative(bad).is_err(), "{bad}");
        }
        #[cfg(windows)]
        for bad in [r"dir\..\..\x", r"C:\Windows\win.ini", "C:x", "file.txt:stream"] {
            assert!(check_relative(bad).is_err(), "{bad}");
        }
        let mut cases = vec![
            ("dir/new.txt", true),
            ("in/new.txt", true),
            ("a/b/c.txt", true),
            ("out/deleted.txt", false),
            ("out", false),
        ];
        if cfg!(unix) {
            cases.extend([("lnk", false), ("pending", true), ("loop", false)]);
        }
        for (rel, ok) in cases {
            let result = ensure_inside(root_s, rel).await;
            assert_eq!(result.is_ok(), ok, "{rel}: {result:?}");
        }
        // Windows: the `\\?\` form of the root is checked the same way.
        let verbatim = std::fs::canonicalize(&root).expect("canonical").to_str().expect("utf8").to_owned();
        assert!(ensure_inside(&verbatim, "in/new.txt").await.is_ok());
        assert!(ensure_inside(&verbatim, "out/deleted.txt").await.is_err());
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(outside);
    }

    fn code(error: Failure) -> String {
        error.to_ui("test").code
    }

    /// Adding a folder, its Git status, new-file line counts and a new file's
    /// diff: filesystem calls and Git with arguments, no `sh`.
    #[tokio::test]
    async fn project_folders_open_create_status_and_diff_without_a_shell() {
        let host = Host::local();
        let root = temp();
        let created = root.join("created");
        let folder = project_folder(&host, created.to_str().expect("utf8"), true).await.expect("create");
        assert!(folder.is_git);
        assert_eq!(folder.name, "created");
        assert_eq!(Path::new(&folder.path), canonical_path(&created).expect("canonical"));
        assert!(!folder.path.starts_with(r"\\?\"), "{}", folder.path);
        let opened = project_folder(&host, &format!("  {}  ", created.display()), false).await.expect("open");
        assert_eq!(opened.path, folder.path);

        std::fs::write(root.join("file.txt"), "x").expect("write");
        let missing_parent = root.join("missing").join("child");
        let file = root.join("file.txt");
        let mut cases = vec![
            (created.to_str().expect("utf8"), true, "path_exists"),
            (missing_parent.to_str().expect("utf8"), true, "parent_missing"),
            (missing_parent.to_str().expect("utf8"), false, "folder_missing"),
            (file.to_str().expect("utf8"), false, "not_a_folder"),
            ("relative/path", false, "invalid_path"),
            ("~nobody", false, "invalid_path"),
            ("", false, "invalid_path"),
        ];
        // Windows resolves `missing\..` to its parent before Noli sees it.
        let dotted = root.join("missing").join("..");
        if cfg!(unix) {
            cases.push((dotted.to_str().expect("utf8"), true, "invalid_path"));
        }
        for (path, create, expected) in cases {
            let error = project_folder(&host, path, create).await.expect_err(path);
            assert_eq!(code(error), expected, "{path}");
        }
        #[cfg(windows)]
        assert_eq!(code(project_folder(&host, "/no-drive", false).await.expect_err("rooted")), "invalid_path");
        let home = project_folder(&host, "~", false).await.expect("home");
        assert_eq!(Path::new(&home.path), canonical_path(&crate::paths::home_dir().expect("home")).expect("canonical home"));

        let checkout = Path::new(&folder.path);
        std::fs::write(checkout.join("notes.txt"), "one\ntwo\n").expect("write");
        std::fs::create_dir(checkout.join("docs")).expect("mkdir");
        std::fs::write(checkout.join("docs").join("a.md"), "x\n").expect("write");
        let mut status = local_status(&host, &folder.path).await.expect("status");
        assert!(status.git.is_git && status.git.dirty);
        let (files, digest) = change_contents(&host, &folder.path, &mut status).await.expect("counts");
        let lines: HashMap<&str, u32> = files.iter().map(|file| (file.path.as_str(), file.additions)).collect();
        assert_eq!(lines, HashMap::from([("notes.txt", 2), ("docs/a.md", 1)]));
        let mut again = local_status(&host, &folder.path).await.expect("status");
        assert_eq!(change_contents(&host, &folder.path, &mut again).await.expect("counts").1, digest);
        let shown = diff(&host, &folder.path, "docs/a.md").await.expect("diff");
        assert!(shown.diff.contains("+x"), "{}", shown.diff);
        assert_eq!(code(diff(&host, &folder.path, "gone.txt").await.expect_err("gone")), "file_missing");
        // A new link to a file not yet written inside the checkout shows its
        // target text, as it did through `realpath`.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("pending.txt", checkout.join("link")).expect("link");
            let shown = diff(&host, &folder.path, "link").await.expect("dangling link diff");
            assert!(shown.diff.contains("+pending.txt"), "{}", shown.diff);
        }
        std::fs::remove_dir_all(root).expect("cleanup");
    }
    #[tokio::test]
    async fn external_init_discovers_branch_without_inventing_default() {
        let host = Host::local();
        let root = temp();
        let path = root.to_str().expect("utf8");
        assert_eq!(observe_git(&host, path).await.expect("plain folder"), (false, None));
        git_checked(&host, path, &["init", "--initial-branch=feature/late"]).await.expect("init");
        assert_eq!(observe_git(&host, path).await.expect("git"), (true, None));
        assert_eq!(current_branch(&host, path).await.expect("branch").as_deref(), Some("feature/late"));
        git_checked(&host, path, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/trunk"]).await.expect("remote HEAD");
        assert_eq!(observe_git(&host, path).await.expect("default"), (true, Some("trunk".into())));
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[tokio::test]
    async fn discovery_error_is_not_a_non_git_observation() {
        let host = Host::local();
        let root = temp();
        let missing = root.join("missing");
        let error = observe_git(&host, missing.to_str().expect("utf8")).await.unwrap_err().to_ui("test");
        assert_eq!(error.class, noli_ui_api::ErrorClass::Workspace);
        assert_eq!(error.code, "working_directory_unavailable");
        assert!(error.message.contains(missing.to_str().unwrap()));
        assert!(!missing.exists(), "read-only observation must not recreate a removed workspace");
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    /// The population fence is created and fsynced on the blocking pool, never
    /// on the async worker running thread creation (PERFORMANCE.md section 4).
    #[tokio::test]
    async fn worktree_fence_durability_runs_off_the_async_worker() {
        let host = Host::local();
        let root = temp();
        let repository = root.join("repository");
        std::fs::create_dir(&repository).expect("mkdir");
        let repository = repository.to_str().expect("utf8");
        git_checked(&host, repository, &["init", "--initial-branch=main"]).await.expect("init");
        git_checked(&host, repository, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false",
            "commit", "--allow-empty", "-m", "Baseline"]).await.expect("commit");
        let worktree = root.join("worktree");
        let worktree = worktree.to_str().expect("utf8");
        create_worktree(&host, repository, worktree, &["worktree", "add", "-b", "noli/fence", worktree, "HEAD"], Some("noli/fence"), SubmodulePolicy::Skip)
            .await.expect("create");
        let synced = FENCE_SYNC_THREADS.lock().remove(&population_marker(worktree)).expect("the fence was made durable");
        assert_ne!(synced, std::thread::current().id(), "the fence fsync ran on the async worker");
        assert!(!population_marker(worktree).exists());
        assert!(Path::new(worktree).join(".git").exists());
        std::fs::remove_dir_all(root).expect("cleanup");
    }
}
