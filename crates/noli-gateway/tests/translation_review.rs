#![allow(clippy::unwrap_used, clippy::expect_used)]
use bytes::Bytes;
use noli_gateway::{canonical::*, protocol::*, provider::ModelCapabilities, translate};
use serde_json::{Value, json};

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

fn decode(protocol: WireProtocol, values: Vec<Value>) -> CanonicalResponse {
    let mut decoder = StreamDecoder::new(protocol, StreamTransport::Sse);
    let mut assembler = ResponseAssembler::default();
    for value in values {
        let frame = if protocol == WireProtocol::AnthropicMessages {
            format!("event: {}\ndata: {value}\n\n", value["type"].as_str().unwrap())
        } else { format!("data: {value}\n\n") };
        for event in decoder.push(frame.as_bytes()) {
            assembler.push(&event).unwrap();
        }
    }
    for event in decoder.finish() {
        assembler.push(&event).unwrap();
    }
    assembler.finish().unwrap()
}

fn encode(protocol: WireProtocol, events: &[StreamEvent]) -> Vec<Value> {
    let transport = if protocol == WireProtocol::AnthropicMessages {
        StreamTransport::Sse
    } else {
        StreamTransport::WebSocket
    };
    let mut encoder = StreamEncoder::new(protocol, transport);
    events
        .iter()
        .flat_map(|event| encoder.encode(event).unwrap())
        .map(|frame| {
            if transport == StreamTransport::Sse {
                let text = std::str::from_utf8(&frame).unwrap();
                serde_json::from_str(
                    text.lines()
                        .find_map(|line| line.strip_prefix("data: "))
                        .unwrap(),
                )
                .unwrap()
            } else {
                serde_json::from_slice(&frame).unwrap()
            }
        })
        .collect()
}

fn start() -> StreamEvent {
    StreamEvent::Start {
        response_id: Some("r".into()),
        model: "m".into(),
    }
}

fn text(text: &str) -> ContentPart {
    ContentPart::Text {
        text: text.into(),
        cache: None,
    }
}

#[test]
fn responses_fixture_stream_equals_nonstream() {
    for protocol in [WireProtocol::OpenAiResponses, WireProtocol::CodexResponses] {
        let fixture: Value = serde_json::from_str(include_str!(
            "fixtures/omp/openai-responses/tool-cycle.json"
        ))
        .unwrap();
        for turn in ["first", "second"] {
            let events = fixture["scriptedResponses"][turn]
                .as_array()
                .unwrap()
                .clone();
            let full = events.last().unwrap()["response"].clone();
            let actual = decode(protocol, events.clone());
            let expected = parse_response(protocol, full.to_string().as_bytes()).unwrap();
            assert_eq!(actual, expected, "{protocol:?} {turn}");
            let emitted: Value =
                serde_json::from_slice(&emit_response(protocol, &actual).unwrap()).unwrap();
            assert_eq!(emitted["output"], full["output"]);
            // Exercise decoder -> encoder, not just independent self-roundtrips.
            let mut decoder = StreamDecoder::new(protocol, StreamTransport::WebSocket);
            let mut canonical = Vec::new();
            for event in events {
                canonical.extend(decoder.push(event.to_string().as_bytes()));
            }
            canonical.extend(decoder.finish());
            let frames = encode(protocol, &canonical);
            let items: Vec<_> = frames
                .iter()
                .filter(|frame| frame["type"] == "response.output_item.done")
                .map(|frame| frame["item"].clone())
                .collect();
            assert_eq!(Value::Array(items), full["output"]);
            assert_eq!(decode(protocol, frames), expected);
        }
    }
}

#[test]
fn responses_done_text_is_not_dropped() {
    for content in [
        json!([{"type":"output_text","text":"final","annotations":[{"type":"url_citation","url":"https://example.com","title":"Citation","start_index":0,"end_index":5}]}]),
        json!([{"type":"output_text","text":"first"},{"type":"output_text","text":"second"}]),
    ] {
        let item = json!({"type":"message","role":"assistant","content":content});
        let response = decode(
            WireProtocol::OpenAiResponses,
            vec![
                json!({"type":"response.created","response":{"id":"r","model":"m"}}),
                json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","role":"assistant","content":[]}}),
                json!({"type":"response.output_text.delta","output_index":0,"delta":"provisional"}),
                json!({"type":"response.output_item.done","output_index":0,"item":item}),
                json!({"type":"response.completed","response":{"status":"completed","usage":{}}}),
            ],
        );
        let wire: Value = serde_json::from_slice(
            &emit_response(WireProtocol::OpenAiResponses, &response).unwrap(),
        )
        .unwrap();
        assert_eq!(wire["output"], json!([item]));
    }
}

#[test]
fn responses_authoritative_function_replaces_partial_arguments() {
    let item = json!({"type":"function_call","id":"fc","status":"completed","call_id":"call","name":"inspect","arguments":"{\"final\":true}"});
    let response = decode(
        WireProtocol::OpenAiResponses,
        vec![
            json!({"type":"response.created","response":{"id":"r","model":"m"}}),
            json!({"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc","call_id":"call","name":"inspect","arguments":""}}),
            json!({"type":"response.function_call_arguments.delta","output_index":0,"delta":"{\"partial\":"}),
            json!({"type":"response.output_item.done","output_index":0,"item":item}),
            json!({"type":"response.completed","response":{"status":"completed","usage":{}}}),
        ],
    );
    assert_eq!(response.stop, StopReason::ToolUse);
    let wire: Value =
        serde_json::from_slice(&emit_response(WireProtocol::OpenAiResponses, &response).unwrap())
            .unwrap();
    assert_eq!(wire["output"], json!([item]));
}

#[test]
fn complete_text_block_roundtrip() {
    let events = [
        start(),
        StreamEvent::ContentBlock {
            index: 0,
            content: text("complete"),
        },
        StreamEvent::Stop(StopReason::EndTurn),
    ];
    let frames = encode(WireProtocol::OpenAiResponses, &events);
    let response = decode(WireProtocol::OpenAiResponses, frames.clone());
    let wire: Value =
        serde_json::from_slice(&emit_response(WireProtocol::OpenAiResponses, &response).unwrap())
            .unwrap();
    assert_eq!(wire["output"][0]["content"][0]["text"], "complete");
    assert_eq!(wire["output"][0]["id"], "item_0");
    assert_eq!(frames.last().unwrap()["response"]["output"], wire["output"]);
}

fn completed_response_frames(protocol: WireProtocol) -> Vec<Value> {
    encode(
        protocol,
        &[
            start(),
            StreamEvent::ReasoningDelta {
                index: 0,
                text: "think".into(),
            },
            StreamEvent::TextDelta {
                index: 1,
                text: "hel".into(),
            },
            StreamEvent::TextDelta {
                index: 1,
                text: "lo".into(),
            },
            StreamEvent::Stop(StopReason::EndTurn),
        ],
    )
}

#[test]
fn responses_encoder_closes_text_and_reasoning_before_completion() {
    for protocol in [WireProtocol::OpenAiResponses, WireProtocol::CodexResponses] {
        let frames = completed_response_frames(protocol);
        let terminal = frames
            .iter()
            .position(|frame| frame["type"] == "response.completed")
            .unwrap();
        for (index, kind, field, expected) in [
            (0, "reasoning", "summary", "think"),
            (1, "message", "content", "hello"),
        ] {
            let added = frames
                .iter()
                .find(|frame| {
                    frame["type"] == "response.output_item.added" && frame["output_index"] == index
                })
                .unwrap();
            let done = frames
                .iter()
                .position(|frame| {
                    frame["type"] == "response.output_item.done" && frame["output_index"] == index
                })
                .unwrap();
            assert!(done < terminal);
            assert_eq!(frames[done]["item"]["type"], kind);
            assert_eq!(frames[done]["item"]["id"], added["item"]["id"]);
            assert_eq!(frames[done]["item"][field][0]["text"], expected);
            assert_eq!(
                frames[terminal]["response"]["output"][index as usize],
                frames[done]["item"]
            );
            let prefix = if index == 0 {
                "response.reasoning_summary"
            } else {
                "response.output"
            };
            assert!(
                frames[..done]
                    .iter()
                    .any(|frame| frame["type"] == format!("{prefix}_text.done")
                        && frame["output_index"] == index)
            );
            let part = if index == 0 {
                "response.reasoning_summary_part.done"
            } else {
                "response.content_part.done"
            };
            assert!(
                frames[..done]
                    .iter()
                    .any(|frame| frame["type"] == part && frame["output_index"] == index)
            );
            assert_eq!(
                frames
                    .iter()
                    .filter(|frame| frame["type"] == "response.output_item.done"
                        && frame["output_index"] == index)
                    .count(),
                1
            );
        }
    }
}

#[test]
fn same_protocol_native_choice_passthrough() {
    for choice in [
        json!({"type":"web_search_preview"}),
        json!({"type":"custom","name":"apply_patch"}),
        json!({"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"inspect"}]}),
    ] {
        for protocol in [
            WireProtocol::OpenAiResponses,
            WireProtocol::CodexResponses,
            WireProtocol::OpenAiChat,
        ] {
            let mut value =
                json!({"model":"m","tools":[{"type":"web_search_preview"}],"tool_choice":choice});
            if protocol == WireProtocol::OpenAiChat {
                value["messages"] = json!([{ "role":"user", "content":"hello" }]);
            } else {
                value["input"] = json!("hello");
            }
            let body = Bytes::from(value.to_string());
            assert_eq!(
                translate::translate_request(protocol, protocol, body.clone(), None, &caps())
                    .unwrap(),
                body
            );
            let parsed = parse_request(protocol, &body, None).unwrap();
            let emitted: Value =
                serde_json::from_slice(&emit_request(protocol, &parsed).unwrap()).unwrap();
            assert_eq!(emitted["tool_choice"], choice);
            assert!(matches!(
                translate::translate_request(
                    protocol,
                    WireProtocol::AnthropicMessages,
                    body,
                    None,
                    &caps()
                ),
                Err(GatewayError::Capability { .. })
            ));
        }
    }
}

#[test]
fn adaptive_and_empty_reasoning_require_encodable_configuration() {
    let anthropic = Bytes::from_static(br#"{"model":"m","messages":[{"role":"user","content":"hello"}],"max_tokens":1024,"thinking":{"type":"adaptive"}}"#);
    for target in [WireProtocol::OpenAiChat, WireProtocol::OpenAiResponses] {
        assert!(matches!(
            translate::translate_request(
                WireProtocol::AnthropicMessages,
                target,
                anthropic.clone(),
                None,
                &caps()
            ),
            Err(GatewayError::Capability { .. })
        ));
    }
    let responses = Bytes::from_static(br#"{"model":"m","input":"hello","reasoning":{}}"#);
    assert_eq!(
        translate::translate_request(
            WireProtocol::OpenAiResponses,
            WireProtocol::OpenAiResponses,
            responses.clone(),
            None,
            &caps()
        )
        .unwrap(),
        responses
    );
    assert!(matches!(
        translate::translate_request(
            WireProtocol::OpenAiResponses,
            WireProtocol::OpenAiChat,
            responses,
            None,
            &caps()
        ),
        Err(GatewayError::Capability { .. })
    ));
}


#[test]
fn anthropic_stream_extra_fields_survive_native_assembly_and_reject_foreign_egress() {
    for block in [
        json!({"type":"text","text":"answer","custom_field":"retain"}),
        json!({"type":"thinking","thinking":"reason","signature":"signed","custom_field":"retain"}),
        json!({"type":"tool_use","id":"call","name":"f","input":{},"custom_field":"retain"}),
    ] {
        let response = decode(WireProtocol::AnthropicMessages, vec![
            json!({"type":"message_start","message":{"id":"r","model":"m"}}),
            json!({"type":"content_block_start","index":0,"content_block":block}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            json!({"type":"message_stop"}),
        ]);
        assert!(matches!(response.content.as_slice(), [ContentPart::ProviderNative { protocol: WireProtocol::AnthropicMessages, .. }]));
        let emitted: Value = serde_json::from_slice(&emit_response(WireProtocol::AnthropicMessages, &response).unwrap()).unwrap();
        assert_eq!(emitted["content"][0], block);
        assert!(emit_response(WireProtocol::OpenAiChat, &response).is_err());
    }
}

fn gemini(parts: Value, finish: bool) -> Value {
    let mut value = json!({"responseId":"r","modelVersion":"m","candidates":[{"content":{"role":"model","parts":parts}}]});
    if finish {
        value["candidates"][0]["finishReason"] = json!("STOP");
    }
    value
}

#[test]
fn gemini_stream_extra_field_not_dropped() {
    for part in [
        json!({"text":"answer","custom_field":"retain"}),
        json!({"functionCall":{"id":"call","name":"f","args":{}},"custom_field":"retain"}),
        json!({"text":"reason","thought":true,"thoughtSignature":"sig","custom_field":"retain"}),
    ] {
        let value = gemini(json!([part]), true);
        let actual = decode(WireProtocol::GeminiGenerate, vec![value.clone()]);
        let expected =
            parse_response(WireProtocol::GeminiGenerate, value.to_string().as_bytes()).unwrap();
        assert_eq!(actual, expected);
        let emitted: Value =
            serde_json::from_slice(&emit_response(WireProtocol::GeminiGenerate, &actual).unwrap())
                .unwrap();
        assert_eq!(emitted["candidates"][0]["content"]["parts"], json!([part]));
    }
}

#[test]
fn gemini_stream_order_is_lossless() {
    for parts in [
        json!([{"text":"before"},{"functionCall":{"id":"call","name":"f","args":{}}},{"text":"after"}]),
        json!([{"text":"first","thought":true,"thoughtSignature":"s1"},{"text":"visible"},{"text":"second","thought":true,"thoughtSignature":"s2"}]),
        json!([{"text":"first"},{"text":"second"}]),
    ] {
        let value = gemini(parts, true);
        assert_eq!(
            decode(WireProtocol::GeminiGenerate, vec![value.clone()]),
            parse_response(WireProtocol::GeminiGenerate, value.to_string().as_bytes()).unwrap()
        );
    }
}

#[test]
fn gemini_contiguous_chunks_preserve_tool_and_signed_boundaries() {
    let values = vec![
        gemini(json!([{"text":"be"}]), false),
        gemini(
            json!([{"text":"fore"},{"functionCall":{"id":"call","name":"f","args":{}}},{"text":"af"}]),
            false,
        ),
        gemini(
            json!([{"text":"ter"},{"text":"first","thought":true,"thoughtSignature":"s1"}]),
            false,
        ),
        gemini(
            json!([{"text":"second","thought":true,"thoughtSignature":"s2"}]),
            true,
        ),
    ];
    let full = gemini(
        json!([{"text":"before"},{"functionCall":{"id":"call","name":"f","args":{}}},{"text":"after"},{"text":"first","thought":true,"thoughtSignature":"s1"},{"text":"second","thought":true,"thoughtSignature":"s2"}]),
        true,
    );
    assert_eq!(
        decode(WireProtocol::GeminiGenerate, values),
        parse_response(WireProtocol::GeminiGenerate, full.to_string().as_bytes()).unwrap()
    );
}

#[test]
fn anthropic_translation_requires_generation_max_tokens() {
    for source in [WireProtocol::OpenAiChat, WireProtocol::OpenAiResponses] {
        let body = Bytes::from(
            if source == WireProtocol::OpenAiChat {
                json!({"model":"m","messages":[{"role":"user","content":"fixture"}]})
            } else {
                json!({"model":"m","input":[{"role":"user","content":"fixture"}]})
            }
            .to_string(),
        );
        assert!(
            matches!(translate::translate_request(source, WireProtocol::AnthropicMessages, body.clone(), None, &caps()), Err(GatewayError::Capability { feature, .. }) if feature == "Anthropic generation max_tokens")
        );
        let mut capabilities = caps();
        capabilities.max_output_tokens = Some(4096);
        let emitted = translate::translate_request(
            source,
            WireProtocol::AnthropicMessages,
            body,
            None,
            &capabilities,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&emitted).unwrap()["max_tokens"],
            4096
        );
    }
    let count_body = br#"{"model":"m","messages":[]}"#;
    assert!(
        parse_request(WireProtocol::AnthropicMessages, count_body, None)
            .unwrap()
            .output
            .max_tokens
            .is_none()
    );
    let request = parse_request(
        WireProtocol::AnthropicMessages,
        br#"{"model":"m","messages":[],"max_tokens":0}"#,
        None,
    )
    .unwrap();
    assert!(matches!(
        emit_request(WireProtocol::AnthropicMessages, &request),
        Err(GatewayError::Capability { .. })
    ));
}

#[test]
fn anthropic_cache_usage_is_consumable_by_omp() {
    for (short, long, aggregate) in [
        (Count::Reported(3), Count::Reported(7), Some(10)),
        (Count::Reported(0), Count::Reported(0), Some(0)),
        (Count::Unknown, Count::Reported(7), None),
        (Count::Reported(3), Count::Unknown, None),
        (Count::Unknown, Count::Unknown, None),
        (Count::Reported(u64::MAX), Count::Reported(1), None),
    ] {
        let usage = UsageReport {
            input: Count::Reported(20),
            output: Count::Reported(12),
            cache_write_5m: short,
            cache_write_1h: long,
            ..Default::default()
        };
        let response = CanonicalResponse {
            response_id: Some("r".into()),
            model: "m".into(),
            content: vec![text("hello")],
            usage,
            stop: StopReason::EndTurn,
            native_metadata: None,
        };
        let value: Value = serde_json::from_slice(
            &emit_response(WireProtocol::AnthropicMessages, &response).unwrap(),
        )
        .unwrap();
        let frames = encode(
            WireProtocol::AnthropicMessages,
            &[
                start(),
                StreamEvent::Usage(usage),
                StreamEvent::Stop(StopReason::EndTurn),
            ],
        );
        let delta = frames
            .iter()
            .find(|frame| frame["type"] == "message_delta")
            .unwrap();
        for wire in [&value["usage"], &delta["usage"]] {
            assert_eq!(
                wire.get("cache_creation_input_tokens")
                    .and_then(Value::as_u64),
                aggregate
            );
            assert_eq!(
                wire["cache_creation"]
                    .get("ephemeral_5m_input_tokens")
                    .and_then(Value::as_u64),
                short.value()
            );
            assert_eq!(
                wire["cache_creation"]
                    .get("ephemeral_1h_input_tokens")
                    .and_then(Value::as_u64),
                long.value()
            );
        }
    }
}

#[test]
fn raw_override_replaces_semantically_equal_bytes() {
    use translate::payload_rules::*;
    for (before, replacement, expected) in [
        ("{\"n\":1.0}", "1e0", "{\"n\":1e0}"),
        ("{\"n\":{\"v\":1}}", "{ \"v\": 1 }", "{\"n\":{ \"v\": 1 }}"),
    ] {
        let rules = PayloadRules {
            override_raw: vec![SetRule {
                selectors: vec![Selector {
                    model: "*".into(),
                    ..Default::default()
                }],
                params: vec![Assignment {
                    path: JsonPath::parse("n").unwrap(),
                    value: AssignmentValue::Raw(RawJson::from_string(replacement.into()).unwrap()),
                }],
            }],
            ..Default::default()
        };
        let headers = http::HeaderMap::new();
        let output = rules
            .apply(
                RuleContext {
                    model: "m",
                    requested_model: "m",
                    source: WireProtocol::OpenAiChat,
                    target: WireProtocol::OpenAiChat,
                    headers: &headers,
                },
                Bytes::copy_from_slice(before.as_bytes()),
                None,
            )
            .unwrap();
        assert_eq!(output.as_ref(), expected.as_bytes());
    }
}

#[test]
fn gemini_effort_requires_model_mapping() {
    for model in ["gemini-2.5-pro", "gemini-3-pro"] {
        let body =
            Bytes::from(json!({"model":model,"messages":[],"reasoning_effort":"high"}).to_string());
        assert!(
            matches!(translate::translate_request(WireProtocol::OpenAiChat, WireProtocol::GeminiGenerate, body, None, &caps()), Err(GatewayError::Capability { feature, .. }) if feature == "model-specific Gemini effort mapping")
        );
    }
}

#[test]
fn model_budget_and_level_profiles_apply_through_public_translation() {
    use translate::effort::{EffortEncoding, EffortMapping};
    for (model, encoding, expected) in [
        (
            "gemini-2.5-pro",
            EffortEncoding::Budget(8192),
            json!({"thinkingBudget":8192}),
        ),
        (
            "gemini-3-pro",
            EffortEncoding::Level(Effort::High),
            json!({"thinkingLevel":"HIGH"}),
        ),
    ] {
        let mapping = EffortMapping {
            levels: [(Effort::High, encoding)].into(),
            budget_range: Some((128, 32768)),
        };
        for source in [WireProtocol::OpenAiChat, WireProtocol::OpenAiResponses] {
            let body = Bytes::from(
                if source == WireProtocol::OpenAiChat {
                    json!({"model":model,"messages":[],"reasoning_effort":"high"})
                } else {
                    json!({"model":model,"input":[],"reasoning":{"effort":"high"}})
                }
                .to_string(),
            );
            let bytes = translate::translate_request_with_effort_mapping(
                source,
                WireProtocol::GeminiGenerate,
                body.clone(),
                None,
                &caps(),
                &mapping,
            )
            .unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap()["generationConfig"]["thinkingConfig"],
                expected
            );
            assert!(matches!(
                translate::translate_request_with_effort_mapping(
                    source,
                    WireProtocol::GeminiGenerate,
                    body,
                    None,
                    &caps(),
                    &EffortMapping::default()
                ),
                Err(GatewayError::Capability { .. })
            ));
        }
    }
}

/// #131: a thread handed to a model without parallel tool calls keeps working.
/// Past multi-call turns are history; only `parallel_tool_calls: true` asks for
/// parallel generation.
#[test]
fn parallel_history_is_replayable_but_parallel_requests_are_capability_checked() {
    let mut capabilities = caps();
    capabilities.parallel_tools = false;
    let body = |parallel: Option<bool>| {
        let mut body = json!({"model":"m","tools":[{"type":"function","name":"f","parameters":{"type":"object","properties":{}}}],"input":[
            {"type":"message","role":"user","content":[{"type":"input_text","text":"call f twice"}]},
            {"type":"function_call","call_id":"a","name":"f","arguments":"{}"},
            {"type":"function_call","call_id":"b","name":"f","arguments":"{}"},
            {"type":"function_call_output","call_id":"a","output":"one"},
            {"type":"function_call_output","call_id":"b","output":"two"},
            {"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]}]});
        if let Some(parallel) = parallel { body["parallel_tool_calls"] = json!(parallel); }
        Bytes::from(body.to_string())
    };
    let sent: Value = serde_json::from_slice(&translate::translate_request(WireProtocol::OpenAiResponses, WireProtocol::OpenAiResponses, body(None), None, &capabilities).unwrap()).unwrap();
    assert_eq!(sent["input"].as_array().unwrap().iter().filter(|item| item["type"] == "function_call").count(), 2);
    assert!(sent.get("parallel_tool_calls").is_none());
    let anthropic: Value = serde_json::from_slice(&translate::translate_request(WireProtocol::OpenAiChat, WireProtocol::AnthropicMessages,
        Bytes::from_static(br#"{"model":"m","max_tokens":16,"messages":[{"role":"assistant","content":null,"tool_calls":[{"id":"a","type":"function","function":{"name":"f","arguments":"{}"}},{"id":"b","type":"function","function":{"name":"f","arguments":"{}"}}]},{"role":"tool","tool_call_id":"a","content":"one"},{"role":"tool","tool_call_id":"b","content":"two"}]}"#),
        None, &capabilities).unwrap()).unwrap();
    assert_eq!(anthropic["messages"][0]["content"].as_array().unwrap().iter().filter(|part| part["type"] == "tool_use").count(), 2);
    assert!(
        matches!(translate::translate_request(WireProtocol::OpenAiResponses, WireProtocol::OpenAiResponses, body(Some(true)), None, &capabilities), Err(GatewayError::Capability { feature, .. }) if feature == "parallel tools")
    );
}

#[test]
fn gemini_include_thoughts_not_dropped() {
    for include in [false, true] {
        let body = Bytes::from(json!({"contents":[],"generationConfig":{"thinkingConfig":{"includeThoughts":include,"thinkingBudget":2048}}}).to_string());
        assert_eq!(
            translate::translate_request(
                WireProtocol::GeminiGenerate,
                WireProtocol::GeminiGenerate,
                body.clone(),
                Some("m"),
                &caps()
            )
            .unwrap(),
            body
        );
        assert!(matches!(
            translate::translate_request(
                WireProtocol::GeminiGenerate,
                WireProtocol::AnthropicMessages,
                body,
                Some("m"),
                &caps()
            ),
            Err(GatewayError::Capability { .. })
        ));
    }
}

async fn consume_responses(frames: &[Value]) -> Value {
    use std::{path::PathBuf, process::Stdio, time::Duration};
    use tokio::io::AsyncWriteExt;
    let root = std::env::var_os("NOLI_OMP_SDK_ROOT").expect("NOLI_OMP_SDK_ROOT");
    let home = tempfile::tempdir().unwrap();
    let input = serde_json::to_vec(&frames).unwrap();
    let mut child = tokio::process::Command::new("bun")
        .arg(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/support/translation_consumer.ts"),
        )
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
    child.stdin.take().unwrap().write_all(&input).await.unwrap();
    let output = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[tokio::test]
#[ignore = "requires Bun and the pinned 18.8.2 SDK; NOLI_OMP_SDK_ROOT selects its installation"]
async fn responses_completion_replays_through_pinned_omp_consumer() {
    let frames = completed_response_frames(WireProtocol::OpenAiResponses);
    let result = consume_responses(&frames).await;
    assert_eq!(
        result["history"],
        frames.last().unwrap()["response"]["output"]
    );
    assert_eq!(result["output"]["content"][0]["thinking"], "think");
    assert_eq!(result["output"]["content"][1]["text"], "hello");
    assert_eq!(
        serde_json::from_str::<Value>(
            result["output"]["content"][0]["thinkingSignature"]
                .as_str()
                .unwrap()
        )
        .unwrap(),
        result["history"][0]
    );
    assert_eq!(
        serde_json::from_str::<Value>(
            result["output"]["content"][1]["textSignature"]
                .as_str()
                .unwrap()
        )
        .unwrap()["id"],
        "item_1"
    );
    for kind in ["thinking_end", "text_end"] {
        assert_eq!(
            result["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|event| *event == kind)
                .count(),
            1
        );
    }
}

fn reencoded_fixture_frames(protocol: WireProtocol, turn: &str) -> Vec<Value> {
    let fixture: Value = serde_json::from_str(include_str!(
        "fixtures/omp/openai-responses/tool-cycle.json"
    ))
    .unwrap();
    let mut decoder = StreamDecoder::new(protocol, StreamTransport::WebSocket);
    let mut events = Vec::new();
    for frame in fixture["scriptedResponses"][turn].as_array().unwrap() {
        events.extend(decoder.push(frame.to_string().as_bytes()));
    }
    events.extend(decoder.finish());
    encode(protocol, &events)
}

#[test]
fn responses_native_item_ids_are_stable_from_added_to_done() {
    for protocol in [WireProtocol::OpenAiResponses, WireProtocol::CodexResponses] {
        for turn in ["first", "second"] {
            let frames = reencoded_fixture_frames(protocol, turn);
            for done in frames
                .iter()
                .filter(|frame| frame["type"] == "response.output_item.done")
            {
                let index = &done["output_index"];
                let added = frames
                    .iter()
                    .find(|frame| {
                        frame["type"] == "response.output_item.added"
                            && frame["output_index"] == *index
                    })
                    .unwrap();
                assert_eq!(
                    added["item"]["id"], done["item"]["id"],
                    "{protocol:?} {turn}"
                );
                for frame in frames.iter().filter(|frame| {
                    frame["output_index"] == *index && frame.get("item_id").is_some()
                }) {
                    assert_eq!(frame["item_id"], done["item"]["id"]);
                }
            }
        }
    }
}

#[tokio::test]
#[ignore = "requires Bun and the pinned 18.8.2 SDK; NOLI_OMP_SDK_ROOT selects its installation"]
async fn responses_recorded_tool_ids_survive_pinned_omp_next_turn() {
    for protocol in [WireProtocol::OpenAiResponses, WireProtocol::CodexResponses] {
        let frames = reencoded_fixture_frames(protocol, "first");
        let result = consume_responses(&frames).await;
        let replay = result["replay"].as_array().unwrap();
        for index in [1, 2] {
            let call_id = format!("call_fixture_{index}");
            let item_id = format!("fc_fixture_{index}");
            let call = replay
                .iter()
                .find(|item| item["type"] == "function_call" && item["call_id"] == call_id)
                .unwrap();
            assert_eq!(call["id"], item_id);
            let content = result["output"]["content"].as_array().unwrap();
            assert!(
                content.iter().any(|part| part["type"] == "toolCall"
                    && part["id"] == format!("{call_id}|{item_id}"))
            );
        }
    }
}

#[test]
fn anthropic_aggregate_only_cache_usage_survives_recorded_turns() {
    let fixture: Value = serde_json::from_str(include_str!(
        "fixtures/omp/anthropic-messages/tool-cycle.json"
    ))
    .unwrap();
    for turn in ["first", "second"] {
        let values = fixture["scriptedResponses"][turn].as_array().unwrap();
        let mut decoder = StreamDecoder::new(WireProtocol::AnthropicMessages, StreamTransport::Sse);
        let mut events = Vec::new();
        for value in values {
            events.extend(decoder.push(format!("data: {value}\n\n").as_bytes()));
        }
        events.extend(decoder.finish());
        let response = decode(WireProtocol::AnthropicMessages, values.clone());
        let full: Value = serde_json::from_slice(
            &emit_response(WireProtocol::AnthropicMessages, &response).unwrap(),
        )
        .unwrap();
        assert_eq!(full["usage"]["cache_creation_input_tokens"], 10);
        assert_eq!(response.usage.cache_write_5m, Count::Unknown);
        assert_eq!(response.usage.cache_write_1h, Count::Unknown);
        assert!(full["usage"].get("cache_creation").is_none());
        for frame in encode(WireProtocol::AnthropicMessages, &events)
            .iter()
            .filter(|frame| frame["type"] == "message_delta")
        {
            assert_eq!(frame["usage"]["cache_creation_input_tokens"], 10);
            assert!(frame["usage"].get("cache_creation").is_none());
        }
    }
}

#[test]
fn gemini_explicit_disabled_mapping_accepts_zero_outside_positive_budget_range() {
    use translate::effort::{EffortEncoding, EffortMapping};
    let body = Bytes::from_static(
        br#"{"model":"gemini-2.5-flash","messages":[],"reasoning_effort":"none"}"#,
    );
    for range in [Some((0, 32768)), Some((128, 32768)), None] {
        let mapping = EffortMapping {
            levels: [(Effort::None, EffortEncoding::Disabled)].into(),
            budget_range: range,
        };
        let result = translate::translate_request_with_effort_mapping(
            WireProtocol::OpenAiChat,
            WireProtocol::GeminiGenerate,
            body.clone(),
            None,
            &caps(),
            &mapping,
        );
        let wire: Value = serde_json::from_slice(&result.unwrap()).unwrap();
        assert_eq!(
            wire["generationConfig"]["thinkingConfig"],
            json!({"thinkingBudget":0})
        );
    }
    let mapping = EffortMapping {
        levels: [(Effort::None, EffortEncoding::Level(Effort::None))].into(),
        budget_range: None,
    };
    assert!(matches!(
        translate::translate_request_with_effort_mapping(
            WireProtocol::OpenAiChat,
            WireProtocol::GeminiGenerate,
            body,
            None,
            &caps(),
            &mapping
        ),
        Err(GatewayError::Capability { .. })
    ));
}

#[test]
fn foreign_item_ids_do_not_block_responses_tool_streams() {
    for source in [WireProtocol::OpenAiResponses, WireProtocol::CodexResponses] {
        let values = [
            json!({"type":"response.created","response":{"id":"r","model":"m"}}),
            json!({"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_native","call_id":"call","name":"inspect","arguments":"","status":"in_progress"}}),
            json!({"type":"response.function_call_arguments.delta","output_index":0,"delta":"{\"label\":\"first\"}"}),
            json!({"type":"response.function_call_arguments.done","output_index":0,"arguments":"{\"label\":\"first\"}"}),
            json!({"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","id":"fc_native","call_id":"call","name":"inspect","arguments":"{\"label\":\"first\"}","status":"completed"}}),
            json!({"type":"response.completed","response":{"status":"completed"}}),
        ];
        let mut decoder = StreamDecoder::new(source, StreamTransport::WebSocket);
        let mut events = Vec::new();
        for value in values {
            events.extend(decoder.push(value.to_string().as_bytes()));
        }
        events.extend(decoder.finish());
        assert!(events.iter().any(
            |event| matches!(event, StreamEvent::ContentBlockId { id, .. } if id == "fc_native")
        ));
        for target in [WireProtocol::AnthropicMessages, WireProtocol::OpenAiChat] {
            let mut encoder = StreamEncoder::new(target, StreamTransport::Sse);
            let mut decoder = StreamDecoder::new(target, StreamTransport::Sse);
            let mut assembler = ResponseAssembler::default();
            for event in &events {
                for frame in encoder.encode(event).unwrap() {
                    for event in decoder.push(&frame) {
                        assembler.push(&event).unwrap();
                    }
                }
            }
            for event in decoder.finish() {
                assembler.push(&event).unwrap();
            }
            let response = assembler.finish().unwrap();
            assert_eq!(response.stop, StopReason::ToolUse);
            assert_eq!(
                response.content,
                vec![ContentPart::ToolCall {
                    id: "call".into(),
                    name: "inspect".into(),
                    arguments: RawJson::from_string("{\"label\":\"first\"}".into()).unwrap()
                }]
            );
        }
    }
}

#[test]
fn anthropic_aggregate_usage_stays_independent_of_ttl_breakdown() {
    for (total, breakdown) in [
        (json!(10), json!({})),
        (json!(0), json!({})),
        (json!(10), json!({"ephemeral_5m_input_tokens":3})),
        (
            json!(10),
            json!({"ephemeral_5m_input_tokens":3,"ephemeral_1h_input_tokens":7}),
        ),
        (
            json!(11),
            json!({"ephemeral_5m_input_tokens":3,"ephemeral_1h_input_tokens":7}),
        ),
    ] {
        let value = json!({"id":"r","model":"m","type":"message","role":"assistant","content":[],"stop_reason":"end_turn","usage":{"input_tokens":20,"output_tokens":2,"cache_creation_input_tokens":total,"cache_creation":breakdown}});
        let response = parse_response(
            WireProtocol::AnthropicMessages,
            value.to_string().as_bytes(),
        )
        .unwrap();
        assert_eq!(
            response.usage.cache_write,
            Count::Reported(total.as_u64().unwrap())
        );
        let emitted: Value = serde_json::from_slice(
            &emit_response(WireProtocol::AnthropicMessages, &response).unwrap(),
        )
        .unwrap();
        assert_eq!(emitted["usage"]["cache_creation_input_tokens"], total);
        for key in ["ephemeral_5m_input_tokens", "ephemeral_1h_input_tokens"] {
            assert_eq!(
                emitted["usage"]["cache_creation"].get(key),
                breakdown.get(key)
            );
        }
        for target in [
            WireProtocol::OpenAiChat,
            WireProtocol::OpenAiResponses,
            WireProtocol::GeminiGenerate,
        ] {
            assert!(matches!(
                emit_response(target, &response),
                Err(GatewayError::Capability { .. })
            ));
        }
    }
    let mut legacy = serde_json::to_value(UsageReport::default()).unwrap();
    legacy.as_object_mut().unwrap().remove("cache_write");
    assert_eq!(
        serde_json::from_value::<UsageReport>(legacy)
            .unwrap()
            .cache_write,
        Count::Unknown
    );
}
