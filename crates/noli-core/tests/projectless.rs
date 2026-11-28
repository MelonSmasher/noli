#![allow(clippy::unwrap_used)]

use noli_core::{CommandId, Core, DecidedEvent, ProjectId, ThreadId};
use noli_ui_api::{ApprovalMode, ThreadSettings, ThreadState, Workspace, WorkspaceKind};

fn creation(project_id: Option<ProjectId>, kind: WorkspaceKind) -> DecidedEvent {
    DecidedEvent::ThreadCreated {
        project_id,
        title: "Standalone".into(),
        workspace: Workspace { kind, path: "/tmp/noli-thread-test".into(), branch: None, base: None },
        settings: ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AlwaysAsk, model: None, thinking: None, profile: None },
    }
}

#[test]
fn standalone_threads_survive_reopen_archive_and_restore_without_projects() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("noli.db");
    let id = ThreadId::generate();
    let core = Core::open(&database).unwrap();
    core.apply(Some(&id), &CommandId::generate(), vec![creation(None, WorkspaceKind::Temporary)], vec![]).unwrap();
    let original = core.thread(&id).unwrap();
    assert_eq!(original.project_id, None);
    assert_eq!(original.state, ThreadState::Draft);
    assert!(core.list_projects().unwrap().is_empty());
    assert_eq!(core.worktree_cleanup_candidates().unwrap()[0].project_id, None);
    drop(core);
    let core = Core::open(&database).unwrap();
    assert_eq!(core.thread(&id).unwrap(), original);
    core.apply(Some(&id), &CommandId::generate(), vec![DecidedEvent::ThreadArchived], vec![]).unwrap();
    assert!(core.list_threads().unwrap().is_empty());
    assert_eq!(core.thread(&id).unwrap().project_id, None);
    core.apply(Some(&id), &CommandId::generate(), vec![DecidedEvent::ThreadUnarchived], vec![]).unwrap();
    assert_eq!(core.list_threads().unwrap()[0].workspace, original.workspace);
    assert!(core.list_projects().unwrap().is_empty());
}

#[test]
fn workspace_and_project_association_are_consistent_and_invalid_creation_is_atomic() {
    let core = Core::open_in_memory().unwrap();
    let project = ProjectId::new("p");
    core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectAdded {
        project_id: project.clone(), name: "p".into(), path: "/tmp/p".into(), is_git: false, default_branch: None,
    }], vec![]).unwrap();
    for event in [
        creation(None, WorkspaceKind::Checkout),
        creation(None, WorkspaceKind::Worktree),
        creation(Some(project.clone()), WorkspaceKind::Temporary),
        creation(Some(ProjectId::new("missing")), WorkspaceKind::Checkout),
    ] {
        let before = core.head().unwrap();
        assert!(core.apply(Some(&ThreadId::generate()), &CommandId::generate(), vec![event], vec![]).is_err());
        assert_eq!(core.head().unwrap(), before);
        assert!(core.list_threads().unwrap().is_empty());
    }
    let mut branched = creation(None, WorkspaceKind::Temporary);
    if let DecidedEvent::ThreadCreated { workspace, .. } = &mut branched {
        workspace.branch = Some("main".into());
    }
    assert!(core.apply(Some(&ThreadId::generate()), &CommandId::generate(), vec![branched], vec![]).is_err());
    let old_event = serde_json::json!({ "kind": "thread.created", "project_id": "p", "title": "Old project thread", "workspace": { "kind": "checkout", "path": "/tmp/p", "branch": null }, "settings": { "approval": "agent_default", "model": null, "thinking": null } });
    let old_event = serde_json::from_value::<DecidedEvent>(old_event).unwrap();
    let id = ThreadId::generate();
    core.apply(Some(&id), &CommandId::generate(), vec![old_event], vec![]).unwrap();
    assert_eq!(core.thread(&id).unwrap().project_id.as_deref(), Some("p"));
}

#[test]
fn thread_context_controls_persist_independently_across_reopen_and_model_change() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("noli.db");
    let id = ThreadId::generate();
    let core = Core::open(&database).unwrap();
    core.apply(Some(&id), &CommandId::generate(), vec![creation(None, WorkspaceKind::Temporary)], vec![]).unwrap();
    let settings = core.thread(&id).unwrap().settings;
    assert_eq!((settings.auto_compaction, settings.extended_context), (None, None));
    for choice in [(Some(true), Some(false)), (Some(false), None), (None, Some(true)), (None, None)] {
        let core = Core::open(&database).unwrap();
        let mut settings = core.thread(&id).unwrap().settings;
        (settings.auto_compaction, settings.extended_context) = choice;
        settings.model = Some("@default".into());
        core.decide(&id, &[DecidedEvent::ThreadSettingsChanged { settings }]).unwrap();
        drop(core);
        let settings = Core::open(&database).unwrap().thread(&id).unwrap().settings;
        assert_eq!((settings.auto_compaction, settings.extended_context), choice);
    }
    // Retired cost-aware "Off" meant no earlier pricing compaction; it must not disable compaction.
    let retired = serde_json::json!({ "kind": "thread.settings_changed", "settings": { "approval": "agent_default", "model": null, "thinking": null, "cost_context": false } });
    let core = Core::open(&database).unwrap();
    core.decide(&id, &[serde_json::from_value::<DecidedEvent>(retired).unwrap()]).unwrap();
    assert_eq!(core.thread(&id).unwrap().settings.auto_compaction, None);
}
