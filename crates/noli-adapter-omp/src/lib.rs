//! OMP adapter: drives `omp --mode rpc-ui` (boundary A) through the Noli agent
//! protocol (boundary B).
//!
//! One [`OmpAdapter`] runs at most one OMP process at a time. A single reader
//! task owns OMP's stdout (reassembling protocol 2 `rpc_chunk` frames),
//! correlates responses by the adapter's own request IDs, and translates every
//! other frame into [`AgentEvent`]s. A history task keeps a `get_entries`
//! cursor and emits each new entry once. Events from every process the adapter
//! ever runs go to the same [`Agent::events`] fan-out, which ends only when the
//! adapter is dropped.
//!
//! Environment values passed to OMP are secrets and are never logged; OMP's
//! stderr is logged at debug level and never forwarded.

mod bridge;
mod catalog;
mod chunk;
mod forge_read_tools;
mod form_input;
mod model_roles_tools;
mod forge_watch_tools;
mod gateway;
mod notifications;
mod probe;
mod profile;
mod provider_env;
mod thread_control;
mod translate;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures::channel::mpsc as fmpsc;
use futures::stream::{self, BoxStream, StreamExt};
use noli_protocol::{
    AdapterInfo, Agent, AgentError, AgentEvent, ApprovalPolicy, Capabilities, Capability,
    CapabilityState, DeltaKind, ExtEvent, InputAnswer, InputKind, MessageRole, NativeMessageId,
    NativeRequestId, NativeSessionId, NativeSessionAction, NativeToolCallId, NoticeLevel, Operation, OperationResult,
    PROTOCOL_VERSION, ProviderId, QueueKind, ResumeHandle, SelectOption, SessionConfig,
    SessionStatus, SubagentInfo, TurnEnd, TurnError, TurnId, UnavailableReason,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Notify, mpsc, oneshot, watch};

pub use catalog::{Catalog, RoleInfo, read_catalog};
pub use gateway::{GatewayBinding, GatewayLease};
pub use probe::{ProbeResult, READINESS_EXTENSION, probe, probe_with_path};
pub use profile::{ProfileLauncher, run_preparation};
/// Upstream model-provider credential variable names (never service keys).
pub use provider_env::CREDENTIALS as PROVIDER_CREDENTIAL_ENV;
pub use provider_env::{model_provider_env_references, read_model_provider_config};

/// Finds an existing OMP executable without running it.
pub fn find_binary(
    binary: Option<&std::path::Path>,
    path: Option<OsString>,
) -> Result<PathBuf, String> {
    probe::resolve_binary(binary, path.or_else(|| std::env::var_os("PATH")))
}

use chunk::ChunkDecoder;
use translate::{owned, str_field, strings};

/// The OMP RPC protocol version the adapter negotiates after `ready`.
const OMP_RPC_PROTOCOL: u64 = 2;
/// Stop escalation (ARCHITECTURE.md section 6).
const ABORT_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_GRACE: Duration = Duration::from_secs(10);
const TERM_GRACE: Duration = Duration::from_secs(10);
/// How long OMP may linger after closing stdout before it is killed.
const EXIT_GRACE: Duration = Duration::from_secs(10);
/// How long to wait for the rest of stderr once OMP has exited.
const STDERR_GRACE: Duration = Duration::from_secs(1);

const NOT_RUNNING: &str = "not_running";
/// Agent definitions Noli installs as read-only reviewers. OMP still offers every
/// extension tool to a child whatever its definition's `tools:` list says, so the
/// adapter refuses forge writes from these by the definition name OMP reports in
/// its native subagent lifecycle.
pub const READ_ONLY_AGENTS: [&str; 4] = ["noli-reviewer", "noli-council-1", "noli-council-2", "noli-council-3"];
/// A Start or Resume that Stop cancelled before its process was published.
pub const STOPPED_DURING_STARTUP: &str = "stopped_during_startup";

/// Appended to OMP's system prompt at launch. Fixed text, so it never changes the
/// cached prefix within a session.
const FORGE_PROMPT: &str = concat!(include_str!("forge-links.md"), "\n\n", include_str!("forge-resources.md"), "\n\n", include_str!("native-tools.md"));

/// Timeouts for starting OMP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OmpConfig {
    /// How long OMP has to write its `ready` frame.
    pub ready_timeout: Duration,
    /// How long OMP has to answer each startup command (`get_state` included).
    pub state_timeout: Duration,
}

impl Default for OmpConfig {
    fn default() -> Self {
        // `get_state` within 10 seconds is the liveness rule (ARCHITECTURE.md section 6).
        Self {
            ready_timeout: Duration::from_secs(30),
            state_timeout: Duration::from_secs(10),
        }
    }
}

/// Event fan-out shared by every process generation.
#[derive(Debug, Default)]
struct Hub {
    inner: Mutex<HubInner>,
}

#[derive(Debug, Default)]
struct HubInner {
    closed: bool,
    subscribers: Vec<fmpsc::UnboundedSender<AgentEvent>>,
}

impl Hub {
    fn emit(&self, event: AgentEvent) {
        self.inner
            .lock()
            .subscribers
            .retain(|tx| tx.unbounded_send(event.clone()).is_ok());
    }

    fn subscribe(&self) -> BoxStream<'static, AgentEvent> {
        let mut inner = self.inner.lock();
        if inner.closed {
            return stream::empty().boxed();
        }
        let (tx, rx) = fmpsc::unbounded();
        inner.subscribers.push(tx);
        rx.boxed()
    }

    fn close(&self) {
        let mut inner = self.inner.lock();
        inner.closed = true;
        inner.subscribers.clear();
    }
}

/// Why an OMP command failed.
#[derive(Debug)]
enum RpcError {
    /// The process is gone or its stdin is closed.
    Closed(String),
    /// OMP answered `success:false`.
    Failed {
        message: String,
        code: Option<String>,
    },
}

impl From<RpcError> for AgentError {
    fn from(error: RpcError) -> Self {
        match error {
            RpcError::Closed(message) => AgentError::Transport { message },
            RpcError::Failed { message, code } => AgentError::Agent {
                message: match code {
                    Some(code) => format!("{code}: {message}"),
                    None => message,
                },
            },
        }
    }
}

type Reply = oneshot::Sender<Result<Value, RpcError>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptPhase {
    /// Written, not yet acknowledged.
    Sent,
    /// Acknowledged; `turn.started` was emitted.
    Acked,
}

/// What kind of answer an open `extension_ui_request` expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputMethod {
    Approval,
    Select,
    Ask,
    Confirm,
    Text,
    Editor,
}

/// Work for the history task. A branch runs there too, so no `get_entries`
/// for the old session can be in flight when the stream switches sessions.
#[derive(Debug)]
enum Fetch {
    Incremental,
    Barrier { reply: oneshot::Sender<Result<Option<Compaction>, AgentError>> },
    Branch {
        entry: String,
        reply: oneshot::Sender<Result<Branched, RpcError>>,
    },
    NativeChange { command: Value, reply: oneshot::Sender<Result<Value, RpcError>> },
}

/// What a `branch` command did.
#[derive(Debug)]
enum Branched {
    Cancelled,
    Switched {
        session_id: String,
        session_file: Option<String>,
        editor_text: Option<String>,
    },
}

#[derive(Debug)]
struct Maintenance {
    dispatched: watch::Sender<bool>,
}

/// The option OMP's `ask` appends; picking it opens an `editor` request with
/// the select's title.
const OMP_OTHER_OPTION: &str = "Other (type your own)";
/// OMP opens the follow-up editor as soon as it reads the "Other" pick.
const CUSTOM_ANSWER_WINDOW: Duration = Duration::from_secs(30);

/// Free text waiting for the editor OMP opens after "Other" is picked.
#[derive(Debug)]
struct CustomAnswer {
    title: String,
    value: String,
    expires: Instant,
}

#[derive(Debug)]
struct OpenInput {
    method: InputMethod,
    deadline: Option<Instant>,
    /// For a select that offered OMP's "Other" entry: its title and option
    /// labels. A value outside them is free text, delivered through the
    /// follow-up editor.
    custom: Option<(String, Vec<String>)>,
    questions: Vec<noli_protocol::AskQuestion>,
    inactivity: Option<form_input::Inactivity>,
}

/// Live edit projections stay transient; durable tool history remains native.
#[derive(Debug, Default)]
struct StreamedEdits {
    blocks: HashMap<String, BTreeMap<usize, String>>,
    calls: HashMap<String, StreamedEdit>,
}

#[derive(Debug, Default)]
struct StreamedEdit {
    name: String,
    arguments: Option<Value>,
    intent: Option<String>,
    preview: Option<EditPreview>,
    published: Option<AgentEvent>,
    executing: bool,
    completed: bool,
    preview_invalidated: bool,
}

#[derive(Debug, Clone)]
struct EditPreview {
    generation: u64,
    files: Value,
}

impl StreamedEdit {
    fn event(&self, call: &str) -> Option<AgentEvent> {
        if self.completed { return None; }
        let mut arguments = self.arguments.as_ref()?.clone();
        if let (Some(preview), Some(args)) = (&self.preview, arguments.as_object_mut()) {
            args.insert("perFileDiffPreview".into(), preview.files.clone());
            // A single-file preview also supports the existing simple diff path.
            if let Some(files) = preview.files.as_array().filter(|files| files.len() == 1)
                && let Some(diff) = files[0].get("diff").and_then(Value::as_str)
            {
                args.insert("previewDiff".into(), diff.into());
            }
        }
        let intent = self.intent.clone();
        Some(AgentEvent::ToolStarted {
            call: NativeToolCallId::new(call), name: self.name.clone(), arguments, intent,
        })
    }

    fn publish(&mut self, rpc: &Rpc, call: &str) {
        if let Some(event) = self.event(call)
            && self.published.as_ref() != Some(&event)
        {
            rpc.emit(event.clone());
            self.published = Some(event);
        }
    }
}

#[derive(Debug, Default)]
struct RpcState {
    /// `Some(reason)` once the process has exited.
    closed: Option<String>,
    pending: HashMap<String, Reply>,
    prompts: HashMap<String, PromptPhase>,
    inputs: HashMap<String, OpenInput>,
    answering: HashSet<String>,
    cancelled_answers: HashSet<String>,
    /// Free text that answers the editor OMP opens after "Other" is picked.
    custom_answer: Option<CustomAnswer>,
    maintenance: Option<Maintenance>,
    streamed_edits: StreamedEdits,
    subagents: BTreeMap<String, SubagentInfo>,
    finished_subagents: HashSet<String>,
    agent_running: bool,
    /// An OMP run is open: from its first `agent_start` to its terminal
    /// `agent_end`. Loops inside it pause with non-terminal ends, and a loop end
    /// that loses the race to the next loop's start is folded away unannounced.
    run_open: bool,
    /// Whether the current loop's last conversational `message_end` answered
    /// normally (see `answered`). Oversized `agent_end` frames drop messages
    /// already streamed, sometimes all of them.
    loop_answered: Option<bool>,
    /// The current loop failed whatever message ended it: OMP's cost gate
    /// refused a model request (as in OMP's own `prompt_result`), or a retry
    /// saga gave up. OMP marks a capped empty output failed only after its
    /// `message_end` streamed.
    loop_failed: bool,
    /// Set by `Stop`: the exit that follows is clean.
    stopping: bool,
    /// Set when startup fails, for the exit notice.
    startup_failure: Option<String>,
    ready: Option<oneshot::Sender<Value>>,
    /// The native session the process serves; changes on a branch.
    session_id: Option<String>,
    thread_control_session: Option<String>,
    attachment_session: Option<String>,
    thread_read_session: Option<String>,
    thread_open_session: Option<String>,
    forge_resource_session: Option<String>,
    forge_read_session: Option<String>,
    forge_write_session: Option<String>,
    model_roles_session: Option<String>,
    forge_watch_session: Option<String>,
    thread_control_calls: HashMap<String, thread_control::Call>,
    /// Bumped by every frame-driven status change, so a `get_state` reply
    /// overtaken by one is re-read instead of resurrecting the old status.
    status_epoch: u64,
    /// Native Prewalk temporarily owns model/effort during handshake.
    prewalk_planning: bool,
    /// Native session adoption is applying its planning selection at safe idle.
    prewalk_adopting: bool,
    /// Suppresses old snapshots until the history worker publishes the binding barrier.
    changing_session: bool,
    deferred_frames: Vec<Value>,
    workspace: Option<PathBuf>,
}

/// One OMP process's command channel and protocol state.
#[derive(Debug)]
struct Rpc {
    hub: Arc<Hub>,
    state: Mutex<RpcState>,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    next_id: AtomicU64,
    history: mpsc::UnboundedSender<Fetch>,
    /// Wakes [`state_loop`]; requests made while one is in flight coalesce.
    state_refresh: Arc<Notify>,
    exited: watch::Receiver<bool>,
    pid: Option<u32>,
    bridge: Option<Arc<bridge::Bridge>>,
}

impl Rpc {
    fn emit(&self, event: AgentEvent) {
        self.hub.emit(event);
    }

    fn emit_notice(&self, level: NoticeLevel, message: &str, source: Option<&str>) {
        if !notifications::suppressed(level, message) {
            self.emit(AgentEvent::Notice {
                level,
                message: message.to_owned(),
                source: source.map(str::to_owned),
            });
        }
    }

    fn fetch_history(&self, fetch: Fetch) {
        let _ = self.history.send(fetch);
    }

    /// Waits until history has delivered every entry OMP holds now; returns
    /// the newest compaction among them.
    async fn history_barrier(&self) -> Result<Option<Compaction>, AgentError> {
        let (reply, result) = oneshot::channel();
        self.fetch_history(Fetch::Barrier { reply });
        result.await.map_err(|_| AgentError::Transport { message: "History synchronization closed".into() })?
    }

    async fn write_line(&self, value: &Value) -> Result<(), RpcError> {
        let mut line = serde_json::to_vec(value).map_err(|e| RpcError::Closed(e.to_string()))?;
        line.push(b'\n');
        let mut stdin = self.stdin.lock().await;
        write_stdin_line(&mut stdin, &line).await
    }

    /// Sends `command` with a fresh ID and waits for its response's `data`.
    async fn request(&self, command: Value) -> Result<Value, RpcError> {
        self.request_dispatched(command, None).await
    }

    async fn request_dispatched(&self, mut command: Value, dispatched: Option<watch::Sender<bool>>) -> Result<Value, RpcError> {
        let id = format!("noli-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        command["id"] = Value::String(id.clone());
        let (tx, rx) = oneshot::channel();
        {
            let mut state = self.state.lock();
            if let Some(reason) = &state.closed {
                return Err(RpcError::Closed(reason.clone()));
            }
            if state.changing_session && !matches!(command["type"].as_str(),
                Some("get_state" | "get_entries" | "fork" | "branch" | "new_session" | "switch_session" | "open_session")) {
                return Err(RpcError::Failed { code: Some("session_busy".into()), message: "Native session transition is in progress".into() });
            }
            state.pending.insert(id.clone(), tx);
        }
        if let Err(error) = self.write_line(&command).await {
            self.state.lock().pending.remove(&id);
            return Err(error);
        }
        if let Some(dispatched) = dispatched { dispatched.send_replace(true); }
        rx.await
            .unwrap_or_else(|_| Err(RpcError::Closed("OMP exited".into())))
    }

    async fn request_within(&self, limit: Duration, command: Value) -> Result<Value, AgentError> {
        let kind = str_field(&command, "type").unwrap_or_default().to_owned();
        match tokio::time::timeout(limit, self.request(command)).await {
            Ok(result) => result.map_err(AgentError::from),
            Err(_) => Err(AgentError::Transport {
                message: format!("omp did not answer {kind} within {limit:?}"),
            }),
        }
    }

    async fn prompt(
        &self,
        turn: &TurnId,
        text: String,
        images: Vec<noli_protocol::ImageAttachment>,
    ) -> Result<(), AgentError> {
        let mut command = image_command("prompt", text, images)?;
        let id = turn.as_str().to_owned();
        let (tx, rx) = oneshot::channel();
        {
            let mut state = self.state.lock();
            if let Some(reason) = &state.closed {
                return Err(AgentError::Transport {
                    message: reason.clone(),
                });
            }
            if state.changing_session {
                return Err(AgentError::Conflict { message: "Native session transition is in progress".into() });
            }
            if state.maintenance.is_some() {
                return Err(AgentError::Conflict {
                    message: "Handoff is in progress".into(),
                });
            }
            if state.pending.contains_key(&id) || state.prompts.contains_key(&id) {
                return Err(AgentError::Conflict {
                    message: format!("turn {turn} is already in flight"),
                });
            }
            state.pending.insert(id.clone(), tx);
            state.prompts.insert(id.clone(), PromptPhase::Sent);
        }
        command["id"] = Value::String(id.clone());
        if let Err(error) = self.write_line(&command).await {
            let mut state = self.state.lock();
            state.pending.remove(&id);
            state.prompts.remove(&id);
            return Err(error.into());
        }
        match rx.await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error)) => Err(error.into()),
            Err(_) => Err(AgentError::Transport {
                message: "OMP exited".into(),
            }),
        }
    }

    /// Native maintenance completes through its correlated RPC response.
    async fn maintenance(
        self: &Arc<Self>,
        handoff: bool,
        instructions: Option<String>,
        turn: Option<TurnId>,
        admitted: Option<oneshot::Sender<Result<(), AgentError>>>,
    ) -> Result<OperationResult, AgentError> {
        // Install tracking before any await, including the initial history read.
        let (dispatched, _) = watch::channel(false);
        {
            let mut state = self.state.lock();
            if state.agent_running || !state.prompts.is_empty() || state.maintenance.is_some() {
                let error = AgentError::Conflict {
                    message:
                        "Wait for the current response to finish or abort it before maintenance."
                            .into(),
                };
                if let Some(admitted) = admitted {
                    let _ = admitted.send(Err(error.clone()));
                }
                return Err(error);
            }
            state.maintenance = Some(Maintenance {
                dispatched,
            });
            if let Some(turn) = &turn {
                self.emit(AgentEvent::TurnStarted {
                    turn: Some(turn.clone()),
                });
            }
        }
        if let Some(admitted) = admitted {
            let _ = admitted.send(Ok(()));
        }
        let name = if handoff { "handoff" } else { "compact" };
        self.emit_status(SessionStatus::Compacting);
        self.emit(ext(ExtEvent::OmpCompaction {
            phase: noli_protocol::CompactionPhase::Started,
            error: None,
        }));
        let mut command = json!({"type":name});
        if let Some(instructions) = instructions {
            command["customInstructions"] = instructions.into();
        }
        let result = tokio::time::timeout(Duration::from_secs(300), async {
            // History delivers every entry before and after, in bounded pages;
            // a new compaction entry is what native history records for it.
            let before = self.history_barrier().await?;
            let dispatched = self.state.lock().maintenance.as_ref().map(|maintenance| maintenance.dispatched.clone());
            let ack = self.request_dispatched(command, dispatched).await?;
            if handoff && ack.is_null() {
                return Err(AgentError::Agent { message: "Native handoff was cancelled".into() });
            }
            let state = self.request(json!({"type":"get_state"})).await?;
            let after = self.history_barrier().await?;
            let handoff = after.is_some_and(|compaction| {
                Some(&compaction) != before.as_ref() && (!handoff || compaction.method.as_deref() == Some("handoff"))
            });
            // Native maintenance can complete while queued/background work
            // remains; do not abort that work or falsely claim it settled.
            if !handoff || state.get("isCompacting").and_then(Value::as_bool) != Some(false)
            {
                return Err(AgentError::Transport {
                    message: format!(
                        "OMP {name} completion was not confirmed by native history and compaction state"
                    ),
                });
            }
            emit_state(&self.hub, &state);
            Ok(OperationResult::NativeControl { data: ack })
        })
        .await;
        let result = match result {
            Ok(result) => result,
            Err(_) => {
                let _ = self
                    .request_within(ABORT_TIMEOUT, json!({"type":"abort"}))
                    .await;
                Err(AgentError::Transport {
                    message: format!("OMP {name} did not finish within 300 seconds"),
                })
            }
        };
        // An unknown outcome cannot release the checkout while native
        // maintenance may still be running: corroborate cancellation first.
        // A native answer (such as "Already compacted") means it has ended;
        // aborting then would also interrupt a run awaiting background work.
        let result = if matches!(result, Err(AgentError::Transport { .. })) {
            match self
                .request_within(ABORT_TIMEOUT, json!({"type":"abort"}))
                .await
            {
                Ok(_) => result,
                Err(error) => Err(AgentError::Transport {
                    message: format!("OMP {name} cancellation could not be confirmed: {error}"),
                }),
            }
        } else {
            result
        };
        self.state.lock().maintenance = None;
        self.fetch_history(Fetch::Incremental);
        self.emit(ext(ExtEvent::OmpCompaction {
            phase: noli_protocol::CompactionPhase::Finished,
            error: result.as_ref().err().map(ToString::to_string),
        }));
        self.refresh_state();
        result
    }

    /// Asks [`state_loop`] to re-read `get_state` and emit it.
    fn refresh_state(&self) {
        self.state_refresh.notify_one();
    }

    /// Emits a status OMP announced by frame, ordered against [`state_loop`].
    fn emit_status(&self, status: SessionStatus) {
        let mut state = self.state.lock();
        state.status_epoch += 1;
        self.hub.emit(AgentEvent::SessionStatus { status });
    }

    /// Places an authoritative snapshot before a marker consumed by the server.
    /// Responses alone cannot prove the event consumer has observed admission.
    async fn synchronize(self: &Arc<Self>, token: u64) -> Result<OperationResult, AgentError> {
        loop {
            let epoch = self.state.lock().status_epoch;
            if let Some(bridge) = &self.bridge {
                bridge.list(self, None).await?;
                bridge.synchronize_work(self).await?;
            }
            self.history_barrier().await?;
            let data = self.request(json!({"type":"get_state"})).await?;
            let mut state = self.state.lock();
            if state.closed.is_some() {
                return Err(AgentError::Transport {
                    message: "OMP exited during synchronization".into(),
                });
            }
            if state.status_epoch != epoch || state.changing_session {
                continue;
            }
            if data["sessionId"].as_str() != state.session_id.as_deref() {
                return Err(AgentError::Transport {
                    message: "OMP session changed during synchronization".into(),
                });
            }
            // A poll started before this reconciliation must not overwrite it
            // after the server has consumed the marker.
            state.status_epoch += 1;
            emit_state(&self.hub, &data);
            self.emit(AgentEvent::Synchronized { token });
            return Ok(OperationResult::Done);
        }
    }

    async fn wait_exited(&self) {
        let mut exited = self.exited.clone();
        let _ = exited.wait_for(|e| *e).await;
    }

    async fn wait_exited_within(&self, limit: Duration) -> bool {
        tokio::time::timeout(limit, self.wait_exited())
            .await
            .is_ok()
    }
}

async fn write_stdin_line(stdin: &mut Option<ChildStdin>, line: &[u8]) -> Result<(), RpcError> {
    let Some(stdin) = stdin.as_mut() else {
        return Err(RpcError::Closed("OMP's input is closed".into()));
    };
    let written = match stdin.write_all(line).await {
        Ok(()) => stdin.flush().await,
        Err(error) => Err(error),
    };
    written.map_err(|error| RpcError::Closed(format!("write to omp: {error}")))
}

fn emit_state(hub: &Hub, data: &Value) {
    let state = translate::session_state(data);
    let status = state.status;
    hub.emit(AgentEvent::SessionState { state });
    hub.emit(AgentEvent::SessionStatus { status });
    if let Some(settled) = data.get("isSettled").and_then(Value::as_bool) {
        hub.emit(AgentEvent::SessionSettlement { settled });
    }
}

/// The process the adapter currently runs.
#[derive(Debug)]
struct Proc {
    generation: u64,
    rpc: Arc<Rpc>,
    working_dir: PathBuf,
    /// Keep the loose extension readable through child creation and reload.
    _passive_context: tempfile::TempDir,
    /// Dropping or firing this kills OMP.
    kill: Mutex<Option<oneshot::Sender<()>>>,
}

impl Proc {
    fn kill(&self) {
        drop(self.kill.lock().take());
    }
}

type Slot = Arc<Mutex<Option<Arc<Proc>>>>;

/// What [`Operation::Resume`] needs, as returned in `Started.handle`.
#[derive(Debug)]
struct Handle {
    session_file: String,
    session_id: String,
    /// Entries the host most recently recorded, oldest first; history
    /// continues after the newest one OMP still has.
    history: Vec<String>,
}

impl Handle {
    fn parse(handle: &ResumeHandle, history_before: Vec<noli_protocol::NativeEntryId>, history_since: Option<noli_protocol::NativeEntryId>) -> Result<Self, AgentError> {
        match (
            str_field(&handle.0, "sessionFile"),
            str_field(&handle.0, "sessionId"),
        ) {
            (Some(file), Some(id)) => Ok(Self {
                session_file: file.to_owned(),
                session_id: id.to_owned(),
                history: history_before.into_iter().chain(history_since).map(|entry| entry.0).collect(),
            }),
            _ => Err(AgentError::Input {
                message: "OMP resume handle needs sessionFile and sessionId strings".into(),
            }),
        }
    }
}

fn session_gone(message: String) -> AgentError {
    AgentError::Child { code: noli_protocol::SESSION_GONE.into(), message }
}

/// Starts the OMP process. The adapter builds OMP's arguments; a launcher
/// decides how the process runs and returns a child whose stdin, stdout and
/// stderr are piped and which is killed when dropped. Closing its stdin,
/// signalling it and killing it are the adapter's stop escalation.
#[async_trait::async_trait]
pub trait Launcher: Send + Sync + std::fmt::Debug {
    async fn launch(&self, command: LaunchCommand) -> Result<Child, AgentError>;
    /// Prepares secret-free per-process gateway files before OMP loads extensions.
    async fn prepare_gateway(
        &self,
        _dir: &std::path::Path,
    ) -> Result<Option<Arc<dyn GatewayBinding>>, AgentError> {
        Ok(None)
    }
}

/// What to run in `working_dir`, removing `env_remove` before adding `env`.
#[derive(Clone)]
pub struct LaunchCommand {
    /// Overrides the launcher's configured binary when set.
    pub binary: Option<PathBuf>,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    /// Secret values; never log them.
    pub env: Vec<(String, String)>,
    pub env_remove: Vec<String>,
}
impl std::fmt::Debug for LaunchCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchCommand")
            .field("binary", &self.binary)
            .field("args", &self.args)
            .field("working_dir", &self.working_dir)
            .field("env_remove", &self.env_remove)
            .field(
                "env_names",
                &self.env.iter().map(|(key, _)| key).collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// Runs `omp` on this machine: `binary` if set, else the first `omp` on
/// `path` (or on this process's `PATH` when `path` is unset).
#[derive(Debug, Clone, Default)]
pub struct LocalLauncher {
    pub binary: Option<PathBuf>,
    /// The search path for `omp`, usually the login shell's `PATH`. When set
    /// it is also OMP's `PATH`, so the tools OMP runs are found the same way.
    pub path: Option<OsString>,
}

/// Noli's bundled OMP extensions, staged per launch: file name and source.
const EXTENSIONS: [(&str, &str); 7] = [
    ("passive-context.ts", include_str!("passive-context.ts")),
    ("tool-report-consent.ts", include_str!("tool-report-consent.ts")),
    ("ask-forms.ts", include_str!("ask-forms.ts")),
    ("context-controls.ts", include_str!("context-controls.ts")),
    ("prewalk.ts", include_str!("prewalk.ts")),
    ("reasoning-replay.ts", include_str!("reasoning-replay.ts")),
    ("model-metadata.ts", include_str!("model-metadata.ts")),
];

/// Test probe: the thread that last wrote the staged extensions.
#[cfg(test)]
static EXTENSIONS_STAGED_ON: parking_lot::Mutex<Option<std::thread::ThreadId>> = parking_lot::Mutex::new(None);

/// Writes the bundled extensions into a fresh private directory, kept for the
/// session's lifetime; returns it and the `--extension` paths in launch order.
/// Launch setup file writes run on the blocking pool (PERFORMANCE.md section 4).
async fn stage_extensions() -> Result<(tempfile::TempDir, Vec<String>), AgentError> {
    tokio::task::spawn_blocking(|| {
        let directory = tempfile::Builder::new().prefix("noli-passive-context-").tempdir()
            .map_err(|error| AgentError::Internal { message: format!("prepare passive context extension: {error}") })?;
        let mut paths = Vec::with_capacity(EXTENSIONS.len());
        for (name, source) in EXTENSIONS {
            let path = directory.path().join(name);
            std::fs::write(&path, source).map_err(|error| AgentError::Internal { message: format!("write {name} extension: {error}") })?;
            paths.push(path.to_string_lossy().into_owned());
        }
        #[cfg(test)] { *EXTENSIONS_STAGED_ON.lock() = Some(std::thread::current().id()); }
        Ok((directory, paths))
    }).await.map_err(|error| AgentError::Internal { message: format!("stage OMP extensions: {error}") })?
}

/// Starts a recently published executable after inherited write handles close.
/// Retry only Linux's transient text-busy spawn error, never a running process.
pub async fn spawn_with_text_busy_retry(command: &mut Command) -> std::io::Result<Child> {
    let mut attempt = 0;
    loop {
        match command.spawn() {
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 4 => {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(10 * attempt)).await;
            }
            result => return result,
        }
    }
}

#[async_trait::async_trait]
impl Launcher for LocalLauncher {
    async fn launch(&self, command: LaunchCommand) -> Result<Child, AgentError> {
        let search = self.path.clone().or_else(|| std::env::var_os("PATH"));
        let program =
            probe::resolve_binary(command.binary.as_deref().or(self.binary.as_deref()), search)
                .map_err(|message| AgentError::Agent { message })?;
        let mut cmd = Command::new(&program);
        cmd.args(&command.args).current_dir(&command.working_dir);
        if let Some(path) = &self.path {
            cmd.env("PATH", path);
        }
        for key in &command.env_remove {
            cmd.env_remove(key);
        }
        cmd.envs(command.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // Windows: its own console group, so Stop can send it a break.
        noli_platform::process::prepare_stoppable(&mut cmd);
        let child = spawn_with_text_busy_retry(&mut cmd).await.map_err(|e| AgentError::Agent {
            message: format!("start {}: {e}", program.display()),
        })?;
        if let Err(error) = noli_platform::process::register_stoppable(&child) {
            tracing::warn!(%error, "omp cannot be asked to exit; stopping it will kill it");
        }
        Ok(child)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod spawn_retry_tests {
    #![allow(clippy::expect_used)]
    use super::*;

    fn executable() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut writer = std::process::Command::new("sh")
            .args(["-c", "printf '#!/bin/sh\\nexit 0\\n' > \"$1\" && chmod 700 \"$1\"", "sh"])
            .arg(dir.path().join("command"))
            .spawn()
            .expect("spawn script writer");
        assert!(writer.wait().expect("script writer").success());
        dir
    }

    #[tokio::test]
    async fn retries_text_busy_until_write_handle_closes() {
        let dir = executable();
        let path = dir.path().join("command");
        let writable = std::fs::OpenOptions::new().write(true).open(&path).expect("hold writer");
        let mut command = Command::new(&path);
        let error = command.spawn().expect_err("open writer blocks execution");
        assert_eq!(error.kind(), std::io::ErrorKind::ExecutableFileBusy);
        let (child, ()) = tokio::join!(spawn_with_text_busy_retry(&mut command), async {
            tokio::time::sleep(Duration::from_millis(15)).await;
            drop(writable);
        });
        assert!(child.expect("retry after writer closes").wait().await.expect("child exit").success());
    }

    #[tokio::test]
    async fn returns_text_busy_after_bounded_attempts() {
        let dir = executable();
        let path = dir.path().join("command");
        let _writable = std::fs::OpenOptions::new().write(true).open(&path).expect("hold writer");
        let start = tokio::time::Instant::now();
        let error = spawn_with_text_busy_retry(&mut Command::new(&path)).await.expect_err("writer stays open");
        assert_eq!(error.kind(), std::io::ErrorKind::ExecutableFileBusy);
        assert!(start.elapsed() >= Duration::from_millis(100));
    }

    #[test]
    fn other_spawn_errors_return_without_backoff() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut command = Command::new(dir.path().join("missing"));
        let error = futures::FutureExt::now_or_never(spawn_with_text_busy_retry(&mut command))
            .expect("non-busy errors do not suspend").expect_err("missing executable");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }
}

/// The OMP adapter. One instance runs at most one OMP process at a time.
#[derive(Debug)]
pub struct OmpAdapter {
    launcher: Arc<dyn Launcher>,
    config: OmpConfig,
    registered_bridge: bool,
    hub: Arc<Hub>,
    slot: Slot,
    /// Serializes Start, Resume and Stop. Held only for short reservation and
    /// publication sections, never across launch work (see `launch`).
    lifecycle: tokio::sync::Mutex<()>,
    /// The launch between its reservation and its publication or return, if any.
    starting: Mutex<Option<Starting>>,
    /// Identifies reservations, so a launch only ever clears its own.
    reservations: AtomicU64,
    generation: AtomicU64,
}

/// A reserved launch (see [`OmpAdapter::launch`]).
#[derive(Debug)]
struct Starting {
    id: u64,
    /// Set by Stop: the launch tears its process down instead of publishing it.
    cancel: watch::Sender<bool>,
    /// Closes once the launch has returned, after any process it started exited.
    done: watch::Receiver<()>,
}

/// Clears its own reservation on every exit path, including a dropped launch
/// future, then (dropping `_done`) wakes a Stop waiting for it. A published
/// launch has already released its reservation; a later launch's
/// reservation is never touched.
struct StartingGuard<'a> {
    starting: &'a Mutex<Option<Starting>>,
    id: u64,
    _done: watch::Sender<()>,
}
impl StartingGuard<'_> {
    fn release(&self) {
        let mut starting = self.starting.lock();
        if starting.as_ref().is_some_and(|starting| starting.id == self.id) { *starting = None; }
    }
}
impl Drop for StartingGuard<'_> {
    fn drop(&mut self) { self.release(); }
}

/// Resolves once Stop cancels the reserved launch.
async fn stop_requested(cancel: &mut watch::Receiver<bool>) {
    if cancel.wait_for(|stopped| *stopped).await.is_err() {
        std::future::pending::<()>().await;
    }
}

impl OmpAdapter {
    /// Runs OMP on this machine. `binary` overrides the `omp` found on this
    /// process's `PATH`; use [`LocalLauncher`] to search another `PATH`.
    pub fn new(binary: Option<PathBuf>, config: OmpConfig) -> Self {
        Self::with_launcher(Arc::new(LocalLauncher { binary, path: None }), config)
    }

    /// Runs OMP wherever `launcher` starts it.
    pub fn with_launcher(launcher: Arc<dyn Launcher>, config: OmpConfig) -> Self {
        Self {
            launcher,
            config,
            registered_bridge: false,
            hub: Arc::new(Hub::default()),
            slot: Arc::new(Mutex::new(None)),
            lifecycle: tokio::sync::Mutex::new(()),
            starting: Mutex::new(None),
            reservations: AtomicU64::new(0),
            generation: AtomicU64::new(0),
        }
    }

    /// Uses the bridge registered in OMP's plugin manager instead of adding
    /// a second explicit extension entrypoint.
    pub fn with_registered_bridge(mut self) -> Self {
        self.registered_bridge = true;
        self
    }

    fn capabilities() -> Capabilities {
        let mut caps = Capabilities::none(UnavailableReason::NotSupported, "not supported");
        for cap in Capability::ALL {
            caps.set(
                cap,
                CapabilityState::Available {
                    detail: "omp rpc-ui".into(),
                },
            );
        }
        caps
    }

    fn running(&self) -> Result<Arc<Proc>, AgentError> {
        self.slot
            .lock()
            .clone()
            .ok_or_else(|| AgentError::Conflict {
                message: NOT_RUNNING.into(),
            })
    }

    /// Reserves a launch under `lifecycle`; refused while a process is
    /// published or another launch is reserved.
    async fn reserve(&self) -> Result<(watch::Receiver<bool>, StartingGuard<'_>), AgentError> {
        let _lifecycle = self.lifecycle.lock().await;
        if self.slot.lock().is_some() || self.starting.lock().is_some() {
            return Err(AgentError::Conflict {
                message: "already_running".into(),
            });
        }
        let id = self.reservations.fetch_add(1, Ordering::Relaxed);
        let (cancel, stop) = watch::channel(false);
        let (done_sender, done) = watch::channel(());
        *self.starting.lock() = Some(Starting { id, cancel, done });
        Ok((stop, StartingGuard { starting: &self.starting, id, _done: done_sender }))
    }

    /// Start or Resume. `lifecycle` is held only to reserve the launch and to
    /// publish its process (PERFORMANCE.md section 3). Extension staging,
    /// gateway preparation, the launcher (which can wait for a runtime
    /// activation) and the handshake run without it, so Stop never queues
    /// behind them: it cancels the reservation, and the launch tears down any
    /// process it started and returns [`STOPPED_DURING_STARTUP`].
    async fn launch(
        &self,
        config: SessionConfig,
        resume: Option<Handle>,
    ) -> Result<OperationResult, AgentError> {
        let (mut stop, starting) = self.reserve().await?;
        let stopped = || AgentError::Conflict { message: STOPPED_DURING_STARTUP.into() };
        let mut args: Vec<String> = vec![
            "--mode".into(),
            "rpc-ui".into(),
            "--no-title".into(),
            "--cwd".into(),
            config.working_dir.to_string_lossy().into_owned(),
            "--append-system-prompt".into(),
            FORGE_PROMPT.into(),
        ];
        match config.approval {
            ApprovalPolicy::AgentDefault => {}
            ApprovalPolicy::AlwaysAsk => {
                args.extend(["--approval-mode".into(), "always-ask".into()])
            }
            ApprovalPolicy::WritesOnly => args.extend(["--approval-mode".into(), "write".into()]),
            ApprovalPolicy::Never => args.push("--auto-approve".into()),
        }
        if let Some(model) = &config.model {
            args.extend(["--model".into(), model.clone()]);
        }
        if let Some(thinking) = &config.thinking {
            args.extend(["--thinking".into(), thinking.clone()]);
        }
        if let Some(handle) = &resume {
            args.extend(["--resume".into(), handle.session_file.clone()]);
        }
        let resuming = resume.is_some();
        let launch_config = &config;
        let prepared = async move {
            let (passive_context, extensions) = stage_extensions().await?;
            for extension in extensions {
                args.extend(["--extension".into(), extension]);
            }
            let bridge = if self.registered_bridge {
                Some(Arc::new(bridge::Bridge::create()?))
            } else {
                bridge::Bridge::extension().filter(|path| path.is_file()).and_then(|path| {
                    let bridge = bridge::Bridge::create().ok()?;
                    // Package loading discovers sibling skills; a bare entrypoint does not.
                    let package = path.parent()?.parent()?;
                    args.extend(["-e".into(), package.to_string_lossy().into_owned()]);
                    Some(Arc::new(bridge))
                })
            };
            let mut env = launch_config.env.clone();
            env.retain(|(key, _)| key != "NOLI_BRIDGE_TOKEN");
            if let Some(bridge) = &bridge {
                bridge.set_gateway(self.launcher.prepare_gateway(bridge.directory()).await?);
                env.extend(bridge.env());
            }
            tracing::info!(
                working_dir = %launch_config.working_dir.display(),
                resume = resuming,
                env_vars = launch_config.env.len(),
                "starting omp --mode rpc-ui"
            );
            let child = self
                .launcher
                .launch(LaunchCommand {
                    binary: None,
                    args,
                    working_dir: launch_config.working_dir.clone(),
                    env,
                    // `NOLI_OWNER_LAUNCH` identifies the server's launch to its owning app only.
                    env_remove: vec!["NOLI_BRIDGE_TOKEN".into(), "NOLI_OWNER_LAUNCH".into()],
                })
                .await?;
            Ok::<_, AgentError>((passive_context, bridge, child))
        };
        // A cancelled preparation drops its staged files, bridge and any
        // kill-on-drop child.
        let (passive_context, bridge, mut child) = tokio::select! {
            biased;
            () = stop_requested(&mut stop) => return Err(stopped()),
            prepared = prepared => prepared?,
        };
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(AgentError::Internal {
                message: "omp stdio was not piped".into(),
            });
        };
        self.hub.emit(AgentEvent::SessionStatus {
            status: SessionStatus::Starting,
        });

        let generation = self.generation.fetch_add(1, Ordering::Relaxed);
        let (ready_tx, ready_rx) = oneshot::channel();
        let (history_tx, history_rx) = mpsc::unbounded_channel();
        let state_refresh = Arc::new(Notify::new());
        let (exited_tx, exited_rx) = watch::channel(false);
        let (kill_tx, kill_rx) = oneshot::channel();
        let rpc = Arc::new(Rpc {
            hub: Arc::clone(&self.hub),
            state: Mutex::new(RpcState {
                ready: Some(ready_tx),
                workspace: Some(config.working_dir.clone()),
                ..RpcState::default()
            }),
            stdin: tokio::sync::Mutex::new(Some(stdin)),
            next_id: AtomicU64::new(1),
            history: history_tx,
            state_refresh: Arc::clone(&state_refresh),
            exited: exited_rx,
            pid: child.id(),
            bridge,
        });
        let proc = Arc::new(Proc {
            generation,
            rpc: Arc::clone(&rpc),
            working_dir: config.working_dir.clone(),
            _passive_context: passive_context,
            kill: Mutex::new(Some(kill_tx)),
        });
        let stderr = tokio::spawn(log_stderr(stderr));
        let history = HistorySync::after(resume.as_ref().map(|handle| handle.history.clone()).unwrap_or_default());
        tokio::spawn(history_loop(Arc::clone(&rpc), history_rx, history));
        tokio::spawn(state_loop(Arc::clone(&rpc), state_refresh));
        tokio::spawn(run_process(
            child,
            stdout,
            stderr,
            Arc::clone(&rpc),
            kill_rx,
            Exit {
                slot: Arc::clone(&self.slot),
                generation,
                exited: exited_tx,
            },
        ));

        // Tear down a process that will not be published. A Stop-requested
        // teardown is a clean exit, not a startup failure.
        let discard = |failure: Option<String>| {
            let rpc = Arc::clone(&rpc);
            let proc = Arc::clone(&proc);
            async move {
                {
                    let mut state = rpc.state.lock();
                    match failure { Some(failure) => state.startup_failure = Some(failure), None => state.stopping = true }
                }
                proc.kill();
                rpc.wait_exited().await;
            }
        };
        let handshake = async {
            let (session_id, session_file, state) = self.handshake(&rpc, ready_rx, &config, resume.as_ref()).await?;
            rpc.state.lock().session_id = Some(session_id.clone());
            if let Some(bridge) = &rpc.bridge
                && bridge.gateway_required()
            {
                bridge.ensure_bound(&rpc, &session_id).await?;
            }
            Ok::<_, AgentError>((session_id, session_file, state))
        };
        let handshake = tokio::select! {
            biased;
            () = stop_requested(&mut stop) => None,
            result = handshake => Some(result),
        };
        let (session_id, session_file, state) = match handshake {
            None => {
                discard(None).await;
                return Err(stopped());
            }
            Some(Err(error)) => {
                discard(Some(error.to_string())).await;
                return Err(error);
            }
            Some(Ok(started)) => started,
        };
        // Publication is the only launch step under `lifecycle`. Stop sets the
        // cancellation under it too, so exactly one of them wins: either this
        // launch publishes and Stop then stops it, or it never publishes.
        let mut waiting = stop.clone();
        let published = tokio::select! {
            biased;
            () = stop_requested(&mut waiting) => false,
            _lifecycle = self.lifecycle.lock() => {
                let cancelled = *stop.borrow();
                if !cancelled {
                    starting.release();
                    *self.slot.lock() = Some(Arc::clone(&proc));
                }
                !cancelled
            }
        };
        if !published {
            discard(None).await;
            return Err(stopped());
        }
        drop(proc);
        rpc.fetch_history(Fetch::Incremental);
        emit_state(&self.hub, &state);
        if let Some(bridge) = &rpc.bridge
            && let Err(error) = bridge.list(&rpc, None).await
            && !rpc.state.lock().stopping
        {
            rpc.emit(notice(
                NoticeLevel::Warning,
                format!("Child controls unavailable: {error}"),
            ));
        }
        thread_control::enable(&rpc).await;
        Ok(OperationResult::Started {
            session: NativeSessionId::new(&session_id),
            handle: ResumeHandle(
                json!({ "sessionFile": session_file, "sessionId": session_id }),
            ),
            capabilities: Self::capabilities(),
        })
    }

    /// `ready`, protocol negotiation, subscriptions, a fresh session for
    /// Start, native Prewalk adoption, explicit unowned selections, then `get_state`. Returns the session ID,
    /// file and authoritative state before a caller can send a prompt.
    async fn handshake(
        &self,
        rpc: &Rpc,
        ready: oneshot::Receiver<Value>,
        config: &SessionConfig,
        resume: Option<&Handle>,
    ) -> Result<(String, Option<String>, Value), AgentError> {
        let transport = |message: String| AgentError::Transport { message };
        let ready = tokio::time::timeout(self.config.ready_timeout, ready)
            .await
            .map_err(|_| {
                transport(format!(
                    "omp sent no ready frame within {:?}",
                    self.config.ready_timeout
                ))
            })?
            .map_err(|_| transport("omp exited before its ready frame".into()))?;
        let supported: Vec<u64> = ready
            .get("supportedProtocolVersions")
            .and_then(Value::as_array)
            .map(|v| v.iter().filter_map(Value::as_u64).collect())
            .unwrap_or_default();
        if !supported.contains(&OMP_RPC_PROTOCOL) {
            return Err(transport(format!(
                "omp supports RPC protocols {supported:?}; this adapter needs {OMP_RPC_PROTOCOL}"
            )));
        }
        let limit = self.config.state_timeout;
        rpc.request_within(
            limit,
            json!({ "type": "negotiate_protocol", "protocolVersion": OMP_RPC_PROTOCOL }),
        )
        .await?;
        let ask = rpc.request_within(
            limit,
            json!({ "type": "set_ask_dialog", "enabled": true }),
        ).await.map_err(|error| transport(format!("OMP native ask dialogs are required: {error:?}")))?;
        if ask.get("enabled").and_then(Value::as_bool) != Some(true) {
            return Err(transport("OMP did not enable native ask dialogs; update the OMP runtime".into()));
        }
        rpc.request_within(
            limit,
            // Delta projection omits tool identity and parsed partial arguments.
            json!({ "type": "set_event_filter", "events": null, "messageUpdates": "full" }),
        )
        .await?;
        rpc.request_within(
            limit,
            json!({ "type": "set_subagent_subscription", "level": "progress" }),
        )
        .await?;
        if resume.is_none() {
            // OMP may auto-resume an earlier session; Start always means fresh.
            let data = rpc
                .request_within(limit, json!({ "type": "new_session" }))
                .await?;
            if data.get("cancelled").and_then(Value::as_bool) == Some(true) {
                return Err(AgentError::Agent {
                    message: "an OMP extension cancelled the new session".into(),
                });
            }
        }
        let adopting_prewalk = rpc.state.lock().prewalk_adopting;
        if adopting_prewalk {
            // Subscribe then recheck: completion may race the subscription.
            let mut prewalk_events = rpc.hub.subscribe();
            tokio::time::timeout(limit, async {
                loop {
                    if !rpc.state.lock().prewalk_adopting { return Ok(()); }
                    if prewalk_events.next().await.is_none() {
                        return Err(transport("OMP exited while adopting native Prewalk".into()));
                    }
                }
            }).await.map_err(|_| transport("OMP native Prewalk adoption did not settle before handshake".into()))??;
        }
        let mut state = rpc
            .request_within(limit, json!({ "type": "get_state" }))
            .await?;
        let session_id = owned(&state, "sessionId")
            .ok_or_else(|| transport("get_state has no sessionId".into()))?;
        if let Some(handle) = resume
            && handle.session_id != session_id
        {
            return Err(session_gone(format!(
                "OMP resumed session {session_id}, expected {}",
                handle.session_id
            )));
        }
        // CLI model/effort seed the retained implementation before extension
        // adoption. Do not overwrite its temporary planning selection afterwards.
        // Outside managed Prewalk, retain the native explicit Auto-disable receipt.
        let prewalk_planning = rpc.state.lock().prewalk_planning;
        if !prewalk_planning && resume.is_some()
            && let Some(model) = &config.model
            && let Some((provider, model_id)) = model.split_once('/')
        {
            rpc.request_within(
                limit,
                json!({ "type": "set_model", "provider": provider, "modelId": model_id }),
            )
            .await?;
        }
        if !prewalk_planning && let Some(level) = &config.thinking {
            rpc.request_within(limit, json!({ "type": "set_thinking_level", "level": level }))
                .await?;
        }
        if !prewalk_planning && (config.thinking.is_some() || (resume.is_some() && config.model.is_some())) {
            state = rpc.request_within(limit, json!({ "type": "get_state" })).await?;
        }
        let session_file = owned(&state, "sessionFile");
        Ok((session_id, session_file, state))
    }

    /// `branch` at a native user entry. Serialized with Start/Resume/Stop;
    /// the history task runs it so the event stream switches sessions at
    /// one point.
    async fn branch(&self, entry: String) -> Result<OperationResult, AgentError> {
        let _lifecycle = self.lifecycle.lock().await;
        let proc = self.running()?;
        let (reply, result) = oneshot::channel();
        proc.rpc.fetch_history(Fetch::Branch { entry, reply });
        let outcome = result.await.unwrap_or_else(|_| Err(RpcError::Closed("OMP exited during the branch".into())));
        if matches!(&outcome, Err(RpcError::Closed(_))) {
            drop(proc.rpc.stdin.lock().await.take());
            proc.kill();
            proc.rpc.wait_exited().await;
        }
        let branched = outcome?;
        Ok(match branched {
            Branched::Cancelled => OperationResult::BranchCancelled,
            Branched::Switched {
                session_id,
                session_file,
                editor_text,
            } => OperationResult::Branched {
                session: NativeSessionId::new(&session_id),
                handle: ResumeHandle(
                    json!({ "sessionFile": session_file, "sessionId": session_id }),
                ),
                editor_text,
            },
        })
    }
    async fn native_control(&self, action: NativeSessionAction) -> Result<OperationResult, AgentError> {
        let bridge_action = native_bridge_command(&action)?;
        let navigation = matches!(&action, NativeSessionAction::NavigateTree { .. });
        let command = if navigation {
            json!({"type":"bridge_navigation","params":bridge_action.as_ref().map(|(_,params)| params)})
        } else if bridge_action.is_some() { Value::Null } else { native_command(&action)? };
        if action.changes_binding() || navigation {
            let _lifecycle = self.lifecycle.lock().await;
            let proc = self.running()?;
            validate_session_workspace(&action, &proc.working_dir).await?;
            let (reply, result) = oneshot::channel();
            proc.rpc.fetch_history(Fetch::NativeChange { command, reply });
            let outcome = result.await.unwrap_or_else(|_| Err(RpcError::Closed("OMP exited during session change".into())));
            if matches!(&outcome, Err(RpcError::Closed(_))) {
                // Unknown identity must not remain writable under the previous binding.
                drop(proc.rpc.stdin.lock().await.take());
                proc.kill();
                proc.rpc.wait_exited().await;
            }
            return outcome.map(|data| OperationResult::NativeControl { data }).map_err(AgentError::from);
        }
        // Socket controls bypass the RPC command queue; keep them within the
        // native session lifecycle so a binding change cannot overtake them.
        let _bridge_lifecycle = if bridge_action.is_some() { Some(self.lifecycle.lock().await) } else { None };
        let proc = self.running()?;
        let rpc = &proc.rpc;
        let data = match action {
            NativeSessionAction::Compact { instructions } | NativeSessionAction::Handoff { instructions } => {
                let handoff = command["type"] == "handoff";
                let result = rpc.maintenance(handoff, instructions, None, None).await;
                if matches!(&result, Err(AgentError::Transport { .. })) {
                    let _ = self.stop().await;
                }
                match result? {
                    OperationResult::NativeControl { data } => data,
                    _ => return Err(AgentError::Internal { message: "Native maintenance response missing".into() }),
                }
            }
            _ => if let Some((method, params)) = bridge_action {
                native_bridge_request(rpc, method, params).await?
            } else { rpc.request(command).await? },
        };
        // Runtime setters don't all publish events; report actual state before acknowledgement.
        let state = rpc.request(json!({"type":"get_state"})).await?;
        {
            let mut local = rpc.state.lock();
            if local.changing_session || state["sessionId"].as_str() != local.session_id.as_deref() {
                return Err(AgentError::Transport { message: "Session changed during native control".into() });
            }
            local.status_epoch += 1;
            emit_state(&rpc.hub, &state);
        }
        rpc.fetch_history(Fetch::Incremental);
        Ok(OperationResult::NativeControl { data })
    }


    /// Stops the published process, or cancels a reserved launch and waits for
    /// it to tear down. Stop holds `lifecycle` through its own teardown: that is
    /// the one-process exclusion, so a following Start queues behind it rather
    /// than meeting a still-exiting process. It never waits behind launch work.
    async fn stop(&self) -> Result<OperationResult, AgentError> {
        let _lifecycle = self.lifecycle.lock().await;
        let starting = self.starting.lock().as_ref().map(|starting| {
            let _ = starting.cancel.send(true);
            starting.done.clone()
        });
        if let Some(mut done) = starting {
            // The launch cannot publish while this holds `lifecycle`; it
            // observes the cancellation, kills any child and returns.
            let _ = done.changed().await;
            return Ok(OperationResult::Done);
        }
        let proc = self.running()?;
        let rpc = &proc.rpc;
        rpc.state.lock().stopping = true;
        // Idle does not rule out a scheduled goal continuation. Native abort
        // pauses the persisted goal before the process is closed.
        let paused = rpc.request_within(ABORT_TIMEOUT, json!({ "type": "abort" })).await;
        if paused.is_err() {
            tracing::warn!("omp abort before stop failed; native goal pause is unconfirmed");
        }
        drop(rpc.stdin.lock().await.take());
        if !rpc.wait_exited_within(CLOSE_GRACE).await {
            tracing::warn!("omp did not exit after stdin closed; sending SIGTERM");
            if !(send_sigterm(rpc.pid) && rpc.wait_exited_within(TERM_GRACE).await) {
                tracing::warn!("omp did not exit after SIGTERM; killing it");
                proc.kill();
                rpc.wait_exited().await;
            }
        }
        paused.map(|_| OperationResult::Done)
    }

    async fn answer(
        &self,
        rpc: &Rpc,
        request: NativeRequestId,
        answer: InputAnswer,
    ) -> Result<OperationResult, AgentError> {
        let mut response = json!({ "type": "extension_ui_response", "id": request.as_str() });
        let (method, deadline, custom, questions, inactivity) = {
            let mut state = rpc.state.lock();
            let Some(input) = state.inputs.get(request.as_str()) else {
                return Err(AgentError::Conflict { message: format!("input request {request} is not open") });
            };
            if input.inactivity.is_some() && state.answering.contains(request.as_str()) {
                return Err(AgentError::Conflict { message: format!("input request {request} is already being answered") });
            }
            if input.deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                state.inputs.remove(request.as_str());
                rpc.emit(AgentEvent::InputCancelled { request: request.clone() });
                return Err(AgentError::Conflict { message: format!("input request {request} timed out") });
            }
            (input.method, input.deadline, input.custom.clone(), input.questions.clone(),
                input.inactivity.as_ref().map(|timer| Arc::clone(&timer.changed)))
        };
        let mut custom_answer = None;
        match (method, answer) {
            (InputMethod::Approval, InputAnswer::Approve) => response["value"] = "Approve".into(),
            (InputMethod::Approval, InputAnswer::Deny) => response["value"] = "Deny".into(),
            (InputMethod::Select, InputAnswer::Value { value })
                if custom.as_ref().is_some_and(|(_, options)| !options.contains(&value)) =>
            {
                response["value"] = OMP_OTHER_OPTION.into();
                let (title, _) = custom.unwrap_or_default();
                custom_answer = Some(CustomAnswer { title, value, expires: Instant::now() + CUSTOM_ANSWER_WINDOW });
            }
            (InputMethod::Approval | InputMethod::Select | InputMethod::Text | InputMethod::Editor,
                InputAnswer::Value { value }) => response["value"] = value.into(),
            (InputMethod::Ask, InputAnswer::Ask { answers }) => response["answers"] = ask_response(&questions, &answers)?,
            (InputMethod::Confirm, InputAnswer::Confirmed { confirmed }) => response["confirmed"] = confirmed.into(),
            (_, InputAnswer::Cancelled) => response["cancelled"] = true.into(),
            (method, answer) => return Err(AgentError::Input {
                message: format!("{answer:?} does not answer a {method:?} request"),
            }),
        }
        {
            let mut state = rpc.state.lock();
            if !state.inputs.get(request.as_str()).is_some_and(|input| {
                inactivity.as_ref().is_none_or(|changed| form_input::is_current(input, changed))
            }) || (inactivity.is_some() && state.answering.contains(request.as_str())) {
                return Err(AgentError::Conflict { message: format!("input request {request} is no longer open") });
            }
            if custom_answer.is_some() { state.custom_answer = custom_answer; }
            // Keep the request open until the write; cancel can race stdin.
            state.answering.insert(request.as_str().to_owned());
        }
        let written = if let Some(changed) = &inactivity {
            changed.notify_one();
            form_input::write_answer(rpc, request.as_str(), changed, &response).await
        } else {
            rpc.write_line(&response).await
        };
        let mut state = rpc.state.lock();
        if let Some(changed) = &inactivity
            && state.inputs.get(request.as_str()).is_some_and(|input| !form_input::is_current(input, changed))
        {
            return Err(AgentError::Conflict { message: format!("input request {request} was replaced") });
        }
        state.answering.remove(request.as_str());
        if state.cancelled_answers.remove(request.as_str()) {
            state.custom_answer = None;
            return Err(AgentError::Conflict {
                message: format!("input request {request} was cancelled"),
            });
        }
        if inactivity.is_some() && !state.inputs.contains_key(request.as_str()) {
            return Err(AgentError::Conflict { message: format!("input request {request} is no longer open") });
        }
        if written.is_err() {
            state.custom_answer = None;
            if let Some(timer) = state.inputs.get_mut(request.as_str()).and_then(|input| input.inactivity.as_mut()) {
                timer.reset();
            }
        }
        written?;
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            state.inputs.remove(request.as_str());
            state.custom_answer = None;
            rpc.emit(AgentEvent::InputCancelled {
                request: request.clone(),
            });
            return Err(AgentError::Conflict {
                message: format!("input request {request} timed out"),
            });
        }
        state.inputs.remove(request.as_str());
        rpc.emit(AgentEvent::InputResolved { request });
        Ok(OperationResult::Done)
    }
}

impl Drop for OmpAdapter {
    fn drop(&mut self) {
        // Dropping the process handle kills OMP.
        drop(self.slot.lock().take());
        self.hub.close();
    }
}

#[async_trait::async_trait]
impl Agent for OmpAdapter {
    fn info(&self) -> AdapterInfo {
        AdapterInfo {
            provider: ProviderId::new("omp"),
            protocol_version: PROTOCOL_VERSION,
            adapter_version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }

    async fn execute(&self, operation: Operation) -> Result<OperationResult, AgentError> {
        let proc = match operation {
            Operation::Start { config } => return self.launch(config, None).await,
            Operation::Resume { config, handle, history_since, history_before } => {
                let handle = Handle::parse(&handle, history_before, history_since)?;
                // Only a definite absence is gone: an unreadable path may still
                // resume once its cause clears, and OMP reports it if not.
                if matches!(tokio::fs::try_exists(&handle.session_file).await, Ok(false)) {
                    return Err(session_gone(format!("OMP session file {} no longer exists", handle.session_file)));
                }
                return self.launch(config, Some(handle)).await;
            }
            Operation::Stop => return self.stop().await,
            Operation::BranchFrom { entry } => return self.branch(entry.0).await,
            Operation::NativeControl { action } => return self.native_control(action).await,
            _ => self.running()?,
        };
        let rpc = &proc.rpc;
        let done = |result: Result<Value, RpcError>| {
            result
                .map(|_| OperationResult::Done)
                .map_err(AgentError::from)
        };
        let child_steer = matches!(&operation, Operation::AgentsSteer { .. });
        let handoff_operation = matches!(&operation, Operation::Handoff { .. });
        match operation {
            Operation::Synchronize { token } => rpc.synchronize(token).await,
            Operation::ThreadControlReply { request_id, session, result, is_error } => {
                thread_control::reply(rpc, &request_id, &session, result, is_error).await
            }
            Operation::AgentsList { persisted } => {
                let bridge = rpc.bridge.as_ref().ok_or_else(|| AgentError::Capability {
                    message: "Child bridge extension unavailable".into(),
                })?;
                Ok(OperationResult::AgentsList {
                    controls: bridge.list(rpc, persisted).await?,
                })
            }
            Operation::AgentsOutput {
                agent_id,
                offset,
                limit,
                revision,
            } => {
                let bridge = rpc.bridge.as_ref().ok_or_else(|| AgentError::Capability {
                    message: "Child bridge extension unavailable".into(),
                })?;
                let (output, revision) = bridge.output(rpc, agent_id, offset, limit, revision).await?;
                Ok(OperationResult::AgentsOutput { output, revision })
            }
            Operation::CancelJob { job_id } => {
                let bridge = rpc.bridge.as_ref().ok_or_else(|| AgentError::Capability {
                    message: "Child bridge extension unavailable".into(),
                })?;
                Ok(OperationResult::JobCancelled {
                    cancelled: bridge.cancel_job(rpc, job_id).await?,
                })
            }
            Operation::AgentsSteer { agent_id, text }
            | Operation::AgentsFollowUp { agent_id, text } => {
                let method = if child_steer {
                    "agents.steer"
                } else {
                    "agents.followUp"
                };
                let bridge = rpc.bridge.as_ref().ok_or_else(|| AgentError::Capability {
                    message: "Child bridge extension unavailable".into(),
                })?;
                let value = bridge
                    .request(rpc, method, json!({"agentId":agent_id,"text":text}), false)
                    .await?;
                Ok(OperationResult::AgentsQueued {
                    queued: serde_json::from_value(value).map_err(|e| AgentError::Transport {
                        message: e.to_string(),
                    })?,
                })
            }
            Operation::AgentsTurn {
                agent_id,
                text,
                agent,
            } => {
                let bridge = rpc.bridge.as_ref().ok_or_else(|| AgentError::Capability {
                    message: "Child bridge extension unavailable".into(),
                })?;
                let value = bridge
                    .request(
                        rpc,
                        "agents.turn",
                        json!({"agentId":agent_id,"text":text,"agent":agent}),
                        true,
                    )
                    .await?;
                Ok(OperationResult::AgentsTurn {
                    turn: serde_json::from_value(value).map_err(|e| AgentError::Transport {
                        message: e.to_string(),
                    })?,
                })
            }
            Operation::AgentsKill { agent_id } => {
                let bridge = rpc.bridge.as_ref().ok_or_else(|| AgentError::Capability {
                    message: "Child bridge extension unavailable".into(),
                })?;
                let value = bridge
                    .request(rpc, "agents.kill", json!({"agentId":agent_id}), false)
                    .await?;
                bridge::known_vocabulary::<noli_protocol::KillMode>(&value["mode"], "kill mode")?;
                Ok(OperationResult::AgentsKill {
                    kill: serde_json::from_value(value).map_err(|e| AgentError::Transport {
                        message: e.to_string(),
                    })?,
                })
            }
            Operation::Status => {
                let data = rpc.request(json!({ "type": "get_state" })).await?;
                Ok(OperationResult::Status {
                    state: translate::session_state(&data),
                })
            }
            Operation::Send { turn, text, images } => {
                let (name, args) = text
                    .trim()
                    .split_once(char::is_whitespace)
                    .unwrap_or((text.trim(), ""));
                if images.is_empty() && (name == "/handoff" || name == "/compact") {
                    let handoff = name == "/handoff";
                    let instructions = (!args.is_empty()).then(|| args.to_owned());
                    let (admitted, receipt) = oneshot::channel();
                    let proc = Arc::clone(&proc);
                    tokio::spawn(async move {
                        let rpc = &proc.rpc;
                        let result = rpc
                            .maintenance(handoff, instructions, Some(turn.clone()), Some(admitted))
                            .await;
                        if matches!(&result, Err(AgentError::Transport { .. })) {
                            drop(rpc.stdin.lock().await.take());
                            if !rpc.wait_exited_within(CLOSE_GRACE).await
                                && !(send_sigterm(rpc.pid)
                                    && rpc.wait_exited_within(TERM_GRACE).await)
                            {
                                proc.kill();
                                rpc.wait_exited().await;
                            }
                        }
                        rpc.emit(AgentEvent::TurnEnded {
                            turn: Some(turn),
                            end: if result.is_ok() {
                                TurnEnd::Completed
                            } else {
                                TurnEnd::Failed
                            },
                            error: result.err().map(|error| TurnError {
                                message: error.to_string(),
                                retryable: false,
                            }),
                        });
                    });
                    receipt.await.map_err(|_| AgentError::Transport {
                        message: "Maintenance admission failed".into(),
                    })??;
                } else {
                    rpc.prompt(&turn, text, images).await?;
                }
                Ok(OperationResult::Done)
            }
            Operation::Interrupt => {
                let dispatch = rpc
                    .state
                    .lock()
                    .maintenance
                    .as_ref()
                    .map(|m| m.dispatched.subscribe());
                if let Some(mut dispatch) = dispatch {
                    let _ =
                        tokio::time::timeout(ABORT_TIMEOUT, dispatch.wait_for(|sent| *sent)).await;
                }
                let result = rpc.request(json!({ "type": "abort" })).await;
                if result.is_ok() { rpc.refresh_state(); }
                done(result)
            }
            Operation::Steer { text, images } => {
                done(rpc.request(queued_command(QueueKind::Steering, text, images)?).await)
            }
            Operation::FollowUp { text, images } => {
                done(rpc.request(queued_command(QueueKind::FollowUp, text, images)?).await)
            }
            Operation::Answer { request, answer } => self.answer(rpc, request, answer).await,
            Operation::InputActivity { request, answers } => form_input::activity(rpc, &request, answers),
            Operation::ReadHistory { since } => {
                let mut command = json!({ "type": "get_entries" });
                if let Some(since) = since {
                    command["since"] = Value::String(since.0);
                }
                match rpc.request(command).await {
                    Ok(data) => Ok(OperationResult::History {
                        page: translate::page(&data),
                    }),
                    Err(RpcError::Failed {
                        code: Some(code),
                        message,
                    }) if code == "unknown_since" => Err(AgentError::Conflict { message }),
                    Err(error) => Err(error.into()),
                }
            }
            Operation::ListModels => {
                let data = rpc
                    .request(json!({ "type": "get_available_models" }))
                    .await?;
                Ok(OperationResult::Models {
                    models: translate::models(&data),
                })
            }
            Operation::SetModel { model } => {
                let Some((provider, model_id)) = model.split_once('/') else {
                    return Err(AgentError::Input {
                        message: format!("model {model:?} is not provider/model"),
                    });
                };
                done(
                    rpc.request(
                        json!({ "type": "set_model", "provider": provider, "modelId": model_id }),
                    )
                    .await,
                )
            }
            Operation::SetThinking { level } => done(
                rpc.request(json!({ "type": "set_thinking_level", "level": level }))
                    .await,
            ),
            Operation::Compact { instructions } | Operation::Handoff { instructions } => {
                let result = rpc
                    .maintenance(handoff_operation, instructions, None, None)
                    .await;
                // A missing/uncorroborated terminal outcome cannot release a
                // checkout while native maintenance might still be running.
                if matches!(&result, Err(AgentError::Transport { .. })) {
                    let _ = self.stop().await;
                }
                result.map(|_| OperationResult::Done)
            }
            Operation::ListCommands => {
                let data = rpc
                    .request(json!({ "type": "get_available_commands" }))
                    .await?;
                Ok(OperationResult::Commands {
                    commands: translate::commands(&data),
                })
            }
            Operation::Start { .. }
            | Operation::Resume { .. }
            | Operation::Stop
            | Operation::BranchFrom { .. }
            | Operation::NativeControl { .. } => Err(AgentError::Internal {
                message: "lifecycle operation reached the session dispatcher".into(),
            }),
        }
    }

    fn events(&self) -> BoxStream<'static, AgentEvent> {
        self.hub.subscribe()
    }
}

/// Asks OMP to exit: SIGTERM, or on Windows a console break (Bun's
/// `SIGBREAK`). That needs OMP started by [`LocalLauncher`] and a console
/// shared with it; without one the failure is logged and the caller kills it.
fn send_sigterm(pid: Option<u32>) -> bool {
    let Some(pid) = pid else { return false };
    match noli_platform::process::stop(pid, noli_platform::process::Stop::Terminate) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(pid, %error, "omp could not be asked to exit");
            false
        }
    }
}

/// Logs OMP's stderr at debug level and returns its last non-empty line,
/// which usually says why OMP exited.
async fn log_stderr(stderr: tokio::process::ChildStderr) -> Option<String> {
    let mut lines = BufReader::new(stderr).lines();
    let mut last = None;
    while let Ok(Some(line)) = lines.next_line().await {
        tracing::debug!(target: "omp_stderr", "{line}");
        if !line.trim().is_empty() {
            last = Some(line);
        }
    }
    last
}

/// What the reader needs to report the process's exit.
#[derive(Debug)]
struct Exit {
    slot: Slot,
    generation: u64,
    exited: watch::Sender<bool>,
}

/// Owns OMP's stdout and the child: reads frames until EOF, then reports the
/// exit.
async fn run_process(
    mut child: Child,
    stdout: ChildStdout,
    stderr: tokio::task::JoinHandle<Option<String>>,
    rpc: Arc<Rpc>,
    mut kill: oneshot::Receiver<()>,
    exit: Exit,
) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    let mut chunks = ChunkDecoder::default();
    let mut killed = false;
    loop {
        line.clear();
        tokio::select! {
            read = reader.read_until(b'\n', &mut line) => match read {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "read omp output");
                    break;
                }
            },
            _ = &mut kill, if !killed => {
                killed = true;
                if let Err(e) = child.start_kill() {
                    tracing::warn!(error = %e, "kill omp");
                }
                continue;
            }
        }
        let Ok(frame) = serde_json::from_slice::<Value>(trim_ascii(&line)) else {
            if !trim_ascii(&line).is_empty() {
                tracing::debug!("non-JSON line from omp");
            }
            continue;
        };
        if str_field(&frame, "type") == Some("rpc_chunk") {
            match chunks.push(&frame) {
                Ok(Some(frame)) => handle_frame(&rpc, &frame),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, "bad omp rpc_chunk");
                    rpc.emit(notice(
                        NoticeLevel::Warning,
                        format!("dropped a malformed OMP frame: {error}"),
                    ));
                }
            }
            continue;
        }
        if chunks.interrupt() {
            tracing::warn!("omp interrupted an rpc_chunk sequence; dropped it");
        }
        handle_frame(&rpc, &frame);
    }

    let status = match tokio::time::timeout(EXIT_GRACE, child.wait()).await {
        Ok(status) => status,
        Err(_) => {
            let _ = child.start_kill();
            child.wait().await
        }
    };
    let last_stderr = match tokio::time::timeout(STDERR_GRACE, stderr).await {
        Ok(Ok(line)) => line,
        _ => None,
    };
    finish(&rpc, status, last_stderr, exit);
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    bytes.trim_ascii()
}

fn truncate_line(line: &str) -> &str {
    let line = line.trim();
    let end = line.char_indices().nth(300).map_or(line.len(), |(i, _)| i);
    &line[..end]
}

fn describe_exit(status: &std::io::Result<ExitStatus>) -> String {
    match status {
        Ok(status) => status.to_string(),
        Err(e) => format!("unknown status ({e})"),
    }
}

fn finish(rpc: &Rpc, status: std::io::Result<ExitStatus>, last_stderr: Option<String>, exit: Exit) {
    if let Some(bridge) = &rpc.bridge {
        bridge.revoke_gateway();
    }
    let mut exit_text = describe_exit(&status);
    if let Some(line) = &last_stderr {
        exit_text = format!("{exit_text}: {}", truncate_line(line));
    }
    let reason = format!("OMP exited ({exit_text})");
    let (clean, startup_failure, had_subagents) = {
        let mut state = rpc.state.lock();
        state.closed = Some(reason.clone());
        state.ready = None;
        state.thread_control_session = None;
        state.attachment_session = None;
        state.thread_read_session = None;
        state.thread_open_session = None;
        state.forge_resource_session = None;
        state.forge_read_session = None;
        state.forge_write_session = None;
        state.model_roles_session = None;
        state.forge_watch_session = None;
        state.thread_control_calls.clear();
        for (_, reply) in state.pending.drain() {
            let _ = reply.send(Err(RpcError::Closed(reason.clone())));
        }
        state.maintenance.take();
        let mut turns: Vec<String> = state
            .prompts
            .drain()
            .filter(|(_, phase)| *phase == PromptPhase::Acked)
            .map(|(id, _)| id)
            .collect();
        turns.sort();
        for turn in turns {
            rpc.emit(AgentEvent::TurnEnded {
                turn: Some(TurnId(turn)),
                end: TurnEnd::Failed,
                error: Some(TurnError {
                    message: "OMP exited before the turn finished".into(),
                    retryable: false,
                }),
            });
        }
        // The core expires open input requests itself on exit.
        state.inputs.clear();
        state.custom_answer = None;
        let had_subagents = !state.subagents.is_empty();
        state.subagents.clear();
        state.streamed_edits = StreamedEdits::default();
        (state.stopping, state.startup_failure.take(), had_subagents)
    };
    if had_subagents {
        rpc.emit(AgentEvent::Ext {
            ext: ExtEvent::OmpSubagents { agents: Vec::new() },
        });
    }
    tracing::info!(exit = %exit_text, clean, "omp exited");
    {
        let mut slot = exit.slot.lock();
        if slot
            .as_ref()
            .is_some_and(|p| p.generation == exit.generation)
        {
            *slot = None;
        }
    }
    if clean {
        rpc.emit_status(SessionStatus::Stopped);
    } else {
        // The reason first: a consumer that reacts to `Failed` already has it.
        let message = match startup_failure {
            Some(failure) => format!("OMP failed to start: {failure} ({exit_text})"),
            None => format!("OMP exited unexpectedly ({exit_text})"),
        };
        rpc.emit(notice(NoticeLevel::Error, message));
        rpc.emit_status(SessionStatus::Failed);
    }
    let _ = exit.exited.send(true);
}

/// Refuse workspace retargeting before native hooks or transcript mutation.
async fn validate_session_workspace(action: &NativeSessionAction, working_dir: &std::path::Path) -> Result<(), AgentError> {
    async fn validate(path: &std::path::Path, cwd: &std::path::Path) -> Result<(), AgentError> {
        let error = || AgentError::Input { message: "Native session must have a valid header in this thread's workspace".into() };
        let file = noli_platform::fs::open_async(path).await.map_err(|_| error())?;
        // Current OMP writes a fixed title slot before its session header;
        // legacy files start directly with the header. Never read transcript rows.
        let mut reader = BufReader::new(file.take(64 * 1024));
        let mut first = Vec::new();
        reader.read_until(b'\n', &mut first).await.map_err(|_| error())?;
        if first.last() != Some(&b'\n') { return Err(error()); }
        let mut header: Value = serde_json::from_slice(&first).map_err(|_| error())?;
        if header["type"] == "title" {
            first.clear();
            reader.read_until(b'\n', &mut first).await.map_err(|_| error())?;
            if first.last() != Some(&b'\n') { return Err(error()); }
            header = serde_json::from_slice(&first).map_err(|_| error())?;
        }
        if header["type"] != "session" { return Err(error()); }
        let recorded = header["cwd"].as_str().ok_or_else(error)?;
        let recorded = tokio::fs::canonicalize(recorded).await.map_err(|_| error())?;
        if recorded != cwd { return Err(AgentError::Conflict { message: "Native session belongs to a different workspace".into() }); }
        Ok(())
    }
    if !matches!(action, NativeSessionAction::SwitchSession { .. }) { return Ok(()); }
    let cwd = tokio::fs::canonicalize(working_dir).await.map_err(|_| AgentError::Input { message: "Thread workspace is unavailable".into() })?;
    match action {
        NativeSessionAction::SwitchSession { session_path } => validate(std::path::Path::new(session_path), &cwd).await,
        _ => Ok(()),
    }
}

/// Typed supplementary controls; methods and parameter vocabulary are host-owned.
fn native_bridge_command(action: &NativeSessionAction) -> Result<Option<(&'static str, Value)>, AgentError> {
    use NativeSessionAction as A;
    Ok(Some(match action {
        A::NavigateTree { target_id, summarize } => {
            let mut params = json!({"targetId":target_id});
            if let Some(summarize) = summarize { params["summarize"] = (*summarize).into(); }
            ("tree.navigate", params)
        }
        A::GoalBudget { token_budget } => {
            if token_budget.is_some_and(|n| n == 0 || n > 9_007_199_254_740_991) {
                return Err(AgentError::Input { message: "Goal budget must be a positive safe integer or null".into() });
            }
            ("goal.budget", json!({"tokenBudget":token_budget}))
        }
        A::MemoryStatus => ("memory.status", json!({})),
        A::MemorySearch { query, limit } => {
            let mut params = json!({"query":query});
            if let Some(limit) = limit { params["limit"] = (*limit).into(); }
            ("memory.search", params)
        }
        A::MemorySave { content, context, source, importance } => {
            if importance.is_some_and(|number| !number.is_finite()) {
                return Err(AgentError::Input { message: "Memory importance must be finite".into() });
            }
            let mut params = json!({"content":content});
            if let Some(context) = context { params["context"] = context.clone().into(); }
            if let Some(source) = source { params["source"] = source.clone().into(); }
            if let Some(importance) = importance { params["importance"] = (*importance).into(); }
            ("memory.save", params)
        }
        A::MemoryClear { confirmed } => {
            if !confirmed { return Err(AgentError::Input { message: "Explicit confirmation is required to clear native memory".into() }); }
            ("memory.clear", json!({"confirmed":true}))
        }
        A::MemoryEnqueue => ("memory.enqueue", json!({})),
        A::MemoryStats => ("memory.stats", json!({})),
        A::MemoryDiagnose => ("memory.diagnose", json!({})),
        A::MemoryQueue => ("memory.queue", json!({})),
        A::PlanPropose { title } => ("plan.propose", json!({"title":title})),
        _ => return Ok(None),
    }))
}

async fn native_bridge_request(rpc: &Arc<Rpc>, method: &'static str, params: Value) -> Result<Value, AgentError> {
    let bridge = rpc.bridge.as_ref().ok_or_else(|| AgentError::Capability { message: "Independent native bridge is unavailable".into() })?;
    let capabilities = bridge.request(rpc, "capabilities.get", json!({}), false).await?;
    if capabilities["capabilities"][method]["available"].as_bool() != Some(true) {
        return Err(AgentError::Capability { message: format!("Native {method} is unavailable: {}",
            capabilities["capabilities"][method]["detail"].as_str().unwrap_or("Update the independent bridge or native host")) });
    }
    bridge.request(rpc, method, params, true).await
}

/// Official native RPC vocabulary; never user-supplied RPC types/bridge methods.
fn native_command(action: &NativeSessionAction) -> Result<Value, AgentError> {
    use NativeSessionAction as A;
    let data = match action {
        A::SetQueueMode { queue, mode } => json!({"type": match queue {
            QueueKind::Steering => "set_steering_mode", QueueKind::FollowUp => "set_follow_up_mode"
        }, "mode": mode}),
        A::SetInterruptMode { mode } => json!({"type":"set_interrupt_mode","mode":mode}),
        A::SetAutoRetry { enabled } => json!({"type":"set_auto_retry","enabled":enabled}),
        A::AbortRetry => json!({"type":"abort_retry"}),
        A::SetCacheWarming { mode } => json!({"type":"set_cache_warming","mode":mode}),
        A::SetAutoCompaction { enabled } => json!({"type":"set_auto_compaction","enabled":enabled}),
        A::Compact { instructions } | A::Handoff { instructions } => {
            let mut command = json!({"type":if matches!(action, A::Handoff { .. }) {"handoff"} else {"compact"}});
            if let Some(text) = instructions { command["customInstructions"] = text.clone().into(); }
            command
        }
        A::GoalGet => json!({"type":"goal","op":"get"}),
        A::GoalCreate { objective, token_budget } => {
            if objective.trim().is_empty() || token_budget.is_some_and(|n| n == 0 || n > 9_007_199_254_740_991) {
                return Err(AgentError::Input { message: "A goal needs an objective and a positive safe-integer token budget".into() });
            }
            let mut command = json!({"type":"goal","op":"create","objective":objective});
            if let Some(budget) = token_budget { command["token_budget"] = (*budget).into(); }
            command
        }
        A::GoalPause => json!({"type":"goal","op":"pause"}),
        A::GoalResume => json!({"type":"goal","op":"resume"}),
        A::GoalDrop => json!({"type":"goal","op":"drop"}),
        A::GetState => json!({"type":"get_state"}),
        A::GetTree => json!({"type":"get_tree"}),
        A::GetSessionStats => json!({"type":"get_session_stats"}),
        A::GetBranchMessages => json!({"type":"get_branch_messages"}),
        A::GetLastAssistantText => json!({"type":"get_last_assistant_text"}),
        A::SetSessionName { name } => json!({"type":"set_session_name","name":name}),
        A::Fork { entry } => {
            let mut command = json!({"type":"fork"});
            if let Some(entry) = entry { command["entryId"] = entry.0.clone().into(); }
            command
        }
        A::Branch { entry } => json!({"type":"branch","entryId":entry.0}),
        A::NewSession { parent_session } => {
            let mut command = json!({"type":"new_session"});
            if let Some(parent) = parent_session { command["parentSession"] = parent.clone().into(); }
            command
        }
        A::SwitchSession { session_path } => json!({"type":"switch_session","sessionPath":session_path}),
        A::OpenSession { session_dir } => json!({"type":"open_session","sessionDir":session_dir}),
        A::ExportHtml { output_path } => {
            let mut command = json!({"type":"export_html"});
            if let Some(path) = output_path { command["outputPath"] = path.clone().into(); }
            command
        }
        A::NavigateTree { .. } | A::GoalBudget { .. } | A::MemoryStatus | A::MemorySearch { .. }
        | A::MemorySave { .. } | A::MemoryClear { .. } | A::MemoryEnqueue | A::MemoryStats
        | A::MemoryDiagnose | A::MemoryQueue | A::PlanPropose { .. } => return Err(AgentError::Capability { message: "Action requires the independently released native bridge".into() }),
    };
    Ok(data)
}

/// Native direct steer/follow_up do not resolve skills. Route only skill-shaped
/// drafts through native prompt; the SDK still owns discovery and expansion.
/// These remain ordinary requests, not tracked Send turns: acknowledgement is
/// queue admission and consumed history is the sole source of user entries.
fn queued_command(
    queue: QueueKind,
    text: String,
    images: Vec<noli_protocol::ImageAttachment>,
) -> Result<Value, AgentError> {
    let skill = has_skill_invocation(&text);
    let kind = if skill { "prompt" } else { match queue {
        QueueKind::Steering => "steer",
        QueueKind::FollowUp => "follow_up",
    } };
    let mut command = image_command(kind, text, images)?;
    if skill {
        command["streamingBehavior"] = match queue {
            QueueKind::Steering => "steer",
            QueueKind::FollowUp => "followUp",
        }.into();
    }
    Ok(command)
}

/// Routing pre-check matching OMP 18.7 parseSkillInvocation/skill-tokens.
/// Do not check the available-command cache: it can be stale, and missing or
/// disabled skills must retain native prompt handling rather than a fallback.
fn has_skill_invocation(text: &str) -> bool {
    let text = text.trim_start();
    if let Some(rest) = text.strip_prefix("/skill:") {
        return !rest.split_whitespace().next().unwrap_or_default().is_empty()
            && !rest.starts_with(char::is_whitespace);
    }
    if text.starts_with('/') || text.starts_with('!') {
        return false;
    }
    if let Some(rest) = text.strip_prefix('$') {
        let rest = rest.strip_prefix('$').unwrap_or(rest);
        if rest.is_empty() || rest.starts_with([' ', '\t', '\n', '\r']) {
            return false;
        }
    }
    text.split_whitespace().any(|token| {
        let Some(name) = token.strip_prefix("/skill:") else { return false };
        let mut parts = name.split('/');
        !parts.next().unwrap_or_default().is_empty()
            && parts.next().is_none_or(|part| !part.is_empty())
            && parts.next().is_none()
    })
}

fn image_command(
    kind: &str,
    text: String,
    images: Vec<noli_protocol::ImageAttachment>,
) -> Result<Value, AgentError> {
    noli_protocol::validate_prompt(&text, &images)
        .map_err(|message| AgentError::Agent { message })?;
    let mut command = json!({ "type": kind, "message": text });
    if !images.is_empty() {
        command["images"] = Value::Array(images.into_iter().map(|image| {
            json!({ "type": "image", "data": image.data, "mimeType": image.mime_type })
        }).collect());
    }
    Ok(command)
}

fn notice(level: NoticeLevel, message: String) -> AgentEvent {
    AgentEvent::Notice { level, message, source: None }
}

fn ext(ext: ExtEvent) -> AgentEvent {
    AgentEvent::Ext { ext }
}

fn edit_tool(name: &str) -> bool {
    matches!(name.rsplit(['.', ':', '/']).next(), Some("edit" | "apply_patch"))
}

fn same_edit_input(left: &Value, right: &Value) -> bool {
    if left == right { return true; }
    let (Some(left), Some(right)) = (left.as_object(), right.as_object()) else { return false; };
    // OMP strips its harness intent `i` before tool execution; that alone does
    // not invalidate the native preview for the otherwise identical payload.
    left.iter().filter(|(key, _)| key.as_str() != "i")
        .all(|(key, value)| right.get(key) == Some(value))
        && right.keys().filter(|key| key.as_str() != "i").all(|key| left.contains_key(key))
}

/// For a conversational message, whether it is a normal final answer: an
/// assistant message that stopped with `stop`, without an error (OMP keeps
/// `stop` on an empty output it gave up retrying), not on a refusal or safety
/// stop and not on `pause_turn` (OMP samples again after it). A refused
/// request leaves no session message, so input after the last answer (a tool
/// result, a steer) means that request never answered. Other roles: `None`.
fn answered(message: &Value) -> Option<bool> {
    let role = str_field(message, "role").filter(|role| matches!(*role, "assistant" | "user" | "toolResult"))?;
    let unfinished = message.get("stopDetails").is_some_and(|details| ["type", "category"].iter()
        .any(|key| matches!(str_field(details, key), Some("refusal" | "sensitive" | "pause_turn"))))
        || str_field(message, "errorMessage").is_some_and(|error| !error.is_empty());
    Some(role == "assistant" && str_field(message, "stopReason") == Some("stop") && !unfinished)
}

fn retire_edit(rpc: &Rpc, call: &str, edit: &StreamedEdit) {
    if edit.published.is_some() && !edit.completed {
        rpc.emit(AgentEvent::ToolCompleted { call: NativeToolCallId::new(call), is_error: false, interruption: None });
    }
}

fn retire_edit_block(rpc: &Rpc, message: &str, index: usize) {
    let mut state = rpc.state.lock();
    let edits = &mut state.streamed_edits;
    if let Some(call) = edits.blocks.get_mut(message).and_then(|blocks| blocks.remove(&index))
        && !edits.blocks.values().any(|blocks| blocks.values().any(|other| other == &call))
        && edits.calls.get(&call).is_some_and(|edit| !edit.executing)
        && let Some(edit) = edits.calls.remove(&call)
    { retire_edit(rpc, &call, &edit); }
}

fn stream_edit(rpc: &Rpc, message: &str, index: usize, block: &Value, authoritative: bool) {
    let Some((call, name)) = str_field(block, "id").zip(str_field(block, "name")).filter(|(call, name)| {
        str_field(block, "type") == Some("toolCall") && !call.trim().is_empty() && edit_tool(name)
    }) else {
        retire_edit_block(rpc, message, index);
        return;
    };
    let Some(arguments) = block.get("arguments") else { return; };
    let mut state = rpc.state.lock();
    let edits = &mut state.streamed_edits;
    let old = edits.blocks.entry(message.to_owned()).or_default().insert(index, call.to_owned());
    // Providers can finalize an initially provisional id at the same content
    // index. The existing transient protocol has no rekey, so retire then start.
    let mut inherited_preview = None;
    let mut inherited_invalidated = false;
    if let Some(old) = old.filter(|old| old != call)
        && !edits.blocks.values().any(|blocks| blocks.values().any(|call| call == &old))
        && edits.calls.get(&old).is_some_and(|edit| !edit.executing)
        && let Some(edit) = edits.calls.remove(&old)
    {
        retire_edit(rpc, &old, &edit);
        if edit.arguments.as_ref().is_some_and(|old| same_edit_input(old, arguments)) {
            inherited_preview = edit.preview;
            inherited_invalidated = edit.preview_invalidated;
        } else {
            inherited_invalidated = true;
        }
    }
    let edit = edits.calls.entry(call.to_owned()).or_default();
    if edit.executing || edit.completed { return; }
    // Streaming parses (including toolcall_end's final parse) grow normally
    // while the native session finishes their previews. message_end is later:
    // pre-dispatch hooks can replace that finalized payload before execution.
    // Native generations carry no args identity, so a revision must also block
    // delayed callbacks from the prior payload, not just clear the current diff.
    if inherited_invalidated || (authoritative
        && edit.arguments.as_ref().is_some_and(|old| !same_edit_input(old, arguments)))
    {
        edit.preview = None;
        edit.preview_invalidated = true;
    }
    if let Some(preview) = inherited_preview
        && !edit.preview_invalidated
        && edit.preview.as_ref().is_none_or(|current| current.generation < preview.generation)
    { edit.preview = Some(preview); }
    let intent = str_field(block, "intent").or_else(|| arguments.get("i").and_then(Value::as_str));
    let changed = edit.name != name || edit.arguments.as_ref() != Some(arguments)
        || edit.intent.as_deref() != intent || edit.published.is_none();
    if changed {
        edit.name = name.to_owned();
        edit.arguments = Some(arguments.clone());
        edit.intent = intent.map(str::to_owned);
        edit.publish(rpc, call);
    }
}

fn stream_edit_preview(rpc: &Rpc, frame: &Value) {
    let (Some(call), Some(name), Some(update)) = (
        str_field(frame, "toolCallId"), str_field(frame, "toolName"), frame.get("update"),
    ) else { return; };
    if call.trim().is_empty() || !edit_tool(name) { return; }
    let (Some(generation), Some(files)) = (
        update.get("generation").and_then(Value::as_u64), update.get("files").and_then(Value::as_array),
    ) else { return; };
    let mut state = rpc.state.lock();
    let edit = state.streamed_edits.calls.entry(call.to_owned()).or_default();
    if edit.completed || edit.preview_invalidated
        || edit.preview.as_ref().is_some_and(|preview| preview.generation >= generation)
    { return; }
    let previews: Vec<Value> = files.iter().filter_map(|file| {
        let path = str_field(file, "path")?;
        let mut preview = serde_json::Map::new();
        preview.insert("path".into(), path.into());
        for key in ["diff", "error"] {
            if let Some(value) = str_field(file, key) { preview.insert(key.into(), value.into()); }
        }
        if let Some(line) = file.get("firstChangedLine").and_then(Value::as_u64) {
            preview.insert("firstChangedLine".into(), line.into());
        }
        Some(Value::Object(preview))
    }).collect();
    if !files.is_empty() && previews.is_empty() { return; }
    let files = Value::Array(previews);
    let changed = edit.preview.as_ref().is_none_or(|preview| preview.files != files);
    edit.preview = Some(EditPreview { generation, files });
    if edit.name.is_empty() { edit.name = name.to_owned(); }
    // Native callbacks can precede their message_update; wait for actual args.
    if changed { edit.publish(rpc, call); }
}

fn finish_edit_message(rpc: &Rpc, message: &str, final_message: Option<&Value>) {
    let dispatchable = final_message.is_some_and(|message| {
        str_field(message, "role") == Some("assistant")
            && !matches!(str_field(message, "stopReason"), Some("error" | "aborted" | "length"))
    });
    let content = final_message.and_then(|message| message.get("content")).and_then(Value::as_array);
    if dispatchable && let Some(content) = content {
        // The final parse and pre-dispatch hooks can revise args without another
        // toolcall_delta/end. Publish this authoritative snapshot before history.
        for (index, block) in content.iter().enumerate() { stream_edit(rpc, message, index, block, true); }
    }
    let mut state = rpc.state.lock();
    let edits = &mut state.streamed_edits;
    if let Some(blocks) = edits.blocks.remove(message) {
        for (index, call) in blocks {
            let retained = dispatchable && content.and_then(|blocks| blocks.get(index)).is_some_and(|block| {
                str_field(block, "type") == Some("toolCall") && str_field(block, "id") == Some(call.as_str())
                    && str_field(block, "name").is_some_and(edit_tool)
            });
            if !retained && edits.calls.get(&call).is_some_and(|edit| !edit.executing)
                && let Some(edit) = edits.calls.remove(&call)
            { retire_edit(rpc, &call, &edit); }
        }
    }
}

fn clear_unexecuted_edits(rpc: &Rpc) {
    let mut state = rpc.state.lock();
    for (call, edit) in &state.streamed_edits.calls {
        if !edit.executing { retire_edit(rpc, call, edit); }
    }
    state.streamed_edits = StreamedEdits::default();
}

fn handle_frame(rpc: &Arc<Rpc>, frame: &Value) {
    let kind = str_field(frame, "type").unwrap_or_default();
    if !matches!(kind, "response" | "ready" | "host_tool_call" | "host_tool_cancel") {
        let mut state = rpc.state.lock();
        if state.changing_session {
            state.deferred_frames.push(frame.clone());
            return;
        }
    }
    dispatch_frame(rpc, frame);
}

fn dispatch_frame(rpc: &Arc<Rpc>, frame: &Value) {
    let kind = str_field(frame, "type").unwrap_or_default();
    match kind {
        "ready" => {
            if let Some(tx) = rpc.state.lock().ready.take() {
                let _ = tx.send(frame.clone());
            }
        }
        "response" => handle_response(rpc, frame),
        "prompt_result" => handle_prompt_result(rpc, frame),
        "session_settled" => {
            rpc.state.lock().status_epoch += 1;
            rpc.emit(AgentEvent::SessionSettlement { settled: true });
            rpc.refresh_state();
        }
        "agent_start" => {
            let continues = {
                let mut state = rpc.state.lock();
                state.agent_running = true;
                state.loop_answered = None;
                state.loop_failed = false;
                std::mem::replace(&mut state.run_open, true)
            };
            rpc.emit(ext(ExtEvent::OmpRunStarted { continues }));
            rpc.emit_status(SessionStatus::Running);
        }
        "agent_end" => {
            clear_unexecuted_edits(rpc);
            let terminal = frame.get("isTerminal").and_then(Value::as_bool) != Some(false);
            let last = frame.get("messages").and_then(Value::as_array)
                .and_then(|messages| messages.iter().rev().find_map(answered));
            let succeeded = {
                let mut state = rpc.state.lock();
                state.agent_running = false;
                if terminal { state.run_open = false; }
                // Every message streams a `message_end` first (refused answers
                // included, which the frame's `messages` may lack); the frame
                // covers a loop that ended while nothing streamed. A frame whose
                // last message is no answer vetoes: OMP removed or failed the
                // streamed one afterwards.
                !state.loop_failed && state.loop_answered.or(last).unwrap_or(false) && last != Some(false)
            };
            rpc.emit(ext(ExtEvent::OmpRunEnded { terminal, succeeded }));
            rpc.emit_status(SessionStatus::Idle);
            rpc.refresh_state();
        }
        "message_start" => {
            let role = match frame.get("message").and_then(|m| str_field(m, "role")) {
                Some("user") => MessageRole::User,
                Some("assistant") => MessageRole::Assistant,
                Some("toolResult") => MessageRole::ToolResult,
                _ => MessageRole::Other,
            };
            if let Some(message) = owned(frame, "messageId") {
                rpc.emit(AgentEvent::MessageStarted {
                    message: NativeMessageId(message),
                    role,
                });
            }
        }
        "message_update" => {
            let (Some(message), Some(update)) = (
                owned(frame, "messageId"),
                frame.get("assistantMessageEvent"),
            ) else {
                return;
            };
            if matches!(str_field(update, "type"), Some("toolcall_start" | "toolcall_delta" | "toolcall_end"))
                && let Some(index) = update.get("contentIndex").and_then(Value::as_u64)
                    .and_then(|index| usize::try_from(index).ok())
            {
                let block = if str_field(update, "type") == Some("toolcall_end") {
                    update.get("toolCall")
                } else { None }.or_else(|| update.get("partial")?.get("content")?.as_array()?.get(index));
                if let Some(block) = block { stream_edit(rpc, &message, index, block, false); }
            }
            let kind = match str_field(update, "type") {
                Some("text_delta") => DeltaKind::Text,
                Some("thinking_delta") => DeltaKind::Thinking,
                Some("toolcall_delta") => DeltaKind::ToolArguments,
                _ => return,
            };
            let text = owned(update, "delta").unwrap_or_default();
            if text.is_empty() {
                return;
            }
            let block = update
                .get("contentIndex")
                .and_then(Value::as_u64)
                .and_then(|i| u32::try_from(i).ok())
                .unwrap_or(0);
            rpc.emit(AgentEvent::MessageDelta {
                message: NativeMessageId(message),
                block,
                kind,
                text,
            });
        }
        "message_end" => {
            if let Some(normal) = frame.get("message").and_then(answered) {
                rpc.state.lock().loop_answered = Some(normal);
            }
            if let Some(message) = str_field(frame, "messageId") {
                finish_edit_message(rpc, message, frame.get("message"));
                rpc.emit(AgentEvent::MessageCompleted {
                    message: NativeMessageId::new(message),
                });
                if let Some(note) = frame.get("message").filter(|note| {
                    str_field(note, "role") == Some("custom")
                        && str_field(note, "customType") == Some("advisor")
                }) {
                    let text = translate::tool_output(note);
                    if !text.trim().is_empty() {
                        rpc.emit(AgentEvent::AdvisorMessage {
                            message: NativeMessageId::new(message),
                            text,
                        });
                    }
                }
            }
            rpc.fetch_history(Fetch::Incremental);
            // Context usage moves with every user, assistant and tool-result
            // message; OMP pushes no usage event, so re-read it here to keep
            // the context meter live during long runs.
            rpc.refresh_state();
        }
        "tool_execution_start" => {
            if let Some(call) = owned(frame, "toolCallId") {
                let name = str_field(frame, "toolName").unwrap_or_default();
                if edit_tool(name) {
                    let mut state = rpc.state.lock();
                    let edit = state.streamed_edits.calls.entry(call.clone()).or_default();
                    let arguments = frame.get("args").cloned().unwrap_or(Value::Null);
                    if edit.arguments.as_ref().is_some_and(|old| !same_edit_input(old, &arguments)) {
                        edit.preview = None;
                        edit.preview_invalidated = true;
                    }
                    edit.name = name.to_owned();
                    edit.arguments = Some(arguments);
                    edit.intent = owned(frame, "intent")
                        .or_else(|| edit.arguments.as_ref()?.get("i")?.as_str().map(str::to_owned));
                    edit.executing = true;
                    edit.completed = false;
                    // Execution keeps the same identity and exact finalized args.
                    if let Some(event) = edit.event(&call) {
                        rpc.emit(event.clone());
                        edit.published = Some(event);
                    }
                    return;
                }
                rpc.emit(AgentEvent::ToolStarted {
                    call: NativeToolCallId(call),
                    name: owned(frame, "toolName").unwrap_or_default(),
                    arguments: frame.get("args").cloned().unwrap_or(Value::Null),
                    intent: owned(frame, "intent"),
                });
            }
        }
        "tool_execution_update" => {
            if let (Some(call), Some(partial)) =
                (owned(frame, "toolCallId"), frame.get("partialResult"))
            {
                rpc.emit(AgentEvent::ToolUpdated {
                    call: NativeToolCallId(call),
                    output: translate::tool_output(partial),
                });
            }
        }
        "tool_execution_end" => {
            if let Some(call) = str_field(frame, "toolCallId")
                && let Some(edit) = rpc.state.lock().streamed_edits.calls.get_mut(call)
            {
                edit.completed = true;
                edit.preview = None;
                edit.arguments = None;
                edit.published = None;
            }
            if let Some(call) = owned(frame, "toolCallId") {
                let is_error = frame
                    .get("isError")
                    .or_else(|| frame.get("result").and_then(|r| r.get("isError")))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                rpc.emit(AgentEvent::ToolCompleted {
                    call: NativeToolCallId(call),
                    is_error,
                    interruption: translate::tool_interruption(frame.get("result").unwrap_or(frame)),
                });
            }
            // Some native end frames omit toolName. Re-read those too rather
            // than missing a todo mutation until the next message boundary.
            if str_field(frame, "toolName").is_none_or(|name| name == "todo") {
                rpc.state.lock().status_epoch += 1;
                rpc.refresh_state();
            }
        }
        "queue_update" => rpc.emit(AgentEvent::QueueUpdated {
            steering: strings(frame.get("steering")),
            follow_up: strings(frame.get("followUp")),
        }),
        "auto_compaction_start" => {
            rpc.emit_status(SessionStatus::Compacting);
            rpc.emit(ext(ExtEvent::OmpCompaction {
                phase: noli_protocol::CompactionPhase::Started,
                error: None,
            }));
        }
        "auto_compaction_end" => {
            rpc.emit(ext(ExtEvent::OmpCompaction {
                phase: noli_protocol::CompactionPhase::Finished,
                error: owned(frame, "errorMessage"),
            }));
            rpc.refresh_state();
        }
        // OMP brackets every manual pass. Noli starts manual passes only through
        // `maintenance`, which already reports their start and verified outcome.
        "manual_compaction_start" | "manual_compaction_end" => {}
        "auto_retry_start" => {
            let count = |key| {
                frame
                    .get(key)
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(0)
            };
            rpc.emit_status(SessionStatus::Retrying);
            rpc.emit(ext(ExtEvent::OmpRetry {
                attempt: count("attempt"),
                max_attempts: count("maxAttempts"),
                error: owned(frame, "errorMessage").unwrap_or_default(),
            }));
        }
        "auto_retry_end" => {
            if frame.get("success").and_then(Value::as_bool) == Some(false) {
                rpc.state.lock().loop_failed = true;
            }
            rpc.refresh_state();
        }
        "model_changed"
        | "compaction_committed"
        | "retry_fallback_applied"
        | "retry_fallback_succeeded"
        | "thinking_level_changed"
        | "session_info_update"
        | "config_update" => {
            // Invalidate any pre-fallback get_state reply already in flight.
            rpc.state.lock().status_epoch += 1;
            rpc.refresh_state();
        }
        "available_commands_update" => rpc.emit(ext(ExtEvent::OmpCommandsChanged)),
        "extension_ui_request" => handle_ui_request(rpc, frame),
        "tool_stream_update" => stream_edit_preview(rpc, frame),
        "subagent_lifecycle" | "subagent_progress" => handle_subagent(rpc, kind, frame),
        // Rule matches inject guidance into OMP's agent context. The event does
        // not report a failure or even whether execution was interrupted;
        // actual notices and tool interruptions retain their own event paths.
        "ttsr_triggered" => {}
        "notice" => {
            let level = match str_field(frame, "level") {
                Some("error") => NoticeLevel::Error,
                Some("warning") => NoticeLevel::Warning,
                _ => NoticeLevel::Info,
            };
            // OMP's `COST_GATE_NOTICE_SOURCE`: the next model request was refused.
            if level == NoticeLevel::Error && str_field(frame, "source") == Some("cost-gate") {
                rpc.state.lock().loop_failed = true;
            }
            // Routine prewalk state lives in the bottom-bar status, not banners.
            if level == NoticeLevel::Info && str_field(frame, "source") == Some("prewalk") {
                return;
            }
            rpc.emit_notice(level, str_field(frame, "message").unwrap_or_default(), str_field(frame, "source"));
        }
        "command_output" => {
            if let Some(text) = owned(frame, "text") {
                rpc.emit(notice(NoticeLevel::Info, text));
            }
        }
        "extension_error" => rpc.emit(notice(
            NoticeLevel::Warning,
            format!(
                "OMP extension {} failed on {}: {}",
                str_field(frame, "extensionPath").unwrap_or("?"),
                str_field(frame, "event").unwrap_or("?"),
                str_field(frame, "error").unwrap_or("?"),
            ),
        )),
        "rpc_frame_error" => rpc.emit(notice(
            NoticeLevel::Warning,
            format!(
                "OMP dropped an oversized frame: {}",
                str_field(frame, "error").unwrap_or("?")
            ),
        )),
        "host_tool_call" => thread_control::call(rpc, frame),
        "host_tool_cancel" => thread_control::cancel(rpc, frame),
        // Known bookkeeping frames and unsupported host URI surfaces.
        "turn_end" => rpc.refresh_state(),
        "goal_updated" => {
            // get_state waits for goal tool restoration/reconciliation; a frame's
            // partial state must not fabricate an active or paused goal.
            rpc.state.lock().status_epoch += 1;
            rpc.refresh_state();
            rpc.fetch_history(Fetch::Incremental);
        }
        "turn_start"
        | "subagent_event"
        | "advisor_yielded"
        | "advisor_cost_changed"
        | "config_warnings_changed"
        | "cache_warming_start"
        | "cache_warming_end"
        | "todo_reminder"
        // todo_auto_clear only dismisses the native HUD, not the todo list.
        | "todo_auto_clear"
        | "irc_message"
        | "host_uri_request"
        | "host_uri_cancel" => {}
        other => rpc.emit(ext(ExtEvent::OmpUnrecognized {
            frame_type: other.to_owned(),
        })),
    }
}

fn failure(frame: &Value) -> RpcError {
    RpcError::Failed {
        message: owned(frame, "error").unwrap_or_else(|| "OMP command failed".into()),
        code: owned(frame, "code"),
    }
}

fn handle_response(rpc: &Arc<Rpc>, frame: &Value) {
    let success = frame
        .get("success")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let Some(id) = str_field(frame, "id") else {
        if !success {
            tracing::warn!(
                error = str_field(frame, "error").unwrap_or_default(),
                "omp rejected a command"
            );
        }
        return;
    };
    let mut state = rpc.state.lock();
    let reply = state.pending.remove(id);
    let is_prompt = str_field(frame, "command") == Some("prompt");
    match reply {
        Some(reply) => {
            let result = if success {
                Ok(frame.get("data").cloned().unwrap_or(Value::Null))
            } else {
                Err(failure(frame))
            };
            if is_prompt && state.prompts.contains_key(id) {
                if success {
                    let turn = Some(TurnId::new(id));
                    if state.prompts.insert(id.to_owned(), PromptPhase::Acked) == Some(PromptPhase::Sent) {
                        rpc.emit(AgentEvent::TurnStarted { turn: turn.clone() });
                    }
                    let local = frame
                        .get("data")
                        .and_then(|d| d.get("agentInvoked"))
                        .and_then(Value::as_bool)
                        == Some(false);
                    if local {
                        state.prompts.remove(id);
                        rpc.fetch_history(Fetch::Incremental);
                        rpc.emit(AgentEvent::SessionSettlement { settled: false });
                        let rpc = Arc::clone(rpc);
                        tokio::spawn(async move {
                            match rpc
                                .request_within(ABORT_TIMEOUT, json!({"type":"get_state"}))
                                .await
                            {
                                Ok(data) => {
                                    rpc.emit(AgentEvent::SessionSettlement {
                                        settled: data.get("isSettled").and_then(Value::as_bool)
                                            == Some(true),
                                    });
                                    rpc.emit(AgentEvent::TurnEnded {
                                        turn,
                                        end: TurnEnd::Completed,
                                        error: None,
                                    });
                                }
                                Err(error) => {
                                    // Preserve the lease until native settlement or process exit.
                                    rpc.emit(AgentEvent::TurnEnded {
                                        turn,
                                        end: TurnEnd::Failed,
                                        error: Some(TurnError {
                                            message: error.to_string(),
                                            retryable: false,
                                        }),
                                    });
                                }
                            }
                        });
                    }
                } else {
                    state.prompts.remove(id);
                }
            }
            let _ = reply.send(result);
        }
        None if is_prompt && !success && state.prompts.remove(id).is_some() => {
            // A second response for an accepted prompt: OMP was busy.
            let RpcError::Failed { message, .. } = failure(frame) else {
                return;
            };
            rpc.emit(AgentEvent::TurnEnded {
                turn: Some(TurnId::new(id)),
                end: TurnEnd::Failed,
                error: Some(TurnError {
                    message,
                    retryable: false,
                }),
            });
        }
        None => tracing::debug!(id, "omp response for no pending request"),
    }
}

fn handle_prompt_result(rpc: &Rpc, frame: &Value) {
    rpc.state.lock().status_epoch += 1;
    rpc.emit(AgentEvent::SessionSettlement {
        settled: frame.get("sessionSettled").and_then(Value::as_bool) == Some(true),
    });
    if let Some(id) = str_field(frame, "id")
        && rpc.state.lock().prompts.remove(id).is_some()
    {
        let (end, error) = match str_field(frame, "status") {
            Some("completed") => (TurnEnd::Completed, None),
            Some("aborted") => (TurnEnd::Interrupted, None),
            _ => {
                let error = frame.get("error");
                (
                    TurnEnd::Failed,
                    Some(TurnError {
                        message: error
                            .and_then(|e| owned(e, "message"))
                            .unwrap_or_else(|| "OMP reported an error".into()),
                        retryable: error
                            .and_then(|e| e.get("retryable"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    }),
                )
            }
        };
        rpc.emit(AgentEvent::TurnEnded {
            turn: Some(TurnId::new(id)),
            end,
            error,
        });
    }
    rpc.fetch_history(Fetch::Incremental);
}

fn valid_ask_questions(questions: &[noli_protocol::AskQuestion]) -> bool {
    let mut ids = HashSet::new();
    !questions.is_empty() && questions.iter().enumerate().all(|(index, question)| {
        let mut labels = HashSet::new();
        !question.id.is_empty() && ids.insert(&question.id)
            && question.options.iter().all(|option| labels.insert(&option.label))
            && question.recommended.is_none_or(|index| index < question.options.len())
            && question.form.as_ref().is_none_or(|form| {
                if form.inactivity_timeout_ms.is_some_and(|ms| index != 0 || ms == 0
                    || tokio::time::Instant::now().checked_add(Duration::from_millis(ms)).is_none())
                {
                    return false;
                }
                if form.text.is_some() {
                    question.options.is_empty() && !question.multi
                        && question.recommended.is_none() && form.initial.is_empty()
                } else {
                    let mut initial = HashSet::new();
                    let custom = !form.custom_value.trim().is_empty();
                    (!custom || (form.custom && (question.multi || form.initial.is_empty())))
                        && (question.multi || form.initial.len() <= 1)
                        && form.initial.iter().all(|label| labels.contains(label) && initial.insert(label))
                }
            })
    }) && (questions[0].form.as_ref().and_then(|form| form.inactivity_timeout_ms).is_none()
        || questions.iter().all(|question| question.form.is_some()))
}

fn validate_ask_answers(questions: &[noli_protocol::AskQuestion], answers: &[noli_protocol::AskAnswer], required: bool) -> Result<(), AgentError> {
    let invalid = |message: String| AgentError::Input { message };
    if answers.len() != questions.len() {
        return Err(invalid(format!("ask requires {} answers in question order", questions.len())));
    }
    for (question, answer) in questions.iter().zip(answers) {
        if answer.id != question.id {
            return Err(invalid(format!("ask answer must have id {} in question order", question.id)));
        }
        let mut selected = HashSet::new();
        for label in &answer.selected_options {
            if !question.options.iter().any(|option| &option.label == label) || !selected.insert(label) {
                return Err(invalid(format!("ask answer {} contains an unknown or duplicate option", question.id)));
            }
        }
        let form = question.form.as_ref();
        let text = form.is_some_and(|form| form.text.is_some());
        let custom = ask_custom_input(question, answer);
        if let Some(form) = form {
            if !text && !form.custom && custom.is_some() {
                return Err(invalid(format!("ask answer {} does not allow custom input", question.id)));
            }
            if required && form.required && answer.selected_options.is_empty()
                && custom.is_none_or(|value| value.trim().is_empty())
            {
                return Err(invalid(format!("ask answer {} is required", question.id)));
            }
        }
        if !question.multi && (answer.selected_options.len() > 1 || (!answer.selected_options.is_empty() && custom.is_some())) {
            return Err(invalid(format!("ask answer {} is single-select but carries multiple answers", question.id)));
        }
    }
    Ok(())
}

fn ask_custom_input<'a>(question: &noli_protocol::AskQuestion, answer: &'a noli_protocol::AskAnswer) -> Option<&'a str> {
    if question.form.as_ref().is_some_and(|form| form.text.is_some()) {
        Some(answer.custom_input.as_deref().unwrap_or_default())
    } else if question.form.is_some() {
        answer.custom_input.as_deref().filter(|value| !value.trim().is_empty())
    } else {
        answer.custom_input.as_deref().map(str::trim).filter(|value| !value.is_empty())
    }
}

fn ask_response(questions: &[noli_protocol::AskQuestion], answers: &[noli_protocol::AskAnswer]) -> Result<Value, AgentError> {
    validate_ask_answers(questions, answers, true)?;
    let mut result = Vec::with_capacity(answers.len());
    for (question, answer) in questions.iter().zip(answers) {
        let mut value = json!({"id": answer.id, "selectedOptions": answer.selected_options});
        if let Some(custom) = ask_custom_input(question, answer) {
            // OMP trims native customInput. Encode form drafts only here, so
            // the trusted form extension can recover the literal UI input.
            value["customInput"] = if question.form.is_some() {
                serde_json::to_string(custom)
                    .map_err(|error| AgentError::Input { message: format!("could not encode form input: {error}") })?.into()
            } else {
                custom.into()
            };
        }
        result.push(value);
    }
    Ok(Value::Array(result))
}

fn handle_ui_request(rpc: &Arc<Rpc>, frame: &Value) {
    let id = owned(frame, "id").unwrap_or_default();
    let title = owned(frame, "title").unwrap_or_default();
    let timeout_ms = frame.get("timeout").and_then(Value::as_u64);
    let mut custom = None;
    let (method, title, input) = match str_field(frame, "method").unwrap_or_default() {
        "ask" => {
            let questions = frame.get("questions").cloned()
                .and_then(|value| serde_json::from_value::<Vec<noli_protocol::AskQuestion>>(value).ok());
            let Some(questions) = questions.filter(|questions| valid_ask_questions(questions)) else {
                rpc.emit_notice(NoticeLevel::Error, "OMP sent an invalid native ask dialog", None);
                if !id.is_empty() {
                    let rpc = Arc::clone(rpc);
                    tokio::spawn(async move {
                        let _ = rpc.write_line(&json!({"type":"extension_ui_response", "id":id, "cancelled":true})).await;
                    });
                }
                return;
            };
            (InputMethod::Ask, title, InputKind::Ask { questions })
        }
        "select" => {
            let options = strings(frame.get("options"));
            match title.strip_prefix("Allow tool: ") {
                Some(rest) if options == ["Approve", "Deny"] => {
                    let (tool, detail) = rest.split_once('\n').unwrap_or((rest, ""));
                    let first = format!("Allow tool: {tool}");
                    (
                        InputMethod::Approval,
                        first,
                        InputKind::Approval {
                            tool: Some(tool.to_owned()),
                            detail: detail.to_owned(),
                        },
                    )
                }
                _ => {
                    let details = frame.get("optionDetails").and_then(Value::as_array);
                    let has_other = options.iter().any(|label| label == OMP_OTHER_OPTION);
                    let options: Vec<SelectOption> = options
                        .into_iter()
                        .enumerate()
                        .filter(|(_, label)| label != OMP_OTHER_OPTION)
                        .map(|(i, label)| SelectOption {
                            label,
                            description: details
                                .and_then(|d| d.get(i))
                                .and_then(|d| owned(d, "description")),
                            preview: details.and_then(|d| d.get(i)).and_then(|d| owned(d, "preview")),
                        })
                        .collect();
                    custom = has_other.then(|| {
                        (
                            title.clone(),
                            options.iter().map(|o| o.label.clone()).collect(),
                        )
                    });
                    let custom = has_other;
                    (
                        InputMethod::Select,
                        title,
                        InputKind::Select { options, custom },
                    )
                }
            }
        }
        "confirm" => (
            InputMethod::Confirm,
            title,
            InputKind::Confirm {
                message: owned(frame, "message").unwrap_or_default(),
            },
        ),
        "input" => (
            InputMethod::Text,
            title,
            InputKind::Text {
                placeholder: owned(frame, "placeholder"),
            },
        ),
        "editor" => {
            let custom = {
                let mut state = rpc.state.lock();
                if state
                    .custom_answer
                    .as_ref()
                    .is_some_and(|c| Instant::now() >= c.expires)
                {
                    state.custom_answer = None;
                }
                // Only the follow-up carries the select's title; any other
                // editor is a separate question for the user.
                state.custom_answer.take_if(|c| c.title == title)
            };
            if let Some(CustomAnswer { value, .. }) = custom {
                // The follow-up to an "Other" pick: answer it with the text the
                // user already typed instead of asking again.
                if !id.is_empty() {
                    let rpc = Arc::clone(rpc);
                    tokio::spawn(async move {
                        let response =
                            json!({"type":"extension_ui_response", "id":id, "value":value});
                        if let Err(error) = rpc.write_line(&response).await {
                            tracing::warn!(?error, "answering OMP's custom-input editor failed");
                        }
                    });
                }
                return;
            }
            (
                InputMethod::Editor,
                title,
                InputKind::Editor {
                    prefill: owned(frame, "prefill"),
                },
            )
        }
        "cancel" => {
            if let Some(target) = owned(frame, "targetId") {
                let mut state = rpc.state.lock();
                let open = state.inputs.remove(&target).is_some();
                let answering = state.answering.contains(&target);
                if answering {
                    state.cancelled_answers.insert(target.clone());
                }
                if open || answering {
                    rpc.emit(AgentEvent::InputCancelled {
                        request: NativeRequestId(target),
                    });
                }
            }
            return;
        }
        "notify" => {
            let level = match str_field(frame, "notifyType") {
                Some("error") => NoticeLevel::Error,
                Some("warning") => NoticeLevel::Warning,
                _ => NoticeLevel::Info,
            };
            let message = str_field(frame, "message").unwrap_or_default();
            rpc.emit_notice(level, message, None);
            return;
        }
        "setStatus" => {
            if str_field(frame, "statusKey") == Some("noli.prewalk-implementation") {
                rpc.state.lock().prewalk_planning = str_field(frame, "statusText").is_some();
            } else if str_field(frame, "statusKey") == Some("noli.prewalk-adopting") {
                rpc.state.lock().prewalk_adopting = str_field(frame, "statusText").is_some();
            }
            rpc.emit(ext(ExtEvent::OmpStatus {
                key: owned(frame, "statusKey").unwrap_or_default(),
                text: owned(frame, "statusText"),
            }));
            return;
        }
        "setWidget" => {
            rpc.emit(ext(ExtEvent::OmpWidget {
                key: owned(frame, "widgetKey").unwrap_or_default(),
                lines: frame
                    .get("widgetLines")
                    .filter(|l| l.is_array())
                    .map(|l| strings(Some(l))),
            }));
            return;
        }
        "open_url" => {
            if let Some(url) = owned(frame, "url") {
                rpc.emit(ext(ExtEvent::OmpOpenUrl {
                    url,
                    launch_url: owned(frame, "launchUrl"),
                    instructions: owned(frame, "instructions"),
                }));
            }
            return;
        }
        "setTitle" => {
            rpc.emit(notice(
                NoticeLevel::Info,
                format!("OMP extension set the terminal title: {title}"),
            ));
            return;
        }
        "set_editor_text" => {
            rpc.emit(ext(ExtEvent::OmpEditorText {
                text: owned(frame, "text").unwrap_or_default(),
            }));
            return;
        }
        other => {
            rpc.emit(ext(ExtEvent::OmpUnrecognized {
                frame_type: format!("extension_ui_request:{other}"),
            }));
            if !id.is_empty() {
                let rpc = Arc::clone(rpc);
                tokio::spawn(async move {
                    let _ = rpc
                        .write_line(
                            &json!({"type":"extension_ui_response", "id":id, "cancelled":true}),
                        )
                        .await;
                });
            }
            return;
        }
    };
    if id.is_empty() {
        rpc.emit(notice(
            NoticeLevel::Warning,
            "OMP dialog request omitted its response ID".into(),
        ));
        return;
    }
    let inactivity = match &input {
        InputKind::Ask { questions } => form_input::Inactivity::new(questions),
        _ => None,
    };
    // A form's idle deadline is host-owned; an absolute deadline would make
    // older clients incorrectly expire it while the user is still editing.
    let timeout_ms = if inactivity.is_some() { None } else { timeout_ms };
    let changed = inactivity.as_ref().map(|timer| Arc::clone(&timer.changed));
    {
        let mut state = rpc.state.lock();
        // A reused native id belongs to a new input, never an old writer.
        state.answering.remove(&id);
        state.cancelled_answers.remove(&id);
        state.inputs.insert(
            id.clone(),
            OpenInput {
                method,
                deadline: timeout_ms
                    .and_then(|ms| Instant::now().checked_add(Duration::from_millis(ms))),
                custom,
                questions: match &input {
                    InputKind::Ask { questions } => questions.clone(),
                    _ => Vec::new(),
                },
                inactivity,
            },
        );
    }
    if let Some(changed) = changed {
        form_input::spawn(rpc, id.clone(), changed);
    }
    {
        let mut state = rpc.state.lock();
        // A local extension command can await UI before its prompt response.
        // With no running agent and exactly one in-flight prompt, that dialog
        // proves delivery. Never let a pending B steal a running A's inputs.
        if !state.agent_running && state.prompts.len() == 1
            && let Some((turn, phase)) = state.prompts.iter_mut().next()
            && *phase == PromptPhase::Sent
        {
            *phase = PromptPhase::Acked;
            rpc.emit(AgentEvent::TurnStarted { turn: Some(TurnId::new(turn.as_str())) });
        }
    }
    rpc.emit(AgentEvent::InputRequested {
        request: NativeRequestId(id),
        title,
        input,
        timeout_ms,
    });
}

fn handle_subagent(rpc: &Rpc, kind: &str, frame: &Value) {
    let Some(payload) = frame.get("payload") else {
        return;
    };
    let mut state = rpc.state.lock();
    if kind == "subagent_lifecycle" {
        let Some(id) = owned(payload, "id") else {
            return;
        };
        let status = str_field(payload, "status").unwrap_or_default();
        if matches!(status, "completed" | "failed" | "aborted") {
            if rpc.bridge.is_some() {
                if let Some(row) = state.subagents.get_mut(&id) {
                    row.status = status.into();
                    row.current_tool = None;
                }
            } else {
                state.subagents.remove(&id);
            }
            state.finished_subagents.insert(id);
        } else {
            state.finished_subagents.remove(&id);
            let info = state
                .subagents
                .entry(id.clone())
                .or_insert_with(|| SubagentInfo {
                    id,
                    agent: String::new(),
                    description: None,
                    status: String::new(),
                    task: None,
                    current_tool: None,
                    last_intent: None,
                    tool_count: 0,
                    tokens: 0,
                    cost: 0.0,
                    duration_ms: 0,
                    state: noli_protocol::ChildState::Unknown,
                    kind: noli_protocol::ChildKind::Sub,
                    live: true,
                    streaming: false,
                    definition: None,
                    parent_id: None,
                    created_at: 0,
                    last_activity: 0,
                    model: None,
                    effort: None,
                    requests: None,
                    context_tokens: None,
                    context_window: None,
                    input_tokens: None,
                    output_tokens: None,
                    session_cost: None,
                    cost_total: None,
                    cost_task_results: None,
                    cost_advisors: None,
                    cost_subscription: None,
                    cost_advisor_subscription: None,
                    tokens_per_second: None,
                });
            info.agent = owned(payload, "agent").unwrap_or_default();
            info.description = owned(payload, "description").or(info.description.take());
            info.status = if status == "started" {
                "running".into()
            } else {
                status.to_owned()
            };
        }
    } else {
        let Some(progress) = payload.get("progress") else {
            return;
        };
        let Some(id) = owned(progress, "id") else {
            return;
        };
        let status = owned(progress, "status").unwrap_or_default();
        if state.finished_subagents.contains(&id)
            && !matches!(status.as_str(), "completed" | "failed" | "aborted")
        {
            if rpc.bridge.is_some() {
                state.finished_subagents.remove(&id);
            } else {
                return;
            }
        }
        if matches!(status.as_str(), "completed" | "failed" | "aborted") {
            if rpc.bridge.is_some() {
                if let Some(row) = state.subagents.get_mut(&id) {
                    row.status = status.clone();
                    row.current_tool = None;
                    if let Some(value) = progress.get("toolCount").and_then(Value::as_u64) {
                        row.tool_count = value;
                    }
                    if let Some(value) = progress.get("tokens").and_then(Value::as_u64) {
                        row.tokens = value;
                    }
                    if let Some(value) = progress.get("cost").and_then(Value::as_f64) {
                        row.cost = value;
                    }
                    if let Some(value) = progress.get("durationMs").and_then(Value::as_u64) {
                        row.duration_ms = value;
                    }
                }
            } else {
                state.subagents.remove(&id);
            }
            state.finished_subagents.insert(id);
        } else {
            let number = |key| progress.get(key).and_then(Value::as_f64).unwrap_or(0.0);
            state.subagents.insert(
                id.clone(),
                SubagentInfo {
                    id,
                    agent: owned(progress, "agent").unwrap_or_default(),
                    description: owned(progress, "description"),
                    status,
                    task: owned(progress, "task").or_else(|| owned(payload, "task")),
                    current_tool: owned(progress, "currentTool"),
                    last_intent: owned(progress, "lastIntent"),
                    tool_count: number("toolCount") as u64,
                    tokens: number("tokens") as u64,
                    cost: number("cost"),
                    duration_ms: number("durationMs") as u64,
                    state: noli_protocol::ChildState::Unknown,
                    kind: noli_protocol::ChildKind::Sub,
                    live: true,
                    streaming: false,
                    definition: None,
                    parent_id: None,
                    created_at: 0,
                    last_activity: 0,
                    model: None,
                    effort: None,
                    requests: None,
                    context_tokens: None,
                    context_window: None,
                    input_tokens: None,
                    output_tokens: None,
                    session_cost: None,
                    cost_total: None,
                    cost_task_results: None,
                    cost_advisors: None,
                    cost_subscription: None,
                    cost_advisor_subscription: None,
                    tokens_per_second: None,
                },
            );
        }
    }
    let agents = state.subagents.values().cloned().collect();
    drop(state);
    rpc.emit(ext(ExtEvent::OmpSubagents { agents }));
    // A child can drain background work without another root agent_end.
    rpc.refresh_state();
    if let Some(bridge) = &rpc.bridge {
        bridge.progress(rpc);
    }
}

/// Recorded entries kept, newest last, as places to resume when OMP no longer
/// knows the cursor.
const RECENT_ENTRIES: usize = 128;
/// Largest single entry reassembled from bridge history fragments: what one
/// OMP RPC frame could carry before.
const ENTRY_LIMIT: u64 = 64 * 1024 * 1024;

/// The newest compaction entry history has delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Compaction {
    id: String,
    method: Option<String>,
}

/// The append-history cursor of the session the process serves.
#[derive(Debug, Default)]
struct HistorySync {
    seen: HashSet<String>,
    cursor: Option<String>,
    leaf: Option<Option<String>>,
    /// The host's most recently recorded entries, oldest first, ending with
    /// `cursor`. OMP can lose entries it never persisted before a restart;
    /// history then resumes after the newest one it still has.
    recent: VecDeque<String>,
    compaction: Option<Compaction>,
}

impl HistorySync {
    /// Continues after the newest of `recent` (oldest first), entries the
    /// host already recorded.
    fn after(recent: Vec<String>) -> Self {
        let mut recent = VecDeque::from(recent);
        while recent.len() > RECENT_ENTRIES {
            recent.pop_front();
        }
        Self { cursor: recent.back().cloned(), recent, ..Self::default() }
    }

    /// Emits every entry not yet emitted, in append order, then the leaf
    /// when it moved. Returns an error instead of hiding failed reads.
    ///
    /// Pages through the bridge's `history.entries` when it serves them;
    /// OMP's own `get_entries` answers with the whole tail in one response,
    /// which a long session pushes past OMP's 64 MiB frame limit. Each page
    /// advances the cursor, so a failure never repeats what was delivered.
    async fn fetch(&mut self, rpc: &Arc<Rpc>) -> Result<(), RpcError> {
        loop {
            let since = self.cursor.is_some();
            let paged = match &rpc.bridge {
                Some(bridge) => self.pages(rpc, bridge).await,
                None => Ok(false),
            };
            let result = match paged {
                Ok(true) => Ok(()),
                Ok(false) => self.whole(rpc).await,
                Err(error) => Err(error),
            };
            match result {
                Ok(()) => return Ok(()),
                Err(RpcError::Failed { code: Some(code), .. }) if code == "unknown_since" && self.cursor.is_some() => {
                    if self.recent.back() == self.cursor.as_ref() {
                        self.recent.pop_back();
                    }
                    self.cursor = self.recent.back().cloned();
                    if self.cursor.is_none() {
                        rpc.emit(AgentEvent::HistoryResyncRequired);
                        *self = Self::default();
                    }
                }
                Err(error) => {
                    tracing::warn!(?error, since, paged = rpc.bridge.is_some(), "omp history read failed");
                    return Err(error);
                }
            }
        }
    }

    /// Reads everything after the cursor through `history.entries`; `false`
    /// when the bridge cannot serve it now (method not advertised, no adopted
    /// session, a dropped connection), so OMP's own read still runs.
    async fn pages(&mut self, rpc: &Arc<Rpc>, bridge: &Arc<bridge::Bridge>) -> Result<bool, RpcError> {
        let bridge_error = |error: AgentError| match error {
            AgentError::Child { code, message } => RpcError::Failed { code: Some(code), message },
            error => RpcError::Failed { code: None, message: error.to_string() },
        };
        let mut since = self.cursor.clone();
        // An entry larger than a page: its id, JSON text length and text so far.
        let mut partial: Option<(String, u64, String)> = None;
        let mut text_units = 0u64;
        let mut first = true;
        loop {
            let page = match bridge.history_entries(rpc, since.as_deref(), text_units).await {
                Ok(Some(page)) => page,
                Err(AgentError::Child { code, message }) if code == "unknown_since" => {
                    return Err(RpcError::Failed { code: Some(code), message });
                }
                Ok(None) | Err(_) if first => return Ok(false),
                Ok(None) => return Err(RpcError::Failed { code: None, message: "Bridge stopped serving history.entries mid-read".into() }),
                Err(error) => return Err(bridge_error(error)),
            };
            first = false;
            let mut progressed = !page.entries.is_empty();
            for raw in &page.entries {
                since = Some(owned(raw, "id").ok_or_else(|| RpcError::Failed { code: None, message: "Bridge history entry has no id".into() })?);
                self.take(rpc, raw);
            }
            if let Some(fragment) = page.partial {
                progressed = true;
                let (id, total, text) = partial.get_or_insert_with(|| (fragment.id.clone(), fragment.total, String::new()));
                if *id != fragment.id || *total != fragment.total || fragment.total > ENTRY_LIMIT {
                    return Err(RpcError::Failed { code: None, message: "Bridge history fragments do not belong to one entry".into() });
                }
                text.push_str(&fragment.text);
                text_units += fragment.text.encode_utf16().count() as u64;
                if text_units == *total {
                    let raw: Value = serde_json::from_str(text)
                        .map_err(|error| RpcError::Failed { code: None, message: format!("Bridge history entry is not JSON: {error}") })?;
                    if owned(&raw, "id").as_deref() != Some(id.as_str()) {
                        return Err(RpcError::Failed { code: None, message: "Bridge history entry changed identity".into() });
                    }
                    since = Some(fragment.id);
                    self.take(rpc, &raw);
                    partial = None;
                    text_units = 0;
                }
            }
            if !page.more {
                if partial.is_some() {
                    return Err(RpcError::Failed { code: None, message: "Bridge history ended inside an entry".into() });
                }
                self.leaf_moved(rpc, page.leaf_id);
                return Ok(true);
            }
            if !progressed {
                return Err(RpcError::Failed { code: None, message: "Bridge history page made no progress".into() });
            }
        }
    }

    /// Reads everything after the cursor in one `get_entries` response.
    async fn whole(&mut self, rpc: &Rpc) -> Result<(), RpcError> {
        let mut command = json!({ "type": "get_entries" });
        if let Some(since) = &self.cursor {
            command["since"] = Value::String(since.clone());
        }
        let data = rpc.request(command).await?;
        for raw in data.get("entries").and_then(Value::as_array).into_iter().flatten() {
            self.take(rpc, raw);
        }
        self.leaf_moved(rpc, owned(&data, "leafId"));
        Ok(())
    }

    /// Records one raw entry and emits it unless already emitted.
    fn take(&mut self, rpc: &Rpc, raw: &Value) {
        if str_field(raw, "type") == Some("compaction") && let Some(id) = owned(raw, "id") {
            self.compaction = Some(Compaction { id, method: owned(raw, "method") });
        }
        let Some(entry) = translate::entry(raw) else {
            return;
        };
        self.cursor = Some(entry.id.0.clone());
        self.recent.push_back(entry.id.0.clone());
        if self.recent.len() > RECENT_ENTRIES {
            self.recent.pop_front();
        }
        if self.seen.insert(entry.id.0.clone()) {
            rpc.emit(AgentEvent::HistoryAppended { entry });
        }
    }

    fn leaf_moved(&mut self, rpc: &Rpc, leaf: Option<String>) {
        if self.leaf.as_ref() != Some(&leaf) {
            rpc.emit(AgentEvent::HistoryLeafChanged { leaf: leaf.clone().map(noli_protocol::NativeEntryId) });
            self.leaf = Some(leaf);
        }
    }
}

/// Keeps the `get_entries` cursor and emits every new entry once, in append
/// order. Branches run here, between fetches.
async fn history_loop(rpc: Arc<Rpc>, mut requests: mpsc::UnboundedReceiver<Fetch>, mut sync: HistorySync) {
    let mut exited = rpc.exited.clone();
    let mut queued: Option<Fetch> = None;
    loop {
        let first = match queued.take() {
            Some(fetch) => fetch,
            None => tokio::select! {
                fetch = requests.recv() => match fetch {
                    Some(fetch) => fetch,
                    None => return,
                },
                _ = exited.wait_for(|e| *e) => return,
            },
        };
        match first {
            Fetch::Barrier { reply } => {
                let result = sync.fetch(&rpc).await.map(|()| sync.compaction.clone()).map_err(AgentError::from);
                let _ = reply.send(result);
                continue;
            }
            Fetch::Branch { entry, reply } => {
                let result = branch(&rpc, &mut sync, &entry).await;
                let closed = matches!(result, Err(RpcError::Closed(_)));
                let _ = reply.send(result);
                if closed {
                    return;
                }
                continue;
            }
            Fetch::NativeChange { command, reply } => {
                let result = native_change(&rpc, &mut sync, command).await;
                let closed = matches!(&result, Err(RpcError::Closed(_)));
                let _ = reply.send(result);
                if closed { return; }
                continue;
            }
            Fetch::Incremental => {}
        }
        while let Ok(next) = requests.try_recv() {
            match next {
                Fetch::Incremental => {}
                branch @ (Fetch::Branch { .. } | Fetch::Barrier { .. } | Fetch::NativeChange { .. }) => {
                    queued = Some(branch);
                    break;
                }
            }
        }
        if let Err(error) = sync.fetch(&rpc).await
            && matches!(error, RpcError::Closed(_))
        {
            return;
        }
    }
}

/// Re-reads `get_state` once per wake-up and emits it. One request is in
/// flight at a time, and wake-ups during it collapse into a single re-read, so
/// a burst of messages costs at most two requests. A reply that a status frame
/// overtook (say `agent_end` while `get_state` was in flight) is stale and is
/// re-read rather than emitted.
async fn state_loop(rpc: Arc<Rpc>, wake: Arc<Notify>) {
    let mut exited = rpc.exited.clone();
    let mut pending_settlement = false;
    loop {
        tokio::select! {
            () = wake.notified() => {}
            () = tokio::time::sleep(Duration::from_secs(1)),
                if pending_settlement || rpc.bridge.as_ref().is_some_and(|bridge| bridge.needs_reconcile()) => {}
            _ = exited.wait_for(|e| *e) => return,
        }
        loop {
            let epoch = rpc.state.lock().status_epoch;
            if rpc.state.lock().changing_session { break; }
            match rpc.request(json!({ "type": "get_state" })).await {
                Ok(data) => {
                    let mut state = rpc.state.lock();
                    if state.status_epoch != epoch || state.changing_session {
                        continue;
                    }
                    // A non-terminal yield may drain without another agent_end.
                    // Keep observing native quiescence, never infer it from idle.
                    let was_pending = pending_settlement;
                    pending_settlement =
                        data.get("isSettled").and_then(Value::as_bool) == Some(false);
                    if pending_settlement != was_pending {
                        state.status_epoch += 1;
                    }
                    emit_state(&rpc.hub, &data);
                    drop(state);
                    // Explain an unsettled session; one more read clears it once settled.
                    if let Some(bridge) = &rpc.bridge
                        && (pending_settlement || was_pending || bridge.needs_reconcile())
                    {
                        bridge.refresh_work(&rpc);
                    }
                }
                Err(RpcError::Closed(_)) => return,
                Err(error) => tracing::debug!(?error, "omp get_state refresh failed"),
            }
            break;
        }
    }
}

/// A native identity/navigation change cannot release queued frames until its
/// history is reconciled. Fail the history owner while retaining OMP details.
fn unreconciled_session_history(error: RpcError) -> RpcError {
    RpcError::Closed(format!("Native session history could not be reconciled: {error:?}"))
}

/// Release queued native frames only after binding/history attribution is known.
fn finish_session_change(rpc: &Arc<Rpc>) {
    loop {
        let frames = {
            let mut state = rpc.state.lock();
            if state.deferred_frames.is_empty() {
                state.changing_session = false;
                state.status_epoch += 1;
                break;
            }
            std::mem::take(&mut state.deferred_frames)
        };
        for frame in frames { dispatch_frame(rpc, &frame); }
    }
    rpc.refresh_state();
}

/// Runs identity changes on the history owner, never racing an old history read.
async fn native_change(rpc: &Arc<Rpc>, sync: &mut HistorySync, command: Value) -> Result<Value, RpcError> {
    let command_kind = command["type"].as_str().unwrap_or_default().to_owned();
    let requires_new_identity = matches!(command_kind.as_str(), "fork" | "branch" | "new_session");
    sync.fetch(rpc).await?;
    let before = rpc.request(json!({"type":"get_state"})).await?;
    if before["sessionId"].as_str() != rpc.state.lock().session_id.as_deref() {
        return Err(RpcError::Closed("Native identity already differs from its binding".into()));
    }
    if before["isSettled"].as_bool() != Some(true) {
        return Err(RpcError::Failed { code: Some("session_busy".into()), message: "Wait for native work and goal continuation to settle before changing sessions".into() });
    }
    if let Some(bridge) = &rpc.bridge {
        let work = bridge.request(rpc, "work.get", json!({}), false).await
            .map_err(|e| RpcError::Failed { code: Some("session_busy".into()), message: e.to_string() })?;
        if work["settled"].as_bool() != Some(true) {
            return Err(RpcError::Failed { code: Some("session_busy".into()), message: "Native background work has not settled".into() });
        }
    }
    {
        let mut state = rpc.state.lock();
        if state.agent_running || !state.prompts.is_empty() || state.maintenance.is_some() {
            return Err(RpcError::Failed { code: Some("session_busy".into()), message: "Native session has admitted work".into() });
        }
        state.changing_session = true;
        state.status_epoch += 1;
    }
    thread_control::cancel_for_session_change(rpc).await?;
    let outcome = if command_kind == "bridge_navigation" {
        native_bridge_request(rpc, "tree.navigate", command["params"].clone()).await.map_err(|error| {
            match error {
                AgentError::Transport { .. } => RpcError::Closed("Native navigation bridge outcome is unknown".into()),
                other => RpcError::Failed { code: Some("native_navigation_failed".into()), message: other.to_string() },
            }
        })
    } else { rpc.request(command).await };
    let response = match outcome {
        Ok(data) => data,
        Err(error) => {
            let snapshot = rpc.request(json!({"type":"get_state"})).await
                .map_err(|_| RpcError::Closed("Rejected session change could not be reconciled".into()))?;
            if snapshot["sessionId"] != before["sessionId"] || snapshot["sessionFile"] != before["sessionFile"] {
                return Err(RpcError::Closed("Rejected session change replaced the native transcript".into()));
            }
            if command_kind == "bridge_navigation" && !matches!(&error, RpcError::Closed(_)) {
                sync.fetch(rpc).await.map_err(unreconciled_session_history)?;
                emit_state(&rpc.hub, &snapshot);
            }
            finish_session_change(rpc);
            return Err(error);
        }
    };
    let unknown = |why: String| RpcError::Closed(format!("Native session change outcome unknown: {why}"));
    let snapshot = rpc.request(json!({"type":"get_state"})).await.map_err(|e| unknown(format!("{e:?}")))?;
    let session_id = owned(&snapshot, "sessionId").filter(|id| !id.is_empty()).ok_or_else(|| unknown("missing sessionId".into()))?;
    let session_file = owned(&snapshot, "sessionFile");
    // Upstream selects open_session's newest nonempty file and rolls back
    // recorded-cwd changes. Corroborate only that selected target, not older files.
    if command_kind == "open_session" && response["cancelled"].as_bool() != Some(true) {
        let workspace = rpc.state.lock().workspace.clone();
        if let Some(workspace) = workspace {
            let path = session_file.clone().ok_or_else(|| unknown("target has no session file".into()))?;
            validate_session_workspace(&NativeSessionAction::SwitchSession { session_path: path }, &workspace).await
                .map_err(|_| unknown("selected target workspace could not be confirmed".into()))?;
        }
    }
    if before["sessionId"] == snapshot["sessionId"] {
        if before["sessionFile"] != snapshot["sessionFile"] {
            return Err(unknown("changed transcript reused the old identity".into()));
        }
        if requires_new_identity && response["cancelled"].as_bool() != Some(true) {
            return Err(unknown("action reported success without a new identity".into()));
        }
        if command_kind == "bridge_navigation" {
            // The transcript identity is stable but navigation can append a
            // summary and change the visible leaf; publish both before frames.
            sync.fetch(rpc).await.map_err(unreconciled_session_history)?;
        }
        emit_state(&rpc.hub, &snapshot);
        finish_session_change(rpc);
        return Ok(json!({"response":response,"binding":null}));
    }
    if response["cancelled"].as_bool() == Some(true) {
        return Err(unknown("cancelled action changed identity".into()));
    }
    let replaces = {
        let mut state = rpc.state.lock();
        let replaces = state.session_id.replace(session_id.clone());
        state.status_epoch += 1;
        if let Some(bridge) = &rpc.bridge { bridge.reset_session(); }
        for (request, _) in state.inputs.drain() {
            rpc.emit(AgentEvent::InputCancelled { request: NativeRequestId::new(request) });
        }
        state.answering.clear();
        state.cancelled_answers.clear();
        state.thread_control_session = None;
        state.attachment_session = None;
        state.thread_read_session = None;
        state.thread_open_session = None;
        state.forge_resource_session = None;
        state.forge_read_session = None;
        state.forge_write_session = None;
        state.model_roles_session = None;
        state.forge_watch_session = None;
        state.custom_answer = None;
        state.subagents.clear();
        state.finished_subagents.clear();
        state.streamed_edits = StreamedEdits::default();
        replaces
    };
    if let Some(bridge) = &rpc.bridge
        && bridge.gateway_required()
    {
        bridge
            .ensure_bound(rpc, &session_id)
            .await
            .map_err(|_| unknown("Gateway session binding failed".into()))?;
    }
    rpc.emit(AgentEvent::BindingCreated {
        session: NativeSessionId::new(&session_id),
        replaces: replaces.map(NativeSessionId::new),
    });
    rpc.emit(ext(ExtEvent::OmpSubagents { agents: Vec::new() }));
    *sync = HistorySync::default();
    sync.fetch(rpc).await.map_err(unreconciled_session_history)?;
    {
        let mut state = rpc.state.lock();
        emit_state(&rpc.hub, &snapshot);
        state.status_epoch += 1;
    }
    finish_session_change(rpc);
    thread_control::enable(rpc).await;
    Ok(json!({"response":response,"binding":{
        "session":session_id,
        "handle":ResumeHandle(json!({"sessionFile":session_file,"sessionId":session_id})),
        "editor_text":owned(&response,"text").filter(|text| !text.is_empty())
    }}))
}

/// Runs OMP's `branch` at `entry`. The old session's entries are flushed
/// first; on a switch, `binding.created` separates them from the new
/// session's, which follow from a fresh cursor. A failure of `branch`
/// itself leaves the session unchanged; a failure after it succeeded is
/// reported as [`RpcError::Closed`] (a transport error): the session the
/// process serves is then unknown.
async fn branch(rpc: &Arc<Rpc>, sync: &mut HistorySync, entry: &str) -> Result<Branched, RpcError> {
    let result = native_change(rpc, sync, json!({"type":"branch","entryId":entry})).await?;
    let response = &result["response"];
    if response["cancelled"].as_bool() == Some(true) { return Ok(Branched::Cancelled); }
    let binding = &result["binding"];
    let session_id = owned(binding, "session").ok_or_else(|| RpcError::Closed("OMP branch kept the same identity".into()))?;
    Ok(Branched::Switched {
        session_id,
        session_file: owned(&binding["handle"], "sessionFile"),
        editor_text: owned(binding, "editor_text"),
    })
}

#[cfg(test)]
mod notification_tests {
    use super::*;

    /// Staging the launch extensions writes files: it runs on the blocking
    /// pool, never on the async worker driving the launch (PERFORMANCE.md section 4).
    #[tokio::test]
    async fn launch_extensions_are_staged_off_the_async_worker() {
        let (directory, paths) = stage_extensions().await.unwrap();
        assert_ne!(*EXTENSIONS_STAGED_ON.lock(), Some(std::thread::current().id()), "extension files were written on the async worker");
        assert_eq!(paths.len(), EXTENSIONS.len());
        for ((name, source), path) in EXTENSIONS.iter().zip(&paths) {
            assert_eq!(std::path::Path::new(path), directory.path().join(name));
            assert_eq!(std::fs::read_to_string(path).unwrap(), *source);
        }
    }

    /// Run boundaries and outcomes for runs Noli did not start: only a
    /// non-terminal `agent_end` makes the next run a continuation, and only a
    /// final normal assistant stop is success.
    #[tokio::test]
    async fn agent_run_boundaries_report_continuation_and_outcome() {
        let (history, _) = mpsc::unbounded_channel();
        let (_, exited) = watch::channel(false);
        let rpc = Arc::new(Rpc {
            hub: Arc::new(Hub::default()), state: Mutex::new(RpcState::default()),
            stdin: tokio::sync::Mutex::new(None), next_id: AtomicU64::new(0),
            history, state_refresh: Arc::new(Notify::new()), exited, pid: None, bridge: None,
        });
        let mut events = rpc.hub.subscribe();
        let assistant = |stop: &str, details: Value| json!({"role":"assistant", "stopReason":stop, "stopDetails":details, "content":[]});
        let tool_result = json!({"role":"toolResult", "content":[]});
        let custom = json!({"role":"custom", "customType":"provider_refusal"});
        let mut continues = false;
        let stop = assistant("stop", Value::Null);
        for (is_terminal, streamed, messages, succeeded) in [
            (Value::Null, vec![], vec![assistant("toolUse", Value::Null), tool_result.clone(), stop.clone(), custom.clone()], true),
            (json!(false), vec![], vec![stop.clone()], true),
            (json!(true), vec![], vec![assistant("error", Value::Null)], false),
            (json!(true), vec![], vec![assistant("aborted", Value::Null)], false),
            (json!(true), vec![], vec![assistant("stop", json!({"type":"refusal"}))], false),
            (json!(true), vec![], vec![assistant("stop", json!({"category":"sensitive"}))], false),
            // OMP samples again after a paused turn; a capped retry leaves no answer.
            (json!(true), vec![], vec![assistant("stop", json!({"type":"pause_turn"}))], false),
            // A refused or cost-capped request after a tool result leaves no answer.
            (json!(true), vec![], vec![assistant("toolUse", Value::Null), tool_result.clone(), custom.clone()], false),
            (json!(true), vec![], vec![], false),
            // An oversized frame drops messages already streamed, possibly all.
            (json!(true), vec![assistant("toolUse", Value::Null), tool_result.clone(), stop.clone()], vec![], true),
            (json!(true), vec![stop.clone(), tool_result.clone()], vec![custom.clone()], false),
            // A classifier refusal streams but stays out of the transcript.
            (json!(true), vec![stop.clone(), json!({"role":"user", "content":[]}), assistant("error", json!({"type":"refusal"}))], vec![stop.clone()], false),
            // A capped empty output carries its error when the frame has it.
            (json!(true), vec![], vec![json!({"role":"assistant", "stopReason":"stop", "errorMessage":"Assistant returned empty stop after retry cap", "content":[]})], false),
            // An answer OMP removed after it streamed: the frame vetoes.
            (json!(true), vec![assistant("toolUse", Value::Null), tool_result.clone(), stop.clone()], vec![assistant("toolUse", Value::Null), tool_result.clone()], false),
        ] {
            handle_frame(&rpc, &json!({"type":"agent_start"}));
            assert_eq!(events.next().await, Some(ext(ExtEvent::OmpRunStarted { continues })));
            assert_eq!(events.next().await, Some(AgentEvent::SessionStatus { status: SessionStatus::Running }));
            for message in &streamed { handle_frame(&rpc, &json!({"type":"message_end", "message":message})); }
            handle_frame(&rpc, &json!({"type":"agent_end", "isTerminal":is_terminal, "messages":messages}));
            let terminal = is_terminal != json!(false);
            assert_eq!(events.next().await, Some(ext(ExtEvent::OmpRunEnded { terminal, succeeded })), "{streamed:?} {messages:?}");
            assert_eq!(events.next().await, Some(AgentEvent::SessionStatus { status: SessionStatus::Idle }));
            continues = !terminal;
        }
        // A failure OMP reports after the answer streamed is the loop's outcome
        // whatever message ended it: a cost-gate refusal of the next request, or
        // a retry saga giving up (OMP drops a capped empty output afterwards).
        for (failure, notice) in [
            (json!({"type":"notice", "level":"error", "source":"cost-gate", "message":"Session cost cap reached"}), true),
            (json!({"type":"auto_retry_end", "success":false, "attempt":3, "finalError":"Assistant returned empty stop after retry cap"}), false),
        ] {
            handle_frame(&rpc, &json!({"type":"agent_start"}));
            assert_eq!(events.next().await, Some(ext(ExtEvent::OmpRunStarted { continues: false })));
            assert_eq!(events.next().await, Some(AgentEvent::SessionStatus { status: SessionStatus::Running }));
            handle_frame(&rpc, &json!({"type":"message_end", "message":stop}));
            handle_frame(&rpc, &failure);
            if notice { assert!(matches!(events.next().await, Some(AgentEvent::Notice { level: NoticeLevel::Error, .. }))); }
            handle_frame(&rpc, &json!({"type":"agent_end", "messages":[stop]}));
            assert_eq!(events.next().await, Some(ext(ExtEvent::OmpRunEnded { terminal: true, succeeded: false })), "{failure}");
            assert_eq!(events.next().await, Some(AgentEvent::SessionStatus { status: SessionStatus::Idle }));
        }
        // A loop end that loses the race to the next start is folded into the
        // still-open run: the next loop continues it.
        for continues in [false, true] {
            handle_frame(&rpc, &json!({"type":"agent_start"}));
            assert_eq!(events.next().await, Some(ext(ExtEvent::OmpRunStarted { continues })));
            assert_eq!(events.next().await, Some(AgentEvent::SessionStatus { status: SessionStatus::Running }));
        }
    }

    #[tokio::test]
    async fn prewalk_status_replaces_info_banners_without_hiding_failures() {
        let (history, _) = mpsc::unbounded_channel();
        let (_, exited) = watch::channel(false);
        let rpc = Arc::new(Rpc {
            hub: Arc::new(Hub::default()), state: Mutex::new(RpcState::default()),
            stdin: tokio::sync::Mutex::new(None), next_id: AtomicU64::new(0),
            history, state_refresh: Arc::new(Notify::new()), exited, pid: None, bridge: None,
        });
        let mut events = rpc.hub.subscribe();
        handle_frame(&rpc, &json!({"type":"notice", "level":"info", "source":"prewalk", "message":"Armed"}));
        for (level, expected) in [("warning", NoticeLevel::Warning), ("error", NoticeLevel::Error)] {
            handle_frame(&rpc, &json!({"type":"notice", "level":level, "source":"prewalk", "message":"Target unavailable"}));
            assert!(matches!(events.next().await, Some(AgentEvent::Notice { level, message, .. }) if level == expected && message == "Target unavailable"));
        }
        handle_frame(&rpc, &json!({"type":"notice", "level":"info", "source":"other", "message":"Other status"}));
        assert!(matches!(events.next().await, Some(AgentEvent::Notice { level: NoticeLevel::Info, message, .. }) if message == "Other status"));
        for (key, text, expected) in [
            ("noli.prewalk-active", Some("noli-fixture/planning"), false),
            ("unrelated", Some("status"), false),
            ("noli.prewalk-implementation", Some("noli-fixture/implementation"), true),
            ("unrelated", None, true),
            ("noli.prewalk-implementation", None, false),
        ] {
            handle_frame(&rpc, &json!({"type":"extension_ui_request", "method":"setStatus", "statusKey":key, "statusText":text}));
            assert_eq!(rpc.state.lock().prewalk_planning, expected);
            assert!(matches!(events.next().await, Some(AgentEvent::Ext { ext: ExtEvent::OmpStatus { .. } })));
        }
        for (text, expected) in [(Some("native-session"), true), (None, false)] {
            handle_frame(&rpc, &json!({"type":"extension_ui_request", "method":"setStatus", "statusKey":"noli.prewalk-adopting", "statusText":text}));
            assert_eq!(rpc.state.lock().prewalk_adopting, expected);
            assert!(!rpc.state.lock().prewalk_planning);
            assert!(matches!(events.next().await, Some(AgentEvent::Ext { ext: ExtEvent::OmpStatus { .. } })));
        }
        rpc.hub.close();
        assert!(events.next().await.is_none());
    }

    #[tokio::test]
    async fn hides_only_informational_noli_tool_mount_notice() {
        let (history, _) = mpsc::unbounded_channel();
        let (_, exited) = watch::channel(false);
        let rpc = Arc::new(Rpc {
            hub: Arc::new(Hub::default()),
            state: Mutex::new(RpcState::default()),
            stdin: tokio::sync::Mutex::new(None),
            next_id: AtomicU64::new(0),
            history,
            state_refresh: Arc::new(Notify::new()),
            exited,
            pid: None,
            bridge: None,
        });
        let mut events = rpc.hub.subscribe();
        let mount = "xd://: mounted noli_thread_get, noli_thread_finish";
        let hidden = [
            mount,
            "xd:// mounted noli_thread_get, noli_thread_finish",
            "  xd://:   mounted\tnoli_thread_finish , noli_thread_get  ",
            "xd://: mounted noli_thread_get",
            "xd://: mounted noli_thread_finish",
            // Every host tool at once, as a new thread mounts them.
            "xd://: mounted noli_thread_get, noli_thread_finish, noli_attach_file, noli_thread_read, noli_thread_open, noli_forge_resource, noli_forge_read_v1, noli_forge_status, noli_forge_write_v1, noli_forge_write_status_v1",
        ];
        let controls = [
            ("warning", mount, NoticeLevel::Warning),
            ("error", mount, NoticeLevel::Error),
            ("info", "xd://: mounted another_tool", NoticeLevel::Info),
            ("info", "xd://: mounted noli_thread_get, another_tool", NoticeLevel::Info),
            ("info", "xd://: mounted noli_future_tool", NoticeLevel::Info),
            ("info", "xd://: mounted noli_thread_get_extra", NoticeLevel::Info),
            ("info", "xd://: mounted noli_thread_get,", NoticeLevel::Info),
            ("info", "xd://: mounted ", NoticeLevel::Info),
            ("info", "xd://: unmounted noli_thread_get", NoticeLevel::Info),
            ("info", "xd://: mounted noli_thread_get; registration failed", NoticeLevel::Info),
            ("info", "Ready for input", NoticeLevel::Info),
        ];
        for native in [true, false] {
            let frame = |level: &str, message: &str| {
                if native {
                    json!({"type":"notice", "level":level, "message":message, "source":"xdev"})
                } else {
                    json!({"type":"extension_ui_request", "method":"notify",
                        "notifyType":level, "message":message})
                }
            };
            for message in hidden {
                handle_frame(&rpc, &frame("info", message));
            }
            for (kind, message, _) in controls {
                handle_frame(&rpc, &frame(kind, message));
            }
            for (_, expected_message, expected_level) in controls {
                assert!(matches!(events.next().await,
                    Some(AgentEvent::Notice { level, message, .. })
                    if level == expected_level && message == expected_message));
            }
        }
        rpc.hub.close();
        assert!(events.next().await.is_none());
    }
}

#[cfg(test)]
mod settlement_tests {
    use super::*;

    #[tokio::test]
    async fn issue339_input_before_prompt_ack_proves_the_in_flight_turn() {
        let (history, _) = mpsc::unbounded_channel();
        let (_, exited) = watch::channel(false);
        let rpc = Arc::new(Rpc {
            hub: Arc::new(Hub::default()), state: Mutex::new(RpcState::default()),
            stdin: tokio::sync::Mutex::new(None), next_id: AtomicU64::new(0),
            history, state_refresh: Arc::new(Notify::new()), exited, pid: None, bridge: None,
        });
        let turn = TurnId::new("b-before-ack");
        rpc.state.lock().prompts.insert(turn.to_string(), PromptPhase::Sent);
        let mut events = rpc.hub.subscribe();
        handle_frame(&rpc, &json!({"type":"extension_ui_request", "id":"b-input",
            "method":"select", "title":"B question", "options":["Yes", "No"]}));
        assert_eq!(events.next().await, Some(AgentEvent::TurnStarted { turn: Some(turn.clone()) }));
        assert!(matches!(events.next().await, Some(AgentEvent::InputRequested { .. })));
        let (reply, _result) = oneshot::channel();
        rpc.state.lock().pending.insert(turn.to_string(), reply);
        handle_frame(&rpc, &json!({"type":"response", "command":"prompt",
            "id":turn.as_str(), "success":true}));
        // The later ACK must not emit another start ahead of the next input.
        for running in [false, true] {
            {
                let mut state = rpc.state.lock();
                state.agent_running = running;
                state.prompts.insert(turn.to_string(), PromptPhase::Sent);
                state.prompts.insert("a-still-in-flight".into(), PromptPhase::Acked);
            }
            handle_frame(&rpc, &json!({"type":"extension_ui_request", "id":"ambiguous-input",
                "method":"select", "title":"Question", "options":["Yes", "No"]}));
            assert!(matches!(events.next().await, Some(AgentEvent::InputRequested { .. })),
                "pending B must not supersede in-flight A");
        }
        rpc.state.lock().prompts.remove("a-still-in-flight");
        handle_frame(&rpc, &json!({"type":"extension_ui_request", "id":"untracked-running-input",
            "method":"select", "title":"Question", "options":["Yes", "No"]}));
        assert!(matches!(events.next().await, Some(AgentEvent::InputRequested { .. })),
            "a lone pending B does not own an untracked running turn");
        rpc.hub.close();
        assert!(events.next().await.is_none());
    }


    #[tokio::test]
    async fn idle_snapshot_preserves_background_work_until_native_settlement() {
        let hub = Hub::default();
        let mut events = hub.subscribe();
        for settled in [false, true] {
            emit_state(&hub, &json!({"isStreaming": false, "isSettled": settled}));
            assert!(
                matches!(events.next().await, Some(AgentEvent::SessionState { state }) if state.status == SessionStatus::Idle)
            );
            assert!(matches!(
                events.next().await,
                Some(AgentEvent::SessionStatus {
                    status: SessionStatus::Idle
                })
            ));
            assert!(
                matches!(events.next().await, Some(AgentEvent::SessionSettlement { settled: observed }) if observed == settled)
            );
        }
    }

    #[tokio::test]
    async fn completion_frames_invalidate_in_flight_state_snapshots() {
        let hub = Arc::new(Hub::default());
        let (history, _) = mpsc::unbounded_channel();
        let (_, exited) = watch::channel(false);
        let rpc = Arc::new(Rpc {
            hub,
            state: Mutex::new(RpcState::default()),
            stdin: tokio::sync::Mutex::new(None),
            next_id: AtomicU64::new(0),
            history,
            state_refresh: Arc::new(Notify::new()),
            exited,
            pid: None,
            bridge: None,
        });
        let mut events = rpc.hub.subscribe();
        let epoch = rpc.state.lock().status_epoch;
        handle_frame(
            &rpc,
            &json!({"type": "prompt_result", "sessionSettled": false}),
        );
        assert!(rpc.state.lock().status_epoch != epoch);
        assert!(matches!(
            events.next().await,
            Some(AgentEvent::SessionSettlement { settled: false })
        ));
        let epoch = rpc.state.lock().status_epoch;
        handle_frame(&rpc, &json!({"type": "session_settled"}));
        assert!(rpc.state.lock().status_epoch != epoch);
        assert!(matches!(events.next().await, Some(AgentEvent::SessionSettlement { settled: true })));
        for frame in [
            json!({"type": "tool_execution_end", "toolName": "todo"}),
            json!({"type": "tool_execution_end"}),
        ] {
            let epoch = rpc.state.lock().status_epoch;
            handle_frame(&rpc, &frame);
            assert!(rpc.state.lock().status_epoch != epoch);
        }
        // HUD dismissal must not invent a native todo mutation.
        let epoch = rpc.state.lock().status_epoch;
        handle_frame(&rpc, &json!({"type": "todo_auto_clear"}));
        assert_eq!(rpc.state.lock().status_epoch, epoch);
    }

    #[tokio::test]
    async fn fallback_replaces_in_flight_model_snapshot() {
        let mut child = Command::new("sh")
            .args([
                "-c",
                "while IFS= read -r line; do printf '%s\\n' \"$line\"; done",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let (history, _) = mpsc::unbounded_channel();
        let (exit, exited) = watch::channel(false);
        let wake = Arc::new(Notify::new());
        let rpc = Arc::new(Rpc {
            hub: Arc::new(Hub::default()),
            state: Mutex::new(RpcState::default()),
            stdin: tokio::sync::Mutex::new(child.stdin.take()),
            next_id: AtomicU64::new(0),
            history,
            state_refresh: wake.clone(),
            exited,
            pid: None,
            bridge: None,
        });
        let mut events = rpc.hub.subscribe();
        let worker = tokio::spawn(state_loop(rpc.clone(), wake));
        for kind in ["retry_fallback_applied", "retry_fallback_succeeded"] {
            rpc.refresh_state();
            let request: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            handle_frame(&rpc, &json!({"type": kind}));
            handle_response(
                &rpc,
                &json!({"type": "response", "id": request["id"], "success": true,
                "data": {"model": {"provider": "test", "id": "old", "name": "Old"}}}),
            );
            let request: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            handle_response(
                &rpc,
                &json!({"type": "response", "id": request["id"], "success": true,
                "data": {"model": {"provider": "test", "id": "fallback", "name": "Fallback"}}}),
            );
            assert!(
                matches!(events.next().await, Some(AgentEvent::SessionState { state })
                if state.model.as_ref().is_some_and(|model| model.id == "test/fallback"))
            );
            assert!(matches!(
                events.next().await,
                Some(AgentEvent::SessionStatus { .. })
            ));
        }
        exit.send(true).unwrap();
        worker.abort();
        let _ = worker.await;
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }

    #[tokio::test]
    async fn missing_settlement_field_does_not_claim_completion() {
        let hub = Hub::default();
        let mut events = hub.subscribe();
        emit_state(&hub, &json!({"isStreaming": false}));
        hub.close();
        assert!(matches!(
            events.next().await,
            Some(AgentEvent::SessionState { .. })
        ));
        assert!(matches!(
            events.next().await,
            Some(AgentEvent::SessionStatus { .. })
        ));
        assert!(events.next().await.is_none());
    }

    #[tokio::test]
    async fn free_text_select_answer_routes_through_omps_other_editor() {
        let mut child = Command::new("sh")
            .args([
                "-c",
                "while IFS= read -r line; do printf '%s\\n' \"$line\"; done",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let (history, _) = mpsc::unbounded_channel();
        let (_exit, exited) = watch::channel(false);
        let rpc = Arc::new(Rpc {
            hub: Arc::new(Hub::default()),
            state: Mutex::new(RpcState::default()),
            stdin: tokio::sync::Mutex::new(child.stdin.take()),
            next_id: AtomicU64::new(0),
            history,
            state_refresh: Arc::new(Notify::new()),
            exited,
            pid: None,
            bridge: None,
        });
        let mut events = rpc.hub.subscribe();
        let adapter = OmpAdapter::new(None, OmpConfig::default());
        let mut next_line = async || -> Value {
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap()
        };

        handle_frame(
            &rpc,
            &json!({"type": "extension_ui_request", "id": "q1", "method": "select", "title": "Pick",
            "options": ["A (Recommended)", "B", OMP_OTHER_OPTION]}),
        );
        let Some(AgentEvent::InputRequested {
            input: InputKind::Select { options, custom },
            ..
        }) = events.next().await
        else {
            panic!("select")
        };
        assert!(custom);
        assert_eq!(
            options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(),
            ["A (Recommended)", "B"]
        );

        // An offered label passes through untouched.
        handle_frame(
            &rpc,
            &json!({"type": "extension_ui_request", "id": "q2", "method": "select", "title": "Pick",
            "options": ["A", OMP_OTHER_OPTION]}),
        );
        adapter
            .answer(
                &rpc,
                NativeRequestId("q2".into()),
                InputAnswer::Value { value: "A".into() },
            )
            .await
            .unwrap();
        assert_eq!(next_line().await["value"], "A");

        // Free text picks Other. An unrelated editor arriving first still
        // reaches the user; the follow-up (same title) gets the text.
        adapter
            .answer(
                &rpc,
                NativeRequestId("q1".into()),
                InputAnswer::Value {
                    value: "my own".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            next_line().await,
            json!({"type": "extension_ui_response", "id": "q1", "value": OMP_OTHER_OPTION})
        );
        handle_frame(
            &rpc,
            &json!({"type": "extension_ui_request", "id": "e0", "method": "editor", "title": "Write"}),
        );
        assert!(rpc.state.lock().inputs.contains_key("e0"));
        handle_frame(
            &rpc,
            &json!({"type": "extension_ui_request", "id": "e1", "method": "editor", "title": "Pick"}),
        );
        assert_eq!(
            next_line().await,
            json!({"type": "extension_ui_response", "id": "e1", "value": "my own"})
        );
        assert!(!rpc.state.lock().inputs.contains_key("e1"));

        // Consumed once: a second same-titled editor reaches the user.
        handle_frame(
            &rpc,
            &json!({"type": "extension_ui_request", "id": "e2", "method": "editor", "title": "Pick"}),
        );
        assert!(rpc.state.lock().inputs.contains_key("e2"));

        // A pick that times out while its write is blocked leaves nothing pending.
        handle_frame(
            &rpc,
            &json!({"type": "extension_ui_request", "id": "q3", "method": "select", "title": "Late",
            "options": ["A", OMP_OTHER_OPTION]}),
        );
        rpc.state.lock().inputs.get_mut("q3").unwrap().deadline =
            Some(Instant::now() + Duration::from_millis(30));
        let held = rpc.stdin.lock().await;
        let answering = adapter.answer(
            &rpc,
            NativeRequestId("q3".into()),
            InputAnswer::Value {
                value: "late text".into(),
            },
        );
        let (result, ()) = tokio::join!(answering, async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            drop(held);
        });
        assert!(
            matches!(result, Err(AgentError::Conflict { .. })),
            "{result:?}"
        );
        assert_eq!(next_line().await["value"], OMP_OTHER_OPTION);
        assert!(rpc.state.lock().custom_answer.is_none());
        handle_frame(
            &rpc,
            &json!({"type": "extension_ui_request", "id": "e3", "method": "editor", "title": "Late"}),
        );
        assert!(rpc.state.lock().inputs.contains_key("e3"));
        child.kill().await.unwrap();
    }
    #[tokio::test]
    async fn native_ask_validates_before_writing_and_preserves_lifecycle() {
        let mut child = Command::new("sh").args(["-c", "while IFS= read -r line; do printf '%s\\n' \"$line\"; done"])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let (history, _) = mpsc::unbounded_channel();
        let (_exit, exited) = watch::channel(false);
        let rpc = Arc::new(Rpc {
            hub: Arc::new(Hub::default()), state: Mutex::new(RpcState::default()),
            stdin: tokio::sync::Mutex::new(child.stdin.take()), next_id: AtomicU64::new(0),
            history, state_refresh: Arc::new(Notify::new()), exited, pid: None, bridge: None,
        });
        let adapter = OmpAdapter::new(None, OmpConfig::default());
        let mut events = rpc.hub.subscribe();
        let frame = json!({"type":"extension_ui_request", "id":"ask", "method":"ask", "questions":[
            {"id":"features","question":"Choose features","header":"Features","multi":true,"recommended":0,
             "options":[{"label":"A","description":"First","preview":"Preview"},{"label":"B"}]},
            {"id":"surface","question":"Choose surface","options":[{"label":"C"},{"label":"D"}]}
        ]});
        handle_frame(&rpc, &frame);
        let Some(AgentEvent::InputRequested { input: InputKind::Ask { questions }, .. }) = events.next().await else { panic!("ask event") };
        assert!(questions[0].multi);
        assert!(!questions[1].multi);
        assert_eq!(questions[0].options[0].preview.as_deref(), Some("Preview"));
        let answer = |id: &str, picks: &[&str], custom: Option<&str>| noli_protocol::AskAnswer {
            id: id.into(), selected_options: picks.iter().map(|s| (*s).into()).collect(), custom_input: custom.map(str::to_owned),
        };
        for answers in [
            vec![],
            vec![answer("surface", &["C"], None), answer("features", &["A"], None)],
            vec![answer("features", &["unknown"], None), answer("surface", &["C"], None)],
            vec![answer("features", &["A", "A"], None), answer("surface", &["C"], None)],
            vec![answer("features", &["A"], None), answer("surface", &["C", "D"], None)],
            vec![answer("features", &["A"], None), answer("surface", &["C"], Some("custom"))],
        ] {
            assert!(matches!(adapter.answer(&rpc, NativeRequestId::new("ask"), InputAnswer::Ask { answers }).await, Err(AgentError::Input { .. })));
            assert!(rpc.state.lock().inputs.contains_key("ask"));
            assert!(!rpc.state.lock().answering.contains("ask"));
            assert!(tokio::time::timeout(Duration::from_millis(10), lines.next_line()).await.is_err(), "invalid answers must never reach stdin");
        }
        adapter.answer(&rpc, NativeRequestId::new("ask"), InputAnswer::Ask { answers: vec![
            answer("features", &["A", "B"], Some("  Keyboard  ")), answer("surface", &["C"], None),
        ] }).await.unwrap();
        let response: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(response, json!({"type":"extension_ui_response","id":"ask","answers":[
            {"id":"features","selectedOptions":["A","B"],"customInput":"Keyboard"}, {"id":"surface","selectedOptions":["C"]}
        ]}));
        assert!(!rpc.state.lock().inputs.contains_key("ask"));
        assert!(matches!(events.next().await, Some(AgentEvent::InputResolved { .. })));

        // Form text stays literal until this RPC boundary. Reuse the form
        // request below to cover cancellation, withdrawal and expiry too.
        let frame = json!({"type":"extension_ui_request", "id":"ask", "method":"ask", "questions":[
            {"id":"body","question":"Describe","options":[],"form":{
                "required":false,"custom":false,"initial":[],
                "text":{"value":"  draft\n", "placeholder":"Body", "multiline":true},
                "context":"Explain why", "error":"Try again"
            }}
        ]});
        handle_frame(&rpc, &frame);
        let Some(AgentEvent::InputRequested { input: InputKind::Ask { questions }, .. }) = events.next().await else { panic!("form event") };
        assert_eq!(questions[0].form.as_ref().unwrap().text.as_ref().unwrap().value, "  draft\n");
        adapter.answer(&rpc, NativeRequestId::new("ask"), InputAnswer::Ask { answers: vec![
            answer("body", &[], Some(" \n\t \"literal\" ")),
        ] }).await.unwrap();
        let response: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        let encoded = response["answers"][0]["customInput"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<String>(encoded).unwrap(), " \n\t \"literal\" ");
        assert!(matches!(events.next().await, Some(AgentEvent::InputResolved { .. })));

        handle_frame(&rpc, &frame);
        adapter.answer(&rpc, NativeRequestId::new("ask"), InputAnswer::Cancelled).await.unwrap();
        let response: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(response, json!({"type":"extension_ui_response","id":"ask","cancelled":true}));

        handle_frame(&rpc, &frame);
        let held = rpc.stdin.lock().await;
        let answering = adapter.answer(&rpc, NativeRequestId::new("ask"), InputAnswer::Cancelled);
        let (result, ()) = tokio::join!(answering, async {
            tokio::task::yield_now().await;
            handle_frame(&rpc, &json!({"type":"extension_ui_request","method":"cancel","targetId":"ask"}));
            drop(held);
        });
        assert!(matches!(result, Err(AgentError::Conflict { .. })));
        assert!(!rpc.state.lock().inputs.contains_key("ask"));
        let _ = lines.next_line().await.unwrap();

        handle_frame(&rpc, &frame);
        rpc.state.lock().inputs.get_mut("ask").unwrap().deadline = Some(Instant::now());
        assert!(matches!(adapter.answer(&rpc, NativeRequestId::new("ask"), InputAnswer::Cancelled).await, Err(AgentError::Conflict { .. })));
        assert!(!rpc.state.lock().inputs.contains_key("ask"));
        assert!(tokio::time::timeout(Duration::from_millis(10), lines.next_line()).await.is_err());
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }
}

#[cfg(test)]
mod ask_form_tests {
    use super::*;

    fn question(text: bool, required: bool, custom: bool, multi: bool) -> noli_protocol::AskQuestion {
        serde_json::from_value(json!({
            "id":"q", "question":"Question", "multi":multi,
            "options":if text { json!([]) } else { json!([{"label":"A"},{"label":"B"}]) },
            "form":{"required":required,"custom":custom,"initial":[],"context":null,"error":null,
                "text":if text { json!({"value":"  initial\n","placeholder":"Hint","multiline":true}) } else { Value::Null }}
        })).unwrap()
    }

    fn answer(picks: &[&str], custom: Option<&str>) -> noli_protocol::AskAnswer {
        noli_protocol::AskAnswer {
            id:"q".into(), selected_options:picks.iter().map(|value| (*value).into()).collect(),
            custom_input:custom.map(str::to_owned),
        }
    }

    #[test]
    fn form_descriptions_reject_mixed_text_choices_and_invalid_initial_labels() {
        let mut text = question(true, false, false, false);
        assert!(valid_ask_questions(std::slice::from_ref(&text)));
        text.options.push(noli_protocol::SelectOption { label:"A".into(),description:None,preview:None });
        assert!(!valid_ask_questions(&[text]));
        let mut text = question(true, false, false, true);
        assert!(!valid_ask_questions(std::slice::from_ref(&text)));
        text.multi = false;
        text.recommended = Some(0);
        assert!(!valid_ask_questions(std::slice::from_ref(&text)));
        text.recommended = None;
        text.form.as_mut().unwrap().initial = vec!["A".into()];
        assert!(!valid_ask_questions(&[text]));
        for (multi, initial) in [(false, vec!["A","B"]), (true, vec!["A","A"]), (true, vec!["missing"])] {
            let mut choice = question(false, false, false, multi);
            choice.form.as_mut().unwrap().initial = initial.into_iter().map(str::to_owned).collect();
            assert!(!valid_ask_questions(&[choice]));
        }
        let mut choice = question(false, false, true, true);
        choice.form.as_mut().unwrap().initial = vec!["A".into(),"B".into()];
        assert!(valid_ask_questions(&[choice]));
    }

    #[test]
    fn form_text_requiredness_and_encoding_preserve_literal_input() {
        for required in [false, true] {
            let question = question(true, required, false, false);
            for custom in [None, Some(""), Some(" \n\t "), Some("  \"quoted\"\n\\literal  ")] {
                let result = ask_response(std::slice::from_ref(&question), &[answer(&[], custom)]);
                if required && custom.is_none_or(|value| value.trim().is_empty()) {
                    assert!(matches!(result, Err(AgentError::Input { .. })));
                } else {
                    let result = result.unwrap();
                    let encoded = result[0]["customInput"].as_str().unwrap();
                    assert_eq!(serde_json::from_str::<String>(encoded).unwrap(), custom.unwrap_or_default());
                    assert_eq!(result[0]["selectedOptions"], json!([]));
                }
            }
            assert!(ask_response(&[question], &[answer(&["A"], None)]).is_err());
        }
    }

    #[test]
    fn form_choices_enforce_requiredness_custom_and_selection_rules_only_for_forms() {
        for required in [false, true] {
            for custom_allowed in [false, true] {
                for multi in [false, true] {
                    let question = question(false, required, custom_allowed, multi);
                    for (picks, custom, valid) in [
                        (vec![], None, !required),
                        (vec![], Some(" \n\t "), !required),
                        (vec!["A"], None, true),
                        (vec![], Some("  other\n "), custom_allowed),
                        (vec!["A"], Some("  other\n "), custom_allowed && multi),
                        (vec!["A","B"], None, multi),
                        (vec!["A","A"], None, false),
                        (vec!["unknown"], None, false),
                    ] {
                        let result = ask_response(std::slice::from_ref(&question), &[answer(&picks, custom)]);
                        assert_eq!(result.is_ok(), valid, "required={required} custom={custom_allowed} multi={multi} picks={picks:?} input={custom:?}");
                        if let Ok(result) = result {
                            assert_eq!(result[0]["selectedOptions"], json!(picks));
                            if let Some(custom) = custom.filter(|value| !value.trim().is_empty()) {
                                assert_eq!(serde_json::from_str::<String>(result[0]["customInput"].as_str().unwrap()).unwrap(), custom);
                            } else {
                                assert!(result[0].get("customInput").is_none());
                            }
                        }
                    }
                }
            }
        }
        let mut legacy = question(false, true, false, false);
        legacy.form = None;
        assert!(ask_response(std::slice::from_ref(&legacy), &[answer(&[], None)]).is_ok());
        let result = ask_response(&[legacy], &[answer(&[], Some("  legacy\n "))]).unwrap();
        assert_eq!(result[0]["customInput"], "legacy");
    }
}

#[cfg(test)]
mod advisor_tests {
    use super::*;

    fn rpc(stdin: Option<ChildStdin>) -> (Arc<Rpc>, mpsc::UnboundedReceiver<Fetch>) {
        let (history, requests) = mpsc::unbounded_channel();
        let (_, exited) = watch::channel(false);
        (
            Arc::new(Rpc {
                hub: Arc::new(Hub::default()),
                state: Mutex::new(RpcState::default()),
                stdin: tokio::sync::Mutex::new(stdin),
                next_id: AtomicU64::new(0),
                history,
                state_refresh: Arc::new(Notify::new()),
                exited,
                pid: None,
                bridge: None,
            }),
            requests,
        )
    }

    #[tokio::test]
    async fn child_thinking_envelopes_never_become_root_deltas() {
        let (rpc, mut history) = rpc(None);
        let events = rpc.hub.subscribe();
        let update = json!({"type":"message_update", "messageId":"same-id",
            "assistantMessageEvent":{"type":"thinking_delta", "contentIndex":0, "delta":"Child thought"}});
        handle_frame(&rpc, &json!({"type":"subagent_event", "id":"child", "event":update}));
        assert!(history.try_recv().is_err());
        handle_frame(&rpc, &json!({"type":"message_update", "messageId":"same-id",
            "assistantMessageEvent":{"type":"thinking_delta", "contentIndex":0, "delta":"Parent thought"}}));
        rpc.hub.close();
        assert_eq!(events.collect::<Vec<_>>().await, vec![AgentEvent::MessageDelta {
            message: NativeMessageId::new("same-id"), block: 0,
            kind: DeltaKind::Thinking, text: "Parent thought".into(),
        }]);
    }

    #[tokio::test]
    async fn only_native_advisor_message_end_emits_feedback() {
        let (rpc, mut history) = rpc(None);
        let events = rpc.hub.subscribe();
        let prose = "<advisor>Review this change.</advisor>";
        let mut expected = Vec::new();
        for (id, message, feedback) in [
            ("advisor-string", json!({"role":"custom", "customType":"advisor",
                "content":prose}), Some(prose)),
            ("advisor-blocks", json!({"role":"custom", "customType":"advisor",
                "content":[{"type":"text", "text":"First point."},
                    {"type":"image", "data":"ignored"},
                    {"type":"text", "text":"Second point."}]}),
                Some("First point.\nSecond point.")),
            ("other-custom", json!({"role":"custom", "customType":"other",
                "content":prose}), None),
            ("user", json!({"role":"user", "customType":"advisor",
                "content":prose}), None),
            ("assistant", json!({"role":"assistant", "customType":"advisor",
                "content":[{"type":"text", "text":prose}]}), None),
            ("empty", json!({"role":"custom", "customType":"advisor",
                "content":""}), None),
            ("whitespace", json!({"role":"custom", "customType":"advisor",
                "content":" \n\t"}), None),
            ("non-text", json!({"role":"custom", "customType":"advisor",
                "content":[{"type":"thinking", "thinking":prose}]}), None),
        ] {
            handle_frame(&rpc, &json!({"type":"message_end", "messageId":id,
                "message":message}));
            assert!(matches!(history.try_recv(), Ok(Fetch::Incremental)));
            expected.push(AgentEvent::MessageCompleted {
                message: NativeMessageId::new(id),
            });
            if let Some(text) = feedback {
                let event = AgentEvent::AdvisorMessage {
                    message: NativeMessageId::new(id),
                    text: text.to_owned(),
                };
                assert!(!event.is_durable());
                assert_eq!(serde_json::to_value(&event).unwrap(),
                    json!({"event":"advisor.message", "message":id, "text":text}));
                expected.push(event);
            }
        }
        handle_frame(&rpc, &json!({"type":"message_end", "message":{
            "role":"custom", "customType":"advisor", "content":prose}}));
        assert!(matches!(history.try_recv(), Ok(Fetch::Incremental)));
        handle_frame(&rpc, &json!({"type":"advisor_yielded", "messageId":"yielded",
            "message":{"role":"custom", "customType":"advisor", "content":prose}}));
        rpc.hub.close();
        assert_eq!(events.collect::<Vec<_>>().await, expected);
    }

    #[tokio::test]
    async fn fetching_native_advisor_history_does_not_replay_feedback() {
        let mut child = Command::new("sh")
            .args(["-c", "while IFS= read -r line; do printf '%s\\n' \"$line\"; done"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let (rpc, _) = rpc(child.stdin.take());
        let events = rpc.hub.subscribe();
        let worker_rpc = rpc.clone();
        let mut sync = HistorySync::default();
        let worker = tokio::spawn(async move {
            assert!(sync.fetch(&worker_rpc).await.is_ok());
        });
        let request: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(request["type"], "get_entries");
        let entries = json!([
            {"id":"historical-card", "type":"custom_message", "display":true,
                "customType":"advisor", "content":"Historical feedback."},
            {"id":"historical-message", "type":"message", "message":{
                "role":"custom", "customType":"advisor", "display":true,
                "content":[{"type":"text", "text":"Older feedback."}]}}
        ]);
        handle_frame(&rpc, &json!({"type":"response", "id":request["id"],
            "success":true, "data":{"entries":entries, "leafId":"historical-message"}}));
        worker.await.unwrap();
        rpc.hub.close();
        let expected = entries.as_array().unwrap().iter()
            .map(|raw| AgentEvent::HistoryAppended { entry: translate::entry(raw).unwrap() })
            .chain(std::iter::once(AgentEvent::HistoryLeafChanged {
                leaf: Some(noli_protocol::NativeEntryId::new("historical-message")),
            }))
            .collect::<Vec<_>>();
        assert_eq!(events.collect::<Vec<_>>().await, expected);
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }

    #[tokio::test]
    async fn history_fetch_preserves_omp_failure_details() {
        let mut child = Command::new("sh")
            .args(["-c", "while IFS= read -r line; do printf '%s\\n' \"$line\"; done"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let (rpc, _) = rpc(child.stdin.take());
        let worker_rpc = rpc.clone();
        let worker = tokio::spawn(async move {
            HistorySync::default().fetch(&worker_rpc).await
        });
        let request: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        handle_frame(&rpc, &json!({"type":"response", "id":request["id"],
            "success":false, "code":"history_unavailable",
            "error":"History store is temporarily unavailable"}));
        assert!(matches!(worker.await.unwrap(), Err(RpcError::Failed {
            code: Some(code), message,
        }) if code == "history_unavailable" && message == "History store is temporarily unavailable"));
        let converted = AgentError::from(RpcError::Failed {
            code: Some("history_unavailable".into()),
            message: "History store is temporarily unavailable".into(),
        });
        assert!(matches!(converted, AgentError::Agent { message }
            if message == "history_unavailable: History store is temporarily unavailable"));
        let fatal = unreconciled_session_history(RpcError::Failed {
            code: Some("history_unavailable".into()),
            message: "History store is temporarily unavailable".into(),
        });
        assert!(matches!(fatal, RpcError::Closed(message)
            if message.contains("history_unavailable")
                && message.contains("History store is temporarily unavailable")));
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }
}

#[cfg(test)]
mod skill_delivery_tests {
    use super::*;
    use tokio::io::Lines;

    #[test]
    fn skill_routing_respects_native_token_boundaries_and_local_command_gates() {
        for text in [
            "/skill:review", " \n/skill:team/review args", "/skill:deep/name/path args",
            "Review /skill:team/review carefully", "Review\n/skill:review\tcarefully",
            "${variable} /skill:review", "$variable /skill:review",
        ] {
            assert!(has_skill_invocation(text), "{text:?}");
        }
        for text in [
            "ordinary prose", "/skill:", "/skill: args", "Review /skill:",
            "Review x/skill:review", "Review /skill:deep/name/path",
            "Review /skill:/review", "Review /skill:review/",
            "/other /skill:review", "!echo /skill:review", "$ /skill:review", "$$\t/skill:review",
        ] {
            assert!(!has_skill_invocation(text), "{text:?}");
        }
    }

    async fn command(lines: &mut Lines<BufReader<ChildStdout>>) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await.expect("adapter must write the expected RPC command").unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn answer(rpc: &Arc<Rpc>, request: &Value, data: Value) {
        handle_response(rpc, &json!({"type":"response", "id":request["id"],
            "command":request["type"], "success":true, "data":data}));
    }

    #[tokio::test]
    async fn queued_skills_use_native_prompt_admission_without_becoming_send_turns_or_duplicate_history() {
        let mut child = Command::new("sh")
            .args(["-c", "while IFS= read -r line; do printf '%s\\n' \"$line\"; done"])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let (history, mut history_requests) = mpsc::unbounded_channel();
        let (_exit, exited) = watch::channel(false);
        let rpc = Arc::new(Rpc {
            hub: Arc::new(Hub::default()), state: Mutex::new(RpcState::default()),
            stdin: tokio::sync::Mutex::new(child.stdin.take()), next_id: AtomicU64::new(0),
            history, state_refresh: Arc::new(Notify::new()), exited, pid: None, bridge: None,
        });
        let adapter = OmpAdapter::new(None, OmpConfig::default());
        *adapter.slot.lock() = Some(Arc::new(Proc {
            generation: 0, rpc: rpc.clone(), working_dir: PathBuf::new(), kill: Mutex::new(None),
            _passive_context: tempfile::tempdir().unwrap(),
        }));
        let events = rpc.hub.subscribe();
        let turn = TurnId::new("root-turn");
        let (sent, ()) = tokio::join!(
            adapter.execute(Operation::Send { turn: turn.clone(), text: "/skill:review root request".into(), images: vec![] }),
            async {
                let request = command(&mut lines).await;
                assert_eq!(request["type"], "prompt");
                assert_eq!(request["message"], "/skill:review root request");
                assert_eq!(request["id"], turn.as_str());
                assert!(request.get("streamingBehavior").is_none());
                answer(&rpc, &request, json!({"agentInvoked":true}));
            },
        );
        assert!(matches!(sent, Ok(OperationResult::Done)));
        let image = noli_protocol::ImageAttachment {
            name: "screenshot.png".into(), mime_type: "image/png".into(),
            data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jf1cAAAAASUVORK5CYII=".into(),
        };
        for (queue, text, kind, behavior) in [
            (QueueKind::Steering, "/skill:team/review [lib.rs](src/lib.rs)", "prompt", Some("steer")),
            (QueueKind::FollowUp, "Review /skill:review carefully", "prompt", Some("followUp")),
            (QueueKind::Steering, "Ordinary steer", "steer", None),
            (QueueKind::FollowUp, "Ordinary follow-up", "follow_up", None),
            (QueueKind::FollowUp, "/other /skill:review", "follow_up", None),
        ] {
            let operation = match queue {
                QueueKind::Steering => Operation::Steer { text: text.into(), images: vec![image.clone()] },
                QueueKind::FollowUp => Operation::FollowUp { text: text.into(), images: vec![image.clone()] },
            };
            let (result, ()) = tokio::join!(adapter.execute(operation), async {
                let request = command(&mut lines).await;
                assert_eq!(request["type"], kind);
                assert_eq!(request["message"], text);
                assert_eq!(request.get("streamingBehavior").and_then(Value::as_str), behavior);
                assert_eq!(request["images"], json!([{"type":"image", "mimeType":"image/png", "data":image.data}]));
                assert_ne!(request["id"], turn.as_str());
                // A queue prompt must not register another tracked Send turn.
                assert_eq!(rpc.state.lock().prompts.len(), 1);
                answer(&rpc, &request, json!({"agentInvoked":true}));
                if kind == "prompt" {
                    handle_prompt_result(&rpc, &json!({"type":"prompt_result", "id":request["id"],
                        "status":"completed", "sessionSettled":false}));
                    assert!(matches!(history_requests.try_recv(), Ok(Fetch::Incremental)));
                }
            });
            assert!(matches!(result, Ok(OperationResult::Done)), "{result:?}");
            assert_eq!(rpc.state.lock().prompts.get(turn.as_str()), Some(&PromptPhase::Acked));
            assert!(history_requests.try_recv().is_err());
        }

        // Native admission errors still return to the queue operation unchanged.
        let (rejected, ()) = tokio::join!(
            adapter.execute(Operation::FollowUp { text: "/skill:unavailable".into(), images: vec![] }),
            async {
                let request = command(&mut lines).await;
                assert_eq!(request["type"], "prompt");
                assert_eq!(request["streamingBehavior"], "followUp");
                handle_response(&rpc, &json!({"type":"response", "id":request["id"],
                    "command":"prompt", "success":false, "error":"Native skill unavailable"}));
            },
        );
        assert!(matches!(rejected, Err(AgentError::Agent { message }) if message == "Native skill unavailable"));
        assert_eq!(rpc.state.lock().prompts.get(turn.as_str()), Some(&PromptPhase::Acked));

        // Admission creates no user entries. Native consumed history does, once
        // per ID even when a refresh repeats the entry (normal or queued skill).
        let prompt = "/skill:review [lib.rs](src/lib.rs)";
        let entries = json!([
            {"id":"normal-skill", "type":"custom_message", "customType":"skill-prompt",
                "display":true, "attribution":"user", "details":{"prompt":"/skill:review root request"},
                "content":"Expanded normal skill instructions"},
            {"id":"consumed-skill", "type":"custom_message", "customType":"skill-prompt",
                "display":true, "attribution":"user", "details":{"prompt":prompt},
                "content":[{"type":"text", "text":"Expanded queued skill instructions"},
                    {"type":"image", "mimeType":"image/png", "data":"aW1hZ2U="}]}
        ]);
        let mut sync = HistorySync::default();
        for _ in 0..2 {
            let (fetched, ()) = tokio::join!(sync.fetch(&rpc), async {
                let request = command(&mut lines).await;
                assert_eq!(request["type"], "get_entries");
                answer(&rpc, &request, json!({"entries":entries, "leafId":"consumed-skill"}));
            });
            assert!(fetched.is_ok());
        }
        handle_prompt_result(&rpc, &json!({"type":"prompt_result", "id":turn.as_str(),
            "status":"completed", "sessionSettled":true}));
        assert!(rpc.state.lock().prompts.is_empty());
        rpc.hub.close();
        assert_eq!(events.collect::<Vec<_>>().await, vec![
            AgentEvent::TurnStarted { turn: Some(turn.clone()) },
            AgentEvent::SessionSettlement { settled: false },
            AgentEvent::SessionSettlement { settled: false },
            AgentEvent::HistoryAppended { entry: translate::entry(&entries[0]).unwrap() },
            AgentEvent::HistoryAppended { entry: translate::entry(&entries[1]).unwrap() },
            AgentEvent::HistoryLeafChanged { leaf: Some(noli_protocol::NativeEntryId::new("consumed-skill")) },
            AgentEvent::SessionSettlement { settled: true },
            AgentEvent::TurnEnded { turn: Some(turn), end: TurnEnd::Completed, error: None },
        ]);
        assert_eq!(translate::entry(&entries[0]).unwrap().content, noli_protocol::EntryContent::UserMessage {
            text: "/skill:review root request".into(), images: 0,
        });
        assert_eq!(translate::entry(&entries[1]).unwrap().content, noli_protocol::EntryContent::UserMessage {
            text: prompt.into(), images: 1,
        });
        drop(adapter.slot.lock().take());
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }
}

#[cfg(test)]
mod edit_stream_tests;

#[cfg(test)]
mod edit_stream_native_smoke;

/// #247: `lifecycle` spans only the launch reservation and publication, never
/// extension staging, the launcher or the handshake (PERFORMANCE.md section 3).
#[cfg(test)]
mod lifecycle_lock_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    /// Optionally holds `launch` (a launcher waiting on a runtime activation
    /// stands in), then starts a child that never sends its ready frame.
    #[derive(Debug)]
    struct GatedLauncher { gated: bool, entered: Notify, release: tokio::sync::Semaphore, spawned: Notify, pids: Mutex<Vec<u32>> }
    impl GatedLauncher {
        fn new(gated: bool) -> Arc<Self> {
            Arc::new(Self { gated, entered: Notify::new(), release: tokio::sync::Semaphore::new(0), spawned: Notify::new(), pids: Mutex::new(Vec::new()) })
        }
    }
    #[async_trait::async_trait]
    impl Launcher for GatedLauncher {
        async fn launch(&self, _: LaunchCommand) -> Result<Child, AgentError> {
            self.entered.notify_one();
            if self.gated { self.release.acquire().await.unwrap().forget(); }
            let child = Command::new("sh").args(["-c", "exec sleep 30"])
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
                .kill_on_drop(true).spawn().unwrap();
            self.pids.lock().push(child.id().unwrap());
            self.spawned.notify_one();
            Ok(child)
        }
    }

    fn adapter(launcher: Arc<GatedLauncher>) -> Arc<OmpAdapter> {
        Arc::new(OmpAdapter::with_launcher(launcher, OmpConfig { ready_timeout: Duration::from_secs(60), state_timeout: Duration::from_secs(60) }))
    }

    fn start(adapter: &Arc<OmpAdapter>) -> tokio::task::JoinHandle<Result<OperationResult, AgentError>> {
        let adapter = adapter.clone();
        tokio::spawn(async move {
            adapter.execute(Operation::Start { config: SessionConfig {
                working_dir: std::env::temp_dir(), env: Vec::new(), approval: ApprovalPolicy::AgentDefault, model: None, thinking: None,
            }}).await
        })
    }

    fn stopped_during_startup(result: Result<OperationResult, AgentError>) -> bool {
        matches!(result, Err(AgentError::Conflict { message }) if message == STOPPED_DURING_STARTUP)
    }

    /// Stop answers promptly while the launcher is held, and the launch is
    /// cancelled before it can start a process.
    #[tokio::test]
    async fn lifecycle_lock_stop_does_not_wait_behind_a_gated_launch() {
        let launcher = GatedLauncher::new(true);
        let adapter = adapter(launcher.clone());
        let launch = start(&adapter);
        tokio::time::timeout(Duration::from_secs(10), launcher.entered.notified()).await.expect("launch reached its launcher");
        let stop = tokio::time::timeout(Duration::from_secs(2), adapter.execute(Operation::Stop)).await
            .expect("Stop must not wait behind launch work");
        assert!(matches!(stop, Ok(OperationResult::Done)), "{stop:?}");
        let launched = tokio::time::timeout(Duration::from_secs(2), launch).await.expect("launch returns once stopped").unwrap();
        assert!(stopped_during_startup(launched));
        launcher.release.add_permits(1);
        assert!(launcher.pids.lock().is_empty(), "a stopped launch started no process");
        assert!(adapter.slot.lock().is_none() && adapter.starting.lock().is_none());
    }

    /// Review #247 P1: publish A, Stop, then launch B reserves before A's
    /// launch returns. A's guard must not clear B's reservation, or Stop could
    /// no longer reach B.
    #[tokio::test]
    async fn lifecycle_lock_published_launch_never_clears_a_later_reservation() {
        let launcher = GatedLauncher::new(true);
        let adapter = adapter(launcher.clone());
        // Launch A reserves, then publishes (releasing its reservation under `lifecycle`).
        let (_a_stop, a) = adapter.reserve().await.unwrap();
        { let _lifecycle = adapter.lifecycle.lock().await; a.release(); }
        // A's process has been stopped and exited; nothing is reserved.
        assert!(matches!(adapter.execute(Operation::Stop).await, Err(AgentError::Conflict { message }) if message == NOT_RUNNING));
        // B reserves while A is still finishing its post-publication work.
        let b = start(&adapter);
        tokio::time::timeout(Duration::from_secs(10), launcher.entered.notified()).await.expect("launch B reached its launcher");
        drop(a);
        assert!(adapter.starting.lock().is_some(), "launch A cleared launch B's reservation");
        let stop = tokio::time::timeout(Duration::from_secs(2), adapter.execute(Operation::Stop)).await.expect("Stop reaches B");
        assert!(matches!(stop, Ok(OperationResult::Done)), "{stop:?}");
        assert!(stopped_during_startup(tokio::time::timeout(Duration::from_secs(2), b).await.unwrap().unwrap()));
        assert!(launcher.pids.lock().is_empty());
    }

    /// Stop during the handshake tears the unpublished process down before it
    /// returns, as a clean stop rather than a startup failure; the adapter is
    /// left free for a later Start.
    #[tokio::test]
    async fn lifecycle_lock_stop_during_handshake_kills_the_unpublished_process() {
        let launcher = GatedLauncher::new(false);
        let adapter = adapter(launcher.clone());
        let mut events = adapter.events();
        let launch = start(&adapter);
        tokio::time::timeout(Duration::from_secs(10), launcher.spawned.notified()).await.expect("the child started");
        let pid = launcher.pids.lock()[0];
        let stop = tokio::time::timeout(Duration::from_secs(5), adapter.execute(Operation::Stop)).await
            .expect("Stop must not wait for the handshake's ready timeout");
        assert!(matches!(stop, Ok(OperationResult::Done)), "{stop:?}");
        assert!(!noli_platform::process::exists(pid), "the unpublished process exited before Stop returned");
        assert!(stopped_during_startup(tokio::time::timeout(Duration::from_secs(2), launch).await.unwrap().unwrap()));
        assert!(adapter.slot.lock().is_none() && adapter.starting.lock().is_none(), "nothing stays published or reserved");
        assert!(matches!(adapter.execute(Operation::Stop).await, Err(AgentError::Conflict { message }) if message == NOT_RUNNING));
        let mut statuses = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(event) = events.next().await {
                match event {
                    AgentEvent::SessionStatus { status } => { let stopped = status == SessionStatus::Stopped; statuses.push(status); if stopped { break; } },
                    AgentEvent::Notice { level: NoticeLevel::Error, message, .. } => panic!("a stopped launch reported a failure: {message}"),
                    _ => {},
                }
            }
        }).await.expect("the stopped process reports a clean exit");
        assert!(!statuses.contains(&SessionStatus::Failed), "{statuses:?}");
    }
}
