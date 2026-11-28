#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Query-plan guard for the Gateway database, including the server's gateway
//! module (PERFORMANCE.md section 5, `docs/query-plans.md`). The engine is
//! shared with Core: `crates/noli-core/tests/support/query_plan_guard.rs`.

#[path = "../../noli-core/tests/support/query_plan_guard.rs"]
mod guard;

use std::path::{Path, PathBuf};

use guard::{Allow, UNPREPARED};
use noli_gateway::ledger::store::GatewayStore;
use rusqlite::Connection;

/// Sources whose statements run against `gateway.db`.
const ROOTS: &[&str] = &["noli-gateway/src", "noli-server/src/gateway"];

/// Reviewed exceptions. Hot paths: the send/route path, usage reads, the
/// replication exchange, retention and telemetry timers. A statement that
/// runs once at startup or during a migration may scan.
const ALLOW: &[Allow] = &[
    // Startup and migration.
    Allow {
        file: "noli-gateway/src/images/media.rs",
        sql: "SELECT id FROM image_media",
        plan: &["SCAN image_media USING COVERING INDEX image_media_retention"],
        why: "startup reconciliation of stored media with their files",
    },
    Allow {
        file: "noli-gateway/src/ledger/recovery.rs",
        sql: "SELECT id FROM requests WHERE status='open'",
        plan: &["SCAN requests"],
        why: "startup recovery of interrupted requests",
    },
    Allow {
        file: "noli-gateway/src/ledger/recovery.rs",
        sql: "SELECT id FROM attempts WHERE status='open'",
        plan: &["SCAN attempts"],
        why: "startup recovery of interrupted attempts",
    },
    Allow {
        file: "noli-gateway/src/ledger/recovery.rs",
        sql: "UPDATE attempts SET status = 'interrupted'",
        plan: &["SCAN attempts"],
        why: "startup recovery",
    },
    Allow {
        file: "noli-gateway/src/ledger/recovery.rs",
        sql: "UPDATE requests SET status = 'interrupted'",
        plan: &["SCAN requests"],
        why: "startup recovery",
    },
    Allow {
        file: "noli-gateway/src/ledger/store.rs",
        sql: "SELECT count(*) FROM policies",
        plan: &["SCAN policies USING COVERING INDEX sqlite_autoindex_policies_1"],
        why: "store open; one row per policy profile",
    },
    Allow {
        file: "noli-gateway/src/ledger/store.rs",
        sql: "SELECT id FROM attempts WHERE status = 'open'",
        plan: &["SCAN attempts"],
        why: "store open, before admission",
    },
    Allow {
        file: "noli-gateway/src/ledger/store.rs",
        sql: "SELECT count(*) FROM sqlite_schema",
        plan: &["SCAN sqlite_master"],
        why: "migration backup decision",
    },
    Allow {
        file: "noli-gateway/src/router/cooldown.rs",
        sql: "SELECT account_id,model,until_ms,failures,class_json FROM routing_cooldowns",
        plan: &["SCAN routing_cooldowns"],
        why: "loaded once into memory; at most two independent scopes per cooling account and model",
    },
    Allow {
        file: "noli-gateway/src/quota/reader.rs",
        sql: "SELECT account_id,window,source,used_bp",
        plan: &["SCAN quota_observations"],
        why: "loaded once at open; current windows per account",
    },
    Allow {
        file: "noli-gateway/src/quota/reader.rs",
        sql: "SELECT account_id,credits_json,source,observed_ms FROM quota_credit_observations",
        plan: &["SCAN quota_credit_observations"],
        why: "loaded once at open; current credits per account",
    },
    Allow {
        file: "noli-gateway/src/quota/reader.rs",
        sql: "SELECT account_id,evidence_json,observed_ms,all_before_ms,paid_before_ms FROM quota_recovery",
        plan: &["SCAN quota_recovery"],
        why: "loaded once at open; one current committed recovery record per configured account, cascading on deletion",
    },
    Allow {
        file: "noli-gateway/src/quota/reader.rs",
        sql: "SELECT account_id,state_json,observed_ms FROM quota_unified_observations",
        plan: &["SCAN quota_unified_observations"],
        why: "loaded once at open; one current header-reported Claude state per configured account, cascading on deletion",
    },
    // Small configuration and membership tables.
    Allow { file: "noli-gateway/src/ledger/store.rs", sql: "SELECT id, revision, policy_json FROM policies", plan: &["SCAN policies"], why: "republished to memory after a policy commit; one row per profile" },
    Allow { file: "noli-gateway/src/ledger/store.rs", sql: "SELECT id, family, channel_json", plan: &["SCAN accounts"], why: "configured accounts, loaded into memory" },
    Allow { file: "noli-gateway/src/policy/settings.rs", sql: "UPDATE policies SET policy_json=?1", plan: &["SCAN policies"], why: "one row per profile" },
    Allow { file: "noli-gateway/src/policy/settings.rs", sql: "SELECT DISTINCT profile,key FROM replica_policy_heads", plan: &["USE TEMP B-TREE FOR ORDER BY"], why: "policy keys of two profiles" },
    Allow { file: "noli-gateway/src/policy/replicate.rs", sql: "SELECT h.profile,h.key FROM replica_policy_heads h", plan: &["USE TEMP B-TREE FOR ORDER BY"], why: "one author's policy heads (replica_policy_heads_op, 0030)" },
    Allow { file: "noli-gateway/src/replica/journal.rs", sql: "SELECT o.author,o.seq,o.group_id,o.domain,o.key,o.payload_json,o.context_json,o.signature FROM replica_ops o JOIN replica_policy_heads h", plan: &["USE TEMP B-TREE FOR ORDER BY"], why: "the competing heads of one policy key" },
    Allow { file: "noli-gateway/src/replica/journal.rs", sql: "SELECT profile,key FROM replica_policy_heads GROUP BY", plan: &["SCAN replica_policy_heads"], why: "policy heads: one per profile and key" },
    Allow { file: "noli-gateway/src/pricing/card.rs", sql: "SELECT DISTINCT model_ref FROM price_versions", plan: &["SCAN price_versions USING COVERING INDEX price_versions_lookup"], why: "price list view; one entry per priced model version" },
    Allow { file: "noli-gateway/src/pricing/card.rs", sql: "SELECT c.id,c.card_json,v.effective_from_ms FROM price_versions v", plan: &["USE TEMP B-TREE FOR ORDER BY"], why: "one model's price versions" },
    Allow { file: "noli-gateway/src/pricing/feed.rs", sql: "SELECT a.family,s.models_json FROM catalog_snapshots s", plan: &["SCAN s"], why: "one catalog snapshot per account" },
    Allow { file: "noli-gateway/src/quota/reader.rs", sql: "SELECT limit_window_seconds FROM quota_observations", plan: &["USE TEMP B-TREE FOR ORDER BY"], why: "one account window's current observations" },
    Allow { file: "noli-server/src/gateway/accounting.rs", sql: "SELECT window,observed_ms FROM quota_observations WHERE account_id", plan: &["USE TEMP B-TREE FOR ORDER BY"], why: "one account's current windows" },
    Allow { file: "noli-server/src/gateway/rpc_policy.rs", sql: "SELECT s.role FROM routing_role_suggestions s", plan: &["SCAN s"], why: "role suggestions (a handful)" },
    Allow { file: "noli-server/src/gateway/rpc_policy.rs", sql: "SELECT id,revision FROM policies", plan: &["SCAN policies"], why: "one row per profile" },
    Allow { file: "noli-server/src/gateway/rpc_policy.rs", sql: "SELECT revision FROM policies", plan: &["SCAN policies"], why: "one row per profile" },
    Allow { file: "noli-gateway/src/replica/compaction.rs", sql: "SELECT author,through_seq FROM replica_usage_checkpoints", plan: &["SCAN replica_usage_checkpoints"], why: "one checkpoint per fleet author" },
    Allow { file: "noli-gateway/src/replica/compaction.rs", sql: "SELECT author FROM replica_usage_checkpoints WHERE group_id=?1 ORDER BY", plan: &["SCAN replica_usage_checkpoints"], why: "one checkpoint per fleet author" },
    Allow { file: "noli-gateway/src/replica/compaction.rs", sql: "SELECT author FROM replica_usage_checkpoints WHERE group_id=?1", plan: &["SCAN replica_usage_checkpoints"], why: "one checkpoint per fleet author" },
    Allow { file: "noli-gateway/src/replica/compaction.rs", sql: "SELECT c.author FROM replica_usage_checkpoints c", plan: &["SCAN c"], why: "one checkpoint per fleet author" },
    // Pending sets and bounded stores.
    Allow { file: "noli-gateway/src/replica/usage.rs", sql: "SELECT attempt_id,payload_json FROM usage_outbox", plan: &["SCAN usage_outbox"], why: "the unpublished outbox, drained in key order" },
    Allow { file: "noli-gateway/src/replica/usage.rs", sql: "SELECT request_id,payload_json FROM usage_request_outbox", plan: &["SCAN usage_request_outbox"], why: "the unpublished outbox, drained in key order" },
    Allow { file: "noli-gateway/src/images/media.rs", sql: "SELECT id,byte_len FROM image_media WHERE expires_ms>?1", plan: &["SCAN image_media USING INDEX image_media_retention"], why: "the byte-capped media store, evicted oldest first" },
    // Usage and Metrics reads: audited and owned by #286.
    Allow { file: "noli-gateway/src/ledger/aggregate.rs", sql: "SELECT thread_id,totals_json FROM usage_thread_totals", plan: &["SCAN usage_thread_totals USING INDEX sqlite_autoindex_usage_thread_totals_1"], why: "usage read (#286): the per-thread totals projection itself" },
    Allow { file: "noli-gateway/src/ledger/aggregate.rs", sql: "DELETE FROM usage_thread_totals", plan: &["SCAN usage_thread_totals"], why: "usage projection rebuild (#286)" },
    Allow { file: "noli-gateway/src/ledger/aggregate.rs", sql: "SELECT totals_json FROM usage_caller_requests WHERE thread_id", plan: &["USE TEMP B-TREE FOR ORDER BY"], why: "usage read (#286): one changed thread's requests" },
    Allow { file: "noli-gateway/src/ledger/aggregate.rs", sql: "SELECT r.id,r.origin_machine ... a.upstream_response_id IN", plan: &["USE TEMP B-TREE FOR ORDER BY"], why: "message usage read (#286): one thread's requested responses" },
    Allow { file: "noli-gateway/src/replica/usage.rs", sql: "SELECT author,MAX(received_ms) FROM", plan: &["SCAN replica_usage_frontier", "SCAN replica_usage_bases", "USE TEMP B-TREE FOR GROUP BY"], why: "usage freshness (#286): one row per fleet author" },
    Allow { file: "noli-gateway/src/replica/usage.rs", sql: "SELECT origin,payload_json FROM fleet_priced_attempt_records", plan: &["SCAN a USING INDEX fleet_attempts_op"], why: "prefix completed with indexed filters (#286, #289 priced view)" },
    Allow { file: "noli-gateway/src/replica/usage.rs", sql: "SELECT origin,request_id,payload_json FROM fleet_request_records", plan: &["SCAN r USING INDEX fleet_requests_finished"], why: "prefix completed with indexed filters (#286)" },
    Allow { file: "noli-server/src/gateway/rpc_usage.rs", sql: "SELECT machine_id,name FROM usage_machine_names", plan: &["SCAN usage_machine_names"], why: "usage read (#286): one name per machine" },
];

fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn database(dir: &Path) -> Connection {
    drop(GatewayStore::open(dir).unwrap());
    Connection::open(dir.join("gateway/gateway.db")).unwrap()
}

fn checked(db: &Connection) -> Vec<guard::Checked> {
    let statements = guard::discover(&crates_dir(), ROOTS, &[]);
    guard::check(&statements, |_| db, ALLOW)
}

#[test]
fn gateway_statements_use_indexes_or_are_reviewed() {
    let dir = tempfile::tempdir().unwrap();
    let db = database(dir.path());
    let checked = checked(&db);
    assert!(checked.len() > 150, "discovery found only {} statements", checked.len());
    guard::assert_reviewed(&checked, ALLOW);
    let _ = UNPREPARED;
}

/// Catalog reads and projection writes seek by primary key, and deleting any
/// journal operation (usage pruning) checks the catalog's foreign key with one
/// seek (`replica_usage_projects_op`, 0040) instead of scanning it.
#[test]
fn project_metadata_lookup_projection_and_pruning_seek() {
    let dir = tempfile::tempdir().unwrap();
    let db = database(dir.path());
    let plan = |sql: &str| -> Vec<String> {
        db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    for sql in [
        "SELECT o.payload_json FROM replica_usage_projects p JOIN replica_ops o ON o.author=p.origin AND o.seq=p.seq WHERE p.origin='a' AND p.project_id='p'",
        "SELECT p.seq,o.group_id,o.payload_json FROM replica_usage_projects p JOIN replica_ops o ON o.author=p.origin AND o.seq=p.seq WHERE p.origin='a' AND p.project_id='p'",
        "UPDATE replica_usage_projects SET seq=2 WHERE origin='a' AND project_id='p' AND seq<2",
    ] {
        let steps = plan(sql);
        assert!(steps.iter().all(|step| step.starts_with("SEARCH")), "{sql}: {steps:?}");
    }
    let prune = plan("DELETE FROM replica_ops WHERE domain='gateway.usage' AND author='a' AND group_id='fleet' AND seq<=5");
    assert!(prune.iter().any(|step| step.contains("replica_usage_projects_op")), "{prune:?}");
    assert!(!prune.iter().any(|step| step.starts_with("SCAN")), "{prune:?}");
}

/// Startup recovery finishes every interrupted request at one timestamp. A
/// retention chunk must still stop at its limit instead of sorting every
/// request that shares `finished_ms` (`requests_retention`, 0030).
#[test]
fn retention_chunks_stop_at_their_limit_among_equal_timestamps() {
    let dir = tempfile::tempdir().unwrap();
    let db = database(dir.path());
    let statements = guard::discover(&crates_dir(), &["noli-gateway/src/ledger"], &[]);
    let sql = statements
        .iter()
        .find(|s| s.file.ends_with("/retention.rs") && s.sql.starts_with("SELECT id FROM requests WHERE finished_ms<"))
        .expect("retention chunk statement")
        .sql
        .clone();
    let plan = guard::plan(&db, &sql).unwrap();
    assert!(guard::flagged(&plan).is_empty(), "{plan:?}");
    let insert = |from: i64, to: i64| {
        db.execute(
            "WITH RECURSIVE n(x) AS (VALUES(?1) UNION ALL SELECT x+1 FROM n WHERE x<?2)
             INSERT INTO requests(id,origin_machine,caller_kind,client_protocol,requested_model,status,created_ms,finished_ms)
             SELECT printf('r%06d',x),'local','agent','anthropic','m','interrupted',1,5 FROM n",
            rusqlite::params![from, to],
        )
        .unwrap();
    };
    let chunk = |db: &Connection| {
        let mut stmt = db.prepare(&sql).unwrap();
        let ids: Vec<String> = stmt.query_map(rusqlite::params![10, 100], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        (ids, stmt.get_status(rusqlite::StatementStatus::VmStep))
    };
    insert(0, 999);
    let (small_ids, small) = chunk(&db);
    insert(1_000, 49_999);
    let (large_ids, large) = chunk(&db);
    assert_eq!(small_ids, (0..100).map(|n| format!("r{n:06}")).collect::<Vec<_>>());
    assert_eq!(large_ids, small_ids);
    assert_eq!(large, small, "50,000 equal timestamps must not add VM steps to a 100-request chunk");
}

#[path = "support/usage_ledger.rs"]
mod usage_ledger;

/// Runs the guard on the 75,000-op ledger and checks that every plan equals
/// the empty schema's (Noli never runs `ANALYZE`). Measures usage-compaction
/// pruning with and without the indexes that serve its foreign-key checks. With `NOLI_QUERY_PLAN_DOC=1` it
/// rewrites the Gateway inventory in `docs/query-plans.md`. Run with
/// `cargo test --release -p noli-gateway --test query_plans -- --ignored --nocapture`.
#[test]
#[ignore = "production-sized measurement; run explicitly"]
fn production_sized_gateway_query_plans() {
    let empty_dir = tempfile::tempdir().unwrap();
    let empty = database(empty_dir.path());
    let dir = tempfile::tempdir().unwrap();
    let db = Connection::open(usage_ledger::build(dir.path())).unwrap();
    let ops: i64 = db.query_row("SELECT count(*) FROM replica_ops", [], |r| r.get(0)).unwrap();
    assert_eq!(ops, 75_000);
    let large = checked(&db);
    let small = checked(&empty);
    for (large, small) in large.iter().zip(&small) {
        assert_eq!(large.plan, small.plan, "{}: plan depends on data", large.statement.sql);
    }
    guard::assert_reviewed(&large, ALLOW);
    let with = prune_journal(true);
    let without = prune_journal(false);
    let measured = format!(
        "| Prune 5,000 compacted ops of a 75,000-op journal (`compaction::prune` deletes) | {} ms | {} ms |\n",
        without.as_millis(),
        with.as_millis()
    );
    print!("{measured}");
    if std::env::var_os("NOLI_QUERY_PLAN_DOC").is_some() {
        let doc = crates_dir().parent().unwrap().join("docs/query-plans.md");
        guard::replace_section(
            &doc,
            "gateway-fixed",
            &format!(
                "| Statement | Without foreign-key indexes | With |\n| --- | --- | --- |\n{measured}"
            ),
        );
        guard::replace_section(&doc, "gateway-inventory", &guard::inventory(&large, ALLOW));
    }
}

/// Time to prune 5,000 applied usage ops of one author from a journal of
/// 75,000 ops (two authors), as `compaction::prune` does, with or without
/// the `replica_applied_op` and `replica_policy_heads_op` indexes that serve its foreign-key checks.
fn prune_journal(indexed: bool) -> std::time::Duration {
    let dir = tempfile::tempdir().unwrap();
    let db = database(dir.path());
    db.execute_batch(
        "BEGIN;
         WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<37500)
         INSERT INTO replica_ops(author,seq,group_id,domain,key,payload_json,context_json,signature,received_ms)
           SELECT a.author,x,'fleet','gateway.usage',a.author||x,'{}','{}','',0 FROM n, (SELECT 'author0' AS author UNION ALL SELECT 'author1') a;
         INSERT INTO replica_applied(domain,author,seq) SELECT domain,author,seq FROM replica_ops;
         COMMIT;",
    )
    .unwrap();
    if !indexed {
        db.execute_batch("DROP INDEX replica_applied_op; DROP INDEX replica_policy_heads_op;").unwrap();
    }
    let start = std::time::Instant::now();
    db.execute_batch(
        "BEGIN;
         DELETE FROM replica_applied WHERE domain='gateway.usage' AND author='author0' AND seq<=5000;
         DELETE FROM replica_ops WHERE domain='gateway.usage' AND author='author0' AND group_id='fleet' AND seq<=5000;
         COMMIT;",
    )
    .unwrap();
    let elapsed = start.elapsed();
    let left: i64 = db.query_row("SELECT count(*) FROM replica_ops", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 70_000);
    elapsed
}
