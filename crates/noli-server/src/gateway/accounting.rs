//! Current-state publishers and maintenance share the Gateway cancellation tree.
use super::{GatewaySnapshot, StateKey, auth::AuthService, rpc_pricing, rpc_usage};
use noli_gateway::{
    ids::MachineId, ledger::store::GatewayStore, pricing::feed::Feed, quota::probe::ProbeWorker,
};
use noli_ui_api::gateway::{AccountView, GatewayItem, LiveUsage, ThreadUsage};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

pub(super) fn start(
    store: Arc<GatewayStore>,
    machine: MachineId,
    feed: Arc<Feed>,
    auth: Arc<AuthService>,
    replica: super::replica::ReplicaSlot,
    router: Option<Arc<noli_gateway::router::PolicyRouter>>,
    changed: tokio::sync::watch::Sender<GatewaySnapshot>,
    mut metadata: tokio::sync::watch::Receiver<u64>,
    cancel: CancellationToken,
) {
    let mut feed_updates = feed.subscribe();
    let updates = changed.clone();
    let stop = cancel.child_token();
    updates.send_modify(|s| {
        s.insert(
            StateKey::Pricing,
            GatewayItem::Pricing(rpc_pricing::status(feed.status(crate::reactor::now_ms()))),
        );
    });
    tokio::spawn(async move {
        loop {
            tokio::select! {biased;_=stop.cancelled()=>return,result=feed_updates.changed()=>{if result.is_err(){return;}let status=rpc_pricing::status(feed_updates.borrow_and_update().clone());updates.send_modify(|s|{s.insert(StateKey::Pricing,GatewayItem::Pricing(status));});}}
        }
    });
    tokio::spawn(feed.run(cancel.child_token()));
    let telemetry_store = store.clone();
    let telemetry_auth = auth.clone();
    let stop = cancel.child_token();
    let retention_replica = replica.clone();
    tokio::spawn(async move {
        // Accounting can start before Runtime installs the synchronous replica
        // slot. Never fall back to an independent shared-account probe loop.
        let service = loop {
            if stop.is_cancelled() { return; }
            if let Some(service) = replica.get() { break service.clone(); }
            tokio::select! { biased; _ = stop.cancelled() => return, _ = tokio::time::sleep(Duration::from_millis(100)) => {} }
        };
        let Ok(probe) = ProbeWorker::new(
            telemetry_store.clone(),
            telemetry_auth.accounts.access.clone(),
            telemetry_auth.accounts.settings.clone(),
            telemetry_auth.native.clone(),
        ) else {
            return;
        };
        let worker = Arc::new(super::telemetry::Telemetry::new(
            telemetry_store,
            Arc::new(probe),
            Arc::downgrade(&service),
            Some(telemetry_auth),
        ));
        if let Some(router) = &router { worker.set_router(router); }
        if service.telemetry.set(Arc::downgrade(&worker)).is_err() {
            return;
        }
        worker.run(stop).await;
    });
    let account_store = store.clone();
    let account_updates = changed.clone();
    let account_stop = cancel.child_token();
    tokio::spawn(async move {
        // Views change with account, catalog, quota and policy commits (the
        // scoped account revision) and with time: quota and credit freshness,
        // provider resets, depletion estimates and forecast inputs. Wake on that
        // revision or at the earliest time-based transition, never on a fixed
        // rescan.
        let mut revisions = account_store.subscribe_account_revision();
        let mut retry = ACCOUNT_RETRY_MIN;
        loop {
            // Mark the revision consumed before listing; a commit racing the
            // list stays pending and causes one coalesced follow-up.
            revisions.borrow_and_update();
            // One instant for every time-dependent field, so transitions that
            // pass while listing are still scheduled (immediately).
            let built = crate::reactor::now_ms();
            let listed = match auth.list_at(built).await {
                Ok(accounts) => {
                    let store = account_store.clone();
                    let ids = accounts.iter().filter(|account| !account.quota.is_empty()).map(|account| account.id.clone()).collect::<Vec<_>>();
                    match tokio::task::spawn_blocking(move || forecast_transition(&store, &ids, built)).await {
                        Ok(Ok(forecast)) => Some((accounts, forecast)),
                        _ => None,
                    }
                }
                Err(_) => None,
            };
            if account_stop.is_cancelled() {
                return;
            }
            let wake_at = match listed {
                Some((accounts, forecast)) => {
                    retry = ACCOUNT_RETRY_MIN;
                    let next = next_account_transition(&accounts, built).into_iter().chain(forecast).min();
                    let wake_at = next.and_then(|at| {
                        let wait = at.saturating_sub(crate::reactor::now_ms());
                        tokio::time::Instant::now().checked_add(Duration::from_millis(u64::try_from(wait).unwrap_or(0)))
                    });
                    account_updates.send_if_modified(|s| {
                        let item = GatewayItem::Accounts(accounts);
                        if s.get(&StateKey::Accounts) == Some(&item) {
                            false
                        } else {
                            s.insert(StateKey::Accounts, item);
                            true
                        }
                    });
                    wake_at
                }
                None => {
                    let at = tokio::time::Instant::now() + retry;
                    retry = (retry * 2).min(ACCOUNT_RETRY_MAX);
                    Some(at)
                }
            };
            let deadline = async {
                match wake_at {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                _ = account_stop.cancelled() => return,
                changed = revisions.changed() => if changed.is_err() { return; },
                _ = deadline => {}
            }
        }
    });
    tokio::spawn(async move {
        let reader = super::usage_reader(store.clone(), machine);
        let initialize = reader.clone();
        match tokio::task::spawn_blocking(move || initialize.initialize()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::error!(%error, "Gateway usage projection initialization failed; live usage totals are unavailable");
                return;
            }
            Err(_) => return,
        }
        start_refold(reader.clone(), store.subscribe_usage_revision(), cancel.child_token());
        let stop = cancel.child_token();
        let retained = store.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(3600));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {biased;_=stop.cancelled()=>return,_=tick.tick()=>{}}
                loop {
                    let result = tokio::select! {biased;_=stop.cancelled()=>return,result=retained.retain_usage(crate::reactor::now_ms(),200)=>result};
                    match result {
                        Ok(report) if report.requests == 200 || report.hours == 200 => {
                            tokio::task::yield_now().await
                        }
                        _ => break,
                    }
                }
                // Valid provenance expires a year after its last authenticated
                // observation or replay; collision tombstones never expire.
                if let Err(error) = tokio::select! {biased;_=stop.cancelled()=>return,result=retained.prune_reasoning(crate::reactor::now_ms())=>result} {
                    tracing::warn!(%error, "Reasoning provenance retention failed");
                }
                if let Some(replica) = retention_replica.get()
                    && let Err(error) = tokio::select! {biased;_=stop.cancelled()=>return,result=replica.compact_usage()=>result} {
                    tracing::warn!(%error, "Gateway usage checkpoint retention failed");
                }
            }
        });
        // The projection records which threads changed; each wake reads only
        // those rows and patches the in-memory totals (O(changed), not a scan
        // of every thread). The published item stays the complete snapshot.
        // Project catalog changes alter no totals but do change what
        // `usage.projects` answers; they republish the item so open Metrics
        // views refetch it.
        let mut revisions = store.subscribe_usage_revision();
        let mut cursor = 0;
        let mut threads = BTreeMap::new();
        let mut published = false;
        let mut catalog_changed = false;
        loop {
            if cancel.is_cancelled() {
                return;
            }
            // Mark the snapshot being consumed before reading; changes racing
            // with the read remain pending and cause one coalesced follow-up.
            revisions.borrow_and_update();
            catalog_changed |= metadata.borrow_and_update().has_changed();
            let read = reader.clone();
            let after = cursor;
            let result = tokio::task::spawn_blocking(move || read.thread_changes(after)).await;
            if cancel.is_cancelled() {
                return;
            }
            if let Ok(Ok(changes)) = result {
                cursor = changes.cursor;
                let mut modified = !published || std::mem::take(&mut catalog_changed);
                for (thread_id, totals) in changes.changed {
                    match totals.map(rpc_usage::totals) {
                        Some(totals) if threads.get(&thread_id) != Some(&totals) => {
                            threads.insert(thread_id, totals);
                            modified = true;
                        }
                        Some(_) => {}
                        None => modified |= threads.remove(&thread_id).is_some(),
                    }
                }
                if modified {
                    published = true;
                    let threads = threads
                        .iter()
                        .map(|(thread_id, totals)| ThreadUsage {
                            thread_id: thread_id.clone(),
                            totals: totals.clone(),
                        })
                        .collect();
                    changed.send_modify(|s| {
                        s.insert(
                            StateKey::Live,
                            GatewayItem::Live(LiveUsage {
                                threads,
                                updated_ms: crate::reactor::now_ms(),
                            }),
                        );
                    });
                }
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                result = revisions.changed() => if result.is_err() { return; },
                result = metadata.changed() => {
                    if result.is_err() { return; }
                    catalog_changed = true;
                }
            }
            // Bound latency while coalescing a turn's attempt/request commits.
            tokio::select! {biased;_=cancel.cancelled()=>return,_=tokio::time::sleep(Duration::from_millis(50))=>{}}
        }
    });
}

/// Dirty hours refolded per pass. Each is computed on a reader; the writer
/// only applies its group rows.
const REFOLD_HOURS: u32 = 6;
/// Coalesces a busy period's usage commits into one refold pass.
const REFOLD_DEBOUNCE: Duration = Duration::from_secs(30);
/// Failed passes retry with exponential backoff between these bounds, without
/// waiting for another usage commit: the dirty hours stay pending.
const REFOLD_RETRY_MIN: Duration = Duration::from_secs(1);
const REFOLD_RETRY_MAX: Duration = Duration::from_secs(300);
const HOUR_MS: i64 = 3_600_000;

/// Keeps the Metrics hourly projection (#286) current: after usage commits,
/// coalesced, it refolds the dirty hours that have closed, and wakes once
/// more when a dirty hour that was still open closes. Readers stay exact in
/// between by computing dirty hours from raw rows. Idle stores do no work.
fn start_refold(
    reader: noli_gateway::ledger::aggregate::UsageReader,
    revisions: tokio::sync::watch::Receiver<u64>,
    stop: CancellationToken,
) {
    tokio::spawn(refold_loop(
        move |before| {
            let pass = reader.clone();
            async move {
                tokio::task::spawn_blocking(move || pass.refold(REFOLD_HOURS, before))
                    .await
                    .ok()
                    .map(|result| result.map_err(|error| error.to_string()))
            }
        },
        revisions,
        stop,
    ));
}

/// `pass(before_ms)` refolds up to [`REFOLD_HOURS`] closed hours; `None`
/// means the runtime is shutting down.
pub(super) async fn refold_loop<F, P>(
    mut pass: P,
    mut revisions: tokio::sync::watch::Receiver<u64>,
    stop: CancellationToken,
) where
    P: FnMut(i64) -> F,
    F: Future<Output = Option<std::result::Result<noli_gateway::ledger::aggregate::Refold, String>>>,
{
    let warnings = crate::runtime::WarnLimiter::default();
    let mut failures = 0u32;
    loop {
        revisions.borrow_and_update();
        let mut open = false;
        let mut failed = false;
        loop {
            let before = noli_gateway::ledger::aggregate::Bucket::Hour.start(crate::reactor::now_ms());
            let result = tokio::select! {biased;_=stop.cancelled()=>return,result=pass(before)=>result};
            match result {
                None => return,
                Some(Ok(refold)) => {
                    if failures > 0 {
                        failures = 0;
                        warnings.clear("refold");
                    }
                    open = refold.open;
                    if refold.hours < REFOLD_HOURS as usize {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                Some(Err(error)) => {
                    failures = failures.saturating_add(1);
                    failed = true;
                    if warnings.allow("refold", &error) {
                        tracing::warn!(%error, "Gateway usage hour refold failed; retrying with backoff");
                    }
                    break;
                }
            }
        }
        if failed {
            // Retry the pending hours on time alone; a commit is not needed.
            let backoff = REFOLD_RETRY_MIN.saturating_mul(1 << (failures - 1).min(16)).min(REFOLD_RETRY_MAX);
            tokio::select! {biased;_=stop.cancelled()=>return,_=tokio::time::sleep(backoff)=>{}}
            continue;
        }
        let closes = async {
            if open {
                let now = crate::reactor::now_ms();
                let wait = noli_gateway::ledger::aggregate::Bucket::Hour.start(now) + HOUR_MS - now;
                tokio::time::sleep(Duration::from_millis(wait.max(0) as u64) + Duration::from_secs(1)).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {biased;_=stop.cancelled()=>return,changed=revisions.changed()=>if changed.is_err(){return;},_=closes=>{}}
        tokio::select! {biased;_=stop.cancelled()=>return,_=tokio::time::sleep(REFOLD_DEBOUNCE)=>{}}
    }
}

const ACCOUNT_RETRY_MIN: Duration = Duration::from_secs(1);
const ACCOUNT_RETRY_MAX: Duration = Duration::from_secs(60);

/// The earliest wall-clock time after `now` at which a time-dependent field of
/// these views changes without any commit: an observation leaving the future
/// or freshness window, a provider reset passing, or a depletion estimate
/// elapsing. Forecast inputs are scheduled by [`forecast_transition`].
fn next_account_transition(accounts: &[AccountView], now: i64) -> Option<i64> {
    use noli_gateway::quota::FRESH_MS;
    // Mirrors `stale_reason`: future while observed > now+60 s, old once
    // now-observed > FRESH_MS.
    let freshness = |observed: i64| [observed.saturating_sub(60_000), observed.saturating_add(FRESH_MS).saturating_add(1)];
    accounts
        .iter()
        .flat_map(|account| {
            let windows = account.quota.iter().flat_map(move |window| {
                freshness(window.observed_ms)
                    .into_iter()
                    .chain(window.resets_ms)
                    .chain(window.depletion_ms)
            });
            let credits = account.credits.iter().flat_map(move |credit| freshness(credit.observed_ms));
            windows.chain(credits)
        })
        .filter(|at| *at > now)
        .min()
}

/// Mirrors the private forecast window of `noli_gateway::quota::reader`; the
/// no-write forecast test fails if they drift.
const FORECAST_HISTORY_MS: i64 = 86_400_000;
const FORECAST_HISTORY_SAMPLES: i64 = 128;

/// The earliest time after `now` at which a quota forecast changes with time
/// alone, mirroring `QuotaReader::read_windows`: a slightly future current
/// observation becomes eligible for forecasting at its `observed_ms`, and,
/// while it stays fresh, the oldest sample in its forecast history leaves the
/// rolling 24 h window. One indexed read per window of the listed accounts.
fn forecast_transition(store: &GatewayStore, accounts: &[String], now: i64) -> Result<Option<i64>, noli_gateway::store::StoreError> {
    use noli_gateway::{quota::FRESH_MS, store::StoreError};
    if accounts.is_empty() {
        return Ok(None);
    }
    let accounts = accounts.to_vec();
    store.read_blocking(move |conn| {
        let db = |error: rusqlite::Error| StoreError::Database(error.to_string());
        let mut current = conn.prepare_cached("SELECT window,observed_ms FROM quota_observations WHERE account_id=?1 ORDER BY observed_ms,source").map_err(db)?;
        let mut oldest = conn.prepare_cached("SELECT MIN(observed_ms) FROM (SELECT observed_ms FROM quota_observation_history WHERE account_id=?1 AND window=?2 AND observed_ms<=?3 AND observed_ms>=?4 ORDER BY observed_ms DESC,source DESC LIMIT ?5)").map_err(db)?;
        let mut next: Option<i64> = None;
        let mut candidate = |at: i64| if at > now { next = Some(next.map_or(at, |next| next.min(at))); };
        for account in &accounts {
            // Later rows win, as in the reader.
            let mut windows = BTreeMap::new();
            for row in current.query_map([account], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))).map_err(db)? {
                let (window, observed) = row.map_err(db)?;
                windows.insert(window, observed);
            }
            for (window, observed) in windows {
                if observed > now {
                    candidate(observed);
                    continue;
                }
                let stale_at = observed.saturating_add(FRESH_MS).saturating_add(1);
                if now >= stale_at {
                    continue;
                }
                let floor = now.saturating_sub(FORECAST_HISTORY_MS);
                let sample: Option<i64> = oldest.query_row(rusqlite::params![account, window, observed, floor, FORECAST_HISTORY_SAMPLES], |row| row.get(0)).map_err(db)?;
                if let Some(leaves) = sample.map(|sample| sample.saturating_add(FORECAST_HISTORY_MS).saturating_add(1))
                    && leaves < stale_at
                {
                    candidate(leaves);
                }
            }
        }
        Ok(next)
    })
}
