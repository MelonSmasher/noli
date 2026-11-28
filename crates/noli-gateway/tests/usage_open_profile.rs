#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Release-mode profile of opening the Metrics page (#286) on a ledger shaped
//! like the production host: one week holding 75,000 local requests, their
//! replicated echo and 3,400 requests from two other machines.
//! Run with `cargo test --release -p noli-gateway --test usage_open_profile -- --ignored --nocapture`.
use noli_gateway::{
    canonical::{Count, UsageReport},
    ids::MachineId,
    ledger::{
        aggregate::{self, Bucket, Dimension, Machines, Query, UsageReader},
        store::GatewayStore,
        *,
    },
    replica::{
        self, Domain, OpId, Operation, UsageValue,
        usage::{Attribution, FleetUsageSource, RequestRecord, RequestValue, UsageRecord},
    },
};
use rusqlite::{Connection, params};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LOCAL: &str = "local";
const LOCAL_REQUESTS: i64 = 75_000;
const REMOTE: [(&str, i64); 2] = [("remote-a", 1_200), ("remote-b", 2_200)];
const WEEK: i64 = 7 * 86_400_000;
const MODELS: [&str; 6] = ["gpt-a", "gpt-b", "claude-a", "claude-b", "claude-c", "gemini"];
const ACCOUNTING: &str = r#"{"input":{"basis":"unknown"},"output":{"basis":"unknown"},"cache_read":{"basis":"unknown"},"cache_write":{"basis":"unknown"},"cache_write_5m":{"basis":"unknown"},"cache_write_1h":{"basis":"unknown"},"reasoning":{"basis":"unknown"},"images":{"basis":"unknown"},"web_search_calls":{"basis":"unknown"}}"#;

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64
}

fn operation(author: &str, seq: u64, key: String, payload: serde_json::Value) -> Operation {
    Operation {
        id: OpId { author: author.into(), seq },
        group: "fleet".into(),
        domain: Domain::Usage,
        key,
        context: BTreeMap::new(),
        payload,
        signature: String::new(),
    }
}

fn fleet_ops(origin: &str, i: i64, at: i64) -> [Operation; 2] {
    let request = format!("{origin}-request-{i}");
    let caller = Attribution {
        machine: origin.into(),
        project: Some(format!("project-{}", i % 2)),
        fleet_project: None,
        thread: Some(format!("thread-{}", i % 62)),
        task: None,
        component: None,
    };
    let attempt = UsageValue {
        origin: origin.into(),
        attempt_id: format!("{request}-attempt"),
        record: UsageRecord {
            request_id: request.clone(),
            n: 1,
            created_ms: at,
            started_ms: at,
            finished_ms: at + 900,
            caller: caller.clone(),
            account_id: format!("account-{}", i % 4),
            account_label: format!("Account {}", i % 4),
            provider: "anthropic".into(),
            model: MODELS[(i % 6) as usize].into(),
            status: AttemptStatus::Succeeded,
            http_status: None,
            failure: None,
            usage: UsageReport { input: Count::Reported(12_000), output: Count::Reported(400), cache_read: Count::Reported(90_000), ..Default::default() },
            accounting: Some(serde_json::from_str(ACCOUNTING).unwrap()),
            latency_ms: Some(900),
            ttft_ms: Some(300),
            cost_micros: Some(5_000),
            cost_partial: false,
            cost_kind: CostKind::SubscriptionEquiv,
            price_card_id: None,
            response_id: Some(format!("{request}-response")),
        },
    };
    let request_value = RequestValue {
        origin: origin.into(),
        request_id: request.clone(),
        record: RequestRecord {
            created_ms: at,
            finished_ms: at + 1_000,
            caller,
            model: MODELS[(i % 6) as usize].into(),
            status: RequestStatus::Succeeded,
            attempts: 1,
        },
    };
    let seq = 2 * i as u64;
    [
        operation(origin, seq + 1, attempt.attempt_id.clone(), serde_json::to_value(attempt).unwrap()),
        operation(origin, seq + 2, format!("request:{request}"), serde_json::to_value(request_value).unwrap()),
    ]
}

fn seed(path: &std::path::Path, now: i64) {
    let mut db = Connection::open(path).unwrap();
    let tx = db.transaction().unwrap();
    for i in 0..LOCAL_REQUESTS {
        let at = now - WEEK + 60_000 + i * (WEEK - 120_000) / LOCAL_REQUESTS;
        let id = format!("request-{i}");
        let thread = format!("thread-{}", i % 62);
        let caller = format!(r#"{{"managed_session":{{"thread_id":"{thread}","binding_id":"b","native_session_id":"s"}}}}"#);
        tx.execute(
            "INSERT INTO requests(id,origin_machine,caller_kind,thread_id,project_id,client_protocol,requested_model,resolved_model,status,created_ms,first_byte_ms,finished_ms) VALUES (?1,?2,?3,?4,?5,'\"codex_responses\"',?6,?6,'succeeded',?7,?8,?9)",
            params![id, LOCAL, caller, thread, format!("project-{}", i % 2), MODELS[(i % 6) as usize], at, at + 300, at + 1_000],
        ).unwrap();
        // About 4% of production requests were never dispatched.
        if i % 25 != 0 {
            tx.execute(
                "INSERT INTO attempts(id,request_id,n,account_id,provider,upstream_model,channel,upstream_protocol,route_reason,status,started_ms,first_byte_ms,finished_ms,upstream_response_id,input,input_quality,output,output_quality,cache_read,cache_read_quality,cost_micros,cost_kind,accounting_json) VALUES (?1,?2,1,?3,'\"open_ai\"',?4,'{\"kind\":\"subscription\"}','\"codex_responses\"','{\"cold_pick\":\"balanced\"}','succeeded',?5,?6,?7,?8,12000,'reported',400,'reported',90000,'reported',5000,'subscription_equiv',?9)",
                params![format!("{id}-attempt"), id, format!("account-{}", i % 4), MODELS[(i % 6) as usize], at, at + 300, at + 900, format!("{id}-response"), ACCOUNTING],
            ).unwrap();
        }
        // The replicated echo of this machine's own usage.
        for op in fleet_ops(LOCAL, i, at) {
            insert_op(&tx, &op);
        }
    }
    for (origin, count) in REMOTE {
        for i in 0..count {
            let at = now - WEEK + 60_000 + i * (WEEK - 120_000) / count;
            for op in fleet_ops(origin, i, at) {
                insert_op(&tx, &op);
            }
        }
    }
    tx.commit().unwrap();
}

fn insert_op(tx: &rusqlite::Transaction<'_>, op: &Operation) {
    tx.execute(
        "INSERT INTO replica_ops(author,seq,group_id,domain,key,payload_json,context_json,signature,received_ms) VALUES (?1,?2,?3,'gateway.usage',?4,?5,'{}','',0)",
        params![op.id.author, op.id.seq as i64, op.group, op.key, op.payload.to_string()],
    ).unwrap();
    replica::usage::apply(tx, op).unwrap();
    tx.execute("INSERT INTO replica_applied(domain,author,seq) VALUES ('gateway.usage',?1,?2)", params![op.id.author, op.id.seq as i64]).unwrap();
}

fn timed<T>(label: &str, f: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let out = f();
    let elapsed = start.elapsed();
    println!("{label}: {elapsed:?}");
    (out, elapsed)
}

fn count_rows(conn: &Connection, sql: &str, params: impl rusqlite::Params) -> usize {
    let mut stmt = conn.prepare(sql).unwrap();
    let mut rows = stmt.query(params).unwrap();
    let mut n = 0;
    while rows.next().unwrap().is_some() {
        n += 1;
    }
    n
}

#[test]
#[ignore = "release-mode Metrics open profile; run explicitly"]
fn metrics_open_profile() {
    let dir = tempfile::tempdir().unwrap();
    drop(GatewayStore::open(dir.path()).unwrap());
    let path = dir.path().join("gateway/gateway.db");
    let now = now_ms();
    timed("seed", || seed(&path, now));
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let reader = UsageReader::new(store.clone(), MachineId::new(LOCAL))
        .with_source(Arc::new(FleetUsageSource::new(LOCAL)));
    timed("initialize", || reader.initialize().unwrap());
    let query = Query { from_ms: now - WEEK, to_ms: now, machines: Machines::Fleet, accounts: None, models: None, thread_id: None, component: None };

    // SQL only: the statements query_bundles runs, rows stepped, nothing decoded.
    let conn = Connection::open(&path).unwrap();
    let (n, _) = timed("sql: local requests+attempts", || count_rows(&conn, "SELECT r.id,a.accounting_json FROM requests r LEFT JOIN attempts a ON a.request_id=r.id LEFT JOIN accounts ac ON ac.id=a.account_id WHERE r.created_ms>=?1 AND r.created_ms<?2 ORDER BY r.created_ms,r.id", params![query.from_ms, query.to_ms]));
    println!("  rows {n}");
    let (n, _) = timed("sql: fleet attempt records", || count_rows(&conn, "SELECT origin,payload_json FROM fleet_attempt_records AS fleet_attempts WHERE 1=1 AND usage_created_ms>=?1 AND usage_created_ms<?2 AND origin!=?3", params![query.from_ms, query.to_ms, LOCAL]));
    println!("  rows {n}");
    let (n, _) = timed("sql: fleet request records", || count_rows(&conn, "SELECT origin,request_id,payload_json FROM fleet_request_records AS fleet_requests WHERE compacted=0 AND usage_created_ms>=?1 AND usage_created_ms<?2 AND origin!=?3", params![query.from_ms, query.to_ms, LOCAL]));
    println!("  rows {n}");

    // Every hour is dirty after the raw seed: reads decode raw rows, as before #286.
    let (before, before_page) = open_page(&reader, &query, "before refold (raw rows)");
    let (_, refold) = timed("refold backfill (all hours)", || {
        let mut hours = 0;
        loop {
            let pass = reader.refold(6, i64::MAX).unwrap().hours;
            hours += pass;
            if pass == 0 {
                break hours;
            }
        }
    });
    println!("  ({refold:?} total writer time, in 6-hour jobs)");
    let (after, after_page) = open_page(&reader, &query, "after refold (projection)");
    assert_eq!(format!("{before:?}"), format!("{after:?}"), "projected reads equal raw reads");
    // A warm reopen of a refolded week stays well inside the 200 ms target.
    assert!(after_page < Duration::from_millis(200), "page open took {after_page:?}");
    println!("page open: before {before_page:?}, after {after_page:?}");
}

type Page = (aggregate::OverviewWithAccounts, Vec<(i64, aggregate::Totals)>, Vec<(String, String, aggregate::Totals)>, Vec<(String, String, aggregate::Totals)>);

fn open_page(reader: &UsageReader, query: &Query, label: &str) -> (Page, Duration) {
    println!("== {label}");
    let (bundles, _) = timed("bundles", || reader.bundles(query.clone()).unwrap());
    println!("  bundles {}", bundles.len());
    let (overview, _) = timed("usage.overview core", || reader.overview_with_accounts(query.clone()).unwrap());
    let (series, _) = timed("usage.series core (day)", || reader.series(query.clone(), Bucket::Day).unwrap());
    let (models, _) = timed("usage.breakdown core (model)", || reader.breakdown(query.clone(), Dimension::Model, 10_000).unwrap());
    let (machines, _) = timed("usage.breakdown core (machine)", || reader.breakdown(query.clone(), Dimension::Machine, 10_000).unwrap());
    println!(
        "  payload bytes: overview {} series {} models {} machines {}",
        serde_json::to_vec(&overview.0).unwrap().len() + serde_json::to_vec(&overview.1).unwrap().len(),
        serde_json::to_vec(&series).unwrap().len(),
        serde_json::to_vec(&models).unwrap().len(),
        serde_json::to_vec(&machines).unwrap().len(),
    );
    assert_eq!(overview.0.requests as i64, LOCAL_REQUESTS + REMOTE.iter().map(|(_, n)| n).sum::<i64>());
    // The page issues all four at once on the shared reader pool.
    let (_, page) = timed("page open (4 concurrent RPC cores)", || {
        std::thread::scope(|scope| {
            let a = scope.spawn(|| reader.overview_with_accounts(query.clone()).unwrap().0.requests);
            let b = scope.spawn(|| reader.series(query.clone(), Bucket::Day).unwrap().len());
            let c = scope.spawn(|| reader.breakdown(query.clone(), Dimension::Model, 10_000).unwrap().len());
            let d = scope.spawn(|| reader.breakdown(query.clone(), Dimension::Machine, 10_000).unwrap().len());
            (a.join().unwrap(), b.join().unwrap(), c.join().unwrap(), d.join().unwrap())
        })
    });
    ((overview, series, models, machines), page)
}
