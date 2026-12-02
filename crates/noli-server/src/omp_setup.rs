//! Serialized server-owned private runtime preparation.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use noli_adapter_omp::Launcher;
use noli_ui_api as ui;
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;
use crate::managed_omp::{ManagedRuntime, Selection};
use crate::runtime::{Failure, Result, Runtime};
/// Bounds for a rate-limited preparation's automatic retry. It waits for the
/// advertised reset, and at least a floor that doubles with each consecutive
/// rate-limited attempt, so a reset that is immediately spent again by other
/// clients behind the same address cannot cause a request burst.
const RATE_LIMIT_RETRY_MIN: Duration = Duration::from_secs(30);
const RATE_LIMIT_RETRY_MAX: Duration = Duration::from_secs(60 * 60);
/// Guards against an absurd advertised reset.
const RATE_LIMIT_WAIT_MAX: Duration = Duration::from_secs(24 * 60 * 60);

/// When to retry a preparation refused until `reset_ms`, after `failures`
/// earlier consecutive rate-limited attempts: the delay and its wall time.
fn rate_limit_retry(reset_ms: i64, now_ms: i64, failures: u32) -> (Duration, i64) {
    let floor = RATE_LIMIT_RETRY_MIN.saturating_mul(1_u32 << failures.min(7)).min(RATE_LIMIT_RETRY_MAX);
    // One second of grace for clock skew between this machine and the service.
    let reset = u64::try_from(reset_ms.saturating_sub(now_ms)).map_or(Duration::ZERO, Duration::from_millis) + Duration::from_secs(1);
    let delay = reset.max(floor).min(RATE_LIMIT_WAIT_MAX);
    (delay, now_ms.saturating_add(i64::try_from(delay.as_millis()).unwrap_or(i64::MAX)))
}

pub(crate) struct Setup {
    state: Mutex<ui::OmpSetup>,
    install_gate: Arc<tokio::sync::Mutex<()>>,
    pub(crate) omp_check_gate: Arc<tokio::sync::Mutex<()>>,
    pub(crate) bridge_check_gate: Arc<tokio::sync::Mutex<()>>,
    /// Per-profile serialization of native plugin registration commands.
    bridge_gates: Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// A timed-out filesystem worker keeps admission until it actually exits.
    pub(crate) bridge_observation: Arc<tokio::sync::Semaphore>,
    #[cfg(test)]
    pub(crate) bridge_observation_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Validated immutable bridge releases and confirmed native registrations.
    pub(crate) bridges: Arc<crate::bridge_updates::BridgeCache>,
    pub(crate) managed: ManagedRuntime,
    pub(crate) provider_clis: Arc<crate::provider_cli_updates::ProviderClis>,
    pub(crate) existing_environments: std::collections::BTreeSet<String>,
    /// Counts preparation starts; a scheduled retry yields to any newer one.
    attempts: std::sync::atomic::AtomicU64,
    /// Consecutive rate-limited preparations; any other outcome resets it.
    rate_limited: std::sync::atomic::AtomicU32,
    pub(crate) shutdown: CancellationToken,
}
impl Setup {
    pub(crate) fn new(data: &Path, tool_path: Option<std::ffi::OsString>) -> Self {
        let managed = ManagedRuntime::with_tool_path(data, tool_path);
        // Snapshot initialized directories before first-run preparation can create native files.
        let existing_environments = managed.selection().ok().and_then(|selection| std::fs::read_dir(managed.state_root(&selection).join("profiles")).ok())
            .into_iter().flatten().filter_map(|entry| entry.ok())
            .filter(|entry| ["agent.db", "config.yml", "config.yaml", ".env"].iter().any(|name| entry.path().join("agent").join(name).is_file()))
            .filter_map(|entry| entry.file_name().into_string().ok()).collect();
        let mut state = ui::OmpSetup::default();
        if let Ok(active) = managed.selection() {
            state.update.current_version = Some(active.binary.version);
            state.bridge_update.current_version = Some(active.bridge_version);
        }
        Self { state: Mutex::new(state), install_gate: Arc::new(tokio::sync::Mutex::new(())), bridge_gates: Mutex::new(std::collections::HashMap::new()), bridges: Default::default(), managed, existing_environments,
            provider_clis: Arc::new(crate::provider_cli_updates::ProviderClis::new(data)),
            omp_check_gate: Arc::new(tokio::sync::Mutex::new(())), bridge_check_gate: Arc::new(tokio::sync::Mutex::new(())),
            bridge_observation: Arc::new(tokio::sync::Semaphore::new(1)),
            #[cfg(test)] bridge_observation_hook: Mutex::new(None),
            attempts: Default::default(), rate_limited: Default::default(), shutdown: CancellationToken::new() }
    }
}
impl Setup {
    /// Profiles are few and long-lived; their gates are retained for the process.
    pub(crate) fn bridge_gate(&self, profile: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.bridge_gates.lock().entry(profile.to_owned()).or_default().clone()
    }
}
/// Publish a completed read-only upstream check without masking install errors.
pub(crate) fn record_update_check(state: &mut ui::OmpUpdate, checked: std::result::Result<Option<String>, String>) {
    state.checking = false;
    match checked {
        Ok(available) => {
            state.available_version = available;
            state.checked_ms = Some(crate::reactor::now_ms());
            state.can_update = true;
            if state.error_kind != Some(ui::OmpUpdateErrorKind::Update) { state.error = None; state.error_kind = None; }
        }
        Err(error) => { state.error = Some(error); state.error_kind = Some(ui::OmpUpdateErrorKind::Check); }
    }
}
/// Offer missing/newer releases, never downgrade an installed selection.
pub(crate) fn offered_version(current: Option<&str>, latest: String) -> std::result::Result<Option<String>, String> {
    let version = semver::Version::parse(&latest).map_err(|_| "Invalid upstream release version")?;
    if !version.pre.is_empty() || !version.build.is_empty() { return Err("Upstream release is not stable".into()); }
    let current = current.map(semver::Version::parse).transpose().map_err(|_| "Invalid installed release version")?;
    Ok(current.is_none_or(|current| version > current).then_some(latest))
}
#[derive(serde::Serialize, serde::Deserialize)]
struct ActivationJournal { selection: Selection, old_root: Option<PathBuf>, new_root: PathBuf, published: bool }
impl Runtime {
    /// Startup and the release freshness deadline only announce availability.
    /// No missing or incompatible installation is changed without a user action.
    pub(crate) fn start_omp_updates(self: &Arc<Self>) {
        let (weak, shutdown) = (Arc::downgrade(self), self.omp_setup.shutdown.clone());
        tokio::spawn(async move {
            if let Some(runtime) = weak.upgrade() { let _ = runtime.omp_setup.managed.selection_async().await; }
            loop {
                let Some(runtime) = weak.upgrade() else { return; };
                let _ = runtime.check_omp_update().await;
                let _ = runtime.check_bridge_update().await;
                drop(runtime);
                tokio::select! { () = shutdown.cancelled() => return, () = tokio::time::sleep(Duration::from_secs(15 * 60)) => {} }
            }
        });
    }
    /// Announce the latest stable upstream runtime; never install from a check.
    pub(crate) async fn check_omp_update(self: &Arc<Self>) -> Result<()> {
        let Ok(guard) = self.omp_setup.omp_check_gate.clone().try_lock_owned() else { return Ok(()); };
        self.update_setup(|state| {
            state.update.checking = true;
            if state.update.error_kind != Some(ui::OmpUpdateErrorKind::Update) { state.update.error = None; state.update.error_kind = None; }
        });
        let runtime = self.clone();
        tokio::spawn(async move {
            // Single-flight admission only: checks never wait on this token;
            // an explicitly accepted install waits in its background task.
            let _guard = guard;
            let managed = &runtime.omp_setup.managed;
            let current = managed.selection_async().await.ok().map(|selected| selected.binary.version);
            let checked = tokio::select! {
                () = runtime.omp_setup.shutdown.cancelled() => Err("Runtime update check cancelled".into()),
                latest = managed.latest_version() => latest.map_err(|error| error.message)
                    .and_then(|latest| offered_version(current.as_deref(), latest)),
            };
            runtime.update_setup(|state| state.update.current_version = current);
            runtime.update_setup(|state| record_update_check(&mut state.update, checked));
        });
        Ok(())
    }
    pub(crate) async fn update_omp(self: &Arc<Self>) -> Result<()> { self.install_managed_components(true, false).await }
    /// Explicit consent to update both components; independent actions retain
    /// their component scope and never silently advance the other selection.
    pub(crate) async fn update_omp_pair(self: &Arc<Self>) -> Result<()> { self.install_managed_components(true, true).await }
    pub(crate) async fn install_omp(self: &Arc<Self>) -> Result<()> {
        if self.omp_setup.managed.directory.join("active.json").exists() { return self.update_omp().await; }
        self.install_managed_components(true, true).await
    }
    pub(crate) async fn install_managed_components(self: &Arc<Self>, runtime_update: bool, bridge_update: bool) -> Result<()> {
        let Ok(guard) = self.omp_setup.install_gate.clone().try_lock_owned() else { return Ok(()); };
        let attempt = self.omp_setup.attempts.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
        let first_install = !self.omp_setup.managed.directory.join("active.json").exists();
        let (runtime_update, bridge_update) = if first_install { (true, true) } else { (runtime_update, bridge_update) };
        self.update_setup(|state| {
            if runtime_update { state.update.checking = false; state.update.updating = true; state.update.phase = Some(ui::OmpUpdatePhase::Preparing); state.update.error = None; state.update.error_kind = None; }
            if bridge_update { state.bridge_update.checking = false; state.bridge_update.updating = true; state.bridge_update.phase = Some(ui::OmpUpdatePhase::Preparing); state.bridge_update.error = None; state.bridge_update.error_kind = None; }
            state.install = first_install.then(|| ui::OmpInstallProgress { step: ui::OmpInstallStep::Preparing, detail: Some("Preparing Noli’s dedicated Oh My Pi runtime and bridge".into()), error: None });
        });
        let runtime = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            // Admission tokens serialize publication, not command acceptance.
            // New checks use try_lock and unrelated work never waits here.
            let runtime_guard = if runtime_update { Some(runtime.omp_setup.omp_check_gate.clone().lock_owned().await) } else { None };
            let bridge_guard = if bridge_update { Some(runtime.omp_setup.bridge_check_gate.clone().lock_owned().await) } else { None };
            let result = tokio::select! { result = runtime.prepare_managed_pair(runtime_update, bridge_update) => result, () = runtime.omp_setup.shutdown.cancelled() => Err("Dedicated Oh My Pi runtime preparation cancelled; previous selection retained".into()) };
            let prepared = result.is_ok();
            // A rate limit is not a failure to report and abandon: say when
            // the service allows requests again and retry then by itself.
            let retry = result.as_ref().err().and_then(|error| error.retry_at_ms).map(|reset| {
                let failures = runtime.omp_setup.rate_limited.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                rate_limit_retry(reset, crate::reactor::now_ms(), failures)
            });
            if retry.is_none() { runtime.omp_setup.rate_limited.store(0, std::sync::atomic::Ordering::Release); }
            let result = result.map_err(|error| match retry {
                Some((_, at)) => format!("{}. Noli retries automatically at {}.", error.message, crate::release_http::utc(at)),
                None => error.message,
            });
            // Still under the install admission, so no candidate is being
            // prepared, and before reporting completion, so an update accepted
            // right after never finds the admission busy: drop superseded and failed state.
            // Shutdown abandons preparation while its
            // publication worker may still run, so it retains everything.
            if !runtime.omp_setup.shutdown.is_cancelled() {
                let managed = runtime.omp_setup.managed.clone();
                match tokio::task::spawn_blocking(move || managed.prune_retained(prepared)).await {
                    Ok(Ok(0)) | Err(_) => {},
                    Ok(Ok(removed)) => tracing::info!(removed, "pruned superseded private OMP state"),
                    Ok(Err(error)) => crate::native_control::warn_limited("omp.retention", &error, "superseded private OMP state was retained"),
                }
            }
            runtime.update_setup(|state| {
                if runtime_update { state.update.checking = false; state.update.updating = false; state.update.phase = None; }
                if bridge_update { state.bridge_update.checking = false; state.bridge_update.updating = false; state.bridge_update.phase = None; }
                match result {
                    Ok(()) => { state.install = None; if runtime_update { state.update.error = None; state.update.error_kind = None; } if bridge_update { state.bridge_update.error = None; state.bridge_update.error_kind = None; } },
                    Err(error) => { if runtime_update { state.update.error = Some(error.clone()); state.update.error_kind = Some(ui::OmpUpdateErrorKind::Update); } if bridge_update { state.bridge_update.error = Some(error.clone()); state.bridge_update.error_kind = Some(ui::OmpUpdateErrorKind::Update); } if let Some(install) = &mut state.install { install.error = Some(error); } }
                }
            });
            drop((runtime_guard, bridge_guard));
            drop(_guard);
            if let Some((delay, _)) = retry { runtime.retry_rate_limited_preparation(attempt, delay, runtime_update, bridge_update); }
            if prepared {
                match runtime.ensure_automatic_onboarding().await {
                    Ok(status) if status["completion"] == true => {},
                    _ => runtime.update_setup(|state| { state.update.error = Some("Dedicated Oh My Pi is ready; automatic configuration import needs attention. Retry import in Settings; the system source and existing threads are unchanged.".into()); state.update.error_kind = Some(ui::OmpUpdateErrorKind::Update); }),
                }
            }
            let _ = runtime.probe_server(false).await;
            runtime.refresh_model_catalog().await;
        });
        Ok(())
    }
    /// Repeats a rate-limited preparation after `delay`, unless the server
    /// stops or another preparation started meanwhile.
    fn retry_rate_limited_preparation(self: &Arc<Self>, attempt: u64, delay: Duration, runtime_update: bool, bridge_update: bool) {
        let (runtime, shutdown) = (Arc::downgrade(self), self.omp_setup.shutdown.clone());
        tokio::spawn(async move {
            tokio::select! { () = shutdown.cancelled() => return, () = tokio::time::sleep(delay) => {} }
            let Some(runtime) = runtime.upgrade() else { return; };
            if runtime.omp_setup.attempts.load(std::sync::atomic::Ordering::Acquire) != attempt { return; }
            let _ = runtime.install_managed_components(runtime_update, bridge_update).await;
        });
    }
    pub(crate) async fn prepare_managed_pair(&self, runtime_update: bool, bridge_update: bool) -> std::result::Result<(), crate::release_http::ReleaseError> {
        // Recovery fsyncs the journal: blocking pool (PERFORMANCE.md section 4).
        let recovered = { let (managed, core) = (self.omp_setup.managed.clone(), self.core().clone()); tokio::task::spawn_blocking(move || recover_activation(&managed, &core)).await };
        recovered.ok().and_then(|result| result.ok()).ok_or("Private activation recovery failed; retry without changing runtime selection")?;
        let managed = &self.omp_setup.managed;
        let old = match managed.selection() {
            Ok(selected) => Some(selected),
            Err(error) if managed.directory.join("active.json").exists() => return Err(error.into()),
            Err(_) => None,
        };
        let (bridge, directory) = if bridge_update {
            self.prepare_bridge_release().await?
        } else {
            let selected = old.as_ref().ok_or("No selected plugin")?;
            let bridge = crate::bridge_updates::Active { version: selected.bridge_version.clone(), commit: selected.bridge_commit.clone() };
            let directory = bridge.directory(&self.data_dir)?;
            crate::bridge_updates::validate_directory(&directory, &bridge.version)?;
            (bridge, directory)
        };
        let binary = if runtime_update {
            managed.prepare_binary(&self.omp_setup.shutdown, |version| self.update_setup(|state| {
                state.update.available_version = Some(version.into()); state.update.checked_ms = Some(crate::reactor::now_ms()); state.update.can_update = true;
                state.update.phase = Some(ui::OmpUpdatePhase::Downloading);
            })).await?
        } else { old.as_ref().ok_or("No selected runtime")?.binary.clone() };
        if old.as_ref().is_some_and(|old| old.binary == binary && old.bridge_version == bridge.version && old.bridge_commit == bridge.commit) {
            self.update_setup(|state| { if runtime_update { state.update.available_version = None; } if bridge_update { state.bridge_update.available_version = None; } });
            return Ok(());
        }
        self.update_setup(|state| {
            if runtime_update { state.update.phase = Some(ui::OmpUpdatePhase::PendingActivation); }
            if bridge_update { state.bridge_update.phase = Some(ui::OmpUpdatePhase::PendingActivation); }
            if let Some(install) = &mut state.install { install.detail = Some("Update prepared; waiting for private OMP work to finish".into()); }
        });
        // All readers, including SDK/catalog and session processes, must
        // finish. The writer prevents new launches from racing publication.
        //
        // Documented exception to PERFORMANCE.md section 3 (#247): quiescence
        // (every thread action lock, then `profile_gate`) and the writer span
        // the generation copy, candidate validation subprocesses and
        // publication. The copy must be a consistent snapshot of the selected
        // generation, and anything a session, native settings write or launch
        // wrote to it after the copy would be lost on publication, so the
        // window from copy to publish cannot be reopened and revalidated.
        // Requests that do not launch stay available: prompts are accepted
        // and their launch waits (`lock_freedom_activation_exclusion_*`).
        let _quiescence = self.quiesce_managed_sessions().await?;
        let _activation = managed.activation.clone().write_owned().await;
        managed.require_completed_historical_imports()?;
        if let Some(previous) = &old { crate::managed_omp::wait_shared_services(&managed.state_root(previous), &self.omp_setup.shutdown).await?; }
        if self.omp_setup.shutdown.is_cancelled() { return Err("Activation cancelled".into()); }
        let id = crate::managed_omp::new_generation_id();
        let root = managed.stage_generation(id.clone(), old.as_ref().map(|old| managed.state_root(old))).await?;
        let settings = self.core().settings().map_err(|_| "Could not read private profile settings")?.0;
        let referenced = self.core().referenced_profiles().map_err(|_| "Cannot inspect historical native environments")?;
        for profile in settings.omp.profiles.into_iter().filter(|profile| profile.id == settings.omp.default_profile || referenced.contains(&profile.id)) {
            if profile.source != ui::OmpProfileSource::Managed { continue; }
            let paths = ManagedRuntime::paths_at(&root, &profile.id);
            let agent_dir = paths.agent_dir.clone();
            let sdk_package = managed.binary_path(&binary).with_file_name("sdk/node_modules/@oh-my-pi/pi-coding-agent");
            let runtime = managed.clone();
            tokio::task::spawn_blocking(move || {
                crate::paths::create_private_dir(&agent_dir).map_err(|_| "Cannot prepare private profile state")?;
                crate::bundled_agents::ensure_bundled_agents(&agent_dir)?;
                runtime.refresh_bundled_skills(&agent_dir, &sdk_package);
                crate::paths::write_atomic(&agent_dir.join("noli-empty.yml"), b"{}\n", 0o600).map_err(|_| "Cannot prepare private overlay".to_owned())
            }).await.map_err(|_| "Private profile preparation was interrupted")??;
            let launcher = managed.candidate_launcher(&binary, &root, &profile.id, self.launcher.clone(), false);
            let reported = crate::managed_omp::output(&launcher, &self.data_dir, vec!["--version".into()], Duration::from_secs(30), 64*1024).await?;
            let reported = std::str::from_utf8(&reported).map_err(|_| "Candidate executable version is invalid")?;
            if !reported.split_whitespace().any(|word| word.trim_start_matches("omp/").trim_start_matches('v') == binary.version) { return Err("Official executable reported a different version".into()); }
            self.register_bridge_using(&launcher, &directory).await.map_err(|error| format!("Candidate private bridge registration failed: {error}"))?;
            crate::managed_omp::readiness(&launcher, &self.data_dir, &directory, None).await?;
            if profile.source == ui::OmpProfileSource::Managed && let Some(previous) = &old {
                    let old_root=managed.state_root(previous);
                    let bindings=self.core().profile_native_bindings(&profile.id).map_err(|_| "Cannot inspect persisted native bindings")?;
                    for (_,_,native_id,mut handle) in bindings {
                        let file=handle["sessionFile"].as_str().ok_or("Persisted native handle has no file")?;
                        let relative=Path::new(file).strip_prefix(&old_root).map_err(|_| "Persisted native handle escaped private generation")?;
                        handle["sessionFile"]=root.join(relative).to_string_lossy().into_owned().into();
                        if handle["sessionId"]!=native_id { return Err("Persisted native handle identity is inconsistent".into()); }
                        crate::managed_omp::validate_resume(&launcher,&self.data_dir,&handle).await?;
                    }
            }
        }
        let selection = Selection { format: 1, id: id.clone(), binary, bridge_version: bridge.version, bridge_commit: bridge.commit, state_generation: id, previous: old.as_ref().map(|old| old.id.clone()) };
        let selection = self.publish_activation((_quiescence, _activation), selection, old.as_ref().map(|old| managed.state_root(old)), root).await?;
        self.model_catalogs.lock().clear();
        self.update_setup(|state| { state.update.current_version = Some(selection.binary.version); if runtime_update { state.update.available_version = None; } state.bridge_update.current_version = Some(selection.bridge_version); if bridge_update { state.bridge_update.available_version = None; } });
        Ok(())
    }
    /// Publishes `selection` through the activation journal while `exclusion`
    /// (quiescence and the activation writer) is held. One blocking job owns
    /// both the journal transaction and the exclusion, and a started blocking
    /// job always runs to completion: cancelling the waiter (shutdown) never
    /// releases exclusion before the journal is cleared or the job fails.
    pub(crate) async fn publish_activation<E: Send + 'static>(&self, exclusion: E, selection: Selection, old_root: Option<PathBuf>, new_root: PathBuf) -> std::result::Result<Selection, String> {
        let (managed, core) = (self.omp_setup.managed.clone(), self.core().clone());
        tokio::task::spawn_blocking(move || {
            let _exclusion = exclusion;
            #[cfg(test)] crate::managed_omp::write_gate(&managed.directory);
            #[cfg(feature = "qualification")]
            let qualification = crate::managed_omp::QualificationGate::enter(&managed.directory, "activation_publish")?;
            let mut journal = ActivationJournal { selection, old_root, new_root, published: false };
            Self::save_activation_journal(&managed.directory, &journal)?;
            managed.publish(&journal.selection)?;
            journal.published = true; Self::save_activation_journal(&managed.directory, &journal)?;
            if let Some(old) = &journal.old_root {
                core.remap_resume_paths(old, &journal.new_root).map_err(|_| "Runtime activated but native binding publication needs recovery; launches blocked")?;
            }
            crate::paths::write_atomic(&managed.directory.join("activation.json"), b"null", 0o600).map_err(|_| "Cannot finalize activation journal")?;
            #[cfg(feature = "qualification")]
            if let Some(gate) = qualification { gate.complete()?; }
            Ok(journal.selection)
        }).await.map_err(|_| "Activation publication was interrupted".to_owned())?
    }
    fn save_activation_journal(directory: &Path, journal: &ActivationJournal) -> std::result::Result<(), String> {
        crate::paths::write_atomic(&directory.join("activation.json"), &serde_json::to_vec(journal).map_err(|_| "Cannot encode activation journal")?, 0o600).map_err(|_| "Cannot persist activation journal".into())
    }
    /// Startup recovery, before the server accepts requests.
    pub(crate) fn recover_managed_activation(&self) -> Result<()> { recover_activation(&self.omp_setup.managed, self.core()) }
    pub(crate) fn setup_state(&self) -> ui::OmpSetup { self.omp_setup.state.lock().clone() }
    pub(crate) fn update_setup(&self, update: impl FnOnce(&mut ui::OmpSetup)) {
        self.update_setup_if(|setup| { update(setup); true });
    }
    /// Skips publication for a rejected or duplicate intent that changed nothing.
    pub(super) fn update_setup_if(&self, update: impl FnOnce(&mut ui::OmpSetup) -> bool) -> bool {
        if !update(&mut self.omp_setup.state.lock()) { return false; }
        // Release setup state before taking the watch. Activation also clears catalogs.
        self.server_info.send_if_modified(|latest| {
            let Some(info) = latest else { return false; };
            let catalogs = self.model_catalogs();
            let state = self.setup_state();
            if info.omp_setup == state && info.model_catalogs == catalogs
                && !info.source_revision.is_empty() { return false; }
            info.omp_setup = state;
            info.model_catalogs = catalogs;
            Self::mark_server_info_full(info);
            true
        });
        true
    }
    pub(crate) async fn ensure_bridge_for(&self, profile: &str) -> Result<()> { self.release_for_profile(profile).await.map_err(|message| setup_failure("omp.bridge", &message)) }
    pub(crate) async fn register_bridge_using(&self, launcher: &Arc<dyn Launcher>, directory: &Path) -> Result<()> {
        self.link_bridge_using(launcher, directory).await?;
        self.confirm_bridge_using(launcher, directory).await
    }
    pub(crate) async fn link_bridge_using(&self, launcher: &Arc<dyn Launcher>, directory: &Path) -> Result<()> {
        // Generation staging omits the validated native package link; the native registry
        // can still report it as installed. Re-link through OMP before verifying readiness.
        launch_output(launcher, &self.data_dir, vec!["plugin".into(),"install".into(),directory.to_string_lossy().into(),"--json".into()]).await?;
        let plugins = self.bridge_registration_using(launcher).await?;
        if plugins.as_ref().is_some_and(|plugin| plugin["enabled"] == false) { launch_output(launcher, &self.data_dir, vec!["plugin".into(),"enable".into(),"omp-noli".into(),"--json".into()]).await?; }
        Ok(())
    }
    pub(crate) async fn confirm_bridge_using(&self, launcher: &Arc<dyn Launcher>, directory: &Path) -> Result<()> {
        let verified = self.bridge_registration_using(launcher).await?;
        let directory = directory.to_owned();
        let confirmed = tokio::task::spawn_blocking(move || verified.as_ref().is_some_and(|plugin| plugin["enabled"] == true && plugin["path"].as_str().is_some_and(|path| std::fs::canonicalize(path).ok() == std::fs::canonicalize(&directory).ok())))
            .await.unwrap_or(false);
        if !confirmed { return Err(setup_failure("omp.bridge", "Native private bridge registration was not confirmed")); }
        Ok(())
    }
    async fn bridge_registration_using(&self, launcher: &Arc<dyn Launcher>) -> Result<Option<serde_json::Value>> {
        let bytes = launch_output(launcher, &self.data_dir, vec!["plugin".into(),"list".into(),"--json".into()]).await?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| setup_failure("omp.bridge", "Invalid native plugin list"))?;
        let plugins = value["npm"].as_array().ok_or_else(|| setup_failure("omp.bridge", "Unsupported native plugin list"))?;
        Ok(plugins.iter().find(|plugin| plugin["name"] == "omp-noli").cloned())
    }
}
fn setup_failure(code: &'static str, message: &str) -> Failure { Failure::other(ui::ErrorClass::Unavailable, code, message) }
async fn launch_output(launcher: &Arc<dyn Launcher>, cwd: &Path, args: Vec<String>) -> Result<Vec<u8>> { crate::managed_omp::output(launcher, cwd, args, Duration::from_secs(60), 1024*1024).await.map_err(|error| setup_failure("omp.bridge", &format!("Private OMP command failed; retry preparation. {error}"))) }

/// Completes an interrupted activation journal: remaps bindings if the
/// selection was published, then clears the journal. Blocking (fsync).
fn recover_activation(managed: &ManagedRuntime, core: &noli_core::Core) -> Result<()> {
    let path = managed.directory.join("activation.json");
    let bytes = match noli_platform::fs::read(&path) { Ok(bytes) => bytes, Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()), Err(_) => return Err(setup_failure("omp.recovery", "Cannot read private activation journal")) };
    let journal: Option<ActivationJournal> = serde_json::from_slice(&bytes).map_err(|_| setup_failure("omp.recovery", "Invalid private activation journal"))?;
    if let Some(journal) = journal {
        #[cfg(test)] crate::managed_omp::write_gate(&managed.directory);
        #[cfg(feature = "qualification")]
        let qualification = crate::managed_omp::QualificationGate::enter(&managed.directory, "activation_recovery")
            .map_err(|message| setup_failure("omp.qualification", &message))?;
        // The active record is authoritative after an interrupted rename.
        let published = managed.selection().is_ok_and(|selected| selected.id == journal.selection.id);
        if published && let Some(old) = &journal.old_root { core.remap_resume_paths(old, &journal.new_root)?; }
        crate::paths::write_atomic(&path, b"null", 0o600).map_err(|_| setup_failure("omp.recovery", "Cannot complete private activation recovery"))?;
        #[cfg(feature = "qualification")]
        if let Some(gate) = qualification { gate.complete().map_err(|message| setup_failure("omp.qualification", &message))?; }
    }
    Ok(())
}

#[cfg(test)]
mod update_tests {
    use super::*;
    #[derive(Debug, Default)]
    struct RefusingReadiness { plugin: Mutex<Option<String>> }
    #[async_trait::async_trait]
    impl Launcher for RefusingReadiness {
        async fn launch(&self, command: noli_adapter_omp::LaunchCommand) -> std::result::Result<tokio::process::Child, noli_protocol::AgentError> {
            let output = if command.args.iter().any(|arg| arg == "--version") {
                command.binary.as_ref().unwrap().parent().unwrap().file_name().unwrap().to_str().unwrap().split('-').next().unwrap().to_owned()
            } else if let Some(index) = command.args.iter().position(|arg| arg == "plugin") {
                if command.args[index + 1] == "install" { *self.plugin.lock() = Some(command.args[index + 2].clone()); }
                serde_json::json!({"npm":[{"name":"omp-noli","enabled":true,"path":self.plugin.lock().clone()}]}).to_string()
            } else {
                // A real native-readiness boundary rejects the candidate pair,
                // after its version and bridge registration already succeeded.
                "{\"type\":\"ready\",\"supportedProtocolVersions\":[1]}".to_owned()
            };
            Ok(crate::test_support::printing(&format!("{output}\n")).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap())
        }
    }

    #[tokio::test]
    async fn adversarial_pair_acceptance_is_immediate_and_readiness_failure_publishes_neither_component() {
        let data = tempfile::tempdir().unwrap();
        let core = Arc::new(noli_core::Core::open(&data.path().join("noli.db")).unwrap());
        let runtime = Runtime::with_factory(core, crate::runtime::RuntimeConfig {
            identity: crate::runtime::ServerIdentity { server_id:"pair-repro".into(), server_version:"0.0.0".into(), started_ms:0 },
            data_dir:data.path().to_owned(), host:noli_host::Host::local(), launcher:Arc::new(RefusingReadiness::default()), omp_path:None,
            secrets:Arc::new(crate::secrets::FileStore::new(data.path().join("secrets.json"))), live:Arc::new(|_,_|{}),
        }, Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new()))).unwrap();
        let managed = &runtime.omp_setup.managed;
        let selected = managed.selection().unwrap();
        let active = managed.directory.join("active.json");
        let before = std::fs::read(&active).unwrap();
        let mut next_binary = selected.binary.clone();
        next_binary.version = "18.6.2".into();
        let next_binary_path = managed.binary_path(&next_binary);
        crate::paths::create_private_dir(next_binary_path.parent().unwrap()).unwrap();
        std::fs::copy(managed.binary_path(&selected.binary), &next_binary_path).unwrap();
        let sdk_source = next_binary_path.with_file_name("sdk/node_modules/@oh-my-pi/pi-coding-agent/src");
        crate::paths::create_private_dir(&sdk_source).unwrap();
        std::fs::write(sdk_source.join("cli.ts"), b"export {};\n").unwrap();
        managed.pin_release(&next_binary.version, &next_binary.sha256);
        std::fs::write(next_binary_path.with_file_name("sdk-ready.json"), b"{}").unwrap();
        let next = crate::bridge_updates::Active {
            version: "0.1.1".into(),
            commit: "b".repeat(40),
        };
        crate::bridge_updates::fixture_package(
            &next.directory(data.path()).unwrap(),
            &next.version,
        );
        crate::bridge_updates::pin_release(&managed.releases, &next.version, &next.commit);
        for (omp, bridge) in [(true, false), (false, true)] {
            assert!(runtime.prepare_managed_pair(omp, bridge).await.is_err());
            assert_eq!(std::fs::read(&active).unwrap(), before, "a failed independent update cannot advance its peer");
        }
        let preparation = runtime.omp_setup.omp_check_gate.clone().lock_owned().await;
        tokio::time::timeout(Duration::from_millis(100), runtime.update_omp_pair()).await
            .expect("acceptance cannot wait for preparation").unwrap();
        let accepted = runtime.setup_state();
        assert!(accepted.update.updating && accepted.bridge_update.updating);
        assert_eq!(std::fs::read(&active).unwrap(), before);
        drop(preparation);
        tokio::time::timeout(Duration::from_secs(5), async {
            while runtime.setup_state().update.updating { tokio::task::yield_now().await; }
        }).await.unwrap();
        let failed = runtime.setup_state();
        assert!(failed.update.error.is_some(), "candidate readiness failure must be visible");
        assert_eq!(failed.update.error_kind, Some(ui::OmpUpdateErrorKind::Update));
        assert_eq!(failed.update.error, failed.bridge_update.error);
        assert_eq!(std::fs::read(active).unwrap(), before, "readiness failure cannot partially activate either component");
        assert_eq!(managed.selection().unwrap().bridge_version, selected.bridge_version);
        runtime.shutdown().await;
    }


    /// A check offers the pin while another release is selected and nothing
    /// otherwise; it never clears a failed installation's error.
    #[test]
    fn pinned_checks_offer_only_a_different_selection() {
        let mut state = ui::OmpUpdate { checking: true, error: Some("lookup failed".into()), error_kind: Some(ui::OmpUpdateErrorKind::Check), ..Default::default() };
        record_update_check(&mut state, Ok(Some("18.13.3".into())));
        assert_eq!((state.checking, state.available_version.as_deref(), state.can_update, state.error.as_deref()), (false, Some("18.13.3"), true, None));
        assert!(state.checked_ms.is_some());
        record_update_check(&mut state, Ok(None));
        assert_eq!(state.available_version, None);
        state.error = Some("install failed".into());
        state.error_kind = Some(ui::OmpUpdateErrorKind::Update);
        record_update_check(&mut state, Ok(None));
        assert_eq!((state.error.as_deref(), state.error_kind), (Some("install failed"), Some(ui::OmpUpdateErrorKind::Update)));
        record_update_check(&mut state, Err("no pin for this platform".into()));
        assert_eq!((state.error.as_deref(), state.error_kind), (Some("no pin for this platform"), Some(ui::OmpUpdateErrorKind::Check)));
    }

    #[test]
    fn upstream_offers_missing_and_newer_stable_versions_but_never_downgrades() {
        assert_eq!(offered_version(None, "99.1.0".into()).unwrap().as_deref(), Some("99.1.0"));
        assert_eq!(offered_version(Some("99.0.0"), "99.1.0".into()).unwrap().as_deref(), Some("99.1.0"));
        assert_eq!(offered_version(Some("99.1.0"), "99.1.0".into()).unwrap(), None);
        assert_eq!(offered_version(Some("99.2.0"), "99.1.0".into()).unwrap(), None);
        assert!(offered_version(None, "99.2.0-rc.1".into()).is_err());
        assert!(offered_version(Some("invalid"), "99.1.0".into()).is_err());
    }


    #[test]
    fn rate_limited_preparation_waits_for_the_reset_with_bounded_backoff() {
        let now = 1_000_000_000;
        // The advertised reset wins over the first floor, plus a second of grace.
        assert_eq!(rate_limit_retry(now + 600_000, now, 0), (Duration::from_secs(601), now + 601_000));
        // A reset already reached, or one immediately spent again, still waits a floor that doubles.
        assert_eq!(rate_limit_retry(now, now, 0).0, Duration::from_secs(30));
        assert_eq!(rate_limit_retry(now - 5_000, now, 1).0, Duration::from_secs(60));
        assert_eq!(rate_limit_retry(now, now, 6).0, Duration::from_secs(1920));
        assert_eq!(rate_limit_retry(now, now, 40).0, RATE_LIMIT_RETRY_MAX);
        assert_eq!(rate_limit_retry(i64::MAX, now, 0).0, RATE_LIMIT_WAIT_MAX);
    }
}
