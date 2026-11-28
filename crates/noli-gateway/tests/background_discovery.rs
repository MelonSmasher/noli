#![allow(clippy::unwrap_used, clippy::expect_used)]
#[allow(dead_code)]
mod support;

use async_trait::async_trait;
use http::{Method, StatusCode};
use noli_gateway::{
    accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope},
    auth::{AccessGrant, AccessProvider, AuthError, AuthHeader, SecretRef},
    catalog::{CatalogStore, DiscoveryWorker},
    ids::{AccountId, MachineId},
    ledger::store::GatewayStore,
    provider::{Channel, ProviderFamily, openai_compat::OpenAiCompatibleAdapter},
    replica::DesiredValue,
};
use serde_json::json;
use std::sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}};
use support::mock_upstream::{MockUpstream, Reply};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Access {
    calls: AtomicUsize,
    hold: AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
#[async_trait]
impl AccessProvider for Access {
    async fn access(&self, _: &AccountId) -> Result<AccessGrant, AuthError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        if self.hold.load(Ordering::SeqCst) { self.release.notified().await; }
        Ok(AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::None, expires_ms: None })
    }
    fn invalidate(&self, _: &AccountId) {}
}
fn account(store: &GatewayStore, id: &str, base: &str) -> AccountRecord {
    let id = AccountId::new(id);
    let row = AccountRecord {
        secret: SecretRef::for_account(&id), id,
        family: ProviderFamily::OpenAiCompatible,
        channel: Channel::Custom { base_url: url::Url::parse(base).unwrap() },
        label: "Discovery fixture".into(), plan: None, state: AccountState::Ready,
        origin: MachineId::new("worker"), sync: SecretSyncScope::ThisMachine,
        created_ms: 0, updated_ms: 0,
    };
    store.upsert(row.clone()).unwrap();
    row
}
fn worker(store: Arc<GatewayStore>, access: Arc<dyn AccessProvider>) -> Arc<DiscoveryWorker> {
    let catalog = Arc::new(CatalogStore::new(store));
    catalog.register(Arc::new(OpenAiCompatibleAdapter::new().unwrap())).unwrap();
    Arc::new(DiscoveryWorker::new(catalog, access))
}
/// Refuses credentials until admitted, like a fleet recipient before credential
/// sync admission, and publishes a credential revision as the real provider does.
struct Gated {
    admitted: AtomicBool,
    calls: AtomicUsize,
    credentials: tokio::sync::watch::Sender<u64>,
}
#[async_trait]
impl AccessProvider for Gated {
    async fn access(&self, id: &AccountId) -> Result<AccessGrant, AuthError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if !self.admitted.load(Ordering::SeqCst) {
            return Err(AuthError::MissingCredential(id.clone()));
        }
        Ok(AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::None, expires_ms: None })
    }
    fn invalidate(&self, _: &AccountId) {}
    fn subscribe_credentials(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        Some(self.credentials.subscribe())
    }
}
fn discovered(store: &GatewayStore, id: &AccountId) -> bool {
    store.catalog_snapshot(id).unwrap().is_some_and(|snapshot| snapshot.ok && !snapshot.models.is_empty())
}
async fn eventually(mut done: impl FnMut() -> bool) {
    tokio::time::timeout(support::WAIT, async {
        while !done() { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
    }).await.expect("the worker reached the expected state without a ten-minute tick");
}
fn paths(upstream: &MockUpstream) -> Vec<String> {
    upstream.requests().into_iter().map(|request| request.path).collect()
}

#[tokio::test]
async fn fleet_and_machine_disabled_discovery_loopback_smoke_reenables_cached_models() {
    let upstream = MockUpstream::start().await;
    upstream.repeat(Method::GET, "/models", Reply::json(StatusCode::OK, &json!({"data":[{"id":"fixture-model"}]})));
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let row = account(&store, "a", &format!("{}/", upstream.base_url()));
    let access = Arc::new(Access::default());
    let worker = worker(store.clone(), access.clone());
    worker.refresh_at(100, &CancellationToken::new()).await.unwrap();
    let cached = store.catalog_snapshot(&row.id).unwrap().unwrap();
    assert_eq!(cached.models[0].id, "fixture-model");
    support::account_settings::edit(&store, "fleet", &row.id, DesiredValue::Set(json!(false)));
    worker.refresh_at(200, &CancellationToken::new()).await.unwrap();
    assert_eq!(upstream.requests().len(), 1);
    assert_eq!(access.calls.load(Ordering::SeqCst), 1);
    assert_eq!(store.catalog_snapshot(&row.id).unwrap(), Some(cached.clone()));
    assert!(store.get(&row.id).is_some(), "management retains the account");
    support::account_settings::edit(&store, "machine:worker", &row.id, DesiredValue::Set(json!(true)));
    worker.refresh_at(300, &CancellationToken::new()).await.unwrap();
    assert_eq!(upstream.requests().len(), 2, "machine enable overrides fleet disable");
    support::account_settings::edit(&store, "machine:worker", &row.id, DesiredValue::Inherit);
    worker.refresh_at(400, &CancellationToken::new()).await.unwrap();
    assert_eq!(upstream.requests().len(), 2);
    support::account_settings::edit(&store, "fleet", &row.id, DesiredValue::Set(json!(true)));
    support::account_settings::edit(&store, "machine:worker", &row.id, DesiredValue::Set(json!(false)));
    worker.refresh_at(500, &CancellationToken::new()).await.unwrap();
    assert_eq!(upstream.requests().len(), 2, "machine disable overrides fleet enable");
    support::account_settings::edit(&store, "machine:worker", &row.id, DesiredValue::Inherit);
    worker.refresh_at(600, &CancellationToken::new()).await.unwrap();
    assert_eq!(upstream.requests().len(), 3);
    assert_eq!(access.calls.load(Ordering::SeqCst), 3);
    assert_eq!(store.catalog_snapshot(&row.id).unwrap().unwrap().last_good_ms, Some(600));
    let mut disabled = row.clone(); disabled.state = AccountState::Disabled;
    store.upsert(disabled).unwrap();
    worker.refresh_at(700, &CancellationToken::new()).await.unwrap();
    assert_eq!(upstream.requests().len(), 3, "Ready state is required independently of policy");
}

#[tokio::test]
async fn disable_during_earlier_discovery_skips_later_account_and_cancels_stale_observation() {
    let upstream = MockUpstream::start().await;
    upstream.push(Method::GET, "/first/models", Reply::json(StatusCode::OK, &json!({"data":[{"id":"late-model"}]}))
        .delay(std::time::Duration::from_secs(2)));
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let first = account(&store, "a", &format!("{}/first/", upstream.base_url()));
    let second = account(&store, "b", &format!("{}/second/", upstream.base_url()));
    store.save_catalog_snapshot(&first.id, 10, Some(Vec::new())).unwrap();
    let before = store.catalog_snapshot(&first.id).unwrap();
    let access = Arc::new(Access::default());
    let worker = worker(store.clone(), access.clone());
    let owner = worker.clone();
    let running = tokio::spawn(async move { owner.refresh_at(100, &CancellationToken::new()).await });
    upstream.wait_requests(1).await;
    support::account_settings::edit(&store, "fleet", &first.id, DesiredValue::Set(json!(false)));
    support::account_settings::edit(&store, "fleet", &second.id, DesiredValue::Set(json!(false)));
    tokio::time::timeout(std::time::Duration::from_secs(1), running).await.unwrap().unwrap().unwrap();
    assert_eq!(upstream.requests().len(), 1, "later account cannot use policy captured before the first request");
    assert_eq!(access.calls.load(Ordering::SeqCst), 1, "no later credential access either");
    assert_eq!(store.catalog_snapshot(&first.id).unwrap(), before);
    assert!(store.catalog_snapshot(&second.id).unwrap().is_none());
    support::account_settings::edit(&store, "fleet", &first.id, DesiredValue::Set(json!(true)));
    support::account_settings::edit(&store, "fleet", &second.id, DesiredValue::Set(json!(true)));
    upstream.repeat(Method::GET, "/first/models", Reply::json(StatusCode::OK, &json!({"data":[{"id":"first-model"}]})));
    upstream.repeat(Method::GET, "/second/models", Reply::json(StatusCode::OK, &json!({"data":[{"id":"second-model"}]})));
    worker.refresh_at(200, &CancellationToken::new()).await.unwrap();
    assert_eq!(upstream.requests().len(), 3);
    assert_eq!(store.catalog_snapshot(&first.id).unwrap().unwrap().models[0].id, "first-model");
    assert_eq!(store.catalog_snapshot(&second.id).unwrap().unwrap().models[0].id, "second-model");
}

#[tokio::test]
async fn disable_during_credential_wait_prevents_discovery_http_and_preserves_snapshot() {
    let upstream = MockUpstream::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let row = account(&store, "a", &format!("{}/", upstream.base_url()));
    store.save_catalog_snapshot(&row.id, 10, Some(Vec::new())).unwrap();
    let before = store.catalog_snapshot(&row.id).unwrap();
    let access = Arc::new(Access::default());
    access.hold.store(true, Ordering::SeqCst);
    let owner = worker(store.clone(), access.clone());
    let running = tokio::spawn(async move { owner.refresh_at(100, &CancellationToken::new()).await });
    tokio::time::timeout(support::WAIT, access.entered.notified()).await.unwrap();
    support::account_settings::edit(&store, "fleet", &row.id, DesiredValue::Set(json!(false)));
    access.release.notify_one();
    tokio::time::timeout(support::WAIT, running).await.unwrap().unwrap().unwrap();
    assert!(upstream.requests().is_empty());
    assert_eq!(store.catalog_snapshot(&row.id).unwrap(), before);
}

// Review regression: while discovery is blocked upstream, an unrelated policy
// edit costs one rule recheck, not one per 250 ms fence tick; disabling the
// account still cancels the in-flight discovery.
#[tokio::test]
async fn blocked_discovery_rechecks_once_per_change_and_cancels_on_disable() {
    let upstream = MockUpstream::start().await;
    upstream.push(Method::GET, "/a/models", Reply::json(StatusCode::OK, &json!({"data":[{"id":"late"}]}))
        .delay(std::time::Duration::from_secs(5)));
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let row = account(&store, "a", &format!("{}/a/", upstream.base_url()));
    let other = account(&store, "other", &format!("{}/other/", upstream.base_url()));
    let worker = worker(store.clone(), Arc::new(Access::default()));
    let owner = worker.clone();
    let running = tokio::spawn(async move { owner.refresh_at(100, &CancellationToken::new()).await });
    upstream.wait_requests(1).await;
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert_eq!(worker.rule_rechecks(), 0, "idle fence ticks re-read nothing");
    support::account_settings::edit(&store, "fleet", &other.id, DesiredValue::Set(json!(false)));
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    assert_eq!(worker.rule_rechecks(), 1, "one unrelated policy change, one recheck");
    support::account_settings::edit(&store, "fleet", &row.id, DesiredValue::Set(json!(false)));
    tokio::time::timeout(std::time::Duration::from_secs(1), running).await
        .expect("disable cancels the in-flight discovery").unwrap().unwrap();
    assert!(store.catalog_snapshot(&row.id).unwrap().is_none());
}

// #340: a fleet recipient received accounts between ten-minute ticks and listed
// none of their models until the next tick.
#[tokio::test]
async fn accounts_committed_between_ticks_are_discovered_once_without_waiting() {
    let upstream = MockUpstream::start().await;
    for path in ["first", "second", "third"] {
        upstream.repeat(Method::GET, &format!("/{path}/models"), Reply::json(StatusCode::OK, &json!({"data":[{"id":format!("{path}-model")}]})));
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let first = account(&store, "a", &format!("{}/first/", upstream.base_url()));
    let access = Arc::new(Access::default());
    let worker = worker(store.clone(), access.clone());
    let cancel = CancellationToken::new();
    let running = tokio::spawn({
        let (worker, cancel) = (worker.clone(), cancel.clone());
        async move { worker.run(cancel).await }
    });
    eventually(|| discovered(&store, &first.id)).await;
    let second = account(&store, "b", &format!("{}/second/", upstream.base_url()));
    eventually(|| discovered(&store, &second.id)).await;
    assert_eq!(paths(&upstream), ["/first/models", "/second/models"], "an arrival requests only the new account");
    // Account commits that change no discovery input (a policy edit, a relabel)
    // request nothing.
    let revision = store.account_revision();
    support::account_settings::edit(&store, "fleet", &first.id, DesiredValue::Set(json!(true)));
    let mut relabelled = first.clone();
    relabelled.label = "Relabelled fixture".into();
    relabelled.updated_ms = 1;
    store.upsert(relabelled).unwrap();
    assert!(store.account_revision() >= revision + 2, "both commits wake the worker");
    let third = account(&store, "c", &format!("{}/third/", upstream.base_url()));
    eventually(|| discovered(&store, &third.id)).await;
    assert_eq!(paths(&upstream), ["/first/models", "/second/models", "/third/models"]);
    assert_eq!(access.calls.load(Ordering::SeqCst), 3);
    cancel.cancel();
    tokio::time::timeout(support::WAIT, running).await.unwrap().unwrap();
}

// #340: startup discovery on a fleet recipient ran before credential sync
// admission, recorded a provider failure without contacting the provider, and
// was not retried until the next tick.
#[tokio::test]
async fn refused_credential_access_records_no_failure_and_retries_when_credentials_change() {
    let upstream = MockUpstream::start().await;
    upstream.repeat(Method::GET, "/gated/models", Reply::json(StatusCode::OK, &json!({"data":[{"id":"gated-model"}]})));
    upstream.repeat(Method::GET, "/open/models", Reply::json(StatusCode::OK, &json!({"data":[{"id":"open-model"}]})));
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let gated = account(&store, "gated", &format!("{}/gated/", upstream.base_url()));
    let access = Arc::new(Gated { admitted: AtomicBool::new(false), calls: AtomicUsize::new(0), credentials: tokio::sync::watch::Sender::new(0) });
    let worker = worker(store.clone(), access.clone());
    let cancel = CancellationToken::new();
    let running = tokio::spawn({
        let (worker, cancel) = (worker.clone(), cancel.clone());
        async move { worker.run(cancel).await }
    });
    eventually(|| access.calls.load(Ordering::SeqCst) == 1).await;
    // A new account arriving before admission is refused too; that account
    // commit does not re-read the waiting credential.
    let open = account(&store, "open", &format!("{}/open/", upstream.base_url()));
    eventually(|| access.calls.load(Ordering::SeqCst) == 2).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(access.calls.load(Ordering::SeqCst), 2, "an account commit does not retry a waiting credential");
    assert!(upstream.requests().is_empty());
    for id in [&gated.id, &open.id] {
        assert!(store.catalog_snapshot(id).unwrap().is_none(), "a refusal is not recorded as a provider failure");
    }
    // Admission (a credential revision, no account commit) retries both.
    access.admitted.store(true, Ordering::SeqCst);
    access.credentials.send_modify(|revision| *revision += 1);
    eventually(|| discovered(&store, &gated.id) && discovered(&store, &open.id)).await;
    assert_eq!(paths(&upstream), ["/gated/models", "/open/models"]);
    // Neither a further credential change nor an account commit repeats a
    // finished attempt; only the newly arrived account is requested.
    access.credentials.send_modify(|revision| *revision += 1);
    let late = account(&store, "late", &format!("{}/gated/", upstream.base_url()));
    eventually(|| discovered(&store, &late.id)).await;
    assert_eq!(paths(&upstream), ["/gated/models", "/open/models", "/gated/models"], "each account reached the provider once");
    assert_eq!(access.calls.load(Ordering::SeqCst), 5);
    cancel.cancel();
    tokio::time::timeout(support::WAIT, running).await.unwrap().unwrap();
}
