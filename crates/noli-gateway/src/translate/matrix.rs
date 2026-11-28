//! Explicit lossless-or-reject rules. No field is silently normalized away.
use crate::canonical::*;
use crate::protocol::unsupported;
use crate::provider::ModelCapabilities;

/// Discover model requirements without rewriting request data.
pub fn needs(req: &CanonicalRequest) -> Result<CapabilityNeeds, GatewayError> {
    discover_needs(req, false)
}

/// The executor has authenticated replay before policy selection. Opaque
/// affinity is an outbound projection concern, not an account-selection rule.
pub(crate) fn routing_needs(req: &CanonicalRequest) -> Result<CapabilityNeeds, GatewayError> {
    discover_needs(req, true)
}

fn discover_needs(req: &CanonicalRequest, projected_replay: bool) -> Result<CapabilityNeeds, GatewayError> {
    let mut needs = CapabilityNeeds {
        tools: !req.tools.is_empty(),
        parallel_tools: !req.tools.is_empty() && req.parallel_tool_calls == Some(true),
        reasoning: req.reasoning.is_some(),
        structured_output: matches!(
            req.output.response_format,
            Some(ResponseFormat::JsonObject | ResponseFormat::JsonSchema { .. })
        ),
        prompt_cache: req.cache.prompt_cache_key.is_some() || req.cache.retention.is_some(),
        ..Default::default()
    };
    fn parts(
        parts: &[ContentPart],
        needs: &mut CapabilityNeeds,
        model: &str,
        projected_replay: bool,
    ) -> Result<(), GatewayError> {
        for part in parts {
            match part {
                ContentPart::Text { cache, .. } => needs.prompt_cache |= cache.is_some(),
                ContentPart::Image { .. } => needs.image_in = true,
                ContentPart::File { .. } => needs.file_in = true,
                ContentPart::Audio { .. } => needs.audio_in = true,
                ContentPart::ToolCall { .. } => needs.tools = true,
                ContentPart::ToolResult { content, .. } => {
                    needs.tools = true;
                    parts_walk(content, needs, model, projected_replay)?;
                }
                ContentPart::Reasoning {
                    signature,
                    encrypted,
                    ..
                } => {
                    if projected_replay { continue; }
                    needs.reasoning = true;
                    for origin in signature
                        .iter()
                        .filter_map(|s| s.origin.as_ref())
                        .chain(encrypted.iter().filter_map(|e| e.origin.as_ref()))
                    {
                        if needs
                            .reasoning_replay
                            .as_ref()
                            .is_some_and(|old| old != origin)
                        {
                            return Err(unsupported(model, "mixed reasoning replay origins"));
                        }
                        needs.reasoning_replay = Some(origin.clone());
                    }
                }
                ContentPart::ProviderNative { raw, .. } => {
                    let reasoning = needs.reasoning;
                    inspect_native(&raw.parse().map_err(|_| crate::protocol::invalid())?, needs);
                    if projected_replay { needs.reasoning = reasoning; }
                }
                ContentPart::Refusal { .. } => {}
            }
        }
        Ok(())
    }
    fn parts_walk(p: &[ContentPart], n: &mut CapabilityNeeds, m: &str, projected_replay: bool) -> Result<(), GatewayError> {
        parts(p, n, m, projected_replay)
    }
    parts(&req.system, &mut needs, &req.model, projected_replay)?;
    for msg in &req.messages {
        needs.parallel_tools |= msg
            .content
            .iter()
            .filter(|part| matches!(part, ContentPart::ToolCall { .. }))
            .count()
            > 1;
        parts(&msg.content, &mut needs, &req.model, projected_replay)?;
    }
    for tool in &req.tools {
        if let ToolDef::ProviderNative { raw, .. } = tool {
            inspect_native(
                &raw.parse().map_err(|_| crate::protocol::invalid())?,
                &mut needs,
            );
        }
    }
    for protocol in req.extensions.protocols() {
        if let Some(bag) = req.extensions.get(protocol) {
            for (key, value) in bag {
                if matches!(
                    key.as_str(),
                    "cachedContent" | "cache_control" | "prompt_cache_options"
                ) {
                    needs.prompt_cache = true;
                }
                if matches!(
                    key.as_str(),
                    "thinking" | "reasoning" | "reasoning_effort" | "enable_thinking"
                ) {
                    needs.reasoning = true;
                }
                inspect_native(
                    &value.parse().map_err(|_| crate::protocol::invalid())?,
                    &mut needs,
                );
            }
        }
    }
    Ok(needs)
}
fn inspect_native(value: &serde_json::Value, needs: &mut CapabilityNeeds) {
    match value {
        serde_json::Value::Object(o) => {
            if o.get("responseModalities")
                .or_else(|| o.get("response_modalities"))
                .and_then(serde_json::Value::as_array)
                .is_some_and(|modalities| {
                    modalities.iter().any(|value| {
                        value
                            .as_str()
                            .is_some_and(|kind| kind.eq_ignore_ascii_case("image"))
                    })
                })
            {
                needs.image_out = true;
            }
            if let Some(kind) = o.get("type").and_then(|v| v.as_str()) {
                match kind {
                    "image" | "image_url" | "input_image" => needs.image_in = true,
                    "document" | "file" | "input_file" => needs.file_in = true,
                    "input_audio" => needs.audio_in = true,
                    "thinking" | "redacted_thinking" | "reasoning" => needs.reasoning = true,
                    "tool_use" | "tool_result" | "function_call" | "function_call_output"
                    | "tool_addition" | "tool_removal" => {
                        needs.tools = true
                    }
                    "image_generation" => needs.image_out = true,
                    _ => {}
                }
            }
            if o.contains_key("functionCall") || o.contains_key("functionResponse") {
                needs.tools = true;
            }
            if o.contains_key("cache_control") {
                needs.prompt_cache = true;
            }
            if o.get("thought").and_then(|v| v.as_bool()) == Some(true)
                || o.contains_key("thinkingConfig")
                || o.get("output_config").and_then(serde_json::Value::as_object)
                    .is_some_and(|config| config.contains_key("effort"))
            {
                needs.reasoning = true;
            }
            if let Some(data) = o.get("inlineData").or_else(|| o.get("fileData"))
                && let Some(mime) = data.get("mimeType").and_then(|v| v.as_str())
            {
                if mime.starts_with("image/") {
                    needs.image_in = true;
                } else if mime.starts_with("audio/") {
                    needs.audio_in = true;
                } else {
                    needs.file_in = true;
                }
            }
            for v in o.values() {
                inspect_native(v, needs);
            }
        }
        serde_json::Value::Array(a) => {
            for v in a {
                inspect_native(v, needs);
            }
        }
        _ => {}
    }
}
/// Reject a target model before any upstream dispatch.
pub fn check_model(
    req: &CanonicalRequest,
    caps: &ModelCapabilities,
) -> Result<CapabilityNeeds, GatewayError> {
    let needs = needs(req)?;
    super::strict_tools::check_model(req, caps)?;
    for (needed, supported, feature) in [
        (needs.tools, caps.tools, "tools"),
        (needs.parallel_tools, caps.parallel_tools, "parallel tools"),
        (needs.reasoning, caps.reasoning, "reasoning"),
        (needs.image_in, caps.image_in, "image input"),
        (needs.file_in, caps.file_in, "file input"),
        (needs.audio_in, caps.audio_in, "audio input"),
        (needs.image_out, caps.image_out, "image output"),
        (
            needs.structured_output,
            caps.structured_output,
            "structured output",
        ),
        (needs.prompt_cache, caps.prompt_cache, "prompt caching"),
    ] {
        if needed && !supported {
            return Err(unsupported(&req.model, feature));
        }
    }
    if caps
        .context_window
        .is_some_and(|max| needs.min_context > max)
    {
        return Err(unsupported(&req.model, "context window"));
    }
    if let (Some(requested), Some(max)) = (req.output.max_tokens, caps.max_output_tokens)
        && requested > max
    {
        return Err(unsupported(&req.model, "output token limit"));
    }
    super::effort::validate(req, caps)?;
    Ok(needs)
}
/// Enforce an affirmative advertised tier list without treating unknown
/// metadata as an empty list. Codex alone accepts unadvertised flex as baseline.
pub fn check_service_tier(tier: &str, caps: &ModelCapabilities, model: &str, target: WireProtocol) -> Result<(), GatewayError> {
    let tier = if tier == "fast" { "priority" } else { tier };
    if matches!(tier, "auto" | "default") || target == WireProtocol::CodexResponses && tier == "flex" {
        return Ok(());
    }
    let advertised = caps.metadata.as_ref().and_then(|metadata| metadata.service_tiers.as_ref());
    if advertised.is_some_and(|tiers| !tiers.iter().any(|entry| entry.id == tier))
        || advertised.is_none() && tier == "ultrafast"
    {
        return Err(unsupported(model, format!("service tier `{tier}` is not advertised as eligible for this model/account")));
    }
    Ok(())
}

/// Check account/model affinity for opaque replay; never synthesize signatures.
pub fn check_replay(req: &CanonicalRequest, origin: &ReasoningOrigin) -> Result<(), GatewayError> {
    if needs(req)?
        .reasoning_replay
        .as_ref()
        .is_some_and(|bound| bound != origin)
    {
        return Err(unsupported(&req.model, "reasoning replay origin"));
    }
    Ok(())
}
/// Check every canonical feature against its target wire representation.
pub fn check_protocol(req: &CanonicalRequest, target: WireProtocol) -> Result<(), GatewayError> {
    check_protocol_for_model(req, target, &req.model)
}

pub(crate) fn check_protocol_for_model(req: &CanonicalRequest, target: WireProtocol, actual_model: &str) -> Result<(), GatewayError> {
    let responses = matches!(
        target,
        WireProtocol::OpenAiResponses | WireProtocol::CodexResponses
    );
    let openai = target == WireProtocol::OpenAiChat || responses;
    let anthropic = target == WireProtocol::AnthropicMessages;
    let gemini = target == WireProtocol::GeminiGenerate;
    let target = if target == WireProtocol::CodexResponses {
        WireProtocol::OpenAiResponses
    } else {
        target
    };
    let reject = |feature: &str| Err(unsupported(&req.model, feature));
    if target == WireProtocol::GeminiInteractions {
        return reject("Gemini Interactions translation");
    }
    for protocol in req.extensions.protocols() {
        if protocol != target
            && req
                .extensions
                .get(protocol)
                .is_some_and(|bag| !bag.is_empty())
        {
            return reject("provider-specific request fields");
        }
    }
    if !openai && (req.cache.prompt_cache_key.is_some() || req.cache.retention.is_some()) {
        return reject("OpenAI prompt cache key/retention");
    }
    if gemini && (!req.metadata.is_empty() || req.output.service_tier.is_some()) {
        return reject("metadata/service tier semantics");
    }
    if responses && !req.output.stop.is_empty() {
        return reject("Responses stop sequences");
    }
    if gemini && req.parallel_tool_calls.is_some() {
        return reject("explicit parallel tool control");
    }
    if let Some(r) = &req.reasoning {
        if target == WireProtocol::OpenAiChat && r.effort.is_none() {
            return reject("reasoning configuration without Chat effort mapping");
        }
        if responses && r.effort.is_none() && r.summary.is_none() && !r.include_encrypted {
            return reject("reasoning configuration without Responses mapping");
        }
        if openai && r.budget_tokens.is_some() {
            return reject("explicit reasoning token budget");
        }
        if !responses && (r.summary.is_some() || r.include_encrypted) {
            return reject("reasoning summary/encrypted output");
        }
    }
    if let Some(format) = &req.output.response_format {
        if anthropic && matches!(format, ResponseFormat::JsonObject) {
            return reject("unconstrained JSON object output");
        }
        if !openai
            && let ResponseFormat::JsonSchema { name, strict, .. } = format
            && (!name.is_empty() || strict.is_some())
        {
            return reject("JSON schema name/strict semantics");
        }
    }
    for tool in &req.tools {
        match tool {
            ToolDef::ProviderNative { protocol, .. } if *protocol != target => {
                return reject("provider-native tool");
            }
            _ => {}
        }
    }
    super::strict_tools::check_protocol_for_model(req, target, actual_model)?;
    fn content(
        parts: &[ContentPart],
        target: WireProtocol,
        model: &str,
    ) -> Result<(), GatewayError> {
        let openai = matches!(
            target,
            WireProtocol::OpenAiChat | WireProtocol::OpenAiResponses
        );
        let responses = target == WireProtocol::OpenAiResponses;
        for part in parts {
            let missing = match part {
                ContentPart::ProviderNative { protocol, .. } if *protocol != target => {
                    Some("provider-native content")
                }
                ContentPart::Text { cache: Some(_), .. }
                    if target != WireProtocol::AnthropicMessages =>
                {
                    Some("content cache breakpoint")
                }
                ContentPart::Image {
                    detail: Some(_), ..
                } if !openai => Some("image detail"),
                ContentPart::Image {
                    source: MediaSource::Url { .. },
                    ..
                } if target == WireProtocol::GeminiGenerate => {
                    Some("Gemini image URL without MIME")
                }
                ContentPart::Image {
                    source: MediaSource::ProviderFile { .. },
                    ..
                } if !responses => Some("provider-scoped image file id"),
                ContentPart::File { name: Some(_), .. }
                    if target == WireProtocol::GeminiGenerate =>
                {
                    Some("Gemini document filename")
                }
                ContentPart::File { mime: Some(_), .. }
                    if target != WireProtocol::GeminiGenerate =>
                {
                    Some("separate document MIME")
                }
                ContentPart::Audio { .. }
                    if !matches!(
                        target,
                        WireProtocol::OpenAiChat | WireProtocol::GeminiGenerate
                    ) =>
                {
                    Some("audio input")
                }
                ContentPart::ToolResult { is_error: true, .. } if openai => Some("tool error flag"),
                ContentPart::Reasoning {
                    signature: Some(_), ..
                } if openai => Some("signed reasoning"),
                ContentPart::Reasoning {
                    encrypted: Some(_),
                    redacted: false,
                    ..
                } if !responses => Some("encrypted Responses reasoning"),
                ContentPart::Reasoning { redacted: true, .. }
                    if target != WireProtocol::AnthropicMessages =>
                {
                    Some("redacted Anthropic thinking")
                }
                ContentPart::Refusal { .. } if !openai => Some("refusal content"),
                _ => None,
            };
            if let Some(feature) = missing {
                return Err(unsupported(model, feature));
            }
            if let ContentPart::ToolResult { content: parts, .. } = part {
                content(parts, target, model)?;
            }
        }
        Ok(())
    }
    content(&req.system, target, &req.model)?;
    for msg in &req.messages {
        if msg.role == Role::Developer && !openai
            && !(anthropic && matches!(msg.content.as_slice(),
                [ContentPart::ProviderNative { protocol: WireProtocol::AnthropicMessages, .. }]))
        {
            return reject("developer instructions");
        }
        content(&msg.content, target, &req.model)?;
    }
    Ok(())
}

/// Wire provenance matters for opaque state even when the client did not
/// provide a Gateway account origin. Never replay vendor signatures/files
/// across families merely because both protocols have a field with that name.
pub fn check_pair(
    req: &CanonicalRequest,
    source: WireProtocol,
    target: WireProtocol,
) -> Result<(), GatewayError> {
    if source == target
        || matches!(
            (source, target),
            (WireProtocol::OpenAiResponses, WireProtocol::CodexResponses)
                | (WireProtocol::CodexResponses, WireProtocol::OpenAiResponses)
        )
    {
        return Ok(());
    }
    fn visit(parts: &[ContentPart], model: &str) -> Result<(), GatewayError> {
        for part in parts {
            match part {
                ContentPart::Reasoning {
                    signature: Some(_), ..
                }
                | ContentPart::Reasoning {
                    encrypted: Some(_), ..
                } => return Err(unsupported(model, "cross-protocol opaque reasoning replay")),
                ContentPart::Image {
                    source: MediaSource::ProviderFile { .. },
                    ..
                }
                | ContentPart::File {
                    source: MediaSource::ProviderFile { .. },
                    ..
                }
                | ContentPart::Audio {
                    source: MediaSource::ProviderFile { .. },
                    ..
                } => return Err(unsupported(model, "cross-protocol provider file reference")),
                ContentPart::ToolResult { content, .. } => visit(content, model)?,
                _ => {}
            }
        }
        Ok(())
    }
    visit(&req.system, &req.model)?;
    for message in &req.messages {
        visit(&message.content, &req.model)?;
    }
    Ok(())
}
