#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[allow(dead_code)]
mod support;
use async_trait::async_trait;
use noli_gateway::accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope};
use noli_gateway::auth::{
    AccessProvider, AuthError, CredentialVault, OAuthTokenSet, RefreshGate, SecretMaterial,
    SecretRef, VaultError, lifecycle::now_ms, refresh::{CredentialGeneration, RefreshAccessProvider},
};
use noli_gateway::ids::{AccountId, MachineId};
use noli_gateway::ledger::store::GatewayStore;
use noli_gateway::provider::{Channel, ProviderFamily};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use support::auth_client::{MockNative, client};
use noli_gateway::auth::native::NativeCredentialClient;
use tokio_util::sync::CancellationToken;

// Preserve the vault's material revision when a refresh provider restarts.
#[derive(Default)]
struct Vault(Mutex<HashMap<SecretRef, (SecretMaterial, CredentialGeneration)>>);
#[async_trait]
impl CredentialVault for Vault {
    async fn get(&self, key: &SecretRef) -> Result<Option<SecretMaterial>, VaultError> {
        Ok(self.0.lock().get(key).map(|(material, _)| material.clone()))
    }
    async fn snapshot(&self, key: &SecretRef) -> Result<Option<(SecretMaterial, Option<CredentialGeneration>)>, VaultError> {
        Ok(self.0.lock().get(key).map(|(material, generation)| (material.clone(), Some(*generation))))
    }
    fn cached_generation(&self, key: &SecretRef) -> Option<CredentialGeneration> {
        self.0.lock().get(key).map(|(_, generation)| *generation)
    }
    async fn put(&self, key: &SecretRef, value: &SecretMaterial) -> Result<(), VaultError> {
        self.0.lock().insert(key.clone(), (value.clone(), CredentialGeneration::default()));
        Ok(())
    }
    async fn put_if(&self, key: &SecretRef, value: &SecretMaterial, valid: noli_gateway::auth::RejectionCheck) -> Result<bool, VaultError> {
        if !valid() { return Ok(false); }
        self.0.lock().insert(key.clone(), (value.clone(), CredentialGeneration::default()));
        Ok(true)
    }
    async fn delete(&self, key: &SecretRef) -> Result<(), VaultError> {
        self.0.lock().remove(key);
        Ok(())
    }
}
struct Gate {
    allowed: AtomicBool,
    published: AtomicUsize,
}
impl RefreshGate for Gate {
    fn may_refresh(&self, _: &AccountId) -> bool {
        self.allowed.load(Ordering::SeqCst)
    }
    fn published(&self, _: &AccountId, _: &OAuthTokenSet) {
        self.published.fetch_add(1, Ordering::SeqCst);
    }
}
fn manager(
    store: Arc<GatewayStore>,
    vault: Arc<Vault>,
    mock: &MockNative,
    gate: Arc<Gate>,
) -> Arc<RefreshAccessProvider> {
    let access = Arc::new(RefreshAccessProvider::new(
        store.clone(),
        vault,
        client(mock),
        gate,
    ));
    access.set_settings(Arc::new(support::account_settings::Settings(store)));
    access
}
async fn add(store: &GatewayStore, vault: &Vault, mock: &MockNative) -> AccountId {
    let mut tokens = mock.tokens(ProviderFamily::OpenAi);
    tokens.expires_ms = now_ms() - 1;
    let id = AccountId::generate();
    let record = AccountRecord {
        id: id.clone(),
        family: ProviderFamily::OpenAi,
        channel: Channel::Subscription,
        label: "Personal".into(),
        plan: None,
        secret: SecretRef::for_account(&id),
        state: AccountState::Ready,
        origin: MachineId::new("local"),
        sync: SecretSyncScope::Fleet,
        created_ms: now_ms(),
        updated_ms: now_ms(),
    };
    vault
        .put(&record.secret, &SecretMaterial::OAuth(tokens))
        .await
        .unwrap();
    store.upsert(record).unwrap();
    id
}
#[tokio::test]
async fn two_accounts_refresh_independently_and_survive_store_restart() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let gate = Arc::new(Gate {
        allowed: AtomicBool::new(true),
        published: AtomicUsize::new(0),
    });
    let first = add(&store, &vault, &mock).await;
    let second = add(&store, &vault, &mock).await;
    let access = manager(store.clone(), vault.clone(), &mock, gate.clone());
    let mut requests = Vec::new();
    for _ in 0..50 {
        let access = access.clone();
        let id = first.clone();
        requests.push(tokio::spawn(async move { access.access(&id).await }));
    }
    for request in requests {
        assert!(request.await.unwrap().is_ok());
    }
    assert_eq!(mock.stats().refreshes, 1);
    access.access(&second).await.unwrap();
    assert_eq!(mock.stats().refreshes, 2);
    assert_eq!(gate.published.load(Ordering::SeqCst), 2);
    drop(access);
    drop(store);
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    assert_eq!(store.list().len(), 2);
    let restarted = manager(store, vault, &mock, gate);
    restarted.access(&first).await.unwrap();
    restarted.access(&second).await.unwrap();
    assert_eq!(mock.stats().refreshes, 2);
    restarted.force_refresh(&first).await.unwrap();
    assert_eq!(mock.stats().refreshes, 3);
    assert_eq!(mock.stats().reuse_detections, 0);
}
#[tokio::test]
async fn revoked_refresh_marks_needs_sign_in_without_token_details() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    mock.revoke_all();
    let gate = Arc::new(Gate {
        allowed: AtomicBool::new(true),
        published: AtomicUsize::new(0),
    });
    let access = manager(store.clone(), vault, &mock, gate);
    let error = access.access(&id).await.unwrap_err();
    assert!(matches!(error, AuthError::TokenEndpoint(error) if error.category == noli_gateway::auth::TokenErrorCategory::Rejected));
    assert!(!format!("{error:?} {error}").contains("synthetic-refresh"));
    assert!(!format!("{error:?} {error}").contains("synthetic-access"));
    assert!(matches!(
        store.get(&id).unwrap().state,
        AccountState::NeedsSignIn { .. }
    ));
    assert!(access.access(&id).await.is_err());
    assert_eq!(mock.stats().refresh_calls, 1);
}
#[tokio::test]
async fn refresh_gate_prevents_non_holder_rotation() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let gate = Arc::new(Gate {
        allowed: AtomicBool::new(false),
        published: AtomicUsize::new(0),
    });
    let access = manager(store, vault, &mock, gate.clone());
    assert!(matches!(
        access.access(&id).await,
        Err(AuthError::AwaitingRefresh(_))
    ));
    assert_eq!(mock.stats().refreshes, 0);
    gate.allowed.store(true, Ordering::SeqCst);
    access.access(&id).await.unwrap();
    assert_eq!(mock.stats().refreshes, 1);
}
#[tokio::test]
async fn background_refresh_stops_on_cancellation() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let reference = SecretRef::for_account(&id);
    let Some(SecretMaterial::OAuth(mut tokens)) = vault.get(&reference).await.unwrap() else {
        panic!("OAuth fixture");
    };
    tokens.expires_ms = now_ms() + 30_000;
    tokens
        .extra
        .insert("issued_ms".into(), (now_ms() - 70_000).to_string());
    vault
        .put(&reference, &SecretMaterial::OAuth(tokens))
        .await
        .unwrap();
    let gate = Arc::new(Gate {
        allowed: AtomicBool::new(true),
        published: AtomicUsize::new(0),
    });
    let access = manager(store, vault, &mock, gate);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(access.clone().run(cancel.clone()));
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while mock.stats().refreshes == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    cancel.cancel();
    task.await.unwrap();
    access.access(&id).await.unwrap();
    assert_eq!(mock.stats().refreshes, 1);
}

#[tokio::test]
async fn peer_revocation_rotates_under_lease_or_requires_provider_replacement() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let gate = Arc::new(Gate {
        allowed: AtomicBool::new(true),
        published: AtomicUsize::new(0),
    });
    let access = manager(store.clone(), vault.clone(), &mock, gate.clone());
    access.access(&id).await.unwrap();
    gate.allowed.store(false, Ordering::SeqCst);
    assert!(matches!(
        access.revoked_peer(&id).await,
        Err(AuthError::AwaitingRefresh(_))
    ));
    assert_eq!(mock.stats().refreshes, 1);
    gate.allowed.store(true, Ordering::SeqCst);
    access.revoked_peer(&id).await.unwrap();
    assert_eq!(mock.stats().refreshes, 2);
    vault
        .put(
            &SecretRef::for_account(&id),
            &SecretMaterial::ApiKey("key-fixture".to_owned().into()),
        )
        .await
        .unwrap();
    access.revoked_peer(&id).await.unwrap();
    assert!(
        matches!(store.get(&id).unwrap().state, AccountState::Error { code } if code == "credential_replacement_required")
    );
    assert!(access.access(&id).await.is_err());
}

struct PausedVault {
    inner: Arc<Vault>,
    pause: AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
#[async_trait]
impl CredentialVault for PausedVault {
    async fn get(&self, key: &SecretRef) -> Result<Option<SecretMaterial>, VaultError> {
        self.inner.get(key).await
    }
    async fn put(&self, key: &SecretRef, value: &SecretMaterial) -> Result<(), VaultError> {
        if self.pause.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.inner.put(key, value).await
    }
    async fn put_if(&self, key: &SecretRef, value: &SecretMaterial, valid: noli_gateway::auth::RejectionCheck) -> Result<bool, VaultError> {
        if self.pause.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.inner.put_if(key, value, valid).await
    }
    async fn delete(&self, key: &SecretRef) -> Result<(), VaultError> {
        self.inner.delete(key).await
    }
}

#[tokio::test]
async fn cancelled_refresh_waiters_and_worker_preserve_durable_rotation() {
    // Request access, forced rotation, revoked-peer rotation and startup worker
    // shutdown share the detached transaction, including its vault write.
    for mode in 0..4 {
        let mock = MockNative::start().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let vault = Arc::new(Vault::default());
        let id = add(&store, &vault, &mock).await;
        let paused = Arc::new(PausedVault {
            inner: vault.clone(),
            pause: AtomicBool::new(true),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let gate = Arc::new(Gate {
            allowed: AtomicBool::new(true),
            published: AtomicUsize::new(0),
        });
        let access = Arc::new(RefreshAccessProvider::new(
            store.clone(),
            paused.clone(),
            client(&mock),
            gate.clone(),
        ));
        access.set_settings(Arc::new(support::account_settings::Settings(store.clone())));
        let cancel = CancellationToken::new();
        let running = {
            let access = access.clone();
            let id = id.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move {
                match mode {
                    0 => {
                        access.access(&id).await.unwrap();
                    }
                    1 => {
                        access.force_refresh(&id).await.unwrap();
                    }
                    2 => {
                        access.revoked_peer(&id).await.unwrap();
                    }
                    _ => access.run(cancel).await,
                }
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), paused.entered.notified())
            .await
            .unwrap();
        assert_eq!(mock.stats().refreshes, 1);
        assert_eq!(gate.published.load(Ordering::SeqCst), 0);
        if mode == 3 {
            cancel.cancel();
            running.await.unwrap();
        } else {
            running.abort();
            assert!(running.await.unwrap_err().is_cancelled());
        }
        let waiter = {
            let access = access.clone();
            let id = id.clone();
            tokio::spawn(async move { access.access(&id).await })
        };
        paused.release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(mock.stats().refreshes, 1);
        assert_eq!(mock.stats().reuse_detections, 0);
        assert_eq!(gate.published.load(Ordering::SeqCst), 1);
        assert_eq!(store.get(&id).unwrap().state, AccountState::Ready);
        let restarted = manager(store, vault, &mock, gate);
        restarted.access(&id).await.unwrap();
        assert_eq!(mock.stats().refreshes, 1);
        restarted.force_refresh(&id).await.unwrap();
        assert_eq!(mock.stats().refreshes, 2);
        assert_eq!(mock.stats().reuse_detections, 0);
    }
}

#[tokio::test]
async fn native_scopes_and_account_isolation_survive_rotation_and_restart() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let mut record = store.get(&id).unwrap();
    record.family = ProviderFamily::Anthropic;
    store.upsert(record).unwrap();
    let key = SecretRef::for_account(&id);
    let mut tokens = mock.tokens(ProviderFamily::Anthropic);
    tokens.expires_ms = now_ms() - 1;
    let account = tokens.extra["account_id"].clone();
    vault.put(&key, &SecretMaterial::OAuth(tokens)).await.unwrap();
    let access = manager(store.clone(), vault.clone(), &mock, Arc::new(super_gate()));
    let first = access.access(&id).await.unwrap();
    assert_eq!(first.scopes.contains("user:inference"), Some(true));
    let rotated = access.force_refresh(&id).await.unwrap();
    assert_ne!(first.generation, rotated.generation);
    assert!(!format!("{rotated:?}").contains("synthetic-access"));
    drop(access);
    let restarted = manager(store, vault.clone(), &mock, Arc::new(super_gate()));
    assert_eq!(restarted.access(&id).await.unwrap().generation, rotated.generation);
    let Some(SecretMaterial::OAuth(tokens)) = vault.get(&key).await.unwrap() else { panic!("native credentials"); };
    assert_eq!(tokens.extra.get("account_id"), Some(&account));
    assert_eq!(tokens.scopes.contains("user:inference"), Some(true));
    assert_eq!(mock.stats().refreshes, 2);
    assert_eq!(mock.stats().reuse_detections, 0);
}

struct RecoveryGate {
    epoch: std::sync::atomic::AtomicU64,
    allowed: AtomicBool,
    canonical: Mutex<Option<OAuthTokenSet>>,
    publications: AtomicUsize,
    rejections: AtomicUsize,
}
#[async_trait]
impl RefreshGate for RecoveryGate {
    fn may_refresh(&self, _: &AccountId) -> bool {
        self.allowed.load(Ordering::SeqCst)
    }
    fn generation(&self, _: &AccountId) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }
    fn published(&self, _: &AccountId, _: &OAuthTokenSet) {
        self.publications.fetch_add(1, Ordering::SeqCst);
    }
    async fn canonical(&self, account: &AccountId) -> Result<Option<noli_gateway::auth::CanonicalGrant>, AuthError> {
        Ok(self.canonical.lock().clone().map(|tokens| noli_gateway::auth::CanonicalGrant { tokens, epoch: self.generation(account) }))
    }
    async fn rejected(&self, account: &AccountId, _: u64, valid: noli_gateway::auth::RejectionCheck) -> Result<(), AuthError> {
        if !valid() { return Err(AuthError::AwaitingRefresh(account.clone())); }
        self.rejections.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn invalid_grant_pulls_canonical_and_retries_exactly_once() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let key = SecretRef::for_account(&id);
    let Some(SecretMaterial::OAuth(mut old)) = vault.get(&key).await.unwrap() else {
        panic!("OAuth fixture");
    };
    let fresh = client(&mock)
        .refresh(&store.get(&id).unwrap(), &old, true, noli_gateway::auth::native::NativeRefreshContext { proxy: None, valid: Arc::new(|| true) }, &CancellationToken::new())
        .await
        .unwrap();
    let gate = Arc::new(RecoveryGate {
        epoch: 2.into(),
        allowed: AtomicBool::new(true),
        canonical: Mutex::new(Some(fresh)),
        publications: AtomicUsize::new(0),
        rejections: AtomicUsize::new(0),
    });
    // Force uses the obsolete refresh token while its access lifetime is still
    // valid, then pulls canonical exactly once after reuse detection.
    old.expires_ms = now_ms() + 3_600_000;
    vault.put(&key, &SecretMaterial::OAuth(old)).await.unwrap();
    let access = RefreshAccessProvider::new(
        store.clone(),
        vault,
        client(&mock),
        gate.clone(),
    );
    access.set_settings(Arc::new(support::account_settings::Settings(store.clone())));
    assert!(matches!(
        access.force_refresh(&id).await,
        Err(AuthError::TokenEndpoint(error)) if error.category == noli_gateway::auth::TokenErrorCategory::Rejected
    ));
    assert_eq!(mock.stats().refresh_calls, 3);
    assert_eq!(mock.stats().reuse_detections, 1);
    assert_eq!(gate.rejections.load(Ordering::SeqCst), 1);
    assert_eq!(gate.publications.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn higher_epoch_arriving_during_native_refresh_fences_stale_vault_and_publication() {
    let mock = MockNative::delayed(std::time::Duration::from_millis(100));
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let key = SecretRef::for_account(&id);
    let original = vault.get(&key).await.unwrap().unwrap();
    let gate = Arc::new(RecoveryGate {
        epoch: 1.into(),
        allowed: AtomicBool::new(true),
        canonical: Mutex::new(None),
        publications: AtomicUsize::new(0),
        rejections: AtomicUsize::new(0),
    });
    let access = Arc::new(RefreshAccessProvider::new(
        store.clone(),
        vault.clone(),
        client(&mock),
        gate.clone(),
    ));
    access.set_settings(Arc::new(support::account_settings::Settings(store.clone())));
    let owner = access.clone();
    let account = id.clone();
    let task = tokio::spawn(async move { owner.force_refresh(&account).await });
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while mock.stats().refresh_calls < 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    gate.epoch.store(2, Ordering::SeqCst);
    gate.allowed.store(false, Ordering::SeqCst);
    assert!(matches!(
        task.await.unwrap(),
        Err(AuthError::AwaitingRefresh(_))
    ));
    assert_eq!(gate.publications.load(Ordering::SeqCst), 0);
    let current = vault.get(&key).await.unwrap().unwrap();
    assert!(
        matches!((original, current), (SecretMaterial::OAuth(old), SecretMaterial::OAuth(new)) if old.refresh == new.refresh)
    );
}

struct RejectionFailure;
#[async_trait]
impl RefreshGate for RejectionFailure {
    fn may_refresh(&self, _: &AccountId) -> bool {
        true
    }
    fn published(&self, _: &AccountId, _: &OAuthTokenSet) {}
    async fn rejected(&self, _: &AccountId, _: u64, _: noli_gateway::auth::RejectionCheck) -> Result<(), AuthError> {
        Err(AuthError::Refresh("Replica unavailable.".into()))
    }
}

#[tokio::test]
async fn rejected_publication_failure_does_not_keep_account_ready() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    mock.revoke_all();
    let access = RefreshAccessProvider::new(
        store.clone(),
        vault,
        client(&mock),
        Arc::new(RejectionFailure),
    );
    access.set_settings(Arc::new(support::account_settings::Settings(store.clone())));
    assert!(access.force_refresh(&id).await.is_err());
    assert!(matches!(
        store.get(&id).unwrap().state,
        AccountState::NeedsSignIn { .. }
    ));
}

#[tokio::test]
async fn background_refresh_requires_effective_settings_before_credential_io() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let access = Arc::new(RefreshAccessProvider::new(
        store.clone(), vault, client(&mock), Arc::new(super_gate()),
    ));
    let cancel = CancellationToken::new();
    let running = tokio::spawn(access.clone().run(cancel.clone()));
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    cancel.cancel(); running.await.unwrap();
    assert_eq!(mock.stats().refreshes, 0);
    assert!(access.access(&id).await.is_err());
    access.set_settings(Arc::new(support::account_settings::Settings(store)));
    access.access(&id).await.unwrap();
    assert_eq!(mock.stats().refreshes, 1);
}

fn super_gate() -> Gate {
    Gate { allowed: AtomicBool::new(true), published: AtomicUsize::new(0) }
}

#[tokio::test]
async fn fleet_disabled_refresh_loopback_smoke_honors_machine_override_and_reenable() {
    use noli_gateway::replica::DesiredValue;
    use serde_json::json;
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let gate = Arc::new(super_gate());
    let access = manager(store.clone(), vault, &mock, gate);
    support::account_settings::edit(&store, "fleet", &id, DesiredValue::Set(json!(false)));
    for (local, expected) in [(None, 0), (Some(false), 0), (Some(true), 1), (None, 1)] {
        if let Some(enabled) = local {
            support::account_settings::edit(&store, "machine:worker", &id, DesiredValue::Set(json!(enabled)));
        } else {
            support::account_settings::edit(&store, "machine:worker", &id, DesiredValue::Inherit);
        }
        let cancel = CancellationToken::new();
        let running = tokio::spawn(access.clone().run(cancel.clone()));
        if local == Some(true) {
            tokio::time::timeout(support::WAIT, async {
                while mock.stats().refreshes == 0 { tokio::task::yield_now().await; }
            }).await.unwrap();
            // Wait for the detached rotation's durable vault commit too.
            access.access(&id).await.unwrap();
        } else {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            assert!(access.access(&id).await.is_err());
        }
        cancel.cancel(); running.await.unwrap();
        assert_eq!(mock.stats().refreshes, expected);
        assert_eq!(mock.stats().refresh_calls, expected);
    }
    assert_eq!(mock.stats().refreshes, 1);
    assert_eq!(store.get(&id).unwrap().state, AccountState::Ready);
    support::account_settings::edit(&store, "fleet", &id, DesiredValue::Set(json!(true)));
    assert!(access.access(&id).await.is_ok());
    assert_eq!(mock.stats().refreshes, 1, "reenable restores retained rotated credential without another request");
    support::account_settings::edit(&store, "machine:worker", &id, DesiredValue::Set(json!(false)));
    assert!(access.force_refresh(&id).await.is_err());
    assert_eq!(mock.stats().refreshes, 1, "local disable also fences explicit renewal");
}

struct HeldReadVault {
    inner: Arc<Vault>,
    hold: AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
#[async_trait]
impl CredentialVault for HeldReadVault {
    async fn get(&self, key: &SecretRef) -> Result<Option<SecretMaterial>, VaultError> {
        if self.hold.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.inner.get(key).await
    }
    async fn put(&self, key: &SecretRef, value: &SecretMaterial) -> Result<(), VaultError> {
        self.inner.put(key, value).await
    }
    async fn put_if(&self, key: &SecretRef, value: &SecretMaterial, valid: noli_gateway::auth::RejectionCheck) -> Result<bool, VaultError> {
        self.inner.put_if(key, value, valid).await
    }
    async fn delete(&self, key: &SecretRef) -> Result<(), VaultError> { self.inner.delete(key).await }
}

#[tokio::test]
async fn disable_while_refresh_waits_for_vault_prevents_token_endpoint_dispatch() {
    use noli_gateway::replica::DesiredValue;
    use serde_json::json;
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let held = Arc::new(HeldReadVault {
        inner: vault, hold: true.into(), entered: tokio::sync::Notify::new(), release: tokio::sync::Notify::new(),
    });
    let access = Arc::new(RefreshAccessProvider::new(
        store.clone(), held.clone(), client(&mock), Arc::new(super_gate()),
    ));
    access.set_settings(Arc::new(support::account_settings::Settings(store.clone())));
    let cancel = CancellationToken::new();
    let running = tokio::spawn(access.clone().run(cancel.clone()));
    tokio::time::timeout(support::WAIT, held.entered.notified()).await.unwrap();
    support::account_settings::edit(&store, "fleet", &id, DesiredValue::Set(json!(false)));
    held.release.notify_one();
    // Acquiring the same lock proves the blocked scan finished without HTTP.
    let guard = tokio::time::timeout(support::WAIT, access.lock_account(&id)).await.unwrap();
    assert_eq!(mock.stats().refresh_calls, 0);
    drop(guard); cancel.cancel(); running.await.unwrap();
    support::account_settings::edit(&store, "fleet", &id, DesiredValue::Set(json!(true)));
    access.access(&id).await.unwrap();
    assert_eq!(mock.stats().refreshes, 1);
}

#[tokio::test]
async fn disable_before_native_side_effect_cancels_rotation_without_rejecting_credential() {
    use noli_gateway::replica::DesiredValue;
    use serde_json::json;
    let mock = MockNative::start().await;
    mock.block_refresh();
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let gate = Arc::new(super_gate());
    let access = manager(store.clone(), vault, &mock, gate.clone());
    let generation = access.generation(&id);
    let cancel = CancellationToken::new();
    let running = tokio::spawn(access.clone().run(cancel.clone()));
    tokio::time::timeout(support::WAIT, mock.refresh_entered.notified()).await.unwrap();
    support::account_settings::edit(&store, "fleet", &id, DesiredValue::Set(json!(false)));
    mock.refresh_release.add_permits(1);
    let guard = tokio::time::timeout(support::WAIT, access.lock_account(&id)).await.unwrap();
    cancel.cancel();
    running.await.unwrap();
    assert_eq!(mock.stats().refresh_calls, 1);
    assert_eq!(mock.stats().refreshes, 0, "native dispatch must recheck effective policy");
    assert_eq!(gate.published.load(Ordering::SeqCst), 0);
    assert_eq!(access.generation(&id), generation);
    assert_eq!(store.get(&id).unwrap().state, AccountState::Ready);
    drop(guard);
    support::account_settings::edit(&store, "fleet", &id, DesiredValue::Set(json!(true)));
    mock.refresh_release.add_permits(1);
    access.access(&id).await.unwrap();
    assert_eq!(mock.stats().refresh_calls, 2);
    assert_eq!(mock.stats().refreshes, 1);
    assert_eq!(mock.stats().reuse_detections, 0);
}

#[tokio::test]
async fn disable_during_earlier_rotation_skips_next_account_and_preserves_dispatched_tokens() {
    use noli_gateway::replica::DesiredValue;
    use serde_json::json;
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let first = add(&store, &vault, &mock).await;
    let second = add(&store, &vault, &mock).await;
    let mut later = store.get(&second).unwrap();
    later.created_ms = store.get(&first).unwrap().created_ms + 1;
    store.upsert(later).unwrap();
    let paused = Arc::new(PausedVault {
        inner: vault.clone(), pause: true.into(), entered: tokio::sync::Notify::new(), release: tokio::sync::Notify::new(),
    });
    let gate = Arc::new(super_gate());
    let access = Arc::new(RefreshAccessProvider::new(
        store.clone(), paused.clone(), client(&mock), gate.clone(),
    ));
    access.set_settings(Arc::new(support::account_settings::Settings(store.clone())));
    let cancel = CancellationToken::new();
    let running = tokio::spawn(access.clone().run(cancel.clone()));
    // Hold after the native side effect, not before the client's dispatch fence:
    // policy disable must prevent new rotations but retain one already completed.
    tokio::time::timeout(support::WAIT, paused.entered.notified()).await.unwrap();
    assert_eq!(mock.stats().refreshes, 1);
    support::account_settings::edit(&store, "fleet", &first, DesiredValue::Set(json!(false)));
    support::account_settings::edit(&store, "fleet", &second, DesiredValue::Set(json!(false)));
    paused.release.notify_one();
    tokio::time::timeout(support::WAIT, async {
        while gate.published.load(Ordering::SeqCst) == 0 { tokio::task::yield_now().await; }
    }).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    cancel.cancel(); running.await.unwrap();
    assert_eq!(mock.stats().refresh_calls, 1, "later account must not inherit the scan's old policy");
    assert_eq!(mock.stats().refreshes, 1);
    assert!(access.access(&first).await.is_err());
    assert!(access.access(&second).await.is_err());
    let Some(SecretMaterial::OAuth(tokens)) = vault.get(&SecretRef::for_account(&first)).await.unwrap() else { panic!("OAuth fixture"); };
    assert!(tokens.expires_ms > now_ms(), "dispatched rotation must be durable even after disable");
    support::account_settings::edit(&store, "fleet", &first, DesiredValue::Set(json!(true)));
    access.access(&first).await.unwrap();
    assert_eq!(mock.stats().refreshes, 1);
    support::account_settings::edit(&store, "fleet", &second, DesiredValue::Set(json!(true)));
    access.access(&second).await.unwrap();
    assert_eq!(mock.stats().refreshes, 2);
    assert_eq!(mock.stats().reuse_detections, 0);
}

struct CountingVault {
    inner: Vault,
    reads: AtomicUsize,
}
#[async_trait]
impl CredentialVault for CountingVault {
    async fn get(&self, key: &SecretRef) -> Result<Option<SecretMaterial>, VaultError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.get(key).await
    }
    async fn put(&self, key: &SecretRef, value: &SecretMaterial) -> Result<(), VaultError> {
        self.inner.put(key, value).await
    }
    async fn put_if(&self, key: &SecretRef, value: &SecretMaterial, valid: noli_gateway::auth::RejectionCheck) -> Result<bool, VaultError> {
        self.inner.put_if(key, value, valid).await
    }
    async fn delete(&self, key: &SecretRef) -> Result<(), VaultError> { self.inner.delete(key).await }
}

// PERFORMANCE.md §6/§11: idle proactive refresh has no polling timer or secret
// reads. The first scan learns deadlines; credential events wake exact rescans.
#[tokio::test(start_paused = true)]
async fn idle_refresh_reads_the_vault_only_on_deadlines_or_credential_events() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(CountingVault { inner: Vault::default(), reads: AtomicUsize::new(0) });
    let mut ids = Vec::new();
    for (index, material) in [
        SecretMaterial::ApiKey("sk-test".to_owned().into()),
        SecretMaterial::ApiKey("sk-test-second".to_owned().into()),
    ].into_iter().enumerate() {
        let id = AccountId::generate();
        let record = AccountRecord {
            id: id.clone(), family: ProviderFamily::Xai,
            channel: Channel::ApiKey { workspace_id: None },
            label: format!("Idle {index}"), plan: None, secret: SecretRef::for_account(&id),
            state: AccountState::Ready, origin: MachineId::new("local"), sync: SecretSyncScope::ThisMachine,
            created_ms: now_ms() + index as i64, updated_ms: now_ms(),
        };
        vault.put(&record.secret, &material).await.unwrap();
        store.upsert(record).unwrap();
        ids.push(id);
    }
    let access = Arc::new(RefreshAccessProvider::new(
        store.clone(), vault.clone(), client(&mock), Arc::new(super_gate()),
    ));
    access.set_settings(Arc::new(support::account_settings::Settings(store)));
    let cancel = CancellationToken::new();
    let running = tokio::spawn(access.clone().run(cancel.clone()));
    let settle = || async { for _ in 0..50 { tokio::task::yield_now().await; } };
    settle().await;
    assert_eq!(vault.reads.load(Ordering::SeqCst), 2, "the first scan reads each credential once");
    for _ in 0..8 {
        tokio::time::advance(std::time::Duration::from_secs(15)).await;
        settle().await;
    }
    assert_eq!(vault.reads.load(Ordering::SeqCst), 2, "idle time reads no secrets");
    noli_gateway::auth::AccessProvider::invalidate(&*access, &ids[0]);
    access.replaced(&ids[1]);
    tokio::time::advance(std::time::Duration::from_secs(15)).await;
    settle().await;
    assert_eq!(vault.reads.load(Ordering::SeqCst), 4, "invalidation and replacement rescan once");
    tokio::time::advance(std::time::Duration::from_secs(15)).await;
    settle().await;
    assert_eq!(vault.reads.load(Ordering::SeqCst), 4);
    assert_eq!(mock.stats().refresh_calls, 0);
    cancel.cancel(); running.await.unwrap();
}

// Review regression: an invalidation that lands while an access is reading
// the vault must not be undone by that access publishing its due time.
#[tokio::test(start_paused = true)]
async fn invalidation_during_access_is_not_overwritten_by_a_stale_due_time() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let inner = Arc::new(Vault::default());
    let id = AccountId::generate();
    let record = AccountRecord {
        id: id.clone(), family: ProviderFamily::Xai, channel: Channel::ApiKey { workspace_id: None }, label: "Key".into(), plan: None,
        secret: SecretRef::for_account(&id), state: AccountState::Ready, origin: MachineId::new("local"),
        sync: SecretSyncScope::ThisMachine, created_ms: now_ms(), updated_ms: now_ms(),
    };
    inner.put(&record.secret, &SecretMaterial::ApiKey("sk-test".to_owned().into())).await.unwrap();
    store.upsert(record).unwrap();
    let held = Arc::new(HeldReadVault { inner, hold: true.into(), entered: tokio::sync::Notify::new(), release: tokio::sync::Notify::new() });
    let access = Arc::new(RefreshAccessProvider::new(
        store.clone(), held.clone(), client(&mock), Arc::new(super_gate()),
    ));
    access.set_settings(Arc::new(support::account_settings::Settings(store)));
    let reading = tokio::spawn({ let (access, id) = (access.clone(), id.clone()); async move { access.access(&id).await } });
    held.entered.notified().await;
    AccessProvider::invalidate(&*access, &id);
    held.release.notify_one();
    reading.await.unwrap().unwrap();
    // The proactive scan must still revisit the invalidated account.
    held.hold.store(true, Ordering::SeqCst);
    let cancel = CancellationToken::new();
    let running = tokio::spawn(access.clone().run(cancel.clone()));
    tokio::time::timeout(std::time::Duration::from_secs(1), held.entered.notified()).await
        .expect("a stale due time hid the invalidated account from the scan");
    held.release.notify_one();
    cancel.cancel(); running.await.unwrap();
}

// Native subscription expiry is considered by the credential consumer, never
// polled by a timer after startup has learned the account.
#[tokio::test(start_paused = true)]
async fn native_expiry_does_not_poll_secrets_and_request_access_renews_once() {
    for family in [ProviderFamily::Anthropic, ProviderFamily::OpenAi] {
        let mock = MockNative::start().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let vault = Arc::new(CountingVault { inner: Vault::default(), reads: AtomicUsize::new(0) });
        let id = AccountId::generate();
        let record = AccountRecord { id: id.clone(), family, channel: Channel::Subscription, label: "Native due".into(), plan: None,
            secret: SecretRef::for_account(&id), state: AccountState::Ready, origin: MachineId::new("local"), sync: SecretSyncScope::ThisMachine,
            created_ms: now_ms(), updated_ms: now_ms() };
        let mut tokens = mock.tokens(family);
        tokens.expires_ms = now_ms() + 600_000;
        vault.put(&record.secret, &SecretMaterial::OAuth(tokens.clone())).await.unwrap();
        store.upsert(record.clone()).unwrap();
        let access = Arc::new(RefreshAccessProvider::new(store.clone(), vault.clone(), client(&mock), Arc::new(super_gate())));
        access.set_settings(Arc::new(support::account_settings::Settings(store)));
        let cancel = CancellationToken::new();
        let running = tokio::spawn(access.clone().run(cancel.clone()));
        for _ in 0..50 { tokio::task::yield_now().await; }
        assert_eq!(vault.reads.load(Ordering::SeqCst), 1);
        tokens.expires_ms = now_ms() + 200_000;
        vault.put(&record.secret, &SecretMaterial::OAuth(tokens)).await.unwrap();
        access.replaced(&id);
        for _ in 0..8 {
            tokio::time::advance(std::time::Duration::from_secs(15)).await;
            for _ in 0..50 { tokio::task::yield_now().await; }
        }
        assert_eq!(vault.reads.load(Ordering::SeqCst), 1, "native renewal has no periodic credential reads");
        assert_eq!(mock.stats().refreshes, 0);
        access.access(&id).await.unwrap();
        assert_eq!(mock.stats().refreshes, 1);
        access.access(&id).await.unwrap();
        assert_eq!(mock.stats().refreshes, 1);
        cancel.cancel(); running.await.unwrap();
    }
}

#[tokio::test]
async fn removed_subscription_records_never_dispatch_the_native_client() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let mut record = store.get(&id).unwrap();
    record.family = ProviderFamily::Cursor;
    store.upsert(record).unwrap();
    let access = manager(store, vault, &mock, Arc::new(super_gate()));
    assert!(access.access(&id).await.is_err());
    assert!(access.force_refresh(&id).await.is_err());
    assert_eq!(mock.stats().refresh_calls, 0);
}

#[tokio::test]
async fn claude_revocation_without_native_rotation_requires_credential_replacement() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let mut record = store.get(&id).unwrap();
    record.family = ProviderFamily::Anthropic;
    store.upsert(record.clone()).unwrap();
    let original = mock.tokens(ProviderFamily::Anthropic);
    vault.put(&record.secret, &SecretMaterial::OAuth(original.clone())).await.unwrap();
    mock.fail_refresh(noli_gateway::auth::native::OAuthError::Unsupported);
    let gate = Arc::new(super_gate());
    let access = manager(store.clone(), vault.clone(), &mock, gate.clone());
    let _ = access.revoked_peer(&id).await;
    assert!(matches!(store.get(&id).unwrap().state, AccountState::Error { code } if code == "credential_replacement_required"));
    assert!(access.access(&id).await.is_err());
    let Some(SecretMaterial::OAuth(stored)) = vault.get(&record.secret).await.unwrap() else { panic!("native credentials"); };
    assert_eq!(stored.access, original.access);
    assert_eq!(stored.refresh, original.refresh);
    assert_eq!(gate.published.load(Ordering::SeqCst), 0);
    assert_eq!(mock.stats().refreshes, 0);
    assert_eq!(mock.stats().refresh_calls, 1);
}

#[tokio::test]
async fn adversarial_rejected_claude_with_unavailable_native_renewal_is_quarantined() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let mut record = store.get(&id).unwrap();
    record.family = ProviderFamily::Anthropic;
    store.upsert(record.clone()).unwrap();
    vault.put(&record.secret, &SecretMaterial::OAuth(mock.tokens(record.family))).await.unwrap();
    let access = manager(store.clone(), vault, &mock, Arc::new(super_gate()));
    let grant = access.access(&id).await.unwrap();
    mock.fail_refresh(noli_gateway::auth::native::OAuthError::Unsupported);
    assert!(access.reject(&id, grant.generation).await.is_err());
    assert!(matches!(store.get(&id).unwrap().state, AccountState::NeedsSignIn { .. }),
        "a genuinely rejected credential cannot remain routable when native recovery is unavailable");
    assert!(access.access(&id).await.is_err());
    assert_eq!(mock.stats().refresh_calls, 1);
}

#[tokio::test]
async fn adversarial_unchanged_native_refresh_preserves_generation_and_avoids_publication_churn() {
    let mock = MockNative::start().await;
    mock.unchanged_refresh();
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let record = store.get(&id).unwrap();
    let mut tokens = mock.tokens(record.family);
    tokens.expires_ms = now_ms() + 10_000;
    vault.put(&record.secret, &SecretMaterial::OAuth(tokens)).await.unwrap();
    let generation = vault.cached_generation(&record.secret).unwrap();
    let gate = Arc::new(super_gate());
    let access = manager(store, vault.clone(), &mock, gate.clone());
    assert_eq!(access.access(&id).await.unwrap().generation, generation);
    assert_eq!(access.access(&id).await.unwrap().generation, generation);
    assert_eq!(vault.cached_generation(&record.secret), Some(generation));
    assert_eq!(gate.published.load(Ordering::SeqCst), 0);
    assert_eq!(mock.stats().refresh_calls, 1, "unchanged renewal is backed off instead of writing every request");
}

#[tokio::test]
async fn unchanged_expired_native_refresh_does_not_fabricate_renewal() {
    let mock = MockNative::start().await;
    mock.unchanged_refresh();
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let record = store.get(&id).unwrap();
    let generation = vault.cached_generation(&record.secret).unwrap();
    let gate = Arc::new(super_gate());
    let access = manager(store, vault.clone(), &mock, gate.clone());
    assert!(access.access(&id).await.is_err(), "unchanged expired material cannot become usable");
    assert!(access.access(&id).await.is_err());
    assert_eq!(vault.cached_generation(&record.secret), Some(generation));
    assert_eq!(gate.published.load(Ordering::SeqCst), 0);
    assert_eq!(mock.stats().refresh_calls, 1);
}

#[tokio::test]
async fn native_renewal_preserves_changed_expiry_and_scope_without_new_bearer() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let record = store.get(&id).unwrap();
    let mut tokens = mock.tokens(record.family);
    tokens.expires_ms = now_ms() - 1;
    vault.put(&record.secret, &SecretMaterial::OAuth(tokens.clone())).await.unwrap();
    let generation = vault.cached_generation(&record.secret).unwrap();
    let mut renewed = tokens.clone();
    renewed.expires_ms = now_ms() + 3_600_000;
    renewed.id_token = Some("synthetic-renewed-identity".to_owned().into());
    renewed.scopes = noli_gateway::auth::GrantedScopes::Known(["user:inference".into()].into());
    mock.refresh_output(renewed.clone());
    let gate = Arc::new(super_gate());
    let access = manager(store, vault.clone(), &mock, gate.clone());
    let grant = access.access(&id).await.expect("native-confirmed metadata renewal is usable");
    assert_ne!(grant.generation, generation);
    let Some(SecretMaterial::OAuth(stored)) = vault.get(&record.secret).await.unwrap() else { panic!("native credentials"); };
    assert_eq!(stored.access, tokens.access);
    assert_eq!(stored.refresh, tokens.refresh);
    assert_eq!(stored.expires_ms, renewed.expires_ms);
    assert_eq!(stored.id_token, renewed.id_token);
    assert_eq!(stored.scopes, renewed.scopes);
    assert_eq!(gate.published.load(Ordering::SeqCst), 1);
    assert_eq!(access.access(&id).await.unwrap().generation, grant.generation);
    assert_eq!(mock.stats().refresh_calls, 1);
}

#[tokio::test]
async fn metadata_only_native_renewal_never_replays_rejected_claude_bearer() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(Vault::default());
    let id = add(&store, &vault, &mock).await;
    let mut record = store.get(&id).unwrap();
    record.family = ProviderFamily::Anthropic;
    store.upsert(record.clone()).unwrap();
    let tokens = mock.tokens(record.family);
    vault.put(&record.secret, &SecretMaterial::OAuth(tokens.clone())).await.unwrap();
    let gate = Arc::new(super_gate());
    let access = manager(store.clone(), vault.clone(), &mock, gate.clone());
    let grant = access.access(&id).await.unwrap();
    let mut renewed = tokens.clone();
    renewed.expires_ms += 3_600_000;
    mock.refresh_output(renewed.clone());
    let recovered = access.reject(&id, grant.generation).await.unwrap();
    assert!(recovered.material_changed);
    assert!(!recovered.replay_eligible, "metadata renewal cannot make a rejected bearer safe to replay");
    assert!(matches!(store.get(&id).unwrap().state, AccountState::NeedsSignIn { .. }));
    assert!(access.access(&id).await.is_err());
    let Some(SecretMaterial::OAuth(stored)) = vault.get(&record.secret).await.unwrap() else { panic!("native credentials"); };
    assert_eq!(stored.access, tokens.access);
    assert_eq!(stored.refresh, tokens.refresh);
    assert_eq!(stored.expires_ms, renewed.expires_ms, "quarantine must not erase durable native export");
    assert_eq!(gate.published.load(Ordering::SeqCst), 1);
    assert_eq!(mock.stats().refresh_calls, 1);
}
