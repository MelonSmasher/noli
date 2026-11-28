//! A throwaway CA and `localhost` server certificate for tests that run a
//! local HTTPS provider.
//!
//! The certificates come from rcgen rather than the `openssl` command: macOS
//! 12 ships LibreSSL 2.8.3 as `/usr/bin/openssl`, which has no `-addext`, and
//! Windows has no `openssl` on `PATH`. The CA's name must differ from the
//! server's: with the same name, Windows' verifier takes the server
//! certificate for a self-signed one and rejects it.

use std::path::Path;

/// Writes `ca.pem` (the CA, named `ca_name`) and `cert.pem` and `key.pem`
/// (a server certificate it signed for `localhost` and `127.0.0.1`) into
/// `root`.
pub(crate) fn write_certificates(root: &Path, ca_name: &str) {
    let ca_key = rcgen::KeyPair::generate().expect("fixture CA key");
    let mut ca = rcgen::CertificateParams::new(Vec::<String>::new()).expect("fixture CA parameters");
    ca.distinguished_name.push(rcgen::DnType::CommonName, ca_name);
    ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign, rcgen::KeyUsagePurpose::CrlSign];
    let ca_certificate = ca.self_signed(&ca_key).expect("fixture CA certificate");
    let key = rcgen::KeyPair::generate().expect("fixture server key");
    let mut server = rcgen::CertificateParams::new(vec!["localhost".into(), "127.0.0.1".into()]).expect("fixture server parameters");
    server.distinguished_name.push(rcgen::DnType::CommonName, "localhost");
    server.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
    server.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let certificate = server.signed_by(&key, &rcgen::Issuer::from_params(&ca, &ca_key)).expect("fixture server certificate");
    std::fs::write(root.join("ca.pem"), ca_certificate.pem()).expect("write fixture CA");
    std::fs::write(root.join("cert.pem"), certificate.pem()).expect("write fixture certificate");
    std::fs::write(root.join("key.pem"), key.serialize_pem()).expect("write fixture key");
}
