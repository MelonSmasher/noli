//! Official-client usage reads. Probes never send inference or direct provider HTTP.
use super::{QuotaObservation, QuotaReader, QuotaSource};
use crate::{
    accounts::{AccountRecord, AccountState, AccountStore},
    auth::{AccessProvider, AuthError, lifecycle::AccountSettings, refresh::CredentialGeneration},
    ledger::store::GatewayStore,
    pricing::card::invalid,
    provider::{AccountCtx, Channel, ProviderError, ProviderFamily},
    store::StoreError,
};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

#[async_trait::async_trait]
pub trait NativeQuotaClient: Send + Sync {
    async fn quota(&self, account: &AccountCtx, cancel: &CancellationToken) -> Result<Value, ProviderError>;
    /// A machine without the official client never stands for election.
    fn available(&self, _family: ProviderFamily) -> bool { true }
}
#[async_trait::async_trait]
impl NativeQuotaClient for crate::provider::native_cli::NativeClientHost {
    async fn quota(&self, account: &AccountCtx, cancel: &CancellationToken) -> Result<Value, ProviderError> {
        crate::provider::native_cli::NativeClientHost::quota(self, account, cancel).await
    }
    fn available(&self, family: ProviderFamily) -> bool {
        crate::provider::native_cli::NativeClientHost::available(self, family)
    }
}
/// Only parsed allowlisted metadata crosses the fleet boundary, never provider JSON.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeSnapshot {
    pub observation: QuotaObservation,
    pub plan: Option<String>,
    /// Provider-confirmed absent windows, not fields omitted from a response.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub absent_windows: Vec<String>,
    /// A provider-confirmed complete model-bucket set; sparse native data is additive.
    #[serde(default, skip_serializing_if = "is_false")]
    pub model_windows_complete: bool,
    /// Present only in negotiated v2 telemetry; v1 producers omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<super::RecoveryEvidence>,
}
fn is_false(value: &bool) -> bool { !*value }

/// Provider errors are deliberately opaque; only a reported retry delay is retained.
#[derive(Debug)]
pub struct ProbeFailure {
    pub retry_after_ms: Option<u64>,
    /// Credential acquisition failed before any usage/profile dispatch.
    pub preflight: Option<AuthError>,
    error: StoreError,
}
impl From<StoreError> for ProbeFailure {
    fn from(error: StoreError) -> Self { Self { retry_after_ms: None, preflight: None, error } }
}
impl From<AuthError> for ProbeFailure {
    fn from(error: AuthError) -> Self {
        let retry_after_ms = match &error {
            AuthError::TokenEndpoint(error) => error.retry_after.map(|delay| delay.as_millis().min(u64::MAX as u128) as u64),
            _ => None,
        };
        Self { retry_after_ms, preflight: Some(error), error: invalid("Quota credentials unavailable.") }
    }
}
pub struct ProbeWorker {
    store: Arc<GatewayStore>,
    reader: QuotaReader,
    access: Arc<dyn AccessProvider>,
    settings: Arc<dyn AccountSettings>,
    native: Arc<dyn NativeQuotaClient>,
}
impl std::fmt::Debug for ProbeWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProbeWorker").finish_non_exhaustive()
    }
}
impl ProbeWorker {
    pub fn new(
        store: Arc<GatewayStore>,
        access: Arc<dyn AccessProvider>,
        settings: Arc<dyn AccountSettings>,
        native: Arc<dyn NativeQuotaClient>,
    ) -> Result<Self, StoreError> {
        Ok(Self { reader: QuotaReader::new(store.clone()), store, access, settings, native })
    }
    pub async fn probe(&self, account: &AccountRecord, at_ms: i64) -> Result<(), StoreError> {
        let cancel = tokio_util::sync::CancellationToken::new();
        let _cancel_on_drop = cancel.clone().drop_guard();
        if let Some((snapshot, generation)) = self.fetch_with_generation(account, at_ms).await.map_err(|failure| failure.error)? {
            let (reader, store, settings, access, account) = (
                self.reader.clone(), self.store.clone(), self.settings.clone(), self.access.clone(), account.clone(),
            );
            tokio::task::spawn_blocking(move || {
                observe_granted(&reader, store, settings, access, account, snapshot, generation, cancel)
            }).await.map_err(|_| StoreError::Closed)??;
        }
        Ok(())
    }
    pub fn observe(&self, account: &AccountRecord, snapshot: ProbeSnapshot) -> Result<(), StoreError> {
        if !self.enabled(account)? { return Ok(()); }
        observe(&self.reader, account, snapshot)
    }
    /// Publish a native result with its actual grant stamp. The auth
    /// permit is tried inside each executing mutation, not across writer waits.
    pub fn observe_granted(&self, account: &AccountRecord, snapshot: ProbeSnapshot, generation: CredentialGeneration, cancel: tokio_util::sync::CancellationToken) -> Result<(), StoreError> {
        observe_granted(&self.reader, self.store.clone(), self.settings.clone(), self.access.clone(), account.clone(), snapshot, generation, cancel)
    }
    /// The fleet owner validates membership, generation, cancellation and
    /// eligibility inside each executing writer mutation. The callback may
    /// query only the provided connection and must never wait for another job.
    pub fn observe_fenced<G: Send + 'static>(
        &self,
        account: &AccountRecord,
        snapshot: ProbeSnapshot,
        permit: impl Fn(&rusqlite::Connection) -> Result<Option<G>, StoreError> + Clone + Send + 'static,
    ) -> Result<(), StoreError> {
        let at = snapshot.observation.observed_ms;
        let recovery = (snapshot.observation.source == QuotaSource::Probe).then_some(snapshot.recovery).flatten();
        self.reader.observe_probe_fenced(&account.id, snapshot.observation, snapshot.absent_windows, snapshot.model_windows_complete, permit.clone())?;
        if let Some(recovery) = recovery {
            self.reader.observe_recovery(&account.id, recovery, at, permit.clone())?;
        }
        if let Some(plan) = snapshot.plan {
            self.store.observe_account_plan_fenced(&account.id, &plan, at, permit)?;
        }
        Ok(())
    }
    /// Fetching and applying are separate so the server can fence revocation after I/O.
    pub async fn fetch(&self, account: &AccountRecord, at_ms: i64) -> Result<Option<ProbeSnapshot>, ProbeFailure> {
        Ok(self.fetch_with_generation(account, at_ms).await?.map(|(snapshot, _)| snapshot))
    }
    /// Local callers retain the actual dispatched grant for writer-time checks.
    /// Fleet callers additionally fence the signed credential version and lease.
    pub async fn fetch_with_generation(&self, account: &AccountRecord, at_ms: i64) -> Result<Option<(ProbeSnapshot, CredentialGeneration)>, ProbeFailure> {
        if !self.current_async(account, None).await? { return Ok(None); }
        let grant = self.access.access(&account.id).await?;
        let generation = grant.generation;
        if !self.current_async(account, Some(generation)).await? { return Ok(None); }
        let settings = self.settings.clone();
        let id = account.id.clone();
        let rule = tokio::task::spawn_blocking(move || settings.rule(&id)).await.map_err(|_| StoreError::Closed)??;
        let context = AccountCtx { record: account.clone(), access: grant, proxy: rule.proxy, headers: Default::default() };
        let cancel = CancellationToken::new();
        let _stop_on_drop = cancel.clone().drop_guard();
        let read = self.native.quota(&context, &cancel);
        tokio::pin!(read);
        // A time-bounded security fence exists only during an active native read.
        let mut fence = tokio::time::interval(Duration::from_millis(250));
        fence.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let value = loop {
            tokio::select! {
                biased;
                _ = fence.tick() => {
                    if !self.current_async(account, Some(generation)).await? { return Ok(None); }
                },
                result = &mut read => break result,
            }
        }.map_err(|error| {
            let retry_after_ms = match error { ProviderError::Upstream { retry_after_ms, .. } => retry_after_ms, _ => None };
            ProbeFailure { retry_after_ms, preflight: None, error: invalid("Native client usage unavailable.") }
        })?;
        if !self.current_async(account, Some(generation)).await? { return Ok(None); }
        let snapshot = super::native::parse(account.family, &value, at_ms)
            .ok_or_else(|| invalid("Native client reported no usage information."))?;
        Ok(Some((snapshot, generation)))
    }
    async fn current_async(&self, account: &AccountRecord, generation: Option<CredentialGeneration>) -> Result<bool, StoreError> {
        let (store, settings, access, account) = (self.store.clone(), self.settings.clone(), self.access.clone(), account.clone());
        tokio::task::spawn_blocking(move || {
            Ok(enabled(&store, settings.as_ref(), &account)?
                && generation.is_none_or(|generation| access.current_generation(&account.id).is_none_or(|current| current == generation)))
        }).await.map_err(|_| StoreError::Closed)?
    }
    /// Reads usage itself: Codex always, Claude unless its checks are off,
    /// and only with the official client on this machine.
    pub fn enabled(&self, account: &AccountRecord) -> Result<bool, StoreError> {
        Ok(enabled(&self.store, self.settings.as_ref(), account)? && self.native.available(account.family))
    }
    pub fn accepts(&self, account: &AccountRecord) -> Result<bool, StoreError> {
        accepts(&self.store, self.settings.as_ref(), account)
    }
}

/// Whether this machine may store and show usage results for the account,
/// whichever machine read them. The Claude usage-check setting never hides them.
fn accepts(store: &GatewayStore, settings: &dyn AccountSettings, account: &AccountRecord) -> Result<bool, StoreError> {
    let Some(current) = store.get(&account.id) else { return Ok(false); };
    Ok(matches!(current.family, ProviderFamily::OpenAi | ProviderFamily::Anthropic)
        && current.state == AccountState::Ready
        && current.channel == Channel::Subscription
        && current.family == account.family
        && current.sync == account.sync
        && current.secret == account.secret
        && settings.rule(&account.id)?.enabled)
}

/// Whether this machine may read usage itself: Codex always, Claude unless
/// its background usage checks are turned off for this machine.
fn enabled(store: &GatewayStore, settings: &dyn AccountSettings, account: &AccountRecord) -> Result<bool, StoreError> {
    Ok(accepts(store, settings, account)?
        && (account.family != ProviderFamily::Anthropic || store.with_policy(|policy| policy.policy.background_usage_polling)))
}

fn observe(reader: &QuotaReader, account: &AccountRecord, snapshot: ProbeSnapshot) -> Result<(), StoreError> {
    let at_ms = snapshot.observation.observed_ms;
    let recovery = (snapshot.observation.source == QuotaSource::Probe).then_some(snapshot.recovery).flatten();
    reader.observe_probe(&account.id, snapshot.observation, snapshot.absent_windows, snapshot.model_windows_complete)?;
    if let Some(recovery) = recovery {
        reader.observe_recovery(&account.id, recovery, at_ms, |_| Ok(Some(())))?;
    }
    if let Some(plan) = snapshot.plan {
        reader.observe_plan(&account.id, &plan, at_ms)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn observe_granted(
    reader: &QuotaReader,
    store: Arc<GatewayStore>,
    settings: Arc<dyn AccountSettings>,
    access: Arc<dyn AccessProvider>,
    account: AccountRecord,
    snapshot: ProbeSnapshot,
    generation: CredentialGeneration,
    cancel: tokio_util::sync::CancellationToken,
) -> Result<(), StoreError> {
    let id = account.id.clone();
    let plan_store = store.clone();
    let permit = move || {
        if cancel.is_cancelled() { return Ok(None); }
        let guard = access.try_lock_generation(&account.id);
        if let Some(current) = access.current_generation(&account.id)
            && (guard.is_none() || current != generation)
        {
            return Ok(None);
        }
        Ok(enabled(&store, settings.as_ref(), &account)?.then_some(guard))
    };
    let at = snapshot.observation.observed_ms;
    let recovery = (snapshot.observation.source == QuotaSource::Probe).then_some(snapshot.recovery).flatten();
    reader.observe_probe_guarded(&id, snapshot.observation, snapshot.absent_windows, snapshot.model_windows_complete, permit.clone())?;
    if let Some(recovery) = recovery {
        reader.observe_recovery(&id, recovery, at, { let permit = permit.clone(); move |_| permit() })?;
    }
    if let Some(plan) = snapshot.plan {
        plan_store.observe_account_plan_guarded(&id, &plan, at, permit)?;
    }
    Ok(())
}
