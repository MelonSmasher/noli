//! Operations the core sends to an adapter, and events an adapter emits.
//!
//! These are the protocol's messages. The in-process trait and the child-process
//! transport carry exactly these types, so the two can't drift. Nothing here is
//! OMP-specific except the `ext` namespace.

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::capability::{Capabilities, Capability};
use crate::ids::{
    NativeEntryId, NativeMessageId, NativeRequestId, NativeSessionId, NativeToolCallId, ProviderId,
    ResumeHandle, TurnId,
};

/// Everything the core decides about how a session runs. The adapter owns the
/// transport; the core owns the workspace (ARCHITECTURE.md section 1, rule 4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionConfig {
    pub working_dir: PathBuf,
    /// Extra environment variables for the agent process. Values are secret;
    /// never log them.
    pub env: Vec<(String, String)>,
    pub approval: ApprovalPolicy,
    /// Model to start with, as `provider/model`. `None` uses the agent's default.
    pub model: Option<String>,
    /// Thinking level to start with. `None` uses the agent's default.
    pub thinking: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalPolicy {
    /// Use whatever the agent's own configuration says.
    AgentDefault,
    /// Ask before writes and command execution.
    AlwaysAsk,
    /// Ask before command execution only.
    WritesOnly,
    /// Auto-approve everything. Only when the user explicitly picks it.
    Never,
}

/// A user-selected picture. `data` is canonical standard base64, without a
/// data URL prefix. Names are display metadata, never filesystem paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImageAttachment {
    pub name: String,
    pub mime_type: String,
    pub data: String,
}

pub const MAX_PROMPT_IMAGES: usize = 4;
pub const MAX_IMAGE_BYTES: usize = 5 << 20;
/// Leaves room for framing and durable event/projection envelopes within the
/// 64 MiB wire limit, including an event and its projected prompt together.
pub const MAX_PROMPT_BYTES: usize = 30 << 20;

/// Thread lifecycle actions available to an owning main agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadFinishAction {
    Settle,
    Archive,
}

/// A host-owned tool request. Identity is supplied by the adapter, not tool arguments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadControlRequest {
    pub id: String,
    pub session: NativeSessionId,
    pub tool: String,
    pub arguments: serde_json::Value,
    /// A subagent of `session` that asked through the main session's host
    /// tool. Absent means the main agent. The adapter verifies it against the
    /// native subagent lifecycle; it never grants authority beyond `session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester: Option<NativeRequester>,
}

/// The non-main agent behind a host tool call, verified by the adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NativeRequester {
    /// A live task subagent of the requesting session, by native agent ID.
    Child { agent_id: String },
    /// The session's advisor. Read-only.
    Advisor,
}

/// Native OMP controls from public RPC and negotiated independent bridge APIs.
/// Persisted defaults belong to settings; these actions control the live session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum NativeSessionAction {
    SetQueueMode { queue: QueueKind, mode: NativeQueueMode },
    SetInterruptMode { mode: NativeInterruptMode },
    SetAutoRetry { enabled: bool },
    AbortRetry,
    SetCacheWarming { mode: NativeCacheWarmingMode },
    SetAutoCompaction { enabled: bool },
    Compact { instructions: Option<String> },
    Handoff { instructions: Option<String> },
    GoalGet,
    /// Budget is a positive integer; upstream only accepts it when creating a goal.
    GoalCreate { objective: String, token_budget: Option<u64> },
    GoalPause,
    GoalResume,
    GoalDrop,
    /// Full upstream live state, including queue/interrupt/compaction mode settings.
    GetState,
    GetTree,
    GetSessionStats,
    GetBranchMessages,
    GetLastAssistantText,
    SetSessionName { name: String },
    /// Fork snapshots refuse any work that could still write to the transcript.
    Fork { entry: Option<NativeEntryId> },
    Branch { entry: NativeEntryId },
    NewSession { parent_session: Option<String> },
    SwitchSession { session_path: String },
    OpenSession { session_dir: String },
    ExportHtml { output_path: Option<String> },
    NavigateTree { target_id: NativeEntryId, summarize: Option<bool> },
    /// Mutate this goal's budget, not a global spending-wallet setting.
    GoalBudget { token_budget: Option<u64> },
    MemoryStatus,
    MemorySearch { query: String, limit: Option<u32> },
    MemorySave { content: String, context: Option<String>, source: Option<String>, importance: Option<f64> },
    /// Destructive maintenance requires separate host confirmation.
    MemoryClear { confirmed: bool },
    MemoryEnqueue,
    MemoryStats,
    MemoryDiagnose,
    MemoryQueue,
    /// Available only when the native host installed its real review handler.
    PlanPropose { title: String },
}

impl NativeSessionAction {
    pub fn changes_binding(&self) -> bool {
        matches!(self, Self::Fork { .. } | Self::Branch { .. } | Self::NewSession { .. }
            | Self::SwitchSession { .. } | Self::OpenSession { .. })
    }

    pub fn is_idempotent(&self) -> bool {
        match self {
            Self::SetQueueMode { .. } | Self::SetInterruptMode { .. }
            | Self::SetAutoRetry { .. } | Self::SetCacheWarming { .. }
            | Self::SetAutoCompaction { .. } | Self::GoalGet | Self::GetState | Self::GetTree
            | Self::GetSessionStats | Self::GetBranchMessages | Self::GetLastAssistantText
            | Self::SetSessionName { .. } => true,
            Self::MemoryStatus | Self::MemorySearch { .. } | Self::MemoryStats
            | Self::MemoryDiagnose | Self::MemoryQueue => true,
            // Pause/resume/drop alter continuation admission and tool restoration;
            // recovery must not replay them after later user activity.
            Self::AbortRetry | Self::Compact { .. } | Self::Handoff { .. }
            | Self::GoalCreate { .. } | Self::GoalPause | Self::GoalResume | Self::GoalDrop
            | Self::Fork { .. } | Self::Branch { .. } | Self::NewSession { .. }
            | Self::SwitchSession { .. } | Self::OpenSession { .. } | Self::ExportHtml { .. }
            | Self::NavigateTree { .. } | Self::GoalBudget { .. } | Self::MemorySave { .. }
            | Self::MemoryClear { .. } | Self::MemoryEnqueue | Self::PlanPropose { .. } => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum NativeQueueMode {
    #[serde(rename = "all")]
    All,
    #[serde(rename = "one-at-a-time")]
    OneAtATime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NativeInterruptMode { Immediate, Wait }

/// Idle warming also covers gaps between turns; warming can incur provider cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NativeCacheWarmingMode { Off, Streaming, Idle }

/// Authoritative `GoalModeState`, including paused and budget-limited goals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NativeGoalState {
    pub enabled: bool,
    pub mode: String,
    #[serde(default)]
    pub reason: Option<String>,
    pub goal: NativeGoal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NativeGoal {
    pub id: String,
    pub objective: String,
    /// Upstream: active, paused, budget-limited, complete or dropped.
    pub status: String,
    pub token_budget: Option<u64>,
    pub tokens_used: u64,
    pub time_used_seconds: f64,
    pub created_at: u64,
    pub updated_at: u64,
}

/// One operation the core asks an adapter to perform.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Operation {
    /// Start a fresh native session.
    Start {
        config: SessionConfig,
    },
    /// Start a process on an existing native session.
    Resume {
        config: SessionConfig,
        handle: ResumeHandle,
        /// The last native entry the host already recorded for this session.
        /// History resumes strictly after it instead of re-reading the whole
        /// transcript, which can exceed the agent's response limit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        history_since: Option<NativeEntryId>,
        /// Entries the host recorded just before `history_since`, oldest
        /// first and bounded. An agent can lose entries it had not persisted
        /// when it stopped; history then resumes after the newest of these it
        /// still has, rather than re-reading everything.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        history_before: Vec<NativeEntryId>,
    },
    Stop,
    /// The live session state.
    Status,
    /// Refresh authoritative native state, then emit `Synchronized` after its
    /// snapshots. Completion alone does not mean the host consumed the events.
    Synchronize { token: u64 },
    /// Resolve a current-thread host tool call without waiting for thread shutdown.
    ThreadControlReply {
        request_id: String,
        session: NativeSessionId,
        result: serde_json::Value,
        is_error: bool,
    },
    /// A prompt. `turn` is echoed back on the turn's events.
    Send {
        turn: TurnId,
        text: String,
        #[serde(default)]
        images: Vec<ImageAttachment>,
    },
    Interrupt,
    Steer {
        text: String,
        #[serde(default)]
        images: Vec<ImageAttachment>,
    },
    FollowUp {
        text: String,
        #[serde(default)]
        images: Vec<ImageAttachment>,
    },
    Answer {
        request: NativeRequestId,
        answer: InputAnswer,
    },
    /// Updates a pending form's draft and inactivity deadline without answering it.
    InputActivity {
        request: NativeRequestId,
        answers: Vec<AskAnswer>,
    },
    ReadHistory {
        since: Option<NativeEntryId>,
    },
    /// Start a new native session holding the path up to the parent of
    /// `entry`, which must be one of the agent's own user-message entries.
    /// The old session is left unchanged.
    BranchFrom {
        entry: NativeEntryId,
    },
    ListModels,
    /// `model` is `provider/model`, as listed by `ListModels`.
    SetModel {
        model: String,
    },
    SetThinking {
        level: String,
    },
    Compact {
        instructions: Option<String>,
    },
    /// Compact the current session in place using a generated handoff document.
    Handoff {
        instructions: Option<String>,
    },
    ListCommands,
    AgentsList {
        persisted: Option<bool>,
    },
    AgentsOutput {
        agent_id: String,
        /// Exclusive upper line bound. Omitted means the newest page.
        offset: Option<u64>,
        /// Defaults to 200 lines; maximum 500, also bounded to 64 KiB.
        limit: Option<u32>,
        /// Serve the page from the transcript with this revision, as an
        /// earlier page reported it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<String>,
    },
    AgentsSteer {
        agent_id: String,
        text: String,
    },
    AgentsFollowUp {
        agent_id: String,
        text: String,
    },
    AgentsTurn {
        agent_id: String,
        text: String,
        agent: Option<String>,
    },
    AgentsKill {
        agent_id: String,
    },
    /// Cancel one running background job of the root session.
    CancelJob {
        job_id: String,
    },
    /// Typed, host-authorized native session control.
    NativeControl { action: NativeSessionAction },
}

impl Operation {
    /// Whether running this twice has the same effect as running it once.
    /// Recovery reruns idempotent operations and never reruns the rest
    /// (ARCHITECTURE.md section 2, operations).
    pub fn is_idempotent(&self) -> bool {
        match self {
            Operation::NativeControl { action } => action.is_idempotent(),
            Operation::Status
            | Operation::Synchronize { .. }
            | Operation::ThreadControlReply { .. }
            | Operation::AgentsList { .. }
            | Operation::AgentsOutput { .. }
            | Operation::ReadHistory { .. }
            | Operation::ListModels
            | Operation::ListCommands
            | Operation::SetModel { .. }
            | Operation::SetThinking { .. } => true,
            Operation::Start { .. }
            | Operation::AgentsSteer { .. }
            | Operation::AgentsFollowUp { .. }
            | Operation::AgentsTurn { .. }
            | Operation::AgentsKill { .. }
            | Operation::CancelJob { .. }
            | Operation::Resume { .. }
            | Operation::Stop
            | Operation::Send { .. }
            | Operation::Interrupt
            | Operation::Steer { .. }
            | Operation::FollowUp { .. }
            | Operation::Answer { .. }
            | Operation::InputActivity { .. }
            | Operation::BranchFrom { .. }
            | Operation::Compact { .. }
            | Operation::Handoff { .. } => false,
        }
    }

    /// The capability an adapter must report available before it accepts this
    /// operation. `None` for operations every adapter must support.
    pub fn required_capability(&self) -> Option<Capability> {
        match self {
            Operation::NativeControl { .. } => Some(Capability::NativeControl),
            Operation::Start { .. }
            | Operation::Stop
            | Operation::Status
            | Operation::Synchronize { .. }
            | Operation::ThreadControlReply { .. }
            | Operation::AgentsList { .. }
            | Operation::AgentsOutput { .. }
            | Operation::AgentsSteer { .. }
            | Operation::AgentsFollowUp { .. }
            | Operation::AgentsTurn { .. }
            | Operation::AgentsKill { .. }
            | Operation::CancelJob { .. }
            | Operation::Send { .. } => None,
            Operation::Resume { .. } => Some(Capability::Resume),
            Operation::Interrupt => Some(Capability::Interrupt),
            Operation::Steer { .. } => Some(Capability::Steer),
            Operation::FollowUp { .. } => Some(Capability::FollowUp),
            Operation::Answer { .. } | Operation::InputActivity { .. } => Some(Capability::AnswerInput),
            Operation::ReadHistory { .. } => Some(Capability::ReadHistory),
            Operation::BranchFrom { .. } => Some(Capability::BranchFrom),
            Operation::ListModels | Operation::SetModel { .. } => Some(Capability::ModelSwitch),
            Operation::SetThinking { .. } => Some(Capability::ThinkingLevels),
            Operation::Compact { .. } => Some(Capability::Compact),
            Operation::Handoff { .. } => Some(Capability::Handoff),
            Operation::ListCommands => Some(Capability::SlashCommands),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QueueKind {
    Steering,
    FollowUp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputAnswer {
    /// Answers an `approval` request.
    Approve,
    /// Answers an `approval` request.
    Deny,
    /// Answers `select`, `text` and `editor` requests.
    Value {
        value: String,
    },
    /// Answers a `confirm` request.
    Confirmed {
        confirmed: bool,
    },
    Ask { answers: Vec<AskAnswer> },
    Cancelled,
}

/// The adapter's reply to one operation. Events caused by the operation arrive
/// separately on the event stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum OperationResult {
    Started {
        session: NativeSessionId,
        handle: ResumeHandle,
        capabilities: Capabilities,
    },
    Done,
    Status {
        state: SessionState,
    },
    History {
        page: HistoryPage,
    },
    /// `BranchFrom` minted a new native session. `editor_text` is the
    /// selected user message, for the composer, when the agent returned it.
    Branched {
        session: NativeSessionId,
        handle: ResumeHandle,
        editor_text: Option<String>,
    },
    /// The agent refused the branch (an extension cancelled it); the session
    /// is unchanged.
    BranchCancelled,
    Models {
        models: Vec<ModelInfo>,
    },
    Commands {
        commands: Vec<SlashCommand>,
    },
    AgentsList {
        controls: crate::AgentsListResult,
    },
    AgentsOutput {
        output: crate::AgentOutput,
        /// Opaque identity of the whole child transcript the page was cut
        /// from: equal on every page of one unchanged transcript.
        /// `None` when an adapter cannot identify a transcript revision.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<String>,
    },
    AgentsQueued {
        queued: crate::AgentQueued,
    },
    AgentsTurn {
        turn: crate::AgentTurnResult,
    },
    AgentsKill {
        kill: crate::AgentKillResult,
    },
    JobCancelled {
        cancelled: bool,
    },
    /// Actual upstream response. Lifecycle actions also return `binding` with
    /// session/handle/editor_text after the `BindingCreated` stream barrier.
    NativeControl { data: serde_json::Value },
}

/// Live session state, as the agent reports it. Never saved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionState {
    pub status: SessionStatus,
    pub model: Option<ModelRef>,
    pub thinking: Option<String>,
    pub queue: QueueState,
    pub context: Option<ContextUsage>,
    pub session_name: Option<String>,
    pub tokens_per_second: Option<f64>,
    /// Why the session is or isn't settled, when the agent reports it.
    #[serde(default)]
    pub native_settlement: Option<NativeSettlement>,
    /// Authoritative native todo phases; independent of the agent's HUD visibility.
    #[serde(default)]
    pub todo_phases: Vec<TodoPhase>,
    /// Observed goal lifecycle and budget; never inferred from local settings.
    #[serde(default)]
    pub goal: Option<Box<NativeGoalState>>,
}

/// A named group of native todo tasks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TodoPhase {
    pub name: String,
    pub tasks: Vec<TodoItem>,
}

/// Native OMP todo lifecycle states, without collapsing blocked or abandoned tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
    Abandoned,
    Blocked,
}

/// A native todo task. OMP identifies tasks by their content, not a task ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TodoItem {
    pub content: String,
    pub status: TodoStatus,
    pub blocker: Option<String>,
    pub details: Option<String>,
    pub notes: Option<Vec<String>>,
}

/// The agent's settlement inputs. A session can be idle (not streaming) yet
/// unsettled: queued input or background work can still start another turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NativeSettlement {
    pub settled: bool,
    /// Queued messages, including hidden ones the visible queues omit.
    pub queued: u32,
    /// Background work (running jobs, undelivered results) can still wake the session.
    pub pending_async_work: bool,
}

/// Observed settlement detail from the child bridge: what exactly is pending.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkState {
    pub settled: bool,
    pub streaming: bool,
    pub admitted_submission: bool,
    pub queued: u32,
    /// Of `queued`, messages hidden from the visible steering/follow-up queues.
    pub hidden_queued: u32,
    pub pending_async_work: bool,
    pub jobs: Vec<BackgroundJob>,
    /// Finished job results not yet delivered into the conversation.
    pub undelivered_results: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Bash,
    Task,
    Eval,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BackgroundJob {
    pub id: String,
    pub kind: JobKind,
    pub label: String,
    /// Milliseconds since the Unix epoch.
    pub started_ms: u64,
    /// The child agent the job runs, when it runs one.
    pub agent_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelRef {
    /// `provider/model`.
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueueState {
    pub steering: Vec<String>,
    pub follow_up: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContextUsage {
    pub tokens: u64,
    pub window: u64,
    pub percent: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ModelInfo {
    /// `provider/model`.
    pub id: String,
    pub name: String,
    pub provider: String,
    pub reasoning: bool,
    /// Thinking levels the model accepts. Empty when it has none.
    pub thinking_levels: Vec<String>,
    pub context_window: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SlashCommand {
    pub name: String,
    pub description: Option<String>,
    /// Argument hint, for example `[model]`.
    pub hint: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryPage {
    pub entries: Vec<HistoryEntry>,
    /// The active branch tip. Can change with no new entries (ARCHITECTURE.md section 2).
    pub leaf: Option<NativeEntryId>,
}

/// One durable record in the agent's history, already translated out of the
/// provider's format.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryEntry {
    pub id: NativeEntryId,
    pub parent: Option<NativeEntryId>,
    /// Milliseconds since the Unix epoch, when the agent records one.
    pub timestamp_ms: Option<i64>,
    pub content: EntryContent,
}

/// Native queued-activity interruption, not a successful tool result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolInterruption {
    NotStarted,
    Started,
}

/// Closed set of entry kinds. A provider kind Noli doesn't recognize maps to
/// `Unrecognized`, never dropped; bookkeeping records map to `Hidden`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EntryContent {
    UserMessage {
        text: String,
        images: u32,
    },
    AssistantMessage {
        blocks: Vec<ContentBlock>,
        model: Option<String>,
        /// Upstream response identity reported by OMP; joins Gateway attempt usage.
        #[serde(default)]
        response_id: Option<String>,
        stop: Option<StopReason>,
        error: Option<String>,
        usage: Option<Usage>,
    },
    ToolResult {
        call: NativeToolCallId,
        tool: String,
        text: String,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interruption: Option<ToolInterruption>,
        images: u32,
    },
    BashExecution {
        command: String,
        output: String,
        exit_code: Option<i64>,
        cancelled: bool,
    },
    Compaction {
        summary: String,
        tokens_before: Option<u64>,
    },
    BranchSummary {
        summary: String,
    },
    ModelChange {
        model: String,
    },
    ThinkingChange {
        level: Option<String>,
    },
    CustomMessage {
        custom_type: String,
        text: String,
    },
    /// Bookkeeping the agent records but doesn't display (usage, labels,
    /// session init, extension state).
    Hidden {
        native_kind: String,
    },
    Unrecognized {
        native_kind: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    ToolCall {
        call: NativeToolCallId,
        name: String,
        /// Tool arguments are arbitrary JSON by nature.
        arguments: serde_json::Value,
        intent: Option<String>,
    },
    Image {
        mime_type: String,
        /// Base64 image bytes, resolved from native session blob storage by OMP.
        data: String,
    },
    Other {
        native_kind: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Stop,
    Length,
    ToolUse,
    Error,
    Aborted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub total: u64,
    /// USD.
    pub cost: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Starting,
    Idle,
    Running,
    Compacting,
    Retrying,
    /// The process exited normally.
    Stopped,
    /// The process exited unexpectedly or couldn't start.
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TurnEnd {
    Completed,
    Interrupted,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnError {
    pub message: String,
    /// The agent says resubmitting later may succeed.
    pub retryable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    User,
    Assistant,
    ToolResult,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeltaKind {
    Text,
    Thinking,
    /// Streaming tool-call arguments (partial JSON).
    ToolArguments,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputKind {
    /// Permission to run a tool call.
    Approval {
        tool: Option<String>,
        detail: String,
    },
    Select {
        options: Vec<SelectOption>,
        /// The user may answer with free text instead of an option.
        #[serde(default)]
        custom: bool,
    },
    Ask { questions: Vec<AskQuestion> },
    Confirm {
        message: String,
    },
    Text {
        placeholder: Option<String>,
    },
    Editor {
        prefill: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelectOption {
    pub label: String,
    pub description: Option<String>,
    #[serde(default)]
    pub preview: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AskQuestion {
    pub id: String,
    pub question: String,
    pub header: Option<String>,
    pub options: Vec<SelectOption>,
    #[serde(default)]
    pub multi: bool,
    pub recommended: Option<usize>,
    /// Native form metadata; absent for legacy ask dialogs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<AskFormField>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AskFormField {
    pub required: bool,
    pub custom: bool,
    /// Literal custom-choice draft when a form is recreated after validation.
    #[serde(default)]
    pub custom_value: String,
    /// Initially selected option labels, not provider option values.
    pub initial: Vec<String>,
    pub text: Option<AskFormText>,
    pub context: Option<String>,
    pub error: Option<String>,
    /// Full inactivity interval for an adapted native form (first question only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactivity_timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AskFormText {
    /// Literal initial or retry draft, including whitespace.
    pub value: String,
    pub placeholder: String,
    pub multiline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AskAnswer {
    pub id: String,
    pub selected_options: Vec<String>,
    pub custom_input: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NoticeLevel {
    Info,
    Warning,
    Error,
}

/// Every event an adapter can emit (ARCHITECTURE.md section 3).
///
/// Only [`AgentEvent::is_durable`] events are written to the event log; the
/// rest are live state, forwarded to the UI and never saved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "event")]
pub enum AgentEvent {
    #[serde(rename = "session.status")]
    SessionStatus { status: SessionStatus },
    #[serde(rename = "session.state")]
    SessionState { state: SessionState },
    /// All snapshots requested by `Synchronize` precede this stream barrier.
    #[serde(rename = "session.synchronized")]
    Synchronized { token: u64 },
    /// Native work can outlive a prompt result; checkout ownership follows settlement.
    #[serde(rename = "session.settlement")]
    SessionSettlement { settled: bool },
    #[serde(rename = "thread.control_requested")]
    ThreadControlRequested { request: ThreadControlRequest },
    #[serde(rename = "thread.control_cancelled")]
    ThreadControlCancelled { request_id: String, session: NativeSessionId },
    /// The process now serves `session` instead of `replaces`. A stream
    /// barrier, not saved: events before it belong to `replaces`, events
    /// after it to `session`.
    #[serde(rename = "binding.created")]
    BindingCreated {
        session: NativeSessionId,
        replaces: Option<NativeSessionId>,
    },
    /// The agent accepted a prompt.
    #[serde(rename = "turn.started")]
    TurnStarted { turn: Option<TurnId> },
    /// The prompt finished; native asynchronous work may still be pending.
    #[serde(rename = "turn.ended")]
    TurnEnded {
        turn: Option<TurnId>,
        end: TurnEnd,
        error: Option<TurnError>,
    },
    #[serde(rename = "message.started")]
    MessageStarted {
        message: NativeMessageId,
        role: MessageRole,
    },
    #[serde(rename = "message.delta")]
    MessageDelta {
        message: NativeMessageId,
        block: u32,
        kind: DeltaKind,
        text: String,
    },
    #[serde(rename = "message.completed")]
    MessageCompleted { message: NativeMessageId },
    /// New native advisor feedback, emitted live only and never replayed from history.
    #[serde(rename = "advisor.message")]
    AdvisorMessage { message: NativeMessageId, text: String },
    #[serde(rename = "tool.started")]
    ToolStarted {
        call: NativeToolCallId,
        name: String,
        arguments: serde_json::Value,
        intent: Option<String>,
    },
    /// The tool's output so far (replaces the previous update).
    #[serde(rename = "tool.updated")]
    ToolUpdated {
        call: NativeToolCallId,
        output: String,
    },
    #[serde(rename = "tool.completed")]
    ToolCompleted {
        call: NativeToolCallId,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interruption: Option<ToolInterruption>,
    },
    #[serde(rename = "input.requested")]
    InputRequested {
        request: NativeRequestId,
        title: String,
        input: InputKind,
        timeout_ms: Option<u64>,
    },
    #[serde(rename = "input.resolved")]
    InputResolved { request: NativeRequestId },
    /// The agent withdrew the request.
    #[serde(rename = "input.cancelled")]
    InputCancelled { request: NativeRequestId },
    #[serde(rename = "history.appended")]
    HistoryAppended { entry: HistoryEntry },
    #[serde(rename = "history.leaf_changed")]
    HistoryLeafChanged { leaf: Option<NativeEntryId> },
    #[serde(rename = "history.resync_required")]
    HistoryResyncRequired,
    #[serde(rename = "queue.updated")]
    QueueUpdated {
        steering: Vec<String>,
        follow_up: Vec<String>,
    },
    #[serde(rename = "capabilities.changed")]
    CapabilitiesChanged { capabilities: Capabilities },
    #[serde(rename = "notice")]
    Notice {
        level: NoticeLevel,
        message: String,
        /// Replaces the notice with this exact source; an empty message clears it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    #[serde(rename = "ext")]
    Ext { ext: ExtEvent },
}

impl AgentEvent {
    /// Durable events are written to the event log; everything else is live
    /// state (ARCHITECTURE.md sections 2 and 5). `binding.created` is a
    /// stream barrier the host turns into its own decided binding event.
    pub fn is_durable(&self) -> bool {
        matches!(
            self,
            AgentEvent::TurnStarted { .. }
                | AgentEvent::TurnEnded { .. }
                | AgentEvent::InputRequested { .. }
                | AgentEvent::InputResolved { .. }
                | AgentEvent::InputCancelled { .. }
                | AgentEvent::HistoryAppended { .. }
                | AgentEvent::HistoryLeafChanged { .. }
                | AgentEvent::HistoryResyncRequired
        )
    }

    /// The agent's ID for this event, for deduplication within a binding.
    pub fn native_id(&self) -> Option<String> {
        match self {
            AgentEvent::HistoryAppended { entry } => Some(format!("entry:{}", entry.id)),
            AgentEvent::InputRequested { request, .. } => Some(format!("input:{request}")),
            AgentEvent::InputResolved { request } | AgentEvent::InputCancelled { request } => {
                Some(format!("input-end:{request}"))
            }
            AgentEvent::TurnStarted { turn: Some(turn) } => Some(format!("turn-start:{turn}")),
            AgentEvent::TurnEnded {
                turn: Some(turn), ..
            } => Some(format!("turn-end:{turn}")),
            _ => None,
        }
    }
}

/// Provider-specific events, namespaced. All are live state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "ext")]
pub enum ExtEvent {
    /// An extension's status-bar text. `None` clears it.
    #[serde(rename = "omp.status")]
    OmpStatus { key: String, text: Option<String> },
    /// An extension's text widget. `None` clears it.
    #[serde(rename = "omp.widget")]
    OmpWidget {
        key: String,
        lines: Option<Vec<String>>,
    },
    /// The full set of running subagents.
    #[serde(rename = "omp.agent_controls")]
    OmpAgentControls { controls: crate::AgentsListResult },
    /// What keeps the session unsettled (bridge `work.get`). `None` once unavailable.
    #[serde(rename = "omp.work")]
    OmpWork { work: Option<WorkState> },
    #[serde(rename = "omp.subagents")]
    OmpSubagents { agents: Vec<SubagentInfo> },
    /// An extension asks the user to open a URL (for example to log in).
    #[serde(rename = "omp.open_url")]
    OmpOpenUrl {
        url: String,
        launch_url: Option<String>,
        instructions: Option<String>,
    },
    /// An extension replaces the host composer's text; this never submits it.
    #[serde(rename = "omp.editor_text")]
    OmpEditorText { text: String },
    #[serde(rename = "omp.compaction")]
    OmpCompaction {
        phase: CompactionPhase,
        error: Option<String>,
    },
    #[serde(rename = "omp.retry")]
    OmpRetry {
        attempt: u32,
        max_attempts: u32,
        error: String,
    },
    /// A native agent run started (OMP `agent_start`), whoever started it.
    /// `continues` is true when the previous run ended non-terminally: this
    /// run resumes it (a continuation or an awaited background-job result).
    #[serde(rename = "omp.run_started")]
    OmpRunStarted { continues: bool },
    /// A native agent run ended (OMP `agent_end`). `terminal` is false when a
    /// continuation or async delivery remains. `succeeded` is true only when
    /// the run's final assistant message stopped normally: errors, aborts,
    /// refusals and runs ending without a final response are not successes.
    #[serde(rename = "omp.run_ended")]
    OmpRunEnded { terminal: bool, succeeded: bool },
    /// The available slash commands changed; list them again.
    #[serde(rename = "omp.commands_changed")]
    OmpCommandsChanged,
    #[serde(rename = "omp.unrecognized")]
    OmpUnrecognized { frame_type: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CompactionPhase {
    Started,
    Finished,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SubagentInfo {
    pub id: String,
    pub agent: String,
    pub description: Option<String>,
    /// `pending`, `running`, `completed`, `failed` or `aborted`.
    pub status: String,
    pub task: Option<String>,
    pub current_tool: Option<String>,
    pub last_intent: Option<String>,
    pub tool_count: u64,
    pub tokens: u64,
    /// USD.
    pub cost: f64,
    pub duration_ms: u64,
    #[serde(default)]
    pub state: crate::ChildState,
    #[serde(default)]
    pub kind: crate::ChildKind,
    #[serde(default)]
    pub live: bool,
    #[serde(default)]
    pub streaming: bool,
    #[serde(default)]
    pub definition: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub last_activity: u64,
    /// Observed live model or host-retained model for a parked child.
    #[serde(default)]
    pub model: Option<String>,
    /// Effective live thinking level; absent when not observed.
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub requests: Option<u64>,
    #[serde(default)]
    pub context_tokens: Option<u64>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
    #[serde(default)]
    pub session_cost: Option<f64>,
    /// Lifetime OMP usage, including completed task results; absent on older bridges.
    #[serde(default)]
    pub cost_total: Option<f64>,
    #[serde(default)]
    pub cost_task_results: Option<f64>,
    #[serde(default)]
    pub cost_advisors: Option<f64>,
    #[serde(default)]
    pub cost_subscription: Option<bool>,
    #[serde(default)]
    pub cost_advisor_subscription: Option<bool>,
    #[serde(default)]
    pub tokens_per_second: Option<f64>,
}

/// Who the adapter is and which protocol version it speaks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterInfo {
    pub provider: ProviderId,
    pub protocol_version: u32,
    pub adapter_version: String,
}
