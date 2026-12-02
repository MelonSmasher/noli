use super::*;
use noli_protocol::*;
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use noli_platform::ipc::{Endpoint, LocalReadHalf, LocalWriteHalf};
use std::sync::atomic::AtomicBool;

/// The writer half of the bridge connection (a Unix socket or named pipe).
type OwnedWriteHalf = LocalWriteHalf;

/// The bridge accepts authenticated frames of at most 1 MiB, so every frame
/// Noli writes stays under this.
const LIMIT: usize = 1024 * 1024;
/// What the bridge can send in one frame: it ends the connection once its
/// outbound queue would exceed 8 MiB. A full `agents.list` (one row per
/// retained child, including persisted ones) grows with the session and
/// passed 1 MiB at about a thousand children.
const READ_LIMIT: usize = 8 * LIMIT;
/// UTF-8 budget of one `history.entries` page; with its envelope the frame
/// stays under [`LIMIT`].
const HISTORY_PAGE_BYTES: u64 = 512 * 1024;

/// One `history.entries` page: whole entries, or a slice of one entry's JSON.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct HistoryPage {
    session_id: String,
    pub leaf_id: Option<String>,
    pub entries: Vec<Value>,
    #[serde(default)]
    pub partial: Option<HistoryFragment>,
    pub more: bool,
}

/// UTF-16 units `offset..offset + text` of an entry's `total`-unit JSON text.
#[derive(Debug, Deserialize)]
pub(super) struct HistoryFragment {
    pub id: String,
    pub offset: u64,
    pub total: u64,
    pub text: String,
}
type Response = oneshot::Sender<Result<Value, AgentError>>;
#[derive(Debug)]
struct Connection {
    /// `None` once a write failed: the connection is dead and never written again.
    writer: tokio::sync::Mutex<Option<OwnedWriteHalf>>,
    pending: Mutex<HashMap<u64, Response>>,
    session: Mutex<String>,
    generation: AtomicU64,
    /// Set when the connection is invalidated; the fast path never reuses it.
    closed: AtomicBool,
    /// Stops the reader, which then tears the connection down.
    close: Notify,
    /// OMP sessions announced on this connection for its bound root (the
    /// root plus children named under an announced parent): facts for any
    /// other session never reach the gateway.
    producers: Mutex<(String, std::collections::HashSet<String>)>,
}
impl Connection {
    /// Invalidates the connection on every platform, without relying on the
    /// transport's half-close (a named pipe has none): the reader stops,
    /// dropping the read half, clears the bridge's slot, marks controls not
    /// ready and fails pending requests, so the next request reconnects.
    fn invalidate(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.close.notify_one();
        }
    }
    /// Writes one frame. Any failure is fatal: the writer is dropped and the
    /// connection invalidated.
    async fn write(&self, frame: &Value) -> Result<(), AgentError> {
        let mut writer = self.writer.lock().await;
        let Some(stream) = writer.as_mut() else {
            return Err(transport("Bridge connection closed"));
        };
        let result = write_frame(stream, frame).await;
        if result.is_err() {
            *writer = None;
            drop(writer);
            self.invalidate();
        }
        result
    }
}
pub(super) struct Bridge {
    dir: tempfile::TempDir,
    token: String,
    /// Current connection; held only for short slot reads and swaps.
    connection: Mutex<Option<Arc<Connection>>>,
    /// Single-flight for slow connection work (socket connect, hello, session
    /// adoption, control loading). Callers with a ready connection never wait on it.
    connecting: tokio::sync::Mutex<()>,
    next: AtomicU64,
    state: Mutex<BridgeState>,
    gateway: Mutex<Option<Arc<dyn GatewayBinding>>>,
    lease: Mutex<Option<Arc<dyn GatewayLease>>>,
}
#[derive(Default)]
struct BridgeState {
    generation: u64,
    controls_revision: u64,
    controls: Option<AgentsListResult>,
    work: Option<WorkState>,
    work_running: bool,
    work_revision: u64,
    work_waiters: Vec<oneshot::Sender<Result<(), AgentError>>>,
}
impl std::fmt::Debug for Bridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bridge").finish_non_exhaustive()
    }
}
fn transport(message: impl Into<String>) -> AgentError {
    AgentError::Transport {
        message: message.into(),
    }
}
fn unavailable() -> AgentError {
    AgentError::Capability {
        message: "Child bridge is unavailable; native root chat remains available.".into(),
    }
}
/// The bridge vocabularies read a value they don't know as `unknown`, so
/// clients keep reading newer servers. This server pins its bridge, so such a
/// value means a mismatched bridge: it is refused here rather than acted on,
/// or persisted, as `unknown`. A null or missing field is the type's to judge.
pub(crate) fn known_vocabulary<T: serde::de::DeserializeOwned + serde::Serialize>(
    raw: &Value,
    what: &str,
) -> Result<(), AgentError> {
    if raw.is_null() {
        return Ok(());
    }
    let read = serde_json::from_value::<T>(raw.clone()).ok().and_then(|value| serde_json::to_value(value).ok());
    if read.as_ref() == Some(raw) {
        Ok(())
    } else {
        Err(transport(format!("Bridge sent {what} {raw}, which this server doesn't know")))
    }
}
/// Every capability's API version and reason is one this server knows. No
/// bridge API is called `unknown`: that is only a client's reading.
fn known_capabilities(raw: &Value) -> Result<(), AgentError> {
    for (name, capability) in raw.as_object().into_iter().flatten() {
        let api = &capability["api"];
        if api == "unknown" {
            return Err(transport(format!("Bridge sent capability {name} API {api}, which this server doesn't know")));
        }
        known_vocabulary::<BridgeApi>(api, &format!("capability {name} API"))?;
        known_vocabulary::<BridgeReason>(&capability["reason"], &format!("capability {name} reason"))?;
    }
    Ok(())
}
fn known_row(raw: &Value) -> Result<(), AgentError> {
    known_vocabulary::<ChildKind>(&raw["kind"], "child kind")?;
    known_vocabulary::<ChildState>(&raw["state"], "child state")
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    id: String,
    name: String,
    kind: ChildKind,
    parent_id: Option<String>,
    state: ChildState,
    live: bool,
    streaming: bool,
    activity: Option<String>,
    definition: Option<String>,
    created_at: f64,
    last_activity: f64,
    model: Option<String>,
    effort: Option<String>,
    requests: Option<u64>,
    context_tokens: Option<u64>,
    context_window: Option<u64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    session_cost: Option<f64>,
    cost_total: Option<f64>,
    cost_task_results: Option<f64>,
    cost_advisors: Option<f64>,
    cost_subscription: Option<bool>,
    cost_advisor_subscription: Option<bool>,
    tokens_per_second: Option<f64>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireWork {
    settled: bool,
    streaming: bool,
    admitted_submission: bool,
    queued: u32,
    hidden_queued: u32,
    pending_async_work: bool,
    jobs: Vec<WireJob>,
    undelivered_results: u32,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireJob {
    id: String,
    kind: JobKind,
    label: String,
    started_at: f64,
    agent_id: Option<String>,
}
impl WireWork {
    fn state(self) -> WorkState {
        WorkState {
            settled: self.settled,
            streaming: self.streaming,
            admitted_submission: self.admitted_submission,
            queued: self.queued,
            hidden_queued: self.hidden_queued,
            pending_async_work: self.pending_async_work,
            jobs: self
                .jobs
                .into_iter()
                .map(|job| BackgroundJob {
                    id: job.id,
                    kind: job.kind,
                    label: job.label,
                    started_ms: job.started_at as u64,
                    agent_id: job.agent_id,
                })
                .collect(),
            undelivered_results: self.undelivered_results,
        }
    }
}
impl Row {
    fn view(self) -> SubagentInfo {
        SubagentInfo {
            id: self.id,
            agent: self.name,
            description: self.activity,
            status: format!("{:?}", self.state).to_lowercase(),
            task: None,
            current_tool: None,
            last_intent: None,
            tool_count: 0,
            tokens: 0,
            cost: 0.0,
            duration_ms: 0,
            state: self.state,
            kind: self.kind,
            live: self.live,
            streaming: self.streaming,
            definition: self.definition,
            parent_id: self.parent_id,
            created_at: self.created_at as u64,
            last_activity: self.last_activity as u64,
            model: self.model,
            effort: self.effort,
            requests: self.requests,
            context_tokens: self.context_tokens,
            context_window: self.context_window,
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            session_cost: self.session_cost.filter(|v| v.is_finite() && *v >= 0.0),
            cost_total: self.cost_total.filter(|v| v.is_finite() && *v >= 0.0),
            cost_task_results: self.cost_task_results.filter(|v| v.is_finite() && *v >= 0.0),
            cost_advisors: self.cost_advisors.filter(|v| v.is_finite() && *v >= 0.0),
            cost_subscription: self.cost_subscription,
            cost_advisor_subscription: self.cost_advisor_subscription,
            tokens_per_second: self
                .tokens_per_second
                .filter(|v| v.is_finite() && *v >= 0.0),
        }
    }
}
impl Bridge {
    pub fn create() -> Result<Self, AgentError> {
        // A short Unix socket path: macOS's $TMPDIR is long enough to reach
        // the sun_path limit. Windows names the pipe by a hash of the path.
        let parent = if cfg!(unix) { std::path::PathBuf::from("/tmp") } else { std::env::temp_dir() };
        let dir = tempfile::Builder::new()
            .prefix("noli-")
            .tempdir_in(parent)
            .map_err(|e| transport(e.to_string()))?;
        noli_platform::fs::set_private(dir.path()).map_err(|e| transport(e.to_string()))?;
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| transport(e.to_string()))?;
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let mut bootstrap = noli_platform::fs::PrivateOpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.path().join("bridge-bootstrap.token"))
            .map_err(|_| transport("Cannot create private bridge bootstrap"))?;
        std::io::Write::write_all(&mut bootstrap, token.as_bytes())
            .map_err(|_| transport("Cannot write private bridge bootstrap"))?;
        Ok(Self {
            dir,
            token,
            connection: Mutex::new(None),
            connecting: tokio::sync::Mutex::new(()),
            next: AtomicU64::new(1),
            state: Mutex::new(BridgeState::default()),
            gateway: Mutex::new(None),
            lease: Mutex::new(None),
        })
    }
    pub fn directory(&self) -> &std::path::Path {
        self.dir.path()
    }
    pub fn set_gateway(&self, binding: Option<Arc<dyn GatewayBinding>>) {
        *self.gateway.lock() = binding;
    }
    pub fn gateway_required(&self) -> bool {
        self.gateway.lock().is_some()
    }
    /// The OMP process exited: release its lease, then end the binding's
    /// process-scoped state.
    pub fn revoke_gateway(&self) {
        self.lease.lock().take();
        let _ = std::fs::remove_file(self.dir.path().join("bridge-bootstrap.token"));
        let binding = self.gateway.lock().clone();
        if let Some(binding) = binding { binding.process_exited(); }
    }
    pub async fn ensure_bound(
        self: &Arc<Self>,
        rpc: &Arc<Rpc>,
        session: &str,
    ) -> Result<(), AgentError> {
        let connection = self.connect(rpc, session).await?;
        self.request_on(&connection, "gateway.ready", json!({}), false)
            .await?;
        if self.lease.lock().is_none() {
            return Err(transport("Gateway session is not bound"));
        }
        Ok(())
    }
    async fn bind_gateway(
        &self,
        rpc: &Rpc,
        connection: &Connection,
        frame: &Value,
    ) -> Result<Value, AgentError> {
        let session = frame["params"]["sessionId"]
            .as_str()
            .ok_or_else(|| transport("Missing gateway session"))?;
        let binding = self
            .gateway
            .lock()
            .clone()
            .ok_or_else(|| transport("Gateway is not configured"))?;
        if rpc.state.lock().session_id.as_deref() != Some(session) || *rpc.exited.borrow()
            || connection.closed.load(Ordering::Acquire)
        {
            return Err(transport("Gateway session is stale"));
        }
        let generation = self.state.lock().generation;
        let lease = binding.bind(session).await?;
        let native = rpc.state.lock();
        let state = self.state.lock();
        if native.session_id.as_deref() != Some(session) || native.closed.is_some()
            || *rpc.exited.borrow() || connection.closed.load(Ordering::Acquire)
            || state.generation != generation
        {
            return Err(transport("Gateway session changed during bind"));
        }
        let result = json!({"token": lease.token(), "expires_ms": lease.expires_ms()});
        *self.lease.lock() = Some(Arc::from(lease));
        // Install all ownership together: a disconnect after bind must revoke
        // this lease even before the session.adopt response reaches its waiter.
        *connection.session.lock() = session.into();
        connection.generation.store(generation, Ordering::Release);
        Ok(result)
    }
    /// Protocol-2 out-of-band facts: `gateway.request.register` and the
    /// `producer.*` events. The frame must arrive on this native session's
    /// current, bound connection; the gateway validates the facts themselves.
    fn gateway_fact(&self, rpc: &Rpc, connection: &Connection, frame: &Value) -> Result<Value, AgentError> {
        let method = frame["method"].as_str().ok_or_else(|| transport("Invalid gateway fact"))?;
        let params = frame["params"].as_object().ok_or_else(|| transport("Invalid gateway fact"))?;
        let snapshot = || -> Result<(u64, Arc<dyn GatewayLease>, String), AgentError> {
            // Same native -> state -> lease order as disconnect/reset. No
            // guard escapes this bounded snapshot or spans entropy acquisition.
            let native = rpc.state.lock();
            let state = self.state.lock();
            let session = native.session_id.as_deref().ok_or_else(|| transport("Gateway request session is stale"))?;
            if native.closed.is_some() || *rpc.exited.borrow()
                || connection.closed.load(Ordering::Acquire)
                || connection.session.lock().as_str() != session
                || connection.generation.load(Ordering::Acquire) != state.generation
            { return Err(transport("Gateway request session is stale")); }
            let lease = self.lease.lock().clone().ok_or_else(|| transport("Gateway session is not bound"))?;
            Ok((state.generation, lease, session.to_owned()))
        };
        let (generation, lease, root) = snapshot()?;
        let omp_session = params.get("ompSessionId").and_then(Value::as_str)
            .ok_or_else(|| transport("Missing gateway fact session"))?;
        // The root, or a session already announced under it on this connection.
        let known = |session: &str| {
            let mut producers = connection.producers.lock();
            if producers.0 != root { *producers = (root.clone(), Default::default()); }
            session == root || producers.1.contains(session)
        };
        let result = if method == "gateway.request.register" {
            if params.len() != 2 || !params.contains_key("facts") { return Err(transport("Invalid gateway request registration")); }
            if !known(omp_session) { return Err(transport("Unknown gateway request session")); }
            json!({"requestReference": lease.register_request(omp_session, &params["facts"])?})
        } else {
            let parent = params.get("parentOmpSessionId").and_then(Value::as_str);
            let admitted = if method == "producer.session" {
                if omp_session == root { parent.is_none() } else { parent.is_some_and(known) }
            } else { known(omp_session) };
            if !admitted { return Err(transport("Unknown gateway producer session")); }
            lease.producer_event(method, &frame["params"])?;
            if method == "producer.session" && omp_session != root {
                connection.producers.lock().1.insert(omp_session.to_owned());
            }
            json!({})
        };
        let (current_generation, current_lease, _) = snapshot()?;
        if generation != current_generation || !Arc::ptr_eq(&lease, &current_lease) {
            return Err(transport("Gateway lease changed during registration"));
        }
        Ok(result)
    }
    /// Explicit development override; production uses OMP's registered plugin.
    pub fn extension() -> Option<PathBuf> {
        std::env::var_os("NOLI_OMP_BRIDGE_EXTENSION").map(PathBuf::from)
    }
    pub fn env(&self) -> Vec<(String, String)> {
        vec![
            (
                "NOLI_BRIDGE_DIR".into(),
                self.dir.path().to_string_lossy().into_owned(),
            ),
            (
                "NOLI_BRIDGE_TOKEN_FILE".into(),
                self.dir
                    .path()
                    .join("bridge-bootstrap.token")
                    .to_string_lossy()
                    .into_owned(),
            ),
        ]
    }
    /// Whether `c` belongs to `session` at the current bridge generation, and whether
    /// controls are loaded. Lock order: the connection's session guard is released
    /// before `state` is taken, so no path nests the two.
    fn current(&self, c: &Connection, session: &str) -> (bool, bool) {
        if c.closed.load(Ordering::Acquire) {
            return (false, false);
        }
        let same_session = c.session.lock().as_str() == session;
        let state = self.state.lock();
        (same_session && state.generation == c.generation.load(Ordering::Acquire), state.controls.is_some())
    }
    /// The ready connection for `session`, if no RPC is needed to use it.
    fn ready(&self, session: &str) -> Option<Arc<Connection>> {
        let c = self.connection.lock().clone()?;
        (self.current(&c, session) == (true, true)).then_some(c)
    }
    async fn connect(
        self: &Arc<Self>,
        rpc: &Arc<Rpc>,
        session: &str,
    ) -> Result<Arc<Connection>, AgentError> {
        if let Some(c) = self.ready(session) {
            return Ok(c);
        }
        let _connecting = self.connecting.lock().await;
        let existing = self.connection.lock().clone();
        if let Some(c) = existing {
            let (current, controls) = self.current(&c, session);
            if current {
                if !controls {
                    self.load_controls(rpc, &c, None).await?;
                }
                return Ok(c);
            }
            if !c.closed.load(Ordering::Acquire) && self.gateway_required() {
                self.request_on(&c, "session.adopt", json!({"sessionId": session}), false)
                    .await?;
                let native = rpc.state.lock();
                let state = self.state.lock();
                if native.session_id.as_deref() != Some(session) || native.closed.is_some()
                    || *rpc.exited.borrow() || c.closed.load(Ordering::Acquire)
                { return Err(transport("Bridge session changed during adoption")); }
                *c.session.lock() = session.into();
                c.generation.store(state.generation, Ordering::Release);
                return Ok(c);
            }
            let mut slot = self.connection.lock();
            if slot.as_ref().is_some_and(|current| Arc::ptr_eq(current, &c)) {
                *slot = None;
            }
        }
        let endpoint = Endpoint::new(
            self.dir
                .path()
                .join(format!("omp-{}.sock", rpc.pid.ok_or_else(unavailable)?)),
        );
        // OMP creates the socket during startup; poll with bounded backoff.
        let socket = tokio::time::timeout(Duration::from_secs(3), async {
            let mut delay = Duration::from_millis(10);
            loop {
                match noli_platform::ipc::connect(&endpoint).await {
                    Ok(s) => break Ok(s),
                    Err(_) if !*rpc.exited.borrow() => {
                        tokio::time::sleep(delay).await;
                        delay = (delay * 2).min(Duration::from_millis(200));
                    }
                    Err(e) => break Err(transport(e.to_string())),
                }
            }
        })
        .await
        .map_err(|_| unavailable())??;
        let (reader, mut writer) = noli_platform::ipc::split(socket);
        let mut reader = BufReader::new(reader);
        let hello = json!({"id":0,"method":"hello","params":{"token":self.token}});
        write_frame(&mut writer, &hello).await?;
        let frame = tokio::time::timeout(Duration::from_secs(3), read_frame(&mut reader))
            .await
            .map_err(|_| unavailable())??;
        let result = response_result(&frame)?;
        if result["protocol"] != 1
            || result["pid"].as_u64() != rpc.pid.map(u64::from)
            || result["sessionId"].as_str() != Some(session)
        {
            return Err(transport(
                "Bridge hello requires protocol 1 and ownership of the current native session",
            ));
        }
        if self.gateway_required()
            && (result["capabilities"]["gateway.native.provenance"]["available"] != true
                || result["capabilities"]["gateway.native.provenance"]["api"]
                    != "native-provenance-v1")
        {
            return Err(transport("Update the Noli bridge: native Gateway provenance and OMP compaction support are required"));
        }
        let generation = {
            let native = rpc.state.lock();
            if native.session_id.as_deref() != Some(session) || native.closed.is_some() {
                return Err(transport("Bridge session changed during connection"));
            }
            let mut state = self.state.lock();
            state.generation += 1;
            state.controls = None;
            state.generation
        };
        let c = Arc::new(Connection {
            writer: tokio::sync::Mutex::new(Some(writer)),
            pending: Mutex::new(HashMap::new()),
            session: Mutex::new(session.into()),
            generation: AtomicU64::new(generation),
            closed: AtomicBool::new(false),
            close: Notify::new(),
            producers: Mutex::default(),
        });
        *self.connection.lock() = Some(c.clone());
        let weak = Arc::downgrade(self);
        let conn = c.clone();
        let native = Arc::downgrade(rpc);
        tokio::spawn(async move {
            loop {
                let frame = tokio::select! {
                    biased;
                    () = conn.close.notified() => Err(transport("Bridge connection closed after a failed write")),
                    frame = read_frame(&mut reader) => frame,
                };
                let frame = match frame {
                    Ok(f) => f,
                    Err(e) => {
                        if let (Some(bridge), Some(rpc)) = (weak.upgrade(), native.upgrade()) {
                            bridge.disconnected(&rpc, &conn);
                        }
                        for (_, tx) in conn.pending.lock().drain() {
                            let _ = tx.send(Err(transport(e.to_string())));
                        }
                        break;
                    }
                };
                if frame["type"] == "request" && matches!(frame["method"].as_str(), Some("gateway.bind" | "gateway.request.register" | "producer.session" | "producer.branch" | "producer.compaction")) {
                    if let (Some(bridge), Some(rpc)) = (weak.upgrade(), native.upgrade()) {
                        let result = if frame["method"] == "gateway.bind" {
                            bridge.bind_gateway(&rpc, &conn, &frame).await
                        } else {
                            bridge.gateway_fact(&rpc, &conn, &frame)
                        };
                        let reply = match result {
                            Ok(result) => {
                                json!({"type":"response", "id":frame["id"], "ok":true, "result":result})
                            }
                            Err(_) => {
                                json!({"type":"response", "id":frame["id"], "ok":false, "error":{"code":"stale_session", "message":"Gateway binding is unavailable for this session"}})
                            }
                        };
                        let _ = conn.write(&reply).await;
                    }
                    continue;
                }
                if frame["type"] == "response" {
                    if let Some(id) = frame["id"].as_u64()
                        && let Some(tx) = conn.pending.lock().remove(&id)
                    {
                        let _ = tx.send(response_result(&frame));
                    }
                } else if frame["sessionId"].as_str() == Some(conn.session.lock().as_str())
                    && let (Some(bridge), Some(rpc)) = (weak.upgrade(), native.upgrade())
                {
                    if *rpc.exited.borrow() {
                        break;
                    }
                    bridge.event(&rpc, &conn, &frame);
                }
            }
            if let Some(bridge) = weak.upgrade() {
                if let Some(rpc) = native.upgrade() {
                    bridge.disconnected(&rpc, &conn);
                }
                let mut slot = bridge.connection.lock();
                if slot
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &conn))
                {
                    *slot = None;
                }
            }
        });
        self.load_controls(rpc, &c, None).await?;
        Ok(c)
    }
    fn disconnected(&self, rpc: &Rpc, connection: &Connection) {
        let _native = rpc.state.lock();
        let mut state = self.state.lock();
        if state.generation != connection.generation.load(Ordering::Acquire) {
            return;
        }
        // Revoke the lease, not the process bootstrap file: reconnect still
        // authenticates this process. Final exit/drop owns filesystem cleanup.
        self.lease.lock().take();
        state.generation += 1;
        if let Some(mut controls) = state.controls.take() {
            for capability in controls.capabilities.values_mut() {
                capability.available = false;
                capability.reason = Some(BridgeReason::NotReady);
                capability.detail = "Bridge connection closed; reconnecting".into();
            }
            rpc.emit(ext(ExtEvent::OmpAgentControls { controls }));
        }
        state.work = None;
        rpc.emit(ext(ExtEvent::OmpWork { work: None }));
        rpc.refresh_state();
    }
    pub async fn request(
        self: &Arc<Self>,
        rpc: &Arc<Rpc>,
        method: &str,
        params: Value,
        long: bool,
    ) -> Result<Value, AgentError> {
        let c = self.current_connection(rpc).await?;
        self.request_on(&c, method, params, long).await
    }
    /// The connection for the native session this process serves. It costs
    /// no native round trip: the adapter tracks that session
    /// (`RpcState::session_id`, set by the handshake and every session
    /// change), `hello` and `session.adopt` confirm it whenever the
    /// connection is (re)bound, the bridge refuses a frame naming a session it
    /// no longer serves (`stale_session`), and readers re-check generation and
    /// session after each reply. A `get_state` here queued every bridge read
    /// behind OMP's stdout and its costliest command (#167).
    async fn current_connection(
        self: &Arc<Self>,
        rpc: &Arc<Rpc>,
    ) -> Result<Arc<Connection>, AgentError> {
        let session = {
            let native = rpc.state.lock();
            if let Some(reason) = &native.closed {
                return Err(transport(reason.clone()));
            }
            native.session_id.clone().ok_or_else(unavailable)?
        };
        self.connect(rpc, &session).await
    }
    async fn request_on(
        &self,
        c: &Arc<Connection>,
        method: &str,
        mut params: Value,
        long: bool,
    ) -> Result<Value, AgentError> {
        if method != "goal.budget" && let Some(fields) = params.as_object_mut() {
            fields.retain(|_, value| !value.is_null());
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        c.pending.lock().insert(id, tx);
        let request =
            json!({"id":id,"method":method,"sessionId":c.session.lock().as_str(),"params":params});
        let guard = Pending {
            connection: c.clone(),
            id,
        };
        // A dedicated writer task completes each frame even if its caller is
        // cancelled. A failed write invalidates the connection before the
        // pending requests fail, so their retries reconnect.
        let sender = c.clone();
        tokio::spawn(async move {
            if let Err(e) = sender.write(&request).await {
                for (_, tx) in sender.pending.lock().drain() {
                    let _ = tx.send(Err(transport(e.to_string())));
                }
            }
        });
        let result = tokio::time::timeout(
            if long {
                Duration::from_secs(3600)
            } else {
                Duration::from_secs(10)
            },
            rx,
        )
        .await
        .map_err(|_| transport("Bridge request timed out; delivery may have occurred"))?
        .map_err(|_| transport("Bridge connection closed"))?;
        drop(guard);
        result
    }
    pub async fn list(
        self: &Arc<Self>,
        rpc: &Arc<Rpc>,
        persisted: Option<bool>,
    ) -> Result<AgentsListResult, AgentError> {
        let c = self.current_connection(rpc).await?;
        self.load_controls(rpc, &c, persisted).await
    }
    pub async fn output(
        self: &Arc<Self>,
        rpc: &Arc<Rpc>,
        agent_id: String,
        offset: Option<u64>,
        limit: Option<u32>,
        snapshot: Option<String>,
    ) -> Result<(AgentOutput, Option<String>), AgentError> {
        if agent_id.is_empty()
            || agent_id.len() > 512
            || limit.is_some_and(|n| n == 0 || n > 500)
            || offset.is_some_and(|n| n > 9_007_199_254_740_991)
            || snapshot.as_ref().is_some_and(|revision| revision.is_empty() || revision.len() > 256)
        {
            return Err(AgentError::Child {
                code: "bad_request".into(),
                message: "Invalid transcript page bounds".into(),
            });
        }
        let c = self.current_connection(rpc).await?;
        {
            let state = self.state.lock();
            let capability = state
                .controls
                .as_ref()
                .and_then(|controls| controls.capabilities.get("agents.output"));
            if !capability.is_some_and(|capability| capability.available) {
                return Err(AgentError::Capability {
                    message: match capability {
                        Some(capability) => format!(
                            "agents.output unavailable ({:?}): {}",
                            capability.reason, capability.detail
                        ),
                        None => {
                            "agents.output unavailable: bridge does not advertise support".into()
                        }
                    },
                });
            }
        }
        // Read retained transcript pages with `revision` or `snapshot_expired`.
        let mut params = json!({"agentId": agent_id, "offset": offset, "limit": limit});
        if let Some(snapshot) = snapshot {
            params["revision"] = serde_json::Value::String(snapshot);
        }
        let value = self.request_on(&c, "agents.output", params, false).await?;
        // Every page identifies the whole transcript it was cut from.
        let revision = match value.get("revision") {
            Some(serde_json::Value::String(revision))
                if !revision.is_empty() && revision.len() <= 256 =>
            {
                Some(revision.clone())
            }
            _ => return Err(transport("Bridge returned an invalid transcript revision")),
        };
        let output: AgentOutput =
            serde_json::from_value(value).map_err(|e| transport(e.to_string()))?;
        let text_units = output.text.encode_utf16().count();
        let invalid_spans = output.spans.len() > limit.unwrap_or(200) as usize
            || output
                .spans
                .iter()
                .any(|span| span.start > span.end || span.end as usize > text_units)
            || output
                .spans
                .windows(2)
                .any(|pair| pair[0].end > pair[1].start);
        if output.agent_id != agent_id
            || invalid_spans
            || output.text.len() > 64 * 1024
            || output.text.split('\n').count() > limit.unwrap_or(200) as usize
            || output.next_offset.is_some_and(|n| {
                n == 0 || n > 9_007_199_254_740_991 || offset.is_some_and(|end| n >= end)
            })
        {
            return Err(transport("Bridge returned an invalid transcript page"));
        }
        let native = rpc.state.lock();
        if self.state.lock().generation != c.generation.load(Ordering::Acquire)
            || native.session_id.as_deref() != Some(c.session.lock().as_str())
            || native.closed.is_some()
        {
            return Err(transport("Bridge session changed during transcript read"));
        }
        Ok((output, revision))
    }
    /// One page of the root session's append history from the protocol-1
    /// omp-noli bridge (`history.entries`), after `since` and, inside an entry
    /// larger than a page, from UTF-16 `offset` of its JSON text. `None` when
    /// the bridge does not advertise the method, so history falls back to
    /// OMP's unpaged `get_entries`.
    pub async fn history_entries(
        self: &Arc<Self>,
        rpc: &Arc<Rpc>,
        since: Option<&str>,
        offset: u64,
    ) -> Result<Option<HistoryPage>, AgentError> {
        let c = self.current_connection(rpc).await?;
        {
            let state = self.state.lock();
            match state.controls.as_ref().map(|controls| controls.capabilities.get("history.entries")) {
                None => return Err(transport("Bridge controls are not loaded")),
                Some(None) => return Ok(None),
                Some(Some(capability)) if !capability.available => {
                    return Err(AgentError::Capability {
                        message: format!("history.entries unavailable ({:?}): {}", capability.reason, capability.detail),
                    });
                }
                Some(Some(_)) => {}
            }
        }
        let params = json!({"since": since, "offset": (offset > 0).then_some(offset), "maxBytes": HISTORY_PAGE_BYTES});
        let value = self.request_on(&c, "history.entries", params, false).await?;
        let page: HistoryPage = serde_json::from_value(value).map_err(|e| transport(format!("Bridge returned an invalid history page: {e}")))?;
        let invalid_fragment = page.partial.as_ref().is_some_and(|fragment| {
            !page.entries.is_empty()
                || fragment.offset != offset
                || fragment.text.is_empty()
                || fragment.offset.saturating_add(fragment.text.encode_utf16().count() as u64) > fragment.total
        });
        if invalid_fragment || (offset > 0 && page.partial.is_none()) || page.session_id != *c.session.lock() {
            return Err(transport("Bridge returned an invalid history page"));
        }
        let native = rpc.state.lock();
        if self.state.lock().generation != c.generation.load(Ordering::Acquire)
            || native.session_id.as_deref() != Some(page.session_id.as_str())
            || native.closed.is_some()
        {
            return Err(transport("Bridge session changed during history read"));
        }
        Ok(Some(page))
    }
    async fn load_controls(
        &self,
        rpc: &Rpc,
        c: &Arc<Connection>,
        persisted: Option<bool>,
    ) -> Result<AgentsListResult, AgentError> {
        loop {
            let revision = self.state.lock().controls_revision;
            let caps = self
                .request_on(c, "capabilities.get", json!({}), false)
                .await?;
            known_capabilities(&caps["capabilities"])?;
            let capabilities: BridgeCapabilities =
                serde_json::from_value(caps["capabilities"].clone())
                    .map_err(|e| transport(e.to_string()))?;
            let definitions = if capabilities
                .get("definitions.list")
                .is_some_and(|c| c.available)
            {
                match self
                    .request_on(c, "definitions.list", json!({}), false)
                    .await
                {
                    Ok(defs) => {
                        for definition in defs["definitions"].as_array().into_iter().flatten() {
                            known_vocabulary::<DefinitionSource>(&definition["source"], "definition source")?;
                        }
                        serde_json::from_value(defs["definitions"].clone())
                            .map_err(|e| transport(e.to_string()))?
                    }
                    Err(AgentError::Child { code, .. }) if code == "capability_unavailable" => {
                        Vec::new()
                    }
                    Err(e) => return Err(e),
                }
            } else {
                Vec::new()
            };
            let (agents, discovery) =
                if capabilities.get("agents.list").is_some_and(|c| c.available) {
                    let value = self
                        .request_on(c, "agents.list", json!({"persisted":persisted}), false)
                        .await?;
                    for row in value["agents"].as_array().into_iter().flatten() {
                        known_row(row)?;
                    }
                    known_vocabulary::<DiscoveryStatus>(&value["discovery"]["status"], "discovery status")?;
                    known_vocabulary::<DiscoveryReason>(&value["discovery"]["reason"], "discovery reason")?;
                    let rows: Vec<Row> = serde_json::from_value(value["agents"].clone())
                        .map_err(|e| transport(e.to_string()))?;
                    (
                        rows.into_iter().map(Row::view).collect(),
                        serde_json::from_value(value["discovery"].clone())
                            .map_err(|e| transport(e.to_string()))?,
                    )
                } else {
                    (
                        Vec::new(),
                        DiscoveryReport {
                            status: DiscoveryStatus::Unavailable,
                            reason: Some(DiscoveryReason::CapabilityUnavailable),
                            detail: "Agent registry capability unavailable".into(),
                            restored: Vec::new(),
                            pending: Vec::new(),
                        },
                    )
                };
            let mut controls = AgentsListResult {
                agents,
                capabilities,
                discovery,
                definitions,
            };
            let native = rpc.state.lock();
            let mut state = self.state.lock();
            if state.generation != c.generation.load(Ordering::Acquire)
                || native.session_id.as_deref() != Some(c.session.lock().as_str())
                || native.closed.is_some()
            {
                return Err(transport("Bridge connection changed during roster read"));
            }
            if state.controls_revision != revision {
                continue;
            }
            Self::merge_progress(&native, &mut controls);
            state.controls_revision += 1;
            state.controls = Some(controls.clone());
            rpc.emit(ext(ExtEvent::OmpAgentControls {
                controls: controls.clone(),
            }));
            return Ok(controls);
        }
    }
    /// Coalesces wakes, including the last settled wake, into a fresh read.
    /// The worker retains ownership through publication and validates both
    /// native status/session and bridge connection generations.
    pub fn refresh_work(self: &Arc<Self>, rpc: &Arc<Rpc>) {
        self.schedule_work(rpc, None);
    }
    pub async fn synchronize_work(self: &Arc<Self>, rpc: &Arc<Rpc>) -> Result<(), AgentError> {
        let (tx, rx) = oneshot::channel();
        self.schedule_work(rpc, Some(tx));
        rx.await
            .map_err(|_| transport("Bridge reconciliation stopped"))?
    }
    fn schedule_work(
        self: &Arc<Self>,
        rpc: &Arc<Rpc>,
        waiter: Option<oneshot::Sender<Result<(), AgentError>>>,
    ) {
        let mut state = self.state.lock();
        state.work_revision += 1;
        if let Some(waiter) = waiter {
            state.work_waiters.push(waiter);
        }
        if state.work_running {
            return;
        }
        state.work_running = true;
        let bridge = Arc::clone(self);
        let rpc = Arc::clone(rpc);
        tokio::spawn(async move {
            loop {
                let connection = bridge.current_connection(&rpc).await;
                let (epoch, generation, revision) = {
                    let native = rpc.state.lock();
                    let state = bridge.state.lock();
                    (native.status_epoch, state.generation, state.work_revision)
                };
                let result = match &connection {
                    Ok(c) => bridge
                        .request_on(c, "work.get", json!({}), false)
                        .await
                        .and_then(|value| {
                            serde_json::from_value::<WireWork>(value)
                                .map(WireWork::state)
                                .map_err(|error| transport(error.to_string()))
                        }),
                    Err(error) => Err(error.clone()),
                };
                let native = rpc.state.lock();
                let mut state = bridge.state.lock();
                let current = native.closed.is_none() && !*rpc.exited.borrow();
                let stale = native.status_epoch != epoch
                    || state.generation != generation
                    || connection.as_ref().is_ok_and(|c| {
                        c.generation.load(Ordering::Acquire) != generation
                            || native.session_id.as_deref() != Some(c.session.lock().as_str())
                    });
                if current && stale {
                    continue;
                }
                let result = if current {
                    result
                } else {
                    Err(transport("OMP exited"))
                };
                let work = result.as_ref().ok().cloned();
                if state.work != work {
                    state.work = work.clone();
                    rpc.emit(ext(ExtEvent::OmpWork { work }));
                }
                if current && state.work_revision != revision {
                    continue;
                }
                if let Err(error) = &result {
                    tracing::debug!(%error, "bridge work.get failed");
                }
                for waiter in state.work_waiters.drain(..) {
                    let _ = waiter.send(result.as_ref().map(|_| ()).map_err(Clone::clone));
                }
                state.work_running = false;
                break;
            }
        });
    }
    pub fn needs_reconcile(&self) -> bool {
        self.state.lock().controls.is_none()
    }
    pub fn reset_session(&self) {
        let mut state = self.state.lock();
        self.lease.lock().take();
        state.generation += 1;
        state.controls = None;
        state.work = None;
        state.work_revision += 1;
    }
    pub async fn cancel_job(
        self: &Arc<Self>,
        rpc: &Arc<Rpc>,
        job_id: String,
    ) -> Result<bool, AgentError> {
        let value = self
            .request(rpc, "work.cancel", json!({"jobId": job_id}), true)
            .await?;
        let cancelled = value["cancelled"]
            .as_bool()
            .ok_or_else(|| transport("work.cancel returned no result"))?;
        self.refresh_work(rpc);
        Ok(cancelled)
    }
    fn merge_progress(native: &RpcState, controls: &mut AgentsListResult) {
        for row in &mut controls.agents {
            if let Some(progress) = native.subagents.get(&row.id) {
                // Task outcomes are not session lifecycle: a failed task may be parked.
                // A new native task clears that outcome without reviving stale activity.
                if matches!(progress.status.as_str(), "completed" | "failed" | "aborted") {
                    row.status.clone_from(&progress.status);
                } else if matches!(row.status.as_str(), "completed" | "failed" | "aborted") {
                    row.status.clear();
                    row.status.push_str(match row.state {
                        ChildState::Running => "running",
                        ChildState::Idle => "idle",
                        ChildState::Parked => "parked",
                        ChildState::Terminated => "terminated",
                        ChildState::Unknown => "unknown",
                    });
                }
                row.task = progress.task.clone();
                row.current_tool = progress.current_tool.clone();
                row.last_intent = progress.last_intent.clone();
                row.tool_count = progress.tool_count;
                row.tokens = progress.tokens;
                row.cost = progress.cost;
                row.duration_ms = progress.duration_ms;
            }
        }
    }
    pub fn progress(&self, rpc: &Rpc) {
        let native = rpc.state.lock();
        let mut state = self.state.lock();
        if let Some(c) = state.controls.as_mut() {
            Self::merge_progress(&native, c);
            rpc.emit(ext(ExtEvent::OmpAgentControls {
                controls: c.clone(),
            }));
        }
    }
    fn event(&self, rpc: &Rpc, connection: &Connection, frame: &Value) {
        let native = rpc.state.lock();
        let mut state = self.state.lock();
        if state.generation != connection.generation.load(Ordering::Acquire)
            || native.session_id.as_deref() != Some(connection.session.lock().as_str())
            || native.closed.is_some()
        {
            return;
        }
        if !matches!(
            frame["event"].as_str(),
            Some("agent.changed" | "capabilities.changed")
        ) {
            return;
        }
        state.controls_revision += 1;
        let Some(c) = state.controls.as_mut() else {
            return;
        };
        match frame["event"].as_str() {
            Some("agent.changed") => {
                if known_row(&frame["agent"]).is_ok()
                    && let Ok(row) = serde_json::from_value::<Row>(frame["agent"].clone())
                {
                    let row = row.view();
                    if let Some(old) = c.agents.iter_mut().find(|a| a.id == row.id) {
                        *old = row;
                    } else {
                        c.agents.push(row);
                    }
                }
            }
            Some("capabilities.changed") => {
                if known_capabilities(&frame["capabilities"]).is_ok()
                    && let Ok(caps) = serde_json::from_value(frame["capabilities"].clone())
                {
                    c.capabilities = caps;
                }
            }
            _ => return,
        }
        Self::merge_progress(&native, c);
        rpc.emit(ext(ExtEvent::OmpAgentControls {
            controls: c.clone(),
        }));
    }
}
struct Pending {
    connection: Arc<Connection>,
    id: u64,
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.connection.pending.lock().remove(&self.id);
    }
}
async fn write_frame(writer: &mut OwnedWriteHalf, frame: &Value) -> Result<(), AgentError> {
    let mut bytes = serde_json::to_vec(frame).map_err(|e| transport(e.to_string()))?;
    if bytes.len() > LIMIT {
        return Err(AgentError::Input {
            message: "Bridge frame too large".into(),
        });
    }
    bytes.push(b'\n');
    tokio::time::timeout(Duration::from_secs(5), writer.write_all(&bytes))
        .await
        .map_err(|_| transport("Bridge write timed out"))?
        .map_err(|e| transport(e.to_string()))
}
async fn read_frame(
    reader: &mut BufReader<LocalReadHalf>,
) -> Result<Value, AgentError> {
    let mut bytes = Vec::new();
    loop {
        let buf = reader
            .fill_buf()
            .await
            .map_err(|e| transport(e.to_string()))?;
        if buf.is_empty() {
            return Err(transport("Bridge connection closed"));
        }
        let end = buf.iter().position(|b| *b == b'\n');
        let count = end.unwrap_or(buf.len());
        if bytes.len() + count > READ_LIMIT {
            return Err(transport("Bridge frame too large"));
        }
        bytes.extend_from_slice(&buf[..count]);
        reader.consume(count + usize::from(end.is_some()));
        if end.is_some() {
            // A large roster is not decoded on an async worker.
            if bytes.len() > 64 * 1024 {
                return tokio::task::spawn_blocking(move || serde_json::from_slice(&bytes))
                    .await
                    .map_err(|e| transport(e.to_string()))?
                    .map_err(|e| transport(e.to_string()));
            }
            return serde_json::from_slice(&bytes).map_err(|e| transport(e.to_string()));
        }
    }
}
fn response_result(frame: &Value) -> Result<Value, AgentError> {
    if frame["ok"] == true {
        Ok(frame["result"].clone())
    } else {
        let code = frame["error"]["code"].as_str().unwrap_or("internal");
        let message = frame["error"]["message"]
            .as_str()
            .unwrap_or("Bridge operation failed");
        Err(AgentError::Child {
            code: code.into(),
            message: message.into(),
        })
    }
}

#[cfg(test)]
#[path = "bridge_tests.rs"]
mod tests;
