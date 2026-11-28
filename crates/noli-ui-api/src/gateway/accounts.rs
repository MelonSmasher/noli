//! Human-facing account identity, readiness and quota information.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Anthropic,
    OpenAi,
    Gemini,
    Xai,
    Kimi,
    Meta,
    Devin,
    #[serde(rename = "opencode")]
    OpenCode,
    #[serde(rename = "opencode_go")]
    OpenCodeGo,
    Cursor,
    OpenAiCompatible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    Subscription,
    ApiKey,
    ServiceAccount,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SyncChoice {
    Fleet,
    ThisMachine,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AccountSync {
    Everywhere,
    ThisMachineOnly,
    FromMachine { name: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AccountStatus {
    Ready,
    Busy,
    CoolingDown { until_ms: i64 },
    LimitReached { resets_ms: Option<i64> },
    NeedsSignIn { message: String },
    Disabled,
    Problem { message: String },
}

/// Why a reported quota window is not currently valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuotaStaleReason {
    ObservationOld,
    ObservationFuture,
    ResetElapsed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct QuotaWindowView {
    pub label: String,
    /// None means unavailable, not zero usage.
    pub used_percent: Option<f32>,
    pub resets_ms: Option<i64>,
    pub observed_ms: i64,
    pub stale: bool,
    /// Absent on older servers and on currently valid observations.
    #[serde(default)]
    pub stale_reason: Option<QuotaStaleReason>,
    /// Predicted exhaustion (Unix ms) strictly before the provider reset;
    /// fresh full windows report now. Unknown history never supplies an ETA.
    #[serde(default)]
    pub depletion_ms: Option<i64>,
    /// Percent/hour measured over recent same-reset observations. Zero is an
    /// observed flat interval; absence means no trustworthy rate is available.
    #[serde(default)]
    pub burn_rate_percent_per_hour: Option<f64>,
}

/// Provider-reported subscription credits or extra usage, in native units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CreditBalanceView {
    pub label: String,
    /// Unknown is `None`, including providers that do not report a balance.
    pub balance: Option<f64>,
    pub used: Option<f64>,
    pub limit: Option<f64>,
    pub unit: String,
    pub unlimited: Option<bool>,
    pub enabled: Option<bool>,
    pub observed_ms: i64,
    pub stale: bool,
}

/// Claude's header-reported unified rate-limit state
/// (`anthropic-ratelimit-unified-*`), the only Claude quota source. Absent
/// fields were not reported; nothing here is inferred or polled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RateLimitView {
    /// `allowed`, `allowed_warning` or `rejected`, as reported.
    pub status: Option<String>,
    pub resets_ms: Option<i64>,
    pub fallback_available: bool,
    /// The binding limit, for example `five_hour` or `seven_day`.
    pub representative_claim: Option<String>,
    pub overage_status: Option<String>,
    pub overage_resets_ms: Option<i64>,
    pub overage_disabled_reason: Option<String>,
    pub overage_scope: Option<String>,
    pub overage_in_use: bool,
    #[serde(default)]
    pub upgrade_paths: Vec<String>,
    pub overage_period_monthly_percent: Option<f64>,
    pub overage_period_channel_percent: Option<f64>,
    pub grace_5h_percent: Option<f64>,
    pub grace_7d_percent: Option<f64>,
    /// Windows whose warning threshold the provider reports as surpassed.
    #[serde(default)]
    pub thresholds: Vec<RateLimitThresholdView>,
    pub observed_ms: i64,
    pub stale: bool,
    #[serde(default)]
    pub stale_reason: Option<QuotaStaleReason>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RateLimitThresholdView {
    /// The quota window label (`5h`, `7d`, `7d_oi`, `overage`).
    pub window: String,
    pub surpassed_percent: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AccountView {
    pub id: String,
    pub provider: ProviderKind,
    pub provider_label: String,
    pub label: String,
    pub kind: AccountKind,
    pub plan: Option<String>,
    pub status: AccountStatus,
    pub quota: Vec<QuotaWindowView>,
    /// Empty means unsupported or not reported, never a zero balance.
    #[serde(default)]
    pub credits: Vec<CreditBalanceView>,
    /// Claude only: the latest header-reported unified rate-limit state.
    #[serde(default)]
    pub rate_limit: Option<RateLimitView>,
    pub synced: AccountSync,
    pub enabled: bool,
    pub order: u32,
    pub weight: u32,
    pub models: u32,
}

#[cfg(test)]
mod tests {
    use super::{AccountView, CreditBalanceView, QuotaWindowView};
    use serde_json::json;

    #[test]
    fn legacy_account_without_credit_field_remains_unreported() {
        let account: AccountView = serde_json::from_value(json!({
            "id": "fixture", "provider": "open_ai", "provider_label": "OpenAI",
            "label": "Fixture", "kind": "subscription", "plan": null,
            "status": {"status": "ready"}, "quota": [],
            "synced": {"kind": "this_machine_only"}, "enabled": true,
            "order": 0, "weight": 1, "models": 0
        })).unwrap();
        assert!(account.credits.is_empty());
        assert_eq!(serde_json::to_value(account).unwrap()["credits"], json!([]));
    }

    #[test]
    fn credit_boundary_preserves_zero_unknown_unit_flags_and_freshness() {
        let observed = CreditBalanceView {
            label: "Extra usage".into(),
            balance: None,
            used: Some(0.0),
            limit: None,
            unit: "USD cents".into(),
            unlimited: None,
            enabled: Some(false),
            observed_ms: 123,
            stale: true,
        };
        let value = serde_json::to_value(&observed).unwrap();
        assert_eq!(value["balance"], json!(null));
        assert_eq!(value["used"], json!(0.0));
        assert_eq!(value["limit"], json!(null));
        assert_eq!(value["unit"], json!("USD cents"));
        assert_eq!(value["unlimited"], json!(null));
        assert_eq!(value["enabled"], json!(false));
        assert_eq!(value["observed_ms"], json!(123));
        assert_eq!(value["stale"], json!(true));
        assert_eq!(serde_json::from_value::<CreditBalanceView>(value).unwrap(), observed);
    }

    #[test]
    fn quota_forecast_boundary_is_additive_and_keeps_unknown_distinct_from_flat() {
        let mut legacy: QuotaWindowView = serde_json::from_value(json!({
            "label": "Weekly", "used_percent": 70.0, "resets_ms": 10000,
            "observed_ms": 100, "stale": false
        })).unwrap();
        assert_eq!(legacy.depletion_ms, None);
        assert_eq!(legacy.burn_rate_percent_per_hour, None);
        assert_eq!(legacy.stale_reason, None);
        legacy.burn_rate_percent_per_hour = Some(0.0);
        let flat = serde_json::to_value(&legacy).unwrap();
        assert_eq!(flat["depletion_ms"], json!(null));
        assert_eq!(flat["burn_rate_percent_per_hour"], json!(0.0));
        legacy.depletion_ms = Some(5000);
        legacy.burn_rate_percent_per_hour = Some(7.5);
        assert_eq!(serde_json::from_value::<QuotaWindowView>(serde_json::to_value(&legacy).unwrap()).unwrap(), legacy);
        for (reason, wire) in [
            (super::QuotaStaleReason::ObservationOld, "observation_old"),
            (super::QuotaStaleReason::ObservationFuture, "observation_future"),
            (super::QuotaStaleReason::ResetElapsed, "reset_elapsed"),
        ] {
            legacy.stale = true;
            legacy.stale_reason = Some(reason);
            let value = serde_json::to_value(&legacy).unwrap();
            assert_eq!(value["stale_reason"], json!(wire));
            assert_eq!(serde_json::from_value::<QuotaWindowView>(value).unwrap(), legacy);
        }
    }
}
