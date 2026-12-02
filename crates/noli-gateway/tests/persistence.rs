#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::io::{BufRead, Write};
use std::process::{Command, Stdio};

use noli_gateway::accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope};
use noli_gateway::auth::SecretRef;
use noli_gateway::caller::{CallerIdentity, CallerKind, Component, TokenScope};
use noli_gateway::canonical::{Count, ErrorClass, UsageReport, WireProtocol};
use noli_gateway::ids::{AccountId, AttemptId, MachineId, RequestId};
use noli_gateway::ledger::store::{GatewayStore, SCHEMA_VERSION, backup_path};
use noli_gateway::ledger::{
    AttemptOutcome, AttemptStatus, Ledger, NewAttempt, NewRequest, RecoveryReport, RequestOutcome,
    RequestStatus,
};
use noli_gateway::policy::{AccountRule, ScheduleMode};
use noli_gateway::provider::{Channel, DiscoveredModel, ProviderFamily};
use noli_gateway::router::ReasonCode;
use rusqlite::Connection;

fn account() -> AccountRecord {
    let id = AccountId::generate();
    AccountRecord {
        secret: SecretRef::for_account(&id),
        id,
        family: ProviderFamily::OpenAi,
        channel: Channel::ApiKey { workspace_id: None },
        label: "Work subscription".into(),
        plan: Some("Plan".into()),
        state: AccountState::Ready,
        origin: MachineId::new("machine-a"),
        sync: SecretSyncScope::Fleet,
        created_ms: 10,
        updated_ms: 20,
    }
}

#[test]
fn anthropic_workspace_survives_reopen_beside_keys_without_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut scoped = account();
    scoped.family = ProviderFamily::Anthropic;
    scoped.channel = Channel::ApiKey { workspace_id: Some("wrkspc_01Fixture".to_owned().try_into().unwrap()) };
    let plain = account();
    {
        let store = GatewayStore::open(dir.path()).unwrap();
        store.upsert(scoped.clone()).unwrap();
        store.upsert(plain.clone()).unwrap();
    }
    let store = GatewayStore::open(dir.path()).unwrap();
    assert_eq!(store.get(&scoped.id), Some(scoped.clone()));
    assert_eq!(store.get(&plain.id), Some(plain.clone()));
    let conn = Connection::open(store.path()).unwrap();
    let stored = |id: &AccountId| conn.query_row("SELECT channel_json FROM accounts WHERE id = ?1", [id.as_str()], |row| row.get::<_, String>(0)).unwrap();
    // Existing rows keep their bytes; older builds read the new field as a plain API key.
    assert_eq!(stored(&plain.id), r#"{"kind":"api_key"}"#);
    assert_eq!(stored(&scoped.id), r#"{"kind":"api_key","workspace_id":"wrkspc_01Fixture"}"#);
}

fn request() -> NewRequest {
    NewRequest {
        id: RequestId::generate(),
        origin: MachineId::new("machine-a"),
        caller: CallerIdentity {
            machine: MachineId::new("machine-a"),
            kind: CallerKind::ManagedSession {
                thread_id: "thread".into(),
                binding_id: "binding".into(),
                native_session_id: "session".into(),
            },
            scope: TokenScope {
                models: None,
                budget_usd_micros: None,
                expires_ms: 1000,
            },
        },
        subagent_hint: Some("subagent".into()),
        project_id: Some("project".into()),
        fleet_project_id: None,
        client_protocol: WireProtocol::OpenAiResponses,
        requested_model: "model-alias".into(),
        resolved_model: Some("model".into()),
        created_ms: 100,
    }
}

fn attempt(request: &RequestId, account: &AccountId, n: u32) -> NewAttempt {
    NewAttempt {
        id: AttemptId::generate(),
        request: request.clone(),
        n,
        account: account.clone(),
        provider: ProviderFamily::OpenAi,
        channel: Channel::ApiKey { workspace_id: None },
        upstream_model: "model".into(),
        upstream_protocol: WireProtocol::OpenAiResponses,
        route_reason: ReasonCode::ColdPick(ScheduleMode::Balanced),
        started_ms: 110,
        injected_tools: Vec::new(),
    }
}

#[tokio::test]
async fn injected_tools_are_durable_before_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let account = account();
    store.upsert(account.clone()).unwrap();
    let request = request();
    let request_id = store.begin_request(request).await.unwrap();
    let mut attempt = attempt(&request_id, &account.id, 1);
    attempt.injected_tools = vec![noli_gateway::provider::NativeTool::XSearch];
    let id = store.begin_attempt(attempt).await.unwrap();
    // A separate connection sees the audit before any upstream send occurs.
    let conn = Connection::open(store.path()).unwrap();
    let recorded: String = conn
        .query_row(
            "SELECT injected_tools_json FROM attempts WHERE id = ?1",
            [id.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Vec<noli_gateway::provider::NativeTool>>(&recorded).unwrap(),
        vec![noli_gateway::provider::NativeTool::XSearch]
    );
    drop(conn);
    drop(store);
    let store = GatewayStore::open(dir.path()).unwrap();
    assert_eq!(
        Connection::open(store.path())
            .unwrap()
            .query_row(
                "SELECT injected_tools_json FROM attempts WHERE id = ?1",
                [id.as_str()],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        recorded
    );
}

fn outcome(status: AttemptStatus) -> AttemptOutcome {
    AttemptOutcome { failure: None, status,
    http_status: Some(200), error_class: None, retry_after_ms: None,
    upstream_response_id: Some("response".into()),
    usage: UsageReport {
        input: Count::Reported(10),
        output: Count::Estimated(20),
        cache_read: Count::Reported(0),
        cache_write: Count::Reported(7),
        cache_write_5m: Count::Reported(3),
        cache_write_1h: Count::Estimated(4),
        reasoning: Count::Reported(5),
        images: Count::Reported(1),
        web_search_calls: Count::Reported(2),
    },
    accounting: noli_gateway::pricing::normalize::account(
        ProviderFamily::OpenAi,
        WireProtocol::OpenAiResponses,
        None,
        &Default::default(),
    ),
    finished_ms: 150, }
}

#[test]
fn fresh_and_existing_databases_migrate_with_consistent_wal_backup() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    assert_eq!(store.path(), dir.path().join("gateway/gateway.db"));
    let (version, wal, normal, foreign_keys): (u32, String, u32, bool) = store
        .write_blocking(|conn| {
            Ok((
                conn.query_row("PRAGMA user_version", [], |r| r.get(0))
                    .unwrap(),
                conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))
                    .unwrap(),
                conn.query_row("PRAGMA synchronous", [], |r| r.get(0))
                    .unwrap(),
                conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))
                    .unwrap(),
            ))
        })
        .unwrap();
    assert_eq!(
        (version, wal.as_str(), normal, foreign_keys),
        (SCHEMA_VERSION, "wal", 1, true)
    );
    assert!(!backup_path(store.path(), 0).exists());
    drop(store);

    let old = tempfile::tempdir().unwrap();
    std::fs::create_dir(old.path().join("gateway")).unwrap();
    let path = old.path().join("gateway/gateway.db");
    let conn = Connection::open(&path).unwrap();
    conn.pragma_update(None, "journal_mode", "wal").unwrap();
    conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    conn.execute_batch("CREATE TABLE prior_metadata(value TEXT); INSERT INTO prior_metadata VALUES ('survives-upgrade');").unwrap();
    let store = GatewayStore::open(old.path()).unwrap();
    let backup = Connection::open(backup_path(&path, 0)).unwrap();
    assert_eq!(
        backup
            .query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        backup
            .query_row("SELECT value FROM prior_metadata", [], |r| r
                .get::<_, String>(0))
            .unwrap(),
        "survives-upgrade"
    );
    assert_eq!(
        backup
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name = 'accounts'",
                [],
                |r| r.get::<_, u32>(0)
            )
            .unwrap(),
        0
    );
    assert_eq!(
        Connection::open(store.path())
            .unwrap()
            .query_row("SELECT value FROM prior_metadata", [], |r| r
                .get::<_, String>(0))
            .unwrap(),
        "survives-upgrade"
    );
    drop(store);
    let before = std::fs::read(backup_path(&path, 0)).unwrap();
    drop(GatewayStore::open(old.path()).unwrap());
    assert_eq!(
        std::fs::read(backup_path(&path, 0)).unwrap(),
        before,
        "reopening current schema must not rewrite backup"
    );
}

#[test]
fn routing_policy_rejects_unknown_and_retired_settings() {
    let mut unknown = serde_json::to_value(noli_gateway::policy::RoutingPolicy::default()).unwrap();
    unknown["unknown_setting"] = serde_json::json!(true);
    assert!(serde_json::from_value::<noli_gateway::policy::RoutingPolicy>(unknown).is_err());
    assert!(noli_gateway::policy::settings::canonical_field("/subagents_share_account").is_err());
    assert!(noli_gateway::policy::settings::canonical_field("/cost_context/anthropic~1*").is_err());
}

#[test]
fn newer_or_corrupt_databases_are_not_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let path = store.path().to_path_buf();
    drop(store);
    let conn = Connection::open(&path).unwrap();
    conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    assert!(GatewayStore::open(dir.path()).is_err());
    assert_eq!(
        conn.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        SCHEMA_VERSION + 1
    );
    drop(conn);
    std::fs::write(&path, b"not a database").unwrap();
    assert!(GatewayStore::open(dir.path()).is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"not a database");
}

#[test]
fn accounts_catalog_and_unified_policy_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let mut first = account();
    let mut second = account();
    second.created_ms = first.created_ms - 1;
    store.upsert(first.clone()).unwrap();
    store.upsert(second.clone()).unwrap();
    first.label = "Renamed".into();
    first.state = AccountState::NeedsSignIn {
        reason: "Expired".into(),
    };
    first.sync = SecretSyncScope::ThisMachine;
    store.upsert(first.clone()).unwrap();
    let models = vec![DiscoveredModel {
        id: "model".into(),
        display_name: Some("Model".into()),
        capabilities: None,
    }];
    store
        .save_catalog_snapshot(&first.id, 100, Some(models.clone()))
        .unwrap();
    store.save_catalog_snapshot(&first.id, 200, None).unwrap();
    store
        .save_catalog_snapshot(&first.id, 150, Some(vec![]))
        .unwrap();
    store.save_catalog_snapshot(&second.id, 200, None).unwrap();
    let mut policy = store.policy().unwrap();
    assert_eq!(
        uuid::Uuid::parse_str(policy.id.as_str())
            .unwrap()
            .get_version_num(),
        7
    );
    policy.policy.schedule = ScheduleMode::YourOrder;
    policy.policy.accounts.insert(
        first.id.clone(),
        AccountRule {
            order: 9,
            weight: 3,
            ..Default::default()
        },
    );
    let saved = store
        .set_policy(policy.revision, policy.policy.clone())
        .unwrap();
    assert!(
        store.set_policy(policy.revision, policy.policy).is_err(),
        "stale CAS must not overwrite"
    );
    drop(store);
    let store = GatewayStore::open(dir.path()).unwrap();
    assert_eq!(store.list(), vec![second.clone(), first.clone()]);
    assert_eq!(store.get(&first.id), Some(first.clone()));
    let snapshot = store.catalog_snapshot(&first.id).unwrap().unwrap();
    assert_eq!(
        (
            snapshot.fetched_ms,
            snapshot.ok,
            snapshot.last_good_ms,
            snapshot.models
        ),
        (200, false, Some(100), models)
    );
    assert_eq!(
        store
            .catalog_snapshot(&second.id)
            .unwrap()
            .unwrap()
            .last_good_ms,
        None
    );
    assert_eq!(store.policy().unwrap(), saved);
    store.remove(&second.id).unwrap();
    store.remove(&second.id).unwrap();
    assert!(store.get(&second.id).is_none());
    assert!(store.catalog_snapshot(&second.id).unwrap().is_none());
}

#[tokio::test]
async fn attempt_ack_is_committed_and_first_byte_is_buffered_until_finish() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let account = account();
    store.upsert(account.clone()).unwrap();
    let req = store.begin_request(request()).await.unwrap();
    let observer = Connection::open(store.path()).unwrap();
    assert_eq!(
        observer
            .query_row(
                "SELECT status FROM requests WHERE id = ?1",
                [req.as_str()],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "open"
    );
    let att = store
        .begin_attempt(attempt(&req, &account.id, 1))
        .await
        .unwrap();
    assert_eq!(
        observer
            .query_row(
                "SELECT status FROM attempts WHERE id = ?1",
                [att.as_str()],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "open"
    );
    store.mark_first_byte(&att, 120);
    store.mark_first_byte(&att, 125);
    store.write(|_| Ok(())).await.unwrap();
    assert_eq!(
        observer
            .query_row("SELECT first_byte_ms FROM attempts", [], |r| r
                .get::<_, Option<i64>>(0))
            .unwrap(),
        None
    );
    assert!(
        store
            .finish_attempt(&att, outcome(AttemptStatus::Open))
            .await
            .is_err()
    );
    assert!(
        store
            .finish_request(
                &req,
                RequestOutcome {
                    status: RequestStatus::Succeeded,
                    resolved_model: None,
                    first_byte_ms: None,
                    finished_ms: 150
                }
            )
            .await
            .is_err()
    );
    let mut overflow = outcome(AttemptStatus::Succeeded);
    overflow.usage.input = Count::Reported(u64::MAX);
    assert!(store.finish_attempt(&att, overflow).await.is_err());
    store
        .finish_attempt(&att, outcome(AttemptStatus::Succeeded))
        .await
        .unwrap();
    assert!(
        store
            .finish_attempt(&att, outcome(AttemptStatus::Cancelled))
            .await
            .is_err(),
        "terminal outcome is immutable"
    );
    store
        .finish_request(
            &req,
            RequestOutcome {
                status: RequestStatus::Succeeded,
                resolved_model: Some("actual-model".into()),
                first_byte_ms: Some(121),
                finished_ms: 151,
            },
        )
        .await
        .unwrap();
    assert!(
        store
            .begin_attempt(attempt(&req, &account.id, 2))
            .await
            .is_err()
    );
    store.mark_first_byte(&att, 999);
    store.remove(&account.id).unwrap();
    drop(store);
    let store = GatewayStore::open(dir.path()).unwrap();
    assert_eq!(store.recover(200).unwrap(), RecoveryReport::default());
    let conn = Connection::open(store.path()).unwrap();
    let row = conn.query_row("SELECT status, first_byte_ms, input, input_quality, output, output_quality, cache_read, cache_read_quality, cost_micros, cost_kind, upstream_response_id, web_search_calls FROM attempts", [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?, r.get::<_, String>(5)?, r.get::<_, i64>(6)?, r.get::<_, String>(7)?, r.get::<_, Option<i64>>(8)?, r.get::<_, String>(9)?, r.get::<_, String>(10)?, r.get::<_, i64>(11)?))).unwrap();
    assert_eq!(
        row,
        (
            "succeeded".into(),
            120,
            10,
            "reported".into(),
            20,
            "estimated".into(),
            0,
            "reported".into(),
            None, // Without an effective price card the cost stays unknown.
            "api_estimate".into(),
            "response".into(),
            2
        )
    );
    assert_eq!(
        conn.query_row("SELECT resolved_model FROM requests", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "actual-model"
    );
    assert_eq!(
        store.attempt_usage(&att).unwrap(),
        Some(outcome(AttemptStatus::Succeeded).usage)
    );
}

#[tokio::test]
async fn aggregate_only_cache_write_survives_finish_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let account = account();
    let req = store.begin_request(request()).await.unwrap();
    assert_eq!(store.attempt_usage(&AttemptId::generate()).unwrap(), None);
    let mut saved = Vec::new();
    for (i, total) in [
        Count::Reported(10),
        Count::Reported(0),
        Count::Estimated(12),
        Count::Unknown,
    ]
    .into_iter()
    .enumerate()
    {
        let att = store
            .begin_attempt(attempt(&req, &account.id, i as u32 + 1))
            .await
            .unwrap();
        assert_eq!(
            store.attempt_usage(&att).unwrap(),
            Some(UsageReport::default())
        );
        let mut overflow = outcome(AttemptStatus::Succeeded);
        overflow.usage.cache_write = Count::Reported(u64::MAX);
        assert!(store.finish_attempt(&att, overflow).await.is_err());
        assert_eq!(
            store.attempt_usage(&att).unwrap(),
            Some(UsageReport::default())
        );
        let usage = UsageReport {
            cache_write: total,
            ..UsageReport::default()
        };
        let mut finished = outcome(AttemptStatus::Succeeded);
        finished.usage = usage;
        store.finish_attempt(&att, finished).await.unwrap();
        assert_eq!(store.attempt_usage(&att).unwrap(), Some(usage));
        saved.push((att, usage));
    }
    drop(store);
    let store = GatewayStore::open(dir.path()).unwrap();
    for (att, usage) in saved {
        assert_eq!(store.attempt_usage(&att).unwrap(), Some(usage));
    }
}


#[tokio::test]
async fn usage_read_rejects_inconsistent_counter_quality() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let account = account();
    let req = store.begin_request(request()).await.unwrap();
    let att = store
        .begin_attempt(attempt(&req, &account.id, 1))
        .await
        .unwrap();
    for (value, quality) in [
        (Some(-1_i64), "reported"),
        (None, "reported"),
        (Some(10), "unknown"),
    ] {
        store
            .write_blocking(move |conn| {
                conn.execute(
                    "UPDATE attempts SET cache_write = ?1, cache_write_quality = ?2",
                    rusqlite::params![value, quality],
                )
                .unwrap();
                Ok(())
            })
            .unwrap();
        assert!(matches!(
            store.attempt_usage(&att),
            Err(noli_gateway::store::StoreError::Corrupt(_))
        ));
    }
}

#[tokio::test]
async fn recovery_preserves_final_attempts_and_unknown_usage() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let account = account();
    let req = store.begin_request(request()).await.unwrap();
    let first = store
        .begin_attempt(attempt(&req, &account.id, 1))
        .await
        .unwrap();
    let mut failed = outcome(AttemptStatus::FailedBeforeDelivery);
    failed.http_status = Some(429);
    failed.error_class = Some(ErrorClass::RateLimited);
    failed.retry_after_ms = Some(500);
    failed.usage = UsageReport::default();
    store.finish_attempt(&first, failed).await.unwrap();
    store
        .begin_attempt(attempt(&req, &account.id, 2))
        .await
        .unwrap();
    store.begin_request(request()).await.unwrap();
    drop(store);
    let store = GatewayStore::open(dir.path()).unwrap();
    assert_eq!(
        store.recover(300).unwrap(),
        RecoveryReport {
            requests_interrupted: 2,
            attempts_interrupted: 1
        }
    );
    assert_eq!(store.recover(400).unwrap(), RecoveryReport::default());
    let conn = Connection::open(store.path()).unwrap();
    let rows = conn.prepare("SELECT status, finished_ms, input, input_quality, cost_micros FROM attempts ORDER BY n").unwrap().query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<i64>>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<i64>>(4)?))).unwrap().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(
        rows,
        vec![
            (
                "failed_before_delivery".into(),
                150,
                None,
                "unknown".into(),
                None
            ),
            ("interrupted".into(), 300, None, "unknown".into(), None)
        ]
    );
}

#[tokio::test]
async fn background_and_forwarded_callers_keep_queryable_attribution() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let mut background = request();
    background.caller.kind = CallerKind::Background {
        component: Component::CommitMessage,
        task_id: "commit-task".into(),
    };
    let mut remote = request();
    remote.caller.kind = CallerKind::Remote {
        peer: MachineId::new("peer"),
        origin: Box::new(background.caller.clone()),
    };
    store.begin_request(remote).await.unwrap();
    let conn = Connection::open(store.path()).unwrap();
    let row = conn
        .query_row(
            "SELECT component, task_id, thread_id FROM requests",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        row,
        ("\"commit_message\"".into(), "commit-task".into(), None)
    );
}

#[test]
fn metadata_has_no_credential_columns_and_rejects_credential_urls() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let conn = Connection::open(store.path()).unwrap();
    let columns = conn
        .prepare("SELECT name FROM pragma_table_info('accounts')")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        columns,
        [
            "id",
            "family",
            "channel_json",
            "label",
            "plan",
            "secret_ref",
            "state",
            "origin_machine",
            "sync_scope",
            "created_ms",
            "updated_ms"
        ]
    );
    for endpoint in [
        "https://user:password@example.com",
        "https://example.com?api_key=synthetic",
        "https://example.com#credential",
    ] {
        let mut record = account();
        record.channel = Channel::Custom {
            base_url: endpoint.parse().unwrap(),
        };
        assert!(store.upsert(record).is_err());
    }
    assert!(store.list().is_empty());
}

// Invoked by the SIGKILL test below in a separate process, not a fake recovery
// fixture. Running it normally performs no I/O and passes.
#[test]
fn crash_writer_child() {
    let Some(path) = std::env::var_os("NOLI_GW_CRASH_DIR") else {
        return;
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let store = GatewayStore::open(path).unwrap();
    runtime.block_on(async {
        let req = store.begin_request(request()).await.unwrap();
        store
            .begin_attempt(attempt(&req, &AccountId::generate(), 1))
            .await
            .unwrap();
    });
    println!("ATTEMPT_COMMITTED");
    std::io::stdout().flush().unwrap();
    loop {
        std::thread::park();
    }
}

#[test]
#[cfg(unix)]
fn sigkill_after_ack_recovers_an_interrupted_not_lost_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash_writer_child", "--nocapture"])
        .env("NOLI_GW_CRASH_DIR", dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let reader = std::thread::spawn(move || {
        let mut stdout = std::io::BufReader::new(stdout);
        loop {
            let mut line = String::new();
            match stdout.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) if line.trim() == "ATTEMPT_COMMITTED" => {
                    let _ = tx.send(());
                    break;
                }
                Ok(_) => {}
            }
        }
    });
    let ready = rx.recv_timeout(std::time::Duration::from_secs(20)).is_ok();
    let _ = child.kill(); // SIGKILL on Unix; no destructors/checkpoint run.
    let status = child.wait().unwrap();
    reader.join().unwrap();
    assert!(ready, "child did not acknowledge its committed attempt");
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(status.signal(), Some(9));
    let store = GatewayStore::open(dir.path()).unwrap();
    assert_eq!(
        store.recover(999).unwrap(),
        RecoveryReport {
            requests_interrupted: 1,
            attempts_interrupted: 1
        }
    );
    let conn = Connection::open(store.path()).unwrap();
    assert_eq!(
        conn.query_row("SELECT status, finished_ms FROM attempts", [], |r| Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?
        )))
        .unwrap(),
        ("interrupted".into(), 999)
    );
    assert_eq!(
        conn.query_row("SELECT status FROM requests", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "interrupted"
    );
}
