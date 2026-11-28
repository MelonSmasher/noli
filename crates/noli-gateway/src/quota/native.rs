//! Pure normalization of official Claude SDK usage and Codex app-server snapshots.
//! No provider transport or credential handling belongs in this module.
use super::{CreditBalance, QuotaObservation, QuotaSource, QuotaWindow, RecoveryEvidence,
    UnifiedRateLimit, UnifiedWindow, probe::ProbeSnapshot};
use crate::provider::ProviderFamily;
use serde_json::Value;

const MAX_WINDOWS: usize = 64;
const MAX_CREDITS: usize = 32;

/// Retain independent rolling buckets within one attempt; a later value only
/// replaces the same identity. Empty/native-null metadata is not a withdrawal.
pub(crate) fn accumulate(target: &mut QuotaObservation, update: QuotaObservation) {
    for window in update.windows {
        if let Some(previous) = target.windows.iter_mut().find(|previous| previous.window == window.window) {
            *previous = window;
        } else if target.windows.len() < MAX_WINDOWS {
            target.windows.push(window);
        }
    }
    for credit in update.credits {
        if let Some(previous) = target.credits.iter_mut().find(|previous| previous.label == credit.label && previous.unit == credit.unit) {
            *previous = credit;
        } else if target.credits.len() < MAX_CREDITS {
            target.credits.push(credit);
        }
    }
    if update.retry_after_ms.is_some() { target.retry_after_ms = update.retry_after_ms; }
    if update.unified.is_some() { target.unified = update.unified; }
    target.observed_ms = target.observed_ms.max(update.observed_ms);
}

/// Unknown fields and unavailable native values never become zero usage or capacity.
/// Codex rolling notifications are passive: nullable metadata is not a withdrawal.
pub fn parse(family: ProviderFamily, value: &Value, at_ms: i64) -> Option<ProbeSnapshot> {
    if at_ms < 0 { return None; }
    match family {
        ProviderFamily::Anthropic => claude(value, at_ms),
        ProviderFamily::OpenAi => codex(value, at_ms),
        _ => None,
    }
}
fn snapshot(at_ms: i64, source: QuotaSource) -> ProbeSnapshot {
    ProbeSnapshot { observation: QuotaObservation { windows: Vec::new(), credits: Vec::new(),
        retry_after_ms: None, observed_ms: at_ms, source, unified: None },
        plan: None, absent_windows: Vec::new(), model_windows_complete: false, recovery: None }
}
fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
}
fn number(value: &Value) -> Option<f64> {
    let n = value.as_f64().or_else(|| value.as_str()?.parse().ok())?;
    (n.is_finite() && n >= 0.0).then_some(n)
}
fn basis_points(value: f64, scale: f64) -> Option<u32> {
    let bp = (value * scale).round();
    (bp.is_finite() && (0.0..=u32::MAX as f64).contains(&bp)).then_some(bp as u32)
}
fn percent(value: &Value) -> Option<u32> { basis_points(value.as_f64()?, 100.0) }
fn seconds(value: &Value) -> Option<i64> {
    value.as_i64().filter(|n| *n >= 0)?.checked_mul(1000)
}
fn iso(value: &Value) -> Option<i64> {
    let at = chrono::DateTime::parse_from_rfc3339(value.as_str()?).ok()?.timestamp_millis();
    (at >= 0).then_some(at)
}
fn push(result: &mut ProbeSnapshot, window: QuotaWindow) {
    if window.window.len() <= 128 && result.observation.windows.len() < MAX_WINDOWS
        && !result.observation.windows.iter().any(|w| w.window == window.window) {
        result.observation.windows.push(window);
    }
}
fn claude_key(name: &str) -> Option<&str> {
    match name {
        "five_hour" => Some("5h"), "seven_day" => Some("7d"),
        "seven_day_opus" => Some("7d_opus"), "seven_day_sonnet" => Some("7d_sonnet"),
        "seven_day_oauth_apps" => Some("7d_oauth_apps"),
        "seven_day_overage_included" => Some("7d_oi"), "overage" => Some("overage"),
        _ => None,
    }
}
// SDK getUsage windows require both nullable fields. Malformed or partial rows
// cannot replace an older, valid bucket; only a null window proves withdrawal.
fn claude_usage_window(row: &Value) -> Option<(Option<u32>, Option<i64>)> {
    let row = row.as_object()?;
    let utilization = row.get("utilization")?;
    let resets_at = row.get("resets_at")?;
    let used_bp = if utilization.is_null() { None } else { Some(percent(utilization)?) };
    let resets_ms = if resets_at.is_null() { None } else { Some(iso(resets_at)?) };
    Some((used_bp, resets_ms))
}
fn claude(value: &Value, at_ms: i64) -> Option<ProbeSnapshot> {
    // SDKControlGetUsageResponse. Do not parse the local session cost/behavior scan
    // as subscription quota, nor the underlying HTTP endpoint's different schema.
    if value.get("rate_limits_available").and_then(Value::as_bool) == Some(true) {
        let rates = value.get("rate_limits")?.as_object()?;
        let mut result = snapshot(at_ms, QuotaSource::Probe);
        result.plan = value.get("subscription_type").and_then(text).map(str::to_owned);
        for name in ["five_hour", "seven_day", "seven_day_oauth_apps", "seven_day_opus", "seven_day_sonnet"] {
            let Some(row) = rates.get(name) else { continue; };
            let key = claude_key(name)?;
            if row.is_null() { result.absent_windows.push(key.into()); continue; }
            let Some((used_bp, resets_ms)) = claude_usage_window(row) else { continue; };
            push(&mut result, QuotaWindow { window: key.into(), used_bp,
                resets_ms, limit_window_seconds: None });
        }
        if let Some(rows) = rates.get("model_scoped").and_then(Value::as_array) {
            result.model_windows_complete = rows.is_empty();
            for row in rows.iter().take(MAX_WINDOWS) {
                let Some(label) = row.get("display_name").and_then(text).filter(|s| s.len() <= 100) else { continue; };
                let Some((used_bp, resets_ms)) = claude_usage_window(row) else { continue; };
                push(&mut result, QuotaWindow { window: format!("weekly_scoped {label}"),
                    used_bp, resets_ms, limit_window_seconds: None });
            }
        }
        if let Some(extra) = rates.get("extra_usage").filter(|v| v.is_object()) {
            result.observation.credits.push(CreditBalance { label: "Extra usage".into(), balance: None,
                used: number(&extra["used_credits"]), limit: number(&extra["monthly_limit"]),
                unit: extra.get("currency").and_then(text).filter(|s| s.len() <= 64).unwrap_or("credits").into(),
                unlimited: None, enabled: extra["is_enabled"].as_bool() });
            if extra.get("utilization").is_some_and(|v| !v.is_null()) {
                push(&mut result, QuotaWindow { window: "overage".into(), used_bp: percent(&extra["utilization"]),
                    resets_ms: None, limit_window_seconds: None });
            }
        }
        return Some(result);
    }
    if value.get("rate_limits_available").and_then(Value::as_bool) == Some(false)
        && let Some(plan) = value.get("subscription_type").and_then(text) {
        let mut result = snapshot(at_ms, QuotaSource::Probe);
        result.plan = Some(plan.into());
        return Some(result);
    }
    // SDKRateLimitInfo: utilization is a fraction, resetsAt is Unix seconds.
    // Status is independent admission authority, not derived from utilization:
    // extra usage may admit requests even when the included bucket is spent.
    let status = value.get("status").and_then(text).filter(|s| matches!(*s, "allowed" | "allowed_warning" | "rejected"))?;
    let mut result = snapshot(at_ms, QuotaSource::Passive);
    let key = value.get("rateLimitType").and_then(Value::as_str).and_then(claude_key);
    if let Some(key) = key {
        push(&mut result, QuotaWindow { window: key.into(), used_bp: number(&value["utilization"]).and_then(|n| basis_points(n, 10_000.0)),
            resets_ms: seconds(&value["resetsAt"]), limit_window_seconds: None });
    }
    let windows = key.filter(|key| matches!(*key, "5h" | "7d" | "7d_oi" | "overage")).zip(number(&value["surpassedThreshold"]))
        .map(|(key, surpassed_threshold)| vec![UnifiedWindow { window: key.into(), surpassed_threshold }]).unwrap_or_default();
    result.observation.unified = Some(UnifiedRateLimit {
        status: Some(status.into()), resets_ms: seconds(&value["resetsAt"]),
        representative_claim: value.get("rateLimitType").and_then(text).map(str::to_owned),
        overage_status: value.get("overageStatus").and_then(text).map(str::to_owned),
        overage_resets_ms: seconds(&value["overageResetsAt"]),
        overage_disabled_reason: value.get("overageDisabledReason").and_then(text).map(str::to_owned),
        overage_scope: value.get("limitScope").and_then(text).map(str::to_owned),
        overage_in_use: value["overageInUse"].as_bool().or_else(|| value["isUsingOverage"].as_bool()).unwrap_or(false),
        windows, ..Default::default()
    });
    Some(result)
}
fn codex(value: &Value, at_ms: i64) -> Option<ProbeSnapshot> {
    let root = value.as_object()?;
    let rates = root.get("rateLimits")?.as_object()?;
    // Only a read response carries full-snapshot metadata. A rolling notification
    // explicitly documents null fields as unavailable, not account-wide absence.
    let full = root.contains_key("rateLimitsByLimitId") || root.contains_key("ordinaryUsageAllowed") || root.contains_key("accountId");
    let mut result = snapshot(at_ms, if full { QuotaSource::Probe } else { QuotaSource::Passive });
    let default_id = rates.get("limitId").and_then(text);
    codex_bucket(&mut result, rates, None, full);
    if let Some(buckets) = root.get("rateLimitsByLimitId").and_then(Value::as_object) {
        for (id, row) in buckets.iter().take(MAX_WINDOWS) {
            // The single view duplicates one entry of the multi-bucket view.
            if default_id == Some(id.as_str()) || row.as_object() == Some(rates) { continue; }
            if id.trim().is_empty() || id.len() > 100 || id.chars().any(char::is_control) { continue; }
            if let Some(row) = row.as_object() {
                codex_bucket(&mut result, row, Some(id), full);
            }
        }
    }
    let buckets_valid = root.get("rateLimitsByLimitId").is_none_or(|v| v.is_null()
        || v.as_object().is_some_and(|rows| rows.len() <= MAX_WINDOWS && rows.values().all(Value::is_object)));
    let allowed = buckets_valid.then(|| root.get("ordinaryUsageAllowed").and_then(Value::as_bool)).flatten();
    let credit = rates.get("credits");
    let available = if rates.get("spendControlReached").and_then(Value::as_bool) == Some(true) {
        Some(false)
    } else { credit.and_then(|v| {
        if v["unlimited"].as_bool() == Some(true) { return Some(true); }
        match (v["hasCredits"].as_bool(), number(&v["balance"])) {
            (Some(false), _) | (Some(true), Some(0.0)) => Some(false),
            (Some(true), _) => Some(true),
            _ => None,
        }
    }) };
    if full && (allowed.is_some() || available.is_some()) {
        result.recovery = Some(RecoveryEvidence { allowed, limit_reached: allowed.map(|b| !b), credits_available: available });
    }
    Some(result)
}
fn bucket_key(row: &serde_json::Map<String, Value>, id: Option<&str>, window: &str) -> String {
    let identity = id.or_else(|| row.get("limitId").and_then(text)).unwrap_or("default");
    if let Some(model) = row.get("normalModelSlug").and_then(text)
        && !model.contains(['/', ':']) && !identity.contains(['/', ':'])
        && model.len() + identity.len() + window.len() + 14 <= 128 {
        return format!("model:{model}/limit:{identity}/{window}");
    }
    // Opaque IDs remain shared; reserved separators cannot forge a model scope.
    match id.or_else(|| row.get("limitId").and_then(text).filter(|id| *id != "codex")) {
        Some(id) if id.contains(['/', ':']) => format!("{}/{window}", url::form_urlencoded::byte_serialize(id.as_bytes()).collect::<String>()),
        Some(id) => format!("{id}/{window}"),
        None => window.into(),
    }
}

fn codex_bucket(result: &mut ProbeSnapshot, row: &serde_json::Map<String, Value>, id: Option<&str>, full: bool) {
    if result.plan.is_none() { result.plan = row.get("planType").and_then(text).map(str::to_owned); }
    for name in ["primary", "secondary"] {
        let key = bucket_key(row, id, name);
        if key.len() > 128 { continue; }
        let Some(window) = row.get(name) else { continue; };
        if window.is_null() {
            if full { result.absent_windows.push(key); }
            continue;
        }
        if !window.is_object() { continue; }
        let duration = window["windowDurationMins"].as_u64().filter(|n| *n > 0)
            .and_then(|n| n.checked_mul(60)).filter(|n| *n <= i64::MAX as u64);
        push(result, QuotaWindow { window: key, used_bp: percent(&window["usedPercent"]),
            resets_ms: seconds(&window["resetsAt"]), limit_window_seconds: duration });
    }
    if let Some(credits) = row.get("credits").filter(|v| v.is_object()) {
        if result.observation.credits.len() < MAX_CREDITS {
            result.observation.credits.push(CreditBalance { label: id.map_or_else(|| "Credits".into(), |id| format!("{id} credits")),
                balance: number(&credits["balance"]), used: None, limit: None, unit: "credits".into(),
                unlimited: credits["unlimited"].as_bool(), enabled: credits["hasCredits"].as_bool() });
        }
    }
    if let Some(limit) = row.get("individualLimit").filter(|v| v.is_object()) {
        if result.observation.credits.len() < MAX_CREDITS {
            result.observation.credits.push(CreditBalance { label: id.map_or_else(|| "Spend control".into(), |id| format!("{id} spend control")),
                balance: None, used: number(&limit["used"]), limit: number(&limit["limit"]),
                unit: "provider units".into(), unlimited: None, enabled: None });
        }
        push(result, QuotaWindow { window: bucket_key(row, id, "spend-control"),
            used_bp: number(&limit["remainingPercent"]).filter(|n| *n <= 100.0).and_then(|n| basis_points(100.0 - n, 100.0)),
            resets_ms: seconds(&limit["resetsAt"]), limit_window_seconds: None });
    }
}
