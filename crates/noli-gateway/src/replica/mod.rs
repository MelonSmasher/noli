//! Signed, durable gateway-domain replication over the host's Mesh transport.
//!
//! The host supplies native sync identity/membership while holding its membership
//! lock. Journal routines execute on GatewayStore's writer connection. Receive
//! receipts and application receipts are separate durable transactions; consumers
//! commit their SQLite effects with `journal::apply_with` for exactly-once apply.
//! Foreign context is a signed observation, not an application dependency.
//! Consumers must remain correct when foreign authors are denied or unavailable;
//! `apply_with` does not wait for their receipts. Own-author receipt continuity
//! protects max-sequence frontiers; policy/usage projections tolerate late apply.
//! A machine whose journal was lost takes its own signed history back from
//! the fleet and signs nothing new until it has (`journal::signing_paused`).
//! A peer's stored receipt follows what it advertises, down as well as up, so
//! members page a lost journal from what it holds now.
//! Usage project metadata (`projects`) is a separate commutative chain that
//! inherits the Usage grant; usage compaction never touches it.
pub mod compaction;
pub mod domains;
pub mod exchange;
pub mod journal;
pub mod ops;
pub mod projects;
pub mod usage;
pub mod serve;

pub use domains::{Authority, Domain, Member};
pub use exchange::Envelope;
pub use ops::{
    DesiredValue, DomainFrontiers, Frontier, OpId, Operation, PolicyConflict, PolicyValue,
    UsageValue,
};

pub type Result<T, E = ReplicaError> = std::result::Result<T, E>;

/// Messages are deliberately generic: do not reveal replicated payloads or keys.
#[derive(Debug, thiserror::Error)]
pub enum ReplicaError {
    #[error("Gateway replication is not authorized.")]
    Unauthorized,
    #[error("Gateway operation signature was rejected.")]
    Signature,
    #[error("Invalid gateway replication operation.")]
    Invalid,
    #[error("Gateway replication page exceeds its limit.")]
    TooLarge,
    #[error("Gateway replication is missing causal predecessors.")]
    MissingContext,
    #[error("Gateway author reused an operation or attempt identity.")]
    Equivocation,
    #[error("This domain needs its registered transactional consumer.")]
    ConsumerRequired,
    #[error("This machine is recovering its gateway history from the fleet; try again shortly.")]
    Recovering,
    #[error("Gateway replica storage failed.")]
    Storage(#[from] rusqlite::Error),
    #[error("Gateway replica encoding failed.")]
    Encoding(#[from] serde_json::Error),
}
