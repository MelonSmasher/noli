//! Periodic and change-driven, cancellable per-account discovery, never paid inference.
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http::{HeaderMap, HeaderName, HeaderValue};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::accounts::{AccountRecord, AccountStore};
use crate::auth::AccessProvider;
use crate::ids::AccountId;
use crate::provider::{AccountCtx, DiscoveredModel, ProviderError};
use crate::store::StoreError;

use super::store::{CatalogStore, enabled};

/// Discovery cadence, also the age at which last-good data becomes stale.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(10 * 60);
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(30);

/// One worker owns the refresh loop; cancellation never erases last-good data.
pub struct DiscoveryWorker {
    store: Arc<CatalogStore>,
    access: Arc<dyn AccessProvider>,
    refresh: tokio::sync::Mutex<()>,
    rule_rechecks: std::sync::atomic::AtomicU64,
    /// The last finished attempt per account in this process. Change-driven
    /// passes skip accounts whose discovery inputs are unchanged since then.
    attempts: parking_lot::Mutex<HashMap<AccountId, Attempt>>,
}
/// What the last finished attempt learned about one account.
struct Attempt {
    inputs: Inputs,
    generation: Option<crate::auth::refresh::CredentialGeneration>,
    /// Credential access was refused before any provider request (for
    /// example, before credential sync admission); retried when credentials change.
    waiting: bool,
}
/// The account fields discovery depends on. Relabels, plan names and
/// timestamps change no models, so they never cost a provider request.
struct Inputs {
    family: crate::provider::ProviderFamily,
    channel: crate::provider::Channel,
    secret: crate::auth::SecretRef,
    state: crate::accounts::AccountState,
}
impl Inputs {
    fn of(record: &AccountRecord) -> Self {
        Self { family: record.family, channel: record.channel.clone(), secret: record.secret.clone(), state: record.state.clone() }
    }
    fn matches(&self, record: &AccountRecord) -> bool {
        self.family == record.family && self.channel == record.channel
            && self.secret == record.secret && self.state == record.state
    }
}
enum Wake {
    Tick,
    Accounts,
    Credentials,
    CredentialsClosed,
    Builtin,
    BuiltinClosed,
}
#[derive(Clone, Copy)]
enum Scope {
    /// Startup and ten-minute ticks: every account.
    All,
    /// A user- or caller-initiated refresh: every account.
    Explicit,
    /// New or changed account records, plus waiting accounts after a
    /// credential change. Account commits alone (quota, policy and catalog
    /// writes) never re-read a refused credential.
    Changed { retry_waiting: bool },
    /// A newer built-in catalog was installed: only built-in-catalog accounts.
    Builtin,
}
impl std::fmt::Debug for DiscoveryWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscoveryWorker")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}
impl DiscoveryWorker {
    pub fn new(store: Arc<CatalogStore>, access: Arc<dyn AccessProvider>) -> Self {
        Self {
            store,
            access,
            refresh: tokio::sync::Mutex::new(()),
            rule_rechecks: std::sync::atomic::AtomicU64::new(0),
            attempts: parking_lot::Mutex::default(),
        }
    }

    /// Diagnostic: how often an in-flight discovery re-read its account rule
    /// (once per policy or account change, never per idle fence tick).
    pub fn rule_rechecks(&self) -> u64 {
        self.rule_rechecks.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Refresh every account immediately, then every ten minutes; a missed tick
    /// is not replayed. Between ticks, account commits refresh new or changed
    /// accounts, and credential changes also retry accounts waiting for
    /// credential access, so a synced account is listed without waiting for
    /// the next tick. Built-in-catalog accounts (Claude: Claude Code never
    /// lists models) are published locally, never with a provider request,
    /// and again whenever a newer built-in catalog is installed.
    pub async fn run(&self, cancel: CancellationToken) {
        let mut interval = tokio::time::interval(REFRESH_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut accounts = self.store.database.subscribe_account_revision();
        let mut credentials = self.access.subscribe_credentials();
        let mut builtin = Some(crate::provider::anthropic::models::subscribe());
        loop {
            let wake = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                _ = interval.tick() => Wake::Tick,
                changed = accounts.changed() => match changed {
                    Ok(()) => Wake::Accounts,
                    Err(_) => return,
                },
                open = credential_change(&mut credentials) => if open { Wake::Credentials } else { Wake::CredentialsClosed },
                open = credential_change(&mut builtin) => if open { Wake::Builtin } else { Wake::BuiltinClosed },
            };
            match wake {
                Wake::CredentialsClosed => { credentials = None; continue; }
                Wake::BuiltinClosed => { builtin = None; continue; }
                _ => {}
            }
            let retry_waiting = matches!(wake, Wake::Credentials)
                || credentials.as_ref().is_some_and(|receiver| receiver.has_changed().unwrap_or(false));
            // Mark both signals consumed before listing: a commit racing the
            // pass (including its own snapshot saves) causes one coalesced
            // follow-up, which finds nothing due.
            accounts.borrow_and_update();
            if let Some(credentials) = &mut credentials {
                credentials.borrow_and_update();
            }
            if let Some(builtin) = &mut builtin {
                builtin.borrow_and_update();
            }
            let scope = match wake {
                Wake::Tick => Scope::All,
                Wake::Builtin => Scope::Builtin,
                _ => Scope::Changed { retry_waiting },
            };
            if self.pass(now_ms(), &cancel, scope).await.is_err() {
                tracing::warn!("gateway catalog refresh could not be persisted");
            }
        }
    }

    /// An explicit refresh of every account shares the worker's lock. Time is
    /// injected for tests.
    pub async fn refresh_at(
        &self,
        fetched_ms: i64,
        cancel: &CancellationToken,
    ) -> Result<(), StoreError> {
        self.pass(fetched_ms, cancel, Scope::Explicit).await
    }

    async fn pass(
        &self,
        fetched_ms: i64,
        cancel: &CancellationToken,
        scope: Scope,
    ) -> Result<(), StoreError> {
        let publication_cancel = cancel.child_token();
        let _cancel_on_drop = publication_cancel.clone().drop_guard();
        // Single flight: an explicit refresh waits for (rather than overlaps)
        // a running pass, so two passes never race the same snapshot saves or
        // double the provider calls. Only discovery takes this lock; routing,
        // catalog reads and account management never wait on it.
        let _guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(()),
            guard = self.refresh.lock() => guard,
        };
        let database = self.store.database.clone();
        let accounts = tokio::task::spawn_blocking(move || database.list())
            .await
            .map_err(|_| StoreError::Closed)?;
        // A removed account that returns is discovered again.
        self.attempts.lock().retain(|id, _| accounts.iter().any(|record| &record.id == id));
        for record in accounts {
            if let Scope::Changed { retry_waiting } = scope
                && !self.due(&record, retry_waiting)
            {
                continue;
            }
            let adapter = self.store.adapters.read().get(record.family).cloned();
            let Some(adapter) = adapter else {
                continue;
            };
            // Claude Code never lists models first-party: a built-in catalog
            // is published without credential access or any provider request.
            if let Some(models) = adapter.builtin_models(&record) {
                self.publish_builtin(record, &models, fetched_ms, &publication_cancel).await?;
                continue;
            }
            if matches!(scope, Scope::Builtin) {
                continue;
            }
            if self.current_rule(&record).await?.is_none() {
                // A disabled account is discovered again when re-enabled.
                self.attempts.lock().remove(&record.id);
                continue;
            }
            let child = cancel.child_token();
            let mut fence = tokio::time::interval(Duration::from_millis(250));
            fence.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let database = self.store.database.clone();
            let mut checked_revision = database.policy_revision();
            let waiting = AtomicBool::new(true);
            let generation = parking_lot::Mutex::new(None);
            let result = {
                let discover = async {
                    // A token endpoint error or timeout is preflight, not a
                    // models response. In particular 503 cannot become 401.
                    let access = self.access.access(&record.id).await?;
                    waiting.store(false, Ordering::Relaxed);
                    *generation.lock() = Some(access.generation);
                    if self.access.current_generation(&record.id).is_some_and(|current| current != access.generation) {
                        return Err(ProviderError::Cancelled);
                    }
                    // Credential access can wait on rotation. Never start discovery
                    // with the policy captured before that wait.
                    let Some(rule) = self.current_rule(&record).await
                        .map_err(|_| ProviderError::Cancelled)? else {
                        return Err(ProviderError::Cancelled);
                    };
                    let mut headers = HeaderMap::new();
                    for (name, value) in &rule.headers {
                        let name = HeaderName::try_from(name.as_str())
                            .map_err(|_| ProviderError::Unsupported("configured header".into()))?;
                        let value = HeaderValue::try_from(value.as_str())
                            .map_err(|_| ProviderError::Unsupported("configured header".into()))?;
                        headers.insert(name, value);
                    }
                    let ctx = AccountCtx {
                        record: record.clone(),
                        access,
                        proxy: rule.proxy,
                        headers,
                    };
                    let mut models = adapter.discover(&ctx, &child).await?;
                    for model in &mut models {
                        if model.capabilities.is_none() {
                            model.capabilities = adapter.capabilities(&record, &model.id);
                        }
                    }
                    validate_models(&models)?;
                    models.sort_unstable_by(|a, b| a.id.cmp(&b.id));
                    Ok::<_, ProviderError>(models)
                };
                let discover = tokio::time::timeout(DISCOVERY_TIMEOUT, discover);
                tokio::pin!(discover);
                let result = loop {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => { child.cancel(); return Ok(()); },
                        _ = fence.tick() => {
                            if let Some(used) = *generation.lock()
                                && self.access.current_generation(&record.id).is_some_and(|current| current != used)
                            {
                                child.cancel();
                                break Err(ProviderError::Cancelled);
                            }
                            // The rule can only change with the policy revision
                            // or the account record; recheck once per change.
                            let revision = database.policy_revision();
                            if revision != checked_revision
                                || database.get(&record.id).as_ref() != Some(&record)
                            {
                                self.rule_rechecks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                if self.current_rule(&record).await?.is_none() {
                                    child.cancel();
                                    break Err(ProviderError::Cancelled);
                                }
                                checked_revision = revision;
                            }
                        },
                        result = &mut discover => break result.unwrap_or(Err(ProviderError::Timeout { phase: crate::canonical::TimeoutPhase::Total })),
                    }
                };
                result
            };
            child.cancel();
            if matches!(result, Err(ProviderError::Cancelled)) {
                continue;
            }
            if waiting.load(Ordering::Relaxed) {
                // Nothing reached the provider, so this is not a discovery
                // failure: keep the prior snapshot and retry once the credential
                // or its admission changes (or on the next tick).
                tracing::debug!(account = %record.id, "gateway model discovery is waiting for credential access");
                self.attempts.lock().insert(record.id.clone(), Attempt { inputs: Inputs::of(&record), generation: None, waiting: true });
                continue;
            }
            if let Err(error) = &result {
                // At most one line per account per tick or account change.
                tracing::warn!(account = %record.id, family = ?record.family, %error, "gateway model discovery failed");
            }
            let (id, inputs, used) = (record.id.clone(), Inputs::of(&record), *generation.lock());
            let access = self.access.clone();
            let publication_cancel = publication_cancel.clone();
            let published = tokio::task::spawn_blocking(move || {
                let account = record.id.clone();
                let current_database = database.clone();
                database.save_catalog_snapshot_guarded(&account, fetched_ms, result.ok(), move || {
                    if publication_cancel.is_cancelled() { return Ok(None); }
                    // Try only at the executing writer: no auth lock spans HTTP
                    // or a writer queue wait. Busy rotation defers this sample.
                    let guard = access.try_lock_generation(&record.id);
                    if let Some(current) = access.current_generation(&record.id)
                        && (guard.is_none() || Some(current) != used)
                    {
                        return Ok(None);
                    }
                    // These are published in-memory snapshots, not nested DB reads.
                    if current_database.get(&record.id).as_ref() != Some(&record)
                        || !current_database.with_policy(|snapshot| enabled(&record, &snapshot.policy))
                    {
                        return Ok(None);
                    }
                    Ok(Some(guard))
                })
            })
            .await
            .map_err(|_| StoreError::Closed)??;
            if published {
                self.attempts.lock().insert(id, Attempt { inputs, generation: used, waiting: false });
            } else {
                self.attempts.lock().remove(&id);
            }
        }
        Ok(())
    }

    fn due(&self, record: &AccountRecord, retry_waiting: bool) -> bool {
        self.attempts.lock().get(&record.id).is_none_or(|attempt| {
            (retry_waiting && (attempt.waiting || attempt.generation.is_some_and(|used| {
                self.access.current_generation(&record.id).is_some_and(|current| current != used)
            }))) || !attempt.inputs.matches(record)
        })
    }
    /// Saves a built-in model list unless the account already holds exactly
    /// it; the record must be unchanged at the executing writer.
    async fn publish_builtin(
        &self,
        record: AccountRecord,
        models: &[DiscoveredModel],
        fetched_ms: i64,
        cancel: &CancellationToken,
    ) -> Result<(), StoreError> {
        let database = self.store.database.clone();
        let models = models.to_vec();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            if database.catalog_snapshot(&record.id)?.is_some_and(|snapshot| snapshot.ok && snapshot.models == models) {
                return Ok(());
            }
            let current = database.clone();
            let id = record.id.clone();
            database.save_catalog_snapshot_guarded(&id, fetched_ms, Some(models), move || {
                if cancel.is_cancelled() || current.get(&record.id).as_ref() != Some(&record) { return Ok(None); }
                Ok(Some(()))
            }).map(|_| ())
        })
        .await
        .map_err(|_| StoreError::Closed)?
    }

    async fn current_rule(
        &self,
        record: &crate::accounts::AccountRecord,
    ) -> Result<Option<crate::policy::AccountRule>, StoreError> {
        let database = self.store.database.clone();
        let record = record.clone();
        tokio::task::spawn_blocking(move || {
            if database.get(&record.id).as_ref() != Some(&record) {
                return Ok(None);
            }
            Ok(database.with_policy(|snapshot| {
                enabled(&record, &snapshot.policy).then(|| {
                    snapshot.policy.accounts.get(&record.id).cloned().unwrap_or_default()
                })
            }))
        })
        .await
        .map_err(|_| StoreError::Closed)?
    }
}

// Identity failures invalidate the discovery response. Capability failures are
// retained and classified per candidate by Catalog::build, not account-wide.
fn validate_models(models: &[DiscoveredModel]) -> Result<(), ProviderError> {
    let mut ids = std::collections::BTreeSet::new();
    for model in models {
        if !super::resolve::valid_id(&model.id) || !ids.insert(&model.id) {
            return Err(ProviderError::Decode(
                "invalid or duplicate model id".into(),
            ));
        }
    }
    Ok(())
}
/// Resolves when the access provider's credential revision advances; `false`
/// once it can no longer change. Never resolves without a provider signal.
async fn credential_change(receiver: &mut Option<watch::Receiver<u64>>) -> bool {
    match receiver {
        Some(receiver) => receiver.changed().await.is_ok(),
        None => std::future::pending().await,
    }
}
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
