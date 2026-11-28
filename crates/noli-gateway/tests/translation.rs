#![allow(clippy::unwrap_used, clippy::expect_used)]
use bytes::Bytes;
use noli_gateway::canonical::*;
use noli_gateway::protocol::{emit_request, encode_error, parse_request};
use noli_gateway::provider::{ModelCapabilities, PassthroughRewrite};
use noli_gateway::translate::{self, matrix};
use proptest::prelude::*;
use serde_json::{Value, json};
const PROTOCOLS: [WireProtocol; 4] = [
    WireProtocol::OpenAiChat,
    WireProtocol::OpenAiResponses,
    WireProtocol::AnthropicMessages,
    WireProtocol::GeminiGenerate,
];
fn caps() -> ModelCapabilities {
    ModelCapabilities {
        tools: true,
        parallel_tools: true,
        reasoning: true,
        efforts: Effort::ALL.to_vec(),
        image_in: true,
        file_in: true,
        audio_in: true,
        image_out: true,
        structured_output: true,
        prompt_cache: true,
        ..Default::default()
    }
}
#[test]
fn anthropic_mid_conversation_controls_remain_native_and_ordered() {
    let body = Bytes::from_static(br#"{ "model":"fixture", "max_tokens":512, "messages":[
        {"role":"user","content":"continue"},
        {"role":"system","content":[{"type":"tool_addition","tool":{"type":"tool_reference","name":"inspect"}}],"output_config":{"effort":"high"},"clear_at":"next_user_message","opaque":1.00},
        {"role":"assistant","content":[{"type":"text","text":"ready"}]}
    ] }"#);
    let parsed = parse_request(WireProtocol::AnthropicMessages, &body, None).unwrap();
    let emitted: Value = serde_json::from_slice(&emit_request(WireProtocol::AnthropicMessages, &parsed).unwrap()).unwrap();
    assert_eq!(emitted["messages"][1], serde_json::from_slice::<Value>(&body).unwrap()["messages"][1]);
    assert_eq!(emitted["messages"].as_array().unwrap().iter().map(|message| message["role"].as_str().unwrap()).collect::<Vec<_>>(),
        ["user", "system", "assistant"]);
    assert_eq!(translate::translate_request(WireProtocol::AnthropicMessages, WireProtocol::AnthropicMessages,
        body.clone(), None, &caps()).unwrap(), body);
    for target in [WireProtocol::OpenAiChat, WireProtocol::OpenAiResponses, WireProtocol::GeminiGenerate] {
        assert!(matches!(translate::translate_request(WireProtocol::AnthropicMessages, target, body.clone(), None, &caps()),
            Err(GatewayError::Capability { .. })), "native control must not be flattened into {target:?}");
    }
}

#[test]
fn anthropic_mid_conversation_controls_cannot_bypass_model_capabilities() {
    for (control, feature) in [
        (json!({"role":"system","content":[{"type":"tool_addition","tool":{"type":"tool_reference","name":"inspect"}}]}), "tools"),
        (json!({"role":"system","content":[{"type":"tool_removal","name":"inspect"}]}), "tools"),
        (json!({"role":"system","content":[],"output_config":{"effort":"high"}}), "reasoning"),
    ] {
        let body = Bytes::from(json!({"model":"fixture","max_tokens":512,"messages":[
            {"role":"user","content":"continue"}, control,
        ]}).to_string());
        let mut unsupported = caps();
        if feature == "tools" { unsupported.tools = false; } else { unsupported.reasoning = false; }
        assert!(matches!(translate::translate_request(WireProtocol::AnthropicMessages, WireProtocol::AnthropicMessages,
            body, None, &unsupported), Err(GatewayError::Capability { feature: actual, .. }) if actual == feature));
    }
    for content in [json!(null), json!(42), json!({})] {
        let body = json!({"model":"fixture","messages":[{"role":"system","content":content}]}).to_string();
        assert!(parse_request(WireProtocol::AnthropicMessages, body.as_bytes(), None).is_err());
    }
}

fn base() -> CanonicalRequest {
    parse_request(WireProtocol::OpenAiChat,br#"{"model":"fixture","messages":[{"role":"system","content":"instructions"},{"role":"user","content":"hello"}],"max_completion_tokens":512,"temperature":0.2,"top_p":0.9}"#,None).unwrap()
}
fn normalize(mut req: CanonicalRequest) -> CanonicalRequest {
    for tool in &mut req.tools {
        if let ToolDef::Function { strict, .. } = tool {
            if *strict == Some(false) { *strict = None; }
        }
    }
    for m in &mut req.messages {
        m.content
            .retain(|p| !matches!(p,ContentPart::Text{text,..}if text.is_empty()));
    }
    let mut messages: Vec<Message> = Vec::new();
    for m in req.messages {
        if let Some(last) = messages.last_mut()
            && last.role == m.role
        {
            last.content.extend(m.content);
        } else {
            messages.push(m);
        }
    }
    req.messages = messages;
    req
}
#[test]
fn all_sixteen_protocol_pairs_preserve_common_golden_request() {
    // CPA openai/openai/responses request test: consecutive parallel function
    // calls followed by outputs. Names/IDs/schema/JSON strings are not repaired.
    let mut original = base();
    original.tools.push(ToolDef::Function {
        name: "inspect".into(),
        description: Some("Inspect pixel".into()),
        parameters: RawJson::from_string("{\"type\":\"object\",\"properties\":{}}".into()).unwrap(),
        strict: Some(false),
    });
    original.tool_choice = Some(ToolChoice::Auto);
    original.messages[0].content.push(ContentPart::Image {
        source: MediaSource::Inline {
            media_type: "image/png".into(),
            data: "AA==".into(),
        },
        detail: None,
    });
    original.messages.push(Message {
        role: Role::Assistant,
        content: vec![
            ContentPart::ToolCall {
                id: "a".into(),
                name: "inspect".into(),
                arguments: RawJson::from_string("{\"x\":1}".into()).unwrap(),
            },
            ContentPart::ToolCall {
                id: "b".into(),
                name: "inspect".into(),
                arguments: RawJson::from_string("{\"x\":2}".into()).unwrap(),
            },
        ],
    });
    for id in ["a", "b"] {
        original.messages.push(Message {
            role: Role::User,
            content: vec![ContentPart::ToolResult {
                call_id: id.into(),
                content: vec![ContentPart::Text {
                    text: id.into(),
                    cache: None,
                }],
                is_error: false,
            }],
        });
    }
    for source in PROTOCOLS {
        let wire = emit_request(source, &original).unwrap();
        let parsed = parse_request(source, &wire, Some("fixture")).unwrap();
        assert_eq!(
            normalize(parsed.clone()),
            normalize(original.clone()),
            "source {source:?}"
        );
        for target in PROTOCOLS {
            let output = translate::translate_request(
                source,
                target,
                wire.clone(),
                Some("fixture"),
                &caps(),
            )
            .unwrap();
            if source == target {
                assert_eq!(output, wire);
            }
            let roundtrip = parse_request(target, &output, Some("fixture")).unwrap();
            assert_eq!(
                normalize(roundtrip),
                normalize(original.clone()),
                "{source:?} -> {target:?}"
            );
        }
    }
}
#[test]
fn reasoning_images_and_structured_output_have_explicit_pair_outcomes() {
    for source in PROTOCOLS {
        for target in PROTOCOLS {
            let mut request = base();
            request.reasoning = Some(ReasoningConfig {
                effort: Some(Effort::High),
                ..Default::default()
            });
            request.output.response_format = Some(ResponseFormat::JsonSchema {
                name: if matches!(
                    source,
                    WireProtocol::OpenAiChat | WireProtocol::OpenAiResponses
                ) {
                    "answer".into()
                } else {
                    String::new()
                },
                schema: RawJson::from_string("{\"type\":\"object\"}".into()).unwrap(),
                strict: None,
            });
            let wire = emit_request(source, &request).unwrap();
            let translated =
                translate::translate_request(source, target, wire, Some("fixture"), &caps());
            if (target == WireProtocol::GeminiGenerate && source != target)
                || matches!(
                    source,
                    WireProtocol::OpenAiChat | WireProtocol::OpenAiResponses
                ) && matches!(
                    target,
                    WireProtocol::AnthropicMessages | WireProtocol::GeminiGenerate
                )
            {
                assert!(matches!(translated, Err(GatewayError::Capability { .. })));
            } else {
                let decoded = parse_request(target, &translated.unwrap(), Some("fixture")).unwrap();
                assert_eq!(decoded.reasoning, request.reasoning);
                assert_eq!(
                    decoded.output.response_format,
                    request.output.response_format
                );
            }
        }
    }
}
#[test]
fn every_model_capability_is_checked_before_dispatch() {
    let mut requests = Vec::new();
    let mut r = base();
    r.tools.push(ToolDef::Function {
        name: "f".into(),
        description: None,
        parameters: RawJson::from_string("{}".into()).unwrap(),
        strict: None,
    });
    requests.push(r.clone());
    r.parallel_tool_calls = Some(true);
    requests.push(r);
    let mut r = base();
    r.reasoning = Some(ReasoningConfig {
        effort: Some(Effort::High),
        ..Default::default()
    });
    requests.push(r);
    for part in [
        ContentPart::Image {
            source: MediaSource::Inline {
                media_type: "image/png".into(),
                data: "AA==".into(),
            },
            detail: None,
        },
        ContentPart::File {
            source: MediaSource::Inline {
                media_type: "application/pdf".into(),
                data: "AA==".into(),
            },
            mime: None,
            name: None,
        },
        ContentPart::Audio {
            source: MediaSource::Inline {
                media_type: "audio/wav".into(),
                data: "AA==".into(),
            },
            format: "wav".into(),
        },
    ] {
        let mut r = base();
        r.messages[0].content.push(part);
        requests.push(r);
    }
    let mut r = base();
    r.output.response_format = Some(ResponseFormat::JsonObject);
    requests.push(r);
    let mut r = base();
    r.cache.prompt_cache_key = Some("cache".into());
    requests.push(r);
    let mut r = base();
    r.tools.push(ToolDef::ProviderNative {
        protocol: WireProtocol::OpenAiResponses,
        raw: RawJson::from_string("{\"type\":\"image_generation\"}".into()).unwrap(),
    });
    requests.push(r);
    for (request, feature) in requests.into_iter().zip([
        "tools",
        "parallel tools",
        "reasoning",
        "image input",
        "file input",
        "audio input",
        "structured output",
        "prompt caching",
        "image output",
    ]) {
        let mut supported = caps();
        match feature {
            "tools" => supported.tools = false,
            "parallel tools" => supported.parallel_tools = false,
            "reasoning" => supported.reasoning = false,
            "image input" => supported.image_in = false,
            "file input" => supported.file_in = false,
            "audio input" => supported.audio_in = false,
            "structured output" => supported.structured_output = false,
            "prompt caching" => supported.prompt_cache = false,
            "image output" => supported.image_out = false,
            _ => unreachable!(),
        }
        assert!(
            matches!(
                matrix::check_model(&request, &supported),
                Err(GatewayError::Capability { feature: actual, .. }) if actual == feature
            ),
            "missing capability: {feature}"
        );
    }
}
#[test]
fn cross_protocol_translation_omits_reasoning_and_keeps_visible_turns() {
    let cases = [
        (
            WireProtocol::AnthropicMessages,
            json!({"model":"fixture","max_tokens":64,"messages":[{"role":"user","content":"question"},{"role":"assistant","content":[{"type":"thinking","thinking":"private","signature":"opaque"},{"type":"text","text":"visible answer"}]},{"role":"user","content":"next"}]}),
            WireProtocol::OpenAiChat,
        ),
        (
            WireProtocol::AnthropicMessages,
            json!({"model":"fixture","max_tokens":64,"messages":[{"role":"user","content":"question"},{"role":"assistant","content":[{"type":"redacted_thinking","data":"opaque"},{"type":"text","text":"visible answer"}]},{"role":"user","content":"next"}]}),
            WireProtocol::OpenAiResponses,
        ),
        (
            WireProtocol::OpenAiResponses,
            json!({"model":"fixture","input":[{"role":"user","content":"question"},{"type":"reasoning","summary":[{"type":"summary_text","text":"private"}],"encrypted_content":"opaque"},{"type":"message","role":"assistant","content":[{"type":"output_text","text":"visible answer"}]},{"role":"user","content":"next"}]}),
            WireProtocol::GeminiGenerate,
        ),
        (
            WireProtocol::OpenAiChat,
            json!({"model":"fixture","messages":[{"role":"user","content":"question"},{"role":"assistant","content":"visible answer","reasoning_content":"private"},{"role":"user","content":"next"}]}),
            WireProtocol::GeminiGenerate,
        ),
    ];
    for (source, body, target) in cases {
        let translated = translate::translate_request(source, target, Bytes::from(body.to_string()), Some("fixture"), &caps())
            .unwrap_or_else(|error| panic!("{source:?} -> {target:?}: {error:?}"));
        let text = std::str::from_utf8(&translated).unwrap();
        for visible in ["question", "visible answer", "next"] { assert!(text.contains(visible), "{source:?} -> {target:?} lost {visible}: {text}"); }
        for foreign in ["private", "opaque", "thought"] { assert!(!text.contains(foreign), "{source:?} -> {target:?} carried {foreign}: {text}"); }
    }
}
#[test]
fn opaque_cache_native_and_semantic_options_never_silently_cross() {
    let cases = [
        (
            WireProtocol::OpenAiResponses,
            json!({"model":"fixture","input":"hi","previous_response_id":"r"}),
            WireProtocol::OpenAiChat,
        ),
        (
            WireProtocol::OpenAiChat,
            json!({"model":"fixture","messages":[{"role":"user","content":"hi","name":"speaker"}]}),
            WireProtocol::AnthropicMessages,
        ),
        (
            WireProtocol::GeminiGenerate,
            json!({"contents":[{"role":"model","parts":[{"functionCall":{"name":"f","args":{}},"thoughtSignature":"sig"}]}]}),
            WireProtocol::OpenAiChat,
        ),
    ];
    for (source, body, target) in cases {
        let bytes = Bytes::from(body.to_string());
        assert_eq!(
            translate::translate_request(source, source, bytes.clone(), Some("fixture"), &caps())
                .unwrap(),
            bytes
        );
        assert!(matches!(
            translate::translate_request(source, target, bytes, Some("fixture"), &caps()),
            Err(GatewayError::Capability { .. })
        ));
    }
}
#[test]
fn errors_are_protocol_native_and_keep_status() {
    for (status, native) in [
        (400, "INVALID_ARGUMENT"),
        (401, "UNAUTHENTICATED"),
        (403, "PERMISSION_DENIED"),
        (404, "NOT_FOUND"),
        (408, "DEADLINE_EXCEEDED"),
        (413, "RESOURCE_EXHAUSTED"),
        (429, "RESOURCE_EXHAUSTED"),
        (503, "UNAVAILABLE"),
        (504, "DEADLINE_EXCEEDED"),
    ] {
        let error = GatewayError::Upstream { class: ErrorClass::Transient,
        status,
        retry_after_ms: None, diagnostic: None };
        let (actual, bytes) = encode_error(WireProtocol::GeminiGenerate, &error);
        assert_eq!(actual, status);
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["error"]["status"], native);
    }
    for protocol in PROTOCOLS {
        let error = parse_request(protocol, b"{broken", Some("fixture")).unwrap_err();
        assert_eq!(encode_error(protocol, &error).0, 400);
    }
}
#[test]
fn exhausted_pool_has_protocol_native_usage_limit_signals() {
    for protocol in PROTOCOLS {
        let error = GatewayError::PoolExhausted {
            reason: noli_gateway::PoolExhaustionReason::QuotaExhausted,
            model: "fixture".into(),
            next_available_ms: Some(123456),
            accounts: Vec::new(),
        };
        let (status, bytes) = encode_error(protocol, &error);
        assert_eq!(status, 429);
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("usage limit")
        );
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("123456")
        );
        match protocol {
            WireProtocol::AnthropicMessages => {
                assert_eq!(body["error"]["type"], "rate_limit_error")
            }
            WireProtocol::GeminiGenerate | WireProtocol::GeminiInteractions => {
                assert_eq!(body["error"]["status"], "RESOURCE_EXHAUSTED");
                assert_eq!(body["error"]["details"][0]["reason"], "QUOTA_EXHAUSTED");
            }
            _ => assert_eq!(body["error"]["code"], "usage_limit_reached"),
        }
        let (status, bytes) = encode_error(
            protocol,
            &GatewayError::Upstream { class: ErrorClass::RateLimited,
            status: 429,
            retry_after_ms: Some(1000), diagnostic: None },
        );
        assert_eq!(status, 429);
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_ne!(body["error"]["code"], "usage_limit_reached");
        assert_ne!(body["error"]["details"][0]["reason"], "QUOTA_EXHAUSTED");
    }
}

#[test]
fn compact_count_tokens_and_websocket_request_shapes_parse() {
    parse_request(
        WireProtocol::AnthropicMessages,
        br#"{"model":"fixture","messages":[{"role":"user","content":"hi"}]}"#,
        None,
    )
    .unwrap();
    for body in [
        br#"{"model":"fixture","input":"hi","instructions":"compact"}"#.as_slice(),
        br#"{"type":"response.create","model":"fixture","input":"hi"}"#,
    ] {
        parse_request(WireProtocol::OpenAiResponses, body, None).unwrap();
    }
}
proptest! {
    #[test]
    fn same_protocol_is_byte_exact(text in ".{0,300}",extension in any::<i64>(),space in "[ \t\n]{0,20}"){
        let text = serde_json::to_string(&text).unwrap();
        for protocol in PROTOCOLS {
            let input = match protocol {
                WireProtocol::OpenAiChat | WireProtocol::AnthropicMessages => format!("\"messages\":[{{\"role\":\"user\",\"content\":{text}}}]"),
                WireProtocol::OpenAiResponses => format!("\"input\":{text}"),
                WireProtocol::GeminiGenerate => format!("\"contents\":[{{\"role\":\"user\",\"parts\":[{{\"text\":{text}}}]}}]"),
                _ => unreachable!(),
            };
            let body = Bytes::from(format!("{{{space}\"model\":\"fixture\",{input},\"vendor\":{extension}{space}}}"));
            let output = translate::translate_request(protocol, protocol, body.clone(), Some("fixture"), &caps()).unwrap();
            prop_assert_eq!(&output, &body);
            let rewritten = translate::passthrough(body.clone(), &PassthroughRewrite { model: Some("new".into()) }).unwrap();
            let expected = String::from_utf8(body.to_vec()).unwrap().replacen("\"fixture\"", "\"new\"", 1);
            prop_assert_eq!(rewritten.as_ref(), expected.as_bytes());
        }
    }
}

#[test]
fn real_omp_18_8_2_two_turn_corpus_is_lossless_or_explicitly_rejected() {
    for (source, model, encoded) in [
        (
            WireProtocol::OpenAiChat,
            None,
            include_str!("fixtures/omp/openai-completions/tool-cycle.json"),
        ),
        (
            WireProtocol::OpenAiResponses,
            None,
            include_str!("fixtures/omp/openai-responses/tool-cycle.json"),
        ),
        (
            WireProtocol::AnthropicMessages,
            None,
            include_str!("fixtures/omp/anthropic-messages/tool-cycle.json"),
        ),
        (
            WireProtocol::GeminiGenerate,
            Some("gemini-2.5-pro"),
            include_str!("fixtures/omp/google-generative-ai/tool-cycle.json"),
        ),
    ] {
        let fixture: Value = serde_json::from_str(encoded).unwrap();
        for body in fixture["requests"].as_array().unwrap() {
            let body = Bytes::copy_from_slice(body["bodyRaw"].as_str().unwrap().as_bytes());
            let parsed = parse_request(source, &body, model).unwrap();
            assert!(!parsed.messages.is_empty());
            assert_eq!(
                translate::translate_request(source, source, body.clone(), model, &caps()).unwrap(),
                body
            );
            for target in PROTOCOLS {
                let output =
                    translate::translate_request(source, target, body.clone(), model, &caps());
                match output {
                    Ok(output) => {
                        parse_request(target, &output, Some(&parsed.model)).unwrap();
                    }
                    Err(GatewayError::Capability { feature, .. }) => assert!(!feature.is_empty()),
                    Err(error) => panic!("unexpected {source:?}->{target:?}: {error:?}"),
                }
            }
        }
    }
}

#[test]
fn ambiguous_duplicate_keys_are_rejected() {
    for body in [
        br#"{"model":"allowed","model":"forbidden","messages":[]}"#.as_slice(),
        br#"{"model":"allowed","messages":[{"role":"user","role":"assistant","content":"hi"}]}"#,
    ] {
        assert!(parse_request(WireProtocol::OpenAiChat, body, None).is_err());
    }
}

#[test]
fn independent_wire_goldens_cover_all_protocol_pairs() {
    // Hand-authored from CPA's consecutive parallel-call cases and the OMP
    // 18.8.2 request field names; expected input is not produced by our emitter.
    let fixtures: std::collections::BTreeMap<String, Value> =
        serde_json::from_str(include_str!("fixtures/translation/requests.json")).unwrap();
    let bodies: std::collections::BTreeMap<WireProtocol, Bytes> = fixtures
        .into_iter()
        .map(|(protocol, body)| {
            (
                serde_json::from_value(Value::String(protocol)).unwrap(),
                Bytes::from(body.to_string()),
            )
        })
        .collect();
    for (&source, body) in &bodies {
        for (&target, golden) in &bodies {
            let translated = translate::translate_request(
                source,
                target,
                body.clone(),
                Some("fixture"),
                &caps(),
            )
            .unwrap();
            assert_eq!(
                normalize(parse_request(target, &translated, Some("fixture")).unwrap()),
                normalize(parse_request(target, golden, Some("fixture")).unwrap()),
                "{source:?} -> {target:?}"
            );
        }
    }
}

#[test]
fn explicitly_declared_budget_off_is_separate_from_nonzero_acceptance() {
    use noli_gateway::translate::effort::{EffortEncoding, EffortMapping};
    let mapping = EffortMapping {
        levels: [(Effort::None, EffortEncoding::Disabled)].into(),
        budget_range: Some((1024, 64000)),
    };
    assert!(mapping.accepts_budget(0));
    assert!(!mapping.accepts_budget(1));
    assert!(!mapping.accepts_budget(1023));
    assert!(mapping.accepts_budget(1024));
    assert!(mapping.accepts_budget(64000));
    assert!(!mapping.accepts_budget(64001));
    for reasoning in [
        ReasoningConfig {
            effort: Some(Effort::None),
            ..Default::default()
        },
        ReasoningConfig {
            budget_tokens: Some(0),
            ..Default::default()
        },
    ] {
        assert_eq!(
            mapping.map("fixture", &reasoning).unwrap().budget_tokens,
            Some(0)
        );
    }
    let undeclared = EffortMapping {
        levels: Default::default(),
        ..mapping
    };
    assert!(!undeclared.accepts_budget(0));
}

#[test]
fn anthropic_request_omits_unsigned_reasoning_without_changing_output_or_tools() {
    let request = json!({"model":"fixture","max_tokens":4096,"messages":[
        {"role":"user","content":"task"},
        {"role":"assistant","content":[{"type":"thinking","thinking":"unsigned private reasoning"}]},
        {"role":"assistant","content":[
            {"type":"thinking","thinking":"foreign private reasoning","signature":""},
            {"type":"text","text":"visible answer"},
            {"type":"thinking","thinking":"signed reasoning","signature":"signed-fixture"},
            {"type":"redacted_thinking","data":"opaque-fixture"},
            {"type":"tool_use","id":"tool-1","name":"read","input":{"path":"file"}}
        ]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"tool-1","content":"result"}]}
    ]});
    let parsed = parse_request(WireProtocol::AnthropicMessages, &serde_json::to_vec(&request).unwrap(), None).unwrap();
    let emitted: Value = serde_json::from_slice(&emit_request(WireProtocol::AnthropicMessages, &parsed).unwrap()).unwrap();
    assert_eq!(emitted["messages"].as_array().unwrap().len(), 3);
    assert_eq!(emitted["messages"][1]["content"], json!([
        {"type":"text","text":"visible answer"},
        {"type":"thinking","thinking":"signed reasoning","signature":"signed-fixture"},
        {"type":"redacted_thinking","data":"opaque-fixture"},
        {"type":"tool_use","id":"tool-1","name":"read","input":{"path":"file"}}
    ]));
    assert_eq!(emitted["messages"][2]["content"][0]["tool_use_id"], "tool-1");
    assert_eq!(emitted["messages"][2]["content"][0]["content"][0]["text"], "result");
}

#[test]
fn malformed_anthropic_thinking_signature_is_not_treated_as_unsigned() {
    for signature in [Value::Null, json!(3), json!({}), json!([])] {
        let body = json!({"model":"fixture","max_tokens":4096,"messages":[
            {"role":"assistant","content":[{"type":"thinking","thinking":"fixture","signature":signature}]}
        ]});
        assert!(matches!(parse_request(WireProtocol::AnthropicMessages, &serde_json::to_vec(&body).unwrap(), None),
            Err(GatewayError::Upstream { class: ErrorClass::InvalidRequest, status: 400, .. })));
    }
}

#[test]
fn all_unsigned_anthropic_history_fails_before_emitting_an_empty_request() {
    let body = json!({"model":"fixture","max_tokens":4096,"messages":[
        {"role":"assistant","content":[{"type":"thinking","thinking":"fixture"}]}
    ]});
    let request = parse_request(WireProtocol::AnthropicMessages, &serde_json::to_vec(&body).unwrap(), None).unwrap();
    assert!(matches!(emit_request(WireProtocol::AnthropicMessages, &request),
        Err(GatewayError::Upstream { class: ErrorClass::InvalidRequest, status: 400, .. })));
}

#[test]
fn anthropic_error_tool_images_are_preserved_outside_text_only_error_result() {
    let body = json!({"model":"fixture","max_tokens":4096,"messages":[
        {"role":"assistant","content":[{"type":"tool_use","id":"call_fixture","name":"inspect","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"call_fixture","is_error":true,"content":[
            {"type":"text","text":"Image read failed"},
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":"fixture-image"}}
        ]}]}
    ]});
    let canonical=parse_request(WireProtocol::AnthropicMessages,&serde_json::to_vec(&body).unwrap(),None).unwrap();
    let wire:Value=serde_json::from_slice(&emit_request(WireProtocol::AnthropicMessages,&canonical).unwrap()).unwrap();
    let content=&wire["messages"][1]["content"];
    assert_eq!(content[0]["is_error"],true);
    assert_eq!(content[0]["content"],json!([{"type":"text","text":"Image read failed"}]));
    assert_eq!(content[2]["type"],"image");
    assert_eq!(content[2]["source"]["data"],"fixture-image");
    let mut image_only = body;
    image_only["messages"][1]["content"][0]["content"].as_array_mut().unwrap().remove(0);
    let canonical = parse_request(WireProtocol::AnthropicMessages, &serde_json::to_vec(&image_only).unwrap(), None).unwrap();
    let wire: Value = serde_json::from_slice(&emit_request(WireProtocol::AnthropicMessages, &canonical).unwrap()).unwrap();
    assert_eq!(wire["messages"][1]["content"][0]["content"], json!([{"type":"text","text":"Tool failed with no output."}]));
    assert_eq!(wire["messages"][1]["content"][2]["source"]["data"], "fixture-image");
}

#[test]
fn anthropic_strict_function_codec_preserves_flag_and_raw_schema() {
    for flag in ["true", "false"] {
        let body = format!(r#"{{"model":"fixture","max_tokens":512,"messages":[{{"role":"user","content":"hello"}}],"tools":[{{"name":"inspect","strict":{flag},"input_schema":{{ "type":"object", "properties":{{"value":{{"type":"integer"}}}}, "required":["value"], "additionalProperties":false }}}}]}}"#);
        let request = parse_request(WireProtocol::AnthropicMessages, body.as_bytes(), None).unwrap();
        let ToolDef::Function { parameters, strict, .. } = &request.tools[0] else { panic!("strict tool must not become opaque") };
        assert_eq!(*strict, Some(flag == "true"));
        let emitted = emit_request(WireProtocol::AnthropicMessages, &request).unwrap();
        let roundtrip = parse_request(WireProtocol::AnthropicMessages, &emitted, None).unwrap();
        assert_eq!(roundtrip.tools, request.tools);
        assert!(parameters.get().contains("{ \"type\""));
    }
}

#[test]
fn advertised_tier_gate_is_target_aware_and_never_silently_drops_control() {
    let mut capabilities = caps();
    capabilities.metadata = Some(noli_gateway::provider::ModelMetadata {
        service_tiers: Some(Vec::new()), ..Default::default()
    });
    assert!(matrix::check_service_tier("flex", &capabilities, "fixture", WireProtocol::CodexResponses).is_ok());
    assert!(matrix::check_service_tier("flex", &capabilities, "fixture", WireProtocol::OpenAiResponses).is_err());
    assert!(matrix::check_service_tier("priority", &capabilities, "fixture", WireProtocol::CodexResponses).is_err());
    for tier in ["auto", "default"] {
        assert!(matrix::check_service_tier(tier, &capabilities, "fixture", WireProtocol::CodexResponses).is_ok());
    }
    capabilities.metadata.as_mut().unwrap().service_tiers = Some(vec![noli_gateway::provider::ModelServiceTier { id: "priority".into(), ..Default::default() }]);
    assert!(matrix::check_service_tier("fast", &capabilities, "fixture", WireProtocol::CodexResponses).is_ok());
    assert!(matrix::check_service_tier("ultrafast", &capabilities, "fixture", WireProtocol::CodexResponses).is_err());
    capabilities.metadata = None;
    assert!(matrix::check_service_tier("ultrafast", &capabilities, "fixture", WireProtocol::CodexResponses).is_err());
}
