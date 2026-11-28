//! Non-stream response codecs and deterministic event assembly.
use super::request::raw;
use super::{invalid, unsupported};
use crate::canonical::*;
use bytes::Bytes;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalResponse {
    pub response_id: Option<String>,
    pub model: String,
    pub content: Vec<ContentPart>,
    pub usage: UsageReport,
    pub stop: StopReason,
    /// Anthropic response fields without a canonical representation. These are
    /// preserved for native egress and rejected, never dropped, in translation.
    pub native_metadata: Option<RawJson>,
}
#[derive(Debug, Default)]
pub struct ResponseAssembler {
    response_id: Option<String>,
    model: String,
    started: bool,
    content: BTreeMap<u32, ContentPart>,
    arguments: BTreeMap<u32, String>,
    closed: BTreeSet<u32>,
    usage: UsageReport,
    native_metadata: Value,
    terminal: Option<Result<StopReason, GatewayError>>,
}
impl ResponseAssembler {
    pub(crate) fn content(&self, index: u32) -> Option<&ContentPart> {
        self.content.get(&index)
    }
    pub fn push(&mut self, event: &StreamEvent) -> Result<(), GatewayError> {
        if self.terminal.is_some() {
            return Err(invalid());
        }
        match event {
            StreamEvent::Start { response_id, model } => {
                if self.started {
                    return Err(invalid());
                }
                self.started = true;
                self.response_id = response_id.clone();
                self.model = model.clone();
            }
            StreamEvent::TextDelta { index, text } => {
                let part = self
                    .content
                    .entry(*index)
                    .or_insert_with(|| ContentPart::Text {
                        text: String::new(),
                        cache: None,
                    });
                if let ContentPart::Text { text: buffer, .. } = part {
                    buffer.push_str(text);
                } else {
                    return Err(invalid());
                }
            }
            StreamEvent::ReasoningDelta { index, text } => {
                let part = self
                    .content
                    .entry(*index)
                    .or_insert_with(|| ContentPart::Reasoning {
                        text: Some(String::new()),
                        signature: None,
                        encrypted: None,
                        redacted: false,
                    });
                if let ContentPart::Reasoning {
                    text: Some(buffer), ..
                } = part
                {
                    buffer.push_str(text);
                } else {
                    return Err(invalid());
                }
            }
            StreamEvent::ReasoningSignature { index, sig } => {
                let part = self
                    .content
                    .entry(*index)
                    .or_insert_with(|| ContentPart::Reasoning {
                        text: Some(String::new()),
                        signature: None,
                        encrypted: None,
                        redacted: false,
                    });
                if let ContentPart::Reasoning { signature, .. } = part {
                    *signature = Some(sig.clone());
                } else {
                    return Err(invalid());
                }
            }
            StreamEvent::ToolCallStart { index, id, name } => {
                if self.content.contains_key(index) {
                    return Err(invalid());
                }
                self.content.insert(
                    *index,
                    ContentPart::ToolCall {
                        id: id.clone(),
                        name: name.clone(),
                        arguments: raw(&json!({}))?,
                    },
                );
                self.arguments.insert(*index, String::new());
            }
            StreamEvent::ToolCallArgsDelta {
                index,
                json_fragment,
            } => {
                let args = self.arguments.get_mut(index).ok_or_else(invalid)?;
                if args.len() + json_fragment.len() > 32 * 1024 * 1024 {
                    return Err(GatewayError::PayloadTooLarge {
                        limit: 32 * 1024 * 1024,
                    });
                }
                args.push_str(json_fragment);
            }
            StreamEvent::ToolCallEnd { index } => {
                let args = self.arguments.remove(index).ok_or_else(invalid)?;
                let args = RawJson::from_string(if args.is_empty() { "{}".into() } else { args })
                    .map_err(|_| invalid())?;
                if let Some(ContentPart::ToolCall { arguments, .. }) = self.content.get_mut(index) {
                    *arguments = args;
                } else {
                    return Err(invalid());
                }
                self.closed.insert(*index);
            }
            StreamEvent::ImageOutput { index, media } => {
                if media.revised_prompt.is_some() {
                    return Err(unsupported(&self.model, "generated image revised prompt"));
                }
                if self
                    .content
                    .insert(
                        *index,
                        ContentPart::Image {
                            source: media.source.clone(),
                            detail: None,
                        },
                    )
                    .is_some()
                {
                    return Err(invalid());
                }
            }
            StreamEvent::ContentBlock { index, content } => {
                self.arguments.remove(index);
                if matches!(content, ContentPart::ToolCall { .. }) {
                    self.closed.insert(*index);
                }
                self.content.insert(*index, content.clone());
            }
            StreamEvent::NativeProgress { protocol: WireProtocol::AnthropicMessages, raw } => {
                merge_anthropic_metadata(&mut self.native_metadata, raw.parse().map_err(|_| invalid())?);
            }
            StreamEvent::Usage(usage) => self.usage = *usage,
            StreamEvent::Stop(reason) => {
                if !self.arguments.is_empty() {
                    return Err(invalid());
                }
                self.terminal = Some(Ok(*reason));
            }
            StreamEvent::Error(error) => self.terminal = Some(Err(error.clone())),
            StreamEvent::Keepalive
            | StreamEvent::ContentBlockId { .. }
            | StreamEvent::NativeProgress { .. } => {}
        }
        Ok(())
    }
    pub fn finish(self) -> Result<CanonicalResponse, GatewayError> {
        let stop = self.terminal.ok_or(GatewayError::Interrupted)??;
        Ok(CanonicalResponse {
            response_id: self.response_id,
            model: self.model,
            content: self.content.into_values().collect(),
            usage: self.usage,
            stop,
            native_metadata: metadata_raw(self.native_metadata)?,
        })
    }
}

/// Keep only fields not already represented by canonical content/counters.
/// Filtering is for complete snapshots, not partial updates: a represented
/// value can supersede a previously retained native value at the same path.
pub(crate) fn anthropic_metadata(value: &Value) -> Result<Option<RawJson>, GatewayError> {
    let mut metadata = anthropic_metadata_fields(value);
    retain_anthropic_metadata(&mut metadata);
    metadata_raw(metadata)
}

/// NativeProgress carries partial updates, including explicit nulls and known
/// counters that may clear older metadata. It never carries message content.
pub(crate) fn anthropic_metadata_update(value: &Value) -> Result<Option<RawJson>, GatewayError> {
    metadata_raw(anthropic_metadata_fields(value))
}

fn anthropic_metadata_fields(value: &Value) -> Value {
    let mut metadata = serde_json::Map::new();
    if let Some(fields) = value.as_object() {
        for (key, value) in fields {
            if !matches!(key.as_str(), "id" | "model" | "type" | "role" | "content")
                && !(key == "stop_reason" && !value.is_string()) {
                metadata.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(metadata)
}

pub(crate) fn merge_anthropic_metadata(target: &mut Value, mut update: Value) {
    // Non-string stop reasons are absent, not a terminal override or a reset
    // of a previously observed string reason.
    if !update["stop_reason"].is_string() {
        if let Some(fields) = update.as_object_mut() { fields.remove("stop_reason"); }
    }
    merge_native(target, update);
    retain_anthropic_metadata(target);
}

fn retain_anthropic_metadata(value: &mut Value) {
    let Some(fields) = value.as_object_mut() else { return; };
    fields.retain(|key, value| match key.as_str() {
        "id" | "model" | "type" | "role" | "content" => false,
        "stop_reason" => value.is_string() && !matches!(value.as_str(),
            Some("end_turn" | "max_tokens" | "tool_use" | "stop_sequence" | "pause_turn" | "refusal")),
        "stop_sequence" => !value.is_null(),
        "usage" => {
            let Some(usage) = value.as_object_mut() else { return false; };
            usage.retain(|key, value| {
                let known: &[&str] = match key.as_str() {
                    "input_tokens" | "output_tokens" | "thinking_tokens"
                    | "cache_read_input_tokens" | "cache_creation_input_tokens" => return false,
                    "cache_creation" => &["ephemeral_5m_input_tokens", "ephemeral_1h_input_tokens"],
                    "server_tool_use" => &["web_search_requests"],
                    _ => return true,
                };
                if let Some(nested) = value.as_object_mut() {
                    nested.retain(|key, _| !known.contains(&key.as_str()));
                    !nested.is_empty()
                } else { true }
            });
            !usage.is_empty()
        }
        _ => true,
    });
}
fn metadata_raw(value: Value) -> Result<Option<RawJson>, GatewayError> {
    if value.is_null() || value.as_object().is_some_and(|o| o.is_empty()) { Ok(None) }
    else { raw(&value).map(Some) }
}
pub(crate) fn merge_native(target: &mut Value, update: Value) {
    match (target, update) {
        (Value::Object(target), Value::Object(update)) => {
            for (key, value) in update {
                if let Some(previous) = target.get_mut(&key) { merge_native(previous, value); }
                else { target.insert(key, value); }
            }
        }
        (target, update) => *target = update,
    }
}
pub(crate) fn check_native_metadata(protocol: WireProtocol, metadata: Option<&RawJson>) -> Result<(), GatewayError> {
    if let Some(metadata) = metadata {
        let fields: serde_json::Map<String, Value> = metadata.parse().map_err(|_| invalid())?;
        if fields.iter().any(|(key, value)| match key.as_str() {
            "stop_sequence" => protocol != WireProtocol::OpenAiChat || !value.is_string(),
            "stop_reason" => value.as_str().and_then(|value| stop(value).ok())
                .and_then(|reason| stop_name(protocol, reason).ok()).is_none(),
            _ => true,
        }) {
            return Err(unsupported("", "Anthropic response metadata"));
        }
    }
    Ok(())
}
pub(crate) fn stop(value: &str) -> Result<StopReason, GatewayError> {
    match value {
        "stop" | "end_turn" | "STOP" | "completed" => Ok(StopReason::EndTurn),
        "length" | "max_tokens" | "MAX_TOKENS" | "model_context_window_exceeded" => Ok(StopReason::MaxTokens),
        "tool_calls" | "tool_use" => Ok(StopReason::ToolUse),
        "stop_sequence" => Ok(StopReason::StopSequence),
        "content_filter" | "SAFETY" | "RECITATION" | "PROHIBITED_CONTENT" => {
            Ok(StopReason::ContentFilter)
        }
        "refusal" | "sensitive" => Ok(StopReason::Refusal),
        "pause_turn" => Ok(StopReason::PauseTurn),
        _ => Err(unsupported("", "unknown stream stop reason")),
    }
}
pub(crate) fn stop_name(
    protocol: WireProtocol,
    stop: StopReason,
) -> Result<&'static str, GatewayError> {
    let value = match protocol {
        WireProtocol::OpenAiChat => match stop {
            StopReason::EndTurn | StopReason::StopSequence => "stop",
            StopReason::MaxTokens => "length",
            StopReason::ToolUse => "tool_calls",
            StopReason::ContentFilter => "content_filter",
            _ => return Err(unsupported("", "Chat stop reason")),
        },
        WireProtocol::AnthropicMessages => match stop {
            StopReason::EndTurn => "end_turn",
            StopReason::MaxTokens => "max_tokens",
            StopReason::ToolUse => "tool_use",
            StopReason::StopSequence => "stop_sequence",
            StopReason::PauseTurn => "pause_turn",
            // Messages has no content_filter stop; OMP 18.8.2 treats refusal
            // as an error, while unknown wire reasons degrade to success.
            StopReason::ContentFilter | StopReason::Refusal => "refusal",
        },
        WireProtocol::GeminiGenerate => match stop {
            StopReason::EndTurn | StopReason::ToolUse => "STOP",
            StopReason::MaxTokens => "MAX_TOKENS",
            StopReason::ContentFilter => "SAFETY",
            _ => return Err(unsupported("", "Gemini stop reason")),
        },
        WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => match stop {
            StopReason::EndTurn | StopReason::ToolUse => "completed",
            StopReason::MaxTokens | StopReason::ContentFilter => "incomplete",
            _ => return Err(unsupported("", "Responses stop reason")),
        },
        _ => return Err(unsupported("", "Interactions response")),
    };
    Ok(value)
}
fn count(value: &Value, key: &str) -> Count {
    value
        .pointer(key)
        .and_then(Value::as_u64)
        .map(Count::Reported)
        .unwrap_or_default()
}
/// Preserve missing usage as Unknown. Normalized input excludes cache reads.
pub(crate) fn usage(protocol: WireProtocol, value: &Value, previous: UsageReport) -> UsageReport {
    let mut report = UsageReport::default();
    match protocol {
        WireProtocol::OpenAiChat | WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => {
            let chat = protocol == WireProtocol::OpenAiChat;
            report.input = count(
                value,
                if chat {
                    "/prompt_tokens"
                } else {
                    "/input_tokens"
                },
            );
            report.output = count(
                value,
                if chat {
                    "/completion_tokens"
                } else {
                    "/output_tokens"
                },
            );
            report.cache_read = count(
                value,
                if chat {
                    "/prompt_tokens_details/cached_tokens"
                } else {
                    "/input_tokens_details/cached_tokens"
                },
            );
            report.reasoning = count(
                value,
                if chat {
                    "/completion_tokens_details/reasoning_tokens"
                } else {
                    "/output_tokens_details/reasoning_tokens"
                },
            );
            if let (Count::Reported(total), Count::Reported(cache)) =
                (report.input, report.cache_read)
            {
                report.input = Count::Reported(total.saturating_sub(cache));
            }
        }
        WireProtocol::AnthropicMessages => {
            report.input = count(value, "/input_tokens");
            report.output = count(value, "/output_tokens");
            report.reasoning = count(value, "/thinking_tokens");
            report.cache_read = count(value, "/cache_read_input_tokens");
            report.cache_write = count(value, "/cache_creation_input_tokens");
            report.cache_write_5m = count(value, "/cache_creation/ephemeral_5m_input_tokens");
            report.cache_write_1h = count(value, "/cache_creation/ephemeral_1h_input_tokens");
            report.web_search_calls = count(value, "/server_tool_use/web_search_requests");
        }
        WireProtocol::GeminiGenerate => {
            report.input = count(value, "/promptTokenCount");
            report.output = count(value, "/candidatesTokenCount");
            report.cache_read = count(value, "/cachedContentTokenCount");
            report.reasoning = count(value, "/thoughtsTokenCount");
            if let (Count::Reported(total), Count::Reported(cache)) =
                (report.input, report.cache_read)
            {
                report.input = Count::Reported(total.saturating_sub(cache));
            }
            if let (Count::Reported(output), Count::Reported(reasoning)) =
                (report.output, report.reasoning)
            {
                report.output = Count::Reported(output.saturating_add(reasoning));
            }
        }
        _ => {}
    }
    macro_rules! retain{($($field:ident),*)=>{$(if report.$field==Count::Unknown{report.$field=previous.$field;})*};}
    retain!(
        input,
        output,
        cache_read,
        cache_write,
        cache_write_5m,
        cache_write_1h,
        reasoning,
        images,
        web_search_calls
    );
    report
}
pub(crate) fn emit_usage(protocol: WireProtocol, report: UsageReport) -> Value {
    let mut out = serde_json::Map::new();
    let mut insert = |key: &str, count: Count| {
        if let Some(n) = count.value() {
            out.insert(key.into(), json!(n));
        }
    };
    match protocol {
        WireProtocol::OpenAiChat | WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => {
            let chat = protocol == WireProtocol::OpenAiChat;
            let input = report
                .input
                .value()
                .map(|v| v.saturating_add(report.cache_read.value().unwrap_or(0)));
            if let Some(input) = input {
                insert(
                    if chat {
                        "prompt_tokens"
                    } else {
                        "input_tokens"
                    },
                    Count::Reported(input),
                );
            }
            insert(
                if chat {
                    "completion_tokens"
                } else {
                    "output_tokens"
                },
                report.output,
            );
            if let (Some(input), Some(output)) = (input, report.output.value()) {
                insert(
                    "total_tokens",
                    Count::Reported(input.saturating_add(output)),
                );
            }
            if let Some(cache) = report.cache_read.value() {
                out.insert(
                    if chat {
                        "prompt_tokens_details"
                    } else {
                        "input_tokens_details"
                    }
                    .into(),
                    json!({"cached_tokens":cache}),
                );
            }
            if let Some(reasoning) = report.reasoning.value() {
                out.insert(
                    if chat {
                        "completion_tokens_details"
                    } else {
                        "output_tokens_details"
                    }
                    .into(),
                    json!({"reasoning_tokens":reasoning}),
                );
            }
        }
        WireProtocol::AnthropicMessages => {
            insert("input_tokens", report.input);
            insert("output_tokens", report.output);
            insert("thinking_tokens", report.reasoning);
            insert("cache_read_input_tokens", report.cache_read);
            let total = report.cache_write.value().or_else(|| {
                report
                    .cache_write_5m
                    .value()?
                    .checked_add(report.cache_write_1h.value()?)
            });
            if let Some(total) = total {
                out.insert("cache_creation_input_tokens".into(), json!(total));
            }
            if report.cache_write_5m.value().is_some() || report.cache_write_1h.value().is_some() {
                let mut cache = serde_json::Map::new();
                if let Some(n) = report.cache_write_5m.value() {
                    cache.insert("ephemeral_5m_input_tokens".into(), json!(n));
                }
                if let Some(n) = report.cache_write_1h.value() {
                    cache.insert("ephemeral_1h_input_tokens".into(), json!(n));
                }
                out.insert("cache_creation".into(), Value::Object(cache));
            }
            if let Some(n) = report.web_search_calls.value() {
                out.insert("server_tool_use".into(), json!({"web_search_requests":n}));
            }
        }
        WireProtocol::GeminiGenerate => {
            if let Some(input) = report.input.value() {
                insert(
                    "promptTokenCount",
                    Count::Reported(input.saturating_add(report.cache_read.value().unwrap_or(0))),
                );
            }
            if let Some(output) = report.output.value() {
                insert(
                    "candidatesTokenCount",
                    Count::Reported(output.saturating_sub(report.reasoning.value().unwrap_or(0))),
                );
            }
            insert("cachedContentTokenCount", report.cache_read);
            insert("thoughtsTokenCount", report.reasoning);
        }
        _ => {}
    }
    Value::Object(out)
}

/// One wire item occupies one stream index, including multi-part messages.
pub(crate) fn responses_item(item: RawJson, model: &str) -> Result<ContentPart, GatewayError> {
    let mut request = super::request::Object::new();
    super::request::put(
        &mut request,
        "model",
        if model.is_empty() { "unknown" } else { model },
    )?;
    super::request::put(&mut request, "input", std::slice::from_ref(&item))?;
    let parsed = super::openai_responses::parse_request(&super::request::encode(&request)?, None)?;
    let mut content: Vec<_> = parsed
        .messages
        .into_iter()
        .flat_map(|message| message.content)
        .collect();
    if content.len() == 1 && !matches!(content[0], ContentPart::ProviderNative { .. }) {
        Ok(content.remove(0))
    } else {
        Ok(super::request::native(WireProtocol::OpenAiResponses, item))
    }
}

pub(crate) fn is_tool_call(part: &ContentPart) -> bool {
    match part {
        ContentPart::ToolCall { .. } => true,
        ContentPart::ProviderNative { raw, .. } => raw.parse::<Value>().is_ok_and(|value| {
            value["type"] == "function_call" || value.get("functionCall").is_some()
        }),
        _ => false,
    }
}

pub fn parse_response(
    protocol: WireProtocol,
    body: &[u8],
) -> Result<CanonicalResponse, GatewayError> {
    let value: Value = serde_json::from_slice(body).map_err(|_| invalid())?;
    let wire = super::request::decode(body)?;
    let mut response = CanonicalResponse {
        response_id: value
            .get("id")
            .or_else(|| value.get("responseId"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        model: value
            .get("model")
            .or_else(|| value.get("modelVersion"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        content: Vec::new(),
        usage: UsageReport::default(),
        stop: StopReason::EndTurn,
        native_metadata: None,
    };
    match protocol {
        WireProtocol::OpenAiChat => {
            let choices = value
                .get("choices")
                .and_then(Value::as_array)
                .ok_or_else(invalid)?;
            if choices.len() != 1 {
                return Err(unsupported(&response.model, "multiple response choices"));
            }
            let choice = &choices[0];
            let mut message = choice.get("message").ok_or_else(invalid)?.clone();
            let images = message
                .as_object_mut()
                .ok_or_else(invalid)?
                .remove("images");
            let request = json!({"model":if response.model.is_empty(){"unknown"}else{&response.model},"messages":[message]});
            response.content =
                super::openai_chat::parse_request(request.to_string().as_bytes(), None)?
                    .messages
                    .remove(0)
                    .content;
            if let Some(images) = images {
                for image in images.as_array().ok_or_else(invalid)? {
                    let mut image = image.clone();
                    image
                        .as_object_mut()
                        .ok_or_else(invalid)?
                        .insert("type".into(), "image_url".into());
                    let request = json!({"model":if response.model.is_empty(){"unknown"}else{&response.model},"messages":[{"role":"assistant","content":[image]}]});
                    response.content.extend(
                        super::openai_chat::parse_request(request.to_string().as_bytes(), None)?
                            .messages
                            .remove(0)
                            .content,
                    );
                }
            }
            response.stop = stop(
                choice
                    .get("finish_reason")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid)?,
            )?;
            response.usage = usage(protocol, &value["usage"], response.usage);
        }
        WireProtocol::AnthropicMessages => {
            response.content =
                super::anthropic::parse_parts(wire.get("content").ok_or_else(invalid)?.clone())?;
            response.stop = stop(
                value
                    .get("stop_reason")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid)?,
            )?;
            response.usage = usage(protocol, &value["usage"], response.usage);
            response.native_metadata = anthropic_metadata(&value)?;
        }
        WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => {
            let items: Vec<RawJson> = wire
                .get("output")
                .ok_or_else(invalid)?
                .parse()
                .map_err(|_| invalid())?;
            response.content = items
                .into_iter()
                .map(|item| responses_item(item, &response.model))
                .collect::<Result<_, _>>()?;
            response.stop = if value["status"] == "incomplete" {
                stop(
                    value
                        .pointer("/incomplete_details/reason")
                        .and_then(Value::as_str)
                        .map(|r| {
                            if r == "max_output_tokens" {
                                "max_tokens"
                            } else {
                                r
                            }
                        })
                        .ok_or_else(invalid)?,
                )?
            } else if value["status"] == "completed" {
                if response.content.iter().any(is_tool_call) {
                    StopReason::ToolUse
                } else {
                    StopReason::EndTurn
                }
            } else {
                return Err(invalid());
            };
            response.usage = usage(protocol, &value["usage"], response.usage);
        }
        WireProtocol::GeminiGenerate => {
            let candidates = value
                .get("candidates")
                .and_then(Value::as_array)
                .ok_or_else(invalid)?;
            if candidates.len() != 1 {
                return Err(unsupported(&response.model, "multiple response candidates"));
            }
            let raw_candidates: Vec<RawJson> = wire
                .get("candidates")
                .ok_or_else(invalid)?
                .parse()
                .map_err(|_| invalid())?;
            let mut candidate = super::request::object(&raw_candidates[0])?;
            let mut content =
                super::request::object(&super::request::required(&mut candidate, "content")?)?;
            response.content =
                super::gemini::parse_parts(super::request::required(&mut content, "parts")?)?;
            response.stop = stop(candidates[0]["finishReason"].as_str().ok_or_else(invalid)?)?;
            if response.stop == StopReason::EndTurn && response.content.iter().any(is_tool_call) {
                response.stop = StopReason::ToolUse;
            }
            response.usage = usage(protocol, &value["usageMetadata"], response.usage);
        }
        _ => return Err(unsupported(&response.model, "Interactions response")),
    }
    Ok(response)
}
pub fn emit_response(
    protocol: WireProtocol,
    response: &CanonicalResponse,
) -> Result<Bytes, GatewayError> {
    use super::request::{Object, encode, put};
    check_usage(protocol, response.usage)?;
    if protocol != WireProtocol::AnthropicMessages {
        check_native_metadata(protocol, response.native_metadata.as_ref())?;
    }
    let stop = stop_name(protocol, response.stop)?;
    let mut out = Object::new();
    put(
        &mut out,
        if protocol == WireProtocol::GeminiGenerate {
            "responseId"
        } else {
            "id"
        },
        &response.response_id,
    )?;
    put(
        &mut out,
        if protocol == WireProtocol::GeminiGenerate {
            "modelVersion"
        } else {
            "model"
        },
        &response.model,
    )?;
    put(
        &mut out,
        if protocol == WireProtocol::GeminiGenerate {
            "usageMetadata"
        } else {
            "usage"
        },
        &emit_usage(protocol, response.usage),
    )?;
    match protocol {
        WireProtocol::AnthropicMessages => {
            put(&mut out, "type", "message")?;
            put(&mut out, "role", "assistant")?;
            put(
                &mut out,
                "content",
                &super::anthropic::emit_parts(&response.content)?,
            )?;
            put(&mut out, "stop_reason", stop)?;
            put(&mut out, "stop_sequence", &Value::Null)?;
            if let Some(metadata) = &response.native_metadata {
                let metadata: serde_json::Map<String, Value> = metadata.parse().map_err(|_| invalid())?;
                for (key, value) in metadata {
                    if key == "usage" {
                        let mut usage = emit_usage(protocol, response.usage);
                        merge_native(&mut usage, value);
                        put(&mut out, "usage", &usage)?;
                    } else {
                        put(&mut out, &key, &value)?;
                    }
                }
            }
        }
        WireProtocol::GeminiGenerate => {
            let mut content = Object::new();
            put(&mut content, "role", "model")?;
            put(
                &mut content,
                "parts",
                &super::gemini::emit_parts(&response.content, &BTreeMap::new())?,
            )?;
            let mut candidate = Object::new();
            put(&mut candidate, "index", &0)?;
            put(&mut candidate, "content", &content)?;
            put(&mut candidate, "finishReason", stop)?;
            put(&mut out, "candidates", &[candidate])?;
        }
        WireProtocol::OpenAiChat | WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => {
            let mut request = super::request::empty(response.model.clone());
            request.messages.push(Message {
                role: Role::Assistant,
                content: response.content.clone(),
            });
            if protocol == WireProtocol::OpenAiChat {
                let mut body =
                    super::request::decode(&super::openai_chat::emit_request(&request)?)?;
                let messages: Vec<RawJson> = super::request::required(&mut body, "messages")?;
                let mut choice = Object::new();
                put(&mut choice, "index", &0)?;
                choice.insert(
                    "message".into(),
                    messages.into_iter().next().ok_or_else(invalid)?,
                );
                put(&mut choice, "finish_reason", stop)?;
                put(&mut out, "object", "chat.completion")?;
                put(&mut out, "choices", &[choice])?;
            } else {
                let mut body =
                    super::request::decode(&super::openai_responses::emit_request(&request)?)?;
                out.insert("output".into(), body.remove("input").ok_or_else(invalid)?);
                put(&mut out, "object", "response")?;
                put(&mut out, "status", stop)?;
                if stop == "incomplete" {
                    put(
                        &mut out,
                        "incomplete_details",
                        &json!({"reason":if response.stop==StopReason::MaxTokens{"max_output_tokens"}else{"content_filter"}}),
                    )?;
                }
            }
        }
        _ => return Err(unsupported(&response.model, "Interactions response")),
    }
    encode(&out)
}

/// Counters with no native representation must not disappear in translation.
pub(crate) fn check_usage(protocol: WireProtocol, usage: UsageReport) -> Result<(), GatewayError> {
    if usage.images != Count::Unknown {
        return Err(unsupported("", "image usage counter"));
    }
    if protocol != WireProtocol::AnthropicMessages
        && (usage.cache_write != Count::Unknown
            || usage.cache_write_5m != Count::Unknown
            || usage.cache_write_1h != Count::Unknown
            || usage.web_search_calls != Count::Unknown)
    {
        return Err(unsupported(
            "",
            "Anthropic cache-write/search usage counters",
        ));
    }
    Ok(())
}
