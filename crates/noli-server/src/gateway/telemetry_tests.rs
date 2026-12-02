#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use crate::native_settings::NativeSettingsStore;
use noli_gateway::{
    accounts::AccountState,
    auth::{AccessGrant, AccessProvider, AuthError, AuthHeader, SecretRef, lifecycle::AccountSettings},
    ids::MachineId,
    policy::AccountRule,
    provider::{Channel, DiscoveredModel, ProviderFamily},
    quota::QuotaReader,
    replica::{domains, Domain},
    secrets_sync::seal::{self, MachineKey},
    store::StoreError,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

struct Access;
#[async_trait::async_trait]
impl AccessProvider for Access {
    async fn access(&self, _: &AccountId) -> std::result::Result<AccessGrant, AuthError> {
        Ok(AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Header { name: "x-quota-fixture".parse().unwrap(), value: zeroize::Zeroizing::new("public-fixture".into()) }, expires_ms: None })
    }
    fn invalidate(&self, _: &AccountId) {}
}
struct Settings(Arc<GatewayStore>);
impl AccountSettings for Settings {
    fn rule(&self, id: &AccountId) -> std::result::Result<AccountRule, StoreError> {
        Ok(self.0.policy()?.policy.accounts.remove(id).unwrap_or_default())
    }
    fn put_rule(&self, _: &AccountId, _: AccountRule) -> std::result::Result<(), StoreError> { Ok(()) }
    fn model_count(&self, _: &AccountId) -> std::result::Result<u32, StoreError> { Ok(0) }
    fn quota(&self, _: &AccountId, _: i64) -> std::result::Result<Vec<noli_gateway::quota::ObservedWindow>, StoreError> { Ok(Vec::new()) }
    fn put_models(&self, _: &AccountId, _: Vec<DiscoveredModel>) -> std::result::Result<(), StoreError> { Ok(()) }
}
#[derive(Default)]
struct UpstreamState {
    count: AtomicUsize,
    status: AtomicUsize,
    used_percent: AtomicUsize,
    recovery: std::sync::atomic::AtomicBool,
    entered: Notify,
    release: Notify,
    hold: std::sync::atomic::AtomicBool,
    /// Native quota boundary asserts all leases were persisted before dispatch.
    acknowledgers: Mutex<Vec<(Arc<GatewayStore>, AccountId)>>,
}
// Controlled native quota boundary; these are coordinator regressions, not
// official-client qualification. Every publication still goes through ProbeWorker.
#[derive(Clone)]
struct Upstream { state: Arc<UpstreamState> }
impl Upstream {
    async fn new() -> Self {
        let state = Arc::new(UpstreamState::default());
        state.used_percent.store(20, Ordering::SeqCst);
        Self { state }
    }
    fn count(&self) -> usize { self.state.count.load(Ordering::SeqCst) }
}
#[async_trait::async_trait]
impl noli_gateway::quota::probe::NativeQuotaClient for Upstream {
    async fn quota(&self, _: &noli_gateway::provider::AccountCtx, cancel: &CancellationToken) -> std::result::Result<serde_json::Value, noli_gateway::provider::ProviderError> {
        use noli_gateway::{provider::ProviderError, canonical::ErrorClass};
        let state = &self.state;
        for (store, id) in state.acknowledgers.lock().iter() {
            let id = id.to_string();
            assert!(store.write_blocking(move |db| db.query_row(
                "SELECT EXISTS(SELECT 1 FROM gateway_telemetry WHERE account_id=?1 AND token IS NOT NULL AND reserved_until_ms>0)", [id], |row| row.get::<_, bool>(0)).map_err(|_| StoreError::Closed)).unwrap());
        }
        state.count.fetch_add(1, Ordering::SeqCst);
        state.entered.notify_one();
        if state.hold.load(Ordering::SeqCst) {
            tokio::select! { _ = cancel.cancelled() => return Err(ProviderError::Cancelled), _ = state.release.notified() => {} }
        }
        let status = state.status.load(Ordering::SeqCst);
        if status == 429 || status == 500 {
            return Err(ProviderError::Upstream { class: if status == 429 { ErrorClass::QuotaExhausted { scope: noli_gateway::canonical::QuotaScope::Credential, resets_ms: None } } else { ErrorClass::Transient },
                status: status as u16, retry_after_ms: if status == 429 { Some(600_000) } else { None }, diagnostic: None });
        }
        if state.recovery.load(Ordering::SeqCst) {
            let reset = (crate::reactor::now_ms() + 604_800_000) / 1000;
            return Ok(serde_json::json!({"accountId":"synthetic-account","ordinaryUsageAllowed":true,"rateLimits":{"planType":"plus","primary":{"usedPercent":0,"resetsAt":reset},"credits":{"hasCredits":true,"unlimited":false,"balance":"12"}}}));
        }
        Ok(serde_json::json!({"accountId":"synthetic-account","rateLimits":{"planType":"plus","primary":{"usedPercent":state.used_percent.load(Ordering::SeqCst)},"secondary":null,"credits":{"balance":12,"hasCredits":true}},"access_token":"UNREPLICATED_PUBLIC_CANARY"}))
    }
}
struct Node {
    _dir: tempfile::TempDir,
    id: String,
    store: Arc<GatewayStore>,
    settings: Arc<NativeSettingsStore>,
    replica: Arc<ReplicaService>,
    worker: Arc<Telemetry>,
}
impl Node {
    fn new(id: &str, upstream: &Upstream) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let settings = Arc::new(NativeSettingsStore::open(dir.path(), id.into()).unwrap());
        let replica = Arc::new(ReplicaService::new(store.clone(), settings.clone(), CancellationToken::new(), Weak::new()));
        let probe = Arc::new(ProbeWorker::new(store.clone(), Arc::new(Access), Arc::new(Settings(store.clone())), Arc::new(upstream.clone())).unwrap());
        let worker = Arc::new(Telemetry::new(store.clone(), probe, Arc::downgrade(&replica), None));
        replica.telemetry.set(Arc::downgrade(&worker)).unwrap();
        Self { _dir: dir, id: id.into(), store, settings, replica, worker }
    }
    fn authenticated(id: &str, upstream: &Upstream) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let settings = Arc::new(NativeSettingsStore::open(dir.path(), id.into()).unwrap());
        let replica = Arc::new(ReplicaService::new(store.clone(), settings.clone(), CancellationToken::new(), Weak::new()));
        let vault = Arc::new(crate::gateway::vault::SecretStoreVault::new(Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json")))));
        let auth = Arc::new(AuthService::new(store.clone(), vault.clone(), Arc::new(Settings(store.clone())), MachineId::new(id),
            Arc::new(|_| {}), Arc::new(|_| {}), CancellationToken::new(), Default::default(), super::super::auth::tests::native_host(dir.path(), vault.clone())).unwrap());
        let probe = Arc::new(ProbeWorker::new(store.clone(), auth.accounts.access.clone(), Arc::new(Settings(store.clone())), Arc::new(upstream.clone())).unwrap());
        let worker = Arc::new(Telemetry::new(store.clone(), probe, Arc::downgrade(&replica), Some(auth)));
        replica.telemetry.set(Arc::downgrade(&worker)).unwrap();
        Self { _dir: dir, id: id.into(), store, settings, replica, worker }
    }
    async fn authorize(&self, peer: &Self) {
        self.settings.authorize(peer.id.clone(), peer.settings.identity().await.unwrap(), "fleet".into(), peer.id.clone(), true).await.unwrap();
        self.replica.transaction(|db, membership, _| domains::offer_defaults(db, membership, crate::reactor::now_ms())).await.unwrap();
        self.replica.heard_from(&peer.id).await;
        self.replica.telemetry_peers.lock().insert(peer.id.clone(), Arc::downgrade(&peer.replica));
    }
    fn quota(&self, account: &AccountRecord) -> Vec<noli_gateway::quota::ObservedWindow> { QuotaReader::new(self.store.clone()).windows(&account.id, crate::reactor::now_ms()).unwrap() }
    async fn step(&self, account: &AccountRecord) { self.worker.step(account, crate::reactor::now_ms(), &CancellationToken::new()).await.unwrap(); }
    fn last(&self, account: &AccountRecord) -> Completed {
        let id = account.id.to_string();
        self.store.write_blocking(move |db| {
            let json: String = db.query_row("SELECT result_json FROM gateway_telemetry WHERE account_id=?1", [id], |row| row.get(0)).unwrap();
            Ok(serde_json::from_str(&json).unwrap())
        }).unwrap()
    }
}
fn account(node: &Node, scope: SecretSyncScope) -> AccountRecord {
    let id = AccountId::generate();
    let record = AccountRecord { secret: SecretRef::for_account(&id), id, family: ProviderFamily::OpenAi, channel: Channel::Subscription,
        label: "Metadata fixture".into(), plan: None, state: AccountState::Ready, origin: MachineId::new(&node.id), sync: scope, created_ms: 0, updated_ms: 0 };
    node.store.upsert(record.clone()).unwrap();
    record
}
async fn shared(a: &Node, b: &Node) -> AccountRecord {
    a.authorize(b).await;
    b.authorize(a).await;
    let record = account(a, SecretSyncScope::Fleet);
    b.store.upsert(record.clone()).unwrap();
    // Use the genuine encrypted credential-envelope codec. Its already-applied
    // projection is a fixture; transport requests still enforce native+domain+recipient fences.
    let recipients = BTreeMap::from([(a.id.clone(), MachineKey::generate().unwrap().public()), (b.id.clone(), MachineKey::generate().unwrap().public())]);
    let envelope = seal::seal("fleet", &a.id, Version { epoch: 1, sequence: 1 }, seal::SecretPayload::<()>::Inference { account: &record, material: &noli_gateway::auth::SecretMaterial::NoKey }, &recipients).unwrap();
    for node in [a, b] {
        let json = serde_json::to_string(&envelope).unwrap();
        let id = record.id.to_string();
        node.store.write_blocking(move |db| {
            db.execute("INSERT INTO secret_sync_heads(group_id,account_id,author,seq,envelope_json,installed) VALUES ('fleet',?1,'a',1,?2,1)", params![id, json]).unwrap();
            Ok(())
        }).unwrap();
    }
    record
}

#[tokio::test]
async fn unchanged_telemetry_revision_never_reloads_accounts() {
    let upstream = Upstream::new().await;
    let a = Node::new("a", &upstream);
    let b = Node::new("b", &upstream);
    shared(&a, &b).await;
    let before = a.store.job_counts();
    let revision = a.replica.telemetry_revision("b").await.unwrap();
    assert!(a.store.job_counts().1 > before.1, "positive control: cold revision reads account context");
    let warm = a.store.job_counts();
    for _ in 0..10 { assert_eq!(a.replica.telemetry_revision("b").await.unwrap(), revision); }
    assert_eq!(a.store.job_counts(), warm, "cached revision is memory-only");
    a.store.write(|db| {
        db.execute("INSERT INTO replica_frontier VALUES('b','gateway.usage','a',1)", []).unwrap();
        Ok(())
    }).await.unwrap();
    let receipts = a.store.job_counts();
    assert_eq!(a.replica.telemetry_revision("b").await.unwrap(), revision);
    assert_eq!(a.store.job_counts(), receipts, "receipt bookkeeping is not a telemetry input");
    a.replica.transaction(|db, membership, _| domains::set_grant(db, membership, "b", Domain::Secrets, false, 1)).await.unwrap();
    let revoked = a.store.job_counts();
    assert_eq!(a.replica.telemetry_revision("b").await.unwrap(), "");
    assert!(a.store.job_counts().1 > revoked.1, "changed authorization must invalidate the cached revision");
    assert_eq!(upstream.count(), 0);
}
// Exercise the same account-locking AccessProvider as installed servers. The
// encrypted head remains a fixture projection; no live credentials are used.
async fn shared_credentials(nodes: &[&Node], record: &AccountRecord, sequence: u64) {
    use noli_gateway::auth::{OAuthTokenSet, SecretMaterial};
    let material = SecretMaterial::OAuth(OAuthTokenSet { scopes: Default::default(), access: zeroize::Zeroizing::new(format!("public-quota-fixture-{sequence}")), refresh: None,
    expires_ms: i64::MAX, id_token: None,
    extra: BTreeMap::from([("account_id".into(), "public-fixture-account".into())]), });
    let recipients = nodes.iter().map(|node| (node.id.clone(), MachineKey::generate().unwrap().public())).collect();
    let envelope = seal::seal("fleet", record.origin.as_str(), Version { epoch: 1, sequence }, seal::SecretPayload::<()>::Inference { account: record, material: &material }, &recipients).unwrap();
    let sequence = i64::try_from(sequence).unwrap();
    for node in nodes {
        let auth = node.worker.auth.as_ref().unwrap();
        let _guard = auth.accounts.access.lock_account(&record.id).await;
        auth.accounts.vault.put(&record.secret, &material).await.unwrap();
        auth.accounts.access.replaced(&record.id);
        let json = serde_json::to_string(&envelope).unwrap();
        let id = record.id.to_string();
        node.store.write_blocking(move |db| {
            db.execute("UPDATE secret_sync_heads SET seq=?2,envelope_json=?3,installed=1 WHERE group_id='fleet' AND account_id=?1", params![id, sequence, json]).unwrap();
            Ok(())
        }).unwrap();
    }
}
// Advance only fixture deadlines, not provider I/O timers or the wall clock.
// Keep an expired monotonic entry: deleting it would hide the production bug.
async fn expire_shared_cooldown(owner: &Node, nodes: &[&Node], record: &AccountRecord) {
    let mut value = owner.last(record);
    value.completed_ms = crate::reactor::now_ms() - INTERVAL_MS - 100;
    value.next_probe_ms = value.completed_ms + INTERVAL_MS;
    let context = owner.replica.telemetry_context(record.id.clone()).await.unwrap();
    value.signature = owner.replica.telemetry_sign(context.clone(), record.id.clone(), value.signable(&context, &record.id).unwrap()).await.unwrap();
    for node in nodes {
        let id = record.id.to_string();
        node.worker.state.lock().cooldowns.insert(id.clone(), (value.token.clone(), Instant::now() - Duration::from_millis(1)));
        node.worker.state.lock().deadlines.remove(record.id.as_str());
        let json = serde_json::to_string(&value).unwrap();
        let next = value.next_probe_ms;
        node.store.write_blocking(move |db| {
            db.execute("UPDATE gateway_telemetry SET result_json=?2,next_probe_ms=?3 WHERE account_id=?1", params![id, json, next]).unwrap();
            Ok(())
        }).unwrap();
    }
}
async fn bounded_step(node: &Node, record: &AccountRecord) {
    // Real mesh requests arrive after the coordinator captures this timestamp.
    // Ten milliseconds makes that ordering deterministic on fast loopback too.
    let now = crate::reactor::now_ms() - 10;
    tokio::time::timeout(Duration::from_secs(5), node.worker.step(record, now, &CancellationToken::new())).await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authenticated_peers_continue_after_expired_cooldown_credential_replacement_and_reconnect() {
    let upstream = Upstream::new().await;
    let a = Node::authenticated("a", &upstream); let b = Node::authenticated("b", &upstream);
    let record = shared(&a, &b).await;
    shared_credentials(&[&a, &b], &record, 1).await;
    upstream.state.acknowledgers.lock().extend([(a.store.clone(), record.id.clone()), (b.store.clone(), record.id.clone())]);
    bounded_step(&a, &record).await; bounded_step(&b, &record).await;
    assert_eq!(upstream.count(), 1);
    assert_eq!(a.quota(&record), b.quota(&record));
    let first = a.last(&record);
    bounded_step(&a, &record).await;
    assert_eq!(upstream.count(), 1, "live cooldown still prevents duplicate GETs");

    expire_shared_cooldown(&a, &[&a, &b], &record).await;
    upstream.state.used_percent.store(40, Ordering::SeqCst);
    bounded_step(&a, &record).await;
    assert_eq!(upstream.count(), 2, "an expired peer cooldown cannot advertise a new moving deadline");
    assert_ne!(a.last(&record).token, first.token);
    assert_eq!(a.quota(&record)[0].window.used_bp, Some(4000));
    assert_eq!(a.quota(&record), b.quota(&record));

    expire_shared_cooldown(&a, &[&a, &b], &record).await;
    shared_credentials(&[&a, &b], &record, 2).await;
    upstream.state.used_percent.store(60, Ordering::SeqCst);
    bounded_step(&a, &record).await;
    assert_eq!(upstream.count(), 3);
    assert_eq!(a.last(&record).generation.as_ref().unwrap().version.sequence, 2);
    assert_eq!(b.last(&record).generation, a.last(&record).generation);
    assert_eq!(a.quota(&record)[0].window.used_bp, Some(6000));
    assert_eq!(a.quota(&record), b.quota(&record));

    expire_shared_cooldown(&a, &[&a, &b], &record).await;
    a.replica.telemetry_peers.lock().clear(); b.replica.telemetry_peers.lock().clear();
    a.worker.state.lock().missing.insert("b".into(), Instant::now() - Duration::from_millis(LEASE_MS as u64 + 1));
    upstream.state.acknowledgers.lock().retain(|(store, _)| Arc::ptr_eq(store, &a.store));
    upstream.state.used_percent.store(70, Ordering::SeqCst);
    bounded_step(&a, &record).await;
    assert_eq!(upstream.count(), 4, "continuous unreachability permits one component's refresh");
    assert_eq!(b.quota(&record)[0].window.used_bp, Some(6000));
    a.replica.telemetry_peers.lock().insert("b".into(), Arc::downgrade(&b.replica));
    b.replica.telemetry_peers.lock().insert("a".into(), Arc::downgrade(&a.replica));
    bounded_step(&b, &record).await;
    assert_eq!(upstream.count(), 4, "reconnect adopts current results without bypassing their cooldown");
    assert_eq!(a.quota(&record), b.quota(&record));
    expire_shared_cooldown(&a, &[&a, &b], &record).await;
    upstream.state.acknowledgers.lock().push((b.store.clone(), record.id.clone()));
    upstream.state.used_percent.store(80, Ordering::SeqCst);
    bounded_step(&a, &record).await;
    assert_eq!(upstream.count(), 5, "rejoined peers continue negotiating subsequent refreshes");
    assert_eq!(a.quota(&record)[0].window.used_bp, Some(8000));
    assert_eq!(a.quota(&record), b.quota(&record));
    assert!(!serde_json::to_string(&b.last(&record)).unwrap().contains("UNREPLICATED_PUBLIC_CANARY"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expired_cooldown_reply_does_not_move_forward_with_responder_clock() {
    let upstream = Upstream::new().await;
    let a = Node::authenticated("a", &upstream); let b = Node::authenticated("b", &upstream);
    let record = shared(&a, &b).await;
    shared_credentials(&[&a, &b], &record, 1).await;
    bounded_step(&a, &record).await;
    expire_shared_cooldown(&a, &[&a, &b], &record).await;
    let context = b.replica.telemetry_context(record.id.clone()).await.unwrap();
    let coordinator_now = crate::reactor::now_ms();
    let reply = b.worker.local(&record, &context, Action::Inspect {}, coordinator_now + 25).await.unwrap();
    assert!(reply.next_probe_ms <= coordinator_now, "expired cooldown must not become the responder's later wall-clock now");
    assert_eq!(upstream.count(), 1);
}

// Opt-in smoke drives actual periodic worker loops and real HTTP listeners.
// Only fixture cooldowns expire early; the ten-second worker interval is real.
#[tokio::test]
#[ignore = "explicit authenticated periodic-loop synthetic native quota smoke"]
async fn authenticated_periodic_telemetry_native_boundary_smoke() {
    let upstream = Upstream::new().await;
    let a = Node::authenticated("a", &upstream); let b = Node::authenticated("b", &upstream);
    let record = shared(&a, &b).await;
    shared_credentials(&[&a, &b], &record, 1).await;
    upstream.state.acknowledgers.lock().extend([(a.store.clone(), record.id.clone()), (b.store.clone(), record.id.clone())]);
    let stop = CancellationToken::new();
    let running_a = tokio::spawn(a.worker.clone().run(stop.child_token()));
    let running_b = tokio::spawn(b.worker.clone().run(stop.child_token()));
    let mut tokens = BTreeSet::new();
    for expected in 1..=3 {
        tokio::time::timeout(Duration::from_secs(15), async {
            while upstream.count() < expected { upstream.state.entered.notified().await; }
        }).await.unwrap_or_else(|_| panic!("periodic cycle {expected}: observed {} upstream GETs", upstream.count()));
        let turn_a = a.worker.turn.lock().await;
        let turn_b = b.worker.turn.lock().await;
        assert_eq!(upstream.count(), expected);
        let completed = a.last(&record);
        assert_eq!(completed.token, b.last(&record).token);
        assert_eq!(completed.generation.as_ref().unwrap().version.sequence, if expected == 3 { 2 } else { 1 });
        assert_eq!(a.quota(&record)[0].window.used_bp, Some((expected as u32) * 2000));
        assert_eq!(a.quota(&record), b.quota(&record));
        assert!(tokens.insert(completed.token));
        if expected == 3 { stop.cancel(); break; }
        expire_shared_cooldown(&a, &[&a, &b], &record).await;
        if expected == 2 { shared_credentials(&[&a, &b], &record, 2).await; }
        upstream.state.used_percent.store((expected + 1) * 20, Ordering::SeqCst);
        // Let the actual next scheduler tick perform the next refresh.
        drop(turn_b); drop(turn_a);
    }
    tokio::time::timeout(Duration::from_secs(5), async { running_a.await.unwrap(); running_b.await.unwrap(); }).await.unwrap();
    assert_eq!(upstream.count(), 3);
    assert_eq!(tokens.len(), 3);
    assert!(!serde_json::to_string(&b.last(&record)).unwrap().contains("UNREPLICATED_PUBLIC_CANARY"));
    println!("TELEMETRY_CONTINUATION_SMOKE_OK: upstream_gets=3 completed_generations=1,1,2 shared_quota_bp=6000 distinct_tokens=3 authenticated_locks=true");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_peers_agree_before_exactly_one_upstream_get_and_share_tier_credits() {
    let upstream = Upstream::new().await;
    let a = Node::new("a", &upstream);
    let b = Node::new("b", &upstream);
    let record = shared(&a, &b).await;
    upstream.state.acknowledgers.lock().extend([(a.store.clone(), record.id.clone()), (b.store.clone(), record.id.clone())]);
    tokio::join!(a.step(&record), b.step(&record));
    b.step(&record).await;
    assert_eq!(upstream.count(), 1);
    assert_eq!(a.quota(&record)[0].window.used_bp, Some(2000));
    assert_eq!(b.quota(&record), a.quota(&record));
    assert_eq!(b.store.get(&record.id).unwrap().plan.as_deref(), Some("plus"));
    assert_eq!(QuotaReader::new(b.store.clone()).credits(&record.id, crate::reactor::now_ms()).unwrap()[0].credit.balance, Some(12.0));
    assert!(!serde_json::to_string(&b.last(&record)).unwrap().contains("UNREPLICATED_PUBLIC_CANARY"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn known_cooldown_skips_peer_inspection_and_unchanged_application() {
    let upstream = Upstream::new().await;
    let a = Node::new("a", &upstream); let b = Node::new("b", &upstream);
    let record = shared(&a, &b).await;
    a.step(&record).await;
    assert_eq!(upstream.count(), 1);
    let before = a.quota(&record);
    let signature = a.last(&record).signature;
    let content = a.replica.telemetry_revision("b").await.unwrap();
    a.replica.telemetry_peers.lock().clear();
    let jobs = a.replica.db_jobs.load(Ordering::Relaxed);
    for _ in 0..5 { a.step(&record).await; }
    assert_eq!(a.replica.db_jobs.load(Ordering::Relaxed), jobs, "live account deadline requires no database jobs");
    assert!(!a.worker.state.lock().missing.contains_key("b"), "unchanged live cooldown cannot contact peers");
    assert_eq!(upstream.count(), 1);
    assert_eq!(a.quota(&record), before);
    assert_eq!(a.last(&record).signature, signature, "same signed result must not be republished");
    assert_eq!(a.replica.telemetry_revision("b").await.unwrap(), content, "clock-only steps do not change wire revision");
    expire_shared_cooldown(&a, &[&a, &b], &record).await;
    a.step(&record).await;
    assert!(a.worker.state.lock().missing.contains_key("b"), "expired cooldown uses real peer agreement");
    assert_eq!(upstream.count(), 1, "new unreachability still vetoes probing");
    a.replica.telemetry_peers.lock().insert("b".into(), Arc::downgrade(&b.replica));
    a.step(&record).await;
    assert_eq!(upstream.count(), 2, "normal independent provider refresh remains enabled");
    assert_ne!(a.last(&record).signature, signature, "new signed sample refreshes local freshness");
    assert_eq!(a.replica.telemetry_revision("b").await.unwrap(), content,
        "same provider content with new token/timestamp is not a peer update");
    assert_eq!(a.quota(&record), b.quota(&record));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_mutation_cannot_interrupt_read_only_telemetry_watch_metadata() {
    let upstream = Upstream::new().await;
    let a = Node::authenticated("a", &upstream);
    let b = Node::authenticated("b", &upstream);
    let record = shared(&a, &b).await;
    shared_credentials(&[&a, &b], &record, 1).await;
    a.step(&record).await;
    assert_eq!(upstream.count(), 1);
    let expected = a.replica.telemetry_revision("b").await.unwrap();
    assert!(!expected.is_empty(), "the positive watch revision contains a real signed provider result");
    let quota = a.quota(&record);
    let context = b.replica.telemetry_context(record.id.clone()).await.unwrap();
    let session = b.replica.telemetry_pin("a", record.id.clone(), context.generation.clone()).await.unwrap();
    let completed = a.last(&record);
    assert!(
        completed.has_recovery(),
        "the positive peer read must preserve a native-signed provider result"
    );
    let signed = serde_json::to_value(&completed).unwrap();
    let mut unsupported = request(&record, &context, Action::InspectRecovery {});
    unsupported.account_telemetry = 2;
    assert!(
        matches!(
            b.worker.send("a", &session, unsupported).await,
            Err(Failure::Other {
                class: noli_ui_api::ErrorClass::Input,
                ..
            })
        ),
        "unsupported versions remain rejected"
    );
    let auth = a.worker.auth.as_ref().unwrap();
    let guard = auth.accounts.access.lock_account(&record.id).await;
    let revision = a.store.revision();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), a.replica.telemetry_revision("b"))
            .await
            .unwrap()
            .unwrap(),
        expected,
        "a credential mutation cannot tear down the metadata watch"
    );
    assert_eq!(
        a.store.revision(),
        revision,
        "reading watch metadata commits nothing"
    );
    let peer_read = b
        .worker
        .send(
            "a",
            &session,
            request(&record, &context, Action::InspectRecovery {}),
        )
        .await
        .unwrap();
    assert!(
        !peer_read.acknowledged,
        "a pure peer inspection cannot publish quota through received"
    );
    assert_eq!(serde_json::to_value(peer_read.result).unwrap(), signed);
    let local_read = a
        .replica
        .telemetry_local(
            record.id.clone(),
            encode(&request(&record, &context, Action::InspectRecovery {})).unwrap(),
            crate::reactor::now_ms(),
        )
        .await
        .unwrap();
    let local_read = decode_reply(local_read).unwrap();
    assert!(!local_read.acknowledged);
    assert_eq!(
        serde_json::to_value(local_read.result).unwrap(),
        signed,
        "the coordinator can read its exact signed completion while a credential mutation owns the permit"
    );
    let mut malformed_inspect = encode(&request(&record, &context, Action::Inspect {})).unwrap();
    malformed_inspect.0["action"]["unexpected"] = serde_json::json!(true);
    assert!(
        matches!(
            a.replica.exchange(b.id.clone(), malformed_inspect).await,
            Err(Failure::Other {
                class: noli_ui_api::ErrorClass::Input,
                ..
            })
        ),
        "capability inspection also rejects unknown fields inside its empty action"
    );
    for boundary in ["root", "action", "generation", "size"] {
        let mut malformed =
            encode(&request(&record, &context, Action::InspectRecovery {})).unwrap();
        match boundary {
            "root" => malformed.0["unexpected"] = serde_json::json!(true),
            "action" => malformed.0["action"]["unexpected"] = serde_json::json!(true),
            "generation" => malformed.0["generation"] = serde_json::Value::Null,
            "size" => malformed.0["unexpected"] = serde_json::json!("x".repeat(MAX_PAYLOAD)),
            _ => unreachable!(),
        }
        // Exercise the receiving endpoint, not the sender's head precheck.
        assert!(
            matches!(
                a.replica.exchange(b.id.clone(), malformed).await,
                Err(Failure::Other {
                    class: noli_ui_api::ErrorClass::Input,
                    ..
                })
            ),
            "raw read classification never admits a malformed or stale request: {boundary}"
        );
    }
    assert!(
        matches!(
            b.worker
                .send(
                    "a",
                    &session,
                    request(&record, &context, Action::Inspect {})
                )
                .await,
            Err(Failure::Other {
                class: noli_ui_api::ErrorClass::Unavailable,
                ..
            })
        ),
        "Inspect still requires the executing credential permit for its capability write"
    );
    assert_eq!(
        a.store.revision(),
        revision,
        "pure reads, invalid requests and refused writes commit nothing"
    );
    assert_eq!(a.quota(&record), quota);
    assert_eq!(upstream.count(), 1);
    drop(guard);
    assert!(
        b.worker
            .shares("a", &session, "a", &record, &context)
            .await
            .unwrap(),
        "the same capability write succeeds after releasing the credential permit"
    );
    a.replica.telemetry_with(record.id.clone(), |_, db, _, record, _| {
        assert_eq!(db.execute("UPDATE gateway_telemetry_capabilities SET binding='obsolete-fixture-binding' WHERE account_id=?1 AND peer=?2", params![record.id.as_str(), "b"]).map_err(storage)?, 1);
        Ok(())
    }).await.unwrap();
    let guard = auth.accounts.access.lock_account(&record.id).await;
    let revision = a.store.revision();
    assert!(
        matches!(
            b.worker
                .send(
                    "a",
                    &session,
                    request(&record, &context, Action::InspectRecovery {})
                )
                .await,
            Err(Failure::Other {
                class: noli_ui_api::ErrorClass::Input,
                ..
            })
        ),
        "a read-only inspection requires the current durable peer binding, not merely an existing capability row"
    );
    assert_eq!(a.store.revision(), revision);

    let mut policy = a.store.policy().unwrap();
    policy.policy.accounts.entry(record.id.clone()).or_default().enabled = false;
    a.store.set_policy(policy.revision, policy.policy).unwrap();
    // If disabled catch-up attempts any peer RPC, the missing transport fails.
    a.replica.telemetry_peers.lock().clear();
    let revision = a.store.revision();
    tokio::time::timeout(Duration::from_secs(2), a.replica.telemetry_catchup("b")).await.unwrap().unwrap();
    assert!(a.replica.telemetry_revision("b").await.unwrap().is_empty());
    assert_eq!(a.quota(&record), quota, "disabled metadata reads cannot alter quota");
    assert_eq!(upstream.count(), 1, "disabled catch-up never probes the provider");
    assert_eq!(a.store.revision(), revision, "disabled catch-up performs no writer mutation");
    assert!(matches!(a.replica.telemetry_with(record.id.clone(), |_, _, _, _, _| Ok(())).await,
        Err(Failure::Other { code: "gateway.telemetry_unavailable", .. })),
        "the executing mutation helper still refuses a held credential permit");
    drop(guard);
    a.replica.telemetry_with(record.id.clone(), |_, _, _, _, _| Ok(())).await.unwrap();

    let mut policy = a.store.policy().unwrap();
    policy.policy.accounts.entry(record.id.clone()).or_default().enabled = true;
    a.store.set_policy(policy.revision, policy.policy).unwrap();
    a.replica.telemetry_peers.lock().insert("b".into(), Arc::downgrade(&b.replica));
    b.worker.state.lock().shares.clear();
    assert!(b.worker.shares("a", &session, "a", &record, &context).await.unwrap());
    assert_eq!(a.replica.telemetry_revision("b").await.unwrap(), expected);
    assert_eq!(upstream.count(), 1, "re-enabling metadata does not create another provider probe");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_telemetry_admission_skips_queued_callback() {
    let upstream = Upstream::new().await;
    let a = Node::new("a", &upstream);
    let record = account(&a, SecretSyncScope::Fleet);
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let store = a.store.clone();
    let writer = tokio::spawn(async move {
        store.write(move |_| { entered.send(()).unwrap(); blocked.recv().unwrap(); Ok(()) }).await.unwrap();
    });
    waiting.await.unwrap();
    let called = Arc::new(AtomicUsize::new(0));
    let count = called.clone();
    let replica = a.replica.clone();
    let pending = tokio::spawn(async move {
        replica.telemetry_with(record.id, move |_, _, _, _, _| { count.fetch_add(1, Ordering::Relaxed); Ok(()) }).await
    });
    // The job waits in the writer queue without holding native settings.
    tokio::time::timeout(Duration::from_secs(2), async {
        while a.store.queue_depth() < 2 { tokio::task::yield_now().await; }
    }).await.unwrap();
    assert!(a.settings.state.try_lock().is_ok(), "a queued telemetry write must not hold native settings");
    pending.abort();
    assert!(pending.await.unwrap_err().is_cancelled());
    release.send(()).unwrap();
    writer.await.unwrap();
    a.store.write(|_| Ok(())).await.unwrap();
    assert_eq!(called.load(Ordering::Relaxed), 0, "cancelled RPC must not run after the writer becomes free");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revoke_drains_queued_telemetry_apply_without_blocking_settings_reads() {
    use noli_gateway::quota::{QuotaObservation, QuotaWindow};
    let upstream = Upstream::new().await;
    let a = Node::new("a", &upstream);
    let b = Node::new("b", &upstream);
    a.authorize(&b).await;
    let record = account(&a, SecretSyncScope::Fleet);
    // Occupy the writer so the authorized quota write waits in its queue.
    let (entered, writer_busy) = std::sync::mpsc::channel();
    let (release, blocked) = std::sync::mpsc::channel::<()>();
    let store = a.store.clone();
    let blocker = std::thread::spawn(move || {
        store.write_blocking(move |_| { entered.send(()).unwrap(); blocked.recv().unwrap(); Ok(()) }).unwrap();
    });
    writer_busy.recv().unwrap();
    let now = crate::reactor::now_ms();
    let snapshot = ProbeSnapshot { observation: QuotaObservation {
        windows: vec![QuotaWindow { window: "5h".into(), used_bp: Some(1_000), resets_ms: Some(now + 3_600_000), limit_window_seconds: None }],
        credits: Vec::new(), retry_after_ms: None, observed_ms: now, source: QuotaSource::Probe,
        unified: None,
    }, plan: None, absent_windows: Vec::new(), recovery: None, model_windows_complete: false };
    let (replica, probe, id) = (a.replica.clone(), a.worker.probe.clone(), record.id.clone());
    let apply = tokio::spawn(async move { replica.telemetry_apply_as(id, None, "a".into(), probe, snapshot, false).await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while a.store.queue_depth() < 2 { tokio::task::yield_now().await; }
    }).await.unwrap();
    let settings = a.settings.clone();
    let mut revoke = tokio::spawn(async move { settings.revoke("b").await });
    assert!(tokio::time::timeout(Duration::from_millis(200), &mut revoke).await.is_err(),
        "revoke returns only after the authorized apply commits");
    // The drain holds no settings lock: unrelated settings reads stay prompt.
    for _ in 0..3 {
        tokio::time::timeout(Duration::from_millis(500), a.settings.status()).await
            .expect("settings reads must not wait behind a revoke drain");
        assert!(a.settings.state.try_lock().is_ok());
    }
    assert!(!revoke.is_finished());
    release.send(()).unwrap();
    blocker.join().unwrap();
    tokio::time::timeout(Duration::from_secs(2), apply).await.unwrap().unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(2), revoke).await.unwrap().unwrap().unwrap();
    assert_eq!(a.quota(&record).len(), 1, "the apply authorized before revoke committed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn caller_abort_discards_queued_authenticated_telemetry_apply_and_signature() {
    use noli_gateway::quota::{QuotaObservation, QuotaWindow};
    let upstream = Upstream::new().await;
    let a = Node::authenticated("a", &upstream);
    let b = Node::authenticated("b", &upstream);
    let record = shared(&a, &b).await;
    shared_credentials(&[&a, &b], &record, 2).await;
    let context = a.replica.telemetry_context(record.id.clone()).await.unwrap();
    assert!(context.generation.is_some(), "exercise actual shared credential admission");
    let now = crate::reactor::now_ms();
    let mut result = Completed {
        generation: context.generation.clone(), owner: context.local.clone(),
        token: "caller-abort-result".into(), completed_ms: now,
        next_probe_ms: now + INTERVAL_MS,
        snapshot: Some(ProbeSnapshot { observation: QuotaObservation {
            windows: vec![QuotaWindow { window: "5h".into(), used_bp: Some(1_000),
                resets_ms: Some(now + 3_600_000), limit_window_seconds: None }],
            credits: Vec::new(), retry_after_ms: None, observed_ms: now, source: QuotaSource::Probe,
            unified: None,
        }, plan: Some("plus".into()), absent_windows: Vec::new(), recovery: None, model_windows_complete: false }),
        signature: String::new(),
    };
    result.signature = a.replica.telemetry_sign(context.clone(), record.id.clone(),
        result.signable(&context, &record.id).unwrap()).await.unwrap();
    result.verify(&context, &record.id).unwrap();
    assert!(a.quota(&record).is_empty());
    assert!(a.store.get(&record.id).unwrap().plan.is_none());
    assert!(!a.worker.state.lock().applied.contains_key(record.id.as_str()));
    let revision = a.store.account_revision();

    // Occupy the actual writer before applying a valid signed result. Abort
    // the enclosing apply future only after its quota mutation is queued.
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let store = a.store.clone();
    let writer = tokio::spawn(async move {
        store.write(move |_| { entered.send(()).unwrap(); blocked.recv().unwrap(); Ok(()) }).await.unwrap();
    });
    waiting.await.unwrap();
    let (worker, pending_record, pending_context, pending_result) =
        (a.worker.clone(), record.clone(), context.clone(), result.clone());
    let apply = tokio::spawn(async move {
        worker.apply(&pending_record, &pending_context, &pending_result).await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while a.store.queue_depth() < 2 { tokio::task::yield_now().await; }
    }).await.expect("authenticated apply must reach the blocked writer");
    assert!(a.settings.state.try_lock().is_ok(), "queued application must not hold native settings");
    apply.abort();
    assert!(apply.await.unwrap_err().is_cancelled());
    release.send(()).unwrap();
    writer.await.unwrap();
    a.store.write(|_| Ok(())).await.unwrap();

    assert!(a.quota(&record).is_empty(), "aborted queued quota must not commit");
    assert!(a.store.get(&record.id).unwrap().plan.is_none(), "aborted result must not change the account plan");
    assert_eq!(a.store.account_revision(), revision, "aborted application must not publish an account-view revision");
    assert!(!a.worker.state.lock().applied.contains_key(record.id.as_str()), "aborted result signature must remain unapplied");
    assert_eq!(upstream.count(), 0, "applying telemetry never dispatches provider HTTP");

    // The identical signed result is a positive control: cancellation, not
    // invalid credentials, membership, generation or signature, blocked it.
    a.worker.apply(&record, &context, &result).await.unwrap();
    let quota = a.quota(&record);
    assert_eq!(quota.len(), 1);
    assert_eq!(quota[0].window.used_bp, Some(1_000));
    assert_eq!(a.store.get(&record.id).unwrap().plan.as_deref(), Some("plus"));
    assert!(a.store.account_revision() > revision);
    assert_eq!(a.worker.state.lock().applied.get(record.id.as_str()), Some(&result.signature));
    assert_eq!(upstream.count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn telemetry_watch_revision_and_reconnect_catchup_are_private_and_revocation_fenced() {
    let upstream = Upstream::new().await;
    let a = Node::new("a", &upstream); let b = Node::new("b", &upstream);
    let record = shared(&a, &b).await;
    a.step(&record).await;
    let initial = a.replica.telemetry_revision("b").await.unwrap();
    let private = account(&a, SecretSyncScope::ThisMachine);
    a.step(&private).await;
    assert_eq!(a.replica.telemetry_revision("b").await.unwrap(), initial);
    assert!(!initial.contains(private.id.as_str()), "private account id never enters peer revision");
    expire_shared_cooldown(&a, &[&a, &b], &record).await;
    a.replica.telemetry_peers.lock().clear();
    a.worker.state.lock().missing.insert("b".into(), Instant::now() - Duration::from_millis(LEASE_MS as u64 + 1));
    upstream.state.used_percent.store(70, Ordering::SeqCst);
    a.step(&record).await;
    assert_eq!(b.quota(&record)[0].window.used_bp, Some(2000));
    a.replica.telemetry_peers.lock().insert("b".into(), Arc::downgrade(&b.replica));
    let changed = a.replica.telemetry_revision("b").await.unwrap();
    assert_ne!(changed, initial, "new provider content is a new revision");
    b.replica.telemetry_catchup("a").await.unwrap();
    assert_eq!(b.quota(&record)[0].window.used_bp, Some(7000));
    assert_eq!(a.quota(&record), b.quota(&record));
    a.settings.revoke("b").await.unwrap();
    assert!(a.replica.telemetry_revision("b").await.unwrap().is_empty());
    assert!(b.replica.telemetry_catchup("a").await.is_err(), "revoked transport cannot serve cached telemetry");
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn solo_fleet_and_host_only_probe_locally_but_private_never_enters_mesh() {
    let upstream = Upstream::new().await;
    let a = Node::new("a", &upstream);
    let fleet = account(&a, SecretSyncScope::Fleet);
    a.step(&fleet).await;
    let private = account(&a, SecretSyncScope::ThisMachine);
    a.step(&private).await;
    a.step(&private).await;
    assert_eq!(upstream.count(), 2);
    let b = Node::new("b", &upstream);
    a.authorize(&b).await;
    b.authorize(&a).await;
    b.store.upsert(private.clone()).unwrap();
    let context = Context { group: "fleet".into(), local: "b".into(), generation: None, peers: BTreeMap::new(), keys: BTreeMap::new() };
    assert!(a.replica.exchange("b".into(), encode(&request(&private, &context, Action::Inspect {})).unwrap()).await.is_err());
    assert!(b.worker.step(&private, crate::reactor::now_ms(), &CancellationToken::new()).await.is_err());
    assert!(b.quota(&private).is_empty());
    assert_eq!(upstream.count(), 2);
}
/// With Claude usage checks off, a week of 10 s telemetry ticks over idle
/// Claude subscriptions sends no `/api/oauth/usage` or profile request and
/// records nothing, while a Codex subscription on the same node is still probed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_subscriptions_with_usage_checks_off_are_never_probed_over_a_simulated_idle_week() {
    let upstream = Upstream::new().await;
    let a = Node::new("a", &upstream);
    polling(&a, false);
    let claude = [SecretSyncScope::ThisMachine, SecretSyncScope::Fleet].map(|scope| {
        let mut record = account(&a, scope);
        record.family = ProviderFamily::Anthropic;
        a.store.upsert(record.clone()).unwrap();
        record
    });
    let start = crate::reactor::now_ms();
    for tick in 0..7 * 24 * 360 {
        for record in &claude {
            a.worker.step(record, start + tick * 10_000, &CancellationToken::new()).await.unwrap();
        }
    }
    assert_eq!(upstream.count(), 0, "no usage or profile request for Claude");
    for record in &claude {
        assert!(a.quota(record).is_empty());
        assert!(!a.worker.enabled(record).unwrap());
    }
    let codex = account(&a, SecretSyncScope::ThisMachine);
    a.step(&codex).await;
    assert_eq!(upstream.count(), 1, "positive control: the same worker probes Codex");
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_only_replacement_discards_old_generation_and_probes_current_after_reservation() {
    use noli_gateway::auth::{OAuthTokenSet, SecretMaterial};
    let upstream = Upstream::new().await;
    upstream.state.hold.store(true, Ordering::SeqCst);
    let a = Node::authenticated("a", &upstream);
    let record = account(&a, SecretSyncScope::ThisMachine);
    let auth = a.worker.auth.as_ref().unwrap();
    let material = SecretMaterial::OAuth(OAuthTokenSet { scopes: Default::default(), access: zeroize::Zeroizing::new("public-quota-fixture".into()), refresh: None,
    expires_ms: i64::MAX, id_token: None,
    extra: BTreeMap::from([("account_id".into(), "public-fixture-account".into())]), });
    auth.accounts.vault.put(&record.secret, &material).await.unwrap();
    upstream.state.acknowledgers.lock().push((a.store.clone(), record.id.clone()));
    let worker = a.worker.clone(); let pending = record.clone();
    let running = tokio::spawn(async move { worker.step(&pending, crate::reactor::now_ms(), &CancellationToken::new()).await });
    tokio::time::timeout(Duration::from_secs(5), upstream.state.entered.notified()).await.unwrap();
    {
        let _guard = auth.accounts.access.lock_account(&record.id).await;
        let before = auth.accounts.access.generation(&record.id);
        auth.accounts.vault.put(&record.secret, &material).await.unwrap();
        auth.accounts.access.replaced(&record.id);
        assert_ne!(auth.accounts.access.generation(&record.id), before);
    }
    upstream.state.release.notify_one();
    running.await.unwrap().unwrap();
    assert_eq!(upstream.count(), 1);
    assert!(a.quota(&record).is_empty());
    assert!(QuotaReader::new(a.store.clone()).credits(&record.id, crate::reactor::now_ms()).unwrap().is_empty());
    assert!(a.store.get(&record.id).unwrap().plan.is_none());
    let id = record.id.to_string();
    let (result, reserved, next): (Option<String>, i64, i64) = a.store.write_blocking(move |db| {
        db.query_row("SELECT result_json,reserved_until_ms,next_probe_ms FROM gateway_telemetry WHERE account_id=?1", [id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).map_err(|_| StoreError::Closed)
    }).unwrap();
    assert!(result.is_none(), "replaced credentials cannot persist the old completion");
    assert!(reserved > crate::reactor::now_ms());
    assert_eq!(next, 0, "discarded results cannot establish a completion cooldown");
    a.step(&record).await;
    assert_eq!(upstream.count(), 1, "replacement does not bypass the existing reservation");
    expire_reservations(&a, &record);
    upstream.state.hold.store(false, Ordering::SeqCst);
    a.step(&record).await;
    assert_eq!(upstream.count(), 2);
    assert_eq!(a.quota(&record)[0].window.used_bp, Some(2000));
    assert_eq!(QuotaReader::new(a.store.clone()).credits(&record.id, crate::reactor::now_ms()).unwrap()[0].credit.balance, Some(12.0));
    assert_eq!(a.store.get(&record.id).unwrap().plan.as_deref(), Some("plus"));
    assert!(a.last(&record).snapshot.is_some());
    assert!(a.last(&record).generation.is_none(), "local generations never enter the signed mesh schema");
    a.step(&record).await;
    assert_eq!(upstream.count(), 2, "current completion retains its normal probe cooldown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dead_owner_requires_continuous_unreachability_and_expired_reservation_before_failover() {
    let upstream = Upstream::new().await;
    let a = Node::new("a", &upstream);
    let b = Node::new("b", &upstream);
    let record = shared(&a, &b).await;
    let context = a
        .replica
        .telemetry_context(record.id.clone())
        .await
        .unwrap();
    let action = Action::Reserve {
        owner: "a".into(),
        token: uuid::Uuid::new_v4().to_string(),
        participants: BTreeSet::from(["a".into(), "b".into()]),
    };
    assert!(
        a.worker
            .local(&record, &context, action.clone(), crate::reactor::now_ms())
            .await
            .unwrap()
            .acknowledged
    );
    let session = a
        .replica
        .telemetry_pin("b", record.id.clone(), context.generation.clone())
        .await
        .unwrap();
    a.worker
        .send("b", &session, request(&record, &context, Action::Inspect {}))
        .await
        .unwrap();
    assert!(
        a.worker
            .send("b", &session, request(&record, &context, action))
            .await
            .unwrap()
            .acknowledged
    );
    b.replica.telemetry_peers.lock().clear();
    b.step(&record).await;
    assert_eq!(upstream.count(), 0);
    b.worker.state.lock().missing.insert("a".into(), Instant::now() - Duration::from_millis(LEASE_MS as u64 + 1));
    b.step(&record).await;
    assert_eq!(upstream.count(), 0, "live dead-owner reservation still vetoes takeover");
    expire_reservations(&b, &record);
    b.step(&record).await;
    assert_eq!(upstream.count(), 1);
    assert_eq!(b.last(&record).owner, "b");
}
fn expire_reservations(node: &Node, account: &AccountRecord) {
    let id = account.id.to_string();
    node.worker.state.lock().leases.remove(&id);
    node.worker.state.lock().deadlines.remove(account.id.as_str());
    node.store.write_blocking(move |db| { db.execute("UPDATE gateway_telemetry SET reserved_until_ms=0 WHERE account_id=?1", [id]).unwrap(); Ok(()) }).unwrap();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_partition_components_wait_then_probe_once_and_rejoin_without_immediate_duplicates() {
    let upstream = Upstream::new().await;
    let a = Node::new("a", &upstream);
    let b = Node::new("b", &upstream);
    let record = shared(&a, &b).await;
    a.replica.telemetry_peers.lock().clear(); b.replica.telemetry_peers.lock().clear();
    tokio::join!(a.step(&record), b.step(&record));
    assert_eq!(upstream.count(), 0);
    for node in [&a, &b] {
        node.worker.state.lock().missing.insert(if node.id == "a" { "b" } else { "a" }.into(), Instant::now() - Duration::from_millis(LEASE_MS as u64 + 1));
    }
    tokio::join!(a.step(&record), b.step(&record));
    assert_eq!(upstream.count(), 2, "explicit bounded duplicate: one per disconnected component");
    a.replica.telemetry_peers.lock().insert("b".into(), Arc::downgrade(&b.replica));
    b.replica.telemetry_peers.lock().insert("a".into(), Arc::downgrade(&a.replica));
    tokio::join!(a.step(&record), b.step(&record));
    assert_eq!(upstream.count(), 2);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reported_rate_limit_cooldown_is_shared_and_persisted_across_restart() {
    let upstream = Upstream::new().await;
    upstream.state.status.store(429, Ordering::SeqCst);
    let a = Node::new("a", &upstream);
    let b = Node::new("b", &upstream);
    let record = shared(&a, &b).await;
    a.step(&record).await; b.step(&record).await;
    assert_eq!(upstream.count(), 1);
    let last = b.last(&record);
    assert!(last.snapshot.is_none());
    assert_eq!(last.next_probe_ms - last.completed_ms, 600_000);
    let reopened = Arc::new(GatewayStore::open(b._dir.path()).unwrap());
    let replica = Arc::new(ReplicaService::new(reopened.clone(), b.settings.clone(), CancellationToken::new(), Weak::new()));
    let probe = Arc::new(ProbeWorker::new(reopened.clone(), Arc::new(Access), Arc::new(Settings(reopened.clone())), Arc::new(upstream.clone())).unwrap());
    let worker = Arc::new(Telemetry::new(reopened, probe, Arc::downgrade(&replica), None));
    replica.telemetry.set(Arc::downgrade(&worker)).unwrap();
    replica.telemetry_peers.lock().insert("a".into(), Arc::downgrade(&a.replica));
    worker.step(&record, crate::reactor::now_ms(), &CancellationToken::new()).await.unwrap();
    assert_eq!(upstream.count(), 1);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_wrong_generation_and_revoked_results_cannot_resurrect_observations() {
    let upstream = Upstream::new().await;
    let a = Node::new("a", &upstream); let b = Node::new("b", &upstream);
    let record = shared(&a, &b).await;
    a.step(&record).await;
    let before = b.quota(&record);
    let mut stale = a.last(&record);
    stale.completed_ms = crate::reactor::now_ms() - FRESH_MS - 1;
    assert!(b.replica.telemetry_adopt(record.id.clone(), stale.generation.clone(), stale.owner.clone(), encode(&stale).unwrap(), crate::reactor::now_ms()).await.is_err());
    let current = a.last(&record);
    let generation = current.generation.clone();
    let mut wrong = current.clone(); wrong.generation.as_mut().unwrap().version.sequence += 1;
    assert!(b.replica.telemetry_adopt(record.id.clone(), generation.clone(), "a".into(), encode(&wrong).unwrap(), crate::reactor::now_ms()).await.is_err());
    let mut forged = current.clone(); forged.snapshot.as_mut().unwrap().plan = Some("forged-tier".into());
    assert!(b.replica.telemetry_adopt(record.id.clone(), generation.clone(), "a".into(), encode(&forged).unwrap(), crate::reactor::now_ms()).await.is_err());
    b.settings.revoke("a").await.unwrap();
    assert!(b.replica.telemetry_adopt(record.id.clone(), generation, "a".into(), encode(&current).unwrap(), crate::reactor::now_ms()).await.is_err());
    assert_eq!(b.quota(&record), before, "revoked replay never refreshes existing valid metadata");
    assert!(b.replica.exchange("a".into(), encode(&request(&record, &a.replica.telemetry_context(record.id.clone()).await.unwrap(), Action::Complete { value: current })).unwrap()).await.is_err());
    expire_reservations(&b, &record);
    b.worker.state.lock().cooldowns.remove(record.id.as_str());
    let id = record.id.to_string();
    b.store.write_blocking(move |db| { db.execute("UPDATE gateway_telemetry SET next_probe_ms=0 WHERE account_id=?1", [id]).unwrap(); Ok(()) }).unwrap();
    b.step(&record).await;
    assert_eq!(upstream.count(), 2, "remaining credential holder stays available after revocation");
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_probe_discards_late_provider_result_and_keeps_restart_fence() {
    let upstream = Upstream::new().await;
    upstream.state.hold.store(true, Ordering::SeqCst);
    let a = Node::new("a", &upstream);
    let record = account(&a, SecretSyncScope::Fleet);
    let stop = CancellationToken::new();
    let worker = a.worker.clone(); let pending = record.clone(); let cancel = stop.clone();
    let running = tokio::spawn(async move { worker.step(&pending, crate::reactor::now_ms(), &cancel).await });
    upstream.state.entered.notified().await;
    stop.cancel(); upstream.state.release.notify_one();
    running.await.unwrap().unwrap();
    assert!(a.quota(&record).is_empty());
    a.step(&record).await;
    assert_eq!(upstream.count(), 1);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scope_withdrawal_while_upstream_pending_discards_result() {
    let upstream = Upstream::new().await;
    upstream.state.hold.store(true, Ordering::SeqCst);
    let a = Node::new("a", &upstream);
    let record = account(&a, SecretSyncScope::Fleet);
    let worker = a.worker.clone(); let pending = record.clone();
    let running = tokio::spawn(async move { worker.step(&pending, crate::reactor::now_ms(), &CancellationToken::new()).await });
    upstream.state.entered.notified().await;
    let mut withdrawn = record.clone(); withdrawn.sync = SecretSyncScope::ThisMachine;
    a.store.upsert(withdrawn).unwrap();
    upstream.state.release.notify_one();
    let _ = running.await.unwrap();
    assert!(a.quota(&record).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persisted_dead_reservation_quarantines_restart_even_when_wall_clock_expired() {
    let upstream = Upstream::new().await;
    let a = Node::new("a", &upstream);
    let record = account(&a, SecretSyncScope::Fleet);
    let context = a.replica.telemetry_context(record.id.clone()).await.unwrap();
    let reserve = Action::Reserve { owner: "a".into(), token: uuid::Uuid::new_v4().to_string(), participants: BTreeSet::from(["a".into()]) };
    assert!(a.worker.local(&record, &context, reserve, crate::reactor::now_ms()).await.unwrap().acknowledged);
    expire_reservations(&a, &record);
    let store = Arc::new(GatewayStore::open(a._dir.path()).unwrap());
    let replica = Arc::new(ReplicaService::new(store.clone(), a.settings.clone(), CancellationToken::new(), Weak::new()));
    let probe = Arc::new(ProbeWorker::new(store.clone(), Arc::new(Access), Arc::new(Settings(store.clone())), Arc::new(upstream.clone())).unwrap());
    let worker = Telemetry::new(store, probe, Arc::downgrade(&replica), None);
    let old_start = Instant::now() - Duration::from_millis(LEASE_MS as u64 + 1);
    let worker = Arc::new(worker);
    replica.telemetry.set(Arc::downgrade(&worker)).unwrap();
    worker.step(&record, crate::reactor::now_ms(), &CancellationToken::new()).await.unwrap();
    assert_eq!(upstream.count(), 0, "restart cannot bypass abandoned negotiated reservation");
    // A separate fresh coordinator with the same durable state models passage
    // of the monotonic quarantine without sleeping two minutes in qualification.
    let next = Arc::new(ReplicaService::new(worker.store.clone(), a.settings.clone(), CancellationToken::new(), Weak::new()));
    let mut ready = Telemetry::new(worker.store.clone(), worker.probe.clone(), Arc::downgrade(&next), None);
    ready.started = old_start;
    let ready = Arc::new(ready); next.telemetry.set(Arc::downgrade(&ready)).unwrap();
    ready.step(&record, crate::reactor::now_ms(), &CancellationToken::new()).await.unwrap();
    assert_eq!(upstream.count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_failure_publishes_shared_cooldown_without_fabricated_usage() {
    let upstream = Upstream::new().await;
    upstream.state.status.store(500, Ordering::SeqCst);
    let a = Node::new("a", &upstream); let b = Node::new("b", &upstream);
    let record = shared(&a, &b).await;
    tokio::join!(a.step(&record), b.step(&record));
    assert_eq!(upstream.count(), 1);
    assert!(a.quota(&record).is_empty()); assert!(b.quota(&record).is_empty());
    assert!(b.last(&record).snapshot.is_none());
    b.step(&record).await; a.step(&record).await;
    assert_eq!(upstream.count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn membership_revocation_while_owner_waits_discards_late_result() {
    let upstream = Upstream::new().await;
    upstream.state.hold.store(true, Ordering::SeqCst);
    let a = Node::new("a", &upstream); let b = Node::new("b", &upstream);
    let record = shared(&a, &b).await;
    let worker = a.worker.clone(); let pending = record.clone();
    let running = tokio::spawn(async move { worker.step(&pending, crate::reactor::now_ms(), &CancellationToken::new()).await });
    upstream.state.entered.notified().await;
    a.settings.revoke("b").await.unwrap();
    upstream.state.release.notify_one();
    let _ = running.await.unwrap();
    assert!(a.quota(&record).is_empty()); assert!(b.quota(&record).is_empty());
    assert_eq!(upstream.count(), 1);
}

async fn enabled_policy(node: &Node, profile: &str, record: &AccountRecord, desired: noli_gateway::replica::DesiredValue) {
    let profile = profile.to_owned();
    let field = format!("/accounts/{}/enabled", record.id.as_str());
    node.replica.transaction(move |db, authority, signer| {
        noli_gateway::policy::replicate::append(db, authority, signer, profile, field, desired, crate::reactor::now_ms())?;
        Ok(())
    }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fleet_and_host_disabled_telemetry_loopback_smoke_has_enabled_positive_control() {
    use noli_gateway::replica::DesiredValue;
    let upstream = Upstream::new().await;
    let a = Node::authenticated("a", &upstream);
    let b = Node::authenticated("b", &upstream);
    let record = shared(&a, &b).await;
    shared_credentials(&[&a, &b], &record, 1).await;
    for node in [&a, &b] {
        enabled_policy(node, "fleet", &record, DesiredValue::Set(serde_json::json!(false))).await;
    }
    bounded_step(&a, &record).await; bounded_step(&b, &record).await;
    assert_eq!(upstream.count(), 0, "fleet disable must suppress provider GETs on every host");
    assert!(a.quota(&record).is_empty()); assert!(b.quota(&record).is_empty());
    enabled_policy(&a, "machine:a", &record, DesiredValue::Set(serde_json::json!(true))).await;
    bounded_step(&a, &record).await;
    assert_eq!(upstream.count(), 1, "explicit host enable restores the real provider path");
    let retained = a.quota(&record);
    assert_eq!(retained[0].window.used_bp, Some(2000));
    enabled_policy(&a, "machine:a", &record, DesiredValue::Inherit).await;
    bounded_step(&a, &record).await; bounded_step(&b, &record).await;
    assert_eq!(upstream.count(), 1);
    assert_eq!(a.quota(&record), retained, "disable retains cached accounting metadata");
    for node in [&a, &b] { enabled_policy(node, "fleet", &record, DesiredValue::Set(serde_json::json!(true))).await; }
    expire_shared_cooldown(&a, &[&a, &b], &record).await;
    bounded_step(&a, &record).await; bounded_step(&b, &record).await;
    assert_eq!(upstream.count(), 2, "fleet re-enable restores polling without deleting accounts");
    assert!(a.store.get(&record.id).is_some()); assert!(b.store.get(&record.id).is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authenticated_catchup_skips_disable_during_inspect_but_rejects_invalid_eligible_results() {
    use noli_gateway::replica::DesiredValue;
    let upstream = Upstream::new().await;
    let a = Node::authenticated("a", &upstream); let b = Node::authenticated("b", &upstream);
    let record = shared(&a, &b).await;
    shared_credentials(&[&a, &b], &record, 1).await;
    enabled_policy(&b, "machine:b", &record, DesiredValue::Set(serde_json::json!(false))).await;
    bounded_step(&a, &record).await;
    assert_eq!(upstream.count(), 1);
    assert!(b.quota(&record).is_empty());
    // A disabled local account must not even send Inspect, including when the
    // remote peer is currently unavailable. Auth/codec errors are not swallowed.
    b.replica.telemetry_peers.lock().clear();
    b.replica.telemetry_catchup("a").await.unwrap();
    b.replica.telemetry_peers.lock().insert("a".into(), Arc::downgrade(&a.replica));
    enabled_policy(&b, "machine:b", &record, DesiredValue::Inherit).await;
    let entered = Arc::new(Notify::new()); let release = Arc::new(Notify::new());
    *b.worker.inspect_gate.lock() = Some((entered.clone(), release.clone()));
    let replica = b.replica.clone();
    let running = tokio::spawn(async move { replica.telemetry_catchup("a").await });
    tokio::time::timeout(Duration::from_secs(5), entered.notified()).await.unwrap();
    // Inspect has completed with a valid signed result, but local eligibility
    // changes before fenced admission can run. Never authorize its stale vote.
    enabled_policy(&b, "machine:b", &record, DesiredValue::Set(serde_json::json!(false))).await;
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), running).await.unwrap().unwrap().unwrap();
    *b.worker.inspect_gate.lock() = None;
    let id = record.id.to_string();
    let adopted: bool = b.store.write_blocking(move |db| db.query_row(
        "SELECT EXISTS(SELECT 1 FROM gateway_telemetry WHERE account_id=?1 AND result_json IS NOT NULL)", [id], |row| row.get(0)).map_err(|_| StoreError::Closed)).unwrap();
    assert!(!adopted, "in-flight disable cannot establish a result or cooldown");
    assert!(b.quota(&record).is_empty());
    assert!(b.store.get(&record.id).unwrap().plan.is_none());
    assert!(QuotaReader::new(b.store.clone()).credits(&record.id, crate::reactor::now_ms()).unwrap().is_empty());
    assert!(!b.worker.state.lock().cooldowns.contains_key(record.id.as_str()));
    let value = a.last(&record);
    assert!(b.replica.telemetry_adopt(record.id.clone(), value.generation.clone(), value.owner.clone(), encode(&value).unwrap(), crate::reactor::now_ms()).await.is_err(),
        "ordinary adoption still rejects a disabled account; only watch catch-up skips it");
    enabled_policy(&b, "machine:b", &record, DesiredValue::Inherit).await;
    b.replica.telemetry_catchup("a").await.unwrap();
    assert_eq!(a.quota(&record), b.quota(&record), "eligible catch-up still adopts authenticated metadata");
    let before = b.quota(&record);
    let valid = a.last(&record);
    let mut forged = valid.clone();
    forged.snapshot.as_mut().unwrap().plan = Some("forged-tier".into());
    let id = record.id.to_string(); let json = serde_json::to_string(&forged).unwrap();
    a.store.write_blocking(move |db| { db.execute("UPDATE gateway_telemetry SET result_json=?2 WHERE account_id=?1", params![id, json]).unwrap(); Ok(()) }).unwrap();
    assert!(b.replica.telemetry_catchup("a").await.is_err(), "eligible catch-up must reject an invalid completed signature");
    let id = record.id.to_string();
    a.store.write_blocking(move |db| { db.execute("UPDATE gateway_telemetry SET result_json='{}' WHERE account_id=?1", [id]).unwrap(); Ok(()) }).unwrap();
    assert!(b.replica.telemetry_catchup("a").await.is_err(), "malformed eligible reply remains a session error");
    assert_eq!(b.quota(&record), before);
    let id = record.id.to_string(); let json = serde_json::to_string(&valid).unwrap();
    a.store.write_blocking(move |db| { db.execute("UPDATE gateway_telemetry SET result_json=?2 WHERE account_id=?1", params![id, json]).unwrap(); Ok(()) }).unwrap();
    a.settings.revoke("b").await.unwrap();
    assert!(b.replica.telemetry_catchup("a").await.is_err(), "locally eligible catch-up cannot swallow remote authorization rejection");
    assert_eq!(b.quota(&record), before);
    assert_eq!(upstream.count(), 1, "catch-up cannot perform provider I/O");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disable_during_pending_telemetry_discards_quota_credit_plan_and_reenable_polls_again() {
    use noli_gateway::replica::DesiredValue;
    for scope in [SecretSyncScope::Fleet, SecretSyncScope::ThisMachine] {
        let upstream = Upstream::new().await;
        upstream.state.hold.store(true, Ordering::SeqCst);
        let a = Node::new("a", &upstream);
        let record = account(&a, scope);
        let worker = a.worker.clone(); let pending = record.clone();
        let running = tokio::spawn(async move { worker.step(&pending, crate::reactor::now_ms(), &CancellationToken::new()).await });
        tokio::time::timeout(Duration::from_secs(5), upstream.state.entered.notified()).await.unwrap();
        enabled_policy(&a, "fleet", &record, DesiredValue::Set(serde_json::json!(false))).await;
        tokio::time::timeout(Duration::from_secs(2), running).await.unwrap().unwrap().unwrap();
        assert_eq!(upstream.count(), 1);
        assert!(a.quota(&record).is_empty());
        assert!(QuotaReader::new(a.store.clone()).credits(&record.id, crate::reactor::now_ms()).unwrap().is_empty());
        assert!(a.store.get(&record.id).unwrap().plan.is_none());
        enabled_policy(&a, "fleet", &record, DesiredValue::Set(serde_json::json!(true))).await;
        upstream.state.hold.store(false, Ordering::SeqCst);
        upstream.state.release.notify_one();
        expire_reservations(&a, &record);
        bounded_step(&a, &record).await;
        assert_eq!(upstream.count(), 2);
        assert_eq!(a.quota(&record)[0].window.used_bp, Some(2000));
    }
}

#[tokio::test]
async fn signed_provider_absence_removes_peer_cache_and_rejects_delayed_passive_history() {
    use noli_gateway::quota::{QuotaObservation, QuotaWindow};
    let upstream = Upstream::new().await;
    let a = Node::new("a", &upstream);
    let b = Node::new("b", &upstream);
    let record = shared(&a, &b).await;
    let old = crate::reactor::now_ms() - 100;
    for node in [&a, &b] {
        QuotaReader::new(node.store.clone()).observe(&record.id, QuotaObservation {
            windows: vec![QuotaWindow {window: "secondary".into(), used_bp: Some(0), resets_ms: Some(old), limit_window_seconds: None}],
            credits: Vec::new(), retry_after_ms: None, observed_ms: old, source: QuotaSource::Passive,
            unified: None,
        }).unwrap();
    }
    a.step(&record).await;
    b.step(&record).await;
    assert_eq!(upstream.count(), 1, "peers share one real usage fetch");
    for node in [&a, &b] {
        QuotaReader::new(node.store.clone()).observe(&record.id, QuotaObservation {
            windows: vec![QuotaWindow {window: "secondary".into(), used_bp: Some(0), resets_ms: Some(old), limit_window_seconds: None}],
            credits: Vec::new(), retry_after_ms: None, observed_ms: old, source: QuotaSource::Passive,
            unified: None,
        }).unwrap();
        let windows = node.quota(&record);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].window.window, "primary");
        assert_eq!(windows[0].window.used_bp, Some(2000));
    }
}

// The accounting task owns its telemetry worker and the replica only routes
// to it. The worker's auth and probe reach the replica through the stored
// account settings, so a replica holding the worker kept every stopped
// server's gateway store alive with its writer, checkpointer and connections:
// CI ran out of file descriptors in the rpc tests.
#[tokio::test]
async fn a_stopped_telemetry_worker_releases_the_gateway_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let released = Arc::downgrade(&store);
    let settings = Arc::new(NativeSettingsStore::open(dir.path(), "released".into()).unwrap());
    let replica = Arc::new(ReplicaService::new(store.clone(), settings, CancellationToken::new(), Weak::new()));
    let slot: super::super::replica::ReplicaSlot = Arc::new(std::sync::OnceLock::new());
    slot.set(replica.clone()).unwrap();
    let vault = Arc::new(crate::gateway::vault::SecretStoreVault::new(Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json")))));
    let accounts = Arc::new(super::super::auth_store::StoredAccountSettings { store: store.clone(), replica: slot.clone(), machine: MachineId::new("released") });
    let auth = Arc::new(AuthService::new(store.clone(), vault.clone(), accounts, MachineId::new("released"), Arc::new(|_| {}), Arc::new(|_| {}), CancellationToken::new(), Default::default(), super::super::auth::tests::native_host(dir.path(), vault.clone())).unwrap());
    let probe = Arc::new(ProbeWorker::new(store.clone(), auth.accounts.access.clone(), auth.accounts.settings.clone(), Arc::new(Upstream::new().await)).unwrap());
    let worker = Arc::new(Telemetry::new(store.clone(), probe, Arc::downgrade(&replica), Some(auth)));
    replica.telemetry.set(Arc::downgrade(&worker)).unwrap();
    // The task ends and the gateway service drops its handles.
    drop((worker, replica, slot, store));
    assert!(released.upgrade().is_none(), "the gateway store outlived its server");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recovery_telemetry_negotiates_durably_and_preserves_signed_results() {
    let upstream = Upstream::new().await;
    upstream.state.recovery.store(true, Ordering::SeqCst);
    let a = Node::new("a", &upstream); let b = Node::new("b", &upstream);
    let record = shared(&a, &b).await;
    for node in [&a, &b] {
        let (id, at) = (record.id.to_string(), crate::reactor::now_ms() - 60_000);
        node.store.write_blocking(move |db| {
            let class = serde_json::json!({"failure":{"class":"quota_exhausted","scope":"credential","resets_ms":at+432_000_000},
                "binding":{"scope":"administrative"},"quota":{"failed_ms":at}}).to_string();
            db.execute("INSERT INTO routing_cooldowns(account_id,model,scope,until_ms,failures,class_json) VALUES (?1,'','administrative',?2,1,?3)", params![id, at+432_000_000, class]).map_err(|_| StoreError::Closed)?;
            Ok(())
        }).unwrap();
    }
    a.step(&record).await; b.step(&record).await;
    assert_eq!(upstream.count(), 1);
    let context = a
        .replica
        .telemetry_context(record.id.clone())
        .await
        .unwrap();
    let rows = |node: &Node| {
        let id = record.id.to_string();
        node.store
            .read_blocking(move |db| {
                db.query_row(
                    "SELECT count(*) FROM routing_cooldowns WHERE account_id=?1",
                    [id],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(|_| StoreError::Closed)
            })
            .unwrap()
    };
    assert!(a.last(&record).has_recovery());
    assert!(b.last(&record).has_recovery());
    assert_eq!(rows(&a), 0);
    assert_eq!(
        rows(&b),
        0,
        "signed same-account proof reaches both gateways"
    );
    assert!(
        a.replica
            .telemetry_with(record.id.clone(), |_, db, context, record, _| capability(
                db, context, &record.id, "b"
            ))
            .await
            .unwrap()
    );
    let revision = a.store.revision();
    a.replica
        .telemetry_with(record.id.clone(), |_, db, context, record, _| {
            record_capability(db, context, &record.id, "b")
        })
        .await
        .unwrap();
    assert_eq!(
        a.store.revision(),
        revision,
        "unchanged capability is a no-op"
    );
    let mut tampered = a.last(&record);
    tampered.snapshot.as_mut().unwrap().recovery.as_mut().unwrap().credits_available = Some(false);
    assert!(tampered.verify(&context, &record.id).is_err(), "funding flags belong to the signed native result");
    let mut stripped = a.last(&record);
    stripped.snapshot.as_mut().unwrap().recovery = None;
    assert!(
        stripped.verify(&context, &record.id).is_err(),
        "a signed native result cannot lose recovery evidence"
    );
    let mut rebound = context.clone();
    rebound.group.push_str("-rebound");
    let id = record.id.clone();
    assert!(
        !a.store
            .read_blocking(
                move |db| capability(db, &rebound, &id, "b").map_err(|_| StoreError::Closed)
            )
            .unwrap()
    );
    let Node {
        _dir,
        id: _,
        store,
        settings,
        replica,
        worker,
    } = a;
    drop(worker);
    drop(replica);
    drop(settings);
    drop(store);
    let restored = GatewayStore::open(_dir.path()).unwrap();
    let id = record.id.clone();
    assert!(
        restored
            .read_blocking(
                move |db| capability(db, &context, &id, "b").map_err(|_| StoreError::Closed)
            )
            .unwrap(),
        "positive capability survives actual store reconstruction"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recovery_capability_is_invalidated_by_actual_shared_credential_generation_rebind() {
    let upstream = Upstream::new().await;
    upstream.state.recovery.store(true, Ordering::SeqCst);
    let a = Node::authenticated("a", &upstream); let b = Node::authenticated("b", &upstream);
    let record = shared(&a, &b).await;
    shared_credentials(&[&a, &b], &record, 1).await;
    bounded_step(&a, &record).await;
    let before = a
        .replica
        .telemetry_context(record.id.clone())
        .await
        .unwrap();
    assert!(
        a.replica
            .telemetry_with(record.id.clone(), |_, db, context, record, _| capability(
                db, context, &record.id, "b"
            ))
            .await
            .unwrap()
    );
    expire_shared_cooldown(&a, &[&a, &b], &record).await;
    shared_credentials(&[&a, &b], &record, 2).await;
    let after = a
        .replica
        .telemetry_context(record.id.clone())
        .await
        .unwrap();
    assert_ne!(
        before.generation, after.generation,
        "the real installed credential head changes, not a cloned Context"
    );
    assert!(
        !a.replica
            .telemetry_with(record.id.clone(), |_, db, context, record, _| capability(
                db, context, &record.id, "b"
            ))
            .await
            .unwrap()
    );
    bounded_step(&a, &record).await;
    assert_eq!(upstream.count(), 2);
    assert!(
        a.replica
            .telemetry_with(record.id.clone(), |_, db, context, record, _| capability(
                db, context, &record.id, "b"
            ))
            .await
            .unwrap()
    );
    let session = a
        .replica
        .telemetry_pin("b", record.id.clone(), after.generation.clone())
        .await
        .unwrap();
    a.settings.revoke("b").await.unwrap();
    let revoked = a
        .replica
        .telemetry_context(record.id.clone())
        .await
        .unwrap();
    assert!(
        !revoked.peers.contains_key("b"),
        "actual native membership revocation changes the electorate"
    );
    assert!(
        !a.replica
            .telemetry_with(record.id.clone(), |_, db, context, record, _| capability(
                db, context, &record.id, "b"
            ))
            .await
            .unwrap()
    );
    assert!(
        a.worker
            .send("b", &session, request(&record, &after, Action::Inspect {}))
            .await
            .is_err(),
        "even a previously pinned session cannot bypass current local membership authorization"
    );
    assert_eq!(upstream.count(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persisted_capability_is_not_reused_after_actual_native_verification_key_rebind() {
    let upstream = Upstream::new().await;
    let a = Node::new("a", &upstream); let b = Node::new("b", &upstream);
    let record = shared(&a, &b).await;
    let context = a.replica.telemetry_context(record.id.clone()).await.unwrap();
    let session = a.replica.telemetry_pin("b", record.id.clone(), context.generation.clone()).await.unwrap();
    a.worker.send("b", &session, request(&record, &context, Action::Inspect {})).await.unwrap();
    assert!(a.worker.shares("b", &session, "b", &record, &context).await.unwrap());
    // Retain the actual Gateway database/capability rows, but install fresh
    // synthetic native identities and explicitly authorize the new electorate.
    let Node { _dir, id, store, settings, replica, worker } = a;
    drop(worker); drop(replica); drop(settings); drop(b); drop(session);
    let identity_dir = tempfile::tempdir().unwrap();
    let settings = Arc::new(NativeSettingsStore::open(identity_dir.path(), id.clone()).unwrap());
    let replica = Arc::new(ReplicaService::new(store.clone(), settings.clone(), CancellationToken::new(), Weak::new()));
    let probe = Arc::new(ProbeWorker::new(store.clone(), Arc::new(Access), Arc::new(Settings(store.clone())), Arc::new(upstream.clone())).unwrap());
    let worker = Arc::new(Telemetry::new(store.clone(), probe, Arc::downgrade(&replica), None));
    replica.telemetry.set(Arc::downgrade(&worker)).unwrap();
    let a = Node { _dir, id, store, settings, replica, worker };
    let b = Node::new("b", &upstream);
    a.authorize(&b).await;
    b.authorize(&a).await;
    let rebound = a
        .replica
        .telemetry_context(record.id.clone())
        .await
        .unwrap();
    assert_ne!(
        context.keys.get("b"),
        rebound.keys.get("b"),
        "real persisted native identities supply different verification keys"
    );
    assert!(
        !a.replica
            .telemetry_with(record.id.clone(), |_, db, context, record, _| capability(
                db, context, &record.id, "b"
            ))
            .await
            .unwrap()
    );
}

// ---- Native telemetry: sparse quota sharing, usage polling and rechecks.

struct ClaudeAccess;
#[async_trait::async_trait]
impl AccessProvider for ClaudeAccess {
    async fn access(&self, _: &AccountId) -> std::result::Result<AccessGrant, AuthError> {
        Ok(AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Bearer("sk-ant-oat01-FLEET-FIXTURE".to_owned().into()),
            expires_ms: None })
    }
    fn invalidate(&self, _: &AccountId) {}
}
/// Synthetic Claude quota snapshots exercise the real persisted mesh consumers.
#[derive(Clone)]
struct ClaudeUsage { count: Arc<AtomicUsize>, used_percent: Arc<AtomicUsize>, model_windows_complete: Arc<std::sync::atomic::AtomicBool>, installed: bool }
impl ClaudeUsage {
    async fn new() -> Self { Self { count: Arc::new(AtomicUsize::new(0)), used_percent: Arc::new(AtomicUsize::new(35)), model_windows_complete: Arc::new(std::sync::atomic::AtomicBool::new(false)), installed: true } }
    fn count(&self) -> usize { self.count.load(Ordering::SeqCst) }
}
#[async_trait::async_trait]
impl noli_gateway::quota::probe::NativeQuotaClient for ClaudeUsage {
    async fn quota(&self, _: &noli_gateway::provider::AccountCtx, cancel: &CancellationToken) -> std::result::Result<serde_json::Value, noli_gateway::provider::ProviderError> {
        if cancel.is_cancelled() { return Err(noli_gateway::provider::ProviderError::Cancelled); }
        self.count.fetch_add(1, Ordering::SeqCst);
        let mut rates = serde_json::json!({"five_hour":{"utilization":self.used_percent.load(Ordering::SeqCst),"resets_at":"2099-01-01T00:00:00Z"},
            "seven_day":{"utilization":42.0,"resets_at":"2099-01-01T00:00:00Z"}});
        if self.model_windows_complete.load(Ordering::SeqCst) { rates["model_scoped"] = serde_json::json!([]); }
        Ok(serde_json::json!({"rate_limits_available":true,"rate_limits":rates}))
    }
    fn available(&self, _: ProviderFamily) -> bool { self.installed }
}
fn claude_node(id: &str, usage: &ClaudeUsage) -> Node {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let settings = Arc::new(NativeSettingsStore::open(dir.path(), id.into()).unwrap());
    let replica = Arc::new(ReplicaService::new(store.clone(), settings.clone(), CancellationToken::new(), Weak::new()));
    let probe = Arc::new(ProbeWorker::new(store.clone(), Arc::new(ClaudeAccess), Arc::new(Settings(store.clone())), Arc::new(usage.clone())).unwrap());
    let worker = Arc::new(Telemetry::new(store.clone(), probe, Arc::downgrade(&replica), None));
    replica.telemetry.set(Arc::downgrade(&worker)).unwrap();
    Node { _dir: dir, id: id.into(), store, settings, replica, worker }
}
fn polling(node: &Node, on: bool) {
    let mut policy = node.store.policy().unwrap();
    policy.policy.background_usage_polling = on;
    node.store.set_policy(policy.revision, policy.policy).unwrap();
}
/// Telemetry database jobs (and so mesh inspections) across the given nodes.
fn db_jobs(nodes: &[&Node]) -> usize {
    nodes.iter().map(|node| node.replica.db_jobs.load(Ordering::Relaxed)).sum()
}
fn claude_record(origin: &str, scope: SecretSyncScope) -> AccountRecord {
    let id = AccountId::generate();
    AccountRecord { secret: SecretRef::for_account(&id), id, family: ProviderFamily::Anthropic, channel: Channel::Subscription,
        label: "Claude fixture".into(), plan: None, state: AccountState::Ready, origin: MachineId::new(origin), sync: scope, created_ms: 0, updated_ms: 0 }
}
/// A fleet-shared Claude account whose signed head names every node.
async fn shared_claude(nodes: &[&Node]) -> AccountRecord {
    for node in nodes { for peer in nodes { if node.id != peer.id { node.authorize(peer).await; } } }
    claude_head(nodes)
}
/// A fleet-shared Claude account whose signed head names every node; callers authorize peers.
fn claude_head(nodes: &[&Node]) -> AccountRecord {
    let record = claude_record(&nodes[0].id, SecretSyncScope::Fleet);
    let recipients = nodes.iter().map(|node| (node.id.clone(), MachineKey::generate().unwrap().public())).collect();
    let envelope = seal::seal("fleet", &nodes[0].id, Version { epoch: 1, sequence: 1 }, seal::SecretPayload::<()>::Inference { account: &record, material: &noli_gateway::auth::SecretMaterial::NoKey }, &recipients).unwrap();
    for node in nodes {
        node.store.upsert(record.clone()).unwrap();
        let (json, id, author) = (serde_json::to_string(&envelope).unwrap(), record.id.to_string(), nodes[0].id.clone());
        node.store.write_blocking(move |db| {
            db.execute("INSERT INTO secret_sync_heads(group_id,account_id,author,seq,envelope_json,installed) VALUES ('fleet',?1,?3,1,?2,1)", params![id, json, author]).unwrap();
            Ok(())
        }).unwrap();
    }
    record
}
fn passive(observed_ms: i64, used_bp: u32, status: &str) -> QuotaObservation {
    QuotaObservation {
        windows: vec![noli_gateway::quota::QuotaWindow { window: "5h".into(), used_bp: Some(used_bp), resets_ms: Some(observed_ms + 3_600_000), limit_window_seconds: Some(18_000) }],
        credits: Vec::new(), retry_after_ms: None, observed_ms, source: QuotaSource::Passive,
        unified: Some(noli_gateway::quota::UnifiedRateLimit { status: Some(status.into()), ..Default::default() }),
    }
}
fn five_hour(node: &Node, record: &AccountRecord) -> Option<(Option<u32>, i64)> {
    node.quota(record).into_iter().find(|window| window.window.window == "5h").map(|window| (window.window.used_bp, window.observed_ms))
}
/// One node's router over its own store: the shared Claude account first, a
/// second subscription to fail over to.
fn router(node: &Node, record: &AccountRecord) -> Arc<PolicyRouter> {
    use noli_gateway::policy::project_router::{RouteModel, RouterConfig};
    let route = |account: AccountId| RouteModel { selector: "claude".into(), upstream_model: "claude".into(), account, family: ProviderFamily::Anthropic,
        channel: Channel::Subscription, capabilities: Default::default(), prefix_pinned: false, max_concurrent: None };
    let policy = noli_gateway::policy::RoutingPolicy { schedule: noli_gateway::policy::ScheduleMode::YourOrder, keep_conversations_together: false, ..Default::default() };
    let router = Arc::new(PolicyRouter::new(RouterConfig::compile(policy, [route(record.id.clone()), route(AccountId::new("fallback-account"))]),
        Arc::new(QuotaReader::new(node.store.clone())), Arc::new(noli_gateway::pricing::card::Pricing::new(node.store.clone())),
        Arc::new(noli_gateway::router::cooldown::SqliteRoutingState(node.store.clone())), Arc::new(noli_gateway::router::SystemClock), 0).unwrap());
    node.worker.set_router(&router);
    router
}
fn block(router: &PolicyRouter, record: &AccountRecord, at: i64) {
    use noli_gateway::router::{AttemptObservation, AttemptResult, ReasonCode, RouteCandidate, Router};
    let candidate = RouteCandidate { requested_model: "claude".into(), account: record.id.clone(), upstream_model: "claude".into(),
        channel: Channel::Subscription, reason: ReasonCode::ColdPick(noli_gateway::policy::ScheduleMode::YourOrder) };
    router.observe(&candidate, &AttemptObservation { result: AttemptResult::Failed {
        class: noli_gateway::canonical::ErrorClass::QuotaExhausted { scope: noli_gateway::canonical::QuotaScope::Credential, resets_ms: Some(at + 7_200_000) },
        retry_after_ms: None }, affinity: None, ttft_ms: None, latency_ms: None, quota: None, now_ms: at });
}
fn plan(router: &PolicyRouter) -> Vec<(String, noli_gateway::router::ReasonCode)> {
    use noli_gateway::router::Router;
    let caller = noli_gateway::caller::CallerIdentity { machine: MachineId::new("machine"),
        kind: noli_gateway::caller::CallerKind::Background { component: noli_gateway::caller::Component::ThreadTitle, task_id: "task".into() },
        scope: noli_gateway::caller::TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX } };
    let needs = noli_gateway::canonical::CapabilityNeeds::default();
    router.plan(&noli_gateway::router::RouteRequest { caller: &caller, model: "claude", needs: &needs, affinity: None, required_account: None,
        tried: &[], round: 0, now_ms: crate::reactor::now_ms() }).unwrap()
        .into_iter().map(|candidate| (candidate.account.to_string(), candidate.reason)).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn passive_observations_reach_fleet_peers_with_their_time_and_newer_wins() {
    let usage = ClaudeUsage::new().await;
    let (a, b) = (claude_node("a", &usage), claude_node("b", &usage));
    let record = shared_claude(&[&a, &b]).await;
    let now = crate::reactor::now_ms();
    // The router's own header observation is queued (coalesced) for sharing.
    let reader = QuotaReader::new(a.store.clone());
    for (at, used) in [(now - 3_000, 3_000), (now - 2_000, 3_500)] {
        noli_gateway::router::signals::QuotaSource::observe(&reader, &record.id, passive(at, used, "allowed")).unwrap();
    }
    let queued = a.store.passive_outbox().take();
    assert_eq!(queued.len(), 1, "one pending reading per account");
    let latest = queued[&record.id].clone();
    assert_eq!(latest.observed_ms, now - 2_000);
    a.worker.share(&record.id, latest).await.unwrap();
    assert_eq!(five_hour(&b, &record), Some((Some(3_500), now - 2_000)), "same observed_ms on the peer");
    assert_eq!(QuotaReader::new(b.store.clone()).unified(&record.id, crate::reactor::now_ms()).unwrap().unwrap().observed_ms, now - 2_000);
    // Out-of-order delivery: an older reading never replaces a newer one.
    a.worker.share(&record.id, passive(now - 5_000, 9_000, "rejected")).await.unwrap();
    assert_eq!(five_hour(&b, &record), Some((Some(3_500), now - 2_000)));
    assert_eq!(
        QuotaReader::new(b.store.clone())
            .unified(&record.id, crate::reactor::now_ms())
            .unwrap()
            .unwrap()
            .state
            .status
            .as_deref(),
        Some("allowed")
    );
    // A this-machine account never leaves its machine.
    let local = claude_record("a", SecretSyncScope::ThisMachine);
    a.store.upsert(local.clone()).unwrap();
    b.store.upsert(local.clone()).unwrap();
    noli_gateway::router::signals::QuotaSource::observe(&reader, &local.id, passive(now, 5_000, "allowed")).unwrap();
    assert!(a.store.passive_outbox().take().is_empty(), "this-machine readings are never queued");
    a.worker.share(&local.id, passive(now, 5_000, "allowed")).await.unwrap();
    assert!(five_hour(&b, &local).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn above_cap_model_quota_survives_fleet_sharing_and_unrelated_responses() {
    let usage = ClaudeUsage::new().await;
    let (a, b) = (claude_node("a", &usage), claude_node("b", &usage));
    let record = shared_claude(&[&a, &b]).await;
    let now = crate::reactor::now_ms();
    let mut model = passive(now - 1_000, 10_500, "allowed");
    model.windows[0].window = "7d_oi".into();
    model.windows[0].limit_window_seconds = Some(604_800);
    a.worker.share(&record.id, model).await.unwrap();
    a.worker.share(&record.id, passive(now, 500, "allowed")).await.unwrap();
    let reading = QuotaReader::new(b.store.clone()).display_windows(&record.id, now).unwrap().into_iter().find(|w| w.window.window == "7d_oi").unwrap();
    assert_eq!((reading.window.used_bp, reading.observed_ms), (Some(10_500), now - 1_000));
    assert_eq!(five_hour(&b, &record), Some((Some(500), now)));
    usage.used_percent.store(103, Ordering::SeqCst);
    polling(&a, true);
    polling(&b, true);
    bounded_step(&a, &record).await;
    assert_eq!(five_hour(&a, &record).unwrap().0, Some(10_300));
    assert_eq!(five_hour(&b, &record), five_hour(&a, &record), "the full usage snapshot preserves above-cap percentages too");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn passive_sharing_is_coalesced_per_account() {
    let usage = ClaudeUsage::new().await;
    let (a, b) = (claude_node("a", &usage), claude_node("b", &usage));
    let record = shared_claude(&[&a, &b]).await;
    let cancel = CancellationToken::new();
    tokio::spawn(a.worker.clone().share_passive(cancel.clone()));
    let reader = QuotaReader::new(a.store.clone());
    let start = crate::reactor::now_ms() - 10_000;
    for n in 0..50 {
        noli_gateway::router::signals::QuotaSource::observe(&reader, &record.id, passive(start + n, 1_000 + n as u32, "allowed")).unwrap();
        tokio::task::yield_now().await;
    }
    tokio::time::timeout(Duration::from_secs(15), async {
        while five_hour(&b, &record) != Some((Some(1_049), start + 49)) { tokio::time::sleep(Duration::from_millis(50)).await; }
    }).await.expect("the newest reading arrives");
    let received = b.worker.shared_received.load(Ordering::SeqCst);
    assert!((1..=2).contains(&received), "at most one message per interval, not one per request: {received}");
    cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_polling_is_on_by_default_elects_one_owner_and_stops_when_off() {
    let usage = ClaudeUsage::new().await;
    let (a, b, c) = (claude_node("a", &usage), claude_node("b", &usage), claude_node("c", &usage));
    let record = shared_claude(&[&a, &b, &c]).await;
    let second = shared_claude(&[&a, &b, &c]).await;
    for node in [&a, &b, &c] { for account in [&record, &second] { bounded_step(node, account).await; } }
    assert_eq!(usage.count(), 2, "default policy: exactly one poll per account across three nodes");
    for account in [&record, &second] {
        assert_eq!(a.last(account).owner, "a");
        let expected = five_hour(&a, account);
        assert_eq!(expected.map(|(used, _)| used), Some(Some(3_500)));
        for node in [&b, &c] { assert_eq!(five_hour(node, account), expected, "every node gets the result"); }
    }
    // Check now pulls the next read forward to the 60 s spacing, not before it.
    a.worker.check_now(&record).await.unwrap();
    for node in [&a, &b, &c] { bounded_step(node, &record).await; }
    assert_eq!(usage.count(), 2);
    // Turning the setting off stops the owner, even on check now.
    for node in [&a, &b, &c] { polling(node, false); }
    expire_shared_cooldown(&a, &[&a, &b, &c], &record).await;
    for node in [&a, &b, &c] { node.worker.check_now(&record).await.unwrap(); }
    for node in [&a, &b, &c] { bounded_step(node, &record).await; }
    assert_eq!(usage.count(), 2, "off: no node sends /api/oauth/usage, even on check now");
    // Another account's telemetry write changes the shared epoch, not the follower's backoff.
    expire_shared_cooldown(&a, &[&a, &b, &c], &second).await;
    let before = db_jobs(&[&a, &b, &c]);
    for node in [&a, &b, &c] { bounded_step(node, &record).await; }
    assert_eq!(db_jobs(&[&a, &b, &c]), before, "with no machine reading, followers stay idle");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn machines_that_do_not_read_claude_usage_show_the_owners_reading() {
    let usage = ClaudeUsage::new().await;
    // a has no official Claude client; c has usage checks off.
    let (a, b, c) = (claude_node("a", &ClaudeUsage { installed: false, ..usage.clone() }), claude_node("b", &usage), claude_node("c", &usage));
    let record = shared_claude(&[&a, &b, &c]).await;
    polling(&c, false);
    bounded_step(&a, &record).await;
    assert_eq!(usage.count(), 0, "a sorts first but never stands for election without the official client");
    bounded_step(&b, &record).await;
    assert_eq!(usage.count(), 1);
    assert_eq!(b.last(&record).owner, "b");
    let expected = five_hour(&b, &record);
    assert_eq!(expected.map(|(used, _)| used), Some(Some(3_500)));
    // Hand off: b stops reading and c starts. b's signed cooldown spaces c's first read.
    polling(&b, false);
    polling(&c, true);
    bounded_step(&c, &record).await;
    assert_eq!(usage.count(), 1, "the former owner's signed cooldown holds across a handoff");
    assert_eq!(five_hour(&c, &record), expected, "the step collects the reading from a peer that no longer votes");
    a.replica.telemetry_catchup("b").await.unwrap();
    assert_eq!(five_hour(&a, &record), expected, "catch-up delivers the former owner's fresh reading");
    for node in [&a, &b, &c] { bounded_step(node, &record).await; }
    assert_eq!(usage.count(), 1, "following never reads usage");
    let before = db_jobs(&[&a, &b]);
    for node in [&a, &b] { bounded_step(node, &record).await; }
    assert_eq!(db_jobs(&[&a, &b]), before, "followers keep their spacing");
    // Once a follower's spacing lapses, a newer stored result renews it from the cached
    // inspection; another account's telemetry write then never wakes a follower early.
    a.worker.state.lock().follow.remove(record.id.as_str());
    bounded_step(&a, &record).await;
    let epochs = [a.replica.telemetry_epoch().unwrap(), b.replica.telemetry_epoch().unwrap()];
    for node in [&a, &b] {
        node.store.write_blocking(|db| {
            db.execute("INSERT INTO gateway_telemetry(group_id,account_id,electorate_json) VALUES ('fleet','unrelated','[]')", []).unwrap();
            Ok(())
        }).unwrap();
    }
    assert_ne!([a.replica.telemetry_epoch().unwrap(), b.replica.telemetry_epoch().unwrap()], epochs);
    let before = db_jobs(&[&a, &b]);
    for node in [&a, &b] { bounded_step(node, &record).await; }
    assert_eq!(db_jobs(&[&a, &b]), before, "unrelated telemetry never wakes a follower early");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relayed_results_signed_outside_a_machines_grants_are_skipped() {
    let usage = ClaudeUsage::new().await;
    let (a, b, c) = (claude_node("a", &usage), claude_node("b", &usage), claude_node("c", &usage));
    // c shares the account with a but never authorized b.
    for (node, peer) in [(&a, &b), (&b, &a), (&a, &c), (&c, &a)] { node.authorize(peer).await; }
    let record = claude_head(&[&a, &b, &c]);
    polling(&a, false);
    bounded_step(&b, &record).await;
    assert_eq!(usage.count(), 1);
    bounded_step(&a, &record).await;
    assert!(five_hour(&a, &record).is_some(), "a follows b");
    c.replica.telemetry_catchup("a").await.unwrap();
    assert!(five_hour(&c, &record).is_none(), "c cannot verify b's signature, so a's relay is skipped");
    bounded_step(&c, &record).await;
    assert_eq!(usage.count(), 2, "c reads for itself instead of failing on a result it cannot verify");
    assert_eq!(c.last(&record).owner, "c");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn usage_limit_recheck_is_leased_once_per_interval_across_the_fleet() {
    let usage = ClaudeUsage::new().await;
    let (a, b, c) = (claude_node("a", &usage), claude_node("b", &usage), claude_node("c", &usage));
    let record = shared_claude(&[&a, &b, &c]).await;
    let now = crate::reactor::now_ms();
    let routers = [router(&a, &record), router(&b, &record), router(&c, &record)];
    for router in &routers { block(router, &record, now - 1_000); }
    // Every node's next request skips the blocked account and wants a recheck.
    for router in &routers { assert_eq!(plan(router)[0].0, "fallback-account"); }
    let leased = futures::future::join_all([&a, &b, &c].map(|node| node.worker.recheck(&record, now, false))).await;
    let granted: Vec<bool> = leased.into_iter().map(|result| result.unwrap()).collect();
    assert_eq!(granted.iter().filter(|granted| **granted).count(), 1, "one lease fleet-wide: {granted:?}");
    let rechecks = |routers: &[Arc<PolicyRouter>; 3]| routers.iter().map(|router| plan(router).into_iter()
        .filter(|(_, reason)| *reason == noli_gateway::router::ReasonCode::QuotaRecheck).count()).sum::<usize>();
    assert_eq!(rechecks(&routers), 1, "one real recheck request across the fleet");
    assert_eq!(rechecks(&routers), 0, "spent");
    for node in [&a, &b, &c] { assert!(!node.worker.recheck(&record, now + 60_000, false).await.unwrap(), "a live lease blocks every machine"); }
    // Check now forces a recheck on the asking machine.
    c.worker.check_now(&record).await.unwrap();
    assert_eq!(plan(&routers[2])[0], (record.id.to_string(), noli_gateway::router::ReasonCode::QuotaRecheck));
    assert_eq!(rechecks(&routers), 0, "check now triggers exactly one recheck");
    // Every node holds the same lease for the whole interval.
    let leases: Vec<(String, i64)> = [&a, &b, &c].iter().map(|node| {
        let id = record.id.to_string();
        node.store.write_blocking(move |db| Ok(db.query_row("SELECT owner,until_ms FROM gateway_quota_rechecks WHERE account_id=?1", [id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))).unwrap())).unwrap()
    }).collect();
    assert!(leases.iter().all(|(owner, until)| owner == "c" && *until >= now + super::RECHECK_MS), "{leases:?}");
    assert_eq!(usage.count(), 0, "rechecks are real requests, never usage reads");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn allowed_reading_from_a_peer_lifts_a_usage_limit_block_fleet_wide() {
    use noli_gateway::router::{AttemptObservation, AttemptResult, ReasonCode, RouteCandidate, Router};
    let usage = ClaudeUsage::new().await;
    let (a, b) = (claude_node("a", &usage), claude_node("b", &usage));
    let record = shared_claude(&[&a, &b]).await;
    let now = crate::reactor::now_ms();
    let (router_a, router_b) = (router(&a, &record), router(&b, &record));
    block(&router_a, &record, now - 5_000);
    block(&router_b, &record, now - 5_000);
    // A successful recheck on a: its own block lifts, and its response
    // headers (unified `allowed`) reach b through passive sharing.
    let candidate = RouteCandidate { requested_model: "claude".into(), account: record.id.clone(), upstream_model: "claude".into(),
        channel: Channel::Subscription, reason: ReasonCode::QuotaRecheck };
    router_a.observe(&candidate, &AttemptObservation { result: AttemptResult::Succeeded, affinity: None, ttft_ms: Some(10), latency_ms: Some(100),
        quota: Some(passive(now - 50, 1_000, "allowed")), now_ms: now });
    assert!(!router_a.usage_limited(&record.id, now));
    assert_eq!(plan(&router_b)[0].0, "fallback-account", "b is still blocked before sharing");
    let shared = a.store.passive_outbox().take().remove(&record.id).expect("the success's headers are queued");
    a.worker.share(&record.id, shared).await.unwrap();
    assert_eq!(plan(&router_b)[0], (record.id.to_string(), ReasonCode::ColdPick(noli_gateway::policy::ScheduleMode::YourOrder)), "b's block lifts");
    // A newer rejection anywhere restores the block on b.
    block(&router_b, &record, crate::reactor::now_ms());
    assert_eq!(plan(&router_b)[0].0, "fallback-account");
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_authoritative_empty_model_windows_propagate_without_another_probe() {
    let usage = ClaudeUsage::new().await;
    let (a, b) = (claude_node("a", &usage), claude_node("b", &usage));
    let record = shared_claude(&[&a, &b]).await;
    let now = crate::reactor::now_ms();
    let mut model = passive(now - 1_000, 8_000, "allowed");
    model.windows[0].window = "weekly_scoped Synthetic model".into();
    model.windows[0].limit_window_seconds = Some(604_800);
    a.worker.share(&record.id, model.clone()).await.unwrap();
    QuotaReader::new(a.store.clone()).observe(&record.id, model).unwrap();
    for node in [&a, &b] {
        assert!(node.quota(&record).iter().any(|window| window.window.window == "weekly_scoped Synthetic model"));
        polling(node, true);
    }
    usage.model_windows_complete.store(true, Ordering::SeqCst);
    bounded_step(&a, &record).await;
    assert_eq!(usage.count(), 1, "only the elected owner queries the native quota boundary");
    for node in [&a, &b] {
        assert!(!node.quota(&record).iter().any(|window| window.window.window == "weekly_scoped Synthetic model"),
            "an authoritative native empty model array removes the old bucket on every peer");
        assert_eq!(five_hour(node, &record).unwrap().0, Some(3_500));
        assert!(node.last(&record).snapshot.as_ref().unwrap().model_windows_complete);
    }
    let context = a.replica.telemetry_context(record.id.clone()).await.unwrap();
    let value = a.last(&record);
    value.verify(&context, &record.id).unwrap();
    let mut tampered = value.clone();
    tampered.snapshot.as_mut().unwrap().model_windows_complete = false;
    assert!(tampered.verify(&context, &record.id).is_err(), "model-set completeness belongs to the native signed result");
    b.step(&record).await;
    a.replica.telemetry_catchup("b").await.unwrap();
    assert_eq!(usage.count(), 1, "followers and catchup apply the signed snapshot without provider I/O");
    let mut delayed = passive(now - 2_000, 9_000, "allowed");
    delayed.windows[0].window = "weekly_scoped Synthetic model".into();
    a.worker.share(&record.id, delayed).await.unwrap();
    for node in [&a, &b] {
        assert!(!node.quota(&record).iter().any(|window| window.window.window == "weekly_scoped Synthetic model"),
            "older sparse observations cannot resurrect a native withdrawal");
    }
}
