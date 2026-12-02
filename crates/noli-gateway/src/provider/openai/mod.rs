//! Metered OpenAI API-key Chat, Responses and image adapter.
pub mod chat;
mod discovery;
pub mod errors;
mod images;
pub mod reasoning;
pub mod responses;
pub(crate) mod stream;
pub mod ws;

use crate::accounts::AccountRecord;
use crate::auth::AccessGrant;
use crate::canonical::{Effort, ErrorClass, GatewayError, ReasoningOrigin, WireProtocol};
use crate::provider::*;
use crate::translate::effort::{EffortEncoding, EffortMapping};
use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use http::{HeaderMap, HeaderValue};
use parking_lot::Mutex;
use reqwest::Client;
use serde_json::Value;
use std::sync::Arc;
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use url::Url;

const BODY_LIMIT: usize = 32 * 1024 * 1024;
const ERROR_LIMIT: usize = 64 * 1024;

/// The upstream Responses transport. HTTP clients may consume canonical events
/// from either; WebSocket raw chunks are complete JSON messages, not SSE bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ResponsesTransport {
    #[default]
    Http,
    WebSocket,
}

/// Endpoint overrides are explicit configuration, never request-controlled.
#[derive(Clone)]
pub struct OpenAiEndpoints {
    pub api: Url,
}
impl std::fmt::Debug for OpenAiEndpoints {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiEndpoints")
            .field("api", &crate::redact::RedactedUrl(&self.api))
            .finish()
    }
}
impl OpenAiEndpoints {
    pub fn production() -> Result<Self, ProviderError> {
        Ok(Self {
            api: Url::parse("https://api.openai.com/v1/").map_err(|_| wire_error())?,
        })
    }
}

/// Shared inference/discovery adapter. Production supplies the Gateway store
/// so authenticated opaque history outlives sockets and adapter restarts.
pub struct OpenAiAdapter {
    endpoints: OpenAiEndpoints,
    client: Client,
    websocket_client: Client,
    proxy_clients: Mutex<Vec<(ProxySpec, bool, Client)>>,
    replay: Arc<reasoning::ReplayGuard>,
    sessions: Arc<ws::Sessions>,
    transport: ResponsesTransport,
}
impl std::fmt::Debug for OpenAiAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiAdapter")
            .field("transport", &self.transport)
            .finish_non_exhaustive()
    }
}
impl OpenAiAdapter {
    pub fn new() -> Result<Self, ProviderError> {
        Self::with_endpoints(OpenAiEndpoints::production()?)
    }
    pub fn with_endpoints(endpoints: OpenAiEndpoints) -> Result<Self, ProviderError> {
        for url in [&endpoints.api] {
            if !matches!(url.scheme(), "http" | "https")
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
            {
                return Err(ProviderError::Unsupported("OpenAI endpoint URL".into()));
            }
        }
        Ok(Self {
            endpoints,
            client: build_client(None, false)?,
            websocket_client: build_client(None, true)?,
            proxy_clients: Mutex::new(Vec::new()),
            replay: Arc::new(reasoning::ReplayGuard::default()),
            sessions: Arc::new(ws::Sessions::default()),
            transport: ResponsesTransport::Http,
        })
    }
    pub fn with_responses_transport(mut self, transport: ResponsesTransport) -> Self {
        self.transport = transport;
        self
    }
    /// Enables acknowledged durable fingerprint evidence, never ciphertext or
    /// credentials. Must be installed before admitting inference requests.
    pub fn with_replay_store(mut self, store: Arc<crate::ledger::store::GatewayStore>) -> Self {
        self.replay = Arc::new(reasoning::ReplayGuard::persistent(store));
        self
    }
    /// Resolves raw history before account routing without rewriting its bytes.
    pub async fn reasoning_origin(
        &self,
        request: &crate::canonical::CanonicalRequest,
        caller: &crate::caller::CallerIdentity,
    ) -> Result<Option<ReasoningOrigin>, ProviderError> {
        self.replay.origin(request, caller).await
    }
    fn client(&self, proxy: Option<&ProxySpec>) -> Result<Client, ProviderError> {
        self.transport_client(proxy, false)
    }
    fn transport_client(
        &self,
        proxy: Option<&ProxySpec>,
        websocket: bool,
    ) -> Result<Client, ProviderError> {
        let Some(proxy @ ProxySpec::Url(_)) = proxy else {
            let client = if websocket {
                &self.websocket_client
            } else {
                &self.client
            };
            return Ok(client.clone());
        };
        let mut clients = self.proxy_clients.lock();
        if let Some((_, _, client)) = clients
            .iter()
            .find(|(p, ws, _)| p == proxy && *ws == websocket)
        {
            return Ok(client.clone());
        }
        let client = build_client(Some(proxy), websocket)?;
        // Machine policy can change over time; evict pooled handles, not active streams.
        if clients.len() >= 32 {
            clients.remove(0);
        }
        clients.push((proxy.clone(), websocket, client.clone()));
        Ok(client)
    }
    fn endpoint(&self, channel: &Channel, path: &str) -> Result<Url, ProviderError> {
        let base = match channel {
            Channel::ApiKey { .. } => &self.endpoints.api,
            _ => return Err(ProviderError::Unsupported("OpenAI account channel".into())),
        };
        let mut url = base.clone();
        let root = url.path().trim_end_matches('/');
        url.set_path(&format!("{root}/{path}"));
        Ok(url)
    }
    /// Async only for replay verification, whose evidence lookup reads the
    /// store on the blocking pool; everything else here is in-memory work.
    async fn prepare(
        &self,
        ctx: &AttemptCtx,
        body: UpstreamBody,
    ) -> Result<responses::Prepared, ProviderError> {
        if ctx.account.record.family != ProviderFamily::OpenAi {
            return Err(ProviderError::Unsupported("OpenAI account family".into()));
        }
        if !matches!(ctx.account.record.channel, Channel::ApiKey { .. }) {
            return Err(ProviderError::Unsupported("OpenAI account channel".into()));
        }
        if ctx.upstream_model.starts_with("gpt-image-") || ctx.upstream_model.starts_with("dall-e-")
        {
            return Err(ProviderError::Unsupported(
                "image model on conversation endpoint".into(),
            ));
        }
        if ctx.operation == UpstreamOperation::CountTokens {
            return Err(ProviderError::Upstream { class: ErrorClass::Unsupported, status: 400, retry_after_ms: None, diagnostic: None });
        }
        let origin = ReasoningOrigin {
            family: ProviderFamily::OpenAi,
            account: ctx.account.record.id.clone(),
            upstream_model: ctx.upstream_model.clone(),
        };
        let caller = ctx.caller.as_deref().map(reasoning::caller_fingerprint);
        let session_caller = ctx.session.as_ref().map(|session| session.caller_fingerprint());
        if caller.zip(session_caller).is_some_and(|(caller, session)| caller != session) {
            return Err(ProviderError::Unsupported("reasoning caller/session binding mismatch".into()));
        }
        let binding = reasoning::ReplayBinding { caller: caller.or(session_caller), origin };
        let (bytes, protocol, stream, websocket) = match body {
            UpstreamBody::Images(_) => {
                return Err(ProviderError::Unsupported(
                    "image body on conversation endpoint".into(),
                ));
            }
            UpstreamBody::Passthrough {
                protocol,
                bytes,
                mut rewrite,
            } => {
                let request = crate::protocol::parse_request(protocol, &bytes, None)
                    .map_err(protocol_error)?;
                self.replay.check_request_async(&request, &binding, ctx.session.is_some()).await?;
                let websocket = serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .is_some_and(|v| v["type"] == "response.create");
                let target = if protocol == WireProtocol::OpenAiChat {
                    WireProtocol::OpenAiChat
                } else {
                    WireProtocol::OpenAiResponses
                };
                let caps = self.capabilities(&ctx.account.record, &ctx.upstream_model);
                if let Some(caps) = &caps {
                    crate::translate::matrix::check_model(&request, caps).map_err(protocol_error)?;
                    if let Some(tier) = request.output.service_tier.as_deref() {
                        crate::translate::matrix::check_service_tier(tier, caps, &request.model, target)
                            .map_err(protocol_error)?;
                    }
                }
                rewrite.model = Some(ctx.upstream_model.clone());
                let bytes = if protocol == target
                    || matches!(
                        (protocol, target),
                        (WireProtocol::OpenAiResponses, WireProtocol::CodexResponses)
                            | (WireProtocol::CodexResponses, WireProtocol::OpenAiResponses)
                    ) {
                    crate::translate::passthrough(bytes, &rewrite).map_err(protocol_error)?
                } else {
                    crate::translate::matrix::check_pair(&request, protocol, target)
                        .map_err(protocol_error)?;
                    let mut request = request;
                    crate::translate::strict_tools::translate_defaults(&mut request, protocol, target)
                        .map_err(protocol_error)?;
                    crate::translate::strict_tools::check_translation(&request, &caps.unwrap_or_default())
                        .map_err(protocol_error)?;
                    request.model = ctx.upstream_model.clone();
                    crate::protocol::emit_request(target, &request).map_err(protocol_error)?
                };
                (
                    bytes,
                    target,
                    false,
                    websocket,
                )
            }
            UpstreamBody::Canonical(mut request) => {
                self.replay.check_request_async(&request, &binding, ctx.session.is_some()).await?;
                let target = self.native_protocol(&ctx.account.record.channel, &ctx.upstream_model);
                let caps = self.capabilities(&ctx.account.record, &ctx.upstream_model);
                crate::translate::strict_tools::check_translation(&request, caps.as_ref().unwrap_or(&ModelCapabilities::default()))
                    .map_err(protocol_error)?;
                if let Some(caps) = caps {
                    crate::translate::matrix::check_model(&request, &caps)
                        .map_err(protocol_error)?;
                    if let Some(tier) = request.output.service_tier.as_deref() {
                        crate::translate::matrix::check_service_tier(tier, &caps, &request.model, target)
                            .map_err(protocol_error)?;
                    }
                }
                request.model = ctx.upstream_model.clone();
                let stream = request.stream;
                (
                    crate::protocol::emit_request(target, &request).map_err(protocol_error)?,
                    target,
                    stream,
                    false,
                )
            }
        };
        let stream = request_stream(&bytes, stream) || websocket;
        if ctx.operation == UpstreamOperation::ResponsesCompact
            && (protocol == WireProtocol::OpenAiChat || stream)
        {
            return Err(ProviderError::Unsupported(
                "streaming or Chat Responses compaction".into(),
            ));
        }
        let path = if ctx.operation == UpstreamOperation::ResponsesCompact {
            "responses/compact"
        } else if protocol == WireProtocol::OpenAiChat {
            chat::PATH
        } else {
            responses::PATH
        };
        let websocket = ctx.operation == UpstreamOperation::Generate
            && protocol != WireProtocol::OpenAiChat
            && (websocket || (stream && self.transport == ResponsesTransport::WebSocket));
        ws::validate(self, ctx, &bytes, websocket)?;
        Ok(responses::Prepared {
            bytes,
            protocol,
            stream,
            websocket,
            url: self.endpoint(&ctx.account.record.channel, path)?,
            binding,
        })
    }
}
fn request_stream(bytes: &[u8], fallback: bool) -> bool {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .and_then(|value| value["stream"].as_bool())
        .unwrap_or(fallback)
}

#[async_trait]
impl ProviderAdapter for OpenAiAdapter {
    fn family(&self) -> ProviderFamily {
        ProviderFamily::OpenAi
    }
    fn replay_guard(&self) -> Option<Arc<reasoning::ReplayGuard>> { Some(self.replay.clone()) }
    fn supports_history_projection(&self, protocol: WireProtocol) -> bool {
        matches!(protocol, WireProtocol::OpenAiResponses | WireProtocol::CodexResponses)
    }
    async fn project_history(
        &self,
        request: &crate::canonical::CanonicalRequest,
        caller: &crate::caller::CallerIdentity,
        target: Option<&ReasoningOrigin>,
        protocol: WireProtocol,
        bytes: Bytes,
    ) -> Result<Bytes, ProviderError> {
        if !matches!(protocol, WireProtocol::OpenAiResponses | WireProtocol::CodexResponses) {
            return Ok(bytes);
        }
        self.replay.project(request, caller, target, bytes).await
    }
    fn native_protocol(&self, _channel: &Channel, model: &str) -> WireProtocol {
        if chat::legacy_model(model) {
            WireProtocol::OpenAiChat
        } else {
            WireProtocol::OpenAiResponses
        }
    }
    fn capabilities(&self, account: &AccountRecord, model: &str) -> Option<ModelCapabilities> {
        if account.family != ProviderFamily::OpenAi || !matches!(account.channel, Channel::ApiKey { .. }) {
            return None;
        }
        let mut caps = model_capabilities(model)?;
        set_catalog_profile(
            &mut caps,
            model,
            chat::legacy_model(model),
        );
        Some(caps)
    }
    async fn discover(
        &self,
        account: &AccountCtx,
        cancel: &CancellationToken,
    ) -> Result<Vec<DiscoveredModel>, ProviderError> {
        discovery::discover(self, account, cancel).await
    }
    async fn send(
        &self,
        ctx: AttemptCtx,
        body: UpstreamBody,
        cancel: CancellationToken,
    ) -> Result<UpstreamResponse, ProviderError> {
        if ctx.account.record.family != ProviderFamily::OpenAi
            || !matches!(ctx.account.record.channel, Channel::ApiKey { .. })
        {
            return Err(ProviderError::Unsupported("OpenAI account channel or family".into()));
        }
        if let UpstreamBody::Images(request) = body {
            return images::send(self, ctx, request, cancel).await;
        }
        if matches!(
            ctx.operation,
            UpstreamOperation::ImageGenerations | UpstreamOperation::ImageEdits
        ) {
            return Err(ProviderError::Unsupported("missing image request".into()));
        }
        let prepared = self.prepare(&ctx, body).await?;
        if prepared.websocket {
            ws::send(self, ctx, prepared, cancel).await
        } else {
            responses::send(self, ctx, prepared, cancel).await
        }
    }
    fn classify(&self, status: u16, _: &HeaderMap, body: &[u8]) -> ErrorClass {
        errors::classify(status, body, crate::auth::lifecycle::now_ms())
    }
    fn observe_quota(&self, headers: &HeaderMap, now_ms: i64) -> Option<crate::quota::QuotaObservation> {
        super::openai_compat::observe_quota(headers, now_ms)
    }
    fn key_prefixes(&self) -> &'static [KeyPrefix] {
        &[
            KeyPrefix {
                prefix: "sk-proj-",
                kind: KeyPrefixKind::ApiKey,
            },
            KeyPrefix {
                prefix: "sk-svcacct-",
                kind: KeyPrefixKind::ApiKey,
            },
            KeyPrefix {
                prefix: "sk-",
                kind: KeyPrefixKind::Ambiguous,
            },
        ]
    }
}
fn image_model(model: &str) -> bool {
    model.starts_with("gpt-image-") || matches!(model, "dall-e-2" | "dall-e-3")
}
fn model_capabilities(model: &str) -> Option<ModelCapabilities> {
    if image_model(model) {
        return Some(ModelCapabilities {
            image_out: true,
            image_in: model != "dall-e-3",
            ..Default::default()
        });
    }
    if !(model.starts_with("gpt-")
        || model.starts_with("o1")
        || model.starts_with("o3")
        || model.starts_with("o4")
        || model.starts_with("chatgpt-"))
    {
        return None;
    }
    let reasoning = model.starts_with("gpt-5")
        || model.starts_with("gpt-6")
        || model.starts_with("o1")
        || model.starts_with("o3")
        || model.starts_with("o4");
    Some(ModelCapabilities {
        tools: true,
        // Official structured-output support starts with GPT-4o; older
        // conversation models do not gain strict guarantees merely from tools.
        strict_tools: Some(model.starts_with("gpt-4o")
            || model.starts_with("gpt-4.1")
            || reasoning),
        parallel_tools: true,
        reasoning,
        efforts: if reasoning {
            vec![
                Effort::None,
                Effort::Minimal,
                Effort::Low,
                Effort::Medium,
                Effort::High,
                Effort::Xhigh,
            ]
        } else {
            Vec::new()
        },
        image_in: !model.starts_with("gpt-3.5"),
        image_out: model.starts_with("gpt-4.1")
            || model.starts_with("gpt-5")
            || model.starts_with("gpt-6"),
        file_in: !chat::legacy_model(model),
        structured_output: true,
        prompt_cache: true,
        ..Default::default()
    })
}

fn set_catalog_profile(caps: &mut ModelCapabilities, model: &str, chat: bool) {
    if image_model(model) {
        caps.reasoning = false;
        caps.controls = Some(ModelControls::default());
        caps.effort_mapping = None;
        caps.efforts.clear();
        caps.context_window = None;
        caps.max_output_tokens = None;
        return;
    }
    caps.effort_mapping = caps.reasoning.then(|| EffortMapping {
        levels: caps
            .efforts
            .iter()
            .map(|effort| (*effort, EffortEncoding::Level(*effort)))
            .collect(),
        budget_range: None,
    });
    caps.controls = Some(ModelControls {
        max_tokens: true,
        temperature: true,
        top_p: true,
        stop: chat,
        service_tier: true,
    });
}
fn build_client(proxy: Option<&ProxySpec>, websocket: bool) -> Result<Client, ProviderError> {
    let mut builder = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(30))
        .no_proxy();
    if websocket {
        // RFC6455 upgrade needs HTTP/1.1 at TLS negotiation, not just on the
        // request. An HTTP/2 pooled connection strips Upgrade and yields 405.
        builder = builder.http1_only();
    }
    if let Some(ProxySpec::Url(url)) = proxy {
        builder = builder.proxy(reqwest::Proxy::all(url.as_str()).map_err(transport_error)?);
    }
    builder.build().map_err(transport_error)
}
fn authenticated_headers(
    account: &HeaderMap,
    extra: &HeaderMap,
    access: &AccessGrant,
) -> Result<HeaderMap, ProviderError> {
    let mut headers = account.clone();
    // Configured metered headers are trusted routing inputs. Caller headers
    // remain allowlisted; neither source may replace transport authentication
    // or revive the removed subscription-client identity.
    for name in ["openai-organization", "openai-project", "x-client-request-id"] {
        if let Some(value) = extra.get(name) { headers.insert(name, value.clone()); }
    }
    for name in [
        "authorization", "x-api-key", "api-key", "proxy-authorization", "cookie", "host",
        "content-length", "content-encoding", "transfer-encoding", "connection", "upgrade", "trailer", "te",
        "sec-websocket-key", "sec-websocket-version", "openai-beta", "originator", "version",
        "chatgpt-account-id", "session_id", "conversation_id", "thread-id", "x-codex-beta-features",
        "x-codex-turn-metadata", "x-codex-turn-state", "x-codex-window-id", "x-openai-internal-codex-responses-lite",
        "x-openai-internal-codex-residency", "x-oai-attestation",
    ] { headers.remove(name); }
    let (name, value) = access
        .header
        .to_header()
        .map_err(|_| wire_error())?
        .ok_or_else(wire_error)?;
    headers.insert(name, value);
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    Ok(headers)
}
async fn guarded<T>(
    cancel: &CancellationToken,
    deadline: impl Into<crate::provider::Deadline>,
    future: impl Future<Output = T>,
) -> Result<T, ProviderError> {
    let deadline = deadline.into();
    tokio::select! { biased;
        _ = cancel.cancelled() => Err(ProviderError::Cancelled),
        _ = deadline.wait() => Err(deadline.error()),
        result = future => Ok(result),
    }
}
async fn collect(
    response: reqwest::Response,
    cancel: &CancellationToken,
    deadline: impl Into<crate::provider::Deadline> + Copy,
    limit: usize,
) -> Result<Bytes, ProviderError> {
    let mut stream = response.bytes_stream();
    let mut buffer = BytesMut::new();
    while let Some(chunk) = guarded(cancel, deadline, stream.next()).await? {
        let chunk = chunk.map_err(transport_error)?;
        if buffer.len() + chunk.len() > limit {
            return Err(crate::provider::transport_failure(crate::canonical::UpstreamPhase::Decode, crate::canonical::UpstreamTransportCategory::Capacity, None));
        }
        buffer.extend_from_slice(&chunk);
    }
    Ok(buffer.freeze())
}
fn protocol_error(error: GatewayError) -> ProviderError {
    match error {
        GatewayError::Capability { feature, .. } => ProviderError::Unsupported(feature),
        GatewayError::Upstream {
            class,
            status,
            retry_after_ms,
            diagnostic,
        } => ProviderError::Upstream {
            class,
            status,
            retry_after_ms,
            diagnostic,
        },
        _ => wire_error(),
    }
}
fn wire_error() -> ProviderError {
    errors::termination(crate::canonical::UpstreamPhase::Decode)
}
fn transport_error(error: reqwest::Error) -> ProviderError {
    crate::provider::reqwest_transport_error(error)
}
