//! Noli's own stable identifiers (ARCHITECTURE.md section 4, identity rules).
//!
//! Every entity gets a Noli ID; native IDs from the agent are mapped to them
//! and never used as Noli identity.

use serde::{Deserialize, Serialize};

macro_rules! noli_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            /// A fresh, time-ordered ID (UUID v7).
            pub fn generate() -> Self {
                Self(uuid::Uuid::now_v7().to_string())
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

noli_id!(
    /// A repository Noli works in.
    ProjectId
);
noli_id!(
    /// A durable unit of work.
    ThreadId
);
noli_id!(
    /// One native agent session serving a thread.
    BindingId
);
noli_id!(
    /// One durable side effect in the outbox.
    OperationId
);
noli_id!(
    /// A client-generated command ID. Submitting the same one twice has no
    /// further effect.
    CommandId
);
