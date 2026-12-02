//! Policy-driven account routing, scheduling and durable cooldowns.

mod concurrency;
pub mod cooldown;
mod engine;
mod modes;
pub mod signals;
pub use engine::{Clock, PolicyRouter, SystemClock};
use std::fmt;

use serde::{Deserialize, Serialize};
use tokio::sync::OwnedSemaphorePermit;

use crate::caller::CallerIdentity;
use crate::canonical::{CapabilityNeeds, ErrorClass, PoolExhaustionReason};
use crate::ids::AccountId;
use crate::policy::ScheduleMode;
use crate::provider::Channel;
use crate::quota::QuotaObservation;

/// A conversation key that prefers the same account while it remains eligible.
///
/// Derived from the caller's session plus a client session header,
/// `prompt_cache_key` or a prompt-prefix hash; never shared across callers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AffinityKey(String);

impl AffinityKey {
    /// Wraps an already-scoped key.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The key text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Scope untrusted conversation hints to the authenticated originating session.
    pub fn for_caller(caller: &CallerIdentity, hint: &str) -> Self {
        use sha2::{Digest, Sha256};
        let mut caller = caller;
        while let crate::caller::CallerKind::Remote { origin, .. } = &caller.kind {
            caller = origin;
        }
        let mut digest = Sha256::new();
        for part in [caller.machine.as_str(), hint] {
            digest.update(part.len().to_be_bytes());
            digest.update(part.as_bytes());
        }
        match &caller.kind {
            crate::caller::CallerKind::ManagedSession {
                thread_id,
                binding_id,
                native_session_id,
            } => {
                for part in [thread_id, binding_id, native_session_id] {
                    digest.update(part.len().to_be_bytes());
                    digest.update(part.as_bytes());
                }
            }
            crate::caller::CallerKind::Background { component, task_id } => {
                digest.update(format!("{component:?}").as_bytes());
                digest.update(task_id.as_bytes());
            }
            crate::caller::CallerKind::Remote { .. } => {}
        }
        Self(format!("{:x}", digest.finalize()))
    }
}

/// One routing question.
#[derive(Debug, Clone)]
pub struct RouteRequest<'a> {
    /// Who is asking.
    pub caller: &'a CallerIdentity,
    /// Requested model (before alias resolution).
    pub model: &'a str,
    /// What the request needs.
    pub needs: &'a CapabilityNeeds,
    /// This conversation's affinity key.
    pub affinity: Option<AffinityKey>,
    /// Trusted connection-chain account; eligibility checks still apply.
    pub required_account: Option<&'a AccountId>,
    /// Accounts already tried for this request.
    pub tried: &'a [AccountId],
    /// Retry round, starting at 0.
    pub round: u32,
    /// Current time (Unix ms).
    pub now_ms: i64,
}

/// Why a candidate was chosen; recorded on the attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasonCode {
    /// The conversation is bound to this account.
    AffinityBound,
    /// Chosen by the schedule mode.
    ColdPick(ScheduleMode),
    /// Chosen after another account failed.
    Failover {
        /// The failed account.
        from: AccountId,
        /// Its failure class.
        class: ErrorClass,
    },
    /// The requested model's prefix pins this account.
    PrefixPinned,
    /// A fleet-leased recheck of a usage-limited account; a rejection fails
    /// over to the next candidate before anything reaches the caller.
    QuotaRecheck,
}

/// One account the executor may try, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteCandidate {
    /// Exact selector admitted by the caller's frozen policy and token scope.
    pub requested_model: String,
    /// Account to use.
    pub account: AccountId,
    /// Model name to send upstream.
    pub upstream_model: String,
    /// The account's channel.
    pub channel: Channel,
    /// Why it was chosen.
    pub reason: ReasonCode,
}

/// Why no candidate exists.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RouteError {
    /// Every eligible account is cooling down, limited or busy.
    #[error("all accounts for the model are limited")]
    PoolExhausted {
        /// Distinguishes spent usage quotas from transient admission pressure.
        reason: PoolExhaustionReason,
        /// When the earliest account becomes available (Unix ms).
        next_available_ms: Option<i64>,
    },
    /// Every account that could take the request was already tried, and
    /// none is cooling, limited or busy.
    #[error("every account for the model was tried")]
    AllTried,
    /// Every eligible account is cooling only because its provider is overloaded.
    #[error("all accounts for the model are overloaded")]
    AllOverloaded {
        /// When the earliest overload cooldown expires (Unix ms).
        next_available_ms: Option<i64>,
    },
    /// No enabled account offers the model.
    #[error("model not found")]
    ModelNotFound,
    /// Accounts offer the model, but none has the needed feature.
    #[error("model does not support {feature}")]
    Capability {
        /// The missing feature, human readable.
        feature: String,
    },
}

/// The account has no free concurrency slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("account is at its concurrency limit")]
pub struct Busy;

/// A held concurrency slot; dropping it frees the slot.
#[must_use = "dropping the permit frees the concurrency slot"]
pub struct ConcurrencyPermit {
    account: AccountId,
    slot: Option<OwnedSemaphorePermit>,
    tracked: Option<concurrency::Lease>,
    /// A single leased quota recheck admitted before the provider call.
    quota_recheck: bool,
}

/// Read-only dispatch authorization; never an admission or concurrency lease.
pub(super) struct DispatchPermit {
    account: AccountId,
    quota_recheck: bool,
}

impl ConcurrencyPermit {
    pub(super) fn dispatch_view(&self) -> DispatchPermit {
        DispatchPermit { account: self.account.clone(), quota_recheck: self.quota_recheck }
    }
    /// A permit holding one slot of `account`'s semaphore.
    pub fn limited(account: AccountId, slot: OwnedSemaphorePermit) -> Self {
        Self {
            account,
            slot: Some(slot),
            tracked: None,
            quota_recheck: false,
        }
    }

    /// A permit for an account without a concurrency limit.
    pub fn unlimited(account: AccountId) -> Self {
        Self {
            account,
            slot: None,
            tracked: None,
            quota_recheck: false,
        }
    }

    /// The account the permit belongs to.
    pub fn account(&self) -> &AccountId {
        &self.account
    }

    /// Whether the permit holds a limited slot.
    pub fn is_limited(&self) -> bool {
        self.slot.is_some() || self.tracked.is_some()
    }
}

impl fmt::Debug for ConcurrencyPermit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConcurrencyPermit")
            .field("account", &self.account)
            .field("limited", &self.is_limited())
            .finish()
    }
}

/// How an attempt went, fed back into cooldowns, affinity and latency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttemptResult {
    /// The upstream delivered a response.
    Succeeded,
    /// The upstream failed.
    Failed {
        /// Failure class.
        class: ErrorClass,
        /// Provider-requested wait.
        retry_after_ms: Option<u64>,
    },
    /// A quota failure with explicit funding provenance from the sent account.
    QuotaFailed {
        class: ErrorClass,
        retry_after_ms: Option<u64>,
        funding: crate::quota::QuotaFunding,
    },
    /// A permission failure bound to exactly the credential sent upstream.
    CredentialFailed {
        class: ErrorClass,
        retry_after_ms: Option<u64>,
        generation: crate::auth::refresh::CredentialGeneration,
    },
    /// The client cancelled.
    Cancelled,
}

/// What the executor learned from one attempt.
#[derive(Debug, Clone, PartialEq)]
pub struct AttemptObservation {
    /// The outcome.
    pub result: AttemptResult,
    /// The conversation key the attempt served, for (re)binding.
    pub affinity: Option<AffinityKey>,
    /// Time to first byte, when one arrived.
    pub ttft_ms: Option<u64>,
    /// Total attempt time.
    pub latency_ms: Option<u64>,
    /// Quota signals seen on the response.
    pub quota: Option<QuotaObservation>,
    /// Observation time (Unix ms).
    pub now_ms: i64,
}

/// Chooses accounts for requests.
pub trait Router: Send + Sync {
    /// Supplies the hydrated credential revision registry before planning.
    /// Stateless/custom routers without retained credential effects need not
    /// retain it; PolicyRouter checks both live and restored cooldowns with it.
    fn bind_credentials(&self, _access: std::sync::Arc<dyn crate::auth::AccessProvider>) {}
    /// Ordered candidates for one round.
    fn plan(&self, request: &RouteRequest<'_>) -> Result<Vec<RouteCandidate>, RouteError>;
    /// The account the next `plan` would try first, without dispatching or
    /// consuming scheduling state. Routers whose `plan` spends turns must
    /// override this; the default suits stateless routers.
    fn predict(&self, request: &RouteRequest<'_>) -> Option<RouteCandidate> {
        self.plan(request).ok()?.into_iter().next()
    }
    /// Takes a concurrency slot for `candidate`.
    fn admit(&self, candidate: &RouteCandidate) -> Result<ConcurrencyPermit, Busy>;
    /// Revalidates live eligibility after credential loading, without acquiring
    /// another slot or counting the attempt's own permit as contention.
    fn dispatch_allowed(&self, candidate: &RouteCandidate, permit: &ConcurrencyPermit) -> bool {
        permit.account() == &candidate.account
    }
    /// An owned late authorization check for queued native work. Stateful
    /// routers must re-read the same live eligibility as dispatch_allowed.
    /// The executor keeps the original concurrency permit for its lifetime.
    fn dispatch_check(self: std::sync::Arc<Self>, candidate: RouteCandidate, permit: &ConcurrencyPermit) -> crate::auth::RejectionCheck {
        let admitted = permit.account() == &candidate.account;
        std::sync::Arc::new(move || admitted)
    }
    /// Records an attempt's outcome (cooldowns, affinity bind/rebind,
    /// latency).
    fn observe(&self, candidate: &RouteCandidate, observation: &AttemptObservation);
    /// Why `account` cannot take `upstream_model` for a request with `needs`
    /// now, for an exhausted pool's error text. Never consulted for scheduling.
    fn blocked(&self, _account: &AccountId, _upstream_model: &str, _needs: &crate::canonical::CapabilityNeeds, _now_ms: i64)
        -> Option<crate::canonical::AccountBlockCause>
    {
        None
    }
}
