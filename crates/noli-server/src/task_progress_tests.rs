#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;

fn association() -> TaskAssociation {
    let issue = ForgeResourceHandle {
        origin: ForgeOriginId("https://forge.example:8443".into()), account: ForgeAccountId("account189".into()),
        repository: StableRepositoryId::Gitlab { project_id: "17".into() }, kind: ForgeResourceKind::Issue,
        resource: ForgeResourceId::Gitlab { id: "189".into(), number: Some("9".into()) }, web_url: "https://forge.example:8443/team/project/-/issues/9".into(),
    };
    let context = ForgeCacheContext { repository: issue.repository_ref(), account: issue.account.clone(), authorization_generation: 1, binding_generation: None, origin_revision: 1, ca_policy: None };
    TaskAssociation { attempt_id: TaskAttemptId("019a5f00-0000-7000-8000-000000000189".into()), issue:issue.clone(),
        provenance: TaskIssueProvenance { issue,context, snapshot_revision: "native-revision".into(), fetched_ms: 1 }, machine_id: "isolated189".into(), project_id: "project189".into(), thread_id: "thread189".into(), workspace: None }
}
fn publication() -> TaskPublication {
    let association = association();
    let body = render_progress(&association,ThreadActivity::Running,TaskAttemptRole::Writer,None).unwrap();
    TaskPublication { association,kind:PublicationKind::Progress,revision:0,event_revision:1,admission_revision:1,status:PublicationStatus::AwaitingApproval,desired_body:body,desired_digest:"digest".into(),published_body:None,comment:None,author_id:None,command_id:"durable189".into(),operation_id:None,updated_ms:1 }
}
fn comment(publication: &TaskPublication) -> ForgeIssueCommentObservation {
    let mut handle = publication.association.issue.clone(); handle.kind = ForgeResourceKind::Comment;
    handle.resource = ForgeResourceId::Gitlab { id: "300".into(), number: Some("9".into()) };
    handle.web_url.push_str("#note_300");
    ForgeIssueCommentObservation { handle,author_id:"77".into(),body:publication.desired_body.clone(),updated_at:"2026-10-12T01:00:00Z".into() }
}
#[test]
fn task_progress_duplicate_or_wrong_author_marker_never_becomes_create() {
    let publication = publication(); let mut comment = comment(&publication);
    assert_eq!(reconcile_marker(&publication,"77",&[comment.clone(),comment.clone()]).unwrap(),MarkerObservation::Conflict);
    comment.author_id = "88".into();
    assert_eq!(reconcile_marker(&publication,"77",&[comment]).unwrap(),MarkerObservation::Conflict);
    assert!(publication_mutation(&publication,MarkerObservation::Conflict).is_err());
}
#[test]
fn task_progress_restart_lost_receipt_does_not_blindly_create() {
    let mut publication = publication();
    publication.status = PublicationStatus::ReconciliationRequired; publication.operation_id = Some("actual-operation189".into());
    assert!(publication_mutation(&publication,MarkerObservation::Absent).is_err());
    let comments = [comment(&publication)];
    let observed = reconcile_marker(&publication,"77",&comments).unwrap();
    assert!(publication_mutation(&publication,observed).is_err(), "A marker without an acknowledged original receipt must not authorize overwriting");
}
#[test]
fn task_progress_update_edits_native_comment_in_place_with_exact_version() {
    let mut publication = publication(); let comment = comment(&publication);
    publication.comment = Some(comment.handle.clone()); publication.author_id = Some(comment.author_id.clone());
    publication.published_body = Some(comment.body.clone());
    publication.desired_body = render_progress(&publication.association,ThreadActivity::NeedsInput,TaskAttemptRole::Writer,None).unwrap();
    let comments = [comment.clone()];
    let mutation = publication_mutation(&publication,reconcile_marker(&publication,"77",&comments).unwrap()).unwrap();
    assert_eq!(mutation,ForgeIssueMutation::EditOwnComment {comment:comment.handle,body:publication.desired_body,expected_body:comment.body,expected_updated_at:comment.updated_at});
}
#[test]
fn task_progress_no_change_body_does_not_depend_on_event_time() {
    let association = association();
    let first = render_progress(&association,ThreadActivity::Running,TaskAttemptRole::Writer,None).unwrap();
    assert_eq!(first,render_progress(&association,ThreadActivity::Running,TaskAttemptRole::Writer,None).unwrap());
    assert_ne!(first,render_progress(&association,ThreadActivity::NeedsInput,TaskAttemptRole::Writer,None).unwrap());
    assert!(!first.contains("closed"));
}
#[test]
fn task_progress_rejects_cross_account_origin_comment_and_unsafe_link() {
    let publication = publication(); let mut comment = comment(&publication);
    comment.handle.account = ForgeAccountId("other-account".into());
    assert_eq!(reconcile_marker(&publication,"77",&[comment]).unwrap(),MarkerObservation::Conflict);
    assert!(safe_link(&publication.association.issue,"https://forge.example/team/project/-/merge_requests/3").is_err());
    assert!(safe_link(&publication.association.issue,"https://forge.example:8443/path?token=private").is_err());
    assert!(safe_link(&publication.association.issue,"https://user:private@forge.example:8443/path").is_err());
    assert!(safe_link(&publication.association.issue,"javascript:alert(1)").is_err());
    assert!(safe_link(&publication.association.issue,"https://forge.example:8443/path").is_ok());
}
#[test]
fn task_progress_completion_without_real_evidence_cannot_render_outcome() {
    let association = association(); let mut review = association.issue.clone(); review.kind = ForgeResourceKind::Review;
    let evidence = TaskAcceptanceProvenance {attempt_id:association.attempt_id.clone(),admission_revision:1,commits:vec![],review,ci_runs:vec![],observed_ms:1};
    assert!(render_outcome(&association,&evidence).is_err());
}

#[test]
fn task_progress_outcome_links_observed_review_commit_and_ci_without_closure() {
    let association = association(); let sha = "1111111111111111111111111111111111111111";
    let mut review = association.issue.clone(); review.kind = ForgeResourceKind::Review;
    review.resource = ForgeResourceId::Gitlab { id: "301".into(), number: Some("3".into()) };
    review.web_url = "https://forge.example:8443/team/project/-/merge_requests/3".into();
    let mut run = association.issue.clone(); run.kind = ForgeResourceKind::Pipeline;
    run.resource = ForgeResourceId::Gitlab { id: "401".into(), number: None };
    run.web_url = "https://forge.example:8443/team/project/-/pipelines/401".into();
    // Consume179's actual evidence DTO, including run_sha and native attempt.
    let evidence: TaskAcceptanceProvenance = serde_json::from_value(serde_json::json!({
        "attempt_id": association.attempt_id, "admission_revision": 1,
        "commits": [{ "repository": association.issue.repository_ref(), "sha": sha,
            "web_url": format!("https://forge.example:8443/team/project/-/commit/{sha}") }],
        "review": review, "ci_runs": [{ "run": run, "head_sha": sha, "run_sha": sha,
            "attempt": null, "conclusion": "success", "observed_ms": 1 }], "observed_ms": 1,
    })).unwrap();
    let body = render_outcome(&association, &evidence).unwrap();
    assert!(body.contains("[Review](https://forge.example:8443/team/project/-/merge_requests/3)"));
    assert!(body.contains(&format!("[Commit `{sha}`](https://forge.example:8443/team/project/-/commit/{sha})")));
    assert!(body.contains("[CI run](https://forge.example:8443/team/project/-/pipelines/401)"));
    assert!(body.contains("Agent completion does not close this issue."));
    let mut unsafe_evidence = evidence; unsafe_evidence.ci_runs[0].run.web_url = "https://other.example/pipelines/401".into();
    assert!(render_outcome(&association, &unsafe_evidence).is_err());
}

#[test]
fn task_progress_uses_canonical_dispatcher_waiting_without_claiming_merge() {
    let association = association();
    for (state, expected) in [
        (TaskDispatchState::WaitingForReview, "Waiting for review"),
        (TaskDispatchState::WaitingForCi, "Waiting for CI"),
        (TaskDispatchState::WaitingForDependency, "Waiting for a dependency"),
        (TaskDispatchState::WaitingForInput, "Waiting for input"),
        (TaskDispatchState::ReadyToMerge, "Ready for merge review"),
        (TaskDispatchState::ReconciliationRequired, "Waiting for reconciliation"),
    ] {
        let waiting = render_progress(&association, ThreadActivity::Idle, TaskAttemptRole::Writer, Some(state)).unwrap();
        assert!(waiting.contains(expected));
        assert!(waiting.contains("not issue completion"));
        let running = render_progress(&association, ThreadActivity::Running, TaskAttemptRole::Writer, Some(state)).unwrap();
        assert!(running.contains("Writer: Working."), "Current native work must not be hidden by a retained dispatcher wait");
    }
}

#[tokio::test]
async fn task_progress_late_activity_refresh_selects_idle_edit_only_on_transition() {
    // Consumer-only state projection test. No native process is started here;
    // the native smoke must prove producer ordering and provider effects.
    let fixture = crate::runtime::safety_tests::Fixture::new_with_server("late-progress");
    let runtime = &fixture.runtime;
    let thread = &fixture.thread;
    let sup = runtime.supervisor(thread);
    {
        let mut state = sup.state.lock();
        // TurnEnded has cleared running, but native session/work still lag.
        state.running = false;
        state.pending_settlement = true;
        state.live.session = Some(SessionInfo {
            activity: SessionActivity::Running, session_name: None, model: None,
            thinking: None, context: None, tokens_per_second: None,
            native_settlement: None, todo_phases: vec![], goal: None,
        });
        state.live.work = Some(noli_protocol::WorkState {
            settled: false, streaming: true, admitted_submission: false,
            queued: 0, hidden_queued: 0, pending_async_work: false,
            jobs: vec![], undelivered_results: 0,
        });
    }
    assert!(runtime.refresh_activity(thread, &sup).unwrap());
    assert_eq!(runtime.summary(thread).unwrap().activity, ThreadActivity::Running);
    sup.state.lock().live.session.as_mut().unwrap().activity = SessionActivity::Idle;
    assert!(!runtime.refresh_activity(thread, &sup).unwrap(), "work still streams");
    sup.state.lock().live.work.as_mut().unwrap().streaming = false;
    assert!(runtime.refresh_activity(thread, &sup).unwrap());
    assert_eq!(runtime.summary(thread).unwrap().activity, ThreadActivity::Settling);

    let mut publication = publication();
    publication.desired_body = render_progress(&publication.association,
        runtime.summary(thread).unwrap().activity, TaskAttemptRole::Writer, None).unwrap();
    assert!(publication.desired_body.contains("Writer: Waiting for background work."));
    let prior = comment(&publication);
    publication.comment = Some(prior.handle.clone());
    publication.author_id = Some(prior.author_id.clone());
    publication.published_body = Some(prior.body.clone());
    publication.status = PublicationStatus::Published;

    sup.state.lock().pending_settlement = false;
    assert!(!runtime.refresh_activity(thread, &sup).unwrap(), "unsettled work still blocks Idle");
    sup.state.lock().live.work.as_mut().unwrap().settled = true;
    assert!(runtime.refresh_activity(thread, &sup).unwrap(), "late work quiescence changes progress");
    assert_eq!(runtime.summary(thread).unwrap().activity, ThreadActivity::Idle);
    publication.desired_body = render_progress(&publication.association,
        runtime.summary(thread).unwrap().activity, TaskAttemptRole::Writer, None).unwrap();
    assert!(publication.desired_body.contains("Writer: Waiting for the next instruction."));
    let comments = [prior.clone()];
    let mutation = publication_mutation(&publication,
        reconcile_marker(&publication, "77", &comments).unwrap()).unwrap();
    assert_eq!(mutation, ForgeIssueMutation::EditOwnComment {
        comment: prior.handle, body: publication.desired_body,
        expected_body: prior.body, expected_updated_at: prior.updated_at,
    });
    let head = runtime.core().head().unwrap();
    for _ in 0..3 {
        assert!(!runtime.refresh_activity(thread, &sup).unwrap(), "unchanged activity cannot request publication");
        assert_eq!(runtime.core().head().unwrap(), head);
    }
}

#[tokio::test]
async fn task_progress_native_settlement_refreshes_on_mutation_guard_release() {
    // A mutation releases its local work flag before its checkout guard.
    // This does not execute cancellation or qualify a native producer.
    let fixture = crate::runtime::safety_tests::Fixture::new_with_server("late-progress-release");
    let runtime = &fixture.runtime;
    let thread = &fixture.thread;
    let sup = runtime.supervisor(thread);
    let checkout = runtime.hold_checkout(thread, &sup).unwrap();
    {
        let mut state = sup.state.lock();
        state.cancelling = 1;
        state.live.work = Some(noli_protocol::WorkState {
            settled: true, streaming: false, admitted_submission: false,
            queued: 0, hidden_queued: 0, pending_async_work: false,
            jobs: vec![], undelivered_results: 0,
        });
    }
    assert!(runtime.refresh_activity(thread, &sup).unwrap());
    assert_eq!(runtime.summary(thread).unwrap().activity, ThreadActivity::Settling);
    sup.state.lock().cancelling = 0;
    let mut refreshed = sup.admission_activity.subscribe();
    drop(checkout);
    assert_eq!(sup.state.lock().admissions, 0);
    // The guard releases ownership synchronously; its SQLite publication runs
    // on the blocking pool. Observe that real worker, never force a refresh.
    tokio::time::timeout(std::time::Duration::from_secs(5), refreshed.changed()).await
        .expect("guard release must publish its activity").unwrap();
    assert_ne!(*refreshed.borrow(), Some(std::thread::current().id()), "guard activity must run off the async worker");
    assert_eq!(runtime.summary(thread).unwrap().activity, ThreadActivity::Idle);
    let head = runtime.core().head().unwrap();
    assert!(!runtime.refresh_activity(thread, &sup).unwrap());
    for _ in 0..3 {
        drop(runtime.hold_checkout(thread, &sup).unwrap());
        tokio::time::timeout(std::time::Duration::from_secs(5), refreshed.changed()).await
            .expect("unchanged release worker must finish").unwrap();
        assert_eq!(runtime.core().head().unwrap(), head, "unchanged guard release does not republish activity");
    }
}

#[tokio::test]
async fn task_progress_read_admission_preserves_checkout_safety_without_activity() {
    let fixture = crate::runtime::safety_tests::Fixture::new_with_server("late-progress-read");
    let runtime = &fixture.runtime;
    let thread = &fixture.thread;
    let sup = runtime.supervisor(thread);
    let head = runtime.core().head().unwrap();
    let checkout = runtime.hold_checkout(thread, &sup).unwrap();
    assert!(sup.state.lock().busy(), "read admission still excludes conflicting mutations");
    assert!(runtime.reserve(&fixture.other).is_err(), "another thread cannot take this checkout");
    assert!(!runtime.refresh_activity(thread, &sup).unwrap());
    assert_eq!(runtime.summary(thread).unwrap().activity, ThreadActivity::Idle);
    runtime.release(thread);
    assert!(runtime.reserve(&fixture.other).is_err(), "an observation cannot release an admitted checkout");
    drop(checkout);
    assert_eq!(runtime.core().head().unwrap(), head, "admission alone does not manufacture activity");
    runtime.reserve(&fixture.other).unwrap();
    runtime.release(&fixture.other);
}

#[tokio::test]
async fn task_progress_native_metadata_read_rejection_does_not_manufacture_activity() {
    // The existing fake adapter rejects native controls. This exercises the
    // real read RPC/error/guard route, not successful native read acceptance.
    let fixture = crate::runtime::safety_tests::Fixture::new_with_server("late-progress-native-read");
    let sup = fixture.start().await;
    let runtime = &fixture.runtime;
    let thread = &fixture.thread;
    assert_eq!(runtime.summary(thread).unwrap().activity, ThreadActivity::Idle);
    use noli_protocol::NativeSessionAction as Action;
    let association = association();
    let body = render_progress(&association, runtime.summary(thread).unwrap().activity,
        TaskAttemptRole::Writer, None).unwrap();
    for action in [
        Action::GoalGet, Action::GetState, Action::GetTree,
        Action::GetSessionStats, Action::GetBranchMessages, Action::GetLastAssistantText,
        Action::MemoryStatus, Action::MemorySearch { query: "status".into(), limit: Some(1) },
        Action::MemoryStats, Action::MemoryDiagnose, Action::MemoryQueue,
    ] {
        let head = runtime.core().head().unwrap();
        let error = runtime.native_session(thread, action).await.unwrap_err();
        assert!(matches!(error, Failure::Agent(noli_protocol::AgentError::Capability { .. })));
        assert_eq!(sup.state.lock().admissions, 0);
        assert_eq!(runtime.summary(thread).unwrap().activity, ThreadActivity::Idle);
        assert_eq!(runtime.core().head().unwrap(), head, "unchanged native read does not publish an artificial Settling/Idle cycle");
        assert_eq!(render_progress(&association, runtime.summary(thread).unwrap().activity,
            TaskAttemptRole::Writer, None).unwrap(), body);
    }
}

#[tokio::test]
async fn task_progress_read_admission_still_blocks_recovered_branch_work() {
    let fixture = crate::runtime::safety_tests::Fixture::new_with_server("late-progress-read-branch");
    let sup = fixture.start().await;
    let runtime = &fixture.runtime;
    let thread = &fixture.thread;
    let id = noli_core::ThreadId::new(thread);
    let binding = runtime.core().active_binding(&id).unwrap().unwrap();
    let _action = sup.action.lock().await;
    let checkout = runtime.hold_checkout(thread, &sup).unwrap();
    let head = runtime.core().head().unwrap();
    let error = runtime.branch_switch(thread, &sup, &id, binding,
        noli_protocol::NativeEntryId::new("not-dispatched"), &mut None, &mut None).await.unwrap_err();
    assert!(matches!(error, Failure::Other { code: "turn_running", .. }));
    assert_eq!(sup.state.lock().admissions, 1);
    assert_eq!(runtime.summary(thread).unwrap().activity, ThreadActivity::Idle);
    assert_eq!(runtime.core().head().unwrap(), head);
    drop(checkout);
}

#[test]
fn progress_burst_coalesces_into_one_worker_and_backs_off_failures() {
    use std::time::Duration;
    let thread = uuid::Uuid::now_v7().to_string();
    assert_eq!(coalesce::request(&thread), Some(Duration::ZERO), "the first notification starts the worker");
    coalesce::begin(&thread);
    for _ in 0..3 { assert_eq!(coalesce::request(&thread), None, "a burst never starts another worker"); }
    assert_eq!(coalesce::finish(&thread, true), (false, Some(Duration::ZERO)));
    coalesce::begin(&thread);
    assert_eq!(coalesce::finish(&thread, true), (false, None));
    assert!(!coalesce::retained(&thread), "an idle healthy thread keeps no state");
    // An outage: the first failure warns and the worker exits with nothing pending.
    assert!(coalesce::request(&thread).is_some()); coalesce::begin(&thread);
    assert_eq!(coalesce::finish(&thread, false), (true, None));
    assert!(!coalesce::running(&thread) && coalesce::retained(&thread), "failure state survives the worker");
    // A later notification starts a worker that still waits out the backoff, without a second warning.
    let wait = coalesce::request(&thread).unwrap();
    assert!(wait > Duration::from_secs(1) && wait <= Duration::from_secs(2), "{wait:?}");
    coalesce::begin(&thread); assert_eq!(coalesce::request(&thread), None);
    let (warned, next) = coalesce::finish(&thread, false);
    assert!(!warned, "one warning per failure streak");
    assert!(next.unwrap() > Duration::from_secs(3), "backoff grows");
    coalesce::begin(&thread);
    assert_eq!(coalesce::finish(&thread, true), (false, None), "success ends the streak");
    assert!(!coalesce::retained(&thread));
}
