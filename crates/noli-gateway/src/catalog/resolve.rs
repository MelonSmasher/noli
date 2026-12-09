//! One resolution path for routing, listings, roles and managed provider config.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bytes::Bytes;

use crate::accounts::{AccountRecord, AccountState};
use crate::caller::TokenScope;
use crate::canonical::{Effort, GatewayError, WireProtocol};
use crate::ids::AccountId;
use crate::ledger::store::CatalogSnapshot;
use crate::policy::{ModelRule, RoutingPolicy};
use crate::provider::{Channel, ModelCapabilities, ProviderAdapter, ProviderFamily};
use crate::translate::effort::EffortEncoding;

use super::{CapabilityOverrides, CatalogError};

/// Exact attribution retained through alias and prefix resolution.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedModel {
    pub requested_model: String,
    pub upstream_model: String,
    pub account: AccountId,
    pub account_label: String,
    /// Effective model/account enablement, independent of capability validity.
    pub enabled: bool,
    /// Why this discovered candidate cannot serve requests.
    pub unavailable_reason: Option<String>,
    pub family: ProviderFamily,
    pub channel: Channel,
    pub protocol: WireProtocol,
    pub name: String,
    pub capabilities: ModelCapabilities,
    /// Effective policy, including explicit capability overrides and payload rules.
    pub rule: ModelRule,
    pub stale: bool,
    pub created_ms: i64,
    pub prefix_pinned: bool,
}
impl ResolvedModel {
    /// A serving route must have declared controls and its reasoning encoding.
    pub fn available(&self) -> bool {
        self.enabled
            && self.unavailable_reason.is_none()
            && self.capabilities.controls.is_some()
            && (!self.capabilities.reasoning || self.capabilities.effort_mapping.is_some())
    }
    /// A Claude Code style shortcut (`default`, `opus`, `…[1m]`) registered as
    /// an alias of the listed model it resolves to.
    fn shortcut(&self) -> bool {
        self.capabilities.metadata.as_ref().and_then(|metadata| metadata.visibility.as_deref()) == Some(SHORTCUT)
    }
    fn aliased(&self, alias: &str, target: &str) -> Self {
        let mut entry = self.clone();
        entry.requested_model = alias.to_owned();
        let metadata = entry.capabilities.metadata.get_or_insert_with(Default::default);
        metadata.visibility = Some(SHORTCUT.into());
        metadata.variant_of = Some(target.to_owned());
        entry
    }
    /// Uses the same declaration as projection; unsupported controls reject.
    /// Model rewriting remains explicit and records `requested_model` above.
    pub fn translate_request(
        &self,
        source: WireProtocol,
        body: Bytes,
        url_model: Option<&str>,
    ) -> Result<Bytes, GatewayError> {
        if !self.available() {
            return Err(GatewayError::ModelNotFound {
                model: self.requested_model.clone(),
            });
        }
        let request = crate::protocol::parse_request(source, &body, url_model)?;
        if let Some(tier) = request.output.service_tier.as_deref() {
            crate::translate::matrix::check_service_tier(tier, &self.capabilities, &self.requested_model, self.protocol)?;
        }
        if self.protocol == WireProtocol::CodexResponses
            && let Some(raw) = request.extensions.get(source).and_then(|bag| bag.get("access_programs"))
                .or_else(|| request.extensions.get(WireProtocol::OpenAiResponses).and_then(|bag| bag.get("access_programs")))
        {
            #[derive(serde::Deserialize)]
            struct Programs { cyber: Option<String> }
            let programs: Programs = raw.parse().map_err(|_| crate::protocol::invalid())?;
            if let Some(program) = programs.cyber
                && self.capabilities.metadata.as_ref()
                    .and_then(|metadata| metadata.cyber_programs.as_ref())
                    .is_none_or(|programs| !programs.contains(&program))
            {
                return Err(crate::protocol::unsupported(&self.requested_model,
                    &format!("cyber access program {program} is not advertised for this account")));
            }
        }
        if let Some(controls) = self.capabilities.controls {
            for (requested, supported, feature) in [
                (
                    request.output.max_tokens.is_some(),
                    controls.max_tokens,
                    "output token limit",
                ),
                (
                    request.output.temperature.is_some(),
                    controls.temperature,
                    "temperature",
                ),
                (request.output.top_p.is_some(), controls.top_p, "top_p"),
                (
                    !request.output.stop.is_empty(),
                    controls.stop,
                    "stop sequences",
                ),
                (
                    request.output.service_tier.is_some(),
                    controls.service_tier,
                    "service tier",
                ),
            ] {
                if requested && !supported {
                    return Err(GatewayError::Capability {
                        feature: feature.into(),
                        model: self.requested_model.clone(),
                    });
                }
            }
        }
        if self.protocol == WireProtocol::AnthropicMessages
            && (request.output.temperature.is_some() || request.output.top_p.is_some())
            && (request.reasoning.as_ref().is_some_and(|reasoning| {
                reasoning.effort != Some(Effort::None) && reasoning.budget_tokens != Some(0)
            }) || native_reasoning_budget(&request, source)?.is_some_and(|budget| budget > 0))
        {
            return Err(crate::protocol::unsupported(
                &self.requested_model,
                "sampling while thinking is enabled",
            ));
        }
        // Native bytes are not remapped, but their explicit budget must still
        // satisfy the provider declaration before the lossless fast path.
        if source == self.protocol
            && let Some(budget) = native_reasoning_budget(&request, source)?
        {
            if self
                .capabilities
                .effort_mapping
                .as_ref()
                .is_none_or(|mapping| !mapping.accepts_budget(budget))
            {
                return Err(crate::protocol::unsupported(
                    &self.requested_model,
                    "reasoning budget range",
                ));
            }
            if self.protocol == WireProtocol::AnthropicMessages
                && request
                    .output
                    .max_tokens
                    .or(self.capabilities.max_output_tokens)
                    .is_some_and(|max| budget >= max)
            {
                return Err(crate::protocol::unsupported(
                    &self.requested_model,
                    "reasoning budget must be below output token limit",
                ));
            }
        }
        let translated = crate::translate::translate_resolved_request(
            source,
            self.protocol,
            body,
            url_model,
            &self.capabilities,
            self.capabilities.effort_mapping.as_ref(),
            &self.upstream_model,
        )?;
        if matches!(
            self.protocol,
            WireProtocol::GeminiGenerate | WireProtocol::GeminiInteractions
        ) {
            // Gemini carries its model in the URL; executors use upstream_model.
            return Ok(translated);
        }
        crate::translate::passthrough(
            translated,
            &crate::provider::PassthroughRewrite {
                model: Some(self.upstream_model.clone()),
            },
        )
    }
}

fn native_reasoning_budget(
    request: &crate::canonical::CanonicalRequest,
    protocol: WireProtocol,
) -> Result<Option<u32>, GatewayError> {
    if let Some(budget) = request.reasoning.as_ref().and_then(|r| r.budget_tokens) {
        return Ok(Some(budget));
    }
    // Anthropic thinking options such as display keep the entire object in
    // its native bag. Inspect the budget without rewriting any of those bytes.
    if protocol == WireProtocol::AnthropicMessages
        && let Some(thinking) = request
            .extensions
            .get(protocol)
            .and_then(|bag| bag.get("thinking"))
    {
        #[derive(serde::Deserialize)]
        struct Thinking<'a> {
            #[serde(rename = "type")]
            kind: &'a str,
            budget_tokens: Option<u32>,
        }
        let thinking: Thinking<'_> =
            serde_json::from_str(thinking.get()).map_err(|_| crate::protocol::invalid())?;
        if thinking.kind == "enabled" {
            return thinking
                .budget_tokens
                .map(Some)
                .ok_or_else(crate::protocol::invalid);
        }
    }
    if protocol == WireProtocol::GeminiGenerate
        && let Some(generation) = request
            .extensions
            .get(protocol)
            .and_then(|bag| bag.get("generationConfig"))
    {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Generation {
            thinking_config: Option<Thinking>,
        }
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Thinking {
            thinking_budget: Option<i64>,
        }
        let generation: Generation = generation.parse().map_err(|_| crate::protocol::invalid())?;
        if let Some(budget) = generation
            .thinking_config
            .and_then(|thinking| thinking.thinking_budget)
        {
            // Dynamic provider mode (-1) is an opaque native control, not a
            // finite token budget and not an invented canonical equivalent.
            if budget < 0 {
                return Ok(None);
            }
            return u32::try_from(budget)
                .map(Some)
                .map_err(|_| crate::protocol::invalid());
        }
    }
    Ok(None)
}

const SHORTCUT: &str = "shortcut";

/// The listed model a discovered shortcut row resolves to, as its native
/// client reported it. Rows retained from before targets were recorded have none.
fn shortcut_target<'a>(model: &'a crate::provider::DiscoveredModel, listed: &BTreeSet<String>) -> Option<&'a str> {
    let metadata = model.capabilities.as_ref()?.metadata.as_ref()?;
    if metadata.visibility.as_deref() != Some(SHORTCUT) { return None; }
    metadata.variant_of.as_deref().filter(|target| *target != model.id && valid_id(target) && listed.contains(*target))
}

/// Immutable policy-resolved snapshot. Candidate order is stable by account id.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub(crate) models: BTreeMap<String, Vec<ResolvedModel>>,
    pub(crate) unavailable: BTreeMap<String, Vec<ResolvedModel>>,
    pub(crate) pricing: BTreeMap<ProviderFamily, BTreeMap<String, super::context_pricing::ContextPricing>>,
}

impl Catalog {
    pub(crate) fn build(
        sources: Vec<(AccountRecord, CatalogSnapshot, Arc<dyn ProviderAdapter>)>,
        policy: &RoutingPolicy,
        now_ms: i64,
    ) -> Result<Self, CatalogError> {
        let mut catalog = Self::default();
        let mut shortcuts: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (account, snapshot, adapter) in sources {
            // A built-in catalog (Claude) is published locally, not fetched,
            // so it never ages; listed snapshots are stale after one cadence.
            let stale = adapter.builtin_models(&account).is_none() && (!snapshot.ok
                || snapshot.last_good_ms.is_none_or(|last| {
                    now_ms.saturating_sub(last)
                        >= super::discover::REFRESH_INTERVAL.as_millis() as i64
                }));
            let prefix = policy
                .accounts
                .get(&account.id)
                .and_then(|r| r.prefix.as_deref())
                .filter(|p| !p.is_empty());
            if prefix.is_some_and(|p| !valid_id(p) || p.ends_with('/')) {
                return Err(CatalogError::InvalidPolicy("account prefix"));
            }
            let mut upstream_ids = BTreeSet::new();
            let listed: BTreeSet<String> = snapshot.models.iter().map(|model| model.id.clone()).collect();
            for model in snapshot.models {
                if !valid_id(&model.id) || !upstream_ids.insert(model.id.clone()) {
                    return Err(CatalogError::InvalidPolicy("invalid or duplicate model id"));
                }
                // A shortcut names another listed model: once every account has
                // been read it becomes that model's alias. Its own native route
                // is registered below and kept when accounts disagree.
                if let Some(target) = shortcut_target(&model, &listed) {
                    shortcuts.entry(model.id.clone()).or_default().insert(target.to_owned());
                }
                let qualified = format!("{}/{}", family_id(account.family), model.id);
                let account_model = format!("account:{}/{}", account.id, model.id);
                let base_rule = effective_rule(policy, &[&model.id, &qualified, &account_model]);
                let mut names = vec![(model.id.clone(), false)];
                if let Some(alias) = &base_rule.alias {
                    if !valid_id(alias) {
                        return Err(CatalogError::InvalidPolicy("model alias"));
                    }
                    if alias != &model.id {
                        names.push((alias.clone(), false));
                    }
                }
                if let Some(prefix) = prefix {
                    let pinned_model = format!("{prefix}/{}", model.id);
                    let pinned_rule = effective_rule(
                        policy,
                        &[&model.id, &qualified, &account_model, &pinned_model],
                    );
                    names.push((pinned_model, true));
                    if let Some(alias) = pinned_rule.alias {
                        if !valid_id(&alias) {
                            return Err(CatalogError::InvalidPolicy("model alias"));
                        }
                        let pinned_alias = format!("{prefix}/{alias}");
                        if !names.iter().any(|(name, _)| name == &pinned_alias) {
                            names.push((pinned_alias, true));
                        }
                    }
                }
                for (id, pinned) in names {
                    let pinned_model =
                        pinned.then(|| format!("{}/{}", prefix.unwrap_or_default(), model.id));
                    let qualified_selector = format!("{}/{}", family_id(account.family), id);
                    let account_selector = format!("account:{}/{}", account.id, id);
                    let rule = effective_rule(
                        policy,
                        &[
                            &model.id,
                            &qualified,
                            &account_model,
                            pinned_model.as_deref().unwrap_or(&id),
                            &id,
                            &qualified_selector,
                            &account_selector,
                        ],
                    );
                    let enabled = account.state != AccountState::Disabled
                        && policy.accounts.get(&account.id).is_none_or(|rule| rule.enabled)
                        && !rule.hidden;
                    // Compatible metadata is machine-authored. Retained discovery
                    // snapshots must not override a corrected endpoint profile.
                    let mut capabilities = if account.family == ProviderFamily::OpenAiCompatible {
                        adapter.capabilities(&account, &model.id)
                    } else {
                        model.capabilities.clone()
                    }
                    .or_else(|| adapter.capabilities(&account, &model.id))
                    .unwrap_or_default();
                    if let Some(overrides) = &rule.capabilities {
                        overrides.apply(&mut capabilities);
                    }
                    let capability_error = validate_capabilities(&capabilities).err();
                    // Policy selects declared equivalences; it cannot supply
                    // the provider's missing level-vs-budget declaration.
                    if enabled && account.state == AccountState::Ready
                        && capabilities.controls.is_some()
                        && capability_error.is_none() && !rule.effort_map.is_empty()
                        && let Some(declared) = &capabilities.effort_mapping
                    {
                        let mut mapping = declared.clone();
                        for (effort, value) in &rule.effort_map {
                            let level: Effort = value
                                .parse()
                                .map_err(|_| CatalogError::InvalidPolicy("effort mapping"))?;
                            let encoding = declared
                                .levels
                                .get(&level)
                                .ok_or(CatalogError::InvalidPolicy("undeclared target effort"))?;
                            mapping.levels.insert(*effort, encoding.clone());
                            if !capabilities.efforts.contains(effort) {
                                capabilities.efforts.push(*effort);
                            }
                        }
                        capabilities.efforts.sort_unstable();
                        capabilities.effort_mapping = Some(mapping);
                    }
                    let unavailable_reason = capability_error
                        .or_else(|| (!rule.effort_map.is_empty())
                            .then(|| validate_capabilities(&capabilities).err()).flatten())
                        .map(|error| match error {
                            CatalogError::InvalidPolicy(reason) => format!("invalid {reason}"),
                            _ => "invalid capability metadata".into(),
                        })
                        .or_else(|| match &account.state {
                            AccountState::NeedsSignIn { .. } => Some("account needs sign-in".into()),
                            AccountState::Error { .. } => Some("account needs attention".into()),
                            _ => None,
                        })
                        .or_else(|| {
                            capabilities.metadata.as_ref().and_then(|metadata| metadata.visibility.as_deref())
                                .filter(|visibility| visibility.eq_ignore_ascii_case("hide") || visibility.eq_ignore_ascii_case("hidden"))
                                .map(|_| "provider has hidden this model".into())
                        })
                        .or_else(|| {
                            capabilities.controls.is_none().then(|| "Noli has no verified request compatibility profile for this discovered model".into())
                        })
                        .or_else(|| {
                            (capabilities.reasoning && capabilities.effort_mapping.is_none())
                                .then(|| "thinking options are unavailable".into())
                        });
                    let entry = ResolvedModel {
                        requested_model: id.clone(),
                        upstream_model: model.id.clone(),
                        account: account.id.clone(),
                        account_label: account.label.clone(),
                        enabled,
                        unavailable_reason,
                        family: account.family,
                        channel: account.channel.clone(),
                        protocol: adapter.native_protocol(&account.channel, &model.id),
                        name: rule
                            .display_name
                            .clone()
                            .or_else(|| model.display_name.clone())
                            .unwrap_or_else(|| model.id.clone()),
                        capabilities,
                        rule,
                        stale,
                        created_ms: snapshot.last_good_ms.unwrap_or(0),
                        prefix_pinned: pinned,
                    };
                    let candidates = catalog.models.entry(id.clone()).or_default();
                    // Retained disabled/unavailable sources are settings metadata,
                    // not competing serving identities for this selector.
                    if entry.available() && candidates.iter().filter(|old| old.available()).any(|old| {
                        old.upstream_model != entry.upstream_model
                            || old.prefix_pinned != entry.prefix_pinned
                            || (entry.prefix_pinned && old.account != entry.account)
                    }) {
                        return Err(CatalogError::Collision(id));
                    }
                    candidates.push(entry);
                }
            }
        }
        for (id, entries) in &mut catalog.models {
            entries.sort_unstable_by(|a, b| a.account.cmp(&b.account));
            let (ready, unavailable): (Vec<_>, Vec<_>) = std::mem::take(entries)
                .into_iter()
                .partition(ResolvedModel::available);
            *entries = ready;
            if !unavailable.is_empty() {
                catalog.unavailable.insert(id.clone(), unavailable);
            }
        }
        catalog
            .models
            .retain(|_, candidates| !candidates.is_empty());
        catalog.alias_shortcuts(shortcuts);
        Ok(catalog)
    }

    /// A shortcut every reporting account resolves to the same listed model
    /// names that model's candidates on every account and channel, so a saved
    /// role or conversation using it routes wherever the model is served, and
    /// records usage under the model. A discovered model id always wins over a
    /// shortcut. One whose accounts disagree (`default` is Sonnet on one plan,
    /// Opus on another) keeps its native per-account route; one whose target
    /// policy excludes is excluded with it, so an alias never bypasses policy.
    fn alias_shortcuts(&mut self, shortcuts: BTreeMap<String, BTreeSet<String>>) {
        for (alias, targets) in shortcuts {
            let mut targets = targets.into_iter();
            let (Some(target), None) = (targets.next(), targets.next()) else {
                continue;
            };
            let discovered = |entries: Option<&Vec<ResolvedModel>>| {
                entries.is_some_and(|entries| entries.iter().any(|entry| !entry.shortcut()))
            };
            if discovered(self.models.get(&alias)) || discovered(self.unavailable.get(&alias)) {
                continue;
            }
            for map in [&mut self.models, &mut self.unavailable] {
                match map.get(&target).map(|entries| entries.iter().map(|entry| entry.aliased(&alias, &target)).collect()) {
                    Some(entries) => { map.insert(alias.clone(), entries); }
                    None => { map.remove(&alias); }
                }
            }
        }
    }

    /// An excluded, disabled or out-of-scope selector is indistinguishable from a missing model.
    pub fn resolve(
        &self,
        model: &str,
        scope: &TokenScope,
        now_ms: i64,
    ) -> Result<&[ResolvedModel], GatewayError> {
        if scope.expires_ms <= now_ms {
            return Err(GatewayError::Unauthorized);
        }
        if !allowed(scope, model) {
            return Err(GatewayError::ModelNotFound {
                model: model.into(),
            });
        }
        self.models
            .get(model)
            .map(Vec::as_slice)
            .ok_or_else(|| GatewayError::ModelNotFound {
                model: model.into(),
            })
    }

    /// Validate every primary/fallback and its exact optional role effort.
    pub fn validate_roles(
        &self,
        policy: &RoutingPolicy,
        scope: &TokenScope,
        now_ms: i64,
    ) -> Result<(), GatewayError> {
        for role in policy.roles.values() {
            for model in std::iter::once(&role.primary).chain(&role.fallbacks) {
                let candidates = self.resolve(model.as_str(), scope, now_ms)?;
                if let Some(effort) = role.effort
                    && candidates.iter().any(|candidate| {
                        !candidate.capabilities.efforts.contains(&effort)
                            || candidate.rule.disabled_efforts.contains(&effort)
                            || candidate.capabilities.effort_mapping.as_ref()
                                .and_then(|mapping| mapping.levels.get(&effort))
                                != candidates[0].capabilities.effort_mapping.as_ref()
                                    .and_then(|mapping| mapping.levels.get(&effort))
                    })
                {
                    return Err(GatewayError::Capability {
                        feature: format!("reasoning effort {effort}"),
                        model: model.to_string(),
                    });
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn allowed(scope: &TokenScope, model: &str) -> bool {
    scope
        .models
        .as_ref()
        .is_none_or(|models| models.contains(model))
}
pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 512
        && !id.chars().any(|c| c.is_control() || c.is_whitespace())
        && !id.starts_with('/')
        && !id.ends_with('/')
}
pub fn validate_capabilities(caps: &ModelCapabilities) -> Result<(), CatalogError> {
    if caps.context_window == Some(0) || caps.max_output_tokens == Some(0) {
        return Err(CatalogError::InvalidPolicy("zero model limits"));
    }
    if caps.strict_tools == Some(true) && !caps.tools {
        return Err(CatalogError::InvalidPolicy("strict tools without function tools"));
    }
    if let Some(metadata) = &caps.metadata {
        validate_metadata(metadata, caps)?;
    }
    if !caps.reasoning && (!caps.efforts.is_empty() || caps.effort_mapping.is_some()) {
        return Err(CatalogError::InvalidPolicy("reasoning levels on a non-reasoning model"));
    }
    if let Some(mapping) = &caps.effort_mapping {
        if mapping.budget_range.is_some_and(|(min, max)| min > max)
            || mapping.levels.iter().any(|(effort, encoding)| {
                !caps.efforts.contains(effort)
                    && !(*effort == Effort::None && *encoding == EffortEncoding::Disabled)
            })
            || caps.efforts.iter().any(|e| !mapping.levels.contains_key(e))
        {
            return Err(CatalogError::InvalidPolicy("reasoning mapping"));
        }
        let budget = mapping
            .levels
            .values()
            .any(|e| matches!(e, EffortEncoding::Budget(_)));
        let level = mapping
            .levels
            .values()
            .any(|e| matches!(e, EffortEncoding::Level(value) if *value != Effort::None));
        if budget && level {
            return Err(CatalogError::InvalidPolicy("mixed effort encodings"));
        }
        for value in mapping.levels.values() {
            if let EffortEncoding::Budget(budget) = value
                && mapping
                    .budget_range
                    .is_none_or(|(min, max)| *budget < min || *budget > max)
            {
                return Err(CatalogError::InvalidPolicy("reasoning budget"));
            }
        }
    }
    Ok(())
}

fn validate_metadata(metadata: &crate::provider::ModelMetadata, caps: &ModelCapabilities) -> Result<(), CatalogError> {
    let text = |value: &Option<String>, max: usize| value.as_ref().is_none_or(|value| {
        value.len() <= max && !value.chars().any(|character| character.is_control())
    });
    if !text(&metadata.description, 4096) || !text(&metadata.visibility, 64)
        || !text(&metadata.tool_mode, 64)
        || metadata.tool_mode.as_deref().is_some_and(|mode| !matches!(mode, "code_mode_only" | "direct"))
        || metadata.variant_of.as_deref().is_some_and(|id| !valid_id(id))
        || metadata.priority.is_some_and(|priority| priority.unsigned_abs() > 9_007_199_254_740_991)
        || metadata.max_context_window.is_some_and(|maximum| maximum == 0
            || maximum > 9_007_199_254_740_991
            || caps.context_window.is_some_and(|context| maximum < context))
        || metadata.default_effort.is_some_and(|effort| !caps.efforts.contains(&effort)
            && !(effort == Effort::None && !caps.reasoning))
    {
        return Err(CatalogError::InvalidPolicy("provider model metadata"));
    }
    for values in [&metadata.aliases, &metadata.cyber_programs].into_iter().flatten() {
        let mut unique = BTreeSet::new();
        if values.len() > 64 || values.iter().any(|value| !valid_id(value) || !unique.insert(value)) {
            return Err(CatalogError::InvalidPolicy("provider model identifiers"));
        }
    }
    if let Some(tiers) = &metadata.service_tiers {
        let mut unique = BTreeSet::new();
        if tiers.len() > 32 || tiers.iter().any(|tier| !valid_id(&tier.id)
            || tier.id.len() > 64 || !unique.insert(&tier.id)
            || !text(&tier.name, 256) || !text(&tier.description, 4096))
        {
            return Err(CatalogError::InvalidPolicy("provider service tiers"));
        }
    }
    Ok(())
}
fn effective_rule(policy: &RoutingPolicy, names: &[&str]) -> ModelRule {
    let mut matching: Vec<_> = policy
        .models
        .iter()
        .filter(|(pattern, _)| names.iter().any(|name| wildcard(pattern.as_str(), name)))
        .collect();
    // Broad patterns first, then more literal bytes, exact rules last. Ties
    // retain BTreeMap order, making the same policy deterministic fleet-wide.
    matching.sort_by_key(|(pattern, _)| {
        (
            !pattern.as_str().contains('*'),
            pattern.as_str().bytes().filter(|b| *b != b'*').count(),
        )
    });
    let mut result = ModelRule::default();
    for (_, rule) in matching {
        if rule.max_concurrent.is_some() {
            result.max_concurrent = rule.max_concurrent;
        }
        if rule.native_tools.is_some() {
            result.native_tools = rule.native_tools;
        }
        if rule.alias.is_some() {
            result.alias.clone_from(&rule.alias);
        }
        if rule.display_name.is_some() {
            result.display_name.clone_from(&rule.display_name);
        }
        result.hidden |= rule.hidden;
        if let Some(overrides) = &rule.capabilities {
            let combined = result
                .capabilities
                .get_or_insert_with(CapabilityOverrides::default);
            if overrides.context_window.is_some() {
                combined.context_window = overrides.context_window;
            }
            if overrides.max_output_tokens.is_some() {
                combined.max_output_tokens = overrides.max_output_tokens;
            }
        }
        result
            .payload_defaults
            .extend(rule.payload_defaults.clone());
        result
            .payload_overrides
            .extend(rule.payload_overrides.clone());
        result
            .payload_filters
            .extend(rule.payload_filters.iter().cloned());
        result.effort_map.extend(rule.effort_map.clone());
        result.disabled_efforts.extend(rule.disabled_efforts.iter().copied());
    }
    result
}
/// Literal, case-sensitive glob with only `*`; no regular-expression syntax.
fn wildcard(pattern: &str, value: &str) -> bool {
    let (p, v) = (pattern.as_bytes(), value.as_bytes());
    let (mut i, mut j, mut star, mut retry) = (0, 0, None, 0);
    while j < v.len() {
        if i < p.len() && p[i] == v[j] {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == b'*' {
            star = Some(i);
            i += 1;
            retry = j;
        } else if let Some(s) = star {
            retry += 1;
            j = retry;
            i = s + 1;
        } else {
            return false;
        }
    }
    while i < p.len() && p[i] == b'*' {
        i += 1;
    }
    i == p.len()
}
pub(crate) fn family_id(family: ProviderFamily) -> &'static str {
    match family {
        ProviderFamily::Anthropic => "anthropic",
        ProviderFamily::OpenAi => "openai",
        ProviderFamily::Gemini => "gemini",
        ProviderFamily::Xai => "xai",
        ProviderFamily::Kimi => "kimi",
        ProviderFamily::Meta => "meta",
        ProviderFamily::Devin => "devin",
        ProviderFamily::OpenCode => "opencode",
        ProviderFamily::OpenCodeGo => "opencode-go",
        ProviderFamily::Cursor => "cursor",
        ProviderFamily::OpenAiCompatible => "openai-compatible",
    }
}
pub fn provider_label(family: ProviderFamily) -> &'static str {
    match family {
        ProviderFamily::Anthropic => "Anthropic",
        ProviderFamily::OpenAi => "OpenAI",
        ProviderFamily::Gemini => "Google Gemini",
        ProviderFamily::Xai => "xAI",
        ProviderFamily::Kimi => "Kimi",
        ProviderFamily::Meta => "Meta",
        ProviderFamily::Devin => "Devin",
        ProviderFamily::OpenCode => "OpenCode Zen · pay-as-you-go",
        ProviderFamily::OpenCodeGo => "OpenCode Go · subscription",
        ProviderFamily::Cursor => "Cursor",
        ProviderFamily::OpenAiCompatible => "OpenAI compatible",
    }
}
