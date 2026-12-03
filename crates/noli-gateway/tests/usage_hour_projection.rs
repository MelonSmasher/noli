#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The Metrics hourly projection (#286): exact against raw reads, O(hours)
//! per read once refolded, indexed, and idle when nothing changed.
use noli_gateway::{
    accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope},
    auth::SecretRef,
    caller::{CallerIdentity, CallerKind, TokenScope},
    canonical::{Count, UsageReport, WireProtocol},
    ids::{AccountId, AttemptId, MachineId, RequestId},
    ledger::{
        aggregate::{Bucket, Dimension, Machines, Query, UsageReader},
        retention::RAW_RETENTION_MS,
        store::GatewayStore,
        *,
    },
    policy::ScheduleMode,
    provider::{Channel, ProviderFamily},
    replica::{
        self, Domain, OpId, Operation, UsageValue,
        usage::{Attribution, FleetUsageSource, RequestRecord, RequestValue, UsageRecord},
    },
    router::ReasonCode,
    store::StoreError,
};
use rusqlite::{Connection, params};
use std::{collections::BTreeMap, sync::Arc};

const HOUR: i64 = 3_600_000;
const T0: i64 = 500_000 * HOUR;
const LOCAL: &str = "local";

fn database(error: impl std::fmt::Display) -> StoreError {
    StoreError::Database(error.to_string())
}
fn reader(store: &Arc<GatewayStore>) -> UsageReader {
    UsageReader::new(store.clone(), MachineId::new(LOCAL)).with_source(Arc::new(FleetUsageSource::new(LOCAL)))
}
fn query(from_ms: i64, to_ms: i64, machines: Machines) -> Query {
    Query { from_ms, to_ms, machines, accounts: None, models: None, thread_id: None, component: None }
}
fn upsert_account(store: &GatewayStore, id: &str, label: &str) -> AccountId {
    let id = AccountId::new(id);
    store
        .upsert(AccountRecord {
            id: id.clone(),
            secret: SecretRef::for_account(&id),
            family: ProviderFamily::OpenAi,
            channel: Channel::ApiKey { workspace_id: None },
            label: label.into(),
            plan: None,
            state: AccountState::Ready,
            origin: MachineId::new(LOCAL),
            sync: SecretSyncScope::Fleet,
            created_ms: 0,
            updated_ms: 0,
        })
        .unwrap();
    id
}
fn new_request(id: &str, thread: &str, at: i64, model: &str) -> NewRequest {
    NewRequest {
        id: RequestId::new(id),
        origin: MachineId::new(LOCAL),
        caller: CallerIdentity {
            machine: MachineId::new(LOCAL),
            kind: CallerKind::ManagedSession { thread_id: thread.into(), binding_id: "binding".into(), native_session_id: "session".into() },
            scope: TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX },
        },
        subagent_hint: None,
        project_id: Some(format!("project-{}", (at / 300_000) % 2)),
        fleet_project_id: None,
        client_protocol: WireProtocol::OpenAiResponses,
        requested_model: model.into(),
        resolved_model: None,
        created_ms: at,
    }
}
fn new_attempt(request: &RequestId, account: &AccountId, n: u32, model: &str, at: i64) -> NewAttempt {
    NewAttempt {
        id: AttemptId::generate(),
        request: request.clone(),
        n,
        account: account.clone(),
        provider: ProviderFamily::OpenAi,
        channel: Channel::ApiKey { workspace_id: None },
        upstream_model: model.into(),
        upstream_protocol: WireProtocol::OpenAiResponses,
        route_reason: ReasonCode::ColdPick(ScheduleMode::Balanced),
        started_ms: at,
        injected_tools: Vec::new(),
    }
}
fn outcome(status: AttemptStatus, value: u64, at: i64) -> AttemptOutcome {
    AttemptOutcome {
        status,
        http_status: Some(200),
        error_class: None,
        failure: None,
        retry_after_ms: None,
        upstream_response_id: None,
        usage: UsageReport { input: Count::Reported(value), output: Count::Reported(value / 3), ..Default::default() },
        accounting: Default::default(),
        finished_ms: at + 1 + (value as i64 % 5_000),
    }
}
fn fleet_ops(origin: &str, request: &str, at: i64, attempts: u32, seed: u64) -> Vec<Operation> {
    let caller = Attribution {
        machine: if seed.is_multiple_of(3) { "other-caller".into() } else { LOCAL.into() },
        project: Some(format!("fleet-project-{}", seed % 2)),
        fleet_project: None,
        thread: Some(format!("thread-{}", seed % 4)),
        task: None,
        component: seed.is_multiple_of(5).then(|| "thread_title".into()),
    };
    let op = |seq: u64, key: String, payload: serde_json::Value| Operation {
        id: OpId { author: origin.into(), seq },
        group: "fleet".into(),
        domain: Domain::Usage,
        key,
        context: BTreeMap::new(),
        payload,
        signature: String::new(),
    };
    let mut ops: Vec<Operation> = (1..=attempts)
        .map(|n| {
            let value = UsageValue {
                origin: origin.into(),
                attempt_id: format!("{request}-attempt-{n}"),
                record: UsageRecord {
                    request_id: request.into(),
                    n,
                    created_ms: at,
                    started_ms: at,
                    finished_ms: at + 20,
                    caller: caller.clone(),
                    account_id: format!("remote-account-{}", (seed + u64::from(n)) % 2),
                    account_label: format!("Remote {}", (seed + u64::from(n)) % 2),
                    provider: "anthropic".into(),
                    model: format!("model-{}", (seed + u64::from(n)) % 3),
                    status: if n < attempts { AttemptStatus::FailedBeforeDelivery } else { AttemptStatus::Succeeded },
                    http_status: None,
                    failure: None,
                    usage: UsageReport { input: Count::Reported(seed % 997 + u64::from(n)), ..Default::default() },
                    accounting: None,
                    latency_ms: Some((seed % 4_000) as u32),
                    ttft_ms: Some((seed % 900) as u32),
                    cost_micros: Some(seed % 50),
                    cost_partial: false,
                    cost_kind: CostKind::ApiEstimate,
                    price_card_id: None,
                    response_id: None,
                },
            };
            op(u64::from(n), value.attempt_id.clone(), serde_json::to_value(value).unwrap())
        })
        .collect();
    let value = RequestValue {
        origin: origin.into(),
        request_id: request.into(),
        record: RequestRecord { created_ms: at, finished_ms: at + 30, caller, model: "final".into(), status: RequestStatus::Succeeded, attempts },
    };
    ops.push(op(100, format!("request:{request}"), serde_json::to_value(value).unwrap()));
    ops
}
fn ingest(store: &GatewayStore, mut operation: Operation, base: u64) {
    operation.id.seq += base * 1_000;
    store
        .write_blocking(move |conn| {
            let tx = conn.transaction().map_err(database)?;
            tx.execute("INSERT OR IGNORE INTO replica_ops(author,seq,group_id,domain,key,payload_json,context_json,signature,received_ms) VALUES (?1,?2,?3,'gateway.usage',?4,?5,'{}','',0)", params![operation.id.author, operation.id.seq as i64, operation.group, operation.key, operation.payload.to_string()]).map_err(database)?;
            replica::usage::apply(&tx, &operation).map_err(database)?;
            tx.commit().map_err(database)
        })
        .unwrap();
}

/// Every Metrics read the page issues, plus filtered and detail variants.
fn snapshot(usage: &UsageReader) -> Vec<String> {
    let mut out = Vec::new();
    let ranges = [
        (i64::MIN, i64::MAX),
        (T0 + 17 * 60_000, T0 + 5 * HOUR + 3 * 60_000),
        (T0 + HOUR, T0 + 4 * HOUR),
        (T0 + 2 * HOUR + 10 * 60_000, T0 + 2 * HOUR + 50 * 60_000),
        (T0 - 3 * HOUR, T0 + 30 * 24 * HOUR),
    ];
    let machines = [Machines::Fleet, Machines::ThisMachine, Machines::Only(vec!["remote-a".into()])];
    for (from, to) in ranges {
        for machines in &machines {
            let mut q = query(from, to, machines.clone());
            out.push(format!("{:?}", usage.overview_with_accounts(q.clone())));
            for bucket in [Bucket::Hour, Bucket::Day, Bucket::Week] {
                out.push(format!("{:?}", usage.series(q.clone(), bucket)));
            }
            for by in [Dimension::Machine, Dimension::Project, Dimension::Thread, Dimension::Task, Dimension::Account, Dimension::Model, Dimension::Provider, Dimension::Component] {
                out.push(format!("{:?}", usage.breakdown(q.clone(), by, 10_000)));
            }
            q.models = Some(vec!["model-1".into(), "local-model-0".into()]);
            out.push(format!("{:?}", usage.overview_with_accounts(q.clone())));
            q.models = None;
            q.accounts = Some(vec!["account-a".into(), "remote-account-1".into()]);
            out.push(format!("{:?}", usage.breakdown(q, Dimension::Model, 10_000)));
        }
    }
    out
}
fn dirty_everything(store: &GatewayStore) {
    store
        .write_blocking(|conn| {
            conn.execute_batch(
                "INSERT OR IGNORE INTO usage_hour_dirty(hour_ms) SELECT hour_ms FROM usage_hour_projection;
                 INSERT OR IGNORE INTO usage_hour_dirty(hour_ms) SELECT created_ms - ((created_ms % 3600000) + 3600000) % 3600000 FROM requests;
                 INSERT OR IGNORE INTO usage_hour_dirty(hour_ms) SELECT usage_created_ms - ((usage_created_ms % 3600000) + 3600000) % 3600000 FROM fleet_attempts WHERE usage_created_ms IS NOT NULL;
                 INSERT OR IGNORE INTO usage_hour_dirty(hour_ms) SELECT usage_created_ms - ((usage_created_ms % 3600000) + 3600000) % 3600000 FROM fleet_requests WHERE usage_created_ms IS NOT NULL;",
            )
            .map_err(database)
        })
        .unwrap();
}
fn refold_all(usage: &UsageReader) {
    while usage.refold(1_000, i64::MAX).unwrap().hours > 0 {}
}
fn dirty_count(store: &GatewayStore) -> i64 {
    store.read_blocking(|conn| conn.query_row("SELECT COUNT(*) FROM usage_hour_dirty", [], |r| r.get(0)).map_err(database)).unwrap()
}
/// Mixed projected/dirty reads equal fully raw reads equal fully projected reads.
fn assert_equivalent(store: &GatewayStore, usage: &UsageReader) {
    let mixed = snapshot(usage);
    dirty_everything(store);
    let raw = snapshot(usage);
    assert_eq!(mixed, raw, "partially refolded reads equal raw reads");
    refold_all(usage);
    assert_eq!(dirty_count(store), 0);
    assert_eq!(snapshot(usage), raw, "projected reads equal raw reads");
}

// Rule 11 "Equivalence": the projection equals the raw full computation on
// randomized local and fleet writes, label renames, partial refolds and retention.
#[tokio::test]
async fn randomized_projection_matches_raw_reads() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let usage = reader(&store);
    usage.initialize().unwrap();
    let accounts = [upsert_account(&store, "account-a", "Account A"), upsert_account(&store, "account-b", "Account B")];
    let mut random = 0x5851_f42d_4c95_7f2d_u64;
    let mut next = || {
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        random >> 11
    };
    for i in 0..120u64 {
        let roll = next();
        let at = T0 + (roll % (6 * HOUR as u64)) as i64;
        match roll % 7 {
            0..=2 => {
                let model = format!("local-model-{}", roll % 2);
                let request = store.begin_request(new_request(&format!("local-{i}"), &format!("thread-{}", roll % 4), at, &model)).await.unwrap();
                let attempts = (roll % 3) as u32;
                for n in 1..=attempts {
                    let attempt = store.begin_attempt(new_attempt(&request, &accounts[(roll as usize + n as usize) % 2], n, &model, at)).await.unwrap();
                    // Some attempts stay open; open attempts count as failures.
                    if n == attempts && roll.is_multiple_of(11) {
                        break;
                    }
                    store.finish_attempt(&attempt, outcome(if n == attempts { AttemptStatus::Succeeded } else { AttemptStatus::FailedBeforeDelivery }, roll % 10_000, at)).await.unwrap();
                }
                if !roll.is_multiple_of(11) && !roll.is_multiple_of(4) {
                    store.finish_request(&request, RequestOutcome { status: RequestStatus::Succeeded, resolved_model: None, first_byte_ms: None, finished_ms: at + 9_000 }).await.unwrap();
                }
            }
            3..=5 => {
                let origin = ["remote-a", "remote-b", LOCAL][(roll % 3) as usize];
                let mut ops = fleet_ops(origin, &format!("fleet-{i}"), at, 1 + (roll % 2) as u32, roll);
                if roll.is_multiple_of(2) {
                    ops.reverse();
                }
                for op in ops {
                    ingest(&store, op, i);
                }
            }
            _ => {
                upsert_account(&store, accounts[(roll % 2) as usize].as_str(), &format!("Renamed {i}"));
            }
        }
        if roll.is_multiple_of(5) {
            // Refold some closed hours only, leaving the rest dirty.
            usage.refold(1 + (roll % 3) as u32, T0 + (roll % (7 * HOUR as u64)) as i64).unwrap();
        }
        if i % 30 == 29 {
            assert_equivalent(&store, &usage);
        }
    }
    // A rename after refolding applies at once: local labels resolve at read.
    upsert_account(&store, "account-a", "Renamed after refold");
    assert!(snapshot(&usage).iter().any(|row| row.contains("Renamed after refold")));
    assert_equivalent(&store, &usage);
    // Retention compacts raw rows into rollups; their hours turn dirty and refold away.
    store.retain_usage(T0 + RAW_RETENTION_MS + 3 * HOUR, 1_000).await.unwrap();
    assert!(dirty_count(&store) > 0, "compaction dirties its hours");
    assert_equivalent(&store, &usage);
}

// Rule 11 "No write, no scan": a refolded week is read from O(hours x groups)
// projection rows, not decoded request by request, and an idle refold writes nothing.
#[tokio::test]
async fn refolded_reads_do_not_decode_raw_history_and_idle_refold_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let usage = reader(&store);
    usage.initialize().unwrap();
    let account = upsert_account(&store, "account-a", "Account A");
    let requests = 7 * 24 * 12;
    for i in 0..requests {
        let at = T0 + i * 5 * 60_000;
        let request = store.begin_request(new_request(&format!("r-{i}"), "thread", at, "model")).await.unwrap();
        let attempt = store.begin_attempt(new_attempt(&request, &account, 1, "model", at)).await.unwrap();
        store.finish_attempt(&attempt, outcome(AttemptStatus::Succeeded, 100, at)).await.unwrap();
        store.finish_request(&request, RequestOutcome { status: RequestStatus::Succeeded, resolved_model: None, first_byte_ms: None, finished_ms: at + 2_000 }).await.unwrap();
    }
    let week = query(T0, T0 + 7 * 24 * HOUR, Machines::Fleet);
    let raw = usage.overview_with_accounts(week.clone()).unwrap();
    assert_eq!(usage.bundles(week.clone()).unwrap().len() as i64, requests, "dirty hours are read raw");
    refold_all(&usage);
    // Projects split requests into two groups per hour.
    let bundles = usage.bundles(week.clone()).unwrap();
    assert_eq!(bundles.len() as i64, 7 * 24 * 2, "one bundle per hour and group, none per request");
    assert_eq!(usage.overview_with_accounts(week.clone()).unwrap(), raw);
    // Unaligned edges decode only the partial hours.
    let unaligned = query(T0 + 30 * 60_000, T0 + 7 * 24 * HOUR - 30 * 60_000, Machines::Fleet);
    assert!(usage.bundles(unaligned).unwrap().len() < 7 * 24 * 2 + 12 + 1);

    let revision = store.revision();
    assert_eq!(usage.refold(6, i64::MAX).unwrap().hours, 0);
    assert_eq!(store.revision(), revision, "nothing dirty: no writer job, no write");
    // Refolding an hour whose totals did not change rewrites no projection row.
    store.write_blocking(|conn| conn.execute("INSERT INTO usage_hour_dirty(hour_ms) VALUES (?1)", [T0]).map(|_| ()).map_err(database)).unwrap();
    let changes = store.write_blocking(|conn| Ok(conn.total_changes())).unwrap();
    assert_eq!(usage.refold(6, i64::MAX).unwrap().hours, 1);
    let after = store.write_blocking(|conn| Ok(conn.total_changes())).unwrap();
    assert_eq!(after - changes, 1, "only the dirty mark is removed");
    // Open hours are left to readers until they close.
    store.write_blocking(|conn| conn.execute("INSERT INTO usage_hour_dirty(hour_ms) VALUES (?1)", [T0 + HOUR]).map(|_| ()).map_err(database)).unwrap();
    let refold = usage.refold(6, T0 + HOUR + 1).unwrap();
    assert_eq!((refold.hours, refold.open), (0, true));
    assert_eq!(usage.refold(6, T0 + 2 * HOUR).unwrap().hours, 1);
}

fn plan(conn: &Connection, sql: &str) -> String {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let rows = stmt.query_map([], |row| row.get::<_, String>(3)).unwrap();
    rows.map(Result::unwrap).collect::<Vec<_>>().join("\n")
}
fn assert_plan(conn: &Connection, sql: &str, expected: &[&str]) {
    let plan = plan(conn, sql);
    for expected in expected {
        assert!(plan.contains(expected), "{sql}\nexpected {expected:?} in:\n{plan}");
    }
    // `SCAN CONSTANT ROW` is the row an EXISTS-only SELECT evaluates, not a table.
    for line in plan.lines().filter(|line| *line != "SCAN CONSTANT ROW") {
        for forbidden in ["SCAN ", "TEMP B-TREE", "CORRELATED"] {
            assert!(!line.contains(forbidden), "{sql}\nunexpected {forbidden:?} in:\n{plan}");
        }
    }
}

// Rule 5: every statement a Metrics open runs is served by an index, with no
// full scan, temp sort or correlated subquery.
#[test]
fn metrics_statements_use_their_indexes() {
    let dir = tempfile::tempdir().unwrap();
    drop(GatewayStore::open(dir.path()).unwrap());
    let conn = Connection::open(dir.path().join("gateway/gateway.db")).unwrap();
    // Fill the planner's statistics with a production-like shape.
    conn.execute_batch("ANALYZE").unwrap();
    assert_plan(&conn, "SELECT hour_ms,fleet,machine,key,totals,last_ms FROM usage_hour_projection WHERE hour_ms>=1 AND hour_ms<2", &["SEARCH usage_hour_projection USING PRIMARY KEY (hour_ms>? AND hour_ms<?)"]);
    assert_plan(&conn, "SELECT hour_ms FROM usage_hour_dirty WHERE hour_ms>=1 AND hour_ms<2 ORDER BY hour_ms", &["SEARCH usage_hour_dirty USING PRIMARY KEY (hour_ms>? AND hour_ms<?)"]);
    assert_plan(&conn, "SELECT hour_ms FROM usage_hour_dirty WHERE hour_ms<=1 ORDER BY hour_ms LIMIT 6", &["SEARCH usage_hour_dirty USING PRIMARY KEY (hour_ms<?)"]);
    assert_plan(&conn, "SELECT EXISTS(SELECT 1 FROM usage_hour_dirty WHERE hour_ms<=1),EXISTS(SELECT 1 FROM usage_hour_dirty WHERE hour_ms>1)", &["SEARCH usage_hour_dirty USING PRIMARY KEY (hour_ms<?)", "SEARCH usage_hour_dirty USING PRIMARY KEY (hour_ms>?)"]);
    assert_plan(&conn, "SELECT fleet,key,machine,totals,last_ms FROM usage_hour_projection WHERE hour_ms=1", &["SEARCH usage_hour_projection USING PRIMARY KEY (hour_ms=?)"]);
    assert_plan(&conn, "SELECT label FROM accounts WHERE id='a'", &["SEARCH accounts USING INDEX sqlite_autoindex_accounts_1 (id=?)"]);
    // Raw edge and dirty hours (load_requests_matching and the fleet loads).
    assert_plan(
        &conn,
        "SELECT r.id,r.thread_id,r.caller_kind,a.n,a.accounting_json,COALESCE(ac.label,'Removed account') FROM requests r LEFT JOIN attempts a ON a.request_id=r.id LEFT JOIN accounts ac ON ac.id=a.account_id WHERE r.created_ms>=1 AND r.created_ms<2 ORDER BY r.created_ms,r.id",
        &["SEARCH r USING INDEX requests_created (created_ms>? AND created_ms<?)", "SEARCH a USING INDEX sqlite_autoindex_attempts_2 (request_id=?)", "SEARCH ac USING INDEX sqlite_autoindex_accounts_1 (id=?)"],
    );
    assert_plan(
        &conn,
        "SELECT origin,payload_json FROM fleet_attempt_records AS fleet_attempts WHERE 1=1 AND usage_created_ms>=1 AND usage_created_ms<2",
        &["SEARCH a USING INDEX fleet_attempts_usage_time (usage_created_ms>? AND usage_created_ms<?)", "SEARCH o USING INDEX sqlite_autoindex_replica_ops_1 (author=? AND seq=?)"],
    );
    assert_plan(
        &conn,
        "SELECT origin,request_id,payload_json FROM fleet_request_records AS fleet_requests WHERE compacted=0 AND usage_created_ms>=1 AND usage_created_ms<2 AND origin!='local'",
        &["SEARCH r USING INDEX fleet_requests_usage_time (usage_created_ms>? AND usage_created_ms<?)", "SEARCH o USING INDEX sqlite_autoindex_replica_ops_1 (author=? AND seq=?)"],
    );
    for table in ["usage_hourly", "fleet_usage_hourly"] {
        let plan = plan(&conn, &format!("SELECT dimensions,totals FROM {table} WHERE hour_ms>=1 AND hour_ms<2"));
        assert!(plan.starts_with(&format!("SEARCH {table} USING ")) && plan.contains("(hour_ms>? AND hour_ms<?)"), "{plan}");
    }
    // The dirty-hour triggers seek the parent request by key.
    assert_plan(&conn, "SELECT created_ms FROM requests WHERE id IN ('a','b')", &["SEARCH requests USING INDEX sqlite_autoindex_requests_1 (id=?)"]);
}

fn fleet_input(store: &GatewayStore, request: &str, at: i64, model: &str, input: u64, base: u64) {
    for mut op in fleet_ops("remote-a", request, at, 1, 1) {
        if let Ok(mut value) = serde_json::from_value::<UsageValue>(op.payload.clone()) {
            value.record.usage.input = Count::Reported(input);
            value.record.model = model.into();
            op.payload = serde_json::to_value(value).unwrap();
        }
        ingest(store, op, base);
    }
}
fn raw_hours(store: &GatewayStore) -> Vec<i64> {
    store
        .read_blocking(|conn| {
            let mut stmt = conn.prepare("SELECT hour_ms FROM usage_hour_raw ORDER BY hour_ms").map_err(database)?;
            stmt.query_map([], |r| r.get(0)).map_err(database)?.collect::<rusqlite::Result<_>>().map_err(database)
        })
        .unwrap()
}

// #286 review: Sum overflow is order-dependent. Pre-summed projection groups
// change the merge order, so an hour whose group sum overflows is read raw,
// and so is any read whose counters could overflow across groups.
#[test]
fn overflowing_counters_read_raw_in_raw_order() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let usage = reader(&store);
    usage.initialize().unwrap();
    let huge = u64::MAX - 5;
    // Cross-group: raw order is x-1, x-2, x-3, but the projection merges the
    // model-a group (x-2) before the model-b group (x-1 + x-3).
    fleet_input(&store, "x-1", T0 + 1_000, "model-b", 10, 1);
    fleet_input(&store, "x-2", T0 + 2_000, "model-a", huge, 2);
    fleet_input(&store, "x-3", T0 + 3_000, "model-b", 10, 3);
    // Within one group: the hour's own sum overflows.
    fleet_input(&store, "y-1", T0 + HOUR + 1_000, "model-a", huge, 4);
    fleet_input(&store, "y-2", T0 + HOUR + 2_000, "model-a", 10, 5);
    let hours = [query(T0, T0 + HOUR, Machines::Fleet), query(T0 + HOUR, T0 + 2 * HOUR, Machines::Fleet), query(T0, T0 + 2 * HOUR, Machines::Fleet)];
    let read = || {
        hours
            .iter()
            .map(|q| format!("{:?} {:?}", usage.overview_with_accounts(q.clone()), usage.breakdown(q.clone(), Dimension::Model, 10)))
            .collect::<Vec<_>>()
    };
    let raw = read();
    let cross = usage.overview_with_accounts(hours[0].clone()).unwrap().0.input;
    assert_eq!((cross.value, cross.known, cross.unknown), (20, 2, 1), "raw order overflows on x-2");
    refold_all(&usage);
    assert_eq!(dirty_count(&store), 0);
    assert_eq!(raw_hours(&store), [T0 + HOUR], "only the hour whose group sum overflowed is marked raw");
    assert_eq!(read(), raw, "projected reads keep raw overflow semantics");
    // A later refold without overflow clears the mark.
    store.write_blocking(|conn| conn.execute("DELETE FROM fleet_attempts WHERE usage_request_id='y-1'", []).map(|_| ()).map_err(database)).unwrap();
    refold_all(&usage);
    assert!(raw_hours(&store).is_empty());
}

// #286 review: a refold computes on a reader snapshot and commits only hours
// whose dirty generation is unchanged; a write racing it keeps its hour dirty.
#[test]
fn refold_commit_skips_hours_written_since_its_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let usage = reader(&store);
    usage.initialize().unwrap();
    for (i, at) in [T0 + 1_000, T0 + HOUR + 1_000].into_iter().enumerate() {
        for op in fleet_ops("remote-a", &format!("r-{i}"), at, 1, 1) {
            ingest(&store, op, i as u64);
        }
    }
    let refold = usage
        .refold_observed(6, i64::MAX, || {}, || {
            for op in fleet_ops("remote-b", "racing", T0 + 2_000, 1, 1) {
                ingest(&store, op, 9);
            }
        })
        .unwrap();
    assert_eq!(refold.hours, 1, "the hour written during the computation is not committed");
    assert_eq!(dirty_count(&store), 1);
    assert_equivalent(&store, &usage);
}

// Hold the dense refold's reader snapshot open: a real usage write must commit
// before aggregation resumes, without relying on scheduler-sensitive latency ratios.
#[test]
fn writes_stay_responsive_during_a_dense_refold() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let usage = reader(&store);
    usage.initialize().unwrap();
    {
        let mut conn = Connection::open(dir.path().join("gateway/gateway.db")).unwrap();
        let tx = conn.transaction().unwrap();
        for i in 0..15_000i64 {
            let at = T0 + i * (6 * HOUR) / 15_000;
            tx.execute("INSERT INTO requests(id,origin_machine,caller_kind,thread_id,client_protocol,requested_model,status,created_ms,finished_ms) VALUES (?1,'local','{}','thread','open_ai_responses','model','succeeded',?2,?3)", params![format!("dense-{i}"), at, at + 10]).unwrap();
            tx.execute("INSERT INTO attempts(id,request_id,n,account_id,provider,upstream_model,channel,upstream_protocol,route_reason,status,started_ms,finished_ms,input,input_quality,cost_kind) VALUES (?1,?2,1,'account-a','open_ai','model','{}','open_ai_responses','{}','succeeded',?3,?4,100,'reported','api_estimate')", params![format!("dense-{i}-a"), format!("dense-{i}"), at, at + 10]).unwrap();
        }
        tx.commit().unwrap();
    }
    let (reading, read_ready) = std::sync::mpsc::sync_channel(0);
    let (resume, resumed) = std::sync::mpsc::sync_channel(0);
    let refolding = {
        let usage = usage.clone();
        std::thread::spawn(move || {
            usage.refold_observed(6, i64::MAX, || {
                reading.send(()).unwrap();
                resumed.recv().unwrap();
            }, || {}).unwrap()
        })
    };
    read_ready.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    let (written, write_done) = std::sync::mpsc::sync_channel(1);
    let writing = {
        let store = store.clone();
        std::thread::spawn(move || {
            for op in fleet_ops("remote-b", "during-refold", T0 + 2_000, 1, 1) {
                ingest(&store, op, 99);
            }
            written.send(()).unwrap();
        })
    };
    let wrote_during_read = write_done.recv_timeout(std::time::Duration::from_secs(10));
    // Release and join both threads even on failure, so the gate cannot strand a writer.
    resume.send(()).unwrap();
    let refold = refolding.join().unwrap();
    writing.join().unwrap();
    assert!(wrote_during_read.is_ok(), "a real usage write was blocked by the reader phase: {wrote_during_read:?}");
    assert_eq!(refold.hours, 5, "the concurrent write keeps its hour dirty");
    assert_eq!(dirty_count(&store), 1);
    assert_equivalent(&store, &usage);
}

#[test]
fn refold_statements_use_their_indexes() {
    let dir = tempfile::tempdir().unwrap();
    drop(GatewayStore::open(dir.path()).unwrap());
    let conn = Connection::open(dir.path().join("gateway/gateway.db")).unwrap();
    assert_plan(&conn, "SELECT hour_ms FROM usage_hour_raw WHERE hour_ms>=1 AND hour_ms<2 ORDER BY hour_ms", &["SEARCH usage_hour_raw USING PRIMARY KEY (hour_ms>? AND hour_ms<?)"]);
    assert_plan(&conn, "SELECT hour_ms,generation FROM usage_hour_dirty WHERE hour_ms<=1 ORDER BY hour_ms LIMIT 6", &["SEARCH usage_hour_dirty USING PRIMARY KEY (hour_ms<?)"]);
    assert_plan(&conn, "SELECT generation FROM usage_hour_dirty WHERE hour_ms=1", &["SEARCH usage_hour_dirty USING PRIMARY KEY (hour_ms=?)"]);
}
