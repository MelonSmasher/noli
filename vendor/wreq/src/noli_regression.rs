//! Loopback/Unix-only dependency regressions. No provider or ambient proxy use.
use std::{sync::{Arc, atomic::{AtomicUsize, Ordering}}, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use crate::{Client, ClientBuilder, Proxy, tls::trust::{CertStore, Identity}};

const DEADLINE: Duration = Duration::from_secs(5);
fn client() -> ClientBuilder {
    Client::builder().no_proxy().http1_only().retry(crate::retry::Policy::never())
        .retry_canceled_requests(false).connect_timeout(DEADLINE).timeout(DEADLINE)
}
async fn headers<S: AsyncRead + Unpin>(io: &mut S) -> Vec<u8> {
    let mut result = Vec::new();
    while !result.ends_with(b"\r\n\r\n") {
        assert!(result.len() < 16 * 1024);
        result.push(io.read_u8().await.unwrap());
    }
    result
}
async fn respond<S: AsyncWrite + Unpin>(io: &mut S) {
    io.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").await.unwrap();
    io.flush().await.unwrap();
}
struct Certificate { cert: rcgen::Certificate, key: rcgen::KeyPair }
impl Certificate {
    fn new(name: &str) -> Self {
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec![name.into()]).unwrap();
        Self { cert, key: signing_key }
    }
    fn der(&self) -> CertificateDer<'static> { self.cert.der().clone() }
    fn trust(&self) -> CertStore { CertStore::from_der_certs([self.cert.der().as_ref()]).unwrap() }
    fn identity(&self) -> Identity {
        Identity::from_pkcs8_pem(self.cert.pem().as_bytes(), self.key.serialize_pem().as_bytes()).unwrap()
    }
    fn server(&self, trusted_client: Option<(&Self, bool)>) -> TlsAcceptor {
        let builder = rustls::ServerConfig::builder_with_provider(
            Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions().unwrap();
        let builder = match trusted_client {
            Some((cert, required)) => {
                let mut roots = rustls::RootCertStore::empty();
                roots.add(cert.der()).unwrap();
                let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
                    Arc::new(roots), Arc::new(rustls::crypto::aws_lc_rs::default_provider()));
                let verifier = if required { verifier } else { verifier.allow_unauthenticated() };
                builder.with_client_cert_verifier(verifier.build().unwrap())
            }
            None => builder.with_no_client_auth(),
        };
        let key = PrivatePkcs8KeyDer::from(self.key.serialize_der());
        let mut config = builder.with_single_cert(vec![self.der()], key.into()).unwrap();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        TlsAcceptor::from(Arc::new(config))
    }
}

// Both leaves chain to the same synthetic issuer. Trust inherited from the
// opposite leg would therefore authenticate the deliberately unconfigured leg.
fn shared_issuer_endpoints() -> (Certificate, Certificate, Certificate) {
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign];
    let cert = params.self_signed(&key).unwrap();
    let (proxy, origin) = {
        let issuer = rcgen::Issuer::from_params(&params, &key);
        let issued = |name: &str| {
            let key = rcgen::KeyPair::generate().unwrap();
            let mut params = rcgen::CertificateParams::new(vec![name.into()]).unwrap();
            params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
            params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
            let cert = params.signed_by(&key, &issuer).unwrap();
            Certificate { cert, key }
        };
        (issued("127.0.0.1"), issued("logical.test"))
    };
    (Certificate { cert, key }, proxy, origin)
}

#[derive(Debug, PartialEq, Eq)]
enum TrustBoundary {
    ProxyHandshake(bool),
    Connect,
    OriginHandshake(bool),
    OriginRequest,
    AbsoluteRequest,
}

async fn proxy_identity_case(explicit_proxy_identity: bool, target_identity: u8) {
    let origin = Certificate::new("logical.test");
    let proxy = Certificate::new("127.0.0.1");
    let origin_client = Certificate::new("origin-client.test");
    let proxy_client = Certificate::new("proxy-client.test");
    let wrong_client = Certificate::new("wrong-client.test");
    let proxy_acceptor = if explicit_proxy_identity {
        proxy.server(Some((&proxy_client, true)))
    } else {
        // A proxy deliberately requests the origin identity. It must see none.
        proxy.server(Some((&origin_client, false)))
    };
    let origin_acceptor = origin.server(Some((&origin_client, true)));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let expected_proxy = explicit_proxy_identity.then(|| proxy_client.der());
    let expected_origin = origin_client.der();
    let peer = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut proxy_tls = proxy_acceptor.accept(socket).await.unwrap();
        assert_eq!(proxy_tls.get_ref().1.peer_certificates().and_then(|chain| chain.first()).cloned(), expected_proxy);
        let request = headers(&mut proxy_tls).await;
        assert!(request.starts_with(b"CONNECT logical.test:443 HTTP/1.1\r\n"));
        assert!(!request.windows(14).any(|part| part == b"Authorization:"));
        proxy_tls.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await.unwrap();
        proxy_tls.flush().await.unwrap();
        match origin_acceptor.accept(proxy_tls).await {
            Ok(mut tls) => {
                assert_eq!(target_identity, 1, "missing/wrong target identity was accepted");
                assert_eq!(tls.get_ref().1.peer_certificates().unwrap()[0], expected_origin);
                assert_eq!(tls.get_ref().1.server_name(), Some("logical.test"));
                assert!(headers(&mut tls).await.starts_with(b"GET /identity HTTP/1.1\r\n"));
                respond(&mut tls).await;
            }
            Err(_) => assert_ne!(target_identity, 1),
        }
    });
    let mut builder = client().proxy(Proxy::all(format!("https://{address}")).unwrap())
        .tls_cert_store(origin.trust()).proxy_tls_cert_store(proxy.trust());
    if explicit_proxy_identity { builder = builder.proxy_tls_identity(proxy_client.identity()); }
    if target_identity == 1 { builder = builder.tls_identity(origin_client.identity()); }
    if target_identity == 2 { builder = builder.tls_identity(wrong_client.identity()); }
    let result = builder.build().unwrap().get("https://logical.test/identity").send().await;
    if target_identity == 1 { assert_eq!(result.unwrap().bytes().await.unwrap().as_ref(), b"ok"); }
    else { assert!(result.is_err()); }
    tokio::time::timeout(DEADLINE, peer).await.unwrap().unwrap();
}

#[tokio::test]
async fn noli_proxy_and_target_identity_are_independent() {
    tokio::time::timeout(Duration::from_secs(25), async {
        proxy_identity_case(false, 1).await;
        proxy_identity_case(true, 1).await;
        proxy_identity_case(false, 0).await;
        proxy_identity_case(false, 2).await;
    }).await.unwrap();
}

#[tokio::test]
async fn noli_proxy_and_target_trust_are_independent() {
    for target_https in [true, false] {
        for (trust_proxy, trust_origin) in [(false, true), (true, false), (true, true)] {
            let (issuer, proxy, origin) = shared_issuer_endpoints();
            let proxy_acceptor = proxy.server(None);
            let origin_acceptor = origin.server(None);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let peer = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let mut boundaries = Vec::new();
                match proxy_acceptor.accept(socket).await {
                    Err(_) => boundaries.push(TrustBoundary::ProxyHandshake(false)),
                    Ok(mut proxy_tls) => {
                        boundaries.push(TrustBoundary::ProxyHandshake(true));
                        let request = headers(&mut proxy_tls).await;
                        if target_https {
                            assert!(request.starts_with(b"CONNECT logical.test:443 HTTP/1.1\r\n"));
                            boundaries.push(TrustBoundary::Connect);
                            proxy_tls.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await.unwrap();
                            proxy_tls.flush().await.unwrap();
                            match origin_acceptor.accept(proxy_tls).await {
                                Err(_) => boundaries.push(TrustBoundary::OriginHandshake(false)),
                                Ok(mut origin_tls) => {
                                    boundaries.push(TrustBoundary::OriginHandshake(true));
                                    assert_eq!(origin_tls.get_ref().1.server_name(), Some("logical.test"));
                                    assert!(headers(&mut origin_tls).await.starts_with(b"GET /trust HTTP/1.1\r\n"));
                                    boundaries.push(TrustBoundary::OriginRequest);
                                    respond(&mut origin_tls).await;
                                }
                            }
                        } else {
                            assert!(request.starts_with(b"GET http://logical.test/trust HTTP/1.1\r\n"));
                            assert!(String::from_utf8_lossy(&request).to_ascii_lowercase().contains("\r\nhost: logical.test\r\n"));
                            boundaries.push(TrustBoundary::AbsoluteRequest);
                            respond(&mut proxy_tls).await;
                        }
                    }
                }
                boundaries
            });
            let mut builder = client().proxy(Proxy::all(format!("https://{address}")).unwrap());
            if trust_proxy { builder = builder.proxy_tls_cert_store(issuer.trust()); }
            if trust_origin { builder = builder.tls_cert_store(issuer.trust()); }
            let url = if target_https { "https://logical.test/trust" } else { "http://logical.test/trust" };
            let result = builder.build().unwrap().get(url).send().await;
            if trust_proxy && (!target_https || trust_origin) {
                assert_eq!(result.unwrap().bytes().await.unwrap().as_ref(), b"ok");
            } else {
                let error = result.err().expect("missing leg trust must reject the actual handshake");
                assert!(error.is_tls(), "a timeout/I/O failure is not the missing-trust oracle");
                assert!(!error.is_timeout());
            }
            let boundaries = tokio::time::timeout(DEADLINE, peer).await.unwrap().unwrap();
            let expected = if !trust_proxy {
                vec![TrustBoundary::ProxyHandshake(false)]
            } else if !target_https {
                vec![TrustBoundary::ProxyHandshake(true), TrustBoundary::AbsoluteRequest]
            } else if !trust_origin {
                vec![TrustBoundary::ProxyHandshake(true), TrustBoundary::Connect, TrustBoundary::OriginHandshake(false)]
            } else {
                vec![TrustBoundary::ProxyHandshake(true), TrustBoundary::Connect, TrustBoundary::OriginHandshake(true), TrustBoundary::OriginRequest]
            };
            assert_eq!(boundaries, expected, "the intended TLS leg, not an earlier/later failure, must decide the case");
        }
    }
}

#[tokio::test]
async fn noli_proxy_alpn_is_an_explicit_client_policy() {
    for target_https in [true, false] {
        // New clients must not inherit an earlier client's opt-in.
        for opt_in in [true, false] {
            tokio::time::timeout(DEADLINE, async {
                let proxy = Certificate::new("127.0.0.1");
                let origin = Certificate::new("logical.test");
                let proxy_acceptor = proxy.server(None);
                let origin_acceptor = origin.server(None);
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = listener.local_addr().unwrap();
                let (completed, completion) = tokio::sync::oneshot::channel();
                let peer = tokio::spawn(async move {
                    let (socket, _) = listener.accept().await.unwrap();
                    let start = tokio_rustls::LazyConfigAcceptor::new(rustls::server::Acceptor::default(), socket).await.unwrap();
                    let offers: Vec<Vec<u8>> = start.client_hello().alpn().into_iter().flatten().map(<[u8]>::to_vec).collect();
                    let mut tls = start.into_stream(proxy_acceptor.config().clone()).await.unwrap();
                    let selected = tls.get_ref().1.alpn_protocol().map(<[u8]>::to_vec);
                    let raw = headers(&mut tls).await;
                    if target_https {
                        assert!(raw.starts_with(b"CONNECT logical.test:443 HTTP/1.1\r\n"));
                        tls.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await.unwrap();
                        tls.flush().await.unwrap();
                        let start = tokio_rustls::LazyConfigAcceptor::new(rustls::server::Acceptor::default(), tls).await.unwrap();
                        let origin_offers: Vec<Vec<u8>> = start.client_hello().alpn().into_iter().flatten().map(<[u8]>::to_vec).collect();
                        assert_eq!(origin_offers, [b"http/1.1".to_vec()]);
                        let mut tls = start.into_stream(origin_acceptor.config().clone()).await.unwrap();
                        assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
                        assert_eq!(tls.get_ref().1.server_name(), Some("logical.test"));
                        assert!(headers(&mut tls).await.starts_with(b"GET /alpn HTTP/1.1\r\n"));
                        respond(&mut tls).await;
                    } else {
                        assert!(raw.starts_with(b"GET http://logical.test/alpn HTTP/1.1\r\n"));
                        respond(&mut tls).await;
                    }
                    tokio::select! {
                        result = completion => result.unwrap(),
                        extra = listener.accept() => panic!("unexpected second proxy attempt: {extra:?}"),
                    }
                    assert!(tokio::time::timeout(Duration::from_millis(20), listener.accept()).await.is_err());
                    (offers, selected)
                });
                let mut builder = client().proxy(Proxy::all(format!("https://{address}")).unwrap())
                    .proxy_tls_cert_store(proxy.trust()).tls_cert_store(origin.trust());
                if opt_in { builder = builder.proxy_http1_only(); }
                let url = if target_https { "https://logical.test/alpn" } else { "http://logical.test/alpn" };
                let client = builder.build().unwrap();
                assert_eq!(client.get(url).send().await.unwrap().bytes().await.unwrap().as_ref(), b"ok");
                completed.send(()).unwrap();
                let (offers, selected) = peer.await.unwrap();
                assert_eq!(offers, if opt_in { vec![b"http/1.1".to_vec()] } else { vec![] });
                assert_eq!(selected, opt_in.then(|| b"http/1.1".to_vec()));
            }).await.unwrap();
        }
    }
}

#[derive(Clone)]
struct NoDns(Arc<AtomicUsize>);
impl crate::dns::Resolve for NoDns {
    fn resolve(&self, _: crate::dns::Name) -> crate::dns::Resolving {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err("DNS forbidden by Unix regression".into()) })
    }
}

#[cfg(unix)]
#[tokio::test]
async fn noli_direct_unix_preserves_http_authority_without_dns_or_connect() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plain.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let dns = Arc::new(AtomicUsize::new(0));
    let peer = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = headers(&mut socket).await;
        assert!(request.starts_with(b"GET /unix?x=1 HTTP/1.1\r\n"));
        assert!(String::from_utf8_lossy(&request).to_ascii_lowercase().contains("host: logical.test:4321\r\n"));
        respond(&mut socket).await;
    });
    let transport = client().dns_resolver(NoDns(dns.clone())).direct_unix_socket(path).build().unwrap();
    assert_eq!(transport.get("http://logical.test:4321/unix?x=1").send().await.unwrap().bytes().await.unwrap().as_ref(), b"ok");
    tokio::time::timeout(DEADLINE, peer).await.unwrap().unwrap();
    assert_eq!(dns.load(Ordering::SeqCst), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn noli_direct_tls_unix_enforces_name_trust_and_client_identity() {
    for mode in 0..5 {
        let server = Certificate::new("logical.test");
        let identity = Certificate::new("unix-client.test");
        let wrong = Certificate::new("wrong-client.test");
        let acceptor = server.server(Some((&identity, true)));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tls.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let expected_identity = identity.der();
        let peer = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            match acceptor.accept(socket).await {
                Ok(mut tls) => {
                    assert_eq!(mode, 0);
                    assert_eq!(tls.get_ref().1.server_name(), Some("logical.test"));
                    assert_eq!(tls.get_ref().1.peer_certificates().unwrap()[0], expected_identity);
                    assert!(headers(&mut tls).await.starts_with(b"GET /direct HTTP/1.1\r\n"));
                    respond(&mut tls).await;
                }
                Err(_) => assert_ne!(mode, 0),
            }
        });
        let dns = Arc::new(AtomicUsize::new(0));
        let mut builder = client().direct_unix_socket(path).dns_resolver(NoDns(dns.clone()));
        if mode != 1 { builder = builder.tls_cert_store(server.trust()); }
        if mode != 3 { builder = builder.tls_identity(if mode == 4 { wrong.identity() } else { identity.identity() }); }
        let url = if mode == 2 { "https://wrong-name.test/direct" } else { "https://logical.test/direct" };
        let result = builder.build().unwrap().get(url).send().await;
        if mode == 0 { assert_eq!(result.unwrap().bytes().await.unwrap().as_ref(), b"ok"); }
        else { assert!(result.is_err()); }
        tokio::time::timeout(DEADLINE, peer).await.unwrap().unwrap();
        assert_eq!(dns.load(Ordering::SeqCst), 0);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn noli_unix_absent_peer_close_conflicts_and_cancel_never_fall_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing.sock");
    let dns = Arc::new(AtomicUsize::new(0));
    let transport = client().direct_unix_socket(path.clone()).dns_resolver(NoDns(dns.clone())).build().unwrap();
    assert!(transport.get("https://logical.test/").send().await.is_err());
    assert!(transport.get("https://logical.test/").proxy(Proxy::all("http://127.0.0.1:9").unwrap()).send().await.is_err());
    assert!(client().direct_unix_socket(path.clone()).proxy(Proxy::all("http://127.0.0.1:9").unwrap()).build().is_err());
    assert!(client().direct_unix_socket(path.clone()).tls_verify_hostname(false).build().is_err());
    for cancel in [false, true] {
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let peer = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            if cancel {
                let mut buf = [0; 4096];
                loop { if socket.read(&mut buf).await.unwrap() == 0 { break; } }
            }
        });
        let transport = client().direct_unix_socket(path.clone()).dns_resolver(NoDns(dns.clone())).build().unwrap();
        if cancel {
            assert!(tokio::time::timeout(Duration::from_millis(100), transport.get("https://logical.test/").send()).await.is_err());
        } else { assert!(transport.get("https://logical.test/").send().await.is_err()); }
        tokio::time::timeout(DEADLINE, peer).await.unwrap().unwrap();
        std::fs::remove_file(&path).unwrap();
    }
    assert_eq!(dns.load(Ordering::SeqCst), 0);
}

#[cfg(not(unix))]
#[test]
fn noli_direct_unix_is_explicitly_unsupported() {
    assert!(client().direct_unix_socket("not-a-network-route").build().is_err());
}

#[tokio::test]
async fn noli_connect_failure_does_not_fall_back_or_requeue() {
    for response in [b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n".as_slice(), b"HTTP/1.1 200".as_slice()] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let peer = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert!(headers(&mut socket).await.starts_with(b"CONNECT logical.test:443 HTTP/1.1\r\n"));
            socket.write_all(response).await.unwrap();
            socket.shutdown().await.unwrap();
            assert!(tokio::time::timeout(Duration::from_millis(100), listener.accept()).await.is_err());
        });
        let dns = Arc::new(AtomicUsize::new(0));
        let transport = client().dns_resolver(NoDns(dns.clone()))
            .proxy(Proxy::all(format!("http://{address}")).unwrap()).build().unwrap();
        assert!(transport.get("https://logical.test/").send().await.is_err());
        tokio::time::timeout(DEADLINE, peer).await.unwrap().unwrap();
        assert_eq!(dns.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn noli_dispatched_request_is_not_replayed_on_peer_close() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let peer = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        assert!(headers(&mut socket).await.starts_with(b"GET /first HTTP/1.1\r\n"));
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await.unwrap();
        assert!(headers(&mut socket).await.starts_with(b"POST /second HTTP/1.1\r\n"));
        // The second request has crossed the physical-dispatch boundary.
        socket.shutdown().await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(150), listener.accept()).await.is_err());
    });
    let transport = client().build().unwrap();
    assert_eq!(transport.get(format!("http://{address}/first")).send().await.unwrap().bytes().await.unwrap().as_ref(), b"ok");
    assert!(transport.post(format!("http://{address}/second")).body("body").send().await.is_err());
    tokio::time::timeout(DEADLINE, peer).await.unwrap().unwrap();
}

#[tokio::test]
async fn noli_stale_pool_rst_has_bounded_socket_and_dispatch_counts() {
    for settle_ms in [0, 5] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (reset, closed) = tokio::sync::oneshot::channel();
        let (reset_now, reset_requested) = tokio::sync::oneshot::channel();
        let peer = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            headers(&mut socket).await;
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await.unwrap();
            reset_requested.await.unwrap();
            // RST, not a 503/redirect: exercise a stale pooled transport.
            socket2::SockRef::from(&socket).set_linger(Some(Duration::ZERO)).unwrap();
            drop(socket);
            reset.send(()).unwrap();
            let mut sockets = 1;
            let mut requests = 1;
            if let Ok(Ok((mut fresh, _))) = tokio::time::timeout(Duration::from_millis(250), listener.accept()).await {
                sockets += 1;
                if let Ok(request) = tokio::time::timeout(DEADLINE, headers(&mut fresh)).await {
                    assert!(request.starts_with(b"POST /after-reset HTTP/1.1\r\n"));
                    requests += 1;
                    respond(&mut fresh).await;
                }
            }
            assert!(tokio::time::timeout(Duration::from_millis(100), listener.accept()).await.is_err());
            (sockets, requests)
        });
        let transport = client().build().unwrap();
        assert_eq!(transport.get(format!("http://{address}/prime")).send().await.unwrap().bytes().await.unwrap().as_ref(), b"ok");
        reset_now.send(()).unwrap();
        closed.await.unwrap();
        tokio::time::sleep(Duration::from_millis(settle_ms)).await;
        // Either an unstarted error, or a fresh checkout after the idle socket
        // was evicted, is valid. Neither authorizes another physical dispatch.
        let result = transport.post(format!("http://{address}/after-reset")).body("synthetic").send().await;
        if let Ok(response) = result { assert_eq!(response.bytes().await.unwrap().as_ref(), b"ok"); }
        let (sockets, requests) = tokio::time::timeout(Duration::from_secs(6), peer).await.unwrap().unwrap();
        assert!((1..=2).contains(&sockets));
        assert!((1..=2).contains(&requests));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn noli_existing_unix_proxy_keeps_https_connect_semantics() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proxy.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let peer = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        assert!(headers(&mut socket).await.starts_with(b"CONNECT logical.test:443 HTTP/1.1\r\n"));
        socket.write_all(b"HTTP/1.1 407 Required\r\n\r\n").await.unwrap();
    });
    let transport = client().proxy(Proxy::unix(path).unwrap()).build().unwrap();
    assert!(transport.get("https://logical.test/").send().await.is_err());
    tokio::time::timeout(DEADLINE, peer).await.unwrap().unwrap();
}

#[test]
fn noli_nested_tls_classification_is_typed_not_string_based() {
    // Use the real proxy wrapper: io::Error::source delegates to its stored
    // error's source, skipping the stored TLS error itself.
    let handshake = crate::Error::tls(std::io::Error::other("synthetic handshake failure"));
    let tls = crate::Error::request(crate::error::ProxyConnect(Box::new(handshake)));
    assert!(tls.is_tls());
    let io = crate::Error::request(std::io::Error::new(std::io::ErrorKind::ConnectionReset, "TLS certificate hostname"));
    assert!(!io.is_tls(), "error text is not classification evidence");
    assert!(io.is_connection_reset());
}
