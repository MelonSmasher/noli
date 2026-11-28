#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use serde_json::json;

fn attempt() -> TaskAttempt {
    let issue = json!({"origin":"https://forge.example", "account":"019a5f00-0000-7000-8000-000000000189", "repository":{"provider":"gitlab","project_id":"17"}, "kind":"issue", "resource":{"type":"gitlab","id":"189","number":"9"}, "web_url":"https://forge.example/team/project/-/issues/9"});
    serde_json::from_value(json!({
        "association": {
            "attempt_id": "019a5f00-0000-7000-8000-000000000189",
            "issue": issue.clone(),
            "provenance":{"issue":issue,"context":{"repository":{"origin":"https://forge.example","id":{"provider":"gitlab","project_id":"17"}},"account":"019a5f00-0000-7000-8000-000000000189","authorization_generation":1,"binding_generation":null,"origin_revision":1,"ca_policy":null},"snapshot_revision":"observed-revision","fetched_ms":10},
            "machine_id":"isolated189", "project_id":"project189", "thread_id":"thread189", "workspace":null
        },
        "role":"writer", "phase":"reserved", "revision":0, "base":"refs/heads/main", "base_oid":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "branch":"noli/attempt189", "workspace_path":"/private/attempt189", "branch_created":false,"worktree_created":false,"thread_created":false,"seed_created":false,"watcher_id":null,
        "settings":{"approval":"agent_default","model":null,"thinking":null,"auto_compaction":null,"extended_context":null,"prewalk":null,"profile":null},
        "created_ms":10,"updated_ms":10,"blocked_reason":null
    })).unwrap()
}
fn activate(core: &Core) -> TaskAttempt {
    let candidate = attempt();
    let thread = crate::ThreadId::new(&candidate.association.thread_id);
    core.apply(Some(&thread),&crate::CommandId::generate(),vec![crate::DecidedEvent::ThreadCreated {project_id:None,title:"Publication regression".into(),workspace:Workspace {kind:WorkspaceKind::Temporary,path:"/private/attempt189".into(),branch:None,base:None},settings:ThreadSettings {approval:ApprovalMode::AgentDefault,model:None,thinking:None,auto_compaction:None,extended_context:None,prewalk:None,profile:None}}],vec![]).unwrap();
    let mut record = core.task_attempt_reserve(&candidate, |tx, a| {
        crate::task_admission::reserve_in(tx, &a.association.attempt_id, &crate::task_saga::task_key(&a.association.issue)?, "workspace189", TaskAttemptRole::Writer, 10)?;
        Ok(())
    }).unwrap();
    for phase in [TaskSagaPhase::Branch,TaskSagaPhase::Worktree,TaskSagaPhase::Thread,TaskSagaPhase::Seed,TaskSagaPhase::Watcher,TaskSagaPhase::Active] {
        let expected = record.revision; record.phase = phase;
        match phase {
            TaskSagaPhase::Branch => record.branch_created=true,
            TaskSagaPhase::Worktree => record.worktree_created=true,
            TaskSagaPhase::Thread => {record.thread_created=true;record.association.workspace=Some(Workspace {kind:WorkspaceKind::Worktree,path:record.workspace_path.clone(),branch:Some(record.branch.clone()),base:Some(record.base.clone())});},
            TaskSagaPhase::Seed => record.seed_created=true,
            TaskSagaPhase::Watcher => record.watcher_id=Some("progress-core-fixture-watch".into()),
            _ => {},
        }
        record = core.task_attempt_advance(expected, &record, |tx, a| {
            if a.phase == TaskSagaPhase::Active { crate::task_admission::activate_in(tx, &a.association.attempt_id, 11)?; }
            Ok(())
        }).unwrap();
    }
    record
}
fn reserve(core: &Core, attempt: &TaskAttempt, event: u64, text: &str) -> PublicationAdmission {
    reserve_at(core, attempt, event, text, 20)
}
fn reserve_at(core: &Core, attempt: &TaskAttempt, event: u64, text: &str, now: i64) -> PublicationAdmission {
    let admission = core.task_admission(&attempt.association.attempt_id).unwrap().unwrap();
    let body = format!("{text}\n\n{}", publication_marker(&attempt.association.attempt_id,PublicationKind::Progress).unwrap());
    core.task_publication_reserve(&attempt.association,admission.revision,PublicationKind::Progress,event,&body,now).unwrap()
}
fn reserved(value: PublicationAdmission) -> TaskPublication {
    match value { PublicationAdmission::Reserved(record) => record, _ => panic!("expected a new durable reservation") }
}
fn operation_identity(core: &Core, slot: &TaskPublication) -> (ForgeMutationIdentity, ForgeApprovalOwner) {
    let target = &slot.association.issue;
    let origin = ForgeOrigin { artifact_registry_base: None, id:target.origin.clone(),provider:ForgeKind::Gitlab,web_base:target.origin.0.clone(),rest_base:format!("{}/api/v4/",target.origin.0),graphql_base:None,ca_policy:None,revision:1 };
    core.put_forge_origin(&origin).unwrap();
    let account = NativeForgeAccount { id:target.account.clone(),origin:target.origin.clone(),user_id:"77".into(),login:"test-actor".into(),method:ForgeAuthMethod::ScopedToken,scopes:vec![],installations:vec![],verified_ms:1,scope:ForgeCredentialScope::ThisMachine,state:ForgeAccountState::Ready,source_machine:None,authorization_generation:1, installation_access: Vec::new(), app_install_url: None };
    if core.forge_account(&account.id).unwrap().is_none() { assert!(core.compare_exchange_forge_account(None,&account).unwrap()); }
    let actor_binding = core.bind_forge_actor(&target.repository_ref(),&target.account).unwrap();
    let thread = crate::ThreadId::new(&slot.association.thread_id);
    let owner = ForgeApprovalOwner {server_id:"isolated189".into(),machine_id:"local:isolated189".into(),subject:ForgeApprovalSubject::Thread {thread_id:thread.to_string()},controller:None,principal:ForgeMutationOwner::Rpc {session_id:"authenticated-regression-user".into()}};
    let payload = ForgeMutationPayload::Issue {mutation:ForgeIssueMutation::Comment {body:slot.desired_body.clone()}};
    let identity = ForgeMutationIdentity {operation_id:crate::OperationId::generate().to_string(),command_id:slot.command_id.clone(),subject:owner.subject.clone(),owner:owner.principal.clone(),actor:ForgeActingIdentity {origin:target.origin.clone(),account:target.account.clone(),user_id:"77".into(),login:"test-actor".into(),authorization_generation:1,binding_generation:Some(actor_binding.generation)},context:ForgeCacheContext {repository:target.repository_ref(),account:target.account.clone(),authorization_generation:1,binding_generation:Some(actor_binding.generation),origin_revision:1,ca_policy:None},target:target.clone(),payload_digest:format!("{:x}",Sha256::digest(serde_json::to_vec(&payload).unwrap())),payload,precondition:ForgeMutationPrecondition::UpdatedAt {value:"2026-10-12T01:00:00Z".into()}};
    (identity, owner)
}
fn unbound_operation(core: &Core, slot: &TaskPublication) -> (ForgeApprovalView, ForgeApprovalOwner) {
    let (identity, owner) = operation_identity(core, slot);
    let view = core.forge_approval_prepare(&identity,&owner,1000,||100,||true).unwrap();
    (view, owner)
}
fn prepared(core: &Core, slot: &TaskPublication) -> (TaskPublication, ForgeApprovalView, ForgeApprovalOwner) {
    let (view, owner) = unbound_operation(core, slot);
    (core.task_publication_bind(slot, &view.operation, 101).unwrap(), view, owner)
}
fn approve(core: &Core, view: &ForgeApprovalView, owner: &ForgeApprovalOwner, approve: bool) {
    core.forge_approval_decide(owner,&ForgeApprovalAnswer {operation_id:view.operation.identity.operation_id.clone(),digest:view.approval.binding.digest.clone(),decision:if approve {ForgeApprovalDecision::Approve {destructive_confirmation:None}} else {ForgeApprovalDecision::Deny}},||102,||true).unwrap();
}
/// The attempt thread's native session, as the runtime records it on launch.
fn native_binding(core: &Core, attempt: &TaskAttempt) -> crate::BindingId {
    let binding = crate::BindingId::generate();
    core.apply(Some(&crate::ThreadId::new(&attempt.association.thread_id)),&crate::CommandId::generate(),vec![crate::DecidedEvent::BindingActivated {
        binding_id:binding.clone(),session:noli_protocol::NativeSessionId::new(binding.as_str()),handle:noli_protocol::ResumeHandle(json!({})),parent:None,branched_from:None,
    }],vec![]).unwrap();
    binding
}
/// A relaunched native process records its first event under the next generation.
fn relaunch(core: &Core, attempt: &TaskAttempt, binding: &crate::BindingId, generation: i64) {
    core.record_observed(&crate::ThreadId::new(&attempt.association.thread_id),&[crate::ObservedEvent {
        binding_id:binding.clone(),generation:Some(generation),event:noli_protocol::AgentEvent::HistoryLeafChanged {leaf:None},
    }]).unwrap();
}
/// Prepare and bind the slot's comment under the native owner of `generation`.
/// Returns that owner and the authenticated user who may decide for it.
fn native_prepared(core: &Core, slot: &TaskPublication, binding: &crate::BindingId, generation: i64)
    -> (TaskPublication, ForgeApprovalView, ForgeApprovalOwner, ForgeApprovalOwner) {
    let (mut identity, user) = operation_identity(core, slot);
    let mut owner = user.clone();
    owner.principal = ForgeMutationOwner::Native {binding_id:binding.to_string(),native_session_id:binding.to_string(),process_generation:generation,requester:None};
    identity.owner = owner.principal.clone();
    let view = core.forge_approval_prepare(&identity,&owner,1000,||100,||true).unwrap();
    (core.task_publication_bind(slot,&view.operation,101).unwrap(), view, owner, user)
}
#[test]
fn task_progress_duplicate_event_reuses_one_slot_and_command() {
    let core = Core::open_in_memory().unwrap(); let attempt = activate(&core);
    let first = reserved(reserve(&core,&attempt,1,"Working"));
    assert_eq!(reserve(&core,&attempt,1,"Working"),PublicationAdmission::Existing(first.clone()));
    assert_eq!(reserve(&core,&attempt,2,"Waiting"),PublicationAdmission::Existing(first.clone()));
    assert_eq!(core.task_publication_status(&attempt.association.attempt_id,PublicationKind::Progress).unwrap(),Some(first));
}
#[test]
fn task_progress_restart_keeps_unsent_command_and_lost_receipt() {
    let temp = tempfile::tempdir().unwrap(); let path = temp.path().join("private189.sqlite");
    let core = Core::open(&path).unwrap(); let attempt = activate(&core);
    let first = reserved(reserve(&core,&attempt,1,"Working"));
    let uncertain = core.task_publication_uncertain(&first,false,21).unwrap();
    drop(core);
    let reopened = Core::open(&path).unwrap();
    assert_eq!(reserve(&reopened,&attempt,2,"Waiting"),PublicationAdmission::Existing(uncertain.clone()));
    assert_eq!(uncertain.command_id,first.command_id);
    assert_eq!(uncertain.status,PublicationStatus::ReconciliationRequired);
}
#[test]
fn task_progress_denial_does_not_prompt_again_for_identical_content() {
    let core = Core::open_in_memory().unwrap(); let attempt = activate(&core);
    let first = reserved(reserve(&core,&attempt,1,"Working"));
    let (pending,view,owner) = prepared(&core,&first);
    approve(&core,&view,&owner,false);
    let denied = core.task_publication_denied(&pending,103).unwrap();
    assert_eq!(reserve(&core,&attempt,2,"Working"),PublicationAdmission::Existing(denied));
    let changed = reserved(reserve(&core,&attempt,3,"Waiting"));
    assert_ne!(first.command_id,changed.command_id);
}
#[test]
fn task_progress_off_does_not_create_a_slot_and_fences_policy_revision() {
    let core = Core::open_in_memory().unwrap(); let attempt = activate(&core);
    let policy = core.task_progress_set_policy(&attempt.association,0,ProgressPolicy::Off).unwrap();
    assert_eq!(policy.revision,1);
    assert_eq!(reserve(&core,&attempt,1,"Working"),PublicationAdmission::Off);
    assert!(core.task_publication_status(&attempt.association.attempt_id,PublicationKind::Progress).unwrap().is_none());
    assert!(core.task_progress_set_policy(&attempt.association,0,ProgressPolicy::ScopedGrant).is_err());
}
#[test]
fn task_progress_rejects_stale_admission_and_injected_marker() {
    let core = Core::open_in_memory().unwrap(); let attempt = activate(&core);
    let admission = core.task_admission(&attempt.association.attempt_id).unwrap().unwrap();
    let marker = publication_marker(&attempt.association.attempt_id,PublicationKind::Progress).unwrap();
    assert!(core.task_publication_reserve(&attempt.association,admission.revision,PublicationKind::Progress,1,&format!("{marker}\n{marker}"),20).is_err());
    core.task_admission_begin_stop(&attempt.association.attempt_id,admission.revision,22).unwrap();
    assert!(core.task_publication_reserve(&attempt.association,admission.revision,PublicationKind::Progress,1,&marker,23).is_err());
}
#[test]
fn task_progress_cas_rejects_stale_receipt_and_never_changes_issue_state() {
    let core = Core::open_in_memory().unwrap(); let attempt = activate(&core);
    let first = reserved(reserve(&core,&attempt,1,"Working"));
    core.task_publication_uncertain(&first,false,21).unwrap();
    assert!(core.task_publication_denied(&first,22).is_err());
    assert_eq!(core.task_attempt(&attempt.association.attempt_id).unwrap().unwrap(),attempt);
}

#[test]
fn task_progress_published_no_change_has_real_acknowledged_evidence() {
    let core = Core::open_in_memory().unwrap(); let attempt = activate(&core);
    let first = reserved(reserve(&core,&attempt,1,"Working"));
    let (pending,view,owner) = prepared(&core,&first); approve(&core,&view,&owner,true);
    let dispatched = core.forge_approval_claim(&view.operation,&owner,&ForgeDispatchAuthorization::Approval,||103,||true).unwrap();
    let mut handle = first.association.issue.clone(); handle.kind = ForgeResourceKind::Comment;
    handle.resource = ForgeResourceId::Gitlab {id:"300".into(),number:Some("9".into())}; handle.web_url.push_str("#note_300");
    let marker = format!("<!-- noli-op:{}:{} -->",view.operation.identity.operation_id,view.operation.identity.payload_digest);
    let evidence = ForgeMutationEvidence::Issue {evidence:ForgeIssueWriteEvidence::Text {result:handle.clone(),native_id:"300".into(),author_id:"77".into(),marker:marker.clone()}};
    let acknowledged = core.forge_mutation_transition(&dispatched,ForgeMutationState::Acknowledged,Some(&evidence),None,104).unwrap();
    let observed = ForgeIssueCommentObservation {handle,author_id:"77".into(),body:format!("{}\n\n{marker}",first.desired_body),updated_at:"2026-10-12T01:01:00Z".into()};
    let published = core.task_publication_acknowledged(&pending,&acknowledged,&observed,105).unwrap();
    assert_eq!(published.published_body.as_deref(),Some(observed.body.as_str()));
    assert_eq!(reserve(&core,&attempt,2,"Working"),PublicationAdmission::Unchanged);
    assert_eq!(core.task_attempt(&attempt.association.attempt_id).unwrap().unwrap(),attempt);
}

#[test]
fn task_progress_final_send_rechecks_off_policy_and_stopped_admission() {
    for stop in [false,true] {
        let core = Core::open_in_memory().unwrap(); let attempt = activate(&core);
        let first = reserved(reserve(&core,&attempt,1,"Working")); let (_,view,owner) = prepared(&core,&first);
        approve(&core,&view,&owner,true);
        if stop { core.task_admission_begin_stop(&attempt.association.attempt_id,first.admission_revision,103).unwrap(); }
        else { core.task_progress_set_policy(&attempt.association,0,ProgressPolicy::Off).unwrap(); }
        assert!(core.forge_approval_claim(&view.operation,&owner,&ForgeDispatchAuthorization::Approval,||104,||true).is_err());
        assert_eq!(core.forge_mutation(&view.operation.identity.operation_id).unwrap().unwrap().state,ForgeMutationState::Prepared);
    }
}

#[test]
fn task_progress_restart_adopts_common_receipt_without_an_agent_or_resend() {
    let directory = tempfile::tempdir().unwrap(); let database = directory.path().join("restart-receipt.sqlite");
    let core = Core::open(&database).unwrap(); let attempt = activate(&core);
    let first = reserved(reserve(&core, &attempt, 1, "Working"));
    let (_, view, owner) = prepared(&core, &first); approve(&core, &view, &owner, true);
    let sent = core.forge_approval_claim(&view.operation, &owner, &ForgeDispatchAuthorization::Approval, || 103, || true).unwrap();
    let mut handle = first.association.issue.clone(); handle.kind = ForgeResourceKind::Comment;
    handle.resource = ForgeResourceId::Gitlab { id: "301".into(), number: Some("9".into()) }; handle.web_url.push_str("#note_301");
    let marker = format!("<!-- noli-op:{}:{} -->", sent.identity.operation_id, sent.identity.payload_digest);
    let evidence = ForgeMutationEvidence::Issue { evidence: ForgeIssueWriteEvidence::Text {
        result: handle.clone(), native_id: "301".into(), author_id: "77".into(), marker: marker.clone(),
    } };
    let receipt = core.forge_mutation_transition(&sent, ForgeMutationState::Acknowledged, Some(&evidence), None, 104).unwrap();
    drop(core);
    let reopened = Core::open(&database).unwrap();
    let adopted = reopened.task_publication_apply_receipt(&receipt, 105).unwrap().unwrap();
    assert_eq!(adopted.status, PublicationStatus::Published); assert_eq!(adopted.comment, Some(handle));
    assert_eq!(adopted.published_body, Some(format!("{}\n\n{marker}", first.desired_body)));
    assert_eq!(reopened.task_publication_apply_receipt(&receipt, 106).unwrap(), Some(adopted.clone()));
    assert_eq!(reserve(&reopened, &attempt, 2, "Working"), PublicationAdmission::Unchanged);
    let changed = reserved(reserve(&reopened, &attempt, 3, "Waiting"));
    assert_eq!(changed.comment, adopted.comment); assert_ne!(changed.command_id, first.command_id);
    assert_eq!(reopened.task_attempt(&attempt.association.attempt_id).unwrap().unwrap(), attempt);
}

#[test]
fn task_progress_denied_receipt_settles_without_native_attachment() {
    let core = Core::open_in_memory().unwrap(); let attempt = activate(&core);
    let first = reserved(reserve(&core, &attempt, 1, "Working"));
    let (_, view, owner) = prepared(&core, &first); approve(&core, &view, &owner, false);
    let denied = core.task_publication_apply_receipt(&view.operation, 104).unwrap().unwrap();
    assert_eq!(denied.status, PublicationStatus::Denied);
    assert_eq!(reserve(&core, &attempt, 2, "Working"), PublicationAdmission::Existing(denied));
    assert_eq!(core.forge_mutation(&view.operation.identity.operation_id).unwrap().unwrap().state, ForgeMutationState::Prepared);
}

#[test]
fn task_progress_restart_recovers_prepared_but_unbound_operation() {
    let directory = tempfile::tempdir().unwrap(); let database = directory.path().join("unbound.sqlite");
    let core = Core::open(&database).unwrap(); let attempt = activate(&core);
    let first = reserved(reserve(&core, &attempt, 1, "Working"));
    let (view, owner) = unbound_operation(&core, &first);
    approve(&core, &view, &owner, false);
    drop(core);
    let reopened = Core::open(&database).unwrap();
    let adopted = reopened.task_publication_apply_receipt(&view.operation, 104).unwrap().unwrap();
    assert_eq!(adopted.operation_id.as_deref(), Some(view.operation.identity.operation_id.as_str()));
    assert_eq!(adopted.status, PublicationStatus::Denied);
    assert_eq!(adopted.command_id, first.command_id);
    assert_eq!(reserve(&reopened, &attempt, 2, "Working"), PublicationAdmission::Existing(adopted));
}

#[test]
fn task_progress_projects_unknown_and_terminal_journal_without_attachment() {
    for terminal in [ForgeMutationState::Failed, ForgeMutationState::Conflict] {
        let core = Core::open_in_memory().unwrap(); let attempt = activate(&core);
        let first = reserved(reserve(&core, &attempt, 1, "Working"));
        let (_, view, owner) = prepared(&core, &first);
        approve(&core, &view, &owner, true);
        let sent = core.forge_approval_claim(&view.operation, &owner, &ForgeDispatchAuthorization::Approval, || 103, || true).unwrap();
        if terminal == ForgeMutationState::Conflict {
            let unknown = core.forge_mutation_transition(&sent, ForgeMutationState::Unknown, None, Some("Response lost"), 104).unwrap();
            let slot = core.task_publication_apply_receipt(&unknown, 105).unwrap().unwrap();
            assert_eq!(slot.status, PublicationStatus::ReconciliationRequired);
            assert!(core.task_publication_apply_receipt(&sent, 106).is_err(), "Stale journal revision cannot settle a slot");
            let conflict = core.forge_mutation_transition(&unknown, terminal, None, Some("Ambiguous marker"), 107).unwrap();
            let slot = core.task_publication_apply_receipt(&conflict, 108).unwrap().unwrap();
            assert_eq!(slot.status, PublicationStatus::Conflict);
            assert_eq!(core.task_publication_apply_receipt(&conflict, 109).unwrap(), Some(slot));
        } else {
            let failed = core.forge_mutation_transition(&sent, terminal, None, Some("Write rejected"), 104).unwrap();
            let slot = core.task_publication_apply_receipt(&failed, 105).unwrap().unwrap();
            assert_eq!(slot.status, PublicationStatus::Conflict);
            assert_eq!(reserve(&core, &attempt, 2, "Waiting"), PublicationAdmission::Existing(slot));
        }
        assert_eq!(core.task_attempt(&attempt.association.attempt_id).unwrap().unwrap(), attempt);
    }
}

/// Cancelled and expired approvals are known unsent, so the next pass reserves a
/// fresh command instead of leaving the slot stuck in Conflict (#234). Revocation
/// is the user's decision and stays terminal.
#[test]
fn task_progress_cancelled_and_expired_approvals_are_replaced_but_revoked_stays_terminal() {
    for reason in ["cancelled", "revoked", "expired"] {
        let core = Core::open_in_memory().unwrap(); let attempt = activate(&core);
        let first = reserved(reserve(&core, &attempt, 1, "Working"));
        let (_, view, owner) = prepared(&core, &first);
        let operation_id = view.operation.identity.operation_id.clone();
        let now = match reason {
            "cancelled" => { core.forge_approval_cancel(&owner, &operation_id, 102).unwrap(); 103 },
            "revoked" => { core.forge_approval_revoke(&owner, &operation_id, || true).unwrap(); 103 },
            _ => 1000,
        };
        let actual = core.forge_mutation(&operation_id).unwrap().unwrap();
        let slot = core.task_publication_apply_receipt(&actual, now).unwrap().unwrap();
        assert_eq!(slot.status, PublicationStatus::Conflict);
        assert_eq!(slot.operation_id.as_deref(), Some(actual.identity.operation_id.as_str()));
        assert!(core.forge_approval_claim(&actual, &owner, &ForgeDispatchAuthorization::Approval, || now, || true).is_err());
        let admission = reserve_at(&core, &attempt, 2, "Waiting", now);
        if reason == "revoked" {
            assert_eq!(admission, PublicationAdmission::Existing(slot), "{reason}");
            continue;
        }
        let PublicationAdmission::Replaced { slot: fresh, cancelled } = admission else { panic!("{reason}: expected a fresh reservation, got {admission:?}") };
        // Only the expired approval was still live; this reservation cancelled it.
        assert_eq!(cancelled, (reason == "expired").then(|| operation_id.clone()), "{reason}");
        assert_ne!(fresh.command_id, first.command_id, "{reason}");
        assert_eq!((fresh.status, fresh.operation_id.as_deref(), fresh.revision), (PublicationStatus::AwaitingApproval, None, slot.revision + 1), "{reason}");
        assert_eq!(core.forge_approval(&operation_id).unwrap().unwrap().state, ForgeApprovalState::Cancelled, "{reason}");
        let retired = core.forge_mutation(&operation_id).unwrap().unwrap();
        assert_eq!((retired.state, retired.detail.as_deref()), (ForgeMutationState::Failed, Some("Cancelled before dispatch.")), "{reason}");
        assert!(core.forge_approval_claim(&retired, &owner, &ForgeDispatchAuthorization::Approval, || now, || true).is_err(), "{reason}");
        // The retired operation no longer names any slot, so its receipt cannot touch the fresh one.
        assert_eq!(core.task_publication_apply_receipt(&retired, now).unwrap(), None, "{reason}");
        assert_eq!(reserve_at(&core, &attempt, 2, "Waiting", now), PublicationAdmission::Existing(fresh), "{reason}");
    }
}

/// #234: a native-owned Ask approval outstanding when the process generation
/// changes (quit/relaunch, Stop/Resume, crash) can never be decided or sent.
/// The next pass cancels it and enrolls a fresh approval the user can decide.
#[test]
fn task_progress_restart_with_pending_native_approval_enrolls_a_fresh_decidable_one() {
    for decided in [false, true] {
        let directory = tempfile::tempdir().unwrap(); let database = directory.path().join("stale-owner.sqlite");
        let core = Core::open(&database).unwrap(); let attempt = activate(&core);
        let binding = native_binding(&core, &attempt);
        let first = reserved(reserve(&core, &attempt, 1, "Working"));
        let (pending, view, owner, user) = native_prepared(&core, &first, &binding, 0);
        let operation_id = view.operation.identity.operation_id.clone();
        if decided { approve(&core, &view, &user, true); }
        // While its owner is live, a pass keeps the outstanding approval.
        assert_eq!(reserve(&core, &attempt, 2, "Waiting"), PublicationAdmission::Existing(pending.clone()), "decided={decided}");
        drop(core);
        let core = Core::open(&database).unwrap();
        relaunch(&core, &attempt, &binding, 1);
        let stale = ForgeApprovalAnswer { operation_id: operation_id.clone(), digest: view.approval.binding.digest.clone(),
            decision: ForgeApprovalDecision::Approve { destructive_confirmation: None } };
        if !decided { assert!(core.forge_approval_decide(&user, &stale, || 102, || true).is_err(), "the old owner's approval cannot be decided"); }
        assert!(core.forge_approval_claim(&view.operation, &owner, &ForgeDispatchAuthorization::Approval, || 102, || true).is_err());
        // Same rendered content: the replacement does not depend on a body change.
        let admission = reserve(&core, &attempt, 3, "Working");
        let PublicationAdmission::Replaced { slot: fresh, cancelled } = admission else { panic!("decided={decided}: expected a fresh reservation, got {admission:?}") };
        assert_eq!(cancelled.as_deref(), Some(operation_id.as_str()));
        assert_ne!(fresh.command_id, first.command_id);
        assert_eq!((fresh.status, fresh.operation_id.as_deref(), fresh.desired_body.as_str()), (PublicationStatus::AwaitingApproval, None, first.desired_body.as_str()));
        assert_eq!(core.forge_approval(&operation_id).unwrap().unwrap().state, ForgeApprovalState::Cancelled);
        assert_eq!(core.forge_mutation(&operation_id).unwrap().unwrap().state, ForgeMutationState::Failed);
        // The current generation's owner enrolls a fresh approval that the user decides and that sends once.
        let (_, renewed, current, user) = native_prepared(&core, &fresh, &binding, 1);
        assert_ne!(renewed.operation.identity.operation_id, operation_id);
        approve(&core, &renewed, &user, true);
        let sent = core.forge_approval_claim(&renewed.operation, &current, &ForgeDispatchAuthorization::Approval, || 103, || true).unwrap();
        assert_eq!(sent.state, ForgeMutationState::Dispatched);
        assert_eq!(core.conn().query_row("SELECT count(*) FROM forge_write_claims", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
    }
}

/// A dispatched or uncertain operation is never cancelled, replaced or replayed,
/// even after its native owner's generation is gone.
#[test]
fn task_progress_stale_owner_never_cancels_or_replays_dispatched_or_unknown() {
    for unknown in [false, true] {
        let core = Core::open_in_memory().unwrap(); let attempt = activate(&core);
        let binding = native_binding(&core, &attempt);
        let first = reserved(reserve(&core, &attempt, 1, "Working"));
        let (_, view, owner, user) = native_prepared(&core, &first, &binding, 0);
        approve(&core, &view, &user, true);
        let mut sent = core.forge_approval_claim(&view.operation, &owner, &ForgeDispatchAuthorization::Approval, || 103, || true).unwrap();
        if unknown { sent = core.forge_mutation_transition(&sent, ForgeMutationState::Unknown, None, Some("Response lost"), 104).unwrap(); }
        let slot = core.task_publication_apply_receipt(&sent, 105).unwrap().unwrap();
        relaunch(&core, &attempt, &binding, 1);
        let approval = core.forge_approval(&sent.identity.operation_id).unwrap().unwrap();
        assert_eq!(approval.state, ForgeApprovalState::Consumed);
        for (event, text, now) in [(2, "Working", 106), (3, "Waiting", 107), (4, "Waiting", 5000)] {
            assert_eq!(reserve_at(&core, &attempt, event, text, now), PublicationAdmission::Existing(slot.clone()), "unknown={unknown} {text}@{now}");
        }
        assert_eq!(core.forge_mutation(&sent.identity.operation_id).unwrap(), Some(sent.clone()));
        assert_eq!(core.forge_approval(&sent.identity.operation_id).unwrap(), Some(approval));
        assert_eq!(core.conn().query_row("SELECT count(*) FROM forge_mutations", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
    }
}

/// Runs `send` and `retire` on their own connections to one database file:
/// in the named order, or released together by a barrier.
fn interleave<S: Send, R: Send>(database: &std::path::Path, order: &str,
    send: impl FnOnce(&Core) -> S + Send, retire: impl FnOnce(&Core) -> R + Send) -> (S, R) {
    let open = || Core::open(database).unwrap();
    match order {
        "send-first" => { let sent = send(&open()); (sent, retire(&open())) },
        "retire-first" => { let retired = retire(&open()); (send(&open()), retired) },
        _ => {
            let barrier = std::sync::Barrier::new(2);
            let (open, barrier) = (&open, &barrier);
            std::thread::scope(|scope| {
                let sending = scope.spawn(move || { let core = open(); barrier.wait(); send(&core) });
                let retiring = scope.spawn(move || { let core = open(); barrier.wait(); retire(&core) });
                (sending.join().unwrap(), retiring.join().unwrap())
            })
        },
    }
}
fn claims(core: &Core) -> i64 {
    core.conn().query_row("SELECT count(*) FROM forge_write_claims", [], |row| row.get(0)).unwrap()
}

/// The dispatch claim (before the approval deadline) and a pass retiring the
/// expired approval (at it) each commit in one IMMEDIATE transaction on their own
/// connection. A claimed write keeps its slot; a retired one can never be claimed.
#[test]
fn task_progress_retire_and_dispatch_claim_race_has_one_winner() {
    for order in ["send-first", "retire-first", "race", "race", "race", "race", "race", "race"] {
        let directory = tempfile::tempdir().unwrap(); let database = directory.path().join("claim-race.sqlite");
        let core = Core::open(&database).unwrap(); let attempt = activate(&core);
        let first = reserved(reserve(&core, &attempt, 1, "Working"));
        let (pending, view, owner) = prepared(&core, &first);
        approve(&core, &view, &owner, true);
        let operation_id = view.operation.identity.operation_id.clone();
        let claim = |core: &Core| core.forge_approval_claim(&view.operation, &owner, &ForgeDispatchAuthorization::Approval, || 999, || true).is_ok();
        let (claimed, admission) = interleave(&database, order, claim, |core| reserve_at(core, &attempt, 2, "Waiting", 1000));
        let operation = core.forge_mutation(&operation_id).unwrap().unwrap();
        if claimed {
            assert_eq!(admission, PublicationAdmission::Existing(pending.clone()), "{order}");
            assert_eq!((operation.state, claims(&core)), (ForgeMutationState::Dispatched, 1), "{order}");
            assert_eq!(core.forge_approval(&operation_id).unwrap().unwrap().state, ForgeApprovalState::Consumed, "{order}");
        } else {
            assert!(matches!(&admission, PublicationAdmission::Replaced { cancelled: Some(id), .. } if *id == operation_id), "{order}: {admission:?}");
            assert_eq!((operation.state, claims(&core)), (ForgeMutationState::Failed, 0), "{order}");
            assert!(!claim(&core), "{order}: a retired operation can never be claimed later");
        }
        match order { "send-first" => assert!(claimed), "retire-first" => assert!(!claimed), _ => {} }
    }
}

/// A user approval (then its send) races a pass retiring the expired approval.
/// The old write is either sent or replaced, never both and never neither.
#[test]
fn task_progress_retire_and_user_approval_never_both_send_and_replace() {
    for order in ["send-first", "approve-then-retire", "retire-first", "race", "race", "race", "race", "race", "race"] {
        let directory = tempfile::tempdir().unwrap(); let database = directory.path().join("approve-race.sqlite");
        let core = Core::open(&database).unwrap(); let attempt = activate(&core);
        let first = reserved(reserve(&core, &attempt, 1, "Working"));
        let (_, view, owner) = prepared(&core, &first);
        let operation_id = view.operation.identity.operation_id.clone();
        let answer = ForgeApprovalAnswer { operation_id: operation_id.clone(), digest: view.approval.binding.digest.clone(),
            decision: ForgeApprovalDecision::Approve { destructive_confirmation: None } };
        let decide = |core: &Core| core.forge_approval_decide(&owner, &answer, || 999, || true).is_ok();
        let claim = |core: &Core| core.forge_approval_claim(&view.operation, &owner, &ForgeDispatchAuthorization::Approval, || 999, || true).is_ok();
        let retire = |core: &Core| reserve_at(core, &attempt, 2, "Waiting", 1000);
        let (sent, admission) = if order == "approve-then-retire" {
            assert!(decide(&core));
            let admission = retire(&Core::open(&database).unwrap());
            (claim(&core), admission)
        } else {
            interleave(&database, order, |core| decide(core) && claim(core), retire)
        };
        let replaced = matches!(admission, PublicationAdmission::Replaced { .. });
        assert_ne!(sent, replaced, "{order}: sent={sent} admission={admission:?}");
        let operation = core.forge_mutation(&operation_id).unwrap().unwrap();
        assert_eq!((operation.state, claims(&core)), (if sent { ForgeMutationState::Dispatched } else { ForgeMutationState::Failed }, i64::from(sent)), "{order}");
        match order { "send-first" => assert!(sent), "approve-then-retire" | "retire-first" => assert!(replaced), _ => {} }
    }
}

#[test]
fn task_progress_stale_event_cannot_replace_the_pending_payload() {
    let core = Core::open_in_memory().unwrap(); let attempt = activate(&core);
    let first = reserved(reserve(&core, &attempt, 5, "Working"));
    let marker = publication_marker(&attempt.association.attempt_id, PublicationKind::Progress).unwrap();
    assert!(core.task_publication_reserve(&attempt.association, first.admission_revision, PublicationKind::Progress, 4, &format!("Waiting\n\n{marker}"), 21).is_err());
    assert!(core.task_publication_reserve(&attempt.association, first.admission_revision, PublicationKind::Progress, 5, &format!("Waiting\n\n{marker}"), 22).is_err());
    assert_eq!(core.task_publication_status(&attempt.association.attempt_id, PublicationKind::Progress).unwrap(), Some(first));
}

#[test]
fn task_progress_uses_journal_position_for_activity_only_notifications() {
    let core = Core::open_in_memory().unwrap(); let attempt = activate(&core);
    let thread = crate::ThreadId::new(&attempt.association.thread_id);
    let event = core.head().unwrap();
    let first = reserved(reserve(&core, &attempt, event.0, "Working"));
    let (_, view, owner) = prepared(&core, &first); approve(&core, &view, &owner, false);
    core.task_publication_apply_receipt(&view.operation, 104).unwrap().unwrap();
    let ownership_revision = core.thread(&thread).unwrap().revision;
    let activity_event = core.touch_thread(&thread).unwrap();
    assert_eq!(core.thread(&thread).unwrap().revision, ownership_revision);
    assert!(activity_event > event, "Actual journal position advances even when ownership revision does not");
    let next = reserved(reserve(&core, &attempt, activity_event.0, "Waiting"));
    assert_eq!(next.event_revision, activity_event.0);
    assert!(core.thread(&thread).unwrap().revision > ownership_revision, "Progress slot changes notify existing UI revision consumers atomically");
}

#[test]
fn task_progress_common_prepare_rejects_invalidated_reservations_without_effects() {
    for cause in ["off", "stopping", "target", "body", "command", "slot"] {
        let core = Core::open_in_memory().unwrap(); let attempt = activate(&core);
        let first = reserved(reserve(&core, &attempt, 1, "Working"));
        let (mut identity, owner) = operation_identity(&core, &first);
        match cause {
            "off" => { core.task_progress_set_policy(&attempt.association, 0, ProgressPolicy::Off).unwrap(); },
            "stopping" => { core.task_admission_begin_stop(&attempt.association.attempt_id, first.admission_revision, 99).unwrap(); },
            "target" => { identity.target.resource = ForgeResourceId::Gitlab { id: "190".into(), number: Some("10".into()) }; },
            "body" => { identity.payload = ForgeMutationPayload::Issue { mutation: ForgeIssueMutation::Comment { body: "Unreserved body".into() } }; },
            "command" => { identity.command_id.push_str("-unknown"); },
            _ => { core.task_publication_uncertain(&first, true, 99).unwrap(); },
        }
        identity.payload_digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&identity.payload).unwrap()));
        let before = core.task_publication_status(&attempt.association.attempt_id, PublicationKind::Progress).unwrap();
        assert!(core.forge_approval_prepare(&identity, &owner, 1000, || 100, || true).is_err(), "{cause}");
        assert!(core.forge_mutation(&identity.operation_id).unwrap().is_none(), "{cause}");
        assert!(core.forge_approval(&identity.operation_id).unwrap().is_none(), "{cause}");
        assert!(core.forge_pending_approval_snapshot(100).unwrap().0.is_empty(), "{cause}");
        assert_eq!(core.task_publication_status(&attempt.association.attempt_id, PublicationKind::Progress).unwrap(), before, "{cause}");
        assert_eq!(core.conn().query_row("SELECT count(*) FROM forge_mutations", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
    }
}

#[test]
fn task_progress_current_common_prepare_replays_exact_pending_command() {
    let core = Core::open_in_memory().unwrap(); let attempt = activate(&core);
    let first = reserved(reserve(&core, &attempt, 1, "Working"));
    let (identity, owner) = operation_identity(&core, &first);
    let view = core.forge_approval_prepare(&identity, &owner, 1000, || 100, || true).unwrap();
    let pending = core.task_publication_bind(&first, &view.operation, 101).unwrap();
    let replay = core.forge_approval_prepare(&identity, &owner, 1000, || 102, || true).unwrap();
    assert_eq!(replay.operation, view.operation);
    assert_eq!(core.task_publication_status(&attempt.association.attempt_id, PublicationKind::Progress).unwrap(), Some(pending));
    assert!(core.task_publication_bind(&first, &view.operation, 103).is_err(), "strict stale CAS remains an error");
}

#[test]
fn task_progress_claimed_receipt_still_settles_after_stop_and_off() {
    let core = Core::open_in_memory().unwrap(); let attempt = activate(&core);
    let first = reserved(reserve(&core, &attempt, 1, "Working"));
    let (_, view, owner) = prepared(&core, &first); approve(&core, &view, &owner, true);
    let sent = core.forge_approval_claim(&view.operation, &owner, &ForgeDispatchAuthorization::Approval, || 103, || true).unwrap();
    let stopping = core.task_admission_begin_stop(&attempt.association.attempt_id, first.admission_revision, 104).unwrap();
    let stopped = core.task_admission_confirm_stop(&stopping, 104).unwrap();
    assert_eq!(stopped.state, TaskAdmissionState::Stopped);
    core.task_progress_set_policy(&attempt.association, 0, ProgressPolicy::Off).unwrap();
    let mut handle = first.association.issue.clone(); handle.kind = ForgeResourceKind::Comment;
    handle.resource = ForgeResourceId::Gitlab { id: "302".into(), number: Some("9".into()) }; handle.web_url.push_str("#note_302");
    let marker = format!("<!-- noli-op:{}:{} -->", sent.identity.operation_id, sent.identity.payload_digest);
    let evidence = ForgeMutationEvidence::Issue { evidence: ForgeIssueWriteEvidence::Text {
        result: handle.clone(), native_id: "302".into(), author_id: "77".into(), marker,
    } };
    let receipt = core.forge_mutation_transition(&sent, ForgeMutationState::Acknowledged, Some(&evidence), None, 105).unwrap();
    let adopted = core.task_publication_apply_receipt(&receipt, 106).unwrap().unwrap();
    assert_eq!(adopted.status, PublicationStatus::Published);
    assert_eq!(adopted.comment, Some(handle));
    assert_eq!(core.task_publication_apply_receipt(&receipt, 107).unwrap(), Some(adopted));
}
