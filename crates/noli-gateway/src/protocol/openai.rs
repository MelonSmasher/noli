use super::request::*;
use super::{invalid, unsupported};
use crate::canonical::*;

pub(crate) fn parts(
    value: RawJson,
    protocol: WireProtocol,
) -> Result<Vec<ContentPart>, GatewayError> {
    if value.get() == "null" {
        return Ok(Vec::new());
    }
    if let Ok(s) = value.parse::<String>() {
        return Ok(vec![text(s)]);
    }
    let values: Vec<RawJson> = value.parse().map_err(|_| invalid())?;
    values.into_iter().map(|raw| part(raw, protocol)).collect()
}
fn part(raw: RawJson, protocol: WireProtocol) -> Result<ContentPart, GatewayError> {
    let mut fields = object(&raw)?;
    let kind: String = required(&mut fields, "type")?;
    let parsed = match kind.as_str() {
        "text" | "input_text" | "output_text" => text(required(&mut fields, "text")?),
        "refusal" => ContentPart::Refusal {
            text: required(&mut fields, "refusal")?,
        },
        "image_url" => {
            let mut image = object(&required(&mut fields, "image_url")?)?;
            let source = url_source(&required::<String>(&mut image, "url")?)?;
            let detail = take(&mut image, "detail")?;
            if !image.is_empty() {
                return Ok(native(protocol, raw));
            }
            ContentPart::Image { source, detail }
        }
        "input_image" => {
            let detail = take(&mut fields, "detail")?;
            let source = if let Some(url) = take::<String>(&mut fields, "image_url")? {
                url_source(&url)?
            } else {
                MediaSource::ProviderFile {
                    file_id: required(&mut fields, "file_id")?,
                }
            };
            ContentPart::Image { source, detail }
        }
        "input_audio" => {
            let mut audio = object(&required(&mut fields, "input_audio")?)?;
            let format: String = required(&mut audio, "format")?;
            let data: String = required(&mut audio, "data")?;
            if !audio.is_empty() {
                return Ok(native(protocol, raw));
            }
            ContentPart::Audio {
                source: MediaSource::Inline {
                    media_type: format!("audio/{format}"),
                    data,
                },
                format,
            }
        }
        "file" | "input_file" => {
            let mut file = if kind == "file" {
                object(&required(&mut fields, "file")?)?
            } else {
                std::mem::take(&mut fields)
            };
            let name = take(&mut file, "filename")?;
            let source = if let Some(id) = take(&mut file, "file_id")? {
                MediaSource::ProviderFile { file_id: id }
            } else if let Some(data) = take::<String>(&mut file, "file_data")? {
                url_source(&data)?
            } else {
                url_source(&required::<String>(&mut file, "file_url")?)?
            };
            if !file.is_empty() {
                return Ok(native(protocol, raw));
            }
            ContentPart::File {
                source,
                mime: None,
                name,
            }
        }
        _ => return Ok(native(protocol, raw)),
    };
    if fields.is_empty() {
        Ok(parsed)
    } else {
        Ok(native(protocol, raw))
    }
}

pub(crate) fn emit_parts(
    parts: &[ContentPart],
    protocol: WireProtocol,
    assistant: bool,
) -> Result<Vec<RawJson>, GatewayError> {
    parts
        .iter()
        .map(|part| emit_part(part, protocol, assistant))
        .collect()
}
fn emit_part(
    part: &ContentPart,
    protocol: WireProtocol,
    assistant: bool,
) -> Result<RawJson, GatewayError> {
    let responses = protocol != WireProtocol::OpenAiChat;
    let mut out = Object::new();
    match part {
        ContentPart::Text { text, cache: None } => {
            put(
                &mut out,
                "type",
                if responses {
                    if assistant {
                        "output_text"
                    } else {
                        "input_text"
                    }
                } else {
                    "text"
                },
            )?;
            put(&mut out, "text", text)?;
        }
        ContentPart::Image { source, detail } => {
            if responses {
                put(&mut out, "type", "input_image")?;
                if let MediaSource::ProviderFile { file_id } = source {
                    put(&mut out, "file_id", file_id)?;
                } else {
                    put(&mut out, "image_url", &source_url(source)?)?;
                }
                optional(&mut out, "detail", detail)?;
            } else {
                put(&mut out, "type", "image_url")?;
                let mut image = Object::new();
                put(&mut image, "url", &source_url(source)?)?;
                optional(&mut image, "detail", detail)?;
                put(&mut out, "image_url", &image)?;
            }
        }
        ContentPart::File { source, mime, name } => {
            if mime.is_some() {
                return Err(unsupported("", "separate document MIME metadata in OpenAI"));
            }
            let mut file = Object::new();
            optional(&mut file, "filename", name)?;
            match source {
                MediaSource::ProviderFile { file_id } => put(&mut file, "file_id", file_id)?,
                MediaSource::Inline { .. } => put(&mut file, "file_data", &source_url(source)?)?,
                MediaSource::Url { url } if responses => put(&mut file, "file_url", url.as_str())?,
                _ => return Err(unsupported("", "document media source")),
            }
            put(
                &mut out,
                "type",
                if responses { "input_file" } else { "file" },
            )?;
            if responses {
                out.extend(file);
            } else {
                put(&mut out, "file", &file)?;
            }
        }
        ContentPart::Audio {
            source: MediaSource::Inline { data, .. },
            format,
        } if !responses => {
            put(&mut out, "type", "input_audio")?;
            put(
                &mut out,
                "input_audio",
                &serde_json::json!({"data":data,"format":format}),
            )?;
        }
        ContentPart::Refusal { text } => {
            put(&mut out, "type", "refusal")?;
            put(&mut out, "refusal", text)?;
        }
        ContentPart::ProviderNative {
            protocol: origin,
            raw,
        } if *origin == protocol => return Ok(raw.clone()),
        _ => return Err(unsupported("", "content part in OpenAI message")),
    }
    raw(&out)
}

pub(crate) fn parse_tools(
    values: Vec<RawJson>,
    protocol: WireProtocol,
) -> Result<Vec<ToolDef>, GatewayError> {
    values
        .into_iter()
        .map(|raw| {
            let mut outer = object(&raw)?;
            let kind: String = required(&mut outer, "type")?;
            if kind != "function" {
                return Ok(ToolDef::ProviderNative { protocol, raw });
            }
            let mut fields = if protocol == WireProtocol::OpenAiChat {
                object(&required(&mut outer, "function")?)?
            } else {
                std::mem::take(&mut outer)
            };
            let name = required(&mut fields, "name")?;
            let description = take(&mut fields, "description")?;
            let parameters = fields.remove("parameters").ok_or_else(invalid)?;
            // RawJson was syntax-checked during request decoding. Avoid parsing
            // or allocating the native schema tree merely to check its root.
            if !parameters.get().trim_start().starts_with('{') {
                return Err(invalid());
            }
            let strict = take(&mut fields, "strict")?;
            if !fields.is_empty() || !outer.is_empty() {
                Ok(ToolDef::ProviderNative { protocol, raw })
            } else {
                Ok(ToolDef::Function {
                    name,
                    description,
                    parameters,
                    strict,
                })
            }
        })
        .collect()
}
pub(crate) fn emit_tools(
    tools: &[ToolDef],
    protocol: WireProtocol,
) -> Result<Vec<RawJson>, GatewayError> {
    tools
        .iter()
        .map(|tool| match tool {
            ToolDef::ProviderNative {
                protocol: origin,
                raw,
            } if *origin == protocol => Ok(raw.clone()),
            ToolDef::Function {
                name,
                description,
                parameters,
                strict,
            } => {
                let mut function = Object::new();
                put(&mut function, "name", name)?;
                optional(&mut function, "description", description)?;
                function.insert("parameters".to_owned(), parameters.clone());
                optional(&mut function, "strict", strict)?;
                let mut out = Object::new();
                put(&mut out, "type", "function")?;
                if protocol == WireProtocol::OpenAiChat {
                    put(&mut out, "function", &function)?;
                } else {
                    out.extend(function);
                }
                raw(&out)
            }
            _ => Err(unsupported("", "provider-native tool")),
        })
        .collect()
}
pub(crate) fn choice(value: RawJson, protocol: WireProtocol) -> Result<ToolChoice, GatewayError> {
    if let Ok(s) = value.parse::<String>() {
        return match s.as_str() {
            "auto" => Ok(ToolChoice::Auto),
            "none" => Ok(ToolChoice::None),
            "required" => Ok(ToolChoice::Required),
            _ => Err(invalid()),
        };
    }
    let mut obj = object(&value)?;
    if required::<String>(&mut obj, "type")? != "function" {
        return Err(unsupported("", "native tool choice"));
    }
    let name = if protocol == WireProtocol::OpenAiChat {
        let mut f = object(&required(&mut obj, "function")?)?;
        let name = required(&mut f, "name")?;
        if !f.is_empty() {
            return Err(unsupported("", "tool choice options"));
        }
        name
    } else {
        required(&mut obj, "name")?
    };
    if !obj.is_empty() {
        return Err(unsupported("", "tool choice options"));
    }
    Ok(ToolChoice::Tool { name })
}
pub(crate) fn emit_choice(
    choice: &ToolChoice,
    protocol: WireProtocol,
) -> Result<RawJson, GatewayError> {
    match choice {
        ToolChoice::Auto => raw("auto"),
        ToolChoice::None => raw("none"),
        ToolChoice::Required => raw("required"),
        ToolChoice::Tool { name } if protocol == WireProtocol::OpenAiChat => {
            raw(&serde_json::json!({"type":"function","function":{"name":name}}))
        }
        ToolChoice::Tool { name } => raw(&serde_json::json!({"type":"function","name":name})),
    }
}
pub(crate) fn format(value: RawJson, responses: bool) -> Result<ResponseFormat, GatewayError> {
    let mut obj = object(&value)?;
    let kind: String = required(&mut obj, "type")?;
    let format = match kind.as_str() {
        "text" => ResponseFormat::Text,
        "json_object" => ResponseFormat::JsonObject,
        "json_schema" => {
            let mut schema = if responses {
                std::mem::take(&mut obj)
            } else {
                object(&required(&mut obj, "json_schema")?)?
            };
            let name = required(&mut schema, "name")?;
            let strict = take(&mut schema, "strict")?;
            let schema_json = schema.remove("schema").ok_or_else(invalid)?;
            if !schema.is_empty() {
                return Err(unsupported("", "JSON schema output options"));
            }
            ResponseFormat::JsonSchema {
                name,
                schema: schema_json,
                strict,
            }
        }
        _ => return Err(invalid()),
    };
    if !obj.is_empty() {
        return Err(unsupported("", "response format options"));
    }
    Ok(format)
}
pub(crate) fn emit_format(
    format: &ResponseFormat,
    responses: bool,
) -> Result<RawJson, GatewayError> {
    let mut out = Object::new();
    match format {
        ResponseFormat::Text => put(&mut out, "type", "text")?,
        ResponseFormat::JsonObject => put(&mut out, "type", "json_object")?,
        ResponseFormat::JsonSchema {
            name,
            schema,
            strict,
        } => {
            put(&mut out, "type", "json_schema")?;
            let mut spec = Object::new();
            put(&mut spec, "name", name)?;
            spec.insert("schema".into(), schema.clone());
            optional(&mut spec, "strict", strict)?;
            if responses {
                out.extend(spec);
            } else {
                put(&mut out, "json_schema", &spec)?;
            }
        }
    }
    raw(&out)
}
pub(crate) fn common(map: &mut Object, req: &mut CanonicalRequest) -> Result<(), GatewayError> {
    req.stream = take(map, "stream")?.unwrap_or(false);
    req.output.temperature = take(map, "temperature")?;
    req.output.top_p = take(map, "top_p")?;
    req.output.service_tier = take(map, "service_tier")?;
    req.parallel_tool_calls = take(map, "parallel_tool_calls")?;
    req.metadata = take(map, "metadata")?.unwrap_or_default();
    req.cache.prompt_cache_key = take(map, "prompt_cache_key")?;
    req.cache.retention = take(map, "prompt_cache_retention")?;
    Ok(())
}
pub(crate) fn emit_common(map: &mut Object, req: &CanonicalRequest) -> Result<(), GatewayError> {
    put(map, "model", &req.model)?;
    put(map, "stream", &req.stream)?;
    optional(map, "temperature", &req.output.temperature)?;
    optional(map, "top_p", &req.output.top_p)?;
    optional(map, "service_tier", &req.output.service_tier)?;
    optional(map, "parallel_tool_calls", &req.parallel_tool_calls)?;
    optional(map, "prompt_cache_key", &req.cache.prompt_cache_key)?;
    optional(map, "prompt_cache_retention", &req.cache.retention)?;
    if !req.metadata.is_empty() {
        put(map, "metadata", &req.metadata)?;
    }
    Ok(())
}
