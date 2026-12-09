//! OpenAI API error taxonomy. Provider bodies never escape in errors.
use crate::canonical::{ErrorClass, QuotaScope, UpstreamDiagnostic, UpstreamErrorCode, UpstreamEvent, UpstreamPhase, UpstreamStatusSource};
use crate::provider::ProviderError;
use http::HeaderMap;
use serde_json::Value;

pub fn classify(status: u16, body: &[u8], now_ms: i64) -> ErrorClass {
    let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    classify_value(status, &value, now_ms)
}
pub(crate) fn classify_value(status: u16, value: &Value, now_ms: i64) -> ErrorClass {
    let error = value.get("error").unwrap_or(value);
    let codes = [error["code"].as_str(), error["type"].as_str()];
    let has = |code| codes.contains(&Some(code));
    if has("insufficient_quota") || has("usage_limit_reached") || has("usage_not_included") || has("billing_hard_limit_reached")
    {
        return ErrorClass::QuotaExhausted {
            scope: QuotaScope::Credential,
            resets_ms: reset(error, now_ms),
        };
    }
    if has("context_length_exceeded") || has("context_window_exceeded") || has("context_too_large") {
        return ErrorClass::ContextTooLong;
    }
    if has("invalid_api_key") || has("token_revoked") || has("account_deactivated") {
        return ErrorClass::AuthRevoked;
    }
    if has("token_expired") || has("expired_token") {
        return ErrorClass::AuthExpired;
    }
    if has("model_not_found") {
        return ErrorClass::NotFound;
    }
    if has("unsupported_native_inflight_message") || value["code"] == "unsupported_native_inflight_message" {
        return ErrorClass::InvalidRequest;
    }
    match status {
        401 => ErrorClass::AuthExpired,
        403 => ErrorClass::Forbidden,
        404 => ErrorClass::NotFound,
        408 | 500 | 502 | 504..=599 => ErrorClass::Transient,
        429 => ErrorClass::RateLimited,
        503 => ErrorClass::Overloaded,
        400..=499 => ErrorClass::InvalidRequest,
        _ => ErrorClass::Transient,
    }
}
/// Status for an unwrapped in-band error. A recognized code takes precedence
/// over its type; unknown codes still fall back to a recognized type.
pub(crate) fn stream_status(value: &Value) -> u16 {
    let error = value.get("error").unwrap_or(value);
    value["status_code"]
        .as_u64()
        .or_else(|| value["status"].as_u64())
        .and_then(|status| u16::try_from(status).ok())
        .or_else(|| {
            [error["code"].as_str(), value["code"].as_str().filter(|code| *code == "unsupported_native_inflight_message"), error["type"].as_str()]
                .into_iter()
                .flatten()
                .find_map(|code| match code {
                    "rate_limit_exceeded"
                    | "rate_limit_error"
                    | "insufficient_quota"
                    | "usage_not_included"
                    | "usage_limit_reached"
                    | "billing_hard_limit_reached" => Some(429),
                    "invalid_api_key"
                    | "token_expired"
                    | "token_revoked"
                    | "expired_token"
                    | "account_deactivated"
                    | "authentication_error" => Some(401),
                    "permission_error" => Some(403),
                    "invalid_request_error"
                    | "unsupported_native_inflight_message"
                    | "context_length_exceeded"
                    | "context_window_exceeded"
                    | "context_too_large" => Some(400),
                    "model_not_found" | "not_found_error" => Some(404),
                    "server_error" => Some(500),
                    "overloaded_error" => Some(503),
                    _ => None,
                })
        })
        .unwrap_or(502)
}
/// Capture only closed identifiers; numeric evidence is independent of routing classification.
fn reported_status(value: &Value) -> Option<u16> {
    ["status_code", "status"].into_iter().find_map(|key| {
        value[key].as_u64().and_then(|status| u16::try_from(status).ok()).filter(|status| (100..=599).contains(status))
    })
}
fn token(value: &Value) -> Option<UpstreamErrorCode> {
    (!value.is_null()).then(|| value.as_str().map(UpstreamErrorCode::from_token).unwrap_or(UpstreamErrorCode::Unrecognized))
}
pub(crate) fn diagnostic(value: &Value, phase: UpstreamPhase, http_status: Option<u16>) -> UpstreamDiagnostic {
    let event = match value["type"].as_str() {
        Some("response.failed") => Some(UpstreamEvent::ResponseFailed),
        Some("error") => Some(UpstreamEvent::Error),
        _ if value.get("error").is_some_and(|error| !error.is_null()) => Some(UpstreamEvent::Error),
        _ => None,
    };
    let payload = if event == Some(UpstreamEvent::ResponseFailed) { &value["response"] } else { value };
    let error = payload.get("error").unwrap_or(payload);
    let reported_status = http_status.or_else(|| reported_status(payload)).or_else(|| reported_status(error));
    UpstreamDiagnostic {
        phase, event,
        code: token(&error["code"]).or_else(|| token(&payload["code"])),
        error_type: token(&error["type"]),
        status_source: if http_status.is_some() { UpstreamStatusSource::Http } else if reported_status.is_some() { UpstreamStatusSource::InBand } else { UpstreamStatusSource::Inferred },
        reported_status,
        transport_category: None, websocket_close_code: None, context_tokens: None, detail: None, request_id: None, thinking_binding: None,
    }
}
pub(crate) fn with_http_status(mut error: ProviderError, status: u16, phase: UpstreamPhase) -> ProviderError {
    if let ProviderError::Upstream { diagnostic, .. } = &mut error {
        let evidence = diagnostic.get_or_insert_with(|| UpstreamDiagnostic::inferred(phase));
        evidence.phase = phase;
        evidence.status_source = UpstreamStatusSource::Http;
        evidence.reported_status = Some(status);
    }
    error
}

pub(crate) fn termination(phase: UpstreamPhase) -> ProviderError {
    crate::provider::transport_failure(phase, if phase == UpstreamPhase::Decode {
        crate::canonical::UpstreamTransportCategory::Protocol
    } else { crate::canonical::UpstreamTransportCategory::ReadFailure }, None)
}

/// In-band errors do not always carry an HTTP status.
pub(crate) fn stream(value: &Value, phase: UpstreamPhase) -> crate::canonical::GatewayError {
    let diagnostic = diagnostic(value, phase, None);
    let value = if value["type"] == "response.failed" {
        &value["response"]
    } else {
        value
    };
    let status = stream_status(value);
    let mut headers = HeaderMap::new();
    if let Some(values) = value["headers"].as_object() {
        for (name, value) in values {
            if let (Ok(name), Some(value)) = (
                http::HeaderName::from_bytes(name.as_bytes()),
                value.as_str(),
            ) && let Ok(value) = http::HeaderValue::from_str(value)
            {
                headers.insert(name, value);
            }
        }
    }
    let now_ms = crate::auth::lifecycle::now_ms();
    let class = classify_value(status, value, now_ms);
    crate::canonical::GatewayError::Upstream {
        retry_after_ms: retry_delay(&headers, &class, now_ms),
        class,
        status,
        diagnostic: Some(diagnostic),
    }
}
fn reset(error: &Value, now_ms: i64) -> Option<i64> {
    error["resets_at"]
        .as_i64()
        .filter(|n| *n >= 0)
        .and_then(|n| n.checked_mul(1000))
        .or_else(|| {
            error["resets_in_seconds"]
                .as_i64()
                .filter(|n| *n >= 0)
                .and_then(|n| n.checked_mul(1000))
                .and_then(|n| now_ms.checked_add(n))
        })
}
/// Retry-After seconds (including fractional vendor values), HTTP dates and ms.
pub fn retry_after(headers: &HeaderMap, now_ms: i64) -> Option<u64> {
    if let Some(ms) = headers
        .get("retry-after-ms")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.parse::<f64>().ok())
    {
        return millis(ms);
    }
    let value = headers.get("retry-after")?.to_str().ok()?;
    if let Ok(seconds) = value.parse::<f64>() {
        return millis(seconds * 1000.0);
    }
    let time = httpdate::parse_http_date(value)
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    let deadline = i64::try_from(time.as_millis()).ok()?;
    Some(deadline.saturating_sub(now_ms).max(0) as u64)
}
fn millis(value: f64) -> Option<u64> {
    (value.is_finite() && value >= 0.0 && value < u64::MAX as f64).then(|| value.ceil() as u64)
}
pub fn upstream(status: u16, headers: &HeaderMap, body: &[u8], now_ms: i64) -> ProviderError {
    upstream_with_phase(status, headers, body, now_ms, UpstreamPhase::HttpResponse)
}
pub(crate) fn upstream_with_phase(status: u16, headers: &HeaderMap, body: &[u8], now_ms: i64, phase: UpstreamPhase) -> ProviderError {
    let value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let class = classify_value(status, &value, now_ms);
    ProviderError::Upstream {
        retry_after_ms: retry_delay(headers, &class, now_ms),
        class,
        status,
        diagnostic: Some(diagnostic(&value, phase, Some(status))),
    }
}
fn retry_delay(headers: &HeaderMap, class: &ErrorClass, now_ms: i64) -> Option<u64> {
    retry_after(headers, now_ms).or_else(|| match class {
        ErrorClass::QuotaExhausted {
            resets_ms: Some(reset),
            ..
        } => Some(reset.saturating_sub(now_ms).max(0) as u64),
        _ => None,
    })
}
