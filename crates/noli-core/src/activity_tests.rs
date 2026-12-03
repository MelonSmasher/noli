//! Activity predicates must retain their semantics across fresh opens and rebuilds.

use super::*;
use noli_protocol::{InputKind, TurnEnd, TurnId};
use noli_ui_api::{ApprovalMode, PromptDelivery, WorkspaceKind};

fn decide_at(core: &Core, thread: &ThreadId, at: i64, event: DecidedEvent) {
    let mut conn = core.conn();
    let tx = conn.transaction().unwrap();
    let mut out = Collector::default();
    append_decided(&tx, &mut out, Some(thread), None, at, &event).unwrap();
    core.commit(tx, out, at).unwrap();
}

fn create_thread(core: &Core, name: &str) -> (ThreadId, BindingId) {
    let thread = ThreadId::new(name);
    decide_at(core, &thread, 1, DecidedEvent::ThreadCreated {
        project_id: None,
        title: name.into(),
        workspace: Workspace {
            kind: WorkspaceKind::Temporary,
            path: "/tmp/activity-regression".into(),
            branch: None,
            base: None,
        },
        settings: ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AgentDefault, model: None,
        thinking: None,
        profile: None, },
    });
    let binding = BindingId::new(format!("{name}-binding"));
    decide_at(core, &thread, 2, DecidedEvent::BindingActivated {
        binding_id: binding.clone(),
        session: NativeSessionId::new(format!("{name}-session")),
        handle: ResumeHandle(serde_json::json!({})),
        parent: None,
        branched_from: None,
    });
    (thread, binding)
}

fn submit(core: &Core, thread: &ThreadId, binding: &BindingId, id: &str, at: i64, delivery: PromptDelivery) -> TurnId {
    let turn = TurnId::new(id);
    decide_at(core, thread, at, DecidedEvent::TurnSubmitted {
        turn_id: turn.clone(),
        binding_id: binding.clone(),
        text: id.into(),
        images: vec![],
        delivery,
        context_source: None,
        origin: None,
    });
    turn
}

fn fail(core: &Core, thread: &ThreadId, turn: &TurnId) {
    core.decide(thread, &[DecidedEvent::TurnFailed {
        turn_id: turn.clone(),
        error: "regression failure".into(),
    }]).unwrap();
}

fn observe(core: &Core, thread: &ThreadId, binding: &BindingId, generation: Option<i64>, event: AgentEvent) {
    core.record_observed(thread, &[ObservedEvent {
        binding_id: binding.clone(), generation, event,
    }]).unwrap();
}

fn request(core: &Core, thread: &ThreadId, binding: &BindingId, name: &str, generation: i64) -> NativeRequestId {
    let request = NativeRequestId::new(name);
    observe(core, thread, binding, Some(generation), AgentEvent::InputRequested {
        request: request.clone(),
        title: name.into(),
        input: InputKind::Approval { tool: Some("test".into()), detail: "Approve test".into() },
        timeout_ms: None,
    });
    request
}

fn history(core: &Core, thread: &ThreadId, binding: &BindingId, id: &str, parent: Option<&str>, content: noli_protocol::EntryContent) {
    observe(core, thread, binding, Some(1), AgentEvent::HistoryAppended {
        entry: noli_protocol::HistoryEntry {
            id: noli_protocol::NativeEntryId::new(id),
            parent: parent.map(noli_protocol::NativeEntryId::new),
            timestamp_ms: None,
            content,
        },
    });
}

fn assistant(aborted: bool) -> noli_protocol::EntryContent {
    noli_protocol::EntryContent::AssistantMessage {
        blocks: vec![noli_protocol::ContentBlock::Text { text: "Late output".into() }],
        model: None, response_id: None,
        stop: aborted.then_some(noli_protocol::StopReason::Aborted),
        error: None, usage: None,
    }
}

fn assert_owner(core: &Core, thread: &ThreadId, item: &str, turn: Option<&TurnId>) {
    let item = core.timeline_item(thread, item).unwrap().unwrap();
    assert_eq!(item.turn_id.as_deref(), turn.map(TurnId::as_str), "{}", item.id);
}

#[test]
fn issue339_overlapping_ordinary_prompt_does_not_own_running_history_or_inputs() {
    for failed_b in [false, true] {
        let core = Core::open_in_memory().unwrap();
        let (thread, binding) = create_thread(&core, "overlap");
        let a = submit(&core, &thread, &binding, "a", 10, PromptDelivery::Prompt);
        observe(&core, &thread, &binding, Some(1), AgentEvent::TurnStarted { turn: Some(a.clone()) });
        history(&core, &thread, &binding, "a-echo", None, noli_protocol::EntryContent::UserMessage { text: "a".into(), images: 0 });
        let b = submit(&core, &thread, &binding, "b", 20, PromptDelivery::Prompt);
        if failed_b { fail(&core, &thread, &b); }
        history(&core, &thread, &binding, "a-late", Some("a-echo"), assistant(false));
        request(&core, &thread, &binding, "a-input", 1);
        assert_owner(&core, &thread, "entry:overlap-binding:a-late", Some(&a));
        assert_owner(&core, &thread, "input:a-input", Some(&a));
        let before = core.snapshot(&thread).unwrap().1;
        core.rebuild_projections().unwrap();
        assert_eq!(core.snapshot(&thread).unwrap().1, before);
    }
}

#[test]
fn issue339_failed_undelivered_prompts_leave_imported_history_unowned() {
    let core = Core::open_in_memory().unwrap();
    let (thread, binding) = create_thread(&core, "undelivered");
    for (id, at) in [("a", 10), ("b", 20)] {
        let turn = submit(&core, &thread, &binding, id, at, PromptDelivery::Prompt);
        fail(&core, &thread, &turn);
    }
    history(&core, &thread, &binding, "imported-user", None, noli_protocol::EntryContent::UserMessage { text: "b".into(), images: 0 });
    history(&core, &thread, &binding, "imported-answer", Some("imported-user"), assistant(false));
    assert_owner(&core, &thread, "entry:undelivered-binding:imported-user", None);
    assert_owner(&core, &thread, "entry:undelivered-binding:imported-answer", None);
    let before = core.snapshot(&thread).unwrap().1;
    core.rebuild_projections().unwrap();
    assert_eq!(core.snapshot(&thread).unwrap().1, before);
}

#[test]
fn issue339_new_live_input_precedes_echo_and_old_abort_stays_with_old_history() {
    let core = Core::open_in_memory().unwrap();
    let (thread, binding) = create_thread(&core, "late-abort");
    let a = submit(&core, &thread, &binding, "a", 10, PromptDelivery::Prompt);
    observe(&core, &thread, &binding, Some(1), AgentEvent::TurnStarted { turn: Some(a.clone()) });
    history(&core, &thread, &binding, "a-echo", None, noli_protocol::EntryContent::UserMessage { text: "a".into(), images: 0 });
    let b = submit(&core, &thread, &binding, "b", 20, PromptDelivery::Prompt);
    observe(&core, &thread, &binding, Some(1), AgentEvent::TurnStarted { turn: Some(b.clone()) });
    // B's correlated native acknowledgement precedes the asynchronous history fetch.
    request(&core, &thread, &binding, "b-before-echo", 1);
    assert_owner(&core, &thread, "input:b-before-echo", Some(&b));
    observe(&core, &thread, &binding, Some(1), AgentEvent::TurnEnded { turn: Some(a.clone()), end: TurnEnd::Interrupted, error: None });
    history(&core, &thread, &binding, "a-abort", Some("a-echo"), assistant(true));
    assert_owner(&core, &thread, "entry:late-abort-binding:a-abort", Some(&a));
    request(&core, &thread, &binding, "b-after-old-end", 1);
    assert_owner(&core, &thread, "input:b-after-old-end", Some(&b));
    history(&core, &thread, &binding, "b-echo", Some("a-abort"), noli_protocol::EntryContent::UserMessage { text: "b".into(), images: 0 });
    history(&core, &thread, &binding, "b-answer", Some("b-echo"), assistant(false));
    assert_owner(&core, &thread, "entry:late-abort-binding:b-answer", Some(&b));
    observe(&core, &thread, &binding, Some(1), AgentEvent::InputResolved { request: NativeRequestId::new("b-before-echo") });
    assert_owner(&core, &thread, "input:b-before-echo", Some(&b));
    request(&core, &thread, &binding, "new-process-input", 2);
    assert_owner(&core, &thread, "input:new-process-input", None);
    observe(&core, &thread, &binding, Some(1), AgentEvent::TurnEnded { turn: Some(b.clone()), end: TurnEnd::Completed, error: None });
    request(&core, &thread, &binding, "after-b-end", 1);
    assert_owner(&core, &thread, "input:after-b-end", None);
    let before = core.snapshot(&thread).unwrap().1;
    core.rebuild_projections().unwrap();
    assert_eq!(core.snapshot(&thread).unwrap().1, before);
}

fn assert_unknown(core: &Core, thread: &ThreadId) {
    for result in [core.has_live_inputs(thread), core.last_turn_failed(thread), core.has_dispatchable_accepted_prompt(thread)] {
        assert!(matches!(&result, Err(CoreError::UnknownThread(id)) if id == thread.as_str()), "{result:?}");
    }
}

fn latest_prompt_regressions(core: &Core) {
    let (thread, binding) = create_thread(core, "ordering");
    assert!(!core.last_turn_failed(&thread).unwrap());
    let first = submit(core, &thread, &binding, "first", 10, PromptDelivery::Prompt);
    fail(core, &thread, &first);
    assert!(core.last_turn_failed(&thread).unwrap());

    // Insertion order alone is not recency: a later inserted, older prompt loses.
    let older = submit(core, &thread, &binding, "older", 9, PromptDelivery::Prompt);
    observe(core, &thread, &binding, None, AgentEvent::TurnEnded {
        turn: Some(older), end: TurnEnd::Completed, error: None,
    });
    assert!(core.last_turn_failed(&thread).unwrap());

    // A same-timestamp prompt must win by rowid, not turn ID or state.
    let tied = submit(core, &thread, &binding, "aaa-tied", 10, PromptDelivery::Prompt);
    assert!(!core.last_turn_failed(&thread).unwrap(), "pending tied prompt is latest");
    observe(core, &thread, &binding, None, AgentEvent::TurnEnded {
        turn: Some(tied.clone()), end: TurnEnd::Completed, error: None,
    });
    assert!(!core.last_turn_failed(&thread).unwrap());
    fail(core, &thread, &tied);
    assert!(core.last_turn_failed(&thread).unwrap());

    for (id, delivery) in [("steer", PromptDelivery::Steer), ("follow-up", PromptDelivery::FollowUp)] {
        let auxiliary = submit(core, &thread, &binding, id, 20, delivery);
        observe(core, &thread, &binding, None, AgentEvent::TurnEnded {
            turn: Some(auxiliary), end: TurnEnd::Completed, error: None,
        });
        assert!(core.last_turn_failed(&thread).unwrap(), "newer non-prompt must not mask failure");
    }
    let latest = submit(core, &thread, &binding, "latest", 30, PromptDelivery::Prompt);
    observe(core, &thread, &binding, None, AgentEvent::TurnEnded {
        turn: Some(latest), end: TurnEnd::Completed, error: None,
    });
    assert!(!core.last_turn_failed(&thread).unwrap(), "latest completed prompt masks older failure");
    let failed_steer = submit(core, &thread, &binding, "failed-steer", 40, PromptDelivery::Steer);
    fail(core, &thread, &failed_steer);
    assert!(!core.last_turn_failed(&thread).unwrap(), "failed steer is not a failed prompt");

    let (other, other_binding) = create_thread(core, "other-ordering");
    let other_turn = submit(core, &other, &other_binding, "other-failed", 50, PromptDelivery::Prompt);
    fail(core, &other, &other_turn);
    assert!(!core.last_turn_failed(&thread).unwrap(), "failure is scoped to its thread");
}

fn input_lifecycle_regressions(core: &Core) {
    let (thread, binding) = create_thread(core, "inputs");
    assert!(!core.has_live_inputs(&thread).unwrap());
    let answered = request(core, &thread, &binding, "answered", 1);
    assert!(core.has_live_inputs(&thread).unwrap());
    core.decide(&thread, &[DecidedEvent::InputAnswered {
        binding_id: binding.clone(), request_id: answered.clone(), answer: "yes".into(),
    }]).unwrap();
    assert!(!core.has_live_inputs(&thread).unwrap());
    assert!(core.live_input(&thread, &answered).unwrap().is_none());

    let cancelled = request(core, &thread, &binding, "cancelled", 1);
    observe(core, &thread, &binding, Some(1), AgentEvent::InputCancelled { request: cancelled.clone() });
    assert!(!core.has_live_inputs(&thread).unwrap());
    assert!(core.live_input(&thread, &cancelled).unwrap().is_none());

    let resolved = request(core, &thread, &binding, "resolved", 1);
    observe(core, &thread, &binding, Some(1), AgentEvent::InputResolved { request: resolved });
    assert!(!core.has_live_inputs(&thread).unwrap());

    let expired = request(core, &thread, &binding, "expired", 1);
    let surviving = request(core, &thread, &binding, "surviving", 2);
    core.decide(&thread, &[DecidedEvent::InputExpired {
        binding_id: binding.clone(), generation: Some(1),
    }]).unwrap();
    assert!(core.live_input(&thread, &expired).unwrap().is_none());
    assert!(core.has_live_inputs(&thread).unwrap(), "expiry is generation-scoped");
    assert!(core.live_input(&thread, &surviving).unwrap().is_some());
    core.decide(&thread, &[DecidedEvent::InputExpired {
        binding_id: binding.clone(), generation: None,
    }]).unwrap();
    assert!(!core.has_live_inputs(&thread).unwrap(), "answered/cancelled/expired rows are not live");

    let (other, other_binding) = create_thread(core, "other-inputs");
    request(core, &other, &other_binding, "other-live", 3);
    assert!(!core.has_live_inputs(&thread).unwrap(), "live inputs are thread-scoped");
    let recovered = request(core, &thread, &binding, "recovered", 4);
    assert!(core.has_live_inputs(&thread).unwrap());
    core.recover().unwrap();
    assert!(!core.has_live_inputs(&thread).unwrap());
    assert!(!core.has_live_inputs(&other).unwrap());
    assert!(core.live_input(&thread, &recovered).unwrap().is_none());
    core.recover().unwrap();
    assert!(!core.has_live_inputs(&thread).unwrap(), "recovery is repeatable");
    request(core, &thread, &binding, "after-recovery", 5);
    assert!(core.has_live_inputs(&thread).unwrap(), "new requests after recovery remain visible");
}

fn deletion_regressions(core: &Core) {
    let missing = ThreadId::new("missing");
    assert_unknown(core, &missing);
    assert!(!core.thread_deleted(&missing).unwrap());
    let (thread, binding) = create_thread(core, "deleted");
    assert!(!core.thread_deleted(&thread).unwrap());
    let turn = submit(core, &thread, &binding, "deleted-failure", 10, PromptDelivery::Prompt);
    fail(core, &thread, &turn);
    request(core, &thread, &binding, "deleted-live", 1);
    assert!(core.has_live_inputs(&thread).unwrap());
    assert!(core.last_turn_failed(&thread).unwrap());
    core.decide(&thread, &[DecidedEvent::ThreadArchived]).unwrap();
    assert!(core.has_live_inputs(&thread).unwrap(), "archived threads remain queryable");
    assert!(core.last_turn_failed(&thread).unwrap());
    assert!(!core.thread_deleted(&thread).unwrap());
    core.decide(&thread, &[DecidedEvent::ThreadDeleted]).unwrap();
    assert!(core.thread_deleted(&thread).unwrap());
    assert_unknown(core, &thread);
}

fn assert_activity_plans(core: &Core) {
    // Activity statements and EXISTS subqueries, with bound parameters.
    // Assert the planner's access shape, not a particular index name or wording.
    let conn = core.conn();
    for sql in [
        "SELECT 1 FROM input_requests WHERE thread_id = ?1 AND state = 'live' LIMIT 1",
        "SELECT state FROM turns WHERE thread_id = ?1 AND delivery = 'prompt' ORDER BY created_ms DESC, rowid DESC LIMIT 1",
        "SELECT deleted_ms IS NOT NULL FROM threads WHERE id = ?1",
        "SELECT 1 FROM threads WHERE id = ?1 AND deleted_ms IS NULL",
        "SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND is_prompt=1 AND held=0",
        "SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND held=1",
        "SELECT 1 FROM operations WHERE thread_id=?1 AND state='pending' AND held=1",
    ] {
        let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let details = statement.query_map(["ordering"], |row| row.get::<_, String>(3)).unwrap()
            .collect::<Result<Vec<_>, _>>().unwrap();
        assert!(details.iter().any(|detail| detail.contains("SEARCH")), "{sql}: {details:?}");
        assert!(details.iter().all(|detail| !detail.contains("SCAN") && !detail.contains("TEMP B-TREE")), "{sql}: {details:?}");
    }
}

fn exercise_activity(core: &Core) {
    latest_prompt_regressions(core);
    input_lifecycle_regressions(core);
    deletion_regressions(core);
    assert_activity_plans(core);
}

#[test]
fn fresh_database_activity_semantics_and_indexed_plans() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(&dir.path().join("fresh.db")).unwrap();
    assert_eq!(migrate::user_version(&core.conn()).unwrap(), migrate::SCHEMA_VERSION);
    exercise_activity(&core);
}

#[test]
fn accepted_prompt_activity_reads_only_indexed_predicate_inputs() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    let core = Core::open_in_memory().unwrap();
    let (ready, _) = create_thread(&core, "accepted-ready");
    let (held, _) = create_thread(&core, "accepted-held");
    core.conn().execute_batch(
        "INSERT INTO accepted_effects(id,thread_id,payload,is_prompt,held,created_ms) VALUES
         ('ready','accepted-ready','{}',1,0,1),
         ('held-prompt','accepted-held','{}',1,0,1),
         ('held-barrier','accepted-held','{}',0,1,2);",
    ).unwrap();
    let changes = core.conn().total_changes();
    core.conn().authorizer(Some(|context: AuthContext<'_>| match context.action {
        AuthAction::Select => Authorization::Allow,
        AuthAction::Read { table_name: "threads", column_name: "id" | "deleted_ms" }
        | AuthAction::Read { table_name: "accepted_effects", column_name: "thread_id" | "is_prompt" | "held" }
        | AuthAction::Read { table_name: "operations", column_name: "thread_id" | "state" | "held" } => Authorization::Allow,
        _ => Authorization::Deny,
    })).unwrap();
    // Positive control: the policy really forbids a full summary/payload read.
    assert!(core.thread(&ready).is_err());
    for _ in 0..10 {
        assert!(core.has_dispatchable_accepted_prompt(&ready).unwrap());
        assert!(!core.has_dispatchable_accepted_prompt(&held).unwrap());
    }
    assert!(matches!(core.has_dispatchable_accepted_prompt(&ThreadId::new("missing")), Err(CoreError::UnknownThread(_))));
    assert_eq!(core.conn().total_changes(), changes, "activity probes never write");
    core.conn().authorizer(None::<fn(AuthContext<'_>) -> Authorization>).unwrap();
}

#[test]
fn accepted_executor_guards_do_not_read_thread_summaries() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    let core = Core::open_in_memory().unwrap();
    let (ready, _) = create_thread(&core, "executor-ready");
    let (held, _) = create_thread(&core, "executor-held");
    let (deleted, _) = create_thread(&core, "executor-deleted");
    core.decide(&ready, &[DecidedEvent::ThreadArchived]).unwrap();
    core.decide(&deleted, &[DecidedEvent::ThreadDeleted]).unwrap();
    core.conn().execute_batch(
        "INSERT INTO accepted_effects(id,thread_id,payload,is_prompt,held,created_ms) VALUES
         ('ready','executor-ready','{}',1,0,1),
         ('held-prompt','executor-held','{}',1,0,1),
         ('held-barrier','executor-held','{}',0,1,2);",
    ).unwrap();
    // The central existence guard remains an indexed, deleted-aware lookup.
    assert_activity_plans(&core);
    let changes = core.conn().total_changes();
    core.conn().authorizer(Some(|context: AuthContext<'_>| match context.action {
        AuthAction::Select => Authorization::Allow,
        AuthAction::Read { table_name: "threads", column_name: "id" | "deleted_ms" }
        | AuthAction::Read { table_name: "accepted_effects" | "operations", .. } => Authorization::Allow,
        _ => Authorization::Deny,
    })).unwrap();
    // Positive control: even the first summary query must be rejected.
    assert!(core.thread(&ready).is_err());
    for _ in 0..10 {
        assert_eq!(core.next_accepted_effect(&ready).unwrap(), Some(("ready".into(), serde_json::json!({}))));
        assert_eq!(core.accepted_effects(&ready).unwrap(), vec![("ready".into(), serde_json::json!({}))]);
        assert!(core.has_accepted_prompt(&ready).unwrap(), "archived threads remain queryable");
        assert!(!core.accepted_effect_held(&ready, "ready").unwrap());
        assert!(core.pending_operations(&ready).unwrap().is_empty());
        assert!(core.next_accepted_effect(&held).unwrap().is_none());
        assert!(core.accepted_effect_held(&held, "held-barrier").unwrap());
    }
    for thread in [ThreadId::new("missing"), deleted] {
        for result in [
            core.next_accepted_effect(&thread).map(|_| ()),
            core.accepted_effects(&thread).map(|_| ()),
            core.has_accepted_prompt(&thread).map(|_| ()),
            core.accepted_effect_held(&thread, "ready").map(|_| ()),
            core.pending_operations(&thread).map(|_| ()),
        ] {
            assert!(matches!(&result, Err(CoreError::UnknownThread(id)) if id == thread.as_str()), "{result:?}");
        }
    }
    assert_eq!(core.conn().total_changes(), changes, "executor reads never write");
    core.conn().authorizer(None::<fn(AuthContext<'_>) -> Authorization>).unwrap();
}

#[test]
fn timeline_item_reads_no_summary_and_hides_deleted_threads() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    let core = Core::open_in_memory().unwrap();
    let (thread, binding) = create_thread(&core, "item-ready");
    submit(&core, &thread, &binding, "item-prompt", 10, PromptDelivery::Prompt);
    core.decide(&thread, &[DecidedEvent::ThreadArchived]).unwrap();
    let expected = core.timeline_item(&thread, "turn:item-prompt").unwrap().unwrap();
    let (deleted, binding) = create_thread(&core, "item-deleted");
    submit(&core, &deleted, &binding, "deleted-prompt", 10, PromptDelivery::Prompt);
    core.decide(&deleted, &[DecidedEvent::ThreadDeleted]).unwrap();
    let changes = core.conn().total_changes();
    core.conn().authorizer(Some(|context: AuthContext<'_>| match context.action {
        AuthAction::Select => Authorization::Allow,
        AuthAction::Read { table_name: "threads", column_name: "id" | "deleted_ms" }
        | AuthAction::Read { table_name: "timeline", .. } => Authorization::Allow,
        _ => Authorization::Deny,
    })).unwrap();
    assert!(core.thread(&thread).is_err(), "positive control rejects summary reads");
    assert_eq!(core.timeline_item(&thread, "turn:item-prompt").unwrap(), Some(expected));
    assert!(core.timeline_item(&thread, "missing").unwrap().is_none());
    assert!(load_item(&core.conn(), &deleted, "turn:deleted-prompt").unwrap().is_some(), "deleted history is retained");
    assert!(core.timeline_item(&deleted, "turn:deleted-prompt").unwrap().is_none());
    assert!(core.timeline_item(&ThreadId::new("missing"), "turn:item-prompt").unwrap().is_none());
    assert_eq!(core.conn().total_changes(), changes);
    core.conn().authorizer(None::<fn(AuthContext<'_>) -> Authorization>).unwrap();
}

#[test]
fn touch_thread_validates_existence_before_building_commit_summary() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

    let core = Core::open_in_memory().unwrap();
    let (thread, _) = create_thread(&core, "touch-ready");
    core.decide(&thread, &[DecidedEvent::ThreadArchived]).unwrap();
    let before = core.thread(&thread).unwrap();
    let head = core.head().unwrap();
    let (deleted, _) = create_thread(&core, "touch-deleted");
    core.decide(&deleted, &[DecidedEvent::ThreadDeleted]).unwrap();
    let journal_started = Arc::new(AtomicBool::new(false));
    let observed = journal_started.clone();
    core.conn().authorizer(Some(move |context: AuthContext<'_>| match context.action {
        AuthAction::Insert { table_name: "journal" } => {
            observed.store(true, Ordering::Relaxed);
            Authorization::Allow
        },
        AuthAction::Read { table_name: "threads", column_name }
            if column_name != "id" && column_name != "deleted_ms" && !observed.load(Ordering::Relaxed) => Authorization::Deny,
        _ => Authorization::Allow,
    })).unwrap();
    // The published commit still needs a summary, but validation must not.
    assert!(core.thread(&thread).is_err(), "positive control rejects a premature summary");
    for missing in [ThreadId::new("missing"), deleted] {
        assert!(matches!(core.touch_thread(&missing), Err(CoreError::UnknownThread(id)) if id == missing.as_str()));
    }
    assert!(!journal_started.load(Ordering::Relaxed), "invalid threads never reach publication");
    assert!(core.touch_thread(&thread).unwrap() > head);
    assert!(journal_started.load(Ordering::Relaxed));
    assert_eq!(core.thread(&thread).unwrap(), before, "touch publishes activity without changing the durable summary/revision");
    core.conn().authorizer(None::<fn(AuthContext<'_>) -> Authorization>).unwrap();
}

#[test]
fn repeated_summary_and_item_reads_reuse_prepared_statements() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    let core = Core::open_in_memory().unwrap();
    let (thread, binding) = create_thread(&core, "cached-ready");
    submit(&core, &thread, &binding, "cached-prompt", 10, PromptDelivery::Prompt);
    let (draft, _) = create_thread(&core, "cached-draft");
    let expected = core.thread(&thread).unwrap();
    let expected_draft = core.thread(&draft).unwrap();
    let expected_item = core.timeline_item(&thread, "turn:cached-prompt").unwrap();
    let prepares = Arc::new(AtomicUsize::new(0));
    let observed = prepares.clone();
    // Installing the authorizer expires old statements. Count compilation,
    // not execution, then retain the exact returned summaries and item.
    core.conn().authorizer(Some(move |context: AuthContext<'_>| {
        if matches!(context.action, AuthAction::Select) { observed.fetch_add(1, Ordering::Relaxed); }
        Authorization::Allow
    })).unwrap();
    for _ in 0..2 {
        assert_eq!(core.thread(&thread).unwrap(), expected);
        assert_eq!(core.thread(&draft).unwrap(), expected_draft);
        assert_eq!(core.timeline_item(&thread, "turn:cached-prompt").unwrap(), expected_item);
    }
    let warmed = prepares.load(Ordering::Relaxed);
    assert!(warmed > 0, "positive control observes SQL preparation");
    for _ in 0..10 {
        assert_eq!(core.thread(&thread).unwrap(), expected);
        assert_eq!(core.thread(&draft).unwrap(), expected_draft);
        assert_eq!(core.timeline_item(&thread, "turn:cached-prompt").unwrap(), expected_item);
    }
    assert_eq!(prepares.load(Ordering::Relaxed), warmed, "stable reads must not compile SQL again");
    core.conn().authorizer(None::<fn(AuthContext<'_>) -> Authorization>).unwrap();
}
