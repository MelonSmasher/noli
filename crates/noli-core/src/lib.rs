//! Noli core: the event store, its projections, the journal of committed
//! changes, per-thread command queues, the operation outbox and client
//! command receipts (ARCHITECTURE.md sections 2, 4, 9 and 11).
//!
//! This crate depends on the protocol crates only: never on an adapter and
//! never on Tauri. The runtime sends outbox operations to adapters through
//! [`noli_protocol::Agent`].

mod child_history;
mod context_grants;
mod error;
mod events;
mod forge;
pub mod forge_accounts;
pub mod forge_approvals;
pub mod forge_cache;
pub mod forge_decomposition;
mod forge_identity;
pub mod forge_issue_drafts;
pub mod forge_mutations;
pub mod forge_proxy;
mod ids;
mod journal;
mod message_queue;
mod migrate;
mod outbox;
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod paging_tests;
#[cfg(test)]
mod perf_tests;
mod projection;
mod queue;
#[cfg(test)]
mod read_pool_tests;
mod receipts;
mod runtime_state;
#[cfg(feature = "snapshot-profile")]
pub mod snapshot_profile;
mod store;
pub mod task_admission;
pub mod task_coordination;
pub mod task_dispatcher;
pub mod task_progress;
pub mod task_saga;
pub mod task_schedules;
#[cfg(test)]
mod task_snapshot_tests;
pub mod task_snapshots;
pub mod task_watchers;

pub use error::CoreError;
pub type Result<T, E = CoreError> = std::result::Result<T, E>;
pub use events::{
    AcceptedPrompt, AttentionReason, DecidedEvent, EVENT_VERSION, EventBody, ObservedEvent,
    StoredEvent,
};
pub use forge::{ChangeLinkRecord, CloneSpec, ServerSettings};
pub use forge_identity::{ForgeRemoteBinding, ForgeRemoteDirection};
pub use ids::{BindingId, CommandId, OperationId, ProjectId, ThreadId};
pub use journal::{JournalEntry, JournalFilter};
pub use migrate::{SCHEMA_VERSION, backup_path};
pub use noli_ui_api::Cursor;
pub use outbox::{
    Claim, NewOperation, OperationRecord, OperationState, PendingOperation, RecoveryReport,
};
pub use queue::ThreadQueues;
pub use receipts::{Receipt, ReceiptBegin};
pub use store::{
    BindingRecord, BindingState, Changes, CommandOutcome, Core, EntryRecord, JournalHook,
    LOST_RECEIPT_DETAIL, LiveInput, TimelineChange, WorktreeCleanupCandidate, agent_error_text,
};

// The server shares one core across tasks, which requires both.
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Core>();
};
