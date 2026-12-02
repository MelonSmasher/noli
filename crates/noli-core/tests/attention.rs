#![allow(clippy::unwrap_used)]

use noli_core::{AttentionReason, BindingId, CommandId, Core, DecidedEvent, JournalEntry, JournalFilter, ThreadId};
use noli_protocol::{NativeSessionId, ResumeHandle, TurnId};
use noli_ui_api::{ApprovalMode, PromptDelivery, ThreadSettings, Workspace, WorkspaceKind};

fn apply(core: &Core, thread: &ThreadId, event: DecidedEvent) {
    core.apply(Some(thread), &CommandId::generate(), vec![event], vec![]).unwrap();
}

fn create(core: &Core) -> (ThreadId, BindingId) {
    let thread = ThreadId::generate();
    let binding = BindingId::generate();
    apply(core, &thread, DecidedEvent::ThreadCreated {
        project_id: None, title: "Attention".into(),
        workspace: Workspace { kind: WorkspaceKind::Temporary, path: "/tmp/attention".into(), branch: None, base: None },
        settings: ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AgentDefault, model: None, thinking: None, profile: None },
    });
    apply(core, &thread, DecidedEvent::BindingActivated {
        binding_id: binding.clone(), session: NativeSessionId::new(binding.as_str()),
        handle: ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
    });
    (thread, binding)
}

fn attention(detail: &str) -> DecidedEvent {
    DecidedEvent::AttentionRaised { reason: AttentionReason::ProcessFailed, operation_id: None, detail: Some(detail.into()) }
}

fn submit(binding: &BindingId, delivery: PromptDelivery) -> DecidedEvent {
    DecidedEvent::TurnSubmitted { turn_id: TurnId::new(CommandId::generate().as_str()), binding_id: binding.clone(), text: "Continue".into(), images: vec![], delivery, context_source: None, origin: None }
}

#[test]
fn accepted_messages_clear_prior_attention_durably_and_publish_the_thread_update() {
    for delivery in [PromptDelivery::Prompt, PromptDelivery::Steer, PromptDelivery::FollowUp] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("noli.db");
        let core = Core::open(&path).unwrap();
        let (thread, binding) = create(&core);
        let (other, _) = create(&core);
        apply(&core, &thread, attention("Previous failure"));
        apply(&core, &other, attention("Other failure"));
        assert!(core.thread(&thread).unwrap().needs_attention);
        let before = core.head().unwrap();
        apply(&core, &thread, submit(&binding, delivery));
        let summary = core.thread(&thread).unwrap();
        assert!(!summary.needs_attention);
        assert_eq!(summary.attention_reason, None);
        assert!(core.thread(&other).unwrap().needs_attention);
        assert!(core.journal_after(before, JournalFilter::Thread(&thread), 100).unwrap().contains(
            &JournalEntry::Thread { position: summary.revision, thread_id: thread.clone() }
        ));
        drop(core);
        let core = Core::open(&path).unwrap();
        assert_eq!(core.thread(&thread).unwrap(), summary);
        core.rebuild_projections().unwrap();
        assert_eq!(core.thread(&thread).unwrap(), summary);
        apply(&core, &thread, attention("New failure"));
        let summary = core.thread(&thread).unwrap();
        assert!(summary.needs_attention);
        assert_eq!(summary.attention_reason.as_deref(), Some("New failure"));
    }
}

#[test]
fn rejected_or_duplicate_messages_preserve_attention() {
    let core = Core::open_in_memory().unwrap();
    let (thread, binding) = create(&core);
    let event = submit(&binding, PromptDelivery::Prompt);
    apply(&core, &thread, event.clone());
    apply(&core, &thread, attention("Keep this failure"));
    let before = core.thread(&thread).unwrap();
    for invalid in [event, submit(&BindingId::generate(), PromptDelivery::Prompt)] {
        assert!(core.apply(Some(&thread), &CommandId::generate(), vec![invalid], vec![]).is_err());
        assert_eq!(core.thread(&thread).unwrap(), before);
    }
}
