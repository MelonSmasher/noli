//! Credential-free runtime qualification of the real native forge transport.
//! `cargo run -p noli-forge --example native_transport_smoke`
//! Add `--live-public` for explicitly anonymous public metadata probes.
//! `--review-regressions` runs only the four public-contract review scenarios.
//! Fixture keys are generated in memory and never touch the user's trust store.
#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::collections::VecDeque;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use noli_forge::ForgeError;
use noli_forge::transport::{
    ActorContext, ApiRequest, ApiResponse, BearerCredential, CaTrust, ForgeClient, ForgeRequester,
    MutationMethod, NativeTransport, PageLimits, Priority, RedirectPolicy, TransportConfig,
    Truncation, paginate_graphql, paginate_rest,
};
use noli_ui_api::{ForgeAccountId, ForgeKind, ForgeOrigin, ForgeOriginId};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::{JoinHandle, JoinSet};
use tokio_rustls::{TlsAcceptor, rustls};
use tokio_util::sync::CancellationToken;

pub type SmokeResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone)]
struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    delay: Duration,
    disconnect: bool,
    missing_bytes: usize,
    stream_bytes: Option<usize>,
}

impl Reply {
    fn json(status: u16, body: Value) -> Self {
        Self::bytes(status, serde_json::to_vec(&body).unwrap())
    }
    fn bytes(status: u16, body: Vec<u8>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body,
            delay: Duration::ZERO,
            disconnect: false,
            missing_bytes: 0,
            stream_bytes: None,
        }
    }
    fn zero_stream(bytes:usize)->Self {
        let mut reply=Self::bytes(200,vec![]);reply.stream_bytes=Some(bytes);reply
    }
    fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
    fn delayed(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

struct Seen {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    at: Instant,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

type Handler = Arc<dyn Fn(&Seen) -> Reply + Send + Sync>;

struct Fixture {
    base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    changed: Arc<Notify>,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.cancel();
        self.task.abort();
    }
}

impl Fixture {
    async fn start(handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> Self {
        Self::serve(Arc::new(handler), None).await
    }

    async fn replay(replies: Vec<Reply>) -> Self {
        let replies = Mutex::new(VecDeque::from(replies));
        Self::start(move |_| {
            replies
                .lock()
                .pop_front()
                .expect("unexpected extra HTTP attempt")
        })
        .await
    }

    async fn serve(handler: Handler, tls: Option<TlsAcceptor>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!(
            "{}://{}",
            if tls.is_some() { "https" } else { "http" },
            listener.local_addr().unwrap()
        );
        let seen = Arc::new(Mutex::new(Vec::new()));
        let changed = Arc::new(Notify::new());
        let stop = CancellationToken::new();
        let task = tokio::spawn({
            let seen = seen.clone();
            let changed = changed.clone();
            let stop = stop.clone();
            async move {
                let mut connections = JoinSet::new();
                loop {
                    tokio::select! {
                        biased;
                        _ = stop.cancelled() => break,
                        Some(result) = connections.join_next(), if !connections.is_empty() => { result.unwrap(); },
                        accepted = listener.accept() => {
                            let (socket, _) = accepted.unwrap();
                            let tls = tls.clone(); let handler = handler.clone(); let seen = seen.clone(); let changed = changed.clone();
                            connections.spawn(async move {
                                if let Some(tls) = tls {
                                    if let Ok(stream) = tls.accept(socket).await { serve_connection(stream, handler, seen, changed).await; }
                                } else { serve_connection(socket, handler, seen, changed).await; }
                            });
                        }
                    }
                }
                connections.abort_all();
            }
        });
        Self {
            base,
            seen,
            changed,
            stop,
            task,
        }
    }

    fn origin(&self) -> ForgeOrigin {
        origin(&self.base, ForgeKind::Gitlab)
    }

    fn client(&self, transport: &NativeTransport, id: &str) -> ForgeClient {
        transport.client(self.origin(), None, actor(id)).unwrap()
    }

    async fn wait_for(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let changed = self.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if self.seen.lock().len() >= count {
                    break;
                }
                changed.await;
            }
        })
        .await
        .expect("fixture did not receive the expected request");
    }
}

async fn serve_connection<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    handler: Handler,
    seen: Arc<Mutex<Vec<Seen>>>,
    changed: Arc<Notify>,
) {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    let (header_end, body_len) = loop {
        let count = stream.read(&mut chunk).await.unwrap_or(0);
        if count == 0 {
            return;
        }
        bytes.extend_from_slice(&chunk[..count]);
        assert!(bytes.len() <= 2 * 1024 * 1024, "unbounded fixture request");
        if let Some(index) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
            let header = String::from_utf8_lossy(&bytes[..index]);
            let len = header
                .lines()
                .find_map(|line| {
                    line.split_once(':')
                        .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                })
                .map(|(_, value)| value.trim().parse::<usize>().unwrap())
                .unwrap_or(0);
            break (index + 4, len);
        }
    };
    while bytes.len() < header_end + body_len {
        let count = stream.read(&mut chunk).await.unwrap_or(0);
        if count == 0 {
            return;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    let header = String::from_utf8_lossy(&bytes[..header_end]);
    let mut lines = header.lines();
    let mut first = lines.next().unwrap().split_ascii_whitespace();
    let request = Seen {
        method: first.next().unwrap().into(),
        target: first.next().unwrap().into(),
        headers: lines
            .filter_map(|line| line.split_once(':'))
            .map(|(key, value)| (key.into(), value.trim().into()))
            .collect(),
        body: bytes[header_end..header_end + body_len].to_vec(),
        at: Instant::now(),
    };
    let reply = handler(&request);
    seen.lock().push(request);
    changed.notify_waiters();
    if reply.disconnect {
        return;
    }
    tokio::time::sleep(reply.delay).await;
    let mut headers=if reply.stream_bytes.is_some() {
        format!("HTTP/1.1 {} Fixture\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n",reply.status)
    }else {
        format!("HTTP/1.1 {} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n",reply.status,reply.body.len()+reply.missing_bytes)
    };
    for (name, value) in reply.headers {
        headers.push_str(&format!("{name}: {value}\r\n"));
    }
    headers.push_str("\r\n");
    let _ = stream.write_all(headers.as_bytes()).await;
    if let Some(mut remaining)=reply.stream_bytes {
        let chunk=[0u8;64*1024];
        while remaining>0 {
            let size=remaining.min(chunk.len());let prefix=format!("{size:x}\r\n");
            if stream.write_all(prefix.as_bytes()).await.is_err() || stream.write_all(&chunk[..size]).await.is_err() || stream.write_all(b"\r\n").await.is_err() {return;}
            remaining-=size;
        }
        let _=stream.write_all(b"0\r\n\r\n").await;
    }else {let _=stream.write_all(&reply.body).await;}
    let _ = stream.shutdown().await;
}

fn origin(base: &str, provider: ForgeKind) -> ForgeOrigin {
    ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId(base.into()),
    provider,
    web_base: base.into(),
    rest_base: format!("{base}/api/v4"),
    graphql_base: Some(format!("{base}/api/graphql")),
    ca_policy: None,
    revision: 1, }
}

fn actor(id: &str) -> ActorContext {
    ActorContext::Account {
        id: ForgeAccountId(id.into()),
        credential: BearerCredential::new("fixture-credential-canary").unwrap(),
    }
}

fn config() -> TransportConfig {
    TransportConfig {
        allow_loopback_http: true,
        request_timeout: Duration::from_secs(8),
        secondary_backoff: Duration::from_millis(120),
        mutation_spacing: Duration::from_millis(100),
        ..TransportConfig::default()
    }
}

pub async fn rate_limits() -> SmokeResult {
    let fixture = Fixture::replay(vec![
        Reply::json(429, json!({"message":"rate limit exceeded"})).header("Retry-After", "1"),
        Reply::json(200, json!({"ok":true})),
        Reply::json(
            403,
            json!({"message":"You have exceeded a secondary rate limit"}),
        ),
        Reply::json(200, json!({"ok":true})),
    ])
    .await;
    let transport = NativeTransport::new(config())?;
    let client = fixture.client(&transport, "rates");
    let cancel = CancellationToken::new();
    let before = Instant::now();
    assert_eq!(
        client
            .request(ApiRequest::get("rate"), &cancel)
            .await?
            .status,
        200
    );
    let retry_elapsed = before.elapsed();
    assert!(retry_elapsed >= Duration::from_secs(1));
    let before = Instant::now();
    assert_eq!(
        client
            .request(ApiRequest::get("secondary"), &cancel)
            .await?
            .status,
        200
    );
    let secondary_elapsed = before.elapsed();
    assert!(secondary_elapsed >= Duration::from_millis(120));
    assert_eq!(fixture.seen.lock().len(), 4);

    let retry_date = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(2));
    let retry_deadline = httpdate::parse_http_date(&retry_date)?;
    let dated = Fixture::replay(vec![
        Reply::json(429, json!({})).header("Retry-After", retry_date),
        Reply::json(200, json!({})),
    ])
    .await;
    dated
        .client(&transport, "date")
        .request(ApiRequest::get("date"), &cancel)
        .await?;
    assert!(SystemTime::now() >= retry_deadline);

    let reset_epoch = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + 30;
    let remote = Fixture::replay(vec![
        Reply::json(200, json!({}))
            .header("RateLimit-Remaining", "1")
            .header("RateLimit-Limit", "10")
            .header("RateLimit-Reset", reset_epoch.to_string()),
        Reply::json(200, json!({}))
            .header("RateLimit-Remaining", "0")
            .header("RateLimit-Limit", "10")
            .header("RateLimit-Reset", reset_epoch.to_string()),
    ])
    .await;
    let remote_client = remote.client(&transport, "remote-budget");
    remote_client
        .request(ApiRequest::get("observe"), &cancel)
        .await?;
    let watcher_cancel = CancellationToken::new();
    let waiter = tokio::spawn({
        let client = remote_client.clone();
        let cancel = watcher_cancel.clone();
        async move {
            let mut request =
                ApiRequest::graphql_query("query { currentUser { id } }", json!({}), 1).unwrap();
            request.priority = Priority::Watcher;
            client.request(request, &cancel).await
        }
    });
    tokio::task::yield_now().await;
    remote_client
        .request(ApiRequest::get("interactive"), &cancel)
        .await?;
    assert!(!waiter.is_finished());
    watcher_cancel.cancel();
    assert!(matches!(waiter.await?, Err(ForgeError::Cancelled(_))));
    assert_eq!(remote.seen.lock().len(), 2);

    let reset = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + 2;
    let reset_at = jiff::Timestamp::from_second(reset as i64)?.to_string();
    let fixture = Fixture::replay(vec![
        Reply::json(200, json!({"data":{"rateLimit":{"cost":7,"remaining":0,"resetAt":reset_at},"ok":true}})),
        Reply::json(200, json!({"data":{"rateLimit":{"cost":1,"remaining":100,"resetAt":reset_at},"ok":true}})),
        Reply::json(200, json!({"errors":[{"message":"Query has complexity of 301, which exceeds max complexity of 250"}]})),
    ]).await;
    let mut github_origin = fixture.origin();
    github_origin.provider = ForgeKind::Github;
    let client = transport.client(github_origin, None, actor("graphql"))?;
    let query = || {
        ApiRequest::graphql_query(
            "query { rateLimit { cost remaining resetAt } }",
            json!({}),
            1,
        )
        .unwrap()
    };
    client.request(query(), &cancel).await?;
    client.request(query(), &cancel).await?;
    assert!(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() >= reset);
    assert!(matches!(
        client.request(query(), &cancel).await,
        Err(ForgeError::Unsupported(_))
    ));
    assert_eq!(fixture.seen.lock().len(), 3);
    let limited = Fixture::replay(vec![
        Reply::json(429, json!({})).header("Retry-After", "10"),
    ])
    .await;
    let short = NativeTransport::new(TransportConfig {
        request_timeout: Duration::from_millis(200),
        ..config()
    })?;
    assert!(matches!(
        limited
            .client(&short, "deadline")
            .request(ApiRequest::get("limited"), &cancel)
            .await,
        Err(ForgeError::RateLimited { .. })
    ));
    assert_eq!(limited.seen.lock().len(), 1);
    println!(
        "PASS rate Retry-After={}ms secondary={}ms GraphQL exhaustion/reset and GitLab complexity",
        retry_elapsed.as_millis(),
        secondary_elapsed.as_millis()
    );
    Ok(())
}

pub async fn priority_and_accounts() -> SmokeResult {
    let fixture = Fixture::start(|_| Reply::json(200, json!({"ok":true}))).await;
    let transport = NativeTransport::new(TransportConfig {
        requests_per_window: 4,
        interactive_reserve: 1,
        budget_window: Duration::from_secs(30),
        ..config()
    })?;
    let client = fixture.client(&transport, "actor-one");
    let cancel = CancellationToken::new();
    let watch = || {
        let mut r = ApiRequest::get("watch");
        r.priority = Priority::Watcher;
        r
    };
    for _ in 0..3 {
        client.request(watch(), &cancel).await?;
    }
    let waiting_cancel = CancellationToken::new();
    let waiting = tokio::spawn({
        let client = client.clone();
        let cancel = waiting_cancel.clone();
        async move { client.request(watch(), &cancel).await }
    });
    tokio::task::yield_now().await;
    let before = Instant::now();
    assert_eq!(
        client
            .request(ApiRequest::get("interactive"), &cancel)
            .await?
            .status,
        200
    );
    let interactive = before.elapsed();
    assert!(interactive < Duration::from_secs(1));
    assert!(!waiting.is_finished());
    let other = fixture.client(&transport, "actor-two");
    assert_eq!(other.request(watch(), &cancel).await?.status, 200);
    // Renewed credentials and origin revisions must not reset the account budget.
    let mut revised = fixture.origin();
    revised.revision += 1;
    let renewed = transport.client(revised, None, actor("actor-one"))?;
    let renewed_cancel = CancellationToken::new();
    let pending = tokio::spawn({
        let c = renewed_cancel.clone();
        async move { renewed.request(ApiRequest::get("renewed"), &c).await }
    });
    tokio::task::yield_now().await;
    assert!(!pending.is_finished());
    waiting_cancel.cancel();
    renewed_cancel.cancel();
    assert!(matches!(waiting.await?, Err(ForgeError::Cancelled(_))));
    assert!(matches!(pending.await?, Err(ForgeError::Cancelled(_))));
    assert_eq!(fixture.seen.lock().len(), 5);
    println!(
        "PASS priority interactive={}us during watcher exhaustion; actor isolation; renewal/revision preserve budgets",
        interactive.as_micros()
    );
    Ok(())
}

pub async fn redirects() -> SmokeResult {
    let target = Fixture::start(|_| Reply::json(200, json!({"artifact":"bounded"}))).await;
    let location = format!("{}/signed?fixture-signature=not-a-secret", target.base);
    let fixture =
        Fixture::start(move |_| Reply::bytes(302, Vec::new()).header("Location", location.clone()))
            .await;
    let transport = NativeTransport::new(config())?;
    let client = fixture.client(&transport, "redirect");
    let cancel = CancellationToken::new();
    assert!(matches!(
        client.request(ApiRequest::get("artifact"), &cancel).await,
        Err(ForgeError::PermissionDenied(_))
    ));
    assert!(target.seen.lock().is_empty());
    let mut request = ApiRequest::get("artifact");
    request.redirects = RedirectPolicy::SignedDownload {
        allowed_origins: vec![target.base.clone()],
    };
    let response = client.request(request, &cancel).await?;
    assert_eq!(response.json::<Value>()?["artifact"], "bounded");
    assert!(
        fixture
            .seen
            .lock()
            .iter()
            .all(|request| request.header("authorization")
                == Some("Bearer fixture-credential-canary"))
    );
    assert!(
        target
            .seen
            .lock()
            .iter()
            .all(|request| request.header("authorization").is_none())
    );
    assert_eq!(target.seen.lock().len(), 1);

    // Leaving the origin permanently strips auth, including a return hop.
    let return_location = Arc::new(Mutex::new(String::new()));
    let middle = Fixture::start({
        let location = return_location.clone();
        move |_| Reply::bytes(302, Vec::new()).header("Location", location.lock().clone())
    })
    .await;
    let middle_url = format!("{}/signed", middle.base);
    let first = Fixture::start(move |request| {
        if request.target == "/api/v4/return" {
            Reply::json(200, json!({"returned":true}))
        } else {
            Reply::bytes(302, Vec::new()).header("Location", middle_url.clone())
        }
    })
    .await;
    *return_location.lock() = format!("{}/api/v4/return", first.base);
    let mut request = ApiRequest::get("artifact");
    request.redirects = RedirectPolicy::SignedDownload {
        allowed_origins: vec![middle.base.clone()],
    };
    first
        .client(&transport, "chain")
        .request(request, &cancel)
        .await?;
    assert!(middle.seen.lock()[0].header("authorization").is_none());
    assert_eq!(first.seen.lock().len(), 2);
    assert!(first.seen.lock()[0].header("authorization").is_some());
    assert!(first.seen.lock()[1].header("authorization").is_none());
    println!(
        "PASS redirects credential canary only at API; unlisted target blocked; return-to-origin remains anonymous"
    );
    Ok(())
}

fn tls_material() -> Result<(TlsAcceptor, CaTrust), Box<dyn std::error::Error + Send + Sync>> {
    let ca_key = rcgen::KeyPair::generate()?;
    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new())?;
    // Its own name: Windows takes a leaf whose issuer equals its subject (rcgen's default for both) as self-signed.
    ca_params.distinguished_name.push(rcgen::DnType::CommonName, "Noli test CA");
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
    ];
    let ca = ca_params.self_signed(&ca_key)?;
    let trust = CaTrust::from_pem(ca.pem().as_bytes())?;
    let key = rcgen::KeyPair::generate()?;
    let params = rcgen::CertificateParams::new(vec!["127.0.0.1".into()])?;
    let issuer = rcgen::Issuer::from_params(&ca_params, &ca_key);
    let certificate = params.signed_by(&key, &issuer)?;
    let server = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )?;
    Ok((TlsAcceptor::from(Arc::new(server)), trust))
}

pub async fn tls_trust() -> SmokeResult {
    let (tls, trust) = tls_material()?;
    let fixture = Fixture::serve(
        Arc::new(|_| Reply::json(200, json!({"tls":"verified"}))),
        Some(tls),
    )
    .await;
    let transport = NativeTransport::new(TransportConfig::default())?;
    let cancel = CancellationToken::new();
    let untrusted = transport.client(fixture.origin(), None, actor("tls"))?;
    assert!(matches!(
        untrusted.request(ApiRequest::get("meta"), &cancel).await,
        Err(ForgeError::Failed(_))
    ));
    assert!(fixture.seen.lock().is_empty());
    let mut origin = fixture.origin();
    origin.ca_policy = Some(trust.policy_ref());
    origin.revision += 1;
    let client = transport.client(origin.clone(), Some(trust.clone()), actor("tls"))?;
    assert_eq!(
        client
            .request(ApiRequest::get("meta"), &cancel)
            .await?
            .json::<Value>()?["tls"],
        "verified"
    );
    assert!(
        transport
            .client(origin.clone(), None, actor("tls"))
            .is_err()
    );
    let (_, wrong_trust) = tls_material()?;
    assert!(
        transport
            .client(origin.clone(), Some(wrong_trust.clone()), actor("tls"))
            .is_err()
    );
    origin.ca_policy = Some(wrong_trust.policy_ref());
    origin.revision += 1;
    let changed = transport.client(origin, Some(wrong_trust), actor("tls"))?;
    assert!(matches!(
        changed.request(ApiRequest::get("meta"), &cancel).await,
        Err(ForgeError::Failed(_))
    ));
    assert!(
        transport
            .client(super_origin_http(), None, ActorContext::PublicMetadata)
            .is_err()
    );
    assert_eq!(fixture.seen.lock().len(), 1);
    println!(
        "PASS TLS untrusted rejected; explicit CA verified; changed trust invalidates client; sha256={}",
        trust.fingerprint()
    );
    Ok(())
}

fn super_origin_http() -> ForgeOrigin {
    origin("http://127.0.0.1:9", ForgeKind::Gitlab)
}

pub async fn bounds_and_pagination() -> SmokeResult {
    let compressed = {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(&vec![b'x'; 128 * 1024])?;
        encoder.finish()?
    };
    let fixture = Fixture::start(move |request| {
        if request.target.starts_with("/api/v4/bomb") { return Reply::bytes(200, compressed.clone()).header("Content-Encoding", "gzip"); }
        if request.target.starts_with("/api/v4/huge") { return Reply::bytes(200, vec![b'x'; 8192]); }
        if request.target.starts_with("/api/v4/cut") { let mut r = Reply::json(200, json!({"ok":true})); r.missing_bytes = 10; return r; }
        if request.target.starts_with("/api/graphql") {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            return if body["variables"]["after"].is_null() {
                Reply::json(200, json!({"data":{"items":{"nodes":[1,2],"pageInfo":{"hasNextPage":true,"endCursor":"next"}}}}))
            } else {
                assert_eq!(body["variables"]["after"], "next");
                Reply::json(200, json!({"data":{"items":{"nodes":[3,4],"pageInfo":{"hasNextPage":false,"endCursor":"last"}}}}))
            };
        }
        if request.target.ends_with("page=2") { Reply::json(200, json!([3,4])) }
        else { Reply::json(200, json!([1,2])).header("Link", "</api/v4/items?page=2>; rel=\"next\"") }
    }).await;
    let transport = NativeTransport::new(TransportConfig {
        max_wire_bytes: 4096,
        max_decoded_bytes: 8192,
        max_expansion_ratio: 4,
        ..config()
    })?;
    let client = fixture.client(&transport, "bounds");
    let cancel = CancellationToken::new();
    let response = client.request(ApiRequest::get("huge"), &cancel).await?;
    assert_eq!(response.body.bytes()?.len(), 4096);
    assert_eq!(response.truncation, Some(Truncation::WireBytes));
    assert!(response.json::<Value>().is_err());
    let response = client.request(ApiRequest::get("bomb"), &cancel).await?;
    assert_eq!(response.truncation, Some(Truncation::ExpansionRatio));
    assert!(response.body.bytes()?.len() < 8192);
    assert!(matches!(
        client.request(ApiRequest::get("cut"), &cancel).await,
        Err(ForgeError::Failed(_))
    ));
    let page = paginate_rest::<u64>(
        &client,
        ApiRequest::get("items"),
        "",
        PageLimits {
            max_items: 3,
            max_pages: 3,
        },
        &cancel,
    )
    .await?;
    assert_eq!(page.items, vec![1, 2, 3]);
    assert_eq!(page.pages, 2);
    assert_eq!(page.truncation, Some(Truncation::Items));
    let page = paginate_rest::<u64>(
        &client,
        ApiRequest::get("items"),
        "",
        PageLimits {
            max_items: 10,
            max_pages: 1,
        },
        &cancel,
    )
    .await?;
    assert_eq!(page.truncation, Some(Truncation::Pages));
    let query = ApiRequest::graphql_query(
        "query($after: String) { items(after: $after) { nodes pageInfo { hasNextPage endCursor } } }",
        json!({"after":null}),
        1,
    )?;
    let page = paginate_graphql::<u64>(
        &client,
        query,
        "/data/items",
        "after",
        PageLimits {
            max_items: 3,
            max_pages: 3,
        },
        &cancel,
    )
    .await?;
    assert_eq!(page.items, vec![1, 2, 3]);
    assert_eq!(page.truncation, Some(Truncation::Items));
    for path in [
        "../escape",
        "%2e%2e/escape",
        "/outside",
        "https://evil.invalid/",
    ] {
        assert!(matches!(
            client.request(ApiRequest::get(path), &cancel).await,
            Err(ForgeError::Input(_))
        ));
    }
    println!(
        "PASS bounds wire=4096B; decompression ratio=4; incomplete body rejected; Link/cursor item and page caps reported"
    );
    Ok(())
}

pub async fn validators_and_mutations() -> SmokeResult {
    let fixture = Fixture::start(|request| {
        if request.target.ends_with("/conditional") {
            if request.header("if-none-match") == Some("\"revision-one\"") {
                return Reply::bytes(304, Vec::new()).header("ETag", "\"revision-one\"");
            }
            return Reply::json(200, json!({"version":1}))
                .header("ETag", "\"revision-one\"")
                .header("Last-Modified", "Wed, 21 Oct 2015 07:28:00 GMT");
        }
        if request.target.ends_with("/large-receipt") {
            return Reply::json(201, json!({"receipt":"x".repeat(1024)}));
        }
        if request.target.ends_with("/unknown") {
            let mut r = Reply::bytes(200, Vec::new());
            r.disconnect = true;
            return r;
        }
        if request.target.ends_with("/limited") {
            return Reply::json(429, json!({"message":"limited"})).header("Retry-After", "1");
        }
        if request.target.ends_with("/conflict") {
            return Reply::json(412, json!({}));
        }
        if request.target.ends_with("/denied") {
            return Reply::json(403, json!({}));
        }
        if request.target.ends_with("/revoked") {
            return Reply::json(401, json!({}));
        }
        Reply::json(201, json!({"created":true})).delayed(Duration::from_millis(40))
    })
    .await;
    let transport = NativeTransport::new(config())?;
    let client = fixture.client(&transport, "writes");
    let cancel = CancellationToken::new();
    let response = client
        .request(ApiRequest::get("conditional"), &cancel)
        .await?;
    let mut conditional = ApiRequest::get("conditional");
    conditional.validators = response.validators;
    assert_eq!(client.request(conditional, &cancel).await?.status, 304);
    let write = || ApiRequest::mutation(MutationMethod::Post, "create", Some(b"{}".to_vec()));
    let (first, second) = tokio::join!(
        client.request(write(), &cancel),
        client.request(write(), &cancel)
    );
    assert_eq!(first?.status, 201);
    assert_eq!(second?.status, 201);
    let spacing = {
        let seen = fixture.seen.lock();
        let writes: Vec<_> = seen
            .iter()
            .filter(|r| r.target.ends_with("/create"))
            .collect();
        assert_eq!(writes.len(), 2);
        assert!(writes.iter().all(|r| r.method == "POST"));
        writes[1].at.duration_since(writes[0].at)
    };
    assert!(spacing >= Duration::from_millis(140));
    assert!(matches!(
        client
            .request(
                ApiRequest::mutation(MutationMethod::Post, "unknown", Some(b"{}".to_vec())),
                &cancel
            )
            .await,
        Err(ForgeError::UnknownOutcome(_))
    ));
    assert_eq!(
        fixture
            .seen
            .lock()
            .iter()
            .filter(|r| r.target.ends_with("/unknown"))
            .count(),
        1
    );
    for (path, code) in [
        ("conflict", "forge_conflict"),
        ("denied", "forge_permission_denied"),
        ("revoked", "forge_auth"),
    ] {
        let error = client
            .request(ApiRequest::get(path), &cancel)
            .await
            .unwrap_err();
        assert_eq!(error.code(), code);
    }
    assert!(matches!(
        client
            .request(
                ApiRequest::mutation(MutationMethod::Post, "limited", Some(b"{}".to_vec())),
                &cancel
            )
            .await,
        Err(ForgeError::RateLimited { .. })
    ));
    assert_eq!(
        fixture
            .seen
            .lock()
            .iter()
            .filter(|r| r.target.ends_with("/limited"))
            .count(),
        1
    );
    let mut bounded_write =
        ApiRequest::mutation(MutationMethod::Post, "large-receipt", Some(b"{}".to_vec()));
    bounded_write.max_bytes = 32;
    assert!(matches!(
        client.request(bounded_write, &cancel).await,
        Err(ForgeError::UnknownOutcome(_))
    ));
    assert_eq!(
        fixture
            .seen
            .lock()
            .iter()
            .filter(|r| r.target.ends_with("/large-receipt"))
            .count(),
        1
    );
    let public = transport.client(fixture.origin(), None, ActorContext::PublicMetadata)?;
    assert!(matches!(
        public.request(write(), &cancel).await,
        Err(ForgeError::Auth(_))
    ));
    assert!(ApiRequest::graphql_query("mutation { deleteThing }", json!({}), 1).is_err());
    assert!(!format!("{:?}", actor("writes")).contains("fixture-credential-canary"));
    println!(
        "PASS validators 200→304; mutation serialization spacing={}ms; unknown/429 mutations each sent once; typed errors",
        spacing.as_millis()
    );
    Ok(())
}

pub async fn cancellation() -> SmokeResult {
    let fixture =
        Fixture::start(|_| Reply::json(200, json!({"late":true})).delayed(Duration::from_secs(30)))
            .await;
    let transport = NativeTransport::new(config())?;
    let client = fixture.client(&transport, "cancel");
    let cancel = CancellationToken::new();
    let running = tokio::spawn({
        let client = client.clone();
        let cancel = cancel.clone();
        async move { client.request(ApiRequest::get("slow"), &cancel).await }
    });
    fixture.wait_for(1).await;
    let before = Instant::now();
    cancel.cancel();
    assert!(matches!(running.await?, Err(ForgeError::Cancelled(_))));
    let latency = before.elapsed();
    assert!(latency < Duration::from_millis(500));
    let cancel = CancellationToken::new();
    let running = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            client
                .request(
                    ApiRequest::mutation(MutationMethod::Post, "slow-write", Some(b"{}".to_vec())),
                    &cancel,
                )
                .await
        }
    });
    fixture.wait_for(2).await;
    cancel.cancel();
    assert!(matches!(running.await?, Err(ForgeError::UnknownOutcome(_))));
    assert_eq!(fixture.seen.lock().len(), 2);
    println!(
        "PASS cancellation read={}us; dispatched mutation remains unknown, not replayed",
        latency.as_micros()
    );
    Ok(())
}

pub async fn requester_guards() -> SmokeResult {
    struct OnePage {
        client: ForgeClient,
        remaining: AtomicUsize,
    }
    impl ForgeRequester for OnePage {
        fn origin(&self) -> &ForgeOrigin {
            self.client.origin()
        }
        async fn request(
            &self,
            request: ApiRequest,
            cancel: &CancellationToken,
        ) -> Result<ApiResponse, ForgeError> {
            if self.remaining.swap(0, Ordering::Relaxed) == 0 {
                return Err(ForgeError::Auth(
                    "Fixture account revoked after the first page.".into(),
                ));
            }
            self.client.request(request, cancel).await
        }
    }
    let fixture = Fixture::start(|_| {
        Reply::json(200, json!([1])).header("Link", "</api/v4/items?page=2>; rel=\"next\"")
    })
    .await;
    let transport = NativeTransport::new(config())?;
    let guarded = OnePage {
        client: fixture.client(&transport, "guard"),
        remaining: AtomicUsize::new(1),
    };
    let result = paginate_rest::<u64>(
        &guarded,
        ApiRequest::get("items"),
        "",
        PageLimits::default(),
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(result, Err(ForgeError::Auth(_))));
    assert_eq!(fixture.seen.lock().len(), 1);
    println!(
        "PASS requester authorization rechecked for every page; revoked second page never dispatched"
    );
    Ok(())
}

/// Real HTTP/TLS consumers for the account service's fixed lifecycle intents.
pub async fn gitlab_oauth_lifecycle() -> SmokeResult {
    const CLIENT: &str = "oauth-client+ &=/%雪";
    const REFRESH: &str = "oauth-refresh-private+ &=/%雪";
    const TOKEN: &str = "oauth-access-private+ &=/%雪";
    const REDIRECT: &str = "http://127.0.0.1:54321/callback?next=a+b&space=hello world#雪";
    let cancel = CancellationToken::new();
    for secure in [false, true] {
        for prefix in ["", "/forge/nested"] {
            let (tls, trust) = if secure {
                let (tls, trust) = tls_material()?;
                (Some(tls), Some(trust))
            } else {
                (None, None)
            };
            let fixture = Fixture::serve(
                Arc::new(|request| {
                    let reply = if request.target.ends_with("/oauth/token") {
                        Reply::json(
                            200,
                            json!({"access_token": TOKEN, "refresh_token": REFRESH}),
                        )
                        .delayed(Duration::from_millis(40))
                    } else {
                        Reply::json(200, json!({}))
                    };
                    reply.header("Set-Cookie", TOKEN)
                }),
                tls,
            )
            .await;
            let transport = NativeTransport::new(config())?;
            let mut deployment = origin(&format!("{}{prefix}", fixture.base), ForgeKind::Gitlab);
            if secure {
                let untrusted = transport.client(deployment.clone(), None, actor("oauth"))?;
                // The TLS handshake fails before any byte of the grant leaves:
                // a definite failure, not an unknown outcome.
                assert!(matches!(
                    untrusted
                        .request(
                            ApiRequest::gitlab_oauth_refresh(CLIENT, REFRESH, REDIRECT)?,
                            &cancel
                        )
                        .await,
                    Err(ForgeError::Failed(_))
                ));
                assert!(fixture.seen.lock().is_empty());
            }
            deployment.ca_policy = trust.as_ref().map(CaTrust::policy_ref);
            deployment.revision += 1;
            let client = transport.client(deployment.clone(), trust.clone(), actor("oauth"))?;
            let original_rest = deployment.rest_base.clone();
            deployment.revision += 1;
            let renewed = transport.client(
                deployment,
                trust,
                ActorContext::Account {
                    id: ForgeAccountId("oauth".into()),
                    credential: BearerCredential::new("renewed-bearer-canary")?,
                },
            )?;
            assert_eq!(client.origin().rest_base, original_rest);
            assert_eq!(renewed.origin().rest_base, original_rest);
            let mut refresh = ApiRequest::gitlab_oauth_refresh(CLIENT, REFRESH, REDIRECT)?;
            refresh.priority = Priority::Interactive;
            refresh.validators.etag = Some("invalid\nprivate-validator".into());
            refresh.validators.last_modified = Some(TOKEN.into());
            let mut revoke = ApiRequest::gitlab_oauth_revoke(CLIENT, TOKEN)?;
            revoke.priority = Priority::Watcher;
            revoke.validators.etag = Some(TOKEN.into());
            assert!(refresh.is_mutation() && revoke.is_mutation());
            for diagnostic in [format!("{refresh:?}"), format!("{revoke:?}")] {
                for secret in [CLIENT, REFRESH, TOKEN, REDIRECT] {
                    assert!(!diagnostic.contains(secret));
                }
                assert!(
                    !diagnostic.contains("oauth-refresh-private")
                        && !diagnostic.contains("oauth-access-private")
                );
                assert!(!diagnostic.contains("111, 97, 117, 116, 104, 45"));
            }
            let (refreshed, (revoked, rest)) =
                tokio::join!(client.request(refresh, &cancel), async {
                    fixture.wait_for(1).await;
                    tokio::join!(
                        renewed.request(revoke, &cancel),
                        renewed.request(
                            ApiRequest::mutation(
                                MutationMethod::Post,
                                "control",
                                Some(b"{}".to_vec())
                            ),
                            &cancel
                        ),
                    )
                },);
            let refreshed = refreshed?;
            let revoked = revoked?;
            rest?;
            let received: Value = refreshed.json()?;
            assert!(received["access_token"] == TOKEN && received["refresh_token"] == REFRESH);
            for response in [&refreshed, &revoked] {
                let diagnostic = format!("{response:?}");
                assert!(!diagnostic.contains(TOKEN) && !diagnostic.contains(REFRESH));
                assert!(!diagnostic.contains(&format!("{:?}", response.body.bytes()?)));
            }
            let seen = fixture.seen.lock();
            assert_eq!(seen.len(), 3);
            assert_eq!(seen[0].target, format!("{prefix}/oauth/token"));
            // OAuth and REST mutations share serialization across revision/credential changes.
            assert!(seen[1].at.duration_since(seen[0].at) >= Duration::from_millis(130));
            assert!(seen[2].at.duration_since(seen[1].at) >= Duration::from_millis(100));
            for request in seen.iter() {
                assert_eq!(request.method, "POST");
                if request.target.ends_with("/api/v4/control") {
                    assert_eq!(
                        request.header("authorization"),
                        Some("Bearer renewed-bearer-canary")
                    );
                    assert_eq!(request.header("content-type"), Some("application/json"));
                    continue;
                }
                assert!(request.header("authorization").is_none());
                assert!(request.header("if-none-match").is_none());
                assert!(request.header("if-modified-since").is_none());
                assert_eq!(
                    request.header("content-type"),
                    Some("application/x-www-form-urlencoded")
                );
                let fields: std::collections::BTreeMap<_, _> =
                    url::form_urlencoded::parse(&request.body)
                        .into_owned()
                        .collect();
                assert!(fields.get("client_id").is_some_and(|value| value == CLIENT));
                if request.target == format!("{prefix}/oauth/token") {
                    assert_eq!(fields.len(), 4);
                    assert!(
                        fields
                            .get("grant_type")
                            .is_some_and(|value| value == "refresh_token")
                    );
                    assert!(
                        fields
                            .get("refresh_token")
                            .is_some_and(|value| value == REFRESH)
                    );
                    assert!(
                        fields
                            .get("redirect_uri")
                            .is_some_and(|value| value == REDIRECT)
                    );
                } else {
                    assert_eq!(request.target, format!("{prefix}/oauth/revoke"));
                    assert_eq!(fields.len(), 2);
                    assert!(fields.get("token").is_some_and(|value| value == TOKEN));
                }
                let encoded = std::str::from_utf8(&request.body)?;
                assert_eq!(encoded.split('&').count(), fields.len());
                for escape in ["%2B", "%26", "%3D", "%2F", "%25", "%E9%9B%AA"] {
                    assert!(encoded.contains(escape));
                }
            }
            drop(seen);
            let wrong_provider = transport.client(
                origin(&fixture.base, ForgeKind::Github),
                None,
                actor("wrong"),
            )?;
            for request in [
                ApiRequest::gitlab_oauth_refresh(CLIENT, REFRESH, REDIRECT)?,
                ApiRequest::gitlab_oauth_revoke(CLIENT, TOKEN)?,
            ] {
                assert!(matches!(
                    wrong_provider.request(request, &cancel).await,
                    Err(ForgeError::Unsupported(_))
                ));
            }
            let mut query = ApiRequest::gitlab_oauth_revoke(CLIENT, TOKEN)?;
            query.query.push(("token".into(), TOKEN.into()));
            assert!(matches!(
                client.request(query, &cancel).await,
                Err(ForgeError::Input(_))
            ));
            assert_eq!(fixture.seen.lock().len(), 3);
            println!(
                "PASS OAuth wire secure={secure} prefix={prefix:?}: fixed endpoints, exact encoded form fields, no bearer/validators, shared mutation serialization, redacted diagnostics"
            );
        }
    }

    // OAuth shares the same actor budget even after origin revision changes.
    // Writes may spend the interactive reserve, so spend the whole window.
    let fixture = Fixture::start(|_| Reply::json(200, json!({}))).await;
    let transport = NativeTransport::new(TransportConfig {
        requests_per_window: 3,
        interactive_reserve: 1,
        mutation_spacing: Duration::ZERO,
        ..config()
    })?;
    let client = fixture.client(&transport, "budget");
    client.request(ApiRequest::get("user"), &cancel).await?;
    client
        .request(
            ApiRequest::gitlab_oauth_refresh(CLIENT, REFRESH, REDIRECT)?,
            &cancel,
        )
        .await?;
    client.request(ApiRequest::get("user"), &cancel).await?;
    let mut revised = fixture.origin();
    revised.revision += 1;
    let revised = transport.client(revised, None, actor("budget"))?;
    let queued_cancel = CancellationToken::new();
    let queued = revised.request(
        ApiRequest::gitlab_oauth_revoke(CLIENT, TOKEN)?,
        &queued_cancel,
    );
    tokio::pin!(queued);
    tokio::select! {
        result = &mut queued => panic!("OAuth bypassed the shared actor budget: {result:?}"),
        _ = tokio::time::sleep(Duration::from_millis(60)) => {},
    }
    fixture
        .client(&transport, "independent")
        .request(ApiRequest::gitlab_oauth_revoke(CLIENT, TOKEN)?, &cancel)
        .await?;
    queued_cancel.cancel();
    assert!(matches!(queued.await, Err(ForgeError::Cancelled(_))));
    assert_eq!(fixture.seen.lock().len(), 4);

    let target = Fixture::start(|_| Reply::json(200, json!({}))).await;
    for revoke in [false, true] {
        for status in [301, 302, 303, 307, 308, 500] {
            let location = format!("{}/private?token={TOKEN}", target.base);
            let fixture = Fixture::start(move |_| {
                Reply::bytes(status, TOKEN.as_bytes().to_vec()).header("Location", &location)
            })
            .await;
            let client = fixture.client(&NativeTransport::new(config())?, "redirect");
            let request = if revoke {
                ApiRequest::gitlab_oauth_revoke(CLIENT, TOKEN)?
            } else {
                ApiRequest::gitlab_oauth_refresh(CLIENT, REFRESH, REDIRECT)?
            };
            let error = client.request(request, &cancel).await.unwrap_err();
            assert!(matches!(error, ForgeError::UnknownOutcome(_)));
            assert!(!format!("{error:?} {error}").contains(TOKEN));
            assert_eq!(fixture.seen.lock().len(), 1);
        }
    }
    assert!(target.seen.lock().is_empty());
    println!(
        "PASS OAuth budget/guards: shared actor reserve, revision continuity, account isolation, queued cancellation, wrong provider/query rejected before HTTP; 10 redirects and 2 server failures unknown, no replay or target credential leak"
    );
    Ok(())
}

pub fn credential_debug_redaction() -> SmokeResult {
    let canary = "native-oauth-private-credential-canary";
    let payload = serde_json::to_vec(&json!({ "refresh_token": canary }))?;
    let mut rest = ApiRequest::mutation(MutationMethod::Post, "oauth/token", Some(payload.clone()));
    rest.query.push(("private".into(), canary.into()));
    let graphql =
        ApiRequest::graphql_mutation("mutation { write { id } }", json!({ "private": canary }), 1)?;
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "set-cookie",
        reqwest::header::HeaderValue::from_str(canary)?,
    );
    let response = ApiResponse {
        status: 200,
        headers,
        body: noli_forge::transport::ApiBody::Bytes(payload.clone()),
        validators: Default::default(),
        truncation: None,
    };
    let byte_dump = format!("{payload:?}");
    for diagnostic in [
        format!("{rest:?}"),
        format!("{graphql:?}"),
        format!("{response:?}"),
    ] {
        if diagnostic.contains(canary) || diagnostic.contains(&byte_dump) {
            return Err("Native transport Debug exposed private credential material".into());
        }
    }
    println!(
        "PASS credential Debug redaction: REST/GraphQL bodies, query values and response cookie/body omitted"
    );
    Ok(())
}

pub fn immutable_mutation_intent() -> SmokeResult {
    let mut checked = 0;
    for priority in [Priority::Interactive, Priority::Mutation, Priority::Watcher] {
        for method in [
            MutationMethod::Post,
            MutationMethod::Put,
            MutationMethod::Patch,
            MutationMethod::Delete,
        ] {
            let mut request = ApiRequest::mutation(method, "items", Some(b"{}".to_vec()));
            request.priority = priority;
            if !request.is_mutation() {
                return Err("REST mutation intent changed with its priority".into());
            }
            checked += 1;
        }
        let mut query = ApiRequest::graphql_query("query { viewer { id } }", json!({}), 1)?;
        query.priority = priority;
        let mut read = ApiRequest::get("items");
        read.priority = priority;
        if query.is_mutation() || read.is_mutation() {
            return Err("Read intent changed with its priority".into());
        }
        checked += 2;
        let mut mutation = ApiRequest::graphql_mutation(
            "mutation { first: write { id } second: write { id } }",
            json!({}),
            1,
        )?;
        mutation.priority = priority;
        if !mutation.is_mutation() {
            return Err("GraphQL mutation intent changed with its priority".into());
        }
        checked += 1;
    }
    println!(
        "PASS immutable mutation intent: {checked} public accessor classifications across all priorities"
    );
    Ok(())
}

pub async fn graphql_null_bubbling() -> SmokeResult {
    let effects = Arc::new(AtomicUsize::new(0));
    let fixture = Fixture::start({
        let effects = effects.clone();
        move |request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            if body["query"].as_str().unwrap().starts_with("mutation") {
                // The first top-level field commits. A later non-null field's
                // error null-bubbles the entire GraphQL data object.
                effects.fetch_add(1, Ordering::Relaxed);
            }
            Reply::json(
                body["variables"]["status"].as_u64().unwrap() as u16,
                json!({
                    "data": null,
                    "errors": [{"message":"second field failed", "path":["second"],
                        "extensions":{"code":body["variables"]["code"]}}]
                }),
            )
        }
    })
    .await;
    let transport = NativeTransport::new(config())?;
    let cancel = CancellationToken::new();
    let cases = [
        (200, "FORBIDDEN"),
        (200, "UNAUTHENTICATED"),
        (200, "NOT_FOUND"),
        (200, "CONFLICT"),
        (200, "RATE_LIMITED"),
        (200, "THROTTLED"),
        (401, "UNAUTHENTICATED"),
        (403, "FORBIDDEN"),
        (404, "NOT_FOUND"),
        (409, "CONFLICT"),
        (429, "RATE_LIMITED"),
    ];
    let mut failures = Vec::new();
    for (index, (status, code)) in cases.iter().enumerate() {
        let request = ApiRequest::graphql_mutation(
            "mutation($code: String!) { first: write(value: $code) { id } second: write(value: $code) { id } }",
            json!({"code":code,"status":status}),
            1,
        )?;
        let result = fixture
            .client(&transport, &format!("null-bubble-{index}"))
            .request(request, &cancel)
            .await;
        let observed = result
            .as_ref()
            .err()
            .map(ForgeError::code)
            .unwrap_or("success");
        println!(
            "NULL_BUBBLE HTTP={status} code={code} outcome={observed} committed_effects={}",
            effects.load(Ordering::Relaxed)
        );
        if !matches!(result, Err(ForgeError::UnknownOutcome(_))) {
            failures.push(format!("HTTP{status}/{code} became {observed}"));
        }
        if effects.load(Ordering::Relaxed) != index + 1 || fixture.seen.lock().len() != index + 1 {
            failures.push(format!("HTTP{status}/{code} was replayed"));
        }
    }
    let query = ApiRequest::graphql_query(
        "query { viewer { id } }",
        json!({"code":"FORBIDDEN","status":200}),
        1,
    )?;
    let query_result = fixture
        .client(&transport, "read-control")
        .request(query, &cancel)
        .await;
    if !matches!(query_result, Err(ForgeError::PermissionDenied(_))) {
        failures.push("Read-only FORBIDDEN no longer reports PermissionDenied".into());
    }
    if effects.load(Ordering::Relaxed) != cases.len() {
        failures.push("Read-only control caused a mutation".into());
    }
    if !failures.is_empty() {
        return Err(failures.join("; ").into());
    }
    println!(
        "PASS GraphQL null bubbling: {} dispatched mutations remain unknown, exactly one committed effect each; read error control preserved",
        cases.len()
    );
    Ok(())
}

pub async fn admissible_priority() -> SmokeResult {
    let mut failures = Vec::new();
    for (remaining, requested_cost) in [(0, 1), (3, 4)] {
        let reset = jiff::Timestamp::from_second(
            (SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + 120) as i64,
        )?
        .to_string();
        let fixture = Fixture::start(move |request| {
            if request.target == "/api/graphql" {
                Reply::json(200, json!({"data":{"rateLimit":{"cost":1,"remaining":remaining,"limit":100,"resetAt":reset}}}))
            } else { Reply::json(200, json!({"ok":true})) }
        }).await;
        let transport = NativeTransport::new(config())?;
        let mut origin = fixture.origin();
        origin.provider = ForgeKind::Github;
        let client = transport.client(origin, None, actor("independent-budgets"))?;
        let cancel = CancellationToken::new();
        client
            .request(
                ApiRequest::graphql_query(
                    "query { rateLimit { cost remaining limit resetAt } }",
                    json!({}),
                    1,
                )?,
                &cancel,
            )
            .await?;
        let blocked_cancel = CancellationToken::new();
        let mut blocked = Box::pin(client.request(
            ApiRequest::graphql_query("query { viewer { id } }", json!({}), requested_cost)?,
            &blocked_cancel,
        ));
        // Poll once synchronously so the interactive waiter is registered
        // before testing either lower priority. No timing-dependent yield.
        if futures::poll!(&mut blocked).is_ready() {
            return Err("GraphQL budget control did not block".into());
        }
        for mutation in [false, true] {
            let mut request = if mutation {
                ApiRequest::mutation(
                    MutationMethod::Post,
                    "healthy-mutation",
                    Some(b"{}".to_vec()),
                )
            } else {
                ApiRequest::get("healthy-watcher")
            };
            request.priority = if mutation {
                Priority::Mutation
            } else {
                Priority::Watcher
            };
            let before = Instant::now();
            let result =
                tokio::time::timeout(Duration::from_millis(300), client.request(request, &cancel))
                    .await;
            let admitted = matches!(result, Ok(Ok(_)));
            println!(
                "INDEPENDENT_BUDGET graphql_remaining={remaining} requested_cost={requested_cost} mutation={mutation} admitted={admitted} elapsed_us={}",
                before.elapsed().as_micros()
            );
            if !admitted {
                failures.push(format!("GraphQL remaining={remaining}/cost={requested_cost} blocked healthy REST mutation={mutation}"));
            }
        }
        if fixture
            .seen
            .lock()
            .iter()
            .filter(|r| r.target == "/api/graphql")
            .count()
            != 1
        {
            failures.push("Exhausted GraphQL request escaped its budget".into());
        }
        blocked_cancel.cancel();
        if !matches!(blocked.await, Err(ForgeError::Cancelled(_))) {
            failures.push("Blocked interactive cancellation was lost".into());
        }
    }

    // Positive control: when the interactive waiter really is admissible,
    // deliberately poll the watcher first and still require interactive order.
    let fixture = Fixture::start(|request| {
        let reply = Reply::json(200, json!({"ok":true}));
        if request.target.contains("hold") {
            reply.delayed(Duration::from_millis(150))
        } else {
            reply
        }
    })
    .await;
    let transport = NativeTransport::new(TransportConfig {
        concurrent_requests: 2,
        ..config()
    })?;
    let client = fixture.client(&transport, "priority-control");
    let cancel = CancellationToken::new();
    let first = tokio::spawn({
        let client = client.clone();
        let cancel = cancel.clone();
        async move { client.request(ApiRequest::get("hold-one"), &cancel).await }
    });
    let second = tokio::spawn({
        let client = client.clone();
        let cancel = cancel.clone();
        async move { client.request(ApiRequest::get("hold-two"), &cancel).await }
    });
    fixture.wait_for(2).await;
    let mut high = Box::pin(client.request(ApiRequest::get("interactive-control"), &cancel));
    let mut watch_request = ApiRequest::get("watcher-control");
    watch_request.priority = Priority::Watcher;
    let mut low = Box::pin(client.request(watch_request, &cancel));
    if futures::poll!(&mut high).is_ready() || futures::poll!(&mut low).is_ready() {
        return Err("Priority control did not queue both requests".into());
    }
    first.await??;
    second.await??;
    if futures::poll!(&mut low).is_ready() {
        return Err("Watcher bypassed an admissible interactive waiter".into());
    }
    let (high_result, low_result) = tokio::join!(high, low);
    high_result?;
    low_result?;
    let seen = fixture.seen.lock();
    if seen.len() != 4
        || !seen[2].target.ends_with("interactive-control")
        || !seen[3].target.ends_with("watcher-control")
    {
        failures.push("Admissible interactive priority was not preserved".into());
    }
    if !failures.is_empty() {
        return Err(failures.join("; ").into());
    }
    println!(
        "PASS admissible priority: zero/insufficient GraphQL cost cannot block REST watcher/mutation; eligible interactive waiter still wins"
    );
    Ok(())
}

/// A spent GraphQL window must not hold REST writes behind an actor-wide backoff (#154).
pub async fn primary_limit_holds_only_its_budget() -> SmokeResult {
    let reset = (SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + 3600).to_string();
    // GitHub reports a spent primary budget as 403 or as GraphQL `RATE_LIMITED`;
    // a secondary limit can also arrive as GraphQL on HTTP 200 and keeps the shared backoff.
    for (form, message, secondary) in [
        ("403", "API rate limit exceeded", false),
        ("graphql", "API rate limit exceeded", false),
        ("graphql", "You have exceeded a secondary rate limit", true),
    ] {
        let reset = reset.clone();
        let fixture = Fixture::start(move |request| {
            let spent = |reply: Reply, resource: &str| reply
                .header("x-ratelimit-resource", resource)
                .header("x-ratelimit-remaining", "0")
                .header("x-ratelimit-limit", "5000")
                .header("x-ratelimit-reset", reset.clone());
            if request.target == "/api/graphql" {
                spent(if form == "graphql" {
                    Reply::json(200, json!({"data":null,"errors":[{"type":"RATE_LIMITED","message":message}]}))
                } else {
                    Reply::json(403, json!({"message":message}))
                }, "graphql")
            } else if request.target.ends_with("/limited-write") {
                spent(Reply::json(403, json!({"message":"API rate limit exceeded"})), "core")
            } else {
                Reply::json(200, json!({"ok":true}))
            }
        })
        .await;
        let transport = NativeTransport::new(TransportConfig {
            request_timeout: Duration::from_millis(500),
            mutation_spacing: Duration::ZERO,
            secondary_backoff: Duration::from_secs(60),
            ..config()
        })?;
        let mut origin = fixture.origin();
        origin.provider = ForgeKind::Github;
        let client = transport.client(origin, None, actor("primary-limit"))?;
        let cancel = CancellationToken::new();
        let error = match client.request(ApiRequest::graphql_query("query { viewer { id } }", json!({}), 1)?, &cancel).await {
            Ok(_) => return Err("A spent GraphQL window returned a response".into()),
            Err(error) => error,
        };
        if !matches!(error, ForgeError::RateLimited { .. }) || !error.to_string().contains("provider graphql budget, 0 of 5000 left") {
            return Err(format!("GraphQL limit was not named ({form}, secondary={secondary}): {error}").into());
        }
        let graphql = fixture.seen.lock().iter().filter(|r| r.target == "/api/graphql").count();
        if graphql != 1 {
            return Err(format!("A spent GraphQL window was retried {graphql} times").into());
        }
        let write = client.request(ApiRequest::mutation(MutationMethod::Post, "labels", Some(b"{}".to_vec())), &cancel).await;
        if secondary {
            if !matches!(&write, Err(ForgeError::RateLimited { message, .. }) if message.contains("provider backoff")) {
                return Err(format!("A secondary limit skipped the shared backoff: {write:?}").into());
            }
            continue;
        }
        if !matches!(&write, Ok(response) if response.status == 200) {
            return Err(format!("A REST write waited on the spent GraphQL budget ({form}): {write:?}").into());
        }
        // A write that hits its own spent budget is not replayed and names it.
        let limited = client.request(ApiRequest::mutation(MutationMethod::Post, "limited-write", Some(b"{}".to_vec())), &cancel).await;
        match limited {
            Err(ForgeError::RateLimited { message, retry_after_ms: Some(delay) })
                if message.contains("Provider rest rate budget exhausted") && delay > 3_500_000 => {},
            other => return Err(format!("A spent REST budget was not named: {other:?}").into()),
        }
    }
    println!("PASS primary limits (403 and GraphQL RATE_LIMITED) close only their budget; secondary keeps the shared backoff; spent budget named");
    Ok(())
}

pub async fn shared_origin_contract() -> SmokeResult {
    let fixture = Fixture::start(|_| Reply::json(200, json!({"ok":true}))).await;
    let transport = NativeTransport::new(config())?;
    let cancel = CancellationToken::new();
    for revision in [1, i64::MAX as u64] {
        let mut origin = fixture.origin();
        origin.revision = revision;
        transport
            .client(origin, None, actor("origin-control"))?
            .request(ApiRequest::get("meta"), &cancel)
            .await?;
    }
    let mut invalid = Vec::new();
    for revision in [0, i64::MAX as u64 + 1, u64::MAX] {
        let mut origin = fixture.origin();
        origin.revision = revision;
        invalid.push((format!("revision={revision}"), origin));
    }
    let mut trailing = fixture.origin();
    trailing.rest_base.push('/');
    invalid.push(("noncanonical REST base".into(), trailing));
    invalid.push((
        "encoded deployment base".into(),
        origin(&format!("{}/%70", fixture.base), ForgeKind::Gitlab),
    ));
    let mut failures = Vec::new();
    for (name, origin) in invalid {
        let rejected = matches!(
            transport.client(origin, None, actor("invalid-origin")),
            Err(ForgeError::Input(_))
        );
        println!("SHARED_ORIGIN {name} rejected={rejected}");
        if !rejected {
            failures.push(name);
        }
    }
    if fixture.seen.lock().len() != 2 {
        return Err("Invalid origin caused a network request".into());
    }
    if !failures.is_empty() {
        return Err(format!(
            "Transport accepted invalid shared origins: {}",
            failures.join(", ")
        )
        .into());
    }
    println!(
        "PASS shared origin validation: revision bounds and canonical bases rejected; valid loopback revisions1/i64::MAX made real requests"
    );
    Ok(())
}

/// Mirrors Runtime's initial fingerprint and post-admission exact-intent fence.
pub async fn attachment_fingerprint_revalidation() -> SmokeResult {
    async fn prepared(github: bool, value: u8) -> Result<ApiRequest, Box<dyn std::error::Error + Send + Sync>> {
        Ok(tokio::task::spawn_blocking(move || {
            use sha2::{Digest, Sha256};
            let bytes = bytes::Bytes::from(vec![value; 8 * 1024 * 1024]);
            let asset = noli_ui_api::ForgeSelectedReleaseAsset { selection_id: "a".repeat(64), name: "capture.png".into(), size: bytes.len() as u64, sha256: format!("{:x}", Sha256::digest(&bytes)), content_type: "image/png".into() };
            if github { ApiRequest::github_issue_attachment_upload("71", &asset, bytes) }
            else { ApiRequest::gitlab_issue_attachment_upload("71", &asset, bytes) }
        }).await??)
    }
    fn bounded_fingerprint(request: &ApiRequest) -> Result<[u8; 32], ForgeError> {
        let start = Instant::now();
        let expected = request.write_fingerprint()?;
        for _ in 0..1024 { assert_eq!(request.write_fingerprint()?, expected); }
        // Rehashing an 8 MiB body here walks 8 GiB. Cached comparisons process
        // only the hash state and small mutable metadata; leave ample CI margin.
        assert!(start.elapsed() < Duration::from_secs(2), "Attachment fingerprints walked private bytes on the async send worker");
        Ok(expected)
    }
    let github = prepared(true, b'x').await?;
    let github_fingerprint = bounded_fingerprint(&github)?;
    let mut changed_query = github.clone(); changed_query.query.push(("changed".into(), "true".into()));
    assert_ne!(changed_query.write_fingerprint()?, github_fingerprint);
    assert_ne!(github.clone().require_github_merge_receipt().write_fingerprint()?, github_fingerprint);

    let fixture = Fixture::start(|request| {
        assert_eq!(request.method, "POST");
        assert!(request.target.ends_with("/projects/71/uploads"));
        assert!(request.body.len() > 8 * 1024 * 1024);
        Reply::json(201, json!({"id": 8}))
    }).await;
    let client = fixture.client(&NativeTransport::new(config())?, "attachment-fingerprint");
    let cancel = CancellationToken::new();
    let request = prepared(false, b'x').await?;
    let fingerprint = bounded_fingerprint(&request)?;
    assert_ne!(prepared(false, b'y').await?.write_fingerprint()?, fingerprint);
    client.request_with_before_send(request, &cancel, || async {
        let revalidated = prepared(false, b'x').await.map_err(|error| ForgeError::Input(error.to_string()))?;
        if bounded_fingerprint(&revalidated)? != fingerprint { return Err(ForgeError::Conflict("Attachment changed before send".into())); }
        Ok(())
    }).await?;
    let request = prepared(false, b'x').await?;
    let rejected = client.request_with_before_send(request, &cancel, || async {
        let mut revalidated = prepared(false, b'x').await.map_err(|error| ForgeError::Input(error.to_string()))?;
        revalidated.query.push(("changed".into(), "true".into()));
        if bounded_fingerprint(&revalidated)? != fingerprint { return Err(ForgeError::Conflict("Attachment changed before send".into())); }
        Ok(())
    }).await;
    assert!(matches!(rejected, Err(ForgeError::Conflict(_))));
    assert_eq!(fixture.seen.lock().len(), 1, "A failed final-send comparison must send no bytes");
    Ok(())
}

pub async fn review_regressions() -> SmokeResult {
    let results = [
        ("immutable intent", immutable_mutation_intent()),
        ("GraphQL null bubbling", graphql_null_bubbling().await),
        ("admissible priority", admissible_priority().await),
        ("shared origin contract", shared_origin_contract().await),
    ];
    let mut failed = 0;
    for (name, result) in results {
        if let Err(error) = result {
            eprintln!("REVIEW_REGRESSION_FAIL {name}: {error}");
            failed += 1;
        }
    }
    if failed != 0 {
        return Err(format!("{failed} review regression scenarios failed").into());
    }
    println!("NATIVE_TRANSPORT_REVIEW_REGRESSIONS_OK");
    Ok(())
}

pub async fn run_smoke() -> SmokeResult {
    rate_limits().await?;
    priority_and_accounts().await?;
    redirects().await?;
    tls_trust().await?;
    bounds_and_pagination().await?;
    validators_and_mutations().await?;
    cancellation().await?;
    requester_guards().await?;
    credential_debug_redaction()?;
    gitlab_oauth_lifecycle().await?;
    registry_unknown_length_archive_is_bounded().await?;
    review_regressions().await?;
    println!("NATIVE_TRANSPORT_SMOKE_OK controlled loopback HTTP/TLS, real reqwest/rustls");
    Ok(())
}

async fn live_public() -> SmokeResult {
    let transport = NativeTransport::new(TransportConfig {
        max_read_retries: 0,
        request_timeout: Duration::from_secs(15),
        ..TransportConfig::default()
    })?;
    let cancel = CancellationToken::new();
    let github = ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId("https://github.com".into()),
    provider: ForgeKind::Github,
    web_base: "https://github.com".into(),
    rest_base: "https://api.github.com".into(),
    graphql_base: Some("https://api.github.com/graphql".into()),
    ca_policy: None,
    revision: 1, };
    match transport
        .client(github, None, ActorContext::PublicMetadata)?
        .request(ApiRequest::get("meta"), &cancel)
        .await
    {
        Ok(response) => {
            let _: Value = response.json()?;
            println!(
                "LIVE_PUBLIC github.com /meta HTTP {} bytes={}",
                response.status,
                response.body.bytes()?.len()
            );
        }
        Err(ForgeError::RateLimited { .. }) => println!(
            "LIVE_PUBLIC github.com /meta anonymous quota exhausted; successful GitHub metadata qualification requires quota reset or an explicit native account"
        ),
        Err(error) => return Err(error.into()),
    }
    let gitlab = origin("https://gitlab.com", ForgeKind::Gitlab);
    match transport
        .client(gitlab, None, ActorContext::PublicMetadata)?
        .request(ApiRequest::get("metadata"), &cancel)
        .await
    {
        Ok(response) => {
            let _: Value = response.json()?;
            println!(
                "LIVE_PUBLIC gitlab.com /metadata HTTP {} bytes={}",
                response.status,
                response.body.bytes()?.len()
            );
        }
        Err(ForgeError::Auth(_)) | Err(ForgeError::PermissionDenied(_)) => println!(
            "LIVE_PUBLIC gitlab.com /metadata requires an explicit account; authenticated qualification not exercised"
        ),
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

#[tokio::main]
async fn main() -> SmokeResult {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args
        .iter()
        .any(|arg| !matches!(arg.as_str(), "--live-public" | "--review-regressions"))
    {
        return Err("only --live-public and --review-regressions are accepted; credentials are never read from CLI/environment".into());
    }
    if args.iter().any(|arg| arg == "--review-regressions") {
        return review_regressions().await;
    }
    run_smoke().await?;
    if args.iter().any(|arg| arg == "--live-public") {
        live_public().await?;
    }
    Ok(())
}

pub async fn distribution_private_transport() -> SmokeResult {
    use sha2::{Digest,Sha256};
    let body=bytes::Bytes::from_static(b"secure-file-content-canary");
    let file=noli_ui_api::ForgeSelectedReleaseAsset {selection_id:"a".repeat(64),name:"credential.bin".into(),size:body.len() as u64,sha256:format!("{:x}",Sha256::digest(&body)),content_type:"application/octet-stream".into()};
    let upload_status=Arc::new(AtomicUsize::new(201));let response_status=upload_status.clone();
    let fixture=Fixture::start(move |_|Reply::json(response_status.load(Ordering::Acquire) as u16,json!({"id":9,"message":"secure-file-content-canary"}))).await;
    let client=fixture.client(&NativeTransport::new(config())?,"distribution");
    let request=ApiRequest::gitlab_secure_file_upload("17",&file,body)?;
    assert!(!format!("{request:?}").contains("canary"));
    client.request(request,&CancellationToken::new()).await?;
    {
        let seen=fixture.seen.lock();assert_eq!(seen.len(),1);
        assert_eq!(seen[0].method,"POST");assert_eq!(seen[0].target,"/api/v4/projects/17/secure_files");
        assert!(seen[0].header("content-type").unwrap().starts_with("multipart/form-data; boundary=noli"));
        let body=std::str::from_utf8(&seen[0].body)?;
        assert!(body.contains("name=\"file\"; filename=\"credential.bin\""));assert!(body.contains("secure-file-content-canary"));
        assert!(!body.contains("fixture-credential-canary"));
    }
    upload_status.store(500,Ordering::Release);
    let request=ApiRequest::gitlab_secure_file_upload("17",&file,bytes::Bytes::from_static(b"secure-file-content-canary"))?;
    let error=client.request(request,&CancellationToken::new()).await.unwrap_err();
    assert!(!error.to_string().contains("secure-file-content-canary"));
    let target=Fixture::start(|_|Reply::bytes(200,b"private file".to_vec())).await;
    let location=target.base.clone();
    let checksum=format!("{:x}",Sha256::digest(b"private file"));let expected=checksum.clone();
    let download_status=Arc::new(AtomicUsize::new(302));let response_status=download_status.clone();
    let fixture=Fixture::start(move |seen| {
        if seen.target=="/api/v4/projects/17" {return Reply::json(200,json!({"id":17,"path_with_namespace":"team/repo","web_url":format!("http://{}/team/repo",seen.header("host").unwrap())}));}
        if seen.target=="/api/v4/projects/17/secure_files/9" {return Reply::json(200,json!({"id":9,"name":"credential.bin","checksum_algorithm":"sha256","checksum":expected}));}
        if response_status.load(Ordering::Acquire)==500 {return Reply::json(500,json!({"message":"secure-file-content-canary"}));}
        Reply::bytes(302,vec![]).header("location",location.clone())
    }).await;
    let client=fixture.client(&NativeTransport::new(config())?,"distribution");
    let context=noli_ui_api::ForgeCacheContext {repository:noli_ui_api::ForgeRepositoryRef {origin:client.origin().id.clone(),id:noli_ui_api::StableRepositoryId::Gitlab {project_id:"17".into()}},account:ForgeAccountId("distribution".into()),authorization_generation:1,binding_generation:None,origin_revision:1,ca_policy:None};
    let file=noli_ui_api::ForgeDistributionFile::SecureFile {id:"9".into(),name:"credential.bin".into(),sha256:checksum};
    assert!(noli_forge::distribution_download::download(&client,&context,&file,tempfile::NamedTempFile::new()?,&CancellationToken::new()).await.is_err());
    assert!(target.seen.lock().is_empty(),"Cross-origin registry redirects must not receive a credential or download request");
    download_status.store(500,Ordering::Release);
    let error=noli_forge::distribution_download::download(&client,&context,&file,tempfile::NamedTempFile::new()?,&CancellationToken::new()).await.unwrap_err();
    assert!(!error.to_string().contains("secure-file-content-canary"));
    Ok(())
}

pub async fn artifact_registry_exchange() -> SmokeResult {
    use base64::Engine;
    use std::sync::atomic::{AtomicU16,Ordering};
    let (tls,trust)=tls_material()?;
    let status=Arc::new(AtomicU16::new(200));let reply_status=status.clone();
    let fixture=Fixture::serve(Arc::new(move |request| {
        assert_eq!(request.method,"POST");assert_eq!(request.target,"/api/v4/token_exchange");
        assert_eq!(serde_json::from_slice::<Value>(&request.body).unwrap(),json!({"audience":"gitlab-artifact-registry","expires_in":900}));
        let status=reply_status.load(Ordering::Acquire);
        if status!=200 {return Reply::json(status,json!({"message":"private-exchange-canary"})).header("location","/api/v4/steal");}
        let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let payload=base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({"iss":format!("https://{}",request.header("host").unwrap()),"sub":"gid://gitlab/User/17","aud":["gitlab-artifact-registry"],"exp":now+900})).unwrap());
        Reply::json(200,json!({"token":format!("e30.{payload}.c2ln")}))
    }),Some(tls)).await;
    let mut origin=fixture.origin();origin.ca_policy=Some(trust.policy_ref());origin.artifact_registry_base=Some("https://ar.example.com/npm".into());
    let transport=NativeTransport::new(TransportConfig {max_read_retries:3,..config()})?;
    let client=transport.client(origin.clone(),Some(trust.clone()),actor("artifact"))?;
    let cancel=CancellationToken::new();
    let request=ApiRequest::gitlab_artifact_token();assert!(request.rest_read_cache_key().is_none());assert!(!request.is_mutation());
    let credential=noli_forge::artifact_registry::exchange(&client,"17",&cancel).await?;
    assert_eq!(credential.status.subject,"gid://gitlab/User/17");assert_eq!(credential.status.registry_base,origin.artifact_registry_base);
    assert!(!serde_json::to_string(&credential.status)?.contains(credential.token()));
    assert!(!format!("{credential:?}").contains(credential.token()));
    for (index,code) in [500,429,307,404].into_iter().enumerate() {
        status.store(code,Ordering::Release);
        let error=noli_forge::artifact_registry::exchange(&client,"17",&cancel).await.unwrap_err();
        assert!(!error.to_string().contains("private-exchange-canary"));
        if code==404 {assert!(matches!(error,ForgeError::Unsupported(_)));}
        assert_eq!(fixture.seen.lock().len(),index+2,"credential exchange is never retried or redirected");
    }
    let public=transport.client(origin,Some(trust),ActorContext::PublicMetadata)?;
    assert!(public.request(ApiRequest::gitlab_artifact_token(),&cancel).await.is_err());
    assert_eq!(fixture.seen.lock().len(),5);
    Ok(())
}

pub async fn registry_package_retrieval() -> SmokeResult {
    use base64::Engine;
    use sha2::Digest;
    let (tls,trust)=tls_material()?;
    let mode=Arc::new(AtomicUsize::new(0));let response_mode=mode.clone();
    let sri=format!("sha512-{}",base64::engine::general_purpose::STANDARD.encode(sha2::Sha512::digest(b"private archive")));
    let fixture=Fixture::serve(Arc::new(move |request| {
        let mode=response_mode.load(Ordering::Acquire);
        if request.target=="/api/v4/%40team%2Fapp" {
            assert_eq!(request.header("authorization"),Some("Bearer fixture-credential-canary"));
            assert_eq!(request.header("accept"),Some("application/vnd.npm.install-v1+json"));
            if mode==4 {return Reply::bytes(302,vec![]).header("location",format!("http://{}/api/v4/steal",request.header("host").unwrap()));}
            if mode==5 {return Reply::json(500,json!({"message":"fixture-credential-canary"}));}
            let host=if mode==3 {"127.0.0.1:1"}else{request.header("host").unwrap()};
            let scheme=if mode==2 {"http"}else{"https"};
            return Reply::json(200,json!({"versions":{"1.0.0":{"name":"@team/app","version":"1.0.0","dist":{"tarball":format!("{scheme}://{host}/api/v4/archive.tgz"),"integrity":sri}}}}));
        }
        if request.target=="/api/v4/anonymous.tgz" {
            assert!(request.header("authorization").is_none(),"even same-origin redirects discard bearer credentials");
            return Reply::bytes(200,b"private archive".to_vec());
        }
        assert_eq!(request.target,"/api/v4/archive.tgz");
        assert_eq!(request.header("authorization"),Some("Bearer fixture-credential-canary"));
        match mode {
            1=>Reply::bytes(200,b"tampered archive".to_vec()),
            6=>Reply::bytes(302,vec![]).header("location",format!("http://{}/api/v4/steal",request.header("host").unwrap())),
            7=>Reply::bytes(302,vec![]).header("location","https://127.0.0.1:1/steal"),
            8=>Reply::bytes(302,vec![]).header("location","/api/v4/anonymous.tgz"),
            9=>Reply::bytes(200,b"private archive".to_vec()).delayed(Duration::from_secs(30)),
            _=>Reply::bytes(200,b"private archive".to_vec()),
        }
    }),Some(tls)).await;
    let mut origin=fixture.origin();origin.ca_policy=Some(trust.policy_ref());
    let transport=NativeTransport::new(TransportConfig {max_read_retries:0,..config()})?;
    let client=transport.client(origin,Some(trust),actor("private-registry"))?;
    let cancel=CancellationToken::new();
    let file=noli_forge::registry_packages::fetch(&client,"@team/app","1.0.0",tempfile::NamedTempFile::new()?,&cancel).await?;
    assert_eq!(std::fs::read(file.path())?,b"private archive");
    for failure in 1..=7 {
        mode.store(failure,Ordering::Release);
        let error=noli_forge::registry_packages::fetch(&client,"@team/app","1.0.0",tempfile::NamedTempFile::new()?,&cancel).await.unwrap_err();
        assert!(!error.to_string().contains("fixture-credential-canary"));
    }
    mode.store(8,Ordering::Release);
    let file=noli_forge::registry_packages::fetch(&client,"@team/app","1.0.0",tempfile::NamedTempFile::new()?,&cancel).await?;
    assert_eq!(std::fs::read(file.path())?,b"private archive");
    mode.store(9,Ordering::Release);let expected=fixture.seen.lock().len()+2;
    let pending=noli_forge::registry_packages::fetch(&client,"@team/app","1.0.0",tempfile::NamedTempFile::new()?,&cancel);
    tokio::pin!(pending);
    tokio::select! {result=&mut pending=>panic!("slow retrieval completed before cancellation: {result:?}"),_ =fixture.wait_for(expected)=>cancel.cancel()};
    assert!(matches!(pending.await,Err(ForgeError::Cancelled(_))));
    assert!(fixture.seen.lock().iter().all(|request|!request.target.ends_with("/steal")));
    Ok(())
}

pub async fn registry_unknown_length_archive_is_bounded() -> SmokeResult {
    use noli_forge::transport::download::{self,ByteSelection};
    let (tls,trust)=tls_material()?;
    let bytes=Arc::new(AtomicUsize::new(download::ARCHIVE_BYTES));let response_bytes=bytes.clone();
    // The shared fixture shuts down TLS after the terminating HTTP chunk.
    // Dropping an unflushed TLS stream can discard the boundary-crossing bytes.
    let fixture=Fixture::serve(Arc::new(move |_|Reply::zero_stream(response_bytes.load(Ordering::Acquire))),Some(tls)).await;
    let mut origin=fixture.origin();origin.ca_policy=Some(trust.policy_ref());
    // Exercise the 32 MiB stream boundary, not the short control-request deadline,
    // including when another qualification job competes for disk or TLS workers.
    let transport=NativeTransport::new(TransportConfig {request_timeout:Duration::from_secs(60),..config()})?;
    let client=transport.client(origin,Some(trust),actor("stream-cap"))?;
    let file=download::fetch(&client,"archive.tgz".into(),ByteSelection::Archive,tempfile::NamedTempFile::new()?,&CancellationToken::new()).await?;
    assert_eq!(file.receipt.bytes,download::ARCHIVE_BYTES as u64);
    assert_eq!(file.file.as_file().metadata()?.len(),download::ARCHIVE_BYTES as u64);
    assert!(!file.receipt.truncated,"a complete stream at the cap must succeed");
    bytes.store(download::ARCHIVE_BYTES+1,Ordering::Release);
    let file=tempfile::NamedTempFile::new()?;let retained=file.as_file().try_clone()?;
    let error=download::fetch(&client,"archive.tgz".into(),ByteSelection::Archive,file,&CancellationToken::new()).await.err().expect("an oversized stream must fail");
    assert!(error.to_string().contains("bounded byte scan"),"unexpected streaming failure before byte-cap rejection: {error}");
    assert!(retained.metadata()?.len()<=download::ARCHIVE_BYTES as u64,"the reader enforces the limit while streaming into a file");
    println!("TLS_ARCHIVE_BOUNDARY_OK exact_limit={} oversized={}",download::ARCHIVE_BYTES,download::ARCHIVE_BYTES+1);
    Ok(())
}

pub async fn distribution_unknown_length_downloads(secure:bool)->SmokeResult {
    use sha2::{Digest,Sha256};
    const LIMIT:usize=16*1024*1024;
    let mut hash=Sha256::new();let chunk=[0u8;64*1024];
    for _ in 0..LIMIT/chunk.len() {hash.update(&chunk);}
    let checksum=format!("{:x}",hash.finalize());let expected=checksum.clone();
    let bytes=Arc::new(AtomicUsize::new(LIMIT));let response_bytes=bytes.clone();
    let fixture=Fixture::start(move |seen| {
        let path=seen.target.split('?').next().unwrap();
        match path {
            "/api/v4/projects/17"=>Reply::json(200,json!({"id":17,"path_with_namespace":"team/repo","web_url":format!("http://{}/team/repo",seen.header("host").unwrap())})),
            "/api/v4/projects/17/secure_files/9"=>Reply::json(200,json!({"id":9,"name":"private.bin","checksum_algorithm":"sha256","checksum":expected})),
            "/api/v4/projects/17/packages/7"=>Reply::json(200,json!({"id":7,"name":"app","version":"1.2.3","package_type":"generic"})),
            "/api/v4/projects/17/packages/7/package_files"=>Reply::json(200,json!([{"id":8,"file_name":"private.bin","file_sha256":expected}])),
            _=>Reply::zero_stream(response_bytes.load(Ordering::Acquire)),
        }
    }).await;
    let transport=NativeTransport::new(TransportConfig {request_timeout:Duration::from_secs(60),..config()})?;
    let client=fixture.client(&transport,"distribution-stream");
    let context=noli_ui_api::ForgeCacheContext {repository:noli_ui_api::ForgeRepositoryRef {origin:client.origin().id.clone(),id:noli_ui_api::StableRepositoryId::Gitlab {project_id:"17".into()}},account:ForgeAccountId("distribution-stream".into()),authorization_generation:1,binding_generation:None,origin_revision:1,ca_policy:None};
    let source=if secure {noli_ui_api::ForgeDistributionFile::SecureFile {id:"9".into(),name:"private.bin".into(),sha256:checksum.clone()}}
        else {noli_ui_api::ForgeDistributionFile::Package {package_id:"7".into(),file_id:"8".into(),name:"app".into(),version:"1.2.3".into(),filename:"private.bin".into(),sha256:checksum.clone()}};
    let root=tempfile::tempdir()?;let storage=Arc::new(noli_forge::release_storage::ReleaseStorage::new(root.path())?);
    let staged=storage.stage().await?;
    let (file,name)=noli_forge::distribution_download::download(&client,&context,&source,staged,&CancellationToken::new()).await?;
    assert_eq!(name,"private.bin");assert_eq!(file.as_file().metadata()?.len(),LIMIT as u64);
    let install_storage=storage.clone();let owner=noli_ui_api::ForgeMutationOwner::Rpc {session_id:"stream-fixture".into()};
    let selected=tokio::task::spawn_blocking(move ||install_storage.install_readonly_file(file.into_inner(),&context,&owner,name)).await??;
    assert_eq!(selected.size,LIMIT as u64);assert_eq!(selected.sha256,checksum);
    bytes.store(LIMIT+chunk.len(),Ordering::Release);
    let staged=storage.stage().await?;let retained=staged.as_file().try_clone()?;
    let context=noli_ui_api::ForgeCacheContext {repository:noli_ui_api::ForgeRepositoryRef {origin:client.origin().id.clone(),id:noli_ui_api::StableRepositoryId::Gitlab {project_id:"17".into()}},account:ForgeAccountId("distribution-stream".into()),authorization_generation:1,binding_generation:None,origin_revision:1,ca_policy:None};
    let error=noli_forge::distribution_download::download(&client,&context,&source,staged,&CancellationToken::new()).await.err().expect("unknown-length oversized private file must fail");
    assert!(error.to_string().contains("bounded byte scan"),"unexpected stream error: {error}");
    assert!(retained.metadata()?.len()<=LIMIT as u64,"the file never exceeds 16 MiB, even without Content-Length");
    Ok(())
}
