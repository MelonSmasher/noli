//! Model-specific effort encodings and native generateContent preparation.
use super::errors;
use crate::canonical::{Effort, WireProtocol};
use crate::provider::{ModelCapabilities, ModelControls, ProviderError, UpstreamBody};
use crate::translate::effort::{EffortEncoding, EffortMapping};
use bytes::Bytes;

pub fn effort_mapping(model: &str) -> Option<EffortMapping> {
    use Effort::*;
    use EffortEncoding::{Budget, Level};
    let (levels, budget_range) = if model.starts_with("gemini-2.5-pro") {
        (
            vec![
                (Low, Budget(1024)),
                (Medium, Budget(8192)),
                (High, Budget(32768)),
            ],
            Some((128, 32768)),
        )
    } else if model.starts_with("gemini-2.5-flash") {
        (
            vec![
                (None, Budget(0)),
                (Minimal, Budget(512)),
                (Low, Budget(1024)),
                (Medium, Budget(8192)),
                (High, Budget(24576)),
            ],
            Some((0, 24576)),
        )
    } else if model.starts_with("gemini-3") && model.contains("flash") {
        (
            vec![
                (Minimal, Level(Minimal)),
                (Low, Level(Low)),
                (Medium, Level(Medium)),
                (High, Level(High)),
            ],
            Option::None,
        )
    } else if model.starts_with("gemini-3.1-pro") {
        // Google distinguishes 3.1 Pro (low/medium/high) from 3 Pro (low/high):
        // https://ai.google.dev/gemini-api/docs/thinking#thinking-levels
        (
            vec![
                (Low, Level(Low)),
                (Medium, Level(Medium)),
                (High, Level(High)),
            ],
            Option::None,
        )
    } else if model.starts_with("gemini-3") && model.contains("pro") {
        (vec![(Low, Level(Low)), (High, Level(High))], Option::None)
    } else {
        return Option::None;
    };
    Some(EffortMapping {
        levels: levels.into_iter().collect(),
        budget_range,
    })
}
pub fn capabilities(model: &str) -> Option<ModelCapabilities> {
    if !model.starts_with("gemini-") {
        return None;
    }
    let mapping = effort_mapping(model);
    Some(ModelCapabilities {
        context_window: None,
        max_output_tokens: None,
        tools: true,
        strict_tools: Some(false),
        parallel_tools: true,
        reasoning: mapping.is_some(),
        efforts: mapping
            .as_ref()
            .map(|m| m.levels.keys().copied().collect())
            .unwrap_or_default(),
        effort_mapping: mapping,
        controls: Some(ModelControls {
            max_tokens: true,
            temperature: true,
            top_p: true,
            stop: true,
            service_tier: false,
        }),
        image_in: true,
        file_in: true,
        audio_in: true,
        image_out: model.contains("image"),
        structured_output: true,
        prompt_cache: true,
        metadata: None,
    })
}
pub(super) struct Prepared {
    pub bytes: Bytes,
    pub stream: bool,
    pub protocol: WireProtocol,
}
pub(super) fn prepare(
    model: &str,
    stream: bool,
    caps: Option<ModelCapabilities>,
    body: UpstreamBody,
) -> Result<Prepared, ProviderError> {
    match body {
        UpstreamBody::Canonical(mut request) => {
            request.model = model.into();
            let caps = caps.ok_or_else(errors::unavailable)?;
            crate::translate::matrix::check_model(&request, &caps).map_err(errors::translation)?;
            if let Some(reasoning) = &request.reasoning {
                if let Some(mapping) = effort_mapping(model) {
                    request.reasoning =
                        Some(mapping.map(model, reasoning).map_err(errors::translation)?);
                } else if reasoning.effort.is_some() {
                    return Err(ProviderError::Unsupported("Gemini effort mapping".into()));
                }
            }
            let bytes = crate::protocol::emit_request(WireProtocol::GeminiGenerate, &request)
                .map_err(errors::translation)?;
            Ok(Prepared {
                bytes,
                stream,
                protocol: WireProtocol::GeminiGenerate,
            })
        }
        UpstreamBody::Passthrough {
            protocol: WireProtocol::GeminiGenerate,
            bytes,
            rewrite: _,
        } => {
            // The model is a URL field, not a generateContent body field. Native
            // payloads stay byte-exact, including safety/cache/signature metadata.
            Ok(Prepared {
                bytes,
                stream,
                protocol: WireProtocol::GeminiGenerate,
            })
        }
        UpstreamBody::Passthrough {
            protocol: WireProtocol::GeminiInteractions,
            bytes,
            mut rewrite,
        } => {
            rewrite.model = Some(model.into());
            let bytes =
                crate::translate::passthrough(bytes, &rewrite).map_err(errors::translation)?;
            Ok(Prepared {
                bytes,
                stream,
                protocol: WireProtocol::GeminiInteractions,
            })
        }
        _ => Err(ProviderError::Unsupported(
            "Gemini upstream protocol".into(),
        )),
    }
}
