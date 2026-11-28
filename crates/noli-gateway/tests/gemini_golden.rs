#![allow(clippy::unwrap_used, clippy::expect_used)]
use bytes::Bytes;
use noli_gateway::canonical::{ContentPart, Count, Effort, WireProtocol};
use noli_gateway::protocol::{emit_response, parse_request, parse_response};
use noli_gateway::provider::gemini::generate;
use noli_gateway::translate::{translate_request, translate_request_with_effort_mapping};
use serde_json::{Value, json};

#[test]
fn gemini_openai_anthropic_tool_turn_roundtrips() {
    let gemini = WireProtocol::GeminiGenerate;
    let fixture = Bytes::from_static(include_bytes!("fixtures/gemini/tool_turn.json"));
    let caps = generate::capabilities("gemini-2.5-flash").unwrap();
    let original = parse_request(gemini, &fixture, Some("gemini-2.5-flash")).unwrap();
    for other in [
        WireProtocol::OpenAiChat,
        WireProtocol::OpenAiResponses,
        WireProtocol::AnthropicMessages,
    ] {
        let encoded = translate_request(
            gemini,
            other,
            fixture.clone(),
            Some("gemini-2.5-flash"),
            &caps,
        )
        .unwrap();
        let roundtrip = translate_request(other, gemini, encoded, None, &caps).unwrap();
        let decoded = parse_request(gemini, &roundtrip, Some("gemini-2.5-flash")).unwrap();
        let ordered = |messages: &[noli_gateway::canonical::Message]| {
            messages
                .iter()
                .flat_map(|m| m.content.iter().map(move |c| (m.role, c.clone())))
                .collect::<Vec<_>>()
        };
        assert_eq!(ordered(&decoded.messages), ordered(&original.messages));
        assert_eq!(decoded.tools, original.tools);
        assert_eq!(decoded.output.max_tokens, Some(256));
    }
}
#[test]
fn gemini_response_keeps_tool_identity_order_and_reported_usage() {
    let response = parse_response(
        WireProtocol::GeminiGenerate,
        include_bytes!("fixtures/gemini/tool_response.json"),
    )
    .unwrap();
    assert!(matches!(response.content[0], ContentPart::Text { .. }));
    assert!(matches!(&response.content[1], ContentPart::ToolCall { id, .. } if id == "weather-1"));
    for protocol in [
        WireProtocol::OpenAiChat,
        WireProtocol::OpenAiResponses,
        WireProtocol::AnthropicMessages,
    ] {
        let mut expected = response.clone();
        // Anthropic has no reported reasoning-usage slot; refusing it is lossless.
        if protocol == WireProtocol::AnthropicMessages {
            expected.usage.reasoning = Count::Unknown;
        }
        let wire = emit_response(protocol, &expected).unwrap();
        let parsed = parse_response(protocol, &wire).unwrap();
        assert_eq!(parsed.content, expected.content);
        assert_eq!(parsed.usage.input, expected.usage.input);
        assert_eq!(parsed.usage.output, expected.usage.output);
    }
}
#[test]
fn effort_is_explicitly_mapped_by_model_and_never_clamped() {
    let source = WireProtocol::OpenAiChat;
    for (model, expected) in [
        ("gemini-2.5-flash", json!({"thinkingBudget":8192})),
        ("gemini-3-flash-preview", json!({"thinkingLevel":"MEDIUM"})),
        ("gemini-3.1-pro-preview", json!({"thinkingLevel":"MEDIUM"})),
    ] {
        let caps = generate::capabilities(model).unwrap();
        let mapping = generate::effort_mapping(model).unwrap();
        let request = Bytes::from(json!({"model":model,"messages":[{"role":"user","content":"hello"}],"reasoning_effort":"medium"}).to_string());
        assert!(
            translate_request(
                source,
                WireProtocol::GeminiGenerate,
                request.clone(),
                None,
                &caps
            )
            .is_err()
        );
        let wire = translate_request_with_effort_mapping(
            source,
            WireProtocol::GeminiGenerate,
            request,
            None,
            &caps,
            &mapping,
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&wire).unwrap();
        assert_eq!(value["generationConfig"]["thinkingConfig"], expected);
    }
    let mapping = generate::effort_mapping("gemini-3-pro-preview").unwrap();
    assert!(!mapping.levels.contains_key(&Effort::Medium));
}

#[test]
fn gemini31_pro_medium_is_supported() {
    use noli_gateway::canonical::ReasoningConfig;
    use noli_gateway::translate::effort::EffortEncoding;
    // Google's model table lists 3.1 Pro low/medium/high, unlike 3 Pro low/high:
    // https://ai.google.dev/gemini-api/docs/thinking#thinking-levels
    let mapping = generate::effort_mapping("gemini-3.1-pro-preview").unwrap();
    assert_eq!(
        mapping.levels.get(&Effort::Medium),
        Some(&EffortEncoding::Level(Effort::Medium))
    );
    assert!(
        generate::capabilities("gemini-3.1-pro-preview")
            .unwrap()
            .efforts
            .contains(&Effort::Medium)
    );
    let request = ReasoningConfig {
        effort: Some(Effort::Medium),
        ..Default::default()
    };
    assert!(
        generate::effort_mapping("gemini-3-pro-preview")
            .unwrap()
            .map("gemini-3-pro-preview", &request)
            .is_err()
    );
}
