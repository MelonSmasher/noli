//! Per-account refresh serialization, durable rotation and refresh-lease gating.
//! Canonical-read failure after a confirmed provider rejection preserves fenced
//! local sign-in-required state and returns the recovery error. Preflight failure,
//! superseded authority, and cancellation do not establish a local rejection.
use super::{
    AccessGrant, AccessProvider, AuthError, AuthHeader, CredentialVault,
    OAuthTokenSet, RefreshGate, SecretMaterial,
};
use super::{
    keycheck::api_key_header,
    lifecycle::{AccountSettings, now_ms},
    native::{NativeCredentialClient, OAuthError},
};
use crate::accounts::{AccountState, AccountStore};
use crate::ids::AccountId;
use crate::provider::{Channel, ProviderFamily};
use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, watch};
use tokio_util::sync::CancellationToken;

/// Non-secret lifecycle consumers. Credential replacement retires stale native
/// admissions; removal additionally cancels already-dispatched native work.
pub trait CredentialObserver: Send + Sync {
    /// Credentials changed (sign-in, sync or refresh). `material` is present
    /// when the replacing caller already has it in memory.
    fn replaced(&self, account: &AccountId, material: Option<&SecretMaterial>);
    /// The account and its credential were removed from this machine.
    fn removed(&self, account: &AccountId);
    /// A native profile refetch updated nonsecret profile facts of the same
    /// credential (not a sign-in boundary).
    fn profile_updated(&self, _account: &AccountId, _material: &SecretMaterial) {}
}

/// Single-machine default. Credential sync replaces it with its lease gate.
#[derive(Debug)]
pub struct AlwaysRefreshGate;
impl RefreshGate for AlwaysRefreshGate {
    fn may_refresh(&self, _: &AccountId) -> bool {
        true
    }
    fn published(&self, _: &AccountId, _: &OAuthTokenSet) {}
}

type RefreshResult = Result<AccessGrant, AuthError>;
#[derive(Clone)]
struct FlightOutcome {
    grant: AccessGrant,
    source_generation: CredentialGeneration,
    oauth: bool,
    access_changed: bool,
    refreshed: bool,
}
type FlightResult = watch::Receiver<Option<Result<FlightOutcome, AuthError>>>;

/// Opaque credential generation: the vault CAS revision when durable, local otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct CredentialGeneration(uuid::Uuid);
impl CredentialGeneration {
    /// Reuses the vault's existing nonsecret CAS revision; never derive from tokens.
    pub fn from_revision(revision: uuid::Uuid) -> Self { Self(revision) }
}
impl Default for CredentialGeneration {
    fn default() -> Self { Self(uuid::Uuid::new_v4()) }
}

/// One dispatch's independent material and lease binding. Never reused for a
/// canonical-family retry, even if that retry happens in the same flight.
#[derive(Clone)]
struct RefreshFence {
    account: AccountId,
    material: CredentialGeneration,
    epoch: u64,
    gate: Arc<dyn RefreshGate>,
}

#[derive(Default)]
struct AccountSlot {
    lock: Arc<AsyncMutex<()>>,
    flight: Mutex<Option<FlightResult>>,
    generation: Mutex<CredentialGeneration>,
    // Root and latest stamp of locally initialized/refreshed material only.
    // Explicit replacement clears this bounded, nonsecret completion lineage.
    lineage: Mutex<Option<(CredentialGeneration, CredentialGeneration)>>,
    waiters: std::sync::atomic::AtomicUsize,
}

/// The detached transaction owns a flight marker, never a mutex across I/O.
struct RefreshFlight { slot: Arc<AccountSlot> }

struct AccessWaiter(Arc<AccountSlot>);
impl AccessWaiter {
    fn new(slot: Arc<AccountSlot>) -> Self {
        slot.waiters.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self(slot)
    }
}
impl Drop for AccessWaiter {
    fn drop(&mut self) { self.0.waiters.fetch_sub(1, std::sync::atomic::Ordering::AcqRel); }
}
impl Drop for RefreshFlight {
    fn drop(&mut self) {
        self.slot.flight.lock().take();
    }
}

/// Provider-owned service-account exchange. Called under the account refresh lock;
/// the JSON stays in zeroizing memory and must never be persisted outside the vault.
#[async_trait]
pub trait ServiceAccountAccess: Send + Sync {
    async fn access(
        &self,
        account: &crate::accounts::AccountRecord,
        material: zeroize::Zeroizing<String>,
        force: bool,
    ) -> Result<AccessGrant, AuthError>;
}

/// Access tokens are read from the vault under one account lock, so a synced
/// token or another local refresh is observed before deciding to renew.
#[derive(Clone)]
pub struct RefreshAccessProvider {
    accounts: Arc<dyn AccountStore>,
    vault: Arc<dyn CredentialVault>,
    client: Arc<dyn NativeCredentialClient>,
    gate: Arc<RwLock<Arc<dyn RefreshGate>>>,
    settings: Arc<RwLock<Option<Arc<dyn AccountSettings>>>>,
    locks: Arc<Mutex<HashMap<AccountId, Arc<AccountSlot>>>>,
    invalidated: Arc<Mutex<HashSet<AccountId>>>,
    failed_until: Arc<Mutex<HashMap<AccountId, (i64, AuthError)>>>,
    service_accounts: Arc<RwLock<Option<Arc<dyn ServiceAccountAccess>>>>,
    /// When each account's credential next needs attention, learned from its
    /// last vault read. The proactive scan skips accounts until then, so an
    /// idle tick reads no secrets. Replacement and invalidation clear it.
    next_due: Arc<Mutex<HashMap<AccountId, i64>>>,
    /// Advances on credential replacement and sync-admission changes, so
    /// consumers such as model discovery retry without polling.
    credentials: Arc<watch::Sender<u64>>,
    observers: Arc<Mutex<Vec<std::sync::Weak<dyn CredentialObserver>>>>,
}
impl std::fmt::Debug for RefreshAccessProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefreshAccessProvider")
            .finish_non_exhaustive()
    }
}
impl RefreshAccessProvider {
    /// Uses official clients for subscription login and token renewal.
    pub fn new(
        accounts: Arc<dyn AccountStore>,
        vault: Arc<dyn CredentialVault>,
        client: Arc<dyn NativeCredentialClient>,
        gate: Arc<dyn RefreshGate>,
    ) -> Self {
        Self {
            accounts,
            vault,
            client,
            gate: Arc::new(RwLock::new(gate)),
            settings: Arc::default(),
            locks: Arc::default(),
            invalidated: Arc::default(),
            failed_until: Arc::default(),
            service_accounts: Arc::default(),
            next_due: Arc::default(),
            credentials: Arc::new(watch::Sender::new(0)),
            observers: Arc::default(),
        }
    }
    fn grant(&self, _family: ProviderFamily, tokens: OAuthTokenSet, generation: CredentialGeneration) -> AccessGrant {
        AccessGrant { generation, scopes: tokens.scopes, header: AuthHeader::Bearer(tokens.access),
        expires_ms: (tokens.expires_ms != i64::MAX).then_some(tokens.expires_ms),  }
    }
    /// Installs GW-CREDSYNC's live single-writer lease policy.
    pub fn set_gate(&self, gate: Arc<dyn RefreshGate>) {
        *self.gate.write() = gate;
        self.credentials_changed();
    }
    /// Installs the same effective fleet/machine policy used by account management.
    /// Until installed, credential access and proactive scans fail closed.
    pub fn set_settings(&self, settings: Arc<dyn AccountSettings>) {
        *self.settings.write() = Some(settings);
        self.credentials_changed();
    }
    fn ensure_enabled(&self, account: &AccountId) -> Result<(), AuthError> {
        let record = self.accounts.get(account)
            .ok_or_else(|| AuthError::UnknownAccount(account.clone()))?;
        if record.state != AccountState::Ready {
            return Err(AuthError::NeedsSignIn(account.clone()));
        }
        let settings = self.settings.read().clone()
            .ok_or_else(|| AuthError::MissingCredential(account.clone()))?;
        if !settings.rule(account)
            .map_err(|_| AuthError::Refresh("The account policy could not be read.".into()))?
            .enabled
        {
            return Err(AuthError::MissingCredential(account.clone()));
        }
        Ok(())
    }
    /// Installs the provider's in-process service-account token exchange.
    pub fn set_service_account_access(&self, provider: Arc<dyn ServiceAccountAccess>) {
        *self.service_accounts.write() = Some(provider);
    }
    /// Publishes a persisted interactive replacement while its account is locked.
    pub async fn saved(
        &self,
        account: &AccountId,
        material: &SecretMaterial,
    ) -> Result<(), AuthError> {
        let gate = self.gate.read().clone();
        gate.saved(account, material).await
    }
    /// Records a user-approved fleet withdrawal under the account lock.
    pub async fn withdraw(&self, account: &AccountId, retain_local: bool) -> Result<(), AuthError> {
        let gate = self.gate.read().clone();
        gate.withdraw(account, retain_local).await
    }
    /// Serializes reconnect, removal and refresh for the same account.
    pub async fn lock_account(&self, id: &AccountId) -> OwnedMutexGuard<()> {
        let slot = self.slot(id);
        loop {
            let guard = slot.lock.clone().lock_owned().await;
            let running = slot.flight.lock().clone();
            if let Some(result) = running {
                drop(guard);
                let _ = await_refresh(result).await;
            } else { return guard; }
        }
    }
    /// Access for completion work belonging to one saved credential generation.
    /// Initialization or rotation may advance the stamp in an earlier flight;
    /// an unrelated replacement must not authorize the older completion.
    /// Callers still fence publication with the returned grant's generation.
    pub async fn access_from_generation(&self, account: &AccountId, generation: CredentialGeneration) -> Result<Option<AccessGrant>, AuthError> {
        self.ensure_enabled(account)?;
        if !self.gate.read().may_access(account) {
            return Err(AuthError::MissingCredential(account.clone()));
        }
        let slot = self.slot(account);
        let waiter = AccessWaiter::new(slot.clone());
        let guard = slot.lock.clone().lock_owned().await;
        let running = slot.flight.lock().clone();
        let outcome = if let Some(result) = running {
            drop(guard);
            await_refresh(result).await?
        } else {
            let current = self.generation(account);
            if current != generation && *slot.lineage.lock() != Some((generation, current)) { return Ok(None); }
            self.access_locked(account, false, None, slot, guard).await?
        };
        self.ensure_enabled(account)?;
        if !self.gate.read().may_access(account) {
            return Err(AuthError::MissingCredential(account.clone()));
        }
        let same_material = outcome.source_generation == generation && outcome.grant.generation == generation;
        let derived_material = *waiter.0.lineage.lock() == Some((generation, outcome.grant.generation));
        Ok((same_material || derived_material).then_some(outcome.grant))
    }
    fn slot(&self, id: &AccountId) -> Arc<AccountSlot> {
        self.locks.lock().entry(id.clone()).or_default().clone()
    }
    async fn access_single_flight(&self, account: &AccountId, force: bool) -> RefreshResult {
        loop {
            let outcome = self.access_flight(account, force, None).await?;
            if force && outcome.oauth && !outcome.refreshed { continue; }
            return Ok(outcome.grant);
        }
    }
    async fn access_flight(&self, account: &AccountId, force: bool, rejected: Option<CredentialGeneration>) -> Result<FlightOutcome, AuthError> {
        self.ensure_enabled(account)?;
        let slot = self.slot(account);
        let _waiter = AccessWaiter::new(slot.clone());
        let running = slot.flight.lock().clone();
        if let Some(result) = running { return await_refresh(result).await; }
        let guard = slot.lock.clone().lock_owned().await;
        let running = slot.flight.lock().clone();
        if let Some(result) = running {
            drop(guard);
            return await_refresh(result).await;
        }
        self.access_locked(account, force, rejected, slot, guard).await
    }
    /// Clears failure/invalidation state and fences work using the old credential.
    /// Credential replacement callers hold this account's lock until publication.
    pub fn replaced(&self, id: &AccountId) {
        self.replace_material(id);
        self.notify(|observer| observer.replaced(id, None));
    }
    /// `replaced`, also handing the new material's non-secret facts to observers.
    pub fn replaced_with(&self, id: &AccountId, material: &SecretMaterial) {
        self.replace_material(id);
        self.notify(|observer| observer.replaced(id, Some(material)));
    }
    /// The account and its stored credential were removed.
    pub fn removed(&self, id: &AccountId) {
        self.notify(|observer| observer.removed(id));
    }
    /// Registers a lifecycle observer; dropped observers are pruned lazily.
    pub fn observe_credentials(&self, observer: std::sync::Weak<dyn CredentialObserver>) {
        let mut observers = self.observers.lock();
        observers.retain(|existing| existing.strong_count() > 0);
        observers.push(observer);
    }
    fn notify(&self, event: impl Fn(&dyn CredentialObserver)) {
        // Never call out under the registry lock.
        let live: Vec<_> = {
            let mut observers = self.observers.lock();
            observers.retain(|existing| existing.strong_count() > 0);
            observers.iter().filter_map(std::sync::Weak::upgrade).collect()
        };
        for observer in live { event(observer.as_ref()); }
    }
    /// Material changed without a sign-in boundary (canonical fleet pull of
    /// the same lineage): fence old work, but report no replacement.
    fn replace_material(&self, id: &AccountId) {
        self.replace_generation(id, false);
        self.credentials_changed();
    }
    /// Called by the installed gate when credentials it previously refused may
    /// now be usable (for example, credential sync admission opening).
    pub fn credentials_changed(&self) {
        self.credentials.send_modify(|revision| *revision = revision.wrapping_add(1));
    }
    fn replace_generation(&self, id: &AccountId, retain_lineage: bool) -> CredentialGeneration {
        let generation = self.persistent_generation(id).unwrap_or_default();
        let slot = self.slot(id);
        {
            let mut current = slot.generation.lock();
            let mut lineage = slot.lineage.lock();
            *lineage = if retain_lineage {
                let root = lineage.as_ref().filter(|(_, latest)| *latest == *current)
                    .map_or(*current, |(root, _)| *root);
                Some((root, generation))
            } else { None };
            *current = generation;
        }
        self.invalidated.lock().remove(id);
        self.failed_until.lock().remove(id);
        self.next_due.lock().remove(id);
        generation
    }
    /// Replacement changes the material stamp; invalidation clears the schedule.
    /// Neither may let an earlier vault read reinstall a stale deadline.
    fn schedule(&self, id: &AccountId, due_ms: i64, generation: CredentialGeneration) {
        let mut next_due = self.next_due.lock();
        if self.generation(id) == generation && !self.invalidated.lock().contains(id) {
            next_due.insert(id.clone(), due_ms);
        }
    }
    /// Capture and recheck under the account lock when publishing derived state.
    pub fn generation(&self, id: &AccountId) -> CredentialGeneration {
        self.persistent_generation(id).unwrap_or_else(|| *self.slot(id).generation.lock())
    }
    /// Lease-holder rotation used when another machine loses credential grants.
    pub async fn force_refresh(&self, account: &AccountId) -> Result<AccessGrant, AuthError> {
        self.access_single_flight(account, true).await
    }

    /// Called by credential sync after a peer's grant is revoked. Rotating
    /// providers renew only on the lease holder; other credentials require
    /// replacement at the provider rather than pretending local deletion revokes them.
    pub async fn revoked_peer(&self, account: &AccountId) -> Result<(), AuthError> {
        let generation = self.generation(account);
        let mut record = self
            .accounts
            .get(account)
            .ok_or_else(|| AuthError::UnknownAccount(account.clone()))?;
        let material = self
            .vault
            .get(&record.secret)
            .await?
            .ok_or_else(|| AuthError::MissingCredential(account.clone()))?;
        if self.generation(account) != generation { return Err(AuthError::AwaitingRefresh(account.clone())); }
        // Recipient removal still reseals the envelope, but there is no
        // provider credential to rotate or ask the user to replace.
        if matches!(material, SecretMaterial::NoKey) {
            return Ok(());
        }
        let rotates = matches!(&material, SecretMaterial::OAuth(tokens) if tokens.refresh.is_some())
            && super::native::supported(record.family, &record.channel);
        if rotates {
            match self.force_refresh(account).await {
                Ok(_) => return Ok(()),
                Err(AuthError::TokenEndpoint(super::TokenEndpointError { category: super::TokenErrorCategory::Unsupported, .. })) => {},
                Err(error) => return Err(error),
            }
        }
        record.state = AccountState::Error {
            code: "credential_replacement_required".into(),
        };
        record.updated_ms = now_ms();
        let store = self.accounts.clone();
        let fence = self.bind_refresh(account)?;
        let cancel = CancellationToken::new();
        let _cancel_on_drop = cancel.clone().drop_guard();
        let valid = self.rejection_check(&fence, move || !cancel.is_cancelled());
        tokio::task::spawn_blocking(move || store.upsert_if(record, valid).map(|_| ()))
            .await
            .map_err(|_| AuthError::Refresh("The account status could not be saved.".into()))?
            .map_err(|_| AuthError::Refresh("The account status could not be saved.".into()))
    }
    async fn access_locked(
        &self, account: &AccountId, force: bool, rejected: Option<CredentialGeneration>,
        slot: Arc<AccountSlot>, guard: OwnedMutexGuard<()>,
    ) -> Result<FlightOutcome, AuthError> {
        let (sender, result) = watch::channel(None);
        *slot.flight.lock() = Some(result.clone());
        let flight = RefreshFlight { slot };
        // All account mutation owners wait for this marker. No mutex guard
        // survives into credential I/O, provider dispatch or writer queueing.
        drop(guard);
        let owner = self.clone();
        let account = account.clone();
        tokio::spawn(async move {
            let outcome = owner.access_material(&account, force, rejected).await;
            drop(flight);
            sender.send_replace(Some(outcome));
        });
        await_refresh(result).await
    }

    async fn access_material(&self, account: &AccountId, force: bool, rejected: Option<CredentialGeneration>) -> Result<FlightOutcome, AuthError> {
        self.ensure_enabled(account)?;
        let mut record = self.accounts.get(account).ok_or_else(|| AuthError::UnknownAccount(account.clone()))?;
        let snapshot = if super::native::supported(record.family, &record.channel) {
            self.vault.ensure_versioned_snapshot(&record.secret).await?
        } else {
            self.vault.snapshot(&record.secret).await?
        };
        let (secret, durable_generation) = snapshot.ok_or_else(|| AuthError::MissingCredential(account.clone()))?;
        let generation = durable_generation.unwrap_or_else(|| self.generation(account));
        *self.slot(account).generation.lock() = generation;
        self.ensure_enabled(account)?;
        let force = force || rejected == Some(generation);
        let plain = |grant| FlightOutcome { grant, source_generation: generation, oauth: false, access_changed: false, refreshed: false };
        let tokens = match secret {
            SecretMaterial::NoKey => {
                if record.family != ProviderFamily::OpenAiCompatible || !matches!(record.channel, Channel::Custom { .. }) {
                    return Err(AuthError::MissingCredential(account.clone()));
                }
                self.schedule(account, i64::MAX, generation);
                return Ok(plain(AccessGrant { generation, scopes: super::GrantedScopes::Unknown,
                    header: AuthHeader::None, expires_ms: None }));
            }
            SecretMaterial::ApiKey(key) => {
                self.schedule(account, i64::MAX, generation);
                return Ok(plain(AccessGrant { generation, scopes: super::GrantedScopes::Unknown,
                    header: api_key_header(record.family, key.to_string()), expires_ms: None }));
            }
            SecretMaterial::ServiceAccount(material) => {
                let provider = self.service_accounts.read().clone().ok_or_else(|| AuthError::Refresh("This account requires the Vertex credential adapter.".into()))?;
                let force = force || self.invalidated.lock().contains(account);
                let mut grant = provider.access(&record, material, force).await?;
                grant.generation = generation;
                self.schedule(account, grant.expires_ms.map_or(i64::MAX, |end| end.saturating_sub(60_000)), generation);
                return Ok(plain(grant));
            }
            SecretMaterial::OAuth(tokens) => tokens,
        };
        if super::lifecycle::missing_inference_scope(&record, &tokens.scopes) {
            self.record_scope_limit(&mut record, &tokens.scopes, generation).await?;
            return Err(AuthError::NeedsSignIn(account.clone()));
        }
        if !super::native::supported(record.family, &record.channel) {
            return Err(AuthError::Refresh("This subscription integration has been removed.".into()));
        }
        let refresh = force || self.invalidated.lock().contains(account) || refresh_due(record.family, &tokens, now_ms());
        if !refresh {
            self.schedule(account, refresh_at(record.family, &tokens), generation);
            let grant = self.grant(record.family, tokens, generation);
            return Ok(FlightOutcome { grant, source_generation: generation,
                oauth: true, access_changed: false, refreshed: false });
        }
        // Retain the one prior access value only while this rotating flight
        // computes replay eligibility; never store/hash it in routing metadata.
        let previous_access = tokens.access.clone();
        let grant = self.access_oauth(account, record, tokens, force, rejected).await?;
        let access_changed = matches!(&grant.header, AuthHeader::Bearer(value) if *value != previous_access);
        Ok(FlightOutcome { grant, source_generation: generation, oauth: true, access_changed, refreshed: refresh })
    }

    async fn access_oauth(
        &self,
        account: &AccountId,
        mut record: crate::accounts::AccountRecord,
        mut tokens: OAuthTokenSet,
        force: bool,
        rejected_generation: Option<CredentialGeneration>,
    ) -> RefreshResult {
        self.ensure_enabled(account)?;
        let now = now_ms();
        let invalidated = self.invalidated.lock().contains(account);
        let due = refresh_due(record.family, &tokens, now);
        if !force && !invalidated && !due {
            self.schedule(account, refresh_at(record.family, &tokens), self.generation(account));
            return Ok(self.grant(record.family, tokens, self.generation(account)));
        }
        let gate = self.gate.read().clone();
        self.ensure_enabled(account)?;
        if tokens.expires_ms.saturating_sub(now) <= canonical_window(record.family)
            && let Some((canonical, valid)) = self.canonical_snapshot(account, gate.clone()).await?
            && canonical.expires_ms > tokens.expires_ms
        {
            self.store_tokens(account, &record.secret, &canonical, valid).await?;
            tokens = canonical;
            self.replace_material(account);
            if super::lifecycle::missing_inference_scope(&record, &tokens.scopes) {
                self.record_scope_limit(&mut record, &tokens.scopes, self.generation(account)).await?;
                return Err(AuthError::NeedsSignIn(account.clone()));
            }
            // Adopted canonical material outside the lazy window needs no POST.
            if lazy_refresh(record.family) && !force && !invalidated && !refresh_due(record.family, &tokens, now) {
                return Ok(self.grant(record.family, tokens, self.generation(account)));
            }
        }
        if !gate.may_refresh(account) {
            // Lazy refresh is caused by use: a follower that is about to use
            // a near-expiry Claude token, or whose token inference rejected,
            // asks the lease holder and adopts the rotation it publishes.
            if lazy_refresh(record.family)
                && let Some(adopted) = self.demand_refresh(account, &mut record, &tokens, gate.clone(), force || invalidated).await?
            {
                return Ok(adopted);
            }
            return if tokens.expires_ms > now && !invalidated && !force {
                Ok(self.grant(record.family, tokens, self.generation(account)))
            } else {
                Err(AuthError::AwaitingRefresh(account.clone()))
            };
        }
        let cached_failure = self.failed_until.lock().get(account).cloned();
        if let Some((until, error)) = cached_failure.filter(|(until, _)| *until > now) {
            self.schedule(account, until, self.generation(account));
            return if tokens.expires_ms > now && !force && !invalidated {
                Ok(self.grant(record.family, tokens, self.generation(account)))
            } else {
                Err(error)
            };
        }
        if tokens.refresh.is_none() {
            if tokens.expires_ms > now && !invalidated && !force {
                return Ok(self.grant(record.family, tokens, self.generation(account)));
            }
            let fence = self.bind_refresh(account)?;
            self.needs_sign_in(&mut record, self.waiter_rejection_check(&fence)).await?;
            return Err(AuthError::NeedsSignIn(account.clone()));
        }
        self.ensure_enabled(account)?;
        // A lease may change while waiting for the account mutex or vault.
        if !self.gate.read().may_refresh(account) {
            return Err(AuthError::AwaitingRefresh(account.clone()));
        }
        self.rotate(account, record, tokens, force, invalidated, rejected_generation).await
    }

    /// Demand-driven fleet refresh: ask the lease holder, then adopt the
    /// rotation it published. `None` keeps the follower's ordinary outcome
    /// (its still-valid token, or `AwaitingRefresh`).
    async fn demand_refresh(
        &self,
        account: &AccountId,
        record: &mut crate::accounts::AccountRecord,
        tokens: &OAuthTokenSet,
        gate: Arc<dyn RefreshGate>,
        rejected: bool,
    ) -> Result<Option<AccessGrant>, AuthError> {
        if !self.has_waiters(account) || !gate.request_refresh(account, rejected).await? {
            return Ok(None);
        }
        self.ensure_enabled(account)?;
        let Some((canonical, valid)) = self.canonical_snapshot(account, gate).await? else { return Ok(None) };
        if canonical.access == tokens.access {
            return Ok(None);
        }
        self.store_tokens(account, &record.secret, &canonical, valid).await?;
        self.replace_material(account);
        if super::lifecycle::missing_inference_scope(record, &canonical.scopes) {
            self.record_scope_limit(record, &canonical.scopes, self.generation(account)).await?;
            return Err(AuthError::NeedsSignIn(account.clone()));
        }
        self.schedule(account, refresh_at(record.family, &canonical), self.generation(account));
        Ok(Some(self.grant(record.family, canonical, self.generation(account))))
    }

    /// Lease-holder side of demand-driven refresh, requested by a fleet
    /// follower about to use this account. Shares the account's single
    /// flight. Without `rejected` it renews only inside the native lazy
    /// threshold; with it, only while the current material is still the one
    /// observed here (a peer cannot force a second rotation of fresh tokens).
    pub async fn refresh_for_peer(&self, account: &AccountId, rejected: bool) -> Result<(), AuthError> {
        self.ensure_enabled(account)?;
        let gate = self.gate.read().clone();
        if !gate.may_access(account) || !gate.may_refresh(account) {
            return Err(AuthError::AwaitingRefresh(account.clone()));
        }
        let observed = self.generation(account);
        self.access_flight(account, false, rejected.then_some(observed)).await.map(|_| ())
    }

    fn bind_refresh(&self, account: &AccountId) -> Result<RefreshFence, AuthError> {
        self.ensure_enabled(account)?;
        let gate = self.gate.read().clone();
        let fence = RefreshFence {
            account: account.clone(), material: self.generation(account),
            epoch: gate.generation(account), gate,
        };
        self.check_refresh(&fence)?;
        Ok(fence)
    }

    fn check_refresh(&self, fence: &RefreshFence) -> Result<(), AuthError> {
        let installed = self.gate.read().clone();
        if self.generation(&fence.account) != fence.material
            || !Arc::ptr_eq(&installed, &fence.gate)
            || !fence.gate.current(&fence.account, fence.epoch)
        {
            return Err(AuthError::AwaitingRefresh(fence.account.clone()));
        }
        Ok(())
    }

    fn rotation_check(&self, fence: &RefreshFence) -> super::RejectionCheck {
        let owner = self.clone();
        let fence = fence.clone();
        Arc::new(move || owner.check_refresh(&fence).is_ok())
    }
    async fn canonical_snapshot(&self, account: &AccountId, gate: Arc<dyn RefreshGate>) -> Result<Option<(OAuthTokenSet, super::RejectionCheck)>, AuthError> {
        let generation = self.generation(account);
        let Some(canonical) = gate.canonical(account).await? else { return Ok(None); };
        let epoch = canonical.epoch;
        let owner = self.clone();
        let id = account.clone();
        let valid: super::RejectionCheck = Arc::new(move || {
            owner.generation(&id) == generation && gate.generation(&id) == epoch
                && gate.may_access(&id) && Arc::ptr_eq(&owner.gate.read(), &gate)
        });
        if !valid() { return Err(AuthError::AwaitingRefresh(account.clone())); }
        Ok(Some((canonical.tokens, valid)))
    }
    async fn store_tokens(&self, account: &AccountId, key: &super::SecretRef, tokens: &OAuthTokenSet, valid: super::RejectionCheck) -> Result<(), AuthError> {
        if !self.vault.put_if(key, &SecretMaterial::OAuth(tokens.clone()), valid).await? {
            return Err(AuthError::AwaitingRefresh(account.clone()));
        }
        self.notify(|observer| observer.replaced(account, None));
        Ok(())
    }

    fn has_waiters(&self, account: &AccountId) -> bool {
        self.slot(account).waiters.load(std::sync::atomic::Ordering::Acquire) != 0
    }
    fn rejection_check(&self, fence: &RefreshFence, live: impl Fn() -> bool + Send + Sync + 'static) -> super::RejectionCheck {
        let owner = self.clone();
        let fence = fence.clone();
        Arc::new(move || live() && owner.ensure_enabled(&fence.account).is_ok() && owner.check_refresh(&fence).is_ok())
    }
    fn waiter_rejection_check(&self, fence: &RefreshFence) -> super::RejectionCheck {
        let slot = self.slot(&fence.account);
        self.rejection_check(fence, move || slot.waiters.load(std::sync::atomic::Ordering::Acquire) != 0)
    }

    async fn rotate(
        &self,
        account: &AccountId,
        mut record: crate::accounts::AccountRecord,
        mut tokens: OAuthTokenSet,
        force: bool,
        invalidated: bool,
        rejected_generation: Option<CredentialGeneration>,
    ) -> RefreshResult {
        for secondary in [false, true] {
            if !self.has_waiters(account) { return Err(token_error(OAuthError::Cancelled)); }
            // Only dispatch is cancellable by policy. Once sent, the detached
            // flight owns durability even when every access waiter disappears.
            let mut fence = self.bind_refresh(account)?;
            let settings = self.settings.read().clone().ok_or_else(|| AuthError::MissingCredential(account.clone()))?;
            let proxy = settings.rule(account).map_err(|_| AuthError::Refresh("The account policy could not be read.".into()))?.proxy;
            let valid = self.waiter_rejection_check(&fence);
            let owner = self.clone();
            let id = account.clone();
            let expected_proxy = proxy.clone();
            let context = super::native::NativeRefreshContext { proxy, valid: Arc::new(move || {
                valid() && owner.gate.read().may_access(&id) && owner.gate.read().may_refresh(&id)
                    && settings.rule(&id).is_ok_and(|rule| rule.proxy == expected_proxy)
            }) };
            let result = self.client.refresh(&record, &tokens, force || invalidated, context, &CancellationToken::new()).await;
            if self.check_refresh(&fence).is_err() {
                return self.recover_canonical(account, &record, fence.gate.clone()).await;
            }
            match result {
                Ok(fresh) => {
                    self.check_refresh(&fence)?;
                    if fresh.access == tokens.access && fresh.refresh == tokens.refresh
                        && fresh.id_token == tokens.id_token && fresh.expires_ms == tokens.expires_ms
                        && fresh.scopes == tokens.scopes
                        && fresh.extra.get("account_id") == tokens.extra.get("account_id")
                        && !tokens.extra.get("native_client_credentials").zip(fresh.extra.get("native_client_credentials"))
                            .is_some_and(|(old, fresh)| old != fresh)
                    {
                        let error = token_error(OAuthError::Provider);
                        if rejected_generation == Some(fence.material) {
                            self.needs_sign_in(&mut record, self.waiter_rejection_check(&fence)).await?;
                            return Err(error);
                        }
                        let retry_at = now_ms().saturating_add(30_000);
                        self.failed_until.lock().insert(account.clone(), (retry_at, error.clone()));
                        self.schedule(account, retry_at, fence.material);
                        return if tokens.expires_ms > now_ms() && !force && !invalidated {
                            Ok(self.grant(record.family, tokens, fence.material))
                        } else { Err(error) };
                    }
                    self.store_tokens(account, &record.secret, &fresh, self.rotation_check(&fence)).await?;
                    // Persisted rotation is never rolled back on publication failure.
                    fence.material = self.replace_generation(account, true);
                    self.check_refresh(&fence)?;
                    self.record_scope_limit(&mut record, &fresh.scopes, fence.material).await?;
                    fence.gate.stored(account, &fresh, fence.epoch, self.rotation_check(&fence)).await?;
                    self.check_refresh(&fence)?;
                    self.credentials_changed();
                    self.schedule(account, refresh_at(record.family, &fresh), self.generation(account));
                    return Ok(self.grant(record.family, fresh, self.generation(account)));
                }
                Err(error) if rejected(error)
                    || (error == OAuthError::Unsupported && rejected_generation == Some(fence.material)) => {
                    if !self.has_waiters(account) { return Err(token_error(OAuthError::Cancelled)); }
                    self.ensure_enabled(account)?;
                    let canonical = if secondary { None } else {
                        match self.canonical_snapshot(account, fence.gate.clone()).await {
                            Ok(canonical) => canonical,
                            Err(recovery_error) => {
                                if matches!(&recovery_error, AuthError::AwaitingRefresh(_)
                                    | AuthError::TokenEndpoint(super::TokenEndpointError {
                                        category: super::TokenErrorCategory::Cancelled, ..
                                    })) { return Err(recovery_error); }
                                // Recovery I/O failure cannot erase a rejection
                                // already returned by the provider. Persist only
                                // local state, with the original material/lease
                                // and live-waiter fences checked at the write.
                                self.check_refresh(&fence)?;
                                self.needs_sign_in(&mut record, self.waiter_rejection_check(&fence)).await?;
                                return Err(recovery_error);
                            }
                        }
                    };
                    // A canonical pull can change the lease; never apply the
                    // primary's rejection to a new holder or token family.
                    if let Some((canonical, valid)) = canonical
                        && (canonical.access != tokens.access || canonical.refresh != tokens.refresh)
                    {
                        self.ensure_enabled(account)?;
                        if self.generation(account) != fence.material {
                            return Err(AuthError::AwaitingRefresh(account.clone()));
                        }
                        self.store_tokens(account, &record.secret, &canonical, valid).await?;
                        self.replace_material(account);
                        if super::lifecycle::missing_inference_scope(&record, &canonical.scopes) {
                            self.record_scope_limit(&mut record, &canonical.scopes, self.generation(account)).await?;
                            return Err(AuthError::NeedsSignIn(account.clone()));
                        }
                        if !self.gate.read().may_refresh(account) {
                            return Ok(self.grant(record.family, canonical, self.generation(account)));
                        }
                        tokens = canonical;
                        continue;
                    }
                    self.check_refresh(&fence)?;
                    // The gate also checks the epoch inside its durable transaction.
                    let valid = self.waiter_rejection_check(&fence);
                    let publication = fence.gate.rejected(account, fence.epoch, valid.clone()).await;
                    self.needs_sign_in(&mut record, valid).await?;
                    publication?;
                    return Err(token_error(error));
                }
                Err(error) => {
                    self.ensure_enabled(account)?;
                    self.check_refresh(&fence)?;
                    let typed = token_error(error);
                    if error != OAuthError::Cancelled && self.has_waiters(account) {
                        let retry_ms = match &typed {
                            AuthError::TokenEndpoint(error) => error.retry_after.map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX)),
                            _ => None,
                        }.unwrap_or(30_000).max(30_000);
                        self.failed_until.lock().insert(account.clone(), (now_ms().saturating_add(retry_ms), typed.clone()));
                    }
                    return if tokens.expires_ms > now_ms() && !force && !invalidated {
                        Ok(self.grant(record.family, tokens, self.generation(account)))
                    } else { Err(typed) };
                }
            }
        }
        unreachable!("secondary dispatch always returns")
    }
    async fn recover_canonical(
        &self,
        account: &AccountId,
        record: &crate::accounts::AccountRecord,
        gate: Arc<dyn RefreshGate>,
    ) -> RefreshResult {
        self.ensure_enabled(account)?;
        if let Some((tokens, valid)) = self.canonical_snapshot(account, gate).await? {
            self.store_tokens(account, &record.secret, &tokens, valid).await?;
            self.replace_material(account);
            if super::lifecycle::missing_inference_scope(record, &tokens.scopes) {
                self.record_scope_limit(&mut record.clone(), &tokens.scopes, self.generation(account)).await?;
                return Err(AuthError::NeedsSignIn(account.clone()));
            }
            self.schedule(account, refresh_at(record.family, &tokens), self.generation(account));
            return Ok(self.grant(record.family, tokens, self.generation(account)));
        }
        Err(AuthError::AwaitingRefresh(account.clone()))
    }
    async fn record_scope_limit(&self, record: &mut crate::accounts::AccountRecord, scopes: &super::GrantedScopes, generation: CredentialGeneration) -> Result<(), AuthError> {
        if !super::lifecycle::enforce_scope_admission(record, scopes) { return Ok(()); }
        record.updated_ms = now_ms();
        let owner = self.clone();
        let id = record.id.clone();
        let gate = self.gate.read().clone();
        let epoch = gate.generation(&id);
        // This is admission derived from durable material, not provider
        // rejection. A follower may record it; cancellation cannot make a
        // persisted narrowed rotation serve inference again.
        let valid: super::RejectionCheck = Arc::new(move || owner.generation(&id) == generation
            && gate.generation(&id) == epoch && gate.may_access(&id)
            && Arc::ptr_eq(&owner.gate.read(), &gate)
            && owner.accounts.get(&id).is_some_and(|current| current.state == AccountState::Ready));
        let store = self.accounts.clone();
        let updated = record.clone();
        let changed = tokio::task::spawn_blocking(move || store.upsert_if(updated, valid)).await
            .map_err(|_| AuthError::Refresh("The account scope status could not be saved.".into()))?
            .map_err(|_| AuthError::Refresh("The account scope status could not be saved.".into()))?;
        if !changed { return Err(AuthError::AwaitingRefresh(record.id.clone())); }
        Ok(())
    }

    async fn needs_sign_in(
        &self,
        record: &mut crate::accounts::AccountRecord,
        valid: super::RejectionCheck,
    ) -> Result<(), AuthError> {
        self.ensure_enabled(&record.id)?;
        record.state = AccountState::NeedsSignIn {
            reason: "Your sign-in has expired; please sign in again.".into(),
        };
        record.updated_ms = now_ms();
        let store = self.accounts.clone();
        let row = record.clone();
        let applied = tokio::task::spawn_blocking(move || store.upsert_if(row, valid))
            .await.map_err(|_| AuthError::Refresh("The account status could not be saved.".into()))?
            .map_err(|_| AuthError::Refresh("The account status could not be saved.".into()))?;
        if !applied { return Err(AuthError::AwaitingRefresh(record.id.clone())); }
        Ok(())
    }
    /// Event-driven credential maintenance. Native subscription credentials are
    /// renewed at use through their lease owner, never by a polling subprocess.
    /// Service-account exchanges retain their own expiry-driven schedule.
    pub async fn run(self: Arc<Self>, cancel: CancellationToken) {
        let mut accounts = self.accounts.subscribe_account_revision();
        let mut credentials = self.credentials.subscribe();
        let mut startup = true;
        loop {
            accounts.borrow_and_update();
            credentials.borrow_and_update();
            let records = self.accounts.list();
            for record in &records {
                let now = now_ms();
                if (lazy_refresh(record.family) && !startup)
                    || self.ensure_enabled(&record.id).is_err()
                    || !self.gate.read().may_access(&record.id)
                    || self.next_due.lock().get(&record.id).is_some_and(|due| now < *due)
                    || self.failed_until.lock().get(&record.id).is_some_and(|(until, _)| now < *until)
                { continue; }
                tokio::select! { biased; _ = cancel.cancelled() => return, _ = self.access_single_flight(&record.id, false) => {} }
            }
            startup = false;
            let now = now_ms();
            let deadline = records.iter()
                .filter(|record| !lazy_refresh(record.family) && self.ensure_enabled(&record.id).is_ok())
                .filter_map(|record| {
                    let failed = self.failed_until.lock().get(&record.id).map(|(until, _)| *until);
                    let due = self.next_due.lock().get(&record.id).copied();
                    failed.into_iter().chain(due).filter(|at| *at > now && *at < i64::MAX).min()
                }).min();
            let wake = async {
                match deadline {
                    Some(at) => tokio::time::sleep(Duration::from_millis(at.saturating_sub(now) as u64)).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! { biased;
                _ = cancel.cancelled() => return,
                result = accounts.changed() => if result.is_err() { return; },
                result = credentials.changed() => if result.is_err() { return; },
                _ = wake => {},
            }
        }
    }

}

#[async_trait]
impl AccessProvider for RefreshAccessProvider {
    fn persistent_generation(&self, account: &AccountId) -> Option<CredentialGeneration> {
        self.vault.cached_generation(&super::SecretRef::for_account(account))
    }
    fn current_generation(&self, account: &AccountId) -> Option<CredentialGeneration> {
        Some(self.generation(account))
    }
    fn try_lock_generation(&self, account: &AccountId) -> Option<OwnedMutexGuard<()>> {
        let slot = self.slot(account);
        let guard = slot.lock.clone().try_lock_owned().ok()?;
        if slot.flight.lock().is_some() { None } else { Some(guard) }
    }
    async fn access(&self, account: &AccountId) -> Result<AccessGrant, AuthError> {
        self.ensure_enabled(account)?;
        if !self.gate.read().may_access(account) {
            return Err(AuthError::MissingCredential(account.clone()));
        }
        let grant = self.access_single_flight(account, false).await?;
        self.ensure_enabled(account)?;
        if !self.gate.read().may_access(account) {
            return Err(AuthError::MissingCredential(account.clone()));
        }
        Ok(grant)
    }
    fn dispatch_eligible(&self, account: &AccountId, generation: CredentialGeneration) -> bool {
        let gate = self.gate.read().clone();
        self.ensure_enabled(account).is_ok() && self.generation(account) == generation
            && gate.may_access(account)
    }
    fn replay_eligible(&self, account: &AccountId, generation: CredentialGeneration) -> bool {
        let gate = self.gate.read().clone();
        self.ensure_enabled(account).is_ok() && self.generation(account) == generation
            && gate.may_access(account) && gate.may_refresh(account)
    }
    fn invalidate(&self, account: &AccountId) {
        // Administrative invalidation is not a credential-material replacement.
        // It must not discard a dispatched rotating result.
        self.invalidated.lock().insert(account.clone());
        self.next_due.lock().remove(account);
        self.credentials_changed();
    }
    async fn invalidate_rejected(&self, account: &AccountId, generation: CredentialGeneration) -> Result<bool, AuthError> {
        let _guard = self.lock_account(account).await;
        if self.generation(account) != generation { return Ok(false); }
        match self.ensure_enabled(account) {
            Ok(()) => {},
            Err(AuthError::UnknownAccount(_) | AuthError::NeedsSignIn(_) | AuthError::MissingCredential(_)) => return Ok(false),
            Err(error) => return Err(error),
        }
        if !self.gate.read().may_access(account) { return Ok(false); }
        // Only local memory changes under the account guard. Existing flights
        // finish before admission; no I/O or writer work starts while locked.
        self.invalidate(account);
        Ok(true)
    }
    async fn quarantine(&self, account: &AccountId, generation: CredentialGeneration) -> Result<bool, AuthError> {
        let guard = self.lock_account(account).await;
        if self.generation(account) != generation { return Ok(false); }
        let fence = match self.bind_refresh(account) {
            Ok(fence) => fence,
            Err(AuthError::AwaitingRefresh(_) | AuthError::NeedsSignIn(_) | AuthError::MissingCredential(_)) => return Ok(false),
            Err(error) => return Err(error),
        };
        let mut record = self.accounts.get(account).ok_or_else(|| AuthError::UnknownAccount(account.clone()))?;
        let slot = self.slot(account);
        let (_sender, result) = watch::channel(None);
        *slot.flight.lock() = Some(result);
        let _flight = RefreshFlight { slot };
        let cancel = CancellationToken::new();
        let _cancel_on_drop = cancel.clone().drop_guard();
        let valid = self.rejection_check(&fence, move || !cancel.is_cancelled());
        drop(guard);
        let publication = fence.gate.rejected(account, fence.epoch, valid.clone()).await;
        if !valid() { return Ok(false); }
        self.needs_sign_in(&mut record, valid).await?;
        publication?;
        Ok(true)
    }
    async fn reject(
        &self, account: &AccountId, rejected_generation: CredentialGeneration,
    ) -> Result<super::RejectedGrant, AuthError> {
        self.ensure_enabled(account)?;
        if !self.gate.read().may_access(account) {
            return Err(AuthError::MissingCredential(account.clone()));
        }
        let outcome = loop {
            let outcome = self.access_flight(account, false, Some(rejected_generation)).await?;
            // A concurrent ordinary access may have won the flight without
            // refreshing. Wait for it, then claim the conditional recovery.
            if outcome.oauth && outcome.source_generation == rejected_generation && !outcome.refreshed {
                continue;
            }
            break outcome;
        };
        let record = self.accounts.get(account).ok_or_else(|| AuthError::UnknownAccount(account.clone()))?;
        let grant = outcome.grant;
        self.ensure_enabled(account)?;
        if !self.gate.read().may_access(account) {
            return Err(AuthError::MissingCredential(account.clone()));
        }
        let material_changed = grant.generation != rejected_generation;
        let access_changed = outcome.source_generation != rejected_generation || outcome.access_changed;
        let replay_eligible = outcome.oauth && material_changed && access_changed
            && self.gate.read().may_refresh(account)
            && (record.family != ProviderFamily::Anthropic || grant.scopes.contains("user:inference") != Some(false));
        if outcome.oauth && outcome.source_generation == rejected_generation && !access_changed {
            // A rotated refresh token is durable, but the unchanged access
            // token is the very token inference rejected. Never send it again.
            self.quarantine(account, grant.generation).await?;
        }
        Ok(super::RejectedGrant { grant, material_changed, replay_eligible })
    }
    fn subscribe_credentials(&self) -> Option<watch::Receiver<u64>> {
        Some(self.credentials.subscribe())
    }
}

fn rejected(error: OAuthError) -> bool {
    matches!(error, OAuthError::Rejected | OAuthError::Declined | OAuthError::Endpoint(super::TokenEndpointError {
        category: super::TokenErrorCategory::Rejected | super::TokenErrorCategory::Declined | super::TokenErrorCategory::Expired, ..
    }))
}

fn token_error(error: OAuthError) -> AuthError {
    use super::TokenErrorCategory as Category;
    let category = match error {
        OAuthError::Endpoint(error) => return AuthError::TokenEndpoint(error),
        OAuthError::Rejected => Category::Rejected,
        OAuthError::Declined => Category::Declined,
        OAuthError::Offline => Category::Transport,
        OAuthError::Cancelled => Category::Cancelled,
        OAuthError::Unsupported => Category::Unsupported,
        _ => Category::InvalidResponse,
    };
    AuthError::TokenEndpoint(super::TokenEndpointError { status: None, category, retry_after: None })
}

async fn await_refresh(mut result: FlightResult) -> Result<FlightOutcome, AuthError> {
    loop {
        if let Some(outcome) = result.borrow_and_update().as_ref() {
            return outcome.clone();
        }
        if result.changed().await.is_err() {
            return Err(AuthError::Refresh(
                "The account refresh could not finish.".into(),
            ));
        }
    }
}
/// Gateway admission margin: request native renewal before an access-only
/// inference worker reaches token expiry. The official client owns rotation.
pub const CLAUDE_REFRESH_SKEW_MS: i64 = 300_000;
/// Native subscription families renew at use, never by a background timer.
fn lazy_refresh(family: ProviderFamily) -> bool {
    matches!(family, ProviderFamily::Anthropic | ProviderFamily::OpenAi)
}
/// How close to expiry a canonical fleet pull is worth trying first.
fn canonical_window(family: ProviderFamily) -> i64 {
    if lazy_refresh(family) { CLAUDE_REFRESH_SKEW_MS } else { 120_000 }
}
fn refresh_due(family: ProviderFamily, tokens: &OAuthTokenSet, now: i64) -> bool {
    now >= refresh_at(family, tokens)
}
/// Claude: five minutes before expiry. Others: the 60% lifetime point, or two
/// minutes before expiry without an issue time.
fn refresh_at(family: ProviderFamily, tokens: &OAuthTokenSet) -> i64 {
    if tokens.expires_ms == i64::MAX {
        return i64::MAX;
    }
    if lazy_refresh(family) {
        return tokens.expires_ms.saturating_sub(CLAUDE_REFRESH_SKEW_MS);
    }
    let lifetime_point = tokens
        .extra
        .get("issued_ms")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|issued| *issued < tokens.expires_ms)
        .map(|issued| {
            issued.saturating_add(tokens.expires_ms.saturating_sub(issued).saturating_mul(3) / 5)
        });
    lifetime_point.unwrap_or_else(|| tokens.expires_ms.saturating_sub(120_000))
}
