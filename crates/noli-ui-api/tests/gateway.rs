//! Gateway request/result and admission metadata contracts.
#![allow(clippy::unwrap_used)]
use noli_ui_api::gateway::*;
use noli_ui_api::{
    CommandId, CommandRequest, Effect, Scope, StreamItem, StreamRequest, Target, UiCommand,
    UiCommandResult,
};
use serde_json::{Value, json};

#[test]
fn oauth_start_requires_explicit_credential_scope() {
    for sync in ["this_machine", "fleet"] {
        let value = json!({"op":"login.start", "provider":"claude", "reconnect_account":null, "sync":sync});
        let request: GatewayRequest = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(request).unwrap(), value);
    }
    assert!(serde_json::from_value::<GatewayRequest>(json!({"op":"login.start", "provider":"claude"})).is_err());
}

fn account() -> Value {
    json!({
        "id":"account", "provider":"anthropic", "provider_label":"Anthropic", "label":"Work",
        "kind":"subscription", "plan":"Pro", "status":{"status":"ready"}, "quota":[], "credits":[], "rate_limit":null,
        "synced":{"kind":"everywhere"}, "enabled":true, "order":1, "weight":1, "models":3
    })
}
fn query() -> Value {
    json!({ "from_ms":0, "to_ms":1000, "machines":{"scope":"fleet"},
    "accounts":null, "models":null, "thread_id":null, "component":null })
}
fn policy() -> Value {
    let document = json!({"schedule":"balanced", "default_effort":"auto", "image_generation":"enabled", "keep_conversations_together":true,
        "roles":{}, "switch_models_when":{"limit_reached":true,"unavailable":true,"overloaded":false},
        "switch_back":"when_available", "models":{}, "favorite_models":{}, "auto_compaction":true, "extended_context":false,
        "prewalk":{"enabled":false,"target":"@smol"}, "auto_model":{"enabled":true,"default_for_new_threads":true}, "background_usage_polling":false, "api_key_fallback":false, "accounts":{}, "patience":{"max_wait_s":30,"accounts_per_round":null}});
    json!({"revision":1, "scope":{"scope":"fleet"}, "overrides":[], "conflicts":[], "preview":[],
        "policy":document, "fleet_policy":document})
}

#[test]
fn image_surface_policy_roundtrips_all_modes() {
    for mode in ["enabled", "disabled", "endpoints_only", "passthrough"] {
        let mut value = policy();
        value["policy"]["image_generation"] = mode.into();
        let view: PolicyView = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(view).unwrap(), value);
    }
    let mut legacy = policy();
    legacy["policy"]
        .as_object_mut()
        .unwrap()
        .remove("image_generation");
    let view: PolicyView = serde_json::from_value(legacy).unwrap();
    assert_eq!(view.policy.image_generation, ImageMode::Enabled);
}

#[test]
fn additive_effort_fields_default_in_legacy_policy_and_empty_catalogs() {
    let mut legacy = policy()["policy"].clone();
    legacy.as_object_mut().unwrap().remove("default_effort");
    legacy.as_object_mut().unwrap().remove("favorite_models");
    legacy.as_object_mut().unwrap().remove("api_key_fallback");
    let decoded: RoutingPolicyDto = serde_json::from_value(legacy).unwrap();
    assert_eq!(decoded.default_effort, "auto");
    assert!(decoded.favorite_models.is_empty());
    assert!(decoded.api_key_fallback, "an older server's policy means API-key fallback on");
    let legacy_catalog = json!({"models":[],"roles":[],"fetched_ms":null,"refreshing":false,"error":"unavailable"});
    let catalog: noli_ui_api::ModelCatalog = serde_json::from_value(legacy_catalog).unwrap();
    assert_eq!(catalog.default_effort, "auto");
    assert!(catalog.favorites.is_empty());
    assert!(noli_ui_api::ModelCatalog::default().favorites.is_empty());
    assert_eq!(noli_ui_api::ModelCatalog::default().default_effort, "auto");
    assert_eq!(serde_json::to_value(catalog).unwrap()["default_effort"], "auto");
    let rule: ModelRuleDto = serde_json::from_value(json!({
        "alias":null,"display_name":null,"hidden":false,"payload_defaults":{},"payload_overrides":{},"payload_filters":[],"effort_map":{}
    })).unwrap();
    assert!(rule.disabled_efforts.is_empty());
}

#[test]
fn auto_model_policy_and_catalog_preserve_independent_new_thread_defaults() {
    use noli_ui_api::gateway::policy::AutoModelPolicyDto;
    let legacy: AutoModelPolicyDto = serde_json::from_value(json!({"enabled": false})).unwrap();
    assert!(!legacy.enabled);
    assert!(legacy.default_for_new_threads);
    assert!(AutoModelPolicyDto::default().default_for_new_threads);
    let legacy_catalog: noli_ui_api::ModelCatalog = serde_json::from_value(json!({
        "models": [], "roles": [], "fetched_ms": null, "refreshing": false, "error": null
    })).unwrap();
    assert!(legacy_catalog.auto_model_default_for_new_threads);
    assert!(noli_ui_api::ModelCatalog::default().auto_model_default_for_new_threads);
    for enabled in [false, true] {
        for default_for_new_threads in [false, true] {
            let policy = AutoModelPolicyDto { enabled, default_for_new_threads };
            let decoded: AutoModelPolicyDto = serde_json::from_value(serde_json::to_value(&policy).unwrap()).unwrap();
            assert_eq!(decoded, policy);
            let catalog = noli_ui_api::ModelCatalog {
                auto_model_enabled: enabled,
                auto_model_default_for_new_threads: default_for_new_threads,
                ..Default::default()
            };
            let decoded: noli_ui_api::ModelCatalog = serde_json::from_value(serde_json::to_value(&catalog).unwrap()).unwrap();
            assert_eq!(decoded, catalog);
        }
    }
}
fn login() -> Value {
    json!({"login_id":"login","provider_label":"Anthropic", "phase":{"phase":"open_browser","url":"https://example.test/authorize","code":"USER-CODE"},"started_ms":1,"updated_ms":2})
}
fn rates() -> Value {
    json!({"input":1.0,"output":5.0,"cache_read":0.1,"cache_write":1.5,"cache_write_5m":1.25,"cache_write_1h":2.0,"reasoning":null,"image":null,"web_search":null})
}
fn price() -> Value {
    json!({"model":"model","model_label":"Model","rates":rates(),"effective_from_ms":1,"source_label":"Custom","overridden":true})
}
fn pricing() -> Value {
    json!({"updated_ms":null,"refreshing":false,"stale":true,"models":0,"message":null})
}
fn grant() -> Value {
    json!({"peer":"peer","machine_label":"Laptop","domains":["gateway.policy"],"online":true})
}
fn totals() -> Value {
    serde_json::to_value(UsageTotals::default()).unwrap()
}

/// Every operation has an independently specified wire example and classification.
fn cases() -> Vec<(Value, Option<Value>, Effect, Scope)> {
    vec![
        (json!({"op":"compatible.get"}), Some(json!("[]")), Effect::Read, Scope::Admin),
        (json!({"op":"compatible.set","configuration":"[]"}), None, Effect::Mutate, Scope::Admin),
        (
            json!({"op":"accounts.list"}),
            Some(json!([account()])),
            Effect::Read,
            Scope::Read,
        ),
        (
            json!({"op":"accounts.update","account_id":"account","label":"New","enabled":true,"order":2,"weight":3,"sync":"this_machine"}),
            Some(account()),
            Effect::Mutate,
            Scope::Admin,
        ),
        (
            json!({"op":"accounts.remove","account_id":"account","everywhere":true}),
            None,
            Effect::Mutate,
            Scope::Admin,
        ),
        (
            json!({"op":"accounts.check_now","account_id":"account"}),
            None,
            Effect::Refresh,
            Scope::Admin,
        ),
        (
            json!({"op":"login.providers"}),
            Some(json!([{"provider":"claude","label":"Claude","method":{"method":"browser"}}])),
            Effect::Read,
            Scope::Read,
        ),
        (
            json!({"op":"login.start","provider":"claude","reconnect_account":null,"sync":"this_machine"}),
            Some(login()),
            Effect::Ephemeral,
            Scope::Admin,
        ),
        (
            json!({"op":"login.input","login_id":"login","code":"synthetic-login-code"}),
            None,
            Effect::Ephemeral,
            Scope::Admin,
        ),
        (
            json!({"op":"login.cancel","login_id":"login"}),
            None,
            Effect::Ephemeral,
            Scope::Admin,
        ),
        (
            json!({"op":"keys.check","secret":"synthetic-test-value","provider":null,"base_url":null}),
            Some(
                json!({"provider":"anthropic","provider_label":"Anthropic","detected":"from_key","result":{"result":"works","models":3,"examples":["Model"],"suggested_label":"Work"}}),
            ),
            Effect::Ephemeral,
            Scope::Admin,
        ),
        (
            json!({"op":"keys.add","secret":"synthetic-test-value","provider":"anthropic","label":null,"base_url":null,"sync":"fleet"}),
            Some(account()),
            Effect::Ephemeral,
            Scope::Admin,
        ),
        (
            json!({"op":"policy.get","scope":{"scope":"this_machine"}}),
            Some(policy()),
            Effect::Read,
            Scope::Read,
        ),
        (
            json!({"op":"policy.set","expected":1,"scope":{"scope":"machine","machine_id":"machine"},"edit":{"action":"set","field":"schedule","value":"fastest"}}),
            Some(policy()),
            Effect::Mutate,
            Scope::Admin,
        ),
        (
            json!({"op":"policy.resolve","field":"schedule","choose":{"author_machine":"machine","sequence":4}}),
            Some(policy()),
            Effect::Mutate,
            Scope::Admin,
        ),
        (
            json!({"op":"policy.preview","scope":{"scope":"fleet"},"edit":{"action":"default","field":"/schedule"}}),
            Some(policy()),
            Effect::Read,
            Scope::Read,
        ),
        (
            json!({"op":"policy.conflicts"}),
            Some(json!([])),
            Effect::Read,
            Scope::Read,
        ),
        (
            json!({"op":"catalog.list","scope":{"scope":"this_machine"}}),
            Some(
                json!([{"id":"model","name":"Model","provider_label":"Anthropic","context":200000,"modalities":["text","image"],"reasoning_levels":["high"],"allowed_reasoning_levels":["high"],"accounts":2,"enabled":true,"sources":[{"account_id":"account","provider":"anthropic","label":"Work","enabled":true,"available":true,"unavailable_reason":null,"channel":"subscription","upstream_model":"upstream-model","context_window":200000,"max_output_tokens":64000,"metadata":null,"controls":null,"strict_tools":true}],"stale":false,"status":"Ready","context_pricing":null,"metadata":null,"controls":null,"strict_tools":true,"max_output_tokens":64000}]),
            ),
            Effect::Read,
            Scope::Read,
        ),
        (
            json!({"op":"models.comparison"}),
            Some(json!({
                "policy_revision":1,"enabled":true,"main_model":null,"judge_model":null,
                "main_name":null,"judge_name":null,"judge_inherits_main":true,
                "data":{"source":"public model-data","snapshot_id":null,"digest":null,"origin":"unavailable","checked_ms":null,"published_ms":null,"stale":true,"status":"unavailable"},
                "pairs":[],"exclusions":[],
                "frontier":{"total":0,"shown_to_judge":0,"limit":24,"strategy":"complete"},
                "context_reserve_tokens":32768,"task_context_note":"First-submit eligibility is task-specific."
            })),
            Effect::Read,
            Scope::Read,
        ),
        (
            json!({"op":"usage.overview","query":query()}),
            Some(json!({"totals":totals(),"plan_savings":{"accounts":1,"api_equivalent_usd":{"usd":100.0,"quality":"reported","completeness":"complete"},"configured_plan_cost_usd":20.0,"value_ratio":5.0,"missing_price_accounts":[],"unlisted_accounts":[{"account_id":"historical","label":"Max","monthly_plan_usd":0.0}],"uses_fleet_prices":true,"account_selection_complete":true},"quota":[],"freshness":[]})),
            Effect::Read,
            Scope::Read,
        ),
        (
            json!({"op":"usage.breakdown","query":query(),"by":"machine","limit":10}),
            Some(json!([{"key":"machine","label":"Laptop","totals":totals()}])),
            Effect::Read,
            Scope::Read,
        ),
        (
            json!({"op":"usage.series","query":query(),"bucket":"hour"}),
            Some(json!([{"start_ms":1,"totals":totals()}])),
            Effect::Read,
            Scope::Read,
        ),
        (
            json!({"op":"usage.requests","query":query(),"before":null,"limit":200}),
            Some(json!({"rows":[],"next":null})),
            Effect::Read,
            Scope::Read,
        ),
        (
            json!({"op":"usage.messages","thread_id":"thread","response_ids":["response"]}),
            Some(json!([{"response_id":"response","model_label":"Model","included":false,"totals":totals()}])),
            Effect::Read,
            Scope::Read,
        ),
        (
            json!({"op":"usage.projects","keys":["[\"machine\",\"project\"]"]}),
            Some(json!([{"key":"[\"machine\",\"project\"]","name":"Noli","repository_key":"git.example.com/team/noli",
                "icon":{"source_hash":"0".repeat(64),"data_url":"data:image/png;base64,AAAA"}}])),
            Effect::Read,
            Scope::Read,
        ),
        (
            json!({"op":"pricing.list","model":null}),
            Some(json!([price()])),
            Effect::Read,
            Scope::Read,
        ),
        (
            json!({"op":"pricing.set","model":"model","rates":rates(),"effective_from_ms":1}),
            Some(price()),
            Effect::Mutate,
            Scope::Admin,
        ),
        (
            json!({"op":"pricing.refresh"}),
            Some(pricing()),
            Effect::Refresh,
            Scope::Admin,
        ),
        (
            json!({"op":"fleet.grants"}),
            Some(json!([grant()])),
            Effect::Read,
            Scope::Admin,
        ),
        (
            json!({"op":"fleet.grant","peer":"peer","domains":["gateway.policy","gateway.secrets"]}),
            Some(grant()),
            Effect::Mutate,
            Scope::Admin,
        ),
        (
            json!({"op":"fleet.revoke","peer":"peer","domains":["gateway.secrets"]}),
            Some(grant()),
            Effect::Mutate,
            Scope::Admin,
        ),
        (
            json!({"op":"fleet.replicas"}),
            Some(json!([{"peer":"peer","machine_label":"Phone","basis":"controller_only","controller":true}])),
            Effect::Read,
            Scope::Admin,
        ),
        (
            json!({"op":"fleet.replica","peer":"peer","replicate":true}),
            Some(json!([{"peer":"peer","machine_label":"Laptop","basis":"host_approved","controller":true}])),
            Effect::Mutate,
            Scope::Admin,
        ),
    ]
}

#[test]
fn every_gateway_operation_and_result_round_trips() {
    let cases = cases();
    let mut names = std::collections::BTreeSet::new();
    let request_schema = serde_json::to_value(schemars::schema_for!(GatewayRequest)).unwrap();
    let response_schema = serde_json::to_value(schemars::schema_for!(GatewayResponse)).unwrap();
    let request_validator = jsonschema::validator_for(&request_schema).unwrap();
    let response_validator = jsonschema::validator_for(&response_schema).unwrap();
    let schema_names = |schema: &Value| -> std::collections::BTreeSet<String> {
        schema["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|variant| {
                variant["properties"]["op"]["const"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    };
    for (request, response, _, _) in cases {
        assert!(names.insert(request["op"].as_str().unwrap().to_owned()));
        assert!(request_validator.is_valid(&request));
        let wire = json!({"command":"gateway","request":request});
        let command: UiCommand = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(command).unwrap(), wire);
        let mut reply = json!({"op":request["op"]});
        if let Some(result) = response {
            reply["result"] = result;
        }
        assert!(response_validator.is_valid(&reply));
        let wire = json!({"command":"gateway","result":reply});
        let result: UiCommandResult = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(result).unwrap(), wire);
    }
    assert_eq!(names, schema_names(&request_schema));
    assert_eq!(names, schema_names(&response_schema));
}

#[test]
fn gateway_metadata_and_receipts_match_the_table() {
    for (request, _, effect, scope) in cases() {
        let command = UiCommand::Gateway {
            request: serde_json::from_value(request).unwrap(),
        };
        let meta = command.meta();
        assert_eq!(meta.name, "gateway");
        assert_eq!(meta.effect, effect);
        assert_eq!(meta.scope, scope);
        assert_eq!(meta.target, Target::Server);
        let mut envelope = CommandRequest {
            command_id: (effect == Effect::Mutate).then(|| CommandId("receipt".into())),
            expected: None,
            command,
        };
        assert!(envelope.validate().is_ok());
        envelope.command_id = if effect == Effect::Mutate {
            None
        } else {
            Some(CommandId("receipt".into()))
        };
        assert!(envelope.validate().is_err());
    }
}

#[test]
fn reserved_mesh_sync_and_local_gateway_stream_round_trip() {
    let wire = json!({"command":"gateway.sync","payload":{"bounded":"envelope"}});
    let command: UiCommand = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(command.meta().effect, Effect::Ephemeral);
    assert_eq!(command.meta().scope, Scope::Admin);
    assert_eq!(serde_json::to_value(command).unwrap(), wire);
    let wire = json!({"command":"gateway.sync","result":{"bounded":"envelope"}});
    let result: UiCommandResult = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(result).unwrap(), wire);
    // Peer inference entrypoints are no longer accepted.
    assert!(
        serde_json::from_value::<UiCommand>(json!({"command":"gateway.forward","payload":{}}))
            .is_err()
    );
    let forward = json!({"stream":"gateway_forward","request":{
        "forward_id":"f-1","protocol":"anthropic_messages","endpoint":"generate","transport":"http","model":"claude",
        "stream":true,"body":{"kind":"client","data":"e30=","content_type":"application/json"},
        "route":{"primary":"claude","effort":"high","fallbacks":["haiku"]},"steering":true,
        "affinity":null,"subagent_hint":null,"project_id":null,
        "headers":{"anthropic-version":"2023-06-01"},
        "caller":{"kind":"managed_session","thread_id":"t","binding_id":"b","native_session_id":"n"}}});
    assert!(serde_json::from_value::<StreamRequest>(forward).is_err());
    let steer = json!({"command":"gateway.forward_steer","steer":{"forward_id":"f-1","frame":"{\"type\":\"response.steer\"}"}});
    assert!(serde_json::from_value::<UiCommand>(steer).is_err());
    let request: StreamRequest = serde_json::from_value(json!({"stream":"gateway"})).unwrap();
    assert_eq!(request.scope(), Scope::Read);
    for (kind, value) in [
        ("accounts", json!([account()])),
        ("login", login()),
        ("live", json!({"threads":[],"updated_ms":4})),
        ("policy", policy()),
        ("pricing", pricing()),
        ("fleet", json!([grant()])),
    ] {
        let wire = json!({"stream":"gateway","item":{"kind":kind,"value":value}});
        let item: StreamItem = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(item).unwrap(), wire);
    }
}

#[test]
fn default_usage_is_fleet_wide_and_unknown_is_not_zero() {
    let mut input = query();
    input.as_object_mut().unwrap().remove("machines");
    let query: UsageQuery = serde_json::from_value(input).unwrap();
    assert_eq!(query.machines, UsageMachines::Fleet);
    assert_eq!(UsageTotals::default().input.value, None);
    assert_eq!(UsageTotals::default().api_charges_usd.usd, None);
}

#[test]
fn gateway_debug_redacts_transient_credentials() {
    for (request, _, _, _) in cases()
        .into_iter()
        .filter(|(request, _, _, _)| request.get("secret").is_some())
    {
        let command = UiCommand::Gateway {
            request: serde_json::from_value(request).unwrap(),
        };
        assert!(!format!("{command:?}").contains("synthetic-test-value"));
    }
}

#[test]
fn gateway_debug_redacts_credentials_in_base_urls() {
    let base_url =
        "https://mock-user:mock-password@example.test/v1?api_key=mock-query#mock-fragment";
    for (mut request, _, _, _) in cases()
        .into_iter()
        .filter(|(request, _, _, _)| request.get("secret").is_some())
    {
        request["base_url"] = json!(base_url);
        let command = UiCommand::Gateway {
            request: serde_json::from_value(request.clone()).unwrap(),
        };
        for debug in [format!("{command:?}"), format!("{command:#?}")] {
            for credential in ["mock-user", "mock-password", "mock-query", "mock-fragment"] {
                assert!(!debug.contains(credential));
            }
            assert!(debug.contains("[REDACTED]"));
        }
        // Redaction is diagnostic-only: the transient input still reaches its handler.
        let UiCommand::Gateway { request: decoded } = command else {
            unreachable!()
        };
        assert_eq!(serde_json::to_value(decoded).unwrap(), request);
    }
}

#[test]
fn schedule_modes_are_closed_and_all_nine_round_trip() {
    for mode in [
        "expiring_soonest",
        "balanced",
        "take_turns",
        "one_at_a_time",
        "subscriptions_first",
        "save_for_later",
        "lowest_cost",
        "fastest",
        "your_order",
    ] {
        let decoded: ScheduleMode = serde_json::from_value(json!(mode)).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), json!(mode));
        let mut document = policy()["policy"].clone();
        document["schedule"] = json!(mode);
        let decoded: RoutingPolicyDto = serde_json::from_value(document).unwrap();
        assert_eq!(serde_json::to_value(decoded.schedule).unwrap(), json!(mode));
    }
    assert!(serde_json::from_value::<ScheduleMode>(json!("random")).is_err());
    assert!(serde_json::from_value::<GatewayRequest>(json!({"op":"unknown"})).is_err());
}

#[test]
fn missing_schedule_defaults_to_expiring_soonest_in_both_policy_views() {
    assert_eq!(ScheduleMode::default(), ScheduleMode::ExpiringSoonest);
    let mut value = policy();
    for field in ["policy", "fleet_policy"] {
        value[field].as_object_mut().unwrap().remove("schedule");
    }
    let decoded: PolicyView = serde_json::from_value(value).unwrap();
    assert_eq!(decoded.policy.schedule, ScheduleMode::ExpiringSoonest);
    assert_eq!(decoded.fleet_policy.schedule, ScheduleMode::ExpiringSoonest);
}

#[test]
fn request_page_limit_is_bounded_on_the_wire() {
    for limit in [0, 1, 200] {
        assert!(
            serde_json::from_value::<GatewayRequest>(
                json!({"op":"usage.requests","query":query(),"limit":limit})
            )
            .is_ok()
        );
    }
    for limit in [201, u32::MAX] {
        assert!(
            serde_json::from_value::<GatewayRequest>(
                json!({"op":"usage.requests","query":query(),"limit":limit})
            )
            .is_err()
        );
    }
}

#[test]
fn project_metadata_batch_is_bounded_on_the_wire() {
    let keys = |count: usize| (0..count).map(|index| format!("[\"machine\",\"project-{index}\"]")).collect::<Vec<_>>();
    for count in [0, 1, USAGE_PROJECT_KEYS] {
        let decoded = serde_json::from_value::<GatewayRequest>(json!({"op":"usage.projects","keys":keys(count)})).unwrap();
        assert_eq!(decoded, GatewayRequest::UsageProjects { keys: keys(count) });
    }
    assert!(serde_json::from_value::<GatewayRequest>(json!({"op":"usage.projects","keys":keys(USAGE_PROJECT_KEYS + 1)})).is_err());
    let schema = serde_json::to_value(schemars::schema_for!(GatewayRequest)).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    assert!(validator.is_valid(&json!({"op":"usage.projects","keys":keys(USAGE_PROJECT_KEYS)})));
    assert!(!validator.is_valid(&json!({"op":"usage.projects","keys":keys(USAGE_PROJECT_KEYS + 1)})));
}

#[test]
fn login_choices_preserve_distinct_channels_in_requests_and_options() {
    for (provider, wire) in [
        (LoginProvider::Claude, "claude"),
        (LoginProvider::Codex, "codex"),
        (LoginProvider::CodexDevice, "codex_device"),
        (LoginProvider::GeminiCli, "gemini_cli"),
        (LoginProvider::Antigravity, "antigravity"),
        (LoginProvider::Xai, "xai"),
        (LoginProvider::Kimi, "kimi"),
        (LoginProvider::KimiAi, "kimi_ai"),
        (LoginProvider::Meta, "meta"),
        (LoginProvider::Devin, "devin"),
    ] {
        let request = GatewayRequest::LoginStart {
            provider,
            reconnect_account: None,
            sync: SyncChoice::ThisMachine,
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["provider"], wire);
        assert_eq!(value["sync"], "this_machine");
        assert_eq!(
            serde_json::from_value::<GatewayRequest>(value).unwrap(),
            request
        );
        let option = LoginOption {
            provider,
            label: wire.into(),
            method: LoginMethod::Browser,
        };
        assert_eq!(
            serde_json::from_value::<LoginOption>(serde_json::to_value(&option).unwrap()).unwrap(),
            option
        );
    }
}

#[test]
fn this_machine_scope_round_trips_without_a_client_machine_id() {
    let value = json!({"scope":"this_machine"});
    let scope: UsageMachines = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(scope, UsageMachines::ThisMachine);
    assert_eq!(serde_json::to_value(scope).unwrap(), value);
}

#[test]
fn native_tool_policy_preserves_inheritance_and_explicit_false() {
    let legacy = json!({"alias":null,"display_name":null,"hidden":false,"payload_defaults":{},"payload_overrides":{},"payload_filters":[],"effort_map":{}});
    let decoded: ModelRuleDto = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(decoded.native_tools, None);
    for x_search in [false, true] {
        let mut value = legacy.clone();
        value["native_tools"] = json!({"x_search":x_search});
        let decoded: ModelRuleDto = serde_json::from_value(value).unwrap();
        assert_eq!(decoded.native_tools.unwrap().x_search, x_search);
        assert_eq!(
            serde_json::to_value(decoded).unwrap()["native_tools"],
            json!({"x_search":x_search})
        );
    }
    let mut invalid = legacy;
    invalid["native_tools"] = json!({"unknown_tool":true});
    assert!(serde_json::from_value::<ModelRuleDto>(invalid).is_err());
}
