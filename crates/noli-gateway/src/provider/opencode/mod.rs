//! OpenCode Zen metered API; subscription-plan Go endpoints are not supported.
//! Model protocol/capabilities are pinned from anomalyco/models.dev, not ID guesses.
use super::openai_compat::{errors, transport::*};
use super::*;
use crate::canonical::{ErrorClass, GatewayError, QuotaScope, ReasoningOrigin};
use crate::quota::QuotaObservation;
use serde::Deserialize;
use serde_json::Value;
use std::sync::{Arc, LazyLock};
use tokio::time::{Duration, Instant};
use url::Url;

#[derive(Deserialize)]
struct Profile {
    protocol: WireProtocol,
    context: u32,
    output: Option<u32>,
    tools: bool,
    image: bool,
    reasoning: bool,
    temperature: bool,
    structured: bool,
}
type Profiles = BTreeMap<String, BTreeMap<String, Profile>>;
static MODELS: LazyLock<Result<Profiles, serde_json::Error>> =
    LazyLock::new(|| serde_json::from_str(include_str!("models.json")));
fn profile(model: &str) -> Option<&'static Profile> {
    MODELS.as_ref().ok()?.get("opencode")?.get(model)
}
pub(crate) fn capabilities(model: &str) -> Option<ModelCapabilities> {
    let p = profile(model)?;
    Some(ModelCapabilities {
        context_window: Some(u64::from(p.context)),
        max_output_tokens: p.output,
        tools: p.tools,
        strict_tools: None,
        parallel_tools: p.tools,
        reasoning: p.reasoning,
        // Reasoning output is known; undocumented effort/budget knobs are not advertised.
        efforts: vec![],
        effort_mapping: Some(Default::default()),
        controls: Some(ModelControls {
            max_tokens: true,
            temperature: p.temperature,
            top_p: p.temperature,
            stop: p.protocol != WireProtocol::OpenAiResponses,
            service_tier: false,
        }),
        image_in: p.image,
        file_in: false,
        audio_in: false,
        image_out: false,
        structured_output: p.structured,
        prompt_cache: matches!(
            p.protocol,
            WireProtocol::AnthropicMessages
                | WireProtocol::OpenAiChat
                | WireProtocol::OpenAiResponses
        ),
        metadata: None,
    })
}
/// Direct metered Zen adapter.
pub struct OpenCodeAdapter {
    base: Url,
    transport: Transport,
    replay: Arc<super::openai::reasoning::ReplayGuard>,
}
impl std::fmt::Debug for OpenCodeAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenCodeAdapter")
            .finish_non_exhaustive()
    }
}
impl OpenCodeAdapter {
    pub fn new() -> Result<Self, ProviderError> {
        Self::with_endpoint(Url::parse("https://opencode.ai/zen/v1/").map_err(|_| wire_error())?)
    }
    pub fn with_endpoint(base: Url) -> Result<Self, ProviderError> {
        endpoint(&base, "models")?;
        MODELS.as_ref().map_err(|_| wire_error())?;
        Ok(Self {
            base,
            transport: Transport::new()?,
            replay: Default::default(),
        })
    }
    pub fn with_replay_store(mut self, store: Arc<crate::ledger::store::GatewayStore>) -> Self {
        self.replay = Arc::new(super::openai::reasoning::ReplayGuard::persistent(store));
        self
    }
}
#[async_trait]
impl ProviderAdapter for OpenCodeAdapter {
    fn family(&self) -> ProviderFamily {
        ProviderFamily::OpenCode
    }
    fn native_protocol(&self, _: &Channel, model: &str) -> WireProtocol {
        profile(model).map_or(WireProtocol::OpenAiChat, |p| p.protocol)
    }
    fn capabilities(&self, account: &AccountRecord, model: &str) -> Option<ModelCapabilities> {
        (account.family == ProviderFamily::OpenCode && matches!(account.channel, Channel::ApiKey { .. }))
            .then(|| capabilities(model))
            .flatten()
    }
    async fn discover(
        &self,
        account: &AccountCtx,
        cancel: &CancellationToken,
    ) -> Result<Vec<DiscoveredModel>, ProviderError> {
        if account.record.family != ProviderFamily::OpenCode || !matches!(account.record.channel, Channel::ApiKey { .. }) {
            return Err(ProviderError::Unsupported("metered OpenCode Zen account required".into()));
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        let response = guarded(
            cancel,
            deadline,
            self.transport
                .client(account.proxy.as_ref())?
                .get(endpoint(&self.base, "models")?)
                .headers(headers(&account.headers, &account.access)?)
                .send(),
        )
        .await?
        .map_err(transport_error)?;
        let value = json_response(response, cancel, deadline, classify).await?;
        let rows = value["data"]
            .as_array()
            .filter(|v| v.len() <= 20_000)
            .ok_or_else(wire_error)?;
        rows.iter()
            .map(|row| {
                let id = row["id"]
                    .as_str()
                    .filter(|id| !id.is_empty() && id.len() <= 512)
                    .ok_or_else(wire_error)?;
                Ok(DiscoveredModel {
                    id: id.into(),
                    display_name: row["name"].as_str().map(str::to_owned),
                    capabilities: capabilities(id),
                })
            })
            .collect()
    }
    fn supports_history_projection(&self, protocol: WireProtocol) -> bool {
        matches!(protocol, WireProtocol::OpenAiResponses | WireProtocol::CodexResponses)
    }
    async fn project_history(
        &self,
        request: &crate::canonical::CanonicalRequest,
        caller: &crate::caller::CallerIdentity,
        target: Option<&ReasoningOrigin>,
        protocol: WireProtocol,
        bytes: Bytes,
    ) -> Result<Bytes, ProviderError> {
        if !matches!(protocol, WireProtocol::OpenAiResponses | WireProtocol::CodexResponses) { return Ok(bytes); }
        self.replay.project(request, caller, target, bytes).await
    }
    async fn send(
        &self,
        ctx: AttemptCtx,
        body: UpstreamBody,
        cancel: CancellationToken,
    ) -> Result<UpstreamResponse, ProviderError> {
        if ctx.operation != UpstreamOperation::Generate
            || ctx.account.record.family != ProviderFamily::OpenCode
            || !matches!(ctx.account.record.channel, Channel::ApiKey { .. })
        {
            return Err(ProviderError::Unsupported("OpenCode operation".into()));
        }
        let protocol = self.native_protocol(&ctx.account.record.channel, &ctx.upstream_model);
        let caps = capabilities(&ctx.upstream_model)
            .ok_or_else(|| ProviderError::Unsupported("OpenCode model capabilities".into()))?;
        let origin = ReasoningOrigin {
            account: ctx.account.record.id.clone(),
            family: ProviderFamily::OpenCode,
            upstream_model: ctx.upstream_model.clone(),
        };
        let binding = crate::provider::openai::reasoning::ReplayBinding {
            caller: ctx.caller.as_deref().map(crate::provider::openai::reasoning::caller_fingerprint),
            origin,
        };
        let body = match body {
            UpstreamBody::Canonical(mut request) => {
                self.replay.check_request_async(&request, &binding, false).await?;
                crate::translate::matrix::check_model(&request, &caps).map_err(protocol_error)?;
                request.model = ctx.upstream_model.clone();
                request.stream = ctx.stream;
                crate::protocol::emit_request(protocol, &request).map_err(protocol_error)?
            }
            UpstreamBody::Passthrough {
                protocol: source,
                bytes,
                ..
            } => {
                let mut request =
                    crate::protocol::parse_request(source, &bytes, Some(&ctx.upstream_model))
                        .map_err(protocol_error)?;
                self.replay.check_request_async(&request, &binding, false).await?;
                crate::translate::matrix::check_model(&request, &caps).map_err(protocol_error)?;
                if request.stream != ctx.stream {
                    return Err(ProviderError::Unsupported(
                        "inconsistent stream mode".into(),
                    ));
                }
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
                    request.model = ctx.upstream_model.clone();
                    crate::protocol::emit_request(protocol, &request).map_err(protocol_error)?
                }
            }
            _ => {
                return Err(ProviderError::Unsupported(
                    "OpenCode image generation".into(),
                ));
            }
        };
        let mut headers = headers(&ctx.account.headers, &ctx.access)?;
        if protocol == WireProtocol::AnthropicMessages {
            headers.insert(
                "anthropic-version",
                http::HeaderValue::from_static("2023-06-01"),
            );
            if let crate::auth::AuthHeader::Bearer(key) = &ctx.access.header {
                let (_, value) = crate::auth::keycheck::api_key_header(
                    ProviderFamily::Anthropic,
                    key.to_string(),
                )
                .to_header()
                .map_err(|_| wire_error())?
                .ok_or_else(wire_error)?;
                headers.insert("x-api-key", value);
            }
        }
        if protocol == WireProtocol::GeminiGenerate
            && let crate::auth::AuthHeader::Bearer(key) = &ctx.access.header
        {
            let (_, value) =
                crate::auth::keycheck::api_key_header(ProviderFamily::Gemini, key.to_string())
                    .to_header()
                    .map_err(|_| wire_error())?
                    .ok_or_else(wire_error)?;
            headers.insert("x-goog-api-key", value);
        }
        if let Some(session) = ctx.extra_headers.get("x-noli-session") {
            headers.insert("x-session-id", session.clone());
        }
        let path = match protocol {
            WireProtocol::OpenAiChat => "chat/completions".to_owned(),
            WireProtocol::OpenAiResponses => "responses".to_owned(),
            WireProtocol::AnthropicMessages => "messages".to_owned(),
            WireProtocol::GeminiGenerate => format!(
                "models/{}:{}",
                ctx.upstream_model,
                if ctx.stream {
                    "streamGenerateContent?alt=sse"
                } else {
                    "generateContent"
                }
            ),
            _ => return Err(wire_error()),
        };
        let mut url = endpoint(&self.base, path.split('?').next().ok_or_else(wire_error)?)?;
        if protocol == WireProtocol::GeminiGenerate && ctx.stream {
            url.set_query(Some("alt=sse"));
        }
        let response = guarded(
            &cancel,
            ctx.timeouts.first_event_deadline(),
            self.transport
                .client(ctx.proxy.as_ref())?
                .post(url)
                .headers(headers)
                .body(body)
                .send(),
        )
        .await?
        .map_err(transport_error)?;
        decode(
            response,
            cancel,
            ctx.timeouts.body_deadline(),
            classify,
            DecodeOptions {
                protocol,
                streaming: ctx.stream,
                error: stream_error,
                ignore: |_| false,
                replay: self.replay.clone(),
                binding,
                progress: ctx.progress,
            },
        )
        .await
    }
    fn classify(&self, status: u16, _: &HeaderMap, body: &[u8]) -> ErrorClass {
        classify(status, body)
    }
    fn observe_quota(&self, headers: &HeaderMap, at: i64) -> Option<QuotaObservation> {
        super::openai_compat::observe_quota(headers, at)
    }
    fn key_prefixes(&self) -> &'static [KeyPrefix] {
        &[KeyPrefix {
            prefix: "sk-",
            kind: KeyPrefixKind::Ambiguous,
        }]
    }
}
pub(crate) fn classify(status: u16, body: &[u8]) -> ErrorClass {
    let value = serde_json::from_slice::<Value>(body).unwrap_or(Value::Null);
    let kind = value
        .pointer("/error/type")
        .and_then(Value::as_str)
        .unwrap_or("");
    match kind {
        "CreditsError"
        | "MonthlyLimitError"
        | "UserLimitError" => ErrorClass::QuotaExhausted {
            scope: QuotaScope::Credential,
            resets_ms: None,
        },
        "FreeUsageLimitError" => ErrorClass::QuotaExhausted {
            scope: QuotaScope::Model,
            resets_ms: None,
        },
        "RateLimitError" => ErrorClass::RateLimited,
        "AuthError" => ErrorClass::AuthRevoked,
        "EntitlementError" | "RegionError" | "DataPolicyError" => ErrorClass::Forbidden,
        "ModelError" => ErrorClass::NotFound,
        _ => errors::classify(status, body),
    }
}
fn stream_error(value: &Value) -> GatewayError {
    errors::stream_with(value, classify)
}
