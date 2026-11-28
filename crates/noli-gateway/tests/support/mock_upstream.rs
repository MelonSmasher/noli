//! Scripted provider upstream: JSON, SSE and WebSocket replies plus faults
//! (status, delay before headers, mid-stream cut, hang), with every request
//! recorded and the end of every response timestamped.
//!
//! Replies are matched on method and path (query ignored). Per route, queued
//! one-shot replies ([`MockUpstream::push`]) are served first in FIFO order,
//! then the route's repeating reply ([`MockUpstream::repeat`]), then the
//! catch-all ([`MockUpstream::fallback`]). Anything else gets
//! `404 {"error":"mock_upstream: unscripted request"}` and is still recorded.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use parking_lot::Mutex;
use tokio::sync::{Notify, Semaphore};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{ConnectionId, ConnectionInfo, LoopbackServer, WAIT, wait_until};

/// Largest request body the mock reads; larger requests get 413.
const MAX_BODY: usize = 64 * 1024 * 1024;

/// One WebSocket data frame, sent by a script or received from the client.
#[derive(Clone, PartialEq, Eq)]
pub enum WsFrame {
    /// UTF-8 text frame.
    Text(String),
    /// Binary frame.
    Binary(Bytes),
}

impl WsFrame {
    fn into_message(self) -> Message {
        match self {
            Self::Text(text) => Message::Text(text.into()),
            Self::Binary(bytes) => Message::Binary(bytes),
        }
    }
}

/// Prints the frame kind and length only: client frames can carry secrets.
impl std::fmt::Debug for WsFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text(text) => write!(f, "Text({} bytes)", text.len()),
            Self::Binary(bytes) => write!(f, "Binary({} bytes)", bytes.len()),
        }
    }
}

/// One step of a scripted WebSocket conversation, run in order after the upgrade.
#[derive(Clone, Debug)]
pub enum WsStep {
    /// Send a data frame.
    Send(WsFrame),
    /// Wait for and record the client's next data frame. A client close ends
    /// the script as [`Outcome::Abandoned`].
    Expect,
    /// Pause before the next step.
    Delay(Duration),
    /// Send a close frame, then record client frames until it closes too.
    Close {
        /// Close code, e.g. 1000.
        code: u16,
        /// Close reason.
        reason: String,
    },
    /// Drop the TCP connection without a close frame ([`Outcome::Cut`]).
    Cut,
    /// Record client frames and keep the socket open until the client leaves
    /// or the server shuts down ([`Outcome::Abandoned`]).
    Hang,
}

/// One Server-Sent Event.
#[derive(Clone, Debug)]
pub struct SseEvent {
    event: Option<String>,
    data: String,
}

impl SseEvent {
    /// An unnamed event (`data:` lines only), as OpenAI chat streams use.
    pub fn data(data: impl Into<String>) -> Self {
        Self {
            event: None,
            data: data.into(),
        }
    }

    /// A named event (`event:` plus `data:`), as Anthropic and Responses streams use.
    pub fn named(event: impl Into<String>, data: impl Into<String>) -> Self {
        Self {
            event: Some(event.into()),
            data: data.into(),
        }
    }

    fn encode(&self) -> Bytes {
        let mut out = String::with_capacity(self.data.len() + 32);
        if let Some(event) = &self.event {
            out.push_str("event: ");
            out.push_str(event);
            out.push('\n');
        }
        for line in self.data.split('\n') {
            out.push_str("data: ");
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
        Bytes::from(out)
    }
}

#[derive(Clone, Copy, Debug)]
enum Stop {
    Cut,
    Hang,
}

#[derive(Clone)]
enum ReplyBody {
    Full(Bytes),
    Stream {
        chunks: Vec<Bytes>,
        gap: Duration,
        gate: Option<Arc<Semaphore>>,
        stop: Option<(usize, Stop)>,
    },
    Hang,
    WebSocket(Vec<WsStep>),
}

/// A scripted response.
#[derive(Clone)]
pub struct Reply {
    status: StatusCode,
    headers: Vec<(HeaderName, HeaderValue)>,
    delay: Duration,
    gate: Option<Arc<Semaphore>>,
    body: ReplyBody,
}

impl Reply {
    fn new(status: StatusCode, content_type: Option<&'static str>, body: ReplyBody) -> Self {
        let headers = content_type
            .map(|value| (header::CONTENT_TYPE, HeaderValue::from_static(value)))
            .into_iter()
            .collect();
        Self {
            status,
            headers,
            delay: Duration::ZERO,
            gate: None,
            body,
        }
    }

    /// A JSON body with `status`; also the shape for status faults such as
    /// `Reply::json(StatusCode::TOO_MANY_REQUESTS, &error).header("retry-after", "7")`.
    pub fn json(status: StatusCode, body: &serde_json::Value) -> Self {
        let bytes = serde_json::to_vec(body).expect("serialize scripted JSON");
        Self::new(
            status,
            Some("application/json"),
            ReplyBody::Full(Bytes::from(bytes)),
        )
    }

    /// Raw bytes with an explicit content type (for non-JSON error pages).
    pub fn bytes(status: StatusCode, content_type: &'static str, body: impl Into<Bytes>) -> Self {
        Self::new(status, Some(content_type), ReplyBody::Full(body.into()))
    }

    /// `200 text/event-stream`; each event is written and flushed as its own chunk.
    pub fn sse(events: impl IntoIterator<Item = SseEvent>) -> Self {
        let chunks = events.into_iter().map(|event| event.encode()).collect();
        Self::new(
            StatusCode::OK,
            Some("text/event-stream"),
            ReplyBody::Stream {
                chunks,
                gap: Duration::ZERO,
                gate: None,
                stop: None,
            },
        )
    }

    /// `200` with raw chunks written one at a time (NDJSON, Gemini arrays, …).
    pub fn chunked(content_type: &'static str, chunks: impl IntoIterator<Item = Bytes>) -> Self {
        let chunks = chunks.into_iter().collect();
        Self::new(
            StatusCode::OK,
            Some(content_type),
            ReplyBody::Stream {
                chunks,
                gap: Duration::ZERO,
                gate: None,
                stop: None,
            },
        )
    }

    /// Never sends response headers; holds the request until the client
    /// disconnects or the server shuts down.
    pub fn hang() -> Self {
        Self::new(StatusCode::OK, None, ReplyBody::Hang)
    }

    /// Accepts a WebSocket upgrade and runs `steps`. If the steps run out
    /// without a `Close`/`Cut`/`Hang`, the mock closes normally (1000).
    /// A request that is not a valid upgrade gets axum's rejection.
    pub fn websocket(steps: impl IntoIterator<Item = WsStep>) -> Self {
        Self::new(
            StatusCode::SWITCHING_PROTOCOLS,
            None,
            ReplyBody::WebSocket(steps.into_iter().collect()),
        )
    }

    /// Replaces the status code. Ignored for WebSocket replies.
    pub fn status(mut self, status: StatusCode) -> Self {
        self.status = status;
        self
    }

    /// Appends a response header.
    ///
    /// # Panics
    /// If `name` or `value` is not a valid header.
    pub fn header(mut self, name: &str, value: &str) -> Self {
        let name = HeaderName::try_from(name).expect("scripted header name");
        let value = HeaderValue::try_from(value).expect("scripted header value");
        if name == header::CONTENT_TYPE {
            self.headers
                .retain(|(existing, _)| *existing != header::CONTENT_TYPE);
        }
        self.headers.push((name, value));
        self
    }

    /// Waits this long after reading the request before sending headers.
    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// Waits for one permit from `gate` after reading the request, before any
    /// delay. Unlike `delay`, the reply is held until the test releases it, so
    /// a loaded machine cannot let it through early.
    pub fn gate(mut self, gate: Arc<Semaphore>) -> Self {
        self.gate = Some(gate);
        self
    }

    /// For streams: waits this long between consecutive chunks.
    ///
    /// # Panics
    /// If this is not an `sse`/`chunked` reply.
    pub fn chunk_gap(mut self, gap: Duration) -> Self {
        match &mut self.body {
            ReplyBody::Stream { gap: current, .. } => *current = gap,
            _ => panic!("chunk_gap applies to sse/chunked replies only"),
        }
        self
    }

    /// For streams: each chunk waits for one permit from `gate`, as [`Self::gate`]
    /// does for the whole reply. The test paces the chunks, so a loaded machine
    /// cannot stretch the interval between them the way it can a `chunk_gap`.
    ///
    /// # Panics
    /// If this is not an `sse`/`chunked` reply.
    pub fn chunk_gate(mut self, gate: Arc<Semaphore>) -> Self {
        match &mut self.body {
            ReplyBody::Stream { gate: current, .. } => *current = Some(gate),
            _ => panic!("chunk_gate applies to sse/chunked replies only"),
        }
        self
    }

    /// For streams: sends the first `chunks` chunks, then aborts the
    /// connection without a terminating chunk (a mid-stream cut).
    ///
    /// # Panics
    /// If this is not an `sse`/`chunked` reply.
    pub fn cut_after(self, chunks: usize) -> Self {
        self.stop_after(chunks, Stop::Cut)
    }

    /// For streams: sends the first `chunks` chunks, then stays silent with
    /// the response open until the client leaves or the server shuts down.
    ///
    /// # Panics
    /// If this is not an `sse`/`chunked` reply.
    pub fn hang_after(self, chunks: usize) -> Self {
        self.stop_after(chunks, Stop::Hang)
    }

    fn stop_after(mut self, chunks: usize, kind: Stop) -> Self {
        match &mut self.body {
            ReplyBody::Stream { stop, .. } => *stop = Some((chunks, kind)),
            _ => panic!("cut_after/hang_after apply to sse/chunked replies only"),
        }
        self
    }
}

impl std::fmt::Debug for Reply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let body = match &self.body {
            ReplyBody::Full(bytes) => format!("Full({} bytes)", bytes.len()),
            ReplyBody::Stream { chunks, stop, .. } => {
                format!("Stream({} chunks, stop {stop:?})", chunks.len())
            }
            ReplyBody::Hang => "Hang".to_owned(),
            ReplyBody::WebSocket(steps) => format!("WebSocket({} steps)", steps.len()),
        };
        f.debug_struct("Reply")
            .field("status", &self.status)
            .field(
                "headers",
                &self
                    .headers
                    .iter()
                    .map(|(name, _)| name)
                    .collect::<Vec<_>>(),
            )
            .field("delay", &self.delay)
            .field("gated", &self.gate.is_some())
            .field("body", &body)
            .finish()
    }
}

/// How a response ended, from the mock's side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every scripted byte or frame was handed to the server, and a WebSocket
    /// script finished its close handshake.
    Completed,
    /// The script cut the connection on purpose.
    Cut,
    /// The response ended early because the client went away or the server
    /// shut down: a dropped delay/hang, an unfinished stream or WebSocket.
    Abandoned,
}

/// When and how a recorded exchange ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResponseEnd {
    /// When the mock observed the end.
    pub at: Instant,
    /// How it ended.
    pub outcome: Outcome,
}

/// A request as the mock received it. `Debug` prints header names and body
/// lengths, never values.
#[derive(Clone)]
pub struct RecordedRequest {
    /// Position in [`MockUpstream::requests`].
    pub index: usize,
    /// TCP connection the request arrived on.
    pub connection: ConnectionId,
    /// When the request body had been read.
    pub received_at: Instant,
    /// HTTP method.
    pub method: Method,
    /// Path without the query.
    pub path: String,
    /// Raw query string, if any.
    pub query: Option<String>,
    /// Request headers exactly as received.
    pub headers: HeaderMap,
    /// Request body bytes.
    pub body: Bytes,
    /// Data frames the client sent on an upgraded WebSocket, in order.
    pub ws_received: Vec<WsFrame>,
    /// Set once the response has ended.
    pub end: Option<ResponseEnd>,
}

impl RecordedRequest {
    /// A header value as UTF-8, if present and valid.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// The body parsed as JSON.
    ///
    /// # Panics
    /// If the body is not JSON.
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).expect("recorded body is JSON")
    }
}

impl std::fmt::Debug for RecordedRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordedRequest")
            .field("index", &self.index)
            .field("connection", &self.connection)
            .field("method", &self.method)
            .field("path", &self.path)
            .field("query_len", &self.query.as_ref().map(String::len))
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("body_len", &self.body.len())
            .field("ws_received", &self.ws_received)
            .field("end", &self.end)
            .finish()
    }
}

type Route = (Method, String);

#[derive(Default)]
struct Script {
    queued: HashMap<Route, VecDeque<Reply>>,
    repeating: HashMap<Route, Reply>,
    fallback: Option<Reply>,
}

struct UpstreamState {
    script: Mutex<Script>,
    requests: Mutex<Vec<RecordedRequest>>,
    changed: Notify,
    shutdown: CancellationToken,
}

impl UpstreamState {
    fn next_reply(&self, method: &Method, path: &str) -> Reply {
        let mut script = self.script.lock();
        let route = (method.clone(), path.to_owned());
        if let Some(reply) = script.queued.get_mut(&route).and_then(VecDeque::pop_front) {
            return reply;
        }
        if let Some(reply) = script.repeating.get(&route).or(script.fallback.as_ref()) {
            return reply.clone();
        }
        Reply::json(
            StatusCode::NOT_FOUND,
            &serde_json::json!({ "error": "mock_upstream: unscripted request" }),
        )
    }

    fn record(&self, mut request: RecordedRequest) -> usize {
        let index = {
            let mut requests = self.requests.lock();
            request.index = requests.len();
            requests.push(request);
            requests.len() - 1
        };
        self.changed.notify_waiters();
        index
    }

    fn push_ws(&self, index: usize, frame: WsFrame) {
        if let Some(request) = self.requests.lock().get_mut(index) {
            request.ws_received.push(frame);
        }
        self.changed.notify_waiters();
    }

    fn finish(&self, index: usize, outcome: Outcome) {
        if let Some(request) = self.requests.lock().get_mut(index) {
            request.end.get_or_insert(ResponseEnd {
                at: Instant::now(),
                outcome,
            });
        }
        self.changed.notify_waiters();
    }
}

/// Records the response end when dropped, as [`Outcome::Abandoned`] unless
/// the script set another outcome first.
struct EndGuard {
    state: Arc<UpstreamState>,
    index: usize,
    outcome: Outcome,
}

impl Drop for EndGuard {
    fn drop(&mut self) {
        self.state.finish(self.index, self.outcome);
    }
}

/// `false` if the server began shutting down first.
async fn pause(duration: Duration, shutdown: &CancellationToken) -> bool {
    tokio::select! {
        () = tokio::time::sleep(duration) => true,
        () = shutdown.cancelled() => false,
    }
}

/// Takes one permit for good; `false` if the server began shutting down first.
async fn admit(gate: &Semaphore, shutdown: &CancellationToken) -> bool {
    tokio::select! {
        permit = gate.acquire() => {
            permit.expect("mock gate stays open").forget();
            true
        }
        () = shutdown.cancelled() => false,
    }
}

fn shutting_down() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "mock_upstream: shutting down",
    )
        .into_response()
}

async fn handle(
    State(state): State<Arc<UpstreamState>>,
    ConnectInfo(ConnectionInfo(connection)): ConnectInfo<ConnectionInfo>,
    request: Request,
) -> Response {
    let (mut parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let reply = state.next_reply(&parts.method, parts.uri.path());
    let index = state.record(RecordedRequest {
        index: 0,
        connection,
        received_at: Instant::now(),
        method: parts.method.clone(),
        path: parts.uri.path().to_owned(),
        query: parts.uri.query().map(str::to_owned),
        headers: parts.headers.clone(),
        body,
        ws_received: Vec::new(),
        end: None,
    });
    let mut guard = EndGuard {
        state: Arc::clone(&state),
        index,
        outcome: Outcome::Abandoned,
    };

    if let Some(gate) = &reply.gate
        && !admit(gate, &state.shutdown).await
    {
        return shutting_down();
    }
    if !reply.delay.is_zero() && !pause(reply.delay, &state.shutdown).await {
        return shutting_down();
    }
    let body = match reply.body {
        ReplyBody::Full(bytes) => {
            guard.outcome = Outcome::Completed;
            Body::from(bytes)
        }
        ReplyBody::Stream {
            mut chunks,
            gap,
            gate,
            stop,
        } => {
            if let Some((limit, _)) = stop {
                chunks.truncate(limit);
            }
            stream_body(StreamCursor {
                chunks: chunks.into_iter(),
                gap,
                gate,
                stop: stop.map(|(_, kind)| kind),
                sent_any: false,
                done: false,
                shutdown: state.shutdown.clone(),
                guard,
            })
        }
        ReplyBody::Hang => {
            state.shutdown.cancelled().await;
            return shutting_down();
        }
        ReplyBody::WebSocket(steps) => {
            let upgrade = match <WebSocketUpgrade as FromRequestParts<_>>::from_request_parts(
                &mut parts, &state,
            )
            .await
            {
                Ok(upgrade) => upgrade,
                Err(rejection) => {
                    guard.outcome = Outcome::Completed;
                    return rejection.into_response();
                }
            };
            let mut response =
                upgrade.on_upgrade(move |socket| run_websocket(socket, steps, guard));
            response.headers_mut().extend(reply.headers);
            return response;
        }
    };
    let mut response = Response::new(body);
    *response.status_mut() = reply.status;
    response.headers_mut().extend(reply.headers);
    response
}

struct StreamCursor {
    chunks: std::vec::IntoIter<Bytes>,
    gap: Duration,
    gate: Option<Arc<Semaphore>>,
    stop: Option<Stop>,
    sent_any: bool,
    done: bool,
    shutdown: CancellationToken,
    guard: EndGuard,
}

fn stream_body(cursor: StreamCursor) -> Body {
    Body::from_stream(futures::stream::unfold(cursor, |mut cursor| async move {
        if cursor.done {
            return None;
        }
        let Some(chunk) = cursor.chunks.next() else {
            cursor.done = true;
            match cursor.stop {
                None => {
                    cursor.guard.outcome = Outcome::Completed;
                    drop(cursor.guard);
                    return None;
                }
                Some(Stop::Cut) => cursor.guard.outcome = Outcome::Cut,
                Some(Stop::Hang) => cursor.shutdown.cancelled().await,
            }
            // Yield once so hyper flushes the headers and chunks already
            // buffered; the error then aborts the connection, so the client
            // sees a truncated body.
            tokio::task::yield_now().await;
            return Some((
                Err(io::Error::other(
                    "mock_upstream: stream ended without completing",
                )),
                cursor,
            ));
        };
        if cursor.sent_any && !cursor.gap.is_zero() && !pause(cursor.gap, &cursor.shutdown).await {
            cursor.done = true;
            return Some((
                Err(io::Error::other("mock_upstream: shutting down")),
                cursor,
            ));
        }
        if let Some(gate) = &cursor.gate
            && !admit(gate, &cursor.shutdown).await
        {
            cursor.done = true;
            return Some((
                Err(io::Error::other("mock_upstream: shutting down")),
                cursor,
            ));
        }
        cursor.sent_any = true;
        Some((Ok(chunk), cursor))
    }))
}

/// Next client data frame (recorded), or `None` once the client closes,
/// errors, or the server shuts down. Control frames are skipped.
async fn recv_data(socket: &mut WebSocket, guard: &EndGuard) -> Option<WsFrame> {
    loop {
        let message = tokio::select! {
            message = socket.recv() => message,
            () = guard.state.shutdown.cancelled() => return None,
        };
        let frame = match message? {
            Ok(Message::Text(text)) => WsFrame::Text(text.as_str().to_owned()),
            Ok(Message::Binary(bytes)) => WsFrame::Binary(bytes),
            Ok(Message::Ping(_) | Message::Pong(_)) => continue,
            Ok(Message::Close(_)) | Err(_) => return None,
        };
        guard.state.push_ws(guard.index, frame.clone());
        return Some(frame);
    }
}

async fn run_websocket(mut socket: WebSocket, steps: Vec<WsStep>, mut guard: EndGuard) {
    let mut close = (1000, String::new());
    // Delay still reads the socket to observe disconnects. Data frames it
    // records must remain available to subsequent Expect steps.
    let mut pending_frames = 0usize;
    for step in steps {
        match step {
            WsStep::Send(frame) => {
                if socket.send(frame.into_message()).await.is_err() {
                    return;
                }
            }
            WsStep::Expect => {
                if pending_frames > 0 {
                    pending_frames -= 1;
                } else if recv_data(&mut socket, &guard).await.is_none() {
                    return;
                }
            }
            WsStep::Delay(duration) => {
                let delay = tokio::time::sleep(duration);
                tokio::pin!(delay);
                loop {
                    tokio::select! {
                        () = &mut delay => break,
                        frame = recv_data(&mut socket, &guard) => {
                            if frame.is_none() {
                                return;
                            }
                            pending_frames += 1;
                        }
                    }
                }
            }
            WsStep::Close { code, reason } => {
                close = (code, reason);
                break;
            }
            WsStep::Cut => {
                guard.outcome = Outcome::Cut;
                return;
            }
            WsStep::Hang => {
                while recv_data(&mut socket, &guard).await.is_some() {}
                return;
            }
        }
    }
    let frame = CloseFrame {
        code: close.0,
        reason: close.1.into(),
    };
    if socket.send(Message::Close(Some(frame))).await.is_err() {
        return;
    }
    // Finish the close handshake; frames the client still sends are recorded.
    let drained = tokio::time::timeout(WAIT, async {
        while recv_data(&mut socket, &guard).await.is_some() {}
    })
    .await;
    if drained.is_ok() && !guard.state.shutdown.is_cancelled() {
        guard.outcome = Outcome::Completed;
    }
}

/// Scripted upstream on `127.0.0.1:<ephemeral>`. Dropping it stops the
/// server; [`Self::shutdown`] also waits until every connection is closed.
pub struct MockUpstream {
    server: LoopbackServer,
    state: Arc<UpstreamState>,
}

impl MockUpstream {
    /// Starts an empty script: every request gets the unscripted 404 until
    /// replies are added.
    pub async fn start() -> Self {
        let shutdown = CancellationToken::new();
        let state = Arc::new(UpstreamState {
            script: Mutex::default(),
            requests: Mutex::default(),
            changed: Notify::new(),
            shutdown: shutdown.clone(),
        });
        let router_state = Arc::clone(&state);
        let server = LoopbackServer::start(shutdown, move |_| {
            Router::new().fallback(handle).with_state(router_state)
        })
        .await;
        Self { server, state }
    }

    /// Connection lifetimes, addresses and shutdown.
    pub fn server(&self) -> &LoopbackServer {
        &self.server
    }

    /// `http://127.0.0.1:<port>`: the base URL to configure as the provider endpoint.
    pub fn base_url(&self) -> String {
        self.server.url("")
    }

    /// Queues a one-shot reply for `method path`.
    pub fn push(&self, method: Method, path: &str, reply: Reply) {
        self.state
            .script
            .lock()
            .queued
            .entry((method, path.to_owned()))
            .or_default()
            .push_back(reply);
    }

    /// Serves `reply` for `method path` whenever its queue is empty.
    pub fn repeat(&self, method: Method, path: &str, reply: Reply) {
        self.state
            .script
            .lock()
            .repeating
            .insert((method, path.to_owned()), reply);
    }

    /// Serves `reply` for any request no route scripts (for recording
    /// whatever a client sends).
    pub fn fallback(&self, reply: Reply) {
        self.state.script.lock().fallback = Some(reply);
    }

    /// Every request received so far, in arrival order.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state.requests.lock().clone()
    }

    /// Waits until at least `count` requests have arrived and returns all of them.
    ///
    /// # Panics
    /// If fewer arrive within [`WAIT`].
    pub async fn wait_requests(&self, count: usize) -> Vec<RecordedRequest> {
        wait_until(&self.state.changed, || {
            let requests = self.state.requests.lock();
            (requests.len() >= count).then(|| requests.clone())
        })
        .await
        .unwrap_or_else(|| {
            panic!(
                "expected {count} requests within {WAIT:?}, got {}",
                self.requests().len()
            )
        })
    }

    /// Waits until the response to request `index` has ended.
    ///
    /// # Panics
    /// If it is still running after [`WAIT`].
    pub async fn wait_end(&self, index: usize) -> ResponseEnd {
        wait_until(&self.state.changed, || {
            self.state
                .requests
                .lock()
                .get(index)
                .and_then(|request| request.end)
        })
        .await
        .unwrap_or_else(|| panic!("response {index} still running after {WAIT:?}"))
    }

    /// Stops the server and waits for every connection to close.
    pub async fn shutdown(&self) {
        self.server.shutdown().await;
    }
}

impl std::fmt::Debug for MockUpstream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockUpstream")
            .field("server", &self.server)
            .field("requests", &self.state.requests.lock().len())
            .finish()
    }
}
