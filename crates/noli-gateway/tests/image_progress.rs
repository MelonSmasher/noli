#![allow(clippy::unwrap_used)]
use noli_gateway::canonical::{StreamEvent, WireProtocol};
use noli_gateway::protocol::{ResponseAssembler, StreamDecoder, StreamEncoder, StreamTransport};
use serde_json::json;

#[test]
fn transient_image_progress_roundtrips_without_closing_output_item() {
    let item = json!({"id":"image-one","type":"image_generation_call","status":"completed","result":"aGVsbG8="});
    let complete = json!({"id":"resp","model":"gpt-5.4","status":"completed","output":[item.clone()],"usage":{"input_tokens":3,"output_tokens":4}});
    let wire = [
        json!({"type":"response.created","response":{"id":"resp","model":"gpt-5.4"}}),
        json!({"type":"response.output_item.added","output_index":0,"item":{"id":"image-one","type":"image_generation_call","status":"in_progress"}}),
        json!({"type":"response.image_generation_call.in_progress","output_index":0,"item_id":"image-one"}),
        json!({"type":"response.image_generation_call.generating","output_index":0,"item_id":"image-one"}),
        json!({"type":"response.image_generation_call.partial_image","output_index":0,"item_id":"image-one","partial_image_index":0,"partial_image_b64":"aGk="}),
        json!({"type":"response.image_generation_call.completed","output_index":0,"item_id":"image-one"}),
        json!({"type":"response.output_item.done","output_index":0,"item":item}),
        json!({"type":"response.completed","response":complete}),
    ];
    let bytes = wire
        .iter()
        .map(|v| format!("data: {v}\n\n"))
        .collect::<String>();
    for transport in [StreamTransport::Sse, StreamTransport::WebSocket] {
        let mut decoder = StreamDecoder::new(WireProtocol::OpenAiResponses, StreamTransport::Sse);
        let mut events = Vec::new();
        for byte in bytes.as_bytes() {
            events.extend(decoder.push(std::slice::from_ref(byte)));
        }
        events.extend(decoder.finish());
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, StreamEvent::NativeProgress { .. }))
                .count(),
            4
        );
        assert!(!events.iter().any(|e| matches!(e, StreamEvent::Error(_))));
        let mut encoder = StreamEncoder::new(WireProtocol::OpenAiResponses, transport);
        let mut decoder = StreamDecoder::new(WireProtocol::OpenAiResponses, transport);
        let mut returned = Vec::new();
        let mut before = ResponseAssembler::default();
        for event in &events {
            before.push(event).unwrap();
            for bytes in encoder.encode(event).unwrap() {
                returned.extend(decoder.push(&bytes));
            }
        }
        returned.extend(decoder.finish());
        assert_eq!(
            returned
                .iter()
                .filter(|e| matches!(e, StreamEvent::NativeProgress { .. }))
                .count(),
            4
        );
        let mut after = ResponseAssembler::default();
        for event in &returned {
            after.push(event).unwrap();
        }
        let assembled = before.finish().unwrap();
        assert_eq!(assembled, after.finish().unwrap());
        assert_eq!(
            assembled,
            noli_gateway::protocol::parse_response(
                WireProtocol::OpenAiResponses,
                complete.to_string().as_bytes()
            )
            .unwrap()
        );
        for target in [
            WireProtocol::OpenAiChat,
            WireProtocol::AnthropicMessages,
            WireProtocol::GeminiGenerate,
        ] {
            let mut encoder = StreamEncoder::new(target, StreamTransport::Sse);
            for event in events
                .iter()
                .filter(|e| matches!(e, StreamEvent::NativeProgress { .. }))
            {
                assert!(encoder.encode(event).unwrap().is_empty());
            }
        }
    }
}

#[test]
fn chat_image_blocks_preserve_metadata_and_reject_reused_indices() {
    use noli_gateway::canonical::ContentPart;
    let image = json!({"image_url":{"url":"data:image/png;base64,aGVsbG8="},"vendor_metadata":{"id":"retained"}});
    let body = json!({"id":"chat","model":"model","choices":[{"message":{"role":"assistant","content":"before","images":[image.clone()]},"finish_reason":"stop"}]});
    let parsed = noli_gateway::protocol::parse_response(
        WireProtocol::OpenAiChat,
        body.to_string().as_bytes(),
    )
    .unwrap();
    assert!(matches!(&parsed.content[0],ContentPart::Text {text,..} if text=="before"));
    assert!(
        matches!(&parsed.content[1],ContentPart::ProviderNative {raw,..} if raw.parse::<serde_json::Value>().unwrap()["vendor_metadata"]["id"]=="retained")
    );
    let mut decoder = StreamDecoder::new(WireProtocol::OpenAiChat, StreamTransport::Sse);
    let frame =
        json!({"id":"chat","model":"model","choices":[{"index":0,"delta":{"images":[image]}}]});
    let wire = format!("data: {frame}\n\n");
    let first = decoder.push(wire.as_bytes());
    assert!(
        first
            .iter()
            .any(|event| matches!(event,StreamEvent::ContentBlock {index,..} if *index==1<<31))
    );
    assert!(
        decoder
            .push(wire.as_bytes())
            .iter()
            .any(|event| matches!(event, StreamEvent::Error(_)))
    );
    let mut decoder = StreamDecoder::new(WireProtocol::OpenAiChat, StreamTransport::Sse);
    let wire = format!(
        "data: {}\n\n",
        json!({"id":"chat","model":"model","choices":[{"delta":{"tool_calls":[{"index":2147483646u32,"id":"call","function":{"name":"name","arguments":"{}"}}]}}]})
    );
    assert!(
        decoder
            .push(wire.as_bytes())
            .iter()
            .any(|event| matches!(event, StreamEvent::Error(_)))
    );
}
