use crate::auth::AuthError;
use crate::canonical::{ErrorClass, GatewayError, PoolExhaustionReason, WireProtocol};
use crate::provider::ProviderError;
use crate::router::RouteError;

pub(super) fn provider(error: ProviderError, model: &str) -> GatewayError {
    match error {
        ProviderError::Upstream { class, status, retry_after_ms, diagnostic } =>
            GatewayError::Upstream { class, status, retry_after_ms, diagnostic },
        ProviderError::Unsupported(feature) => GatewayError::Capability {
            feature,
            model: model.into(),
        },
        ProviderError::NativeRefusal(reason) => GatewayError::NativeRefusal { reason },
        ProviderError::StaleChain { reason, diagnostic } => GatewayError::StaleChain { reason, diagnostic },
        ProviderError::Cancelled => GatewayError::Cancelled,
        ProviderError::Auth(error) => preflight(error),
        ProviderError::Timeout { phase } => GatewayError::Timeout { phase },
        ProviderError::Transport(_) | ProviderError::Decode(_) => GatewayError::Upstream { class: ErrorClass::Transient,
        status: 502,
        retry_after_ms: None, diagnostic: None },
    }
}

/// Preserve the shared raw-admission failure across an upstream stream wrapper.
pub(super) fn admission(error: GatewayError) -> ProviderError {
    match error {
        GatewayError::Upstream { class, status, retry_after_ms, diagnostic } =>
            ProviderError::Upstream { class, status, retry_after_ms, diagnostic },
        GatewayError::Cancelled => ProviderError::Cancelled,
        GatewayError::Timeout { phase } => ProviderError::Timeout { phase },
        _ => ProviderError::Decode("invalid upstream frame".into()),
    }
}

pub(super) fn preflight(error: AuthError) -> GatewayError {
    use crate::auth::TokenErrorCategory;
    use crate::canonical::error::PreflightKind;
    let (kind, status, retry_after_ms) = match error {
        AuthError::TokenEndpoint(endpoint) => {
            let kind = match endpoint.category {
                TokenErrorCategory::Rejected => PreflightKind::TokenRejected,
                TokenErrorCategory::Declined => PreflightKind::TokenDeclined,
                TokenErrorCategory::AccountHold => PreflightKind::TokenAccountHold,
                TokenErrorCategory::InvalidScope => PreflightKind::TokenInvalidScope,
                TokenErrorCategory::Expired => PreflightKind::TokenExpired,
                TokenErrorCategory::RateLimited => PreflightKind::TokenRateLimited,
                TokenErrorCategory::Unavailable => PreflightKind::TokenUnavailable,
                TokenErrorCategory::InvalidResponse => PreflightKind::TokenInvalidResponse,
                TokenErrorCategory::Unsupported => PreflightKind::Unavailable,
                TokenErrorCategory::Transport => PreflightKind::TokenTransport,
                TokenErrorCategory::Cancelled => return GatewayError::Cancelled,
            };
            (kind, endpoint.status, endpoint.retry_after.map(|duration| duration.as_millis().min(u64::MAX as u128) as u64))
        }
        AuthError::UnknownAccount(_) | AuthError::MissingCredential(_) => (PreflightKind::MissingCredential, None, None),
        AuthError::NeedsSignIn(_) => (PreflightKind::NeedsSignIn, None, None),
        AuthError::AwaitingRefresh(_) => (PreflightKind::AwaitingRefresh, None, None),
        AuthError::Refresh(_) | AuthError::Vault(_) => (PreflightKind::Unavailable, None, None),
    };
    GatewayError::Preflight { kind, status, retry_after_ms }
}

pub(super) fn route(
    error: RouteError,
    model: &str,
    protocol: WireProtocol,
    now: i64,
) -> GatewayError {
    match error {
        RouteError::PoolExhausted { reason, next_available_ms } => GatewayError::PoolExhausted {
            model: model.into(),
            reason,
            next_available_ms,
            accounts: Vec::new(),
        },
        // To callers, a pool whose every account was tried is transiently exhausted.
        RouteError::AllTried => GatewayError::PoolExhausted {
            model: model.into(),
            reason: PoolExhaustionReason::BusyOrCooling,
            next_available_ms: None,
            accounts: Vec::new(),
        },
        RouteError::AllOverloaded { next_available_ms } => GatewayError::Upstream { class: ErrorClass::Overloaded,
        status: if protocol == WireProtocol::AnthropicMessages {
            529
        } else {
            503
        },
        retry_after_ms: next_available_ms.map(|at| at.saturating_sub(now).max(0) as u64), diagnostic: None },
        RouteError::ModelNotFound => GatewayError::ModelNotFound {
            model: model.into(),
        },
        RouteError::Capability { feature } => GatewayError::Capability {
            feature,
            model: model.into(),
        },
    }
}

pub(super) fn retryable(error: &GatewayError, family: crate::provider::ProviderFamily) -> bool {
    // The HTTP status outranks a retriable-looking body code, except Anthropic's
    // documented billing refusal: an API key with no credit answers 400
    // `invalid_request_error` ("credit balance is too low"), and other accounts
    // can still serve the request. A 400 `rate_limit_error` stays terminal.
    let billing = family == crate::provider::ProviderFamily::Anthropic
        && matches!(error, GatewayError::Upstream {
            status: 400,
            class: ErrorClass::QuotaExhausted { scope: crate::canonical::QuotaScope::Credential, .. },
            diagnostic: Some(crate::canonical::UpstreamDiagnostic { error_type: Some(crate::canonical::UpstreamErrorCode::InvalidRequestError), .. }),
            ..
        });
    if !billing && matches!(error, GatewayError::Upstream { status: 400, .. })
        || matches!(error, GatewayError::Upstream { status: 401 | 403, class, .. }
            if !matches!(class, ErrorClass::AuthExpired | ErrorClass::AuthRevoked))
    {
        return false;
    }
    matches!(
        error,
        GatewayError::Preflight { .. } |
        GatewayError::Interrupted
            | GatewayError::Timeout { phase: crate::canonical::TimeoutPhase::FirstEvent }
            | GatewayError::Upstream {
                class: ErrorClass::RateLimited
                    | ErrorClass::QuotaExhausted { .. }
                    | ErrorClass::Overloaded
                    | ErrorClass::Transient
                    | ErrorClass::AuthExpired
                    | ErrorClass::AuthRevoked,
                ..
            }
    )
}

/// Terminal suppression is for spent inference, not a local setup/credential
/// repair or a short account cooldown. True quota exhaustion still consumes
/// the official-client retry budget; transient pressure can recover later.
pub(super) fn native_retry_terminal(error: &GatewayError) -> bool {
    matches!(error,
        GatewayError::Interrupted
        | GatewayError::Timeout { phase: crate::canonical::TimeoutPhase::FirstEvent }
        | GatewayError::Upstream { class: ErrorClass::Transient | ErrorClass::Overloaded | ErrorClass::QuotaExhausted { .. }, .. }
        | GatewayError::PoolExhausted { reason: PoolExhaustionReason::QuotaExhausted, .. })
}

pub(super) fn class(error: &GatewayError) -> Option<ErrorClass> {
    match error {
        GatewayError::Preflight { .. } => None,
        GatewayError::Upstream { class, .. } => Some(*class),
        // A lost chain is routine connection lifecycle, never account health.
        GatewayError::Capability { .. } | GatewayError::NativeRefusal { .. } | GatewayError::StaleChain { .. } => Some(ErrorClass::Unsupported),
        GatewayError::ModelNotFound { .. } => Some(ErrorClass::NotFound),
        GatewayError::PoolExhausted { reason: PoolExhaustionReason::QuotaExhausted, next_available_ms, .. } => Some(ErrorClass::QuotaExhausted { scope: crate::canonical::QuotaScope::Model, resets_ms: *next_available_ms }),
        GatewayError::PoolExhausted { reason: PoolExhaustionReason::BusyOrCooling, .. } => Some(ErrorClass::RateLimited),
        GatewayError::Unauthorized | GatewayError::Cancelled | GatewayError::Timeout { .. } | GatewayError::Interrupted | GatewayError::Internal => None,
        _ => Some(ErrorClass::Transient),
    }
}
pub(super) fn retry_ms(error: &GatewayError, now: i64) -> Option<u64> {
    match error {
        GatewayError::Preflight { retry_after_ms, .. } => *retry_after_ms,
        GatewayError::Upstream {
            retry_after_ms,
            class,
            ..
        } => retry_after_ms.or_else(|| match class {
            ErrorClass::QuotaExhausted {
                resets_ms: Some(at),
                ..
            } => Some(at.saturating_sub(now).max(0) as u64),
            _ => None,
        }),
        GatewayError::PoolExhausted {
            next_available_ms: Some(at),
            ..
        } => Some(at.saturating_sub(now).max(0) as u64),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct Failures {
    limited: bool,
    transient_limit: bool,
    overloaded: bool,
    other: bool,
    next_ms: Option<i64>,
    last: Option<GatewayError>,
}
impl Failures {
    pub fn is_empty(&self) -> bool {
        self.last.is_none()
    }
    pub fn observe(&mut self, error: GatewayError, now: i64) {
        match class(&error) {
            Some(ErrorClass::RateLimited) => { self.limited = true; self.transient_limit = true; }
            Some(ErrorClass::QuotaExhausted { .. }) => self.limited = true,
            Some(ErrorClass::Overloaded) => self.overloaded = true,
            _ => self.other = true,
        }
        if let Some(wait) = retry_ms(&error, now) {
            let at = now.saturating_add(i64::try_from(wait).unwrap_or(i64::MAX));
            self.next_ms = Some(self.next_ms.map_or(at, |old| old.min(at)));
        }
        self.last = Some(error);
    }
    pub fn outcome(&self, model: &str, protocol: WireProtocol, now: i64) -> GatewayError {
        if self.limited && !self.overloaded && !self.other {
            return GatewayError::PoolExhausted {
                reason: if self.transient_limit { PoolExhaustionReason::BusyOrCooling } else { PoolExhaustionReason::QuotaExhausted },
                model: model.into(),
                next_available_ms: Some(self.next_ms.unwrap_or(now.saturating_add(1000))),
                accounts: Vec::new(),
            };
        }
        if self.overloaded && !self.limited && !self.other {
            return GatewayError::Upstream { class: ErrorClass::Overloaded,
            status: if protocol == WireProtocol::AnthropicMessages {
                529
            } else {
                503
            },
            retry_after_ms: self.next_ms.map(|at| at.saturating_sub(now).max(0) as u64), diagnostic: None };
        }
        self.last
            .clone()
            .unwrap_or_else(|| GatewayError::PoolExhausted {
                reason: PoolExhaustionReason::BusyOrCooling,
                model: model.into(),
                next_available_ms: Some(now.saturating_add(1000)),
                accounts: Vec::new(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn held_account_and_invalid_scope_keep_distinct_preflight_evidence() {
        use crate::auth::{TokenEndpointError, TokenErrorCategory};
        use crate::canonical::error::PreflightKind;
        for (category, expected) in [(TokenErrorCategory::AccountHold, PreflightKind::TokenAccountHold),
            (TokenErrorCategory::InvalidScope, PreflightKind::TokenInvalidScope)]
        {
            let error = preflight(AuthError::TokenEndpoint(TokenEndpointError { category, status: Some(403), retry_after: None }));
            assert!(matches!(error, GatewayError::Preflight { kind, status: Some(403), retry_after_ms: None } if kind == expected));
        }
    }
    #[test]
    fn routing_and_attempt_exhaustion_preserve_quota_vs_transient_pressure() {
        for reason in [PoolExhaustionReason::QuotaExhausted, PoolExhaustionReason::BusyOrCooling] {
            let error = route(RouteError::PoolExhausted { reason, next_available_ms: Some(2000) }, "model", WireProtocol::OpenAiChat, 1000);
            assert!(matches!(error, GatewayError::PoolExhausted { reason: actual, .. } if actual == reason));
            let mut failures = Failures::default();
            failures.observe(error, 1000);
            assert!(matches!(failures.outcome("model", WireProtocol::OpenAiChat, 1000), GatewayError::PoolExhausted { reason: actual, .. } if actual == reason));
        }
        let mut failures = Failures::default();
        failures.observe(GatewayError::Upstream { class: ErrorClass::QuotaExhausted { scope: crate::canonical::QuotaScope::Credential, resets_ms: Some(2000) }, status: 429, retry_after_ms: Some(1000), diagnostic: None }, 1000);
        failures.observe(GatewayError::Upstream { class: ErrorClass::RateLimited, status: 429, retry_after_ms: Some(1000), diagnostic: None }, 1000);
        assert!(matches!(failures.outcome("model", WireProtocol::OpenAiChat, 1000), GatewayError::PoolExhausted { reason: PoolExhaustionReason::BusyOrCooling, .. }));
    }
    #[test]
    fn only_anthropic_credit_refusal_on_a_400_fails_over() {
        use crate::provider::ProviderFamily;
        let anthropic = |body: &[u8]| provider(crate::provider::anthropic::errors::upstream(400, &http::HeaderMap::new(), body, 0), "model");
        // Anthropic reports an API key without credit as HTTP 400, not 429.
        let spent = anthropic(br#"{"type":"error","error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing to upgrade or purchase credits."}}"#);
        assert!(matches!(spent, GatewayError::Upstream { class: ErrorClass::QuotaExhausted { scope: crate::canonical::QuotaScope::Credential, .. }, .. }));
        assert!(retryable(&spent, ProviderFamily::Anthropic), "another account or the fallback model must get the request");
        // Elsewhere the status outranks a quota-looking body code on a 400.
        assert!(!retryable(&spent, ProviderFamily::OpenAi));
        // A 400 that is not the billing refusal stays terminal, even when it reads as quota.
        let limited = anthropic(br#"{"type":"error","error":{"type":"rate_limit_error","message":"usage limit reached"}}"#);
        assert!(matches!(limited, GatewayError::Upstream { class: ErrorClass::QuotaExhausted { .. }, .. }));
        assert!(!retryable(&limited, ProviderFamily::Anthropic));
        let invalid = anthropic(br#"{"type":"error","error":{"type":"invalid_request_error","message":"messages: field required"}}"#);
        assert!(!retryable(&invalid, ProviderFamily::Anthropic));
    }
}

