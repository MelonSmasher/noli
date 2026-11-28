//! OpenAI Chat Completions requests, including tool history and native extensions.
use super::request::*;
use super::{invalid, openai, unsupported};
use crate::canonical::*;
use bytes::Bytes;
const P: WireProtocol = WireProtocol::OpenAiChat;

pub fn parse_request(
    body: &[u8],
    url_model: Option<&str>,
) -> Result<CanonicalRequest, GatewayError> {
    let mut fields = decode(body)?;
    let mut req = empty(model(&mut fields, url_model)?);
    openai::common(&mut fields, &mut req)?;
    req.output.max_tokens = take(&mut fields, "max_completion_tokens")?;
    if let Some(legacy) = take(&mut fields, "max_tokens")? {
        if req.output.max_tokens.is_some() {
            return Err(invalid());
        }
        req.output.max_tokens = Some(legacy);
    }
    if let Some(stop) = fields.remove("stop") {
        req.output.stop = if let Ok(s) = stop.parse::<String>() {
            vec![s]
        } else {
            stop.parse().map_err(|_| invalid())?
        };
    }
    if let Some(format) = fields.remove("response_format") {
        req.output.response_format = Some(openai::format(format, false)?);
    }
    if let Some(effort) = take(&mut fields, "reasoning_effort")? {
        req.reasoning = Some(ReasoningConfig {
            effort: Some(effort),
            ..Default::default()
        });
    }
    if let Some(tools) = take(&mut fields, "tools")? {
        req.tools = openai::parse_tools(tools, P)?;
    }
    if let Some(choice) = fields.remove("tool_choice") {
        match openai::choice(choice.clone(), P) {
            Ok(choice) => req.tool_choice = Some(choice),
            Err(GatewayError::Capability { .. }) => {
                fields.insert("tool_choice".into(), choice);
            }
            Err(error) => return Err(error),
        }
    }
    if let Some(options) = fields.get("stream_options") {
        let value: serde_json::Value = options.parse().map_err(|_| invalid())?;
        if value == serde_json::json!({"include_usage":true}) {
            fields.remove("stream_options");
        }
    }
    let messages: Vec<RawJson> = required(&mut fields, "messages")?;
    for raw_message in messages {
        let mut msg = object(&raw_message)?;
        let role: String = required(&mut msg, "role")?;
        let mut content = if let Some(value) = msg.remove("content") {
            openai::parts(value, P)?
        } else {
            Vec::new()
        };
        if role == "tool" {
            let call_id = required(&mut msg, "tool_call_id")?;
            content = vec![ContentPart::ToolResult {
                call_id,
                content,
                is_error: false,
            }];
        }
        if let Some(calls) = take::<Vec<RawJson>>(&mut msg, "tool_calls")? {
            for call in calls {
                let mut c = object(&call)?;
                let id = required(&mut c, "id")?;
                if required::<String>(&mut c, "type")? != "function" {
                    return Err(unsupported(&req.model, "non-function Chat tool call"));
                }
                let mut f = object(&required(&mut c, "function")?)?;
                let name = required(&mut f, "name")?;
                let arguments =
                    RawJson::from_string(required(&mut f, "arguments")?).map_err(|_| invalid())?;
                if !c.is_empty() || !f.is_empty() {
                    return Err(unsupported(&req.model, "Chat tool call options"));
                }
                content.push(ContentPart::ToolCall {
                    id,
                    name,
                    arguments,
                });
            }
        }
        if let Some(reasoning) = take::<String>(&mut msg, "reasoning_content")? {
            content.insert(
                0,
                ContentPart::Reasoning {
                    text: Some(reasoning),
                    signature: None,
                    encrypted: None,
                    redacted: false,
                },
            );
        }
        if let Some(refusal) = take::<Option<String>>(&mut msg, "refusal")?.flatten() {
            content.push(ContentPart::Refusal { text: refusal });
        }
        if !msg.is_empty() {
            content = vec![native(P, raw_message)];
        }
        match role.as_str() {
            "system" if req.messages.is_empty() => req.system.extend(content),
            "system" => {
                return Err(unsupported(
                    &req.model,
                    "mid-conversation system instruction",
                ));
            }
            "developer" => req.messages.push(Message {
                role: Role::Developer,
                content,
            }),
            "user" | "tool" => req.messages.push(Message {
                role: Role::User,
                content,
            }),
            "assistant" => req.messages.push(Message {
                role: Role::Assistant,
                content,
            }),
            _ => return Err(invalid()),
        }
    }
    extras(&mut req, P, fields);
    Ok(req)
}

pub fn emit_request(req: &CanonicalRequest) -> Result<Bytes, GatewayError> {
    crate::translate::strict_tools::check_protocol(req, P)?;
    emit_request_checked(req)
}
pub(crate) fn emit_request_checked(req: &CanonicalRequest) -> Result<Bytes, GatewayError> {
    let mut out = base(req, P);
    openai::emit_common(&mut out, req)?;
    optional(&mut out, "max_completion_tokens", &req.output.max_tokens)?;
    if !req.output.stop.is_empty() {
        put(&mut out, "stop", &req.output.stop)?;
    }
    if let Some(format) = &req.output.response_format {
        out.insert(
            "response_format".into(),
            openai::emit_format(format, false)?,
        );
    }
    if let Some(reasoning) = &req.reasoning {
        let effort = reasoning.effort.ok_or_else(|| {
            unsupported(
                &req.model,
                "reasoning configuration without Chat effort mapping",
            )
        })?;
        put(&mut out, "reasoning_effort", &effort)?;
    }
    if !req.tools.is_empty() {
        put(&mut out, "tools", &openai::emit_tools(&req.tools, P)?)?;
    }
    if let Some(choice) = &req.tool_choice {
        out.insert("tool_choice".into(), openai::emit_choice(choice, P)?);
    }
    if req.stream {
        put(
            &mut out,
            "stream_options",
            &serde_json::json!({"include_usage":true}),
        )?;
    }
    let mut messages = Vec::<RawJson>::new();
    if !req.system.is_empty() {
        let mut msg = Object::new();
        put(&mut msg, "role", "system")?;
        put(
            &mut msg,
            "content",
            &openai::emit_parts(&req.system, P, false)?,
        )?;
        messages.push(raw(&msg)?);
    }
    for message in &req.messages {
        if let [
            ContentPart::ProviderNative {
                protocol: P,
                raw: native,
            },
        ] = message.content.as_slice()
            && object(native)?.contains_key("role")
        {
            messages.push(native.clone());
            continue;
        }
        let mut visible = Vec::new();
        let mut calls = Vec::new();
        let mut reasoning = String::new();
        let mut refusal = None;
        for part in &message.content {
            match part {
                ContentPart::ToolResult {
                    call_id,
                    content,
                    is_error: false,
                } => {
                    if message
                        .content
                        .iter()
                        .any(|part| !matches!(part, ContentPart::ToolResult { .. }))
                    {
                        return Err(unsupported(&req.model, "mixed Chat tool result message"));
                    }
                    let mut msg = Object::new();
                    put(&mut msg, "role", "tool")?;
                    put(&mut msg, "tool_call_id", call_id)?;
                    put(&mut msg, "content", &openai::emit_parts(content, P, false)?)?;
                    messages.push(raw(&msg)?);
                }
                ContentPart::ToolCall {
                    id,
                    name,
                    arguments,
                } => {
                    calls.push(serde_json::json!({"id":id,"type":"function","function":{"name":name,"arguments":arguments.get()}}));
                }
                ContentPart::Reasoning {
                    text: Some(text),
                    signature: None,
                    encrypted: None,
                    redacted: false,
                } => reasoning.push_str(text),
                ContentPart::Refusal { text } => {
                    if refusal.replace(text).is_some() {
                        return Err(unsupported(&req.model, "multiple Chat refusals"));
                    }
                }
                _ => visible.push(part.clone()),
            }
        }
        if !message.content.is_empty()
            && message
                .content
                .iter()
                .all(|part| matches!(part, ContentPart::ToolResult { .. }))
        {
            continue;
        }
        let mut msg = Object::new();
        put(
            &mut msg,
            "role",
            match message.role {
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Developer => "developer",
            },
        )?;
        put(
            &mut msg,
            "content",
            &openai::emit_parts(&visible, P, message.role == Role::Assistant)?,
        )?;
        if !calls.is_empty() {
            put(&mut msg, "tool_calls", &calls)?;
        }
        if !reasoning.is_empty() {
            put(&mut msg, "reasoning_content", &reasoning)?;
        }
        if let Some(text) = refusal {
            put(&mut msg, "refusal", text)?;
        }
        messages.push(raw(&msg)?);
    }
    put(&mut out, "messages", &messages)?;
    encode(&out)
}
