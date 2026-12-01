#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use noli_core::{
    BindingId, CommandId, Core, CoreError, Cursor, DecidedEvent, EventBody, JournalEntry,
    JournalFilter, NewOperation, ThreadId,
};
use noli_protocol::{ImageAttachment, NativeSessionId, Operation, ResumeHandle, TurnId};
use noli_ui_api::{
    ApprovalMode, MessageQueue, PromptDelivery, QueueHold, QueuedMessage, ThreadSettings,
    Workspace, WorkspaceKind,
};
use parking_lot::Mutex;

fn apply(core: &Core, thread: &ThreadId, events: Vec<DecidedEvent>) {
    core.apply(Some(thread), &CommandId::generate(), events, vec![]).unwrap();
}

fn create(core: &Core, id: &str) -> (ThreadId, BindingId) {
    let thread = ThreadId::new(id);
    let binding = BindingId::new(format!("{id}-binding"));
    apply(core, &thread, vec![DecidedEvent::ThreadCreated {
        project_id: None,
        title: id.into(),
        workspace: Workspace {
            kind: WorkspaceKind::Temporary, path: format!("/tmp/{id}"), branch: None, base: None,
        },
        settings: ThreadSettings {
            prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AgentDefault,
            model: None, thinking: None, profile: None,
        },
    }, DecidedEvent::BindingActivated {
        binding_id: binding.clone(), session: NativeSessionId::new(binding.as_str()),
        handle: ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
    }]);
    (thread, binding)
}

fn message(id: &str) -> QueuedMessage {
    QueuedMessage {
        id: id.into(), text: format!("text {id}"), context_source: Some(format!("source {id}")),
        images: vec![ImageAttachment {
            name: format!("{id}.png"), mime_type: "image/png".into(), data: "aW1hZ2U=".into(),
        }], created_ms: 10, updated_ms: 10,
    }
}

fn add(core: &Core, thread: &ThreadId, id: &str) {
    apply(core, thread, vec![DecidedEvent::QueuedMessageAdded { message: message(id) }]);
}

fn ids(queue: &MessageQueue) -> Vec<&str> {
    queue.items.iter().map(|item| item.id.as_str()).collect()
}

fn assert_rebuild(core: &Core, thread: &ThreadId) {
    let queue = core.message_queue(thread).unwrap();
    let state = core.thread(thread).unwrap().state;
    let head = core.head().unwrap();
    let journal = core.journal_after(Cursor(0), JournalFilter::Thread(thread), 1000).unwrap();
    core.rebuild_projections().unwrap();
    assert_eq!(core.message_queue(thread).unwrap(), queue);
    assert_eq!(core.thread(thread).unwrap().state, state);
    assert_eq!(core.head().unwrap(), head);
    assert_eq!(core.journal_after(Cursor(0), JournalFilter::Thread(thread), 1000).unwrap(), journal);
}

#[test]
fn queue_edits_moves_removes_and_rebuilds_in_start_order() {
    let core = Core::open_in_memory().unwrap();
    let (thread, _) = create(&core, "order");
    assert_eq!(core.thread(&thread).unwrap().state, noli_ui_api::ThreadState::Draft);
    assert_eq!(core.message_queue(&thread).unwrap(), MessageQueue::default());
    for id in ["a", "b", "c"] { add(&core, &thread, id); }
    assert_eq!(core.thread(&thread).unwrap().state, noli_ui_api::ThreadState::Active);
    apply(&core, &thread, vec![DecidedEvent::QueuedMessageEdited {
        id: "b".into(), text: "edited".into(), context_source: None, images: vec![],
    }]);
    let edited_at = core.thread_events(&thread).unwrap().last().unwrap().created_ms;
    let queue = core.message_queue(&thread).unwrap();
    assert_eq!(ids(&queue), ["a", "b", "c"]);
    let mut edited = message("b");
    edited.text = "edited".into();
    edited.context_source = None;
    edited.images.clear();
    edited.updated_ms = edited_at;
    assert_eq!(queue.items[1], edited);
    for (id, before, expected) in [
        ("c", Some("a"), vec!["c", "a", "b"]),
        ("c", Some("b"), vec!["a", "c", "b"]),
        ("a", None, vec!["c", "b", "a"]),
        ("a", Some("c"), vec!["a", "c", "b"]),
    ] {
        apply(&core, &thread, vec![DecidedEvent::QueuedMessageMoved {
            id: id.into(), before_id: before.map(str::to_owned),
        }]);
        assert_eq!(ids(&core.message_queue(&thread).unwrap()), expected);
        assert_rebuild(&core, &thread);
    }
    let head = core.head().unwrap();
    apply(&core, &thread, vec![DecidedEvent::QueuedMessageMoved {
        id: "c".into(), before_id: Some("c".into()),
    }]);
    assert_eq!(core.head().unwrap(), head);
    apply(&core, &thread, vec![DecidedEvent::QueuedMessageRemoved { id: "c".into() }]);
    let queue = core.message_queue(&thread).unwrap();
    assert_eq!(ids(&queue), ["a", "b"]);
    assert_eq!(queue.items[1], edited);
    assert_rebuild(&core, &thread);
}

#[test]
fn queue_journal_keeps_commit_state_and_filters_thread_streams() {
    let core = Core::open_in_memory().unwrap();
    let (thread, _) = create(&core, "journal");
    let before = core.head().unwrap();
    let published = Arc::new(Mutex::new(Vec::new()));
    let hook = published.clone();
    core.set_journal_hook(Arc::new(move |entries| hook.lock().extend_from_slice(entries)));
    add(&core, &thread, "a");
    let first = core.message_queue(&thread).unwrap();
    add(&core, &thread, "b");
    let second = core.message_queue(&thread).unwrap();
    let entries = core.journal_after(before, JournalFilter::Thread(&thread), 100).unwrap();
    assert_eq!(entries, *published.lock());
    let queues: Vec<_> = entries.iter().filter_map(|entry| match entry {
        JournalEntry::Queued { queue, .. } => Some(queue.clone()),
        _ => None,
    }).collect();
    assert_eq!(queues, [first, second]);
    assert!(entries.windows(2).all(|pair| pair[0].position() < pair[1].position()));
    assert!(entries.iter().all(|entry| entry.thread_id() == Some(&thread)));
    assert_eq!(core.count_after(before, JournalFilter::Thread(&thread)).unwrap(), entries.len() as u64);
    assert!(core.journal_after(before, JournalFilter::Shell, 100).unwrap().iter()
        .all(|entry| !matches!(entry, JournalEntry::Queued { .. })));
    assert_rebuild(&core, &thread);
}

#[test]
fn queue_unknown_targets_roll_back_the_entire_command() {
    let core = Core::open_in_memory().unwrap();
    let (thread, _) = create(&core, "gone");
    add(&core, &thread, "a");
    for event in [
        DecidedEvent::QueuedMessageEdited { id: "missing".into(), text: "x".into(), context_source: None, images: vec![] },
        DecidedEvent::QueuedMessageMoved { id: "missing".into(), before_id: None },
        DecidedEvent::QueuedMessageMoved { id: "a".into(), before_id: Some("missing".into()) },
        DecidedEvent::QueuedMessageMoved { id: "missing".into(), before_id: Some("missing".into()) },
        DecidedEvent::QueuedMessageRemoved { id: "missing".into() },
    ] {
        let queue = core.message_queue(&thread).unwrap();
        let events = core.thread_events(&thread).unwrap();
        let head = core.head().unwrap();
        let error = core.apply(Some(&thread), &CommandId::generate(), vec![
            DecidedEvent::QueuedMessageAdded { message: message("rollback") }, event,
        ], vec![]).unwrap_err();
        assert!(matches!(error, CoreError::Conflict { code, .. } if code == "queued.gone"));
        assert_eq!(core.message_queue(&thread).unwrap(), queue);
        assert_eq!(core.thread_events(&thread).unwrap(), events);
        assert_eq!(core.head().unwrap(), head);
    }
}

#[test]
fn queue_holds_resume_and_clear_when_the_last_item_is_removed_or_started() {
    let core = Core::open_in_memory().unwrap();
    let (thread, binding) = create(&core, "hold");
    for reason in [QueueHold::Restarted, QueueHold::Stopped, QueueHold::Failed] {
        let head = core.head().unwrap();
        apply(&core, &thread, vec![DecidedEvent::MessageQueueHeld { reason }]);
        assert_eq!(core.head().unwrap(), head);
        let queued_id = format!("held-{reason:?}");
        add(&core, &thread, &queued_id);
        apply(&core, &thread, vec![DecidedEvent::MessageQueueHeld { reason }]);
        assert_eq!(core.message_queue(&thread).unwrap().held, Some(reason));
        assert_rebuild(&core, &thread);
        apply(&core, &thread, vec![DecidedEvent::MessageQueueResumed]);
        assert_eq!(core.message_queue(&thread).unwrap().held, None);
        apply(&core, &thread, vec![DecidedEvent::MessageQueueHeld { reason }]);
        apply(&core, &thread, vec![DecidedEvent::QueuedMessageRemoved { id: queued_id }]);
        let empty = core.message_queue(&thread).unwrap();
        assert!(empty.items.is_empty() && empty.held.is_none());
        assert_rebuild(&core, &thread);
    }
    add(&core, &thread, "start");
    apply(&core, &thread, vec![DecidedEvent::MessageQueueHeld { reason: QueueHold::Stopped }]);
    let turn_id = TurnId::new("queued-turn");
    let started = DecidedEvent::QueuedMessageStarted { id: "start".into(), turn_id: turn_id.clone() };
    assert!(core.apply(Some(&thread), &CommandId::generate(), vec![started.clone()], vec![]).is_err());
    assert_eq!(ids(&core.message_queue(&thread).unwrap()), ["start"]);
    apply(&core, &thread, vec![started, DecidedEvent::TurnSubmitted {
        turn_id, binding_id: binding, text: message("start").text, images: message("start").images,
        delivery: PromptDelivery::Prompt, context_source: message("start").context_source, origin: None,
    }]);
    let empty = core.message_queue(&thread).unwrap();
    assert!(empty.items.is_empty() && empty.held.is_none());
    assert_rebuild(&core, &thread);
}

#[test]
fn queue_recovery_holds_only_unheld_nonempty_queues_durably() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.db");
    let core = Core::open(&path).unwrap();
    let (thread, _) = create(&core, "restart");
    let (stopped, _) = create(&core, "stopped");
    let (empty, _) = create(&core, "empty");
    add(&core, &thread, "a");
    add(&core, &stopped, "b");
    apply(&core, &stopped, vec![DecidedEvent::MessageQueueHeld { reason: QueueHold::Stopped }]);
    drop(core);
    let core = Core::open(&path).unwrap();
    let before = core.head().unwrap();
    core.recover().unwrap();
    assert_eq!(core.message_queue(&thread).unwrap().held, Some(QueueHold::Restarted));
    assert_eq!(core.message_queue(&stopped).unwrap().held, Some(QueueHold::Stopped));
    assert_eq!(core.message_queue(&empty).unwrap(), MessageQueue::default());
    let entries = core.journal_after(before, JournalFilter::All, 100).unwrap();
    assert!(entries.iter().any(|entry| matches!(entry,
        JournalEntry::Queued { thread_id, queue, .. }
        if thread_id == &thread && queue.held == Some(QueueHold::Restarted)
    )));
    assert!(matches!(core.thread_events(&thread).unwrap().last().unwrap().body,
        EventBody::Decided(DecidedEvent::MessageQueueHeld { reason: QueueHold::Restarted })));
    let head = core.head().unwrap();
    core.recover().unwrap();
    assert_eq!(core.head().unwrap(), head);
    assert_rebuild(&core, &thread);
    assert_rebuild(&core, &stopped);
    drop(core);
    let core = Core::open(&path).unwrap();
    assert_eq!(core.message_queue(&thread).unwrap().held, Some(QueueHold::Restarted));
}

#[test]
fn queue_survives_binding_changes_and_thread_deletion_cleans_projection() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.db");
    let core = Core::open(&path).unwrap();
    let (thread, _) = create(&core, "deleted");
    let (other, _) = create(&core, "other");
    add(&core, &thread, "a");
    add(&core, &other, "b");
    let queue = core.message_queue(&thread).unwrap();
    apply(&core, &thread, vec![DecidedEvent::BindingActivated {
        binding_id: BindingId::new("replacement"), session: NativeSessionId::new("replacement"),
        handle: ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
    }]);
    assert_eq!(core.message_queue(&thread).unwrap(), queue);
    let before = core.head().unwrap();
    apply(&core, &thread, vec![DecidedEvent::ThreadDeleted]);
    assert!(matches!(core.message_queue(&thread), Err(CoreError::UnknownThread(_))));
    assert!(core.journal_after(before, JournalFilter::Thread(&thread), 100).unwrap().iter()
        .any(|entry| matches!(entry, JournalEntry::Queued { queue, .. } if queue == &MessageQueue::default())));
    core.rebuild_projections().unwrap();
    assert_eq!(ids(&core.message_queue(&other).unwrap()), ["b"]);
    let conn = rusqlite::Connection::open(&path).unwrap();
    let count: i64 = conn.query_row("SELECT count(*) FROM message_queues WHERE thread_id = ?1", [thread.as_str()], |row| row.get(0)).unwrap();
    assert_eq!(count, 0);
    assert!(matches!(core.message_queue(&ThreadId::new("missing")), Err(CoreError::UnknownThread(_))));
}

#[test]
fn pending_prompt_operation_guard_ignores_other_operations_and_completed_sends() {
    let core = Core::open_in_memory().unwrap();
    let (thread, binding) = create(&core, "pending");
    let (other, _) = create(&core, "unrelated");
    assert!(!core.has_pending_prompt_operation(&thread).unwrap());
    core.apply(Some(&thread), &CommandId::generate(), vec![], vec![
        NewOperation::new(binding.clone(), Operation::Steer { text: "steer".into(), images: vec![] }),
    ]).unwrap();
    assert!(!core.has_pending_prompt_operation(&thread).unwrap());
    let operation = NewOperation::new(binding, Operation::Send {
        turn: TurnId::new("send"), text: "send".into(), images: vec![],
    });
    let id = operation.id.clone();
    core.apply(Some(&thread), &CommandId::generate(), vec![], vec![operation]).unwrap();
    assert!(core.has_pending_prompt_operation(&thread).unwrap());
    assert!(!core.has_pending_prompt_operation(&other).unwrap());
    core.mark_dispatch_started(&id, None).unwrap();
    assert!(core.has_pending_prompt_operation(&thread).unwrap());
    core.complete(&id, Ok(())).unwrap();
    assert!(!core.has_pending_prompt_operation(&thread).unwrap());
}

fn accept_prompt(core: &Core, thread: &ThreadId, id: &str, delivery: PromptDelivery) {
    apply(core, thread, vec![DecidedEvent::EffectAccepted {
        id: id.into(), payload: serde_json::json!({"test": true}),
        prompt: Some(noli_core::AcceptedPrompt { text: "identical text".into(), images: message(id).images, delivery }),
    }]);
}

/// The process generation that owns the binding while a prompt is admitted.
const LIVE_GENERATION: i64 = 1;
/// The process Resume starts after a restart.
const RESUMED_GENERATION: i64 = 2;

fn prompt_operation(id: &str, delivery: PromptDelivery) -> Operation {
    let turn = TurnId::new(id);
    match delivery {
        PromptDelivery::Prompt => Operation::Send { turn, text: "identical text".into(), images: message(id).images },
        PromptDelivery::Steer => Operation::Steer { text: "identical text".into(), images: message(id).images },
        PromptDelivery::FollowUp => Operation::FollowUp { text: "identical text".into(), images: message(id).images },
    }
}

/// Shaped like Runtime `send_locked`: the outbox operation is bound to the
/// live process generation that admitted it.
fn transfer_prompt(core: &Core, thread: &ThreadId, binding: &BindingId, id: &str, delivery: PromptDelivery) -> Result<noli_core::CommandOutcome, CoreError> {
    let turn = TurnId::new(id);
    let mut op = NewOperation::new(binding.clone(), prompt_operation(id, delivery));
    op.process_generation = Some(LIVE_GENERATION);
    op.turn_id = Some(turn.clone());
    core.apply(Some(thread), &CommandId::generate(), vec![
        DecidedEvent::TurnSubmitted { turn_id: turn, binding_id: binding.clone(), text: "identical text".into(), images: message(id).images, delivery, context_source: None, origin: None },
        DecidedEvent::EffectCompleted { id: id.into(), failed: false },
    ], vec![op])
}

#[test]
fn cancellation_and_outbox_transfer_are_atomic_for_duplicate_text_and_attachments() {
    use noli_ui_api::{PromptState, TimelineBody, TurnCancelStatus};
    for delivery in [PromptDelivery::Prompt, PromptDelivery::Steer, PromptDelivery::FollowUp] {
        let core = Core::open_in_memory().unwrap();
        let (thread, binding) = create(&core, "cancel");
        accept_prompt(&core, &thread, "cancel-this", delivery);
        accept_prompt(&core, &thread, "keep-this", delivery);
        assert_eq!(core.cancel_pending_turn(&thread, &TurnId::new("cancel-this")).unwrap().status, TurnCancelStatus::Cancelled);
        assert!(matches!(transfer_prompt(&core, &thread, &binding, "cancel-this", delivery), Err(CoreError::Conflict { code: "turn.cancelled", .. })));
        assert_eq!(core.accepted_effects(&thread).unwrap().iter().map(|row| row.0.as_str()).collect::<Vec<_>>(), ["keep-this"]);
        let sent = transfer_prompt(&core, &thread, &binding, "keep-this", delivery).unwrap();
        let item = core.timeline_item(&thread, "turn:keep-this").unwrap().unwrap();
        assert!(matches!(item.body, TimelineBody::Prompt { state: PromptState::Delivering, images, .. } if images == message("keep-this").images));
        assert_eq!(core.cancel_pending_turn(&thread, &TurnId::new("keep-this")).unwrap().status, TurnCancelStatus::Unknown);
        core.mark_dispatch_started(&sent.operations[0], Some(LIVE_GENERATION)).unwrap();
        core.complete(&sent.operations[0], Ok(())).unwrap();
        assert_eq!(core.cancel_pending_turn(&thread, &TurnId::new("keep-this")).unwrap().status, TurnCancelStatus::Delivered);
        assert_eq!(core.cancel_pending_turn(&thread, &TurnId::new("cancel-this")).unwrap().status, TurnCancelStatus::Cancelled);
        assert_eq!(core.cancel_pending_turn(&thread, &TurnId::new("never-seen")).unwrap().status, TurnCancelStatus::Unknown);
        core.rebuild_projections().unwrap();
        assert_eq!(core.cancel_pending_turn(&thread, &TurnId::new("cancel-this")).unwrap().status, TurnCancelStatus::Cancelled);
    }
}

#[test]
fn cancel_versus_delivery_race_has_exactly_one_winner() {
    use noli_ui_api::TurnCancelStatus;
    for round in 0..24 {
        let core = Arc::new(Core::open_in_memory().unwrap());
        let (thread, binding) = create(&core, &format!("race-{round}"));
        accept_prompt(&core, &thread, "racing", PromptDelivery::Steer);
        let gate = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let cancel = scope.spawn(|| { gate.wait(); core.cancel_pending_turn(&thread, &TurnId::new("racing")).unwrap().status });
            let send = scope.spawn(|| { gate.wait(); transfer_prompt(&core, &thread, &binding, "racing", PromptDelivery::Steer) });
            match (cancel.join().unwrap(), send.join().unwrap()) {
                (TurnCancelStatus::Cancelled, Err(CoreError::Conflict { code: "turn.cancelled", .. })) => assert!(core.pending_operations(&thread).unwrap().is_empty()),
                (TurnCancelStatus::Unknown, Ok(outcome)) => assert_eq!(core.pending_operations(&thread).unwrap(), outcome.operations),
                result => panic!("invalid cancel/deliver arbitration: {result:?}"),
            }
        });
    }
}

#[test]
fn stale_queue_revision_rolls_back_content_order_removal_and_promotion() {
    let core = Core::open_in_memory().unwrap();
    let (thread, binding) = create(&core, "cas");
    add(&core, &thread, "first");
    add(&core, &thread, "second");
    let first_client = core.message_queue(&thread).unwrap();
    let committed = core.decide_queue_state(&thread, &[
        DecidedEvent::MessageQueueRevisionChecked { expected_revision: first_client.revision },
        DecidedEvent::QueuedMessageEdited { id: "first".into(), text: "new content".into(), context_source: None, images: message("first").images },
    ]).unwrap();
    assert!(committed.revision > first_client.revision);
    for mutation in [
        DecidedEvent::QueuedMessageEdited { id: "first".into(), text: "stale content".into(), context_source: None, images: vec![] },
        DecidedEvent::QueuedMessageMoved { id: "second".into(), before_id: Some("first".into()) },
        DecidedEvent::QueuedMessageRemoved { id: "first".into() },
    ] {
        let before = core.head().unwrap();
        let result = core.decide_queue_state(&thread, &[DecidedEvent::MessageQueueRevisionChecked { expected_revision: first_client.revision }, mutation]);
        assert!(matches!(result, Err(CoreError::Conflict { code: "queued.changed", .. })));
        assert_eq!(core.message_queue(&thread).unwrap(), committed);
        assert_eq!(core.head().unwrap(), before);
    }
    let before = core.head().unwrap();
    let result = core.apply(Some(&thread), &CommandId::generate(), vec![
        DecidedEvent::MessageQueueRevisionChecked { expected_revision: first_client.revision },
        DecidedEvent::QueuedMessageStarted { id: "first".into(), turn_id: TurnId::new("first") },
        DecidedEvent::TurnSubmitted { turn_id: TurnId::new("first"), binding_id: binding, text: "stale promotion".into(), images: vec![], delivery: PromptDelivery::Steer, context_source: None, origin: None },
    ], vec![]);
    assert!(matches!(result, Err(CoreError::Conflict { code: "queued.changed", .. })));
    assert_eq!(core.head().unwrap(), before);
    assert_rebuild(&core, &thread);
}

#[test]
fn empty_queue_keeps_revision_and_removed_identity_cannot_be_replayed() {
    let core = Core::open_in_memory().unwrap();
    let (thread, _) = create(&core, "aba");
    add(&core, &thread, "original");
    let old = core.message_queue(&thread).unwrap().revision;
    apply(&core, &thread, vec![DecidedEvent::QueuedMessageRemoved { id: "original".into() }]);
    let empty = core.message_queue(&thread).unwrap();
    assert!(empty.items.is_empty() && empty.revision > old);
    let result = core.decide_queue_state(&thread, &[DecidedEvent::QueuedMessageAdded { message: message("original") }]);
    assert!(matches!(result, Err(CoreError::Conflict { code: "queued.exists", .. })));
    add(&core, &thread, "replacement");
    assert!(core.message_queue(&thread).unwrap().revision > empty.revision);
    assert_rebuild(&core, &thread);
}

#[test]
fn full_queue_rejects_admission_without_consuming_identity_and_frees_slots() {
    let core = Core::open_in_memory().unwrap();
    let (thread, _) = create(&core, "full");
    for index in 0..100 { add(&core, &thread, &format!("m{index}")); }
    let full = core.message_queue(&thread).unwrap();
    let events = core.thread_events(&thread).unwrap();
    let head = core.head().unwrap();
    let result = core.decide_queue_state(&thread, &[DecidedEvent::QueuedMessageAdded { message: message("extra") }]);
    assert!(matches!(result, Err(CoreError::Conflict { code: "queued.full", .. })));
    // Duplicate identities keep their own error at the cap.
    let result = core.decide_queue_state(&thread, &[DecidedEvent::QueuedMessageAdded { message: message("m0") }]);
    assert!(matches!(result, Err(CoreError::Conflict { code: "queued.exists", .. })));
    assert_eq!(core.message_queue(&thread).unwrap(), full);
    assert_eq!(core.thread_events(&thread).unwrap(), events);
    assert_eq!(core.head().unwrap(), head);
    // Edit and move stay available at the cap.
    apply(&core, &thread, vec![
        DecidedEvent::QueuedMessageEdited { id: "m5".into(), text: "edited".into(), context_source: None, images: vec![] },
        DecidedEvent::QueuedMessageMoved { id: "m5".into(), before_id: Some("m0".into()) },
    ]);
    apply(&core, &thread, vec![DecidedEvent::QueuedMessageRemoved { id: "m1".into() }]);
    add(&core, &thread, "extra");
    let queue = core.message_queue(&thread).unwrap();
    assert_eq!(queue.items.len(), 100);
    assert_eq!(queue.items[0].id, "m5");
    assert_eq!(queue.items[99].id, "extra");
    assert_rebuild(&core, &thread);
}

#[test]
fn concurrent_admissions_never_exceed_the_queue_cap() {
    let core = Core::open_in_memory().unwrap();
    let (thread, _) = create(&core, "race");
    for index in 0..90 { add(&core, &thread, &format!("m{index}")); }
    let gate = std::sync::Barrier::new(20);
    let results: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..20).map(|index| {
            let (core, thread, gate) = (&core, &thread, &gate);
            scope.spawn(move || {
                gate.wait();
                core.decide_queue_state(thread, &[DecidedEvent::QueuedMessageAdded { message: message(&format!("race{index}")) }])
            })
        }).collect();
        handles.into_iter().map(|handle| handle.join().unwrap()).collect()
    });
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 10);
    assert!(results.iter().filter_map(|result| result.as_ref().err())
        .all(|error| matches!(error, CoreError::Conflict { code: "queued.full", .. })));
    assert_eq!(core.message_queue(&thread).unwrap().items.len(), 100);
    assert_rebuild(&core, &thread);
}

#[test]
fn history_accepted_over_the_cap_rebuilds_intact_and_new_admission_stays_capped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("historical.db");
    let core = Core::open(&path).unwrap();
    let (thread, _) = create(&core, "historical");
    // A build without the cap accepted 120 adds, then removed the first ten.
    // Append them exactly as that build's decision transactions did.
    {
        let raw = rusqlite::Connection::open(&path).unwrap();
        let mut append = raw.prepare(
            "INSERT INTO events (thread_id, kind, event_version, payload, decided_or_observed, created_ms)
             SELECT thread_id, ?2, event_version, ?3, 'decided', created_ms FROM events
             WHERE thread_id = ?1 ORDER BY seq DESC LIMIT 1",
        ).unwrap();
        let adds = (0..120).map(|index| DecidedEvent::QueuedMessageAdded { message: message(&format!("h{index}")) });
        let removes = (0..10).map(|index| DecidedEvent::QueuedMessageRemoved { id: format!("h{index}") });
        for event in adds.chain(removes) {
            let payload = serde_json::to_string(&event).unwrap();
            assert_eq!(append.execute(rusqlite::params![thread.as_str(), event.kind(), payload]).unwrap(), 1);
        }
    }
    core.rebuild_projections().unwrap();
    let historical = core.message_queue(&thread).unwrap();
    let expected: Vec<String> = (10..120).map(|index| format!("h{index}")).collect();
    assert_eq!(ids(&historical), expected);
    assert_eq!(historical.items[0], message("h10"));
    assert_eq!(core.thread(&thread).unwrap().state, noli_ui_api::ThreadState::Active);
    assert_rebuild(&core, &thread);

    // The cap still governs new admission, without consuming the rejected identity.
    let result = core.decide_queue_state(&thread, &[DecidedEvent::QueuedMessageAdded { message: message("fresh") }]);
    assert!(matches!(result, Err(CoreError::Conflict { code: "queued.full", .. })));
    let result = core.decide_queue_state(&thread, &[DecidedEvent::QueuedMessageAdded { message: message("h0") }]);
    assert!(matches!(result, Err(CoreError::Conflict { code: "queued.exists", .. })));
    assert_eq!(core.message_queue(&thread).unwrap(), historical);
    apply(&core, &thread, (10..21).map(|index| DecidedEvent::QueuedMessageRemoved { id: format!("h{index}") }).collect());
    assert_eq!(core.message_queue(&thread).unwrap().items.len(), 99);
    add(&core, &thread, "fresh");
    let result = core.apply(Some(&thread), &CommandId::generate(), vec![
        DecidedEvent::QueuedMessageRemoved { id: "h21".into() },
        DecidedEvent::QueuedMessageAdded { message: message("pair-a") },
        DecidedEvent::QueuedMessageAdded { message: message("pair-b") },
    ], vec![]);
    assert!(matches!(result, Err(CoreError::Conflict { code: "queued.full", .. })));
    let queue = core.message_queue(&thread).unwrap();
    assert_eq!(queue.items.len(), 100);
    assert_eq!(queue.items[0].id, "h21");
    assert_eq!(queue.items[99].id, "fresh");
    assert_rebuild(&core, &thread);
}

#[test]
fn restart_holds_saved_and_undispatched_prompts_and_never_replays_dispatched_work() {
    use noli_core::{Claim, OperationState};
    use noli_ui_api::{PromptState, TimelineBody, TurnCancelStatus};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("delivery.db");
    let core = Core::open(&path).unwrap();
    let (saved, _) = create(&core, "saved");
    let (pending, pending_binding) = create(&core, "outbox-pending");
    let (follow, follow_binding) = create(&core, "outbox-follow");
    let (steer, steer_binding) = create(&core, "outbox-steer");
    let (unknown, unknown_binding) = create(&core, "outbox-unknown");
    accept_prompt(&core, &saved, "saved-images", PromptDelivery::Steer);
    assert!(core.has_dispatchable_accepted_prompt(&saved).unwrap());
    // Crash between outbox admission and the dispatch claim.
    accept_prompt(&core, &pending, "pending-images", PromptDelivery::Prompt);
    let pending_op = transfer_prompt(&core, &pending, &pending_binding, "pending-images", PromptDelivery::Prompt).unwrap().operations.remove(0);
    accept_prompt(&core, &follow, "follow-images", PromptDelivery::FollowUp);
    let follow_op = transfer_prompt(&core, &follow, &follow_binding, "follow-images", PromptDelivery::FollowUp).unwrap().operations.remove(0);
    accept_prompt(&core, &steer, "steer-images", PromptDelivery::Steer);
    let steer_op = transfer_prompt(&core, &steer, &steer_binding, "steer-images", PromptDelivery::Steer).unwrap().operations.remove(0);
    // Crash after the claim: the native side may already have the prompt.
    accept_prompt(&core, &unknown, "unknown-images", PromptDelivery::Prompt);
    let unknown_op = transfer_prompt(&core, &unknown, &unknown_binding, "unknown-images", PromptDelivery::Prompt).unwrap().operations.remove(0);
    assert!(matches!(core.mark_dispatch_started(&unknown_op, Some(LIVE_GENERATION)).unwrap(), Claim::Started(_)));
    drop(core);

    let core = Core::open(&path).unwrap();
    let recovered = core.recover().unwrap();
    assert!(recovered.dispatchable.is_empty(), "restart never resumes prompt work automatically");
    assert_eq!(recovered.abandoned, [steer_op.clone()], "a steer's turn ended with the process");
    assert_eq!(recovered.outcome_unknown, [unknown_op.clone()]);
    assert!(core.next_accepted_effect(&saved).unwrap().is_none());
    assert!(!core.has_dispatchable_accepted_prompt(&saved).unwrap(), "a recovered hold is not active work");
    assert_eq!(core.message_queue(&saved).unwrap().held, Some(QueueHold::Restarted));
    for (thread, op, id, delivery) in [
        (&pending, &pending_op, "pending-images", PromptDelivery::Prompt),
        (&follow, &follow_op, "follow-images", PromptDelivery::FollowUp),
    ] {
        // Original identity, text and pictures stay in the outbox, unbound from the dead process.
        let record = core.operation(op).unwrap();
        assert_eq!(record.state, OperationState::Pending);
        assert_eq!(record.operation.process_generation, None);
        assert_eq!(record.operation.turn_id, Some(TurnId::new(id)));
        assert_eq!(record.operation.operation, prompt_operation(id, delivery));
        let item = core.timeline_item(thread, &format!("turn:{id}")).unwrap().unwrap();
        assert!(matches!(item.body, TimelineBody::Prompt { text, images, state: PromptState::Delivering, .. }
            if text == "identical text" && images == message(id).images));
        assert!(core.pending_operations(thread).unwrap().is_empty());
        assert_eq!(core.message_queue(thread).unwrap().held, Some(QueueHold::Restarted));
        assert!(matches!(core.mark_dispatch_started(op, Some(RESUMED_GENERATION)), Err(CoreError::Conflict { code: "effect.held", .. })));
        assert_eq!(core.cancel_pending_turn(thread, &TurnId::new(id)).unwrap().status, TurnCancelStatus::Unknown);
    }
    assert_eq!(core.operation(&steer_op).unwrap().state, OperationState::Abandoned);
    let item = core.timeline_item(&steer, "turn:steer-images").unwrap().unwrap();
    assert!(matches!(item.body, TimelineBody::Prompt { text, images, state: PromptState::Failed, .. }
        if text == "identical text" && images == message("steer-images").images));
    assert_eq!(core.operation(&unknown_op).unwrap().state, OperationState::OutcomeUnknown);
    assert_eq!(core.cancel_pending_turn(&unknown, &TurnId::new("unknown-images")).unwrap().status, TurnCancelStatus::Unknown);
    let item = core.timeline_item(&saved, "turn:saved-images").unwrap().unwrap();
    assert!(matches!(item.body, TimelineBody::Prompt { images, .. } if images == message("saved-images").images));
    let head = core.head().unwrap();
    core.recover().unwrap();
    assert_eq!(core.head().unwrap(), head);
    assert_eq!(core.operation(&pending_op).unwrap().operation.process_generation, None);

    // Explicit Resume delivers the held intent to the new process exactly once.
    for (thread, op, id, delivery) in [
        (&pending, &pending_op, "pending-images", PromptDelivery::Prompt),
        (&follow, &follow_op, "follow-images", PromptDelivery::FollowUp),
    ] {
        apply(&core, thread, vec![DecidedEvent::EffectsResumed, DecidedEvent::MessageQueueResumed]);
        assert_eq!(core.pending_operations(thread).unwrap(), [op.clone()]);
        let Claim::Started(started) = core.mark_dispatch_started(op, Some(RESUMED_GENERATION)).unwrap() else {
            panic!("resumed prompt must reach the new process");
        };
        assert_eq!(started.turn_id, Some(TurnId::new(id)));
        assert_eq!(started.operation, prompt_operation(id, delivery));
        core.complete(op, Ok(())).unwrap();
        assert_eq!(core.cancel_pending_turn(thread, &TurnId::new(id)).unwrap().status, TurnCancelStatus::Delivered);
        assert!(core.pending_operations(thread).unwrap().is_empty());
    }
    for thread in [&steer, &unknown] {
        apply(&core, thread, vec![DecidedEvent::EffectsResumed, DecidedEvent::MessageQueueResumed]);
        assert!(core.pending_operations(thread).unwrap().is_empty(), "abandoned or uncertain input is never replayed");
    }
    core.rebuild_projections().unwrap();
    assert_eq!(core.message_queue(&saved).unwrap().held, Some(QueueHold::Restarted));
    assert_eq!(core.cancel_pending_turn(&unknown, &TurnId::new("unknown-images")).unwrap().status, TurnCancelStatus::Unknown);
}

#[test]
fn lost_native_receipt_is_unknown_and_never_replayed_or_reported_cancelled() {
    for delivery in [PromptDelivery::Prompt, PromptDelivery::Steer, PromptDelivery::FollowUp] {
        let core = Core::open_in_memory().unwrap();
        let (thread, binding) = create(&core, "lost-receipt");
        let id = "lost-native-receipt";
        accept_prompt(&core, &thread, id, delivery);
        let operation = transfer_prompt(&core, &thread, &binding, id, delivery).unwrap().operations.remove(0);
        core.mark_dispatch_started(&operation, Some(LIVE_GENERATION)).unwrap();
        core.outcome_unknown(&operation, "native accepted, receipt lost").unwrap();
        assert_eq!(core.operation(&operation).unwrap().state, noli_core::OperationState::OutcomeUnknown);
        assert_eq!(core.cancel_pending_turn(&thread, &TurnId::new(id)).unwrap().status, noli_ui_api::TurnCancelStatus::Unknown);
        let prompt = core.timeline_item(&thread, &format!("turn:{id}")).unwrap().unwrap();
        assert!(matches!(prompt.body, noli_ui_api::TimelineBody::Prompt { state: noli_ui_api::PromptState::Unknown, .. }));
        core.recover().unwrap();
        assert!(core.pending_operations(&thread).unwrap().is_empty());
        core.rebuild_projections().unwrap();
        assert_eq!(core.cancel_pending_turn(&thread, &TurnId::new(id)).unwrap().status, noli_ui_api::TurnCancelStatus::Unknown);
    }
}

/// Issue #251: an uncertain delivery resolves to delivered from native history
/// (steer and follow-up carry no native turn ID) or a late turn event (prompt),
/// is never replayed, and is not a thread error. A receipt lost after history
/// proved delivery never downgrades it, and resolving clears the attention
/// that restart recovery raises for the uncertain turn.
#[test]
fn uncertain_delivery_resolves_from_native_evidence_without_replay_or_thread_error() {
    use noli_core::{ObservedEvent, OperationState};
    use noli_protocol::{AgentEvent, EntryContent, HistoryEntry, NativeEntryId, TurnEnd};
    use noli_ui_api::{PromptState, TimelineBody, TurnCancelStatus};
    let state = |core: &Core, thread: &ThreadId, id: &str| match core.timeline_item(thread, &format!("turn:{id}")).unwrap().unwrap().body {
        TimelineBody::Prompt { state, .. } => state,
        other => panic!("prompt item expected, got {other:?}"),
    };
    let observe = |core: &Core, thread: &ThreadId, binding: &BindingId, event: AgentEvent| {
        core.record_observed(thread, &[ObservedEvent { binding_id: binding.clone(), generation: Some(LIVE_GENERATION), event }]).unwrap();
    };
    let history = |id: &str| AgentEvent::HistoryAppended { entry: HistoryEntry {
        id: NativeEntryId::new(format!("native-{id}")), parent: None, timestamp_ms: None,
        content: EntryContent::UserMessage { text: "identical text".into(), images: 1 },
    } };
    for delivery in [PromptDelivery::Prompt, PromptDelivery::Steer, PromptDelivery::FollowUp] {
        for crash in [false, true] {
            let core = Core::open_in_memory().unwrap();
            let (thread, binding) = create(&core, "late-receipt");
            let id = "late-receipt-turn";
            accept_prompt(&core, &thread, id, delivery);
            let operation = transfer_prompt(&core, &thread, &binding, id, delivery).unwrap().operations.remove(0);
            core.mark_dispatch_started(&operation, Some(LIVE_GENERATION)).unwrap();
            if crash {
                core.recover().unwrap();
                assert!(core.thread(&thread).unwrap().needs_attention, "a crash between claim and receipt is reported");
            } else {
                core.outcome_unknown(&operation, noli_core::LOST_RECEIPT_DETAIL).unwrap();
                assert!(!core.thread(&thread).unwrap().needs_attention, "a lost receipt is shown on the prompt, not as a thread error");
            }
            assert_eq!(core.operation(&operation).unwrap().state, OperationState::OutcomeUnknown);
            assert_eq!(state(&core, &thread, id), PromptState::Unknown);
            match delivery {
                PromptDelivery::Prompt => observe(&core, &thread, &binding, AgentEvent::TurnEnded {
                    turn: Some(TurnId::new(id)), end: TurnEnd::Completed, error: None,
                }),
                _ => observe(&core, &thread, &binding, history(id)),
            }
            assert_eq!(state(&core, &thread, id), PromptState::Sent, "{delivery:?} resolves to delivered");
            assert_eq!(core.cancel_pending_turn(&thread, &TurnId::new(id)).unwrap().status, TurnCancelStatus::Delivered);
            assert!(!core.thread(&thread).unwrap().needs_attention, "observed delivery withdraws the outcome-unknown error");
            core.recover().unwrap();
            assert!(core.pending_operations(&thread).unwrap().is_empty(), "uncertain input is never replayed");
            core.rebuild_projections().unwrap();
            assert_eq!(state(&core, &thread, id), PromptState::Sent);
        }
        // History proves delivery before the receipt, which is then lost.
        let core = Core::open_in_memory().unwrap();
        let (thread, binding) = create(&core, "history-first");
        let id = "history-first-turn";
        accept_prompt(&core, &thread, id, delivery);
        let operation = transfer_prompt(&core, &thread, &binding, id, delivery).unwrap().operations.remove(0);
        core.mark_dispatch_started(&operation, Some(LIVE_GENERATION)).unwrap();
        assert_eq!(state(&core, &thread, id), PromptState::Delivering);
        observe(&core, &thread, &binding, history(id));
        assert_eq!(state(&core, &thread, id), PromptState::Sent, "history ends Delivering before the receipt");
        core.outcome_unknown(&operation, noli_core::LOST_RECEIPT_DETAIL).unwrap();
        assert_eq!(state(&core, &thread, id), PromptState::Sent, "a later lost receipt never downgrades observed delivery");
        assert!(!core.thread(&thread).unwrap().needs_attention);
        core.rebuild_projections().unwrap();
        assert_eq!(state(&core, &thread, id), PromptState::Sent);
    }
}

/// Issue #283: a cancelled prompt never reached the agent, so the transcript
/// omits it, before and after a projection rebuild. A pending one stays.
#[test]
fn cancelled_accepted_prompts_leave_the_transcript() {
    use noli_ui_api::TurnCancelStatus;
    let core = Core::open_in_memory().unwrap();
    let (thread, _) = create(&core, "cancelled-row");
    accept_prompt(&core, &thread, "kept", PromptDelivery::Steer);
    accept_prompt(&core, &thread, "cancelled", PromptDelivery::Steer);
    let turns = |core: &Core| core.snapshot(&thread).unwrap().1.into_iter().filter_map(|item| item.turn_id).collect::<Vec<_>>();
    assert_eq!(turns(&core), ["kept", "cancelled"]);
    assert_eq!(core.cancel_pending_turn(&thread, &TurnId::new("cancelled")).unwrap().status, TurnCancelStatus::Cancelled);
    assert_eq!(turns(&core), ["kept"]);
    assert_eq!(core.cancel_pending_turn(&thread, &TurnId::new("cancelled")).unwrap().status, TurnCancelStatus::Cancelled, "the receipt is still answerable");
    core.rebuild_projections().unwrap();
    assert_eq!(turns(&core), ["kept"]);
}
