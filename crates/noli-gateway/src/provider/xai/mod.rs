//! Metered xAI API access.
use super::openai_compat::{HttpAdapter, errors, impl_http_adapter, transport::*};
use crate::canonical::{Effort, ErrorClass, GatewayError, QuotaScope, ToolChoice, ToolDef};
use crate::provider::*;
use bytes::{Bytes, BytesMut};
use serde_json::Value;
use url::Url;

pub struct XaiAdapter {
    pub(crate) inner: HttpAdapter,
}
impl XaiAdapter {
    pub fn new() -> Result<Self, ProviderError> {
        Self::with_base_url(Url::parse("https://api.x.ai/v1/").map_err(|_| wire_error())?)
    }
    pub fn with_base_url(api: Url) -> Result<Self, ProviderError> {
        Ok(Self {
            inner: HttpAdapter::new(ProviderFamily::Xai, Some(api))?,
        })
    }
}
impl_http_adapter!(
    XaiAdapter,
    Xai,
    OpenAiResponses,
    &[KeyPrefix {
        prefix: "xai-",
        kind: KeyPrefixKind::ApiKey
    }]
);

pub(crate) fn capabilities(model: &str) -> Option<ModelCapabilities> {
    let (context, output, image, reasoning, efforts) = match model {
        "grok-4.7" | "grok-4.7-build-fast" => (
            500_000,
            500_000,
            true,
            true,
            vec![Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh],
        ),
        "grok-4.6" => (
            500_000,
            65_536,
            true,
            true,
            vec![Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh],
        ),
        "grok-4.5" => (
            500_000,
            65_536,
            true,
            true,
            vec![Effort::Low, Effort::Medium, Effort::High],
        ),
        "grok-4.3" => (
            1_000_000,
            65_536,
            true,
            true,
            vec![Effort::None, Effort::Low, Effort::Medium, Effort::High],
        ),
        "grok-build-0.1" => (256_000, 256_000, true, false, vec![]),
        "grok-4.20-0309-reasoning" => (2_000_000, 65_536, true, true, vec![]),
        "grok-4.20-0309-non-reasoning" => (2_000_000, 65_536, true, false, vec![]),
        "grok-3-mini" | "grok-3-mini-fast" => (
            131_072,
            32_768,
            false,
            true,
            vec![Effort::Low, Effort::High],
        ),
        _ => return None,
    };
    Some(ModelCapabilities {
        context_window: Some(context),
        max_output_tokens: Some(output),
        tools: true,
        parallel_tools: true,
        reasoning,
        effort_mapping: reasoning.then(|| crate::translate::effort::EffortMapping {
            levels: efforts
                .iter()
                .map(|effort| {
                    (
                        *effort,
                        crate::translate::effort::EffortEncoding::Level(*effort),
                    )
                })
                .collect(),
            budget_range: None,
        }),
        controls: Some(ModelControls {
            max_tokens: true,
            temperature: true,
            top_p: true,
            stop: false,
            service_tier: false,
        }),
        efforts,
        image_in: image,
        structured_output: true,
        prompt_cache: true,
        ..Default::default()
    })
}
/// Called by the executor before begin_attempt; the adapter uses this same
/// decision so the durable injected_tools field describes the actual request.
pub fn injected_tools(
    policy: NativeToolPolicy,
    body: &UpstreamBody,
) -> Result<Vec<NativeTool>, ProviderError> {
    let (present, choice_allows) = match body {
        UpstreamBody::Images(_) => {
            return Err(ProviderError::Unsupported("xAI image endpoints".into()));
        }
        UpstreamBody::Canonical(request) => {
            let present = request.tools.iter().any(|tool| matches!(tool, ToolDef::ProviderNative { raw, .. } if serde_json::from_str::<Value>(raw.get()).is_ok_and(|v| v["type"] == "x_search")));
            (
                present,
                matches!(
                    request.tool_choice,
                    None | Some(ToolChoice::Auto) | Some(ToolChoice::Required)
                ),
            )
        }
        UpstreamBody::Passthrough { bytes, .. } => {
            let value: Value = serde_json::from_slice(bytes).map_err(|_| wire_error())?;
            let present = value["tools"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(|tool| tool["type"] == "x_search"));
            let choice = &value["tool_choice"];
            (
                present,
                choice.is_null() || choice == "auto" || choice == "required",
            )
        }
    };
    if present && !policy.x_search {
        return Err(ProviderError::Unsupported(
            "x_search requires routing policy".into(),
        ));
    }
    Ok(if policy.x_search && !present && choice_allows {
        vec![NativeTool::XSearch]
    } else {
        Vec::new()
    })
}
pub(crate) fn inject(bytes: Bytes) -> Result<Bytes, ProviderError> {
    let fields: std::collections::BTreeMap<&str, &serde_json::value::RawValue> =
        serde_json::from_slice(&bytes).map_err(|_| wire_error())?;
    let (at, addition) = if let Some(tools) = fields.get("tools") {
        let tools_array: Vec<&serde_json::value::RawValue> =
            serde_json::from_str(tools.get()).map_err(|_| wire_error())?;
        let at = tools.get().as_ptr() as usize - bytes.as_ptr() as usize
            + tools.get().rfind(']').ok_or_else(wire_error)?;
        (
            at,
            if tools_array.is_empty() {
                r#"{"type":"x_search"}"#
            } else {
                r#",{"type":"x_search"}"#
            },
        )
    } else {
        (
            bytes
                .iter()
                .rposition(|b| *b == b'}')
                .ok_or_else(wire_error)?,
            r#", "tools":[{"type":"x_search"}]"#,
        )
    };
    let mut out = BytesMut::with_capacity(bytes.len() + addition.len());
    out.extend_from_slice(&bytes[..at]);
    out.extend_from_slice(addition.as_bytes());
    out.extend_from_slice(&bytes[at..]);
    Ok(out.freeze())
}
pub(crate) fn classify(status: u16, body: &[u8]) -> ErrorClass {
    let value = errors::value(body);
    let error = errors::error(&value);
    match error["code"].as_str() {
        Some("insufficient_credits" | "credits_exhausted") => ErrorClass::QuotaExhausted {
            scope: QuotaScope::Credential,
            resets_ms: None,
        },
        _ => errors::classify(status, body),
    }
}
pub(crate) fn stream_error(value: &Value) -> GatewayError {
    errors::stream_with(value, classify)
}
pub(crate) fn ignore_event(value: &Value) -> bool {
    matches!(
        value["type"].as_str(),
        Some("configuration_update" | "response.configuration_update" | "rate_limits.updated")
    )
}
