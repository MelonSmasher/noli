//! Passive Anthropic response-header quota observations and retry hints.
use crate::canonical::QuotaScope;
use crate::quota::{QuotaObservation, QuotaSource, QuotaWindow, UnifiedRateLimit, UnifiedWindow};
use chrono::DateTime;
use http::HeaderMap;

/// Model-specific rate-limit buckets can be omitted on responses for other
/// models; absence is not an account-wide removal.
pub(crate) const WINDOWS: [&str; 4] = ["5h", "7d", "7d_oi", "overage"];

fn value<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
}
fn window_value<'a>(headers: &'a HeaderMap, window: &str, field: &str) -> &'a str {
    value(
        headers,
        &format!("anthropic-ratelimit-unified-{window}-{field}"),
    )
}
fn status(headers: &HeaderMap, window: &str, expected: &str) -> bool {
    window_value(headers, window, "status").eq_ignore_ascii_case(expected)
}
fn utilization(raw: &str) -> Option<f64> {
    raw.parse::<f64>()
        .ok()
        .filter(|n| n.is_finite() && *n >= 0.0)
}
/// Provider percentages can exceed 100 while requests remain admitted.
/// Keep the reported value; only routing headroom and bar widths are capped.
pub(crate) fn used_basis_points(percent: f64) -> Option<u32> {
    let bp = (percent * 100.0).round();
    (percent >= 0.0 && bp.is_finite() && (0.0..=f64::from(u32::MAX)).contains(&bp))
        .then_some(bp as u32)
}

/// Provider epoch seconds (including fractions), RFC3339 or HTTP-date to Unix ms.
pub fn timestamp(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    if let Ok(seconds) = raw.parse::<f64>() {
        let ms = seconds * 1000.0;
        return (ms.is_finite() && ms >= 0.0 && ms < i64::MAX as f64).then_some(ms as i64);
    }
    DateTime::parse_from_rfc3339(raw)
        .or_else(|_| DateTime::parse_from_rfc2822(raw))
        .ok()
        .map(|time| time.timestamp_millis())
        .filter(|ms| *ms >= 0)
}
/// Retry-After is a relative duration, unlike the absolute unified reset fields.
pub fn retry_after(headers: &HeaderMap, now_ms: i64) -> Option<u64> {
    if let Ok(ms) = value(headers, "retry-after-ms").parse::<f64>()
        && ms.is_finite() && ms >= 0.0 && ms < u64::MAX as f64
    {
        return Some(ms.ceil() as u64);
    }
    let raw = value(headers, "retry-after");
    if let Ok(seconds) = raw.parse::<f64>() {
        let ms = seconds * 1000.0;
        return (ms.is_finite() && ms >= 0.0 && ms < u64::MAX as f64).then_some(ms.ceil() as u64);
    }
    timestamp(raw).map(|reset| reset.saturating_sub(now_ms).max(0) as u64)
}
/// Explicit shared rejection takes precedence over a model rejection. Funding
/// limits do not close healthy included allowance for other models. Without
/// shared-health evidence, a funding rejection remains credential-scoped.
pub fn rejection(headers: &HeaderMap) -> Option<(QuotaScope, Option<i64>)> {
    let shared = status(headers, "5h", "rejected") || status(headers, "7d", "rejected");
    let model = status(headers, "7d_oi", "rejected");
    let claim = value(headers, "anthropic-ratelimit-unified-representative-claim");
    let overage = status(headers, "overage", "rejected")
        || !value(headers, "anthropic-ratelimit-unified-overage-disabled-reason").is_empty()
        || claim.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|part| part.eq_ignore_ascii_case("overage"));
    let aggregate = value(headers, "anthropic-ratelimit-unified-status").eq_ignore_ascii_case("rejected");
    if !shared && !model && !overage && !aggregate {
        return None;
    }
    let shared_allowed = ["5h", "7d"].into_iter()
        .all(|window| status(headers, window, "allowed") || status(headers, window, "allowed_warning"));
    let model_only = model && !shared && (!overage || shared_allowed);
    let scope = if model_only { QuotaScope::Model } else { QuotaScope::Credential };
    let mut reset = None;
    for window in WINDOWS {
        // A credential cooldown must not inherit an unrelated model's later
        // reset, nor may a model cooldown inherit the aggregate/shared reset.
        let relevant = match window {
            "5h" | "7d" => shared,
            "7d_oi" => model_only,
            "overage" => overage && !model_only,
            _ => false,
        };
        if relevant && status(headers, window, "rejected") {
            reset = reset.max(timestamp(window_value(headers, window, "reset")));
        }
    }
    if overage && !model_only {
        reset = reset.max(timestamp(window_value(headers, "overage", "reset")));
    }
    if !model_only && (aggregate || shared) {
        reset = reset.max(timestamp(value(headers, "anthropic-ratelimit-unified-reset")));
    }
    Some((scope, reset))
}
/// The official client reports a usage-limit rejection as its binding bucket
/// (`rateLimitType`, the representative claim) and `resetsAt`, with no
/// per-window statuses. A model bucket closes only that model: shared windows
/// keep gating other models through their own readings, and extra usage being
/// off or spent does not widen a model bucket to the whole account. Returns
/// the model bucket's reset when the rejection names one.
pub(crate) fn native_model_rejection(unified: &UnifiedRateLimit) -> Option<Option<i64>> {
    let rejected = unified.status.as_deref().is_some_and(|status| status.eq_ignore_ascii_case("rejected"));
    let model = unified.representative_claim.as_deref().is_some_and(|claim| {
        ["seven_day_overage_included", "seven_day_opus", "seven_day_sonnet"].iter().any(|bucket| claim.eq_ignore_ascii_case(bucket))
    });
    (rejected && model).then_some(unified.resets_ms)
}
/// Missing, malformed and non-finite utilization stays unknown, never zero.
/// Observations come only from an actual API response, never a usage request.
pub fn observe(headers: &HeaderMap, now_ms: i64) -> Option<QuotaObservation> {
    let mut windows = Vec::new();
    for window in WINDOWS {
        let used_bp = utilization(window_value(headers, window, "utilization"))
            .and_then(|n| used_basis_points(n * 100.0));
        let resets_ms = timestamp(window_value(headers, window, "reset"));
        if used_bp.is_some()
            || resets_ms.is_some()
            || (window != "overage" && !window_value(headers, window, "status").is_empty())
        {
            windows.push(QuotaWindow {
                window: window.into(),
                used_bp,
                resets_ms,
                limit_window_seconds: match window { "5h" => Some(18_000), "7d" | "7d_oi" => Some(604_800), _ => None },
            });
        }
    }
    let unified = unified(headers);
    if windows.is_empty() && unified.is_none() {
        return None;
    }
    Some(QuotaObservation {
        windows,
        credits: Vec::new(),
        retry_after_ms: retry_after(headers, now_ms),
        observed_ms: now_ms,
        source: QuotaSource::Passive,
        unified,
    })
}

fn reported_text(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = value(headers, name);
    (!raw.is_empty() && raw.len() <= 128 && !raw.chars().any(char::is_control)).then(|| raw.to_owned())
}

/// Finite nonnegative utilization values from provider headers.
fn fraction(raw: &str) -> Option<f64> {
    raw.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0)
}

/// Unified response-header state, when supplied by the upstream.
pub fn unified(headers: &HeaderMap) -> Option<UnifiedRateLimit> {
    const P: &str = "anthropic-ratelimit-unified-";
    let header = |field: &str| value(headers, &format!("{P}{field}"));
    let text = |field: &str| reported_text(headers, &format!("{P}{field}"));
    let state = UnifiedRateLimit {
        status: text("status"),
        resets_ms: timestamp(header("reset")),
        fallback_available: header("fallback") == "available",
        representative_claim: text("representative-claim"),
        overage_status: text("overage-status"),
        overage_resets_ms: timestamp(header("overage-reset")),
        overage_disabled_reason: text("overage-disabled-reason"),
        overage_scope: text("overage-scope")
            .filter(|scope| matches!(scope.as_str(), "service" | "channel" | "group_pool" | "organization")),
        overage_in_use: header("overage-in-use") == "true",
        upgrade_paths: header("upgrade-paths").split(',').map(str::trim)
            .filter(|path| !path.is_empty() && path.len() <= 128 && !path.chars().any(char::is_control))
            .take(16).map(str::to_owned).collect(),
        overage_period_monthly_utilization: fraction(header("overage-period-monthly-utilization")),
        overage_period_channel_utilization: fraction(header("overage-period-channel-utilization")),
        grace_5h_utilization: fraction(header("grace-5h-utilization")),
        grace_7d_utilization: fraction(header("grace-7d-utilization")),
        windows: WINDOWS.into_iter()
            .filter_map(|window| fraction(window_value(headers, window, "surpassed-threshold"))
                .map(|surpassed_threshold| UnifiedWindow { window: window.into(), surpassed_threshold }))
            .collect(),
    };
    (state != UnifiedRateLimit::default()).then_some(state)
}
