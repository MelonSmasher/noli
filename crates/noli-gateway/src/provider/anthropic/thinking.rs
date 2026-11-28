//! Explicit token budgets and opaque signature continuity; never repair signatures.
use super::errors;
use crate::canonical::{CanonicalRequest, ContentPart, Effort, ReasoningOrigin, StreamEvent};
use crate::provider::{ModelCapabilities, ProviderError};
use crate::translate::effort::EffortEncoding;
use serde_json::Value;

/// Catalogued Claude profiles (`models`); unknown future IDs remain unknown.
pub fn capabilities(model: &str) -> Option<ModelCapabilities> {
    super::models::current().model(model).map(super::models::ClaudeModel::capabilities)
}
/// Canonical requests need an explicit output budget because Messages requires it.
/// No explicit user budget is clamped or silently expanded.
pub(crate) fn prepare(
    req: &mut CanonicalRequest,
    origin: &ReasoningOrigin,
    caps: &ModelCapabilities,
) -> Result<(), ProviderError> {
    crate::translate::matrix::check_replay(req, origin).map_err(errors::request)?;
    if req.output.max_tokens.is_none() {
        req.output.max_tokens = Some(
            caps.max_output_tokens
                .ok_or_else(|| ProviderError::Unsupported("unknown model output budget".into()))?,
        );
    }
    crate::translate::matrix::check_model(req, caps).map_err(errors::request)?;
    if let Some(reasoning) = &req.reasoning
        && let Some(mapping) = &caps.effort_mapping
    {
        req.reasoning = Some(
            mapping
                .map(&req.model, reasoning)
                .map_err(errors::request)?,
        );
    }
    if let Some(reasoning) = &req.reasoning {
        if reasoning.effort.is_none()
            && reasoning.budget_tokens.is_none()
            && caps.effort_mapping.as_ref().is_none_or(|mapping| {
                !mapping.levels.values().any(|encoding| matches!(encoding, EffortEncoding::Level(effort) if *effort != Effort::None))
            })
        {
            return Err(ProviderError::Unsupported("adaptive thinking".into()));
        }
        if let Some(budget) = reasoning.budget_tokens
            && (reasoning.effort.is_some()
                || budget < 1024
                || req.output.max_tokens.is_none_or(|max| budget >= max))
        {
            return Err(errors::invalid());
        }
    }
    let adaptive = caps.effort_mapping.as_ref().is_some_and(|mapping| mapping.levels
        .values().any(|encoding| matches!(encoding, EffortEncoding::Level(effort) if *effort != Effort::None)));
    if adaptive && req.reasoning.as_ref().is_some_and(|reasoning| reasoning.effort == Some(Effort::None)) {
        if req.model.starts_with("claude-sonnet-5-5") {
            req.reasoning = None;
            req.extensions.bag_mut(crate::canonical::WireProtocol::AnthropicMessages).insert(
                "thinking".into(), crate::canonical::RawJson::from_value(&serde_json::json!({"type":"between_tools"}))
                    .map_err(|_| errors::invalid())?,
            );
        } else if !req.model.starts_with("claude-haiku-5-5") {
            // OMP represents Off on adaptive-only models by omission + low
            // effort, not the rejected native thinking.type=disabled.
            // OPEN PERFORMANCE.md §9 finding (not a measured exception): this
            // stateless canonical path rewrites top-level effort per request.
            // It never touches system, tools or messages
            // (`canonical_thinking_off_changes_only_top_level_controls`), but
            // its cache effect across an effort change is unmeasured.
            req.reasoning = None;
            let bag = req.extensions.bag_mut(crate::canonical::WireProtocol::AnthropicMessages);
            // Raw member edit: a reparsed `Value` would sort the caller's keys.
            let output = bag.get("output_config").map_or("{}", |raw| raw.get()).to_owned();
            let output = crate::translate::patch_field(bytes::Bytes::from(output), "effort", Some("\"low\"")).map_err(errors::request)?;
            let output = String::from_utf8(output.to_vec()).map_err(|_| errors::invalid())?;
            bag.insert("output_config".into(), crate::canonical::RawJson::from_string(output).map_err(|_| errors::invalid())?);
            bag.remove("thinking");
        }
    }
    Ok(())
}
/// Inspect native controls without reserializing or stripping unknown blocks.
pub(crate) fn validate_native(
    body: &Value,
    model: &str,
    counting: bool,
) -> Result<(), ProviderError> {
    if counting {
        return Ok(());
    }
    let max = body
        .get("max_tokens")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
        .ok_or_else(errors::invalid)?;
    if capabilities(model)
        .and_then(|c| c.max_output_tokens)
        .is_some_and(|limit| max > u64::from(limit))
    {
        return Err(ProviderError::Unsupported("output token limit".into()));
    }
    // Haiku 5.5 accepts adaptive thinking only. Validate native requests too:
    // passthrough preserves bytes, but must not advertise unsupported controls.
    if model == "claude-haiku-5-5" {
        if body["thinking"]["type"] == "enabled" || body["thinking"].get("budget_tokens").is_some() {
            return Err(ProviderError::Unsupported("manual thinking budget".into()));
        }
        if body.get("top_k").is_some()
            || body.get("temperature").is_some_and(|value| value.as_f64() != Some(1.0))
            || body.get("top_p").is_some_and(|value| value.as_f64() != Some(0.99))
            || (body.get("temperature").is_some() && body.get("top_p").is_some())
        {
            return Err(ProviderError::Unsupported("sampling controls".into()));
        }
        if body.get("output_config").and_then(|config| config.get("effort"))
            .is_some_and(|value| !matches!(value.as_str(), Some("low" | "medium" | "high" | "xhigh" | "max")))
        {
            return Err(ProviderError::Unsupported("reasoning effort".into()));
        }
        if body["messages"].as_array().and_then(|messages| messages.last())
            .is_some_and(|message| message["role"] == "assistant")
        {
            return Err(ProviderError::Unsupported("assistant prefill".into()));
        }
    }
    if body["thinking"]["type"] == "enabled" {
        let budget = body["thinking"]["budget_tokens"]
            .as_u64()
            .ok_or_else(errors::invalid)?;
        // The utility SDK constructor permits positive budgets below the main
        // producer's 1024 floor. Wire JSON cannot establish main provenance.
        if budget == 0 || budget >= max {
            return Err(errors::invalid());
        }
    }
    Ok(())
}
fn stamp_part(part: &mut ContentPart, origin: &ReasoningOrigin) {
    match part {
        ContentPart::Reasoning {
            signature,
            encrypted,
            ..
        } => {
            if let Some(sig) = signature {
                sig.origin = Some(origin.clone());
            }
            if let Some(data) = encrypted {
                data.origin = Some(origin.clone());
            }
        }
        ContentPart::ToolResult { content, .. } => {
            for part in content {
                stamp_part(part, origin);
            }
        }
        _ => {}
    }
}
pub(crate) fn stamp(events: &mut [StreamEvent], origin: &ReasoningOrigin) {
    for event in events {
        match event {
            StreamEvent::ReasoningSignature { sig, .. } => sig.origin = Some(origin.clone()),
            StreamEvent::ContentBlock { content, .. } => stamp_part(content, origin),
            _ => {}
        }
    }
}
