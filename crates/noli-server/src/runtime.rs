//! Per-thread session supervision. OMP remains authoritative for native
//! history; the core records intents, the durable user message queue and
//! observations. The runtime serializes queue admission and process lifecycle.
//!
//! Durable changes reach clients through the core's journal; the runtime
//! never emits them itself. Live events go to [`RuntimeConfig::live`], and a
//! change of a thread's activity or live child counts (which only the runtime
//! knows) is journaled with [`Core::touch_thread`].

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use futures::{FutureExt, StreamExt};
use noli_adapter_omp::{Launcher, OmpAdapter, OmpConfig};
use noli_core::{
    AttentionReason, BindingId, BindingState, Claim, CommandId, Core, CoreError, DecidedEvent,
    NewOperation, ObservedEvent, OperationId, ThreadId, agent_error_text,
};
use noli_host::{Host, HostError};
use noli_protocol::{self as p, Agent, AgentEvent, Operation, OperationResult};
use noli_ui_api as ui;
use parking_lot::Mutex;
use tokio::sync::watch;

use crate::secrets::SecretStore;
use crate::workspace;

#[path = "runtime_native.rs"]
mod native_actions;
#[path = "message_queue.rs"]
mod message_queue;

#[path = "attachments.rs"]
mod attachments;
#[path = "forge_resources.rs"]
mod forge_resources;
#[path = "forge_reads.rs"]
pub(crate) mod forge_reads;
#[path = "forge_issues.rs"]
mod forge_issues;
#[path = "task_snapshots.rs"]
mod task_snapshots;
#[path = "task_saga.rs"]
mod task_saga;
#[path = "task_admission.rs"]
mod task_admission;
#[path = "task_watchers.rs"]
pub(crate) mod task_watchers;
#[path = "task_progress.rs"]
pub(crate) mod task_progress;
#[path = "task_coordination.rs"]
mod task_coordination;
#[path = "forge_boards.rs"]
mod forge_boards;
#[path = "forge_reviews.rs"]
mod forge_reviews;
#[path = "forge_issue_writes.rs"]
mod forge_issue_writes;
#[path = "forge_mutations.rs"]
mod forge_mutations;
#[path = "forge_read_grants.rs"]
mod forge_read_grants;
#[path = "forge_read_tools.rs"]
mod forge_read_tools;
#[path = "model_roles.rs"]
mod model_roles;
#[path = "forge_approvals.rs"]
pub(crate) mod forge_approvals;
#[path = "forge_write_producer.rs"]
mod forge_write_producer;
#[path = "forge_status.rs"]
pub(crate) mod forge_status;
#[path = "forge_write_tools.rs"]
mod forge_write_tools;
#[path = "forge_merge.rs"]
mod forge_merge;
#[path = "forge_ci_data.rs"]
mod forge_ci_data;
#[path = "forge_ci_actions.rs"]
pub(crate) mod forge_ci_actions;
#[path = "forge_ci_caches.rs"]
mod forge_ci_caches;
#[path = "forge_releases.rs"]
pub(crate) mod forge_releases;
#[path = "forge_variables.rs"]
mod forge_variables;
#[path = "forge_repository.rs"]
mod forge_repository;
#[path = "forge_attestations.rs"]
mod forge_attestations;
#[path = "forge_distribution.rs"]
pub(crate) mod forge_distribution;
#[path = "forge_proxy.rs"]
pub(crate) mod forge_proxy;
#[path = "context_references.rs"]
pub(crate) mod context_references;
#[path = "child_history.rs"]
mod child_history;

#[cfg(test)]
#[path = "../../noli-gateway/tests/support/catalog.rs"]
mod effort_catalog_fixture;

pub type Result<T, E = Failure> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error(transparent)]
    Agent(#[from] p::AgentError),
    #[error("{message}")]
    ForgeRateLimited { message: String, retry_after_ms: Option<u64> },
    #[error("{message}")]
    Other {
        class: ui::ErrorClass,
        code: &'static str,
        message: String,
    },
}

impl Failure {
    pub fn class(&self) -> ui::ErrorClass {
        match self {
            Self::Core(error) => error.class(),
            Self::Agent(error) => agent_error_class(error),
            Self::Other { class, .. } => *class,
            Self::ForgeRateLimited { .. } => ui::ErrorClass::Transport,
        }
    }
    pub fn other(class: ui::ErrorClass, code: &'static str, message: impl Into<String>) -> Self {
        Self::Other {
            class,
            code,
            message: message.into(),
        }
    }
    pub fn input(code: &'static str, message: impl Into<String>) -> Self {
        Self::other(ui::ErrorClass::Input, code, message)
    }
    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::other(ui::ErrorClass::Conflict, code, message)
    }
    pub fn internal(code: &'static str, message: impl Into<String>) -> Self {
        Self::other(ui::ErrorClass::Internal, code, message)
    }
    pub fn unavailable(code: &'static str) -> Self {
        Self::other(ui::ErrorClass::Unavailable, code, "The gateway service is not ready.")
    }
    pub(crate) fn workspace_io(e: std::io::Error) -> Self {
        Self::other(ui::ErrorClass::Workspace, "workspace_io", e.to_string())
    }
    pub fn to_ui(&self, correlation_id: &str) -> ui::UiError {
        let mut error = match self {
            Self::Core(e) => e.to_ui(correlation_id),
            Self::Agent(e) => {
                let (class, code) = match e {
                    p::AgentError::Child { code, .. } => (
                        if code == "capability_unavailable" {
                            ui::ErrorClass::Capability
                        } else {
                            ui::ErrorClass::Conflict
                        },
                        code.as_str(),
                    ),
                    p::AgentError::Input { .. } => (ui::ErrorClass::Input, "agent_input"),
                    p::AgentError::Capability { .. } => {
                        (ui::ErrorClass::Capability, "capability_unavailable")
                    }
                    p::AgentError::Conflict { .. } => (ui::ErrorClass::Conflict, "agent_conflict"),
                    p::AgentError::Agent { .. } => (ui::ErrorClass::Agent, "agent_failed"),
                    p::AgentError::Transport { .. } => {
                        (ui::ErrorClass::Transport, "transport_failed")
                    }
                    p::AgentError::Internal { .. } => (ui::ErrorClass::Internal, "adapter_failed"),
                };
                ui::UiError {
                    class,
                    code: code.into(),
                    message: agent_error_text(e),
                    correlation_id: correlation_id.into(),
                    retry: ui::Retry::Never,
                }
            }
            Self::Other {
                class,
                code,
                message,
            } => ui::UiError {
                class: *class,
                code: (*code).into(),
                message: message.clone(),
                correlation_id: correlation_id.into(),
                retry: ui::Retry::Never,
            },
            Self::ForgeRateLimited { message, retry_after_ms } => return ui::UiError {
                class: ui::ErrorClass::Transport, code: "forge_rate_limited".into(),
                message: message.clone(), correlation_id: correlation_id.into(),
                // No measured deadline is not a permanent failure. Admission
                // remains safe to retry; consumers keep their own backoff policy.
                retry: retry_after_ms.map_or(ui::Retry::Now, |ms| ui::Retry::After { ms }),
            },
        };
        error.retry = retry_for(error.class);
        error
    }
}

/// What a client may do about an error of `class`.
fn retry_for(class: ui::ErrorClass) -> ui::Retry {
    use ui::ErrorClass as C;
    match class {
        C::Transport | C::Unavailable => ui::Retry::After { ms: 1000 },
        C::Storage => ui::Retry::Now,
        C::Input
        | C::Conflict
        | C::Capability
        | C::Auth
        | C::Agent
        | C::Workspace
        | C::Internal
        | C::Cancelled => ui::Retry::Never,
    }
}

pub(crate) fn host_failure(error: HostError) -> Failure {
    match error {
        HostError::Failed(message) => {
            Failure::other(ui::ErrorClass::Workspace, "host_command_failed", message)
        }
        HostError::WorkingDirectory(message) => {
            Failure::other(ui::ErrorClass::Workspace, "working_directory_unavailable", message)
        }
    }
}

pub(crate) fn agent_error_class(error: &p::AgentError) -> ui::ErrorClass {
    use ui::ErrorClass as C;
    match error {
        p::AgentError::Child { code, .. } if code == "capability_unavailable" => C::Capability,
        p::AgentError::Child { .. } | p::AgentError::Conflict { .. } => C::Conflict,
        p::AgentError::Input { .. } => C::Input,
        p::AgentError::Capability { .. } => C::Capability,
        p::AgentError::Agent { .. } => C::Agent,
        p::AgentError::Transport { .. } => C::Transport,
        p::AgentError::Internal { .. } => C::Internal,
    }
}

/// Rate-limits repeated identical warnings: logged once per key and error,
/// then at most hourly until the error changes (PERFORMANCE.md §10).
#[derive(Debug, Default)]
pub(crate) struct WarnLimiter(Mutex<HashMap<String, (String, std::time::Instant)>>);

impl WarnLimiter {
    const REPEAT: Duration = Duration::from_secs(3600);

    pub(crate) fn allow(&self, key: &str, error: &str) -> bool {
        self.allow_at(key, error, std::time::Instant::now())
    }

    fn allow_at(&self, key: &str, error: &str, now: std::time::Instant) -> bool {
        let mut seen = self.0.lock();
        if seen.get(key).is_some_and(|(previous, at)| previous == error && now.duration_since(*at) < Self::REPEAT) {
            return false;
        }
        seen.insert(key.to_owned(), (error.to_owned(), now));
        true
    }

    /// Forgets `key` after recovery so the next failure is reported again.
    pub(crate) fn clear(&self, key: &str) {
        self.0.lock().remove(key);
    }
}

/// Upper bound of the persistence retry backoff for an unsaved agent event.
const EVENT_RETRY_MAX: Duration = Duration::from_secs(4);
/// Save attempts (about 16 s of backoff) before a process generation whose
/// history cannot be saved is stopped and its remaining history skipped.
const EVENT_RETRY_ATTEMPTS: u32 = 8;

/// Receives every live event of every thread.
pub type LiveSink = Arc<dyn Fn(&str, ui::LiveEvent) + Send + Sync>;
/// Builds a thread's agent. The launcher starts OMP on this machine; an
/// in-process agent may ignore it.
pub type AgentFactory = Arc<dyn Fn(Arc<dyn Launcher>) -> Arc<dyn Agent> + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerIdentity {
    pub server_id: String,
    pub server_version: String,
    /// Milliseconds since the Unix epoch.
    pub started_ms: i64,
}

pub struct RuntimeConfig {
    pub identity: ServerIdentity,
    /// Worktrees live in `data_dir/worktrees`.
    pub data_dir: PathBuf,
    pub host: Host,
    /// Starts OMP with the captured login `PATH`.
    pub launcher: Arc<dyn Launcher>,
    /// The captured login `PATH`, for probing OMP the way it is launched.
    pub omp_path: Option<OsString>,
    pub secrets: Arc<dyn SecretStore>,
    pub live: LiveSink,
}

impl std::fmt::Debug for RuntimeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeConfig")
            .field("identity", &self.identity)
            .field("data_dir", &self.data_dir)
            .finish_non_exhaustive()
    }
}

pub struct Runtime {
    core: Arc<Core>,
    identity: ServerIdentity,
    pub(crate) data_dir: PathBuf,
    pub(crate) host: Host,
    pub(crate) launcher: Arc<dyn Launcher>,
    pub(crate) omp_path: Option<OsString>,
    pub(crate) secrets: Arc<dyn SecretStore>,
    live_sink: LiveSink,
    factory: AgentFactory,
    sessions: Mutex<HashMap<String, Arc<Supervisor>>>,
    /// Atomic checkout reservations (by path), held from before dispatch
    /// through consumed native settlement and cancellation cleanup.
    checkouts: Mutex<HashMap<String, String>>,
    pub(crate) projects_gate: Arc<tokio::sync::Mutex<()>>,
    /// Bound expensive transcript reads/encoding across all connections.
    transcript_gate: Arc<tokio::sync::Semaphore>,
    pub(crate) git_observations: crate::git_actions::GitObservations,
    /// Background fetch, change-request and settling refresh.
    pub(crate) reactor: crate::reactor::Reactor,
    pub(crate) task_watchers: task_watchers::WatchService,
    pub(crate) clones: crate::sources::Clones,
    pub(crate) terminals: Arc<crate::terminal::Terminals>,
    /// Orders PTY registration with worktree cleanup's final owner read.
    pub(crate) terminal_gate: tokio::sync::Mutex<()>,
    /// The last machine probe; `None` until the first finishes.
    pub(crate) server_info: watch::Sender<Option<ui::ServerInfo>>,
    /// One probe at a time.
    pub(crate) probe_gate: tokio::sync::Mutex<()>,
    /// The machine's OMP models and roles; see `model_catalog.rs`.
    pub(crate) model_catalogs: Mutex<BTreeMap<String, ui::ModelCatalog>>,
    pub(crate) gateway: crate::gateway::GatewayService,
    pub diagnostics: Arc<noli_diagnostics::DiagnosticsLog>,
    /// Serializes launch identity/binding creation with provider edits.
    pub(crate) profile_gate: Arc<tokio::sync::Mutex<()>>,
    /// Refresh discovery never acquires this while holding `profile_gate`.
    pub(crate) native_refresh_gate: Arc<tokio::sync::Mutex<()>>,
    pub(crate) native_refresh_identity: Mutex<Option<crate::native_control::NativeRefreshIdentity>>,
    pub(crate) native_refresh_epoch: AtomicU64,
    #[cfg(test)]
    pub(crate) native_refresh_timings: Mutex<Vec<(Duration, Duration)>>,
    /// Progress-timer wakeups across all supervisor tasks (issue #43 probe).
    #[cfg(test)]
    pub(crate) progress_wakeups: AtomicU64,
    /// One catalog refresh at a time.
    pub(crate) catalog_gate: tokio::sync::Mutex<()>,
    pub(crate) omp_setup: crate::omp_setup::Setup,
    pub(crate) native_settings: Arc<crate::native_settings::NativeSettingsStore>,
    forge_accounts: Arc<crate::forge_accounts::ForgeAccounts>,
    snapshot_refreshes: noli_core::ThreadQueues,
    pub(crate) forge_logins: Arc<crate::forge_login::ForgeLoginBroker>,
    pub(crate) release_storage: Arc<noli_forge::release_storage::ReleaseStorage>,
    release_handovers: forge_releases::ReleaseHandovers,
    pub(crate) ci_data_cache: Arc<noli_forge::artifact_cache::CiDataCache>,
    pub(crate) native_mesh: Mutex<Option<noli_mesh::MeshClient>>,
    /// What authenticated Mesh connections showed of each controller (noli#325).
    pub(crate) mesh_presence: Arc<crate::mesh_presence::MeshPresence>,
    pub(crate) reference_reads: Mutex<HashMap<String, Vec<tokio_util::sync::CancellationToken>>>,
    pub(crate) forge_proxy: forge_proxy::ForgeProxyState,
    /// Bumped by every forge approval publication. Blocked native proposals wait on it.
    pub(crate) forge_approval_changes: tokio::sync::watch::Sender<u64>,
    /// Operations whose still-blocked native proposal call owns post-approval dispatch.
    pub(crate) forge_write_waiters: Mutex<std::collections::HashSet<String>>,
    /// Policy-approved local tag writes, by thread, sent once the proposing turn is idle.
    pub(crate) deferred_forge_writes: Mutex<HashMap<String, Vec<String>>>,
    reference_transfers: Mutex<HashMap<(String,String), context_references::ReadTransfer>>,
    self_weak: std::sync::Weak<Runtime>,
    #[cfg(any(test, feature = "snapshot-profile"))]
    forge_mutation_capture: Mutex<Option<forge_mutations::ProfileCaptureState>>,
    #[cfg(test)]
    reference_read_gate: Mutex<Option<Arc<context_references::ReadGate>>>,
    pub(crate) storage_cleanup: crate::worktrees::CleanupWorker,
    pub(crate) task_dispatcher: crate::task_dispatcher::DispatcherWorker,
    pub(crate) storage_logs_dir: Mutex<Option<PathBuf>>,
    pub(crate) schedules: crate::task_schedules::ScheduleWorker,
    /// Repeated identical warnings from recurring paths (PERFORMANCE.md §10).
    pub(crate) warnings: WarnLimiter,
    /// Holds commit-message generation in tests so lock freedom can be observed.
    #[cfg(test)]
    pub(crate) commit_message_gate: Mutex<Option<Arc<(tokio::sync::Notify, tokio::sync::Semaphore)>>>,
    /// Holds commit generation between identity capture and diff generation.
    #[cfg(test)]
    pub(crate) commit_snapshot_gate: Mutex<Option<Arc<(tokio::sync::Notify, tokio::sync::Semaphore)>>>,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("identity", &self.identity)
            .field("data_dir", &self.data_dir)
            .finish_non_exhaustive()
    }
}

fn validate_thinking(level: &str) -> Result<()> {
    if matches!(
        level,
        "auto" | "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
    ) {
        Ok(())
    } else {
        Err(Failure::input(
            "settings.invalid",
            "Choose a supported thinking level.",
        ))
    }
}

pub(crate) fn normalized_thinking(catalog: &ui::ModelCatalog, model: Option<&str>, selected: Option<&str>) -> String {
    if model == Some("auto") { return "auto".into(); }
    let selected = selected.unwrap_or(&catalog.default_effort);
    let canonical = if selected == "off" { "none" } else { selected };
    if canonical == "none" && catalog.models.iter().any(|option| Some(option.id.as_str()) == model && !option.reasoning) {
        return "off".into();
    }
    if canonical == "auto" || !catalog.models.iter().any(|option| {
        Some(option.id.as_str()) == model
            && option.thinking_levels.iter().any(|level| level == canonical)
    }) {
        "auto".into()
    } else if canonical == "none" {
        "off".into()
    } else {
        canonical.into()
    }
}

fn validate_model(model: &str) -> Result<()> {
    let clean = !model.is_empty() && !model.chars().any(|c| c.is_whitespace() || c.is_control());
    let valid = if model == "auto" { true } else if let Some(role) = model.strip_prefix('@') {
        !role.is_empty()
            && role
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    } else {
        model
            .split_once('/')
            .is_some_and(|(p, m)| !p.is_empty() && !m.is_empty())
    };
    if clean && valid {
        Ok(())
    } else {
        Err(Failure::input(
            "model.invalid",
            "Choose Auto, a model as provider/model, or @role.",
        ))
    }
}

/// Resolves current settings at each process launch, not at supervisor creation.
#[derive(Debug)]
struct ThreadLauncher {
    runtime: std::sync::Weak<Runtime>,
    thread: String,
    binding: Arc<Mutex<BindingId>>,
    context_dir: Arc<Mutex<Option<PathBuf>>>,
}

#[async_trait::async_trait]
impl Launcher for ThreadLauncher {
    async fn launch(&self, command: noli_adapter_omp::LaunchCommand) -> std::result::Result<tokio::process::Child, p::AgentError> {
        let runtime = self.runtime.upgrade().ok_or_else(|| p::AgentError::Internal { message: "Runtime stopped".into() })?;
        let thread_id = ThreadId::new(&self.thread);
        let profile = runtime.queue_core(move |core| Ok(core.thread(&thread_id)?.settings.profile.unwrap_or_else(|| "default".into())))
            .await.map_err(|error| p::AgentError::Input { message: error.to_string() })?;
        if let Err(error) = runtime.ensure_bridge_for(&profile).await {
            // A launch never installs code or waits for activation. Keep the
            // binding resumable and direct the user to explicit update controls.
            let message = if runtime.selected_bridge_unusable().await {
                format!("This Noli build needs a compatible OMP plugin. Update omp-noli in Settings > Machines, then send again. {error}")
            } else { error.to_string() };
            return Err(p::AgentError::Agent { message });
        }
        let owner = runtime.clone();
        let launch = tokio::task::spawn_blocking(move || owner.profile_launcher(&profile)).await
            .map_err(|_| p::AgentError::Internal { message: "Launcher preparation worker failed".into() })?
            .map_err(|error| p::AgentError::Input { message: error.to_string() })?;
        launch.launch(command).await
    }
    async fn prepare_gateway(
        &self,
        dir: &std::path::Path,
    ) -> std::result::Result<Option<Arc<dyn noli_adapter_omp::GatewayBinding>>, p::AgentError> {
        let runtime = self
            .runtime
            .upgrade()
            .ok_or_else(|| p::AgentError::Internal {
                message: "Runtime stopped".into(),
            })?;
        let thread_id = ThreadId::new(&self.thread);
        let mut thread = runtime.queue_core(move |core| core.thread(&thread_id)).await
            .map_err(|_| p::AgentError::Input { message: "Thread unavailable".into() })?;
        if let Some(settings) = runtime.sessions.lock().get(&self.thread).and_then(|sup| sup.execution_settings.lock().clone()) {
            thread.settings = settings;
        }
        let project = thread.project_id;
        let profile_id = thread.settings.profile.as_deref().unwrap_or("default");
        let mut target =
            runtime
                .native_target(profile_id)
                .await
                .map_err(|_| p::AgentError::Transport {
                    message: "Managed routing configuration unavailable".into(),
                })?;
        target.cwd = std::path::PathBuf::from(thread.workspace.path);
        let settings = runtime.queue_core(|core| core.settings()).await
            .map_err(|_| p::AgentError::Internal { message: "Settings unavailable".into() })?.0;
        let config_files = &settings
            .omp
            .profile(Some(profile_id))
            .ok_or_else(|| p::AgentError::Input {
                message: "Managed profile unavailable".into(),
            })?
            .config_files;
        let keys = crate::native_settings::run_native_with_config_files(
            &target,
            "routing_keys",
            vec![],
            config_files,
        )
        .await
        .map_err(|_| p::AgentError::Transport {
            message: "Managed routing configuration unavailable".into(),
        })?;
        let keys = serde_json::from_value(keys).map_err(|_| p::AgentError::Transport {
            message: "Managed routing configuration is unsupported".into(),
        })?;
        let dir = dir.to_owned();
        let context_dir = dir.clone();
        let context_runtime = runtime.clone();
        let forge_runtime = runtime.clone();
        tokio::task::spawn_blocking(move || {
            crate::gateway::omp_projection::write(&runtime.gateway, &dir, &keys)
        })
        .await
        .map_err(|_| p::AgentError::Internal {
            message: "Gateway projection failed".into(),
        })??;
        let policy_dir = context_dir.clone();
        tokio::task::spawn_blocking(move || {
            crate::gateway::omp_projection::write_context_controls(&context_runtime.gateway, &policy_dir, &thread.settings)?;
            let prewalk = if thread.settings.model.as_deref() == Some("auto") || thread.presentation.auto_model.is_some() {
                Some(ui::gateway::policy::PrewalkOverride { enabled: Some(false), target: None })
            } else { thread.settings.prewalk.clone() };
            crate::gateway::omp_projection::write_prewalk(&context_runtime.gateway, &policy_dir, prewalk.as_ref(), thread.settings.thinking.as_deref())
        }).await.map_err(|_| p::AgentError::Internal { message: "Gateway context projection failed".into() })??;
        // The forge block precedes the first turn, so it never changes the prefix later.
        forge_runtime.write_forge_context(&self.thread, context_dir.clone()).await;
        *self.context_dir.lock() = Some(context_dir);
        Ok(Some(Arc::new(DispatcherFencedBinding {
            inner: Arc::new(crate::gateway::omp_projection::ManagedBinding {
                runtime: self.runtime.clone(),
                thread: self.thread.clone(),
                project,
                binding: self.binding.clone(),
                closed: std::sync::atomic::AtomicBool::new(false),
            }),
            runtime: self.runtime.clone(),
            thread: self.thread.clone(),
        })))
    }
}

/// Orders a launch's token publication against Automatic Start's Stop, which
/// latches durably and then revokes managed tokens under `profile_gate`.
/// After minting, the bind crosses the same gate and re-reads the latch:
/// either Stop's revoke runs after the mint (and revokes it), or the latch
/// is already visible here and the fresh lease is dropped, which revokes it.
/// The critical section is one indexed Core read; launches no longer hold
/// `profile_gate` across the OMP spawn.
#[derive(Debug)]
struct DispatcherFencedBinding {
    inner: Arc<dyn noli_adapter_omp::GatewayBinding>,
    runtime: std::sync::Weak<Runtime>,
    thread: String,
}

#[async_trait::async_trait]
impl noli_adapter_omp::GatewayBinding for DispatcherFencedBinding {
    async fn bind(&self, session: &str) -> std::result::Result<Box<dyn noli_adapter_omp::GatewayLease>, p::AgentError> {
        let runtime = self.runtime.upgrade().ok_or_else(|| p::AgentError::Internal { message: "Runtime stopped".into() })?;
        let lease = fenced_bind(self.inner.as_ref(), session, &runtime.profile_gate,
            || runtime.core.task_dispatcher_thread_budget(&self.thread).is_err()).await?;
        Ok(lease)
    }
    fn process_exited(&self) {
        self.inner.process_exited();
    }
}

async fn fenced_bind(
    inner: &dyn noli_adapter_omp::GatewayBinding,
    session: &str,
    gate: &tokio::sync::Mutex<()>,
    stopped: impl FnOnce() -> bool,
) -> std::result::Result<Box<dyn noli_adapter_omp::GatewayLease>, p::AgentError> {
    let lease = inner.bind(session).await?;
    let _gate = gate.lock().await;
    if stopped() {
        drop(lease);
        return Err(p::AgentError::Conflict { message: "Automatic Start was stopped for this repository.".into() });
    }
    Ok(lease)
}

#[derive(serde::Serialize, serde::Deserialize)]
enum AcceptedEffect {
    Send { text: String, context_source: Option<String>, images: Vec<ui::ImageAttachment>, delivery: ui::PromptDelivery, settings: ui::ThreadSettings },
    Settings { settings: ui::ThreadSettings, effort_only: bool, restart: bool },
    Action { operation: Operation, generation: i64, binding: BindingId },
    Context { settings: ui::ThreadSettings },
    QueueKick { allow_start: bool },
    /// Compact or Handoff: acknowledged once accepted, run after earlier effects.
    Maintenance { operation: Operation },
    /// Archive or Mark done: stop the agent once earlier commands have run.
    PutAway { archive: bool },
}

impl Supervisor {
    pub(crate) fn ownership_changed(&self) { self.ownership.send_modify(|revision| *revision = revision.wrapping_add(1)); }
    pub(crate) fn ownership(&self) -> watch::Receiver<u64> { self.ownership.subscribe() }
    pub(crate) async fn prepare_workspace(&self) -> Result<Preparation<'_>> {
        self.prepare(&self.restoring).await
    }

    async fn prepare<'a>(&'a self, flag: &'a AtomicBool) -> Result<Preparation<'a>> {
        loop {
            let mut changed = self.ownership();
            if flag.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok() {
                return Ok(Preparation { supervisor: self, flag });
            }
            changed.changed().await.map_err(|_| Failure::unavailable("launch.preparation"))?;
        }
    }
}

pub(crate) struct Supervisor {
    agent: Arc<dyn Agent>,
    pub(crate) action: Arc<tokio::sync::Mutex<()>>,
    /// Admission never waits for the native action lock. It only serializes
    /// durable acceptance and executor wakeup, not execution.
    acceptance: tokio::sync::Mutex<bool>,
    execution_settings: Mutex<Option<ui::ThreadSettings>>,
    launch_cancel: Mutex<tokio_util::sync::CancellationToken>,
    stop_pending: AtomicU64,
    stop_finished: tokio::sync::Notify,
    /// Coalesces cold preparation without retaining a coordinator across I/O.
    preparing: AtomicBool,
    restoring: AtomicBool,
    /// Serializes task publication without blocking foreground Stop on provider reads.
    #[cfg(test)]
    task_publication: tokio::sync::Mutex<()>,
    #[cfg(test)]
    prompt_admission_gate: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Semaphore>)>>,
    #[cfg(test)]
    cold_preparation_gate: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Semaphore>)>>,
    #[cfg(test)]
    admission_activity: watch::Sender<Option<std::thread::ThreadId>>,
    /// Start/Resume history can arrive before execute returns. Block event
    /// processing until binding.activated is committed.
    activation: Arc<tokio::sync::RwLock<()>>,
    ended: tokio::sync::watch::Sender<i64>,
    /// Bumped whenever the process or binding that owns this thread changes:
    /// launch, activation, a session switch or unasked switch, and exit.
    /// Holders of a captured native owner wake on it instead of polling.
    ownership: watch::Sender<u64>,
    synchronized: watch::Sender<u64>,
    synchronization: tokio::sync::Mutex<()>,
    next_sync: AtomicU64,
    gateway_binding: Arc<Mutex<BindingId>>,
    /// The model selector the current launch resolved, for the gateway's
    /// session-start prediction before the native session reports its own.
    gateway_model: Mutex<Option<String>>,
    context_dir: Arc<Mutex<Option<PathBuf>>>,
    /// Woken when the event stream reaches a branch's `binding.created`.
    switched: tokio::sync::Notify,
    /// Woken when progress becomes dirty. The coalescing timer runs only
    /// while progress is unpublished, so idle supervisors never wake. It
    /// parks only at a tick with nothing to flush, a full period after the
    /// last flush, so flushes stay at most once a second.
    progress: Arc<tokio::sync::Notify>,
    children_changed: Arc<tokio::sync::Notify>,
    /// Woken when a capture pass moves the earliest child retry deadline
    /// earlier, so the capture worker re-arms its sleep.
    child_wake_changed: Arc<tokio::sync::Notify>,
    /// Background capture loop iterations, for idle-at-rest assertions.
    #[cfg(test)]
    child_worker_iterations: std::sync::atomic::AtomicUsize,
    child_cancel: tokio_util::sync::CancellationToken,
    /// Serializes capture passes. Each Core job of a pass holds it too
    /// (`child_history::CaptureGuard`), so a pass cancelled during a save
    /// keeps later passes waiting until that save commits.
    child_capture: Arc<tokio::sync::Mutex<()>>,
    /// Holds the next child history save before it commits.
    #[cfg(test)]
    child_save_hold: Mutex<Option<Arc<child_history::SaveHold>>>,
    /// Cancelled by Stop so its final child read never waits behind a
    /// background capture, and no background read races the closing process;
    /// replaced once the Stop dispatch finishes (see `StopCapture`).
    capture_preempt: Mutex<tokio_util::sync::CancellationToken>,
    /// A process generation whose unsaved history was abandoned after bounded
    /// retries. Its later history and synchronization events are skipped, so
    /// the resume cursor stays at the last saved entry until a new launch.
    abandoned_generation: Mutex<Option<i64>>,
    /// True while a branch/session switch waits for its new binding's events
    /// after releasing the action lock. Native execution waits for it, then
    /// re-reads the binding (see `switch_settled`).
    switch_settling: watch::Sender<bool>,
    child_latest: Mutex<HashMap<String, child_history::CapturedChild>>,
    /// Resting children whose paging a budgeted pass paused at a page
    /// boundary; at most one entry per roster child of this process.
    child_partial: Mutex<HashMap<String, child_history::PartialCapture>>,
    /// Bounded backoff and reporting state for children whose reads were
    /// rejected with `unknown_agent` in this process.
    child_rejections: Mutex<child_history::ChildRejections>,
    state: Mutex<Session>,
}

struct Session {
    generation: i64,
    binding: Option<BindingId>,
    attachment_calls: HashMap<String, (p::NativeSessionId, i64, tokio_util::sync::CancellationToken)>,
    reference_calls: HashMap<String, (p::NativeSessionId, i64, tokio_util::sync::CancellationToken)>,
    forge_read_grants: forge_read_grants::ReadGrants,
    forge_read_cursors: forge_read_tools::ReadCursors,
    /// A committed branch binding, by native session, that events start
    /// belonging to at the stream's `binding.created` barrier.
    pending_switch: Option<(p::NativeSessionId, BindingId)>,
    live: ui::LiveState,
    child_turns: usize,
    running: bool,
    /// The user turn whose prompt or steer reached the current native turn.
    /// Only it can authorize direct thread creation: an earlier directive
    /// stays the latest after its turn ends, and agent-woken turns carry
    /// background, IRC or subagent input, not the user's.
    directive_turn: Option<String>,
    stopping: bool,
    maintenance: bool,
    committing: bool,
    pending_settlement: bool,
    /// Admission or reconciliation failed without proving native work stopped.
    admission_unknown: bool,
    /// Turns whose native receipt was lost. Each fences like
    /// `admission_unknown` until native history or a turn event shows it.
    uncertain_turns: HashSet<String>,
    /// The native turn last reported started and not yet ended, by turn ID.
    started_turn: Option<String>,
    cancelling: usize,
    admissions: usize,
    branching: bool,
    progress_published: bool,
    /// When progress became unpublished, if it is.
    progress_dirty: Option<tokio::time::Instant>,
    /// A manual rename always wins over an in-flight automatic title.
    title_renamed: bool,
    starting: bool,
    failed: bool,
    activity: ui::ThreadActivity,
    /// Last published live child counts, used to wake the shell journal only on changes.
    agent_counts: (u32, u32),
    /// The last agent error and its optional notice source, shown when its process ends.
    last_error: Option<(String, Option<String>)>,
    /// Settings loaded by this process, distinct from selections saved for the next message.
    applied_settings: Option<ui::ThreadSettings>,
    input_epoch: u64,
    advisor_messages: HashSet<p::NativeMessageId>,
    finish: Option<thread_finish::FinishState>,
    finish_worker: bool,
}

/// Only explicit wait operations count; prose, tool output and elapsed time do not.
fn is_wait_tool(tool: &ui::RunningTool) -> bool {
    let name = tool.name.rsplit(['.', ':', '/']).next().unwrap_or_default();
    if matches!(name, "wait" | "wait_for_completion") {
        return true;
    }
    if !matches!(name, "bash" | "shell" | "exec") {
        return false;
    }
    let Some(command) = tool.arguments.get("command").and_then(serde_json::Value::as_str) else {
        return false;
    };
    let mut words = command
        .split([' ', '\t', '\n', '\r', '\x0b', '\x0c'])
        .filter(|word| !word.is_empty());
    let matches_prefix = match words.next() {
        Some("gh") => words.next() == Some("run") && words.next() == Some("watch"),
        Some("glab") => words.next() == Some("ci") && words.next() == Some("status") && words.next() == Some("--live"),
        Some("sleep") => {
            let Some(duration) = words.next() else { return false; };
            let number = duration.strip_suffix(['s', 'm', 'h']).unwrap_or(duration);
            let (whole, fraction) = number.split_once('.').map_or((number, None), |(whole, fraction)| (whole, Some(fraction)));
            let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
            return digits(whole) && fraction.is_none_or(digits) && words.next().is_none();
        }
        _ => false,
    };
    matches_prefix && words.all(|word| word.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/' | b':' | b'=')
    }))
}

impl Session {
    /// Mirrors subagent-model.ts: terminal progress wins, idle/parked lifecycle
    /// is done, and pending is active but never waiting on user input.
    fn agent_counts(&self) -> (u32, u32) {
        if self.live.process != ui::ProcessState::Live {
            return (0, 0);
        }
        let mut active = 0;
        let mut waiting = 0;
        for child in &self.live.subagents {
            if child.kind == p::ChildKind::Main {
                continue;
            }
            let status = child.status.trim();
            let is_status = |expected: &str| status.eq_ignore_ascii_case(expected);
            if is_status("failed") || is_status("completed") || is_status("aborted")
                || is_status("terminated") || child.state == p::ChildState::Terminated
            {
                continue;
            }
            let working = if child.state == p::ChildState::Running || child.streaming {
                true
            } else if matches!(child.state, p::ChildState::Idle | p::ChildState::Parked) {
                continue;
            } else if is_status("running") {
                true
            } else if is_status("pending") {
                false
            } else {
                continue;
            };
            active += 1;
            if working && child.current_tool.as_deref().is_some_and(|tool| {
                let name = tool.trim().rsplit(['.', ':', '/']).next().unwrap_or_default();
                ["ask", "ask_user", "ask_user_question", "request_user_input"]
                    .iter().any(|expected| name.eq_ignore_ascii_case(expected))
            }) {
                waiting += 1;
            }
        }
        (active, waiting)
    }

    fn active_work(&self) -> bool {
        self.running
            || self.maintenance
            || self.committing
            || self.child_turns > 0
            || self.live.work.as_ref().is_some_and(|work| work.streaming)
            || self.live.session.as_ref().is_some_and(|session| {
                matches!(
                    session.activity,
                    ui::SessionActivity::Running
                        | ui::SessionActivity::Compacting
                        | ui::SessionActivity::Retrying
                )
            })
            || !self.live.running_tools.is_empty()
            || self.live.subagents.iter().any(|child| {
                child.kind == p::ChildKind::Sub
                    && child.live
                    && (child.state == p::ChildState::Running || child.streaming)
            })
    }

    /// A native turn is in progress, whether Noli started it or OMP did (IRC,
    /// background-job and queued-message wakes). OMP then accepts steers and
    /// follow-ups but refuses a plain prompt as busy. A process that ended
    /// leaves its last session report behind; that is not a turn.
    fn native_turn(&self) -> bool {
        self.running
            || (self.live.process == ui::ProcessState::Live
                && (self.live.work.as_ref().is_some_and(|work| work.streaming)
                    || self.live.session.as_ref().is_some_and(|session| {
                        matches!(
                            session.activity,
                            ui::SessionActivity::Running
                                | ui::SessionActivity::Compacting
                                | ui::SessionActivity::Retrying
                        )
                    })
                    || !self.live.running_tools.is_empty()))
    }

    fn waiting(&self) -> bool {
        // A child is the work being awaited, not foreground work by the parent.
        // Neither presentation state releases the checkout's active-work hold.
        let explicit = !self.live.running_tools.is_empty()
            && self.live.running_tools.iter().all(is_wait_tool);
        let background = self.live.process == ui::ProcessState::Live
            && !self.native_turn()
            && self.live.work.as_ref().is_some_and(|work| {
                work.pending_async_work || work.undelivered_results > 0
            });
        (explicit || background)
            && !self.maintenance
            && !self.committing
            && self.child_turns == 0
            && !self.live.work.as_ref().is_some_and(|work| work.streaming)
            && !self.live.session.as_ref().is_some_and(|session| {
                matches!(session.activity, ui::SessionActivity::Compacting | ui::SessionActivity::Retrying)
            })
    }

    /// Native admission is unproven: an ambiguous failure, or a turn whose
    /// receipt was lost and that native evidence has not yet shown.
    fn admission_uncertain(&self) -> bool {
        self.admission_unknown || !self.uncertain_turns.is_empty()
    }

    // A checkout admission protects even read-only native RPCs. It is a
    // safety hold, not observed background work or publication activity.
    fn unsettled(&self) -> bool {
        self.pending_settlement
            || self.admission_uncertain()
            || self.cancelling > 0
            || self.live.work.as_ref().is_some_and(|work| !work.settled)
            || !self.live.queue.steering.is_empty()
            || !self.live.queue.follow_up.is_empty()
    }

    fn busy(&self) -> bool {
        self.starting || self.branching || self.admissions > 0 || self.active_work() || self.unsettled()
    }

    /// Native compaction can run while the idle parent only awaits background
    /// jobs or subagents: that work keeps running and its results arrive
    /// afterwards. Native non-settlement is expected then (the work state
    /// below says why); a turn, queued input or any other hold still blocks it.
    fn compaction_blocked(&self) -> bool {
        let awaiting_background_only = self.live.process == ui::ProcessState::Live
            && !self.native_turn()
            && !self.starting
            && !self.stopping
            && !self.branching
            && self.admissions == 0
            && !self.maintenance
            && !self.committing
            && self.child_turns == 0
            && !self.admission_uncertain()
            && self.cancelling == 0
            && self.live.queue.steering.is_empty()
            && self.live.queue.follow_up.is_empty()
            && self.live.work.as_ref().is_some_and(|work| {
                work.pending_async_work && work.queued == 0 && !work.admitted_submission && work.undelivered_results == 0
            });
        self.busy() && !awaiting_background_only
    }

    /// Handoff keeps requiring a settled agent; compaction only needs a parent
    /// that is not itself working.
    fn maintenance_admissible(&self, operation: &Operation) -> Result<()> {
        let (blocked, action) = match operation {
            Operation::Compact { .. } => (self.compaction_blocked(), "compacting"),
            _ => (self.busy(), "handing off"),
        };
        if blocked {
            return Err(p::AgentError::Conflict { message: format!("The agent is busy; finish or interrupt its current work before {action}.") }.into());
        }
        Ok(())
    }

    fn work_event(&mut self) -> ui::LiveEvent {
        self.progress_dirty = None;
        self.live.progress_observed_ms = Some(crate::reactor::now_ms());
        self.progress_published = true;
        ui::LiveEvent::Work {
            work: self.live.work.clone(),
            progress_ms: self.live.progress_ms,
            progress_observed_ms: self.live.progress_observed_ms,
        }
    }
}

/// Holds the switch-settlement barrier from the moment a switch releases the
/// thread's action lock until the switch (and its caller's cleanup) is done.
pub(crate) struct SwitchSettlement(Arc<Supervisor>);

impl SwitchSettlement {
    fn begin(sup: &Arc<Supervisor>) -> Self {
        sup.switch_settling.send_replace(true);
        Self(sup.clone())
    }
}

impl Drop for SwitchSettlement {
    fn drop(&mut self) {
        self.0.switch_settling.send_replace(false);
    }
}

/// Where a generated commit would land and exactly what it describes.
#[derive(Debug, PartialEq, Eq)]
struct CommitIdentity {
    head: String,
    branch: String,
    tree: String,
}

/// The thread's action lock, checkout reservation and `committing` flag order
/// this thread's own turns after the mutation; they are per thread. Callers
/// release the global `projects_gate` across slow work that needs no
/// repository exclusion (a model call) and re-verify before mutating.
pub(crate) struct GitMutationGuard {
    runtime: Arc<Runtime>,
    thread: String,
    supervisor: Arc<Supervisor>,
    pub(crate) summary: ui::ThreadSummary,
    _action: tokio::sync::OwnedMutexGuard<()>,
    projects: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl GitMutationGuard {
    /// Lets other projects launch and mutate while this thread does slow work
    /// that needs no repository exclusion.
    pub(crate) fn release_projects(&mut self) {
        self.projects = None;
    }

    /// Re-enters the project gate and re-verifies that the thread is still
    /// active and no other thread of this repository started work meanwhile.
    pub(crate) async fn reacquire_projects(&mut self) -> Result<()> {
        if self.projects.is_some() { return Ok(()); }
        let projects = self.runtime.projects_gate.clone().lock_owned().await;
        if self.runtime.summary(&self.thread)?.state == ui::ThreadState::Archived {
            return Err(Failure::conflict("git_action_unavailable", "Choose an active project thread."));
        }
        self.runtime.repository_idle(&self.summary, Some(&self.thread))?;
        self.projects = Some(projects);
        Ok(())
    }
}

impl Drop for GitMutationGuard {
    fn drop(&mut self) {
        self.supervisor.state.lock().committing = false;
        self.runtime.release(&self.thread);
    }
}

/// Keeps local admission and any checkout reservation until work is reconciled.
struct AdmissionGuard<'a> {
    runtime: &'a Runtime,
    thread: &'a str,
    supervisor: &'a Supervisor,
}

impl Drop for AdmissionGuard<'_> {
    fn drop(&mut self) {
        self.supervisor.state.lock().admissions -= 1;
        self.runtime.release(self.thread);
        if let Some(runtime) = self.runtime.self_weak.upgrade() {
            let thread = self.thread.to_owned();
            let supervisor = runtime.supervisor(&thread);
            tokio::task::spawn_blocking(move || {
                let result = runtime.refresh_activity(&thread, &supervisor).and_then(|changed| {
                    if changed { runtime.task_progress_changed(&thread)?; }
                    Ok(())
                });
                if let Err(error) = result {
                    tracing::error!(error = %error, "checkout activity or task progress could not be refreshed");
                }
                #[cfg(test)]
                let _ = supervisor.admission_activity.send_replace(Some(std::thread::current().id()));
            });
        }
    }
}

pub(crate) struct Preparation<'a> {
    supervisor: &'a Supervisor,
    flag: &'a AtomicBool,
}
impl Drop for Preparation<'_> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
        self.supervisor.ownership_changed();
    }
}

pub fn empty_live() -> ui::LiveState {
    ui::LiveState {
        process: ui::ProcessState::NotRunning,
        process_detail: None,
        session: None,
        capabilities: Vec::new(),
        queue: ui::QueueView::default(),
        statuses: Vec::new(),
        widgets: Vec::new(),
        subagents: Vec::new(),
        agent_controls: None,
        running_tools: Vec::new(),
        work: None,
        progress_ms: None,
        progress_observed_ms: Some(crate::reactor::now_ms()),
    }
}

impl Runtime {
    /// Threads run OMP.
    pub fn new(core: Arc<Core>, config: RuntimeConfig) -> Result<Arc<Self>> {
        Self::with_factory(
            core,
            config,
            Arc::new(|launcher| {
                Arc::new(
                    OmpAdapter::with_launcher(launcher, OmpConfig::default())
                        .with_registered_bridge(),
                )
            }),
        )
    }

    /// Threads run whatever agent `factory` builds.
    pub fn with_factory(
        core: Arc<Core>,
        config: RuntimeConfig,
        factory: AgentFactory,
    ) -> Result<Arc<Self>> {
        Self::with_factory_and_gateway(core, config, factory, None)
    }

    /// Inject a prepared Gateway before establishing the runtime's self-weak ownership.
    pub(crate) fn with_factory_and_gateway(
        core: Arc<Core>,
        config: RuntimeConfig,
        factory: AgentFactory,
        gateway: Option<crate::gateway::GatewayService>,
    ) -> Result<Arc<Self>> {
        let anthropic_transport = crate::gateway::anthropic_trust::from_env()?;
        let diagnostics = Arc::new(noli_diagnostics::DiagnosticsLog::open(&config.data_dir)?);
        diagnostics.record(diagnostics.event(ui::DiagnosticsSubsystem::Runtime, ui::DiagnosticsLayer::Runtime,
            ui::DiagnosticsOperation::ServerStart, ui::DiagnosticsOutcome::Started))?;
        core.recover()?;
        core.task_admission_recover(crate::reactor::now_ms())?;
        #[cfg(test)]
        if !config.data_dir.join("bridge-active.json").exists() {
            crate::bridge_updates::seed_fixture(&config.data_dir);
            crate::managed_omp::seed_fixture(&config.data_dir);
        }
        let omp_setup = crate::omp_setup::Setup::new(&config.data_dir, config.omp_path.clone());
        let mut native_settings = crate::native_settings::NativeSettingsStore::open(
            &config.data_dir, config.identity.server_id.clone(),
        ).map_err(|message| Failure::internal("native.settings", message))?;
        let gateway = gateway.unwrap_or_else(|| {
            crate::gateway::GatewayService::open(&config.data_dir, config.secrets.clone())
                .unwrap_or_else(|error| {
                    tracing::error!(%error, "Gateway storage unavailable; continuing without Gateway");
                    crate::gateway::GatewayService::unavailable(error)
                })
        });
        if gateway.store().is_err() {
            let mut event = diagnostics.event(ui::DiagnosticsSubsystem::Gateway, ui::DiagnosticsLayer::Runtime,
                ui::DiagnosticsOperation::GatewayRequest, ui::DiagnosticsOutcome::Failed);
            event.error_class = Some(ui::ErrorClass::Unavailable);
            diagnostics.record(event)?;
        }
        // Read the existing sync identity while native settings are still owned
        // exclusively; initialization cannot race a sync task or await a lock.
        match native_settings.startup_identity() {
            Ok(identity) => {
                if gateway.initialize_auth_with_clients(noli_gateway::ids::MachineId::new(identity.instance_id), anthropic_transport, omp_setup.provider_clis.clone()).is_err() {
                    tracing::error!("Gateway authentication unavailable; continuing without credential operations");
                }
            }
            Err(_) => tracing::error!("Gateway identity unavailable; continuing without credential operations"),
        }
        native_settings.preferences_initialize(&core, core.persisted_settings()?.as_ref())
            .map_err(|message| Failure::internal("preferences.initialize", message))?;
        let native_settings = Arc::new(native_settings);
        let terminals = crate::terminal::Terminals::new(&config.data_dir)?;
        let forge_cache = Arc::new(noli_core::forge_cache::ForgeResourceCache::open(&config.data_dir)?);
        let ci_data_cache = Arc::new(noli_forge::artifact_cache::CiDataCache::new(&config.data_dir).map_err(Failure::forge)?);
        let forge_transport = noli_forge::transport::NativeTransport::new(noli_forge::transport::TransportConfig::default()).map_err(Failure::forge)?;
        let forge_accounts = crate::forge_accounts::ForgeAccounts::new(
            core.clone(), config.secrets.clone(),
            forge_transport.clone(),
            forge_cache,
        );
        let forge_logins = crate::forge_login::ForgeLoginBroker::new(
            forge_accounts.clone(), forge_transport, crate::forge_login::ForgeLoginLimits::default(),
        ).map_err(|_| Failure::other(ui::ErrorClass::Internal, "forge.login.configuration", "Invalid native sign-in limits."))?;
        let release_storage = Arc::new(noli_forge::release_storage::ReleaseStorage::new(&config.data_dir).map_err(Failure::forge)?);
        let mesh_presence = crate::mesh_presence::MeshPresence::load(&config.data_dir);
        let runtime = Arc::new_cyclic(|weak| Self {
            core,
            identity: config.identity,
            data_dir: config.data_dir,
            host: config.host,
            launcher: config.launcher,
            omp_path: config.omp_path,
            secrets: config.secrets,
            live_sink: config.live,
            factory,
            sessions: Mutex::new(HashMap::new()),
            checkouts: Mutex::new(HashMap::new()),
            release_storage,
            release_handovers: forge_releases::ReleaseHandovers::default(),
            ci_data_cache,
            projects_gate: Arc::new(tokio::sync::Mutex::new(())),
            transcript_gate: Arc::new(tokio::sync::Semaphore::new(1)),
            git_observations: crate::git_actions::GitObservations::default(),
            reactor: crate::reactor::Reactor::new(),
            task_watchers: task_watchers::WatchService::new(),
            clones: crate::sources::Clones::default(),
            terminals,
            terminal_gate: tokio::sync::Mutex::new(()),
            server_info: watch::channel(None).0,
            probe_gate: tokio::sync::Mutex::new(()),
            model_catalogs: Mutex::new(BTreeMap::new()),
            gateway,
            diagnostics,
            profile_gate: Arc::new(tokio::sync::Mutex::new(())),
            native_refresh_gate: Arc::new(tokio::sync::Mutex::new(())),
            native_refresh_identity: Mutex::new(None),
            native_refresh_epoch: AtomicU64::new(0),
            #[cfg(test)]
            native_refresh_timings: Mutex::new(Vec::new()),
            #[cfg(test)]
            progress_wakeups: AtomicU64::new(0),
            catalog_gate: tokio::sync::Mutex::new(()),
            omp_setup,
            native_settings,
            forge_accounts,
            snapshot_refreshes: noli_core::ThreadQueues::new(),
            forge_logins,
            native_mesh: Mutex::new(None),
            mesh_presence,
            reference_reads: Mutex::new(HashMap::new()),
            forge_proxy: forge_proxy::ForgeProxyState::default(),
            forge_approval_changes: tokio::sync::watch::Sender::new(0),
            forge_write_waiters: Mutex::new(std::collections::HashSet::new()),
            deferred_forge_writes: Mutex::new(HashMap::new()),
            reference_transfers: Mutex::new(HashMap::new()),
            #[cfg(any(test, feature = "snapshot-profile"))]
            forge_mutation_capture: Mutex::new(None),
            #[cfg(test)]
            reference_read_gate: Mutex::new(None),
            storage_cleanup: crate::worktrees::CleanupWorker::default(),
            task_dispatcher: crate::task_dispatcher::DispatcherWorker::default(),
            storage_logs_dir: Mutex::new(None),
            schedules: crate::task_schedules::ScheduleWorker::default(),
            warnings: WarnLimiter::default(),
            #[cfg(test)]
            commit_message_gate: Mutex::new(None),
            #[cfg(test)]
            commit_snapshot_gate: Mutex::new(None),
            self_weak: weak.clone(),
        });
        runtime.forge_logins.attach_runtime(Arc::downgrade(&runtime));
        runtime.recover_managed_activation()?;
        Ok(runtime)
    }

    /// Excludes thread admission before taking the profile gate, matching the
    /// action -> profile launch order. Never parks active or unsettled work.
    ///
    /// Idle live sessions are parked first, each under only its own action
    /// lock, so no thread's accepted work or a profile operation waits behind
    /// another thread's Stop (child read plus exit drain). Exclusion (every
    /// action lock, then `profile_gate`) is taken only once nothing is live or
    /// busy, and is returned without further native work under it.
    pub(crate) async fn quiesce_managed_sessions(&self) -> std::result::Result<
        (Vec<tokio::sync::OwnedMutexGuard<()>>, tokio::sync::OwnedMutexGuard<()>), String,
    > {
        let runtime = self.shared().ok_or_else(|| "Activation cancelled".to_owned())?;
        let shutdown = self.omp_setup.shutdown.clone();
        // Busy sessions are re-checked with bounded backoff; activation is rare
        // and lasts as long as the slowest active turn.
        let mut backoff = Duration::from_millis(100);
        loop {
            let mut sessions: Vec<_> = self.sessions.lock().iter()
                .map(|(id, supervisor)| (id.clone(), supervisor.clone())).collect();
            sessions.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            let mut busy = false;
            for (thread, supervisor) in &sessions {
                if supervisor.state.lock().live.process != ui::ProcessState::Live { continue; }
                // A detached task: shutdown abandons the wait, never a Stop
                // half-way through its dispatch.
                let park = tokio::spawn(Runtime::park_idle(runtime.clone(), thread.clone(), supervisor.clone()));
                busy |= tokio::select! {
                    () = shutdown.cancelled() => return Err("Activation cancelled".into()),
                    parked = park => parked.map_err(|_| "Could not park idle native session before activation".to_owned())??,
                };
            }
            let settled = |sessions: &[(String, Arc<Supervisor>)]| !sessions.iter().any(|(_, supervisor)| {
                let state = supervisor.state.lock();
                state.busy() || state.live.process == ui::ProcessState::Live
            });
            if busy || !settled(&sessions) {
                tokio::select! {
                    () = shutdown.cancelled() => return Err("Activation cancelled".into()),
                    () = tokio::time::sleep(backoff) => {},
                }
                backoff = (backoff * 2).min(Duration::from_secs(2));
                continue;
            }
            let mut actions = Vec::with_capacity(sessions.len());
            for (_, supervisor) in &sessions {
                let guard = tokio::select! {
                    guard = supervisor.action.clone().lock_owned() => guard,
                    () = shutdown.cancelled() => return Err("Activation cancelled".into()),
                };
                actions.push(guard);
            }
            // A launch admitted between parking and exclusion is parked next pass.
            if !settled(&sessions) {
                drop(actions);
                continue;
            }
            let profiles = tokio::select! {
                guard = self.profile_gate.clone().lock_owned() => guard,
                () = shutdown.cancelled() => return Err("Activation cancelled".into()),
            };
            // Supervisors created during lock acquisition may already have a
            // live lease. Retry instead of waiting on the writer while they run.
            let unchanged = {
                let current = self.sessions.lock();
                current.len() == sessions.len() && sessions.iter().all(|(id, supervisor)|
                    current.get(id).is_some_and(|value| Arc::ptr_eq(value, supervisor)))
            };
            if !unchanged {
                drop(profiles);
                drop(actions);
                continue;
            }
            return Ok((actions, profiles));
        }
    }

    /// Stops one idle live session under its own action lock. Returns whether
    /// it was busy (and therefore left running).
    async fn park_idle(self: Arc<Self>, thread: String, sup: Arc<Supervisor>) -> std::result::Result<bool, String> {
        let _action = Self::lock_settled(&sup).await;
        if sup.state.lock().live.process != ui::ProcessState::Live { return Ok(false); }
        self.synchronize(&thread, &sup).await
            .map_err(|_| "Could not reconcile native work before activation".to_owned())?;
        if sup.state.lock().busy() { return Ok(true); }
        sup.state.lock().input_epoch += 1;
        self.queue_action(&thread, &sup, Operation::Stop, true, Vec::new()).await
            .map_err(|_| "Could not park idle native session before activation".to_owned())?;
        Ok(false)
    }
    /// Starts background recovery, the first machine probe and refresh loop.
    /// Call inside a tokio runtime.
    pub fn start(self: &Arc<Self>) {
        self.gateway.attach_runtime(Arc::downgrade(self));
        // Install fail-closed credential admission before discovery or inference.
        self.gateway.start_replica(Arc::downgrade(self));
        self.gateway.start();
        crate::sources::recover_clones(self);
        self.load_model_catalog();
        crate::model_catalog::start(self);
        self.start_omp_updates();
        self.start_provider_cli_updates();
        self.start_storage_cleanup();
        let diagnostics = Arc::downgrade(&self.diagnostics);
        let runtime = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let Some(log) = diagnostics.upgrade() else { break; };
                let Some(runtime) = runtime.upgrade() else { break; };
                match tokio::task::spawn_blocking(move || log.maintain()).await {
                    Ok(Ok(())) => runtime.warnings.clear("diagnostics.maintain"),
                    _ => if runtime.warnings.allow("diagnostics.maintain", "failed") { tracing::warn!("Diagnostic maintenance failed"); },
                }
            }
        });
        self.recover_task_sagas();
        self.start_task_dispatcher();
        self.start_schedules();
        self.start_reference_maintenance();
        self.start_task_watchers();
        let runtime = Arc::clone(self);
        tokio::spawn(async move {
            tokio::spawn(crate::reactor::Reactor::run(Arc::downgrade(&runtime)));
            if let Err(e) = runtime.probe_server(false).await {
                runtime.diagnostic_failure(None, ui::DiagnosticsOperation::ServerProbe, &e);
                tracing::warn!(error = %e, "the machine could not be probed");
            }
        });
        let runtime = Arc::clone(self);
        tokio::spawn(async move { runtime.dispatch_recovered().await });
        self.wake_thread_open_initials();
    }

    pub fn core(&self) -> &Arc<Core> {
        &self.core
    }

    pub fn forge_accounts(&self) -> Arc<crate::forge_accounts::ForgeAccounts> {
        self.forge_accounts.clone()
    }

    /// The owning `Arc`, for work that must outlive a borrowed `&Runtime` caller.
    pub(crate) fn shared(&self) -> Option<Arc<Runtime>> {
        self.self_weak.upgrade()
    }

    pub fn identity(&self) -> &ServerIdentity {
        &self.identity
    }

    /// The last machine probe; `None` until the first finishes.
    pub fn server_info(&self) -> watch::Receiver<Option<ui::ServerInfo>> {
        self.server_info.subscribe()
    }

    /// Disposable qualification can replace provider transports without external traffic.
    #[cfg(feature = "snapshot-profile")]
    pub fn profile_gateway(&self) -> &crate::gateway::GatewayService {
        &self.gateway
    }

    /// Never-sent intents survive a restart. Resume their existing binding,
    /// then dispatch once; never create a replacement conversation.
    async fn dispatch_recovered(self: &Arc<Self>) {
        let threads = match self.queue_core(|core| core.list_threads()).await {
            Ok(threads) => threads,
            Err(error) => {
                tracing::error!(error = %error, "recovery threads could not be read");
                self.diagnostic_failure(None, ui::DiagnosticsOperation::Recovery, &error);
                return;
            }
        };
        for thread in threads {
            let effect_thread = ThreadId::new(&thread.id);
            if self.queue_core(move |core| core.next_accepted_effect(&effect_thread)).await.is_ok_and(|effect| effect.is_some()) {
                let sup = self.supervisor(&thread.id);
                let mut running = sup.acceptance.lock().await;
                self.wake_effects(&thread.id, &sup, &mut running);
            }
            let id = ThreadId::new(&thread.id);
            let pending = match self.queue_core(move |core| core.pending_operations(&id)).await {
                Ok(pending) => pending,
                Err(error) => {
                    tracing::error!(error = %error, "recovery operations could not be read");
                    self.diagnostic_failure(Some(&thread.id), ui::DiagnosticsOperation::Recovery, &error);
                    continue;
                }
            };
            if pending.is_empty() {
                continue;
            }
            let supervisor = self.supervisor(&thread.id);
            let mut recovery = self.diagnostics.event(ui::DiagnosticsSubsystem::Runtime, ui::DiagnosticsLayer::Runtime,
                ui::DiagnosticsOperation::Recovery, ui::DiagnosticsOutcome::Started);
            recovery.thread_id = Some(self.diagnostics.token(&thread.id));
            self.record_diagnostic(recovery.clone());
            { let _action = Self::lock_settled(&supervisor).await; }
            let result = async {
                self.ensure_live(&thread.id, &supervisor).await?;
                self.dispatch_pending(&thread.id, &supervisor, false).await
            }
            .await;
            match result {
                Err(error) => {
                    self.diagnostic_failure(Some(&thread.id), ui::DiagnosticsOperation::Recovery, &error);
                    tracing::error!(thread_id = %thread.id, error = %error, "pending intents could not be dispatched");
                }
                Ok(()) => {
                    recovery.timestamp_ms = noli_diagnostics::now_ms();
                    recovery.outcome = ui::DiagnosticsOutcome::Succeeded;
                    self.record_diagnostic(recovery);
                }
            }
        }
    }

    /// Runs provider tools, Git and clones on this machine.
    pub(crate) fn runner(&self) -> crate::host_runner::HostRunner {
        crate::host_runner::HostRunner::new(self.host.clone())
    }
    pub(crate) fn profile_launcher(&self, id: &str) -> Result<Arc<dyn Launcher>> {
        self.profile_launcher_using(id, self.launcher.clone())
    }

    pub(crate) fn profile_launcher_using(
        &self,
        id: &str,
        launcher: Arc<dyn Launcher>,
    ) -> Result<Arc<dyn Launcher>> {
        if let Err(message) = crate::managed_omp::platform_asset() {
            return Err(Failure::other(ui::ErrorClass::Unavailable, "omp.unsupported_platform", message));
        }
        let omp = self.core.settings()?.0.omp;
        let profile = omp.profile(Some(id)).ok_or_else(|| {
            Failure::input(
                "thread.profile_missing",
                "This thread's original Oh My Pi environment is missing; restore its stored state.",
            )
        })?;
        if profile.source != ui::OmpProfileSource::Managed {
            return Err(Failure::conflict("omp.import_required", "Import this thread's original legacy Oh My Pi state before launching it."));
        }
        let mut config_files: Vec<PathBuf> = profile.config_files.iter().map(PathBuf::from).collect();
        config_files.push(self.browser_capture_overlay()?);
        self.omp_setup.managed.launcher(id, launcher, config_files, false)
            .map_err(|message| Failure::other(ui::ErrorClass::Unavailable, "omp.preparing", message))
    }

    pub(crate) fn initial_settings(
        &self,
        mut settings: ui::ThreadSettings,
    ) -> Result<ui::ThreadSettings> {
        let omp = self.core.settings()?.0.omp;
        if settings.profile.as_deref().is_some_and(|id| id != omp.default_profile) {
            return Err(Failure::conflict("thread.environment_locked", "New threads always use this machine's active Oh My Pi environment."));
        }
        settings.profile = Some(omp.default_profile.clone());
        if !omp.profile(Some(&omp.default_profile)).is_some_and(|profile| profile.enabled) {
            return Err(Failure::conflict("omp.environment_missing", "The active Oh My Pi environment is unavailable; restore its stored configuration."));
        }
        if let Some(model) = &settings.model {
            validate_model(model)?;
        }
        if let Some(level) = &settings.thinking {
            validate_thinking(level)?;
        }
        let catalog = crate::gateway::omp_projection::picker(&self.gateway);
        if settings.model.is_none() {
            if let Some(role) = catalog.roles.iter().find(|role| role.name == "default")
                .filter(|role| catalog.models.iter().any(|model| model.id == role.model)) {
                settings.thinking = Some(normalized_thinking(&catalog, Some(&role.model), settings.thinking.as_deref()));
                settings.model = Some("@default".into());
            }
        }
        if !settings.model.as_deref().is_some_and(|model| model.starts_with('@')) {
            settings.thinking = Some(normalized_thinking(&catalog, settings.model.as_deref(), settings.thinking.as_deref()));
        }
        if settings.model.as_deref() == Some("auto") {
            settings.prewalk.get_or_insert_with(Default::default).enabled = Some(false);
        }
        Ok(settings)
    }

    async fn effort_catalog(&self) -> Result<ui::ModelCatalog> {
        let runtime = self.self_weak.upgrade().ok_or_else(|| Failure::unavailable("gateway.catalog_unavailable"))?;
        tokio::task::spawn_blocking(move || crate::gateway::omp_projection::picker(&runtime.gateway))
            .await.map_err(|_| Failure::unavailable("gateway.catalog_unavailable"))
    }

    async fn effective_model(
        &self,
        profile: &str,
        working_dir: &std::path::Path,
        model: Option<&str>,
        catalog: &ui::ModelCatalog,
    ) -> Result<(Option<String>, Option<String>)> {
        match model {
            Some("auto") => Err(Failure::conflict("auto_model.pending", "Submit the first prompt to resolve Auto Inference, or choose a model manually before starting the native session.")),
            Some(selector) if selector.starts_with('@') => {
                if let Some(role) = catalog.roles.iter().find(|role| role.name == selector.trim_start_matches('@')) {
                    return Ok((Some(role.model.clone()), Some(role.thinking.clone().unwrap_or_else(|| "auto".into()))));
                }
                let launcher = self.profile_launcher(profile)?;
                let catalog = noli_adapter_omp::read_catalog(&launcher, working_dir.to_owned(), Duration::from_secs(30)).await
                    .map_err(|message| Failure::other(ui::ErrorClass::Unavailable, "model.workspace_roles", message))?;
                let role = catalog.roles.iter().find(|role| role.name == selector.trim_start_matches('@'))
                    .ok_or_else(|| Failure::input("model.unknown_role", "This workspace has no available native model for the selected role."))?;
                Ok((Some(role.model.clone()), role.thinking.clone()))
            }
            Some(model) => {
                validate_model(model)?;
                // Native roles retain a private provider identity, and a managed
                // model's transport provider follows the accounts serving it (a
                // Codex subscription or an OpenAI API key): the model id is the
                // identity. Effort support belongs to the concrete catalog model.
                let concrete = crate::gateway::omp_projection::catalog_option(catalog, model)
                    .map_or(model, |entry| entry.id.as_str());
                Ok((Some(concrete.to_owned()), None))
            }
            None => Ok(catalog.roles.iter().find(|role| role.name == "default")
                .map_or((None, None), |role| (Some(role.model.clone()), None))),
        }
    }

    async fn effective_thinking(&self, profile: &str, working_dir: &std::path::Path, model: Option<&str>, selected: Option<&str>) -> Result<String> {
        let catalog = self.effort_catalog().await?;
        let (concrete, suffix) = self.effective_model(profile, working_dir, model, &catalog).await?;
        Ok(normalized_thinking(&catalog, concrete.as_deref(), selected.or(suffix.as_deref())))
    }

    fn live_effort_model(sup: &Supervisor) -> Option<String> {
        let state = sup.state.lock();
        if state.live.process != ui::ProcessState::Live {
            return None;
        }
        state.live.statuses.iter().find(|status| status.key == "noli.prewalk-implementation")
            .map(|status| status.text.clone())
            .or_else(|| state.live.session.as_ref().and_then(|session| session.model.as_ref()).map(|model| model.id.clone()))
    }

    /// The selector a newly bound native session of `thread` is expected to
    /// request: the model its process reports, else the launch's resolved one.
    pub(crate) fn managed_session_model(&self, thread: &str) -> Option<String> {
        let sup = self.sessions.lock().get(thread).cloned()?;
        let live = sup.state.lock().live.session.as_ref()
            .and_then(|session| session.model.as_ref()).map(|model| model.id.clone());
        live.or_else(|| sup.gateway_model.lock().clone())
    }

    pub(crate) fn supervisor(self: &Arc<Self>, thread: &str) -> Arc<Supervisor> {
        let mut sessions = self.sessions.lock();
        if let Some(s) = sessions.get(thread) {
            return s.clone();
        }
        let gateway_binding = Arc::new(Mutex::new(BindingId::generate()));
        let context_dir = Arc::new(Mutex::new(None));
        let agent = (self.factory)(Arc::new(ThreadLauncher {
            runtime: Arc::downgrade(self),
            thread: thread.to_owned(),
            binding: gateway_binding.clone(),
            context_dir: context_dir.clone(),
        }));
        let events = agent.events();
        let supervisor = Arc::new(Supervisor {
            agent,
            action: Arc::new(tokio::sync::Mutex::new(())),
            acceptance: tokio::sync::Mutex::new(false),
            execution_settings: Mutex::new(None),
            launch_cancel: Mutex::new(tokio_util::sync::CancellationToken::new()),
            stop_pending: AtomicU64::new(0),
            stop_finished: tokio::sync::Notify::new(),
            preparing: AtomicBool::new(false),
            restoring: AtomicBool::new(false),
            #[cfg(test)]
            task_publication: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            prompt_admission_gate: Mutex::new(None),
            #[cfg(test)]
            cold_preparation_gate: Mutex::new(None),
            #[cfg(test)]
            admission_activity: watch::channel(None).0,
            activation: Arc::new(tokio::sync::RwLock::new(())),
            ended: tokio::sync::watch::channel(0).0,
            ownership: watch::channel(0).0,
            synchronized: watch::channel(0).0,
            synchronization: tokio::sync::Mutex::new(()),
            next_sync: AtomicU64::new(1),
            gateway_binding,
            gateway_model: Mutex::new(None),
            context_dir,
            switched: tokio::sync::Notify::new(),
            progress: Arc::new(tokio::sync::Notify::new()),
            children_changed: Arc::new(tokio::sync::Notify::new()),
            child_wake_changed: Arc::new(tokio::sync::Notify::new()),
            #[cfg(test)]
            child_worker_iterations: std::sync::atomic::AtomicUsize::new(0),
            child_cancel: tokio_util::sync::CancellationToken::new(),
            child_capture: Arc::new(tokio::sync::Mutex::new(())),
            #[cfg(test)]
            child_save_hold: Mutex::new(None),
            capture_preempt: Mutex::new(tokio_util::sync::CancellationToken::new()),
            abandoned_generation: Mutex::new(None),
            switch_settling: watch::channel(false).0,
            child_latest: Mutex::new(HashMap::new()),
            child_partial: Mutex::new(HashMap::new()),
            child_rejections: Mutex::new(child_history::ChildRejections::default()),
            state: Mutex::new(Session {
                generation: 0,
                binding: None,
                attachment_calls: HashMap::new(),
                reference_calls: HashMap::new(),
                forge_read_grants: forge_read_grants::ReadGrants::default(),
                forge_read_cursors: forge_read_tools::ReadCursors::default(),
                pending_switch: None,
                live: empty_live(),
                running: false,
                directive_turn: None,
                maintenance: false,
                committing: false,
                pending_settlement: false,
                admission_unknown: false,
                stopping: false,
                cancelling: 0,
                admissions: 0,
                branching: false,
                progress_published: false,
                progress_dirty: None,
                title_renamed: false,
                child_turns: 0,
                starting: false,
                failed: false,
                activity: ui::ThreadActivity::Idle,
                agent_counts: (0, 0),
                last_error: None,
                applied_settings: None,
                input_epoch: 0,
                advisor_messages: HashSet::new(),
                uncertain_turns: HashSet::new(),
                started_turn: None,
                finish: None,
                finish_worker: false,
            }),
        });
        sessions.insert(thread.into(), supervisor.clone());
        self.spawn_child_capture(thread, &supervisor);
        let weak = Arc::downgrade(self);
        let sup = Arc::downgrade(&supervisor);
        let thread = thread.to_owned();
        let progress = supervisor.progress.clone();
        tokio::spawn(async move {
            let mut events = events;
            let mut progress_tick: Option<tokio::time::Interval> = None;
            // Reuse the allocation, and bound each blocking turn so a hot
            // native stream cannot monopolize a worker or its identity lease.
            let mut ready = VecDeque::new();
            loop {
                let armed = progress_tick.is_some();
                let tick = async {
                    match progress_tick.as_mut() {
                        Some(tick) => { tick.tick().await; }
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    event = events.next() => {
                        let Some(event) = event else { break; };
                        let Some(supervisor) = sup.upgrade() else { break; };
                        ready.reserve(64);
                        ready.push_back(event);
                        let mut ended = false;
                        while ready.len() < 64 {
                            match events.next().now_or_never() {
                                Some(Some(event)) => ready.push_back(event),
                                Some(None) => { ended = true; break; }
                                None => break,
                            }
                        }
                        // The job owns the identity lease even if its async
                        // caller is cancelled. Retries retain it across backoff;
                        // no later event can pass an uncommitted history entry.
                        let mut activation = supervisor.activation.clone().read_owned().await;
                        let mut pending = ready.pop_front();
                        let mut reported = false;
                        let mut backoff = Duration::from_millis(250);
                        let mut attempts = 0;
                        loop {
                            let Some(runtime) = weak.upgrade() else { return; };
                            let owner = supervisor.clone();
                            let owned_thread = thread.clone();
                            let job = tokio::task::spawn_blocking(move || {
                                let thread = owned_thread;
                                let supervisor = owner;
                                let mut retry = false;
                                while let Some(event) = pending.as_ref() {
                                    let abandoned = *supervisor.abandoned_generation.lock();
                                    let skip = abandoned.is_some_and(|generation| generation == supervisor.state.lock().generation)
                                        && matches!(event, AgentEvent::HistoryAppended { .. } | AgentEvent::HistoryLeafChanged { .. } | AgentEvent::Synchronized { .. });
                                    // Never save history past an abandoned entry.
                                    if !skip && let Err(error) = runtime.consume_recoverable(&thread, &supervisor, &mut pending) {
                                        if !reported {
                                            runtime.diagnostic_failure(Some(&thread), ui::DiagnosticsOperation::AgentEventPersist, &error);
                                            tracing::error!(thread_id = %thread, error = %error, "agent event could not be applied");
                                            runtime.emit_live(&thread, ui::LiveEvent::Notice {
                                                level: ui::NoticeLevel::Error,
                                                message: "An agent event could not be saved. See the server log.".into(),
                                                source: None,
                                            });
                                            reported = true;
                                        }
                                        if matches!(pending.as_ref(), Some(AgentEvent::HistoryAppended { .. } | AgentEvent::HistoryLeafChanged { .. })) {
                                            attempts += 1;
                                            if attempts < EVENT_RETRY_ATTEMPTS {
                                                retry = true;
                                                break;
                                            }
                                            tracing::error!(thread_id = %thread, error = %error, attempts, "agent history could not be saved; stopping the agent");
                                            runtime.abandon_generation(&thread, &supervisor);
                                        }
                                    }
                                    pending = ready.pop_front();
                                    reported = false;
                                    attempts = 0;
                                    backoff = Duration::from_millis(250);
                                }
                                (ready, pending, activation, reported, attempts, backoff, retry)
                            });
                            let retry;
                            (ready, pending, activation, reported, attempts, backoff, retry) = match job.await {
                                Ok(result) => result,
                                Err(error) => {
                                    tracing::error!(thread_id = %thread, %error, "native event worker failed");
                                    return;
                                }
                            };
                            if !retry { break; }
                            tokio::select! {
                                () = tokio::time::sleep(backoff) => {},
                                () = supervisor.child_cancel.cancelled() => return,
                            }
                            backoff = (backoff * 2).min(EVENT_RETRY_MAX);
                        }
                        if ended { break; }
                    }
                    () = progress.notified(), if !armed => {
                        let Some(supervisor) = sup.upgrade() else { break; };
                        // A stale wakeup for progress already published.
                        let Some(since) = supervisor.state.lock().progress_dirty else { continue; };
                        let period = Duration::from_secs(1);
                        let mut tick = tokio::time::interval_at(since + period, period);
                        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                        progress_tick = Some(tick);
                    }
                    () = tick => {
                        let (Some(runtime), Some(supervisor)) = (weak.upgrade(), sup.upgrade()) else { break; };
                        #[cfg(test)]
                        runtime.progress_wakeups.fetch_add(1, Ordering::Relaxed);
                        let progress = {
                            let mut state = supervisor.state.lock();
                            state.progress_dirty.is_some().then(|| state.work_event())
                        };
                        match progress {
                            Some(progress) => runtime.emit_live(&thread, progress),
                            // Nothing new for a full period: park.
                            None => progress_tick = None,
                        }
                    }
                }
            }
        });
        supervisor
    }

    /// A thread's supervisor, once the thread is known to exist. The lookup
    /// is one short read that never waits for WAL reclamation
    /// (`Core::preempting`), so no command waits behind it at its first step.
    fn thread_supervisor(self: &Arc<Self>, thread: &str) -> Result<Arc<Supervisor>> {
        self.core.preempting(|| self.core.thread(&ThreadId::new(thread)))?;
        Ok(self.supervisor(thread))
    }

    /// Accepts a command on the blocking pool, never on an async worker
    /// (PERFORMANCE.md sections 1 and 4): checks the thread exists, takes its
    /// acceptance lock, then runs `accept` with the lock's executor flag. Its
    /// reads never wait for WAL reclamation (`Core::preempting`), so neither
    /// it nor a Stop waiting for the same lock waits behind one. Once started
    /// it runs to the end even if the caller stops waiting.
    async fn accept_blocking<R: Send + 'static>(
        self: &Arc<Self>,
        thread: &str,
        accept: impl FnOnce(&Arc<Self>, &str, &Arc<Supervisor>, &mut bool) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let runtime = self.clone();
        let thread = thread.to_owned();
        tokio::task::spawn_blocking(move || runtime.core.clone().preempting(|| {
            let sup = runtime.thread_supervisor(&thread)?;
            let mut running = sup.acceptance.blocking_lock();
            accept(&runtime, &thread, &sup, &mut running)
        })).await.map_err(|_| Failure::internal("command.accept", "Command acceptance worker failed."))?
    }

    /// Supervisors retained in the map (issue #43 probe).
    #[cfg(test)]
    pub(crate) fn supervisor_count(&self) -> usize {
        self.sessions.lock().len()
    }

    pub fn live(&self, thread: &str) -> ui::LiveState {
        let mut live = self
            .sessions
            .lock()
            .get(thread)
            .map(|s| s.state.lock().live.clone())
            .unwrap_or_else(empty_live);
        if live.subagents.is_empty() {
            let id = ThreadId::new(thread);
            if let Ok(summary) = self.core.thread(&id) {
                if let Some(binding) = summary.binding_id {
                    if let Ok(Some(mut roster)) = self.core.child_roster(&id, &BindingId::new(binding)) {
                        for child in &mut roster.agents { child.live = false; child.streaming = false; }
                        live.subagents = roster.agents.clone();
                        live.agent_controls = Some(roster);
                    }
                }
            }
        }
        live.progress_observed_ms = Some(crate::reactor::now_ms());
        live
    }

    /// The live child roster, whole: what a client without roster deltas gets
    /// in place of each `subagents_changed` (see `Projection::roster_deltas`).
    /// `None` once the thread's session is gone.
    pub fn subagents(&self, thread: &str) -> Option<Vec<ui::Subagent>> {
        self.sessions.lock().get(thread).map(|s| s.state.lock().live.subagents.clone())
    }

    /// Applies a roster change and publishes its event while the state lock
    /// is held. Deltas don't repair each other, so clients must apply them in
    /// the order the server did: native progress, bridge pushes, `agents.list`
    /// reads, process end and session switches never interleave between the
    /// two. Publishing only hands the event to the hub's broadcast channel.
    fn publish_roster<T>(&self, thread: &str, sup: &Supervisor, apply: impl FnOnce(&mut ui::LiveState) -> (Option<ui::LiveEvent>, T)) -> T {
        let mut state = sup.state.lock();
        let (event, value) = apply(&mut state.live);
        if let Some(event) = event {
            self.emit_live(thread, event);
        }
        value
    }

    /// Puts the runtime's activity and live child counts on a summary read from the core.
    pub(crate) fn overlay(&self, mut summary: ui::ThreadSummary) -> Result<ui::ThreadSummary> {
        let live = self
            .sessions
            .lock()
            .get(&summary.id)
            .map(|s| {
                let state = s.state.lock();
                (state.activity, state.agent_counts())
            });
        let activity = live.map(|(activity, _)| activity);
        (summary.active_agent_count, summary.waiting_agent_count) =
            live.map(|(_, counts)| counts).unwrap_or_default();
        summary.activity = match activity {
            Some(activity) => activity,
            None if self.core.last_turn_failed(&ThreadId::new(&summary.id))? => {
                ui::ThreadActivity::Failed
            }
            None => ui::ThreadActivity::Idle,
        };
        Ok(summary)
    }

    pub fn summary(&self, thread: &str) -> Result<ui::ThreadSummary> {
        self.overlay(self.core.thread(&ThreadId::new(thread))?)
    }

    pub fn project(&self, id: &str) -> Result<ui::Project> {
        Ok(self.core.project(&noli_core::ProjectId::new(id))?)
    }

    /// Every project and every inbox thread (archived ones excluded).
    pub fn inbox(&self) -> Result<(Vec<ui::Project>, Vec<ui::ThreadSummary>)> {
        let projects = self.core.list_projects()?;
        let mut threads = Vec::new();
        for summary in self.core.list_threads()? {
            let id = ThreadId::new(&summary.id);
            match self.overlay(summary) {
                Ok(summary) => threads.push(summary),
                Err(Failure::Core(CoreError::UnknownThread(_)))
                    if self.core.thread_deleted(&id)? => {}
                Err(e) => return Err(e),
            }
        }
        Ok((projects, threads))
    }

    pub fn thread_snapshot(&self, thread: &str) -> Result<ui::ThreadSnapshot> {
        let id = ThreadId::new(thread);
        let (summary, items, before, position) = self.core.snapshot(&id)?;
        // Marks for the prompts before the window, from the binding that window shows.
        let turns = match &before {
            Some(before) => self.core.turn_marks(&id, summary.binding_id.as_deref(), before)?,
            None => Vec::new(),
        };
        Ok(ui::ThreadSnapshot {
            thread: self.overlay(summary)?,
            items,
            before,
            position,
            live: self.live(thread),
            queued: self.core.message_queue(&id)?,
            turns,
        })
    }

    /// Reads retain Core's committed summary/rows/head boundary. The permit
    /// stays with the blocking job even if its caller cancels; queued callers
    /// can be dropped without starting work. No additional DB connection.
    pub(crate) async fn transcript_read<T: Send + 'static>(
        self: &Arc<Self>,
        read: impl FnOnce(&Self) -> T + Send + 'static,
    ) -> Result<T> {
        let permit = self.transcript_gate.clone().acquire_owned().await
            .map_err(|error| Failure::internal("transcript.task", error.to_string()))?;
        let runtime = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            read(&runtime)
        }).await.map_err(|error| Failure::internal("transcript.task", error.to_string()))
    }

    fn emit_live(&self, thread: &str, event: ui::LiveEvent) {
        self.schedule_thread_event(thread, &event);
        (self.live_sink)(thread, event);
    }

    /// Storage failure is sticky in the diagnostics log, so every later write
    /// fails the same way; warn once, then hourly (PERFORMANCE.md §10).
    pub(crate) fn record_diagnostic(&self, event: ui::DiagnosticsEvent) {
        if let Err(error) = self.diagnostics.record(event)
            && self.warnings.allow("diagnostics.write", &error.to_string())
        {
            tracing::warn!(error = %error, "Diagnostic write failed");
        }
    }

    /// Gives up on a process generation whose history cannot be saved. Fails
    /// closed without storage: the generation is blocked in memory at once
    /// (no further native execution, skipped history, cancelled launches) and
    /// stopped directly through the adapter. Durable queue holds are best
    /// effort. A confirmed stop and a failed stop are announced separately.
    fn abandon_generation(self: &Arc<Self>, thread: &str, sup: &Arc<Supervisor>) {
        let generation = {
            let mut state = sup.state.lock();
            state.stopping = true;
            state.input_epoch += 1;
            state.generation
        };
        *sup.abandoned_generation.lock() = Some(generation);
        sup.launch_cancel.lock().cancel();
        let runtime = self.clone();
        let thread = thread.to_owned();
        let sup = sup.clone();
        tokio::spawn(async move {
            if let Err(error) = runtime.core.decide(&ThreadId::new(&thread), &[
                DecidedEvent::EffectsHeld, DecidedEvent::MessageQueueHeld { reason: ui::QueueHold::Failed },
            ]) {
                tracing::error!(thread_id = %thread, %error, "queue hold could not be saved after a history failure; execution stays blocked in memory");
            }
            match sup.agent.execute(Operation::Stop).await {
                Ok(_) => {}
                Err(p::AgentError::Conflict { message }) if message == "not_running" => {}
                Err(error) => {
                    tracing::error!(thread_id = %thread, error = %agent_error_text(&error), "agent could not be stopped after a history failure");
                    runtime.emit_live(&thread, ui::LiveEvent::Notice {
                        level: ui::NoticeLevel::Error,
                        message: "Agent history could not be saved and the agent could not be stopped. Noli sends it nothing further; restart Noli to recover. Resume continues from the last saved message.".into(),
                        source: None,
                    });
                    return;
                }
            }
            // As after a user Stop, a later explicit launch may proceed.
            *sup.launch_cancel.lock() = tokio_util::sync::CancellationToken::new();
            // The exit event may not be savable either: record the stop in memory.
            let exited = {
                let mut state = sup.state.lock();
                let current = state.generation == generation && state.live.process == ui::ProcessState::Live;
                if current {
                    state.running = false;
                    state.live.process = ui::ProcessState::Exited;
                }
                current
            };
            if exited {
                runtime.release(&thread);
                runtime.emit_live(&thread, ui::LiveEvent::Process { state: ui::ProcessState::Exited, detail: None });
            }
            runtime.emit_live(&thread, ui::LiveEvent::Notice {
                level: ui::NoticeLevel::Error,
                message: "Agent history could not be saved, so the agent was stopped. Resume continues from the last saved message.".into(),
                source: None,
            });
        });
    }

    /// Native execution is refused for a generation abandoned after a history
    /// failure, whether or not its stop could be recorded.
    fn ensure_not_abandoned(sup: &Supervisor) -> Result<()> {
        let abandoned = *sup.abandoned_generation.lock();
        let state = sup.state.lock();
        if abandoned == Some(state.generation) && state.live.process == ui::ProcessState::Live {
            return Err(Failure::conflict("history_unsaved", "Agent history could not be saved, so this session accepts no further work. Resume once it has stopped, or restart Noli."));
        }
        Ok(())
    }

    /// Waits until no branch/session switch is settling. Never call it while
    /// holding the action lock: a switch settles with the lock released.
    async fn switch_settled(sup: &Supervisor) {
        let mut settling = sup.switch_settling.subscribe();
        let _ = settling.wait_for(|settling| !*settling).await;
    }

    /// A switch may begin after a coordinator snapshot has been released.
    /// Refuse stale execution rather than waiting with the action lock held.
    fn ensure_settled(sup: &Supervisor) -> Result<()> {
        let settling = *sup.switch_settling.borrow();
        if settling {
            return Err(Failure::conflict("session_switching", "The session is switching; try again once it has finished."));
        }
        Ok(())
    }

    /// Like `lock_settled`, for callers that defer instead of waiting.
    pub(crate) fn try_lock_settled(sup: &Supervisor) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        if *sup.switch_settling.borrow() { return None; }
        let guard = sup.action.try_lock().ok()?;
        (!*sup.switch_settling.borrow()).then_some(guard)
    }

    /// Takes the thread's action lock once no switch is settling. The wait
    /// happens outside the lock, so reads and other lock users proceed while
    /// a switch awaits its events; settlement is rechecked under the lock,
    /// and callers read binding and generation only afterwards.
    pub(crate) async fn lock_settled(sup: &Supervisor) -> tokio::sync::MutexGuard<'_, ()> {
        loop {
            Self::switch_settled(sup).await;
            let guard = sup.action.lock().await;
            if !*sup.switch_settling.borrow() { return guard; }
        }
    }

    async fn lock_settled_owned(sup: &Supervisor) -> tokio::sync::OwnedMutexGuard<()> {
        loop {
            Self::switch_settled(sup).await;
            let guard = sup.action.clone().lock_owned().await;
            if !*sup.switch_settling.borrow() { return guard; }
        }
    }

    /// Returns whether publication-visible activity changed, excluding child counts.
    fn refresh_activity(&self, thread: &str, sup: &Supervisor) -> Result<bool> {
        self.refresh_activity_with(thread, sup, None)
    }

    /// Like `refresh_activity`; with `retry`, a busy durable touch is retried
    /// (bounded backoff) until `retry` is cancelled. Each attempt already waits
    /// Core's busy timeout, so only blocking-pool callers that hold no
    /// coordinator lock may pass one (PERFORMANCE.md section 3).
    pub(super) fn refresh_activity_with(&self, thread: &str, sup: &Supervisor, retry: Option<(&tokio_util::sync::CancellationToken, u32)>) -> Result<bool> {
        let id = ThreadId::new(thread);
        let inputs = self.core.has_live_inputs(&id)?;
        let last_failed = self.core.last_turn_failed(&id)?;
        let accepted_prompt = self.core.has_dispatchable_accepted_prompt(&id)?;
        let (changed, activity_changed, quiesced) = {
            let mut s = sup.state.lock();
            // Wait tools retain the active-work checkout hold, but are not foreground work.
            let waiting = !s.starting && !inputs && s.waiting();
            let activity = if s.starting {
                ui::ThreadActivity::Starting
            } else if inputs {
                ui::ThreadActivity::NeedsInput
            } else if s.active_work() && !waiting {
                ui::ThreadActivity::Running
            } else if accepted_prompt {
                ui::ThreadActivity::Starting
            } else if waiting || self.task_watchers.agent_waiting(thread) {
                ui::ThreadActivity::Waiting
            } else if s.unsettled() {
                // The turn ended; only native settlement is outstanding.
                ui::ThreadActivity::Settling
            } else if s.failed || last_failed {
                ui::ThreadActivity::Failed
            } else {
                ui::ThreadActivity::Idle
            };
            let counts = s.agent_counts();
            let activity_changed = s.activity != activity;
            let changed = activity_changed || s.agent_counts != counts;
            let quiesced = activity_changed
                && matches!(activity, ui::ThreadActivity::Idle | ui::ThreadActivity::Failed);
            s.agent_counts = counts;
            s.activity = activity;
            (changed, activity_changed, quiesced)
        };
        if changed {
            let mut backoff = Duration::from_millis(25);
            let mut retries = retry.map_or(0, |(_, retries)| retries);
            let cancelled = || retry.is_some_and(|(cancel, _)| cancel.is_cancelled());
            loop {
                match self.core.touch_thread(&id) {
                    Err(error) if retries > 0 && error.retry() == ui::Retry::Now && !cancelled() => {
                        retries -= 1;
                        // Short slices, so a cancelled launch stops waiting promptly.
                        let until = std::time::Instant::now() + backoff;
                        while !cancelled() && std::time::Instant::now() < until {
                            std::thread::sleep(Duration::from_millis(10).min(until.saturating_duration_since(std::time::Instant::now())));
                        }
                        if cancelled() { return Err(error.into()); }
                        backoff = (backoff * 4).min(Duration::from_secs(1));
                    }
                    result => { result?; break; }
                }
            }
        }
        // Native quiescence can arrive after the turn/settlement events that
        // already requested a refresh (a late bridge work snapshot or session
        // state). Re-check settlement eligibility at that exact transition
        // rather than waiting for the next periodic sweep.
        if quiesced {
            self.reactor.request_fresh(thread);
            if sup.state.lock().activity == ui::ThreadActivity::Idle { self.wake_message_queue(thread); }
        }
        Ok(activity_changed)
    }

    pub(crate) async fn restore_workspace(self: &Arc<Self>, summary: &ui::ThreadSummary) -> Result<()> {
        let sup = self.supervisor(&summary.id);
        let _restoring = sup.prepare_workspace().await?;
        let _admission = {
            let (_projects, [location]) = self.lock_projects_resolved([&summary.workspace.path]).await?;
            self.ensure_not_cleaning(location.as_deref())?;
            self.hold_admission(&summary.id, &sup)
        };
        self.restore_workspace_files(summary).await
    }

    fn native_pending_failure(&self, profile: &str, keys: &[String]) -> Failure {
        let privacy = keys.iter().any(|key| key == "dev.autoqaConsent");
        Failure::other(ui::ErrorClass::Unavailable, "native.pending", format!(
            "Native settings on machine {} (profile {profile}) block a new session: {}. Select that machine in Settings{} and refresh, then explicitly save the affected setting to adopt or replace its native value.",
            self.identity.server_id, keys.join(", "),
            if privacy { " > General > Privacy > Tool issue reporting (other keys: Oh My Pi > Advanced native settings; routing: Models & accounts)" } else { " > Oh My Pi > Advanced native settings (routing: Models & accounts)" },
        ))
    }

    async fn ensure_live(self: &Arc<Self>, thread: &str, sup: &Arc<Supervisor>) -> Result<()> {
        let runtime = self.clone();
        let owned_thread = thread.to_owned();
        let mut current = tokio::task::spawn_blocking(move || {
            runtime.ensure_task_dispatch(&owned_thread)?;
            runtime.core.thread(&ThreadId::new(&owned_thread)).map_err(Failure::from)
        }).await.map_err(|_| Failure::internal("launch.admission", "Launch admission worker failed."))??;
        let launch_cancel = sup.launch_cancel.lock().clone();
        let id = ThreadId::new(thread);
        if let Some(settings) = sup.execution_settings.lock().clone() { current.settings = settings; }
        if current.settings.model.as_deref() == Some("auto") {
            let current_id = id.clone();
            return Err(if self.queue_core(move |core| core.has_turns(&current_id)).await? || current.presentation.auto_model.is_some() {
                Failure::conflict("auto_model.locked", "This existing conversation still has unresolved Auto Inference. Choose a concrete model manually before resuming.")
            } else {
                Failure::conflict("auto_model.pending", "Auto Inference selects on the first prompt only. Submit a prompt or choose a model manually before starting this native session.")
            });
        }
        if let Some(decision) = &current.presentation.auto_model
            && current.settings.model.as_deref() == Some(decision.model.as_str())
            && current.settings.thinking.as_deref() == Some(decision.thinking.as_str())
        {
            let runtime = self.clone();
            let decision = decision.clone();
            tokio::task::spawn_blocking(move || crate::auto_model::validate_saved(&runtime.gateway, &decision, 0, 0)).await.map_err(|_| Failure::unavailable("auto_model.policy"))??;
        }
        Self::ensure_settled(sup)?;
        Self::ensure_not_abandoned(sup)?;
        if sup.state.lock().live.process == ui::ProcessState::Live {
            return Ok(());
        }
        let _preparing = sup.prepare(&sup.preparing).await?;
        if sup.state.lock().live.process == ui::ProcessState::Live { return Ok(()); }
        // Retry pending native state before foreground/project admission. A new
        // merge or profile change is checked under projects -> profiles order.
        let (_projects, profiles, summary, profile) = loop {
            let current_id = id.clone();
            let summary = self.queue_core(move |core| core.thread(&current_id)).await?;
            let profile = summary.settings.profile.as_deref().unwrap_or("default").to_owned();
            let runtime = self.clone();
            let launch_profile = profile.clone();
            tokio::task::spawn_blocking(move || runtime.profile_launcher(&launch_profile)).await
                .map_err(|_| Failure::internal("launch.profile", "Profile preparation worker failed."))??;
            if self.native_settings.status().await.pending_profiles.contains(&profile) {
                let refreshed = self.refresh_native_settings(&profile, false).await;
                let blockers = self.native_settings.session_blockers(&profile).await;
                if !blockers.is_empty() { return Err(self.native_pending_failure(&profile, &blockers)); }
                refreshed?;
            }
            let current_id = id.clone();
            let mut current = self.queue_core(move |core| core.thread(&current_id)).await?;
            if let Some(settings) = sup.execution_settings.lock().clone() { current.settings = settings; }
            let projects = self.projects_gate.lock().await;
            let profiles = self.profile_gate.lock().await;
            let current_profile = current.settings.profile.as_deref().unwrap_or("default");
            if current_profile != profile || !self.native_settings.session_blockers(&profile).await.is_empty() {
                drop(profiles);
                drop(projects);
                continue;
            }
            break (projects, profiles, current, profile);
        };
        // The profile gate protects launch identity, not the launch itself:
        // the profile, its pending native state and its launcher were checked
        // above. Holding it across workspace restore, model resolution and the
        // OMP spawn serialized every cold start behind the slowest one. Provider
        // edits during the spawn behave as if they landed just after a launch
        // (running sessions are never reconfigured). Automatic Start's Stop is
        // fenced at token publication by `DispatcherFencedBinding`.
        drop(profiles);
        if summary.state == ui::ThreadState::Archived {
            return Err(Failure::conflict(
                "thread_archived",
                "This thread is archived.",
            ));
        }
        // Admission excludes cleanup without retaining the global projects
        // coordinator during database reads, workspace restore or native work.
        let _preparation = self.hold_admission(thread, sup);
        drop(_projects);
        // Preparation is single-flight, but no publication barrier covers its I/O.
        #[cfg(test)]
        {
            let gate = sup.cold_preparation_gate.lock().take();
            if let Some((entered, release)) = gate {
                entered.notify_one();
                release.acquire().await.expect("cold preparation gate").forget();
            }
        }
        self.restore_workspace(&summary).await?;
        let current_id = id.clone();
        let (binding, mut history_before, last_generation) = self.queue_core(move |core| {
            let binding = core.latest_binding(&current_id)?;
            // The newest recorded entries: the agent resumes after the newest
            // one it still has (it can lose entries it never persisted).
            let recent = binding.as_ref().map(|binding| core.recent_entries(&current_id, &binding.id, 128)).transpose()?.unwrap_or_default();
            Ok((binding, recent, core.last_generation(&current_id)?))
        }).await?;
        let history_since = history_before.pop();
        // A lost binding is still resumed. The adapter reports a session that is
        // really gone (a missing file, or OMP resuming another session), and
        // bindings an earlier build marked lost after a transient launch
        // failure recover on their next launch.
        // Resolve selections on every launch: resumed native history can
        // otherwise retain the old model after a role change or default reset.
        let catalog = self.effort_catalog().await?;
        let (concrete_model, role_thinking) = self.effective_model(&profile, std::path::Path::new(&summary.workspace.path), summary.settings.model.as_deref(), &catalog).await?;
        let thinking = normalized_thinking(&catalog, concrete_model.as_deref(), summary.settings.thinking.as_deref().or(role_thinking.as_deref()));
        let role_name = summary.settings.model.as_deref()
            .filter(|selector| selector.starts_with('@')).map(|selector| selector.trim_start_matches('@'))
            .or_else(|| summary.settings.model.is_none().then_some("default"));
        let native_model = role_name.and_then(|name| catalog.roles.iter().find(|role| role.name == name))
            .and_then(|role| crate::gateway::omp_projection::native_role_selector(&role.name, &role.model));
        let activation = sup.activation.write().await;
        Self::ensure_not_abandoned(sup)?;
        if sup.state.lock().live.process == ui::ProcessState::Live { return Ok(()); }
        *sup.gateway_binding.lock() = binding
            .as_ref()
            .map_or_else(BindingId::generate, |binding| binding.id.clone());
        let launch_generation = {
            let mut s = sup.state.lock();
            s.generation = s.generation.max(last_generation) + 1;
            s.starting = true;
            s.failed = false;
            s.last_error = None;
            s.live = empty_live();
            s.progress_dirty = None;
            s.progress_published = false;
            s.live.process = ui::ProcessState::Starting;
            s.binding = binding.as_ref().map(|b| b.id.clone());
            sup.ownership_changed();
            s.generation
        };
        let launch_binding = sup.gateway_binding.lock().clone();
        self.emit_live(
            thread,
            ui::LiveEvent::Process {
                state: ui::ProcessState::Starting,
                detail: None,
            },
        );
        // The durable Starting write may wait out a busy database (bounded
        // retries). It runs without the publication barrier, so exits, switches
        // and Stop are never held behind it, and Stop ends the wait (#274).
        drop(activation);
        let durable = tokio::select! {
            biased;
            () = launch_cancel.cancelled() => Err(Failure::conflict("launch.stopped", "Session startup was held by Stop. Resume the queue to continue.")),
            result = self.launch_activity(thread, &launch_cancel) => result,
        };
        let activation = sup.activation.write().await;
        Self::ensure_not_abandoned(sup)?;
        // Publication fence: continue only if no other activation replaced this
        // launch's generation or binding while the barrier was released.
        let current_binding = *sup.gateway_binding.lock() == launch_binding;
        let current = current_binding && {
            let s = sup.state.lock();
            s.generation == launch_generation && s.starting && s.live.process == ui::ProcessState::Starting
        };
        if let Err(error) = durable {
            if current { sup.state.lock().starting = false; }
            return Err(error);
        }
        if !current {
            return Err(Failure::conflict("launch.superseded", "Another session change replaced this startup. Try again."));
        }
        let mut applied_settings = summary.settings.clone();
        applied_settings.thinking = Some(thinking.clone());
        *sup.gateway_model.lock() = concrete_model.clone();
        let config = p::SessionConfig {
            working_dir: PathBuf::from(&summary.workspace.path),
            env: Vec::new(),
            approval: approval(summary.settings.approval),
            model: native_model.or(concrete_model),
            thinking: Some(thinking),
        };
        let op = match &binding {
            Some(b) => Operation::Resume {
                config,
                handle: b.handle.clone(),
                history_since,
                history_before,
            },
            None => Operation::Start { config },
        };
        let result = tokio::select! {
            biased;
            () = launch_cancel.cancelled() => {
                // Launch owns a kill-on-drop child until publication. Stop also
                // cleans the adapter slot if publication raced cancellation.
                sup.state.lock().starting = false;
                return Err(Failure::conflict("launch.stopped", "Session startup was held by Stop. Resume the queue to continue."));
            }
            result = sup.agent.execute(op) => result,
        };
        match result {
            Ok(OperationResult::Started {
                session,
                handle,
                capabilities,
            }) => {
                let binding_id = sup.gateway_binding.lock().clone();
                let activation_id = id.clone();
                let event = DecidedEvent::BindingActivated {
                    binding_id: binding_id.clone(), session, handle, parent: None, branched_from: None,
                };
                self.queue_core(move |core| core.decide(&activation_id, &[event])).await?;
                let available = capabilities_ui(&capabilities);
                {
                    let mut s = sup.state.lock();
                    s.binding = Some(binding_id);
                    sup.ownership_changed();
                    s.starting = false;
                    s.live.process = ui::ProcessState::Live;
                    s.live.capabilities = available.clone();
                    s.applied_settings = Some(applied_settings);
                }
                sup.child_latest.lock().clear();
                sup.child_partial.lock().clear();
                sup.child_rejections.lock().clear();
                sup.children_changed.notify_one();
                self.emit_live(
                    thread,
                    ui::LiveEvent::Process {
                        state: ui::ProcessState::Live,
                        detail: None,
                    },
                );
                self.emit_live(thread, ui::LiveEvent::Capabilities { available });
                self.queue_activity(thread).await?;
                drop(activation);
                Ok(())
            }
            result => {
                let error = match result {
                    Err(e) => e,
                    Ok(_) => p::AgentError::Internal {
                        message: "The adapter did not return a session handle.".into(),
                    },
                };
                self.diagnostic_agent_failure(Some(thread), ui::DiagnosticsOperation::AgentStart, &error);
                let detail = agent_error_text(&error);
                // Bridge, runtime, process and transport failures leave the
                // session file intact: the binding stays resumable and the next
                // launch retries it.
                let gone = binding.is_some() && matches!(&error, p::AgentError::Child { code, .. } if code == p::SESSION_GONE);
                let mut events = vec![DecidedEvent::AttentionRaised {
                    reason: if gone { AttentionReason::SessionLost } else { AttentionReason::ProcessFailed },
                    operation_id: None,
                    detail: Some(detail.clone()),
                }];
                if gone && let Some(b) = binding.filter(|b| b.state != BindingState::Lost) {
                    events.push(DecidedEvent::BindingLost {
                        binding_id: b.id,
                        detail: Some(detail.clone()),
                    });
                }
                let failed_id = id.clone();
                self.queue_core(move |core| core.decide(&failed_id, &events)).await?;
                {
                    let mut s = sup.state.lock();
                    s.starting = false;
                    s.failed = true;
                    s.live.process = ui::ProcessState::Failed;
                    s.live.process_detail = Some(detail.clone());
                }
                self.emit_live(
                    thread,
                    ui::LiveEvent::Process {
                        state: ui::ProcessState::Failed,
                        detail: Some(detail.clone()),
                    },
                );
                self.queue_activity(thread).await?;
                if gone {
                    return Err(Failure::conflict(
                        "binding_lost",
                        format!("This session could not be resumed. Create a new thread to start another conversation. {detail}"),
                    ));
                }
                Err(error.into())
            }
        }
    }

    pub(crate) fn cleanup_thread_busy(&self, thread: &str) -> bool {
        self.sessions.lock().get(thread).is_some_and(|sup| {
            let state = sup.state.lock();
            matches!(state.live.process, ui::ProcessState::Starting | ui::ProcessState::Live)
                || state.busy() || state.finish.is_some()
        })
    }

    pub(crate) fn busy_workspace_paths(&self, candidates: &[noli_core::WorktreeCleanupCandidate]) -> Vec<String> {
        let mut paths = self.checkouts.lock().keys().cloned().collect::<Vec<_>>();
        for candidate in candidates {
            if self.cleanup_thread_busy(&candidate.id) {
                paths.push(candidate.workspace.path.clone());
            }
        }
        paths
    }

    pub(crate) async fn git_mutation(self: &Arc<Self>, thread: &str) -> Result<GitMutationGuard> {
        let sup = self.thread_supervisor(thread)?;
        let action = Self::lock_settled_owned(&sup).await;
        // A thread's workspace path never changes: resolved before the gate.
        let path = self.summary(thread)?.workspace.path;
        let (projects, [location]) = self.lock_projects_resolved([&path]).await?;
        let summary = self.summary(thread)?;
        if summary.project_id.is_none() || summary.state == ui::ThreadState::Archived {
            return Err(Failure::conflict("git_action_unavailable", "Choose an active project thread."));
        }
        // A worktree being removed (cleanup or task compensation) admits no Git
        // mutation; its claim is inserted and released under `projects_gate`.
        self.ensure_not_cleaning(location.as_deref())?;
        self.repository_idle(&summary, None)?;
        if sup.state.lock().busy() {
            return Err(Failure::conflict("thread_busy", "Wait for the thread to finish before changing Git state."));
        }
        let mut reservations = self.checkouts.lock();
        if reservations.contains_key(&summary.workspace.path) {
            return Err(Failure::conflict("checkout_busy", "This checkout is reserved by active work."));
        }
        reservations.insert(summary.workspace.path.clone(), thread.to_owned());
        drop(reservations);
        sup.state.lock().committing = true;
        Ok(GitMutationGuard { runtime: self.clone(), thread: thread.to_owned(), supervisor: sup,
            summary, _action: action, projects: Some(projects) })
    }

    /// No thread of `summary`'s repository (other than `except`) owns active
    /// or unresolved work.
    fn repository_idle(&self, summary: &ui::ThreadSummary, except: Option<&str>) -> Result<()> {
        for owner in self.core.worktree_cleanup_candidates()?.into_iter().filter(|owner|
            owner.project_id == summary.project_id && Some(owner.id.as_str()) != except) {
            let busy = self.sessions.lock().get(&owner.id).is_some_and(|supervisor| {
                let state = supervisor.state.lock();
                state.busy() || state.finish.is_some()
            });
            if owner.pending_work || busy {
                return Err(Failure::conflict("repository_busy", "A thread in this repository still owns active or unresolved work."));
            }
        }
        Ok(())
    }

    pub(crate) async fn reconcile_project(&self, project_id: &str, force: bool) -> Result<ui::Project> {
        self.reactor.reconcile_project(self, project_id, force).await
    }

    fn reserve(&self, thread: &str) -> Result<()> {
        let key = self.core.thread(&ThreadId::new(thread))?.workspace.path;
        self.reserve_workspace(thread, &key)
    }

    fn reserve_workspace(&self, thread: &str, key: &str) -> Result<()> {
        let mut reservations = self.checkouts.lock();
        if let Some(owner) = reservations.get(key) {
            return if owner == thread { Ok(()) } else {
                Err(Failure::conflict("checkout_busy", "Another thread is running in this checkout. Wait for it to finish or use a worktree."))
            };
        }
        reservations.insert(key.to_owned(), thread.into());
        Ok(())
    }

    fn release(&self, thread: &str) {
        let sessions = self.sessions.lock();
        let state = sessions.get(thread).map(|sup| sup.state.lock());
        if state.as_ref().is_some_and(|state| state.busy()) {
            return;
        }
        let removed = {
            let mut checkouts = self.checkouts.lock();
            let before = checkouts.len();
            checkouts.retain(|_, owner| owner != thread);
            checkouts.len() != before
        };
        drop(state);
        drop(sessions);
        if removed && let Some(runtime) = self.self_weak.upgrade() {
            runtime.wake_thread_open_initials();
        }
    }

    fn hold_checkout<'a>(
        &'a self,
        thread: &'a str,
        sup: &'a Supervisor,
    ) -> Result<AdmissionGuard<'a>> {
        let workspace = self.core.thread(&ThreadId::new(thread))?.workspace.path;
        self.hold_checkout_at(thread, sup, &workspace)
    }

    fn hold_checkout_at<'a>(
        &'a self,
        thread: &'a str,
        sup: &'a Supervisor,
        workspace: &str,
    ) -> Result<AdmissionGuard<'a>> {
        let guard = self.hold_admission(thread, sup);
        self.reserve_workspace(thread, workspace)?;
        Ok(guard)
    }

    fn hold_admission<'a>(&'a self, thread: &'a str, sup: &'a Supervisor) -> AdmissionGuard<'a> {
        sup.state.lock().admissions += 1;
        AdmissionGuard { runtime: self, thread, supervisor: sup }
    }

    /// Completion receipts only acknowledge emission. Wait until the event
    /// consumer applied authoritative state before dropping local ownership.
    async fn synchronize(&self, thread: &str, sup: &Supervisor) -> Result<()> {
        let sync = sup.synchronization.lock().await;
        self.synchronize_locked(thread, sup, sync).await
    }

    /// Watchers defer busy preclaim work to their next sweep, without owning a wake slot.
    async fn synchronize_if_available(&self, thread: &str, sup: &Supervisor) -> Result<bool> {
        let Ok(sync) = sup.synchronization.try_lock() else { return Ok(false) };
        self.synchronize_locked(thread, sup, sync).await?;
        Ok(true)
    }

    async fn synchronize_locked(
        &self,
        thread: &str,
        sup: &Supervisor,
        _sync: tokio::sync::MutexGuard<'_, ()>,
    ) -> Result<()> {
        let token = sup.next_sync.fetch_add(1, Ordering::Relaxed);
        let mut applied = sup.synchronized.subscribe();
        let generation = sup.state.lock().generation;
        sup.agent
            .execute(Operation::Synchronize { token })
            .await
            .map_err(|error| {
                Failure::conflict(
                    "state_sync_failed",
                    format!(
                        "Native work could not be reconciled: {}",
                        agent_error_text(&error)
                    ),
                )
            })?;
        tokio::time::timeout(Duration::from_secs(10), async {
            while *applied.borrow_and_update() != token {
                applied.changed().await.map_err(|_| {
                    Failure::conflict(
                        "state_sync_missing",
                        "The native state stream closed before synchronization.",
                    )
                })?;
            }
            Ok::<(), Failure>(())
        })
        .await
        .map_err(|_| {
            Failure::conflict(
                "state_sync_missing",
                "The agent state could not be synchronized. Stop it before retrying.",
            )
        })??;
        if sup.state.lock().generation != generation {
            return Err(Failure::conflict(
                "process_changed",
                "The agent process changed during synchronization.",
            ));
        }
        self.queue_activity(thread).await.map(|_| ())
    }

    /// The adapter returned the native side's own answer (it refused, or the
    /// request was invalid), so the input was not admitted. Transport, internal
    /// and child-process failures may have lost a receipt for admitted input.
    fn native_refusal(error: &p::AgentError) -> bool {
        matches!(
            error,
            p::AgentError::Input { .. }
                | p::AgentError::Capability { .. }
                | p::AgentError::Conflict { .. }
                | p::AgentError::Agent { .. }
        )
    }

    fn admission_ambiguous(error: &Failure) -> bool {
        !matches!(error, Failure::Agent(error) if Self::native_refusal(error))
            && !matches!(error, Failure::Other { code: "operation_abandoned", .. })
    }

    /// The receipt for a submitted turn was lost; see `dispatch`.
    fn delivery_uncertain(error: &Failure) -> bool {
        matches!(error, Failure::Other { code: "delivery.uncertain", .. })
    }

    /// Releases the lost-receipt fence of each turn native evidence (history
    /// or a turn event) has since shown. Unrelated uncertainty stays fenced.
    /// Reads Core only while such a fence exists. Returns whether any fence
    /// was released.
    fn resolve_uncertain_turns(&self, thread: &str, sup: &Supervisor) -> Result<bool> {
        let turns: Vec<p::TurnId> = {
            let state = sup.state.lock();
            if state.uncertain_turns.is_empty() { return Ok(false); }
            state.uncertain_turns.iter().map(p::TurnId::new).collect()
        };
        let reached = self.core.turns_reached_agent(&ThreadId::new(thread), &turns)?;
        if reached.is_empty() { return Ok(false); }
        let mut state = sup.state.lock();
        for turn in &reached { state.uncertain_turns.remove(turn.as_str()); }
        Ok(true)
    }

    async fn dispatch(
        &self,
        thread: &str,
        sup: &Supervisor,
        id: &OperationId,
    ) -> Result<OperationResult> {
        // The common native-dispatch boundary: an abandoned generation runs
        // only Stop. The operation stays undispatched (not claimed), so it
        // remains recoverable once the generation has stopped.
        if let Err(error) = Self::ensure_not_abandoned(sup) {
            let op_id = id.clone();
            if !self.queue_core(move |core| Ok(matches!(core.operation(&op_id)?.operation.operation, Operation::Stop))).await? {
                return Err(error);
            }
        }
        let generation = Some(sup.state.lock().generation);
        let core = self.core.clone();
        let claim_id = id.clone();
        let claim = tokio::task::spawn_blocking(move || core.mark_dispatch_started(&claim_id, generation))
            .await.map_err(|_| Failure::internal("dispatch.claim", "Native dispatch claim worker failed."))??;
        match claim {
            Claim::Abandoned(_) => {
                self.queue_activity(thread).await?;
                Err(Failure::conflict(
                    "operation_abandoned",
                    "The target process has ended.",
                ))
            }
            Claim::Started(op) => {
                let current = {
                    let state = sup.state.lock();
                    op.process_generation.is_none_or(|generation| generation == state.generation)
                        && state.binding.as_ref() == Some(&op.binding_id)
                };
                if !current {
                    let receipt_id = id.clone();
                    self.queue_core(move |core| core.complete(&receipt_id, Err(&p::AgentError::Conflict { message: "The native owner changed before dispatch.".into() }))).await?;
                    return Err(Failure::conflict("operation_abandoned", "The target native session changed before dispatch."));
                }
                let submitted = op.turn_id.is_some();
                let result = sup.agent.execute(op.operation).await;
                if let Err(error) = &result {
                    self.diagnostic_agent_failure(Some(thread), ui::DiagnosticsOperation::AgentDispatch, error);
                }
                let uncertain = submitted && result.as_ref().err().is_some_and(|error| !Self::native_refusal(error));
                let completion = if uncertain { Ok(()) } else { result.as_ref().map(|_| ()).map_err(Clone::clone) };
                let core = self.core.clone();
                let receipt_id = id.clone();
                tokio::task::spawn_blocking(move || {
                    if uncertain {
                        core.outcome_unknown(&receipt_id, noli_core::LOST_RECEIPT_DETAIL)
                    } else {
                        core.complete(&receipt_id, completion.as_ref().map(|_| ()))
                    }
                }).await.map_err(|_| Failure::internal("dispatch.receipt", "Native receipt worker failed."))??;
                self.queue_activity(thread).await?;
                // The prompt shows "Delivery unknown" until native history or a
                // late turn event settles it; it is not a failed command.
                if uncertain {
                    return Err(Failure::other(ui::ErrorClass::Transport, "delivery.uncertain", noli_core::LOST_RECEIPT_DETAIL));
                }
                Ok(result?)
            }
        }
    }

    async fn dispatch_pending(&self, thread: &str, sup: &Supervisor, owns_prompts: bool) -> Result<()> {
        Self::ensure_settled(sup)?;
        Self::ensure_not_abandoned(sup)?;
        let tid = ThreadId::new(thread);
        let (pending, workspace) = self.queue_core(move |core| {
            let mut pending = Vec::new();
            for id in core.pending_operations(&tid)? {
                let record = core.operation(&id)?;
                pending.push((id, record));
            }
            Ok((pending, core.thread(&tid)?.workspace.path))
        }).await?;
        let owner = { let state = sup.state.lock(); (state.generation, state.binding.clone()) };
        for (id, record) in pending {
            // Only the ordered executor claims user input; other mutations
            // and startup's control recovery cannot take its admitted work.
            if record.operation.turn_id.is_some() && !owns_prompts { continue; }
            let prompt = matches!(record.operation.operation, Operation::Send { .. });
            let child = matches!(
                record.operation.operation,
                Operation::AgentsTurn { .. }
                    | Operation::AgentsSteer { .. }
                    | Operation::AgentsFollowUp { .. }
            );
            if prompt || child {
                let runtime = self.self_weak.upgrade().ok_or_else(|| Failure::internal("dispatch.runtime", "The runtime is shutting down."))?;
                let owned_thread = thread.to_owned();
                tokio::task::spawn_blocking(move || runtime.ensure_task_dispatch(&owned_thread))
                    .await.map_err(|_| Failure::internal("dispatch.admission", "Dispatch admission worker failed."))??;
            }
            let _checkout = if prompt || child {
                Some(self.hold_checkout_at(thread, sup, &workspace)?)
            } else {
                None
            };
            if child {
                sup.state.lock().child_turns += 1;
            }
            if prompt {
                sup.state.lock().running = true;
            }
            let mut result = self.dispatch(thread, sup, &id).await;
            if child
                && result.is_ok()
                && let Err(error) = self.synchronize(thread, sup).await
            {
                result = Err(error);
            }
            let uncertain_turn = result.as_ref().err().filter(|error| Self::delivery_uncertain(error))
                .and(record.operation.turn_id.as_ref()).map(ToString::to_string);
            {
                let mut s = sup.state.lock();
                if s.generation != owner.0 || s.binding != owner.1 { return result.map(|_| ()); }
                if let Some(turn) = &uncertain_turn {
                    if s.live.process == ui::ProcessState::Live { s.uncertain_turns.insert(turn.clone()); }
                } else if (prompt || child) && result.as_ref().err().is_some_and(Self::admission_ambiguous)
                {
                    s.admission_unknown = s.live.process == ui::ProcessState::Live;
                }
                if child {
                    s.child_turns -= 1;
                }
                // A lost receipt is not proof the turn never ran: native events
                // already applied for it keep it running.
                if prompt && result.is_err() && (uncertain_turn.is_none() || uncertain_turn != s.started_turn) {
                    s.running = false;
                }
            }
            if uncertain_turn.is_some() {
                let runtime = self.self_weak.upgrade().ok_or_else(|| Failure::internal("dispatch.runtime", "The runtime is shutting down."))?;
                let owned_thread = thread.to_owned();
                let owned_sup = runtime.supervisor(thread);
                tokio::task::spawn_blocking(move || runtime.resolve_uncertain_turns(&owned_thread, &owned_sup))
                    .await.map_err(|_| Failure::internal("dispatch.receipt", "Native receipt worker failed."))??;
            }
            if child || result.is_err() {
                self.release(thread);
            }
            result?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn wait_accepted_effects(self: &Arc<Self>, thread: &str) -> Result<()> {
        let sup = self.thread_supervisor(thread)?;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if !*sup.acceptance.lock().await && sup.stop_pending.load(Ordering::SeqCst) == 0 {
                    let tid = ThreadId::new(thread);
                    if self.queue_core(move |core| core.next_accepted_effect(&tid)).await?.is_none()
                        && !*sup.acceptance.lock().await { return Ok(()); }
                }
                tokio::task::yield_now().await;
            }
        }).await.map_err(|_| Failure::unavailable("effect.test_timeout"))?
    }

    /// Accepted prompts use item id `turn:<id>` and the returned `turn_id`.
    /// Native binding placement updates that same item after launch, so clients
    /// can reconcile an optimistic row without matching text.
    fn accept_effect(&self, thread: &str, id: &str, effect: &AcceptedEffect, prompt: Option<noli_core::AcceptedPrompt>, mut events: Vec<DecidedEvent>) -> Result<()> {
        events.push(DecidedEvent::EffectAccepted { id: id.into(), payload: serde_json::to_value(effect).map_err(|_| Failure::internal("effect.encode", "Could not encode accepted command."))?, prompt });
        self.core.decide(&ThreadId::new(thread), &events)?;
        Ok(())
    }

    fn wake_effects(self: &Arc<Self>, thread: &str, sup: &Arc<Supervisor>, running: &mut bool) {
        if *running { return; }
        *running = true;
        let runtime = self.clone();
        let sup = sup.clone();
        let thread = thread.to_owned();
        tokio::spawn(async move { runtime.execute_effects(&thread, &sup).await; });
    }

    async fn execute_effects(self: &Arc<Self>, thread: &str, sup: &Arc<Supervisor>) {
        loop {
            let tid = ThreadId::new(thread);
            let next = match self.queue_core(move |core| core.next_accepted_effect(&tid)).await {
                Ok(Some(effect)) => effect,
                Ok(None) => {
                    *sup.acceptance.lock().await = false;
                    // Acceptance can commit between the empty read and parking.
                    // Recheck after releasing the flag, without holding its lock
                    // across SQLite; a concurrent accepter either wakes us or
                    // observes the replacement executor already running.
                    let tid = ThreadId::new(thread);
                    match self.queue_core(move |core| core.next_accepted_effect(&tid)).await {
                        Ok(Some(_)) => {
                            let mut running = sup.acceptance.lock().await;
                            self.wake_effects(thread, sup, &mut running);
                        }
                        Ok(None) => {},
                        Err(error) => tracing::error!(%error, "accepted command idle handoff could not be read"),
                    }
                    return;
                }
                Err(error) => { *sup.acceptance.lock().await = false; tracing::error!(%error, "accepted command queue could not be read"); return; }
            };
            let (id, payload) = next;
            loop {
                let stopped = sup.stop_finished.notified();
                if sup.stop_pending.load(Ordering::SeqCst) == 0 { break; }
                stopped.await;
            }
            // Cross any older action/switch, then release the coordinator before
            // database admission, recovery and native execution. The FIFO owns
            // effect order; generation-bound outbox claims fence native owners.
            let mut action = Some(Self::lock_settled(sup).await);
            drop(action.take());
            let tid = ThreadId::new(thread);
            let effect_id = id.clone();
            match self.queue_core(move |core| core.accepted_effect_held(&tid, &effect_id)).await {
                Ok(true) => continue,
                Ok(false) => {},
                Err(error) => { tracing::error!(%error, "accepted command hold could not be read"); *sup.acceptance.lock().await = false; return; }
            }
            let effect = serde_json::from_value::<AcceptedEffect>(payload);
            let prompt = matches!(effect, Ok(AcceptedEffect::Send { .. }));
            let transferred = matches!(effect, Ok(AcceptedEffect::Send { .. } | AcceptedEffect::Action { .. } | AcceptedEffect::Maintenance { .. }));
            // Set when a prompt reached the agent but the read that follows
            // failed: that is not the prompt's failure, and native history
            // resolves its state once a later read succeeds.
            let mut unreconciled = None;
            let result = async {
                let effect = effect.map_err(|_| Failure::internal("effect.decode", "Could not decode accepted command."))?;
                match effect {
                    AcceptedEffect::Send { text, context_source, images, delivery, settings } => {
                        *sup.execution_settings.lock() = Some(settings);
                        self.send_locked(thread, sup, text, context_source, images, delivery, false, None, None, None, Some(p::TurnId::new(&id))).await?;
                        if delivery == ui::PromptDelivery::Prompt && let Err(error) = self.synchronize(thread, sup).await {
                            unreconciled = Some(error);
                        }
                    }
                    AcceptedEffect::Settings { settings, effort_only, restart } => {
                        *sup.execution_settings.lock() = Some(settings.clone());
                        self.apply_saved_session(thread, sup, settings, effort_only, restart).await?;
                    }
                    AcceptedEffect::Context { settings } => {
                        *sup.execution_settings.lock() = Some(settings);
                        self.refresh_thread_context(thread, sup).await?;
                    }
                    AcceptedEffect::QueueKick { allow_start } => {
                        if allow_start {
                            let core = self.core.clone();
                            let id = ThreadId::new(thread);
                            let pending = tokio::task::spawn_blocking(move || core.pending_operations(&id))
                                .await.map_err(|_| Failure::internal("queue.resume", "Queue recovery worker failed."))??;
                            if !pending.is_empty() {
                                self.ensure_live(thread, sup).await?;
                                self.dispatch_pending(thread, sup, true).await?;
                            }
                        }
                        self.kick_message_queue_locked(thread, sup, allow_start).await?;
                    }
                    AcceptedEffect::Action { operation, generation, binding } => {
                        // Before the transfer, so the accepted effect stays pending.
                        if !matches!(operation, Operation::Stop) { Self::ensure_not_abandoned(sup)?; }
                        let mut op = NewOperation::new(binding, operation);
                        op.process_generation = Some(generation);
                        let tid = ThreadId::new(thread);
                        let effect_id = id.clone();
                        let outcome = self.queue_core(move |core| core.apply(Some(&tid), &CommandId::new(&effect_id), vec![DecidedEvent::EffectCompleted { id: effect_id.clone(), failed: false }], vec![op])).await?;
                        self.dispatch(thread, sup, &outcome.operations[0]).await?;
                        self.synchronize(thread, sup).await?;
                    }
                    AcceptedEffect::Maintenance { operation } => {
                        self.maintenance_locked(thread, sup, &id, operation, &mut action).await?;
                    }
                    AcceptedEffect::PutAway { archive } => {
                        // Reads can cold-start without holding action. Join that
                        // preparation before inspecting process state, otherwise
                        // PutAway can complete while Start is still unpublished.
                        // This single-flight reservation also prevents a new
                        // cold launch from crossing the stop and exit drain.
                        let _preparing = sup.prepare(&sup.preparing).await?;
                        // Later user input keeps the thread active. Caller UUIDs
                        // have no ordering semantics; compare durable acceptance.
                        let tid = ThreadId::new(thread);
                        let effect_id = id.clone();
                        let stands = self.queue_core(move |core| {
                            let current = core.thread(&tid)?;
                            Ok(if archive { current.state == ui::ThreadState::Archived } else {
                                !current.settlement.kept_active && !core.has_accepted_prompt(&tid)?
                                    && !core.has_queued_input_after_effect(&tid, &effect_id)?
                            })
                        }).await?;
                        if stands {
                            if sup.state.lock().live.process == ui::ProcessState::Live {
                                self.queue_action(thread, sup, Operation::Stop, true, Vec::new()).await?;
                            }
                            // Work accepted before Mark done woke the thread
                            // when it dispatched; the later decision holds.
                            if !archive {
                                let tid = ThreadId::new(thread);
                                self.queue_core(move |core| {
                                    if !core.thread(&tid)?.settlement.settled {
                                        core.apply(Some(&tid), &CommandId::generate(), vec![DecidedEvent::ThreadSettled { reason: ui::SettleReason::Manual }], Vec::new())?;
                                    }
                                    Ok(())
                                }).await?;
                            }
                        }
                    }
                }
                Ok::<(), Failure>(())
            }.await;
            *sup.execution_settings.lock() = None;
            // Resume may clear the durable hold before cancelled startup
            // unwinds. That cancellation still means retry, not prompt failure.
            if matches!(&result, Err(Failure::Other { code: "launch.stopped" | "effect.held", .. }) | Err(Failure::Core(noli_core::CoreError::Conflict { code: "effect.held", .. }))) { continue; }
            // An abandoned generation refused the effect without consuming it:
            // park it (pending, unconsumed) until Resume, a new submission or
            // restart wakes the executor; its durable hold may not be savable.
            if matches!(&result, Err(Failure::Other { code: "history_unsaved", .. })) {
                drop(action);
                *sup.acceptance.lock().await = false;
                return;
            }
            let tid = ThreadId::new(thread);
            let effect_id = id.clone();
            match self.queue_core(move |core| core.accepted_effect_held(&tid, &effect_id)).await {
                Ok(true) => continue,
                Ok(false) => {},
                Err(error) => { tracing::error!(%error, "accepted command hold could not be read"); *sup.acceptance.lock().await = false; return; }
            }
            let mut events = Vec::new();
            if !transferred || result.is_err() { events.push(DecidedEvent::EffectCompleted { id: id.clone(), failed: result.is_err() }); }
            if let Err(error) = result {
                if prompt {
                    let failed = {
                        let mut state = sup.state.lock();
                        if state.live.process == ui::ProcessState::Live { false } else {
                            state.starting = false; state.failed = true; state.live.process = ui::ProcessState::Failed;
                            state.live.process_detail = Some(error.to_string());
                            true
                        }
                    };
                    if failed { self.emit_live(thread, ui::LiveEvent::Process { state: ui::ProcessState::Failed, detail: Some(error.to_string()) }); }
                }
                if prompt {
                    let tid = ThreadId::new(thread);
                    let item_id = format!("turn:{id}");
                    match self.queue_core(move |core| core.timeline_item(&tid, &item_id)).await {
                        Ok(Some(item)) if matches!(item.body, ui::TimelineBody::Prompt { state: ui::PromptState::Pending, .. }) => {
                            events.push(DecidedEvent::TurnFailed { turn_id: p::TurnId::new(&id), error: error.to_string() });
                        }
                        Err(error) => tracing::error!(%error, "accepted prompt state could not be read"),
                        _ => {}
                    }
                }
                // Uncertain delivery is shown on its prompt and resolved from
                // native history; nothing failed that the user must act on.
                if !Self::delivery_uncertain(&error) {
                    events.push(DecidedEvent::AttentionRaised { reason: AttentionReason::ProcessFailed, operation_id: None, detail: Some(error.to_string()) });
                    self.emit_live(thread, ui::LiveEvent::Notice { level: ui::NoticeLevel::Error, message: format!("Accepted command failed: {error}"), source: None });
                }
            }
            if let Some(error) = unreconciled {
                tracing::warn!(%error, "delivered prompt could not be reconciled with native history");
                self.emit_live(thread, ui::LiveEvent::Notice { level: ui::NoticeLevel::Warning, message: format!("Your message reached the agent, but its history could not be reconciled yet: {error}"), source: None });
            }
            if events.is_empty() { continue; }
            let tid = ThreadId::new(thread);
            if let Err(error) = self.queue_core(move |core| core.decide(&tid, &events)).await {
                tracing::error!(%error, "accepted command result could not be saved");
                *sup.acceptance.lock().await = false;
                return;
            }
            if let Err(error) = self.queue_activity(thread).await {
                tracing::error!(%error, "accepted command activity could not be saved");
            }
        }
    }

    pub async fn send(
        self: &Arc<Self>,
        thread: &str,
        text: String,
        images: Vec<ui::ImageAttachment>,
        delivery: ui::PromptDelivery,
    ) -> Result<ui::TurnAccepted> {
        self.send_context(thread, uuid::Uuid::now_v7().to_string(), text, None, images, delivery).await
    }

    pub(crate) async fn send_context(
        self: &Arc<Self>,
        thread: &str,
        turn_id: String,
        text: String,
        context_source: Option<String>,
        images: Vec<ui::ImageAttachment>,
        delivery: ui::PromptDelivery,
    ) -> Result<ui::TurnAccepted> {
        Self::validate_user_identity(&turn_id)?;
        let sup = self.supervisor(thread);
        let runtime = self.clone();
        let owned_thread = thread.to_owned();
        let accepted_id = turn_id.clone();
        // Acceptance reads never wait for WAL reclamation (PERFORMANCE.md section 1).
        tokio::task::spawn_blocking(move || runtime.core.clone().preempting(|| {
            Self::validate_user_prompt(&text, context_source.as_deref(), &images)?;
            let id = ThreadId::new(&owned_thread);
            let summary = runtime.core.thread(&id)?;
            if summary.state == ui::ThreadState::Archived {
                return Err(Failure::conflict("thread_archived", "This thread is archived."));
            }
            runtime.ensure_task_dispatch(&owned_thread)?;
            if summary.settings.model.as_deref() == Some("auto") {
                if !runtime.gateway.effective_policy().map_err(|_| Failure::unavailable("auto_model.policy"))?.policy.auto_model.enabled {
                    return Err(Failure::conflict("auto_model.disabled", "Auto Inference is disabled on this machine."));
                }
                if runtime.core.has_turns(&id)? || runtime.core.has_accepted_prompt(&id)? {
                    return Err(Failure::conflict("auto_model.locked", "Auto Inference selects only on the first prompt."));
                }
            }
            let prompt = noli_core::AcceptedPrompt { text: text.clone(), images: images.clone(), delivery };
            let events = if summary.settlement.settled || summary.settlement.kept_active { vec![DecidedEvent::ThreadUnsettled { by_user: false }] } else { Vec::new() };
            let effect = AcceptedEffect::Send { text, context_source, images, delivery, settings: summary.settings };
            runtime.accept_effect(&owned_thread, &accepted_id, &effect, Some(prompt), events)
        })).await.map_err(|_| Failure::internal("send.accept", "Send acceptance worker failed."))??;
        {
            let mut state = sup.state.lock();
            state.input_epoch += 1;
            state.finish = None;
        }
        let runtime = self.clone();
        let activity_thread = thread.to_owned();
        let activity_sup = sup.clone();
        tokio::task::spawn_blocking(move || runtime.core.preempting(|| runtime.refresh_activity(&activity_thread, &activity_sup)))
            .await.map_err(|_| Failure::internal("send.activity", "Send activity worker failed."))??;
        let mut running = sup.acceptance.lock().await;
        self.wake_effects(thread, &sup, &mut running);
        Ok(ui::TurnAccepted { turn_id })
    }

    pub(crate) async fn send_schedule(self: &Arc<Self>, run: &ui::ScheduleRun, text: String) -> Result<ui::TurnAccepted> {
        p::validate_prompt(&text, &[]).map_err(|message| Failure::input("invalid_prompt", message))?;
        let sup = self.thread_supervisor(&run.thread_id)?;
        drop(Self::lock_settled(&sup).await);
        self.send_locked(&run.thread_id, &sup, text, None, Vec::new(), ui::PromptDelivery::Prompt, false, None, Some(run), None, None).await
    }

    pub(crate) async fn create_schedule_goal(self:&Arc<Self>,run:&ui::ScheduleRun,objective:String,token_budget:u64)->Result<()> {
        let thread=&run.thread_id;
        let sup=self.thread_supervisor(thread)?;
        let _action=Self::lock_settled(&sup).await;
        self.core.thread(&ThreadId::new(thread))?;
        if self.core.has_turns(&ThreadId::new(thread))? {return Err(Failure::conflict("schedule.goal_target_changed","The scheduled thread already received other work."));}
        self.ensure_live(thread,&sup).await?;
        self.synchronize(thread,&sup).await?;
        let _checkout=self.hold_checkout(thread,&sup)?;
        let binding=self.core.active_binding(&ThreadId::new(thread))?.ok_or_else(||Failure::conflict("no_binding","Native goal session is not ready."))?;
        if !self.core.bind_schedule_goal(run,binding.id.as_str(),None)? {return Err(Failure::conflict("schedule.goal_claim","The scheduled goal claim changed."));}
        let result=self.queue_action_correlated(thread,&sup,Operation::NativeControl{action:p::NativeSessionAction::GoalCreate{objective:objective.clone(),token_budget:Some(token_budget)}},true,Vec::new(),&CommandId::new(&run.command_id)).await?;
        let OperationResult::NativeControl{data}=result else{return Err(Failure::internal("schedule.goal_result","Native goal admission returned an unexpected result."));};
        let state:p::NativeGoalState=serde_json::from_value(data.get("state").cloned().unwrap_or(serde_json::Value::Null))
            .map_err(|_|Failure::other(ui::ErrorClass::Unavailable,"schedule.goal_identity_unavailable","Native goal admission returned no complete structured identity; the run is held for reconciliation."))?;
        if state.goal.id.is_empty()||state.goal.objective!=objective.trim()||state.goal.token_budget!=Some(token_budget) {
            return Err(Failure::other(ui::ErrorClass::Unavailable,"schedule.goal_identity_mismatch","Native goal identity, objective or token budget did not match the admitted request; the run will not be replayed."));
        }
        if !self.core.bind_schedule_goal(run,binding.id.as_str(),Some(&state.goal.id))? {return Err(Failure::conflict("schedule.goal_claim","The scheduled goal claim changed after admission."));}
        self.synchronize(thread,&sup).await?;
        Ok(())
    }

    async fn cancelled_accepted_turn(&self, thread: &str, turn: Option<&p::TurnId>) -> Result<Option<ui::TurnAccepted>> {
        let Some(turn) = turn else { return Ok(None); };
        let tid = ThreadId::new(thread);
        let item_id = format!("turn:{turn}");
        let item = self.queue_core(move |core| core.timeline_item(&tid, &item_id)).await?;
        Ok(item.filter(|item| matches!(&item.body, ui::TimelineBody::Prompt { state: ui::PromptState::Failed | ui::PromptState::Cancelled, .. })).map(|_| ui::TurnAccepted { turn_id: turn.to_string() }))
    }

    /// The ordered effect executor owns submission; no action lock spans slow work.
    #[allow(clippy::too_many_arguments)] // Explicit submission fields plus the held supervisor and continuation policy.
    async fn send_locked(
        self: &Arc<Self>,
        thread: &str,
        sup: &Arc<Supervisor>,
        mut text: String,
        mut context_source: Option<String>,
        mut images: Vec<ui::ImageAttachment>,
        mut delivery: ui::PromptDelivery,
        automatic: bool,
        origin: Option<ui::TurnOrigin>,
        schedule_run: Option<&ui::ScheduleRun>,
        queued_id: Option<&str>,
        accepted_turn: Option<p::TurnId>,
    ) -> Result<ui::TurnAccepted> {
        if let Some(cancelled) = self.cancelled_accepted_turn(thread, accepted_turn.as_ref()).await? { return Ok(cancelled); }
        let queued_steer = queued_id.is_some() && delivery == ui::PromptDelivery::Steer;
        let automatic_fence=automatic.then(|| {
            let state=sup.state.lock();
            (state.generation,state.binding.clone(),state.input_epoch)
        });
        // Invalidate callbacks received before this explicit user submission,
        // even if their handler is still waiting for the action lock.
        if !automatic {
            sup.state.lock().input_epoch += 1;
        }
        let runtime = self.clone();
        let owned_thread = thread.to_owned();
        let owned_sup = sup.clone();
        let mut summary = tokio::task::spawn_blocking(move || {
            runtime.ensure_task_dispatch(&owned_thread)?;
            runtime.clear_thread_finish(&owned_thread, &owned_sup)?;
            runtime.core.thread(&ThreadId::new(&owned_thread)).map_err(Failure::from)
        }).await.map_err(|_| Failure::internal("send.prepare", "Send preparation worker failed."))??;
        let id = ThreadId::new(thread);
        if let Some(settings) = sup.execution_settings.lock().clone() { summary.settings = settings; }
        if summary.settings.model.as_deref() == Some("auto") {
            if !self.gateway.effective_policy().map_err(|_| Failure::unavailable("auto_model.policy"))?.policy.auto_model.enabled {
                return Err(Failure::conflict("auto_model.disabled", "Auto Inference is disabled on this machine. Enable it in Models & accounts or choose a model manually."));
            }
            let current_id = id.clone();
            if automatic || self.queue_core(move |core| core.has_turns(&current_id)).await? || summary.presentation.auto_model.is_some() {
                return Err(Failure::conflict("auto_model.locked", "Auto Inference can select only for the first user prompt. Choose a concrete model manually for this conversation."));
            }
            // A zero-turn picker read may have prewarmed a native session before
            // Auto was saved. Cut over at this submit boundary, not at selection.
            if sup.state.lock().live.process == ui::ProcessState::Live {
                self.queue_action(thread, sup, Operation::Stop, true, Vec::new()).await?;
            }
            let decision = crate::auto_model::select(self, thread,
                context_source.as_deref().unwrap_or(&text), text.len(), images.len()).await?;
            let requested = summary.settings.clone();
            let mut selected = requested.clone();
            selected.model = Some(decision.model.clone());
            selected.thinking = Some(decision.thinking.clone());
            let selection_id = id.clone();
            summary = self.queue_core(move |core| {
                core.record_auto_model_selection(&selection_id, &requested, &decision)?;
                core.thread(&selection_id)
            }).await?;
            summary.settings = selected;
            if sup.execution_settings.lock().is_some() { *sup.execution_settings.lock() = Some(summary.settings.clone()); }
        }
        let retained_auto = summary.presentation.auto_model.as_ref().filter(|decision| {
            summary.settings.model.as_deref() == Some(decision.model.as_str())
                && summary.settings.thinking.as_deref() == Some(decision.thinking.as_str())
        }).cloned();
        if let Some(decision) = &retained_auto {
            let runtime = self.clone();
            let decision = decision.clone();
            let (text_len, image_count) = (text.len(), images.len());
            tokio::task::spawn_blocking(move || crate::auto_model::validate_saved(&runtime.gateway, &decision, text_len, image_count)).await.map_err(|_| Failure::unavailable("auto_model.policy"))??;
        }
        let requested_settings = summary.settings.clone();
        let mut settings = summary.settings;
        let profile = settings.profile.as_deref().unwrap_or("default");
        let live_model = {
            let state = sup.state.lock();
            let unchanged = state.applied_settings.as_ref().is_some_and(|applied| applied.model == settings.model);
            drop(state);
            unchanged.then(|| Self::live_effort_model(sup)).flatten()
        };
        settings.thinking = Some(if let Some(decision) = retained_auto {
            decision.thinking
        } else {
            self.effective_thinking(
                profile, std::path::Path::new(&summary.workspace.path),
                live_model.as_deref().or(settings.model.as_deref()), settings.thinking.as_deref(),
            ).await?
        });
        if sup.execution_settings.lock().is_some() { *sup.execution_settings.lock() = Some(settings.clone()); }
        let policy_effort_change = {
            let s = sup.state.lock();
            s.live.process == ui::ProcessState::Live && s.applied_settings.as_ref().is_some_and(|applied| {
                applied.model == settings.model && applied.thinking != settings.thinking
            })
        };
        if !queued_steer && policy_effort_change && let Some(level) = &settings.thinking {
            let planning = sup.state.lock().live.statuses.iter().any(|status| status.key == "noli.prewalk-implementation");
            if planning {
                let settings_id = id.clone();
                let selected = settings.clone();
                self.queue_core(move |core| core.decide_thread_settings_if_current(&settings_id, &requested_settings, &selected)).await?;
                self.refresh_thread_context(thread, sup).await?;
            } else {
                self.queue_action(thread, sup, Operation::SetThinking { level: level.clone() }, true, Vec::new()).await?;
            }
            if let Some(applied) = &mut sup.state.lock().applied_settings {
                applied.thinking.clone_from(&settings.thinking);
            }
        }
        let (changed, busy) = {
            let s = sup.state.lock();
            (
                !queued_steer && !automatic && s.live.process == ui::ProcessState::Live
                    && s.applied_settings.as_ref().is_some_and(|applied| {
                        applied.model != settings.model || applied.thinking != settings.thinking
                    }),
                s.busy(),
            )
        };
        let _checkout = self.hold_checkout_at(thread, sup, &summary.workspace.path)?;
        if changed {
            // Restart only at message submission so model/effort cannot abort
            // work merely because the user changed a selector. Resume loads
            // all saved settings, including roles, before dispatching text.
            self.queue_action(thread, sup, Operation::Stop, true, Vec::new())
                .await?;
            if busy {
                delivery = ui::PromptDelivery::Prompt;
            }
        }
        // OMP refuses a plain prompt as busy during a native turn Noli did not
        // start (IRC, background-job or queued-message wakes). Deliver the
        // user's message after that turn instead of losing it.
        if delivery == ui::PromptDelivery::Prompt && queued_id.is_none() && schedule_run.is_none() && !automatic {
            let state = sup.state.lock();
            if !state.running && state.native_turn() && state.live.capabilities.contains(&ui::ThreadCapability::FollowUp) {
                delivery = ui::PromptDelivery::FollowUp;
            }
        }
        let prompt = delivery == ui::PromptDelivery::Prompt;
        if sup.state.lock().maintenance {
            return Err(p::AgentError::Conflict {
                message: "Handoff is in progress; interrupt it before sending another prompt."
                    .into(),
            }
            .into());
        }
        if prompt && sup.state.lock().running {
            return Err(Failure::conflict(
                "turn_running",
                "A turn is already running. Steer it or queue a follow-up.",
            ));
        }
        if let Err(e) = self.ensure_live(thread, sup).await {
            if prompt {
                self.release(thread);
            }
            return Err(e);
        }
        let owner = {
            let state = sup.state.lock();
            (state.generation, state.binding.clone())
        };
        let same_owner = || {
            let state = sup.state.lock();
            state.generation == owner.0 && state.binding == owner.1
        };
        if let Some(cancelled) = self.cancelled_accepted_turn(thread, accepted_turn.as_ref()).await? {
            if prompt { self.release(thread); }
            return Ok(cancelled);
        }
        if let Err(e) = self.dispatch_pending(thread, sup, true).await {
            if prompt && !sup.state.lock().running {
                self.release(thread);
            }
            return Err(e);
        }
        if prompt && sup.state.lock().running {
            return Err(Failure::conflict(
                "turn_running",
                "A recovered prompt is running. Wait for it to finish.",
            ));
        }
        let id = ThreadId::new(thread);
        if let Some((generation,binding,epoch))=automatic_fence {
            let tid = id.clone();
            let (summary, has_inputs) = self.queue_core(move |core| Ok((core.thread(&tid)?, core.has_live_inputs(&tid)?))).await?;
            let state=sup.state.lock();
            let allowed=summary.state==ui::ThreadState::Active && !summary.settlement.settled
                && summary.snoozed_until_ms.is_none_or(|until|until<=crate::reactor::now_ms())
                && state.generation==generation && state.binding==binding && state.input_epoch==epoch
                && state.live.process==ui::ProcessState::Live && !state.failed && !state.admission_uncertain()
                && state.cancelling==0 && !has_inputs;
            drop(state);
            if !allowed {if prompt {self.release(thread);}return Err(Failure::conflict("automatic_continuation_cancelled","Native continuation authorization changed before submission."));}
        }
        // Cancellation, holds and queue CAS are decided by Core, not by an
        // action lock held across the database transaction or native dispatch.
        let mut queue_revision = None;
        if let Some(cancelled) = self.cancelled_accepted_turn(thread, accepted_turn.as_ref()).await? {
            if prompt { self.release(thread); }
            return Ok(cancelled);
        }
        if sup.stop_pending.load(Ordering::SeqCst) != 0 {
            if prompt { self.release(thread); }
            return Err(Failure::conflict("effect.held", "Stop is still completing; the prompt remains held."));
        }
        let held = if let Some(turn) = &accepted_turn {
            let tid = id.clone();
            let turn = turn.clone();
            self.queue_core(move |core| core.accepted_effect_held(&tid, turn.as_str())).await?
        } else { false };
        if held {
            if prompt { self.release(thread); }
            return Err(Failure::conflict("effect.held", "This prompt is held until the queue is resumed."));
        }
        if let Some(queued_id) = queued_id {
            let tid = id.clone();
            let queue = self.queue_core(move |core| core.message_queue(&tid)).await?;
            queue_revision = Some(queue.revision);
            let Some(item) = queue.items.iter().find(|item| item.id == queued_id) else {
                if prompt { self.release(thread); }
                return Err(Failure::conflict("queued.gone", "This queued message has already started or was removed."));
            };
            let allowed = if queued_steer {
                let state = sup.state.lock();
                state.live.process == ui::ProcessState::Live
                    && state.live.capabilities.contains(&ui::ThreadCapability::Steer)
            } else {
                queue.held.is_none() && queue.items.first().is_some_and(|item| item.id == queued_id)
                    && self.message_queue_eligible(thread, sup, false).await?
            };
            if !allowed {
                if prompt { self.release(thread); }
                return Err(Failure::conflict(if queued_steer { "turn_not_running" } else { "queued.blocked" }, "The queued message cannot start now."));
            }
            text.clone_from(&item.text);
            context_source.clone_from(&item.context_source);
            images.clone_from(&item.images);
        }
        let turn = accepted_turn.clone().unwrap_or_else(|| p::TurnId::new(queued_id.map(str::to_owned).unwrap_or_else(|| schedule_run.map_or_else(|| uuid::Uuid::now_v7().to_string(), |run| run.turn_id.clone()))));
        let binding = owner.1.clone().ok_or_else(|| Failure::conflict("no_binding", "The agent session is not ready."))?;
        // A steer whose turn ended (or never started natively) is still the
        // user's next instruction: native follow-up delivers it after the
        // current turn, or starts a turn at once when the session is idle.
        if delivery == ui::PromptDelivery::Steer {
            let state = sup.state.lock();
            if !state.native_turn() && state.live.capabilities.contains(&ui::ThreadCapability::FollowUp) {
                delivery = ui::PromptDelivery::FollowUp;
            }
        }
        let operation = match delivery {
            ui::PromptDelivery::Prompt => Operation::Send {
                turn: turn.clone(),
                text: text.clone(),
                images: images.clone(),
            },
            ui::PromptDelivery::Steer => Operation::Steer {
                text: text.clone(),
                images: images.clone(),
            },
            ui::PromptDelivery::FollowUp => Operation::FollowUp {
                text: text.clone(),
                images: images.clone(),
            },
        };
        let mut op = NewOperation::new(binding.clone(), operation);
        op.process_generation = Some(owner.0);
        op.turn_id = Some(turn.clone());
        let mut events = vec![DecidedEvent::TurnSubmitted {
            turn_id: turn.clone(),
            binding_id: binding,
            text: text.clone(),
            context_source,
            images,
            delivery,
            origin,
        }];
        if let Some(expected_revision) = queue_revision {
            events.insert(0, DecidedEvent::MessageQueueRevisionChecked { expected_revision });
        }
        if accepted_turn.is_some() {
            events.push(DecidedEvent::EffectCompleted { id: turn.to_string(), failed: false });
        }
        if let Some(id) = queued_id {
            events.push(DecidedEvent::QueuedMessageStarted { id: id.into(), turn_id: turn.clone() });
        }
        let tid = id.clone();
        let (summary, has_turns) = self.queue_core(move |core| Ok((core.thread(&tid)?, core.has_turns(&tid)?))).await?;
        // TurnSubmitted clears snooze in the projection. New work also wakes
        // settlement and restores automatic settling below.
        if summary.settlement.settled || summary.settlement.kept_active {
            events.push(DecidedEvent::ThreadUnsettled { by_user: false });
        }
        let generate_title = prompt
            && summary.title == "New thread"
            && !sup.state.lock().title_renamed
            && !has_turns
            && !text.trim().is_empty();
        if generate_title {
            let title = text
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .chars()
                .take(60)
                .collect::<String>();
            if !title.is_empty() {
                events.push(DecidedEvent::ThreadRenamed { title });
            }
        }
        if !same_owner() {
            if prompt { self.release(thread); }
            return Err(Failure::conflict("effect.held", "The native session changed during preparation; the pending prompt will be reconsidered."));
        }
        let core = self.core.clone();
        let command_id = schedule_run.map_or_else(CommandId::generate, |run| CommandId::new(&run.command_id));
        let admission_thread = id.clone();
        let outcome = match tokio::task::spawn_blocking(move || core.apply(Some(&admission_thread), &command_id, events, vec![op]))
            .await.map_err(|_| Failure::internal("send.admit", "Send admission worker failed."))? {
            Ok(outcome) => outcome,
            Err(e) => {
                if let Some(cancelled) = self.cancelled_accepted_turn(thread, accepted_turn.as_ref()).await? {
                    if prompt { self.release(thread); }
                    return Ok(cancelled);
                }
                if prompt {
                    self.release(thread);
                }
                return Err(e.into());
            }
        };
        {
            let mut state = sup.state.lock();
            if state.generation == owner.0 && state.binding == owner.1 {
                if prompt { state.running = true; }
                // Before dispatch: the run this reaches may ask at once. A steer
                // that lands as OMP's run ends starts a fresh run, whose start
                // then fences this off; that costs a dock confirmation, whereas
                // recording later could attach it to an unrelated woken run.
                if !automatic && delivery != ui::PromptDelivery::FollowUp { state.directive_turn = Some(turn.to_string()); }
            }
        }
        #[cfg(test)]
        {
            let gate = sup.prompt_admission_gate.lock().clone();
            if let Some((entered, release)) = gate {
                entered.notify_one();
                release.acquire().await.map_err(|_| Failure::internal("send.test_gate", "Admission test gate closed."))?.forget();
            }
        }
        let mut result = self.dispatch(thread, sup, &outcome.operations[0]).await;
        if !prompt
            && same_owner() && result.is_ok()
            && let Err(error) = self.synchronize(thread, sup).await
        {
            result = Err(error);
        }
        if let Err(error) = &result {
            let uncertain = Self::delivery_uncertain(error);
            {
                let mut state = sup.state.lock();
                if state.generation == owner.0 && state.binding == owner.1 {
                    // A lost receipt is not proof the turn never ran: native
                    // events already applied for it keep it running.
                    if prompt && !(uncertain && state.started_turn.as_deref() == Some(turn.as_str())) { state.running = false; }
                    if uncertain {
                        if state.live.process == ui::ProcessState::Live { state.uncertain_turns.insert(turn.to_string()); }
                    } else if Self::admission_ambiguous(error) && state.live.process == ui::ProcessState::Live {
                        state.admission_unknown = true;
                    }
                }
            }
            // A failed turn holds the remaining queue, as a failed native turn
            // does. A lost receipt is not a failure: its fence holds the queue
            // until native evidence shows the turn.
            self.release(thread);
            let runtime = self.clone();
            let owned_thread = thread.to_owned();
            let owned_sup = sup.clone();
            tokio::task::spawn_blocking(move || {
                if prompt && !uncertain { runtime.hold_message_queue(&owned_thread, ui::QueueHold::Failed)?; }
                // History may already have shown the turn before its receipt was lost.
                if uncertain { runtime.resolve_uncertain_turns(&owned_thread, &owned_sup)?; }
                if runtime.refresh_activity(&owned_thread, &owned_sup)? { runtime.task_progress_changed(&owned_thread)?; }
                Ok::<(), Failure>(())
            }).await.map_err(|_| Failure::internal("send.failed", "Send failure worker failed."))??;
        }
        result?;
        if generate_title {
            let runtime = Arc::clone(self);
            let sup = Arc::clone(sup);
            let thread = thread.to_owned();
            let tid = id.clone();
            let expected_title = self.queue_core(move |core| Ok(core.thread(&tid)?.title)).await?;
            tokio::spawn(async move {
                let title = async {
                    let client = runtime.gateway.client(runtime.gateway.machine()?.clone());
                    crate::titles::generate(&client, thread.clone(), &text).await
                }
                .await;
                match title {
                    Ok(title) => {
                        let result = runtime.queue_core(move |core| core.rename_generated_thread_title(&id, &expected_title, title, || !sup.state.lock().title_renamed)).await;
                        if result.is_err() {
                            tracing::warn!(thread_id = %thread, "Generated thread title could not be saved");
                        }
                    }
                    Err(error) => {
                        // Codes and gateway text are credential-free.
                        let code = match &error { Failure::Other { code, .. } => *code, _ => "title.failed" };
                        tracing::warn!(thread_id = %thread, code, error = %error, "Thread title generation failed; keeping the first-message title")
                    }
                }
            });
        }
        Ok(ui::TurnAccepted {
            turn_id: turn.to_string(),
        })
    }


    async fn queue_action(
        &self,
        thread: &str,
        sup: &Supervisor,
        operation: Operation,
        generation_bound: bool,
        events: Vec<DecidedEvent>,
    ) -> Result<OperationResult> {
        self.queue_action_correlated(thread,sup,operation,generation_bound,events,&CommandId::generate()).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn queue_action_correlated(
        &self,
        thread:&str,
        sup:&Supervisor,
        operation:Operation,
        generation_bound:bool,
        events:Vec<DecidedEvent>,
        command_id:&CommandId,
    )->Result<OperationResult>{
        // Stop preempts a settling switch; everything else requires a
        // settled switch (callers hold a `lock_settled` action lock).
        if !matches!(operation, Operation::Stop) { Self::ensure_settled(sup)?; }
        let (binding, generation) = {
            let s = sup.state.lock();
            (s.binding.clone(), s.generation)
        };
        let stopping = matches!(operation, Operation::Stop);
        // Stop is identity-free: a live process whose binding was cleared (an
        // unasked session switch) is still stopped, directly through the
        // adapter since there is no binding to record an outbox entry under.
        let binding = match binding {
            Some(binding) => Some(binding),
            None if stopping => None,
            None => return Err(Failure::conflict("no_binding", "The agent session is not ready.")),
        };
        if !stopping {
            Self::ensure_not_abandoned(sup)?;
            let runtime = self.self_weak.upgrade().ok_or_else(|| Failure::unavailable("queue.admission"))?;
            let thread = thread.to_owned();
            tokio::task::spawn_blocking(move || runtime.ensure_task_dispatch(&thread)).await
                .map_err(|_| Failure::internal("queue.admission", "Queue admission worker failed."))??;
        }
        let _stop_capture = if stopping {
            // Child transcripts become unreadable once the root exits, so Stop
            // takes one bounded final read. It preempts any background capture
            // (which may be paging a slow child) instead of queueing behind it,
            // and keeps it preempted until the dispatch below returns.
            let hold = child_history::StopCapture::preempt(sup);
            let capture = tokio::time::timeout(Duration::from_secs(3), self.capture_children(thread, sup)).await;
            if !matches!(capture, Ok(Ok(()))) {
                tracing::warn!(thread_id = %thread, "final child history capture failed or timed out before Stop");
                self.emit_live(thread, ui::LiveEvent::Notice { level: ui::NoticeLevel::Warning, message: "Stopping without a complete final child history capture; previously saved messages are retained.".into(), source: None });
            }
            Some(hold)
        } else { None };
        let mut ended = sup.ended.subscribe();
        let dispatched = match binding {
            Some(binding) => {
                let mut op = NewOperation::new(binding, operation);
                if generation_bound {
                    op.process_generation = Some(generation);
                }
                let operation_thread = ThreadId::new(thread);
                let operation_command = command_id.clone();
                let outcome = self.queue_core(move |core| core.apply(Some(&operation_thread), &operation_command, events, vec![op])).await?;
                if stopping { sup.state.lock().stopping = true; }
                self.dispatch(thread, sup, &outcome.operations[0]).await
            }
            None => {
                if !events.is_empty() {
                    let operation_thread = ThreadId::new(thread);
                    self.queue_core(move |core| core.decide(&operation_thread, &events)).await?;
                }
                sup.state.lock().stopping = true;
                sup.agent.execute(Operation::Stop).await.map_err(Failure::from)
            }
        };
        let result = match dispatched {
            Ok(result) => result,
            Err(error) => {
                if stopping { sup.state.lock().stopping = false; }
                return Err(error);
            }
        };
        // Drain the old generation's exit frames before another action can
        // Resume. Stop acknowledges emitted frames, not consumed frames.
        if stopping {
            tokio::time::timeout(Duration::from_secs(5), async {
                while *ended.borrow_and_update() < generation {
                    ended.changed().await.map_err(|_| {
                        Failure::conflict("process_exit_missing", "The process exit stream closed.")
                    })?;
                }
                Ok::<(), Failure>(())
            })
            .await
            .map_err(|_| {
                Failure::conflict(
                    "process_exit_missing",
                    "The process stopped but its exit event was not received.",
                )
            })??;
        }
        Ok(result)
    }

    /// Activity is runtime-only: no acceptance/effect queue, receipt or input resolution.
    pub(crate) async fn input_activity(
        self: &Arc<Self>,
        thread: &str,
        request: String,
        answers: Vec<ui::AskAnswer>,
    ) -> Result<()> {
        let runtime = self.clone();
        let thread = thread.to_owned();
        let request = p::NativeRequestId::new(request);
        let lookup_request = request.clone();
        let not_live = || Failure::conflict("input.not_live", "This request no longer belongs to a live process.");
        // Core reads and synchronous locks belong off the async worker. In particular,
        // never take the acceptance/action locks held by the prompt being edited.
        let (sup, binding, generation, epoch, mut ownership) = tokio::task::spawn_blocking(move || {
            if runtime.core.thread_archived(&ThreadId::new(&thread))? {
                return Err(Failure::conflict("thread_archived", "This thread is archived."));
            }
            runtime.ensure_task_dispatch(&thread)?;
            let sup = runtime.sessions.lock().get(&thread).cloned().ok_or_else(not_live)?;
            let ownership = sup.ownership();
            let live = runtime.core.live_input(&ThreadId::new(&thread), &lookup_request)?.ok_or_else(not_live)?;
            let prompt: ui::InputPrompt = serde_json::from_str(&live.prompt_json)
                .map_err(|_| Failure::internal("input.prompt", "The pending input is invalid."))?;
            let timed_form = matches!(&prompt, ui::InputPrompt::Ask { questions }
                if questions.first().and_then(|question| question.form.as_ref())
                    .and_then(|form| form.inactivity_timeout_ms).is_some_and(|ms| ms > 0)
                    && questions.iter().all(|question| question.form.is_some()));
            if !timed_form {
                return Err(Failure::input("input.activity_kind", "Only a timed native form accepts draft activity."));
            }
            Self::ensure_not_abandoned(&sup)?;
            Self::ensure_settled(&sup)?;
            let (generation, epoch) = {
                let state = sup.state.lock();
                if state.live.process != ui::ProcessState::Live || state.stopping || state.starting
                    || state.branching || state.pending_switch.is_some()
                    || state.binding.as_ref() != Some(&live.binding_id)
                    || live.generation != Some(state.generation)
                {
                    return Err(not_live());
                }
                (state.generation, state.input_epoch)
            };
            Ok::<_, Failure>((sup, live.binding_id, generation, epoch, ownership))
        }).await.map_err(|_| Failure::internal("input.activity", "Input activity lookup failed."))??;
        let current = || {
            let state = sup.state.lock();
            state.live.process == ui::ProcessState::Live && !state.stopping && !state.starting
                && !state.branching && state.pending_switch.is_none()
                && state.binding.as_ref() == Some(&binding) && state.generation == generation
                && state.input_epoch == epoch
                && !*sup.switch_settling.borrow()
        };
        if ownership.has_changed().unwrap_or(true) || !current() { return Err(not_live()); }
        let operation = Operation::InputActivity {
            request,
            answers: answers.into_iter().map(|answer| p::AskAnswer {
                id: answer.id, selected_options: answer.selected_options, custom_input: answer.custom_input,
            }).collect(),
        };
        // A replacement owner cancels delivery, not merely the acknowledgement.
        // The adapter additionally validates its captured pending input at dispatch.
        let result = tokio::select! {
            biased;
            _ = ownership.changed() => return Err(not_live()),
            result = sup.agent.execute(operation) => result,
        };
        if ownership.has_changed().unwrap_or(true) || !current() { return Err(not_live()); }
        match result? {
            OperationResult::Done => Ok(()),
            _ => Err(Failure::internal("input.activity", "Unexpected input activity response.")),
        }
    }

    pub async fn answer(
        self: &Arc<Self>,
        thread: &str,
        request: String,
        answer: ui::InputAnswer,
    ) -> Result<()> {
        self.accept_blocking(thread, move |runtime, thread, sup, running| runtime.answer_accepted(thread, sup, running, request, answer)).await
    }

    /// Answer's acceptance, on a blocking-pool thread with the acceptance lock.
    fn answer_accepted(self: &Arc<Self>, thread: &str, sup: &Arc<Supervisor>, running: &mut bool, request: String, answer: ui::InputAnswer) -> Result<()> {
        self.core.thread(&ThreadId::new(thread))?;
        if request.starts_with("forge-read:") { return Err(Failure::other(ui::ErrorClass::Auth, "forge.authenticated_caller_required", "CI content consent requires the authenticated input route.")); }
        let request = p::NativeRequestId::new(request);
        let live = self.core.live_input(&ThreadId::new(thread), &request)?;
        let valid = {
            let s = sup.state.lock();
            live.as_ref().is_some_and(|input| {
                s.live.process == ui::ProcessState::Live
                    && s.binding.as_ref() == Some(&input.binding_id)
                    && input.generation == Some(s.generation)
            })
        };
        let not_live = || {
            Failure::conflict(
                "input.not_live",
                "This request no longer belongs to a live process.",
            )
        };
        if !valid {
            return Err(not_live());
        }
        let binding = live.map(|l| l.binding_id).ok_or_else(not_live)?;
        let display = match &answer {
            ui::InputAnswer::ForgeApproval { .. } => return Err(Failure::other(ui::ErrorClass::Auth, "forge.authenticated_caller_required", "Forge approvals require the authenticated input route.")),
            ui::InputAnswer::Approve => "Approved".into(),
            ui::InputAnswer::Deny => "Denied".into(),
            ui::InputAnswer::Value { value } => value.clone(),
            ui::InputAnswer::Confirmed { confirmed } => {
                if *confirmed { "Yes" } else { "No" }.into()
            }
            ui::InputAnswer::Ask { answers } => answers.iter().map(|answer| {
                let mut values = answer.selected_options.clone();
                if let Some(custom) = answer.custom_input.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    values.push(custom.to_owned());
                }
                format!("{}: {}", answer.id, values.join(", "))
            }).collect::<Vec<_>>().join("\n"),
            ui::InputAnswer::Cancel => "Cancelled".into(),
        };
        let answer = match answer {
            ui::InputAnswer::ForgeApproval { .. } => return Err(Failure::other(ui::ErrorClass::Auth, "forge.authenticated_caller_required", "Forge approvals cannot be forwarded as native inputs.")),
            ui::InputAnswer::Approve => p::InputAnswer::Approve,
            ui::InputAnswer::Deny => p::InputAnswer::Deny,
            ui::InputAnswer::Value { value } => p::InputAnswer::Value { value },
            ui::InputAnswer::Confirmed { confirmed } => p::InputAnswer::Confirmed { confirmed },
            ui::InputAnswer::Ask { answers } => p::InputAnswer::Ask {
                answers: answers.into_iter().map(|answer| p::AskAnswer {
                    id: answer.id,
                    selected_options: answer.selected_options,
                    custom_input: answer.custom_input,
                }).collect(),
            },
            ui::InputAnswer::Cancel => p::InputAnswer::Cancelled,
        };
        let generation = sup.state.lock().generation;
        let effect = AcceptedEffect::Action { operation: Operation::Answer { request: request.clone(), answer }, generation, binding: binding.clone() };
        self.accept_effect(thread, &uuid::Uuid::now_v7().to_string(), &effect, None, vec![DecidedEvent::InputAnswered { binding_id: binding, request_id: request, answer: display }])?;
        self.wake_effects(thread, sup, running);
        self.refresh_activity(thread, sup)?;
        Ok(())
    }

    /// Stop preempts (PERFORMANCE.md section 1): its Core work runs on the
    /// blocking pool, never on an async worker, and its reads never wait for
    /// WAL reclamation (`Core::preempting`). Once started it runs to the end,
    /// cancelling the launch and queueing the native Stop, even if the caller
    /// stops waiting.
    pub async fn stop(self: &Arc<Self>, thread: &str) -> Result<()> {
        self.accept_blocking(thread, |runtime, thread, sup, _running| runtime.stop_accepted(thread, sup)).await
    }

    /// Stop's acceptance, on a blocking-pool thread with the acceptance lock.
    fn stop_accepted(self: &Arc<Self>, thread: &str, sup: &Arc<Supervisor>) -> Result<()> {
        self.core.thread(&ThreadId::new(thread))?;
        sup.state.lock().input_epoch += 1;
        sup.state.lock().stopping = true;
        self.core.task_watch_cancel_thread(thread)?;
        self.task_watchers.cancel_thread(thread);
        let mut events = vec![DecidedEvent::EffectsHeld];
        if self.core.message_queue(&ThreadId::new(thread))?.held.is_none() {
            events.push(DecidedEvent::MessageQueueHeld { reason: ui::QueueHold::Stopped });
        }
        self.core.decide(&ThreadId::new(thread), &events)?;
        sup.launch_cancel.lock().cancel();
        sup.stop_pending.fetch_add(1, Ordering::SeqCst);
        let runtime = self.clone();
        let thread = thread.to_owned();
        let sup = sup.clone();
        tokio::spawn(async move {
            // Native Stop preempts live dispatch without its action lock. Cold
            // launch is cancelled first, then cleaned under the lock so no
            // later launch can escape the stop.
            let live = sup.state.lock().live.process == ui::ProcessState::Live;
            let action = sup.action.clone().try_lock_owned().ok();
            let result = async {
                if live {
                    runtime.queue_action(&thread, &sup, Operation::Stop, true, Vec::new()).await?;
                    drop(action);
                } else {
                    let _action = match action { Some(action) => action, None => sup.action.clone().lock_owned().await };
                    runtime.stop_unpublished_launch(&thread, &sup).await?;
                }
                Ok::<(), Failure>(())
            }.await;
            if let Err(error) = result {
                runtime.emit_live(&thread, ui::LiveEvent::Notice { level: ui::NoticeLevel::Error, message: format!("Stop failed: {error}"), source: None });
            }
            *sup.launch_cancel.lock() = tokio_util::sync::CancellationToken::new();
            sup.stop_pending.fetch_sub(1, Ordering::SeqCst);
            sup.stop_finished.notify_waiters();
        });
        Ok(())
    }

    /// Stops a thread whose process is not live, after its launch was cancelled.
    /// Callers hold the action lock, so no later launch can escape the stop.
    async fn stop_unpublished_launch(&self, thread: &str, sup: &Supervisor) -> Result<()> {
        match sup.agent.execute(Operation::Stop).await {
            Ok(_) => {},
            // Cancelling an unpublished launch leaves no adapter slot.
            Err(p::AgentError::Conflict { message }) if message == "not_running" => {},
            Err(error) => return Err(error.into()),
        }
        {
            let mut state = sup.state.lock();
            state.starting = false;
            state.running = false;
            state.live.process = ui::ProcessState::Exited;
        }
        sup.ownership_changed();
        self.release(thread);
        self.emit_live(thread, ui::LiveEvent::Process { state: ui::ProcessState::Exited, detail: None });
        self.refresh_activity(thread, sup)?;
        Ok(())
    }

    pub(crate) async fn stop_schedule_run(self: &Arc<Self>, run: &ui::ScheduleRun) -> Result<bool> {
        let sup = self.thread_supervisor(&run.thread_id)?;
        let _action = Self::lock_settled(&sup).await;
        if let Some(goal_id)=&run.native_goal_id {
            if !self.core.schedule_goal_owns_binding(run)? || sup.state.lock().live.session.as_ref().and_then(|session|session.goal.as_ref()).is_none_or(|state|&state.goal.id!=goal_id) {return Ok(false);}
        } else if !self.core.schedule_run_owns_current_turn(run)? { return Ok(false); }
        self.core.thread(&ThreadId::new(&run.thread_id))?;
        sup.state.lock().input_epoch += 1;
        if sup.state.lock().live.process == ui::ProcessState::Live {
            self.queue_action(&run.thread_id, &sup, Operation::Stop, true, Vec::new()).await?;
        }
        Ok(true)
    }

    /// Thread-only choice; the adapter applies it as a native session override.
    pub async fn set_auto_compaction(self: &Arc<Self>, thread: &str, enabled: Option<bool>) -> Result<()> {
        self.set_context_control(thread, move |settings| settings.auto_compaction = enabled).await
    }

    /// Thread-only choice; the adapter applies it as a native session override.
    pub async fn set_extended_context(self: &Arc<Self>, thread: &str, enabled: Option<bool>) -> Result<()> {
        self.set_context_control(thread, move |settings| settings.extended_context = enabled).await
    }

    async fn set_context_control(self: &Arc<Self>, thread: &str, change: impl FnOnce(&mut ui::ThreadSettings) + Send + 'static) -> Result<()> {
        self.accept_blocking(thread, move |runtime, thread, sup, running| {
            let id = ThreadId::new(thread);
            let mut settings = runtime.core.thread(&id)?.settings;
            change(&mut settings);
            let effect = AcceptedEffect::Context { settings: settings.clone() };
            runtime.accept_effect(thread, &uuid::Uuid::now_v7().to_string(), &effect, None, vec![DecidedEvent::ThreadSettingsChanged { settings }])?;
            runtime.wake_effects(thread, sup, running);
            Ok(())
        }).await
    }

    /// Persist immediately; native arming/disarming waits for its safe idle boundary.
    pub async fn set_prewalk(self: &Arc<Self>, thread: &str, prewalk: Option<ui::gateway::policy::PrewalkOverride>) -> Result<()> {
        if prewalk.as_ref().and_then(|value| value.target.as_deref()).is_some_and(|target| !noli_gateway::policy::settings::valid_prewalk_target(target)) {
            return Err(Failure::input("prewalk.target", "Choose a model or role from the Gateway catalog."));
        }
        self.accept_blocking(thread, move |runtime, thread, sup, running| {
            let id = ThreadId::new(thread);
            let summary = runtime.core.thread(&id)?;
            if summary.settings.model.as_deref() == Some("auto") || summary.presentation.auto_model.is_some() {
                return Err(Failure::conflict("prewalk.auto_model", "Prewalk is disabled for Auto Inference conversations."));
            }
            let mut settings = summary.settings;
            settings.prewalk = prewalk;
            let effect = AcceptedEffect::Context { settings: settings.clone() };
            runtime.accept_effect(thread, &uuid::Uuid::now_v7().to_string(), &effect, None, vec![DecidedEvent::ThreadSettingsChanged { settings }])?;
            runtime.wake_effects(thread, sup, running);
            Ok(())
        }).await
    }

    async fn refresh_thread_context(self: &Arc<Self>, thread: &str, sup: &Supervisor) -> Result<()> {
        let dir = sup.context_dir.lock().clone();
        if let Some(dir) = dir {
            let runtime = self.clone();
            let context_thread = ThreadId::new(thread);
            let applied = sup.execution_settings.lock().clone();
            tokio::task::spawn_blocking(move || {
                if !dir.is_dir() { return Ok(()); }
                let summary = runtime.core.thread(&context_thread)?;
                let mut settings = applied.unwrap_or(summary.settings);
                if settings.model.as_deref() == Some("auto") || summary.presentation.auto_model.is_some() {
                    settings.prewalk = Some(ui::gateway::policy::PrewalkOverride { enabled: Some(false), target: None });
                }
                crate::gateway::omp_projection::write_context_controls(&runtime.gateway, &dir, &settings)
                    .map_err(|_| Failure::unavailable("gateway.context_policy"))?;
                crate::gateway::omp_projection::write_prewalk(&runtime.gateway, &dir, settings.prewalk.as_ref(), settings.thinking.as_deref())
                    .map_err(|_| Failure::unavailable("gateway.prewalk_policy"))
            }).await.map_err(|_| Failure::unavailable("gateway.context_policy"))??;
        }
        Ok(())
    }

    pub(crate) fn refresh_context_policies(self: &Arc<Self>) {
        let sessions: Vec<_> = self.sessions.lock().iter().map(|(id, sup)| (id.clone(), sup.clone())).collect();
        for (thread, sup) in sessions {
            let runtime = self.clone();
            tokio::spawn(async move {
                if let Err(error) = runtime.refresh_thread_context(&thread, &sup).await {
                    runtime.emit_live(&thread, ui::LiveEvent::Notice {
                        level: ui::NoticeLevel::Error,
                        message: format!("Native context or prewalk policy could not be updated: {error}"),
                        source: None,
                    });
                }
            });
        }
    }

    /// Persist and publish before returning. The thread executor applies live
    /// model, effort and permission changes in submission order.
    pub async fn set_session(
        self: &Arc<Self>,
        thread: &str,
        model: Option<Option<String>>,
        thinking: Option<String>,
        mode: Option<ui::ApprovalMode>,
        profile: Option<String>,
    ) -> Result<()> {
        self.accept_blocking(thread, move |runtime, thread, sup, running| runtime.session_accepted(thread, sup, running, model, thinking, mode, profile)).await
    }

    /// The session change's acceptance, on a blocking-pool thread with the
    /// acceptance lock.
    #[allow(clippy::too_many_arguments)] // Mirrors set_session's optional changes.
    fn session_accepted(
        self: &Arc<Self>,
        thread: &str,
        sup: &Arc<Supervisor>,
        running: &mut bool,
        model: Option<Option<String>>,
        thinking: Option<String>,
        mode: Option<ui::ApprovalMode>,
        profile: Option<String>,
    ) -> Result<()> {
        let id = ThreadId::new(thread);
        let summary = self.core.thread(&id)?;
        let mut settings = summary.settings.clone();
        let effort_only = thinking.is_some() && model.is_none() && mode.is_none() && profile.is_none();
        if profile.as_deref().is_some_and(|profile| profile != settings.profile.as_deref().unwrap_or("default")) {
            return Err(Failure::conflict("thread.environment_locked", "A thread's original Oh My Pi environment cannot be changed."));
        }
        let profile = settings.profile.as_deref().unwrap_or("default");
        if model.is_some() {
            self.profile_launcher(profile)?;
        }
        if let Some(model) = &model {
            if let Some(model) = model {
                validate_model(model)?;
                if model == "auto" && (self.core.has_turns(&id)? || self.core.has_accepted_prompt(&id)? || summary.presentation.auto_model.is_some()) {
                    return Err(Failure::conflict("auto_model.locked", "Auto Inference is available only before the first prompt and before a choice has been committed."));
                }
                if model == "auto" && !self.gateway.effective_policy().map_err(|_| Failure::unavailable("auto_model.policy"))?.policy.auto_model.enabled {
                    return Err(Failure::conflict("auto_model.disabled", "Auto Inference is disabled on this machine. Enable it in Models & accounts or choose a model manually."));
                }
            }
            settings.model = model.clone();
        }
        if let Some(level) = &thinking {
            validate_thinking(level)?;
        }
        if settings.model.as_deref() == Some("auto") {
            settings.thinking = Some("auto".into());
            settings.prewalk.get_or_insert_with(Default::default).enabled = Some(false);
        } else if let Some(thinking) = thinking {
            settings.thinking = Some(thinking);
        }
        let approval_changed = mode.is_some_and(|mode| mode != settings.approval);
        if let Some(mode) = mode {
            settings.approval = mode;
        }
        let restart = approval_changed || settings.model != summary.settings.model;
        let effect = AcceptedEffect::Settings { settings: settings.clone(), effort_only, restart };
        self.accept_effect(thread, &uuid::Uuid::now_v7().to_string(), &effect, None, vec![DecidedEvent::ThreadSettingsChanged { settings }])?;
        self.wake_effects(thread, sup, running);
        Ok(())
    }

    async fn apply_saved_session(self: &Arc<Self>, thread: &str, sup: &Arc<Supervisor>, mut settings: ui::ThreadSettings, effort_only: bool, restart: bool) -> Result<()> {
        if settings.model.as_deref() == Some("auto")
            && let Some(decision) = self.core.thread(&ThreadId::new(thread))?.presentation.auto_model
        {
            settings.model = Some(decision.model);
            settings.thinking = Some(decision.thinking);
        }
        let pending_auto = settings.model.as_deref() == Some("auto");
        let requested = settings.clone();
        if !pending_auto {
            let summary = self.core.thread(&ThreadId::new(thread))?;
            let live_model = (effort_only && settings.model.is_none()).then(|| Self::live_effort_model(sup)).flatten();
            settings.thinking = Some(self.effective_thinking(settings.profile.as_deref().unwrap_or("default"), std::path::Path::new(&summary.workspace.path), settings.model.as_deref().or(live_model.as_deref()), settings.thinking.as_deref()).await?);
            if settings != requested {
                // Normalize the saved settings under the acceptance lock, on the
                // blocking pool and with preempting reads, so Stop never waits
                // behind it.
                let normalized = settings.clone();
                self.accept_blocking(thread, move |runtime, thread, _sup, _running| {
                    if runtime.core.thread(&ThreadId::new(thread))?.settings == requested {
                        runtime.core.decide(&ThreadId::new(thread), &[DecidedEvent::ThreadSettingsChanged { settings: normalized }])?;
                    }
                    Ok(())
                }).await?;
            }
            *sup.execution_settings.lock() = Some(settings.clone());
        }
        let selected_effort = settings.thinking.clone();
        let (live, working, planning) = {
            let s = sup.state.lock();
            (s.live.process == ui::ProcessState::Live, s.busy(),
                s.live.statuses.iter().any(|status| status.key == "noli.prewalk-implementation"))
        };
        if live && effort_only && !pending_auto && planning {
            self.refresh_thread_context(thread, sup).await?;
            if let Some(applied) = &mut sup.state.lock().applied_settings {
                applied.thinking = selected_effort;
            }
            self.emit_live(thread, ui::LiveEvent::Notice {
                level: ui::NoticeLevel::Info,
                message: "Implementation effort saved; native Prewalk will apply it after current work settles.".into(),
                source: None,
            });
            return Ok(());
        }
        if live && effort_only && !pending_auto && let Some(level) = selected_effort {
            let _checkout = if working { Some(self.hold_checkout(thread, sup)?) } else { None };
            // The native setter disables Auto for concrete levels. It changes
            // subsequent requests, not the request already in flight.
            self.queue_action(thread, sup, Operation::SetThinking { level: level.clone() }, true, Vec::new()).await?;
            if let Some(applied) = &mut sup.state.lock().applied_settings {
                applied.thinking = Some(level.clone());
            }
            if working {
                // Do not use send_locked: a separately saved model change must
                // not turn this steer into a stop/resume cutover.
                let result = self.queue_action(thread, sup, Operation::Steer {
                    text: format!("Thinking effort changed to {level}. Continue the current work with the new effort; do not repeat completed actions."),
                    images: Vec::new(),
                }, true, Vec::new()).await;
                if result.as_ref().err().is_some_and(Self::admission_ambiguous) {
                    sup.state.lock().admission_unknown = true;
                }
                result?;
                self.synchronize(thread, sup).await?;
            }
            self.emit_live(thread, ui::LiveEvent::Notice {
                level: ui::NoticeLevel::Info,
                message: if working {
                    format!("Effort {level} applied for subsequent requests; steering interjection submitted.")
                } else {
                    format!("Effort {level} applied for the next message.")
                },
                source: None,
            });
            return Ok(());
        }
        if !live || !restart || pending_auto {
            self.refresh_thread_context(thread, sup).await?;
            return Ok(());
        }
        // Keep the checkout across drained Stop and the explicit continuation;
        // another thread must not acquire it in the restart gap.
        let _checkout = if working {
            Some(self.hold_checkout(thread, sup)?)
        } else {
            None
        };
        self.queue_action(thread, sup, Operation::Stop, true, Vec::new()).await?;
        if working {
            // The accepted-effect FIFO keeps this continuation ordered. Native
            // identity is revalidated by submission; Stop can still preempt it.
            self.send_locked(thread, sup,
                "Continue the work interrupted by the session settings change from the current session history. The new settings apply; do not repeat completed actions.".into(),
                Some(String::new()), Vec::new(), ui::PromptDelivery::Prompt, false, None, None, None, None).await?;
        } else {
            self.ensure_live(thread, sup).await?;
        }
        Ok(())
    }

    pub async fn commands(self: &Arc<Self>, thread: &str) -> Result<Vec<ui::CommandOption>> {
        match self.read(thread, Operation::ListCommands).await? {
            OperationResult::Commands { commands } => Ok(commands
                .into_iter()
                .map(|c| ui::CommandOption {
                    name: c.name,
                    description: c.description,
                    hint: c.hint,
                    source: c.source,
                })
                .collect()),
            _ => Err(Failure::input(
                "invalid_agent_reply",
                "The agent did not return commands.",
            )),
        }
    }
    /// Roster observations must not start/resume the root or dispatch pending work.
    pub async fn agents_list(
        self: &Arc<Self>,
        thread: &str,
        persisted: Option<bool>,
    ) -> Result<ui::AgentsListResult> {
        let sup = self.thread_supervisor(thread)?;
        let _action = Self::lock_settled(&sup).await;
        let id = ThreadId::new(thread);
        if sup.state.lock().live.process != ui::ProcessState::Live {
            if let Some(binding) = self.core.thread(&id)?.binding_id {
                if let Some(mut roster) = self.core.child_roster(&id, &BindingId::new(binding))? {
                    for child in &mut roster.agents { child.live = false; child.streaming = false; }
                    return Ok(roster);
                }
            }
            return Ok(p::AgentsListResult {
                agents: Vec::new(), capabilities: BTreeMap::new(), definitions: Vec::new(),
                discovery: p::DiscoveryReport { status: p::DiscoveryStatus::NotRequested, reason: None,
                    detail: String::new(), restored: Vec::new(), pending: Vec::new() },
            });
        }
        match sup.agent.execute(Operation::AgentsList { persisted }).await? {
            OperationResult::AgentsList { controls } => {
                if let Some(binding) = sup.state.lock().binding.clone() { self.core.save_child_roster(&id, &binding, &controls)?; }
                // Other clients follow the roster through live events, so a
                // change this read observed is published to them as well.
                self.publish_roster(thread, &sup, |live| (child_history::observe_controls(live, &controls), ()));
                child_history::retain_child_partials(&sup, &controls.agents);
                sup.children_changed.notify_one();
                self.refresh_activity(thread, &sup)?;
                Ok(controls)
            }
            _ => Err(Failure::internal("adapter_result", "Expected child roster")),
        }
    }
    /// Observability must never start/resume the root or dispatch pending work.
    pub async fn agents_output(
        self: &Arc<Self>,
        thread: &str,
        agent_id: String,
        offset: Option<u64>,
        limit: Option<u32>,
    ) -> Result<ui::AgentOutput> {
        if agent_id.is_empty()
            || agent_id.len() > 512
            || limit.is_some_and(|n| n == 0 || n > 500)
            || offset.is_some_and(|n| n > 9_007_199_254_740_991)
        {
            return Err(Failure::input(
                "invalid_output_page",
                "Invalid agent id or transcript page bounds.",
            ));
        }
        let sup = self.thread_supervisor(thread)?;
        let id = ThreadId::new(thread);
        let limit = limit.unwrap_or(200);
        let binding = self.core.thread(&id)?.binding_id.map(BindingId::new)
            .ok_or_else(|| Failure::conflict("child_history_unavailable", "No stored child conversation is available."))?;
        if let Some(output) = self.core.child_output(&id, &binding, &agent_id, offset, limit)? { return Ok(output); }
        // No `sup.action` (PERFORMANCE.md §3): a capture pages native reads for
        // up to 10 s. `capture_pass` serializes on `child_capture`, which a
        // save cut short by Stop keeps until it commits, and Core fences each
        // save by binding. The generation and binding are rechecked below.
        let owner = {
            let state = sup.state.lock();
            (state.live.process == ui::ProcessState::Live).then(|| (state.generation, state.binding.clone()))
        };
        if let Some(owner) = owner {
            // Stop owns the final read and the closing process: yield to it
            // like the background worker instead of delaying it.
            let preempt = sup.capture_preempt.lock().clone();
            let capture = tokio::select! {
                biased;
                () = preempt.cancelled() => None,
                capture = tokio::time::timeout(Duration::from_secs(10), self.capture_children(thread, &sup)) => Some(capture),
            };
            let changed = {
                let state = sup.state.lock();
                state.generation != owner.0 || state.binding != owner.1
            };
            if changed {
                return Err(Failure::conflict("child_history.changed", "The agent session changed while reading child history. Try again."));
            }
            if let Some(output) = self.core.child_output(&id, &binding, &agent_id, offset, limit)? { return Ok(output); }
            if let Some(capture) = capture {
                capture.map_err(|_| Failure::conflict("child_history.timeout", "Child history capture timed out."))??;
            }
        }
        Err(Failure::conflict("child_history_unavailable", "This child has no saved conversation history yet."))
    }
    pub async fn child_action(
        self: &Arc<Self>,
        thread: &str,
        operation: Operation,
    ) -> Result<OperationResult> {
        let sup = self.thread_supervisor(thread)?;
        let action = Self::lock_settled(&sup).await;
        let _checkout = self.hold_checkout(thread, &sup)?;
        self.ensure_live(thread, &sup).await?;
        // Queued messages can wake an idle child; acquire the checkout before
        // enqueueing, not reactively after the bridge observes it running.
        let turn = matches!(
            operation,
            Operation::AgentsTurn { .. }
                | Operation::AgentsSteer { .. }
                | Operation::AgentsFollowUp { .. }
        );
        let cancelling = matches!(
            operation,
            Operation::CancelJob { .. } | Operation::AgentsKill { .. }
        );
        let (binding, generation) = {
            let s = sup.state.lock();
            (s.binding.clone(), s.generation)
        };
        let binding = binding
            .ok_or_else(|| Failure::conflict("no_binding", "The agent session is not ready."))?;
        if turn || cancelling {
            self.reserve(thread)?;
            let mut s = sup.state.lock();
            if turn {
                s.child_turns += 1;
            }
            if cancelling {
                s.cancelling += 1;
            }
        }
        let mut op = NewOperation::new(binding, operation);
        op.process_generation = Some(generation);
        let outcome = self.core.apply(
            Some(&ThreadId::new(thread)),
            &CommandId::generate(),
            Vec::new(),
            vec![op],
        );
        let outcome = match outcome {
            Ok(o) => o,
            Err(e) => {
                {
                    let mut s = sup.state.lock();
                    if turn {
                        s.child_turns -= 1;
                    }
                    if cancelling {
                        s.cancelling -= 1;
                    }
                }
                self.release(thread);
                return Err(e.into());
            }
        };
        let id = &outcome.operations[0];
        let claimed = self.core.mark_dispatch_started(id, Some(generation));
        let activity = self.refresh_activity(thread, &sup);
        drop(action);
        let mut result = match (activity, claimed) {
            (Err(error), _) => Err(error),
            (Ok(_), Ok(Claim::Started(op))) => {
                let result = sup.agent.execute(op.operation).await;
                match self.core.complete(id, result.as_ref().map(|_| ())) {
                    Ok(_) => result.map_err(Failure::from),
                    Err(error) => Err(error.into()),
                }
            }
            (Ok(_), Ok(Claim::Abandoned(_))) => Err(Failure::conflict(
                "operation_abandoned",
                "The target process has ended.",
            )),
            (Ok(_), Err(error)) => Err(error.into()),
        };
        if (turn || cancelling)
            && result.is_ok()
            && let Err(error) = self.synchronize(thread, &sup).await
        {
            result = Err(error);
        }
        {
            let mut s = sup.state.lock();
            if (turn || cancelling)
                && result.as_ref().err().is_some_and(Self::admission_ambiguous)
                && s.live.process == ui::ProcessState::Live
            {
                s.admission_unknown = true;
            }
            if turn {
                s.child_turns -= 1;
            }
            if cancelling {
                s.cancelling -= 1;
            }
        }
        self.release(thread);
        if self.refresh_activity(thread, &sup)? { self.task_progress_changed(thread)?; }
        result
    }
    pub async fn handoff(self: &Arc<Self>, thread: &str) -> Result<()> {
        self.maintenance(thread, Operation::Handoff { instructions: None })
            .await
    }

    /// Compact/Handoff reply once accepted; the cold start (if any) and the
    /// native compaction run on the thread's ordered effect executor.
    async fn maintenance(self: &Arc<Self>, thread: &str, operation: Operation) -> Result<()> {
        self.accept_blocking(thread, move |runtime, thread, sup, running| {
            if runtime.core.thread(&ThreadId::new(thread))?.state == ui::ThreadState::Archived {
                return Err(Failure::conflict("thread_archived", "This thread is archived."));
            }
            sup.state.lock().maintenance_admissible(&operation)?;
            runtime.accept_effect(thread, &uuid::Uuid::now_v7().to_string(), &AcceptedEffect::Maintenance { operation }, None, Vec::new())?;
            runtime.wake_effects(thread, sup, running);
            Ok(())
        }).await
    }

    /// Runs accepted maintenance under the executor's action lock, which is
    /// released once the operation is claimed so reads are not held behind
    /// the native compaction.
    async fn maintenance_locked(
        self: &Arc<Self>,
        thread: &str,
        sup: &Arc<Supervisor>,
        effect_id: &str,
        operation: Operation,
        action: &mut Option<tokio::sync::MutexGuard<'_, ()>>,
    ) -> Result<()> {
        self.ensure_live(thread, sup).await?;
        self.dispatch_pending(thread, sup, false).await?;
        let (binding, generation) = {
            let s = sup.state.lock();
            s.maintenance_admissible(&operation)?;
            (s.binding.clone(), s.generation)
        };
        let binding = binding
            .ok_or_else(|| Failure::conflict("no_binding", "The agent session is not ready."))?;
        self.reserve(thread)?;
        sup.state.lock().maintenance = true;
        let mut op = NewOperation::new(binding, operation);
        op.process_generation = Some(generation);
        // Transfer the accepted effect into its outbox operation in one commit
        // (as `AcceptedEffect::Action` does): Stop/Resume or a restart then
        // finds a completed effect and a generation-bound operation that the
        // outbox never replays, so the native operation runs at most once.
        let outcome = self.core.apply(
            Some(&ThreadId::new(thread)),
            &CommandId::new(effect_id),
            vec![DecidedEvent::EffectCompleted { id: effect_id.to_owned(), failed: false }],
            vec![op],
        );
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                sup.state.lock().maintenance = false;
                self.release(thread);
                return Err(error.into());
            }
        };
        let id = &outcome.operations[0];
        let claimed = self.core.mark_dispatch_started(id, Some(generation));
        let activity = self.refresh_activity(thread, sup);
        drop(action.take());
        let result = match (activity, claimed) {
            (Err(error), _) => Err(error),
            (Ok(_), Ok(Claim::Started(op))) => {
                let result = sup.agent.execute(op.operation).await;
                match self.core.complete(id, result.as_ref().map(|_| ())) {
                    Ok(_) => result.map(|_| ()).map_err(Failure::from),
                    Err(error) => Err(error.into()),
                }
            }
            (Ok(_), Ok(Claim::Abandoned(_))) => Err(Failure::conflict(
                "operation_abandoned",
                "The target process has ended.",
            )),
            (Ok(_), Err(error)) => Err(error.into()),
        };
        sup.state.lock().maintenance = false;
        self.release(thread);
        if self.refresh_activity(thread, sup)? { self.task_progress_changed(thread)?; }
        result
    }
    async fn read(self: &Arc<Self>, thread: &str, op: Operation) -> Result<OperationResult> {
        let read_thread = ThreadId::new(thread);
        self.queue_core(move |core| core.thread(&read_thread).map(|_| ())).await?;
        let sup = self.supervisor(thread);
        // Reads never dispatch outbox work. The ordered executor owns that
        // work; native reads stay available before and during its claim.
        { let _action = Self::lock_settled(&sup).await; }
        self.ensure_live(thread, &sup).await?;
        Ok(sup.agent.execute(op).await?)
    }
    pub async fn interrupt(self: &Arc<Self>, thread: &str) -> Result<()> {
        // Native abort cancels only the foreground response. Background child
        // completions can start another turn, so user Stop ends this process
        // generation and drains its exit before an explicit action can resume.
        self.stop(thread).await
    }
    pub async fn compact(self: &Arc<Self>, thread: &str) -> Result<()> {
        self.maintenance(thread, Operation::Compact { instructions: None })
            .await
    }

    /// The thread's bindings and one binding's entries (default: current).
    pub fn binding_tree(&self, thread: &str, binding: Option<String>) -> Result<ui::BindingTree> {
        let id = ThreadId::new(thread);
        let summary = self.core.thread(&id)?;
        let bindings = self.core.bindings(&id)?;
        let binding = binding.or(summary.binding_id).ok_or_else(|| {
            Failure::conflict("no_binding", "The agent has not started in this thread.")
        })?;
        let entries = self
            .core
            .entries(&id, &BindingId::new(&binding))?
            .into_iter()
            .map(|e| ui::EntryInfo {
                entry_id: e.id.to_string(),
                parent_id: e.parent.map(|p| p.to_string()),
                kind: e.kind,
                text: e.text,
                on_path: e.on_path,
            })
            .collect();
        Ok(ui::BindingTree {
            bindings: bindings
                .into_iter()
                .map(|b| ui::BindingInfo {
                    binding_id: b.id.to_string(),
                    state: match b.state {
                        BindingState::Active => ui::BindingStatus::Active,
                        BindingState::Superseded => ui::BindingStatus::Superseded,
                        BindingState::Lost => ui::BindingStatus::Lost,
                    },
                    parent_binding_id: b.parent.map(|p| p.to_string()),
                    branched_from_entry: b.branched_from.map(|e| e.to_string()),
                    created_ms: b.created_ms,
                })
                .collect(),
            binding_id: binding,
            entries,
        })
    }

    /// Branches the thread at one of its current binding's native user
    /// entries: the agent mints a new native session holding the path up to
    /// that entry's parent, which becomes the thread's active binding; the
    /// old binding stays browsable, read-only. Returns the selected entry's
    /// text for the composer, when the agent returns it.
    ///
    /// Only while nothing runs: no turn, child turn or maintenance, and the
    /// checkout is reserved for the duration. The outbox records the branch
    /// before it is sent and is never re-sent: an outcome that can't be
    /// established (the process died, the switch was never observed) marks
    /// it unknown and stops the process instead of guessing. A refusal or
    /// cancellation keeps the old binding and its process.
    pub async fn branch(self: &Arc<Self>, thread: &str, entry: String) -> Result<ui::BranchResult> {
        let sup = self.thread_supervisor(thread)?;
        // Settlement is awaited outside the lock and before the binding and
        // busy reads below.
        let mut action = Some(Self::lock_settled(&sup).await);
        // Set once the switch releases `action`; dropped after cleanup below.
        let mut settlement = None;
        let id = ThreadId::new(thread);
        let summary = self.core.thread(&id)?;
        if summary.state == ui::ThreadState::Archived {
            return Err(Failure::conflict(
                "thread_archived",
                "This thread is archived.",
            ));
        }
        let current = self
            .core
            .active_binding(&id)?
            .ok_or_else(|| Failure::conflict("no_binding", "The agent session is not ready."))?;
        let entry = p::NativeEntryId::new(entry);
        let selectable = self
            .core
            .entries(&id, &current.id)?
            .into_iter()
            .any(|e| e.id == entry && e.kind == "user_message" && e.on_path);
        if !selectable {
            return Err(Failure::input(
                "branch.entry",
                "Branch from one of this conversation's own messages.",
            ));
        }
        {
            let s = sup.state.lock();
            if s.busy() {
                return Err(Failure::conflict(
                    "turn_running",
                    "Wait for the running work to finish, or stop it, before branching.",
                ));
            }
        }
        sup.state.lock().branching = true;
        sup.ownership_changed();
        if let Err(error) = self.reserve(thread) {
            sup.state.lock().branching = false;
            return Err(error);
        }
        let result = self
            .branch_switch(thread, &sup, &id, current, entry, &mut action, &mut settlement)
            .await;
        sup.state.lock().branching = false;
        self.release(thread);
        self.refresh_activity(thread, &sup)?;
        result
    }

    #[allow(clippy::too_many_arguments)] // Branch identity plus the held action lock and settlement slot.
    async fn branch_switch(
        self: &Arc<Self>,
        thread: &str,
        sup: &Arc<Supervisor>,
        id: &ThreadId,
        current: noli_core::BindingRecord,
        entry: p::NativeEntryId,
        action: &mut Option<tokio::sync::MutexGuard<'_, ()>>,
        settlement: &mut Option<SwitchSettlement>,
    ) -> Result<ui::BranchResult> {
        self.ensure_live(thread, sup).await?;
        self.dispatch_pending(thread, sup, false).await?;
        if let Err(error) = self.synchronize(thread, sup).await {
            sup.state.lock().admission_unknown = true;
            return Err(error);
        }
        let (binding, generation) = {
            let s = sup.state.lock();
            (s.binding.clone(), s.generation)
        };
        if binding.as_ref() != Some(&current.id) {
            return Err(Failure::conflict(
                "binding_changed",
                "The conversation changed. Choose the message again.",
            ));
        }
        let recovered_work = {
            let s = sup.state.lock();
            s.starting || s.admissions > 0 || s.active_work() || s.unsettled()
        };
        if recovered_work {
            return Err(Failure::conflict(
                "turn_running",
                "Recovered native work is still active. Wait for it to finish or stop it.",
            ));
        }
        let mut op = NewOperation::new(
            current.id.clone(),
            Operation::BranchFrom {
                entry: entry.clone(),
            },
        );
        op.process_generation = Some(generation);
        let outcome = self
            .core
            .apply(Some(id), &CommandId::generate(), Vec::new(), vec![op])?;
        let op_id = outcome.operations[0].clone();
        let operation = match self.core.mark_dispatch_started(&op_id, Some(generation))? {
            Claim::Started(op) => op.operation,
            Claim::Abandoned(_) => {
                return Err(Failure::conflict(
                    "operation_abandoned",
                    "The target process has ended.",
                ));
            }
        };
        // Events of the new session wait behind the activation lock until
        // its binding is committed and pending.
        let activation = sup.activation.write().await;
        let previous_gateway_binding = sup.gateway_binding.lock().clone();
        let next_gateway_binding = BindingId::generate();
        *sup.gateway_binding.lock() = next_gateway_binding.clone();
        let result = sup.agent.execute(operation).await;
        if !matches!(&result, Ok(OperationResult::Branched { .. })) {
            *sup.gateway_binding.lock() = previous_gateway_binding;
        }
        match result {
            Ok(OperationResult::Branched {
                session,
                handle,
                editor_text,
            }) => {
                let binding_id = next_gateway_binding;
                self.core.complete_with(
                    &op_id,
                    Ok(()),
                    &[DecidedEvent::BindingActivated {
                        binding_id: binding_id.clone(),
                        session: session.clone(),
                        handle,
                        parent: Some(current.id.clone()),
                        branched_from: Some(entry),
                    }],
                )?;
                let switched = sup.switched.notified();
                tokio::pin!(switched);
                switched.as_mut().enable();
                sup.state.lock().pending_switch = Some((session, binding_id.clone()));
                drop(activation);
                // Release the thread's action lock for the event wait: reads
                // proceed, and native execution waits on the settlement
                // barrier, then re-reads the binding.
                *settlement = Some(SwitchSettlement::begin(sup));
                drop(action.take());
                // The adapter emitted `binding.created` before answering; it
                // is applied once the lock is released.
                if tokio::time::timeout(Duration::from_secs(10), switched)
                    .await
                    .is_err()
                {
                    sup.state.lock().pending_switch = None;
                    tracing::error!(thread_id = %thread, "branch switch was not observed; stopping");
                    // The runtime's binding is still the superseded one, so
                    // the outbox would abandon a Stop: stop directly.
                    let _ = sup.agent.execute(Operation::Stop).await;
                    return Err(Failure::internal(
                        "branch_switch_missing",
                        "The branch was created but its events never arrived. The agent was stopped; it resumes the branch on the next action.",
                    ));
                }
                // The text is for the client that branched (its reply), not
                // for every composer showing the thread.
                Ok(ui::BranchResult {
                    binding_id: binding_id.to_string(),
                    editor_text,
                })
            }
            Ok(OperationResult::BranchCancelled) => {
                drop(activation);
                self.core.complete(&op_id, Ok(()))?;
                Err(Failure::conflict(
                    "branch_cancelled",
                    "An agent extension cancelled the branch. The conversation is unchanged.",
                ))
            }
            Err(error @ p::AgentError::Transport { .. }) => {
                drop(activation);
                // The branch may have happened. Never send it again; stop
                // the process so nothing more runs on an unknown session.
                let detail = agent_error_text(&error);
                self.core.outcome_unknown(&op_id, &detail)?;
                let _ = self
                    .queue_action(thread, sup, Operation::Stop, true, Vec::new())
                    .await;
                Err(error.into())
            }
            Err(error) => {
                drop(activation);
                self.core.complete(&op_id, Err(&error))?;
                Err(error.into())
            }
            Ok(_) => {
                drop(activation);
                let error = p::AgentError::Internal {
                    message: "The adapter did not return a branch.".into(),
                };
                self.core
                    .outcome_unknown(&op_id, &agent_error_text(&error))?;
                Err(error.into())
            }
        }
    }

    /// Stops local work and reports whether it drained cleanly. Each agent
    /// and the native refresh gate have a 25 second budget.
    pub async fn shutdown(&self) -> bool {
        self.task_dispatcher.shutdown.cancel();
        self.gateway.shutdown();
        // Settles every in-flight watch install or Resume before agents stop.
        let watches_stopped = self.task_watchers.stop().await;
        self.stop_schedules().await;
        self.stop_storage_cleanup().await;
        let terminals = self.terminals.clone();
        let terminals_stopped = tokio::task::spawn_blocking(move || terminals.shutdown()).await.unwrap_or(false);
        if !terminals_stopped { tracing::warn!("terminal shutdown did not complete"); }
        self.omp_setup.shutdown.cancel();
        // An in-flight background native refresh finishes its profile and
        // native file writes before the caller releases the data directory;
        // later ones observe the cancellation under this gate and skip.
        let refresh = async {
            let settled = tokio::time::timeout(Duration::from_secs(25), self.native_refresh_gate.lock()).await.is_ok();
            if !settled { tracing::warn!("native refresh did not drain before shutdown"); }
            settled
        };
        let sessions = self.sessions.lock().iter().map(|(thread, sup)| (thread.clone(), sup.clone())).collect::<Vec<_>>();
        let stops = sessions.into_iter().map(|(thread, sup)| async move {
            let drained = tokio::time::timeout(Duration::from_secs(25), async {
                let _action = sup.action.lock().await;
                // The final read owns the closing process; the worker ends below.
                sup.capture_preempt.lock().cancel();
                // Best effort, as for any quit: the native transcript stays in
                // OMP's session files, so a failed final read never blocks a drain.
                if !matches!(tokio::time::timeout(Duration::from_secs(3), self.capture_children(&thread, &sup)).await, Ok(Ok(()))) {
                    tracing::warn!(thread_id = %thread, "final child history capture failed or timed out");
                }
                // A stopped or never-started supervisor may have no adapter
                // slot (the same `not_running` result as an unpublished Stop).
                let active = matches!(sup.state.lock().live.process, ui::ProcessState::Starting | ui::ProcessState::Live);
                let stopped = match sup.agent.execute(Operation::Stop).await {
                    Ok(_) => true,
                    Err(p::AgentError::Conflict { message }) if !active && message == "not_running" => true,
                    Err(error) => {
                        tracing::warn!(thread_id = %thread, error = %agent_error_text(&error), "agent Stop failed during shutdown");
                        false
                    }
                };
                stopped
            }).await;
            if drained.is_err() { tracing::warn!(thread_id = %thread, "agent Stop timed out during shutdown"); }
            sup.child_cancel.cancel();
            drained.unwrap_or(false)
        });
        let (agents, refresh_settled) = futures::future::join(futures::future::join_all(stops), refresh).await;
        let diagnostics = self.diagnostics.clone();
        let _ = tokio::task::spawn_blocking(move || diagnostics.close()).await;
        // Last: the caller releases the data directory next, and Mesh
        // connections and reconciliation can still change presence until now.
        self.mesh_presence.close().await;
        watches_stopped && terminals_stopped && refresh_settled && agents.into_iter().all(|drained| drained)
    }

    /// Adds a folder on this machine as a project (or reuses the project
    /// already at that folder) and starts a thread in it.
    ///
    /// Folder inspection and the first workspace's Git creation run without
    /// `projects_gate` and `profile_gate` (PERFORMANCE.md section 3). Under
    /// `projects_gate` the folder and the new worktree path are claimed, so a
    /// concurrent add or clone of the same folder is refused rather than
    /// publishing a second project, and cleanup treats both as owned. Both
    /// gates are taken again to recheck and publish.
    pub(crate) async fn add_local_project(
        self: &Arc<Self>,
        path: &str,
        create: bool,
        settings: ui::ThreadSettings,
    ) -> Result<ui::ProjectAdded> {
        let settings = {
            let _profiles = self.profile_gate.lock().await;
            let runtime = self.clone();
            tokio::task::spawn_blocking(move || runtime.initial_settings(settings))
                .await.map_err(|_| Failure::unavailable("gateway.catalog_unavailable"))??
        };
        {
            // Before inspection, which can create the folder: never inside a
            // worktree being removed. Rechecked with the claim below.
            let (_projects, [typed]) = self.lock_projects_resolved([path]).await?;
            self.ensure_not_cleaning(typed.as_deref())?;
        }
        let folder = workspace::project_folder(&self.host, path, create).await?;
        // `folder.path` is the canonical path the inspection printed (`pwd -P`):
        // the folder's identity for reservations and claims, and the path every
        // later step uses, so retargeting a symlink in `path` cannot redirect
        // them. No resolution runs under `projects_gate`.
        let identity = folder.path.clone();
        let thread_id = ThreadId::generate();
        let (project, is_new, worktree, claims) = {
            let (_projects, [typed]) = self.lock_projects_resolved([path]).await?;
            self.ensure_not_cleaning(typed.as_deref())?;
            self.ensure_not_cleaning(Some(std::path::Path::new(&identity)))?;
            // A clone, or a cancelled clone's pending removal, owns this folder.
            if self.clones.reserves(&identity) {
                return Err(Failure::conflict("project_exists", "A clone or cancelled clone still owns that folder."));
            }
            let existing = self.core.project_by_path(&folder.path)?;
            let is_new = existing.is_none();
            let project = existing.unwrap_or_else(|| ui::Project {
                id: noli_core::ProjectId::generate().to_string(),
                revision: ui::Cursor::default(),
                name: folder.name,
                path: folder.path,
                is_git: folder.is_git,
                default_branch: folder.default_branch,
                repository: None,
                clone: None,
            });
            let worktree = project.is_git && self.core.settings()?.0.default_workspace == ui::WorkspaceKind::Worktree;
            let folder_claim = self.claim_project_folder(std::path::PathBuf::from(&project.path))?;
            let worktree_claim = if worktree {
                Some(self.claim_worktree_creation(workspace::new_worktree_path(&self.data_dir, &project.id, thread_id.as_str()))?)
            } else { None };
            (project, is_new, worktree, (folder_claim, worktree_claim))
        };
        let release = |claims| async move {
            let _projects = self.projects_gate.lock().await;
            drop(claims);
        };
        let created = match self.core.settings() {
            Ok(defaults) => workspace::thread_workspace(
                &self.data_dir,
                &self.host,
                &project,
                thread_id.as_str(),
                worktree,
                None,
                defaults.0.submodule_policy,
            ).await,
            Err(error) => Err(error.into()),
        };
        let workspace = match created {
            Ok(workspace) => workspace,
            Err(error) => {
                release(claims).await;
                return Err(error);
            }
        };
        let error = 'publish: {
            let (_projects, [location]) = match self.lock_projects_resolved([&workspace.path]).await {
                Ok(locked) => locked,
                Err(error) => break 'publish error,
            };
            let _profiles = self.profile_gate.lock().await;
            let published = (|| -> Result<()> {
                // A clone cannot reserve a claimed folder, and cleanup cannot
                // claim one: these rechecks cover state from before the claim.
                self.ensure_not_cleaning(location.as_deref())?;
                if self.clones.reserves(&identity) {
                    return Err(Failure::conflict("project_exists", "A clone or cancelled clone still owns that folder."));
                }
                let omp = self.core.settings()?.0.omp;
                if settings.profile.as_deref() != Some(omp.default_profile.as_str())
                    || !omp.profile(settings.profile.as_deref()).is_some_and(|profile| profile.enabled)
                {
                    return Err(Failure::conflict("thread.environment_changed", "The active environment changed while creating the workspace. Try again."));
                }
                let mut events = Vec::new();
                if is_new {
                    events.push(DecidedEvent::ProjectAdded {
                        project_id: noli_core::ProjectId::new(&project.id),
                        name: project.name.clone(),
                        path: project.path.clone(),
                        is_git: project.is_git,
                        default_branch: project.default_branch.clone(),
                    });
                }
                events.push(DecidedEvent::ThreadCreated {
                    project_id: Some(noli_core::ProjectId::new(&project.id)),
                    title: "New thread".into(),
                    workspace: workspace.clone(),
                    settings,
                });
                self.core.apply(Some(&thread_id), &CommandId::generate(), events, Vec::new())?;
                Ok(())
            })();
            match published {
                // The project and thread own their paths now; release the
                // claims under the gate.
                Ok(()) => { drop(claims); return self.added_project(&project.id, &thread_id, is_new); },
                Err(error) => error,
            }
        };
        // Rolled back outside the gates; the claims keep other owners off meanwhile.
        let error = workspace::unpublished_workspace_failure(&self.host, &project.path, &workspace, error).await;
        release(claims).await;
        Err(error)
    }

    fn added_project(&self, project: &str, thread: &ThreadId, is_new: bool) -> Result<ui::ProjectAdded> {
        if is_new {
            // Read the repository identity in the background.
            self.reactor.request(thread.as_str());
        }
        Ok(ui::ProjectAdded {
            project: self.project(project)?,
            thread: Some(self.summary(thread.as_str())?),
        })
    }

    pub(crate) async fn create_thread(
        self: &Arc<Self>,
        project: Option<&str>,
        title: Option<String>,
        worktree: bool,
        base: Option<String>,
        settings: ui::ThreadSettings,
    ) -> Result<ui::ThreadSummary> {
        self.create_thread_identified(ThreadId::generate(), project, title, worktree, base, settings).await
    }

    pub(crate) async fn create_thread_identified(
        self: &Arc<Self>,
        id: ThreadId,
        project: Option<&str>,
        title: Option<String>,
        worktree: bool,
        base: Option<String>,
        settings: ui::ThreadSettings,
    ) -> Result<ui::ThreadSummary> {
        // Resolve environment defaults without holding project publication.
        let _profiles = self.profile_gate.lock().await;
        let runtime = self.clone();
        let settings = tokio::task::spawn_blocking(move || runtime.initial_settings(settings))
            .await.map_err(|_| Failure::unavailable("gateway.catalog_unavailable"))??;
        // Initial environment selection is complete; Git creation does not
        // depend on provider credentials or native settings.
        drop(_profiles);
        // `projects_gate` orders project publication and stale-worktree
        // removal; it is not held across Git (PERFORMANCE.md section 3). The
        // new worktree's path is claimed under it instead: cleanup's final
        // owner check (under the gate) treats a claimed path as owned, so it
        // cannot remove the unpublished worktree. The claim is released under
        // the gate after publication or rollback.
        let (project, title, claim) = {
            let _projects = self.projects_gate.lock().await;
            if project.is_none() && (worktree || base.is_some()) {
                return Err(Failure::input("not_git", "A temporary workspace cannot use a worktree or Git base."));
            }
            let project = project.map(|id| self.project(id)).transpose()?;
            if project.as_ref().is_some_and(|project| project.clone.is_some()) {
                return Err(Failure::conflict(
                    "project.cloning",
                    "The project's clone hasn't finished.",
                ));
            }
            let title = title.unwrap_or_else(|| "New thread".into());
            if title.trim().is_empty() {
                return Err(Failure::input("empty_title", "Enter a title."));
            }
            let claim = match &project {
                Some(project) if worktree => Some(self.claim_worktree_creation(workspace::new_worktree_path(&self.data_dir, &project.id, id.as_str()))?),
                _ => None,
            };
            (project, title, claim)
        };
        let release = |claim| async move {
            let _projects = self.projects_gate.lock().await;
            drop(claim);
        };
        let created = match &project {
            Some(project) => match self.core.settings() {
                Ok(settings) => workspace::thread_workspace(
                    &self.data_dir,
                    &self.host,
                    project,
                    id.as_str(),
                    worktree,
                    base.as_deref(),
                    settings.0.submodule_policy,
                ).await,
                Err(error) => Err(error.into()),
            },
            None => crate::temporary_workspace::create(id.as_str()),
        };
        let workspace = match created {
            Ok(workspace) => workspace,
            Err(error) => {
                release(claim).await;
                return Err(error);
            }
        };
        // Recheck the environment after Git work and hold its identity only
        // through publication. A changed default must not create a thread in a
        // now-historical environment.
        let error = 'publish: {
            let (_projects, [location]) = match self.lock_projects_resolved([&workspace.path]).await {
                Ok(locked) => locked,
                Err(error) => break 'publish error,
            };
            let _profiles = self.profile_gate.lock().await;
            let published = (|| -> Result<()> {
                if let Some(project) = &project { self.project(&project.id)?; }
                let omp = self.core.settings()?.0.omp;
                if settings.profile.as_deref() != Some(omp.default_profile.as_str())
                    || !omp.profile(settings.profile.as_deref()).is_some_and(|profile| profile.enabled)
                {
                    return Err(Failure::conflict("thread.environment_changed", "The active environment changed while creating the workspace. Try again."));
                }
                self.publish_created_thread(&id, project.as_ref(), title, workspace.clone(), settings, location.as_deref())
            })();
            match published {
                // The thread owns the worktree now; release the claim under the gate.
                Ok(()) => { drop(claim); return self.summary(id.as_str()); },
                Err(error) => error,
            }
        };
        let error = match &project {
            // Rolled back outside the gates; the claim keeps cleanup off it meanwhile.
            Some(project) => workspace::unpublished_workspace_failure(&self.host, &project.path, &workspace, error).await,
            None => {
                // Only remove an empty unpublished directory; never discard files.
                let _ = std::fs::remove_dir(&workspace.path);
                error
            }
        };
        release(claim).await;
        Err(error)
    }

    /// Both ordinary threads.create and task sagas publish the same creation
    /// event. `location` is the workspace path's identity from
    /// [`Self::lock_projects_resolved`], whose gate the caller holds.
    fn publish_created_thread(&self, id: &ThreadId, project: Option<&ui::Project>, title: String, workspace: ui::Workspace, settings: ui::ThreadSettings, location: Option<&std::path::Path>) -> Result<()> {
        self.ensure_not_cleaning(location)?;
        self.core.apply(Some(id), &CommandId::generate(), vec![DecidedEvent::ThreadCreated {
            project_id: project.map(|project| noli_core::ProjectId::new(&project.id)),
            title, workspace, settings,
        }], Vec::new())?;
        Ok(())
    }

    /// Branches a new worktree in `project` can start from.
    pub(crate) async fn project_branches(&self, project: &str) -> Result<ui::ProjectBranches> {
        let project = self.project(project)?;
        if project.clone.is_some() {
            return Err(Failure::conflict(
                "project.cloning",
                "The project's clone hasn't finished.",
            ));
        }
        if project.is_git {
            let remotes = workspace::git_checked(&self.host, &project.path, &["remote"]).await?;
            for remote in String::from_utf8_lossy(&remotes.stdout).lines().filter(|name| !name.is_empty()) {
                // Enumerate every remote's branches, including single-branch clones
                // and remotes excluded from fetch --all. Prune only tracking refs.
                let refspec = format!("+refs/heads/*:refs/remotes/{remote}/*");
                workspace::git_checked(&self.host, &project.path, &[
                    "fetch", "--prune", "--no-prune-tags", "--no-tags",
                    "--no-recurse-submodules", "--no-auto-gc", "--", remote, &refspec,
                ]).await?;
            }
        }
        workspace::branches(&self.host, &project).await
    }

    /// Uncommitted changes in the thread's workspace.
    pub async fn workspace_state(&self, thread: &str) -> Result<ui::WorkspaceState> {
        let summary = self.core.thread(&ThreadId::new(thread))?;
        let (changes, content_id, git) = if summary.project_id.is_none() {
            (Vec::new(), None, None)
        } else {
            let (changes, content_id, git) = self.observe_workspace(&summary.workspace.path).await?;
            (changes, Some(content_id), Some(git))
        };
        Ok(ui::WorkspaceState {
            thread_id: thread.to_owned(),
            changes,
            content_id,
            git,
            checked_ms: crate::reactor::now_ms(),
        })
    }

    /// Commit generation cannot race an agent turn or another checkout owner.
    /// The model call runs outside `projects_gate`. HEAD, the symbolic branch
    /// and the index tree are captured first; the model sees the diff between
    /// those immutable objects, and the same identity must still hold under
    /// the gate before committing.
    pub(crate) async fn commit_workspace(self: &Arc<Self>, thread: &str) -> Result<()> {
        let mut guard = self.git_mutation(thread).await?;
        let summary = guard.summary.clone();
        let sup = self.thread_supervisor(thread)?;
        if !summary
            .project_id
            .as_deref()
            .map(|id| self.project(id))
            .transpose()?
            .is_some_and(|project| project.is_git)
        {
            return Err(Failure::input(
                "not_git",
                "This workspace is not a Git repository.",
            ));
        }
        guard.release_projects();
        self.restore_workspace(&summary).await?;
        guard.reacquire_projects().await?;
        let result = async {
            self.refresh_activity(thread, &sup)?;
            let root = &summary.workspace.path;
            // Selection comes from index entries, never from presentation settings
            // that can hide a staged submodule's rendered diff.
            let selected = workspace::git_checked(
                &self.host,
                root,
                &[
                    "diff",
                    "--cached",
                    "--name-only",
                    "-z",
                    "--ignore-submodules=none",
                    "--no-ext-diff",
                    "--no-textconv",
                ],
            )
            .await?;
            if selected.stdout.is_empty() {
                workspace::git_checked(&self.host, root, &["add", "--all"]).await?;
            }
            let identity = self.commit_identity(root).await?;
            #[cfg(test)]
            Self::commit_test_gate(&self.commit_snapshot_gate).await?;
            let diff = self.identity_diff(root, &identity).await?;
            if diff.is_empty() {
                return Err(Failure::input(
                    "commit.empty",
                    "There are no changes to commit.",
                ));
            }
            // Other projects launch and mutate during generation; this thread
            // stays fenced by its action lock, reservation and `committing`.
            guard.release_projects();
            #[cfg(test)]
            Self::commit_test_gate(&self.commit_message_gate).await?;
            let client = self.gateway.client(self.gateway.machine()?.clone());
            let message = crate::background::commit_message(
                &client,
                thread.to_owned(),
                String::from_utf8_lossy(&diff).into_owned(),
            )
            .await?;
            guard.reacquire_projects().await?;
            if self.commit_identity(root).await? != identity {
                return Err(Failure::conflict(
                    "commit.changed",
                    "The branch or staged changes changed while the commit message was written. Commit again.",
                ));
            }
            workspace::commit_message(&self.host, root, message).await?;
            Ok(())
        }
        .await;
        drop(guard);
        if self.refresh_activity(thread, &sup)? { self.task_progress_changed(thread)?; }
        self.core.touch_thread(&ThreadId::new(thread))?;
        result
    }

    /// What a generated message describes and where the commit would land:
    /// HEAD (empty when unborn), the symbolic branch (empty when detached)
    /// and the index tree.
    async fn commit_identity(&self, root: &str) -> Result<CommitIdentity> {
        let text = |output: noli_host::ExecOutput| String::from_utf8_lossy(&output.stdout).trim().to_owned();
        Ok(CommitIdentity {
            head: text(workspace::git(&self.host, root, &["rev-parse", "--verify", "-q", "HEAD"]).await?),
            branch: text(workspace::git(&self.host, root, &["symbolic-ref", "-q", "HEAD"]).await?),
            tree: text(workspace::git_checked(&self.host, root, &["write-tree"]).await?),
        })
    }

    /// The staged diff as the immutable tree pair (HEAD or the empty tree, the
    /// captured index tree), so later index edits cannot leak into it.
    async fn identity_diff(&self, root: &str, identity: &CommitIdentity) -> Result<Vec<u8>> {
        let base = if identity.head.is_empty() {
            String::from_utf8_lossy(&workspace::git_checked(&self.host, root, &["hash-object", "-t", "tree", "/dev/null"]).await?.stdout).trim().to_owned()
        } else {
            identity.head.clone()
        };
        Ok(workspace::git_checked(
            &self.host,
            root,
            &[
                "diff",
                "--ignore-submodules=none",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                &base,
                &identity.tree,
            ],
        )
        .await?
        .stdout)
    }

    #[cfg(test)]
    async fn commit_test_gate(gate: &Mutex<Option<Arc<(tokio::sync::Notify, tokio::sync::Semaphore)>>>) -> Result<()> {
        let gate = gate.lock().clone();
        if let Some(gate) = gate {
            gate.0.notify_one();
            gate.1.acquire().await.map_err(|_| Failure::internal("commit.gate", "Test gate closed."))?.forget();
        }
        Ok(())
    }

    /// One file's diff against `HEAD` in the thread's workspace.
    pub(crate) async fn workspace_diff(&self, thread: &str, path: &str) -> Result<ui::FileDiff> {
        let summary = self.core.thread(&ThreadId::new(thread))?;
        if summary.project_id.is_none() {
            return Err(Failure::input("not_git", "This workspace is not a Git repository."));
        }
        workspace::diff(&self.host, &summary.workspace.path, path).await
    }

    /// Records one user decision about a thread and returns the thread
    /// after it. Archiving and Mark done reply once the decision is durable;
    /// the agent is stopped and drained afterwards, as `stop()` does.
    pub(crate) async fn decide_thread(
        self: &Arc<Self>,
        thread: &str,
        event: DecidedEvent,
    ) -> Result<ui::ThreadSummary> {
        let archive = matches!(event, DecidedEvent::ThreadArchived);
        if !archive && !matches!(event, DecidedEvent::ThreadSettled { .. }) {
            // Core work on the blocking pool, under the action lock (§4).
            let sup = {
                let runtime = self.clone();
                let thread = thread.to_owned();
                tokio::task::spawn_blocking(move || runtime.thread_supervisor(&thread))
                    .await.map_err(|_| Failure::internal("thread.decide", "Thread decision worker failed."))??
            };
            let action = sup.action.clone().lock_owned().await;
            let runtime = self.clone();
            let thread = thread.to_owned();
            return tokio::task::spawn_blocking(move || {
                let _action = action;
                runtime.core.thread(&ThreadId::new(&thread))?;
                let renamed = matches!(event, DecidedEvent::ThreadRenamed { .. });
                // Publish manual ownership before competing with an automatic title
                // transaction, including a rename to the same text.
                let previous = if renamed { Some(std::mem::replace(&mut sup.state.lock().title_renamed, true)) } else { None };
                if let Err(error) = runtime.core.apply(Some(&ThreadId::new(&thread)), &CommandId::generate(), vec![event], Vec::new()) {
                    if let Some(previous) = previous { sup.state.lock().title_renamed = previous; }
                    return Err(error.into());
                }
                runtime.summary(&thread)
            }).await.map_err(|_| Failure::internal("thread.decide", "Thread decision worker failed."))?;
        }
        // The Stop is an ordered accepted effect, recorded with the decision:
        // commands accepted before it run first, later ones after it, and it
        // survives a restart. The reply never waits for OMP.
        self.accept_blocking(thread, move |runtime, thread, sup, running| {
            runtime.core.thread(&ThreadId::new(thread))?;
            runtime.core.task_watch_cancel_thread(thread)?;
            runtime.task_watchers.cancel_thread(thread);
            runtime.accept_effect(thread, &uuid::Uuid::now_v7().to_string(), &AcceptedEffect::PutAway { archive }, None, vec![event])?;
            runtime.wake_effects(thread, sup, running);
            runtime.summary(thread)
        }).await
    }

    /// Settles an idle thread automatically, then stops its agent. The core
    /// refuses a busy thread, so this never interrupts work. `false` when
    /// the thread got busy or settled since the caller looked.
    pub(crate) async fn settle_automatically(
        self: &Arc<Self>,
        thread: &str,
        reason: ui::SettleReason,
        observation: Option<(u64, Option<(&ui::ThreadSummary, &noli_forge::ReviewContext, u64)>)>,
    ) -> Result<bool> {
        let sup = self.thread_supervisor(thread)?;
        let _action = Self::lock_settled(&sup).await;
        let _projects = self.projects_gate.lock().await;
        if let Some((generation, context)) = observation {
            if self.reactor.observation_generation() != generation {
                self.reactor.request_fresh(thread);
                return Ok(false);
            }
            if let Some((summary, context, config)) = context
                && !self.reactor.context_current(self, summary, context, config, generation).await?
            { return Ok(false); }
        }
        if sup.state.lock().busy() { return Ok(false); }
        if !self.core.message_queue(&ThreadId::new(thread))?.items.is_empty() { return Ok(false); }
        // Historical review snapshots are never proof of a currently connected
        // actor. Hold native leases through the final settlement publication.
        let source = self.summary(thread)?;
        let mut native = Vec::new();
        let mut forge_source = None;
        if let Some(project) = source.project_id.as_deref() {
            let project = self.project(project)?;
            if project.is_git {
                let Some(branch) = crate::workspace::current_branch(&self.host, &source.workspace.path).await? else { return Ok(false); };
                let context = match self.discover_current_forge_context(Some(&project.id), &source.workspace.path, &branch).await {
                    Ok(context) => context,
                    Err(_) => return Ok(false),
                };
                let (client, actor) = match self.native_change_client(&context.target).await {
                    Ok(client) => client,
                    Err(_) => return Ok(false),
                };
                native.push((actor.repository, client));
                for change in &source.changes {
                    let key = noli_forge::ChangeKey::of(change);
                    let identity = match self.native_change_identity(thread, &key).await { Ok(identity) => identity, Err(_) => return Ok(false) };
                    if native.iter().any(|(known, _)| identity.repository_ref().as_ref() == Some(known)) { continue; }
                    let (client, actor) = match self.native_change_client(&identity).await { Ok(client) => client, Err(_) => return Ok(false) };
                    native.push((actor.repository, client));
                }
                forge_source = Some(context);
            }
        }
        let current_source = self.summary(thread)?;
        if source.project_id != current_source.project_id || source.workspace.path != current_source.workspace.path { return Ok(false); }
        let head = self.core.head()?;
        let current = self.summary(thread)?;
        let (settings, _) = self.core.settings()?;
        let now = crate::reactor::now_ms();
        if current.state != ui::ThreadState::Active || current.snoozed_until_ms.is_some_and(|t| t > now) { return Ok(false); }
        let decision = noli_forge::settle_decision(&noli_forge::SettleInput {
            now_ms: now, latest_activity_ms: self.core.latest_user_activity_ms(&ThreadId::new(thread))?,
            activity: current.activity, archived: false, settlement: &current.settlement, changes: &current.changes,
            policy: noli_forge::SettlePolicy { on_merge: settings.auto_settle_on_merge,
                on_close: settings.auto_settle_on_close, after_days: settings.auto_settle_after_days },
        });
        if decision != Some(reason) { return Ok(false); }
        for (_, client) in &native { if client.ensure_current().await.is_err() { return Ok(false); } }
        if let Some(expected) = forge_source {
            if crate::workspace::current_branch(&self.host, &source.workspace.path).await?.as_deref() != Some(expected.branch.as_str()) { return Ok(false); }
            let current = match self.discover_current_forge_context(source.project_id.as_deref(), &source.workspace.path, &expected.branch).await {
                Ok(current) => current,
                Err(_) => return Ok(false),
            };
            if current.target != expected.target || current.head != expected.head || current.branch != expected.branch
                || current.target_branch != expected.target_branch || current.publish_remote != expected.publish_remote
                || current.candidates != expected.candidates { return Ok(false); }
            for change in &source.changes {
                let identity = match self.native_change_identity(thread, &noli_forge::ChangeKey::of(change)).await {
                    Ok(identity) => identity,
                    Err(_) => return Ok(false),
                };
                if !native.iter().any(|(repository, _)| identity.repository_ref().as_ref() == Some(repository)) { return Ok(false); }
            }
        }
        match self.core.apply_at_head(
            Some(&ThreadId::new(thread)),
            &CommandId::generate(),
            vec![DecidedEvent::ThreadSettled { reason }],
            Vec::new(),
            Some(head),
        ) {
            Ok(_) => {}
            Err(noli_core::CoreError::Conflict { code, .. }) => {
                tracing::debug!(thread_id = %thread, code, "automatic settle skipped");
                return Ok(false);
            }
            Err(e) => return Err(e.into()),
        }
        self.core.task_watch_cancel_thread(thread)?;
        self.task_watchers.cancel_thread(thread);
        drop(_projects);
        if sup.state.lock().live.process == ui::ProcessState::Live {
            self.queue_action(thread, &sup, Operation::Stop, true, Vec::new())
                .await?;
        }
        Ok(true)
    }

    /// Commits the tombstone, then stops the agent in the background; the
    /// returned task finishes once nothing runs for the thread. Late exit
    /// frames of a deleted thread are dropped (`consume_recoverable`). If the
    /// server stops before the caller's cleanup, the storage sweep removes
    /// the tombstoned worktree.
    pub(crate) async fn delete_thread(self: &Arc<Self>, thread: &str) -> Result<tokio::task::JoinHandle<()>> {
        // The tombstone commits under the acceptance lock, on the blocking
        // pool and with preempting reads, so Stop never waits behind it.
        let sup = self.accept_blocking(thread, |runtime, thread, sup, _running| {
            let id = ThreadId::new(thread);
            runtime.core.thread(&id)?;
            runtime.core.task_watch_cancel_thread(thread)?;
            runtime.task_watchers.cancel_thread(thread);
            sup.state.lock().input_epoch += 1;
            runtime.core.apply(
                Some(&id),
                &CommandId::generate(),
                vec![DecidedEvent::ThreadDeleted],
                Vec::new(),
            )?;
            Ok(sup.clone())
        }).await?;
        let runtime = self.clone();
        let thread = thread.to_owned();
        Ok(tokio::spawn(async move {
            // A cold launch is cancelled (its child is killed on drop); one
            // that published first is stopped below. Launch refuses a
            // deleted thread, so none can follow.
            sup.launch_cancel.lock().cancel();
            let _action = sup.action.lock().await;
            if matches!(sup.state.lock().live.process, ui::ProcessState::Starting | ui::ProcessState::Live) {
                // A deleted thread cannot journal the operation; stop directly.
                match sup.agent.execute(Operation::Stop).await {
                    Ok(_) => {}
                    Err(p::AgentError::Conflict { message }) if message == "not_running" => {}
                    Err(error) => tracing::warn!(thread_id = %thread, error = %error, "deleted thread's agent did not stop cleanly"),
                }
                Self::clear_ended(&mut sup.state.lock(), false);
            }
            sup.child_cancel.cancel();
            sup.child_latest.lock().clear();
            sup.child_partial.lock().clear();
            sup.child_rejections.lock().clear();
            runtime.release(&thread);
            runtime.request_storage_cleanup();
        }))
    }

    /// The in-memory half of a process exit: nothing live remains. Returns
    /// why a failed process ended (the agent's last reported error).
    fn clear_ended(s: &mut Session, failed: bool) -> Option<String> {
        s.running = false;
        s.directive_turn = None;
        s.maintenance = false;
        s.pending_settlement = false;
        s.admission_unknown = false;
        s.uncertain_turns.clear();
        s.started_turn = None;
        s.starting = false;
        s.failed = failed;
        s.pending_switch = None;
        s.advisor_messages.clear();
        s.live.process = if failed {
            ui::ProcessState::Failed
        } else {
            ui::ProcessState::Exited
        };
        let detail = if failed { s.last_error.take().map(|(message, _)| message) } else { None };
        s.live.process_detail = detail.clone();
        s.live.capabilities.clear();
        s.live.queue = ui::QueueView::default();
        s.live.running_tools.clear();
        s.live.work = None;
        if let Some(controls) = s.live.agent_controls.as_mut() {
            for row in &mut controls.agents {
                row.live = false;
                row.streaming = false;
                if row.state != p::ChildState::Terminated {
                    row.state = p::ChildState::Unknown;
                }
            }
            for capability in controls.capabilities.values_mut() {
                capability.available = false;
                capability.reason = Some(p::BridgeReason::NotReady);
                capability.detail = "Root process is not running; refresh to resume".into();
            }
        }
        for row in &mut s.live.subagents {
            row.live = false;
            row.streaming = false;
            if row.state != p::ChildState::Terminated {
                row.state = p::ChildState::Unknown;
            }
        }
        // Keep the model and context for display, but the agent is no
        // longer doing anything.
        if let Some(session) = s.live.session.as_mut() {
            session.activity = ui::SessionActivity::Idle;
        }
        detail
    }

    fn process_ended(&self, thread: &str, sup: &Supervisor, failed: bool) -> Result<()> {
        let expected = {
            let mut state = sup.state.lock();
            std::mem::take(&mut state.stopping)
        };
        if !expected { self.hold_message_queue(thread, ui::QueueHold::Failed)?; }
        if failed {
            let mut observation = self.diagnostics.event(ui::DiagnosticsSubsystem::Native, ui::DiagnosticsLayer::Runtime,
                ui::DiagnosticsOperation::AgentDispatch, ui::DiagnosticsOutcome::Failed);
            observation.thread_id = Some(self.diagnostics.token(thread));
            observation.binding_id = sup.state.lock().binding.as_ref().map(|id| self.diagnostics.token(id.as_str()));
            observation.error_class = Some(ui::ErrorClass::Agent);
            self.record_diagnostic(observation);
        }
        let (binding, generation, detail, session) = {
            let mut s = sup.state.lock();
            let detail = Self::clear_ended(&mut s, failed);
            let session = s.live.session.clone();
            (s.binding.clone(), s.generation, detail, session)
        };
        let id = ThreadId::new(thread);
        let mut events = Vec::new();
        if let Some(binding_id) = binding {
            events.push(DecidedEvent::InputExpired {
                binding_id,
                generation: Some(generation),
            });
        }
        let turns = self.core.open_turns(&id)?;
        if !turns.is_empty() {
            events.extend(
                turns
                    .into_iter()
                    .map(|turn_id| DecidedEvent::TurnOutcomeUnknown { turn_id }),
            );
            events.push(DecidedEvent::AttentionRaised {
                reason: AttentionReason::TurnInterrupted,
                operation_id: None,
                detail: None,
            });
        }
        if failed {
            events.push(DecidedEvent::AttentionRaised {
                reason: AttentionReason::ProcessFailed,
                operation_id: None,
                detail: detail.clone(),
            });
        }
        self.core.decide(&id, &events)?;
        self.release(thread);
        self.emit_live(
            thread,
            ui::LiveEvent::Process {
                state: if failed {
                    ui::ProcessState::Failed
                } else {
                    ui::ProcessState::Exited
                },
                detail,
            },
        );
        if let Some(session) = session {
            self.emit_live(thread, ui::LiveEvent::Session { session });
        }
        self.emit_live(
            thread,
            ui::LiveEvent::Capabilities {
                available: Vec::new(),
            },
        );
        self.emit_live(
            thread,
            ui::LiveEvent::Queue {
                queue: ui::QueueView::default(),
            },
        );
        self.publish_roster(thread, sup, |live| {
            let event = match &live.agent_controls {
                Some(controls) => ui::LiveEvent::AgentControls { controls: controls.clone() },
                None => ui::LiveEvent::Subagents { agents: live.subagents.clone() },
            };
            (Some(event), ())
        });
        self.refresh_activity(thread, sup)?;
        sup.ended.send_replace(generation);
        sup.ownership_changed();
        Ok(())
    }

    /// The event stream reached a branch's `binding.created`: what follows
    /// belongs to the branch binding the runtime committed for `session`.
    /// Everything the old binding had live (inputs, queues, children,
    /// tools) can no longer be acted on.
    fn switch_binding(
        &self,
        thread: &str,
        sup: &Supervisor,
        session: &p::NativeSessionId,
    ) -> Result<()> {
        let old = {
            let mut s = sup.state.lock();
            let pending = s.pending_switch.take();
            let Some((_, binding)) = pending.filter(|(pending, _)| pending == session) else {
                // A switch nobody asked for (or whose outcome the runtime
                // gave up on): the process no longer serves any binding of
                // this thread, so nothing it reports is recorded.
                tracing::warn!(thread_id = %thread, %session, "agent switched sessions unasked");
                s.binding = None;
                sup.ownership_changed();
                s.live.subagents.clear();
                s.live.agent_controls = None;
                drop(s);
                sup.child_partial.lock().clear();
                self.refresh_activity(thread, sup)?;
                return Ok(());
            };
            let old = s.binding.replace(binding);
            sup.ownership_changed();
            sup.child_latest.lock().clear();
            sup.child_partial.lock().clear();
            sup.child_rejections.lock().clear();
            s.running = false;
            s.directive_turn = None;
            s.started_turn = None;
            s.live.queue = ui::QueueView::default();
            s.live.running_tools.clear();
            s.live.subagents.clear();
            s.live.agent_controls = None;
            s.live.statuses.clear();
            s.live.widgets.clear();
            old
        };
        let id = ThreadId::new(thread);
        if let Some(binding_id) = old {
            let mut events = vec![DecidedEvent::InputExpired {
                binding_id,
                generation: None,
            }];
            events.extend(
                self.core
                    .open_turns(&id)?
                    .into_iter()
                    .map(|turn_id| DecidedEvent::TurnOutcomeUnknown { turn_id }),
            );
            self.core.decide(&id, &events)?;
        }
        self.release(thread);
        self.emit_live(
            thread,
            ui::LiveEvent::Queue {
                queue: ui::QueueView::default(),
            },
        );
        // Whatever the new session reported since the roster was cleared.
        self.publish_roster(thread, sup, |live| (Some(ui::LiveEvent::Subagents { agents: live.subagents.clone() }), ()));
        self.refresh_activity(thread, sup)?;
        sup.switched.notify_one();
        Ok(())
    }

    fn respond_to_advisor(
        self: &Arc<Self>,
        thread: &str,
        sup: &Supervisor,
        message: p::NativeMessageId,
        text: String,
    ) -> Result<()> {
        let (generation, binding, epoch) = {
            let mut state = sup.state.lock();
            if !state.advisor_messages.insert(message)
                || text.trim().is_empty()
                || state.live.process != ui::ProcessState::Live
                || !self.core.settings()?.0.auto_respond_to_advisor
            {
                return Ok(());
            }
            (state.generation, state.binding.clone(), state.input_epoch)
        };
        let runtime = Arc::clone(self);
        let sup = self.supervisor(thread);
        let thread = thread.to_owned();
        tokio::spawn(async move {
            let result = async {
                let _action = Runtime::lock_settled(&sup).await;
                let eligible = || -> Result<bool> {
                    let summary = runtime.core.thread(&ThreadId::new(&thread))?;
                    let state = sup.state.lock();
                    Ok(runtime.core.settings()?.0.auto_respond_to_advisor
                        && summary.state != ui::ThreadState::Archived
                        && !summary.settlement.settled
                        && summary.snoozed_until_ms.is_none()
                        && state.generation == generation
                        && state.binding == binding
                        && state.input_epoch == epoch
                        && state.live.process == ui::ProcessState::Live
                        && !state.starting
                        && !state.branching
                        && !state.maintenance
                        && !state.committing
                        && !state.failed
                        && !state.admission_uncertain()
                        && state.cancelling == 0
                        && !runtime.core.has_live_inputs(&ThreadId::new(&thread))?)
                };
                if !eligible()? { return Ok(()); }
                // Native advice can itself wake the agent. Reconcile before
                // choosing a non-interrupting follow-up versus an idle prompt.
                runtime.synchronize(&thread, &sup).await?;
                if !eligible()? { return Ok(()); }
                let delivery = {
                    let state = sup.state.lock();
                    if state.running || state.live.session.as_ref().is_some_and(|session| {
                        session.activity != ui::SessionActivity::Idle
                    }) {
                        ui::PromptDelivery::FollowUp
                    } else {
                        ui::PromptDelivery::Prompt
                    }
                };
                runtime.send_locked(&thread, &sup,
                    format!("Review the following new advisor feedback against the current task and evidence. Address valid findings, verify any changes, and respond with what you changed or why you disagree. Do not repeat completed actions or expand the user's requested scope.\n\nAdvisor feedback:\n{text}"),
                    Some(String::new()), Vec::new(), delivery, true, None, None, None, None).await?;
                Ok::<(), Failure>(())
            }.await;
            if let Err(error) = result {
                runtime.emit_live(&thread, ui::LiveEvent::Notice {
                    level: ui::NoticeLevel::Warning,
                    message: format!("Automatic advisor response was not accepted: {error}"),
                    source: None,
                });
            }
        });
        Ok(())
    }

    #[cfg(test)]
    fn consume(self: &Arc<Self>, thread: &str, sup: &Supervisor, event: AgentEvent) -> Result<()> {
        self.consume_recoverable(thread, sup, &mut Some(event))
    }

    /// Keep an uncommitted event in place for ordered retry; take it before
    /// downstream side effects so their failures cannot replay a saved event.
    fn consume_recoverable(
        self: &Arc<Self>, thread: &str, sup: &Supervisor, pending: &mut Option<AgentEvent>,
    ) -> Result<()> {
        let Some(event) = pending.as_ref() else { return Ok(()); };
        let handled = (|| -> Result<bool> {
            // Late frames cannot mutate a deleted thread or restart its binding.
            if self.core.thread_deleted(&ThreadId::new(thread))? { return Ok(true); }
            if self.consume_thread_control(thread, sup, event)? { return Ok(true); }
            if let AgentEvent::BindingCreated { session, .. } = event {
                self.observe_thread_finish(thread, sup, event)?;
                self.switch_binding(thread, sup, session)?;
                return Ok(true);
            }
            if event.is_durable() {
                let (binding, generation) = {
                    let s = sup.state.lock();
                    (s.binding.clone(), s.generation)
                };
                if let Some(binding_id) = binding {
                    self.core.record_observed(&ThreadId::new(thread), &[ObservedEvent {
                        binding_id, generation: Some(generation), event: event.clone(),
                    }])?;
                }
            }
            Ok(false)
        })()?;
        let Some(event) = pending.take() else { return Ok(()); };
        if handled { return Ok(()); }
        self.observe_thread_finish(thread, sup, &event)?;
        self.consume_saved(thread, sup, event)
    }

    fn consume_saved(self: &Arc<Self>, thread: &str, sup: &Supervisor, event: AgentEvent) -> Result<()> {
        // Saved native evidence (a turn event or a history entry) may show a
        // turn whose receipt was lost. Its fence is released only after this
        // event's own transition applies, so a late TurnStarted marks the turn
        // running before ownership or quiescence is reconsidered.
        let evidence = matches!(&event, AgentEvent::TurnStarted { .. } | AgentEvent::TurnEnded { .. } | AgentEvent::HistoryAppended { .. });
        let publication_changed = matches!(&event, AgentEvent::TurnStarted { .. } | AgentEvent::TurnEnded { .. }
            | AgentEvent::InputRequested { .. } | AgentEvent::InputResolved { .. } | AgentEvent::InputCancelled { .. });
        // Output changes neither activity predicates nor quiescence. Keep its
        // live/progress delivery, but do not re-read Core or scan deferred work
        // for every token or replacement tool-output buffer.
        let output_only = matches!(&event, AgentEvent::MessageStarted { .. } | AgentEvent::MessageDelta { .. }
            | AgentEvent::MessageCompleted { .. } | AgentEvent::ToolUpdated { .. });
        // Real progress (not status polls) dates the "possibly stuck" check.
        if matches!(
            event,
            AgentEvent::TurnStarted { .. }
                | AgentEvent::TurnEnded { .. }
                | AgentEvent::HistoryAppended { .. }
                | AgentEvent::MessageStarted { .. }
                | AgentEvent::MessageDelta { .. }
                | AgentEvent::ToolStarted { .. }
                | AgentEvent::ToolUpdated { .. }
                | AgentEvent::ToolCompleted { .. }
        ) {
            let progress = {
                let mut state = sup.state.lock();
                state.live.progress_ms = Some(crate::reactor::now_ms());
                if state.progress_dirty.is_none() {
                    state.progress_dirty = Some(tokio::time::Instant::now());
                    sup.progress.notify_one();
                }
                (matches!(event, AgentEvent::TurnEnded { .. }) || !state.progress_published)
                    .then(|| state.work_event())
            };
            if let Some(progress) = progress {
                self.emit_live(thread, progress);
            }
        }
        match event {
            AgentEvent::AdvisorMessage { message, text } => {
                self.respond_to_advisor(thread, sup, message, text)?;
            }
            AgentEvent::Synchronized { token } => {
                sup.synchronized.send_replace(token);
            }
            AgentEvent::TurnStarted { turn } => {
                let mut s = sup.state.lock();
                s.running = true;
                s.started_turn = turn.map(|turn| turn.to_string());
            }
            AgentEvent::TurnEnded { end, .. } => {
                if end != p::TurnEnd::Completed { self.hold_message_queue(thread, ui::QueueHold::Failed)?; }
                let mut observation = self.diagnostics.event(ui::DiagnosticsSubsystem::Native, ui::DiagnosticsLayer::Runtime,
                    ui::DiagnosticsOperation::AgentTurnEnd, match end {
                        p::TurnEnd::Completed => ui::DiagnosticsOutcome::Succeeded,
                        p::TurnEnd::Interrupted => ui::DiagnosticsOutcome::Interrupted,
                        p::TurnEnd::Failed => ui::DiagnosticsOutcome::Failed,
                    });
                observation.thread_id = Some(self.diagnostics.token(thread));
                observation.binding_id = sup.state.lock().binding.as_ref().map(|id| self.diagnostics.token(id.as_str()));
                observation.error_class = (end == p::TurnEnd::Failed).then_some(ui::ErrorClass::Agent);
                self.record_diagnostic(observation);
                let mut s = sup.state.lock();
                s.running = false;
                s.directive_turn = None;
                s.started_turn = None;
                if let Some(session) = &mut s.live.session {
                    session.activity = ui::SessionActivity::Idle;
                }
                s.failed = end == p::TurnEnd::Failed;
                if end != p::TurnEnd::Completed {
                    s.input_epoch += 1;
                }
                drop(s);
                self.release(thread);
                self.reactor.request_fresh(thread);
                self.wake_thread_open_initials();
            }
            AgentEvent::SessionSettlement { settled } => {
                sup.state.lock().pending_settlement = !settled;
                if settled {
                    self.release(thread);
                    self.reactor.request_fresh(thread);
                }
                if settled { self.wake_thread_open_initials(); }
            }
            AgentEvent::SessionStatus { status } => {
                if matches!(status, p::SessionStatus::Stopped | p::SessionStatus::Failed) {
                    return self.process_ended(thread, sup, status == p::SessionStatus::Failed);
                }
                let session = {
                    let mut s = sup.state.lock();
                    let info = s.live.session.get_or_insert(ui::SessionInfo {
                        activity: ui::SessionActivity::Idle,
                        session_name: None,
                        model: None,
                        thinking: None,
                        context: None,
                        tokens_per_second: None,
                        native_settlement: None,
                        todo_phases: Vec::new(),
                        goal: None,
                    });
                    info.activity = session_activity(status);
                    info.clone()
                };
                self.emit_live(thread, ui::LiveEvent::Session { session });
                self.release(thread);
            }
            AgentEvent::SessionState { state } => {
                let session = ui::SessionInfo {
                    session_name: state.session_name,
                    tokens_per_second: state.tokens_per_second,
                    native_settlement: state.native_settlement,
                    todo_phases: state.todo_phases,
                    goal: state.goal,
                    activity: session_activity(state.status),
                    model: state.model.map(|m| ui::ModelLabel {
                        id: m.id,
                        name: m.name,
                    }),
                    thinking: state.thinking,
                    context: state.context.map(|c| ui::ContextInfo {
                        tokens: c.tokens,
                        window: c.window,
                        percent: c.percent,
                    }),
                };
                let queue = ui::QueueView {
                    steering: state.queue.steering,
                    follow_up: state.queue.follow_up,
                };
                {
                    let mut s = sup.state.lock();
                    s.live.session = Some(session.clone());
                    s.live.queue = queue.clone();
                    if let Some(settlement) = &session.native_settlement {
                        s.pending_settlement = !settlement.settled;
                    }
                }
                self.emit_live(thread, ui::LiveEvent::Session { session });
                self.emit_live(thread, ui::LiveEvent::Queue { queue });
                self.release(thread);
            }
            AgentEvent::MessageStarted { message, role } => self.emit_live(
                thread,
                ui::LiveEvent::StreamStarted {
                    message_id: message.0,
                    role: match role {
                        p::MessageRole::User => ui::StreamRole::User,
                        p::MessageRole::Assistant => ui::StreamRole::Assistant,
                        p::MessageRole::ToolResult => ui::StreamRole::ToolResult,
                        p::MessageRole::Other => ui::StreamRole::Other,
                    },
                },
            ),
            AgentEvent::MessageDelta {
                message,
                block,
                kind,
                text,
            } => self.emit_live(
                thread,
                ui::LiveEvent::StreamDelta {
                    message_id: message.0,
                    block,
                    kind: match kind {
                        p::DeltaKind::Text => ui::StreamKind::Text,
                        p::DeltaKind::Thinking => ui::StreamKind::Thinking,
                        p::DeltaKind::ToolArguments => ui::StreamKind::ToolArguments,
                    },
                    text,
                },
            ),
            AgentEvent::MessageCompleted { message } => self.emit_live(
                thread,
                ui::LiveEvent::StreamEnded {
                    message_id: message.0,
                },
            ),
            AgentEvent::ToolStarted {
                call,
                name,
                arguments,
                intent,
            } => {
                let tool = ui::RunningTool {
                    call_id: call.0,
                    name,
                    arguments,
                    intent,
                    output: String::new(),
                };
                {
                    let mut s = sup.state.lock();
                    s.live.running_tools.retain(|t| t.call_id != tool.call_id);
                    s.live.running_tools.push(tool.clone());
                }
                self.emit_live(thread, ui::LiveEvent::ToolStarted { tool });
            }
            AgentEvent::ToolUpdated { call, output } => {
                if let Some(tool) = sup
                    .state
                    .lock()
                    .live
                    .running_tools
                    .iter_mut()
                    .find(|t| t.call_id == call.as_str())
                {
                    tool.output = output.clone();
                }
                self.emit_live(
                    thread,
                    ui::LiveEvent::ToolOutput {
                        call_id: call.0,
                        output,
                    },
                );
            }
            AgentEvent::ToolCompleted { call, is_error, interruption } => {
                sup.state
                    .lock()
                    .live
                    .running_tools
                    .retain(|t| t.call_id != call.as_str());
                self.emit_live(
                    thread,
                    ui::LiveEvent::ToolEnded {
                        call_id: call.0,
                        is_error,
                        interruption: interruption.map(|value| match value {
                            p::ToolInterruption::NotStarted => ui::ToolInterruption::NotStarted,
                            p::ToolInterruption::Started => ui::ToolInterruption::Started,
                        }),
                    },
                );
            }
            AgentEvent::QueueUpdated {
                steering,
                follow_up,
            } => {
                let queue = ui::QueueView {
                    steering,
                    follow_up,
                };
                sup.state.lock().live.queue = queue.clone();
                self.emit_live(thread, ui::LiveEvent::Queue { queue });
            }
            AgentEvent::CapabilitiesChanged { capabilities } => {
                let available = capabilities_ui(&capabilities);
                sup.state.lock().live.capabilities = available.clone();
                self.emit_live(thread, ui::LiveEvent::Capabilities { available });
            }
            AgentEvent::Notice { level, message, source } => {
                {
                    let mut state = sup.state.lock();
                    let clears_source = source.is_some() && (message.is_empty() || level != p::NoticeLevel::Error);
                    if clears_source {
                        if state.last_error.as_ref().is_some_and(|(_, owner)| owner.as_ref() == source.as_ref()) {
                            state.last_error = None;
                        }
                    } else if level == p::NoticeLevel::Error {
                        state.last_error = Some((message.clone(), source.clone()));
                    }
                }
                self.emit_live(
                    thread,
                    ui::LiveEvent::Notice {
                        level: match level {
                            p::NoticeLevel::Info => ui::NoticeLevel::Info,
                            p::NoticeLevel::Warning => ui::NoticeLevel::Warning,
                            p::NoticeLevel::Error => ui::NoticeLevel::Error,
                        },
                        message,
                        source,
                    },
                );
            }
            AgentEvent::Ext { ext } => self.extension(thread, sup, ext),
            _ => {}
        }
        if output_only { return Ok(()); }
        if evidence && self.resolve_uncertain_turns(thread, sup)? {
            // `release` keeps the checkout while the applied state is busy.
            self.release(thread);
        }
        let activity_changed = self.refresh_activity(thread, sup)?;
        self.wake_thread_finish(thread);
        self.wake_deferred_forge_writes();
        // Late native settlement/work observations can change the rendered
        // progress after TurnEnded's publication has drained. Refresh releases
        // the state lock before enqueueing through the existing native owner.
        // Unchanged snapshots and child-count-only changes enqueue nothing;
        // lifecycle events that also change activity still enqueue only once.
        if publication_changed || activity_changed { self.task_progress_changed(thread)?; }
        Ok(())
    }

    fn extension(&self, thread: &str, sup: &Supervisor, ext: p::ExtEvent) {
        let event = match ext {
            p::ExtEvent::OmpStatus { key, text } => {
                let mut s = sup.state.lock();
                s.live.statuses.retain(|v| v.key != key);
                if let Some(text) = &text {
                    s.live.statuses.push(ui::StatusChip {
                        key: key.clone(),
                        text: text.clone(),
                    });
                }
                ui::LiveEvent::Status { key, text }
            }
            p::ExtEvent::OmpWidget { key, lines } => {
                let mut s = sup.state.lock();
                s.live.widgets.retain(|v| v.key != key);
                if let Some(lines) = &lines {
                    s.live.widgets.push(ui::Widget {
                        key: key.clone(),
                        lines: lines.clone(),
                    });
                }
                ui::LiveEvent::Widget { key, lines }
            }
            p::ExtEvent::OmpAgentControls { controls } => {
                self.publish_roster(thread, sup, |live| (child_history::observe_controls(live, &controls), ()));
                child_history::retain_child_partials(sup, &controls.agents);
                sup.children_changed.notify_one();
                self.release(thread);
                return;
            }
            p::ExtEvent::OmpWork { work } => {
                let mut s = sup.state.lock();
                // Not progress: a snapshot only explains what is pending.
                s.live.work = work;
                let event = s.work_event();
                drop(s);
                self.release(thread);
                event
            }
            p::ExtEvent::OmpSubagents { agents } => {
                let roster = self.publish_roster(thread, sup, |live| {
                    let change = child_history::observe_progress(live, agents);
                    let roster = change.membership.then(|| live.subagents.clone());
                    // Only the changed rows: the native event repeats every
                    // child it has seen, which made each tick cost the roster.
                    let changed = !change.agents.is_empty() || !change.removed.is_empty();
                    (changed.then(|| ui::LiveEvent::SubagentsChanged { agents: change.agents, removed: change.removed }), roster)
                });
                if let Some(roster) = roster {
                    child_history::retain_child_partials(sup, &roster);
                }
                sup.children_changed.notify_one();
                return;
            }
            // A run OMP started itself (not a continuation of a paused run)
            // received no user directive. `observe_thread_finish` reads run ends.
            p::ExtEvent::OmpRunStarted { continues } => {
                let mut s = sup.state.lock();
                if !continues && !s.running { s.directive_turn = None; }
                return;
            }
            p::ExtEvent::OmpRunEnded { .. } => return,
            p::ExtEvent::OmpOpenUrl {
                url,
                launch_url,
                instructions,
            } => ui::LiveEvent::OpenUrl {
                url,
                launch_url,
                instructions,
            },
            p::ExtEvent::OmpEditorText { text } => ui::LiveEvent::EditorText { text },
            p::ExtEvent::OmpCompaction { phase, error } => ui::LiveEvent::Compaction {
                active: phase == p::CompactionPhase::Started,
                error,
            },
            p::ExtEvent::OmpRetry {
                attempt,
                max_attempts,
                error,
            } => ui::LiveEvent::Retry {
                attempt,
                max_attempts,
                error,
            },
            p::ExtEvent::OmpCommandsChanged => ui::LiveEvent::CommandsChanged,
            p::ExtEvent::OmpUnrecognized { frame_type } => ui::LiveEvent::Notice {
                level: ui::NoticeLevel::Warning,
                message: format!("Unrecognized OMP event: {frame_type}"),
                source: None,
            },
        };
        self.emit_live(thread, event);
    }
}

#[path = "thread_finish.rs"]
mod thread_finish;
#[path = "thread_open.rs"]
mod thread_open;

#[cfg(test)]
#[path = "runtime_safety_tests.rs"]
mod safety_tests;
#[cfg(test)]
#[path = "context_reference_smoke_tests.rs"]
mod context_reference_smoke_tests;
#[cfg(test)]
#[path = "settlement_smoke_tests.rs"]
pub(crate) mod settlement_smoke_tests;

fn approval(mode: ui::ApprovalMode) -> p::ApprovalPolicy {
    match mode {
        ui::ApprovalMode::AgentDefault => p::ApprovalPolicy::AgentDefault,
        ui::ApprovalMode::AlwaysAsk => p::ApprovalPolicy::AlwaysAsk,
        ui::ApprovalMode::WritesOnly => p::ApprovalPolicy::WritesOnly,
        ui::ApprovalMode::Never => p::ApprovalPolicy::Never,
    }
}
fn session_activity(status: p::SessionStatus) -> ui::SessionActivity {
    match status {
        p::SessionStatus::Starting => ui::SessionActivity::Starting,
        p::SessionStatus::Idle => ui::SessionActivity::Idle,
        p::SessionStatus::Running => ui::SessionActivity::Running,
        p::SessionStatus::Compacting => ui::SessionActivity::Compacting,
        p::SessionStatus::Retrying => ui::SessionActivity::Retrying,
        p::SessionStatus::Stopped => ui::SessionActivity::Stopped,
        p::SessionStatus::Failed => ui::SessionActivity::Failed,
    }
}
fn capabilities_ui(capabilities: &p::Capabilities) -> Vec<ui::ThreadCapability> {
    capabilities
        .0
        .iter()
        .filter_map(|(c, state)| {
            if !state.is_available() {
                return None;
            }
            Some(match c {
                p::Capability::Interrupt => ui::ThreadCapability::Interrupt,
                p::Capability::Steer => ui::ThreadCapability::Steer,
                p::Capability::FollowUp => ui::ThreadCapability::FollowUp,
                p::Capability::AnswerInput => ui::ThreadCapability::AnswerInput,
                p::Capability::ModelSwitch => ui::ThreadCapability::ModelSwitch,
                p::Capability::ThinkingLevels => ui::ThreadCapability::ThinkingLevels,
                p::Capability::Compact => ui::ThreadCapability::Compact,
                p::Capability::Handoff => ui::ThreadCapability::Handoff,
                p::Capability::SlashCommands => ui::ThreadCapability::SlashCommands,
                p::Capability::Subagents => ui::ThreadCapability::Subagents,
                p::Capability::BranchFrom => ui::ThreadCapability::Branch,
                p::Capability::NativeControl => ui::ThreadCapability::NativeControl,
                p::Capability::Resume | p::Capability::ReadHistory => {
                    return None;
                }
            })
        })
        .collect()
}

#[cfg(test)]
mod effort_controls_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use noli_adapter_fake::FakeAgent;
    use noli_gateway::{AccountStore, Channel, Effort, ModelPattern, ModelRule, ProviderFamily, RoutingPolicy};
    use noli_gateway::policy::{ModelRef, RoleName, RoleRoute};
    use noli_gateway::translate::effort::{EffortEncoding, EffortMapping};
    use super::effort_catalog_fixture as fixture;

    fn settings(model: Option<&str>, thinking: Option<&str>) -> ui::ThreadSettings {
        ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: model.map(str::to_owned),
        thinking: thinking.map(str::to_owned), profile: None, }
    }

    fn runtime() -> (tempfile::TempDir, Arc<Runtime>, Arc<FakeAgent>) {
        let dir = tempfile::tempdir().unwrap();
        let core = Arc::new(Core::open(&dir.path().join("noli.db")).unwrap());
        let agent = Arc::new(FakeAgent::new());
        let mut capabilities = FakeAgent::default_capabilities();
        for capability in [p::Capability::SlashCommands, p::Capability::ThinkingLevels] {
            capabilities.set(capability, p::CapabilityState::Available { detail: "effort fixture".into() });
        }
        agent.set_capabilities(capabilities);
        let factory_agent = agent.clone();
        let runtime = Runtime::with_factory(core, RuntimeConfig {
            identity: ServerIdentity { server_id: "effort-controls".into(), server_version: "test".into(), started_ms: 0 },
            data_dir: dir.path().to_owned(), host: Host::local(),
            launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()), omp_path: None,
            secrets: Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json"))),
            live: Arc::new(|_, _| {}),
        }, Arc::new(move |_| factory_agent.clone())).unwrap();
        let row = fixture::account("account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
        let store = runtime.gateway.store().unwrap();
        store.upsert(row.clone()).unwrap();
        let mut reasoning = fixture::model("reasoning");
        let caps = reasoning.capabilities.as_mut().unwrap();
        caps.reasoning = true;
        caps.efforts = vec![Effort::None, Effort::Low, Effort::High];
        caps.effort_mapping = Some(EffortMapping {
            levels: [(Effort::None, EffortEncoding::Disabled), (Effort::Low, EffortEncoding::Level(Effort::Low)),
                (Effort::High, EffortEncoding::Level(Effort::High))].into(), budget_range: None,
        });
        store.save_catalog_snapshot(&row.id, crate::reactor::now_ms(), Some(vec![reasoning, fixture::model("plain")])).unwrap();
        let mut policy = RoutingPolicy::default();
        policy.default_effort = "high".into();
        policy.roles.insert(RoleName::new("default"), RoleRoute {
            primary: ModelRef::new("reasoning"), effort: None, fallbacks: vec![],
        });
        store.set_policy(store.policy().unwrap().revision, policy).unwrap();
        (dir, runtime, agent)
    }

    #[tokio::test]
    async fn new_chat_main_defaults_and_model_switch_normalize_effort_after_acceptance() {
        let (_dir, runtime, _) = runtime();
        let thread = runtime.create_thread(None, None, false, None, settings(None, None)).await.unwrap();
        assert_eq!(thread.settings.thinking.as_deref(), Some("high"));
        runtime.set_session(&thread.id, Some(Some("noli-anthropic/plain".into())), None, None, None).await.unwrap();
        runtime.wait_accepted_effects(&thread.id).await.unwrap();
        let saved = runtime.summary(&thread.id).unwrap().settings;
        assert_eq!(saved.model.as_deref(), Some("noli-anthropic/plain"));
        assert_eq!(saved.thinking.as_deref(), Some("auto"));
        runtime.set_session(&thread.id, Some(Some("noli-anthropic/reasoning".into())), None, None, None).await.unwrap();
        runtime.wait_accepted_effects(&thread.id).await.unwrap();
        assert_eq!(runtime.summary(&thread.id).unwrap().settings.thinking.as_deref(), Some("auto"));
        runtime.set_session(&thread.id, None, Some("off".into()), None, None).await.unwrap();
        runtime.wait_accepted_effects(&thread.id).await.unwrap();
        assert_eq!(runtime.summary(&thread.id).unwrap().settings.thinking.as_deref(), Some("off"));
        let explicit_auto = runtime.create_thread(None, None, false, None, settings(None, Some("auto"))).await.unwrap();
        assert_eq!(explicit_auto.settings.thinking.as_deref(), Some("auto"));
        let store = runtime.gateway.store().unwrap();
        let mut policy = store.policy().unwrap();
        policy.policy.default_effort = "none".into();
        store.set_policy(policy.revision, policy.policy).unwrap();
        let no_reasoning = runtime.create_thread(None, None, false, None, settings(Some("noli-anthropic/plain"), None)).await.unwrap();
        assert_eq!(no_reasoning.settings.thinking.as_deref(), Some("off"));
        let off = runtime.create_thread(None, None, false, None, settings(None, None)).await.unwrap();
        assert_eq!(off.settings.thinking.as_deref(), Some("off"));
    }

    #[tokio::test]
    async fn legacy_null_effort_ignores_omp_per_model_default_and_disabled_global_uses_auto() {
        let (_dir, runtime, agent) = runtime();
        let mut global = runtime.core.settings().unwrap().0;
        global.omp.model_thinking.insert("noli-anthropic/reasoning".into(), "low".into());
        runtime.core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings: global }], vec![]).unwrap();
        let thread = runtime.create_thread(None, None, false, None,
            settings(Some("noli-anthropic/reasoning"), None)).await.unwrap();
        let id = ThreadId::new(&thread.id);
        let mut legacy_settings = thread.settings;
        legacy_settings.thinking = None;
        runtime.core.decide(&id, &[DecidedEvent::ThreadSettingsChanged { settings: legacy_settings }]).unwrap();
        runtime.commands(id.as_str()).await.unwrap();
        assert!(agent.received().iter().any(|op| matches!(op, Operation::Start { config } if config.thinking.as_deref() == Some("high"))));
        let (_disabled_dir, disabled_runtime, disabled_agent) = self::runtime();
        let store = disabled_runtime.gateway.store().unwrap();
        let mut policy = store.policy().unwrap();
        policy.policy.models.insert(ModelPattern::new("anthropic/*"), ModelRule {
            disabled_efforts: Effort::ALL.into(), ..Default::default()
        });
        store.set_policy(policy.revision, policy.policy).unwrap();
        let next = disabled_runtime.create_thread(None, None, false, None, settings(None, None)).await.unwrap();
        assert_eq!(next.settings.thinking.as_deref(), Some("auto"));
        disabled_runtime.commands(&next.id).await.unwrap();
        assert!(disabled_agent.received().iter().any(|op| matches!(op, Operation::Start { config } if config.thinking.as_deref() == Some("auto"))));
    }

    #[tokio::test]
    async fn policy_disabling_live_saved_effort_sets_auto_before_next_prompt() {
        let (_dir, runtime, agent) = runtime();
        let thread = runtime.create_thread(None, None, false, None, settings(None, None)).await.unwrap();
        runtime.commands(&thread.id).await.unwrap();
        let store = runtime.gateway.store().unwrap();
        let mut policy = store.policy().unwrap();
        policy.policy.models.insert(ModelPattern::new("anthropic/*"), ModelRule {
            disabled_efforts: [Effort::High].into(), ..Default::default()
        });
        store.set_policy(policy.revision, policy.policy).unwrap();
        runtime.send(&thread.id, "policy changed".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
        runtime.wait_accepted_effects(&thread.id).await.unwrap();
        let operations = agent.received();
        let automatic = operations.iter().position(|op| matches!(op, Operation::SetThinking { level } if level == "auto")).unwrap();
        let prompt = operations.iter().position(|op| matches!(op, Operation::Send { .. })).unwrap();
        assert!(automatic < prompt);
        assert!(!operations.iter().any(|op| matches!(op, Operation::Stop)));
    }

    #[tokio::test]
    async fn legacy_null_model_effort_changes_validate_against_observed_live_model() {
        let (_dir, runtime, _) = runtime();
        let thread = runtime.create_thread(None, None, false, None, settings(None, None)).await.unwrap();
        let id = ThreadId::new(&thread.id);
        let mut legacy_settings = thread.settings;
        legacy_settings.model = None;
        legacy_settings.thinking = None;
        runtime.core.decide(&id, &[DecidedEvent::ThreadSettingsChanged { settings: legacy_settings }]).unwrap();
        runtime.commands(id.as_str()).await.unwrap();
        let sup = runtime.supervisor(id.as_str());
        sup.state.lock().live.session = Some(ui::SessionInfo {
            activity: ui::SessionActivity::Idle, model: Some(ui::ModelLabel { id: "noli-anthropic/plain".into(), name: "Plain".into() }),
            thinking: Some("auto".into()), context: None, session_name: None,
            tokens_per_second: None, native_settlement: None, todo_phases: vec![], goal: None,
        });
        runtime.set_session(id.as_str(), None, Some("high".into()), None, None).await.unwrap();
        runtime.wait_accepted_effects(id.as_str()).await.unwrap();
        assert_eq!(runtime.summary(id.as_str()).unwrap().settings.thinking.as_deref(), Some("auto"));
    }

    #[tokio::test]
    async fn live_role_preserves_supported_effort_before_the_next_prompt() {
        let (_dir, runtime, agent) = runtime();
        let thread = runtime.create_thread(None, None, false, None, settings(None, Some("high"))).await.unwrap();
        runtime.commands(&thread.id).await.unwrap();
        let sup = runtime.supervisor(&thread.id);
        sup.state.lock().live.session = Some(ui::SessionInfo {
            activity: ui::SessionActivity::Idle,
            model: Some(ui::ModelLabel { id: crate::gateway::omp_projection::native_role_selector("default", "noli-anthropic/reasoning").unwrap(), name: "Reasoning".into() }),
            thinking: Some("high".into()), context: None, session_name: None,
            tokens_per_second: None, native_settlement: None, todo_phases: vec![], goal: None,
        });
        let before = agent.received().len();
        runtime.send(&thread.id, "continue on the selected role".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
        runtime.wait_accepted_effects(&thread.id).await.unwrap();
        assert_eq!(runtime.summary(&thread.id).unwrap().settings.thinking.as_deref(), Some("high"));
        assert!(!agent.received()[before..].iter().any(|op| matches!(op,
            Operation::SetThinking { level } if level == "auto")), "a private role provider must not erase supported effort");
        assert!(!agent.received()[before..].iter().any(|op| matches!(op, Operation::Stop)), "the unchanged role must not restart");
    }

    #[tokio::test]
    async fn prewalk_planning_never_normalizes_or_applies_main_effort_to_temporary_model() {
        let (_dir, runtime, agent) = runtime();
        let thread = runtime.create_thread(None, None, false, None,
            settings(Some("noli-anthropic/reasoning"), Some("high"))).await.unwrap();
        runtime.commands(&thread.id).await.unwrap();
        let sup = runtime.supervisor(&thread.id);
        {
            let mut state = sup.state.lock();
            state.live.session = Some(ui::SessionInfo {
                activity: ui::SessionActivity::Idle,
                model: Some(ui::ModelLabel { id: "noli-anthropic/plain".into(), name: "Planning".into() }),
                thinking: Some("auto".into()), context: None, session_name: None,
                tokens_per_second: None, native_settlement: None, todo_phases: vec![], goal: None,
            });
            state.live.statuses.push(ui::StatusChip { key: "noli.prewalk-implementation".into(), text: "noli-anthropic/reasoning".into() });
        }
        assert_eq!(Runtime::live_effort_model(&sup).as_deref(), Some("noli-anthropic/reasoning"));
        let before = agent.received().len();
        runtime.set_session(&thread.id, None, Some("low".into()), None, None).await.unwrap();
        runtime.wait_accepted_effects(&thread.id).await.unwrap();
        assert_eq!(runtime.summary(&thread.id).unwrap().settings.thinking.as_deref(), Some("low"));
        assert_eq!(agent.received().len(), before, "planning must not receive native main effort or steering");
        runtime.send(&thread.id, "continue planning".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
        runtime.wait_accepted_effects(&thread.id).await.unwrap();
        assert_eq!(runtime.summary(&thread.id).unwrap().settings.model.as_deref(), Some("noli-anthropic/reasoning"));
        assert_eq!(runtime.summary(&thread.id).unwrap().settings.thinking.as_deref(), Some("low"));
        assert!(!agent.received()[before..].iter().any(|op| matches!(op, Operation::SetThinking { .. } | Operation::Stop)),
            "planning must not clamp main effort to Auto or restart it");
    }
}
