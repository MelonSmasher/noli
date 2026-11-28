//! Caller identity and caller tokens (#83 implements [`TokenRegistry`]).
//!
//! Attribution comes only from the token a caller presents; request headers
//! are affinity hints at most.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::ids::{MachineId, TokenId};
use crate::redact::Redacted;

/// A Noli background component that calls the Gateway.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Component {
    /// Thread title generation.
    ThreadTitle,
    /// Commit message generation.
    CommitMessage,
    /// Another named component.
    Other(String),
}

/// Who is calling.
///
/// Thread, binding and session ids are Noli core ids in their string form,
/// local to [`CallerIdentity::machine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallerKind {
    /// A managed OMP session serving a thread.
    ManagedSession {
        /// Noli thread id.
        thread_id: String,
        /// Noli binding id.
        binding_id: String,
        /// The agent's native session id.
        native_session_id: String,
    },
    /// A Noli background task.
    Background {
        /// Calling component.
        component: Component,
        /// Task id for attribution.
        task_id: String,
    },
    /// A request forwarded by another machine on behalf of its caller.
    Remote {
        /// The forwarding machine.
        peer: MachineId,
        /// The caller on that machine.
        origin: Box<CallerIdentity>,
    },
}

/// Limits attached to a token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenScope {
    /// Requestable models; `None` allows every enabled model.
    pub models: Option<BTreeSet<String>>,
    /// Spending cap in micro-USD; `None` is uncapped.
    pub budget_usd_micros: Option<u64>,
    /// Expiry (Unix ms).
    pub expires_ms: i64,
}

/// The identity bound to a caller token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallerIdentity {
    /// Machine the caller runs on.
    pub machine: MachineId,
    /// Kind of caller.
    pub kind: CallerKind,
    /// Token limits.
    pub scope: TokenScope,
}

/// A freshly minted caller token: the id and the bearer secret, shown once.
///
/// Not serializable; `Debug` hides the secret.
pub struct CallerToken {
    /// Token id, usable for revocation.
    pub id: TokenId,
    /// The bearer secret the caller presents.
    pub secret: Zeroizing<String>,
    /// Expiry (Unix ms).
    pub expires_ms: i64,
}

impl fmt::Debug for CallerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallerToken")
            .field("id", &self.id)
            .field("secret", &Redacted)
            .field("expires_ms", &self.expires_ms)
            .finish()
    }
}

/// Issues and checks caller tokens.
pub trait TokenRegistry: Send + Sync {
    /// Mints a token bound to `identity`.
    fn mint(&self, identity: CallerIdentity) -> CallerToken;
    /// The identity for a presented secret; `None` when unknown, expired or
    /// revoked. Comparison is constant-time.
    fn verify(&self, secret: &str) -> Option<Arc<CallerIdentity>>;
    /// Revokes one token.
    fn revoke(&self, id: &TokenId);
    /// Revokes every token whose identity matches.
    fn revoke_where(&self, matches: &dyn Fn(&CallerIdentity) -> bool);
}
