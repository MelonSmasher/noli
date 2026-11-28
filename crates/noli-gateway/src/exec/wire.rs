//! Frame boundaries are the passthrough commit boundary: a split error frame
//! cannot leak a prefix or defeat bootstrap failover. Successful bytes stay exact.
use bytes::{Bytes, BytesMut};
use http::HeaderMap;
use serde_json::Value;

use crate::canonical::{GatewayError, WireProtocol};

pub(super) const BODY_LIMIT: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Framing {
    Json,
    Sse,
    WebSocket,
}
impl Framing {
    pub fn response(status: u16, headers: &HeaderMap) -> Self {
        if status == 101 {
            Self::WebSocket
        } else if headers
            .get(http::header::CONTENT_TYPE)
            .is_some_and(|v| v.as_bytes().starts_with(b"text/event-stream"))
        {
            Self::Sse
        } else {
            Self::Json
        }
    }
}

pub(super) struct WireFrames {
    pub framing: Framing,
    buffer: BytesMut,
    scan: usize,
    line: usize,
}
impl WireFrames {
    pub fn new(framing: Framing) -> Self {
        Self {
            framing,
            buffer: BytesMut::new(),
            scan: 0,
            line: 0,
        }
    }
    pub fn push(&mut self, bytes: Bytes) -> Result<Vec<Bytes>, GatewayError> {
        if bytes.is_empty() {
            return Ok(Vec::new());
        }
        if self.buffer.len().saturating_add(bytes.len()) > BODY_LIMIT {
            return Err(GatewayError::PayloadTooLarge {
                limit: BODY_LIMIT as u64,
            });
        }
        if self.framing == Framing::WebSocket {
            return Ok(vec![bytes]);
        }
        self.buffer.extend_from_slice(&bytes);
        Ok(self.frames(false))
    }
    pub fn finish(&mut self) -> Result<Vec<Bytes>, GatewayError> {
        if self.framing == Framing::Json {
            return Ok((!self.buffer.is_empty())
                .then(|| self.buffer.split().freeze())
                .into_iter()
                .collect());
        }
        let mut frames = self.frames(true);
        // Preserve a trailing undispatched record for native forwarding. It
        // contributes no parsed event, error or usage; the decoder owns whether
        // the completed message state permits successful EOF.
        if !self.buffer.is_empty() { frames.push(self.buffer.split().freeze()); }
        Ok(frames)
    }
    fn frames(&mut self, eof: bool) -> Vec<Bytes> {
        let mut frames = Vec::new();
        if self.framing != Framing::Sse {
            return frames;
        }
        while let Some(relative) = self.buffer[self.scan..]
            .iter()
            .position(|b| matches!(b, b'\r' | b'\n'))
        {
            let end = self.scan + relative;
            if self.buffer[end] == b'\r' && end + 1 == self.buffer.len() && !eof {
                self.scan = end;
                return frames;
            }
            let width = if self.buffer[end] == b'\r' && self.buffer.get(end + 1) == Some(&b'\n') {
                2
            } else {
                1
            };
            let boundary = end == self.line;
            self.scan = end + width;
            self.line = self.scan;
            if boundary {
                frames.push(self.buffer.split_to(self.scan).freeze());
                self.scan = 0;
                self.line = 0;
            }
        }
        self.scan = self.buffer.len();
        frames
    }
}

pub(super) fn json(frame: &[u8], framing: Framing, protocol: WireProtocol) -> Result<Option<Value>, GatewayError> {
    if framing != Framing::Sse { return Ok(serde_json::from_slice(frame).ok()); }
    use crate::protocol::stream::{admit_sse_frame, SseAdmission};
    match admit_sse_frame(protocol, frame)? {
        SseAdmission::Ignored => Ok(None),
        SseAdmission::Event(value) => Ok(Some(value)),
        SseAdmission::Error(value) => Err(crate::provider::anthropic::errors::stream(&value)),
    }
}

/// Classify a successfully admitted frame without parsing it a second time.
/// Callers must propagate `json` errors before passing its optional payload.
pub(super) fn keepalive(frame: &[u8], framing: Framing, protocol: WireProtocol, admitted: Option<&Value>) -> bool {
    if framing != Framing::Sse { return false; }
    // For Messages the SSE name, not a conflicting payload type, owns admission.
    if protocol == WireProtocol::AnthropicMessages { return admitted.is_none(); }
    admitted.is_some_and(|value| {
        matches!(value.get("type").and_then(Value::as_str), Some("ping" | "keepalive"))
    }) || (admitted.is_none() && !frame
        .split(|b| matches!(b, b'\r' | b'\n')).any(|line| line.starts_with(b"data:")))
}

pub(super) fn raw_error(value: &Value) -> bool {
    if value["type"].as_str().is_some_and(|kind| kind.starts_with("response.steer.")) {
        return false;
    }
    value.get("error").is_some_and(|v| !v.is_null())
        || matches!(
            value.get("type").and_then(Value::as_str),
            Some("error" | "response.failed")
        )
        || value.pointer("/response/status").and_then(Value::as_str) == Some("failed")
}

/// Native Codex consumers use this code to settle pending steer claims and
/// disable live steering on a lane that rejected it. Preserve only the known
/// control signal, never arbitrary provider error text or other envelope data.
pub(super) fn native_recovery_error(protocol: WireProtocol, framing: Framing, value: &Value) -> Option<Bytes> {
    if framing != Framing::WebSocket
        || !matches!(protocol, WireProtocol::OpenAiResponses | WireProtocol::CodexResponses)
        || value["type"] != "error"
    {
        return None;
    }
    let code = value["error"]["code"].as_str().or_else(|| value["code"].as_str())?;
    match code {
        "unsupported_native_inflight_message" => Some(Bytes::from_static(br#"{"type":"error","status":400,"code":"unsupported_native_inflight_message","message":"Live steering is not supported for this response","error":{"type":"invalid_request_error","code":"unsupported_native_inflight_message","message":"Live steering is not supported for this response"}}"#)),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct RawUsage {
    pub(super) value: Option<Value>,
    pub(super) final_usage: bool,
}
impl RawUsage {
    pub fn observe(&mut self, protocol: WireProtocol, value: &Value) {
        let usage = match protocol {
            WireProtocol::AnthropicMessages => value
                .pointer("/message/usage")
                .or_else(|| value.get("usage")),
            WireProtocol::GeminiGenerate => value
                .get("usageMetadata")
                .or_else(|| value.pointer("/response/usageMetadata")),
            WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => value
                .pointer("/response/usage")
                .or_else(|| value.get("usage")),
            _ => value.get("usage"),
        };
        if let Some(usage) = usage.filter(|usage| usage.is_object()) {
            // Initial Anthropic counters and a terminal marker without usage
            // are not final accounting evidence.
            let kind = value.get("type").and_then(Value::as_str);
            let final_usage = match protocol {
                WireProtocol::AnthropicMessages => {
                    (kind == Some("message_delta") && value.pointer("/delta/stop_reason").is_some_and(|v| v.is_string())
                        || kind == Some("message_stop")
                        || kind == Some("message"))
                        && usage.get("output_tokens").is_some_and(|v| v.as_u64().is_some())
                }
                WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => {
                    (matches!(kind, Some("response.completed" | "response.incomplete" | "response.done"))
                        || matches!(value.get("status").and_then(Value::as_str), Some("completed" | "incomplete")))
                        && usage.get("output_tokens").is_some_and(|v| v.as_u64().is_some())
                }
                WireProtocol::GeminiGenerate => {
                    value.get("candidates").or_else(|| value.pointer("/response/candidates"))
                        .and_then(Value::as_array)
                        .is_some_and(|items| items.iter().any(|item| item.get("finishReason").is_some_and(|v| !v.is_null())))
                        && usage.get("candidatesTokenCount").is_some_and(|v| v.as_u64().is_some())
                }
                WireProtocol::OpenAiChat => {
                    value.get("choices").and_then(Value::as_array).is_some_and(|choices| {
                        // Native usage-only final chunks have an empty choices
                        // array; nonstream replies carry final finish reasons.
                        choices.iter().all(|choice| choice.get("finish_reason").is_some_and(|v| !v.is_null()))
                    }) && usage.get("completion_tokens").is_some_and(|v| v.as_u64().is_some())
                }
                _ => false,
            };
            self.final_usage |= final_usage;
            match &mut self.value {
                Some(accumulated) => merge(accumulated, usage),
                None => self.value = Some(usage.clone()),
            }
        }
    }
}
fn merge(target: &mut Value, update: &Value) {
    if let (Value::Object(target), Value::Object(update)) = (&mut *target, update) {
        for (key, value) in update {
            if let Some(old) = target.get_mut(key) {
                merge(old, value);
            } else {
                target.insert(key.clone(), value.clone());
            }
        }
    } else {
        *target = update.clone();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn sdk_wire_admission_keeps_events_after_message_stop_in_order() {
        let source = b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\nevent: ping\ndata: {}\n\nevent: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"next\"}}\n\n";
        let mut frames = WireFrames::new(Framing::Sse);
        let mut forwarded = Vec::new();
        let mut types = Vec::new();
        for byte in source.chunks(1) {
            for frame in frames.push(Bytes::copy_from_slice(byte)).unwrap() {
                if let Some(value) = json(&frame, Framing::Sse, WireProtocol::AnthropicMessages).unwrap() {
                    types.push(value["type"].as_str().unwrap().to_owned());
                }
                forwarded.extend_from_slice(&frame);
            }
        }
        assert!(frames.finish().unwrap().is_empty());
        assert_eq!(forwarded, source);
        assert_eq!(types, ["message_stop", "message_start"]);
    }
    #[test]
    fn anthropic_admission_is_shared_by_raw_errors_usage_and_keepalive() {
        let protocol = WireProtocol::AnthropicMessages;
        for bytes in [
            b"event: future_event\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"},\"usage\":{\"output_tokens\":99}}\n\n".as_slice(),
            b"event: future_event\ndata: not-json\n\n",
            b"data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":99}}\n\n",
            b"event: ping\ndata: not-json\n\n",
        ] {
            let admitted = json(bytes, Framing::Sse, protocol).unwrap();
            assert!(admitted.is_none());
            assert!(keepalive(bytes, Framing::Sse, protocol, admitted.as_ref()));
        }
        let bytes = b"event: content_block_delta\r\ndata: {\"type\":\"message_start\",\r\ndata: \"message\":{\"usage\":{\"input_tokens\":7}}}\r\n\r\n";
        let value = json(bytes, Framing::Sse, protocol).unwrap().unwrap();
        assert_eq!(value["type"], "message_start");
        let mut usage = RawUsage::default();
        usage.observe(protocol, &value);
        assert_eq!(usage.value.unwrap()["input_tokens"], 7);
        assert!(!keepalive(bytes, Framing::Sse, protocol, Some(&value)));
        assert!(json(b"event: completion\ndata: not-json\n\n", Framing::Sse, protocol).is_err());
        let error = json(b"event: error\ndata: {\"type\":\"message_start\",\"error\":{\"type\":\"overloaded_error\"}}\n\n", Framing::Sse, protocol).unwrap_err();
        assert!(matches!(error, GatewayError::Upstream { class: crate::canonical::ErrorClass::Overloaded, status: 502, diagnostic: Some(d), .. } if d.reported_status.is_none()));
        let bytes = b"event: message_start\ndata: {\"type\":\"ping\"}\n\n";
        let admitted = json(bytes, Framing::Sse, protocol).unwrap();
        assert_eq!(admitted.as_ref().unwrap()["type"], "ping");
        assert!(!keepalive(bytes, Framing::Sse, protocol, admitted.as_ref()));
        let bytes = b"event: ping\ndata: {\"type\":\"message_start\"}\n\n";
        let admitted = json(bytes, Framing::Sse, protocol).unwrap();
        assert!(admitted.is_none());
        assert!(keepalive(bytes, Framing::Sse, protocol, admitted.as_ref()));
    }

    #[test]
    fn complete_usage_survives_later_sse_error_without_cli_zero_preservation() {
        let protocol = WireProtocol::AnthropicMessages;
        let mut usage = RawUsage::default();
        for bytes in [
            b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12,\"output_tokens\":1,\"cache_creation\":{\"ephemeral_5m_input_tokens\":3}}}}\n\n".as_slice(),
            b"event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":0,\"output_tokens\":0,\"cache_creation_input_tokens\":7,\"cache_creation\":{\"ephemeral_1h_input_tokens\":7},\"server_tool_use\":{\"web_fetch_requests\":2},\"speed\":\"fast\"}}\n\n",
        ] {
            usage.observe(protocol, &json(bytes, Framing::Sse, protocol).unwrap().unwrap());
        }
        assert!(json(b"event: error\ndata: not-json\n\n", Framing::Sse, protocol).is_err());
        assert!(usage.final_usage);
        assert_eq!(usage.value.unwrap(), json!({"input_tokens":0,"output_tokens":0,"cache_creation_input_tokens":7,"cache_creation":{"ephemeral_5m_input_tokens":3,"ephemeral_1h_input_tokens":7},"server_tool_use":{"web_fetch_requests":2},"speed":"fast"}));
    }
    #[test]
    fn native_recovery_errors_are_bounded_and_redacted() {
        for protocol in [WireProtocol::OpenAiResponses, WireProtocol::CodexResponses] {
            for value in [
                json!({"type":"error","code":"unsupported_native_inflight_message","message":"private provider detail","headers":{"authorization":"private"}}),
                json!({"type":"error","error":{"code":"unsupported_native_inflight_message","type":"invalid_request_error","message":"private provider detail","param":"private"}}),
            ] {
                let bytes = native_recovery_error(protocol, Framing::WebSocket, &value).unwrap();
                let sanitized: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(sanitized["type"], "error");
                assert_eq!(sanitized["code"], "unsupported_native_inflight_message");
                assert_eq!(sanitized["error"]["code"], sanitized["code"]);
                assert_eq!(sanitized["status"], 400);
                assert!(!String::from_utf8_lossy(&bytes).contains("private"));
                for framing in [Framing::Sse, Framing::Json] {
                    assert!(native_recovery_error(protocol, framing, &value).is_none());
                }
            }
        }
        for value in [
            json!({"type":"error","code":"future_provider_code"}),
            json!({"type":"response.failed","response":{"error":{"code":"unsupported_native_inflight_message"}}}),
            json!({"type":"response.steer.failed","error":{"code":"unsupported_native_inflight_message"}}),
        ] {
            assert!(native_recovery_error(WireProtocol::CodexResponses, Framing::WebSocket, &value).is_none());
        }
        assert!(native_recovery_error(WireProtocol::AnthropicMessages, Framing::WebSocket, &json!({"type":"error","code":"unsupported_native_inflight_message"})).is_none());
    }
    #[test]
    fn raw_usage_merges_partial_reports_without_erasing_invalid_or_omitted_fields() {
        let mut usage = RawUsage::default();
        usage.observe(WireProtocol::AnthropicMessages,&json!({"message":{"usage":{"input_tokens":12,"cache_creation":{"ephemeral_5m_input_tokens":4}}}}));
        usage.observe(
            WireProtocol::AnthropicMessages,
            &json!({"usage":{"output_tokens":9,"cache_creation":{"ephemeral_1h_input_tokens":7}}}),
        );
        usage.observe(
            WireProtocol::AnthropicMessages,
            &json!({"usage":{"output_tokens":null}}),
        );
        assert_eq!(
            usage.value,
            Some(
                json!({"input_tokens":12,"output_tokens":null,"cache_creation":{"ephemeral_5m_input_tokens":4,"ephemeral_1h_input_tokens":7}})
            )
        );
    }
    #[test]
    fn finality_requires_final_usage_not_initial_counts_or_terminal_marker() {
        let mut usage = RawUsage::default();
        usage.observe(WireProtocol::AnthropicMessages, &json!({"type":"message_start","message":{"usage":{"input_tokens":12,"output_tokens":1}}}));
        assert!(!usage.final_usage);
        usage.observe(WireProtocol::AnthropicMessages, &json!({"type":"message_stop"}));
        assert!(!usage.final_usage);
        usage.observe(WireProtocol::AnthropicMessages, &json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":9}}));
        assert!(usage.final_usage);
        assert_eq!(usage.value.as_ref().unwrap()["input_tokens"], 12);
        assert_eq!(usage.value.as_ref().unwrap()["output_tokens"], 9);

        let mut missing = RawUsage::default();
        missing.observe(WireProtocol::CodexResponses, &json!({"type":"response.completed","response":{}}));
        assert!(!missing.final_usage);
        assert!(missing.value.is_none());
        missing.observe(WireProtocol::CodexResponses, &json!({"type":"response.completed","response":{"usage":{"input_tokens":3,"output_tokens":8}}}));
        assert!(missing.final_usage);

        let mut chat = RawUsage::default();
        chat.observe(WireProtocol::OpenAiChat, &json!({"choices":[{"finish_reason":null}],"usage":{"completion_tokens":1}}));
        assert!(!chat.final_usage);
        chat.observe(WireProtocol::OpenAiChat, &json!({"choices":[],"usage":{"prompt_tokens":3,"completion_tokens":8}}));
        assert!(chat.final_usage);

        let mut gemini = RawUsage::default();
        gemini.observe(WireProtocol::GeminiGenerate, &json!({"usageMetadata":{"candidatesTokenCount":2},"candidates":[{}]}));
        assert!(!gemini.final_usage);
        gemini.observe(WireProtocol::GeminiGenerate, &json!({"candidates":[{"finishReason":"STOP"}]}));
        assert!(!gemini.final_usage);
        gemini.observe(WireProtocol::GeminiGenerate, &json!({"usageMetadata":{"candidatesTokenCount":8},"candidates":[{"finishReason":"STOP"}]}));
        assert!(gemini.final_usage);
    }
    #[test]
    fn incomplete_response_content_can_have_final_usage() {
        for protocol in [WireProtocol::OpenAiResponses, WireProtocol::CodexResponses] {
            for kind in ["response.completed", "response.incomplete", "response.done"] {
                let mut usage = RawUsage::default();
                usage.observe(protocol, &json!({"type":kind,"response":{"status":"incomplete"}}));
                assert!(!usage.final_usage);
                usage.observe(protocol, &json!({"type":kind,"response":{"status":"incomplete","usage":{"input_tokens":7,"output_tokens":11}}}));
                assert!(usage.final_usage, "{protocol:?} {kind}");
                assert_eq!(usage.value.unwrap()["output_tokens"], 11);
            }
        }
    }
    #[test]
    fn every_sse_boundary_preserves_bytes_without_dispatching_incomplete_frame() {
        for ending in ["\n", "\r\n", "\r"] {
            let source = format!(
                "data: {{\"usage\":{{\"input_tokens\":7}}}}{ending}{ending}data: {{\"ok\":true}}{ending}{ending}"
            );
            for size in 1..=source.len() {
                let mut frames = WireFrames::new(Framing::Sse);
                let mut output = Vec::new();
                for chunk in source.as_bytes().chunks(size) {
                    output.extend(frames.push(Bytes::copy_from_slice(chunk)).unwrap());
                }
                output.extend(frames.finish().unwrap());
                assert_eq!(output.len(), 2);
                assert_eq!(output.concat(), source.as_bytes());
            }
        }
        let mut frames = WireFrames::new(Framing::Sse);
        assert!(
            frames
                .push(Bytes::from_static(b"data: {\"error\":"))
                .unwrap()
                .is_empty()
        );
        let tail = frames.finish().unwrap();
        assert_eq!(tail.concat(), b"data: {\"error\":");
        assert!(json(&tail[0], Framing::Sse, WireProtocol::AnthropicMessages).unwrap().is_none());
    }
}
