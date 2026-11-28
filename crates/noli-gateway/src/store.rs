//! The persistence error shared by the gateway stores.

/// A persistence failure. Never contains secret material.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// The referenced row does not exist.
    #[error("not found")]
    NotFound,
    /// Task/thread/project/component detail expired with raw request history.
    #[error(
        "Only machine, account, provider and model breakdowns remain after raw usage retention."
    )]
    UsageDetailExpired,
    /// SQLite or I/O failed.
    #[error("gateway database error: {0}")]
    Database(String),
    /// A stored row could not be decoded.
    #[error("stored record is invalid: {0}")]
    Corrupt(String),
    /// The store's writer has shut down.
    #[error("gateway store is closed")]
    Closed,
}
