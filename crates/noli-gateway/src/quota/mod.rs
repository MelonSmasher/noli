//! Quota observations shared by adapters, the router and accounting.
//!
//! Passive capture and active probes (`quota/{passive,probe}.rs`) are owned
//! by #92; provider header parsers live in `provider/<family>/quota.rs`.

use serde::{Deserialize, Serialize};

pub mod passive;
pub mod native;
pub mod probe;
mod reader;
mod scope;
pub use scope::applies_to_model;
pub(crate) use scope::{model_specific, window_key};
pub use reader::{FRESH_MS, ObservedCredit, ObservedUnified, ObservedWindow, QuotaReader};
pub(crate) use reader::{QuotaCache, load_cache, recovery_failure_fence};

/// This machine's newest header-derived Claude observation per fleet account,
/// waiting for the server's coalescing fleet sender. Never holds more than one
/// observation per account; peers' shared observations never enter it.
#[derive(Default)]
pub struct PassiveOutbox {
    pending: parking_lot::Mutex<std::collections::BTreeMap<crate::ids::AccountId, QuotaObservation>>,
    changed: tokio::sync::Notify,
}
impl std::fmt::Debug for PassiveOutbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PassiveOutbox").field("pending", &self.pending.lock().len()).finish()
    }
}
impl PassiveOutbox {
    /// Keeps `observation` only if it is newer than the queued one.
    pub(crate) fn offer(&self, account: &crate::ids::AccountId, observation: &QuotaObservation) {
        let mut pending = self.pending.lock();
        if pending.get(account).is_some_and(|queued| queued.observed_ms >= observation.observed_ms) { return; }
        pending.insert(account.clone(), observation.clone());
        drop(pending);
        self.changed.notify_one();
    }
    /// Drains every queued observation.
    pub fn take(&self) -> std::collections::BTreeMap<crate::ids::AccountId, QuotaObservation> {
        std::mem::take(&mut *self.pending.lock())
    }
    /// Resolves after the next offer (or immediately if one is unobserved).
    pub async fn changed(&self) {
        self.changed.notified().await;
    }
}

/// Why a quota observation cannot currently guide routing or forecasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaStaleReason {
    ObservationOld,
    ObservationFuture,
    ResetElapsed,
}

/// How an observation was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaSource {
    /// Read from ordinary response headers.
    Passive,
    /// Fetched from a documented usage endpoint.
    Probe,
}

/// One usage window (for example Anthropic's 5-hour or weekly window).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaWindow {
    /// Stable window key (`5h`, `7d`, `primary`, …).
    pub window: String,
    /// Used share in basis points (10000 = 100%; may exceed the allowance).
    /// `None` when not reported, never guessed as zero.
    pub used_bp: Option<u32>,
    /// When the window resets (Unix ms).
    pub resets_ms: Option<i64>,
    /// Provider-reported duration, not inferred from primary/secondary ordering.
    #[serde(default)]
    pub limit_window_seconds: Option<u64>,
}

/// Provider-reported credit or extra-usage amounts, never inferred from token cost.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreditBalance {
    /// Human-facing bucket name supplied by the provider adapter.
    pub label: String,
    /// Remaining amount only when explicitly reported; `None` is unknown.
    pub balance: Option<f64>,
    /// Provider-reported consumption, in the same native unit as the limit.
    pub used: Option<f64>,
    /// Provider-reported cap; absence does not imply an unlimited allowance.
    pub limit: Option<f64>,
    /// Native unit, for example `credits` or `USD cents`.
    pub unit: String,
    pub unlimited: Option<bool>,
    pub enabled: Option<bool>,
}

/// Quota state observed for one account at one moment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaObservation {
    /// Observed windows.
    pub windows: Vec<QuotaWindow>,
    /// Credit snapshot. Empty probes report unavailable; empty passive capture
    /// cannot clear an earlier active observation.
    #[serde(default)]
    pub credits: Vec<CreditBalance>,
    /// Provider-requested wait before the next request (`Retry-After`).
    pub retry_after_ms: Option<u64>,
    /// Observation time (Unix ms).
    pub observed_ms: i64,
    /// How it was obtained.
    pub source: QuotaSource,
    /// Claude's header-reported unified rate-limit state, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unified: Option<UnifiedRateLimit>,
}

/// Claude Code 2.1.309's `anthropic-ratelimit-unified-*` response state
/// (`ve`/`Xt`, chunk-p7n4x2y3@29632/@31934; grace headers @7421). Bounded
/// provider strings are kept as reported; absent or non-finite numbers stay
/// `None`, never zero. Times are Unix ms; utilizations are provider fractions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnifiedRateLimit {
    /// `-status` (`allowed`, `allowed_warning`, `rejected`).
    pub status: Option<String>,
    /// `-reset`.
    pub resets_ms: Option<i64>,
    /// `-fallback: available`.
    #[serde(default)]
    pub fallback_available: bool,
    /// `-representative-claim` (the binding window, e.g. `five_hour`).
    pub representative_claim: Option<String>,
    pub overage_status: Option<String>,
    pub overage_resets_ms: Option<i64>,
    pub overage_disabled_reason: Option<String>,
    /// `-overage-scope`: `service`, `channel`, `group_pool` or `organization`.
    pub overage_scope: Option<String>,
    /// `-overage-in-use: true`.
    #[serde(default)]
    pub overage_in_use: bool,
    /// `-upgrade-paths`, comma separated.
    #[serde(default)]
    pub upgrade_paths: Vec<String>,
    pub overage_period_monthly_utilization: Option<f64>,
    pub overage_period_channel_utilization: Option<f64>,
    pub grace_5h_utilization: Option<f64>,
    pub grace_7d_utilization: Option<f64>,
    /// Per-window `-surpassed-threshold` readings (utilization and reset are
    /// the ordinary [`QuotaWindow`]s of the same observation).
    #[serde(default)]
    pub windows: Vec<UnifiedWindow>,
}

/// One native window key (`5h`, `7d`, `7d_oi`, `overage`) threshold reading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnifiedWindow {
    pub window: String,
    pub surpassed_threshold: f64,
}

impl UnifiedRateLimit {
    /// Rejects oversized or non-finite stored/received state.
    pub(crate) fn valid(&self) -> bool {
        let text = |value: &Option<String>| value.as_ref().is_none_or(|text| text.len() <= 128 && !text.chars().any(char::is_control));
        let number = |value: Option<f64>| value.is_none_or(|n| n.is_finite() && n >= 0.0);
        text(&self.status) && text(&self.representative_claim) && text(&self.overage_status)
            && text(&self.overage_disabled_reason) && text(&self.overage_scope)
            && self.upgrade_paths.len() <= 16
            && self.upgrade_paths.iter().all(|path| !path.is_empty() && path.len() <= 128 && !path.chars().any(char::is_control))
            && [self.overage_period_monthly_utilization, self.overage_period_channel_utilization,
                self.grace_5h_utilization, self.grace_7d_utilization].into_iter().all(number)
            && self.resets_ms.is_none_or(|at| at >= 0) && self.overage_resets_ms.is_none_or(|at| at >= 0)
            && self.windows.len() <= 4
            && self.windows.iter().all(|window| matches!(window.window.as_str(), "5h" | "7d" | "7d_oi" | "overage")
                && number(Some(window.surpassed_threshold)))
    }
}

/// Authoritative Codex account-usage flags, not inferred from primary usage.
/// Included allowance and paid credits are deliberately independent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryEvidence {
    pub allowed: Option<bool>,
    pub limit_reached: Option<bool>,
    pub credits_available: Option<bool>,
}
impl RecoveryEvidence {
    pub(crate) fn included_available(self) -> bool {
        self.allowed == Some(true) && self.limit_reached == Some(false)
    }
}

/// Funding authority actually identified by a rejection, never inferred from a
/// primary-window snapshot. Unknown includes every legacy ambiguous rejection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaFunding {
    #[default]
    Unknown,
    PaidCredits,
}

/// Durable retirement watermarks. These are proof of an already committed
/// retirement, not a current allowance or permission to ignore a later failure.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecoveryRetirements {
    pub all_before_ms: i64,
    pub paid_before_ms: i64,
}
