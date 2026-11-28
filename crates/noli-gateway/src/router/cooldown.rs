//! Provider-scoped cooldowns are durably written, in observation order, before
//! observe returns; the scheduling lock is released while the write commits.
use super::signals::{QuotaSignal, UnifiedSignal};
use crate::{
    canonical::{ErrorClass, QuotaScope},
    ids::AccountId,
    ledger::store::GatewayStore,
    store::StoreError,
};
use rusqlite::{OptionalExtension, params};
use std::sync::Arc;

/// Reports of one window's reset jitter by about a second; a reset within this
/// margin of a rejection's reset still names the window that was spent.
const SAME_RESET_MS: u64 = 60_000;

/// Legacy permission rows lack provenance and cannot bind a replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "scope", content = "generation", rename_all = "snake_case")]
pub enum CooldownBinding {
    Administrative,
    Credential(crate::auth::refresh::CredentialGeneration),
    Legacy,
}
/// Independent causes share account/model identity but never overwrite each
/// other: credential replacement retires permission evidence, not quota/policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CooldownScope { Administrative, Credential }
impl CooldownScope {
    fn as_str(self) -> &'static str {
        match self { Self::Administrative => "administrative", Self::Credential => "credential" }
    }
}
impl CooldownBinding {
    pub fn scope(self) -> CooldownScope {
        match self { Self::Credential(_) => CooldownScope::Credential, Self::Administrative | Self::Legacy => CooldownScope::Administrative }
    }
}
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
enum StoredFailure {
    Bound {
        failure: ErrorClass,
        binding: CooldownBinding,
        #[serde(default)]
        quota: Option<QuotaFailure>,
    },
    Legacy(ErrorClass),
}


/// Rejection receipt time and explicit funding authority. Ordinary and legacy
/// credential-wide failures are ambiguous: the included allowance retires
/// them; never infer their cause from reset times or primary-window percentages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct QuotaFailure {
    pub failed_ms: i64,
    #[serde(default)]
    pub funding: crate::quota::QuotaFunding,
    /// Zero is committed; a nonzero ticket blocks retirement until its exact
    /// save acknowledges. Process-local only, never serialized as evidence.
    #[serde(skip)]
    pub pending_write: u64,
}
#[derive(Debug, Clone)]
pub struct Cooldown {
    pub account: AccountId,
    /// Empty string is the entire credential; otherwise the upstream model.
    pub model: String,
    pub until_ms: i64,
    pub failures: u32,
    pub class: ErrorClass,
    pub binding: CooldownBinding,
    pub quota: Option<QuotaFailure>,
    /// When the failure that last set or extended this cooldown was seen.
    /// Quota failures restore their persisted receipt time; legacy rows without
    /// that evidence use load time as a conservative upper bound.
    pub observed_ms: i64,
}
impl Cooldown {
    /// Whether quota windows observed after this credential's usage-limit
    /// rejection show the spent allowance renewed before its reported reset
    /// (a provider-side reset or plan change). Such a rejection blocks until
    /// that reset, which can be days away; probes keep reporting the account.
    /// Anthropic subscription recovery follows availability, not reset dates:
    /// every fresh applicable window must report positive headroom, and a
    /// scope-relevant reading must be observed strictly after the rejection.
    /// Reset dates still determine expiry and staleness, never recovery proof.
    /// Other providers require a later-reset window. Stale reports never veto:
    /// passive-only windows (`7d_oi`, `overage`) may not refresh while blocked.
    /// A spent window the provider stops reporting can therefore be lifted
    /// wrongly; a newer rejection restores the block. Model-scoped rejections
    /// always require model-specific evidence. Claude windows the newest
    /// reading no longer reports are never passed in ([`crate::quota::QuotaReader::windows`]).
    ///
    /// A fresh unified `-status: allowed` (or `allowed_warning`), from any
    /// fleet machine, observed after this rejection also renews it: the
    /// provider admitted requests again, including extra usage bought while a
    /// weekly window still reads 100%. A later rejection restores the block,
    /// since it carries a newer `observed_ms`.
    pub(super) fn renewed(&self, route: &crate::policy::project_router::RouteModel, windows: &[QuotaSignal], unified: Option<UnifiedSignal>) -> bool {
        // Codex's included allowance and paid credits are independent. Its
        // funding-aware probe must retire the persisted rejection before
        // routing opens; a later window reset cannot bypass that authority.
        if route.family == crate::provider::ProviderFamily::OpenAi && route.channel == crate::provider::Channel::Subscription {
            return false;
        }
        let ErrorClass::QuotaExhausted { scope, resets_ms } = self.class else {
            return false;
        };
        // Unified admission may be a response from a different model. It can
        // retire shared exhaustion, never a model-specific rejection.
        if scope == QuotaScope::Credential && unified.is_some_and(|unified| unified.allowed && !unified.stale && unified.observed_ms > self.observed_ms) {
            return true;
        }
        if route.family == crate::provider::ProviderFamily::Anthropic
            && route.channel == crate::provider::Channel::Subscription
        {
            let mut available = false;
            for window in windows.iter().filter(|window| !window.stale) {
                if !window.remaining.is_some_and(|remaining| remaining > 0.0) {
                    return false;
                }
                available |= window.observed_ms > self.observed_ms
                    && (scope == QuotaScope::Credential || crate::quota::model_specific(route.family, &window.window));
            }
            return available;
        }
        let Some(reset) = resets_ms else { return false };
        let mut renewed = false;
        for window in windows.iter().filter(|window| !window.stale) {
            if scope == QuotaScope::Model && !crate::quota::model_specific(route.family, &window.window) {
                continue;
            }
            let spent = window.remaining.is_some_and(|remaining| remaining <= 0.0);
            if spent || window.resets_ms.is_some_and(|at| at.abs_diff(reset) <= SAME_RESET_MS) {
                return false;
            }
            renewed |= window.observed_ms > self.observed_ms
                && window.remaining.is_some()
                && window.resets_ms.is_some_and(|at| at > reset);
        }
        renewed
    }
}
/// A cooldown write already ordered on the writer; call to await its commit.
pub type Pending = Box<dyn FnOnce() -> Result<(), StoreError> + Send>;
/// Returns the actual committed row, including its writer-rebased quota fence.
pub type PendingSave = Box<dyn FnOnce() -> Result<Option<Cooldown>, StoreError> + Send>;
pub trait RoutingState: Send + Sync {
    /// Restored quota rows retain their rejection time; legacy rows use `loaded_ms`.
    fn load(&self, loaded_ms: i64) -> Result<Vec<Cooldown>, StoreError>;
    fn save(&self, cooldown: &Cooldown) -> Result<(), StoreError>;
    fn clear(&self, account: &AccountId, model: &str, scope: CooldownScope) -> Result<(), StoreError>;
    /// Orders a save now (cheaply, under the caller's lock) and returns the
    /// wait for its commit. Stores without a queue complete synchronously.
    /// Successful saves return the committed row with its original publication
    /// ticket; None means credential-generation validation rejected the save.
    fn save_ordered(&self, cooldown: &Cooldown, access: Option<Arc<dyn crate::auth::AccessProvider>>) -> PendingSave;
    /// [`Self::clear`] counterpart of [`Self::save_ordered`].
    fn clear_ordered(&self, account: &AccountId, model: &str, scope: CooldownScope) -> Pending {
        let result = self.clear(account, model, scope);
        Box::new(move || result)
    }
}
#[derive(Debug, Clone)]
pub struct SqliteRoutingState(pub Arc<GatewayStore>);
impl RoutingState for SqliteRoutingState {
    fn load(&self, loaded_ms: i64) -> Result<Vec<Cooldown>, StoreError> {
        self.0.read_blocking(move |db| {
            let mut stmt = db
                .prepare(
                    "SELECT account_id,model,until_ms,failures,class_json FROM routing_cooldowns",
                )
                .map_err(database)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, u32>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                })
                .map_err(database)?;
            rows.map(|row| {
                let (account, model, until_ms, failures, class) = row.map_err(database)?;
                let (class, binding, quota) = decode(&class)?;
                Ok(Cooldown {
                    account: AccountId::new(account),
                    model,
                    until_ms,
                    failures,
                    class,
                    binding,
                    quota,
                    observed_ms: quota.filter(|failure| failure.failed_ms >= 0)
                        .map_or(loaded_ms, |failure| failure.failed_ms),
                })
            })
            .collect()
        })
    }
    fn save(&self, cooldown: &Cooldown) -> Result<(), StoreError> {
        self.save_ordered(cooldown, None)().map(|_| ())
    }
    fn clear(&self, account: &AccountId, model: &str, scope: CooldownScope) -> Result<(), StoreError> {
        self.clear_ordered(account, model, scope)()
    }
    fn save_ordered(&self, cooldown: &Cooldown, access: Option<Arc<dyn crate::auth::AccessProvider>>) -> PendingSave {
        let mut cooldown = cooldown.clone();
        let cache = (cooldown.quota.is_some() && cooldown.model.is_empty()
            && matches!(cooldown.class, ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, .. }))
            .then(|| self.0.quota_cache().clone());
        let submitted = self.0.submit(move |db| {
            // Check at the serialized writer, without holding a credential
            // mutex over SQLite. A replacement after this check can leave old
            // evidence, but its stamped binding is inert at every planner.
            // A later new-binding write replaces, never inherits, its TTL.
            if let CooldownBinding::Credential(generation) = cooldown.binding {
                let Some(access) = access.as_ref() else { return Ok(None); };
                if access.current_generation(&cooldown.account) != Some(generation)
                    || access.persistent_generation(&cooldown.account) != Some(generation)
                { return Ok(None); }
            }
            if let (Some(quota), Some(cache)) = (cooldown.quota.as_mut(), cache) {
                // The recovery may have committed after receipt inspected the
                // cache. This writer is ordered after it: never stamp a newer
                // rejection below its already-committed retirement boundary.
                // Accepted harmless positive refreshes may be memory-only.
                // Their ordering must survive once a new rejection arrives,
                // including rollback followed by a full store reconstruction.
                let observed = crate::quota::recovery_failure_fence(&cache.lock(), &cooldown.account);
                let retired = db.query_row(
                    "SELECT MAX(all_before_ms,paid_before_ms) FROM quota_recovery WHERE account_id=?1",
                    [cooldown.account.as_str()], |row| row.get::<_, i64>(0),
                ).optional().map_err(database)?.unwrap_or(0);
                quota.failed_ms = quota.failed_ms.max(retired).max(observed);
            }
            let class = encode(&cooldown)?;
            db.execute("INSERT INTO routing_cooldowns(account_id,model,scope,until_ms,failures,class_json) VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(account_id,model,scope) DO UPDATE SET until_ms=excluded.until_ms,failures=excluded.failures,class_json=excluded.class_json WHERE until_ms IS NOT excluded.until_ms OR failures IS NOT excluded.failures OR class_json IS NOT excluded.class_json", params![cooldown.account.as_str(),cooldown.model,cooldown.binding.scope().as_str(),cooldown.until_ms,cooldown.failures,class]).map_err(database)?;
            Ok(Some(cooldown))
        });
        Box::new(move || submitted?.wait())
    }
    fn clear_ordered(&self, account: &AccountId, model: &str, scope: CooldownScope) -> Pending {
        let account = account.clone();
        let model = model.to_owned();
        let submitted = self.0.submit(move |db| {
            db.execute(
                "DELETE FROM routing_cooldowns WHERE account_id=?1 AND model=?2 AND scope=?3",
                params![account.as_str(), model, scope.as_str()],
            )
            .map_err(database)?;
            Ok(())
        });
        Box::new(move || submitted?.wait())
    }
}
fn database(error: impl std::fmt::Display) -> StoreError {
    StoreError::Database(error.to_string())
}


fn decode(json: &str) -> Result<(ErrorClass, CooldownBinding, Option<QuotaFailure>), StoreError> {
    Ok(match serde_json::from_str::<StoredFailure>(json).map_err(database)? {
        StoredFailure::Bound { failure, binding, quota } => (failure, binding, quota),
        StoredFailure::Legacy(class) => (class, CooldownBinding::Legacy, None),
    })
}
fn encode(cooldown: &Cooldown) -> Result<String, StoreError> {
    serde_json::to_string(&StoredFailure::Bound {
        failure: cooldown.class, binding: cooldown.binding, quota: cooldown.quota,
    }).map_err(database)
}

impl Cooldown {
    pub(crate) fn retired(&self, retired: crate::quota::RecoveryRetirements) -> bool {
        self.model.is_empty()
            && matches!(self.class, ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, .. })
            && self.quota.is_some_and(|quota| quota.pending_write == 0 && quota.failed_ms >= 0 && quota.failed_ms < match quota.funding {
                crate::quota::QuotaFunding::Unknown => retired.all_before_ms,
                crate::quota::QuotaFunding::PaidCredits => retired.paid_before_ms,
            })
    }
}

/// Called only on the writer, in the recovery transaction. The account prefix
/// of the cooldown primary key bounds this to that account's existing rows.
pub(crate) fn retire_quota(
    conn: &rusqlite::Connection,
    account: &AccountId,
    evidence: crate::quota::RecoveryEvidence,
    observed_ms: i64,
) -> Result<crate::quota::RecoveryRetirements, StoreError> {
    // Codex serves the included allowance before paid credits, so its renewal
    // retires an ambiguous rejection even without credits (#366). If an
    // independent paid restriction caused it after all, the next request is
    // rejected again and blocks until a newer probe, at most once per report.
    // An exact paid-credit rejection still waits for recovered credits.
    let retired = crate::quota::RecoveryRetirements {
        all_before_ms: if evidence.included_available() { observed_ms } else { 0 },
        paid_before_ms: if evidence.credits_available == Some(true) { observed_ms } else { 0 },
    };
    if retired == crate::quota::RecoveryRetirements::default() { return Ok(Default::default()); }
    let changed = conn.execute(
        "DELETE FROM routing_cooldowns WHERE account_id=?1 AND model='' AND json_extract(class_json,'$.failure.class')='quota_exhausted' AND json_extract(class_json,'$.failure.scope')='credential' AND json_type(class_json,'$.quota.failed_ms')='integer' AND json_extract(class_json,'$.quota.failed_ms')>=0 AND json_extract(class_json,'$.quota.failed_ms')<CASE json_extract(class_json,'$.quota.funding') WHEN 'paid_credits' THEN ?2 ELSE ?3 END",
        params![account.as_str(), retired.paid_before_ms, retired.all_before_ms],
    ).map_err(database)?;
    Ok(if changed != 0 { retired } else { Default::default() })
}
pub(super) fn deadline(
    class: &ErrorClass,
    retry: Option<u64>,
    failures: u32,
    now_ms: i64,
) -> Option<(bool, i64)> {
    let (credential, delay) = match class {
        ErrorClass::RateLimited => (
            false,
            (1_000_u64.saturating_mul(1_u64 << failures.min(11))).min(1_800_000),
        ),
        ErrorClass::QuotaExhausted { scope, resets_ms } => {
            let credential = *scope == QuotaScope::Credential;
            let backoff = (1_000_u64.saturating_mul(1_u64 << failures.min(11))).min(1_800_000);
            let delay = resets_ms
                .filter(|at| *at > now_ms)
                .map_or(backoff, |at| at.saturating_sub(now_ms) as u64);
            (credential, delay)
        }
        ErrorClass::AuthExpired | ErrorClass::AuthRevoked | ErrorClass::Forbidden => {
            (true, 1_800_000)
        }
        ErrorClass::NotFound => (false, 43_200_000),
        ErrorClass::Overloaded | ErrorClass::Transient => (false, 60_000),
        ErrorClass::InvalidRequest | ErrorClass::ContextTooLong | ErrorClass::Unsupported => {
            return None;
        }
    };
    let delay = delay.max(retry.map_or(0, |value| value.max(10_000)));
    Some((
        credential,
        now_ms.saturating_add(i64::try_from(delay).unwrap_or(i64::MAX)),
    ))
}
