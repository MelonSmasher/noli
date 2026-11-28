//! Consumer tests through the real native transport and a bounded TLS server.
//! These are acquisition tests, not Runtime, UI, account-ingress or live-provider proof.
use super::*;
use std::{collections::{BTreeMap, VecDeque}, sync::{Arc, atomic::{AtomicUsize, Ordering}}};
use noli_forge::transport::TransportConfig;
use noli_ui_api::{ForgeAccountId, ForgeOriginId};
use parking_lot::Mutex;
use serde_json::json;
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener, sync::{mpsc, Notify}, task::JoinSet};
use tokio_rustls::{TlsAcceptor, rustls};

const APP: &str = "fixture-public-github-app";
const DEVICE: &str = "fixture-private-device-code-168";
const ACCESS: &str = "fixture-private-access-168";
const REFRESH: &str = "fixture-private-refresh-168";

#[derive(Debug)]
struct Request {
    target: String,
    method: String,
    headers: BTreeMap<String, String>,
    fields: BTreeMap<String, String>,
}

#[derive(Default)]
struct GrantReceipt {
    commits: AtomicUsize,
    committed: Notify,
    release: Notify,
}

enum Reply {
    Device { expires: u64, interval: Option<u64>, uri: Option<String> },
    Json(u16, String),
    Redirect(String),
    SameOriginRedirect,
    Disconnect,
    Held { release: Arc<Notify>, body: String },
    CommittedReceipt { refresh: bool, control: Arc<GrantReceipt>, body: String, declared_length: usize },
}
fn device() -> Reply { Reply::Device { expires: 900, interval: Some(1), uri: None } }
fn token() -> Reply { Reply::Json(200, token_body(ACCESS, REFRESH)) }
fn token_body(access: &str, refresh: &str) -> String {
    json!({"access_token":access,"refresh_token":refresh,"expires_in":28800,"refresh_token_expires_in":15897600,"token_type":"bearer","scope":""}).to_string()
}
fn error(name: &str) -> Reply {
    Reply::Json(200, json!({"error":name,"error_description":"private-description-canary","error_uri":"https://private-error-canary.invalid"}).to_string())
}

struct Fixture {
    origin: ForgeOrigin,
    trust: CaTrust,
    transport: NativeTransport,
    requests: mpsc::UnboundedReceiver<Request>,
    stop: CancellationToken,
}
impl Drop for Fixture { fn drop(&mut self) { self.stop.cancel(); } }
impl Fixture {
    async fn start(replies: Vec<Reply>) -> Self {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let trust = CaTrust::from_pem(certificate.cert.pem().as_bytes()).unwrap();
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der());
        let config = rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![certificate.cert.der().clone()], key.into()).unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("https://{}", listener.local_addr().unwrap());
        let origin = ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId(base.clone()), provider: ForgeKind::Github, web_base: base.clone(), rest_base: format!("{base}/api/v3"), graphql_base: Some(format!("{base}/api/graphql")), ca_policy: Some(trust.policy_ref()), revision: 19 };
        let transport = NativeTransport::new(TransportConfig { request_timeout: Duration::from_secs(3), connect_timeout: Duration::from_secs(2), mutation_spacing: Duration::ZERO, ..Default::default() }).unwrap();
        let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
        let (sender, requests) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();
        let task_stop = stop.clone();
        tokio::spawn(async move {
            let mut tasks = JoinSet::new();
            loop {
                tokio::select! {
                    biased;
                    _ = task_stop.cancelled() => break,
                    Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
                    accepted = listener.accept() => {
                        let Ok((socket, _)) = accepted else { break; };
                        let acceptor = acceptor.clone();
                        let replies = replies.clone();
                        let sender = sender.clone();
                        let base = base.clone();
                        let stop = task_stop.clone();
                        tasks.spawn(async move {
                            tokio::select! {
                                _ = stop.cancelled() => {},
                                _ = tokio::time::timeout(Duration::from_secs(5), async move {
                                    let Ok(mut stream) = acceptor.accept(socket).await else { return; };
                                    let mut bytes = Vec::new();
                                    let mut buffer = [0u8; 2048];
                                    let (end, length) = loop {
                                        let count = stream.read(&mut buffer).await.unwrap_or(0);
                                        if count == 0 || bytes.len() + count > 32 * 1024 { return; }
                                        bytes.extend_from_slice(&buffer[..count]);
                                        if let Some(end) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                                            let header = String::from_utf8_lossy(&bytes[..end]);
                                            let length = header.lines().filter_map(|v| v.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.trim().parse::<usize>().ok()).unwrap_or(0);
                                            if end + 4 + length > 32 * 1024 { return; }
                                            break (end + 4, length);
                                        }
                                    };
                                    while bytes.len() < end + length {
                                        let count = stream.read(&mut buffer).await.unwrap_or(0);
                                        if count == 0 || bytes.len() + count > 32 * 1024 { return; }
                                        bytes.extend_from_slice(&buffer[..count]);
                                    }
                                    let header = String::from_utf8_lossy(&bytes[..end]);
                                    let mut first = header.lines().next().unwrap_or("").split_ascii_whitespace();
                                    let method = first.next().unwrap_or("").to_owned();
                                    let target = first.next().unwrap_or("").to_owned();
                                    let headers = header.lines().skip(1).filter_map(|v| v.split_once(':')).map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_owned())).collect();
                                    let fields: BTreeMap<String, String> = url::form_urlencoded::parse(&bytes[end..end+length]).into_owned().collect();
                                    let refresh_dispatch = method == "POST" && target == "/login/oauth/access_token"
                                        && fields.get("grant_type").map(String::as_str) == Some("refresh_token")
                                        && fields.get("client_id").map(String::as_str) == Some(APP)
                                        && fields.get("refresh_token").map(String::as_str) == Some(REFRESH);
                                    let device_dispatch = method == "POST" && target == "/login/oauth/access_token"
                                        && fields.get("grant_type").map(String::as_str) == Some("urn:ietf:params:oauth:grant-type:device_code")
                                        && fields.get("client_id").map(String::as_str) == Some(APP)
                                        && fields.get("device_code").map(String::as_str) == Some(DEVICE);
                                    let _ = sender.send(Request { method, target, headers, fields });
                                    let reply = replies.lock().pop_front().unwrap_or(Reply::Json(500, "{}".into()));
                                    let (status, body, location) = match reply {
                                        Reply::Device { expires, interval, uri } => {
                                            let mut body = json!({"device_code":DEVICE,"user_code":"ABCD-EFGH","verification_uri":uri.unwrap_or_else(|| format!("{base}/login/device")),"expires_in":expires});
                                            if let Some(interval) = interval { body["interval"] = interval.into(); }
                                            (200, body.to_string(), None)
                                        }
                                        Reply::Json(status, body) => (status, body, None),
                                        Reply::Redirect(location) => (307, "{}".into(), Some(location)),
                                        Reply::SameOriginRedirect => (307, "{}".into(), Some(format!("{base}/capture"))),
                                        Reply::Disconnect => return,
                                        Reply::Held { release, body } => { release.notified().await; (200, body, None) }
                                        Reply::CommittedReceipt { refresh, control, body, declared_length } => {
                                            if !(if refresh { refresh_dispatch } else { device_dispatch }) { return; }
                                            // Consume the grant before releasing a receipt that
                                            // the client cannot safely accept as success or failure.
                                            control.commits.fetch_add(1, Ordering::SeqCst);
                                            control.committed.notify_one();
                                            control.release.notified().await;
                                            let header = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {declared_length}\r\nConnection: close\r\n\r\n");
                                            let _ = stream.write_all(header.as_bytes()).await;
                                            let _ = stream.write_all(body.as_bytes()).await;
                                            let _ = stream.shutdown().await;
                                            return;
                                        }
                                    };
                                    let location = location.map(|v| format!("Location: {v}\r\n")).unwrap_or_default();
                                    let header = format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{location}Connection: close\r\n\r\n", body.len());
                                    let _ = stream.write_all(header.as_bytes()).await;
                                    let _ = stream.write_all(body.as_bytes()).await;
                                    let _ = stream.shutdown().await;
                                }) => {},
                            }
                        });
                    }
                }
            }
            tasks.shutdown().await;
        });
        Self { origin, trust, transport, requests, stop }
    }
    async fn begin(&self, cancel: &CancellationToken) -> Result<GithubDeviceAuthorization> {
        GithubDeviceAuthorization::begin(&self.transport, self.origin.clone(), Some(self.trust.clone()), APP.into(), cancel).await
    }
    async fn request(&mut self, target: &str, expected: &[(&str, &str)]) -> Request {
        let request = tokio::time::timeout(Duration::from_secs(2), self.requests.recv()).await.unwrap().unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.target, target);
        assert!(!request.headers.contains_key("authorization"));
        assert!(!request.headers.contains_key("cookie"));
        assert_eq!(request.headers.get("content-type").map(String::as_str), Some("application/x-www-form-urlencoded"));
        assert_eq!(request.fields, expected.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect());
        request
    }
    async fn begin_request(&mut self) {
        self.request("/login/device/code", &[("client_id", APP)]).await;
    }
    async fn poll_request(&mut self) {
        self.request("/login/oauth/access_token", &[("client_id", APP), ("device_code", DEVICE), ("grant_type", "urn:ietf:params:oauth:grant-type:device_code")]).await;
    }
    fn no_request(&mut self) { assert!(self.requests.try_recv().is_err()); }
}

/// Advance only between completed HTTP operations. Native TLS I/O never runs
/// with Tokio auto-advancing its request timeout past a real socket response.
async fn elapse(seconds: u64) {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::time::resume();
}
fn account() -> ForgeAccountId { ForgeAccountId("fixture-github-actor".into()) }
async fn acquire(fixture: &mut Fixture) -> AcquiredForgeCredential {
    let mut session = fixture.begin(&CancellationToken::new()).await.unwrap();
    fixture.begin_request().await;
    elapse(1).await;
    let GithubDevicePoll::Authorized(credential) = session.poll().await.unwrap() else { panic!("expected acquired credential") };
    fixture.poll_request().await;
    credential
}

#[tokio::test]
async fn device_completion_preserves_complete_private_bundle_and_is_one_use() {
    let mut fixture = Fixture::start(vec![device(), token()]).await;
    let mut session = fixture.begin(&CancellationToken::new()).await.unwrap();
    fixture.begin_request().await;
    let challenge = session.challenge().unwrap();
    assert_eq!(challenge.verification_uri, format!("{}/login/device", fixture.origin.web_base));
    assert_eq!(challenge.user_code, "ABCD-EFGH");
    assert!(challenge.expires_ms > crate::reactor::now_ms());
    assert!(!format!("{session:?} {challenge:?}").contains(DEVICE));
    assert!(matches!(session.poll().await.unwrap(), GithubDevicePoll::Pending { .. }));
    fixture.no_request();
    elapse(1).await;
    let GithubDevicePoll::Authorized(credential) = session.poll().await.unwrap() else { panic!("expected acquired credential") };
    fixture.poll_request().await;
    assert_eq!(&*credential.access, ACCESS);
    assert_eq!(credential.refresh.as_deref().map(String::as_str), Some(REFRESH));
    assert_eq!(credential.method, ForgeAuthMethod::GithubApp);
    assert_eq!(credential.grant, AcquiredGrant::GithubDevice);
    assert_eq!(credential.origin, fixture.origin);
    assert_eq!(credential.trust.as_ref().unwrap().policy_ref(), fixture.trust.policy_ref());
    assert_eq!(&*credential.public_client_id, APP);
    assert!(credential.redirect_uri.is_none());
    assert!(credential.installations.is_empty(), "acquisition must not invent installation access");
    assert!(credential.refresh_expires_ms > credential.expires_ms);
    assert!(!format!("{credential:?}").contains("private"));
    assert_eq!(session.poll().await.unwrap_err(), GithubAuthorizationError::AlreadyFinished);
    assert_eq!(session.challenge().unwrap_err(), GithubAuthorizationError::AlreadyFinished);
    fixture.no_request();
}

#[tokio::test]
async fn pending_and_slow_down_enforce_cumulative_minimum_without_early_http() {
    let mut fixture = Fixture::start(vec![device(), error("authorization_pending"), Reply::Json(400, json!({"error":"slow_down","interval":2}).to_string()), error("slow_down"), token()]).await;
    let mut session = fixture.begin(&CancellationToken::new()).await.unwrap();
    fixture.begin_request().await;
    elapse(1).await;
    assert!(matches!(session.poll().await.unwrap(), GithubDevicePoll::Pending { .. }));
    fixture.poll_request().await;
    assert!(matches!(session.poll().await.unwrap(), GithubDevicePoll::Pending { .. }));
    fixture.no_request();
    elapse(1).await;
    assert!(matches!(session.poll().await.unwrap(), GithubDevicePoll::SlowDown { retry_after } if retry_after == Duration::from_secs(6)));
    fixture.poll_request().await;
    elapse(5).await;
    assert!(matches!(session.poll().await.unwrap(), GithubDevicePoll::Pending { .. }));
    fixture.no_request();
    elapse(1).await;
    assert!(matches!(session.poll().await.unwrap(), GithubDevicePoll::SlowDown { retry_after } if retry_after == Duration::from_secs(11)));
    fixture.poll_request().await;
    elapse(10).await;
    assert!(matches!(session.poll().await.unwrap(), GithubDevicePoll::Pending { .. }));
    fixture.no_request();
    elapse(1).await;
    assert!(matches!(session.poll().await.unwrap(), GithubDevicePoll::Authorized(_)));
    fixture.poll_request().await;
}

#[tokio::test]
async fn provider_terminal_states_never_repoll_or_echo_error_details() {
    for (wire, expected) in [
        ("access_denied", GithubAuthorizationError::Denied),
        ("expired_token", GithubAuthorizationError::Expired),
        ("token_expired", GithubAuthorizationError::Expired),
        ("incorrect_device_code", GithubAuthorizationError::InvalidDeviceCode),
        ("bad_verification_code", GithubAuthorizationError::InvalidDeviceCode),
        ("incorrect_client_credentials", GithubAuthorizationError::InvalidRegistration),
        ("unverified_user_email", GithubAuthorizationError::UnverifiedEmail),
        ("device_flow_disabled", GithubAuthorizationError::DeviceFlowDisabled),
        ("unsupported_grant_type", GithubAuthorizationError::Unsupported),
        ("unknown-private-error-canary", GithubAuthorizationError::UnknownOutcome),
    ] {
        let mut fixture = Fixture::start(vec![device(), error(wire)]).await;
        let mut session = fixture.begin(&CancellationToken::new()).await.unwrap();
        fixture.begin_request().await;
        elapse(1).await;
        let error = session.poll().await.unwrap_err();
        assert_eq!(error, expected);
        assert!(!format!("{error:?} {error}").contains("canary"));
        fixture.poll_request().await;
        assert_eq!(session.poll().await.unwrap_err(), expected);
        fixture.no_request();
    }
}

#[tokio::test]
async fn actual_device_disabled_and_endpoint_absence_are_not_version_guesses() {
    for (reply, expected) in [
        (error("device_flow_disabled"), GithubAuthorizationError::DeviceFlowDisabled),
        (Reply::Json(404, "private-body-canary".into()), GithubAuthorizationError::Unsupported),
        (Reply::Json(405, "private-body-canary".into()), GithubAuthorizationError::Unsupported),
    ] {
        let mut fixture = Fixture::start(vec![reply]).await;
        assert_eq!(fixture.begin(&CancellationToken::new()).await.unwrap_err(), expected);
        fixture.begin_request().await;
        fixture.no_request();
    }
}

#[tokio::test]
async fn local_expiry_is_bounded_and_default_interval_is_five_seconds() {
    let mut fixture = Fixture::start(vec![Reply::Device { expires: u64::MAX, interval: None, uri: None }, error("authorization_pending")]).await;
    let mut session = fixture.begin(&CancellationToken::new()).await.unwrap();
    fixture.begin_request().await;
    assert!(session.challenge().unwrap().expires_ms <= crate::reactor::now_ms() + 900_000);
    elapse(4).await;
    assert!(matches!(session.poll().await.unwrap(), GithubDevicePoll::Pending { .. }));
    fixture.no_request();
    elapse(1).await;
    assert!(matches!(session.poll().await.unwrap(), GithubDevicePoll::Pending { .. }));
    fixture.poll_request().await;
    elapse(900).await;
    assert_eq!(session.challenge().unwrap_err(), GithubAuthorizationError::Expired);
    assert_eq!(session.poll().await.unwrap_err(), GithubAuthorizationError::Expired);
    fixture.no_request();
}

#[tokio::test]
async fn cancellation_before_and_during_poll_cannot_publish_late_credentials() {
    let release = Arc::new(Notify::new());
    let mut fixture = Fixture::start(vec![device(), Reply::Held { release: release.clone(), body: token_body(ACCESS, REFRESH) }]).await;
    let cancel = CancellationToken::new();
    let mut session = fixture.begin(&cancel).await.unwrap();
    fixture.begin_request().await;
    elapse(1).await;
    let pending = tokio::spawn(async move { let result = session.poll().await; (session, result) });
    fixture.poll_request().await;
    cancel.cancel();
    release.notify_one();
    let (mut session, result) = tokio::time::timeout(Duration::from_secs(2), pending).await.unwrap().unwrap();
    assert_eq!(result.unwrap_err(), GithubAuthorizationError::Cancelled);
    assert_eq!(session.poll().await.unwrap_err(), GithubAuthorizationError::Cancelled);
    fixture.no_request();
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert_eq!(fixture.begin(&cancelled).await.unwrap_err(), GithubAuthorizationError::Cancelled);
    fixture.no_request();

    let mut fixture = Fixture::start(vec![device()]).await;
    let mut session = fixture.begin(&CancellationToken::new()).await.unwrap();
    fixture.begin_request().await;
    session.cancel();
    assert_eq!(session.challenge().unwrap_err(), GithubAuthorizationError::Cancelled);
    assert_eq!(session.poll().await.unwrap_err(), GithubAuthorizationError::Cancelled);
    fixture.no_request();
}

#[tokio::test]
async fn dropping_inflight_poll_burns_grant_without_blind_replay() {
    let release = Arc::new(Notify::new());
    let mut fixture = Fixture::start(vec![device(), Reply::Held { release: release.clone(), body: token_body(ACCESS, REFRESH) }]).await;
    let mut session = fixture.begin(&CancellationToken::new()).await.unwrap();
    fixture.begin_request().await;
    elapse(1).await;
    {
        let poll = session.poll();
        tokio::pin!(poll);
        tokio::select! {
            _ = fixture.poll_request() => {},
            result = &mut poll => panic!("held response completed: {result:?}"),
        }
    }
    release.notify_one();
    assert_eq!(session.poll().await.unwrap_err(), GithubAuthorizationError::UnknownOutcome);
    fixture.no_request();
}

#[tokio::test]
async fn untrusted_verification_urls_invalid_registration_and_ca_fail_closed() {
    for uri in ["https://attacker.invalid/login/device", "https://github.com/login/device?device_code=private", "javascript:private", "https://user:private@github.com/login/device"] {
        let mut fixture = Fixture::start(vec![Reply::Device { expires: 900, interval: Some(1), uri: Some(uri.into()) }]).await;
        assert_eq!(fixture.begin(&CancellationToken::new()).await.unwrap_err(), GithubAuthorizationError::InvalidResponse);
        fixture.begin_request().await;
    }
    let mut fixture = Fixture::start(vec![]).await;
    for app in ["", "client&secret=private", "https://borrowed-identity.invalid"] {
        assert_eq!(GithubDeviceAuthorization::begin(&fixture.transport, fixture.origin.clone(), Some(fixture.trust.clone()), app.into(), &CancellationToken::new()).await.unwrap_err(), GithubAuthorizationError::InvalidRegistration);
    }
    let mut wrong_provider = fixture.origin.clone();
    wrong_provider.provider = ForgeKind::Gitlab;
    assert_eq!(GithubDeviceAuthorization::begin(&fixture.transport, wrong_provider, Some(fixture.trust.clone()), APP.into(), &CancellationToken::new()).await.unwrap_err(), GithubAuthorizationError::InvalidRegistration);
    assert_eq!(GithubDeviceAuthorization::begin(&fixture.transport, fixture.origin.clone(), None, APP.into(), &CancellationToken::new()).await.unwrap_err(), GithubAuthorizationError::Transport);
    fixture.no_request();
}

#[tokio::test]
async fn malformed_oversized_duplicate_and_partial_token_responses_never_escape() {
    let mut missing_refresh = serde_json::from_str::<serde_json::Value>(&token_body(ACCESS, REFRESH)).unwrap();
    missing_refresh.as_object_mut().unwrap().remove("refresh_token");
    for body in [
        "private-invalid-json-canary".into(),
        format!("{{\"access_token\":\"{ACCESS}\",\"access_token\":\"duplicate\",\"token_type\":\"bearer\"}}"),
        missing_refresh.to_string(),
        json!({"access_token":ACCESS,"token_type":"basic"}).to_string(),
        json!({"access_token":ACCESS,"token_type":"bearer","scope":"repo"}).to_string(),
        json!({"error":"authorization_pending","access_token":ACCESS}).to_string(),
        json!({"access_token":ACCESS,"refresh_token":REFRESH,"token_type":"bearer","expires_in":u64::MAX,"refresh_token_expires_in":1}).to_string(),
        json!({"access_token":ACCESS,"refresh_token":REFRESH,"token_type":"bearer","expires_in":0,"refresh_token_expires_in":1}).to_string(),
        "x".repeat(MAX_RESPONSE_BYTES + 1),
    ] {
        let mut fixture = Fixture::start(vec![device(), Reply::Json(200, body)]).await;
        let mut session = fixture.begin(&CancellationToken::new()).await.unwrap();
        fixture.begin_request().await;
        elapse(1).await;
        let error = session.poll().await.unwrap_err();
        assert_eq!(error, GithubAuthorizationError::UnknownOutcome);
        assert!(!format!("{error:?} {error}").contains("private"));
        fixture.poll_request().await;
        assert_eq!(session.poll().await.unwrap_err(), GithubAuthorizationError::UnknownOutcome);
        fixture.no_request();
    }
}

#[tokio::test]
async fn nonexpiring_device_tokens_are_accepted_but_not_refreshable() {
    let mut fixture = Fixture::start(vec![device(), Reply::Json(200, json!({"access_token":ACCESS,"token_type":"bearer","scope":""}).to_string())]).await;
    let credential = acquire(&mut fixture).await;
    assert!(credential.refresh.is_none());
    assert!(credential.expires_ms.is_none());
    assert_eq!(refresh_device_credential(&fixture.transport, &account(), credential, &CancellationToken::new()).await.unwrap_err(), GithubAuthorizationError::Reauthorize);
    fixture.no_request();
}

#[tokio::test]
async fn refresh_rotates_both_tokens_and_preserves_origin_trust_and_installations() {
    let mut fixture = Fixture::start(vec![device(), token(), Reply::Json(200, token_body("rotated-access-168", "rotated-refresh-168"))]).await;
    let mut credential = acquire(&mut fixture).await;
    credential.installations = vec!["9007199254740993".into()];
    let rotated = refresh_device_credential(&fixture.transport, &account(), credential, &CancellationToken::new()).await.unwrap();
    fixture.request("/login/oauth/access_token", &[("client_id", APP), ("refresh_token", REFRESH), ("grant_type", "refresh_token")]).await;
    assert_eq!(&*rotated.access, "rotated-access-168");
    assert_eq!(rotated.refresh.as_deref().map(String::as_str), Some("rotated-refresh-168"));
    assert_eq!(rotated.origin, fixture.origin);
    assert_eq!(rotated.trust.as_ref().unwrap().policy_ref(), fixture.trust.policy_ref());
    assert_eq!(rotated.installations, vec!["9007199254740993"]);
    assert_eq!(rotated.grant, AcquiredGrant::GithubDevice);
    assert_eq!(rotated.method, ForgeAuthMethod::GithubApp);
    assert!(rotated.refresh_expires_ms > rotated.expires_ms);
    fixture.no_request();
}

#[tokio::test]
async fn refresh_that_cannot_connect_reports_the_grant_unsent() {
    let mut fixture = Fixture::start(vec![device(), token()]).await;
    let mut credential = acquire(&mut fixture).await;
    // Nothing listens on this port, so the connection never opens.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let base = format!("https://{closed}");
    let previous = credential.origin.web_base.clone();
    let graphql_base = credential.origin.graphql_base.as_ref().map(|graphql| graphql.replace(&previous, &base));
    credential.origin = ForgeOrigin { id: ForgeOriginId(base.clone()), web_base: base.clone(), rest_base: credential.origin.rest_base.replace(&previous, &base), graphql_base, ..credential.origin };
    assert_eq!(refresh_device_credential(&fixture.transport, &account(), credential, &CancellationToken::new()).await.unwrap_err(), GithubAuthorizationError::NotSent);
}

#[tokio::test]
async fn auth_method_does_not_forge_device_provenance_and_expired_refresh_is_local() {
    for mismatch in ["grant", "method", "redirect", "expiry"] {
        let mut fixture = Fixture::start(vec![device(), token()]).await;
        let mut credential = acquire(&mut fixture).await;
        match mismatch {
            "grant" => credential.grant = AcquiredGrant::GitlabPkce,
            "method" => credential.method = ForgeAuthMethod::ScopedToken,
            "redirect" => credential.redirect_uri = Some(Zeroizing::new("http://127.0.0.1/callback".into())),
            "expiry" => credential.refresh_expires_ms = Some(crate::reactor::now_ms() - 1),
            _ => unreachable!(),
        }
        assert_eq!(refresh_device_credential(&fixture.transport, &account(), credential, &CancellationToken::new()).await.unwrap_err(), GithubAuthorizationError::Reauthorize);
        fixture.no_request();
    }
}

#[tokio::test]
async fn refresh_rejection_malformed_rotation_and_disconnect_are_not_replayed() {
    for (reply, expected) in [
        (error("bad_refresh_token"), GithubAuthorizationError::Reauthorize),
        (Reply::Json(200, "private-malformed-rotation".into()), GithubAuthorizationError::UnknownOutcome),
        (Reply::Json(200, json!({"access_token":"partial-rotation","token_type":"bearer"}).to_string()), GithubAuthorizationError::UnknownOutcome),
        (Reply::Disconnect, GithubAuthorizationError::UnknownOutcome),
    ] {
        let mut fixture = Fixture::start(vec![device(), token(), reply]).await;
        let credential = acquire(&mut fixture).await;
        assert_eq!(refresh_device_credential(&fixture.transport, &account(), credential, &CancellationToken::new()).await.unwrap_err(), expected);
        fixture.request("/login/oauth/access_token", &[("client_id", APP), ("refresh_token", REFRESH), ("grant_type", "refresh_token")]).await;
        fixture.no_request();
    }
}

#[tokio::test]
async fn token_endpoint_redirect_cannot_forward_device_or_refresh_credentials() {
    let mut trap = Fixture::start(vec![]).await;
    let mut fixture = Fixture::start(vec![device(), Reply::Redirect(format!("{}/login/oauth/access_token", trap.origin.web_base))]).await;
    let mut session = fixture.begin(&CancellationToken::new()).await.unwrap();
    fixture.begin_request().await;
    elapse(1).await;
    assert!(session.poll().await.is_err());
    fixture.poll_request().await;
    fixture.no_request();
    trap.no_request();

    let mut fixture = Fixture::start(vec![device(), token(), Reply::Redirect(format!("{}/login/oauth/access_token", trap.origin.web_base))]).await;
    let credential = acquire(&mut fixture).await;
    assert!(refresh_device_credential(&fixture.transport, &account(), credential, &CancellationToken::new()).await.is_err());
    fixture.request("/login/oauth/access_token", &[("client_id", APP), ("refresh_token", REFRESH), ("grant_type", "refresh_token")]).await;
    fixture.no_request();
    trap.no_request();
}

#[tokio::test]
async fn expiry_during_inflight_poll_discards_late_success() {
    let release = Arc::new(Notify::new());
    let mut fixture = Fixture::start(vec![Reply::Device { expires: 2, interval: Some(1), uri: None }, Reply::Held { release: release.clone(), body: token_body(ACCESS, REFRESH) }]).await;
    let mut session = fixture.begin(&CancellationToken::new()).await.unwrap();
    fixture.begin_request().await;
    elapse(1).await;
    let pending = tokio::spawn(async move { let result = session.poll().await; (session, result) });
    fixture.poll_request().await;
    // Keep real I/O on the live clock. The provider never releases the token
    // response until after the session's own lifetime has ended.
    let (mut session, result) = tokio::time::timeout(Duration::from_secs(3), pending).await.unwrap().unwrap();
    assert_eq!(result.unwrap_err(), GithubAuthorizationError::Expired);
    release.notify_one();
    assert_eq!(session.poll().await.unwrap_err(), GithubAuthorizationError::Expired);
    fixture.no_request();
}

#[tokio::test]
async fn cancelled_begin_and_refresh_never_return_late_credentials() {
    let release = Arc::new(Notify::new());
    let mut fixture = Fixture::start(vec![Reply::Held { release: release.clone(), body: "{}".into() }]).await;
    let cancel = CancellationToken::new();
    let transport = fixture.transport.clone();
    let origin = fixture.origin.clone();
    let trust = fixture.trust.clone();
    let task_cancel = cancel.clone();
    let pending = tokio::spawn(async move { GithubDeviceAuthorization::begin(&transport, origin, Some(trust), APP.into(), &task_cancel).await });
    fixture.begin_request().await;
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(2), pending).await.unwrap().unwrap();
    assert!(matches!(result.unwrap_err(), GithubAuthorizationError::Cancelled | GithubAuthorizationError::UnknownOutcome));
    release.notify_one();
    fixture.no_request();

    let release = Arc::new(Notify::new());
    let mut fixture = Fixture::start(vec![device(), token(), Reply::Held { release: release.clone(), body: token_body("late-access", "late-refresh") }]).await;
    let credential = acquire(&mut fixture).await;
    let transport = fixture.transport.clone();
    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let pending = tokio::spawn(async move { refresh_device_credential(&transport, &account(), credential, &task_cancel).await });
    fixture.request("/login/oauth/access_token", &[("client_id", APP), ("refresh_token", REFRESH), ("grant_type", "refresh_token")]).await;
    cancel.cancel();
    release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(2), pending).await.unwrap().unwrap();
    assert_eq!(result.unwrap_err(), GithubAuthorizationError::UnknownOutcome);
    fixture.no_request();
}

#[tokio::test]
async fn slow_down_honors_larger_server_interval_and_invalid_lifetimes_fail_closed() {
    let mut fixture = Fixture::start(vec![device(), Reply::Json(200, json!({"error":"slow_down","interval":20}).to_string()), token()]).await;
    let mut session = fixture.begin(&CancellationToken::new()).await.unwrap();
    fixture.begin_request().await;
    elapse(1).await;
    assert!(matches!(session.poll().await.unwrap(), GithubDevicePoll::SlowDown { retry_after } if retry_after == Duration::from_secs(20)));
    fixture.poll_request().await;
    elapse(19).await;
    assert!(matches!(session.poll().await.unwrap(), GithubDevicePoll::Pending { .. }));
    fixture.no_request();
    elapse(1).await;
    assert!(matches!(session.poll().await.unwrap(), GithubDevicePoll::Authorized(_)));
    fixture.poll_request().await;
    for (expires, interval) in [(0, 1), (900, 0), (900, u64::MAX)] {
        let mut fixture = Fixture::start(vec![Reply::Device { expires, interval: Some(interval), uri: None }]).await;
        assert_eq!(fixture.begin(&CancellationToken::new()).await.unwrap_err(), GithubAuthorizationError::InvalidResponse);
        fixture.begin_request().await;
        fixture.no_request();
    }
}

#[tokio::test]
async fn same_origin_redirect_is_not_replayed_even_with_trusted_tls_and_valid_token_reply() {
    // The destination shares the already proven origin and certificate. A
    // redirect failure cannot accidentally pass because the trap is untrusted.
    let mut fixture = Fixture::start(vec![device(), Reply::SameOriginRedirect, token()]).await;
    let mut session = fixture.begin(&CancellationToken::new()).await.unwrap();
    fixture.begin_request().await;
    elapse(1).await;
    assert!(session.poll().await.is_err());
    fixture.poll_request().await;
    fixture.no_request();

    let mut fixture = Fixture::start(vec![device(), token(), Reply::SameOriginRedirect, token()]).await;
    let credential = acquire(&mut fixture).await;
    assert!(refresh_device_credential(&fixture.transport, &account(), credential, &CancellationToken::new()).await.is_err());
    fixture.request("/login/oauth/access_token", &[("client_id", APP), ("refresh_token", REFRESH), ("grant_type", "refresh_token")]).await;
    fixture.no_request();
}

#[tokio::test]
async fn consumed_refresh_with_truncated_oversized_or_mixed_receipt_stays_unknown_without_replay() {
    let rotated_access = "rotation-access-canary";
    let rotated_refresh = "rotation-refresh-canary";
    for (declared_length, body) in ambiguous_token_receipts(rotated_access, rotated_refresh) {
        let control = Arc::new(GrantReceipt::default());
        let mut fixture = Fixture::start(vec![device(), token(), Reply::CommittedReceipt { refresh: true, control: control.clone(), body, declared_length }]).await;
        let credential = acquire(&mut fixture).await;
        assert_eq!(control.commits.load(Ordering::SeqCst), 0);
        let transport = fixture.transport.clone();
        let pending = tokio::spawn(async move { refresh_device_credential(&transport, &account(), credential, &CancellationToken::new()).await });
        fixture.request("/login/oauth/access_token", &[("client_id", APP), ("refresh_token", REFRESH), ("grant_type", "refresh_token")]).await;
        tokio::time::timeout(Duration::from_secs(2), control.committed.notified()).await.unwrap();
        assert_eq!(control.commits.load(Ordering::SeqCst), 1);
        assert!(!pending.is_finished(), "receipt must remain held after provider rotation");
        control.release.notify_one();
        let error = tokio::time::timeout(Duration::from_secs(2), pending).await.unwrap().unwrap().unwrap_err();
        assert_eq!(error, GithubAuthorizationError::UnknownOutcome);
        let diagnostic = format!("{error:?} {error}");
        for secret in [ACCESS, REFRESH, rotated_access, rotated_refresh, "private-receipt-canary"] {
            assert!(!diagnostic.contains(secret));
        }
        assert_eq!(control.commits.load(Ordering::SeqCst), 1);
        fixture.no_request();
    }
}

fn ambiguous_token_receipts(access: &str, refresh: &str) -> Vec<(usize, String)> {
    let complete = token_body(access, refresh);
    let mut oversized: serde_json::Value = serde_json::from_str(&complete).unwrap();
    oversized["padding"] = "x".repeat(MAX_RESPONSE_BYTES).into();
    let oversized = oversized.to_string();
    let mut receipts = vec![
        (complete.len(), complete[..complete.len() / 2].to_owned()),
        (oversized.len(), oversized),
        (1, "{".into()),
        (2, "{}".into()),
    ];
    // Presence, not truthiness, distinguishes a token response from an error.
    for error in [serde_json::Value::Null, json!(false), json!(0), json!({}), json!([])] {
        let mut mixed: serde_json::Value = serde_json::from_str(&complete).unwrap();
        mixed["error"] = error;
        let body = mixed.to_string();
        receipts.push((body.len(), body));
    }
    for error in ["authorization_pending", "slow_down", "access_denied", "expired_token", "incorrect_device_code", "bad_refresh_token", "private-unknown-error"] {
        for tokens in [json!({"access_token":access}), json!({"refresh_token":refresh}), json!({"access_token":access,"refresh_token":refresh}), json!({"access_token":null})] {
            let mut mixed = tokens;
            mixed["error"] = error.into();
            mixed["error_description"] = "private-receipt-canary".into();
            let body = mixed.to_string();
            receipts.push((body.len(), body));
        }
    }
    receipts
}

#[tokio::test]
async fn consumed_device_grant_with_ambiguous_receipt_stays_unknown_without_replay() {
    let issued_access = "issued-access-canary";
    let issued_refresh = "issued-refresh-canary";
    for (declared_length, body) in ambiguous_token_receipts(issued_access, issued_refresh) {
        let control = Arc::new(GrantReceipt::default());
        let mut fixture = Fixture::start(vec![device(), Reply::CommittedReceipt { refresh: false, control: control.clone(), body, declared_length }]).await;
        let mut session = fixture.begin(&CancellationToken::new()).await.unwrap();
        fixture.begin_request().await;
        assert_eq!(control.commits.load(Ordering::SeqCst), 0);
        elapse(1).await;
        let pending = tokio::spawn(async move { let result = session.poll().await; (session, result) });
        fixture.poll_request().await;
        tokio::time::timeout(Duration::from_secs(2), control.committed.notified()).await.unwrap();
        assert_eq!(control.commits.load(Ordering::SeqCst), 1);
        assert!(!pending.is_finished(), "receipt must remain held after provider token issuance");
        control.release.notify_one();
        let (mut session, result) = tokio::time::timeout(Duration::from_secs(2), pending).await.unwrap().unwrap();
        let error = result.unwrap_err();
        assert_eq!(error, GithubAuthorizationError::UnknownOutcome);
        let diagnostic = format!("{error:?} {error}");
        for secret in [DEVICE, issued_access, issued_refresh, "private-receipt-canary", "private-unknown-error"] {
            assert!(!diagnostic.contains(secret));
        }
        assert_eq!(session.poll().await.unwrap_err(), GithubAuthorizationError::UnknownOutcome);
        assert_eq!(session.challenge().unwrap_err(), GithubAuthorizationError::UnknownOutcome);
        assert_eq!(control.commits.load(Ordering::SeqCst), 1);
        fixture.no_request();
    }
}
