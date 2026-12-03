//! Model-declared effort/budget mappings, never nearest-level clamping.
use crate::canonical::*;
use crate::protocol::unsupported;
use crate::provider::ModelCapabilities;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Validate an exact level against model capabilities before dispatch.
pub fn validate(request: &CanonicalRequest, caps: &ModelCapabilities) -> Result<(), GatewayError> {
    if let Some(reasoning) = &request.reasoning {
        if !caps.reasoning {
            return Err(unsupported(&request.model, "reasoning"));
        }
        if let Some(effort) = reasoning.effort
            && !caps.efforts.contains(&effort)
        {
            return Err(unsupported(
                &request.model,
                format!("reasoning effort {effort}"),
            ));
        }
        if reasoning.budget_tokens == Some(0) && reasoning.effort.is_some_and(|e| e != Effort::None)
        {
            return Err(unsupported(
                &request.model,
                "conflicting reasoning budget and effort",
            ));
        }
    }
    Ok(())
}
/// Provider-owned declaration of equivalent effort encodings for one model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EffortEncoding {
    Level(Effort),
    Budget(u32),
    /// Native zero-budget off is accepted separately from the nonzero range.
    Disabled,
}
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EffortMapping {
    pub levels: BTreeMap<Effort, EffortEncoding>,
    pub budget_range: Option<(u32, u32)>,
}
impl EffortMapping {
    /// Native acceptance, including an explicitly declared zero-budget off.
    pub fn accepts_budget(&self, budget: u32) -> bool {
        (budget == 0
            && self
                .levels
                .values()
                .any(|encoding| *encoding == EffortEncoding::Disabled))
            || self
                .budget_range
                .is_some_and(|(min, max)| (min..=max).contains(&budget))
    }
    /// Narrows to what `other` also accepts identically: a level only where both
    /// declare the same encoding, raw budgets only inside both ranges. A level one
    /// source lacks (for example `none`) never hides the levels both share.
    pub fn retain_shared(&mut self, other: &Self) {
        self.levels.retain(|effort, encoding| other.levels.get(effort) == Some(encoding));
        self.budget_range = self.budget_range.zip(other.budget_range)
            .map(|((min, max), (other_min, other_max))| (min.max(other_min), max.min(other_max)))
            .filter(|(min, max)| min <= max);
    }
    /// Apply only an explicitly declared equivalence; otherwise reject.
    pub fn map(
        &self,
        model: &str,
        reasoning: &ReasoningConfig,
    ) -> Result<ReasoningConfig, GatewayError> {
        let mut mapped = reasoning.clone();
        if let Some(level) = reasoning.effort {
            if reasoning.budget_tokens.is_some() {
                return Err(unsupported(
                    model,
                    "simultaneous reasoning effort and budget",
                ));
            }
            match self
                .levels
                .get(&level)
                .ok_or_else(|| unsupported(model, format!("reasoning effort {level}")))?
            {
                EffortEncoding::Level(effort) => mapped.effort = Some(*effort),
                EffortEncoding::Budget(budget) => {
                    mapped.effort = None;
                    mapped.budget_tokens = Some(*budget);
                }
                EffortEncoding::Disabled => {
                    mapped.effort = None;
                    mapped.budget_tokens = Some(0);
                }
            }
        }
        if let Some(budget) = mapped.budget_tokens
            && !self.accepts_budget(budget)
        {
            return Err(unsupported(model, "reasoning budget range"));
        }
        Ok(mapped)
    }
}

/// Apply an explicit role override without rebuilding the caller's transcript,
/// schemas, signed reasoning or opaque native controls. A positioned effort
/// control cannot be replaced by a top-level baseline without changing meaning.
/// `source_model` is the same fallback already accepted by source parsing. A
/// present body model wins; this helper never inserts or rewrites model fields.
pub fn apply_native(protocol: WireProtocol, body: bytes::Bytes, effort: Effort, source_model: Option<&str>) -> Result<bytes::Bytes, GatewayError> {
    let value: serde_json::Value = serde_json::from_slice(&body).map_err(|_| crate::protocol::invalid())?;
    let model = value["model"].as_str().or(source_model).unwrap_or_default();
    let encoded = serde_json::to_string(&effort).map_err(|_| GatewayError::Internal)?;
    match protocol {
        WireProtocol::AnthropicMessages => {
            if value["messages"].as_array().is_some_and(|messages| messages.iter().any(|message|
                message["role"] == "system" && message["output_config"].get("effort").is_some())) {
                return Err(unsupported(model, "role effort conflicts with positioned native effort"));
            }
            let disabled = effort == Effort::None;
            if let Some(thinking) = value.get("thinking") {
                let kind = thinking.get("type").and_then(serde_json::Value::as_str);
                let adaptive = crate::provider::anthropic::thinking::capabilities(model)
                    .and_then(|caps| caps.effort_mapping)
                    .is_some_and(|mapping| matches!(mapping.levels.get(&effort), Some(EffortEncoding::Level(level)) if *level == effort));
                if !matches!(kind, Some("adaptive" | "disabled" | "enabled"))
                    || (!disabled && thinking.get("budget_tokens").is_some() && !adaptive) {
                    return Err(unsupported(model, "role effort conflicts with native thinking control"));
                }
            }
            let body = patch_nested(body, "thinking", "type", Some(if disabled { "\"disabled\"" } else { "\"adaptive\"" }))?;
            let body = patch_nested(body, "thinking", "budget_tokens", None)?;
            patch_nested(body, "output_config", "effort", (!disabled).then_some(encoded.as_str()))
        }
        WireProtocol::OpenAiChat => super::patch_field(body, "reasoning_effort", Some(&encoded)),
        WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => patch_nested(body, "reasoning", "effort", Some(&encoded)),
        WireProtocol::GeminiGenerate | WireProtocol::GeminiInteractions => Err(unsupported(model, "model-specific Gemini effort mapping")),
    }
}

pub(crate) fn patch_nested(body: bytes::Bytes, parent: &str, key: &str, replacement: Option<&str>) -> Result<bytes::Bytes, GatewayError> {
    let mut de = serde_json::Deserializer::from_slice(&body);
    let fields = super::RawFields::deserialize(&mut de).map_err(|_| crate::protocol::invalid())?;
    de.end().map_err(|_| crate::protocol::invalid())?;
    let child = fields.0.iter().find(|(name, _)| name == parent).map(|(_, value)| value.get());
    if child.is_none() && replacement.is_none() { return Ok(body); }
    let patched = super::patch_field(bytes::Bytes::copy_from_slice(child.unwrap_or("{}").as_bytes()), key, replacement)?;
    let patched = std::str::from_utf8(&patched).map_err(|_| crate::protocol::invalid())?;
    super::patch_field(body, parent, Some(patched))
}
