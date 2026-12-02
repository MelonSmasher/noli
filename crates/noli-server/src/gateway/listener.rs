//! Private loopback client surfaces. Every accepted operation calls Executor only.

use std::convert::Infallible;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{
    FromRequestParts, Request, State, WebSocketUpgrade,
    ws::{Message, WebSocket},
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use futures::{SinkExt, StreamExt, stream};
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use noli_gateway::canonical::{ErrorClass, GatewayError, StreamEvent, TimeoutPhase, WireProtocol};
use noli_gateway::exec::{
    ClientChunk, ClientOperation, ClientRequest, ClientStream, ClientTransport,
};
use noli_gateway::protocol::{self, ResponseAssembler, StreamEncoder, StreamTransport};
use serde_json::json;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use super::internal::{DispatchError, ExecutorSlot, dispatch, status_error};
use super::tokens::{Caller, CallerTokens, now_ms};

pub const BODY_LIMIT: usize = 32 * 1024 * 1024;

/// Address construction rejects non-loopback, including unspecified addresses.
/// Production uses only the default 127.0.0.1 ephemeral port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopbackBind(SocketAddr);

impl Default for LoopbackBind {
    fn default() -> Self {
        Self(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
    }
}

impl TryFrom<SocketAddr> for LoopbackBind {
    type Error = std::io::Error;
    fn try_from(addr: SocketAddr) -> Result<Self, Self::Error> {
        if !addr.ip().is_loopback() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "gateway bind must be loopback",
            ));
        }
        Ok(Self(addr))
    }
}

#[derive(Debug, Clone)]
pub struct ListenerConfig {
    pub bind: LoopbackBind,
    /// Bounds request reception, admission and individual delivery stalls;
    /// streaming generation inactivity is owned by the executor.
    pub request_timeout: Duration,
}

impl Default for ListenerConfig {
    fn default() -> Self {
        Self {
            bind: LoopbackBind::default(),
            request_timeout: Duration::from_secs(300),
        }
    }
}

#[derive(Clone)]
struct ListenerState {
    tokens: Arc<CallerTokens>,
    executor: ExecutorSlot,
    cancel: CancellationToken,
    timeout: Duration,
}

/// Owns the private socket. Its address is for the managed bridge, never UI RPC.
pub struct GatewayListener {
    addr: SocketAddr,
    cancel: CancellationToken,
    task: JoinHandle<std::io::Result<()>>,
}

impl fmt::Debug for GatewayListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GatewayListener")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl GatewayListener {
    pub fn start(
        config: ListenerConfig,
        tokens: Arc<CallerTokens>,
        executor: ExecutorSlot,
        runtime_cancel: CancellationToken,
    ) -> std::io::Result<Self> {
        let socket = std::net::TcpListener::bind(config.bind.0)?;
        socket.set_nonblocking(true)?;
        let addr = socket.local_addr()?;
        let socket = tokio::net::TcpListener::from_std(socket)?;
        let cancel = runtime_cancel.child_token();
        let state = ListenerState {
            tokens,
            executor,
            cancel: cancel.clone(),
            timeout: config.request_timeout,
        };
        let router = Router::new().fallback(any(handle)).with_state(state);
        let shutdown = cancel.clone();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => break,
                    _ = connections.join_next(), if !connections.is_empty() => {},
                    accepted = accept(&socket) => {
                        let Some(socket) = accepted? else { continue };
                        let router = router.clone();
                        let shutdown = shutdown.clone();
                        connections.spawn(async move {
                            let mut builder = hyper::server::conn::http1::Builder::new();
                            builder.timer(TokioTimer::new()).header_read_timeout(config.request_timeout);
                            let connection = builder.serve_connection(
                                TokioIo::new(socket), TowerToHyperService::new(router),
                            ).with_upgrades();
                            tokio::pin!(connection);
                            tokio::select! {
                                _ = &mut connection => {},
                                _ = shutdown.cancelled() => {
                                    connection.as_mut().graceful_shutdown();
                                    let _ = tokio::time::timeout(Duration::from_secs(1), connection).await;
                                }
                            }
                        });
                    }
                }
            }
            while connections.join_next().await.is_some() {}
            Ok(())
        });
        Ok(Self { addr, cancel, task })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub async fn shutdown(mut self) {
        self.cancel.cancel();
        if tokio::time::timeout(Duration::from_secs(1), &mut self.task)
            .await
            .is_err()
        {
            self.task.abort();
        }
    }
}

impl Drop for GatewayListener {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Accepts one connection to serve. Streamed responses are runs of small
/// writes (SSE deltas, tool-call frames); with Nagle's algorithm each one can
/// wait for the client's delayed ACK, so every accepted socket disables it.
/// A socket that cannot be configured has already lost its peer (macOS
/// rejects the option after a reset) and is dropped rather than served.
/// Cancel-safe: nothing awaits after `TcpListener::accept`.
async fn accept(
    listener: &tokio::net::TcpListener,
) -> std::io::Result<Option<tokio::net::TcpStream>> {
    let (socket, _) = listener.accept().await?;
    match socket.set_nodelay(true) {
        Ok(()) => Ok(Some(socket)),
        Err(error) => {
            tracing::debug!(%error, "Gateway connection closed before TCP_NODELAY");
            Ok(None)
        }
    }
}

#[derive(Clone, Copy)]
enum Endpoint {
    Generate,
    CountTokens,
    Compact,
    Images(noli_gateway::images::ImageOperation),
    Models,
    WebSocket,
}

struct Route {
    protocol: WireProtocol,
    endpoint: Endpoint,
    model: Option<String>,
    stream: Option<bool>,
}

fn route(method: &Method, path: &str) -> Result<Route, (WireProtocol, StatusCode)> {
    use WireProtocol::*;
    let protocol = if path.starts_with("/v1beta/") {
        GeminiGenerate
    } else if path.starts_with("/v1/messages") {
        AnthropicMessages
    } else if path.starts_with("/v1/responses") || path.starts_with("/v1/images/") {
        OpenAiResponses
    } else if path.starts_with("/codex/responses") {
        CodexResponses
    } else {
        OpenAiChat
    };
    let (expected, endpoint, model, stream) = match path {
        "/v1/chat/completions" | "/v1/messages" => (Method::POST, Endpoint::Generate, None, None),
        "/v1/images/generations" => (
            Method::POST,
            Endpoint::Images(noli_gateway::images::ImageOperation::Generations),
            None,
            None,
        ),
        "/v1/images/edits" => (
            Method::POST,
            Endpoint::Images(noli_gateway::images::ImageOperation::Edits),
            None,
            None,
        ),
        "/v1/responses" | "/codex/responses" if method == Method::GET => {
            (Method::GET, Endpoint::WebSocket, None, Some(true))
        }
        "/v1/responses" | "/codex/responses" => (Method::POST, Endpoint::Generate, None, None),
        "/v1/responses/compact" | "/codex/responses/compact" => {
            (Method::POST, Endpoint::Compact, None, Some(false))
        }
        "/v1/messages/count_tokens" => (Method::POST, Endpoint::CountTokens, None, Some(false)),
        "/v1/models" | "/v1beta/models" => (Method::GET, Endpoint::Models, None, Some(false)),
        _ => {
            let Some((model, action)) = path
                .strip_prefix("/v1beta/models/")
                .and_then(|part| part.rsplit_once(':'))
            else {
                return Err((protocol, StatusCode::NOT_FOUND));
            };
            if model.is_empty() || !matches!(action, "generateContent" | "streamGenerateContent") {
                return Err((protocol, StatusCode::NOT_FOUND));
            }
            let model = percent_encoding::percent_decode_str(model)
                .decode_utf8()
                .map_err(|_| (protocol, StatusCode::BAD_REQUEST))?
                .into_owned();
            (
                Method::POST,
                Endpoint::Generate,
                Some(model),
                Some(action == "streamGenerateContent"),
            )
        }
    };
    if method != expected {
        return Err((protocol, StatusCode::METHOD_NOT_ALLOWED));
    }
    Ok(Route {
        protocol,
        endpoint,
        model,
        stream,
    })
}

fn authenticate(headers: &HeaderMap, tokens: &CallerTokens) -> Option<Arc<Caller>> {
    let mut selected = None;
    for name in [
        header::AUTHORIZATION.as_str(),
        "x-api-key",
        "x-goog-api-key",
    ] {
        for value in headers.get_all(name) {
            // Ambiguous multiple credentials never fall back to a different one.
            if selected.is_some() {
                return None;
            }
            let value = value.to_str().ok()?;
            let secret = if name == header::AUTHORIZATION.as_str() {
                let (scheme, secret) = value.split_once(' ')?;
                if !scheme.eq_ignore_ascii_case("Bearer") {
                    return None;
                }
                secret
            } else {
                value
            };
            selected = Some(tokens.authenticate(secret)?);
        }
    }
    selected
}

async fn handle(State(state): State<ListenerState>, request: Request) -> Response {
    let route = match route(request.method(), request.uri().path()) {
        Ok(route) => route,
        Err((protocol, status)) => {
            return native_error(protocol, status.as_u16(), "endpoint not available", None);
        }
    };
    let Some(caller) = authenticate(request.headers(), &state.tokens) else {
        return gateway_error(route.protocol, &GatewayError::Unauthorized);
    };
    if let Err(error) = caller.check(None) {
        return dispatch_error(route.protocol, &error.into());
    }
    if matches!(route.endpoint, Endpoint::WebSocket) {
        return upgrade(state, caller, request).await;
    }
    let started = tokio::time::Instant::now();
    let expires = Duration::from_millis(
        caller
            .identity
            .scope
            .expires_ms
            .saturating_sub(now_ms())
            .max(0) as u64,
    );
    let deadline = started + state.timeout.min(expires);
    let (parts, body) = request.into_parts();
    if let Some(length) = parts.headers.get(header::CONTENT_LENGTH) {
        match length
            .to_str()
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
        {
            Some(length) if length > BODY_LIMIT as u64 => return too_large(route.protocol),
            None => return native_error(route.protocol, 400, "invalid content length", None),
            _ => {}
        }
    }
    let revoked = caller.cancellation();
    let body = tokio::select! {
        _ = state.cancel.cancelled() => return gateway_error(route.protocol, &GatewayError::Interrupted),
        _ = revoked.cancelled() => return gateway_error(route.protocol, &GatewayError::Unauthorized),
        _ = tokio::time::sleep_until(deadline) => return if caller.identity.scope.expires_ms <= now_ms() {
            gateway_error(route.protocol, &GatewayError::Unauthorized)
        } else { native_error(route.protocol, 408, "request timed out", None) },
        body = to_bytes(body, BODY_LIMIT) => match body {
            Ok(body) => body,
            Err(error) => {
                use std::error::Error;
                if error.source().is_some_and(|source| source.is::<http_body_util::LengthLimitError>()) {
                    return too_large(route.protocol);
                }
                return native_error(route.protocol, 400, "invalid request body", None);
            }
        }
    };
    let (request, hook) =
        match client_request(&route, body, &parts.headers, &caller, ClientTransport::Http).await {
            Ok(request) => request,
            Err(error) => return gateway_error(route.protocol, &error),
        };
    let termination = request.termination.clone();
    let streaming = request.operation.stream();
    let claude = hook.map(|hook| (caller.clone(), hook));
    match dispatch(
        &state.executor,
        caller,
        request,
        state.cancel.child_token(),
        state.timeout,
        None,
    ) {
        Ok(response) => http_response(route.protocol, streaming, response, termination, claude).await,
        Err(error) => dispatch_error(route.protocol, &error),
    }
}

/// The managed request reference and terminal-error replay key.
struct ClaudeHook {
    observer: ClaudeObserver,
    /// Producer and stripped-body digest that a terminal failure marks exhausted.
    exhaust: Option<(String, [u8; 32])>,
}

async fn client_request(
    route: &Route,
    body: Bytes,
    headers: &HeaderMap,
    caller: &Arc<Caller>,
    transport: ClientTransport,
) -> Result<(ClientRequest, Option<ClaudeHook>), GatewayError> {
    let managed_native = matches!(route.protocol, WireProtocol::AnthropicMessages | WireProtocol::OpenAiResponses | WireProtocol::CodexResponses)
        && matches!(&caller.identity.kind, noli_gateway::caller::CallerKind::ManagedSession { .. })
        && matches!(route.endpoint, Endpoint::Generate | Endpoint::CountTokens);
    // OMP's authenticated producer tag is bound to its original session header.
    let inbound_session = if managed_native {
        let one = |name: &'static str| -> Result<Option<&str>, GatewayError> {
            let mut values = headers.get_all(name).iter();
            let first = values.next().map(|value| value.to_str().map_err(|_| GatewayError::Unauthorized)).transpose()?;
            if values.next().is_some() { return Err(GatewayError::Unauthorized); }
            Ok(first)
        };
        let private = one("x-noli-producer-session-id")?;
        // Stock OMP's Codex serializer exposes the actual dispatch session in
        // turn metadata. Its separate session_id header is cache affinity and
        // may name the parent of a side turn: it is never admission evidence.
        let codex = if route.protocol == WireProtocol::CodexResponses {
            #[derive(serde::Deserialize)]
            struct TurnMetadata<'a> { #[serde(borrow)] session_id: &'a str }
            one("x-codex-turn-metadata")?.map(|value| serde_json::from_str::<TurnMetadata<'_>>(value)
                .map(|metadata| metadata.session_id).map_err(|_| GatewayError::Unauthorized)).transpose()?
        } else { None };
        if private.zip(codex).is_some_and(|(private, codex)| private != codex) { return Err(GatewayError::Unauthorized); }
        private.or(codex).map(str::to_owned)
    } else { None };
    let termination = noli_gateway::exec::RequestTermination::default();
    let observer_termination = termination.clone();
    let (body, operation, admission) = if matches!(route.endpoint, Endpoint::Models) {
        (body, ClientOperation::ListModels, None)
    } else if let Endpoint::Images(operation) = route.endpoint {
        let content_type = headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()).unwrap_or("application/json");
        (body.clone(), ClientOperation::Images(noli_gateway::images::ImageRequest::parse(operation, content_type, body).await?), None)
    } else {
        let caller = caller.clone();
        let wire_protocol = route.protocol;
        let model = route.model.clone();
        let generate = matches!(route.endpoint, Endpoint::Generate);
        // One blocking owner strips the private tag by raw span, admits the
        // request and parses the exact remaining bytes (never reserialized).
        let (body, mut canonical, admission) = tokio::task::spawn_blocking(move || -> Result<_, GatewayError> {
            caller.check(None).map_err(|error| DispatchError::Admission(error).gateway_error())?;
            let (body, tag, session_metadata) = if managed_native {
                let metadata_session = if wire_protocol == WireProtocol::AnthropicMessages { inbound_session.as_deref() } else { None };
                super::request_registry::strip_tag(body, metadata_session).map_err(|error| DispatchError::Admission(error).gateway_error())?
            } else { (body, None, false) };
            // Parse before reserving a presentation, so invalid wire requests
            // cannot leak an active ownership record or poison a retry marker.
            let canonical = protocol::parse_request(wire_protocol, &body, model.as_deref())?;
            let admission = if managed_native {
                if (wire_protocol == WireProtocol::AnthropicMessages || tag.is_some()) && !matches!(transport, ClientTransport::Http) {
                    return Err(GatewayError::Unauthorized);
                }
                if tag.is_some() && inbound_session.is_none() {
                    return Err(GatewayError::Unauthorized);
                }
                let replay_key = if let Some(producer) = tag.as_ref().filter(|tag| generate && inbound_session.as_deref() == Some(tag.session.as_str()) && tag.reference.is_some()) {
                    let digest: [u8; 32] = <sha2::Sha256 as sha2::Digest>::digest(&body).into();
                    // Replay validates ownership and live unsettled state without
                    // reserving a presentation, even at the presentation limit.
                    if let Some(error) = caller.replay_claude_request(Some(producer), inbound_session.as_deref(), &digest)
                        .map_err(|error| DispatchError::Admission(error).gateway_error())?
                    { return Err(error); }
                    Some((producer.session.clone(), digest))
                } else { None };
                let mut admission = caller.admit_claude_request(tag.as_ref(), inbound_session.as_deref(), false)
                    .map_err(|error| DispatchError::Admission(error).gateway_error())?;
                // The guard owns every post-admission exit, including a caller
                // dropping spawn_blocking's result before dispatch starts.
                let observer = ClaudeObserver { caller: caller.clone(), reference: admission.reference.clone(), termination: observer_termination };
                let exhaust = replay_key.filter(|_| admission.reference.is_some());
                let owner = tag.as_ref().map(|tag| tag.session.as_str());
                // Attest only the original authenticated OMP dispatch/cache hint;
                // preserve caller bytes, including for metered candidates.
                admission.context.omit_omp_cache_key = matches!(wire_protocol, WireProtocol::OpenAiResponses | WireProtocol::CodexResponses)
                    && canonical.cache.prompt_cache_key.as_deref().zip(inbound_session.as_deref())
                        .is_some_and(|(key, session)| !session.is_empty() && (key == session
                            || owner == Some(key) && session.strip_prefix(key)
                                .and_then(|suffix| suffix.strip_prefix(":side:conversation:"))
                                .is_some_and(|topic| !topic.is_empty())));
                // A body/header pair alone proves nothing. An owned reference
                // (also valid for detached helpers), or the exact registered
                // compaction bracket, authenticates the original dispatch.
                // Shape matching permits only OMP's named conversation or
                // Snowflake side forms with that owned reference. An untagged
                // helper (OMP's judgments) may omit only a hint naming exactly
                // the registered producer its session header names: without
                // the hint it is admitted the same way.
                admission.context.omit_omp_session_metadata = session_metadata && match tag.as_ref() {
                    Some(tag) => tag.reference.is_some()
                        || admission.context.purpose == noli_gateway::provider::native_cli::RequestPurpose::Compaction,
                    None => admission.registered_helper,
                };
                Some((admission, exhaust, observer))
            } else { None };
            Ok((body, canonical, admission))
        }).await.map_err(|_| GatewayError::Internal)??;
        if let Some(stream) = route.stream { canonical.stream = stream; }
        let operation = match route.endpoint {
            Endpoint::CountTokens => ClientOperation::CountTokens(canonical),
            Endpoint::Compact => ClientOperation::ResponsesCompact(canonical),
            _ => ClientOperation::Generate(canonical),
        };
        (body, operation, admission)
    };
    let mut forward_headers = HeaderMap::new();
    for name in ["anthropic-version", "openai-beta"] {
        if let Some(value) = headers.get(name) {
            forward_headers.insert(name, value.clone());
        }
    }
    // Betas are a list (RFC 9110): one on a second header line still applies.
    for value in headers.get_all("anthropic-beta") {
        forward_headers.append("anthropic-beta", value.clone());
    }
    let (native, hook) = if let Some((admission, exhaust, observer)) = admission {
        let mut context = admission.context;
        if matches!(operation, ClientOperation::CountTokens(_)) { context.purpose = noli_gateway::provider::native_cli::RequestPurpose::Auxiliary; }
        (Some(context), Some(ClaudeHook { observer, exhaust }))
    } else { (None, None) };
    // The native model projection supplies this routing hint. It never
    // becomes an upstream header, and candidate authorization still uses the
    // caller's unchanged model/account scope.
    let mut role_headers = headers.get_all(super::omp_projection::ROLE_HEADER).iter();
    let role = role_headers.next().map(|value| {
        let role = value.to_str().map_err(|_| GatewayError::Unauthorized)?;
        if role.is_empty() || role.trim() != role { return Err(GatewayError::Unauthorized); }
        Ok(noli_gateway::policy::RoleName::new(role))
    }).transpose()?;
    if role_headers.next().is_some() { return Err(GatewayError::Unauthorized); }
    Ok((ClientRequest {
        protocol: route.protocol,
        body,
        operation,
        transport,
        role,
        route: None,
        // Physical dispatch attribution comes exclusively from admission over
        // registered producer facts; routing/account affinity remains root-owned.
        affinity: caller.affinity.clone(),
        subagent_hint: None,
        project_id: caller.project_id.clone(),
        forward_headers,
        client_frames: None,
        session: None,
        native,
        termination,
    }, hook))
}


/// Owns one main presentation from admission through response completion/drop.
/// Failed attempts renew their bounded idle retry window; accepted output
/// spends main ownership. No wall-clock TTL can reclaim an active response.
struct ClaudeObserver {
    caller: Arc<Caller>,
    reference: Option<String>,
    termination: noli_gateway::exec::RequestTermination,
}
impl Drop for ClaudeObserver {
    fn drop(&mut self) {
        self.caller.finish_claude_request(self.reference.as_deref(), self.termination.claude_accepted());
    }
}

async fn http_response(
    protocol: WireProtocol,
    streaming: bool,
    mut response: ClientStream,
    termination: noli_gateway::exec::RequestTermination,
    claude: Option<(Arc<Caller>, ClaudeHook)>,
) -> Response {
    let exhaust = claude.as_ref().and_then(|(caller, hook)| hook.exhaust.clone().map(|key| (caller.clone(), key)));
    let observer = claude.map(|(_, hook)| hook.observer);
    let Some(first) = response.items.next().await else {
        return gateway_error(protocol, &GatewayError::Internal);
    };
    if let ClientChunk::Event(StreamEvent::Error(error)) = &first {
        // Only the executor can attest that an exclusively native route spent
        // its retry budget. A metered or mixed route's transient HTTP failure
        // must remain retryable even when its ingress carries producer facts.
        if let Some((caller, (producer, digest))) = exhaust
            && termination.native_retry_exhausted()
            && !termination.claude_accepted()
        {
            caller.record_exhausted_claude_request(&producer, digest, error.clone());
        }
        let mut response = gateway_error(protocol, error);
        // A rejection keeps the provider's validated request id, as an accepted response does.
        if let GatewayError::Upstream { diagnostic: Some(diagnostic), .. } = error
            && let Some(id) = diagnostic.request_id
            && let Ok(id) = HeaderValue::try_from(id.to_string())
        {
            response.headers_mut().insert("request-id", id);
        }
        return response;
    }
    let items = stream::once(async { first }).chain(response.items).boxed();
    let request_id = termination.claude_request_id();
    if !streaming {
        let mut response = buffered_response(protocol, items).await;
        drop(observer);
        if let Some(id) = request_id { response.headers_mut().insert("request-id", id); }
        return response;
    }
    let encoder = StreamEncoder::new(protocol, StreamTransport::Sse);
    let body = stream::unfold(
        (items, encoder, false, observer),
        move |(mut items, mut encoder, finished, observer)| async move {
            if finished {
                return None;
            }
            let chunk = items.next().await?;
            let mut finished = false;
            let frames = match match chunk {
                ClientChunk::Raw(bytes) => encoder.observe_raw(&bytes).map(|()| vec![bytes]),
                ClientChunk::Event(event) => encoder.encode(&event),
            } {
                Ok(frames) => frames,
                Err(error) => {
                    finished = true;
                    vec![sse_error(protocol, &error)]
                }
            };
            Some((
                stream::iter(frames.into_iter().map(Ok::<_, Infallible>)),
                (items, encoder, finished, observer),
            ))
        },
    )
    .flatten();
    let mut response = Body::from_stream(body).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    if let Some(id) = request_id { response.headers_mut().insert("request-id", id); }
    response
}

async fn buffered_response(
    protocol: WireProtocol,
    mut items: futures::stream::BoxStream<'static, ClientChunk>,
) -> Response {
    let mut first_raw: Option<Bytes> = None;
    let mut joined = Vec::new();
    let mut assembler = ResponseAssembler::default();
    let mut events = false;
    while let Some(chunk) = items.next().await {
        match chunk {
            ClientChunk::Raw(bytes) => {
                if events {
                    return gateway_error(protocol, &GatewayError::Internal);
                }
                if first_raw.is_none() && joined.is_empty() {
                    first_raw = Some(bytes);
                } else {
                    if let Some(first) = first_raw.take() {
                        joined.reserve(first.len() + bytes.len());
                        joined.extend_from_slice(&first);
                    }
                    joined.extend_from_slice(&bytes);
                }
            }
            ClientChunk::Event(StreamEvent::Error(error)) => {
                return gateway_error(protocol, &error);
            }
            ClientChunk::Event(event) => {
                if first_raw.is_some() || !joined.is_empty() {
                    return gateway_error(protocol, &GatewayError::Internal);
                }
                events = true;
                if let Err(error) = assembler.push(&event) {
                    return gateway_error(protocol, &error);
                }
            }
        }
    }
    if events {
        match assembler
            .finish()
            .and_then(|response| protocol::emit_response(protocol, &response))
        {
            Ok(body) => json_response(200, body),
            Err(error) => gateway_error(protocol, &error),
        }
    } else {
        json_response(200, first_raw.unwrap_or_else(|| Bytes::from(joined)))
    }
}

async fn upgrade(state: ListenerState, caller: Arc<Caller>, request: Request) -> Response {
    let protocol = WireProtocol::OpenAiResponses;
    if !state.executor.is_ready() {
        return dispatch_error(protocol, &DispatchError::NotReady);
    }
    let (mut parts, _) = request.into_parts();
    let upgrade = match WebSocketUpgrade::from_request_parts(&mut parts, &state).await {
        Ok(upgrade) => upgrade,
        Err(_) => return native_error(protocol, 400, "invalid websocket upgrade", None),
    };
    upgrade
        .max_message_size(BODY_LIMIT)
        .max_frame_size(BODY_LIMIT)
        .on_upgrade(move |socket| websocket(state, caller, parts.headers, socket))
}

async fn websocket(
    state: ListenerState,
    caller: Arc<Caller>,
    headers: HeaderMap,
    mut socket: WebSocket,
) {
    let protocol = WireProtocol::OpenAiResponses;
    let revoked = caller.cancellation();
    let disconnect = revoked.child_token();
    let _disconnect_guard = disconnect.clone().drop_guard();
    let session = noli_gateway::provider::openai::ws::Session::new(&caller.identity, disconnect.clone());
    let expires = tokio::time::Instant::now()
        + Duration::from_millis(
            caller
                .identity
                .scope
                .expires_ms
                .saturating_sub(now_ms())
                .max(0) as u64,
        );
    loop {
        let incoming = tokio::select! {
            _ = state.cancel.cancelled() => break,
            _ = revoked.cancelled() => break,
            _ = tokio::time::sleep_until(expires) => break,
            incoming = tokio::time::timeout(state.timeout, socket.recv()) => match incoming {
                Ok(Some(Ok(message))) => message,
                Ok(Some(Err(error))) => {
                    report_ws_read_error(&mut socket, &error).await;
                    break;
                }
                _ => break,
            },
        };
        let body = match incoming {
            Message::Text(text) => Bytes::from(text),
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Close(_) => break,
            Message::Binary(_) => {
                if socket
                    .send(ws_error(400, "websocket requests must be JSON text"))
                    .await
                    .is_err()
                {
                    break;
                }
                continue;
            }
        };
        if body.len() > BODY_LIMIT {
            let _ = socket
                .send(ws_error(413, "request body exceeds 33554432 bytes"))
                .await;
            break;
        }
        #[derive(serde::Deserialize)]
        struct Envelope<'a> {
            #[serde(rename = "type", borrow)]
            kind: &'a str,
        }
        let valid_create = serde_json::from_slice::<Envelope<'_>>(&body)
            .ok()
            .is_some_and(|envelope| envelope.kind == "response.create");
        if !valid_create {
            if socket
                .send(ws_error(400, "expected response.create"))
                .await
                .is_err()
            {
                break;
            }
            continue;
        }
        let route = Route {
            protocol,
            endpoint: Endpoint::WebSocket,
            model: None,
            stream: Some(true),
        };
        let mut request =
            match client_request(&route, body, &headers, &caller, ClientTransport::WebSocket).await
            {
                // Native subscription routes use HTTP, so no admission hook exists here.
                Ok((request, _)) => request,
                Err(_) => {
                    if socket.send(ws_error(400, "invalid request")).await.is_err() {
                        break;
                    }
                    continue;
                }
            };
        request.session = Some(session.clone());
        let termination = request.termination.clone();
        let mut response = match dispatch(
            &state.executor,
            caller.clone(),
            request,
            state.cancel.child_token(),
            state.timeout,
            None,
        ) {
            Ok(response) => response,
            Err(error) => {
                let status = match &error {
                    DispatchError::NotReady => 503,
                    _ => protocol::encode_error(protocol, &error.gateway_error()).0,
                };
                if socket
                    .send(ws_error(status, &error.to_string()))
                    .await
                    .is_err()
                {
                    break;
                }
                continue;
            }
        };
        let mut encoder = StreamEncoder::new(protocol, StreamTransport::WebSocket);
        let mut terminal_forwarded = false;
        loop {
            let next = tokio::select! {
                _ = state.cancel.cancelled() => { termination.set(GatewayError::Interrupted); return; },
                _ = revoked.cancelled() => { termination.set(GatewayError::Unauthorized); return; },
                _ = tokio::time::sleep_until(expires) => { termination.set(GatewayError::Unauthorized); return; },
                incoming = socket.recv(), if !terminal_forwarded => match incoming {
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Ok(message @ (Message::Text(_) | Message::Binary(_)))) => {
                        let message = if matches!(message, Message::Text(_)) {
                            "live steering is not supported by API Responses"
                        } else { "websocket requests must be JSON text" };
                        if !websocket_delivery(socket.send(ws_error(400, message)), &state, &revoked, expires, &termination).await { return; }
                        continue;
                    }
                    Some(Err(error)) => { report_ws_read_error(&mut socket, &error).await; return; }
                    _ => return,
                },
                next = response.items.next() => next,
            };
            let Some(chunk) = next else {
                break;
            };
            let frames = match match chunk {
                ClientChunk::Raw(bytes) => encoder.observe_raw(&bytes).map(|()| vec![bytes]),
                ClientChunk::Event(event) => encoder.encode(&event),
            } {
                Ok(frames) => frames,
                Err(_) => {
                    let _ = socket.send(ws_error(500, "invalid response stream")).await;
                    return;
                }
            };
            for frame in frames {
                let terminal = serde_json::from_slice::<serde_json::Value>(&frame).ok().is_some_and(|value| {
                    matches!(value["type"].as_str(), Some("response.completed" | "response.done" | "response.incomplete" | "response.failed" | "error"))
                });
                let Ok(text) = axum::extract::ws::Utf8Bytes::try_from(frame) else {
                    return;
                };
                if !websocket_delivery(socket.send(Message::Text(text)), &state, &revoked, expires, &termination).await { return; }
                terminal_forwarded |= terminal;
            }
        }
    }
    let _ = socket.close().await;
}

async fn websocket_delivery(
    send: impl Future<Output = Result<(), axum::Error>>,
    state: &ListenerState,
    revoked: &CancellationToken,
    expires: tokio::time::Instant,
    termination: &noli_gateway::exec::RequestTermination,
) -> bool {
    let error = tokio::select! {
        biased;
        _ = state.cancel.cancelled() => GatewayError::Interrupted,
        _ = revoked.cancelled() => GatewayError::Unauthorized,
        _ = tokio::time::sleep_until(expires) => GatewayError::Unauthorized,
        sent = tokio::time::timeout(state.timeout, send) => match sent {
            Ok(sent) => return sent.is_ok(),
            Err(_) => GatewayError::Timeout { phase: TimeoutPhase::Delivery },
        },
    };
    termination.set(error);
    false
}

fn too_large(protocol: WireProtocol) -> Response {
    gateway_error(
        protocol,
        &GatewayError::PayloadTooLarge {
            limit: BODY_LIMIT as u64,
        },
    )
}

fn dispatch_error(protocol: WireProtocol, error: &DispatchError) -> Response {
    let status = protocol::encode_error(protocol, &error.gateway_error()).0;
    native_error(protocol, status, &error.to_string(), None)
}

fn gateway_error(protocol: WireProtocol, error: &GatewayError) -> Response {
    let (status, body) = protocol::encode_error(protocol, error);
    let mut response = json_response(status, body);
    let retry_ms = protocol::retry_after_ms(error, now_ms());
    if let Some(ms) = retry_ms
        && let Ok(value) = HeaderValue::from_str(&ms.div_ceil(1000).max(1).to_string())
    {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

fn native_error(
    protocol: WireProtocol,
    status: u16,
    message: &str,
    retry_ms: Option<u64>,
) -> Response {
    let class = match status {
        401 => ErrorClass::AuthRevoked,
        403 => ErrorClass::Forbidden,
        404 => ErrorClass::NotFound,
        429 => ErrorClass::RateLimited,
        500..=599 => ErrorClass::Transient,
        _ => ErrorClass::InvalidRequest,
    };
    let (_, body) = protocol::encode_error(protocol, &status_error(status, class));
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return gateway_error(protocol, &GatewayError::Internal);
    };
    value["error"]["message"] = json!(message);
    let mut response = json_response(status, Bytes::from(value.to_string()));
    if let Some(ms) = retry_ms
        && let Ok(value) = HeaderValue::from_str(&ms.div_ceil(1000).max(1).to_string())
    {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

fn json_response(status: u16, body: Bytes) -> Response {
    let mut response = Body::from(body).into_response();
    *response.status_mut() =
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

fn sse_error(protocol: WireProtocol, error: &GatewayError) -> Bytes {
    let (_, body) = protocol::encode_error(protocol, error);
    let mut frame = Vec::with_capacity(body.len() + 22);
    frame.extend_from_slice(b"event: error\ndata: ");
    frame.extend_from_slice(&body);
    frame.extend_from_slice(b"\n\n");
    Bytes::from(frame)
}

fn ws_error(status: u16, message: &str) -> Message {
    Message::Text(json!({"type":"error", "status":status, "error":{"type": if status == 429 { "rate_limit_error" } else { "invalid_request_error" }, "code":status.to_string(), "message":message}}).to_string().into())
}

async fn report_ws_read_error(socket: &mut WebSocket, error: &axum::Error) {
    use std::error::Error;
    if error
        .source()
        .and_then(|source| source.downcast_ref::<tungstenite::Error>())
        .is_some_and(|error| matches!(error, tungstenite::Error::Capacity(_)))
    {
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            socket.send(ws_error(413, "request body exceeds 33554432 bytes")),
        )
        .await;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[tokio::test]
    async fn backpressured_websocket_delivery_obeys_lifecycle_and_deadline() {
        use futures::FutureExt;
        use tokio::io::AsyncWriteExt;
        for cause in ["shutdown", "revoked", "expired", "delivery"] {
            let state = ListenerState {
                tokens: Arc::new(CallerTokens::default()), executor: ExecutorSlot::default(),
                cancel: CancellationToken::new(),
                timeout: Duration::from_millis(if cause == "delivery" { 25 } else { 5000 }),
            };
            let revoked = CancellationToken::new();
            let expires = tokio::time::Instant::now() + Duration::from_millis(if cause == "expired" { 25 } else { 5000 });
            let termination = noli_gateway::exec::RequestTermination::default();
            let (mut writer, _unread) = tokio::io::duplex(1);
            writer.write_all(b"x").await.unwrap();
            // Fill the transport before delivery, and keep its reader alive but
            // unread. The write must stay blocked until lifecycle arbitration.
            let send = async { writer.write_all(b"y").await.map_err(axum::Error::new) };
            let mut delivery = Box::pin(websocket_delivery(send, &state, &revoked, expires, &termination));
            assert!(delivery.as_mut().now_or_never().is_none());
            match cause {
                "shutdown" => state.cancel.cancel(),
                "revoked" => revoked.cancel(),
                _ => {},
            }
            assert!(!tokio::time::timeout(Duration::from_secs(1), delivery).await.unwrap());
            assert!(matches!((cause, termination.error()),
                ("shutdown", Some(GatewayError::Interrupted))
                | ("revoked" | "expired", Some(GatewayError::Unauthorized))
                | ("delivery", Some(GatewayError::Timeout { phase: TimeoutPhase::Delivery }))
            ));
        }
    }

    /// The bridge flow for one main-loop request: announce the root producer,
    /// register its facts and tag the body exactly as omp-noli does.
    fn tagged(capability: &super::super::tokens::SessionCapability, root: &str, body: &str) -> String {
        use super::super::request_registry::tests::{announce, facts};
        capability.producer_event("producer.session", &announce(root, None)).unwrap();
        let reference = capability.register_request(root, &facts(root)).unwrap();
        let tag = json!({"session":root,"ref":reference,"warm":false});
        format!("{{\"noli_request\":{tag},{}", body.strip_prefix('{').unwrap())
    }

    fn count_runtime(data: &std::path::Path) -> Arc<crate::runtime::Runtime> {
        let secrets = Arc::new(crate::secrets::FileStore::new(data.join("secrets.json")));
        let gateway = super::super::GatewayService::open_with_pricing_feed(
            data, secrets.clone(), "http://127.0.0.1:0/prices".into(),
        ).unwrap();
        let runtime = crate::runtime::Runtime::with_factory_and_gateway(
            Arc::new(noli_core::Core::open_in_memory().unwrap()),
            crate::runtime::RuntimeConfig {
                identity: crate::runtime::ServerIdentity { server_id: "count-listener-fixture".into(), server_version: "0".into(), started_ms: 0 },
                data_dir: data.into(), host: noli_host::Host::local(),
                launcher: Arc::new(noli_adapter_omp::LocalLauncher { binary: None, path: None }),
                omp_path: None, secrets, live: Arc::new(|_, _| {}),
            },
            Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new())), Some(gateway),
        ).unwrap();
        // Install the production Source/ledger/debit path, without starting
        // unrelated discovery, feed, telemetry, or managed-agent workers.
        runtime.gateway.attach_runtime(Arc::downgrade(&runtime));
        super::super::executor::install(&runtime.gateway).unwrap();
        runtime
    }



    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn count_tokens_listener_uses_real_executor_without_inference_accounting() {
        use super::super::auth::tests::support::mock_upstream::{MockUpstream, Reply};
        use noli_gateway::{
            accounts::SecretSyncScope,
            auth::SecretMaterial,
            caller::{CallerIdentity, CallerKind, TokenScope},
            ids::MachineId,
            pricing::{Pricing, Rates, normalize::{AccountingReport, UsageCompleteness}},
            provider::{Channel, DiscoveredModel, ProviderAdapter, ProviderFamily, anthropic::AnthropicAdapter},
        };
        const MODEL: &str = "claude-sonnet-4-6";
        {
            let channel = Channel::ApiKey { workspace_id: None };
            let upstream = MockUpstream::start().await;
            upstream.push(Method::POST, "/v1/messages/count_tokens", Reply::json(StatusCode::OK, &json!({"input_tokens":3})));
            let generated = json!({"type":"message","id":"generated-count-control","role":"assistant","model":MODEL,
                "content":[{"type":"text","text":"generated once"}],"stop_reason":"end_turn","stop_sequence":null,
                "usage":{"input_tokens":10,"output_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}});
            upstream.push(Method::POST, "/v1/messages", Reply::json(StatusCode::OK, &generated));
            let dir = tempfile::tempdir().unwrap();
            let runtime = count_runtime(dir.path());
            let gateway = &runtime.gateway;
            let adapter = Arc::new(AnthropicAdapter::with_base_url(format!("{}/", upstream.base_url()).parse().unwrap()).unwrap());
            gateway.catalog().unwrap().replace(adapter.clone());
            gateway.auth().unwrap().register_adapter(adapter.clone());
            let material = SecretMaterial::ApiKey("count-upstream-key".to_owned().into());
            let record = gateway.auth().unwrap().accounts.save(ProviderFamily::Anthropic, channel,
                "Count API".into(), SecretSyncScope::ThisMachine, material, None).await.unwrap();
            let store = gateway.store().unwrap().clone();
            let snapshot = store.policy().unwrap();
            let mut policy = snapshot.policy;
            policy.patience.max_wait_s = 0;
            store.set_policy(snapshot.revision, policy).unwrap();
            store.save_catalog_snapshot(&record.id, now_ms(), Some(vec![DiscoveredModel {
                id: MODEL.into(), display_name: None, capabilities: adapter.capabilities(&record, MODEL),
            }])).unwrap();
            Pricing::new(store.clone()).set(format!("anthropic/{MODEL}"), Rates {
                input: Some(1.0), output: Some(2.0), cache_read: Some(0.1), cache_write: Some(1.25), ..Default::default()
            }, 0, 0).unwrap();

            let lease = gateway.tokens().start_session(CallerIdentity {
                machine: MachineId::new("count-client"),
                kind: CallerKind::ManagedSession { thread_id: "count-thread".into(), binding_id: "count-binding".into(), native_session_id: "00000000-0000-4000-8000-000000000002".into() },
                scope: TokenScope { models: None, budget_usd_micros: Some(1_000), expires_ms: i64::MAX },
            }, None).unwrap();
            let capability = lease.token();
            let caller = gateway.tokens().authenticate(capability.secret.as_str()).unwrap();
            let listener = GatewayListener::start(ListenerConfig::default(), gateway.tokens().clone(), gateway.executor.clone(), gateway.cancellation()).unwrap();
            let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(10)).build().unwrap();
            let count_body = format!(r#"{{"model":"{MODEL}","messages":[{{"role":"user","content":"hello"}}]}}"#);
            // Untagged count on the known root session: an auxiliary helper.
            lease.producer_event("producer.session", &super::super::request_registry::tests::announce("00000000-0000-4000-8000-000000000002", None)).unwrap();
            let reply = client.post(format!("http://{}/v1/messages/count_tokens", listener.addr()))
                .bearer_auth(capability.secret.as_str()).header("content-type", "application/json")
                .header("x-noli-producer-session-id", "00000000-0000-4000-8000-000000000002")
                .header("x-client-secret", "caller-only-marker").body(count_body.clone()).send().await.unwrap();
            let status = reply.status();
            assert_eq!(reply.headers()[header::CONTENT_TYPE], "application/json");
            let value: Value = reply.json().await.unwrap();
            let (count_id, request_status, finished): (String, String, Option<i64>) = store.read_blocking(|db| {
                Ok(db.query_row("SELECT id,status,finished_ms FROM requests", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap())
            }).unwrap();
            assert!(finished.is_some(), "count audit request must settle");
            let attempts: Vec<(String, Option<u16>, Option<i64>, Option<i64>, Option<i64>, Option<String>, String)> = store.read_blocking(|db| {
                let mut query = db.prepare("SELECT status,http_status,input,output,cost_micros,upstream_response_id,accounting_json FROM attempts").unwrap();
                Ok(query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?))).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap())
            }).unwrap();
            // Zero-dollar observation reads the real accumulator; no fabricated
            // positive charge or substitute ExecutionSource participates here.
            assert_eq!(caller.debit(0), 0, "counting must not consume inference budget");
                assert_eq!(status, StatusCode::OK);
                assert_eq!(value, json!({"input_tokens":3}), "count response must not become generation events");
                assert_eq!(request_status, "succeeded");
                assert_eq!(attempts.len(), 1);
                let (outcome, http, input, output, cost, response, accounting) = &attempts[0];
                assert_eq!(outcome, "succeeded");
                assert_eq!(*http, Some(200));
                assert_eq!((*input, *output, *cost), (None, None, None));
                assert!(response.is_none());
                let accounting: AccountingReport = serde_json::from_str(accounting).unwrap();
                assert_eq!(accounting.completeness, UsageCompleteness::Unknown);
                assert_eq!((accounting.input.value(), accounting.output.value()), (None, None));
                let requests = upstream.requests();
                assert_eq!(requests.len(), 1);
                let sent = &requests[0];
                assert_eq!(sent.method, Method::POST);
                assert_eq!(sent.path, "/v1/messages/count_tokens");
                assert_eq!(sent.body.as_ref(), count_body.as_bytes());
                assert_eq!(sent.headers["content-type"], "application/json");
                assert!(!sent.headers.contains_key("x-client-secret"));
                assert!(!sent.headers.contains_key("content-encoding"));
                assert_eq!(sent.headers["x-api-key"], "count-upstream-key");
                assert!(!sent.headers.contains_key("authorization"));
            let generated_body = json!({"model":MODEL,"max_tokens":16,"stream":false,"messages":[{"role":"user","content":"hello"}]}).to_string();
            let generated_body = tagged(&lease, "00000000-0000-4000-8000-000000000002", &generated_body);
            let generated_reply = client.post(format!("http://{}/v1/messages", listener.addr()))
                .bearer_auth(capability.secret.as_str()).header("content-type", "application/json")
                .header("x-noli-producer-session-id", "00000000-0000-4000-8000-000000000002").body(generated_body)
                .send().await.unwrap();
            assert_eq!(generated_reply.status(), StatusCode::OK);
            assert_eq!(generated_reply.json::<Value>().await.unwrap(), generated);
            let generated_row: (String, Option<u16>, Option<i64>, Option<i64>, Option<u64>, String) = store.read_blocking(move |db| {
                Ok(db.query_row("SELECT status,http_status,input,output,cost_micros,upstream_response_id FROM attempts WHERE request_id<>?1", [count_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?))).unwrap())
            }).unwrap();
            assert_eq!(generated_row, ("succeeded".into(), Some(200), Some(10), Some(2), Some(14), "generated-count-control".into()));
            assert_eq!(caller.debit(0), 14, "real finalized Generate cost must reach the same caller exactly once");
            let open: u64 = store.read_blocking(|db| Ok(db.query_row("SELECT (SELECT count(*) FROM requests WHERE status='open')+(SELECT count(*) FROM attempts WHERE status='open')", [], |row| row.get(0)).unwrap())).unwrap();
            assert_eq!(open, 0);
            let requests = upstream.requests();
            assert_eq!(requests.len(), 2);
            assert_eq!(requests.last().unwrap().path, "/v1/messages");
            listener.shutdown().await;
            gateway.shutdown();
        }
    }

    #[tokio::test]
    async fn accepted_connections_disable_nagle() {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        // New TCP sockets keep Nagle on by default, so a set option on the
        // accepted socket comes from `accept`, not from the platform.
        assert!(!client.nodelay().unwrap());
        let accepted = accept(&listener).await.unwrap().unwrap();
        assert!(accepted.nodelay().unwrap());
    }

    #[tokio::test]
    async fn rejected_request_keeps_the_provider_request_id() {
        use noli_gateway::canonical::{ErrorClass, ProviderRequestId, UpstreamDiagnostic, UpstreamPhase};
        for (id, expected) in [(ProviderRequestId::parse("req_011CRejected"), Some("req_011CRejected")), (None, None)] {
            let error = GatewayError::Upstream {
                class: ErrorClass::InvalidRequest, status: 400, retry_after_ms: None,
                diagnostic: Some(UpstreamDiagnostic { request_id: id, ..UpstreamDiagnostic::inferred(UpstreamPhase::HttpResponse) }),
            };
            let stream = ClientStream { items: stream::iter([ClientChunk::Event(StreamEvent::Error(error))]).boxed() };
            let response = http_response(WireProtocol::AnthropicMessages, true, stream, Default::default(), None).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(response.headers().get("request-id").and_then(|value| value.to_str().ok()), expected);
        }
    }
}
