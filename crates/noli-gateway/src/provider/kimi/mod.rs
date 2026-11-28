//! Metered Moonshot API access.
use super::openai_compat::{HttpAdapter, errors, impl_http_adapter, transport::*};
use crate::canonical::{Effort, ErrorClass, GatewayError, QuotaScope};
use crate::provider::*;
use serde_json::Value;
use url::Url;

pub struct KimiAdapter {
    pub(crate) inner: HttpAdapter,
}
impl KimiAdapter {
    pub fn new() -> Result<Self, ProviderError> {
        Self::with_base_url(Url::parse("https://api.moonshot.ai/v1/").map_err(|_| wire_error())?)
    }
    pub fn with_base_url(api: Url) -> Result<Self, ProviderError> {
        Ok(Self {
            inner: HttpAdapter::new(ProviderFamily::Kimi, Some(api))?,
        })
    }
}
impl_http_adapter!(
    KimiAdapter,
    Kimi,
    OpenAiChat,
    &[
        KeyPrefix {
            prefix: "sk-",
            kind: KeyPrefixKind::Ambiguous
        }
    ]
);

/// Kimi accepts native thinking controls, not OpenAI's legacy effort key.
/// Patch only that field so native provider payloads remain byte-exact.
pub(crate) fn thinking(bytes: bytes::Bytes) -> Result<bytes::Bytes, ProviderError> {
    let fields: std::collections::BTreeMap<&str, &serde_json::value::RawValue> =
        serde_json::from_slice(&bytes).map_err(|_| wire_error())?;
    let Some(value) = fields.get("reasoning_effort") else {
        return Ok(bytes);
    };
    if fields.contains_key("thinking") {
        return Err(ProviderError::Unsupported(
            "conflicting Kimi thinking controls".into(),
        ));
    }
    let effort: Effort = serde_json::from_str(value.get()).map_err(|_| wire_error())?;
    let thinking = if effort == Effort::None {
        serde_json::json!({"type":"disabled"})
    } else {
        serde_json::json!({"type":"enabled","effort":effort.as_str()})
    };
    let value_at = value.get().as_ptr() as usize - bytes.as_ptr() as usize;
    let prefix = std::str::from_utf8(&bytes[..value_at]).map_err(|_| wire_error())?;
    let key_at = prefix
        .rfind("\"reasoning_effort\"")
        .ok_or_else(wire_error)?;
    let replacement = format!("\"thinking\":{thinking}");
    let mut output = bytes::BytesMut::with_capacity(bytes.len() + replacement.len());
    output.extend_from_slice(&bytes[..key_at]);
    output.extend_from_slice(replacement.as_bytes());
    output.extend_from_slice(&bytes[value_at + value.get().len()..]);
    Ok(output.freeze())
}
pub(crate) fn capabilities(model: &str) -> Option<ModelCapabilities> {
    let (context, output, image, reasoning, efforts) = match model {
        "kimi-k2" | "k2" => (131_072, 32_768, false, false, vec![]),
        "kimi-k2-thinking" | "k2-thinking" => (
            131_072,
            32_768,
            false,
            true,
            vec![Effort::Low, Effort::High],
        ),
        "kimi-k2.5" | "k2.5" => (262_144, 32_768, true, true, vec![Effort::Low, Effort::High]),
        "kimi-k2.6"
        | "k2.6"
        | "kimi-k2.7-code"
        | "k2.7-code"
        | "kimi-k2.7-code-highspeed"
        | "k2.7-code-highspeed" => {
            (262_144, 65_536, true, true, vec![Effort::Low, Effort::High])
        }
        "kimi-k3" | "k3" | "kimi-k2.8" | "k2.8" | "kimi-k2.8-code" | "k2.8-code" => (
            1_048_576,
            65_536,
            true,
            true,
            vec![Effort::Low, Effort::High, Effort::Max],
        ),
        "kimi-k3-256k" | "k3-256k" => (
            262_144,
            65_536,
            true,
            true,
            vec![Effort::Low, Effort::High, Effort::Max],
        ),
        "moonshot-v1-8k" => (8_192, 8_192, false, false, vec![]),
        "moonshot-v1-32k" => (32_768, 32_768, false, false, vec![]),
        "moonshot-v1-128k" => (131_072, 32_768, false, false, vec![]),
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
            // Thinking models fix sampling by mode; do not advertise arbitrary
            // temperature/top_p controls or silently strip caller choices.
            temperature: !reasoning,
            top_p: !reasoning,
            stop: true,
            service_tier: false,
        }),
        efforts,
        image_in: image,
        structured_output: true,
        ..Default::default()
    })
}
pub(crate) fn classify(status: u16, body: &[u8]) -> ErrorClass {
    let value = errors::value(body);
    let error = errors::error(&value);
    let message = errors::message(error);
    if status == 403 && (message.contains("usage limit") || message.contains("quota")) {
        return ErrorClass::QuotaExhausted {
            scope: QuotaScope::Credential,
            resets_ms: None,
        };
    }
    if status == 403 && message.contains("concurrent request limit") {
        return ErrorClass::RateLimited;
    }
    if status == 429 && message.contains("overloaded") {
        return ErrorClass::Overloaded;
    }
    if status == 401 && message.contains("does not have access")
    {
        return ErrorClass::Forbidden;
    }
    if status == 401 && message.contains("model id does not exist") {
        return ErrorClass::NotFound;
    }
    if status == 400
        && (message.contains("model token limit") || message.contains("total message size"))
    {
        return ErrorClass::ContextTooLong;
    }
    errors::classify(status, body)
}
pub(crate) fn stream_error(value: &Value) -> GatewayError {
    errors::stream_with(value, classify)
}
