#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use noli_ui_api as ui;
use std::sync::{Arc, Barrier};

fn association(provider: ui::ForgeKind, issue_id: &str) -> ui::TaskAssociation {
    let origin = ui::ForgeOriginId("https://forge.example".into());
    let repository = match provider {
        ui::ForgeKind::Github => ui::StableRepositoryId::Github { repository_id: "42".into(), node_id: "R_42".into() },
        ui::ForgeKind::Gitlab => ui::StableRepositoryId::Gitlab { project_id: "42".into() },
    };
    let account = ui::ForgeAccountId("01900000-0000-7000-8000-000000000001".into());
    let issue = ui::ForgeResourceHandle {
        origin: origin.clone(), account: account.clone(), repository: repository.clone(), kind: ui::ForgeResourceKind::Issue,
        resource: match provider {
            ui::ForgeKind::Github => ui::ForgeResourceId::Github { id: issue_id.into(), node_id: None, number: Some("1".into()) },
            ui::ForgeKind::Gitlab => ui::ForgeResourceId::Gitlab { id: issue_id.into(), number: Some("1".into()) },
        }, web_url: "https://forge.example/team/repository/issues/1".into(),
    };
    ui::TaskAssociation {
        attempt_id: ui::TaskAttemptId(uuid::Uuid::now_v7().to_string()), issue: issue.clone(),
        provenance: ui::TaskIssueProvenance { issue, context: ui::ForgeCacheContext {
            repository: ui::ForgeRepositoryRef { origin, id: repository }, account, authorization_generation: 1,
            binding_generation: Some(1), origin_revision: 1, ca_policy: None,
        }, snapshot_revision: "native-revision".into(), fetched_ms: 1 },
        machine_id: "owning-server".into(), project_id: "project".into(), thread_id: uuid::Uuid::now_v7().to_string(), workspace: None,
    }
}
fn domain(repository: ui::ForgeRepositoryRef, name: &str) -> ui::TaskCoordinationDomain {
    ui::TaskCoordinationDomain {
        repository, selection: ui::TaskCoordinatorSelection { domain_id: uuid::Uuid::now_v7().to_string(), coordinator_id: "a".repeat(64), name: name.into() },
        predecessor: None, transition: ui::TaskDomainTransition::Initial, revision: 1, created_ms: 1, stopped_ms: None,
    }
}

#[test]
fn task_coordination_two_controllers_get_one_repository_writer() {
    for provider in [ui::ForgeKind::Github, ui::ForgeKind::Gitlab] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("core.sqlite");
        let core = Core::open(&path).unwrap();
        let first = association(provider, "100");
        let second = association(provider, "101");
        let selected = domain(first.issue.repository_ref(), "Build machine");
        core.task_coordination_create(&selected, "create", None).unwrap();
        let left = Core::open(&path).unwrap();
        let right = Core::open(&path).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let results = std::thread::scope(|scope| {
            let spawn = |core: Core, attempt: ui::TaskAssociation, controller: &'static str| {
                let barrier = barrier.clone(); let selected = selected.clone();
                scope.spawn(move || { barrier.wait(); core.task_coordination_admit(&selected.repository, &selected.selection, &attempt, controller, 2) })
            };
            let left = spawn(left, first, "controller-one");
            let right = spawn(right, second, "controller-two");
            [left.join().unwrap(), right.join().unwrap()]
        });
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(results.iter().filter(|result| result.is_err()).count(), 1);
        let writer = core.task_coordination_status(&selected.repository, &selected.selection).unwrap().writer.unwrap();
        assert!(matches!(writer.controller_id.as_str(), "controller-one" | "controller-two"));
        assert!(core.task_attempt(&writer.association.attempt_id).unwrap().is_none(), "remote admission is never a runnable local saga");
    }
}

#[test]
fn task_coordination_restart_keeps_writer_and_irreversible_admission_stop() {
    let directory = tempfile::tempdir().unwrap(); let path = directory.path().join("core.sqlite");
    let first = association(ui::ForgeKind::Gitlab, "100"); let next = association(ui::ForgeKind::Gitlab, "101");
    let selected = domain(first.issue.repository_ref(), "Coordinator");
    let core = Core::open(&path).unwrap();
    core.task_coordination_create(&selected, "create", None).unwrap();
    let admitted = core.task_coordination_admit(&selected.repository, &selected.selection, &first, "controller", 2).unwrap();
    core.task_coordination_stop(&selected.repository, &selected.selection, 1, 3).unwrap();
    assert!(core.task_coordination_status(&selected.repository, &selected.selection).unwrap().writer.is_some());
    drop(core);
    let core = Core::open(&path).unwrap();
    assert!(core.task_coordination_admit(&selected.repository, &selected.selection, &next, "other", i64::MAX).is_err());
    assert!(core.task_coordination_admit(&selected.repository, &selected.selection, &first, "controller", i64::MAX).is_err());
    let status = core.task_coordination_status(&selected.repository, &selected.selection).unwrap();
    assert_eq!(status.domain.stopped_ms, Some(3));
    assert_eq!(status.writer.unwrap().admission.attempt_id, admitted.admission.attempt_id);
    assert_eq!(core.task_coordination_replay(&selected.selection, "create").unwrap().unwrap().stopped_ms, Some(3));
    assert!(core.task_coordination_replay(&selected.selection, "another-intent").is_err());
}

#[test]
fn task_coordination_separate_domains_remain_concurrent_until_actual_stop() {
    let core = Core::open_in_memory().unwrap();
    let first = association(ui::ForgeKind::Github, "100"); let next = association(ui::ForgeKind::Github, "101");
    let old = domain(first.issue.repository_ref(), "Old domain");
    core.task_coordination_create(&old, "old", None).unwrap();
    let old_writer = core.task_coordination_admit(&old.repository, &old.selection, &first, "controller", 2).unwrap();
    let mut separate = domain(old.repository.clone(), "Separate domain");
    separate.predecessor = Some(old.selection.clone()); separate.transition = ui::TaskDomainTransition::Separate;
    core.task_coordination_create(&separate, "separate", None).unwrap();
    let new_writer = core.task_coordination_admit(&separate.repository, &separate.selection, &next, "other-controller", 3).unwrap();
    assert_ne!(old_writer.domain_id, new_writer.domain_id);
    assert!(core.task_coordination_status(&old.repository, &old.selection).unwrap().writer.is_some());
    assert!(core.task_coordination_status(&separate.repository, &separate.selection).unwrap().writer.is_some());
    let mut takeover = domain(old.repository.clone(), "Takeover");
    takeover.predecessor = Some(old.selection.clone()); takeover.transition = ui::TaskDomainTransition::VerifiedStop;
    core.task_coordination_stop(&old.repository, &old.selection, 1, 4).unwrap();
    let stopped_admissions = core.task_coordination_status(&old.repository, &old.selection).unwrap();
    assert!(core.task_coordination_create(&takeover, "takeover", Some(&stopped_admissions)).is_err(), "stopping admissions does not stop an existing writer");
    assert!(core.task_coordination_confirm_stop(&old_writer, &old_writer.admission, &first, 5).is_err());
    let mut verified_owner = old_writer.admission.clone(); verified_owner.state = ui::TaskAdmissionState::Stopped;
    let mut wrong = first.clone(); wrong.thread_id = "different-thread".into();
    assert!(core.task_coordination_confirm_stop(&old_writer, &verified_owner, &wrong, 5).is_err());
    let mut published_workspace = first.clone();
    published_workspace.workspace = Some(ui::Workspace { kind: ui::WorkspaceKind::Worktree, path: "/isolated/worktree".into(), branch: Some("task".into()), base: Some("refs/heads/main".into()) });
    core.task_coordination_confirm_stop(&old_writer, &verified_owner, &published_workspace, 5).unwrap();
    let stopped = core.task_coordination_status(&old.repository, &old.selection).unwrap();
    core.task_coordination_create(&takeover, "takeover", Some(&stopped)).unwrap();
    assert!(core.task_coordination_status(&separate.repository, &separate.selection).unwrap().writer.is_some(), "verified stop cannot hide another coordination domain");
}

#[test]
fn task_coordination_binding_survives_unknown_send_without_rebinding() {
    let core = Core::open_in_memory().unwrap();
    let attempt = association(ui::ForgeKind::Gitlab, "100");
    let old = domain(attempt.issue.repository_ref(), "Old"); let next = domain(old.repository.clone(), "Next");
    let binding = ui::TaskCoordinationBinding { selection: old.selection.clone(), controller_id: "controller".into(), association: attempt.clone() };
    core.task_coordination_bind(&binding).unwrap();
    core.task_coordination_remember(&old.repository, &old.selection).unwrap();
    assert_eq!(core.task_coordination_bound_domains(&old.repository).unwrap().len(), 1);
    let mut changed = binding.clone(); changed.selection = next.selection;
    assert!(core.task_coordination_bind(&changed).is_err());
    let mut changed = binding.clone(); changed.association.provenance.issue.resource = ui::ForgeResourceId::Gitlab { id: "999".into(), number: Some("9".into()) };
    assert!(core.task_coordination_bind(&changed).is_err(), "attempt ID alone is not identity");
    let mut changed = old.selection.clone(); changed.coordinator_id = "b".repeat(64);
    assert!(core.task_coordination_remember(&old.repository, &changed).is_err());
    assert_eq!(core.task_coordination_bind(&binding).unwrap(), binding);
}

#[test]
fn task_coordination_repository_alias_does_not_split_writer_slot() {
    let core = Core::open_in_memory().unwrap();
    let first = association(ui::ForgeKind::Github, "100");
    let selected = domain(first.issue.repository_ref(), "Coordinator");
    core.task_coordination_create(&selected, "create", None).unwrap();
    core.task_coordination_admit(&selected.repository, &selected.selection, &first, "first", 1).unwrap();
    let mut second = association(ui::ForgeKind::Github, "101");
    if let ui::StableRepositoryId::Github { node_id, .. } = &mut second.issue.repository { *node_id = "R_alias".into(); }
    second.provenance.context.repository = second.issue.repository_ref();
    second.provenance.issue = second.issue.clone();
    assert!(core.task_coordination_admit(&selected.repository, &selected.selection, &second, "second", 2).is_err());
    let mut wrong = selected.repository.clone(); wrong.origin = ui::ForgeOriginId("https://other.example".into());
    assert!(core.task_coordination_admit(&wrong, &selected.selection, &second, "second", 2).is_err());
}
