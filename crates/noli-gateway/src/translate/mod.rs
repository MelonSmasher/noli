//! Capability-checked request translation and explicit post-translation policy.
pub mod effort;
pub mod matrix;
pub mod payload_rules;
pub(crate) mod strict_tools;

use crate::canonical::{GatewayError, WireProtocol};
use crate::provider::{ModelCapabilities, PassthroughRewrite};
use bytes::{Bytes, BytesMut};
use serde::Deserialize;

/// Same-protocol requests retain every byte; cross-protocol requests must pass
/// both the model and wire capability checks before encoding.
pub fn translate_request(
    source: WireProtocol,
    target: WireProtocol,
    body: Bytes,
    url_model: Option<&str>,
    caps: &ModelCapabilities,
) -> Result<Bytes, GatewayError> {
    translate_with_mapping(source, target, body, url_model, caps, None, None)
}

/// Translate using the provider's declared effort encoding for this model.
/// The ordinary entry point rejects a Gemini effort level without a mapping;
/// it cannot infer a token budget from the protocol or a model-name guess.
pub fn translate_request_with_effort_mapping(
    source: WireProtocol,
    target: WireProtocol,
    body: Bytes,
    url_model: Option<&str>,
    caps: &ModelCapabilities,
    mapping: &effort::EffortMapping,
) -> Result<Bytes, GatewayError> {
    translate_with_mapping(source, target, body, url_model, caps, Some(mapping), None)
}

/// Validate strict schemas against resolved upstream identity while preserving
/// requested-model attribution; schema traversal occurs only during emission.
pub(crate) fn translate_resolved_request(
    source: WireProtocol,
    target: WireProtocol,
    body: Bytes,
    url_model: Option<&str>,
    caps: &ModelCapabilities,
    mapping: Option<&effort::EffortMapping>,
    actual_model: &str,
) -> Result<Bytes, GatewayError> {
    translate_with_mapping(source, target, body, url_model, caps, mapping, Some(actual_model))
}

fn translate_with_mapping(
    source: WireProtocol,
    target: WireProtocol,
    body: Bytes,
    url_model: Option<&str>,
    caps: &ModelCapabilities,
    mapping: Option<&effort::EffortMapping>,
    actual_model: Option<&str>,
) -> Result<Bytes, GatewayError> {
    let mut request = crate::protocol::parse_request(source, &body, url_model)?;
    let same_wire = source == target || matches!((source, target),
        (WireProtocol::OpenAiResponses, WireProtocol::CodexResponses)
        | (WireProtocol::CodexResponses, WireProtocol::OpenAiResponses));
    if !same_wire {
        // Another wire's provider can never verify this history's reasoning.
        // Omit it rather than re-encode another model's reasoning as text,
        // thoughts or reasoning_content; visible turns and tool data stay.
        omit_reasoning(&mut request);
    }
    matrix::check_model(&request, caps)?;
    if let Some(tier) = &request.output.service_tier {
        matrix::check_service_tier(tier, caps, &request.model, target)?;
    }
    if same_wire {
        return Ok(body);
    }
    matrix::check_pair(&request, source, target)?;
    strict_tools::translate_defaults(&mut request, source, target)?;
    strict_tools::check_translation(&request, caps)?;
    if let Some(reasoning) = &request.reasoning {
        if let Some(mapping) = mapping {
            request.reasoning = Some(mapping.map(&request.model, reasoning)?);
        } else if target == WireProtocol::GeminiGenerate && reasoning.effort.is_some() {
            return Err(crate::protocol::unsupported(
                &request.model,
                "model-specific Gemini effort mapping",
            ));
        }
    }
    if target == WireProtocol::AnthropicMessages && request.output.max_tokens.is_none() {
        request.output.max_tokens = caps.max_output_tokens;
    }
    crate::protocol::emit_request_for_model(target, &request, actual_model.unwrap_or(&request.model))
}

fn omit_reasoning(request: &mut crate::canonical::CanonicalRequest) {
    use crate::canonical::ContentPart;
    request.messages.retain_mut(|message| {
        let before = message.content.len();
        message.content.retain(|part| !matches!(part, ContentPart::Reasoning { .. }));
        before == 0 || !message.content.is_empty()
    });
}

/// Preserve all input bytes except the explicit candidate model replacement or
/// insertion. Source validation owns any accepted URL/canonical model hint.
pub fn passthrough(body: Bytes, rewrite: &PassthroughRewrite) -> Result<Bytes, GatewayError> {
    let Some(model) = &rewrite.model else {
        return Ok(body);
    };
    let mut de = serde_json::Deserializer::from_slice(&body);
    let fields = BorrowedFields::deserialize(&mut de).map_err(|_| crate::protocol::invalid())?;
    de.end().map_err(|_| crate::protocol::invalid())?;
    let Some(value) = fields.0 else {
        let replacement = serde_json::to_string(model).map_err(|_| GatewayError::Internal)?;
        return patch_field(body, "model", Some(&replacement));
    };
    if serde_json::from_str::<String>(value.get()).map_err(|_| crate::protocol::invalid())?
        == *model
    {
        return Ok(body);
    }
    let start = value.get().as_ptr() as usize - body.as_ptr() as usize;
    let replacement = serde_json::to_vec(model).map_err(|_| GatewayError::Internal)?;
    let mut result = BytesMut::with_capacity(body.len() - value.get().len() + replacement.len());
    result.extend_from_slice(&body[..start]);
    result.extend_from_slice(&replacement);
    result.extend_from_slice(&body[start + value.get().len()..]);
    Ok(result.freeze())
}

/// Edit one object member without serializing any retained value or key. Used
/// by native effort and SDK pseudo-field lowering; duplicate keys are rejected
/// so policy and the eventual provider cannot interpret different objects.
pub(crate) fn patch_field(body: Bytes, key: &str, replacement: Option<&str>) -> Result<Bytes, GatewayError> {
    let mut de = serde_json::Deserializer::from_slice(&body);
    let fields = RawFields::deserialize(&mut de).map_err(|_| crate::protocol::invalid())?;
    de.end().map_err(|_| crate::protocol::invalid())?;
    let offset = |value: &serde_json::value::RawValue| value.get().as_ptr() as usize - body.as_ptr() as usize;
    let close = body.iter().rposition(|byte| *byte == b'}').ok_or_else(crate::protocol::invalid)?;
    let edit = if let Some(index) = fields.0.iter().position(|(name, _)| name == key) {
        let value = fields.0[index].1;
        let start = offset(value);
        let end = start + value.get().len();
        if let Some(replacement) = replacement {
            if value.get() == replacement { return Ok(body); }
            (start, end, replacement.to_owned())
        } else if index > 0 {
            let previous = fields.0[index - 1].1;
            (offset(previous) + previous.get().len(), end, String::new())
        } else {
            let open = body.iter().position(|byte| *byte == b'{').ok_or_else(crate::protocol::invalid)? + 1;
            let end = if fields.0.len() > 1 {
                body[end..].iter().position(|byte| *byte == b',').ok_or_else(crate::protocol::invalid)? + end + 1
            } else { end };
            (open, end, String::new())
        }
    } else if let Some(replacement) = replacement {
        let name = serde_json::to_string(key).map_err(|_| GatewayError::Internal)?;
        (close, close, format!("{}{name}:{replacement}", if fields.0.is_empty() { "" } else { "," }))
    } else { return Ok(body); };
    let mut out = BytesMut::with_capacity(body.len() - (edit.1 - edit.0) + edit.2.len());
    out.extend_from_slice(&body[..edit.0]);
    out.extend_from_slice(edit.2.as_bytes());
    out.extend_from_slice(&body[edit.1..]);
    Ok(out.freeze())
}

/// Remove SDK-only members in one borrowed parse/copy, retaining the exact
/// spelling/order of every surviving key and value, including outside spaces.
pub(crate) fn strip_fields(body: Bytes, keys: &[&str]) -> Result<Bytes, GatewayError> {
    let mut de = serde_json::Deserializer::from_slice(&body);
    let fields = RawFields::deserialize(&mut de).map_err(|_| crate::protocol::invalid())?;
    de.end().map_err(|_| crate::protocol::invalid())?;
    let end = |index: usize| {
        let value = fields.0[index].1;
        value.get().as_ptr() as usize - body.as_ptr() as usize + value.get().len()
    };
    let mut edits = Vec::new();
    let mut index = 0;
    while index < fields.0.len() {
        if !keys.contains(&fields.0[index].0.as_str()) { index += 1; continue; }
        let first = index;
        while index < fields.0.len() && keys.contains(&fields.0[index].0.as_str()) { index += 1; }
        let range = if first > 0 { (end(first - 1), end(index - 1)) }
        else {
            let open = body.iter().position(|byte| *byte == b'{').ok_or_else(crate::protocol::invalid)? + 1;
            let finish = if index < fields.0.len() {
                let previous = end(index - 1);
                previous + body[previous..].iter().position(|byte| *byte == b'"').ok_or_else(crate::protocol::invalid)?
            } else { end(index - 1) };
            (open, finish)
        };
        edits.push(range);
    }
    if edits.is_empty() { return Ok(body); }
    let capacity = body.len() - edits.iter().map(|(start, end)| end - start).sum::<usize>();
    let mut out = BytesMut::with_capacity(capacity);
    let mut cursor = 0;
    for (start, end) in edits {
        out.extend_from_slice(&body[cursor..start]);
        cursor = end;
    }
    out.extend_from_slice(&body[cursor..]);
    Ok(out.freeze())
}


struct RawFields<'a>(Vec<(String, &'a serde_json::value::RawValue)>);
impl<'de> Deserialize<'de> for RawFields<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = RawFields<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("unique object members") }
            fn visit_map<M: serde::de::MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut fields = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    fields.push((key, map.next_value()?));
                }
                let mut indices: Vec<_> = (0..fields.len()).collect();
                indices.sort_unstable_by(|left, right| fields[*left].0.cmp(&fields[*right].0));
                if indices.windows(2).any(|pair| fields[pair[0]].0 == fields[pair[1]].0) {
                    return Err(serde::de::Error::custom("duplicate member"));
                }
                Ok(RawFields(fields))
            }
        }
        de.deserialize_map(Visitor)
    }
}

struct BorrowedFields<'a>(Option<&'a serde_json::value::RawValue>);
impl<'de> Deserialize<'de> for BorrowedFields<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = BorrowedFields<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a request object with one model")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Self::Value, M::Error> {
                let mut model = None;
                while let Some(key) = map.next_key::<String>()? {
                    if key == "model" {
                        if model.is_some() {
                            return Err(serde::de::Error::custom("duplicate model"));
                        }
                        model = Some(map.next_value()?);
                    } else {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(BorrowedFields(model))
            }
        }
        de.deserialize_map(Visitor)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn responses_codex_equivalence_retains_websocket_create_and_native_bytes() {
        let body = bytes::Bytes::from_static(b"{ \"type\": \"response.create\", \"model\": \"gpt-5.4\", \"input\": \"hello\", \"future_option\": 1.00 }");
        for (source, target) in [
            (super::WireProtocol::OpenAiResponses, super::WireProtocol::CodexResponses),
            (super::WireProtocol::CodexResponses, super::WireProtocol::OpenAiResponses),
        ] {
            let output = super::translate_request(source, target, body.clone(), None, &super::ModelCapabilities::default());
            assert_eq!(output, Ok(body.clone()));
        }
    }
}
