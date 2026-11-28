//! Identifiers that cross boundary B.
//!
//! Noli-generated IDs (`TurnId`) are created by the core. Native IDs come from
//! the agent and are opaque: the core stores and compares them but never parses
//! them. A native ID is only unique within its session binding.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

macro_rules! opaque_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

opaque_id!(
    /// Client-generated turn identifier. The core creates it before dispatch so
    /// a prompt can be matched back to its outcome after a crash.
    TurnId
);
opaque_id!(
    /// The agent's own session identifier.
    NativeSessionId
);
opaque_id!(
    /// The agent's identifier for a history entry. Unique within one binding.
    NativeEntryId
);
opaque_id!(
    /// The agent's identifier for a streamed message.
    NativeMessageId
);
opaque_id!(
    /// The agent's identifier for a tool call.
    NativeToolCallId
);
opaque_id!(
    /// The agent's identifier for a pending input request. Only meaningful to
    /// the process generation that issued it.
    NativeRequestId
);
opaque_id!(
    /// A provider identifier, for example `omp`.
    ProviderId
);

/// An opaque handle the adapter returns so the core can resume a session later.
/// The core stores it verbatim and never interprets it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct ResumeHandle(pub serde_json::Value);
