#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[allow(dead_code)]
mod support;

use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, Method, StatusCode};
use noli_gateway::accounts::{AccountRecord, AccountState, SecretSyncScope};
use noli_gateway::auth::{AccessGrant, AuthHeader, SecretRef};
use noli_gateway::canonical::{GatewayError, RawJson, ToolDef, WireProtocol};
use noli_gateway::ids::{AccountId, AttemptId, MachineId, RequestId};
use noli_gateway::protocol::{emit_request, encode_error, parse_request};
use noli_gateway::provider::anthropic::{AnthropicAdapter, thinking};
use noli_gateway::provider::*;
use noli_gateway::translate::{self, matrix};
use serde_json::{Value, json};
use std::time::Duration;
use support::mock_upstream::{MockUpstream, Reply};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const MODEL: &str = "claude-sonnet-4-5";
const STRICT_PROTOCOLS: [WireProtocol; 4] = [WireProtocol::OpenAiChat, WireProtocol::OpenAiResponses, WireProtocol::CodexResponses, WireProtocol::AnthropicMessages];

fn caps() -> ModelCapabilities {
    ModelCapabilities { tools: true, strict_tools: Some(true), parallel_tools: true, max_output_tokens: Some(4096), ..Default::default() }
}
fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}
fn simple() -> Value {
    object(json!({"input":{"type":"string"}}), &["input"])
}
fn nested() -> Value {
    let mut schema = object(json!({
        "payload":{"$ref":"#/$defs/Payload"},
        "nullable":{"type":["string","null"]},
        "union":{"anyOf":[{"type":"integer","enum":[1,2]},{"type":"null"}]},
        "flags":{"type":"array","items":{"type":"boolean","enum":[true,false]}}
    }), &["payload", "nullable", "union", "flags"]);
    schema["$defs"] = json!({"Payload":object(json!({"pattern":{"type":"string"},"required":{"type":"number"}}), &["pattern", "required"])});
    schema
}
fn wire(protocol: WireProtocol, schema: &Value, strict: Option<bool>) -> Bytes {
    let mut tool = json!({"name":"inspect","description":"Exact inspection","parameters":schema});
    if let Some(strict) = strict { tool["strict"] = json!(strict); }
    let body = match protocol {
        WireProtocol::OpenAiChat => json!({"model":MODEL,"messages":[{"role":"user","content":"inspect"}],"max_completion_tokens":512,"tools":[{"type":"function","function":tool}]}),
        WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => {
            tool["type"] = json!("function");
            json!({"model":MODEL,"input":[{"role":"user","content":"inspect"}],"max_output_tokens":512,"tools":[tool]})
        }
        WireProtocol::AnthropicMessages => {
            let parameters = tool.as_object_mut().unwrap().remove("parameters").unwrap();
            tool["input_schema"] = parameters;
            json!({"model":MODEL,"messages":[{"role":"user","content":"inspect"}],"max_tokens":512,"tools":[tool]})
        }
        _ => unreachable!(),
    };
    Bytes::from(body.to_string())
}
fn tool_schema(body: &[u8], protocol: WireProtocol) -> RawJson {
    let request = parse_request(protocol, body, None).unwrap();
    match &request.tools[0] { ToolDef::Function { parameters, .. } => parameters.clone(), _ => panic!("not a canonical function") }
}
fn rejected(source: WireProtocol, target: WireProtocol, schema: Value, path: &str, keyword: &str) -> GatewayError {
    let error = translate::translate_request(source, target, wire(source, &schema, Some(true)), None, &caps()).unwrap_err();
    match &error {
        GatewayError::Capability { feature, .. } => {
            assert!(feature.contains("tool `inspect`"), "{feature}");
            assert!(feature.contains(path), "{feature}");
            assert!(feature.contains(&format!("keyword `{keyword}`")), "{feature}");
        }
        _ => panic!("not precise Unsupported: {error:?}"),
    }
    error
}

#[test]
fn strict_nested_schemas_translate_all_supported_pairs_without_rewriting() {
    let schema = nested();
    for source in STRICT_PROTOCOLS {
        let original = wire(source, &schema, Some(true));
        let original_schema = tool_schema(&original, source);
        for target in STRICT_PROTOCOLS {
            let output = translate::translate_request(source, target, original.clone(), None, &caps()).unwrap();
            assert_eq!(tool_schema(&output, target), original_schema, "{source:?} -> {target:?}");
            let parsed = parse_request(target, &output, None).unwrap();
            assert!(matches!(&parsed.tools[0], ToolDef::Function { strict: Some(true), .. }));
            let back = translate::translate_request(target, source, output, None, &caps()).unwrap();
            assert_eq!(tool_schema(&back, source), original_schema);
        }
    }
}

#[test]
fn explicit_false_and_absence_remain_distinct_and_do_not_enable_strict_validation() {
    let schema = object(json!({"optional":{"type":"string","minLength":5}}), &[]);
    let unsupported = ModelCapabilities { strict_tools: Some(false), ..caps() };
    for strict in [None, Some(false)] {
        for source in STRICT_PROTOCOLS {
            for target in STRICT_PROTOCOLS {
                let responses = |p| matches!(p, WireProtocol::OpenAiResponses | WireProtocol::CodexResponses);
                let translated = translate::translate_request(source, target, wire(source, &schema, strict), None, &unsupported);
                if strict.is_none() && responses(source) && !responses(target) {
                    assert!(matches!(translated, Err(GatewayError::Capability { feature, .. }) if feature.contains("omitted Responses strict")));
                    continue;
                }
                let output = translated.unwrap();
                let parsed = parse_request(target, &output, None).unwrap();
                let expected = if strict.is_none() && !responses(source) && responses(target) { Some(false) } else { strict };
                assert!(matches!(&parsed.tools[0], ToolDef::Function { strict: emitted, .. } if *emitted == expected));
                assert_eq!(tool_schema(&output, target).parse::<Value>().unwrap(), schema);
            }
        }
    }
    let source = wire(WireProtocol::OpenAiChat, &simple(), Some(true));
    let error = translate::translate_request(WireProtocol::OpenAiChat, WireProtocol::GeminiGenerate, source, None, &caps()).unwrap_err();
    assert!(matches!(error, GatewayError::Capability { feature, .. } if feature.contains("inspect") && feature.contains("`strict`")));
    let output = translate::translate_request(WireProtocol::OpenAiChat, WireProtocol::GeminiGenerate, wire(WireProtocol::OpenAiChat, &schema, Some(false)), None, &unsupported).unwrap();
    assert!(matches!(&parse_request(WireProtocol::GeminiGenerate, &output, Some(MODEL)).unwrap().tools[0], ToolDef::Function { strict: None, .. }));
}

#[test]
fn tools_alone_never_imply_cross_protocol_strict_model_support() {
    for supported in [None, Some(false)] {
        let capabilities = ModelCapabilities { strict_tools: supported, ..caps() };
        let error = translate::translate_request(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, wire(WireProtocol::OpenAiChat, &simple(), Some(true)), None, &capabilities).unwrap_err();
        assert!(matches!(error, GatewayError::Capability { feature, .. } if feature.contains("inspect") && feature.contains("schema #") && feature.contains("`strict`")));
    }
    let known = thinking::capabilities(MODEL).unwrap();
    assert_eq!(known.strict_tools, Some(true));
    assert_eq!(thinking::capabilities("claude-3-7-sonnet").unwrap().strict_tools, Some(false));
    assert!(thinking::capabilities("claude-unknown-future").is_none());
}

#[test]
fn unsupported_constraints_are_precise_and_never_become_description_hints() {
    for (keyword, constraint) in [("minimum", json!(3)), ("minLength", json!(3)), ("pattern", json!("^[a-z]+$")), ("unknownConstraint", json!(true)), ("nullable", json!(true)), ("oneOf", json!([{"type":"integer"},{"type":"null"}]))] {
        let mut schema = simple();
        schema["properties"]["input"][keyword] = constraint;
        rejected(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, schema, &format!("#/properties/input/{keyword}"), keyword);
    }
    for target in [WireProtocol::OpenAiChat, WireProtocol::OpenAiResponses, WireProtocol::CodexResponses] {
        rejected(WireProtocol::AnthropicMessages, target, object(json!({"optional":{"type":["string","null"]}}), &[]), "#/properties/optional", "required");
        let mut open = simple(); open["additionalProperties"] = json!(true);
        rejected(WireProtocol::AnthropicMessages, target, open, "#/additionalProperties", "additionalProperties");
        let mut composition = simple(); composition["allOf"] = json!([simple()]);
        rejected(WireProtocol::AnthropicMessages, target, composition, "#/allOf", "allOf");
    }
}

#[test]
fn refs_resolve_only_to_schema_nodes_and_recursive_contracts_differ() {
    let mut dangling = simple(); dangling["properties"]["input"] = json!({"$ref":"#/$defs/missing"});
    rejected(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, dangling, "#/properties/input/$ref", "$ref");
    let mut scalar_ref = simple(); scalar_ref["properties"]["input"] = json!({"$ref":"#/required/0"});
    rejected(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, scalar_ref, "#/properties/input/$ref", "$ref");
    let mut external = simple(); external["properties"]["input"] = json!({"$ref":"https://example.invalid/schema"});
    rejected(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, external, "#/properties/input/$ref", "$ref");
    let mut sibling = nested(); sibling["properties"]["payload"]["type"] = json!("object"); sibling["properties"]["payload"]["additionalProperties"] = json!(false);
    rejected(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, sibling, "#/properties/payload/", "additionalProperties");
    let recursive = object(json!({"next":{"anyOf":[{"$ref":"#"},{"type":"null"}]}}), &["next"]);
    rejected(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, recursive.clone(), "#/properties/next/anyOf/0/$ref", "$ref");
    let output = translate::translate_request(WireProtocol::AnthropicMessages, WireProtocol::OpenAiResponses, wire(WireProtocol::AnthropicMessages, &recursive, Some(true)), None, &caps()).unwrap();
    assert_eq!(tool_schema(&output, WireProtocol::OpenAiResponses).parse::<Value>().unwrap(), recursive);
    let mut escaped = object(json!({"value":{"$ref":"#/$defs/a~1b~0c"}}), &["value"]);
    escaped["$defs"] = json!({"a/b~c":{"type":"integer"}});
    let output = translate::translate_request(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, wire(WireProtocol::OpenAiChat, &escaped, Some(true)), None, &caps()).unwrap();
    assert_eq!(tool_schema(&output, WireProtocol::AnthropicMessages).parse::<Value>().unwrap(), escaped);
}

#[test]
fn enum_nullable_required_and_root_constraints_are_not_coerced() {
    let mut schema = simple(); schema["properties"]["input"] = json!({"type":["string","null"],"enum":["a",null]});
    rejected(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, schema.clone(), "#/properties/input/enum/0", "enum");
    let output = translate::translate_request(WireProtocol::AnthropicMessages, WireProtocol::OpenAiResponses, wire(WireProtocol::AnthropicMessages, &schema, Some(true)), None, &caps()).unwrap();
    assert_eq!(tool_schema(&output, WireProtocol::OpenAiResponses).parse::<Value>().unwrap(), schema);
    let mut contradiction = simple(); contradiction["properties"]["input"] = json!({"type":"integer","enum":["1"]});
    rejected(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, contradiction, "#/properties/input/enum/0", "enum");
    for schema in [json!({"type":"string"}), json!({"$ref":"#/$defs/root","$defs":{"root":simple()}})] {
        let keyword = if schema.get("$ref").is_some() { "$ref" } else { "type" };
        rejected(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, schema, "schema #", keyword);
    }
    let mut required = simple(); required["required"] = json!(["unknown"]);
    rejected(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, required, "#/required", "required");
}

#[test]
fn native_wire_and_responses_codex_equivalence_preserve_future_schemas_exactly() {
    let schema = json!({"type":"object","unknownFutureConstraint":{"complex":true},"additionalProperties":true});
    let unknown = ModelCapabilities { strict_tools: None, ..caps() };
    for source in STRICT_PROTOCOLS {
        let body = wire(source, &schema, Some(true));
        assert_eq!(translate::translate_request(source, source, body.clone(), None, &unknown).unwrap(), body);
    }
    let body = Bytes::from_static(br#"{ "model":"fixture", "input":"hello", "tools":[{"type":"function","name":"opaque","strict":true,"parameters":{"futureConstraint":1.00},"future_tool":true}] }"#);
    for (source, target) in [(WireProtocol::OpenAiResponses, WireProtocol::CodexResponses), (WireProtocol::CodexResponses, WireProtocol::OpenAiResponses)] {
        assert_eq!(translate::translate_request(source, target, body.clone(), None, &unknown).unwrap(), body);
    }
    let unsupported = ModelCapabilities { strict_tools: Some(false), ..caps() };
    assert!(translate::translate_request(WireProtocol::OpenAiResponses, WireProtocol::OpenAiResponses, body, None, &unsupported).is_err());
}

#[test]
fn bounded_traversal_and_request_wide_anthropic_budgets_reject_without_repair() {
    let mut properties = serde_json::Map::new();
    for i in 0..25 { properties.insert(format!("optional{i}"), json!({"type":"string"})); }
    rejected(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, object(Value::Object(properties), &[]), "schema #", "required");
    let oversized = object(json!({"input":{"type":"string","description":"x".repeat(1024 * 1024)}}), &["input"]);
    rejected(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, oversized, "schema #", "schema");
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    for i in 0..17 { let name = format!("union{i}"); properties.insert(name.clone(), json!({"type":["string","null"]})); required.push(name); }
    let schema = json!({"type":"object","properties":properties,"required":required,"additionalProperties":false});
    rejected(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, schema, "schema #", "anyOf/type");
}

#[test]
fn duplicate_schema_keywords_and_direct_codec_bypasses_fail_closed() {
    let bytes = Bytes::from_static(br#"{"model":"fixture","messages":[{"role":"user","content":"hello"}],"tools":[{"type":"function","function":{"name":"inspect","strict":true,"parameters":{"type":"object","properties":{"value":{"type":"string","type":"integer"}},"required":["value"],"additionalProperties":false}}}]}"#);
    let error = translate::translate_request(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, bytes, None, &caps()).unwrap_err();
    assert!(matches!(error, GatewayError::Capability { feature, .. } if feature.contains("duplicate-free")));
    let request = parse_request(WireProtocol::OpenAiChat, &wire(WireProtocol::OpenAiChat, &object(json!({"optional":{"type":"string"}}), &[]), Some(true)), None).unwrap();
    assert!(noli_gateway::protocol::openai_chat::emit_request(&request).is_err());
    assert!(emit_request(WireProtocol::OpenAiResponses, &request).is_err());
    assert!(matrix::check_protocol(&request, WireProtocol::CodexResponses).is_err());
}

fn context() -> AttemptCtx {
    let id = AccountId::generate();
    let access = AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Header { name: http::HeaderName::from_static("x-api-key"), value: "synthetic-fixture".to_owned().into() }, expires_ms: None };
    let account = AccountCtx {
        record: AccountRecord { id: id.clone(), family: ProviderFamily::Anthropic, channel: Channel::ApiKey { workspace_id: None }, label: "Strict loopback".into(), plan: None, secret: SecretRef::for_account(&id), state: AccountState::Ready, origin: MachineId::new("fixture"), sync: SecretSyncScope::ThisMachine, created_ms: 1, updated_ms: 1 },
        access: access.clone(), proxy: None, headers: HeaderMap::new(),
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    AttemptCtx { request: RequestId::generate(), attempt: AttemptId::generate(), operation: UpstreamOperation::Generate, account, access, upstream_model: MODEL.into(), proxy: None, extra_headers: HeaderMap::new(), timeouts: noli_gateway::provider::AttemptTimeouts { first_event: deadline, total: Some(deadline) }, progress: Default::default(), stream: false, native_tools: Default::default(), client_frames: None, session: None, caller: None, native: None, input_accepted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)) }
}

#[tokio::test]
async fn strict_translation_runtime_loopback_observes_real_adapter_and_predispatch_errors() {
    let upstream = MockUpstream::start().await;
    let adapter = AnthropicAdapter::with_base_url(upstream.base_url().parse().unwrap()).unwrap();
    upstream.repeat(Method::POST, "/v1/messages", Reply::json(StatusCode::OK, &json!({"id":"msg_fixture","type":"message","role":"assistant","model":MODEL,"content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}})));
    let schema = nested();
    for source in [WireProtocol::OpenAiChat, WireProtocol::OpenAiResponses, WireProtocol::CodexResponses] {
        let translated = translate::translate_request(source, WireProtocol::AnthropicMessages, wire(source, &schema, Some(true)), None, &thinking::capabilities(MODEL).unwrap()).unwrap();
        let request = parse_request(WireProtocol::AnthropicMessages, &translated, None).unwrap();
        let mut response = adapter.send(context(), UpstreamBody::Canonical(request), CancellationToken::new()).await.unwrap();
        while let Some(chunk) = response.body.next().await { chunk.unwrap(); }
        let recorded = upstream.requests();
        let body: Value = serde_json::from_slice(&recorded.last().unwrap().body).unwrap();
        assert_eq!(body["tools"][0]["strict"], true);
        assert_eq!(body["tools"][0]["input_schema"], schema);
        assert_eq!(body["tools"][0]["name"], "inspect");
    }
    let before = upstream.requests().len();
    let mut invalid = simple(); invalid["properties"]["input"]["minLength"] = json!(4);
    let error = translate::translate_request(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, wire(WireProtocol::OpenAiChat, &invalid, Some(true)), None, &thinking::capabilities(MODEL).unwrap()).unwrap_err();
    let (status, envelope) = encode_error(WireProtocol::OpenAiChat, &error);
    assert_eq!(status, 400);
    let envelope: Value = serde_json::from_slice(&envelope).unwrap();
    assert_eq!(envelope["error"]["code"], "unsupported_feature");
    assert!(envelope["error"]["message"].as_str().unwrap().contains("#/properties/input/minLength"));
    assert_eq!(upstream.requests().len(), before, "Unsupported must not dispatch or retry");
    // Native schemas with future constraints are owned by the upstream; retain
    // exact raw wire instead of rebuilding OMP's native strict tool declaration.
    let native = wire(WireProtocol::AnthropicMessages, &json!({"type":"object","futureConstraint":1,"additionalProperties":true}), Some(true));
    let mut response = adapter.send(context(), UpstreamBody::Passthrough { protocol: WireProtocol::AnthropicMessages, bytes: native.clone(), rewrite: PassthroughRewrite::default() }, CancellationToken::new()).await.unwrap();
    while let Some(chunk) = response.body.next().await { chunk.unwrap(); }
    assert_eq!(upstream.requests().last().unwrap().body, native);
}

#[test]
fn destination_constraints_are_preserved_without_sdk_demotion() {
    let anthropic_schema = object(json!({
        "value":{"type":"integer","const":2},
        "date":{"type":"string","format":"date"},
        "entries":{"type":"array","items":{"type":"boolean"},"minItems":1},
        "intersection":{"allOf":[{"type":"integer","enum":[1,2]},{"type":"integer","const":2}]}
    }), &["value", "date", "entries", "intersection"]);
    let translated = translate::translate_request(WireProtocol::OpenAiResponses, WireProtocol::AnthropicMessages, wire(WireProtocol::OpenAiResponses, &anthropic_schema, Some(true)), None, &caps()).unwrap();
    assert_eq!(tool_schema(&translated, WireProtocol::AnthropicMessages).parse::<Value>().unwrap(), anthropic_schema);
    let openai_schema = object(json!({"value":{"type":"number","minimum":2,"maximum":10,"multipleOf":0.5},"entries":{"type":"array","items":{"type":"integer"},"minItems":2,"maxItems":5}}), &["value", "entries"]);
    let translated = translate::translate_request(WireProtocol::AnthropicMessages, WireProtocol::OpenAiResponses, wire(WireProtocol::AnthropicMessages, &openai_schema, Some(true)), None, &caps()).unwrap();
    assert_eq!(tool_schema(&translated, WireProtocol::OpenAiResponses).parse::<Value>().unwrap(), openai_schema);
    let mut refs = nested(); refs["properties"]["payload"] = json!({"allOf":[{"$ref":"#/$defs/Payload"}]});
    rejected(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, refs, "#/properties/payload/allOf/0/$ref", "$ref");
}

#[test]
fn optional_anthropic_properties_are_preserved_within_grammar_budget() {
    let schema = object(json!({"optional":{"type":["string","null"]}}), &[]);
    let translated = translate::translate_request(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, wire(WireProtocol::OpenAiChat, &schema, Some(true)), None, &caps()).unwrap();
    assert_eq!(tool_schema(&translated, WireProtocol::AnthropicMessages).parse::<Value>().unwrap(), schema);
    let mut body: Value = serde_json::from_slice(&wire(WireProtocol::OpenAiChat, &simple(), Some(true))).unwrap();
    let tool = body["tools"][0].clone();
    body["tools"] = Value::Array((0..21).map(|_| tool.clone()).collect());
    let error = translate::translate_request(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages, Bytes::from(body.to_string()), None, &caps()).unwrap_err();
    assert!(matches!(error, GatewayError::Capability { feature, .. } if feature.contains("`strict`") && feature.contains("20 tools")));
}

#[test]
fn strict_tools_do_not_relax_opaque_replay_boundaries() {
    let mut request = parse_request(WireProtocol::OpenAiResponses, &wire(WireProtocol::OpenAiResponses, &simple(), Some(true)), None).unwrap();
    request.messages[0].content.push(noli_gateway::canonical::ContentPart::Reasoning {
        text: None, signature: None,
        encrypted: Some(noli_gateway::canonical::EncryptedReasoning { data: "fixture-ciphertext".into(), item_id: None, origin: None }),
        redacted: false,
    });
    assert!(matches!(matrix::check_pair(&request, WireProtocol::OpenAiResponses, WireProtocol::AnthropicMessages), Err(GatewayError::Capability { feature, .. }) if feature.contains("opaque reasoning replay")));
}

#[tokio::test]
async fn strict_anthropic_to_openai_api_runtime_loopback_keeps_generation_contract() {
    use noli_gateway::provider::openai::{OpenAiAdapter, OpenAiEndpoints};
    let upstream = MockUpstream::start().await;
    let adapter = OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: format!("{}/v1/", upstream.base_url()).parse().unwrap() }).unwrap();
    let completion = json!({"id":"resp_fixture","object":"response","model":"gpt-5.4","status":"completed","output":[],"usage":{"input_tokens":1,"output_tokens":1}});
    upstream.push(Method::POST, "/v1/responses", Reply::json(StatusCode::OK, &completion));
    let schema = nested();
    let source = wire(WireProtocol::AnthropicMessages, &schema, Some(true));
    let translated = translate::translate_request(WireProtocol::AnthropicMessages, WireProtocol::OpenAiResponses, source, None, &caps()).unwrap();
    let request = parse_request(WireProtocol::OpenAiResponses, &translated, None).unwrap();
    let mut ctx = context();
    ctx.account.record.family = ProviderFamily::OpenAi;
    ctx.account.record.channel = Channel::ApiKey { workspace_id: None };
    ctx.access.header = AuthHeader::Bearer("synthetic-fixture".to_owned().into());
    ctx.account.access = ctx.access.clone();
    ctx.upstream_model = "gpt-5.4".into();
    let mut response = adapter.send(ctx, UpstreamBody::Canonical(request), CancellationToken::new()).await.unwrap();
    while let Some(chunk) = response.body.next().await { chunk.unwrap(); }
    let recorded = upstream.requests();
    assert_eq!(recorded.len(), 1);
    let body: Value = serde_json::from_slice(&recorded[0].body).unwrap();
    assert_eq!(body["tools"][0]["strict"], true);
    assert_eq!(body["tools"][0]["parameters"], schema);
    assert_eq!(body["tools"][0]["name"], "inspect");
    assert_eq!(body["max_output_tokens"], 512);
}

#[test]
fn resolved_alias_cannot_evade_fine_tuned_generation_contract() {
    use noli_gateway::catalog::ResolvedModel;
    use noli_gateway::policy::ModelRule;
    let mut capabilities = caps();
    capabilities.controls = Some(ModelControls { max_tokens: true, temperature: true, top_p: true, stop: true, service_tier: true });
    let resolved = ResolvedModel {
        requested_model: "public-alias".into(), upstream_model: "ft:gpt-4o:fixture".into(),
        account: AccountId::new("synthetic-account"), account_label: "Synthetic".into(),
        enabled: true, unavailable_reason: None, family: ProviderFamily::OpenAi,
        channel: Channel::ApiKey { workspace_id: None }, protocol: WireProtocol::OpenAiResponses,
        name: "Alias".into(), capabilities, rule: ModelRule::default(),
        stale: false, created_ms: 0, prefix_pinned: false,
    };
    let source = |schema: &Value, parallel_disabled: bool| {
        let mut body: Value = serde_json::from_slice(&wire(WireProtocol::AnthropicMessages, schema, Some(true))).unwrap();
        body["model"] = json!("public-alias");
        if parallel_disabled { body["tool_choice"] = json!({"type":"auto","disable_parallel_tool_use":true}); }
        Bytes::from(body.to_string())
    };
    let mut schema = simple();
    schema["properties"]["input"] = json!({"type":"integer","minimum":1});
    // Reported true establishes strict function support, not support for every
    // schema keyword. Real resolution must use actual upstream identity.
    let error = resolved.translate_request(WireProtocol::AnthropicMessages, source(&schema, true), None).unwrap_err();
    assert!(matches!(error, GatewayError::Capability { model, feature } if model == "public-alias" && feature.contains("#/properties/input/minimum") && feature.contains("fine-tuned")));
    let output = resolved.translate_request(WireProtocol::AnthropicMessages, source(&simple(), true), None).unwrap();
    let parsed = parse_request(WireProtocol::OpenAiResponses, &output, None).unwrap();
    assert_eq!(parsed.model, "ft:gpt-4o:fixture");
    assert_eq!(parsed.parallel_tool_calls, Some(false));
    assert_eq!(tool_schema(&output, WireProtocol::OpenAiResponses).parse::<Value>().unwrap(), simple());
    assert!(matches!(resolved.translate_request(WireProtocol::AnthropicMessages, source(&simple(), false), None), Err(GatewayError::Capability { feature, .. }) if feature.contains("parallel_tool_calls:false")));
    // Native Responses still leaves grammar enforcement to the provider and
    // only rewrites model identity, even on the same fine-tuned alias.
    let native = wire(WireProtocol::OpenAiResponses, &schema, Some(true));
    let output = resolved.translate_request(WireProtocol::OpenAiResponses, native.clone(), None).unwrap();
    assert_eq!(tool_schema(&output, WireProtocol::OpenAiResponses), tool_schema(&native, WireProtocol::OpenAiResponses));
}
