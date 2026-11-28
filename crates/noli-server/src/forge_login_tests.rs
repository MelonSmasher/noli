//! Broker consumers use real provider helpers, NativeTransport, TLS sockets,
//! Core and FileStore-backed atomic ingress. These do not exercise unregistered
//! RPC/native-client/UI wiring or establish live-provider/Fleet qualification.
#![allow(clippy::unwrap_used)]

use super::*;
use std::collections::VecDeque;
use http_body_util::BodyExt;
use noli_core::{Core, forge_cache::ForgeResourceCache};
use noli_forge::transport::{CaTrust, TransportConfig};
use noli_ui_api::{ForgeAuthMethod, ForgeKind, ForgeOrigin};
use tokio::{net::TcpListener, sync::Notify, task::{JoinHandle, JoinSet}};
use tokio_rustls::{TlsAcceptor, rustls};
use crate::secrets::{FileStore, SecretStore};

struct Seen { method: String, path: String, headers: axum::http::HeaderMap, body: Vec<u8> }
struct Reply {
    method: &'static str,
    path: &'static str,
    status: u16,
    body: String,
    hold: Option<Arc<Notify>>,
}
impl Reply {
    fn new(method: &'static str, path: &'static str, status: u16, body: &str) -> Self {
        Self { method, path, status, body: body.into(), hold: None }
    }
    fn gitlab_token() -> Self {
        Self::new("POST", "/deployment/oauth/token", 200,
            r#"{"access_token":"broker-access-canary","refresh_token":"broker-refresh-canary","token_type":"bearer","expires_in":7200}"#)
    }
    fn gitlab_user() -> Self {
        Self::new("GET", "/deployment/api/v4/user", 200, r#"{"id":17,"username":"test-member"}"#)
    }
    fn gitlab_token_info() -> Self {
        // Granted scopes can differ from the application's requested `api`.
        Self::new("GET", "/deployment/oauth/token/info", 200,
            r#"{"resource_owner_id":17,"scope":["read_api"]}"#)
    }
    fn github_begin() -> Self {
        Self::new("POST", "/deployment/login/device/code", 200,
            r#"{"device_code":"owner-device-code-canary","user_code":"ABCD-1234","verification_uri":"$BASE/deployment/login/device","expires_in":60,"interval":1}"#)
    }
    fn github_poll(body: &str) -> Self {
        Self::new("POST", "/deployment/login/oauth/access_token", 200, body)
    }
}
struct Fixture {
    base: String,
    trust: CaTrust,
    ca_pem: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    changed: Arc<Notify>,
    task: JoinHandle<()>,
}
impl Drop for Fixture { fn drop(&mut self) { self.task.abort(); } }
impl Fixture {
    async fn start(replies: Vec<Reply>) -> Self {
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        // Its own name: Windows takes a leaf whose issuer equals its subject (rcgen's default for both) as self-signed.
        ca_params.distinguished_name.push(rcgen::DnType::CommonName, "Noli test CA");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign, rcgen::KeyUsagePurpose::CrlSign];
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let ca_pem = ca.pem();
        let trust = CaTrust::from_pem(ca_pem.as_bytes()).unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let certificate = rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap()
            .signed_by(&key, &rcgen::Issuer::from_params(&ca_params, &ca_key)).unwrap();
        let tls = TlsAcceptor::from(Arc::new(rustls::ServerConfig::builder().with_no_client_auth()
            .with_single_cert(vec![certificate.der().clone()], rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into()).unwrap()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("https://{}", listener.local_addr().unwrap());
        let replies = Arc::new(Mutex::new(VecDeque::from(replies.into_iter().map(|mut reply| {
            reply.body = reply.body.replace("$BASE", &base); reply
        }).collect::<Vec<_>>())));
        let seen = Arc::new(Mutex::new(Vec::new())); let changed = Arc::new(Notify::new());
        let task = tokio::spawn({
            let seen = seen.clone(); let changed = changed.clone();
            async move {
                let mut connections = JoinSet::new();
                loop {
                    tokio::select! {
                        joined = connections.join_next(), if !connections.is_empty() => { joined.unwrap().unwrap(); },
                        accepted = listener.accept() => {
                            let (socket, _) = accepted.unwrap(); let tls = tls.clone();
                            let replies = replies.clone(); let seen = seen.clone(); let changed = changed.clone();
                            connections.spawn(async move {
                                let Ok(socket) = tls.accept(socket).await else { return; };
                                let service = hyper::service::service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                                    let replies = replies.clone(); let seen = seen.clone(); let changed = changed.clone();
                                    async move {
                                        let (parts, body) = request.into_parts();
                                        let body = body.collect().await.unwrap().to_bytes();
                                        let reply = replies.lock().pop_front().expect("unexpected provider request or replay");
                                        assert_eq!(parts.method.as_str(), reply.method);
                                        assert_eq!(parts.uri.path(), reply.path);
                                        seen.lock().push(Seen { method: parts.method.to_string(), path: parts.uri.to_string(),
                                            headers: parts.headers, body: body.to_vec() });
                                        changed.notify_waiters();
                                        if let Some(hold) = reply.hold { hold.notified().await; }
                                        Ok::<_, std::convert::Infallible>(hyper::Response::builder().status(reply.status)
                                            .header("content-type", "application/json")
                                            .body(http_body_util::Full::new(axum::body::Bytes::from(reply.body))).unwrap())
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
        Self { base, trust, ca_pem, seen, changed, task }
    }
    fn origin(&self, provider: ForgeKind) -> ForgeOrigin {
        let web = format!("{}/deployment", self.base);
        ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId(web.clone()), provider, web_base: web.clone(),
            rest_base: format!("{web}/api/{}", if provider == ForgeKind::Gitlab { "v4" } else { "v3" }),
            graphql_base: None, ca_policy: Some(self.trust.policy_ref()), revision: 1 }
    }
    async fn received(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let notified = self.changed.notified(); tokio::pin!(notified); notified.as_mut().enable();
                if self.seen.lock().len() >= count { return; }
                notified.await;
            }
        }).await.unwrap();
    }
}

struct Harness {
    directory: tempfile::TempDir,
    core: Arc<Core>,
    store: Arc<FileStore>,
    accounts: Arc<ForgeAccounts>,
    broker: Arc<ForgeLoginBroker>,
    origin: ForgeOrigin,
}
impl Harness {
    fn new(fixture: &Fixture, provider: ForgeKind, limits: ForgeLoginLimits) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let core = Arc::new(Core::open(&directory.path().join("state.db")).unwrap());
        let origin = fixture.origin(provider);
        // Store actual generated CA PEM through the fixture's test-owned material.
        // The account target resolves the persisted policy instead of trusting a
        // broker-supplied certificate or substituting system trust.
        core.put_forge_ca_policy(&fixture.trust.policy_ref(), fixture.ca_pem.as_bytes()).unwrap();
        core.put_forge_origin(&origin).unwrap();
        let store = Arc::new(FileStore::new(directory.path().join("secrets.json")));
        let transport = NativeTransport::new(TransportConfig { mutation_spacing: Duration::ZERO,
            request_timeout: Duration::from_secs(10), ..Default::default() }).unwrap();
        let accounts = ForgeAccounts::new(core.clone(), store.clone(), transport.clone(),
            Arc::new(ForgeResourceCache::open(directory.path()).unwrap()));
        let broker = ForgeLoginBroker::new(accounts.clone(), transport, limits).unwrap();
        Self { directory, core, store, accounts, broker, origin }
    }
    fn gitlab_request(&self) -> ForgeLoginRequest {
        let mut request = ForgeLoginRequest::new(self.origin.clone(), ForgeLoginRegistration::Gitlab(GitlabRegistration {
            origin: self.origin.id.clone(), public_client_id: Zeroizing::new("test-instance-client".into()),
            redirect_uri: Zeroizing::new("http://127.0.0.1:49123/oauth/gitlab/callback".into()), scopes: vec!["api".into()],
        }));
        request.scope = ForgeCredentialScope::ThisMachine;
        request
    }
    fn session(&self) -> ForgeLoginSession { self.broker.open_session(&CancellationToken::new()).unwrap() }
    fn no_accounts(&self) { assert!(self.core.forge_accounts().unwrap().is_empty()); }
}

async fn challenge(observer: &mut ForgeLoginObserver) -> Arc<ForgeLoginChallenge> {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let update = observer.current().unwrap();
            if let Some(challenge) = update.challenge { return challenge; }
            assert!(!update.phase.terminal(), "{:?}", update.phase);
            observer.changed().await.unwrap();
        }
    }).await.unwrap()
}
async fn terminal(observer: &mut ForgeLoginObserver) -> ForgeLoginUpdate {
    // Inspect the private receiver for cleanup tests after the public observer
    // correctly refuses access on disconnect/currentness loss.
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let update = observer.updates.borrow().clone();
            if update.phase.terminal() {
                // This private cleanup observer acknowledges delivery just like
                // current(), while still permitting disconnected-result inspection.
                observer.pending.delivered.notify_one();
                return update;
            }
            observer.updates.changed().await.unwrap();
        }
    }).await.unwrap()
}
async fn drained(broker: &ForgeLoginBroker) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if broker.pending.lock().is_empty() { return; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
}
fn callback(challenge: &ForgeLoginChallenge, code: &str) -> (String, Zeroizing<String>) {
    let ForgeLoginChallengeKind::GitlabPkce { authorization_url, redirect_uri } = &challenge.kind else { panic!("expected PKCE challenge") };
    let url = reqwest::Url::parse(authorization_url).unwrap();
    let state = url.query_pairs().find(|(key, _)| key == "state").unwrap().1.into_owned();
    (redirect_uri.to_string(), Zeroizing::new(url::form_urlencoded::Serializer::new(String::new())
        .append_pair("state", &state).append_pair("code", code).finish()))
}

#[tokio::test]
async fn pkce_handoff_installs_complete_credentials_without_secret_receipts() {
    let fixture = Fixture::start(vec![Reply::gitlab_token(), Reply::gitlab_user(), Reply::gitlab_token_info()]).await;
    let h = Harness::new(&fixture, ForgeKind::Gitlab, ForgeLoginLimits::default());
    let session = h.session(); let controller = session.controller();
    let mut observer = h.broker.begin(&controller, h.gitlab_request()).unwrap();
    let challenge = challenge(&mut observer).await;
    assert_eq!(challenge.origin, h.origin.id); assert_eq!(challenge.scope, ForgeCredentialScope::ThisMachine);
    assert!(fixture.seen.lock().is_empty()); h.no_accounts();
    let (redirect, query) = callback(&challenge, "one-use-code-canary");
    assert!(!format!("{challenge:?} {observer:?}").contains("one-use-code-canary"));
    h.broker.gitlab_callback(&controller, observer.id(), &redirect, query).unwrap();
    let result = terminal(&mut observer).await;
    let ForgeLoginPhase::Succeeded { account } = &result.phase else { panic!("{result:?}") };
    assert!(result.challenge.is_none());
    let installed = h.core.forge_account(account).unwrap().unwrap();
    assert_eq!(installed.method, ForgeAuthMethod::OAuth); assert_eq!(installed.scope, ForgeCredentialScope::ThisMachine);
    assert_eq!(installed.user_id, "17"); assert_eq!(installed.origin, h.origin.id);
    assert_eq!(installed.scopes, vec!["read_api"]);
    let raw = h.store.get(&crate::forge_accounts::secret_key(account)).unwrap().unwrap();
    let secret = crate::forge_accounts::ForgeSecret::decode(&raw).unwrap();
    assert_eq!(secret.access.as_str(), "broker-access-canary");
    assert_eq!(secret.refresh.as_ref().unwrap().as_str(), "broker-refresh-canary");
    assert_eq!(secret.public_client_id.as_deref(), Some("test-instance-client"));
    assert_eq!(secret.redirect_uri.as_deref(), Some(redirect.as_str()));
    assert!(secret.expires_ms.is_some());
    for value in ["broker-access-canary", "broker-refresh-canary", "one-use-code-canary"] {
        assert!(!format!("{result:?}").contains(value));
    }
    for suffix in ["state.db", "state.db-wal"] {
        if let Ok(bytes) = std::fs::read(h.directory.path().join(suffix)) {
            for value in ["broker-access-canary", "broker-refresh-canary", "one-use-code-canary"] {
                assert!(!bytes.windows(value.len()).any(|part| part == value.as_bytes()));
            }
        }
    }
    let seen = fixture.seen.lock();
    assert_eq!(seen[0].method, "POST"); assert!(!seen[0].headers.contains_key("authorization"));
    for request in &seen[1..] {
        assert_eq!(request.headers["authorization"], "Bearer broker-access-canary");
        assert!(request.body.is_empty());
    }
    drop(seen); drained(&h.broker).await;
    assert!(matches!(h.broker.observe(&controller, observer.id()), Err(ForgeLoginFailure::NotFound)));
}

#[tokio::test]
async fn pkce_introspection_for_another_user_cannot_install_credentials() {
    let fixture = Fixture::start(vec![Reply::gitlab_token(), Reply::gitlab_user(),
        Reply::new("GET", "/deployment/oauth/token/info", 200,
            r#"{"resource_owner_id":18,"scope":["api"]}"#),
    ]).await;
    let h = Harness::new(&fixture, ForgeKind::Gitlab, ForgeLoginLimits::default());
    let session = h.session(); let controller = session.controller();
    let mut observer = h.broker.begin(&controller, h.gitlab_request()).unwrap();
    let challenge = challenge(&mut observer).await;
    let (redirect, query) = callback(&challenge, "mismatched-owner-code");
    h.broker.gitlab_callback(&controller, observer.id(), &redirect, query).unwrap();
    let result = terminal(&mut observer).await;
    assert_eq!(result.phase, ForgeLoginPhase::Failed(ForgeLoginFailure::OriginOrAccountChanged));
    assert!(result.challenge.is_none()); h.no_accounts();
    assert!(!h.directory.path().join("secrets.json").exists());
    drained(&h.broker).await;
}

#[tokio::test]
async fn copied_login_id_cannot_observe_cancel_or_submit_from_another_controller() {
    let fixture = Fixture::start(vec![Reply::gitlab_token(), Reply::gitlab_user(), Reply::gitlab_token_info()]).await;
    let h = Harness::new(&fixture, ForgeKind::Gitlab, ForgeLoginLimits::default());
    let first = h.session(); let other = h.session();
    let mut observer = h.broker.begin(&first.controller(), h.gitlab_request()).unwrap();
    let challenge = challenge(&mut observer).await; let id = observer.id();
    let (redirect, query) = callback(&challenge, "approved-code");
    assert!(matches!(h.broker.observe(&other.controller(), id), Err(ForgeLoginFailure::NotFound)));
    assert_eq!(h.broker.cancel(&other.controller(), id), Err(ForgeLoginFailure::NotFound));
    assert_eq!(h.broker.gitlab_callback(&other.controller(), id, &redirect, query.clone()), Err(ForgeLoginFailure::NotFound));
    assert_eq!(h.broker.gitlab_callback(&first.controller(), id, &redirect,
        Zeroizing::new("state=wrong-state&code=wrong-code".into())), Err(ForgeLoginFailure::InvalidCallback));
    assert_eq!(h.broker.gitlab_callback(&first.controller(), id, "http://127.0.0.1:49123/other", query.clone()), Err(ForgeLoginFailure::InvalidCallback));
    assert!(fixture.seen.lock().is_empty());
    h.broker.gitlab_callback(&first.controller(), id, &redirect, query.clone()).unwrap();
    assert!(h.broker.gitlab_callback(&first.controller(), id, &redirect, query).is_err());
    assert!(matches!(terminal(&mut observer).await.phase, ForgeLoginPhase::Succeeded { .. }));
    assert_eq!(fixture.seen.lock().iter().filter(|request| request.method == "POST" && request.path == "/deployment/oauth/token").count(), 1,
        "the duplicate callback must not replay the code exchange");
    drained(&h.broker).await;
}

#[tokio::test]
async fn dropping_a_request_observer_does_not_drop_the_authenticated_session() {
    let fixture = Fixture::start(vec![Reply::gitlab_token(), Reply::gitlab_user(), Reply::gitlab_token_info()]).await;
    let h = Harness::new(&fixture, ForgeKind::Gitlab, ForgeLoginLimits::default());
    let session = h.session(); let controller = session.controller();
    let mut original = h.broker.begin(&controller, h.gitlab_request()).unwrap();
    let challenge = challenge(&mut original).await; let id = original.id();
    drop(original);
    let mut next_request = h.broker.observe(&controller, id).unwrap();
    let (redirect, query) = callback(&challenge, "still-owned-code");
    h.broker.gitlab_callback(&controller, id, &redirect, query).unwrap();
    assert!(matches!(terminal(&mut next_request).await.phase, ForgeLoginPhase::Succeeded { .. }));
    assert_eq!(h.core.forge_accounts().unwrap().len(), 1);
}

#[tokio::test]
async fn connection_guard_and_external_disconnect_each_cancel_cloned_contexts() {
    for drop_guard in [true, false] {
        let fixture = Fixture::start(Vec::new()).await;
        let h = Harness::new(&fixture, ForgeKind::Gitlab, ForgeLoginLimits::default());
        let external = CancellationToken::new();
        let session = h.broker.open_session(&external).unwrap(); let controller = session.controller();
        let mut observer = h.broker.begin(&controller, h.gitlab_request()).unwrap();
        let challenge = challenge(&mut observer).await;
        if drop_guard { drop(session); } else { external.cancel(); }
        let (redirect, query) = callback(&challenge, "late-code");
        assert_eq!(h.broker.gitlab_callback(&controller, observer.id(), &redirect, query), Err(ForgeLoginFailure::Disconnected));
        assert!(matches!(observer.current(), Err(ForgeLoginFailure::Disconnected)));
        assert_eq!(terminal(&mut observer).await.phase, ForgeLoginPhase::Failed(ForgeLoginFailure::Disconnected));
        drained(&h.broker).await; h.no_accounts(); assert!(fixture.seen.lock().is_empty());
    }
}

#[tokio::test]
async fn pending_capacity_and_expiry_release_slots_without_provider_dispatch() {
    let fixture = Fixture::start(Vec::new()).await;
    let h = Harness::new(&fixture, ForgeKind::Gitlab, ForgeLoginLimits { max_pending: 1, lifetime: Duration::from_secs(5) });
    let session = h.session(); let controller = session.controller();
    let mut first = h.broker.begin(&controller, h.gitlab_request()).unwrap();
    let old = challenge(&mut first).await;
    assert!(matches!(h.broker.begin(&controller, h.gitlab_request()), Err(ForgeLoginFailure::Capacity)));
    tokio::time::pause(); tokio::time::advance(Duration::from_secs(6)).await;
    let result = terminal(&mut first).await;
    assert_eq!(result.phase, ForgeLoginPhase::Failed(ForgeLoginFailure::Expired)); assert!(result.challenge.is_none());
    drained(&h.broker).await;
    let (redirect, query) = callback(&old, "expired-code");
    assert_eq!(h.broker.gitlab_callback(&controller, first.id(), &redirect, query), Err(ForgeLoginFailure::NotFound));
    let mut replacement = h.broker.begin(&controller, h.gitlab_request()).unwrap();
    challenge(&mut replacement).await;
    h.broker.cancel(&controller, replacement.id()).unwrap();
    assert_eq!(terminal(&mut replacement).await.phase, ForgeLoginPhase::Failed(ForgeLoginFailure::Cancelled));
    drained(&h.broker).await; h.no_accounts(); assert!(fixture.seen.lock().is_empty());
}

#[tokio::test]
async fn replaced_origin_cancels_pending_callback_and_late_token_response() {
    for after_dispatch in [false, true] {
        let release = Arc::new(Notify::new());
        let replies = if after_dispatch { let mut reply = Reply::gitlab_token(); reply.hold = Some(release.clone()); vec![reply] } else { Vec::new() };
        let fixture = Fixture::start(replies).await;
        let h = Harness::new(&fixture, ForgeKind::Gitlab, ForgeLoginLimits::default());
        let session = h.session(); let controller = session.controller();
        let mut observer = h.broker.begin(&controller, h.gitlab_request()).unwrap();
        let challenge = challenge(&mut observer).await; let (redirect, query) = callback(&challenge, "origin-bound-code");
        if after_dispatch {
            h.broker.gitlab_callback(&controller, observer.id(), &redirect, query.clone()).unwrap();
            fixture.received(1).await;
        }
        let mut replacement = h.origin.clone(); replacement.revision += 1;
        h.core.put_forge_origin(&replacement).unwrap(); h.accounts.origin_changed(&replacement.id);
        release.notify_one();
        let result = terminal(&mut observer).await;
        assert_eq!(result.phase, ForgeLoginPhase::Failed(ForgeLoginFailure::OriginOrAccountChanged));
        assert!(h.broker.gitlab_callback(&controller, observer.id(), &redirect, query).is_err());
        drained(&h.broker).await; h.no_accounts();
        assert_eq!(fixture.seen.lock().len(), usize::from(after_dispatch));
    }
}

#[tokio::test]
async fn disconnect_during_real_identity_validation_cannot_install_late_credentials() {
    let release = Arc::new(Notify::new()); let mut user = Reply::gitlab_user(); user.hold = Some(release.clone());
    let fixture = Fixture::start(vec![Reply::gitlab_token(), user]).await;
    let h = Harness::new(&fixture, ForgeKind::Gitlab, ForgeLoginLimits::default());
    let barrier = Arc::new(InstallationDeliveryBarrier::default());
    *h.broker.installation_delivery.lock() = Some(barrier.clone());
    let session = h.session(); let controller = session.controller();
    let mut observer = h.broker.begin(&controller, h.gitlab_request()).unwrap();
    let challenge = challenge(&mut observer).await; let (redirect, query) = callback(&challenge, "installing-code");
    h.broker.gitlab_callback(&controller, observer.id(), &redirect, query).unwrap(); fixture.received(2).await;
    assert_eq!(observer.current().unwrap().phase, ForgeLoginPhase::Installing);
    drop(session); release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), barrier.reached.notified()).await.unwrap();
    // Compare the actual joined ingress rejection, not whichever cancellation
    // branch happened to wake first around the provider response.
    let rejected = barrier.receipt.lock().clone().expect("real ingress result retained").unwrap_err();
    barrier.release.notify_one();
    assert_eq!(terminal(&mut observer).await.phase, ForgeLoginPhase::Failed(rejected));
    drained(&h.broker).await; h.no_accounts(); assert_eq!(fixture.seen.lock().len(), 2);
}

#[tokio::test]
async fn reconnect_success_does_not_watch_its_retired_acquisition_generation() {
    let fixture = Fixture::start(vec![Reply::gitlab_token(), Reply::gitlab_user(), Reply::gitlab_token_info(),
        Reply::gitlab_token(), Reply::gitlab_user(), Reply::gitlab_token_info()]).await;
    let h = Harness::new(&fixture, ForgeKind::Gitlab, ForgeLoginLimits::default());
    let session = h.session(); let controller = session.controller(); let mut previous = None;
    for expected_generation in [1, 2] {
        let mut request = h.gitlab_request(); request.reconnect = previous.clone();
        let mut observer = h.broker.begin(&controller, request).unwrap();
        let challenge = challenge(&mut observer).await; let (redirect, query) = callback(&challenge, "reconnect-code");
        h.broker.gitlab_callback(&controller, observer.id(), &redirect, query).unwrap();
        let result = terminal(&mut observer).await;
        let ForgeLoginPhase::Succeeded { account } = result.phase else { panic!("{result:?}") };
        if let Some(previous) = previous { assert_eq!(account, previous); }
        assert_eq!(h.core.forge_account(&account).unwrap().unwrap().authorization_generation, expected_generation);
        previous = Some(account); drained(&h.broker).await;
    }
    assert_eq!(h.core.forge_accounts().unwrap().len(), 1);
}

#[tokio::test]
async fn github_device_polling_stays_on_owner_and_installs_verified_app_identity() {
    let fixture = Fixture::start(vec![Reply::github_begin(),
        Reply::github_poll(r#"{"error":"authorization_pending"}"#),
        Reply::github_poll(r#"{"error":"slow_down"}"#),
        Reply::github_poll(r#"{"access_token":"device-access-canary","refresh_token":"device-refresh-canary","token_type":"bearer","expires_in":3600,"refresh_token_expires_in":86400}"#),
        Reply::new("GET", "/deployment/api/v3/user", 200, r#"{"id":19,"login":"github-member"}"#),
        Reply::new("GET", "/deployment/api/v3/user/installations", 200, r#"{"total_count":1,"installations":[{"id":701}]}"#),
    ]).await;
    let h = Harness::new(&fixture, ForgeKind::Github, ForgeLoginLimits::default());
    let session = h.session(); let controller = session.controller();
    let mut request = ForgeLoginRequest::new(h.origin.clone(), ForgeLoginRegistration::Github {
        public_client_id: Zeroizing::new("explicit-test-github-client".into()),
    }); request.scope = ForgeCredentialScope::ThisMachine;
    let mut observer = h.broker.begin(&controller, request).unwrap();
    let challenge = challenge(&mut observer).await;
    let ForgeLoginChallengeKind::GithubDevice { verification_uri, user_code } = &challenge.kind else { panic!("expected device challenge") };
    assert_eq!(verification_uri.as_str(), format!("{}/deployment/login/device", fixture.base));
    assert_eq!(user_code.as_str(), "ABCD-1234");
    assert!(!format!("{challenge:?} {observer:?}").contains("owner-device-code-canary"));
    let mut saw_slow_down = false;
    let result = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let update = observer.current().unwrap();
            saw_slow_down |= matches!(update.phase, ForgeLoginPhase::AwaitingApproval { slow_down: true, .. });
            if update.phase.terminal() { break update; }
            observer.changed().await.unwrap();
        }
    }).await.unwrap();
    assert!(saw_slow_down);
    let ForgeLoginPhase::Succeeded { account } = result.phase else { panic!("{result:?}") };
    let installed = h.core.forge_account(&account).unwrap().unwrap();
    assert_eq!(installed.method, ForgeAuthMethod::GithubApp); assert_eq!(installed.installations, vec!["701"]);
    let seen = fixture.seen.lock(); assert_eq!(seen.len(), 6);
    for request in seen.iter().filter(|request| request.method == "POST") {
        assert!(!request.headers.contains_key("authorization"));
        if request.path.ends_with("/access_token") {
            assert!(url::form_urlencoded::parse(&request.body).any(|(key, value)| key == "device_code" && value == "owner-device-code-canary"));
        }
    }
}

#[test]
fn default_scope_and_redacted_registration_do_not_mint_controller_authority() {
    let request = ForgeLoginRequest::new(noli_forge::origins::default_origin(ForgeKind::Github, "https://configured.example").unwrap(),
        ForgeLoginRegistration::Github { public_client_id: Zeroizing::new("client-canary".into()) });
    assert_eq!(request.scope, ForgeCredentialScope::Fleet);
    assert!(!format!("{request:?}").contains("client-canary"));
    assert_eq!(ForgeLoginId::from_uuid(uuid::Uuid::nil()).as_uuid(), uuid::Uuid::nil());
}

#[tokio::test]
async fn broker_preserves_unknown_exchange_and_definitive_denial_without_installing() {
    for (status, body, expected) in [
        (200, r#"{"access_token":"private-canary","refresh_token":"r","token_type":"bearer","expires_in":3600,"error":"invalid_grant"}"#,
            ForgeLoginFailure::UnknownOutcome),
        (400, r#"{"error":"access_denied","error_description":"private-canary"}"#, ForgeLoginFailure::Denied),
    ] {
        let fixture = Fixture::start(vec![Reply::new("POST", "/deployment/oauth/token", status, body)]).await;
        let h = Harness::new(&fixture, ForgeKind::Gitlab, ForgeLoginLimits::default());
        let session = h.session(); let controller = session.controller();
        let mut observer = h.broker.begin(&controller, h.gitlab_request()).unwrap();
        let challenge = challenge(&mut observer).await; let (redirect, query) = callback(&challenge, "consumed-code");
        h.broker.gitlab_callback(&controller, observer.id(), &redirect, query.clone()).unwrap();
        let result = terminal(&mut observer).await;
        assert_eq!(result.phase, ForgeLoginPhase::Failed(expected)); assert!(result.challenge.is_none());
        assert!(!format!("{result:?}").contains("private-canary"));
        assert!(h.broker.gitlab_callback(&controller, observer.id(), &redirect, query).is_err());
        drained(&h.broker).await; h.no_accounts(); assert_eq!(fixture.seen.lock().len(), 1);
    }
}

#[tokio::test]
async fn disconnect_during_device_begin_never_delivers_late_challenge_or_polls() {
    let release = Arc::new(Notify::new()); let mut reply = Reply::github_begin(); reply.hold = Some(release.clone());
    let fixture = Fixture::start(vec![reply]).await;
    let h = Harness::new(&fixture, ForgeKind::Github, ForgeLoginLimits::default());
    let session = h.session(); let controller = session.controller();
    let request = ForgeLoginRequest::new(h.origin.clone(), ForgeLoginRegistration::Github {
        public_client_id: Zeroizing::new("explicit-test-github-client".into()),
    });
    let mut observer = h.broker.begin(&controller, request).unwrap();
    fixture.received(1).await;
    assert_eq!(observer.current().unwrap().phase, ForgeLoginPhase::Starting);
    drop(session); release.notify_one();
    let result = terminal(&mut observer).await;
    assert_eq!(result.phase, ForgeLoginPhase::Failed(ForgeLoginFailure::Disconnected)); assert!(result.challenge.is_none());
    drained(&h.broker).await; h.no_accounts(); assert_eq!(fixture.seen.lock().len(), 1);
}

#[tokio::test]
async fn authenticated_context_is_bound_to_its_owner_broker_not_caller_strings() {
    let fixture = Fixture::start(Vec::new()).await;
    let first = Harness::new(&fixture, ForgeKind::Gitlab, ForgeLoginLimits::default());
    let second = Harness::new(&fixture, ForgeKind::Gitlab, ForgeLoginLimits::default());
    let session = first.session();
    assert!(matches!(second.broker.begin(&session.controller(), second.gitlab_request()), Err(ForgeLoginFailure::UnauthorizedController)));
    assert!(matches!(first.broker.observe(&session.controller(), ForgeLoginId::from_uuid(uuid::Uuid::nil())), Err(ForgeLoginFailure::NotFound)));
    assert!(fixture.seen.lock().is_empty()); first.no_accounts(); second.no_accounts();
}

#[tokio::test]
async fn committed_installation_result_survives_cancellation_and_expiry_before_observation() {
    for disposition in ["session", "explicit", "expiry"] {
        let fixture = Fixture::start(vec![Reply::gitlab_token(), Reply::gitlab_user(), Reply::gitlab_token_info()]).await;
        let h = Harness::new(&fixture, ForgeKind::Gitlab, ForgeLoginLimits { max_pending: 1, lifetime: Duration::from_secs(60) });
        let barrier = Arc::new(InstallationDeliveryBarrier::default());
        *h.broker.installation_delivery.lock() = Some(barrier.clone());
        let mut session = Some(h.session()); let controller = session.as_ref().unwrap().controller();
        let mut observer = h.broker.begin(&controller, h.gitlab_request()).unwrap();
        let challenge = challenge(&mut observer).await; let (redirect, query) = callback(&challenge, "committed-code");
        h.broker.gitlab_callback(&controller, observer.id(), &redirect, query).unwrap();
        tokio::time::timeout(Duration::from_secs(10), barrier.reached.notified()).await.unwrap();
        // This witnesses the concrete detached ingress's returned Ok, not an
        // inference from an intermediate Core Ready row or a mocked install.
        let committed = barrier.receipt.lock().clone().expect("real ingress result retained").unwrap();
        assert_eq!(observer.current().unwrap().phase, ForgeLoginPhase::Installing);
        match disposition {
            "session" => drop(session.take()),
            "explicit" => h.broker.cancel(&controller, observer.id()).unwrap(),
            _ => { tokio::time::pause(); tokio::time::advance(Duration::from_secs(61)).await; },
        }
        tokio::time::timeout(Duration::from_secs(5), barrier.cancellation_observed.notified()).await.unwrap();
        assert!(h.broker.pending.lock().contains_key(&observer.id()));
        assert_eq!(observer.updates.borrow().phase, ForgeLoginPhase::Installing);
        assert!(observer.updates.borrow().challenge.is_none());
        barrier.release.notify_one();
        let result = terminal(&mut observer).await;
        assert_eq!(result.phase, ForgeLoginPhase::Succeeded { account: committed.clone() });
        assert!(result.challenge.is_none());
        assert_eq!(h.core.forge_account(&committed).unwrap().unwrap().method, ForgeAuthMethod::OAuth);
        assert!(h.store.get(&crate::forge_accounts::secret_key(&committed)).unwrap().is_some());
        if disposition == "session" {
            assert!(matches!(observer.current(), Err(ForgeLoginFailure::Disconnected)));
        } else { assert_eq!(observer.current().unwrap().phase, result.phase); }
        drained(&h.broker).await;
        if disposition == "expiry" { tokio::time::resume(); }
    }
}

#[tokio::test]
async fn begin_never_adopts_an_origin_changed_after_configuration() {
    let fixture = Fixture::start(vec![]).await;
    let h = Harness::new(&fixture, ForgeKind::Gitlab, ForgeLoginLimits::default());
    let request = h.gitlab_request();
    let mut changed = h.origin.clone(); changed.revision += 1;
    h.core.put_forge_origin(&changed).unwrap();
    let session = h.session();
    assert!(matches!(h.broker.begin(&session.controller(), request), Err(ForgeLoginFailure::OriginOrAccountChanged)));
    assert!(fixture.seen.lock().is_empty()); h.no_accounts();
}

#[tokio::test]
async fn scoped_gitlab_tokens_validate_self_and_fence_read_only_writes() {
    use noli_forge::transport::{ApiRequest, ForgeRequester, MutationMethod};
    for scope in ["read_api", "api"] {
        let body = serde_json::json!({"id":71,"user_id":17,"active":true,"revoked":false,"scopes":[scope]}).to_string();
        let mut replies = vec![Reply::gitlab_user(), Reply::new("GET", "/deployment/api/v4/personal_access_tokens/self", 200, &body),
            Reply::new("GET", "/deployment/api/v4/projects/17", 200, r#"{"id":17}"#)];
        if scope == "api" { replies.push(Reply::new("POST", "/deployment/api/v4/projects/17/issues", 201, r#"{"id":19}"#)); }
        let fixture = Fixture::start(replies).await;
        let h = Harness::new(&fixture, ForgeKind::Gitlab, ForgeLoginLimits::default());
        let cancel = CancellationToken::new();
        let account = h.accounts.connect_token(&h.origin.id, Zeroizing::new("scoped-self-canary".into()), ForgeCredentialScope::ThisMachine, &cancel).await.unwrap();
        assert_eq!(account.scopes, vec![scope]); assert_eq!(account.method, ForgeAuthMethod::ScopedToken);
        let client = h.accounts.client_for_origin(&h.origin.id, &account.id).await.unwrap();
        client.request(ApiRequest::get("projects/17"), &cancel).await.unwrap();
        let result = client.request(ApiRequest::mutation(MutationMethod::Post, "projects/17/issues", Some(serde_json::to_vec(&serde_json::json!({"title":"test"})).unwrap())), &cancel).await;
        if scope == "api" { assert_eq!(result.unwrap().status, 201); }
        else { assert!(matches!(result, Err(ForgeError::PermissionDenied(_)))); }
        assert_eq!(fixture.seen.lock().len(), if scope == "api" { 4 } else { 3 });
    }
}

#[tokio::test]
async fn invalid_scoped_token_metadata_never_installs_a_credential() {
    for metadata in [
        serde_json::json!({"id":71,"user_id":17,"active":true,"revoked":false,"scopes":["read_repository"]}),
        serde_json::json!({"id":71,"user_id":18,"active":true,"revoked":false,"scopes":["api"]}),
        serde_json::json!({"id":71,"user_id":17,"active":false,"revoked":false,"scopes":["api"]}),
        serde_json::json!({"id":71,"user_id":17,"active":true,"revoked":true,"scopes":["api"]}),
        serde_json::json!({"id":71,"user_id":17,"active":true,"revoked":false,"scopes":["api","secret-canary!"]}),
        serde_json::json!({"message":"untrusted-response-canary"}),
    ] {
        let fixture = Fixture::start(vec![Reply::gitlab_user(), Reply::new("GET", "/deployment/api/v4/personal_access_tokens/self", 200, &metadata.to_string())]).await;
        let h = Harness::new(&fixture, ForgeKind::Gitlab, ForgeLoginLimits::default());
        let error = h.accounts.connect_token(&h.origin.id, Zeroizing::new("scoped-self-canary".into()), ForgeCredentialScope::ThisMachine, &CancellationToken::new()).await.unwrap_err();
        assert!(!format!("{error:?}").contains("canary")); h.no_accounts();
        assert_eq!(fixture.seen.lock().len(), 2);
    }
}
