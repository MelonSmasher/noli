//! Native TLS schedule reads, approval preflight, asynchronous receipts and no replay.
#![allow(clippy::unwrap_used,clippy::expect_used,clippy::panic)]
#[path="ci_native.rs"] mod reader_fixture;
#[path="support/ci_schedules_fixture.rs"] mod schedules;
use noli_forge::{ci_actions,ci_schedules,transport::ForgeRequester,ForgeError};
use noli_ui_api::*;
use reader_fixture::{Fixture,Result};
use serde_json::json;
use tokio_util::sync::CancellationToken;
async fn selected(f: &Fixture) -> Result<ForgeCiSchedule> {
    let response = ci_schedules::read(&f.client()?,&f.context(),&ForgeCiActionsRequest::Schedule {repository:schedules::repository(f),schedule_id:"13".into()},ForgeCiInputPolicy::default(),&CancellationToken::new()).await?;
    Ok(response.schedule.unwrap())
}
#[tokio::test]
async fn explicit_reads_redact_values_and_keep_exact_association_without_idle_io() -> Result<()> {
    let f = Fixture::start(ForgeKind::Gitlab).await?; schedules::seed(&f);
    let client = f.client()?; let cancel = CancellationToken::new(); let repository = schedules::repository(&f);
    let ordinary = ci_actions::action_options(&client,&f.context(),&ForgeCiSelection::default(),None,ForgeCiInputPolicy::default(),&cancel).await?;
    assert!(ordinary.schedules.is_empty()); assert!(!f.seen.lock().iter().any(|path|path.contains("pipeline_schedules")));
    let listed = ci_schedules::read(&client,&f.context(),&ForgeCiActionsRequest::Schedules {repository:repository.clone(),page:None},ForgeCiInputPolicy::default(),&cancel).await?;
    assert!(!listed.schedules[0].configuration_complete); assert!(listed.schedules[0].configuration_revision.is_empty());
    let schedule = selected(&f).await?; assert!(schedule.configuration_complete); assert!(!schedule.active);
    assert_eq!(schedule.owner_login.as_deref(),Some("fixture"));
    assert!(schedule.variables.iter().any(|field| field.name=="PIPELINE_TYPE"));
    let serialized = serde_json::to_string(&schedule)?;
    assert!(!serialized.contains(schedules::SECRET)); assert!(!serialized.contains("\"value\":"));
    let pipelines = ci_schedules::read(&client,&f.context(),&ForgeCiActionsRequest::SchedulePipelines {repository,schedule_id:"13".into(),page:None},ForgeCiInputPolicy::default(),&cancel).await?;
    assert_eq!(pipelines.schedule_pipelines.len(),1); assert!(pipelines.schedule_pipelines[0].same_resource(schedule.last_pipeline.as_ref().unwrap()));
    Ok(())
}
#[tokio::test]
async fn deleted_owner_remains_readable_without_authorizing_play() -> Result<()> {
    let f=Fixture::start(ForgeKind::Gitlab).await?; schedules::seed(&f);
    let mut orphan=schedules::schedule(); orphan["owner"]=serde_json::Value::Null;
    let mut owned=schedules::schedule(); owned["id"]=json!(14);
    f.set(schedules::ROOT,json!([orphan.clone(),owned]));
    f.set(&format!("{}/13",schedules::ROOT),orphan);
    let client=f.client()?; let cancel=CancellationToken::new(); let repository=schedules::repository(&f);
    let listed=ci_schedules::read(&client,&f.context(),&ForgeCiActionsRequest::Schedules {repository:repository.clone(),page:None},ForgeCiInputPolicy::default(),&cancel).await?;
    assert_eq!(listed.schedules.iter().map(|schedule|schedule.id.as_str()).collect::<Vec<_>>(),["13","14"]);
    assert_eq!(listed.schedules[1].owner_id,"19");
    let orphan=selected(&f).await?;
    assert!(orphan.owner_id.is_empty() && orphan.owner_login.is_none() && orphan.owner_name.is_none());
    assert!(!orphan.configuration_complete && orphan.configuration_revision.is_empty());
    assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&repository,&ForgeCiAction::PlaySchedule {schedule:orphan},&ForgeCiInputPolicy::default(),&cancel).await,Err(ForgeError::Unsupported(_))));
    assert_eq!(schedules::sends(&f),0); Ok(())
}
#[tokio::test]
async fn stale_values_owner_ref_account_and_repository_reject_without_effects() -> Result<()> {
    let f = Fixture::start(ForgeKind::Gitlab).await?; schedules::seed(&f);
    let client = f.client()?; let cancel = CancellationToken::new(); let schedule = selected(&f).await?;
    let target = schedules::repository(&f);
    let action = ForgeCiAction::PlaySchedule {schedule:schedule.clone()};
    assert!(ci_actions::prepare_action(&client,&f.context(),&target,&action,&ForgeCiInputPolicy::default(),&cancel).await?.is_mutation());
    for change in 0..4 {
        let mut value = schedules::schedule();
        match change {0=>value["variables"][1]["value"]=json!("changed-private-value"),1=>value["owner"]["id"]=json!(20),2=>value["ref"]=json!("moved"),_=>value["inputs"][0]["value"]=json!(false)}
        f.set(&format!("{}/13",schedules::ROOT),value);
        assert!(ci_actions::prepare_action(&client,&f.context(),&target,&action,&ForgeCiInputPolicy::default(),&cancel).await.is_err());
    }
    schedules::seed(&f);
    let mut ctx = f.context(); ctx.authorization_generation += 1;
    assert!(ci_actions::prepare_action(&client,&ctx,&target,&action,&ForgeCiInputPolicy::default(),&cancel).await.is_err());
    let mut wrong = target.clone(); wrong.account = ForgeAccountId("wrong".into());
    let before = f.seen.lock().len();
    assert!(ci_actions::prepare_action(&client,&f.context(),&wrong,&action,&ForgeCiInputPolicy::default(),&cancel).await.is_err());
    assert_eq!(before,f.seen.lock().len());
    wrong = target.clone(); wrong.resource=ForgeResourceId::Gitlab {id:"72".into(),number:None};
    assert!(ci_actions::prepare_action(&client,&f.context(),&wrong,&action,&ForgeCiInputPolicy::default(),&cancel).await.is_err());
    let mut hidden = schedules::schedule(); hidden.as_object_mut().unwrap().remove("inputs"); f.set(&format!("{}/13",schedules::ROOT),hidden);
    let hidden = selected(&f).await?; assert!(!hidden.configuration_complete);
    assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&target,&ForgeCiAction::PlaySchedule {schedule:hidden},&ForgeCiInputPolicy::default(),&cancel).await,Err(ForgeError::Unsupported(_))));
    let mut hidden = schedules::schedule(); hidden["variables"][1]["value"] = serde_json::Value::Null; f.set(&format!("{}/13",schedules::ROOT),hidden);
    let hidden = selected(&f).await?; assert!(!hidden.configuration_complete);
    assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&target,&ForgeCiAction::PlaySchedule {schedule:hidden},&ForgeCiInputPolicy::default(),&cancel).await,Err(ForgeError::Unsupported(_))));
    assert_eq!(schedules::sends(&f),0); Ok(())
}
#[tokio::test]
async fn accepted_is_not_created_pipeline_and_lost_receipt_never_replays() -> Result<()> {
    use std::sync::atomic::Ordering;
    let f = Fixture::start(ForgeKind::Gitlab).await?; schedules::seed(&f);
    let client = f.client()?; let cancel = CancellationToken::new(); let schedule = selected(&f).await?;
    let target = schedules::repository(&f); let action = ForgeCiAction::PlaySchedule {schedule:schedule.clone()};
    let request = ci_actions::prepare_action(&client,&f.context(),&target,&action,&ForgeCiInputPolicy::default(),&cancel).await?;
    let response = client.request(request,&cancel).await?;
    let evidence = ci_actions::decode_action_receipt(&f.origin,&f.context(),&action,&response)?.unwrap();
    assert!(matches!(evidence,ForgeCiActionEvidence::SchedulePlayAccepted {..})); assert!(evidence.matches(&action,&f.context()));
    assert_eq!(schedules::sends(&f),1);
    let observed = ci_schedules::read(&client,&f.context(),&ForgeCiActionsRequest::SchedulePipelines {repository:target.clone(),schedule_id:"13".into(),page:None},ForgeCiInputPolicy::default(),&cancel).await?;
    let ForgeResourceId::Gitlab {id,..} = &observed.schedule_pipelines[0].resource else {panic!("Expected GitLab pipeline")};
    assert_eq!(f.replies.lock()[&format!("/api/v4/projects/71/pipelines/{id}")].body["source"],"schedule");
    assert_eq!(f.replies.lock()[&format!("/api/v4/projects/71/pipelines/{id}/jobs?include_retried=true")].body[0]["name"],"check_new_releases");
    assert_eq!(f.replies.lock()[&format!("{}/13",schedules::ROOT)].body,schedules::schedule(),"Play must not edit configured values or activate the schedule");
    // Negative control: an API-source run cannot reproduce the schedule-only rule.
    client.request(noli_forge::transport::ApiRequest::mutation(noli_forge::transport::MutationMethod::Post,"projects/71/pipeline",Some(serde_json::to_vec(&json!({"ref":"topic","variables":[]}))?)),&cancel).await?;
    assert_eq!(f.replies.lock()["/api/v4/projects/71/pipelines/550"].body["source"],"api");
    assert_eq!(f.replies.lock()["/api/v4/projects/71/pipelines/550/jobs?include_retried=true"].body,json!([]));
    let pending=noli_forge::review_watch::read_run_native(&client,&f.context(),&observed.schedule_pipelines[0],None,&cancel).await?;
    assert!(!pending.green);
    {
        let mut replies=f.replies.lock();
        replies.get_mut(&format!("/api/v4/projects/71/pipelines/{id}")).unwrap().body["status"]=json!("success");
        replies.get_mut(&format!("/api/v4/projects/71/pipelines/{id}/jobs?include_retried=false")).unwrap().body[0]["status"]=json!("success");
    }
    let completed=noli_forge::review_watch::read_run_native(&client,&f.context(),&observed.schedule_pipelines[0],Some(&pending.cursor),&cancel).await?;
    assert!(completed.green);
    f.actions.drop_response.store(true,Ordering::SeqCst);
    let request = ci_actions::prepare_action(&client,&f.context(),&target,&action,&ForgeCiInputPolicy::default(),&cancel).await?;
    assert!(client.request(request,&cancel).await.is_err()); assert_eq!(schedules::sends(&f),2);
    let before=f.seen.lock().len(); assert!(ci_actions::reconcile_action(&client,&f.context(),&action,"19",0,&cancel).await?.is_none());
    assert_eq!(f.seen.lock().len(),before); assert_eq!(schedules::sends(&f),2);
    Ok(())
}

#[tokio::test]
async fn provider_diagnostics_permissions_and_moved_commits_fail_closed() -> Result<()> {
    let f=Fixture::start(ForgeKind::Gitlab).await?; schedules::seed(&f);
    let snapshot=selected(&f).await?; let client=f.client()?; let cancel=CancellationToken::new();
    let action=ForgeCiAction::PlaySchedule {schedule:snapshot}; let target=schedules::repository(&f);
    f.set("/api/v4/projects/71/repository/commits/refs%2Fheads%2Fmain",json!({"id":"2".repeat(40)}));
    assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&target,&action,&ForgeCiInputPolicy::default(),&cancel).await,Err(ForgeError::Conflict(_))));
    schedules::seed(&f);
    let mut root=f.replies.lock()["/api/v4/projects/71"].body.clone();root["permissions"]=json!({});f.set("/api/v4/projects/71",root);
    assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&target,&action,&ForgeCiInputPolicy::default(),&cancel).await,Err(ForgeError::PermissionDenied(_))));
    schedules::seed(&f);
    f.replies.lock().insert(format!("{}/13",schedules::ROOT),reader_fixture::Reply {status:403,body:json!({"message":schedules::SECRET}),link:None});
    let error=selected(&f).await.err().unwrap();assert!(!format!("{error:?}").contains(schedules::SECRET));
    assert_eq!(schedules::sends(&f),0);
    let github=Fixture::start(ForgeKind::Github).await?;let before=github.seen.lock().len();
    let result=ci_schedules::read(&github.client()?,&github.context(),&ForgeCiActionsRequest::Schedules {repository:github.run_handle(),page:None},ForgeCiInputPolicy::default(),&cancel).await;
    assert!(result.is_err());assert_eq!(github.seen.lock().len(),before);Ok(())
}
