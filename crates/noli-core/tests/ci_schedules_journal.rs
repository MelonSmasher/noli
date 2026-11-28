#![allow(clippy::unwrap_used,clippy::expect_used)]
#[path="../examples/forge_approvals_smoke.rs"] mod smoke;
use noli_core::Core;
use noli_ui_api::*;
use sha2::{Digest,Sha256};
fn identity(scenario: &smoke::Scenario) -> ForgeMutationIdentity {
    let mut identity=smoke::next(scenario);
    identity.target.kind = ForgeResourceKind::Repository;
    if let StableRepositoryId::Gitlab {project_id} = &identity.context.repository.id { identity.target.resource = ForgeResourceId::Gitlab {id:project_id.clone(),number:None}; }
    identity.target.web_url = "https://approval.example.test/group/repo".into();
    let schedule=ForgeCiSchedule {repository:identity.target.clone(),id:"13".into(),description:"Release".into(),git_ref:"refs/heads/main".into(),sha:"1".repeat(40),active:false,cron:"0 1 * * *".into(),cron_timezone:"UTC".into(),owner_id:"19".into(),owner_login:Some("fixture".into()),owner_name:None,variables:vec![ForgeCiScheduleField {name:"PIPELINE_TYPE".into(),field_type:"env_var".into()}],inputs:vec![],last_pipeline:None,configuration_complete:true,configuration_revision:"a".repeat(64)};
    identity.payload=ForgeMutationPayload::Ci {action:ForgeCiAction::PlaySchedule {schedule}};
    identity.payload_digest=format!("{:x}",Sha256::digest(serde_json::to_vec(&identity.payload).unwrap())); identity.precondition=ForgeMutationPrecondition::Ci; identity
}
#[test]
fn denied_schedule_cannot_claim_or_borrow_grant_and_stale_final_fence_rolls_back() {
    let core=Core::open_in_memory().unwrap(); let scenario=smoke::setup(&core,false).unwrap();
    let grant=smoke::issue_grant(&core,&scenario,2,1000).unwrap();
    let denied_identity=identity(&scenario); assert_eq!(ForgeWriteClass::of(&denied_identity.payload),ForgeWriteClass::CiTrigger);
    let view=core.forge_approval_prepare(&denied_identity,&scenario.owner,1000,||100,||true).unwrap();
    core.forge_approval_decide(&scenario.user,&smoke::answer(&view,false),||101,||true).unwrap();
    for authorization in [ForgeDispatchAuthorization::Approval,ForgeDispatchAuthorization::Grant {grant_id:grant.grant_id.clone()}] {
        assert!(core.forge_approval_claim(&view.operation,&scenario.owner,&authorization,||102,||true).is_err());
    }
    assert_eq!(core.forge_write_grant(&grant.grant_id).unwrap().unwrap().consumed,0);
    let next=identity(&scenario);
    let view=core.forge_approval_prepare(&next,&scenario.owner,1000,||100,||true).unwrap();
    core.forge_approval_decide(&scenario.user,&smoke::answer(&view,true),||101,||true).unwrap();
    assert!(core.forge_approval_claim(&view.operation,&scenario.owner,&ForgeDispatchAuthorization::Approval,||102,||false).is_err());
    assert_eq!(core.forge_mutation(&next.operation_id).unwrap().unwrap().state,ForgeMutationState::Prepared);
}
#[test]
fn acceptance_is_exact_and_unknown_survives_restart_without_replay() {
    let directory=tempfile::tempdir().unwrap(); let path=directory.path().join("schedules.db");
    let core=Core::open(&path).unwrap(); let scenario=smoke::setup(&core,false).unwrap();
    let mut ids=Vec::new();
    for accepted in [true,false] {
        let identity=identity(&scenario);
        let view=core.forge_approval_prepare(&identity,&scenario.owner,1000,||100,||true).unwrap();
        core.forge_approval_decide(&scenario.user,&smoke::answer(&view,true),||101,||true).unwrap();
        let sent=core.forge_approval_claim(&view.operation,&scenario.owner,&ForgeDispatchAuthorization::Approval,||102,||true).unwrap();
        let state=if accepted {ForgeMutationState::Acknowledged} else {ForgeMutationState::Unknown};
        let evidence=ForgeMutationEvidence::Ci {evidence:ForgeCiActionEvidence::SchedulePlayAccepted {repository:identity.target.clone(),schedule_id:"13".into()}};
        if accepted {
            let wrong=ForgeMutationEvidence::Ci {evidence:ForgeCiActionEvidence::SchedulePlayAccepted {repository:identity.target.clone(),schedule_id:"14".into()}};
            assert!(core.forge_mutation_transition(&sent,state,Some(&wrong),None,103).is_err());
        }
        let record=core.forge_mutation_transition(&sent,state,accepted.then_some(&evidence),None,103).unwrap();
        assert!(core.forge_approval_claim(&record,&scenario.owner,&ForgeDispatchAuthorization::Approval,||104,||true).is_err()); ids.push((record.identity.operation_id,state));
    }
    drop(core); let core=Core::open(&path).unwrap();
    for (id,state) in ids {let record=core.forge_mutation(&id).unwrap().unwrap();assert_eq!(record.state,state);assert!(core.forge_approval_claim(&record,&scenario.owner,&ForgeDispatchAuthorization::Approval,||105,||true).is_err());}
}
