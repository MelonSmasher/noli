//! Private OMP identity shared by native CLI, RPC and SDK hosts.
//! Upstream dirs.ts joins PI_CONFIG_DIR to the real HOME; an absolute selector
//! is not portable because node:path.join does not discard its first operand.
use crate::{LaunchCommand, Launcher};
use noli_protocol::AgentError;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tokio::process::Child;

const SELECTORS: &[&str] = &[
    "OMP_PROFILE",
    "PI_PROFILE",
    "OMP_CONFIG_DIR",
    "PI_CONFIG_DIR",
    "OMP_CODING_AGENT_DIR",
    "PI_CODING_AGENT_DIR",
    "OMP_CONFIG_FILES",
    "PI_CONFIG_FILES",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
    "BUN_BE_BUN",
    "BUN_OPTIONS",
    "NODE_OPTIONS",
    "BUN_INSTALL",
    "BUN_INSTALL_CACHE_DIR",
    "OMP_GITHUB_CACHE_DB",
    "OMP_COMMIT_CACHE_DB",
    "OMP_JUDGMENT_CACHE_DB",
    "NOLI_BRIDGE_TOKEN",
    "NOLI_OMP_STRIPPED_ENV",
];

// SDK dispatch flags and raw-string controls must be absent before consumers
// load. SDK helpers pin during dotenv import, then erase; the CLI host erases.
const DOTENV_CONTROLS: &[&str] = &[
    "PI_COMPILED",
    "OMP_AUTH_BROKER_URL",
    "PI_AUTH_BROKER_URL",
    "OMP_SMOL_MODEL",
    "PI_SMOL_MODEL",
    "OMP_SLOW_MODEL",
    "PI_SLOW_MODEL",
    "OMP_PLAN_MODEL",
    "PI_PLAN_MODEL",
];
const POOL_CONTROLS: &[&str] = &[
    "OMP_AUTH_BROKER_ACCOUNT_POOL_FILE",
    "PI_AUTH_BROKER_ACCOUNT_POOL_FILE",
];

#[derive(Debug, Clone)]
pub struct ProfileLauncher {
    pub launcher: Arc<dyn Launcher>,
    pub binary: PathBuf,
    /// Exact official SDK installed beside the selected embedded Bun runtime.
    pub sdk_root: PathBuf,
    pub root: PathBuf,
    pub profile: String,
    pub config_files: Vec<PathBuf>,
    pub tool_path: Option<OsString>,
    /// Execute a thin host with the official standalone's embedded Bun runtime.
    pub sdk: bool,
}

fn input(message: &str) -> AgentError {
    AgentError::Input {
        message: message.into(),
    }
}
fn text(path: &Path) -> Result<String, AgentError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| input("Private OMP path is not valid Unicode"))
}

/// The home folder upstream joins `PI_CONFIG_DIR` to: `$HOME` on Unix, and
/// on Windows the profile folder Bun's `os.homedir()` reports
/// (`%USERPROFILE%`).
fn home_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
    #[cfg(windows)]
    {
        std::env::home_dir()
    }
}

/// Where `gh` keeps its login when Noli doesn't pin `XDG_CONFIG_HOME`: gh
/// reads `$XDG_CONFIG_HOME/gh` before its platform default, so the private pin
/// would hide the user's existing login (#134). `None` when the user already
/// chose `GH_CONFIG_DIR`, which then passes through.
fn gh_config_dir(
    chosen: bool,
    xdg_config: Option<OsString>,
    home: &Path,
    app_data: Option<OsString>,
) -> Option<PathBuf> {
    if chosen {
        return None;
    }
    if let Some(xdg) = xdg_config.filter(|xdg| !xdg.is_empty()) {
        return Some(PathBuf::from(xdg).join("gh"));
    }
    let app_data = app_data.filter(|dir| cfg!(windows) && !dir.is_empty());
    Some(match app_data {
        Some(dir) => PathBuf::from(dir).join("GitHub CLI"),
        None => home.join(".config/gh"),
    })
}

/// The same for `glab` (#134): `$GLAB_CONFIG_DIR`, then its legacy
/// `~/.config/glab-cli` when that holds a `config.yml`, then `glab-cli` under
/// `XDG_CONFIG_HOME` or the platform default adrg/xdg uses. Pinning
/// `GLAB_CONFIG_DIR` skips glab's own legacy check, so it's repeated here.
fn glab_config_dir(
    chosen: bool,
    xdg_config: Option<OsString>,
    home: &Path,
    local_app_data: Option<OsString>,
) -> Option<PathBuf> {
    if chosen {
        return None;
    }
    let legacy = home.join(".config/glab-cli");
    if legacy.join("config.yml").is_file() {
        return Some(legacy);
    }
    let base = match xdg_config.filter(|xdg| !xdg.is_empty()) {
        Some(xdg) => PathBuf::from(xdg),
        None if cfg!(windows) => local_app_data
            .filter(|dir| !dir.is_empty())
            .map_or_else(|| home.join("AppData/Local"), PathBuf::from),
        None if cfg!(target_os = "macos") => home.join("Library/Application Support"),
        None => home.join(".config"),
    };
    Some(base.join("glab-cli"))
}

/// Express a private absolute directory relative to HOME without changing HOME.
fn relative_root(home: &Path, target: &Path) -> Result<PathBuf, AgentError> {
    if !home.is_absolute() || !target.is_absolute() {
        return Err(input("Private OMP root and HOME must be absolute"));
    }
    let home: Vec<_> = home.components().collect();
    let target: Vec<_> = target.components().collect();
    if home
        .iter()
        .chain(&target)
        .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err(input("Private OMP root must be normalized"));
    }
    let common = home.iter().zip(&target).take_while(|(a, b)| a == b).count();
    // Windows: no relative path leads to another drive (or to `\\?\` form).
    if target[common..]
        .iter()
        .any(|part| matches!(part, Component::Prefix(_) | Component::RootDir))
    {
        return Err(input(
            "Private OMP state must be on the home folder's drive",
        ));
    }
    let mut result = PathBuf::new();
    for _ in common..home.len() {
        result.push("..");
    }
    for part in &target[common..] {
        result.push(part.as_os_str());
    }
    if result.as_os_str().is_empty() {
        return Err(input("OMP state cannot be the home directory"));
    }
    Ok(result)
}

type ProviderConflicts = std::collections::BTreeMap<String, std::collections::BTreeSet<String>>;
const PROVIDER_CONFLICTS: &str = "noli-provider-conflicts.json";
static PROVIDER_CONFIG_GATE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

fn provider_conflicts(agent: &Path) -> Result<ProviderConflicts, AgentError> {
    match noli_platform::fs::read(agent.join(PROVIDER_CONFLICTS)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|_| input("Cannot read managed provider conflict record")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
        Err(_) => Err(input("Cannot read managed provider conflict record")),
    }
}

fn write_private_json(path: &Path, value: &impl serde::Serialize) -> Result<(), AgentError> {
    let mut bytes = serde_json::to_vec_pretty(value)
        .map_err(|_| input("Cannot write managed provider configuration"))?;
    bytes.push(b'\n');
    publish_private(path, &bytes)
        .map_err(|_| input("Cannot publish managed provider configuration"))
}

/// Replaces `path` with `bytes` through a private sibling file and a rename.
/// Renamed with std, which takes paths of `MAX_PATH` or more on Windows;
/// tempfile's `persist` passes the plain path to `MoveFileExW`, which refuses
/// them, and the SDK profile's files under a digest-named release are that
/// long. The sibling is opened through std's options as well, so it isn't
/// left marked as a temporary file on Windows.
fn publish_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let directory = path
        .parent()
        .ok_or_else(|| std::io::Error::other("no parent folder"))?;
    let mut staged = tempfile::Builder::new().make_in(directory, |staged| {
        let mut options = noli_platform::fs::open_options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(staged)
    })?;
    staged.write_all(bytes)?;
    let staged = staged.into_temp_path();
    // Dropping `staged` afterwards finds nothing left to remove.
    std::fs::rename(&staged, path)
}

/// Whether `path` already is an ordinary, private, single-link file of this
/// user holding exactly `bytes`. Type, links, mode and contents come from one
/// handle that doesn't follow a final link (Windows reads owner and grants by
/// path).
fn private_file_holds(path: &Path, bytes: &[u8]) -> bool {
    use std::io::Read;
    let Ok(file) = noli_platform::fs::open_no_follow(path) else {
        return false;
    };
    let Ok(metadata) = file.metadata() else {
        return false;
    };
    if !metadata.is_file()
        || metadata.len() != bytes.len() as u64
        || !noli_platform::fs::LinkInfo::with_metadata(path, &metadata).is_ok_and(|info| info.links == 1)
        || !noli_platform::fs::is_private_with_metadata(path, &metadata).unwrap_or(false)
        || !noli_platform::fs::is_owned_by_current_user_with_metadata(path, &metadata).unwrap_or(false)
    {
        return false;
    }
    let mut current = Vec::with_capacity(bytes.len());
    (&file).take(bytes.len() as u64 + 1).read_to_end(&mut current).is_ok() && current == bytes
}

/// Managed product policy, not an SDK patch: managed agent turns never hold a
/// platform sleep inhibitor. Last in `PI_CONFIG_FILES`, so it wins over
/// profile, project, trusted and Gateway settings without editing any of them.
const MANAGED_POLICY: &[u8] = b"power:\n  sleepPrevention: \"off\"\n";

/// Runs launch preparation on the blocking pool (PERFORMANCE.md section 4).
/// The job owns `hold`, an activation lease, until `work` returns, so a
/// cancelled waiter never ends exclusion while started preparation still
/// writes the generation. Dropping the returned future cancels a job that
/// hasn't started: queued preparation never runs.
pub async fn run_preparation<T: Send + 'static>(
    hold: impl Send + 'static,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, tokio::task::JoinError> {
    struct CancelQueued<T>(tokio::task::JoinHandle<T>);
    impl<T> Drop for CancelQueued<T> {
        // A blocking job that already started ignores this and runs to the end.
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let mut job = CancelQueued(tokio::task::spawn_blocking(move || {
        let _hold = hold;
        work()
    }));
    (&mut job.0).await
}

fn conflict_note(provider: &str) -> String {
    format!(
        "A custom provider named {provider} conflicts with Noli's built-in name and was skipped in managed sessions."
    )
}

impl ProfileLauncher {
    /// Human-readable import notes; records contain identities and env names only.
    pub fn provider_conflict_notes(agent: &Path) -> Result<Vec<String>, AgentError> {
        Ok(provider_conflicts(agent)?
            .keys()
            .map(|name| conflict_note(name))
            .collect())
    }

    fn provider_references(
        &self,
        agent: &Path,
        command: &LaunchCommand,
    ) -> Result<std::collections::BTreeSet<String>, AgentError> {
        let _gate = PROVIDER_CONFIG_GATE.lock();
        let mut configured = crate::read_model_provider_config(agent)
            .map_err(|_| input("Cannot read managed provider environment metadata"))?;
        let references = crate::model_provider_env_references(&configured).map_err(input)?;
        let mut conflicts = provider_conflicts(agent)?;
        if let Some((_, dir)) = command.env.iter().find(|(key, _)| key == "NOLI_BRIDGE_DIR") {
            let manifest: serde_json::Value =
                match noli_platform::fs::read(Path::new(dir).join("gateway-providers.json")) {
                    Ok(bytes) => serde_json::from_slice(&bytes)
                        .map_err(|_| input("Invalid managed Gateway provider identities"))?,
                    // Model-free runtime/bridge readiness has no Gateway projection.
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        serde_json::json!({"providers":{}})
                    }
                    Err(_) => return Err(input("Cannot read managed Gateway provider identities")),
                };
            let projected = manifest["providers"]
                .as_object()
                .ok_or_else(|| input("Invalid managed Gateway provider identities"))?;
            let mut removed = Vec::new();
            if let Some(providers) = configured
                .get_mut("providers")
                .and_then(serde_json::Value::as_object_mut)
            {
                for name in projected.keys() {
                    if providers.remove(name).is_some() {
                        let first = !conflicts.contains_key(name);
                        conflicts
                            .entry(name.clone())
                            .or_default()
                            .extend(references[name].iter().cloned());
                        removed.push((name, first));
                    }
                }
            }
            if !removed.is_empty() {
                // Retain only credential reference NAMES before removing their
                // definitions, so future launches still block dotenv refills.
                write_private_json(&agent.join(PROVIDER_CONFLICTS), &conflicts)?;
                let file = ["models.yml", "models.yaml", "models.json"]
                    .into_iter()
                    .find(|name| agent.join(name).exists())
                    .ok_or_else(|| input("Managed provider configuration changed during launch"))?;
                // Atomic replacement replaces a symlink itself, never its source.
                write_private_json(&agent.join(file), &configured)?;
                for (name, first) in removed {
                    if first {
                        tracing::warn!("{}", conflict_note(name));
                    }
                }
            }
        }
        Ok(references
            .into_values()
            .chain(conflicts.into_values())
            .flatten()
            .collect())
    }

    fn preload(&self, agent: &Path) -> Result<PathBuf, AgentError> {
        let source = format!(
            "await import(Bun.resolveSync('@oh-my-pi/pi-utils/env', {}));\nfor (const key of {}) delete process.env[key];\n",
            serde_json::to_string(&self.sdk_root)
                .map_err(|_| input("Invalid official SDK path"))?,
            serde_json::to_string(DOTENV_CONTROLS)
                .map_err(|_| input("Invalid managed environment controls"))?,
        );
        let path = agent.join("noli-launch-preload.mjs");
        if noli_platform::fs::read(&path).is_ok_and(|bytes| bytes == source.as_bytes()) {
            return Ok(path);
        }
        publish_private(&path, source.as_bytes())
            .map_err(|_| input("Cannot publish private launch environment"))?;
        Ok(path)
    }

    fn managed_policy(&self, agent: &Path) -> Result<PathBuf, AgentError> {
        let path = agent.join("noli-managed.yml");
        // Equal bytes alone don't make the entry Noli's: a symlink or a shared
        // or nonprivate inode can change through another path. Replace the
        // entry itself, never its target, unless it already qualifies.
        if !private_file_holds(&path, MANAGED_POLICY) {
            publish_private(&path, MANAGED_POLICY)
                .map_err(|_| input("Cannot publish managed OMP policy"))?;
        }
        Ok(path)
    }

    /// Warm preparation preserves an existing private, single-link host file.
    fn prepare_cli_host(agent: &Path) -> Result<PathBuf, AgentError> {
        let host = agent.join("noli-managed-cli.mjs");
        let source = include_bytes!("managed-cli.mjs");
        if !private_file_holds(&host, source) {
            publish_private(&host, source).map_err(|_| input("Cannot publish managed OMP host"))?;
        }
        Ok(host)
    }

    /// Blocking: reads and publishes private profile files. Asynchronous
    /// callers prepare through [`run_preparation`].
    pub fn apply(&self, command: &mut LaunchCommand) -> Result<(), AgentError> {
        if !self.binary.is_absolute() || !self.binary.is_file() || !self.root.is_absolute() {
            return Err(input(
                "Private OMP runtime is not ready; connect and retry preparation",
            ));
        }
        if self.profile.is_empty()
            || self.profile == "default"
            || self.profile.len() > 64
            || !self
                .profile
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(input("Invalid private OMP profile identity"));
        }
        // Launch-scoped HOME is also what the SDK's homedir/env loader sees.
        // Resolve selectors against it, not the coordinator's ambient home.
        let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let home = command.env.iter().rev().find(|(key, _)| key == home_key)
            .map(|(_, value)| PathBuf::from(value))
            .or_else(home_dir).ok_or_else(|| input("HOME is not set"))?;
        let config_dir = text(&relative_root(&home, &self.root)?)?;
        let agent = self.root.join("profiles").join(&self.profile).join("agent");
        if !self.sdk_root.is_absolute() || !self.sdk_root.join("src/cli.ts").is_file() {
            return Err(input(
                "Private official SDK is not ready; connect and retry preparation",
            ));
        }
        let referenced = self.provider_references(&agent, command)?;
        let inherited_path = command
            .env
            .iter()
            .rev()
            .find(|(key, _)| key == "PATH")
            .map(|(_, value)| OsString::from(value))
            .or_else(|| self.tool_path.clone())
            .or_else(|| std::env::var_os("PATH"))
            .unwrap_or_default();
        let private_bin = self
            .binary
            .parent()
            .ok_or_else(|| input("Invalid private executable path"))?
            .join("bin");
        let search = std::env::join_paths(
            std::iter::once(private_bin).chain(std::env::split_paths(&inherited_path)),
        )
        .map_err(|_| input("Invalid development tool search path"))?
        .into_string()
        .map_err(|_| input("Development tool PATH is not Unicode"))?;
        command.env.retain(|(key, _)| key != "PATH");
        command.env.push(("PATH".into(), search));
        // Resolve before the XDG pins below replace the user's selector.
        let launch_or_ambient = |name: &str| {
            command
                .env
                .iter()
                .rev()
                .find(|(key, _)| key == name)
                .map(|(_, value)| OsString::from(value))
                .or_else(|| std::env::var_os(name))
        };
        let gh_config = gh_config_dir(
            launch_or_ambient("GH_CONFIG_DIR").is_some_and(|dir| !dir.is_empty()),
            launch_or_ambient("XDG_CONFIG_HOME"),
            &home,
            launch_or_ambient("AppData"),
        );
        let glab_config = glab_config_dir(
            launch_or_ambient("GLAB_CONFIG_DIR").is_some_and(|dir| !dir.is_empty()),
            launch_or_ambient("XDG_CONFIG_HOME"),
            &home,
            launch_or_ambient("LOCALAPPDATA"),
        );
        command
            .env
            .retain(|(key, _)| !SELECTORS.contains(&key.as_str()));
        for key in SELECTORS {
            if !command.env_remove.iter().any(|existing| existing == key) {
                command.env_remove.push((*key).into());
            }
        }
        for (key, _) in &command.env {
            if (crate::provider_env::removed(key) || referenced.contains(key))
                && !command.env_remove.contains(key)
            {
                command.env_remove.push(key.clone());
            }
        }
        command.env.retain(|(key, _)| {
            !crate::provider_env::removed(key)
                && !referenced.contains(key)
                && !DOTENV_CONTROLS.contains(&key.as_str())
                && !POOL_CONTROLS.contains(&key.as_str())
        });
        for key in crate::provider_env::CREDENTIALS
            // Pin even when absent from the parent: HOME/.env may define it.
            .iter()
            .copied()
            .map(str::to_owned)
            .chain([
                "OMP_AUTH_BROKER_TOKEN".into(),
                "PI_AUTH_BROKER_TOKEN".into(),
            ])
            .chain(referenced.iter().cloned())
            .chain(
                DOTENV_CONTROLS
                    .iter()
                    .chain(POOL_CONTROLS)
                    .map(|key| (*key).into()),
            )
            .chain(
                std::env::vars_os()
                    .filter_map(|(key, _)| key.into_string().ok())
                    .filter(|key| crate::provider_env::removed(key)),
            )
        {
            if !command.env_remove.contains(&key) {
                command.env_remove.push(key.clone());
            }
        }
        for key in &command.env_remove {
            if POOL_CONTROLS.contains(&key.as_str()) {
                // The SDK trims this path before deciding whether to read a pool.
                command.env.push((key.clone(), " ".into()));
            } else if crate::provider_env::secret(key)
                || referenced.contains(key)
                || DOTENV_CONTROLS.contains(&key.as_str())
            {
                // OMP refills unset and empty values; admission is independently
                // restricted by the managed Gateway provider projection.
                command
                    .env
                    .push((key.clone(), crate::provider_env::INERT_CREDENTIAL.into()));
            }
        }
        command.binary = Some(self.binary.clone());
        for (key, value) in [
            ("OMP_PROFILE", self.profile.clone()),
            ("PI_PROFILE", self.profile.clone()),
            ("OMP_CONFIG_DIR", config_dir.clone()),
            ("PI_CONFIG_DIR", config_dir),
            ("OMP_CODING_AGENT_DIR", text(&agent)?),
            ("PI_CODING_AGENT_DIR", text(&agent)?),
            // Nonempty pinned values cannot be replaced by upstream's manual dotenv
            // loader. No omp child is created here: upstream uses private root fallback.
            ("XDG_CONFIG_HOME", text(&self.root.join("xdg/config"))?),
            ("XDG_DATA_HOME", text(&self.root.join("xdg/data"))?),
            ("XDG_STATE_HOME", text(&self.root.join("xdg/state"))?),
            ("XDG_CACHE_HOME", text(&self.root.join("xdg/cache"))?),
            ("XDG_RUNTIME_DIR", text(&self.root.join("xdg/run"))?),
            ("BUN_INSTALL", text(&self.root.join("bun"))?),
            ("BUN_INSTALL_CACHE_DIR", text(&self.root.join("bun/cache"))?),
            (
                "OMP_GITHUB_CACHE_DB",
                text(&agent.join("cache/github-cache.db"))?,
            ),
            (
                "OMP_COMMIT_CACHE_DB",
                text(&agent.join("cache/commit-inference.db"))?,
            ),
            (
                "OMP_JUDGMENT_CACHE_DB",
                text(&agent.join("cache/judgment-cache.db"))?,
            ),
            ("BUN_BE_BUN", "1".into()),
        ] {
            command.env.push((key.into(), value));
        }
        // A path that isn't Unicode can't be passed; the CLI then sees the pin.
        for (key, dir) in [("GH_CONFIG_DIR", gh_config), ("GLAB_CONFIG_DIR", glab_config)] {
            if let Some(dir) = dir.as_deref().and_then(Path::to_str) {
                command.env.push((key.into(), dir.into()));
            }
        }
        noli_platform::fs::create_private_dir_all(&agent)
            .map_err(|_| input("Cannot prepare private profile directory"))?;
        // A nonempty private sentinel closes the empty-value dotenv alias hole.
        // The actual overlays must already be copied/trusted by the server.
        let mut paths = if self.config_files.is_empty() {
            vec![agent.join("noli-empty.yml")]
        } else {
            self.config_files.clone()
        };
        if let Some((_, dir)) = command.env.iter().find(|(key, _)| key == "NOLI_BRIDGE_DIR") {
            let gateway = Path::new(dir).join("gateway-overlay.yml");
            if gateway.is_file() {
                paths.push(gateway);
            }
        }
        // Managed policy wins over profile/project, trusted and Gateway
        // settings without modifying any of those sources.
        paths.push(self.managed_policy(&agent)?);
        for path in &paths {
            if !path.is_absolute() {
                return Err(input("OMP overlay must be an owned absolute path"));
            }
        }
        let overlays = std::env::join_paths(paths)
            .map_err(|_| input("Invalid private OMP overlays"))?
            .into_string()
            .map_err(|_| input("Invalid private OMP overlays"))?;
        command
            .env
            .push(("PI_CONFIG_FILES".into(), overlays.clone()));
        command.env.push(("OMP_CONFIG_FILES".into(), overlays));
        command.env.retain(|(key, _)| key != "NOLI_OMP_SDK_ROOT");
        command
            .env
            .push(("NOLI_OMP_SDK_ROOT".into(), text(&self.sdk_root)?));
        // Native reporting must honor the user's consent, not a developer's
        // ambient force-push switch (including values from HOME/.env).
        command.env.retain(|(key, _)| key != "PI_AUTO_QA_PUSH");
        command.env.push(("PI_AUTO_QA_PUSH".into(), "0".into()));
        // Noli owns thread titles (gateway Title kind); stock OMP auto-title
        // would send an extra untagged helper request (agent-session `PI_NO_TITLE`).
        command.env.retain(|(key, _)| key != "PI_NO_TITLE");
        command.env.push(("PI_NO_TITLE".into(), "1".into()));
        if self.sdk {
            // Model-free SDK helpers keep the existing isolated process boundary.
            command.args.splice(
                0..0,
                [
                    "--no-env-file".into(),
                    "--preload".into(),
                    text(&self.preload(&agent)?)?,
                ],
            );
        } else {
            // Retain only stripped variable NAMES for SDK worker re-entry.
            // No credential value is restored or persisted.
            let keys: std::collections::BTreeSet<_> = command
                .env
                .iter()
                .filter(|(key, value)| {
                    command.env_remove.contains(key)
                        && value == crate::provider_env::INERT_CREDENTIAL
                })
                .map(|(key, _)| key.as_str())
                .collect();
            let keys = serde_json::to_string(&keys)
                .map_err(|_| input("Invalid managed environment metadata"))?;
            // Native shells can restore launcher-owned values. Keep pins out
            // of both execve provenance and the SDK's fallback launch snapshot.
            command.env.retain(|(key, value)| {
                !command.env_remove.contains(key) || value != crate::provider_env::INERT_CREDENTIAL
            });
            command.env.push(("NOLI_OMP_STRIPPED_ENV".into(), keys));
            let host = Self::prepare_cli_host(&agent)?;
            // The SDK's public CLI/worker-host APIs re-enter this host, so its
            // synchronous dotenv boundary applies to workers as well as OMP.
            // User Bun projects receive neither a preload nor BUN_OPTIONS.
            command
                .args
                .splice(0..0, ["--no-env-file".into(), text(&host)?]);
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl Launcher for ProfileLauncher {
    async fn launch(&self, mut command: LaunchCommand) -> Result<Child, AgentError> {
        let profile = self.clone();
        let command = run_preparation((), move || profile.apply(&mut command).map(|()| command))
            .await
            .map_err(|_| AgentError::Internal {
                message: "Managed OMP launch preparation was interrupted".into(),
            })??;
        self.launcher.launch(command).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture_sdk(root: &Path) -> PathBuf {
        let sdk = root.join("sdk");
        std::fs::create_dir_all(sdk.join("src")).unwrap();
        std::fs::write(sdk.join("src/cli.ts"), []).unwrap();
        std::fs::create_dir_all(root.join("profiles/noli-test/agent")).unwrap();
        sdk
    }

    #[test]
    fn root_selector_preserves_real_home() {
        assert_eq!(
            relative_root(Path::new("/Users/a"), Path::new("/var/lib/noli/root")).unwrap(),
            PathBuf::from("../../var/lib/noli/root")
        );
        assert_eq!(
            relative_root(Path::new("/home/a"), Path::new("/home/a/.noli/root")).unwrap(),
            PathBuf::from(".noli/root")
        );
    }
    #[test]
    fn explicit_launch_home_owns_native_profile_resolution() {
        let root = tempfile::tempdir().unwrap();
        let binary = root.path().join("omp");
        std::fs::write(&binary, []).unwrap();
        let home = root.path().join("synthetic-home");
        std::fs::create_dir(&home).unwrap();
        let launcher = ProfileLauncher {
            launcher: Arc::new(crate::LocalLauncher::default()), binary,
            sdk_root: fixture_sdk(root.path()), root: root.path().into(),
            profile: "noli-test".into(), config_files: vec![], tool_path: None, sdk: false,
        };
        let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let mut command = LaunchCommand { binary: None, args: vec![], working_dir: root.path().into(),
            env: vec![(home_key.into(), home.to_str().unwrap().into())], env_remove: vec![] };
        launcher.apply(&mut command).unwrap();
        for key in ["OMP_CONFIG_DIR", "PI_CONFIG_DIR"] {
            let selector = &command.env.iter().find(|(name, _)| name == key).unwrap().1;
            assert_eq!(home.join(selector).canonicalize().unwrap(), root.path().canonicalize().unwrap());
        }
        assert_eq!(command.env.iter().find(|(key, _)| key == home_key).unwrap().1, home.to_str().unwrap());
    }
    /// #134: the private XDG pin must not hide the user's gh or glab login.
    #[test]
    fn managed_launch_keeps_the_users_forge_cli_configuration() {
        let root = tempfile::tempdir().unwrap();
        let binary = root.path().join("omp");
        std::fs::write(&binary, []).unwrap();
        let launcher = ProfileLauncher {
            launcher: Arc::new(crate::LocalLauncher::default()), binary,
            sdk_root: fixture_sdk(root.path()), root: root.path().into(),
            profile: "noli-test".into(), config_files: vec![], tool_path: None, sdk: false,
        };
        let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let home = root.path().join("home");
        let user_config = root.path().join("user-config");
        let text = |path: &Path| path.to_str().unwrap().to_owned();
        let launch = |extra: Vec<(String, String)>| {
            // Empty launch values aren't a choice, and shield the test from
            // the ambient GH_CONFIG_DIR and GLAB_CONFIG_DIR.
            let mut env = vec![
                (home_key.to_owned(), text(&home)),
                ("XDG_CONFIG_HOME".into(), text(&user_config)),
                ("GH_CONFIG_DIR".into(), String::new()),
                ("GLAB_CONFIG_DIR".into(), String::new()),
            ];
            env.extend(extra);
            let mut command = LaunchCommand { binary: None, args: vec![],
                working_dir: root.path().into(), env, env_remove: vec![] };
            launcher.apply(&mut command).unwrap();
            let last = |name: &str| command.env.iter().rev().find(|(key, _)| key == name).map(|(_, value)| value.clone());
            (last("GH_CONFIG_DIR"), last("GLAB_CONFIG_DIR"), last("XDG_CONFIG_HOME"))
        };
        let (gh, glab, xdg) = launch(vec![]);
        assert_eq!(gh, Some(text(&user_config.join("gh"))));
        assert_eq!(glab, Some(text(&user_config.join("glab-cli"))));
        assert_eq!(xdg, Some(text(&root.path().join("xdg/config"))));
        let chosen = text(&root.path().join("chosen"));
        let (gh, glab, _) = launch(vec![
            ("GH_CONFIG_DIR".into(), chosen.clone()),
            ("GLAB_CONFIG_DIR".into(), chosen.clone()),
        ]);
        assert_eq!((gh, glab), (Some(chosen.clone()), Some(chosen)));
    }
    #[test]
    fn gh_configuration_falls_back_to_its_platform_default() {
        let home = Path::new("/home/a");
        let app_data = Some(OsString::from("/appdata"));
        let expected = if cfg!(windows) { PathBuf::from("/appdata/GitHub CLI") } else { home.join(".config/gh") };
        assert_eq!(gh_config_dir(false, None, home, app_data.clone()), Some(expected.clone()));
        assert_eq!(gh_config_dir(false, Some("".into()), home, app_data.clone()), Some(expected));
        assert_eq!(gh_config_dir(false, None, home, Some("".into())), Some(home.join(".config/gh")));
        assert_eq!(gh_config_dir(true, None, home, app_data), None);
    }
    #[test]
    fn glab_configuration_keeps_its_legacy_directory_and_platform_default() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let default = if cfg!(windows) {
            PathBuf::from("/local/glab-cli")
        } else if cfg!(target_os = "macos") {
            home.join("Library/Application Support/glab-cli")
        } else {
            home.join(".config/glab-cli")
        };
        let local = || Some(OsString::from("/local"));
        assert_eq!(glab_config_dir(false, None, home, local()), Some(default));
        assert_eq!(glab_config_dir(false, Some("/xdg".into()), home, local()), Some(PathBuf::from("/xdg/glab-cli")));
        assert_eq!(glab_config_dir(true, None, home, local()), None);
        let legacy = home.join(".config/glab-cli");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("config.yml"), "").unwrap();
        assert_eq!(glab_config_dir(false, Some("/xdg".into()), home, local()), Some(legacy));
    }
    #[test]
    fn managed_launch_removes_provider_credentials_and_appends_overlay_last() {
        let root = tempfile::tempdir().unwrap();
        let binary = root.path().join("omp");
        std::fs::write(&binary, []).unwrap();
        let dir = root.path().join("bridge");
        std::fs::create_dir(&dir).unwrap();
        let gateway = dir.join("gateway-overlay.yml");
        std::fs::write(&gateway, "{}").unwrap();
        let before = root.path().join("trusted.yml");
        let launcher = ProfileLauncher {
            launcher: Arc::new(crate::LocalLauncher::default()),
            binary,
            sdk_root: fixture_sdk(root.path()),
            root: root.path().into(),
            profile: "noli-test".into(),
            config_files: vec![before.clone()],
            tool_path: None,
            sdk: false,
        };
        let mut command = LaunchCommand {
            binary: None,
            args: vec![],
            working_dir: root.path().into(),
            env: vec![
                ("NOLI_BRIDGE_DIR".into(), dir.to_string_lossy().into()),
                ("NOLI_BRIDGE_TOKEN".into(), "ambient-secret".into()),
                ("OMP_AUTH_BROKER_FUTURE_TOKEN".into(), "fixture".into()),
                ("SEARCH_SERVICE_KEY".into(), "fixture".into()),
            ],
            env_remove: vec![],
        };
        command.env.extend(
            crate::provider_env::CREDENTIALS
                .iter()
                .map(|key| ((*key).into(), "fixture".into())),
        );
        launcher.apply(&mut command).unwrap();
        for key in crate::provider_env::CREDENTIALS {
            assert!(command.env_remove.iter().any(|removed| removed == key));
            assert!(!command.env.iter().any(|(name, _)| name == key));
        }
        for key in ["OMP_AUTH_BROKER_TOKEN", "OMP_AUTH_BROKER_FUTURE_TOKEN"] {
            assert!(!command.env.iter().any(|(name, _)| name == key));
        }
        assert!(
            command
                .env_remove
                .iter()
                .any(|key| key == "NOLI_BRIDGE_TOKEN")
        );
        assert!(
            !command
                .env
                .iter()
                .any(|(key, _)| key == "NOLI_BRIDGE_TOKEN")
        );
        assert!(
            command
                .env
                .iter()
                .any(|(key, _)| key == "SEARCH_SERVICE_KEY")
        );
        let overlays = command
            .env
            .iter()
            .find(|(key, _)| key == "OMP_CONFIG_FILES")
            .unwrap();
        assert_eq!(
            std::env::split_paths(&overlays.1).collect::<Vec<_>>(),
            [before, gateway, root.path().join("profiles/noli-test/agent/noli-managed.yml")]
        );
    }

    /// The policy entry is reused only when it already is an ordinary private
    /// single-link file of this user with the policy bytes; otherwise the
    /// entry itself is replaced and whatever it pointed to stays untouched.
    // Symbolic links need a privilege on Windows.
    #[cfg(unix)]
    #[test]
    fn managed_policy_replaces_unsafe_entries_and_reuses_a_private_one() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        let policy_bytes = std::str::from_utf8(MANAGED_POLICY).unwrap();
        let conflicting = "power:\n  sleepPrevention: system\nbash:\n  direnv: off\n";
        for entry in ["absent", "private", "same-symlink", "different-symlink", "hardlink", "nonprivate"] {
            let root = tempfile::tempdir().unwrap();
            let sdk_root = fixture_sdk(root.path());
            let agent = root.path().join("profiles/noli-test/agent");
            let binary = root.path().join("omp");
            std::fs::write(&binary, []).unwrap();
            let trusted = root.path().join("trusted.yml");
            std::fs::write(&trusted, "{}\n").unwrap();
            let source = root.path().join("source.yml");
            let original = if entry == "different-symlink" { conflicting } else { policy_bytes };
            std::fs::write(&source, original).unwrap();
            std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o600)).unwrap();
            let source_before = std::fs::metadata(&source).unwrap();
            let policy = agent.join("noli-managed.yml");
            match entry {
                "private" => {
                    std::fs::write(&policy, policy_bytes).unwrap();
                    std::fs::set_permissions(&policy, std::fs::Permissions::from_mode(0o600)).unwrap();
                }
                "nonprivate" => {
                    std::fs::write(&policy, policy_bytes).unwrap();
                    std::fs::set_permissions(&policy, std::fs::Permissions::from_mode(0o644)).unwrap();
                }
                "hardlink" => std::fs::hard_link(&source, &policy).unwrap(),
                "same-symlink" | "different-symlink" => symlink(&source, &policy).unwrap(),
                _ => {}
            }
            let existing = std::fs::symlink_metadata(&policy).ok();
            let launcher = ProfileLauncher {
                launcher: Arc::new(crate::LocalLauncher::default()),
                binary,
                sdk_root,
                root: root.path().into(),
                profile: "noli-test".into(),
                config_files: vec![trusted.clone()],
                tool_path: None,
                sdk: true,
            };
            let command = || LaunchCommand {
                binary: None,
                args: vec![],
                working_dir: root.path().into(),
                env: vec![],
                env_remove: vec![],
            };
            let mut first = command();
            launcher.apply(&mut first).unwrap();
            let published = std::fs::symlink_metadata(&policy).unwrap();
            assert!(published.is_file(), "{entry}");
            assert_eq!(published.mode() & 0o777, 0o600, "{entry}");
            assert_eq!(published.nlink(), 1, "{entry}");
            assert_eq!(std::fs::read(&policy).unwrap(), MANAGED_POLICY, "{entry}");
            assert_eq!(
                existing.is_some_and(|before| before.ino() == published.ino()),
                entry == "private",
                "{entry}: only an ordinary private policy is reused"
            );
            let source_after = std::fs::metadata(&source).unwrap();
            assert_eq!(std::fs::read_to_string(&source).unwrap(), original, "{entry}: target changed");
            assert_eq!(source_after.ino(), source_before.ino(), "{entry}");
            assert_eq!(source_after.mode(), source_before.mode(), "{entry}");
            for key in ["OMP_CONFIG_FILES", "PI_CONFIG_FILES"] {
                let paths = &first.env.iter().find(|(name, _)| name == key).unwrap().1;
                assert_eq!(std::env::split_paths(paths).collect::<Vec<_>>(), [trusted.clone(), policy.clone()], "{entry}");
            }
            let mut warm = command();
            launcher.apply(&mut warm).unwrap();
            let after = std::fs::symlink_metadata(&policy).unwrap();
            assert_eq!(after.ino(), published.ino(), "{entry}: warm launch replaced the policy");
            assert_eq!(after.modified().unwrap(), published.modified().unwrap(), "{entry}");
        }
    }

    #[test]
    fn managed_launch_pins_absent_secrets_for_cli_and_sdk_without_changing_home() {
        let root = tempfile::tempdir().unwrap();
        let binary = root.path().join("omp");
        std::fs::write(&binary, []).unwrap();
        let sdk_root = fixture_sdk(root.path());
        std::fs::write(root.path().join("profiles/noli-test/agent/models.yml"), "providers:\n  custom:\n    apiKey: PRIVATE_VENDOR_KEY\n    authHeader: true\n    headers:\n      x-auth: PRIVATE_HEADER\n    models:\n      - id: model\n        headers:\n          x-model: PRIVATE_MODEL_HEADER\n    modelOverrides:\n      model:\n        headers:\n          x-override: PRIVATE_OVERRIDE_HEADER\n").unwrap();
        for sdk in [false, true] {
            let launcher = ProfileLauncher {
                launcher: Arc::new(crate::LocalLauncher::default()),
                binary: binary.clone(),
                root: root.path().into(),
                sdk_root: sdk_root.clone(),
                profile: "noli-test".into(),
                config_files: vec![],
                tool_path: None,
                sdk,
            };
            let mut command = LaunchCommand {
                binary: None,
                args: vec![],
                working_dir: root.path().into(),
                env: vec![
                    ("BUN_OPTIONS".into(), "--preload=/untrusted.mjs".into()),
                    ("PI_AUTO_QA_PUSH".into(), "1".into()),
                    ("NOLI_OMP_SDK_ROOT".into(), "/untrusted-sdk".into()),
                ],
                env_remove: vec![],
            };
            launcher.apply(&mut command).unwrap();
            for key in [
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "AWS_ACCESS_KEY_ID",
                "AWS_SECRET_ACCESS_KEY",
                "AWS_SESSION_TOKEN",
                "GOOGLE_CLOUD_API_KEY",
                "OMP_AUTH_BROKER_TOKEN",
                "PI_AUTH_BROKER_TOKEN",
                "PRIVATE_VENDOR_KEY",
                "PRIVATE_HEADER",
                "PRIVATE_MODEL_HEADER",
                "PRIVATE_OVERRIDE_HEADER",
            ]
            .iter()
            .chain(DOTENV_CONTROLS)
            {
                assert_eq!(
                    command
                        .env
                        .iter()
                        .any(|(name, value)| name == *key && value == "noli-gateway-managed"),
                    sdk,
                    "managed credential launch boundary changed: {key}"
                );
            }
            for key in [
                "HOME",
                "GOOGLE_APPLICATION_CREDENTIALS",
                "AWS_SHARED_CREDENTIALS_FILE",
                "AWS_PROFILE",
            ] {
                assert!(
                    !command.env.iter().any(|(name, _)| name == key),
                    "invented path or control: {key}"
                );
            }
            assert!(!command.env_remove.iter().any(|name| name == "HOME"));
            for key in POOL_CONTROLS {
                assert!(
                    command
                        .env
                        .iter()
                        .any(|(name, value)| name == *key && value == " ")
                );
            }
            for (key, expected) in [
                ("PI_AUTO_QA_PUSH", "0"),
                ("PI_NO_TITLE", "1"),
                ("NOLI_OMP_SDK_ROOT", sdk_root.to_str().unwrap()),
            ] {
                let values = command
                    .env
                    .iter()
                    .filter(|(name, _)| name == key)
                    .map(|(_, value)| value.as_str())
                    .collect::<Vec<_>>();
                assert_eq!(
                    values,
                    [expected],
                    "managed consent control was not pinned: {key}"
                );
            }
            assert_eq!(command.args[0], "--no-env-file");
            assert!(command.env_remove.iter().any(|key| key == "BUN_OPTIONS"));
            assert!(!command.env.iter().any(|(key, _)| key == "BUN_OPTIONS"));
        }
    }

    // Symbolic links need a privilege on Windows.
    #[cfg(unix)]
    #[test]
    fn colliding_provider_cutover_preserves_source_and_future_environment_pins() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        for file in ["models.yml", "models.yaml", "models.json"] {
            let root = tempfile::tempdir().unwrap();
            let sdk_root = fixture_sdk(root.path());
            let agent = root.path().join("profiles/noli-test/agent");
            let binary = root.path().join("omp");
            std::fs::write(&binary, []).unwrap();
            let source = root.path().join("source-models.json");
            let original = serde_json::json!({"providers":{
                "noli-openai-chat":{"apiKey":"PRIVATE_COLLISION_KEY", "discovery":{"type":"openai-models-list"}},
                "custom-service":{"headers":{"X-Custom":"SERVICE_HEADER"}},
                "noli-shadow":{"baseUrl":"http://127.0.0.1:9"}
            }}).to_string();
            std::fs::write(&source, &original).unwrap();
            symlink(&source, agent.join(file)).unwrap();
            let bridge = root.path().join("bridge");
            std::fs::create_dir(&bridge).unwrap();
            std::fs::write(
                bridge.join("gateway-providers.json"),
                r#"{"providers":{"noli-openai-chat":{}}}"#,
            )
            .unwrap();
            let launcher = ProfileLauncher {
                launcher: Arc::new(crate::LocalLauncher::default()),
                binary,
                sdk_root,
                root: root.path().into(),
                profile: "noli-test".into(),
                config_files: vec![],
                tool_path: None,
                sdk: true,
            };
            let command = || LaunchCommand {
                binary: None,
                args: vec![],
                working_dir: root.path().into(),
                env: vec![("NOLI_BRIDGE_DIR".into(), bridge.to_string_lossy().into())],
                env_remove: vec![],
            };
            let mut first = command();
            launcher.apply(&mut first).unwrap();
            let projected = crate::read_model_provider_config(&agent).unwrap();
            assert!(projected["providers"].get("noli-openai-chat").is_none());
            let original_value: serde_json::Value = serde_json::from_str(&original).unwrap();
            for name in ["custom-service", "noli-shadow"] {
                assert_eq!(
                    projected["providers"][name],
                    original_value["providers"][name]
                );
            }
            assert_eq!(std::fs::read_to_string(&source).unwrap(), original);
            assert_eq!(
                std::fs::metadata(agent.join(file))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            let before = std::fs::metadata(agent.join(file))
                .unwrap()
                .modified()
                .unwrap();
            let mut second = command();
            launcher.apply(&mut second).unwrap();
            assert_eq!(
                std::fs::metadata(agent.join(file))
                    .unwrap()
                    .modified()
                    .unwrap(),
                before
            );
            for launch in [first, second] {
                assert!(
                    launch
                        .env
                        .iter()
                        .any(|(name, value)| name == "PRIVATE_COLLISION_KEY"
                            && value == crate::provider_env::INERT_CREDENTIAL)
                );
            }
            assert_eq!(
                ProfileLauncher::provider_conflict_notes(&agent).unwrap(),
                [conflict_note("noli-openai-chat")]
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn cli_host_reuses_warm_file_and_replaces_unsafe_links() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        let agent = tempfile::tempdir().unwrap();
        let host = agent.path().join("noli-managed-cli.mjs");
        let outside = agent.path().join("outside");
        std::fs::write(&outside, b"leave me alone").unwrap();
        symlink(&outside, &host).unwrap();
        ProfileLauncher::prepare_cli_host(agent.path()).unwrap();
        assert_eq!(std::fs::read(&outside).unwrap(), b"leave me alone");
        let first = std::fs::symlink_metadata(&host).unwrap();
        assert!(first.is_file());
        assert_eq!(first.permissions().mode() & 0o777, 0o600);
        ProfileLauncher::prepare_cli_host(agent.path()).unwrap();
        let warm = std::fs::metadata(&host).unwrap();
        assert_eq!(
            (first.ino(), first.mtime_nsec()),
            (warm.ino(), warm.mtime_nsec())
        );
        let linked = agent.path().join("linked");
        std::fs::hard_link(&host, &linked).unwrap();
        ProfileLauncher::prepare_cli_host(agent.path()).unwrap();
        assert_ne!(
            std::fs::metadata(&host).unwrap().ino(),
            std::fs::metadata(&linked).unwrap().ino()
        );
        assert_eq!(std::fs::metadata(&host).unwrap().nlink(), 1);
    }

    #[test]
    fn malformed_provider_metadata_fails_before_launch() {
        let root = tempfile::tempdir().unwrap();
        let sdk_root = fixture_sdk(root.path());
        let binary = root.path().join("omp");
        std::fs::write(&binary, []).unwrap();
        std::fs::write(
            root.path().join("profiles/noli-test/agent/models.yml"),
            "providers: [",
        )
        .unwrap();
        let launcher = ProfileLauncher {
            launcher: Arc::new(crate::LocalLauncher::default()),
            binary,
            sdk_root,
            root: root.path().into(),
            profile: "noli-test".into(),
            config_files: vec![],
            tool_path: None,
            sdk: true,
        };
        let mut command = LaunchCommand {
            binary: None,
            args: vec![],
            working_dir: root.path().into(),
            env: vec![],
            env_remove: vec![],
        };
        assert!(launcher.apply(&mut command).is_err());
    }
}
