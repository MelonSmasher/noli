//! `noli-server`: one machine's Noli state and agents, served over
//! `noli-wire`.
//!
//! The server owns this machine's projects, threads, journal, settings
//! (credentials in its secret store), forge detection, the auto-settle
//! reactor, clones, Git and its OMP agents, and keeps working with no client
//! connected. Clients reach it through a [`listener::Listener`] (its Unix
//! socket now) and authenticate with [`auth::Authenticator`].
// Send checks over async HTTP client state (wreq/HTTP-2) in credential and
// fleet paths can exceed the default trait-solver depth of 128.
#![recursion_limit = "256"]

pub mod auth;
mod auto_model;
mod background;
#[cfg(test)]
mod background_tests;
mod bridge_updates;
mod commands;
mod commit_format;
mod context_resources;
mod diagnostics;
#[cfg(windows)]
pub mod elevation;
mod host_runner;
mod git_actions;
mod forge_identity;
mod forge_auto_connect;
mod forge_ci;
mod native_cutover;
pub mod forge_accounts;
mod forge_auth;
mod forge_github_auth;
mod forge_gitlab_auth;
mod forge_login;
pub mod gateway;
mod hub;
pub mod instance;
pub mod listener;
pub mod mesh;
mod mesh_comparison;
mod mesh_presence;
mod model_catalog;
mod claude_models;
mod managed_omp;
mod provider_cli_updates;
mod bundled_agents;
mod bundled_skills;
pub(crate) mod skill_install;
pub mod omp_cleanup;
mod onboarding;
pub mod native_settings;
mod noli_preferences;
pub mod native_schema;
pub mod native_sync;
pub mod native_resources;
pub mod native_workflows;
mod native_control;
pub mod native_content;
#[cfg(test)]
mod native_settings_profile;
#[cfg(test)]
mod native_control_tests;
#[cfg(test)]
mod runtime_metadata_profile;
// Unix only: symbolic link and FIFO fixtures.
#[cfg(all(test, unix))]
mod bridge_cache_tests;
mod omp_setup;
pub mod paths;
mod project_icons;
mod reactor;
mod release_http;
mod rpc;
pub mod runtime;
pub mod secrets;
#[cfg(test)]
mod tls_fixture;
mod server_info;
mod settings;
mod sources;
#[cfg(windows)]
pub mod stop_request;
mod storage;
mod task_dispatcher;
mod task_schedules;
mod shell_integration;
mod terminal;
mod temporary_workspace;
#[cfg(test)]
mod test_support;
mod titles;
mod workspace;
mod worktrees;

use std::path::PathBuf;
use std::sync::Arc;

use noli_core::Core;
use noli_ui_api::SecretStoreKind;
use noli_wire::{AuthDescriptor, Limits, ServerDescriptor};
use tokio_util::sync::CancellationToken;

use crate::auth::{Authenticator, NoTokens};
use crate::hub::Hub;
use crate::instance::InstanceLock;
use crate::listener::UnixSocketListener;
use crate::paths::ServerPaths;
use crate::runtime::{AgentFactory, Runtime, RuntimeConfig, ServerIdentity};

pub use rpc::JOURNAL_RETENTION_DAYS;

pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// How to run a server.
pub struct Config {
    pub paths: ServerPaths,
    pub secret_store: SecretStoreKind,
    pub limits: Limits,
    /// Replaces OMP with another agent (tests).
    pub agent: Option<AgentFactory>,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("paths", &self.paths)
            .field("secret_store", &self.secret_store)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Locked(#[from] instance::LockError),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("the database could not be opened: {0}")]
    Core(#[from] noli_core::CoreError),
    #[error("{0}")]
    Secrets(#[from] secrets::SecretError),
    #[error("{0}")]
    Runtime(String),
}

/// A started server.
#[derive(Debug)]
pub struct Running {
    pub socket: PathBuf,
    pub server_id: String,
    shutdown: CancellationToken,
    done: tokio::task::JoinHandle<std::io::Result<bool>>,
    #[cfg(feature = "snapshot-profile")]
    profile_runtime: Arc<Runtime>,
}

impl Running {
    /// The running server's runtime for isolated opt-in snapshot measurements.
    #[cfg(feature = "snapshot-profile")]
    pub fn profile_runtime(&self) -> &Arc<Runtime> { &self.profile_runtime }

    /// Begins shutting down: connections are told and closed, agents stop.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }

    /// Waits until the server has stopped (after [`Running::shutdown`]).
    pub async fn wait(self) -> std::io::Result<()> {
        self.wait_for_drain().await.map(drop)
    }

    /// Waits for shutdown, returning whether the runtime drained cleanly.
    pub async fn wait_for_drain(self) -> std::io::Result<bool> {
        self.done
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?
    }
}

/// Starts a server and returns once its socket accepts connections.
pub async fn start(config: Config) -> Result<Running, StartError> {
    start_inner(config, None).await
}

/// Uses a qualification launcher beneath the normal managed-profile wrapper.
/// The launcher changes process instrumentation, not profile or caller authority.
#[cfg(feature = "snapshot-profile")]
pub async fn start_profile_with_launcher(
    config: Config,
    launcher: Arc<dyn noli_adapter_omp::Launcher>,
) -> Result<Running, StartError> {
    start_inner(config, Some(launcher)).await
}

async fn start_inner(
    config: Config,
    qualification_launcher: Option<Arc<dyn noli_adapter_omp::Launcher>>,
) -> Result<Running, StartError> {
    let paths = config.paths;
    paths.create()?;
    // An app quit leaves its server shutting down while the app relaunches.
    let lock_paths = paths.clone();
    let (lock, startup) = tokio::task::spawn_blocking(move || {
        let (lock, mut startup) = InstanceLock::acquire_for_startup(&lock_paths, instance::PREVIOUS_SERVER_WAIT)?;
        // Stale receipts never authorize later launches, and only the new
        // lock holder may clear one: a contender might see a live receipt.
        let _ = std::fs::remove_file(lock_paths.dir.join("server.drain"));
        // Migrations can outlast the owning client's socket deadline on large databases.
        let phase = if Core::needs_migration(&lock_paths.database()) || noli_gateway::ledger::store::GatewayStore::needs_migration(&lock_paths.data) {
            instance::StartupPhase::UpgradingDatabase
        } else {
            instance::StartupPhase::Starting
        };
        startup.report(phase);
        Ok::<_, instance::LockError>((lock, startup))
    })
    .await
    .map_err(|e| StartError::Runtime(e.to_string()))??;
    let server_id = paths::server_id(&paths)?;
    let started_ms = rpc::now_ms();

    let core = Arc::new(Core::open(&paths.database())?);
    let icon_projects = core.list_projects()?;
    let icon_data = paths.data.clone();
    let _ = tokio::task::spawn_blocking(move || project_icons::cleanup(&icon_data, &icon_projects)).await;
    // Before anything writes, so streams see every change.
    let hub = Hub::install(&core)?;
    rpc::finish_interrupted(&core);

    let secrets: Arc<dyn secrets::SecretStore> = {
        let kind = config.secret_store;
        let file = paths.secrets();
        Arc::from(
            tokio::task::spawn_blocking(move || secrets::open(kind, file))
                .await
                .map_err(|e| StartError::Runtime(e.to_string()))??,
        )
    };
    tracing::info!(location = %secrets.info().location, "secret store");

    let host = noli_host::Host::local();
    let login_path = match host.login_path().await {
        Ok(path) => Some(path),
        Err(e) => {
            tracing::warn!(error = %e, "the login PATH could not be captured; using the server's");
            None
        }
    };
    let launcher: Arc<dyn noli_adapter_omp::Launcher> = qualification_launcher.unwrap_or_else(|| {
        Arc::new(noli_adapter_omp::LocalLauncher {
            binary: None,
            path: login_path.clone(),
        })
    });
    let live_hub = hub.clone();
    let runtime_config = RuntimeConfig {
        identity: ServerIdentity {
            server_id: server_id.clone(),
            server_version: SERVER_VERSION.into(),
            started_ms,
        },
        data_dir: paths.data.clone(),
        host,
        launcher,
        omp_path: login_path,
        secrets,
        live: Arc::new(move |thread, event| live_hub.publish_live(thread, event)),
    };
    // Runtime startup owns database recovery, credential warmup and immutable
    // Anthropic PEM loading/TLS construction. None belongs on async workers.
    let runtime_core = core.clone();
    let runtime = tokio::task::spawn_blocking(move || match config.agent {
        Some(factory) => Runtime::with_factory(runtime_core, runtime_config, factory),
        None => Runtime::new(runtime_core, runtime_config),
    })
    .await
    .map_err(|e| StartError::Runtime(e.to_string()))?
    .map_err(|e| StartError::Runtime(e.to_string()))?;
    runtime.set_storage_logs_dir(paths.logs());
    runtime.start();
    runtime.start_native_mesh(noli_mesh::MeshClient::new(mesh::control_path(&paths)));
    // After the replica starts: publishes the project catalog once, then on change.
    gateway::project_metadata::start(&runtime, hub.clone());

    let auth = Authenticator::for_current_user(Arc::new(NoTokens))?;
    let descriptor = descriptor(&server_id, &auth);
    let shutdown = CancellationToken::new();
    let shared = Arc::new(rpc::Shared {
        runtime: runtime.clone(),
        core: core.clone(),
        hub,
        sessions: rpc::Sessions::new(auth.tokens().clone()),
        auth,
        inflight: Arc::default(),
        descriptor,
        limits: config.limits,
        shutdown: shutdown.clone(),
    });
    let listener = UnixSocketListener::bind(&paths.socket())?;
    drop(startup);
    let recovery_runtime = runtime.clone();
    let recovery_cancel = shutdown.clone();
    let mutation_recovery = tokio::spawn(async move {
        if let Err(error) = recovery_runtime.resume_forge_mutations(&recovery_cancel).await {
            tracing::warn!(%error, "forge operation reconciliation could not finish");
        }
    });
    let reference_task = match UnixSocketListener::bind(&runtime::context_references::ingress_path(&paths)) {
        Ok(listener) => Some(tokio::spawn(runtime::context_references::serve_ingress(listener, runtime.clone(), shutdown.clone()))),
        Err(_) => {
            tracing::warn!("scoped reference ingress unavailable; local references continue");
            None
        }
    };
    // Networking is optional; it must never prevent local projects from opening.
    let mesh_tasks = match mesh::MeshListener::bind(&paths) {
        Ok(mesh_listener) => {
            let helper = tokio::spawn(mesh::supervise(paths.clone(), shutdown.clone()));
            let mesh_shared = shared.clone();
            let server = tokio::spawn(async move { rpc::serve(mesh_listener, mesh_shared).await });
            Some((helper, server))
        }
        Err(error) => {
            tracing::warn!(%error, "mesh ingress unavailable; local operation continues");
            None
        }
    };
    tracing::info!(socket = %paths.socket().display(), server_id, "listening");
    // The first tick runs at once: startup is a sweep too.
    let expiry = tokio::spawn(rpc::maintain(
        core.clone(),
        u64::from(shared.limits.max_replay_items),
    ));
    let socket = paths.socket();
    #[cfg(feature = "snapshot-profile")]
    let profile_runtime = runtime.clone();
    let done = tokio::spawn(async move {
        let served = rpc::serve(listener, shared.clone()).await;
        shared.shutdown.cancel();
        let _ = mutation_recovery.await;
        if let Some(reference_task) = reference_task { let _ = reference_task.await; }
        mesh::remove_socket(&runtime::context_references::ingress_path(&paths));
        if let Some((helper, mesh_server)) = mesh_tasks {
            let mesh_served = mesh_server.await;
            let _ = helper.await;
            if let Ok(Err(error)) = mesh_served {
                tracing::warn!(%error, "mesh ingress stopped");
            }
            mesh::remove_socket(&mesh::ingress_path(&paths));
            mesh::remove_socket(&mesh::control_path(&paths));
        }
        expiry.abort();
        tracing::info!("stopping agents");
        let drained = runtime.shutdown().await;
        let _ = std::fs::remove_file(paths.socket());
        drop(lock);
        tracing::info!("stopped");
        served.map(|()| drained)
    });
    Ok(Running {
        socket,
        server_id,
        shutdown,
        done,
        #[cfg(feature = "snapshot-profile")]
        profile_runtime,
    })
}

fn descriptor(server_id: &str, auth: &Authenticator) -> ServerDescriptor {
    let hostname = noli_platform::host::hostname()
        .ok()
        .and_then(|h| h.into_string().ok())
        .unwrap_or_default();
    let label = hostname
        .split('.')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("noli-server")
        .to_owned();
    let os = match std::env::consts::OS {
        "macos" => "macos".to_owned(),
        other => other.to_owned(),
    };
    let arch = noli_platform::host::machine();
    ServerDescriptor {
        wire_versions: noli_wire::VersionRange::WIRE.versions(),
        server_version: SERVER_VERSION.into(),
        server_id: server_id.into(),
        label,
        hostname,
        os,
        arch,
        auth: AuthDescriptor {
            methods: auth.methods(),
        },
        ui_api_versions: noli_wire::VersionRange::UI_API.versions(),
        features: noli_wire::features::feature_names(),
    }
}
