//! Direct metered Gemini Developer/AI Studio keys and Vertex.
mod api_key;
pub mod errors;
pub mod generate;
mod interactions;
mod quota;
mod replay;
mod stream;
mod transport;
pub mod vertex;

use crate::accounts::AccountRecord;
use crate::auth::CredentialVault;
use crate::canonical::{ErrorClass, WireProtocol};
use crate::ids::AccountId;
use crate::provider::{
    AccountCtx, AttemptCtx, Channel, DiscoveredModel, KeyPrefix, KeyPrefixKind, ModelCapabilities,
    ProviderAdapter, ProviderError, ProviderFamily, ProxySpec, UpstreamBody, UpstreamResponse,
};
use crate::quota::QuotaObservation;
use async_trait::async_trait;
use futures::StreamExt;
use http::HeaderMap;
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use url::Url;

/// Trusted configuration, never sourced from credential JSON or client headers.
#[derive(Clone)]
pub struct GeminiEndpoints {
    pub api: Url,
    pub vertex: Option<Url>,
}
impl std::fmt::Debug for GeminiEndpoints {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeminiEndpoints").finish_non_exhaustive()
    }
}
impl GeminiEndpoints {
    pub fn production() -> Result<Self, ProviderError> {
        let parse = |s| Url::parse(s).map_err(|_| errors::decode());
        Ok(Self {
            api: parse("https://generativelanguage.googleapis.com/")?,
            vertex: None,
        })
    }
}

/// Per-account model availability is authoritative after discovery. Connection
/// pools are isolated by account and effective proxy.
type ChannelModels = HashMap<AccountId, (Channel, BTreeMap<String, DiscoveredModel>)>;
pub struct GeminiAdapter {
    endpoints: GeminiEndpoints,
    vault: Arc<dyn CredentialVault>,
    clients: Mutex<HashMap<(AccountId, Option<ProxySpec>), reqwest::Client>>,
    models: Mutex<ChannelModels>,
    replay: Arc<super::openai::reasoning::ReplayGuard>,
}
impl std::fmt::Debug for GeminiAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeminiAdapter").finish_non_exhaustive()
    }
}
impl GeminiAdapter {
    pub fn new(vault: Arc<dyn CredentialVault>) -> Result<Self, ProviderError> {
        Self::with_endpoints(vault, GeminiEndpoints::production()?)
    }
    pub fn with_endpoints(
        vault: Arc<dyn CredentialVault>,
        endpoints: GeminiEndpoints,
    ) -> Result<Self, ProviderError> {
        for url in std::iter::once(&endpoints.api).chain(endpoints.vertex.as_ref()) {
            transport::validate_url(url)?;
        }
        Ok(Self {
            endpoints,
            vault,
            clients: Mutex::new(HashMap::new()),
            models: Mutex::new(HashMap::new()),
            replay: Arc::new(super::openai::reasoning::ReplayGuard::default()),
        })
    }
    pub fn with_replay_store(mut self, store: Arc<crate::ledger::store::GatewayStore>) -> Self {
        self.replay = Arc::new(super::openai::reasoning::ReplayGuard::persistent(store));
        self
    }
    fn client(
        &self,
        account: &AccountId,
        proxy: Option<&ProxySpec>,
    ) -> Result<reqwest::Client, ProviderError> {
        let key = (account.clone(), proxy.cloned());
        let mut clients = self.clients.lock();
        if let Some(client) = clients.get(&key) {
            return Ok(client.clone());
        }
        let client = transport::client(proxy)?;
        if clients.len() >= 64 {
            clients.clear();
        }
        clients.insert(key, client.clone());
        Ok(client)
    }
    fn channel(channel: &Channel) -> bool {
        matches!(channel, Channel::ApiKey { .. } | Channel::Vertex { .. })
    }
}
#[async_trait]
impl ProviderAdapter for GeminiAdapter {
    fn family(&self) -> ProviderFamily {
        ProviderFamily::Gemini
    }
    fn native_protocol(&self, _: &Channel, _: &str) -> WireProtocol {
        WireProtocol::GeminiGenerate
    }
    fn capabilities(&self, account: &AccountRecord, model: &str) -> Option<ModelCapabilities> {
        if account.family != ProviderFamily::Gemini || !Self::channel(&account.channel) {
            return None;
        }
        if let Some((channel, models)) = self.models.lock().get(&account.id)
            && channel == &account.channel
        {
            return models.get(model).and_then(|m| m.capabilities.clone());
        }
        generate::capabilities(model)
    }
    async fn discover(
        &self,
        account: &AccountCtx,
        cancel: &CancellationToken,
    ) -> Result<Vec<DiscoveredModel>, ProviderError> {
        if account.record.family != ProviderFamily::Gemini
            || !Self::channel(&account.record.channel)
        {
            return Err(errors::unavailable());
        }
        let client = self.client(&account.record.id, account.proxy.as_ref())?;
        let headers = transport::headers(&account.headers, &HeaderMap::new(), &account.access)?;
        let deadline = Instant::now() + Duration::from_secs(60);
        let models = match &account.record.channel {
            Channel::ApiKey { .. } => {
                let mut url = self.endpoints.api.clone();
                url.set_path(&format!(
                    "{}/v1beta/models",
                    url.path().trim_end_matches('/')
                ));
                api_key::discover(&client, url, headers, cancel, deadline, false).await?
            }
            Channel::Vertex { location } => {
                let project = vertex::account_project(self.vault.as_ref(), &account.record).await?;
                api_key::discover(
                    &client,
                    vertex::endpoint(
                        self.endpoints.vertex.as_ref(),
                        location,
                        &project,
                        None,
                        false,
                    )?,
                    headers,
                    cancel,
                    deadline,
                    true,
                )
                .await?
            }
            _ => return Err(errors::unavailable()),
        };
        self.models.lock().insert(
            account.record.id.clone(),
            (
                account.record.channel.clone(),
                models.iter().map(|m| (m.id.clone(), m.clone())).collect(),
            ),
        );
        Ok(models)
    }
    fn supports_history_projection(&self, protocol: WireProtocol) -> bool {
        matches!(protocol, WireProtocol::GeminiGenerate | WireProtocol::GeminiInteractions)
    }
    async fn project_history(
        &self, request: &crate::canonical::CanonicalRequest,
        caller: &crate::caller::CallerIdentity,
        target: Option<&crate::canonical::ReasoningOrigin>,
        protocol: WireProtocol, bytes: bytes::Bytes,
    ) -> Result<bytes::Bytes, ProviderError> {
        replay::project(&self.replay, request, caller, target, protocol, bytes).await
    }
    async fn send(
        &self,
        ctx: AttemptCtx,
        body: UpstreamBody,
        cancel: CancellationToken,
    ) -> Result<UpstreamResponse, ProviderError> {
        let image_request = if let UpstreamBody::Images(request) = &body {
            Some(request.clone())
        } else {
            None
        };
        let image_operation = match ctx.operation {
            crate::provider::UpstreamOperation::Generate => None,
            crate::provider::UpstreamOperation::ImageGenerations => {
                Some(crate::images::ImageOperation::Generations)
            }
            crate::provider::UpstreamOperation::ImageEdits => {
                Some(crate::images::ImageOperation::Edits)
            }
            _ => {
                return Err(ProviderError::Unsupported(
                    "Gemini upstream operation".into(),
                ));
            }
        };
        if image_operation != image_request.as_ref().map(|request| request.operation) {
            return Err(ProviderError::Unsupported(
                "Gemini image operation mismatch".into(),
            ));
        }
        if ctx.account.record.family != ProviderFamily::Gemini
            || !Self::channel(&ctx.account.record.channel)
        {
            return Err(errors::unavailable());
        }
        if let Some((channel, models)) = self.models.lock().get(&ctx.account.record.id)
            && channel == &ctx.account.record.channel
            && !models.contains_key(&ctx.upstream_model)
        {
            return Err(errors::unavailable());
        }
        let body = if let Some(request) = &image_request {
            let caps = self
                .capabilities(&ctx.account.record, &ctx.upstream_model)
                .ok_or_else(errors::unavailable)?;
            crate::images::check_provider(
                request.surface(),
                &ctx.account.record,
                &caps,
                &ctx.upstream_model,
            )
            .map_err(errors::translation)?;
            UpstreamBody::Passthrough {
                protocol: WireProtocol::GeminiGenerate,
                bytes: request
                    .gemini(&ctx.upstream_model)
                    .map_err(errors::translation)?,
                rewrite: crate::provider::PassthroughRewrite::default(),
            }
        } else {
            body
        };
        let origin = crate::canonical::ReasoningOrigin {
            family: ProviderFamily::Gemini,
            account: ctx.account.record.id.clone(),
            upstream_model: ctx.upstream_model.clone(),
        };
        let native = matches!(&body, UpstreamBody::Passthrough { .. });
        // Provenance is authenticated by project_history before routing/projection.
        let prepared = generate::prepare(
            &ctx.upstream_model,
            ctx.stream && image_request.is_none(),
            self.capabilities(&ctx.account.record, &ctx.upstream_model),
            body,
        )?;
        let client = self.client(&ctx.account.record.id, ctx.proxy.as_ref())?;
        let headers =
            transport::headers(&ctx.account.headers, &ctx.extra_headers, &ctx.access)?;
        let bytes = prepared.bytes;
        let url = if prepared.protocol == WireProtocol::GeminiInteractions {
            if !matches!(ctx.account.record.channel, Channel::ApiKey { .. }) {
                return Err(ProviderError::Unsupported(
                    "Interactions on this Gemini channel".into(),
                ));
            }
            let mut url = self.endpoints.api.clone();
            url.set_path(&format!(
                "{}/v1beta/interactions",
                url.path().trim_end_matches('/')
            ));
            url
        } else {
            match &ctx.account.record.channel {
                Channel::ApiKey { .. } => {
                    api_key::endpoint(&self.endpoints.api, &ctx.upstream_model, prepared.stream)?
                }
                Channel::Vertex { location } => {
                    let project =
                        vertex::account_project(self.vault.as_ref(), &ctx.account.record).await?;
                    vertex::endpoint(
                        self.endpoints.vertex.as_ref(),
                        location,
                        &project,
                        Some(&ctx.upstream_model),
                        prepared.stream,
                    )?
                }
                _ => return Err(errors::unavailable()),
            }
        };
        let response = transport::guarded(
            &cancel,
            ctx.timeouts.first_event_deadline(),
            client.post(url).headers(headers).body(bytes).send(),
        )
        .await?
        .map_err(errors::transport)?;
        let mut response = stream::response(
            response,
            prepared.protocol,
            prepared.stream,
            native,
            cancel,
            ctx.timeouts.body_deadline(),
        )
        .await?;
        let replay = self.replay.clone();
        let caller = ctx.caller.clone();
        response.body = response.body.then(move |chunk| {
            let replay = replay.clone();
            let caller = caller.clone();
            let origin = origin.clone();
            async move {
                let mut chunk = chunk?;
                replay::observe(&replay, caller.as_deref(), &origin, &chunk.raw, &mut chunk.events).await?;
                Ok(chunk)
            }
        }).boxed();
        if let Some(request) = image_request {
            response = crate::images::gemini_response(response, request);
        }
        Ok(response)
    }
    fn classify(&self, status: u16, headers: &HeaderMap, body: &[u8]) -> ErrorClass {
        errors::classify(status, headers, body)
    }
    fn observe_quota(&self, headers: &HeaderMap, now_ms: i64) -> Option<QuotaObservation> {
        quota::observe(headers, now_ms)
    }
    fn key_prefixes(&self) -> &'static [KeyPrefix] {
        &[KeyPrefix {
            prefix: "AIza",
            kind: KeyPrefixKind::ApiKey,
        }]
    }
}
