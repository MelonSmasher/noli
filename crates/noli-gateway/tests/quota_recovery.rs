#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Synthetic official-client snapshots exercise real persistence and routing recovery.
#[allow(dead_code)]
mod support;
use async_trait::async_trait;
use noli_gateway::{
    accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope},
    auth::{AccessGrant, AccessProvider, AuthError, AuthHeader, SecretRef},
    caller::{CallerIdentity, CallerKind, TokenScope},
    canonical::{CapabilityNeeds, ErrorClass, QuotaScope},
    ids::{AccountId, MachineId},
    ledger::store::GatewayStore,
    policy::{RoutingPolicy, project_router::{RouteModel, RouterConfig}},
    provider::{AccountCtx, Channel, ModelCapabilities, ProviderError, ProviderFamily},
    quota::{QuotaReader, probe::{NativeQuotaClient, ProbeWorker}},
    router::{AttemptObservation, AttemptResult, Clock, PolicyRouter, RouteCandidate, RouteRequest, Router,
        cooldown::{RoutingState, SqliteRoutingState}, signals::PriceSource},
    store::StoreError,
};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::{AtomicI64, Ordering}};
struct NativeUsage {
    value: Value,
    calls: std::sync::atomic::AtomicUsize,
}
impl NativeUsage {
    fn new(value: &Value) -> Arc<Self> { Arc::new(Self { value: value.clone(), calls: 0.into() }) }
}
#[async_trait]
impl NativeQuotaClient for NativeUsage {
    async fn quota(&self, account: &AccountCtx, cancel: &tokio_util::sync::CancellationToken) -> Result<Value, ProviderError> {
        assert_eq!(account.record.family, ProviderFamily::OpenAi);
        assert_eq!(account.record.channel, Channel::Subscription);
        if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.value.clone())
    }
}

struct Access;
#[async_trait]
impl AccessProvider for Access {
    async fn access(&self, _: &AccountId) -> Result<AccessGrant, AuthError> {
        Ok(AccessGrant { generation: Default::default(), scopes: Default::default(),
            header: AuthHeader::Bearer("synthetic-native-credential".to_owned().into()), expires_ms: None })
    }
    fn invalidate(&self, _: &AccountId) {}
}
struct Prices;
impl PriceSource for Prices {
    fn price(&self, _: ProviderFamily, _: &str, _: i64) -> Result<Option<f64>, StoreError> { Ok(None) }
}
struct TestClock(AtomicI64);
impl Clock for TestClock { fn now_ms(&self) -> i64 { self.0.load(Ordering::SeqCst) } }
struct Fixture {
    dir: tempfile::TempDir,
    store: Arc<GatewayStore>,
    router: Arc<PolicyRouter>,
    clock: Arc<TestClock>,
    account: AccountRecord,
    caller: CallerIdentity,
    base: i64,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let base = noli_gateway::pricing::feed::now_ms() - 600_000;
        let clock = Arc::new(TestClock(AtomicI64::new(base)));
        let account = Self::account(&store, "original");
        Self::account(&store, "other");
        let router = Self::router(store.clone(), clock.clone());
        Self { dir, store, router, clock, account, base, caller: CallerIdentity {
            machine: MachineId::new("synthetic-machine"),
            kind: CallerKind::ManagedSession { thread_id: "original-long-thread".into(), binding_id: "binding".into(), native_session_id: "original-session".into() },
            scope: TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX },
        } }
    }
    fn account(store: &GatewayStore, name: &str) -> AccountRecord {
        let id = AccountId::new(name);
        let row = AccountRecord { secret: SecretRef::for_account(&id), id,
            family: ProviderFamily::OpenAi, channel: Channel::Subscription, label: name.into(), plan: None,
            state: AccountState::Ready, origin: MachineId::new("synthetic-machine"), sync: SecretSyncScope::ThisMachine,
            created_ms: 0, updated_ms: 0 };
        store.upsert(row.clone()).unwrap();
        row
    }
    fn router(store: Arc<GatewayStore>, clock: Arc<TestClock>) -> Arc<PolicyRouter> {
        let models = ["original", "other"].map(|name| RouteModel {
            selector: "gpt-6.1-sol".into(), upstream_model: "gpt-6.1-sol".into(), account: AccountId::new(name),
            family: ProviderFamily::OpenAi, channel: Channel::Subscription,
            capabilities: ModelCapabilities { reasoning: true, ..Default::default() }, prefix_pinned: false, max_concurrent: None,
        });
        Arc::new(PolicyRouter::new(RouterConfig::compile(RoutingPolicy::default(), models),
            Arc::new(QuotaReader::new(store.clone())), Arc::new(Prices), Arc::new(SqliteRoutingState(store)), clock, 7).unwrap())
    }
    fn candidate(&self) -> RouteCandidate {
        RouteCandidate { account: self.account.id.clone(), requested_model: "gpt-6.1-sol".into(),
            upstream_model: "gpt-6.1-sol".into(), channel: Channel::Subscription,
            reason: noli_gateway::router::ReasonCode::ColdPick(noli_gateway::policy::ScheduleMode::Balanced) }
    }
    fn plan(&self, needs: &CapabilityNeeds) -> Result<Vec<RouteCandidate>, noli_gateway::router::RouteError> {
        self.router.plan(&RouteRequest { caller: &self.caller, model: "gpt-6.1-sol", needs,
            affinity: None, required_account: Some(&self.account.id), tried: &[], round: 0, now_ms: self.clock.now_ms() })
    }
    fn failure(&self, class: ErrorClass, at: i64) {
        self.router.observe(&self.candidate(), &AttemptObservation { result: AttemptResult::Failed { class, retry_after_ms: None },
            quota: None, affinity: None, ttft_ms: None, latency_ms: None, now_ms: at });
    }
    fn reject(&self, at: i64) {
        self.failure(ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: Some(self.base + 432_000_000) }, at);
    }
    fn worker(&self, native: &Arc<NativeUsage>) -> ProbeWorker {
        ProbeWorker::new(self.store.clone(), Arc::new(Access),
            Arc::new(support::account_settings::Settings(self.store.clone())), native.clone()).unwrap()
    }
    async fn probe(&self, value: &Value, at: i64, account: &AccountRecord) {
        let native = NativeUsage::new(value);
        self.worker(&native).probe(account, at).await.unwrap();
        assert_eq!(native.calls.load(Ordering::SeqCst), 1, "one native usage read, no inference");
    }
    /// The default rejection ends after this primary window, isolating
    /// funding-authority retirement. Renewal-boundary cases deliberately
    /// advance the window or use an earlier rejection reset.
    fn recovered(&self) -> Value {
        json!({"ordinaryUsageAllowed":true,"rateLimitsByLimitId":null,
            "rateLimits":{"primary":{"usedPercent":0,"resetsAt":(self.base+345_600_000)/1000,"windowDurationMins":10080},
                "credits":{"hasCredits":true,"unlimited":false,"balance":"12.5"}}})
    }
    fn rows(&self) -> i64 {
        self.store.read_blocking(|db| db.query_row("SELECT count(*) FROM routing_cooldowns WHERE account_id='original'", [], |row| row.get(0)).map_err(|e| StoreError::Database(e.to_string()))).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn credential_quota_probe_recovery_restores_original_account() {
    let fixture = Fixture::new();
    let needs = CapabilityNeeds::default();
    assert_eq!(fixture.plan(&needs).unwrap()[0].account, fixture.account.id);
    fixture.reject(fixture.base);
    assert!(fixture.plan(&needs).is_err(), "positive control: local future quota block is active");
    assert!(fixture.router.admit(&fixture.candidate()).is_err());
    fixture.probe(&fixture.recovered(), fixture.base + 1000, &fixture.account).await;
    let routes = fixture.plan(&needs).expect("newer authoritative same-account funding recovery must retire the local block");
    assert_eq!(routes[0].account, fixture.account.id);
    drop(fixture.router.admit(&routes[0]).unwrap());
    assert_eq!(fixture.rows(), 0, "retirement is durable before routing opens");
    let revision = fixture.store.revision();
    for _ in 0..32 { assert_eq!(fixture.plan(&needs).unwrap()[0].account, fixture.account.id); }
    assert_eq!(fixture.store.revision(), revision, "routing is memory-only and writes nothing at rest");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quota_recovery_survives_complete_store_and_router_reconstruction() {
    let fixture = Fixture::new();
    fixture.reject(fixture.base);
    fixture.probe(&fixture.recovered(), fixture.base + 1000, &fixture.account).await;
    assert_eq!(fixture.rows(), 0);
    let Fixture { dir, store, router, clock, account, caller, base } = fixture;
    drop(router);
    drop(store);
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let router = Fixture::router(store.clone(), clock.clone());
    let restored = Fixture { dir, store, router, clock, account, caller, base };
    assert_eq!(restored.plan(&CapabilityNeeds::default()).unwrap()[0].account, restored.account.id);
    assert_eq!(restored.rows(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quota_recovery_requires_exact_account_and_authoritative_flags() {
    let fixture = Fixture::new();
    fixture.reject(fixture.base);
    let other = fixture.store.get(&AccountId::new("other")).unwrap();
    fixture.probe(&fixture.recovered(), fixture.base + 1000, &other).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err(), "other account is not proof");
    let mut no_flags = fixture.recovered();
    no_flags.as_object_mut().unwrap().remove("ordinaryUsageAllowed");
    fixture.probe(&no_flags, fixture.base + 2000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err(), "percentages cannot replace authoritative flags");
    assert!(fixture.router.admit(&fixture.candidate()).is_err());
    assert_eq!(fixture.rows(), 1);
    fixture.probe(&fixture.recovered(), fixture.base + 3000, &fixture.account).await;
    assert_eq!(fixture.plan(&CapabilityNeeds::default()).unwrap()[0].account, fixture.account.id);
}

/// Included native permission is independent of an absent or exhausted paid pool.
/// A new authoritative ordinaryUsageAllowed read restores ordinary included use.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn renewed_included_allowance_retires_ambiguous_rejection_without_paid_credits() {
    for credits in [Some(json!({"hasCredits":false,"unlimited":false,"balance":"0"})), None] {
        let fixture = Fixture::new();
        fixture.reject(fixture.base);
        assert!(fixture.plan(&CapabilityNeeds::default()).is_err(), "positive control: the rejection blocks routing");
        let mut reset = fixture.recovered();
        match &credits {
            Some(credits) => reset["rateLimits"]["credits"] = credits.clone(),
            None => { reset["rateLimits"].as_object_mut().unwrap().remove("credits"); }
        }
        fixture.probe(&reset, fixture.base + 1000, &fixture.account).await;
        assert_eq!(fixture.plan(&CapabilityNeeds::default()).unwrap()[0].account, fixture.account.id, "credits={credits:?}");
        drop(fixture.router.admit(&fixture.candidate()).unwrap());
        assert_eq!(fixture.rows(), 0, "retirement is durable before routing opens; credits={credits:?}");
        let Fixture { dir, store, router, clock, account, caller, base } = fixture;
        drop(router); drop(store);
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let router = Fixture::router(store.clone(), clock.clone());
        let restored = Fixture { dir, store, router, clock, account, caller, base };
        assert_eq!(restored.plan(&CapabilityNeeds::default()).unwrap()[0].account, restored.account.id);
        assert_eq!(restored.rows(), 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_authoritative_permission_recovers_without_reset_or_utilization_change() {
    let fixture = Fixture::new();
    let reset = (fixture.base + 432_000_000) / 1000 * 1000;
    fixture.failure(ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: Some(reset) }, fixture.base);
    let mut usage = fixture.recovered();
    usage["rateLimits"]["primary"]["resetsAt"] = json!(reset / 1000);
    usage["rateLimits"]["primary"]["usedPercent"] = json!(100);
    usage["ordinaryUsageAllowed"] = json!(false);
    usage["rateLimits"]["credits"] = json!({"hasCredits":false,"unlimited":false,"balance":"0"});
    fixture.probe(&usage, fixture.base + 1000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err());
    assert!(fixture.router.admit(&fixture.candidate()).is_err());

    // Native permission changes; the full utilization, reset and empty paid
    // balance do not. Utilization is not the authority for ordinary usage.
    usage["ordinaryUsageAllowed"] = json!(true);
    fixture.probe(&usage, fixture.base + 2000, &fixture.account).await;
    assert_eq!(fixture.plan(&CapabilityNeeds::default()).unwrap()[0].account, fixture.account.id);
    drop(fixture.router.admit(&fixture.candidate()).unwrap());
    assert_eq!(fixture.rows(), 0, "fresh available usage durably retires the rejection without a date change");
    assert_eq!(QuotaReader::new(fixture.store.clone()).windows(&fixture.account.id, fixture.base + 2000).unwrap()[0].window.used_bp,
        Some(10_000), "recovery preserves the provider's utilization instead of rewriting it as capacity");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quota_recovery_rejects_stale_future_malformed_and_newer_negative_evidence() {
    for case in ["stale", "future", "string_permission", "null_permission", "numeric_permission",
        "malformed_buckets", "negative_available_window", "negative_full_window"] {
        let fixture = Fixture::new();
        fixture.reject(fixture.base);
        let mut value = fixture.recovered();
        let at = match case {
            "stale" => fixture.base - 400_000,
            "future" => noli_gateway::pricing::feed::now_ms() + 3_600_000,
            "string_permission" => { value["ordinaryUsageAllowed"] = json!("true"); fixture.base + 1000 }
            "null_permission" => { value["ordinaryUsageAllowed"] = Value::Null; fixture.base + 1000 }
            "numeric_permission" => { value["ordinaryUsageAllowed"] = json!(1); fixture.base + 1000 }
            "malformed_buckets" => { value["rateLimitsByLimitId"] = json!([{}]); fixture.base + 1000 }
            _ => {
                value["ordinaryUsageAllowed"] = json!(false);
                if case == "negative_full_window" { value["rateLimits"]["primary"]["usedPercent"] = json!(100); }
                fixture.base + 1000
            }
        };
        fixture.probe(&value, at, &fixture.account).await;
        assert!(fixture.plan(&CapabilityNeeds::default()).is_err(), "{case}");
        assert!(fixture.router.admit(&fixture.candidate()).is_err(), "admission also fails closed: {case}");
        assert_eq!(fixture.rows(), 1, "invalid or negative proof cannot retire the durable rejection: {case}");
    }
    let fixture = Fixture::new();
    fixture.reject(fixture.base);
    let mut negative = fixture.recovered();
    negative["ordinaryUsageAllowed"] = json!(false);
    fixture.probe(&negative, fixture.base + 4000, &fixture.account).await;
    fixture.probe(&fixture.recovered(), fixture.base + 3000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err(), "older positive cannot undo newer negative evidence");
    assert!(fixture.router.admit(&fixture.candidate()).is_err(), "admission preserves newer negative evidence");
    assert_eq!(fixture.rows(), 1);
    fixture.probe(&fixture.recovered(), fixture.base + 5000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_ok());
    drop(fixture.router.admit(&fixture.candidate()).unwrap());
    assert_eq!(fixture.rows(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_success_and_probe_cannot_clear_newer_concurrent_rejection() {
    let fixture = Fixture::new();
    fixture.reject(fixture.base);
    fixture.probe(&fixture.recovered(), fixture.base + 1000, &fixture.account).await;
    fixture.clock.0.store(fixture.base + 2000, Ordering::SeqCst);
    fixture.reject(fixture.base + 2000);
    fixture.router.observe(&fixture.candidate(), &AttemptObservation { result: AttemptResult::Succeeded,
        quota: None, affinity: None, ttft_ms: None, latency_ms: None, now_ms: fixture.base + 500 });
    fixture.probe(&fixture.recovered(), fixture.base + 1500, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err());
    assert_eq!(fixture.rows(), 1);
    let rebuilt = Fixture::router(fixture.store.clone(), fixture.clock.clone());
    let request = RouteRequest { caller: &fixture.caller, model: "gpt-6.1-sol", needs: &CapabilityNeeds::default(), affinity: None,
        required_account: Some(&fixture.account.id), tried: &[], round: 0, now_ms: fixture.clock.now_ms() };
    assert!(rebuilt.plan(&request).is_err(), "restart preserves the newer rejection");
    fixture.probe(&fixture.recovered(), fixture.base + 3000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_ambiguous_quota_requires_post_startup_proof() {
    let fixture = Fixture::new();
    let at = fixture.base;
    fixture.store.write_blocking(move |db| {
        db.execute("INSERT INTO routing_cooldowns(account_id,model,scope,until_ms,failures,class_json) VALUES ('original','','administrative',?1,2,?2)", rusqlite::params![at + 432_000_000,
            json!({"class":"quota_exhausted","scope":"credential","resets_ms":at + 432_000_000}).to_string()]).map_err(|e| StoreError::Database(e.to_string()))?;
        Ok(())
    }).unwrap();
    let router = Fixture::router(fixture.store.clone(), fixture.clock.clone());
    let fixture = Fixture { router, ..fixture };
    let mut renewed_window = fixture.recovered();
    renewed_window["ordinaryUsageAllowed"] = json!(false);
    renewed_window["rateLimits"]["primary"]["resetsAt"] = json!((at + 7 * 86_400_000) / 1000);
    fixture.probe(&renewed_window, at + 1000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err());
    assert!(fixture.router.admit(&fixture.candidate()).is_err(), "legacy rows also require authoritative flags after a window renews");
    assert_eq!(fixture.rows(), 1);
    fixture.probe(&fixture.recovered(), at, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err(), "pre-baseline probe cannot date an unknown legacy failure");
    fixture.probe(&fixture.recovered(), at + 2000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_ok());
    assert_eq!(fixture.rows(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quota_recovery_never_retires_permissions_or_model_specific_restrictions() {
    for class in [ErrorClass::Forbidden, ErrorClass::AuthExpired, ErrorClass::AuthRevoked,
        ErrorClass::QuotaExhausted { scope: QuotaScope::Model, resets_ms: None }] {
        let fixture = Fixture::new();
        fixture.failure(class, fixture.base);
        fixture.probe(&fixture.recovered(), fixture.base + 1000, &fixture.account).await;
        assert!(fixture.plan(&CapabilityNeeds::default()).is_err(), "still restricted: {class:?}");
        assert_eq!(fixture.rows(), 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quota_recovery_delete_failure_is_closed_and_recoverable_without_restart() {
    let fixture = Fixture::new();
    fixture.reject(fixture.base);
    fixture.store.write_blocking(|db| {
        db.execute_batch("CREATE TRIGGER reject_quota_retirement BEFORE DELETE ON routing_cooldowns BEGIN SELECT RAISE(ABORT,'synthetic persistence failure'); END;")
            .map_err(|e| StoreError::Database(e.to_string()))
    }).unwrap();
    let mock = NativeUsage::new(&fixture.recovered());
    assert!(fixture.worker(&mock).probe(&fixture.account, fixture.base + 1000).await.is_err());
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err());
    assert!(fixture.router.admit(&fixture.candidate()).is_err());
    assert_eq!(fixture.rows(), 1);
    fixture.store.write_blocking(|db| db.execute_batch("DROP TRIGGER reject_quota_retirement").map_err(|e| StoreError::Database(e.to_string()))).unwrap();
    fixture.probe(&fixture.recovered(), fixture.base + 2000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quota_recovery_keeps_exact_reasoning_origin_account_family_and_model() {
    let fixture = Fixture::new();
    fixture.reject(fixture.base);
    fixture.probe(&fixture.recovered(), fixture.base + 1000, &fixture.account).await;
    let origin = noli_gateway::canonical::ReasoningOrigin { family: ProviderFamily::OpenAi,
        account: fixture.account.id.clone(), upstream_model: "gpt-6.1-sol".into() };
    let mut needs = CapabilityNeeds { reasoning_replay: Some(origin.clone()), ..Default::default() };
    assert_eq!(fixture.plan(&needs).unwrap()[0].account, fixture.account.id);
    for changed in [
        noli_gateway::canonical::ReasoningOrigin { account: AccountId::new("other"), ..origin.clone() },
        noli_gateway::canonical::ReasoningOrigin { family: ProviderFamily::Anthropic, ..origin.clone() },
        noli_gateway::canonical::ReasoningOrigin { upstream_model: "other-model".into(), ..origin.clone() },
    ] {
        needs.reasoning_replay = Some(changed);
        assert!(fixture.plan(&needs).is_err(), "recovery cannot relabel a reasoning origin");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quota_recovery_waits_for_commit_without_holding_the_routing_lock() {
    let fixture = Fixture::new();
    fixture.reject(fixture.base);
    let (entered, busy) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let store = fixture.store.clone();
    let blocker = std::thread::spawn(move || store.write_blocking(move |_| {
        entered.send(()).unwrap(); wait.recv().unwrap(); Ok(())
    }).unwrap());
    busy.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    let mock = NativeUsage::new(&fixture.recovered());
    let (worker, account, at) = (fixture.worker(&mock), fixture.account.clone(), fixture.base + 1000);
    let pending = tokio::spawn(async move { worker.probe(&account, at).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while fixture.store.queue_depth() < 2 { tokio::task::yield_now().await; }
    }).await.unwrap();
    let (router, caller, id) = (fixture.router.clone(), fixture.caller.clone(), fixture.account.id.clone());
    let (done, result) = std::sync::mpsc::channel();
    let routing = std::thread::spawn(move || {
        let needs = CapabilityNeeds::default();
        let plan = router.plan(&RouteRequest { caller: &caller, model: "gpt-6.1-sol", needs: &needs,
            affinity: None, required_account: Some(&id), tried: &[], round: 0, now_ms: at });
        done.send(plan.is_err()).unwrap();
    });
    let promptly_blocked = result.recv_timeout(std::time::Duration::from_secs(2));
    release.send(()).unwrap();
    blocker.join().unwrap();
    routing.join().unwrap();
    assert!(promptly_blocked.expect("route planning must not wait for recovery I/O"));
    pending.await.unwrap().unwrap();
    assert!(fixture.plan(&CapabilityNeeds::default()).is_ok());
    let revision = fixture.store.revision();
    fixture.probe(&fixture.recovered(), fixture.base + 2000, &fixture.account).await;
    assert_eq!(fixture.store.revision(), revision, "unchanged evidence and no remaining cooldown change no rows");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_recovery_cannot_erase_newer_failure_while_writer_is_held() {
    let fixture = Fixture::new();
    fixture.reject(fixture.base);
    let (entered, busy) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let store = fixture.store.clone();
    let blocker = std::thread::spawn(move || store.write_blocking(move |_| {
        entered.send(()).unwrap(); wait.recv().unwrap(); Ok(())
    }).unwrap());
    busy.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    let mock = NativeUsage::new(&fixture.recovered());
    let (worker, account, at) = (fixture.worker(&mock), fixture.account.clone(), fixture.base + 1000);
    let probe = tokio::spawn(async move { worker.probe(&account, at).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while fixture.store.queue_depth() < 2 { tokio::task::yield_now().await; }
    }).await.unwrap();
    fixture.clock.0.store(fixture.base + 2000, Ordering::SeqCst);
    let (router, candidate, at) = (fixture.router.clone(), fixture.candidate(), fixture.base + 2000);
    let failure = std::thread::spawn(move || router.observe(&candidate, &AttemptObservation {
        result: AttemptResult::Failed { class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: Some(at + 432_000_000) }, retry_after_ms: None },
        quota: None, affinity: None, ttft_ms: None, latency_ms: None, now_ms: at,
    }));
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while fixture.store.queue_depth() < 3 { tokio::task::yield_now().await; }
    }).await.unwrap();
    release.send(()).unwrap(); blocker.join().unwrap(); failure.join().unwrap();
    probe.await.unwrap().unwrap();
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err());
    let entries = SqliteRoutingState(fixture.store.clone()).load(0).unwrap();
    assert_eq!(entries.len(), 1, "the newer failure remains durable after the older probe finishes");
    assert_eq!(entries[0].failures, 2);
    let restored = Fixture::router(fixture.store.clone(), fixture.clock.clone());
    let request = RouteRequest { caller: &fixture.caller, model: "gpt-6.1-sol", needs: &CapabilityNeeds::default(),
        affinity: None, required_account: Some(&fixture.account.id), tried: &[], round: 0, now_ms: at };
    assert!(restored.plan(&request).is_err());
    fixture.probe(&fixture.recovered(), fixture.base + 3000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn renewed_primary_window_cannot_bypass_paid_credit_exhaustion() {
    let fixture = Fixture::new();
    fixture.router.observe(&fixture.candidate(), &AttemptObservation {
        result: AttemptResult::QuotaFailed { class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential,
            resets_ms: Some(fixture.base + 3 * 86_400_000) }, retry_after_ms: None,
            funding: noli_gateway::quota::QuotaFunding::PaidCredits },
        affinity: None, ttft_ms: None, latency_ms: None, quota: None, now_ms: fixture.base,
    });
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err(), "positive control: paid-credit rejection blocks routing");
    let mut evidence = fixture.recovered();
    // The available primary window now ends AFTER the rejected reset. It is
    // renewal evidence for included usage, not for the independent paid pool.
    evidence["rateLimits"]["credits"]["hasCredits"] = json!(false);
    evidence["rateLimits"]["credits"]["balance"] = json!(0);
    fixture.probe(&evidence, fixture.base + 1000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err(), "renewed included allowance cannot bypass paid exhaustion");
    assert!(fixture.router.admit(&fixture.candidate()).is_err());
    assert_eq!(fixture.rows(), 1);
    let revision = fixture.store.revision();
    for _ in 0..32 {
        assert!(fixture.plan(&CapabilityNeeds::default()).is_err());
        assert!(fixture.router.admit(&fixture.candidate()).is_err());
    }
    assert_eq!(fixture.store.revision(), revision, "blocked routing remains memory-only");
    fixture.probe(&fixture.recovered(), fixture.base + 2000, &fixture.account).await;
    assert_eq!(fixture.plan(&CapabilityNeeds::default()).unwrap()[0].account, fixture.account.id);
    drop(fixture.router.admit(&fixture.candidate()).unwrap());
    assert_eq!(fixture.rows(), 0, "actual credit recovery retires the rejection durably");
    let Fixture { dir, store, router, clock, account, caller, base } = fixture;
    drop(router); drop(store);
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let router = Fixture::router(store.clone(), clock.clone());
    let restored = Fixture { dir, store, router, clock, account, caller, base };
    assert_eq!(restored.plan(&CapabilityNeeds::default()).unwrap()[0].account, restored.account.id);
    drop(restored.router.admit(&restored.candidate()).unwrap());
    assert_eq!(restored.rows(), 0);
}

#[tokio::test]
async fn exact_paid_credit_failure_retires_without_included_allowance_authority() {
    use noli_gateway::quota::QuotaFunding;
    let fixture = Fixture::new();
    fixture.router.observe(&fixture.candidate(), &AttemptObservation {
        result: AttemptResult::QuotaFailed { class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential,
            resets_ms: Some(fixture.base + 6 * 86_400_000) }, retry_after_ms: None, funding: QuotaFunding::PaidCredits },
        affinity: None, ttft_ms: None, latency_ms: None, quota: None, now_ms: fixture.base,
    });
    let mut evidence = fixture.recovered();
    evidence["ordinaryUsageAllowed"] = json!(false);
    evidence["rateLimits"]["credits"]["balance"] = json!(0);
    fixture.probe(&evidence, fixture.base + 1000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err(), "included primary availability cannot retire paid-credit exhaustion");
    evidence["rateLimits"]["credits"]["balance"] = json!(12);
    fixture.probe(&evidence, fixture.base + 2000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_ok(), "known paid recovery needs no unrelated included funding proof");
    let durable = SqliteRoutingState(fixture.store.clone());
    assert!(durable.load(0).unwrap().is_empty());
    let reader = QuotaReader::new(fixture.store.clone());
    let retired = reader.recovery_retirements(&fixture.account.id);
    assert_eq!(retired.paid_before_ms, fixture.base + 2000);
    assert_eq!(retired.all_before_ms, 0, "paid recovery is not evidence for ambiguous rejections");
    drop((reader, durable));
    let Fixture { dir, store, router, clock, account, caller, base } = fixture;
    drop(router); drop(store);
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    assert_eq!(QuotaReader::new(store.clone()).recovery_retirements(&account.id), retired,
        "the paid-only watermark survives complete store reconstruction without becoming combined authority");
    let router = Fixture::router(store.clone(), clock.clone());
    let fixture = Fixture { dir, store, router, clock, account, caller, base };
    fixture.clock.0.store(fixture.base + 3000, Ordering::SeqCst);
    fixture.reject(fixture.base + 3000);
    fixture.probe(&evidence, fixture.base + 4000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err(), "the same paid-only proof cannot erase a newer ambiguous rejection");
    fixture.probe(&fixture.recovered(), fixture.base + 5000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_ok());
}

/// Included renewal retires ambiguous rejections, so a known paid-credit
/// rejection merged with a live ambiguous one must keep its paid cause.
#[tokio::test]
async fn paid_credit_rejection_merged_with_live_ambiguous_one_still_needs_credits() {
    use noli_gateway::quota::QuotaFunding;
    for paid_first in [false, true] {
        let fixture = Fixture::new();
        for (at, paid) in [(fixture.base, paid_first), (fixture.base + 1000, !paid_first)] {
            fixture.clock.0.store(at, Ordering::SeqCst);
            let class = ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: Some(fixture.base + 432_000_000) };
            fixture.router.observe(&fixture.candidate(), &AttemptObservation {
                result: if paid { AttemptResult::QuotaFailed { class, retry_after_ms: None, funding: QuotaFunding::PaidCredits } }
                    else { AttemptResult::Failed { class, retry_after_ms: None } },
                affinity: None, ttft_ms: None, latency_ms: None, quota: None, now_ms: at,
            });
        }
        let mut included_only = fixture.recovered();
        included_only["rateLimits"]["credits"]["hasCredits"] = json!(false);
        included_only["rateLimits"]["credits"]["balance"] = json!(0);
        fixture.probe(&included_only, fixture.base + 2000, &fixture.account).await;
        assert!(fixture.plan(&CapabilityNeeds::default()).is_err(), "included renewal cannot retire a known paid cause; paid_first={paid_first}");
        assert_eq!(fixture.rows(), 1);
        fixture.probe(&fixture.recovered(), fixture.base + 3000, &fixture.account).await;
        assert_eq!(fixture.plan(&CapabilityNeeds::default()).unwrap()[0].account, fixture.account.id);
    }
}

#[tokio::test]
async fn malformed_additional_restrictions_never_attest_combined_recovery() {
    for extra in [json!("invalid"), json!(3), json!([null]), json!({"spark":"invalid"})] {
        let fixture = Fixture::new();
        fixture.reject(fixture.base);
        let mut proof = fixture.recovered();
        proof["rateLimitsByLimitId"] = extra;
        fixture.probe(&proof, fixture.base + 1000, &fixture.account).await;
        assert!(fixture.plan(&CapabilityNeeds::default()).is_err());
        assert_eq!(SqliteRoutingState(fixture.store.clone()).load(0).unwrap().len(), 1);
        proof["rateLimitsByLimitId"] = json!({});
        fixture.probe(&proof, fixture.base + 2000, &fixture.account).await;
        assert!(fixture.plan(&CapabilityNeeds::default()).is_ok());
    }
}

#[tokio::test]
async fn unchanged_negative_proof_fences_older_positive_across_complete_restart() {
    let fixture = Fixture::new();
    fixture.reject(fixture.base);
    let mut negative = fixture.recovered();
    negative["ordinaryUsageAllowed"] = json!(false);
    fixture.probe(&negative, fixture.base + 10_000, &fixture.account).await;
    fixture.probe(&negative, fixture.base + 30_000, &fixture.account).await;
    let Fixture { dir, store, router, clock, account, caller, base } = fixture;
    drop(router); drop(store);
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let router = Fixture::router(store.clone(), clock.clone());
    let fixture = Fixture { dir, store, router, clock, account, caller, base };
    fixture.probe(&fixture.recovered(), fixture.base + 20_000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err(), "restart cannot let delayed positive proof overtake a newer accepted negative");
    fixture.probe(&fixture.recovered(), fixture.base + 40_000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retirement_queued_before_newer_failure_remains_closed_live_and_after_restart() {
    let fixture = Fixture::new();
    // The next identical probe's windows/credits are memory-only, so its first
    // queued writer job is retirement, not an earlier observation write.
    fixture.probe(&fixture.recovered(), fixture.base, &fixture.account).await;
    fixture.clock.0.store(fixture.base + 1000, Ordering::SeqCst);
    fixture.reject(fixture.base + 1000);
    fixture.store.write_blocking(|db| db.execute_batch(
        "CREATE TABLE recovery_queue_order(kind TEXT NOT NULL);
         CREATE TRIGGER record_retirement AFTER DELETE ON routing_cooldowns BEGIN INSERT INTO recovery_queue_order VALUES('retire'); END;
         CREATE TRIGGER record_failure AFTER INSERT ON routing_cooldowns BEGIN INSERT INTO recovery_queue_order VALUES('failure'); END;"
    ).map_err(|e| StoreError::Database(e.to_string()))).unwrap();
    let (entered, busy) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let store = fixture.store.clone();
    let blocker = std::thread::spawn(move || store.write_blocking(move |_| {
        entered.send(()).unwrap(); wait.recv().unwrap(); Ok(())
    }).unwrap());
    busy.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    let mock = NativeUsage::new(&fixture.recovered());
    let (worker, account, at) = (fixture.worker(&mock), fixture.account.clone(), fixture.base + 2000);
    let probe = tokio::spawn(async move { worker.probe(&account, at).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while fixture.store.queue_depth() < 2 { tokio::task::yield_now().await; }
    }).await.unwrap();
    fixture.clock.0.store(fixture.base + 3000, Ordering::SeqCst);
    let (router, candidate, at) = (fixture.router.clone(), fixture.candidate(), fixture.base + 3000);
    let failure = std::thread::spawn(move || router.observe(&candidate, &AttemptObservation {
        result: AttemptResult::Failed { class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential,
            resets_ms: Some(at + 432_000_000) }, retry_after_ms: None },
        quota: None, affinity: None, ttft_ms: None, latency_ms: None, now_ms: at,
    }));
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while fixture.store.queue_depth() < 3 { tokio::task::yield_now().await; }
    }).await.unwrap();
    release.send(()).unwrap(); blocker.join().unwrap(); failure.join().unwrap();
    probe.await.unwrap().unwrap();
    let order = fixture.store.read_blocking(|db| {
        let mut statement = db.prepare("SELECT kind FROM recovery_queue_order ORDER BY rowid").map_err(|e| StoreError::Database(e.to_string()))?;
        statement.query_map([], |row| row.get::<_, String>(0)).map_err(|e| StoreError::Database(e.to_string()))?
            .collect::<Result<Vec<_>, _>>().map_err(|e| StoreError::Database(e.to_string()))
    }).unwrap();
    assert_eq!(order, ["retire", "failure"], "the retirement transaction really executes before the newer failure save");
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err());
    assert!(fixture.router.admit(&fixture.candidate()).is_err());
    let Fixture { dir, store, router, clock, account, caller, base } = fixture;
    drop(router); drop(store);
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let router = Fixture::router(store.clone(), clock.clone());
    let fixture = Fixture { dir, store, router, clock, account, caller, base };
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err());
    assert!(fixture.router.admit(&fixture.candidate()).is_err());
    fixture.probe(&fixture.recovered(), fixture.base + 4000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_ok());
}

#[tokio::test]
async fn normal_probe_cadence_changes_recovery_rows_only_for_real_retirement() {
    let fixture = Fixture::new();
    fixture.probe(&fixture.recovered(), fixture.base, &fixture.account).await;
    fixture.store.write_blocking(|db| db.execute_batch(
        "CREATE TABLE recovery_updates(n INTEGER NOT NULL); INSERT INTO recovery_updates VALUES(0);
         CREATE TRIGGER count_recovery_updates AFTER UPDATE ON quota_recovery BEGIN UPDATE recovery_updates SET n=n+1; END;"
    ).map_err(|e| StoreError::Database(e.to_string()))).unwrap();
    for minute in 1..=3 {
        fixture.probe(&fixture.recovered(), fixture.base + minute * 60_000, &fixture.account).await;
    }
    let counters = |store: &GatewayStore| store.read_blocking(|db| db.query_row(
        "SELECT (SELECT n FROM recovery_updates),observed_ms FROM quota_recovery WHERE account_id='original'", [],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
    ).map_err(|e| StoreError::Database(e.to_string()))).unwrap();
    assert_eq!(counters(&fixture.store), (0, fixture.base), "ordinary display refreshes must not create recovery timestamp heartbeats");
    fixture.clock.0.store(fixture.base + 180_001, Ordering::SeqCst);
    fixture.reject(fixture.base + 180_001);
    fixture.probe(&fixture.recovered(), fixture.base + 240_000, &fixture.account).await;
    assert_eq!(counters(&fixture.store), (1, fixture.base + 240_000), "the same positive evidence is durable when it actually retires a new block");
    assert!(fixture.plan(&CapabilityNeeds::default()).is_ok());
}

struct PausedRetirementSnapshot {
    reader: QuotaReader,
    gate: parking_lot::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
}
impl noli_gateway::router::signals::QuotaSource for PausedRetirementSnapshot {
    fn windows(&self, account: &AccountId, at: i64) -> Result<Vec<noli_gateway::router::signals::QuotaSignal>, StoreError> {
        noli_gateway::router::signals::QuotaSource::windows(&self.reader, account, at)
    }
    fn observe(&self, account: &AccountId, observation: noli_gateway::quota::QuotaObservation) -> Result<(), StoreError> {
        noli_gateway::router::signals::QuotaSource::observe(&self.reader, account, observation)
    }
    fn recovery_retirements(&self, account: &AccountId) -> noli_gateway::quota::RecoveryRetirements {
        let snapshot = noli_gateway::router::signals::QuotaSource::recovery_retirements(&self.reader, account);
        let gate = self.gate.lock().take();
        if let Some((entered, release)) = gate {
            entered.send(()).unwrap();
            release.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        }
        snapshot
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_retirement_snapshot_and_clock_rollback_cannot_erase_a_pending_newer_rejection() {
    let mut fixture = Fixture::new();
    fixture.reject(fixture.base);
    let source = Arc::new(PausedRetirementSnapshot {
        reader: QuotaReader::new(fixture.store.clone()), gate: Default::default(),
    });
    let model = RouteModel {
        selector: "gpt-6.1-sol".into(), upstream_model: "gpt-6.1-sol".into(), account: fixture.account.id.clone(),
        family: ProviderFamily::OpenAi, channel: Channel::Subscription,
        capabilities: ModelCapabilities { reasoning: true, ..Default::default() }, prefix_pinned: false, max_concurrent: None,
    };
    fixture.router = Arc::new(PolicyRouter::new(RouterConfig::compile(RoutingPolicy::default(), [model]),
        source.clone(), Arc::new(Prices), Arc::new(SqliteRoutingState(fixture.store.clone())), fixture.clock.clone(), 7).unwrap());
    let (captured, capture) = std::sync::mpsc::channel();
    let (resume, resumed) = std::sync::mpsc::channel();
    *source.gate.lock() = Some((captured, resumed));
    fixture.clock.0.store(fixture.base + 1000, Ordering::SeqCst);
    let (router, candidate, at) = (fixture.router.clone(), fixture.candidate(), fixture.base + 1000);
    let failure = std::thread::spawn(move || router.observe(&candidate, &AttemptObservation {
        result: AttemptResult::Failed { class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential,
            resets_ms: Some(at + 432_000_000) }, retry_after_ms: None },
        quota: None, affinity: None, ttft_ms: None, latency_ms: None, now_ms: at,
    }));
    capture.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    let retired_at = fixture.base + 2000;
    fixture.probe(&fixture.recovered(), retired_at, &fixture.account).await;
    assert_eq!(fixture.rows(), 0, "the real recovery commits before the stale receipt resumes");
    let (entered, busy) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let store = fixture.store.clone();
    let blocker = std::thread::spawn(move || store.write_blocking(move |_| {
        entered.send(()).unwrap(); wait.recv().unwrap(); Ok(())
    }).unwrap());
    busy.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    fixture.clock.0.store(fixture.base + 500, Ordering::SeqCst);
    resume.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while fixture.store.queue_depth() < 2 { tokio::task::yield_now().await; }
    }).await.unwrap();
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err(), "committed retirement must not erase the newer pending receipt");
    assert!(fixture.router.admit(&fixture.candidate()).is_err());
    release.send(()).unwrap(); blocker.join().unwrap(); failure.join().unwrap();
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err());
    assert!(fixture.router.admit(&fixture.candidate()).is_err());
    let stamped = fixture.store.read_blocking(|db| db.query_row(
        "SELECT json_extract(class_json,'$.quota.failed_ms'),json_extract(class_json,'$.quota.pending_write') FROM routing_cooldowns WHERE account_id='original' AND model=''",
        [], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)),
    ).map_err(|e| StoreError::Database(e.to_string()))).unwrap();
    assert!(stamped.0 >= retired_at, "the ordered writer rebases the durable receipt against its committed predecessor");
    assert_eq!(stamped.1, None, "process-local publication tickets are never persisted");
    drop(source);
    let Fixture { dir, store, router, clock, account, caller, base } = fixture;
    drop(router); drop(store);
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let router = Fixture::router(store.clone(), clock.clone());
    let fixture = Fixture { dir, store, router, clock, account, caller, base };
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err());
    assert!(fixture.router.admit(&fixture.candidate()).is_err());
    fixture.probe(&fixture.recovered(), retired_at + 1000, &fixture.account).await;
    assert_eq!(fixture.plan(&CapabilityNeeds::default()).unwrap()[0].account, fixture.account.id);
    assert!(fixture.router.admit(&fixture.candidate()).is_ok(), "genuinely newer proof still recovers after reconstruction");
}

struct DelayedFailureAck {
    inner: SqliteRoutingState,
    gate: parking_lot::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
}
impl RoutingState for DelayedFailureAck {
    fn load(&self, loaded_ms: i64) -> Result<Vec<noli_gateway::router::cooldown::Cooldown>, StoreError> { self.inner.load(loaded_ms) }
    fn save(&self, cooldown: &noli_gateway::router::cooldown::Cooldown) -> Result<(), StoreError> { self.inner.save(cooldown) }
    fn clear(&self, account: &AccountId, model: &str, scope: noli_gateway::router::cooldown::CooldownScope) -> Result<(), StoreError> {
        self.inner.clear(account, model, scope)
    }
    fn clear_ordered(&self, account: &AccountId, model: &str, scope: noli_gateway::router::cooldown::CooldownScope) -> noli_gateway::router::cooldown::Pending {
        self.inner.clear_ordered(account, model, scope)
    }
    fn save_ordered(&self, cooldown: &noli_gateway::router::cooldown::Cooldown, access: Option<Arc<dyn AccessProvider>>) -> noli_gateway::router::cooldown::PendingSave {
        let pending = self.inner.save_ordered(cooldown, access);
        let gate = self.gate.lock().take();
        Box::new(move || {
            let result = pending();
            if let Some((entered, release)) = gate {
                entered.send(()).unwrap();
                release.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            }
            result
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_failure_acknowledgement_cannot_overwrite_a_newer_failure_fence() {
    let mut fixture = Fixture::new();
    let durable = Arc::new(DelayedFailureAck { inner: SqliteRoutingState(fixture.store.clone()), gate: Default::default() });
    let model = RouteModel {
        selector: "gpt-6.1-sol".into(), upstream_model: "gpt-6.1-sol".into(), account: fixture.account.id.clone(),
        family: ProviderFamily::OpenAi, channel: Channel::Subscription,
        capabilities: ModelCapabilities { reasoning: true, ..Default::default() }, prefix_pinned: false, max_concurrent: None,
    };
    fixture.router = Arc::new(PolicyRouter::new(RouterConfig::compile(RoutingPolicy::default(), [model]),
        Arc::new(QuotaReader::new(fixture.store.clone())), Arc::new(Prices), durable.clone(), fixture.clock.clone(), 7).unwrap());
    let (entered, waiting) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel();
    *durable.gate.lock() = Some((entered, held));
    fixture.clock.0.store(fixture.base + 1000, Ordering::SeqCst);
    let (router, candidate, at) = (fixture.router.clone(), fixture.candidate(), fixture.base + 1000);
    let older = std::thread::spawn(move || router.observe(&candidate, &AttemptObservation {
        result: AttemptResult::Failed { class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential,
            resets_ms: Some(at + 432_000_000) }, retry_after_ms: None },
        quota: None, affinity: None, ttft_ms: None, latency_ms: None, now_ms: at,
    }));
    waiting.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    fixture.clock.0.store(fixture.base + 3000, Ordering::SeqCst);
    fixture.reject(fixture.base + 3000);
    release.send(()).unwrap(); older.join().unwrap();
    // A third receipt after rollback must retain the newer second receipt's
    // fence, not the older first write's delayed acknowledgement.
    fixture.clock.0.store(fixture.base + 1000, Ordering::SeqCst);
    fixture.reject(fixture.base + 1000);
    let failed_ms = fixture.store.read_blocking(|db| db.query_row(
        "SELECT json_extract(class_json,'$.quota.failed_ms') FROM routing_cooldowns WHERE account_id='original' AND model=''",
        [], |row| row.get::<_, i64>(0),
    ).map_err(|e| StoreError::Database(e.to_string()))).unwrap();
    assert!(failed_ms >= fixture.base + 3000, "an older acknowledgement cannot replace the newer live receipt fence");
    fixture.probe(&fixture.recovered(), fixture.base + 2000, &fixture.account).await;
    assert!(fixture.plan(&CapabilityNeeds::default()).is_err());
    assert!(fixture.router.admit(&fixture.candidate()).is_err());
    fixture.probe(&fixture.recovered(), fixture.base + 4000, &fixture.account).await;
    assert_eq!(fixture.plan(&CapabilityNeeds::default()).unwrap()[0].account, fixture.account.id);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn memory_only_evidence_ordering_survives_new_rejection_and_complete_restart() {
    for (queued, available) in [(false, Some(true)), (true, Some(true)), (false, Some(false)), (true, Some(false)), (false, None), (true, None)] {
        let fixture = Fixture::new();
        let mut evidence = fixture.recovered();
        if let Some(available) = available {
            evidence["rateLimits"]["credits"]["hasCredits"] = json!(available);
            if !available { evidence["rateLimits"]["credits"]["balance"] = json!("0"); }
        } else {
            evidence["rateLimits"]["credits"].as_object_mut().unwrap().remove("hasCredits");
        }
        fixture.probe(&evidence, fixture.base + 1000, &fixture.account).await;
        assert_eq!(fixture.rows(), 0, "there is no prior restriction or retirement watermark");
        if queued {
            let (entered, busy) = std::sync::mpsc::channel();
            let (release, wait) = std::sync::mpsc::channel();
            let store = fixture.store.clone();
            let blocker = std::thread::spawn(move || store.write_blocking(move |_| {
                entered.send(()).unwrap(); wait.recv().unwrap(); Ok(())
            }).unwrap());
            busy.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            let mock = NativeUsage::new(&evidence);
            let (worker, account, at) = (fixture.worker(&mock), fixture.account.clone(), fixture.base + 3000);
            let probe = tokio::spawn(async move { worker.probe(&account, at).await });
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while fixture.store.queue_depth() < 2 { tokio::task::yield_now().await; }
            }).await.unwrap();
            fixture.clock.0.store(fixture.base + 2000, Ordering::SeqCst);
            let (router, candidate, at) = (fixture.router.clone(), fixture.candidate(), fixture.base + 2000);
            let failure = std::thread::spawn(move || router.observe(&candidate, &AttemptObservation {
                result: AttemptResult::Failed { class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential,
                    resets_ms: Some(at + 432_000_000) }, retry_after_ms: None },
                quota: None, affinity: None, ttft_ms: None, latency_ms: None, now_ms: at,
            }));
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while fixture.store.queue_depth() < 3 { tokio::task::yield_now().await; }
            }).await.unwrap();
            assert!(fixture.plan(&CapabilityNeeds::default()).is_err());
            assert!(fixture.router.admit(&fixture.candidate()).is_err());
            release.send(()).unwrap(); blocker.join().unwrap(); failure.join().unwrap();
            probe.await.unwrap().unwrap();
            assert_eq!(mock.calls.load(Ordering::SeqCst), 1);
        } else {
            fixture.probe(&evidence, fixture.base + 3000, &fixture.account).await;
            fixture.clock.0.store(fixture.base + 2000, Ordering::SeqCst);
            fixture.reject(fixture.base + 2000);
        }
        let stamps = fixture.store.read_blocking(|db| db.query_row(
            "SELECT json_extract(c.class_json,'$.quota.failed_ms'),r.observed_ms,r.all_before_ms,r.paid_before_ms FROM routing_cooldowns c JOIN quota_recovery r ON r.account_id=c.account_id WHERE c.account_id='original' AND c.model=''",
            [], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?)),
        ).map_err(|e| StoreError::Database(e.to_string()))).unwrap();
        assert_eq!(stamps, (fixture.base + 3000, fixture.base + 1000, 0, 0),
            "the rejection captures accepted ordering without a heartbeat or invented retirement; queued={queued}, credits={available:?}");
        assert!(fixture.plan(&CapabilityNeeds::default()).is_err());
        assert!(fixture.router.admit(&fixture.candidate()).is_err());
        let Fixture { dir, store, router, clock, account, caller, base } = fixture;
        drop(router); drop(store);
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let router = Fixture::router(store.clone(), clock.clone());
        let fixture = Fixture { dir, store, router, clock, account, caller, base };
        for at in [fixture.base + 2500, fixture.base + 3000] {
            fixture.probe(&fixture.recovered(), at, &fixture.account).await;
            assert_eq!(fixture.rows(), 1, "older/equal proof cannot erase the receipt after reconstruction; queued={queued}, credits={available:?}");
            assert!(fixture.plan(&CapabilityNeeds::default()).is_err());
            assert!(fixture.router.admit(&fixture.candidate()).is_err());
        }
        fixture.probe(&fixture.recovered(), fixture.base + 4000, &fixture.account).await;
        assert_eq!(fixture.rows(), 0);
        assert_eq!(fixture.plan(&CapabilityNeeds::default()).unwrap()[0].account, fixture.account.id);
        assert!(fixture.router.admit(&fixture.candidate()).is_ok(), "strictly newer proof still recovers; queued={queued}, credits={available:?}");
    }
}
