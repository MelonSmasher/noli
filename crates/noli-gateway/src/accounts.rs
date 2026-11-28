//! Stored upstream accounts (#82 implements [`AccountStore`]).

use serde::{Deserialize, Serialize};

use crate::auth::SecretRef;
use crate::ids::{AccountId, MachineId};
use crate::provider::{Channel, ProviderFamily};
use crate::store::StoreError;

/// Where an account's credential is available.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretSyncScope {
    /// Sealed to every authorized sync member (the default).
    Fleet,
    /// Kept on the origin machine only.
    ThisMachine,
}

/// Whether an account can serve requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AccountState {
    /// Usable.
    Ready,
    /// The user must sign in again.
    NeedsSignIn {
        /// Human-readable reason.
        reason: String,
    },
    /// Turned off.
    Disabled,
    /// A persistent problem; `code` is a stable machine-readable id.
    Error {
        /// Stable error code.
        code: String,
    },
}

/// One account row. Holds a [`SecretRef`], never the credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRecord {
    /// Account id.
    pub id: AccountId,
    /// Provider family.
    pub family: ProviderFamily,
    /// How the account reaches the provider.
    pub channel: Channel,
    /// User-facing label.
    pub label: String,
    /// Subscription plan name, when known.
    pub plan: Option<String>,
    /// Vault key of the credential.
    pub secret: SecretRef,
    /// Serving state.
    pub state: AccountState,
    /// Machine where the account was added.
    pub origin: MachineId,
    /// Credential sync scope.
    pub sync: SecretSyncScope,
    /// Creation time (Unix ms).
    pub created_ms: i64,
    /// Last update time (Unix ms).
    pub updated_ms: i64,
}

/// Normalizes a bounded, email-shaped reporting identity, never a credential.
/// Only printable ASCII mailbox addresses are accepted; surrounding ASCII
/// whitespace and ASCII case do not distinguish the same provider identity.
pub fn normalize_account_email(value: &str) -> Option<String> {
    let value = value.trim_matches(|c: char| c.is_ascii_whitespace());
    if value.len() > 254 || !value.is_ascii() {
        return None;
    }
    let (local, domain) = value.split_once('@')?;
    if local.is_empty() || local.len() > 64 || domain.is_empty()
        || local.starts_with('.') || local.ends_with('.')
        || local.contains("..") || domain.contains("..")
        || !local.bytes().all(|b| b.is_ascii_alphanumeric() || b".!#$%&'*+-/=?^_`{|}~".contains(&b))
        || !domain.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        || !domain.as_bytes().first()?.is_ascii_alphanumeric()
        || !domain.as_bytes().last()?.is_ascii_alphanumeric()
    {
        return None;
    }
    Some(value.to_ascii_lowercase())
}

/// Account persistence. Implementations serve reads from memory and persist
/// writes before returning.
pub trait AccountStore: Send + Sync {
    /// Every account, in creation order.
    fn list(&self) -> Vec<AccountRecord>;
    /// One account.
    fn get(&self, id: &AccountId) -> Option<AccountRecord>;
    /// Inserts or replaces `record`.
    fn upsert(&self, record: AccountRecord) -> Result<(), StoreError>;
    /// Atomically saves OAuth-authenticated reporting metadata with the account.
    /// A missing/invalid email preserves an existing identity. Display labels
    /// never establish a new identity, and removal retains reporting metadata.
    fn upsert_with_identity(
        &self,
        record: AccountRecord,
        email: Option<String>,
    ) -> Result<(), StoreError>;
    /// Evaluates `predicate` at the executing writer immediately before the
    /// mutation. False leaves both durable and cached state unchanged. The
    /// predicate must be nonblocking: no I/O, await, or nested store operation.
    /// True includes an accepted no-op when the existing row already matches.
    fn upsert_if(
        &self,
        record: AccountRecord,
        predicate: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<bool, StoreError>;
    /// Narrow account/policy revision signal; no polling or vault reads at rest.
    fn subscribe_account_revision(&self) -> tokio::sync::watch::Receiver<u64>;
    /// Removes an account; removing a missing one succeeds.
    fn remove(&self, id: &AccountId) -> Result<(), StoreError>;
}
