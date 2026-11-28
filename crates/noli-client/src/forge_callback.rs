//! Private native-device ingress for the owner's GitLab PKCE broker.
//!
//! Bind the exact registration before asking the owner to begin authorization.
//! Keep the binding owned by the authenticated controller operation while that
//! request is pending. Once its targeted challenge arrives, verify its redirect
//! against `registered_redirect`, extract its unique expected state, start
//! `wait`, and only then open the browser. Binding needs no state or credentials.
//!
//! The native operation forwards the untouched query through one pinned RPC
//! connection. Only device approval text and terminal state reach its webview.
//! A successful local callback is not evidence that account installation or
//! live-provider authorization succeeded.
//!
//! Dropping an unarmed binding closes its listener. Dropping a running wait
//! closes the listener and aborts its owned connection tasks. To await cleanup,
//! cancel its handle/controller lifetime and await `wait`; all connection tasks
//! are then joined before it returns. No detached listener task is created.
//! Closing shuts the listening socket down first, so a descriptor copy held by
//! a concurrent child spawn cannot keep the registered port busy (Linux).
//! macOS keeps that copy listening until the child execs, so binding retries an
//! occupied registration for a bounded grace before reporting it busy.

use std::{fmt, net::{Ipv4Addr, SocketAddrV4}, sync::Arc, time::Duration};

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode, header::{self, HeaderValue}};
use http_body_util::Full;
use hyper::{body::Incoming, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use parking_lot::Mutex;
use subtle::ConstantTimeEq;
use tokio::{net::{TcpListener, TcpStream}, sync::oneshot, task::JoinSet, time::Instant};
use tokio_util::sync::CancellationToken;
use url::Url;
use zeroize::Zeroizing;

type Result<T, E = ForgeCallbackError> = std::result::Result<T, E>;

const MAX_QUERY_BYTES: usize = 16 * 1024;
const MAX_HEADER_BYTES: usize = 32 * 1024;
const MAX_CONNECTIONS: usize = 8;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_LIFETIME: Duration = Duration::from_secs(900);
/// A predecessor's closed listener can keep the registered port bound for a
/// moment: a child that another thread is spawning holds a copy of every open
/// descriptor until its exec, and macOS cannot shut a listening copy down.
/// Binding retries an occupied port this long before reporting it busy.
const BUSY_GRACE: Duration = Duration::from_secs(2);
const BUSY_RETRY_MAX: Duration = Duration::from_millis(250);

/// Fixed diagnostics. Never attach parser, URL, HTTP or provider text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ForgeCallbackError {
    #[error("Register a canonical HTTP 127.0.0.1 callback with an explicit nonzero port and no query or fragment.")]
    InvalidRegistration,
    #[error("The registered callback port is already in use.")]
    Busy,
    #[error("The native callback listener is unavailable.")]
    Unavailable,
    #[error("The native callback listener exhausted the available file descriptors.")]
    ResourceExhausted,
    #[error("The sign-in callback was cancelled.")]
    Cancelled,
    #[error("The sign-in callback timed out.")]
    TimedOut,
    #[error("The expected callback state or lifetime is invalid.")]
    InvalidExpectation,
}

fn callback_io_error(error: std::io::Error) -> ForgeCallbackError {
    match error.raw_os_error() {
        Some(_) if noli_platform::os_error::is_resource_exhausted(&error) => ForgeCallbackError::ResourceExhausted,
        _ if error.kind() == std::io::ErrorKind::AddrInUse => ForgeCallbackError::Busy,
        _ => ForgeCallbackError::Unavailable,
    }
}

fn callback_failure(error: ForgeCallbackError) -> noli_ui_api::ForgeLoginFailureReason {
    use noli_ui_api::ForgeLoginFailureReason as Reason;
    match error {
        ForgeCallbackError::InvalidRegistration => Reason::InvalidConfiguration,
        ForgeCallbackError::Busy => Reason::CallbackBusy,
        ForgeCallbackError::ResourceExhausted => Reason::CallbackResourceExhausted,
        ForgeCallbackError::Unavailable => Reason::CallbackUnavailable,
        ForgeCallbackError::Cancelled => Reason::Cancelled,
        ForgeCallbackError::TimedOut => Reason::Expired,
        ForgeCallbackError::InvalidExpectation => Reason::InvalidCallback,
    }
}

pub(crate) struct ForgeCallbackHandoff {
    pub(crate) redirect_uri: Zeroizing<String>,
    pub(crate) raw_query: Zeroizing<String>,
}
impl fmt::Debug for ForgeCallbackHandoff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ForgeCallbackHandoff([redacted])") }
}

/// Keep this handle alongside the running wait. Cancellation is not complete
/// until the caller awaits that wait, which drains all accepted connections.
#[derive(Clone)]
pub(crate) struct ForgeCallbackCancel(CancellationToken);
impl ForgeCallbackCancel { pub(crate) fn cancel(&self) { self.0.cancel(); } }
impl fmt::Debug for ForgeCallbackCancel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ForgeCallbackCancel([redacted])") }
}

#[cfg(feature = "test-support")]
#[derive(Clone, Default)]
struct CallbackCleanupBarrier {
    accepted: CancellationToken,
    entered: CancellationToken,
    release: CancellationToken,
}

/// The bound callback socket. Every process spawn copies all open descriptors
/// until its exec, and another thread may spawn at any time, so closing our
/// descriptor alone can leave the socket listening on the registered port.
/// Shutting it down stops listening for every copy. Linux supports this for
/// listening sockets; macOS reports `ENOTCONN` and keeps the plain close.
/// Windows children inherit no sockets (std creates them non-inheritable),
/// and the shutdown likewise reports `WSAENOTCONN` there.
struct CallbackListener(TcpListener);
impl Drop for CallbackListener {
    fn drop(&mut self) {
        let _ = socket2::SockRef::from(&self.0).shutdown(std::net::Shutdown::Both);
    }
}

pub(crate) struct BoundForgeCallback {
    redirect: Zeroizing<String>,
    parsed: Url,
    listener: Option<CallbackListener>,
    cancel: CancellationToken,
    #[cfg(feature = "test-support")]
    cleanup_barrier: Option<Arc<Mutex<Option<CallbackCleanupBarrier>>>>,
}
impl fmt::Debug for BoundForgeCallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("BoundForgeCallback([redacted])") }
}
impl Drop for BoundForgeCallback {
    fn drop(&mut self) { self.cancel.cancel(); self.listener.take(); }
}

impl BoundForgeCallback {
    pub(crate) async fn bind(registered_redirect: Zeroizing<String>) -> Result<Self> {
        let parsed = registration(&registered_redirect)?;
        let port = parsed.port().ok_or(ForgeCallbackError::InvalidRegistration)?;
        let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
        let give_up = Instant::now() + BUSY_GRACE;
        let mut delay = Duration::from_millis(5);
        let listener = loop {
            match TcpListener::bind(address).await {
                Ok(listener) => break listener,
                Err(error) if error.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < give_up => {
                    tokio::time::sleep_until((Instant::now() + delay).min(give_up)).await;
                    delay = (delay * 2).min(BUSY_RETRY_MAX);
                },
                Err(error) => return Err(callback_io_error(error)),
            }
        };
        Ok(Self { redirect: registered_redirect, parsed, listener: Some(CallbackListener(listener)), cancel: CancellationToken::new(),
            #[cfg(feature = "test-support")]
            cleanup_barrier: None,
        })
    }

    pub(crate) fn registered_redirect(&self) -> &str { &self.redirect }
    pub(crate) fn cancel_handle(&self) -> ForgeCallbackCancel { ForgeCallbackCancel(self.cancel.clone()) }

    /// Cancels an unarmed binding and closes its socket immediately. A running
    /// wait is owned by its future; use its previously obtained cancellation
    /// handle and await that future instead.
    pub(crate) fn cancel(&mut self) { self.cancel.cancel(); self.listener.take(); }

    pub(crate) async fn wait(mut self, expected_state: Zeroizing<String>, controller_lifetime: &CancellationToken,
        deadline: Instant) -> Result<ForgeCallbackHandoff>
    {
        if self.cancel.is_cancelled() || controller_lifetime.is_cancelled() { return Err(ForgeCallbackError::Cancelled); }
        if deadline <= Instant::now() { return Err(ForgeCallbackError::TimedOut); }
        if deadline.saturating_duration_since(Instant::now()) > MAX_LIFETIME
            || !bounded_graphic(&expected_state, 128)
        { return Err(ForgeCallbackError::InvalidExpectation); }
        let listener = self.listener.take().ok_or(ForgeCallbackError::Cancelled)?;
        let shared = Arc::new(CallbackState {
            redirect: self.redirect.clone(), path: self.parsed.path().to_owned(), authority: self.parsed.authority().to_owned(),
            expected: Mutex::new(Some(expected_state)), cancel: self.cancel.child_token(),
            controller: controller_lifetime.clone(), deadline,
        });
        let mut connections = JoinSet::new();
        let result = loop {
            tokio::select! {
                biased;
                _ = controller_lifetime.cancelled() => break Err(ForgeCallbackError::Cancelled),
                _ = self.cancel.cancelled() => break Err(ForgeCallbackError::Cancelled),
                _ = tokio::time::sleep_until(deadline) => break Err(ForgeCallbackError::TimedOut),
                completed = connections.join_next(), if !connections.is_empty() => {
                    match completed {
                        Some(Ok(Some(handoff))) => break Ok(handoff),
                        Some(Ok(None)) => {},
                        _ => break Err(ForgeCallbackError::Unavailable),
                    }
                },
                accepted = listener.0.accept() => {
                    let (socket, peer) = match accepted {
                        Ok(accepted) => accepted,
                        Err(error) => break Err(callback_io_error(error)),
                    };
                    // Never queue unbounded work behind slow local requests.
                    if peer.ip() != std::net::IpAddr::V4(Ipv4Addr::LOCALHOST) || connections.len() >= MAX_CONNECTIONS {
                        drop(socket);
                        continue;
                    }
                    connections.spawn(connection(socket, shared.clone()));
                    #[cfg(feature = "test-support")]
                    if let Some(barrier) = self.cleanup_barrier.as_ref().and_then(|barrier| barrier.lock().clone()) {
                        barrier.accepted.cancel();
                    }
                },
            }
        };
        #[cfg(feature = "test-support")]
        {
            let barrier = self.cleanup_barrier.as_ref().and_then(|barrier| barrier.lock().clone());
            if let Some(barrier) = barrier {
                barrier.entered.cancel();
                barrier.release.cancelled().await;
            }
        }
        // The winning connection has attempted its bounded browser response.
        // All other children, including stalled headers/writes, are cancelled
        // and joined before exposing the private callback to the controller.
        drop(listener);
        shared.cancel.cancel();
        shared.expected.lock().take();
        connections.abort_all();
        while connections.join_next().await.is_some() {}
        if self.cancel.is_cancelled() || controller_lifetime.is_cancelled() { return Err(ForgeCallbackError::Cancelled); }
        if Instant::now() >= deadline { return Err(ForgeCallbackError::TimedOut); }
        result
    }
}

struct CallbackState {
    redirect: Zeroizing<String>,
    path: String,
    authority: String,
    expected: Mutex<Option<Zeroizing<String>>>,
    cancel: CancellationToken,
    controller: CancellationToken,
    deadline: Instant,
}

async fn connection(socket: TcpStream, shared: Arc<CallbackState>) -> Option<ForgeCallbackHandoff> {
    // Each connection carries at most one request. The handoff is returned only
    // after HTTP completion or its bounded timeout, so cleanup cannot race the
    // winning response's write. HTTP failure never logs or prints its URI.
    let (sender, mut receiver) = oneshot::channel();
    let sender = Arc::new(Mutex::new(Some(sender)));
    let deadline = shared.deadline.min(Instant::now() + REQUEST_TIMEOUT);
    let service = service_fn(move |request| {
        let shared = shared.clone(); let sender = sender.clone();
        async move { Ok::<_, std::convert::Infallible>(handle(request, &shared, &sender)) }
    });
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder.keep_alive(false).max_headers(16).max_buf_size(MAX_HEADER_BYTES)
        .timer(TokioTimer::new()).header_read_timeout(REQUEST_TIMEOUT);
    let _ = tokio::time::timeout_at(deadline, builder.serve_connection(TokioIo::new(socket), service)).await;
    receiver.try_recv().ok()
}

fn handle(request: Request<Incoming>, shared: &CallbackState,
    sender: &Mutex<Option<oneshot::Sender<ForgeCallbackHandoff>>>) -> Response<Full<Bytes>>
{
    if request.method() != Method::GET { return reply(StatusCode::METHOD_NOT_ALLOWED, false); }
    let uri = request.uri();
    if uri.scheme().is_some() || uri.authority().is_some() || uri.path() != shared.path
        || uri.path_and_query().is_some_and(|target| target.as_str().contains('#'))
    { return reply(StatusCode::BAD_REQUEST, false); }
    let headers = request.headers();
    if headers.get_all(header::HOST).iter().count() != 1
        || headers.get(header::HOST).and_then(|value| value.to_str().ok()) != Some(shared.authority.as_str())
        || headers.contains_key(header::TRANSFER_ENCODING)
        || headers.get(header::CONTENT_LENGTH).is_some_and(|value| value.to_str().ok() != Some("0"))
    { return reply(StatusCode::BAD_REQUEST, false); }
    let Some(raw_query) = uri.query() else { return reply(StatusCode::BAD_REQUEST, false); };
    if raw_query.len() > MAX_QUERY_BYTES { return reply(StatusCode::URI_TOO_LONG, false); }
    let Some(state) = callback_state(raw_query) else { return reply(StatusCode::BAD_REQUEST, false); };
    let mut expected = shared.expected.lock();
    if shared.cancel.is_cancelled() || shared.controller.is_cancelled() || Instant::now() >= shared.deadline {
        expected.take();
        return reply(StatusCode::GONE, false);
    }
    let Some(value) = expected.as_ref() else { return reply(StatusCode::GONE, false); };
    if !bool::from(state.as_bytes().ct_eq(value.as_bytes())) { return reply(StatusCode::BAD_REQUEST, false); }
    // Validate everything before taking state. Wrong traffic cannot consume a
    // valid flow, and concurrent duplicates cannot both produce a handoff.
    let Some(sender) = sender.lock().take() else { return reply(StatusCode::GONE, false); };
    expected.take();
    let handoff = ForgeCallbackHandoff {
        redirect_uri: shared.redirect.clone(), raw_query: Zeroizing::new(raw_query.to_owned()),
    };
    if sender.send(handoff).is_err() { return reply(StatusCode::GONE, false); }
    reply(StatusCode::OK, true)
}

fn callback_state(query: &str) -> Option<Zeroizing<String>> {
    if query.is_empty() || query.len() > MAX_QUERY_BYTES { return None; }
    let bytes = query.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'%' && (bytes.get(index + 1).is_none_or(|byte| !byte.is_ascii_hexdigit())
            || bytes.get(index + 2).is_none_or(|byte| !byte.is_ascii_hexdigit())) { return None; }
    }
    let mut seen = 0_u8;
    let mut state = None; let mut code = None; let mut error = None;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=')?;
        let key = decode_query(key)?;
        let field = match key.as_str() {
            "state" => 1, "code" => 2, "error" => 4,
            "error_description" => 8, "error_uri" => 16,
            _ => return None,
        };
        if seen & field != 0 { return None; }
        seen |= field;
        // Values may include a private code; retain decoded allocations only in
        // zeroizing buffers. The original raw query, not these values, is sent.
        let value = decode_query(value)?;
        match field {
            1 => state = Some(value),
            2 => code = Some(value),
            4 => error = Some(value),
            _ => {},
        }
    }
    let state = state.filter(|value| bounded_graphic(value, 128))?;
    match (code, error) {
        (Some(code), None) if bounded_graphic(&code, 8192) => Some(state),
        (None, Some(error)) if bounded_graphic(&error, 256) => Some(state),
        _ => None,
    }
}

fn decode_query(value: &str) -> Option<Zeroizing<String>> {
    let plus = value.contains('+').then(|| Zeroizing::new(value.replace('+', " ")));
    let text = plus.as_ref().map_or(value, |text| text.as_str());
    let decoded = percent_encoding::percent_decode_str(text).decode_utf8().ok()?;
    Some(Zeroizing::new(decoded.into_owned()))
}

fn registration(text: &str) -> Result<Url> {
    if text.is_empty() || text.len() > 4096 || text.contains('\\') || text.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(ForgeCallbackError::InvalidRegistration);
    }
    let parsed = Url::parse(text).map_err(|_| ForgeCallbackError::InvalidRegistration)?;
    if parsed.scheme() != "http" || parsed.host_str() != Some("127.0.0.1")
        || !parsed.username().is_empty() || parsed.password().is_some()
        || parsed.query().is_some() || parsed.fragment().is_some()
        || parsed.port().is_none_or(|port| port == 0) || parsed.as_str() != text
    { return Err(ForgeCallbackError::InvalidRegistration); }
    Ok(parsed)
}
fn bounded_graphic(value: &str, maximum: usize) -> bool {
    !value.is_empty() && value.len() <= maximum && value.bytes().all(|byte| byte.is_ascii_graphic())
}
fn reply(status: StatusCode, accepted: bool) -> Response<Full<Bytes>> {
    let body: &'static [u8] = if accepted { b"Sign-in callback received. Return to Noli." } else { b"Sign-in callback rejected." };
    let mut response = Response::new(Full::new(Bytes::from_static(body)));
    *response.status_mut() = status;
    for (key, value) in [(header::CONTENT_TYPE, "text/plain; charset=utf-8"), (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"), (header::CONNECTION, "close")] {
        response.headers_mut().insert(key, HeaderValue::from_static(value));
    }
    response
}

/// One native operation, owned by its webview and machine. The worker keeps a
/// sender for exactly one RPC connection, never the reconnecting supervisor.
pub(crate) struct NativeForgeLogin {
    cancel: CancellationToken,
    updates: tokio::sync::watch::Receiver<noli_ui_api::ForgeLoginView>,
    completed: CancellationToken,
    #[cfg(feature = "test-support")]
    cleanup_barrier: Arc<Mutex<Option<CallbackCleanupBarrier>>>,
}
impl Drop for NativeForgeLogin {
    fn drop(&mut self) { self.cancel.cancel(); }
}
impl NativeForgeLogin {
    pub(crate) fn start<F, Fut>(
        connection: crate::connection::PinnedConnection,
        request: noli_ui_api::ForgeLoginBegin,
        configuration_revision: String,
        previous: Option<Arc<NativeForgeLogin>>,
        open: F,
    ) -> (Self, noli_ui_api::ForgeLoginView)
    where F: FnOnce(String) -> Fut + Send + 'static,
        Fut: Future<Output = std::result::Result<(), noli_ui_api::UiError>> + Send,
    {
        use noli_ui_api::{ForgeLoginState, ForgeLoginView};
        let cancel = CancellationToken::new();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let view = ForgeLoginView { id: uuid::Uuid::new_v4().to_string(), sequence: 0,
            origin: request.origin.clone(), scope: request.scope,
            expires_ms: (now + MAX_LIFETIME).as_millis() as i64,
            state: ForgeLoginState::Starting, device: None };
        let initial = view.clone();
        let (updates, receiver) = tokio::sync::watch::channel(view);
        let lifetime = cancel.clone();
        let completed = CancellationToken::new();
        let finished = completed.clone();
        let deadline = Instant::now() + MAX_LIFETIME;
        #[cfg(feature = "test-support")]
        let cleanup_barrier = Arc::new(Mutex::new(None));
        #[cfg(feature = "test-support")]
        let worker_barrier = cleanup_barrier.clone();
        tokio::spawn(async move {
            use noli_ui_api::ForgeLoginRequest as Request;
            // Even a cancelled replacement carries its predecessor's cleanup
            // acknowledgement forward. A third begin cannot skip that owner.
            if let Some(previous) = previous { previous.cleanup().await; }
            let mut remote_id = None;
            let result = native_login(&connection, request, configuration_revision, open, &lifetime,
                deadline, &updates, &mut remote_id,
                #[cfg(feature = "test-support")]
                worker_barrier,
            ).await;
            // Closing the native listener happens before the cancellation RPC.
            // Cleanup is targeted and bounded; it cannot reconnect or replay.
            if let Some(id) = remote_id {
                let _ = tokio::time::timeout(REQUEST_TIMEOUT, connection.forge_login(Request::Cancel { id })).await;
            }
            if let Err(reason) = result {
                updates.send_modify(|view| {
                    view.sequence += 1;
                    view.state = ForgeLoginState::Failed { reason };
                    view.device = None;
                });
            }
            finished.cancel();
        });
        (Self { cancel, updates: receiver, completed,
            #[cfg(feature = "test-support")]
            cleanup_barrier,
        }, initial)
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn hold_cleanup(&self) -> (CancellationToken, CancellationToken, CancellationToken) {
        let barrier = CallbackCleanupBarrier::default();
        let signals = (barrier.accepted.clone(), barrier.entered.clone(), barrier.release.clone());
        *self.cleanup_barrier.lock() = Some(barrier);
        signals
    }

    pub(crate) fn current(&self) -> noli_ui_api::ForgeLoginView { self.updates.borrow().clone() }
    pub(crate) fn cancel(&self) { self.cancel.cancel(); }
    pub(crate) fn cleanup_complete(&self) -> bool { self.completed.is_cancelled() }
    pub(crate) async fn cleanup(&self) { self.completed.cancelled().await; }
    pub(crate) async fn observe(&self, after: u64) -> std::result::Result<noli_ui_api::ForgeLoginView, noli_ui_api::UiError> {
        let mut updates = self.updates.clone();
        loop {
            let view = updates.borrow_and_update().clone();
            if after > view.sequence { return Err(native_error("forge.login.sequence", "Reload the current sign-in state.")); }
            if view.sequence > after || view.state.is_terminal() { return Ok(view); }
            if updates.changed().await.is_err() { return Err(native_error("forge.login.closed", "Sign-in ended. Start again.")); }
        }
    }
}

fn native_error(code: &str, message: &str) -> noli_ui_api::UiError {
    noli_ui_api::UiError { class: noli_ui_api::ErrorClass::Input, code: code.into(), message: message.into(),
        correlation_id: uuid::Uuid::now_v7().to_string(), retry: noli_ui_api::Retry::Never }
}

async fn native_login<F, Fut>(
    connection: &crate::connection::PinnedConnection,
    request: noli_ui_api::ForgeLoginBegin,
    revision: String,
    open: F,
    cancel: &CancellationToken,
    deadline: Instant,
    updates: &tokio::sync::watch::Sender<noli_ui_api::ForgeLoginView>,
    remote_id: &mut Option<String>,
    #[cfg(feature = "test-support")]
    cleanup_barrier: Arc<Mutex<Option<CallbackCleanupBarrier>>>,
) -> std::result::Result<(), noli_ui_api::ForgeLoginFailureReason>
where F: FnOnce(String) -> Fut,
    Fut: Future<Output = std::result::Result<(), noli_ui_api::UiError>>,
{
    use noli_ui_api::{ForgeLoginChallenge as Challenge, ForgeLoginFailureReason as Reason,
        ForgeLoginRequest as Request, ForgeLoginResponse as Response, ForgePublicRegistration as Registration};
    let scope = request.scope;
    let prepare = async {
        let Response::Configuration(configuration) = connection.forge_login(Request::Configuration { origin: request.origin.clone() })
            .await.map_err(native_failure)? else { return Err(Reason::InvalidConfiguration); };
        if configuration.revision != revision || configuration.origin != request.origin { return Err(Reason::InvalidConfiguration); }
        let binding = match &configuration.registration {
            Some(Registration::Gitlab { redirect_uri, .. }) => Some(BoundForgeCallback::bind(Zeroizing::new(redirect_uri.clone()))
                .await.map_err(callback_failure)?),
            Some(Registration::Github { .. }) => None,
            None => return Err(Reason::InvalidConfiguration),
        };
        Ok((configuration, binding))
    };
    let (configuration, mut binding) = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(Reason::Cancelled),
        _ = connection.closed() => return Err(Reason::Disconnected),
        _ = tokio::time::sleep_until(deadline) => return Err(Reason::Expired),
        prepared = prepare => prepared?,
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(Reason::Cancelled),
        _ = connection.closed() => return Err(Reason::Disconnected),
        _ = tokio::time::sleep_until(deadline) => return Err(Reason::Expired),
        _ = std::future::ready(()) => {},
    }
    // A dispatched GitHub begin can install without another native request.
    // Only an explicit admission refusal proves that it never started.
    let github = matches!(configuration.registration, Some(Registration::Github { .. }));
    let begin = connection.forge_login(Request::Begin { request, configuration_revision: revision });
    tokio::pin!(begin);
    let uncertain = |reason| if github { Reason::UnknownOutcome } else { reason };
    let response = tokio::select! {
        biased;
        response = &mut begin => response,
        _ = connection.closed() => return Err(uncertain(Reason::Disconnected)),
        _ = tokio::time::sleep_until(deadline) => return Err(uncertain(Reason::Expired)),
        _ = cancel.cancelled() => {
            binding.take();
            match tokio::time::timeout(REQUEST_TIMEOUT, &mut begin).await {
                Ok(response) => response,
                Err(_) => return Err(uncertain(Reason::Cancelled)),
            }
        },
    }.map_err(|error| {
        // These errors can come from the initial observer after admission,
        // or from losing the pinned receipt. Other Begin errors are refusals.
        if github && matches!(error.code.as_str(), "forge.login.connection_lost" | "forge.login.result"
            | "forge.login.disconnected" | "forge.login.cancelled" | "forge.login.expired" | "forge.login.changed") {
            Reason::UnknownOutcome
        } else { native_failure(error) }
    })?;
    let Response::Snapshot(mut snapshot) = response else { return Err(uncertain(Reason::Provider)); };
    *remote_id = Some(snapshot.id.clone());
    let may_install = std::sync::atomic::AtomicBool::new(github);
    let listener_cancel = cancel.child_token();
    let mut listeners = JoinSet::new();
    let flow = async {
        let mut open = Some(open);
        let mut callback: Option<std::pin::Pin<Box<dyn Future<Output = std::result::Result<(), Reason>> + Send + '_>>> = None;
        loop {
            if snapshot.origin != configuration.origin || snapshot.scope != scope
                || Some(snapshot.id.as_str()) != remote_id.as_deref() {
                return Err(Reason::InvalidCallback);
            }
            // An authoritative terminal receipt wins over local cancellation,
            // deadline and browser work. It does not need a challenge.
            if snapshot.state.is_terminal() {
                updates.send_modify(|view| {
                    view.sequence += 1; view.expires_ms = snapshot.expires_ms;
                    view.state = snapshot.state.clone(); view.device = None;
                });
                return Ok(());
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(Reason::Cancelled),
                _ = connection.closed() => return Err(Reason::Disconnected),
                _ = tokio::time::sleep_until(deadline) => return Err(Reason::Expired),
                _ = std::future::ready(()) => {},
            }
            let mut device = None;
            if let Some(challenge) = snapshot.challenge.take() {
                match challenge {
                    Challenge::Github { verification_uri, user_code } => {
                        if !github { return Err(Reason::InvalidCallback); }
                        validate_browser_url(&verification_uri.0)?;
                        if verification_uri.0 != format!("{}/login/device", configuration.origin.0) { return Err(Reason::InvalidCallback); }
                        device = Some(noli_ui_api::ForgeLoginDeviceView { verification_uri: verification_uri.clone(), user_code });
                        if let Some(open) = open.take() { open(verification_uri.0).await.map_err(|_| Reason::Provider)?; }
                    },
                    Challenge::Gitlab { authorization_url, redirect_uri } => {
                        if let Some(open) = open.take() {
                            #[cfg(feature = "test-support")]
                            if let Some(binding) = binding.as_mut() { binding.cleanup_barrier = Some(cleanup_barrier.clone()); }
                            let listener = binding.take().ok_or(Reason::InvalidCallback)?;
                            if listener.registered_redirect() != redirect_uri.0 { return Err(Reason::InvalidCallback); }
                            let state = authorization_state(&authorization_url.0, &configuration, &redirect_uri.0)?;
                            let lifetime = listener_cancel.clone();
                            listeners.spawn(async move { listener.wait(state, &lifetime, deadline).await });
                            // The socket is already bound. The owned listener runs
                            // independently of browser launch and is always joined.
                            open(authorization_url.0).await.map_err(|_| Reason::Provider)?;
                        }
                    },
                }
            }
            updates.send_modify(|view| {
                view.sequence += 1; view.expires_ms = snapshot.expires_ms;
                view.state = snapshot.state.clone(); view.device = device;
            });
            let observe = connection.forge_login(Request::Observe { id: snapshot.id.clone(), after: snapshot.sequence });
            tokio::pin!(observe);
            let response = loop {
                tokio::select! {
                    biased;
                    result = &mut observe => break result.map_err(native_failure)?,
                    result = listeners.join_next(), if !listeners.is_empty() => {
                        let mut handoff = result.ok_or(Reason::InvalidCallback)?
                            .map_err(|_| Reason::CallbackUnavailable)?.map_err(callback_failure)?;
                        let may_install = &may_install;
                        let id = snapshot.id.clone();
                        callback = Some(Box::pin(async move {
                            tokio::select! {
                                biased;
                                _ = cancel.cancelled() => return Err(Reason::Cancelled),
                                _ = connection.closed() => return Err(Reason::Disconnected),
                                _ = tokio::time::sleep_until(deadline) => return Err(Reason::Expired),
                                _ = std::future::ready(()) => {},
                            }
                            may_install.store(true, std::sync::atomic::Ordering::SeqCst);
                            match connection.forge_login(Request::Callback { id,
                                redirect_uri: noli_ui_api::ForgeLoginPrivate(std::mem::take(&mut *handoff.redirect_uri)),
                                raw_query: noli_ui_api::ForgeLoginPrivate(std::mem::take(&mut *handoff.raw_query)) }).await {
                                Ok(Response::Callback) => Ok(()), _ => Err(Reason::UnknownOutcome),
                            }
                        }));
                    },
                    result = async { match callback.as_mut() { Some(wait) => wait.await, None => std::future::pending().await } } => {
                        result?; callback = None;
                    },
                }
            };
            let Response::Snapshot(next) = response else { return Err(Reason::Provider); };
            if next.sequence < snapshot.sequence { return Err(Reason::InvalidCallback); }
            snapshot = next;
        }
    };
    let result = tokio::select! {
        biased;
        result = flow => result,
        _ = cancel.cancelled() => Err(Reason::Cancelled),
        _ = connection.closed() => Err(Reason::Disconnected),
        _ = tokio::time::sleep_until(deadline) => Err(Reason::Expired),
    };
    // Cancelling a wait is not cleanup completion. Let it close the listener
    // and join every accepted connection before acknowledging this worker.
    binding.take();
    listener_cancel.cancel();
    while listeners.join_next().await.is_some() {}
    result.map_err(|reason| if may_install.load(std::sync::atomic::Ordering::SeqCst) { Reason::UnknownOutcome } else { reason })
}

fn native_failure(error: noli_ui_api::UiError) -> noli_ui_api::ForgeLoginFailureReason {
    use noli_ui_api::ForgeLoginFailureReason as Reason;
    match error.code.as_str() {
        "forge.login.connection_lost" | "forge.login.disconnected" => Reason::Disconnected,
        "forge.login.controller_required" | "auth.scope" => Reason::UnauthorizedController,
        "forge.login.configuration" => Reason::InvalidConfiguration,
        "forge.login.changed" => Reason::OriginOrAccountChanged,
        "forge.login.capacity" => Reason::Capacity,
        "forge.login.cancelled" => Reason::Cancelled,
        "forge.login.expired" => Reason::Expired,
        "forge.login.unknown_outcome" => Reason::UnknownOutcome,
        _ => Reason::Provider,
    }
}

fn validate_browser_url(text: &str) -> std::result::Result<Url, noli_ui_api::ForgeLoginFailureReason> {
    use noli_ui_api::ForgeLoginFailureReason::InvalidCallback;
    let url = Url::parse(text).map_err(|_| InvalidCallback)?;
    if text.len() > 16 * 1024 || url.scheme() != "https" || url.host_str().is_none()
        || !url.username().is_empty() || url.password().is_some() || url.fragment().is_some()
        || url.as_str() != text { return Err(InvalidCallback); }
    Ok(url)
}

fn authorization_state(text: &str, configuration: &noli_ui_api::ForgeLoginConfiguration, redirect: &str)
    -> std::result::Result<Zeroizing<String>, noli_ui_api::ForgeLoginFailureReason>
{
    use noli_ui_api::{ForgeLoginFailureReason::InvalidCallback, ForgePublicRegistration};
    let url = validate_browser_url(text)?;
    let origin = Url::parse(&configuration.origin.0).map_err(|_| InvalidCallback)?;
    let Some(ForgePublicRegistration::Gitlab { client_id, redirect_uri }) = &configuration.registration else { return Err(InvalidCallback); };
    if url.origin() != origin.origin() || url.path() != format!("{}/oauth/authorize", origin.path().trim_end_matches('/'))
        || redirect != redirect_uri { return Err(InvalidCallback); }
    let mut fields = std::collections::HashMap::new();
    for (key, value) in url.query_pairs() {
        if fields.insert(key, value).is_some() { return Err(InvalidCallback); }
    }
    if fields.get("client_id").map(|v| v.as_ref()) != Some(client_id.as_str())
        || fields.get("redirect_uri").map(|v| v.as_ref()) != Some(redirect)
        || fields.get("response_type").map(|v| v.as_ref()) != Some("code")
        || fields.get("code_challenge_method").map(|v| v.as_ref()) != Some("S256") {
        return Err(InvalidCallback);
    }
    fields.get("state").filter(|state| bounded_graphic(state, 128))
        .map(|state| Zeroizing::new(state.to_string())).ok_or(InvalidCallback)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::net::SocketAddr;
    use tokio::{io::{AsyncReadExt, AsyncWriteExt}, task::JoinHandle};

    #[test]
    fn callback_io_failures_keep_resource_and_registration_diagnostics_distinct() {
        use noli_ui_api::ForgeLoginFailureReason as Reason;
        use noli_platform::os_error::{ACCESS_DENIED, ADDRESS_IN_USE, RESOURCE_EXHAUSTED};
        let cases = RESOURCE_EXHAUSTED.iter().map(|&code| (code, Reason::CallbackResourceExhausted))
            .chain([(ADDRESS_IN_USE, Reason::CallbackBusy), (ACCESS_DENIED, Reason::CallbackUnavailable)]);
        for (errno, expected) in cases {
            assert_eq!(callback_failure(callback_io_error(std::io::Error::from_raw_os_error(errno))), expected);
        }
        assert_eq!(callback_failure(ForgeCallbackError::InvalidRegistration), Reason::InvalidConfiguration);
        assert_eq!(callback_failure(ForgeCallbackError::InvalidExpectation), Reason::InvalidCallback);
    }

    #[tokio::test(start_paused = true)]
    async fn occupied_callback_port_reports_busy_without_rejecting_the_registration() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let redirect = format!("http://{}/oauth/gitlab/callback", listener.local_addr().unwrap());
        let started = Instant::now();
        let failure = BoundForgeCallback::bind(Zeroizing::new(redirect)).await.unwrap_err();
        assert_eq!(callback_failure(failure), noli_ui_api::ForgeLoginFailureReason::CallbackBusy);
        let waited = started.elapsed();
        assert!(waited >= BUSY_GRACE && waited < BUSY_GRACE + Duration::from_millis(10), "an occupied port is retried for the bounded grace, then reported: {waited:?}");
    }

    // Unix only: it exhausts descriptors under `ulimit -n`.
    #[cfg(unix)]
    #[tokio::test]
    async fn exhausted_callback_descriptors_report_resource_exhaustion() {
        const CHILD: &str = "NOLI_TEST_CALLBACK_FD_EXHAUSTION";
        if std::env::var_os(CHILD).is_some() {
            let mut files = Vec::new();
            loop {
                match std::fs::File::open("/dev/null") {
                    Ok(file) => files.push(file),
                    Err(error) => {
                        assert_eq!(error.raw_os_error(), Some(nix::libc::EMFILE));
                        break;
                    },
                }
            }
            let failure = BoundForgeCallback::bind(Zeroizing::new("http://127.0.0.1:49123/oauth/gitlab/callback".into())).await.unwrap_err();
            assert_eq!(callback_failure(failure), noli_ui_api::ForgeLoginFailureReason::CallbackResourceExhausted);
            return;
        }
        let executable = std::env::current_exe().unwrap();
        let output = tokio::task::spawn_blocking(move || std::process::Command::new("/bin/sh")
            .args(["-c", "ulimit -n 64; exec \"$@\"", "callback-fd-child"])
            .arg(executable).args(["forge_callback::tests::exhausted_callback_descriptors_report_resource_exhaustion", "--exact", "--nocapture"])
            .env(CHILD, "1").output().unwrap()).await.unwrap();
        assert!(output.status.success(), "descriptor-exhaustion child failed: {}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }

    fn state() -> Zeroizing<String> { Zeroizing::new("s".repeat(43)) }
    async fn binding() -> BoundForgeCallback {
        // Ask the OS for a port; retry only the real bind race with another
        // parallel test. No fixed test port, pre-bound alternate implementation
        // or shell HTTP client is used.
        for _ in 0..8 {
            let reservation = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let port = reservation.local_addr().unwrap().port(); drop(reservation);
            match BoundForgeCallback::bind(Zeroizing::new(format!("http://127.0.0.1:{port}/oauth/gitlab/callback"))).await {
                Ok(binding) => return binding,
                Err(ForgeCallbackError::Busy) => {},
                Err(error) => panic!("{error:?}"),
            }
        }
        panic!("could not reserve a callback test port")
    }
    fn address(binding: &BoundForgeCallback) -> SocketAddr {
        binding.listener.as_ref().unwrap().0.local_addr().unwrap()
    }
    fn start(binding: BoundForgeCallback, controller: CancellationToken, deadline: Instant) -> JoinHandle<Result<ForgeCallbackHandoff>> {
        tokio::spawn(async move { binding.wait(state(), &controller, deadline).await })
    }
    async fn request(address: SocketAddr, bytes: Vec<u8>) -> std::io::Result<Vec<u8>> {
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut socket = TcpStream::connect(address).await?;
            socket.write_all(&bytes).await?;
            let mut response = Vec::new();
            socket.take(64 * 1024).read_to_end(&mut response).await?;
            Ok(response)
        }).await.map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "callback test HTTP timed out"))?
    }
    fn get(address: SocketAddr, query: &str) -> Vec<u8> {
        format!("GET /oauth/gitlab/callback?{query} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n").into_bytes()
    }
    fn valid_query(code: &str) -> String { format!("state={}&code={code}", state().as_str()) }
    fn status(response: &[u8], value: u16) -> bool { response.starts_with(format!("HTTP/1.1 {value} ").as_bytes()) }
    async fn released(address: SocketAddr) {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(listener) = TcpListener::bind(address).await { drop(listener); return; }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
    }

    #[tokio::test]
    async fn binding_precedes_state_and_valid_socket_preserves_raw_handoff() {
        let binding = binding().await; let address = address(&binding); let redirect = binding.registered_redirect().to_owned();
        assert!(TcpListener::bind(address).await.is_err());
        let task = start(binding, CancellationToken::new(), Instant::now() + Duration::from_secs(30));
        let query = valid_query("code%2Bwith%2Fencoding");
        let response = request(address, get(address, &query)).await.unwrap();
        assert!(status(&response, 200));
        let response = String::from_utf8(response).unwrap().to_ascii_lowercase();
        assert!(response.contains("cache-control: no-store")); assert!(response.contains("referrer-policy: no-referrer"));
        assert!(!response.contains("code%2b"));
        let handoff = task.await.unwrap().unwrap();
        assert_eq!(handoff.redirect_uri.as_str(), redirect); assert_eq!(handoff.raw_query.as_str(), query);
        assert_eq!(format!("{handoff:?}"), "ForgeCallbackHandoff([redacted])"); released(address).await;
    }

    #[tokio::test]
    async fn wrong_host_path_method_state_and_ambiguous_query_do_not_consume_flow() {
        let binding = binding().await; let address = address(&binding);
        let task = start(binding, CancellationToken::new(), Instant::now() + Duration::from_secs(30));
        let valid = String::from_utf8(get(address, &valid_query("valid-code"))).unwrap();
        for invalid in [
            valid.replace(&format!("Host: {address}"), "Host: attacker.example"),
            valid.replace("/oauth/gitlab/callback?", "/wrong-path?"),
            valid.replacen("GET ", "POST ", 1),
            valid.replace(state().as_str(), "wrong-state"),
            valid.replace("code=valid-code", "code=valid-code&code=duplicate"),
            valid.replace("code=valid-code", "code=valid-code&%73tate=another"),
            valid.replace("code=valid-code", "code=valid-code&error=access_denied"),
            valid.replace("code=valid-code", "code=%FF"),
            valid.replace("code=valid-code", "code=%ZZ"),
            valid.replace("Connection: close", "Content-Length: 1\r\nConnection: close"),
            valid.replace("Connection: close", "Host: attacker.example\r\nConnection: close"),
            valid.replacen("GET /", &format!("GET http://{address}/"), 1),
        ] {
            let response = request(address, invalid.into_bytes()).await.unwrap_or_default();
            assert!(!status(&response, 200)); assert!(!task.is_finished());
        }
        assert!(status(&request(address, valid.into_bytes()).await.unwrap(), 200));
        assert_eq!(task.await.unwrap().unwrap().raw_query.as_str(), valid_query("valid-code")); released(address).await;
    }

    #[tokio::test]
    async fn oversized_truncated_and_slow_requests_leave_the_valid_flow_usable() {
        let binding = binding().await; let address = address(&binding);
        let task = start(binding, CancellationToken::new(), Instant::now() + Duration::from_secs(30));
        let oversized_query = valid_query(&"x".repeat(MAX_QUERY_BYTES));
        assert!(!status(&request(address, get(address, &oversized_query)).await.unwrap_or_default(), 200));
        let oversized_header = format!("GET / HTTP/1.1\r\nHost: {address}\r\nX-Oversized: {}\r\n\r\n", "x".repeat(MAX_HEADER_BYTES * 2));
        assert!(!status(&request(address, oversized_header.into_bytes()).await.unwrap_or_default(), 200));
        let mut truncated = TcpStream::connect(address).await.unwrap();
        truncated.write_all(b"GET /oauth/gitlab/callback?state=unfinished").await.unwrap();
        truncated.shutdown().await.unwrap();
        let mut bytes = Vec::new(); tokio::time::timeout(Duration::from_secs(5), truncated.read_to_end(&mut bytes)).await.unwrap().unwrap();
        assert!(!status(&bytes, 200));
        let mut slow = TcpStream::connect(address).await.unwrap();
        slow.write_all(b"GET /oauth/gitlab/callback?").await.unwrap();
        let mut bytes = Vec::new(); tokio::time::timeout(Duration::from_secs(5), slow.read_to_end(&mut bytes)).await.unwrap().unwrap();
        assert!(!status(&bytes, 200)); assert!(!task.is_finished());
        assert!(status(&request(address, get(address, &valid_query("after-bad-traffic"))).await.unwrap(), 200));
        assert_eq!(task.await.unwrap().unwrap().raw_query.as_str(), valid_query("after-bad-traffic")); released(address).await;
    }

    #[tokio::test]
    async fn simultaneous_duplicates_produce_only_one_successful_handoff() {
        let binding = binding().await; let address = address(&binding);
        let task = start(binding, CancellationToken::new(), Instant::now() + Duration::from_secs(30));
        let barrier = Arc::new(tokio::sync::Barrier::new(3));
        let mut attempts = Vec::new();
        for code in ["first", "second"] {
            let barrier = barrier.clone();
            attempts.push(tokio::spawn(async move {
                let mut socket = TcpStream::connect(address).await.unwrap(); barrier.wait().await;
                let mut bytes = Vec::new();
                if socket.write_all(&get(address, &valid_query(code))).await.is_ok() {
                    let _ = tokio::time::timeout(Duration::from_secs(5), socket.read_to_end(&mut bytes)).await;
                }
                (code, bytes)
            }));
        }
        barrier.wait().await;
        let mut winners = Vec::new();
        for attempt in attempts { let (code, response) = attempt.await.unwrap(); if status(&response, 200) { winners.push(code); } }
        assert_eq!(winners.len(), 1);
        let handoff = task.await.unwrap().unwrap(); assert_eq!(handoff.raw_query.as_str(), valid_query(winners[0])); released(address).await;
    }

    #[tokio::test]
    async fn cancellation_and_deadline_await_child_cleanup_and_release_port() {
        for disposition in ["handle", "controller", "deadline"] {
            let binding = binding().await; let address = address(&binding); let cancel = binding.cancel_handle();
            let controller = CancellationToken::new();
            let deadline = Instant::now() + Duration::from_secs(30);
            let task = start(binding, controller.clone(), deadline);
            let mut socket = TcpStream::connect(address).await.unwrap();
            socket.write_all(b"GET /oauth/gitlab/callback?").await.unwrap();
            match disposition {
                "handle" => cancel.cancel(), "controller" => controller.cancel(),
                _ => { tokio::time::pause(); tokio::time::advance(Duration::from_secs(31)).await; },
            }
            let result = task.await.unwrap();
            let expected = if disposition == "deadline" { ForgeCallbackError::TimedOut } else { ForgeCallbackError::Cancelled };
            assert_eq!(result.unwrap_err(), expected);
            if disposition == "deadline" { tokio::time::resume(); }
            let mut bytes = Vec::new();
            let closed = tokio::time::timeout(Duration::from_secs(3), socket.read_to_end(&mut bytes)).await;
            assert!(closed.is_ok()); assert!(!status(&bytes, 200)); released(address).await;
        }
    }

    #[tokio::test]
    async fn dropping_unarmed_or_running_binding_releases_listener_and_connections() {
        {
            let binding = binding().await; let address = address(&binding); drop(binding); released(address).await;
        }
        let binding = binding().await; let address = address(&binding);
        let task = start(binding, CancellationToken::new(), Instant::now() + Duration::from_secs(30));
        let mut socket = TcpStream::connect(address).await.unwrap(); socket.write_all(b"GET /").await.unwrap();
        task.abort(); assert!(task.await.unwrap_err().is_cancelled());
        let mut bytes = Vec::new();
        assert!(tokio::time::timeout(Duration::from_secs(3), socket.read_to_end(&mut bytes)).await.is_ok());
        assert!(!status(&bytes, 200)); released(address).await;
    }

    #[tokio::test]
    async fn explicit_unarmed_cancel_closes_port_and_busy_binding_is_reported() {
        let mut binding = binding().await; let address = address(&binding);
        let same = Zeroizing::new(binding.registered_redirect().to_owned());
        assert!(matches!(BoundForgeCallback::bind(same).await, Err(ForgeCallbackError::Busy)));
        binding.cancel(); released(address).await;
        assert!(matches!(binding.wait(state(), &CancellationToken::new(), Instant::now() + Duration::from_secs(30)).await, Err(ForgeCallbackError::Cancelled)));
    }

    /// A child spawned by any thread holds a copy of every descriptor until its
    /// exec. That copy must not keep the port listening once teardown returns,
    /// so a quick sign-in retry can bind it on the first attempt.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn teardown_releases_the_port_while_a_spawned_child_holds_a_listener_copy() {
        use std::os::fd::AsFd;
        for disposition in ["drop", "cancel", "wait"] {
            let mut binding = binding().await; let address = address(&binding);
            let inherited = binding.listener.as_ref().unwrap().0.as_fd().try_clone_to_owned().unwrap();
            match disposition {
                "drop" => drop(binding),
                "cancel" => binding.cancel(),
                _ => {
                    let cancel = binding.cancel_handle();
                    let task = start(binding, CancellationToken::new(), Instant::now() + Duration::from_secs(30));
                    let mut socket = TcpStream::connect(address).await.unwrap();
                    socket.write_all(b"GET /oauth/gitlab/callback?").await.unwrap();
                    cancel.cancel();
                    assert_eq!(task.await.unwrap().unwrap_err(), ForgeCallbackError::Cancelled);
                    let mut bytes = Vec::new();
                    assert!(tokio::time::timeout(Duration::from_secs(3), socket.read_to_end(&mut bytes)).await.is_ok());
                },
            }
            let rebound = TcpListener::bind(address).await;
            assert!(rebound.is_ok(), "{disposition}: a descriptor copy kept the callback port busy: {rebound:?}");
            drop(inherited);
        }
    }

    /// macOS cannot shut a listening descriptor copy down, so a child that
    /// another thread is spawning keeps the port listening until its exec. A
    /// same-port replacement waits that copy out instead of failing busy.
    // Unix only: it clones the listening descriptor as a spawned child would.
    #[cfg(unix)]
    #[tokio::test]
    async fn replacement_bind_waits_out_a_spawned_child_listener_copy() {
        use std::os::fd::AsFd;
        for disposition in ["drop", "cancel", "wait"] {
            let mut binding = binding().await; let registered = address(&binding);
            let redirect = Zeroizing::new(binding.registered_redirect().to_owned());
            let inherited = binding.listener.as_ref().unwrap().0.as_fd().try_clone_to_owned().unwrap();
            match disposition {
                "drop" => drop(binding),
                "cancel" => binding.cancel(),
                _ => {
                    let cancel = binding.cancel_handle();
                    let task = start(binding, CancellationToken::new(), Instant::now() + Duration::from_secs(30));
                    cancel.cancel();
                    assert_eq!(task.await.unwrap().unwrap_err(), ForgeCallbackError::Cancelled);
                },
            }
            let exec = tokio::spawn(async move { tokio::time::sleep(Duration::from_millis(100)).await; drop(inherited); });
            let replacement = BoundForgeCallback::bind(redirect).await;
            assert!(replacement.is_ok(), "{disposition}: the replacement must wait out the child's copy: {replacement:?}");
            assert_eq!(address(&replacement.unwrap()), registered);
            exec.await.unwrap();
        }
    }

    #[test]
    fn registration_rejects_nonlocal_noncanonical_or_ambiguous_configuration() {
        for value in ["https://127.0.0.1:48901/cb", "http://localhost:48901/cb", "http://127.0.0.2:48901/cb",
            "http://[::1]:48901/cb", "http://remote.example:48901/cb", "http://user@127.0.0.1:48901/cb",
            "http://user:secret@127.0.0.1:48901/cb", "http://127.0.0.1:0/cb", "http://127.0.0.1/cb",
            "http://127.0.0.1:99999/cb", "http://127.0.0.1:48901/cb?query=x", "http://127.0.0.1:48901/cb#fragment",
            "http://127.0.0.1:48901/a/../cb", "http://127.1:48901/cb", "http://127.0.0.1:048901/cb",
            "HTTP://127.0.0.1:48901/cb", "http://127.0.0.1:48901/\\cb"] {
            assert_eq!(registration(value), Err(ForgeCallbackError::InvalidRegistration));
        }
        assert!(registration("http://127.0.0.1:48901/oauth/gitlab/callback").is_ok());
    }

    #[tokio::test]
    async fn declined_authorization_preserves_private_raw_error_callback() {
        let binding = binding().await; let address = address(&binding);
        let task = start(binding, CancellationToken::new(), Instant::now() + Duration::from_secs(30));
        let query = format!("state={}&error=access_denied&error_description=declined+by+user", state().as_str());
        let response = request(address, get(address, &query)).await.unwrap();
        assert!(status(&response, 200));
        assert!(!String::from_utf8(response).unwrap().contains("access_denied"));
        assert_eq!(task.await.unwrap().unwrap().raw_query.as_str(), query);
        released(address).await;
    }

    #[test]
    fn native_challenge_requires_exact_deployment_registration_and_unique_state() {
        use noli_ui_api::{ForgeKind, ForgeLoginConfiguration, ForgeOriginId, ForgePublicRegistration, PreferenceSource};
        let redirect = "http://127.0.0.1:48901/oauth/gitlab/callback";
        let configuration = ForgeLoginConfiguration { origin: ForgeOriginId("https://git.example/deployment".into()),
            provider: ForgeKind::Gitlab, revision: "1:0".into(), source: PreferenceSource::ThisMachine, conflict: false,
            registration: Some(ForgePublicRegistration::Gitlab { client_id: "dedicated-native".into(), redirect_uri: redirect.into() }) };
        let mut url = Url::parse("https://git.example/deployment/oauth/authorize").unwrap();
        url.query_pairs_mut().append_pair("client_id", "dedicated-native").append_pair("redirect_uri", redirect)
            .append_pair("response_type", "code").append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &"c".repeat(43)).append_pair("state", &state());
        assert_eq!(authorization_state(url.as_str(), &configuration, redirect).unwrap(), state());
        let mut duplicate = url.clone(); duplicate.query_pairs_mut().append_pair("state", "other");
        assert!(authorization_state(duplicate.as_str(), &configuration, redirect).is_err());
        let mut wrong_host = url.clone(); wrong_host.set_host(Some("attacker.example")).unwrap();
        assert!(authorization_state(wrong_host.as_str(), &configuration, redirect).is_err());
        let mut wrong_path = url.clone(); wrong_path.set_path("/other/oauth/authorize");
        assert!(authorization_state(wrong_path.as_str(), &configuration, redirect).is_err());
        assert!(authorization_state(url.as_str(), &configuration, "http://127.0.0.1:48902/oauth/gitlab/callback").is_err());
        let mut wrong_client = configuration.clone();
        wrong_client.registration = Some(ForgePublicRegistration::Gitlab { client_id: "borrowed-client".into(), redirect_uri: redirect.into() });
        assert!(authorization_state(url.as_str(), &wrong_client, redirect).is_err());
    }
    // Unix only: the fixture server listens on a Unix socket through axum.
    #[cfg(unix)]
    #[tokio::test]
    async fn replacement_waits_for_real_cleanup_and_carries_abandoned_predecessors() {
        use noli_ui_api::*;
        use noli_wire::{ClientMessage, ServerMessage, Outcome};
        use std::sync::atomic::{AtomicUsize, Ordering};
        fn descriptor() -> noli_wire::ServerDescriptor {
            noli_wire::ServerDescriptor { wire_versions: vec![noli_wire::WIRE_VERSION], server_version: "test".into(), server_id: "cleanup-test".into(),
                label: "cleanup-test".into(), hostname: "fixture".into(), os: "test".into(), arch: "test".into(),
                auth: noli_wire::AuthDescriptor { methods: vec![AuthMethod::PeerCredentials] }, ui_api_versions: vec![1], features: Vec::new() }
        }
        async fn peer(mut socket: axum::extract::ws::WebSocket, configuration: ForgeLoginConfiguration, begins: Arc<AtomicUsize>) {
            use axum::extract::ws::Message;
            let Some(Ok(Message::Text(_))) = socket.recv().await else { return; };
            socket.send(Message::Text(noli_wire::encode(&ServerMessage::Welcome { wire_version: noli_wire::WIRE_VERSION, server: descriptor(),
                session: noli_wire::SessionGrant { session_id: "cleanup-session".into(), method: AuthMethod::PeerCredentials,
                    scopes: vec![Scope::Read, Scope::Operate, Scope::Admin], expires_ms: None }, limits: noli_wire::Limits::DEFAULT, features: vec![] }).unwrap().into())).await.unwrap();
            while let Some(Ok(Message::Text(text))) = socket.recv().await {
                let response = match noli_wire::decode::<ClientMessage>(&text).unwrap() {
                    ClientMessage::Request { id, request, .. } => {
                        let UiCommand::ForgeLogin { request } = request.command else { panic!("unexpected replay"); };
                        let response = match request {
                            ForgeLoginRequest::Configuration { .. } => ForgeLoginResponse::Configuration(configuration.clone()),
                            ForgeLoginRequest::Begin { request, .. } => {
                                begins.fetch_add(1, Ordering::SeqCst);
                                ForgeLoginResponse::Snapshot(ForgeLoginSnapshot { id: uuid::Uuid::new_v4().to_string(), sequence: 1,
                                    origin: configuration.origin.clone(), scope: request.scope, expires_ms: 1,
                                    state: ForgeLoginState::Failed { reason: ForgeLoginFailureReason::Cancelled }, challenge: None })
                            },
                            ForgeLoginRequest::Cancel { .. } => ForgeLoginResponse::Cancel,
                            _ => panic!("terminal refusal must not observe or submit a callback"),
                        };
                        ServerMessage::Result { id, outcome: Outcome::Ok { result: UiCommandResult::ForgeLogin(response) } }
                    },
                    ClientMessage::Ping { nonce } => ServerMessage::Pong { nonce },
                    ClientMessage::Pong { .. } => continue,
                    _ => break,
                };
                if socket.send(Message::Text(noli_wire::encode(&response).unwrap().into())).await.is_err() { break; }
            }
        }
        let listener = binding().await; let address = address(&listener);
        let configuration = ForgeLoginConfiguration { origin: ForgeOriginId("https://git.example".into()), provider: ForgeKind::Gitlab,
            revision: "1:0".into(), source: PreferenceSource::ThisMachine, conflict: false,
            registration: Some(ForgePublicRegistration::Gitlab { client_id: "cleanup-test".into(), redirect_uri: listener.registered_redirect().into() }) };
        let directory = tempfile::tempdir().unwrap(); let socket = directory.path().join("server.sock");
        let unix = tokio::net::UnixListener::bind(&socket).unwrap(); let begins = Arc::new(AtomicUsize::new(0));
        let app = axum::Router::new().route(noli_wire::DESCRIPTOR_PATH, axum::routing::get(|| async { axum::Json(descriptor()) }))
            .route(noli_wire::WS_PATH, axum::routing::get({
                let configuration = configuration.clone(); let begins = begins.clone();
                move |ws: axum::extract::ws::WebSocketUpgrade| {
                    let configuration = configuration.clone(); let begins = begins.clone();
                    async move { ws.on_upgrade(move |socket| peer(socket, configuration, begins)) }
                }
            }));
        let server = tokio::spawn(async move { axum::serve(unix, app).await.unwrap(); });
        let connection = crate::ServerConnection::start(crate::Machine::this_device(), Arc::new(crate::LocalSocket::connect_only(socket)),
            crate::ConnectOptions::new(crate::ClientInfo { name: "cleanup".into(), version: "test".into(), device: "fixture".into(), kind: None }));
        let mut connected = connection.watch();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop { if matches!(*connected.borrow_and_update(), crate::ConnectionState::Connected { .. }) { break; } connected.changed().await.unwrap(); }
        }).await.unwrap();
        let old_view = ForgeLoginView { id: "retiring-owner".into(), sequence: 0, origin: configuration.origin.clone(), scope: ForgeCredentialScope::ThisMachine,
            expires_ms: 1, state: ForgeLoginState::Starting, device: None };
        let (_updates, updates) = tokio::sync::watch::channel(old_view);
        let completed = CancellationToken::new();
        let previous = Arc::new(NativeForgeLogin {
            cancel: CancellationToken::new(), updates, completed: completed.clone(),
            #[cfg(feature = "test-support")]
            cleanup_barrier: Arc::new(Mutex::new(None)),
        });
        let release = Arc::new(tokio::sync::Notify::new());
        let lifetime = CancellationToken::new();
        let wait = start(listener, lifetime.clone(), Instant::now() + Duration::from_secs(30));
        let cleanup = tokio::spawn({ let release = release.clone(); async move {
            release.notified().await; lifetime.cancel(); assert_eq!(wait.await.unwrap().unwrap_err(), ForgeCallbackError::Cancelled); completed.cancel();
        }});
        let mut child = TcpStream::connect(address).await.unwrap(); child.write_all(b"GET /oauth/gitlab/callback?").await.unwrap();
        previous.cancel();
        let request = ForgeLoginBegin { origin: configuration.origin.clone(), scope: ForgeCredentialScope::ThisMachine, reconnect: None };
        let (abandoned, initial) = NativeForgeLogin::start(connection.pin_commands().unwrap(), request.clone(), configuration.revision.clone(), Some(previous), |_| async { panic!("abandoned worker reopened browser") });
        assert_eq!(initial.state, ForgeLoginState::Starting);
        let abandoned = Arc::new(abandoned); abandoned.cancel();
        let (replacement, initial) = NativeForgeLogin::start(connection.pin_commands().unwrap(), request, configuration.revision, Some(abandoned.clone()), |_| async { panic!("terminal refusal opened browser") });
        assert_eq!(initial.state, ForgeLoginState::Starting);
        assert!(tokio::time::timeout(Duration::from_millis(100), replacement.observe(0)).await.is_err());
        assert_eq!(begins.load(Ordering::SeqCst), 0);
        assert!(TcpListener::bind(address).await.is_err());
        release.notify_one(); cleanup.await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), replacement.cleanup()).await.unwrap();
        assert_eq!(replacement.current().state, ForgeLoginState::Failed { reason: ForgeLoginFailureReason::Cancelled });
        assert_eq!(abandoned.current().state, ForgeLoginState::Failed { reason: ForgeLoginFailureReason::Cancelled });
        assert_eq!(begins.load(Ordering::SeqCst), 1, "only the newest worker may bind and begin");
        let mut bytes = Vec::new(); child.read_to_end(&mut bytes).await.unwrap();
        assert!(!status(&bytes, 200));
        let rebound = TcpListener::bind(address).await.unwrap(); drop(rebound);
        connection.shutdown().await; server.abort();
    }

}
