//! Prefix detection and bounded metered API-key validation through model lists.
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use futures::StreamExt;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::AuthHeader;
use crate::provider::{DiscoveredModel, ProviderFamily, WorkspaceId};

/// Prefix-only detection never sends a credential to an unknown provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detection {
    /// Unambiguous API key prefix.
    Provider(ProviderFamily),
    /// A subscription token must go through sign-in instead.
    UseSignIn(ProviderFamily),
    /// Shared prefix; check documented candidates in order, stopping on ambiguity.
    OpenAiOrKimi,
    /// OpenRouter has a known compatible endpoint.
    OpenRouter,
    /// Require a provider choice before transmitting the key.
    Unknown,
}

/// Detects the most-specific prefix first, including subscription tokens.
pub fn detect(secret: &str) -> Detection {
    if secret.starts_with("sk-ant-oat") {
        Detection::UseSignIn(ProviderFamily::Anthropic)
    } else if secret.starts_with("sk-ant-api") {
        Detection::Provider(ProviderFamily::Anthropic)
    } else if secret.starts_with("sk-proj-") || secret.starts_with("sk-svcacct-") {
        Detection::Provider(ProviderFamily::OpenAi)
    } else if secret.starts_with("sk-or-") {
        Detection::OpenRouter
    } else if secret.starts_with("AIza") {
        Detection::Provider(ProviderFamily::Gemini)
    } else if secret.starts_with("xai-") {
        Detection::Provider(ProviderFamily::Xai)
    } else if secret.starts_with("sk-kimi-") || secret.starts_with("devin-session-token$") || secret.starts_with("dca:") {
        Detection::Unknown
    } else if secret.starts_with("sk-") {
        Detection::OpenAiOrKimi
    } else {
        Detection::Unknown
    }
}

/// How the provider choice was established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectionSource {
    /// From an unambiguous prefix.
    FromKey,
    /// From live probes of a shared prefix.
    Checked,
    /// Explicitly selected by the user.
    AsGiven,
}

/// Safe validation result. Upstream error bodies are never returned.
#[derive(Debug, Clone)]
pub enum KeyOutcome {
    /// Authentication succeeded and these models were discovered.
    Works(Vec<DiscoveredModel>),
    /// Invalid key, permission, malformed URL or unsupported endpoint.
    Rejected,
    /// Anthropic refused the key for a documented, actionable reason.
    Refused(Refusal),
    /// An unauthenticated custom endpoint returned 401 or 403.
    NeedsKey,
    /// Transport, rate limit, server error or malformed model list.
    CouldNotReach,
    /// A choice is necessary before any network operation.
    NeedsProvider,
    /// Subscription credentials cannot be pasted as API keys.
    UseSignIn,
    /// Request was cancelled before completion.
    Cancelled,
}

/// Closed classification of Anthropic's error record; its text never escapes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// `authentication_error`: an unknown, disabled or expired key.
    Authentication,
    /// `permission_error`: the key's role cannot use the Claude API there.
    Permission,
    /// An organization-scoped key sent without `anthropic-workspace-id`.
    WorkspaceRequired,
    /// `anthropic-workspace-id` is not a valid workspace ID.
    WorkspaceInvalid,
    /// The workspace does not exist or is outside the key's reach.
    WorkspaceUnavailable,
    /// No credit or a spend limit was reached.
    Billing,
}

/// Complete key validation without the key itself.
#[derive(Debug, Clone)]
pub struct KeyReport {
    /// Identified provider.
    pub provider: Option<ProviderFamily>,
    /// Selection mechanism.
    pub detected: DetectionSource,
    /// Validated custom root, if one is needed to use this account.
    pub base_url: Option<Url>,
    /// Model-list outcome.
    pub result: KeyOutcome,
}

/// An HTTP client shared by transient key checks and account creation.
#[derive(Clone)]
pub struct KeyChecker {
    client: reqwest::Client,
    /// Metered Anthropic API transport, including deployment trust and routing.
    anthropic: std::sync::Arc<dyn AnthropicTransportCell>,
    endpoints: BTreeMap<ProviderFamily, Url>,
}

impl std::fmt::Debug for KeyChecker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyChecker").finish_non_exhaustive()
    }
}

/// Erase the TLS implementation's deep type graph at the server boundary.
trait AnthropicTransportCell: Send + Sync {
    fn cell(&self) -> &tokio::sync::OnceCell<crate::provider::anthropic::transport::Client>;
    /// The deployment's Anthropic transport configuration, never ambient env.
    fn options(&self) -> &crate::provider::anthropic::transport::ClientOptions;
}
struct AnthropicTransport {
    options: crate::provider::anthropic::transport::ClientOptions,
    client: tokio::sync::OnceCell<crate::provider::anthropic::transport::Client>,
}
impl AnthropicTransportCell for AnthropicTransport {
    fn cell(&self) -> &tokio::sync::OnceCell<crate::provider::anthropic::transport::Client> { &self.client }
    fn options(&self) -> &crate::provider::anthropic::transport::ClientOptions { &self.options }
}
fn anthropic_transport(options: crate::provider::anthropic::transport::ClientOptions) -> std::sync::Arc<dyn AnthropicTransportCell> {
    std::sync::Arc::new(AnthropicTransport { options, client: tokio::sync::OnceCell::new() })
}

impl KeyChecker {
    /// A redirect-free client: credentials never follow an upstream redirect.
    pub fn new() -> Result<Self, reqwest::Error> {
        Ok(Self {
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(20))
                .build()?,
            anthropic: anthropic_transport(Default::default()),
            endpoints: BTreeMap::new(),
        })
    }

    /// Overrides trusted model-list roots (for embedded deployments/tests).
    pub fn with_endpoints(mut self, endpoints: BTreeMap<ProviderFamily, Url>) -> Self {
        self.endpoints = endpoints;
        self
    }

    /// Anthropic key checks use exactly the adapter's transport options:
    /// trust store, client identity, Unix/proxy routes and resolver
    /// overrides. Connections stay in a key-check-only partition.
    pub fn with_anthropic_transport(mut self, options: crate::provider::anthropic::transport::ClientOptions) -> Self {
        self.anthropic = anthropic_transport(options);
        self
    }

    /// Validates using an authenticated model-list read, never paid inference.
    /// A workspace applies only to Anthropic's default API endpoint.
    pub async fn check(
        &self,
        secret: &str,
        provider: Option<ProviderFamily>,
        base_url: Option<&str>,
        workspace: Option<&WorkspaceId>,
        cancel: &CancellationToken,
    ) -> KeyReport {
        self.check_with(secret, provider, base_url, workspace, cancel).await
    }

    /// Interactive previews use the same non-inference validation as creation.
    pub async fn preview(
        &self,
        secret: &str,
        provider: Option<ProviderFamily>,
        base_url: Option<&str>,
        workspace: Option<&WorkspaceId>,
        cancel: &CancellationToken,
    ) -> KeyReport {
        self.check_with(secret, provider, base_url, workspace, cancel).await
    }

    async fn check_with(
        &self,
        secret: &str,
        provider: Option<ProviderFamily>,
        base_url: Option<&str>,
        workspace: Option<&WorkspaceId>,
        cancel: &CancellationToken,
    ) -> KeyReport {
        let detection = detect(secret);
        let mut report = KeyReport {
            provider,
            detected: if provider.is_some() {
                DetectionSource::AsGiven
            } else {
                DetectionSource::FromKey
            },
            base_url: None,
            result: KeyOutcome::Rejected,
        };
        if provider.is_some_and(|family| !metered_provider(family))
            || secret.starts_with("sk-kimi-") || secret.starts_with("devin-session-token$") || secret.starts_with("dca:") {
            return report;
        }
        if let Detection::UseSignIn(family) = detection {
            report.provider = Some(family);
            report.result = KeyOutcome::UseSignIn;
            return report;
        }
        if (secret.is_empty()
            && !(base_url.is_some()
                && provider.is_none_or(|family| family == ProviderFamily::OpenAiCompatible)))
            || secret.len() > 16 * 1024
            || secret
                .bytes()
                .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        {
            return report;
        }
        if let Some(raw) = base_url {
            let Some(url) = validated_base_url(raw) else {
                return report;
            };
            report.base_url = Some(url);
        }
        // Never send a workspace to another provider or a custom endpoint.
        let anthropic = provider.map_or(detection == Detection::Provider(ProviderFamily::Anthropic), |family| family == ProviderFamily::Anthropic);
        if workspace.is_some() && (report.base_url.is_some() || !anthropic) {
            return report;
        }
        let candidates = if let Some(family) = provider {
            vec![family]
        } else if report.base_url.is_some() {
            // An explicit endpoint is the sole extra input for an arbitrary key.
            vec![ProviderFamily::OpenAiCompatible]
        } else {
            match detection {
                Detection::Provider(family) => vec![family],
                Detection::OpenRouter => {
                    if report.base_url.is_none() {
                        report.base_url = Url::parse("https://openrouter.ai/api/v1/").ok();
                    }
                    vec![ProviderFamily::OpenAiCompatible]
                }
                Detection::OpenAiOrKimi if report.base_url.is_none() => {
                    report.detected = DetectionSource::Checked;
                    vec![
                        ProviderFamily::OpenAi,
                        ProviderFamily::Kimi,
                    ]
                }
                _ => {
                    report.result = KeyOutcome::NeedsProvider;
                    return report;
                }
            }
        };
        for family in candidates {
            report.provider = Some(family);
            let base = report
                .base_url
                .as_ref()
                .or_else(|| self.endpoints.get(&family))
                .cloned()
                .or_else(|| default_base(family).and_then(|s| Url::parse(s).ok()));
            let Some(base) = base else {
                report.result = KeyOutcome::NeedsProvider;
                return report;
            };
            report.result = self.models(secret, family, base, workspace, cancel).await;
            // Only an explicit authentication rejection permits sending an ambiguous
            // key to the next documented candidate; offline is not evidence.
            if !matches!(report.result, KeyOutcome::Rejected) {
                break;
            }
        }
        report
    }


    fn models<'a>(
        &'a self,
        secret: &'a str,
        family: ProviderFamily,
        url: Url,
        workspace: Option<&'a WorkspaceId>,
        cancel: &'a CancellationToken,
    ) -> futures::future::BoxFuture<'a, KeyOutcome> {
        Box::pin(self.models_inner(secret, family, url, workspace, cancel))
    }

    async fn models_inner(
        &self,
        secret: &str,
        family: ProviderFamily,
        mut url: Url,
        workspace: Option<&WorkspaceId>,
        cancel: &CancellationToken,
    ) -> KeyOutcome {
        let mut models = Vec::new();
        let mut cursors = BTreeSet::new();
        let header = api_key_header(family, secret.to_owned());
        let Ok(header) = header.to_header() else {
            return KeyOutcome::Rejected;
        };
        let path = format!("{}/models", url.path().trim_end_matches('/'));
        url.set_path(&path);
        for _ in 0..100 {
            let bytes = match self.model_response(secret, family, &url, header.as_ref(), workspace, cancel).await {
                Ok(bytes) => bytes,
                Err(outcome) => return outcome,
            };
            let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
                return KeyOutcome::CouldNotReach;
            };
            let field = if family == ProviderFamily::Gemini {
                "models"
            } else {
                "data"
            };
            let Some(rows) = value.get(field).and_then(Value::as_array) else {
                return KeyOutcome::CouldNotReach;
            };
            for row in rows {
                let id = row
                    .get(if family == ProviderFamily::Gemini {
                        "name"
                    } else {
                        "id"
                    })
                    .and_then(Value::as_str);
                let Some(id) = id.filter(|id| !id.is_empty() && id.len() <= 512) else {
                    return KeyOutcome::CouldNotReach;
                };
                let display_name = row
                    .get("display_name")
                    .or_else(|| row.get("displayName"))
                    .and_then(Value::as_str)
                    .filter(|name| name.len() <= 512)
                    .map(str::to_owned);
                models.push(DiscoveredModel {
                    id: if family == ProviderFamily::Gemini {
                        id.trim_start_matches("models/")
                    } else {
                        id
                    }
                    .to_owned(),
                    display_name,
                    capabilities: None,
                });
                if models.len() > 20_000 {
                    return KeyOutcome::CouldNotReach;
                }
            }
            let cursor = if family == ProviderFamily::Gemini {
                value
                    .get("nextPageToken")
                    .and_then(Value::as_str)
                    .map(|s| ("pageToken", s))
            } else if family == ProviderFamily::Anthropic && value.get("has_more").and_then(Value::as_bool) == Some(true) {
                match value.get("last_id").and_then(Value::as_str) {
                    Some(cursor) if !cursor.is_empty() => Some(("after_id", cursor)),
                    _ => return KeyOutcome::CouldNotReach,
                }
            } else {
                None
            };
            let Some((parameter, cursor)) = cursor.filter(|(_, c)| !c.is_empty()) else {
                return KeyOutcome::Works(models);
            };
            if cursor.len() > 4096 || !cursors.insert(cursor.to_owned()) {
                return KeyOutcome::CouldNotReach;
            }
            url.set_query(None);
            url.query_pairs_mut().append_pair(parameter, cursor);
        }
        KeyOutcome::CouldNotReach
    }

    async fn model_response(
        &self,
        secret: &str,
        family: ProviderFamily,
        url: &Url,
        header: Option<&(http::HeaderName, http::HeaderValue)>,
        workspace: Option<&WorkspaceId>,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, KeyOutcome> {
        if family == ProviderFamily::Anthropic {
            let client = self.anthropic.cell().get_or_try_init(|| async {
                let options = self.anthropic.options().clone();
                tokio::task::spawn_blocking(move || crate::provider::anthropic::transport::client_with_options(None, options))
                    .await.map_err(|_| KeyOutcome::CouldNotReach)?.map_err(|_| KeyOutcome::CouldNotReach)
            }).await?;
            let Some((name, value)) = header else { return Err(KeyOutcome::Rejected) };
            let mut request = client.get(url.as_str()).header(name.clone(), value.clone()).header("anthropic-version", "2023-06-01");
            if let Some(workspace) = workspace {
                request = request.header("anthropic-workspace-id", workspace.as_str());
            }
            let response = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(KeyOutcome::Cancelled),
                response = request.send() => response.map_err(|_| KeyOutcome::CouldNotReach)?,
            };
            let status = response.status().as_u16();
            if let Some(outcome) = status_outcome(status) {
                let refusal = match status {
                    401 => Some(Refusal::Authentication),
                    400 | 402 | 403 | 404 | 429 => match model_bytes(response.bytes_stream(), MAX_ERROR, cancel).await {
                        Err(KeyOutcome::Cancelled) => return Err(KeyOutcome::Cancelled),
                        body => body.ok().and_then(|body| anthropic_refusal(status, &body)),
                    },
                    _ => None,
                };
                return Err(refusal.map_or(outcome, KeyOutcome::Refused));
            }
            return model_bytes(response.bytes_stream(), MAX_LIST, cancel).await;
        }
        let mut request = self.client.get(url.clone());
        if let Some((name, value)) = header { request = request.header(name.clone(), value.clone()); }
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(KeyOutcome::Cancelled),
            response = request.send() => response.map_err(|_| KeyOutcome::CouldNotReach)?,
        };
        if secret.is_empty() && family == ProviderFamily::OpenAiCompatible && matches!(response.status().as_u16(), 401 | 403) {
            return Err(KeyOutcome::NeedsKey);
        }
        if let Some(outcome) = status_outcome(response.status().as_u16()) { return Err(outcome); }
        model_bytes(response.bytes_stream(), MAX_LIST, cancel).await
    }
}

const MAX_LIST: usize = 4 * 1024 * 1024;
/// Anthropic error records are small; a larger body is not one.
const MAX_ERROR: usize = 64 * 1024;

fn status_outcome(status: u16) -> Option<KeyOutcome> {
    if matches!(status, 400 | 401 | 403) { return Some(KeyOutcome::Rejected); }
    (!(200..300).contains(&status)).then_some(KeyOutcome::CouldNotReach)
}

/// Maps Anthropic's documented error records for workspaces and billing
/// (platform.claude.com/docs/en/manage-claude/api-keys#select-a-workspace,
/// platform.claude.com/docs/en/api/errors#error-codes). Throttling stays unreachable.
fn anthropic_refusal(status: u16, body: &[u8]) -> Option<Refusal> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let error = value.get("error")?;
    let kind = error.get("type").and_then(Value::as_str)?;
    let message = error.get("message").and_then(Value::as_str).unwrap_or_default();
    if error.pointer("/details/error_code").and_then(Value::as_str) == Some("enforced_spend_limit_reached") {
        return Some(Refusal::Billing);
    }
    match (status, kind) {
        (_, "billing_error") => Some(Refusal::Billing),
        (403, "permission_error") => Some(Refusal::Permission),
        (404, "not_found_error") if message.starts_with("Workspace ") => Some(Refusal::WorkspaceUnavailable),
        (400, "invalid_request_error") if message.contains("must be a valid workspace ID") => Some(Refusal::WorkspaceInvalid),
        (400, "invalid_request_error") if message.contains("anthropic-workspace-id") => Some(Refusal::WorkspaceRequired),
        (400, "invalid_request_error") if ["credit balance", "usage limits", "spend limit"].iter().any(|text| message.contains(text)) => Some(Refusal::Billing),
        _ => None,
    }
}

async fn model_bytes<E>(stream: impl futures::Stream<Item = Result<bytes::Bytes, E>>, limit: usize, cancel: &CancellationToken) -> Result<Vec<u8>, KeyOutcome> {
    futures::pin_mut!(stream);
    let mut bytes = Vec::new();
    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(KeyOutcome::Cancelled),
            next = stream.next() => next,
        };
        match next {
            Some(Ok(chunk)) if bytes.len().saturating_add(chunk.len()) <= limit => bytes.extend_from_slice(&chunk),
            Some(_) => return Err(KeyOutcome::CouldNotReach),
            None => return Ok(bytes),
        }
    }
}

/// Historical family enum values remain decodable, but cannot create accounts.
pub fn metered_provider(family: ProviderFamily) -> bool {
    matches!(family, ProviderFamily::Anthropic | ProviderFamily::OpenAi | ProviderFamily::Gemini
        | ProviderFamily::Xai | ProviderFamily::Kimi | ProviderFamily::OpenCode | ProviderFamily::OpenAiCompatible)
}

/// Never accepts userinfo, query credentials, fragments or non-HTTP transports.
pub fn validated_base_url(raw: &str) -> Option<Url> {
    let mut url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    if url.path().is_empty() || url.path() == "/" {
        url.set_path("/v1/");
    }
    Some(url)
}

fn default_base(family: ProviderFamily) -> Option<&'static str> {
    match family {
        ProviderFamily::Anthropic => Some("https://api.anthropic.com/v1/"),
        ProviderFamily::OpenAi => Some("https://api.openai.com/v1/"),
        ProviderFamily::Gemini => Some("https://generativelanguage.googleapis.com/v1beta/"),
        ProviderFamily::Xai => Some("https://api.x.ai/v1/"),
        ProviderFamily::Kimi => Some("https://api.moonshot.ai/v1/"),
        ProviderFamily::OpenCode => Some("https://opencode.ai/zen/v1/"),
        ProviderFamily::OpenCodeGo | ProviderFamily::Cursor | ProviderFamily::Meta
        | ProviderFamily::Devin | ProviderFamily::OpenAiCompatible => None,
    }
}

/// Header semantics shared with refreshed account access.
pub fn api_key_header(family: ProviderFamily, secret: String) -> AuthHeader {
    match family {
        ProviderFamily::OpenAiCompatible if secret.is_empty() => AuthHeader::None,
        ProviderFamily::Anthropic => AuthHeader::Header {
            name: http::HeaderName::from_static("x-api-key"),
            value: secret.into(),
        },
        ProviderFamily::Gemini => AuthHeader::Header {
            name: http::HeaderName::from_static("x-goog-api-key"),
            value: secret.into(),
        },
        _ => AuthHeader::Bearer(secret.into()),
    }
}
