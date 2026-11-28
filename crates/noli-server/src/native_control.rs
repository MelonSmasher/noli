//! Management boundary: private profiles, pinned runtime and authenticated explicit sync grants.
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use noli_ui_api::{self as ui, NativeControlRequest as Request, NativeControlResponse as Response};
use crate::runtime::{Runtime, Failure, Result};
use crate::native_schema::NativeSettingsTarget;
use crate::native_settings::{NativeTargetIdentity, RefreshMode, SettingsRefresh};
use crate::native_resources::{NativeResourceRoots, NativeResourceStore};
use crate::native_workflows::{NativeSdk, NativeWorkflows};

fn failed(message: String) -> Failure { Failure::other(ui::ErrorClass::Unavailable, "native.control", message) }
/// Model-provider credential/endpoint entry moved to Noli Gateway; never retried.
fn gateway_moved() -> Failure { Failure::other(ui::ErrorClass::Capability, "gateway.moved", crate::native_workflows::GATEWAY_MOVED) }
const SYNC_IDENTITY_TIMEOUT: Duration = Duration::from_secs(20);

/// Logs a repeated warning once per (site, error), then at most hourly while the
/// error stays the same (PERFORMANCE.md §10). The error text is the identity only;
/// callers pass sanitized messages that never contain native values or secrets.
pub(crate) fn warn_limited(site: &'static str, error: &str, message: &'static str) {
    if warn_due(site, error, std::time::Instant::now()) {
        tracing::warn!(error = %error, "{message}");
    }
}
fn warn_due(site: &'static str, error: &str, now: std::time::Instant) -> bool {
    static LAST: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashMap<&'static str, (String, std::time::Instant)>>> = std::sync::LazyLock::new(Default::default);
    let mut last = LAST.lock();
    if last.get(site).is_some_and(|(previous, at)| previous == error && now.duration_since(*at) < Duration::from_secs(3600)) {
        return false;
    }
    last.insert(site, (error.to_owned(), now));
    true
}
fn active_profile(settings: &ui::OmpSettings, profile: &str) -> Result<()> {
    if settings.default_profile != profile {
        return Err(Failure::conflict("native.environment_locked", "Native management targets the active Oh My Pi environment only."));
    }
    Ok(())
}
fn managed_profile(settings: &ui::OmpSettings, profile: &str) -> Result<()> {
    active_profile(settings, profile)?;
    let config = settings.profile(Some(profile)).ok_or_else(|| Failure::input("native.environment", "The active Oh My Pi environment is missing."))?;
    if config.source != ui::OmpProfileSource::Managed || !config.enabled {
        return Err(Failure::conflict("native.environment", "Prepare the private Oh My Pi environment before managing its native state."));
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
struct SelectionGeneration {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}
/// Successful discovery metadata only; never retains a pinned activation launcher.
pub(crate) struct NativeRefreshIdentity {
    profile: ui::OmpProfile,
    selection: crate::managed_omp::Selection,
    selection_generation: SelectionGeneration,
    target: NativeTargetIdentity,
}
impl PartialEq for NativeRefreshIdentity {
    fn eq(&self, other: &Self) -> bool {
        let (a, b) = (&self.selection, &other.selection);
        self.profile == other.profile && self.target == other.target && self.selection_generation == other.selection_generation
            && a.format == b.format && a.id == b.id && a.binary == b.binary
            && a.bridge_version == b.bridge_version && a.bridge_commit == b.bridge_commit
            && a.state_generation == b.state_generation && a.previous == b.previous
    }
}
impl NativeRefreshIdentity {
    /// Runtime selection part of the identity, keyed into background retry backoff.
    fn runtime_key(&self) -> String {
        let g = &self.selection_generation;
        format!("{}:{}:{}:{}:{:?}:{:?}", self.selection.id, g.device, g.inode, g.size, g.modified, g.changed)
    }
}
impl Runtime {
    pub(crate) async fn native_target(&self, profile: &str) -> Result<NativeSettingsTarget> {
        let settings = self.queue_core(|core| core.settings()).await?.0;
        self.native_target_from(&settings.omp, profile).await
    }
    /// Like `native_target`, from settings the caller already read off the async worker.
    pub(crate) async fn native_target_from(&self, settings: &ui::OmpSettings, profile: &str) -> Result<NativeSettingsTarget> {
        self.native_settings.set_active_environment(&settings.default_profile).await;
        managed_profile(settings, profile)?;
        let (paths, sdk_root, launcher) = self.omp_setup.managed.snapshot_launcher(profile, self.launcher.clone(), Vec::new(), true).await.map_err(failed)?;
        let selected = self.omp_setup.managed.selection().map_err(failed)?;
        let mut locks = BTreeMap::new();
        locks.insert("storage".into(), "Noli owns native session placement and retention.".into());
        locks.insert("browser.artifactsDir".into(), "Noli owns browser artifact placement.".into());
        locks.insert("skills.customDirectories".into(), "Noli owns bundled skill discovery; manage installed skills under Skills.".into());
        Ok(NativeSettingsTarget { profile_id: profile.into(), runtime_version: Some(selected.binary.version), agent_dir: paths.agent_dir.clone(), cwd: paths.config_root, sdk_root, launcher, locks })
    }
    fn native_refresh_identity(&self, target: &NativeSettingsTarget) -> Result<(NativeRefreshIdentity, ui::Cursor)> {
        let (settings, revision) = self.core().settings()?;
        Ok((self.native_refresh_identity_from(&settings.omp, target)?, revision))
    }
    fn native_refresh_identity_from(&self, settings: &ui::OmpSettings, target: &NativeSettingsTarget) -> Result<NativeRefreshIdentity> {
        if settings.default_profile != target.profile_id {
            return Err(Failure::conflict("native.environment_locked", "Native management targets the active Oh My Pi environment only."));
        }
        let profile = settings.profile(Some(&target.profile_id)).cloned()
            .ok_or_else(|| Failure::input("native.environment", "The active Oh My Pi environment is missing."))?;
        let selected = self.omp_setup.managed.selection().map_err(failed)?;
        let stamp = noli_platform::fs::Stamp::of_path(self.omp_setup.managed.directory.join("active.json"), false)
            .map_err(|_| failed("Cannot inspect private runtime selection.".into()))?;
        let selection_generation = SelectionGeneration {
            device: stamp.id.device, inode: stamp.id.inode, size: stamp.size,
            modified: stamp.modified, changed: stamp.changed,
        };
        Ok(NativeRefreshIdentity { profile, selection: selected, selection_generation, target: NativeTargetIdentity::of(target) })
    }
    /// Lock order is refresh -> profile -> store. SDK discovery runs without the
    /// foreground gate or store mutex; only validated adoption/materialization commits.
    pub(crate) async fn refresh_native_settings(&self, profile: &str, force: bool) -> Result<ui::NativeSettingsSnapshot> {
        let refresh = self.native_refresh_gate.clone().lock_owned().await;
        let mode = if force { RefreshMode::Forced } else { RefreshMode::Interactive };
        self.refresh_native_settings_locked(Some(profile), mode, refresh).await?
            .ok_or_else(|| failed("Native discovery was not prepared.".into()))
    }
    /// Periodic and mesh-receipt refresh of the active environment. Runs SDK work
    /// only when native files or desired state changed, or a failed retry's backoff
    /// expired; an idle tick costs one settings read and file metadata checks.
    pub(crate) async fn refresh_native_settings_background(&self) -> Result<()> {
        let refresh = self.native_refresh_gate.clone().lock_owned().await;
        // `Runtime::shutdown` drains this gate after cancelling: no background
        // refresh prepares profiles or writes native files once it returns.
        if self.omp_setup.shutdown.is_cancelled() { return Ok(()); }
        self.refresh_native_settings_locked(None, RefreshMode::Background, refresh).await.map(drop)
    }
    /// `profile: None` targets the active environment.
    async fn refresh_native_settings_locked(&self, profile: Option<&str>, mode: RefreshMode, _refresh: tokio::sync::OwnedMutexGuard<()>) -> Result<Option<ui::NativeSettingsSnapshot>> {
        #[cfg(test)]
        let waiting = std::time::Instant::now();
        let gate = self.profile_gate.lock().await;
        #[cfg(test)]
        let (wait, held) = (waiting.elapsed(), std::time::Instant::now());
        let successful_epoch = self.native_refresh_epoch.load(Ordering::Relaxed);
        let prepared = async {
            let (settings, revision) = self.core().settings()?;
            let profile = profile.unwrap_or(&settings.omp.default_profile).to_owned();
            let target = self.native_target_from(&settings.omp, &profile).await?;
            let identity = self.native_refresh_identity_from(&settings.omp, &target)?;
            let matching = self.native_refresh_identity.lock().as_ref() == Some(&identity);
            let refresh = self.native_settings.prepare_refresh_mode(&target, mode, !matching, &identity.runtime_key()).await.map_err(failed)?;
            Ok::<_, Failure>((profile, target, identity, revision, refresh))
        }.await;
        if prepared.is_err() && let Some(profile) = profile && self.native_refresh_identity.lock().as_ref().is_some_and(|identity| identity.profile.id == profile) {
            *self.native_refresh_identity.lock() = None;
        }
        #[cfg(test)]
        self.native_refresh_timings.lock().push((wait, held.elapsed()));
        drop(gate);
        let (profile, target, identity, revision, refresh) = prepared?;
        let ticket = match refresh {
            SettingsRefresh::Cached(snapshot) => return Ok(Some(snapshot)),
            SettingsRefresh::Unchanged => return Ok(None),
            SettingsRefresh::Discover(ticket) => ticket,
        };
        let attempt = ticket.attempt();
        let runtime_key = identity.runtime_key();
        let observation = self.native_settings.discover_refresh(&target, ticket).await;
        if let Err(error) = &observation {
            // Terminal failures stay visible on the attempted keys, not only in logs.
            if let Err(record) = self.native_settings.record_failure(&attempt, error).await { warn_limited("native.record_failure", &record, "native settings failure could not be recorded"); }
            self.native_settings.record_refresh(&target, true, &runtime_key).await;
        }
        // Activation acquires profile_gate before waiting for its writer lease.
        // Release the discovery reader BEFORE waiting to reenter profile_gate.
        drop(target);
        // Even failures reenter without the pinned reader, so a newer Apply can
        // keep its successful cache rather than be invalidated by an old read.
        #[cfg(test)]
        let waiting = std::time::Instant::now();
        let gate = self.profile_gate.lock().await;
        #[cfg(test)]
        let (wait, held) = (waiting.elapsed(), std::time::Instant::now());
        let prepared = async {
            let (settings, current_revision) = self.core().settings()?;
            if current_revision != revision {
                return Err(Failure::conflict("native.refresh_changed", "Native environment settings changed while reading; refresh again."));
            }
            let target = self.native_target_from(&settings.omp, &profile).await?;
            let current = self.native_refresh_identity_from(&settings.omp, &target)?;
            if current != identity {
                return Err(Failure::conflict("native.refresh_changed", "The native runtime selection changed while reading; refresh again."));
            }
            Ok::<_, Failure>((target, current, observation.map_err(failed)?))
        }.await;
        #[cfg(test)]
        self.native_refresh_timings.lock().push((wait, held.elapsed()));
        drop(gate);
        // The pinned launcher excludes activation; the store checks its optimistic
        // epoch around SDK I/O. Neither the foreground gate nor state is needed here.
        let committed = async {
            let (target, current, observation) = prepared?;
            let snapshot = self.native_settings.commit_refresh(&target, observation).await;
            if let Err(error) = &snapshot && let Err(record) = self.native_settings.record_failure(&attempt, error).await {
                warn_limited("native.record_failure", &record, "native settings failure could not be recorded");
            }
            self.native_settings.record_refresh(&target, snapshot.is_err(), &runtime_key).await;
            let snapshot = snapshot.map_err(failed)?;
            if snapshot.sync.pending_profiles.contains(&profile) {
                warn_limited("native.pending", "pending", "native settings retain pending work or observed drift; inspect per-key application diagnostics");
            }
            *self.native_refresh_identity.lock() = Some(current);
            self.native_refresh_epoch.fetch_add(1, Ordering::Relaxed);
            Ok(Some(snapshot))
        }.await;
        if committed.is_err() && self.native_refresh_epoch.load(Ordering::Relaxed) == successful_epoch {
            *self.native_refresh_identity.lock() = None;
        }
        // Do not reacquire profile_gate with a pinned activation reader: activation
        // may already own it while waiting for this reader to finish.
        committed
    }
    async fn native_settings_read(self: &Arc<Self>, profile: &str) -> Result<Response> {
        let cached = {
            let _gate = self.profile_gate.lock().await;
            let target = self.native_target(profile).await?;
            let (identity, _) = self.native_refresh_identity(&target)?;
            let matching = self.native_refresh_identity.lock().as_ref() == Some(&identity);
            if matching { self.native_settings.cached_snapshot(&target).await.map_err(failed)? } else { None }
        };
        if let Some(snapshot) = cached {
            // Skip a redundant request while discovery is already in flight.
            // Move the acquired gate into the worker so cancellation releases it.
            if let Ok(refresh) = self.native_refresh_gate.clone().try_lock_owned() {
                let runtime = self.clone();
                let profile = profile.to_owned();
                tokio::spawn(async move {
                    if let Err(error) = runtime.refresh_native_settings_locked(Some(&profile), RefreshMode::Interactive, refresh).await {
                        warn_limited("native.read_refresh", &error.to_string(), "native settings refresh failed");
                    }
                });
            }
            return Ok(Response::Settings(snapshot));
        }
        self.refresh_native_settings(profile, false).await.map(Response::Settings)
    }
    pub(crate) async fn native_control(self: &Arc<Self>, profile: &str, request: Request) -> Result<Response> {
        {
            let _gate = self.profile_gate.lock().await;
            let active = self.core().settings()?.0.omp.default_profile;
            self.native_settings.set_active_environment(&active).await;
            if active != profile {
                return Err(Failure::conflict("native.environment_locked", "Native management targets the active Oh My Pi environment only."));
            }
        }
        if let Request::Workflow { workflow, .. } = &request
            && let Some(message) = crate::native_workflows::removed_workflow_message(workflow)
        {
            return Err(Failure::other(
                ui::ErrorClass::Capability,
                "workflow.removed",
                message,
            ));
        }
        if let Request::Workflow { workflow, .. } = &request
            && crate::native_workflows::moved_workflow(workflow)
        {
            return Err(gateway_moved());
        }
        if let Request::Workflow { workflow, parameters, confirmed } = &request {
            if workflow == "skills.operations" {
                if !parameters.is_empty() { return Err(Failure::input("skills.parameters", "Skill operation status takes no parameters.")); }
                return Ok(Response::Workflow(self.native_settings.skill_operations(profile).await));
            }
            if crate::native_workflows::skill_mutation(workflow) {
                crate::native_workflows::validate_skill_operation(workflow, parameters, *confirmed).map_err(failed)?;
                let settings = self.queue_core(|core| core.settings()).await?.0;
                managed_profile(&settings.omp, profile)?;
                if self.bundled_skill_removal(profile, workflow, parameters).await.map_err(failed)? {
                    return Err(Failure::input("skills.bundled", crate::bundled_skills::NOT_DELETABLE));
                }
                if workflow == "skills.upload.finish" {
                    let managed = self.omp_setup.managed.clone();
                    let profile = profile.to_owned();
                    let root = tokio::task::spawn_blocking(move || managed.profile_paths(&profile).map(|paths| paths.config_root.join("skill-uploads"))).await.map_err(|_| failed("Skill upload validation worker stopped".into()))?.map_err(failed)?;
                    let id = parameters.get("upload_id").and_then(serde_json::Value::as_str).ok_or_else(|| failed("Missing skill upload identity".into()))?;
                    crate::skill_install::validate_staged(&root, id.into()).await.map_err(failed)?;
                }
                let accepted = self.native_settings.accept_skill_operation(profile, workflow, parameters.clone()).await.map_err(failed)?;
                self.materialize_native_settings(profile);
                return Ok(Response::Workflow(accepted));
            }
        }
        if let Request::Workflow { workflow, parameters, confirmed } = &request
            && workflow.starts_with("onboarding.")
        {
            let runtime = self.clone();
            let profile = profile.to_owned();
            let workflow = workflow.clone();
            let parameters = parameters.clone();
            let confirmed = *confirmed;
            return tokio::spawn(async move {
                runtime.onboarding_control(&profile, &workflow, &parameters, confirmed).await.map(Response::Workflow)
            }).await.map_err(|_| failed("Environment preparation worker stopped. Retry setup; existing configuration is unchanged.".into()))?;
        }
        match request {
            Request::SyncStatus => return Ok(Response::Sync(self.native_settings.status().await)),
            Request::ContentStatus => {
                if let Ok((paths, package, launcher)) = self.omp_setup.managed.snapshot_launcher(profile, self.launcher.clone(), Vec::new(), true).await
                    && let Ok(sdk) = NativeSdk::new(launcher, package, paths.config_root.clone())
                    && let Ok(resources) = NativeResourceStore::new(NativeResourceRoots { agent: paths.agent_dir, config: paths.config_root.clone(), data: paths.config_root }, Arc::new(sdk))
                {
                    return Ok(Response::Workflow(self.native_settings.content_status_with_resources(profile, &resources).await.map_err(failed)?));
                }
                return Ok(Response::Workflow(self.native_settings.content_status(profile).await.map_err(failed)?));
            }
            Request::SyncAuthorize { instance_id, group_id, confirmed } => {
                if !confirmed { return Err(Failure::input("sync.confirm", "Confirm settings-sync authorization.")); }
                // The grant binds the identity obtained over the authenticated peer
                // transport, so it cannot be recorded before this round trip. Bound
                // it; no lock is held while waiting.
                let identity = tokio::time::timeout(SYNC_IDENTITY_TIMEOUT, async {
                    let connection = self.native_peer(&instance_id).await?;
                    let result = connection.call(ui::UiCommand::OmpSyncIdentity, None).await;
                    connection.shutdown().await;
                    let ui::UiCommandResult::OmpSyncIdentity(value) = result.map_err(|e| failed(e.message))? else { return Err(failed("Peer does not support settings-sync identity.".into())); };
                    serde_json::from_value(value).map_err(|_| failed("Invalid authenticated sync identity.".into()))
                }).await.map_err(|_| failed("The paired server did not answer the settings-sync identity request in time. Check that it is online and retry.".into()))??;
                let _gate = self.profile_gate.lock().await;
                active_profile(&self.core().settings()?.0.omp, profile)?;
                return Ok(Response::Sync(self.native_settings.authorize(instance_id.clone(), identity, group_id, instance_id, true).await.map_err(failed)?));
            }
            Request::SyncRevoke { instance_id } => {
                let _gate = self.profile_gate.lock().await;
                active_profile(&self.core().settings()?.0.omp, profile)?;
                let status = self.native_settings.revoke(&instance_id).await.map_err(failed)?;
                return Ok(Response::Sync(status));
            }
            _ => {}
        }
        let runtime = self.clone();
        let profile = profile.to_owned();
        // Secret-bearing requests avoid RPC receipts; admitted persistent work still finishes.
        tokio::spawn(async move { runtime.native_control_admitted(&profile, request).await })
            .await.map_err(|_| failed("Native management worker stopped.".into()))?
    }
    async fn native_control_admitted(self: &Arc<Self>, profile: &str, request: Request) -> Result<Response> {
        if matches!(request, Request::Settings) {
            return self.native_settings_read(profile).await;
        }
        let _profile = self.profile_gate.lock().await;
        match request {
            Request::Settings => unreachable!("settings reads use the off-gate refresh orchestrator"),
            Request::Apply { scope, changes, expected, trust } => {
                if !trust && changes.iter().any(|change| match change {
                    ui::NativeSettingChange::Set { key, value } => crate::native_schema::executable_setting(key, value),
                    ui::NativeSettingChange::Inherit { key } | ui::NativeSettingChange::Default { key } => crate::native_schema::executable_setting(key, &serde_json::Value::Null),
                }) {
                    return Err(Failure::input("native.trust", "Confirm executable configuration trust on the execution machine before saving."));
                }
                let target = self.native_target(profile).await?;
                drop(_profile);
                let result = self.native_settings.apply_accepted(&target, scope, changes, &expected).await.map_err(failed)?;
                *self.native_refresh_identity.lock() = Some(self.native_refresh_identity(&target)?.0);
                self.native_refresh_epoch.fetch_add(1, Ordering::Relaxed);
                self.model_catalogs.lock().clear();
                drop(target);
                self.materialize_native_settings(profile);
                Ok(Response::Settings(result))
            }
            Request::SyncResolve { change } => {
                let target = self.native_target(profile).await?;
                drop(_profile);
                let result = self.native_settings.resolve_accepted(&target, change).await.map_err(failed)?;
                *self.native_refresh_identity.lock() = Some(self.native_refresh_identity(&target)?.0);
                self.native_refresh_epoch.fetch_add(1, Ordering::Relaxed);
                drop(target);
                self.materialize_native_settings(profile);
                Ok(Response::Settings(result))
            }
            request => {
                // Snapshot admission and a pinned launcher under the gate, then release
                // it before SDK children run. The pinned activation lease keeps the state
                // root fixed; a profile switch during the request is reported afterwards.
                let settings = self.core().settings()?.0;
                managed_profile(&settings.omp, profile)?;
                self.native_settings.set_active_environment(profile).await;
                let (paths, package, sdk_launcher, native_launcher) = self.omp_setup.managed.snapshot_launchers(profile, self.launcher.clone(), Vec::new()).await.map_err(failed)?;
                let selected = self.omp_setup.managed.selection().map_err(failed)?;
                drop(_profile);
                let sdk = Arc::new(NativeSdk::new(sdk_launcher, package, paths.config_root.clone()).map_err(failed)?);
                let store = NativeResourceStore::new(NativeResourceRoots { agent: paths.agent_dir, config: paths.config_root.clone(), data: paths.config_root.clone() }, sdk.clone()).map_err(failed)?;
                let result = match request {
                    Request::RuntimePaths => {
                        let mut data = sdk.runtime_paths().await.map_err(failed)?;
                        let fields = data.as_object_mut().ok_or_else(|| failed("Invalid native runtime path response.".into()))?;
                        fields.insert("binary".into(), serde_json::to_value(self.omp_setup.managed.binary_path(&selected.binary)).map_err(|_| failed("Invalid private executable path.".into()))?);
                        fields.insert("state_generation".into(), selected.state_generation.into());
                        Ok(Response::Workflow(data))
                    }
                    Request::Resources { kind } => Ok(Response::Resources(store.inventory(kind).await.map_err(failed)?)),
                    Request::ReadResource { kind, path } => Ok(Response::Resource(store.read(kind, &path).await.map_err(failed)?)),
                    Request::WriteResource { kind, path, content, expected, trust } => Ok(Response::Resource(store.write(kind, &path, &content, expected.as_deref(), trust).await.map_err(failed)?)),
                    Request::RemoveResource { kind, path, expected, confirmed } => { store.remove(kind, &path, &expected, confirmed).await.map_err(failed)?; Ok(Response::Done) }
                    Request::ContentPublish { kind, path, expected, confirmed } => {
                        if !confirmed { return Err(Failure::input("sync.confirm", "Confirm publishing this authored resource to authorized settings members.")); }
                        let resource = store.read(kind.clone(), &path).await.map_err(failed)?;
                        if expected.as_deref() != Some(resource.revision.as_str()) { return Err(Failure::conflict("resource.changed", "The authored resource changed; reload before publishing.")); }
                        let content = resource.content.ok_or_else(|| Failure::input("sync.protected", "Protected native content cannot synchronize."))?;
                        store.validate_portable(&kind, &path, &content).await.map_err(failed)?;
                        Ok(Response::Workflow(self.native_settings.content_publish(profile, kind, path, content, &resource.revision).await.map_err(failed)?))
                    }
                    Request::ContentAccept { kind, path, author, sequence, expected, confirmed } => Ok(Response::Workflow(self.native_settings.content_accept(profile, &store, kind, path, &author, sequence, expected.as_deref(), confirmed).await.map_err(failed)?)),
                    Request::ContentResolve { kind, path, author, sequence, confirmed } => Ok(Response::Workflow(self.native_settings.content_resolve(profile, kind, path, author, sequence, confirmed).await.map_err(failed)?)),
                    Request::ContentRemove { kind, path, confirmed } => Ok(Response::Workflow(self.native_settings.content_remove(profile, kind, path, confirmed).await.map_err(failed)?)),
                    Request::Workflow { workflow, parameters, confirmed } => {
                        let mut data = NativeWorkflows::new(native_launcher, sdk, paths.config_root).execute(&workflow, &parameters, confirmed).await
                            .map_err(|message| if message == crate::native_workflows::GATEWAY_MOVED { gateway_moved() } else { failed(message) })?;
                        if workflow == "skills.list" { data["operations"] = self.native_settings.skill_operations(profile).await["operations"].clone(); }
                        Ok(Response::Workflow(data))
                    }
                    _ => Err(Failure::input("native.request", "Invalid native management request.")),
                };
                if self.core().settings()?.0.omp.default_profile != profile {
                    return Err(Failure::conflict("native.environment_changed", "The active Oh My Pi environment changed during this request; its result applies to the previous environment. Reload before retrying."));
                }
                result
            }
        }
    }
    async fn native_peer(&self, instance_id: &str) -> Result<noli_client::ServerConnection> {
        let client = self.native_mesh.lock().clone().ok_or_else(|| failed("Mesh helper is not available.".into()))?;
        let status = client.status().await.map_err(|e| failed(e.to_string()))?;
        let peer = status.servers.iter().find(|p| p.instance_id == instance_id).ok_or_else(|| Failure::input("sync.pair_required", "Pair with this server before requesting settings-sync authorization."))?;
        let machine = noli_client::Machine { id: instance_id.into(), label: peer.name.clone(), name_override: None, hostname: None, transport: noli_client::TransportSpec::Mesh { instance_id: instance_id.into() } };
        let opts = noli_client::ConnectOptions::new(noli_wire::ClientInfo { name: "Noli settings replication".into(), version: crate::SERVER_VERSION.into(), device: self.identity().server_id.clone(), kind: None });
        Ok(noli_client::ServerConnection::start(machine, Arc::new(noli_client::MeshTunnel::new(client, instance_id.into())), opts))
    }
    pub(crate) async fn native_sync_receive(self: &Arc<Self>, peer: &str, mut payload: serde_json::Value) -> Result<()> {
        let refresh = {
            let _profile = self.profile_gate.lock().await;
            let settings = serde_json::from_value(payload.get_mut("settings").map(serde_json::Value::take).ok_or_else(|| Failure::input("sync.envelope", "Missing settings-sync envelope."))?).map_err(|_| Failure::input("sync.envelope", "Invalid settings-sync envelope."))?;
            let content = serde_json::from_value(payload.get_mut("content").map(serde_json::Value::take).ok_or_else(|| Failure::input("sync.envelope", "Missing authored-content sync envelope."))?).map_err(|_| Failure::input("sync.envelope", "Invalid authored-content sync envelope."))?;
            let active = self.core().settings()?.0.omp.default_profile;
            self.native_settings.set_active_environment(&active).await;
            let mut profiles = self.native_settings.merge_from(peer, settings).await.map_err(failed)?;
            self.native_settings.merge_content_from(peer, content).await.map_err(failed)?;
            profiles.extend(self.native_settings.status().await.pending_profiles);
            profiles.iter().any(|profile| profile == &active || profile == crate::native_settings::ACTIVE_SYNC_SCOPE).then_some(active)
        };
        // Duplicate receipt must also repair a previously interrupted projection.
        // Noli preferences never wait for SDK discovery or native materialization.
        if self.native_settings.preferences_pending().await { self.reconcile_preferences().await?; }
        if refresh.is_some()
            && let Err(error) = self.refresh_native_settings_background().await {
            warn_limited("native.receive_refresh", &error.to_string(), "received native settings remain pending after refresh failure");
        }
        Ok(())
    }

    pub(crate) async fn native_sync_exchange(self: &Arc<Self>, peer: &str, payload: serde_json::Value) -> Result<serde_json::Value> {
        // Each request advertises the capability only after a successful probe.
        // Legacy callers omit it and must never receive a partial signed journal.
        let machine_icons = payload.get("machine_icon_preferences").and_then(serde_json::Value::as_u64) == Some(1);
        if !self.native_settings.peer_capabilities_supported(peer, machine_icons).await.map_err(failed)? {
            self.native_settings.mark_unsupported(peer).await.map_err(failed)?;
            return Err(Failure::other(ui::ErrorClass::Capability, "sync.unsupported", "This peer does not support fleet machine icons; native changes remain queued."));
        }
        self.native_sync_receive(peer, payload).await?;
        // Encoding rechecks the current explicit peer grant after off-gate discovery.
        let _profile = self.profile_gate.lock().await;
        let Some(settings) = self.native_settings.encode_for_capabilities(peer, machine_icons).await.map_err(failed)? else {
            self.native_settings.mark_unsupported(peer).await.map_err(failed)?;
            return Err(Failure::other(ui::ErrorClass::Capability, "sync.unsupported", "This peer does not support fleet machine icons; native changes remain queued."));
        };
        Ok(serde_json::json!({"settings": settings, "content": self.native_settings.encode_content_for(peer).await.map_err(failed)?}))
    }
    pub(crate) fn start_native_mesh(self: &Arc<Self>, client: noli_mesh::MeshClient) {
        *self.native_mesh.lock() = Some(client);
        // Only observe SDK drift here. Native network exchange uses the retained
        // Gateway watch connection and durable store revision notifications.
        let runtime = self.clone();
        tokio::spawn(async move {
            loop {
                if runtime.omp_setup.shutdown.is_cancelled() { break; }
                if let Err(error) = runtime.refresh_native_settings_background().await {
                    warn_limited("native.periodic_refresh", &error.to_string(), "periodic native settings refresh failed");
                }
                tokio::select! { _ = runtime.omp_setup.shutdown.cancelled() => break, _ = tokio::time::sleep(Duration::from_secs(10)) => {} }
            }
        });
    }
    /// Whether a skill operation would delete a bundled skill; a bounded local directory check.
    async fn bundled_skill_removal(&self, profile: &str, workflow: &str, parameters: &BTreeMap<String, serde_json::Value>) -> std::result::Result<bool, String> {
        let Some(id) = parameters.get("id").and_then(serde_json::Value::as_str).filter(|_| workflow == "skills.remove") else { return Ok(false); };
        let (managed, profile, id) = (self.omp_setup.managed.clone(), profile.to_owned(), id.to_owned());
        tokio::task::spawn_blocking(move || managed.profile_paths(&profile).map(|paths| crate::bundled_skills::is_bundled_skill_id(&paths.agent_dir, &id)))
            .await.map_err(|_| "Skill removal validation worker stopped".to_owned())?
    }
    /// Skills effects use the native store's durable writer and this same
    /// acceptance/materialization path. A nonblocking actor reservation orders
    /// effects without retaining a mutex across DNS, extraction or SDK children.
    async fn materialize_skill_operations(self: &Arc<Self>) {
        loop {
            if self.native_settings.skill_executor.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() { return; }
            struct Reservation<'a>(&'a std::sync::atomic::AtomicBool);
            impl Drop for Reservation<'_> { fn drop(&mut self) { self.0.store(false, Ordering::Release); } }
            let reservation = Reservation(&self.native_settings.skill_executor);
            loop {
                let next = match self.native_settings.next_skill_operation().await {
                    Ok(next) => next,
                    Err(error) => { warn_limited("skills.pending", &error, "accepted skill operation could not be read"); return; }
                };
                let Some((profile, operation)) = next else { break; };
                let result = async {
                    // Defense in depth for operations accepted before a bundled generation appeared.
                    if self.bundled_skill_removal(&profile, &operation.workflow, &operation.parameters).await? { return Err(crate::bundled_skills::NOT_DELETABLE.to_owned()); }
                    let target = self.native_target(&profile).await.map_err(|error| error.to_string())?;
                    let sdk = Arc::new(NativeSdk::new(target.launcher.clone(), target.sdk_root.clone(), target.cwd.clone())?);
                    NativeWorkflows::new(target.launcher.clone(), sdk, target.cwd.clone()).execute(&operation.workflow, &operation.parameters, true).await
                }.await;
                if let Err(error) = self.native_settings.finish_skill_operation(&profile, &operation.id, result.err()).await {
                    warn_limited("skills.finish", &error, "accepted skill operation outcome could not be recorded");
                    return;
                }
            }
            drop(reservation);
            // Close the enqueue-versus-drain race. A later acceptance either
            // observes this reservation or starts its own materializer.
            if !self.native_settings.has_pending_skill_operations().await { return; }
        }
    }
    /// Materializes accepted desired state after the reply. Failures stay on the
    /// keys (status and error) and publish through the store's change notification.
    fn materialize_native_settings(self: &Arc<Self>, profile: &str) {
        let runtime = self.clone();
        let profile = profile.to_owned();
        tokio::spawn(async move {
            runtime.materialize_skill_operations().await;
            if let Err(error) = runtime.refresh_native_settings(&profile, false).await {
                warn_limited("native.materialize", &error.to_string(), "accepted native settings remain pending after materialization failure");
            }
        });
    }
}
