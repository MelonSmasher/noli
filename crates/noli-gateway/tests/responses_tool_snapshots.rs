#![allow(clippy::unwrap_used)]
use noli_gateway::canonical::{StreamEvent, WireProtocol};
use noli_gateway::protocol::{ResponseAssembler, StreamDecoder, StreamTransport};
use serde_json::json;

#[test]
fn complete_argument_snapshot_supplies_missing_deltas_without_duplicate_arguments() {
    for protocol in [WireProtocol::CodexResponses, WireProtocol::OpenAiResponses] {
        for transport in [StreamTransport::WebSocket, StreamTransport::Sse] {
            for prefix in ["", "{\"path\":", "{\"path\":\"file.rs\"}"] {
                let mut decoder = StreamDecoder::new(protocol, transport);
                let mut events = Vec::new();
                let arguments = "{\"path\":\"file.rs\"}";
                let mut frames = vec![json!({"type":"response.created","sequence_number":0,"response":{"id":"resp_fixture","model":"fixture"}}), json!({"type":"response.output_item.added","sequence_number":1,"output_index":0,"item":{"type":"function_call","id":"fc_fixture","call_id":"call_fixture","name":"read","arguments":""}})];
                if !prefix.is_empty() { frames.push(json!({"type":"response.function_call_arguments.delta","sequence_number":2,"output_index":0,"item_id":"fc_fixture","delta":prefix})); }
                frames.extend([json!({"type":"response.function_call_arguments.done","sequence_number":3,"output_index":0,"item_id":"fc_fixture","arguments":arguments}),json!({"type":"response.completed","sequence_number":4,"response":{"id":"resp_fixture","usage":{"input_tokens":3,"output_tokens":7}}})]);
                for frame in frames { let text=frame.to_string(); let wire=if transport==StreamTransport::Sse {format!("data: {text}\n\n")}else{text}; events.extend(decoder.push(wire.as_bytes())); }
                assert!(!events.iter().any(|e|matches!(e,StreamEvent::Error(_))),"{protocol:?}/{transport:?}/{prefix}: {events:?}");
                let emitted=events.iter().filter_map(|e|if let StreamEvent::ToolCallArgsDelta{json_fragment,..}=e{Some(json_fragment.as_str())}else{None}).collect::<String>();
                assert_eq!(emitted,arguments);
                let mut assembler=ResponseAssembler::default();for event in &events{assembler.push(event).unwrap();}let result=assembler.finish().unwrap();
                assert_eq!(result.content.len(),1);
                assert!(matches!(events.last(),Some(StreamEvent::Stop(_))));
            }
        }
    }
}

#[test]
fn conflicting_complete_arguments_do_not_rewrite_an_admitted_tool_call() {
    let mut decoder=StreamDecoder::new(WireProtocol::CodexResponses,StreamTransport::WebSocket);
    decoder.push(json!({"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","call_id":"call_fixture","name":"read","arguments":"{\"wrong\":"}}).to_string().as_bytes());
    let events=decoder.push(json!({"type":"response.function_call_arguments.done","output_index":0,"arguments":"{\"path\":\"file.rs\"}"}).to_string().as_bytes());
    assert!(events.iter().any(|e|matches!(e,StreamEvent::Error(_))));
    assert!(!events.iter().any(|e|matches!(e,StreamEvent::ToolCallEnd{..})));
}

#[test]
fn interleaved_done_only_snapshots_remain_paired_and_complete_once() {
    for transport in [StreamTransport::WebSocket, StreamTransport::Sse] {
        let mut decoder = StreamDecoder::new(WireProtocol::CodexResponses, transport);
        let frames = [
            json!({"type":"response.created","sequence_number":0,"response":{"id":"paired","model":"fixture"}}),
            json!({"type":"response.output_item.added","sequence_number":1,"output_index":0,"item":{"type":"function_call","call_id":"first","name":"read","arguments":""}}),
            json!({"type":"response.output_item.added","sequence_number":2,"output_index":1,"item":{"type":"function_call","call_id":"second","name":"read","arguments":""}}),
            json!({"type":"response.function_call_arguments.done","sequence_number":3,"output_index":1,"arguments":"{\"path\":\"second.rs\"}"}),
            json!({"type":"response.output_item.done","sequence_number":4,"output_index":1,"item":{"type":"function_call","call_id":"second","name":"read","arguments":"{\"path\":\"second.rs\"}"}}),
            json!({"type":"response.function_call_arguments.done","sequence_number":5,"output_index":0,"arguments":"{\"path\":\"first.rs\"}"}),
            json!({"type":"response.output_item.done","sequence_number":6,"output_index":0,"item":{"type":"function_call","call_id":"first","name":"read","arguments":"{\"path\":\"first.rs\"}"}}),
            json!({"type":"response.completed","sequence_number":7,"response":{"id":"paired"}}),
        ];
        let mut events = Vec::new();
        for frame in frames {
            let wire = if transport == StreamTransport::Sse { format!("data: {frame}\n\n") } else { frame.to_string() };
            events.extend(decoder.push(wire.as_bytes()));
        }
        assert_eq!(events.iter().filter(|event| matches!(event, StreamEvent::ToolCallEnd { .. })).count(), 2);
        let mut assembler = ResponseAssembler::default();
        for event in &events { assembler.push(event).unwrap(); }
        let response = assembler.finish().unwrap();
        assert_eq!(response.content.len(), 2);
        for (index, id, path) in [(0, "first", "first.rs"), (1, "second", "second.rs")] {
            assert!(matches!(&response.content[index], noli_gateway::canonical::ContentPart::ToolCall { id: actual, name, arguments } if actual == id && name == "read" && arguments.parse::<serde_json::Value>().unwrap() == json!({"path":path})));
        }
        assert!(matches!(events.last(), Some(StreamEvent::Stop(_))));
    }
}

#[test]
fn invalid_done_only_json_never_completes_a_tool() {
    let mut decoder = StreamDecoder::new(WireProtocol::CodexResponses, StreamTransport::WebSocket);
    decoder.push(json!({"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","call_id":"invalid","name":"read","arguments":""}}).to_string().as_bytes());
    let events = decoder.push(json!({"type":"response.function_call_arguments.done","output_index":0,"arguments":"{not-json}"}).to_string().as_bytes());
    assert!(matches!(events.last(), Some(StreamEvent::Error(_))));
    assert!(!events.iter().any(|event| matches!(event, StreamEvent::ToolCallEnd { .. })));
}
