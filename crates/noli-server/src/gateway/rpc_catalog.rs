//! Scoped settings catalog retains disabled local discovery and per-account sources.
use super::GatewayService;
use crate::runtime::{Failure, Result};
use noli_ui_api::gateway::{Modality, ModelSource, ModelView, PolicyScope};

pub(super) async fn handle_list(service: &GatewayService, scope: PolicyScope) -> Result<Vec<ModelView>> {
    let catalog = service.catalog()?.clone();
    let policy = match scope {
        PolicyScope::Fleet => service.store().map_err(|_| Failure::unavailable("gateway.catalog_unavailable"))?.read(|db| {
            noli_gateway::policy::settings::snapshot_fleet(db).map(|snapshot| snapshot.policy)
        }).await.map_err(|_| Failure::unavailable("gateway.catalog_unavailable"))?,
        PolicyScope::ThisMachine => service.effective_policy()
            .map_err(|_| Failure::unavailable("gateway.catalog_unavailable"))?.policy,
        PolicyScope::Machine(machine) => service.store().map_err(|_| Failure::unavailable("gateway.catalog_unavailable"))?.read(move |db| {
            noli_gateway::policy::settings::snapshot(db, &machine).map(|snapshot| snapshot.policy)
        }).await.map_err(|_| Failure::unavailable("gateway.catalog_unavailable"))?,
    };
    tokio::task::spawn_blocking(move || {
        let snapshot = catalog
            .snapshot_with_policy(&policy, crate::reactor::now_ms())
            .map_err(|error| match error {
                noli_gateway::catalog::CatalogError::Collision(selector) => Failure::conflict(
                    "gateway.catalog_policy",
                    format!("Model settings assign different upstream models to {selector}."),
                ),
                noli_gateway::catalog::CatalogError::InvalidPolicy(reason) => Failure::conflict(
                    "gateway.catalog_policy",
                    format!("Model settings are invalid: {reason}."),
                ),
                _ => Failure::unavailable("gateway.catalog_unavailable"),
            })?;
        let projection = snapshot.projection(&noli_gateway::caller::TokenScope {
            models: None, budget_usd_micros: None, expires_ms: i64::MAX,
        }, crate::reactor::now_ms()).map_err(|_| Failure::unavailable("gateway.catalog_unavailable"))?;
        Ok(snapshot
            .models()
            .into_iter()
            .map(|model| {
                let caps = model.capabilities;
                let mut modalities = vec![Modality::Text];
                if caps.image_in {
                    modalities.push(Modality::Image);
                }
                if caps.file_in {
                    modalities.push(Modality::File);
                }
                if caps.audio_in {
                    modalities.push(Modality::Audio);
                }
                let allowed_reasoning_levels = projection.providers.values()
                    .find_map(|provider| provider.allowed_efforts.get(&model.id))
                    .map(|efforts| efforts.iter().map(ToString::to_string).collect())
                    .unwrap_or_default();
                ModelView {
                    metadata: metadata_view(caps.metadata.as_ref()),
                    controls: controls_view(caps.controls),
                    strict_tools: caps.strict_tools,
                    max_output_tokens: caps.max_output_tokens,
                    context_pricing: snapshot.context_pricing(&model.id).map(|value| noli_ui_api::gateway::catalog::ContextPricing {
                        above_tokens: value.above_tokens, source: value.source,
                        fetched_ms: value.fetched_ms, stale: value.stale,
                        provenance: value.provenance.into(), pricing: value.pricing.into(),
                    }),
                    id: model.id,
                    name: model.name,
                    provider_label: noli_gateway::catalog::resolve::provider_label(model.family)
                        .into(),
                    context: caps.context_window.unwrap_or(0),
                    modalities,
                    reasoning_levels: model.supported_efforts.into_iter().map(|e| e.to_string()).collect(),
                    allowed_reasoning_levels,
                    accounts: model.accounts,
                    enabled: model.enabled,
                    sources: model.sources.into_iter().map(|source| ModelSource {
                        account_id: source.account_id.to_string(),
                        provider: source.provider,
                        label: source.label,
                        enabled: source.enabled,
                        available: source.available,
                        unavailable_reason: source.unavailable_reason,
                        channel: source.channel,
                        upstream_model: source.upstream_model,
                        context_window: source.capabilities.context_window,
                        max_output_tokens: source.capabilities.max_output_tokens,
                        metadata: metadata_view(source.capabilities.metadata.as_ref()),
                        controls: controls_view(source.capabilities.controls),
                        strict_tools: source.capabilities.strict_tools,
                    }).collect(),
                    stale: model.stale,
                    status: if !model.enabled {
                        "Disabled".into()
                    } else if model.available {
                        "Ready".into()
                    } else {
                        model.unavailable_reason.map_or_else(
                            || "Not available yet".into(),
                            |reason| format!("Not available yet: {reason}"),
                        )
                    },
                }
            })
            .collect())
    })
    .await
    .map_err(|_| Failure::unavailable("gateway.catalog_unavailable"))?
}

pub(super) fn metadata_view(value: Option<&noli_gateway::provider::ModelMetadata>) -> Option<noli_ui_api::gateway::catalog::ModelMetadata> {
    value.map(|value| noli_ui_api::gateway::catalog::ModelMetadata {
        description: value.description.clone(), aliases: value.aliases.clone(), variant_of: value.variant_of.clone(),
        default_effort: value.default_effort.map(|effort| effort.to_string()),
        max_context_window: value.max_context_window,
        service_tiers: value.service_tiers.as_ref().map(|tiers| tiers.iter().map(|tier| noli_ui_api::gateway::catalog::ModelServiceTier {
            id: tier.id.clone(), name: tier.name.clone(), description: tier.description.clone(),
        }).collect()),
        cyber_programs: value.cyber_programs.clone(), prefer_websockets: value.prefer_websockets,
        use_responses_lite: value.use_responses_lite, tool_mode: value.tool_mode.clone(),
        visibility: value.visibility.clone(), priority: value.priority,
    })
}

pub(super) fn controls_view(value: Option<noli_gateway::provider::ModelControls>) -> Option<noli_ui_api::gateway::catalog::ModelControls> {
    value.map(|value| noli_ui_api::gateway::catalog::ModelControls {
        max_tokens: value.max_tokens, temperature: value.temperature, top_p: value.top_p,
        stop: value.stop, service_tier: value.service_tier,
    })
}

#[cfg(test)]
#[path = "../../../noli-gateway/tests/support/catalog.rs"]
pub(super) mod fixture;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use noli_gateway::{AccountStore, Channel, ProviderFamily};
    use std::sync::Arc;

    #[tokio::test]
    async fn authoritative_metadata_rpc_and_native_manifest() {
        use noli_gateway::provider::{ModelControls, ModelMetadata};
        use serde_json::{Value, json};
        let row = |tiers: Value, programs: Value| {
            let mut model = fixture::model("gpt-6.1-sol");
            model.display_name = Some("Sol".into());
            let caps = model.capabilities.as_mut().unwrap();
            caps.context_window = Some(272000);
            caps.max_output_tokens = Some(128000);
            caps.reasoning = true;
            caps.efforts = vec![noli_gateway::Effort::Low, noli_gateway::Effort::High];
            caps.effort_mapping = Some(noli_gateway::translate::effort::EffortMapping { levels: caps.efforts.iter()
                .map(|effort| (*effort, noli_gateway::translate::effort::EffortEncoding::Level(*effort))).collect(), budget_range: None });
            caps.strict_tools = Some(true);
            caps.controls = Some(ModelControls { service_tier: true, ..Default::default() });
            caps.metadata = Some(ModelMetadata {
                description: Some("Authoritative account discovery, not a synthesized model blurb.".into()),
                max_context_window: Some(872000), default_effort: Some(noli_gateway::Effort::High),
                prefer_websockets: Some(true), use_responses_lite: Some(false),
                aliases: Some(vec!["sol-current".into()]), variant_of: Some("sol-family".into()),
                visibility: Some("list".into()), priority: Some(4),
                service_tiers: Some(serde_json::from_value(tiers).unwrap()),
                cyber_programs: Some(serde_json::from_value(programs).unwrap()),
                ..Default::default()
            });
            model
        };
        let rows = [
            row(json!([{"id":"priority","name":"Fast","description":"Account-advertised tier."},{"id":"ultrafast","name":"Ultra"}]), json!(["daybreak_blue"])),
            row(json!([{"id":"priority","name":"Fast","description":"Account-advertised tier."}]), json!([])),
            row(json!([]), json!([])),
        ];
        let dir = tempfile::tempdir().unwrap();
        let service = GatewayService::open(dir.path(), Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json")))).unwrap();
        service.initialize_auth(noli_gateway::MachineId::new("metadata-smoke")).unwrap();
        let db = service.store().unwrap();
        for (id, model) in ["a", "b", "disabled"].into_iter().zip(rows) {
            let mut account = fixture::account(id, ProviderFamily::OpenAi, Channel::Subscription);
            account.label = match id { "a" => "Research account", "b" => "Personal account", _ => "Disabled account" }.into();
            db.upsert(account.clone()).unwrap();
            db.save_catalog_snapshot(&account.id, crate::reactor::now_ms(), Some(vec![model])).unwrap();
        }
        let catalog = service.catalog().unwrap().clone();
        catalog.replace(fixture::MockAdapter::new(ProviderFamily::OpenAi, noli_gateway::WireProtocol::CodexResponses, vec![]));
        let mut policy = noli_gateway::RoutingPolicy::default();
        policy.accounts.insert(noli_gateway::AccountId::new("disabled"), noli_gateway::AccountRule { enabled:false, ..Default::default() });
        db.set_policy(0, policy).unwrap();
        let response = super::super::rpc::handle(&service, noli_ui_api::gateway::GatewayRequest::CatalogList { scope: PolicyScope::ThisMachine }).await.unwrap();
        let noli_ui_api::gateway::GatewayResponse::CatalogList(rows) = response else { unreachable!() };
        assert_eq!(rows.len(), 1);
        let model = &rows[0];
        assert_eq!(model.metadata.as_ref().unwrap().service_tiers.as_ref().unwrap().iter().map(|tier| tier.id.as_str()).collect::<Vec<_>>(), ["priority"]);
        assert_eq!(model.sources[0].metadata.as_ref().unwrap().service_tiers.as_ref().unwrap().len(), 2);
        assert_eq!(model.sources[2].metadata.as_ref().unwrap().service_tiers, Some(vec![]));
        assert!(!model.sources[2].enabled);
        assert!(!model.controls.as_ref().unwrap().max_tokens);
        assert_eq!(model.strict_tools, Some(true));
        let projection = catalog.snapshot(crate::reactor::now_ms()).unwrap().projection(&fixture::scope(None), crate::reactor::now_ms()).unwrap();
        assert_eq!(projection.providers["noli-codex"].native_metadata["gpt-6.1-sol"].service_tiers, Some(vec!["priority".into()]));
    }

    #[tokio::test]
    async fn catalog_rpc_reads_discovered_models_and_policy_without_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let service = GatewayService::open(
            dir.path(),
            Arc::new(crate::secrets::FileStore::new(
                dir.path().join("secrets.json"),
            )),
        )
        .unwrap();
        service
            .initialize_auth(noli_gateway::MachineId::new("test"))
            .unwrap();
        let db = service.store().unwrap();
        let row = fixture::account("a", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
        db.upsert(row.clone()).unwrap();
        db.save_catalog_snapshot(
            &row.id,
            crate::reactor::now_ms(),
            Some(vec![fixture::model("claude")]),
        )
        .unwrap();
        let response = crate::gateway::rpc::handle(
            &service,
            noli_ui_api::gateway::GatewayRequest::CatalogList { scope: PolicyScope::ThisMachine },
        )
        .await
        .unwrap();
        let noli_ui_api::gateway::GatewayResponse::CatalogList(models) = response else {
            unreachable!()
        };
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "claude");
        assert_eq!(models[0].provider_label, "Anthropic");
        assert!(models[0].enabled);
        assert_eq!(models[0].sources.len(), 1);
        assert_eq!(models[0].sources[0].account_id, "a");
        assert_eq!(models[0].sources[0].provider, "anthropic");
        assert_eq!(models[0].sources[0].channel, "API key");
        assert_eq!(models[0].sources[0].upstream_model, "claude");
        assert!(models[0].sources[0].enabled && models[0].sources[0].available);
        assert_eq!(models[0].context, 200_000);
        assert_eq!(models[0].modalities, [Modality::Text, Modality::Image]);
        assert!(!models[0].stale);
        assert_eq!(models[0].status, "Ready");
        // Claude's catalog is built in, not fetched: a failed snapshot never
        // ages it (listed providers' staleness: noli-gateway tests/catalog.rs).
        db.save_catalog_snapshot(&row.id, crate::reactor::now_ms(), None)
            .unwrap();
        assert!(!handle_list(&service, PolicyScope::ThisMachine).await.unwrap()[0].stale);
        let mut unknown = fixture::model("claude");
        unknown.capabilities.as_mut().unwrap().controls = None;
        db.save_catalog_snapshot(&row.id, crate::reactor::now_ms(), Some(vec![unknown]))
            .unwrap();
        let mut policy = noli_gateway::RoutingPolicy::default();
        policy.models.insert(
            noli_gateway::ModelPattern::new("*"),
            noli_gateway::ModelRule {
                hidden: true,
                ..Default::default()
            },
        );
        db.set_policy(0, policy).unwrap();
        let models = handle_list(&service, PolicyScope::ThisMachine).await.unwrap();
        assert_eq!(models.len(), 1);
        assert!(!models[0].enabled);
        assert!(!models[0].sources[0].enabled);
        assert_eq!(models[0].status, "Disabled");
    }

    #[tokio::test]
    async fn initialized_auth_shares_each_adapter_with_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let service = GatewayService::open(
            dir.path(),
            Arc::new(crate::secrets::FileStore::new(
                dir.path().join("secrets.json"),
            )),
        )
        .unwrap();
        service
            .initialize_auth(noli_gateway::MachineId::new("test"))
            .unwrap();
        let auth = service.auth().unwrap();
        let database = service.store().unwrap();
        for (id, family, model) in [
            ("openai", ProviderFamily::OpenAi, "gpt-5.4"),
            ("gemini", ProviderFamily::Gemini, "gemini-2.5-flash"),
            ("claude", ProviderFamily::Anthropic, "claude-sonnet-4-5"),
        ] {
            let row = fixture::account(id, family, Channel::ApiKey { workspace_id: None });
            database.upsert(row.clone()).unwrap();
            database
                .save_catalog_snapshot(
                    &row.id,
                    crate::reactor::now_ms(),
                    Some(vec![noli_gateway::DiscoveredModel {
                        id: model.into(),
                        display_name: None,
                        capabilities: None,
                    }]),
                )
                .unwrap();
        }
        let snapshot = service
            .catalog()
            .unwrap()
            .snapshot(crate::reactor::now_ms())
            .unwrap();
        let models = snapshot.models();
        assert_eq!(models.len(), 3);
        assert!(models.iter().all(|model| model.available));
        // Re-registering the same family proves catalog holds the adapters,
        // not an unrelated second discovery registry.
        assert!(
            auth.register_catalog_adapters(service.catalog().unwrap())
                .is_err()
        );
    }

    #[tokio::test]
    async fn fleet_catalog_ignores_machine_model_disables_and_keeps_disabled_sources() {
        use noli_ui_api::gateway::PolicyEdit;
        let dir = tempfile::tempdir().unwrap();
        let service = GatewayService::open(dir.path(), Arc::new(crate::secrets::FileStore::new(
            dir.path().join("secrets.json")))).unwrap();
        service.initialize_auth(noli_gateway::MachineId::new("catalog-scope")).unwrap();
        service.replica.set(Arc::new(super::super::replica::ReplicaService::new(
            service.store().unwrap().clone(),
            Arc::new(crate::native_settings::NativeSettingsStore::open(
                dir.path(), "catalog-scope".into()).unwrap()),
            service.cancellation(), std::sync::Weak::new(),
        ))).unwrap();
        let db = service.store().unwrap();
        for id in ["a", "b"] {
            let row = fixture::account(id, ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
            db.upsert(row.clone()).unwrap();
            db.save_catalog_snapshot(&row.id, crate::reactor::now_ms(),
                Some(vec![fixture::model("shared")])).unwrap();
        }
        let revision = service.effective_policy().unwrap().revision;
        let fleet = super::super::rpc_policy::handle_set(&service, revision, PolicyScope::Fleet,
            PolicyEdit::Set { field: "models/account:a~1shared".into(),
                value: serde_json::to_value(noli_gateway::ModelRule {
                    hidden: true, ..Default::default()
                }).unwrap() }).await.unwrap();
        let fleet_rows = handle_list(&service, PolicyScope::Fleet).await.unwrap();
        assert_eq!(fleet_rows.len(), 1);
        assert!(fleet_rows[0].enabled);
        assert_eq!(fleet_rows[0].sources.iter().map(|source| source.enabled).collect::<Vec<_>>(),
            [false, true]);
        super::super::rpc_policy::handle_set(&service, fleet.revision, PolicyScope::ThisMachine,
            PolicyEdit::Set { field: "models/anthropic~1*".into(),
                value: serde_json::to_value(noli_gateway::ModelRule {
                    hidden: true, ..Default::default()
                }).unwrap() }).await.unwrap();
        let local = handle_list(&service, PolicyScope::ThisMachine).await.unwrap();
        assert_eq!(local.len(), 1);
        assert!(!local[0].enabled);
        assert!(local[0].sources.iter().all(|source| !source.enabled));
        assert_eq!(local[0].status, "Disabled");
        assert_eq!(handle_list(&service, PolicyScope::Fleet).await.unwrap(), fleet_rows);
        assert_eq!(handle_list(&service, PolicyScope::Machine("catalog-scope".into())).await.unwrap(), local);
        let snapshot = service.catalog().unwrap().snapshot(crate::reactor::now_ms()).unwrap();
        assert!(snapshot.resolve("shared", &fixture::scope(None), crate::reactor::now_ms()).is_err());
        assert!(snapshot.projection(&fixture::scope(None), crate::reactor::now_ms()).unwrap().providers.is_empty());
    }
}
