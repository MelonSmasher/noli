#![allow(clippy::unwrap_used, clippy::expect_used)]
use noli_gateway::canonical::*;
use noli_gateway::protocol::*;
use proptest::prelude::*;
use serde_json::json;
const PROTOCOLS: [WireProtocol; 4] = [
    WireProtocol::OpenAiChat,
    WireProtocol::OpenAiResponses,
    WireProtocol::AnthropicMessages,
    WireProtocol::GeminiGenerate,
];
fn events() -> Vec<StreamEvent> {
    vec![
        StreamEvent::Start {
            response_id: Some("response-fixture".into()),
            model: "fixture".into(),
        },
        StreamEvent::TextDelta {
            index: 0,
            text: "héllo ".into(),
        },
        StreamEvent::TextDelta {
            index: 0,
            text: "🌍".into(),
        },
        StreamEvent::ToolCallStart {
            index: 2,
            id: "a".into(),
            name: "inspect".into(),
        },
        StreamEvent::ToolCallStart {
            index: 3,
            id: "b".into(),
            name: "inspect".into(),
        },
        StreamEvent::ToolCallArgsDelta {
            index: 2,
            json_fragment: "{\"label\":".into(),
        },
        StreamEvent::ToolCallArgsDelta {
            index: 3,
            json_fragment: "{\"label\":\"second\"}".into(),
        },
        StreamEvent::ToolCallArgsDelta {
            index: 2,
            json_fragment: "\"first\"}".into(),
        },
        StreamEvent::ToolCallEnd { index: 2 },
        StreamEvent::ToolCallEnd { index: 3 },
        StreamEvent::Usage(UsageReport {
            input: Count::Reported(17),
            output: Count::Reported(12),
            cache_read: Count::Reported(3),
            ..Default::default()
        }),
        StreamEvent::Stop(StopReason::ToolUse),
    ]
}
fn assemble(events: &[StreamEvent]) -> CanonicalResponse {
    let mut a = ResponseAssembler::default();
    for e in events {
        a.push(e).unwrap();
    }
    a.finish().unwrap()
}
fn expected_for(protocol: WireProtocol, indices: [u32; 3]) -> CanonicalResponse {
    let expected = assemble(&events());
    if protocol != WireProtocol::OpenAiResponses {
        return expected;
    }
    let mut value: serde_json::Value =
        serde_json::from_slice(&emit_response(protocol, &expected).unwrap()).unwrap();
    for (item, index) in value["output"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .zip(indices)
    {
        item["id"] = json!(format!("item_{index}"));
        item["status"] = json!("completed");
    }
    parse_response(protocol, value.to_string().as_bytes()).unwrap()
}
fn stream(protocol: WireProtocol, transport: StreamTransport) -> Vec<u8> {
    let mut encoder = StreamEncoder::new(protocol, transport);
    let mut bytes = Vec::new();
    for e in events() {
        for frame in encoder.encode(&e).unwrap() {
            bytes.extend_from_slice(&frame);
        }
    }
    bytes
}
fn decode(
    protocol: WireProtocol,
    transport: StreamTransport,
    bytes: &[u8],
    chunk: usize,
) -> Vec<StreamEvent> {
    let mut decoder = StreamDecoder::new(protocol, transport);
    let mut output = Vec::new();
    for part in bytes.chunks(chunk) {
        output.extend(decoder.push(part));
    }
    output.extend(decoder.finish());
    output.extend(decoder.finish());
    output
}

#[test]
fn responses_steered_incomplete_is_clean_but_other_reasons_keep_their_semantics() {
    for protocol in [WireProtocol::OpenAiResponses, WireProtocol::CodexResponses] {
        for (reason, status, expected) in [
            ("steered", "incomplete", Some(StopReason::EndTurn)),
            ("max_output_tokens", "incomplete", Some(StopReason::MaxTokens)),
            ("content_filter", "incomplete", Some(StopReason::ContentFilter)),
            ("context_length_exceeded", "incomplete", None),
            ("unknown", "incomplete", None),
            ("steered", "completed", None),
        ] {
            let mut decoder = StreamDecoder::new(protocol, StreamTransport::WebSocket);
            decoder.push(json!({"type":"response.created","response":{"id":"one","model":"fixture","status":"in_progress","output":[]}}).to_string().as_bytes());
            let events = decoder.push(json!({"type":"response.incomplete","response":{"id":"one","model":"fixture","status":status,"incomplete_details":{"reason":reason},"output":[]}}).to_string().as_bytes());
            if let Some(stop) = expected { assert_eq!(events, vec![StreamEvent::Stop(stop)]); }
            else { assert!(matches!(events.as_slice(), [StreamEvent::Error(_)])); }
            assert!(decoder.finish().is_empty());
        }
    }
}
#[test]
fn split_utf8_json_parallel_tools_and_terminal_usage_match_nonstream() {
    let expected = expected_for(WireProtocol::OpenAiResponses, [0, 2, 3]);
    for protocol in PROTOCOLS {
        for chunk in [1, 2, 3, 7, 63, 4096] {
            let bytes = stream(protocol, StreamTransport::Sse);
            let decoded = decode(protocol, StreamTransport::Sse, &bytes, chunk);
            assert_eq!(
                decoded.iter().filter(|e| e.is_terminal()).count(),
                1,
                "{protocol:?} {decoded:?}"
            );
            let result = assemble(&decoded);
            assert_eq!(
                result,
                expected_for(protocol, [0, 2, 3]),
                "{protocol:?} chunk {chunk}"
            );
            let nonstream = emit_response(protocol, &result).unwrap();
            assert_eq!(
                parse_response(protocol, &nonstream).unwrap(),
                result,
                "{protocol:?} nonstream"
            );
        }
    }
    for chunk in [1, 7, 4096] {
        assert_eq!(
            assemble(&decode(
                WireProtocol::OpenAiResponses,
                StreamTransport::WebSocket,
                &stream(WireProtocol::OpenAiResponses, StreamTransport::WebSocket),
                chunk
            )),
            expected
        );
    }
}
#[test]
fn each_pair_stream_reassembles_once() {
    let expected = assemble(&events());
    for source in PROTOCOLS {
        let decoded = decode(
            source,
            StreamTransport::Sse,
            &stream(source, StreamTransport::Sse),
            3,
        );
        for target in PROTOCOLS {
            let mut encoder = StreamEncoder::new(target, StreamTransport::Sse);
            let mut bytes = Vec::new();
            for e in &decoded {
                let encoded = encoder.encode(e);
                if source == WireProtocol::OpenAiResponses
                    && target != source
                    && matches!(e, StreamEvent::ContentBlock { .. })
                {
                    assert!(matches!(encoded, Err(GatewayError::Capability { .. })));
                    break;
                }
                for frame in encoded.unwrap() {
                    bytes.extend_from_slice(&frame);
                }
            }
            if source == WireProtocol::OpenAiResponses && target != source {
                continue;
            }
            let result = assemble(&decode(target, StreamTransport::Sse, &bytes, 2));
            assert_eq!(
                result,
                if target == WireProtocol::OpenAiResponses {
                    // Gemini assigns ordered contiguous block indices rather
                    // than Chat's reserved reasoning/text slots.
                    expected_for(
                        target,
                        if source == WireProtocol::GeminiGenerate {
                            [0, 1, 2]
                        } else {
                            [0, 2, 3]
                        },
                    )
                } else {
                    expected.clone()
                },
                "{source:?}->{target:?}"
            );
        }
    }
}
#[test]
fn terminal_chat_usage_after_finish_reason_is_not_lost() {
    let data=b"data: {\"id\":\"r\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\r\n\r\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":2}}\r\n\r\ndata: [DONE]\r\n\r\n";
    let result = assemble(&decode(
        WireProtocol::OpenAiChat,
        StreamTransport::Sse,
        data,
        1,
    ));
    assert_eq!(result.usage.input, Count::Reported(9));
    assert_eq!(result.usage.output, Count::Reported(2));
    assert_eq!(result.usage.cache_read, Count::Unknown);
}
#[test]
fn keepalive_is_contentless_and_terminal_is_sticky() {
    let mut decoder = StreamDecoder::new(WireProtocol::AnthropicMessages, StreamTransport::Sse);
    assert_eq!(
        decoder.push(b": keepalive\n\n"),
        vec![StreamEvent::Keepalive]
    );
    assert!(decoder.push(b"event: ping\ndata: {\"type\":\"ping\"}\n\n").is_empty());
    assert!(decoder.push(b"data: {\"type\":\"ping\"}\n\n").is_empty());
    assert!(matches!(
        decoder.finish().as_slice(),
        [StreamEvent::Error(_)]
    ));
    assert!(decoder.push(b"bad").is_empty());
    assert!(decoder.finish().is_empty());
}
#[test]
fn authoritative_content_replaces_delta_and_preserves_raw_serde() {
    let content=ContentPart::ProviderNative{protocol:WireProtocol::GeminiGenerate,raw:RawJson::from_string("{ \"functionCall\" : {\"name\":\"f\",\"args\":{\"n\":1e0}}, \"thoughtSignature\":\"opaque\" }".into()).unwrap()};
    let event = StreamEvent::ContentBlock {
        index: 4,
        content: content.clone(),
    };
    let bytes = serde_json::to_vec(&event).unwrap();
    let decoded: StreamEvent = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(event, decoded);
    let mut a = ResponseAssembler::default();
    a.push(&StreamEvent::ReasoningDelta {
        index: 4,
        text: "old".into(),
    })
    .unwrap();
    a.push(&event).unwrap();
    a.push(&StreamEvent::Stop(StopReason::ToolUse)).unwrap();
    assert_eq!(a.finish().unwrap().content, vec![content]);
    let mut encoder = StreamEncoder::new(WireProtocol::OpenAiChat, StreamTransport::Sse);
    assert!(matches!(
        encoder.encode(&event),
        Err(GatewayError::Capability { .. })
    ));
}
#[test]
fn signed_and_encrypted_native_streams_keep_replay() {
    let gemini = json!({"responseId":"r","modelVersion":"m","candidates":[{"content":{"parts":[{"functionCall":{"name":"f","args":{}},"thoughtSignature":"sig"}]},"finishReason":"STOP"}]});
    let events = decode(
        WireProtocol::GeminiGenerate,
        StreamTransport::Sse,
        format!("data: {gemini}\n\n").as_bytes(),
        1,
    );
    let result = assemble(&events);
    assert!(
        matches!(&result.content[0],ContentPart::ProviderNative{raw,..}if raw.get().contains("sig"))
    );
    let mut encoder = StreamEncoder::new(WireProtocol::GeminiGenerate, StreamTransport::Sse);
    let mut bytes = Vec::new();
    for e in events {
        for frame in encoder.encode(&e).unwrap() {
            bytes.extend_from_slice(&frame);
        }
    }
    assert_eq!(
        assemble(&decode(
            WireProtocol::GeminiGenerate,
            StreamTransport::Sse,
            &bytes,
            1
        )),
        result
    );
    let input = [
        json!({"type":"response.created","response":{"id":"r","model":"m"}}),
        json!({"type":"response.reasoning_summary_text.delta","output_index":0,"delta":"think"}),
        json!({"type":"response.output_item.done","output_index":0,"item":{"type":"reasoning","summary":[{"type":"summary_text","text":"think"}],"encrypted_content":"opaque"}}),
        json!({"type":"response.completed","response":{"usage":{"input_tokens":3,"output_tokens":2}}}),
    ];
    let bytes = input
        .iter()
        .map(|v| format!("data: {v}\n\n"))
        .collect::<String>();
    let result = assemble(&decode(
        WireProtocol::OpenAiResponses,
        StreamTransport::Sse,
        bytes.as_bytes(),
        1,
    ));
    assert!(
        matches!(&result.content[0],ContentPart::Reasoning{text:Some(text),encrypted:Some(e),..}if text=="think"&&e.data=="opaque")
    );
}
proptest! {
    #[test]
    fn truncated_garbled_streams_always_terminate_once(data in prop::collection::vec(any::<u8>(),0..4096),chunk in 1usize..80,protocol in 0usize..4){
        let output=decode(PROTOCOLS[protocol],StreamTransport::Sse,&data,chunk);prop_assert_eq!(output.iter().filter(|e|e.is_terminal()).count(),1);
    }
    #[test]
    fn every_truncation_has_one_terminal(cut in 0usize..6000,protocol in 0usize..4){
        let bytes=stream(PROTOCOLS[protocol],StreamTransport::Sse);let end=cut.min(bytes.len());let output=decode(PROTOCOLS[protocol],StreamTransport::Sse,&bytes[..end],1);prop_assert_eq!(output.iter().filter(|e|e.is_terminal()).count(),1);
    }
}

#[test]
fn real_sdk_scripted_streams_assemble_both_turns_and_keep_native_replay() {
    for (protocol, encoded) in [
        (
            WireProtocol::OpenAiChat,
            include_str!("fixtures/omp/openai-completions/tool-cycle.json"),
        ),
        (
            WireProtocol::OpenAiResponses,
            include_str!("fixtures/omp/openai-responses/tool-cycle.json"),
        ),
        (
            WireProtocol::AnthropicMessages,
            include_str!("fixtures/omp/anthropic-messages/tool-cycle.json"),
        ),
        (
            WireProtocol::GeminiGenerate,
            include_str!("fixtures/omp/google-generative-ai/tool-cycle.json"),
        ),
    ] {
        let fixture: serde_json::Value = serde_json::from_str(encoded).unwrap();
        for turn in ["first", "second"] {
            let mut bytes = String::new();
            for event in fixture["scriptedResponses"][turn].as_array().unwrap() {
                if protocol == WireProtocol::AnthropicMessages {
                    bytes.push_str(&format!("event: {}\n", event["type"].as_str().unwrap()));
                }
                bytes.push_str(&format!("data: {event}\n\n"));
            }
            if protocol == WireProtocol::OpenAiChat {
                bytes.push_str("data: [DONE]\n\n");
            }
            let decoded = decode(protocol, StreamTransport::Sse, bytes.as_bytes(), 1);
            assert!(
                matches!(decoded.last(), Some(StreamEvent::Stop(_))),
                "{protocol:?} {turn} {decoded:?}"
            );
            let response = assemble(&decoded);
            assert!(!response.content.is_empty());
            assert_ne!(response.usage.input, Count::Unknown);
            assert_ne!(response.usage.output, Count::Unknown);
        }
    }
}

#[test]
fn provider_error_classifier_keeps_exactly_one_sanitized_terminal() {
    fn classify(value: &serde_json::Value) -> GatewayError {
        let (class, status) = match value["error"]["type"].as_str().unwrap() {
            "overloaded_error" => (ErrorClass::Overloaded, 529),
            "authentication_error" => (ErrorClass::AuthExpired, 401),
            "rate_limit_error" => (ErrorClass::RateLimited, 429),
            _ => (ErrorClass::ContextTooLong, 400),
        };
        GatewayError::Upstream { class,
        status,
        retry_after_ms: None, diagnostic: None }
    }
    for kind in [
        "overloaded_error",
        "authentication_error",
        "rate_limit_error",
        "invalid_request_error",
    ] {
        let value =
            json!({"type":"error","error":{"type":kind,"message":"private provider detail"}});
        let wire = format!("event: error\ndata: {value}\n\n");
        let mut decoder = StreamDecoder::new(WireProtocol::AnthropicMessages, StreamTransport::Sse)
            .with_error_classifier(classify);
        let events: Vec<_> = wire
            .as_bytes()
            .chunks(1)
            .flat_map(|chunk| decoder.push(chunk))
            .collect();
        assert_eq!(events, vec![StreamEvent::Error(classify(&value))]);
        assert!(!format!("{events:?}").contains("private provider detail"));
        assert!(decoder.push(wire.as_bytes()).is_empty());
        assert!(decoder.finish().is_empty());
    }
}

#[test]
fn provider_noncontent_filter_keeps_default_strictness_and_terminal_validation() {
    fn ignore(value: &serde_json::Value) -> bool {
        value["type"] == "provider.metadata"
    }
    let metadata = json!({"type":"provider.metadata","label":"héllo"});
    let created = json!({"type":"response.created","response":{"id":"r","model":"fixture"}});
    let completed =
        json!({"type":"response.completed","response":{"status":"completed","output":[]}});
    for protocol in [WireProtocol::OpenAiResponses, WireProtocol::CodexResponses] {
        for transport in [StreamTransport::Sse, StreamTransport::WebSocket] {
            let frame = |value: &serde_json::Value| match transport {
                StreamTransport::Sse => format!("data: {value}\r\n\r\n"),
                StreamTransport::WebSocket => value.to_string(),
            };
            let mut strict = StreamDecoder::new(protocol, transport);
            assert!(matches!(
                strict.push(frame(&metadata).as_bytes()).as_slice(),
                [StreamEvent::Error(GatewayError::Capability { .. })]
            ));
            let mut decoder =
                StreamDecoder::new(protocol, transport).with_ignored_response_events(ignore);
            let mut events = Vec::new();
            for value in [&metadata, &created, &metadata, &completed, &metadata] {
                for byte in frame(value).as_bytes().chunks(1) {
                    events.extend(decoder.push(byte));
                }
            }
            events.extend(decoder.finish());
            assert!(matches!(
                events.as_slice(),
                [
                    StreamEvent::Start { .. },
                    StreamEvent::Stop(StopReason::EndTurn)
                ]
            ));
            for invalid in [
                json!({"type":"provider.metadata","error":{"type":"invalid_request_error"}}),
                json!({"type":"response.failed","response":{"error":{"code":"failure"}}}),
                json!({"type":"response.output_text.delta","delta":1}),
                json!({"type":"provider.unknown_content","delta":"not metadata"}),
            ] {
                let mut decoder =
                    StreamDecoder::new(protocol, transport).with_ignored_response_events(|_| true);
                // Only an unknown type may invoke the provider callback.
                if invalid["type"] == "provider.unknown_content" {
                    decoder = StreamDecoder::new(protocol, transport)
                        .with_ignored_response_events(ignore);
                }
                assert!(matches!(
                    decoder.push(frame(&invalid).as_bytes()).as_slice(),
                    [StreamEvent::Error(_)]
                ));
                assert!(decoder.finish().is_empty());
            }
            let mut truncated =
                StreamDecoder::new(protocol, transport).with_ignored_response_events(ignore);
            assert!(truncated.push(frame(&metadata).as_bytes()).is_empty());
            assert_eq!(
                truncated.finish(),
                vec![StreamEvent::Error(GatewayError::Interrupted)]
            );
        }
    }
}

#[test]
fn anthropic_usage_round_trip_preserves_native_omissions_and_projected_reasoning() {
    let protocol = WireProtocol::AnthropicMessages;
    for reasoning in [None, Some(7)] {
        let mut usage = json!({"input_tokens":14,"output_tokens":9,"cache_read_input_tokens":4,"cache_creation_input_tokens":2});
        if let Some(reasoning) = reasoning {
            usage["thinking_tokens"] = json!(reasoning);
        }
        let body = json!({"id":"message-fixture","type":"message","role":"assistant","model":"model","content":[{"type":"text","text":"hello"}],"stop_reason":"end_turn","usage":usage});
        let decoded = parse_response(protocol, body.to_string().as_bytes()).unwrap();
        assert_eq!(
            decoded.usage.reasoning,
            reasoning.map_or(Count::Unknown, Count::Reported)
        );
        let encoded = emit_response(protocol, &decoded).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(value["usage"], usage);
        assert_eq!(parse_response(protocol, &encoded).unwrap(), decoded);
        let accounting = noli_gateway::pricing::normalize::account(
            noli_gateway::provider::ProviderFamily::Cursor,
            protocol,
            Some(&value["usage"]),
            &Default::default(),
        );
        assert_eq!(accounting.reasoning.value(), reasoning);
    }
}

#[test]
fn filtered_messages_encode_refusal_for_pinned_omp_stop_mapping() {
    // @oh-my-pi/pi-ai 18.8.2 providers/anthropic.ts mapStopReason: refusal
    // and sensitive map to error; unknown strings (including content_filter)
    // otherwise degrade to stop. Mirror that client boundary intentionally.
    fn omp_stop(reason: &str) -> &str {
        match reason {
            "refusal" | "sensitive" => "error",
            "max_tokens" | "model_context_window_exceeded" => "length",
            "tool_use" => "toolUse",
            _ => "stop",
        }
    }
    assert_eq!(omp_stop("content_filter"), "stop");
    let response = CanonicalResponse {
        response_id: Some("filtered".into()),
        model: "model".into(),
        content: Vec::new(),
        usage: UsageReport::default(),
        stop: StopReason::ContentFilter,
        native_metadata: None,
    };
    let bytes = emit_response(WireProtocol::AnthropicMessages, &response).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["stop_reason"], "refusal");
    assert_eq!(omp_stop(value["stop_reason"].as_str().unwrap()), "error");
    assert_eq!(response.stop, StopReason::ContentFilter);
    let mut encoder = StreamEncoder::new(WireProtocol::AnthropicMessages, StreamTransport::Sse);
    encoder
        .encode(&StreamEvent::Start {
            response_id: Some("filtered".into()),
            model: "model".into(),
        })
        .unwrap();
    let encoded = encoder
        .encode(&StreamEvent::Stop(StopReason::ContentFilter))
        .unwrap();
    let mut checked = false;
    for frame in encoded {
        for line in std::str::from_utf8(&frame).unwrap().lines() {
            if let Some(data) = line.strip_prefix("data: ") {
                let value: serde_json::Value = serde_json::from_str(data).unwrap();
                if value["type"] == "message_delta" {
                    let stop = value["delta"]["stop_reason"].as_str().unwrap();
                    assert_eq!(stop, "refusal");
                    assert_eq!(omp_stop(stop), "error");
                    checked = true;
                }
            }
        }
    }
    assert!(checked);
}

#[test]
fn native_raw_frames_synchronize_errors_without_renumbering_heartbeats() {
    for protocol in [WireProtocol::OpenAiResponses, WireProtocol::CodexResponses] {
        for transport in [StreamTransport::Sse, StreamTransport::WebSocket] {
            let mut encoder = StreamEncoder::new(protocol, transport);
            let native = json!({"type":"response.created","sequence_number":8,"response":{"id":"native-response","model":"fixture","status":"in_progress","output":[]}});
            let bytes = if transport == StreamTransport::WebSocket {
                format!(" {native}\n")
            } else {
                format!("event: response.created\r\ndata: {native}\r\n\r\n")
            };
            encoder.observe_raw(bytes.as_bytes()).unwrap();
            for _ in 0..3 {
                let heartbeat = encoder.encode(&StreamEvent::Keepalive).unwrap();
                if transport == StreamTransport::WebSocket {
                    let value: serde_json::Value = serde_json::from_slice(&heartbeat[0]).unwrap();
                    assert_eq!(value, json!({"type":"ping"}));
                } else {
                    assert_eq!(heartbeat[0], &b": keepalive\n\n"[..]);
                }
            }
            let frames = encoder.encode(&StreamEvent::Error(GatewayError::Interrupted)).unwrap();
            let value: serde_json::Value = if transport == StreamTransport::WebSocket {
                serde_json::from_slice(&frames[0]).unwrap()
            } else {
                let text = std::str::from_utf8(&frames[0]).unwrap();
                serde_json::from_str(text.lines().find_map(|line| line.strip_prefix("data: ")).unwrap()).unwrap()
            };
            assert_eq!(value["sequence_number"], 9);
            assert_eq!(value["type"], "error");
            assert!(encoder.observe_raw(bytes.as_bytes()).is_err());
            assert!(encoder.encode(&StreamEvent::Keepalive).is_err());
        }
    }
}

#[test]
fn passthrough_rejects_native_regression_identity_change_and_post_terminal_frames() {
    for invalid in [
        json!({"type":"response.output_text.delta","sequence_number":7,"output_index":0,"delta":"replayed"}),
        json!({"type":"response.in_progress","sequence_number":9,"response":{"id":"different"}}),
        json!({"type":"response.in_progress","sequence_number":-1,"response":{"id":"native"}}),
    ] {
        let mut encoder = StreamEncoder::new(WireProtocol::CodexResponses, StreamTransport::WebSocket);
        encoder.observe_raw(br#"{"type":"response.created","sequence_number":8,"response":{"id":"native"}}"#).unwrap();
        // Native sidebands may repeat their sequence, as the certified SDK permits.
        encoder.observe_raw(br#"{"type":"keepalive","sequence_number":8}"#).unwrap();
        assert!(encoder.observe_raw(invalid.to_string().as_bytes()).is_err());
    }
    let mut encoder = StreamEncoder::new(WireProtocol::CodexResponses, StreamTransport::WebSocket);
    encoder.observe_raw(br#"{"type":"response.completed","sequence_number":9,"response":{"id":"native"}}"#).unwrap();
    assert!(encoder.observe_raw(br#"{"type":"ping"}"#).is_err());
    assert!(encoder.encode(&StreamEvent::Stop(StopReason::EndTurn)).is_err());
}

#[test]
fn native_envelope_observation_accepts_escaped_strings_without_rewriting_bytes() {
    let mut encoder = StreamEncoder::new(WireProtocol::CodexResponses, StreamTransport::WebSocket);
    let created = br#"{"type":"response.\u0063reated","sequence_number":2,"response":{"id":"native\u002dresponse"}}"#;
    let completed = br#"{"type":"response.completed","sequence_number":3,"response":{"id":"native-response"}}"#;
    encoder.observe_raw(created).unwrap();
    encoder.observe_raw(completed).unwrap();
    assert!(encoder.encode(&StreamEvent::Keepalive).is_err());
}

#[test]
fn canonical_native_progress_reasoning_and_tools_use_one_sequence_cursor() {
    for protocol in [WireProtocol::OpenAiResponses, WireProtocol::CodexResponses] {
        let mut encoder = StreamEncoder::new(protocol, StreamTransport::WebSocket);
        let mut source = events();
        source.insert(2, StreamEvent::NativeProgress {
            protocol: WireProtocol::CodexResponses,
            raw: RawJson::from_value(&json!({"type":"response.image_generation_call.generating","sequence_number":81,"output_index":4,"item_id":"native-image","metadata":{"untouched":"yes"}})).unwrap(),
        });
        source.insert(3, StreamEvent::ReasoningDelta { index: 1, text: "Inspect carefully".into() });
        let mut frames = Vec::new();
        for event in source {
            frames.extend(encoder.encode(&event).unwrap());
        }
        let values: Vec<serde_json::Value> = frames.iter().map(|frame| serde_json::from_slice(frame).unwrap()).collect();
        for (sequence, value) in values.iter().enumerate() {
            assert_eq!(value["sequence_number"], sequence);
        }
        let native = values.iter().find(|value| value["type"] == "response.image_generation_call.generating").unwrap();
        assert_eq!(native["item_id"], "native-image");
        assert_eq!(native["metadata"], json!({"untouched":"yes"}));
        assert_eq!(values.last().unwrap()["response"]["id"], "response-fixture");
        assert_eq!(values.iter().filter(|value| value["type"] == "response.completed").count(), 1);
    }
}

#[test]
fn anthropic_tool_caller_metadata_survives_without_inventing_client_execution() {
    // A call with no arguments streams one empty JSON fragment; its block keeps
    // the initial `{}` input (Claude Code 2.1.330 `wait` calls, Nov 2026).
    let arguments = [("{\"path\":\"src\"}", json!({"path":"src"})), ("", json!({}))];
    let callers = [None, Some(json!({"type":"direct"})), Some(json!({"type":"code_execution_20250825","tool_id":"server-tool"})), Some(json!({"type":"direct","extra":"unknown"}))];
    for ((fragment, input), caller) in arguments.iter().flat_map(|argument| callers.iter().map(move |caller| (argument, caller))) {
        let mut block = json!({"type":"tool_use","id":"call","name":"inspect","input":{}});
        if let Some(caller) = caller { block["caller"] = caller.clone(); }
        let values = [
            json!({"type":"message_start","message":{"id":"direct-fixture","model":"fixture","usage":{}}}),
            json!({"type":"content_block_start","index":0,"content_block":block}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":fragment}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{}}),
            json!({"type":"message_stop"}),
        ];
        let wire: String = values.iter().map(|value| format!("event: {}\ndata: {value}\n\n", value["type"].as_str().unwrap())).collect();
        let decoded = decode(WireProtocol::AnthropicMessages, StreamTransport::Sse, wire.as_bytes(), 1);
        let result = assemble(&decoded);
        assert_eq!(result.stop, StopReason::ToolUse);
        if let Some(caller) = caller {
            let ContentPart::ProviderNative { protocol, raw } = &result.content[0] else { panic!("native caller lost"); };
            assert_eq!(*protocol, WireProtocol::AnthropicMessages);
            let value: serde_json::Value = raw.parse().unwrap();
            assert_eq!(&value["caller"], caller);
            assert_eq!(&value["input"], input);
            assert!(!decoded.iter().any(|event| matches!(event, StreamEvent::ToolCallStart { .. })));
        } else {
            assert!(matches!(&result.content[0], ContentPart::ToolCall { id, name, arguments } if id == "call" && name == "inspect"
                && arguments.parse::<serde_json::Value>().unwrap() == *input));
        }
    }
}

#[test]
fn responses_decoder_rejects_regressions_and_cross_response_frames_before_delivery() {
    for protocol in [WireProtocol::OpenAiResponses, WireProtocol::CodexResponses] {
        for transport in [StreamTransport::WebSocket, StreamTransport::Sse] {
            let frame = |value: serde_json::Value| if transport == StreamTransport::WebSocket { value.to_string() } else { format!("data: {value}\n\n") };
            for invalid in [
                json!({"type":"response.output_text.delta","sequence_number":1,"output_index":0,"delta":"replayed"}),
                json!({"type":"response.in_progress","sequence_number":3,"response":{"id":"different"}}),
            ] {
                let mut decoder = StreamDecoder::new(protocol, transport);
                let created = frame(json!({"type":"response.created","sequence_number":2,"response":{"id":"original","model":"fixture"}}));
                assert!(matches!(decoder.push(created.as_bytes()).as_slice(), [StreamEvent::Start { .. }]));
                assert!(matches!(decoder.push(frame(invalid).as_bytes()).as_slice(), [StreamEvent::Error(_)]));
                assert!(decoder.push(created.as_bytes()).is_empty());
                assert!(decoder.finish().is_empty());
            }
        }
    }
}

#[test]
fn codex_refusal_and_done_only_reasoning_complete_without_replay_or_duplication() {
    for transport in [StreamTransport::Sse, StreamTransport::WebSocket] {
        let mut decoder = StreamDecoder::new(WireProtocol::CodexResponses, transport);
        let mut output = Vec::new();
        for value in [
            json!({"type":"response.created","response":{"id":"fixture","model":"gpt-fixture"}}),
            json!({"type":"response.reasoning_summary_text.delta","output_index":0,"summary_index":0,"delta":"First"}),
            json!({"type":"response.reasoning_summary_text.done","output_index":0,"summary_index":0,"text":"First summary"}),
            json!({"type":"response.reasoning_summary_text.done","output_index":0,"summary_index":1,"text":"Second summary"}),
            json!({"type":"response.refusal.delta","output_index":1,"delta":"Cannot comply."}),
            json!({"type":"response.refusal.done","output_index":1,"refusal":"Cannot comply."}),
            json!({"type":"response.done","response":{"id":"fixture","usage":{"input_tokens":2,"output_tokens":3}}}),
        ] {
            let data = if transport == StreamTransport::Sse { format!("data: {value}\n\n") } else { value.to_string() };
            output.extend(decoder.push(data.as_bytes()));
        }
        output.extend(decoder.finish());
        let reasoning: String = output.iter().filter_map(|e| match e { StreamEvent::ReasoningDelta {text,..} => Some(text.as_str()), _=>None }).collect();
        let visible: String = output.iter().filter_map(|e| match e { StreamEvent::TextDelta {text,..} => Some(text.as_str()), _=>None }).collect();
        assert_eq!(reasoning,"First summarySecond summary");
        assert_eq!(visible,"Cannot comply.");
        assert_eq!(output.iter().filter(|e| e.is_terminal()).collect::<Vec<_>>(), vec![&StreamEvent::Stop(StopReason::EndTurn)]);
    }
}

#[test]
fn codex_reasoning_done_rejects_contradictory_snapshot() {
    let mut decoder = StreamDecoder::new(WireProtocol::CodexResponses, StreamTransport::WebSocket);
    decoder.push(br#"{"type":"response.reasoning_summary_text.delta","output_index":0,"summary_index":0,"delta":"Actual"}"#);
    let output = decoder.push(br#"{"type":"response.reasoning_summary_text.done","output_index":0,"summary_index":0,"text":"Different"}"#);
    assert!(matches!(output.as_slice(), [StreamEvent::Error(_)]));
}

#[test]
fn anthropic_sensitive_and_context_exhaustion_are_terminal_not_unknown_transport_errors() {
    for (reason, expected) in [("sensitive",StopReason::Refusal),("model_context_window_exceeded",StopReason::MaxTokens)] {
        let mut decoder = StreamDecoder::new(WireProtocol::AnthropicMessages,StreamTransport::Sse);
        let mut output=Vec::new();
        for value in [
            json!({"type":"message_start","message":{"id":"fixture","model":"claude-fixture","usage":{"input_tokens":2,"output_tokens":0}}}),
            json!({"type":"message_delta","delta":{"stop_reason":reason},"usage":{"output_tokens":0}}),
            json!({"type":"message_stop"}),
        ] { output.extend(decoder.push(format!("event: {}\ndata: {value}\n\n", value["type"].as_str().unwrap()).as_bytes())); }
        output.extend(decoder.finish());
        assert_eq!(output.iter().filter(|event|event.is_terminal()).collect::<Vec<_>>(),vec![&StreamEvent::Stop(expected)]);
    }
}

#[test]
fn reasoning_part_cardinality_is_bounded_without_rejecting_existing_part() {
    let mut decoder = StreamDecoder::new(WireProtocol::CodexResponses, StreamTransport::WebSocket);
    for index in 0..4096 {
        let event = json!({"type":"response.reasoning_summary_text.delta","output_index":0,"summary_index":index,"delta":""});
        assert!(matches!(decoder.push(event.to_string().as_bytes()).as_slice(), [StreamEvent::ReasoningDelta { .. }]));
    }
    let existing = json!({"type":"response.reasoning_summary_text.done","output_index":0,"summary_index":0,"text":"summary"});
    assert!(matches!(decoder.push(existing.to_string().as_bytes()).as_slice(), [StreamEvent::ReasoningDelta { text, .. }] if text == "summary"));
    let overflow = json!({"type":"response.reasoning_summary_text.delta","output_index":0,"summary_index":4096,"delta":""});
    assert!(matches!(decoder.push(overflow.to_string().as_bytes()).as_slice(), [StreamEvent::Error(_)]));
}

#[test]
fn local_timeout_phases_are_typed_and_render_native_terminal_errors_once() {
    for phase in [TimeoutPhase::Admission, TimeoutPhase::FirstEvent, TimeoutPhase::StreamIdle, TimeoutPhase::Delivery, TimeoutPhase::Total] {
        let error = GatewayError::Timeout { phase };
        assert_eq!(serde_json::from_value::<GatewayError>(serde_json::to_value(&error).unwrap()).unwrap(), error);
        for protocol in PROTOCOLS {
            let (status, body) = encode_error(protocol, &error);
            assert_eq!(status, 504);
            assert!(String::from_utf8(body.to_vec()).unwrap().contains("timed out"));
            let mut encoder = StreamEncoder::new(protocol, StreamTransport::Sse);
            let wire = encoder.encode(&StreamEvent::Error(error.clone())).unwrap();
            assert!(!wire.is_empty());
            let mut decoder = StreamDecoder::new(protocol, StreamTransport::Sse);
            let events: Vec<_> = wire.iter().flat_map(|frame| frame.chunks(1).flat_map(|byte| decoder.push(byte)).collect::<Vec<_>>()).collect();
            assert_eq!(events.iter().filter(|event| event.is_terminal()).count(), 1);
            assert!(decoder.finish().is_empty());
        }
    }
}

#[test]
fn large_split_tool_arguments_and_pings_do_not_invent_terminal_completion() {
    let argument = json!({"payload":"界".repeat(16 * 1024)}).to_string();
    let values = [
        json!({"type":"message_start","message":{"id":"split-tool","model":"fixture","usage":{}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"call","name":"inspect","input":{}}}),
        json!({"type":"ping"}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":argument}}),
    ];
    let wire: String = values.iter().map(|value| format!("event: {}\ndata: {value}\n\n", value["type"].as_str().unwrap())).collect();
    for width in [1, 17, 4096] {
        let mut decoder = StreamDecoder::new(WireProtocol::AnthropicMessages, StreamTransport::Sse);
        let events: Vec<_> = wire.as_bytes().chunks(width).flat_map(|chunk| decoder.push(chunk)).collect();
        assert!(!events.iter().any(StreamEvent::is_terminal));
        let args: String = events.iter().filter_map(|event| match event {
            StreamEvent::ToolCallArgsDelta { json_fragment, .. } => Some(json_fragment.as_str()),
            _ => None,
        }).collect();
        assert_eq!(args, argument);
        assert!(matches!(decoder.finish().as_slice(), [StreamEvent::Error(GatewayError::Interrupted)]));
        assert!(decoder.push(b"data: {\"type\":\"message_stop\"}\n\n").is_empty());
    }
}

/// A safeguard refusal can end the message inside the block it cuts off,
/// including a partial tool input. The decoder used to reject that stop as a
/// bare `upstream error 400` with no recorded cause.
#[test]
fn anthropic_refusal_inside_an_open_block_stops_as_a_refusal() {
    fn decode(frames: &[serde_json::Value]) -> Vec<StreamEvent> {
        let mut decoder = StreamDecoder::new(WireProtocol::AnthropicMessages, StreamTransport::Sse);
        let mut out = Vec::new();
        for frame in frames {
            out.extend(decoder.push(format!("event: {}\ndata: {frame}\n\n", frame["type"].as_str().unwrap()).as_bytes()));
        }
        out.extend(decoder.finish());
        out
    }
    let start = json!({"type":"message_start","message":{"id":"msg_refused","type":"message","role":"assistant","model":"fixture","content":[],"usage":{"input_tokens":2,"output_tokens":8}}});
    let thinking = json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}});
    let signed = [json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"fixture-signature"}}), json!({"type":"content_block_stop","index":0})];
    let tool = json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_fixture","name":"bash","input":{}}});
    let partial = json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"command\": \"ss"}});
    let refusal = json!({"type":"message_delta","delta":{"stop_reason":"refusal","stop_sequence":null,"stop_details":{"type":"refusal","category":"cyber","explanation":"fixture"}},"usage":{"output_tokens":20}});
    let stop = json!({"type":"message_stop"});
    for frames in [
        vec![start.clone(), thinking.clone(), refusal.clone(), stop.clone()],
        vec![start.clone(), thinking.clone(), signed[0].clone(), signed[1].clone(), tool, partial, refusal.clone(), stop.clone()],
    ] {
        let events = decode(&frames);
        assert!(!events.iter().any(|event| matches!(event, StreamEvent::Error(_))), "{events:?}");
        assert_eq!(events.last(), Some(&StreamEvent::Stop(StopReason::Refusal)));
    }
    // Any other stop still needs every block ended, and names what it rejected.
    let ended = json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":20}});
    let events = decode(&[start, thinking, ended, stop]);
    let [.., StreamEvent::Error(error @ GatewayError::Upstream { class: ErrorClass::InvalidRequest, status: 502, diagnostic: Some(diagnostic), .. })] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert_eq!((diagnostic.phase, diagnostic.event), (UpstreamPhase::Decode, Some(UpstreamEvent::InvalidFrame)));
    let (status, body) = encode_error(WireProtocol::AnthropicMessages, error);
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!((status, body["error"]["type"].as_str()), (502, Some("api_error")));
    assert!(body["error"]["message"].as_str().unwrap().contains("event=invalid_frame"), "{body}");
}
