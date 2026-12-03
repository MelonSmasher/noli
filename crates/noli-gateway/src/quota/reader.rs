//! Latest observations win by timestamp, independently for each quota window.
use super::{CreditBalance, QuotaObservation, QuotaSource, QuotaStaleReason, QuotaWindow};
use crate::{
    accounts::AccountStore,
    ids::AccountId,
    ledger::store::GatewayStore,
    pricing::card::{db, invalid},
    store::StoreError,
};
use rusqlite::{OptionalExtension, params};
use std::{collections::{BTreeMap, BTreeSet}, sync::Arc};
/// An observation older than this is stale for routing and display.
pub const FRESH_MS: i64 = 900_000;
const HISTORY_MS: i64 = 86_400_000;
const HISTORY_SAMPLES: i64 = 128;
/// Durability boundary for timestamp-only refreshes. An observation whose
/// values equal the stored row only advances the in-memory timestamp; it is
/// persisted (with a history sample) at most once per interval. History gaps
/// therefore stay far below the [`FRESH_MS`] fence, forecasts are unchanged
/// (elapsed time telescopes across identical samples), and after a restart a
/// timestamp is at most this old.
const REFRESH_MS: i64 = 60_000;

/// The current `quota_observations` and `quota_credit_observations` rows,
/// published by the writer after each commit, so routing reads quota windows
/// without a database round trip (PERFORMANCE.md §5, "hot configuration").
pub(crate) type QuotaCache = BTreeMap<AccountId, CachedAccount>;

#[derive(Debug, Clone, Default)]
pub(crate) struct CachedAccount {
    /// Keyed by (window, source).
    windows: BTreeMap<(String, String), CachedWindow>,
    credits: Option<CachedCredits>,
    recovery: Option<CachedRecovery>,
    /// Claude's header-reported unified rate-limit state.
    unified: Option<CachedUnified>,
    /// Writer jobs accepted for this account and not yet published. While
    /// any is queued, observations go through the writer too, so the latest
    /// accepted timestamp the writer orders against cannot move under it.
    pending: u32,
}

#[derive(Debug, Clone)]
struct CachedWindow {
    used_bp: Option<u32>,
    resets_ms: Option<i64>,
    limit_window_seconds: Option<i64>,
    /// Latest observation time, including memory-only refreshes.
    observed_ms: i64,
    /// The committed `observed_ms`.
    persisted_ms: i64,
}

#[derive(Debug, Clone)]
struct CachedCredits {
    json: String,
    source: String,
    observed_ms: i64,
    persisted_ms: i64,
}

#[derive(Debug, Clone)]
struct CachedUnified {
    json: String,
    observed_ms: i64,
    persisted_ms: i64,
    /// Parsed once at publication for routing: `-status` admits requests
    /// (`allowed`/`allowed_warning`), and its `-reset`.
    allowed: bool,
    resets_ms: Option<i64>,
}
impl CachedUnified {
    fn new(json: String, observed_ms: i64) -> Self {
        let state = serde_json::from_str::<super::UnifiedRateLimit>(&json).ok();
        let allowed = state.as_ref().and_then(|state| state.status.as_deref())
            .is_some_and(|status| matches!(status, "allowed" | "allowed_warning"));
        let resets_ms = state.and_then(|state| state.resets_ms);
        Self { json, observed_ms, persisted_ms: observed_ms, allowed, resets_ms }
    }
}

#[derive(Debug, Clone)]
struct CachedRecovery {
    evidence: super::RecoveryEvidence,
    observed_ms: i64,
    retired: super::RecoveryRetirements,
}

/// Receipt ordering only, not permission to retire a cooldown. Called by the
/// serialized failure writer so memory-only positive refreshes become durable
/// in that new rejection's stamp, without periodic recovery timestamp writes.
pub(crate) fn recovery_failure_fence(cache: &QuotaCache, account: &AccountId) -> i64 {
    cache.get(account).and_then(|entry| entry.recovery.as_ref()).map_or(0, |row| row.observed_ms)
}
fn recovery_row(row: &rusqlite::Row<'_>, offset: usize) -> rusqlite::Result<(String, i64, super::RecoveryRetirements)> {
    Ok((row.get(offset)?, row.get(offset + 1)?, super::RecoveryRetirements {
        all_before_ms: row.get(offset + 2)?,
        paid_before_ms: row.get(offset + 3)?,
    }))
}
fn cached_recovery((json, at, retired): (String, i64, super::RecoveryRetirements)) -> Result<CachedRecovery, StoreError> {
    Ok(CachedRecovery { evidence: serde_json::from_str(&json).map_err(db)?, observed_ms: at, retired })
}

const LOAD_WINDOWS: &str = "SELECT account_id,window,source,used_bp,resets_ms,limit_window_seconds,observed_ms FROM quota_observations";
const LOAD_CREDITS: &str = "SELECT account_id,credits_json,source,observed_ms FROM quota_credit_observations";
/// Per-account reloads after a commit; served by each table's primary key.
const ACCOUNT_WINDOWS: &str = "SELECT window,source,used_bp,resets_ms,limit_window_seconds,observed_ms FROM quota_observations WHERE account_id=?1";
const ACCOUNT_CREDITS: &str = "SELECT credits_json,source,observed_ms FROM quota_credit_observations WHERE account_id=?1";
const LOAD_UNIFIED: &str = "SELECT account_id,state_json,observed_ms FROM quota_unified_observations";
const ACCOUNT_UNIFIED: &str = "SELECT state_json,observed_ms FROM quota_unified_observations WHERE account_id=?1";

/// Loads every account's current rows; called once when the store opens.
pub(crate) fn load_cache(conn: &rusqlite::Connection) -> Result<QuotaCache, StoreError> {
    let mut cache = QuotaCache::new();
    let mut stmt = conn.prepare(LOAD_WINDOWS).map_err(db)?;
    let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, CachedWindow {
        used_bp: row.get(3)?, resets_ms: row.get(4)?, limit_window_seconds: row.get(5)?, observed_ms: row.get(6)?, persisted_ms: row.get(6)?,
    }))).map_err(db)?;
    for row in rows {
        let (account, window, source, cached) = row.map_err(db)?;
        cache.entry(AccountId::new(account)).or_default().windows.insert((window, source), cached);
    }
    let mut stmt = conn.prepare(LOAD_CREDITS).map_err(db)?;
    let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, CachedCredits {
        json: row.get(1)?, source: row.get(2)?, observed_ms: row.get(3)?, persisted_ms: row.get(3)?,
    }))).map_err(db)?;
    for row in rows {
        let (account, credits) = row.map_err(db)?;
        cache.entry(AccountId::new(account)).or_default().credits = Some(credits);
    }
    let mut stmt = conn.prepare("SELECT account_id,evidence_json,observed_ms,all_before_ms,paid_before_ms FROM quota_recovery").map_err(db)?;
    let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, recovery_row(row, 1)?))).map_err(db)?;
    for row in rows {
        let (account, recovery) = row.map_err(db)?;
        cache.entry(AccountId::new(account)).or_default().recovery = Some(cached_recovery(recovery)?);
    }
    let mut stmt = conn.prepare(LOAD_UNIFIED).map_err(db)?;
    let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, CachedUnified::new(row.get(1)?, row.get(2)?)))).map_err(db)?;
    for row in rows {
        let (account, unified) = row.map_err(db)?;
        cache.entry(AccountId::new(account)).or_default().unified = Some(unified);
    }
    Ok(cache)
}

/// One account's committed rows, read by primary key.
fn load_account(conn: &rusqlite::Connection, account: &AccountId) -> Result<CachedAccount, StoreError> {
    let mut fresh = CachedAccount::default();
    let mut stmt = conn.prepare_cached(ACCOUNT_WINDOWS).map_err(db)?;
    let rows = stmt.query_map([account.as_str()], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, CachedWindow {
        used_bp: row.get(2)?, resets_ms: row.get(3)?, limit_window_seconds: row.get(4)?, observed_ms: row.get(5)?, persisted_ms: row.get(5)?,
    }))).map_err(db)?;
    for row in rows {
        let (window, source, cached) = row.map_err(db)?;
        fresh.windows.insert((window, source), cached);
    }
    fresh.credits = conn.prepare_cached(ACCOUNT_CREDITS).map_err(db)?
        .query_row([account.as_str()], |row| Ok(CachedCredits {
            json: row.get(0)?, source: row.get(1)?, observed_ms: row.get(2)?, persisted_ms: row.get(2)?,
        }))
        .optional()
        .map_err(db)?;
    fresh.recovery = conn.query_row("SELECT evidence_json,observed_ms,all_before_ms,paid_before_ms FROM quota_recovery WHERE account_id=?1", [account.as_str()], |row| recovery_row(row, 0))
        .optional().map_err(db)?.map(cached_recovery).transpose()?;
    fresh.unified = conn.prepare_cached(ACCOUNT_UNIFIED).map_err(db)?
        .query_row([account.as_str()], |row| Ok(CachedUnified::new(row.get(0)?, row.get(1)?)))
        .optional()
        .map_err(db)?;
    Ok(fresh)
}

/// Replaces an account's cached rows with committed ones, keeping a newer
/// memory-only timestamp where the committed values are unchanged.
fn publish(old: &CachedAccount, fresh: &mut CachedAccount) {
    for (key, row) in &mut fresh.windows {
        if let Some(previous) = old.windows.get(key)
            && previous.used_bp == row.used_bp
            && previous.resets_ms == row.resets_ms
            && previous.limit_window_seconds == row.limit_window_seconds
        {
            row.observed_ms = row.observed_ms.max(previous.observed_ms);
        }
    }
    if let (Some(row), Some(previous)) = (&mut fresh.credits, &old.credits)
        && previous.json == row.json
        && previous.source == row.source
    {
        row.observed_ms = row.observed_ms.max(previous.observed_ms);
    }
    if let (Some(row), Some(previous)) = (&mut fresh.recovery, &old.recovery)
        && previous.evidence == row.evidence
    {
        row.observed_ms = row.observed_ms.max(previous.observed_ms);
    }
    if let (Some(row), Some(previous)) = (&mut fresh.unified, &old.unified)
        && previous.json == row.json
    {
        row.observed_ms = row.observed_ms.max(previous.observed_ms);
    }
}

/// The latest accepted (possibly memory-only) state the writer orders
/// against: newer accepted observations always win over a queued older one.
#[derive(Default)]
struct Accepted {
    windows: BTreeMap<(String, String), i64>,
    credits: Option<(i64, String)>,
    unified: Option<i64>,
}

struct PendingWrite {
    cache: Arc<parking_lot::Mutex<QuotaCache>>,
    account: AccountId,
}
impl Drop for PendingWrite {
    fn drop(&mut self) {
        if let Some(entry) = self.cache.lock().get_mut(&self.account) {
            entry.pending = entry.pending.saturating_sub(1);
        }
    }
}

/// The memory-only refresh rule, shared by the caller's fast path and by each
/// queued writer job at execution time: unchanged values within
/// [`REFRESH_MS`] of the committed timestamp only advance the accepted
/// in-memory timestamp. Returns false when a durable write is due.
fn refresh_entry(
    entry: &mut CachedAccount,
    observation: &QuotaObservation,
    source: &str,
    credits_json: Option<&str>,
    unified_json: Option<&str>,
    reset_tolerance_ms: i64,
) -> bool {
    let at = observation.observed_ms;
    for window in &observation.windows {
        let Some(row) = entry.windows.get(&(window.window.clone(), source.to_owned())) else { return false };
        let limit = match (window.limit_window_seconds, window.resets_ms) {
            (Some(seconds), _) => i64::try_from(seconds).ok(),
            (None, Some(resets_ms)) => entry.reported_limit(&window.window, resets_ms, at, reset_tolerance_ms),
            (None, None) => None,
        };
        if row.used_bp != window.used_bp
            || row.resets_ms != window.resets_ms
            || row.limit_window_seconds != limit
            || at.max(row.observed_ms).saturating_sub(row.persisted_ms) >= REFRESH_MS
        {
            return false;
        }
    }
    if let Some(json) = credits_json
        && entry.credits.as_ref().is_none_or(|row| {
            row.json != json
                || row.source != source
                || at.max(row.observed_ms).saturating_sub(row.persisted_ms) >= REFRESH_MS
        })
    {
        return false;
    }
    if let Some(json) = unified_json
        && entry.unified.as_ref().is_none_or(|row| {
            row.json != json || at.max(row.observed_ms).saturating_sub(row.persisted_ms) >= REFRESH_MS
        })
    {
        return false;
    }
    for window in &observation.windows {
        if let Some(row) = entry.windows.get_mut(&(window.window.clone(), source.to_owned())) {
            row.observed_ms = row.observed_ms.max(at);
        }
    }
    if credits_json.is_some()
        && let Some(row) = &mut entry.credits
    {
        row.observed_ms = row.observed_ms.max(at);
    }
    if unified_json.is_some()
        && let Some(row) = &mut entry.unified
    {
        row.observed_ms = row.observed_ms.max(at);
    }
    true
}

impl CachedAccount {
    /// The duration the writer would copy into a passive window that omits
    /// it: the same row selection as its SQL, over committed timestamps.
    fn reported_limit(&self, window: &str, resets_ms: i64, observed_ms: i64, tolerance_ms: i64) -> Option<i64> {
    self.windows
        .iter()
        .filter(|((name, _), row)| {
            name == window
                && row.limit_window_seconds.is_some()
                && row.persisted_ms <= observed_ms
                && row.resets_ms.is_some_and(|at| at >= resets_ms.saturating_sub(tolerance_ms) && at <= resets_ms.saturating_add(tolerance_ms))
        })
        .max_by(|((_, a_source), a), ((_, b_source), b)| (a.persisted_ms, a_source).cmp(&(b.persisted_ms, b_source)))
        .and_then(|(_, row)| row.limit_window_seconds)
        .filter(|seconds| *seconds > 0)
}
}

#[derive(Debug, Clone, PartialEq)]
pub struct ObservedWindow {
    pub window: QuotaWindow,
    pub observed_ms: i64,
    pub stale: bool,
    pub stale_reason: Option<QuotaStaleReason>,
    /// Predicted exhaustion before reset, or now for a fresh exhausted report.
    pub depletion_ms: Option<i64>,
    /// Measured percent/hour; zero means a measured flat segment, not missing data.
    pub burn_rate_percent_per_hour: Option<f64>,
}
impl ObservedWindow {
    pub fn label(&self) -> String {
        let duration = self.window.limit_window_seconds.map(duration_label);
        match self.window.window.as_str() {
            "5h" | "session" => "5-hour".into(),
            "7d" | "weekly_all" => "Weekly".into(),
            "primary" => duration.unwrap_or_else(|| "Primary".into()),
            "secondary" => duration.unwrap_or_else(|| "Secondary".into()),
            "overage" => "Extra usage".into(),
            // Claude Code 2.1.317 names this model-scoped allowance "Fable limit".
            "7d_oi" => "Weekly · Fable".into(),
            v if v.starts_with("weekly_scoped ") => {
                format!("Weekly · {}", v.trim_start_matches("weekly_scoped ").trim())
            }
            v if v.starts_with("7d_") => {
                let name = v.trim_start_matches("7d_");
                let mut chars = name.chars();
                format!("Weekly · {}{}", chars.next().map(|c| c.to_uppercase().to_string()).unwrap_or_default(), chars.as_str())
            }
            v => match codex_window(v) {
                Some((name, window)) => format!("{} · {}", name.replace('_', " "), duration.unwrap_or_else(|| window.into())),
                None => v.replace('_', " "),
            },
        }
    }
}

/// Legacy periodic probes used underscores; direct Codex adapter reports use
/// slashes. These are display aliases only, never rewritten routing keys.
fn codex_window(value: &str) -> Option<(&str, &str)> {
    for (suffix, window) in [
        ("/primary", "primary"), ("_primary", "primary"),
        ("/secondary", "secondary"), ("_secondary", "secondary"),
    ] {
        if let Some(name) = value.strip_suffix(suffix).filter(|name| !name.is_empty()) {
            return Some((name, window));
        }
    }
    None
}

fn duration_label(seconds: u64) -> String {
    match seconds {
        18_000 => "5-hour".into(),
        604_800 => "Weekly".into(),
        n if n % 86_400 == 0 => format!("{}-day", n / 86_400),
        n if n % 3_600 == 0 => format!("{}-hour", n / 3_600),
        n if n % 60 == 0 => format!("{}-minute", n / 60),
        n => format!("{n}-second"),
    }
}

fn reported_duration(seconds: Option<i64>) -> Option<u64> {
    seconds.and_then(|seconds| u64::try_from(seconds).ok()).filter(|seconds| *seconds > 0)
}

struct HistorySample {
    used_bp: Option<u32>,
    resets_ms: Option<i64>,
    limit_window_seconds: Option<u64>,
    observed_ms: i64,
}

/// Estimate a recent monotone segment only. Unknown reset, rolling decreases,
/// missing usage and sampling gaps fence segments instead of becoming burn.
/// A fresh current sample may use up to 24 hours of continuously sampled history.
/// Probes normally run once a minute, with passive responses adding samples;
/// gaps over the 15-minute freshness bound fence interrupted observation history.
/// Rounded plateaus contribute elapsed time, not evidence that earlier burn stopped.
fn forecast(
    current: &mut ObservedWindow,
    history: impl Iterator<Item = rusqlite::Result<HistorySample>>,
    now_ms: i64,
    reset_tolerance_ms: u64,
) -> Result<(), StoreError> {
    if current.stale || current.observed_ms > now_ms {
        return Ok(());
    }
    let Some(used) = current.window.used_bp else { return Ok(()) };
    if used >= 10_000 {
        current.depletion_ms = Some(now_ms);
    }
    let Some(reset) = current.window.resets_ms.filter(|reset| *reset > now_ms) else { return Ok(()) };
    let mut newest_used = used;
    let mut newest_ms = current.observed_ms;
    let mut elapsed_ms = 0_i64;
    let mut delta_bp = 0_u32;
    for sample in history {
        let sample = sample.map_err(db)?;
        if sample.observed_ms >= newest_ms {
            continue;
        }
        if newest_ms.saturating_sub(sample.observed_ms) > FRESH_MS
            || sample.resets_ms.is_none_or(|at| at.abs_diff(reset) > reset_tolerance_ms)
            || sample.limit_window_seconds != current.window.limit_window_seconds
        {
            break;
        }
        let Some(previous_used) = sample.used_bp else { break };
        let Some(delta) = newest_used.checked_sub(previous_used) else { break };
        delta_bp += delta;
        elapsed_ms += newest_ms - sample.observed_ms;
        newest_used = previous_used;
        newest_ms = sample.observed_ms;
    }
    if elapsed_ms == 0 {
        return Ok(());
    }
    current.burn_rate_percent_per_hour = Some(delta_bp as f64 * 36_000.0 / elapsed_ms as f64);
    if delta_bp == 0 {
        return Ok(());
    }
    if used >= 10_000 {
        return Ok(());
    }
    let remaining_ms = ((10_000 - used) as f64 * elapsed_ms as f64 / delta_bp as f64).ceil();
    if !remaining_ms.is_finite() || remaining_ms >= i64::MAX as f64 {
        return Ok(());
    }
    let Some(prediction) = current.observed_ms.checked_add(remaining_ms as i64) else { return Ok(()) };
    if prediction > now_ms && prediction < reset {
        current.depletion_ms = Some(prediction);
    }
    Ok(())
}
/// A credit snapshot keeps its own freshness, independent of quota windows.
#[derive(Debug, Clone, PartialEq)]
pub struct ObservedCredit {
    pub credit: CreditBalance,
    pub observed_ms: i64,
    pub stale: bool,
}

fn stale(observed_ms: i64, now_ms: i64) -> bool {
    stale_reason(observed_ms, None, now_ms).is_some()
}

fn stale_reason(observed_ms: i64, resets_ms: Option<i64>, now_ms: i64) -> Option<QuotaStaleReason> {
    if observed_ms > now_ms.saturating_add(60_000) {
        Some(QuotaStaleReason::ObservationFuture)
    } else if now_ms.saturating_sub(observed_ms) > FRESH_MS {
        Some(QuotaStaleReason::ObservationOld)
    } else if resets_ms.is_some_and(|at| at <= now_ms) {
        Some(QuotaStaleReason::ResetElapsed)
    } else {
        None
    }
}

fn valid_credits(credits: &[CreditBalance]) -> bool {
    if credits.len() > 32 {
        return false;
    }
    let mut keys = BTreeSet::new();
    credits.iter().all(|credit| {
        !credit.label.trim().is_empty()
            && credit.label.len() <= 128
            && !credit.label.chars().any(char::is_control)
            && !credit.unit.trim().is_empty()
            && credit.unit.len() <= 64
            && !credit.unit.chars().any(char::is_control)
            && [credit.balance, credit.used, credit.limit]
                .into_iter()
                .flatten()
                .all(|value| value.is_finite() && value >= 0.0)
            && keys.insert((&credit.label, &credit.unit))
    })
}

#[derive(Debug, Clone)]
pub struct QuotaReader {
    store: Arc<GatewayStore>,
}
impl QuotaReader {
    pub fn new(store: Arc<GatewayStore>) -> Self {
        Self { store }
    }
    /// Memory-only proof of retirements already committed by the quota writer.
    pub fn recovery_retirements(&self, account: &AccountId) -> super::RecoveryRetirements {
        self.store.quota_cache().lock().get(account)
            .and_then(|entry| entry.recovery.as_ref()).map_or(Default::default(), |row| row.retired)
    }

    pub(crate) fn observe_recovery<G: Send + 'static>(
        &self,
        account: &AccountId,
        evidence: super::RecoveryEvidence,
        observed_ms: i64,
        permit: impl Fn(&rusqlite::Connection) -> Result<Option<G>, StoreError> + Send + 'static,
    ) -> Result<(), StoreError> {
        // Strict future fence: recovery has stronger consequences than display.
        let now = crate::pricing::feed::now_ms();
        if observed_ms < 0 || observed_ms > now || now.saturating_sub(observed_ms) > FRESH_MS {
            return Ok(());
        }
        if !self.store.get(account).is_some_and(|row| row.family == crate::provider::ProviderFamily::OpenAi
            && row.channel == crate::provider::Channel::Subscription)
        { return Ok(()); }
        let (account, cache) = (account.clone(), self.store.quota_cache().clone());
        self.store.write_blocking(move |conn| {
            let Some(_permit) = permit(conn)? else { return Ok(()); };
            // Recheck at execution: a slow writer must not admit stale proof.
            let now = crate::pricing::feed::now_ms();
            if observed_ms > now || now.saturating_sub(observed_ms) > FRESH_MS { return Ok(()); }
            let old = cache.lock().get(&account).and_then(|entry| entry.recovery.clone());
            // Equal conflicting evidence is ambiguous, never recovery.
            if old.as_ref().is_some_and(|old| old.observed_ms >= observed_ms) { return Ok(()); }
            let tx = conn.transaction().map_err(db)?;
            let retired = crate::router::cooldown::retire_quota(&tx, &account, evidence, observed_ms)?;
            let mut next = CachedRecovery {
                evidence, observed_ms,
                retired: old.as_ref().map_or(Default::default(), |old| old.retired),
            };
            next.retired.all_before_ms = next.retired.all_before_ms.max(retired.all_before_ms);
            next.retired.paid_before_ms = next.retired.paid_before_ms.max(retired.paid_before_ms);
            // Positive proof is not a freshness heartbeat. Proof negative or
            // incomplete for at least one funding class, while a live quota row
            // it did not retire remains, is a real restart ordering boundary: an
            // older positive must not overtake it after reopen.
            let negative = !evidence.included_available() || evidence.credits_available != Some(true);
            let blocked = negative && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM routing_cooldowns WHERE account_id=?1 AND model='' AND until_ms>?2 AND json_extract(class_json,'$.failure.class')='quota_exhausted' AND json_extract(class_json,'$.failure.scope')='credential' AND json_type(class_json,'$.quota.failed_ms')='integer' AND json_extract(class_json,'$.quota.failed_ms')>=0 AND json_extract(class_json,'$.quota.failed_ms')<?3)",
                params![account.as_str(), now, observed_ms], |row| row.get::<_, bool>(0),
            ).map_err(db)?;
            let changed = blocked || old.as_ref().is_none_or(|old| old.evidence != evidence || old.retired != next.retired);
            if changed {
                let json = serde_json::to_string(&evidence).map_err(db)?;
                tx.execute("INSERT INTO quota_recovery(account_id,evidence_json,observed_ms,all_before_ms,paid_before_ms) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(account_id) DO UPDATE SET evidence_json=excluded.evidence_json,observed_ms=excluded.observed_ms,all_before_ms=excluded.all_before_ms,paid_before_ms=excluded.paid_before_ms WHERE evidence_json IS NOT excluded.evidence_json OR observed_ms IS NOT excluded.observed_ms OR all_before_ms IS NOT excluded.all_before_ms OR paid_before_ms IS NOT excluded.paid_before_ms", params![account.as_str(), json, observed_ms, next.retired.all_before_ms, next.retired.paid_before_ms]).map_err(db)?;
            }
            tx.commit().map_err(db)?;
            // No routing lock is held across this transaction. Publication only
            // follows commit, so a failed DELETE can never open admission.
            cache.lock().entry(account).or_default().recovery = Some(next);
            Ok(())
        })
    }
    pub fn observe(
        &self,
        account: &AccountId,
        observation: QuotaObservation,
    ) -> Result<(), StoreError> {
        self.observe_probe(account, observation, Vec::new(), false)
    }

    /// Explicit absence is authoritative only at its provider observation time.
    pub(crate) fn observe_probe(
        &self,
        account: &AccountId,
        observation: QuotaObservation,
        absent_windows: Vec<String>,
        model_windows_complete: bool,
    ) -> Result<(), StoreError> {
        self.observe_probe_guarded(account, observation, absent_windows, model_windows_complete, || Ok(Some(())))
    }

    /// The permit is acquired only at the memory publication or executing
    /// writer job, never while waiting for the writer. A busy/replaced source
    /// declines publication without refreshing the old sample's timestamp.
    pub(crate) fn observe_probe_guarded<G: Send + 'static>(
        &self,
        account: &AccountId,
        observation: QuotaObservation,
        absent_windows: Vec<String>,
        model_windows_complete: bool,
        permit: impl Fn() -> Result<Option<G>, StoreError> + Send + 'static,
    ) -> Result<(), StoreError> {
        self.observe_probe_permitted(account, observation, absent_windows, model_windows_complete, true, move |_| permit())
    }

    pub(crate) fn observe_probe_fenced<G: Send + 'static>(
        &self,
        account: &AccountId,
        observation: QuotaObservation,
        absent_windows: Vec<String>,
        model_windows_complete: bool,
        permit: impl Fn(&rusqlite::Connection) -> Result<Option<G>, StoreError> + Send + 'static,
    ) -> Result<(), StoreError> {
        self.observe_probe_permitted(account, observation, absent_windows, model_windows_complete, false, move |conn| {
            match conn { Some(conn) => permit(conn), None => Ok(None) }
        })
    }

    fn observe_probe_permitted<G: Send + 'static>(
        &self,
        account: &AccountId,
        observation: QuotaObservation,
        absent_windows: Vec<String>,
        model_windows_complete: bool,
        memory_safe: bool,
        permit: impl Fn(Option<&rusqlite::Connection>) -> Result<Option<G>, StoreError> + Send + 'static,
    ) -> Result<(), StoreError> {
        if observation.observed_ms < 0
            || observation.windows.iter().any(|w| {
                w.window.is_empty() || w.window.len() > 128
                    || w.resets_ms.is_some_and(|at| at < 0)
                    || w.limit_window_seconds.is_some_and(|duration| duration == 0 || duration > i64::MAX as u64)
            })
            || !valid_credits(&observation.credits)
            || observation.unified.as_ref().is_some_and(|unified| !unified.valid())
            || (model_windows_complete && (observation.source != QuotaSource::Probe
                || self.store.account_family(account) != Some(crate::provider::ProviderFamily::Anthropic)))
            || absent_windows.len() > 132
            || (!absent_windows.is_empty() && observation.source != QuotaSource::Probe)
            || absent_windows.iter().any(|key| key.trim().is_empty() || key.len() > 128
                || key.chars().any(char::is_control)
                || observation.windows.iter().any(|window| window.window == *key))
        {
            return Err(invalid("Invalid quota observation."));
        }
        let credits_json = if observation.source == QuotaSource::Probe || !observation.credits.is_empty() {
            let json = serde_json::to_string(&observation.credits)
                .map_err(|_| invalid("Invalid credit observation."))?;
            if json.len() > 16 * 1024 {
                return Err(invalid("Credit observation too large."));
            }
            Some(json)
        } else {
            None
        };
        let unified_json = observation.unified.as_ref()
            .map(|unified| serde_json::to_string(unified).map_err(|_| invalid("Invalid rate-limit observation.")))
            .transpose()?;
        let reset_tolerance_ms = self.reset_tolerance_ms(account);
        let source = match observation.source {
            QuotaSource::Passive => "passive",
            QuotaSource::Probe => "probe",
        };
        if memory_safe && absent_windows.is_empty() && !model_windows_complete {
            let Some(_permit) = permit(None)? else { return Ok(()); };
            if self.refresh_in_memory(account, &observation, source, credits_json.as_deref(), unified_json.as_deref(), reset_tolerance_ms) {
                return Ok(());
            }
        }
        let account = account.clone();
        let cache = self.store.quota_cache().clone();
        cache.lock().entry(account.clone()).or_default().pending += 1;
        // Releases the pending mark when the job finishes or is never run.
        let pending = PendingWrite { cache: cache.clone(), account: account.clone() };
        let no_absence = absent_windows.is_empty() && !model_windows_complete;
        self.store.write_blocking(move |conn| {
            let pending = pending;
            let Some(_permit) = permit(Some(conn))? else { return Ok(()); };
            let at = observation.observed_ms;
            // Re-evaluate at execution time: an earlier job in a queued burst
            // may already have persisted these values, so this one would only
            // refresh a timestamp before the persistence boundary.
            if no_absence {
                let mut cache = cache.lock();
                if let Some(entry) = cache.get_mut(&account)
                    && refresh_entry(entry, &observation, source, credits_json.as_deref(), unified_json.as_deref(), reset_tolerance_ms)
                {
                    drop(cache);
                    drop(pending);
                    return Ok(());
                }
            }
            let accepted = {
                let cache = cache.lock();
                let entry = cache.get(&account);
                Accepted {
                    windows: entry.map(|entry| entry.windows.iter().map(|(key, row)| (key.clone(), row.observed_ms)).collect()).unwrap_or_default(),
                    credits: entry.and_then(|entry| entry.credits.as_ref()).map(|row| (row.observed_ms, row.source.clone())),
                    unified: entry.and_then(|entry| entry.unified.as_ref()).map(|row| row.observed_ms),
                }
            };
            let newer = |window: &str, source: &str| accepted.windows.get(&(window.to_owned(), source.to_owned())).is_some_and(|latest| *latest > at);
            let tx = conn.transaction().map_err(db)?;
            let model_window = |key: &str| super::model_specific(crate::provider::ProviderFamily::Anthropic, key);
            let mut absent_windows = absent_windows;
            if model_windows_complete {
                tx.execute(
                    "INSERT INTO quota_model_window_absence(account_id,observed_ms) VALUES (?1,?2) ON CONFLICT(account_id) DO UPDATE SET observed_ms=excluded.observed_ms WHERE excluded.observed_ms>quota_model_window_absence.observed_ms",
                    params![account.as_str(), at],
                ).map_err(db)?;
                // Reconcile only model buckets omitted from the complete native set.
                // The writer's accepted timestamps protect newer memory-only evidence.
                for ((key, _), _) in &accepted.windows {
                    if model_window(key)
                        && !observation.windows.iter().any(|window| {
                            super::window_key(crate::provider::ProviderFamily::Anthropic, &window.window)
                                == super::window_key(crate::provider::ProviderFamily::Anthropic, key)
                        })
                        && !absent_windows.contains(key) {
                        absent_windows.push(key.clone());
                    }
                }
            }
            let model_absence: Option<i64> = tx.query_row(
                "SELECT observed_ms FROM quota_model_window_absence WHERE account_id=?1",
                [account.as_str()], |row| row.get(0),
            ).optional().map_err(db)?;
            for key in absent_windows {
                tx.execute(
                    "INSERT INTO quota_window_absence(account_id,window,observed_ms) VALUES (?1,?2,?3) ON CONFLICT(account_id,window) DO UPDATE SET observed_ms=excluded.observed_ms WHERE excluded.observed_ms>quota_window_absence.observed_ms",
                    params![account.as_str(), key, at],
                ).map_err(db)?;
                // A window accepted after this absence (possibly only in
                // memory) is newer evidence and survives it.
                for row_source in ["passive", "probe"] {
                    if !newer(&key, row_source) {
                        tx.execute("DELETE FROM quota_observations WHERE account_id=?1 AND window=?2 AND source=?3 AND observed_ms<=?4",
                            params![account.as_str(), key, row_source, at]).map_err(db)?;
                    }
                }
                tx.execute("DELETE FROM quota_observation_history WHERE account_id=?1 AND window=?2 AND observed_ms<=?3",
                    params![account.as_str(), key, at]).map_err(db)?;
            }
            for mut window in observation.windows {
                // Older than the latest accepted observation of this window.
                if newer(&window.window, source) { continue; }
                if model_window(&window.window)
                    && model_absence.is_some_and(|absent| absent >= at && !(model_windows_complete && absent == at)) {
                    continue;
                }
                let absent: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM quota_window_absence WHERE account_id=?1 AND window=?2 AND observed_ms>=?3)",
                    params![account.as_str(), window.window, observation.observed_ms], |row| row.get(0),
                ).map_err(db)?;
                if absent { continue; }
                // Passive responses may omit duration even though an active probe
                // already reported it for this reset period, including Claude and Codex jitter.
                if window.limit_window_seconds.is_none() && window.resets_ms.is_some() {
                    window.limit_window_seconds = reported_duration(tx.query_row(
                        "SELECT limit_window_seconds FROM quota_observations WHERE account_id=?1 AND window=?2 AND resets_ms BETWEEN ?3-?5 AND ?3+?5 AND observed_ms<=?4 AND limit_window_seconds IS NOT NULL ORDER BY observed_ms DESC,source DESC LIMIT 1",
                        params![account.as_str(), window.window, window.resets_ms, observation.observed_ms, reset_tolerance_ms],
                        |row| row.get::<_, i64>(0),
                    ).optional().map_err(db)?);
                }
                let limit_window_seconds = window.limit_window_seconds
                    .map(i64::try_from).transpose().map_err(|_| invalid("Invalid quota duration."))?;
                let written = tx.execute(
                    "INSERT INTO quota_observations(account_id,window,used_bp,resets_ms,limit_window_seconds,observed_ms,source) VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(account_id,window,source) DO UPDATE SET used_bp=excluded.used_bp,resets_ms=excluded.resets_ms,limit_window_seconds=excluded.limit_window_seconds,observed_ms=excluded.observed_ms WHERE excluded.observed_ms>=quota_observations.observed_ms",
                    params![account.as_str(), window.window, window.used_bp, window.resets_ms, limit_window_seconds, observation.observed_ms, source],
                ).map_err(db)?;
                if written != 0 {
                    tx.execute(
                        "INSERT INTO quota_observation_history(account_id,window,used_bp,resets_ms,limit_window_seconds,observed_ms,source) VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(account_id,window,observed_ms,source) DO UPDATE SET used_bp=excluded.used_bp,resets_ms=excluded.resets_ms,limit_window_seconds=excluded.limit_window_seconds",
                        params![account.as_str(), window.window, window.used_bp, window.resets_ms, limit_window_seconds, observation.observed_ms, source],
                    ).map_err(db)?;
                    tx.execute(
                        "DELETE FROM quota_observation_history WHERE account_id=?1 AND window=?2 AND (observed_ms < (SELECT MAX(observed_ms)-?3 FROM quota_observation_history WHERE account_id=?1 AND window=?2) OR rowid NOT IN (SELECT rowid FROM quota_observation_history WHERE account_id=?1 AND window=?2 ORDER BY observed_ms DESC,source DESC LIMIT ?4))",
                        params![account.as_str(), window.window, HISTORY_MS, HISTORY_SAMPLES],
                    ).map_err(db)?;
                }
            }
            // Same ordering as the SQL guard, against the latest accepted
            // snapshot rather than the (possibly older) persisted one.
            let credits_newer = accepted.credits.as_ref().is_some_and(|(latest, latest_source)| {
                *latest > at || (*latest == at && source != "probe" && latest_source != "passive")
            });
            if let Some(credits_json) = credits_json.filter(|_| !credits_newer) {
                tx.execute(
                    "INSERT INTO quota_credit_observations(account_id,credits_json,observed_ms,source) VALUES (?1,?2,?3,?4) ON CONFLICT(account_id) DO UPDATE SET credits_json=excluded.credits_json,observed_ms=excluded.observed_ms,source=excluded.source WHERE excluded.observed_ms>quota_credit_observations.observed_ms OR (excluded.observed_ms=quota_credit_observations.observed_ms AND (excluded.source='probe' OR quota_credit_observations.source='passive'))",
                    params![account.as_str(), credits_json, observation.observed_ms, source],
                ).map_err(db)?;
            }
            if let Some(unified_json) = unified_json.filter(|_| accepted.unified.is_none_or(|latest| latest < at)) {
                tx.execute(
                    "INSERT INTO quota_unified_observations(account_id,state_json,observed_ms) VALUES (?1,?2,?3) ON CONFLICT(account_id) DO UPDATE SET state_json=excluded.state_json,observed_ms=excluded.observed_ms WHERE excluded.observed_ms>quota_unified_observations.observed_ms",
                    params![account.as_str(), unified_json, observation.observed_ms],
                ).map_err(db)?;
            }
            tx.commit().map_err(db)?;
            // Publish on the writer, after the commit and before the caller
            // is acknowledged, so a later route sees what this call wrote.
            let mut fresh = load_account(conn, &account)?;
            let mut cache = cache.lock();
            if let Some(old) = cache.get(&account) {
                publish(old, &mut fresh);
                fresh.pending = old.pending;
            }
            cache.insert(account.clone(), fresh);
            drop(cache);
            drop(pending);
            Ok(())
        })
    }

    /// Applies an observation that changes nothing but timestamps to memory
    /// only (no writer job, no statement), unless the committed timestamp
    /// is older than [`REFRESH_MS`]. Returns false when the writer must run.
    fn refresh_in_memory(
        &self,
        account: &AccountId,
        observation: &QuotaObservation,
        source: &str,
        credits_json: Option<&str>,
        unified_json: Option<&str>,
        reset_tolerance_ms: i64,
    ) -> bool {
        if observation.windows.is_empty() && credits_json.is_none() && unified_json.is_none() {
            return true;
        }
        let mut cache = self.store.quota_cache().lock();
        let Some(entry) = cache.get_mut(account).filter(|entry| entry.pending == 0) else { return false };
        refresh_entry(entry, observation, source, credits_json, unified_json, reset_tolerance_ms)
    }
    pub fn windows(
        &self,
        account: &AccountId,
        now_ms: i64,
    ) -> Result<Vec<ObservedWindow>, StoreError> {
        self.read_windows(account, now_ms, false)
    }

    fn reset_tolerance_ms(&self, account: &AccountId) -> i64 {
        // Claude probes and Codex whole-second countdowns jitter around the
        // same reset. Compare every sample to the current reset, never chain
        // tolerances across history. Duration inheritance uses the same bound.
        match self.store.account_family(account) {
            Some(crate::provider::ProviderFamily::Anthropic | crate::provider::ProviderFamily::OpenAi) => 1000,
            _ => 0,
        }
    }

    fn read_windows(
        &self,
        account: &AccountId,
        now_ms: i64,
        for_display: bool,
    ) -> Result<Vec<ObservedWindow>, StoreError> {
        // Looked up before the quota lock; neither nests inside it.
        let claude = self.store.account_family(account) == Some(crate::provider::ProviderFamily::Anthropic);
        // Current rows come from the writer-published cache: routing never
        // waits on a reader or the writer. Only display forecasts read history.
        let mut windows: BTreeMap<String, (ObservedWindow, &str)> = BTreeMap::new();
        let cache = self.store.quota_cache().lock();
        let rows = cache.get(account).map(|entry| &entry.windows);
        for ((name, source), row) in rows.into_iter().flatten() {
            let key = if claude { super::window_key(crate::provider::ProviderFamily::Anthropic, name) } else { name };
            if windows.get(key).is_some_and(|(current, current_source)| (current.observed_ms, *current_source) > (row.observed_ms, source.as_str())) {
                continue;
            }
            let stale_reason = stale_reason(row.observed_ms, row.resets_ms, now_ms);
            let window = QuotaWindow {
                window: name.clone(), used_bp: row.used_bp, resets_ms: row.resets_ms,
                limit_window_seconds: reported_duration(row.limit_window_seconds),
            };
            windows.insert(key.to_owned(), (ObservedWindow {
                window, observed_ms: row.observed_ms, stale: stale_reason.is_some(), stale_reason, depletion_ms: None, burn_rate_percent_per_hour: None,
            }, if source == "probe" { "probe" } else { "passive" }));
        }
        drop(cache);
        let mut windows: Vec<ObservedWindow> = windows.into_values().map(|(window, _)| window).collect();
        if !for_display || windows.is_empty() {
            return Ok(windows);
        }
        let reset_tolerance_ms = self.reset_tolerance_ms(account);
        let account = account.clone();
        self.store.read_blocking(move |conn| {
            let mut history = conn.prepare("SELECT used_bp,resets_ms,limit_window_seconds,observed_ms FROM quota_observation_history WHERE account_id=?1 AND window=?2 AND observed_ms<=?3 AND observed_ms>=?4 ORDER BY observed_ms DESC,source DESC LIMIT ?5").map_err(db)?;
            for window in &mut windows {
                let rows = history.query_map(params![account.as_str(), window.window.window, window.observed_ms, now_ms.saturating_sub(HISTORY_MS), HISTORY_SAMPLES], |row| Ok(HistorySample {
                    used_bp: row.get(0)?, resets_ms: row.get(1)?, limit_window_seconds: reported_duration(row.get::<_, Option<i64>>(2)?), observed_ms: row.get(3)?,
                })).map_err(db)?;
                forecast(window, rows, now_ms, reset_tolerance_ms as u64)?;
            }
            Ok(windows)
        })
    }
    /// Collapse only display aliases, leaving routing's raw window read unchanged.
    pub fn display_windows(
        &self,
        account: &AccountId,
        now_ms: i64,
    ) -> Result<Vec<ObservedWindow>, StoreError> {
        let mut windows: BTreeMap<String, ObservedWindow> = BTreeMap::new();
        for observation in self.read_windows(account, now_ms, true)? {
            let key = match observation.window.window.as_str() {
                "5h" | "session" | "7d" | "weekly_all" => observation.label(),
                value if value.starts_with("weekly_scoped ")
                    || value.starts_with("7d_") => observation.label().to_lowercase(),
                value => match codex_window(value) {
                    Some((name, window)) => format!("codex:{name}/{window}"),
                    None => format!("raw:{value}"),
                },
            };
            match windows.entry(key) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(observation);
                }
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    let existing = entry.get();
                    let typed = matches!(observation.window.window.as_str(), "session" | "weekly_all")
                        || observation.window.window.starts_with("weekly_scoped ")
                        || observation.window.window.ends_with("/primary")
                        || observation.window.window.ends_with("/secondary");
                    if observation.observed_ms > existing.observed_ms
                        || (observation.observed_ms == existing.observed_ms && typed)
                    {
                        entry.insert(observation);
                    }
                }
            }
        }
        Ok(windows.into_values().collect())
    }

    /// Store reported account metadata with the same durable ordering as probes.
    pub fn observe_plan(&self, account: &AccountId, plan: &str, observed_ms: i64) -> Result<(), StoreError> {
        self.store.observe_account_plan(account, plan, observed_ms)
    }

    pub fn credits(
        &self,
        account: &AccountId,
        now_ms: i64,
    ) -> Result<Vec<ObservedCredit>, StoreError> {
        let row = self.store.quota_cache().lock().get(account)
            .and_then(|entry| entry.credits.as_ref())
            .map(|row| (row.json.clone(), row.observed_ms));
        let Some((json, observed_ms)) = row else {
            return Ok(Vec::new());
        };
        if json.len() > 16 * 1024 || observed_ms < 0 {
            return Err(invalid("Invalid stored credit observation."));
        }
        let credits: Vec<CreditBalance> = serde_json::from_str(&json)
            .map_err(|_| invalid("Invalid stored credit observation."))?;
        if !valid_credits(&credits) {
            return Err(invalid("Invalid stored credit observation."));
        }
        Ok(credits.into_iter().map(|credit| ObservedCredit {
            credit,
            observed_ms,
            stale: stale(observed_ms, now_ms),
        }).collect())
    }

    /// Routing's view of the latest unified state, from the published cache
    /// without parsing: whether its status admits requests, when it was
    /// observed, and whether it is stale.
    pub(crate) fn unified_signal(&self, account: &AccountId, now_ms: i64) -> Option<(bool, i64, bool)> {
        self.store.quota_cache().lock().get(account).and_then(|entry| entry.unified.as_ref())
            .map(|row| (row.allowed, row.observed_ms, stale_reason(row.observed_ms, row.resets_ms, now_ms).is_some()))
    }

    /// Whether this machine's own `observation` is a header-derived reading of
    /// a fleet-shared Claude account (this-machine accounts never leave it).
    pub(crate) fn fleet_shared(&self, account: &AccountId, observation: &QuotaObservation) -> bool {
        observation.source == QuotaSource::Passive
            && self.store.get(account).is_some_and(|row| row.family == crate::provider::ProviderFamily::Anthropic
                && row.sync == crate::accounts::SecretSyncScope::Fleet)
    }

    /// Queues an accepted [`Self::fleet_shared`] observation for the server's
    /// coalescing fleet sender.
    pub(crate) fn offer_fleet(&self, account: &AccountId, observation: &QuotaObservation) {
        self.store.passive_outbox().offer(account, observation);
    }

    /// Claude's latest header-reported unified rate-limit state, with the
    /// same freshness fence as quota windows. Never synthesized.
    pub fn unified(&self, account: &AccountId, now_ms: i64) -> Result<Option<ObservedUnified>, StoreError> {
        let row = self.store.quota_cache().lock().get(account)
            .and_then(|entry| entry.unified.as_ref())
            .map(|row| (row.json.clone(), row.observed_ms));
        let Some((json, observed_ms)) = row else { return Ok(None) };
        let state: super::UnifiedRateLimit = serde_json::from_str(&json)
            .map_err(|_| invalid("Invalid stored rate-limit observation."))?;
        if json.len() > 16 * 1024 || observed_ms < 0 || !state.valid() {
            return Err(invalid("Invalid stored rate-limit observation."));
        }
        let stale_reason = stale_reason(observed_ms, state.resets_ms, now_ms);
        Ok(Some(ObservedUnified { state, observed_ms, stale: stale_reason.is_some(), stale_reason }))
    }
}

/// A unified rate-limit snapshot with its own freshness.
#[derive(Debug, Clone, PartialEq)]
pub struct ObservedUnified {
    pub state: super::UnifiedRateLimit,
    pub observed_ms: i64,
    pub stale: bool,
    pub stale_reason: Option<QuotaStaleReason>,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::{accounts::{AccountRecord, AccountState, SecretSyncScope}, auth::SecretRef, ids::MachineId, provider::{Channel, ProviderFamily}};


    #[test]
    fn absence_upserts_change_only_for_newer_observations() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let account = AccountId::new("absent");
        store.upsert(AccountRecord {
            id: account.clone(), secret: SecretRef::for_account(&account), family: ProviderFamily::OpenAi,
            channel: Channel::ApiKey { workspace_id: None }, label: "Test".into(), plan: None, state: AccountState::Ready,
            origin: MachineId::new("test"), sync: SecretSyncScope::ThisMachine, created_ms: 0, updated_ms: 0,
        }).unwrap();
        store.write_blocking(|conn| conn.execute_batch("CREATE TABLE absence_updates(n INTEGER); INSERT INTO absence_updates VALUES(0); CREATE TRIGGER count_absence_updates AFTER UPDATE ON quota_window_absence BEGIN UPDATE absence_updates SET n=n+1; END;").map_err(db)).unwrap();
        let reader = QuotaReader::new(store.clone());
        for observed_ms in [100, 100, 99, 101] {
            reader.observe_probe(&account, QuotaObservation { windows: vec![], credits: vec![], retry_after_ms: None, observed_ms, source: QuotaSource::Probe, unified: None }, vec!["5h".into()], false).unwrap();
        }
        let updates = store.read_blocking(|conn| conn.query_row("SELECT n FROM absence_updates", [], |row| row.get::<_, i64>(0)).map_err(db)).unwrap();
        assert_eq!(updates, 1);
    }

    fn fixture() -> (tempfile::TempDir, Arc<GatewayStore>, AccountId) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let account = AccountId::new("ordered");
        store.upsert(AccountRecord {
            id: account.clone(), secret: SecretRef::for_account(&account), family: ProviderFamily::OpenAi,
            channel: Channel::Subscription, label: "Test".into(), plan: None, state: AccountState::Ready,
            origin: MachineId::new("test"), sync: SecretSyncScope::ThisMachine, created_ms: 0, updated_ms: 0,
        }).unwrap();
        (dir, store, account)
    }

    // Review regression: an older observation with different values (usage,
    // reset or credits) or an older explicit absence loses to a newer one
    // accepted only in memory, both live and after reopening the store.
    #[test]
    fn older_observations_lose_to_newer_memory_only_refreshes() {
        let (dir, store, account) = fixture();
        let reader = QuotaReader::new(store.clone());
        let observe = |used: u32, reset: i64, balance: f64, at: i64| {
            reader.observe(&account, QuotaObservation {
                windows: vec![QuotaWindow { window: "primary".into(), used_bp: Some(used), resets_ms: Some(10_000_000 + reset), limit_window_seconds: Some(18_000) }],
                credits: vec![CreditBalance { label: "Credits".into(), balance: Some(balance), used: None, limit: None, unit: "credits".into(), unlimited: None, enabled: None }],
                retry_after_ms: None, observed_ms: at, source: QuotaSource::Passive,
                unified: None,
            }).unwrap();
        };
        observe(2500, 0, 5.0, 1_000);
        let revision = store.revision();
        observe(2500, 0, 5.0, 3_000);
        assert_eq!(store.revision(), revision, "the newer identical observation stays in memory");
        observe(9000, 0, 1.0, 2_000);
        observe(2500, 777, 5.0, 2_500);
        // Absence fences require probes; an older one keeps the newer window.
        reader.observe_probe(&account, QuotaObservation { windows: vec![], credits: vec![], retry_after_ms: None, observed_ms: 2_000, source: QuotaSource::Probe, unified: None }, vec!["primary".into()], false).unwrap();
        let check = |reader: &QuotaReader, observed: i64| {
            let windows = reader.windows(&account, 3_000).unwrap();
            assert_eq!(windows.len(), 1);
            assert_eq!((windows[0].window.used_bp, windows[0].window.resets_ms, windows[0].observed_ms), (Some(2500), Some(10_000_000), observed));
            assert_eq!(reader.credits(&account, 3_000).unwrap()[0].credit.balance, Some(5.0));
        };
        check(&reader, 3_000);
        drop(reader);
        drop(store);
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        check(&QuotaReader::new(store), 1_000);
    }

    // P2 regression: post-commit reloads read one account by primary key.
    #[test]
    fn per_account_reloads_are_indexed() {
        let (_dir, store, _) = fixture();
        for sql in [ACCOUNT_WINDOWS, ACCOUNT_CREDITS] {
            let plan: Vec<String> = store.read_blocking(move |conn| {
                conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).map_err(db)?
                    .query_map(["x"], |row| row.get::<_, String>(3)).map_err(db)?
                    .collect::<Result<_, _>>().map_err(db)
            }).unwrap();
            assert!(plan.iter().all(|step| step.starts_with("SEARCH")), "{sql}: {plan:?}");
        }
    }

    // Review regression: a burst of identical observations queued behind a
    // busy writer persists once; later jobs re-check the throttle when they run
    // and only advance the accepted in-memory timestamp.
    #[test]
    fn queued_identical_burst_persists_once() {
        let (_dir, store, account) = fixture();
        let reader = QuotaReader::new(store.clone());
        let observation = |at: i64| QuotaObservation {
            windows: vec![QuotaWindow { window: "primary".into(), used_bp: Some(2500), resets_ms: Some(10_000_000), limit_window_seconds: Some(18_000) }],
            credits: vec![CreditBalance { label: "Credits".into(), balance: Some(5.0), used: None, limit: None, unit: "credits".into(), unlimited: None, enabled: None }],
            retry_after_ms: None, observed_ms: at, source: QuotaSource::Passive,
            unified: None,
        };
        let history = |store: &GatewayStore| store.read_blocking(|conn| conn.query_row("SELECT count(*) FROM quota_observation_history", [], |row| row.get::<_, i64>(0)).map_err(db)).unwrap();
        // Hold the writer so the first observation and the burst all queue.
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let (started, running) = std::sync::mpsc::channel();
        let busy = store.clone();
        let blocker = std::thread::spawn(move || busy.write_blocking(move |_| { started.send(()).unwrap(); gate.recv().ok(); Ok(()) }));
        running.recv().unwrap();
        let revision = store.revision();
        let burst: Vec<_> = [1_000, 2_000, 3_000, 4_000].into_iter().map(|at| {
            let reader = reader.clone();
            let handle = std::thread::spawn(move || reader.observe(&AccountId::new("ordered"), observation(at)));
            // Enqueue in order behind the blocked writer.
            while store.queue_depth() < 1 + (at / 1_000) as usize { std::thread::yield_now(); }
            handle
        }).collect();
        release.send(()).unwrap();
        blocker.join().unwrap().unwrap();
        for handle in burst { handle.join().unwrap().unwrap(); }
        assert_eq!(store.revision(), revision + 1, "one durable write for the whole burst");
        assert_eq!(history(&store), 1);
        assert_eq!(reader.windows(&account, 4_000).unwrap()[0].observed_ms, 4_000, "accepted timestamp advanced in memory");
        assert_eq!(reader.credits(&account, 4_000).unwrap()[0].observed_ms, 4_000);
        // Past the boundary, the next identical observation persists again.
        reader.observe(&account, observation(1_000 + REFRESH_MS)).unwrap();
        assert_eq!((store.revision(), history(&store)), (revision + 2, 2));
    }

    #[test]
    fn unchanged_recovery_at_normal_probe_cadence_never_refreshes_durable_timestamps() {
        let (_dir, store, account) = fixture();
        let reader = QuotaReader::new(store.clone());
        let at = crate::pricing::feed::now_ms() - 8 * 60_000;
        let positive = super::super::RecoveryEvidence { allowed: Some(true), limit_reached: Some(false), credits_available: Some(true) };
        reader.observe_recovery(&account, positive, at, |_| Ok(Some(()))).unwrap();
        let revision = store.revision();
        for minute in 1..=6 {
            reader.observe_recovery(&account, positive, at + minute * 60_000, |_| Ok(Some(()))).unwrap();
            assert_eq!(store.revision(), revision, "unchanged positive recovery is not a timestamp heartbeat");
        }
        let id = account.to_string();
        let persisted = store.read_blocking(move |conn| conn.query_row("SELECT observed_ms FROM quota_recovery WHERE account_id=?1", [id], |row| row.get::<_, i64>(0)).map_err(db)).unwrap();
        assert_eq!(persisted, at);
        let negative = super::super::RecoveryEvidence { credits_available: Some(false), ..positive };
        reader.observe_recovery(&account, negative, at + 5 * 60_000, |_| Ok(Some(()))).unwrap();
        assert_eq!(store.revision(), revision, "older conflicting proof loses to the memory-only latest timestamp");
        reader.observe_recovery(&account, negative, at + 7 * 60_000, |_| Ok(Some(()))).unwrap();
        assert_eq!(store.revision(), revision + 1, "changed funding evidence remains durable");
    }
}
