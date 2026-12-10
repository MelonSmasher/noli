#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "support/catalog.rs"]
mod support;
use support::*;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use noli_gateway::catalog::{CapabilityOverrides, CatalogError, CatalogStore, DiscoveryWorker};
use noli_gateway::ledger::store::GatewayStore;
use noli_gateway::provider::ModelControls;
use noli_gateway::translate::effort::{EffortEncoding, EffortMapping};
use noli_gateway::*;
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn setup() -> (
    tempfile::TempDir,
    Arc<GatewayStore>,
    Arc<CatalogStore>,
    Arc<MockAdapter>,
) {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let catalog = Arc::new(CatalogStore::new(db.clone()));
    let adapter = MockAdapter::new(
        ProviderFamily::Anthropic,
        WireProtocol::AnthropicMessages,
        vec![model("claude")],
    );
    catalog.register(adapter.clone()).unwrap();
    db.upsert(account("a", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None }))
        .unwrap();
    (dir, db, catalog, adapter)
}
fn seed(db: &GatewayStore, id: &str, models: Vec<DiscoveredModel>) {
    db.save_catalog_snapshot(&AccountId::new(id), 1000, Some(models))
        .unwrap();
}
#[test]
fn claude_cache_controls_follow_upstream_profiles_not_display_aliases() {
    use noli_gateway::provider::anthropic::{AnthropicAdapter, thinking};
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let catalog = CatalogStore::new(db.clone());
    catalog.register(Arc::new(AnthropicAdapter::new().unwrap())).unwrap();
    db.upsert(account("native", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None })).unwrap();
    let cases = [
        ("claude-opus-5-5", true, true),
        ("claude-opus-5-5-latest", true, true),
        ("claude-opus-5-5-20261001", true, true),
        ("claude-opus-4-8", true, false),
        ("claude-sonnet-4-5", false, false),
        ("claude-opus-5-5-preview", false, false),
    ];
    seed(&db, "native", cases.iter().map(|(id, _, _)| DiscoveredModel {
        id: (*id).into(), display_name: None,
        capabilities: Some(thinking::capabilities(id).unwrap_or_else(|| thinking::capabilities("claude-opus-5-5").unwrap())),
    }).collect());
    let mut policy = RoutingPolicy::default();
    policy.models.insert(ModelPattern::new("claude-opus-5-5"), ModelRule {
        alias: Some("fast".into()), ..Default::default()
    });
    policy.accounts.insert(AccountId::new("native"), AccountRule {
        prefix: Some("work".into()), ..Default::default()
    });
    db.set_policy(0, policy).unwrap();
    let projection = catalog.snapshot(1001).unwrap().projection(&scope(None), 1001).unwrap();
    let models = &projection.providers["noli-anthropic"].models;
    for (id, tools, effort) in cases.into_iter().chain([("fast", true, true), ("work/fast", true, true)]) {
        let model = models.iter().find(|model| model.id == id).unwrap();
        let compat = model.compat.as_ref().unwrap();
        assert_eq!(compat.supports_long_cache_retention, Some(true), "{id}");
        assert_eq!(compat.supports_mid_conversation_tool_changes, Some(tools), "{id}");
        assert_eq!(compat.supports_per_message_effort, Some(effort), "{id}");
        // Without a budget OMP keeps 5 images and rewrites older turns, which breaks
        // the cache and every later prefix-bound thinking block.
        assert_eq!(serde_json::to_value(model).unwrap()["imageCountBudget"], 90, "{id}");
    }
}

#[test]
fn codex_and_openai_models_register_omps_image_budget_not_its_default_five() {
    let (_dir, db, catalog, _) = setup();
    catalog.register(MockAdapter::new(ProviderFamily::OpenAi, WireProtocol::OpenAiResponses, vec![])).unwrap();
    db.upsert(account("sub", ProviderFamily::OpenAi, Channel::Subscription)).unwrap();
    db.upsert(account("key", ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None })).unwrap();
    seed(&db, "sub", vec![model("codex-only")]);
    seed(&db, "key", vec![model("key-only")]);
    let projection = catalog.snapshot(1001).unwrap().projection(&scope(None), 1001).unwrap();
    for (provider, id) in [("noli-codex", "codex-only"), ("noli-openai-responses", "key-only")] {
        let model = projection.providers[provider].models.iter().find(|model| model.id == id).unwrap();
        assert_eq!(serde_json::to_value(model).unwrap()["imageCountBudget"], 200, "{provider}/{id}");
    }
}

#[test]
fn claude_cache_extensions_require_every_routable_candidate_to_be_native() {
    for protocol in [WireProtocol::AnthropicMessages, WireProtocol::OpenAiChat] {
        let (_dir, db, catalog, _) = setup();
        let id = "claude-opus-5-5";
        let discovered = model(id);
        catalog.register(MockAdapter::new(ProviderFamily::OpenAiCompatible, protocol, vec![discovered.clone()])).unwrap();
        let mut compatible = account("compatible", ProviderFamily::OpenAiCompatible, Channel::ApiKey { workspace_id: None });
        db.upsert(compatible.clone()).unwrap();
        seed(&db, "a", vec![discovered.clone()]);
        seed(&db, "compatible", vec![discovered]);
        for native_only in [false, true] {
            if native_only {
                compatible.state = AccountState::Disabled;
                db.upsert(compatible.clone()).unwrap();
            }
            let projection = catalog.snapshot(1001).unwrap().projection(&scope(None), 1001).unwrap();
            let model = projection.providers.values().flat_map(|group| &group.models).find(|model| model.id == id).unwrap();
            let compat = model.compat.as_ref().unwrap();
            if native_only {
                assert_eq!(compat.supports_mid_conversation_tool_changes, Some(true));
            } else {
                for control in [compat.supports_long_cache_retention, compat.supports_mid_conversation_system,
                    compat.supports_mid_conversation_tool_changes, compat.supports_per_message_effort] {
                    assert_eq!(control, None, "{protocol:?}");
                }
            }
        }
    }
}

#[test]
fn listing_and_resolution_share_enabled_scope_alias_prefix_and_hidden_rules() {
    let (_dir, db, catalog, _) = setup();
    db.upsert(account("b", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None }))
        .unwrap();
    let mut disabled = account("disabled", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    disabled.state = AccountState::Disabled;
    db.upsert(disabled).unwrap();
    db.upsert(account(
        "policy-disabled",
        ProviderFamily::Anthropic,
        Channel::ApiKey { workspace_id: None },
    ))
    .unwrap();
    seed(&db, "a", vec![model("claude"), model("secret-preview")]);
    seed(&db, "b", vec![model("claude")]);
    seed(&db, "disabled", vec![model("state-only")]);
    seed(&db, "policy-disabled", vec![model("policy-only")]);
    let mut policy = RoutingPolicy::default();
    policy.models.insert(
        ModelPattern::new("*preview"),
        ModelRule {
            hidden: true,
            ..Default::default()
        },
    );
    policy.models.insert(
        ModelPattern::new("claude"),
        ModelRule {
            alias: Some("fast".into()),
            display_name: Some("Fast Claude".into()),
            ..Default::default()
        },
    );
    policy.accounts.insert(
        AccountId::new("a"),
        AccountRule {
            prefix: Some("work".into()),
            ..Default::default()
        },
    );
    policy.accounts.insert(
        AccountId::new("policy-disabled"),
        AccountRule {
            enabled: false,
            ..Default::default()
        },
    );
    db.set_policy(0, policy).unwrap();
    let view = catalog.snapshot(1001).unwrap();
    let listed = view.list(&scope(None), 1001).unwrap();
    assert_eq!(
        listed
            .data
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        ["claude", "fast", "work/claude", "work/fast"]
    );
    let settings = view.models();
    for id in ["secret-preview", "state-only", "policy-only"] {
        let row = settings.iter().find(|row| row.id == id).unwrap();
        assert!(!row.enabled && !row.available);
        assert!(row.sources.iter().all(|source| !source.enabled));
        assert!(view.resolve(id, &scope(None), 1001).is_err());
    }
    let projected = view.projection(&scope(None), 1001).unwrap();
    assert!(projected.unavailable.is_empty());
    assert!(projected.providers.values().flat_map(|provider| &provider.models)
        .all(|model| !["secret-preview", "state-only", "policy-only"].contains(&model.id.as_str())));
    assert_eq!(view.resolve("fast", &scope(None), 1001).unwrap().len(), 2);
    let mapping = &view.resolve("work/fast", &scope(None), 1001).unwrap()[0];
    assert_eq!(mapping.requested_model, "work/fast");
    assert_eq!(mapping.upstream_model, "claude");
    assert_eq!(mapping.account.as_str(), "a");
    assert!(mapping.prefix_pinned);
    assert_eq!(mapping.name, "Fast Claude");
    let narrow = scope(Some(&["work/fast"]));
    assert_eq!(view.list(&narrow, 1001).unwrap().data.len(), 1);
    for missing in [
        "claude",
        "fast",
        "secret-preview",
        "work/secret-preview",
        "state-only",
        "policy-only",
    ] {
        assert!(matches!(
            view.resolve(missing, &narrow, 1001),
            Err(GatewayError::ModelNotFound { .. })
        ));
    }
    assert!(view.list(&scope(Some(&[])), 1001).unwrap().data.is_empty());
    let mut expired = scope(None);
    expired.expires_ms = 1001;
    assert!(matches!(
        view.list(&expired, 1001),
        Err(GatewayError::Unauthorized)
    ));
}
#[tokio::test]
async fn failure_and_restart_keep_last_good_then_success_replaces_it() {
    let (dir, db, catalog, adapter) = setup();
    let worker = DiscoveryWorker::new(catalog.clone(), Arc::new(Access));
    let cancel = CancellationToken::new();
    worker.refresh_at(1000, &cancel).await.unwrap();
    adapter
        .replies
        .lock()
        .push_back(Err(ProviderError::Timeout { phase: noli_gateway::canonical::TimeoutPhase::Total }));
    worker.refresh_at(2000, &cancel).await.unwrap();
    let rows = catalog.snapshot(2000).unwrap().models();
    assert_eq!(rows[0].id, "claude");
    assert!(rows[0].stale);
    assert_eq!(
        db.catalog_snapshot(&AccountId::new("a"))
            .unwrap()
            .unwrap()
            .last_good_ms,
        Some(1000)
    );
    drop(worker);
    drop(catalog);
    drop(db);
    let db = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let catalog = Arc::new(CatalogStore::new(db.clone()));
    catalog.register(adapter.clone()).unwrap();
    assert!(catalog.snapshot(2001).unwrap().models()[0].stale);
    *adapter.models.lock() = vec![model("replacement")];
    let worker = DiscoveryWorker::new(catalog.clone(), Arc::new(Access));
    worker.refresh_at(3000, &cancel).await.unwrap();
    assert_eq!(
        catalog.snapshot(3001).unwrap().models()[0].id,
        "replacement"
    );
    assert!(!catalog.snapshot(3001).unwrap().models()[0].stale);
    assert!(catalog.snapshot(603000).unwrap().models()[0].stale);
    // An authoritative empty success removes models, unlike failure.
    adapter.models.lock().clear();
    worker.refresh_at(4000, &cancel).await.unwrap();
    assert!(catalog.snapshot(4000).unwrap().models().is_empty());
}
#[tokio::test]
async fn invalid_discovery_is_failure_not_partial_catalog_replacement() {
    let (_dir, db, catalog, adapter) = setup();
    seed(&db, "a", vec![model("claude")]);
    let worker = DiscoveryWorker::new(catalog.clone(), Arc::new(Access));
    for invalid in [
        vec![model("duplicate"), model("duplicate")],
        vec![model("bad\nname")],
    ] {
        adapter.replies.lock().push_back(Ok(invalid));
        worker
            .refresh_at(2000, &CancellationToken::new())
            .await
            .unwrap();
        let rows = catalog.snapshot(2000).unwrap().models();
        assert_eq!(rows[0].id, "claude");
        assert!(rows[0].stale);
    }
}
#[tokio::test(start_paused = true)]
async fn discovery_ticks_at_ten_minutes_and_cancels_without_marking_failure() {
    let (_dir, db, catalog, adapter) = setup();
    let worker = DiscoveryWorker::new(catalog.clone(), Arc::new(Access));
    let cancel = CancellationToken::new();
    let child = cancel.clone();
    let handle = tokio::spawn(async move {
        worker.run(child).await;
    });
    adapter.entered.notified().await;
    // The first list is published by the blocking writer (real time).
    while db.catalog_snapshot(&AccountId::new("a")).unwrap().is_none() { tokio::task::yield_now().await; }
    tokio::time::advance(std::time::Duration::from_secs(599)).await;
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    adapter.entered.notified().await;
    cancel.cancel();
    handle.await.unwrap();
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 2);
    // A cancelled in-flight refresh leaves both last-good and its status intact.
    seed(&db, "a", vec![model("claude")]);
    let before = db.catalog_snapshot(&AccountId::new("a")).unwrap();
    adapter.hold.store(true, Ordering::SeqCst);
    let cancel = CancellationToken::new();
    let child = cancel.clone();
    let worker = DiscoveryWorker::new(catalog, Arc::new(Access));
    let handle = tokio::spawn(async move { worker.refresh_at(i64::MAX, &child).await });
    adapter.entered.notified().await;
    cancel.cancel();
    handle.await.unwrap().unwrap();
    assert_eq!(db.catalog_snapshot(&AccountId::new("a")).unwrap(), before);
}
#[tokio::test]
async fn disabled_accounts_are_not_discovered_and_removed_accounts_cannot_resurrect() {
    let (_dir, db, catalog, adapter) = setup();
    let mut disabled = account("b", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    disabled.state = AccountState::Disabled;
    db.upsert(disabled).unwrap();
    let worker = DiscoveryWorker::new(catalog.clone(), Arc::new(Access));
    worker
        .refresh_at(1000, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
    db.remove(&AccountId::new("a")).unwrap();
    assert!(catalog.snapshot(1001).unwrap().models().is_empty());
}

#[tokio::test]
async fn effectively_disabled_metered_accounts_never_start_discovery() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let catalog = Arc::new(CatalogStore::new(db.clone()));
    let mut policy = RoutingPolicy::default();
    let mut adapters = Vec::new();
    for (id, family) in [("anthropic", ProviderFamily::Anthropic), ("xai", ProviderFamily::Xai), ("kimi", ProviderFamily::Kimi)] {
        let adapter = MockAdapter::new(family, WireProtocol::OpenAiChat, vec![model("fixture")]);
        catalog.register(adapter.clone()).unwrap();
        db.upsert(account(id, family, Channel::ApiKey { workspace_id: None })).unwrap();
        policy.accounts.insert(AccountId::new(id), AccountRule { enabled: false, ..Default::default() });
        adapters.push(adapter);
    }
    db.set_policy(0, policy).unwrap();
    DiscoveryWorker::new(catalog, Arc::new(Access)).refresh_at(100, &CancellationToken::new()).await.unwrap();
    assert!(adapters.iter().all(|adapter| adapter.calls.load(Ordering::SeqCst) == 0));
    assert_eq!(db.list().len(), 3, "disabled identities remain manageable");
}
#[test]
fn aliases_cannot_silently_pool_different_upstream_models() {
    let (_dir, db, catalog, _) = setup();
    seed(&db, "a", vec![model("claude"), model("other")]);
    let mut policy = RoutingPolicy::default();
    policy.models.insert(
        ModelPattern::new("claude"),
        ModelRule {
            alias: Some("other".into()),
            ..Default::default()
        },
    );
    db.set_policy(0, policy).unwrap();
    assert!(matches!(catalog.snapshot(1001), Err(CatalogError::Collision(id)) if id == "other"));
}
#[test]
fn overrides_and_effort_encoding_feed_translation_and_projection() {
    let (_dir, db, catalog, _) = setup();
    let mut declared = model("claude");
    let caps = declared.capabilities.as_mut().unwrap();
    caps.reasoning = true;
    caps.efforts = vec![Effort::Low, Effort::High];
    caps.effort_mapping = Some(EffortMapping {
        levels: [
            (Effort::Low, EffortEncoding::Budget(1024)),
            (Effort::High, EffortEncoding::Budget(4096)),
        ]
        .into(),
        budget_range: Some((1024, 8191)),
    });
    caps.controls = Some(ModelControls {
        max_tokens: true,
        ..Default::default()
    });
    seed(&db, "a", vec![declared]);
    let mut policy = RoutingPolicy::default();
    policy.models.insert(
        ModelPattern::new("*"),
        ModelRule {
            capabilities: Some(CapabilityOverrides {
                context_window: Some(100_000),
                max_output_tokens: None,
            }),
            ..Default::default()
        },
    );
    policy.models.insert(
        ModelPattern::new("claude"),
        ModelRule {
            capabilities: Some(CapabilityOverrides {
                context_window: None,
                max_output_tokens: Some(6000),
            }),
            ..Default::default()
        },
    );
    db.set_policy(0, policy).unwrap();
    let catalog = catalog.snapshot(1001).unwrap();
    let resolved = &catalog.resolve("claude", &scope(None), 1001).unwrap()[0];
    assert_eq!(resolved.capabilities.context_window, Some(100_000));
    assert_eq!(
        resolved
            .rule
            .capabilities
            .as_ref()
            .unwrap()
            .max_output_tokens,
        Some(6000)
    );
    let body = bytes::Bytes::from_static(br#"{"model":"claude","messages":[{"role":"user","content":"hi"}],"reasoning_effort":"high"}"#);
    let translated = resolved
        .translate_request(WireProtocol::OpenAiChat, body, None)
        .unwrap();
    let translated: serde_json::Value = serde_json::from_slice(&translated).unwrap();
    assert_eq!(translated["thinking"]["budget_tokens"], 4096);
    assert_eq!(translated["max_tokens"], 6000);
    let unsupported =
        bytes::Bytes::from_static(br#"{"model":"claude","messages":[],"temperature":0.5}"#);
    assert!(
        matches!(resolved.translate_request(WireProtocol::OpenAiChat, unsupported, None), Err(GatewayError::Capability { feature, .. }) if feature == "temperature")
    );
    let projection = catalog.projection(&scope(None), 1001).unwrap();
    let provider = &projection.providers["noli-anthropic"];
    assert!(
        !provider.capabilities["claude"]
            .controls
            .unwrap()
            .temperature
    );
}
#[test]
fn projection_deduplicates_protocols_and_uses_selected_account_limits() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let catalog = CatalogStore::new(db.clone());
    let adapter = MockAdapter::new(
        ProviderFamily::OpenAi,
        WireProtocol::OpenAiResponses,
        vec![model("gpt")],
    );
    catalog.register(adapter).unwrap();
    for (id, channel) in [("api", Channel::ApiKey { workspace_id: None }), ("sub", Channel::Subscription)] {
        db.upsert(account(id, ProviderFamily::OpenAi, channel))
            .unwrap();
        seed(&db, id, vec![model("gpt")]);
    }
    let projection = catalog
        .snapshot(1001)
        .unwrap()
        .projection(&scope(None), 1001)
        .unwrap();
    assert_eq!(
        projection
            .providers
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["noli-codex"]
    );
    assert_eq!(
        projection.providers["noli-codex"].api,
        "openai-responses"
    );
    assert_eq!(
        projection.providers["noli-codex"].protocol,
        WireProtocol::CodexResponses
    );
    assert!(projection.unavailable.is_empty());
    let view = catalog.snapshot(1001).unwrap();
    assert_eq!(view.models().len(), 1);
    let candidates = view.resolve("gpt", &scope(None), 1001).unwrap();
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].protocol, WireProtocol::OpenAiResponses);
    assert_eq!(candidates[1].protocol, WireProtocol::CodexResponses);
    let mut low = model("gpt");
    low.capabilities.as_mut().unwrap().context_window = Some(32_000);
    db.upsert(account("api-low", ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None }))
        .unwrap();
    seed(&db, "api-low", vec![low]);
    let projection = catalog
        .snapshot(1001)
        .unwrap()
        .projection(&scope(None), 1001)
        .unwrap();
    assert_eq!(
        projection.providers["noli-openai-responses"].models[0].context_window,
        32_000
    );
    assert_eq!(projection.providers.len(), 1);
    assert_eq!(projection.providers["noli-openai-responses"].models.len(), 1);
    // A larger but unprojectable protocol group cannot erase the one usable
    // picker entry for the same upstream identity.
    let mut unknown = model("gpt");
    unknown.capabilities.as_mut().unwrap().context_window = None;
    seed(&db, "api-low", vec![unknown]);
    let projection = catalog.snapshot(1001).unwrap().projection(&scope(None), 1001).unwrap();
    assert_eq!(projection.providers.len(), 1);
    assert_eq!(projection.providers["noli-codex"].models.len(), 1);
    assert!(projection.unavailable.is_empty());
}
#[test]
fn unknown_limits_are_reported_not_invented_and_role_validation_is_exact() {
    let (_dir, db, catalog, _) = setup();
    let mut unknown = model("unknown");
    unknown.capabilities = Some(ModelCapabilities {
        controls: Some(ModelControls::default()),
        ..Default::default()
    });
    seed(&db, "a", vec![unknown]);
    let snapshot = catalog.snapshot(1001).unwrap();
    assert_eq!(snapshot.models().len(), 1);
    let projection = snapshot.projection(&scope(None), 1001).unwrap();
    assert!(projection.providers.is_empty());
    assert_eq!(projection.unavailable.len(), 1);
    let mut policy = RoutingPolicy::default();
    policy.roles.insert(
        RoleName::new("title"),
        RoleRoute {
            primary: ModelRef::new("unknown"),
            effort: None,
            fallbacks: vec![],
        },
    );
    snapshot
        .validate_roles(&policy, &scope(None), 1001)
        .unwrap();
    policy
        .roles
        .get_mut(&RoleName::new("title"))
        .unwrap()
        .effort = Some(Effort::High);
    assert!(matches!(
        snapshot.validate_roles(&policy, &scope(None), 1001),
        Err(GatewayError::Capability { .. })
    ));
    policy
        .roles
        .get_mut(&RoleName::new("title"))
        .unwrap()
        .effort = None;
    policy
        .roles
        .get_mut(&RoleName::new("title"))
        .unwrap()
        .fallbacks
        .push(ModelRef::new("missing"));
    assert!(matches!(
        snapshot.validate_roles(&policy, &scope(None), 1001),
        Err(GatewayError::ModelNotFound { .. })
    ));
}

#[test]
fn prefix_specific_aliases_and_duplicate_prefixes_are_explicit() {
    let (_dir, db, catalog, _) = setup();
    seed(&db, "a", vec![model("claude")]);
    let mut policy = RoutingPolicy::default();
    policy.accounts.insert(
        AccountId::new("a"),
        AccountRule {
            prefix: Some("work".into()),
            ..Default::default()
        },
    );
    policy.models.insert(
        ModelPattern::new("work/claude"),
        ModelRule {
            alias: Some("quick".into()),
            display_name: Some("Work model".into()),
            ..Default::default()
        },
    );
    db.set_policy(0, policy.clone()).unwrap();
    let snapshot = catalog.snapshot(1001).unwrap();
    let resolved = &snapshot.resolve("work/quick", &scope(None), 1001).unwrap()[0];
    assert_eq!(resolved.name, "Work model");
    assert_eq!(resolved.upstream_model, "claude");
    assert!(snapshot.resolve("quick", &scope(None), 1001).is_err());
    db.upsert(account("b", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None }))
        .unwrap();
    seed(&db, "b", vec![model("claude")]);
    policy.accounts.insert(
        AccountId::new("b"),
        AccountRule {
            prefix: Some("work".into()),
            ..Default::default()
        },
    );
    db.set_policy(1, policy.clone()).unwrap();
    assert!(matches!(
        catalog.snapshot(1001),
        Err(CatalogError::Collision(_))
    ));
    // Either insertion order must ignore a disabled source while retaining
    // both accounts for settings and serving the one eligible prefix owner.
    for disabled in ["a", "b"] {
        let mut scoped = policy.clone();
        scoped.accounts.get_mut(&AccountId::new(disabled)).unwrap().enabled = false;
        let snapshot = catalog.snapshot_with_policy(&scoped, 1001).unwrap();
        let serving = if disabled == "a" { "b" } else { "a" };
        let candidates = snapshot.resolve("work/quick", &scope(None), 1001).unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].account.as_str(), serving);
        let rows = snapshot.models();
        let row = rows.iter().find(|row| row.id == "work/quick").unwrap();
        assert!(row.enabled && row.available);
        assert_eq!(row.sources.len(), 2);
        assert!(row.sources.iter().any(|source| source.account_id.as_str() == disabled && !source.enabled));
        assert!(row.sources.iter().any(|source| source.account_id.as_str() == serving && source.enabled));
        let projection = snapshot.projection(&scope(None), 1001).unwrap();
        assert_eq!(projection.providers.values().flat_map(|provider| &provider.models)
            .filter(|model| model.id == "work/quick").count(), 1);
        assert!(projection.unavailable.is_empty());
        // Re-enabling the conflicting source still rejects a real ambiguity.
        scoped.accounts.get_mut(&AccountId::new(disabled)).unwrap().enabled = true;
        assert!(matches!(catalog.snapshot_with_policy(&scoped, 1001), Err(CatalogError::Collision(_))));
    }
}

#[test]
fn policy_effort_maps_reuse_declared_budgets_not_protocol_guesses() {
    let (_dir, db, catalog, _) = setup();
    let mut discovered = model("claude");
    let caps = discovered.capabilities.as_mut().unwrap();
    caps.reasoning = true;
    caps.efforts = vec![Effort::Low, Effort::High];
    caps.effort_mapping = Some(EffortMapping {
        levels: [
            (Effort::Low, EffortEncoding::Budget(1024)),
            (Effort::High, EffortEncoding::Budget(4096)),
        ]
        .into(),
        budget_range: Some((1024, 8191)),
    });
    seed(&db, "a", vec![discovered]);
    let mut policy = RoutingPolicy::default();
    policy.models.insert(
        ModelPattern::new("claude"),
        ModelRule {
            effort_map: [(Effort::Medium, "high".into())].into(),
            ..Default::default()
        },
    );
    db.set_policy(0, policy.clone()).unwrap();
    let snapshot = catalog.snapshot(1001).unwrap();
    let resolved = &snapshot.resolve("claude", &scope(None), 1001).unwrap()[0];
    assert_eq!(
        resolved
            .capabilities
            .effort_mapping
            .as_ref()
            .unwrap()
            .levels[&Effort::Medium],
        EffortEncoding::Budget(4096)
    );
    policy
        .models
        .get_mut(&ModelPattern::new("claude"))
        .unwrap()
        .effort_map
        .insert(Effort::Max, "xhigh".into());
    db.set_policy(1, policy).unwrap();
    assert!(matches!(
        catalog.snapshot(1001),
        Err(CatalogError::InvalidPolicy("undeclared target effort"))
    ));
}

#[test]
fn incompatible_account_effort_encodings_are_not_guessed_by_projection() {
    let (_dir, db, catalog, _) = setup();
    for (id, encoding) in [
        ("a", EffortEncoding::Budget(1024)),
        ("b", EffortEncoding::Level(Effort::Low)),
    ] {
        db.upsert(account(id, ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None }))
            .unwrap();
        let mut discovered = model("claude");
        let caps = discovered.capabilities.as_mut().unwrap();
        caps.reasoning = true;
        caps.efforts = vec![Effort::Low];
        caps.effort_mapping = Some(EffortMapping {
            levels: [(Effort::Low, encoding)].into(),
            budget_range: Some((1024, 8191)),
        });
        seed(&db, id, vec![discovered]);
    }
    let projection = catalog
        .snapshot(1001)
        .unwrap()
        .projection(&scope(None), 1001)
        .unwrap();
    assert!(projection.providers.is_empty());
    assert_eq!(
        projection.unavailable["noli-anthropic/claude"],
        noli_gateway::catalog::list::ProjectionUnavailable::UnknownEffortEncoding
    );
}

#[test]
fn mixed_channel_effort_maps_project_only_their_identically_encoded_levels() {
    // Claude Code subscription discovery declares adaptive levels only; the
    // API-key profile also declares `none` and a raw budget range. Both encode
    // low..max identically, so the selector must stay pickable and routable.
    let (_dir, db, catalog, _) = setup();
    db.upsert(account("subscription", ProviderFamily::Anthropic, Channel::Subscription)).unwrap();
    let levels = [Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh, Effort::Max];
    let claude = |efforts: &[Effort], budget_range: Option<(u32, u32)>, max_as: Effort| {
        let mut discovered = model("claude");
        let caps = discovered.capabilities.as_mut().unwrap();
        caps.reasoning = true;
        caps.max_output_tokens = Some(128_000);
        caps.efforts = efforts.to_vec();
        caps.effort_mapping = Some(EffortMapping {
            levels: efforts.iter().map(|effort| {
                (*effort, EffortEncoding::Level(if *effort == Effort::Max { max_as } else { *effort }))
            }).collect(),
            budget_range,
        });
        discovered
    };
    let api: Vec<_> = std::iter::once(Effort::None).chain(levels).collect();
    seed(&db, "a", vec![claude(&api, Some((1024, 127_999)), Effort::Max)]);
    seed(&db, "subscription", vec![claude(&levels, None, Effort::Max)]);
    let snapshot = catalog.snapshot(1001).unwrap();
    let projection = snapshot.projection(&scope(None), 1001).unwrap();
    assert!(projection.unavailable.is_empty(), "{:?}", projection.unavailable);
    let provider = &projection.providers["noli-anthropic"];
    assert_eq!(provider.allowed_efforts["claude"], levels);
    let shared = provider.capabilities["claude"].effort_mapping.as_ref().unwrap();
    assert_eq!(shared.levels.keys().copied().collect::<Vec<_>>(), levels);
    // Raw budgets are accepted only where every source accepts them.
    assert_eq!(shared.budget_range, None);
    let thinking = provider.models[0].thinking.as_ref().unwrap();
    assert_eq!((thinking.mode.as_str(), thinking.efforts.as_slice()), ("anthropic-adaptive", levels.as_slice()));
    // A level both declare but encode differently is dropped; the rest stay.
    seed(&db, "subscription", vec![claude(&levels, None, Effort::Xhigh)]);
    let projection = catalog.snapshot(1001).unwrap().projection(&scope(None), 1001).unwrap();
    assert!(projection.unavailable.is_empty(), "{:?}", projection.unavailable);
    let provider = &projection.providers["noli-anthropic"];
    assert_eq!(provider.allowed_efforts["claude"], levels[..4]);
    assert_eq!(provider.models[0].thinking.as_ref().unwrap().efforts, levels[..4]);

    let budgets = |range| EffortMapping { budget_range: Some(range), ..Default::default() };
    let mut overlapping = budgets((1024, 63_999));
    overlapping.retain_shared(&budgets((2048, 127_999)));
    assert_eq!(overlapping.budget_range, Some((2048, 63_999)));
    let mut disjoint = budgets((1024, 2047));
    disjoint.retain_shared(&budgets((4096, 8191)));
    assert_eq!(disjoint.budget_range, None);
}

#[test]
fn resolved_alias_rewrites_only_model_and_rejects_each_unsupported_control() {
    let (_dir, db, catalog, _) = setup();
    let mut discovered = model("claude");
    discovered.capabilities.as_mut().unwrap().controls = Some(ModelControls::default());
    seed(&db, "a", vec![discovered]);
    let mut policy = RoutingPolicy::default();
    policy.models.insert(
        ModelPattern::new("claude"),
        ModelRule {
            alias: Some("quick".into()),
            ..Default::default()
        },
    );
    db.set_policy(0, policy).unwrap();
    let snapshot = catalog.snapshot(1001).unwrap();
    let resolved = &snapshot.resolve("quick", &scope(None), 1001).unwrap()[0];
    let body = bytes::Bytes::from_static(
        b"{ \"model\" : \"quick\", \"messages\":[], \"metadata\":{\"opaque\":1.00} }",
    );
    assert_eq!(
        resolved
            .translate_request(WireProtocol::AnthropicMessages, body, None)
            .unwrap(),
        bytes::Bytes::from_static(
            b"{ \"model\" : \"claude\", \"messages\":[], \"metadata\":{\"opaque\":1.00} }"
        )
    );
    for (field, value, feature) in [
        ("max_tokens", json!(100), "output token limit"),
        ("temperature", json!(0.2), "temperature"),
        ("top_p", json!(0.8), "top_p"),
        ("stop_sequences", json!(["end"]), "stop sequences"),
        ("service_tier", json!("auto"), "service tier"),
    ] {
        let mut body = json!({"model":"quick","messages":[]});
        body[field] = value;
        assert!(
            matches!(resolved.translate_request(WireProtocol::AnthropicMessages, serde_json::to_vec(&body).unwrap().into(), None), Err(GatewayError::Capability { feature: actual, .. }) if actual == feature)
        );
    }
}

#[test]
fn undeclared_candidates_are_filtered_without_reordering_ready_accounts() {
    let (_dir, db, catalog, _) = setup();
    for id in ["a", "b", "c"] {
        db.upsert(account(id, ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None }))
            .unwrap();
        let mut discovered = model("claude");
        if id == "b" {
            discovered.capabilities.as_mut().unwrap().controls = None;
        }
        seed(&db, id, vec![discovered]);
    }
    let snapshot = catalog.snapshot(1001).unwrap();
    let ready = snapshot.resolve("claude", &scope(None), 1001).unwrap();
    assert_eq!(
        ready.iter().map(|m| m.account.as_str()).collect::<Vec<_>>(),
        ["a", "c"]
    );
    assert_eq!(snapshot.models()[0].accounts, 3);
    assert!(snapshot.models()[0].available);
    assert!(
        snapshot
            .projection(&scope(None), 1001)
            .unwrap()
            .unavailable
            .is_empty()
    );
    db.remove(&AccountId::new("a")).unwrap();
    db.remove(&AccountId::new("c")).unwrap();
    let snapshot = catalog.snapshot(1001).unwrap();
    assert!(matches!(
        snapshot.resolve("claude", &scope(None), 1001),
        Err(GatewayError::ModelNotFound { .. })
    ));
    assert!(snapshot.list(&scope(None), 1001).unwrap().data.is_empty());
    assert!(!snapshot.models()[0].available);
    let projection = snapshot.projection(&scope(None), 1001).unwrap();
    assert_eq!(
        serde_json::to_value(&projection.unavailable).unwrap(),
        json!({"noli-anthropic/claude":"Not available yet: request controls are unavailable"})
    );
    let mut reasoning = model("claude");
    reasoning.capabilities.as_mut().unwrap().reasoning = true;
    seed(&db, "b", vec![reasoning]);
    assert!(
        catalog
            .snapshot(1001)
            .unwrap()
            .resolve("claude", &scope(None), 1001)
            .is_err()
    );
}

#[test]
fn policy_cannot_invent_an_undeclared_reasoning_encoding() {
    let (_dir, db, catalog, _) = setup();
    let mut discovered = model("claude");
    let caps = discovered.capabilities.as_mut().unwrap();
    caps.reasoning = true;
    caps.efforts = vec![Effort::High];
    caps.effort_mapping = None;
    seed(&db, "a", vec![discovered]);
    let mut policy = RoutingPolicy::default();
    policy.models.insert(
        ModelPattern::new("claude"),
        ModelRule {
            effort_map: [(Effort::Medium, "high".into())].into(),
            ..Default::default()
        },
    );
    db.set_policy(0, policy).unwrap();
    let view = catalog.snapshot(1001).unwrap();
    assert!(matches!(
        view.resolve("claude", &scope(None), 1001),
        Err(GatewayError::ModelNotFound { .. })
    ));
    assert!(view.list(&scope(None), 1001).unwrap().data.is_empty());
    assert!(!view.models()[0].available);
    assert!(view.models()[0].capabilities.effort_mapping.is_none());
    let projection = view.projection(&scope(None), 1001).unwrap();
    assert!(projection.providers.is_empty());
    assert_eq!(
        projection.unavailable["noli-anthropic/claude"],
        noli_gateway::catalog::list::ProjectionUnavailable::UnknownEffortEncoding
    );
}

fn budget_model(max_output: u32) -> DiscoveredModel {
    let mut discovered = model("claude");
    let caps = discovered.capabilities.as_mut().unwrap();
    caps.reasoning = true;
    caps.prompt_cache = true;
    caps.max_output_tokens = Some(max_output);
    caps.efforts = Effort::ALL[1..].to_vec();
    caps.effort_mapping = Some(EffortMapping {
        levels: [
            (Effort::Minimal, EffortEncoding::Budget(1024)),
            (Effort::Low, EffortEncoding::Budget(1024)),
            (Effort::Medium, EffortEncoding::Budget(2048)),
            (Effort::High, EffortEncoding::Budget(4096)),
            (Effort::Xhigh, EffortEncoding::Budget(4096)),
            (Effort::Max, EffortEncoding::Budget(4096)),
        ]
        .into(),
        // Accepted native budgets are not limited to the translation ladder.
        budget_range: Some((1024, max_output - 1)),
    });
    discovered
}

#[test]
fn concrete_effort_restrictions_union_without_removing_raw_support_or_native_auto() {
    let (_dir, db, catalog, _) = setup();
    seed(&db, "a", vec![budget_model(64000)]);
    let mut policy = RoutingPolicy::default();
    for (selector, effort) in [("*", Effort::Low), ("anthropic/*", Effort::High), ("anthropic/claude", Effort::Max)] {
        policy.models.insert(ModelPattern::new(selector), ModelRule {
            disabled_efforts: [effort].into(), ..Default::default()
        });
    }
    let snapshot = catalog.snapshot_with_policy(&policy, 1001).unwrap();
    let entry = &snapshot.resolve("claude", &scope(None), 1001).unwrap()[0];
    assert_eq!(entry.rule.disabled_efforts, [Effort::Low, Effort::High, Effort::Max].into());
    assert_eq!(snapshot.models()[0].capabilities.efforts, Effort::ALL[1..]);
    let projection = snapshot.projection(&scope(None), 1001).unwrap();
    let provider = &projection.providers["noli-anthropic"];
    assert_eq!(provider.allowed_efforts["claude"], [Effort::Minimal, Effort::Medium, Effort::Xhigh]);
    assert!(provider.models[0].thinking.as_ref().unwrap().efforts.contains(&Effort::High));
    policy.models.get_mut(&ModelPattern::new("*")).unwrap().disabled_efforts = Effort::ALL.into();
    let snapshot = catalog.snapshot_with_policy(&policy, 1001).unwrap();
    let projection = snapshot.projection(&scope(None), 1001).unwrap();
    let provider = &projection.providers["noli-anthropic"];
    assert!(provider.allowed_efforts["claude"].is_empty());
    assert!(provider.models[0].reasoning);
    assert!(provider.models[0].thinking.is_some());
    assert!(projection.unavailable.is_empty());
    let native = bytes::Bytes::from_static(br#"{"model":"claude","messages":[],"max_tokens":64000,"thinking":{"type":"enabled","budget_tokens":16384}}"#);
    assert_eq!(snapshot.resolve("claude", &scope(None), 1001).unwrap()[0]
        .translate_request(WireProtocol::AnthropicMessages, native.clone(), None).unwrap(), native);
}

#[test]
fn picker_efforts_intersect_enabled_candidates_across_families_and_protocols() {
    let (_dir, db, catalog, _) = setup();
    seed(&db, "a", vec![budget_model(64000)]);
    catalog.register(MockAdapter::new(ProviderFamily::OpenAi, WireProtocol::OpenAiResponses, vec![])).unwrap();
    db.upsert(account("api", ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None })).unwrap();
    let mut openai = model("claude");
    let caps = openai.capabilities.as_mut().unwrap();
    caps.reasoning = true;
    caps.efforts = vec![Effort::Low, Effort::High];
    caps.effort_mapping = Some(EffortMapping {
        levels: [(Effort::Low, EffortEncoding::Level(Effort::Low)), (Effort::High, EffortEncoding::Level(Effort::High))].into(),
        budget_range: None,
    });
    seed(&db, "api", vec![openai]);
    db.upsert(account("disabled", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None })).unwrap();
    let mut extra = budget_model(64000);
    extra.capabilities.as_mut().unwrap().efforts = vec![Effort::Max];
    extra.capabilities.as_mut().unwrap().effort_mapping.as_mut().unwrap().levels.retain(|level, _| *level == Effort::Max);
    seed(&db, "disabled", vec![extra]);
    let mut policy = RoutingPolicy::default();
    policy.models.insert(ModelPattern::new("anthropic/*"), ModelRule {
        disabled_efforts: [Effort::High].into(), ..Default::default()
    });
    policy.accounts.insert(AccountId::new("disabled"), AccountRule { enabled: false, ..Default::default() });
    let snapshot = catalog.snapshot_with_policy(&policy, 1001).unwrap();
    let projection = snapshot.projection(&scope(None), 1001).unwrap();
    let allowed = projection.providers.values().next().unwrap();
    assert!(allowed.allowed_efforts["claude"].is_empty());
    policy.roles.insert(RoleName::new("default"), RoleRoute {
        primary: ModelRef::new("claude"), effort: Some(Effort::High), fallbacks: vec![],
    });
    assert!(snapshot.validate_roles(&policy, &scope(None), 1001).is_err());
    policy.accounts.insert(AccountId::new("a"), AccountRule { enabled: false, ..Default::default() });
    let snapshot = catalog.snapshot_with_policy(&policy, 1001).unwrap();
    assert!(snapshot.models()[0].supported_efforts.contains(&Effort::Max));
    assert_eq!(snapshot.models()[0].capabilities.efforts, [Effort::Low, Effort::High]);
    let projection = snapshot.projection(&scope(None), 1001).unwrap();
    assert_eq!(projection.providers["noli-openai-responses"].allowed_efforts["claude"], [Effort::Low, Effort::High]);
    snapshot.validate_roles(&policy, &scope(None), 1001).unwrap();
}

#[test]
fn native_budget_validation_retains_valid_bytes_and_rejects_provider_limits() {
    let (_dir, db, catalog, _) = setup();
    seed(&db, "a", vec![budget_model(64000)]);
    let view = catalog.snapshot(1001).unwrap();
    let route = &view.resolve("claude", &scope(None), 1001).unwrap()[0];
    for extra in ["", ", \"display\":\"summarized\", \"future\":1.00"] {
        for budget in [1024, 4096, 16384, 63999] {
            let body: bytes::Bytes = format!(
                "{{ \"model\":\"claude\", \"messages\":[], \"max_tokens\":64000, \"thinking\":{{\"type\":\"enabled\",\"budget_tokens\":{budget}{extra}}} }}"
            ).into();
            let translated = route
                .translate_request(WireProtocol::AnthropicMessages, body.clone(), None)
                .unwrap();
            assert_eq!(translated, body);
        }
        for (budget, max_tokens) in [
            (0, 64000),
            (1023, 64000),
            (64000, 64000),
            (99999, 64000),
            (4096, 4096),
            (8192, 4096),
        ] {
            let body: bytes::Bytes = format!(
                "{{\"model\":\"claude\",\"messages\":[],\"max_tokens\":{max_tokens},\"thinking\":{{\"type\":\"enabled\",\"budget_tokens\":{budget}{extra}}}}}"
            ).into();
            assert!(matches!(
                route.translate_request(WireProtocol::AnthropicMessages, body, None),
                Err(GatewayError::Capability { .. })
            ));
        }
    }
    let mut gemini = route.clone();
    gemini.protocol = WireProtocol::GeminiGenerate;
    for (budget, accepted) in [(1024, true), (63999, true), (64000, false)] {
        let body: bytes::Bytes = serde_json::to_vec(&json!({
            "contents":[], "generationConfig":{"thinkingConfig":{"thinkingBudget":budget,"includeThoughts":true}}
        }))
        .unwrap()
        .into();
        let translated =
            gemini.translate_request(WireProtocol::GeminiGenerate, body.clone(), Some("claude"));
        if accepted {
            assert_eq!(translated.unwrap(), body);
        } else {
            assert!(matches!(translated, Err(GatewayError::Capability { .. })));
        }
    }
}

#[test]
fn anthropic_projection_uses_sdk_budget_controls_and_minimum_output_room() {
    let (_dir, db, catalog, _) = setup();
    for (limit, offered) in [(5023, false), (5024, true), (6000, true), (64000, true)] {
        seed(&db, "a", vec![budget_model(limit)]);
        let view = catalog.snapshot(1001).unwrap();
        // Direct native callers need only budget < max_tokens; the 4000-token
        // visible-output buffer belongs to the managed SDK, not the provider.
        assert!(view.resolve("claude", &scope(None), 1001).is_ok());
        let projection = view.projection(&scope(None), 1001).unwrap();
        if offered {
            let model = &projection.providers["noli-anthropic"].models[0];
            assert_eq!(model.max_tokens, limit);
            let thinking = serde_json::to_value(&model.thinking).unwrap();
            assert_eq!(thinking["mode"], "budget");
            assert!(thinking.get("effortBudgets").is_none());
            assert_eq!(thinking["efforts"].as_array().unwrap().len(), 6);
        } else {
            assert!(projection.providers.is_empty());
            assert_eq!(
                projection.unavailable["noli-anthropic/claude"],
                noli_gateway::catalog::list::ProjectionUnavailable::NotAvailableYet
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires Bun and the pinned 18.8.2 SDK; NOLI_OMP_SDK_ROOT selects its installation"]
async fn anthropic_projection_budgets_survive_real_pinned_sdk_requests() {
    use std::{path::PathBuf, process::Stdio, time::Duration};
    use tokio::io::AsyncWriteExt;
    let (_dir, db, catalog, _) = setup();
    let mut projections = Vec::new();
    let mut views = Vec::new();
    for limit in [5024, 6000, 8192, 64000] {
        seed(&db, "a", vec![budget_model(limit)]);
        let view = catalog.snapshot(1001).unwrap();
        projections.push(view.projection(&scope(None), 1001).unwrap());
        views.push(view);
    }
    let budget_only = noli_gateway::catalog::ProviderModelConfig {
        id: "claude-opus-4-6-thinking".into(),
        name: "Native budget only".into(),
        reasoning: false,
        thinking: None,
        compat: None,
        headers: None,
        input: vec!["text".into(), "image".into()],
        cost: Default::default(),
        context_window: 200000,
        max_tokens: 64000,
        max_context_window: None,
        prefer_websockets: None,
        omit_max_output_tokens: None,
        supports_tools: Some(true),
        image_count_budget: None,
    };
    let root = std::env::var_os("NOLI_OMP_SDK_ROOT").expect("NOLI_OMP_SDK_ROOT");
    let home = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new("bun")
        .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/support/catalog_consumer.ts"))
        .arg(root)
        .current_dir(home.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("OMP_NO_UPDATE_CHECK", "1")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            &serde_json::to_vec(&json!({"projections":projections,"budgetOnly":budget_only}))
                .unwrap(),
        )
        .await
        .unwrap();
    let output = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let captures: Vec<Vec<serde_json::Value>> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(captures.len(), 4);
    for (view, requests) in views.iter().zip(captures) {
        assert_eq!(requests.len(), 24); // six efforts × two caller caps × SDK/session defaults
        let route = &view.resolve("claude", &scope(None), 1001).unwrap()[0];
        let (min, max) = route
            .capabilities
            .effort_mapping
            .as_ref()
            .unwrap()
            .budget_range
            .unwrap();
        for request in requests {
            let budget = request["thinking"]["budget_tokens"].as_u64().unwrap();
            let output = request["max_tokens"].as_u64().unwrap();
            assert!((u64::from(min)..=u64::from(max)).contains(&budget));
            assert!(budget < output);
            assert!(output <= u64::from(route.capabilities.max_output_tokens.unwrap()));
            let body: bytes::Bytes = serde_json::to_vec(&request).unwrap().into();
            assert_eq!(
                route
                    .translate_request(WireProtocol::AnthropicMessages, body.clone(), None)
                    .unwrap(),
                body
            );
        }
    }
}

#[test]
fn merged_provider_profiles_are_ready_and_keep_native_protocol_controls() {
    use noli_gateway::provider::{anthropic::AnthropicAdapter, openai::OpenAiAdapter};
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let catalog = CatalogStore::new(db.clone());
    let claude = Arc::new(AnthropicAdapter::new().unwrap());
    let openai = Arc::new(OpenAiAdapter::new().unwrap());
    catalog.register(claude.clone()).unwrap();
    catalog.register(openai.clone()).unwrap();
    for (id, family, channel, upstream) in [
        (
            "claude-budget",
            ProviderFamily::Anthropic,
            Channel::ApiKey { workspace_id: None },
            "claude-sonnet-4-5",
        ),
        (
            "claude-adaptive",
            ProviderFamily::Anthropic,
            Channel::ApiKey { workspace_id: None },
            "claude-opus-4-7",
        ),
        (
            "openai-api",
            ProviderFamily::OpenAi,
            Channel::ApiKey { workspace_id: None },
            "gpt-5.4",
        ),
    ] {
        db.upsert(account(id, family, channel)).unwrap();
        seed(
            &db,
            id,
            vec![DiscoveredModel {
                id: upstream.into(),
                display_name: None,
                capabilities: None,
            }],
        );
    }
    let view = catalog.snapshot(1001).unwrap();
    assert_eq!(view.models().len(), 3);
    assert!(view.models().iter().all(|model| model.available));
    let budget = &view
        .resolve("claude-sonnet-4-5", &scope(None), 1001)
        .unwrap()[0];
    assert_eq!(
        budget
            .capabilities
            .effort_mapping
            .as_ref()
            .unwrap()
            .budget_range,
        Some((1024, 63999))
    );
    let body: bytes::Bytes =
        br#"{"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"fixture"}],"reasoning_effort":"high"}"#
            .as_slice()
            .into();
    let wire: serde_json::Value = serde_json::from_slice(
        &budget
            .translate_request(WireProtocol::OpenAiChat, body, None)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(wire["thinking"]["budget_tokens"], 16384);
    for body in [
        json!({"model":"claude-sonnet-4-5","messages":[],"max_tokens":64000,"temperature":0.2,"thinking":{"type":"enabled","budget_tokens":1024}}),
        json!({"model":"claude-sonnet-4-5","messages":[],"max_tokens":64000,"top_p":0.8,"thinking":{"type":"enabled","budget_tokens":1024,"display":"summarized"}}),
    ] {
        assert!(matches!(
            budget.translate_request(
                WireProtocol::AnthropicMessages,
                serde_json::to_vec(&body).unwrap().into(),
                None
            ),
            Err(GatewayError::Capability { .. })
        ));
    }
    let adaptive = &view.resolve("claude-opus-4-7", &scope(None), 1001).unwrap()[0];
    let controls = adaptive.capabilities.controls.unwrap();
    assert!(!controls.temperature && !controls.top_p);
    let routes = view.resolve("gpt-5.4", &scope(None), 1001).unwrap();
    assert_eq!(routes.len(), 1);
    let api = &routes[0];
    assert_eq!(api.protocol, WireProtocol::OpenAiResponses);
    assert!(api.capabilities.controls.unwrap().max_tokens);
    let old = openai
        .capabilities(
            &account("old", ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None }),
            "gpt-3.5-turbo",
        )
        .unwrap();
    assert!(old.controls.unwrap().stop);
    for caps in [
        budget.capabilities.clone(),
        adaptive.capabilities.clone(),
        api.capabilities.clone(),
    ] {
        let mapping = caps.effort_mapping.unwrap();
        assert!(
            caps.efforts
                .iter()
                .all(|effort| mapping.levels.contains_key(effort))
        );
    }
}

#[test]
fn gemini_metered_profiles_declare_and_validate_native_budgets() {
    use noli_gateway::provider::gemini::generate;
    for upstream in [
        "gemini-2.5-pro",
        "gemini-2.5-flash",
        "gemini-3-pro",
        "gemini-3.1-pro",
        "gemini-3-flash",
    ] {
        let caps = generate::capabilities(upstream).unwrap();
        assert_eq!(caps.effort_mapping, generate::effort_mapping(upstream));
        let controls = caps.controls.unwrap();
        assert!(controls.max_tokens && controls.temperature && controls.top_p && controls.stop);
        assert!(!controls.service_tier);
    }
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let catalog = CatalogStore::new(db.clone());
    catalog
        .register(MockAdapter::new(
            ProviderFamily::Gemini,
            WireProtocol::GeminiGenerate,
            vec![],
        ))
        .unwrap();
    db.upsert(account(
        "gemini-api",
        ProviderFamily::Gemini,
        Channel::ApiKey { workspace_id: None },
    ))
    .unwrap();
    let mut native = DiscoveredModel {
        id: "gemini-2.5-pro".into(),
        display_name: None,
        capabilities: generate::capabilities("gemini-2.5-pro"),
    };
    native.capabilities.as_mut().unwrap().context_window = Some(200000);
    native.capabilities.as_mut().unwrap().max_output_tokens = Some(65_536);
    seed(&db, "gemini-api", vec![native]);
    let view = catalog.snapshot(1001).unwrap();
    let route = &view
        .resolve("gemini-2.5-pro", &scope(None), 1001)
        .unwrap()[0];
    assert!(route.capabilities.reasoning);
    assert!(!route.capabilities.efforts.is_empty());
    for (budget, accepted) in [
        (0, false),
        (127, false),
        (128, true),
        (1024, true),
        (32768, true),
        (32769, false),
    ] {
        let body: bytes::Bytes = serde_json::to_vec(&json!({"contents":[], "generationConfig":{"thinkingConfig":{"thinkingBudget":budget}}})).unwrap().into();
        let translated = route.translate_request(
            WireProtocol::GeminiGenerate,
            body.clone(),
            Some("gemini-2.5-pro"),
        );
        if accepted {
            assert_eq!(translated.unwrap(), body);
        } else {
            assert!(matches!(translated, Err(GatewayError::Capability { .. })));
        }
    }
    let projection = view.projection(&scope(None), 1001).unwrap();
    let provider = &projection.providers["noli-gemini"];
    assert_eq!(provider.protocol, WireProtocol::GeminiGenerate);
    assert!(provider.models[0].reasoning);
    assert!(provider.capabilities["gemini-2.5-pro"].reasoning);
}

#[test]
fn supplied_policy_snapshot_previews_without_publishing_or_mutating_cache() {
    let (_dir, db, catalog, _) = setup();
    seed(&db, "a", vec![model("claude")]);
    let mut preview = RoutingPolicy::default();
    preview.models.insert(
        ModelPattern::new("claude"),
        ModelRule {
            alias: Some("preview".into()),
            ..Default::default()
        },
    );
    let view = catalog.snapshot_with_policy(&preview, 1001).unwrap();
    assert_eq!(
        view.resolve("preview", &scope(None), 1001).unwrap()[0].upstream_model,
        "claude"
    );
    assert!(
        catalog
            .snapshot(1001)
            .unwrap()
            .resolve("preview", &scope(None), 1001)
            .is_err()
    );
    assert!(db.policy().unwrap().policy.models.is_empty());
    assert_eq!(
        db.catalog_snapshot(&AccountId::new("a"))
            .unwrap()
            .unwrap()
            .models[0]
            .id,
        "claude"
    );
}

#[test]
fn execution_registry_shares_registered_adapter_state() {
    let (_dir, _db, catalog, adapter) = setup();
    let providers = catalog.providers();
    let expected: Arc<dyn ProviderAdapter> = adapter;
    assert!(Arc::ptr_eq(
        providers.get(ProviderFamily::Anthropic).unwrap(),
        &expected
    ));
    assert_eq!(providers.len(), 1);
}

#[test]
fn projection_bounds_budget_efforts_or_drops_them_without_changing_native_profiles() {
    for protocol in [
        WireProtocol::GeminiGenerate,
        WireProtocol::AnthropicMessages,
    ] {
        for (minimum, original_budget, projected_budget) in [
            (1024, 8191, Some(8191)),
            (1024, 8192, Some(8191)),
            (1024, 16384, Some(8191)),
            (9000, 16384, None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let db = Arc::new(GatewayStore::open(dir.path()).unwrap());
            let catalog = CatalogStore::new(db.clone());
            catalog
                .register(MockAdapter::new(ProviderFamily::Gemini, protocol, vec![]))
                .unwrap();
            db.upsert(account("a", ProviderFamily::Gemini, Channel::ApiKey { workspace_id: None }))
                .unwrap();
            let mut discovered = model("budget-model");
            let caps = discovered.capabilities.as_mut().unwrap();
            caps.reasoning = true;
            caps.efforts = vec![Effort::High];
            caps.max_output_tokens = Some(64000);
            caps.effort_mapping = Some(EffortMapping {
                levels: [(Effort::High, EffortEncoding::Budget(original_budget))].into(),
                budget_range: Some((minimum, 63999)),
            });
            seed(&db, "a", vec![discovered]);
            let mut policy = RoutingPolicy::default();
            policy.models.insert(
                ModelPattern::new("budget-model"),
                ModelRule {
                    capabilities: Some(CapabilityOverrides {
                        max_output_tokens: Some(8192),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            );
            db.set_policy(0, policy).unwrap();
            let view = catalog.snapshot(1001).unwrap();
            let route = &view.resolve("budget-model", &scope(None), 1001).unwrap()[0];
            let projection = view.projection(&scope(None), 1001).unwrap();
            let provider =
                &projection.providers[noli_gateway::catalog::list::protocol_binding(protocol)
                    .unwrap()
                    .0];
            let projected = &provider.models[0];
            let projected_caps = &provider.capabilities["budget-model"];
            assert_eq!(projected.max_tokens, 8192);
            assert_eq!(
                route.capabilities.effort_mapping.as_ref().unwrap().levels[&Effort::High],
                EffortEncoding::Budget(original_budget)
            );
            if let Some(budget) = projected_budget {
                assert!(projected.reasoning);
                assert_eq!(projected.thinking.as_ref().unwrap().efforts, [Effort::High]);
                assert_eq!(
                    projected_caps.effort_mapping.as_ref().unwrap().levels[&Effort::High],
                    EffortEncoding::Budget(budget)
                );
                assert!(
                    projected_caps
                        .effort_mapping
                        .as_ref()
                        .unwrap()
                        .accepts_budget(budget)
                );
                assert!(budget < projected.max_tokens);
                if protocol == WireProtocol::GeminiGenerate {
                    assert_eq!(
                        projected.thinking.as_ref().unwrap().effort_budgets[&Effort::High],
                        budget
                    );
                }
                let native: bytes::Bytes = serde_json::to_vec(&match protocol {
                    WireProtocol::GeminiGenerate => json!({"contents":[],"generationConfig":{"maxOutputTokens":8192,"thinkingConfig":{"thinkingBudget":budget}}}),
                    _ => json!({"model":"budget-model","messages":[],"max_tokens":8192,"thinking":{"type":"enabled","budget_tokens":budget}}),
                }).unwrap().into();
                assert_eq!(
                    route
                        .translate_request(protocol, native.clone(), Some("budget-model"))
                        .unwrap(),
                    native
                );
            } else {
                assert!(!projected.reasoning);
                assert!(projected.thinking.is_none());
                assert!(projected_caps.efforts.is_empty());
                assert!(
                    projected_caps
                        .effort_mapping
                        .as_ref()
                        .unwrap()
                        .levels
                        .is_empty()
                );
            }
        }
    }
}

#[test]
fn native_tool_policy_inherits_broad_rules_and_explicit_false_overrides() {
    let (_dir, db, catalog, _) = setup();
    seed(&db, "a", vec![model("claude")]);
    let mut policy = RoutingPolicy::default();
    let broad = ModelRule {
        native_tools: Some(noli_gateway::provider::NativeToolPolicy { x_search: true }),
        ..Default::default()
    };
    policy.models.insert(ModelPattern::new("*"), broad);
    for (revision, specific, expected) in [
        (0, None, true),
        (1, Some(false), false),
        (2, Some(true), true),
    ] {
        policy.models.insert(
            ModelPattern::new("claude"),
            ModelRule {
                native_tools: specific
                    .map(|x_search| noli_gateway::provider::NativeToolPolicy { x_search }),
                ..Default::default()
            },
        );
        db.set_policy(revision, policy.clone()).unwrap();
        let view = catalog.snapshot(1001).unwrap();
        assert_eq!(
            view.resolve("claude", &scope(None), 1001).unwrap()[0]
                .rule
                .native_tools
                .unwrap_or_default()
                .x_search,
            expected
        );
    }
}

#[tokio::test]
#[ignore = "requires Bun and pinned 18.8.2 SDK via NOLI_OMP_SDK_ROOT"]
async fn custom_projection_loads_in_pinned_sdk_with_safe_compaction_defaults() {
    use std::{path::PathBuf, process::Stdio};
    use tokio::io::AsyncWriteExt;
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let catalog = CatalogStore::new(db.clone());
    catalog
        .register(Arc::new(
            noli_gateway::provider::openai_compat::OpenAiCompatibleAdapter::new().unwrap(),
        ))
        .unwrap();
    db.upsert(account(
        "local",
        ProviderFamily::OpenAiCompatible,
        Channel::Custom {
            base_url: "http://127.0.0.1:8080/v1".parse().unwrap(),
        },
    ))
    .unwrap();
    seed(
        &db,
        "local",
        vec![DiscoveredModel {
            id: "custom-endpoint-fixture".into(),
            display_name: None,
            capabilities: None,
        }],
    );
    let view = catalog.snapshot(1001).unwrap();
    let projection = view.projection(&scope(None), 1001).unwrap();
    assert_eq!(
        projection.providers["noli-openai-chat"].capabilities["custom-endpoint-fixture"]
            .context_window,
        None
    );
    let home = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new("bun")
        .arg(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/support/custom_endpoint_consumer.ts"),
        )
        .arg(std::env::var_os("NOLI_OMP_SDK_ROOT").expect("NOLI_OMP_SDK_ROOT"))
        .current_dir(home.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("OMP_NO_UPDATE_CHECK", "1")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&projection).unwrap())
        .await
        .unwrap();
    let output = tokio::time::timeout(std::time::Duration::from_secs(60), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("CUSTOM_ENDPOINT_SDK_OK"));
}

#[tokio::test]
async fn malformed_gpt_reserve_metadata_does_not_erase_other_discovered_models() {
    let (_dir, db, catalog, adapter) = setup();
    let mut malformed = model("gpt-reserve");
    malformed.capabilities.as_mut().unwrap().efforts = vec![Effort::High];
    adapter.replies.lock().push_back(Ok(vec![malformed, model("claude")]));
    DiscoveryWorker::new(catalog.clone(), Arc::new(Access))
        .refresh_at(2000, &CancellationToken::new()).await.unwrap();
    let stored = db.catalog_snapshot(&AccountId::new("a")).unwrap().unwrap();
    assert!(stored.ok);
    assert_eq!(stored.last_good_ms, Some(2000));
    assert_eq!(stored.models.len(), 2);
    let snapshot = catalog.snapshot(2001).unwrap();
    assert!(snapshot.resolve("claude", &scope(None), 2001).is_ok());
    assert!(snapshot.resolve("gpt-reserve", &scope(None), 2001).is_err());
    let rows = snapshot.models();
    let malformed = rows.iter().find(|row| row.id == "gpt-reserve").unwrap();
    assert!(malformed.enabled && !malformed.available && !malformed.stale);
    assert!(malformed.unavailable_reason.as_ref().unwrap().contains("reasoning levels"));
    let projection = snapshot.projection(&scope(None), 2001).unwrap();
    assert_eq!(projection.providers["noli-anthropic"].models[0].id, "claude");
    assert_eq!(projection.unavailable["noli-anthropic/gpt-reserve"],
        noli_gateway::catalog::list::ProjectionUnavailable::InvalidCapabilities);
}

#[test]
fn invalid_and_duplicate_retained_model_ids_are_still_rejected() {
    let (_dir, db, catalog, _) = setup();
    for models in [vec![model("bad\nname")], vec![model("same"), model("same")]] {
        seed(&db, "a", models);
        assert!(matches!(catalog.snapshot(1001), Err(CatalogError::InvalidPolicy(_))));
    }
}

#[test]
fn identical_bare_upstream_ids_pool_families_with_one_omp_row_and_candidate_protocols() {
    let (_dir, db, catalog, _) = setup();
    let mut local = model("shared");
    local.capabilities.as_mut().unwrap().controls.as_mut().unwrap().temperature = false;
    seed(&db, "a", vec![local]);
    let adapter = MockAdapter::new(ProviderFamily::OpenAiCompatible, WireProtocol::OpenAiChat,
        vec![model("shared")]);
    catalog.register(adapter).unwrap();
    db.upsert(account("compatible", ProviderFamily::OpenAiCompatible, Channel::ApiKey { workspace_id: None })).unwrap();
    seed(&db, "compatible", vec![model("shared")]);
    let snapshot = catalog.snapshot(1001).unwrap();
    assert_eq!(snapshot.models().len(), 1);
    assert_eq!(snapshot.models()[0].sources.len(), 2);
    assert_eq!(snapshot.list(&scope(None), 1001).unwrap().data.len(), 1);
    let candidates = snapshot.resolve("shared", &scope(None), 1001).unwrap();
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].protocol, WireProtocol::AnthropicMessages);
    assert_eq!(candidates[1].protocol, WireProtocol::OpenAiChat);
    for candidate in candidates {
        let body = bytes::Bytes::from_static(br#"{"model":"shared","messages":[{"role":"user","content":"hi"}],"max_tokens":100}"#);
        let translated: serde_json::Value = serde_json::from_slice(
            &candidate.translate_request(WireProtocol::OpenAiChat, body, None).unwrap()).unwrap();
        assert_eq!(translated["model"], "shared");
        assert_eq!(translated["max_tokens"], 100);
    }
    let sampling = bytes::Bytes::from_static(br#"{"model":"shared","messages":[{"role":"user","content":"hi"}],"temperature":0.5}"#);
    assert!(matches!(candidates[0].translate_request(WireProtocol::OpenAiChat, sampling.clone(), None),
        Err(GatewayError::Capability { feature, .. }) if feature == "temperature"));
    assert!(candidates[1].translate_request(WireProtocol::OpenAiChat, sampling, None).is_ok());
    let projection = snapshot.projection(&scope(None), 1001).unwrap();
    assert_eq!(projection.providers.values().map(|provider| provider.models.len()).sum::<usize>(), 1);
    assert!(projection.unavailable.is_empty());
    let policy = RoutingPolicy::default();
    let config = noli_gateway::policy::project_router::RouterConfig::from_catalog(policy, snapshot, 1001);
    assert_eq!(config.models["shared"].len(), 2);
    let mut policy = RoutingPolicy::default();
    policy.models.insert(ModelPattern::new("shared"), ModelRule {
        alias: Some("shared-alias".into()), ..Default::default()
    });
    assert_eq!(catalog.snapshot_with_policy(&policy, 1001).unwrap()
        .resolve("shared-alias", &scope(None), 1001).unwrap().len(), 2);
}

#[test]
fn claude_code_shortcuts_alias_their_model_on_every_account_and_channel() {
    let (_dir, db, catalog, _) = setup();
    for id in ["plan", "legacy"] {
        db.upsert(account(id, ProviderFamily::Anthropic, Channel::Subscription)).unwrap();
    }
    let shortcut = |id: &str, target: Option<&str>| {
        let mut row = model(id);
        let metadata = row.capabilities.as_mut().unwrap().metadata.get_or_insert_with(Default::default);
        metadata.visibility = Some("shortcut".into());
        metadata.variant_of = target.map(Into::into);
        row
    };
    // "a" is an API key listing the model; "plan" reports what its shortcuts
    // resolve to; "legacy" kept a row from before targets were recorded.
    seed(&db, "a", vec![model("claude-opus-5-5")]);
    seed(&db, "plan", vec![shortcut("default", Some("claude-opus-5-5")), shortcut("opusplan", None), model("claude-opus-5-5")]);
    seed(&db, "legacy", vec![shortcut("default", None), model("claude-opus-5-5")]);
    let snapshot = catalog.snapshot(1001).unwrap();
    let routes = |snapshot: &noli_gateway::catalog::Catalog, id: &str| snapshot.resolve(id, &scope(None), 1001).unwrap().iter()
        .map(|candidate| (candidate.account.as_str().to_owned(), candidate.upstream_model.clone(), candidate.requested_model.clone()))
        .collect::<Vec<_>>();
    let opus = |account: &str| (account.to_owned(), "claude-opus-5-5".to_owned(), "default".to_owned());
    assert_eq!(routes(&snapshot, "default"), [opus("a"), opus("legacy"), opus("plan")], "subscription and API-key accounts serve the shortcut as the model");
    let listed = snapshot.models().into_iter().find(|model| model.id == "default").unwrap();
    let metadata = listed.capabilities.metadata.as_ref().unwrap();
    assert_eq!((metadata.visibility.as_deref(), metadata.variant_of.as_deref()), (Some("shortcut"), Some("claude-opus-5-5")));
    assert_eq!(listed.sources.len(), 3);
    // An unresolved shortcut keeps its own native route.
    assert_eq!(routes(&snapshot, "opusplan"), [("plan".to_owned(), "opusplan".to_owned(), "opusplan".to_owned())]);
    // A role pinned to the shortcut validates and routes to every source.
    let mut policy = RoutingPolicy::default();
    policy.roles.insert(noli_gateway::policy::RoleName::new("default"), noli_gateway::policy::RoleRoute {
        primary: noli_gateway::policy::ModelRef::new("default"), effort: None, fallbacks: vec![],
    });
    let config = noli_gateway::policy::project_router::RouterConfig::from_catalog(policy, snapshot, 1001);
    assert_eq!(config.models["default"].len(), 3);
    // Plans that disagree (`default` is Sonnet on one, Opus on the other) keep
    // the shortcut's native route on each subscription, never losing it.
    seed(&db, "legacy", vec![shortcut("default", Some("claude-sonnet-5-5")), model("claude-sonnet-5-5")]);
    let snapshot = catalog.snapshot(1001).unwrap();
    let native = |account: &str| (account.to_owned(), "default".to_owned(), "default".to_owned());
    assert_eq!(routes(&snapshot, "default"), [native("legacy"), native("plan")]);
}

#[test]
fn mixed_family_aliases_do_not_hide_real_upstream_collisions() {
    let (_dir, db, catalog, _) = setup();
    seed(&db, "a", vec![model("claude")]);
    catalog.register(MockAdapter::new(ProviderFamily::OpenAiCompatible, WireProtocol::OpenAiChat,
        vec![model("other")])).unwrap();
    db.upsert(account("compatible", ProviderFamily::OpenAiCompatible, Channel::ApiKey { workspace_id: None })).unwrap();
    seed(&db, "compatible", vec![model("other")]);
    let mut policy = RoutingPolicy::default();
    policy.models.insert(ModelPattern::new("claude"), ModelRule {
        alias: Some("other".into()), ..Default::default()
    });
    assert!(matches!(catalog.snapshot_with_policy(&policy, 1001),
        Err(CatalogError::Collision(selector)) if selector == "other"));
}

#[test]
fn codex_unknown_output_uses_only_sdk_sizing_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let catalog = CatalogStore::new(db.clone());
    catalog.register(MockAdapter::new(ProviderFamily::OpenAi, WireProtocol::OpenAiResponses,
        vec![])).unwrap();
    db.upsert(account("sub", ProviderFamily::OpenAi, Channel::Subscription)).unwrap();
    for context in [Some(272_000), None] {
        let mut discovered = model("gpt-reserve");
        let caps = discovered.capabilities.as_mut().unwrap();
        caps.context_window = context;
        caps.max_output_tokens = None;
        caps.controls.as_mut().unwrap().max_tokens = false;
        seed(&db, "sub", vec![discovered]);
        let snapshot = catalog.snapshot(1001).unwrap();
        let route = &snapshot.resolve("gpt-reserve", &scope(None), 1001).unwrap()[0];
        assert_eq!(route.capabilities.max_output_tokens, None);
        let projection = snapshot.projection(&scope(None), 1001).unwrap();
        let codex = &projection.providers["noli-codex"];
        assert_eq!(codex.models.len(), 1);
        assert_eq!(codex.models[0].max_tokens, 16_384);
        assert_eq!(codex.capabilities["gpt-reserve"].context_window, context);
        assert_eq!(codex.capabilities["gpt-reserve"].max_output_tokens, None);
        let body = bytes::Bytes::from_static(br#"{"model":"gpt-reserve","input":"hi","stream":true}"#);
        let translated: serde_json::Value = serde_json::from_slice(
            &route.translate_request(WireProtocol::CodexResponses, body, None).unwrap()).unwrap();
        assert!(translated.get("max_output_tokens").is_none());
        assert!(projection.unavailable.is_empty());
    }
}

#[test]
fn provider_and_account_model_disables_retain_all_sources_without_serving_them() {
    let (_dir, db, catalog, _) = setup();
    for id in ["a", "b"] {
        db.upsert(account(id, ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None })).unwrap();
        seed(&db, id, vec![model("shared")]);
    }
    catalog.register(MockAdapter::new(ProviderFamily::OpenAiCompatible, WireProtocol::OpenAiChat,
        vec![model("shared")])).unwrap();
    db.upsert(account("compatible", ProviderFamily::OpenAiCompatible, Channel::ApiKey { workspace_id: None })).unwrap();
    seed(&db, "compatible", vec![model("shared")]);
    let mut policy = RoutingPolicy::default();
    for selector in ["account:a/shared", "openai-compatible/*"] {
        policy.models.insert(ModelPattern::new(selector), ModelRule { hidden: true, ..Default::default() });
    }
    let snapshot = catalog.snapshot_with_policy(&policy, 1001).unwrap();
    let row = &snapshot.models()[0];
    assert!(row.enabled && row.available);
    assert_eq!(row.accounts, 3);
    assert_eq!(row.sources.iter().map(|source| (source.account_id.as_str(), source.enabled)).collect::<Vec<_>>(),
        [("a", false), ("b", true), ("compatible", false)]);
    let candidates = snapshot.resolve("shared", &scope(None), 1001).unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].account.as_str(), "b");
    policy.models.insert(ModelPattern::new("shared"), ModelRule { hidden: true, ..Default::default() });
    let snapshot = catalog.snapshot_with_policy(&policy, 1001).unwrap();
    assert_eq!(snapshot.models()[0].sources.len(), 3);
    assert!(!snapshot.models()[0].enabled && !snapshot.models()[0].available);
    assert!(snapshot.resolve("shared", &scope(None), 1001).is_err());
    assert!(snapshot.list(&scope(None), 1001).unwrap().data.is_empty());
    let projection = snapshot.projection(&scope(None), 1001).unwrap();
    assert!(projection.providers.is_empty() && projection.unavailable.is_empty());
}

#[test]
fn qualified_alias_and_prefix_metadata_updates_only_the_selected_sources() {
    let (_dir, db, catalog, _) = setup();
    for id in ["a", "b"] {
        db.upsert(account(id, ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None })).unwrap();
        seed(&db, id, vec![model("shared")]);
    }
    catalog.register(MockAdapter::new(
        ProviderFamily::OpenAi,
        WireProtocol::OpenAiResponses,
        vec![model("shared")],
    )).unwrap();
    db.upsert(account("api", ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None })).unwrap();
    seed(&db, "api", vec![model("shared")]);
    let mut base = RoutingPolicy::default();
    base.models.insert(ModelPattern::new("shared"), ModelRule {
        alias: Some("fast".into()), ..Default::default()
    });
    base.accounts.insert(AccountId::new("a"), AccountRule {
        prefix: Some("work".into()), ..Default::default()
    });
    for (selector, requested, accounts, provider) in [
        ("anthropic/fast", "fast", &["a", "b"][..], "noli-anthropic"),
        ("openai/fast", "fast", &["api"][..], "noli-anthropic"),
        ("account:a/fast", "fast", &["a"][..], "noli-anthropic"),
        ("anthropic/work/shared", "work/shared", &["a"][..], "noli-anthropic"),
        ("anthropic/work/fast", "work/fast", &["a"][..], "noli-anthropic"),
        ("account:a/work/shared", "work/shared", &["a"][..], "noli-anthropic"),
        ("account:a/work/fast", "work/fast", &["a"][..], "noli-anthropic"),
    ] {
        let mut policy = base.clone();
        policy.models.insert(ModelPattern::new(selector), ModelRule {
            display_name: Some("Chosen source".into()),
            capabilities: Some(CapabilityOverrides {
                context_window: Some(100_000),
                max_output_tokens: Some(6000),
            }),
            ..Default::default()
        });
        let snapshot = catalog.snapshot_with_policy(&policy, 1001).unwrap();
        for id in ["shared", "fast", "work/shared", "work/fast"] {
            let candidates = snapshot.resolve(id, &scope(None), 1001).unwrap();
            assert_eq!(candidates.len(), if id.starts_with("work/") { 1 } else { 3 });
            for candidate in candidates {
                let selected = id == requested && accounts.contains(&candidate.account.as_str());
                assert_eq!(candidate.upstream_model, "shared");
                assert_eq!(candidate.name, if selected { "Chosen source" } else { "Model shared" }, "{selector}: {id}");
                assert_eq!(candidate.capabilities.context_window, Some(if selected { 100_000 } else { 200_000 }));
                assert_eq!(candidate.capabilities.max_output_tokens, Some(if selected { 6000 } else { 8192 }));
            }
        }
        let rows = snapshot.models();
        let row = rows.iter().find(|row| row.id == requested).unwrap();
        assert!(row.enabled && row.available);
        assert_eq!(row.sources.len(), if requested.starts_with("work/") { 1 } else { 3 });
        assert_eq!(row.capabilities.context_window, Some(100_000));
        assert_eq!(row.capabilities.max_output_tokens, Some(6000));
        let narrow = scope(Some(&[requested]));
        let listed = snapshot.list(&narrow, 1001).unwrap();
        assert_eq!(listed.data.iter().map(|model| model.id.as_str()).collect::<Vec<_>>(), [requested]);
        let projection = snapshot.projection(&narrow, 1001).unwrap();
        assert_eq!(projection.providers.len(), 1, "{selector}");
        let projected = &projection.providers[provider].models[0];
        assert_eq!(projected.id, requested);
        // The majority Anthropic group remains the picker source even when
        // the smaller OpenAI group is the one whose metadata was changed.
        let projected_selected = accounts.contains(&"a");
        assert_eq!(projected.name, if projected_selected { "Chosen source" } else { "Model shared" });
        // Any serving route may be selected; the picker must honor the narrowest
        // source even when another protocol supplies its native presentation.
        assert_eq!(projected.context_window, 100_000);
        assert_eq!(projected.max_tokens, 6000);
        assert!(projection.unavailable.is_empty());
        for excluded in ["shared", "fast", "work/shared", "work/fast"] {
            if excluded != requested {
                assert!(matches!(snapshot.resolve(excluded, &narrow, 1001),
                    Err(GatewayError::ModelNotFound { .. })));
            }
        }
        // Source-qualified policy names are not additional client selectors.
        assert!(matches!(snapshot.resolve(selector, &scope(None), 1001),
            Err(GatewayError::ModelNotFound { .. })));
    }
}

#[test]
fn qualified_alias_and_prefix_hidden_rules_do_not_hide_other_selectors_or_sources() {
    let (_dir, db, catalog, _) = setup();
    for id in ["a", "b"] {
        db.upsert(account(id, ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None })).unwrap();
        seed(&db, id, vec![model("shared")]);
    }
    catalog.register(MockAdapter::new(
        ProviderFamily::OpenAi,
        WireProtocol::OpenAiResponses,
        vec![model("shared")],
    )).unwrap();
    db.upsert(account("api", ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None })).unwrap();
    seed(&db, "api", vec![model("shared")]);
    let mut base = RoutingPolicy::default();
    base.models.insert(ModelPattern::new("shared"), ModelRule {
        alias: Some("fast".into()), ..Default::default()
    });
    base.accounts.insert(AccountId::new("a"), AccountRule {
        prefix: Some("work".into()), ..Default::default()
    });
    for (selector, requested, hidden) in [
        ("anthropic/fast", "fast", &["a", "b"][..]),
        ("openai/fast", "fast", &["api"][..]),
        ("account:a/fast", "fast", &["a"][..]),
        ("anthropic/work/shared", "work/shared", &["a"][..]),
        ("anthropic/work/fast", "work/fast", &["a"][..]),
        ("account:a/work/shared", "work/shared", &["a"][..]),
        ("account:a/work/fast", "work/fast", &["a"][..]),
    ] {
        let mut policy = base.clone();
        policy.models.insert(ModelPattern::new(selector), ModelRule {
            hidden: true, ..Default::default()
        });
        let snapshot = catalog.snapshot_with_policy(&policy, 1001).unwrap();
        for id in ["shared", "fast", "work/shared", "work/fast"] {
            let source_accounts = if id.starts_with("work/") { &["a"][..] } else { &["a", "api", "b"][..] };
            let expected = source_accounts.iter().copied()
                .filter(|account| id != requested || !hidden.contains(account))
                .collect::<Vec<_>>();
            let rows = snapshot.models();
            let row = rows.iter().find(|row| row.id == id).unwrap();
            assert_eq!(row.sources.len(), source_accounts.len());
            assert_eq!(row.enabled, !expected.is_empty());
            assert_eq!(row.available, !expected.is_empty());
            for source in &row.sources {
                let enabled = expected.contains(&source.account_id.as_str());
                assert_eq!(source.enabled, enabled, "{selector}: {id}");
                assert_eq!(source.available, enabled, "{selector}: {id}");
                assert_eq!(source.unavailable_reason, None);
            }
            let narrow = scope(Some(&[id]));
            let listed = snapshot.list(&narrow, 1001).unwrap();
            let projection = snapshot.projection(&narrow, 1001).unwrap();
            if expected.is_empty() {
                assert!(matches!(snapshot.resolve(id, &narrow, 1001),
                    Err(GatewayError::ModelNotFound { .. })));
                assert!(listed.data.is_empty());
                assert!(projection.providers.is_empty());
            } else {
                let candidates = snapshot.resolve(id, &narrow, 1001).unwrap();
                assert_eq!(candidates.iter().map(|candidate| candidate.account.as_str()).collect::<Vec<_>>(), expected);
                assert_eq!(listed.data.len(), 1);
                assert_eq!(listed.data[0].id, id);
                assert_eq!(projection.providers.values().map(|provider| provider.models.len()).sum::<usize>(), 1);
            }
            assert!(projection.unavailable.is_empty());
        }
        assert!(matches!(snapshot.resolve(selector, &scope(None), 1001),
            Err(GatewayError::ModelNotFound { .. })));
    }
}

#[test]
fn enabled_unavailable_sources_keep_their_reason_when_another_provider_serves_the_model() {
    let (_dir, db, catalog, _) = setup();
    seed(&db, "a", vec![model("shared")]);
    catalog.register(MockAdapter::new(
        ProviderFamily::OpenAi,
        WireProtocol::OpenAiResponses,
        vec![model("shared")],
    )).unwrap();
    for (state, controls, reason) in [
        (AccountState::NeedsSignIn { reason: "Reconnect".into() }, true, "account needs sign-in"),
        (AccountState::Ready, false, "Noli has no verified request compatibility profile for this discovered model"),
    ] {
        let mut unavailable = account("api", ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None });
        unavailable.state = state;
        db.upsert(unavailable).unwrap();
        let mut discovered = model("shared");
        if !controls {
            discovered.capabilities.as_mut().unwrap().controls = None;
        }
        seed(&db, "api", vec![discovered]);
        let snapshot = catalog.snapshot(1001).unwrap();
        let rows = snapshot.models();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert!(row.enabled && row.available);
        assert_eq!(row.unavailable_reason, None);
        assert_eq!(row.protocol, Some(WireProtocol::AnthropicMessages));
        assert_eq!(row.sources.len(), 2);
        let ready = &row.sources[0];
        assert_eq!(ready.account_id.as_str(), "a");
        assert_eq!(ready.provider, "anthropic");
        assert!(ready.enabled && ready.available);
        assert_eq!(ready.unavailable_reason, None);
        let unavailable = &row.sources[1];
        assert_eq!(unavailable.account_id.as_str(), "api");
        assert_eq!(unavailable.provider, "openai");
        assert!(unavailable.enabled);
        assert!(!unavailable.available);
        assert_eq!(unavailable.unavailable_reason.as_deref(), Some(reason));
        let candidates = snapshot.resolve("shared", &scope(None), 1001).unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].account.as_str(), "a");
        assert_eq!(snapshot.list(&scope(None), 1001).unwrap().data[0].id, "shared");
        let projection = snapshot.projection(&scope(None), 1001).unwrap();
        assert_eq!(projection.providers.len(), 1);
        assert_eq!(projection.providers["noli-anthropic"].models[0].id, "shared");
        assert!(projection.unavailable.is_empty());
    }
    db.upsert(account("api", ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None })).unwrap();
    seed(&db, "api", vec![model("shared")]);
    let snapshot = catalog.snapshot(1001).unwrap();
    assert_eq!(snapshot.resolve("shared", &scope(None), 1001).unwrap().len(), 2);
    let rows = snapshot.models();
    assert!(rows[0].sources.iter().all(|source| source.enabled && source.available && source.unavailable_reason.is_none()));
    assert_eq!(rows[0].protocol, None);
}

#[test]
fn disabled_sources_do_not_enforce_serving_effort_maps_or_erase_ready_candidates() {
    let (_dir, db, catalog, _) = setup();
    for (id, effort) in [("a", Effort::High), ("b", Effort::Low)] {
        db.upsert(account(id, ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None })).unwrap();
        let mut discovered = model("claude");
        let caps = discovered.capabilities.as_mut().unwrap();
        caps.reasoning = true;
        caps.efforts = vec![effort];
        caps.effort_mapping = Some(EffortMapping {
            levels: [(effort, EffortEncoding::Level(effort))].into(),
            budget_range: None,
        });
        seed(&db, id, vec![discovered]);
    }
    let mut policy = RoutingPolicy::default();
    policy.models.insert(ModelPattern::new("claude"), ModelRule {
        effort_map: [(Effort::Medium, "high".into())].into(), ..Default::default()
    });
    assert!(matches!(catalog.snapshot_with_policy(&policy, 1001),
        Err(CatalogError::InvalidPolicy("undeclared target effort"))));
    for hidden_model in [false, true] {
        let mut disabled = policy.clone();
        if hidden_model {
            disabled.models.insert(ModelPattern::new("account:b/claude"), ModelRule {
                hidden: true, ..Default::default()
            });
        } else {
            disabled.accounts.insert(AccountId::new("b"), AccountRule {
                enabled: false, ..Default::default()
            });
        }
        let snapshot = catalog.snapshot_with_policy(&disabled, 1001).unwrap();
        let candidates = snapshot.resolve("claude", &scope(None), 1001).unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].account.as_str(), "a");
        assert_eq!(candidates[0].capabilities.effort_mapping.as_ref().unwrap().levels[&Effort::Medium],
            EffortEncoding::Level(Effort::High));
        let row = &snapshot.models()[0];
        assert!(row.available && row.enabled);
        assert_eq!(row.sources.len(), 2);
        assert!(row.sources.iter().any(|source| source.account_id.as_str() == "b" && !source.enabled));
        let projection = snapshot.projection(&scope(None), 1001).unwrap();
        assert_eq!(projection.providers["noli-anthropic"].models.len(), 1);
        assert!(projection.providers["noli-anthropic"].models[0].thinking.as_ref().unwrap()
            .efforts.contains(&Effort::Medium));
        assert!(projection.unavailable.is_empty());
    }
    let mut unhealthy = account("b", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    unhealthy.state = AccountState::NeedsSignIn { reason: "Reconnect".into() };
    db.upsert(unhealthy).unwrap();
    let snapshot = catalog.snapshot_with_policy(&policy, 1001).unwrap();
    assert_eq!(snapshot.resolve("claude", &scope(None), 1001).unwrap().len(), 1);
    assert_eq!(snapshot.models()[0].sources.len(), 2);
}

#[test]
fn context_pricing_caps_native_rows_at_the_premium_tier_through_aliases() {
    let (_dir, db, catalog, _) = setup();
    seed(&db, "a", vec![model("claude-haiku-5-5"), model("claude-sonnet-5-5")]);
    let mut policy = RoutingPolicy::default();
    policy.models.insert(ModelPattern::new("claude-haiku-5-5"), ModelRule { alias: Some("fast".into()), ..Default::default() });
    let snapshot = catalog.snapshot_with_policy(&policy, 1000).unwrap();
    assert_eq!(snapshot.context_pricing("fast").unwrap().above_tokens, Some(100_000));
    let flat = snapshot.context_pricing("claude-sonnet-5-5").unwrap();
    assert_eq!(flat.pricing, "flat");
    assert!(flat.above_tokens.is_none());
    let window = |id: &str| snapshot.models().into_iter().find(|model| model.id == id).unwrap().capabilities.context_window.unwrap();
    let projection = snapshot.projection(&scope(None), 1000).unwrap();
    let row = |id: &str| projection.providers["noli-anthropic"].models.iter().find(|model| model.id == id).unwrap();
    // OMP's tier pair: standard-pricing window by default, the full window under Extended Context.
    assert!(window("fast") > 100_000);
    assert_eq!((row("fast").context_window, row("fast").max_context_window), (100_000, Some(window("fast"))));
    assert_eq!(row("fast").cost.long_context.as_ref().map(|tier| tier.input_threshold), Some(100_000));
    assert_eq!(row("claude-sonnet-5-5").context_window, window("claude-sonnet-5-5"));
    assert!(row("claude-sonnet-5-5").cost.long_context.is_none());
}
