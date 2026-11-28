//! Connection-local Responses transport. A socket is leased by one response,
//! returned only after a clean terminal, and fenced by fresh attempt policy and
//! grant digests. Only an explicit create rejection can release the delivery guard.
use super::stream::Decoder as StreamDecoder;
use super::*;
use crate::caller::CallerIdentity;
use crate::canonical::{StreamEvent, UpstreamErrorCode, UpstreamEvent, UpstreamPhase, UpstreamTransportCategory};
use crate::ids::AccountId;
use crate::protocol::StreamTransport;
use futures::{FutureExt, SinkExt, stream};
use sha2::{Digest, Sha256};
use smallvec::SmallVec;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::{Role, WebSocketConfig}, handshake::{derive_accept_key, client::generate_key}},
};

const CAPACITY: usize = 64;
const IDLE: Duration = Duration::from_secs(60);
type Digest32 = [u8; 32];
type Socket = WebSocketStream<reqwest::Upgraded>;

/// Trusted state of one authenticated ingress connection. Request headers can
/// neither construct it nor join another connection's state.
pub struct Session {
    id: uuid::Uuid,
    caller: Digest32,
    disconnect: CancellationToken,
    state: Mutex<SessionState>,
}
impl Drop for Session {
    fn drop(&mut self) { self.disconnect.cancel(); }
}
#[derive(Default)]
struct SessionState {
    account: Option<AccountId>,
}
impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponsesSession").finish_non_exhaustive()
    }
}
impl Session {
    pub fn new(caller: &CallerIdentity, disconnect: CancellationToken) -> Arc<Self> {
        Arc::new(Self {
            id: uuid::Uuid::new_v4(),
            caller: reasoning::caller_fingerprint(caller),
            disconnect,
            state: Mutex::new(SessionState::default()),
        })
    }
    pub fn belongs_to(&self, caller: &CallerIdentity) -> bool {
        !self.disconnect.is_cancelled() && self.caller == reasoning::caller_fingerprint(caller)
    }
    pub fn account(&self) -> Option<AccountId> { self.state.lock().account.clone() }
    pub fn transport_id(&self) -> String { self.id.to_string() }
    pub(crate) fn caller_fingerprint(&self) -> Digest32 { self.caller }
    fn reset(&self) {
        let mut state = self.state.lock();
        state.account = None;
    }
}

/// Bounded adapter-local storage. Idle cleanup runs independently of another
/// request arriving, including caller revocation/disconnect and token expiry.
#[derive(Default)]
pub struct Sessions { slots: Mutex<HashMap<uuid::Uuid, Arc<Slot>>> }
impl std::fmt::Debug for Sessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponsesSessions").field("connections", &self.slots.lock().len()).finish()
    }
}
impl Drop for Sessions {
    fn drop(&mut self) {
        for slot in self.slots.get_mut().values() {
            slot.state.lock().idle = None;
            if let Some(session) = slot.session.upgrade() { session.reset(); }
            slot.changed.notify_one();
        }
    }
}
struct Slot {
    session: std::sync::Weak<Session>,
    state: Mutex<SlotState>,
    changed: tokio::sync::Notify,
}
#[derive(Default)]
struct SlotState {
    busy: bool,
    idle: Option<Connection>,
    expires: Option<Instant>,
}
struct Connection {
    socket: Socket,
    headers: HeaderMap,
    binding: Binding,
    last_id: Option<String>,
    options: Digest32,
    /// A data frame the idle probe read early; the next response reads it first.
    early: Option<Message>,
}
#[derive(PartialEq, Eq)]
struct Binding { account: AccountId, model: String, policy: Digest32 }
fn stale(reason: &str) -> ProviderError {
    ProviderError::StaleChain { reason: reason.into(), diagnostic: None }
}
/// The upstream ended the chain; keep its closed evidence for the ledger.
fn ended(reason: &str, error: ProviderError) -> ProviderError {
    match error {
        ProviderError::Upstream { diagnostic, .. } => ProviderError::StaleChain { reason: reason.into(), diagnostic },
        other => other,
    }
}
/// The upstream's own refusal to continue a chain on this connection: an
/// evicted or unknown previous response, or the connection's age limit.
fn chain_rejected(value: &Value) -> bool {
    let error = if value["type"] == "response.failed" { &value["response"]["error"] } else { value.get("error").unwrap_or(value) };
    error["param"] == "previous_response_id"
        || matches!(error["code"].as_str(), Some("previous_response_not_found" | "invalid_previous_response_id" | "websocket_connection_limit_reached"))
}
impl Connection {
    /// Reads, without waiting, what the upstream sent while this socket sat
    /// idle in the pool. A close, EOF or read error means the socket and its
    /// connection-local chain state are gone, so it must not carry the next
    /// request. Pings are answered on the next write; the first data frame is
    /// kept for the next response, which owns its interpretation.
    fn closed(&mut self) -> Option<ProviderError> {
        while self.early.is_none() {
            let error = match self.socket.next().now_or_never()? {
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => continue,
                Some(Ok(message @ (Message::Text(_) | Message::Binary(_)))) => { self.early = Some(message); continue; }
                Some(Ok(Message::Close(frame))) => crate::provider::transport_failure(
                    UpstreamPhase::Transport, UpstreamTransportCategory::CloseFrame, frame.map(|frame| u16::from(frame.code))),
                Some(Err(error)) => websocket_error(error),
                None => crate::provider::transport_failure(UpstreamPhase::Transport, UpstreamTransportCategory::Eof, None),
            };
            return Some(error);
        }
        None
    }
}
fn headers(ctx: &AttemptCtx) -> Result<HeaderMap, ProviderError> {
    let mut headers = authenticated_headers(&ctx.account.headers, &ctx.extra_headers, &ctx.access)?;
    headers.insert("openai-beta", HeaderValue::from_static("responses_websockets=2026-02-06"));
    Ok(headers)
}
/// An expired grant ends a chain, but a full request keeps the credential error.
fn binding(ctx: &AttemptCtx, chained: bool) -> Result<Binding, ProviderError> {
    if ctx.access.expires_ms.is_some_and(|expires| expires <= crate::auth::lifecycle::now_ms()) {
        return Err(if chained { stale("credential grant expired") } else { ProviderError::Unsupported("credential grant expired".into()) });
    }
    let headers = headers(ctx)?;
    let mut fields: Vec<_> = headers.iter().collect();
    fields.sort_by(|(a, av), (b, bv)| a.as_str().cmp(b.as_str()).then(av.as_bytes().cmp(bv.as_bytes())));
    let mut hash = Sha256::new();
    for (name, value) in fields {
        hash.update((name.as_str().len() as u64).to_be_bytes()); hash.update(name.as_str());
        hash.update((value.as_bytes().len() as u64).to_be_bytes()); hash.update(value.as_bytes());
    }
    hash.update(ctx.account.record.updated_ms.to_be_bytes());
    hash.update(serde_json::to_vec(&ctx.account.record.channel).map_err(|_| wire_error())?);
    hash.update(ctx.access.expires_ms.unwrap_or(i64::MAX).to_be_bytes());
    hash.update(serde_json::to_vec(&ctx.proxy).map_err(|_| wire_error())?);
    hash.update(serde_json::to_vec(&ctx.native_tools).map_err(|_| wire_error())?);
    Ok(Binding { account: ctx.account.record.id.clone(), model: ctx.upstream_model.clone(), policy: hash.finalize().into() })
}
fn options(value: &Value) -> Result<Digest32, ProviderError> {
    let object = value.as_object().ok_or_else(wire_error)?;
    let options: std::collections::BTreeMap<_, _> = object.iter()
        .filter(|(key, _)| !matches!(key.as_str(), "type" | "input" | "previous_response_id" | "client_metadata"))
        .collect();
    Ok(Sha256::digest(serde_json::to_vec(&options).map_err(|_| wire_error())?).into())
}
fn previous(value: &Value) -> Result<Option<&str>, ProviderError> {
    match value.get("previous_response_id") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(id)) if !id.is_empty() && id.len() <= 512 => Ok(Some(id)),
        _ => Err(stale("invalid response identifier")),
    }
}
fn validate_connection(connection: &Connection, current: &Binding, value: &Value) -> Result<(), ProviderError> {
    if connection.binding.account != current.account { return Err(stale("selected account changed")); }
    if connection.binding.model != current.model { return Err(stale("selected model changed")); }
    if connection.binding.policy != current.policy { return Err(stale("credential, grant, proxy or enforced headers changed")); }
    if previous(value)? != connection.last_id.as_deref() { return Err(stale("response is not the latest completed response on this connection")); }
    if options(value)? != connection.options { return Err(stale("request configuration changed")); }
    if value["input"].as_array().is_none_or(Vec::is_empty) { return Err(stale("delta input must be a nonempty array")); }
    Ok(())
}
/// Parent preparation hook: checks every turn after account policy and current
/// credentials have been resolved, before any pooled socket can be leased.
pub(crate) fn validate(adapter: &OpenAiAdapter, ctx: &AttemptCtx, bytes: &[u8], websocket: bool) -> Result<(), ProviderError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| wire_error())?;
    let chain = previous(&value)?;
    if chain.is_none() { return Ok(()); }
    if !websocket {
        return Ok(());
    }
    let session = ctx.session.as_ref().ok_or_else(|| stale("authenticated connection binding is missing"))?;
    if session.disconnect.is_cancelled() { return Err(stale("client connection ended")); }
    let slots = adapter.sessions.slots.lock();
    let slot = slots.get(&session.id).ok_or_else(|| stale("connection state expired or is unknown"))?;
    let state = slot.state.lock();
    if state.busy { return Err(stale("another response is active on this connection")); }
    if state.expires.is_none_or(|expires| expires <= Instant::now()) { return Err(stale("connection idle limit expired")); }
    let connection = state.idle.as_ref().ok_or_else(|| stale("connection was reset"))?;
    let result = binding(ctx, true).and_then(|current| validate_connection(connection, &current, &value));
    drop(state);
    drop(slots);
    if result.is_err() {
        if let Some(slot) = adapter.sessions.slots.lock().remove(&session.id) {
            slot.state.lock().idle = None;
            slot.changed.notify_one();
        }
        session.reset();
    }
    result
}

struct Lease { pool: Arc<Sessions>, slot: Arc<Slot>, session: Arc<Session>, released: bool }
impl Drop for Lease {
    fn drop(&mut self) {
        if !self.released {
            self.session.reset();
            let mut slots = self.pool.slots.lock();
            if slots.get(&self.session.id).is_some_and(|slot| Arc::ptr_eq(slot, &self.slot)) {
                slots.remove(&self.session.id);
            }
            self.slot.changed.notify_one();
        }
    }
}
impl Lease {
    fn release(mut self, connection: Connection) {
        if self.session.disconnect.is_cancelled() { return; }
        {
            let mut state = self.slot.state.lock();
            state.idle = Some(connection);
            state.busy = false;
            state.expires = Some(Instant::now() + IDLE);
        }
        self.slot.changed.notify_one();
        self.released = true;
    }
}
impl Sessions {
    fn take(self: &Arc<Self>, session: Arc<Session>) -> Result<(Lease, Option<Connection>), ProviderError> {
        if session.disconnect.is_cancelled() { return Err(ProviderError::Cancelled); }
        let mut slots = self.slots.lock();
        let slot = if let Some(slot) = slots.get(&session.id) { slot.clone() } else {
            if slots.len() >= CAPACITY {
                return Err(ProviderError::Upstream { class: ErrorClass::Overloaded, status: 429, retry_after_ms: Some(1000), diagnostic: None });
            }
            let slot = Arc::new(Slot { session: Arc::downgrade(&session), state: Mutex::new(SlotState::default()), changed: tokio::sync::Notify::new() });
            slots.insert(session.id, slot.clone());
            let pool = Arc::downgrade(self);
            let cleanup_slot = slot.clone();
            let disconnect = session.disconnect.clone();
            let id = session.id;
            tokio::spawn(async move {
                loop {
                    let expires = cleanup_slot.state.lock().expires;
                    tokio::select! {
                        _ = disconnect.cancelled() => break,
                        _ = cleanup_slot.changed.notified() => {},
                        _ = async { match expires { Some(at) => tokio::time::sleep_until(at).await, None => std::future::pending().await } } => {
                            let Some(pool) = pool.upgrade() else { return; };
                            let mut slots = pool.slots.lock();
                            let mut state = cleanup_slot.state.lock();
                            if !state.busy && state.expires.is_some_and(|at| at <= Instant::now()) {
                                state.idle = None;
                                if let Some(session) = cleanup_slot.session.upgrade() { session.reset(); }
                                if slots.get(&id).is_some_and(|slot| Arc::ptr_eq(slot, &cleanup_slot)) { slots.remove(&id); }
                                break;
                            }
                        }
                    }
                    if cleanup_slot.session.upgrade().is_none() { break; }
                    if let Some(pool) = pool.upgrade() {
                        if !pool.slots.lock().get(&id).is_some_and(|slot| Arc::ptr_eq(slot, &cleanup_slot)) { return; }
                    } else { return; }
                }
                if let Some(pool) = pool.upgrade() {
                    let mut slots = pool.slots.lock();
                    if slots.get(&id).is_some_and(|slot| Arc::ptr_eq(slot, &cleanup_slot)) {
                        if let Some(session) = cleanup_slot.session.upgrade() { session.reset(); }
                        cleanup_slot.state.lock().idle = None;
                        slots.remove(&id);
                    }
                }
            });
            slot
        };
        let mut state = slot.state.lock();
        if state.busy { return Err(ProviderError::Unsupported("another response is active on this connection".into())); }
        let connection = if state.expires.is_some_and(|at| at <= Instant::now()) {
            state.idle = None;
            session.reset();
            None
        } else { state.idle.take() };
        state.busy = true;
        state.expires = None;
        drop(state);
        drop(slots);
        slot.changed.notify_one();
        Ok((Lease { pool: self.clone(), slot, session, released: false }, connection))
    }
}

fn websocket_error(error: tokio_tungstenite::tungstenite::Error) -> ProviderError {
    use tokio_tungstenite::tungstenite::{Error, error::ProtocolError};
    let category = match error {
        Error::ConnectionClosed | Error::AlreadyClosed => UpstreamTransportCategory::Eof,
        Error::Io(error) if error.get_ref().is_some_and(|inner| inner.is::<rustls::Error>()) => UpstreamTransportCategory::Tls,
        Error::Io(error) => UpstreamTransportCategory::from_io_kind(error.kind()),
        Error::Tls(_) => UpstreamTransportCategory::Tls,
        Error::Capacity(_) | Error::WriteBufferFull(_) => UpstreamTransportCategory::Capacity,
        Error::Protocol(ProtocolError::ResetWithoutClosingHandshake) => UpstreamTransportCategory::Eof,
        Error::Protocol(_) | Error::Utf8(_) | Error::AttackAttempt => UpstreamTransportCategory::Protocol,
        _ => UpstreamTransportCategory::ReadFailure,
    };
    crate::provider::transport_failure(UpstreamPhase::Transport, category, None)
}

async fn connect(adapter: &OpenAiAdapter, ctx: &AttemptCtx, prepared: &responses::Prepared, cancel: &CancellationToken) -> Result<(Socket, HeaderMap), ProviderError> {
    let mut headers = headers(ctx)?;
    let key = generate_key();
    headers.insert("connection", HeaderValue::from_static("Upgrade"));
    headers.insert("upgrade", HeaderValue::from_static("websocket"));
    headers.insert("sec-websocket-version", HeaderValue::from_static("13"));
    headers.insert("sec-websocket-key", HeaderValue::from_str(&key).map_err(|_| wire_error())?);
    let response = guarded(cancel, ctx.timeouts.first_event_deadline(), adapter.transport_client(ctx.proxy.as_ref(), true)?.get(prepared.url.clone()).version(http::Version::HTTP_11).headers(headers).send()).await?.map_err(transport_error)?;
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    if status != 101 {
        let body = collect(response, cancel, ctx.timeouts.first_event_deadline(), ERROR_LIMIT).await
            .map_err(|error| errors::with_http_status(error, status, UpstreamPhase::WebsocketHandshake))?;
        return Err(errors::upstream_with_phase(status, &headers, &body, crate::auth::lifecycle::now_ms(), UpstreamPhase::WebsocketHandshake));
    }
    if headers.get("sec-websocket-accept").and_then(|h| h.to_str().ok()) != Some(derive_accept_key(key.as_bytes()).as_str())
        || !headers.get("upgrade").is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket")) {
        return Err(errors::with_http_status(errors::termination(UpstreamPhase::Decode), status, UpstreamPhase::WebsocketHandshake));
    }
    let io = guarded(cancel, ctx.timeouts.first_event_deadline(), response.upgrade()).await?
        .map_err(|error| errors::with_http_status(transport_error(error), status, UpstreamPhase::WebsocketHandshake))?;
    let config = WebSocketConfig::default().max_message_size(Some(BODY_LIMIT)).max_frame_size(Some(BODY_LIMIT));
    Ok((WebSocketStream::from_raw_socket(io, Role::Client, Some(config)).await, headers))
}

pub(crate) async fn send(adapter: &OpenAiAdapter, ctx: AttemptCtx, prepared: responses::Prepared, cancel: CancellationToken) -> Result<UpstreamResponse, ProviderError> {
    let mut value: Value = serde_json::from_slice(&prepared.bytes).map_err(|_| wire_error())?;
    let chaining = previous(&value)?.is_some();
    let current = binding(&ctx, chaining)?;
    let (lease, old) = if let Some(session) = &ctx.session {
        let (lease, old) = adapter.sessions.take(session.clone())?;
        (Some(lease), old)
    } else { (None, None) };
    // Nothing is written yet. A socket the upstream closed while it sat idle
    // took its connection-local chain with it; a fresh create simply reconnects.
    let (old, closed) = match old {
        Some(mut connection) => match connection.closed() {
            Some(evidence) => (None, Some(evidence)),
            None => (Some(connection), None),
        },
        None => (None, None),
    };
    let mut connection = match old {
        Some(connection) if chaining => {
            validate_connection(&connection, &current, &value)?;
            connection
        }
        Some(connection) if connection.binding == current => connection,
        _ if chaining => return Err(match closed {
            Some(evidence) => ended("upstream closed the connection between responses", evidence),
            None => stale("connection was reset or expired"),
        }),
        _ => {
            let (socket, headers) = connect(adapter, &ctx, &prepared, &cancel).await?;
            Connection { socket, headers, binding: current, last_id: None, options: options(&value)?, early: None }
        }
    };
    let rewritten = value["type"] != "response.create";
    connection.options = options(&value)?;
    let response_headers = connection.headers.clone();
    let prior_id = connection.last_id.clone();
    let mut state = WsBody {
        connection: Some(connection), lease,
        decoder: StreamDecoder::new(prepared.protocol, StreamTransport::WebSocket),
        cancel, deadline: ctx.timeouts.body_deadline(), replay: adapter.replay.clone(), binding: prepared.binding,
        done: false, session: ctx.session, client_frames: ctx.client_frames,
        active_id: None, prior_id, last_sequence: None,
        continuation: chaining, produced: false,
        input_accepted: ctx.input_accepted, create_unacknowledged: true,
    };
    state.input_accepted.store(true, Ordering::Release);
    {
        let bytes = if rewritten {
            value["type"] = Value::String("response.create".into());
            Bytes::from(value.to_string())
        } else { prepared.bytes };
        let frame = Message::Text(tokio_tungstenite::tungstenite::Utf8Bytes::try_from(bytes).map_err(|_| wire_error())?);
        if let Err(error) = state.write(Some(frame)).await { return Err(state.lost(error)); }
    }
    let body = stream::unfold(state, |mut state| async move {
        if state.done { return None; }
        loop {
            let next = tokio::select! {
                biased;
                _ = state.cancel.cancelled() => Err(ProviderError::Cancelled),
                _ = async { match &state.session { Some(s) => s.disconnect.cancelled().await, None => std::future::pending().await } } => Err(ProviderError::Cancelled),
                _ = state.deadline.wait() => Err(state.deadline.error()),
                frame = async { match &state.client_frames { Some(frames) => frames.recv().await, None => std::future::pending().await } } => {
                    if frame.is_some() {
                        state.retire();
                        return Some((Err(ProviderError::Unsupported("OpenAI API live steering".into())), state));
                    }
                    state.client_frames = None;
                    continue;
                },
                next = async {
                    match state.connection.as_mut() {
                        Some(connection) => match connection.early.take() {
                            Some(message) => Some(Ok(message)),
                            None => connection.socket.next().await,
                        },
                        None => None,
                    }
                } => Ok(next),
            };
            let raw = match next {
                Err(error) => { state.retire(); return Some((Err(error), state)); }
                Ok(Some(Ok(Message::Text(text)))) => Bytes::from(text),
                Ok(Some(Ok(Message::Binary(bytes)))) => bytes,
                Ok(Some(Ok(Message::Ping(_)))) => {
                    if let Err(error) = state.write(None).await { let error = state.lost(error); state.retire(); return Some((Err(error), state)); }
                    continue;
                }
                Ok(Some(Ok(Message::Pong(_) | Message::Frame(_)))) => continue,
                Ok(None) => {
                    let error = state.lost(crate::provider::transport_failure(UpstreamPhase::Transport, UpstreamTransportCategory::Eof, None));
                    state.retire();
                    return Some((Err(error), state));
                }
                Ok(Some(Ok(Message::Close(frame)))) => {
                    let code = frame.map(|frame| u16::from(frame.code));
                    let error = state.lost(crate::provider::transport_failure(UpstreamPhase::Transport, UpstreamTransportCategory::CloseFrame, code));
                    state.retire();
                    return Some((Err(error), state));
                }
                Ok(Some(Err(error))) => {
                    let error = state.lost(websocket_error(error));
                    state.retire();
                    return Some((Err(error), state));
                }
            };
            let value: Value = match serde_json::from_slice(&raw) { Ok(value) => value, Err(_) => { state.retire(); return Some((Err(wire_error()), state)); } };
            if let Some(id) = value["response"]["id"].as_str().or_else(|| value["response_id"].as_str()) {
                if state.active_id.is_none() && state.prior_id.as_deref() == Some(id) { continue; }
                if state.active_id.as_deref().is_some_and(|active| active != id) {
                    state.retire();
                    return Some((Err(errors::termination(UpstreamPhase::Decode)), state));
                }
                state.active_id = Some(id.to_owned());
            }
            if let Some(sequence) = value["sequence_number"].as_u64() {
                if state.last_sequence.is_some_and(|prior| sequence < prior) { state.retire(); return Some((Err(errors::termination(UpstreamPhase::Decode)), state)); }
                state.last_sequence = Some(sequence);
            }
            let mut events: SmallVec<[StreamEvent; 2]> = state.decoder.push(&raw).into();
            // A sent create is normally uncertain delivery. Only an explicit
            // admission rejection can undo that guard; keep the original
            // error so the executor records account health before requesting
            // the SDK's full-history replay on a newly eligible account.
            let rejected_create = state.rejected_create(&value, &events);
            if rejected_create {
                state.input_accepted.store(false, Ordering::Release);
            }
            if !rejected_create && state.continuation && !state.produced && chain_rejected(&value) {
                for event in &mut events {
                    if let StreamEvent::Error(GatewayError::Upstream { diagnostic, .. }) = event {
                        *event = StreamEvent::Error(GatewayError::StaleChain {
                            reason: "upstream no longer holds the previous response on this connection".into(),
                            diagnostic: *diagnostic,
                        });
                    }
                }
            }
            state.produced |= value["type"].as_str().is_some_and(|kind| [".added", ".delta", ".done"].iter().any(|suffix| kind.ends_with(suffix)));
            state.create_unacknowledged &= !state.produced
                && events.iter().all(|event| matches!(event, StreamEvent::Keepalive | StreamEvent::Error(_)));
            if let Err(error) = state.replay.observe(&mut events, Some(&value), &state.binding).await {
                state.retire();
                return Some((Err(error), state));
            }
            state.done = events.iter().any(StreamEvent::is_terminal);
            if state.done && events.iter().any(|event| matches!(event, StreamEvent::Stop(_))) {
                state.complete();
            }
            let chunk = UpstreamChunk { raw, events };
            if state.done && state.lease.is_some() {
                state.connection = None;
                state.lease = None;
            }
            return Some((Ok(chunk), state));
        }
    }).boxed();
    Ok(UpstreamResponse { status: 101, headers: response_headers, body })
}

// Usage details can report work even when the top-level output count is zero.
// Unknown shapes are not evidence that a rejected create did no processing.
fn zero_usage(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Number(tokens) => tokens.as_u64() == Some(0),
        Value::Object(fields) => fields.values().all(zero_usage),
        _ => false,
    }
}
struct WsBody {
    connection: Option<Connection>, lease: Option<Lease>, decoder: StreamDecoder,
    cancel: CancellationToken, deadline: crate::provider::Deadline, replay: Arc<reasoning::ReplayGuard>, binding: reasoning::ReplayBinding,
    done: bool, session: Option<Arc<Session>>, client_frames: Option<super::super::ClientFrames>,
    active_id: Option<String>, prior_id: Option<String>, last_sequence: Option<u64>,
    /// The request continues a socket-local response chain.
    continuation: bool,
    /// The active response already streamed output to the client.
    produced: bool,
    input_accepted: Arc<AtomicBool>,
    /// No response receipt or semantic output was accepted.
    create_unacknowledged: bool,
}
impl WsBody {
    fn rejected_create(&self, value: &Value, events: &[StreamEvent]) -> bool {
        if !self.continuation || !self.create_unacknowledged || self.produced
            || !matches!(value["type"].as_str(), Some("error" | "response.failed"))
        {
            return false;
        }
        // A failed snapshot can contain output even if no delta was streamed.
        // Unknown output shapes are not proof that nothing was accepted.
        if [&value["output"], &value["response"]["output"]].into_iter()
            .any(|output| !output.is_null() && !output.as_array().is_some_and(Vec::is_empty))
            || [&value["usage"], &value["response"]["usage"]].into_iter()
                .any(|usage| !usage.is_null() && !(usage.is_object() && zero_usage(usage)))
        {
            return false;
        }
        events.iter().any(|event| matches!(event,
            StreamEvent::Error(GatewayError::Upstream { class:
                ErrorClass::AuthExpired | ErrorClass::AuthRevoked
                | ErrorClass::QuotaExhausted { .. } | ErrorClass::RateLimited,
                status, diagnostic: Some(evidence), .. })
                if *status != 400 && evidence.phase == UpstreamPhase::WebsocketStream
                    && matches!(evidence.event, Some(UpstreamEvent::Error | UpstreamEvent::ResponseFailed))
                    && matches!(evidence.code.filter(|code| *code != UpstreamErrorCode::Unrecognized).or(evidence.error_type),
                        Some(UpstreamErrorCode::InvalidApiKey | UpstreamErrorCode::TokenExpired
                            | UpstreamErrorCode::TokenRevoked | UpstreamErrorCode::ExpiredToken
                            | UpstreamErrorCode::AccountDeactivated | UpstreamErrorCode::AuthenticationError
                            | UpstreamErrorCode::RateLimitExceeded | UpstreamErrorCode::RateLimitError
                            | UpstreamErrorCode::InsufficientQuota | UpstreamErrorCode::UsageLimitReached
                            | UpstreamErrorCode::UsageNotIncluded | UpstreamErrorCode::BillingHardLimitReached))))
    }
    fn retire(&mut self) {
        self.done = true;
        self.connection = None;
        self.lease = None;
    }
    /// A transport failure before the upstream acknowledged a continuation
    /// means its chain died with the socket: the client must replay in full.
    fn lost(&self, error: ProviderError) -> ProviderError {
        // Output can precede response.created; once any reached the client a
        // full replay would duplicate it, so the transport error stands.
        if self.continuation && self.active_id.is_none() && !self.produced {
            ended("upstream connection ended before it accepted the continuation", error)
        } else { error }
    }
    async fn write(&mut self, frame: Option<Message>) -> Result<(), ProviderError> {
        let socket = &mut self.connection.as_mut().ok_or_else(wire_error)?.socket;
        let disconnect = self.session.as_ref().map(|session| session.disconnect.clone());
        tokio::select! {
            _ = async { match disconnect { Some(token) => token.cancelled().await, None => std::future::pending().await } } => Err(ProviderError::Cancelled),
            result = guarded(&self.cancel, self.deadline, async {
                match frame { Some(frame) => socket.send(frame).await, None => socket.flush().await }
            }) => result?.map_err(websocket_error),
        }
    }
    fn complete(&mut self) {
        let Some(mut connection) = self.connection.take() else { return; };
        connection.last_id = self.active_id.clone();
        if connection.last_id.is_none() { return; }
        if let Some(session) = &self.session {
            let mut state = session.state.lock();
            state.account = Some(connection.binding.account.clone());
        }
        if let Some(lease) = self.lease.take() { lease.release(connection); }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::{Error, error::{CapacityError, ProtocolError, UrlError}};

    #[test]
    fn websocket_error_categories_exclude_raw_error_and_buffer_content() {
        let secret = "fixture-secret https://private.invalid/?token=secret";
        let mut errors = vec![
            (Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, rustls::Error::General(secret.into()))), UpstreamTransportCategory::Tls),
            (Error::ConnectionClosed, UpstreamTransportCategory::Eof),
            (Error::AlreadyClosed, UpstreamTransportCategory::Eof),
            (Error::Protocol(ProtocolError::ResetWithoutClosingHandshake), UpstreamTransportCategory::Eof),
            (Error::Protocol(ProtocolError::WrongHttpMethod), UpstreamTransportCategory::Protocol),
            (Error::Utf8(secret.into()), UpstreamTransportCategory::Protocol),
            (Error::Capacity(CapacityError::MessageTooLong { size: 100, max_size: 1 }), UpstreamTransportCategory::Capacity),
            (Error::WriteBufferFull(Box::new(Message::Text(secret.into()))), UpstreamTransportCategory::Capacity),
            (Error::Url(UrlError::UnableToConnect(secret.into())), UpstreamTransportCategory::ReadFailure),
        ];
        errors.extend([
            (std::io::ErrorKind::UnexpectedEof, UpstreamTransportCategory::Eof),
            (std::io::ErrorKind::ConnectionReset, UpstreamTransportCategory::IoReset),
            (std::io::ErrorKind::ConnectionAborted, UpstreamTransportCategory::IoAborted),
            (std::io::ErrorKind::BrokenPipe, UpstreamTransportCategory::IoBrokenPipe),
            (std::io::ErrorKind::TimedOut, UpstreamTransportCategory::IoTimedOut),
            (std::io::ErrorKind::Other, UpstreamTransportCategory::IoOther),
        ].into_iter().map(|(kind, category)| (Error::Io(std::io::Error::new(kind, secret)), category)));
        for (raw, category) in errors {
            let error = websocket_error(raw);
            let ProviderError::Upstream { class, status, retry_after_ms, diagnostic: Some(diagnostic) } = error else { panic!("missing diagnostic") };
            assert_eq!(class, ErrorClass::Transient);
            assert_eq!(status, 502);
            assert_eq!(diagnostic.transport_category, Some(category));
            assert_eq!(diagnostic.websocket_close_code, None);
            let gateway = GatewayError::Upstream { class, status, retry_after_ms, diagnostic: Some(diagnostic) };
            let failure = crate::ledger::AttemptFailure::from_error(&gateway).unwrap();
            let exported = serde_json::to_string(&failure).unwrap();
            assert_eq!(serde_json::from_str::<crate::ledger::AttemptFailure>(&exported).unwrap(), failure);
            let visible = format!("{diagnostic} {gateway:?} {exported}");
            assert!(!visible.contains(secret));
            assert!(!visible.contains("private.invalid"));
            assert!(!visible.contains("fixture-secret"));
            assert!(diagnostic.to_string().len() < 256);
        }
    }
}
