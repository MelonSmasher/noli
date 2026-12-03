#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use axum::Router;
use noli_gateway::{
    accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope},
    auth::{AccessGrant, AccessProvider, AuthError, AuthHeader, SecretRef},
    catalog::DiscoveryWorker,
    ids::{AccountId, MachineId},
    policy::{ModelRef, RoleName, RoleRoute, RoutingPolicy},
    provider::{Channel, ProviderFamily, anthropic::AnthropicAdapter},
    quota::{CreditBalance, QuotaObservation, QuotaReader, QuotaSource, QuotaWindow},
};
use noli_ui_api::gateway::{GatewayItem, PolicyView, RolePreview};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio_util::sync::CancellationToken;

#[path = "../../noli-core/examples/forge_approvals_smoke.rs"]
mod approval_records;

// This credential is generated for a loopback-only test, never read from the
// user's vault and never emitted in assertions, output or captured headers.
struct LoopbackAccess;
#[async_trait::async_trait]
impl AccessProvider for LoopbackAccess {
    async fn access(&self, _: &AccountId) -> std::result::Result<AccessGrant, AuthError> {
        Ok(AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Header {
            name: "x-api-key".parse().unwrap(), value: uuid::Uuid::new_v4().to_string().into(),
        }, expires_ms: None })
    }
    fn invalidate(&self, _: &AccountId) {}
}

struct Fixture {
    runtime: Arc<Runtime>,
    _dir: tempfile::TempDir,
    upstream: tokio::task::JoinHandle<()>,
    /// Every request the metered adapter sends (built-in discovery is local).
    requests: Arc<AtomicUsize>,
    discovery: DiscoveryWorker,
    account: AccountRecord,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.runtime.gateway.shutdown();
        self.upstream.abort();
    }
}
impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::with_factory(
            Arc::new(noli_core::Core::open_in_memory().unwrap()),
            crate::runtime::RuntimeConfig {
                identity: crate::runtime::ServerIdentity {
                    server_id: "catalog-refresh-smoke".into(), server_version: "test".into(), started_ms: 0,
                },
                data_dir: dir.path().into(),
                host: noli_host::Host::local(),
                launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()),
                omp_path: None,
                secrets: Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json"))),
                live: Arc::new(|_, _| {}),
            },
            Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new())),
        ).unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let unexpected = requests.clone();
        let app = Router::new().fallback(move || {
            let unexpected = unexpected.clone();
            async move {
                unexpected.fetch_add(1, Ordering::SeqCst);
                axum::http::StatusCode::NOT_FOUND
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let upstream = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let adapter = Arc::new(AnthropicAdapter::with_base_url(format!("http://{address}/").parse().unwrap()).unwrap());
        runtime.gateway.catalog().unwrap().replace(adapter);
        let id = AccountId::new("catalog-smoke-account");
        let account = AccountRecord {
            id: id.clone(), family: ProviderFamily::Anthropic, channel: Channel::ApiKey { workspace_id: None },
            label: "Stable account".into(), plan: None, secret: SecretRef::for_account(&id),
            state: AccountState::Ready, origin: MachineId::new("smoke-machine"),
            sync: SecretSyncScope::ThisMachine, created_ms: 1, updated_ms: 1,
        };
        runtime.gateway.store().unwrap().upsert(account.clone()).unwrap();
        let discovery = DiscoveryWorker::new(runtime.gateway.catalog().unwrap().clone(), Arc::new(LoopbackAccess));
        discovery.refresh_at(now_ms(), &CancellationToken::new()).await.unwrap();
        assert_eq!(requests.load(Ordering::SeqCst), 0, "metered Anthropic discovery publishes the built-in catalog without any request");
        let store = runtime.gateway.store().unwrap();
        let mut policy = RoutingPolicy::default();
        policy.roles.insert(RoleName::new("default"), RoleRoute { primary: ModelRef::new("claude-sonnet-4-5"), effort: None, fallbacks: vec![] });
        store.set_policy(store.policy().unwrap().revision, policy).unwrap();
        runtime.gateway.start_publications_for_test();
        runtime.gateway.auth().unwrap().publish_accounts().await.unwrap();
        runtime.server_info.send_replace(Some(ui::ServerInfo {
            server_id: "catalog-refresh-smoke".into(), mesh_machine_id: None, context_reference_api: 1,
            source_revision: uuid::Uuid::now_v7().to_string(), publication: ui::ServerInfoPublication::Full,
            forge_approval_inputs: Vec::new(), forge_approval_revision: 0,
            server_version: "test".into(), wire_version: noli_wire::WIRE_VERSION,
            ui_api_version: ui::UI_API_VERSION, agent_protocol_version: noli_protocol::PROTOCOL_VERSION,
            hostname: "smoke".into(), os: "test".into(), arch: "test".into(), home: String::new(),
            started_ms: 0, database: runtime.core().status().unwrap(), agents: vec![], git_version: None,
            forges: vec![], terminal_editors: vec![], checked_ms: 0,
            model_catalogs: BTreeMap::new(), omp_setup: runtime.setup_state(),
        }));
        Self { runtime, _dir: dir, upstream, requests, discovery, account }
    }
    fn catalog(&self) -> ui::ModelCatalog {
        self.runtime.model_catalogs().get("default").cloned().unwrap_or_default()
    }
    async fn wait_catalog(&self, expected: impl Fn(&ui::ModelCatalog) -> bool) {
        let mut updates = self.runtime.server_info();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let catalog = self.catalog();
                if !catalog.refreshing && catalog.fetched_ms.is_some() && expected(&catalog) { return; }
                updates.changed().await.unwrap();
            }
        }).await.expect("the actual Runtime projection publishes changed dependencies");
    }
}

// Exact pre-fix wake/refresh predicate, kept in test code only. The driver can
// rerun the same no-churn contract with NOLI_CATALOG_REFRESH_LEGACY_CONTROL=1;
// it must fail, showing this oracle catches the user's original flashing state.
async fn legacy_worker(runtime: std::sync::Weak<Runtime>) {
    let Some(rt) = runtime.upgrade() else { return };
    let mut gateway = rt.gateway.subscribe();
    let relevant = |snapshot: &crate::gateway::GatewaySnapshot| {
        [crate::gateway::StateKey::Accounts, crate::gateway::StateKey::Policy]
            .map(|key| snapshot.get(&key).cloned())
    };
    let mut published = relevant(&gateway.borrow());
    let mut generation = rt.gateway.store().ok().map(|store| store.catalog_generation());
    rt.refresh_model_catalog().await;
    let cancel = rt.gateway.cancellation();
    drop(rt);
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut next_refresh = tokio::time::Instant::now() + REFRESH_EVERY;
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            changed = gateway.changed() => { if changed.is_err() { return } },
            _ = interval.tick() => {},
        }
        let Some(rt) = runtime.upgrade() else { return };
        let next = relevant(&gateway.borrow());
        let current = rt.gateway.store().ok().map(|store| store.catalog_generation());
        if next != published || current != generation || tokio::time::Instant::now() >= next_refresh {
            published = next;
            generation = current;
            rt.refresh_model_catalog().await;
            next_refresh = tokio::time::Instant::now() + REFRESH_EVERY;
        }
    }
}

#[tokio::test]
async fn repeated_quota_and_account_publication_does_not_churn_real_runtime_catalog() {
    let f = Fixture::new().await;
    let weak = Arc::downgrade(&f.runtime);
    let worker = if std::env::var_os("NOLI_CATALOG_REFRESH_LEGACY_CONTROL").is_some() {
        tokio::spawn(legacy_worker(weak))
    } else {
        tokio::spawn(Runtime::run_model_catalog(weak))
    };
    let sonnet = |catalog: &ui::ModelCatalog| catalog.models.iter().any(|model| model.id == "noli-anthropic/claude-sonnet-4-5");
    f.wait_catalog(|catalog| sonnet(catalog) && !catalog.roles.is_empty()).await;
    let before = f.catalog();
    let cached = std::fs::read(f.runtime.catalog_path("default")).unwrap();
    let mut updates = f.runtime.server_info();
    updates.borrow_and_update();
    let quota = QuotaReader::new(f.runtime.gateway.store().unwrap().clone());
    let generation = f.runtime.gateway.store().unwrap().catalog_generation();
    let at = now_ms();
    for sequence in 1..=6 {
        quota.observe(&f.account.id, QuotaObservation {
            windows: vec![QuotaWindow { window: "5h".into(), used_bp: Some(10_000), resets_ms: Some(at + 18_000_000), limit_window_seconds: Some(18_000) }],
            credits: vec![CreditBalance { label: "Extra usage".into(), balance: Some(100.0 - sequence as f64), used: None, limit: None, unit: "credits".into(), unlimited: None, enabled: Some(true) }],
            retry_after_ms: None, observed_ms: at + sequence, source: QuotaSource::Probe,
            unified: None,
        }).unwrap();
        f.runtime.gateway.store().unwrap().upsert(f.account.clone()).unwrap();
        let mut timestamp = f.account.clone();
        timestamp.updated_ms += sequence;
        f.runtime.gateway.store().unwrap().upsert(timestamp).unwrap();
        f.runtime.gateway.auth().unwrap().publish_accounts().await.unwrap();
        let result = tokio::time::timeout(Duration::from_millis(150), updates.changed()).await;
        assert!(result.is_err(), "quota/account publication must not emit a catalog refresh or spinner transition");
        assert_eq!(f.catalog(), before);
        assert_eq!(f.runtime.gateway.store().unwrap().catalog_generation(), generation);
        assert_eq!(std::fs::read(f.runtime.catalog_path("default")).unwrap(), cached, "unchanged projection must not rewrite its disk cache");
    }
    // Saturated forecasts advance with read time even without a new observation.
    let account_before = f.runtime.gateway.auth().unwrap().list().await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    let account_after = f.runtime.gateway.auth().unwrap().list().await.unwrap();
    assert_ne!(account_before[0].quota[0].depletion_ms, account_after[0].quota[0].depletion_ms, "negative control contains the time-dependent field that caused continuous DTO churn");
    f.runtime.gateway.auth().unwrap().publish_accounts().await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(150), updates.changed()).await.is_err());

    // Policy revision/preview-only publications are independently covered by
    // policy_publication_metadata_does_not_change_catalog_dependencies below.
    assert_eq!(f.requests.load(Ordering::SeqCst), 0, "quota/account publication and saturated forecasts must not call any provider route");

    // An explicit discovery republishes the unchanged built-in list: no I/O,
    // no catalog churn.
    f.discovery.refresh_at(now_ms(), &CancellationToken::new()).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(150), updates.changed()).await.is_err());
    assert_eq!(f.requests.load(Ordering::SeqCst), 0);
    let mut changed = f.runtime.gateway.store().unwrap().policy().unwrap();
    changed.policy.roles.insert(RoleName::new("slow"), RoleRoute { primary: ModelRef::new("claude-sonnet-4-5"), effort: Some(noli_gateway::Effort::High), fallbacks: vec![] });
    changed.policy.favorite_models.insert("claude-sonnet-4-5".into(), true);
    changed.policy.default_effort = "high".into();
    f.runtime.gateway.store().unwrap().set_policy(changed.revision, changed.policy).unwrap();
    f.wait_catalog(|catalog| catalog.default_effort == "high"
        && catalog.roles.iter().any(|role| role.name == "slow" && role.thinking.as_deref() == Some("high"))
        && catalog.favorites == ["noli-anthropic/claude-sonnet-4-5"]).await;
    let mut disabled = f.runtime.gateway.store().unwrap().get(&f.account.id).unwrap();
    let projected_before_disable = f.catalog();
    disabled.state = AccountState::Disabled;
    f.runtime.gateway.store().unwrap().upsert(disabled.clone()).unwrap();
    f.wait_catalog(|catalog| catalog != &projected_before_disable && catalog.models.is_empty()).await;
    disabled.state = AccountState::NeedsSignIn { reason: "Test sign-in expired".into() };
    let projected_before_signin = f.catalog();
    f.runtime.gateway.store().unwrap().upsert(disabled.clone()).unwrap();
    f.wait_catalog(|catalog| catalog != &projected_before_signin && catalog.models.is_empty() && catalog.error.is_some()).await;
    disabled.state = AccountState::Ready;
    let projected_before_ready = f.catalog();
    f.runtime.gateway.store().unwrap().upsert(disabled).unwrap();
    f.wait_catalog(|catalog| catalog != &projected_before_ready && sonnet(catalog) && catalog.error.is_none()).await;
    assert_eq!(f.requests.load(Ordering::SeqCst), 0, "local projection and real policy/security changes never invoke the provider adapter");
    f.runtime.gateway.shutdown();
    tokio::time::timeout(Duration::from_secs(2), worker).await.unwrap().unwrap();
    println!("CATALOG_REFRESH_SMOKE_OK; QUOTA_PUBLICATIONS=7; DISCOVERY_REQUESTS=0; PROJECTION_OUTBOUND_REQUESTS=0; MODEL_POLICY_SECURITY_CHANGES=APPLIED");
}

#[tokio::test]
async fn policy_publication_metadata_does_not_change_catalog_dependencies() {
    let f = Fixture::new().await;
    let worker = tokio::spawn(Runtime::run_model_catalog(Arc::downgrade(&f.runtime)));
    f.wait_catalog(|catalog| !catalog.roles.is_empty()).await;
    let policy = f.runtime.gateway.store().unwrap().policy().unwrap().policy;
    let dto: ui::gateway::RoutingPolicyDto = serde_json::from_value(serde_json::to_value(policy).unwrap()).unwrap();
    let mut view = PolicyView {
        revision: 1, policy: dto.clone(), fleet_policy: dto,
        scope: noli_ui_api::gateway::PolicyScope::ThisMachine,
        overrides: vec![], conflicts: vec![], preview: vec![],
    };
    assert!(f.runtime.gateway.publish(GatewayItem::Policy(view.clone())));
    let mut gateway = f.runtime.gateway.subscribe();
    let before = gateway.borrow_and_update().get(&crate::gateway::StateKey::Policy).cloned();
    let mut updates = f.runtime.server_info();
    updates.borrow_and_update();
    view.revision += 1;
    view.preview.push(RolePreview {
        suggested: false, role_label: "Default".into(), model_label: "Stable model".into(),
        account_label: "New machine label".into(), fallback_labels: vec![],
    });
    assert!(f.runtime.gateway.publish(GatewayItem::Policy(view)));
    tokio::time::timeout(Duration::from_secs(3), gateway.changed()).await.unwrap().unwrap();
    assert_ne!(gateway.borrow().get(&crate::gateway::StateKey::Policy), before.as_ref(), "the original full-DTO predicate sees this as a refresh");
    assert!(tokio::time::timeout(Duration::from_millis(150), updates.changed()).await.is_err(), "metadata-only publications must not refresh the picker");

    let store = f.runtime.gateway.store().unwrap();
    let mut settings = store.policy().unwrap();
    settings.policy.default_effort = "high".into();
    store.set_policy(settings.revision, settings.policy).unwrap();
    f.wait_catalog(|catalog| catalog.default_effort == "high").await;
    f.runtime.gateway.shutdown();
    worker.await.unwrap();
}

#[tokio::test]
async fn complete_server_publications_preserve_only_approval_continuity() {
    let fixture = Fixture::new().await;
    let runtime = &fixture.runtime;
    // Seed loaded catalogs and native origin descriptors before checking no-op writers.
    runtime.publish_catalogs();
    runtime.publish_forge_accounts().unwrap();
    let mut updates = runtime.server_info();
    let initial = updates.borrow_and_update().clone().unwrap();

    runtime.update_setup(|_| {});
    runtime.publish_catalogs();
    runtime.publish_forge_accounts().unwrap();
    runtime.publish_forge_approvals().unwrap();
    assert!(!updates.has_changed().unwrap(), "unchanged writers must not mint source revisions or wake clients");

    runtime.update_setup(|state| state.update.error = Some("Publication control".into()));
    let setup = updates.borrow_and_update().clone().unwrap();
    assert_eq!(setup.publication, ui::ServerInfoPublication::Full);
    assert_ne!(setup.source_revision, initial.source_revision);
    runtime.update_catalog("publication-test", |catalog| catalog.error = Some("Catalog control".into()));
    let catalog = updates.borrow_and_update().clone().unwrap();
    assert_eq!(catalog.publication, ui::ServerInfoPublication::Full);
    assert_ne!(catalog.source_revision, setup.source_revision);

    let scenario = approval_records::setup(runtime.core(), false).unwrap();
    runtime.publish_forge_accounts().unwrap();
    let accounts = updates.borrow_and_update().clone().unwrap();
    assert_eq!(accounts.publication, ui::ServerInfoPublication::Full);
    assert_ne!(accounts.source_revision, catalog.source_revision);
    assert!(!accounts.forges.is_empty());
    runtime.publish_forge_accounts().unwrap();
    assert!(!updates.has_changed().unwrap());

    let view = runtime.core().forge_approval_prepare(&scenario.identity, &scenario.owner,
        now_ms() + 60_000, now_ms, || true).unwrap();
    runtime.publish_forge_approvals().unwrap();
    let prepared = updates.borrow_and_update().clone().unwrap();
    assert_eq!(prepared.publication, ui::ServerInfoPublication::ForgeApprovals);
    assert_eq!(prepared.source_revision, accounts.source_revision);
    let mut approval_only = accounts.clone();
    approval_only.forge_approval_inputs.clone_from(&prepared.forge_approval_inputs);
    approval_only.forge_approval_revision = prepared.forge_approval_revision;
    approval_only.publication = ui::ServerInfoPublication::ForgeApprovals;
    assert_eq!(prepared, approval_only, "approval publication must preserve every full-source field");
    assert_eq!(prepared.forges, accounts.forges);
    assert_eq!(prepared.model_catalogs, catalog.model_catalogs);
    assert_eq!(prepared.omp_setup, setup.omp_setup);
    assert_eq!(prepared.forge_approval_inputs.len(), 1);
    assert_eq!(prepared.forge_approval_inputs[0].subject, scenario.owner.subject);

    // A receiver which misses Full still receives a complete source in the next Approval frame.
    runtime.update_setup(|state| state.update.error = Some("Coalesced source change".into()));
    runtime.core().forge_approval_decide(&scenario.user, &approval_records::answer(&view, false), now_ms, || true).unwrap();
    runtime.publish_forge_approvals().unwrap();
    let coalesced = updates.borrow_and_update().clone().unwrap();
    assert_eq!(coalesced.publication, ui::ServerInfoPublication::ForgeApprovals);
    assert_ne!(coalesced.source_revision, prepared.source_revision);
    assert_eq!(coalesced.omp_setup.update.error.as_deref(), Some("Coalesced source change"));
    assert_eq!(coalesced.forges, accounts.forges);
    assert!(coalesced.forge_approval_inputs.is_empty());

    // A fresh full read is promoted to the watch once; an unchanged second read is quiet.
    let current = runtime.current_server_info().await.unwrap();
    assert_eq!(current.publication, ui::ServerInfoPublication::Full);
    assert_eq!(current, updates.borrow_and_update().clone().unwrap());
    let repeated = runtime.current_server_info().await.unwrap();
    assert_eq!(repeated, current);
    assert!(!updates.has_changed().unwrap());

    let mut legacy = serde_json::to_value(&current).unwrap();
    legacy.as_object_mut().unwrap().remove("source_revision");
    legacy.as_object_mut().unwrap().remove("publication");
    let decoded: ui::ServerInfo = serde_json::from_value(legacy).unwrap();
    assert!(decoded.source_revision.is_empty());
    assert_eq!(decoded.publication, ui::ServerInfoPublication::Full);
    let encoded = serde_json::to_value(&coalesced).unwrap();
    assert_eq!(encoded["publication"], "forge_approvals");
}

#[tokio::test]
async fn equal_head_expiry_publishes_without_replacing_source() {
    let fixture = Fixture::new().await;
    let runtime = &fixture.runtime;
    let scenario = approval_records::setup(runtime.core(), false).unwrap();
    runtime.core().forge_approval_prepare(&scenario.identity, &scenario.owner, 1000, || 100, || true).unwrap();
    let (inputs, revision) = runtime.core().forge_pending_approval_snapshot(100).unwrap();
    assert_eq!(inputs.len(), 1);
    // Seed the complete watch from an actual earlier Core observation. No production clock hook.
    runtime.server_info.send_modify(|latest| {
        let info = latest.as_mut().unwrap();
        info.forge_approval_inputs = inputs;
        info.forge_approval_revision = revision;
    });
    let mut updates = runtime.server_info();
    let before = updates.borrow_and_update().clone().unwrap();
    runtime.publish_forge_approvals().unwrap();
    let expired = updates.borrow_and_update().clone().unwrap();
    assert_eq!(expired.forge_approval_revision, revision);
    assert!(expired.forge_approval_inputs.is_empty());
    assert_eq!(expired.publication, ui::ServerInfoPublication::ForgeApprovals);
    assert_eq!(expired.source_revision, before.source_revision);
    let mut expected = before.clone();
    expected.forge_approval_inputs.clear();
    expected.publication = ui::ServerInfoPublication::ForgeApprovals;
    assert_eq!(expired, expected, "expiry may not replace any full-source observation");
    runtime.publish_forge_approvals().unwrap();
    assert!(!updates.has_changed().unwrap());

    // A numeric older head must not overwrite a newer canonical observation.
    runtime.server_info.send_modify(|latest| latest.as_mut().unwrap().forge_approval_revision = revision + 1);
    updates.borrow_and_update();
    runtime.publish_forge_approvals().unwrap();
    assert!(!updates.has_changed().unwrap());
    assert_eq!(updates.borrow().as_ref().unwrap().forge_approval_revision, revision + 1);
    assert_eq!(updates.borrow().as_ref().unwrap().source_revision, before.source_revision);
}

#[tokio::test]
async fn delayed_probe_commit_keeps_current_independent_publications() {
    let fixture = Fixture::new().await;
    let runtime = &fixture.runtime;
    runtime.publish_catalogs();
    let mut updates = runtime.server_info();
    let mut delayed_probe = updates.borrow_and_update().clone().unwrap();
    delayed_probe.hostname = "fresh probe hostname".into();
    let old_database = delayed_probe.database.clone();

    runtime.update_setup(|state| state.update.error = Some("New setup state".into()));
    runtime.update_catalog("default", |catalog| catalog.error = Some("New catalog state".into()));
    let scenario = approval_records::setup(runtime.core(), false).unwrap();
    runtime.publish_forge_accounts().unwrap();
    runtime.core().forge_approval_prepare(&scenario.identity, &scenario.owner,
        now_ms() + 60_000, now_ms, || true).unwrap();
    runtime.publish_forge_approvals().unwrap();
    let before_commit = updates.borrow_and_update().clone().unwrap();
    assert_eq!(before_commit.publication, ui::ServerInfoPublication::ForgeApprovals);
    let current_database = runtime.core().status().unwrap();
    assert_ne!(current_database, old_database, "the delayed probe must contain genuinely stale database state");

    let committed = runtime.publish_server_info(delayed_probe).unwrap();
    assert!(updates.has_changed().unwrap());
    assert_eq!(committed, updates.borrow_and_update().clone().unwrap());
    assert_eq!(committed.publication, ui::ServerInfoPublication::Full);
    assert_ne!(committed.source_revision, before_commit.source_revision);
    assert_eq!(committed.hostname, "fresh probe hostname");
    assert_eq!(committed.database, current_database);
    assert_eq!(committed.forges, before_commit.forges);
    assert_eq!(committed.forge_approval_inputs, before_commit.forge_approval_inputs);
    assert_eq!(committed.forge_approval_revision, before_commit.forge_approval_revision);
    assert_eq!(committed.model_catalogs, before_commit.model_catalogs);
    assert_eq!(committed.omp_setup, before_commit.omp_setup);
}

#[tokio::test]
async fn unchanged_direct_acquisition_does_not_republish_approval_frame() {
    let fixture = Fixture::new().await;
    let runtime = &fixture.runtime;
    let scenario = approval_records::setup(runtime.core(), false).unwrap();
    // Real expiry changes canonical membership without moving the database head.
    runtime.core().forge_approval_prepare(&scenario.identity, &scenario.owner, 1000, || 100, || true).unwrap();
    let mut updates = runtime.server_info();
    let mut full = runtime.current_server_info().await.unwrap();
    let database = full.database.clone();
    let (earlier_inputs, head) = runtime.core().forge_pending_approval_snapshot(100).unwrap();
    assert_eq!(earlier_inputs.len(), 1);
    full.forge_approval_inputs = earlier_inputs;
    full.forge_approval_revision = head;
    runtime.server_info.send_replace(Some(full));
    runtime.publish_forge_approvals().unwrap();
    let approval_frame = updates.borrow_and_update().clone().unwrap();
    assert_eq!(approval_frame.publication, ui::ServerInfoPublication::ForgeApprovals);
    assert_eq!(approval_frame.database, database);
    let direct = runtime.current_server_info().await.unwrap();
    let mut expected = approval_frame.clone();
    expected.publication = ui::ServerInfoPublication::Full;
    assert_eq!(direct, expected);
    assert!(!updates.has_changed().unwrap(), "an unchanged direct read must not invalidate other clients");
    assert_eq!(updates.borrow().as_ref().unwrap(), &approval_frame);
}

#[tokio::test]
async fn first_and_unstamped_publications_acquire_complete_source() {
    let fixture = Fixture::new().await;
    let runtime = &fixture.runtime;
    let template = runtime.server_info.borrow().clone().unwrap();
    runtime.server_info.send_replace(None);
    runtime.update_setup(|state| state.update.error = Some("Before first probe".into()));
    runtime.update_catalog("default", |catalog| catalog.error = Some("Before first probe".into()));
    let scenario = approval_records::setup(runtime.core(), false).unwrap();
    runtime.core().forge_approval_prepare(&scenario.identity, &scenario.owner,
        now_ms() + 60_000, now_ms, || true).unwrap();
    runtime.publish_forge_accounts().unwrap();
    runtime.publish_forge_approvals().unwrap();
    assert!(runtime.server_info.borrow().is_none());

    let first = runtime.publish_server_info(template).unwrap();
    assert_eq!(first.publication, ui::ServerInfoPublication::Full);
    assert!(!first.source_revision.is_empty());
    assert_eq!(first.model_catalogs, runtime.model_catalogs());
    assert_eq!(first.omp_setup, runtime.setup_state());
    assert_eq!(first.forges, runtime.forge_accounts().connections().unwrap());
    assert_eq!(first.forge_approval_inputs.len(), 1);
    assert_eq!(first.database, runtime.core().status().unwrap());
    let mut reconnect = runtime.server_info();
    assert_eq!(reconnect.borrow_and_update().as_ref(), Some(&first));
    assert_eq!(runtime.publish_server_info(first.clone()).unwrap(), first);
    assert!(!reconnect.has_changed().unwrap());

    // An unstamped legacy snapshot cannot establish source continuity, even if values match.
    let mut unstamped = first.clone();
    unstamped.source_revision.clear();
    runtime.server_info.send_replace(Some(unstamped));
    reconnect.borrow_and_update();
    runtime.update_setup(|_| {});
    assert!(reconnect.has_changed().unwrap());
    let adopted = reconnect.borrow_and_update().clone().unwrap();
    assert_eq!(adopted.publication, ui::ServerInfoPublication::Full);
    assert!(!adopted.source_revision.is_empty());
    assert_ne!(adopted.source_revision, first.source_revision);
    let mut expected = first;
    expected.source_revision.clone_from(&adopted.source_revision);
    assert_eq!(adopted, expected);
}

#[tokio::test]
async fn activation_setup_publication_drops_previous_runtime_catalog() {
    let fixture = Fixture::new().await;
    let runtime = &fixture.runtime;
    runtime.refresh_model_catalog().await;
    let baseline = runtime.current_server_info().await.unwrap();
    let catalog = baseline.model_catalogs.get("default").unwrap();
    assert!(!catalog.models.is_empty());
    assert!(!catalog.roles.is_empty());
    let mut updates = runtime.server_info();
    updates.borrow_and_update();

    // The activation path clears the actual cache immediately before updating setup.
    // Do not publish catalogs separately: that would hide a stale setup Full frame.
    runtime.model_catalogs.lock().clear();
    runtime.update_setup(|state| {
        state.update.current_version = Some("99.0.0".into());
        state.bridge_update.current_version = Some("99.0.0".into());
    });
    assert!(updates.has_changed().unwrap());
    let activated = updates.borrow_and_update().clone().unwrap();
    assert_eq!(activated.publication, ui::ServerInfoPublication::Full);
    assert!(!activated.source_revision.is_empty());
    assert_ne!(activated.source_revision, baseline.source_revision);
    assert!(activated.model_catalogs.is_empty(), "new runtime authority must not retain previous model or role choices");
    assert_eq!(activated.model_catalogs, runtime.model_catalogs());
    assert_eq!(activated.omp_setup, runtime.setup_state());
    assert_eq!(activated.omp_setup.update.current_version.as_deref(), Some("99.0.0"));
    assert_eq!(activated.omp_setup.bridge_update.current_version.as_deref(), Some("99.0.0"));

    assert_eq!(runtime.current_server_info().await.unwrap(), activated);
    assert!(!updates.has_changed().unwrap(), "current acquisition must not repair an incomplete setup publication");
    assert_eq!(runtime.publish_server_info(baseline).unwrap(), activated);
    assert!(!updates.has_changed().unwrap(), "a delayed probe cannot resurrect the cleared runtime catalog");
    runtime.update_setup(|_| {});
    assert_eq!(runtime.current_server_info().await.unwrap(), activated);
    assert!(!updates.has_changed().unwrap());
}

#[tokio::test]
async fn full_publishers_observe_catalog_clear_even_when_their_own_fields_are_unchanged() {
    let fixture = Fixture::new().await;
    let runtime = &fixture.runtime;
    runtime.refresh_model_catalog().await;
    runtime.update_setup(|state| state.update.current_version = Some("99.0.0".into()));
    runtime.current_server_info().await.unwrap();
    let populated = fixture.catalog();
    assert!(!populated.models.is_empty());
    assert!(!populated.roles.is_empty());
    let mut updates = runtime.server_info();

    for publisher in ["current", "setup", "accounts", "catalogs"] {
        runtime.update_catalog("default", |catalog| *catalog = populated.clone());
        let before = updates.borrow_and_update().clone().unwrap();
        assert!(!before.model_catalogs.is_empty());
        runtime.model_catalogs.lock().clear();
        match publisher {
            "current" => { runtime.current_server_info().await.unwrap(); },
            "setup" => runtime.update_setup(|_| {}),
            "accounts" => runtime.publish_forge_accounts().unwrap(),
            "catalogs" => runtime.publish_catalogs(),
            _ => unreachable!(),
        }
        assert!(updates.has_changed().unwrap(), "{publisher} must observe actual catalog invalidation");
        let cleared = updates.borrow_and_update().clone().unwrap();
        assert_eq!(cleared.publication, ui::ServerInfoPublication::Full);
        assert!(!cleared.source_revision.is_empty());
        assert_ne!(cleared.source_revision, before.source_revision);
        assert!(cleared.model_catalogs.is_empty(), "{publisher} retained old model/role choices");
        assert_eq!(cleared.model_catalogs, runtime.model_catalogs());
        assert_eq!(cleared.omp_setup, runtime.setup_state());
        assert_eq!(cleared.omp_setup, before.omp_setup);
        assert_eq!(cleared.forges, before.forges);

        assert_eq!(runtime.current_server_info().await.unwrap(), cleared);
        runtime.update_setup(|_| {});
        runtime.publish_forge_accounts().unwrap();
        runtime.publish_catalogs();
        assert!(!updates.has_changed().unwrap(), "unchanged full publishers must stay quiet after {publisher}");
    }
}
