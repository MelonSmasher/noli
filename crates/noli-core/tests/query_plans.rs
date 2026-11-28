#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Query-plan guard for Core and the forge resource cache (PERFORMANCE.md
//! section 5, `docs/query-plans.md`). See `support/query_plan_guard.rs`.

#[path = "support/query_plan_guard.rs"]
mod guard;

use std::path::{Path, PathBuf};

use guard::{Allow, Expansion, UNPREPARED};
use noli_core::{Core, forge_cache::ForgeResourceCache};
use rusqlite::{Connection, types::Value};

/// Placeholders filled at run time, with every value their callers pass.
const EXPANSIONS: &[Expansion] = &[
    // `journal::filter_sql`, and the page limit of `after`.
    Expansion {
        file: "noli-core/src/journal.rs",
        template: "SELECT",
        placeholder: "{clause}",
        values: &[
            "position > ?1",
            "kind IN ('project', 'project_removed', 'thread', 'clone_finished') AND position > ?1",
            "thread_id = ?2 AND kind IN ('thread', 'timeline', 'queued') AND position > ?1",
            "kind = 'settings' AND position > ?1",
        ],
    },
    Expansion { file: "noli-core/src/journal.rs", template: "SELECT position", placeholder: "{}", values: &["500"] },
    // `load_bindings` callers.
    Expansion {
        file: "noli-core/src/store.rs",
        template: "SELECT id, thread_id, native_session_id",
        placeholder: "{filter}",
        values: &[
            "thread_id = ?1 ORDER BY rowid",
            "thread_id = ?1 AND state = 'active'",
            "thread_id = ?1 ORDER BY rowid DESC LIMIT 1",
        ],
    },
    // `query_events` callers: one thread's log, and the rebuild's full replay.
    Expansion {
        file: "noli-core/src/store.rs",
        template: "SELECT seq, thread_id, event_version",
        placeholder: "{filter}",
        values: &["WHERE thread_id = ?1", ""],
    },
    // `task_dispatcher_observations` batches.
    Expansion {
        file: "noli-core/src/task_dispatcher.rs",
        template: "SELECT observation_json",
        placeholder: "{placeholders}",
        values: &["?2,?3"],
    },
];

/// Reviewed exceptions. Hot paths: RPC reads, stream-event projection,
/// timers, the dispatcher and the watchers. A statement that runs once at
/// startup, during a migration or rebuild, or on a rare user action may scan.
/// Hot exceptions are measured by `production_sized_core_query_plans`
/// (`docs/query-plans.md`).
const ALLOW: &[Allow] = &[
    // Startup, migration, rebuild and rare administrative paths.
    Allow {
        file: "noli-core/src/forge.rs",
        sql: "SELECT EXISTS(SELECT 1 FROM threads WHERE project_id",
        plan: &["SCAN threads"],
        why: "project removal: a cancelled clone or a project whose folder is gone",
    },
    Allow {
        file: "noli-core/src/forge.rs",
        sql: "SELECT id FROM threads WHERE project_id",
        plan: &["SCAN threads"],
        why: "project removal, only once a project's folder is found gone",
    },
    Allow {
        file: "noli-core/src/forge.rs",
        sql: "SELECT project_id FROM project_forge WHERE clone_state",
        plan: &["SCAN project_forge"],
        why: "startup recovery of interrupted clones; one row per project",
    },
    Allow {
        file: "noli-core/src/forge_cache.rs",
        sql: "SELECT count(*) FROM sqlite_schema",
        plan: &["SCAN sqlite_schema"],
        why: "cache open",
    },
    Allow {
        file: "noli-core/src/migrate.rs",
        sql: "SELECT count(*) FROM sqlite_schema",
        plan: &["SCAN sqlite_master"],
        why: "migration backup decision",
    },
    Allow {
        file: "noli-core/src/receipts.rs",
        sql: "UPDATE rpc_receipts SET finished = 1",
        plan: &["SCAN rpc_receipts"],
        why: "startup: receipts left running by a crash",
    },
    Allow {
        file: "noli-core/src/runtime_state.rs",
        sql: "SELECT id, resume_handle FROM bindings",
        plan: &["SCAN bindings"],
        why: "runtime-state relocation, a rare user action that rewrites every handle",
    },
    Allow {
        file: "noli-core/src/runtime_state.rs",
        sql: "SELECT b.id, b.thread_id, b.native_session_id, b.resume_handle FROM bindings b JOIN threads t",
        plan: &["SCAN b USING INDEX sqlite_autoindex_bindings_1"],
        why: "native profile import preview and apply, an administrative action",
    },
    Allow {
        file: "noli-core/src/store.rs",
        sql: "SELECT id FROM operations WHERE state IN ('pending', 'dispatch_started') ORDER BY",
        plan: &["USE TEMP B-TREE FOR ORDER BY"],
        why: "startup recovery; sorts open operations only (operations_open)",
    },
    Allow {
        file: "noli-core/src/store.rs",
        sql: "SELECT DISTINCT thread_id FROM accepted_effects",
        plan: &["SCAN accepted_effects USING INDEX accepted_effects_pending"],
        why: "startup recovery of the pending effect set",
    },
    Allow {
        file: "noli-core/src/store.rs",
        sql: "SELECT q.thread_id FROM message_queues q",
        plan: &["SCAN q USING INDEX sqlite_autoindex_message_queues_1"],
        why: "startup recovery; one row per thread with a queue",
    },
    Allow {
        file: "noli-core/src/store.rs",
        sql: "SELECT thread_id, request_id FROM thread_finish",
        plan: &["SCAN thread_finish USING INDEX sqlite_autoindex_thread_finish_1"],
        why: "startup recovery of pending finish requests",
    },
    Allow {
        file: "noli-core/src/store.rs",
        sql: "SELECT thread_id,request_id FROM thread_open WHERE state='pending'",
        plan: &["SCAN thread_open USING INDEX thread_open_one_pending"],
        why: "startup recovery of the pending open set",
    },
    Allow {
        file: "noli-core/src/store.rs",
        sql: "SELECT thread_id, id FROM turns WHERE state = 'sent'",
        plan: &["SCAN turns", "USE TEMP B-TREE FOR ORDER BY"],
        why: "startup recovery, once per process",
    },
    Allow {
        file: "noli-core/src/store.rs",
        sql: "SELECT DISTINCT thread_id, binding_id FROM input_requests",
        plan: &[
            "SCAN input_requests USING INDEX input_requests_live_thread",
            "USE TEMP B-TREE FOR DISTINCT",
        ],
        why: "startup recovery of live input requests",
    },
    Allow {
        file: "noli-core/src/store.rs",
        sql: "DELETE FROM queued_message_identities",
        plan: &["SCAN queued_message_identities"],
        why: "projection rebuild",
    },
    Allow {
        file: "noli-core/src/store.rs",
        sql: "DELETE FROM message_queues",
        plan: &["SCAN message_queues"],
        why: "projection rebuild",
    },
    Allow {
        file: "noli-core/src/store.rs",
        sql: "DELETE FROM thread_presentation",
        plan: &["SCAN thread_presentation"],
        why: "projection rebuild",
    },
    Allow {
        file: "noli-core/src/store.rs",
        sql: "DELETE FROM projects",
        plan: &["SCAN projects"],
        why: "projection rebuild",
    },
    Allow {
        file: "noli-core/src/store.rs",
        sql: "DELETE FROM threads",
        plan: &["SCAN threads"],
        why: "projection rebuild",
    },
    Allow {
        file: "noli-core/src/store.rs",
        sql: "SELECT seq, thread_id, event_version, payload, decided_or_observed, binding_id, process_generation, command_id, created_ms FROM events ORDER BY seq",
        plan: &["SCAN events"],
        why: "projection rebuild replays the whole log",
    },
    Allow {
        file: "noli-core/src/task_admission.rs",
        sql: "UPDATE task_admissions SET state='recovery_required'",
        plan: &["SCAN task_admissions"],
        why: "startup recovery",
    },
    Allow {
        file: "noli-core/src/task_dispatcher.rs",
        sql: "UPDATE task_dispatcher_projects SET epoch=epoch+1",
        plan: &["SCAN task_dispatcher_projects"],
        why: "startup recovery; one row per project",
    },
    Allow {
        file: "noli-core/src/task_dispatcher.rs",
        sql: "UPDATE task_dispatcher_items SET state=CASE",
        plan: &["SCAN task_dispatcher_items"],
        why: "startup recovery",
    },
    Allow {
        file: "noli-core/src/task_schedules.rs",
        sql: "UPDATE task_schedule_runs SET state='unknown'",
        plan: &["SCAN task_schedules"],
        why: "startup recovery; scans the user's schedules, not their runs",
    },
    Allow {
        file: "noli-core/src/task_watchers.rs",
        sql: "UPDATE task_watch_events SET wake_state='attention'",
        plan: &["SCAN task_watch_events", "SCAN task_watch_wakes"],
        why: "startup recovery of claimed wakes",
    },
    Allow {
        file: "noli-core/src/task_watchers.rs",
        sql: "UPDATE task_watch_wakes SET state='unknown'",
        plan: &["SCAN task_watch_wakes"],
        why: "startup recovery of claimed wakes",
    },
    Allow {
        file: "noli-core/src/task_watchers.rs",
        sql: "SELECT record_json FROM task_watches WHERE state='validating'",
        plan: &["SCAN task_watches USING INDEX task_watches_validating"],
        why: "startup recovery; the partial index holds only validating watches",
    },
    Allow {
        file: "noli-core/src/task_watchers.rs",
        sql: "SELECT DISTINCT thread_id FROM task_watches WHERE json_extract(record_json,'$.agent_until') IS NOT NULL",
        plan: &["SCAN task_watches USING INDEX task_watches_agent_thread"],
        why: "startup seeding of the Waiting mirror, once per process; the partial index holds only agent watches, bounded per thread by AGENT_WATCH_RETENTION_MS",
    },
    // Column prefixes completed by `format!` (their compositions are checked).
    Allow { file: "noli-core/src/task_admission.rs", sql: "SELECT attempt_id,role,state,revision,created_ms,updated_ms FROM task_admissions", plan: &["SCAN task_admissions"], why: "column prefix of `{SELECT} WHERE ...`" },
    // Small configuration tables: projects, forge origins and accounts, schedules.
    Allow { file: "noli-core/src/forge_accounts.rs", sql: "SELECT metadata FROM forge_accounts ORDER BY", plan: &["SCAN forge_accounts USING INDEX forge_accounts_origin", "USE TEMP B-TREE FOR LAST TERM OF ORDER BY"], why: "configured forge accounts (a handful)" },
    Allow { file: "noli-core/src/forge_identity.rs", sql: "SELECT configuration FROM forge_origins ORDER BY", plan: &["SCAN forge_origins USING INDEX sqlite_autoindex_forge_origins_1"], why: "configured forge origins (a handful)" },
    Allow { file: "noli-core/src/forge_identity.rs", sql: "SELECT DISTINCT p.id, p.name FROM project_forge_bindings", plan: &["USE TEMP B-TREE FOR DISTINCT", "USE TEMP B-TREE FOR ORDER BY"], why: "projects bound to one repository" },
    Allow { file: "noli-core/src/store.rs", sql: "SELECT id FROM projects ORDER BY", plan: &["SCAN projects", "USE TEMP B-TREE FOR ORDER BY"], why: "configured projects (tens)" },
    Allow { file: "noli-core/src/task_dispatcher.rs", sql: "SELECT p.id,json_extract(f.repository,'$.forge')", plan: &["SCAN p USING INDEX sqlite_autoindex_projects_1", "USE TEMP B-TREE FOR ORDER BY"], why: "configured projects (tens)" },
    Allow { file: "noli-core/src/task_schedules.rs", sql: "SELECT id FROM task_schedules WHERE machine_id=?1 AND deleted=0", plan: &["SCAN task_schedules", "USE TEMP B-TREE FOR ORDER BY"], why: "the user's schedules (tens)" },
    Allow { file: "noli-core/src/task_schedules.rs", sql: "SELECT id FROM task_schedules WHERE machine_id=?1 AND paused=0", plan: &["USE TEMP B-TREE FOR LAST TERM OF ORDER BY"], why: "due schedules seek task_schedules_due; the sort only orders ties of next_ms" },
    Allow { file: "noli-core/src/task_schedules.rs", sql: "SELECT id,schedule_id,schedule_revision,manual,scheduled_ms,recorded_ms,started_ms,ended_ms,state,thread_id,command_id,turn_id,detail,observed_cost_usd,native_binding_id,native_goal_id FROM task_schedule_runs WHERE schedule_id IN(SELECT id FROM task_schedules WHERE machine_id", plan: &["SCAN task_schedules", "USE TEMP B-TREE FOR ORDER BY"], why: "scans the user's schedules; sorts their active runs (task_schedule_runs_state)" },
    Allow { file: "noli-core/src/journal.rs", sql: "SELECT seq FROM sqlite_sequence", plan: &["SCAN sqlite_sequence"], why: "one row per AUTOINCREMENT table" },
    Allow { file: "noli-core/src/forge_cache.rs", sql: "SELECT count(*) FROM actors", plan: &["SCAN actors USING COVERING INDEX sqlite_autoindex_actors_1"], why: "at most MAX_ACTORS (1,024) rows" },
    Allow { file: "noli-core/src/forge_cache.rs", sql: "SELECT cache_key,bytes FROM resources ORDER BY checked_ms,cache_key LIMIT 1", plan: &["SCAN resources USING INDEX resources_age"], why: "the first entry of the age index" },
    // Scans of a partial index: the cost is the indexed set, which is the result.
    Allow {
        file: "noli-core/src/context_grants.rs",
        sql: "SELECT count(*) FROM context_references WHERE activated=0",
        plan: &["SCAN context_references USING COVERING INDEX context_references_pending"],
        why: "the pending set, capped at PENDING_CAP (perf_tests)",
    },
    Allow {
        file: "noli-core/src/store.rs",
        sql: "SELECT id FROM threads WHERE state <> 'archived'",
        plan: &["SCAN threads USING INDEX threads_live_activity"],
        why: "reads exactly the live threads, in order; measured",
    },
    Allow {
        file: "noli-core/src/task_saga.rs",
        sql: "SELECT record_json FROM task_attempts WHERE phase NOT IN",
        plan: &["SCAN task_attempts USING INDEX task_attempt_unsettled"],
        why: "the unsettled attempts only",
    },
    Allow {
        file: "noli-core/src/task_coordination.rs",
        sql: "SELECT d.attempt_id FROM task_admission_delegations d",
        plan: &["SCAN a USING INDEX task_admissions_writer"],
        why: "live writer admissions only (unique partial index)",
    },
    Allow {
        file: "noli-core/src/forge_approvals.rs",
        sql: "SELECT m.operation_id FROM forge_mutations m JOIN forge_approvals a USING(operation_id) WHERE a.state='pending'",
        plan: &[
            "SCAN a USING INDEX forge_approvals_pending",
            "USE TEMP B-TREE FOR ORDER BY",
        ],
        why: "pending approvals only, sorted; measured",
    },
    Allow {
        file: "noli-core/src/store.rs",
        sql: "SELECT o.created_thread_id,json_extract(o.pending_json,'$.problem')",
        plan: &["SCAN o USING INDEX thread_open_created"],
        why: "children created by thread_open, each checked with one turns seek; measured",
    },
    // Sorts bounded by one key: a thread, task, attempt, project or repository.
    Allow {
        file: "noli-core/src/forge.rs",
        sql: "SELECT l.thread_id, l.forge, l.host",
        plan: &["USE TEMP B-TREE FOR LAST 2 TERMS OF ORDER BY"],
        why: "orders each requested thread's few links",
    },
    Allow {
        file: "noli-core/src/forge_decomposition.rs",
        sql: "SELECT ordinal,item_id,step,operation_id FROM forge_decomposition_steps",
        plan: &["USE TEMP B-TREE FOR LAST TERM OF ORDER BY"],
        why: "one parent's steps",
    },
    Allow {
        file: "noli-core/src/journal.rs",
        sql: "SELECT position, kind, thread_id, project_id, item_id, queue_json FROM journal WHERE kind IN ('project'",
        plan: &["USE TEMP B-TREE FOR ORDER BY"],
        why: "merges four journal_kind ranges after the client's cursor: proportional to new entries",
    },
    Allow {
        file: "noli-core/src/task_admission.rs",
        sql: "SELECT record_json FROM task_attempts WHERE task_key=?1 AND attempt_id<?2",
        plan: &["USE TEMP B-TREE FOR ORDER BY"],
        why: "one task's attempts; measured",
    },
    Allow {
        file: "noli-core/src/task_admission.rs",
        sql: "SELECT record_json,peer_machine_id,peer_recorded FROM task_handoffs",
        plan: &["USE TEMP B-TREE FOR ORDER BY"],
        why: "one attempt's handoffs",
    },
    Allow {
        file: "noli-core/src/task_coordination.rs",
        sql: "SELECT selection_json FROM task_coordination_bindings WHERE repository_key",
        plan: &[
            "USE TEMP B-TREE FOR ORDER BY",
            "USE TEMP B-TREE FOR ORDER BY",
        ],
        why: "UNION of one repository's bound and known domains (indexed)",
    },
    Allow {
        file: "noli-core/src/task_coordination.rs",
        sql: "SELECT record_json FROM task_coordination_domains WHERE repository_key",
        plan: &["USE TEMP B-TREE FOR LAST TERM OF ORDER BY"],
        why: "one repository's domains; the sort orders ties only",
    },
    Allow {
        file: "noli-core/src/task_coordination.rs",
        sql: "SELECT record_json,observed_ms FROM task_coordination_observations WHERE repository_key",
        plan: &["USE TEMP B-TREE FOR LAST TERM OF ORDER BY"],
        why: "one repository's observations; the sort orders ties only",
    },
    Allow {
        file: "noli-core/src/task_dispatcher.rs",
        sql: "SELECT DISTINCT workspace_path,0 FROM threads WHERE project_id",
        plan: &[
            "USE TEMP B-TREE FOR DISTINCT",
            "USE TEMP B-TREE FOR LAST TERM OF ORDER BY",
            "USE TEMP B-TREE FOR ORDER BY",
        ],
        why: "one project's worktree paths (perf_tests dispatcher_workspace_occupancy_reads_only_its_project)",
    },
    Allow {
        file: "noli-core/src/task_dispatcher.rs",
        sql: "SELECT attempt_id FROM task_dispatcher_reservations WHERE project_id",
        plan: &["USE TEMP B-TREE FOR ORDER BY"],
        why: "one project's active reservations",
    },
    Allow {
        file: "noli-core/src/task_watchers.rs",
        sql: "SELECT sequence,event_json FROM task_watch_events WHERE thread_id",
        plan: &["USE TEMP B-TREE FOR ORDER BY"],
        why: "one thread's pending watch events; measured",
    },
    Allow {
        file: "noli-core/src/task_watchers.rs",
        sql: "SELECT record_json,(SELECT count(*) FROM task_watch_events",
        plan: &["USE TEMP B-TREE FOR ORDER BY"],
        why: "one thread's watches; measured",
    },
    // Whole-table reads that are the point of the statement.
    Allow { file: "noli-core/src/forge.rs", sql: "SELECT DISTINCT profile FROM threads", plan: &["SCAN threads", "USE TEMP B-TREE FOR DISTINCT"], why: "model-catalog refresh every 10 minutes and managed setup; measured" },
    Allow { file: "noli-core/src/store.rs", sql: "SELECT t.id, coalesce(f.archived_ms, 0) AS archived", plan: &["SCAN t", "USE TEMP B-TREE FOR ORDER BY"], why: "archive page, a user-opened view; the order key spans a left join; measured" },
    Allow { file: "noli-core/src/store.rs", sql: "SELECT t.id, t.project_id, t.workspace_kind", plan: &["SCAN t USING INDEX sqlite_autoindex_threads_1"], why: "worktree cleanup visits every thread by design, each with index seeks (perf_tests); measured" },
];

fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// Core's and the cache's databases at the current schema.
fn databases(dir: &Path) -> (Connection, Connection) {
    drop(Core::open(&dir.join("core.db")).unwrap());
    drop(ForgeResourceCache::open(dir).unwrap());
    (
        Connection::open(dir.join("core.db")).unwrap(),
        Connection::open(dir.join(noli_core::forge_cache::CACHE_FILE_NAME)).unwrap(),
    )
}

fn checked(core: &Connection, cache: &Connection) -> Vec<guard::Checked> {
    let statements = guard::discover(&crates_dir(), &["noli-core/src"], EXPANSIONS);
    guard::check(&statements, |s| if s.file.ends_with("/forge_cache.rs") { cache } else { core }, ALLOW)
}

#[test]
fn core_statements_use_indexes_or_are_reviewed() {
    let dir = tempfile::tempdir().unwrap();
    let (core, cache) = databases(dir.path());
    let checked = checked(&core, &cache);
    assert!(checked.len() > 300, "discovery found only {} statements", checked.len());
    guard::assert_reviewed(&checked, ALLOW);
    let _ = UNPREPARED;
}

/// The guard reconstructs composed statements or fails closed; it never
/// plans a fragment.
#[test]
fn guard_reconstructs_direct_concat_or_fails_closed() {
    let complete = r#"fn f(c: &Connection) { c.execute(concat!("SELECT a FROM t ", "WHERE b = ?1"), [1]); }"#;
    let (statements, errors) = guard::discover_text("x.rs", complete, &[]);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(statements.iter().map(|s| s.sql.as_str()).collect::<Vec<_>>(), ["SELECT a FROM t WHERE b = ?1"]);
    let opaque = r#"fn f(c: &Connection) { c.execute(concat!("SELECT a FROM t WHERE ", env!("FILTER")), []); }"#;
    let (statements, errors) = guard::discover_text("x.rs", opaque, &[]);
    assert!(statements.is_empty(), "{statements:?}");
    assert!(errors.len() == 1 && errors[0].contains("non-literal"), "{errors:?}");
    // A reconstructed statement is planned whole: its scan is caught.
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE t(a, b)").unwrap();
    let scan = r#"fn f() { concat!("SELECT a FROM t ", "WHERE b = ?1 ORDER BY a") }"#;
    let checked = guard::check(&guard::discover_text("x.rs", scan, &[]).0, |_| &db, &[]);
    assert_eq!(checked[0].flagged, ["SCAN t", "USE TEMP B-TREE FOR ORDER BY"]);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| guard::assert_reviewed(&checked, &[]))).is_err());
}

/// `concat!` is found however its invocation is spelled, and its literals
/// are joined before classification.
#[test]
fn guard_tokenizes_concat_invocations_and_joins_before_classifying() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE t(a, b)").unwrap();
    for text in [
        r#"fn f() { concat! ("SELECT a FROM t ", "WHERE b = ?1 ORDER BY a") }"#,
        r#"fn f() { concat!["SELECT a FROM t ", "WHERE b = ?1 ORDER BY a"] }"#,
        r#"fn f() { concat!{"SELECT a FROM t ", "WHERE b = ?1 ORDER BY a"} }"#,
        r#"fn f() { concat /* spaced */ ! ("SEL", "ECT a FROM t ", "WHERE b = ?1 ORDER BY a") }"#,
        r#"fn f() { concat!("SEL", "ECT a FROM t ", "WHERE b = ?1 ORDER BY a") }"#,
    ] {
        let (statements, errors) = guard::discover_text("x.rs", text, &[]);
        assert!(errors.is_empty(), "{text}: {errors:?}");
        assert_eq!(statements.iter().map(|s| s.sql.as_str()).collect::<Vec<_>>(), ["SELECT a FROM t WHERE b = ?1 ORDER BY a"], "{text}");
        let checked = guard::check(&statements, |_| &db, &[]);
        assert_eq!(checked[0].flagged, ["SCAN t", "USE TEMP B-TREE FOR ORDER BY"], "{text}");
    }
    // Unsupported compositions fail rather than vanish.
    for text in [
        r#"fn f() { concat! ["SEL", env!("REST")] }"#,
        r#"fn f() { concat!("SELECT a FROM t WHERE ", stringify!(b = 1)) }"#,
        r#"fn f() { concat!{"UPD", "ATE"} }"#,
        r#"fn f() { concat!("not ", "SQL ", "FROM t") }"#,
    ] {
        let (statements, errors) = guard::discover_text("x.rs", text, &[]);
        assert!(statements.is_empty() && errors.len() == 1, "{text}: {statements:?} {errors:?}");
    }
    // Unrelated compositions pass untouched.
    let (statements, errors) = guard::discover_text("x.rs", r#"const UA: &str = concat!("Noli/", env!("CARGO_PKG_VERSION"));"#, &[]);
    assert!(statements.is_empty() && errors.is_empty(), "{statements:?} {errors:?}");
}

#[test]
fn guard_expands_a_leading_placeholder_or_fails_closed() {
    for text in [
        r#"fn f(sql: &str) { format!("{sql} WHERE b = ?1") }"#,
        r#"fn f(cols: &str) { format!("{} FROM t WHERE b = ?1", cols) }"#,
        r#"fn f(cols: &str) { format!("{cols} FROM t") }"#,
    ] {
        let (statements, errors) = guard::discover_text("x.rs", text, &[]);
        assert!(statements.is_empty() && errors.len() == 1, "{text}: {statements:?} {errors:?}");
    }
    let registered = [Expansion { file: "x.rs", template: "{sql} WHERE", placeholder: "{sql}", values: &["SELECT a FROM t", "SELECT b FROM t"] }];
    let (statements, errors) = guard::discover_text("x.rs", r#"fn f(sql: &str) { format!("{sql} WHERE b = ?1") }"#, &registered);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(statements.iter().map(|s| s.sql.as_str()).collect::<Vec<_>>(), ["SELECT a FROM t WHERE b = ?1", "SELECT b FROM t WHERE b = ?1"]);
    let not_sql = [Expansion { file: "x.rs", template: "{sql} WHERE", placeholder: "{sql}", values: &["hello"] }];
    let (_, errors) = guard::discover_text("x.rs", r#"fn f(sql: &str) { format!("{sql} WHERE b = ?1") }"#, &not_sql);
    assert!(errors.len() == 1 && errors[0].contains("does not expand"), "{errors:?}");
    // A same-file SQL const still composes without registration.
    let (statements, errors) = guard::discover_text("x.rs", r#"const SELECT: &str = "SELECT a FROM t"; fn f() { format!("{SELECT} WHERE b = ?1") }"#, &[]);
    assert!(errors.is_empty(), "{errors:?}");
    assert!(statements.iter().any(|s| s.sql == "SELECT a FROM t WHERE b = ?1"), "{statements:?}");
}

const THREADS: i64 = 2_000;

/// A large synthetic journal: 2,000 threads (1,500 archived), 300,000 events
/// and journal entries, 200,000 timeline items, 40,000 turns and operations,
/// 10,000 forge mutations with approvals, 5,000 task attempts and 50,000
/// watch events. Foreign keys are off: only row counts and shapes matter.
fn populate(conn: &Connection) {
    conn.execute_batch(&format!(
        "PRAGMA foreign_keys=OFF; BEGIN;
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<{THREADS}-1)
         INSERT INTO threads(id,project_id,title,state,workspace_kind,workspace_path,approval,created_ms,last_activity_ms,unread,needs_attention,profile)
           SELECT 't'||i,'p'||(i%20),'Thread '||i,CASE WHEN i%4=0 THEN 'active' ELSE 'archived' END,
                  CASE WHEN i%2=0 THEN 'worktree' ELSE 'checkout' END,'/w/'||i,'agent_default',i,1000000+i,0,0,
                  CASE WHEN i%3=0 THEN 'work' ELSE NULL END FROM n;
         INSERT INTO thread_forge(thread_id,archived_ms) SELECT id,last_activity_ms FROM threads WHERE state='archived';
         INSERT INTO bindings(id,thread_id,native_session_id,resume_handle,state,created_ms)
           SELECT 'b'||id||k.v,id,'s'||id||k.v,'{{}}',CASE k.v WHEN 1 THEN 'active' ELSE 'superseded' END,k.v
           FROM threads, (SELECT 0 AS v UNION ALL SELECT 1) k;
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<299999)
         INSERT INTO events(thread_id,kind,event_version,payload,decided_or_observed,binding_id,created_ms)
           SELECT 't'||(i%{THREADS}),CASE i%5 WHEN 0 THEN 'turn.submitted' WHEN 1 THEN 'tool.completed' WHEN 2 THEN 'history.appended' WHEN 3 THEN 'agent.output' ELSE 'turn.ended' END,
                  1,json_object('text',hex(randomblob(64))),'observed','bt'||(i%{THREADS})||'1',i FROM n;
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<299999)
         INSERT INTO journal(kind,thread_id,item_id,created_ms) SELECT 'timeline','t'||(i%{THREADS}),'i'||i,i FROM n;
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<199999)
         INSERT INTO timeline(thread_id,item_id,ord,created_ms,binding_id,on_path,body)
           SELECT 't'||(i%{THREADS}),'item:'||i,i,i,'bt'||(i%{THREADS})||'1',1,json_object('text',hex(randomblob(64))) FROM n;
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<39999)
         INSERT INTO turns(id,thread_id,binding_id,text,delivery,state,reached_agent,created_ms)
           SELECT 'u'||i,'t'||(i%{THREADS}),'bt'||(i%{THREADS})||'1','hello',CASE WHEN i%3=0 THEN 'steer' ELSE 'prompt' END,'completed',1,i FROM n;
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<39999)
         INSERT INTO operations(id,thread_id,binding_id,kind,payload,idempotent,state,created_ms,updated_ms)
           SELECT 'o'||i,'t'||(i%{THREADS}),'bt'||(i%{THREADS})||'1','send','{{}}',0,'succeeded',i,i FROM n;
         INSERT INTO change_links(thread_id,forge,host,repo_key,repository,number,link,linked_ms)
           SELECT id,'github','github.com','o/r','o/r',k.v+created_ms*2,'branch',k.v FROM threads, (SELECT 0 AS v UNION ALL SELECT 1) k;
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<9999)
         INSERT INTO forge_mutations(operation_id,command_id,thread_id,target_key,identity_json,state,created_ms,updated_ms,evidence_json)
           SELECT 'm'||i,'c'||i,'t'||(i%{THREADS}),'k','{{}}','acknowledged',i,i,'{{}}' FROM n;
         INSERT INTO forge_approvals(operation_id,binding_json,state,receipt_json,consumed_ms,created_ms)
           SELECT operation_id,json_object('expires_ms',9e15,'owner',json_object('subject','s'||(created_ms%100))),
                  CASE WHEN created_ms%100=0 THEN 'pending' ELSE 'consumed' END,'{{}}',
                  CASE WHEN created_ms%100=0 THEN NULL ELSE 1 END,created_ms FROM forge_mutations;
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<4999)
         INSERT INTO task_attempts(attempt_id,task_key,role,start_slot,project_id,thread_id,phase,revision,record_json,created_ms,updated_ms)
           SELECT 'a'||i,'task'||(i%500),'writer',0,'p'||(i%20),'t'||i,CASE WHEN i%50=0 THEN 'active' ELSE 'compensated' END,1,
                  json_object('workspace_path','/w/'||i),i,i FROM n;
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<999)
         INSERT INTO task_watches(watch_id,attempt_id,thread_id,owner_key,target_key,record_json,revision,state,due_ms)
           SELECT 'w'||i,'a'||i,'t'||(i%{THREADS}),'o'||i,'k'||i,json_object('project_id','p'||(i%20)),1,
                  CASE WHEN i%2=0 THEN 'active' ELSE 'terminal' END,i*1000 FROM n;
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<49999)
         INSERT INTO task_watch_events(watch_id,revision,event_key,event_json,thread_id,observed_ms,wake_state)
           SELECT 'w'||(i%1000),1,'e'||i,'{{}}','t'||(i%1000%{THREADS}),i,CASE WHEN i%50=0 THEN 'pending' ELSE 'claimed' END FROM n;
         INSERT INTO thread_open(thread_id,request_id,pending_json,state,created_thread_id)
           SELECT 't'||((rowid+1)%{THREADS}),'r'||rowid,'{{\"problem\":\"p\"}}','created',id FROM threads;
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<1999)
         INSERT INTO timeline(thread_id,item_id,ord,created_ms,binding_id,on_path,body)
           SELECT 't'||(i%{THREADS}),'attachment:'||i,1000000+i,i,'bt'||(i%{THREADS})||'1',1,'{{}}' FROM n;
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<9999)
         INSERT INTO forge_proxy_grants(grant_id,peer,account_id,expires_ms,grant_json)
           SELECT printf('g%05d',i),'peer','account',i,'{{}}' FROM n;
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<4999)
         INSERT INTO task_coordination_bindings(attempt_id,repository_key,selection_json,record_json)
           SELECT 'a'||i,'repo'||(i%100),'{{}}','{{}}' FROM n;
         COMMIT; PRAGMA foreign_keys=ON;"
    ))
    .unwrap();
}

/// Runs the guard on the production-sized database, checks that every plan
/// equals the empty schema's (Noli never runs `ANALYZE`), and reports the
/// measured cost of the reviewed hot exceptions. With
/// `NOLI_QUERY_PLAN_DOC=1` it rewrites the Core inventory in
/// `docs/query-plans.md`. Run with
/// `cargo test --release -p noli-core --test query_plans -- --ignored --nocapture`.
#[test]
#[ignore = "production-sized measurement; run explicitly"]
fn production_sized_core_query_plans() {
    let empty_dir = tempfile::tempdir().unwrap();
    let (empty, empty_cache) = databases(empty_dir.path());
    let dir = tempfile::tempdir().unwrap();
    let (core, cache) = databases(dir.path());
    populate(&core);
    let rows: i64 = core.query_row("SELECT (SELECT count(*) FROM events)+(SELECT count(*) FROM timeline)+(SELECT count(*) FROM journal)", [], |r| r.get(0)).unwrap();
    assert!(rows >= 800_000, "{rows}");
    let large = checked(&core, &cache);
    let small = checked(&empty, &empty_cache);
    for (large, small) in large.iter().zip(&small) {
        assert_eq!(large.plan, small.plan, "{}: plan depends on data", large.statement.sql);
    }
    guard::assert_reviewed(&large, ALLOW);
    let find = |file: &str, prefix: &str| -> String {
        let mut found: Vec<&str> = large
            .iter()
            .filter(|c| c.statement.file == file && c.statement.sql.starts_with(prefix))
            .map(|c| c.statement.sql.as_str())
            .collect();
        found.sort_unstable();
        found.dedup();
        assert_eq!(found.len(), 1, "`{prefix}` must name exactly one statement in {file}: {found:?}");
        found[0].to_owned()
    };
    let mut measured = String::new();
    for (label, file, prefix, params) in measured_exceptions() {
        let (micros, steps, rows) = measure(&core, &find(file, prefix), &params);
        let line = format!("| {label} | {rows} | {micros} | {steps} |\n");
        print!("{line}");
        measured.push_str(&line);
    }
    // Fixed statements: optimized current SQL, then without the indexes
    // dropped, the previous SQL where it changed).
    let after: Vec<_> = fixes()
        .into_iter()
        .map(|(label, file, prefix, before_sql, params)| {
            let sql = find(file, prefix);
            let plan = guard::plan(&core, &sql).unwrap();
            let before: String = before_sql.map(str::to_owned).unwrap_or_else(|| sql.clone());
            let after = measure(&core, &sql, &params);
            (label, before, params, plan, after)
        })
        .collect();
    core.execute_batch(DROP_OPTIMIZED_INDEXES).unwrap();
    let mut fixed = String::new();
    for (label, before_sql, params, after_plan, (after_us, after_steps, after_rows)) in after {
        let before_plan = guard::plan(&core, &before_sql).unwrap();
        let (before_us, before_steps, before_rows) = measure(&core, &before_sql, &params);
        assert_eq!(before_rows, after_rows, "{label}: the fix changed the result");
        let line = format!(
            "| {label} | {} | {} | {before_us} / {before_steps} | {after_us} / {after_steps} |\n",
            before_plan.join("<br>"),
            after_plan.join("<br>")
        );
        print!("{line}");
        fixed.push_str(&line);
    }
    if std::env::var_os("NOLI_QUERY_PLAN_DOC").is_some() {
        let doc = crates_dir().parent().unwrap().join("docs/query-plans.md");
        guard::replace_section(&doc, "core-fixed", &format!("| Statement | Plan before | Plan after | Before µs / VM steps | After µs / VM steps |\n| --- | --- | --- | --- | --- |\n{fixed}"));
        guard::replace_section(&doc, "core-measured", &format!("| Statement | Rows | Median µs | VM steps |\n| --- | --- | --- | --- |\n{measured}"));
        guard::replace_section(&doc, "core-inventory", &guard::inventory(&large, ALLOW));
    }
}

/// Removes the optimized indexes, restoring the broad due-watch index.
const DROP_OPTIMIZED_INDEXES: &str = "DROP INDEX operations_thread_state; DROP INDEX threads_live_activity;
    DROP INDEX change_links_thread_order; DROP INDEX forge_mutations_created; DROP INDEX forge_approvals_pending; DROP INDEX forge_approvals_subject;
    DROP INDEX task_watches_due; DROP INDEX task_watches_validating; CREATE INDEX task_watches_due ON task_watches(state,due_ms);
    DROP INDEX turns_thread_created; DROP INDEX timeline_attachments; DROP INDEX task_coordination_bindings_repository;
    DROP INDEX task_snapshot_changes_event;";

type Params = Vec<Value>;

fn text(value: &str) -> Value {
    Value::Text(value.to_owned())
}

/// Reviewed hot exceptions: label, file, statement prefix, parameters.
fn measured_exceptions() -> Vec<(&'static str, &'static str, &'static str, Params)> {
    vec![
        ("Live thread list (`list_threads`)", "noli-core/src/store.rs", "SELECT id FROM threads WHERE state <> 'archived'", vec![]),
        ("Archive page (`list_archived_threads`)", "noli-core/src/store.rs", "SELECT t.id, coalesce(f.archived_ms, 0) AS archived", vec![Value::Null, Value::Null, Value::Integer(50)]),
        ("Referenced profiles (model catalog, every 10 min)", "noli-core/src/forge.rs", "SELECT DISTINCT profile FROM threads", vec![]),
        ("Worktree cleanup candidates", "noli-core/src/store.rs", "SELECT t.id, t.project_id, t.workspace_kind", vec![]),
        ("Unstarted thread_open children (each turn end)", "noli-core/src/store.rs", "SELECT o.created_thread_id", vec![]),
        ("Pending approval snapshot (server snapshot)", "noli-core/src/forge_approvals.rs", "SELECT m.operation_id FROM forge_mutations m JOIN forge_approvals a USING(operation_id) WHERE a.state='pending'", vec![Value::Integer(0)]),
        ("Claim a thread's pending watch events", "noli-core/src/task_watchers.rs", "SELECT sequence,event_json FROM task_watch_events WHERE thread_id", vec![text("t0")]),
        ("A thread's watch summaries", "noli-core/src/task_watchers.rs", "SELECT record_json,(SELECT count(*) FROM task_watch_events", vec![text("t0")]),
        ("A task's attempt history page", "noli-core/src/task_admission.rs", "SELECT record_json FROM task_attempts WHERE task_key=?1", vec![text("task0"), text("zzzz")]),
    ]
}

/// Statements fixed by #287: label, file, current statement prefix, the
/// previous SQL if it changed, parameters.
fn fixes() -> Vec<(&'static str, &'static str, &'static str, Option<&'static str>, Params)> {
    let thread = || vec![text("t4")];
    vec![
        ("Busy check before automatic settlement (`is_busy`)", "noli-core/src/forge.rs", "SELECT 1 WHERE EXISTS (SELECT 1 FROM turns", None, thread()),
        ("Dispatcher native state", "noli-core/src/task_dispatcher.rs", "SELECT EXISTS(SELECT 1 FROM input_requests WHERE thread_id=?1 AND state='live'),EXISTS", None, thread()),
        ("Worktree cleanup candidates", "noli-core/src/store.rs", "SELECT t.id, t.project_id, t.workspace_kind", None, vec![]),
        ("Live thread list (`list_threads`)", "noli-core/src/store.rs", "SELECT id FROM threads WHERE state <> 'archived'", None, vec![]),
        ("Current binding (summaries, child history)", "noli-core/src/store.rs", "SELECT coalesce((SELECT id FROM bindings",
            Some("SELECT id FROM bindings WHERE thread_id = ?1 ORDER BY state = 'active' DESC, rowid DESC LIMIT 1"), thread()),
        ("A thread's linked changes (`load_changes`)", "noli-core/src/forge.rs", "SELECT l.forge, l.host, l.repository, l.number, l.link, s.snapshot, l.url", None, thread()),
        ("Approval input page, every subject (`forge_approval_inputs`)", "noli-core/src/forge_approvals.rs", "SELECT m.operation_id,m.created_ms",
            Some("SELECT m.operation_id,m.created_ms FROM forge_mutations m JOIN forge_approvals a USING(operation_id) WHERE (?1 IS NULL OR json_extract(a.binding_json,'$.owner.subject')=?1) AND (?2=0 OR (a.state='pending' AND json_extract(a.binding_json,'$.expires_ms')>?3)) AND (m.created_ms,m.operation_id)>(?4,?5) ORDER BY m.created_ms,m.operation_id LIMIT 33"), vec![Value::Null, Value::Integer(0), Value::Integer(0), Value::Integer(-1), text("")]),
        ("Approval input page, one of 100 subjects", "noli-core/src/forge_approvals.rs", "SELECT a.operation_id,a.created_ms",
            Some("SELECT m.operation_id,m.created_ms FROM forge_mutations m JOIN forge_approvals a USING(operation_id) WHERE (?1 IS NULL OR json_extract(a.binding_json,'$.owner.subject')=?1) AND (?2=0 OR (a.state='pending' AND json_extract(a.binding_json,'$.expires_ms')>?3)) AND (m.created_ms,m.operation_id)>(?4,?5) ORDER BY m.created_ms,m.operation_id LIMIT 33"), vec![text("s7"), Value::Integer(0), Value::Integer(0), Value::Integer(-1), text("")]),
        ("Pending approval snapshot", "noli-core/src/forge_approvals.rs", "SELECT m.operation_id FROM forge_mutations m JOIN forge_approvals a USING(operation_id) WHERE a.state='pending'", None, vec![Value::Integer(0)]),
        ("Due watches (watch sweep timer)", "noli-core/src/task_watchers.rs", "SELECT record_json FROM task_watches WHERE state IN", None, vec![Value::Integer(i64::MAX)]),
        ("Schedule run owns the newest turn", "noli-core/src/task_schedules.rs", "SELECT EXISTS(SELECT 1 FROM turns t JOIN bindings b", None, vec![text("u4"), text("t4")]),
        ("Attachment identity check", "noli-core/src/projection.rs", "SELECT 1 FROM timeline WHERE item_id = ?1 AND item_id >=",
            Some("SELECT 1 FROM timeline WHERE item_id = ?1"), vec![text("attachment:new")]),
        ("Bound coordination domains", "noli-core/src/task_coordination.rs", "SELECT selection_json FROM task_coordination_bindings WHERE repository_key", None, vec![text("repo1")]),
        ("Proxy grant page", "noli-core/src/forge_proxy.rs", "SELECT grant_json,revoked_ms FROM forge_proxy_grants WHERE grant_id>coalesce",
            Some("SELECT grant_json,revoked_ms FROM forge_proxy_grants WHERE (?1 IS NULL OR grant_id>?1) ORDER BY grant_id LIMIT 51"), vec![text("g05000")]),
        ("Proxy grant first page", "noli-core/src/forge_proxy.rs", "SELECT grant_json,revoked_ms FROM forge_proxy_grants WHERE grant_id>coalesce",
            Some("SELECT grant_json,revoked_ms FROM forge_proxy_grants WHERE (?1 IS NULL OR grant_id>?1) ORDER BY grant_id LIMIT 51"), vec![Value::Null]),
    ]
}

/// Median wall time of 9 runs, VM steps and rows of one run.
fn measure(conn: &Connection, sql: &str, params: &[Value]) -> (u128, i32, usize) {
    let mut times = Vec::new();
    let mut steps = 0;
    let mut rows = 0;
    for _ in 0..9 {
        let mut stmt = conn.prepare(sql).unwrap();
        let start = std::time::Instant::now();
        let mut result = stmt.query(rusqlite::params_from_iter(params.iter())).unwrap();
        rows = 0;
        while result.next().unwrap().is_some() {
            rows += 1;
        }
        drop(result);
        times.push(start.elapsed().as_micros());
        steps = stmt.get_status(rusqlite::StatementStatus::VmStep);
    }
    times.sort_unstable();
    (times[4], steps, rows)
}
