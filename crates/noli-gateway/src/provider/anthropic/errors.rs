//! Sanitized Claude failure taxonomy. No provider message crosses this boundary.
use super::quota;
use crate::canonical::{ContextTokens, ErrorClass, GatewayError, QuotaScope, UpstreamDiagnostic, UpstreamErrorCode, UpstreamEvent, UpstreamPhase, UpstreamStatusSource};
use crate::provider::ProviderError;
use http::HeaderMap;
use serde_json::Value;

pub fn classify(status: u16, headers: &HeaderMap, body: &[u8]) -> ErrorClass {
    let value = serde_json::from_slice(body).unwrap_or(Value::Null);
    classify_value(status, headers, &value)
}
fn classify_value(status: u16, headers: &HeaderMap, value: &Value) -> ErrorClass {
    let error = value.get("error").unwrap_or(value);
    let kind = error["type"].as_str().unwrap_or_default();
    let message = error["message"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if status == 529 || kind == "overloaded_error" {
        return ErrorClass::Overloaded;
    }
    if status == 401 || kind == "authentication_error" {
        return if message.contains("expired") && !message.contains("revoked") {
            ErrorClass::AuthExpired
        } else {
            ErrorClass::AuthRevoked
        };
    }
    if status == 403 || kind == "permission_error" {
        return if message.contains("revoked") || message.contains("disabled") {
            ErrorClass::AuthRevoked
        } else {
            ErrorClass::Forbidden
        };
    }
    if status == 429 || kind == "rate_limit_error" {
        if let Some((scope, resets_ms)) = quota::rejection(headers) {
            return ErrorClass::QuotaExhausted { scope, resets_ms };
        }
        if [
            "usage limit",
            "weekly limit",
            "7-day",
            "5-hour",
            "quota",
            "credit balance",
            "insufficient credit",
        ]
        .iter()
        .any(|s| message.contains(s))
        {
            return ErrorClass::QuotaExhausted {
                scope: QuotaScope::Credential,
                resets_ms: None,
            };
        }
        return ErrorClass::RateLimited;
    }
    if status == 402 || message.contains("credit balance is too low") {
        return ErrorClass::QuotaExhausted {
            scope: QuotaScope::Credential,
            resets_ms: None,
        };
    }
    if status == 400
        || status == 413
        || kind == "invalid_request_error"
        || kind == "request_too_large"
    {
        return if [
            "prompt is too long",
            "context length",
            "context window",
            "too many tokens",
        ]
        .iter()
        .any(|s| message.contains(s))
        {
            ErrorClass::ContextTooLong
        } else {
            ErrorClass::InvalidRequest
        };
    }
    if kind == "not_found_error" { return ErrorClass::NotFound; }
    if kind == "api_error" || status == 0 { return ErrorClass::Transient; }
    match status {
        404 => ErrorClass::NotFound,
        405 | 415 | 501 => ErrorClass::Unsupported,
        503 => ErrorClass::Overloaded,
        408 | 409 | 425 | 500..=599 => ErrorClass::Transient,
        _ => ErrorClass::InvalidRequest,
    }
}
/// Numbers of a context-length rejection, so the caller sees the native grammar
/// (`prompt is too long: N tokens > M maximum`) its compaction needs.
fn context_tokens(class: &ErrorClass, value: &Value) -> Option<ContextTokens> {
    if *class != ErrorClass::ContextTooLong { return None; }
    value.get("error").unwrap_or(value).get("message").and_then(Value::as_str).and_then(ContextTokens::parse)
}
pub fn upstream(status: u16, headers: &HeaderMap, body: &[u8], now_ms: i64) -> ProviderError {
    let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let class = classify_value(status, headers, &value);
    let reset_delay = match class {
        ErrorClass::QuotaExhausted {
            resets_ms: Some(reset),
            ..
        } if reset > now_ms => Some((reset - now_ms) as u64),
        _ => None,
    };
    let tokens = context_tokens(&class, &value);
    ProviderError::Upstream {
        class,
        status,
        retry_after_ms: quota::retry_after(headers, now_ms).max(reset_delay),
        diagnostic: Some(UpstreamDiagnostic {
            error_type: value.get("error").unwrap_or(&value).get("type")
                .and_then(Value::as_str).map(UpstreamErrorCode::from_token),
            status_source: UpstreamStatusSource::Http,
            reported_status: Some(status),
            context_tokens: tokens,
            ..UpstreamDiagnostic::inferred(UpstreamPhase::HttpResponse)
        }),
    }
}
/// SSE failures carry a native type, not an HTTP failure status. The outward
/// 502 is the gateway's response status; diagnostics retain the absent upstream
/// status so executor recovery cannot mistake it for an inference HTTP401.
pub fn stream(value: &Value) -> GatewayError {
    let kind = value.get("error").unwrap_or(value).get("type").and_then(Value::as_str);
    let class = classify_value(0, &HeaderMap::new(), value);
    GatewayError::Upstream {
        retry_after_ms: None,
        diagnostic: Some(UpstreamDiagnostic {
            event: Some(UpstreamEvent::Error),
            error_type: kind.map(UpstreamErrorCode::from_token),
            status_source: UpstreamStatusSource::InBand,
            context_tokens: context_tokens(&class, value),
            ..UpstreamDiagnostic::inferred(UpstreamPhase::SseStream)
        }),
        class,
        status: 502,
    }
}
pub(crate) fn request(error: GatewayError) -> ProviderError {
    match error {
        GatewayError::Upstream {
            class,
            status,
            retry_after_ms,
            diagnostic,
        } => ProviderError::Upstream {
            class,
            status,
            retry_after_ms,
            diagnostic,
        },
        GatewayError::Capability { feature, .. } => ProviderError::Unsupported(feature),
        _ => ProviderError::Unsupported("Anthropic request".into()),
    }
}
pub(crate) fn invalid() -> ProviderError {
    ProviderError::Upstream { class: ErrorClass::InvalidRequest, status: 400, retry_after_ms: None, diagnostic: None }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::canonical::WireProtocol;
    use crate::protocol::encode_error;

    fn caller(error: ProviderError) -> (u16, Value) {
        let ProviderError::Upstream { class, status, retry_after_ms, diagnostic } = error else { panic!("upstream") };
        let (status, body) = encode_error(WireProtocol::AnthropicMessages, &GatewayError::Upstream { class, status, retry_after_ms, diagnostic });
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[test]
    fn prompt_too_long_reaches_the_caller_in_the_native_grammar() {
        // The native oracle's captured 400 (compact-reactive-ptl@a #9), as OMP's
        // overflow matcher (`/prompt is too long/i`) and CC `C9e` read it.
        let body = br#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 213000 tokens > 200000 maximum"},"request_id":"req_x"}"#;
        let (status, value) = caller(upstream(400, &HeaderMap::new(), body, 0));
        assert_eq!(status, 400);
        assert_eq!(value["error"]["type"], "invalid_request_error");
        let message = value["error"]["message"].as_str().unwrap();
        assert!(message.starts_with("prompt is too long: 213000 tokens > 200000 maximum ("), "{message}");
        assert!(!message.contains("req_x"));
        // In-band (SSE) rejections keep the grammar too; unparseable text keeps the phrase.
        let (_, value) = caller(request(stream(&serde_json::json!({"type":"error","error":{"type":"invalid_request_error","message":"Prompt is too long"}}))));
        assert!(value["error"]["message"].as_str().unwrap().starts_with("prompt is too long ("));
        // Other provider text still never crosses the boundary.
        let private = br#"{"type":"error","error":{"type":"invalid_request_error","message":"secret https://private.invalid"}}"#;
        let (_, value) = caller(upstream(400, &HeaderMap::new(), private, 0));
        assert!(!value["error"]["message"].as_str().unwrap().contains("secret"));
    }

    #[test]
    fn request_too_large_keeps_its_413() {
        let body = br#"{"type":"error","error":{"type":"request_too_large","message":"Request exceeds the maximum size"}}"#;
        let (status, value) = caller(upstream(413, &HeaderMap::new(), body, 0));
        assert_eq!((status, value["error"]["type"].as_str()), (413, Some("request_too_large")));
        assert_eq!(ContextTokens::parse("Prompt is too long: 7 token >  5"), Some(ContextTokens { actual: 7, limit: 5 }));
        assert_eq!(ContextTokens::parse("prompt is too long"), None);
    }
}
