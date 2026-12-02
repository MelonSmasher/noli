//! OpenAI-compatible upstreams with conservative Chat Completions defaults.
pub(crate) mod errors;
pub(crate) mod transport;
use crate::accounts::AccountRecord;
use crate::auth::AuthHeader;
use crate::canonical::WireProtocol;
use crate::provider::*;
use crate::quota::{QuotaObservation, QuotaSource, QuotaWindow};
use http::{HeaderMap, HeaderValue};
use serde_json::Value;
use std::collections::BTreeMap;
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use transport::*;
use url::Url;

/// An operator's explicit claim; no capability is inferred from a model id.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompatibleModel {
    pub id: String,
    pub protocol: WireProtocol,
    pub capabilities: ModelCapabilities,
}

/// Machine-authored endpoint profiles, never populated from an upstream response.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompatibleEndpoint {
    pub base_url: Url,
    pub models: Vec<CompatibleModel>,
}
/// Machine-local endpoint configuration. Custom headers come from AccountCtx,
/// never a replicated catalog entry or a caller's request headers.
pub struct OpenAiCompatibleAdapter {
    pub(crate) inner: HttpAdapter,
}
impl OpenAiCompatibleAdapter {
    pub fn new() -> Result<Self, ProviderError> {
        Ok(Self {
            inner: HttpAdapter::new(ProviderFamily::OpenAiCompatible, None)?,
        })
    }
    /// Loads explicit profiles; custom header values still come only from local
    /// AccountCtx settings, not this serializable catalog configuration.
    pub fn from_config(bytes: &[u8]) -> Result<Self, ProviderError> {
        let endpoints: Vec<CompatibleEndpoint> = serde_json::from_slice(bytes)
            .map_err(|_| ProviderError::Decode("compatible model configuration".into()))?;
        let mut adapter = Self::new()?;
        for endpoint in endpoints {
            adapter.set_models(endpoint.base_url, endpoint.models)?;
        }
        Ok(adapter)
    }
    pub fn set_models(
        &mut self,
        base: Url,
        models: Vec<CompatibleModel>,
    ) -> Result<(), ProviderError> {
        endpoint(&base, "models")?;
        for model in &models {
            if model.id.is_empty()
                || model.capabilities.controls.is_none()
                || (model.capabilities.reasoning && model.capabilities.effort_mapping.is_none())
                || !matches!(
                    model.protocol,
                    WireProtocol::OpenAiChat | WireProtocol::OpenAiResponses
                )
            {
                return Err(ProviderError::Unsupported(
                    "compatible model configuration".into(),
                ));
            }
        }
        self.inner
            .configured
            .insert(base.as_str().trim_end_matches('/').into(), models);
        Ok(())
    }
}

/// Baseline contract for an unconfigured OpenAI-compatible model. Context and
/// output limits are unknown; richer modalities/reasoning require a profile.
pub fn default_capabilities() -> ModelCapabilities {
    ModelCapabilities {
        tools: true,
        parallel_tools: true,
        controls: Some(ModelControls {
            max_tokens: true,
            temperature: true,
            top_p: true,
            stop: true,
            service_tier: false,
        }),
        ..Default::default()
    }
}

pub(crate) struct HttpAdapter {
    pub family: ProviderFamily,
    pub transport: Transport,
    api: Option<Url>,
    pub configured: BTreeMap<String, Vec<CompatibleModel>>,
    pub(crate) replay: std::sync::Arc<super::openai::reasoning::ReplayGuard>,
}
impl HttpAdapter {
    pub fn new(
        family: ProviderFamily,
        api: Option<Url>,
    ) -> Result<Self, ProviderError> {
        for base in &api {
            endpoint(base, "models")?;
        }
        Ok(Self {
            family,
            transport: Transport::new()?,
            api,
            configured: BTreeMap::new(),
            replay: Default::default(),
        })
    }
    fn base(
        &self,
        account: &AccountRecord,
        access: &crate::auth::AccessGrant,
    ) -> Result<Url, ProviderError> {
        if account.family != self.family {
            return Err(ProviderError::Unsupported("account family".into()));
        }
        if self.family == ProviderFamily::OpenAiCompatible {
            return match &account.channel {
                Channel::Custom { base_url } => {
                    endpoint(base_url, "models")?;
                    Ok(base_url.clone())
                }
                _ => Err(ProviderError::Unsupported(
                    "compatible base URL required".into(),
                )),
            };
        }
        if !matches!(account.channel, Channel::ApiKey { .. }) {
            return Err(ProviderError::Unsupported("metered API channel required".into()));
        }
        if matches!(&access.header, AuthHeader::Bearer(key) if
            self.family == ProviderFamily::Kimi && key.starts_with("sk-kimi-"))
        {
            return Err(ProviderError::Unsupported("subscription credential is not a metered API key".into()));
        }
        self.api.clone().ok_or_else(|| ProviderError::Unsupported("provider channel".into()))
    }
    pub fn protocol(&self, account: &AccountRecord, model: &str) -> WireProtocol {
        if let Channel::Custom { base_url } = &account.channel
            && let Some(models) = self.configured.get(base_url.as_str().trim_end_matches('/'))
            && let Some(model) = models.iter().find(|entry| entry.id == model)
        {
            return model.protocol;
        }
        if self.family == ProviderFamily::Kimi || self.family == ProviderFamily::OpenAiCompatible {
            WireProtocol::OpenAiChat
        } else {
            WireProtocol::OpenAiResponses
        }
    }
    pub fn capabilities(&self, account: &AccountRecord, model: &str) -> Option<ModelCapabilities> {
        if account.family != self.family
            || (self.family != ProviderFamily::OpenAiCompatible && !matches!(account.channel, Channel::ApiKey { .. }))
        {
            return None;
        }
        match self.family {
            ProviderFamily::Xai => super::xai::capabilities(model),
            ProviderFamily::Kimi => super::kimi::capabilities(model),
            ProviderFamily::OpenAiCompatible => {
                let Channel::Custom { base_url } = &account.channel else {
                    return None;
                };
                Some(
                    self.configured
                        .get(base_url.as_str().trim_end_matches('/'))
                        .and_then(|models| models.iter().find(|entry| entry.id == model))
                        .map_or_else(default_capabilities, |entry| entry.capabilities.clone()),
                )
            }
            _ => None,
        }
    }
    fn headers(
        &self,
        _account: &AccountRecord,
        machine: &HeaderMap,
        access: &crate::auth::AccessGrant,
    ) -> Result<HeaderMap, ProviderError> {
        headers(machine, access)
    }
    pub async fn discover(
        &self,
        account: &AccountCtx,
        cancel: &CancellationToken,
    ) -> Result<Vec<DiscoveredModel>, ProviderError> {
        let base = self.base(&account.record, &account.access)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        let response = guarded(
            cancel,
            deadline,
            self.transport
                .client(account.proxy.as_ref())?
                .get(endpoint(&base, "models")?)
                .headers(self.headers(&account.record, &account.headers, &account.access)?)
                .send(),
        )
        .await?
        .map_err(transport_error)?;
        let value = json_response(response, cancel, deadline, self.classifier()).await?;
        let rows = value["data"].as_array().ok_or_else(wire_error)?;
        if rows.len() > 20_000 {
            return Err(wire_error());
        }
        rows.iter()
            .map(|row| {
                let id = row["id"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 512)
                    .ok_or_else(wire_error)?;
                Ok(DiscoveredModel {
                    id: id.into(),
                    display_name: row["display_name"].as_str().map(str::to_owned),
                    capabilities: self.capabilities(&account.record, id),
                })
            })
            .collect()
    }
    pub async fn send(
        &self,
        ctx: AttemptCtx,
        body: UpstreamBody,
        cancel: CancellationToken,
    ) -> Result<UpstreamResponse, ProviderError> {
        if ctx.operation != UpstreamOperation::Generate {
            return Err(ProviderError::Unsupported("upstream operation".into()));
        }
        let base = self.base(&ctx.account.record, &ctx.access)?;
        let protocol = self.protocol(&ctx.account.record, &ctx.upstream_model);
        let caps = self
            .capabilities(&ctx.account.record, &ctx.upstream_model)
            .ok_or_else(|| {
                ProviderError::Unsupported("explicit model capabilities required".into())
            })?;
        let origin = crate::canonical::ReasoningOrigin {
            family: self.family,
            account: ctx.account.record.id.clone(),
            upstream_model: ctx.upstream_model.clone(),
        };
        let binding = crate::provider::openai::reasoning::ReplayBinding {
            caller: ctx.caller.as_deref().map(crate::provider::openai::reasoning::caller_fingerprint),
            origin: origin.clone(),
        };
        let injected = if self.family == ProviderFamily::Xai {
            super::xai::injected_tools(ctx.native_tools, &body)?
        } else {
            Vec::new()
        };
        let bytes = match body {
            UpstreamBody::Images(_) => {
                return Err(ProviderError::Unsupported("image endpoints".into()));
            }
            UpstreamBody::Passthrough {
                protocol: source,
                bytes,
                ..
            } => {
                let request =
                    crate::protocol::parse_request(source, &bytes, None).map_err(protocol_error)?;
                self.replay.check_request_async(&request, &binding, false).await?;
                if request.stream != ctx.stream {
                    return Err(ProviderError::Unsupported(
                        "inconsistent stream mode".into(),
                    ));
                }
                crate::translate::matrix::check_model(&request, &caps).map_err(protocol_error)?;
                if source == protocol {
                    crate::translate::passthrough(
                        bytes,
                        &PassthroughRewrite {
                            model: Some(ctx.upstream_model.clone()),
                        },
                    )
                    .map_err(protocol_error)?
                } else {
                    crate::translate::matrix::check_pair(&request, source, protocol)
                        .map_err(protocol_error)?;
                    let mut request = request;
                    request.model = ctx.upstream_model.clone();
                    crate::protocol::emit_request(protocol, &request).map_err(protocol_error)?
                }
            }
            UpstreamBody::Canonical(mut request) => {
                self.replay.check_request_async(&request, &binding, false).await?;
                crate::translate::matrix::check_model(&request, &caps).map_err(protocol_error)?;
                request.model = ctx.upstream_model.clone();
                request.stream = ctx.stream;
                crate::protocol::emit_request(protocol, &request).map_err(protocol_error)?
            }
        };
        let bytes = if self.family == ProviderFamily::Kimi {
            super::kimi::thinking(bytes)?
        } else {
            bytes
        };
        let bytes = if injected.is_empty() {
            bytes
        } else {
            super::xai::inject(bytes)?
        };
        let streaming = ctx.stream;
        let mut headers = self.headers(&ctx.account.record, &ctx.account.headers, &ctx.access)?;
        headers.insert(
            "accept",
            HeaderValue::from_static(if streaming {
                "text/event-stream"
            } else {
                "application/json"
            }),
        );
        let path = if protocol == WireProtocol::OpenAiChat {
            "chat/completions"
        } else {
            "responses"
        };
        let response = guarded(
            &cancel,
            ctx.timeouts.first_event_deadline(),
            self.transport
                .client(ctx.proxy.as_ref())?
                .post(endpoint(&base, path)?)
                .headers(headers)
                .body(bytes)
                .send(),
        )
        .await?
        .map_err(transport_error)?;
        let error: fn(&Value) -> crate::canonical::GatewayError = match self.family {
            ProviderFamily::Xai => super::xai::stream_error,
            ProviderFamily::Kimi => super::kimi::stream_error,
            _ => errors::stream,
        };
        let ignore: fn(&Value) -> bool = if self.family == ProviderFamily::Xai {
            super::xai::ignore_event
        } else {
            ignore_none
        };
        decode(
            response,
            cancel,
            ctx.timeouts.body_deadline(),
            self.classifier(),
            DecodeOptions {
                protocol,
                streaming,
                error,
                ignore,
                replay: self.replay.clone(),
                binding,
                progress: ctx.progress,
            },
        )
        .await
    }
    pub fn classifier(&self) -> Classifier {
        match self.family {
            ProviderFamily::Xai => super::xai::classify,
            ProviderFamily::Kimi => super::kimi::classify,
            _ => errors::classify,
        }
    }
}

/// Common provider-family forwarding with family-specific configuration above.
macro_rules! impl_http_adapter {
    ($adapter:ty, $family:ident, $protocol:ident, $prefixes:expr) => {
        impl $adapter {
            /// Authenticate replay across reconnects and gateway restarts using
            /// the gateway's existing hashed provenance store.
            pub fn with_replay_store(mut self, store: std::sync::Arc<crate::ledger::store::GatewayStore>) -> Self {
                self.inner.replay = std::sync::Arc::new(crate::provider::openai::reasoning::ReplayGuard::persistent(store));
                self
            }
        }
        impl std::fmt::Debug for $adapter {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_struct(stringify!($adapter)).finish_non_exhaustive()
            }
        }
        #[async_trait::async_trait]
        impl crate::provider::ProviderAdapter for $adapter {
            fn family(&self) -> crate::provider::ProviderFamily {
                crate::provider::ProviderFamily::$family
            }
            fn native_protocol(
                &self,
                channel: &crate::provider::Channel,
                model: &str,
            ) -> crate::canonical::WireProtocol {
                if let crate::provider::Channel::Custom { base_url } = channel
                    && let Some(models) = self
                        .inner
                        .configured
                        .get(base_url.as_str().trim_end_matches('/'))
                    && let Some(entry) = models.iter().find(|m| m.id == model)
                {
                    return entry.protocol;
                }
                crate::canonical::WireProtocol::$protocol
            }
            fn capabilities(
                &self,
                account: &crate::accounts::AccountRecord,
                model: &str,
            ) -> Option<crate::provider::ModelCapabilities> {
                self.inner.capabilities(account, model)
            }
            fn supports_history_projection(&self, protocol: crate::canonical::WireProtocol) -> bool {
                matches!(protocol, crate::canonical::WireProtocol::OpenAiResponses | crate::canonical::WireProtocol::CodexResponses)
            }
            async fn project_history(
                &self,
                request: &crate::canonical::CanonicalRequest,
                caller: &crate::caller::CallerIdentity,
                target: Option<&crate::canonical::ReasoningOrigin>,
                protocol: crate::canonical::WireProtocol,
                bytes: bytes::Bytes,
            ) -> Result<bytes::Bytes, crate::provider::ProviderError> {
                if !matches!(protocol, crate::canonical::WireProtocol::OpenAiResponses | crate::canonical::WireProtocol::CodexResponses) {
                    return Ok(bytes);
                }
                self.inner.replay.project(request, caller, target, bytes).await
            }
            async fn discover(
                &self,
                account: &crate::provider::AccountCtx,
                cancel: &tokio_util::sync::CancellationToken,
            ) -> Result<Vec<crate::provider::DiscoveredModel>, crate::provider::ProviderError> {
                self.inner.discover(account, cancel).await
            }
            async fn send(
                &self,
                ctx: crate::provider::AttemptCtx,
                body: crate::provider::UpstreamBody,
                cancel: tokio_util::sync::CancellationToken,
            ) -> Result<crate::provider::UpstreamResponse, crate::provider::ProviderError> {
                self.inner.send(ctx, body, cancel).await
            }
            fn classify(
                &self,
                status: u16,
                _: &http::HeaderMap,
                body: &[u8],
            ) -> crate::canonical::ErrorClass {
                (self.inner.classifier())(status, body)
            }
            fn observe_quota(
                &self,
                headers: &http::HeaderMap,
                now_ms: i64,
            ) -> Option<crate::quota::QuotaObservation> {
                crate::provider::openai_compat::observe_quota(headers, now_ms)
            }
            fn key_prefixes(&self) -> &'static [crate::provider::KeyPrefix] {
                $prefixes
            }
        }
    };
}
pub(crate) use impl_http_adapter;
impl_http_adapter!(
    OpenAiCompatibleAdapter,
    OpenAiCompatible,
    OpenAiChat,
    &[KeyPrefix {
        prefix: "sk-or-",
        kind: KeyPrefixKind::ApiKey
    }]
);

pub(crate) fn observe_quota(headers: &HeaderMap, now_ms: i64) -> Option<QuotaObservation> {
    let mut windows = Vec::new();
    for name in ["requests", "tokens"] {
        let number = |prefix: &str| {
            headers
                .get(format!("x-ratelimit-{prefix}-{name}"))
                .and_then(|h| h.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
        };
        if let Some((limit, remaining)) = number("limit")
            .zip(number("remaining"))
            .filter(|(l, r)| *l > 0 && r <= l)
        {
            let used_bp = ((u128::from(limit - remaining) * 10_000) / u128::from(limit)) as u32;
            windows.push(QuotaWindow {
                window: name.into(),
                used_bp: Some(used_bp),
                resets_ms: None,
                limit_window_seconds: None,
            });
        }
    }
    let retry_after_ms = super::openai::errors::retry_after(headers, now_ms);
    (!windows.is_empty() || retry_after_ms.is_some()).then_some(QuotaObservation {
        windows,
        credits: Vec::new(),
        retry_after_ms,
        observed_ms: now_ms,
        source: QuotaSource::Passive,
        unified: None,
    })
}
