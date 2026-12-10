#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Reporting identity survives credential removal without reviving credentials.
use noli_gateway::{
    accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope},
    auth::SecretRef,
    caller::{CallerIdentity, CallerKind, TokenScope},
    canonical::{Count, UsageReport, WireProtocol},
    ids::{AccountId, AttemptId, MachineId, RequestId},
    ledger::{
        aggregate::{Bucket, Dimension, Machines, Query, Sum, Totals, UsageReader},
        retention::{HOURLY_RETENTION_MS, RAW_RETENTION_MS},
        store::GatewayStore,
        *,
    },
    policy::ScheduleMode,
    provider::{Channel, ProviderFamily},
    replica::usage::FleetUsageSource,
    router::ReasonCode,
    store::StoreError,
};
use rusqlite::{OptionalExtension, params};
use std::{collections::BTreeSet, sync::Arc};

const HOUR: i64 = 3_600_000;
const T0: i64 = 500_000 * HOUR;
const LOCAL: &str = "local";

fn database(error: impl std::fmt::Display) -> StoreError {
    StoreError::Database(error.to_string())
}
fn account(id: &str, family: ProviderFamily, channel: Channel, label: &str) -> AccountRecord {
    let id = AccountId::new(id);
    AccountRecord {
        secret: SecretRef::for_account(&id), id, family, channel, label: label.into(),
        plan: None, state: AccountState::Ready, origin: MachineId::new(LOCAL),
        sync: SecretSyncScope::Fleet, created_ms: T0, updated_ms: T0,
    }
}
fn oauth(store: &GatewayStore, id: &str, label: &str, email: &str) -> AccountRecord {
    let record = account(id, ProviderFamily::OpenAi, Channel::Subscription, label);
    store.upsert_with_identity(record.clone(), Some(email.into())).unwrap();
    record
}
fn query() -> Query {
    Query {
        from_ms: T0, to_ms: T0 + 24 * HOUR, machines: Machines::Fleet,
        accounts: None, models: None, thread_id: None, component: None,
    }
}
fn reader(store: &Arc<GatewayStore>) -> UsageReader {
    UsageReader::new(store.clone(), MachineId::new(LOCAL))
        .with_source(Arc::new(FleetUsageSource::new(LOCAL)))
}
// Same request/attempt shape as accounting.rs and usage_hour_projection.rs.
async fn complete(store: &GatewayStore, account: &AccountRecord, at: i64, input: u64) {
    let request = store.begin_request(NewRequest {
        id: RequestId::generate(), origin: MachineId::new(LOCAL),
        caller: CallerIdentity {
            machine: MachineId::new(LOCAL),
            kind: CallerKind::ManagedSession {
                thread_id: "thread".into(), binding_id: "binding".into(), native_session_id: "session".into(),
            },
            scope: TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX },
        },
        subagent_hint: None, project_id: Some("project".into()), fleet_project_id: None,
        client_protocol: WireProtocol::OpenAiResponses, requested_model: "model".into(),
        resolved_model: None, created_ms: at,
    }).await.unwrap();
    let attempt = store.begin_attempt(NewAttempt {
        id: AttemptId::generate(), request: request.clone(), n: 1,
        account: account.id.clone(), provider: account.family, channel: account.channel.clone(),
        upstream_model: "model".into(), upstream_protocol: WireProtocol::OpenAiResponses,
        route_reason: ReasonCode::ColdPick(ScheduleMode::Balanced), started_ms: at, injected_tools: Vec::new(),
    }).await.unwrap();
    store.finish_attempt(&attempt, AttemptOutcome {
        status: AttemptStatus::Succeeded, http_status: Some(200), error_class: None,
        failure: None, retry_after_ms: None, upstream_response_id: None,
        usage: UsageReport {
            input: Count::Reported(input), output: Count::Reported(input / 3), ..Default::default()
        },
        accounting: noli_gateway::pricing::normalize::AccountingReport {
            input: noli_gateway::pricing::normalize::Counter::Reported(input),
            output: noli_gateway::pricing::normalize::Counter::Reported(input / 3),
            ..Default::default()
        }, finished_ms: at + 20,
    }).await.unwrap();
    store.finish_request(&request, RequestOutcome {
        status: RequestStatus::Succeeded, resolved_model: None, first_byte_ms: None, finished_ms: at + 20,
    }).await.unwrap();
}
fn identity(store: &GatewayStore, id: &str) -> Option<(String, Option<String>, String)> {
    let id = id.to_owned();
    store.read_blocking(move |conn| {
        conn.query_row(
            "SELECT provider,email,label FROM usage_account_identity WHERE account_id=?1", [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).optional().map_err(database)
    }).unwrap()
}
fn refold_all(usage: &UsageReader) {
    while usage.refold(1_000, i64::MAX).unwrap().hours > 0 {}
}
fn assert_totals(totals: &Totals, requests: u64, input: u64) {
    assert_eq!((totals.requests, totals.attempts, totals.failures), (requests, requests, 0));
    assert_eq!(totals.input.value(), Some(input));
    assert_eq!(totals.output.value(), Some(input / 3));
    assert_eq!(totals.input.known, requests);
    assert_eq!(totals.output.known, requests);
}
fn assert_combined(usage: &UsageReader, old: &AccountRecord, current: &AccountRecord, detail: bool) {
    for filter in [None, Some(vec![old.id.to_string()]), Some(vec![current.id.to_string()]),
        Some(vec![old.id.to_string(), current.id.to_string()])] {
        let mut q = query();
        q.accounts = filter;
        let (totals, accounts, _) = usage.overview_with_accounts(q.clone()).unwrap();
        assert_totals(&totals, 2, 90);
        assert_eq!(accounts.len(), 1);
        assert_eq!((&accounts[0].key, &accounts[0].label), (&current.id.to_string(), &current.label));
        assert_eq!(accounts[0].totals, totals);
        let breakdown = usage.breakdown(q.clone(), Dimension::Account, 100).unwrap();
        assert_eq!(breakdown, accounts);
        let series = usage.series(q.clone(), Bucket::Day).unwrap();
        assert_eq!(series.len(), 1);
        assert_totals(&series[0].1, 2, 90);
        if detail {
            let (requests, next) = usage.requests(q, None, 100).unwrap();
            assert!(next.is_none());
            assert_eq!(requests.len(), 2);
            for request in requests {
                assert_eq!(request.attempts.len(), 1);
                assert_eq!(request.attempts[0].account_label, current.label);
                assert_eq!(request.bundle.groups.len(), 1);
                let dimensions = &request.bundle.groups[0].dimensions;
                assert_eq!(dimensions.account, current.id.to_string());
                assert_eq!(dimensions.account_label, current.label);
            }
        }
    }
}

#[tokio::test]
async fn relogin_associates_raw_projected_hourly_and_daily_usage_without_rewriting_ids() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let usage = reader(&store);
    usage.initialize().unwrap();
    let old = oauth(&store, "old-grant", "Original display name", "  Person@Example.COM\t");
    complete(&store, &old, T0 + 1_000, 30).await;
    // Materialize old reporting dimensions before the credential is removed.
    refold_all(&usage);
    let projection = || store.read_blocking(|conn| {
        let mut stmt = conn.prepare("SELECT key,totals FROM usage_hour_projection ORDER BY hour_ms,fleet,machine,key").map_err(database)?;
        stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .map_err(database)?.collect::<rusqlite::Result<Vec<_>>>().map_err(database)
    }).unwrap();
    let old_projection = projection();
    assert!(!old_projection.is_empty());
    store.remove(&old.id).unwrap();
    assert!(store.get(&old.id).is_none());
    assert_eq!(identity(&store, old.id.as_str()).unwrap().1.as_deref(), Some("person@example.com"));
    let current = oauth(&store, "fresh-grant", "Current display name", "person@example.com");
    assert_ne!(old.id, current.id);
    assert_ne!(old.secret, current.secret);
    for id in [&old.id, &current.id] {
        let mut q = query();
        q.accounts = Some(vec![id.to_string()]);
        let (totals, accounts, _) = usage.overview_with_accounts(q).unwrap();
        assert_totals(&totals, 1, 30);
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].key, current.id.to_string());
        assert_eq!(accounts[0].label, current.label);
    }
    assert_eq!(projection(), old_projection, "association changes reporting, not materialized usage");
    complete(&store, &current, T0 + 2_000, 60).await;
    // Dirty hours use raw rows; association must happen before account filtering.
    assert_combined(&usage, &old, &current, true);
    let raw_ids: Vec<String> = store.read_blocking(|conn| {
        let mut stmt = conn.prepare("SELECT account_id FROM attempts ORDER BY started_ms").map_err(database)?;
        stmt.query_map([], |row| row.get(0)).map_err(database)?.collect::<rusqlite::Result<_>>().map_err(database)
    }).unwrap();
    assert_eq!(raw_ids, [old.id.to_string(), current.id.to_string()]);
    refold_all(&usage);
    assert_combined(&usage, &old, &current, true);
    assert_eq!(store.retain_usage(T0 + RAW_RETENTION_MS + HOUR, 100).await.unwrap().requests, 2);
    assert_combined(&usage, &old, &current, false);
    refold_all(&usage);
    assert_combined(&usage, &old, &current, false);
    assert!(store.retain_usage(T0 + HOURLY_RETENTION_MS + 24 * HOUR, 100).await.unwrap().hours > 0);
    assert_combined(&usage, &old, &current, false);
    refold_all(&usage);
    assert_combined(&usage, &old, &current, false);
    assert!(store.get(&old.id).is_none(), "reporting association never restores a credential");
}

#[tokio::test]
async fn identity_survives_reopen_and_label_edits_without_changing_authenticated_email() {
    let dir = tempfile::tempdir().unwrap();
    let old;
    {
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        old = oauth(&store, "old", "Original", " Person@Example.COM ");
        complete(&store, &old, T0 + 1_000, 30).await;
        let mut renamed = old.clone();
        renamed.label = "different@example.net".into();
        store.upsert(renamed.clone()).unwrap();
        assert_eq!(identity(&store, "old").unwrap(), ("open_ai".into(), Some("person@example.com".into()), renamed.label));
        renamed.label = "Final old display".into();
        assert!(store.upsert_if(renamed.clone(), Arc::new(|| true)).unwrap());
        assert_eq!(identity(&store, "old").unwrap().1.as_deref(), Some("person@example.com"));
        assert_eq!(identity(&store, "old").unwrap().2, renamed.label);
        let mut rejected = renamed.clone();
        rejected.label = "Rejected".into();
        assert!(!store.upsert_if(rejected, Arc::new(|| false)).unwrap());
        assert_eq!(identity(&store, "old").unwrap().2, renamed.label);
        store.remove(&old.id).unwrap();
    }
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    assert!(store.get(&old.id).is_none());
    assert_eq!(identity(&store, "old").unwrap(), ("open_ai".into(), Some("person@example.com".into()), "Final old display".into()));
    let current = oauth(&store, "new", "Current", "PERSON@example.com");
    complete(&store, &current, T0 + 2_000, 60).await;
    assert_combined(&reader(&store), &old, &current, true);
}

#[test]
fn unchanged_identity_writes_and_reporting_reads_do_not_publish_revisions() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let record = oauth(&store, "account", "Display", "person@example.com");
    let usage = reader(&store);
    usage.initialize().unwrap();
    let revision = store.revision();
    store.upsert_with_identity(record.clone(), Some("  PERSON@EXAMPLE.COM\t".into())).unwrap();
    store.upsert(record.clone()).unwrap();
    assert!(store.upsert_if(record.clone(), Arc::new(|| true)).unwrap());
    store.upsert_with_identity(record.clone(), None).unwrap();
    assert_eq!(identity(&store, record.id.as_str()).unwrap().1.as_deref(), Some("person@example.com"));
    usage.overview_with_accounts(query()).unwrap();
    usage.breakdown(query(), Dimension::Account, 100).unwrap();
    usage.series(query(), Bucket::Hour).unwrap();
    usage.requests(query(), None, 100).unwrap();
    assert_eq!(store.revision(), revision, "no-op metadata writes and read-time association must stay idle");
}

#[tokio::test]
async fn provider_email_and_untrusted_labels_do_not_alias_unrelated_accounts() {
    let cases = [
        (ProviderFamily::Anthropic, Channel::Subscription, Some("same@example.com"), Some("same@example.com"), "Shared"),
        (ProviderFamily::OpenAi, Channel::Subscription, Some("same@example.com"), Some("other@example.com"), "Shared"),
        (ProviderFamily::OpenAi, Channel::Subscription, None, None, "Work"),
        (ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None }, None, None, "same@example.com"),
    ];
    for (family, channel, old_email, new_email, label) in cases {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let old = account("old", ProviderFamily::OpenAi, channel.clone(), label);
        store.upsert_with_identity(old.clone(), old_email.map(str::to_owned)).unwrap();
        complete(&store, &old, T0 + 1_000, 30).await;
        store.remove(&old.id).unwrap();
        let current = account("new", family, channel, label);
        store.upsert_with_identity(current.clone(), new_email.map(str::to_owned)).unwrap();
        complete(&store, &current, T0 + 2_000, 60).await;
        let usage = reader(&store);
        usage.initialize().unwrap();
        for projected in [false, true] {
            if projected { refold_all(&usage); }
            let rows = usage.breakdown(query(), Dimension::Account, 100).unwrap();
            assert_eq!(rows.len(), 2, "provider={family:?}, label={label}");
            assert_eq!(rows.iter().map(|row| row.key.as_str()).collect::<BTreeSet<_>>(), BTreeSet::from(["new", "old"]));
            for (id, input) in [("old", 30), ("new", 60)] {
                let mut q = query();
                q.accounts = Some(vec![id.into()]);
                assert_totals(&usage.overview(q.clone()).unwrap(), 1, input);
                assert_eq!(usage.requests(q, None, 100).unwrap().0.len(), 1);
            }
        }
        if old_email.is_none() {
            assert!(identity(&store, "old").and_then(|row| row.1).is_none());
            assert!(identity(&store, "new").and_then(|row| row.1).is_none());
        }
    }
}

fn retained_totals(input: u64) -> Totals {
    Totals {
        requests: 1, attempts: 1,
        input: Sum { value: input, known: 1, ..Default::default() },
        output: Sum { value: input / 3, known: 1, ..Default::default() },
        ..Default::default()
    }
}

#[test]
fn late_snapshot_labels_cannot_establish_reporting_identity() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let current = oauth(&store, "current", "Signed in", "person@example.com");
    store.write_blocking(|conn| {
        for (id, input) in [("unknown", 30), ("current", 60)] {
            let key = serde_json::to_string(&("remote", id, "open_ai", "model", "person@example.com")).unwrap();
            conn.execute("INSERT INTO fleet_usage_hourly(hour_ms,dimensions,totals) VALUES (?1,?2,?3)",
                params![T0, key, serde_json::to_string(&retained_totals(input)).unwrap()]).map_err(database)?;
        }
        Ok(())
    }).unwrap();
    let usage = reader(&store);
    let rows = usage.breakdown(query(), Dimension::Account, 100).unwrap();
    assert_eq!(rows.len(), 2, "a snapshot display label is not authenticated account metadata");
    let mut filtered = query();
    filtered.accounts = Some(vec![current.id.to_string()]);
    assert_totals(&usage.overview(filtered).unwrap(), 1, 60);
}
