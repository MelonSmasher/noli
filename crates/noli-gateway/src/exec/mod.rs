//! Durable execution shared by the listener, internal API and fleet forwarder.
mod attempt;
mod cancel;
mod engine;
mod error;
mod prepare;
mod wire;

pub use engine::{ExecutionSnapshot, ExecutionSource, GatewayExecutor};

use crate::caller::CallerIdentity;
use crate::canonical::{CanonicalRequest, StreamEvent, WireProtocol};
use crate::policy::RoleName;
use crate::provider::ClientFrames;
use crate::redact::HeaderNames;
use crate::router::AffinityKey;
use bytes::Bytes;
use futures::stream::BoxStream;
use http::HeaderMap;
use std::fmt;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Shared first-cause arbitration between ingress cancellation and execution.
#[derive(Debug, Clone, Default)]
pub struct RequestTermination(Arc<parking_lot::Mutex<TerminationState>>);
#[derive(Debug, Default)]
struct TerminationState {
    error: Option<crate::canonical::GatewayError>,
    complete: bool,
    post_response_owner: Option<crate::provider::PostResponseOwner>,
    claude_response: Option<ClaudeResponse>,
    claude_request_id: Option<http::HeaderValue>,
    claude_receipt: Option<ClaudeReceipt>,
    /// The current attempt's upstream response was accepted (2xx headers).
    claude_accepted: bool,
    native_retry_exhausted: bool,
}

/// Authoritative identifiers from a successfully completed Claude attempt.
#[derive(Debug, Clone)]
pub struct ClaudeResponse {
    pub request_id: Option<String>,
    pub message_id: Option<String>,
}

/// Called once per accepted Claude attempt as soon as both its upstream
/// `request-id` and the response message id are known (native stores the
/// request id on the assistant message at receipt, not at completion).
#[derive(Clone)]
pub struct ClaudeReceipt(Arc<dyn Fn(&str, &str) + Send + Sync>);
impl ClaudeReceipt {
    pub fn new(receipt: impl Fn(&str, &str) + Send + Sync + 'static) -> Self { Self(Arc::new(receipt)) }
}
impl fmt::Debug for ClaudeReceipt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ClaudeReceipt") }
}
impl RequestTermination {
    pub fn set(&self, error: crate::canonical::GatewayError) {
        let mut state = self.0.lock();
        if !state.complete && state.error.is_none() {
            state.error = Some(error);
        }
    }
    pub fn error(&self) -> Option<crate::canonical::GatewayError> {
        self.0.lock().error.clone()
    }
    pub fn complete(&self) -> bool {
        let mut state = self.0.lock();
        if state.error.is_some() { return false; }
        state.complete = true;
        true
    }
    pub fn is_complete(&self) -> bool { self.0.lock().complete }
    /// Executor-owned evidence that only native subscription attempts spent
    /// this request's retry budget. Never inferred from caller protocol/body.
    pub fn set_native_retry_exhausted(&self) { self.0.lock().native_retry_exhausted = true; }
    pub fn native_retry_exhausted(&self) -> bool { self.0.lock().native_retry_exhausted }
    /// Trusted ingress binds bounded post-response work to runtime and caller
    /// security, rather than its request-local cleanup token.
    pub fn set_post_response_owner(&self, owner: crate::provider::PostResponseOwner) {
        self.0.lock().post_response_owner = Some(owner);
    }
    pub fn post_response_owner(&self) -> Option<crate::provider::PostResponseOwner> {
        self.0.lock().post_response_owner.clone()
    }
    pub(crate) fn set_claude_response(&self, response: ClaudeResponse) {
        self.0.lock().claude_response = Some(response);
    }
    pub fn claude_response(&self) -> Option<ClaudeResponse> {
        self.0.lock().claude_response.clone()
    }
    pub(crate) fn set_claude_request_id(&self, request_id: Option<http::HeaderValue>) {
        self.0.lock().claude_request_id = request_id;
    }
    /// Executor-owned: whether the current attempt's upstream response was
    /// accepted. Cleared at each attempt start; transport failures, timeouts,
    /// 429/5xx and cancellation before acceptance leave it false.
    pub fn set_claude_accepted(&self, accepted: bool) {
        self.0.lock().claude_accepted = accepted;
    }
    /// A managed reference is spent only by an accepted upstream response.
    pub fn claude_accepted(&self) -> bool {
        self.0.lock().claude_accepted
    }
    /// Actual accepted-attempt header, available before the first response chunk.
    pub fn claude_request_id(&self) -> Option<http::HeaderValue> {
        self.0.lock().claude_request_id.clone()
    }
    pub fn set_claude_receipt(&self, receipt: ClaudeReceipt) {
        self.0.lock().claude_receipt = Some(receipt);
    }
    /// Invoke the receipt outside the state lock.
    pub(crate) fn claude_receipt(&self, request_id: &str, message_id: &str) {
        let receipt = self.0.lock().claude_receipt.clone();
        if let Some(receipt) = receipt { (receipt.0)(request_id, message_id); }
    }
}

/// Independent phase bounds; streaming generation has no total deadline.
#[derive(Debug, Clone, Copy)]
pub struct ExecutionTimeouts {
    pub admission: std::time::Duration,
    pub first_event: std::time::Duration,
    pub stream_idle: std::time::Duration,
    pub delivery: std::time::Duration,
    pub total: std::time::Duration,
}
impl ExecutionTimeouts {
    pub fn uniform(bound: std::time::Duration) -> Self {
        Self { admission: bound, first_event: bound, stream_idle: bound, delivery: bound, total: bound }
    }
}
impl Default for ExecutionTimeouts {
    fn default() -> Self {
        let bound = std::time::Duration::from_secs(300);
        Self { admission: bound, first_event: bound, stream_idle: bound, delivery: bound, total: bound }
    }
}

/// The requested endpoint operation. Non-inference endpoints do not invent a
/// canonical conversation merely to reach the executor.
#[derive(Debug, Clone)]
pub enum ClientOperation {
    /// Chat, Messages, Responses or Gemini generation.
    Generate(CanonicalRequest),
    /// Anthropic's token-counting endpoint.
    CountTokens(CanonicalRequest),
    /// OpenAI Responses context compaction (GW-INV-117).
    ResponsesCompact(CanonicalRequest),
    /// Dedicated image generation or editing; not a synthetic conversation.
    Images(crate::images::ImageRequest),
    /// The caller-visible model catalog, filtered by its token scope.
    ListModels,
}

impl ClientOperation {
    /// The real canonical input, when this operation has one.
    pub fn canonical(&self) -> Option<&CanonicalRequest> {
        match self {
            Self::Generate(request)
            | Self::CountTokens(request)
            | Self::ResponsesCompact(request) => Some(request),
            Self::ListModels | Self::Images(_) => None,
        }
    }
    /// Model-scoped admission applies equally to conversations and image inputs.
    pub fn model(&self) -> Option<&str> {
        match self {
            Self::Images(request) => Some(request.model()),
            _ => self.canonical().map(|request| request.model.as_str()),
        }
    }
    pub fn stream(&self) -> bool {
        match self {
            Self::Images(request) => request.stream(),
            _ => self.canonical().is_some_and(|request| request.stream),
        }
    }
}

/// Framing expected for raw executor output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientTransport {
    /// JSON or SSE, according to the canonical stream flag.
    Http,
    /// Responses WebSocket JSON messages (not SSE frames).
    WebSocket,
    /// In-process canonical events.
    Internal,
}

/// One request as a client sent it.
#[derive(Clone)]
pub struct ClientRequest {
    /// The client's protocol.
    pub protocol: WireProtocol,
    /// The client's body, verbatim, for same-protocol passthrough. Empty for
    /// internal-API requests that only exist in canonical form.
    pub body: Bytes,
    /// The endpoint and its parsed input.
    pub operation: ClientOperation,
    /// Required response framing for raw passthrough chunks.
    pub transport: ClientTransport,
    /// When set, the model comes from this policy role and non-OMP callers
    /// may walk the role's fallbacks.
    pub role: Option<RoleName>,
    /// A route another machine already resolved for this request (fleet
    /// forwarding). Used verbatim, never re-resolved against local policy.
    pub route: Option<crate::policy::RoleRoute>,
    /// Conversation key, already scoped to the caller's session.
    pub affinity: Option<AffinityKey>,
    /// Subagent attribution hint (within the caller's own session).
    pub subagent_hint: Option<String>,
    /// Origin-local Noli project id for attribution.
    pub project_id: Option<String>,
    /// Client headers that may be forwarded upstream (session headers);
    /// credentials are stripped by the listener.
    pub forward_headers: HeaderMap,
    /// Live steering frames; never copied into another attempt after consumption.
    pub client_frames: Option<ClientFrames>,
    /// Authenticated ingress connection state; never derived from request headers.
    pub session: Option<Arc<crate::provider::openai::ws::Session>>,
    /// Authenticated producer and operation class, never reconstructed from
    /// prompt prose or untrusted request headers.
    pub native: Option<crate::provider::native_cli::RequestContext>,
    /// Shared local terminal cause, set before an ingress cancels execution.
    pub termination: RequestTermination,
}
impl fmt::Debug for ClientRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientRequest")
            .field("protocol", &self.protocol)
            .field("body_len", &self.body.len())
            .field("operation", &self.operation)
            .field("transport", &self.transport)
            .field("role", &self.role)
            .field("route", &self.route)
            .field("affinity", &self.affinity)
            .field("subagent_hint", &self.subagent_hint)
            .field("project_id", &self.project_id)
            .field("forward_headers", &HeaderNames(&self.forward_headers))
            .field("client_frames", &self.client_frames)
            .field("session", &self.session)
            .finish()
    }
}

/// Exact native bytes or events the ingress renders in its client protocol.
#[derive(Debug, Clone)]
pub enum ClientChunk {
    Raw(Bytes),
    Event(StreamEvent),
}

/// An error as the first item leaves the listener free to choose native HTTP
/// status. After delivery an error is terminal and no new attempt can start.
/// Dropping this stream cancels its producer, even if no item was ever polled.
pub struct ClientStream {
    pub items: BoxStream<'static, ClientChunk>,
}
impl fmt::Debug for ClientStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientStream").finish_non_exhaustive()
    }
}


pub trait Executor: Send + Sync {
    fn run(
        &self,
        caller: Arc<CallerIdentity>,
        request: ClientRequest,
        cancel: CancellationToken,
    ) -> ClientStream;
}
