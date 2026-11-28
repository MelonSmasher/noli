//! Incremental SSE and Responses WebSocket decoding with exactly one terminal
//! event. Transport bytes are buffered before UTF-8/JSON decoding.
use super::response::{ResponseAssembler, emit_usage, stop, stop_name, usage};
use super::{invalid, unsupported};
use crate::canonical::*;
use bytes::Bytes;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
const LIMIT: usize = 32 * 1024 * 1024;

/// Admission is shared by translation and raw error/usage observation. The SSE
/// name admits a payload; it never supplies or corrects the JSON `type`.
pub(crate) enum SseAdmission {
    Ignored,
    Event(Value),
    Error(Value),
}

pub(crate) fn admit_sse(protocol: WireProtocol, event: &str, data: &[u8]) -> Result<SseAdmission, GatewayError> {
    if protocol == WireProtocol::AnthropicMessages {
        if event == "error" {
            return Ok(SseAdmission::Error(serde_json::from_slice(data).unwrap_or(Value::Null)));
        }
        if !matches!(event,
            "completion" | "message_start" | "message_delta" | "message_stop"
            | "content_block_start" | "content_block_delta" | "content_block_stop"
            | "message" | "user.message" | "user.interrupt" | "user.tool_confirmation"
            | "user.custom_tool_result" | "user.tool_result" | "agent.message"
            | "agent.thinking" | "agent.tool_use" | "agent.tool_result"
            | "agent.mcp_tool_use" | "agent.mcp_tool_result" | "agent.custom_tool_use"
            | "agent.thread_context_compacted" | "session.status_running"
            | "session.status_idle" | "session.status_rescheduled" | "session.status_terminated"
            | "session.error" | "session.deleted" | "session.updated"
            | "span.model_request_start" | "span.model_request_end"
            | "span.outcome_evaluation_start" | "span.outcome_evaluation_ongoing"
            | "span.outcome_evaluation_end" | "user.define_outcome"
            | "agent.thread_message_received" | "agent.thread_message_sent"
            | "agent.session_thread_message_received" | "agent.session_thread_message_sent"
            | "session.thread_created" | "session.thread_status_created"
            | "session.thread_status_running" | "session.thread_status_idle"
            | "session.thread_status_rescheduled" | "session.thread_status_terminated"
            | "event_start" | "event_delta" | "system.message") {
            return Ok(SseAdmission::Ignored);
        }
    }
    if protocol != WireProtocol::AnthropicMessages && (data.is_empty() || data == b"[DONE]") {
        return Ok(SseAdmission::Ignored);
    }
    serde_json::from_slice(data).map(SseAdmission::Event).map_err(|_| invalid())
}

/// Parse only a blank-line-terminated SSE record, including CRLF and bare CR.
/// EOF never manufactures the dispatch delimiter. Raw forwarding keeps bytes
/// separately and is not an SDK or CLI message accumulator.
pub(crate) fn admit_sse_frame(protocol: WireProtocol, frame: &[u8]) -> Result<SseAdmission, GatewayError> {
    let mut event = "";
    let mut data = Vec::new();
    let mut offset = 0;
    while let Some(relative) = frame[offset..].iter().position(|b| matches!(b, b'\r' | b'\n')) {
        let end = offset + relative;
        let line = &frame[offset..end];
        offset = end + if frame[end] == b'\r' && frame.get(end + 1) == Some(&b'\n') { 2 } else { 1 };
        if line.is_empty() {
            if data.last() == Some(&b'\n') { data.pop(); }
            if event.is_empty() && data.is_empty() { return Ok(SseAdmission::Ignored); }
            return admit_sse(protocol, event, &data);
        }
        let line = std::str::from_utf8(line).map_err(|_| invalid())?;
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => event = value,
            "data" => { data.extend_from_slice(value.as_bytes()); data.push(b'\n'); }
            _ => {}
        }
    }
    Ok(SseAdmission::Ignored)
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamTransport {
    Sse,
    WebSocket,
}
#[derive(Debug)]
pub struct StreamDecoder {
    protocol: WireProtocol,
    transport: StreamTransport,
    buffer: Vec<u8>,
    scan_from: usize,
    data: Vec<u8>,
    event: String,
    started: bool,
    terminal: bool,
    pending_stop: Option<StopReason>,
    usage: UsageReport,
    tools: BTreeMap<u32, String>,
    closed: BTreeSet<u32>,
    open_blocks: BTreeSet<u32>,
    seen_blocks: BTreeSet<u32>,
    signatures: BTreeMap<u32, String>,
    anthropic_blocks: BTreeMap<u32, Value>,
    anthropic_inputs: BTreeMap<u32, String>,
    anthropic_streamed: BTreeSet<u32>,
    anthropic_bytes: usize,
    message_stopped: bool,
    model: String,
    response_id: Option<String>,
    response_sequence: Option<u64>,
    reasoning_text: BTreeMap<(u32, u32, bool), String>,
    reasoning_bytes: usize,
    gemini_index: u32,
    gemini_text: Option<(u32, bool)>,
    error_classifier: Option<fn(&Value) -> GatewayError>,
    ignored_response_event: Option<fn(&Value) -> bool>,
}
impl StreamDecoder {
    pub fn new(protocol: WireProtocol, transport: StreamTransport) -> Self {
        Self {
            protocol,
            transport,
            buffer: Vec::new(),
            scan_from: 0,
            data: Vec::new(),
            event: String::new(),
            started: false,
            terminal: false,
            pending_stop: None,
            usage: UsageReport::default(),
            tools: BTreeMap::new(),
            closed: BTreeSet::new(),
            open_blocks: BTreeSet::new(),
            seen_blocks: BTreeSet::new(),
            signatures: BTreeMap::new(),
            anthropic_blocks: BTreeMap::new(),
            anthropic_inputs: BTreeMap::new(),
            anthropic_streamed: BTreeSet::new(),
            anthropic_bytes: 0,
            message_stopped: false,
            model: String::new(),
            response_id: None,
            response_sequence: None,
            reasoning_text: BTreeMap::new(),
            reasoning_bytes: 0,
            gemini_index: 0,
            gemini_text: None,
            error_classifier: None,
            ignored_response_event: None,
        }
    }
    /// Classify native in-band errors without retaining or exposing their body.
    /// Adapters own provider-specific semantics; the codec owns framing and the
    /// exactly-once terminal transition.
    pub fn with_error_classifier(mut self, classifier: fn(&Value) -> GatewayError) -> Self {
        self.error_classifier = Some(classifier);
        self
    }
    /// Ignore provider-defined, non-content Responses events after framing.
    /// Called only for unknown event types; malformed known content and native
    /// errors still fail normally. Raw transport bytes are not modified.
    pub fn with_ignored_response_events(mut self, ignore: fn(&Value) -> bool) -> Self {
        self.ignored_response_event = Some(ignore);
        self
    }
    pub fn push(&mut self, bytes: &[u8]) -> Vec<StreamEvent> {
        if self.terminal {
            return Vec::new();
        }
        if self.buffer.len() + self.data.len() + bytes.len() > LIMIT {
            return self.fail(GatewayError::PayloadTooLarge {
                limit: LIMIT as u64,
            });
        }
        self.buffer.extend_from_slice(bytes);
        let mut out = Vec::new();
        if self.transport == StreamTransport::WebSocket {
            if !matches!(
                self.protocol,
                WireProtocol::OpenAiResponses | WireProtocol::CodexResponses
            ) {
                return self.fail(unsupported("", "WebSocket protocol"));
            }
            // A complete WS message normally arrives in one push. Incomplete
            // JSON fragments are buffered for transport implementations that
            // deliver fragmented messages; adjacent complete objects work too.
            loop {
                let parsed = {
                    let mut stream =
                        serde_json::Deserializer::from_slice(&self.buffer).into_iter::<Value>();
                    match stream.next() {
                        Some(Ok(v)) => Ok(Some((v, stream.byte_offset()))),
                        Some(Err(e)) if e.is_eof() => Ok(None),
                        Some(Err(_)) => Err(invalid()),
                        None => Ok(None),
                    }
                };
                match parsed {
                    Ok(Some((value, used))) => {
                        self.buffer.drain(..used);
                        if let Err(e) = self.decode(value, &mut out) {
                            out.extend(self.fail(e));
                            break;
                        }
                        if self.terminal {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        out.extend(self.fail(e));
                        break;
                    }
                }
            }
            return out;
        }
        let mut buffer = std::mem::take(&mut self.buffer);
        let mut consumed = 0;
        while let Some(relative) = buffer[self.scan_from..]
            .iter()
            .position(|b| *b == b'\n' || *b == b'\r')
        {
            let end = self.scan_from + relative;
            if buffer[end] == b'\r' && end + 1 == buffer.len() {
                self.scan_from = end;
                break;
            }
            let width = if buffer[end] == b'\r' && buffer.get(end + 1) == Some(&b'\n') {
                2
            } else {
                1
            };
            let result = self.line(&buffer[consumed..end], &mut out);
            consumed = end + width;
            self.scan_from = consumed;
            if let Err(error) = result {
                out.extend(self.fail(error));
                break;
            }
            if self.terminal {
                break;
            }
        }
        if self.terminal {
            buffer.clear();
            self.scan_from = 0;
        } else {
            if self.scan_from < buffer.len() && buffer[self.scan_from] != b'\r' {
                self.scan_from = buffer.len();
            }
            buffer.drain(..consumed);
            self.scan_from = self.scan_from.saturating_sub(consumed);
        }
        self.buffer = buffer;
        out
    }
    fn line(&mut self, line: &[u8], out: &mut Vec<StreamEvent>) -> Result<(), GatewayError> {
        if line.is_empty() {
            if self.data.is_empty() && self.event.is_empty() {
                self.event.clear();
                return Ok(());
            }
            if self.data.last() == Some(&b'\n') {
                self.data.pop();
            }
            let data = std::mem::take(&mut self.data);
            let event = std::mem::take(&mut self.event);
            if data == b"[DONE]" && self.protocol == WireProtocol::OpenAiChat {
                return self.finish_success(out);
            }
            return match admit_sse(self.protocol, &event, &data)? {
                SseAdmission::Ignored => Ok(()),
                SseAdmission::Error(value) => {
                    out.extend(self.provider_failure(&value));
                    Ok(())
                }
                SseAdmission::Event(value) => {
                    if self.protocol == WireProtocol::AnthropicMessages {
                        self.anthropic_bytes = self.anthropic_bytes.saturating_add(data.len());
                        if self.anthropic_bytes > LIMIT {
                            return Err(GatewayError::PayloadTooLarge { limit: LIMIT as u64 });
                        }
                    }
                    self.decode(value, out)
                }
            };
        }
        if line.starts_with(b":") {
            out.push(StreamEvent::Keepalive);
            return Ok(());
        }
        let line = std::str::from_utf8(line).map_err(|_| invalid())?;
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "data" => {
                self.data.extend_from_slice(value.as_bytes());
                self.data.push(b'\n');
            }
            "event" => self.event = value.to_owned(),
            "id" | "retry" => {}
            _ => {}
        }
        Ok(())
    }
    fn start(&mut self, value: &Value, out: &mut Vec<StreamEvent>) {
        if self.started {
            return;
        }
        self.started = true;
        self.response_id = value
            .get("id")
            .or_else(|| value.get("responseId"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        self.model = value
            .get("model")
            .or_else(|| value.get("modelVersion"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        out.push(StreamEvent::Start {
            response_id: self.response_id.clone(),
            model: self.model.clone(),
        });
    }
    fn tool_start(
        &mut self,
        index: u32,
        id: &str,
        name: &str,
        out: &mut Vec<StreamEvent>,
    ) -> Result<(), GatewayError> {
        if self.tools.contains_key(&index) || self.closed.contains(&index) {
            return Err(invalid());
        }
        self.tools.insert(index, String::new());
        out.push(StreamEvent::ToolCallStart {
            index,
            id: id.into(),
            name: name.into(),
        });
        Ok(())
    }
    fn args(
        &mut self,
        index: u32,
        fragment: &str,
        out: &mut Vec<StreamEvent>,
    ) -> Result<(), GatewayError> {
        let args = self.tools.get_mut(&index).ok_or_else(invalid)?;
        if args.len() + fragment.len() > LIMIT {
            return Err(GatewayError::PayloadTooLarge {
                limit: LIMIT as u64,
            });
        }
        args.push_str(fragment);
        out.push(StreamEvent::ToolCallArgsDelta {
            index,
            json_fragment: fragment.into(),
        });
        Ok(())
    }
    fn tool_end(&mut self, index: u32, out: &mut Vec<StreamEvent>) -> Result<(), GatewayError> {
        let args = self.tools.remove(&index).ok_or_else(invalid)?;
        if !args.is_empty() {
            let value: Value = serde_json::from_str(&args).map_err(|_| invalid())?;
            if !value.is_object() {
                return Err(invalid());
            }
        }
        self.closed.insert(index);
        out.push(StreamEvent::ToolCallEnd { index });
        Ok(())
    }
    fn report(&mut self, value: &Value, out: &mut Vec<StreamEvent>) {
        if value.is_object() {
            self.usage = usage(self.protocol, value, self.usage);
            out.push(StreamEvent::Usage(self.usage));
        }
    }
    /// A provider-reported error keeps the adapter's classification; it is not
    /// a frame the decoder rejected.
    fn provider_failure(&mut self, value: &Value) -> Vec<StreamEvent> {
        let error = self.classify_error(value);
        self.terminate(error)
    }
    fn classify_error(&self, value: &Value) -> GatewayError {
        if let Some(classify) = self.error_classifier { return classify(value); }
        if self.protocol == WireProtocol::AnthropicMessages {
            return crate::provider::anthropic::errors::stream(value);
        }
        GatewayError::Upstream { class: ErrorClass::Transient, status: 502,
            retry_after_ms: None, diagnostic: None }
    }
    fn decode(&mut self, value: Value, out: &mut Vec<StreamEvent>) -> Result<(), GatewayError> {
        if value.get("error").is_some()
            || value["type"] == "error"
            || value["type"] == "response.failed"
        {
            out.extend(self.provider_failure(&value));
            return Ok(());
        }
        match self.protocol {
            WireProtocol::OpenAiChat => self.chat(value, out),
            WireProtocol::AnthropicMessages => self.anthropic(value, out),
            WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => {
                self.responses(value, out)
            }
            WireProtocol::GeminiGenerate => self.gemini(value, out),
            _ => Err(unsupported("", "Interactions stream")),
        }
    }
    fn chat(&mut self, value: Value, out: &mut Vec<StreamEvent>) -> Result<(), GatewayError> {
        self.start(&value, out);
        self.report(&value["usage"], out);
        let choices = value
            .get("choices")
            .and_then(Value::as_array)
            .ok_or_else(invalid)?;
        if choices.len() > 1 {
            return Err(unsupported(&self.model, "multiple streamed choices"));
        }
        for choice in choices {
            if choice["index"].as_u64().is_some_and(|i| i != 0) {
                return Err(unsupported(&self.model, "multiple streamed choices"));
            }
            let delta = &choice["delta"];
            if let Some(text) = delta["content"].as_str() {
                out.push(StreamEvent::TextDelta {
                    index: 0,
                    text: text.into(),
                });
            }
            if let Some(text) = delta["reasoning_content"].as_str() {
                out.push(StreamEvent::ReasoningDelta {
                    index: 1,
                    text: text.into(),
                });
            }
            if let Some(calls) = delta["tool_calls"].as_array() {
                for call in calls {
                    let index = u32::try_from(call["index"].as_u64().ok_or_else(invalid)?)
                        .map_err(|_| invalid())?
                        .checked_add(2)
                        .ok_or_else(invalid)?;
                    if index >= (1 << 31) {
                        return Err(unsupported(&self.model, "Chat tool index"));
                    }
                    if !self.tools.contains_key(&index) {
                        self.tool_start(
                            index,
                            call["id"].as_str().ok_or_else(invalid)?,
                            call["function"]["name"].as_str().ok_or_else(invalid)?,
                            out,
                        )?;
                    }
                    if let Some(fragment) = call["function"]["arguments"].as_str() {
                        self.args(index, fragment, out)?;
                    }
                }
            }
            if let Some(images) = delta.get("images") {
                for (position, image) in images.as_array().ok_or_else(invalid)?.iter().enumerate() {
                    let position = image
                        .get("index")
                        .map_or(Some(position as u64), Value::as_u64)
                        .ok_or_else(invalid)?;
                    let index = u32::try_from(position)
                        .ok()
                        .and_then(|position| position.checked_add(1 << 31))
                        .ok_or_else(invalid)?;
                    if !self.seen_blocks.insert(index) {
                        return Err(unsupported(&self.model, "repeated Chat image index"));
                    }
                    let mut part = image.clone();
                    let object = part.as_object_mut().ok_or_else(invalid)?;
                    object.remove("index");
                    object.insert("type".into(), "image_url".into());
                    let content = super::openai::parts(
                        super::request::raw(&[part])?,
                        WireProtocol::OpenAiChat,
                    )?
                    .remove(0);
                    out.push(StreamEvent::ContentBlock { index, content });
                }
            }
            if let Some(reason) = choice["finish_reason"].as_str() {
                if self.pending_stop.is_some() {
                    return Err(invalid());
                }
                self.pending_stop = Some(stop(reason)?);
                let indices: Vec<_> = self.tools.keys().copied().collect();
                for index in indices {
                    self.tool_end(index, out)?;
                }
            }
            if let Some(delta) = delta.as_object() {
                for (key, v) in delta {
                    if !matches!(
                        key.as_str(),
                        "role" | "content" | "tool_calls" | "reasoning_content" | "images"
                    ) && !v.is_null()
                    {
                        return Err(unsupported(&self.model, format!("Chat delta {key}")));
                    }
                }
            }
        }
        Ok(())
    }
    fn anthropic(&mut self, mut value: Value, out: &mut Vec<StreamEvent>) -> Result<(), GatewayError> {
        let kind = value["type"].as_str().ok_or_else(invalid)?;
        if !self.started && kind != "message_start" && kind != "ping" { return Err(invalid()); }
        match kind {
            "message_start" => {
                if self.started || !value["message"].is_object() { return Err(invalid()); }
                self.metadata(&value["message"], out)?;
                self.start(&value["message"], out);
                self.report(&value["message"]["usage"], out);
            }
            "ping" => {}
            "content_block_start" => {
                let index = index(&value, "index")?;
                if self.message_stopped || !self.seen_blocks.insert(index) { return Err(invalid()); }
                let block = value["content_block"].take();
                let kind = block["type"].as_str().ok_or_else(invalid)?;
                self.open_blocks.insert(index);
                let streamed = block.as_object().is_some_and(|fields| fields.keys().all(|key|
                    match kind {
                        "text" => matches!(key.as_str(), "type" | "text"),
                        "thinking" => matches!(key.as_str(), "type" | "thinking" | "signature"),
                        _ => false,
                    }));
                if streamed { self.anthropic_streamed.insert(index); }
                match kind {
                    "text" if streamed => out.push(StreamEvent::TextDelta {
                        index, text: block["text"].as_str().ok_or_else(invalid)?.into(),
                    }),
                    "thinking" if streamed => {
                        out.push(StreamEvent::ReasoningDelta {
                            index, text: block["thinking"].as_str().ok_or_else(invalid)?.into(),
                        });
                        if let Some(signature) = block.get("signature") {
                            self.signatures.insert(index, signature.as_str().ok_or_else(invalid)?.into());
                        }
                    }
                    "tool_use" | "server_tool_use" | "mcp_tool_use" => {
                        if !block["input"].is_object() { return Err(invalid()); }
                        // Preserve initial input until streamed JSON replaces it;
                        // gateway translation does not apply CLI tool repairs.
                        if kind == "tool_use" && block.as_object().is_some_and(|b|
                            b.keys().all(|k| matches!(k.as_str(), "type" | "id" | "name" | "input"))) {
                            self.tool_start(index, block["id"].as_str().ok_or_else(invalid)?,
                                block["name"].as_str().ok_or_else(invalid)?, out)?;
                        }
                    }
                    _ => {}
                }
                self.anthropic_blocks.insert(index, block);
            }
            "content_block_delta" => {
                let index = index(&value, "index")?;
                if !self.open_blocks.contains(&index) { return Err(invalid()); }
                let delta = &value["delta"];
                let block = self.anthropic_blocks.get_mut(&index).ok_or_else(invalid)?;
                let kind = block["type"].as_str().ok_or_else(invalid)?;
                match delta["type"].as_str().ok_or_else(invalid)? {
                    "text_delta" if kind == "text" => {
                        let text = delta["text"].as_str().ok_or_else(invalid)?;
                        append_field(block, "text", text)?;
                        if self.anthropic_streamed.contains(&index) { out.push(StreamEvent::TextDelta { index, text: text.into() }); }
                    }
                    "thinking_delta" if kind == "thinking" => {
                        let text = delta["thinking"].as_str().ok_or_else(invalid)?;
                        append_field(block, "thinking", text)?;
                        if self.anthropic_streamed.contains(&index) { out.push(StreamEvent::ReasoningDelta { index, text: text.into() }); }
                    }
                    "thinking_delta" if kind == "redacted_thinking" => {}
                    "signature_delta" if kind == "thinking" => {
                        let signature = delta["signature"].as_str().ok_or_else(invalid)?;
                        block["signature"] = json!(signature);
                        if self.anthropic_streamed.contains(&index) { self.signatures.insert(index, signature.into()); }
                    }
                    "citations_delta" => {
                        if kind == "text" {
                            let citation = delta.get("citation").filter(|c| c.is_object()).ok_or_else(invalid)?;
                            let citations = block.as_object_mut().ok_or_else(invalid)?
                                .entry("citations").or_insert_with(|| json!([]));
                            citations.as_array_mut().ok_or_else(invalid)?.push(citation.clone());
                        }
                    }
                    "input_json_delta" if matches!(kind, "tool_use" | "server_tool_use" | "mcp_tool_use") => {
                        let fragment = delta["partial_json"].as_str().ok_or_else(invalid)?;
                        if self.tools.contains_key(&index) {
                            block["input"] = Value::Null;
                            self.args(index, fragment, out)?;
                        } else {
                            self.anthropic_inputs.entry(index).or_default().push_str(fragment);
                        }
                    }
                    "compaction_delta" if kind == "compaction" => {
                        append_field(block, "content", delta["content"].as_str().ok_or_else(invalid)?)?;
                    }
                    _ => return Err(invalid()),
                }
            }
            "content_block_stop" => {
                let index = index(&value, "index")?;
                if !self.open_blocks.remove(&index) { return Err(invalid()); }
                let mut block = self.anthropic_blocks.remove(&index).ok_or_else(invalid)?;
                let client_tool = self.tools.contains_key(&index);
                let streamed = self.anthropic_streamed.remove(&index);
                // A call with no arguments streams one empty fragment: the
                // block keeps its initial input, as the Anthropic SDK does.
                if let Some(input) = self.anthropic_inputs.remove(&index).filter(|input| !input.is_empty()) {
                    let input: Value = serde_json::from_str(&input).map_err(|_| invalid())?;
                    if !input.is_object() { return Err(invalid()); }
                    block["input"] = input;
                } else if self.tools.contains_key(&index) && block["input"].as_object().is_some_and(|o| !o.is_empty()) {
                    self.args(index, &block["input"].to_string(), out)?;
                }
                if self.tools.contains_key(&index) { self.tool_end(index, out)?; }
                if let Some(value) = self.signatures.remove(&index) {
                    out.push(StreamEvent::ReasoningSignature { index, sig: Signature { value, origin: None } });
                }
                // Avoid reserializing ordinary accumulated text/tool arguments.
                // Native fields (including citations) require an authoritative
                // replacement; unstreamed canonical media/cache blocks do too.
                let plain = block.as_object().is_some_and(|fields| fields.keys().all(|key|
                    match block["type"].as_str() {
                        Some("text") => matches!(key.as_str(), "type" | "text"),
                        Some("thinking") => matches!(key.as_str(), "type" | "thinking" | "signature"),
                        _ => false,
                    }));
                if !client_tool && (!streamed || !plain) {
                    let content = super::anthropic::parse_parts(super::request::raw(&[block])?)?.remove(0);
                    out.push(StreamEvent::ContentBlock { index, content });
                }
                self.closed.insert(index);
            }
            "message_delta" => {
                if !value["delta"].is_object() { return Err(invalid()); }
                if let Some(reason) = value["delta"]["stop_reason"].as_str() {
                    self.pending_stop = Some(stop(reason)?);
                }
                self.metadata(&value["delta"], out)?;
                value.as_object_mut().ok_or_else(invalid)?.remove("delta");
                self.metadata(&value, out)?;
                self.report(&value["usage"], out);
            }
            "message_stop" => {
                if self.message_stopped { return Err(invalid()); }
                if !self.open_blocks.is_empty() {
                    // A safeguard refusal ends the message inside the block it
                    // retracts, and a partial tool input cannot be closed. Only
                    // a refusal may leave blocks open: drop them, never end them.
                    if self.pending_stop != Some(StopReason::Refusal) { return Err(invalid()); }
                    for index in std::mem::take(&mut self.open_blocks) {
                        self.anthropic_blocks.remove(&index);
                        self.anthropic_inputs.remove(&index);
                        self.anthropic_streamed.remove(&index);
                        self.tools.remove(&index);
                        self.signatures.remove(&index);
                    }
                }
                // The wire parser continues; a later SSE error still fails the
                // stream. EOF owns the exactly-once canonical Stop transition.
                self.message_stopped = true;
            }
            _ => return Err(unsupported(&self.model, "Anthropic stream event")),
        }
        Ok(())
    }
    fn metadata(&self, value: &Value, out: &mut Vec<StreamEvent>) -> Result<(), GatewayError> {
        if let Some(raw) = super::response::anthropic_metadata_update(value)? {
            out.push(StreamEvent::NativeProgress { protocol: self.protocol, raw });
        }
        Ok(())
    }
    fn responses(&mut self, value: Value, out: &mut Vec<StreamEvent>) -> Result<(), GatewayError> {
        if let Some(sequence) = value.get("sequence_number") {
            let sequence = sequence.as_u64().ok_or_else(invalid)?;
            if self.response_sequence.is_some_and(|previous| sequence < previous) {
                return Err(invalid());
            }
            self.response_sequence = Some(sequence);
        }
        if let (Some(previous), Some(id)) = (
            self.response_id.as_deref(),
            value.pointer("/response/id").and_then(Value::as_str).filter(|id| !id.is_empty()),
        ) && previous != id {
            return Err(invalid());
        }
        let kind = value["type"].as_str().ok_or_else(invalid)?;
        match kind {
            "response.created" | "response.in_progress" => self.start(&value["response"], out),
            "response.output_item.added" => {
                if !self.started {
                    self.start(&Value::Null, out);
                }
                let index = index(&value, "output_index")?;
                let item = &value["item"];
                if let Some(id) = item.get("id").and_then(Value::as_str) {
                    out.push(StreamEvent::ContentBlockId {
                        index,
                        protocol: self.protocol,
                        id: id.to_owned(),
                    });
                }
                match item["type"].as_str().ok_or_else(invalid)? {
                    "function_call" => {
                        self.tool_start(
                            index,
                            item["call_id"].as_str().ok_or_else(invalid)?,
                            item["name"].as_str().ok_or_else(invalid)?,
                            out,
                        )?;
                        if let Some(args) = item["arguments"].as_str().filter(|a| !a.is_empty()) {
                            self.args(index, args, out)?;
                        }
                    }
                    "message" | "reasoning" => {}
                    _ => {}
                }
            }
            "response.output_text.delta" | "response.refusal.delta" => out.push(StreamEvent::TextDelta {
                index: index(&value, "output_index")?,
                text: value["delta"].as_str().ok_or_else(invalid)?.into(),
            }),
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                let index = index(&value, "output_index")?;
                let part = value.get("summary_index").or_else(|| value.get("content_index"))
                    .map_or(Some(0), Value::as_u64).and_then(|v| u32::try_from(v).ok()).ok_or_else(invalid)?;
                let text = value["delta"].as_str().ok_or_else(invalid)?;
                if self.reasoning_text.len() >= 4096
                    && !self.reasoning_text.contains_key(&(index, part, kind == "response.reasoning_summary_text.delta")) { return Err(invalid()); }
                let received = self.reasoning_text.entry((index, part, kind == "response.reasoning_summary_text.delta")).or_default();
                if self.reasoning_bytes.saturating_add(text.len()) > LIMIT { return Err(invalid()); }
                self.reasoning_bytes += text.len();
                received.push_str(text);
                out.push(StreamEvent::ReasoningDelta { index, text: text.into() });
            }
            "response.reasoning_summary_text.done" | "response.reasoning_text.done" => {
                let index = index(&value, "output_index")?;
                let part = value.get("summary_index").or_else(|| value.get("content_index"))
                    .map_or(Some(0), Value::as_u64).and_then(|v| u32::try_from(v).ok()).ok_or_else(invalid)?;
                let expected = value["text"].as_str().ok_or_else(invalid)?;
                if self.reasoning_text.len() >= 4096
                    && !self.reasoning_text.contains_key(&(index, part, kind == "response.reasoning_summary_text.done")) { return Err(invalid()); }
                let received = self.reasoning_text.entry((index, part, kind == "response.reasoning_summary_text.done")).or_default();
                if expected.len() > LIMIT || !expected.starts_with(received.as_str()) { return Err(invalid()); }
                if expected.len() > received.len() {
                    let extra = expected.len() - received.len();
                    if self.reasoning_bytes.saturating_add(extra) > LIMIT { return Err(invalid()); }
                    self.reasoning_bytes += extra;
                    out.push(StreamEvent::ReasoningDelta { index, text: expected[received.len()..].into() });
                    received.push_str(&expected[received.len()..]);
                }
            }
            "response.function_call_arguments.delta" => self.args(
                index(&value, "output_index")?,
                value["delta"].as_str().ok_or_else(invalid)?,
                out,
            )?,
            "response.function_call_arguments.done" => {
                let index = index(&value, "output_index")?;
                if let Some(expected) = value["arguments"].as_str() {
                    let actual = self.tools.get(&index).ok_or_else(invalid)?;
                    // Codex can omit deltas and deliver only this complete
                    // snapshot. Preserve admitted bytes and append the missing
                    // suffix; contradictory snapshots still fail closed.
                    if !expected.starts_with(actual.as_str()) {
                        return Err(invalid());
                    }
                    let received = actual.len();
                    if received < expected.len() {
                        self.args(index, &expected[received..], out)?;
                    }
                }
                self.tool_end(index, out)?;
            }
            "response.output_item.done" => {
                let index = index(&value, "output_index")?;
                // The completed item supersedes even incomplete argument deltas.
                self.tools.remove(&index);
                let content = super::response::responses_item(
                    super::request::raw(&value["item"])?,
                    &self.model,
                )?;
                if super::response::is_tool_call(&content) {
                    self.closed.insert(index);
                }
                out.push(StreamEvent::ContentBlock { index, content });
            }
            "response.image_generation_call.in_progress"
            | "response.image_generation_call.generating"
            | "response.image_generation_call.partial_image"
            | "response.image_generation_call.completed" => {
                index(&value, "output_index")?;
                out.push(StreamEvent::NativeProgress {
                    protocol: self.protocol,
                    raw: super::request::raw(&value)?,
                });
            }
            "response.content_part.added"
            | "response.content_part.done"
            | "response.output_text.done"
            | "response.refusal.done"
            | "response.reasoning_summary_part.added"
            | "response.reasoning_summary_part.done" => {}
            "response.completed" | "response.done" | "response.incomplete" => {
                self.report(&value["response"]["usage"], out);
                self.pending_stop = Some(if kind == "response.incomplete" {
                    match value["response"]["incomplete_details"]["reason"].as_str() {
                        Some("max_output_tokens") => StopReason::MaxTokens,
                        Some("content_filter") => StopReason::ContentFilter,
                        Some("steered") if value["response"]["status"] == "incomplete" => {
                            if self.closed.is_empty() { StopReason::EndTurn } else { StopReason::ToolUse }
                        }
                        _ => return Err(invalid()),
                    }
                } else if !self.closed.is_empty() {
                    StopReason::ToolUse
                } else {
                    StopReason::EndTurn
                });
                self.finish_success(out)?;
            }
            "ping" => out.push(StreamEvent::Keepalive),
            _ if self
                .ignored_response_event
                .is_some_and(|ignore| ignore(&value)) => {}
            _ => {
                return Err(unsupported(
                    &self.model,
                    format!("Responses stream event {kind}"),
                ));
            }
        }
        Ok(())
    }
    fn gemini(&mut self, value: Value, out: &mut Vec<StreamEvent>) -> Result<(), GatewayError> {
        self.start(&value, out);
        self.report(&value["usageMetadata"], out);
        let Some(candidates) = value["candidates"].as_array() else {
            if value.get("usageMetadata").is_some() {
                return Ok(());
            }
            return Err(invalid());
        };
        if candidates.len() != 1 {
            return Err(unsupported(&self.model, "multiple Gemini candidates"));
        }
        let candidate = &candidates[0];
        if let Some(parts) = candidate["content"]["parts"].as_array() {
            for (position, part) in parts.iter().enumerate() {
                let content = super::gemini::parse_parts(super::request::raw(&[part])?)?.remove(0);
                let thought = matches!(&content, ContentPart::Reasoning { .. });
                let text = match &content {
                    ContentPart::Text { text, cache: None } => Some(text),
                    ContentPart::Reasoning {
                        text: Some(text),
                        encrypted: None,
                        redacted: false,
                        ..
                    } => Some(text),
                    _ => None,
                };
                let index = if position == 0
                    && text.is_some()
                    && self
                        .gemini_text
                        .is_some_and(|(_, previous)| previous == thought)
                {
                    self.gemini_text.ok_or_else(invalid)?.0
                } else {
                    let index = self.gemini_index;
                    self.gemini_index = self.gemini_index.checked_add(1).ok_or_else(invalid)?;
                    index
                };
                if let Some(text) = text {
                    self.gemini_text = Some((index, thought));
                    out.push(if thought {
                        StreamEvent::ReasoningDelta {
                            index,
                            text: text.clone(),
                        }
                    } else {
                        StreamEvent::TextDelta {
                            index,
                            text: text.clone(),
                        }
                    });
                    if let ContentPart::Reasoning {
                        signature: Some(sig),
                        ..
                    } = content
                    {
                        out.push(StreamEvent::ReasoningSignature { index, sig });
                        self.gemini_text = None;
                    }
                } else if let ContentPart::ToolCall {
                    id,
                    name,
                    arguments,
                } = content
                {
                    self.gemini_text = None;
                    self.tool_start(index, &id, &name, out)?;
                    self.args(index, arguments.get(), out)?;
                    self.tool_end(index, out)?;
                } else {
                    self.gemini_text = None;
                    if super::response::is_tool_call(&content) {
                        self.closed.insert(index);
                    }
                    out.push(StreamEvent::ContentBlock { index, content });
                }
            }
        }
        if let Some(reason) = candidate["finishReason"].as_str() {
            self.pending_stop = Some(if reason == "STOP" && !self.closed.is_empty() {
                StopReason::ToolUse
            } else {
                stop(reason)?
            });
        }
        Ok(())
    }
    fn finish_success(&mut self, out: &mut Vec<StreamEvent>) -> Result<(), GatewayError> {
        if !self.tools.is_empty()
            || !self.signatures.is_empty()
            || !self.open_blocks.is_empty()
            || !self.started
        {
            return Err(invalid());
        }
        let reason = self.pending_stop.take().ok_or_else(invalid)?;
        self.terminal = true;
        out.push(StreamEvent::Stop(reason));
        Ok(())
    }
    /// Frame checks share the request-syntax rejection. Reported as is, the
    /// caller would be blamed with a bare 400 for an upstream stream that
    /// answered 200. Name the rejected frame instead; the class stays, so
    /// retry and cooldown policy are unchanged.
    fn fail(&mut self, error: GatewayError) -> Vec<StreamEvent> {
        let error = match error {
            GatewayError::Upstream { class: ErrorClass::InvalidRequest, status: 400, retry_after_ms: None, diagnostic: None } =>
                GatewayError::Upstream { class: ErrorClass::InvalidRequest, status: 502, retry_after_ms: None,
                    diagnostic: Some(UpstreamDiagnostic { event: Some(UpstreamEvent::InvalidFrame),
                        transport_category: Some(UpstreamTransportCategory::Protocol),
                        ..UpstreamDiagnostic::inferred(UpstreamPhase::Decode) }) },
            other => other,
        };
        self.terminate(error)
    }
    fn terminate(&mut self, error: GatewayError) -> Vec<StreamEvent> {
        if self.terminal {
            return Vec::new();
        }
        self.terminal = true;
        self.buffer.clear();
        self.data.clear();
        self.tools.clear();
        self.anthropic_blocks.clear();
        self.anthropic_inputs.clear();
        self.anthropic_streamed.clear();
        self.signatures.clear();
        vec![StreamEvent::Error(error)]
    }
    /// Call exactly once when the transport closes. Truncation is terminal,
    /// never an implicit successful stop or a stream left waiting for bytes.
    pub fn finish(&mut self) -> Vec<StreamEvent> {
        if self.terminal {
            return Vec::new();
        }
        let mut out = Vec::new();
        if self.transport == StreamTransport::Sse && !self.buffer.is_empty() {
            let mut line = std::mem::take(&mut self.buffer);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if let Err(e) = self.line(&line, &mut out) {
                out.extend(self.fail(e));
                return out;
            }
        }
        if self.protocol == WireProtocol::AnthropicMessages {
            // EOF does not dispatch an unterminated record or invent its usage.
            self.data.clear();
            self.event.clear();
            if self.pending_stop.is_some() && self.open_blocks.is_empty() && self.started {
                if let Err(error) = self.finish_success(&mut out) { out.extend(self.fail(error)); }
            } else {
                out.extend(self.fail(GatewayError::Interrupted));
            }
            return out;
        }
        if !self.data.is_empty() || !self.buffer.is_empty() {
            out.extend(self.fail(GatewayError::Interrupted));
            return out;
        }
        if self.protocol == WireProtocol::GeminiGenerate {
            if let Err(e) = self.finish_success(&mut out) {
                out.extend(self.fail(e));
            }
        } else {
            out.extend(self.fail(GatewayError::Interrupted));
        }
        out
    }
}
fn append_field(block: &mut Value, field: &str, text: &str) -> Result<(), GatewayError> {
    let Value::String(buffer) = &mut block[field] else { return Err(invalid()); };
    buffer.push_str(text);
    Ok(())
}
fn index(value: &Value, key: &str) -> Result<u32, GatewayError> {
    u32::try_from(value[key].as_u64().ok_or_else(invalid)?).map_err(|_| invalid())
}
/// Native Messages streaming events for one complete block (a non-streamed
/// upstream message, e.g. a converted Okr side query, re-encoded for a
/// streaming client). Stream consumers (stock OMP, the SDK accumulator) take
/// text, thinking, signatures and tool input only from deltas, so a start
/// event carries the empty native shell and the content follows as deltas.
/// Tool input is the exact JSON text of the block's `input` member.
fn anthropic_block_events(index: u32, block: &RawJson) -> Result<Vec<Value>, GatewayError> {
    #[derive(serde::Deserialize)]
    struct Input<'a> {
        #[serde(borrow, default)]
        input: Option<&'a serde_json::value::RawValue>,
    }
    let mut start: Value = block.parse().map_err(|_| invalid())?;
    let delta = |delta: Value| json!({"type":"content_block_delta","index":index,"delta":delta});
    let mut deltas = Vec::new();
    match start["type"].as_str() {
        Some("text") => {
            let text = start["text"].as_str().ok_or_else(invalid)?.to_owned();
            start["text"] = json!("");
            if !text.is_empty() { deltas.push(delta(json!({"type":"text_delta","text":text}))); }
            if let Some(citations) = start.get_mut("citations").map(Value::take) {
                start["citations"] = json!([]);
                for citation in citations.as_array().ok_or_else(invalid)? {
                    deltas.push(delta(json!({"type":"citations_delta","citation":citation})));
                }
            }
        }
        Some("thinking") => {
            let thinking = start["thinking"].as_str().ok_or_else(invalid)?.to_owned();
            let signature = start.get("signature").and_then(Value::as_str).map(str::to_owned);
            start["thinking"] = json!("");
            if signature.is_some() { start["signature"] = json!(""); }
            if !thinking.is_empty() { deltas.push(delta(json!({"type":"thinking_delta","thinking":thinking}))); }
            if let Some(signature) = signature { deltas.push(delta(json!({"type":"signature_delta","signature":signature}))); }
        }
        Some("tool_use" | "server_tool_use" | "mcp_tool_use") => {
            let input: Input<'_> = serde_json::from_str(block.get()).map_err(|_| invalid())?;
            let input = input.input.ok_or_else(invalid)?.get();
            start["input"] = json!({});
            // An empty input object stays the start's `{}` (no fragment).
            if input != "{}" { deltas.push(delta(json!({"type":"input_json_delta","partial_json":input}))); }
        }
        // redacted_thinking and server tool results arrive whole in the start.
        _ => {}
    }
    let mut out = Vec::with_capacity(deltas.len() + 2);
    out.push(json!({"type":"content_block_start","index":index,"content_block":start}));
    out.extend(deltas);
    out.push(json!({"type":"content_block_stop","index":index}));
    Ok(out)
}

#[derive(Debug)]
pub struct StreamEncoder {
    protocol: WireProtocol,
    transport: StreamTransport,
    terminal: bool,
    started: bool,
    response_id: Option<String>,
    model: String,
    blocks: BTreeMap<u32, &'static str>,
    tool_indices: BTreeMap<u32, u32>,
    args: BTreeMap<u32, String>,
    tool_names: BTreeMap<u32, (String, String)>,
    usage: UsageReport,
    native_metadata: Value,
    assembler: Option<ResponseAssembler>,
    sequence: u64,
    response_items: BTreeMap<u32, Value>,
    response_closed: BTreeSet<u32>,
    response_ids: BTreeMap<u32, String>,
}
impl StreamEncoder {
    pub fn new(protocol: WireProtocol, transport: StreamTransport) -> Self {
        Self {
            protocol,
            transport,
            terminal: false,
            started: false,
            response_id: None,
            model: String::new(),
            blocks: BTreeMap::new(),
            tool_indices: BTreeMap::new(),
            args: BTreeMap::new(),
            tool_names: BTreeMap::new(),
            usage: UsageReport::default(),
            native_metadata: Value::Null,
            assembler: Some(ResponseAssembler::default()),
            sequence: 0,
            response_items: BTreeMap::new(),
            response_closed: BTreeSet::new(),
            response_ids: BTreeMap::new(),
        }
    }
    /// Observe a complete native frame without changing its bytes or content.
    /// Responses passthrough and gateway-generated terminal errors share this
    /// sequence cursor; native regressions/identity changes remain failures.
    pub fn observe_raw(&mut self, bytes: &[u8]) -> Result<(), GatewayError> {
        if !matches!(self.protocol, WireProtocol::OpenAiResponses | WireProtocol::CodexResponses) {
            return Ok(());
        }
        if self.terminal {
            return Err(invalid());
        }
        let data = if self.transport == StreamTransport::WebSocket {
            std::borrow::Cow::Borrowed(bytes)
        } else {
            let mut data = None;
            for line in bytes.split(|byte| matches!(byte, b'\r' | b'\n')) {
                if let Some(line) = line.strip_prefix(b"data:") {
                    let line = line.strip_prefix(b" ").unwrap_or(line);
                    match &mut data {
                        None => data = Some(std::borrow::Cow::Borrowed(line)),
                        Some(data) => {
                            let data = data.to_mut();
                            data.push(b'\n');
                            data.extend_from_slice(line);
                        }
                    }
                }
            }
            let Some(data) = data else { return Ok(()); };
            data
        };
        #[derive(serde::Deserialize)]
        struct Response<'a> {
            #[serde(borrow)]
            id: Option<std::borrow::Cow<'a, str>>,
        }
        #[derive(serde::Deserialize)]
        struct Envelope<'a> {
            #[serde(rename = "type", borrow)]
            kind: std::borrow::Cow<'a, str>,
            sequence_number: Option<u64>,
            #[serde(borrow)]
            response: Option<Response<'a>>,
        }
        let envelope: Envelope<'_> = serde_json::from_slice(&data).map_err(|_| invalid())?;
        if let Some(id) = envelope.response.and_then(|response| response.id).filter(|id| !id.is_empty()) {
            match &self.response_id {
                Some(previous) if previous != id.as_ref() => return Err(invalid()),
                None => self.response_id = Some(id.into_owned()),
                _ => {}
            }
        }
        if let Some(sequence) = envelope.sequence_number {
            if sequence < self.sequence.saturating_sub(1) {
                return Err(invalid());
            }
            self.sequence = sequence.checked_add(1).ok_or_else(invalid)?;
        }
        self.terminal = matches!(envelope.kind.as_ref(), "response.completed" | "response.done" | "response.incomplete" | "response.failed" | "error");
        Ok(())
    }

    fn frame(&mut self, mut value: Value) -> Bytes {
        if matches!(
            self.protocol,
            WireProtocol::OpenAiResponses | WireProtocol::CodexResponses
        ) {
            value["sequence_number"] = json!(self.sequence);
            self.sequence += 1;
        }
        if self.transport == StreamTransport::WebSocket {
            Bytes::from(value.to_string())
        } else {
            let event = if self.protocol == WireProtocol::AnthropicMessages
                || matches!(
                    self.protocol,
                    WireProtocol::OpenAiResponses | WireProtocol::CodexResponses
                ) {
                value["type"]
                    .as_str()
                    .map(|s| format!("event: {s}\n"))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            Bytes::from(format!("{event}data: {value}\n\n"))
        }
    }
    pub fn encode(&mut self, event: &StreamEvent) -> Result<Vec<Bytes>, GatewayError> {
        if self.terminal {
            return Err(invalid());
        }
        if self.transport == StreamTransport::WebSocket
            && !matches!(
                self.protocol,
                WireProtocol::OpenAiResponses | WireProtocol::CodexResponses
            )
        {
            return Err(unsupported(&self.model, "WebSocket target protocol"));
        }
        if let StreamEvent::NativeProgress { protocol, raw } = event {
            if *protocol == WireProtocol::AnthropicMessages {
                if let Some(assembler) = self.assembler.as_mut() { assembler.push(event)?; }
                super::response::merge_anthropic_metadata(&mut self.native_metadata, raw.parse().map_err(|_| invalid())?);
                return Ok(Vec::new());
            }
            let responses = |protocol| {
                matches!(
                    protocol,
                    WireProtocol::OpenAiResponses | WireProtocol::CodexResponses
                )
            };
            return if *protocol == self.protocol
                || (responses(*protocol) && responses(self.protocol))
            {
                Ok(vec![self.frame(raw.parse().map_err(|_| invalid())?)])
            } else {
                Ok(Vec::new())
            };
        }
        if let StreamEvent::Keepalive = event {
            return Ok(vec![if self.transport == StreamTransport::Sse {
                Bytes::from_static(b": keepalive\n\n")
            } else {
                // A gateway heartbeat is not an upstream response event. Giving
                // it a sequence would collide with the next lossless raw frame.
                Bytes::from_static(b"{\"type\":\"ping\"}")
            }]);
        }
        if let StreamEvent::Error(error) = event {
            self.terminal = true;
            let (_, body) = super::encode_error(self.protocol, error);
            let mut value: Value =
                serde_json::from_slice(&body).map_err(|_| GatewayError::Internal)?;
            value["type"] = json!("error");
            return Ok(vec![self.frame(value)]);
        }
        if let StreamEvent::ContentBlockId {
            index,
            protocol,
            id,
        } = event
        {
            let responses = |protocol| {
                matches!(
                    protocol,
                    WireProtocol::OpenAiResponses | WireProtocol::CodexResponses
                )
            };
            if responses(self.protocol) && responses(*protocol) {
                if self.blocks.contains_key(index) || self.response_ids.contains_key(index) {
                    return Err(invalid());
                }
                self.response_ids.insert(*index, id.clone());
            }
            return Ok(Vec::new());
        }
        if let StreamEvent::ContentBlock {
            index,
            content:
                ContentPart::ProviderNative {
                    protocol: WireProtocol::OpenAiResponses,
                    raw,
                },
        } = event
            && matches!(
                self.protocol,
                WireProtocol::OpenAiChat | WireProtocol::AnthropicMessages
            )
        {
            let mut fields = super::request::object(raw)?;
            let kind: Option<String> = super::request::take(&mut fields, "type")?;
            if kind.as_deref() == Some("function_call") {
                let status: Option<String> = super::request::take(&mut fields, "status")?;
                if status
                    .as_deref()
                    .is_some_and(|status| status != "completed")
                {
                    return Err(unsupported(&self.model, "incomplete native tool item"));
                }
                fields.remove("id");
                let id: String = super::request::required(&mut fields, "call_id")?;
                let name: String = super::request::required(&mut fields, "name")?;
                let arguments: String = super::request::required(&mut fields, "arguments")?;
                if !fields.is_empty() {
                    return Err(unsupported(&self.model, "native tool item metadata"));
                }
                let final_args: Value = serde_json::from_str(&arguments).map_err(|_| invalid())?;
                if let Some(previous) = self.assembler.as_ref().and_then(|a| a.content(*index)) {
                    if let ContentPart::ToolCall {
                        id: prior_id,
                        name: prior_name,
                        arguments: prior_args,
                    } = previous
                        && *prior_id == id
                        && *prior_name == name
                        && prior_args.parse::<Value>().map_err(|_| invalid())? == final_args
                    {
                        return Ok(Vec::new());
                    }
                    return Err(unsupported(
                        &self.model,
                        "replacing an already emitted tool call",
                    ));
                }
                let mut frames = self.encode(&StreamEvent::ToolCallStart {
                    index: *index,
                    id,
                    name,
                })?;
                frames.extend(self.encode(&StreamEvent::ToolCallArgsDelta {
                    index: *index,
                    json_fragment: arguments,
                })?);
                frames.extend(self.encode(&StreamEvent::ToolCallEnd { index: *index })?);
                return Ok(frames);
            }
        }
        if matches!(event, StreamEvent::Stop(_)) && self.protocol != WireProtocol::AnthropicMessages {
            // A later authoritative update may clear a native-only value. Check
            // representability at completion, not against an obsolete partial.
            let metadata = super::response::anthropic_metadata(&self.native_metadata)?;
            super::response::check_native_metadata(self.protocol, metadata.as_ref())?;
        }
        if let StreamEvent::ContentBlock { index, content } = event
            && self.protocol == WireProtocol::AnthropicMessages {
            // Validate against the previously emitted content before replacing
            // the assembler snapshot. A native stream cannot retract its text.
            let values = self.content_block(*index, content)?;
            if let Some(assembler) = self.assembler.as_mut() { assembler.push(event)?; }
            return Ok(values.into_iter().map(|value| self.frame(value)).collect());
        }
        if let Some(assembler) = self.assembler.as_mut() {
            assembler.push(event)?;
        }
        if let StreamEvent::Start { response_id, model } = event {
            if self.started {
                return Err(invalid());
            }
            self.started = true;
            self.response_id = response_id.clone();
            self.model = model.clone();
        }
        if let StreamEvent::Usage(usage) = event {
            super::response::check_usage(self.protocol, *usage)?;
            self.usage = *usage;
        }
        if let StreamEvent::ContentBlock { index, content } = event {
            let values = self.content_block(*index, content)?;
            return Ok(values.into_iter().map(|value| self.frame(value)).collect());
        }
        let values = match self.protocol {
            WireProtocol::OpenAiChat => self.chat(event)?,
            WireProtocol::AnthropicMessages => self.anthropic(event)?,
            WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => {
                self.responses(event)?
            }
            WireProtocol::GeminiGenerate => self.gemini(event)?,
            _ => return Err(unsupported(&self.model, "Interactions stream")),
        };
        let mut frames: Vec<_> = values.into_iter().map(|v| self.frame(v)).collect();
        if event.is_terminal() {
            self.terminal = true;
            if self.protocol == WireProtocol::OpenAiChat {
                frames.push(Bytes::from_static(b"data: [DONE]\n\n"));
            }
        }
        Ok(frames)
    }
    fn content_block(
        &mut self,
        index: u32,
        content: &ContentPart,
    ) -> Result<Vec<Value>, GatewayError> {
        match self.protocol {
            WireProtocol::AnthropicMessages => {
                if self.blocks.contains_key(&index) {
                    if self.blocks.get(&index) == Some(&"text") {
                        let raw = super::anthropic::emit_parts(std::slice::from_ref(content))?.remove(0);
                        let block: Value = raw.parse().map_err(|_| invalid())?;
                        if block["type"] == "text" && block.as_object().is_some_and(|fields|
                            fields.keys().all(|key| matches!(key.as_str(), "type" | "text" | "citations"))) {
                            let previous = self.assembler.as_ref().and_then(|a| a.content(index));
                            if !matches!(previous, Some(ContentPart::Text { text, .. })
                                if block["text"].as_str() == Some(text.as_str())) {
                                return Err(unsupported(&self.model, "replacing already emitted Anthropic text"));
                            }
                            let mut frames = Vec::new();
                            if let Some(citations) = block.get("citations") {
                                for citation in citations.as_array().ok_or_else(invalid)? {
                                    frames.push(json!({"type":"content_block_delta","index":index,"delta":{"type":"citations_delta","citation":citation}}));
                                }
                            }
                            self.blocks.remove(&index);
                            frames.push(json!({"type":"content_block_stop","index":index}));
                            return Ok(frames);
                        }
                    }
                    return Err(unsupported(
                        &self.model,
                        "replacing an already emitted Anthropic block",
                    ));
                }
                let block = super::anthropic::emit_parts(std::slice::from_ref(content))?.remove(0);
                anthropic_block_events(index, &block)
            }
            WireProtocol::GeminiGenerate => {
                let parts =
                    super::gemini::emit_parts(std::slice::from_ref(content), &BTreeMap::new())?;
                Ok(vec![
                    json!({"responseId":self.response_id,"modelVersion":self.model,"candidates":[{"index":0,"content":{"role":"model","parts":parts}}]}),
                ])
            }
            WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => {
                let item = self.response_item(index, content)?;
                let mut out = Vec::new();
                if item["type"] == "function_call" {
                    self.args.remove(&index);
                    self.tool_names.remove(&index);
                }
                if let std::collections::btree_map::Entry::Vacant(entry) = self.blocks.entry(index)
                {
                    entry.insert("complete");
                    out.push(json!({"type":"response.output_item.added","output_index":index,"item":item}));
                    if let ContentPart::Text { text, .. } = content {
                        out.push(json!({"type":"response.output_text.delta","output_index":index,"content_index":0,"delta":text}));
                    }
                }
                self.close_response_item(index, item, &mut out)?;
                Ok(out)
            }
            _ => Err(unsupported(&self.model, "complete native stream block")),
        }
    }
    fn chat(&mut self, event: &StreamEvent) -> Result<Vec<Value>, GatewayError> {
        let (delta, finish) = match event {
            StreamEvent::Start { .. } => (json!({"role":"assistant"}), Value::Null),
            StreamEvent::TextDelta { text, .. } => (json!({"content":text}), Value::Null),
            StreamEvent::ReasoningDelta { text, .. } => {
                (json!({"reasoning_content":text}), Value::Null)
            }
            StreamEvent::ToolCallStart { index, id, name } => {
                let next = self.tool_indices.len() as u32;
                self.tool_indices.insert(*index, next);
                (
                    json!({"tool_calls":[{"index":next,"id":id,"type":"function","function":{"name":name,"arguments":""}}]}),
                    Value::Null,
                )
            }
            StreamEvent::ToolCallArgsDelta {
                index,
                json_fragment,
            } => {
                let wire = self.tool_indices.get(index).ok_or_else(invalid)?;
                (
                    json!({"tool_calls":[{"index":wire,"function":{"arguments":json_fragment}}]}),
                    Value::Null,
                )
            }
            StreamEvent::ToolCallEnd { .. } => return Ok(Vec::new()),
            StreamEvent::Usage(usage) => {
                return Ok(vec![
                    json!({"id":self.response_id,"object":"chat.completion.chunk","model":self.model,"choices":[],"usage":emit_usage(self.protocol,*usage)}),
                ]);
            }
            StreamEvent::Stop(reason) => (json!({}), json!(stop_name(self.protocol, *reason)?)),
            _ => return Err(unsupported(&self.model, "Chat stream feature")),
        };
        Ok(vec![
            json!({"id":self.response_id,"object":"chat.completion.chunk","model":self.model,"choices":[{"index":0,"delta":delta,"finish_reason":finish}]}),
        ])
    }
    fn anthropic(&mut self, event: &StreamEvent) -> Result<Vec<Value>, GatewayError> {
        let mut out = Vec::new();
        match event{
            StreamEvent::Start{..}=>{
                let mut message=json!({"id":self.response_id,"type":"message","role":"assistant","model":self.model,"content":[],"stop_reason":null,"usage":{}});
                if self.native_metadata.is_object() { super::response::merge_native(&mut message, self.native_metadata.clone()); }
                out.push(json!({"type":"message_start","message":message}));
            },
            StreamEvent::TextDelta{index,text}|StreamEvent::ReasoningDelta{index,text}=>{
                let reasoning=matches!(event,StreamEvent::ReasoningDelta{..});let kind=if reasoning{"thinking"}else{"text"};
                if let Some(existing)=self.blocks.get(index){if *existing!=kind{return Err(invalid());}}else{self.blocks.insert(*index,kind);out.push(json!({"type":"content_block_start","index":index,"content_block":{"type":kind,kind:""}}));}
                out.push(json!({"type":"content_block_delta","index":index,"delta":{"type":if reasoning{"thinking_delta"}else{"text_delta"},kind:text}}));
            }
            StreamEvent::ReasoningSignature{index,sig}=>{if self.blocks.get(index)!=Some(&"thinking"){return Err(invalid());}out.push(json!({"type":"content_block_delta","index":index,"delta":{"type":"signature_delta","signature":sig.value}}));}
            StreamEvent::ToolCallStart{index,id,name}=>{if self.blocks.insert(*index,"tool_use").is_some(){return Err(invalid());}out.push(json!({"type":"content_block_start","index":index,"content_block":{"type":"tool_use","id":id,"name":name,"input":{}}}));}
            StreamEvent::ToolCallArgsDelta{index,json_fragment}=>out.push(json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":json_fragment}})),
            StreamEvent::ToolCallEnd{index}=>{self.blocks.remove(index);out.push(json!({"type":"content_block_stop","index":index}));},
            StreamEvent::Usage(_)=>{},
            StreamEvent::Stop(reason)=>{
                for index in self.blocks.keys(){out.push(json!({"type":"content_block_stop","index":index}));}self.blocks.clear();
                let mut delta=json!({"stop_reason":stop_name(self.protocol,*reason)?,"stop_sequence":null});
                let mut usage=emit_usage(self.protocol,self.usage);
                if let Value::Object(fields)=std::mem::take(&mut self.native_metadata) {
                    for (key,value) in fields {
                        if key=="usage" { super::response::merge_native(&mut usage,value); }
                        else { delta[key]=value; }
                    }
                }
                out.push(json!({"type":"message_delta","delta":delta,"usage":usage}));out.push(json!({"type":"message_stop"}));
            }
            _=>return Err(unsupported(&self.model,"Anthropic stream feature")),
        }
        Ok(out)
    }
    fn response_id_for(&self, index: u32) -> Value {
        self.response_ids
            .get(&index)
            .map_or_else(|| json!(format!("item_{index}")), |id| json!(id))
    }
    fn response_item(&self, index: u32, content: &ContentPart) -> Result<Value, GatewayError> {
        let mut request = super::request::empty(self.model.clone());
        request.messages.push(Message {
            role: Role::Assistant,
            content: vec![content.clone()],
        });
        let encoded = super::openai_responses::emit_request(&request)?;
        let mut value: Value =
            serde_json::from_slice(&encoded).map_err(|_| GatewayError::Internal)?;
        let mut item = value["input"][0].take();
        if !matches!(content, ContentPart::ProviderNative { .. }) {
            if item.get("id").is_none() {
                item["id"] = self.response_id_for(index);
            }
            if item["type"] != "reasoning" {
                item["status"] = json!("completed");
            }
        }
        Ok(item)
    }

    fn close_response_item(
        &mut self,
        index: u32,
        item: Value,
        out: &mut Vec<Value>,
    ) -> Result<(), GatewayError> {
        if !self.response_closed.insert(index) {
            return Err(invalid());
        }
        if item["type"] == "message" {
            if let Some(parts) = item["content"].as_array() {
                for (part_index, part) in parts.iter().enumerate() {
                    if part["type"] == "output_text" {
                        out.push(json!({"type":"response.output_text.done","output_index":index,"content_index":part_index,"item_id":item["id"],"text":part["text"]}));
                    }
                    out.push(json!({"type":"response.content_part.done","output_index":index,"content_index":part_index,"item_id":item["id"],"part":part}));
                }
            }
        } else if item["type"] == "reasoning"
            && let Some(parts) = item["summary"].as_array()
        {
            for (part_index, part) in parts.iter().enumerate() {
                out.push(json!({"type":"response.reasoning_summary_text.done","output_index":index,"summary_index":part_index,"item_id":item["id"],"text":part["text"]}));
                out.push(json!({"type":"response.reasoning_summary_part.done","output_index":index,"summary_index":part_index,"item_id":item["id"],"part":part}));
            }
        }
        out.push(json!({"type":"response.output_item.done","output_index":index,"item":item}));
        self.response_items.insert(index, item);
        Ok(())
    }

    fn responses(&mut self, event: &StreamEvent) -> Result<Vec<Value>, GatewayError> {
        let mut out = Vec::new();
        match event{
            StreamEvent::Start{..}=>out.push(json!({"type":"response.created","response":{"id":self.response_id,"model":self.model,"object":"response","status":"in_progress","output":[]}})),
            StreamEvent::TextDelta{index,text}|StreamEvent::ReasoningDelta{index,text}=>{
                let reasoning=matches!(event,StreamEvent::ReasoningDelta{..});let kind=if reasoning{"reasoning"}else{"message"};
                if let Some(existing)=self.blocks.get(index){if *existing!=kind{return Err(invalid());}}else{
                    self.blocks.insert(*index,kind);
                    let id = self.response_id_for(*index);
                    let item=if reasoning{json!({"id":id,"type":"reasoning","summary":[]})}else{json!({"id":id,"type":"message","role":"assistant","content":[]})};
                    out.push(json!({"type":"response.output_item.added","output_index":index,"item":item}));
                    out.push(if reasoning{json!({"type":"response.reasoning_summary_part.added","output_index":index,"summary_index":0,"part":{"type":"summary_text","text":""}})}else{json!({"type":"response.content_part.added","output_index":index,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}})});
                }
                out.push(json!({"type":if reasoning{"response.reasoning_summary_text.delta"}else{"response.output_text.delta"},"output_index":index,"content_index":0,"summary_index":0,"item_id":self.response_id_for(*index),"delta":text}));
            }
            StreamEvent::ToolCallStart{index,id,name}=>{self.blocks.insert(*index,"function_call");self.args.insert(*index,String::new());self.tool_names.insert(*index,(id.clone(),name.clone()));out.push(json!({"type":"response.output_item.added","output_index":index,"item":{"type":"function_call","id":self.response_id_for(*index),"status":"in_progress","call_id":id,"name":name,"arguments":""}}));}
            StreamEvent::ToolCallArgsDelta{index,json_fragment}=>{self.args.get_mut(index).ok_or_else(invalid)?.push_str(json_fragment);out.push(json!({"type":"response.function_call_arguments.delta","output_index":index,"item_id":self.response_id_for(*index),"delta":json_fragment}));}
            StreamEvent::ToolCallEnd{index}=>{let args=self.args.remove(index).ok_or_else(invalid)?;self.tool_names.remove(index).ok_or_else(invalid)?;out.push(json!({"type":"response.function_call_arguments.done","output_index":index,"item_id":self.response_id_for(*index),"arguments":args}));}
            StreamEvent::Usage(_)=>{},
            StreamEvent::Stop(reason)=>{
                let indices: Vec<_> = self.blocks.keys().filter(|index| !self.response_closed.contains(index)).copied().collect();
                for index in indices {
                    let content = self.assembler.as_ref().and_then(|a| a.content(index)).ok_or_else(invalid)?;
                    let item = self.response_item(index, content)?;
                    self.close_response_item(index, item, &mut out)?;
                }
                let response=self.assembler.take().ok_or_else(invalid)?.finish()?;let bytes=super::response::emit_response(self.protocol,&response)?;let mut response:Value=serde_json::from_slice(&bytes).map_err(|_|GatewayError::Internal)?;
                response["output"] = Value::Array(std::mem::take(&mut self.response_items).into_values().collect());
                out.push(json!({"type":if matches!(reason,StopReason::MaxTokens|StopReason::ContentFilter){"response.incomplete"}else{"response.completed"},"response":response}));
            }
            _=>return Err(unsupported(&self.model,"Responses stream feature")),
        }
        Ok(out)
    }
    fn gemini(&mut self, event: &StreamEvent) -> Result<Vec<Value>, GatewayError> {
        let mut candidate = json!({"index":0});
        match event {
            StreamEvent::Start { .. } => return Ok(Vec::new()),
            StreamEvent::TextDelta { text, .. } => {
                candidate["content"] = json!({"role":"model","parts":[{"text":text}]})
            }
            StreamEvent::ReasoningDelta { text, .. } => {
                candidate["content"] =
                    json!({"role":"model","parts":[{"text":text,"thought":true}]})
            }
            StreamEvent::ReasoningSignature { sig, .. } => {
                candidate["content"] = json!({"role":"model","parts":[{"text":"","thought":true,"thoughtSignature":sig.value}]})
            }
            StreamEvent::ToolCallStart { index, id, name } => {
                self.args.insert(*index, String::new());
                self.tool_names.insert(*index, (id.clone(), name.clone()));
                return Ok(Vec::new());
            }
            StreamEvent::ToolCallArgsDelta {
                index,
                json_fragment,
            } => {
                self.args
                    .get_mut(index)
                    .ok_or_else(invalid)?
                    .push_str(json_fragment);
                return Ok(Vec::new());
            }
            StreamEvent::ToolCallEnd { index } => {
                let args = self.args.remove(index).ok_or_else(invalid)?;
                let (id, name) = self.tool_names.remove(index).ok_or_else(invalid)?;
                let args: Value = serde_json::from_str(if args.is_empty() { "{}" } else { &args })
                    .map_err(|_| invalid())?;
                candidate["content"] = json!({"role":"model","parts":[{"functionCall":{"id":id,"name":name,"args":args}}]});
            }
            StreamEvent::Usage(_) => return Ok(Vec::new()),
            StreamEvent::Stop(reason) => {
                candidate["finishReason"] = json!(stop_name(self.protocol, *reason)?);
                return Ok(vec![
                    json!({"responseId":self.response_id,"modelVersion":self.model,"candidates":[candidate],"usageMetadata":emit_usage(self.protocol,self.usage)}),
                ]);
            }
            _ => return Err(unsupported(&self.model, "Gemini stream feature")),
        }
        Ok(vec![
            json!({"responseId":self.response_id,"modelVersion":self.model,"candidates":[candidate]}),
        ])
    }
}
