//! GitLab non-confidential S256 acquisition.
//!
//! Protocol: <https://docs.gitlab.com/api/oauth2/#authorization-code-with-proof-key-for-code-exchange-pkce>.
//! Registrations belong to the selected deployment. No inference descriptor,
//! static registration, application secret or version-based device fallback is used.
//! Verifier/state entropy, S256 derivation and closed callback errors belong to
//! this forge flow and do not depend on inference-provider authentication.
//!
//! With a remote owner, the controlling native device must bind the registered
//! loopback port BEFORE opening `authorization_url`, then forward the exact
//! redirect URI and raw query over its authenticated, encrypted owner connection.
//! The broker must bind that handoff to the initiating controller and login ID,
//! not broadcast it as an event or accept it from another device. The owner keeps
//! the verifier and performs the exchange. `ControllingDevice` deliberately opens
//! no listener on the owner: the browser cannot reach a remote owner's localhost.
//! Both ends must close their listeners on completion, disconnect, cancellation
//! or timeout. The broker must drop abandoned sessions and atomically install the
//! complete result through 167 against its original origin/trust snapshot.

use std::{fmt, net::{IpAddr, SocketAddr}, sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};

use axum::{Router, extract::{RawQuery, State}, http::{HeaderMap, StatusCode}};
use noli_forge::{ForgeError, transport::{ApiRequest, CaTrust, ForgeClient, NativeTransport}};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use noli_ui_api::{ForgeAuthMethod, ForgeKind, ForgeOrigin, ForgeOriginId};
use parking_lot::Mutex;
use reqwest::Url;
use serde::Deserialize;
use subtle::ConstantTimeEq;
use tokio::{sync::oneshot, task::JoinHandle, time::Instant};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::forge_auth::{AcquiredForgeCredential, AcquiredGrant};

const MAX_LIFETIME: Duration = Duration::from_secs(15 * 60);
const MAX_CALLBACK_BYTES: usize = 16 * 1024;

/// Closed callback outcomes owned by forge sign-in, independent of inference auth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum GitlabCallbackError {
    #[error("GitLab sign-in callback state is invalid.")]
    InvalidState,
    #[error("GitLab sign-in was declined.")]
    Declined,
    #[error("GitLab sign-in was rejected.")]
    Rejected,
}

/// RFC 7636 verifier and callback state: 32 OS-random bytes encoded without padding.
fn random_pkce_value() -> Result<Zeroizing<String>, ForgeError> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(bytes.as_mut()).map_err(|_| provider_error())?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_ref())))
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

type CallbackReply = Result<Zeroizing<String>, GitlabCallbackError>;

/// Supplied by explicit per-deployment application configuration. The user must
/// register a non-confidential application with this exact redirect and scopes.
/// Query-bearing redirects are not supported; register a dedicated callback path.
pub(crate) struct GitlabRegistration {
    pub(crate) origin: ForgeOriginId,
    pub(crate) public_client_id: Zeroizing<String>,
    pub(crate) redirect_uri: Zeroizing<String>,
    pub(crate) scopes: Vec<String>,
}

impl fmt::Debug for GitlabRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GitlabRegistration([redacted])")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallbackLocation {
    /// Browser and credential owner are on the same machine.
    OwnerLoopback,
    /// Native controller owns callback ingress and forwards it to this session.
    ControllingDevice,
}

struct PendingCallback {
    state: Zeroizing<String>,
    sender: oneshot::Sender<CallbackReply>,
}

/// Private ingress handle. Never serialize it or expose it through a model tool.
#[derive(Clone)]
pub(crate) struct GitlabCallback(Arc<CallbackState>);

struct CallbackState {
    pending: Mutex<Option<PendingCallback>>,
    redirect_uri: Zeroizing<String>,
    deadline: Instant,
    cancel: CancellationToken,
}

impl fmt::Debug for GitlabCallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GitlabCallback([redacted])")
    }
}

impl GitlabCallback {
    /// The native controller forwards the original redirect and the untouched
    /// URL query, not an inferred success or a decoded account/token payload.
    pub(crate) fn submit(&self, redirect_uri: &str, raw_query: Zeroizing<String>) -> Result<(), GitlabCallbackError> {
        let mut pending = self.0.pending.lock();
        if self.0.cancel.is_cancelled() || Instant::now() >= self.0.deadline {
            pending.take();
            return Err(GitlabCallbackError::InvalidState);
        }
        if redirect_uri != self.0.redirect_uri.as_str() {
            return Err(GitlabCallbackError::InvalidState);
        }
        let (state, reply) = parse_callback(&raw_query)?;
        let expected = pending.as_ref().ok_or(GitlabCallbackError::InvalidState)?;
        if !bool::from(state.as_bytes().ct_eq(expected.state.as_bytes())) {
            return Err(GitlabCallbackError::InvalidState);
        }
        // State consumption and sender removal are one critical section. A
        // simultaneous duplicate cannot race the exchange or replace its code.
        let accepted = pending.take().ok_or(GitlabCallbackError::InvalidState)?;
        accepted.sender.send(reply).map_err(|_| GitlabCallbackError::InvalidState)
    }

    fn close(&self) {
        self.0.pending.lock().take();
    }
}

/// The bound owner-loopback callback socket. A child spawned by any thread
/// holds a copy of every open descriptor until it execs, so closing ours alone
/// can leave the registered port listening. Shutting the socket down stops
/// listening for every copy on Linux. macOS rejects shutdown on a listening
/// socket (`ENOTCONN`) and keeps the plain close, so the port stays bound
/// until that child execs: binding retries an occupied port for
/// `BUSY_GRACE` before reporting it busy.
struct CallbackListener {
    listener: tokio::net::TcpListener,
    // Dropped after the socket: tests observe the close only once it happened.
    #[cfg(test)]
    _closed: Option<tokio_util::sync::DropGuard>,
}

const BUSY_GRACE: Duration = Duration::from_secs(2);
const BUSY_RETRY_MAX: Duration = Duration::from_millis(250);

impl CallbackListener {
    /// Retries on the login's own task with no lock held; the caller selects
    /// it against the login's cancellation and deadline.
    async fn bind(address: SocketAddr) -> std::io::Result<Self> {
        let give_up = Instant::now() + BUSY_GRACE;
        let mut delay = Duration::from_millis(5);
        let listener = loop {
            match tokio::net::TcpListener::bind(address).await {
                Ok(listener) => break listener,
                Err(error) if error.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < give_up => {
                    tokio::time::sleep_until((Instant::now() + delay).min(give_up)).await;
                    delay = (delay * 2).min(BUSY_RETRY_MAX);
                },
                Err(error) => return Err(error),
            }
        };
        Ok(Self {
            #[cfg(test)]
            _closed: tests::inherit_callback_listener(&listener),
            listener,
        })
    }
}

impl Drop for CallbackListener {
    fn drop(&mut self) {
        let _ = socket2::SockRef::from(&self.listener).shutdown(std::net::Shutdown::Both);
    }
}

impl axum::serve::Listener for CallbackListener {
    type Io = tokio::net::TcpStream;
    type Addr = SocketAddr;
    async fn accept(&mut self) -> (Self::Io, Self::Addr) { axum::serve::Listener::accept(&mut self.listener).await }
    fn local_addr(&self) -> std::io::Result<Self::Addr> { self.listener.local_addr() }
}

pub(crate) struct GitlabLogin {
    client: ForgeClient,
    trust: Option<CaTrust>,
    registration: GitlabRegistration,
    verifier: Zeroizing<String>,
    authorization_url: Zeroizing<String>,
    callback: GitlabCallback,
    receiver: oneshot::Receiver<CallbackReply>,
    cancel: CancellationToken,
    deadline: Instant,
    lifecycle: JoinHandle<()>,
}

impl fmt::Debug for GitlabLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GitlabLogin([redacted])")
    }
}

impl GitlabLogin {
    pub(crate) async fn start(
        transport: &NativeTransport,
        origin: ForgeOrigin,
        trust: Option<CaTrust>,
        registration: GitlabRegistration,
        location: CallbackLocation,
        lifetime: Duration,
        parent: &CancellationToken,
    ) -> Result<Self, ForgeError> {
        if parent.is_cancelled() { return Err(cancelled()); }
        if origin.provider != ForgeKind::Gitlab || registration.origin != origin.id {
            return Err(ForgeError::Input("GitLab registration does not match the selected deployment.".into()));
        }
        if lifetime.is_zero() || lifetime > MAX_LIFETIME
            || !valid_text(&registration.public_client_id, 4096)
            || registration.scopes.is_empty() || registration.scopes.len() > 32
            || registration.scopes.iter().any(|scope| !valid_text(scope, 128))
        {
            return Err(ForgeError::Input("Invalid GitLab public registration or sign-in lifetime.".into()));
        }
        let redirect = validate_redirect(&registration.redirect_uri)?;
        let client = transport.oauth_client(origin, trust.clone())?;
        let deadline = Instant::now() + lifetime;
        let cancel = parent.child_token();
        let listener = match location {
            CallbackLocation::OwnerLoopback => {
                let ip = redirect.host_str().and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok())
                    .filter(|ip| ip.is_loopback())
                    .ok_or_else(|| ForgeError::Input("Owner callback requires a literal loopback IP.".into()))?;
                if redirect.scheme() != "http" {
                    return Err(ForgeError::Input("Owner loopback callback requires its registered HTTP URI.".into()));
                }
                let port = redirect.port().filter(|port| *port != 0)
                    .ok_or_else(|| ForgeError::Input("Owner callback requires the exact registered port.".into()))?;
                Some(tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(cancelled()),
                    _ = tokio::time::sleep_until(deadline) => return Err(timed_out()),
                    listener = CallbackListener::bind(SocketAddr::new(ip, port)) =>
                        listener.map_err(|_| ForgeError::Conflict("The registered sign-in callback port is unavailable.".into()))?,
                })
            }
            CallbackLocation::ControllingDevice => None,
        };
        let verifier = random_pkce_value()?;
        let state = random_pkce_value()?;
        let mut authorize = Url::parse(&client.origin().web_base).map_err(|_| provider_error())?;
        authorize.path_segments_mut().map_err(|_| provider_error())?
            .pop_if_empty().extend(["oauth", "authorize"]);
        authorize.query_pairs_mut()
            .append_pair("client_id", &registration.public_client_id)
            .append_pair("redirect_uri", &registration.redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", &registration.scopes.join(" "))
            .append_pair("state", &state)
            .append_pair("code_challenge", &pkce_challenge(&verifier))
            .append_pair("code_challenge_method", "S256");
        let (sender, receiver) = oneshot::channel();
        let callback = GitlabCallback(Arc::new(CallbackState {
            pending: Mutex::new(Some(PendingCallback { state, sender })),
            redirect_uri: registration.redirect_uri.clone(),
            deadline,
            cancel: cancel.clone(),
        }));
        let ingress = callback.clone();
        let stop = cancel.clone();
        let lifecycle = tokio::spawn(async move {
            let serve = async {
                if let Some(listener) = listener {
                    // Fallback avoids interpreting a dynamic registered path as
                    // an axum route pattern. The handler checks exact path/Host.
                    let app = Router::new().fallback(loopback_callback).with_state(ingress.clone());
                    let _ = axum::serve(listener, app).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                biased;
                _ = stop.cancelled() => {},
                _ = tokio::time::sleep_until(deadline) => {},
                _ = serve => {},
            }
            ingress.close();
            stop.cancel();
        });
        Ok(Self { client, trust, registration, verifier, authorization_url: Zeroizing::new(authorize.into()),
            callback, receiver, cancel, deadline, lifecycle })
    }

    pub(crate) fn authorization_url(&self) -> &str { &self.authorization_url }

    pub(crate) fn callback(&self) -> GitlabCallback { self.callback.clone() }

    pub(crate) fn cancel(&self) { self.cancel.cancel(); self.callback.close(); }

    /// Consumes the session and exchanges at most once. The callback deadline
    /// bounds both waiting and network exchange; transport has its own tighter
    /// dispatch deadline and never retries a code with an uncertain outcome.
    pub(crate) async fn wait(mut self) -> Result<AcquiredForgeCredential, ForgeError> {
        let code = tokio::select! {
            biased;
            _ = tokio::time::sleep_until(self.deadline) => return Err(timed_out()),
            _ = self.cancel.cancelled() => return Err(cancelled()),
            reply = &mut self.receiver => reply.map_err(|_| cancelled())?
                .map_err(|error| match error {
                    GitlabCallbackError::Declined => ForgeError::PermissionDenied("GitLab sign-in was declined.".into()),
                    _ => ForgeError::Auth("GitLab sign-in callback was rejected.".into()),
                })?,
        };
        if self.cancel.is_cancelled() { return Err(cancelled()); }
        let request = ApiRequest::gitlab_authorization_code(&self.registration.public_client_id,
            &code, &self.registration.redirect_uri, &self.verifier)?;
        let started_ms = now_ms()?;
        let response = tokio::select! {
            biased;
            _ = tokio::time::sleep_until(self.deadline) => return Err(ForgeError::UnknownOutcome(
                "GitLab sign-in deadline expired during exchange; start a new sign-in.".into())),
            response = self.client.request(request, &self.cancel) => response?,
        };
        let body = Zeroizing::new(response.body.into_bytes().map_err(|_| unknown_exchange())?);
        if self.cancel.is_cancelled() || Instant::now() >= self.deadline {
            return Err(unknown_exchange());
        }
        if response.truncation.is_some() { return Err(unknown_exchange()); }
        // Only a pure, bounded OAuth rejection proves a known failure. A token
        // receipt mixed with an error, malformed JSON or unusable tokens may
        // follow consumption of the one-use code and must remain unknown.
        if let Ok(rejection) = serde_json::from_slice::<OAuthRejection<'_>>(&body) {
            return Err(match rejection.error {
                "access_denied" => ForgeError::PermissionDenied("GitLab sign-in was declined.".into()),
                "invalid_grant" | "invalid_client" | "unauthorized_client" =>
                    ForgeError::Auth("GitLab rejected this public application or authorization grant.".into()),
                _ => unknown_exchange(),
            });
        }
        let tokens: TokenResponse<'_> = serde_json::from_slice(&body).map_err(|_| unknown_exchange())?;
        if response.status != 200 || tokens.error_present { return Err(unknown_exchange()); }
        let access = tokens.access_token.filter(|token| valid_text(token, 16 * 1024)).ok_or_else(unknown_exchange)?;
        let refresh = tokens.refresh_token.filter(|token| valid_text(token, 16 * 1024)).ok_or_else(unknown_exchange)?;
        if !tokens.token_type.is_some_and(|kind| kind.eq_ignore_ascii_case("bearer")) {
            return Err(unknown_exchange());
        }
        let duration = tokens.expires_in.filter(|seconds| *seconds > 0)
            .and_then(|seconds| i64::try_from(seconds).ok()).and_then(|seconds| seconds.checked_mul(1000))
            .ok_or_else(unknown_exchange)?;
        let issued = match tokens.created_at {
            Some(seconds) if seconds > 0 => seconds.checked_mul(1000).ok_or_else(unknown_exchange)?.min(started_ms),
            Some(_) => return Err(unknown_exchange()),
            None => started_ms,
        };
        let expires_ms = issued.checked_add(duration).filter(|expiry| *expiry > now_ms().unwrap_or(i64::MAX))
            .ok_or_else(unknown_exchange)?;
        Ok(AcquiredForgeCredential {
            origin: self.client.origin().clone(), trust: self.trust.take(),
            access: Zeroizing::new(access.to_owned()), refresh: Some(Zeroizing::new(refresh.to_owned())),
            expires_ms: Some(expires_ms), issued_ms: Some(issued), refresh_expires_ms: None,
            public_client_id: std::mem::take(&mut self.registration.public_client_id),
            redirect_uri: Some(std::mem::take(&mut self.registration.redirect_uri)),
            method: ForgeAuthMethod::OAuth, grant: AcquiredGrant::GitlabPkce, installations: Vec::new(),
        })
    }
}

impl Drop for GitlabLogin {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.callback.close();
        self.lifecycle.abort();
    }
}

#[derive(Deserialize)]
struct TokenResponse<'a> {
    #[serde(borrow)] access_token: Option<&'a str>,
    #[serde(borrow)] refresh_token: Option<&'a str>,
    #[serde(borrow)] token_type: Option<&'a str>,
    expires_in: Option<u64>,
    created_at: Option<i64>,
    #[serde(default, rename = "error", deserialize_with = "error_field_present")]
    error_present: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OAuthRejection<'a> {
    #[serde(borrow)] error: &'a str,
    #[serde(borrow, rename = "error_description")] _description: Option<&'a str>,
    #[serde(borrow, rename = "error_uri")] _uri: Option<&'a str>,
}

fn error_field_present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(deserializer)?;
    Ok(true)
}

fn unknown_exchange() -> ForgeError {
    ForgeError::UnknownOutcome("GitLab authorization exchange has an unknown outcome; start a new sign-in without replaying the code.".into())
}

fn validate_redirect(text: &str) -> Result<Url, ForgeError> {
    if text.is_empty() || text.len() > 4096 || text.bytes().any(|b| b.is_ascii_control()) || text.contains('\\') {
        return Err(ForgeError::Input("Invalid registered GitLab callback.".into()));
    }
    let url = Url::parse(text).map_err(|_| ForgeError::Input("Invalid registered GitLab callback.".into()))?;
    let loopback = url.host_str().and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok())
        .is_some_and(|ip| ip.is_loopback());
    if (url.scheme() != "https" && !(url.scheme() == "http" && loopback))
        || url.host_str().is_none() || !url.username().is_empty() || url.password().is_some()
        || url.query().is_some() || url.fragment().is_some() || url.as_str() != text
    {
        return Err(ForgeError::Input("Register an exact HTTPS or literal-loopback HTTP callback without query or fragment.".into()));
    }
    Ok(url)
}

fn parse_callback(query: &str) -> Result<(Zeroizing<String>, CallbackReply), GitlabCallbackError> {
    if query.is_empty() || query.len() > MAX_CALLBACK_BYTES { return Err(GitlabCallbackError::InvalidState); }
    let mut state = None;
    let mut code = None;
    let mut error = None;
    let mut seen = std::collections::HashSet::new();
    for field in query.split('&') {
        if seen.len() >= 8 { return Err(GitlabCallbackError::InvalidState); }
        let (key, value) = field.split_once('=').ok_or(GitlabCallbackError::InvalidState)?;
        let key = decode_query(key)?;
        if !seen.insert(key.to_string()) { return Err(GitlabCallbackError::InvalidState); }
        let value = decode_query(value)?;
        match key.as_str() {
            "state" => state = Some(value),
            "code" => code = Some(value),
            "error" => error = Some(value),
            "error_description" | "error_uri" => {},
            _ => return Err(GitlabCallbackError::InvalidState),
        }
    }
    let state = state.filter(|value| valid_text(value, 128)).ok_or(GitlabCallbackError::InvalidState)?;
    let reply = match (code, error) {
        (Some(code), None) if valid_text(&code, 8192) => Ok(code),
        (None, Some(error)) if error.as_str() == "access_denied" => Err(GitlabCallbackError::Declined),
        (None, Some(_)) => Err(GitlabCallbackError::Rejected),
        _ => return Err(GitlabCallbackError::InvalidState),
    };
    Ok((state, reply))
}

fn decode_query(value: &str) -> Result<Zeroizing<String>, GitlabCallbackError> {
    let bytes = value.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'%' && (bytes.get(index + 1).is_none_or(|b| !b.is_ascii_hexdigit())
            || bytes.get(index + 2).is_none_or(|b| !b.is_ascii_hexdigit()))
        { return Err(GitlabCallbackError::InvalidState); }
    }
    let plus = Zeroizing::new(value.replace('+', " "));
    let decoded = percent_encoding::percent_decode_str(&plus).decode_utf8().map_err(|_| GitlabCallbackError::InvalidState)?;
    Ok(Zeroizing::new(decoded.into_owned()))
}

async fn loopback_callback(
    State(callback): State<GitlabCallback>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> (StatusCode, [(axum::http::HeaderName, &'static str); 2], &'static str) {
    let registered = Url::parse(&callback.0.redirect_uri).ok();
    let matches = registered.as_ref().is_some_and(|registered| {
        method == axum::http::Method::GET && uri.path() == registered.path()
            && headers.get("host").and_then(|host| host.to_str().ok()) == Some(registered.authority())
    });
    let accepted = matches && query.is_some_and(|query|
        callback.submit(&callback.0.redirect_uri, Zeroizing::new(query)).is_ok());
    (if accepted { StatusCode::OK } else { StatusCode::BAD_REQUEST },
        [(axum::http::header::CACHE_CONTROL, "no-store"), (axum::http::header::REFERRER_POLICY, "no-referrer")],
        if accepted { "Sign-in callback received. Return to Noli." } else { "Sign-in callback rejected." })
}

fn valid_text(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.bytes().all(|b| b.is_ascii_graphic())
}
fn now_ms() -> Result<i64, ForgeError> {
    SystemTime::now().duration_since(UNIX_EPOCH).ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok()).ok_or_else(provider_error)
}
fn provider_error() -> ForgeError { ForgeError::Failed("GitLab returned an invalid authorization response.".into()) }
fn cancelled() -> ForgeError { ForgeError::Cancelled("GitLab sign-in was cancelled.".into()) }
fn timed_out() -> ForgeError { ForgeError::Cancelled("GitLab sign-in timed out; start a new sign-in.".into()) }

#[cfg(test)]
#[path = "forge_gitlab_auth_tests.rs"]
mod tests;
