//! Metered Anthropic Messages API. Subscription inference belongs to native clients.
//! Signed thinking stays exact; unsigned thinking is omitted, never exposed as text.
pub(crate) mod cache;
pub mod errors;
mod messages;
pub mod models;
pub(crate) mod replay;
pub mod quota;
pub mod thinking;
pub mod transport;

use crate::accounts::AccountRecord;
use crate::canonical::{ErrorClass, WireProtocol};
use crate::provider::{
    AccountCtx, AttemptCtx, Channel, DiscoveredModel, KeyPrefix, KeyPrefixKind, ModelCapabilities,
    ProviderAdapter, ProviderError, ProviderFamily, UpstreamBody, UpstreamResponse,
};
use crate::quota::QuotaObservation;
use async_trait::async_trait;
use http::HeaderMap;
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;
use url::Url;

/// One pooled transport per effective account proxy, without ambient proxies or
/// redirects that could disclose credentials to a different origin.
pub struct AnthropicAdapter {
    base: Url,
    direct: transport::Client,
    proxies: std::sync::Arc<Mutex<transport::ProxyClients>>,
    transport_options: transport::ClientOptions,
    replay: std::sync::Arc<crate::provider::openai::reasoning::ReplayGuard>,
}
impl std::fmt::Debug for AnthropicAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnthropicAdapter").finish_non_exhaustive()
    }
}
impl AnthropicAdapter {
    /// First-party Anthropic production endpoints.
    pub fn new() -> Result<Self, ProviderError> {
        Self::with_base_url(
            Url::parse("https://api.anthropic.com/").map_err(|_| errors::invalid())?,
        )
    }
    /// Trusted endpoint override for loopback tests and explicitly configured
    /// deployments. Never sourced from an inference request or its headers.
    pub fn with_base_url(base: Url) -> Result<Self, ProviderError> {
        Self::with_transport_options(base, transport::ClientOptions::default())
    }

    /// Immutable deployment trust/mTLS configuration. Construct on the owning
    /// blocking executor; never accept these options from request headers.
    pub fn with_transport_options(
        mut base: Url,
        transport_options: transport::ClientOptions,
    ) -> Result<Self, ProviderError> {
        let loopback = base
            .host_str()
            .is_some_and(|host| matches!(host, "127.0.0.1" | "[::1]" | "localhost"));
        let unix_endpoint = transport_options.direct_unix_socket.is_some() || transport_options.unix_proxy_socket.is_some();
        if (base.scheme() != "https" && !(base.scheme() == "http" && (loopback || unix_endpoint)))
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(ProviderError::Unsupported("Anthropic endpoint".into()));
        }
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        Ok(Self {
            base,
            direct: transport::client_with_options(None, transport_options.clone())?,
            proxies: std::sync::Arc::new(Mutex::new(transport::ProxyClients::default())),
            transport_options,
            replay: std::sync::Arc::new(Default::default()),
        })
    }


    pub fn with_replay_store(mut self, store: std::sync::Arc<crate::ledger::store::GatewayStore>) -> Self {
        self.replay = std::sync::Arc::new(crate::provider::openai::reasoning::ReplayGuard::persistent(store));
        self
    }
}
#[async_trait]
impl ProviderAdapter for AnthropicAdapter {
    fn family(&self) -> ProviderFamily {
        ProviderFamily::Anthropic
    }
    fn native_protocol(&self, _: &Channel, _: &str) -> WireProtocol {
        WireProtocol::AnthropicMessages
    }
    fn supports_history_projection(&self, protocol: WireProtocol) -> bool {
        protocol == WireProtocol::AnthropicMessages
    }
    fn replay_guard(&self) -> Option<std::sync::Arc<crate::provider::openai::reasoning::ReplayGuard>> { Some(self.replay.clone()) }
    async fn project_history(
        &self,
        request: &crate::canonical::CanonicalRequest,
        caller: &crate::caller::CallerIdentity,
        target: Option<&crate::canonical::ReasoningOrigin>,
        protocol: WireProtocol,
        bytes: bytes::Bytes,
    ) -> Result<bytes::Bytes, ProviderError> {
        replay::project(&self.replay, request, caller, target, protocol, bytes).await
    }
    fn capabilities(&self, account: &AccountRecord, model: &str) -> Option<ModelCapabilities> {
        if account.family != ProviderFamily::Anthropic || !matches!(account.channel, Channel::ApiKey { .. })
        {
            return None;
        }
        thinking::capabilities(model)
    }
    /// Metered API model profiles are available without a network request.
    async fn discover(
        &self,
        account: &AccountCtx,
        _cancel: &CancellationToken,
    ) -> Result<Vec<DiscoveredModel>, ProviderError> {
        self.builtin_models(&account.record).map(|models| models.to_vec())
            .ok_or_else(|| ProviderError::Unsupported("Anthropic API-key account required".into()))
    }
    fn builtin_models(&self, account: &AccountRecord) -> Option<std::sync::Arc<[DiscoveredModel]>> {
        (account.family == ProviderFamily::Anthropic && matches!(account.channel, Channel::ApiKey { .. }))
            .then(|| models::current().listed())
    }
    async fn send(
        &self,
        ctx: AttemptCtx,
        body: UpstreamBody,
        cancel: CancellationToken,
    ) -> Result<UpstreamResponse, ProviderError> {
        self.messages(ctx, body, cancel).await
    }
    fn classify(&self, status: u16, headers: &HeaderMap, body: &[u8]) -> ErrorClass {
        errors::classify(status, headers, body)
    }
    fn observe_quota(&self, headers: &HeaderMap, now_ms: i64) -> Option<QuotaObservation> {
        quota::observe(headers, now_ms)
    }
    fn key_prefixes(&self) -> &'static [KeyPrefix] {
        &[
            KeyPrefix {
                prefix: "sk-ant-api",
                kind: KeyPrefixKind::ApiKey,
            },
        ]
    }
}
