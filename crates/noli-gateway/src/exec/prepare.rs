use serde_json::Value;

use super::{ClientOperation, ClientRequest, ClientTransport};
use crate::canonical::{Effort, GatewayError, ReasoningConfig, ToolDef, WireProtocol};
use crate::catalog::ResolvedModel;
use crate::pricing::normalize::{Applicability, UsageApplicability};
use crate::provider::{ModelCapabilities, PassthroughRewrite, ProviderFamily, UpstreamBody};
use crate::translate::payload_rules::{
    Assignment, AssignmentValue, FilterRule, JsonPath, PayloadRules, RuleContext, Selector, SetRule,
};

/// Encode caller input once. Failures here are request-wide, not candidate
/// mismatches, and must never trigger account or model failover.
pub(super) fn source(
    request: &ClientRequest,
    primary: &str,
    effort: Option<Effort>,
) -> Result<bytes::Bytes, GatewayError> {
    if matches!(request.operation, ClientOperation::Images(_)) {
        return Ok(bytes::Bytes::new());
    }
    let canonical = request
        .operation
        .canonical()
        .ok_or(GatewayError::Internal)?;
    let source_model = if canonical.model.is_empty() {
        primary
    } else {
        canonical.model.as_str()
    };
    if !request.body.is_empty() {
        crate::protocol::parse_request(request.protocol, &request.body, Some(source_model))?;
    }
    // Only protocols supported by the raw patcher take that path. Other
    // protocols retain canonical effort emission and candidate-specific mapping.
    let raw_effort = matches!(request.protocol, WireProtocol::AnthropicMessages
        | WireProtocol::OpenAiChat | WireProtocol::OpenAiResponses | WireProtocol::CodexResponses);
    if request.body.is_empty() || (effort.is_some() && !raw_effort) {
        let mut canonical = canonical.clone();
        if canonical.model.is_empty() {
            canonical.model = primary.into();
        }
        if let Some(effort) = effort {
            let reasoning = canonical
                .reasoning
                .get_or_insert_with(ReasoningConfig::default);
            reasoning.effort = Some(effort);
        }
        crate::protocol::emit_request(request.protocol, &canonical)
    } else if let Some(effort) = effort {
        // Explicit role effort owns only reasoning controls, not caller history,
        // tool schemas or opaque native siblings in the cached prefix.
        crate::translate::effort::apply_native(request.protocol, request.body.clone(), effort, Some(source_model))
    } else {
        // Retain native bytes only after source validation. Candidate protocol
        // or operation rejection must never hide malformed caller input.
        Ok(request.body.clone())
    }
}

pub(super) fn body(
    request: &ClientRequest,
    model: &ResolvedModel,
    mut bytes: bytes::Bytes,
) -> Result<UpstreamBody, GatewayError> {
    if let ClientOperation::Images(image) = &request.operation {
        return Ok(UpstreamBody::Images(image.clone()));
    }
    let canonical = request
        .operation
        .canonical()
        .ok_or(GatewayError::Internal)?;
    if matches!(request.operation, ClientOperation::Generate(_)) {
        let source_model = if canonical.model.is_empty() {
            model.requested_model.as_str()
        } else {
            canonical.model.as_str()
        };
        if matches!(request.protocol, WireProtocol::OpenAiResponses | WireProtocol::CodexResponses)
            && !matches!(model.protocol, WireProtocol::OpenAiResponses | WireProtocol::CodexResponses) {
            bytes = visible_response_items(bytes)?;
        }
        bytes = model.translate_request(request.protocol, bytes, Some(source_model))?;
    } else {
        let supported = match &request.operation {
            ClientOperation::CountTokens(_) => model.family == ProviderFamily::Anthropic,
            ClientOperation::ResponsesCompact(_) => {
                model.family == ProviderFamily::OpenAi
                    && matches!(
                        model.protocol,
                        WireProtocol::OpenAiResponses | WireProtocol::CodexResponses
                    )
                    && !canonical.stream
            },
            _ => return Err(GatewayError::Internal),
        };
        let same_wire = request.protocol == model.protocol
            || matches!(
                (request.protocol, model.protocol),
                (WireProtocol::OpenAiResponses, WireProtocol::CodexResponses)
                    | (WireProtocol::CodexResponses, WireProtocol::OpenAiResponses)
            );
        if !supported || !same_wire {
            return Err(GatewayError::Capability {
                model: model.requested_model.clone(),
                feature: "auxiliary operation on this provider protocol".into(),
            });
        }
        bytes = crate::translate::passthrough(
            bytes,
            &PassthroughRewrite {
                model: Some(model.upstream_model.clone()),
            },
        )?;
    }
    let rule = &model.rule;
    let selectors = || {
        vec![Selector {
            model: "*".into(),
            ..Default::default()
        }]
    };
    let assignments = |values: &std::collections::BTreeMap<String, Value>| -> Result<Vec<Assignment>, GatewayError> {
        values.iter().map(|(path, value)| Ok(Assignment { path: JsonPath::parse(path)?, value: AssignmentValue::Json(value.clone()) })).collect()
    };
    if !rule.payload_defaults.is_empty()
        || !rule.payload_overrides.is_empty()
        || !rule.payload_filters.is_empty()
    {
        let rules = PayloadRules {
            default: vec![SetRule {
                selectors: selectors(),
                params: assignments(&rule.payload_defaults)?,
            }],
            override_values: vec![SetRule {
                selectors: selectors(),
                params: assignments(&rule.payload_overrides)?,
            }],
            filter: vec![FilterRule {
                selectors: selectors(),
                paths: rule
                    .payload_filters
                    .iter()
                    .map(|path| JsonPath::parse(path))
                    .collect::<Result<_, _>>()?,
            }],
            ..Default::default()
        };
        bytes = rules.apply(
            RuleContext {
                model: &model.upstream_model,
                requested_model: &model.requested_model,
                source: request.protocol,
                target: model.protocol,
                headers: &request.forward_headers,
            },
            bytes,
            (!request.body.is_empty()).then_some(&request.body),
        )?;
    }
    // Only a native client can consume an observation-only adapter reply.
    // Translated and internal generation require decoded content events.
    if matches!(request.operation, ClientOperation::Generate(_))
        && (request.transport == ClientTransport::Internal
            || (request.protocol != model.protocol
                && !matches!(
                    (request.protocol, model.protocol),
                    (WireProtocol::OpenAiResponses, WireProtocol::CodexResponses)
                        | (WireProtocol::CodexResponses, WireProtocol::OpenAiResponses)
                )))
    {
        return Ok(UpstreamBody::Canonical(crate::protocol::parse_request(
            model.protocol,
            &bytes,
            Some(&model.upstream_model),
        )?));
    }
    Ok(UpstreamBody::Passthrough {
        protocol: model.protocol,
        bytes,
        rewrite: PassthroughRewrite::default(),
    })
}

/// A role fallback the caller did not name can have a lower output ceiling
/// than the model the caller sized its request for. Lower the cap to that
/// ceiling instead of rejecting the fallback: it only bounds output length.
pub(super) fn fit_output_cap(
    protocol: WireProtocol,
    bytes: bytes::Bytes,
    requested: Option<u32>,
    ceiling: Option<u32>,
) -> Result<bytes::Bytes, GatewayError> {
    let (Some(requested), Some(ceiling)) = (requested, ceiling) else { return Ok(bytes) };
    if requested <= ceiling { return Ok(bytes); }
    let value = ceiling.to_string();
    match protocol {
        WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => crate::translate::patch_field(bytes, "max_output_tokens", Some(&value)),
        WireProtocol::AnthropicMessages => crate::translate::patch_field(bytes, "max_tokens", Some(&value)),
        // Chat rejects both spellings together; keep only the current one.
        WireProtocol::OpenAiChat => crate::translate::patch_field(
            crate::translate::strip_fields(bytes, &["max_tokens"])?, "max_completion_tokens", Some(&value)),
        _ => Ok(bytes),
    }
}

/// A cross-protocol role fallback cannot honour the caller's own Responses
/// transport hints. These only shape storage, prompt caching and reasoning
/// output on the caller's provider, and cross-wire output omits reasoning, so
/// exactly these values are dropped; the reasoning effort is kept. Any other
/// provider-specific field (including `store: true`) still rejects.
pub(super) fn drop_transport_hints(
    source: WireProtocol,
    target: WireProtocol,
    canonical: &crate::canonical::CanonicalRequest,
    bytes: bytes::Bytes,
) -> Result<bytes::Bytes, GatewayError> {
    let responses = |protocol| matches!(protocol, WireProtocol::OpenAiResponses | WireProtocol::CodexResponses);
    if !responses(source) || responses(target) { return Ok(bytes); }
    let store = [source, WireProtocol::OpenAiResponses].into_iter()
        .find_map(|protocol| canonical.extensions.get(protocol).and_then(|bag| bag.get("store")))
        .map(|raw| raw.parse::<Value>().map_err(|_| crate::protocol::invalid())).transpose()?;
    let reasoning = canonical.reasoning.as_ref();
    let mut keys = Vec::new();
    if store == Some(Value::Bool(false)) { keys.push("store"); }
    if reasoning.is_some_and(|reasoning| reasoning.include_encrypted) { keys.push("include"); }
    if canonical.cache.prompt_cache_key.is_some() { keys.push("prompt_cache_key"); }
    let mut bytes = if keys.is_empty() { bytes } else { crate::translate::strip_fields(bytes, &keys)? };
    if let Some(reasoning) = reasoning.filter(|reasoning| reasoning.summary.is_some()) {
        let effort = reasoning.effort.map(|effort| serde_json::json!({"effort": effort}).to_string());
        bytes = crate::translate::patch_field(bytes, "reasoning", effort.as_deref())?;
    }
    Ok(bytes)
}

/// Managed OMP validates every tool call against the tool's original schema
/// before executing it and returns the schema on mismatch, so a cross-protocol
/// role fallback may send its strict function tools as nonstrict instead of
/// rejecting a destination that cannot enforce the same schema dialect. Other
/// callers keep the fail-closed strict contract.
pub(super) fn relax_strict_tools(
    source: WireProtocol,
    target: WireProtocol,
    bytes: bytes::Bytes,
) -> Result<bytes::Bytes, GatewayError> {
    #[derive(serde::Deserialize)]
    struct Tools<'a> {
        #[serde(borrow)]
        tools: Option<&'a serde_json::value::RawValue>,
    }
    let responses = |protocol| matches!(protocol, WireProtocol::OpenAiResponses | WireProtocol::CodexResponses);
    if !responses(source) || responses(target) { return Ok(bytes); }
    let Some(raw) = serde_json::from_slice::<Tools<'_>>(&bytes).map_err(|_| crate::protocol::invalid())?.tools else { return Ok(bytes) };
    let mut tools: Value = serde_json::from_str(raw.get()).map_err(|_| crate::protocol::invalid())?;
    let mut changed = false;
    for tool in tools.as_array_mut().into_iter().flatten() {
        // Responses treats an omitted flag as strict, so it is made explicit too.
        if tool["type"] == "function" && tool.get("strict") != Some(&Value::Bool(false))
            && let Some(fields) = tool.as_object_mut() {
            fields.insert("strict".into(), Value::Bool(false));
            changed = true;
        }
    }
    if !changed { return Ok(bytes); }
    let tools = serde_json::to_string(&tools).map_err(|_| GatewayError::Internal)?;
    crate::translate::patch_field(bytes, "tools", Some(&tools))
}

/// OMP demotes another model's reasoning into visible assistant text wrapped in
/// the target dialect's thinking envelope (`renderDemotedThinking`, OMP
/// 18.13.3). Sent on, it reads as replayed chain-of-thought from another model.
/// OMP heals these envelopes out of every visible stream, so in a managed
/// request a text block that is exactly one envelope can only be a demotion.
const DEMOTED_THINKING: [(&str, &str); 3] = [("<think>\n", "\n</think>"), ("<thinking>\n", "\n</thinking>"), ("```thinking\n", "\n```")];

fn demoted_thinking(text: &str) -> bool {
    DEMOTED_THINKING.iter().any(|(open, close)| text.len() > open.len() + close.len() && text.starts_with(open) && text.ends_with(close))
}

/// Chat flattens demoted blocks onto the front of the assistant string.
fn strip_leading_demoted(text: &str) -> Option<&str> {
    let mut rest = text;
    while let Some((open, close)) = DEMOTED_THINKING.iter().find(|(open, _)| rest.starts_with(open)) {
        let end = rest[open.len()..].find(close)? + open.len() + close.len();
        rest = rest[end..].trim_start_matches('\n');
    }
    (rest.len() != text.len()).then_some(rest)
}

/// Remove OMP-demoted foreign reasoning from a managed caller's history. Same-model
/// reasoning OMP keeps natively is untouched; visible text, tool calls and results stay.
pub(super) async fn strip_demoted_thinking(protocol: WireProtocol, bytes: bytes::Bytes) -> Result<bytes::Bytes, GatewayError> {
    let candidate = |needle: &[u8]| bytes.windows(needle.len()).any(|window| window == needle);
    if !(candidate(b"<think") || candidate(b"```thinking")) { return Ok(bytes); }
    let (key, role) = match protocol {
        WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => ("input", "assistant"),
        WireProtocol::OpenAiChat => ("messages", "assistant"),
        WireProtocol::GeminiGenerate => ("contents", "model"),
        _ => return Ok(bytes),
    };
    tokio::task::spawn_blocking(move || {
        let mut value: Value = serde_json::from_slice(&bytes).map_err(|_| crate::protocol::invalid())?;
        let Some(items) = value.get_mut(key).and_then(Value::as_array_mut) else { return Ok(bytes) };
        let mut changed = false;
        items.retain_mut(|item| {
            if item["role"] != role { return true; }
            if let Some(text) = item.get("content").and_then(Value::as_str) {
                let Some(rest) = strip_leading_demoted(text) else { return true };
                changed = true;
                if !rest.is_empty() { item["content"] = Value::String(rest.to_owned()); return true; }
                if item.get("tool_calls").is_some_and(|calls| !calls.is_null()) { item["content"] = Value::Null; return true; }
                return false;
            }
            let field = if protocol == WireProtocol::GeminiGenerate { "parts" } else { "content" };
            let Some(parts) = item.get_mut(field).and_then(Value::as_array_mut) else { return true };
            let before = parts.len();
            parts.retain(|part| !part.get("text").and_then(Value::as_str).is_some_and(demoted_thinking));
            if parts.len() == before { return true; }
            changed = true;
            !parts.is_empty()
        });
        if !changed { return Ok(bytes); }
        let items = serde_json::to_string(items).map_err(|_| GatewayError::Internal)?;
        crate::translate::patch_field(bytes, key, Some(&items))
    }).await.map_err(|_| GatewayError::Internal)?
}

/// A role fallback the caller never chose is a different model. Reasoning
/// text without provenance (Chat `reasoning_content`, unsigned Responses
/// summaries, unsigned Gemini thoughts) cannot be proven to be its own, so it
/// is not sent. Chat keeps the field, empty, because some hosts require its
/// presence on assistant tool-call turns.
pub(super) async fn strip_plaintext_reasoning(protocol: WireProtocol, bytes: bytes::Bytes) -> Result<bytes::Bytes, GatewayError> {
    let (key, needle): (&str, &[u8]) = match protocol {
        WireProtocol::OpenAiChat => ("messages", b"reasoning_content"),
        WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => ("input", b"\"reasoning\""),
        WireProtocol::GeminiGenerate => ("contents", b"thought"),
        _ => return Ok(bytes),
    };
    if !bytes.windows(needle.len()).any(|window| window == needle) { return Ok(bytes); }
    tokio::task::spawn_blocking(move || {
        let mut value: Value = serde_json::from_slice(&bytes).map_err(|_| crate::protocol::invalid())?;
        let Some(items) = value.get_mut(key).and_then(Value::as_array_mut) else { return Ok(bytes) };
        let mut changed = false;
        match protocol {
            WireProtocol::OpenAiChat => for item in items.iter_mut() {
                if item.get("reasoning_content").and_then(Value::as_str).is_some_and(|text| !text.is_empty()) {
                    item["reasoning_content"] = Value::String(String::new());
                    changed = true;
                }
            },
            WireProtocol::GeminiGenerate => {
                for item in items.iter_mut() {
                    let Some(parts) = item.get_mut("parts").and_then(Value::as_array_mut) else { continue };
                    let before = parts.len();
                    parts.retain(|part| !(part.get("thought") == Some(&Value::Bool(true))
                        && part.get("thoughtSignature").is_none() && part.get("thought_signature").is_none()));
                    changed |= parts.len() != before;
                }
                items.retain(|item| item.get("parts").and_then(Value::as_array).is_none_or(|parts| !parts.is_empty()));
            }
            _ => {
                let before = items.len();
                items.retain(|item| !(item["type"] == "reasoning" && item.get("encrypted_content").is_none()));
                changed |= items.len() != before;
            }
        }
        if !changed { return Ok(bytes); }
        let items = serde_json::to_string(items).map_err(|_| GatewayError::Internal)?;
        crate::translate::patch_field(bytes, key, Some(&items))
    }).await.map_err(|_| GatewayError::Internal)?
}

/// A registry without a source-format authenticator cannot discard historical
/// replay requirements merely because a destination accepts the wire format.
pub(super) fn has_opaque_history(request: &crate::canonical::CanonicalRequest) -> Result<bool, GatewayError> {
    fn protected(part: &crate::canonical::ContentPart) -> Result<bool, GatewayError> {
        use crate::canonical::ContentPart;
        Ok(match part {
            ContentPart::Reasoning { encrypted, signature, redacted, .. } => encrypted.is_some() || signature.is_some() || *redacted,
            ContentPart::ToolResult { content, .. } => {
                for part in content { if protected(part)? { return Ok(true); } }
                false
            }
            ContentPart::ProviderNative { raw, .. } => {
                let value: Value = raw.parse().map_err(|_| crate::protocol::invalid())?;
                matches!(value["type"].as_str(), Some("reasoning" | "compaction" | "item_reference" | "redacted_thinking"))
                    || ["encrypted_content", "signature", "thoughtSignature", "thought_signature"].iter().any(|key| value.get(key).is_some())
            }
            _ => false,
        })
    }
    for part in request.system.iter().chain(request.messages.iter().flat_map(|message| &message.content)) {
        if protected(part)? { return Ok(true); }
    }
    for protocol in request.extensions.protocols() {
        if let Some(id) = request.extensions.get(protocol).and_then(|fields| fields.get("previous_response_id")) {
            let value: Value = id.parse().map_err(|_| crate::protocol::invalid())?;
            if !value.is_null() { return Ok(true); }
        }
    }
    Ok(false)
}

/// A translated client response has local message IDs, not upstream replay
/// authority. Full visible items can cross protocols without those IDs; opaque
/// references/reasoning are intentionally untouched and retain strict guards.
fn visible_response_items(bytes: bytes::Bytes) -> Result<bytes::Bytes, GatewayError> {
    let mut value: Value = serde_json::from_slice(&bytes).map_err(|_| crate::protocol::invalid())?;
    let Some(input) = value.get_mut("input").and_then(Value::as_array_mut) else { return Ok(bytes); };
    let mut changed = false;
    for item in input.iter_mut() {
        if !matches!(item["type"].as_str(), Some("message" | "function_call" | "function_call_output")) { continue; }
        if let Some(fields) = item.as_object_mut() {
            if fields.get("status").is_some_and(|status| status != "completed") {
                return Err(crate::protocol::unsupported("", "incomplete native response item"));
            }
            changed |= fields.remove("id").is_some();
            changed |= fields.remove("status").is_some();
            if let Some(content) = fields.get_mut("content").and_then(Value::as_array_mut) {
                for part in content {
                    if part["type"] == "output_text"
                        && part.get("annotations").and_then(Value::as_array).is_some_and(Vec::is_empty)
                        && let Some(fields) = part.as_object_mut() {
                        fields.remove("annotations");
                        changed = true;
                    }
                }
            }
        }
    }
    if !changed { return Ok(bytes); }
    let input = serde_json::to_string(input).map_err(|_| crate::protocol::invalid())?;
    crate::translate::patch_field(bytes, "input", Some(&input))
}

/// The adapter has authenticated and recorded these upstream observations.
/// A different client wire cannot carry their opaque replay material, and
/// rewriting another model's reasoning as visible text would feed it into the
/// next request. Reasoning is omitted; visible text and tool calls stay.
pub(super) fn response_event(
    event: crate::canonical::StreamEvent,
    source: WireProtocol,
    target: WireProtocol,
) -> Result<Option<crate::canonical::StreamEvent>, GatewayError> {
    use crate::canonical::{ContentPart, RawJson, StreamEvent};
    if source == target || matches!((source, target),
        (WireProtocol::OpenAiResponses, WireProtocol::CodexResponses)
        | (WireProtocol::CodexResponses, WireProtocol::OpenAiResponses)) {
        return Ok(Some(event));
    }
    Ok(match event {
        StreamEvent::ReasoningSignature { .. }
        | StreamEvent::ReasoningDelta { .. }
        | StreamEvent::ContentBlock { content: ContentPart::Reasoning { .. }, .. } => None,
        StreamEvent::ContentBlock { index, content: ContentPart::ProviderNative { protocol: WireProtocol::GeminiGenerate, raw } } => {
            let mut value: Value = raw.parse().map_err(|_| crate::protocol::invalid())?;
            if value.get("thought").and_then(Value::as_bool) == Some(true) { return Ok(None); }
            if value.get("thoughtSignature").is_none() {
                return Ok(Some(StreamEvent::ContentBlock { index, content: ContentPart::ProviderNative { protocol: WireProtocol::GeminiGenerate, raw } }));
            }
            if let Some(fields) = value.as_object_mut() { fields.remove("thoughtSignature"); }
            let parts = crate::protocol::gemini::parse_parts(RawJson::from_value(&serde_json::json!([value]))
                .map_err(|_| crate::protocol::invalid())?)?;
            let content = parts.into_iter().next().ok_or(GatewayError::Internal)?;
            Some(StreamEvent::ContentBlock { index, content })
        }
        event => Some(event),
    })
}

/// Preliminary applicability from the prepared request and model capabilities.
/// Anthropic cache writes stay Unknown until the adapter publishes final facts.
pub(super) fn applicability(
    body: &UpstreamBody,
    caps: &ModelCapabilities,
    protocol: WireProtocol,
) -> Result<(UsageApplicability, Option<crate::images::ImageSurface>), GatewayError> {
    let (request, protocol) = match body {
        UpstreamBody::Passthrough {
            protocol, bytes, ..
        } => (
            crate::protocol::parse_request(
                *protocol,
                bytes,
                matches!(
                    protocol,
                    WireProtocol::GeminiGenerate | WireProtocol::GeminiInteractions
                )
                .then_some("accounting"),
            )?,
            *protocol,
        ),
        UpstreamBody::Canonical(request) => (request.clone(), protocol),
        UpstreamBody::Images(image) => {
            return Ok((
                UsageApplicability {
                    images: Applicability::Applicable,
                    reasoning: Applicability::NotApplicable,
                    cache_write_5m: Applicability::NotApplicable,
                    cache_write_1h: Applicability::NotApplicable,
                    web_search_calls: Applicability::NotApplicable,
                    ..Default::default()
                },
                Some(image.surface()),
            ));
        }
    };
    let yes_no = |value| {
        if value {
            Applicability::Applicable
        } else {
            Applicability::NotApplicable
        }
    };
    let needs = crate::translate::matrix::needs(&request)?;
    let image_surface = crate::images::tool_surface(protocol, &request)?;
    let mut search = false;
    let mut unknown_tool = false;
    for tool in &request.tools {
        if let ToolDef::ProviderNative { raw, .. } = tool {
            let value: Value = raw.parse().map_err(|_| crate::protocol::invalid())?;
            let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
            if kind.starts_with("web_search")
                || matches!(kind, "google_search" | "x_search")
                || value.get("googleSearch").is_some()
                || value.get("google_search").is_some()
            {
                search = true;
            } else if !matches!(
                kind,
                "image_generation"
                    | "function"
                    | "computer_use_preview"
                    | "code_interpreter"
                    | "file_search"
            ) {
                unknown_tool = true;
            }
        }
    }
    let native_cache = protocol == WireProtocol::AnthropicMessages;
    Ok((
        UsageApplicability {
            cache_read: if caps.prompt_cache {
                Applicability::Applicable
            } else {
                Applicability::Unknown
            },
            cache_write_5m: if native_cache {
                Applicability::Unknown
            } else {
                Applicability::NotApplicable
            },
            cache_write_1h: if native_cache {
                Applicability::Unknown
            } else {
                Applicability::NotApplicable
            },
            reasoning: yes_no(caps.reasoning || needs.reasoning),
            images: yes_no(needs.image_out),
            web_search_calls: if search {
                Applicability::Applicable
            } else if unknown_tool {
                Applicability::Unknown
            } else {
                Applicability::NotApplicable
            },
            ..Default::default()
        },
        image_surface,
    ))
}

pub(super) fn image_surface(
    request: &ClientRequest,
) -> Result<Option<crate::images::ImageSurface>, GatewayError> {
    match &request.operation {
        ClientOperation::Images(image) => Ok(Some(image.surface())),
        ClientOperation::Generate(canonical) => {
            crate::images::tool_surface(request.protocol, canonical)
        }
        _ => Ok(None),
    }
}
