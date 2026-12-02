//! Provider adapter contract and the registry of adapters.
//!
//! Family implementations live in `provider/<family>/` and are owned by their
//! stories (#85 Anthropic, #86 OpenAI, #88 Gemini, #98 xAI/Kimi/Meta/Devin/
//! OpenAI-compatible); each registers one adapter in a [`ProviderRegistry`].

pub mod anthropic;
mod duplex;
pub mod kimi;
pub mod openai;
pub mod native_cli;
pub mod openai_compat;
pub mod opencode;
pub mod xai;
pub use duplex::{ClientFrameSink, ClientFrames};

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::BoxStream;
use http::HeaderMap;
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::accounts::AccountRecord;
use crate::auth::{AccessGrant, AuthError};
use crate::canonical::{CanonicalRequest, Effort, ErrorClass, StreamEvent, WireProtocol};
use crate::ids::{AttemptId, RequestId};
use crate::quota::QuotaObservation;
use crate::redact::{HeaderNames, RedactedUrl};

pub mod gemini;

/// An upstream provider family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderFamily {
    /// Anthropic (Claude).
    Anthropic,
    /// OpenAI, including ChatGPT/Codex subscriptions.
    OpenAi,
    /// Google Gemini (API key, AI Studio, Vertex, Gemini CLI, Antigravity).
    Gemini,
    /// xAI (Grok).
    Xai,
    /// Moonshot Kimi.
    Kimi,
    /// Meta.
    Meta,
    /// Devin.
    Devin,
    /// OpenCode Zen pay-as-you-go inference.
    #[serde(rename = "opencode")]
    OpenCode,
    /// OpenCode Go subscription, authenticated with a console key.
    #[serde(rename = "opencode_go")]
    OpenCodeGo,
    /// Cursor CLI subscription.
    Cursor,
    /// Any OpenAI-compatible endpoint (OpenRouter, local servers, …).
    OpenAiCompatible,
}

impl ProviderFamily {
    /// Every family, in declaration order.
    pub const ALL: [ProviderFamily; 11] = [
        ProviderFamily::Anthropic,
        ProviderFamily::OpenAi,
        ProviderFamily::Gemini,
        ProviderFamily::Xai,
        ProviderFamily::Kimi,
        ProviderFamily::Meta,
        ProviderFamily::Devin,
        ProviderFamily::OpenCode,
        ProviderFamily::OpenCodeGo,
        ProviderFamily::Cursor,
        ProviderFamily::OpenAiCompatible,
    ];
}

/// How an account reaches its provider.
///
/// `Debug` hides credentials embedded in a custom base URL.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Channel {
    /// A metered API key. An Anthropic key scoped to an organization names
    /// the workspace each request uses; other keys leave it unset.
    ApiKey {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_id: Option<WorkspaceId>,
    },
    /// A consumer subscription, authenticated with OAuth or a plan-bound key.
    Subscription,
    /// Google Vertex AI. Location is non-secret account metadata.
    Vertex {
        #[serde(default)]
        location: VertexLocation,
    },
    /// The Gemini CLI (Code Assist) backend.
    GeminiCli,
    /// The Antigravity backend.
    Antigravity,
    /// A user-supplied endpoint.
    Custom {
        /// Endpoint root.
        base_url: Url,
    },
}

impl fmt::Debug for Channel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Channel::ApiKey { workspace_id: None } => f.write_str("ApiKey"),
            Channel::ApiKey { workspace_id: Some(workspace) } => f
                .debug_struct("ApiKey")
                .field("workspace_id", workspace)
                .finish(),
            Channel::Subscription => f.write_str("Subscription"),
            Channel::Vertex { location } => f
                .debug_struct("Vertex")
                .field("location", location)
                .finish(),
            Channel::GeminiCli => f.write_str("GeminiCli"),
            Channel::Antigravity => f.write_str("Antigravity"),
            Channel::Custom { base_url } => f
                .debug_struct("Custom")
                .field("base_url", &RedactedUrl(base_url))
                .finish(),
        }
    }
}

/// Validated Google Cloud location, stored with the channel rather than a credential.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct VertexLocation(String);
impl Default for VertexLocation {
    fn default() -> Self {
        Self("global".into())
    }
}
impl VertexLocation {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl TryFrom<String> for VertexLocation {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value == "global"
            || (!value.is_empty()
                && value.len() <= 63
                && value
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && value.as_bytes()[0].is_ascii_lowercase()
                && !value.ends_with('-'))
        {
            Ok(Self(value))
        } else {
            Err("invalid Vertex location")
        }
    }
}
impl From<VertexLocation> for String {
    fn from(value: VertexLocation) -> Self {
        value.0
    }
}

/// An Anthropic workspace ID (`wrkspc_…`), sent as `anthropic-workspace-id`.
/// Non-secret account metadata stored with the channel, like a Vertex location.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct WorkspaceId(String);
impl WorkspaceId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl TryFrom<String> for WorkspaceId {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.strip_prefix("wrkspc_") {
            Some(id) if !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric()) => Ok(Self(value)),
            _ => Err("invalid Anthropic workspace ID"),
        }
    }
}
impl From<WorkspaceId> for String {
    fn from(value: WorkspaceId) -> Self {
        value.0
    }
}

/// The outbound proxy used for one account. Machine-only policy.
///
/// `Debug` hides proxy credentials.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "url", rename_all = "snake_case")]
pub enum ProxySpec {
    /// Connect directly, ignoring environment proxies.
    Direct,
    /// Connect through this proxy (`http`, `https` or `socks5`).
    Url(Url),
}

impl fmt::Debug for ProxySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProxySpec::Direct => f.write_str("Direct"),
            ProxySpec::Url(url) => f.debug_tuple("Url").field(&RedactedUrl(url)).finish(),
        }
    }
}

/// What a model can do on one account.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ModelCapabilities {
    /// Context window in tokens, if known.
    pub context_window: Option<u64>,
    /// Maximum output tokens, if known.
    pub max_output_tokens: Option<u32>,
    /// Function tools.
    pub tools: bool,
    /// Provider/model/channel enforcement of strict function schemas.
    /// Unknown is distinct from known unsupported; never inferred from tools.
    #[serde(default)]
    pub strict_tools: Option<bool>,
    /// Parallel tool calls.
    pub parallel_tools: bool,
    /// Reasoning / thinking.
    pub reasoning: bool,
    /// Accepted effort levels, lowest first; empty when effort is not
    /// configurable.
    pub efforts: Vec<Effort>,
    /// Exact provider-declared effort/budget encoding, never a model-name guess.
    #[serde(default)]
    pub effort_mapping: Option<crate::translate::effort::EffortMapping>,
    /// Accepted generation controls; absent means not yet declared.
    #[serde(default)]
    pub controls: Option<ModelControls>,
    /// Image inputs.
    pub image_in: bool,
    /// File inputs.
    pub file_in: bool,
    /// Audio inputs.
    pub audio_in: bool,
    /// Image outputs.
    pub image_out: bool,
    /// JSON schema outputs.
    pub structured_output: bool,
    /// Explicit prompt caching.
    pub prompt_cache: bool,
    /// Provider-advertised metadata; absent fields are unknown, not unsupported.
    #[serde(default)]
    pub metadata: Option<ModelMetadata>,
}

/// Non-secret provider-advertised metadata, scoped to a model and account.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ModelMetadata {
    pub description: Option<String>,
    pub aliases: Option<Vec<String>>,
    pub variant_of: Option<String>,
    #[schemars(with = "Option<String>")]
    pub default_effort: Option<Effort>,
    pub max_context_window: Option<u64>,
    pub service_tiers: Option<Vec<ModelServiceTier>>,
    pub cyber_programs: Option<Vec<String>>,
    pub prefer_websockets: Option<bool>,
    pub use_responses_lite: Option<bool>,
    pub tool_mode: Option<String>,
    pub visibility: Option<String>,
    pub priority: Option<i64>,
}

/// A service tier the upstream advertises as eligible for this model/account.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ModelServiceTier {
    pub id: String,
    pub name: Option<String>,
    pub description: Option<String>,
}

/// Generation controls accepted by this model on this account's channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ModelControls {
    /// An explicit output-token limit.
    pub max_tokens: bool,
    /// Sampling temperature.
    pub temperature: bool,
    /// Nucleus sampling.
    pub top_p: bool,
    /// Stop sequences.
    pub stop: bool,
    /// Service-tier selection.
    pub service_tier: bool,
}

/// A model reported by an account's model-list endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredModel {
    /// Upstream model id.
    pub id: String,
    /// Provider display name.
    pub display_name: Option<String>,
    /// Capabilities when the provider reports them or the adapter knows
    /// them.
    pub capabilities: Option<ModelCapabilities>,
}

/// What a recognised key prefix means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyPrefixKind {
    /// A metered API key for this provider.
    ApiKey,
    /// A subscription token pasted as a key; the user must sign in instead.
    UseSignIn,
    /// Shared by several providers; a live check decides.
    Ambiguous,
}

/// A secret prefix an adapter recognises (`sk-ant-api`, `AIza`, …), used by
/// key auto-detection (#87).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyPrefix {
    /// Literal prefix, case-sensitive.
    pub prefix: &'static str,
    /// What a key with this prefix is.
    pub kind: KeyPrefixKind,
}

/// Everything an adapter needs to talk to one account outside an attempt
/// (model discovery, key checks).
#[derive(Clone)]
pub struct AccountCtx {
    /// The stored account.
    pub record: AccountRecord,
    /// Current credentials for the account.
    pub access: AccessGrant,
    /// Machine-only outbound proxy.
    pub proxy: Option<ProxySpec>,
    /// Machine-only custom headers sent on every upstream call.
    pub headers: HeaderMap,
}

impl fmt::Debug for AccountCtx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountCtx")
            .field("record", &self.record)
            .field("access", &self.access)
            .field("proxy", &self.proxy)
            .field("headers", &HeaderNames(&self.headers))
            .finish()
    }
}

/// The endpoint operation selected by the executor, never by a client header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamOperation {
    /// Generate a model response.
    Generate,
    /// Count input tokens without generating a response.
    CountTokens,
    /// Compact Responses conversation state.
    ResponsesCompact,
    /// OpenAI-compatible image generation.
    ImageGenerations,
    /// OpenAI-compatible image editing.
    ImageEdits,
}

/// Provider-hosted tools enabled by resolved routing policy, never client headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NativeToolPolicy {
    /// Inject xAI's native X search tool. Disabled unless explicitly selected.
    pub x_search: bool,
}

/// A provider-hosted tool added by policy and recorded before dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeTool {
    XSearch,
}

/// Lifetime of bounded post-response work, independent of normal request-I/O
/// cleanup. Security revocation and expiration remain live without a watcher task.
#[derive(Debug, Clone)]
pub struct PostResponseOwner {
    cancel: CancellationToken,
    security: Option<(CancellationToken, Instant)>,
}
impl PostResponseOwner {
    pub fn new(cancel: CancellationToken) -> Self { Self { cancel, security: None } }
    /// Ingress supplies its runtime lifetime and authenticated caller fences,
    /// never the local request token that normal response cleanup cancels.
    pub fn scoped(runtime: CancellationToken, revoked: CancellationToken, expires: Instant) -> Self {
        Self { cancel: runtime, security: Some((revoked, expires)) }
    }
    pub fn child_token(&self) -> Self {
        Self { cancel: self.cancel.child_token(), security: self.security.clone() }
    }
    pub fn cancel(&self) { self.cancel.cancel(); }
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled() || self.security.as_ref().is_some_and(|(revoked, expires)| revoked.is_cancelled() || Instant::now() >= *expires)
    }
    pub async fn cancelled(&self) {
        if let Some((revoked, expires)) = &self.security {
            tokio::select! {
                _ = self.cancel.cancelled() => {},
                _ = revoked.cancelled() => {},
                _ = tokio::time::sleep_until(*expires) => {},
            }
        } else { self.cancel.cancelled().await; }
    }
    /// Use only a child owner: dropping this guard cancels that owner's work.
    pub fn drop_guard(self) -> tokio_util::sync::DropGuard { self.cancel.drop_guard() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeAuthRejection { Expired, Revoked }

#[derive(Clone)]
struct DispatchCheck(crate::auth::RejectionCheck);
impl fmt::Debug for DispatchCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("DispatchCheck") }
}

/// Shared attempt evidence, recorded before dispatch and retained on failure.
/// Cache facts describe the final semantic request, never compressed wire bytes.
#[derive(Debug, Clone, Default)]
pub struct AttemptProgress(Arc<parking_lot::Mutex<ProgressState>>);
#[derive(Debug, Default)]
struct ProgressState {
    received: Option<Instant>,
    cache_writes: Option<crate::pricing::normalize::CacheWriteApplicability>,
    committed: bool,
    dispatches: u32,
    post_response_owner: Option<PostResponseOwner>,
    /// Headers of a non-2xx response the adapter returned as an error, so the
    /// executor still reads its passive quota (Claude's unified 429 state).
    error_headers: Option<HeaderMap>,
    native_quota: Option<QuotaObservation>,
    dispatch_check: Option<DispatchCheck>,
    native_auth_rejection: Option<NativeAuthRejection>,
}
impl AttemptProgress {
    /// A live, memory-only check; clone it under the lock and invoke outside it.
    pub(crate) fn set_dispatch_check(&self, check: crate::auth::RejectionCheck) {
        self.0.lock().dispatch_check = Some(DispatchCheck(check));
    }
    pub(crate) fn dispatch_allowed(&self) -> bool {
        let check = self.0.lock().dispatch_check.clone();
        check.is_none_or(|check| (check.0)())
    }
    pub(crate) fn set_native_auth_rejection(&self, rejection: NativeAuthRejection) {
        self.0.lock().native_auth_rejection = Some(rejection);
    }
    pub(crate) fn native_auth_rejection(&self) -> Option<NativeAuthRejection> {
        self.0.lock().native_auth_rejection
    }
    pub fn received(&self, bytes: usize) {
        if bytes != 0 { self.0.lock().received = Some(Instant::now()); }
    }
    pub fn last_received(&self) -> Option<Instant> { self.0.lock().received }
    pub fn set_cache_writes(&self, facts: crate::pricing::normalize::CacheWriteApplicability) {
        self.0.lock().cache_writes = Some(facts);
    }
    pub fn cache_writes(&self) -> Option<crate::pricing::normalize::CacheWriteApplicability> {
        self.0.lock().cache_writes
    }
    /// An actual transport dispatch, including adapter-owned identity resends.
    /// Error headers of an earlier exchange never describe this one.
    pub fn dispatched(&self) {
        let mut state = self.0.lock();
        state.dispatches = state.dispatches.saturating_add(1);
        state.error_headers = None;
    }
    pub fn dispatch_count(&self) -> u32 { self.0.lock().dispatches }
    pub fn commit(&self) { self.0.lock().committed = true; }
    pub fn committed(&self) -> bool { self.0.lock().committed }
    /// Binds post-response work to caller/security lifetime, independently of
    /// upstream I/O teardown. The executor cancels this owner on failed attempts.
    pub fn set_post_response_owner(&self, owner: PostResponseOwner) {
        self.0.lock().post_response_owner = Some(owner);
    }
    /// Provider callers without an executor must use their explicit owner.
    pub fn post_response_owner(&self) -> Option<PostResponseOwner> {
        self.0.lock().post_response_owner.clone()
    }
    /// Retains the headers of an HTTP error response returned as a provider
    /// error (the response itself never reaches the executor).
    pub fn set_error_headers(&self, headers: HeaderMap) {
        self.0.lock().error_headers = Some(headers);
    }
    pub fn take_error_headers(&self) -> Option<HeaderMap> {
        self.0.lock().error_headers.take()
    }
    /// Official-client rolling usage, retaining independent buckets within this
    /// attempt under the native parser's fixed window/credit bounds.
    pub fn set_quota(&self, observation: QuotaObservation) {
        if observation.windows.is_empty() && observation.credits.is_empty()
            && observation.retry_after_ms.is_none() && observation.unified.is_none() { return; }
        let mut state = self.0.lock();
        if let Some(previous) = &mut state.native_quota {
            crate::quota::native::accumulate(previous, observation);
        } else {
            state.native_quota = Some(observation);
        }
    }
    pub fn take_quota(&self) -> Option<QuotaObservation> { self.0.lock().native_quota.take() }
}

/// Header/first-event admission and an optional nonstream total bound.
#[derive(Debug, Clone, Copy)]
pub struct AttemptTimeouts {
    pub first_event: Instant,
    pub total: Option<Instant>,
}
impl AttemptTimeouts {
    pub fn first_event_deadline(self) -> Deadline {
        if let Some(total) = self.total && total <= self.first_event {
            Deadline::at(total, crate::canonical::TimeoutPhase::Total)
        } else {
            Deadline::at(self.first_event, crate::canonical::TimeoutPhase::FirstEvent)
        }
    }
    pub fn body_deadline(self) -> Deadline {
        Deadline { at: self.total, phase: crate::canonical::TimeoutPhase::Total }
    }
}

/// A transport guard. Streaming bodies are cancellation-only: the executor
/// owns their semantic-progress timer, rather than imposing a response lifetime.
#[derive(Debug, Clone, Copy)]
pub struct Deadline {
    at: Option<Instant>,
    phase: crate::canonical::TimeoutPhase,
}
impl Deadline {
    pub fn at(at: Instant, phase: crate::canonical::TimeoutPhase) -> Self {
        Self { at: Some(at), phase }
    }
    pub fn expired(self) -> bool { self.at.is_some_and(|at| at <= Instant::now()) }
    pub fn error(self) -> ProviderError { ProviderError::Timeout { phase: self.phase } }
    pub async fn wait(self) {
        match self.at {
            Some(at) => tokio::time::sleep_until(at).await,
            None => std::future::pending().await,
        }
    }
}
impl From<Instant> for Deadline {
    fn from(at: Instant) -> Self { Self::at(at, crate::canonical::TimeoutPhase::Total) }
}

/// One upstream attempt.
///
/// For [`ProviderAdapter::send`], the explicit `access` and `proxy` fields
/// are authoritative: the executor resolves them for this attempt (fresh
/// credentials, policy proxy) and adapters must not fall back to the copies
/// inside `account`.
#[derive(Clone)]
pub struct AttemptCtx {
    /// The owning client request.
    pub request: RequestId,
    /// This attempt (already durably recorded as open).
    pub attempt: AttemptId,
    /// Endpoint operation. Unsupported operations must fail before dispatch.
    pub operation: UpstreamOperation,
    /// The account serving the attempt.
    pub account: AccountCtx,
    /// Credentials for this attempt.
    pub access: AccessGrant,
    /// Model name to send upstream.
    pub upstream_model: String,
    /// Outbound proxy for this attempt.
    pub proxy: Option<ProxySpec>,
    /// Request-scoped headers to forward (session/affinity headers).
    pub extra_headers: HeaderMap,
    /// Phase-specific transport bounds; no total streaming response lifetime.
    pub timeouts: AttemptTimeouts,
    /// Buffered wire activity, never caller-facing delivery or semantic progress.
    pub progress: AttemptProgress,
    /// Caller response mode. Gemini encodes it in the URL, not the JSON body.
    pub stream: bool,
    /// Resolved policy for provider-hosted tool injection.
    pub native_tools: NativeToolPolicy,
    /// Live Responses client steering; only the active WS adapter reads it.
    pub client_frames: Option<ClientFrames>,
    /// Authenticated ingress connection binding; never supplied by request headers.
    pub session: Option<Arc<openai::ws::Session>>,
    /// Authenticated caller identity; never reconstructed from provider headers.
    pub caller: Option<Arc<crate::caller::CallerIdentity>>,
    /// Authenticated producer and operation class for native-client sessions.
    pub native: Option<native_cli::RequestContext>,
    /// Set before an upstream WebSocket input write; ambiguous delivery must
    /// never retry on another connection or account, even without an ingress session.
    pub input_accepted: Arc<std::sync::atomic::AtomicBool>,
}

impl fmt::Debug for AttemptCtx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AttemptCtx")
            .field("request", &self.request)
            .field("attempt", &self.attempt)
            .field("operation", &self.operation)
            .field("account", &self.account)
            .field("access", &self.access)
            .field("upstream_model", &self.upstream_model)
            .field("proxy", &self.proxy)
            .field("extra_headers", &HeaderNames(&self.extra_headers))
            .field("timeouts", &self.timeouts)
            .field("stream", &self.stream)
            .field("native_tools", &self.native_tools)
            .field("client_frames", &self.client_frames)
            .field("session", &self.session)
            .field("input_accepted", &self.input_accepted.load(std::sync::atomic::Ordering::Acquire))
            .finish()
    }
}

/// Edits applied to a passthrough body; everything else stays byte-exact.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PassthroughRewrite {
    /// Replacement for the body's model field.
    pub model: Option<String>,
}

/// What the adapter sends upstream.
// The canonical request is held inline: an attempt builds one body and
// moves it straight into `send`, so boxing would only add an allocation
// (same reasoning as the repo's other boundary enums).
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum UpstreamBody {
    /// The client's body in the adapter's native protocol.
    Passthrough {
        /// Protocol of `bytes`.
        protocol: WireProtocol,
        /// The client's body, verbatim.
        bytes: Bytes,
        /// Edits to apply.
        rewrite: PassthroughRewrite,
    },
    /// A canonical request the adapter emits in its native protocol.
    Canonical(CanonicalRequest),
    /// Dedicated image input, including bounded multipart uploads.
    Images(crate::images::ImageRequest),
}

/// One piece of an upstream response.
#[derive(Debug, Clone)]
pub struct UpstreamChunk {
    /// Exact upstream bytes, forwarded unchanged on passthrough.
    pub raw: Bytes,
    /// Events parsed from `raw`, used for accounting and translation.
    pub events: SmallVec<[StreamEvent; 2]>,
}

/// An upstream response whose body is still streaming.
pub struct UpstreamResponse {
    /// Upstream HTTP status.
    pub status: u16,
    /// Upstream response headers.
    pub headers: HeaderMap,
    /// Body chunks; ends after a terminal event or an error.
    pub body: BoxStream<'static, Result<UpstreamChunk, ProviderError>>,
}

impl fmt::Debug for UpstreamResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpstreamResponse")
            .field("status", &self.status)
            .field("headers", &HeaderNames(&self.headers))
            .finish_non_exhaustive()
    }
}

/// Preserve routing semantics while retaining only closed transport evidence.
pub(crate) fn transport_failure(
    phase: crate::canonical::UpstreamPhase,
    category: crate::canonical::UpstreamTransportCategory,
    websocket_close_code: Option<u16>,
) -> ProviderError {
    let mut diagnostic = crate::canonical::UpstreamDiagnostic::inferred(phase);
    diagnostic.event = Some(if phase == crate::canonical::UpstreamPhase::Decode {
        crate::canonical::UpstreamEvent::InvalidFrame
    } else { crate::canonical::UpstreamEvent::ConnectionClosed });
    diagnostic.transport_category = Some(category);
    diagnostic.websocket_close_code = websocket_close_code;
    ProviderError::Upstream { class: ErrorClass::Transient, status: 502, retry_after_ms: None, diagnostic: Some(diagnostic) }
}

pub(crate) fn reqwest_transport_error(error: reqwest::Error) -> ProviderError {
    use crate::canonical::{UpstreamPhase, UpstreamTransportCategory};
    use std::error::Error as _;
    let mut source = error.source();
    let mut category = if error.is_timeout() { UpstreamTransportCategory::IoTimedOut }
        else { UpstreamTransportCategory::ReadFailure };
    while let Some(cause) = source {
        if cause.is::<rustls::Error>() {
            category = UpstreamTransportCategory::Tls;
            break;
        }
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            category = UpstreamTransportCategory::from_io_kind(io.kind());
            // source() skips the directly wrapped error, including nested IO wrappers.
            source = io.get_ref().map(|inner| inner as &(dyn std::error::Error + 'static));
        } else {
            source = cause.source();
        }
    }
    transport_failure(UpstreamPhase::Transport, category, None)
}

/// An adapter failure. Messages never contain credentials or bodies.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderError {
    /// The upstream answered with an error the adapter classified.
    #[error("upstream returned {status}")]
    Upstream {
        /// Classification.
        class: ErrorClass,
        /// Legacy routing status; diagnostic evidence distinguishes HTTP from inferred or in-band status.
        status: u16,
        /// Suggested wait before retrying.
        retry_after_ms: Option<u64>,
        /// Payload-free diagnostic evidence, when the adapter captured it.
        diagnostic: Option<crate::canonical::UpstreamDiagnostic>,
    },
    /// Connecting, sending or reading failed before a status was known.
    #[error("upstream connection failed: {0}")]
    Transport(String),
    /// The upstream sent something the adapter cannot parse.
    #[error("upstream response could not be decoded: {0}")]
    Decode(String),
    /// The request cannot be expressed in the adapter's protocol.
    #[error("{0} is not supported by this provider")]
    Unsupported(String),
    /// An official native client refused the request body itself. Every
    /// account served through that client refuses the same body.
    #[error("the official client refused this request: {0}")]
    NativeRefusal(String),
    /// A `previous_response_id` continuation lost its connection-local
    /// upstream state; the client must resend its full input.
    #[error("previous_response_id continuation is unavailable: {reason}")]
    StaleChain {
        /// Gateway text only, never upstream content.
        reason: String,
        /// Closed upstream evidence when the upstream ended the chain.
        diagnostic: Option<crate::canonical::UpstreamDiagnostic>,
    },
    /// A local transport phase bound expired.
    #[error("upstream timed out during {phase:?}")]
    Timeout { phase: crate::canonical::TimeoutPhase },
    /// The cancellation token fired.
    #[error("cancelled")]
    Cancelled,
    /// Credentials could not be obtained.
    #[error(transparent)]
    Auth(#[from] AuthError),
}

/// One provider family's upstream implementation.
#[async_trait]
pub trait ProviderAdapter: Send + Sync + 'static {
    /// The family this adapter serves.
    fn family(&self) -> ProviderFamily;

    /// The protocol the adapter speaks upstream for this channel and model.
    fn native_protocol(&self, channel: &Channel, model: &str) -> WireProtocol;

    /// Capabilities of `model` on `account`, when known without a network
    /// call.
    fn capabilities(&self, account: &AccountRecord, model: &str) -> Option<ModelCapabilities>;
    /// Whether this adapter authenticates history in this source wire format.
    /// Registered implementations share the gateway provenance store.
    fn supports_history_projection(&self, _protocol: WireProtocol) -> bool { false }
    /// Shared opaque-history authority for an official-client transport wrapper.
    fn replay_guard(&self) -> Option<Arc<openai::reasoning::ReplayGuard>> { None }
    /// Authenticate source history before projecting destination-incompatible
    /// opaque state. `None` authenticates only and returns the bytes unchanged.
    /// Implementations must leave compatible bytes intact.
    async fn project_history(
        &self,
        _request: &CanonicalRequest,
        _caller: &crate::caller::CallerIdentity,
        _target: Option<&crate::canonical::ReasoningOrigin>,
        _protocol: WireProtocol,
        bytes: Bytes,
    ) -> Result<Bytes, ProviderError> {
        Ok(bytes)
    }

    /// Lists the account's models via the provider's model-list endpoint
    /// (never paid inference), or its built-in catalog (`builtin_models`).
    async fn discover(
        &self,
        account: &AccountCtx,
        cancel: &CancellationToken,
    ) -> Result<Vec<DiscoveredModel>, ProviderError>;

    /// The account's model list when it comes from a built-in catalog rather
    /// than an upstream request: discovery publishes it without credential
    /// access or network, and it is never stale.
    fn builtin_models(&self, _account: &AccountRecord) -> Option<std::sync::Arc<[DiscoveredModel]>> {
        None
    }

    /// Sends one attempt. Returns once response headers arrive; the body
    /// streams afterwards and stops promptly when `cancel` fires.
    async fn send(
        &self,
        ctx: AttemptCtx,
        body: UpstreamBody,
        cancel: CancellationToken,
    ) -> Result<UpstreamResponse, ProviderError>;


    /// Classifies an upstream error response.
    fn classify(&self, status: u16, headers: &HeaderMap, body: &[u8]) -> ErrorClass;

    /// Reads passive quota signals from response headers.
    fn observe_quota(&self, headers: &HeaderMap, now_ms: i64) -> Option<QuotaObservation>;


    /// Key prefixes this family recognises.
    fn key_prefixes(&self) -> &'static [KeyPrefix];
}

/// A second adapter was registered for a family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("an adapter for {0:?} is already registered")]
pub struct DuplicateProvider(pub ProviderFamily);

/// The adapters available in this process, one per family.
#[derive(Default, Clone)]
pub struct ProviderRegistry {
    adapters: BTreeMap<ProviderFamily, Arc<dyn ProviderAdapter>>,
}

impl ProviderRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `adapter` under its [`ProviderAdapter::family`].
    pub fn register(&mut self, adapter: Arc<dyn ProviderAdapter>) -> Result<(), DuplicateProvider> {
        match self.adapters.entry(adapter.family()) {
            Entry::Occupied(entry) => Err(DuplicateProvider(*entry.key())),
            Entry::Vacant(entry) => {
                entry.insert(adapter);
                Ok(())
            }
        }
    }
    /// Replaces a machine-configured adapter for subsequent execution snapshots.
    pub fn replace(&mut self, adapter: Arc<dyn ProviderAdapter>) {
        self.adapters.insert(adapter.family(), adapter);
    }

    /// The adapter for `family`.
    pub fn get(&self, family: ProviderFamily) -> Option<&Arc<dyn ProviderAdapter>> {
        self.adapters.get(&family)
    }

    /// Registered families, in [`ProviderFamily`] order.
    pub fn families(&self) -> impl Iterator<Item = ProviderFamily> + '_ {
        self.adapters.keys().copied()
    }

    /// Registered adapters, in [`ProviderFamily`] order.
    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn ProviderAdapter>> + '_ {
        self.adapters.values()
    }

    /// Number of registered adapters.
    pub fn len(&self) -> usize {
        self.adapters.len()
    }

    /// Whether no adapter is registered.
    pub fn is_empty(&self) -> bool {
        self.adapters.is_empty()
    }
}

impl fmt::Debug for ProviderRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderRegistry")
            .field("families", &self.adapters.keys().collect::<Vec<_>>())
            .finish()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn reqwest_diagnostic_discards_raw_error_url() {
        let raw = reqwest::Client::new().get("fixture-secret https://private.invalid").build().unwrap_err();
        let error = reqwest_transport_error(raw);
        let ProviderError::Upstream { class, status, diagnostic: Some(diagnostic), .. } = error else { panic!("missing safe diagnostic") };
        assert_eq!(class, ErrorClass::Transient);
        assert_eq!(status, 502);
        assert_eq!(diagnostic.transport_category, Some(crate::canonical::UpstreamTransportCategory::ReadFailure));
        let visible = format!("{diagnostic:?} {diagnostic} {}", serde_json::to_string(&diagnostic).unwrap());
        assert!(!visible.contains("fixture-secret"));
        assert!(!visible.contains("private.invalid"));
    }

    #[tokio::test]
    async fn reqwest_diagnostic_preserves_typed_tls_failure() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut hello = [0u8; 2048];
            stream.read(&mut hello).await.unwrap();
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 14\r\n\r\nfixture-secret").await.unwrap();
            stream.shutdown().await.unwrap();
        });
        let client = reqwest::Client::builder().no_proxy().timeout(std::time::Duration::from_secs(5)).build().unwrap();
        let raw = client.get(format!("https://{address}/")).send().await.unwrap_err();
        server.await.unwrap();
        let error = reqwest_transport_error(raw);
        let ProviderError::Upstream { status, diagnostic: Some(diagnostic), .. } = error else { panic!("missing TLS diagnostic") };
        assert_eq!(status, 502);
        assert_eq!(diagnostic.transport_category, Some(crate::canonical::UpstreamTransportCategory::Tls));
        assert!(!format!("{diagnostic:?} {diagnostic}").contains("fixture-secret"));
    }
}
