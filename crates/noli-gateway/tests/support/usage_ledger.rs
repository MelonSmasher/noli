//! A ledger shaped like the production host that saturated its writer:
//! 37,500 remote requests, 75,000 usage operations. Shared by `io_profile`
//! and `query_plans` through `#[path]`.
use std::{collections::BTreeMap, path::Path};

use noli_gateway::{
    canonical::{Count, UsageReport},
    ledger::{store::GatewayStore, *},
    replica::{
        self, Domain, OpId, Operation, UsageValue,
        usage::{Attribution, RequestRecord, RequestValue, UsageRecord},
    },
};
use rusqlite::{Connection, params};

pub const REQUESTS: u64 = 37_500;
pub const THREADS: u64 = 250;

fn attribution(thread: &str) -> Attribution {
    Attribution { machine: "local".into(), project: None, fleet_project: None, thread: Some(thread.into()), task: None, component: None }
}

fn operation(seq: u64, key: String, payload: serde_json::Value) -> Operation {
    Operation {
        id: OpId { author: "remote".into(), seq },
        group: "fleet".into(),
        domain: Domain::Usage,
        key,
        context: BTreeMap::new(),
        payload,
        signature: String::new(),
    }
}

fn attempt(i: u64) -> Operation {
    let request = format!("request-{i}");
    let value = UsageValue {
        origin: "remote".into(),
        attempt_id: format!("{request}-attempt"),
        record: UsageRecord {
            request_id: request.clone(),
            n: 1,
            created_ms: 1_000 + i as i64,
            started_ms: 1_000 + i as i64,
            finished_ms: 1_010 + i as i64,
            caller: attribution(&format!("thread-{}", i % THREADS)),
            account_id: "remote-account".into(),
            account_label: "Remote".into(),
            provider: "anthropic".into(),
            model: "claude".into(),
            status: AttemptStatus::Succeeded,
            http_status: None,
            failure: None,
            usage: UsageReport { input: Count::Reported(100), output: Count::Reported(20), ..Default::default() },
            accounting: None,
            latency_ms: Some(10),
            ttft_ms: Some(2),
            cost_micros: Some(5),
            cost_partial: false,
            cost_kind: CostKind::ApiEstimate,
            price_card_id: None,
            response_id: Some(format!("{request}-response")),
        },
    };
    operation(2 * i + 1, value.attempt_id.clone(), serde_json::to_value(value).unwrap())
}

fn request(i: u64) -> Operation {
    let request = format!("request-{i}");
    let value = RequestValue {
        origin: "remote".into(),
        request_id: request.clone(),
        record: RequestRecord {
            created_ms: 1_000 + i as i64,
            finished_ms: 1_020 + i as i64,
            caller: attribution(&format!("thread-{}", i % THREADS)),
            model: "claude".into(),
            status: RequestStatus::Succeeded,
            attempts: 1,
        },
    };
    operation(2 * i + 2, format!("request:{request}"), serde_json::to_value(value).unwrap())
}

/// Creates `dir/gateway/gateway.db` holding the applied 75,000-op journal
/// and its usage projections. Returns the database path.
pub fn build(dir: &Path) -> std::path::PathBuf {
    drop(GatewayStore::open(dir).unwrap());
    let path = dir.join("gateway/gateway.db");
    let mut db = Connection::open(&path).unwrap();
    let tx = db.transaction().unwrap();
    for i in 0..REQUESTS {
        for op in [attempt(i), request(i)] {
            tx.execute(
                "INSERT INTO replica_ops(author,seq,group_id,domain,key,payload_json,context_json,signature,received_ms) VALUES (?1,?2,?3,'gateway.usage',?4,?5,'{}','',0)",
                params![op.id.author, op.id.seq as i64, op.group, op.key, op.payload.to_string()],
            )
            .unwrap();
            replica::usage::apply(&tx, &op).unwrap();
            tx.execute("INSERT INTO replica_applied(domain,author,seq) VALUES ('gateway.usage',?1,?2)", params![op.id.author, op.id.seq as i64]).unwrap();
        }
    }
    tx.commit().unwrap();
    path
}
