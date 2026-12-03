//! Event-log records (ARCHITECTURE.md section 2).
//!
//! Decided events record what Noli decides; Noli is authoritative. Observed
//! events record what the agent did; the agent is authoritative, and each one
//! with a native ID is recorded at most once per binding.

use noli_protocol::{
    AgentEvent, NativeEntryId, NativeRequestId, NativeSessionId, ResumeHandle, TurnId,
};
use noli_ui_api::{
    ChangeLinkSource, ForgeKind, PromptDelivery, RepositoryIdentity, SettleReason, ThreadSettings,
    Workspace,
};
use serde::{Deserialize, Serialize};

use crate::forge::ServerSettings;
use crate::ids::{BindingId, CommandId, OperationId, ProjectId, ThreadId};

/// Schema version written with every event. Reading an event converts older
/// versions to the current shape; there is only one version so far.
pub const EVENT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcceptedPrompt {
    pub text: String,
    pub images: Vec<noli_protocol::ImageAttachment>,
    pub delivery: PromptDelivery,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum DecidedEvent {
    /// Not tied to a thread.
    #[serde(rename = "project.added")]
    ProjectAdded {
        project_id: ProjectId,
        name: String,
        path: String,
        is_git: bool,
        default_branch: Option<String>,
    },
    #[serde(rename = "thread.created")]
    ThreadCreated {
        project_id: Option<ProjectId>,
        title: String,
        workspace: Workspace,
        settings: ThreadSettings,
    },
    #[serde(rename = "thread.review_context_observed")]
    ThreadReviewContextObserved { target_key: String, head_key: String, branch: String },
    #[serde(rename = "task.snapshot_observed")]
    TaskSnapshotObserved { change: noli_ui_api::TaskSnapshotChange },
    #[serde(rename = "change.branch_retired")]
    ChangeBranchRetired { forge: noli_ui_api::ForgeKind, host: String, repository: String, number: u64 },
    #[serde(rename = "thread.checkout_observed")]
    ThreadCheckoutObserved { branch: Option<String> },
    #[serde(rename = "thread.renamed")]
    ThreadRenamed { title: String },
    /// A display choice for an exact list on one active conversation.
    #[serde(rename = "thread.tasks_dismissed")]
    ThreadTasksDismissed { binding_id: BindingId, tasks: Vec<noli_ui_api::TaskListItem> },
    #[serde(rename = "thread.archived")]
    ThreadArchived,
    /// Durable logical deletion; events and workspace are retained.
    #[serde(rename = "thread.deleted")]
    ThreadDeleted,
    /// Defer lifecycle changes until the requesting process has finished safely.
    #[serde(rename = "thread.finish_requested")]
    ThreadFinishRequested { pending: noli_ui_api::PendingThreadFinish },
    #[serde(rename = "thread.finish_cancelled")]
    ThreadFinishCancelled { request_id: String },
    #[serde(rename = "thread.open_requested")]
    ThreadOpenRequested { pending: noli_ui_api::PendingThreadOpen },
    #[serde(rename = "thread.open_resolved")]
    ThreadOpenResolved { request_id: String, created_thread_id: Option<String> },
    /// The user has seen everything up to this point.
    #[serde(rename = "thread.read")]
    ThreadRead,
    #[serde(rename = "thread.settings_changed")]
    ThreadSettingsChanged { settings: ThreadSettings },
    /// One-time model/effort choice and its explanation are committed atomically.
    #[serde(rename = "thread.auto_model_selected")]
    ThreadAutoModelSelected { decision: noli_ui_api::AutoModelDecision },
    /// A session binding becomes the thread's only active one; the previous
    /// active binding, if any, is superseded. `parent` and `branched_from`
    /// are set when the binding is a branch of `parent` at that native user
    /// entry.
    #[serde(rename = "binding.activated")]
    BindingActivated {
        binding_id: BindingId,
        session: NativeSessionId,
        handle: ResumeHandle,
        parent: Option<BindingId>,
        branched_from: Option<NativeEntryId>,
    },
    /// Relocates owned native state without changing logical binding identity.
    #[serde(rename = "runtime.state_relocated")]
    RuntimeStateRelocated { old_root: String, new_root: String },
    /// Publishes validated owned copies while preserving every binding identity.
    #[serde(rename = "runtime.profile_imported")]
    NativeProfileImported {
        profile: String,
        bindings: Vec<(String, String, String, serde_json::Value)>,
        overlays: Vec<String>,
    },
    /// The binding's native session can no longer be resumed.
    #[serde(rename = "binding.lost")]
    BindingLost {
        binding_id: BindingId,
        detail: Option<String>,
    },
    /// Bytes were copied to immutable server-owned storage before publication.
    #[serde(rename = "attachment.added")]
    AttachmentAdded {
        binding_id: BindingId,
        attachment_id: String,
        name: String,
        size: u64,
        caption: Option<String>,
    },
    /// A durable command awaiting its per-thread effect executor. Prompt items
    /// use the effect/turn id before a native binding exists.
    #[serde(rename = "effect.accepted")]
    EffectAccepted {
        id: String,
        payload: serde_json::Value,
        prompt: Option<AcceptedPrompt>,
    },
    #[serde(rename = "effect.completed")]
    EffectCompleted { id: String, failed: bool },
    #[serde(rename = "effects.held")]
    EffectsHeld,
    #[serde(rename = "effects.resumed")]
    EffectsResumed,
    /// The user submitted text and pictures; recorded before native delivery.
    #[serde(rename = "turn.submitted")]
    TurnSubmitted {
        turn_id: TurnId,
        binding_id: BindingId,
        text: String,
        #[serde(default)]
        images: Vec<noli_protocol::ImageAttachment>,
        delivery: PromptDelivery,
        #[serde(default)]
        context_source: Option<String>,
        /// Server-owned provenance of a turn the human did not send.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<noli_ui_api::TurnOrigin>,
    },
    /// A server-owned follow-up, independent of the native agent queue.
    #[serde(rename = "queued.added")]
    QueuedMessageAdded { message: noli_ui_api::QueuedMessage },
    #[serde(rename = "queued.edited")]
    QueuedMessageEdited {
        id: String,
        text: String,
        context_source: Option<String>,
        images: Vec<noli_protocol::ImageAttachment>,
    },
    #[serde(rename = "queued.moved")]
    QueuedMessageMoved { id: String, before_id: Option<String> },
    #[serde(rename = "queued.removed")]
    QueuedMessageRemoved { id: String },
    /// Committed together with the TurnSubmitted that consumes the message.
    #[serde(rename = "queued.started")]
    QueuedMessageStarted { id: String, turn_id: TurnId },
    #[serde(rename = "queued.held")]
    MessageQueueHeld { reason: noli_ui_api::QueueHold },
    #[serde(rename = "queued.resumed")]
    MessageQueueResumed,
    /// Compare-and-swap guard evaluated in the same transaction as mutation.
    #[serde(rename = "queued.revision_checked")]
    MessageQueueRevisionChecked { expected_revision: u64 },
    #[serde(rename = "turn.cancelled")]
    TurnCancelled { turn_id: TurnId },
    /// The agent accepted the turn's text.
    #[serde(rename = "turn.dispatched")]
    TurnDispatched { turn_id: TurnId },
    /// Sending the turn's text failed; it never reached the agent.
    #[serde(rename = "turn.failed")]
    TurnFailed { turn_id: TurnId, error: String },
    /// Noli lost track of the turn (it quit or the process died while it
    /// was being sent or was running).
    #[serde(rename = "turn.outcome_unknown")]
    TurnOutcomeUnknown { turn_id: TurnId },
    #[serde(rename = "forge.approval_projected")]
    ForgeApprovalProjected { input: noli_ui_api::ForgeApprovalInput },
    /// A durable human-only consent question, never forwarded to OMP.
    #[serde(rename = "forge.read_consent_requested")]
    ForgeReadConsentRequested {
        binding_id: BindingId,
        generation: i64,
        request_id: NativeRequestId,
        selection: noli_ui_api::ForgeCiDataSelection,
        class: noli_ui_api::ForgeReadContentClass,
    },
    #[serde(rename = "input.answered")]
    InputAnswered {
        binding_id: BindingId,
        request_id: NativeRequestId,
        /// The answer, for display.
        answer: String,
    },
    /// The process generation that asked has ended. `None` expires every
    /// live request of the binding.
    #[serde(rename = "input.expired")]
    InputExpired {
        binding_id: BindingId,
        generation: Option<i64>,
    },
    #[serde(rename = "attention.raised")]
    AttentionRaised {
        reason: AttentionReason,
        operation_id: Option<OperationId>,
        detail: Option<String>,
    },
    // -- Source control (no thread) -----------------------------------------
    /// Replaces the user's settings.
    #[serde(rename = "settings.changed")]
    SettingsChanged { settings: ServerSettings },
    #[serde(rename = "project.git_reconciled")]
    ProjectGitReconciled {
        project_id: ProjectId,
        is_git: bool,
        default_branch: Option<String>,
    },
    /// The project's repository identity, read from its remote.
    #[serde(rename = "project.repository_set")]
    ProjectRepositorySet {
        project_id: ProjectId,
        repository: Option<RepositoryIdentity>,
    },
    /// A clone into the project's folder started (or was retried). The
    /// first thread is created with `settings` once it finishes.
    #[serde(rename = "project.clone_started")]
    ProjectCloneStarted {
        project_id: ProjectId,
        url: String,
        settings: ThreadSettings,
    },
    #[serde(rename = "project.clone_failed")]
    ProjectCloneFailed {
        project_id: ProjectId,
        error: String,
    },
    #[serde(rename = "project.clone_finished")]
    ProjectCloneFinished {
        project_id: ProjectId,
        is_git: bool,
        default_branch: Option<String>,
    },
    /// Only a project without live threads can be removed: a cancelled
    /// clone, or a project whose folder is gone once its threads are deleted.
    #[serde(rename = "project.removed")]
    ProjectRemoved { project_id: ProjectId },
    // -- Source control (thread) --------------------------------------------
    /// Back to the inbox, settled or not as before.
    #[serde(rename = "thread.unarchived")]
    ThreadUnarchived,
    #[serde(rename = "thread.settled")]
    ThreadSettled { reason: SettleReason },
    /// `by_user`: the user moved it back, and automatic settling waits for
    /// new activity. Otherwise new activity woke it.
    #[serde(rename = "thread.unsettled")]
    ThreadUnsettled { by_user: bool },
    #[serde(rename = "thread.snoozed")]
    ThreadSnoozed { until_ms: i64 },
    #[serde(rename = "thread.unsnoozed")]
    ThreadUnsnoozed,
    #[serde(rename = "thread.auto_settle_set")]
    ThreadAutoSettleSet { enabled: bool },
    #[serde(rename = "change.linked")]
    ChangeLinked {
        forge: ForgeKind,
        host: String,
        repository: String,
        number: u64,
        link: ChangeLinkSource,
        #[serde(default)]
        url: Option<String>,
    },
    #[serde(rename = "change.unlinked")]
    ChangeUnlinked {
        forge: ForgeKind,
        host: String,
        repository: String,
        number: u64,
    },
    #[serde(rename = "attention.cleared")]
    AttentionCleared,
}

impl DecidedEvent {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ProjectAdded { .. } => "project.added",
            Self::ThreadCreated { .. } => "thread.created",
            Self::ThreadCheckoutObserved { .. } => "thread.checkout_observed",
            Self::ChangeBranchRetired { .. } => "change.branch_retired",
            Self::ThreadRenamed { .. } => "thread.renamed",
            Self::ThreadTasksDismissed { .. } => "thread.tasks_dismissed",
            Self::ThreadReviewContextObserved { .. } => "thread.review_context_observed",
            Self::TaskSnapshotObserved { .. } => "task.snapshot_observed",
            Self::ThreadArchived => "thread.archived",
            Self::ThreadDeleted => "thread.deleted",
            Self::ThreadFinishRequested { .. } => "thread.finish_requested",
            Self::ThreadFinishCancelled { .. } => "thread.finish_cancelled",
            Self::ThreadOpenRequested { .. } => "thread.open_requested",
            Self::ThreadOpenResolved { .. } => "thread.open_resolved",
            Self::ThreadRead => "thread.read",
            Self::ThreadSettingsChanged { .. } => "thread.settings_changed",
            Self::ThreadAutoModelSelected { .. } => "thread.auto_model_selected",
            Self::BindingActivated { .. } => "binding.activated",
            Self::AttachmentAdded { .. } => "attachment.added",
            Self::RuntimeStateRelocated { .. } => "runtime.state_relocated",
            Self::NativeProfileImported { .. } => "runtime.profile_imported",
            Self::BindingLost { .. } => "binding.lost",
            Self::EffectAccepted { .. } => "effect.accepted",
            Self::EffectCompleted { .. } => "effect.completed",
            Self::EffectsHeld => "effects.held",
            Self::EffectsResumed => "effects.resumed",
            Self::TurnSubmitted { .. } => "turn.submitted",
            Self::QueuedMessageAdded { .. } => "queued.added",
            Self::QueuedMessageEdited { .. } => "queued.edited",
            Self::QueuedMessageMoved { .. } => "queued.moved",
            Self::QueuedMessageRemoved { .. } => "queued.removed",
            Self::QueuedMessageStarted { .. } => "queued.started",
            Self::MessageQueueHeld { .. } => "queued.held",
            Self::MessageQueueResumed => "queued.resumed",
            Self::MessageQueueRevisionChecked { .. } => "queued.revision_checked",
            Self::TurnCancelled { .. } => "turn.cancelled",
            Self::TurnDispatched { .. } => "turn.dispatched",
            Self::TurnFailed { .. } => "turn.failed",
            Self::TurnOutcomeUnknown { .. } => "turn.outcome_unknown",
            Self::ForgeApprovalProjected { .. } => "forge.approval_projected",
            Self::ForgeReadConsentRequested { .. } => "forge.read_consent_requested",
            Self::InputAnswered { .. } => "input.answered",
            Self::InputExpired { .. } => "input.expired",
            Self::SettingsChanged { .. } => "settings.changed",
            Self::ProjectGitReconciled { .. } => "project.git_reconciled",
            Self::ProjectRepositorySet { .. } => "project.repository_set",
            Self::ProjectCloneStarted { .. } => "project.clone_started",
            Self::ProjectCloneFailed { .. } => "project.clone_failed",
            Self::ProjectCloneFinished { .. } => "project.clone_finished",
            Self::ProjectRemoved { .. } => "project.removed",
            Self::ThreadUnarchived => "thread.unarchived",
            Self::ThreadSettled { .. } => "thread.settled",
            Self::ThreadUnsettled { .. } => "thread.unsettled",
            Self::ThreadSnoozed { .. } => "thread.snoozed",
            Self::ThreadUnsnoozed => "thread.unsnoozed",
            Self::ThreadAutoSettleSet { .. } => "thread.auto_settle_set",
            Self::ChangeLinked { .. } => "change.linked",
            Self::ChangeUnlinked { .. } => "change.unlinked",
            Self::AttentionRaised { .. } => "attention.raised",
            Self::AttentionCleared => "attention.cleared",
        }
    }
}

/// Why a thread needs the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionReason {
    /// An operation was never sent because its target is no longer live.
    OperationAbandoned,
    /// A non-idempotent operation may or may not have run; the user decides.
    OperationOutcomeUnknown,
    /// The thread's session could not be resumed.
    SessionLost,
    /// The agent process failed.
    ProcessFailed,
    /// A turn was running when its process (or Noli) stopped.
    TurnInterrupted,
}

impl AttentionReason {
    /// Default text for the inbox when the event carries no detail.
    pub fn describe(self) -> &'static str {
        match self {
            Self::OperationAbandoned => "An action was not sent because its session had ended.",
            Self::OperationOutcomeUnknown => {
                "Noli stopped while sending; it may or may not have reached the agent."
            }
            Self::SessionLost => "The agent session could not be resumed.",
            Self::ProcessFailed => "The agent process failed.",
            Self::TurnInterrupted => "A turn was running when the agent process stopped.",
        }
    }
}
/// Something the agent did, as reported through an adapter. Its dedupe key
/// is [`AgentEvent::native_id`]: recording the same one twice for a binding
/// has no effect.
#[derive(Debug, Clone, PartialEq)]
pub struct ObservedEvent {
    pub binding_id: BindingId,
    /// The process generation that reported it.
    pub generation: Option<i64>,
    pub event: AgentEvent,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EventBody {
    Decided(DecidedEvent),
    Observed(ObservedEvent),
}

/// An event as committed to the log.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredEvent {
    /// Global position in the log.
    pub seq: i64,
    /// `None` only for project events.
    pub thread_id: Option<ThreadId>,
    /// The command that produced it; `None` for events from the dispatcher,
    /// recovery or the agent.
    pub command_id: Option<CommandId>,
    pub created_ms: i64,
    pub body: EventBody,
}
