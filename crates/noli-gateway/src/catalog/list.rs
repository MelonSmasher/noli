//! Caller-scoped OpenAI listing and the managed OMP provider projection.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::caller::TokenScope;
use crate::canonical::{Effort, GatewayError, WireProtocol};
use crate::provider::{ModelCapabilities, ModelControls, ModelMetadata};
use crate::translate::effort::EffortEncoding;

use super::CatalogError;
use super::resolve::{Catalog, ResolvedModel, allowed, family_id, validate_capabilities};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelsList {
    pub object: String,
    pub data: Vec<ModelObject>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelObject {
    pub id: String,
    pub object: String,
    pub created: i64,
    pub owned_by: String,
}

/// Human-readable local discovery metadata, including disabled sources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogModel {
    pub id: String,
    pub name: String,
    pub family: crate::provider::ProviderFamily,
    pub capabilities: ModelCapabilities,
    /// Raw support from all discovered sources, including disabled candidates.
    pub supported_efforts: Vec<Effort>,
    pub accounts: u32,
    pub stale: bool,
    /// At least one source is enabled by the requested account/model policy.
    pub enabled: bool,
    /// At least one enabled local source can serve this selector.
    pub available: bool,
    pub sources: Vec<CatalogSource>,
    pub unavailable_reason: Option<String>,
    /// Native protocol of an available model; `None` when accounts disagree.
    pub protocol: Option<WireProtocol>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogSource {
    pub account_id: crate::ids::AccountId,
    pub provider: String,
    pub label: String,
    pub enabled: bool,
    pub available: bool,
    pub unavailable_reason: Option<String>,
    pub channel: String,
    pub upstream_model: String,
    pub capabilities: ModelCapabilities,
}

/// Bridge input for #74a. The binding supplies baseUrl and the caller credential.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CatalogProjection {
    pub providers: BTreeMap<String, ProviderProjection>,
    /// Models lacking required metadata or a native OMP transport stay visible
    /// in catalog.list; they are explicitly not offered to managed OMP.
    pub unavailable: BTreeMap<String, ProjectionUnavailable>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderProjection {
    pub api: String,
    pub protocol: WireProtocol,
    pub models: Vec<ProviderModelConfig>,
    /// Non-OMP metadata used by the bridge to expose supported controls only.
    pub capabilities: BTreeMap<String, ModelCapabilities>,
    /// Selectable concrete levels, separate from native reasoning/Auto metadata.
    #[serde(default)]
    pub allowed_efforts: BTreeMap<String, Vec<Effort>>,
    /// Exact native Model fields omitted by the pinned registration parser.
    /// The managed bridge applies these to the existing model; never re-registers auth.
    #[serde(default)]
    pub native_metadata: BTreeMap<String, NativeModelMetadata>,
    /// CC 2.1.309 `Wce` default output limit for managed native Claude
    /// models. Only the managed OMP provider file uses it as `maxTokens`;
    /// every other projection consumer keeps the model ceiling.
    #[serde(default)]
    pub managed_max_tokens: BTreeMap<String, u32>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectionUnavailable {
    #[serde(rename = "Not available yet")]
    NotAvailableYet,
    #[serde(rename = "Not available yet: model limits are unavailable")]
    UnknownLimits,
    #[serde(rename = "Not available yet: this connection is unsupported")]
    UnsupportedProtocol,
    #[serde(rename = "Not available yet: thinking options are unavailable")]
    UnknownEffortEncoding,
    #[serde(rename = "Not available yet: capability metadata is invalid")]
    InvalidCapabilities,
    #[serde(rename = "Not available yet: request controls are unavailable")]
    UnknownControls,
}

/// Registration fields consumed by the managed OMP SDK (`imageCountBudget` since 18.10.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelConfig {
    pub id: String,
    pub name: String,
    pub reasoning: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compat: Option<NativeModelCompat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
    pub input: Vec<String>,
    /// OMP estimates are deliberately disabled: the gateway ledger owns money.
    pub cost: ModelCost,
    pub context_window: u64,
    pub max_tokens: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefer_websockets: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omit_max_output_tokens: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tools: Option<bool>,
    /// Images one request may carry. OMP drops the oldest images past it, which
    /// rewrites history; unset on a provider its rules don't name, it uses 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_count_budget: Option<u32>,
}
/// Sparse managed SDK compatibility, derived only from enforced capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeModelCompat {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_endpoint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_unsigned_thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inject_claude_code_instruction: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_anthropic_header_overrides: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_strict_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_sampling_params: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_steering: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_long_cache_retention: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_mid_conversation_system: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_mid_conversation_tool_changes: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_per_message_effort: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_strict_tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_eager_tool_input_streaming: Option<bool>,
}

/// Runtime native fields supported by Model, but dropped by registerProvider.
/// This is a projection carrier, not a second discovery metadata convention.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeModelMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tiers: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefer_websockets: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_responses_lite: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omit_max_output_tokens: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_authoritative: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_status: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThinkingConfig {
    pub mode: String,
    pub efforts: Vec<Effort>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub effort_map: BTreeMap<Effort, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub effort_budgets: BTreeMap<Effort, u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_level: Option<Effort>,
    /// `false` stops the SDK emitting `thinking.display`; the gateway owns it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_display: Option<bool>,
}
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCost {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// Native premium tier boundary; rates stay zero because the ledger owns money.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_context: Option<LongContextCost>,
}
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LongContextCost {
    pub input_threshold: u64,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Catalog {
    /// `/v1/models`: exact requested selectors only, never an upstream-name
    /// scope bypass through an alias. Token verification remains the listener's job.
    pub fn list(&self, scope: &TokenScope, now_ms: i64) -> Result<ModelsList, GatewayError> {
        if scope.expires_ms <= now_ms {
            return Err(GatewayError::Unauthorized);
        }
        let data = self
            .models
            .iter()
            .filter(|(id, _)| allowed(scope, id))
            .map(|(id, entries)| ModelObject {
                id: id.clone(),
                object: "model".into(),
                created: entries
                    .iter()
                    .map(|m| m.created_ms / 1000)
                    .min()
                    .unwrap_or(0),
                owned_by: family_id(entries[0].family).into(),
            })
            .collect();
        Ok(ModelsList {
            object: "list".into(),
            data,
        })
    }

    /// Settings retain every discovered source, while serving metadata is
    /// conservative across only the enabled candidates that can execute.
    pub fn models(&self) -> Vec<CatalogModel> {
        let mut groups: BTreeMap<&str, Vec<&ResolvedModel>> = BTreeMap::new();
        for (id, entries) in self.models.iter().chain(&self.unavailable) {
            groups.entry(id).or_default().extend(entries);
        }
        groups
            .into_iter()
            .map(|(id, mut entries)| {
                entries.sort_unstable_by(|a, b| a.account.cmp(&b.account));
                let serving = self.models.get(id);
                let first = serving.map_or(entries[0], |models| &models[0]);
                let capabilities = serving.map_or_else(
                    || common_capabilities(entries.iter().copied()),
                    |models| common_capabilities(models.iter()),
                );
                CatalogModel {
                    id: id.into(),
                    name: first.name.clone(),
                    family: first.family,
                    capabilities,
                    supported_efforts: Effort::ALL.into_iter()
                        .filter(|effort| entries.iter().any(|entry| entry.capabilities.efforts.contains(effort)))
                        .collect(),
                    accounts: entries.len().try_into().unwrap_or(u32::MAX),
                    stale: entries.iter().any(|entry| entry.stale),
                    enabled: entries.iter().any(|entry| entry.enabled),
                    available: serving.is_some(),
                    sources: entries.iter().map(|entry| CatalogSource {
                        account_id: entry.account.clone(),
                        provider: family_id(entry.family).into(),
                        label: entry.account_label.clone(),
                        enabled: entry.enabled,
                        available: serving.is_some_and(|models| models.iter().any(|candidate| candidate.account == entry.account)),
                        unavailable_reason: entry.unavailable_reason.clone(),
                        channel: channel_label(&entry.channel).into(),
                        upstream_model: entry.upstream_model.clone(),
                        capabilities: entry.capabilities.clone(),
                    }).collect(),
                    unavailable_reason: serving.is_none().then(|| {
                        entries.iter().filter(|entry| entry.enabled)
                            .find_map(|entry| entry.unavailable_reason.clone())
                    }).flatten(),
                    protocol: serving.and_then(|models| {
                        models.iter().all(|entry| entry.protocol == first.protocol)
                            .then_some(first.protocol)
                    }),
                }
            })
            .collect()
    }

    pub fn projection(
        &self,
        scope: &TokenScope,
        now_ms: i64,
    ) -> Result<CatalogProjection, CatalogError> {
        if scope.expires_ms <= now_ms {
            return Err(CatalogError::Gateway(GatewayError::Unauthorized));
        }
        let mut projection = CatalogProjection::default();
        for (id, entries) in &self.unavailable {
            if !allowed(scope, id) || self.models.contains_key(id) {
                continue;
            }
            for entry in entries.iter().filter(|entry| entry.enabled) {
                let key = protocol_binding(entry.protocol)
                    .map_or_else(|| id.clone(), |(provider, _)| format!("{provider}/{id}"));
                let reason = if validate_capabilities(&entry.capabilities).is_err() {
                    ProjectionUnavailable::InvalidCapabilities
                } else if entry.capabilities.controls.is_none() {
                    ProjectionUnavailable::UnknownControls
                } else if entry.capabilities.reasoning && entry.capabilities.effort_mapping.is_none() {
                    ProjectionUnavailable::UnknownEffortEncoding
                } else {
                    ProjectionUnavailable::NotAvailableYet
                };
                projection.unavailable.insert(key, reason);
            }
        }
        for (id, entries) in &self.models {
            if !allowed(scope, id) {
                continue;
            }
            let mut groups: BTreeMap<&str, Vec<&ResolvedModel>> = BTreeMap::new();
            for entry in entries {
                if let Some((provider, _)) = protocol_binding(entry.protocol) {
                    groups.entry(provider).or_default().push(entry);
                } else {
                    projection
                        .unavailable
                        .insert(id.clone(), ProjectionUnavailable::UnsupportedProtocol);
                }
            }
            // One upstream identity gets one OMP row, even when local accounts
            // use different transports. Prefer the largest protocol group;
            // stable provider order breaks ties. Execution retains all candidates.
            let mut groups: Vec<_> = groups.into_iter().collect();
            groups.sort_by(|(left, a), (right, b)| b.len().cmp(&a.len()).then(left.cmp(right)));
            let mut failed_keys = Vec::new();
            for (provider, entries) in groups {
                let first = entries[0];
                let transport = common_capabilities(entries.iter().copied());
                // Sources may each declare levels the others lack (`none`, a
                // budget range). Thinking is unsafe only when sources disagree on
                // whether it is mapped, or share no identically encoded level.
                let mapped = entries.iter().filter(|entry| entry.capabilities.effort_mapping.is_some()).count();
                let thinks = |efforts: &[Effort]| efforts.iter().any(|effort| *effort != Effort::None);
                let incompatible = (mapped != 0 && mapped != entries.len())
                    || (mapped != 0 && !thinks(&transport.efforts)
                        && entries.iter().any(|entry| thinks(&entry.capabilities.efforts)));
                // A projected request can route to any candidate, even one in
                // another protocol group. Never opt compatible endpoints into
                // native Claude extensions based on an alias or one account.
                let cache_controls = self.models[id].iter().try_fold(
                    crate::provider::anthropic::cache::ConversationControls::ALL,
                    |shared, entry| {
                        if entry.family != crate::provider::ProviderFamily::Anthropic
                            || entry.protocol != WireProtocol::AnthropicMessages
                            || !matches!(entry.channel, crate::provider::Channel::ApiKey { .. } | crate::provider::Channel::Subscription)
                        {
                            return None;
                        }
                        Some(shared.shared(crate::provider::anthropic::cache::conversation_controls(&entry.upstream_model)))
                    },
                );
                project(
                    &mut projection,
                    provider,
                    id,
                    &first.name,
                    first.protocol,
                    projection_capabilities(transport, common_capabilities(self.models[id].iter())),
                    incompatible,
                    entries.iter().all(|entry| {
                        entry.family == crate::provider::ProviderFamily::OpenAiCompatible
                    }),
                    first.protocol == WireProtocol::AnthropicMessages && entries.iter().any(|entry| {
                        entry.family == crate::provider::ProviderFamily::Anthropic
                    }),
                    cache_controls,
                );
                let key = format!("{provider}/{id}");
                if projection.providers.get(provider).is_some_and(|group| group.capabilities.contains_key(id)) {
                    if let Some(group) = projection.providers.get_mut(provider) {
                        let efforts = group.capabilities[id].efforts.iter().copied()
                            .filter(|effort| self.models[id].iter().all(|candidate| {
                                candidate.capabilities.efforts.contains(effort)
                                    && !candidate.rule.disabled_efforts.contains(effort)
                                    && candidate.capabilities.effort_mapping.as_ref()
                                        .and_then(|mapping| mapping.levels.get(effort))
                                        == first.capabilities.effort_mapping.as_ref()
                                            .and_then(|mapping| mapping.levels.get(effort))
                            }))
                            .collect();
                        group.allowed_efforts.insert(id.clone(), efforts);
                        // OMP's tier contract for registered providers: `contextWindow`
                        // is the standard-pricing window and `maxContextWindow` the full
                        // one. OMP's own Extended Context setting chooses between them,
                        // as it does for built-in tiered models.
                        if let Some(threshold) = self.context_pricing(id).and_then(|pricing| pricing.above_tokens)
                            && let Some(model) = group.models.iter_mut().find(|model| model.id == *id)
                        {
                            model.cost.long_context = Some(LongContextCost { input_threshold: threshold, ..LongContextCost::default() });
                            if model.context_window > threshold {
                                let full = model.max_context_window.unwrap_or(0).max(model.context_window);
                                model.context_window = threshold;
                                model.max_context_window = Some(full);
                                if let Some(native) = group.native_metadata.get_mut(id) {
                                    native.max_context_window = Some(full);
                                }
                            }
                        }
                    }
                    projection.unavailable.remove(id);
                    for key in failed_keys {
                        projection.unavailable.remove(&key);
                    }
                    break;
                }
                failed_keys.push(key);
            }
        }
        Ok(projection)
    }
}

/// OMP's own image budgets behind a non-official base URL (its `anthropic.kdl`
/// and `openai*.kdl` rules; the Anthropic API itself takes 100 on 200k-window
/// models, 600 otherwise). A provider OMP's rules don't name keeps 5 images, then
/// replaces the oldest with a placeholder: that rewrite drops the prompt cache and
/// invalidates every later prefix-bound Claude thinking block.
fn image_count_budget(protocol: WireProtocol) -> Option<u32> {
    match protocol {
        WireProtocol::AnthropicMessages => Some(90),
        WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => Some(200),
        _ => None,
    }
}

/// Projects one selector under its protocol's provider, or records why not.
#[allow(clippy::too_many_arguments)]
fn project(
    projection: &mut CatalogProjection,
    provider: &str,
    id: &str,
    name: &str,
    protocol: WireProtocol,
    mut caps: ModelCapabilities,
    incompatible: bool,
    custom: bool,
    signing_anthropic: bool,
    cache_controls: Option<crate::provider::anthropic::cache::ConversationControls>,
) {
    let Some((_, api)) = protocol_binding(protocol) else {
        return;
    };
    let key = format!("{provider}/{id}");
    let needs_mapping = matches!(
        protocol,
        WireProtocol::AnthropicMessages | WireProtocol::GeminiGenerate
    ) && !caps.efforts.is_empty()
        && caps.effort_mapping.is_none();
    if incompatible || needs_mapping {
        projection
            .unavailable
            .insert(key, ProjectionUnavailable::UnknownEffortEncoding);
        return;
    }
    // These SDK session sizing defaults are not reported provider limits. A
    // Codex transport without max_tokens has no output ceiling control; OMP
    // may still size its session without fabricating capability metadata.
    let sizing_only = protocol == WireProtocol::CodexResponses && caps.tools
        && caps.controls.is_some_and(|controls| !controls.max_tokens);
    let limits = if custom || sizing_only {
        Some((
            caps.context_window.unwrap_or(128_000),
            caps.max_output_tokens
                .unwrap_or_else(|| caps.context_window.unwrap_or(16_384).min(16_384) as u32),
        ))
    } else {
        caps.context_window.zip(caps.max_output_tokens)
    };
    let Some((context_window, max_tokens)) = limits else {
        projection
            .unavailable
            .insert(key, ProjectionUnavailable::UnknownLimits);
        return;
    };
    // Managed native Claude: the SDK default output limit is CC's `Wce`
    // default, not the model's ceiling (stock OMP sends `maxTokens` verbatim).
    // Recorded separately: only the managed OMP provider file applies it.
    let managed_max_tokens = cache_controls.map(|controls| controls.default_max_tokens.min(max_tokens));
    // OMP 18.8.2 uses session thinkingBudgets for Anthropic and reserves 4000
    // visible output tokens. Even its minimum 1024 budget cannot fit below
    // this ceiling; do not offer a model the SDK would silently run without thinking.
    if protocol == WireProtocol::AnthropicMessages
        && caps.effort_mapping.as_ref().is_some_and(|mapping| {
            mapping
                .levels
                .values()
                .any(|encoding| matches!(encoding, EffortEncoding::Budget(_)))
        })
        && max_tokens < 1024 + 4000
    {
        projection
            .unavailable
            .insert(key, ProjectionUnavailable::NotAvailableYet);
        return;
    }
    bound_projected_budgets(&mut caps, max_tokens);
    let model = ProviderModelConfig {
        id: id.to_owned(),
        name: name.to_owned(),
        // Budget-only models have no selectable SDK effort; native reasoning
        // remains in the side capabilities.
        reasoning: caps.reasoning && !caps.efforts.is_empty(),
        thinking: thinking(protocol, &caps).map(|mut config| {
            // Noli owns `thinking.display` for managed Claude (gateway S6).
            if cache_controls.is_some() { config.supports_display = Some(false); }
            config
        }),
        compat: native_compat(protocol, &caps, signing_anthropic, cache_controls),
        headers: None,
        input: if caps.image_in {
            vec!["text".into(), "image".into()]
        } else {
            vec!["text".into()]
        },
        cost: ModelCost::default(),
        context_window,
        max_tokens,
        max_context_window: caps.metadata.as_ref().and_then(|metadata| metadata.max_context_window),
        prefer_websockets: caps.metadata.as_ref().and_then(|metadata| metadata.prefer_websockets),
        omit_max_output_tokens: caps.controls.map(|controls| !controls.max_tokens),
        supports_tools: Some(caps.tools),
        image_count_budget: if caps.image_in { image_count_budget(protocol) } else { None },
    };
    let group = projection
        .providers
        .entry(provider.into())
        .or_insert_with(|| ProviderProjection {
            api: api.into(),
            protocol,
            models: Vec::new(),
            capabilities: BTreeMap::new(),
            allowed_efforts: BTreeMap::new(),
            native_metadata: BTreeMap::new(),
            managed_max_tokens: BTreeMap::new(),
        });
    group.capabilities.insert(id.to_owned(), caps);
    group.native_metadata.insert(id.to_owned(), native_metadata(&group.capabilities[id]));
    if let Some(limit) = managed_max_tokens { group.managed_max_tokens.insert(id.to_owned(), limit); }
    projection.unavailable.remove(&key);
    group.models.push(model);
}

/// Stable provider per native protocol, not per account. The Codex subscription
/// selector stays stable while the official client receives stock Responses input.
pub fn protocol_binding(protocol: WireProtocol) -> Option<(&'static str, &'static str)> {
    match protocol {
        WireProtocol::OpenAiChat => Some(("noli-openai-chat", "openai-completions")),
        WireProtocol::OpenAiResponses => Some(("noli-openai-responses", "openai-responses")),
        WireProtocol::AnthropicMessages => Some(("noli-anthropic", "anthropic-messages")),
        WireProtocol::GeminiGenerate => Some(("noli-gemini", "google-generative-ai")),
        WireProtocol::CodexResponses => Some(("noli-codex", "openai-responses")),
        WireProtocol::GeminiInteractions => None,
    }
}

/// The catalog model id a managed OMP selector (`{provider}/{id}`, provider
/// from [`protocol_binding`]) puts in its requests.
pub fn projected_model(selector: &str) -> Option<&str> {
    let (provider, id) = selector.split_once('/')?;
    [WireProtocol::OpenAiChat, WireProtocol::OpenAiResponses, WireProtocol::AnthropicMessages,
        WireProtocol::GeminiGenerate, WireProtocol::CodexResponses]
        .into_iter()
        .any(|protocol| protocol_binding(protocol).is_some_and(|(name, _)| name == provider))
        .then_some(id)
}

fn common_capabilities<'a>(
    mut entries: impl Iterator<Item = &'a ResolvedModel>,
) -> ModelCapabilities {
    let Some(first) = entries.next() else {
        return ModelCapabilities::default();
    };
    let mut caps = first.capabilities.clone();
    for model in entries {
        let other = &model.capabilities;
        caps.context_window = caps
            .context_window
            .zip(other.context_window)
            .map(|(a, b)| a.min(b));
        caps.max_output_tokens = caps
            .max_output_tokens
            .zip(other.max_output_tokens)
            .map(|(a, b)| a.min(b));
        caps.strict_tools = match (caps.strict_tools, other.strict_tools) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        };
        caps.metadata = common_metadata(caps.metadata.take(), other.metadata.as_ref());
        caps.tools &= other.tools;
        caps.parallel_tools &= other.parallel_tools;
        caps.reasoning &= other.reasoning;
        caps.image_in &= other.image_in;
        caps.file_in &= other.file_in;
        caps.audio_in &= other.audio_in;
        caps.image_out &= other.image_out;
        caps.structured_output &= other.structured_output;
        caps.prompt_cache &= other.prompt_cache;
        // Only levels every source encodes identically survive; one source's
        // extra level (`none`, a budget range) must not hide the shared ones.
        let mapping = match (caps.effort_mapping.take(), &other.effort_mapping) {
            (Some(mut mapping), Some(theirs)) => {
                mapping.retain_shared(theirs);
                Some(mapping)
            }
            (None, None) => None,
            _ => {
                caps.efforts.clear();
                None
            }
        };
        caps.efforts.retain(|effort| other.efforts.contains(effort)
            && mapping.as_ref().is_none_or(|mapping| mapping.levels.contains_key(effort)));
        caps.effort_mapping = mapping;
        caps.controls = caps
            .controls
            .zip(other.controls)
            .map(|(a, b)| ModelControls {
                max_tokens: a.max_tokens && b.max_tokens,
                temperature: a.temperature && b.temperature,
                top_p: a.top_p && b.top_p,
                stop: a.stop && b.stop,
                service_tier: a.service_tier && b.service_tier,
            });
    }
    caps
}

fn bound_projected_budgets(caps: &mut ModelCapabilities, max_output: u32) {
    let Some(ceiling) = max_output.checked_sub(1) else {
        return;
    };
    let Some(mapping) = &mut caps.effort_mapping else {
        return;
    };
    let accepts_ceiling = mapping.accepts_budget(ceiling);
    mapping.levels.retain(|_, encoding| {
        if let EffortEncoding::Budget(budget) = encoding
            && *budget > ceiling
        {
            if !accepts_ceiling {
                return false;
            }
            *budget = ceiling;
        }
        true
    });
    caps.efforts
        .retain(|effort| mapping.levels.contains_key(effort));
}
fn thinking(protocol: WireProtocol, caps: &ModelCapabilities) -> Option<ThinkingConfig> {
    if !caps.reasoning {
        return None;
    }
    // A wire family does not imply a model's thinking encoding. In particular,
    // Gemini may require a budget rather than thinkingLevel.
    if caps.effort_mapping.is_none()
        && matches!(
            protocol,
            WireProtocol::AnthropicMessages | WireProtocol::GeminiGenerate
        )
    {
        return None;
    }
    let efforts: Vec<_> = caps
        .efforts
        .iter()
        .copied()
        .filter(|e| {
            *e != Effort::None
                && !caps.effort_mapping.as_ref().is_some_and(|mapping| {
                    matches!(
                        mapping.levels.get(e),
                        Some(EffortEncoding::Disabled | EffortEncoding::Level(Effort::None))
                    )
                })
        })
        .collect();
    if efforts.is_empty() {
        return None;
    }
    let mut effort_map = BTreeMap::new();
    let mut effort_budgets = BTreeMap::new();
    let mut budget_mode = false;
    if let Some(mapping) = &caps.effort_mapping {
        for (level, encoding) in &mapping.levels {
            if *level == Effort::None {
                continue;
            }
            match encoding {
                EffortEncoding::Level(target) => {
                    effort_map.insert(*level, target.to_string());
                }
                EffortEncoding::Budget(tokens) => {
                    budget_mode = true;
                    // Anthropic consumes session-global thinkingBudgets, not
                    // model.effortBudgets; do not project an ignored field.
                    if protocol != WireProtocol::AnthropicMessages {
                        effort_budgets.insert(*level, *tokens);
                    }
                }
                EffortEncoding::Disabled => {}
            }
        }
    }
    let mode = if budget_mode {
        "budget"
    } else {
        match protocol {
            WireProtocol::AnthropicMessages => "anthropic-adaptive",
            WireProtocol::GeminiGenerate => "google-level",
            _ => "effort",
        }
    };
    Some(ThinkingConfig {
        mode: mode.into(),
        efforts,
        effort_map,
        effort_budgets,
        default_level: caps.metadata.as_ref().and_then(|metadata| metadata.default_effort)
            .filter(|effort| *effort != Effort::None && caps.efforts.contains(effort)),
        supports_display: None,
    })
}

fn channel_label(channel: &crate::provider::Channel) -> &'static str {
    match channel {
        crate::provider::Channel::ApiKey { .. } => "API key",
        crate::provider::Channel::Subscription => "Subscription",
        crate::provider::Channel::Vertex { .. } => "Vertex",
        crate::provider::Channel::GeminiCli => "Gemini CLI",
        crate::provider::Channel::Antigravity => "Antigravity",
        crate::provider::Channel::Custom { .. } => "Custom endpoint",
    }
}

fn native_compat(
    protocol: WireProtocol,
    caps: &ModelCapabilities,
    signing: bool,
    cache_controls: Option<crate::provider::anthropic::cache::ConversationControls>,
) -> Option<NativeModelCompat> {
    let openai = matches!(protocol, WireProtocol::OpenAiChat | WireProtocol::OpenAiResponses | WireProtocol::CodexResponses);
    let compat = NativeModelCompat {
        signing_endpoint: signing.then_some(true),
        replay_unsigned_thinking: signing.then_some(false),
        // The selected native adapter owns subscription identity/signing. OMP's
        // custom Anthropic default would leave a second, changing billing block.
        inject_claude_code_instruction: signing.then_some(false),
        allow_anthropic_header_overrides: cache_controls.map(|_| true),
        supports_strict_mode: openai.then_some(caps.strict_tools).flatten(),
        supports_sampling_params: caps.controls.map(|controls| controls.temperature && controls.top_p),
        // Codex native turns can reject live input despite SDK model-family defaults.
        // Keep OMP's queued boundary steering; do not probe by failing a live response.
        supports_steering: (protocol == WireProtocol::CodexResponses).then_some(false),
        supports_long_cache_retention: cache_controls.map(|_| caps.prompt_cache),
        supports_mid_conversation_system: cache_controls.map(|controls| controls.tool_changes || controls.effort_changes),
        supports_mid_conversation_tool_changes: cache_controls.map(|controls| controls.tool_changes && caps.tools),
        supports_per_message_effort: cache_controls.map(|controls| controls.effort_changes && caps.reasoning),
        // CC 2.1.309 managed tools carry no `strict` (NB gate off) and no
        // eager input streaming. Stock OMP ignores a custom `disabledThinking`
        // (absent from its resolved compat keys), so the gateway rewrites the
        // thinking-off encoding instead (`managed::native_thinking_off`).
        disable_strict_tools: cache_controls.map(|_| true),
        supports_eager_tool_input_streaming: cache_controls.map(|_| false),
    };
    (compat != NativeModelCompat::default()).then_some(compat)
}

fn native_metadata(caps: &ModelCapabilities) -> NativeModelMetadata {
    let metadata = caps.metadata.as_ref();
    NativeModelMetadata {
        description: metadata.and_then(|value| value.description.clone()),
        max_context_window: metadata.and_then(|value| value.max_context_window),
        service_tiers: metadata.and_then(|value| value.service_tiers.as_ref()
            .map(|tiers| tiers.iter().map(|tier| tier.id.clone()).collect())),
        prefer_websockets: metadata.and_then(|value| value.prefer_websockets),
        use_responses_lite: metadata.and_then(|value| value.use_responses_lite),
        tool_mode: metadata.and_then(|value| value.tool_mode.clone()),
        priority: metadata.and_then(|value| value.priority),
        omit_max_output_tokens: caps.controls.map(|controls| !controls.max_tokens),
        context_window_authoritative: caps.context_window.map(|_| true),
        // All zero OMP estimates mean unknown, never free. Gateway ledger owns money.
        pricing_status: Some("unknown".into()),
    }
}

fn common_metadata(left: Option<ModelMetadata>, right: Option<&ModelMetadata>) -> Option<ModelMetadata> {
    let mut left = left?;
    let right = right?;
    if left.description != right.description { left.description = None; }
    if left.variant_of != right.variant_of { left.variant_of = None; }
    if left.default_effort != right.default_effort { left.default_effort = None; }
    if left.prefer_websockets != right.prefer_websockets { left.prefer_websockets = None; }
    if left.use_responses_lite != right.use_responses_lite { left.use_responses_lite = None; }
    if left.tool_mode != right.tool_mode { left.tool_mode = None; }
    if left.visibility != right.visibility { left.visibility = None; }
    if left.priority != right.priority { left.priority = None; }
    left.max_context_window = left.max_context_window.zip(right.max_context_window).map(|(a,b)| a.min(b));
    left.aliases = intersect_ids(left.aliases, right.aliases.as_ref());
    left.cyber_programs = intersect_ids(left.cyber_programs, right.cyber_programs.as_ref());
    left.service_tiers = left.service_tiers.zip(right.service_tiers.as_ref()).map(|(tiers, other)| {
        tiers.into_iter().filter_map(|mut tier| {
            let matching = other.iter().find(|candidate| candidate.id == tier.id)?;
            if tier.name != matching.name { tier.name = None; }
            if tier.description != matching.description { tier.description = None; }
            Some(tier)
        }).collect()
    });
    Some(left)
}

fn intersect_ids(left: Option<Vec<String>>, right: Option<&Vec<String>>) -> Option<Vec<String>> {
    left.zip(right).map(|(mut left, right)| {
        left.retain(|value| right.contains(value));
        left
    })
}

/// Native sizing/effort encodings belong to the selected transport. Generation
/// controls and eligibility must still be safe across every route execution may use.
fn projection_capabilities(mut transport: ModelCapabilities, shared: ModelCapabilities) -> ModelCapabilities {
    if let Some(context) = shared.context_window {
        transport.context_window = transport.context_window.map(|value| value.min(context));
    }
    if let Some(output) = shared.max_output_tokens {
        transport.max_output_tokens = transport.max_output_tokens.map(|value| value.min(output));
    }
    transport.tools = shared.tools;
    transport.strict_tools = shared.strict_tools;
    transport.parallel_tools = shared.parallel_tools;
    transport.image_in = shared.image_in;
    transport.file_in = shared.file_in;
    transport.audio_in = shared.audio_in;
    transport.image_out = shared.image_out;
    transport.structured_output = shared.structured_output;
    transport.prompt_cache = shared.prompt_cache;
    transport.controls = shared.controls;
    transport.metadata = shared.metadata;
    transport
}
