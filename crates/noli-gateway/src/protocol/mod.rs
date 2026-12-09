//! Lossless request codecs and bounded response framing for Gateway protocols.

pub mod anthropic;
pub mod gemini;
mod openai;
pub mod openai_chat;
pub mod openai_responses;
pub(crate) mod request;
pub mod response;
pub mod stream;

use crate::canonical::{CanonicalRequest, ErrorClass, GatewayError, WireProtocol};
use bytes::Bytes;
pub use response::{CanonicalResponse, ResponseAssembler, emit_response, parse_response};
pub use stream::{StreamDecoder, StreamEncoder, StreamTransport};

/// Decode one client request. Gemini model names normally come from the URL.
pub fn parse_request(
    protocol: WireProtocol,
    body: &[u8],
    url_model: Option<&str>,
) -> Result<CanonicalRequest, GatewayError> {
    match protocol {
        WireProtocol::OpenAiChat => openai_chat::parse_request(body, url_model),
        WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => {
            openai_responses::parse_request(body, url_model)
        }
        WireProtocol::AnthropicMessages => anthropic::parse_request(body, url_model),
        WireProtocol::GeminiGenerate => gemini::parse_request(body, url_model),
        WireProtocol::GeminiInteractions => Err(unsupported(
            url_model.unwrap_or_default(),
            "Gemini Interactions canonical translation",
        )),
    }
}

/// Encode a canonical request. Native-only fields never cross protocols.
pub fn emit_request(
    protocol: WireProtocol,
    request: &CanonicalRequest,
) -> Result<Bytes, GatewayError> {
    emit_request_for_model(protocol, request, &request.model)
}

/// Apply destination constraints to the actual upstream, preserving the alias
/// on client-facing errors and encoded request until the explicit model rewrite.
pub(crate) fn emit_request_for_model(
    protocol: WireProtocol,
    request: &CanonicalRequest,
    actual_model: &str,
) -> Result<Bytes, GatewayError> {
    crate::translate::matrix::check_protocol_for_model(request, protocol, actual_model)?;
    match protocol {
        WireProtocol::OpenAiChat => openai_chat::emit_request_checked(request),
        WireProtocol::OpenAiResponses | WireProtocol::CodexResponses => {
            openai_responses::emit_request_checked(request)
        }
        WireProtocol::AnthropicMessages => anthropic::emit_request_checked(request),
        WireProtocol::GeminiGenerate => gemini::emit_request_checked(request),
        WireProtocol::GeminiInteractions => Err(unsupported(
            &request.model,
            "Gemini Interactions canonical translation",
        )),
    }
}

/// Invalid client syntax, deliberately without echoing potentially secret input.
pub(crate) fn invalid() -> GatewayError {
    GatewayError::Upstream { class: ErrorClass::InvalidRequest,
    status: 400,
    retry_after_ms: None, diagnostic: None }
}

pub(crate) fn unsupported(model: &str, feature: impl Into<String>) -> GatewayError {
    GatewayError::Capability {
        model: model.to_owned(),
        feature: feature.into(),
    }
}

/// Native HTTP and stream clients receive the same bounded retry hint.
pub fn retry_after_ms(error: &GatewayError, now_ms: i64) -> Option<u64> {
    match error {
        GatewayError::PoolExhausted { next_available_ms: Some(next), .. } =>
            Some(next.saturating_sub(now_ms).max(0) as u64),
        GatewayError::PoolExhausted { next_available_ms: None, .. } => Some(1000),
        GatewayError::Upstream { retry_after_ms, .. } | GatewayError::Preflight { retry_after_ms, .. } => *retry_after_ms,
        _ => None,
    }
}

/// Render errors in the client's native envelope. No provider body is echoed.
pub fn encode_error(protocol: WireProtocol, error: &GatewayError) -> (u16, Bytes) {
    use serde_json::json;
    let (status, code) = match error {
        GatewayError::Capability { .. } | GatewayError::NativeRefusal { .. } => (400, "unsupported_feature"),
        // OpenAI's WebSocket-mode code for an unresolvable chain. Clients
        // (OMP included) answer it by replaying full input without the id.
        GatewayError::StaleChain { .. } => (400, "previous_response_not_found"),
        GatewayError::ModelNotFound { .. } => (404, "model_not_found"),
        GatewayError::PoolExhausted {
            reason: crate::canonical::PoolExhaustionReason::QuotaExhausted,
            ..
        } => (429, "usage_limit_reached"),
        GatewayError::PoolExhausted {
            reason: crate::canonical::PoolExhaustionReason::BusyOrCooling,
            ..
        } => (429, "rate_limit_error"),
        GatewayError::Unauthorized => (401, "authentication_error"),
        GatewayError::PayloadTooLarge { .. } => (413, "request_too_large"),
        // Token endpoint statuses are internal evidence, not inference or
        // caller authentication responses. Never forward their bodies/headers.
        GatewayError::Preflight { kind, .. } => (
            if matches!(kind, crate::canonical::error::PreflightKind::AwaitingRefresh
                | crate::canonical::error::PreflightKind::TokenRateLimited
                | crate::canonical::error::PreflightKind::TokenUnavailable
                | crate::canonical::error::PreflightKind::Unavailable) { 503 } else { 502 },
            "upstream_credentials_unavailable",
        ),
        GatewayError::Upstream { status, class, diagnostic, .. } => match class {
            // A stream frame the decoder rejected after the upstream answered
            // 200 is a bad upstream stream, not the caller's request.
            ErrorClass::InvalidRequest if diagnostic.is_some_and(|diagnostic| diagnostic.event == Some(crate::canonical::UpstreamEvent::InvalidFrame)) =>
                (*status, "upstream_error"),
            ErrorClass::Unsupported if *status == 404 => (404, "not_found_error"),
            ErrorClass::InvalidRequest if *status == 405 => (405, "invalid_request_error"),
            // A byte/media 413 stays a 413: callers tell payload rejections from token
            // overflow by status (OMP `Flag.PayloadRejected`).
            ErrorClass::InvalidRequest | ErrorClass::ContextTooLong if *status == 413 => (413, "request_too_large"),
            ErrorClass::InvalidRequest | ErrorClass::ContextTooLong | ErrorClass::Unsupported => {
                (400, "invalid_request_error")
            }
            ErrorClass::RateLimited => (429, "rate_limit_error"),
            ErrorClass::QuotaExhausted { .. } => (429, "usage_limit_reached"),
            ErrorClass::Overloaded => (
                if protocol == WireProtocol::AnthropicMessages {
                    529
                } else {
                    503
                },
                "overloaded_error",
            ),
            _ => (*status, "upstream_error"),
        },
        GatewayError::Timeout { .. } => (504, "gateway_timeout"),
        GatewayError::Cancelled => (499, "cancelled"),
        GatewayError::Interrupted => (502, "interrupted"),
        GatewayError::Internal => (500, "internal_error"),
    };
    let mut message = match error {
        GatewayError::Preflight { .. } => "Upstream credentials are unavailable".into(),
        GatewayError::PoolExhausted {
            reason: crate::canonical::PoolExhaustionReason::QuotaExhausted,
            model,
            next_available_ms,
            accounts,
        } => {
            let mut message = if accounts.is_empty() {
                format!("Every account that can serve this `{model}` request has reached its usage limit")
            } else {
                format!("No account can take this `{model}` request: {}", account_blocks(accounts))
            };
            if let Some(reset) = next_available_ms {
                use std::fmt::Write;
                let _ = write!(message, "; earliest reset at Unix time {reset} ms");
            }
            message
        }
        GatewayError::PoolExhausted {
            reason: crate::canonical::PoolExhaustionReason::BusyOrCooling,
            model,
            accounts,
            ..
        } => if accounts.is_empty() {
            format!("Accounts for `{model}` are temporarily busy or cooling down")
        } else {
            format!("No account can take this `{model}` request right now: {}", account_blocks(accounts))
        },
        GatewayError::Upstream {
            class: ErrorClass::QuotaExhausted { .. },
            ..
        } => "Usage limit reached for the upstream account".into(),
        // Preserve the transport meaning, not just its inferred status. OMP
        // recognizes this socket-close condition and can continue committed
        // text with its existing history instead of replaying the request.
        GatewayError::Upstream {
            class: ErrorClass::Transient, status, diagnostic: Some(diagnostic), ..
        } if *status >= 500 && diagnostic.event == Some(crate::canonical::UpstreamEvent::ConnectionClosed) =>
            format!("The socket connection was closed unexpectedly (gateway status {status}; {diagnostic})"),
        // Context-length rejections keep the provider's grammar, numbers only, so the
        // caller's overflow recovery fires and can size its compaction (CC `C9e`).
        GatewayError::Upstream { class: ErrorClass::ContextTooLong, status, diagnostic, .. } => {
            let lead = match diagnostic.and_then(|diagnostic| diagnostic.context_tokens) {
                Some(tokens) => format!("prompt is too long: {} tokens > {} maximum", tokens.actual, tokens.limit),
                None => "prompt is too long".to_owned(),
            };
            match diagnostic {
                Some(diagnostic) => format!("{lead} (gateway status {status}; {diagnostic})"),
                None => lead,
            }
        }
        // A thinking block whose conversation prefix changed keeps the provider's
        // grammar, numbers only, so the caller's prefix-binding recovery fires (OMP
        // `isThinkingPrefixBindingError`) and strips the bound thinking from there on.
        // The path indexes the body sent upstream, which replay projection only
        // shortens (blocks and whole messages removed), so it never points past
        // the caller's own bound block: at worst the caller strips a little more.
        GatewayError::Upstream {
            status, diagnostic: Some(diagnostic @ crate::canonical::UpstreamDiagnostic { thinking_binding: Some(path), .. }), ..
        } => format!(
            "messages.{}.content.{}: Invalid `signature` in `thinking` block. The block is bound to a different conversation (gateway status {status}; {diagnostic})",
            path.message, path.content,
        ),
        GatewayError::Upstream { status, diagnostic: Some(diagnostic), .. } =>
            format!("Upstream failure (gateway status {status}; {diagnostic})"),
        GatewayError::StaleChain { diagnostic: Some(diagnostic), .. } => format!("{error} ({diagnostic})"),
        _ => error.to_string(),
    };
    // SSE/WebSocket terminal events cannot add HTTP response headers. OMP's
    // native error parser consumes this hint before applying session backoff.
    if let Some(ms) = retry_after_ms(error, crate::auth::lifecycle::now_ms()) {
        use std::fmt::Write;
        let _ = write!(message, "; retry-after-ms={ms}");
    }
    let body = match protocol {
        WireProtocol::AnthropicMessages => {
            let native = match status {
                400 | 405 => "invalid_request_error",
                401 => "authentication_error",
                403 => "permission_error",
                404 => "not_found_error",
                413 => "request_too_large",
                429 => "rate_limit_error",
                503 | 529 => "overloaded_error",
                _ => "api_error",
            };
            json!({"type":"error","error":{"type":native,"message":message}})
        }
        WireProtocol::GeminiGenerate | WireProtocol::GeminiInteractions => {
            let native = match status {
                400 | 405 => "INVALID_ARGUMENT",
                401 => "UNAUTHENTICATED",
                403 => "PERMISSION_DENIED",
                404 => "NOT_FOUND",
                408 | 504 => "DEADLINE_EXCEEDED",
                413 | 429 => "RESOURCE_EXHAUSTED",
                499 => "CANCELLED",
                503 => "UNAVAILABLE",
                _ => "INTERNAL",
            };
            let mut body = json!({"error":{"code":status,"status":native,"message":message}});
            if status == 429 {
                let reason = if code == "usage_limit_reached" {
                    "QUOTA_EXHAUSTED"
                } else {
                    "RATE_LIMIT_EXCEEDED"
                };
                body["error"]["details"] = json!([{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":reason,"domain":"noli.gateway"}]);
            }
            body
        }
        _ => {
            let (kind, param) = match error {
                GatewayError::StaleChain { .. } => ("invalid_request_error", Some("previous_response_id")),
                _ if status == 429 => ("rate_limit_error", None),
                _ => (code, None),
            };
            json!({"error":{"type":kind,"code":code,"message":message,"param":param}})
        }
    };
    (status, Bytes::from(body.to_string()))
}

/// `A reached its usage limit (resets …); B is turned off in Models & accounts`.
fn account_blocks(accounts: &[crate::canonical::AccountBlock]) -> String {
    use crate::canonical::AccountBlockCause;
    use std::fmt::Write;
    const SHOWN: usize = 8;
    let at = |ms: i64| chrono::DateTime::from_timestamp_millis(ms)
        .map_or_else(|| format!("Unix time {ms} ms"), |at| at.format("%Y-%m-%d %H:%M UTC").to_string());
    let mut text = String::new();
    for (index, block) in accounts.iter().take(SHOWN).enumerate() {
        if index > 0 { text.push_str("; "); }
        let account = &block.account;
        let _ = match &block.cause {
            AccountBlockCause::UsageLimit { resets_ms: Some(reset) } => write!(text, "{account} reached its usage limit (resets {})", at(*reset)),
            AccountBlockCause::UsageLimit { resets_ms: None } => write!(text, "{account} reached its usage limit"),
            AccountBlockCause::Credential => write!(text, "{account} needs its sign-in refreshed"),
            AccountBlockCause::AwaitingRefresh => write!(text, "{account} is waiting for another machine to refresh its credential"),
            AccountBlockCause::Cooling { until_ms } => write!(text, "{account} is cooling down after an upstream error until {}", at(*until_ms)),
            AccountBlockCause::Busy => write!(text, "{account} is at its concurrency limit"),
            AccountBlockCause::TurnedOff => write!(text, "{account} is turned off in Models & accounts"),
            AccountBlockCause::Unsupported { feature } => write!(text, "{account} cannot serve this request ({feature})"),
            AccountBlockCause::Unavailable { reason } => write!(text, "{account} is unavailable ({reason})"),
        };
    }
    if accounts.len() > SHOWN {
        let _ = write!(text, "; and {} more", accounts.len() - SHOWN);
    }
    text
}
