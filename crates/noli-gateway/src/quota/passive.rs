//! Parse only quota allowlisted headers; never persist arbitrary upstream headers.
use super::{QuotaObservation, QuotaSource, QuotaWindow};
use http::HeaderMap;
use std::collections::BTreeSet;
fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok().filter(|v| v.len() <= 512)
}
pub(crate) fn basis_points(value: f64, scale: f64) -> Option<u32> {
    let bp = value * scale;
    if !bp.is_finite() || !(0.0..=10_000.0).contains(&bp) {
        None
    } else {
        Some(bp.round() as u32)
    }
}
fn seconds(value: &str) -> Option<i64> {
    let value = value.parse::<f64>().ok()? * 1000.0;
    if value.is_finite() && value >= 0.0 && value < i64::MAX as f64 {
        Some(value.round() as i64)
    } else {
        None
    }
}
pub fn parse(headers: &HeaderMap, observed_ms: i64) -> QuotaObservation {
    let mut windows = vec![];
    let mut prefixes = BTreeSet::new();
    for name in headers.keys() {
        let name = name.as_str();
        if let Some(rest) = name.strip_prefix("anthropic-ratelimit-unified-") {
            if let Some(window) = rest
                .strip_suffix("-utilization")
                .or_else(|| rest.strip_suffix("-reset"))
            {
                prefixes.insert(("anthropic", window.to_owned()));
            }
        } else if let Some(rest) = name.strip_prefix("x-codex-")
            && let Some(window) = rest
                .strip_suffix("-used-percent")
                .or_else(|| rest.strip_suffix("-reset-at"))
                .or_else(|| rest.strip_suffix("-reset-after-seconds"))
        {
            prefixes.insert(("codex", window.to_owned()));
        }
    }
    for (family, window) in prefixes {
        let (used_bp, resets_ms) = if family == "anthropic" {
            let p = format!("anthropic-ratelimit-unified-{window}-");
            (
                header(headers, &format!("{p}utilization"))
                    .and_then(|s| s.parse().ok())
                    .and_then(|v: f64| crate::provider::anthropic::quota::used_basis_points(v * 100.0)),
                header(headers, &format!("{p}reset")).and_then(seconds),
            )
        } else {
            let p = format!("x-codex-{window}-");
            (
                header(headers, &format!("{p}used-percent"))
                    .and_then(|s| s.parse().ok())
                    .and_then(|v| basis_points(v, 100.0)),
                header(headers, &format!("{p}reset-at"))
                    .and_then(seconds)
                    .or_else(|| {
                        header(headers, &format!("{p}reset-after-seconds"))
                            .and_then(seconds)
                            .and_then(|v| observed_ms.checked_add(v))
                    }),
            )
        };
        if window.len() <= 128 {
            windows.push(QuotaWindow {
                limit_window_seconds: match window.as_str() { "5h" => Some(18_000), "7d" => Some(604_800), _ => None },
                window,
                used_bp,
                resets_ms,
            });
        }
    }
    let retry_after_ms = header(headers, "retry-after").and_then(|s| {
        seconds(s).map(|v| v as u64).or_else(|| {
            httpdate::parse_http_date(s)
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| {
                    (d.as_millis().min(i64::MAX as u128) as i64)
                        .saturating_sub(observed_ms)
                        .max(0) as u64
                })
        })
    });
    QuotaObservation {
        windows,
        credits: Vec::new(),
        retry_after_ms,
        observed_ms,
        source: QuotaSource::Passive,
        unified: None,
    }
}
