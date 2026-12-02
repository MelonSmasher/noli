//! The Gateway's client-facing error taxonomy and upstream error classes.

use serde::{Deserialize, Serialize};

/// What a quota limit applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaScope {
    /// The whole credential is limited.
    Credential,
    /// Only the requested model is limited on this credential.
    Model,
}

/// Classification of an upstream failure; drives cooldowns and failover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "class", rename_all = "snake_case")]
pub enum ErrorClass {
    /// Short-term rate limit.
    RateLimited,
    /// A usage allowance is used up until it resets.
    QuotaExhausted {
        /// What the allowance covers.
        scope: QuotaScope,
        /// When the allowance resets (Unix ms), if the provider said.
        resets_ms: Option<i64>,
    },
    /// The provider is overloaded (Anthropic 529, 503).
    Overloaded,
    /// Network or 5xx failure worth retrying elsewhere.
    Transient,
    /// The credential expired and needs a refresh.
    AuthExpired,
    /// The credential was revoked; the account needs a new sign-in.
    AuthRevoked,
    /// The credential is not allowed to use this resource.
    Forbidden,
    /// The request itself is invalid; never retried.
    InvalidRequest,
    /// The prompt exceeds the model's context.
    ContextTooLong,
    /// The model or endpoint does not exist for this credential.
    NotFound,
    /// The provider does not support the requested feature.
    Unsupported,
}

/// Whether an exhausted pool represents spent usage or temporary admission pressure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolExhaustionReason {
    /// Every eligible candidate is blocked by an actual usage quota.
    QuotaExhausted,
    /// At least one candidate is busy, transiently cooling, or otherwise unavailable.
    BusyOrCooling,
}

/// The local lifecycle phase whose bounded wait expired, not an upstream status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TimeoutPhase {
    Admission,
    FirstEvent,
    StreamIdle,
    Delivery,
    Total,
}

/// Credential preparation failures are not inference responses or caller auth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreflightKind {
    TokenExpired,
    MissingCredential,
    NeedsSignIn,
    AwaitingRefresh,
    Unavailable,
    TokenRejected,
    TokenDeclined,
    TokenAccountHold,
    TokenInvalidScope,
    TokenRateLimited,
    TokenUnavailable,
    TokenInvalidResponse,
    TokenTransport,
}

/// One account that could not take a request, named in the client's error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountBlock {
    /// The account's display label.
    pub account: String,
    pub cause: AccountBlockCause,
}

/// Why an account could not take a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AccountBlockCause {
    /// Its usage allowance is spent until `resets_ms`, when known.
    UsageLimit { resets_ms: Option<i64> },
    /// Its credential must be refreshed or signed in again first.
    Credential,
    /// Its credential is waiting for another machine to refresh it.
    AwaitingRefresh,
    /// It is cooling down after an upstream failure.
    Cooling { until_ms: i64 },
    /// It is at its concurrency limit.
    Busy,
    /// It is turned off in the routing settings.
    TurnedOff,
    /// It cannot serve this request.
    Unsupported { feature: String },
    /// It cannot be used at all.
    Unavailable { reason: String },
}

/// An error the Gateway reports to its client, rendered protocol-natively by
/// the listener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "error", rename_all = "snake_case")]
pub enum GatewayError {
    /// The request needs a feature the chosen model does not have.
    #[error("model `{model}` does not support {feature}")]
    Capability {
        /// The missing feature, human readable.
        feature: String,
        /// The requested model.
        model: String,
    },
    /// An official native client refused the request body itself. Every
    /// account served through that client refuses the same body, so the
    /// pool is not walked for it.
    #[error("the official client refused this request: {reason}")]
    NativeRefusal {
        /// Gateway text naming the refusal and its fixed code.
        reason: String,
    },
    /// No enabled account offers the model.
    #[error("model `{model}` not found")]
    ModelNotFound {
        /// The requested model.
        model: String,
    },
    /// Every eligible account is cooling down, limited or busy.
    #[error("all accounts for `{model}` are limited")]
    PoolExhausted {
        /// Typed provenance; only real usage exhaustion permits model fallback.
        reason: PoolExhaustionReason,
        /// The requested model.
        model: String,
        /// When the earliest account becomes available (Unix ms).
        next_available_ms: Option<i64>,
        /// Why each account offering the model could not take the request,
        /// so the error names the real cause instead of "all accounts" (#366).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        accounts: Vec<AccountBlock>,
    },
    /// The caller token is missing, forged or revoked.
    #[error("unauthorized")]
    Unauthorized,
    /// The request body exceeds the listener limit.
    #[error("request body exceeds {limit} bytes")]
    PayloadTooLarge {
        /// The limit in bytes.
        limit: u64,
    },
    /// Credential acquisition failed before inference dispatch. The status, if
    /// present, belongs to the token endpoint, never to the inference ledger.
    #[error("upstream credential preparation failed ({kind:?})")]
    Preflight {
        kind: PreflightKind,
        status: Option<u16>,
        retry_after_ms: Option<u64>,
    },
    /// The upstream failed and no retry succeeded.
    #[error("upstream error {status}")]
    Upstream {
        /// Classification of the failure.
        class: ErrorClass,
        /// Gateway classification status; diagnostic metadata identifies its source.
        status: u16,
        /// Suggested wait before retrying.
        retry_after_ms: Option<u64>,
        /// Closed, payload-free diagnostic evidence. Absent in legacy errors.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diagnostic: Option<super::UpstreamDiagnostic>,
    },
    /// A `previous_response_id` continuation lost the upstream connection-local
    /// state that held its prior response: the socket closed, expired, was
    /// rebound or replaced, or the upstream evicted the response. Nothing of
    /// the continuation reached the client; it recovers by resending its full
    /// input without `previous_response_id`.
    #[error("previous_response_id continuation is unavailable: {reason}; resend the full input without previous_response_id")]
    StaleChain {
        /// Why the chain ended. Gateway text only, never upstream content.
        reason: String,
        /// Closed upstream evidence when the upstream ended the chain.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diagnostic: Option<super::UpstreamDiagnostic>,
    },
    /// A local lifecycle bound expired. The observed upstream status is unchanged.
    #[error("gateway timed out during {phase:?}")]
    Timeout { phase: TimeoutPhase },
    /// The client cancelled the request.
    #[error("cancelled")]
    Cancelled,
    /// The Gateway stopped while the request was in flight.
    #[error("interrupted")]
    Interrupted,
    /// An internal Gateway failure; details go to logs only.
    #[error("internal gateway error")]
    Internal,
}
