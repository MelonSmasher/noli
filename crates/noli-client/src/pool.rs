//! Every known machine's connection, behind one API for the app shell:
//! the registry, calls and streams addressed by machine id, an event sink
//! for connection states, and one bounded, acknowledged outbox of stream
//! events per consumer (see [`crate::delivery`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use noli_mesh::{MeshClient, MeshError, MeshRequest, MeshStatus, PairedServer};
use noli_ui_api::{ErrorClass, Retry, StreamRequest, UiCommandResult, UiError};
use noli_wire::StreamEnd;
use parking_lot::Mutex;

use crate::bundle::BundledServers;
use crate::connection::{ConnectOptions, ServerConnection};
use crate::machine::{Machine, TransportSpec};
use crate::machine::THIS_DEVICE;
use crate::registry::{Registry, RegistryError};
use crate::delivery::{DeliveryStats, Outbox, StreamBatch};
use crate::state::{ClientCall, ConnectionState, MachineView, StreamEnvelope, StreamEvent};
use crate::transport::{LocalSocket, MeshTunnel, Transport};

/// What one [`Pool::mesh_tick`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeshTick {
    /// No helper socket exists: no request was made.
    Unavailable,
    /// A recent failure is backing off: no request was made.
    BackingOff,
    /// The helper's outgoing grants match the last reconciliation: only the
    /// status request ran; the registry and connections were untouched.
    Unchanged,
    /// The registry and connections were reconciled with new grants.
    Reconciled,
    /// The request or reconciliation failed; the next ticks back off.
    Failed,
}

/// Helper probe backoff after failures: 2 s doubling to 60 s.
const MESH_BACKOFF_MIN: std::time::Duration = std::time::Duration::from_secs(2);
const MESH_BACKOFF_MAX: std::time::Duration = std::time::Duration::from_secs(60);
/// Probes retried when a pairing change lands during one.
const MESH_ATTEMPTS: usize = 3;

/// What the pool tells its owner.
#[derive(Debug, Clone)]
pub enum PoolEvent {
    /// The machine list or a machine's connection state changed.
    Machines(Vec<MachineView>),
}

pub type EventSink = Arc<dyn Fn(PoolEvent) + Send + Sync>;

/// Where things are and how to connect.
#[derive(Debug, Clone)]
pub struct PoolConfig {
    pub bundles: Arc<BundledServers>,
    pub options: ConnectOptions,
    /// App-owned local server runtime directory, isolated from headless servers.
    pub local_server_dir: PathBuf,
    /// Persistent app data passed explicitly to the local server.
    pub local_data_dir: PathBuf,
    /// Private local control socket of the independently supervised mesh helper.
    pub mesh: MeshClient,
}

struct Live {
    conn: Arc<ServerConnection>,
    watcher: tokio::task::JoinHandle<()>,
}

struct OpenStream {
    machine_id: String,
    consumer: String,
    pump: tokio::task::JoinHandle<()>,
    close: Arc<dyn Fn() + Send + Sync>,
}

struct ForgeLoginSlot {
    machine: String,
    login: Arc<crate::forge_callback::NativeForgeLogin>,
    active: bool,
    // Consumer replacement must not erase the predecessors' machine owners.
    retired: Vec<(String, Arc<crate::forge_callback::NativeForgeLogin>)>,
}

/// All connections. Calls and mesh operations are asynchronous; local views
/// and stream handles are cheap. Tasks run on the runtime [`Pool::start`] used.
///
/// The shell calls [`Pool::machines`], [`Pool::reconnect`], [`Pool::attach`],
/// [`Pool::open`] and [`Pool::close`] from synchronous Tauri commands, which
/// run on the native UI thread. Every lock they take is held only for
/// in-memory work: registry file I/O runs on the blocking pool against a
/// staged copy (see [`Pool::persist_registry`]), never under `registry`.
pub struct Pool {
    config: PoolConfig,
    sink: EventSink,
    runtime: tokio::runtime::Handle,
    /// The installed machine list. Held only to read or swap it.
    registry: Arc<Mutex<Registry>>,
    /// Serializes registry mutations, including their file writes.
    registry_writer: Arc<Mutex<()>>,
    /// Serializes pairing mutations and registry reconciliation. Helper status
    /// probes run outside it; holders re-check `mesh_generation` instead.
    mesh_gate: tokio::sync::Mutex<()>,
    /// Bumped under `mesh_gate` whenever pairing or the reconciled registry
    /// changes, so a probe taken before can't be applied after.
    mesh_generation: AtomicU64,
    /// The generation and outgoing grants last reconciled; an unchanged probe
    /// skips the registry copy, persistence and reconnect scan.
    mesh_applied: Mutex<Option<(u64, Vec<PairedServer>)>>,
    /// When the background tick may probe the helper again after a failure.
    mesh_backoff: Mutex<(Option<tokio::time::Instant>, std::time::Duration)>,
    stopped: AtomicBool,
    local: Arc<LocalSocket>,
    live: Mutex<HashMap<String, Live>>,
    streams: Mutex<HashMap<u64, OpenStream>>,
    consumers: Mutex<HashMap<String, Arc<Outbox>>>,
    // Visibility follows the consumer; cleanup ownership follows each machine.
    forge_logins: Mutex<HashMap<String, ForgeLoginSlot>>,
    next_stream: AtomicU64,
}

impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pool")
            .field("config", &self.config)
            .field("machines", &self.live.lock().len())
            .finish_non_exhaustive()
    }
}

fn input_error(code: &str, message: impl Into<String>) -> UiError {
    UiError {
        class: ErrorClass::Input,
        code: code.into(),
        message: message.into(),
        correlation_id: uuid::Uuid::now_v7().to_string(),
        retry: Retry::Never,
    }
}

fn registry_error(err: RegistryError) -> UiError {
    let class = match err {
        RegistryError::Io { .. } | RegistryError::Invalid { .. } | RegistryError::TooNew { .. } => {
            ErrorClass::Storage
        }
        RegistryError::Input(_) | RegistryError::Unknown(_) => ErrorClass::Input,
    };
    UiError {
        class,
        ..input_error(err.code(), err.to_string())
    }
}

fn mesh_error(error: MeshError) -> UiError {
    UiError {
        class: ErrorClass::Transport,
        code: error.code().into(),
        message: error.to_string(),
        correlation_id: uuid::Uuid::now_v7().to_string(),
        retry: if error.transient() {
            Retry::After { ms: 2000 }
        } else {
            Retry::Never
        },
    }
}

/// Pairing kept changing while the helper was probed; the caller may retry.
fn mesh_changed() -> UiError {
    UiError {
        class: ErrorClass::Transport,
        retry: Retry::After { ms: 500 },
        ..input_error("mesh.changed", "Pairing changed while it was being read. Try again.")
    }
}

/// Moves `mesh_generation` when created and again when dropped, so a status
/// probe taken before or during a pairing mutation is never applied after it,
/// whether the mutation succeeds, fails or is cancelled. Held under `mesh_gate`.
struct MeshFence<'a>(&'a AtomicU64);
impl Drop for MeshFence<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl Pool {
    fn mesh_fence(&self) -> MeshFence<'_> {
        self.mesh_generation.fetch_add(1, Ordering::SeqCst);
        MeshFence(&self.mesh_generation)
    }

    /// Connects to every machine in `registry` at once. Must run inside a
    /// Tokio runtime; the pool's tasks run on it.
    pub fn start(registry: Registry, config: PoolConfig, sink: EventSink) -> Arc<Self> {
        let machines = registry.machines().to_vec();
        let pool = Arc::new(Self {
            local: Arc::new(LocalSocket::owned(config.local_server_dir.clone(), config.local_data_dir.clone(), Arc::clone(&config.bundles))),
            config,
            sink,
            runtime: tokio::runtime::Handle::current(),
            registry: Arc::new(Mutex::new(registry)),
            registry_writer: Arc::new(Mutex::new(())),
            mesh_gate: tokio::sync::Mutex::new(()),
            mesh_generation: AtomicU64::new(0),
            mesh_applied: Mutex::new(None),
            mesh_backoff: Mutex::new((None, MESH_BACKOFF_MIN)),
            stopped: AtomicBool::new(false),
            live: Mutex::new(HashMap::new()),
            streams: Mutex::new(HashMap::new()),
            consumers: Mutex::new(HashMap::new()),
            forge_logins: Mutex::new(HashMap::new()),
            next_stream: AtomicU64::new(1),
        });
        for machine in machines {
            pool.connect(machine);
        }
        pool
    }

    fn transport(&self, machine: &Machine) -> Arc<dyn Transport> {
        match &machine.transport {
            TransportSpec::Local => self.local.clone(),
            TransportSpec::Mesh { instance_id } => Arc::new(MeshTunnel::new(
                self.config.mesh.clone(),
                instance_id.clone(),
            )),
        }
    }

    fn connect(self: &Arc<Self>, machine: Machine) {
        let _runtime = self.runtime.enter();
        let conn = Arc::new(ServerConnection::start(
            machine.clone(),
            self.transport(&machine),
            self.config.options.clone(),
        ));
        let mut rx = conn.watch();
        let weak = Arc::downgrade(self);
        let machine_id = machine.id.clone();
        let watched_conn = Arc::clone(&conn);
        let watcher = tokio::spawn(async move {
            while rx.changed().await.is_ok() {
                let Some(pool) = weak.upgrade() else { return };
                if let ConnectionState::Connected { server, .. } = watched_conn.state() {
                    let id = machine_id.clone();
                    let hostname = server.hostname.clone();
                    if let Err(error) = pool
                        .persist_registry(move |registry| registry.observe_hostname(&id, &hostname))
                        .await
                    {
                        tracing::warn!(code = %error.code, message = %error.message, "Could not cache device hostname");
                    }
                }
                pool.emit_machines();
            }
        });
        self.live
            .lock()
            .insert(machine.id.clone(), Live { conn, watcher });
    }

    async fn disconnect(&self, id: &str) {
        // Remove eligibility before draining streams. open() holds this same
        // lock through stream insertion, so a forgotten server cannot acquire
        // a new stream between the drain and connection shutdown.
        let (live, logins) = {
            let mut live = self.live.lock();
            let mut logins = self.forge_logins.lock();
            let mut retired = Vec::new();
            for slot in logins.values_mut() {
                slot.retired.retain(|(_, login)| !login.cleanup_complete());
                if slot.machine == id {
                    slot.active = false;
                    slot.login.cancel();
                    if !slot.login.cleanup_complete() { retired.push(slot.login.clone()); }
                }
                // These predecessors were cancelled when replaced. Do not
                // cancel or await the newer operation on a different machine.
                retired.extend(slot.retired.iter().filter(|(machine, _)| machine == id).map(|(_, login)| login.clone()));
            }
            (live.remove(id), retired)
        };
        self.end_machine_streams(id);
        if let Some(live) = live {
            live.watcher.abort();
            live.conn.shutdown().await;
        }
        for login in logins { login.cleanup().await; }
        for slot in self.forge_logins.lock().values_mut() {
            slot.retired.retain(|(machine, login)| machine != id || !login.cleanup_complete());
        }
    }

    /// Applies `mutate` to a copy of the registry on the blocking pool and
    /// installs the copy once `mutate` (which saves the file) succeeds. The
    /// installed list stays readable throughout: `registry` is held only to
    /// clone and to swap, never across file I/O, so a synchronous reader on
    /// the UI thread cannot wait on a write or fsync. Writers queue on
    /// `registry_writer`. Install happens on the blocking thread, so a caller
    /// cancelled mid-write cannot leave the saved file and the installed list
    /// different.
    async fn persist_registry<T: Send + 'static>(
        &self,
        mutate: impl FnOnce(&mut Registry) -> Result<T, RegistryError> + Send + 'static,
    ) -> Result<T, UiError> {
        let registry = Arc::clone(&self.registry);
        let writer = Arc::clone(&self.registry_writer);
        tokio::task::spawn_blocking(move || {
            let _writer = writer.lock();
            let mut staged = registry.lock().clone();
            let value = mutate(&mut staged)?;
            *registry.lock() = staged;
            Ok(value)
        })
        .await
        .map_err(|error| UiError {
            class: ErrorClass::Internal,
            ..input_error("registry.task", error.to_string())
        })?
        .map_err(registry_error)
    }

    fn emit_machines(&self) {
        (self.sink)(PoolEvent::Machines(self.machines()));
    }

    /// Every known machine with its connection state, this device first.
    pub fn machines(&self) -> Vec<MachineView> {
        let registry = self.registry.lock();
        let live = self.live.lock();
        registry
            .machines()
            .iter()
            .filter_map(|m| {
                live.get(&m.id).map(|l| {
                    let state = l.conn.state();
                    let mut machine = m.clone();
                    if let ConnectionState::Connected { server, .. } = &state
                        && !server.hostname.is_empty()
                    {
                        machine.hostname = Some(server.hostname.clone());
                        machine.resolve_label();
                    }
                    MachineView { machine, state }
                })
            })
            .collect()
    }

    fn view(&self, id: &str) -> Result<MachineView, UiError> {
        self.machines()
            .into_iter()
            .find(|v| v.machine.id == id)
            .ok_or_else(|| input_error("machine.unknown", format!("No machine {id}.")))
    }
    /// Prepares a pinned host-user OpenSSH alias for an explicitly paired
    /// machine. Editors never receive an address or a private credential.
    /// The OpenSSH probe (a subprocess) and the remote key request run without
    /// `mesh_gate`; the machine is re-checked before the alias is written.
    pub async fn prepare_editor_ssh(&self, machine_id: &str) -> Result<crate::ssh::SshTarget, UiError> {
        self.ensure_running()?;
        let instance = self.mesh_instance(machine_id)?;
        #[cfg(windows)]
        {
            let _ = instance;
            Err(UiError {
                class: noli_ui_api::ErrorClass::Capability,
                code: "ssh.unsupported_platform".into(),
                message: "Editor SSH to paired machines is not available on Windows yet.".into(),
                correlation_id: uuid::Uuid::now_v7().to_string(),
                retry: noli_ui_api::Retry::Never,
            })
        }
        #[cfg(unix)]
        {
            self.prepare_editor_ssh_for(machine_id, instance).await
        }
    }

    #[cfg(unix)]
    async fn prepare_editor_ssh_for(&self, machine_id: &str, instance: String) -> Result<crate::ssh::SshTarget, UiError> {
        crate::ssh::require_openssh().await.map_err(crate::ssh::ui_error)?;
        // This is an authenticated live request to the remote endpoint, not
        // cached discovery data. Unsupported/offline peers fail closed.
        let info = self.config.mesh.ssh_info(&instance).await.map_err(mesh_error)?;
        // A forget, logout or shutdown may have landed during the probes.
        self.ensure_running()?;
        if self.mesh_instance(machine_id)? != instance {
            return Err(input_error("machine.unknown", format!("No machine {machine_id}.")));
        }
        let executable = self.config.bundles.this_device().map_err(crate::ssh::ui_error)?;
        let control = self.config.mesh.socket_path().to_path_buf();
        tokio::task::spawn_blocking(move || crate::ssh::prepare(&instance, &info.host_key, &executable, &control))
            .await
            .map_err(crate::ssh::ui_error)?
            .map_err(crate::ssh::ui_error)
    }

    fn mesh_instance(&self, machine_id: &str) -> Result<String, UiError> {
        match self.view(machine_id)?.machine.transport {
            TransportSpec::Mesh { instance_id } => Ok(instance_id),
            TransportSpec::Local => Err(input_error("ssh.local", "This device does not need remote SSH.")),
        }
    }

    /// Registers only a helper-authorized outgoing server. This never grants
    /// trust by itself; pairing is completed in the helper first. The status
    /// probe runs outside `mesh_gate` and is retried if pairing changed meanwhile.
    pub async fn add(
        self: &Arc<Self>,
        label: &str,
        instance_id: String,
    ) -> Result<MachineView, UiError> {
        for _ in 0..MESH_ATTEMPTS {
            self.ensure_running()?;
            let generation = self.mesh_generation.load(Ordering::SeqCst);
            let status = self.config.mesh.status().await.map_err(mesh_error)?;
            let _gate = self.mesh_gate.lock().await;
            self.ensure_running()?;
            if self.mesh_generation.load(Ordering::SeqCst) != generation {
                continue;
            }
            let server = status
                .servers
                .iter()
                .find(|server| server.instance_id == instance_id)
                .ok_or_else(|| {
                    input_error("mesh.not_paired", "Pair with this server before adding it.")
                })?;
            let (server, label) = (server.clone(), label.to_owned());
            // Fenced before the write: `persist_registry` installs even if
            // this call is cancelled.
            let _fence = self.mesh_fence();
            let machine = self
                .persist_registry(move |registry| registry.add(&label, &server))
                .await?;
            let id = machine.id.clone();
            self.connect(machine);
            self.emit_machines();
            return self.view(&id);
        }
        Err(mesh_changed())
    }

    /// Renames a machine without changing its transport, key or streams.
    pub async fn update(self: &Arc<Self>, id: &str, label: &str) -> Result<MachineView, UiError> {
        let (id_owned, label_owned) = (id.to_owned(), label.to_owned());
        self.persist_registry(move |registry| registry.update(&id_owned, &label_owned))
            .await?;
        self.emit_machines();
        self.view(id)
    }

    fn ensure_running(&self) -> Result<(), UiError> {
        if self.stopped.load(Ordering::SeqCst) {
            Err(input_error("client.stopped", "This client has shut down."))
        } else {
            Ok(())
        }
    }

    /// Sync outgoing grants only. A missing/offline helper returns a concrete
    /// error without changing the registry or disturbing local operation.
    pub async fn sync_mesh(self: &Arc<Self>) -> Result<MeshStatus, UiError> {
        self.reconcile_mesh().await.map(|(status, _)| status)
    }

    pub async fn mesh_status(self: &Arc<Self>) -> Result<MeshStatus, UiError> {
        self.sync_mesh().await
    }

    /// The shell's periodic grant check (PERFORMANCE.md section 6). Without a
    /// helper socket it makes no request; after a failure it backs off from
    /// 2 s to 60 s; with unchanged grants it touches neither the registry nor
    /// connections. Explicit pairing actions reconcile on their own.
    pub async fn mesh_tick(self: &Arc<Self>) -> MeshTick {
        if self.stopped.load(Ordering::SeqCst) || !self.config.mesh.endpoint().exists() {
            return MeshTick::Unavailable;
        }
        let now = tokio::time::Instant::now();
        if self.mesh_backoff.lock().0.is_some_and(|retry| now < retry) {
            return MeshTick::BackingOff;
        }
        match self.reconcile_mesh().await {
            Ok((_, reconciled)) => {
                *self.mesh_backoff.lock() = (None, MESH_BACKOFF_MIN);
                if reconciled { MeshTick::Reconciled } else { MeshTick::Unchanged }
            }
            Err(_) => {
                let mut backoff = self.mesh_backoff.lock();
                let delay = backoff.1;
                *backoff = (Some(now + delay), (delay * 2).min(MESH_BACKOFF_MAX));
                MeshTick::Failed
            }
        }
    }

    /// Probes the helper without `mesh_gate` (a status request may take up to
    /// the 30 s control timeout), then reconciles under the gate only when the
    /// grants differ from the last reconciliation and no pairing change or
    /// reconciliation landed during the probe. Returns whether it reconciled.
    async fn reconcile_mesh(self: &Arc<Self>) -> Result<(MeshStatus, bool), UiError> {
        for _ in 0..MESH_ATTEMPTS {
            self.ensure_running()?;
            let generation = self.mesh_generation.load(Ordering::SeqCst);
            let status = self.config.mesh.status().await.map_err(mesh_error)?;
            // Unchanged only if no mutation or reconciliation moved the
            // generation during the probe; otherwise the status may be stale.
            let unchanged = self.mesh_generation.load(Ordering::SeqCst) == generation
                && self.mesh_applied.lock().as_ref()
                    .is_some_and(|(applied, servers)| *applied == generation && *servers == status.servers);
            if unchanged {
                return Ok((status, false));
            }
            let _gate = self.mesh_gate.lock().await;
            self.ensure_running()?;
            if self.mesh_generation.load(Ordering::SeqCst) != generation {
                continue;
            }
            self.apply_mesh_locked(&status).await?;
            return Ok((status, true));
        }
        Err(mesh_changed())
    }

    /// Reconciles connections and the registry with `status`. Holds `mesh_gate`.
    async fn apply_mesh_locked(self: &Arc<Self>, status: &MeshStatus) -> Result<(), UiError> {
        // Connections and the registry change from here on: an older probe
        // must not be applied after this one.
        let generation = self.mesh_generation.fetch_add(1, Ordering::SeqCst) + 1;
        // Trust deletion takes effect even when persisting the UI registry
        // fails. A retained registry entry must not keep a stream alive.
        let revoked: Vec<String> = self
            .live
            .lock()
            .iter()
            .filter_map(|(id, live)| match &live.conn.machine().transport {
                TransportSpec::Mesh { instance_id }
                    if !status
                        .servers
                        .iter()
                        .any(|server| &server.instance_id == instance_id) =>
                {
                    Some(id.clone())
                }
                _ => None,
            })
            .collect();
        let disconnected = !revoked.is_empty();
        for id in revoked {
            self.disconnect(&id).await;
        }
        if disconnected {
            // The UI must drop cached remote work even if registry I/O fails.
            self.emit_machines();
        }
        let servers = status.servers.clone();
        let changes = self
            .persist_registry(move |registry| registry.sync_mesh(&servers))
            .await?;
        let missing: Vec<Machine> = {
            let registry = self.registry.lock();
            let live = self.live.lock();
            registry
                .machines()
                .iter()
                .filter(|machine| !live.contains_key(&machine.id))
                .cloned()
                .collect()
        };
        let changed =
            !missing.is_empty() || !changes.added.is_empty() || !changes.removed.is_empty();
        for machine in missing {
            self.connect(machine);
        }
        if changed {
            self.emit_machines();
        }
        *self.mesh_applied.lock() = Some((generation, status.servers.clone()));
        Ok(())
    }

    /// Carries explicit local management actions to the helper. Successful
    /// forget/logout closes affected streams before status or registry I/O.
    pub async fn mesh_request(
        self: &Arc<Self>,
        request: MeshRequest,
    ) -> Result<serde_json::Value, UiError> {
        let logout = matches!(&request, MeshRequest::Logout);
        let result = {
            let _gate = self.mesh_gate.lock().await;
            self.ensure_running()?;
            if matches!(request, MeshRequest::Dial { .. }) {
                return Err(input_error(
                    "mesh.dial_internal",
                    "Mesh tunnels are managed by the connection pool.",
                ));
            }
            let forgotten: Vec<String> =
                self.registry
                    .lock()
                    .machines()
                    .iter()
                    .filter_map(|machine| match (&request, &machine.transport) {
                        (MeshRequest::Logout, TransportSpec::Mesh { .. }) => Some(machine.id.clone()),
                        (
                            MeshRequest::Forget { instance_id },
                            TransportSpec::Mesh { instance_id: key },
                        ) if key == instance_id => Some(machine.id.clone()),
                        _ => None,
                    })
                    .collect();
            // The pairing mutation itself stays under the gate: `forgotten` is
            // decided from the registry it changes, and two mutations (or a
            // mutation and an add) must not interleave. The follow-up status
            // probe below runs without it. The fence invalidates every probe
            // taken before or during the request, whether it succeeds, fails
            // or is cancelled after the helper has committed.
            let _fence = self.mesh_fence();
            let result = self.config.mesh.request(request).await.map_err(mesh_error);
            if result.is_ok() {
                // Stop all affected streams before any fallible registry write.
                for id in &forgotten {
                    self.disconnect(id).await;
                }
                self.emit_machines();
                for id in forgotten {
                    self.forget_local(&id).await?;
                }
            }
            result
        };
        if result.is_err() && logout {
            // Reset may commit before reporting a durability/cleanup error.
            // Reconcile grants rather than keeping stale remote views alive.
            let _ = self.reconcile_mesh().await;
        }
        let value = result?;
        self.reconcile_mesh().await?;
        Ok(value)
    }

    /// Forgets the outgoing grant, not the opposite incoming grant. The remote
    /// server remains running; every local stream for this machine ends.
    pub async fn remove(self: &Arc<Self>, id: &str) -> Result<(), UiError> {
        let _gate = self.mesh_gate.lock().await;
        self.ensure_running()?;
        let instance_id = match self
            .registry
            .lock()
            .get(id)
            .map(|machine| &machine.transport)
        {
            Some(TransportSpec::Mesh { instance_id }) => instance_id.clone(),
            Some(TransportSpec::Local) => {
                return Err(input_error(
                    "machine.invalid",
                    "The local computer can't be removed.",
                ));
            }
            None => {
                return Err(input_error(
                    "machine.unknown",
                    "This machine is not registered.",
                ));
            }
        };
        // Under the gate and fenced for the same reasons as `mesh_request`.
        let _fence = self.mesh_fence();
        self.config
            .mesh
            .request(MeshRequest::Forget { instance_id })
            .await
            .map_err(mesh_error)?;
        self.forget_local(id).await
    }

    async fn forget_local(&self, id: &str) -> Result<(), UiError> {
        self.disconnect(id).await;
        let owned = id.to_owned();
        let saved = self
            .persist_registry(move |registry| registry.remove(&owned))
            .await;
        self.emit_machines();
        saved.map(|_| ())
    }

    fn end_machine_streams(&self, id: &str) {
        let ended: Vec<(u64, OpenStream)> = {
            let mut streams = self.streams.lock();
            let keys: Vec<u64> = streams
                .iter()
                .filter(|(_, stream)| stream.machine_id == id)
                .map(|(key, _)| *key)
                .collect();
            keys.into_iter()
                .filter_map(|key| streams.remove(&key).map(|stream| (key, stream)))
                .collect()
        };
        for (stream_id, stream) in ended {
            (stream.close)();
            stream.pump.abort();
            let outbox = self.consumers.lock().get(&stream.consumer).cloned();
            if let Some(outbox) = outbox {
                outbox.push(StreamEnvelope {
                    machine_id: id.into(),
                    stream_id,
                    event: StreamEvent::Ended {
                        end: StreamEnd::Cancelled,
                    },
                    checkpoint: None,
                });
            }
        }
    }

    pub fn reconnect(&self, id: &str) -> Result<(), UiError> {
        self.connection(id)?.reconnect();
        Ok(())
    }

    fn connection(&self, id: &str) -> Result<Arc<ServerConnection>, UiError> {
        self.allow_local_work(id)?;
        self.live
            .lock()
            .get(id)
            .map(|l| Arc::clone(&l.conn))
            .ok_or_else(|| input_error("machine.unknown", format!("No machine {id}.")))
    }

    pub async fn call(
        &self,
        machine_id: &str,
        call: ClientCall,
    ) -> Result<UiCommandResult, UiError> {
        if matches!(&call.command, noli_ui_api::UiCommand::ForgeLogin { .. }) {
            return Err(input_error("forge.login.native_required", "Use the native sign-in controls."));
        }
        let conn = self.connection(machine_id)?;
        conn.call(call.command, call.expected).await
    }

    pub async fn forge_login_configuration(&self, machine_id: &str, origin: noli_ui_api::ForgeOriginId)
        -> Result<noli_ui_api::ForgeLoginConfiguration, UiError>
    {
        self.ensure_running()?;
        let connection = self.connection(machine_id)?.pin_commands()?;
        match connection.forge_login(noli_ui_api::ForgeLoginRequest::Configuration { origin }).await? {
            noli_ui_api::ForgeLoginResponse::Configuration(configuration) => Ok(configuration),
            _ => Err(input_error("forge.login.response", "Unexpected sign-in configuration response.")),
        }
    }

    /// One login per attached native webview. A new selection cancels its old
    /// operation, including a callback bound for a different machine.
    pub fn forge_login_begin<F, Fut>(&self, consumer: &str, machine_id: &str,
        request: noli_ui_api::ForgeLoginBegin, configuration_revision: String, open: F)
        -> Result<noli_ui_api::ForgeLoginView, UiError>
    where F: FnOnce(String) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), UiError>> + Send,
    {
        self.ensure_running()?;
        let consumers = self.consumers.lock();
        self.ensure_running()?;
        if !consumers.contains_key(consumer) {
            return Err(input_error("forge.login.consumer", "This window is no longer attached."));
        }
        // Keep machine eligibility locked through insertion, as open() does.
        let live = self.live.lock();
        let connection = live.get(machine_id).ok_or_else(|| input_error("machine.not_found", "This machine is no longer available."))?.conn.pin_commands()?;
        let _runtime = self.runtime.enter();
        let mut logins = self.forge_logins.lock();
        let mut retired = Vec::new();
        let previous = logins.remove(consumer).and_then(|slot| {
            retired = slot.retired;
            retired.retain(|(_, login)| !login.cleanup_complete());
            slot.login.cancel();
            if slot.login.cleanup_complete() { return None; }
            let previous = slot.login.clone();
            retired.push((slot.machine, slot.login));
            Some(previous)
        });
        let (login, view) = crate::forge_callback::NativeForgeLogin::start(connection, request, configuration_revision, previous, open);
        logins.insert(consumer.to_owned(), ForgeLoginSlot { machine: machine_id.to_owned(), login: Arc::new(login), active: true, retired });
        Ok(view)
    }

    fn forge_login_owned(&self, consumer: &str, machine_id: &str, id: &str)
        -> Result<Arc<crate::forge_callback::NativeForgeLogin>, UiError>
    {
        self.forge_logins.lock().get(consumer)
            .filter(|slot| slot.active && slot.machine == machine_id && slot.login.current().id == id)
            .map(|slot| slot.login.clone())
            .ok_or_else(|| input_error("forge.login.not_found", "This window does not own that sign-in."))
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn forge_login_hold_cleanup(&self, consumer: &str, machine_id: &str, id: &str)
        -> Result<(tokio_util::sync::CancellationToken, tokio_util::sync::CancellationToken, tokio_util::sync::CancellationToken), UiError>
    {
        Ok(self.forge_login_owned(consumer, machine_id, id)?.hold_cleanup())
    }

    pub async fn forge_login_observe(&self, consumer: &str, machine_id: &str, id: &str, after: u64)
        -> Result<noli_ui_api::ForgeLoginView, UiError>
    {
        self.forge_login_owned(consumer, machine_id, id)?.observe(after).await
    }

    pub fn forge_login_cancel(&self, consumer: &str, machine_id: &str, id: &str) -> Result<(), UiError> {
        self.forge_login_owned(consumer, machine_id, id)?.cancel();
        Ok(())
    }

    /// Registers consumer `label` with an empty outbox. A consumer that
    /// registers again (a reloaded webview) replaces its previous outbox:
    /// the old one's streams close and their undelivered events are freed.
    /// Once shutdown marks the pool stopped, registration is ignored.
    pub fn attach(&self, label: &str) {
        let previous = {
            let mut consumers = self.consumers.lock();
            // shutdown marks stopped under this lock before draining consumers.
            // Admission must check here, before allocating either the key or outbox.
            if self.stopped.load(Ordering::SeqCst) {
                return;
            }
            if let Some(slot) = self.forge_logins.lock().get_mut(label) { slot.active = false; slot.login.cancel(); }
            consumers.insert(label.to_owned(), Arc::new(Outbox::default()))
        };
        if let Some(previous) = previous {
            previous.close();
            self.close_consumer_streams(label);
        }
    }

    /// Forgets consumer `label` (a closed window): its streams close and its
    /// undelivered events are freed.
    pub fn detach(&self, label: &str) {
        {
            let mut consumers = self.consumers.lock();
            if let Some(slot) = self.forge_logins.lock().get_mut(label) { slot.active = false; slot.login.cancel(); }
            if let Some(outbox) = consumers.remove(label) { outbox.close(); }
        }
        self.close_consumer_streams(label);
    }

    /// The batch after `applied` for consumer `label`, waiting for one.
    /// Calling this acknowledges every batch up to `applied`; calling it
    /// again with the same number after a lost response returns the same
    /// batch. `None` when the consumer is unknown, detached, or shut down.
    pub async fn next_batch(&self, label: &str, applied: u64) -> Option<StreamBatch> {
        let outbox = self.consumers.lock().get(label).cloned()?;
        outbox.next(applied).await
    }

    /// Delivery state of consumer `label`.
    pub fn delivery(&self, label: &str) -> Option<DeliveryStats> {
        self.consumers.lock().get(label).map(|outbox| outbox.stats())
    }

    fn close_consumer_streams(&self, label: &str) {
        let closed: Vec<OpenStream> = {
            let mut streams = self.streams.lock();
            let keys: Vec<u64> = streams
                .iter()
                .filter(|(_, stream)| stream.consumer == label)
                .map(|(key, _)| *key)
                .collect();
            keys.iter().filter_map(|key| streams.remove(key)).collect()
        };
        for stream in closed {
            (stream.close)();
            stream.pump.abort();
        }
    }

    /// Opens a stream on a machine for consumer `consumer`; its events are
    /// delivered to that consumer tagged with the returned id until
    /// [`Pool::close`] or [`Pool::detach`].
    pub fn open(
        self: &Arc<Self>,
        consumer: &str,
        machine_id: &str,
        request: StreamRequest,
    ) -> Result<u64, UiError> {
        self.allow_local_work(machine_id)?;
        self.ensure_running()?;
        let outbox = self
            .consumers
            .lock()
            .get(consumer)
            .cloned()
            .ok_or_else(|| input_error("stream.consumer", "This window can't receive streams."))?;
        let live = self.live.lock();
        let connection = live
            .get(machine_id)
            .ok_or_else(|| input_error("machine.unknown", "This machine is not connected."))?;
        let stream_id = self.next_stream.fetch_add(1, Ordering::Relaxed);
        self.pump(stream_id, consumer, outbox, machine_id, request, &connection.conn);
        Ok(stream_id)
    }

    /// Moves the stream's events into the consumer's outbox: it reads only
    /// while there is room and admits each event once it fits, so an
    /// unacknowledged consumer stops reading and credit and the server's
    /// buffer hold the backlog, not this process.
    fn pump(
        self: &Arc<Self>,
        stream_id: u64,
        consumer: &str,
        outbox: Arc<Outbox>,
        machine_id: &str,
        request: StreamRequest,
        conn: &ServerConnection,
    ) {
        let _runtime = self.runtime.enter();
        let handle = Arc::new(conn.open(request));
        let weak = Arc::downgrade(self);
        let id = machine_id.to_owned();
        let reader = Arc::clone(&handle);
        let mut streams = self.streams.lock();
        let pump = tokio::spawn(async move {
            while outbox.reserve().await {
                let Some(event) = reader.next().await else { break };
                let ended = matches!(event, StreamEvent::Ended { .. });
                // Desktop keeps no stream state across restarts: no
                // checkpoints, so its envelopes are unchanged.
                let admitted = outbox
                    .admit(StreamEnvelope {
                        machine_id: id.clone(),
                        stream_id,
                        event,
                        checkpoint: None,
                    })
                    .await;
                if ended || !admitted {
                    break;
                }
            }
            if let Some(pool) = weak.upgrade() {
                pool.streams.lock().remove(&stream_id);
            }
            reader.close();
        });
        streams.insert(
            stream_id,
            OpenStream {
                machine_id: machine_id.into(),
                consumer: consumer.into(),
                pump,
                close: Arc::new(move || handle.close()),
            },
        );
    }

    pub fn close(&self, consumer: &str, machine_id: &str, stream_id: u64) {
        let stream = {
            let mut streams = self.streams.lock();
            match streams.get(&stream_id) {
                Some(s) if s.machine_id == machine_id && s.consumer == consumer => {
                    streams.remove(&stream_id)
                }
                _ => None,
            }
        };
        if let Some(stream) = stream {
            (stream.close)();
            stream.pump.abort();
        }
    }

    fn allow_local_work(&self, id: &str) -> Result<(), UiError> {
        if id == THIS_DEVICE && self.local.update_fenced() {
            return Err(input_error("client.desktop_update", "The app-owned server is preparing a desktop update."));
        }
        Ok(())
    }

    /// Refuse new local work after the desktop has saved drafts for replacement.
    pub fn fence_owned_local_for_update(&self) {
        self.local.fence_update();
    }

    /// Drains only the process owned by this pool, never an external server.
    /// The normal shutdown fallback must not authorize replacing the app image.
    pub async fn drain_owned_local_for_update(&self) -> std::io::Result<()> {
        self.local.drain_for_update(std::time::Duration::from_secs(40)).await
    }

    /// Leave normal reconnect enabled after declining an update. A timed-out
    /// child that has already received EOF can finish at its own pace.
    pub fn resume_owned_local_after_update(&self) {
        self.local.resume_after_update();
        let _ = self.reconnect(THIS_DEVICE);
    }

    /// Stops connections and the app-owned local server and agents.
    /// Independently deployed remote servers keep running.
    pub async fn shutdown(&self) {
        let _gate = self.mesh_gate.lock().await;
        let logins = {
            let _consumers = self.consumers.lock();
            self.stopped.store(true, Ordering::SeqCst);
            self.forge_logins.lock().drain().map(|(_, slot)| {
                slot.login.cancel(); slot
            }).collect::<Vec<_>>()
        };
        let ids: Vec<String> = self.live.lock().keys().cloned().collect();
        for id in ids {
            self.disconnect(&id).await;
        }
        for slot in logins {
            slot.login.cleanup().await;
            for (_, login) in slot.retired { login.cleanup().await; }
        }
        for (_, outbox) in self.consumers.lock().drain() {
            outbox.close();
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use futures_util::FutureExt;
    use noli_wire::ClientInfo;

    use super::*;

    fn test_pool(tmp: &std::path::Path, runtime: &tokio::runtime::Runtime) -> Arc<Pool> {
        let config = PoolConfig {
            // No bundled server: this device fails to connect, which is fine.
            bundles: Arc::new(BundledServers::new(tmp.join("bundle"))),
            options: ConnectOptions::new(ClientInfo { name: "test".into(), version: "0.1.0".into(), device: "test".into(), kind: None }),
            local_server_dir: tmp.join("server"),
            local_data_dir: tmp.join("data"),
            mesh: MeshClient::new(tmp.join("mesh.sock")),
        };
        let registry = Registry::load(tmp.join("machines.json")).unwrap();
        runtime.block_on(async { Pool::start(registry, config, Arc::new(|_| {})) })
    }

    #[test]
    fn shutdown_drains_an_attach_admitted_while_waiting_for_mesh_gate() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let pool = test_pool(tmp.path(), &runtime);
        runtime.block_on(async {
            // Hold the existing shutdown gate, not a timing delay or a new hook.
            let gate = pool.mesh_gate.lock().await;
            let mut shutdown = std::pin::pin!(pool.shutdown());
            assert!(futures_util::poll!(shutdown.as_mut()).is_pending());

            pool.attach("main");
            let stream_id = pool
                .open("main", THIS_DEVICE, StreamRequest::Shell { after: None })
                .unwrap();
            // Exercise the same cancellation delivery used by disconnect().
            pool.end_machine_streams(THIS_DEVICE);
            let batch = pool.next_batch("main", 0).now_or_never().unwrap().unwrap();
            assert_eq!(batch.envelopes.len(), 1);
            assert_eq!(batch.envelopes[0].machine_id, THIS_DEVICE);
            assert_eq!(batch.envelopes[0].stream_id, stream_id);
            assert!(matches!(
                batch.envelopes[0].event,
                StreamEvent::Ended { end: StreamEnd::Cancelled }
            ));
            assert_eq!(
                pool.next_batch("main", 0).now_or_never().unwrap().unwrap(),
                batch
            );
            let mut next = std::pin::pin!(pool.next_batch("main", batch.seq));
            assert!(futures_util::poll!(next.as_mut()).is_pending());

            drop(gate);
            tokio::time::timeout(std::time::Duration::from_secs(5), shutdown)
                .await
                .expect("shutdown did not finish");
            assert!(matches!(
                futures_util::poll!(next.as_mut()),
                std::task::Poll::Ready(None)
            ));
            assert!(pool.delivery("main").is_none());
            pool.attach("main");
            assert!(pool.delivery("main").is_none());
        });
    }

    /// Tauri runs synchronous commands on the main thread, outside any Tokio
    /// runtime: opening a stream from there must not panic.
    #[test]
    fn streams_open_from_a_thread_without_a_runtime() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let pool = test_pool(tmp.path(), &runtime);
        pool.attach("main");
        let opener = Arc::clone(&pool);
        let opened = std::thread::spawn(move || {
            opener.open("main", THIS_DEVICE, StreamRequest::Shell { after: None })
        })
        .join()
        .expect("open panicked");
        let stream_id = opened.unwrap();
        pool.close("main", THIS_DEVICE, stream_id);
        runtime.block_on(pool.shutdown());
    }

    /// `client_machines` runs on the UI thread. A registry write stalled in
    /// file I/O must not hold the lock that thread reads, and the stalled
    /// write becomes visible only once it has persisted.
    #[test]
    fn machine_list_reads_never_wait_on_a_registry_write() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let pool = test_pool(tmp.path(), &runtime);
        let (entered, writing) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let writer = Arc::clone(&pool);
        let write = runtime.spawn(async move {
            writer
                .persist_registry(move |registry| {
                    entered.send(()).unwrap();
                    // Stands in for a slow fsync: the write stalls here.
                    released.recv().unwrap();
                    registry.update(THIS_DEVICE, "Renamed")
                })
                .await
        });
        writing.recv().unwrap();
        let reader = Arc::clone(&pool);
        let (read, reads) = std::sync::mpsc::channel();
        std::thread::spawn(move || read.send(reader.machines()).unwrap());
        let during = reads
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("reader waited on the stalled registry write");
        assert_ne!(during[0].machine.label, "Renamed", "unsaved state is never installed");
        release.send(()).unwrap();
        runtime.block_on(write).unwrap().unwrap();
        assert_eq!(pool.machines()[0].machine.label, "Renamed");
        assert_eq!(
            Registry::load(tmp.path().join("machines.json")).unwrap().machines()[0].label,
            "Renamed"
        );
        runtime.block_on(pool.shutdown());
    }

    /// A failed save leaves the installed list unchanged.
    #[test]
    fn failed_registry_write_installs_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let dir = tmp.path().join("registry");
        std::fs::create_dir(&dir).unwrap();
        let pool = test_pool(&dir, &runtime);
        let before = pool.machines()[0].machine.label.clone();
        // A directory at the atomic-write destination rejects rename even as root.
        let path = dir.join("machines.json");
        let saved = dir.join("machines.saved.json");
        std::fs::rename(&path, &saved).unwrap();
        std::fs::create_dir(&path).unwrap();
        let result = runtime.block_on(pool.update(THIS_DEVICE, "Renamed"));
        assert_eq!(result.unwrap_err().code, "registry.io");
        assert_eq!(pool.machines()[0].machine.label, before);
        assert_eq!(Registry::load(&saved).unwrap().machines()[0].label, before);
        runtime.block_on(pool.shutdown());
    }
}
