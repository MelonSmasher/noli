#![allow(clippy::unwrap_used, clippy::expect_used)]
use noli_gateway::{
    accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope},
    auth::SecretRef,
    caller::{CallerIdentity, CallerKind, TokenScope},
    canonical::{Count, UsageReport, WireProtocol},
    ids::{AccountId, AttemptId, MachineId, RequestId},
    ledger::{
        aggregate::{Machines, Query, Totals, UsageReader, UsageSource, bundle_totals},
        store::GatewayStore,
        *,
    },
    policy::ScheduleMode,
    pricing::normalize,
    provider::{Channel, ProviderFamily},
    replica::{
        self, Domain, OpId, Operation, UsageValue,
        usage::{Attribution, FleetUsageSource, RequestRecord, RequestValue, UsageRecord},
    },
    router::ReasonCode,
    store::StoreError,
};
use rusqlite::params;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Instant,
};

fn query() -> Query {
    Query {
        from_ms: i64::MIN,
        to_ms: i64::MAX,
        machines: Machines::Fleet,
        accounts: None,
        models: None,
        thread_id: None,
        component: None,
    }
}
fn reader(store: &Arc<GatewayStore>, local: &str) -> UsageReader {
    UsageReader::new(store.clone(), MachineId::new(local))
        .with_source(Arc::new(FleetUsageSource::new(local)))
}
fn account(store: &GatewayStore) -> AccountId {
    let id = AccountId::new("account");
    store
        .upsert(AccountRecord {
            id: id.clone(),
            secret: SecretRef::for_account(&id),
            family: ProviderFamily::OpenAi,
            channel: Channel::ApiKey { workspace_id: None },
            label: "Test".into(),
            plan: None,
            state: AccountState::Ready,
            origin: MachineId::new("local"),
            sync: SecretSyncScope::Fleet,
            created_ms: 0,
            updated_ms: 0,
        })
        .unwrap();
    id
}
fn new_request(id: &str, thread: &str, caller: &str, at: i64) -> NewRequest {
    let mut identity = CallerIdentity {
        machine: MachineId::new(caller),
        kind: CallerKind::ManagedSession {
            thread_id: thread.into(),
            binding_id: "binding".into(),
            native_session_id: "session".into(),
        },
        scope: TokenScope {
            models: None,
            budget_usd_micros: None,
            expires_ms: i64::MAX,
        },
    };
    if caller != "local" {
        identity = CallerIdentity {
            machine: MachineId::new("local"),
            scope: identity.scope.clone(),
            kind: CallerKind::Remote {
                origin: Box::new(identity),
                peer: MachineId::new(caller),
            },
        };
    }
    NewRequest {
        id: RequestId::new(id),
        origin: MachineId::new("local"),
        caller: identity,
        subagent_hint: None,
        project_id: None,
        fleet_project_id: None,
        client_protocol: WireProtocol::OpenAiResponses,
        requested_model: "model".into(),
        resolved_model: None,
        created_ms: at,
    }
}
fn new_attempt(request: &RequestId, account: &AccountId, n: u32) -> NewAttempt {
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
        started_ms: 100,
        injected_tools: Vec::new(),
    }
}
fn outcome(status: AttemptStatus, value: u64) -> AttemptOutcome {
    let accounting = normalize::account(
        ProviderFamily::OpenAi,
        WireProtocol::OpenAiResponses,
        Some(&json!({"input_tokens":value,"output_tokens":2})),
        &normalize::UsageApplicability {
            cache_read: normalize::Applicability::Applicable,
            cache_write_5m: normalize::Applicability::NotApplicable,
            cache_write_1h: normalize::Applicability::NotApplicable,
            reasoning: normalize::Applicability::Applicable,
            images: normalize::Applicability::NotApplicable,
            web_search_calls: normalize::Applicability::NotApplicable,
            observed_output_images: None,
        },
    );
    AttemptOutcome {
        status,
        http_status: Some(200),
        error_class: None,
        failure: None,
        retry_after_ms: None,
        upstream_response_id: Some(format!("response-{value}")),
        usage: UsageReport {
            input: accounting.input.canonical(),
            output: accounting.output.canonical(),
            cache_read: accounting.cache_read.canonical(),
            cache_write: accounting.cache_write.canonical(),
            cache_write_5m: accounting.cache_write_5m.canonical(),
            cache_write_1h: accounting.cache_write_1h.canonical(),
            reasoning: accounting.reasoning.canonical(),
            images: accounting.images.canonical(),
            web_search_calls: accounting.web_search_calls.canonical(),
        },
        accounting,
        finished_ms: 120,
    }
}
fn attribution(caller: &str, thread: &str) -> Attribution {
    Attribution {
        machine: caller.into(),
        project: None,
        fleet_project: None,
        thread: Some(thread.into()),
        task: None,
        component: None,
    }
}
fn fleet_attempt(origin: &str, request: &str, n: u32, caller: &str, thread: &str) -> Operation {
    let value = UsageValue {
        origin: origin.into(),
        attempt_id: format!("{request}-attempt-{n}"),
        record: UsageRecord {
            request_id: request.into(),
            n,
            created_ms: 10,
            started_ms: 10,
            finished_ms: 20,
            caller: attribution(caller, thread),
            account_id: "remote-account".into(),
            account_label: "Remote".into(),
            provider: "openai".into(),
            model: format!("model-{n}"),
            status: if n == 1 {
                AttemptStatus::FailedBeforeDelivery
            } else {
                AttemptStatus::Succeeded
            },
            http_status: None,
            failure: None,
            usage: UsageReport {
                input: Count::Reported(u64::from(n) * 7),
                ..Default::default()
            },
            accounting: None,
            latency_ms: Some(10),
            ttft_ms: Some(2),
            cost_micros: Some(u64::from(n)),
            cost_partial: n % 2 == 0,
            cost_kind: CostKind::ApiEstimate,
            price_card_id: None,
            response_id: Some(format!("{request}-response-{n}")),
        },
    };
    Operation {
        id: OpId {
            author: origin.into(),
            seq: u64::from(n),
        },
        group: "fleet".into(),
        domain: Domain::Usage,
        key: value.attempt_id.clone(),
        context: BTreeMap::new(),
        payload: serde_json::to_value(value).unwrap(),
        signature: String::new(),
    }
}
fn fleet_request(origin: &str, request: &str, caller: &str, thread: &str, seq: u64) -> Operation {
    let value = RequestValue {
        origin: origin.into(),
        request_id: request.into(),
        record: RequestRecord {
            created_ms: 10,
            finished_ms: 30,
            caller: attribution(caller, thread),
            model: "final-model".into(),
            status: RequestStatus::Succeeded,
            attempts: 2,
        },
    };
    Operation {
        id: OpId {
            author: origin.into(),
            seq,
        },
        group: "fleet".into(),
        domain: Domain::Usage,
        key: format!("request:{request}"),
        context: BTreeMap::new(),
        payload: serde_json::to_value(value).unwrap(),
        signature: String::new(),
    }
}
fn ingest(store: &GatewayStore, mut operation: Operation) {
    store
        .write_blocking(move |conn| {
            let tx = conn.transaction().map_err(database)?;
            let request = operation.payload["request_id"].as_str().or_else(||operation.payload["record"]["request_id"].as_str()).unwrap();
            let base: i64 = tx.query_row("SELECT COALESCE((SELECT seq/1000 FROM replica_ops WHERE author=?1 AND (json_extract(payload_json,'$.request_id')=?2 OR json_extract(payload_json,'$.record.request_id')=?2) LIMIT 1),(SELECT COALESCE(MAX(seq)/1000,0)+1 FROM replica_ops WHERE author=?1))",params![operation.id.author,request],|r|r.get(0)).map_err(database)?;
            operation.id.seq += (base as u64)*1000;
            tx.execute("INSERT OR IGNORE INTO replica_ops(author,seq,group_id,domain,key,payload_json,context_json,signature,received_ms) VALUES (?1,?2,?3,'gateway.usage',?4,?5,'{}','',0)",params![operation.id.author,operation.id.seq as i64,operation.group,operation.key,operation.payload.to_string()]).map_err(database)?;
            replica::usage::apply(&tx, &operation).map_err(database)?;
            tx.commit().map_err(database)
        })
        .unwrap();
}
fn database(error: impl std::fmt::Display) -> StoreError {
    StoreError::Database(error.to_string())
}

// The pre-projection path: local raw requests first, then full fleet loads;
// filter by caller before deduplicating request IDs, exactly as caller_requests did.
fn oracle(
    store: &Arc<GatewayStore>,
    local: &str,
    thread: Option<&str>,
) -> BTreeMap<String, Totals> {
    let local_reader = UsageReader::new(store.clone(), MachineId::new(local));
    let mut rows = Vec::new();
    let mut cursor = None;
    loop {
        let (page, next) = local_reader.requests(query(), cursor, 200).unwrap();
        rows.extend(page);
        if next.is_none() {
            break;
        }
        cursor = next;
    }
    let source = FleetUsageSource::new(local);
    rows.extend(
        store
            .read_blocking(move |conn| source.requests(conn, &query(), None))
            .unwrap(),
    );
    let mut seen = BTreeSet::new();
    let mut totals: BTreeMap<String, Totals> = BTreeMap::new();
    for row in rows {
        let dimensions = &row.bundle.dimensions;
        if dimensions
            .caller_machine
            .as_deref()
            .unwrap_or(&dimensions.machine)
            == local
            && thread.is_none_or(|thread| dimensions.thread.as_deref() == Some(thread))
            && seen.insert(row.cursor.request_id)
            && let Some(thread) = &dimensions.thread
        {
            totals
                .entry(thread.clone())
                .or_default()
                .merge(&bundle_totals(&row.bundle));
        }
    }
    totals
}
fn equivalent(store: &Arc<GatewayStore>) {
    let usage = reader(store, "local");
    let threads = usage.threads().unwrap();
    assert_eq!(threads, oracle(store, "local", None));
    let mut replay = BTreeMap::new();
    apply_changes(&mut replay, usage.thread_changes(0).unwrap().changed);
    assert_eq!(replay, threads, "the changed-thread cursor replays to the full totals");
}
fn apply_changes(mirror: &mut BTreeMap<String, Totals>, changed: Vec<(String, Option<Totals>)>) {
    for (thread, totals) in changed {
        match totals {
            Some(totals) => mirror.insert(thread, totals),
            None => mirror.remove(&thread),
        };
    }
}

// Rule 5/11: live thread totals consume only changed threads. A cursor-based
// mirror stays equal to the full read, and repeated input reports nothing.
#[test]
fn thread_changes_mirror_full_totals_and_report_only_changed_threads() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let usage = reader(&store, "local");
    usage.initialize().unwrap();
    let mut mirror = BTreeMap::new();
    let mut cursor = 0;
    let mut random = 0x2545_f491_u64;
    for i in 0..16 {
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
        let thread = format!("thread-{}", random % 5);
        let caller = if random.is_multiple_of(5) { "other-caller" } else { "local" };
        let id = format!("fleet-{i}");
        let mut events = vec![
            fleet_attempt("origin", &id, 1, caller, &thread),
            fleet_request("origin", &id, caller, &thread, 50),
            fleet_attempt("origin", &id, 2, caller, &thread),
        ];
        if random.is_multiple_of(2) {
            events.reverse();
        }
        for event in events {
            ingest(&store, event.clone());
            let changes = usage.thread_changes(cursor).unwrap();
            assert!(changes.changed.len() <= 1, "one request touches only its own thread");
            cursor = changes.cursor;
            apply_changes(&mut mirror, changes.changed);
            assert_eq!(mirror, usage.threads().unwrap());
            ingest(&store, event);
            let repeated = usage.thread_changes(cursor).unwrap();
            assert!(repeated.changed.is_empty(), "an unchanged projection reports no thread");
            assert_eq!(repeated.cursor, cursor);
        }
    }
    equivalent(&store);
    drop(usage);
    drop(store);
    let reopened = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let usage = reader(&reopened, "local");
    usage.initialize().unwrap();
    assert!(usage.thread_changes(cursor).unwrap().changed.is_empty(), "cursors survive restart");
}

#[tokio::test]
async fn randomized_local_and_fleet_sequences_match_full_load_oracle() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store);
    reader(&store, "local").initialize().unwrap();
    let mut random = 0x9e37_79b9_u64;
    for i in 0..24 {
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
        let request = store
            .begin_request(new_request(
                &format!("local-{i}"),
                &format!("thread-{}", random % 5),
                if random.is_multiple_of(4) {
                    "remote-caller"
                } else {
                    "local"
                },
                i,
            ))
            .await
            .unwrap();
        equivalent(&store);
        for n in 1..=1 + (random % 3) as u32 {
            let attempt = store
                .begin_attempt(new_attempt(&request, &account, n))
                .await
                .unwrap();
            equivalent(&store);
            if n == 1 && random.is_multiple_of(7) {
                break;
            }
            store.mark_first_byte(&attempt, 105);
            store
                .finish_attempt(
                    &attempt,
                    outcome(
                        if n % 2 == 0 {
                            AttemptStatus::Succeeded
                        } else {
                            AttemptStatus::FailedBeforeDelivery
                        },
                        random % 1000,
                    ),
                )
                .await
                .unwrap();
            equivalent(&store);
        }
        let open = store.read_blocking({ let request = request.clone(); move |conn| conn.query_row("SELECT EXISTS(SELECT 1 FROM attempts WHERE request_id=?1 AND status='open')", [request.as_str()], |r| r.get::<_, bool>(0)).map_err(database) }).unwrap();
        if !open && !random.is_multiple_of(5) {
            store
                .finish_request(
                    &request,
                    RequestOutcome {
                        status: RequestStatus::Succeeded,
                        resolved_model: None,
                        first_byte_ms: Some(105),
                        finished_ms: 130,
                    },
                )
                .await
                .unwrap();
            equivalent(&store);
        }
        let id = if i % 4 == 0 {
            format!("local-{i}")
        } else {
            format!("fleet-{i}")
        };
        let caller = if i % 3 == 0 { "other-caller" } else { "local" };
        let thread = format!("thread-{}", random % 5);
        let mut events = vec![
            fleet_attempt("z-origin", &id, 2, caller, &thread),
            fleet_request("z-origin", &id, caller, &thread, 100),
            fleet_attempt("z-origin", &id, 1, caller, &thread),
            fleet_request("z-origin", &id, caller, &thread, 50),
            fleet_attempt("a-origin", &id, 2, caller, &thread),
            fleet_attempt("local", &format!("self-{i}"), 2, "local", &thread),
        ];
        if random.is_multiple_of(2) {
            events.reverse();
        }
        for event in events {
            ingest(&store, event.clone());
            equivalent(&store);
            ingest(&store, event);
            equivalent(&store);
        }
    }
    store.recover(200).unwrap();
    equivalent(&store);
    let expected = reader(&store, "local").threads().unwrap();
    drop(store);
    let reopened = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let usage = reader(&reopened, "local");
    let revision = reopened.revision();
    usage.initialize().unwrap();
    assert_eq!(
        reopened.revision(),
        revision,
        "completed backfill is a no-op on reopen"
    );
    assert_eq!(usage.threads().unwrap(), expected);
    equivalent(&reopened);
    ingest(
        &reopened,
        fleet_attempt("new-origin", "after-restart", 1, "local", "thread-new"),
    );
    equivalent(&reopened);
}

#[test]
fn out_of_order_attribution_filters_whole_requests_before_deduplication() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    reader(&store, "local").initialize().unwrap();
    for event in [
        fleet_request("remote", "lifecycle-first", "local", "thread", 10),
        fleet_attempt("remote", "lifecycle-first", 2, "other", "thread"),
        fleet_attempt("remote", "lifecycle-first", 1, "local", "thread"),
        fleet_attempt("remote", "attempt-first", 2, "local", "thread"),
        fleet_attempt("remote", "attempt-first", 1, "other", "thread"),
        fleet_request("remote", "attempt-first", "local", "thread", 10),
        fleet_attempt("z-origin", "attempt-first", 1, "local", "thread"),
    ] {
        ingest(&store, event);
        equivalent(&store);
    }
}

#[test]
fn overflowed_threads_keep_full_load_quality_semantics() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    reader(&store, "local").initialize().unwrap();
    for (request, n, input) in [
        ("overflow-b", 1, 10),
        ("overflow-a", 1, u64::MAX - 4),
        ("overflow-a", 2, 1),
        ("overflow-c", 1, 3),
    ] {
        let mut event = fleet_attempt("remote", request, n, "local", "overflow-thread");
        let mut value: UsageValue = serde_json::from_value(event.payload).unwrap();
        value.record.usage.input = Count::Reported(input);
        event.payload = serde_json::to_value(value).unwrap();
        ingest(&store, event);
        equivalent(&store);
    }
    let before = reader(&store, "local").threads().unwrap();
    drop(store);
    let reopened = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let usage = reader(&reopened, "local");
    usage.initialize().unwrap();
    assert_eq!(usage.threads().unwrap(), before);
    equivalent(&reopened);
}

#[tokio::test]
async fn retention_preserves_permanent_thread_totals() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store);
    let usage = reader(&store, "local");
    usage.initialize().unwrap();
    let request = store
        .begin_request(new_request("retained-local", "thread", "local", 10))
        .await
        .unwrap();
    let attempt = store
        .begin_attempt(new_attempt(&request, &account, 1))
        .await
        .unwrap();
    store
        .finish_attempt(&attempt, outcome(AttemptStatus::Succeeded, 10))
        .await
        .unwrap();
    store
        .finish_request(
            &request,
            RequestOutcome {
                status: RequestStatus::Succeeded,
                resolved_model: None,
                first_byte_ms: None,
                finished_ms: 130,
            },
        )
        .await
        .unwrap();
    for n in [2, 1] {
        ingest(
            &store,
            fleet_attempt("remote", "retained-fleet", n, "local", "thread"),
        );
    }
    ingest(
        &store,
        fleet_request("remote", "retained-fleet", "local", "thread", 10),
    );
    let expected = usage.threads().unwrap();
    assert_eq!(
        store
            .retain_usage(retention::RAW_RETENTION_MS + 1000, 100)
            .await
            .unwrap()
            .requests,
        2
    );
    assert_eq!(usage.threads().unwrap(), expected);
    ingest(
        &store,
        fleet_attempt("remote", "retained-fleet", 2, "local", "thread"),
    );
    assert_eq!(usage.threads().unwrap(), expected);
    drop(usage);
    drop(store);
    let reopened = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let usage = reader(&reopened, "local");
    usage.initialize().unwrap();
    assert_eq!(usage.threads().unwrap(), expected);
}

#[tokio::test]
async fn projection_initialization_is_atomic_idempotent_and_identity_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    store
        .begin_request(new_request("legacy", "legacy-thread", "local", 10))
        .await
        .unwrap();
    ingest(
        &store,
        fleet_attempt("remote", "legacy-remote", 1, "local", "legacy-thread"),
    );
    let usage = reader(&store, "local");
    // Abort mid-backfill: no identity or partial contributions may survive.
    store.write_blocking(|conn| conn.execute_batch("CREATE TRIGGER interrupt_projection BEFORE INSERT ON usage_caller_requests WHEN NEW.request_id='legacy-remote' BEGIN SELECT RAISE(ABORT,'interrupted backfill'); END;").map_err(database)).unwrap();
    assert!(usage.initialize().is_err());
    assert_eq!(
        store
            .read_blocking(|conn| conn
                .query_row("SELECT COUNT(*) FROM usage_projection_meta", [], |r| r
                    .get::<_, i64>(0))
                .map_err(database))
            .unwrap(),
        0
    );
    assert!(usage.threads().unwrap().is_empty());
    store
        .write_blocking(|conn| {
            conn.execute_batch("DROP TRIGGER interrupt_projection")
                .map_err(database)
        })
        .unwrap();
    usage.initialize().unwrap();
    equivalent(&store);
    assert_eq!(usage.threads().unwrap()["legacy-thread"].requests, 2);
    let revision = store.usage_revision();
    usage.initialize().unwrap();
    assert_eq!(store.usage_revision(), revision);
    let other = reader(&store, "different-machine");
    other.initialize().unwrap();
    assert!(other.threads().unwrap().is_empty());
    usage.initialize().unwrap();
    equivalent(&store);
}

#[test]
fn only_usage_writes_advance_usage_revision_and_reads_never_write() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store);
    let usage = reader(&store, "local");
    usage.initialize().unwrap();
    let revision = store.usage_revision();
    store
        .save_catalog_snapshot(&account, 1, Some(Vec::new()))
        .unwrap();
    let policy = store.policy().unwrap();
    store.set_policy(policy.revision, policy.policy).unwrap();
    store.write_blocking(|conn| conn.execute("INSERT INTO quota_observations(account_id,window,used_bp,observed_ms,source) VALUES ('account','5h',100,1,'probe')", []).map(|_| ()).map_err(database)).unwrap();
    assert_eq!(store.usage_revision(), revision);
    // Another machine's caller still changes fleet usage views, not live totals.
    let operation = fleet_attempt("remote", "nonlocal-caller", 1, "other", "other-thread");
    ingest(&store, operation.clone());
    assert!(store.usage_revision() > revision);
    let revision = store.usage_revision();
    ingest(&store, operation);
    assert_eq!(
        store.usage_revision(),
        revision,
        "duplicate ingest is a no-op"
    );
    let all = store.revision();
    usage.threads().unwrap();
    usage.overview(query()).unwrap();
    usage.requests(query(), None, 10).unwrap();
    usage
        .messages("thread".into(), vec!["response".into()])
        .unwrap();
    usage.freshness(query()).unwrap();
    assert_eq!(store.revision(), all);
}

#[test]
fn thread_refresh_does_not_wait_for_a_busy_writer() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let usage = reader(&store, "local");
    usage.initialize().unwrap();
    let (started, waiting) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let writer_store = store.clone();
    let writer = std::thread::spawn(move || {
        writer_store.write_blocking(move |_| {
            started.send(()).unwrap();
            released
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
            Ok(())
        })
    });
    waiting
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    let (finished, result) = std::sync::mpsc::channel();
    let read = std::thread::spawn(move || finished.send(usage.threads()).unwrap());
    let read_result = result.recv_timeout(std::time::Duration::from_secs(2));
    release.send(()).unwrap();
    writer.join().unwrap().unwrap();
    read.join().unwrap();
    assert!(read_result.unwrap().unwrap().is_empty());
}

#[test]
fn filtered_fleet_queries_do_not_decode_unrelated_history() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    ingest(
        &store,
        fleet_attempt("remote", "wanted", 2, "local", "wanted-thread"),
    );
    store.write_blocking(|conn| {
        for (id, created, thread) in [("old", -100, "wanted-thread"), ("other", 10, "other-thread")] {
            let payload = json!({"request_id":id,"created_ms":created,"caller":{"thread":thread,"machine":"local"}}).to_string();
            conn.execute("INSERT INTO fleet_attempts(origin,attempt_id,payload_json,usage_created_ms,usage_thread,usage_caller,usage_request_id) VALUES ('remote',?1,?2,?3,?4,'local',?1)", params![id,payload,created,thread]).map_err(database)?;
            conn.execute("INSERT INTO fleet_requests(origin,request_id,seq,payload_json,usage_created_ms,usage_thread,usage_caller) VALUES ('remote',?1,1,?2,?3,?4,'local')", params![id,payload,created,thread]).map_err(database)?;
        }
        Ok(())
    }).unwrap();
    let mut q = query();
    q.from_ms = 0;
    q.to_ms = 100;
    q.thread_id = Some("wanted-thread".into());
    let usage = reader(&store, "local");
    assert_eq!(usage.requests(q.clone(), None, 10).unwrap().0.len(), 1);
    assert_eq!(usage.overview(q).unwrap().attempts, 1);
    assert_eq!(
        usage
            .messages("wanted-thread".into(), vec!["wanted-response-2".into()])
            .unwrap()
            .len(),
        1
    );
}

#[test]
#[ignore = "synthetic 75k-op debug performance measurement"]
fn measure_usage_refresh_and_single_thread() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    store.write_blocking(|conn| {
        let tx = conn.transaction().map_err(database)?;
        for i in 0..37_500 {
            let id = format!("synthetic-{i}");
            let thread = format!("thread-{}", i % 250);
            let attempt = fleet_attempt("remote", &id, 2, "local", &thread);
            let request = fleet_request("remote", &id, "local", &thread, 3);
            tx.execute("INSERT INTO fleet_attempts(origin,attempt_id,payload_json,usage_created_ms,usage_thread,usage_caller,usage_request_id,usage_response_id) VALUES ('remote',?1,?2,10,?3,'local',?4,?5)", params![attempt.key, attempt.payload["record"].to_string(),thread,id,format!("{id}-response-2")]).map_err(database)?;
            tx.execute("INSERT INTO fleet_requests(origin,request_id,seq,payload_json,usage_created_ms,usage_thread,usage_caller) VALUES ('remote',?1,3,?2,10,?3,'local')", params![id, request.payload["record"].to_string(),thread]).map_err(database)?;
        }
        tx.commit().map_err(database)
    }).unwrap();
    let usage = reader(&store, "local");
    usage.initialize().unwrap();
    let start = Instant::now();
    let before = oracle(&store, "local", None);
    let full_refresh = start.elapsed();
    let start = Instant::now();
    let after = usage.threads().unwrap();
    let projected_refresh = start.elapsed();
    assert_eq!(before, after);
    let start = Instant::now();
    let before_thread = oracle(&store, "local", Some("thread-42"));
    let full_thread = start.elapsed();
    let mut q = query();
    q.thread_id = Some("thread-42".into());
    let start = Instant::now();
    let after_thread = usage.overview(q).unwrap();
    let indexed_thread = start.elapsed();
    let mut expected = before_thread["thread-42"].clone();
    expected.interval = after_thread.interval;
    assert_eq!(expected, after_thread);
    println!(
        "debug 75000 usage ops: full-load thread refresh {full_refresh:?}, projection {projected_refresh:?}; full-load single-thread {full_thread:?}, indexed single-thread {indexed_thread:?}"
    );
}
