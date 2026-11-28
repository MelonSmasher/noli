//! Native Interactions requests are forwarded unchanged. Account for its SSE
//! events without pretending its stateful history can translate losslessly.
use super::errors;
use crate::canonical::{
    ContentPart, Count, GatewayError, RawJson, StopReason, StreamEvent, UsageReport, WireProtocol,
};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub(super) struct Decoder {
    tools: BTreeMap<u32, String>,
    steps: BTreeMap<u32, Value>,
    stopped: bool,
    started: bool,
}
impl Decoder {
    pub(super) fn event(&mut self, value: &Value) -> Result<Vec<StreamEvent>, GatewayError> {
        if self.stopped {
            return Ok(Vec::new());
        }
        if value.get("error").is_some()
            || matches!(
                value["event_type"].as_str(),
                Some("error" | "response.failed" | "interaction.failed")
            )
        {
            self.stopped = true;
            let error = value
                .get("error")
                .or_else(|| value["interaction"].get("error"))
                .unwrap_or(value);
            return Ok(vec![StreamEvent::Error(errors::in_band(error))]);
        }
        let mut out = Vec::new();
        let index = value["index"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0);
        match value["event_type"]
            .as_str()
            .or_else(|| value["type"].as_str())
        {
            Some("interaction.created") => {
                self.started = true;
                out.push(StreamEvent::Start {
                    response_id: value["interaction"]["id"].as_str().map(str::to_owned),
                    model: value["interaction"]["model"]
                        .as_str()
                        .unwrap_or_default()
                        .into(),
                });
            }
            Some("step.start") => {
                let content = &value["step"];
                self.steps.insert(index, content.clone());
                if content["type"] == "function_call" {
                    self.tools.insert(index, String::new());
                    out.push(StreamEvent::ToolCallStart {
                        index,
                        id: content["call_id"]
                            .as_str()
                            .or_else(|| content["id"].as_str())
                            .ok_or_else(crate::protocol::invalid)?
                            .into(),
                        name: content["name"].as_str().unwrap_or_default().into(),
                    });
                }
            }
            Some("step.delta") => {
                let delta = &value["delta"];
                let step = self
                    .steps
                    .get_mut(&index)
                    .ok_or_else(crate::protocol::invalid)?;
                match delta["type"].as_str() {
                    Some("text" | "thought") => {
                        let text = delta["text"]
                            .as_str()
                            .or_else(|| delta["content"]["text"].as_str())
                            .ok_or_else(crate::protocol::invalid)?;
                        append_content(step, serde_json::json!({"type":"text","text":text}))?;
                        if delta["type"] == "text" {
                            out.push(StreamEvent::TextDelta {
                                index,
                                text: text.into(),
                            });
                        } else {
                            out.push(StreamEvent::ReasoningDelta {
                                index,
                                text: text.into(),
                            });
                        }
                    }
                    Some("thought_summary") => {
                        // ThoughtSummaryDelta.content is Content, not text-only.
                        if let Some(content) = delta.get("content") {
                            append_part(step, "summary", content.clone())?;
                            if let Some(text) = content["text"].as_str() {
                                out.push(StreamEvent::ReasoningDelta {
                                    index,
                                    text: text.into(),
                                });
                            }
                        }
                    }
                    Some("arguments_delta") => {
                        let args = delta["arguments"]
                            .as_str()
                            .ok_or_else(crate::protocol::invalid)?;
                        self.tools
                            .get_mut(&index)
                            .ok_or_else(crate::protocol::invalid)?
                            .push_str(args);
                        out.push(StreamEvent::ToolCallArgsDelta {
                            index,
                            json_fragment: args.into(),
                        });
                    }
                    Some("thought_signature") => {
                        let signature = delta["signature"]
                            .as_str()
                            .or_else(|| delta["thought_signature"].as_str())
                            .or_else(|| delta["thoughtSignature"].as_str())
                            .ok_or_else(crate::protocol::invalid)?;
                        step["signature"] = signature.into();
                    }
                    // StepDeltaData includes image, audio, document and video,
                    // annotations and provider tools. These are native-only:
                    // observe their payload without a canonical modality gate.
                    // https://ai.google.dev/api/interactions-api#Resource:StepDelta
                    Some(kind) if !kind.is_empty() => append_content(step, delta.clone())?,
                    _ => return Err(crate::protocol::invalid()),
                }
            }
            Some("step.stop") => {
                let mut step = self
                    .steps
                    .remove(&index)
                    .ok_or_else(crate::protocol::invalid)?;
                if let Some(args) = self.tools.remove(&index) {
                    step["arguments"] = serde_json::from_str::<Value>(&args)
                        .map_err(|_| crate::protocol::invalid())?;
                    out.push(StreamEvent::ToolCallEnd { index });
                }
                if let Some(complete) = value.get("step") {
                    step = complete.clone();
                }
                out.push(native_step(index, &step)?);
            }
            Some("interaction.completed" | "finish") => {
                if !self.tools.is_empty() || !self.steps.is_empty() {
                    return Err(GatewayError::Interrupted);
                }
                let interaction = &value["interaction"];
                out.extend(complete(interaction, !self.started)?);
                self.stopped = true;
            }
            Some("interaction.status_update") | Some("ping") => out.push(StreamEvent::Keepalive),
            // New native event variants remain observable and pass through;
            // representation limits belong to pre-dispatch translation checks.
            Some(kind) if !kind.is_empty() => out.push(native_step(index, value)?),
            _ => return Err(crate::protocol::invalid()),
        }
        Ok(out)
    }
    pub(super) fn finish(&mut self) -> Vec<StreamEvent> {
        if self.stopped {
            Vec::new()
        } else {
            self.stopped = true;
            vec![StreamEvent::Error(GatewayError::Interrupted)]
        }
    }
}
pub(super) fn complete(value: &Value, content: bool) -> Result<Vec<StreamEvent>, GatewayError> {
    let mut out = Vec::new();
    if content {
        out.push(StreamEvent::Start {
            response_id: value["id"].as_str().map(str::to_owned),
            model: value["model"].as_str().unwrap_or_default().into(),
        });
    }
    // A completed interaction's authoritative steps retain signatures, nested
    // multimodal output and future native fields without lossy translation.
    for (index, item) in value["steps"].as_array().into_iter().flatten().enumerate() {
        let index = u32::try_from(index).map_err(|_| crate::protocol::invalid())?;
        out.push(native_step(index, item)?);
    }
    let usage = &value["usage"];
    let count = |key: &str| {
        usage[key]
            .as_u64()
            .map(Count::Reported)
            .unwrap_or(Count::Unknown)
    };
    let mut usage = UsageReport {
        input: count("total_input_tokens"),
        output: count("total_output_tokens"),
        reasoning: count("total_thought_tokens"),
        cache_read: count("total_cached_tokens"),
        ..UsageReport::default()
    };
    if let (Count::Reported(input), Count::Reported(cache)) = (usage.input, usage.cache_read) {
        usage.input = Count::Reported(input.saturating_sub(cache));
    }
    out.push(StreamEvent::Usage(usage));
    let stop = if value["status"] == "incomplete" {
        StopReason::MaxTokens
    } else if value["status"] == "requires_action"
        || value["steps"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v["type"] == "function_call"))
    {
        StopReason::ToolUse
    } else {
        StopReason::EndTurn
    };
    out.push(StreamEvent::Stop(stop));
    Ok(out)
}

fn native_step(index: u32, step: &Value) -> Result<StreamEvent, GatewayError> {
    Ok(StreamEvent::ContentBlock {
        index,
        content: ContentPart::ProviderNative {
            protocol: WireProtocol::GeminiInteractions,
            raw: RawJson::from_string(step.to_string()).map_err(|_| crate::protocol::invalid())?,
        },
    })
}

fn append_content(step: &mut Value, part: Value) -> Result<(), GatewayError> {
    append_part(step, "content", part)
}

fn append_part(step: &mut Value, field: &str, part: Value) -> Result<(), GatewayError> {
    let fields = step.as_object_mut().ok_or_else(crate::protocol::invalid)?;
    let content = fields
        .entry(field)
        .or_insert_with(|| Value::Array(Vec::new()));
    if content.is_string() {
        *content = Value::Array(vec![
            serde_json::json!({"type":"text","text":content.take()}),
        ]);
    }
    let parts = content
        .as_array_mut()
        .ok_or_else(crate::protocol::invalid)?;
    if part["type"] == "text"
        && let Some(last) = parts.last_mut().filter(|last| last["type"] == "text")
        && let Some(Value::String(text)) = last.get_mut("text")
        && let Some(delta) = part["text"].as_str()
    {
        text.push_str(delta);
    } else {
        parts.push(part);
    }
    Ok(())
}
