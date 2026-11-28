//! Google RPC status, ErrorInfo, QuotaFailure and RetryInfo; no upstream text escapes.
use crate::canonical::{ErrorClass, GatewayError, QuotaScope};
use crate::provider::ProviderError;
use http::HeaderMap;
use serde_json::Value;

pub fn classify(status: u16, _: &HeaderMap, body: &[u8]) -> ErrorClass {
    let value = serde_json::from_slice(body).unwrap_or(Value::Null);
    classify_value(status, &value)
}
fn classify_value(status: u16, value: &Value) -> ErrorClass {
    let error = value.get("error").unwrap_or(value);
    let reason = error["details"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|detail| detail["reason"].as_str());
    let message = error["message"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if reason.clone().any(|r| {
        matches!(
            r,
            "MODEL_NOT_FOUND" | "MODEL_NOT_AVAILABLE" | "MODEL_ACCESS_DENIED"
        )
    }) {
        return ErrorClass::NotFound;
    }
    if reason
        .clone()
        .any(|r| matches!(r, "API_KEY_INVALID" | "ACCESS_TOKEN_REVOKED"))
    {
        return ErrorClass::AuthRevoked;
    }
    match status {
        401 => ErrorClass::AuthExpired,
        403 => ErrorClass::Forbidden,
        404 => ErrorClass::NotFound,
        429 => {
            let violations = error["details"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|d| d["violations"].as_array().into_iter().flatten());
            let mut exhausted = false;
            let mut model = false;
            for violation in violations {
                let quota = violation["quotaId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                exhausted |= quota.contains("perday")
                    || quota.contains("per_day")
                    || quota.contains("daily");
                model |= violation["quotaDimensions"].get("model").is_some();
            }
            exhausted |= reason
                .clone()
                .any(|r| matches!(r, "QUOTA_EXHAUSTED" | "DAILY_LIMIT_EXCEEDED"));
            if exhausted {
                ErrorClass::QuotaExhausted {
                    scope: if model {
                        QuotaScope::Model
                    } else {
                        QuotaScope::Credential
                    },
                    resets_ms: None,
                }
            } else {
                ErrorClass::RateLimited
            }
        }
        400 if message.contains("token")
            && (message.contains("exceed") || message.contains("too long")) =>
        {
            ErrorClass::ContextTooLong
        }
        400 | 422 => ErrorClass::InvalidRequest,
        408 | 500 | 502 | 504 => ErrorClass::Transient,
        503 | 529 => ErrorClass::Overloaded,
        _ => ErrorClass::Unsupported,
    }
}
/// Google protobuf Duration JSON (seconds plus up to nine fractional digits).
/// Milliseconds round up, so fractional delays never retry early.
pub fn duration_ms(value: &str) -> Option<u64> {
    let value = value.strip_suffix('s')?;
    let (seconds, fraction) = value.split_once('.').unwrap_or((value, ""));
    if seconds.is_empty()
        || !seconds.bytes().all(|b| b.is_ascii_digit())
        || fraction.len() > 9
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let seconds = seconds.parse::<u64>().ok()?;
    let nanos = if fraction.is_empty() {
        0
    } else {
        fraction
            .parse::<u64>()
            .ok()?
            .checked_mul(10_u64.pow(9 - fraction.len() as u32))?
    };
    seconds
        .checked_mul(1000)?
        .checked_add(nanos.div_ceil(1_000_000))
}
pub fn retry_after(headers: &HeaderMap, value: &Value) -> Option<u64> {
    let header = headers
        .get("retry-after")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .and_then(|s| s.checked_mul(1000));
    let error = value.get("error").unwrap_or(value);
    let detail = error["details"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["@type"].as_str() == Some("type.googleapis.com/google.rpc.RetryInfo"))
        .filter_map(|d| d["retryDelay"].as_str().and_then(duration_ms))
        .max();
    header.into_iter().chain(detail).max()
}
pub fn upstream(status: u16, headers: &HeaderMap, body: &[u8]) -> ProviderError {
    let value = serde_json::from_slice(body).unwrap_or(Value::Null);
    ProviderError::Upstream {
        class: classify_value(status, &value),
        status,
        retry_after_ms: retry_after(headers, &value),
        diagnostic: None,
    }
}
pub fn in_band(value: &Value) -> GatewayError {
    let error = value.get("error").unwrap_or(value);
    let status = error["code"]
        .as_u64()
        .and_then(|v| u16::try_from(v).ok())
        .filter(|v| *v >= 400 && *v < 600)
        .or_else(|| {
            error["code"]
                .as_str()
                .and_then(|s| s.parse::<u16>().ok())
                .filter(|v| *v >= 400 && *v < 600)
        })
        .unwrap_or_else(
            || match error["status"].as_str().or_else(|| error["code"].as_str()) {
                Some("INVALID_ARGUMENT" | "invalid_argument") => 400,
                Some("UNAUTHENTICATED" | "unauthenticated") => 401,
                Some("PERMISSION_DENIED" | "permission_denied") => 403,
                Some("NOT_FOUND" | "not_found") => 404,
                Some("RESOURCE_EXHAUSTED" | "resource_exhausted" | "rate_limit_exceeded") => 429,
                Some("UNAVAILABLE" | "unavailable") => 503,
                Some("DEADLINE_EXCEEDED" | "deadline_exceeded") => 504,
                _ => 500,
            },
        );
    GatewayError::Upstream {
        class: classify_value(status, value),
        status,
        retry_after_ms: retry_after(&HeaderMap::new(), value),
        diagnostic: None,
    }
}
pub(super) fn decode() -> ProviderError {
    ProviderError::Decode("invalid Gemini response".into())
}
pub(super) fn transport(error: reqwest::Error) -> ProviderError {
    crate::provider::reqwest_transport_error(error)
}
pub(super) fn unavailable() -> ProviderError {
    ProviderError::Upstream { class: ErrorClass::NotFound, status: 404, retry_after_ms: None, diagnostic: None }
}
pub(super) fn translation(error: GatewayError) -> ProviderError {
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
        _ => ProviderError::Unsupported("Gemini request capability".into()),
    }
}
