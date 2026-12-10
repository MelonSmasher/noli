//! Shared query path for local, compacted and replicated request bundles.
//!
//! Fleet consumers implement `UsageSource` and supply bundles keyed by origin
//! instance ID. All scoping, filters and aggregation then remain unchanged.
use super::store::GatewayStore;
use super::usage_identity::UsageIdentities;
use crate::pricing::card::{db, invalid};
use crate::{ids::MachineId, store::StoreError};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, BTreeSet}, sync::Arc};

#[derive(Debug, Clone, Default)]
pub enum Machines {
    #[default]
    Fleet,
    ThisMachine,
    Only(Vec<String>),
}
#[derive(Debug, Clone)]
pub struct Query {
    pub from_ms: i64,
    pub to_ms: i64,
    pub machines: Machines,
    pub accounts: Option<Vec<String>>,
    pub models: Option<Vec<String>>,
    pub thread_id: Option<String>,
    pub component: Option<String>,
}
impl Query {
    pub fn validate(&self) -> Result<(), StoreError> {
        if self.from_ms > self.to_ms {
            return Err(invalid("The start must not follow the end."));
        }
        Ok(())
    }
    fn matches(&self, d: &RequestDimensions, local: &str) -> bool {
        let machine = match &self.machines {
            Machines::Fleet => true,
            Machines::ThisMachine => d.machine == local,
            Machines::Only(ids) => ids.contains(&d.machine),
        };
        machine
            && self
                .thread_id
                .as_ref()
                .is_none_or(|v| d.thread.as_ref() == Some(v))
            && self
                .component
                .as_ref()
                .is_none_or(|v| d.component.as_ref() == Some(v))
    }
    fn attempt(&self, d: &AttemptDimensions) -> bool {
        self.accounts
            .as_ref()
            .is_none_or(|v| v.contains(&d.account))
            && self.models.as_ref().is_none_or(|v| v.contains(&d.model))
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dimension {
    Machine,
    Project,
    Thread,
    Task,
    Account,
    Model,
    Provider,
    Component,
}
#[derive(Debug, Clone, Copy)]
pub enum Bucket {
    Hour,
    Day,
    Week,
}
impl Bucket {
    /// UTC boundaries; ISO weeks begin Monday, including before the Unix epoch.
    pub fn start(self, at: i64) -> i64 {
        let (width, offset) = match self {
            Self::Hour => (3_600_000, 0),
            Self::Day => (86_400_000, 0),
            Self::Week => (604_800_000, -259_200_000),
        };
        ((i128::from(at) - offset).div_euclid(width) * width + offset)
            .clamp(i64::MIN as i128, i64::MAX as i128) as i64
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sum {
    pub value: u64,
    pub known: u64,
    pub unknown: u64,
    pub estimated: u64,
    #[serde(default)]
    pub zero_by_contract: u64,
    #[serde(default)]
    pub not_applicable: u64,
    /// Counts of attempts with explicit final or partial usage evidence.
    #[serde(default)]
    pub complete: u64,
    #[serde(default)]
    pub partial: u64,
    /// Observations with a known amount and an unknown search-cost component.
    #[serde(default)]
    pub pricing_partial: u64,
}
impl Sum {
    fn add_counter(&mut self, counter: crate::pricing::normalize::Counter) {
        use crate::pricing::normalize::Counter;
        self.add(
            counter.value(),
            if matches!(counter, Counter::Estimated(_)) {
                "estimated"
            } else {
                "reported"
            },
        );
        self.zero_by_contract += u64::from(counter == Counter::ZeroByContract);
        self.not_applicable += u64::from(counter == Counter::NotApplicable);
    }
    fn add(&mut self, value: Option<u64>, quality: &str) {
        if let Some(v) = value {
            if let Some(sum) = self.value.checked_add(v) {
                self.value = sum;
                self.known += 1;
                if quality == "estimated" {
                    self.estimated += 1;
                }
            } else {
                self.unknown += 1;
            }
        } else {
            self.unknown += 1;
        }
    }
    fn merge(&mut self, other: &Self) {
        if let Some(v) = self.value.checked_add(other.value) {
            self.value = v;
            self.known += other.known;
        } else {
            self.unknown += other.known;
        }
        self.unknown += other.unknown;
        self.estimated += other.estimated;
        self.zero_by_contract += other.zero_by_contract;
        self.not_applicable += other.not_applicable;
        self.complete += other.complete;
        self.partial += other.partial;
        self.pricing_partial += other.pricing_partial;
    }
    pub fn value(&self) -> Option<u64> {
        (self.known > 0).then_some(self.value)
    }
    pub fn completeness(&self) -> crate::pricing::normalize::UsageCompleteness {
        use crate::pricing::normalize::UsageCompleteness;
        if self.known + self.unknown == 0 || self.complete + self.partial < self.known + self.unknown {
            UsageCompleteness::Unknown
        } else if self.partial > 0 {
            UsageCompleteness::Partial
        } else {
            UsageCompleteness::Complete
        }
    }
    fn observe_completeness(&mut self, completeness: crate::pricing::normalize::UsageCompleteness) {
        use crate::pricing::normalize::UsageCompleteness;
        self.complete += u64::from(completeness == UsageCompleteness::Complete);
        self.partial += u64::from(completeness == UsageCompleteness::Partial);
    }
    pub fn quality(&self) -> Quality {
        if self.known == 0 {
            Quality::Unknown
        } else if self.unknown > 0 || self.pricing_partial > 0 {
            Quality::Partial
        } else if self.estimated > 0 || self.zero_by_contract > 0 || self.not_applicable > 0 {
            Quality::Estimated
        } else {
            Quality::Reported
        }
    }
}
#[derive(Debug, Clone, Copy)]
pub enum Quality {
    Reported,
    Partial,
    Estimated,
    Unknown,
}
/// Retained precision; raw history can answer exact bounds at either resolution.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    #[default]
    Hour,
    Day,
}
impl Resolution {
    pub fn bucket(self) -> Bucket {
        match self {
            Self::Hour => Bucket::Hour,
            Self::Day => Bucket::Day,
        }
    }
    pub fn width(self) -> i64 {
        match self {
            Self::Hour => 3_600_000,
            Self::Day => 86_400_000,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interval {
    pub resolution: Resolution,
    pub start_ms: i64,
    pub end_ms: i64,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Totals {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval: Option<Interval>,
    pub requests: u64,
    pub attempts: u64,
    pub failures: u64,
    pub input: Sum,
    pub output: Sum,
    pub cache_read: Sum,
    pub cache_write: Sum,
    pub reasoning: Sum,
    #[serde(default)]
    pub cache_write_5m: Sum,
    #[serde(default)]
    pub cache_write_1h: Sum,
    #[serde(default)]
    pub images: Sum,
    #[serde(default)]
    pub web_search_calls: Sum,
    pub api: Sum,
    pub subscription: Sum,
    pub ttft: BTreeMap<u32, u64>,
    pub latency: BTreeMap<u32, u64>,
}
impl Totals {
    pub fn merge(&mut self, other: &Self) {
        self.requests += other.requests;
        self.attempts += other.attempts;
        self.failures += other.failures;
        self.input.merge(&other.input);
        self.output.merge(&other.output);
        self.cache_read.merge(&other.cache_read);
        self.cache_write.merge(&other.cache_write);
        self.reasoning.merge(&other.reasoning);
        self.cache_write_5m.merge(&other.cache_write_5m);
        self.cache_write_1h.merge(&other.cache_write_1h);
        self.images.merge(&other.images);
        self.web_search_calls.merge(&other.web_search_calls);
        self.api.merge(&other.api);
        self.subscription.merge(&other.subscription);
        for (k, v) in &other.ttft {
            *self.ttft.entry(histogram_bucket(*k)).or_default() += v;
        }
        for (k, v) in &other.latency {
            *self.latency.entry(histogram_bucket(*k)).or_default() += v;
        }
    }
}
pub fn median(hist: &BTreeMap<u32, u64>) -> Option<u32> {
    let n: u64 = hist.values().sum();
    if n == 0 {
        return None;
    }
    let rank = (n - 1) / 2;
    let mut seen = 0;
    for (value, count) in hist {
        seen += count;
        if seen > rank {
            return Some(*value);
        }
    }
    None
}
/// At most 34 power-of-two upper-bound bins, including zero and u32::MAX.
pub fn histogram_bucket(ms: u32) -> u32 {
    if ms == 0 {
        0
    } else {
        ms.checked_next_power_of_two().unwrap_or(u32::MAX)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RequestDimensions {
    pub machine: String,
    /// Attribution IDs can belong to a forwarded caller, not the serving machine.
    #[serde(default)]
    pub caller_machine: Option<String>,
    pub project: Option<String>,
    pub fleet_project: Option<String>,
    pub thread: Option<String>,
    pub task: Option<String>,
    pub component: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AttemptDimensions {
    pub account: String,
    pub account_label: String,
    pub provider: String,
    pub model: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttemptGroup {
    pub dimensions: AttemptDimensions,
    pub totals: Totals,
}
/// A raw request or one retained machine/account/provider/model bucket.
/// Each request is attributed exactly once, to its final attempt's group.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bundle {
    pub at_ms: i64,
    /// None for raw rows; retained rows cover the entire real UTC bucket.
    #[serde(default)]
    pub resolution: Option<Resolution>,
    pub dimensions: RequestDimensions,
    pub groups: Vec<AttemptGroup>,
}
/// One breakdown group. `key` is the raw ledger key; rows are never merged
/// by label.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BreakdownRow {
    pub key: String,
    pub label: String,
    /// Provider families (snake_case ids) of the attempts in this row.
    pub providers: BTreeSet<String>,
    pub totals: Totals,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cursor {
    pub at_ms: i64,
    pub machine_id: String,
    pub request_id: String,
}
#[derive(Debug, Clone)]
pub struct AttemptDetail {
    pub account_label: String,
    pub status: String,
    pub http_status: Option<u16>,
    pub failure: Option<super::AttemptFailure>,
    pub ttft_ms: Option<u32>,
    pub latency_ms: Option<u32>,
    pub response_id: Option<String>,
}
#[derive(Debug, Clone)]
pub struct RequestDetail {
    pub cursor: Cursor,
    pub bundle: Bundle,
    pub model: String,
    pub status: String,
    pub attempts: Vec<AttemptDetail>,
}
/// Replica storage supplies the same bundles; its implementation must exclude
/// locally-originated rows and deduplicate `(origin, attempt_id)` on ingestion.
pub trait UsageSource: Send + Sync {
    fn bundles(&self, conn: &Connection, query: &Query) -> Result<Vec<Bundle>, StoreError>;
    /// `response_ids_json` is an optional JSON array of upstream response IDs.
    /// Apply it before decoding rows so message reads do not materialize unrelated history.
    fn requests(
        &self,
        conn: &Connection,
        query: &Query,
        response_ids_json: Option<&str>,
    ) -> Result<Vec<RequestDetail>, StoreError>;
    /// Applied-frontier receipt times in the answering machine's clock.
    fn freshness(&self, _conn: &Connection) -> Result<Vec<(String, i64)>, StoreError> {
        Ok(Vec::new())
    }
    /// `Some(local)` when this source serves the replicated fleet tables, whose
    /// raw rows `usage_hour_projection` keeps for every origin; readers exclude
    /// `local`'s echo there. Such a source returns its retained rows from
    /// [`Self::rollups`] and its raw rows from [`Self::requests`].
    fn fleet_projection(&self) -> Option<&str> {
        None
    }
    /// Retained (compacted) bundles only, for sources with a fleet projection.
    fn rollups(&self, _conn: &Connection, _query: &Query) -> Result<Vec<Bundle>, StoreError> {
        Ok(Vec::new())
    }
}
pub type OverviewWithAccounts = (
    Totals,
    Vec<BreakdownRow>,
    Vec<(String, Option<i64>, bool)>,
);

/// Thread totals changed after a cursor, oldest change first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadChanges {
    /// Pass to the next [`UsageReader::thread_changes`] call.
    pub cursor: i64,
    /// Current totals per changed thread; `None` means the total was removed.
    pub changed: Vec<(String, Option<Totals>)>,
}

#[derive(Clone)]
pub struct UsageReader {
    store: Arc<GatewayStore>,
    local: MachineId,
    sources: Vec<Arc<dyn UsageSource>>,
}
impl std::fmt::Debug for UsageReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UsageReader")
            .field("local", &self.local)
            .finish_non_exhaustive()
    }
}
impl UsageReader {
    pub fn new(store: Arc<GatewayStore>, local: MachineId) -> Self {
        Self {
            store,
            local,
            sources: vec![],
        }
    }
    pub fn with_source(mut self, source: Arc<dyn UsageSource>) -> Self {
        self.sources.push(source);
        self
    }
    /// Whole clean hours come from the hourly projection, whose bundles carry
    /// no thread or task attribution; thread-filtered queries, `requests` and
    /// thread or task breakdowns read raw rows for that detail.
    pub fn bundles(&self, query: Query) -> Result<Vec<Bundle>, StoreError> {
        self.query_bundles(query, true).map(|(bundles, _)| bundles)
    }
    fn query_bundles(&self, query: Query, projected: bool) -> Result<(Vec<Bundle>, Interval), StoreError> {
        query.validate()?;
        let sources = self.sources.clone();
        let local = self.local.clone();
        self.store.read_blocking(move |conn| {
            // One snapshot for the projection, its dirty hours and raw edges.
            let tx = conn.unchecked_transaction().map_err(db)?;
            let conn = &*tx;
            let mut identities = UsageIdentities::default();
            let mut query = query;
            identities.query(conn, &mut query)?;
            // Thread and component queries seek their own indexed raw rows.
            let project = projected && query.thread_id.is_none() && query.component.is_none();
            let mut answered = query.clone();
            let mut resolution = Resolution::Hour;
            let mut scope = query.clone();
            scope.thread_id = None;
            scope.component = None;
            loop {
                let mut out = range_bundles(conn, &answered, &sources, project)?;
                // Sum overflow is order-dependent and projected groups change
                // the merge order; read raw if any counter could overflow.
                if project && may_overflow(&out) {
                    out = range_bundles(conn, &answered, &sources, false)?;
                }
                let mut retained = None;
                for b in &mut out {
                    for group in &mut b.groups {
                        identities.apply(conn, &mut group.dimensions)?;
                    }
                    b.groups.retain(|g| answered.attempt(&g.dimensions));
                    if !b.groups.is_empty()
                        && scope.matches(&b.dimensions, local.as_str())
                        && let Some(r) = b.resolution
                    {
                        if query.thread_id.is_some() || query.component.is_some() {
                            return Err(StoreError::UsageDetailExpired);
                        }
                        retained = Some(retained.map_or(r, |old: Resolution| old.max(r)));
                    }
                }
                if let Some(r) = retained {
                    resolution = resolution.max(r);
                    let bucket = resolution.bucket();
                    let start = bucket.start(answered.from_ms);
                    let end = bucket
                        .start(answered.to_ms.saturating_sub(1))
                        .saturating_add(resolution.width());
                    if start != answered.from_ms || end != answered.to_ms {
                        answered.from_ms = start;
                        answered.to_ms = end;
                        continue;
                    }
                }
                out.retain(|b| {
                    answered.matches(&b.dimensions, local.as_str()) && !b.groups.is_empty()
                });
                return Ok((
                    out,
                    Interval {
                        resolution,
                        start_ms: answered.from_ms,
                        end_ms: answered.to_ms,
                    },
                ));
            }
        })
    }
    pub fn overview(&self, query: Query) -> Result<Totals, StoreError> {
        let (bundles, interval) = self.query_bundles(query, true)?;
        let mut out = Totals {
            interval: Some(interval),
            ..Default::default()
        };
        for b in bundles {
            out.merge(&bundle_totals(&b));
        }
        Ok(out)
    }
    /// Resolve retention bounds and load bundles once for the overview RPC.
    pub fn overview_with_accounts(&self, query: Query) -> Result<OverviewWithAccounts, StoreError> {
        let (bundles, interval) = self.query_bundles(query.clone(), true)?;
        let mut totals = Totals {
            interval: Some(interval),
            ..Default::default()
        };
        for bundle in &bundles {
            totals.merge(&bundle_totals(bundle));
        }
        let accounts = breakdown_bundles(&bundles, interval, Dimension::Account, 10_000)?;
        let freshness = self.bundle_freshness(query, bundles)?;
        Ok((totals, accounts, freshness))
    }
    pub fn breakdown(
        &self,
        query: Query,
        by: Dimension,
        limit: u32,
    ) -> Result<Vec<BreakdownRow>, StoreError> {
        // The projection keeps no thread or task attribution.
        let (bundles, interval) = self.query_bundles(query, !matches!(by, Dimension::Thread | Dimension::Task))?;
        breakdown_bundles(&bundles, interval, by, limit)
    }
    pub fn series(&self, query: Query, bucket: Bucket) -> Result<Vec<(i64, Totals)>, StoreError> {
        let (bundles, interval) = self.query_bundles(query, true)?;
        let bucket = if interval.resolution == Resolution::Day && matches!(bucket, Bucket::Hour) {
            Bucket::Day
        } else {
            bucket
        };
        let (resolution, width) = match bucket {
            Bucket::Hour => (Resolution::Hour, 3_600_000),
            Bucket::Day => (Resolution::Day, 86_400_000),
            Bucket::Week => (Resolution::Day, 604_800_000),
        };
        let mut out: BTreeMap<i64, Totals> = BTreeMap::new();
        for b in bundles {
            let start = bucket.start(b.at_ms);
            let totals = out.entry(start).or_insert_with(|| Totals {
                interval: Some(Interval {
                    resolution,
                    start_ms: start.max(interval.start_ms),
                    end_ms: start.saturating_add(width).min(interval.end_ms),
                }),
                ..Default::default()
            });
            totals.merge(&bundle_totals(&b));
        }
        Ok(out.into_iter().collect())
    }
    pub fn requests(
        &self,
        query: Query,
        before: Option<Cursor>,
        limit: u32,
    ) -> Result<(Vec<RequestDetail>, Option<Cursor>), StoreError> {
        query.validate()?;
        if limit > 200 {
            return Err(invalid("Request pages cannot exceed 200 rows."));
        }
        if limit == 0 {
            return Ok((vec![], None));
        }
        let local = self.local.clone();
        let sources = self.sources.clone();
        self.store.read_blocking(move |conn| {
            let mut identities = UsageIdentities::default();
            let mut query = query;
            identities.query(conn, &mut query)?;
            let mut rows = load_requests(conn, &query, None)?;
            for source in sources {
                rows.extend(source.requests(conn, &query, None)?);
            }
            for row in &mut rows {
                for group in &mut row.bundle.groups {
                    identities.apply(conn, &mut group.dimensions)?;
                }
                for (attempt, group) in row.attempts.iter_mut().zip(&row.bundle.groups) {
                    attempt.account_label.clone_from(&group.dimensions.account_label);
                }
            }
            rows.retain_mut(|r| {
                if !query.matches(&r.bundle.dimensions, local.as_str())
                    || before.as_ref().is_some_and(|c| r.cursor >= *c)
                {
                    return false;
                }
                let final_matches = r.bundle.groups.last()
                    .is_some_and(|group| query.attempt(&group.dimensions));
                let mut index = 0;
                r.attempts.retain(|_| {
                    let keep = r.bundle.groups.get(index)
                        .is_some_and(|group| query.attempt(&group.dimensions));
                    index += 1;
                    keep
                });
                r.bundle.groups.retain(|group| query.attempt(&group.dimensions));
                let Some(last) = r.bundle.groups.last() else {
                    return false;
                };
                // Keep the request's resolved model when its final attempt is
                // visible; otherwise name the last attempt within this scope.
                if !final_matches {
                    r.model.clone_from(&last.dimensions.model);
                }
                true
            });
            rows.sort_by(|a, b| b.cursor.cmp(&a.cursor));
            let more = rows.len() > limit as usize;
            rows.truncate(limit as usize);
            let next = if more {
                rows.last().map(|r| r.cursor.clone())
            } else {
                None
            };
            Ok((rows, next))
        })
    }
    pub fn messages(
        &self,
        thread: String,
        mut response_ids: Vec<String>,
    ) -> Result<Vec<(String, String, Totals)>, StoreError> {
        if response_ids.is_empty() {
            return Ok(Vec::new());
        }
        response_ids.sort_unstable();
        response_ids.dedup();
        let response_ids_json = serde_json::to_string(&response_ids).map_err(db)?;
        let local = self.local.clone();
        let sources = self.sources.clone();
        self.store.read_blocking(move |conn| {
            let mut out: BTreeMap<String, (String, Totals)> = BTreeMap::new();
            for r in caller_requests(
                conn,
                local.as_str(),
                &sources,
                Some(thread),
                Some(&response_ids_json),
            )? {
                for (detail, group) in r.attempts.iter().zip(&r.bundle.groups) {
                    if let Some(id) = detail
                        .response_id
                        .as_ref()
                        .filter(|id| response_ids.binary_search(id).is_ok())
                    {
                        let entry = out
                            .entry(id.clone())
                            .or_insert_with(|| (group.dimensions.model.clone(), Totals::default()));
                        entry.1.merge(&group.totals);
                        entry.1.requests = 1;
                    }
                }
            }
            Ok(out
                .into_iter()
                .map(|(id, (model, totals))| (id, model, totals))
                .collect())
        })
    }
    /// Install this machine's identity and backfill once, atomically on the writer.
    /// Call during startup before subscribing to usage revisions. Retained caller
    /// contributions are permanent: raw retention never subtracts thread totals.
    pub fn initialize(&self) -> Result<(), StoreError> {
        let local = self.local.to_string();
        self.store
            .write_blocking(move |conn| initialize_projection(conn, &local))
    }
    /// Refolds at most `limit` dirty hours that end at or before `before_ms`
    /// into `usage_hour_projection`. The hours are computed on a reader
    /// snapshot; the writer only applies the resulting group rows, for hours
    /// whose dirty generation is unchanged, so a dense hour never occupies the
    /// writer and a racing write keeps its hour dirty. Hours still open keep
    /// being written; readers compute them from raw rows until they close.
    /// Unchanged groups are not rewritten, and when no closed hour is dirty
    /// the writer is not used at all.
    pub fn refold(&self, limit: u32, before_ms: i64) -> Result<Refold, StoreError> {
        self.refold_observed(limit, before_ms, || {}, || {})
    }
    /// Test seam: [`Self::refold`], observing the reader snapshot before
    /// aggregation, then the completed plans before the writer commits them.
    #[doc(hidden)]
    pub fn refold_observed(&self, limit: u32, before_ms: i64, during_read: impl FnOnce(), before_commit: impl FnOnce()) -> Result<Refold, StoreError> {
        let cutoff = before_ms.saturating_sub(HOUR_MS);
        let (plans, open) = self.store.read_blocking(move |conn| plan_refold(conn, limit, cutoff, during_read))?;
        if plans.is_empty() {
            return Ok(Refold { hours: 0, open });
        }
        before_commit();
        self.store.write_blocking(move |conn| commit_refold(conn, plans, cutoff))
    }
    /// Totals per thread this machine's callers sent, wherever each request ran.
    pub fn threads(&self) -> Result<BTreeMap<String, Totals>, StoreError> {
        self.store.read_blocking(|conn| {
            let mut stmt = conn
                .prepare("SELECT thread_id,totals_json FROM usage_thread_totals ORDER BY thread_id")
                .map_err(db)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(db)?;
            rows.map(|row| {
                let (thread, json) = row.map_err(db)?;
                Ok((thread, serde_json::from_str(&json).map_err(db)?))
            })
            .collect()
        })
    }
    /// Thread totals changed after `after`, from the changed-thread cursor the
    /// projection maintains in each write transaction. `after = 0` returns
    /// every thread ever totalled; pass the returned cursor next time. Costs
    /// O(changed threads), never a scan of all thread totals.
    pub fn thread_changes(&self, after: i64) -> Result<ThreadChanges, StoreError> {
        self.store.read_blocking(move |conn| {
            let mut stmt = conn
                .prepare("SELECT c.thread_id,c.seq,t.totals_json FROM usage_thread_changes c LEFT JOIN usage_thread_totals t ON t.thread_id=c.thread_id WHERE c.seq>?1 ORDER BY c.seq")
                .map_err(db)?;
            let rows = stmt
                .query_map([after], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, Option<String>>(2)?))
                })
                .map_err(db)?;
            let mut changes = ThreadChanges { cursor: after, changed: Vec::new() };
            for row in rows {
                let (thread, seq, json) = row.map_err(db)?;
                let totals = json
                    .map(|json| serde_json::from_str(&json).map_err(db))
                    .transpose()?;
                changes.cursor = seq;
                changes.changed.push((thread, totals));
            }
            Ok(changes)
        })
    }
    pub fn freshness(&self, query: Query) -> Result<Vec<(String, Option<i64>, bool)>, StoreError> {
        let bundles = self.bundles(query.clone())?;
        self.bundle_freshness(query, bundles)
    }
    fn bundle_freshness(
        &self,
        query: Query,
        bundles: Vec<Bundle>,
    ) -> Result<Vec<(String, Option<i64>, bool)>, StoreError> {
        let mut out: BTreeMap<String, i64> = BTreeMap::new();
        for b in bundles {
            out.entry(b.dimensions.machine)
                .and_modify(|at| *at = (*at).max(b.at_ms))
                .or_insert(b.at_ms);
        }
        let sources = self.sources.clone();
        let local = self.local.to_string();
        self.store.read_blocking(move |conn| {
            for source in sources {
                for (machine, at) in source.freshness(conn)? {
                    let included = match &query.machines {
                        Machines::Fleet => true,
                        Machines::ThisMachine => machine == local,
                        Machines::Only(ids) => ids.contains(&machine),
                    };
                    if included {
                        out.insert(machine, at);
                    }
                }
            }
            Ok(out
                .into_iter()
                .map(|(machine, at)| {
                    let current = machine == local;
                    (machine, Some(at), current)
                })
                .collect())
        })
    }
}
fn breakdown_bundles(
    bundles: &[Bundle],
    interval: Interval,
    by: Dimension,
    limit: u32,
) -> Result<Vec<BreakdownRow>, StoreError> {
    if matches!(
        by,
        Dimension::Project | Dimension::Thread | Dimension::Task | Dimension::Component
    ) && bundles.iter().any(|b| b.resolution.is_some())
    {
        return Err(StoreError::UsageDetailExpired);
    }
    type Group = (String, BTreeSet<String>, Totals);
    let mut out: BTreeMap<String, Group> = BTreeMap::new();
    for b in bundles {
        let mut per_request: BTreeMap<String, Group> = BTreeMap::new();
        for g in &b.groups {
            let (key, label) = dimension(&b.dimensions, &g.dimensions, by);
            let entry = per_request
                .entry(key)
                .or_insert_with(|| (label, BTreeSet::new(), Totals::default()));
            entry.2.merge(&g.totals);
            // Undispatched requests have no provider.
            let provider = &g.dimensions.provider;
            if !provider.is_empty() && !entry.1.contains(provider) {
                entry.1.insert(provider.clone());
            }
        }
        for (key, (label, providers, totals)) in per_request {
            let entry = out
                .entry(key)
                .or_insert_with(|| (label, BTreeSet::new(), Totals::default()));
            entry.1.extend(providers);
            entry.2.merge(&totals);
        }
    }
    let mut out = out
        .into_iter()
        .map(|(key, (label, providers, mut totals))| {
            totals.interval = Some(interval);
            BreakdownRow { key, label, providers, totals }
        })
        .collect::<Vec<_>>();
    out.sort_by(|a, b| b.totals.requests.cmp(&a.totals.requests).then_with(|| a.key.cmp(&b.key)));
    out.truncate(limit.min(10_000) as usize);
    Ok(out)
}

const HOUR_MS: i64 = 3_600_000;

/// Outcome of one [`UsageReader::refold`] pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Refold {
    /// Dirty hours refolded by this pass.
    pub hours: usize,
    /// Whether dirty hours that had not closed by `before_ms` remain.
    pub open: bool,
}

/// Every dimension a usage query filters or groups on except thread and task,
/// whose cardinality would make the projection as large as the raw rows; those
/// views read raw rows. The label is `None` for dispatched local attempts:
/// like raw reads, their account label comes from `accounts` at read time, so
/// renames apply at once.
type ProjectionKey = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
    String,
    String,
);

fn projection_key(
    d: &RequestDimensions,
    a: &AttemptDimensions,
    label: Option<&str>,
) -> Result<String, StoreError> {
    serde_json::to_string(&(
        &d.machine,
        &d.caller_machine,
        &d.project,
        &d.fleet_project,
        &d.component,
        &a.account,
        label,
        &a.provider,
        &a.model,
    ))
    .map_err(db)
}

/// Bundles for `q`: retained rollups, then raw usage. With `project`, whole
/// clean hours come from `usage_hour_projection` and only partial edge hours
/// and dirty hours are decoded from raw rows (#286), so a Metrics read costs
/// O(hours x groups + changed hours), not O(requests in the range).
fn range_bundles(
    conn: &Connection,
    q: &Query,
    sources: &[Arc<dyn UsageSource>],
    project: bool,
) -> Result<Vec<Bundle>, StoreError> {
    let mut out = load_rollups(conn, q, false)?;
    let mut raw = vec![(q.from_ms, q.to_ms)];
    if project {
        let start = Bucket::Hour.start(q.from_ms);
        let first = if start == q.from_ms { start } else { start.saturating_add(HOUR_MS) };
        let end = Bucket::Hour.start(q.to_ms);
        if first < end {
            raw = projected_bundles(conn, first, end, sources, &mut out)?;
            raw.push((q.from_ms, first));
            raw.push((end, q.to_ms));
        }
    }
    for (from_ms, to_ms) in raw {
        if from_ms >= to_ms {
            continue;
        }
        let range = Query { from_ms, to_ms, ..q.clone() };
        out.extend(load_requests(conn, &range, None)?.into_iter().map(|r| r.bundle));
        if project {
            for source in sources.iter().filter(|s| s.fleet_projection().is_some()) {
                out.extend(source.requests(conn, &range, None)?.into_iter().map(|r| r.bundle));
            }
        }
    }
    for source in sources {
        if project && source.fleet_projection().is_some() {
            out.extend(source.rollups(conn, q)?);
        } else {
            out.extend(source.bundles(conn, q)?);
        }
    }
    Ok(out)
}

/// Pushes the clean projected hours in `[first, end)` and returns the hours
/// there that must be read raw (dirty, or marked raw after an overflow) as
/// ranges, adjacent hours merged.
fn projected_bundles(
    conn: &Connection,
    first: i64,
    end: i64,
    sources: &[Arc<dyn UsageSource>],
    out: &mut Vec<Bundle>,
) -> Result<Vec<(i64, i64)>, StoreError> {
    let mut dirty = Vec::new();
    for sql in [
        "SELECT hour_ms FROM usage_hour_dirty WHERE hour_ms>=?1 AND hour_ms<?2 ORDER BY hour_ms",
        "SELECT hour_ms FROM usage_hour_raw WHERE hour_ms>=?1 AND hour_ms<?2 ORDER BY hour_ms",
    ] {
        let mut stmt = conn.prepare_cached(sql).map_err(db)?;
        for hour in stmt.query_map(params![first, end], |r| r.get::<_, i64>(0)).map_err(db)? {
            dirty.push(hour.map_err(db)?);
        }
    }
    dirty.sort_unstable();
    dirty.dedup();
    let fleet: Vec<&str> = sources.iter().filter_map(|s| s.fleet_projection()).collect();
    let mut labels: BTreeMap<String, String> = BTreeMap::new();
    let mut stmt = conn
        .prepare_cached("SELECT hour_ms,fleet,machine,key,totals,last_ms FROM usage_hour_projection WHERE hour_ms>=?1 AND hour_ms<?2")
        .map_err(db)?;
    let mut rows = stmt.query(params![first, end]).map_err(db)?;
    while let Some(row) = rows.next().map_err(db)? {
        let hour: i64 = row.get(0).map_err(db)?;
        if dirty.binary_search(&hour).is_ok() {
            continue;
        }
        // Each fleet source answers for every origin but its own (its echo).
        let copies = if row.get::<_, bool>(1).map_err(db)? {
            let machine = row.get_ref(2).map_err(db)?.as_str().map_err(db)?;
            fleet.iter().filter(|local| **local != machine).count()
        } else {
            1
        };
        if copies == 0 {
            continue;
        }
        let (machine, caller_machine, project, fleet_project, component, account, label, provider, model): ProjectionKey =
            serde_json::from_str(row.get_ref(3).map_err(db)?.as_str().map_err(db)?).map_err(db)?;
        let account_label = match label {
            Some(label) => label,
            None => match labels.get(&account) {
                Some(label) => label.clone(),
                None => {
                    let label = conn
                        .prepare_cached("SELECT label FROM accounts WHERE id=?1")
                        .map_err(db)?
                        .query_row([&account], |r| r.get::<_, Option<String>>(0))
                        .optional()
                        .map_err(db)?
                        .flatten()
                        .unwrap_or_else(|| "Removed account".into());
                    labels.insert(account.clone(), label.clone());
                    label
                }
            },
        };
        let bundle = Bundle {
            at_ms: row.get(5).map_err(db)?,
            resolution: None,
            dimensions: RequestDimensions { machine, caller_machine, project, fleet_project, thread: None, task: None, component },
            groups: vec![AttemptGroup {
                dimensions: AttemptDimensions { account, account_label, provider, model },
                totals: serde_json::from_str(row.get_ref(4).map_err(db)?.as_str().map_err(db)?).map_err(db)?,
            }],
        };
        for _ in 1..copies {
            out.push(bundle.clone());
        }
        out.push(bundle);
    }
    let mut ranges: Vec<(i64, i64)> = Vec::new();
    for hour in dirty {
        let next = hour.saturating_add(HOUR_MS);
        match ranges.last_mut() {
            Some(last) if last.1 == hour => last.1 = next,
            _ => ranges.push((hour, next)),
        }
    }
    Ok(ranges)
}

type ProjectedGroups = BTreeMap<(bool, String), (String, Totals, i64)>;

/// Adds `request` to its groups; true if a group counter overflowed.
fn project_request(
    groups: &mut ProjectedGroups,
    fleet: bool,
    request: &RequestDetail,
) -> Result<bool, StoreError> {
    // Local labels are resolved at read time, except an undispatched request's.
    let keep_label = fleet || request.attempts.is_empty();
    let mut overflowed = false;
    for group in &request.bundle.groups {
        let label = keep_label.then_some(group.dimensions.account_label.as_str());
        let key = projection_key(&request.bundle.dimensions, &group.dimensions, label)?;
        let entry = groups
            .entry((fleet, key))
            .or_insert_with(|| (request.bundle.dimensions.machine.clone(), Totals::default(), i64::MIN));
        overflowed |= merge_projection_totals(&mut entry.1, &group.totals);
        entry.2 = entry.2.max(request.bundle.at_ms);
    }
    Ok(overflowed)
}

/// Whether summing every counter of `bundles` could overflow. When it cannot,
/// no merge order overflows, so projected and raw reads are identical.
fn may_overflow(bundles: &[Bundle]) -> bool {
    let mut sums = [0u128; 11];
    for totals in bundles.iter().flat_map(|b| &b.groups).map(|g| &g.totals) {
        let counters = [
            &totals.input, &totals.output, &totals.cache_read, &totals.cache_write, &totals.reasoning,
            &totals.cache_write_5m, &totals.cache_write_1h, &totals.images, &totals.web_search_calls,
            &totals.api, &totals.subscription,
        ];
        for (sum, counter) in sums.iter_mut().zip(counters) {
            *sum += u128::from(counter.value);
        }
    }
    sums.iter().any(|sum| *sum > u128::from(u64::MAX))
}

/// One dirty hour computed on a reader snapshot, applied only if its dirty
/// generation is unchanged when the writer commits.
struct HourPlan {
    hour: i64,
    generation: i64,
    /// A group sum overflowed: drop the hour's rows and mark it raw.
    overflowed: bool,
    deletes: Vec<(bool, String)>,
    upserts: Vec<(bool, String, String, String, i64)>,
}

fn plan_refold(conn: &Connection, limit: u32, cutoff: i64, during_read: impl FnOnce()) -> Result<(Vec<HourPlan>, bool), StoreError> {
    let tx = conn.unchecked_transaction().map_err(db)?;
    let hours = tx
        .prepare_cached("SELECT hour_ms,generation FROM usage_hour_dirty WHERE hour_ms<=?1 ORDER BY hour_ms LIMIT ?2")
        .map_err(db)?
        .query_map(params![cutoff, limit], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
        .map_err(db)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db)?;
    let open = tx
        .query_row("SELECT EXISTS(SELECT 1 FROM usage_hour_dirty WHERE hour_ms>?1)", [cutoff], |r| r.get(0))
        .map_err(db)?;
    during_read();
    let mut plans = Vec::with_capacity(hours.len());
    for (hour, generation) in hours {
        let q = Query {
            from_ms: hour,
            to_ms: hour.saturating_add(HOUR_MS),
            machines: Machines::Fleet,
            accounts: None,
            models: None,
            thread_id: None,
            component: None,
        };
        let mut groups = ProjectedGroups::new();
        let mut overflowed = false;
        for request in load_requests(&tx, &q, None)? {
            overflowed |= project_request(&mut groups, false, &request)?;
        }
        for request in crate::replica::usage::load_requests(&tx, &q, None, None, None)? {
            overflowed |= project_request(&mut groups, true, &request)?;
        }
        if overflowed {
            groups.clear();
        }
        let old = tx
            .prepare_cached("SELECT fleet,key,machine,totals,last_ms FROM usage_hour_projection WHERE hour_ms=?1")
            .map_err(db)?
            .query_map([hour], |r| Ok(((r.get::<_, bool>(0)?, r.get::<_, String>(1)?), (r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?))))
            .map_err(db)?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()
            .map_err(db)?;
        let deletes = old.keys().filter(|key| !groups.contains_key(*key)).cloned().collect();
        let mut upserts = Vec::new();
        for ((fleet, key), (machine, totals, last_ms)) in groups {
            let totals = serde_json::to_string(&totals).map_err(db)?;
            if !old.get(&(fleet, key.clone())).is_some_and(|row| row.0 == machine && row.1 == totals && row.2 == last_ms) {
                upserts.push((fleet, key, machine, totals, last_ms));
            }
        }
        plans.push(HourPlan { hour, generation, overflowed, deletes, upserts });
    }
    Ok((plans, open))
}

fn commit_refold(conn: &mut Connection, plans: Vec<HourPlan>, cutoff: i64) -> Result<Refold, StoreError> {
    let tx = conn.transaction().map_err(db)?;
    let mut hours = 0;
    for plan in plans {
        let generation: Option<i64> = tx
            .query_row("SELECT generation FROM usage_hour_dirty WHERE hour_ms=?1", [plan.hour], |r| r.get(0))
            .optional()
            .map_err(db)?;
        // Written since the snapshot, or already refolded: the next pass sees it.
        if generation != Some(plan.generation) {
            continue;
        }
        for (fleet, key) in plan.deletes {
            tx.execute("DELETE FROM usage_hour_projection WHERE hour_ms=?1 AND fleet=?2 AND key=?3", params![plan.hour, fleet, key])
                .map_err(db)?;
        }
        for (fleet, key, machine, totals, last_ms) in plan.upserts {
            tx.execute(
                "INSERT INTO usage_hour_projection(hour_ms,fleet,machine,key,totals,last_ms) VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(hour_ms,fleet,key) DO UPDATE SET machine=excluded.machine,totals=excluded.totals,last_ms=excluded.last_ms",
                params![plan.hour, fleet, machine, key, totals, last_ms],
            )
            .map_err(db)?;
        }
        if plan.overflowed {
            tx.execute("INSERT INTO usage_hour_raw(hour_ms) VALUES (?1) ON CONFLICT(hour_ms) DO NOTHING", [plan.hour]).map_err(db)?;
        } else {
            tx.execute("DELETE FROM usage_hour_raw WHERE hour_ms=?1", [plan.hour]).map_err(db)?;
        }
        tx.execute("DELETE FROM usage_hour_dirty WHERE hour_ms=?1", [plan.hour]).map_err(db)?;
        hours += 1;
    }
    let open = tx
        .query_row("SELECT EXISTS(SELECT 1 FROM usage_hour_dirty WHERE hour_ms>?1)", [cutoff], |r| r.get(0))
        .map_err(db)?;
    tx.commit().map_err(db)?;
    Ok(Refold { hours, open })
}

fn projection_query() -> Query {
    Query {
        from_ms: i64::MIN,
        to_ms: i64::MAX,
        machines: Machines::Fleet,
        accounts: None,
        models: None,
        thread_id: None,
        component: None,
    }
}

fn initialize_projection(conn: &mut Connection, local: &str) -> Result<(), StoreError> {
    let tx = conn.transaction().map_err(db)?;
    let installed: Option<String> = tx
        .query_row(
            "SELECT local_machine FROM usage_projection_meta WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(db)?;
    if installed.as_deref() == Some(local) {
        return Ok(());
    }
    tx.execute("DELETE FROM usage_caller_requests", [])
        .map_err(db)?;
    tx.execute("DELETE FROM usage_thread_totals", [])
        .map_err(db)?;
    let q = projection_query();
    let mut rows = load_requests(&tx, &q, None)?
        .into_iter()
        .map(|r| (r, true))
        .collect::<Vec<_>>();
    rows.extend(
        crate::replica::usage::load_requests(&tx, &q, Some(local), None, None)?
            .into_iter()
            .map(|r| (r, false)),
    );
    let mut seen = std::collections::BTreeSet::new();
    let mut threads: BTreeMap<String, (Totals, bool)> = BTreeMap::new();
    for (request, local_ledger) in rows {
        let dimensions = &request.bundle.dimensions;
        if dimensions
            .caller_machine
            .as_deref()
            .unwrap_or(&dimensions.machine)
            != local
            || !q.matches(dimensions, local)
            || !seen.insert(request.cursor.request_id.clone())
        {
            continue;
        }
        let totals = bundle_totals(&request.bundle);
        save_projection(&tx, &request, local_ledger, &totals)?;
        if let Some(thread) = request.bundle.dimensions.thread {
            let entry = threads.entry(thread).or_default();
            entry.1 |= merge_projection_totals(&mut entry.0, &totals);
        }
    }
    for (thread, (totals, overflowed)) in threads {
        save_thread(&tx, &thread, &totals, overflowed)?;
    }
    tx.execute("INSERT INTO usage_projection_meta(singleton,local_machine) VALUES (1,?1) ON CONFLICT(singleton) DO UPDATE SET local_machine=excluded.local_machine", [local]).map_err(db)?;
    crate::replica::compaction::restore_callers(&tx,local).map_err(|_|invalid("Invalid checkpoint caller contributions."))?;
    tx.commit().map_err(db)
}

fn save_projection(
    conn: &Connection,
    request: &RequestDetail,
    local_ledger: bool,
    totals: &Totals,
) -> Result<usize, StoreError> {
    conn.execute("INSERT INTO usage_caller_requests(request_id,thread_id,origin,local_ledger,created_ms,totals_json) VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(request_id) DO UPDATE SET thread_id=excluded.thread_id,origin=excluded.origin,local_ledger=excluded.local_ledger,created_ms=excluded.created_ms,totals_json=excluded.totals_json WHERE thread_id IS NOT excluded.thread_id OR origin<>excluded.origin OR local_ledger<>excluded.local_ledger OR created_ms<>excluded.created_ms OR totals_json<>excluded.totals_json", params![request.cursor.request_id, request.bundle.dimensions.thread, request.cursor.machine_id, local_ledger, request.cursor.at_ms, serde_json::to_string(totals).map_err(db)?]).map_err(db)
}

struct CallerContribution {
    thread: Option<String>,
    origin: String,
    local_ledger: bool,
    totals_json: String,
}

/// Refresh one request inside its write transaction. A retained contribution is
/// never removed merely because its raw request was compacted. Local rows win
/// over fleet rows; otherwise the first fleet origin wins, matching full loads.
pub(crate) fn refresh_caller_request(conn: &Connection, id: &str) -> Result<(), StoreError> {
    let local: Option<String> = conn
        .query_row(
            "SELECT local_machine FROM usage_projection_meta WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(db)?;
    let Some(local) = local else {
        return Ok(());
    };
    let old: Option<CallerContribution> = conn.query_row("SELECT thread_id,origin,local_ledger,totals_json FROM usage_caller_requests WHERE request_id=?1", [id], |row| Ok(CallerContribution { thread:row.get(0)?, origin:row.get(1)?, local_ledger:row.get(2)?, totals_json:row.get(3)? })).optional().map_err(db)?;
    let q = projection_query();
    let mut winner = load_requests_matching(conn, &q, None, Some(id))?
        .into_iter()
        .find(|r| {
            r.bundle
                .dimensions
                .caller_machine
                .as_deref()
                .unwrap_or(&r.bundle.dimensions.machine)
                == local
        })
        .map(|r| (r, true));
    if winner.is_none() {
        winner = crate::replica::usage::load_caller_request(conn, &local, id)?
            .into_iter()
            .next()
            .map(|r| (r, false));
    }
    let retained = if let Some(old) = &old
        && winner.as_ref().is_none_or(|(request, local_ledger)|
            (old.local_ledger && !local_ledger)
                || (old.local_ledger == *local_ledger && old.origin < request.cursor.machine_id))
    {
        let present: bool = if old.local_ledger {
            conn.query_row("SELECT EXISTS(SELECT 1 FROM requests WHERE id=?1)", [id], |row| row.get(0)).map_err(db)?
        } else {
            conn.query_row("SELECT EXISTS(SELECT 1 FROM fleet_attempts WHERE origin=?1 AND usage_request_id=?2) OR EXISTS(SELECT 1 FROM fleet_requests WHERE origin=?1 AND request_id=?2 AND compacted=0)", params![old.origin, id], |row| row.get(0)).map_err(db)?
        };
        !present
    } else { false };
    let Some((request, local_ledger)) = winner else {
        if !retained && let Some(old) = old {
            conn.execute("DELETE FROM usage_caller_requests WHERE request_id=?1", [id]).map_err(db)?;
            if let Some(thread) = old.thread {
                let totals = serde_json::from_str(&old.totals_json).map_err(db)?;
                update_thread(conn, &thread, Some(&totals), None)?;
            }
        }
        return Ok(());
    };
    if retained { return Ok(()); }
    let totals = bundle_totals(&request.bundle);
    if save_projection(conn, &request, local_ledger, &totals)? == 0 {
        return Ok(());
    }
    let old_totals = old
        .as_ref()
        .map(|old| serde_json::from_str::<Totals>(&old.totals_json).map_err(db))
        .transpose()?;
    let mut affected = std::collections::BTreeSet::new();
    if let Some(thread) = old.as_ref().and_then(|old| old.thread.as_ref()) {
        affected.insert(thread);
    }
    if let Some(thread) = &request.bundle.dimensions.thread {
        affected.insert(thread);
    }
    for thread in affected {
        let subtract = old
            .as_ref()
            .filter(|old| old.thread.as_ref() == Some(thread))
            .and(old_totals.as_ref());
        let add = (request.bundle.dimensions.thread.as_ref() == Some(thread)).then_some(&totals);
        update_thread(conn, thread, subtract, add)?;
    }
    Ok(())
}

pub(crate) fn refresh_thread(conn: &Connection, thread: &str) -> Result<(), StoreError> {
    let mut statement = conn.prepare("SELECT totals_json FROM usage_caller_requests WHERE thread_id=?1 ORDER BY local_ledger DESC,CASE WHEN local_ledger=1 THEN created_ms END,CASE WHEN local_ledger=0 THEN origin END,request_id").map_err(db)?;
    let rows = statement
        .query_map([thread], |row| row.get::<_, String>(0))
        .map_err(db)?;
    let mut totals = Totals::default();
    let mut overflowed = false;
    for row in rows {
        overflowed |= merge_projection_totals(
            &mut totals,
            &serde_json::from_str::<Totals>(&row.map_err(db)?).map_err(db)?,
        );
    }
    save_thread(conn, thread, &totals, overflowed)?;
    Ok(())
}

fn save_thread(
    conn: &Connection,
    thread: &str,
    totals: &Totals,
    overflowed: bool,
) -> Result<(), StoreError> {
    if totals.requests == 0 {
        conn.execute(
            "DELETE FROM usage_thread_totals WHERE thread_id=?1",
            [thread],
        )
        .map_err(db)?;
    } else {
        conn.execute("INSERT INTO usage_thread_totals(thread_id,totals_json,overflowed) VALUES (?1,?2,?3) ON CONFLICT(thread_id) DO UPDATE SET totals_json=excluded.totals_json,overflowed=excluded.overflowed WHERE totals_json<>excluded.totals_json OR overflowed<>excluded.overflowed", params![thread, serde_json::to_string(totals).map_err(db)?, overflowed]).map_err(db)?;
    }
    Ok(())
}

fn update_thread(
    conn: &Connection,
    thread: &str,
    subtract: Option<&Totals>,
    add: Option<&Totals>,
) -> Result<(), StoreError> {
    let previous: Option<(String, bool)> = conn
        .query_row(
            "SELECT totals_json,overflowed FROM usage_thread_totals WHERE thread_id=?1",
            [thread],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db)?;
    // Sum's overflow semantics are order-dependent and not invertible. Re-fold
    // only that exceptional thread, in the same order as the full-load oracle.
    if previous.as_ref().is_some_and(|(_, overflowed)| *overflowed) {
        return refresh_thread(conn, thread);
    }
    let mut totals = previous
        .map(|(json, _)| serde_json::from_str::<Totals>(&json).map_err(db))
        .transpose()?
        .unwrap_or_default();
    if let Some(old) = subtract {
        subtract_projection_totals(&mut totals, old);
    }
    if let Some(new) = add
        && merge_projection_totals(&mut totals, new)
    {
        return refresh_thread(conn, thread);
    }
    save_thread(conn, thread, &totals, false)
}

fn merge_projection_totals(total: &mut Totals, other: &Totals) -> bool {
    let overflowed = [
        (&total.input, &other.input),
        (&total.output, &other.output),
        (&total.cache_read, &other.cache_read),
        (&total.cache_write, &other.cache_write),
        (&total.reasoning, &other.reasoning),
        (&total.cache_write_5m, &other.cache_write_5m),
        (&total.cache_write_1h, &other.cache_write_1h),
        (&total.images, &other.images),
        (&total.web_search_calls, &other.web_search_calls),
        (&total.api, &other.api),
        (&total.subscription, &other.subscription),
    ]
    .into_iter()
    .any(|(a, b)| a.value.checked_add(b.value).is_none());
    total.merge(other);
    overflowed
}

fn subtract_projection_totals(total: &mut Totals, old: &Totals) {
    total.requests -= old.requests;
    total.attempts -= old.attempts;
    total.failures -= old.failures;
    for (sum, old) in [
        (&mut total.input, &old.input),
        (&mut total.output, &old.output),
        (&mut total.cache_read, &old.cache_read),
        (&mut total.cache_write, &old.cache_write),
        (&mut total.reasoning, &old.reasoning),
        (&mut total.cache_write_5m, &old.cache_write_5m),
        (&mut total.cache_write_1h, &old.cache_write_1h),
        (&mut total.images, &old.images),
        (&mut total.web_search_calls, &old.web_search_calls),
        (&mut total.api, &old.api),
        (&mut total.subscription, &old.subscription),
    ] {
        sum.value -= old.value;
        sum.known -= old.known;
        sum.unknown -= old.unknown;
        sum.estimated -= old.estimated;
        sum.zero_by_contract -= old.zero_by_contract;
        sum.not_applicable -= old.not_applicable;
        sum.complete -= old.complete;
        sum.partial -= old.partial;
        sum.pricing_partial -= old.pricing_partial;
    }
    for (histogram, old) in [
        (&mut total.ttft, &old.ttft),
        (&mut total.latency, &old.latency),
    ] {
        for (key, value) in old {
            let key = histogram_bucket(*key);
            if let Some(count) = histogram.get_mut(&key) {
                *count -= value;
            }
        }
        histogram.retain(|_, count| *count != 0);
    }
}

/// Raw requests this machine's callers sent, from the local ledger and every
/// fleet source: a turn may have been served elsewhere, in which case its
/// attempts arrive as fleet usage attributed to this machine's caller. Each
/// request is returned once, wherever it ran.
fn caller_requests(
    conn: &Connection,
    local: &str,
    sources: &[Arc<dyn UsageSource>],
    thread: Option<String>,
    response_ids_json: Option<&str>,
) -> Result<Vec<RequestDetail>, StoreError> {
    let q = Query {
        from_ms: i64::MIN,
        to_ms: i64::MAX,
        machines: Machines::Fleet,
        accounts: None,
        models: None,
        thread_id: thread,
        component: None,
    };
    let mut rows = load_requests(conn, &q, response_ids_json)?;
    for source in sources {
        rows.extend(source.requests(conn, &q, response_ids_json)?);
    }
    let mut seen = std::collections::BTreeSet::new();
    rows.retain(|r| {
        let d = &r.bundle.dimensions;
        d.caller_machine.as_deref().unwrap_or(d.machine.as_str()) == local
            && q.matches(d, local)
            && seen.insert(r.cursor.request_id.clone())
    });
    Ok(rows)
}
pub fn bundle_totals(b: &Bundle) -> Totals {
    let mut t = Totals::default();
    for g in &b.groups {
        t.merge(&g.totals);
    }
    t
}
#[derive(Deserialize)]
struct RollupKey(
    String,
    String,
    String,
    String,
    #[serde(default)] Option<String>,
);

pub(crate) fn load_rollups(
    conn: &Connection,
    q: &Query,
    fleet: bool,
) -> Result<Vec<Bundle>, StoreError> {
    if q.from_ms == q.to_ms {
        return Ok(Vec::new());
    }
    let sql = if fleet {
        "SELECT dimensions,totals,hour_ms,'hour' FROM fleet_usage_hourly WHERE hour_ms>=?1 AND hour_ms<?2 UNION ALL SELECT dimensions,totals,day_ms,'day' FROM fleet_usage_daily WHERE day_ms>=?3 AND day_ms<?2"
    } else {
        "SELECT dimensions,totals,hour_ms,'hour' FROM usage_hourly WHERE hour_ms>=?1 AND hour_ms<?2 UNION ALL SELECT dimensions,totals,day_ms,'day' FROM usage_daily WHERE day_ms>=?3 AND day_ms<?2"
    };
    let mut stmt = conn.prepare(sql).map_err(db)?;
    let rows = stmt
        .query_map(
            params![
                Bucket::Hour.start(q.from_ms),
                q.to_ms,
                Bucket::Day.start(q.from_ms)
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .map_err(db)?;
    let mut out = Vec::new();
    for row in rows {
        let (key, totals, at_ms, resolution) = row.map_err(db)?;
        let RollupKey(machine, account, provider, model, snapshot_label) =
            serde_json::from_str(&key).map_err(db)?;
        let account_label = conn
            .query_row("SELECT label FROM accounts WHERE id=?1", [&account], |r| {
                r.get(0)
            })
            .optional()
            .map_err(db)?
            .or(snapshot_label)
            .unwrap_or_else(|| "Removed account".into());
        out.push(Bundle {
            at_ms,
            resolution: Some(if resolution == "hour" {
                Resolution::Hour
            } else {
                Resolution::Day
            }),
            dimensions: RequestDimensions {
                machine,
                caller_machine: None,
                project: None,
                fleet_project: None,
                thread: None,
                task: None,
                component: None,
            },
            groups: vec![AttemptGroup {
                dimensions: AttemptDimensions {
                    account,
                    account_label,
                    provider,
                    model,
                },
                totals: serde_json::from_str(&totals).map_err(db)?,
            }],
        });
    }
    Ok(out)
}
fn local_key(machine: &str, key: &Option<String>) -> String {
    key.as_ref().map_or_else(
        || "unassigned".into(),
        |key| serde_json::to_string(&(machine, key)).unwrap_or_default(),
    )
}
fn dimension(r: &RequestDimensions, a: &AttemptDimensions, by: Dimension) -> (String, String) {
    let caller = r.caller_machine.as_deref().unwrap_or(&r.machine);
    match by {
        Dimension::Machine => (r.machine.clone(), r.machine.clone()),
        Dimension::Project => (
            r.fleet_project
                .clone()
                .unwrap_or_else(|| local_key(caller, &r.project)),
            r.project.clone().unwrap_or_else(|| "No project".into()),
        ),
        Dimension::Thread => (
            local_key(caller, &r.thread),
            r.thread.clone().unwrap_or_else(|| "Background work".into()),
        ),
        Dimension::Task => (
            local_key(caller, &r.task),
            r.task.clone().unwrap_or_else(|| "Conversation".into()),
        ),
        Dimension::Account => (a.account.clone(), a.account_label.clone()),
        Dimension::Model => (a.model.clone(), a.model.clone()),
        Dimension::Provider => (a.provider.clone(), a.provider.clone()),
        Dimension::Component => (
            r.component.clone().unwrap_or_else(|| "conversation".into()),
            r.component.clone().unwrap_or_else(|| "Conversation".into()),
        ),
    }
}
fn duration(end: Option<i64>, start: i64) -> Option<u32> {
    end.and_then(|v| v.checked_sub(start))
        .and_then(|v| u32::try_from(v).ok())
}
fn component(raw: Option<String>) -> Option<String> {
    raw.map(
        |v| match serde_json::from_str::<crate::caller::Component>(&v) {
            Ok(crate::caller::Component::ThreadTitle) => "thread_title".into(),
            Ok(crate::caller::Component::CommitMessage) => "commit_message".into(),
            Ok(crate::caller::Component::Other(s)) => s,
            Err(_) => v,
        },
    )
}
pub(crate) fn load_requests(
    conn: &Connection,
    q: &Query,
    response_ids_json: Option<&str>,
) -> Result<Vec<RequestDetail>, StoreError> {
    load_requests_matching(conn, q, response_ids_json, None)
}

fn load_requests_matching(
    conn: &Connection,
    q: &Query,
    response_ids_json: Option<&str>,
    request_id: Option<&str>,
) -> Result<Vec<RequestDetail>, StoreError> {
    // Share the row projection while keeping the indexed message predicate separate
    // from the general history query; an optional OR predicate defeats index selection.
    macro_rules! request_rows {
        ($attempt_join:literal, $filter:literal) => {
            concat!(
                "SELECT r.id,r.origin_machine,r.project_id,r.fleet_project_id,r.thread_id,r.task_id,r.component,r.created_ms,r.status,COALESCE(r.resolved_model,r.requested_model),a.id,a.account_id,COALESCE(ac.label,'Removed account'),a.provider,a.upstream_model,a.status,a.started_ms,a.first_byte_ms,a.finished_ms,a.upstream_response_id,a.input,a.input_quality,a.output,a.output_quality,a.cache_read,a.cache_read_quality,a.cache_write_5m,a.cache_write_5m_quality,a.cache_write_1h,a.cache_write_1h_quality,a.reasoning,a.reasoning_quality,a.cost_micros,a.cost_kind,a.accounting_json,a.images,a.images_quality,a.web_search_calls,a.web_search_calls_quality,a.cache_write,a.cache_write_quality,r.caller_kind,a.http_status,a.failure_json,a.n,a.cost_partial FROM requests r ",
                $attempt_join,
                " attempts a ON a.request_id=r.id LEFT JOIN accounts ac ON ac.id=a.account_id WHERE r.created_ms>=?1 AND r.created_ms<?2",
                $filter,
                // Attempt order (`a.n`) is restored in Rust: sorting by it here
                // made SQLite build a temp B-tree for every request group.
                " ORDER BY r.created_ms,r.id"
            )
        };
    }
    let sql = if response_ids_json.is_some() {
        request_rows!(
            "JOIN",
            " AND r.thread_id=?3 AND a.upstream_response_id IN (SELECT value FROM json_each(?4))"
        )
    } else if request_id.is_some() {
        request_rows!("LEFT JOIN", " AND r.id=?3")
    } else if q.thread_id.is_some() {
        request_rows!("LEFT JOIN", " AND r.thread_id=?3")
    } else {
        request_rows!("LEFT JOIN", "")
    };
    // Dedicated predicates let SQLite seek before loading attempts.
    let mut stmt = conn.prepare(sql).map_err(db)?;
    let mut rows = if let Some(ids) = response_ids_json {
        stmt.query(params![q.from_ms, q.to_ms, q.thread_id, ids])
    } else if let Some(id) = request_id {
        stmt.query(params![q.from_ms, q.to_ms, id])
    } else if let Some(thread) = &q.thread_id {
        stmt.query(params![q.from_ms, q.to_ms, thread])
    } else {
        stmt.query(params![q.from_ms, q.to_ms])
    }.map_err(db)?;
    let mut out: Vec<RequestDetail> = vec![];
    // Attempt numbers per request, parallel to `out`.
    let mut numbers: Vec<Vec<i64>> = vec![];
    while let Some(row) = rows.next().map_err(db)? {
        let id: String = row.get(0).map_err(db)?;
        if out.last().is_none_or(|r| r.cursor.request_id != id) {
            let machine: String = row.get(1).map_err(db)?;
            let at_ms = row.get(7).map_err(db)?;
            let raw: String = row.get(41).map_err(db)?;
            let mut caller_machine = None;
            if let Ok(caller) = serde_json::from_str::<crate::caller::CallerKind>(&raw) {
                let mut caller = &caller;
                while let crate::caller::CallerKind::Remote { origin, .. } = caller {
                    caller_machine = Some(origin.machine.to_string());
                    caller = &origin.kind;
                }
            }
            out.push(RequestDetail {
                cursor: Cursor {
                    at_ms,
                    machine_id: machine.clone(),
                    request_id: id,
                },
                bundle: Bundle {
                    at_ms,
                    resolution: None,
                    dimensions: RequestDimensions {
                        machine,
                        caller_machine,
                        project: row.get(2).map_err(db)?,
                        fleet_project: row.get(3).map_err(db)?,
                        thread: row.get(4).map_err(db)?,
                        task: row.get(5).map_err(db)?,
                        component: component(row.get(6).map_err(db)?),
                    },
                    groups: vec![],
                },
                model: row.get(9).map_err(db)?,
                status: row.get(8).map_err(db)?,
                attempts: vec![],
            });
            numbers.push(Vec::new());
        }
        let Some(request) = out.last_mut() else {
            return Err(invalid("Missing request row."));
        };
        if row.get::<_, Option<String>>(10).map_err(db)?.is_none() {
            request.bundle.groups.push(AttemptGroup {
                dimensions: AttemptDimensions {
                    account: String::new(),
                    account_label: "Not dispatched".into(),
                    provider: String::new(),
                    model: request.model.clone(),
                },
                totals: Totals::default(),
            });
            continue;
        }
        let status: String = row.get(15).map_err(db)?;
        let started = row.get(16).map_err(db)?;
        let ttft = duration(row.get(17).map_err(db)?, started);
        let latency = duration(row.get(18).map_err(db)?, started);
        let usage = crate::canonical::UsageReport {
            input: super::store::read_count(row, 20)?,
            output: super::store::read_count(row, 22)?,
            cache_read: super::store::read_count(row, 24)?,
            cache_write: super::store::read_count(row, 39)?,
            cache_write_5m: super::store::read_count(row, 26)?,
            cache_write_1h: super::store::read_count(row, 28)?,
            reasoning: super::store::read_count(row, 30)?,
            images: super::store::read_count(row, 35)?,
            web_search_calls: super::store::read_count(row, 37)?,
        };
        let accounting = row
            .get::<_, Option<String>>(34)
            .map_err(db)?
            .map(|json| serde_json::from_str(&json).map_err(db))
            .transpose()?;
        let cost = row
            .get::<_, Option<i64>>(32)
            .map_err(db)?
            .and_then(|n| u64::try_from(n).ok());
        let kind: String = row.get(33).map_err(db)?;
        let kind = match kind.as_str() {
            "api_estimate" => super::CostKind::ApiEstimate,
            "subscription_equiv" => super::CostKind::SubscriptionEquiv,
            _ => super::CostKind::Unknown,
        };
        let totals = attempt_totals(
            status != "open" && status != "succeeded",
            &usage,
            accounting.as_ref(),
            cost,
            row.get(45).map_err(db)?,
            kind,
            ttft,
            latency,
        );
        let account_label: String = row.get(12).map_err(db)?;
        let provider: String = row.get(13).map_err(db)?;
        request.bundle.groups.push(AttemptGroup {
            dimensions: AttemptDimensions {
                account: row.get(11).map_err(db)?,
                account_label: account_label.clone(),
                provider: serde_json::from_str(&provider).unwrap_or(provider),
                model: row.get(14).map_err(db)?,
            },
            totals,
        });
        request.attempts.push(AttemptDetail {
            account_label,
            status,
            http_status: row.get(42).map_err(db)?,
            failure: row.get::<_, Option<String>>(43).map_err(db)?
                .map(|json| serde_json::from_str(&json).map_err(db)).transpose()?,
            ttft_ms: ttft,
            latency_ms: latency,
            response_id: row.get(19).map_err(db)?,
        });
        if let Some(numbers) = numbers.last_mut() {
            numbers.push(row.get(44).map_err(db)?);
        }
    }
    for (request, numbers) in out.iter_mut().zip(numbers) {
        if !numbers.is_sorted() {
            let mut attempts = numbers
                .into_iter()
                .zip(std::mem::take(&mut request.bundle.groups))
                .zip(std::mem::take(&mut request.attempts))
                .collect::<Vec<_>>();
            attempts.sort_by_key(|((n, _), _)| *n);
            (request.bundle.groups, request.attempts) =
                attempts.into_iter().map(|((_, group), detail)| (group, detail)).unzip();
        }
        // A user-visible request belongs only to its final attempt's account/model.
        if let Some(last) = request.bundle.groups.last_mut() {
            last.totals.requests = 1;
        }
    }
    Ok(out)
}

/// Identical quality-preserving projection for local and replicated ledger rows.
pub(crate) fn attempt_totals(
    failed: bool,
    usage: &crate::canonical::UsageReport,
    accounting: Option<&crate::pricing::normalize::AccountingReport>,
    cost: Option<u64>,
    cost_partial: bool,
    kind: super::CostKind,
    ttft: Option<u32>,
    latency: Option<u32>,
) -> Totals {
    use crate::{canonical::Count, pricing::normalize::Counter};
    let mut totals = Totals {
        attempts: 1,
        failures: u64::from(failed),
        ..Default::default()
    };
    let counter = |count: Count| match count {
        Count::Reported(n) => Counter::Reported(n),
        Count::Estimated(n) => Counter::Estimated(n),
        Count::Unknown => Counter::Unknown,
    };
    let a = accounting
        .copied()
        .unwrap_or_else(|| crate::pricing::normalize::AccountingReport {
            completeness: Default::default(),
            input: counter(usage.input),
            output: counter(usage.output),
            cache_read: counter(usage.cache_read),
            cache_write: counter(usage.cache_write),
            cache_write_5m: counter(usage.cache_write_5m),
            cache_write_1h: counter(usage.cache_write_1h),
            reasoning: counter(usage.reasoning),
            images: counter(usage.images),
            web_search_calls: counter(usage.web_search_calls),
        });
    totals.input.add_counter(a.input);
    totals.output.add_counter(a.output);
    totals.cache_read.add_counter(a.cache_read);
    totals
        .cache_write
        .add_counter(if usage.cache_write == Count::Unknown {
            a.cache_write
        } else {
            counter(usage.cache_write)
        });
    totals.cache_write_5m.add_counter(a.cache_write_5m);
    totals.cache_write_1h.add_counter(a.cache_write_1h);
    totals.reasoning.add_counter(a.reasoning);
    totals.images.add_counter(a.images);
    totals.web_search_calls.add_counter(a.web_search_calls);
    match kind {
        super::CostKind::ApiEstimate => {
            totals.api.add(cost, "estimated");
            totals.api.pricing_partial = u64::from(cost.is_some() && cost_partial);
            totals.subscription.add_counter(crate::pricing::normalize::Counter::NotApplicable);
            totals.subscription.observe_completeness(crate::pricing::normalize::UsageCompleteness::Complete);
        }
        super::CostKind::SubscriptionEquiv => {
            totals.subscription.add(cost, "estimated");
            totals.subscription.pricing_partial = u64::from(cost.is_some() && cost_partial);
            totals.api.add_counter(crate::pricing::normalize::Counter::NotApplicable);
            totals.api.observe_completeness(crate::pricing::normalize::UsageCompleteness::Complete);
        }
        super::CostKind::Unknown => {
            totals.api.add(None, "unknown");
            totals.subscription.add(None, "unknown");
        }
    }
    for sum in [
        &mut totals.input,
        &mut totals.output,
        &mut totals.cache_read,
        &mut totals.cache_write,
        &mut totals.cache_write_5m,
        &mut totals.cache_write_1h,
        &mut totals.reasoning,
        &mut totals.images,
        &mut totals.web_search_calls,
    ] {
        sum.observe_completeness(a.completeness);
    }
    match kind {
        super::CostKind::ApiEstimate => totals.api.observe_completeness(a.completeness),
        super::CostKind::SubscriptionEquiv => {
            totals.subscription.observe_completeness(a.completeness)
        }
        super::CostKind::Unknown => {
            totals.api.observe_completeness(a.completeness);
            totals.subscription.observe_completeness(a.completeness);
        }
    }
    if let Some(v) = ttft {
        totals.ttft.insert(histogram_bucket(v), 1);
    }
    if let Some(v) = latency {
        totals.latency.insert(histogram_bucket(v), 1);
    }
    totals
}
