//! Controlled native HTTP/TLS regressions. These are not live-provider or
//! Runtime/UI evidence. No alternate production client or account store is used.
#![allow(clippy::unwrap_used)]

use super::*;
use std::collections::{BTreeMap, VecDeque};
use http_body_util::BodyExt;
use noli_forge::transport::{ActorContext, BearerCredential, RedirectPolicy, TransportConfig};
use noli_ui_api::ForgeAccountId;
use tokio::{net::TcpListener, sync::Notify, task::JoinSet};
use tokio_rustls::{TlsAcceptor, rustls};

struct Seen {
    path: String,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}
struct Reply {
    status: u16,
    body: String,
    redirect: Option<String>,
    hold: Option<Arc<Notify>>,
    headers: Vec<(&'static str, &'static str)>,
}
impl Reply {
    fn json(status: u16, body: &str) -> Self {
        Self { status, body: body.into(), redirect: None, hold: None, headers: Vec::new() }
    }
    fn tokens() -> Self {
        Self::json(200, r#"{"access_token":"access-private-canary","refresh_token":"refresh-private-canary","token_type":"bearer","expires_in":7200}"#)
    }
}
struct Fixture {
    base: String,
    trust: CaTrust,
    seen: Arc<Mutex<Vec<Seen>>>,
    received: Arc<Notify>,
    task: JoinHandle<()>,
}
impl Drop for Fixture { fn drop(&mut self) { self.task.abort(); } }
impl Fixture {
    async fn start(replies: Vec<Reply>) -> Self {
        // Same rcgen CA + rustls chain pattern as native_transport_smoke.rs.
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        // Its own name: Windows takes a leaf whose issuer equals its subject (rcgen's default for both) as self-signed.
        ca_params.distinguished_name.push(rcgen::DnType::CommonName, "Noli test CA");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign, rcgen::KeyUsagePurpose::CrlSign];
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let trust = CaTrust::from_pem(ca.pem().as_bytes()).unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let params = rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        let issuer = rcgen::Issuer::from_params(&ca_params, &ca_key);
        let certificate = params.signed_by(&key, &issuer).unwrap();
        let tls = TlsAcceptor::from(Arc::new(rustls::ServerConfig::builder().with_no_client_auth()
            .with_single_cert(vec![certificate.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into()).unwrap()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("https://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let received = Arc::new(Notify::new());
        let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
        let task = tokio::spawn({
            let seen = seen.clone(); let received = received.clone();
            async move {
                let mut tasks = JoinSet::new();
                loop {
                    tokio::select! {
                        result = tasks.join_next(), if !tasks.is_empty() => { result.unwrap().unwrap(); },
                        accepted = listener.accept() => {
                            let (socket, _) = accepted.unwrap();
                            let tls = tls.clone(); let seen = seen.clone();
                            let received = received.clone(); let replies = replies.clone();
                            tasks.spawn(async move {
                                let Ok(socket) = tls.accept(socket).await else { return; };
                                let service = hyper::service::service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                                    let seen = seen.clone(); let received = received.clone(); let replies = replies.clone();
                                    async move {
                                        let (parts, body) = request.into_parts();
                                        assert_eq!(parts.method, axum::http::Method::POST);
                                        let body = body.collect().await.unwrap().to_bytes();
                                        seen.lock().push(Seen { path: parts.uri.to_string(), headers: parts.headers, body: body.to_vec() });
                                        let reply = replies.lock().pop_front().expect("unexpected native OAuth replay");
                                        received.notify_one();
                                        if let Some(hold) = reply.hold { hold.notified().await; }
                                        let mut response = hyper::Response::builder().status(reply.status)
                                            .header("content-type", "application/json");
                                        if let Some(location) = reply.redirect { response = response.header("location", location); }
                                        for (key, value) in reply.headers { response = response.header(key, value); }
                                        Ok::<_, std::convert::Infallible>(response.body(http_body_util::Full::new(axum::body::Bytes::from(reply.body))).unwrap())
                                    }
                                });
                                let _ = hyper::server::conn::http1::Builder::new()
                                    .serve_connection(hyper_util::rt::TokioIo::new(socket), service).await;
                            });
                        }
                    }
                }
            }
        });
        Self { base, trust, seen, received, task }
    }
    fn origin(&self, provider: ForgeKind) -> ForgeOrigin {
        let web = format!("{}/deployment", self.base);
        ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId(web.clone()), provider, web_base: web.clone(),
            rest_base: format!("{web}/api/{}", if provider == ForgeKind::Gitlab { "v4" } else { "v3" }),
            graphql_base: None, ca_policy: Some(self.trust.policy_ref()), revision: 7 }
    }
    fn client(&self, transport: &NativeTransport, provider: ForgeKind) -> ForgeClient {
        transport.oauth_client(self.origin(provider), Some(self.trust.clone())).unwrap()
    }
}
fn transport() -> NativeTransport {
    NativeTransport::new(TransportConfig { mutation_spacing: Duration::ZERO,
        request_timeout: Duration::from_secs(5), ..Default::default() }).unwrap()
}
fn registration(origin: &ForgeOrigin, redirect: &str) -> GitlabRegistration {
    GitlabRegistration { origin: origin.id.clone(), public_client_id: Zeroizing::new("public-instance-client".into()),
        redirect_uri: Zeroizing::new(redirect.into()), scopes: vec!["api".into()] }
}
fn query(state: &str, code: &str) -> Zeroizing<String> {
    Zeroizing::new(url::form_urlencoded::Serializer::new(String::new())
        .append_pair("state", state).append_pair("code", code).finish())
}
fn authorization(login: &GitlabLogin) -> BTreeMap<String, String> {
    Url::parse(login.authorization_url()).unwrap().query_pairs().into_owned().collect()
}
fn form(seen: &Seen) -> BTreeMap<String, String> {
    url::form_urlencoded::parse(&seen.body).into_owned().collect()
}
async fn handoff(fixture: &Fixture, transport: &NativeTransport, cancel: &CancellationToken) -> GitlabLogin {
    let origin = fixture.origin(ForgeKind::Gitlab);
    GitlabLogin::start(transport, origin.clone(), Some(fixture.trust.clone()),
        registration(&origin, "https://controller.example/callback"), CallbackLocation::ControllingDevice,
        Duration::from_secs(60), cancel).await.unwrap()
}

#[cfg(unix)]
type SocketCopy = std::os::fd::OwnedFd;
#[cfg(windows)]
type SocketCopy = std::os::windows::io::OwnedSocket;

thread_local! {
    /// Armed by a test: the next callback bind on this thread keeps a
    /// descriptor copy, as a concurrently spawned child would, and the token
    /// fires once the product has closed its own descriptor.
    static SPAWNED_CHILD_COPY: std::cell::RefCell<Option<(Option<SocketCopy>, CancellationToken)>> =
        const { std::cell::RefCell::new(None) };
}
pub(super) fn inherit_callback_listener(listener: &TcpListener) -> Option<tokio_util::sync::DropGuard> {
    SPAWNED_CHILD_COPY.with_borrow_mut(|armed| armed.as_mut().map(|(copy, closed)| {
        #[cfg(unix)]
        { use std::os::fd::AsFd; *copy = Some(listener.as_fd().try_clone_to_owned().unwrap()); }
        #[cfg(windows)]
        { use std::os::windows::io::AsSocket; *copy = Some(listener.as_socket().try_clone_to_owned().unwrap()); }
        closed.clone().drop_guard()
    }))
}

#[tokio::test]
async fn pkce_tls_handoff_exchanges_once_with_exact_registration_and_snapshot() {
    let fixture = Fixture::start(vec![Reply::tokens()]).await;
    let transport = transport(); let cancel = CancellationToken::new();
    let login = handoff(&fixture, &transport, &cancel).await;
    let params = authorization(&login);
    assert_eq!(params["code_challenge_method"], "S256");
    assert_eq!(params["response_type"], "code");
    assert_eq!(params["redirect_uri"], "https://controller.example/callback");
    assert_eq!(params["state"].len(), 43);
    assert_eq!(params["code_challenge"].len(), 43);
    assert_eq!(Url::parse(login.authorization_url()).unwrap().path(), "/deployment/oauth/authorize");
    assert!(!format!("{login:?}").contains(&params["state"]));
    let callback = login.callback();
    assert_eq!(callback.submit(&params["redirect_uri"], query("wrong-state", "wrong-code")), Err(GitlabCallbackError::InvalidState));
    assert_eq!(callback.submit("https://another.example/callback", query(&params["state"], "wrong-code")), Err(GitlabCallbackError::InvalidState));
    assert_eq!(callback.submit(&params["redirect_uri"], query(&params["state"], "code+ &=/%canary")), Err(GitlabCallbackError::InvalidState));
    assert!(fixture.seen.lock().is_empty());
    callback.submit(&params["redirect_uri"], query(&params["state"], "code+&=/%canary")).unwrap();
    assert_eq!(callback.submit(&params["redirect_uri"], query(&params["state"], "duplicate")), Err(GitlabCallbackError::InvalidState));
    let acquired = login.wait().await.unwrap();
    assert_eq!(acquired.origin, fixture.origin(ForgeKind::Gitlab));
    assert_eq!(acquired.trust.as_ref().unwrap().policy_ref(), fixture.trust.policy_ref());
    assert_eq!(acquired.method, ForgeAuthMethod::OAuth);
    assert_eq!(acquired.grant, AcquiredGrant::GitlabPkce);
    assert_eq!(acquired.access.as_str(), "access-private-canary");
    assert_eq!(acquired.refresh.as_ref().unwrap().as_str(), "refresh-private-canary");
    assert_eq!(acquired.public_client_id.as_str(), "public-instance-client");
    assert_eq!(acquired.redirect_uri.as_ref().unwrap().as_str(), params["redirect_uri"]);
    assert!(acquired.expires_ms.unwrap() > now_ms().unwrap());
    assert_eq!(format!("{acquired:?}"), "AcquiredForgeCredential([redacted])");
    let seen = fixture.seen.lock(); assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/deployment/oauth/token");
    let fields = form(&seen[0]); assert_eq!(fields.len(), 5);
    assert_eq!(fields["client_id"], params["client_id"]);
    assert_eq!(fields["redirect_uri"], params["redirect_uri"]);
    assert_eq!(fields["code"], "code+&=/%canary");
    assert_eq!(fields["grant_type"], "authorization_code");
    assert_eq!(pkce_challenge(&fields["code_verifier"]), params["code_challenge"]);
    assert!(!seen[0].headers.contains_key("authorization"));
}

#[tokio::test]
async fn real_owner_loopback_rejects_wrong_host_path_then_completes() {
    let fixture = Fixture::start(vec![Reply::tokens()]).await;
    let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirect = format!("http://{}/registered-callback", reserved.local_addr().unwrap());
    let origin = fixture.origin(ForgeKind::Gitlab);
    let transport = transport(); let cancel = CancellationToken::new();
    assert!(GitlabLogin::start(&transport, origin.clone(), Some(fixture.trust.clone()), registration(&origin, &redirect),
        CallbackLocation::OwnerLoopback, Duration::from_secs(60), &cancel).await.is_err());
    drop(reserved);
    let login = GitlabLogin::start(&transport, origin.clone(), Some(fixture.trust.clone()), registration(&origin, &redirect),
        CallbackLocation::OwnerLoopback, Duration::from_secs(60), &cancel).await.unwrap();
    let params = authorization(&login);
    let browser = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let callback_url = format!("{redirect}?{}", query(&params["state"], "local-code").as_str());
    assert_eq!(browser.get(&callback_url).header("host", "untrusted.example").send().await.unwrap().status(), StatusCode::BAD_REQUEST);
    assert_eq!(browser.get(callback_url.replace("registered-callback", "wrong-path")).send().await.unwrap().status(), StatusCode::BAD_REQUEST);
    let response = browser.get(callback_url).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["referrer-policy"], "no-referrer");
    assert_eq!(login.wait().await.unwrap().redirect_uri.unwrap().as_str(), redirect);
    assert_eq!(fixture.seen.lock().len(), 1);
}

#[tokio::test]
async fn independently_random_sessions_and_simultaneous_duplicate_are_fenced() {
    let fixture = Fixture::start(vec![Reply::tokens()]).await;
    let transport = transport(); let cancel = CancellationToken::new();
    let first = handoff(&fixture, &transport, &cancel).await;
    let second = handoff(&fixture, &transport, &cancel).await;
    let a = authorization(&first); let b = authorization(&second);
    assert_ne!(a["state"], b["state"]); assert_ne!(a["code_challenge"], b["code_challenge"]);
    assert_eq!(second.callback().submit(&b["redirect_uri"], query(&a["state"], "cross-session")), Err(GitlabCallbackError::InvalidState));
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let workers: Vec<_> = (0..2).map(|_| {
        let callback = first.callback(); let barrier = barrier.clone(); let params = a.clone();
        std::thread::spawn(move || { barrier.wait(); callback.submit(&params["redirect_uri"], query(&params["state"], "one-code")) })
    }).collect();
    barrier.wait();
    let accepted = workers.into_iter().map(|worker| worker.join().unwrap()).filter(Result::is_ok).count();
    assert_eq!(accepted, 1);
    first.wait().await.unwrap();
    drop(second);
    assert_eq!(fixture.seen.lock().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn stale_cancelled_and_dropped_callbacks_never_exchange() {
    let origin = ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId("https://gitlab.example".into()), provider: ForgeKind::Gitlab,
        web_base: "https://gitlab.example".into(), rest_base: "https://gitlab.example/api/v4".into(),
        graphql_base: None, ca_policy: None, revision: 1 };
    for disposition in ["timeout", "cancel", "drop"] {
        let transport = transport(); let parent = CancellationToken::new();
        let login = GitlabLogin::start(&transport, origin.clone(), None, registration(&origin, "https://controller.example/callback"),
            CallbackLocation::ControllingDevice, Duration::from_secs(1), &parent).await.unwrap();
        let callback = login.callback(); let params = authorization(&login);
        match disposition {
            "timeout" => { tokio::time::advance(Duration::from_secs(2)).await; assert!(login.wait().await.is_err()); },
            "cancel" => { parent.cancel(); assert!(login.wait().await.is_err()); },
            _ => drop(login),
        }
        assert_eq!(callback.submit(&params["redirect_uri"], query(&params["state"], "stale")), Err(GitlabCallbackError::InvalidState));
    }
}

#[tokio::test]
async fn denial_consumes_state_without_exchange_and_cancellation_fences_dispatch() {
    let fixture = Fixture::start(Vec::new()).await;
    let transport = transport(); let cancel = CancellationToken::new();
    let login = handoff(&fixture, &transport, &cancel).await; let params = authorization(&login);
    let callback = login.callback();
    callback.submit(&params["redirect_uri"], Zeroizing::new(format!("state={}&error=access_denied&error_description=private-canary", params["state"]))).unwrap();
    assert!(matches!(login.wait().await, Err(ForgeError::PermissionDenied(_))));
    assert!(callback.submit(&params["redirect_uri"], query(&params["state"], "late")).is_err());
    let login = handoff(&fixture, &transport, &cancel).await; let params = authorization(&login);
    login.callback().submit(&params["redirect_uri"], query(&params["state"], "approved")).unwrap();
    login.cancel(); assert!(matches!(login.wait().await, Err(ForgeError::Cancelled(_))));
    assert!(fixture.seen.lock().is_empty());
}

#[test]
fn callback_parser_rejects_ambiguous_and_unbounded_values() {
    for query in ["state=a&state=b&code=x", "state=a&%73tate=b&code=x", "state=a&code=x&error=access_denied",
        "state=a&code=x&code=y", "state=a&code=", "state=a&code=%ZZ", "state=a&code=%00", "state=a&code=%FF",
        "code=x", "state=a&code=x&unknown=x", "state=a&code=x&error_uri=x&error_uri=y"] {
        assert!(parse_callback(query).is_err(), "{query}");
    }
    assert!(parse_callback(&format!("state=a&code={}", "x".repeat(MAX_CALLBACK_BYTES))).is_err());
    let (state, code) = parse_callback("state=a&code=x%2By").unwrap();
    assert_eq!(state.as_str(), "a"); assert_eq!(code.unwrap().as_str(), "x+y");
}

#[test]
fn forge_pkce_values_are_independent_unpadded_256_bit_secrets() {
    let verifier = random_pkce_value().unwrap();
    let state = random_pkce_value().unwrap();
    assert_ne!(verifier, state);
    for value in [&verifier, &state] {
        assert_eq!(value.len(), 43);
        assert!(value.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'));
        assert_eq!(URL_SAFE_NO_PAD.decode(value.as_bytes()).unwrap().len(), 32);
    }
    // RFC 7636 Appendix B's independently specified S256 vector.
    assert_eq!(pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
}

#[test]
fn forge_callback_errors_are_closed_and_never_include_provider_descriptions() {
    for (provider_error, expected) in [("access_denied", GitlabCallbackError::Declined),
        ("server_error", GitlabCallbackError::Rejected)] {
        let (state, reply) = parse_callback(&format!("state=expected&error={provider_error}&error_description=private-canary")).unwrap();
        assert_eq!(state.as_str(), "expected");
        let error = reply.unwrap_err();
        assert_eq!(error, expected);
        assert!(!format!("{error} {error:?}").contains("private-canary"));
    }
}

#[test]
fn registration_callback_is_exact_not_normalized_or_arbitrary_cleartext() {
    for redirect in ["http://remote.example/callback", "http://localhost:1234/callback", "https://user:secret@controller.example/cb",
        "https://controller.example/cb?existing=query", "https://controller.example/cb#fragment", "https://controller.example/a/../cb",
        "https://CONTROLLER.example/cb", "https://controller.example/\\cb"] {
        assert!(validate_redirect(redirect).is_err());
    }
    assert!(validate_redirect("http://127.0.0.1:1234/callback").is_ok());
    assert!(validate_redirect("https://controller.example/callback").is_ok());
    assert_eq!(pkce_challenge("ks02i3jdikdo2k0dkfodf3m39rjfjsdk0wk349rj3jrhf"), "2i0WFA-0AerkjQm4X4oDEhqA17QIAKNjXpagHBXmO_U");
}

#[tokio::test]
async fn oauth_intents_use_fixed_web_routes_and_never_bearer_or_validators() {
    let fixture = Fixture::start(vec![Reply::json(200, "{}"), Reply::json(400, r#"{"error":"authorization_pending"}"#),
        Reply::json(400, r#"{"error":"slow_down"}"#), Reply::tokens()]).await;
    let transport = transport(); let cancel = CancellationToken::new();
    let github = transport.client(fixture.origin(ForgeKind::Github), Some(fixture.trust.clone()),
        ActorContext::Account { id: ForgeAccountId("selected-account".into()), credential: BearerCredential::new("bearer-private-canary").unwrap() }).unwrap();
    for (index, mut request) in [ApiRequest::github_device_begin("client+ &=/%"),
        ApiRequest::github_device_poll("client+ &=/%", "device+ &=/%"),
        ApiRequest::github_device_refresh("client+ &=/%", "refresh+ &=/%")].into_iter().enumerate().map(|(i, r)| (i, r.unwrap())) {
        request.validators.etag = Some("etag-private-canary".into());
        request.validators.last_modified = Some("date-private-canary".into());
        assert!(!format!("{request:?}").contains("private-canary"));
        let response = github.request(request, &cancel).await.unwrap();
        assert_eq!(response.status, if index == 0 { 200 } else { 400 });
        assert!(!format!("{response:?}").contains("authorization_pending"));
    }
    fixture.client(&transport, ForgeKind::Gitlab).request(ApiRequest::gitlab_authorization_code("client", "code", "https://controller.example/cb", &"v".repeat(43)).unwrap(), &cancel).await.unwrap();
    let seen = fixture.seen.lock(); assert_eq!(seen.len(), 4);
    assert_eq!(seen[0].path, "/deployment/login/device/code");
    assert_eq!(seen[1].path, "/deployment/login/oauth/access_token");
    assert_eq!(seen[2].path, "/deployment/login/oauth/access_token");
    assert_eq!(seen[3].path, "/deployment/oauth/token");
    assert_eq!(form(&seen[0]).len(), 1);
    assert_eq!(form(&seen[0])["client_id"], "client+ &=/%");
    assert_eq!(form(&seen[1])["device_code"], "device+ &=/%");
    assert_eq!(form(&seen[1])["grant_type"], "urn:ietf:params:oauth:grant-type:device_code");
    assert_eq!(form(&seen[2])["refresh_token"], "refresh+ &=/%");
    assert_eq!(form(&seen[2])["grant_type"], "refresh_token");
    for request in seen.iter() {
        assert_eq!(request.headers["content-type"], "application/x-www-form-urlencoded");
        assert_eq!(request.headers["accept"], "application/json");
        for key in ["authorization", "if-none-match", "if-modified-since", "x-github-api-version"] { assert!(!request.headers.contains_key(key)); }
        assert!(!form(request).contains_key("client_secret"));
    }
}

#[tokio::test]
async fn oauth_client_rejects_other_intents_query_provider_mismatch_and_wrong_ca() {
    let fixture = Fixture::start(Vec::new()).await;
    let transport = transport(); let cancel = CancellationToken::new();
    let client = fixture.client(&transport, ForgeKind::Github);
    assert!(client.request(ApiRequest::get("user"), &cancel).await.is_err());
    assert!(client.request(ApiRequest::gitlab_authorization_code("client", "code", "https://controller.example/cb", &"v".repeat(43)).unwrap(), &cancel).await.is_err());
    let mut query = ApiRequest::github_device_begin("client").unwrap(); query.query.push(("target".into(), "https://other.example".into()));
    assert!(client.request(query, &cancel).await.is_err());
    let mut redirect = ApiRequest::github_device_begin("client").unwrap();
    redirect.redirects = RedirectPolicy::SignedDownload { allowed_origins: vec!["https://other.example".into()] };
    assert!(client.request(redirect, &cancel).await.is_err());
    assert!(transport.oauth_client(fixture.origin(ForgeKind::Github), None).is_err());
    let mut system_origin = fixture.origin(ForgeKind::Github); system_origin.ca_policy = None;
    let untrusted = transport.oauth_client(system_origin, None).unwrap();
    assert!(untrusted.request(ApiRequest::github_device_begin("client").unwrap(), &cancel).await.is_err());
    assert!(fixture.seen.lock().is_empty());
}

#[tokio::test]
async fn redirect_and_gateway_failure_are_unknown_and_never_replayed() {
    for status in [302, 307, 502, 500] {
        let mut reply = Reply::json(status, "provider-private-canary");
        reply.redirect = Some("https://other.example/leak".into());
        let fixture = Fixture::start(vec![reply]).await;
        let result = fixture.client(&transport(), ForgeKind::Gitlab)
            .request(ApiRequest::gitlab_authorization_code("client", "code", "https://controller.example/cb", &"v".repeat(43)).unwrap(), &CancellationToken::new()).await;
        assert!(matches!(result, Err(ForgeError::UnknownOutcome(_))));
        assert!(!format!("{result:?}").contains("provider-private-canary"));
        assert_eq!(fixture.seen.lock().len(), 1);
    }
}

#[tokio::test]
async fn bounded_protocol_errors_survive_but_oversized_receipts_do_not() {
    let fixture = Fixture::start(vec![Reply::json(404, "provider-private-canary"), Reply::json(400, r#"{"error":"slow_down"}"#),
        Reply::json(200, &"x".repeat(64 * 1024 + 1))]).await;
    let client = fixture.client(&transport(), ForgeKind::Github); let cancel = CancellationToken::new();
    assert!(matches!(client.request(ApiRequest::github_device_begin("client").unwrap(), &cancel).await, Err(ForgeError::Unsupported(_))));
    let response = client.request(ApiRequest::github_device_poll("client", "code").unwrap(), &cancel).await.unwrap();
    assert_eq!(response.status, 400); assert_eq!(response.body.bytes().unwrap(), br#"{"error":"slow_down"}"#);
    let mut request = ApiRequest::github_device_begin("client").unwrap(); request.max_bytes = usize::MAX;
    assert!(matches!(client.request(request, &cancel).await, Err(ForgeError::UnknownOutcome(_))));
    assert_eq!(fixture.seen.lock().len(), 3);
}

#[tokio::test]
async fn cancellation_after_dispatch_cannot_return_credentials_or_retry_code() {
    let mut reply = Reply::tokens(); reply.hold = Some(Arc::new(Notify::new()));
    let fixture = Fixture::start(vec![reply]).await;
    let cancel = CancellationToken::new(); let transport = transport();
    let login = handoff(&fixture, &transport, &cancel).await; let params = authorization(&login);
    login.callback().submit(&params["redirect_uri"], query(&params["state"], "one-code")).unwrap();
    let task = tokio::spawn(login.wait());
    tokio::time::timeout(Duration::from_secs(3), fixture.received.notified()).await.unwrap();
    cancel.cancel();
    assert!(matches!(task.await.unwrap(), Err(ForgeError::UnknownOutcome(_))));
    assert_eq!(fixture.seen.lock().len(), 1);
}

#[tokio::test]
async fn malformed_mixed_or_unusable_receipts_remain_unknown_after_one_exchange() {
    for body in ["not-json-private-canary", "{}", "null",
        r#"{"access_token":false,"refresh_token":"r","token_type":"bearer","expires_in":7200}"#,
        r#"{"access_token":"private-canary","refresh_token":"r","token_type":"mac","expires_in":7200}"#,
        r#"{"access_token":"private-canary","refresh_token":"r","token_type":"bearer","expires_in":0}"#,
        r#"{"access_token":"private-canary","token_type":"bearer","expires_in":7200}"#,
        r#"{"access_token":"private-canary","refresh_token":"r","token_type":"bearer","expires_in":18446744073709551615}"#,
        r#"{"access_token":"private-canary","refresh_token":"r","token_type":"bearer","expires_in":7200,"created_at":1}"#,
        r#"{"access_token":"private-canary","refresh_token":"r","token_type":"bearer","expires_in":7200,"error":null}"#,
        r#"{"access_token":null,"error":"invalid_grant"}"#,
        r#"{"access_token":"private-canary","refresh_token":"r","token_type":"bearer","expires_in":7200,"error":"invalid_grant"}"#] {
        let fixture = Fixture::start(vec![Reply::json(200, body)]).await;
        let login = handoff(&fixture, &transport(), &CancellationToken::new()).await; let params = authorization(&login);
        let callback = login.callback();
        callback.submit(&params["redirect_uri"], query(&params["state"], "code")).unwrap();
        let result = login.wait().await;
        assert!(matches!(result, Err(ForgeError::UnknownOutcome(_))));
        assert!(!format!("{result:?}").contains("private-canary"));
        assert_eq!(callback.submit(&params["redirect_uri"], query(&params["state"], "code")), Err(GitlabCallbackError::InvalidState));
        assert_eq!(fixture.seen.lock().len(), 1);
    }
}

#[tokio::test]
async fn pure_bounded_oauth_errors_are_known_rejections_without_replay() {
    for (status, body, denied) in [
        (400, r#"{"error":"invalid_grant","error_description":"private-canary"}"#, false),
        (401, r#"{"error":"invalid_client"}"#, false),
        (400, r#"{"error":"unauthorized_client"}"#, false),
        (403, r#"{"error":"access_denied"}"#, true),
    ] {
        let fixture = Fixture::start(vec![Reply::json(status, body)]).await;
        let login = handoff(&fixture, &transport(), &CancellationToken::new()).await;
        let params = authorization(&login); let callback = login.callback();
        callback.submit(&params["redirect_uri"], query(&params["state"], "code")).unwrap();
        let result = login.wait().await;
        if denied { assert!(matches!(result, Err(ForgeError::PermissionDenied(_)))); }
        else { assert!(matches!(result, Err(ForgeError::Auth(_)))); }
        assert!(!format!("{result:?}").contains("private-canary"));
        assert_eq!(callback.submit(&params["redirect_uri"], query(&params["state"], "code")), Err(GitlabCallbackError::InvalidState));
        assert_eq!(fixture.seen.lock().len(), 1);
    }
}

#[tokio::test]
async fn existing_gitlab_refresh_revoke_keep_their_status_and_form_contract() {
    let fixture = Fixture::start(vec![Reply::tokens(), Reply::json(200, "{}"),
        Reply::json(400, r#"{"error":"invalid_grant","error_description":"private-canary"}"#)]).await;
    let transport = transport(); let cancel = CancellationToken::new();
    let client = transport.client(fixture.origin(ForgeKind::Gitlab), Some(fixture.trust.clone()),
        ActorContext::Account { id: ForgeAccountId("existing-account".into()),
            credential: BearerCredential::new("old-access-private-canary").unwrap() }).unwrap();
    client.request(ApiRequest::gitlab_oauth_refresh("original-client", "original-refresh", "http://127.0.0.1:12345/callback").unwrap(), &cancel).await.unwrap();
    client.request(ApiRequest::gitlab_oauth_revoke("original-client", "original-access").unwrap(), &cancel).await.unwrap();
    let rejected = client.request(ApiRequest::gitlab_oauth_refresh("original-client", "expired-refresh", "http://127.0.0.1:12345/callback").unwrap(), &cancel).await;
    assert!(matches!(rejected, Err(ForgeError::Failed(_))));
    assert!(!format!("{rejected:?}").contains("private-canary"));
    let seen = fixture.seen.lock(); assert_eq!(seen.len(), 3);
    assert_eq!(seen[0].path, "/deployment/oauth/token");
    assert_eq!(seen[1].path, "/deployment/oauth/revoke");
    assert_eq!(form(&seen[0])["redirect_uri"], "http://127.0.0.1:12345/callback");
    assert_eq!(form(&seen[0])["refresh_token"], "original-refresh");
    assert_eq!(form(&seen[1])["token"], "original-access");
    assert!(seen.iter().all(|request| !request.headers.contains_key("authorization")));
}

#[tokio::test]
async fn dropping_owner_session_releases_the_registered_listener() {
    let fixture = Fixture::start(Vec::new()).await;
    let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = reserved.local_addr().unwrap();
    let redirect = format!("http://{address}/callback");
    drop(reserved);
    let origin = fixture.origin(ForgeKind::Gitlab);
    let login = GitlabLogin::start(&transport(), origin.clone(), Some(fixture.trust.clone()),
        registration(&origin, &redirect), CallbackLocation::OwnerLoopback,
        Duration::from_secs(60), &CancellationToken::new()).await.unwrap();
    let callback = login.callback(); let params = authorization(&login);
    drop(login);
    // Wait for task abortion to drop the actual bound socket, not a fake signal.
    let rebound = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(listener) = TcpListener::bind(address).await { break listener; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    assert_eq!(rebound.local_addr().unwrap(), address);
    assert!(callback.submit(&redirect, query(&params["state"], "late-code")).is_err());
    assert!(fixture.seen.lock().is_empty());
}

/// A child spawned by any thread holds a copy of the callback listener until
/// it execs. Once the session closes its own descriptor, the registered port
/// must be free on the first bind, so a quick sign-in retry cannot fail busy.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn owner_loopback_teardown_releases_the_port_while_a_spawned_child_holds_a_listener_copy() {
    let fixture = Fixture::start(Vec::new()).await;
    let origin = fixture.origin(ForgeKind::Gitlab);
    for disposition in ["cancel", "drop", "deadline"] {
        let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = reserved.local_addr().unwrap();
        drop(reserved);
        let closed = CancellationToken::new();
        SPAWNED_CHILD_COPY.set(Some((None, closed.clone())));
        let lifetime = Duration::from_secs(if disposition == "deadline" { 1 } else { 60 });
        let login = GitlabLogin::start(&transport(), origin.clone(), Some(fixture.trust.clone()),
            registration(&origin, &format!("http://{address}/callback")), CallbackLocation::OwnerLoopback,
            lifetime, &CancellationToken::new()).await.unwrap();
        let copy = SPAWNED_CHILD_COPY.take().and_then(|(copy, _)| copy).expect("the bind kept a descriptor copy");
        let login = match disposition {
            "cancel" => { login.cancel(); Some(login) },
            "drop" => { drop(login); None },
            _ => { tokio::time::pause(); tokio::time::advance(lifetime).await; Some(login) },
        };
        closed.cancelled().await;
        let rebound = TcpListener::bind(address).await;
        assert!(rebound.is_ok(), "{disposition}: a descriptor copy kept the callback port busy: {rebound:?}");
        drop((rebound, copy, login));
        if disposition == "deadline" { tokio::time::resume(); }
    }
    assert!(fixture.seen.lock().is_empty());
}

/// macOS cannot shut a listening descriptor copy down, so a child that another
/// thread is spawning keeps the registered port listening until its exec. A
/// same-port sign-in retry waits that copy out instead of failing busy.
#[tokio::test]
async fn owner_loopback_replacement_waits_out_a_spawned_child_listener_copy() {
    let fixture = Fixture::start(Vec::new()).await;
    let origin = fixture.origin(ForgeKind::Gitlab);
    for disposition in ["cancel", "drop", "deadline"] {
        // A UDP lease below the automatic range owns the port for the whole
        // iteration; the TCP fixture listener steps aside for the product's.
        let (reserved, lease) = crate::forge_accounts::tests::acquired_native::callback_reservation().await;
        let address = reserved.local_addr().unwrap();
        drop(reserved);
        let redirect = format!("http://{address}/callback");
        let closed = CancellationToken::new();
        SPAWNED_CHILD_COPY.set(Some((None, closed.clone())));
        let lifetime = Duration::from_secs(if disposition == "deadline" { 1 } else { 60 });
        let login = GitlabLogin::start(&transport(), origin.clone(), Some(fixture.trust.clone()),
            registration(&origin, &redirect), CallbackLocation::OwnerLoopback,
            lifetime, &CancellationToken::new()).await.unwrap();
        let copy = SPAWNED_CHILD_COPY.take().and_then(|(copy, _)| copy).expect("the bind kept a descriptor copy");
        let login = match disposition {
            "cancel" => { login.cancel(); Some(login) },
            "drop" => { drop(login); None },
            _ => { tokio::time::pause(); tokio::time::advance(lifetime).await; Some(login) },
        };
        closed.cancelled().await;
        if disposition == "deadline" { tokio::time::resume(); }
        let exec = tokio::spawn(async move { tokio::time::sleep(Duration::from_millis(100)).await; drop(copy); });
        let replacement = GitlabLogin::start(&transport(), origin.clone(), Some(fixture.trust.clone()),
            registration(&origin, &redirect), CallbackLocation::OwnerLoopback,
            Duration::from_secs(60), &CancellationToken::new()).await;
        assert!(replacement.is_ok(), "{disposition}: the replacement must wait out the child's copy: {:?}", replacement.as_ref().err());
        assert_eq!(authorization(replacement.as_ref().unwrap())["redirect_uri"], redirect);
        exec.await.unwrap();
        drop((replacement, login, lease));
    }
    assert!(fixture.seen.lock().is_empty());
}

#[tokio::test]
async fn owner_loopback_occupied_port_fails_within_the_bound_and_stops_on_cancel() {
    let fixture = Fixture::start(Vec::new()).await;
    let origin = fixture.origin(ForgeKind::Gitlab);
    let held = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirect = format!("http://{}/callback", held.local_addr().unwrap());
    tokio::time::pause();
    let started = Instant::now();
    let failure = GitlabLogin::start(&transport(), origin.clone(), Some(fixture.trust.clone()),
        registration(&origin, &redirect), CallbackLocation::OwnerLoopback,
        Duration::from_secs(60), &CancellationToken::new()).await.err();
    let waited = started.elapsed();
    assert!(matches!(failure, Some(ForgeError::Conflict(_))), "{failure:?}");
    assert!(waited >= BUSY_GRACE && waited < BUSY_GRACE + Duration::from_millis(10),
        "an occupied port is retried for the bounded grace, then reported: {waited:?}");

    let parent = CancellationToken::new();
    let pending = tokio::spawn({
        let (transport, origin, trust, redirect, parent) = (transport(), origin.clone(), fixture.trust.clone(), redirect.clone(), parent.clone());
        async move {
            GitlabLogin::start(&transport, origin.clone(), Some(trust), registration(&origin, &redirect),
                CallbackLocation::OwnerLoopback, Duration::from_secs(60), &parent).await.err()
        }
    });
    let started = Instant::now();
    tokio::time::sleep(Duration::from_millis(50)).await;
    parent.cancel();
    let failure = pending.await.unwrap();
    assert!(matches!(failure, Some(ForgeError::Cancelled(_))), "{failure:?}");
    assert!(started.elapsed() < Duration::from_millis(60), "cancellation stops the retry");
    tokio::time::resume();
    drop(held);
    assert!(fixture.seen.lock().is_empty());
}

#[tokio::test]
async fn pkce_refresh_preserves_private_error_receipts_and_original_form_without_headers() {
    let body = r#"{"access_token":"mixed-private-canary","error":"invalid_grant"}"#;
    let fixture = Fixture::start([200, 400, 401, 403].into_iter().map(|status| Reply::json(status, body)).collect()).await;
    let transport = transport(); let cancel = CancellationToken::new();
    let client = transport.client(fixture.origin(ForgeKind::Gitlab), Some(fixture.trust.clone()),
        ActorContext::Account { id: ForgeAccountId("pkce-refresh-account".into()),
            credential: BearerCredential::new("stale-bearer-private-canary").unwrap() }).unwrap();
    for status in [200, 400, 401, 403] {
        let mut request = ApiRequest::gitlab_pkce_refresh("client+ &=/%", "refresh+ &=/%", "http://127.0.0.1:48901/original/callback").unwrap();
        request.validators.etag = Some("etag-private-canary".into());
        request.validators.last_modified = Some("date-private-canary".into());
        assert!(!format!("{request:?}").contains("private-canary"));
        let receipt = client.request(request, &cancel).await.unwrap();
        assert_eq!(receipt.status, status); assert_eq!(receipt.body.bytes().unwrap(), body.as_bytes());
        assert!(!format!("{receipt:?}").contains("mixed-private-canary"));
    }
    let github = fixture.client(&transport, ForgeKind::Github);
    assert!(matches!(github.request(ApiRequest::gitlab_pkce_refresh("client", "refresh", "http://127.0.0.1:48901/callback").unwrap(), &cancel).await,
        Err(ForgeError::Unsupported(_))));
    let mut query = ApiRequest::gitlab_pkce_refresh("client", "refresh", "http://127.0.0.1:48901/callback").unwrap();
    query.query.push(("redirect".into(), "https://other.example/token".into()));
    assert!(matches!(client.request(query, &cancel).await, Err(ForgeError::Input(_))));
    let seen = fixture.seen.lock(); assert_eq!(seen.len(), 4);
    for request in seen.iter() {
        assert_eq!(request.path, "/deployment/oauth/token");
        let fields = form(request); assert_eq!(fields.len(), 4);
        assert_eq!(fields["client_id"], "client+ &=/%"); assert_eq!(fields["refresh_token"], "refresh+ &=/%");
        assert_eq!(fields["redirect_uri"], "http://127.0.0.1:48901/original/callback");
        assert_eq!(fields["grant_type"], "refresh_token"); assert!(!fields.contains_key("client_secret"));
        for header in ["authorization", "if-none-match", "if-modified-since"] { assert!(!request.headers.contains_key(header)); }
    }
}

#[tokio::test]
async fn pkce_refresh_refuses_redirects_oversized_receipts_and_ambiguous_replay() {
    for response in ["redirect", "gateway", "oversized"] {
        let mut reply = match response {
            "redirect" => Reply::json(307, "private-canary"),
            "gateway" => Reply::json(502, "private-canary"),
            _ => Reply::json(400, &"x".repeat(64 * 1024 + 1)),
        };
        reply.redirect = Some("https://other.example/token".into());
        let fixture = Fixture::start(vec![reply]).await;
        let mut request = ApiRequest::gitlab_pkce_refresh("client", "refresh", "http://127.0.0.1:48901/callback").unwrap();
        request.max_bytes = usize::MAX;
        let result = fixture.client(&transport(), ForgeKind::Gitlab).request(request, &CancellationToken::new()).await;
        assert!(matches!(result, Err(ForgeError::UnknownOutcome(_))));
        assert!(!format!("{result:?}").contains("private-canary")); assert_eq!(fixture.seen.lock().len(), 1);
    }
}

#[tokio::test]
async fn pkce_refresh_cancellation_after_dispatch_remains_unknown_once() {
    let mut reply = Reply::tokens(); reply.hold = Some(Arc::new(Notify::new()));
    let fixture = Fixture::start(vec![reply]).await;
    let client = fixture.client(&transport(), ForgeKind::Gitlab); let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move { client.request(ApiRequest::gitlab_pkce_refresh("client", "refresh", "http://127.0.0.1:48901/callback").unwrap(), &cancel).await }
    });
    tokio::time::timeout(Duration::from_secs(3), fixture.received.notified()).await.unwrap();
    cancel.cancel();
    assert!(matches!(task.await.unwrap(), Err(ForgeError::UnknownOutcome(_))));
    assert_eq!(fixture.seen.lock().len(), 1);
}

#[tokio::test]
async fn pkce_refresh_rate_signals_preserve_mixed_malformed_and_pure_private_receipts() {
    for signal in ["retry-after", "remaining", "secondary", "abuse"] {
        for kind in ["mixed", "malformed", "pure"] {
            let description = match signal {
                "secondary" => "secondary rate limit",
                "abuse" => "abuse detection",
                _ => "private-canary",
            };
            let body = match kind {
                "mixed" => format!(r#"{{"access_token":"private-canary","error":"invalid_grant","error_description":"{description}"}}"#),
                "pure" => format!(r#"{{"error":"invalid_grant","error_description":"{description}"}}"#),
                _ => format!("private-canary malformed {description}"),
            };
            let mut reply = Reply::json(403, &body);
            match signal {
                "retry-after" => reply.headers.push(("retry-after", "60")),
                "remaining" => reply.headers.push(("x-ratelimit-remaining", "0")),
                _ => {},
            }
            let fixture = Fixture::start(vec![reply]).await;
            let request = ApiRequest::gitlab_pkce_refresh("client", "refresh", "http://127.0.0.1:48901/callback").unwrap();
            let receipt = fixture.client(&transport(), ForgeKind::Gitlab).request(request, &CancellationToken::new()).await.unwrap();
            assert_eq!(receipt.status, 403); assert_eq!(receipt.body.bytes().unwrap(), body.as_bytes());
            assert!(receipt.truncation.is_none()); assert!(!format!("{receipt:?}").contains("private-canary"));
            assert_eq!(fixture.seen.lock().len(), 1);
        }
    }
}

#[tokio::test]
async fn oversized_pkce_rate_receipts_stay_unknown_and_never_replay() {
    for header_signal in [false, true] {
        let mut reply = Reply::json(403, &format!("secondary rate limit private-canary {}", "x".repeat(64 * 1024)));
        if header_signal { reply.headers.push(("retry-after", "60")); }
        let fixture = Fixture::start(vec![reply]).await;
        let mut request = ApiRequest::gitlab_pkce_refresh("client", "refresh", "http://127.0.0.1:48901/callback").unwrap();
        request.max_bytes = usize::MAX;
        let result = fixture.client(&transport(), ForgeKind::Gitlab).request(request, &CancellationToken::new()).await;
        assert!(matches!(result, Err(ForgeError::UnknownOutcome(_))));
        assert!(!format!("{result:?}").contains("private-canary")); assert_eq!(fixture.seen.lock().len(), 1);
    }
}

#[tokio::test]
async fn typed_receipt_does_not_skip_scheduler_backoff_or_relax_legacy_errors() {
    let mut reply = Reply::json(403, r#"{"error":"invalid_grant"}"#);
    reply.headers.push(("retry-after", "60"));
    let fixture = Fixture::start(vec![reply]).await;
    let client = fixture.client(&transport(), ForgeKind::Gitlab); let cancel = CancellationToken::new();
    assert_eq!(client.request(ApiRequest::gitlab_pkce_refresh("client", "refresh", "http://127.0.0.1:48901/callback").unwrap(), &cancel).await.unwrap().status, 403);
    // The second request cannot spend the still-blocked scope. Its deadline
    // expires in scheduler admission, with no second HTTP request or replay.
    let blocked = client.request(ApiRequest::gitlab_pkce_refresh("client", "another-refresh", "http://127.0.0.1:48901/callback").unwrap(), &cancel).await;
    assert!(matches!(blocked, Err(ForgeError::RateLimited { .. }))); assert_eq!(fixture.seen.lock().len(), 1);
    for legacy in ["refresh", "revoke", "ordinary"] {
        let mut reply = Reply::json(403, r#"{"error":"invalid_grant","error_description":"secondary rate limit private-canary"}"#);
        reply.headers.push(("retry-after", "60"));
        let fixture = Fixture::start(vec![reply]).await;
        let client = transport().client(fixture.origin(ForgeKind::Gitlab), Some(fixture.trust.clone()),
            ActorContext::Account { id: ForgeAccountId("legacy-account".into()), credential: BearerCredential::new("legacy-private-canary").unwrap() }).unwrap();
        let request = match legacy {
            "refresh" => ApiRequest::gitlab_oauth_refresh("client", "refresh", "http://127.0.0.1:48901/callback").unwrap(),
            "revoke" => ApiRequest::gitlab_oauth_revoke("client", "access").unwrap(),
            _ => ApiRequest::mutation(noli_forge::transport::MutationMethod::Post, "user", None),
        };
        let result = client.request(request, &cancel).await;
        assert!(matches!(result, Err(ForgeError::RateLimited { .. })));
        assert!(!format!("{result:?}").contains("private-canary")); assert_eq!(fixture.seen.lock().len(), 1);
    }
}
