//! Operations: durable side effects (ARCHITECTURE.md section 2).
//!
//! An operation is written as `pending` in the same transaction as the command
//! that wants it. The dispatcher commits `dispatch_started` before it calls the
//! adapter, and commits the outcome together with any events it produced.
//! After a crash, [`crate::Core::recover`] decides what each unfinished
//! operation becomes; non-idempotent work is never sent twice.

use noli_protocol::{AgentError, Operation, TurnId};

use crate::ids::{BindingId, OperationId, ThreadId};
use crate::store::Changes;

/// An operation for the command transaction to record.
#[derive(Debug, Clone, PartialEq)]
pub struct NewOperation {
    pub id: OperationId,
    pub binding_id: BindingId,
    /// The process generation the operation targets, when it needs a specific
    /// one (for example, answering an input request).
    pub process_generation: Option<i64>,
    /// The turn the operation sends, if any.
    pub turn_id: Option<TurnId>,
    pub operation: Operation,
}

impl NewOperation {
    pub fn new(binding_id: BindingId, operation: Operation) -> Self {
        Self {
            id: OperationId::generate(),
            binding_id,
            process_generation: None,
            turn_id: None,
            operation,
        }
    }
}

/// An operation ready to be sent.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingOperation {
    pub id: OperationId,
    pub thread_id: ThreadId,
    pub binding_id: BindingId,
    pub process_generation: Option<i64>,
    pub turn_id: Option<TurnId>,
    pub operation: Operation,
    /// Fixed when the operation is recorded, from `Operation::is_idempotent`.
    pub idempotent: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationState {
    Pending,
    DispatchStarted,
    Succeeded,
    Failed,
    Abandoned,
    OutcomeUnknown,
}

impl OperationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::DispatchStarted => "dispatch_started",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Abandoned => "abandoned",
            Self::OutcomeUnknown => "outcome_unknown",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "pending" => Self::Pending,
            "dispatch_started" => Self::DispatchStarted,
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            "abandoned" => Self::Abandoned,
            "outcome_unknown" => Self::OutcomeUnknown,
            _ => return None,
        })
    }
}

/// An operation and where it got to.
#[derive(Debug, Clone, PartialEq)]
pub struct OperationRecord {
    pub operation: PendingOperation,
    pub state: OperationState,
    /// Set when `state` is `Failed`.
    pub error: Option<AgentError>,
}

/// Result of [`crate::Core::mark_dispatch_started`].
#[derive(Debug, Clone, PartialEq)]
pub enum Claim {
    /// `dispatch_started` is committed; the caller must now send it and then
    /// call [`crate::Core::complete`].
    Started(PendingOperation),
    /// Its binding or process generation is no longer live. The operation is
    /// `abandoned`, never sent, and the thread flagged for the user.
    Abandoned(Changes),
}

/// Result of [`crate::Core::recover`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecoveryReport {
    /// Ready to dispatch: never-sent work, and idempotent work that may have run.
    pub dispatchable: Vec<OperationId>,
    /// Never sent because the target is no longer live.
    pub abandoned: Vec<OperationId>,
    /// Non-idempotent work that may have run. Never re-sent automatically.
    pub outcome_unknown: Vec<OperationId>,
    /// What recovery changed, to publish.
    pub changes: Changes,
}
