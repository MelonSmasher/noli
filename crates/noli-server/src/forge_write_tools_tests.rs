#![allow(clippy::unwrap_used)]
use super::*;

fn view(payload: ForgeMutationPayload) -> ForgeApprovalView {
    let origin = ForgeOriginId("https://forge.example.test".into());
    let account = ForgeAccountId("account".into());
    let repository = StableRepositoryId::Gitlab { project_id: "188".into() };
    let owner = ForgeApprovalOwner {
        server_id: "server".into(), machine_id: "local:server".into(),
        subject: ForgeApprovalSubject::Thread { thread_id: "thread".into() }, controller: None,
        principal: ForgeMutationOwner::Native { binding_id: "binding".into(), native_session_id: "session".into(), process_generation: 1, requester: None },
    };
    let identity = ForgeMutationIdentity {
        operation_id: "parent".into(), command_id: "command".into(), subject: owner.subject.clone(), owner: owner.principal.clone(),
        actor: ForgeActingIdentity { origin: origin.clone(), account: account.clone(), user_id: "19".into(), login: "actor".into(), authorization_generation: 1, binding_generation: Some(1) },
        context: ForgeCacheContext { repository: ForgeRepositoryRef { origin: origin.clone(), id: repository.clone() }, account: account.clone(), authorization_generation: 1, binding_generation: Some(1), origin_revision: 1, ca_policy: None },
        target: ForgeResourceHandle { origin, account, repository, kind: ForgeResourceKind::Issue,
            resource: ForgeResourceId::Gitlab { id: "100".into(), number: Some("10".into()) }, web_url: "https://forge.example.test/group/repo/-/issues/10".into() },
        payload, payload_digest: "a".repeat(64), precondition: ForgeMutationPrecondition::UpdatedAt { value: "2026-10-12".into() },
    };
    ForgeApprovalView {
        grant_class: None,
        operation: ForgeMutationRecord { identity, state: ForgeMutationState::Prepared, revision: 0, created_ms: 1, updated_ms: 1, evidence: None, detail: None },
        approval: ForgeApprovalRecord { binding: ForgeApprovalBinding { operation_id: "parent".into(), digest: "b".repeat(64), owner, prepared_revision: 0, tier: ForgeApprovalTier::Operation, created_ms: 1, expires_ms: 1000 }, state: ForgeApprovalState::Pending, receipt: None, consumed_ms: None, authorization: None },
    }
}

#[test]
fn approval_admission_and_send_do_not_report_completion() {
    let mut view = view(ForgeMutationPayload::Issue { mutation: ForgeIssueMutation::Comment { body: "Text".into() } });
    assert_eq!(project(view.clone(), vec![], 500).unwrap().status, ForgeWriteStatus::Pending);
    view.approval.state = ForgeApprovalState::Approved;
    assert_eq!(project(view.clone(), vec![], 500).unwrap().status, ForgeWriteStatus::Pending);
    view.operation.state = ForgeMutationState::Dispatched;
    assert_eq!(project(view, vec![], 500).unwrap().status, ForgeWriteStatus::Unknown);
}

#[test]
fn denied_and_revoked_prepared_operations_are_not_pending_success() {
    for state in [ForgeApprovalState::Denied, ForgeApprovalState::Revoked, ForgeApprovalState::Cancelled] {
        let mut view = view(ForgeMutationPayload::Issue { mutation: ForgeIssueMutation::Comment { body: "Text".into() } });
        view.approval.state = state;
        let status = project(view, vec![], 500).unwrap();
        assert_eq!(status.status, ForgeWriteStatus::Conflict);
        assert!(status.results.is_empty());
        assert_eq!(status.approval_state, state);
    }
}

#[test]
fn canonical_comment_result_comes_from_receipt_not_target_url() {
    let mut view = view(ForgeMutationPayload::Issue { mutation: ForgeIssueMutation::Comment { body: "Text".into() } });
    let mut result = view.operation.identity.target.clone();
    result.kind = ForgeResourceKind::Comment;
    result.resource = ForgeResourceId::Gitlab { id: "987".into(), number: None };
    result.web_url.push_str("#note_987");
    view.operation.state = ForgeMutationState::Acknowledged;
    view.operation.evidence = Some(ForgeMutationEvidence::Issue { evidence: ForgeIssueWriteEvidence::Text {
        result: result.clone(), native_id: "987".into(), author_id: "19".into(), marker: "observed-marker".into(),
    } });
    let status = project(view, vec![], 500).unwrap();
    assert_eq!(status.status, ForgeWriteStatus::Acknowledged);
    assert_eq!(status.results, vec![result]);
    assert_ne!(status.results[0].web_url, status.target.web_url);
}

#[test]
fn transferred_issue_returns_native_destination_handle() {
    let repository = StableRepositoryId::Gitlab { project_id: "299".into() };
    let mut view = view(ForgeMutationPayload::Issue { mutation: ForgeIssueMutation::Lifecycle {
        operation: ForgeIssueLifecycleMutation::Transfer { repository: repository.clone(), confirmed: true },
    } });
    let mut result = view.operation.identity.target.clone();
    result.repository = repository;
    result.resource = ForgeResourceId::Gitlab { id: "987".into(), number: Some("27".into()) };
    result.web_url = "https://forge.example.test/group/destination/-/issues/27".into();
    view.operation.state = ForgeMutationState::Acknowledged;
    view.operation.evidence = Some(ForgeMutationEvidence::Issue { evidence: ForgeIssueWriteEvidence::Lifecycle {
        evidence: ForgeIssueLifecycleEvidence::Transferred { result: result.clone() },
    } });
    let status = project(view, vec![], 500).unwrap();
    assert_eq!(status.status, ForgeWriteStatus::Acknowledged);
    assert_eq!(status.results, vec![result]);
    assert_ne!(status.results[0].repository, status.target.repository);
}

#[test]
fn per_item_failure_does_not_discard_successful_child_links() {
    let mut view = view(ForgeMutationPayload::Decompose { batch: ForgeDecomposition { items: vec![
        ForgeDecompositionItem { item_id: "one".into(), title: "One".into(), body: "Body".into() },
        ForgeDecompositionItem { item_id: "two".into(), title: "Two".into(), body: "Body".into() },
    ] } });
    view.operation.state = ForgeMutationState::Dispatched;
    view.approval.state = ForgeApprovalState::Consumed;
    let mut child = view.operation.identity.target.clone();
    child.resource = ForgeResourceId::Gitlab { id: "200".into(), number: Some("20".into()) };
    child.web_url = "https://forge.example.test/group/repo/-/issues/20".into();
    let mut steps = Vec::new();
    for (ordinal, item_id) in ["one", "two"].into_iter().enumerate() {
        for step in [ForgeDecompositionStep::Create, ForgeDecompositionStep::Link] {
            let operation_id = format!("{ordinal}-{}", step.as_str());
            let mut operation = view.operation.clone();
            operation.identity.operation_id.clone_from(&operation_id);
            operation.state = if ordinal == 0 { ForgeMutationState::Acknowledged } else { ForgeMutationState::Failed };
            operation.detail = (ordinal == 1).then(|| "provider rejected this child".into());
            operation.evidence = if ordinal == 0 { Some(ForgeMutationEvidence::Issue { evidence: match step {
                ForgeDecompositionStep::Create => ForgeIssueWriteEvidence::Text { result: child.clone(), native_id: "200".into(), author_id: "19".into(), marker: "observed".into() },
                ForgeDecompositionStep::Link => ForgeIssueWriteEvidence::SubIssue { child: child.clone() },
            } }) } else { None };
            steps.push(ForgeDecompositionStepRecord { ordinal, item_id: item_id.into(), step, operation_id,
                operation: (!(ordinal == 1 && step == ForgeDecompositionStep::Link)).then_some(operation) });
        }
    }
    let status = project(view.clone(), steps.clone(), 500).unwrap();
    assert_eq!(status.status, ForgeWriteStatus::Conflict);
    assert_eq!(status.results, vec![child]);
    assert_eq!(status.items[0].link.status, ForgeWriteStatus::Acknowledged);
    assert_eq!(status.items[1].create.journal_state, Some(ForgeMutationState::Failed));
    assert_eq!(status.items[1].link.journal_state, None);
    assert_eq!(status.items[1].link.status, ForgeWriteStatus::Conflict);
    steps[2].operation.as_mut().unwrap().state = ForgeMutationState::Unknown;
    assert_eq!(project(view, steps, 500).unwrap().status, ForgeWriteStatus::Unknown);
}

#[test]
fn native_merge_receipt_keeps_exact_review_link_not_queue_completion_claim() {
    let action = ForgeMergeAction { head_sha: "a".repeat(40), target_ref: "main".into(), method: ForgeMergeMethod::Merge, mode: ForgeMergeMode::Enqueue };
    let mut view = view(ForgeMutationPayload::Merge { action });
    view.operation.identity.target.kind = ForgeResourceKind::Review;
    view.operation.state = ForgeMutationState::Acknowledged;
    view.operation.evidence = Some(ForgeMutationEvidence::ExactMerge { receipt: ForgeMergeReceipt {
        mode: ForgeMergeMode::Enqueue, head_sha: "a".repeat(40), target_ref: "main".into(), merge_sha: None, queue_entry_id: Some("queue-entry".into()),
    } });
    let target = view.operation.identity.target.clone();
    assert_eq!(project(view, vec![], 500).unwrap().results, vec![target]);
}

#[test]
fn triggered_pipeline_uses_observed_run_link_instead_of_repository() {
    let mut view = view(ForgeMutationPayload::Ci { action: ForgeCiAction::TriggerPipeline { git_ref: "main".into(), sha: "a".repeat(40), variables: Default::default(), inputs: Default::default(), trigger: Default::default() } });
    view.operation.identity.target.kind = ForgeResourceKind::Repository;
    let mut run = view.operation.identity.target.clone();
    run.kind = ForgeResourceKind::Pipeline;
    run.resource = ForgeResourceId::Gitlab { id: "1889".into(), number: None };
    run.web_url = "https://forge.example.test/group/repo/-/pipelines/1889".into();
    view.operation.state = ForgeMutationState::Acknowledged;
    view.operation.evidence = Some(ForgeMutationEvidence::Ci { evidence: ForgeCiActionEvidence::Triggered { run: run.clone(), sha: "a".repeat(40) } });
    assert_eq!(project(view, vec![], 500).unwrap().results, vec![run]);
}

#[test]
fn accepted_schedule_does_not_claim_last_observed_pipeline() {
    let mut view = view(ForgeMutationPayload::Ci { action: ForgeCiAction::TriggerPipeline { git_ref: "main".into(), sha: "a".repeat(40), variables: Default::default(), inputs: Default::default(), trigger: Default::default() } });
    let target = &mut view.operation.identity.target;
    target.kind = ForgeResourceKind::Repository;
    target.resource = ForgeResourceId::Gitlab { id: "188".into(), number: None };
    target.web_url = "https://forge.example.test/group/repo".into();
    let repository = target.clone();
    let mut previous = repository.clone();
    previous.kind = ForgeResourceKind::Pipeline;
    previous.resource = ForgeResourceId::Gitlab { id: "1889".into(), number: None };
    previous.web_url.push_str("/-/pipelines/1889");
    view.operation.identity.payload = ForgeMutationPayload::Ci { action: ForgeCiAction::PlaySchedule { schedule: ForgeCiSchedule {
        repository: repository.clone(), id: "13".into(), description: "Release checks".into(), git_ref: "refs/heads/main".into(), sha: "a".repeat(40),
        active: true, cron: "0 8 * * *".into(), cron_timezone: "UTC".into(), owner_id: "19".into(), owner_login: None, owner_name: None,
        variables: vec![], inputs: vec![], last_pipeline: Some(previous), configuration_complete: true, configuration_revision: "opaque-fence".into(),
    } } };
    view.operation.identity.precondition = ForgeMutationPrecondition::Ci;
    view.operation.state = ForgeMutationState::Acknowledged;
    view.operation.evidence = Some(ForgeMutationEvidence::Ci { evidence: ForgeCiActionEvidence::SchedulePlayAccepted { repository, schedule_id: "13".into() } });
    let status = project(view, vec![], 500).unwrap();
    assert_eq!(status.status, ForgeWriteStatus::Acknowledged);
    assert!(status.results.is_empty(), "Acceptance must not attribute the prior schedule pipeline to this play");
}

#[test]
fn expired_unsent_batch_items_do_not_remain_pending() {
    let view = view(ForgeMutationPayload::Decompose { batch: ForgeDecomposition { items: vec![
        ForgeDecompositionItem { item_id: "one".into(), title: "One".into(), body: "Body".into() },
    ] } });
    let steps = [ForgeDecompositionStep::Create, ForgeDecompositionStep::Link].into_iter().map(|step|
        ForgeDecompositionStepRecord { ordinal: 0, item_id: "one".into(), step, operation_id: step.as_str().into(), operation: None }).collect();
    let status = project(view, steps, 1000).unwrap();
    assert_eq!(status.status, ForgeWriteStatus::Conflict);
    assert_eq!(status.items[0].create.status, ForgeWriteStatus::Conflict);
    assert_eq!(status.items[0].link.status, ForgeWriteStatus::Conflict);
    assert!(status.results.is_empty());
}

#[test]
fn release_ids_never_become_invented_result_urls() {
    let mut view = view(ForgeMutationPayload::Release { operation: ForgeReleaseWrite::Create {
        tag: "v1".into(), target_sha: "a".repeat(40), content: ForgeReleaseContent { name: "Release".into(), body: "Notes".into(), draft: false, prerelease: false, options: None },
    } });
    view.operation.state = ForgeMutationState::Acknowledged;
    let mut evidence = ForgeReleaseEvidence { native_id: "v1".into(), tag: "v1".into(), target_sha: "a".repeat(40), asset_name: None, sha256: None, result: None };
    view.operation.evidence = Some(ForgeMutationEvidence::ReleaseOperation(evidence.clone()));
    assert!(project(view.clone(), vec![], 500).unwrap().results.is_empty());
    let mut release = view.operation.identity.target.clone();
    release.kind = ForgeResourceKind::Release;
    release.resource = ForgeResourceId::GitlabRelease { tag_name: "v1".into() };
    release.web_url = "https://forge.example.test/group/repo/-/releases/v1".into();
    evidence.result = Some(release.clone());
    view.operation.evidence = Some(ForgeMutationEvidence::ReleaseOperation(evidence));
    assert_eq!(project(view, vec![], 500).unwrap().results, vec![release]);
}

#[test]
fn created_review_returns_observed_handle_and_legacy_receipts_do_not_invent_one() {
    let mut view = view(ForgeMutationPayload::CreateReview {
        title: "Review".into(), body: "Exact text".into(), head_repository: StableRepositoryId::Gitlab { project_id: "188".into() },
        head_ref: "topic".into(), base_ref: "main".into(), draft: false,
    });
    view.operation.identity.target.kind = ForgeResourceKind::Repository;
    view.operation.state = ForgeMutationState::Acknowledged;
    view.operation.evidence = Some(ForgeMutationEvidence::Text { native_id: "208".into(), author_id: "19".into(), marker: "observed-marker".into(), result: None });
    assert!(project(view.clone(), vec![], 500).unwrap().results.is_empty());
    let mut review = view.operation.identity.target.clone();
    review.kind = ForgeResourceKind::Review;
    review.resource = ForgeResourceId::Gitlab { id: "208".into(), number: Some("28".into()) };
    review.web_url = "https://forge.example.test/group/repo/-/merge_requests/28".into();
    view.operation.evidence = Some(ForgeMutationEvidence::Text { native_id: "208".into(), author_id: "19".into(), marker: "observed-marker".into(), result: Some(review.clone()) });
    assert_eq!(project(view, vec![], 500).unwrap().results, vec![review]);
}

#[test]
fn full_batch_status_cannot_replace_durable_steps_with_empty_success() {
    let view = view(ForgeMutationPayload::Decompose { batch: ForgeDecomposition { items: vec![
        ForgeDecompositionItem { item_id: "retained".into(), title: "Child".into(), body: "Body".into() },
    ] } });
    assert!(project(view, Vec::new(), 500).is_err());
}
