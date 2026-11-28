#![allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "../examples/forge_approvals_smoke.rs"]
mod smoke;
use noli_core::Core;
use noli_ui_api::*;
use sha2::{Digest, Sha256};

fn run(target: &ForgeResourceHandle) -> ForgeCiRun {
    let mut handle = target.clone(); handle.kind = ForgeResourceKind::Pipeline;
    handle.resource = ForgeResourceId::Gitlab { id:"501".into(),number:None };
    handle.web_url = "https://approval.example.test/group/repo/-/pipelines/501".into();
    ForgeCiRun { handle,name:"Deploy".into(),sha:"1".repeat(40),git_ref:"topic".into(),event:"api".into(),status:"manual".into(),conclusion:None,attempt:None,latest_attempt:None,suite_id:None,created_ms:Some(1),updated_ms:Some(2),referenced_workflows:vec![] }
}
fn job(run: &ForgeCiRun) -> ForgeCiJob {
    let mut handle = run.handle.clone(); handle.kind = ForgeResourceKind::Job;
    handle.resource = ForgeResourceId::Gitlab { id:"802".into(),number:None };
    handle.web_url = "https://approval.example.test/group/repo/-/jobs/802".into();
    ForgeCiJob { handle,run:run.handle.clone(),name:"Deploy".into(),stage:Some("deploy".into()),status:"manual".into(),conclusion:None,attempt:None,allow_failure:false,retried:false,failure_reason:None,steps:vec![] }
}
fn action_identity(scenario: &smoke::Scenario, action: ForgeCiAction) -> ForgeMutationIdentity {
    let mut identity = smoke::next(scenario);
    identity.target = action.job().map(|job| job.handle.clone()).or_else(|| action.run().map(|run| run.handle.clone())).unwrap_or_else(|| scenario.identity.target.clone());
    identity.payload = ForgeMutationPayload::Ci { action };
    identity.payload_digest = format!("{:x}",Sha256::digest(serde_json::to_vec(&identity.payload).unwrap()));
    identity.precondition = ForgeMutationPrecondition::Ci;
    identity
}
#[test]
fn denied_ci_actions_cannot_claim_send_or_borrow_low_impact_grants() {
    let core = Core::open_in_memory().unwrap(); let scenario = smoke::setup(&core,false).unwrap();
    let run = run(&scenario.identity.target); let job = job(&run);
    let grant = smoke::issue_grant(&core,&scenario,3,1000).unwrap();
    for action in [ForgeCiAction::CancelRun {run:run.clone()},ForgeCiAction::RetryRun {run:run.clone(),failed_only:true},ForgeCiAction::RetryJob {run:run.clone(),job:job.clone()},ForgeCiAction::PlayJob {run:run.clone(),job:job.clone()},ForgeCiAction::ApproveEnvironment {run:run.clone(),environment_id:"9".into(),deployment_id:Some("77".into())}] {
        let identity = action_identity(&scenario,action);
        let view = core.forge_approval_prepare(&identity,&scenario.owner,1000,||100,||true).unwrap();
        core.forge_approval_decide(&scenario.user,&smoke::answer(&view,false),||101,||true).unwrap();
        for authorization in [ForgeDispatchAuthorization::Approval,ForgeDispatchAuthorization::Grant {grant_id:grant.grant_id.clone()}] {
            assert!(core.forge_approval_claim(&view.operation,&scenario.owner,&authorization,||102,||true).is_err());
        }
        assert_eq!(core.forge_mutation(&identity.operation_id).unwrap().unwrap().state,ForgeMutationState::Prepared);
    }
    assert_eq!(core.forge_write_grant(&grant.grant_id).unwrap().unwrap().consumed,0);
}
#[test]
fn cancel_requires_exact_destructive_confirmation_and_manual_is_highest() {
    let core = Core::open_in_memory().unwrap(); let scenario = smoke::setup(&core,false).unwrap();
    let run = run(&scenario.identity.target); let job = job(&run);
    let identity = action_identity(&scenario,ForgeCiAction::CancelRun {run:run.clone()});
    let view = core.forge_approval_prepare(&identity,&scenario.owner,1000,||100,||true).unwrap();
    assert_eq!(view.approval.binding.tier,ForgeApprovalTier::Destructive);
    assert!(core.forge_approval_decide(&scenario.user,&smoke::answer(&view,true),||101,||true).is_err());
    let mut answer = smoke::answer(&view,true);
    answer.decision = ForgeApprovalDecision::Approve { destructive_confirmation:Some(ForgeDestructiveConfirmation {operation_id:identity.operation_id,digest:view.approval.binding.digest.clone()}) };
    core.forge_approval_decide(&scenario.user,&answer,||101,||true).unwrap();
    for action in [ForgeCiAction::PlayJob {run:run.clone(),job},ForgeCiAction::ApproveEnvironment {run,environment_id:"9".into(),deployment_id:Some("77".into())}] {
        assert_eq!(ForgeWriteClass::of(&ForgeMutationPayload::Ci {action}).tier(),ForgeApprovalTier::Highest);
    }
}
#[test]
fn retry_receipt_preserves_original_new_job_and_unknown_survives_restart() {
    let directory = tempfile::tempdir().unwrap(); let path = directory.path().join("ci-actions.db");
    let core = Core::open(&path).unwrap(); let scenario = smoke::setup(&core,false).unwrap();
    let run = run(&scenario.identity.target); let job = job(&run);
    let identity = action_identity(&scenario,ForgeCiAction::RetryJob {run:run.clone(),job:job.clone()});
    let view = core.forge_approval_prepare(&identity,&scenario.owner,1000,||100,||true).unwrap();
    core.forge_approval_decide(&scenario.user,&smoke::answer(&view,true),||101,||true).unwrap();
    let dispatched = core.forge_approval_claim(&view.operation,&scenario.owner,&ForgeDispatchAuthorization::Approval,||102,||true).unwrap();
    let unknown = core.forge_mutation_transition(&dispatched,ForgeMutationState::Unknown,None,Some("Lost native response"),103).unwrap();
    drop(core);
    let core = Core::open(&path).unwrap();
    assert!(core.forge_approval_claim(&unknown,&scenario.owner,&ForgeDispatchAuthorization::Approval,||104,||true).is_err());
    let mut new_job = job.handle.clone(); new_job.resource = ForgeResourceId::Gitlab {id:"803".into(),number:None};
    let evidence = ForgeCiActionEvidence::Retried {run:run.handle,original_attempt:None,new_attempt:None,original_job:Some(job.handle.clone()),new_job:Some(new_job)};
    let mut wrong = evidence.clone();
    if let ForgeCiActionEvidence::Retried {new_job,..} = &mut wrong { *new_job = Some(job.handle); }
    assert!(core.forge_mutation_transition(&unknown,ForgeMutationState::Acknowledged,Some(&ForgeMutationEvidence::Ci {evidence:wrong}),None,105).is_err());
    let acknowledged = core.forge_mutation_transition(&unknown,ForgeMutationState::Acknowledged,Some(&ForgeMutationEvidence::Ci {evidence:evidence.clone()}),None,105).unwrap();
    assert_eq!(acknowledged.evidence,Some(ForgeMutationEvidence::Ci {evidence}));
}

#[test]
fn gitlab_pipeline_retry_receipt_binds_the_same_pipeline_without_inventing_attempts_or_jobs() {
    let core = Core::open_in_memory().unwrap(); let scenario = smoke::setup(&core,false).unwrap();
    let run = run(&scenario.identity.target); let job = job(&run);
    let identity = action_identity(&scenario,ForgeCiAction::RetryRun {run:run.clone(),failed_only:true});
    let view = core.forge_approval_prepare(&identity,&scenario.owner,1000,||100,||true).unwrap();
    core.forge_approval_decide(&scenario.user,&smoke::answer(&view,true),||101,||true).unwrap();
    let dispatched = core.forge_approval_claim(&view.operation,&scenario.owner,&ForgeDispatchAuthorization::Approval,||102,||true).unwrap();
    let evidence = ForgeCiActionEvidence::Retried {run:run.handle.clone(),original_attempt:None,new_attempt:None,original_job:None,new_job:None};
    for wrong in [
        ForgeCiActionEvidence::Retried {run:run.handle.clone(),original_attempt:None,new_attempt:Some(1),original_job:None,new_job:None},
        ForgeCiActionEvidence::Retried {run:run.handle.clone(),original_attempt:None,new_attempt:None,original_job:Some(job.handle.clone()),new_job:None},
    ] {
        assert!(core.forge_mutation_transition(&dispatched,ForgeMutationState::Acknowledged,Some(&ForgeMutationEvidence::Ci {evidence:wrong}),None,103).is_err());
    }
    let acknowledged = core.forge_mutation_transition(&dispatched,ForgeMutationState::Acknowledged,Some(&ForgeMutationEvidence::Ci {evidence:evidence.clone()}),None,103).unwrap();
    assert_eq!(acknowledged.evidence,Some(ForgeMutationEvidence::Ci {evidence}));
}

#[test]
fn destructive_ci_controls_require_payload_bound_confirmation() {
    let core = Core::open_in_memory().unwrap(); let scenario = smoke::setup(&core,false).unwrap();
    let run = run(&scenario.identity.target); let job = job(&run);
    let workflow = ForgeCiWorkflowChoice {id:"42".into(),name:"Build".into(),path:".github/workflows/build.yml".into(),state:"active".into()};
    for action in [ForgeCiAction::DeleteRun {run:run.clone()},ForgeCiAction::ForceCancelRun {run:run.clone()},ForgeCiAction::ForceCancelJob {run:run.clone(),job},ForgeCiAction::SetWorkflowEnabled {workflow,enabled:false}] {
        let identity = action_identity(&scenario,action);
        let view = core.forge_approval_prepare(&identity,&scenario.owner,1000,||100,||true).unwrap();
        assert_eq!(view.approval.binding.tier,ForgeApprovalTier::Destructive);
        assert!(core.forge_approval_decide(&scenario.user,&smoke::answer(&view,true),||101,||true).is_err());
        let mut answer = smoke::answer(&view,true);
        answer.decision = ForgeApprovalDecision::Approve {destructive_confirmation:Some(ForgeDestructiveConfirmation {operation_id:identity.operation_id.clone(),digest:view.approval.binding.digest.clone()})};
        core.forge_approval_decide(&scenario.user,&answer,||101,||true).unwrap();
        let sent = core.forge_approval_claim(&view.operation,&scenario.owner,&ForgeDispatchAuthorization::Approval,||102,||true).unwrap();
        if let ForgeMutationPayload::Ci {action:ForgeCiAction::DeleteRun {..}} = &identity.payload {
            let wrong = ForgeMutationEvidence::Ci {evidence:ForgeCiActionEvidence::Deleted {run:run.handle.clone(),attempt:Some(99)}};
            assert!(core.forge_mutation_transition(&sent,ForgeMutationState::Acknowledged,Some(&wrong),None,103).is_err());
            let evidence = ForgeMutationEvidence::Ci {evidence:ForgeCiActionEvidence::Deleted {run:run.handle.clone(),attempt:run.attempt}};
            assert!(core.forge_mutation_transition(&sent,ForgeMutationState::Acknowledged,Some(&evidence),None,103).is_ok());
        }
    }
}
