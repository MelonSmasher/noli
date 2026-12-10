//! The managed OMP view of the gateway catalog and the one routing policy.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use noli_adapter_omp::{GatewayBinding, GatewayLease};
use noli_core::BindingId;
use noli_gateway::caller::{CallerIdentity, CallerKind, TokenScope};
use noli_gateway::catalog::{CatalogError, CatalogProjection};
use noli_gateway::policy::{RoleName, RoutingPolicy, SwitchBack, resolve_role};
use noli_protocol::AgentError;
use parking_lot::Mutex;
use serde_json::{Value, json};

use super::{GatewayService, tokens};

pub(crate) const ROLE_HEADER: &str = "x-noli-model-role";

fn native_role_provider(name: &str) -> String {
    use std::fmt::Write as _;
    let mut id = String::with_capacity(10 + name.len() * 2);
    id.push_str("noli-role-");
    for byte in name.bytes() { let _ = write!(id, "{byte:02x}"); }
    id
}

pub(crate) fn native_role_selector(name: &str, concrete: &str) -> Option<String> {
    let (_, model) = concrete.split_once('/')?;
    Some(format!("{}/{model}", native_role_provider(name)))
}

fn failure() -> AgentError {
    AgentError::Transport {
        message: "Noli Gateway is unavailable; no direct provider fallback is permitted".into(),
    }
}

fn catalog_failure(error: CatalogError) -> AgentError {
    let message = match error {
        CatalogError::Collision(selector) => format!(
            "Models are unavailable because gateway settings assign different models to {selector}."
        ),
        CatalogError::InvalidPolicy(reason) => format!(
            "Models are unavailable because gateway model settings are invalid: {reason}."
        ),
        CatalogError::Store(_) => "Models are unavailable because gateway catalog storage could not be read.".into(),
        CatalogError::Gateway(_) => "Models are unavailable because gateway catalog access was denied.".into(),
    };
    AgentError::Transport { message }
}

#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct ExistingRoutingKeys {
    pub roles: BTreeSet<String>,
    pub chains: BTreeSet<String>,
    pub providers: BTreeSet<String>,
}

/// Canonical selectable levels; raw OMP thinking metadata stays intact for Auto.
pub(crate) fn allowed_efforts<'a>(provider: &'a noli_gateway::catalog::ProviderProjection, model: &str) -> &'a [noli_gateway::Effort] {
    provider.allowed_efforts.get(model).map(Vec::as_slice).unwrap_or(&[])
}

fn role_effort(policy: &RoutingPolicy, route: &noli_gateway::policy::RoleRoute, provider: &noli_gateway::catalog::ProviderProjection) -> Option<noli_gateway::Effort> {
    route.effort.or_else(|| policy.default_effort.parse().ok())
        .filter(|effort| allowed_efforts(provider, route.primary.as_str()).contains(effort))
}

/// Only public catalog metadata is written; credentials travel over the bridge.
pub(crate) fn overlay(
    policy: &RoutingPolicy,
    catalog: &CatalogProjection,
    existing: &ExistingRoutingKeys,
) -> Value {
    let selectors: BTreeMap<_, _> = catalog
        .providers
        .iter()
        .flat_map(|(provider, config)| {
            config
                .models
                .iter()
                .map(move |model| (model.id.as_str(), format!("{provider}/{}", model.id)))
        })
        .collect();
    let mut roles = BTreeMap::new();
    let model_chain = |selected: &str| {
        let model = selectors
            .iter()
            .find_map(|(id, selector)| (selector == selected).then_some(*id));
        let role = model.and_then(|model| {
            policy
                .roles
                .iter()
                .find_map(|(role, route)| (route.primary.as_str() == model).then_some(role))
        });
        let default = RoleName::new("default");
        resolve_role(policy, role.unwrap_or(&default), |model| {
            selectors.contains_key(model.as_str())
        })
        .map(|route| {
            route
                .fallbacks
                .iter()
                .filter_map(|fallback| selectors.get(fallback.as_str()))
                .filter(|fallback| fallback.as_str() != selected)
                .cloned()
                .collect()
        })
        .unwrap_or_default()
    };
    let mut chains: BTreeMap<&str, Vec<String>> = existing
        .chains
        .iter()
        .filter(|key| key.as_str() != "web" && !key.starts_with("web/"))
        .map(|key| {
            let selected = key
                .rsplit_once(':')
                .map_or(key.as_str(), |(model, _)| model);
            (key.as_str(), model_chain(selected))
        })
        .collect();
    // Exact entries outrank imported wildcard chains in the SDK. Project each
    // matching model separately so a wildcard cannot flatten distinct role routes.
    for key in &existing.chains {
        if let Some(prefix) = key.strip_suffix('*') {
            for selector in selectors.values() {
                if selector.starts_with(prefix) {
                    chains.insert(selector.as_str(), model_chain(selector));
                }
            }
        }
    }
    let role_names: BTreeSet<_> = noli_gateway::policy::MODEL_ROLES.iter().copied()
        .chain(existing.roles.iter().map(String::as_str).filter(|role| *role != "web"))
        .collect();
    for role in role_names {
        if let Some(route) = resolve_role(policy, &RoleName::new(role), |model| {
            selectors.contains_key(model.as_str())
        }) && let Some(selector) = selectors.get(route.primary.as_str())
        {
            let provider = catalog.providers.values().find(|provider| {
                provider.models.iter().any(|model| model.id == route.primary.as_str())
            });
            let effort = provider.and_then(|provider| role_effort(policy, route, provider));
            let selector = effort.map_or_else(|| selector.clone(), |effort| {
                let level = if effort == noli_gateway::Effort::None { "off" } else { effort.as_str() };
                format!("{selector}:{level}")
            });
            roles.insert(role, selector);
            let fallbacks: Vec<_> = route
                .fallbacks
                .iter()
                .filter_map(|model| selectors.get(model.as_str()))
                .cloned()
                .collect();
            chains.insert(role, fallbacks);
        } else if existing.roles.contains(role) {
            // A stale non-gateway selector must not survive an empty catalog.
            roles.insert(role, String::new());
            chains.insert(role, Vec::new());
        }
    }
    json!({
        "defaultThinkingLevel": "auto",
        "modelRoles": roles,
        // Same-model transport recovery preserves committed output in OMP.
        // Keep cross-model retries off: hard errors/refusals must not be
        // resubmitted to a different model through a configured fallback chain.
        "retry": {
            "enabled": true,
            "modelFallback": false,
            "fallbackChains": chains,
            "fallbackRevertPolicy": match policy.switch_back { SwitchBack::WhenAvailable => "cooldown-expiry", SwitchBack::Never => "never" },
            "usageAwareFallback": false, "waitForUsageReset": false, "maxRetries": 2
        },
        "enabledModels": catalog.providers.keys().map(|name| format!("{name}/*")).chain(std::iter::once("web/*".into())).collect::<Vec<_>>(),
        "enabledProviders": catalog.providers.keys().cloned().chain(std::iter::once("web".into())).collect::<Vec<_>>(),
        "disabledProviders": existing.providers.iter().filter(|name| name.as_str() != "web" && !catalog.providers.contains_key(*name)).collect::<Vec<_>>()
    })
}

// Native model IDs must stay concrete: the SDK uses them for provider-specific
// thinking and transport behavior. Separate internal providers carry role identity
// in a model header instead; the public picker still describes the concrete route.
fn native_projection(
    policy: &RoutingPolicy,
    catalog: &CatalogProjection,
    existing: &ExistingRoutingKeys,
    origin: &str,
) -> Result<(BTreeMap<String, Value>, Value), AgentError> {
    let mut settings = overlay(policy, catalog, existing);
    let mut providers: BTreeMap<String, Value> = catalog.providers.iter().map(|(name, provider)| {
        let models: Vec<_> = provider.models.iter().map(|model| {
            let mut model = model.clone();
            if let Some(limit) = provider.managed_max_tokens.get(&model.id) { model.max_tokens = *limit; }
            model
        }).collect();
        (name.clone(), json!({"baseUrl":origin,"api":provider.api,"models":models,"native_metadata":provider.native_metadata}))
    }).collect();
    let roles = settings["modelRoles"].as_object_mut().ok_or_else(failure)?;
    for (name, selected) in roles {
        let Some(route) = resolve_role(policy, &RoleName::new(name.as_str()), |model| {
            catalog.providers.values().any(|provider| provider.models.iter().any(|candidate| candidate.id == model.as_str()))
        }) else { continue };
        let Some((backing, provider, original)) = catalog.providers.iter().find_map(|(backing, provider)| {
            provider.models.iter().find(|model| model.id == route.primary.as_str()).map(|model| (backing, provider, model))
        }) else { continue };
        let Some((_, model_selector)) = selected.as_str().and_then(|selector| selector.split_once('/')) else { continue };
        // Hex is injective for custom role names and accepted by the bridge's
        // noli-provider identifier grammar without changing the role itself.
        let id = native_role_provider(name);
        let mut model = original.clone();
        if let Some(limit) = provider.managed_max_tokens.get(&model.id) { model.max_tokens = *limit; }
        model.headers.get_or_insert_with(Default::default).insert(ROLE_HEADER.into(), name.clone());
        let metadata: BTreeMap<_, _> = provider.native_metadata.get(&model.id).map(|metadata| (&model.id, metadata)).into_iter().collect();
        // `route` names the backing provider so the bridge applies its transport adapter
        // (Codex reasoning-ID restoration) to the role provider too.
        providers.insert(id.clone(), json!({"baseUrl":origin,"api":provider.api,"route":backing,"models":[model],"native_metadata":metadata}));
        *selected = Value::String(format!("{id}/{model_selector}"));
    }
    settings["enabledProviders"] = json!(providers.keys().cloned().chain(std::iter::once("web".into())).collect::<Vec<_>>());
    settings["enabledModels"] = json!(providers.keys().map(|name| format!("{name}/*")).chain(std::iter::once("web/*".into())).collect::<Vec<_>>());
    settings["disabledProviders"] = json!(existing.providers.iter().filter(|name| name.as_str() != "web" && !providers.contains_key(*name)).collect::<Vec<_>>());
    Ok((providers, settings))
}

fn snapshot(service: &GatewayService) -> Result<(RoutingPolicy, CatalogProjection, Arc<noli_gateway::policy::project_router::RouterConfig>), AgentError> {
    let now = tokens::now_ms();
    // Use the exact immutable policy/catalog generation used by execution.
    // On router failure, preserve any catalog-specific cause for the picker.
    let router = match service.router() {
        Ok(router) => router,
        Err(_) => {
            let policy = service.effective_policy().map_err(|_| failure())?.policy;
            service.catalog().map_err(|_| failure())?
                .snapshot_with_policy(&policy, now).map_err(catalog_failure)?;
            return Err(failure());
        }
    };
    let config = router.config();
    let projection = config.catalog
        .projection(
            &TokenScope {
                models: None,
                budget_usd_micros: None,
                expires_ms: i64::MAX,
            },
            now,
        )
        .map_err(catalog_failure)?;
    Ok(((*config.policy).clone(), projection, config))
}

pub(crate) fn write(
    service: &GatewayService,
    dir: &Path,
    existing: &ExistingRoutingKeys,
) -> Result<(), AgentError> {
    let (policy, projection, _) = snapshot(service)?;
    let origin = format!("http://{}", service.listener_addr().ok_or_else(failure)?);
    let (providers, settings) = native_projection(&policy, &projection, existing, &origin)?;
    for (file, value) in [
        ("gateway-providers.json", json!({"providers": providers})),
        ("gateway-overlay.yml", settings),
    ] {
        // JSON is YAML 1.2; it preserves selectors verbatim and needs no second serializer.
        let bytes = serde_json::to_vec_pretty(&value).map_err(|_| failure())?;
        crate::paths::write_atomic(&dir.join(file), &bytes, 0o600).map_err(|_| failure())?;
    }
    Ok(())
}
/// The thread's effective native OMP context settings: thread choice, else fleet/machine policy.
/// The two are independent, exactly as OMP's own settings are.
pub(crate) fn write_context_controls(service: &GatewayService, dir: &Path, settings: &noli_ui_api::ThreadSettings) -> Result<(), AgentError> {
    let path = dir.join("context-controls.json");
    let result = (|| {
        let policy = if settings.auto_compaction.is_none() || settings.extended_context.is_none() {
            Some(service.effective_policy().map_err(|_| failure())?.policy)
        } else { None };
        let auto_compaction = settings.auto_compaction.or(policy.as_ref().map(|policy| policy.auto_compaction)).ok_or_else(failure)?;
        let extended_context = settings.extended_context.or(policy.as_ref().map(|policy| policy.extended_context)).ok_or_else(failure)?;
        let bytes = serde_json::to_vec(&json!({"auto_compaction": auto_compaction, "extended_context": extended_context})).map_err(|_| failure())?;
        crate::paths::write_atomic(&path, &bytes, 0o600).map_err(|_| failure())
    })();
    if result.is_err() {
        // Never leave a stale choice applied after a failed refresh.
        let _ = std::fs::remove_file(path);
    }
    result
}


/// Persist a planning selector and implementation effort; only enablement/selector starts a new one-shot revision.
pub(crate) fn write_prewalk(service: &GatewayService, dir: &Path, choice: Option<&noli_ui_api::gateway::policy::PrewalkOverride>, thinking: Option<&str>) -> Result<(), AgentError> {
    let path = dir.join("prewalk.json");
    let result = (|| {
        let policy = service.effective_policy().map_err(|_| failure())?.policy;
        let enabled = choice.and_then(|value| value.enabled).unwrap_or(policy.prewalk.enabled);
        let target = choice.and_then(|value| value.target.as_deref()).unwrap_or(&policy.prewalk.target);
        let target = if target.starts_with('@') {
            target.to_owned()
        } else {
            let catalog = picker(service);
            catalog.models.iter().find(|model| model.id == target || model.id.split_once('/').is_some_and(|(_, id)| id == target))
                .map(|model| model.id.clone()).unwrap_or_else(|| target.to_owned())
        };
        use sha2::Digest;
        let identity = serde_json::to_vec(&(enabled, &target)).map_err(|_| failure())?;
        let revision = format!("{:x}", sha2::Sha256::digest(&identity));
        let bytes = serde_json::to_vec(&json!({"enabled": enabled, "target": target, "thinking": thinking, "revision": revision})).map_err(|_| failure())?;
        crate::paths::write_atomic(&path, &bytes, 0o600).map_err(|_| failure())
    })();
    if result.is_err() { let _ = std::fs::remove_file(path); }
    result
}

pub(crate) fn picker(service: &GatewayService) -> noli_ui_api::ModelCatalog {
    match picker_boundary(service) {
        Ok((picker, _, _)) => picker,
        Err(error) => noli_ui_api::ModelCatalog {
            auto_model_enabled: service.effective_policy().is_ok_and(|snapshot| snapshot.policy.auto_model.enabled),
            auto_model_default_for_new_threads: service.effective_policy()
                .map(|snapshot| snapshot.policy.auto_model.default_for_new_threads).unwrap_or(true),
            default_effort: service.effective_policy().map(|snapshot| snapshot.policy.default_effort)
                .unwrap_or_else(|_| "auto".into()),
            fetched_ms: Some(tokens::now_ms()),
            error: Some(error.to_string()),
            ..Default::default()
        },
    }
}

/// The picker model a saved selector names. Role providers are private, and a
/// managed model's transport provider follows the accounts serving it (a Codex
/// subscription or an OpenAI API key), so a Noli selector the picker no longer
/// lists names its model by id. Other selectors match exactly.
pub(crate) fn catalog_option<'a>(catalog: &'a noli_ui_api::ModelCatalog, selector: &str) -> Option<&'a noli_ui_api::ModelOption> {
    catalog.models.iter().find(|model| model.id == selector).or_else(|| {
        let (_, id) = selector.split_once('/').filter(|(provider, _)| provider.starts_with("noli-"))?;
        catalog.models.iter().find(|model| model.id.split_once('/').is_some_and(|(_, known)| known == id))
    })
}

/// The picker, its execution config and the selectors the projection could not
/// offer, each with the projection's own reason.
pub(crate) fn picker_boundary(service: &GatewayService) -> Result<(noli_ui_api::ModelCatalog, Arc<noli_gateway::policy::project_router::RouterConfig>, BTreeMap<String, String>), AgentError> {
    let (policy, mut projection, source_config) = snapshot(service)?;
    let source_labels: BTreeMap<_, _> = source_config.models.iter().map(|(id, sources)| {
        let families: BTreeSet<_> = sources.iter()
            .map(|source| noli_gateway::catalog::resolve::provider_label(source.family)).collect();
        (id.as_str(), families.into_iter().collect::<Vec<_>>().join(", "))
    }).collect();
    let mut models = Vec::new();
    let mut favorites = Vec::new();
    for (provider, config) in &projection.providers {
        for model in &config.models {
            let id = format!("{provider}/{}", model.id);
            if policy.favorite_models.get(&model.id) == Some(&true) {
                favorites.push(id.clone());
            }
            let thinking_levels = allowed_efforts(config, &model.id)
                .iter().map(ToString::to_string).collect();
            models.push(noli_ui_api::ModelOption {
                metadata: super::rpc_catalog::metadata_view(config.capabilities.get(&model.id).and_then(|caps| caps.metadata.as_ref())),
                controls: super::rpc_catalog::controls_view(config.capabilities.get(&model.id).and_then(|caps| caps.controls)),
                strict_tools: config.capabilities.get(&model.id).and_then(|caps| caps.strict_tools),
                context_pricing: source_config.catalog.context_pricing(&model.id).map(|value| noli_ui_api::gateway::catalog::ContextPricing {
                    above_tokens: value.above_tokens, source: value.source,
                    fetched_ms: value.fetched_ms, stale: value.stale,
                    provenance: value.provenance.into(), pricing: value.pricing.into(),
                }),
                id,
                name: model.name.clone(),
                provider: source_labels.get(model.id.as_str()).filter(|label| !label.is_empty()).cloned().unwrap_or_else(|| "Provider not reported".into()),
                reasoning: model.reasoning,
                thinking_levels,
                context_window: config
                    .capabilities
                    .get(&model.id)
                    .map_or(Some(model.context_window), |caps| caps.context_window),
            });
        }
    }
    let projected = overlay(&policy, &projection, &ExistingRoutingKeys::default());
    let roles = projected["modelRoles"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, selector)| {
            let selector = selector.as_str()?;
            let (model, thinking) = selector
                .rsplit_once(':')
                .map_or((selector, None), |(model, effort)| {
                    (model, Some(effort.into()))
                });
            Some(noli_ui_api::ModelRole {
                name: name.clone(),
                selector: selector.into(),
                model: model.into(),
                thinking,
            })
        })
        .collect();
    let picker = noli_ui_api::ModelCatalog {
        models,
        roles,
        favorites,
        default_effort: policy.default_effort,
        auto_model_enabled: policy.auto_model.enabled,
        auto_model_default_for_new_threads: policy.auto_model.default_for_new_threads,
        prewalk: noli_ui_api::gateway::policy::PrewalkPolicyDto {
            enabled: policy.prewalk.enabled, target: policy.prewalk.target,
        },
        fetched_ms: Some(tokens::now_ms()),
        refreshing: false,
        error: projection.unavailable.values().next().map(|reason| {
            unavailable_reason(*reason).map_or_else(
                || "Models are waiting for setup.".into(),
                |detail| format!("Some models are waiting for setup. {detail}."),
            )
        }),
    };
    let unavailable = std::mem::take(&mut projection.unavailable).into_iter()
        .filter_map(|(selector, reason)| Some((selector, unavailable_reason(reason)?)))
        .collect();
    Ok((picker, source_config, unavailable))
}

fn unavailable_reason(reason: noli_gateway::catalog::list::ProjectionUnavailable) -> Option<String> {
    serde_json::to_value(reason).ok().and_then(|value| value.as_str().map(str::to_owned))
}

/// One managed OMP process launch's gateway binding.
#[derive(Debug)]
pub(crate) struct ManagedBinding {
    pub runtime: std::sync::Weak<crate::runtime::Runtime>,
    pub thread: String,
    pub project: Option<String>,
    pub binding: Arc<Mutex<BindingId>>,
    pub closed: std::sync::atomic::AtomicBool,
}
#[async_trait::async_trait]
impl GatewayBinding for ManagedBinding {
    async fn bind(&self, session: &str) -> Result<Box<dyn GatewayLease>, AgentError> {
        let runtime = self.runtime.upgrade().ok_or_else(failure)?;
        let dispatch_scope = runtime.task_dispatcher_gateway_scope(&self.thread).await.map_err(|_| failure())?;
        let dispatched = dispatch_scope.is_some();
        if self.closed.load(std::sync::atomic::Ordering::Acquire) { return Err(failure()); }
        let identity = CallerIdentity {
            machine: runtime.gateway.machine().map_err(|_| failure())?.clone(),
            kind: CallerKind::ManagedSession {
                thread_id: self.thread.clone(),
                binding_id: self.binding.lock().to_string(),
                native_session_id: session.into(),
            },
            scope: dispatch_scope.unwrap_or_else(|| TokenScope {
                models: None,
                budget_usd_micros: None,
                expires_ms: tokens::now_ms().saturating_add(SESSION_TOKEN_LIFETIME_MS + RENEWAL_OVERLAP_MS),
            }),
        };
        let expires_ms = identity.scope.expires_ms;
        let capability = runtime.gateway.tokens().start_session(identity, self.project.clone()).map_err(|_| failure())?;
        // A task-dispatch scope keeps its own deadline; only the default lifetime carries the overlap.
        let renew_by_ms = if dispatched { expires_ms } else { expires_ms - RENEWAL_OVERLAP_MS };
        Ok(Box::new(ManagedLease { capability, renew_by_ms }))
    }
    fn process_exited(&self) { self.closed.store(true, std::sync::atomic::Ordering::Release); }
}
/// Default lifetime of a managed session's gateway token, as reported to the bridge.
const SESSION_TOKEN_LIFETIME_MS: i64 = 60 * 60 * 1000;
/// How long a token stays valid after the bridge is asked to renew it. The bridge renews a
/// minute before the reported expiry and sends new requests with the new token, but a
/// request already streaming keeps the old one; without this overlap that request was cut
/// off with `unauthorized` at the old token's expiry.
const RENEWAL_OVERLAP_MS: i64 = 30 * 60 * 1000;
/// A session capability that asks for renewal [`RENEWAL_OVERLAP_MS`] before its token expires.
struct ManagedLease {
    capability: tokens::SessionCapability,
    renew_by_ms: i64,
}
impl GatewayLease for ManagedLease {
    fn token(&self) -> &str { GatewayLease::token(&self.capability) }
    fn expires_ms(&self) -> i64 { self.renew_by_ms }
    fn register_request(&self, omp_session: &str, facts: &serde_json::Value) -> Result<String, AgentError> {
        GatewayLease::register_request(&self.capability, omp_session, facts)
    }
    fn producer_event(&self, method: &str, params: &serde_json::Value) -> Result<(), AgentError> {
        GatewayLease::producer_event(&self.capability, method, params)
    }
}
impl GatewayLease for tokens::SessionCapability {
    fn token(&self) -> &str {
        self.token().secret.as_str()
    }
    fn expires_ms(&self) -> i64 {
        self.token().expires_ms
    }
    fn register_request(&self, omp_session: &str, facts: &serde_json::Value) -> Result<String, AgentError> {
        tokens::SessionCapability::register_request(self, omp_session, facts).map_err(|_| failure())
    }
    fn producer_event(&self, method: &str, params: &serde_json::Value) -> Result<(), AgentError> {
        tokens::SessionCapability::producer_event(self, method, params).map_err(|_| failure())
    }
}

#[cfg(test)]
#[path = "omp_env_tests.rs"]
mod env_tests;

#[cfg(test)]
#[path = "omp_recovery_tests.rs"]
mod recovery_tests;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use noli_gateway::policy::{ModelRef, RoleRoute};
    pub(super) fn catalog() -> CatalogProjection {
        let models = |ids: &[&str]| {
            ids.iter().map(|id| json!({"id":id,"name":id,"reasoning":false,"input":["text"],"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":8192,"maxTokens":512})).collect::<Vec<_>>()
        };
        serde_json::from_value(json!({"providers":{
            "noli-anthropic":{"api":"anthropic-messages","protocol":"anthropic_messages","models":models(&["primary","secondary"]),"capabilities":{}},
            "noli-codex":{"api":"openai-responses","protocol":"codex_responses","models":models(&["codex"]),"capabilities":{},"allowed_efforts":{"codex":["high"]}}
        },"unavailable":{}})).unwrap()
    }
    fn route(model: &str, fallbacks: &[&str]) -> RoleRoute {
        RoleRoute {
            primary: ModelRef::new(model),
            effort: None,
            fallbacks: fallbacks
                .iter()
                .map(|model| ModelRef::new(*model))
                .collect(),
        }
    }

    #[test]
    fn saved_noli_selectors_name_their_model_after_the_serving_transport_changes() {
        let option = |id: &str| noli_ui_api::ModelOption { id: id.into(), name: id.into(), provider: "OpenAI".into(), context_window: None,
            reasoning: false, thinking_levels: Vec::new(), context_pricing: None, metadata: None, controls: None, strict_tools: None };
        let catalog = noli_ui_api::ModelCatalog { models: vec![option("noli-openai-responses/sol"), option("noli-anthropic/opus")], ..Default::default() };
        let named = |selector: &str| catalog_option(&catalog, selector).map(|model| model.id.as_str());
        // Codex subscriptions no longer serve it; the API-key transport does.
        assert_eq!(named("noli-codex/sol"), Some("noli-openai-responses/sol"));
        assert_eq!(named("noli-role-64656661756c74/opus"), Some("noli-anthropic/opus"));
        assert_eq!(named("noli-anthropic/opus"), Some("noli-anthropic/opus"));
        assert_eq!(named("openai/sol"), None, "other environments' selectors stay exact");
        assert_eq!(named("noli-codex/missing"), None);
    }

    #[test]
    fn judge_choice_has_its_own_managed_model_effort_and_fallbacks() {
        let mut policy = RoutingPolicy::default();
        policy.roles.insert(RoleName::new("default"), route("primary", &["secondary"]));
        policy.roles.insert(RoleName::new("smol"), route("secondary", &[]));
        let mut judge = route("codex", &["primary"]);
        judge.effort = Some(noli_gateway::Effort::High);
        policy.roles.insert(RoleName::new("judge"), judge);
        let actual = overlay(&policy, &catalog(), &ExistingRoutingKeys::default());
        assert_eq!(actual["modelRoles"]["judge"], "noli-codex/codex:high");
        assert_eq!(actual["retry"]["fallbackChains"]["judge"], json!(["noli-anthropic/primary"]));
        assert_eq!(actual["modelRoles"]["default"], "noli-anthropic/primary");
        assert_eq!(actual["modelRoles"]["smol"], "noli-anthropic/secondary");
        policy.roles.remove(&RoleName::new("judge"));
        assert_eq!(overlay(&policy, &catalog(), &ExistingRoutingKeys::default())["modelRoles"]["judge"], "noli-anthropic/primary");
    }

    #[test]
    fn role_defaults_and_disabled_explicit_efforts_use_safe_auto_without_canonical_auto() {
        let mut catalog = catalog();
        catalog.providers.get_mut("noli-anthropic").unwrap().allowed_efforts.insert("primary".into(), vec![noli_gateway::Effort::Low]);
        let mut policy = RoutingPolicy::default();
        policy.roles.insert(RoleName::new("default"), route("primary", &[]));
        policy.default_effort = "low".into();
        let actual = overlay(&policy, &catalog, &ExistingRoutingKeys::default());
        assert_eq!(actual["modelRoles"]["default"], "noli-anthropic/primary:low");
        policy.default_effort = "high".into();
        assert_eq!(overlay(&policy, &catalog, &ExistingRoutingKeys::default())["modelRoles"]["default"], "noli-anthropic/primary");
        policy.default_effort = "low".into();
        policy.roles.get_mut(&RoleName::new("default")).unwrap().effort = Some(noli_gateway::Effort::High);
        let actual = overlay(&policy, &catalog, &ExistingRoutingKeys::default());
        assert_eq!(actual["modelRoles"]["default"], "noli-anthropic/primary");
        assert_eq!(actual["defaultThinkingLevel"], "auto");
        assert!(!actual["modelRoles"].to_string().contains(":auto"));
    }

    #[test]
    fn managed_overlay_denies_unprojected_noli_provider_names() {
        let existing = ExistingRoutingKeys {
            providers: [
                "noli-shadow".into(),
                "noli-anthropic".into(),
                "openai".into(),
            ]
            .into(),
            ..Default::default()
        };
        let actual = overlay(&RoutingPolicy::default(), &catalog(), &existing);
        assert_eq!(
            actual["disabledProviders"],
            json!(["noli-shadow", "openai"])
        );
        assert_eq!(
            actual["enabledModels"],
            json!(["noli-anthropic/*", "noli-codex/*", "web/*"])
        );
        assert_eq!(actual["enabledProviders"], json!(["noli-anthropic", "noli-codex", "web"]));
    }

    #[test]
    fn managed_overlay_inherits_prescribed_roles_and_neutralizes_imported_custom_roles() {
        let mut policy = RoutingPolicy::default();
        policy.roles.insert(RoleName::new("default"), route("primary", &["codex", "missing", "secondary"]));
        policy.roles.insert(RoleName::new("smol"), route("secondary", &["primary"]));
        policy.roles.insert(RoleName::new("title"), route("missing", &[]));
        policy.roles.insert(RoleName::new("custom"), route("codex", &["primary"]));
        let existing = ExistingRoutingKeys {
            roles: ["legacy".into(), "custom".into()].into(),
            chains: ["legacy".into(), "custom".into()].into(),
            providers: BTreeSet::new(),
        };
        let actual = overlay(&policy, &catalog(), &existing);
        for role in noli_gateway::policy::MODEL_ROLES {
            if role.starts_with("council-") {
                assert!(actual["modelRoles"].get(*role).is_none());
                assert!(actual["retry"]["fallbackChains"].get(*role).is_none());
                continue;
            }
            let fast = matches!(*role, "smol" | "title" | "commit");
            assert_eq!(actual["modelRoles"][role], if fast { "noli-anthropic/secondary" } else { "noli-anthropic/primary" });
            assert_eq!(actual["retry"]["fallbackChains"][role], if fast {
                json!(["noli-anthropic/primary"])
            } else { json!(["noli-codex/codex", "noli-anthropic/secondary"]) });
        }
        for role in ["legacy", "custom"] {
            assert_eq!(actual["modelRoles"][role], "");
            assert_eq!(actual["retry"]["fallbackChains"][role], json!([]));
        }
        let empty = overlay(&RoutingPolicy::default(), &catalog(), &existing);
        assert_eq!(empty["modelRoles"]["legacy"], "");
        assert_eq!(empty["modelRoles"]["custom"], "");
    }

    #[test]
    fn review_inherits_slow_and_council_projects_only_explicit_routes() {
        let mut policy = RoutingPolicy::default();
        policy.roles.insert(RoleName::new("default"), route("primary", &[]));
        policy.roles.insert(RoleName::new("slow"), route("secondary", &["primary"]));
        policy.roles.insert(RoleName::new("council-2"), route("codex", &["secondary"]));
        let actual = overlay(&policy, &catalog(), &ExistingRoutingKeys::default());
        assert_eq!(actual["modelRoles"]["review"], "noli-anthropic/secondary");
        assert_eq!(actual["retry"]["fallbackChains"]["review"], json!(["noli-anthropic/primary"]));
        assert!(actual["modelRoles"].get("council-1").is_none());
        assert!(actual["modelRoles"].get("council-3").is_none());
        assert!(actual["retry"]["fallbackChains"].get("council-1").is_none());
        assert!(actual["retry"]["fallbackChains"].get("council-3").is_none());
        assert_eq!(actual["modelRoles"]["council-2"], "noli-codex/codex");
        assert_eq!(actual["retry"]["fallbackChains"]["council-2"], json!(["noli-anthropic/secondary"]));
    }
    #[test]
    fn review_masked_model_selector_chain_must_not_override_unified_role_fallback() {
        let mut policy = RoutingPolicy::default();
        policy
            .roles
            .insert(RoleName::new("default"), route("primary", &["secondary"]));
        policy
            .roles
            .insert(RoleName::new("smol"), route("secondary", &["codex"]));
        let existing = ExistingRoutingKeys {
            roles: BTreeSet::new(),
            chains: [
                "noli-anthropic/primary",
                "noli-anthropic/primary:high",
                "noli-anthropic/*",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            providers: BTreeSet::new(),
        };
        let projected = overlay(&policy, &catalog(), &existing);
        let chains = &projected["retry"]["fallbackChains"];
        assert_eq!(chains["noli-anthropic/primary"], chains["default"]);
        assert_eq!(chains["noli-anthropic/primary:high"], chains["default"]);
        assert_eq!(chains["noli-anthropic/secondary"], chains["smol"]);
    }
}

#[cfg(test)]
use super::rpc_catalog::fixture;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod integration_tests {
    use super::*;
    use noli_gateway::{AccountStore, Channel, MachineId, ProviderFamily};

    #[tokio::test]
    async fn signed_fleet_favorites_merge_and_project_only_each_hosts_listed_models() {
        use ed25519_dalek::SigningKey;
        use noli_gateway::{policy::{replicate, settings}, replica::{Authority, DesiredValue, Domain, Member, domains, exchange, journal}};
        let a_dir = tempfile::tempdir().unwrap();
        let b_dir = tempfile::tempdir().unwrap();
        let open = |dir: &Path, id: &str| {
            let service = GatewayService::open(dir, Arc::new(crate::secrets::FileStore::new(dir.join("secrets.json")))).unwrap();
            service.initialize_auth(MachineId::new(id)).unwrap();
            service
        };
        let a = open(a_dir.path(), "favorite-a");
        let b = open(b_dir.path(), "favorite-b");
        let a_key = SigningKey::from_bytes(&[61; 32]);
        let b_key = SigningKey::from_bytes(&[62; 32]);
        let authority = |id: &str, key: &SigningKey, peer: &str, peer_key: &SigningKey| Authority {
            group: "favorite-fleet".into(), local_author: id.into(), local_key: key.verifying_key(),
            members: [(peer.into(), Member { transport: peer.into(), author: peer.into(), key: peer_key.verifying_key() })].into(),
        };
        let a_authority = authority("favorite-a", &a_key, "favorite-b", &b_key);
        let b_authority = authority("favorite-b", &b_key, "favorite-a", &a_key);
        for (service, models) in [(&a, vec!["first", "second"]), (&b, vec!["second"])] {
            let row = fixture::account("account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
            service.store().unwrap().upsert(row.clone()).unwrap();
            service.store().unwrap().save_catalog_snapshot(&row.id, tokens::now_ms(),
                Some(models.into_iter().map(fixture::model).collect())).unwrap();
        }
        tokio::task::spawn_blocking(move || {
            let set = |service: &GatewayService, authority: &Authority, signer: &SigningKey, profile: &str, field: &str, desired: DesiredValue| {
                let authority = authority.clone();
                let signer = signer.clone();
                let profile = profile.to_owned();
                let field = field.to_owned();
                service.store().unwrap().write_blocking(move |db| {
                    replicate::append(db, &authority, &signer, profile, field, desired, 1).unwrap();
                    Ok(())
                }).unwrap();
            };
            let send = |from: &GatewayService, sender: &Authority, to: &GatewayService, receiver: &Authority| {
                let known = to.store().unwrap().write_blocking(|db| Ok(journal::frontiers(db).unwrap())).unwrap();
                let accepted: BTreeSet<_> = receiver.members.values().map(|member| member.author.clone())
                    .chain(std::iter::once(receiver.local_author.clone())).collect();
                let accepted = Domain::ALL.into_iter().map(|domain| (domain, accepted.clone())).collect();
                let sender = sender.clone();
                let receiver = receiver.clone();
                let peer = receiver.local_author.clone();
                let author = sender.local_author.clone();
                let page = from.store().unwrap().write_blocking(move |db| {
                    Ok(exchange::page(db, &sender, &peer, &known, &accepted).unwrap())
                }).unwrap();
                to.store().unwrap().write_blocking(move |db| {
                    journal::receive(db, &receiver, &author, &page, 1).unwrap();
                    for id in journal::ready(db, &receiver, Domain::Policy, 256).unwrap() {
                        let op = journal::operation(db, &id).unwrap().unwrap();
                        replicate::validate_operation(&op).unwrap();
                        journal::apply_builtin(db, &receiver, &id).unwrap();
                    }
                    settings::materialize(db, &receiver.local_author, false)?;
                    Ok(())
                }).unwrap();
            };
            // Paired hosts exchange offers before signing: a journal that has
            // heard from no member signs nothing (`journal::signing_paused`).
            for (service, authority) in [(&a, &a_authority), (&b, &b_authority)] {
                let authority = authority.clone();
                service.store().unwrap().write_blocking(move |db| Ok(domains::offer_defaults(db, &authority, 1).unwrap())).unwrap();
            }
            send(&a, &a_authority, &b, &b_authority);
            send(&b, &b_authority, &a, &a_authority);
            // Concurrent selectors have separate signed heads; another host's
            // discovery subset cannot reject a durable preference.
            set(&a, &a_authority, &a_key, "fleet", "/favorite_models/first", DesiredValue::Set(json!(true)));
            set(&b, &b_authority, &b_key, "fleet", "/favorite_models/second", DesiredValue::Set(json!(true)));
            send(&a, &a_authority, &b, &b_authority);
            send(&b, &b_authority, &a, &a_authority);
            assert_eq!(a.effective_policy().unwrap().policy, b.effective_policy().unwrap().policy);
            assert_eq!(picker(&a).favorites, ["noli-anthropic/first", "noli-anthropic/second"]);
            assert_eq!(picker(&b).favorites, ["noli-anthropic/second"]);
            let row = fixture::account("account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
            b.store().unwrap().save_catalog_snapshot(&row.id, tokens::now_ms() + 1,
                Some(vec![fixture::model("first"), fixture::model("second")])).unwrap();
            assert_eq!(picker(&a).favorites, picker(&b).favorites);
            set(&a, &a_authority, &a_key, "machine:favorite-a", "/favorite_models/first", DesiredValue::Set(json!(false)));
            send(&a, &a_authority, &b, &b_authority);
            assert_eq!(picker(&a).favorites, ["noli-anthropic/second"]);
            assert_eq!(picker(&b).favorites, ["noli-anthropic/first", "noli-anthropic/second"]);
            set(&a, &a_authority, &a_key, "machine:favorite-a", "/favorite_models/first", DesiredValue::Default);
            assert_eq!(picker(&a).favorites, ["noli-anthropic/second"]);
            set(&a, &a_authority, &a_key, "machine:favorite-a", "/favorite_models/first", DesiredValue::Inherit);
            send(&a, &a_authority, &b, &b_authority);
            assert_eq!(picker(&a).favorites, picker(&b).favorites);
            for value in [false, true] {
                set(&b, &b_authority, &b_key, "fleet", "/favorite_models/first", DesiredValue::Set(json!(value)));
                send(&b, &b_authority, &a, &a_authority);
                let visible = picker(&a);
                assert_eq!(visible.favorites.contains(&"noli-anthropic/first".into()), value);
                assert!(visible.favorites.contains(&"noli-anthropic/second".into()));
                assert_eq!(visible.favorites, picker(&b).favorites);
            }
            assert!(a.effective_policy().unwrap().policy.models.is_empty());
            assert_eq!(a.effective_policy().unwrap().policy.schedule, RoutingPolicy::default().schedule);
        }).await.unwrap();
    }

    #[tokio::test]
    async fn gateway_picker_and_private_files_share_seeded_unified_policy_without_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let service = GatewayService::open(
            dir.path(),
            Arc::new(crate::secrets::FileStore::new(
                dir.path().join("secrets.json"),
            )),
        )
        .unwrap();
        service
            .initialize_auth(MachineId::new("projection-test"))
            .unwrap();
        let store = service.store().unwrap();
        service
            .replica
            .set(Arc::new(super::super::replica::ReplicaService::new(
                store.clone(),
                Arc::new(
                    crate::native_settings::NativeSettingsStore::open(
                        dir.path(),
                        "projection-test".into(),
                    )
                    .unwrap(),
                ),
                service.cancellation(),
                std::sync::Weak::new(),
            )))
            .unwrap();
        let row = fixture::account("a", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
        store.upsert(row.clone()).unwrap();
        store
            .save_catalog_snapshot(
                &row.id,
                tokens::now_ms(),
                Some(vec![fixture::model("claude")]),
            )
            .unwrap();
        // This fixture owns a fixed catalog; start only its real private listener,
        // not the unrelated discovery/feed workers that replace seeded models.
        let listener = super::super::listener::GatewayListener::start(Default::default(),
            service.tokens.clone(), service.executor.clone(), service.cancellation()).unwrap();
        *service.listener.lock() = Some(listener);
        super::super::routing::refresh(&service).await.unwrap();
        tokio::task::spawn_blocking(move || {
            let visible = picker(&service);
            assert_eq!(visible.models.len(), 1);
            assert_eq!(visible.models[0].id, "noli-anthropic/claude");
            assert!(
                visible
                    .roles
                    .iter()
                    .any(|role| role.name == "default" && role.model == "noli-anthropic/claude")
            );
            assert!(
                visible
                    .roles
                    .iter()
                    .any(|role| role.name == "title" && role.model == "noli-anthropic/claude")
            );
            let files = dir.path().join("bridge");
            std::fs::create_dir(&files).unwrap();
            write(&service, &files, &ExistingRoutingKeys::default()).unwrap();
            let providers: Value = serde_json::from_slice(
                &std::fs::read(files.join("gateway-providers.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(
                providers["providers"]["noli-anthropic"]["api"],
                "anthropic-messages"
            );
            assert_eq!(
                providers["providers"]["noli-anthropic"]["baseUrl"],
                format!("http://{}", service.listener_addr().unwrap())
            );
            assert!(
                providers["providers"]["noli-anthropic"]
                    .get("apiKey")
                    .is_none()
            );
            // Each role provider names the provider it routes to, so the bridge can apply
            // that provider's transport adapter (Codex reasoning-ID restoration).
            let roles: Vec<_> = providers["providers"].as_object().unwrap().iter().filter(|(name, _)| name.starts_with("noli-role-")).collect();
            assert!(!roles.is_empty());
            for (_, role) in roles { assert_eq!(role["route"], "noli-anthropic"); }
            service.shutdown();
        })
        .await
        .unwrap();
    }
    #[tokio::test]
    async fn review_unavailable_picker_must_explain_missing_model_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let service = GatewayService::open(
            dir.path(),
            Arc::new(crate::secrets::FileStore::new(
                dir.path().join("secrets.json"),
            )),
        )
        .unwrap();
        service
            .initialize_auth(MachineId::new("picker-review"))
            .unwrap();
        let store = service.store().unwrap();
        service
            .replica
            .set(Arc::new(super::super::replica::ReplicaService::new(
                store.clone(),
                Arc::new(
                    crate::native_settings::NativeSettingsStore::open(
                        dir.path(),
                        "picker-review".into(),
                    )
                    .unwrap(),
                ),
                service.cancellation(),
                std::sync::Weak::new(),
            )))
            .unwrap();
        let row = fixture::account("a", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
        store.upsert(row.clone()).unwrap();
        let mut model = fixture::model("claude-review");
        model.capabilities.as_mut().unwrap().controls = None;
        store
            .save_catalog_snapshot(&row.id, tokens::now_ms(), Some(vec![model]))
            .unwrap();
        tokio::task::spawn_blocking(move || {
            let (_, projection, _) = snapshot(&service).unwrap();
            assert!(!projection.unavailable.is_empty());
            let visible = picker(&service);
            service.shutdown();
            assert!(visible.models.is_empty());
            let error = visible.error.unwrap();
            assert!(error.contains("waiting for setup"));
            assert!(error.contains("request controls are unavailable"));
            assert!(!error.contains("storage is being restored"));
        })
        .await
        .unwrap();
    }


    #[tokio::test]
    async fn picker_rejects_alias_collisions_and_recovers_valid_models_from_malformed_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let service = GatewayService::open(dir.path(), Arc::new(crate::secrets::FileStore::new(
            dir.path().join("secrets.json")))).unwrap();
        service.initialize_auth(MachineId::new("picker-collision")).unwrap();
        let store = service.store().unwrap().clone();
        let row = fixture::account("a", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
        store.upsert(row.clone()).unwrap();
        store.save_catalog_snapshot(&row.id, tokens::now_ms(),
            Some(vec![fixture::model("claude"), fixture::model("other")])).unwrap();
        let mut policy = RoutingPolicy::default();
        policy.models.insert(noli_gateway::ModelPattern::new("claude"), noli_gateway::ModelRule {
            alias: Some("other".into()), ..Default::default()
        });
        store.set_policy(0, policy).unwrap();
        let error = super::super::rpc_catalog::handle_list(
            &service, noli_ui_api::gateway::PolicyScope::ThisMachine,
        ).await.unwrap_err();
        assert!(matches!(error, crate::runtime::Failure::Other {
            class: noli_ui_api::ErrorClass::Conflict, code: "gateway.catalog_policy", ..
        }));
        tokio::task::spawn_blocking(move || {
            let visible = picker(&service);
            assert!(visible.models.is_empty());
            assert!(visible.error.is_some());
            store.set_policy(1, RoutingPolicy::default()).unwrap();
            let mut malformed = fixture::model("gpt-reserve");
            malformed.capabilities.as_mut().unwrap().efforts = vec![noli_gateway::canonical::Effort::High];
            store.save_catalog_snapshot(&row.id, tokens::now_ms(),
                Some(vec![fixture::model("claude"), malformed])).unwrap();
            let visible = picker(&service);
            assert_eq!(visible.models.len(), 1);
            assert_eq!(visible.models[0].id, "noli-anthropic/claude");
            assert!(visible.error.is_some());
        }).await.unwrap();
    }

    #[tokio::test]
    async fn codex_picker_and_private_provider_projection_preserve_unknown_reported_limits() {
        let dir = tempfile::tempdir().unwrap();
        let service = GatewayService::open(dir.path(), Arc::new(crate::secrets::FileStore::new(
            dir.path().join("secrets.json")))).unwrap();
        service.initialize_auth(MachineId::new("picker-codex")).unwrap();
        let store = service.store().unwrap();
        let row = fixture::account("sub", ProviderFamily::OpenAi, Channel::Subscription);
        store.upsert(row.clone()).unwrap();
        let mut model = fixture::model("gpt-reserve");
        let caps = model.capabilities.as_mut().unwrap();
        caps.context_window = None;
        caps.max_output_tokens = None;
        caps.controls.as_mut().unwrap().max_tokens = false;
        store.save_catalog_snapshot(&row.id, tokens::now_ms(), Some(vec![model])).unwrap();
        service.start();
        tokio::task::spawn_blocking(move || {
            let visible = picker(&service);
            assert_eq!(visible.models.len(), 1);
            assert_eq!(visible.models[0].id, "noli-codex/gpt-reserve");
            assert_eq!(visible.models[0].context_window, None);
            assert!(visible.error.is_none());
            let (_, projection, _) = snapshot(&service).unwrap();
            assert_eq!(projection.providers["noli-codex"].capabilities["gpt-reserve"].max_output_tokens, None);
            let files = dir.path().join("bridge");
            std::fs::create_dir(&files).unwrap();
            write(&service, &files, &ExistingRoutingKeys::default()).unwrap();
            let providers: Value = serde_json::from_slice(
                &std::fs::read(files.join("gateway-providers.json")).unwrap()).unwrap();
            let provider = &providers["providers"]["noli-codex"];
            assert_eq!(provider["api"], "openai-responses");
            assert_eq!(provider["models"][0]["maxTokens"], 16_384);
            assert_eq!(provider["models"][0]["contextWindow"], 128_000);
            service.shutdown();
        }).await.unwrap();
    }
    #[tokio::test]
    async fn prewalk_projection_keeps_thread_fields_independent_and_revision_stable() {
        let dir = tempfile::tempdir().unwrap();
        let service = GatewayService::open(dir.path(), Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json")))).unwrap();
        service.initialize_auth(MachineId::new("prewalk-projection")).unwrap();
        let db = service.store().unwrap().clone();
        let row = fixture::account("a", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
        db.upsert(row.clone()).unwrap();
        db.save_catalog_snapshot(&row.id, tokens::now_ms(), Some(vec![fixture::model("claude")])).unwrap();
        let mut policy = RoutingPolicy::default();
        policy.prewalk.enabled = true;
        policy.prewalk.target = "claude".into();
        db.set_policy(0, policy).unwrap();
        tokio::task::spawn_blocking(move || {
            let bridge = dir.path().join("bridge"); std::fs::create_dir(&bridge).unwrap();
            let read = || serde_json::from_slice::<Value>(&std::fs::read(bridge.join("prewalk.json")).unwrap()).unwrap();
            write_prewalk(&service, &bridge, Some(&noli_ui_api::gateway::policy::PrewalkOverride { enabled: Some(false), target: None }), Some("high")).unwrap();
            let disabled = read();
            assert_eq!(disabled["enabled"], false);
            assert_eq!(disabled["target"], "noli-anthropic/claude");
            let mut changed = db.policy().unwrap().policy;
            changed.schedule = noli_gateway::policy::ScheduleMode::Fastest;
            db.set_policy(1, changed).unwrap();
            write_prewalk(&service, &bridge, Some(&noli_ui_api::gateway::policy::PrewalkOverride { enabled: Some(false), target: None }), Some("low")).unwrap();
            assert_eq!(read()["revision"], disabled["revision"]);
            assert_eq!(read()["thinking"], "low");
            write_prewalk(&service, &bridge, Some(&noli_ui_api::gateway::policy::PrewalkOverride { enabled: None, target: Some("@slow".into()) }), Some("high")).unwrap();
            let inherited = read();
            assert_eq!(inherited["enabled"], true);
            assert_eq!(inherited["target"], "@slow");
            assert_ne!(inherited["revision"], disabled["revision"]);
            write_prewalk(&service, &bridge, Some(&noli_ui_api::gateway::policy::PrewalkOverride { enabled: Some(false), target: Some("unavailable-model".into()) }), None).unwrap();
            assert_eq!(read()["target"], "unavailable-model");
        }).await.unwrap();
    }

    #[tokio::test]
    async fn send_projections_finish_without_waiting_for_writer() {
        use std::{sync::mpsc, time::Duration};
        let dir = tempfile::tempdir().unwrap();
        let service = GatewayService::open(dir.path(), Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json")))).unwrap();
        service.initialize_auth(MachineId::new("writer-free-send")).unwrap();
        let store = service.store().unwrap().clone();
        let row = fixture::account("a", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
        store.upsert(row.clone()).unwrap();
        store.save_catalog_snapshot(&row.id, tokens::now_ms(), Some(vec![fixture::model("claude")])).unwrap();
        let bridge = dir.path().join("bridge");
        std::fs::create_dir(&bridge).unwrap();
        tokio::task::spawn_blocking(move || {
            let (started, entered) = mpsc::channel();
            let (release, proceed) = mpsc::channel();
            let (finished, done) = mpsc::channel();
            std::thread::scope(|scope| {
                scope.spawn(|| store.write_blocking(move |_| {
                    started.send(()).unwrap();
                    proceed.recv_timeout(Duration::from_secs(10)).unwrap();
                    Ok(())
                }).unwrap());
                entered.recv_timeout(Duration::from_secs(10)).unwrap();
                scope.spawn(|| {
                    let visible = picker(&service);
                    assert_eq!(visible.models.len(), 1);
                    write_prewalk(&service, &bridge, None, None).unwrap();
                    crate::auto_model::model_comparison(&service).unwrap();
                    // A second call exercises compile's unchanged generation.
                    assert_eq!(picker(&service).models.len(), 1);
                    finished.send(()).unwrap();
                });
                let result = done.recv_timeout(Duration::from_secs(2));
                release.send(()).unwrap();
                result.unwrap();
            });
        }).await.unwrap();
    }
}
