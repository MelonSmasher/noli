#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "support/catalog.rs"]
mod fixture;
use std::sync::Arc;
use bytes::Bytes;
use noli_gateway::*;
use noli_gateway::catalog::CatalogStore;
use noli_gateway::ledger::store::GatewayStore;
use noli_gateway::provider::{ModelMetadata, ModelServiceTier, ModelControls};
use serde_json::{Value, json};

fn payload(tiers: Option<Value>, programs: Option<Value>) -> DiscoveredModel {
    let mut model = fixture::model("gpt-6.1-sol");
    model.display_name = Some("Sol · account discovery".into());
    let caps = model.capabilities.as_mut().unwrap();
    caps.context_window = Some(272000);
    caps.max_output_tokens = Some(128000);
    caps.efforts = vec![Effort::Low, Effort::High];
    caps.reasoning = true;
    caps.effort_mapping = Some(noli_gateway::translate::effort::EffortMapping { levels: caps.efforts.iter()
        .map(|effort| (*effort, noli_gateway::translate::effort::EffortEncoding::Level(*effort))).collect(), budget_range: None });
    caps.strict_tools = Some(true);
    caps.controls = Some(ModelControls { service_tier: true, ..Default::default() });
    caps.metadata = Some(ModelMetadata {
        description: Some("A provider-supplied description.".into()),
        max_context_window: Some(872000), default_effort: Some(Effort::High),
        prefer_websockets: Some(true), use_responses_lite: Some(false),
        aliases: Some(vec!["sol-current".into()]), variant_of: Some("sol-family".into()),
        visibility: Some("list".into()), priority: Some(4),
        service_tiers: tiers.map(|value| serde_json::from_value(value).unwrap()),
        cyber_programs: programs.map(|value| serde_json::from_value(value).unwrap()),
        ..Default::default()
    });
    model
}
fn adapter() -> Arc<fixture::MockAdapter> {
    fixture::MockAdapter::new(ProviderFamily::OpenAi, WireProtocol::CodexResponses, vec![])
}

#[test]
fn account_advertisements_survive_persistence_and_safe_native_projection() {
    let first = payload(Some(json!([{"id":"priority","name":"Fast","description":"Included usage multiplier, not API dollars."},{"id":"ultrafast","name":"Ultra"}])), Some(json!(["daybreak_blue"])));
    let second = payload(Some(json!([{"id":"priority","name":"Fast","description":"Included usage multiplier, not API dollars."}])), Some(json!([])));
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(GatewayStore::open(dir.path().join("gateway.db")).unwrap());
    for (id, model) in [("a", first), ("b", second)] {
        let account = fixture::account(id, ProviderFamily::OpenAi, Channel::Subscription);
        db.upsert(account.clone()).unwrap();
        db.save_catalog_snapshot(&account.id, 1000, Some(vec![model])).unwrap();
    }
    let store = Arc::new(CatalogStore::new(db.clone()));
    store.register(adapter()).unwrap();
    let persisted = db.catalog_snapshot(&AccountId::new("a")).unwrap().unwrap();
    let reopened = GatewayStore::open(dir.path().join("gateway.db")).unwrap();
    assert_eq!(reopened.catalog_snapshot(&AccountId::new("a")).unwrap().unwrap(), persisted);
    let metadata = persisted.models[0].capabilities.as_ref().unwrap().metadata.as_ref().unwrap();
    assert_eq!(metadata.service_tiers.as_ref().unwrap().len(), 2);
    assert_eq!(metadata.cyber_programs.as_ref().unwrap(), &["daybreak_blue"]);
    assert_eq!(metadata.max_context_window, Some(872000));
    let snapshot = store.snapshot(1001).unwrap();
    let models = snapshot.models();
    assert_eq!(models.len(), 1);
    let shared = models[0].capabilities.metadata.as_ref().unwrap();
    assert_eq!(shared.service_tiers.as_ref().unwrap().iter().map(|tier| tier.id.as_str()).collect::<Vec<_>>(), ["priority"]);
    assert_eq!(shared.cyber_programs, Some(vec![]));
    assert_eq!(models[0].sources[0].capabilities.metadata.as_ref().unwrap().service_tiers.as_ref().unwrap().len(), 2);
    let projection = snapshot.projection(&fixture::scope(None), 1001).unwrap();
    let projected = &projection.providers["noli-codex"];
    let native = &projected.native_metadata["gpt-6.1-sol"];
    assert_eq!(native.service_tiers, Some(vec!["priority".into()]));
    assert_eq!(native.use_responses_lite, Some(false));
    assert_eq!(native.pricing_status.as_deref(), Some("unknown"));
    assert_eq!(native.max_context_window, Some(872000));
    assert_eq!(projected.models[0].thinking.as_ref().unwrap().default_level, Some(Effort::High));
    // Subscription rows are capped at the API premium tier too, as OMP caps its own Codex rows.
    let tier = noli_gateway::catalog::list::LongContextCost { input_threshold: 272_000, ..Default::default() };
    assert_eq!(projected.models[0].cost, noli_gateway::catalog::list::ModelCost { long_context: Some(tier), ..Default::default() });
    assert!(projected.models[0].context_window <= 272_000);
    assert_eq!(projected.models[0].compat.as_ref().unwrap().supports_strict_mode, Some(true));
    let routes = snapshot.resolve("gpt-6.1-sol", &fixture::scope(None), 1001).unwrap();
    let request = Bytes::from_static(br#"{"model":"gpt-6.1-sol","input":"synthetic","service_tier":"ultrafast"}"#);
    assert!(routes[0].translate_request(WireProtocol::CodexResponses, request.clone(), None).is_ok());
    assert!(matches!(routes[1].translate_request(WireProtocol::CodexResponses, request, None), Err(GatewayError::Capability { .. })));
    let cyber = Bytes::from_static(br#"{"model":"gpt-6.1-sol","input":"synthetic","access_programs":{"cyber":"daybreak_blue"}}"#);
    assert!(routes[0].translate_request(WireProtocol::CodexResponses, cyber.clone(), None).is_ok());
    assert!(routes[1].translate_request(WireProtocol::CodexResponses, cyber, None).is_err());
    // Descriptive upstream aliases are never silently granted routing authority.
    assert!(snapshot.resolve("sol-current", &fixture::scope(None), 1001).is_err());
}

#[test]
fn unknown_and_known_empty_tier_lists_stay_distinct_and_disabled_sources_do_not_widen() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(GatewayStore::open(dir.path().join("gateway.db")).unwrap());
    for (id, tiers) in [("a", Some(json!([]))), ("b", None), ("disabled", Some(json!([{"id":"ultrafast"}])))] {
        let account = fixture::account(id, ProviderFamily::OpenAi, Channel::Subscription);
        db.upsert(account.clone()).unwrap();
        db.save_catalog_snapshot(&account.id, 1000, Some(vec![payload(tiers, None)])).unwrap();
    }
    let store = Arc::new(CatalogStore::new(db.clone()));
    store.register(adapter()).unwrap();
    let mut policy = RoutingPolicy::default();
    policy.accounts.insert(AccountId::new("disabled"), AccountRule { enabled: false, ..Default::default() });
    let snapshot = store.snapshot_with_policy(&policy, 1001).unwrap();
    let model = &snapshot.models()[0];
    assert_eq!(model.sources.len(), 3);
    assert!(!model.sources[2].enabled);
    assert_eq!(model.sources[0].capabilities.metadata.as_ref().unwrap().service_tiers, Some(vec![]));
    assert_eq!(model.sources[1].capabilities.metadata.as_ref().unwrap().service_tiers, None);
    assert_eq!(model.capabilities.metadata.as_ref().unwrap().service_tiers, None);
    let projection = snapshot.projection(&fixture::scope(None), 1001).unwrap();
    assert_eq!(projection.providers["noli-codex"].native_metadata["gpt-6.1-sol"].service_tiers, None);
    let routes = snapshot.resolve("gpt-6.1-sol", &fixture::scope(None), 1001).unwrap();
    let priority = Bytes::from_static(br#"{"model":"gpt-6.1-sol","input":"synthetic","service_tier":"priority"}"#);
    assert!(routes[0].translate_request(WireProtocol::CodexResponses, priority.clone(), None).is_err());
    assert!(routes[1].translate_request(WireProtocol::CodexResponses, priority, None).is_ok());
}

// #340: every Codex subscription model began reporting `code_mode_only`
// (shape observed 2026-10-22: no max_output_tokens, Responses Lite). Treating
// that as "no function tools" excluded each one as "model limits are
// unavailable", so OpenAI vanished from managed OMP.
#[test]
fn native_codex_tool_modes_keep_tools_and_reach_managed_omp() {
    for tool_mode in ["direct", "code_mode_only"] {
    let mut advertised = payload(None, None);
    let caps = advertised.capabilities.as_mut().unwrap();
    caps.context_window = Some(500000);
    caps.max_output_tokens = None;
    caps.efforts = vec![Effort::Low, Effort::Max];
    caps.effort_mapping = Some(noli_gateway::translate::effort::EffortMapping { levels: caps.efforts.iter()
        .map(|effort| (*effort, noli_gateway::translate::effort::EffortEncoding::Level(*effort))).collect(), budget_range: None });
    let metadata = caps.metadata.as_mut().unwrap();
    metadata.default_effort = Some(Effort::Low);
    metadata.use_responses_lite = Some(tool_mode == "code_mode_only");
    metadata.tool_mode = Some(tool_mode.into());
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(GatewayStore::open(dir.path().join("gateway.db")).unwrap());
    db.upsert(fixture::account("a", ProviderFamily::OpenAi, Channel::Subscription)).unwrap();
    db.save_catalog_snapshot(&AccountId::new("a"), 1000, Some(vec![advertised])).unwrap();
    let store = Arc::new(CatalogStore::new(db.clone()));
    store.register(adapter()).unwrap();
    let snapshot = store.snapshot(1001).unwrap();
    let projection = snapshot.projection(&fixture::scope(None), 1001).unwrap();
    assert!(projection.unavailable.is_empty(), "{:?}", projection.unavailable);
    let provider = &projection.providers["noli-codex"];
    assert_eq!(provider.models.iter().map(|model| model.id.as_str()).collect::<Vec<_>>(), ["gpt-6.1-sol"]);
    assert_eq!(provider.models[0].supports_tools, Some(true));
    assert!(provider.capabilities["gpt-6.1-sol"].tools);
    assert_eq!(provider.native_metadata["gpt-6.1-sol"].tool_mode.as_deref(), Some(tool_mode), "OMP still sees the mode");
    assert_eq!(provider.native_metadata["gpt-6.1-sol"].use_responses_lite, Some(tool_mode == "code_mode_only"));
    }
}

#[test]
fn persisted_metadata_validation_rejects_ambiguous_identifiers_and_fabricated_strict_support() {
    let mut caps = fixture::caps();
    caps.metadata = Some(ModelMetadata { service_tiers: Some(vec![
        ModelServiceTier { id: "priority".into(), ..Default::default() },
        ModelServiceTier { id: "priority".into(), ..Default::default() },
    ]), ..Default::default() });
    assert!(noli_gateway::catalog::resolve::validate_capabilities(&caps).is_err());
    caps.metadata = Some(ModelMetadata { aliases: Some(vec!["duplicate".into(), "duplicate".into()]), ..Default::default() });
    assert!(noli_gateway::catalog::resolve::validate_capabilities(&caps).is_err());
    caps.metadata = None;
    caps.tools = false;
    caps.strict_tools = Some(true);
    assert!(noli_gateway::catalog::resolve::validate_capabilities(&caps).is_err());
}

#[test]
fn policy_alias_collisions_and_api_equivalent_price_provenance_remain_exact() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let store = CatalogStore::new(db.clone());
    store.register(fixture::MockAdapter::new(ProviderFamily::OpenAi, WireProtocol::OpenAiResponses, vec![])).unwrap();
    let account = fixture::account("subscription", ProviderFamily::OpenAi, Channel::Subscription);
    db.upsert(account.clone()).unwrap();
    let mut actual = fixture::model("gpt-6.1-sol");
    actual.capabilities.as_mut().unwrap().metadata = Some(ModelMetadata {
        aliases: Some(vec!["advisory-only".into()]), variant_of: Some("gpt-6-sol".into()), ..Default::default()
    });
    db.save_catalog_snapshot(&account.id, 1000, Some(vec![actual, fixture::model("other")])).unwrap();
    let mut policy = RoutingPolicy::default();
    policy.models.insert(ModelPattern::new("gpt-6.1-sol"), ModelRule { alias: Some("friendly".into()), ..Default::default() });
    let snapshot = store.snapshot_with_policy(&policy, 1001).unwrap();
    assert_eq!(snapshot.resolve("friendly", &fixture::scope(None), 1001).unwrap()[0].upstream_model, "gpt-6.1-sol");
    assert!(snapshot.resolve("advisory-only", &fixture::scope(None), 1001).is_err());
    assert_eq!(snapshot.context_pricing("friendly"), snapshot.context_pricing("gpt-6.1-sol"));
    let projection = snapshot.projection(&fixture::scope(None), 1001).unwrap();
    // Tier boundaries are projected; money stays with the gateway ledger.
    assert!(projection.providers.values().flat_map(|provider| &provider.models).all(|model| {
        let mut rates = model.cost.clone();
        let tier = rates.long_context.take();
        rates == noli_gateway::catalog::list::ModelCost::default() && tier.is_none_or(|tier| tier
            == noli_gateway::catalog::list::LongContextCost { input_threshold: tier.input_threshold, ..Default::default() })
    }));
    policy.models.insert(ModelPattern::new("other"), ModelRule { alias: Some("friendly".into()), ..Default::default() });
    assert!(matches!(store.snapshot_with_policy(&policy, 1001), Err(noli_gateway::catalog::CatalogError::Collision(selector)) if selector == "friendly"));
}

#[test]
fn strict_account_collapse_preserves_unknown_and_explicit_false() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let store = CatalogStore::new(db.clone());
    store.register(fixture::MockAdapter::new(ProviderFamily::OpenAi, WireProtocol::OpenAiResponses, vec![])).unwrap();
    for (id, support) in [("affirmative", Some(true)), ("unknown", None)] {
        let account = fixture::account(id, ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None });
        db.upsert(account.clone()).unwrap();
        let mut model = fixture::model("same-model");
        model.capabilities.as_mut().unwrap().strict_tools = support;
        db.save_catalog_snapshot(&account.id, 1000, Some(vec![model])).unwrap();
    }
    let snapshot = store.snapshot(1001).unwrap();
    assert_eq!(snapshot.models()[0].capabilities.strict_tools, None);
    let projected = snapshot.projection(&fixture::scope(None), 1001).unwrap();
    assert_eq!(projected.providers["noli-openai-responses"].models[0].compat.as_ref().unwrap().supports_strict_mode, None);
    let mut unsupported = fixture::model("same-model");
    unsupported.capabilities.as_mut().unwrap().strict_tools = Some(false);
    db.save_catalog_snapshot(&AccountId::new("unknown"), 1000, Some(vec![unsupported])).unwrap();
    assert_eq!(store.snapshot(1001).unwrap().models()[0].capabilities.strict_tools, Some(false));
}

#[test]
fn source_false_and_hidden_advertisements_stay_unavailable() {
    let mut subscription = payload(Some(json!([])), None);
    let caps = subscription.capabilities.as_mut().unwrap();
    caps.strict_tools = Some(false);
    caps.metadata.as_mut().unwrap().visibility = Some("Hidden".into());
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = fixture::account("hidden", ProviderFamily::OpenAi, Channel::Subscription);
    db.upsert(account.clone()).unwrap();
    db.save_catalog_snapshot(&account.id, 1000, Some(vec![subscription])).unwrap();
    let store = CatalogStore::new(db);
    store.register(adapter()).unwrap();
    let snapshot = store.snapshot(1001).unwrap();
    assert!(!snapshot.models()[0].available);
    assert_eq!(snapshot.models()[0].sources[0].capabilities.strict_tools, Some(false));
    assert!(snapshot.models()[0].unavailable_reason.as_ref().unwrap().contains("hidden"));
    assert!(snapshot.projection(&fixture::scope(None), 1001).unwrap().providers.is_empty());
}

#[test]
fn replicated_metadata_rejects_secret_fields_at_each_nested_boundary() {
    let valid = json!({"description":"Public description","service_tiers":[{"id":"priority","name":"Fast"}]});
    assert!(serde_json::from_value::<ModelMetadata>(valid.clone()).is_ok());
    for path in ["", "/service_tiers/0"] {
        let mut forged = valid.clone();
        forged.pointer_mut(path).unwrap().as_object_mut().unwrap().insert("access_token".into(), json!("synthetic-not-secret"));
        assert!(serde_json::from_value::<ModelMetadata>(forged).is_err(), "{path}");
    }
}

#[tokio::test]
#[ignore = "requires Bun and explicit official NOLI_OMP_SDK_ROOT; credential-free native RPC/loopback"]
async fn managed_codex_boundary_steering_survives_native_prewalk() {
    use std::{path::PathBuf, process::Stdio, time::Duration};
    use tokio::io::AsyncWriteExt;

    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let catalog = CatalogStore::new(db.clone());
    for (id, family, channel, protocol, model) in [
        ("planning", ProviderFamily::OpenAi, Channel::Subscription, WireProtocol::CodexResponses, "gpt-6.1-sol"),
        ("implementation", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None }, WireProtocol::AnthropicMessages, "claude-opus-5-5"),
    ] {
        let account = fixture::account(id, family, channel);
        db.upsert(account.clone()).unwrap();
        db.save_catalog_snapshot(&account.id, 1000, Some(vec![fixture::model(model)])).unwrap();
        catalog.register(fixture::MockAdapter::new(family, protocol, vec![])).unwrap();
    }
    let projection = catalog.snapshot(1001).unwrap().projection(&fixture::scope(None), 1001).unwrap();
    let sdk = std::env::var_os("NOLI_OMP_SDK_ROOT").expect("explicit official SDK required");
    let mut child = tokio::process::Command::new("bun")
        .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/support/codex_boundary_prewalk.ts"))
        .arg(sdk).env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .kill_on_drop(true).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(&serde_json::to_vec(&projection).unwrap()).await.unwrap();
    drop(stdin);
    let output = tokio::time::timeout(Duration::from_secs(120), child.wait_with_output()).await.unwrap().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let proof: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(proof["proof"], "CODEX_BOUNDARY_PREWALK_OK");
    println!("{}", String::from_utf8_lossy(&output.stdout).trim());
}
