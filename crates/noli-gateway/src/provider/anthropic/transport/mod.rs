//! Pooled metered API transport with explicit deployment trust and routing.

use crate::provider::{ProviderError, ProxySpec};
use std::{collections::VecDeque, path::PathBuf, time::{Duration,Instant}};
use url::Url;

use wreq::tls::TlsVersion;
pub use wreq::{Client, Error, RequestBuilder, Response};
pub use wreq::tls::trust::{CertStore, Identity};

/// Explicit immutable trust/identity inputs. Changing any of these requires a
/// new client (and hence a different connection/session pool). No insecure mode,
/// ambient proxy, cookie store, redirect, client key log or implicit HTTP retry.
#[derive(Clone, Default)]
pub struct ClientOptions {
    pub trust: Option<CertStore>,
    pub identity: Option<Identity>,
    pub proxy_cert_store: Option<CertStore>,
    pub proxy_identity: Option<Identity>,
    pub direct_unix_socket: Option<PathBuf>,
    /// HTTP directly or HTTPS CONNECT over UDS, distinct from direct TLS UDS.
    pub unix_proxy_socket: Option<PathBuf>,
    /// DNS address replacement only: wreq ignores SocketAddr ports. Use a
    /// declared Unix/CONNECT route when preserving default logical port 443.
    pub resolve: Vec<(String,std::net::SocketAddr)>,
}

/// Build on the configuration owner's blocking executor: root-store parsing and
/// native TLS context construction are blocking, never per-request async work.
pub fn client(proxy: Option<&ProxySpec>) -> Result<Client, ProviderError> {
    client_with_options(proxy, ClientOptions::default())
}

pub fn client_with_options(
    proxy: Option<&ProxySpec>,
    options: ClientOptions,
) -> Result<Client, ProviderError> {
    if options.direct_unix_socket.is_some() && (options.unix_proxy_socket.is_some() || matches!(proxy,Some(ProxySpec::Url(_))))
        || options.unix_proxy_socket.is_some() && matches!(proxy,Some(ProxySpec::Url(_))) {
        return Err(ProviderError::Unsupported("conflicting Anthropic transport routes".into()));
    }
    #[cfg(not(unix))]
    if options.direct_unix_socket.is_some() || options.unix_proxy_socket.is_some() {
        return Err(ProviderError::Unsupported("Anthropic Unix socket on this platform".into()));
    }
    let mut builder = Client::builder()
        .no_proxy()
        .redirect(wreq::redirect::Policy::none())
        .retry(wreq::retry::Policy::never())
        .retry_canceled_requests(false)
        .tls_cert_verification(true)
        .tls_verify_hostname(true)
        .tls_min_version(TlsVersion::TLS_1_2)
        .tls_max_version(TlsVersion::TLS_1_3)
        .connect_timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(2)
        .pool_max_size(16)
        .pool_idle_timeout(Duration::from_secs(60));
    if let Some(ProxySpec::Url(url)) = proxy {
        builder = builder.proxy(wreq::Proxy::all(url.as_str())
            .map_err(|_| ProviderError::Unsupported("account proxy".into()))?);
    }
    if let Some(trust) = options.trust { builder = builder.tls_cert_store(trust); }
    if let Some(identity) = options.identity { builder = builder.tls_identity(identity); }
    if let Some(trust)=options.proxy_cert_store { builder=builder.proxy_tls_cert_store(trust); }
    if let Some(identity)=options.proxy_identity { builder=builder.proxy_tls_identity(identity); }
    if let Some(path)=options.direct_unix_socket { builder=builder.direct_unix_socket(path); }
    #[cfg(unix)]
    if let Some(path)=options.unix_proxy_socket { builder=builder.proxy(wreq::Proxy::unix(path).map_err(error)?); }
    for (domain,address) in options.resolve { builder=builder.resolve(domain,address); }
    builder.build().map_err(|_| ProviderError::Transport("Anthropic HTTP client unavailable".into()))
}

/// Sanitized typed classification. Never format an error/source: URLs may
/// contain credentials or sensitive query strings even on decoding failures.
pub fn error(error: wreq::Error) -> ProviderError {
    if error.is_timeout() {
        return ProviderError::Timeout { phase: crate::canonical::TimeoutPhase::FirstEvent };
    }
    if error.is_decode() { return ProviderError::Decode("Anthropic response decoding failed".into()); }
    let message=if error.is_tls() { "Anthropic TLS connection failed" }
        else if error.is_dns() { "Anthropic DNS resolution failed" }
        else if error.is_proxy_connect() { "Anthropic proxy connection failed" }
        else if error.is_connect() { "Anthropic connection failed" }
        else if error.is_body() { "Anthropic response body I/O failed" }
        else { "Anthropic request I/O failed" };
    ProviderError::Transport(message.into())
}


static ACTIVE: std::sync::LazyLock<std::sync::Arc<tokio::sync::Semaphore>> = std::sync::LazyLock::new(||std::sync::Arc::new(tokio::sync::Semaphore::new(64)));
/// A real global active-request/socket budget, separate from idle pooling. The
/// request owner MUST retain this permit through body consumption/drop, not
/// merely until headers, on messages, count and discovery paths alike.
pub async fn active_lease(cancel:&tokio_util::sync::CancellationToken)->Result<tokio::sync::OwnedSemaphorePermit,ProviderError> {
    tokio::select! { biased; _ = cancel.cancelled()=>Err(ProviderError::Cancelled), lease=ACTIVE.clone().acquire_owned()=>lease.map_err(|_|ProviderError::Transport("Anthropic transport admission unavailable".into())) }
}

/// Retiring a handle never interrupts active request clones. At most eight
/// proxy pools are retained; idle entries expire after ten minutes on access.
#[derive(Default)]
pub struct ProxyClients { clients:VecDeque<(Url,Client,Instant)> }
impl ProxyClients {
    pub fn get(&mut self,url:&Url)->Option<&Client> {
        let index=self.clients.iter().position(|(key,_,used)|key==url && used.elapsed()<Duration::from_secs(600))?;
        let (key,client,_)=self.clients.remove(index)?;
        self.clients.push_back((key,client,Instant::now()));
        self.clients.back().map(|(_,client,_)|client)
    }
    /// Return retired handles to the blocking owner so pool destruction never
    /// runs under the caller's proxy-map mutex.
    pub fn insert(&mut self,url:Url,client:Client)->(Client,Option<Client>) {
        if let Some(existing)=self.get(&url) { return (existing.clone(),Some(client)); }
        let retired=if let Some(index)=self.clients.iter().position(|(key,_,_)|key==&url) {
            self.clients.remove(index).map(|(_,client,_)|client)
        }else if self.clients.len()==8 { self.clients.pop_front().map(|(_,client,_)|client) }else{None};
        self.clients.push_back((url,client.clone(),Instant::now()));
        (client,retired)
    }
}
