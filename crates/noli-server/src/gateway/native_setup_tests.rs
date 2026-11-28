#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use super::tests::{finished, service, support::auth_client::MockNative};
use noli_gateway::auth::{OAuthTokenSet, RefreshGate};
use noli_gateway::canonical::{ErrorClass, WireProtocol};
use noli_gateway::provider::{DiscoveredModel, ProviderError};
use tokio::sync::{Notify, Semaphore};

struct SetupDiscovery {
    family: ProviderFamily,
    error: Option<ProviderError>,
    gate: Option<Arc<DiscoveryGate>>,
}
struct DiscoveryGate {
    entered: Notify,
    release: Semaphore,
}
impl Default for DiscoveryGate {
    fn default() -> Self {
        Self { entered: Notify::new(), release: Semaphore::new(0) }
    }
}
#[async_trait::async_trait]
impl ProviderAdapter for SetupDiscovery {
    fn family(&self) -> ProviderFamily { self.family }
    fn native_protocol(&self, _: &Channel, _: &str) -> WireProtocol {
        match self.family {
            ProviderFamily::Anthropic => WireProtocol::AnthropicMessages,
            ProviderFamily::OpenAi => WireProtocol::OpenAiResponses,
            _ => panic!("unexpected setup fixture provider"),
        }
    }
    fn capabilities(&self, _: &AccountRecord, _: &str) -> Option<noli_gateway::provider::ModelCapabilities> { None }
    async fn discover(&self, _: &AccountCtx, _: &CancellationToken) -> std::result::Result<Vec<DiscoveredModel>, ProviderError> {
        if let Some(gate) = &self.gate {
            gate.entered.notify_one();
            // Deliberately ignores cancellation: the service owns publication fences.
            gate.release.acquire().await.unwrap().forget();
        }
        match &self.error {
            Some(error) => Err(error.clone()),
            None => Ok(models("setup-model")),
        }
    }
    async fn send(&self, _: noli_gateway::provider::AttemptCtx, _: noli_gateway::provider::UpstreamBody, _: CancellationToken) -> std::result::Result<noli_gateway::provider::UpstreamResponse, ProviderError> { panic!("setup fixture must never infer") }
    fn classify(&self, _: u16, _: &axum::http::HeaderMap, _: &[u8]) -> ErrorClass { panic!("setup fixture must never classify inference") }
    fn observe_quota(&self, _: &axum::http::HeaderMap, _: i64) -> Option<noli_gateway::quota::QuotaObservation> { None }
    fn key_prefixes(&self) -> &'static [noli_gateway::provider::KeyPrefix] { &[] }
}
fn models(id: &str) -> Vec<DiscoveredModel> {
    vec![DiscoveredModel { id: id.into(), display_name: None, capabilities: None }]
}
fn terminal(updates: &Mutex<Vec<ui::GatewayItem>>, id: &str) -> ui::LoginPhase {
    updates.lock().iter().rev().find_map(|item| match item {
        ui::GatewayItem::Login(login) if login.login_id == id => Some(login.phase.clone()),
        _ => None,
    }).unwrap()
}
fn assert_no_done(updates: &Mutex<Vec<ui::GatewayItem>>) {
    assert!(!updates.lock().iter().any(|item| matches!(item,
        ui::GatewayItem::Login(ui::LoginView { phase: ui::LoginPhase::Done { .. }, .. }))));
}
async fn saved_tokens(auth: &AuthService, record: &AccountRecord) -> OAuthTokenSet {
    match auth.accounts.vault.get(&record.secret).await.unwrap().unwrap() {
        SecretMaterial::OAuth(tokens) => tokens,
        _ => panic!("expected saved native credentials"),
    }
}

#[tokio::test]
async fn unsupported_native_discovery_keeps_saved_sign_in_and_warns_without_exposing_secrets() {
    for (provider, family) in [(ui::LoginProvider::Claude, ProviderFamily::Anthropic),
        (ui::LoginProvider::Codex, ProviderFamily::OpenAi)] {
        let mock = MockNative::start().await;
        let dir = tempfile::tempdir().unwrap();
        let updates = Arc::new(Mutex::new(Vec::new()));
        let auth = service(dir.path(), &mock, updates.clone());
        auth.register_adapter(Arc::new(SetupDiscovery {
            family, error: Some(ProviderError::Unsupported("private-upstream-output-with-synthetic-token".into())), gate: None,
        }));
        let login = auth.login(provider, None, ui::SyncChoice::Fleet).await.unwrap();
        finished(&auth).await;
        match terminal(&updates, &login.login_id) {
            ui::LoginPhase::Done { account, warning: Some(warning), .. } => {
                assert_eq!(auth.list().await.unwrap()[0].id, account.id);
                assert!(!warning.contains("synthetic-token"));
            }
            phase => panic!("expected saved sign-in with visible capability warning, got {phase:?}"),
        }
        let records = auth.accounts.accounts.list();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].sync, SecretSyncScope::Fleet);
        assert_eq!(records[0].state, AccountState::Ready, "successful authentication remains recoverable after discovery fails");
        assert!(!saved_tokens(&auth, &records[0]).await.access.is_empty());
        assert_eq!(auth.list().await.unwrap()[0].models, 0);
        assert_eq!(mock.stats().login_calls, 1);
        auth.cancel.cancel();
    }
}

struct NoAccess;
#[async_trait::async_trait]
impl RefreshGate for NoAccess {
    fn may_access(&self, _: &AccountId) -> bool { false }
    fn may_refresh(&self, _: &AccountId) -> bool { false }
    fn published(&self, _: &AccountId, _: &OAuthTokenSet) { panic!("access denial must not rotate credentials") }
}
#[tokio::test]
async fn native_setup_access_failure_keeps_saved_login_with_warning() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let updates = Arc::new(Mutex::new(Vec::new()));
    let auth = service(dir.path(), &mock, updates.clone());
    auth.accounts.access.set_gate(Arc::new(NoAccess));
    auth.register_adapter(Arc::new(SetupDiscovery { family: ProviderFamily::OpenAi, error: None, gate: None }));
    let login = auth.login(ui::LoginProvider::Codex, None, ui::SyncChoice::ThisMachine).await.unwrap();
    finished(&auth).await;
    let records = auth.accounts.accounts.list();
    assert_eq!(records.len(), 1);
    match terminal(&updates, &login.login_id) {
        ui::LoginPhase::Done { account, models: 0, warning: Some(_) } => {
            assert_eq!(account.id, records[0].id.to_string());
            assert_eq!(account.models, 0);
        }
        phase => panic!("expected durably saved login with discovery warning, got {phase:?}"),
    }
    assert!(!saved_tokens(&auth, &records[0]).await.access.is_empty());
    assert_eq!(mock.stats().refresh_calls, 0);
    assert_eq!(auth.list().await.unwrap()[0].models, 0);
    auth.cancel.cancel();
}

#[tokio::test]
async fn successful_native_setup_still_publishes_models_and_done() {
    let mock = MockNative::start().await;
    let dir = tempfile::tempdir().unwrap();
    let updates = Arc::new(Mutex::new(Vec::new()));
    let auth = service(dir.path(), &mock, updates.clone());
    auth.register_adapter(Arc::new(SetupDiscovery { family: ProviderFamily::OpenAi, error: None, gate: None }));
    let login = auth.login(ui::LoginProvider::Codex, None, ui::SyncChoice::ThisMachine).await.unwrap();
    finished(&auth).await;
    match terminal(&updates, &login.login_id) {
        ui::LoginPhase::Done { models, account, warning: None } => {
            assert_eq!(models, 1);
            assert_eq!(account.models, 1);
            assert_eq!(auth.list().await.unwrap()[0].id, account.id);
        }
        phase => panic!("expected successful setup, got {phase:?}"),
    }
    auth.cancel.cancel();
}

#[tokio::test]
async fn cancelled_or_replaced_native_setup_cannot_publish_stale_models() {
    for replace in [false, true] {
        let mock = MockNative::start().await;
        let dir = tempfile::tempdir().unwrap();
        let updates = Arc::new(Mutex::new(Vec::new()));
        let auth = service(dir.path(), &mock, updates.clone());
        let gate = Arc::new(DiscoveryGate::default());
        auth.register_adapter(Arc::new(SetupDiscovery { family: ProviderFamily::OpenAi, error: None, gate: Some(gate.clone()) }));
        let login = auth.login(ui::LoginProvider::Codex, None, ui::SyncChoice::ThisMachine).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), gate.entered.notified()).await.unwrap();
        let record = auth.accounts.accounts.list().pop().unwrap();
        let original_generation = auth.accounts.access.generation(&record.id);
        if replace {
            let replacement = mock.tokens(ProviderFamily::OpenAi);
            // Reconnect must complete while old discovery is blocked: no lock
            // may span the slow native operation.
            tokio::time::timeout(Duration::from_secs(5), auth.accounts.save(
                record.family, record.channel.clone(), "Replacement account".into(), record.sync,
                SecretMaterial::OAuth(replacement.clone()), Some(record.id.clone()),
            )).await.unwrap().unwrap();
            let accounts = auth.accounts.clone();
            let id = record.id.clone();
            tokio::task::spawn_blocking(move || accounts.settings.put_models(&id, models("replacement-model"))).await.unwrap().unwrap();
            assert_ne!(auth.accounts.access.generation(&record.id), original_generation);
            gate.release.add_permits(1);
            finished(&auth).await;
            let current = auth.accounts.accounts.get(&record.id).unwrap();
            assert_eq!(current.label, "Replacement account");
            let stored = saved_tokens(&auth, &current).await;
            assert_eq!(stored.access, replacement.access);
            assert_eq!(stored.refresh, replacement.refresh);
            let store = noli_gateway::ledger::store::GatewayStore::open(dir.path()).unwrap();
            assert_eq!(store.catalog_snapshot(&record.id).unwrap().unwrap().models, models("replacement-model"));
        } else {
            auth.cancel_login(&login.login_id);
            finished(&auth).await;
            gate.release.add_permits(1);
            assert_eq!(auth.list().await.unwrap()[0].models, 0);
            assert_eq!(auth.accounts.access.generation(&record.id), original_generation);
            assert!(!saved_tokens(&auth, &record).await.access.is_empty());
        }
        assert!(matches!(terminal(&updates, &login.login_id), ui::LoginPhase::Failed { reason: ui::LoginFailure::Cancelled, .. }));
        assert_no_done(&updates);
        auth.cancel.cancel();
    }
}

#[test]
fn native_setup_classification_does_not_expose_raw_error_details() {
    for (error, expected) in [
        (ProviderError::Unsupported("synthetic-secret".into()), OAuthError::Unsupported),
        (ProviderError::Transport("synthetic-secret".into()), OAuthError::Offline),
        (ProviderError::Decode("synthetic-secret".into()), OAuthError::Provider),
        (ProviderError::Auth(noli_gateway::auth::AuthError::Refresh("synthetic-secret".into())), OAuthError::Provider),
        (ProviderError::Auth(noli_gateway::auth::AuthError::TokenEndpoint(noli_gateway::auth::TokenEndpointError {
            status: None, category: noli_gateway::auth::TokenErrorCategory::Unsupported, retry_after: None,
        })), OAuthError::Unsupported),
    ] {
        assert_eq!(setup_discovery_error(error), expected);
        match failed_phase(expected) {
            ui::LoginPhase::Failed { message, .. } => assert!(!message.contains("synthetic-secret")),
            _ => panic!("setup errors must remain failed login outcomes"),
        }
    }
}
