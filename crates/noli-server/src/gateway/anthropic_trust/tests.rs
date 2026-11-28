#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use noli_gateway::provider::anthropic::transport::{self, ClientOptions};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::{TlsAcceptor, rustls};

struct Certificates {
    pem: String,
    acceptor: TlsAcceptor,
}

fn certificates(name: &str) -> Certificates {
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    params.distinguished_name.push(rcgen::DnType::CommonName, name);
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign, rcgen::KeyUsagePurpose::CrlSign];
    let ca = params.self_signed(&key).unwrap();
    let server_key = rcgen::KeyPair::generate().unwrap();
    let mut server = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap();
    server.distinguished_name.push(rcgen::DnType::CommonName, "localhost");
    server.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let cert = server.signed_by(&server_key, &rcgen::Issuer::from_params(&params, &key)).unwrap();
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions().unwrap().with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], rustls::pki_types::PrivatePkcs8KeyDer::from(server_key.serialize_der()).into()).unwrap();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Certificates { pem: ca.pem(), acceptor: TlsAcceptor::from(Arc::new(config)) }
}

async fn request(peer: &Certificates, trust: Option<CertStore>, hostname: &str) -> bool {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let acceptor = peer.acceptor.clone();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let Ok(mut socket) = acceptor.accept(socket).await else { return false; };
        let mut headers = Vec::new();
        while !headers.ends_with(b"\r\n\r\n") {
            assert!(headers.len() < 8192);
            match socket.read_u8().await {
                Ok(byte) => headers.push(byte),
                Err(_) => return false,
            }
        }
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\nConnection: close\r\n\r\nsynthetic-tls").await.unwrap();
        true
    });
    let hostname_owned = hostname.to_owned();
    let client = tokio::task::spawn_blocking(move || transport::client_with_options(None, ClientOptions {
        trust,
        resolve: vec![(hostname_owned, address)],
        ..Default::default()
    }).unwrap()).await.unwrap();
    let response = tokio::time::timeout(Duration::from_secs(5), client.get(format!("https://{hostname}:{}/", address.port())).send()).await.unwrap();
    let accepted = match response {
        Ok(response) => {
            assert_eq!(response.status().as_u16(), 200);
            assert_eq!(response.text().await.unwrap(), "synthetic-tls");
            true
        }
        Err(error) => {
            assert!(error.is_tls(), "must reject through TLS verification, not routing: {error:?}");
            false
        }
    };
    assert_eq!(tokio::time::timeout(Duration::from_secs(5), server).await.unwrap().unwrap(), accepted);
    accepted
}

#[tokio::test]
async fn custom_bundle_is_immutable_and_preserves_chain_and_hostname_checks() {
    let first = certificates("synthetic first CA");
    let second = certificates("synthetic second CA");
    let unrelated = certificates("synthetic unrelated CA");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("roots.pem");
    std::fs::write(&path, format!("{}\n{}", first.pem, second.pem)).unwrap();
    let load_path = path.clone();
    let trust = tokio::task::spawn_blocking(move || load(Some(load_path.as_os_str())).unwrap()).await.unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(request(&first, trust.clone(), "localhost").await);
    assert!(request(&second, trust.clone(), "localhost").await);
    assert!(!request(&unrelated, trust.clone(), "localhost").await);
    assert!(!request(&first, trust, "wrong.invalid").await);
    // Unset means no replacement store, not an empty custom store or disabled
    // verification. A private CA remains untrusted by the normal default client.
    assert!(!request(&first, load(None).unwrap(), "localhost").await);
}

#[test]
fn invalid_bundles_fail_closed_without_echoing_path_or_contents() {
    assert!(load(None).unwrap().is_none());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("private-path-canary.pem");
    let check = |result: Result<Option<CertStore>>| {
        let error = match result { Err(error) => error.to_string(), Ok(_) => panic!("invalid trust accepted") };
        assert!(error.contains("NOLI_ANTHROPIC_CA_CERT"));
        assert!(!error.contains("private-path-canary"));
        assert!(!error.contains("private-content-canary"));
    };
    check(load(Some(OsStr::new(""))));
    check(load(Some(path.as_os_str())));
    check(load(Some(dir.path().as_os_str())));
    for input in [b"".as_slice(), b" \r\n\t", b"private-content-canary", b"-----BEGIN CERTIFICATE-----\nprivate-content-canary\n-----END CERTIFICATE-----", b"-----BEGIN CERTIFICATE-----\ntruncated", b"\xff"] {
        std::fs::write(&path, input).unwrap();
        check(load(Some(path.as_os_str())));
    }
    let valid = certificates("synthetic mixed bundle CA").pem;
    for suffix in ["private-content-canary", "-----BEGIN PRIVATE KEY-----\nprivate-content-canary\n-----END PRIVATE KEY-----", "-----BEGIN CERTIFICATE-----\nbad\n-----END CERTIFICATE-----"] {
        std::fs::write(&path, format!("{valid}{suffix}")).unwrap();
        check(load(Some(path.as_os_str())));
    }
}
