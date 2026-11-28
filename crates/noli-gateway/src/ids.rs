//! Gateway identifiers.
//!
//! Every identifier is a string newtype that serializes transparently, the
//! same pattern as `noli-core`'s `ids.rs`. Gateway-minted identifiers are
//! time-ordered UUIDv7 strings; [`MachineId`] is the machine's existing sync
//! identity and is never minted here.

use serde::{Deserialize, Serialize};

macro_rules! gateway_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Wraps an existing identifier string without validating it.
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            /// The identifier text.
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

macro_rules! generated_id {
    ($(#[$meta:meta])* $name:ident) => {
        gateway_id!($(#[$meta])* $name);

        impl $name {
            /// A fresh, time-ordered identifier (UUIDv7).
            pub fn generate() -> Self {
                Self(uuid::Uuid::now_v7().to_string())
            }
        }
    };
}

generated_id!(
    /// One upstream provider account (a subscription sign-in, API key,
    /// service account or custom endpoint).
    AccountId
);
generated_id!(
    /// One stored routing policy document.
    PolicyId
);
generated_id!(
    /// One client request accepted by the Gateway; it owns one or more attempts.
    RequestId
);
generated_id!(
    /// One upstream attempt made on behalf of a [`RequestId`].
    AttemptId
);
generated_id!(
    /// One interactive sign-in flow.
    LoginId
);
generated_id!(
    /// One minted caller token. The identifier is never the bearer secret.
    TokenId
);
gateway_id!(
    /// A Noli machine, equal to its `NativeSyncIdentity.instance_id`.
    MachineId
);
