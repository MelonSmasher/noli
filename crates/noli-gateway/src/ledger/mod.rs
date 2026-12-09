//! Request ledger contract and records (plan §4.1, §4.4).
//!
//! SQLite storage and startup recovery are owned by #82; aggregates and
//! retention are owned by #92.

pub mod aggregate;
pub mod claude_responses;
mod record;
mod recovery;
pub mod retention;
pub mod store;
mod usage_identity;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::caller::CallerIdentity;
use crate::canonical::{ErrorClass, UsageReport, WireProtocol};
use crate::ids::{AccountId, AttemptId, MachineId, RequestId};
use crate::provider::{Channel, ProviderFamily};
use crate::router::ReasonCode;
use crate::store::StoreError;

/// Lifecycle of one upstream attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttemptStatus {
    /// Committed before sending; not finished yet.
    Open,
    /// The upstream delivered a complete response.
    Succeeded,
    /// Failed before any byte reached the client; another attempt may follow.
    FailedBeforeDelivery,
    /// Failed after bytes reached the client; the request ends here.
    FailedAfterDelivery,
    /// The client cancelled.
    Cancelled,
    /// The Gateway stopped while the attempt was open.
    Interrupted,
}

/// Lifecycle of one client request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatus {
    /// Accepted and still running.
    Open,
    /// Answered successfully.
    Succeeded,
    /// Ended with an error.
    Failed,
    /// The client cancelled.
    Cancelled,
    /// The Gateway stopped while the request was open.
    Interrupted,
}

/// How an attempt's cost was derived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CostKind {
    /// API-key spend estimated from the price card.
    ApiEstimate,
    /// Subscription usage valued at API prices; never a charge.
    SubscriptionEquiv,
    /// No price or usage available.
    Unknown,
}

/// The price applied to an attempt, fixed at `started_ms` and never
/// recomputed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptCost {
    /// Price card in force (`rc_<sha256>`), if any.
    pub price_card_id: Option<String>,
    /// Known cost in micro-USD, possibly a lower bound when cost_partial is true.
    pub cost_micros: Option<u64>,
    /// The amount is a lower bound because the search count is unknown.
    #[serde(default)]
    pub cost_partial: bool,
    /// How the cost was derived.
    pub kind: CostKind,
}

/// A client request to record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewRequest {
    /// Id minted by the executor.
    pub id: RequestId,
    /// Machine that accepted the request.
    pub origin: MachineId,
    /// Attribution from the caller token.
    pub caller: CallerIdentity,
    /// Subagent hint from request headers (attribution within the caller's
    /// own session only).
    pub subagent_hint: Option<String>,
    /// Origin-local Noli project id.
    pub project_id: Option<String>,
    /// Fleet identity supplied by the explicit project mapping contract, never inferred.
    #[serde(default)]
    pub fleet_project_id: Option<String>,
    /// Client protocol.
    pub client_protocol: WireProtocol,
    /// Model as requested.
    pub requested_model: String,
    /// Model after alias resolution.
    pub resolved_model: Option<String>,
    /// Acceptance time (Unix ms).
    pub created_ms: i64,
}

/// An attempt to record before its upstream send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAttempt {
    /// Id minted by the executor.
    pub id: AttemptId,
    /// Owning request.
    pub request: RequestId,
    /// 1-based attempt number within the request.
    pub n: u32,
    /// Serving account.
    pub account: AccountId,
    /// Provider family.
    pub provider: ProviderFamily,
    /// Account channel.
    pub channel: Channel,
    /// Model sent upstream.
    pub upstream_model: String,
    /// Protocol spoken upstream.
    pub upstream_protocol: WireProtocol,
    /// Why the router chose the account.
    pub route_reason: ReasonCode,
    /// Start time (Unix ms).
    pub started_ms: i64,
    /// Provider-hosted tools newly added by policy, committed before dispatch.
    pub injected_tools: Vec<crate::provider::NativeTool>,
}

/// Safe attempt failure metadata; never stores provider payloads or request text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "cause", rename_all = "snake_case", deny_unknown_fields)]
pub enum AttemptFailure {
    Timeout { phase: crate::canonical::TimeoutPhase },
    Cancelled,
    Interrupted,
    Unauthorized,
    Internal,
    Upstream { diagnostic: crate::canonical::UpstreamDiagnostic },
    /// Credential preparation, never an inference HTTP response.
    Preflight {
        kind: crate::canonical::error::PreflightKind,
        status: Option<u16>,
        retry_after_ms: Option<u64>,
    },
}
impl AttemptFailure {
    pub fn from_error(error: &crate::canonical::GatewayError) -> Option<Self> {
        use crate::canonical::GatewayError;
        match error {
            GatewayError::Preflight { kind, status, retry_after_ms } =>
                Some(Self::Preflight { kind: *kind, status: *status, retry_after_ms: *retry_after_ms }),
            GatewayError::Timeout { phase } => Some(Self::Timeout { phase: *phase }),
            GatewayError::Cancelled => Some(Self::Cancelled),
            GatewayError::Interrupted => Some(Self::Interrupted),
            GatewayError::Unauthorized => Some(Self::Unauthorized),
            GatewayError::Internal => Some(Self::Internal),
            GatewayError::Upstream { diagnostic: Some(diagnostic), .. }
            | GatewayError::StaleChain { diagnostic: Some(diagnostic), .. } => {
                Some(Self::Upstream { diagnostic: *diagnostic })
            }
            _ => None,
        }
    }
    /// Fleet usage carries only evidence every peer's strict codec accepts. The
    /// provider's rejection reason, request id and rejected block path stay in
    /// this machine's ledger.
    pub(crate) fn replicated(self) -> Self {
        match self {
            Self::Upstream { diagnostic } => Self::Upstream {
                diagnostic: crate::canonical::UpstreamDiagnostic { detail: None, request_id: None, thinking_binding: None, ..diagnostic },
            },
            other => other,
        }
    }
}

/// How an attempt ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptOutcome {
    /// Final status (never [`AttemptStatus::Open`]).
    pub status: AttemptStatus,
    /// Upstream HTTP status, when one arrived.
    pub http_status: Option<u16>,
    /// Client-visible terminal cause, independent of actual upstream HTTP status.
    /// Persistence projects this to AttemptFailure, excluding arbitrary strings.
    pub failure: Option<crate::canonical::GatewayError>,
    /// Failure class, for failed attempts.
    pub error_class: Option<ErrorClass>,
    /// Provider-requested wait.
    pub retry_after_ms: Option<u64>,
    /// Upstream response id (joins OMP `responseId`).
    pub upstream_response_id: Option<String>,
    /// Usage counters with quality.
    pub usage: UsageReport,
    /// Output of pricing::normalize::account; preserves omission/applicability provenance.
    pub accounting: crate::pricing::normalize::AccountingReport,
    /// End time (Unix ms).
    pub finished_ms: i64,
}

/// How a request ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestOutcome {
    /// Final status (never [`RequestStatus::Open`]).
    pub status: RequestStatus,
    /// Model that answered, when known.
    pub resolved_model: Option<String>,
    /// First byte delivered to the client (Unix ms).
    pub first_byte_ms: Option<i64>,
    /// End time (Unix ms).
    pub finished_ms: i64,
}

/// What startup recovery finalized.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    /// Open requests marked interrupted.
    pub requests_interrupted: u64,
    /// Open attempts marked interrupted.
    pub attempts_interrupted: u64,
}

/// The durable request/attempt ledger.
#[async_trait]
pub trait Ledger: Send + Sync {
    /// Records a new request.
    async fn begin_request(&self, request: NewRequest) -> Result<RequestId, StoreError>;
    /// Durably records an open attempt; must complete before the upstream
    /// send.
    async fn begin_attempt(&self, attempt: NewAttempt) -> Result<AttemptId, StoreError>;
    /// Notes the first upstream byte (Unix ms); buffered and flushed with
    /// [`Ledger::finish_attempt`].
    fn mark_first_byte(&self, attempt: &AttemptId, at_ms: i64);
    /// Finalizes an attempt.
    async fn finish_attempt(
        &self,
        attempt: &AttemptId,
        outcome: AttemptOutcome,
    ) -> Result<(), StoreError>;
    /// Finalizes a request.
    async fn finish_request(
        &self,
        request: &RequestId,
        outcome: RequestOutcome,
    ) -> Result<(), StoreError>;
    /// At startup, marks every open attempt and request interrupted.
    fn recover(&self, now_ms: i64) -> Result<RecoveryReport, StoreError>;
}

