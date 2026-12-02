//! Explicit, application-owned native provider CLI updates. Discovery never installs.
//! npm HTTPS metadata supplies exact versions and SHA-512 provenance (not a vendor
//! signature). No npm lifecycle scripts, system tools, credentials or live children
//! are touched. Each completed release remains immutable for existing consumers.
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Weak, atomic::{AtomicBool, Ordering}};
use std::time::Duration;

use base64::Engine;
use noli_ui_api as ui;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

use crate::paths::{create_private_dir, write_atomic};
use crate::release_http::Releases;
use crate::runtime::{Failure, Result as RuntimeResult, Runtime};
type Result<T, E = String> = std::result::Result<T, E>;
mod sdk;
mod retention;
const REGISTRY: &str = "https://registry.npmjs.org";
const CHECK_CADENCE: Duration = Duration::from_secs(15 * 60);
const METADATA_LIMIT: usize = 1024 * 1024;
const ARCHIVE_LIMIT: u64 = 512 * 1024 * 1024;
const TREE_LIMIT: u64 = 2 * 1024 * 1024 * 1024;
const FILE_LIMIT: u64 = 1024 * 1024 * 1024;
const ENTRY_LIMIT: usize = 4096;
// A host retains at most 64 workers. Keep room for their old/current releases
// and concurrent admission without retaining an unbounded installation history.
const VERIFIED_RELEASE_LIMIT: usize = 128;

#[derive(Debug, Clone, Copy)]
enum Kind { Codex, Claude }
impl Kind {
    fn key(self) -> &'static str { match self { Self::Codex => "codex", Self::Claude => "claude-code" } }
    fn label(self) -> &'static str { match self { Self::Codex => "Codex", Self::Claude => "Claude Code" } }
    fn package(self) -> &'static str { match self { Self::Codex => "@openai/codex", Self::Claude => "@anthropic-ai/claude-code" } }
    fn state(self, setup: &mut ui::OmpSetup) -> &mut ui::OmpUpdate {
        match self { Self::Codex => &mut setup.codex_update, Self::Claude => &mut setup.claude_code_update }
    }
    fn executable(self) -> &'static str {
        match (self, cfg!(windows)) { (Self::Codex, false) => "codex", (Self::Codex, true) => "codex.exe", (Self::Claude, false) => "claude", (Self::Claude, true) => "claude.exe" }
    }
}

struct ComponentState {
    /// Admission, not a data lock: one check/install owns a component's active
    /// pointer. At most one explicit intent waits behind an in-flight check.
    admission: Arc<tokio::sync::Semaphore>,
    loaded: tokio::sync::OnceCell<()>,
    selected: Mutex<Option<SelectedCli>>,
    verified: Arc<VerifiedExecutable>,
}
impl Default for ComponentState {
    fn default() -> Self { Self { admission: Arc::new(tokio::sync::Semaphore::new(1)), loaded: Default::default(), selected: Default::default(), verified: Default::default() } }
}
pub(crate) struct ProviderClis {
    directory: PathBuf,
    releases: Releases,
    codex: ComponentState,
    claude: ComponentState,
    started: AtomicBool,
    sdk_verified: Arc<sdk::Verifier>,
    sdk_discovery: sdk::Discovery,
    runtime_verified: Arc<VerifiedExecutable>,
    /// Weak identities never retain a release after its final runtime/process
    /// owner drops. Dead entries are pruned on the next resolution.
    pins: Mutex<HashMap<(PathBuf, PathBuf), Weak<PinnedCli>>>,
}
/// A selection is an immutable exact release, never a system executable alias.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SelectedCli {
    pub(crate) version: String,
    release: String,
    executable: String,
    sha256: String,
    wrapper_package: String,
    wrapper_integrity: String,
    native_package: String,
    native_version: String,
    tarball: String,
    integrity: String,
    #[serde(default)]
    sdk: Option<sdk::Selection>,
}
struct PinnedCli {
    selected: SelectedCli,
    runtime: PathBuf,
    executable: PathBuf,
    sdk_module: Option<PathBuf>,
    runtime_sha256: String,
    _lease: Option<noli_platform::fs::LockedFile>,
}
#[derive(Debug, Clone)]
struct Release {
    version: String,
    wrapper_integrity: String,
    native_package: String,
    native_version: String,
    tarball: String,
    integrity: String,
    digest: [u8; 64],
    executable: String,
    sdk: Option<sdk::Release>,
}
impl Release {
    fn offer(&self, kind: Kind) -> ui::ProviderUpdateOffer {
        let mut hash = Sha256::new();
        for field in [kind.key(), &self.version, &self.wrapper_integrity, &self.native_package, &self.native_version, &self.integrity] {
            hash_offer_field(&mut hash, field);
        }
        if let Some(sdk) = &self.sdk { sdk.hash_offer(&mut hash); }
        let mut fingerprint = [0; 16];
        fingerprint.copy_from_slice(&hash.finalize()[..16]);
        ui::ProviderUpdateOffer {
            id: format!("{:032x}", u128::from_be_bytes(fingerprint)),
            version: self.version.clone(),
            sdk_version: self.sdk.as_ref().map(|sdk| sdk.version.clone()),
        }
    }
}
fn hash_offer_field(hash: &mut Sha256, field: &str) {
    hash.update((field.len() as u64).to_be_bytes());
    hash.update(field);
}
enum InstallOutcome { Succeeded, Stale(Option<ui::ProviderUpdateOffer>) }
struct Candidate { staging: Staging, selected: SelectedCli }
/// Large recursive cleanup runs off async workers and touches only this attempt.
struct Staging { path: PathBuf }
impl Staging {
    fn path(&self) -> &Path { &self.path }
}
impl Drop for Staging {
    fn drop(&mut self) {
        let path = self.path.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn_blocking(move || { let _ = std::fs::remove_dir_all(path); });
        } else { let _ = std::fs::remove_dir_all(path); }
    }
}

#[derive(Default)]
struct VerifiedExecutable {
    known: Mutex<VecDeque<(PathBuf, String, noli_platform::fs::Stamp)>>,
    #[cfg(test)]
    hashes: std::sync::atomic::AtomicUsize,
}
impl VerifiedExecutable {
    /// Call only on the blocking pool. Check executable permissions even on cache
    /// hits, and never hold the cache lock over stat/hash.
    fn verify(&self, root: &Path, path: &Path, expected: &str, cancel: &CancellationToken) -> Result<()> {
        cancelled(cancel)?;
        regular_ancestors(root, path)?;
        let before = executable_stamp(path)?;
        {
            let mut known = self.known.lock();
            if let Some(index) = known.iter().position(|(known_path, hash, stamp)| known_path == path && hash == expected && *stamp == before) {
                let entry = known.remove(index).expect("verified executable entry");
                known.push_back(entry);
                return Ok(());
            }
        }
        let digest = digest_file(path, cancel)?;
        #[cfg(test)]
        self.hashes.fetch_add(1, Ordering::Relaxed);
        if digest != expected || executable_stamp(path)? != before { return Err("Selected native executable no longer matches its verified identity".into()); }
        let mut known = self.known.lock();
        known.retain(|(known_path, _, _)| known_path != path);
        if known.len() == VERIFIED_RELEASE_LIMIT { known.pop_front(); }
        known.push_back((path.to_owned(), expected.to_owned(), before));
        Ok(())
    }
}
fn regular_metadata(path: &Path) -> Result<std::fs::Metadata> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| "Selected native file is missing")?;
    if !metadata.is_file() { return Err("Selected native file is not a regular file".into()); }
    Ok(metadata)
}
// SDK modules and dependency data need only be regular files, not executables.
fn regular_stamp(path: &Path) -> Result<noli_platform::fs::Stamp> {
    let metadata = regular_metadata(path)?;
    noli_platform::fs::Stamp::with_metadata(path, &metadata, false).map_err(|_| "Cannot inspect selected native file".into())
}
fn executable_stamp(path: &Path) -> Result<noli_platform::fs::Stamp> {
    let metadata = regular_metadata(path)?;
    #[cfg(unix)]
    if !noli_platform::fs::is_executable(path, &metadata) { return Err("Selected native file is not executable".into()); }
    noli_platform::fs::Stamp::with_metadata(path, &metadata, false).map_err(|_| "Cannot inspect selected native executable".into())
}
fn regular_ancestors(root: &Path, path: &Path) -> Result<()> {
    let relative = path.strip_prefix(root).map_err(|_| "Native file escapes selected release")?;
    let mut parent = root.to_owned();
    for component in relative.components().take(relative.components().count().saturating_sub(1)) {
        if !matches!(component, Component::Normal(_)) { return Err("Unsafe native release path".into()); }
        parent.push(component);
        if !std::fs::symlink_metadata(&parent).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) { return Err("Selected native release contains an unsafe directory".into()); }
    }
    if !std::fs::symlink_metadata(root).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) { return Err("Unsafe selected native release directory".into()); }
    Ok(())
}

impl ProviderClis {
    /// Construction has no filesystem/network effects; initial selection authority
    /// validation happens once on the blocking pool. Execution verifies its files.
    pub(crate) fn new(data: &Path) -> Self {
        Self { directory: data.join("provider-clis"), releases: Releases::default(), codex: Default::default(), claude: Default::default(), started: AtomicBool::new(false), sdk_verified: Default::default(), sdk_discovery: Default::default(), runtime_verified: Default::default(), pins: Default::default() }
    }
    fn component(&self, kind: Kind) -> &ComponentState { match kind { Kind::Codex => &self.codex, Kind::Claude => &self.claude } }
    fn root(&self, kind: Kind) -> PathBuf { self.directory.join(kind.key()) }
    async fn load(&self, kind: Kind, cancel: &CancellationToken) -> Result<()> {
        let component = self.component(kind);
        component.loaded.get_or_try_init(|| async {
            let root = self.root(kind);
            let cancel = cancel.clone();
            let selected = blocking(move || read_selection(&root, kind, &cancel)).await?;
            *component.selected.lock() = selected;
            Ok::<(), String>(())
        }).await?;
        Ok(())
    }
    async fn verified_selection(&self, kind: Kind, cancel: &CancellationToken) -> Result<(SelectedCli, PathBuf)> {
        self.load(kind, cancel).await?;
        let selected = self.component(kind).selected.lock().clone().ok_or("Install the official client in Settings before using subscription accounts")?;
        let release = self.root(kind).join("releases").join(&selected.release);
        let executable = release.join("package").join(&selected.executable);
        let cache = self.component(kind).verified.clone();
        let token = cancel.clone();
        let expected = selected.sha256.clone();
        let path = executable.clone();
        blocking(move || cache.verify(&release, &path, &expected, &token)).await?;
        Ok((selected, executable))
    }
    async fn verified_sdk(&self, kind: Kind, selected: &SelectedCli, cancel: &CancellationToken) -> Result<Option<PathBuf>> {
        let release = self.root(kind).join("releases").join(&selected.release);
        let sdk_verified = self.sdk_verified.clone();
        let token = cancel.clone();
        match selected.sdk.clone() {
            Some(sdk) => blocking(move || sdk_verified.module(&release, &sdk, &token)).await.map(Some),
            None if matches!(kind, Kind::Claude) => Err("Update Claude Code in Settings to install its official SDK".into()),
            None => Ok(None),
        }
    }
    async fn discover(&self, kind: Kind, cancel: &CancellationToken) -> Result<Release> {
        // Validate platform before fetching anything; do not offer unusable builds.
        let platform = platform(kind)?;
        let client = client()?;
        let wrapper = metadata(&self.releases, &client, &format!("{REGISTRY}/{}/latest", kind.package()), cancel).await?;
        let (version, native_package, native_version, executable) = native_identity(kind, &platform, &wrapper)?;
        let (_, wrapper_integrity, _) = archive_identity(&wrapper, kind.package(), &version)?;
        let native = metadata(&self.releases, &client, &format!("{REGISTRY}/{native_package}/{native_version}"), cancel).await?;
        let (tarball, integrity, digest) = archive_identity(&native, &native_package, &native_version)?;
        validate_platform_manifest(&native, &platform)?;
        let sdk = if matches!(kind, Kind::Claude) { Some(sdk::discover(&self.sdk_discovery, &self.releases, &client, &version, cancel).await?) } else { None };
        Ok(Release { version, wrapper_integrity, native_package, native_version, tarball, integrity, digest, executable, sdk })
    }
    async fn check(&self, kind: Kind, cancel: &CancellationToken) -> Result<(Release, Option<ui::ProviderUpdateOffer>)> {
        self.load(kind, cancel).await?;
        let release = self.discover(kind, cancel).await?;
        let (mut available, same_version) = {
            let selected = self.component(kind).selected.lock();
            (needs_release(selected.as_ref(), &release), selected.as_ref().is_some_and(|s| s.version == release.version))
        };
        // Intact authority can outlive its executable or SDK dependencies. Repair
        // the same version only; normal availability already covers upgrades.
        if !available && same_version {
            let health = async {
                let (selected, _) = self.verified_selection(kind, cancel).await?;
                self.verified_sdk(kind, &selected, cancel).await
            }.await;
            if health.is_err() {
                cancelled(cancel)?;
                available = true;
            }
        }
        let offer = available.then(|| release.offer(kind));
        Ok((release, offer))
    }
    async fn install(&self, kind: Kind, mut release: Release, cancel: &CancellationToken, phase: impl Fn(ui::OmpUpdatePhase)) -> Result<SelectedCli> {
        cancelled(cancel)?;
        let root = self.root(kind);
        let token = cancel.clone();
        let (staging, stage_owner, install_admission) = blocking({ let root = root.clone(); move || retention::stage(&root, kind, &token) }).await?;
        let archive = staging.path().join("native.tgz");
        phase(ui::OmpUpdatePhase::Downloading);
        let client = client()?;
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err("Provider CLI update cancelled; previous selection retained".into()),
            response = self.releases.get(&client, &release.tarball) => response.map_err(|e| e.to_string())?,
        };
        validate_response(&response, &release.tarball)?;
        crate::managed_omp::save_npm_archive(response, &archive, &release.digest, cancel, ARCHIVE_LIMIT).await?;
        phase(ui::OmpUpdatePhase::Installing);
        let token = cancel.clone();
        let sdk_release = release.sdk.take();
        let mut candidate = blocking(move || prepare_candidate(staging, kind, release, &token)).await?;
        if let Some(release) = sdk_release {
            let runtime = self.embedded_runtime().await?;
            candidate.selected.sdk = Some(sdk::install(self, &runtime, candidate.staging.path(), release, cancel).await?);
            let path = candidate.staging.path().join("provenance.json");
            let bytes = serde_json::to_vec(&candidate.selected).map_err(|_| "Cannot encode native SDK identity")?;
            blocking(move || write_atomic(&path, &bytes, 0o600).map_err(|_| "Cannot persist native SDK identity".into())).await?;
        }
        phase(ui::OmpUpdatePhase::Verifying);
        version_smoke(&candidate.staging.path().join("package").join(&candidate.selected.executable), kind, &candidate.selected.version, candidate.staging.path(), cancel).await?;
        let token = cancel.clone();
        // Await the blocking publisher even on cancellation. It checks the token
        // immediately before the atomic commit; dropping this future must not
        // release admission while a detached worker could still select a release.
        let selected = blocking(move || {
            let _ownership = (stage_owner, install_admission);
            verify_candidate(&candidate, &token)?;
            std::fs::remove_dir_all(candidate.staging.path().join("smoke-home")).map_err(|_| "Cannot discard isolated CLI version-probe state")?;
            publish(&root, candidate, &token)
        }).await?;
        *self.component(kind).selected.lock() = Some(selected.clone());
        Ok(selected)
    }
    async fn embedded_runtime(&self) -> Result<PathBuf> { self.embedded_identity().await.map(|(path, _)| path) }
    async fn embedded_identity(&self) -> Result<(PathBuf, String)> {
        let data = self.directory.parent().ok_or("Invalid native client directory")?.to_owned();
        blocking(move || {
            let managed = crate::managed_omp::ManagedRuntime::with_tool_path(&data, None);
            let selected = managed.selection()?;
            Ok((managed.binary_path(&selected.binary), selected.binary.sha256))
        }).await
    }
}

#[async_trait::async_trait]
impl noli_gateway::provider::native_cli::NativeRuntimeResolver for ProviderClis {
    async fn resolve(&self, family: noli_gateway::ProviderFamily, cancel: &CancellationToken) -> std::result::Result<noli_gateway::provider::native_cli::NativeRuntime, noli_gateway::provider::ProviderError> {
        use noli_gateway::provider::{ProviderError, native_cli::NativeRuntime};
        let kind = match family {
            noli_gateway::ProviderFamily::Anthropic => Kind::Claude,
            noli_gateway::ProviderFamily::OpenAi => Kind::Codex,
            _ => return Err(ProviderError::Unsupported("official native client family".into())),
        };
        let (selected, executable) = self.verified_selection(kind, cancel).await.map_err(ProviderError::Unsupported)?;
        let sdk_module = self.verified_sdk(kind, &selected, cancel).await.map_err(ProviderError::Unsupported)?;
        let (runtime, runtime_sha256) = self.embedded_identity().await.map_err(ProviderError::Unsupported)?;
        let release = self.root(kind).join("releases").join(&selected.release);
        let lease = blocking(move || retention::lease(&release)).await.map_err(ProviderError::Unsupported)?;
        let key = (executable.clone(), runtime.clone());
        let pin = {
            let mut pins = self.pins.lock();
            pins.retain(|_, pin| pin.strong_count() != 0);
            match pins.get(&key).and_then(Weak::upgrade) {
                Some(pin) if pin.selected == selected && pin.runtime_sha256 == runtime_sha256 && pin.sdk_module == sdk_module => pin,
                Some(_) => return Err(ProviderError::Unsupported("Native runtime identity changed at a retained path".into())),
                None => {
                    let pin = Arc::new(PinnedCli { selected, runtime: runtime.clone(), executable: executable.clone(), sdk_module: sdk_module.clone(), runtime_sha256, _lease: lease });
                    pins.insert(key, Arc::downgrade(&pin));
                    pin
                }
            }
        };
        let pinned = NativeRuntime { runtime, executable, sdk_module, retention: Some(pin) };
        self.verify(family, &pinned, cancel).await?;
        Ok(pinned)
    }
    async fn verify(&self, family: noli_gateway::ProviderFamily, pinned: &noli_gateway::provider::native_cli::NativeRuntime, cancel: &CancellationToken) -> std::result::Result<(), noli_gateway::provider::ProviderError> {
        use noli_gateway::provider::ProviderError;
        if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
        let kind = match family {
            noli_gateway::ProviderFamily::Anthropic => Kind::Claude,
            noli_gateway::ProviderFamily::OpenAi => Kind::Codex,
            _ => return Err(ProviderError::Unsupported("official native client family".into())),
        };
        let pin = pinned.retention.clone().and_then(|guard| guard.downcast::<PinnedCli>().ok())
            .ok_or_else(|| ProviderError::Unsupported("Native runtime has no retained verified identity".into()))?;
        let registered = self.pins.lock().get(&(pinned.executable.clone(), pinned.runtime.clone())).and_then(Weak::upgrade);
        if registered.as_ref().is_none_or(|registered| !Arc::ptr_eq(registered, &pin))
            || pin.selected.wrapper_package != kind.package() || pin.sdk_module != pinned.sdk_module
            || pin.runtime != pinned.runtime || pin.executable != pinned.executable {
            return Err(ProviderError::Unsupported("Native runtime differs from its retained verified identity".into()));
        }
        let release = self.root(kind).join("releases").join(&pin.selected.release);
        let native = self.component(kind).verified.clone();
        let runtime = self.runtime_verified.clone();
        let sdk = self.sdk_verified.clone();
        let token = cancel.clone();
        let result = blocking(move || {
            native.verify(&release, &pin.executable, &pin.selected.sha256, &token)?;
            if let Some(selected) = &pin.selected.sdk {
                if Some(sdk.module(&release, selected, &token)?) != pin.sdk_module { return Err("Native SDK differs from its retained identity".into()); }
            } else if matches!(kind, Kind::Claude) { return Err("Native Claude runtime has no verified SDK identity".into()); }
            let root = pin.runtime.parent().ok_or("Invalid retained native runtime path")?;
            runtime.verify(root, &pin.runtime, &pin.runtime_sha256, &token)
        }).await;
        if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
        result.map_err(ProviderError::Unsupported)
    }
    fn available(&self, family: noli_gateway::ProviderFamily) -> bool {
        let kind = match family {
            noli_gateway::ProviderFamily::Anthropic => Kind::Claude,
            noli_gateway::ProviderFamily::OpenAi => Kind::Codex,
            _ => return false,
        };
        // Unloaded is unknown: the first resolve reads the selection. Claude
        // also needs the official SDK its resolve requires.
        let component = self.component(kind);
        component.loaded.get().is_none()
            || component.selected.lock().as_ref().is_some_and(|selected| selected.sdk.is_some() || !matches!(kind, Kind::Claude))
    }
}

impl Runtime {
    pub(crate) fn start_provider_cli_updates(self: &Arc<Self>) {
        if self.omp_setup.provider_clis.started.swap(true, Ordering::AcqRel) { return; }
        let weak = Arc::downgrade(self);
        let shutdown = self.omp_setup.shutdown.clone();
        tokio::spawn(async move {
            loop {
                if shutdown.is_cancelled() { break; }
                let Some(runtime) = weak.upgrade() else { break; };
                let _ = runtime.check_codex_update().await;
                let _ = runtime.check_claude_code_update().await;
                drop(runtime);
                if !next_check(&shutdown).await { break; }
            }
        });
    }
    pub(crate) async fn check_codex_update(self: &Arc<Self>) -> RuntimeResult<()> { self.schedule_provider_cli_check(Kind::Codex); Ok(()) }
    pub(crate) async fn check_claude_code_update(self: &Arc<Self>) -> RuntimeResult<()> { self.schedule_provider_cli_check(Kind::Claude); Ok(()) }
    pub(crate) fn update_codex(self: &Arc<Self>, offer: Option<String>, operation_id: Option<String>) -> RuntimeResult<()> {
        self.schedule_provider_cli_install(Kind::Codex, offer, operation_id)
    }
    pub(crate) fn update_claude_code(self: &Arc<Self>, offer: Option<String>, operation_id: Option<String>) -> RuntimeResult<()> {
        self.schedule_provider_cli_install(Kind::Claude, offer, operation_id)
    }
    fn schedule_provider_cli_check(self: &Arc<Self>, kind: Kind) {
        let clis = self.omp_setup.provider_clis.clone();
        let cancel = self.omp_setup.shutdown.clone();
        if cancel.is_cancelled() { return; }
        let Ok(permit) = clis.component(kind).admission.clone().try_acquire_owned() else { return; };
        if !self.update_setup_if(|setup| {
            let state = kind.state(setup);
            if state.updating { return false; }
            begin(state, false);
            true
        }) { return; }
        let runtime = self.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let result = clis.check(kind, &cancel).await.map(|(_, offer)| offer);
            let current = clis.component(kind).selected.lock().as_ref().map(|s| s.version.clone());
            runtime.update_setup(|setup| {
                let state = kind.state(setup);
                state.current_version = current;
                state.checking = false;
                state.can_update = platform(kind).is_ok();
                // An intent admitted during discovery keeps the published offer
                // stable until its own recheck resolves it.
                if state.updating { return; }
                match result {
                    Ok(offer) => record_discovery(state, offer, false),
                    Err(error) => {
                        state.error = Some(error);
                        state.error_kind = Some(ui::OmpUpdateErrorKind::Check);
                    }
                }
            });
        });
    }
    fn schedule_provider_cli_install(self: &Arc<Self>, kind: Kind, offer: Option<String>, operation_id: Option<String>) -> RuntimeResult<()> {
        let cancel = self.omp_setup.shutdown.clone();
        let mut admission = Ok(None);
        self.update_setup_if(|setup| {
            let state = kind.state(setup);
            if operation_id.as_ref().is_some_and(|id| state.operation.as_ref().is_some_and(|op| &op.id == id)) { return false; }
            let published = state.offer.as_ref().map(|offer| &offer.id);
            if offer.as_ref().is_some_and(|offer| Some(offer) != published) {
                admission = Err(Failure::conflict("provider_update.offer_stale", format!("The {} update offer is no longer current. Check for updates and try again.", kind.label())));
                return false;
            }
            if state.updating || cancel.is_cancelled() { return false; }
            let expected = published.cloned();
            state.operation = Some(ui::ProviderUpdateOperation {
                id: operation_id.unwrap_or_else(|| uuid::Uuid::now_v7().to_string()),
                offer: expected.clone().unwrap_or_default(),
                state: ui::ProviderUpdateOperationState::Running,
                version: None, sdk_version: None, error: None,
                started_ms: crate::reactor::now_ms(), finished_ms: None,
            });
            begin(state, true);
            admission = Ok(Some(expected));
            true
        });
        let Some(expected) = admission? else { return Ok(()); };
        let runtime = self.clone();
        tokio::spawn(async move { runtime.run_provider_cli_install(kind, expected, cancel).await; });
        Ok(())
    }
    async fn run_provider_cli_install(&self, kind: Kind, expected: Option<String>, cancel: CancellationToken) {
        let clis = &self.omp_setup.provider_clis;
        let component = clis.component(kind);
        // At most one intent waits behind an active discovery. It owns admission
        // through publication, not any data lock across the slow work.
        let permit = tokio::select! {
            biased;
            () = cancel.cancelled() => Err("Provider CLI update cancelled; previous selection retained".into()),
            permit = component.admission.acquire() => permit.map_err(|_| "Provider CLI update admission closed".to_owned()),
        };
        let result: Result<InstallOutcome> = match &permit {
            Ok(_) => async {
                let (release, offer) = clis.check(kind, &cancel).await?;
                if expected.as_ref().is_some_and(|expected| offer.as_ref().is_none_or(|offer| &offer.id != expected)) {
                    return Ok(InstallOutcome::Stale(offer));
                }
                let install = offer.is_some();
                if expected.is_none() {
                    // First-time legacy installs have nothing to bind to at
                    // admission. Use the candidate from their own recheck.
                    let id = offer.as_ref().map_or_else(|| release.offer(kind).id, |offer| offer.id.clone());
                    self.update_setup(|setup| {
                        let state = kind.state(setup);
                        if let Some(op) = &mut state.operation { op.offer = id; }
                        record_discovery(state, offer, true);
                    });
                }
                if install {
                    clis.install(kind, release, &cancel, |phase| self.update_setup(|setup| kind.state(setup).phase = Some(phase))).await?;
                }
                Ok(InstallOutcome::Succeeded)
            }.await,
            Err(error) => Err(error.clone()),
        };
        let (version, sdk_version) = component.selected.lock().as_ref().map(|s| (Some(s.version.clone()), s.sdk.as_ref().map(|sdk| sdk.version.clone()))).unwrap_or_default();
        self.update_setup(|setup| {
            use ui::ProviderUpdateOperationState::{Failed, Stale, Succeeded};
            let state = kind.state(setup);
            state.current_version = version.clone();
            state.checking = false;
            state.updating = false;
            state.phase = None;
            state.can_update = platform(kind).is_ok();
            let (outcome, error) = match result {
                Ok(InstallOutcome::Stale(offer)) => {
                    let message = if offer.is_some() {
                        format!("A different {} release appeared. Review the new offer and try again.", kind.label())
                    } else {
                        format!("The {} release is no longer available to install. Check for updates again.", kind.label())
                    };
                    record_discovery(state, offer, true);
                    (Stale, Some(message))
                }
                Ok(InstallOutcome::Succeeded) => { record_discovery(state, None, true); (Succeeded, None) }
                Err(error) => (Failed, Some(error)),
            };
            state.error = error.clone();
            state.error_kind = error.as_ref().map(|_| ui::OmpUpdateErrorKind::Update);
            if let Some(op) = &mut state.operation {
                op.state = outcome;
                if outcome == Succeeded { op.version = version; op.sdk_version = sdk_version; }
                op.error = error;
                op.finished_ms = Some(crate::reactor::now_ms());
            }
        });
        drop(permit);
    }
}
fn begin(state: &mut ui::OmpUpdate, install: bool) {
    state.checking = !install;
    state.updating = install;
    state.phase = install.then_some(ui::OmpUpdatePhase::Preparing);
    if install || state.error_kind != Some(ui::OmpUpdateErrorKind::Update) { state.error = None; state.error_kind = None; }
}
async fn next_check(cancel: &CancellationToken) -> bool {
    tokio::select! { biased; () = cancel.cancelled() => false, () = tokio::time::sleep(CHECK_CADENCE) => true }
}
fn newer_release(current: Option<&str>, latest: &str) -> bool {
    semver::Version::parse(latest).is_ok_and(|latest| {
        current.and_then(|s| semver::Version::parse(s).ok()).is_none_or(|current| latest > current)
    })
}
fn needs_release(current: Option<&SelectedCli>, release: &Release) -> bool {
    newer_release(current.map(|current| current.version.as_str()), &release.version)
        || current.is_some_and(|current| current.version == release.version && release.sdk.as_ref().is_some_and(|sdk| sdk::changed(current.sdk.as_ref(), sdk)))
}
fn record_discovery(state: &mut ui::OmpUpdate, offer: Option<ui::ProviderUpdateOffer>, install: bool) {
    state.available_version = offer.as_ref().map(|offer| offer.version.clone());
    state.offer = offer;
    state.checked_ms = Some(crate::reactor::now_ms());
    if install || state.error_kind != Some(ui::OmpUpdateErrorKind::Update) { state.error = None; state.error_kind = None; }
}
fn cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() { Err("Provider CLI update cancelled; previous selection retained".into()) } else { Ok(()) }
}
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|_| "Provider CLI preparation was interrupted".to_owned())?
}
fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder().https_only(true).redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15)).timeout(Duration::from_secs(600)).user_agent("Noli-provider-cli-updates")
        .build().map_err(|_| "Cannot initialize provider CLI downloads".into())
}
fn validate_response(response: &reqwest::Response, url: &str) -> Result<()> {
    if response.url().as_str() != url { return Err("Unexpected native package response URL".into()); }
    if !response.status().is_success() { return Err(format!("Official native package request refused (HTTP {})", response.status().as_u16())); }
    Ok(())
}
async fn metadata(releases: &Releases, client: &reqwest::Client, url: &str, cancel: &CancellationToken) -> Result<Value> {
    metadata_bounded(releases, client, url, cancel, METADATA_LIMIT).await
}
async fn metadata_bounded(releases: &Releases, client: &reqwest::Client, url: &str, cancel: &CancellationToken, limit: usize) -> Result<Value> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err("Provider CLI discovery cancelled".into()),
        result = async {
            let mut response = releases.get(client, url).await.map_err(|e| e.to_string())?;
            validate_response(&response, url)?;
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| "Native package metadata interrupted")? {
                if bytes.len().saturating_add(chunk.len()) > limit { return Err("Native package metadata exceeds limit".into()); }
                bytes.extend_from_slice(&chunk);
            }
            blocking(move || serde_json::from_slice(&bytes).map_err(|_| "Invalid native package metadata".into())).await
        } => result,
    }
}
fn stable(text: &str) -> Result<()> {
    let version = semver::Version::parse(text).map_err(|_| "Invalid stable provider CLI version")?;
    if !version.pre.is_empty() || !version.build.is_empty() || version.to_string() != text { return Err("Provider CLI latest channel is not an exact stable version".into()); }
    Ok(())
}
#[derive(Debug)]
struct Platform { os: &'static str, cpu: &'static str, suffix: String, triple: String }
fn platform(kind: Kind) -> Result<Platform> {
    platform_for(kind, std::env::consts::OS, std::env::consts::ARCH, cfg!(target_env = "musl"))
}
fn platform_for(kind: Kind, os: &str, arch: &str, musl: bool) -> Result<Platform> {
    let (cpu, rust_cpu) = match arch { "x86_64" => ("x64", "x86_64"), "aarch64" => ("arm64", "aarch64"), _ => return Err("Provider CLI native updates support x86-64 and ARM64 only".into()) };
    let (os, target) = match os { "macos" => ("darwin", "apple-darwin"), "linux" => ("linux", "unknown-linux-musl"), "windows" => ("win32", "pc-windows-msvc"), _ => return Err("Provider CLI native updates support macOS, Linux and Windows only".into()) };
    let libc = if matches!(kind, Kind::Claude) && os == "linux" && musl { "-musl" } else { "" };
    Ok(Platform { os, cpu, suffix: format!("{os}-{cpu}{libc}"), triple: format!("{rust_cpu}-{target}") })
}
fn native_identity(kind: Kind, platform: &Platform, wrapper: &Value) -> Result<(String, String, String, String)> {
    if wrapper["name"] != kind.package() { return Err("Provider CLI wrapper package identity mismatch".into()); }
    let version = wrapper["version"].as_str().ok_or("Missing provider CLI version")?;
    stable(version)?;
    let native_alias = format!("{}-{}", kind.package(), platform.suffix);
    let dependency = wrapper["optionalDependencies"][&native_alias].as_str().ok_or("Latest provider CLI has no official native package for this platform")?;
    let (native_package, native_version, executable) = match kind {
        Kind::Codex => {
            let native_version = format!("{version}-{}", platform.suffix);
            let (package, version) = if dependency == format!("npm:{}@{native_version}", kind.package()) {
                (kind.package().to_owned(), native_version)
            } else if dependency == version {
                (native_alias, version.to_owned())
            } else { return Err("Codex native dependency is not the wrapper's exact platform version".into()); };
            (package, version, format!("vendor/{}/bin/{}", platform.triple, kind.executable()))
        }
        Kind::Claude => {
            if dependency != version { return Err("Claude Code native dependency is not the wrapper's exact version".into()); }
            (native_alias, version.to_owned(), kind.executable().into())
        }
    };
    Ok((version.into(), native_package, native_version, executable))
}
fn validate_platform_manifest(manifest: &Value, platform: &Platform) -> Result<()> {
    for (key, expected) in [("os", platform.os), ("cpu", platform.cpu)] {
        if !manifest[key].as_array().is_some_and(|values| values.iter().any(|v| v == expected)) { return Err("Native package platform identity mismatch".into()); }
    }
    Ok(())
}
fn archive_identity(metadata: &Value, package: &str, version: &str) -> Result<(String, String, [u8; 64])> {
    if metadata["name"] != package || metadata["version"] != version { return Err("Native package exact-version identity mismatch".into()); }
    let basename = package.rsplit('/').next().ok_or("Invalid native package name")?;
    let tarball = format!("{REGISTRY}/{package}/-/{basename}-{version}.tgz");
    if metadata["dist"]["tarball"] != tarball { return Err("Native package archive is outside its official registry path".into()); }
    let integrity = metadata["dist"]["integrity"].as_str().ok_or("Native package requires SHA-512 integrity")?;
    let encoded = integrity.strip_prefix("sha512-").ok_or("Native package requires SHA-512 integrity")?;
    let mut digest = [0; 64];
    if base64::engine::general_purpose::STANDARD.decode_slice(encoded, &mut digest).map_err(|_| "Invalid native package integrity")? != digest.len() { return Err("Invalid native package integrity".into()); }
    Ok((tarball, integrity.into(), digest))
}
fn safe_relative(text: &str) -> Result<PathBuf> {
    if text.is_empty() || text.len() > 1024 || text.contains(['\\', ':', '\0']) || text.split('/').any(|part| part == ".." || part == "." || part.is_empty()) { return Err("Unsafe native package path".into()); }
    let path = Path::new(text);
    if !path.components().all(|part| matches!(part, Component::Normal(_))) { return Err("Unsafe native package path".into()); }
    Ok(path.to_owned())
}
fn extract(archive: &Path, directory: &Path, release: &Release, cancel: &CancellationToken) -> Result<()> {
    create_private_dir(directory).map_err(|_| "Cannot create native package directory")?;
    let input = noli_platform::fs::open_no_follow(archive).map_err(|_| "Cannot open verified native archive")?;
    let decoder = flate2::read::GzDecoder::new(input);
    let mut archive = tar::Archive::new(decoder.take(TREE_LIMIT + 1));
    let mut seen = HashSet::new();
    let mut bytes = 0_u64;
    let mut buffer = vec![0; 64 * 1024];
    for entry in archive.entries().map_err(|_| "Cannot read native package archive")? {
        cancelled(cancel)?;
        let mut entry = entry.map_err(|_| "Invalid native package archive entry")?;
        let name = entry.path().map_err(|_| "Invalid native package archive path")?.into_owned();
        let text = name.to_str().ok_or("Non-UTF-8 native package path")?.trim_end_matches('/');
        let path = safe_relative(text)?;
        let relative = path.strip_prefix("package").map_err(|_| "Native archive must have a package root")?;
        if seen.len() >= ENTRY_LIMIT || !seen.insert(path.clone()) { return Err("Native archive exceeds entry limit or duplicates a path".into()); }
        let entry_type = entry.header().entry_type();
        if !entry_type.is_dir() && !entry_type.is_file() { return Err("Native archives cannot contain links or special files".into()); }
        if relative.as_os_str().is_empty() {
            if !entry_type.is_dir() { return Err("Invalid native package root".into()); }
            continue;
        }
        let destination = directory.join(relative);
        if entry_type.is_dir() {
            create_private_dir(&destination).map_err(|_| "Cannot create native archive directory")?;
            continue;
        }
        let size = entry.size();
        bytes = bytes.checked_add(size).ok_or("Native archive size overflow")?;
        if size > FILE_LIMIT || bytes > TREE_LIMIT || (relative == Path::new("package.json") && size > METADATA_LIMIT as u64) { return Err("Native archive exceeds extracted size limit".into()); }
        create_private_dir(destination.parent().ok_or("Invalid native archive parent")?).map_err(|_| "Cannot prepare native archive parent")?;
        let mut output = noli_platform::fs::open_options().write(true).create_new(true).open(&destination).map_err(|_| "Cannot create native archive file")?;
        let mut copied = 0_u64;
        loop {
            cancelled(cancel)?;
            let count = entry.read(&mut buffer).map_err(|_| "Cannot decode native archive file")?;
            if count == 0 { break; }
            output.write_all(&buffer[..count]).map_err(|_| "Cannot write native archive file")?;
            copied += count as u64;
        }
        if copied != size { return Err("Truncated native archive file".into()); }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let executable = relative == Path::new(&release.executable) || entry.header().mode().is_ok_and(|mode| mode & 0o111 != 0);
            output.set_permissions(std::fs::Permissions::from_mode(if executable { 0o700 } else { 0o600 })).map_err(|_| "Cannot protect native executable")?;
        }
        output.sync_all().map_err(|_| "Cannot persist native archive file")?;
    }
    let manifest = read_json(&directory.join("package.json"))?;
    if manifest["name"] != release.native_package || manifest["version"] != release.native_version { return Err("Extracted native package identity does not match registry metadata".into()); }
    let executable = directory.join(safe_relative(&release.executable)?);
    if !std::fs::symlink_metadata(&executable).is_ok_and(|m| m.is_file() && m.len() > 0) { return Err("Native archive is missing its official executable".into()); }
    Ok(())
}
fn read_json(path: &Path) -> Result<Value> {
    let file = noli_platform::fs::open_no_follow(path).map_err(|_| "Cannot read native CLI identity")?;
    let mut bytes = Vec::new();
    file.take(METADATA_LIMIT as u64 + 1).read_to_end(&mut bytes).map_err(|_| "Cannot read native CLI identity")?;
    if bytes.len() > METADATA_LIMIT { return Err("Native CLI identity exceeds size limit".into()); }
    serde_json::from_slice(&bytes).map_err(|_| "Invalid native CLI identity".into())
}
fn digest_file(path: &Path, cancel: &CancellationToken) -> Result<String> {
    let mut input = noli_platform::fs::open_no_follow(path).map_err(|_| "Cannot read native executable")?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut size = 0_u64;
    loop {
        cancelled(cancel)?;
        let count = input.read(&mut buffer).map_err(|_| "Cannot hash native executable")?;
        if count == 0 { break; }
        size += count as u64;
        if size > FILE_LIMIT { return Err("Native executable exceeds size limit".into()); }
        digest.update(&buffer[..count]);
    }
    Ok(digest.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}
fn prepare_candidate(staging: Staging, kind: Kind, release: Release, cancel: &CancellationToken) -> Result<Candidate> {
    extract(&staging.path().join("native.tgz"), &staging.path().join("package"), &release, cancel)?;
    let sha256 = digest_file(&staging.path().join("package").join(&release.executable), cancel)?;
    std::fs::remove_file(staging.path().join("native.tgz")).map_err(|_| "Cannot remove staged native archive")?;
    let release_id = format!("{}-{}", release.version, uuid::Uuid::new_v4());
    let selected = SelectedCli { version: release.version, release: release_id, executable: release.executable, sha256, wrapper_package: kind.package().into(), wrapper_integrity: release.wrapper_integrity, native_package: release.native_package, native_version: release.native_version, tarball: release.tarball, integrity: release.integrity, sdk: None };
    write_atomic(&staging.path().join("provenance.json"), &serde_json::to_vec(&selected).map_err(|_| "Cannot encode native CLI provenance")?, 0o600).map_err(|_| "Cannot persist native CLI provenance")?;
    Ok(Candidate { staging, selected })
}
/// Recheck the complete staged identity after probes, before publication. Neither
/// an executable nor its SDK dependency closure may change during qualification.
fn verify_candidate(candidate: &Candidate, cancel: &CancellationToken) -> Result<()> {
    let root = candidate.staging.path();
    let executable = root.join("package").join(&candidate.selected.executable);
    VerifiedExecutable::default().verify(root, &executable, &candidate.selected.sha256, cancel)?;
    if let Some(sdk) = &candidate.selected.sdk { sdk::Verifier::default().module(root, sdk, cancel)?; }
    Ok(())
}
fn publish(root: &Path, candidate: Candidate, cancel: &CancellationToken) -> Result<SelectedCli> {
    cancelled(cancel)?;
    let target = root.join("releases").join(&candidate.selected.release);
    std::fs::rename(candidate.staging.path(), &target).map_err(|_| "Cannot publish complete native CLI release")?;
    // Cancellation here may leave an unselected complete release, never a partial
    // active identity. Later explicit updates may reclaim only unused releases
    // with recorded ownership and an exclusive lease; pinned files never change.
    cancelled(cancel)?;
    write_atomic(&root.join("active.json"), &serde_json::to_vec(&candidate.selected).map_err(|_| "Cannot encode active native CLI")?, 0o600).map_err(|_| "Cannot select native CLI; previous selection retained")?;
    Ok(candidate.selected)
}
fn read_selection(root: &Path, kind: Kind, cancel: &CancellationToken) -> Result<Option<SelectedCli>> {
    cancelled(cancel)?;
    match std::fs::symlink_metadata(root.join("active.json")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Cannot examine active native CLI identity".into()),
        Ok(metadata) if !metadata.is_file() => return Err("Unsafe active native CLI identity".into()),
        Ok(_) => {}
    }
    let selected: SelectedCli = serde_json::from_value(read_json(&root.join("active.json"))?).map_err(|_| "Invalid active native CLI selection")?;
    stable(&selected.version)?;
    let prefix = format!("{}-", selected.version);
    if !selected.release.strip_prefix(&prefix).is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()) || selected.wrapper_package != kind.package() { return Err("Active native CLI selection identity mismatch".into()); }
    safe_relative(&selected.executable)?;
    let release = root.join("releases").join(&selected.release);
    regular_ancestors(&release, &release.join("provenance.json"))?;
    let provenance: SelectedCli = serde_json::from_value(read_json(&release.join("provenance.json"))?).map_err(|_| "Invalid installed native CLI provenance")?;
    if provenance != selected { return Err("Selected native CLI no longer matches its verified provenance".into()); }
    // Executable and SDK validation belong to execution, not authority loading:
    // damaged installed files must remain eligible for an explicit user repair.
    Ok(Some(selected))
}
async fn version_smoke(executable: &Path, kind: Kind, version: &str, isolated: &Path, cancel: &CancellationToken) -> Result<()> {
    cancelled(cancel)?;
    let home = isolated.join("smoke-home");
    blocking({ let home = home.clone(); move || create_private_dir(&home).map_err(|_| "Cannot prepare isolated CLI version probe".into()) }).await?;
    let mut command = tokio::process::Command::new(executable);
    command.arg("--version").current_dir(&home).env_clear().env("HOME", &home).env("USERPROFILE", &home)
        .env("XDG_CONFIG_HOME", &home).env("XDG_CACHE_HOME", &home).env("XDG_DATA_HOME", &home)
        .env("CODEX_HOME", &home).env("CLAUDE_CONFIG_DIR", &home).env("DISABLE_AUTOUPDATER", "1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1").env("CI", "1")
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    {
        for key in ["SystemRoot", "WINDIR", "COMSPEC", "PATHEXT"] { if let Some(value) = std::env::var_os(key) { command.env(key, value); } }
        command.env("APPDATA", &home).env("LOCALAPPDATA", &home).env("TEMP", &home).env("TMP", &home);
    }
    let mut child = blocking(move || command.spawn().map_err(|_| "Cannot start downloaded native CLI --version".into())).await?;
    let output = child.stdout.take().ok_or("Native version probe has no output stream")?;
    let operation = async {
        let mut bytes = Vec::new();
        output.take(4097).read_to_end(&mut bytes).await.map_err(|_| "Native CLI version output interrupted")?;
        if bytes.len() > 4096 { return Err("Native CLI version output exceeds limit".into()); }
        let status = child.wait().await.map_err(|_| "Native CLI version probe interrupted")?;
        if !status.success() { return Err("Downloaded native CLI --version failed".into()); }
        let output = std::str::from_utf8(&bytes).map_err(|_| "Invalid native CLI version output")?;
        validate_version_output(kind, version, output)
    };
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => Err("Provider CLI version probe cancelled; previous selection retained".into()),
        result = tokio::time::timeout(Duration::from_secs(30), operation) => result.unwrap_or_else(|_| Err("Downloaded native CLI --version timed out".into())),
    };
    if result.is_err() { let _ = child.kill().await; let _ = child.wait().await; }
    result
}
fn validate_version_output(kind: Kind, version: &str, output: &str) -> Result<()> {
    let expected = match kind { Kind::Codex => format!("codex-cli {version}"), Kind::Claude => format!("{version} (Claude Code)") };
    if output.trim() != expected { return Err("Downloaded native CLI --version does not match the exact release".into()); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release_http::Reply;
    use serde_json::json;
    use sha2::Sha512;

    pub(super) fn metadata_fixture(package: &str, version: &str, bytes: &[u8]) -> Value {
        let name = package.rsplit('/').next().unwrap();
        json!({"name": package, "version": version,
            "os": [platform(Kind::Codex).unwrap().os], "cpu": [platform(Kind::Codex).unwrap().cpu],
            "dist": {"tarball": format!("{REGISTRY}/{package}/-/{name}-{version}.tgz"),
                "integrity": format!("sha512-{}", base64::engine::general_purpose::STANDARD.encode(Sha512::digest(bytes)))}})
    }
    pub(super) fn script_metadata(clis: &ProviderClis, kind: Kind, version: &str, archive: &[u8]) -> Release {
        let target = platform(kind).unwrap();
        let alias = format!("{}-{}", kind.package(), target.suffix);
        let mut wrapper = metadata_fixture(kind.package(), version, b"wrapper not executed");
        wrapper["optionalDependencies"] = match kind {
            Kind::Codex => json!({alias: format!("npm:{}@{version}-{}", kind.package(), target.suffix)}),
            Kind::Claude => json!({alias: version}),
        };
        let (_, package, native_version, executable) = native_identity(kind, &target, &wrapper).unwrap();
        let native = metadata_fixture(&package, &native_version, archive);
        clis.releases.script(&format!("{REGISTRY}/{}/latest", kind.package()), Reply::ok(serde_json::to_vec(&wrapper).unwrap()));
        clis.releases.script(&format!("{REGISTRY}/{package}/{native_version}"), Reply::ok(serde_json::to_vec(&native).unwrap()));
        if matches!(kind, Kind::Claude) {
            let mut sdk = metadata_fixture("@anthropic-ai/claude-agent-sdk", version, b"sdk");
            sdk["claudeCodeVersion"] = json!(version);
            sdk["peerDependencies"] = json!({"@modelcontextprotocol/sdk":"^1.29.0", "zod":"^4.0.0"});
            clis.releases.script(&format!("{REGISTRY}/@anthropic-ai/claude-agent-sdk/latest"), Reply::ok(serde_json::to_vec(&sdk).unwrap()));
        }
        let (tarball, integrity, digest) = archive_identity(&native, &package, &native_version).unwrap();
        clis.releases.script(&tarball, Reply::ok(archive.to_vec()));
        Release { version: version.into(), wrapper_integrity: wrapper["dist"]["integrity"].as_str().unwrap().into(), native_package: package,
            native_version, tarball, integrity, digest, executable, sdk: None }
    }
    fn archive_fixture(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut archive = tar::Builder::new(encoder);
        for (name, bytes) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o700);
            header.set_cksum();
            archive.append_data(&mut header, name, *bytes).unwrap();
        }
        archive.into_inner().unwrap().finish().unwrap()
    }
    pub(super) fn native_archive(kind: Kind, version: &str, output: &str) -> Vec<u8> {
        let target = platform(kind).unwrap();
        let (package, native_version, executable) = match kind {
            Kind::Codex => (kind.package().to_owned(), format!("{version}-{}", target.suffix), format!("vendor/{}/bin/{}", target.triple, kind.executable())),
            Kind::Claude => (format!("{}-{}", kind.package(), target.suffix), version.into(), kind.executable().into()),
        };
        let manifest = serde_json::to_vec(&json!({"name": package, "version": native_version})).unwrap();
        // Also rejects accidental credential/environment inheritance or installer
        // invocation. Only this version-only command is permitted by the fixture.
        let script = format!("#!/bin/sh\n[ \"$1\" = --version ] || exit 7\n[ -z \"$OPENAI_API_KEY$ANTHROPIC_API_KEY\" ] || exit 8\n[ \"$HOME\" = \"$CODEX_HOME\" ] || exit 9\nprintf '%s\\n' '{output}'\n");
        archive_fixture(&[("package/package.json", &manifest), (&format!("package/{executable}"), script.as_bytes())])
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn adversarial_explicit_update_keeps_previously_resolved_release_immutable() {
        use noli_gateway::provider::native_cli::NativeRuntimeResolver;
        let data = tempfile::tempdir().unwrap();
        let clis = ProviderClis::new(data.path());
        let token = CancellationToken::new();
        crate::managed_omp::seed_fixture(data.path());
        clis.load(Kind::Codex, &token).await.unwrap();
        let archive = native_archive(Kind::Codex, "1.2.3", "codex-cli 1.2.3");
        let release = script_metadata(&clis, Kind::Codex, "1.2.3", &archive);
        clis.install(Kind::Codex, release, &token, |_| {}).await.unwrap();
        let pinned = clis.resolve(noli_gateway::ProviderFamily::OpenAi, &token).await.unwrap();
        let bytes = std::fs::read(&pinned.executable).unwrap();
        let archive = native_archive(Kind::Codex, "1.2.4", "codex-cli 1.2.4");
        let release = script_metadata(&clis, Kind::Codex, "1.2.4", &archive);
        clis.install(Kind::Codex, release, &token, |_| {}).await.unwrap();
        let next = clis.resolve(noli_gateway::ProviderFamily::OpenAi, &token).await.unwrap();
        assert_ne!(next.executable, pinned.executable);
        assert_eq!(std::fs::read(&pinned.executable).unwrap(), bytes, "an explicit update cannot delete or rewrite a live pin");
        clis.verify(noli_gateway::ProviderFamily::OpenAi, &pinned, &token).await.unwrap();
        std::fs::write(&pinned.executable, b"changed old pin after explicit update").unwrap();
        assert!(clis.verify(noli_gateway::ProviderFamily::OpenAi, &pinned, &token).await.is_err(), "verification cannot silently switch to the healthy new selection");
        clis.verify(noli_gateway::ProviderFamily::OpenAi, &next, &token).await.unwrap();
        std::fs::write(&next.runtime, b"changed embedded native runtime").unwrap();
        assert!(clis.verify(noli_gateway::ProviderFamily::OpenAi, &next, &token).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round2_alternating_live_release_verification_does_not_rehash() {
        use noli_gateway::provider::native_cli::NativeRuntimeResolver;
        let data = tempfile::tempdir().unwrap();
        crate::managed_omp::seed_fixture(data.path());
        let clis = ProviderClis::new(data.path());
        let token = CancellationToken::new();
        clis.load(Kind::Codex, &token).await.unwrap();
        let mut pins = Vec::new();
        for version in ["1.2.3", "1.2.4"] {
            let archive = native_archive(Kind::Codex, version, &format!("codex-cli {version}"));
            let release = script_metadata(&clis, Kind::Codex, version, &archive);
            clis.install(Kind::Codex, release, &token, |_| {}).await.unwrap();
            pins.push(clis.resolve(noli_gateway::ProviderFamily::OpenAi, &token).await.unwrap());
        }
        let hashes = clis.codex.verified.hashes.load(Ordering::Relaxed);
        let runtime_hashes = clis.runtime_verified.hashes.load(Ordering::Relaxed);
        for _ in 0..4 {
            for pinned in &pins { clis.verify(noli_gateway::ProviderFamily::OpenAi, pinned, &token).await.unwrap(); }
        }
        assert_eq!(clis.runtime_verified.hashes.load(Ordering::Relaxed), runtime_hashes);
        assert_eq!(clis.codex.verified.hashes.load(Ordering::Relaxed), hashes, "alternating intact old/current workers must not read executable bytes again");
        for pinned in &pins {
            std::fs::write(&pinned.executable, b"tampered live release").unwrap();
            assert!(clis.verify(noli_gateway::ProviderFamily::OpenAi, pinned, &token).await.is_err());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round2_dropped_runtime_releases_lease_without_dropping_resolver() {
        use noli_gateway::provider::native_cli::NativeRuntimeResolver;
        let data = tempfile::tempdir().unwrap();
        crate::managed_omp::seed_fixture(data.path());
        let clis = ProviderClis::new(data.path());
        let token = CancellationToken::new();
        clis.load(Kind::Codex, &token).await.unwrap();
        let mut pinned = None;
        for version in ["1.2.3", "1.2.4"] {
            let archive = native_archive(Kind::Codex, version, &format!("codex-cli {version}"));
            let release = script_metadata(&clis, Kind::Codex, version, &archive);
            clis.install(Kind::Codex, release, &token, |_| {}).await.unwrap();
            if pinned.is_none() { pinned = Some(clis.resolve(noli_gateway::ProviderFamily::OpenAi, &token).await.unwrap()); }
        }
        let pinned = pinned.unwrap();
        let old_executable = pinned.executable.clone();
        let clone = pinned.clone();
        drop(pinned);
        let root = clis.root(Kind::Codex);
        let (stage, owner, admission) = retention::stage(&root, Kind::Codex, &token).unwrap();
        assert!(old_executable.exists(), "a surviving runtime clone still owns the old release");
        clis.verify(noli_gateway::ProviderFamily::OpenAi, &clone, &token).await.unwrap();
        drop((stage, owner, admission));
        drop(clone);
        let (stage, owner, admission) = retention::stage(&root, Kind::Codex, &token).unwrap();
        assert!(!old_executable.exists(), "unused pins must be reclaimable while their resolver remains alive");
        assert_eq!(clis.verified_selection(Kind::Codex, &token).await.unwrap().0.version, "1.2.4");
        drop((stage, owner, admission));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round2_runtime_guard_rejects_path_only_and_foreign_identities() {
        use noli_gateway::provider::native_cli::NativeRuntimeResolver;
        let data = tempfile::tempdir().unwrap();
        crate::managed_omp::seed_fixture(data.path());
        let clis = ProviderClis::new(data.path());
        let token = CancellationToken::new();
        clis.load(Kind::Codex, &token).await.unwrap();
        let archive = native_archive(Kind::Codex, "1.2.3", "codex-cli 1.2.3");
        let release = script_metadata(&clis, Kind::Codex, "1.2.3", &archive);
        clis.install(Kind::Codex, release, &token, |_| {}).await.unwrap();
        let pinned = clis.resolve(noli_gateway::ProviderFamily::OpenAi, &token).await.unwrap();
        let mut copied = pinned.clone();
        copied.retention = None;
        assert!(clis.verify(noli_gateway::ProviderFamily::OpenAi, &copied, &token).await.is_err());
        copied.retention = Some(Arc::new("not a provider identity"));
        assert!(clis.verify(noli_gateway::ProviderFamily::OpenAi, &copied, &token).await.is_err());
        copied = pinned.clone();
        copied.sdk_module = Some(data.path().join("foreign-sdk.mjs"));
        assert!(clis.verify(noli_gateway::ProviderFamily::OpenAi, &copied, &token).await.is_err());
        let foreign = ProviderClis::new(data.path());
        let other = foreign.resolve(noli_gateway::ProviderFamily::OpenAi, &token).await.unwrap();
        assert_eq!(pinned.executable, other.executable);
        assert!(clis.verify(noli_gateway::ProviderFamily::OpenAi, &other, &token).await.is_err());
        assert!(clis.verify(noli_gateway::ProviderFamily::Anthropic, &pinned, &token).await.is_err());
        clis.verify(noli_gateway::ProviderFamily::OpenAi, &pinned, &token).await.unwrap();
        drop((copied, other, pinned));
        let next = clis.resolve(noli_gateway::ProviderFamily::OpenAi, &token).await.unwrap();
        assert_eq!(clis.pins.lock().len(), 1, "dead weak identities are pruned at resolution");
        clis.verify(noli_gateway::ProviderFamily::OpenAi, &next, &token).await.unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn round2_executable_verification_cache_is_bounded_and_keeps_recent_hits() {
        use std::os::unix::fs::PermissionsExt;
        let data = tempfile::tempdir().unwrap();
        let verifier = VerifiedExecutable::default();
        let token = CancellationToken::new();
        let mut last = None;
        for index in 0..VERIFIED_RELEASE_LIMIT + 2 {
            let path = data.path().join(format!("executable-{index}"));
            std::fs::write(&path, b"synthetic executable").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            let digest = digest_file(&path, &token).unwrap();
            verifier.verify(data.path(), &path, &digest, &token).unwrap();
            assert!(verifier.known.lock().len() <= VERIFIED_RELEASE_LIMIT);
            last = Some((path, digest));
        }
        let hashes = verifier.hashes.load(Ordering::Relaxed);
        let (path, digest) = last.unwrap();
        verifier.verify(data.path(), &path, &digest, &token).unwrap();
        assert_eq!(verifier.hashes.load(Ordering::Relaxed), hashes);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn adversarial_retention_reclaims_unused_releases_but_preserves_another_resolvers_live_pin() {
        use noli_gateway::provider::native_cli::NativeRuntimeResolver;
        let data = tempfile::tempdir().unwrap();
        crate::managed_omp::seed_fixture(data.path());
        let live = ProviderClis::new(data.path());
        let token = CancellationToken::new();
        live.load(Kind::Codex, &token).await.unwrap();
        let archive = native_archive(Kind::Codex, "1.2.3", "codex-cli 1.2.3");
        let release = script_metadata(&live, Kind::Codex, "1.2.3", &archive);
        live.install(Kind::Codex, release, &token, |_| {}).await.unwrap();
        let pinned = live.resolve(noli_gateway::ProviderFamily::OpenAi, &token).await.unwrap();
        let updater = ProviderClis::new(data.path());
        updater.load(Kind::Codex, &token).await.unwrap();
        let mut unused = None;
        for version in ["1.2.4", "1.2.5"] {
            let archive = native_archive(Kind::Codex, version, &format!("codex-cli {version}"));
            let release = script_metadata(&updater, Kind::Codex, version, &archive);
            let selected = updater.install(Kind::Codex, release, &token, |_| {}).await.unwrap();
            unused.get_or_insert(updater.root(Kind::Codex).join("releases").join(selected.release));
            live.verify(noli_gateway::ProviderFamily::OpenAi, &pinned, &token).await.unwrap();
        }
        let old_executable = pinned.executable.clone();
        drop(live); // A runtime can outlive its resolver and still protect its process.
        assert!(old_executable.exists());
        drop(pinned); // Only the final runtime consumer releases its OS lease.
        let archive = native_archive(Kind::Codex, "1.2.6", "codex-cli 1.2.6");
        let release = script_metadata(&updater, Kind::Codex, "1.2.6", &archive);
        updater.install(Kind::Codex, release, &token, |_| {}).await.unwrap();
        assert!(!old_executable.exists());
        assert!(!unused.unwrap().exists());
        assert_eq!(updater.verified_selection(Kind::Codex, &token).await.unwrap().0.version, "1.2.6");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn adversarial_abandoned_staging_cleanup_requires_exclusive_ownership_proof() {
        let data = tempfile::tempdir().unwrap();
        let clis = ProviderClis::new(data.path());
        let root = clis.root(Kind::Codex);
        create_private_dir(&root).unwrap();
        let dead = root.join(".preparing-abandoned");
        let live = root.join(".preparing-live");
        let unknown = root.join(".preparing-unowned");
        let unrelated = data.path().join("unrelated");
        create_private_dir(&unrelated).unwrap();
        std::fs::write(unrelated.join("owner.lock"), b"not updater data").unwrap();
        std::os::unix::fs::symlink(&unrelated, root.join(".preparing-linked")).unwrap();
        for path in [&dead, &live, &unknown] { create_private_dir(path).unwrap(); std::fs::write(path.join("canary"), b"private staging").unwrap(); }
        std::fs::write(unknown.join("owner.lock"), b"unrelated owner data").unwrap();
        let dead_owner = noli_platform::fs::PrivateOpenOptions::new().read(true).write(true).create(true).open(&dead.join("owner.lock")).unwrap();
        let live_owner = noli_platform::fs::PrivateOpenOptions::new().read(true).write(true).create(true).open(&live.join("owner.lock")).unwrap();
        std::fs::write(dead.join("owner.lock"), retention::OWNER).unwrap();
        std::fs::write(live.join("owner.lock"), retention::OWNER).unwrap();
        let held = noli_platform::fs::LockedFile::try_lock(live_owner, false).unwrap().unwrap();
        drop(dead_owner); // Simulates the OS releasing a crashed installer's ownership.
        let token = CancellationToken::new();
        let archive = native_archive(Kind::Codex, "1.2.3", "codex-cli 1.2.3");
        let release = script_metadata(&clis, Kind::Codex, "1.2.3", &archive);
        clis.install(Kind::Codex, release, &token, |_| {}).await.unwrap();
        assert!(!dead.exists(), "a proven abandoned application-owned stage must be reclaimed");
        assert!(live.join("canary").is_file(), "another live installer's stage is never removed");
        assert!(unknown.join("canary").is_file(), "a filename without the application ownership marker is not proof");
        assert_eq!(std::fs::read(unrelated.join("owner.lock")).unwrap(), b"not updater data", "cleanup never follows a staging link");
        drop(held);
    }

    #[test]
    fn stable_and_exact_platform_dependencies_only() {
        let target = platform_for(Kind::Codex, "macos", "aarch64", false).unwrap();
        let valid = json!({"name": "@openai/codex", "version": "0.170.0", "optionalDependencies": {"@openai/codex-darwin-arm64": "npm:@openai/codex@0.170.0-darwin-arm64"}});
        assert_eq!(native_identity(Kind::Codex, &target, &valid).unwrap().2, "0.170.0-darwin-arm64");
        for version in ["0.170.0-beta.1", "0.170.0+build", "v0.170.0", "../../escape"] { assert!(stable(version).is_err()); }
        let mut invalid = valid.clone();
        invalid["optionalDependencies"]["@openai/codex-darwin-arm64"] = json!("npm:@evil/codex@0.170.0-darwin-arm64");
        assert!(native_identity(Kind::Codex, &target, &invalid).is_err());
        assert!(platform_for(Kind::Codex, "freebsd", "x86_64", false).is_err());
        assert!(platform_for(Kind::Claude, "linux", "riscv64", false).is_err());
        assert_eq!(platform_for(Kind::Claude, "linux", "aarch64", true).unwrap().suffix, "linux-arm64-musl");
        assert!(!newer_release(Some("2.0.0"), "1.0.0"));
        assert!(!newer_release(Some("1.0.0"), "1.0.0"));
        assert!(newer_release(None, "1.0.0"));
    }
    #[test]
    fn registry_and_archive_paths_fail_closed() {
        let valid = metadata_fixture("@openai/codex", "1.0.0", b"verified");
        for url in ["https://evil.test/codex.tgz", "https://registry.npmjs.org.evil.test/@openai/codex/-/codex-1.0.0.tgz", "https://registry.npmjs.org/@evil/codex/-/codex-1.0.0.tgz", "https://user@registry.npmjs.org/@openai/codex/-/codex-1.0.0.tgz", "https://registry.npmjs.org/@openai/codex/-/codex-1.0.0.tgz?token=x"] {
            let mut invalid = valid.clone(); invalid["dist"]["tarball"] = json!(url);
            assert!(archive_identity(&invalid, "@openai/codex", "1.0.0").is_err());
        }
        let mut invalid = valid.clone(); invalid["dist"]["integrity"] = json!("sha512-AA==");
        assert!(archive_identity(&invalid, "@openai/codex", "1.0.0").is_err());
        for path in ["../escape", "/absolute", "package/../escape", "package\\escape", "C:/escape", "package//escape", "package/./escape"] { assert!(safe_relative(path).is_err(), "{path}"); }
        assert!(validate_version_output(Kind::Codex, "1.0.0", "codex-cli 1.0.0-beta").is_err());
        assert!(validate_version_output(Kind::Claude, "1.0.0", "1.0.0 (Claude Code)\n").is_ok());
    }
    #[tokio::test]
    async fn discovery_is_read_only_for_both_providers() {
        let data = tempfile::tempdir().unwrap();
        let clis = ProviderClis::new(data.path());
        for kind in [Kind::Codex, Kind::Claude] {
            script_metadata(&clis, kind, "1.2.3", b"not downloaded");
            let release = clis.discover(kind, &CancellationToken::new()).await.unwrap();
            assert_eq!(release.version, "1.2.3");
            assert_eq!(clis.releases.requests(&release.tarball), 0);
            assert!(!clis.directory.exists());
            assert!(clis.component(kind).selected.lock().is_none());
        }
    }
    #[tokio::test]
    async fn only_a_usable_official_client_stands_for_background_usage_reads() {
        use noli_gateway::{ProviderFamily, provider::native_cli::NativeRuntimeResolver};
        let data = tempfile::tempdir().unwrap();
        let clis = ProviderClis::new(data.path());
        assert!(clis.available(ProviderFamily::Anthropic), "unknown until the selection is read");
        for kind in [Kind::Codex, Kind::Claude] { clis.load(kind, &CancellationToken::new()).await.unwrap(); }
        assert!(!clis.available(ProviderFamily::Anthropic) && !clis.available(ProviderFamily::OpenAi), "nothing installed");
        let selected: SelectedCli = serde_json::from_value(json!({"version": "1.2.3", "release": "r", "executable": "e", "sha256": "s", "wrapper_package": "w",
            "wrapper_integrity": "i", "native_package": "n", "native_version": "1.2.3", "tarball": "t", "integrity": "i"})).unwrap();
        for kind in [Kind::Codex, Kind::Claude] { *clis.component(kind).selected.lock() = Some(selected.clone()); }
        assert!(clis.available(ProviderFamily::OpenAi));
        assert!(!clis.available(ProviderFamily::Anthropic), "Claude without its official SDK cannot read usage");
    }
    #[tokio::test(start_paused = true)]
    async fn check_scheduler_sleeps_until_cadence_and_cancels() {
        let cancel = CancellationToken::new();
        let waiting = tokio::spawn({ let cancel = cancel.clone(); async move { next_check(&cancel).await } });
        tokio::task::yield_now().await;
        tokio::time::advance(CHECK_CADENCE - Duration::from_secs(1)).await;
        assert!(!waiting.is_finished());
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(waiting.await.unwrap());
        let waiting = tokio::spawn({ let cancel = cancel.clone(); async move { next_check(&cancel).await } });
        cancel.cancel();
        assert!(!waiting.await.unwrap());
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn explicit_install_smokes_and_atomically_selects_without_overwriting_previous() {
        let data = tempfile::tempdir().unwrap();
        let clis = ProviderClis::new(data.path());
        for kind in [Kind::Codex, Kind::Claude] {
            clis.load(kind, &CancellationToken::new()).await.unwrap();
            let output = match kind { Kind::Codex => "codex-cli 1.2.3", Kind::Claude => "1.2.3 (Claude Code)" };
            let archive = native_archive(kind, "1.2.3", output);
            let first = script_metadata(&clis, kind, "1.2.3", &archive);
            let selected = clis.install(kind, first, &CancellationToken::new(), |_| {}).await.unwrap();
            let before = std::fs::read(clis.root(kind).join("active.json")).unwrap();
            assert_eq!(read_selection(&clis.root(kind), kind, &CancellationToken::new()).unwrap(), Some(selected.clone()));
            let bad_archive = native_archive(kind, "1.2.4", "unexpected version");
            let bad = script_metadata(&clis, kind, "1.2.4", &bad_archive);
            assert!(clis.install(kind, bad, &CancellationToken::new(), |_| {}).await.is_err());
            assert_eq!(std::fs::read(clis.root(kind).join("active.json")).unwrap(), before);
            let corrupt = script_metadata(&clis, kind, "1.2.4", &bad_archive);
            clis.releases.script(&corrupt.tarball, Reply::ok(b"tampered compressed bytes".to_vec()));
            assert!(clis.install(kind, corrupt, &CancellationToken::new(), |_| {}).await.is_err());
            assert_eq!(std::fs::read(clis.root(kind).join("active.json")).unwrap(), before);
            let cancelled = CancellationToken::new(); cancelled.cancel();
            let next = script_metadata(&clis, kind, "1.2.4", &bad_archive);
            assert!(clis.install(kind, next, &cancelled, |_| {}).await.is_err());
            assert_eq!(std::fs::read(clis.root(kind).join("active.json")).unwrap(), before);
            let discovered = clis.discover(kind, &CancellationToken::new()).await.unwrap();
            assert_eq!(discovered.version, "1.2.4");
            assert_eq!(std::fs::read(clis.root(kind).join("active.json")).unwrap(), before);
            let output = match kind { Kind::Codex => "codex-cli 1.2.4", Kind::Claude => "1.2.4 (Claude Code)" };
            let good_archive = native_archive(kind, "1.2.4", output);
            let next = script_metadata(&clis, kind, "1.2.4", &good_archive);
            let replacement = clis.install(kind, next, &CancellationToken::new(), |_| {}).await.unwrap();
            assert_eq!(replacement.version, "1.2.4");
            assert_ne!(replacement.release, selected.release);
            assert_eq!(read_selection(&clis.root(kind), kind, &CancellationToken::new()).unwrap(), Some(replacement));
            assert!(clis.root(kind).join("releases").join(&selected.release).join("package").join(&selected.executable).is_file());
        }
    }
    #[test]
    fn extraction_rejects_links_duplicates_and_manifest_mismatch() {
        let data = tempfile::tempdir().unwrap();
        let clis = ProviderClis::new(data.path());
        let release = script_metadata(&clis, Kind::Claude, "1.2.3", b"fixture");
        let manifest = br#"{"name":"@wrong/package","version":"1.2.3"}"#;
        let mismatched = archive_fixture(&[("package/package.json", manifest), ("package/claude", b"binary")]);
        let duplicate = archive_fixture(&[("package/package.json", manifest), ("package/package.json", manifest)]);
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink); header.set_size(0); header.set_mode(0o700); header.set_link_name("../../escape").unwrap(); header.set_cksum();
        tar.append_data(&mut header, "package/claude", std::io::empty()).unwrap();
        let link = tar.into_inner().unwrap().finish().unwrap();
        for (index, bytes) in [mismatched, duplicate, link].into_iter().enumerate() {
            let archive = data.path().join(format!("{index}.tgz")); std::fs::write(&archive, bytes).unwrap();
            assert!(extract(&archive, &data.path().join(format!("out-{index}")), &release, &CancellationToken::new()).is_err());
        }
        assert!(!data.path().join("escape").exists());
    }
    #[test]
    fn cancellation_before_publication_preserves_active_identity() {
        let data = tempfile::tempdir().unwrap();
        let clis = ProviderClis::new(data.path());
        let kind = Kind::Claude;
        let archive = native_archive(kind, "1.2.3", "1.2.3 (Claude Code)");
        let release = script_metadata(&clis, kind, "1.2.3", &archive);
        create_private_dir(&clis.root(kind).join("releases")).unwrap();
        let stage = tempfile::tempdir_in(clis.root(kind)).unwrap();
        std::fs::write(stage.path().join("native.tgz"), archive).unwrap();
        let candidate = prepare_candidate(Staging { path: stage.keep() }, kind, release, &CancellationToken::new()).unwrap();
        let active = clis.root(kind).join("active.json");
        std::fs::write(&active, b"previous-selection").unwrap();
        let token = CancellationToken::new(); token.cancel();
        assert!(publish(&clis.root(kind), candidate, &token).is_err());
        assert_eq!(std::fs::read(active).unwrap(), b"previous-selection");
    }
    #[cfg(unix)]
    #[test]
    fn staged_executable_requires_permissions_without_restricting_regular_sdk_files() {
        use std::os::unix::fs::PermissionsExt;
        let data = tempfile::tempdir().unwrap();
        let clis = ProviderClis::new(data.path());
        let kind = Kind::Codex;
        let token = CancellationToken::new();
        let archive = native_archive(kind, "1.2.3", "codex-cli 1.2.3");
        let release = script_metadata(&clis, kind, "1.2.3", &archive);
        create_private_dir(&clis.root(kind).join("releases")).unwrap();
        let stage = tempfile::tempdir_in(clis.root(kind)).unwrap();
        std::fs::write(stage.path().join("native.tgz"), archive).unwrap();
        let candidate = prepare_candidate(Staging { path: stage.keep() }, kind, release, &token).unwrap();
        verify_candidate(&candidate, &token).unwrap();
        let executable = candidate.staging.path().join("package").join(&candidate.selected.executable);
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(digest_file(&executable, &token).unwrap(), candidate.selected.sha256);
        assert!(regular_stamp(&executable).is_ok(), "non-executable regular files remain valid for SDK validation");
        let before = tree_snapshot(candidate.staging.path());
        assert!(verify_candidate(&candidate, &token).is_err(), "chmod-only damage must prevent publication after qualification");
        assert_eq!(tree_snapshot(candidate.staging.path()), before, "verification must not repair permissions implicitly");
    }
    /// Explicit opt-in: downloads both current official native packages into a
    /// disposable Noli-only root, verifies SHA-512, runs real --version without
    /// credentials, selects them, then discards the root. No provider/auth calls.
    #[tokio::test]
    #[ignore = "Downloads current official native CLIs and runs isolated --version"]
    async fn official_provider_cli_version_smoke() {
        let data = tempfile::tempdir().unwrap();
        let mut clis = ProviderClis::new(data.path());
        clis.releases = Releases::network();
        for kind in [Kind::Codex, Kind::Claude] {
            clis.load(kind, &CancellationToken::new()).await.unwrap();
            let release = clis.discover(kind, &CancellationToken::new()).await.unwrap();
            let expected = release.version.clone();
            let selected = clis.install(kind, release, &CancellationToken::new(), |_| {}).await.unwrap();
            assert_eq!(selected.version, expected);
            eprintln!("OFFICIAL_PROVIDER_CLI_VERIFIED {} {}", kind.key(), selected.version);
            assert_eq!(read_selection(&clis.root(kind), kind, &CancellationToken::new()).unwrap(), Some(selected));
        }
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn explicit_intents_coalesce_without_locking_identity_or_other_provider() {
        let (_data, runtime) = update_runtime().await;
        let clis = &runtime.omp_setup.provider_clis;
        let release = script_codex(clis, "1.2.3");
        let offer = discover_codex(&runtime).await;
        let busy_check = clis.codex.admission.clone().acquire_owned().await.unwrap();
        let command = || codex_intent(&offer, "first-click");
        let accepted = tokio::time::timeout(Duration::from_secs(5), runtime.execute(command())).await.unwrap().unwrap();
        assert!(matches!(accepted, ui::UiCommandResult::CodexUpdate));
        let accepted = codex_status(&runtime).operation.unwrap();
        assert_eq!(accepted.state, ui::ProviderUpdateOperationState::Running);
        assert_eq!(accepted.id, "first-click");
        assert_eq!(accepted.offer, offer.id);
        runtime.execute(command()).await.unwrap();
        runtime.execute(codex_intent(&offer, "second-click")).await.unwrap();
        assert_eq!(codex_status(&runtime).operation, Some(accepted));
        assert_eq!(clis.releases.requests(&release.tarball), 0);
        assert!(clis.codex.selected.try_lock().is_some(), "slow work holds no identity lock");
        assert!(clis.claude.admission.clone().try_acquire_owned().is_ok());
        drop(busy_check);
        let terminal = settled_codex(&runtime).await;
        assert_eq!(terminal.id, "first-click");
        assert_eq!(terminal.state, ui::ProviderUpdateOperationState::Succeeded);
        assert_eq!(terminal.version.as_deref(), Some("1.2.3"));
        assert!(terminal.finished_ms.unwrap() >= terminal.started_ms);
        assert_eq!(codex_status(&runtime).offer, None);
        assert_eq!(codex_status(&runtime).available_version, None);
        // The offer is gone now; a retry still succeeds without another install.
        runtime.execute(command()).await.unwrap();
        let ui::UiCommandResult::ServerInfo(snapshot) = runtime.execute(ui::UiCommand::ServerInfo).await.unwrap() else { panic!("server snapshot"); };
        assert_eq!(snapshot.omp_setup.codex_update.operation, Some(terminal));
        assert_eq!(clis.releases.requests(&release.tarball), 1);
        assert_eq!(clis.releases.requests(&format!("{REGISTRY}/@openai/codex/latest")), 2);
        assert_eq!(read_selection(&clis.root(Kind::Codex), Kind::Codex, &CancellationToken::new()).unwrap().unwrap().version, "1.2.3");
        for update in [&snapshot.omp_setup.update, &snapshot.omp_setup.bridge_update] {
            let json = serde_json::to_value(update).unwrap();
            assert!(json.get("offer").is_none());
            assert!(json.get("operation").is_none());
        }
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn provider_cli_stale_offer_is_rejected_without_scheduling() {
        let (_data, runtime) = update_runtime().await;
        let clis = &runtime.omp_setup.provider_clis;
        let release = script_codex(clis, "1.2.3");
        let _ = discover_codex(&runtime).await;
        let before = codex_status(&runtime);
        let result = runtime.execute(ui::UiCommand::CodexUpdate { offer: Some("stale".into()), operation_id: Some("click".into()) }).await;
        assert!(matches!(result, Err(Failure::Other { class: ui::ErrorClass::Conflict, code: "provider_update.offer_stale", message })
            if message == "The Codex update offer is no longer current. Check for updates and try again."));
        assert_eq!(codex_status(&runtime), before);
        assert_eq!(clis.releases.requests(&release.tarball), 0);
        assert_eq!(clis.releases.requests(&format!("{REGISTRY}/@openai/codex/latest")), 1);
        assert!(!clis.root(Kind::Codex).exists());
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn provider_cli_recheck_publishes_the_new_offer_without_activation() {
        let (_data, runtime) = update_runtime().await;
        let clis = &runtime.omp_setup.provider_clis;
        let first = script_codex(clis, "1.2.3");
        let offer = discover_codex(&runtime).await;
        let next = script_codex(clis, "1.2.4");
        runtime.execute(codex_intent(&offer, "outdated-click")).await.unwrap();
        let terminal = settled_codex(&runtime).await;
        assert_eq!(terminal.id, "outdated-click");
        assert_eq!(terminal.offer, offer.id);
        assert_eq!(terminal.state, ui::ProviderUpdateOperationState::Stale);
        assert!(terminal.error.unwrap().contains("Review the new offer"));
        let status = codex_status(&runtime);
        assert_eq!(status.available_version.as_deref(), Some("1.2.4"));
        assert_eq!(status.offer, Some(next.offer(Kind::Codex)));
        assert!(!clis.root(Kind::Codex).join("active.json").exists());
        assert_eq!(clis.releases.requests(&first.tarball), 0);
        assert_eq!(clis.releases.requests(&next.tarball), 0);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn provider_cli_failed_install_preserves_the_offer_for_retry() {
        let (_data, runtime) = update_runtime().await;
        let clis = &runtime.omp_setup.provider_clis;
        let release = script_codex(clis, "1.2.3");
        let offer = discover_codex(&runtime).await;
        clis.releases.script(&release.tarball, Reply::ok(b"not the verified archive".to_vec()));
        runtime.execute(codex_intent(&offer, "failed-update")).await.unwrap();
        let terminal = settled_codex(&runtime).await;
        let status = codex_status(&runtime);
        assert_eq!(terminal.state, ui::ProviderUpdateOperationState::Failed);
        assert_eq!(terminal.offer, offer.id);
        assert_eq!(terminal.version, None);
        assert!(terminal.error.is_some());
        assert_eq!(terminal.error, status.error);
        assert_eq!(status.offer, Some(offer));
        assert!(!status.updating);
        assert!(!clis.root(Kind::Codex).join("active.json").exists());
        runtime.shutdown().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn provider_cli_legacy_unit_command_still_installs_and_gets_an_operation() {
        let (_data, runtime) = update_runtime().await;
        let clis = &runtime.omp_setup.provider_clis;
        let release = script_codex(clis, "1.2.3");
        assert_eq!(codex_status(&runtime).offer, None);
        let command = serde_json::from_value(json!({"command":"codex.update"})).unwrap();
        runtime.execute(command).await.unwrap();
        let terminal = settled_codex(&runtime).await;
        assert_eq!(uuid::Uuid::parse_str(&terminal.id).unwrap().get_version_num(), 7);
        assert_eq!(terminal.offer, release.offer(Kind::Codex).id);
        assert_eq!(terminal.state, ui::ProviderUpdateOperationState::Succeeded);
        assert_eq!(terminal.version.as_deref(), Some("1.2.3"));
        assert_eq!(clis.releases.requests(&release.tarball), 1);
        runtime.shutdown().await;
    }

    async fn update_runtime() -> (tempfile::TempDir, Arc<Runtime>) {
        use crate::runtime::{RuntimeConfig, ServerIdentity};
        let data = tempfile::tempdir().unwrap();
        let core = Arc::new(noli_core::Core::open(&data.path().join("noli.db")).unwrap());
        let runtime = Runtime::new(core, RuntimeConfig {
            identity: ServerIdentity { server_id: "update-test".into(), server_version: "0.0.0".into(), started_ms: 0 },
            data_dir: data.path().to_owned(), host: noli_host::Host::local(),
            launcher: Arc::new(noli_adapter_omp::LocalLauncher { binary: None, path: None }),
            omp_path: None, secrets: Arc::new(crate::secrets::FileStore::new(data.path().join("secrets.json"))),
            live: Arc::new(|_, _| {}),
        }).unwrap();
        runtime.probe_server(false).await.unwrap();
        (data, runtime)
    }
    fn script_codex(clis: &ProviderClis, version: &str) -> Release {
        let archive = native_archive(Kind::Codex, version, &format!("codex-cli {version}"));
        script_metadata(clis, Kind::Codex, version, &archive)
    }
    fn codex_status(runtime: &Runtime) -> ui::OmpUpdate {
        runtime.server_info().borrow().as_ref().unwrap().omp_setup.codex_update.clone()
    }
    async fn discover_codex(runtime: &Arc<Runtime>) -> ui::ProviderUpdateOffer {
        let mut info = runtime.server_info();
        runtime.execute(ui::UiCommand::CodexUpdateCheck).await.unwrap();
        let info = tokio::time::timeout(Duration::from_secs(10), info.wait_for(|info| info.as_ref().is_some_and(|info| {
            let status = &info.omp_setup.codex_update;
            status.checked_ms.is_some() && !status.checking
        }))).await.unwrap().unwrap();
        info.as_ref().unwrap().omp_setup.codex_update.offer.clone().unwrap()
    }
    async fn settled_codex(runtime: &Runtime) -> ui::ProviderUpdateOperation {
        let mut info = runtime.server_info();
        let info = tokio::time::timeout(Duration::from_secs(10), info.wait_for(|info| info.as_ref().is_some_and(|info| {
            info.omp_setup.codex_update.operation.as_ref().is_some_and(|op| op.finished_ms.is_some())
        }))).await.unwrap().unwrap();
        info.as_ref().unwrap().omp_setup.codex_update.operation.clone().unwrap()
    }
    fn codex_intent(offer: &ui::ProviderUpdateOffer, id: &str) -> ui::UiCommand {
        ui::UiCommand::CodexUpdate { offer: Some(offer.id.clone()), operation_id: Some(id.into()) }
    }
    fn tree_snapshot(root: &Path) -> Vec<(PathBuf, Option<Vec<u8>>, std::time::SystemTime, std::fs::Permissions)> {
        fn visit(root: &Path, path: &Path, entries: &mut Vec<(PathBuf, Option<Vec<u8>>, std::time::SystemTime, std::fs::Permissions)>) {
            let metadata = std::fs::symlink_metadata(path).unwrap();
            let bytes = metadata.is_file().then(|| std::fs::read(path).unwrap());
            entries.push((path.strip_prefix(root).unwrap().to_owned(), bytes, metadata.modified().unwrap(), metadata.permissions()));
            if metadata.is_dir() {
                for entry in std::fs::read_dir(path).unwrap() { visit(root, &entry.unwrap().path(), entries); }
            }
        }
        let mut entries = Vec::new();
        visit(root, root, &mut entries);
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        entries
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn damaged_selected_executable_remains_fail_closed_and_explicitly_repairable() {
        use noli_gateway::provider::native_cli::NativeRuntimeResolver;
        use std::os::unix::fs::PermissionsExt;
        for mutation in ["missing", "corrupt", "not-executable"] {
            for restart in [false, true] {
                let data = tempfile::tempdir().unwrap();
                let mut clis = ProviderClis::new(data.path());
                let kind = Kind::Codex;
                let token = CancellationToken::new();
                clis.load(kind, &token).await.unwrap();
                let archive = native_archive(kind, "1.2.3", "codex-cli 1.2.3");
                let release = script_metadata(&clis, kind, "1.2.3", &archive);
                let previous = clis.install(kind, release, &token, |_| {}).await.unwrap();
                crate::managed_omp::seed_fixture(data.path());
                let runtime = clis.resolve(noli_gateway::ProviderFamily::OpenAi, &token).await.unwrap();
                let hashes = clis.codex.verified.hashes.load(Ordering::Relaxed);
                clis.resolve(noli_gateway::ProviderFamily::OpenAi, &token).await.unwrap();
                assert_eq!(clis.codex.verified.hashes.load(Ordering::Relaxed), hashes, "warm verification must not rehash unchanged bytes");
                match mutation {
                    "missing" => std::fs::remove_file(&runtime.executable).unwrap(),
                    "corrupt" => std::fs::write(&runtime.executable, b"corrupted executable").unwrap(),
                    "not-executable" => std::fs::set_permissions(&runtime.executable, std::fs::Permissions::from_mode(0o600)).unwrap(),
                    _ => unreachable!(),
                }
                if mutation == "not-executable" {
                    assert_eq!(digest_file(&runtime.executable, &token).unwrap(), previous.sha256, "chmod-only damage preserves the verified bytes");
                    assert_eq!(std::fs::metadata(&runtime.executable).unwrap().permissions().mode() & 0o777, 0o600);
                }
                if restart { clis = ProviderClis::new(data.path()); }
                let before = tree_snapshot(&clis.directory);
                let old_release = clis.root(kind).join("releases").join(&previous.release);
                let old_tree = tree_snapshot(&old_release);
                let active = clis.root(kind).join("active.json");
                let old_record = std::fs::read(&active).unwrap();
                assert!(clis.resolve(noli_gateway::ProviderFamily::OpenAi, &token).await.is_err(), "{mutation}, restart={restart}");
                let older_archive = native_archive(kind, "1.2.2", "codex-cli 1.2.2");
                let older = script_metadata(&clis, kind, "1.2.2", &older_archive);
                let older_downloads = clis.releases.requests(&older.tarball);
                let (_, available) = clis.check(kind, &token).await.unwrap();
                assert_eq!(available, None, "damage must not authorize an upstream rollback: {mutation}, restart={restart}");
                assert_eq!(clis.releases.requests(&older.tarball), older_downloads);
                assert_eq!(std::fs::read(&active).unwrap(), old_record);
                assert_eq!(tree_snapshot(&clis.directory), before, "rejected downgrade leaves the retained installation unchanged");
                let newer_archive = native_archive(kind, "1.2.4", "codex-cli 1.2.4");
                script_metadata(&clis, kind, "1.2.4", &newer_archive);
                assert_eq!(clis.check(kind, &token).await.unwrap().1.unwrap().version, "1.2.4", "damage must not block a genuine upgrade");
                let scripted = script_metadata(&clis, kind, "1.2.3", &archive);
                let downloads = clis.releases.requests(&scripted.tarball);
                let (_, available) = clis.check(kind, &token).await.unwrap();
                assert_eq!(available, Some(scripted.offer(kind)), "same-version repair must be advertised");
                assert_eq!(clis.releases.requests(&scripted.tarball), downloads, "check must not download an archive");
                assert_eq!(tree_snapshot(&clis.directory), before, "execution rejection and read-only check must not change files");

                // Expected version output cannot authorize an executable that
                // rewrites itself during the probe.
                let manifest = serde_json::to_vec(&json!({"name": kind.package(), "version": scripted.native_version})).unwrap();
                let self_modifying = b"#!/bin/sh\nprintf '%s\\n' 'codex-cli 1.2.3'\nprintf '\\n# changed\\n' >> \"$0\"\n";
                let bad_archive = archive_fixture(&[("package/package.json", &manifest), (&format!("package/{}", scripted.executable), self_modifying)]);
                script_metadata(&clis, kind, "1.2.3", &bad_archive);
                let (bad, available) = clis.check(kind, &token).await.unwrap();
                assert!(available.is_some());
                assert!(clis.install(kind, bad, &token, |_| {}).await.is_err());
                assert_eq!(std::fs::read(&active).unwrap(), old_record, "failed repair must preserve selection authority");
                assert_eq!(clis.component(kind).selected.lock().as_ref(), Some(&previous));
                assert!(clis.resolve(noli_gateway::ProviderFamily::OpenAi, &token).await.is_err());

                script_metadata(&clis, kind, "1.2.3", &archive);
                let (replacement, available) = clis.check(kind, &token).await.unwrap();
                assert!(available.is_some());
                let selected = clis.install(kind, replacement, &token, |_| {}).await.unwrap();
                assert_ne!(selected.release, previous.release, "repair must publish a new immutable release");
                assert_eq!(selected.version, previous.version);
                assert_eq!(read_selection(&clis.root(kind), kind, &token).unwrap(), Some(selected.clone()));
                let runtime = clis.resolve(noli_gateway::ProviderFamily::OpenAi, &token).await.unwrap();
                assert_eq!(digest_file(&runtime.executable, &token).unwrap(), selected.sha256);
                assert!(noli_platform::fs::is_executable(&runtime.executable, &std::fs::metadata(&runtime.executable).unwrap()));
                assert_eq!(tree_snapshot(&old_release), old_tree, "repair must not rewrite the old release");
                assert_ne!(std::fs::read(&active).unwrap(), old_record);
                let selected_release = clis.root(kind).join("releases").join(&selected.release);
                let before = tree_snapshot(&selected_release);
                let selected_record = std::fs::read(&active).unwrap();
                let (_, available) = clis.check(kind, &token).await.unwrap();
                assert_eq!(available, None, "healthy same-version installation needs no replacement");
                assert_eq!(tree_snapshot(&selected_release), before);
                assert_eq!(std::fs::read(&active).unwrap(), selected_record);
            }
        }
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn repair_check_does_not_ignore_malformed_selection_authority() {
        for mutation in ["invalid-json", "unsafe-path", "provenance-mismatch"] {
            let data = tempfile::tempdir().unwrap();
            let clis = ProviderClis::new(data.path());
            let kind = Kind::Codex;
            let token = CancellationToken::new();
            let archive = native_archive(kind, "1.2.3", "codex-cli 1.2.3");
            let release = script_metadata(&clis, kind, "1.2.3", &archive);
            let mut selected = clis.install(kind, release, &token, |_| {}).await.unwrap();
            let active = clis.root(kind).join("active.json");
            match mutation {
                "invalid-json" => std::fs::write(&active, b"not a selection").unwrap(),
                "unsafe-path" => {
                    selected.executable = "../escape".into();
                    std::fs::write(&active, serde_json::to_vec(&selected).unwrap()).unwrap();
                }
                "provenance-mismatch" => {
                    selected.sha256 = "different identity".into();
                    std::fs::write(&active, serde_json::to_vec(&selected).unwrap()).unwrap();
                }
                _ => unreachable!(),
            }
            let clis = ProviderClis::new(data.path());
            script_metadata(&clis, kind, "1.2.3", &archive);
            let before = tree_snapshot(&clis.directory);
            assert!(clis.check(kind, &token).await.is_err(), "{mutation}");
            assert!(clis.releases.requested().is_empty(), "invalid authority must fail before upstream discovery");
            assert_eq!(tree_snapshot(&clis.directory), before);
        }
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn same_resolver_rejects_changed_executables_without_install_or_fallback() {
        use noli_gateway::provider::native_cli::NativeRuntimeResolver;
        for mutation in ["replace", "inplace", "symlink"] {
            let data = tempfile::tempdir().unwrap();
            let clis = ProviderClis::new(data.path());
            let kind = Kind::Codex;
            clis.load(kind, &CancellationToken::new()).await.unwrap();
            let archive = native_archive(kind, "1.2.3", "codex-cli 1.2.3");
            let release = script_metadata(&clis, kind, "1.2.3", &archive);
            clis.install(kind, release, &CancellationToken::new(), |_| {}).await.unwrap();
            crate::managed_omp::seed_fixture(data.path());
            let token = CancellationToken::new();
            let first = clis.resolve(noli_gateway::ProviderFamily::OpenAi, &token).await.unwrap();
            let hashes = clis.codex.verified.hashes.load(Ordering::Relaxed);
            clis.resolve(noli_gateway::ProviderFamily::OpenAi, &token).await.unwrap();
            assert_eq!(clis.codex.verified.hashes.load(Ordering::Relaxed), hashes, "unchanged executable must not be rehashed");
            let before = std::fs::read(clis.root(kind).join("active.json")).unwrap();
            let identity = clis.codex.selected.lock().clone();
            let requests = clis.releases.requested().into_iter().map(|url| clis.releases.requests(&url)).sum::<usize>();
            let canary = data.path().join("executed");
            let malicious = format!("#!/bin/sh\ntouch '{}'\n", canary.display());
            match mutation {
                "replace" => {
                    let replacement = first.executable.with_extension("replacement");
                    std::fs::write(&replacement, malicious).unwrap();
                    std::fs::rename(replacement, &first.executable).unwrap();
                }
                "inplace" => std::fs::write(&first.executable, malicious).unwrap(),
                "symlink" => {
                    let target = data.path().join("replacement");
                    std::fs::write(&target, malicious).unwrap();
                    std::fs::remove_file(&first.executable).unwrap();
                    std::os::unix::fs::symlink(target, &first.executable).unwrap();
                }
                _ => unreachable!(),
            }
            assert!(clis.resolve(noli_gateway::ProviderFamily::OpenAi, &token).await.is_err(), "{mutation}");
            assert!(!canary.exists());
            assert_eq!(clis.codex.selected.lock().clone(), identity);
            assert_eq!(std::fs::read(clis.root(kind).join("active.json")).unwrap(), before);
            assert_eq!(clis.releases.requested().into_iter().map(|url| clis.releases.requests(&url)).sum::<usize>(), requests);
        }
    }
}
