#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Local task admission: one writer per task and workspace, slots held until a
//! verified stop, and reservation-time edges that commit or roll back together.
//!
//! Covered in `crates/noli-server/src/task_saga_tests.rs` (`runtime::task_saga::tests`):
//! repeat Start reuse and a parallel reviewer role by
//! `double_start_and_parallel_roles_retain_distinct_immutable_attempts`, and a
//! continuation interrupted after its edge was written by
//! `continuation_identity_failure_rolls_back_handoff_admission_and_destination`.

use noli_core::{task_admission, task_saga, Core};
use noli_ui_api::{
    ApprovalMode, ForgeAccountId, ForgeCacheContext, ForgeIssueCommitRef, ForgeOriginId, ForgeRepositoryRef, ForgeResourceHandle,
    ForgeResourceId, ForgeResourceKind, StableRepositoryId, TaskAcceptanceProvenance, TaskAdmissionState, TaskAssociation, TaskAttempt,
    TaskAttemptEndpoint, TaskAttemptId, TaskAttemptRole, TaskCiAcceptance, TaskHandoff, TaskHandoffContext, TaskIssueProvenance,
    TaskSagaPhase, ThreadSettings, Workspace, WorkspaceKind,
};
use std::sync::{Arc, Barrier};

fn candidate(role: TaskAttemptRole, project: &str) -> TaskAttempt {
    let origin = ForgeOriginId("https://forge.example.test".into());
    let account = ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into());
    let repository = StableRepositoryId::Gitlab { project_id: "101".into() };
    let issue = ForgeResourceHandle {
        origin: origin.clone(), account: account.clone(), repository: repository.clone(), kind: ForgeResourceKind::Issue,
        resource: ForgeResourceId::Gitlab { id: "1790".into(), number: Some("179".into()) },
        web_url: "https://forge.example.test/group/project/-/issues/179".into(),
    };
    let id = uuid::Uuid::now_v7().to_string();
    let context = ForgeCacheContext {
        repository: ForgeRepositoryRef { origin, id: repository }, account,
        authorization_generation: 1, binding_generation: Some(1), origin_revision: 1, ca_policy: None,
    };
    TaskAttempt {
        role,
        association: TaskAssociation {
            attempt_id: TaskAttemptId(id.clone()), issue: issue.clone(),
            provenance: TaskIssueProvenance { issue, context, snapshot_revision: "fixture-revision".into(), fetched_ms: 1 },
            machine_id: "fixture-server".into(), project_id: project.into(), thread_id: uuid::Uuid::now_v7().to_string(), workspace: None,
        },
        phase: TaskSagaPhase::Reserved, revision: 0, base: "refs/heads/main".into(), base_oid: "a".repeat(40),
        branch: format!("noli/{id}"), workspace_path: format!("/isolated/{id}"),
        branch_created: false, worktree_created: false, thread_created: false, seed_created: false, watcher_id: None,
        settings: ThreadSettings {
            approval: ApprovalMode::AgentDefault, model: None, thinking: None, auto_compaction: None, extended_context: None,
            prewalk: None, profile: None,
        },
        created_ms: 1, updated_ms: 1, blocked_reason: None,
    }
}

fn reserve(core: &Core, attempt: &TaskAttempt, workspace: &str) -> noli_core::Result<TaskAttempt> {
    core.task_attempt_reserve(attempt, |tx, attempt| {
        let key = task_saga::resolve_task_key_in(tx, &attempt.association.issue)?;
        task_admission::reserve_in(tx, &attempt.association.attempt_id, &key, workspace, attempt.role, 1)?;
        Ok(())
    })
}

/// The stable code the UI maps to "stop the existing writer first".
fn writer_conflict(result: noli_core::Result<TaskAttempt>) -> &'static str { result.unwrap_err().code() }

fn activate(core: &Core, mut attempt: TaskAttempt) -> TaskAttempt {
    for phase in [TaskSagaPhase::Branch, TaskSagaPhase::Worktree, TaskSagaPhase::Thread, TaskSagaPhase::Seed, TaskSagaPhase::Watcher, TaskSagaPhase::Active] {
        let revision = attempt.revision;
        attempt.phase = phase;
        match phase {
            TaskSagaPhase::Branch => attempt.branch_created = true,
            TaskSagaPhase::Worktree => attempt.worktree_created = true,
            TaskSagaPhase::Thread => {
                attempt.thread_created = true;
                attempt.association.workspace = Some(Workspace {
                    kind: WorkspaceKind::Worktree, path: attempt.workspace_path.clone(),
                    branch: Some(attempt.branch.clone()), base: Some(attempt.base.clone()),
                });
            }
            TaskSagaPhase::Seed => attempt.seed_created = true,
            TaskSagaPhase::Watcher => attempt.watcher_id = Some(uuid::Uuid::now_v7().to_string()),
            _ => {}
        }
        attempt.updated_ms += 1;
        attempt = core.task_attempt_advance(revision, &attempt, |tx, next| {
            if next.phase == TaskSagaPhase::Active { task_admission::activate_in(tx, &next.association.attempt_id, next.updated_ms)?; }
            Ok(())
        }).unwrap();
    }
    attempt
}

fn link(source: &TaskAttempt, destination: &TaskAttempt) -> TaskHandoff {
    TaskHandoff {
        handoff_id: uuid::Uuid::now_v7().to_string(),
        source: TaskAttemptEndpoint { server_id: "remote".into(), association: source.association.clone() },
        destination: TaskAttemptEndpoint { server_id: "local".into(), association: destination.association.clone() },
        context: TaskHandoffContext::IdentityOnly, source_stop_revision: None, created_ms: 1,
    }
}

#[test]
fn concurrent_connections_have_one_local_writer_and_rollback_the_loser() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("admission.db");
    let barrier = Arc::new(Barrier::new(2));
    // Different projects get separate Start slots, so only admission can serialize them.
    let jobs = (0..2).map(|index| {
        let core = Core::open(&path).unwrap();
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            let attempt = candidate(TaskAttemptRole::Writer, &format!("project-{index}"));
            barrier.wait();
            reserve(&core, &attempt, "/same-canonical-workspace")
        })
    }).collect::<Vec<_>>();
    let (winners, losers): (Vec<_>, Vec<_>) = jobs.into_iter().map(|job| job.join().unwrap()).partition(Result::is_ok);
    assert_eq!((winners.len(), losers.len()), (1, 1));
    assert_eq!(writer_conflict(losers.into_iter().next().unwrap()), "task_writer_exists");
    let winner = winners.into_iter().next().unwrap().unwrap();
    let core = Core::open(&path).unwrap();
    let attempts = core.task_attempts_for_issue(&winner.association.issue).unwrap();
    assert_eq!(attempts, vec![winner], "the losing saga row rolls back with its refused admission");
}

#[test]
fn account_change_does_not_split_writer_identity() {
    let core = Core::open_in_memory().unwrap();
    reserve(&core, &candidate(TaskAttemptRole::Writer, "project"), "/workspace").unwrap();
    let mut other_account = candidate(TaskAttemptRole::Writer, "other-project");
    other_account.association.issue.account = ForgeAccountId("019a12a0-0000-7000-8000-000000000002".into());
    other_account.association.provenance.issue = other_account.association.issue.clone();
    other_account.association.provenance.context.account = other_account.association.issue.account.clone();
    assert_eq!(writer_conflict(reserve(&core, &other_account, "/workspace")), "task_writer_exists");
    assert!(core.task_attempt(&other_account.association.attempt_id).unwrap().is_none());
}

#[test]
fn restart_and_uncertain_stop_keep_the_slot_until_verified_release() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("restart.db");
    let core = Core::open(&path).unwrap();
    let writer = activate(&core, reserve(&core, &candidate(TaskAttemptRole::Writer, "project"), "/workspace").unwrap());
    let before = core.task_admission(&writer.association.attempt_id).unwrap().unwrap();
    let stopping = core.task_admission_begin_stop(&writer.association.attempt_id, before.revision, 10).unwrap();
    assert_eq!(writer_conflict(reserve(&core, &candidate(TaskAttemptRole::Writer, "other-project"), "/workspace")), "task_writer_exists",
        "stop intent alone does not release the slot");
    drop(core);

    let core = Core::open(&path).unwrap();
    core.task_admission_recover(i64::MAX - 1).unwrap();
    let recovered = core.task_admission(&writer.association.attempt_id).unwrap().unwrap();
    assert_eq!(recovered.state, TaskAdmissionState::RecoveryRequired);
    assert!(core.task_admission_confirm_stop(&stopping, 11).is_err(), "stale stop proof must not release a recovered writer");
    assert_eq!(writer_conflict(reserve(&core, &candidate(TaskAttemptRole::Writer, "other-project"), "/workspace")), "task_writer_exists",
        "elapsed time never releases the slot");

    let stopping = core.task_admission_begin_stop(&writer.association.attempt_id, recovered.revision, 12).unwrap();
    let stopped = core.task_admission_confirm_stop(&stopping, 13).unwrap();
    assert_eq!(stopped.state, TaskAdmissionState::Stopped);
    let successor = reserve(&core, &candidate(TaskAttemptRole::Writer, "project"), "/workspace").unwrap();
    assert_ne!(writer.association.attempt_id, successor.association.attempt_id);
    assert!(core.task_attempt(&writer.association.attempt_id).unwrap().is_some(), "takeover retains original history");
}

#[test]
fn reserved_sagas_require_compensation_not_an_invented_stop() {
    let core = Core::open_in_memory().unwrap();
    let reserved = reserve(&core, &candidate(TaskAttemptRole::Writer, "project"), "/workspace").unwrap();
    assert!(core.task_admission_begin_stop(&reserved.association.attempt_id, 1, 2).is_err());
    assert_eq!(core.task_admission_recover(1000).unwrap(), 0);
    assert_eq!(core.task_admission(&reserved.association.attempt_id).unwrap().unwrap().state, TaskAdmissionState::Reserved);
}

#[test]
fn continuation_edge_commits_with_reservation_before_any_native_history_exists() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("handoff.db");
    let source = candidate(TaskAttemptRole::Writer, "remote-project");
    let destination = candidate(TaskAttemptRole::Writer, "local-project");
    let handoff = link(&source, &destination);
    let core = Core::open(&path).unwrap();
    core.task_attempt_reserve(&destination, |tx, attempt| {
        let key = task_saga::resolve_task_key_in(tx, &attempt.association.issue)?;
        task_admission::reserve_in(tx, &attempt.association.attempt_id, &key, "/workspace", attempt.role, 1)?;
        task_admission::record_handoff_in(tx, &attempt.association.attempt_id, &handoff, "paired-remote", false)
    }).unwrap();
    drop(core);

    let core = Core::open(&path).unwrap();
    let stored = core.task_handoff(&handoff.handoff_id).unwrap().unwrap();
    assert!(!stored.peer_recorded);
    assert_eq!(stored.handoff, handoff);
    assert!(!core.task_attempt(&destination.association.attempt_id).unwrap().unwrap().thread_created);
    assert!(core.task_handoff_acknowledge(&handoff.handoff_id, "wrong-peer").is_err());
    assert!(!core.task_handoff(&handoff.handoff_id).unwrap().unwrap().peer_recorded);
    core.task_handoff_acknowledge(&handoff.handoff_id, "paired-remote").unwrap();
    assert!(core.task_handoff(&handoff.handoff_id).unwrap().unwrap().peer_recorded);

    let mut rebound = handoff.clone();
    rebound.source.association.thread_id = "different-history".into();
    assert!(core.task_handoff_record(&destination.association.attempt_id, &rebound, "paired-remote", true).is_err(), "handoff provenance is immutable");
    // A distinct source history, so the edge itself is new and only the grant can refuse it.
    let mut reference = link(&candidate(TaskAttemptRole::Writer, "other-remote-project"), &destination);
    reference.context = TaskHandoffContext::Reference { reference_id: "not-a-capability".into() };
    let refused = core.task_handoff_record(&destination.association.attempt_id, &reference, "paired-remote", false);
    assert_eq!(refused.unwrap_err().code(), "task_admission", "context needs a scoped grant");
    assert!(core.task_handoff(&reference.handoff_id).unwrap().is_none());
}

#[test]
fn a_foreign_task_handoff_rolls_back_the_whole_reservation() {
    let core = Core::open_in_memory().unwrap();
    let destination = candidate(TaskAttemptRole::Writer, "local-project");
    let mut source = candidate(TaskAttemptRole::Writer, "remote-project");
    source.association.issue.resource = ForgeResourceId::Gitlab { id: "999".into(), number: Some("999".into()) };
    let handoff = link(&source, &destination);
    let result = core.task_attempt_reserve(&destination, |tx, attempt| {
        task_admission::record_handoff_in(tx, &attempt.association.attempt_id, &handoff, "remote", false)
    });
    assert!(result.is_err());
    assert!(core.task_attempt(&destination.association.attempt_id).unwrap().is_none());
    assert!(core.task_handoff(&handoff.handoff_id).unwrap().is_none());
}

#[test]
fn delegated_promotion_is_repository_domain_scoped_and_never_rebinds_active_work() {
    let core = Core::open_in_memory().unwrap();
    let first = candidate(TaskAttemptRole::Writer, "first-project");
    let promoted = core.task_attempt_reserve(&first, |tx, attempt| {
        let key = task_saga::resolve_task_key_in(tx, &attempt.association.issue)?;
        task_admission::reserve_in(tx, &attempt.association.attempt_id, &key, "/local", attempt.role, 1)?;
        task_admission::reserve_delegated_in(tx, &attempt.association, "domain", "controller", "coordinator", attempt.role, 2)?;
        Ok(())
    }).unwrap();
    let mut second = candidate(TaskAttemptRole::Writer, "second-project");
    second.association.issue.resource = ForgeResourceId::Gitlab { id: "1800".into(), number: Some("180".into()) };
    second.association.provenance.issue = second.association.issue.clone();
    let split = core.task_attempt_reserve(&second, |tx, attempt| {
        task_admission::reserve_delegated_in(tx, &attempt.association, "domain", "controller-2", "coordinator", attempt.role, 3).map(|_| ())
    });
    assert_eq!(writer_conflict(split), "task_writer_exists", "a promoted reservation holds its repository/domain writer slot");
    let active = activate(&core, promoted);
    let mut unchanged = active.clone();
    unchanged.updated_ms += 1;
    let rebound = core.task_attempt_advance(active.revision, &unchanged, |tx, attempt| {
        task_admission::reserve_delegated_in(tx, &attempt.association, "other-domain", "controller", "coordinator", attempt.role, 4).map(|_| ())
    });
    assert!(rebound.is_err());
    assert_eq!(core.task_attempt(&active.association.attempt_id).unwrap().unwrap(), active, "the refused rebind rolls back");
}

#[test]
fn acceptance_keeps_review_head_and_merged_result_run_sha_distinct() {
    let core = Core::open_in_memory().unwrap();
    let attempt = activate(&core, reserve(&core, &candidate(TaskAttemptRole::Writer, "project"), "/workspace").unwrap());
    let mut review = attempt.association.issue.clone();
    review.kind = ForgeResourceKind::Review;
    review.resource = ForgeResourceId::Gitlab { id: "501".into(), number: Some("51".into()) };
    review.web_url = "https://forge.example.test/group/project/-/merge_requests/51".into();
    let mut pipeline = review.clone();
    pipeline.kind = ForgeResourceKind::Pipeline;
    pipeline.resource = ForgeResourceId::Gitlab { id: "601".into(), number: None };
    pipeline.web_url = "https://forge.example.test/group/project/-/pipelines/601".into();
    let admission = core.task_admission(&attempt.association.attempt_id).unwrap().unwrap();
    let evidence = TaskAcceptanceProvenance {
        attempt_id: attempt.association.attempt_id.clone(), admission_revision: admission.revision,
        commits: vec![ForgeIssueCommitRef {
            repository: attempt.association.issue.repository_ref(), sha: "a".repeat(40),
            web_url: format!("https://forge.example.test/group/project/-/commit/{}", "a".repeat(40)),
        }],
        review,
        ci_runs: vec![TaskCiAcceptance { run: pipeline, head_sha: "a".repeat(40), run_sha: "b".repeat(40), attempt: None, conclusion: "success".into(), observed_ms: 20 }],
        observed_ms: 21,
    };
    core.task_acceptance_record(&evidence).unwrap();
    assert_eq!(core.task_acceptance(&evidence.attempt_id).unwrap(), Some(evidence.clone()));
    let mut wrong = evidence.clone();
    wrong.ci_runs[0].head_sha = "c".repeat(40);
    assert!(core.task_acceptance_record(&wrong).is_err(), "CI must run on an accepted commit");
    let mut failed = evidence.clone();
    failed.ci_runs[0].conclusion = "failed".into();
    assert!(core.task_acceptance_record(&failed).is_err());
    core.task_admission_begin_stop(&evidence.attempt_id, admission.revision, 22).unwrap();
    let mut later = evidence.clone();
    later.observed_ms = 30;
    assert!(core.task_acceptance_record(&later).is_err(), "an observation cannot publish after durable stop intent");
    assert_eq!(core.task_acceptance(&evidence.attempt_id).unwrap(), Some(evidence));
}
