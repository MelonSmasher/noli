//! Explicit Anthropic transport inputs, read once by the blocking startup owner.
use crate::runtime::{Failure, Result};
use noli_gateway::provider::anthropic::transport::{CertStore, ClientOptions, Identity};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use zeroize::Zeroizing;

pub(crate) fn from_env() -> Result<ClientOptions> {
    load_options(&|name| std::env::var_os(name))
}

fn transport_invalid() -> Failure {
    Failure::input("gateway.anthropic_transport", "Invalid Anthropic transport configuration; check certificate/key pairs, PEM contents, passwords and socket routes.")
}

fn load_options(get: &impl Fn(&str) -> Option<OsString>) -> Result<ClientOptions> {
    let direct_unix_socket = socket_path(get("NOLI_ANTHROPIC_UNIX_SOCKET"))?;
    let unix_proxy_socket = socket_path(get("NOLI_ANTHROPIC_PROXY_UNIX_SOCKET"))?;
    if direct_unix_socket.is_some() && unix_proxy_socket.is_some() {
        return Err(transport_invalid());
    }
    #[cfg(not(unix))]
    if direct_unix_socket.is_some() || unix_proxy_socket.is_some() {
        return Err(transport_invalid());
    }
    Ok(ClientOptions {
        trust: load(get("NOLI_ANTHROPIC_CA_CERT").as_deref())?,
        identity: load_identity(get, "NOLI_ANTHROPIC_CLIENT_CERT", "NOLI_ANTHROPIC_CLIENT_KEY", "NOLI_ANTHROPIC_CLIENT_KEY_PASSPHRASE")?,
        proxy_cert_store: load(get("NOLI_ANTHROPIC_PROXY_CA_CERT").as_deref()).map_err(|_| transport_invalid())?,
        proxy_identity: load_identity(get, "NOLI_ANTHROPIC_PROXY_CLIENT_CERT", "NOLI_ANTHROPIC_PROXY_CLIENT_KEY", "NOLI_ANTHROPIC_PROXY_CLIENT_KEY_PASSPHRASE")?,
        direct_unix_socket,
        unix_proxy_socket,
        ..Default::default()
    })
}

fn socket_path(path: Option<OsString>) -> Result<Option<PathBuf>> {
    path.map(|path| if path.is_empty() { Err(transport_invalid()) } else { Ok(PathBuf::from(path)) }).transpose()
}

fn load_identity(get: &impl Fn(&str) -> Option<OsString>, cert_name: &str, key_name: &str, password_name: &str) -> Result<Option<Identity>> {
    let cert = get(cert_name);
    let key = get(key_name);
    let password = get(password_name).map(|value| Zeroizing::new(value.into_encoded_bytes()));
    match (cert, key) {
        (None, None) if password.is_none() => Ok(None),
        (Some(cert), Some(key)) if !cert.is_empty() && !key.is_empty() => {
            let cert = noli_platform::fs::read(PathBuf::from(cert)).map_err(|_| transport_invalid())?;
            let key = Zeroizing::new(noli_platform::fs::read(PathBuf::from(key)).map_err(|_| transport_invalid())?);
            Identity::from_pem(&cert, &key, password.as_deref().map_or(b"", |password| password.as_slice()))
                .map(Some).map_err(|_| transport_invalid())
        }
        _ => Err(transport_invalid()),
    }
}

fn invalid(message: &'static str) -> Failure {
    Failure::input("gateway.anthropic_ca_cert", message)
}

fn load(path: Option<&OsStr>) -> Result<Option<CertStore>> {
    let Some(path) = path else { return Ok(None); };
    if path.is_empty() {
        return Err(invalid("NOLI_ANTHROPIC_CA_CERT is empty; set it to a readable PEM certificate bundle or unset it to use default roots."));
    }
    let pem = noli_platform::fs::read(std::path::Path::new(path)).map_err(|_| invalid(
        "NOLI_ANTHROPIC_CA_CERT could not be read; check the configured file and its permissions, or unset it to use default roots.",
    ))?;
    let mut remaining = std::str::from_utf8(&pem).map_err(|_| malformed())?.trim();
    if remaining.is_empty() {
        return Err(invalid("NOLI_ANTHROPIC_CA_CERT contains no certificates; supply a nonempty PEM certificate bundle."));
    }
    // The stack convenience parser can accept an empty stack or skip unrelated
    // PEM blocks. Require every configured block to be a certificate and add
    // each one through the strict single-certificate builder instead.
    let mut store = CertStore::builder();
    while !remaining.is_empty() {
        let body = remaining.strip_prefix("-----BEGIN CERTIFICATE-----").ok_or_else(malformed)?;
        let (_, tail) = body.split_once("-----END CERTIFICATE-----").ok_or_else(malformed)?;
        let certificate = &remaining[..remaining.len() - tail.len()];
        store = store.add_pem_cert(certificate.as_bytes());
        remaining = tail.trim_start();
    }
    store.build().map(Some).map_err(|_| malformed())
}

fn malformed() -> Failure {
    invalid("NOLI_ANTHROPIC_CA_CERT is not a valid PEM certificate bundle; supply only complete CERTIFICATE blocks separated by whitespace.")
}

#[cfg(test)]
mod tests;
