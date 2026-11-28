//! Gemini generateContent requests. Missing call identities remain native.
use super::request::*;
use super::{invalid, unsupported};
use crate::canonical::*;
use bytes::Bytes;
const P: WireProtocol = WireProtocol::GeminiGenerate;
pub fn parse_request(
    body: &[u8],
    url_model: Option<&str>,
) -> Result<CanonicalRequest, GatewayError> {
    let mut f = decode(body)?;
    let mut req = empty(model(&mut f, url_model)?);
    if let Some(system) = f.remove("systemInstruction") {
        let mut s = object(&system)?;
        let parts = required(&mut s, "parts")?;
        if take::<String>(&mut s, "role")?.is_some_and(|r| r != "system" && r != "user") {
            return Err(invalid());
        }
        if !s.is_empty() {
            return Err(unsupported(&req.model, "Gemini system metadata"));
        }
        req.system = parse_parts(parts)?;
    }
    let contents: Vec<RawJson> = required(&mut f, "contents")?;
    let mut calls = std::collections::BTreeMap::<String, String>::new();
    for raw in contents {
        let mut c = object(&raw)?;
        let role = match required::<String>(&mut c, "role")?.as_str() {
            "user" => Role::User,
            "model" => Role::Assistant,
            _ => return Err(invalid()),
        };
        let mut content = parse_parts(required(&mut c, "parts")?)?;
        for part in &mut content {
            if let ContentPart::ToolCall { id, name, .. } = part {
                calls.insert(id.clone(), name.clone());
            } else if let ContentPart::ProviderNative { raw, .. } = part {
                let mut fields = object(raw)?;
                if let Some(response) = fields.remove("functionResponse") {
                    let mut response = object(&response)?;
                    let id: Option<String> = take(&mut response, "id")?;
                    let name: String = required(&mut response, "name")?;
                    let mut output = object(&required(&mut response, "response")?)?;
                    if let Some(id) = id.filter(|id| calls.get(id) == Some(&name)) {
                        let error = output.contains_key("error");
                        let result = output.remove(if error { "error" } else { "result" });
                        if fields.is_empty()
                            && response.is_empty()
                            && output.is_empty()
                            && let Some(result) = result
                            && let Ok(text) = result.parse::<String>()
                        {
                            *part = ContentPart::ToolResult {
                                call_id: id,
                                content: vec![super::request::text(text)],
                                is_error: error,
                            };
                        }
                    }
                }
            }
        }
        if !c.is_empty() {
            return Err(unsupported(&req.model, "Gemini content metadata"));
        }
        req.messages.push(Message { role, content });
    }
    if let Some(tools) = take::<Vec<RawJson>>(&mut f, "tools")? {
        for raw in tools {
            let mut t = object(&raw)?;
            if let Some(declarations) = take::<Vec<RawJson>>(&mut t, "functionDeclarations")? {
                if !t.is_empty() {
                    req.tools.push(ToolDef::ProviderNative { protocol: P, raw });
                    continue;
                }
                for declaration in declarations {
                    let mut d = object(&declaration)?;
                    let name = required(&mut d, "name")?;
                    let description = take(&mut d, "description")?;
                    let parameters = d
                        .remove("parametersJsonSchema")
                        .or_else(|| d.remove("parameters"))
                        .unwrap_or(super::request::raw(&serde_json::json!({"type":"object"}))?);
                    if !d.is_empty() {
                        return Err(unsupported(
                            &req.model,
                            "Gemini function declaration metadata",
                        ));
                    }
                    req.tools.push(ToolDef::Function {
                        name,
                        description,
                        parameters,
                        strict: None,
                    });
                }
            } else {
                req.tools.push(ToolDef::ProviderNative { protocol: P, raw });
            }
        }
    }
    if let Some(config) = f.remove("toolConfig") {
        let mut t = object(&config)?;
        let mut c = object(&required(&mut t, "functionCallingConfig")?)?;
        let mode: String = required(&mut c, "mode")?;
        let names: Vec<String> = take(&mut c, "allowedFunctionNames")?.unwrap_or_default();
        req.tool_choice = match (mode.as_str(), names.as_slice()) {
            ("AUTO", []) => Some(ToolChoice::Auto),
            ("NONE", []) => Some(ToolChoice::None),
            ("ANY", []) => Some(ToolChoice::Required),
            ("ANY", [name]) => Some(ToolChoice::Tool { name: name.clone() }),
            _ => {
                f.insert("toolConfig".into(), config);
                None
            }
        };
        if !t.is_empty() || !c.is_empty() {
            return Err(unsupported(&req.model, "Gemini tool configuration"));
        }
    }
    if let Some(config) = f.remove("generationConfig") {
        let mut g = object(&config)?;
        req.output.max_tokens = take(&mut g, "maxOutputTokens")?;
        req.output.temperature = take(&mut g, "temperature")?;
        req.output.top_p = take(&mut g, "topP")?;
        req.output.stop = take(&mut g, "stopSequences")?.unwrap_or_default();
        if let Some(mime) = take::<String>(&mut g, "responseMimeType")? {
            let schema = g
                .remove("responseJsonSchema")
                .or_else(|| g.remove("responseSchema"));
            req.output.response_format = Some(match (mime.as_str(), schema) {
                ("text/plain", None) => ResponseFormat::Text,
                ("application/json", None) => ResponseFormat::JsonObject,
                ("application/json", Some(schema)) => ResponseFormat::JsonSchema {
                    name: String::new(),
                    schema,
                    strict: None,
                },
                _ => return Err(unsupported(&req.model, "Gemini response MIME type")),
            });
        }
        if let Some(thinking) = g.remove("thinkingConfig") {
            let mut t = object(&thinking)?;
            let budget: Option<i64> = take(&mut t, "thinkingBudget")?;
            let level: Option<String> = take(&mut t, "thinkingLevel")?;
            let include: Option<bool> = take(&mut t, "includeThoughts")?;
            if !t.is_empty() || budget.is_some_and(|b| b < 0) || include.is_some() {
                g.insert("thinkingConfig".into(), thinking);
            } else {
                let effort = level
                    .map(|l| l.to_ascii_lowercase().parse().map_err(|_| invalid()))
                    .transpose()?;
                req.reasoning = Some(ReasoningConfig {
                    effort,
                    budget_tokens: budget
                        .map(|b| u32::try_from(b).map_err(|_| invalid()))
                        .transpose()?,
                    ..Default::default()
                });
            }
        }
        if !g.is_empty() {
            f.insert("generationConfig".into(), raw(&g)?);
        }
    }
    extras(&mut req, P, f);
    Ok(req)
}
pub(crate) fn parse_parts(value: RawJson) -> Result<Vec<ContentPart>, GatewayError> {
    let parts: Vec<RawJson> = value.parse().map_err(|_| invalid())?;
    parts
        .into_iter()
        .map(|raw| {
            let mut p = object(&raw)?;
            let thought: bool = take(&mut p, "thought")?.unwrap_or(false);
            let signature: Option<String> = take(&mut p, "thoughtSignature")?;
            let part = if let Some(s) = take::<String>(&mut p, "text")? {
                if thought {
                    ContentPart::Reasoning {
                        text: Some(s),
                        signature: signature.map(|value| Signature {
                            value,
                            origin: None,
                        }),
                        encrypted: None,
                        redacted: false,
                    }
                } else if signature.is_some() {
                    return Ok(native(P, raw));
                } else {
                    text(s)
                }
            } else if let Some(data) = p.remove("inlineData") {
                if thought || signature.is_some() {
                    return Ok(native(P, raw));
                }
                let mut d = object(&data)?;
                let media_type: String = required(&mut d, "mimeType")?;
                let data = required(&mut d, "data")?;
                if !d.is_empty() {
                    return Ok(native(P, raw));
                }
                let image = media_type.starts_with("image/");
                let audio = media_type.strip_prefix("audio/").map(str::to_owned);
                let source = MediaSource::Inline { media_type, data };
                if image {
                    ContentPart::Image {
                        source,
                        detail: None,
                    }
                } else if let Some(format) = audio {
                    ContentPart::Audio { source, format }
                } else {
                    ContentPart::File {
                        source,
                        mime: None,
                        name: None,
                    }
                }
            } else if let Some(data) = p.remove("fileData") {
                if thought || signature.is_some() {
                    return Ok(native(P, raw));
                }
                let mut d = object(&data)?;
                let mime: String = required(&mut d, "mimeType")?;
                let source = url_source(&required::<String>(&mut d, "fileUri")?)?;
                if !d.is_empty() {
                    return Ok(native(P, raw));
                }
                // MIME is required for Gemini URLs; canonical Image cannot carry it.
                if mime.starts_with("image/") || mime.starts_with("audio/") {
                    return Ok(native(P, raw));
                }
                ContentPart::File {
                    source,
                    mime: Some(mime),
                    name: None,
                }
            } else if let Some(call) = p.remove("functionCall") {
                if thought || signature.is_some() {
                    return Ok(native(P, raw));
                }
                let mut c = object(&call)?;
                let Some(id) = take(&mut c, "id")? else {
                    return Ok(native(P, raw));
                };
                let name = required(&mut c, "name")?;
                let arguments = c.remove("args").ok_or_else(invalid)?;
                if !c.is_empty() {
                    return Ok(native(P, raw));
                }
                ContentPart::ToolCall {
                    id,
                    name,
                    arguments,
                }
            } else {
                return Ok(native(P, raw));
            };
            if p.is_empty() {
                Ok(part)
            } else {
                Ok(native(P, raw))
            }
        })
        .collect()
}
pub(crate) fn emit_parts(
    parts: &[ContentPart],
    calls: &std::collections::BTreeMap<String, String>,
) -> Result<Vec<RawJson>, GatewayError> {
    parts.iter().map(|part|{
        let mut p=Object::new();match part{
            ContentPart::Text{text,cache:None}=>put(&mut p,"text",text)?,
            ContentPart::Reasoning{text:Some(text),signature,encrypted:None,redacted:false}=>{put(&mut p,"text",text)?;put(&mut p,"thought",&true)?;if let Some(sig)=signature{put(&mut p,"thoughtSignature",&sig.value)?;}},
            ContentPart::Image{source:MediaSource::Inline{media_type,data},detail:None}|ContentPart::File{source:MediaSource::Inline{media_type,data},mime:None,name:None}|ContentPart::Audio{source:MediaSource::Inline{media_type,data},..}=>put(&mut p,"inlineData",&serde_json::json!({"mimeType":media_type,"data":data}))?,
            ContentPart::File{source:MediaSource::Url{url},mime:Some(mime),name:None}=>put(&mut p,"fileData",&serde_json::json!({"mimeType":mime,"fileUri":url}))?,
            ContentPart::ToolCall{id,name,arguments}=>{let mut c=Object::new();put(&mut c,"id",id)?;put(&mut c,"name",name)?;c.insert("args".into(),arguments.clone());put(&mut p,"functionCall",&c)?;},
            ContentPart::ToolResult{call_id,content,is_error}=>{
                let name=calls.get(call_id).ok_or_else(||unsupported("","unpaired Gemini tool result"))?;
                let [ContentPart::Text{text,cache:None}]=content.as_slice()else{return Err(unsupported("","Gemini multimodal tool result"));};
                put(&mut p,"functionResponse",&serde_json::json!({"id":call_id,"name":name,"response":{if *is_error{"error"}else{"result"}:text}}))?;
            }
            ContentPart::ProviderNative{protocol:P,raw}=>return Ok(raw.clone()),
            _=>return Err(unsupported("","Gemini content part")),
        }raw(&p)
    }).collect()
}
pub fn emit_request(req: &CanonicalRequest) -> Result<Bytes, GatewayError> {
    crate::translate::strict_tools::check_protocol(req, P)?;
    emit_request_checked(req)
}
pub(crate) fn emit_request_checked(req: &CanonicalRequest) -> Result<Bytes, GatewayError> {
    let mut out = base(req, P);
    let mut calls = std::collections::BTreeMap::new();
    for m in &req.messages {
        for part in &m.content {
            if let ContentPart::ToolCall { id, name, .. } = part {
                calls.insert(id.clone(), name.clone());
            }
        }
    }
    if !req.system.is_empty() {
        let mut system = Object::new();
        put(&mut system, "parts", &emit_parts(&req.system, &calls)?)?;
        put(&mut out, "systemInstruction", &system)?;
    }
    let mut contents = Vec::new();
    for m in &req.messages {
        let mut message = Object::new();
        put(
            &mut message,
            "role",
            match m.role {
                Role::User => "user",
                Role::Assistant => "model",
                Role::Developer => return Err(unsupported(&req.model, "Gemini developer message")),
            },
        )?;
        put(&mut message, "parts", &emit_parts(&m.content, &calls)?)?;
        contents.push(message);
    }
    put(&mut out, "contents", &contents)?;
    if !req.tools.is_empty() {
        let mut tools = Vec::new();
        let mut functions = Vec::new();
        for t in &req.tools {
            match t {
                ToolDef::Function {
                    name,
                    description,
                    parameters,
                    strict: None | Some(false),
                } => {
                    let mut f = Object::new();
                    put(&mut f, "name", name)?;
                    optional(&mut f, "description", description)?;
                    f.insert("parametersJsonSchema".into(), parameters.clone());
                    functions.push(raw(&f)?);
                }
                ToolDef::ProviderNative { protocol: P, raw } => tools.push(raw.clone()),
                _ => return Err(unsupported(&req.model, "Gemini strict/native tools")),
            }
        }
        if !functions.is_empty() {
            let mut declarations = Object::new();
            put(&mut declarations, "functionDeclarations", &functions)?;
            tools.push(raw(&declarations)?);
        }
        put(&mut out, "tools", &tools)?;
    }
    if let Some(choice) = &req.tool_choice {
        let config = match choice {
            ToolChoice::Auto => serde_json::json!({"mode":"AUTO"}),
            ToolChoice::None => serde_json::json!({"mode":"NONE"}),
            ToolChoice::Required => serde_json::json!({"mode":"ANY"}),
            ToolChoice::Tool { name } => {
                serde_json::json!({"mode":"ANY","allowedFunctionNames":[name]})
            }
        };
        put(
            &mut out,
            "toolConfig",
            &serde_json::json!({"functionCallingConfig":config}),
        )?;
    }
    let mut generation = out
        .remove("generationConfig")
        .map(|v| object(&v))
        .transpose()?
        .unwrap_or_default();
    optional(&mut generation, "maxOutputTokens", &req.output.max_tokens)?;
    optional(&mut generation, "temperature", &req.output.temperature)?;
    optional(&mut generation, "topP", &req.output.top_p)?;
    if !req.output.stop.is_empty() {
        put(&mut generation, "stopSequences", &req.output.stop)?;
    }
    if let Some(format) = &req.output.response_format {
        put(
            &mut generation,
            "responseMimeType",
            if matches!(format, ResponseFormat::Text) {
                "text/plain"
            } else {
                "application/json"
            },
        )?;
        if let ResponseFormat::JsonSchema { schema, .. } = format {
            generation.insert("responseJsonSchema".into(), schema.clone());
        }
    }
    if let Some(reasoning) = &req.reasoning {
        let mut t = Object::new();
        optional(&mut t, "thinkingBudget", &reasoning.budget_tokens)?;
        if let Some(effort) = reasoning.effort {
            if effort == Effort::None {
                return Err(unsupported(
                    &req.model,
                    "Gemini disabled reasoning requires a model-declared zero budget",
                ));
            }
            put(
                &mut t,
                "thinkingLevel",
                &effort.as_str().to_ascii_uppercase(),
            )?;
        }
        put(&mut generation, "thinkingConfig", &t)?;
    }
    if !generation.is_empty() {
        put(&mut out, "generationConfig", &generation)?;
    }
    encode(&out)
}
