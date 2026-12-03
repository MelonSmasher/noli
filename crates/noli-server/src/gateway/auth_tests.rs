#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::gateway::{auth_store::StoredAccountSettings, vault::SecretStoreVault};
use crate::secrets::FileStore;
use noli_gateway::auth::lifecycle::AccountUpdate;
use noli_gateway::auth::{AccessProvider, SecretRef};
use noli_gateway::ledger::store::GatewayStore;
use noli_gateway::AccountStore;
#[allow(dead_code)]
#[path = "../../../noli-gateway/tests/support/mod.rs"]
pub(crate) mod support;

struct UnsupportedRuntime;
#[async_trait::async_trait]
impl noli_gateway::provider::native_cli::NativeRuntimeResolver for UnsupportedRuntime {
    async fn resolve(&self, _: ProviderFamily, _: &CancellationToken) -> std::result::Result<noli_gateway::provider::native_cli::NativeRuntime, noli_gateway::provider::ProviderError> {
        Err(noli_gateway::provider::ProviderError::Unsupported("synthetic test runtime unavailable".into()))
    }
    async fn verify(&self, _: ProviderFamily, _: &noli_gateway::provider::native_cli::NativeRuntime, _: &CancellationToken) -> std::result::Result<(), noli_gateway::provider::ProviderError> {
        Err(noli_gateway::provider::ProviderError::Unsupported("synthetic test runtime unavailable".into()))
    }
}
pub(crate) fn native_host(dir: &std::path::Path, vault: Arc<dyn noli_gateway::auth::CredentialVault>) -> Arc<noli_gateway::provider::native_cli::NativeClientHost> {
    Arc::new(noli_gateway::provider::native_cli::NativeClientHost::new(dir.join("native-test-profiles"), Arc::new(UnsupportedRuntime), vault))
}

use support::auth_client::{MockNative, client};
fn stored_settings(
    dir: &std::path::Path,
    store: Arc<GatewayStore>,
    machine: &str,
) -> StoredAccountSettings {
    let replica = Arc::new(std::sync::OnceLock::new());
    replica
        .set(Arc::new(crate::gateway::replica::ReplicaService::new(
            store.clone(),
            Arc::new(
                crate::native_settings::NativeSettingsStore::open(dir, machine.into()).unwrap(),
            ),
            CancellationToken::new(),
            std::sync::Weak::new(),
        )))
        .unwrap();
    StoredAccountSettings {
        store,
        replica,
        machine: MachineId::new(machine),
    }
}
pub(super) fn service(
    dir: &std::path::Path,
    mock: &MockNative,
    updates: Arc<Mutex<Vec<ui::GatewayItem>>>,
) -> Arc<AuthService> {
    let store = Arc::new(GatewayStore::open(dir).unwrap());
    let vault = Arc::new(SecretStoreVault::new(Arc::new(FileStore::new(
        dir.join("secrets.json"),
    ))));
    let client = client(mock);
    let access = Arc::new(RefreshAccessProvider::new(
        store.clone(),
        vault.clone(),
        client.clone(),
        Arc::new(AlwaysRefreshGate),
    ));
    let settings = Arc::new(stored_settings(dir, store.clone(), "native-test"));
    access.set_settings(settings.clone());
    let native = native_host(dir, vault.clone());
    Arc::new(AuthService {
        accounts: Arc::new(AccountManager {
            accounts: store.clone(),
            vault,
            settings,
            access,
            origin: MachineId::new("native-test"),
        }),
        keys: KeyChecker::new().unwrap(),
        client,
        native,
        active: Mutex::new(HashMap::new()),
        adapters: Mutex::new(HashMap::from([
            (ProviderFamily::Anthropic, Arc::new(FixtureDiscovery(ProviderFamily::Anthropic)) as Arc<dyn ProviderAdapter>),
            (ProviderFamily::OpenAi, Arc::new(FixtureDiscovery(ProviderFamily::OpenAi)) as Arc<dyn ProviderAdapter>),
        ])),
        publish: Arc::new(move |item| {
            updates.lock().push(item);
        }),
        forget: Arc::new(|_| {}),
        cancel: CancellationToken::new(),
        list_runs: std::sync::atomic::AtomicUsize::new(0),
        list_delay: Mutex::new(Duration::ZERO),
    })
}
pub(super) async fn finished(auth: &AuthService) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !auth.active.lock().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn login_publishes_all_phases_and_two_accounts_persist_in_real_vault() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let updates = Arc::new(Mutex::new(Vec::new()));
    let auth = service(dir.path(), &mock, updates.clone());
    for sync in [SecretSyncScope::ThisMachine, SecretSyncScope::Fleet] {
        let response = auth.login(ui::LoginProvider::Codex, None, if sync == SecretSyncScope::Fleet { ui::SyncChoice::Fleet } else { ui::SyncChoice::ThisMachine }).await.unwrap();
        assert!(matches!(response.phase, ui::LoginPhase::Starting));
        finished(&auth).await;
        let id = updates.lock().iter().rev().find_map(|item| match item {
            ui::GatewayItem::Login(ui::LoginView { phase: ui::LoginPhase::Done { account, .. }, .. }) => Some(account.id.clone()),
            _ => None,
        }).unwrap();
        assert_eq!(auth.accounts.accounts.get(&AccountId::new(id)).unwrap().sync, sync);
    }
    let accounts = auth.list().await.unwrap();
    assert_eq!(accounts.len(), 2);
    assert_ne!(accounts[0].id, accounts[1].id);
    let phases: Vec<_> = updates
        .lock()
        .iter()
        .filter_map(|item| match item {
            ui::GatewayItem::Login(login) => Some(match login.phase {
                ui::LoginPhase::Starting => "starting",
                ui::LoginPhase::OpenBrowser { .. } => "open",
                ui::LoginPhase::WaitingForApproval => "waiting",
                ui::LoginPhase::Finishing => "finishing",
                ui::LoginPhase::Done { .. } => "done",
                ui::LoginPhase::Failed { .. } => "failed",
            }),
            _ => None,
        })
        .collect();
    assert_eq!(
        phases,
        [
            "starting",
            "open",
            "finishing",
            "done",
            "starting",
            "open",
            "finishing",
            "done"
        ]
    );
    for account in &accounts {
        auth.accounts
            .access
            .force_refresh(&AccountId::new(&account.id))
            .await
            .unwrap();
    }
    assert_eq!(mock.stats().refreshes, 2);
    auth.cancel.cancel();
    drop(auth);
    let restarted = service(dir.path(), &mock, updates);
    assert_eq!(restarted.list().await.unwrap().len(), 2);
    for account in &accounts {
        assert_eq!(restarted.accounts.accounts.get(&AccountId::new(&account.id)).unwrap().sync,
            if matches!(account.synced, ui::AccountSync::Everywhere) { SecretSyncScope::Fleet } else { SecretSyncScope::ThisMachine });
    }
    for account in &accounts {
        restarted
            .accounts
            .access
            .access(&AccountId::new(&account.id))
            .await
            .unwrap();
    }
    assert_eq!(mock.stats().refreshes, 2);
    restarted.cancel.cancel();
}
#[tokio::test]
async fn acceptance_returns_while_native_launch_is_blocked_and_cancel_cleans_the_slot() {
    for provider in [ui::LoginProvider::Claude, ui::LoginProvider::Codex] {
    let mock = MockNative::start().await;
    mock.block_login();
    let dir = tempfile::tempdir().unwrap();
    let updates = Arc::new(Mutex::new(Vec::new()));
    let auth = service(dir.path(), &mock, updates.clone());
    let response = tokio::time::timeout(Duration::from_millis(500), auth.login(provider, None, ui::SyncChoice::ThisMachine)).await.unwrap().unwrap();
    assert!(matches!(response.phase, ui::LoginPhase::Starting));
    tokio::time::timeout(Duration::from_secs(5), mock.login_entered.notified()).await.unwrap();
    assert_eq!(auth.active.lock().len(), 1);
    assert!(auth.list().await.unwrap().is_empty());
    auth.cancel_login(&response.login_id);
    finished(&auth).await;
    assert!(updates.lock().iter().any(|item| matches!(item, ui::GatewayItem::Login(ui::LoginView { phase: ui::LoginPhase::Failed { reason: ui::LoginFailure::Cancelled, .. }, .. }))));
    assert!(!updates.lock().iter().any(|item| matches!(item, ui::GatewayItem::Login(ui::LoginView { phase: ui::LoginPhase::Done { .. }, .. }))));
    assert!(auth.list().await.unwrap().is_empty());
    assert_eq!(mock.stats().login_calls, 1);
    auth.cancel.cancel();
    }
}

#[tokio::test]
async fn update_remove_and_reenable_preserve_token_health() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let auth = service(dir.path(), &mock, Arc::default());
    let record = auth.accounts.save(ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None },
        "Personal".into(), SecretSyncScope::Fleet,
        SecretMaterial::ApiKey("first-fixture".to_owned().into()), None).await.unwrap();
    let id = record.id;
    auth.accounts
        .update(
            &id,
            AccountUpdate {
                label: Some("Work".into()),
                enabled: Some(false),
                order: Some(4),
                weight: Some(3),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let account = auth.list().await.unwrap().remove(0);
    assert_eq!(
        (
            account.label.as_str(),
            account.order,
            account.weight,
            account.enabled
        ),
        ("Work", 4, 3, false)
    );
    auth.accounts.remove(&id, false).await.unwrap();
    assert!(auth.accounts.accounts.get(&id).is_some());
    auth.accounts.remove(&id, true).await.unwrap();
    assert!(auth.accounts.accounts.get(&id).is_none());
    assert!(
        auth.accounts
            .vault
            .get(&SecretRef::for_account(&id))
            .await
            .unwrap()
            .is_none()
    );
    auth.cancel.cancel();
}

fn runtime(dir: &std::path::Path) -> Arc<crate::runtime::Runtime> {
    use crate::runtime::{Runtime, RuntimeConfig, ServerIdentity};
    Runtime::with_factory(
        Arc::new(noli_core::Core::open(&dir.join("noli.db")).unwrap()),
        RuntimeConfig {
            identity: ServerIdentity {
                server_id: "auth-startup".into(),
                server_version: "test".into(),
                started_ms: 0,
            },
            data_dir: dir.to_owned(),
            host: noli_host::Host::local(),
            launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()),
            omp_path: None,
            secrets: Arc::new(FileStore::new(dir.join("secrets.json"))),
            live: Arc::new(|_, _| {}),
        },
        Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new())),
    )
    .unwrap()
}

#[tokio::test]
async fn new_native_identity_is_reused_and_invalid_identity_disables_only_auth() {
    let dir = tempfile::tempdir().unwrap();
    let first = runtime(dir.path());
    let origin = first.gateway.auth().unwrap().accounts.origin.clone();
    assert_eq!(origin.as_str(), "auth-startup");
    first.shutdown().await;
    drop(first);
    let restarted = runtime(dir.path());
    assert_eq!(restarted.gateway.auth().unwrap().accounts.origin, origin);
    restarted.shutdown().await;
    drop(restarted);
    let path = dir.path().join("native-settings/state.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    state["sync"]["signing_seed"] = serde_json::Value::String(String::new());
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    let unavailable = runtime(dir.path());
    assert!(unavailable.gateway.available());
    assert!(unavailable.gateway.auth().is_err());
    unavailable.shutdown().await;
}

#[tokio::test]
async fn local_rpc_checks_adds_updates_and_removes_key_with_no_credential_echo() {
    use crate::gateway::rpc;
    use axum::http::{Method, StatusCode};
    use serde_json::json;
    use support::mock_upstream::{MockUpstream, Reply};
    let up = MockUpstream::start().await;
    up.repeat(
        Method::GET,
        "/v1/models",
        Reply::json(StatusCode::OK, &json!({"data":[{"id":"fixture-model"}]})),
    );
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime(dir.path());
    runtime.gateway.start_replica(Arc::downgrade(&runtime));
    let gateway = &runtime.gateway;
    let checked = rpc::handle(
        gateway,
        ui::GatewayRequest::KeysCheck {
            secret: ui::KeySecret::new("sk-proj-private-fixture".into()),
            provider: Some(ui::ProviderKind::OpenAiCompatible),
            base_url: Some(up.base_url()),
            workspace_id: None,
        },
    )
    .await
    .unwrap();
    assert!(serde_json::to_string(&checked).unwrap().contains("works"));
    let added = rpc::handle(
        gateway,
        ui::GatewayRequest::KeysAdd {
            secret: ui::KeySecret::new("sk-proj-private-fixture".into()),
            provider: ui::ProviderKind::OpenAiCompatible,
            label: Some("Local fixture".into()),
            base_url: Some(up.base_url()),
            sync: ui::SyncChoice::ThisMachine,
            workspace_id: None,
        },
    )
    .await
    .unwrap();
    let public = serde_json::to_value(&added).unwrap();
    assert!(!public.to_string().contains("sk-proj-private-fixture"));
    let ui::GatewayResponse::KeysAdd(account) = added else {
        panic!("account response");
    };
    assert_eq!(account.models, 1);
    assert_eq!(account.synced, ui::AccountSync::ThisMachineOnly);
    rpc::handle(
        gateway,
        ui::GatewayRequest::AccountsUpdate {
            account_id: account.id.clone(),
            label: Some("Renamed".into()),
            enabled: Some(false),
            order: Some(2),
            weight: Some(3),
            sync: None,
        },
    )
    .await
    .unwrap();
    let ui::GatewayResponse::AccountsList(accounts) =
        rpc::handle(gateway, ui::GatewayRequest::AccountsList)
            .await
            .unwrap()
    else {
        panic!("accounts response");
    };
    assert_eq!(accounts[0].label, "Renamed");
    assert!(!accounts[0].enabled);
    rpc::handle(
        gateway,
        ui::GatewayRequest::AccountsRemove {
            account_id: account.id,
            everywhere: false,
        },
    )
    .await
    .unwrap();
    let ui::GatewayResponse::AccountsList(accounts) =
        rpc::handle(gateway, ui::GatewayRequest::AccountsList)
            .await
            .unwrap()
    else {
        panic!("accounts response");
    };
    assert!(accounts.is_empty());
    assert_eq!(up.requests().len(), 2);
    runtime.shutdown().await;
}

#[tokio::test]
async fn organization_key_rpcs_explain_refusals_and_save_only_the_checked_workspace() {
    use axum::http::{Method, StatusCode};
    use noli_gateway::auth::keycheck::Refusal;
    use serde_json::json;
    use support::mock_upstream::{MockUpstream, Reply};
    let up = MockUpstream::start().await;
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut auth = service(dir.path(), &mock, Arc::new(Mutex::new(Vec::new())));
    Arc::get_mut(&mut auth).unwrap().keys = KeyChecker::new().unwrap().with_endpoints(std::collections::BTreeMap::from([
        (ProviderFamily::Anthropic, format!("{}/v1/", up.base_url()).parse().unwrap()),
    ]));
    let gateway_dir = tempfile::tempdir().unwrap();
    let gateway = crate::gateway::GatewayService::open_with_pricing_feed(gateway_dir.path(), Arc::new(FileStore::new(gateway_dir.path().join("secrets.json"))), "http://127.0.0.1:0/prices".into()).unwrap();
    assert!(gateway.auth.set(auth.clone()).is_ok());
    let key = || ui::KeySecret::new("sk-ant-api03-private-fixture".into());
    let workspace_required = || Reply::json(StatusCode::BAD_REQUEST, &json!({"type":"error","error":{"type":"invalid_request_error",
        "message":"This API key is not scoped to a workspace, so this request must include the anthropic-workspace-id header. upstream-private-detail"}}));
    up.push(Method::GET, "/v1/models", workspace_required());
    let refused = crate::gateway::rpc_keys::handle_check(&gateway, key(), Some(ui::ProviderKind::Anthropic), None, None).await.unwrap();
    assert_eq!(refused.result, ui::KeyResult::Rejected { message: refusal_message(Refusal::WorkspaceRequired).into() });
    up.push(Method::GET, "/v1/models", workspace_required());
    let unscoped = crate::gateway::rpc_keys::handle_add(&gateway, key(), ui::ProviderKind::Anthropic, None, None, ui::SyncChoice::ThisMachine, None).await.unwrap_err();
    assert!(format!("{unscoped:?}").contains(refusal_message(Refusal::WorkspaceRequired)));
    let invalid = crate::gateway::rpc_keys::handle_add(&gateway, key(), ui::ProviderKind::Anthropic, None, None, ui::SyncChoice::ThisMachine, Some("default".into())).await.unwrap_err();
    assert!(format!("{invalid:?}").contains("valid workspace ID"));
    assert_eq!(up.requests().len(), 2, "an invalid workspace is refused before the key is sent");
    up.repeat(Method::GET, "/v1/models", Reply::json(StatusCode::OK, &json!({"data":[{"id":"claude-fixture"}]})));
    let checked = crate::gateway::rpc_keys::handle_check(&gateway, key(), None, None, Some("wrkspc_01Fixture".into())).await.unwrap();
    assert!(matches!(checked.result, ui::KeyResult::Works { models: 1, .. }));
    let view = crate::gateway::rpc_keys::handle_add(&gateway, key(), ui::ProviderKind::Anthropic, None, None, ui::SyncChoice::ThisMachine, Some("wrkspc_01Fixture".into())).await.unwrap();
    let requests = up.requests();
    assert_eq!(requests.len(), 4, "keys.add revalidates with the same workspace");
    assert!(requests[2..].iter().all(|request| request.header("anthropic-workspace-id") == Some("wrkspc_01Fixture")));
    let saved = auth.accounts.accounts.get(&AccountId::new(view.id.clone())).unwrap();
    assert_eq!(saved.channel, Channel::ApiKey { workspace_id: Some("wrkspc_01Fixture".to_owned().try_into().unwrap()) });
    for public in [serde_json::to_string(&refused).unwrap(), format!("{unscoped:?}"), format!("{invalid:?}"), serde_json::to_string(&view).unwrap()] {
        assert!(!public.contains("private-fixture") && !public.contains("upstream-private-detail"), "{public}");
    }
    auth.cancel.cancel();
}

#[tokio::test]
async fn cancellation_during_finishing_lock_wait_preserves_existing_credential() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let updates = Arc::new(Mutex::new(Vec::new()));
    let auth = service(dir.path(), &mock, updates.clone());
    let old_tokens = mock.tokens(ProviderFamily::OpenAi);
    let old_access = old_tokens.access.clone();
    let old = auth.accounts.save(ProviderFamily::OpenAi, Channel::Subscription,
        "Existing fixture".into(), SecretSyncScope::Fleet,
        SecretMaterial::OAuth(old_tokens), None).await.unwrap();
    let id = old.id.clone();
    let guard = auth.accounts.access.lock_account(&id).await;
    let response = auth.login(ui::LoginProvider::Codex, Some(id.to_string()), ui::SyncChoice::ThisMachine).await.unwrap();
    assert!(matches!(response.phase, ui::LoginPhase::Starting));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if updates.lock().iter().any(|item| {
                matches!(
                    item,
                    ui::GatewayItem::Login(ui::LoginView {
                        phase: ui::LoginPhase::Finishing,
                        ..
                    })
                )
            }) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // A queued observer acquires only after the login's own account-lock wait;
    // finishing is not merely observed before save has started.
    let queued = auth.accounts.access.lock_account(&id);
    tokio::pin!(queued);
    assert!(matches!(
        futures::poll!(queued.as_mut()),
        std::task::Poll::Pending
    ));
    auth.cancel_login(&response.login_id);
    drop(guard);
    let _after_login = queued.await;
    finished(&auth).await;
    {
        let events = updates.lock();
        assert!(!events.iter().any(|item| matches!(
            item,
            ui::GatewayItem::Login(ui::LoginView {
                phase: ui::LoginPhase::Done { .. },
                ..
            })
        )));
        assert!(events.iter().any(|item| matches!(
            item,
            ui::GatewayItem::Login(ui::LoginView {
                phase: ui::LoginPhase::Failed {
                    reason: ui::LoginFailure::Cancelled,
                    ..
                },
                ..
            })
        )));
    }
    assert_eq!(auth.accounts.accounts.get(&id).unwrap(), old);
    assert!(
        matches!(auth.accounts.vault.get(&SecretRef::for_account(&id)).await.unwrap(), Some(SecretMaterial::OAuth(tokens)) if tokens.access == old_access)
    );
    auth.cancel.cancel();
}

#[tokio::test]
async fn cancelled_native_launches_release_admission_for_later_signins() {
    let mock = MockNative::start().await;
    mock.block_login();
    let dir = tempfile::tempdir().unwrap();
    let auth = service(dir.path(), &mock, Arc::default());
    for _ in 0..17 {
        let response = auth.login(ui::LoginProvider::Codex, None, ui::SyncChoice::Fleet).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), mock.login_entered.notified()).await.unwrap();
        assert_eq!(auth.active.lock().len(), 1);
        auth.cancel_login(&response.login_id);
        finished(&auth).await;
        assert!(auth.active.lock().is_empty());
    }
    mock.login_release.add_permits(1);
    auth.login(ui::LoginProvider::Codex, None, ui::SyncChoice::Fleet).await.unwrap();
    finished(&auth).await;
    assert_eq!(auth.list().await.unwrap().len(), 1);
    auth.cancel.cancel();
}


struct PausedSecretStore {
    inner: FileStore,
    pause: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
    finished: tokio::sync::Notify,
    released: Mutex<bool>,
    release: parking_lot::Condvar,
}
impl std::fmt::Debug for PausedSecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PausedSecretStore")
    }
}
struct ReleaseWrite(Arc<PausedSecretStore>);
impl Drop for ReleaseWrite {
    fn drop(&mut self) {
        *self.0.released.lock() = true;
        self.0.release.notify_all();
    }
}
impl PausedSecretStore {
    fn new(path: std::path::PathBuf) -> Arc<Self> {
        Arc::new(Self {
            inner: FileStore::new(path),
            pause: std::sync::atomic::AtomicBool::new(false),
            entered: tokio::sync::Notify::new(),
            finished: tokio::sync::Notify::new(),
            released: Mutex::new(false),
            release: parking_lot::Condvar::new(),
        })
    }
    fn pause_next(self: &Arc<Self>) -> ReleaseWrite {
        *self.released.lock() = false;
        self.pause.store(true, std::sync::atomic::Ordering::SeqCst);
        ReleaseWrite(self.clone())
    }
}
impl crate::secrets::SecretStore for PausedSecretStore {
    fn get(&self, key: &str) -> std::result::Result<Option<String>, crate::secrets::SecretError> {
        self.inner.get(key)
    }
    fn set(&self, key: &str, value: &str) -> std::result::Result<(), crate::secrets::SecretError> {
        self.inner.set(key, value)
    }
    fn compare_exchange(
        &self,
        key: &str,
        expected: Option<&str>,
        replacement: Option<&str>,
    ) -> std::result::Result<bool, crate::secrets::SecretError> {
        let paused = self.pause.swap(false, std::sync::atomic::Ordering::SeqCst);
        if paused {
            self.entered.notify_one();
            let mut released = self.released.lock();
            while !*released {
                self.release.wait(&mut released);
            }
        }
        let result = self.inner.compare_exchange(key, expected, replacement);
        if paused {
            self.finished.notify_one();
        }
        result
    }
    fn delete(&self, key: &str) -> std::result::Result<(), crate::secrets::SecretError> {
        self.inner.delete(key)
    }
    fn info(&self) -> noli_ui_api::SecretStoreInfo {
        self.inner.info()
    }
}

#[tokio::test]
async fn aborted_native_rotation_preserves_rotated_file_credential() {
    // Sol's paused FileStore reproduction, with both a fresh and expired token.
    for _ in 0..2 {
        let mock = MockNative::start().await;
        let dir = tempfile::tempdir().unwrap();
        let backend = PausedSecretStore::new(dir.path().join("secrets.json"));
        let vault = Arc::new(SecretStoreVault::new(backend.clone()));
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let client = support::auth_client::client(&mock);
        let mut tokens = mock.tokens(ProviderFamily::Anthropic);
        tokens.expires_ms = now_ms() - 1;
        let id = AccountId::generate();
        let key = SecretRef::for_account(&id);
        vault
            .put(&key, &SecretMaterial::OAuth(tokens))
            .await
            .unwrap();
        store
            .upsert(AccountRecord {
                id: id.clone(),
                family: ProviderFamily::Anthropic,
                channel: Channel::Subscription,
                label: "Identity fixture".into(),
                plan: None,
                secret: key.clone(),
                state: AccountState::Ready,
                origin: MachineId::new("review"),
                sync: SecretSyncScope::Fleet,
                created_ms: now_ms(),
                updated_ms: now_ms(),
            })
            .unwrap();
        let access = Arc::new(RefreshAccessProvider::new(
            store.clone(),
            vault.clone(),
            client,
            Arc::new(AlwaysRefreshGate),
            ));
        access.set_settings(Arc::new(stored_settings(dir.path(), store.clone(), "review")));
        let release = backend.pause_next();
        let waiter = {
            let access = access.clone();
            let id = id.clone();
            tokio::spawn(async move { access.access(&id).await })
        };
        tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
            .await
            .unwrap();
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        let next = access.access(&id);
        tokio::pin!(next);
        assert!(matches!(
            futures::poll!(next.as_mut()),
            std::task::Poll::Pending
        ));
        assert_eq!(mock.stats().refreshes, 1);
        let Some(SecretMaterial::OAuth(tokens)) = vault.get(&key).await.unwrap() else {
            panic!("OAuth fixture");
        };
        assert!(!tokens.extra.contains_key("device_id"));
        drop(release);
        tokio::time::timeout(Duration::from_secs(5), backend.finished.notified())
            .await
            .unwrap();
        let grant = tokio::time::timeout(Duration::from_secs(5), next)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(mock.stats().refreshes, 1);
        let Some(SecretMaterial::OAuth(stored)) = vault.get(&key).await.unwrap() else { panic!("native credential"); };
        assert_eq!(stored.access.as_str(), "synthetic-access-2");
        assert!(stored.expires_ms > now_ms());
        assert_eq!(access.access(&id).await.unwrap().generation, grant.generation);
        assert_eq!(mock.stats().reuse_detections, 0);
        assert_eq!(store.get(&id).unwrap().state, AccountState::Ready);
    }
}

#[tokio::test]
async fn superseded_file_vault_writes_and_deletes_fail_without_overwriting() {
    use noli_gateway::auth::VaultError;
    for mode in 0..4 {
        let dir = tempfile::tempdir().unwrap();
        let backend = PausedSecretStore::new(dir.path().join("secrets.json"));
        let vault = Arc::new(SecretStoreVault::new(backend.clone()));
        let key = SecretRef::for_account(&AccountId::generate());
        let original = SecretMaterial::ApiKey("original-fixture".to_owned().into());
        vault.put(&key, &original).await.unwrap();
        let release = backend.pause_next();
        let stale = {
            let vault = vault.clone();
            let key = key.clone();
            tokio::spawn(async move {
                if mode == 3 {
                    vault.delete(&key).await
                } else {
                    vault
                        .put(
                            &key,
                            &SecretMaterial::ApiKey("stale-fixture".to_owned().into()),
                        )
                        .await
                }
            })
        };
        tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
            .await
            .unwrap();
        // The fence belongs to the stored generation, not a particular vault instance.
        let newer = SecretStoreVault::new(backend.clone());
        match mode {
            1 => newer.delete(&key).await.unwrap(),
            2 => {
                newer.delete(&key).await.unwrap();
                newer.put(&key, &original).await.unwrap();
            }
            _ => newer
                .put(
                    &key,
                    &SecretMaterial::ApiKey("newer-fixture".to_owned().into()),
                )
                .await
                .unwrap(),
        }
        drop(release);
        let outcome = tokio::time::timeout(Duration::from_secs(5), stale)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(outcome, Err(VaultError::Conflict(_))));
        let recovered = vault.get(&key).await.unwrap();
        match mode {
            1 => assert!(recovered.is_none()),
            2 => assert!(
                matches!(recovered, Some(SecretMaterial::ApiKey(value)) if value.as_str() == "original-fixture")
            ),
            _ => assert!(
                matches!(recovered, Some(SecretMaterial::ApiKey(value)) if value.as_str() == "newer-fixture")
            ),
        }
    }
}

#[tokio::test]
async fn native_credentials_real_vault_restart_generation_isolation_and_redaction() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let auth = service(dir.path(), &mock, Arc::default());
    for provider in [ui::LoginProvider::Claude, ui::LoginProvider::Claude, ui::LoginProvider::Claude, ui::LoginProvider::Codex, ui::LoginProvider::Codex] {
        auth.login(provider, None, ui::SyncChoice::Fleet).await.unwrap();
        finished(&auth).await;
    }
    let records = auth.accounts.accounts.list();
    assert_eq!(records.len(), 5);
    assert_eq!(records.iter().filter(|record| record.family == ProviderFamily::Anthropic).count(), 3);
    assert_eq!(records.iter().filter(|record| record.family == ProviderFamily::OpenAi).count(), 2);
    assert_eq!(records.iter().map(|record| record.secret.clone()).collect::<std::collections::HashSet<_>>().len(), 5);
    assert_ne!(records[0].secret, records[1].secret);
    let mut grants = Vec::new();
    for record in &records {
        let mut tasks = Vec::new();
        for _ in 0..32 { let access = auth.accounts.access.clone(); let id = record.id.clone(); tasks.push(tokio::spawn(async move { access.access(&id).await.unwrap() })); }
        let first = tasks.remove(0).await.unwrap();
        for task in tasks { assert_eq!(task.await.unwrap().generation, first.generation); }
        let rotated = auth.accounts.access.force_refresh(&record.id).await.unwrap();
        assert_ne!(rotated.generation, first.generation);
        assert!(!format!("{rotated:?}").contains("synthetic-access"));
        grants.push(rotated);
    }
    auth.cancel.cancel(); drop(auth);
    let restarted = service(dir.path(), &mock, Arc::default());
    for (record, grant) in records.iter().zip(grants) {
        let after = restarted.accounts.access.access(&record.id).await.unwrap();
        assert_eq!(after.generation, grant.generation);
        assert_eq!(after.scopes, grant.scopes);
    }
    assert_eq!(mock.stats().refreshes, 5);
    assert_eq!(mock.stats().reuse_detections, 0);
    restarted.cancel.cancel();
}


// Unix only: these fence the keyring crate's stores (Keychain, Secret
// Service) through its mock builder; Windows uses noli-platform's Credential
// Manager store, tested there.
#[cfg(unix)]
struct PersistentKeyringBuilder {
    root: std::path::PathBuf,
    stale: bool,
    reads: Arc<std::sync::atomic::AtomicUsize>,
}
#[cfg(unix)]
struct PersistentKeyringCredential {
    root: std::path::PathBuf,
    stale: bool,
    reads: Arc<std::sync::atomic::AtomicUsize>,
}
#[cfg(unix)]
impl keyring::credential::CredentialBuilderApi for PersistentKeyringBuilder {
    fn build(
        &self,
        _: Option<&str>,
        service: &str,
        _: &str,
    ) -> keyring::Result<Box<keyring::Credential>> {
        assert_eq!(service, crate::secrets::KEYCHAIN_SERVICE);
        Ok(Box::new(PersistentKeyringCredential {
            root: self.root.clone(),
            stale: self.stale,
            reads: self.reads.clone(),
        }))
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
#[cfg(unix)]
impl keyring::credential::CredentialApi for PersistentKeyringCredential {
    fn set_secret(&self, value: &[u8]) -> keyring::Result<()> {
        if !self.stale {
            std::fs::write(self.root.join("newer-writing"), b"ready").unwrap();
            wait_keyring_file(&self.root.join("release-newer"));
        }
        crate::paths::write_atomic(&self.root.join("value"), value, 0o600).unwrap();
        Ok(())
    }
    fn get_secret(&self) -> keyring::Result<Vec<u8>> {
        let value = std::fs::read(self.root.join("value")).map_err(|_| keyring::Error::NoEntry)?;
        if self.stale && self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            // Pause the older writer after reading its expected generation but
            // before CAS; the newer writer must be able to commit first.
            std::fs::write(self.root.join("stale-read"), b"ready").unwrap();
            wait_keyring_file(&self.root.join("release-stale"));
        }
        Ok(value)
    }
    fn delete_credential(&self) -> keyring::Result<()> {
        std::fs::remove_file(self.root.join("value")).map_err(|_| keyring::Error::NoEntry)
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
#[cfg(unix)]
fn wait_keyring_file(path: &std::path::Path) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !path.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "keyring coordination timeout"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(unix)]
#[test]
fn keychain_cross_process_child() {
    let Some(root) = std::env::var_os("NOLI_TEST_KEYRING_ROOT") else {
        return;
    };
    let root = std::path::PathBuf::from(root);
    let stale = std::env::var_os("NOLI_TEST_KEYRING_STALE").is_some();
    let instance = root.join(if stale { "desktop" } else { "headless" });
    std::fs::create_dir_all(&instance).unwrap();
    let paths = crate::paths::ServerPaths::new(instance.clone(), instance);
    let _server_owner = crate::instance::InstanceLock::acquire(&paths).unwrap();
    keyring::set_default_credential_builder(Box::new(PersistentKeyringBuilder {
        root: root.clone(),
        stale,
        reads: Arc::default(),
    }));
    if std::env::var_os("NOLI_TEST_KEYRING_DIRECT_CAS").is_some() {
        use crate::secrets::SecretStore;
        if !stale {
            std::fs::write(root.join("newer-ready"), b"ready").unwrap();
        }
        let accepted = crate::secrets::KeychainStore
            .compare_exchange(
                "gateway.account.review-cas-fixture",
                Some("original-fixture"),
                Some(if stale {
                    "first-fixture"
                } else {
                    "second-fixture"
                }),
            )
            .unwrap();
        // The first CAS already owns the lock when paused inside its read.
        // It commits first; the second must observe that generation and fail.
        assert_eq!(accepted, stale);
        return;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let vault = SecretStoreVault::new(Arc::new(crate::secrets::KeychainStore));
        let key = SecretRef::for_account(&AccountId::new("00000000-0000-4000-8000-000000000087"));
        let value = if stale {
            "stale-fixture"
        } else {
            "newer-fixture"
        };
        let result = vault
            .put(&key, &SecretMaterial::ApiKey(value.to_owned().into()))
            .await;
        if stale {
            assert!(matches!(
                result,
                Err(noli_gateway::auth::VaultError::Conflict(_))
            ));
        } else {
            result.unwrap();
        }
    });
}

#[cfg(unix)]
struct KeyringChild(std::process::Child);
#[cfg(unix)]
impl KeyringChild {
    fn wait(&mut self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                assert!(status.success(), "keyring child failed");
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "keyring child timeout"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
#[cfg(unix)]
impl Drop for KeyringChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
#[test]
fn keychain_cas_fences_two_processes_with_distinct_server_directories() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("value"), b"original-fixture").unwrap();
    let executable = std::env::current_exe().unwrap();
    let spawn = |stale: bool| {
        let mut command = std::process::Command::new(&executable);
        command
            .args([
                "--exact",
                "gateway::auth::tests::keychain_cross_process_child",
                "--nocapture",
            ])
            .env("NOLI_TEST_KEYRING_ROOT", dir.path())
            .env("HOME", dir.path())
            .stdout(std::process::Stdio::null());
        if stale {
            command.env("NOLI_TEST_KEYRING_STALE", "1");
        } else {
            command.env_remove("NOLI_TEST_KEYRING_STALE");
        }
        KeyringChild(command.spawn().unwrap())
    };
    let mut stale = spawn(true);
    wait_keyring_file(&dir.path().join("stale-read"));
    let mut newer = spawn(false);
    wait_keyring_file(&dir.path().join("newer-writing"));
    // The replacement itself is paused. The entire read/compare/write section,
    // not merely the backend read, must retain the cross-process service lock.
    let lock_path = dir
        .path()
        .join(".noli/keychain-locks")
        .join(format!("{}.lock", crate::secrets::KEYCHAIN_SERVICE));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    assert!(matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
    std::fs::write(dir.path().join("release-stale"), b"ready").unwrap();
    std::fs::write(dir.path().join("release-newer"), b"ready").unwrap();
    newer.wait();
    stale.wait();
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("value")).unwrap()).unwrap();
    assert!(saved["material"]["value"].as_str() == Some("newer-fixture"));
    assert!(uuid::Uuid::parse_str(saved["revision"].as_str().unwrap()).is_ok());
    // The lock is persistent, private and automatically released at process exit.
    assert!(noli_platform::fs::is_private(&lock_path).unwrap());
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock_path)
        .unwrap();
    file.try_lock().unwrap();
}

#[cfg(unix)]
#[test]
fn keychain_process_lock_fences_two_supported_server_dirs() {
    // Sol's direct-CAS reproduction: pause inside the first keyring read while
    // the other supported server instance tries the same expected generation.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("value"), b"original-fixture").unwrap();
    let executable = std::env::current_exe().unwrap();
    let spawn = |stale: bool| {
        let mut command = std::process::Command::new(&executable);
        command
            .args([
                "--exact",
                "gateway::auth::tests::keychain_cross_process_child",
                "--nocapture",
            ])
            .env("NOLI_TEST_KEYRING_ROOT", dir.path())
            .env("NOLI_TEST_KEYRING_DIRECT_CAS", "1")
            .env("HOME", dir.path())
            .stdout(std::process::Stdio::null());
        if stale {
            command.env("NOLI_TEST_KEYRING_STALE", "1");
        } else {
            command.env_remove("NOLI_TEST_KEYRING_STALE");
        }
        KeyringChild(command.spawn().unwrap())
    };
    let mut first = spawn(true);
    wait_keyring_file(&dir.path().join("stale-read"));
    let mut second = spawn(false);
    wait_keyring_file(&dir.path().join("newer-ready"));
    std::fs::write(dir.path().join("release-stale"), b"ready").unwrap();
    first.wait();
    second.wait();
    assert!(std::fs::read(dir.path().join("value")).unwrap() == b"first-fixture");
}

#[tokio::test]
async fn vertex_location_is_typed_metadata_and_survives_restart_without_secret_json() {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockNative::start().await;
    let auth = service(dir.path(), &mock, Arc::new(Mutex::new(Vec::new())));
    let json = "{\"type\":\"authorized_user\",\"quota_project_id\":\"project-one\",\"client_id\":\"client\",\"client_secret\":\"vertex-private-canary\",\"refresh_token\":\"refresh-canary\"}";
    let record = auth
        .accounts
        .save(
            ProviderFamily::Gemini,
            Channel::Vertex {
                location: Default::default(),
            },
            "Vertex AI · project project-one".into(),
            noli_gateway::accounts::SecretSyncScope::ThisMachine,
            SecretMaterial::ServiceAccount(json.to_owned().into()),
            None,
        )
        .await
        .unwrap();
    let changed = auth
        .accounts
        .set_vertex_location(&record.id, "us-central1".to_owned().try_into().unwrap())
        .await
        .unwrap();
    assert!(
        matches!(changed.channel, Channel::Vertex { ref location } if location.as_str() == "us-central1")
    );
    assert!(noli_gateway::provider::VertexLocation::try_from("../../evil".to_owned()).is_err());
    assert!(
        matches!(auth.accounts.vault.get(&record.secret).await.unwrap(), Some(SecretMaterial::ServiceAccount(material)) if material.as_str() == json)
    );
    drop(auth);
    let reopened = service(dir.path(), &mock, Arc::new(Mutex::new(Vec::new())));
    assert_eq!(
        reopened.accounts.accounts.get(&record.id).unwrap().channel,
        changed.channel
    );
    for entry in std::fs::read_dir(dir.path().join("gateway")).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            assert!(
                !String::from_utf8_lossy(&std::fs::read(entry.path()).unwrap())
                    .contains("vertex-private-canary")
            );
        }
    }
}

// Deliberately synthetic discovery data: these tests qualify generation fences,
// not Claude/Codex SDK behavior or their advertised model catalogs.
struct FixtureDiscovery(ProviderFamily);
#[async_trait::async_trait]
impl ProviderAdapter for FixtureDiscovery {
    fn family(&self) -> ProviderFamily { self.0 }
    fn native_protocol(&self, _: &Channel, _: &str) -> noli_gateway::canonical::WireProtocol {
        match self.0 {
            ProviderFamily::Anthropic => noli_gateway::canonical::WireProtocol::AnthropicMessages,
            ProviderFamily::OpenAi => noli_gateway::canonical::WireProtocol::OpenAiResponses,
            _ => panic!("unexpected lifecycle fixture provider"),
        }
    }
    fn capabilities(&self, _: &AccountRecord, _: &str) -> Option<noli_gateway::provider::ModelCapabilities> { None }
    async fn discover(&self, _: &AccountCtx, _: &CancellationToken) -> std::result::Result<Vec<noli_gateway::provider::DiscoveredModel>, noli_gateway::provider::ProviderError> {
        Ok(vec![noli_gateway::provider::DiscoveredModel { id: "synthetic-model".into(), display_name: None, capabilities: None }])
    }
    async fn send(&self, _: noli_gateway::provider::AttemptCtx, _: noli_gateway::provider::UpstreamBody, _: CancellationToken) -> std::result::Result<noli_gateway::provider::UpstreamResponse, noli_gateway::provider::ProviderError> { panic!("lifecycle fixture must never infer") }
    fn classify(&self, _: u16, _: &axum::http::HeaderMap, _: &[u8]) -> noli_gateway::canonical::ErrorClass { panic!("lifecycle fixture must never classify inference") }
    fn observe_quota(&self, _: &axum::http::HeaderMap, _: i64) -> Option<noli_gateway::quota::QuotaObservation> { None }
    fn key_prefixes(&self) -> &'static [noli_gateway::provider::KeyPrefix] { &[] }
}
fn discovery_service(dir: &std::path::Path, mock: &MockNative, updates: Arc<Mutex<Vec<ui::GatewayItem>>>) -> Arc<AuthService> {
    let auth = service(dir, mock, updates);
    auth.register_adapter(Arc::new(FixtureDiscovery(ProviderFamily::Anthropic)));
    auth
}

#[tokio::test]
async fn native_login_publishes_discovered_models_before_done() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let updates = Arc::new(Mutex::new(Vec::new()));
    let auth = discovery_service(dir.path(), &mock, updates.clone());
    auth.login(ui::LoginProvider::Claude, None, ui::SyncChoice::Fleet).await.unwrap();
    finished(&auth).await;
    assert!(updates.lock().iter().any(|item| matches!(item, ui::GatewayItem::Login(ui::LoginView { phase: ui::LoginPhase::Done { models: 1, .. }, .. }))));
    assert_eq!(auth.list().await.unwrap()[0].models, 1);
    let store = GatewayStore::open(dir.path()).unwrap();
    let record = auth.accounts.accounts.list().pop().unwrap();
    assert_eq!(store.catalog_snapshot(&record.id).unwrap().unwrap().models[0].id, "synthetic-model");
    auth.cancel.cancel();
}

#[tokio::test]
async fn completed_native_rotation_preserves_login_discovery_lineage() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let auth = discovery_service(dir.path(), &mock, Arc::new(Mutex::new(Vec::new())));
    let cancel = CancellationToken::new();
    let tokens = mock.tokens(ProviderFamily::Anthropic);
    assert_eq!(tokens.scopes.contains("user:inference"), Some(true));
    let (record, saved_generation) = auth.accounts.save_login(
        ProviderFamily::Anthropic, Channel::Subscription, "Discovery fixture".into(),
        SecretSyncScope::Fleet, SecretMaterial::OAuth(tokens), None, &cancel,
    ).await.unwrap().unwrap();
    // An ordinary native renewal may finish before the login continuation.
    let initialized = auth.accounts.access.force_refresh(&record.id).await.unwrap();
    assert_ne!(initialized.generation, saved_generation);
    let unchanged = auth.accounts.access.access(&record.id).await.unwrap();
    assert_eq!(unchanged.generation, initialized.generation);
    let (view, discovery_error) = auth.finish_login(record.clone(), saved_generation, &cancel).await.unwrap();
    assert_eq!(discovery_error, None);
    let listed = vec![noli_gateway::provider::DiscoveredModel { id: "synthetic-model".into(), display_name: None, capabilities: None }];
    assert_eq!(view.models as usize, listed.len());
    assert_eq!(auth.accounts.access.generation(&record.id), initialized.generation);
    let material = auth.accounts.vault.get(&record.secret).await.unwrap().unwrap();
    let SecretMaterial::OAuth(tokens) = &material else { panic!("OAuth credential"); };
    assert_eq!(tokens.scopes.contains("user:inference"), Some(true));
    let store = GatewayStore::open(dir.path()).unwrap();
    assert_eq!(store.catalog_snapshot(&record.id).unwrap().unwrap().models.as_slice(), &listed[..]);
    let replacement_generation = {
        let _guard = auth.accounts.access.lock_account(&record.id).await;
        auth.accounts.vault.put(&record.secret, &material).await.unwrap();
        auth.accounts.access.replaced(&record.id);
        auth.accounts.settings.put_models(&record.id, vec![noli_gateway::provider::DiscoveredModel {
            id: "replacement-model".into(), display_name: None, capabilities: None,
        }]).unwrap();
        auth.accounts.access.generation(&record.id)
    };
    assert_ne!(replacement_generation, initialized.generation);
    assert!(matches!(auth.finish_login(record.clone(), saved_generation, &cancel).await, Err(OAuthError::Cancelled)));
    assert_eq!(auth.accounts.access.generation(&record.id), replacement_generation);
    assert_eq!(store.catalog_snapshot(&record.id).unwrap().unwrap().models[0].id, "replacement-model");
    auth.cancel.cancel();
}

#[tokio::test]
async fn replacement_before_login_access_cannot_publish_discovery_or_initialize_new_material() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let auth = discovery_service(dir.path(), &mock, Arc::new(Mutex::new(Vec::new())));
    let cancel = CancellationToken::new();
    let tokens = mock.tokens(ProviderFamily::Anthropic);
    assert_eq!(tokens.scopes.contains("user:inference"), Some(true));
    let material = SecretMaterial::OAuth(tokens);
    let (record, saved_generation) = auth.accounts.save_login(
        ProviderFamily::Anthropic, Channel::Subscription, "Discovery fixture".into(),
        SecretSyncScope::Fleet, material.clone(), None, &cancel,
    ).await.unwrap().unwrap();
    let replacement_generation = {
        let _guard = auth.accounts.access.lock_account(&record.id).await;
        // A synced replacement can retain token text but still owns a new
        // durable generation. The older login must not initialize it or adopt it.
        auth.accounts.vault.put(&record.secret, &material).await.unwrap();
        auth.accounts.access.replaced(&record.id);
        auth.accounts.settings.put_models(&record.id, vec![noli_gateway::provider::DiscoveredModel {
            id: "replacement-model".into(), display_name: None, capabilities: None,
        }]).unwrap();
        auth.accounts.access.generation(&record.id)
    };
    assert_ne!(saved_generation, replacement_generation);
    assert!(matches!(auth.finish_login(record.clone(), saved_generation, &cancel).await, Err(OAuthError::Cancelled)));
    assert_eq!(auth.accounts.access.generation(&record.id), replacement_generation);
    let SecretMaterial::OAuth(stored) = auth.accounts.vault.get(&record.secret).await.unwrap().unwrap() else { panic!("OAuth credential"); };
    let SecretMaterial::OAuth(expected) = material else { panic!("OAuth credential"); };
    assert_eq!(stored.access, expected.access);
    assert_eq!(stored.refresh, expected.refresh);
    assert_eq!(stored.scopes, expected.scopes);
    assert_eq!(stored.extra, expected.extra);
    assert!(!stored.extra.contains_key("device_id"), "stale completion cannot initialize the replacement");
    let store = GatewayStore::open(dir.path()).unwrap();
    assert_eq!(store.catalog_snapshot(&record.id).unwrap().unwrap().models[0].id, "replacement-model");
    auth.cancel.cancel();
}

#[tokio::test]
async fn parsed_claude_scope_admission_survives_real_save_and_vault_restart() {
    use noli_gateway::auth::{GrantedScopes, OAuthTokenSet};
    for scopes in [GrantedScopes::Unknown, GrantedScopes::Known(Default::default()),
        GrantedScopes::Known(["user:profile".into()].into_iter().collect()),
        GrantedScopes::Known(["user:inference".into()].into_iter().collect())] {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let file = Arc::new(FileStore::new(dir.path().join("secrets.json")));
        let vault = Arc::new(SecretStoreVault::new(file.clone()));
        let settings = Arc::new(stored_settings(dir.path(), store.clone(), "scope-test"));
        let auth = AuthService::new(store.clone(), vault.clone(), settings, MachineId::new("scope-test"),
            Arc::new(|_| {}), Arc::new(|_| {}), CancellationToken::new(), Default::default(), native_host(dir.path(), vault.clone())).unwrap();
        let tokens = OAuthTokenSet { access: "saved-synthetic".to_owned().into(), refresh: Some("rotated-synthetic".to_owned().into()),
            expires_ms: i64::MAX, scopes, id_token: None, extra: Default::default() };
        let expected_scopes = tokens.scopes.clone();
        let allowed = expected_scopes.contains("user:inference") != Some(false);
        let (record, _) = auth.accounts.save_login(ProviderFamily::Anthropic, Channel::Subscription,
            "Scope fixture".into(), SecretSyncScope::ThisMachine, SecretMaterial::OAuth(tokens), None,
            &CancellationToken::new()).await.unwrap().unwrap();
        let expected_state = if allowed { AccountState::Ready } else {
            AccountState::Error { code: "oauth_inference_scope_missing".into() }
        };
        assert_eq!(record.state, expected_state);
        assert_eq!(store.get(&record.id).unwrap().state, expected_state);
        let reopened = SecretStoreVault::new(file);
        let stored = reopened.get(&record.secret).await.unwrap().unwrap();
        assert!(matches!(stored, SecretMaterial::OAuth(tokens) if tokens.scopes == expected_scopes
            && tokens.refresh.as_deref().map(String::as_str) == Some("rotated-synthetic")));
        let access = auth.accounts.access.access(&record.id).await;
        if allowed { assert_eq!(access.unwrap().scopes, expected_scopes); }
        else { assert!(matches!(access, Err(noli_gateway::auth::AuthError::NeedsSignIn(_)))); }
    }
}

/// `accounts.list` exposes Claude's header-derived state exactly as a 429
/// carrying native unified headers reported it: `rate_limit` (status, reset,
/// binding claim) and the `5-hour` quota window (100 % used, reset in ms).
#[tokio::test]
async fn claude_429_unified_headers_appear_in_the_account_view() {
    use axum::http;
    use noli_gateway::auth::{GrantedScopes, OAuthTokenSet};
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(SecretStoreVault::new(Arc::new(FileStore::new(dir.path().join("secrets.json")))));
    let settings = Arc::new(stored_settings(dir.path(), store.clone(), "rate-limit-view"));
    let auth = AuthService::new(store.clone(), vault.clone(), settings, MachineId::new("rate-limit-view"),
        Arc::new(|_| {}), Arc::new(|_| {}), CancellationToken::new(), Default::default(), native_host(dir.path(), vault.clone())).unwrap();
    let tokens = OAuthTokenSet { access: "rate-limit-access".to_owned().into(), refresh: None, expires_ms: i64::MAX, id_token: None,
        scopes: GrantedScopes::Known(["user:inference".into()].into_iter().collect()),
        extra: std::collections::BTreeMap::from([("device_id".into(), "d".repeat(64))]) };
    let (record, _) = auth.accounts.save_login(ProviderFamily::Anthropic, Channel::Subscription, "Claude Max".into(),
        SecretSyncScope::ThisMachine, SecretMaterial::OAuth(tokens), None, &CancellationToken::new()).await.unwrap().unwrap();
    let now = crate::reactor::now_ms();
    let reset = now / 1000 + 3_600;
    let mut headers = http::HeaderMap::new();
    for (name, value) in [("status", "rejected".to_owned()), ("reset", reset.to_string()), ("representative-claim", "five_hour".into()),
        ("5h-status", "rejected".into()), ("5h-reset", reset.to_string()), ("5h-utilization", "1.0".into())] {
        headers.insert(http::HeaderName::try_from(format!("anthropic-ratelimit-unified-{name}")).unwrap(), value.parse().unwrap());
    }
    let observed = noli_gateway::provider::anthropic::quota::observe(&headers, now).unwrap();
    noli_gateway::quota::QuotaReader::new(store.clone()).observe(&record.id, observed).unwrap();
    let view = auth.list().await.unwrap().into_iter().find(|view| view.id == record.id.as_str()).unwrap();
    let rate_limit = view.rate_limit.expect("rate_limit");
    assert_eq!(rate_limit.status.as_deref(), Some("rejected"));
    assert_eq!(rate_limit.resets_ms, Some(reset * 1000));
    assert_eq!(rate_limit.representative_claim.as_deref(), Some("five_hour"));
    assert!(!rate_limit.stale);
    let five_hour = view.quota.iter().find(|window| window.label == "5-hour").expect("5-hour window");
    assert_eq!(five_hour.used_percent, Some(100.0));
    assert_eq!(five_hour.resets_ms, Some(reset * 1000));
    assert!(!five_hour.stale);
}

#[tokio::test]
async fn missing_native_runtime_fails_visibly_without_disabling_metered_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let vault = Arc::new(SecretStoreVault::new(Arc::new(FileStore::new(dir.path().join("secrets.json")))));
    let settings = Arc::new(stored_settings(dir.path(), store.clone(), "unsupported-runtime"));
    let auth = Arc::new(AuthService::new(store, vault.clone(), settings, MachineId::new("unsupported-runtime"),
        Arc::new(|_| {}), Arc::new(|_| {}), CancellationToken::new(), Default::default(), native_host(dir.path(), vault)).unwrap());
    let error = auth.client.login(ProviderFamily::Anthropic, &AccountId::generate(), NativeLoginContext::default(), Arc::new(|_| {}), &CancellationToken::new()).await.unwrap_err();
    assert_eq!(error, OAuthError::Unsupported);
    let record = auth.accounts.save(ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None }, "Metered".into(), SecretSyncScope::ThisMachine,
        SecretMaterial::ApiKey("synthetic-key".to_owned().into()), None).await.unwrap();
    assert!(auth.accounts.access.access(&record.id).await.is_ok());
    auth.cancel.cancel();
}

#[tokio::test]
async fn corrupt_credential_warmup_does_not_disable_healthy_accounts_or_signin() {
    use crate::secrets::SecretStore;
    use noli_gateway::auth::{AuthError, AuthHeader, VaultError};
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let file = Arc::new(FileStore::new(dir.path().join("secrets.json")));
    let vault = Arc::new(SecretStoreVault::new(file.clone()));
    let mut records = Vec::new();
    for label in ["healthy", "corrupt", "disabled-corrupt"] {
        let id = AccountId::generate();
        let record = AccountRecord { secret: SecretRef::for_account(&id), id,
            family: ProviderFamily::OpenAi, channel: Channel::ApiKey { workspace_id: None }, label: label.into(), plan: None,
            state: if label == "disabled-corrupt" { AccountState::Disabled } else { AccountState::Ready }, origin: MachineId::new("warmup-test"),
            sync: SecretSyncScope::ThisMachine, created_ms: 0, updated_ms: 0 };
        vault.put(&record.secret, &SecretMaterial::ApiKey("synthetic-api-key".to_owned().into())).await.unwrap();
        store.upsert(record.clone()).unwrap();
        records.push(record);
    }
    assert!(vault.cached_generation(&records[1].secret).is_some());
    for record in &records[1..] { file.set(record.secret.as_str(), "corrupt-synthetic-record").unwrap(); }
    let settings = Arc::new(stored_settings(dir.path(), store.clone(), "warmup-test"));
    let auth = AuthService::new(store, vault.clone(), settings, MachineId::new("warmup-test"),
        Arc::new(|_| {}), Arc::new(|_| {}), CancellationToken::new(), Default::default(), native_host(dir.path(), vault.clone())).unwrap();
    assert!(vault.cached_generation(&records[0].secret).is_some());
    assert!(vault.cached_generation(&records[1].secret).is_none());
    assert!(vault.cached_generation(&records[2].secret).is_none());
    assert!(matches!(auth.accounts.access.access(&records[0].id).await.unwrap().header,
        AuthHeader::Bearer(value) if value.as_str() == "synthetic-api-key"));
    assert!(matches!(auth.accounts.access.access(&records[1].id).await,
        Err(AuthError::Vault(VaultError::Corrupt(_)))));
    let added = auth.accounts.save(ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None }, "New sign-in".into(),
        SecretSyncScope::ThisMachine, SecretMaterial::ApiKey("new-synthetic-key".to_owned().into()), None).await.unwrap();
    assert_eq!(added.state, AccountState::Ready);
    assert!(auth.accounts.access.access(&added.id).await.is_ok());
}


#[tokio::test]
async fn native_login_failure_categories_never_save_or_echo_credentials() {
    use noli_gateway::auth::native::OAuthError;
    for (error, expected) in [(OAuthError::Declined, ui::LoginFailure::Declined),
        (OAuthError::Offline, ui::LoginFailure::Offline), (OAuthError::Rejected, ui::LoginFailure::ProviderError),
        (OAuthError::Unsupported, ui::LoginFailure::NotAvailable)] {
        let mock = MockNative::start().await;
        mock.fail_login(error);
        let dir = tempfile::tempdir().unwrap();
        let updates = Arc::new(Mutex::new(Vec::new()));
        let auth = service(dir.path(), &mock, updates.clone());
        let accepted = auth.login(ui::LoginProvider::Claude, None, ui::SyncChoice::ThisMachine).await.unwrap();
        assert!(matches!(accepted.phase, ui::LoginPhase::Starting));
        finished(&auth).await;
        let events = updates.lock();
        assert!(events.iter().any(|item| matches!(item, ui::GatewayItem::Login(ui::LoginView { phase: ui::LoginPhase::Failed { reason, .. }, .. }) if *reason == expected)));
        assert!(!events.iter().any(|item| matches!(item, ui::GatewayItem::Login(ui::LoginView { phase: ui::LoginPhase::Done { .. }, .. }))));
        let serialized = serde_json::to_string(&*events).unwrap();
        assert!(!serialized.contains("synthetic-access") && !serialized.contains("synthetic-refresh"));
        drop(events);
        assert!(auth.list().await.unwrap().is_empty());
        assert!(auth.accounts.accounts.list().is_empty());
        auth.cancel.cancel();
    }
}

struct UnavailableDiscovery;
#[async_trait::async_trait]
impl ProviderAdapter for UnavailableDiscovery {
    fn family(&self) -> ProviderFamily { ProviderFamily::Anthropic }
    fn native_protocol(&self, _: &Channel, _: &str) -> noli_gateway::canonical::WireProtocol {
        noli_gateway::canonical::WireProtocol::AnthropicMessages
    }
    fn capabilities(&self, _: &AccountRecord, _: &str) -> Option<noli_gateway::provider::ModelCapabilities> { None }
    async fn discover(&self, _: &AccountCtx, _: &CancellationToken) -> std::result::Result<Vec<noli_gateway::provider::DiscoveredModel>, noli_gateway::provider::ProviderError> {
        Err(noli_gateway::provider::ProviderError::Timeout { phase: noli_gateway::canonical::TimeoutPhase::Total })
    }
    async fn send(&self, _: noli_gateway::provider::AttemptCtx, _: noli_gateway::provider::UpstreamBody, _: CancellationToken) -> std::result::Result<noli_gateway::provider::UpstreamResponse, noli_gateway::provider::ProviderError> { panic!("discovery fixture must never infer") }
    fn classify(&self, _: u16, _: &axum::http::HeaderMap, _: &[u8]) -> noli_gateway::canonical::ErrorClass { panic!("discovery fixture must never infer") }
    fn observe_quota(&self, _: &axum::http::HeaderMap, _: i64) -> Option<noli_gateway::quota::QuotaObservation> { None }
    fn key_prefixes(&self) -> &'static [noli_gateway::provider::KeyPrefix] { &[] }
}

#[tokio::test]
async fn adversarial_saved_native_login_reports_connected_when_discovery_times_out() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let updates = Arc::new(Mutex::new(Vec::new()));
    let auth = service(dir.path(), &mock, updates.clone());
    auth.register_adapter(Arc::new(UnavailableDiscovery));
    let login = auth.login(ui::LoginProvider::Claude, None, ui::SyncChoice::ThisMachine).await.unwrap();
    finished(&auth).await;
    let accounts = auth.list().await.unwrap();
    assert_eq!(accounts.len(), 1, "the native sign-in is already durable");
    assert!(updates.lock().iter().any(|item| matches!(item,
        ui::GatewayItem::Login(ui::LoginView { login_id, phase: ui::LoginPhase::Done { account, models: 0, .. }, .. })
        if login_id == &login.login_id && account.id == accounts[0].id)),
        "a saved account must not show failed sign-in and invite a duplicate login");
    assert!(!updates.lock().iter().any(|item| matches!(item,
        ui::GatewayItem::Login(ui::LoginView { login_id, phase: ui::LoginPhase::Failed { .. }, .. }) if login_id == &login.login_id)));
    assert!(auth.accounts.access.access(&AccountId::new(&accounts[0].id)).await.is_ok());
    assert_eq!(mock.stats().login_calls, 1);
    auth.cancel.cancel();
}

#[tokio::test]
async fn round2_login_admission_rejects_overflow_before_acceptance() {
    let mock = MockNative::start().await;
    mock.block_login();
    let dir = tempfile::tempdir().unwrap();
    let auth = service(dir.path(), &mock, Arc::new(Mutex::new(Vec::new())));
    let capacity = noli_gateway::provider::native_cli::MAX_NATIVE_LOGINS;
    let mut pending = Vec::new();
    for _ in 0..capacity {
        let accepted = auth.login(ui::LoginProvider::Claude, None, ui::SyncChoice::ThisMachine).await.unwrap();
        pending.push(accepted.login_id);
    }
    let overflow = auth.login(ui::LoginProvider::Codex, None, ui::SyncChoice::ThisMachine).await;
    for id in pending { auth.cancel_login(&id); }
    auth.cancel.cancel();
    finished(&auth).await;
    assert!(matches!(overflow, Err(Failure::Other { code: "gateway.login_busy", .. })), "overflow must be rejected before acceptance, not fail later inside native login");
}

#[tokio::test]
async fn round2_saved_login_survives_catalog_persistence_failure() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let updates = Arc::new(Mutex::new(Vec::new()));
    let auth = discovery_service(dir.path(), &mock, updates.clone());
    let database = dir.path().join("gateway/gateway.db");
    tokio::task::spawn_blocking(move || {
        let db = rusqlite::Connection::open(database).unwrap();
        db.execute_batch("CREATE TRIGGER reject_catalog BEFORE INSERT ON catalog_snapshots BEGIN SELECT RAISE(FAIL, 'synthetic catalog persistence failure'); END;").unwrap();
    }).await.unwrap();
    let login = auth.login(ui::LoginProvider::Claude, None, ui::SyncChoice::ThisMachine).await.unwrap();
    finished(&auth).await;
    let record = auth.accounts.accounts.list().pop().unwrap();
    assert!(auth.accounts.vault.get(&record.secret).await.unwrap().is_some(), "successful native login remains durable");
    assert!(updates.lock().iter().any(|item| matches!(item,
        ui::GatewayItem::Login(ui::LoginView { login_id, phase: ui::LoginPhase::Done { account, warning: Some(_), .. }, .. })
        if login_id == &login.login_id && account.id == record.id.as_str())), "catalog persistence cannot turn saved sign-in into failed sign-in");
    auth.cancel.cancel();
}

#[tokio::test]
async fn round2_saved_login_survives_transient_access_completion_failure() {
    let mock = MockNative::start().await;
    mock.fail_refresh(OAuthError::Provider);
    let dir = tempfile::tempdir().unwrap();
    let auth = discovery_service(dir.path(), &mock, Arc::new(Mutex::new(Vec::new())));
    let mut tokens = mock.tokens(ProviderFamily::Anthropic);
    tokens.expires_ms = 0;
    let cancel = CancellationToken::new();
    let (record, generation) = auth.accounts.save_login(ProviderFamily::Anthropic, Channel::Subscription,
        "Saved native account".into(), SecretSyncScope::ThisMachine, SecretMaterial::OAuth(tokens), None, &cancel).await.unwrap().unwrap();
    let result = auth.finish_login(record.clone(), generation, &cancel).await;
    assert!(matches!(result, Ok((view, Some(_))) if view.id == record.id.as_str()), "transient completion cannot erase durable sign-in success");
    assert!(auth.accounts.vault.get(&record.secret).await.unwrap().is_some());
    auth.cancel.cancel();
}
