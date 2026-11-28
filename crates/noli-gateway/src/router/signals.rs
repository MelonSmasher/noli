//! Accounting read seams. Unknown data remains unknown; it is never a free price or quota reset.
use crate::{ids::AccountId, provider::ProviderFamily, quota::QuotaObservation, store::StoreError};

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaSignal {
    pub window: String,
    pub remaining: Option<f64>,
    pub resets_ms: Option<i64>,
    pub observed_ms: i64,
    pub stale: bool,
}

/// Claude's latest unified rate-limit status as routing needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnifiedSignal {
    /// `-status` is `allowed` or `allowed_warning`.
    pub allowed: bool,
    pub observed_ms: i64,
    pub stale: bool,
}

pub trait QuotaSource: Send + Sync {
    fn windows(&self, account: &AccountId, now_ms: i64) -> Result<Vec<QuotaSignal>, StoreError>;
    /// Latest unified status from any fleet machine; `None` when unreported.
    fn unified(&self, _account: &AccountId, _now_ms: i64) -> Option<UnifiedSignal> {
        None
    }
    /// Only committed retirement proof; this must never infer from windows.
    fn recovery_retirements(&self, _account: &AccountId) -> crate::quota::RecoveryRetirements {
        Default::default()
    }
    fn observe(
        &self,
        account: &AccountId,
        observation: crate::quota::QuotaObservation,
    ) -> Result<(), StoreError>;
}

pub trait PriceSource: Send + Sync {
    /// Comparable USD per million input+output tokens (equal-token request proxy).
    /// A missing input or output component must return None, not zero.
    fn price(
        &self,
        family: ProviderFamily,
        model: &str,
        now_ms: i64,
    ) -> Result<Option<f64>, StoreError>;
}

/// Provider observations can drive pacing before an active quota probe has run.
pub(super) fn passive(observation: &QuotaObservation, now_ms: i64) -> Vec<QuotaSignal> {
    observation
        .windows
        .iter()
        .map(|window| QuotaSignal {
            window: window.window.clone(),
            remaining: window
                .used_bp
                .map(|used| 1.0 - f64::from(used.min(10_000)) / 10_000.0),
            resets_ms: window.resets_ms,
            observed_ms: observation.observed_ms,
            stale: now_ms.saturating_sub(observation.observed_ms) > 900_000
                || window.resets_ms.is_some_and(|at| at <= now_ms),
        })
        .collect()
}

impl QuotaSource for crate::quota::QuotaReader {
    fn recovery_retirements(&self, account: &AccountId) -> crate::quota::RecoveryRetirements {
        crate::quota::QuotaReader::recovery_retirements(self, account)
    }
    fn windows(&self, account: &AccountId, now_ms: i64) -> Result<Vec<QuotaSignal>, StoreError> {
        Ok(crate::quota::QuotaReader::windows(self, account, now_ms)?
            .into_iter()
            .map(|observed| QuotaSignal {
                window: observed.window.window,
                remaining: observed
                    .window
                    .used_bp
                    .map(|used| 1.0 - f64::from(used.min(10_000)) / 10_000.0),
                resets_ms: observed.window.resets_ms,
                observed_ms: observed.observed_ms,
                stale: observed.stale,
            })
            .collect())
    }
    fn unified(&self, account: &AccountId, now_ms: i64) -> Option<UnifiedSignal> {
        self.unified_signal(account, now_ms).map(|(allowed, observed_ms, stale)| UnifiedSignal { allowed, observed_ms, stale })
    }
    /// Routing records this machine's own response headers; header-derived
    /// Claude readings of fleet accounts are then offered to fleet peers.
    fn observe(
        &self,
        account: &AccountId,
        observation: QuotaObservation,
    ) -> Result<(), StoreError> {
        let shared = self.fleet_shared(account, &observation).then(|| observation.clone());
        crate::quota::QuotaReader::observe(self, account, observation)?;
        if let Some(observation) = shared {
            self.offer_fleet(account, &observation);
        }
        Ok(())
    }
}
impl PriceSource for crate::pricing::card::Pricing {
    fn price(
        &self,
        family: ProviderFamily,
        model: &str,
        now_ms: i64,
    ) -> Result<Option<f64>, StoreError> {
        Ok(self
            .at(&crate::pricing::card::model_ref(family, model), now_ms)?
            .and_then(|version| {
                version
                    .card
                    .rates
                    .input
                    .zip(version.card.rates.output)
                    .map(|(input, output)| input + output)
            }))
    }
}
