//! Launch-time bridge registration reuse through the real Runtime path. The
//! scripted launcher reproduces OMP PluginManager file effects (link, lock
//! runtime state, list) so cache keys observe the same native files.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use noli_adapter_omp::{LaunchCommand, Launcher};
use noli_core::{CommandId, Core, DecidedEvent};
use noli_protocol::AgentError;
use noli_ui_api as ui;
use serde_json::{Value, json};

use crate::bridge_updates::Active;
use crate::managed_omp::{ManagedRuntime, Selection};
use crate::runtime::{Runtime, RuntimeConfig, ServerIdentity};

#[derive(Debug, Default)]
struct PluginManager {
    commands: AtomicUsize,
    fail_list: AtomicBool,
}
fn plugins_dir(command: &LaunchCommand) -> PathBuf {
    let agent = command.env.iter().find(|(key, _)| key == "OMP_CODING_AGENT_DIR").map(|(_, value)| PathBuf::from(value)).unwrap();
    agent.parent().unwrap().join("plugins")
}
fn lock(plugins: &Path) -> Value {
    std::fs::read(plugins.join("omp-plugins.lock.json")).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_else(|| json!({"plugins":{}}))
}
fn save(plugins: &Path, value: &Value) {
    crate::paths::write_atomic(&plugins.join("omp-plugins.lock.json"), value.to_string().as_bytes(), 0o600).unwrap();
}
fn output(text: &str, ok: bool) -> Result<tokio::process::Child, AgentError> {
    tokio::process::Command::new("/bin/sh")
        .args(["-c", if ok { "printf '%s' \"$1\"" } else { "exit 1" }, "plugin-test", text])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| AgentError::Transport { message: "fixture process failed".into() })
}
#[async_trait::async_trait]
impl Launcher for PluginManager {
    async fn launch(&self, command: LaunchCommand) -> Result<tokio::process::Child, AgentError> {
        let args = &command.args[2..];
        self.commands.fetch_add(1, Ordering::SeqCst);
        let plugins = plugins_dir(&command);
        match args[1].as_str() {
            "install" => {
                let link = plugins.join("node_modules/omp-noli");
                crate::paths::create_private_dir(link.parent().unwrap()).unwrap();
                let _ = std::fs::remove_file(&link);
                std::os::unix::fs::symlink(&args[2], &link).unwrap();
                let mut state = lock(&plugins);
                state["plugins"]["omp-noli"] =
                    json!({"version":"0.1.0","enabledFeatures":null,"enabled":true});
                save(&plugins, &state);
                output("{}", true)
            }
            "enable" => {
                let mut state = lock(&plugins);
                state["plugins"]["omp-noli"]["enabled"] = json!(true);
                save(&plugins, &state);
                output("{}", true)
            }
            "list" => {
                let state = lock(&plugins);
                let link = plugins.join("node_modules/omp-noli");
                let npm: Vec<Value> = state["plugins"].get("omp-noli").filter(|_| link.exists())
                    .map(|entry| json!({"name":"omp-noli","enabled":entry["enabled"],"path":link}))
                    .into_iter().collect();
                output(&json!({"npm":npm}).to_string(), !self.fail_list.load(Ordering::SeqCst))
            }
            other => panic!("unexpected plugin command {other}"),
        }
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    data: PathBuf,
    runtime: Arc<Runtime>,
    plugins: Arc<PluginManager>,
    profile: String,
}
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let data = std::fs::canonicalize(dir.path()).unwrap();
    let plugins = Arc::new(PluginManager::default());
    let core = Arc::new(Core::open(&data.join("noli.db")).unwrap());
    let runtime = Runtime::with_factory(
        core.clone(),
        RuntimeConfig {
            identity: ServerIdentity { server_id: "bridge-cache".into(), server_version: "test".into(), started_ms: 0 },
            data_dir: data.clone(),
            host: noli_host::Host::local(),
            launcher: plugins.clone(),
            omp_path: None,
            secrets: Arc::new(crate::secrets::FileStore::new(data.join("secrets.json"))),
            live: Arc::new(|_, _| {}),
        },
        Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new())),
    )
    .unwrap();
    let mut settings = core.settings().unwrap().0;
    settings.omp.profiles[0].source = ui::OmpProfileSource::Managed;
    let second = ui::OmpProfile { id: "second".into(), ..settings.omp.profiles[0].clone() };
    settings.omp.profiles.push(second);
    core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], vec![]).unwrap();
    let profile = core.settings().unwrap().0.omp.default_profile;
    Fixture { _dir: dir, data, runtime, plugins, profile }
}
impl Fixture {
    /// Native plugin commands issued by one launch-time bridge preparation.
    async fn launch(&self, profile: &str) -> Result<usize, String> {
        let before = self.plugins.commands.load(Ordering::SeqCst);
        let result = self.runtime.ensure_bridge_for(profile).await.map_err(|error| error.to_string());
        result.map(|()| self.plugins.commands.load(Ordering::SeqCst) - before)
    }
    fn commands(&self) -> usize { self.plugins.commands.load(Ordering::SeqCst) }
    fn managed(&self) -> ManagedRuntime { ManagedRuntime::new(&self.data) }
    fn selection(&self) -> Selection { self.managed().selection().unwrap() }
    fn bridge(&self) -> PathBuf {
        let selected = self.selection();
        Active { version: selected.bridge_version, commit: selected.bridge_commit }.directory(&self.data).unwrap()
    }
    fn plugins_dir(&self, profile: &str) -> PathBuf {
        ManagedRuntime::paths_at(&self.managed().state_root(&self.selection()), profile).config_root.join("plugins")
    }
    fn publish(&self, change: impl FnOnce(&mut Selection)) {
        let mut selected = self.selection();
        change(&mut selected);
        crate::paths::create_private_dir(&self.managed().state_root(&selected)).unwrap();
        self.managed().publish(&selected).unwrap();
    }
}

#[tokio::test]
async fn confirmed_registration_is_reused_without_native_commands() {
    let f = fixture();
    assert_eq!(f.launch(&f.profile).await.unwrap(), 3, "cold launch links, lists and confirms");
    for _ in 0..3 {
        assert_eq!(f.launch(&f.profile).await.unwrap(), 0, "warm launch repeats no plugin command");
    }
}

#[tokio::test]
async fn registration_is_never_reused_for_another_profile() {
    let f = fixture();
    f.launch(&f.profile).await.unwrap();
    assert_eq!(f.launch("second").await.unwrap(), 3);
    assert_eq!(f.launch("second").await.unwrap(), 0);
    assert_eq!(f.launch(&f.profile).await.unwrap(), 0);
}

#[tokio::test]
async fn native_plugin_changes_invalidate_and_relink() {
    let f = fixture();
    f.launch(&f.profile).await.unwrap();
    let plugins = f.plugins_dir(&f.profile);
    // Disabled outside Noli: OMP must re-link and confirm the enabled bridge.
    let mut state = lock(&plugins);
    state["plugins"]["omp-noli"]["enabled"] = json!(false);
    save(&plugins, &state);
    assert!(f.launch(&f.profile).await.unwrap() >= 3);
    assert_eq!(lock(&plugins)["plugins"]["omp-noli"]["enabled"], true);
    assert_eq!(f.launch(&f.profile).await.unwrap(), 0);
    // Removed or retargeted link.
    std::fs::remove_file(plugins.join("node_modules/omp-noli")).unwrap();
    assert_eq!(f.launch(&f.profile).await.unwrap(), 3);
    assert_eq!(std::fs::canonicalize(plugins.join("node_modules/omp-noli")).unwrap(), f.bridge());
    // Other plugin installs rewrite the manifest/lock the native list reads.
    crate::paths::write_atomic(&plugins.join("package.json"), br#"{"dependencies":{"other":"1.0.0"}}"#, 0o600).unwrap();
    assert_eq!(f.launch(&f.profile).await.unwrap(), 3);
    // Project-level overrides under the command working directory.
    crate::paths::create_private_dir(&f.data.join(".omp")).unwrap();
    crate::paths::write_atomic(&f.data.join(".omp/plugin-overrides.json"), br#"{"disabled":["omp-noli"]}"#, 0o600).unwrap();
    assert_eq!(f.launch(&f.profile).await.unwrap(), 3);
    assert_eq!(f.launch(&f.profile).await.unwrap(), 0);
}

#[tokio::test]
async fn unsafe_registry_fails_launch_promptly_forgets_cache_and_releases_gate() {
    let f = fixture();
    f.launch(&f.profile).await.unwrap();
    let registry = f.plugins_dir(&f.profile).join("package.json");
    // The fixture plugin manager does not create this manifest.
    nix::unistd::mkfifo(&registry, nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR).unwrap();
    let before = f.commands();
    for _ in 0..2 {
        let error = tokio::time::timeout(std::time::Duration::from_secs(1), f.launch(&f.profile)).await.unwrap().unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");
    }
    assert_eq!(f.commands(), before, "unsafe registry never invokes native commands");
    // Another profile is not held behind the failed one. Its launch registers
    // the bridge with three fixture commands; 1 s timed out on the loaded
    // CI runner. 5 s stays under the 10 s registry observation
    // bound, so a launch that waited on the failed profile still fails here.
    assert_eq!(tokio::time::timeout(std::time::Duration::from_secs(5), f.launch("second")).await.unwrap().unwrap(), 3);
    std::fs::remove_file(&registry).unwrap();
    assert_eq!(f.launch(&f.profile).await.unwrap(), 3, "failure evicts the confirmed registration");
    assert_eq!(f.launch(&f.profile).await.unwrap(), 0);
}

#[tokio::test]
async fn stalled_observation_times_out_without_spawning_retry_workers() {
    let f = fixture();
    f.launch(&f.profile).await.unwrap();
    let workers = Arc::new(AtomicUsize::new(0));
    let started_count = workers.clone();
    let (started, observed) = tokio::sync::oneshot::channel();
    let started = parking_lot::Mutex::new(Some(started));
    // Dropping the sender on a test assertion failure also releases the worker.
    let (release, stalled) = std::sync::mpsc::channel::<()>();
    let stalled = parking_lot::Mutex::new(stalled);
    *f.runtime.omp_setup.bridge_observation_hook.lock() = Some(Arc::new(move || {
        started_count.fetch_add(1, Ordering::SeqCst);
        if let Some(started) = started.lock().take() { let _ = started.send(()); }
        let _ = stalled.lock().recv();
    }));
    let (runtime, profile) = (f.runtime.clone(), f.profile.clone());
    let first = tokio::spawn(async move { runtime.ensure_bridge_for(&profile).await });
    observed.await.unwrap();
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(11)).await;
    assert!(first.await.unwrap().unwrap_err().to_string().contains("observation timed out"));
    assert_eq!(f.runtime.omp_setup.bridge_observation.available_permits(), 0);
    for _ in 0..8 {
        let (runtime, profile) = (f.runtime.clone(), f.profile.clone());
        let retry = tokio::spawn(async move { runtime.ensure_bridge_for(&profile).await });
        tokio::task::yield_now().await;
        tokio::time::advance(std::time::Duration::from_secs(11)).await;
        assert!(retry.await.unwrap().unwrap_err().to_string().contains("observation timed out"));
        assert_eq!(workers.load(Ordering::SeqCst), 1, "retry must not enqueue a blocking worker");
        assert_eq!(f.runtime.omp_setup.bridge_observation.available_permits(), 0);
    }
    *f.runtime.omp_setup.bridge_observation_hook.lock() = None;
    release.send(()).unwrap();
    // Completion, not caller cancellation, releases admission.
    drop(f.runtime.omp_setup.bridge_observation.clone().acquire_owned().await.unwrap());
    tokio::time::resume();
    assert_eq!(f.launch(&f.profile).await.unwrap(), 3, "timeout forgets the confirmed registration");
    assert_eq!(f.launch(&f.profile).await.unwrap(), 0);
}

#[tokio::test]
async fn settings_revision_and_runtime_selection_changes_invalidate() {
    let f = fixture();
    f.launch(&f.profile).await.unwrap();
    // Any authoritative settings revision (overlays/source) re-confirms.
    let settings = f.runtime.core().settings().unwrap().0;
    f.runtime.core().apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], vec![]).unwrap();
    assert_eq!(f.launch(&f.profile).await.unwrap(), 3);
    assert_eq!(f.launch(&f.profile).await.unwrap(), 0);
    // New paired selection and state generation (activation of an update).
    f.publish(|selected| { selected.id = "next-generation".into(); selected.state_generation = "next-generation".into(); });
    assert_eq!(f.launch(&f.profile).await.unwrap(), 3);
    assert!(f.plugins_dir(&f.profile).starts_with(f.managed().state_root(&f.selection())));
    assert_eq!(f.launch(&f.profile).await.unwrap(), 0);
    // Bridge commit change selects a different immutable release directory.
    let next = Active { version: f.selection().bridge_version, commit: "b".repeat(40) };
    crate::bridge_updates::fixture_package(&next.directory(&f.data).unwrap(), &next.version);
    f.publish(|selected| selected.bridge_commit = next.commit.clone());
    assert_eq!(f.launch(&f.profile).await.unwrap(), 3);
    assert_eq!(std::fs::canonicalize(f.plugins_dir(&f.profile).join("node_modules/omp-noli")).unwrap(), next.directory(&f.data).unwrap());
    // Version change whose release is absent fails without native commands.
    let mut absent = semver::Version::parse(&next.version).unwrap();
    absent.patch += 1;
    f.publish(|selected| selected.bridge_version = absent.to_string());
    let before = f.commands();
    assert!(f.launch(&f.profile).await.is_err());
    assert_eq!(f.commands(), before);
}

#[tokio::test]
async fn corrupted_or_replaced_bridge_fails_safely_and_is_not_cached() {
    let f = fixture();
    f.launch(&f.profile).await.unwrap();
    let bridge = f.bridge();
    let schema = bridge.join("protocol/noli-bridge.schema.json");
    let original = std::fs::read(&schema).unwrap();
    // Same-length incompatible bytes: the content identity, not size, decides.
    let mut corrupt = original.clone();
    corrupt.fill(b' ');
    corrupt[0] = b'{';
    corrupt[original.len() - 1] = b'}';
    std::fs::write(&schema, &corrupt).unwrap();
    let before = f.commands();
    for _ in 0..2 {
        assert!(f.launch(&f.profile).await.is_err(), "corrupt bridge must fail every launch");
    }
    assert_eq!(f.commands(), before, "an invalid bridge is never registered");
    // Restored valid artifact: revalidated and re-confirmed, not trusted from before.
    std::fs::write(&schema, &original).unwrap();
    assert_eq!(f.launch(&f.profile).await.unwrap(), 3);
    // Unsafe addition (symlink) is rejected even though the manifest is unchanged.
    std::os::unix::fs::symlink("entry.ts", bridge.join("unsafe.ts")).unwrap();
    assert!(f.launch(&f.profile).await.is_err());
    std::fs::remove_file(bridge.join("unsafe.ts")).unwrap();
    // Replaced directory with identical bytes has a new identity: re-confirmed.
    let replacement = bridge.with_extension("replacement");
    assert!(std::process::Command::new("cp").arg("-a").arg(&bridge).arg(&replacement).status().unwrap().success());
    std::fs::remove_dir_all(&bridge).unwrap();
    std::fs::rename(&replacement, &bridge).unwrap();
    assert_eq!(f.launch(&f.profile).await.unwrap(), 3);
    assert_eq!(f.launch(&f.profile).await.unwrap(), 0);
}

#[tokio::test]
async fn failed_registration_is_not_cached_as_success() {
    let f = fixture();
    f.plugins.fail_list.store(true, Ordering::SeqCst);
    assert!(f.launch(&f.profile).await.is_err());
    assert!(f.launch(&f.profile).await.is_err());
    f.plugins.fail_list.store(false, Ordering::SeqCst);
    assert_eq!(f.launch(&f.profile).await.unwrap(), 3, "a failed confirmation is retried in full");
    // A previously confirmed registration is forgotten after a later failure.
    let plugins = f.plugins_dir(&f.profile);
    std::fs::remove_file(plugins.join("node_modules/omp-noli")).unwrap();
    f.plugins.fail_list.store(true, Ordering::SeqCst);
    assert!(f.launch(&f.profile).await.is_err());
    f.plugins.fail_list.store(false, Ordering::SeqCst);
    assert_eq!(f.launch(&f.profile).await.unwrap(), 3);
}
