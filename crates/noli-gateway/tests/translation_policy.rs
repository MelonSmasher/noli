#![allow(clippy::unwrap_used, clippy::expect_used)]
use bytes::Bytes;
use http::HeaderMap;
use noli_gateway::canonical::*;
use noli_gateway::provider::ModelCapabilities;
use noli_gateway::translate::{effort::*, payload_rules::*};
use serde_json::{Value, json};
fn path(s: &str) -> JsonPath {
    JsonPath::parse(s).unwrap()
}
fn selector() -> Selector {
    Selector {
        model: "gpt-*".into(),
        protocol: Some(WireProtocol::OpenAiResponses),
        from_protocol: Some(WireProtocol::OpenAiChat),
        ..Default::default()
    }
}
fn rule(key: &str, value: AssignmentValue) -> SetRule {
    SetRule {
        selectors: vec![selector()],
        params: vec![Assignment {
            path: path(key),
            value,
        }],
    }
}
fn ctx(headers: &HeaderMap) -> RuleContext<'_> {
    RuleContext {
        model: "gpt-5",
        requested_model: "role-alias",
        source: WireProtocol::OpenAiChat,
        target: WireProtocol::OpenAiResponses,
        headers,
    }
}
#[test]
fn phase_order_defaults_first_overrides_last_filters_last() {
    // CPA payload_helpers.go:95-221 phase precedence and original presence.
    let rules = PayloadRules {
        default: vec![
            rule("settings.a", AssignmentValue::Json(json!(1))),
            rule("settings.a", AssignmentValue::Json(json!(2))),
            rule("null", AssignmentValue::Json(json!(99))),
        ],
        default_raw: vec![
            rule(
                "settings.a",
                AssignmentValue::Raw(RawJson::from_string("3".into()).unwrap()),
            ),
            rule(
                "settings.b",
                AssignmentValue::Raw(RawJson::from_string("{\"x\":4}".into()).unwrap()),
            ),
        ],
        override_values: vec![
            rule("settings.a", AssignmentValue::Json(json!(5))),
            rule("settings.a", AssignmentValue::Json(json!(6))),
        ],
        override_raw: vec![rule(
            "settings.a",
            AssignmentValue::Raw(RawJson::from_string("7".into()).unwrap()),
        )],
        filter: vec![FilterRule {
            selectors: vec![selector()],
            paths: vec![path("settings.b")],
        }],
    };
    let output = rules
        .apply(
            ctx(&HeaderMap::new()),
            Bytes::from_static(b"{\"null\":null}"),
            None,
        )
        .unwrap();
    let value: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(value, json!({"null":null,"settings":{"a":7}}));
    let only = PayloadRules {
        default: rules.default.clone(),
        default_raw: rules.default_raw.clone(),
        ..Default::default()
    };
    let value: Value = serde_json::from_slice(
        &only
            .apply(ctx(&HeaderMap::new()), Bytes::from_static(b"{}"), None)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(value["settings"]["a"], 1);
}
#[test]
fn original_presence_suppresses_default_but_live_payload_drives_conditions() {
    let mut rule = rule("max_tokens", AssignmentValue::Json(json!(100)));
    rule.selectors[0]
        .conditions
        .push(Condition::Equals(path("metadata.client"), json!("codex")));
    let rules = PayloadRules {
        default: vec![rule],
        ..Default::default()
    };
    let body = Bytes::from_static(b"{ \"metadata\": {\"client\":\"codex\"} }");
    let output = rules
        .apply(
            ctx(&HeaderMap::new()),
            body.clone(),
            Some(b"{\"max_tokens\":5}"),
        )
        .unwrap();
    assert_eq!(output, body);
}
#[test]
fn header_and_json_predicates_gate_rules() {
    let mut rule = rule("service_tier", AssignmentValue::Json(json!("priority")));
    rule.selectors[0]
        .headers
        .insert("X-Client-Tier".into(), "tenant-*-region-*".into());
    rule.selectors[0].conditions = vec![
        Condition::Equals(path("metadata.client"), json!("codex")),
        Condition::NotEquals(path("metadata.mode"), json!("dev")),
        Condition::Exists(path("tools.#(type==\"web_search\").type")),
        Condition::Missing(path("metadata.disable_payload")),
    ];
    let rules = PayloadRules {
        override_values: vec![rule],
        ..Default::default()
    };
    let mut headers = HeaderMap::new();
    headers.insert("x-client-tier", "tenant-a-region-b".parse().unwrap());
    let body = Bytes::from_static(
        b"{\"metadata\":{\"client\":\"codex\"},\"tools\":[{\"type\":\"web_search\"}]}",
    );
    let value: Value =
        serde_json::from_slice(&rules.apply(ctx(&headers), body.clone(), None).unwrap()).unwrap();
    assert_eq!(value["service_tier"], "priority");
    assert_eq!(
        rules
            .apply(ctx(&HeaderMap::new()), body.clone(), None)
            .unwrap(),
        body
    );
}
#[test]
fn nested_array_query_filters_remove_backwards_without_skipping() {
    let body = json!({"tools":[{"name":"apply_patch"},{"name":"keep"},{"name":"apply_patch"}],"input":[{"type":"additional_tools","tools":[{"name":"functions","tools":[{"name":"apply_patch"},{"name":"keep"},{"name":"apply_patch"}]}]}]});
    let rules = PayloadRules {
        filter: vec![FilterRule {
            selectors: vec![selector()],
            paths: vec![
                path("tools.#(name==\"apply_patch\")#"),
                path(
                    "input.#(type==\"additional_tools\")#.tools.#(name==\"functions\")#.tools.#(name==\"apply_patch\")#",
                ),
            ],
        }],
        ..Default::default()
    };
    let value: Value = serde_json::from_slice(
        &rules
            .apply(ctx(&HeaderMap::new()), Bytes::from(body.to_string()), None)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(value["tools"], json!([{"name":"keep"}]));
    assert_eq!(
        value["input"][0]["tools"][0]["tools"],
        json!([{"name":"keep"}])
    );
}
#[test]
fn invalid_selectors_and_raw_values_reject_and_noop_is_exact() {
    for s in [
        "",
        "a..b",
        "tools.#(broken)",
        "tools.#(x==oops)",
        "a.*",
        "a.999999999999999999999999999999",
        "tools.#(x==\"unterminated)",
    ] {
        assert!(JsonPath::parse(s).is_err(), "{s}");
    }
    assert!(RawJson::from_string("{broken".into()).is_err());
    let bytes = Bytes::from_static(b"{  \"n\": 1e0 }");
    assert_eq!(
        PayloadRules::default()
            .apply(ctx(&HeaderMap::new()), bytes.clone(), None)
            .unwrap(),
        bytes
    );
}
#[test]
fn effort_is_exact_or_explicit_model_mapping() {
    let mut request = noli_gateway::protocol::parse_request(
        WireProtocol::OpenAiChat,
        br#"{"model":"fixture","messages":[],"reasoning_effort":"high"}"#,
        None,
    )
    .unwrap();
    let caps = ModelCapabilities {
        reasoning: true,
        efforts: vec![Effort::Low, Effort::High],
        ..Default::default()
    };
    validate(&request, &caps).unwrap();
    request.reasoning.as_mut().unwrap().effort = Some(Effort::Medium);
    assert!(matches!(
        validate(&request, &caps),
        Err(GatewayError::Capability { .. })
    ));
    let map = EffortMapping {
        levels: [
            (Effort::High, EffortEncoding::Budget(8192)),
            (Effort::None, EffortEncoding::Disabled),
        ]
        .into(),
        budget_range: Some((1024, 16384)),
    };
    let input = ReasoningConfig {
        effort: Some(Effort::High),
        ..Default::default()
    };
    assert_eq!(map.map("m", &input).unwrap().budget_tokens, Some(8192));
    assert!(
        map.map(
            "m",
            &ReasoningConfig {
                effort: Some(Effort::Xhigh),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(
        map.map(
            "m",
            &ReasoningConfig {
                budget_tokens: Some(20000),
                ..Default::default()
            }
        )
        .is_err()
    );
}

#[test]
fn raw_policy_preserves_number_spelling_and_untouched_values() {
    let raw = RawJson::from_string("{ \"fraction\": 1e-9, \"integer\": 9007199254740993 }".into())
        .unwrap();
    let rules = PayloadRules {
        override_raw: vec![rule("config", AssignmentValue::Raw(raw.clone()))],
        ..Default::default()
    };
    let bytes = rules
        .apply(
            ctx(&HeaderMap::new()),
            Bytes::from_static(b"{\"untouched\":{ \"n\": 1.00 }}"),
            None,
        )
        .unwrap();
    let fields: std::collections::BTreeMap<String, RawJson> =
        serde_json::from_slice(&bytes).unwrap();
    assert_eq!(fields["config"], raw);
    assert_eq!(fields["untouched"].get(), "{ \"n\": 1.00 }");
}
