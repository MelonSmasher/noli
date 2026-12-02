#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "support/catalog.rs"]
mod support;

use noli_gateway::{
    accounts::{AccountState, AccountStore, SecretSyncScope},
    ids::{AccountId, MachineId},
    ledger::store::GatewayStore,
    policy::{ModelRef, RoleName, RoleRoute},
    provider::{Channel, ProviderFamily},
    quota::{QuotaObservation, QuotaReader, QuotaSource, QuotaWindow},
};
use std::sync::Arc;

// A writer acknowledgement is sent before its outer revision accounting runs.
// This read-only barrier makes comparisons independent of that scheduling race.
fn revision(store: &GatewayStore) -> u64 {
    store.write_blocking(|_| Ok(())).unwrap();
    store.revision()
}

#[test]
fn identical_accounts_and_timestamp_only_updates_do_not_invalidate_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let mut record = support::account("stable", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    store.upsert(record.clone()).unwrap();
    let generation = store.catalog_generation();
    let written = revision(&store);
    for _ in 0..12 {
        store.upsert(record.clone()).unwrap();
    }
    assert_eq!(store.catalog_generation(), generation, "identical records are not catalog mutations");
    assert_eq!(revision(&store), written, "identical records must not write SQLite");
    record.updated_ms = 100;
    store.upsert(record.clone()).unwrap();
    assert_eq!(store.catalog_generation(), generation, "an observation timestamp is not a catalog input");
    assert!(revision(&store) > written, "timestamp updates remain durable");
    assert_eq!(store.get(&record.id), Some(record.clone()));
    drop(store);
    let reopened = GatewayStore::open(dir.path()).unwrap();
    assert_eq!(reopened.get(&record.id), Some(record));
}

#[test]
fn serialized_identical_upserts_publish_one_account_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let record = support::account("racing", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| store.upsert(record.clone()).unwrap());
        }
    });
    assert_eq!(store.catalog_generation(), 1, "writer-side comparison fences racing no-op callers");
    assert_eq!(revision(&store), 1);
    assert_eq!(store.get(&record.id), Some(record));
}

#[test]
fn account_metadata_and_security_changes_keep_invalidating_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let mut record = support::account("metadata", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    store.upsert(record.clone()).unwrap();
    let edits: [fn(&mut noli_gateway::accounts::AccountRecord); 8] = [
        |row| row.label = "Renamed account".into(),
        |row| row.plan = Some("Reported plan".into()),
        |row| row.channel = Channel::Subscription,
        |row| row.family = ProviderFamily::OpenAi,
        |row| row.state = AccountState::Disabled,
        |row| row.origin = MachineId::new("other-machine"),
        |row| row.sync = SecretSyncScope::Fleet,
        |row| row.created_ms = 10,
    ];
    for edit in edits {
        let previous = store.catalog_generation();
        edit(&mut record);
        store.upsert(record.clone()).unwrap();
        assert_eq!(store.catalog_generation(), previous + 1);
        assert_eq!(store.get(&record.id), Some(record.clone()));
    }
    let previous = store.catalog_generation();
    store.remove(&record.id).unwrap();
    assert_eq!(store.catalog_generation(), previous + 1);
    let written = revision(&store);
    store.remove(&record.id).unwrap();
    assert_eq!(store.catalog_generation(), previous + 1, "missing removal is a no-op");
    assert_eq!(revision(&store), written);
}

#[test]
fn quota_observations_do_not_invalidate_catalog_but_changed_plan_metadata_does() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let record = support::account("observed", ProviderFamily::Anthropic, Channel::Subscription);
    store.upsert(record.clone()).unwrap();
    let reader = QuotaReader::new(store.clone());
    let generation = store.catalog_generation();
    for observed_ms in 1..=12 {
        reader.observe(&record.id, QuotaObservation {
            windows: vec![QuotaWindow { window: "5h".into(), used_bp: Some(10_000), resets_ms: Some(1_000_000), limit_window_seconds: Some(18_000) }],
            credits: vec![], retry_after_ms: None, observed_ms, source: QuotaSource::Probe,
            unified: None,
        }).unwrap();
    }
    assert_eq!(store.catalog_generation(), generation);
    reader.observe_plan(&record.id, "Pro", 20).unwrap();
    assert_eq!(store.catalog_generation(), generation + 1);
    reader.observe_plan(&record.id, "Pro", 21).unwrap();
    assert_eq!(store.catalog_generation(), generation + 1, "plan observation freshness is not a catalog change");
    reader.observe_plan(&record.id, "Max", 19).unwrap();
    assert_eq!(store.catalog_generation(), generation + 1, "older metadata cannot regress a plan");
    reader.observe_plan(&record.id, "Max", 22).unwrap();
    assert_eq!(store.catalog_generation(), generation + 2);
    assert_eq!(store.get(&record.id).unwrap().plan.as_deref(), Some("Max"));
}

#[test]
fn discovery_noops_are_skipped_without_losing_freshness_or_failure_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let account = AccountId::new("discovery");
    store.upsert(support::account("discovery", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None })).unwrap();
    let models = vec![support::model("stable")];
    store.save_catalog_snapshot(&account, 100, Some(models.clone())).unwrap();
    let initial = store.catalog_snapshot(&account).unwrap().unwrap();
    let generation = store.catalog_generation();
    let written = revision(&store);
    store.save_catalog_snapshot(&account, 100, Some(models.clone())).unwrap();
    store.save_catalog_snapshot(&account, 99, Some(vec![support::model("obsolete")])).unwrap();
    assert_eq!(store.catalog_generation(), generation);
    assert_eq!(revision(&store), written);
    assert_eq!(store.catalog_snapshot(&account).unwrap().unwrap(), initial);
    store.save_catalog_snapshot(&account, 101, Some(models)).unwrap();
    assert_eq!(store.catalog_generation(), generation + 1, "last-good freshness remains a catalog input");
    store.save_catalog_snapshot(&account, 102, None).unwrap();
    assert_eq!(store.catalog_generation(), generation + 2);
    let failed = store.catalog_snapshot(&account).unwrap().unwrap();
    assert!(!failed.ok);
    assert_eq!(failed.last_good_ms, Some(101));
    assert_eq!(failed.models[0].id, "stable");
    let written = revision(&store);
    store.save_catalog_snapshot(&account, 102, None).unwrap();
    assert_eq!(store.catalog_generation(), generation + 2);
    assert_eq!(revision(&store), written);
    let mut changed = support::model("stable");
    changed.display_name = Some("New model label".into());
    store.save_catalog_snapshot(&account, 102, Some(vec![changed.clone()])).unwrap();
    assert_eq!(store.catalog_generation(), generation + 3, "same-time recovery and changed model metadata still publish");
    assert!(store.catalog_snapshot(&account).unwrap().unwrap().ok);
    changed.capabilities.as_mut().unwrap().context_window = Some(300_000);
    store.save_catalog_snapshot(&account, 102, Some(vec![changed])).unwrap();
    assert_eq!(store.catalog_generation(), generation + 4);
}

#[test]
fn typed_policy_edits_invalidate_catalog_even_without_ui_publication() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let before = store.policy().unwrap();
    let generation = store.catalog_generation();
    let identical = store.set_policy(before.revision, before.policy).unwrap();
    assert_eq!(store.catalog_generation(), generation, "a CAS revision alone is not a changed policy");
    let mut policy = identical.policy;
    policy.roles.insert(RoleName::new("default"), RoleRoute { primary: ModelRef::new("real-model"), effort: None, fallbacks: vec![] });
    let changed = store.set_policy(identical.revision, policy.clone()).unwrap();
    assert_eq!(store.catalog_generation(), generation + 1);
    assert!(store.set_policy(identical.revision, policy).is_err());
    assert_eq!(store.catalog_generation(), generation + 1, "rejected policy is not published");
    assert_eq!(store.policy().unwrap(), changed);
}

#[test]
fn catalog_snapshot_and_request_price_reads_finish_while_writer_is_blocked() {
    use noli_gateway::{catalog::CatalogStore, pricing::Pricing, canonical::WireProtocol};
    use std::{sync::mpsc, time::Duration};
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    store.upsert(support::account("reader", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None })).unwrap();
    store.save_catalog_snapshot(&AccountId::new("reader"), 0, Some(vec![support::model("claude-sonnet-5-5")])).unwrap();
    let catalog = CatalogStore::new(store.clone());
    catalog.register(support::MockAdapter::new(ProviderFamily::Anthropic, WireProtocol::AnthropicMessages, vec![])).unwrap();
    let (started, entered) = mpsc::channel();
    let (release, proceed) = mpsc::channel();
    let (finished, done) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| store.write_blocking(move |_| {
            started.send(()).unwrap();
            proceed.recv_timeout(Duration::from_secs(10)).unwrap();
            Ok(())
        }).unwrap());
        entered.recv_timeout(Duration::from_secs(10)).unwrap();
        scope.spawn(|| {
            let snapshot = catalog.snapshot(1).unwrap();
            let price = Pricing::new(store.clone()).at("anthropic/claude-sonnet-5-5", 1).unwrap();
            finished.send((snapshot.models(), price)).unwrap();
        });
        let result = done.recv_timeout(Duration::from_secs(2));
        release.send(()).unwrap();
        let (models, price) = result.expect("pure catalog/pricing reads must not enter the writer queue");
        assert_eq!(models.len(), 1);
        assert!(price.is_some(), "native prices were pinned by discovery, not by the read");
    });
}
