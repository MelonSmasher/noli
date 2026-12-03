//! Anthropic Messages request blocks and controls.
use super::request::*;
use super::{invalid, unsupported};
use crate::canonical::*;
use bytes::Bytes;
const P: WireProtocol = WireProtocol::AnthropicMessages;
pub fn parse_request(
    body: &[u8],
    url_model: Option<&str>,
) -> Result<CanonicalRequest, GatewayError> {
    let mut f = decode(body)?;
    let mut req = empty(model(&mut f, url_model)?);
    req.stream = take(&mut f, "stream")?.unwrap_or(false);
    req.output.max_tokens = take(&mut f, "max_tokens")?;
    req.output.stop = take(&mut f, "stop_sequences")?.unwrap_or_default();
    req.output.temperature = take(&mut f, "temperature")?;
    req.output.top_p = take(&mut f, "top_p")?;
    req.output.service_tier = take(&mut f, "service_tier")?;
    req.metadata = take(&mut f, "metadata")?.unwrap_or_default();
    if let Some(system) = f.remove("system") {
        req.system = parse_parts(system)?;
    }
    let messages: Vec<RawJson> = required(&mut f, "messages")?;
    for raw in messages {
        let mut m = object(&raw)?;
        let role = match required::<String>(&mut m, "role")?.as_str() {
            "user" => Role::User,
            "assistant" => Role::Assistant,
            "system" => {
                // Keep the whole message opaque: clear_at and output_config
                // have native semantics, not a top-level system equivalent.
                let content = m.get("content").ok_or_else(invalid)?;
                if !matches!(content.get().trim_start().chars().next(), Some('[' | '"')) {
                    return Err(invalid());
                }
                req.messages.push(Message { role: Role::Developer, content: vec![native(P, raw)] });
                continue;
            }
            _ => return Err(invalid()),
        };
        let content = parse_parts(m.remove("content").ok_or_else(invalid)?)?;
        if !m.is_empty() {
            return Err(unsupported(&req.model, "Anthropic message metadata"));
        }
        req.messages.push(Message { role, content });
    }
    if let Some(tools) = take::<Vec<RawJson>>(&mut f, "tools")? {
        for raw in tools {
            let mut t = object(&raw)?;
            if t.contains_key("type") {
                req.tools.push(ToolDef::ProviderNative { protocol: P, raw });
                continue;
            }
            let name = required(&mut t, "name")?;
            let description = take(&mut t, "description")?;
            let parameters = t.remove("input_schema").ok_or_else(invalid)?;
            let strict = take(&mut t, "strict")?;
            if t.is_empty() {
                req.tools.push(ToolDef::Function {
                    name,
                    description,
                    parameters,
                    strict,
                });
            } else {
                req.tools.push(ToolDef::ProviderNative { protocol: P, raw });
            }
        }
    }
    if let Some(choice) = f.remove("tool_choice") {
        let mut c = object(&choice)?;
        let kind: String = required(&mut c, "type")?;
        req.parallel_tool_calls = take::<bool>(&mut c, "disable_parallel_tool_use")?.map(|v| !v);
        req.tool_choice = Some(match kind.as_str() {
            "auto" => ToolChoice::Auto,
            "none" => ToolChoice::None,
            "any" => ToolChoice::Required,
            "tool" => ToolChoice::Tool {
                name: required(&mut c, "name")?,
            },
            _ => return Err(invalid()),
        });
        if !c.is_empty() {
            return Err(unsupported(&req.model, "Anthropic tool choice options"));
        }
    }
    if let Some(thinking) = f.remove("thinking") {
        let mut t = object(&thinking)?;
        let kind: String = required(&mut t, "type")?;
        let reasoning = match kind.as_str() {
            "enabled" => Some(ReasoningConfig {
                budget_tokens: Some(required(&mut t, "budget_tokens")?),
                ..Default::default()
            }),
            "adaptive" => Some(ReasoningConfig::default()),
            "disabled" => Some(ReasoningConfig {
                effort: Some(Effort::None),
                ..Default::default()
            }),
            _ => None,
        };
        if t.is_empty() && reasoning.is_some() {
            req.reasoning = reasoning;
        } else {
            f.insert("thinking".into(), thinking);
        }
    }
    if let Some(output) = f.remove("output_config") {
        let mut o = object(&output)?;
        // Explicitly disabled thinking stays disabled. Native CC sends
        // `thinking:{type:disabled}` together with `output_config.effort` (for
        // example its title helper), so the effort stays an opaque output
        // option re-emitted verbatim, never a request to enable thinking.
        let thinking_disabled = req.reasoning.as_ref().is_some_and(|reasoning| reasoning.effort == Some(Effort::None));
        if !thinking_disabled && let Some(effort) = take(&mut o, "effort")? {
            req.reasoning.get_or_insert_default().effort = Some(effort);
        }
        if let Some(format) = o.remove("format") {
            let mut format = object(&format)?;
            if required::<String>(&mut format, "type")? != "json_schema" {
                return Err(invalid());
            }
            let schema = format.remove("schema").ok_or_else(invalid)?;
            if !format.is_empty() {
                return Err(unsupported(
                    &req.model,
                    "Anthropic structured output options",
                ));
            }
            req.output.response_format = Some(ResponseFormat::JsonSchema {
                name: String::new(),
                schema,
                strict: None,
            });
        }
        if !o.is_empty() {
            f.insert("output_config".into(), raw(&o)?);
        }
    }
    extras(&mut req, P, f);
    Ok(req)
}
pub(crate) fn parse_parts(value: RawJson) -> Result<Vec<ContentPart>, GatewayError> {
    if let Ok(s) = value.parse::<String>() {
        return Ok(vec![text(s)]);
    }
    let blocks: Vec<RawJson> = value.parse().map_err(|_| invalid())?;
    blocks
        .into_iter()
        .map(|raw| {
            let mut b = object(&raw)?;
            let kind: String = required(&mut b, "type")?;
            let part = match kind.as_str() {
                "text" => {
                    let text = required(&mut b, "text")?;
                    let cache = if let Some(cache) = b.remove("cache_control") {
                        let mut c = object(&cache)?;
                        if required::<String>(&mut c, "type")? != "ephemeral" {
                            return Ok(native(P, raw));
                        }
                        let ttl = match c.remove("ttl") {
                            None => CacheTtl::ProviderDefault,
                            Some(ttl) => match ttl.parse::<String>().as_deref() {
                                Ok("5m") => CacheTtl::FiveMinutes,
                                Ok("1h") => CacheTtl::OneHour,
                                // Null/unknown values are not an omitted TTL.
                                _ => return Ok(native(P, raw)),
                            },
                        };
                        if !c.is_empty() {
                            return Ok(native(P, raw));
                        }
                        Some(CacheControl { ttl })
                    } else {
                        None
                    };
                    ContentPart::Text { text, cache }
                }
                "image" | "document" => {
                    let mut s = object(&required(&mut b, "source")?)?;
                    let source = match required::<String>(&mut s, "type")?.as_str() {
                        "base64" => MediaSource::Inline {
                            media_type: required(&mut s, "media_type")?,
                            data: required(&mut s, "data")?,
                        },
                        "url" => url_source(&required::<String>(&mut s, "url")?)?,
                        "file" => MediaSource::ProviderFile {
                            file_id: required(&mut s, "file_id")?,
                        },
                        _ => return Ok(native(P, raw)),
                    };
                    if !s.is_empty() {
                        return Ok(native(P, raw));
                    }
                    if kind == "image" {
                        ContentPart::Image {
                            source,
                            detail: None,
                        }
                    } else {
                        ContentPart::File {
                            source,
                            mime: None,
                            name: take(&mut b, "title")?,
                        }
                    }
                }
                "tool_use" => ContentPart::ToolCall {
                    id: required(&mut b, "id")?,
                    name: required(&mut b, "name")?,
                    arguments: b.remove("input").ok_or_else(invalid)?,
                },
                "tool_result" => ContentPart::ToolResult {
                    call_id: required(&mut b, "tool_use_id")?,
                    content: b
                        .remove("content")
                        .map(parse_parts)
                        .transpose()?
                        .unwrap_or_default(),
                    is_error: take(&mut b, "is_error")?.unwrap_or(false),
                },
                "thinking" => ContentPart::Reasoning {
                    text: Some(required(&mut b, "thinking")?),
                    signature: b.remove("signature").map(|raw| {
                        raw.parse::<String>().map(|value| Signature { value, origin: None })
                            .map_err(|_| invalid())
                    }).transpose()?,
                    encrypted: None,
                    redacted: false,
                },
                "redacted_thinking" => ContentPart::Reasoning {
                    text: None,
                    signature: None,
                    encrypted: Some(EncryptedReasoning {
                        data: required(&mut b, "data")?,
                        item_id: None,
                        origin: None,
                    }),
                    redacted: true,
                },
                _ => return Ok(native(P, raw)),
            };
            if b.is_empty() {
                Ok(part)
            } else {
                Ok(native(P, raw))
            }
        })
        .collect()
}
pub(crate) fn emit_parts(parts: &[ContentPart]) -> Result<Vec<RawJson>, GatewayError> {
    emit_parts_for(parts, false)
}
fn emit_request_parts(parts: &[ContentPart]) -> Result<Vec<RawJson>, GatewayError> {
    emit_parts_for(parts, true)
}
fn emit_parts_for(parts: &[ContentPart], replay: bool) -> Result<Vec<RawJson>, GatewayError> {
    parts.iter().filter(|part| !replay || !matches!(part,
        ContentPart::Reasoning { signature, encrypted: None, redacted: false, .. }
        if signature.as_ref().is_none_or(|sig| sig.value.trim().is_empty())
    )).map(|part|{
        let mut b=Object::new();
        match part{
            ContentPart::Text{text,cache}=>{
                put(&mut b,"type","text")?;
                put(&mut b,"text",text)?;
                if let Some(cache)=cache {
                    // Fixed provider field order, without an intermediate Value
                    // map or materializing the provider default as explicit 5m.
                    let marker = match cache.ttl {
                        CacheTtl::ProviderDefault => r#"{"type":"ephemeral"}"#,
                        CacheTtl::FiveMinutes => r#"{"type":"ephemeral","ttl":"5m"}"#,
                        CacheTtl::OneHour => r#"{"type":"ephemeral","ttl":"1h"}"#,
                    };
                    b.insert("cache_control".into(), RawJson::from_string(marker.to_owned()).map_err(|_| invalid())?);
                }
            },
            ContentPart::Image{source,detail:None}|ContentPart::File{source,mime:None,..}=>{
                put(&mut b,"type",if matches!(part,ContentPart::Image{..}){"image"}else{"document"})?;
                let source=match source{
                    MediaSource::Inline{media_type,data}=>serde_json::json!({"type":"base64","media_type":media_type,"data":data}),
                    MediaSource::Url{url}=>serde_json::json!({"type":"url","url":url}),
                    MediaSource::ProviderFile{file_id}=>serde_json::json!({"type":"file","file_id":file_id}),
                    _=>return Err(unsupported("","stored media needs materialization")),
                };put(&mut b,"source",&source)?;
                if let ContentPart::File{name,..}=part{optional(&mut b,"title",name)?;}
            }
            ContentPart::ToolCall{id,name,arguments}=>{put(&mut b,"type","tool_use")?;put(&mut b,"id",id)?;put(&mut b,"name",name)?;b.insert("input".into(),arguments.clone());},
            ContentPart::ToolResult{call_id,content,is_error}=>{put(&mut b,"type","tool_result")?;put(&mut b,"tool_use_id",call_id)?;put(&mut b,"content",&emit_parts_for(content,replay)?)?;put(&mut b,"is_error",is_error)?;},
            ContentPart::Reasoning{text:Some(text),signature,encrypted:None,redacted:false}=>{put(&mut b,"type","thinking")?;put(&mut b,"thinking",text)?;if let Some(signature)=signature{put(&mut b,"signature",&signature.value)?;}},
            ContentPart::Reasoning{text:None,signature:None,encrypted:Some(encrypted),redacted:true} if encrypted.item_id.is_none()=>{put(&mut b,"type","redacted_thinking")?;put(&mut b,"data",&encrypted.data)?;},
            ContentPart::ProviderNative{protocol:P,raw}=>return Ok(raw.clone()),
            _=>return Err(unsupported("","Anthropic content part")),
        }raw_ordered(&b, &["type", "text", "thinking", "signature", "data", "source", "id", "name", "input", "tool_use_id", "content", "is_error", "cache_control"])
    }).collect()
}
pub fn emit_request(req: &CanonicalRequest) -> Result<Bytes, GatewayError> {
    crate::translate::strict_tools::check_protocol(req, P)?;
    emit_request_checked(req)
}
pub(crate) fn emit_request_checked(req: &CanonicalRequest) -> Result<Bytes, GatewayError> {
    let mut out = base(req, P);
    put(&mut out, "model", &req.model)?;
    // The SDK's parser stream default is not an inserted JSON false value.
    if req.stream { put(&mut out, "stream", &true)?; }
    let max_tokens = req
        .output
        .max_tokens
        .filter(|limit| *limit > 0)
        .ok_or_else(|| unsupported(&req.model, "Anthropic generation max_tokens"))?;
    put(&mut out, "max_tokens", &max_tokens)?;
    optional(&mut out, "temperature", &req.output.temperature)?;
    optional(&mut out, "top_p", &req.output.top_p)?;
    optional(&mut out, "service_tier", &req.output.service_tier)?;
    if !req.output.stop.is_empty() {
        put(&mut out, "stop_sequences", &req.output.stop)?;
    }
    if !req.metadata.is_empty() {
        put(&mut out, "metadata", &req.metadata)?;
    }
    if !req.system.is_empty() {
        put(&mut out, "system", &emit_request_parts(&req.system)?)?;
    }
    // Borrow native envelopes without reserializing their ordered fields, and
    // keep ordinary messages structured until the final request serialization.
    #[derive(serde::Serialize)]
    #[serde(untagged)]
    enum WireMessage<'a> {
        Native(&'a RawJson),
        Ordinary { role: &'static str, content: Vec<RawJson> },
    }
    let mut messages = Vec::new();
    for msg in &req.messages {
        if let [ContentPart::ProviderNative { protocol: P, raw: native }] = msg.content.as_slice()
            && object(native)?.contains_key("role")
        {
            messages.push(WireMessage::Native(native));
            continue;
        }
        let content = if !msg.content.iter().any(|part| matches!(part,
            ContentPart::ToolResult { content, is_error: true, .. }
                if content.iter().any(|part| matches!(part, ContentPart::Image { .. }))
        )) {
            emit_request_parts(&msg.content)?
        } else {
        let mut content = Vec::new();
        let mut images = Vec::new();
        for part in &msg.content {
            if let ContentPart::ToolResult { call_id, content: result, is_error: true } = part
                && result.iter().any(|part| matches!(part, ContentPart::Image { .. }))
            {
                let mut tool = Object::new();
                put(&mut tool, "type", "tool_result")?;
                put(&mut tool, "tool_use_id", call_id)?;
                let mut text = Vec::new();
                for part in result {
                    match part {
                        ContentPart::Image { .. } => images.extend(emit_request_parts(std::slice::from_ref(part))?),
                        ContentPart::Text { .. } => text.extend(emit_request_parts(std::slice::from_ref(part))?),
                        _ => return Err(unsupported(&req.model, "non-text error tool result")),
                    }
                }
                if text.is_empty() {
                    text.push(raw(&serde_json::json!({"type":"text","text":"Tool failed with no output."}))?);
                }
                put(&mut tool, "content", &text)?;
                put(&mut tool, "is_error", &true)?;
                content.push(raw(&tool)?);
            } else {
                content.extend(emit_request_parts(std::slice::from_ref(part))?);
            }
        }
        if !images.is_empty() {
            content.push(raw(&serde_json::json!({"type":"text","text":"Attached image(s) from the tool result(s) above:"}))?);
            content.extend(images);
        }
            content
        };
        if content.is_empty() && msg.role == Role::Assistant {
            continue;
        }
        let role = match msg.role {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Developer => return Err(unsupported(&req.model, "developer messages")),
        };
        messages.push(WireMessage::Ordinary { role, content });
    }
    if messages.is_empty() {
        return Err(invalid());
    }
    put(&mut out, "messages", &messages)?;
    if !req.tools.is_empty() {
        let mut tools = Vec::new();
        for tool in &req.tools {
            match tool {
                ToolDef::Function {
                    name,
                    description,
                    parameters,
                    strict,
                } => {
                    let mut t = Object::new();
                    put(&mut t, "name", name)?;
                    optional(&mut t, "description", description)?;
                    t.insert("input_schema".into(), parameters.clone());
                    optional(&mut t, "strict", strict)?;
                    tools.push(raw_ordered(&t, &["name", "description", "input_schema", "strict", "eager_input_streaming", "defer_loading", "cache_control", "citations"])?);
                }
                ToolDef::ProviderNative { protocol: P, raw } => tools.push(raw.clone()),
                _ => return Err(unsupported(&req.model, "Anthropic provider-native tools")),
            }
        }
        put(&mut out, "tools", &tools)?;
    }
    if req.tool_choice.is_some() || req.parallel_tool_calls.is_some() {
        let mut c = Object::new();
        match req.tool_choice.as_ref().unwrap_or(&ToolChoice::Auto) {
            ToolChoice::Auto => put(&mut c, "type", "auto")?,
            ToolChoice::None => put(&mut c, "type", "none")?,
            ToolChoice::Required => put(&mut c, "type", "any")?,
            ToolChoice::Tool { name } => {
                put(&mut c, "type", "tool")?;
                put(&mut c, "name", name)?;
            }
        }
        if let Some(parallel) = req.parallel_tool_calls {
            put(&mut c, "disable_parallel_tool_use", &!parallel)?;
        }
        put(&mut out, "tool_choice", &c)?;
    }
    let mut output = out
        .remove("output_config")
        .map(|v| object(&v))
        .transpose()?
        .unwrap_or_default();
    if let Some(reasoning) = &req.reasoning {
        let thinking =
            if reasoning.effort == Some(Effort::None) || reasoning.budget_tokens == Some(0) {
                serde_json::json!({"type":"disabled"})
            } else if let Some(budget) = reasoning.budget_tokens {
                serde_json::json!({"type":"enabled","budget_tokens":budget})
            } else {
                serde_json::json!({"type":"adaptive"})
            };
        put(&mut out, "thinking", &thinking)?;
        if let Some(effort) = reasoning.effort.filter(|e| *e != Effort::None) {
            put(&mut output, "effort", &effort)?;
        }
    }
    if let Some(ResponseFormat::JsonSchema { schema, .. }) = &req.output.response_format {
        let mut f = Object::new();
        put(&mut f, "type", "json_schema")?;
        f.insert("schema".into(), schema.clone());
        put(&mut output, "format", &f)?;
    }
    if !output.is_empty() {
        out.insert("output_config".into(), raw_ordered(&output, &["format", "effort", "task_budget"])?);
    }
    encode_ordered(&out, &[
        "model", "messages", "system", "tools", "tool_choice", "betas", "metadata",
        "max_tokens", "thinking", "temperature", "context_management", "cache_control",
        "fallbacks", "fallback_credit_token", "output_config", "speed", "thread", "diagnostics", "stream",
    ])
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
#[test]
fn canonical_cache_ttl_omission_explicit_values_and_raw_unknowns_survive_roundtrip() {
    use crate::protocol::{emit_request, parse_request};
    use serde_json::Value;
    for (marker, expected) in [
        (r#"{"type":"ephemeral"}"#, Some(CacheTtl::ProviderDefault)),
        (r#"{"type":"ephemeral","ttl":"5m"}"#, Some(CacheTtl::FiveMinutes)),
        (r#"{"type":"ephemeral","ttl":"1h"}"#, Some(CacheTtl::OneHour)),
        (r#"{ "type":"ephemeral", "ttl":null }"#, None),
        (r#"{ "type":"ephemeral", "ttl":"future" }"#, None),
    ] {
        let block = format!(r#"{{"type":"text","text":"stable prefix","cache_control":{marker}}}"#);
        let input = format!(r#"{{"model":"claude-sonnet-4-6","max_tokens":64,"system":[{block}],"messages":[{{"role":"user","content":[{block},{{"type":"tool_result","tool_use_id":"fixture","content":[{block}]}}]}}]}}"#);
        let request = parse_request(WireProtocol::AnthropicMessages,input.as_bytes(),None).unwrap();
        match (&request.system[0], expected) {
            (ContentPart::Text { cache: Some(cache), .. }, Some(expected)) => assert_eq!(cache.ttl,expected),
            (ContentPart::ProviderNative { raw, .. }, None) => assert_eq!(raw.get(),block),
            (actual,expected) => panic!("incorrect TTL representation: {actual:?}, {expected:?}"),
        }
        // The canonical representation itself must retain the distinction when
        // persisted/resumed, not only the immediate parse->emit path.
        let persisted = serde_json::to_vec(&request).unwrap();
        let resumed = serde_json::from_slice(&persisted).unwrap();
        let first = emit_request(WireProtocol::AnthropicMessages,&resumed).unwrap();
        assert_eq!(first,emit_request(WireProtocol::AnthropicMessages,&request).unwrap());
        let value: Value = serde_json::from_slice(&first).unwrap();
        for pointer in ["/system/0/cache_control","/messages/0/content/0/cache_control","/messages/0/content/1/content/0/cache_control"] {
            assert_eq!(value.pointer(pointer),Some(&serde_json::from_str::<Value>(marker).unwrap()));
        }
        let wire = std::str::from_utf8(&first).unwrap();
        assert_eq!(wire.matches(&block).count(),3,"cache marker order/omission/raw span changed: {wire}");
        let parsed = parse_request(WireProtocol::AnthropicMessages,&first,None).unwrap();
        assert_eq!(first,emit_request(WireProtocol::AnthropicMessages,&parsed).unwrap());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[test]
fn disabled_thinking_keeps_output_effort_opaque_and_admits_sampling() {
    use crate::protocol::{emit_request, parse_request};
    use serde_json::{Value, json};
    const MODEL: &str = "claude-sonnet-4-6";
    let resolved = crate::catalog::ResolvedModel {
        requested_model: MODEL.into(), upstream_model: MODEL.into(),
        account: crate::ids::AccountId::new("synthetic-account"), account_label: "synthetic".into(),
        enabled: true, unavailable_reason: None, family: crate::provider::ProviderFamily::Anthropic,
        channel: crate::provider::Channel::ApiKey { workspace_id: None }, protocol: WireProtocol::AnthropicMessages, name: MODEL.into(),
        capabilities: crate::provider::anthropic::thinking::capabilities(MODEL).unwrap(),
        rule: Default::default(), stale: false, created_ms: 0, prefix_pinned: false,
    };
    let native = json!({"model":MODEL,"messages":[{"role":"user","content":"title"}],"max_tokens":32,
        "thinking":{"type":"disabled"},"temperature":1,"output_config":{"effort":"medium"}}).to_string();
    let request = parse_request(WireProtocol::AnthropicMessages, native.as_bytes(), None).unwrap();
    assert_eq!(request.reasoning.as_ref().and_then(|reasoning| reasoning.effort), Some(Effort::None));
    // The resolve gate admits sampling: thinking is disabled, not enabled by effort.
    let translated = resolved.translate_request(WireProtocol::AnthropicMessages, Bytes::from(native.clone()), None).unwrap();
    let translated: Value = serde_json::from_slice(&translated).unwrap();
    assert_eq!(translated["thinking"], json!({"type":"disabled"}));
    assert_eq!(translated["output_config"], json!({"effort":"medium"}));
    assert_eq!(translated["temperature"].as_f64(), Some(1.0));
    let emitted: Value = serde_json::from_slice(&emit_request(WireProtocol::AnthropicMessages, &request).unwrap()).unwrap();
    assert_eq!(emitted["thinking"], json!({"type":"disabled"}));
    assert_eq!(emitted["output_config"], json!({"effort":"medium"}));
    assert_eq!(emitted["temperature"].as_f64(), Some(1.0));
    // Enabled/adaptive thinking still takes its effort from output_config.
    for thinking in [json!({"type":"adaptive"}), json!({"type":"enabled","budget_tokens":2048})] {
        let body = json!({"model":MODEL,"messages":[{"role":"user","content":"hi"}],"max_tokens":4096,
            "thinking":thinking.clone(),"output_config":{"effort":"medium"}}).to_string();
        let request = parse_request(WireProtocol::AnthropicMessages, body.as_bytes(), None).unwrap();
        assert_eq!(request.reasoning.as_ref().and_then(|reasoning| reasoning.effort), Some(Effort::Medium));
        let emitted: Value = serde_json::from_slice(&emit_request(WireProtocol::AnthropicMessages, &request).unwrap()).unwrap();
        assert_eq!(emitted["thinking"], thinking);
        assert_eq!(emitted["output_config"], json!({"effort":"medium"}));
        let sampled = json!({"model":MODEL,"messages":[{"role":"user","content":"hi"}],"max_tokens":4096,
            "thinking":thinking.clone(),"temperature":1,"output_config":{"effort":"medium"}}).to_string();
        assert!(resolved.translate_request(WireProtocol::AnthropicMessages, Bytes::from(sampled), None).is_err(),
            "sampling remains rejected while thinking is enabled");
    }
}
