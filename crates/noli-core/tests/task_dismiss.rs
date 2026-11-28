#![allow(clippy::unwrap_used)]

use noli_core::{BindingId, CommandId, Core, DecidedEvent, EventBody, JournalEntry, JournalFilter, ThreadId};
use noli_protocol::{NativeSessionId, ResumeHandle};
use noli_ui_api::{ApprovalMode, TaskListItem, ThreadSettings, Workspace, WorkspaceKind};

fn apply(core: &Core, thread: &ThreadId, event: DecidedEvent) {
    core.apply(Some(thread), &CommandId::generate(), vec![event], vec![]).unwrap();
}

fn activate(core: &Core, thread: &ThreadId, binding: &BindingId) {
    apply(core, thread, DecidedEvent::BindingActivated {
        binding_id: binding.clone(), session: NativeSessionId::new(binding.as_str()),
        handle: ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
    });
}

fn create(core: &Core) -> (ThreadId, BindingId) {
    let thread = ThreadId::generate();
    let binding = BindingId::generate();
    apply(core, &thread, DecidedEvent::ThreadCreated {
        project_id: None, title: "Tasks".into(),
        workspace: Workspace { kind: WorkspaceKind::Temporary, path: "/tmp/task-dismiss".into(), branch: None, base: None },
        settings: ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AgentDefault, model: None, thinking: None, profile: None },
    });
    activate(core, &thread, &binding);
    (thread, binding)
}

fn tasks() -> Vec<TaskListItem> {
    vec![TaskListItem { phase: "done".into(), text: "Ship the change".into() }]
}

fn dismiss(binding: &BindingId, tasks: Vec<TaskListItem>) -> DecidedEvent {
    DecidedEvent::ThreadTasksDismissed { binding_id: binding.clone(), tasks }
}

#[test]
fn task_dismiss_defaults_old_thread_summaries_and_unset_rows_to_typed_state() {
    let core = Core::open_in_memory().unwrap();
    let (thread, _) = create(&core);
    let summary = core.thread(&thread).unwrap();
    assert_eq!(summary.presentation, noli_ui_api::ThreadPresentationState::default());
    let mut legacy = serde_json::to_value(&summary).unwrap();
    legacy.as_object_mut().unwrap().remove("presentation");
    let decoded: noli_ui_api::ThreadSummary = serde_json::from_value(legacy).unwrap();
    assert_eq!(decoded, summary);
    let state: noli_ui_api::ThreadPresentationState = serde_json::from_str("{}").unwrap();
    assert_eq!(state, noli_ui_api::ThreadPresentationState::default());
    core.rebuild_projections().unwrap();
    assert_eq!(core.thread(&thread).unwrap().presentation, state);
}

#[test]
fn task_dismiss_survives_restart_rebuild_and_updates_event_journal_and_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("noli.db");
    let core = Core::open(&path).unwrap();
    let (thread, binding) = create(&core);
    let before = core.head().unwrap();
    apply(&core, &thread, dismiss(&binding, tasks()));
    let summary = core.thread(&thread).unwrap();
    assert!(summary.revision > before);
    assert_eq!(summary.presentation.dismissed_task_lists[0].binding_id, binding.as_str());
    assert_eq!(summary.presentation.dismissed_task_lists[0].tasks, tasks());
    assert_eq!(core.snapshot(&thread).unwrap().0, summary);
    assert_eq!(core.list_threads().unwrap()[0], summary);
    assert!(matches!(core.thread_events(&thread).unwrap().last().unwrap().body,
        EventBody::Decided(DecidedEvent::ThreadTasksDismissed { .. })));
    assert_eq!(core.journal_after(before, JournalFilter::Thread(&thread), 100).unwrap(),
        vec![JournalEntry::Thread { position: summary.revision, thread_id: thread.clone() }]);
    drop(core);
    let core = Core::open(&path).unwrap();
    assert_eq!(core.thread(&thread).unwrap(), summary);
    core.rebuild_projections().unwrap();
    assert_eq!(core.thread(&thread).unwrap(), summary);
}

#[test]
fn task_dismiss_is_idempotent_preserves_lists_and_ignores_status_and_reason_changes() {
    let core = Core::open_in_memory().unwrap();
    let (thread, binding) = create(&core);
    apply(&core, &thread, dismiss(&binding, tasks()));
    let original = core.thread(&thread).unwrap();
    let head = core.head().unwrap();
    apply(&core, &thread, dismiss(&binding, tasks()));
    assert_eq!(core.thread(&thread).unwrap(), original);
    assert_eq!(core.head().unwrap(), head);
    assert!(core.journal_after(head, JournalFilter::Thread(&thread), 100).unwrap().is_empty());
    apply(&core, &thread, DecidedEvent::AttentionRaised {
        reason: noli_core::AttentionReason::ProcessFailed, operation_id: None, detail: Some("New reason".into()),
    });
    apply(&core, &thread, DecidedEvent::ThreadSettled { reason: noli_ui_api::SettleReason::Manual });
    assert_eq!(core.thread(&thread).unwrap().presentation, original.presentation);
    let mut changed_phase = tasks();
    changed_phase[0].phase = "in_progress".into();
    let mut changed_text = tasks();
    changed_text[0].text = "Ship another change".into();
    for list in [changed_phase.clone(), changed_text.clone()] {
        assert!(!core.thread(&thread).unwrap().presentation.dismissed_task_lists.iter().any(|d| d.tasks == list));
        apply(&core, &thread, dismiss(&binding, list));
    }
    let lists = core.thread(&thread).unwrap().presentation.dismissed_task_lists;
    assert_eq!(lists.len(), 3);
    assert_eq!(lists[0].tasks, tasks());
    assert_eq!(lists[1].tasks, changed_phase);
    assert_eq!(lists[2].tasks, changed_text);
}

#[test]
fn task_dismiss_is_binding_isolated_and_rejects_stale_foreign_missing_and_empty_targets_atomically() {
    let core = Core::open_in_memory().unwrap();
    let (thread, old) = create(&core);
    let (other, foreign) = create(&core);
    apply(&core, &thread, dismiss(&old, tasks()));
    let current = BindingId::generate();
    activate(&core, &thread, &current);
    let before = core.thread(&thread).unwrap();
    for event in [dismiss(&old, tasks()), dismiss(&foreign, tasks()), dismiss(&BindingId::new("missing"), tasks()), dismiss(&current, vec![])] {
        let head = core.head().unwrap();
        let events = core.thread_events(&thread).unwrap();
        assert!(core.apply(Some(&thread), &CommandId::generate(), vec![event], vec![]).is_err());
        assert_eq!(core.head().unwrap(), head);
        assert_eq!(core.thread_events(&thread).unwrap(), events);
        assert_eq!(core.thread(&thread).unwrap(), before);
    }
    assert!(core.thread(&other).unwrap().presentation.dismissed_task_lists.is_empty());
    assert!(!before.presentation.dismissed_task_lists.iter().any(|d| d.binding_id == current.as_str()));
    apply(&core, &thread, dismiss(&current, tasks()));
    let lists = core.thread(&thread).unwrap().presentation.dismissed_task_lists;
    assert_eq!(lists.len(), 2);
    assert_eq!(lists[0].binding_id, old.as_str());
    assert_eq!(lists[1].binding_id, current.as_str());
    activate(&core, &thread, &old);
    let head = core.head().unwrap();
    apply(&core, &thread, dismiss(&old, tasks()));
    assert_eq!(core.head().unwrap(), head);
    core.rebuild_projections().unwrap();
    assert_eq!(core.thread(&thread).unwrap().presentation.dismissed_task_lists, lists);
}
