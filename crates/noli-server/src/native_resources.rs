//! File-backed OMP resources. Only explicit private roots are capabilities;
//! project, imported, bundled and plugin-cache files are never mutation targets.
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::Dir;
use fs2::FileExt;
use noli_ui_api::{NativeResource, NativeResourceKind};
use sha2::{Digest, Sha256};

pub const MAX_RESOURCE_BYTES: usize = 1024 * 1024;
const MAX_INVENTORY_FILES: usize = 2048;
const MAX_ASSET_DEPTH: usize = 12;

#[derive(Debug, Clone)]
pub struct NativeResourceRoots {
    pub agent: PathBuf,
    pub config: PathBuf,
    pub data: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub struct NativeValidation {
    pub diagnostics: Vec<String>,
    pub protected: bool,
    pub executable: bool,
    pub name: Option<String>,
}

/// Validation must use the installed native schemas/parsers, without discovery,
/// imports, module execution, secret expansion or credential resolution.
#[async_trait::async_trait]
pub trait NativeResourceValidator: Send + Sync + std::fmt::Debug {
    async fn validate(&self, kind: &NativeResourceKind, path: &str, content: &str)
        -> Result<NativeValidation, String>;
}

/// Mutations serialize through the private-root `flock` only (see `write`).
/// A store is built per request, so an in-process mutex would order nothing
/// across requests; `flock` is per open file description and also excludes
/// concurrent writers within this process.
#[derive(Debug)]
pub struct NativeResourceStore {
    roots: NativeResourceRoots,
    validator: Arc<dyn NativeResourceValidator>,
    agent: Dir,
    config: Dir,
    data: Dir,
}

impl NativeResourceStore {
    pub fn new(roots: NativeResourceRoots, validator: Arc<dyn NativeResourceValidator>) -> Result<Self, String> {
        fn open(path: &Path) -> Result<Dir, String> {
            if !path.is_absolute() { return Err("Native resource roots must be absolute private paths".into()); }
            // The runtime creates and owns these roots. Do not create arbitrary
            // caller-supplied directories or follow a symlink at this boundary.
            let metadata = std::fs::symlink_metadata(path).map_err(|_| "Private profile root is unavailable")?;
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Err("Private profile root must be a real directory".into());
            }
            Dir::open_ambient_dir(path, cap_std::ambient_authority()).map_err(|_| "Cannot open private profile root".into())
        }
        Ok(Self { agent: open(&roots.agent)?, config: open(&roots.config)?, data: open(&roots.data)?,
            roots, validator })
    }

    fn target<'a>(&'a self, kind: &NativeResourceKind, identity: &str) -> Result<(&'a Dir, PathBuf), String> {
        let (scope, relative) = identity.split_once('/').ok_or("Resource identity must include agent/, config/ or data/")?;
        let path = Path::new(relative);
        if relative.is_empty() || relative.contains('\\') || relative.contains('\0') || relative.contains('%')
            || relative.split('/').any(|part| part.is_empty() || part == "." || part == ".." || part.starts_with(".noli-"))
            || !path.components().all(|part| matches!(part, Component::Normal(_))) {
            return Err("Resource paths cannot contain traversal, escapes or absolute components".into());
        }
        if !allowed(kind, scope, relative) { return Err("Resource path does not belong to this native domain".into()); }
        let root = match scope { "agent" => &self.agent, "config" => &self.config, "data" => &self.data,
            _ => return Err("Unknown resource scope".into()) };
        check_components(root, path)?;
        Ok((root, path.to_owned()))
    }

    fn legacy_unapplied(kind: &NativeResourceKind, identity: &str) -> bool {
        identity.starts_with("config/") && matches!(kind, NativeResourceKind::Context | NativeResourceKind::Lsp | NativeResourceKind::Dap)
    }

    /// Validate a candidate before it enters a portable content journal.
    /// Machine-local reference classification remains the sync policy's job.
    pub async fn validate_portable(&self, kind: &NativeResourceKind, identity: &str, content: &str) -> Result<(), String> {
        self.target(kind, identity)?;
        if Self::legacy_unapplied(kind, identity) { return Err("This legacy config copy is not loaded by the native runtime and cannot synchronize".into()); }
        if intrinsically_protected(kind) || executable_kind(kind) || matches!(kind, NativeResourceKind::Marketplaces) {
            return Err("Protected or executable native domains cannot enter portable content sync".into());
        }
        if content.len() > MAX_RESOURCE_BYTES { return Err("Native resource exceeds the 1 MiB limit".into()); }
        let validation = self.validator.validate(kind, identity, content).await?;
        if validation.protected || validation.executable || !validation.diagnostics.is_empty() {
            return Err("Native content is protected, executable or invalid and cannot enter portable sync".into());
        }
        Ok(())
    }

    /// Return an optimistic revision only after proving the existing file is
    /// valid portable text; credential/binary hashes are never exposed here.
    pub async fn revision_optional(&self, kind: &NativeResourceKind, identity: &str) -> Result<Option<String>, String> {
        let (root, path) = self.target(kind, identity)?;
        if intrinsically_protected(kind) || executable_kind(kind) || matches!(kind, NativeResourceKind::Marketplaces) {
            return Err("Protected or executable native domains cannot enter portable content sync".into());
        }
        let Some(bytes) = read_bytes(root, &path)? else { return Ok(None); };
        let content = std::str::from_utf8(&bytes).map_err(|_| "Binary native assets cannot enter portable content sync")?;
        self.validate_portable(kind, identity, content).await?;
        Ok(Some(revision(&bytes)))
    }

    pub async fn inventory(&self, kind: NativeResourceKind) -> Result<Vec<NativeResource>, String> {
        let mut identities = Vec::new();
        // Walk only domain-owned paths, never sessions, databases, node_modules,
        // broker snapshots or foreign/source-tree locations.
        for (scope, root) in [("agent", &self.agent), ("config", &self.config), ("data", &self.data)] {
            for prefix in prefixes(&kind, scope) {
                collect(root, Path::new(prefix), 0, &mut identities, scope, &kind)?;
            }
        }
        identities.sort(); identities.dedup();
        let mut resources = Vec::with_capacity(identities.len());
        for identity in identities {
            let mut resource = self.read(kind.clone(), &identity).await?;
            resource.content = None; // Inventory is never a bulk content/secret export.
            resources.push(resource);
        }
        Ok(resources)
    }

    pub async fn read(&self, kind: NativeResourceKind, identity: &str) -> Result<NativeResource, String> {
        let (root, path) = self.target(&kind, identity)?;
        let bytes = read_bytes(root, &path)?.ok_or("Native resource does not exist")?;
        let protected = intrinsically_protected(&kind);
        let text = std::str::from_utf8(&bytes).ok();
        let validation = if text.is_none() { NativeValidation { protected: true,
            diagnostics: if text.is_none() { vec!["Binary asset content is opaque; replace it through an explicitly trusted native installer.".into()] } else { Vec::new() },
            ..NativeValidation::default() } }
            else { self.validator.validate(&kind, identity, text.unwrap_or_default()).await.unwrap_or_else(|_| NativeValidation {
                diagnostics: vec!["Native validation unavailable; this file has not been validated.".into()],
                protected: true, ..NativeValidation::default()
            }) };
        let mut diagnostics = validation.diagnostics;
        diagnostics.push(lifecycle(&kind).into());
        let legacy = Self::legacy_unapplied(&kind, identity);
        if legacy { diagnostics.push(format!("This older Noli-saved config copy is not loaded by the native runtime. Review it and create agent/{} to apply it; the original copy is preserved for inspection.", path.display())); }
        if validation.protected || protected { diagnostics.push("Protected local content is never returned or exported.".into()); }
        Ok(NativeResource { kind: kind.clone(), path: identity.into(), name: validation.name.unwrap_or_else(||
            path.file_name().unwrap_or_default().to_string_lossy().into_owned()),
            origin: format!("private:{}", identity.split('/').next().unwrap_or("agent")),
            editable: text.is_some() && !protected && !validation.protected && !legacy && !matches!(kind, NativeResourceKind::Plugins | NativeResourceKind::Marketplaces),
            executable: executable_kind(&kind) || validation.executable,
            revision: revision(&bytes), content: if protected || validation.protected { None } else { text.map(str::to_owned) }, diagnostics })
    }

    pub async fn write(&self, kind: NativeResourceKind, identity: &str, content: &str,
        expected: Option<&str>, trust: bool) -> Result<NativeResource, String> {
        if content.len() > MAX_RESOURCE_BYTES { return Err("Native resource exceeds the 1 MiB limit".into()); }
        if matches!(kind, NativeResourceKind::Plugins | NativeResourceKind::Marketplaces) {
            return Err("Use native plugin or marketplace workflows to preserve installer state".into());
        }
        // Reject identity/scope escapes before any SDK parser sees the input.
        self.target(&kind, identity)?;
        if Self::legacy_unapplied(&kind, identity) {
            return Err("This legacy config copy is not a native runtime target; review it and create the corresponding agent/ file instead".into());
        }
        let validation = self.validator.validate(&kind, identity, content).await?;
        if !validation.diagnostics.is_empty() { return Err("Native validation rejected this resource; existing content is unchanged".into()); }
        if (executable_kind(&kind) || validation.executable) && !trust {
            return Err("Explicit local executable trust is required for this resource".into());
        }
        let (root, path) = self.target(&kind, identity)?;
        let root = root.try_clone().map_err(|_| "Cannot open private resource root")?;
        let (commit_path, content, expected) = (path.clone(), content.to_owned(), expected.map(str::to_owned));
        // Blocking pool, never an async worker (PERFORMANCE.md section 4). The
        // staged file is written and fsynced before the private-root lock is
        // taken; the lock spans only the revision recheck and the rename, then
        // the directory fsync runs after it is released (section 3).
        let written = blocking(move || {
            let path = commit_path;
            let current = |root: &Dir| -> Result<Option<Vec<u8>>, String> {
                let previous = read_bytes(root, &path)?;
                match (previous.as_deref(), expected.as_deref()) {
                    (None, None) => Ok(previous),
                    (Some(bytes), Some(expected)) if revision(bytes) == expected => Ok(previous),
                    _ => Err("Native resource revision changed; reload before saving".into()),
                }
            };
            // Unlocked snapshot: a stale revision fails before any staging work.
            current(&root)?;
            let parent = parent_dir(&root, &path, true).map_err(|_| "Cannot open private resource parent without symlinks")?;
            let name = Path::new(path.file_name().ok_or("Native resource filename is missing")?);
            let temp = PathBuf::from(format!(".noli-{}.tmp", uuid::Uuid::new_v4()));
            let result: Result<(), String> = (|| {
                let mut options = cap_std::fs::OpenOptions::new();
                options.write(true).create_new(true).follow(FollowSymlinks::No);
                #[cfg(unix)] { use cap_std::fs::OpenOptionsExt; options.mode(0o600); }
                let mut file = parent.open_with(&temp, &options).map_err(|_| "Cannot stage private native resource")?;
                file.write_all(content.as_bytes()).map_err(|_| "Cannot stage private native resource")?;
                #[cfg(test)] stage_hold::reached(name);
                file.sync_all().map_err(|_| "Cannot persist staged native resource")?;
                {
                    // Recheck under the cooperative cross-process lock: the
                    // revision this save was based on must still be current, and
                    // native/direct edits made since staging are not overwritten.
                    let _lock = resource_lock(&root)?;
                    let previous = current(&root)?;
                    if read_bytes(&parent, name)? != previous { return Err("Native resource changed during save".into()); }
                    parent.rename(&temp, &parent, name).map_err(|_| "Cannot atomically replace native resource")?;
                }
                sync_parent(&parent).map_err(|_| "Cannot persist native resource directory")?;
                Ok(())
            })();
            if result.is_err() { let _ = parent.remove_file(&temp); }
            result.map(|()| revision(content.as_bytes()))
        }).await?;
        // Do not revalidate/reveal caller-provided secret content after commit.
        let mut diagnostics = vec![lifecycle(&kind).into()];
        let protected = intrinsically_protected(&kind) || validation.protected;
        if protected { diagnostics.push("Protected local content is never returned or exported.".into()); }
        Ok(NativeResource { kind: kind.clone(), path: identity.into(), name: validation.name.unwrap_or_else(||
            path.file_name().unwrap_or_default().to_string_lossy().into_owned()),
            origin: format!("private:{}", identity.split('/').next().unwrap_or("agent")), editable: !protected,
            executable: executable_kind(&kind) || validation.executable, revision: written,
            content: None, diagnostics })
    }

    pub async fn remove(&self, kind: NativeResourceKind, identity: &str, expected: &str, confirmed: bool) -> Result<(), String> {
        if !confirmed { return Err("Deleting native content requires explicit confirmation".into()); }
        if matches!(kind, NativeResourceKind::Plugins | NativeResourceKind::Marketplaces) {
            return Err("Use native uninstall/remove workflows to preserve installer state".into());
        }
        let (root, path) = self.target(&kind, identity)?;
        let root = root.try_clone().map_err(|_| "Cannot open private resource root")?;
        let expected = expected.to_owned();
        // Same boundary as `write`: the lock spans the revision check and the
        // unlink; the directory fsync runs after it, on the blocking pool.
        blocking(move || {
            let parent = parent_dir(&root, &path, false).map_err(|_| "Cannot open private resource parent without symlinks")?;
            let name = Path::new(path.file_name().ok_or("Native resource filename is missing")?);
            {
                let _lock = resource_lock(&root)?;
                let bytes = read_bytes(&parent, name)?.ok_or("Native resource does not exist")?;
                if revision(&bytes) != expected { return Err("Native resource revision changed; reload before deleting".into()); }
                parent.remove_file(name).map_err(|_| "Cannot remove private native resource")?;
            }
            sync_parent(&parent).map_err(|_| "Cannot persist native resource removal".to_owned())
        }).await
    }

    pub fn roots(&self) -> &NativeResourceRoots { &self.roots }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(work).await.map_err(|_| "Native resource storage was interrupted".to_owned())?
}

/// Makes a rename or removal inside `parent` durable. Unix: capability
/// directory handles may use O_PATH on Linux, which cannot be fsynced, so
/// open a readable descriptor relative to it. Windows has no directory
/// fsync through a read handle: flush the directory through one opened for
/// writing (see `noli_platform::fs::sync_dir`), found from this handle.
fn sync_parent(parent: &Dir) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        parent.open(".").and_then(|dir| dir.sync_all())
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsHandle;
        noli_platform::fs::sync_dir_handle(parent.as_handle())
    }
}

fn resource_lock(root: &Dir) -> Result<std::fs::File, String> {
    let path = Path::new(".noli-resource.lock");
    check_components(root, path)?;
    let mut options = cap_std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).follow(FollowSymlinks::No);
    #[cfg(unix)] { use cap_std::fs::OpenOptionsExt; options.mode(0o600); }
    let file = root.open_with(path, &options).map_err(|_| "Cannot open private resource lock")?.into_std();
    file.lock_exclusive().map_err(|_| "Cannot lock private native resources")?;
    Ok(file)
}

fn check_components(root: &Dir, path: &Path) -> Result<(), String> {
    let mut current = PathBuf::new();
    for part in path.components() {
        if !matches!(part, Component::Normal(_)) { return Err("Invalid native resource path".into()); }
        current.push(part);
        match root.symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => return Err("Native resources cannot follow symlinks".into()),
            Ok(_) => {},
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => return Err("Cannot inspect private native resource path".into()),
        }
    }
    Ok(())
}

/// Hold each directory open before resolving the next component, rejecting
/// symlinks at open time rather than relying on a racy metadata precheck.
fn parent_dir(root: &Dir, path: &Path, create: bool) -> std::io::Result<Dir> {
    let mut dir = root.try_clone()?;
    if let Some(parent) = path.parent() {
        for component in parent.components() {
            let Component::Normal(name) = component else {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "Invalid native resource parent"));
            };
            match dir.open_dir_nofollow(name) {
                Ok(child) => dir = child,
                Err(error) if create && error.kind() == std::io::ErrorKind::NotFound => {
                    match dir.create_dir(name) {
                        Ok(()) => {},
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {},
                        Err(error) => return Err(error),
                    }
                    dir = dir.open_dir_nofollow(name)?;
                }
                Err(error) => return Err(error),
            }
        }
    }
    Ok(dir)
}

fn read_bytes(root: &Dir, path: &Path) -> Result<Option<Vec<u8>>, String> {
    let parent = match parent_dir(root, path, false) {
        Ok(parent) => parent,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Cannot open native resource parent without symlinks".into()),
    };
    let name = path.file_name().ok_or("Native resource filename is missing")?;
    let mut options = cap_std::fs::OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    let mut file = match parent.open_with(name, &options) {
        Ok(file) => file.into_std(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Cannot read private native resource".into()),
    };
    let metadata = file.metadata().map_err(|_| "Cannot inspect native resource")?;
    if !metadata.is_file() { return Err("Native resource must be a regular file".into()); }
    if noli_platform::fs::link_count(&file, &metadata).map_err(|_| "Cannot inspect native resource")? != 1 {
        return Err("Hard-linked native resources are not permitted".into());
    }
    if metadata.len() > MAX_RESOURCE_BYTES as u64 { return Err("Native resource exceeds the 1 MiB limit".into()); }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    Read::by_ref(&mut file).take((MAX_RESOURCE_BYTES + 1) as u64).read_to_end(&mut bytes).map_err(|_| "Cannot read native resource")?;
    if bytes.len() > MAX_RESOURCE_BYTES { return Err("Native resource exceeds the 1 MiB limit".into()); }
    Ok(Some(bytes))
}

fn revision(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

fn collect(root: &Dir, path: &Path, depth: usize, out: &mut Vec<String>, scope: &str, kind: &NativeResourceKind) -> Result<(), String> {
    if depth > MAX_ASSET_DEPTH { return Err("Native resource asset nesting exceeds the limit".into()); }
    let metadata = match root.symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err("Cannot inventory private native resources".into()),
    };
    if metadata.file_type().is_symlink() { return Ok(()); }
    if metadata.is_dir() {
        let parent = parent_dir(root, path, false).map_err(|_| "Cannot inventory native directory without symlinks")?;
        let directory = parent.open_dir_nofollow(path.file_name().ok_or("Native inventory directory name is missing")?).map_err(|_| "Cannot inventory native directory without symlinks")?;
        for entry in directory.entries().map_err(|_| "Cannot inventory private native resources")? {
            let entry = entry.map_err(|_| "Cannot inventory private native resources")?;
            if entry.file_name().to_string_lossy().starts_with('.') { continue; }
            collect(root, &path.join(entry.file_name()), depth + 1, out, scope, kind)?;
        }
    } else if metadata.is_file() {
        let relative = path.to_str().ok_or("Native resource path must be Unicode")?;
        // Identities use `/` everywhere; Windows joined the walk with `\`.
        #[cfg(windows)]
        let relative = &relative.replace('\\', "/");
        if allowed(kind, scope, relative) {
            if out.len() >= MAX_INVENTORY_FILES { return Err("Native resource inventory exceeds the limit".into()); }
            out.push(format!("{scope}/{relative}"));
        }
    }
    Ok(())
}

fn suffix(path: &str, extensions: &[&str]) -> bool { extensions.iter().any(|suffix| path.ends_with(suffix)) }
fn prefixes(kind: &NativeResourceKind, scope: &str) -> &'static [&'static str] {
    use NativeResourceKind::*;
    match (kind, scope) {
        (Models, "agent") => &["models.yml", "models.yaml", "models.json"],
        (Agents, "agent") => &["agents"], (Skills, "agent") => &["skills", "managed-skills"],
        (Rules, "agent") => &["RULES.md", "rules"], (Commands, "agent") => &["commands"],
        (Prompts, "agent") => &["prompts"],
        (Context, "agent") => &["AGENTS.md", "SYSTEM.md", "SYSTEM_TEMPLATE.md", "PERSONALITY.md", "APPEND_SYSTEM.md", "TITLE_SYSTEM.md"],
        (Context, "config") => &["APPEND_SYSTEM.md", "TITLE_SYSTEM.md"],
        (Watchdog, "agent") => &["WATCHDOG.md", "WATCHDOG.yml", "WATCHDOG.yaml"],
        (Hooks, "agent") => &["hooks/pre", "hooks/post"], (Tools, "agent") => &["tools"],
        (Extensions, "agent") => &["extensions"],
        (Plugins, "data") => &["plugins/package.json", "plugins/omp-plugins.lock.json", "plugins/installed_plugins.json"],
        (Marketplaces, "config") => &["marketplaces.json"],
        (Mcp, "agent") => &["mcp.json", ".mcp.json"],
        (Lsp, "agent") => &["lsp.json", ".lsp.json", "lsp.yml", ".lsp.yml", "lsp.yaml", ".lsp.yaml"],
        (Dap, "agent") => &["dap.json", ".dap.json", "dap.yml", ".dap.yml", "dap.yaml", ".dap.yaml"],
        (Lsp, "config") => &["lsp.json", ".lsp.json", "lsp.yml", ".lsp.yml", "lsp.yaml", ".lsp.yaml"],
        (Dap, "config") => &["dap.json", ".dap.json", "dap.yml", ".dap.yml", "dap.yaml", ".dap.yaml"],
        (Themes, "agent") => &["themes"],
        (Keybindings, "agent") => &["keybindings.yml", "keybindings.yaml", "keybindings.json"],
        (Environment, "agent") => &[".env", "secrets.yml"], _ => &[],
    }
}
fn allowed(kind: &NativeResourceKind, scope: &str, path: &str) -> bool {
    use NativeResourceKind::*;
    let entries = prefixes(kind, scope);
    if !entries.iter().any(|prefix| path == *prefix || (!prefix.contains('.') && path.starts_with(&format!("{prefix}/")))) { return false; }
    match kind {
        Agents => path.split('/').count() == 2 && path.ends_with(".md"),
        Skills => path.split('/').count() >= 3,
        Rules => path == "RULES.md" || path.split('/').count() == 2 && suffix(path, &[".md", ".mdc"]),
        Commands | Prompts => path.split('/').count() == 2 && path.ends_with(".md"),
        Hooks => path.split('/').count() == 3 && suffix(path, &[".ts", ".js"]),
        Tools | Extensions => suffix(path, &[".ts", ".js", ".mjs", ".cjs", "package.json"]),
        Themes => path.split('/').count() == 2 && path.ends_with(".json"),
        _ => entries.contains(&path),
    }
}
pub fn executable_kind(kind: &NativeResourceKind) -> bool {
    matches!(kind, NativeResourceKind::Hooks | NativeResourceKind::Tools | NativeResourceKind::Extensions
        | NativeResourceKind::Plugins | NativeResourceKind::Mcp | NativeResourceKind::Lsp | NativeResourceKind::Dap)
}
fn intrinsically_protected(kind: &NativeResourceKind) -> bool { matches!(kind, NativeResourceKind::Environment) }
pub fn lifecycle(kind: &NativeResourceKind) -> &'static str {
    match kind {
        NativeResourceKind::Themes | NativeResourceKind::Keybindings => "Changes apply to native terminal sessions, not Noli's appearance.",
        NativeResourceKind::Plugins | NativeResourceKind::Marketplaces => "Use native lifecycle controls, then reload plugins or restart the session.",
        NativeResourceKind::Lsp | NativeResourceKind::Dap => "Native servers use shallow overrides; reload language servers or restart debugger sessions.",
        NativeResourceKind::Mcp => "Native server definitions are first-wins; reconnect or reload the active session after changes.",
        _ => "Saved in the selected private profile; restart or explicitly reload the active session to rediscover it.",
    }
}

/// Test hook: holds the first save of a resource file name after its staged
/// content is written and before its fsync, standing in for a slow disk.
/// Later saves of the same name pass through.
#[cfg(test)]
#[allow(dead_code)] // Driven by tests/native_resources.rs, which includes this file.
pub(crate) mod stage_hold {
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::path::Path;
    use std::sync::{Arc, LazyLock};

    #[derive(Default)]
    pub(crate) struct Hold { entered: tokio::sync::Notify, held: parking_lot::Mutex<bool>, released: parking_lot::Condvar }
    static HOLDS: LazyLock<parking_lot::Mutex<HashMap<OsString, Arc<Hold>>>> = LazyLock::new(Default::default);

    /// Unregisters and releases on drop, so no blocking job outlives a failed test.
    pub(crate) struct Registration { name: OsString, hold: Arc<Hold> }
    impl Registration {
        pub(crate) async fn entered(&self) { self.hold.entered.notified().await }
        pub(crate) fn release(&self) { *self.hold.held.lock() = false; self.hold.released.notify_all(); }
    }
    impl Drop for Registration {
        fn drop(&mut self) {
            self.release();
            let mut holds = HOLDS.lock();
            if holds.get(&self.name).is_some_and(|hold| Arc::ptr_eq(hold, &self.hold)) { holds.remove(&self.name); }
        }
    }

    pub(crate) fn hold(name: &str) -> Registration {
        let hold = Arc::new(Hold { held: parking_lot::Mutex::new(true), ..Hold::default() });
        HOLDS.lock().insert(name.into(), hold.clone());
        Registration { name: name.into(), hold }
    }

    pub(super) fn reached(name: &Path) {
        let Some(hold) = HOLDS.lock().remove(name.as_os_str()) else { return };
        hold.entered.notify_one();
        let mut held = hold.held.lock();
        while *held { hold.released.wait(&mut held); }
    }
}
