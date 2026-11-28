#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Release-mode budget check on a ledger shaped like the production host that
//! saturated its writer: 37,500 remote requests, 75,000 usage operations.
//! Run with `cargo test --release -p noli-gateway --test io_profile -- --ignored --nocapture`.
#[path = "support/usage_ledger.rs"]
mod usage_ledger;

use ed25519_dalek::SigningKey;
use noli_gateway::{
    ids::MachineId,
    ledger::{
        aggregate::{Machines, Query, UsageReader},
        store::GatewayStore,
    },
    replica::{Authority, Domain, Member, domains, exchange, journal, usage::FleetUsageSource},
};
use rusqlite::Connection;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};
use usage_ledger::{REQUESTS, THREADS};

fn budget(label: &str, elapsed: Duration, limit: Duration) -> bool {
    let ok = elapsed <= limit;
    println!("{label}: {elapsed:?} (budget {limit:?}){}", if ok { "" } else { " OVER BUDGET" });
    ok
}

#[test]
#[ignore = "release-mode I/O budget profile; run explicitly"]
fn io_profile_75000_usage_operations() {
    let dir = tempfile::tempdir().unwrap();
    let path = usage_ledger::build(dir.path());
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let reader = UsageReader::new(store.clone(), MachineId::new("local"))
        .with_source(Arc::new(FleetUsageSource::new("local")));
    reader.initialize().unwrap();

    let mut ok = true;
    let start = Instant::now();
    let threads = reader.threads().unwrap();
    ok &= budget("thread totals refresh", start.elapsed(), Duration::from_millis(50));
    assert_eq!(threads.len() as u64, THREADS);
    assert_eq!(threads["thread-7"].requests, REQUESTS / THREADS);

    let ids: Vec<String> = (0..10).map(|k| format!("request-{}-response", 7 + k * THREADS)).collect();
    let start = Instant::now();
    let messages = reader.messages("thread-7".into(), ids).unwrap();
    ok &= budget("single-thread message usage", start.elapsed(), Duration::from_millis(20));
    assert_eq!(messages.len(), 10);

    let query = Query {
        from_ms: i64::MIN,
        to_ms: i64::MAX,
        machines: Machines::Fleet,
        accounts: None,
        models: None,
        thread_id: Some("thread-7".into()),
        component: None,
    };
    let start = Instant::now();
    let overview = reader.overview(query).unwrap();
    ok &= budget("single-thread overview", start.elapsed(), Duration::from_millis(50));
    assert_eq!(overview.requests, REQUESTS / THREADS);

    // An up-to-date peer exchange touches heads and empty per-author ranges only.
    let local = SigningKey::from_bytes(&[1; 32]);
    let peer = SigningKey::from_bytes(&[2; 32]);
    let remote = SigningKey::from_bytes(&[3; 32]);
    let member = |name: &str, key: &SigningKey| (name.to_string(), Member { transport: name.into(), author: name.into(), key: key.verifying_key() });
    let authority = Authority {
        group: "fleet".into(),
        local_author: "local".into(),
        local_key: local.verifying_key(),
        members: [member("peer", &peer), member("remote", &remote)].into_iter().collect(),
    };
    let db = Connection::open(&path).unwrap();
    domains::offer_defaults(&db, &authority, 0).unwrap();
    let accepted: BTreeMap<Domain, BTreeSet<String>> =
        Domain::ALL.into_iter().map(|domain| (domain, ["remote".to_string()].into_iter().collect())).collect();
    let start = Instant::now();
    let known = journal::frontiers(&db).unwrap();
    let envelope = exchange::page(&db, &authority, "peer", &known, &accepted).unwrap();
    let pending = journal::pending(&db, Domain::Usage, 256).unwrap();
    ok &= budget("up-to-date peer exchange", start.elapsed(), Duration::from_millis(5));
    assert!(envelope.operations.is_empty());
    assert!(pending.is_empty());

    // Routing policy stays readable while the writer is busy.
    let busy = store.clone();
    let writer = std::thread::spawn(move || {
        busy.write_blocking(|_| {
            std::thread::sleep(Duration::from_millis(500));
            Ok(())
        })
        .unwrap();
    });
    std::thread::sleep(Duration::from_millis(50));
    let start = Instant::now();
    store.policy().unwrap();
    reader.threads().unwrap();
    ok &= budget("policy + thread totals during a 500 ms writer job", start.elapsed(), Duration::from_millis(50));
    writer.join().unwrap();

    assert!(ok, "io profile exceeded budget");
    println!("io profile within budget");
}
