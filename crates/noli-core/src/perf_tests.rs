//! PERFORMANCE.md section 11 for Core reads: batched reads equal their
//! per-row forms, and hot statements stay indexed and bounded in VM steps as
//! history grows.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use rusqlite::{Connection, OptionalExtension, StatementStatus, params};

use crate::{CommandId, Core, DecidedEvent, ProjectId, ThreadId};
use noli_ui_api::{ApprovalMode, ThreadSettings, Workspace, WorkspaceKind};

#[test]
fn bundled_sqlite_disables_global_memory_statistics() {
    let conn = Connection::open_in_memory().unwrap();
    let disabled: bool = conn.query_row(
        "SELECT sqlite_compileoption_used('DEFAULT_MEMSTATUS=0')",
        [],
        |row| row.get(0),
    ).unwrap();
    assert!(disabled, "bundled SQLite must use the workspace LIBSQLITE3_FLAGS setting");
}

fn plan(conn: &Connection, sql: &str) -> Vec<String> {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let count = stmt.parameter_count();
    let values: Vec<rusqlite::types::Value> = (0..count).map(|_| rusqlite::types::Value::Null).collect();
    stmt.query_map(rusqlite::params_from_iter(values), |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// VM steps to run `sql` to completion.
fn steps(conn: &Connection, sql: &str, params: impl rusqlite::Params) -> i32 {
    let mut stmt = conn.prepare(sql).unwrap();
    let mut rows = stmt.query(params).unwrap();
    while rows.next().unwrap().is_some() {}
    drop(rows);
    stmt.get_status(StatementStatus::VmStep)
}

fn thread(core: &Core, project: Option<&ProjectId>, id: &str) -> ThreadId {
    let thread = ThreadId::new(id);
    core.apply(Some(&thread), &CommandId::generate(), vec![DecidedEvent::ThreadCreated {
        project_id: project.cloned(),
        workspace: match project {
            Some(_) => Workspace { kind: WorkspaceKind::Checkout, path: format!("/tmp/{id}"), branch: Some(id.into()), base: None },
            None => Workspace { kind: WorkspaceKind::Temporary, path: format!("/tmp/{id}"), branch: None, base: None },
        },
        title: format!("Thread {id}"),
        settings: ThreadSettings {
            approval: ApprovalMode::AgentDefault, model: None, thinking: None, profile: None,
            auto_compaction: None, extended_context: None, prewalk: None,
        },
    }], Vec::new()).unwrap();
    thread
}

fn event(conn: &Connection, thread: &str, kind: &str, at: i64) {
    conn.execute(
        "INSERT INTO events(thread_id,kind,event_version,payload,decided_or_observed,created_ms) VALUES(?1,?2,1,'{}','decided',?3)",
        params![thread, kind, at],
    ).unwrap();
}

#[test]
fn cleanup_candidates_seek_each_kind_instead_of_scanning_history() {
    let core = Core::open_in_memory().unwrap();
    let id = thread(&core, None, "busy");
    let conn = core.conn();
    let sql = crate::store::WORKTREE_CLEANUP_CANDIDATES;
    assert!(plan(&conn, sql).iter().any(|line| line.contains("events_thread_kind (thread_id=? AND kind=?)")));
    assert!(!plan(&conn, sql).iter().any(|line| line.starts_with("SCAN e")));
    // Later than the thread's creation, so events decide its activity.
    let base = crate::store::now_ms() + 1_000_000;
    let mut previous_max = 0;
    let mut before = 0;
    for (round, count) in [200, 4000].into_iter().enumerate() {
        for n in 0..count {
            // Unrelated high-volume kinds must not be read either.
            let kind = ["tool.completed", "history.appended", "agent.output", "turn.started"][n % 4];
            let at = base + (round as i64) * 100_000 + n as i64;
            event(&conn, id.as_str(), kind, at);
            if kind != "agent.output" { previous_max = previous_max.max(at); }
        }
        event(&conn, id.as_str(), "agent.output", base + 9_000_000);
        let after = steps(&conn, sql, []);
        if round == 0 { before = after; } else {
            // 20x the history: the per-kind seeks keep the cost constant.
            assert!(after <= before + 16, "cleanup scan grew from {before} to {after} VM steps");
        }
    }
    drop(conn);
    let candidate = core.worktree_cleanup_candidates().unwrap().pop().unwrap();
    assert_eq!(candidate.activity_ms, previous_max, "the newest work event, ignoring other kinds");
}

/// Issue #251: resolving a lost receipt checks the thread for other unknown
/// turns through the partial index, never its turn history.
#[test]
fn resolved_unknown_attention_reads_only_unknown_turns() {
    let core = Core::open_in_memory().unwrap();
    let conn = core.conn();
    let plan = plan(&conn, crate::projection::CLEAR_RESOLVED_UNKNOWN_ATTENTION);
    assert!(plan.iter().any(|line| line.contains("turns_thread_unknown (thread_id=?)")), "{plan:?}");
    assert!(!plan.iter().any(|line| line.starts_with("SCAN turns")), "{plan:?}");
}

#[test]
fn context_reference_issuance_reads_only_the_pending_set() {
    let core = Core::open_in_memory().unwrap();
    let conn = core.conn();
    let collect = crate::context_grants::collect_abandoned_sql();
    for sql in [collect.as_str(), crate::context_grants::PENDING_COUNT] {
        let plan = plan(&conn, sql);
        assert!(plan.iter().any(|line| line.contains("context_references_pending")), "{sql}: {plan:?}");
        assert!(!plan.iter().any(|line| line == "SCAN context_references"), "{sql}: {plan:?}");
    }
    let insert = |conn: &Connection, n: usize, activated: bool| {
        conn.execute(
            "INSERT INTO context_references(reference_id,issued,grant_json,controller_id,expires_ms,activated) VALUES(?1,0,'{}','c',?2,?3)",
            params![format!("ref-{activated}-{n}"), i64::MAX, activated],
        ).unwrap();
    };
    for n in 0..10 { insert(&conn, n, false); }
    let small = steps(&conn, crate::context_grants::PENDING_COUNT, []);
    for n in 0..5000 { insert(&conn, n, true); }
    let large = steps(&conn, crate::context_grants::PENDING_COUNT, []);
    assert_eq!(small, large, "activated history must not be read to count pending references");
}

#[test]
fn binding_activation_reads_pending_snapshots_not_materialized_history() {
    let core = Core::open_in_memory().unwrap();
    let conn = core.conn();
    let thread = "busy";
    // Snapshots already attached to the timeline: the work activation must skip.
    let materialize = |conn: &Connection, from: usize, to: usize| {
        for n in from..to {
            event(conn, thread, "task.snapshot_observed", n as i64);
            let seq = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO timeline(thread_id,item_id,ord,created_ms,binding_id,on_path,body) VALUES(?1,?2,?3,0,'b',1,'{}')",
                params![thread, format!("task-snapshot:a:{n}"), seq],
            ).unwrap();
        }
    };
    // One snapshot still waiting for a binding.
    event(&conn, thread, "task.snapshot_observed", 0);
    conn.execute("INSERT INTO task_snapshot_pending(thread_id,seq) VALUES(?1,?2)", params![thread, conn.last_insert_rowid()]).unwrap();
    let sql = crate::projection::PENDING_SNAPSHOT_EVENTS;
    materialize(&conn, 0, 100);
    let small = steps(&conn, sql, params![thread, i64::MAX]);
    materialize(&conn, 100, 5100);
    let large = steps(&conn, sql, params![thread, i64::MAX]);
    assert_eq!(small, large, "retained snapshot history must not be read at activation");
    let mut stmt = conn.prepare(sql).unwrap();
    assert_eq!(stmt.query_map(params![thread, i64::MAX], |r| r.get::<_, i64>(0)).unwrap().count(), 1);
}

#[test]
fn identical_settings_rewrite_nothing_but_still_publish_a_revision() {
    let core = Core::open_in_memory().unwrap();
    core.conn().execute_batch(
        "CREATE TEMP TABLE settings_writes(n INTEGER);
         CREATE TEMP TRIGGER count_settings_writes AFTER UPDATE ON app_settings BEGIN INSERT INTO settings_writes VALUES(1); END;",
    ).unwrap();
    let save = |settings: crate::ServerSettings| core.apply(None, &CommandId::generate(),
        vec![DecidedEvent::SettingsChanged { settings }], Vec::new()).unwrap().changes.settings;
    let settings = crate::ServerSettings { refresh_interval_secs: 120, ..Default::default() };
    save(settings.clone());
    let (_, before) = core.settings().unwrap();
    assert!(save(settings.clone()).is_some(), "an identical save still publishes");
    let (saved, after) = core.settings().unwrap();
    assert!(after > before, "the settings revision still moves");
    assert_eq!(saved, settings);
    let writes: i64 = core.conn().query_row("SELECT count(*) FROM settings_writes", [], |r| r.get(0)).unwrap();
    assert_eq!(writes, 0, "an identical save rewrites no settings row");
    save(crate::ServerSettings { refresh_interval_secs: 300, ..Default::default() });
    let writes: i64 = core.conn().query_row("SELECT count(*) FROM settings_writes", [], |r| r.get(0)).unwrap();
    assert_eq!(writes, 1);
}

fn worktree_thread(conn: &Connection, project: &str, id: &str, path: &str) {
    conn.execute(
        "INSERT INTO threads(id,project_id,title,state,workspace_kind,workspace_path,approval,created_ms,last_activity_ms,unread,needs_attention) VALUES(?1,?2,?1,'active','worktree',?3,'agent_default',1,1,0,0)",
        params![id, project, path],
    ).unwrap();
}

fn task_attempt_row(conn: &Connection, project: &str, id: &str, phase: &str, path: &str) {
    conn.execute(
        "INSERT INTO task_attempts(attempt_id,task_key,role,project_id,thread_id,phase,revision,record_json,created_ms,updated_ms) VALUES(?1,?1,'\"writer\"',?2,'thread-'||?1,?3,0,json_object('workspace_path',?4),1,1)",
        params![id, project, phase, path],
    ).unwrap();
}

#[test]
fn dispatcher_workspace_occupancy_reads_only_its_project() {
    use crate::task_dispatcher::{WORKSPACE_OCCUPANCY, WORKSPACE_THREAD_PATHS};
    let core = Core::open_in_memory().unwrap();
    let conn = core.conn();
    for sql in [WORKSPACE_OCCUPANCY, WORKSPACE_THREAD_PATHS] {
        let plan = plan(&conn, sql);
        assert!(plan.iter().any(|line| line.contains("threads_project_worktrees (project_id=?)")), "{plan:?}");
        assert!(!plan.iter().any(|line| line.starts_with("SCAN")), "{plan:?}");
    }
    let occupancy = plan(&conn, WORKSPACE_OCCUPANCY);
    assert!(occupancy.iter().any(|line| line.contains("task_attempt_project_phase (project_id=?)")), "{occupancy:?}");
    worktree_thread(&conn, "project", "mine", "/w/mine");
    task_attempt_row(&conn, "project", "reserved", "reserved", "/w/reserved");
    let small = steps(&conn, WORKSPACE_OCCUPANCY, ["project"]);
    for n in 0..2000 {
        worktree_thread(&conn, "other", &format!("other-{n}"), &format!("/w/other-{n}"));
        task_attempt_row(&conn, "other", &format!("other-{n}"), "active", &format!("/w/attempt-{n}"));
    }
    let large = steps(&conn, WORKSPACE_OCCUPANCY, ["project"]);
    assert_eq!(small, large, "other projects' threads and attempts must not be read");
}

#[test]
fn workspace_count_uses_presence_observed_before_the_lock() {
    use crate::task_dispatcher::WorkspacePresence;
    let dir = tempfile::tempdir().unwrap();
    let present = dir.path().join("present");
    std::fs::create_dir(&present).unwrap();
    let path = |name: &str| dir.path().join(name).display().to_string();
    let core = Core::open_in_memory().unwrap();
    worktree_thread(&core.conn(), "project", "present", &path("present"));
    worktree_thread(&core.conn(), "project", "removed", &path("removed"));
    task_attempt_row(&core.conn(), "project", "reserved", "reserved", &path("reserved"));
    let presence = core.task_dispatcher_workspace_presence("project").unwrap();
    assert_eq!(presence, WorkspacePresence::observe([path("present"), path("removed")]).unwrap());
    assert_eq!(core.task_dispatcher_workspace_count("project", &presence).unwrap(), 2, "the present worktree and the reservation");
    // The count reads the observation, not the filesystem.
    std::fs::remove_dir(&present).unwrap();
    assert_eq!(core.task_dispatcher_workspace_count("project", &presence).unwrap(), 2);
    // A worktree thread created after the observation is occupied until observed.
    worktree_thread(&core.conn(), "project", "new", &path("new"));
    assert_eq!(core.task_dispatcher_workspace_count("project", &presence).unwrap(), 3);
    let mut fresh = core.task_dispatcher_workspace_presence("project").unwrap();
    assert!(fresh.has_absent());
    assert_eq!(core.task_dispatcher_workspace_count("project", &fresh).unwrap(), 1, "only the reservation remains");
    // Without absent observations every worktree counts as occupied.
    fresh.trust_present_only();
    assert!(!fresh.has_absent());
    assert_eq!(core.task_dispatcher_workspace_count("project", &fresh).unwrap(), 4);
}

#[test]
fn dispatcher_items_are_read_in_index_order_without_a_payload_sort() {
    let core = Core::open_in_memory().unwrap();
    let conn = core.conn();
    for sql in [crate::task_dispatcher::SNAPSHOT_ITEMS, crate::task_dispatcher::PENDING_ITEMS] {
        let plan = plan(&conn, sql);
        assert!(plan.iter().any(|line| line.contains("task_dispatcher_items_order (project_id=?)")), "{plan:?}");
        assert!(!plan.iter().any(|line| line.contains("TEMP B-TREE")), "{plan:?}");
    }
}

#[test]
fn dispatcher_budget_and_retention_read_only_current_reservations() {
    use crate::task_dispatcher::{ACTIVE_RESERVATIONS, BUDGET_RESERVATIONS, CLOSED_ITEMS_RETENTION, HELD_RESERVATIONS, RELEASED_RESERVATIONS_RETENTION};
    const DAY: i64 = 86_400_000;
    let core = Core::open_in_memory().unwrap();
    core.task_dispatcher_configure("project", &noli_ui_api::TaskDispatcherPolicy {
        enabled: true, model: Some("model".into()), ..Default::default()
    }).unwrap();
    let conn = core.conn();
    for (sql, index) in [
        (ACTIVE_RESERVATIONS, "task_dispatcher_one_admission (project_id=?)"),
        (HELD_RESERVATIONS, "task_dispatcher_reservations_held (project_id=?)"),
        (BUDGET_RESERVATIONS, "task_dispatcher_daily_budget (project_id=? AND day_start_ms=?)"),
        (BUDGET_RESERVATIONS, "task_dispatcher_reservations_open (project_id=?)"),
        (RELEASED_RESERVATIONS_RETENTION, "task_dispatcher_reservations_released (project_id=? AND day_start_ms<?)"),
        (CLOSED_ITEMS_RETENTION, "task_dispatcher_items_closed (project_id=? AND observed_ms<?)"),
        (CLOSED_ITEMS_RETENTION, "task_dispatcher_reservations_item (project_id=? AND issue_key=?)"),
    ] {
        let plan = plan(&conn, sql);
        assert!(plan.iter().any(|line| line.contains(index)), "{sql}: {plan:?}");
    }
    let reservation = |conn: &Connection, key: &str, day: i64, active: bool, held: bool, complete: bool, attempt: Option<&str>| {
        conn.execute("INSERT INTO task_dispatcher_items(project_id,issue_key,issue_json,observation_json,observed_ms,created_ms,state,updated_ms,attempt_id) VALUES('project',?1,'{}','{}',1,1,'running',1,?2)",
            params![key, attempt]).unwrap();
        conn.execute("INSERT INTO task_dispatcher_reservations(id,project_id,issue_key,epoch,item_revision,day_start_ms,model,reserved_usd_micros,actual_usd_micros,usage_complete,active,workspace_held,attempt_id,created_ms) VALUES(?1,'project',?1,1,1,?2,'model',1,1,?3,?4,?5,?6,?2)",
            params![key, day, complete, active, held, attempt]).unwrap();
    };
    let today = 100 * DAY;
    reservation(&conn, "running", today - DAY, true, false, false, Some("running"));
    reservation(&conn, "held", today, true, true, false, None);
    let measure = |conn: &Connection| [
        steps(conn, ACTIVE_RESERVATIONS, ["project"]),
        steps(conn, HELD_RESERVATIONS, ["project"]),
        steps(conn, BUDGET_RESERVATIONS, params!["project", today]),
    ];
    let small = measure(&conn);
    // Lifetime admissions: settled attempts on earlier days.
    for n in 0..2000 {
        let key = format!("settled-{n}");
        reservation(&conn, &key, today - DAY * (1 + n % 30), false, false, true, Some(&key));
    }
    assert_eq!(measure(&conn), small, "settled reservations of earlier days must not be read");
}

fn reserved_attempt(n: u64) -> noli_ui_api::TaskAttempt {
    use noli_ui_api::*;
    let repository = ForgeRepositoryRef { origin: ForgeOriginId("https://github.com".into()),
        id: StableRepositoryId::Github { repository_id: "17".into(), node_id: "R_17".into() } };
    let context = ForgeCacheContext { repository: repository.clone(), account: ForgeAccountId("019a5f00-0000-7000-8000-000000000001".into()),
        authorization_generation: 1, binding_generation: Some(1), origin_revision: 1, ca_policy: None };
    let issue = ForgeResourceHandle { origin: repository.origin, account: context.account.clone(), repository: repository.id,
        kind: ForgeResourceKind::Issue, web_url: format!("https://github.com/team/repo/issues/{n}"),
        resource: ForgeResourceId::Github { id: n.to_string(), node_id: Some(format!("I_{n}")), number: Some(n.to_string()) } };
    let id = TaskAttemptId(uuid::Uuid::new_v4().to_string());
    TaskAttempt {
        role: TaskAttemptRole::Writer,
        association: TaskAssociation { attempt_id: id.clone(), issue: issue.clone(),
            provenance: TaskIssueProvenance { issue, context, snapshot_revision: "fixture".into(), fetched_ms: 1 },
            machine_id: "machine".into(), project_id: "project".into(), thread_id: format!("thread-{}", id.as_str()), workspace: None },
        phase: TaskSagaPhase::Reserved, revision: 0, base: "refs/heads/main".into(), base_oid: "a".repeat(40),
        branch: format!("noli/{}", id.as_str()), workspace_path: format!("/fixture/{}", id.as_str()),
        branch_created: false, worktree_created: false, thread_created: false, seed_created: false, watcher_id: None,
        settings: ThreadSettings { approval: ApprovalMode::AlwaysAsk, model: None, thinking: None, auto_compaction: None, extended_context: None, prewalk: None, profile: None },
        created_ms: n as i64, updated_ms: n as i64, blocked_reason: None,
    }
}

#[test]
fn saga_recovery_marks_every_interrupted_attempt_once() {
    const REASON: &str = "Task creation was interrupted.";
    let core = Core::open_in_memory().unwrap();
    let plan = plan(&core.conn(), crate::task_saga::UNMARKED_PENDING_ATTEMPTS);
    assert!(plan.iter().any(|line| line.contains("task_attempt_unsettled")), "{plan:?}");
    assert!(!plan.iter().any(|line| line == "SCAN task_attempts" || line.contains("TEMP B-TREE")), "{plan:?}");
    // More interrupted attempts than one page, plus settled ones that are never touched.
    for n in 1..=150 { core.task_attempt_reserve(&reserved_attempt(n), |_, _| Ok(())).unwrap(); }
    core.conn().execute_batch(
        "UPDATE task_attempts SET phase='active' WHERE created_ms=1; UPDATE task_attempts SET phase='compensated' WHERE created_ms=2;
         CREATE TEMP TABLE attempt_writes(n INTEGER);
         CREATE TEMP TRIGGER count_attempt_writes AFTER UPDATE ON task_attempts BEGIN INSERT INTO attempt_writes VALUES(1); END;",
    ).unwrap();
    let writes = || core.conn().query_row("SELECT count(*) FROM attempt_writes", [], |r| r.get::<_, i64>(0)).unwrap();
    let revisions = || core.conn().prepare("SELECT revision,updated_ms,json_extract(record_json,'$.blocked_reason') FROM task_attempts ORDER BY created_ms").unwrap()
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?))).unwrap().map(Result::unwrap).collect::<Vec<_>>();
    assert_eq!(core.task_attempts_mark_interrupted(REASON, 500).unwrap(), 148);
    let marked = revisions();
    assert_eq!(&marked[..2], [(0, 1, None), (0, 2, None)], "settled attempts are not recovered");
    assert!(marked[2..].iter().all(|row| *row == (1, 500, Some(REASON.into()))), "every interrupted attempt is marked");
    assert_eq!(writes(), 148);
    // The next start rewrites nothing and keeps every revision.
    assert_eq!(core.task_attempts_mark_interrupted(REASON, 600).unwrap(), 0);
    assert_eq!(writes(), 148, "a second startup performs no task_attempts writes");
    assert_eq!(revisions(), marked);
    let attempt = core.task_attempt_reserve(&reserved_attempt(151), |_, _| Ok(())).unwrap();
    assert_eq!(core.task_attempts_mark_interrupted(REASON, 700).unwrap(), 1, "only the newly interrupted attempt");
    assert_eq!(core.task_attempt(&attempt.association.attempt_id).unwrap().unwrap().revision, 1);
}

#[test]
fn schedule_queue_sorts_by_indexed_kind() {
    let core = Core::open_in_memory().unwrap();
    let conn = core.conn();
    let queue = plan(&conn, "SELECT id,target_json,scheduled_ms,observed_ms FROM task_schedule_due WHERE machine_id=?1 AND acknowledged=0 ORDER BY kind DESC,observed_ms,id LIMIT ?2");
    assert!(queue.iter().any(|line| line.contains("task_schedule_due_queue")), "{queue:?}");
    assert!(!queue.iter().any(|line| line.contains("TEMP B-TREE")), "{queue:?}");
    let runs = plan(&conn, "SELECT count(*) FROM task_schedule_runs r JOIN task_schedules s ON s.id=r.schedule_id WHERE s.machine_id=?1 AND r.state IN ('admitting','admitted','waiting_for_input','goal_paused','unknown')");
    assert!(runs.iter().any(|line| line.contains("task_schedule_runs_state")), "{runs:?}");
}

#[test]
fn next_wake_deadline_is_one_index_seek_however_many_wakes_exist() {
    let core = Core::open_in_memory().unwrap();
    let deadline = "SELECT min(due_ms) FROM task_schedule_wakes WHERE machine_id=?1";
    {
        let conn = core.conn();
        let lines = plan(&conn, deadline);
        assert!(lines.iter().any(|line| line.contains("task_schedule_wakes_due")), "{lines:?}");
        let tick = plan(&conn, "SELECT project_id,trigger_key,due_ms FROM task_schedule_wakes WHERE machine_id=?1 AND due_ms<=?2 ORDER BY due_ms LIMIT 128");
        assert!(tick.iter().any(|line| line.contains("task_schedule_wakes_due")), "{tick:?}");
        assert!(!tick.iter().any(|line| line.contains("TEMP B-TREE")), "{tick:?}");
    }
    let measure = |core: &Core| steps(&core.conn(), deadline, ["owner"]);
    for n in 0..10 { core.upsert_dispatcher_wake("owner", &format!("p{n}"), "retry", 1_000 + n).unwrap(); }
    let small = measure(&core);
    for n in 10..5_000 { core.upsert_dispatcher_wake(if n % 2 == 0 { "owner" } else { "other" }, &format!("p{n}"), "retry", 1_000 + n).unwrap(); }
    let large = measure(&core);
    assert!(large <= small + 4, "the deadline read must not grow with wakes: {small} -> {large} VM steps");
    assert_eq!(core.next_schedule_due("owner").unwrap(), Some(1_000));
}

/// Deterministic pseudo-random choices, so a failure reproduces.
struct Choices(u64);
impl Choices {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

#[test]
fn batched_summaries_equal_per_thread_loads() {
    let core = Core::open_in_memory().unwrap();
    let project = ProjectId::new("project");
    core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectAdded {
        project_id: project.clone(), name: "p".into(), path: "/tmp/project".into(), is_git: true, default_branch: Some("main".into()),
    }], Vec::new()).unwrap();
    let mut choose = Choices(0x5eed);
    let mut ids = Vec::new();
    for n in 0..48 {
        let id = thread(&core, (n % 3 != 0).then_some(&project), &format!("t{n:02}"));
        let conn = core.conn();
        let t = id.as_str();
        // Each feature on a random subset, including none and all.
        if choose.next(2) == 0 {
            conn.execute("UPDATE threads SET state='active', preview=?2, last_activity_ms=?3 WHERE id=?1", params![t, format!("preview {n}"), choose.next(1000) as i64]).unwrap();
        }
        if choose.next(2) == 0 {
            for b in 0..=choose.next(3) {
                let state = if b == 0 && choose.next(2) == 0 { "active" } else { "superseded" };
                conn.execute("INSERT INTO bindings(id,thread_id,native_session_id,resume_handle,state,created_ms) VALUES(?1,?2,'s','{}',?3,1)",
                    params![format!("{t}-b{b}"), t, state]).unwrap();
            }
        }
        if choose.next(2) == 0 {
            conn.execute("INSERT INTO thread_forge(thread_id,settled,settled_ms,reason,kept_active,auto_settle_disabled,archived_ms) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![t, choose.next(2) == 0, Some(5_i64), Some("manual"), choose.next(2) == 0, choose.next(2) == 0, (choose.next(3) == 0).then_some(77_i64)]).unwrap();
        }
        if choose.next(3) == 0 {
            conn.execute("UPDATE thread_forge SET snoozed_until_ms=99 WHERE thread_id=?1", [t]).unwrap();
        }
        if choose.next(2) == 0 {
            let status = noli_ui_api::GitRemoteStatus { branch: Some(t.into()), upstream: None, ahead: n as u32, behind: 0, ahead_of_default: 1, dirty: false, fetched_ms: Some(3), fetch_error: None };
            conn.execute("INSERT INTO thread_git(thread_id,status) VALUES(?1,?2)", params![t, serde_json::to_string(&status).unwrap()]).unwrap();
        }
        for c in 0..choose.next(4) {
            let (forge, host) =
                [("github", "github.com"), ("gitlab", "gitlab.com")][choose.next(2) as usize];
            conn.execute("INSERT INTO change_links(thread_id,forge,host,repo_key,repository,number,link,dismissed,linked_ms,url) VALUES(?1,?2,?3,'team/repo','Team/Repo',?4,'manual',?5,?6,?7)",
                params![t, forge, host, c + 1, choose.next(4) == 0, choose.next(5) as i64, format!("https://{host}/team/repo/{c}")]).unwrap();
            if choose.next(2) == 0 {
                let snapshot = serde_json::json!({"forge": forge, "host": host, "repository": "Team/Repo", "number": c + 1,
                    "url": format!("https://{host}/team/repo/{c}"), "title": format!("Change {c}"), "state": "open", "draft": false,
                    "head_branch": t, "base_branch": "main", "checks": null, "link": "manual", "merged_ms": null, "closed_ms": null, "synced_ms": 1});
                conn.execute("INSERT INTO change_snapshots(thread_id,forge,host,repo_key,number,snapshot) VALUES(?1,?2,?3,'team/repo',?4,?5)",
                    params![t, forge, host, c + 1, snapshot.to_string()]).unwrap();
            }
        }
        if choose.next(3) == 0 {
            let state = noli_ui_api::ThreadPresentationState::default();
            conn.execute("INSERT INTO thread_presentation(thread_id,state) VALUES(?1,?2)", params![t, serde_json::to_string(&state).unwrap()]).unwrap();
        }
        if choose.next(3) == 0 {
            conn.execute("INSERT INTO thread_finish(thread_id,request_id,action,binding_id,session_id,generation,requested_ms) VALUES(?1,'r','archive','b','s',2,9)", [t]).unwrap();
        }
        if choose.next(3) == 0 {
            let pending = noli_ui_api::PendingThreadOpen {
                request_id: "open".into(), title: "Child".into(), problem: format!("Problem {n}"), binding_id: "b".into(),
                session_id: "s".into(), generation: 1, source_turn_id: None, requested_ms: 4, authorized_request: false,
            };
            conn.execute("INSERT INTO thread_open(thread_id,request_id,pending_json,state) VALUES(?1,'open',?2,'pending')", params![t, serde_json::to_string(&pending).unwrap()]).unwrap();
            // A draft created from another thread's request previews its problem.
            if n > 0 && choose.next(2) == 0 {
                conn.execute("INSERT INTO thread_open(thread_id,request_id,pending_json,state,created_thread_id) VALUES(?1,'made',?2,'created',?3)",
                    params![ids.last().map(ThreadId::as_str).unwrap_or("t00"), serde_json::to_string(&pending).unwrap(), t]).unwrap();
            }
        }
        if choose.next(4) == 0 {
            conn.execute("INSERT INTO revisions(aggregate,position) VALUES(?1,?2) ON CONFLICT(aggregate) DO UPDATE SET position=excluded.position",
                params![format!("thread:{t}"), choose.next(100) as i64 + 1]).unwrap();
        }
        if choose.next(6) == 0 {
            conn.execute("UPDATE threads SET state='archived' WHERE id=?1", [t]).unwrap();
        }
        if choose.next(8) == 0 {
            conn.execute("UPDATE threads SET deleted_ms=1 WHERE id=?1", [t]).unwrap();
        }
        drop(conn);
        ids.push(id);
    }
    let listed = core.list_threads().unwrap();
    assert!(listed.len() > 10, "the fixture covers a populated inbox");
    let expected: Vec<_> = listed.iter().map(|summary| core.thread(&ThreadId::new(&summary.id)).unwrap()).collect();
    assert_eq!(listed, expected);
    assert!(listed.iter().any(|s| !s.changes.is_empty()));
    assert!(
        listed.iter().any(|s| s.git.is_some()) && listed.iter().any(|s| s.pending_finish.is_some())
    );
    assert!(
        listed.iter().any(|s| s.pending_thread_open.is_some())
            && listed.iter().any(|s| s.binding_id.is_some())
    );
    // Every undeleted, non-archived thread, and nothing else.
    let conn = core.conn();
    let inbox: i64 = conn.query_row("SELECT count(*) FROM threads WHERE state<>'archived' AND deleted_ms IS NULL", [], |r| r.get(0)).unwrap();
    drop(conn);
    assert_eq!(listed.len() as i64, inbox);
    let (archived, _) = core.list_archived_threads(None, 0).unwrap();
    assert!(!archived.is_empty());
    for summary in archived {
        assert_eq!(summary, core.thread(&ThreadId::new(&summary.id)).unwrap());
    }
}

#[test]
fn identical_repository_identity_writes_nothing() {
    let core = Core::open_in_memory().unwrap();
    let project = ProjectId::new("project");
    core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectAdded {
        project_id: project.clone(), name: "p".into(), path: "/tmp/project".into(), is_git: true, default_branch: None,
    }], Vec::new()).unwrap();
    let identity = noli_ui_api::RepositoryIdentity {
        origin: None, stable: None, forge: Some(noli_ui_api::ForgeKind::Github), host: "github.com".into(),
        path: "example/repo".into(), remote: "origin".into(), key: "github.com/example/repo".into(),
        web_url: Some("https://github.com/example/repo".into()),
    };
    let set = |core: &Core| core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectRepositorySet {
        project_id: project.clone(), repository: Some(identity.clone()),
    }], Vec::new()).unwrap().changes;
    assert_eq!(set(&core).projects.len(), 1, "a new identity is published");
    let revision = core.project(&project).unwrap().revision;
    assert!(set(&core).projects.is_empty(), "an identical identity publishes nothing");
    assert_eq!(core.project(&project).unwrap().revision, revision);
    assert_eq!(core.project(&project).unwrap().repository, Some(identity));
}

/// Rows of `sql`, every column rendered as text, in result order.
fn rows(conn: &Connection, sql: &str, params: &[rusqlite::types::Value]) -> Vec<Vec<String>> {
    let mut stmt = conn.prepare(sql).unwrap();
    let columns = stmt.column_count();
    stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
        (0..columns).map(|i| Ok(format!("{:?}", row.get::<_, rusqlite::types::Value>(i)?))).collect()
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

fn mutation_with_approval(conn: &Connection, id: &str, created_ms: i64, subject: &str, state: &str) {
    conn.execute(
        "INSERT INTO forge_mutations(operation_id,command_id,thread_id,target_key,identity_json,state,created_ms,updated_ms) VALUES(?1,?1,'t','k','{}','prepared',?2,?2)",
        params![id, created_ms],
    ).unwrap();
    conn.execute(
        "INSERT INTO forge_approvals(operation_id,binding_json,state,created_ms) VALUES(?1,json_object('owner',json_object('subject',json(?2)),'expires_ms',?3),?4,?5)",
        params![id, subject, if created_ms % 3 == 0 { 10 } else { 9_000_000_000_000_000_i64 }, state, created_ms],
    ).unwrap();
}

#[test]
fn approval_history_of_one_subject_ignores_other_subjects() {
    use rusqlite::types::Value;
    let core = Core::open_in_memory().unwrap();
    let conn = core.conn();
    let mine = r#"{"kind":"user","id":"a"}"#;
    let other = r#"{"kind":"user","id":"b"}"#;
    let sql = crate::forge_approvals::APPROVAL_INPUTS_FOR_SUBJECT;
    let p = plan(&conn, sql);
    assert!(p.iter().any(|line| line.contains("forge_approvals_subject")), "{p:?}");
    assert!(!p.iter().any(|line| line.starts_with("SCAN") || line.contains("TEMP B-TREE")), "{p:?}");
    let page = |conn: &Connection| steps(conn, sql, params![mine, false, 0, -1, ""]);
    for n in 0..40 { mutation_with_approval(&conn, &format!("a{n}"), n * 2, mine, if n % 4 == 0 { "cancelled" } else { "pending" }); }
    let small = page(&conn);
    for n in 0..5_000 { mutation_with_approval(&conn, &format!("b{n}"), n * 2 + 1, other, "pending"); }
    let large = page(&conn);
    assert_eq!(small, large, "other subjects' history must not add VM steps");
    // The same pages, filters and cursors as the old single statement.
    let old = "SELECT m.operation_id,m.created_ms FROM forge_mutations m JOIN forge_approvals a USING(operation_id) WHERE (?1 IS NULL OR json_extract(a.binding_json,'$.owner.subject')=?1) AND (?2=0 OR (a.state='pending' AND json_extract(a.binding_json,'$.expires_ms')>?3)) AND (m.created_ms,m.operation_id)>(?4,?5) ORDER BY m.created_ms,m.operation_id LIMIT 33";
    for subject in [Value::Text(mine.into()), Value::Text(other.into()), Value::Text(r#"{"kind":"user","id":"c"}"#.into()), Value::Null] {
        for pending in [0, 1] {
            for (created, id) in [(-1, ""), (10, "a5"), (11, "b5"), (40, "a20"), (9_999, "zz")] {
                let params = [subject.clone(), Value::Integer(pending), Value::Integer(100), Value::Integer(created), Value::Text(id.into())];
                let new = if subject == Value::Null { crate::forge_approvals::APPROVAL_INPUTS } else { sql };
                assert_eq!(rows(&conn, new, &params), rows(&conn, old, &params), "{subject:?} pending={pending} cursor=({created},{id})");
            }
        }
    }
}

#[test]
fn current_binding_equals_the_sorted_selection() {
    let core = Core::open_in_memory().unwrap();
    let conn = core.conn();
    let mut choices = Choices(7);
    for t in 0..200 {
        let count = choices.next(5);
        let active = (count > 0 && choices.next(2) == 0).then(|| choices.next(count));
        for b in 0..count {
            let state = if Some(b) == active { "active" } else if choices.next(2) == 0 { "lost" } else { "superseded" };
            conn.execute(
                // Creation times run against rowid order (and collide), so a
                // selection that ordered by time would pick another binding.
                "INSERT INTO bindings(id,thread_id,native_session_id,resume_handle,state,created_ms) VALUES(?1,?2,'s','{}',?3,?4)",
                params![format!("b{t}-{}", choices.next(1_000_000)), format!("t{t}"), state, 1_000 - (b as i64) * 10 + choices.next(15) as i64],
            ).unwrap();
        }
    }
    let old = "SELECT id FROM bindings WHERE thread_id = ?1 ORDER BY state = 'active' DESC, rowid DESC LIMIT 1";
    for t in 0..201 {
        let thread = format!("t{t}");
        let before: Option<String> = conn.query_row(old, [&thread], |r| r.get(0)).optional().unwrap();
        let after: Option<String> = conn.query_row(crate::store::CURRENT_BINDING, [&thread], |r| r.get(0)).unwrap();
        assert_eq!(after, before, "{thread}");
    }
}

/// `forge_proxy_grants` on real grant records: every page's records and
/// `next`, from the first page through the empty one after the last grant.
#[test]
fn proxy_grant_pages_return_records_and_next_cursors() {
    use noli_ui_api::{ForgeAccountId, ForgeOriginId, ForgeProxyGrant, ForgeProxyGrantRecord, ForgeProxyGrantRequest,
        ForgeProxyOperation, ForgeRepositoryRef, StableRepositoryId};
    let core = Core::open_in_memory().unwrap();
    let grant = |n: usize| ForgeProxyGrant {
        grant_id: format!("grant-{n:03}"), owner_server: "owner".into(), owner_machine: "a".repeat(64),
        controller_generation: "generation".into(),
        scope: ForgeProxyGrantRequest {
            peer: "b".repeat(64), origin: ForgeOriginId("origin".into()), account: ForgeAccountId("account".into()),
            repositories: vec![ForgeRepositoryRef { origin: ForgeOriginId("origin".into()), id: StableRepositoryId::Gitlab { project_id: "1".into() } }],
            operations: vec![ForgeProxyOperation::ReadIssues], expires_ms: 1_000 + n as i64,
        },
        origin_revision: 1, authorization_generation: 1, created_ms: n as i64,
    };
    // Inserted out of id order; every third grant revoked.
    let mut expected: Vec<ForgeProxyGrantRecord> = (0..123).map(|n| ForgeProxyGrantRecord { grant: grant(n), revoked_ms: (n % 3 == 0).then_some(n as i64) }).collect();
    for record in expected.iter().rev() {
        core.conn().execute(
            "INSERT INTO forge_proxy_grants(grant_id,peer,account_id,expires_ms,grant_json,revoked_ms) VALUES(?1,?2,?3,?4,?5,?6)",
            params![record.grant.grant_id, record.grant.scope.peer, record.grant.scope.account.0, record.grant.scope.expires_ms,
                serde_json::to_string(&record.grant).unwrap(), record.revoked_ms],
        ).unwrap();
    }
    expected.sort_by(|a, b| a.grant.grant_id.cmp(&b.grant.grant_id));
    let id = |n: usize| expected[n].grant.grant_id.clone();
    let (first, next) = core.forge_proxy_grants(None).unwrap();
    assert_eq!((first, next.clone()), (expected[..50].to_vec(), Some(id(49))), "initial page");
    let (middle, next) = core.forge_proxy_grants(next.as_deref()).unwrap();
    assert_eq!((middle, next.clone()), (expected[50..100].to_vec(), Some(id(99))), "middle page");
    let (last, next) = core.forge_proxy_grants(next.as_deref()).unwrap();
    assert_eq!((last, next), (expected[100..].to_vec(), None), "final page");
    let (empty, next) = core.forge_proxy_grants(Some(&id(122))).unwrap();
    assert!(empty.is_empty() && next.is_none(), "empty page after the last grant");
    // A full final page of exactly 50 has no next cursor either.
    let (exact, next) = core.forge_proxy_grants(Some(&id(72))).unwrap();
    assert_eq!((exact, next), (expected[73..123].to_vec(), None), "exactly 50 left");
}

#[test]
fn proxy_grant_pages_equal_the_nullable_cursor_form() {
    use rusqlite::types::Value;
    let core = Core::open_in_memory().unwrap();
    let conn = core.conn();
    let ids: Vec<String> = (0..130).map(|n| format!("g{:03}", n * 2)).chain(["G".into(), "é".into(), " ".into()]).collect();
    for id in &ids {
        conn.execute("INSERT INTO forge_proxy_grants(grant_id,peer,account_id,expires_ms,grant_json) VALUES(?1,'p','a',1,json_object('id',?1))", [id]).unwrap();
    }
    let old = "SELECT grant_json,revoked_ms FROM forge_proxy_grants WHERE (?1 IS NULL OR grant_id>?1) ORDER BY grant_id LIMIT 51";
    let mut cursors: Vec<Value> = vec![Value::Null];
    cursors.extend(ids.iter().map(|id| Value::Text(id.clone())));
    cursors.extend(["!", "g001", "g101", "g999", "zzz", "\u{10ffff}"].map(|id| Value::Text(id.into())));
    for cursor in cursors {
        let params = [cursor.clone()];
        assert_eq!(rows(&conn, crate::forge_proxy::GRANT_PAGE, &params), rows(&conn, old, &params), "{cursor:?}");
    }
}

#[test]
fn attachment_identity_check_equals_the_unbounded_lookup() {
    use rusqlite::types::Value;
    let core = Core::open_in_memory().unwrap();
    let conn = core.conn();
    let taken = ["attachment:a", "attachment:", "attachment:é", "attachment:zz;"];
    for (n, item) in taken.iter().chain(["turn:attachment:a", "attachmentx"].iter()).enumerate() {
        conn.execute(
            "INSERT INTO timeline(thread_id,item_id,ord,created_ms,binding_id,on_path,body) VALUES(?1,?2,?3,0,'b',1,'{}')",
            params![format!("t{}", n % 2), item, n as i64],
        ).unwrap();
    }
    let old = "SELECT 1 FROM timeline WHERE item_id = ?1";
    for id in taken.into_iter().chain(["attachment:b", "attachment:A", "attachment:a "]) {
        let params = [Value::Text(id.into())];
        assert_eq!(rows(&conn, crate::projection::ATTACHMENT_EXISTS, &params), rows(&conn, old, &params), "{id}");
    }
}
