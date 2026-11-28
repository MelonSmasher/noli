//! OpenAI Responses HTTP, compact and WebSocket request bodies.
use super::request::*;
use super::{invalid, openai, unsupported};
use crate::canonical::*;
use bytes::Bytes;
const P: WireProtocol = WireProtocol::OpenAiResponses;
pub fn parse_request(
    body: &[u8],
    url_model: Option<&str>,
) -> Result<CanonicalRequest, GatewayError> {
    let mut fields = decode(body)?;
    if take::<String>(&mut fields, "type")?.is_some_and(|kind| kind != "response.create") {
        return Err(invalid());
    }
    let mut req = empty(model(&mut fields, url_model)?);
    openai::common(&mut fields, &mut req)?;
    req.output.max_tokens = take(&mut fields, "max_output_tokens")?;
    if let Some(instructions) = take(&mut fields, "instructions")? {
        req.system.push(text(instructions));
    }
    if let Some(reasoning) = fields.remove("reasoning") {
        let mut r = object(&reasoning)?;
        let effort = take(&mut r, "effort")?;
        let summary = take(&mut r, "summary")?;
        if !r.is_empty() {
            fields.insert("reasoning".into(), reasoning);
        } else {
            req.reasoning = Some(ReasoningConfig {
                effort,
                summary,
                ..Default::default()
            });
        }
    }
    if let Some(include) = fields.get("include") {
        let values: Vec<String> = include.parse().map_err(|_| invalid())?;
        if values == ["reasoning.encrypted_content"] {
            req.reasoning.get_or_insert_default().include_encrypted = true;
            fields.remove("include");
        }
    }
    if let Some(text_options) = fields.remove("text") {
        let mut t = object(&text_options)?;
        if let Some(format) = t.remove("format") {
            req.output.response_format = Some(openai::format(format, true)?);
        }
        if !t.is_empty() {
            fields.insert("text".into(), raw(&t)?);
        }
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
    let input = fields.remove("input").ok_or_else(invalid)?;
    if let Ok(s) = input.parse::<String>() {
        req.messages.push(Message {
            role: Role::User,
            content: vec![text(s)],
        });
    } else {
        let items: Vec<RawJson> = input.parse().map_err(|_| invalid())?;
        for item in items {
            let mut f = object(&item)?;
            let kind = take::<String>(&mut f, "type")?.unwrap_or_else(|| "message".into());
            let (role, content) = match kind.as_str() {
                "message" => {
                    let role: String = required(&mut f, "role")?;
                    let content = openai::parts(f.remove("content").ok_or_else(invalid)?, P)?;
                    let role = match role.as_str() {
                        "user" => Role::User,
                        "assistant" => Role::Assistant,
                        "developer" | "system" => Role::Developer,
                        _ => return Err(invalid()),
                    };
                    (role, content)
                }
                "function_call" => {
                    let id = required(&mut f, "call_id")?;
                    let name = required(&mut f, "name")?;
                    let arguments = RawJson::from_string(required(&mut f, "arguments")?)
                        .map_err(|_| invalid())?;
                    (
                        Role::Assistant,
                        vec![ContentPart::ToolCall {
                            id,
                            name,
                            arguments,
                        }],
                    )
                }
                "function_call_output" => {
                    let call_id = required(&mut f, "call_id")?;
                    let content = openai::parts(f.remove("output").ok_or_else(invalid)?, P)?;
                    (
                        Role::User,
                        vec![ContentPart::ToolResult {
                            call_id,
                            content,
                            is_error: false,
                        }],
                    )
                }
                "reasoning" => {
                    let item_id = take(&mut f, "id")?;
                    let encrypted: Option<String> = take(&mut f, "encrypted_content")?;
                    let summaries: Vec<RawJson> = take(&mut f, "summary")?.unwrap_or_default();
                    let mut texts = Vec::new();
                    for summary in summaries {
                        let mut s = object(&summary)?;
                        if required::<String>(&mut s, "type")? != "summary_text" {
                            return Err(unsupported(&req.model, "reasoning summary kind"));
                        }
                        texts.push(required::<String>(&mut s, "text")?);
                        if !s.is_empty() {
                            return Err(unsupported(&req.model, "reasoning summary metadata"));
                        }
                    }
                    if texts.len() > 1 || (encrypted.is_none() && item_id.is_some()) {
                        (Role::Assistant, vec![native(P, item.clone())])
                    } else {
                        (
                            Role::Assistant,
                            vec![ContentPart::Reasoning {
                                text: texts.pop(),
                                signature: None,
                                encrypted: encrypted.map(|data| EncryptedReasoning {
                                    item_id,
                                    data,
                                    origin: None,
                                }),
                                redacted: false,
                            }],
                        )
                    }
                }
                _ => (Role::Assistant, vec![native(P, item.clone())]),
            };
            let content = if f.is_empty() {
                content
            } else {
                vec![native(P, item)]
            };
            // Adjacent function calls belong to a single assistant tool turn.
            let calls = content
                .iter()
                .all(|c| matches!(c, ContentPart::ToolCall { .. }));
            if calls
                && let Some(last) = req.messages.last_mut()
                && last.role == Role::Assistant
                && last
                    .content
                    .iter()
                    .all(|c| matches!(c, ContentPart::ToolCall { .. }))
            {
                last.content.extend(content);
            } else {
                req.messages.push(Message { role, content });
            }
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
    optional(&mut out, "max_output_tokens", &req.output.max_tokens)?;
    if !req.system.is_empty() {
        let mut instructions = String::new();
        for part in &req.system {
            if let ContentPart::Text { text, cache: None } = part {
                instructions.push_str(text);
            } else {
                return Err(unsupported(&req.model, "Responses system content"));
            }
        }
        put(&mut out, "instructions", &instructions)?;
    }
    if let Some(reasoning) = &req.reasoning {
        let mut r = Object::new();
        optional(&mut r, "effort", &reasoning.effort)?;
        optional(&mut r, "summary", &reasoning.summary)?;
        if r.is_empty() && !reasoning.include_encrypted {
            return Err(unsupported(
                &req.model,
                "reasoning configuration without Responses mapping",
            ));
        }
        if !r.is_empty() {
            put(&mut out, "reasoning", &r)?;
        }
        if reasoning.include_encrypted {
            put(&mut out, "include", &["reasoning.encrypted_content"])?;
        }
    }
    if let Some(format) = &req.output.response_format {
        let mut t = out
            .remove("text")
            .map(|r| object(&r))
            .transpose()?
            .unwrap_or_default();
        t.insert("format".into(), openai::emit_format(format, true)?);
        put(&mut out, "text", &t)?;
    }
    if !req.tools.is_empty() {
        put(&mut out, "tools", &openai::emit_tools(&req.tools, P)?)?;
    }
    if let Some(choice) = &req.tool_choice {
        out.insert("tool_choice".into(), openai::emit_choice(choice, P)?);
    }
    let mut input = Vec::new();
    for message in &req.messages {
        let mut pending = Vec::new();
        for part in &message.content {
            let standalone = matches!(
                part,
                ContentPart::ToolCall { .. }
                    | ContentPart::ToolResult { .. }
                    | ContentPart::Reasoning { .. }
                    | ContentPart::ProviderNative { .. }
            );
            if standalone && !pending.is_empty() {
                input.push(message_item(message.role, &pending)?);
                pending.clear();
            }
            match part{
                ContentPart::ToolCall{id,name,arguments}=>input.push(raw(&serde_json::json!({"type":"function_call","call_id":id,"name":name,"arguments":arguments.get()}))?),
                ContentPart::ToolResult{call_id,content,is_error:false}=>{
                    let output=if let [ContentPart::Text{text,cache:None}]=content.as_slice(){raw(text)?}else{raw(&openai::emit_parts(content,P,false)?)?};
                    let mut item=Object::new();put(&mut item,"type","function_call_output")?;put(&mut item,"call_id",call_id)?;item.insert("output".into(),output);input.push(raw(&item)?);
                }
                ContentPart::Reasoning{text,signature:None,encrypted,redacted:false}=>{
                    let mut item=Object::new();put(&mut item,"type","reasoning")?;
                    let summary:Vec<_>=text.iter().map(|s|serde_json::json!({"type":"summary_text","text":s})).collect();put(&mut item,"summary",&summary)?;
                    if let Some(encrypted)=encrypted{optional(&mut item,"id",&encrypted.item_id)?;put(&mut item,"encrypted_content",&encrypted.data)?;}
                    input.push(raw(&item)?);
                }
                ContentPart::ProviderNative{protocol:P,raw:native}=>input.push(native.clone()),
                _=>pending.push(part.clone()),
            }
        }
        if !pending.is_empty() {
            input.push(message_item(message.role, &pending)?);
        }
    }
    put(&mut out, "input", &input)?;
    encode(&out)
}
fn message_item(role: Role, parts: &[ContentPart]) -> Result<RawJson, GatewayError> {
    let mut msg = Object::new();
    put(&mut msg, "type", "message")?;
    put(
        &mut msg,
        "role",
        match role {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Developer => "developer",
        },
    )?;
    put(
        &mut msg,
        "content",
        &openai::emit_parts(parts, P, role == Role::Assistant)?,
    )?;
    raw(&msg)
}
