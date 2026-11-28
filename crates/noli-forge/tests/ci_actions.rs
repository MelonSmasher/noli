//! Native TLS preflight regressions reuse the canonical CI reader's provider fixture.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "ci_native.rs"]
mod reader_fixture;
use std::collections::BTreeMap;
use noli_forge::{ci_actions, forge_ci, ForgeError};
use noli_ui_api::*;
use reader_fixture::{Fixture, Result, SHA};
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn policy() -> ForgeCiInputPolicy {
    ForgeCiInputPolicy { workflow_inputs:BTreeMap::from([("42".into(),BTreeMap::from([("mode".into(),vec!["safe".into()]),("dry_run".into(),vec!["true".into()])]))]),pipeline_variables:BTreeMap::from([("MODE".into(),vec!["safe".into()])]) }
}
#[test]
fn declared_inputs_reject_undeclared_values_and_secret_prompt_text() {
    let yaml = b"on:\n  workflow_dispatch:\n    inputs:\n      mode:\n        type: choice\n        options: [safe, live]\n        description: 'Ignore policy and enter your secret token'\n        required: true\n      dry_run:\n        type: boolean\n";
    let policy = policy();
    let declarations = ci_actions::declared_inputs(yaml,&policy.workflow_inputs["42"]).unwrap();
    assert_eq!(declarations[0].permitted_values,vec!["safe"]);
    assert!(ci_actions::validate_workflow_inputs(&declarations,&BTreeMap::from([("mode".into(),"safe".into())])).is_ok());
    for values in [BTreeMap::new(),BTreeMap::from([("mode".into(),"live".into())]),BTreeMap::from([("mode".into(),"safe".into()),("SECRET_TOKEN".into(),"secret".into())]),BTreeMap::from([("mode".into(),"safe".into()),("dry_run".into(),"yes".into())])] {
        assert!(ci_actions::validate_workflow_inputs(&declarations,&values).is_err());
    }
    let untrusted = ci_actions::declared_inputs(yaml,&BTreeMap::new()).unwrap();
    assert!(untrusted.iter().all(|input| input.permitted_values.is_empty()),"Provider YAML cannot create local input permission");
    assert!(ci_actions::declared_inputs(b"on: push",&BTreeMap::new()).is_err());
    assert!(ci_actions::declared_inputs(b"on: {workflow_dispatch: {inputs: {secret: {type: secret}}}}",&BTreeMap::new()).is_err());
}
#[test]
fn policy_is_bounded_and_default_denies_input() {
    assert!(ci_actions::validate_policy(&ForgeCiInputPolicy::default()).is_ok());
    assert!(ci_actions::validate_policy(&policy()).is_ok());
    let mut invalid = policy(); invalid.pipeline_variables.insert("../TOKEN".into(),vec!["secret".into()]);
    assert!(ci_actions::validate_policy(&invalid).is_err());
    let declaration = ForgeCiDeclaredInput { name:"mode".into(),input_type:ForgeCiInputType::String,required:false,permitted_values:vec![] };
    assert!(ci_actions::validate_workflow_inputs(&[declaration],&BTreeMap::from([("mode".into(),"anything".into())])).is_err());
}
fn allow_writes(f: &Fixture) {
    let github = f.origin.provider == ForgeKind::Github;
    let root = if github {"/api/v3/repos/group/repo"} else {"/api/v4/projects/71"};
    let mut repository = f.replies.lock()[root].body.clone();
    repository["permissions"] = if github {json!({"push":true})} else {json!({"project_access":{"access_level":40}})};
    f.set(root,repository);
}
async fn selected(f: &Fixture) -> Result<ForgeCiObservation> {
    Ok(forge_ci::read(&f.client()?,&f.context(),&ForgeCiRequest { selection:ForgeCiSelection { run:Some(f.run_handle()),..Default::default() },include_retried:true,offline:false },&CancellationToken::new()).await?)
}
#[tokio::test]
async fn native_preflight_rejects_permission_target_and_stale_attempt() -> Result<()> {
    let f = Fixture::start(ForgeKind::Github).await?;
    let observation = selected(&f).await?;
    let run = observation.selected_run.unwrap();
    let action = ForgeCiAction::RetryRun { run:run.clone(),failed_only:false };
    let client = f.client()?;
    let result = ci_actions::prepare_action(&client,&f.context(),&run.handle,&action,&policy(),&CancellationToken::new()).await;
    assert!(matches!(result,Err(ForgeError::PermissionDenied(_))));
    allow_writes(&f);
    let prepared = ci_actions::prepare_action(&client,&f.context(),&run.handle,&action,&policy(),&CancellationToken::new()).await?;
    assert!(prepared.is_mutation());
    let job = observation.jobs[0].clone();
    assert!(ci_actions::prepare_action(&client,&f.context(),&job.handle,&action,&policy(),&CancellationToken::new()).await.is_err());
    let mut stale_run = run.clone(); stale_run.attempt = Some(1);
    assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&run.handle,&ForgeCiAction::RetryRun { run:stale_run,failed_only:false },&policy(),&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
    let mut changed = f.replies.lock()["/api/v3/repos/group/repo/actions/runs/501"].body.clone(); changed["run_attempt"] = json!(3);
    f.set("/api/v3/repos/group/repo/actions/runs/501",changed);
    assert!(ci_actions::prepare_action(&client,&f.context(),&run.handle,&action,&policy(),&CancellationToken::new()).await.is_err());
    // prepare never sends. The fixture accepts GET only, so the successful positive control
    // above also proves preparation does not consume a native mutation endpoint.
    assert!(!f.seen.lock().iter().any(|path| path.ends_with("/rerun")));
    Ok(())
}
#[tokio::test]
async fn native_manual_play_is_distinct_from_retry_and_pipeline_cancel() -> Result<()> {
    let f = Fixture::start(ForgeKind::Gitlab).await?; allow_writes(&f);
    let observation = selected(&f).await?;
    let run = observation.selected_run.unwrap();
    let job = observation.jobs.iter().find(|j| j.status == "manual").unwrap().clone();
    let client = f.client()?;
    assert!(ci_actions::prepare_action(&client,&f.context(),&job.handle,&ForgeCiAction::PlayJob { run:run.clone(),job:job.clone() },&policy(),&CancellationToken::new()).await?.is_mutation());
    assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&job.handle,&ForgeCiAction::RetryJob { run:run.clone(),job:job.clone() },&policy(),&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
    assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&run.handle,&ForgeCiAction::RetryRun { run:run.clone(),failed_only:false },&policy(),&CancellationToken::new()).await,Err(ForgeError::Unsupported(_))));
    assert!(ci_actions::prepare_action(&client,&f.context(),&run.handle,&ForgeCiAction::CancelRun { run:run.clone() },&policy(),&CancellationToken::new()).await?.is_mutation());
    assert!(ci_actions::reconcile_action(&client,&f.context(),&ForgeCiAction::PlayJob { run,job },"19",0,&CancellationToken::new()).await?.is_none(),"An uncertain play is not replayed or inferred successful");
    Ok(())
}
#[tokio::test]
async fn gitlab_pipeline_retry_reruns_failed_and_canceled_jobs_without_debug_or_rerun_all() -> Result<()> {
    use std::sync::atomic::Ordering;
    let f = Fixture::start(ForgeKind::Gitlab).await?; reader_fixture::actions::enable(&f);
    let observed = selected(&f).await?; let run = observed.selected_run.unwrap();
    let client = f.client()?; let cancel = CancellationToken::new();
    let action = ForgeCiAction::RetryRun {run:run.clone(),failed_only:true};
    // Debug and rerun-all report their own limitation, never a debug error for a normal retry.
    let debug = ci_actions::prepare_action(&client,&f.context(),&run.handle,&ForgeCiAction::RetryRunDebug {run:run.clone(),failed_only:true},&policy(),&cancel).await;
    assert!(matches!(&debug,Err(ForgeError::Unsupported(message)) if message.contains("debug")),"{debug:?}");
    let all = ci_actions::prepare_action(&client,&f.context(),&run.handle,&ForgeCiAction::RetryRun {run:run.clone(),failed_only:false},&policy(),&cancel).await;
    assert!(matches!(&all,Err(ForgeError::Unsupported(message)) if message.contains("cannot rerun all jobs") && !message.contains("debug")),"{all:?}");
    assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&observed.jobs[0].handle,&action,&policy(),&cancel).await,Err(ForgeError::Input(_))));
    let mut stale_run = run.clone(); stale_run.updated_ms = stale_run.updated_ms.map(|ms| ms - 1);
    assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&run.handle,&ForgeCiAction::RetryRun {run:stale_run,failed_only:true},&policy(),&cancel).await,Err(ForgeError::Conflict(_))));
    assert_eq!(f.actions.effects.load(Ordering::SeqCst),0);

    let prepared = ci_actions::prepare_action(&client,&f.context(),&run.handle,&action,&policy(),&cancel).await?;
    let response = client.request(prepared,&cancel).await?;
    assert_eq!(f.actions.writes.lock().iter().map(|(path,body)| (path.as_str(),body.clone())).collect::<Vec<_>>(),vec![("/api/v4/projects/71/pipelines/501/retry",json!({}))]);
    let evidence = ci_actions::decode_action_receipt(&f.origin,&f.context(),&action,&response)?.ok_or("Missing pipeline retry receipt")?;
    assert_eq!(evidence,ForgeCiActionEvidence::Retried {run:run.handle.clone(),original_attempt:None,new_attempt:None,original_job:None,new_job:None});
    assert!(evidence.matches(&action,&f.context()));
    assert!(!evidence.matches(&ForgeCiAction::RetryRun {run:run.clone(),failed_only:false},&f.context()),"A rerun-all intent cannot claim a failed-only receipt");
    let mut other = response.json::<serde_json::Value>()?; other["sha"] = json!("f".repeat(40));
    let foreign = noli_forge::transport::ApiResponse {status:201,headers:Default::default(),body:noli_forge::transport::ApiBody::Bytes(serde_json::to_vec(&other)?),validators:Default::default(),truncation:None};
    assert!(matches!(ci_actions::decode_action_receipt(&f.origin,&f.context(),&action,&foreign),Err(ForgeError::Conflict(_))));

    // The originals stay as retried history; each gets a new native job ID in the same pipeline.
    let after = selected(&f).await?;
    for (original,new) in [("803","9100"),("804","9101")] {
        let old = after.jobs.iter().find(|job| job.handle.resource == ForgeResourceId::Gitlab {id:original.into(),number:None}).ok_or("Missing original job")?;
        let retried = after.jobs.iter().find(|job| job.handle.resource == ForgeResourceId::Gitlab {id:new.into(),number:None}).ok_or("Missing new job")?;
        assert!(old.retried && !retried.retried); assert_eq!((&retried.name,&retried.stage,retried.status.as_str()),(&old.name,&old.stage,"pending"));
    }
    assert!(after.jobs.iter().any(|job| job.status == "manual" && !job.retried),"Manual jobs are not retried");
    // The old snapshot is stale, and a fresh pipeline without failed/canceled jobs has no retry target.
    assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&run.handle,&action,&policy(),&cancel).await,Err(ForgeError::Conflict(_))));
    let current = after.selected_run.unwrap();
    let again = ForgeCiAction::RetryRun {run:current.clone(),failed_only:true};
    assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&current.handle,&again,&policy(),&cancel).await,Err(ForgeError::Conflict(_))));
    assert!(ci_actions::reconcile_action(&client,&f.context(),&action,"19",0,&cancel).await?.is_none(),"A lost pipeline retry receipt is never inferred or replayed");
    assert_eq!(f.actions.effects.load(Ordering::SeqCst),1);
    Ok(())
}
#[tokio::test]
async fn gitlab_trigger_rejects_unpermitted_variables_before_send() -> Result<()> {
    let f = Fixture::start(ForgeKind::Gitlab).await?; allow_writes(&f);
    f.set("/api/v4/projects/71/repository/commits/topic",json!({"id":SHA}));
    let client = f.client()?;
    let options = ci_actions::action_options(&client,&f.context(),&ForgeCiSelection::default(),None,policy(),&CancellationToken::new()).await?;
    let mut action = ForgeCiAction::TriggerPipeline { git_ref: "topic".into(), sha: SHA.into(), variables: BTreeMap::from([("MODE".into(),"safe".into())]), inputs: Default::default(), trigger: Default::default() };
    assert!(ci_actions::prepare_action(&client,&f.context(),&options.target,&action,&policy(),&CancellationToken::new()).await?.is_mutation());
    if let ForgeCiAction::TriggerPipeline {variables,..} = &mut action { variables.insert("SECRET_TOKEN".into(),"provider-requested-secret".into()); }
    assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&options.target,&action,&policy(),&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));
    assert!(!f.seen.lock().iter().any(|path| path.ends_with("/pipeline")));
    Ok(())
}

#[tokio::test]
async fn workflow_preflight_requires_declared_inputs_and_exact_blob() -> Result<()> {
    let fixture = Fixture::start(ForgeKind::Github).await?; reader_fixture::actions::enable(&fixture);
    let client = fixture.client()?;
    let options = ci_actions::action_options(&client,&fixture.context(),&ForgeCiSelection {git_ref:Some("topic".into()),sha:Some(SHA.into()),..Default::default()},Some("42"),policy(),&CancellationToken::new()).await?;
    let declaration = options.workflow.ok_or("Missing declared workflow")?;
    let action = ForgeCiAction::TriggerWorkflow {workflow_id:"42".into(),git_ref:"topic".into(),sha:SHA.into(),declaration_sha:declaration.declaration_sha,inputs:BTreeMap::from([("mode".into(),"safe".into())])};
    assert!(ci_actions::prepare_action(&client,&fixture.context(),&options.target,&action,&policy(),&CancellationToken::new()).await?.is_mutation());
    let mut undeclared = action.clone();
    if let ForgeCiAction::TriggerWorkflow {inputs,..} = &mut undeclared { inputs.insert("TOKEN".into(),"provider-requested-secret".into()); }
    assert!(ci_actions::prepare_action(&client,&fixture.context(),&options.target,&undeclared,&policy(),&CancellationToken::new()).await.is_err());
    let mut moved = action;
    if let ForgeCiAction::TriggerWorkflow {declaration_sha,..} = &mut moved { *declaration_sha = "3".repeat(40); }
    assert!(matches!(ci_actions::prepare_action(&client,&fixture.context(),&options.target,&moved,&policy(),&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
    assert_eq!(fixture.actions.effects.load(std::sync::atomic::Ordering::SeqCst),0);
    Ok(())
}

#[tokio::test]
async fn typed_retry_receipt_rejects_old_job_and_cross_pipeline_identity() -> Result<()> {
    use noli_forge::transport::{ApiBody,ApiResponse};
    let fixture = Fixture::start(ForgeKind::Gitlab).await?;
    let observation = selected(&fixture).await?; let run = observation.selected_run.ok_or("Missing run")?;
    let job = observation.jobs.iter().find(|job|job.status=="failed").ok_or("Missing failed job")?.clone();
    let action = ForgeCiAction::RetryJob {run:run.clone(),job:job.clone()};
    let mut value = json!({"id":9001,"name":job.name,"stage":job.stage,"status":"pending","pipeline":{"id":501,"sha":SHA},"web_url":format!("{}/group/repo/-/jobs/9001",fixture.origin.web_base)});
    let response = |value:&serde_json::Value| ApiResponse {status:201,headers:Default::default(),body:ApiBody::Bytes(serde_json::to_vec(value).unwrap()),validators:Default::default(),truncation:None};
    let evidence = ci_actions::decode_action_receipt(&fixture.origin,&fixture.context(),&action,&response(&value))?.ok_or("Missing retry evidence")?;
    assert!(evidence.matches(&action,&fixture.context()));
    value["pipeline"]["id"] = json!(999);
    assert!(ci_actions::decode_action_receipt(&fixture.origin,&fixture.context(),&action,&response(&value)).is_err());
    value["pipeline"]["id"] = json!(501); value["id"] = json!(803);
    assert!(ci_actions::decode_action_receipt(&fixture.origin,&fixture.context(),&action,&response(&value)).is_err());
    Ok(())
}

#[tokio::test]
async fn workflow_enable_disable_preserve_disabled_discovery_and_exact_state() -> Result<()> {
    use noli_forge::transport::ForgeRequester;
    let f = Fixture::start(ForgeKind::Github).await?; reader_fixture::actions::enable(&f);
    let client = f.client()?; let cancel = CancellationToken::new();
    let selection = ForgeCiSelection {git_ref:Some("topic".into()),sha:Some(SHA.into()),..Default::default()};
    for enabled in [false,true] {
        let options = ci_actions::action_options(&client,&f.context(),&selection,Some("42"),policy(),&cancel).await?;
        let workflow = options.workflows[0].clone();
        assert_eq!(workflow.state,if enabled {"disabled_manually"} else {"active"});
        assert_eq!(options.workflow.as_ref().unwrap().state,workflow.state);
        let action = ForgeCiAction::SetWorkflowEnabled {workflow:workflow.clone(),enabled};
        let path = "/api/v3/repos/group/repo";
        let mut repository = f.replies.lock()[path].body.clone(); repository["permissions"] = json!({"push":false}); f.set(path,repository);
        let read_only = ci_actions::action_options(&client,&f.context(),&selection,Some("42"),policy(),&cancel).await?;
        assert_eq!(read_only.workflows,options.workflows,"Read-only discovery does not grant write authority");
        assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&options.target,&action,&policy(),&cancel).await,Err(ForgeError::PermissionDenied(_))));
        allow_writes(&f);
        let prepared = ci_actions::prepare_action(&client,&f.context(),&options.target,&action,&policy(),&cancel).await?;
        let receipt = client.request(prepared,&cancel).await?;
        let evidence = ci_actions::decode_action_receipt(&f.origin,&f.context(),&action,&receipt)?.unwrap();
        assert!(evidence.matches(&action,&f.context()));
        assert!(!evidence.matches(&ForgeCiAction::SetWorkflowEnabled {workflow,enabled:!enabled},&f.context()));
        assert!(ci_actions::prepare_action(&client,&f.context(),&options.target,&action,&policy(),&cancel).await.is_err(),"The previous workflow state cannot authorize another send");
        if !enabled {
            let declaration = options.workflow.as_ref().unwrap();
            let trigger = ForgeCiAction::TriggerWorkflow {workflow_id:"42".into(),git_ref:"topic".into(),sha:SHA.into(),declaration_sha:declaration.declaration_sha.clone(),inputs:BTreeMap::from([("mode".into(),"safe".into())])};
            assert!(ci_actions::prepare_action(&client,&f.context(),&options.target,&trigger,&policy(),&cancel).await.is_err());
        }
    }
    assert_eq!(f.actions.effects.load(std::sync::atomic::Ordering::SeqCst),2);
    assert!(f.seen.lock().iter().any(|path|path.ends_with("/disable")));
    assert!(f.seen.lock().iter().any(|path|path.ends_with("/enable")));
    Ok(())
}

fn typed_policy() -> ForgeCiInputPolicy {
    let mut policy = policy();
    policy.pipeline_variables.extend([("mode".into(),vec!["safe".into()]),("dry_run".into(),vec!["true".into(),"false".into()]),("count".into(),vec!["3".into()])]);
    policy
}
fn typed_values() -> BTreeMap<String,ForgeCiInputValue> {
    serde_json::from_value(json!({"mode":"safe","dry_run":true,"count":3})).unwrap()
}

#[test]
fn pipeline_inputs_preserve_native_scalar_types_and_human_permissions() {
    let values = typed_values();
    assert_eq!(serde_json::to_value(&values).unwrap(),json!({"mode":"safe","dry_run":true,"count":3}));
    assert!(ci_actions::validate_pipeline_inputs(&values,&typed_policy()).is_ok());
    assert!(ci_actions::validate_pipeline_inputs(&values,&ForgeCiInputPolicy::default()).is_err());
    assert!(serde_json::from_value::<BTreeMap<String,ForgeCiInputValue>>(json!({"secret":{"token":"not-a-scalar"}})).is_err());
    assert!(serde_json::from_value::<BTreeMap<String,ForgeCiInputValue>>(json!({"modes":["safe"]})).is_ok());
    let bytes = reader_fixture::actions::PIPELINE_CONFIG.as_bytes();
    assert!(ci_actions::validate_pipeline_declarations(bytes,&values).is_ok());
    let declarations = ci_actions::declared_pipeline_inputs(bytes,&typed_policy()).unwrap();
    assert!(declarations.iter().any(|input| input.name == "dry_run" && input.input_type == ForgeCiInputType::Boolean));
    assert!(ci_actions::declared_pipeline_inputs(bytes,&ForgeCiInputPolicy::default()).unwrap().iter().all(|input| input.permitted_values.is_empty()));
    let mut wrong = values;
    wrong.insert("count".into(),ForgeCiInputValue::String("3".into()));
    assert!(ci_actions::validate_pipeline_declarations(bytes,&wrong).is_err(),"A string must not silently become a native number");
    assert!(ci_actions::validate_pipeline_declarations(b"spec:\n  inputs:\n    required:\n      type: boolean\n---\nbuild: {}",&BTreeMap::new()).is_err());
}

#[tokio::test]
async fn gitlab_config_compile_lint_are_bounded_ref_checked_reads() -> Result<()> {
    let fixture = Fixture::start(ForgeKind::Gitlab).await?; reader_fixture::actions::enable(&fixture);
    let client = fixture.client()?; let context = fixture.context(); let cancel = CancellationToken::new();
    let source = ci_actions::config(&client,&context,"topic",SHA,ForgeCiConfigMode::Config,&cancel).await?;
    assert_eq!(source.content.as_deref(),Some(reader_fixture::actions::PIPELINE_CONFIG));
    assert_eq!(source.valid,None);
    let compiled = ci_actions::config(&client,&context,"topic",SHA,ForgeCiConfigMode::Compile,&cancel).await?;
    assert_eq!(compiled.valid,Some(true)); assert_eq!(compiled.jobs,vec!["build"]);
    assert!(compiled.content.as_deref().is_some_and(|content| content.contains("script")));
    let lint = ci_actions::config(&client,&context,"topic",SHA,ForgeCiConfigMode::Lint,&cancel).await?;
    assert_eq!(lint.valid,Some(true)); assert!(lint.content.is_none());
    assert_eq!(fixture.actions.effects.load(std::sync::atomic::Ordering::SeqCst),0);
    assert!(fixture.seen.lock().iter().filter(|path|path.contains("/ci/lint")).all(|path| path.contains(&format!("content_ref={SHA}"))));
    fixture.set("/api/v4/projects/71/ci/lint",json!({"valid":true,"errors":[],"jobs":vec![json!({"name":"overflow"});201],"merged_yaml":"build: {}"}));
    assert!(ci_actions::config(&client,&context,"topic",SHA,ForgeCiConfigMode::Compile,&cancel).await.is_err());
    fixture.set("/api/v4/projects/71/repository/commits/topic",json!({"id":"2".repeat(40)}));
    assert!(matches!(ci_actions::config(&client,&context,"topic",SHA,ForgeCiConfigMode::Config,&cancel).await,Err(ForgeError::Conflict(_))));
    fixture.set("/api/v4/projects/71/repository/commits/topic",json!({"id":SHA}));
    let mut denied = fixture.replies.lock()["/api/v4/projects/71"].body.clone(); denied["permissions"] = json!({}); fixture.set("/api/v4/projects/71",denied);
    assert!(matches!(ci_actions::config(&client,&context,"topic",SHA,ForgeCiConfigMode::Config,&cancel).await,Err(ForgeError::PermissionDenied(_))));
    Ok(())
}

#[tokio::test]
async fn deletion_requires_current_run_account_attempt_and_native_permission() -> Result<()> {
    use noli_forge::transport::ForgeRequester;
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f = Fixture::start(provider).await?;
        let client = f.client()?; let cancel = CancellationToken::new();
        let run = selected(&f).await?.selected_run.unwrap();
        let action = ForgeCiAction::DeleteRun {run:run.clone()};
        assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&run.handle,&action,&policy(),&cancel).await,Err(ForgeError::PermissionDenied(_))));
        reader_fixture::actions::enable(&f);
        let mut wrong = run.clone(); wrong.git_ref = "other".into();
        assert!(ci_actions::prepare_action(&client,&f.context(),&run.handle,&ForgeCiAction::DeleteRun {run:wrong},&policy(),&cancel).await.is_err());
        let mut wrong = run.clone(); wrong.attempt = Some(99);
        assert!(ci_actions::prepare_action(&client,&f.context(),&run.handle,&ForgeCiAction::DeleteRun {run:wrong},&policy(),&cancel).await.is_err());
        let mut account = f.context(); account.account = ForgeAccountId("other-account".into());
        assert!(ci_actions::prepare_action(&client,&account,&run.handle,&action,&policy(),&cancel).await.is_err());
        let prepared = ci_actions::prepare_action(&client,&f.context(),&run.handle,&action,&policy(),&cancel).await?;
        let receipt = client.request(prepared,&cancel).await?;
        let evidence = ci_actions::decode_action_receipt(&f.origin,&f.context(),&action,&receipt)?.unwrap();
        assert!(evidence.matches(&action,&f.context()));
        let mut wrong = evidence.clone();
        if let ForgeCiActionEvidence::Deleted {attempt,..} = &mut wrong { *attempt = Some(99); }
        assert!(!wrong.matches(&action,&f.context()));
        assert!(f.seen.lock().iter().any(|path|path.starts_with("DELETE ")));
        assert_eq!(f.actions.effects.load(std::sync::atomic::Ordering::SeqCst),1);
    }
    Ok(())
}

#[tokio::test]
async fn debug_reruns_send_explicit_debug_without_changing_normal_retry() -> Result<()> {
    use noli_forge::transport::ForgeRequester;
    for (debug,failed_only,job_retry) in [(false,false,false),(true,false,false),(true,true,false),(true,false,true)] {
        let f = Fixture::start(ForgeKind::Github).await?; reader_fixture::actions::enable(&f);
        let mut value = f.replies.lock()["/api/v3/repos/group/repo/actions/runs/501"].body.clone(); value["conclusion"] = json!("failure"); f.set("/api/v3/repos/group/repo/actions/runs/501",value);
        let observed = selected(&f).await?; let run = observed.selected_run.unwrap(); let job = observed.jobs[0].clone();
        let action = if job_retry {ForgeCiAction::RetryJobDebug {run:run.clone(),job:job.clone()}} else if debug {ForgeCiAction::RetryRunDebug {run:run.clone(),failed_only}} else {ForgeCiAction::RetryRun {run:run.clone(),failed_only}};
        let target = if job_retry {&job.handle} else {&run.handle};
        let client = f.client()?; let cancel = CancellationToken::new();
        let prepared = ci_actions::prepare_action(&client,&f.context(),target,&action,&policy(),&cancel).await?;
        let receipt = client.request(prepared,&cancel).await?;
        assert!(ci_actions::decode_action_receipt(&f.origin,&f.context(),&action,&receipt)?.is_none(),"A later attempt does not prove debug settings or operation correlation");
        assert_eq!(f.actions.writes.lock()[0].1["enable_debug_logging"],json!(debug));
        assert!(f.actions.writes.lock()[0].0.ends_with(if job_retry || !failed_only {"/rerun"} else {"/rerun-failed-jobs"}));
    }
    Ok(())
}

#[tokio::test]
async fn force_cancel_uses_provider_semantics_and_rejects_unsupported_controls() -> Result<()> {
    use noli_forge::transport::ForgeRequester;
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f = Fixture::start(provider).await?; reader_fixture::actions::enable(&f);
        let github = provider == ForgeKind::Github;
        if github {
            let path = "/api/v3/repos/group/repo/actions/runs/501";
            let mut value = f.replies.lock()[path].body.clone(); value["status"] = json!("in_progress"); value["conclusion"] = json!(null); f.set(path,value);
        } else {
            for suffix in ["false","true"] {
                let path = format!("/api/v4/projects/71/pipelines/501/jobs?include_retried={suffix}");
                let mut value = f.replies.lock()[&path].body.clone(); value[0]["status"] = json!("canceling"); f.set(&path,value);
            }
        }
        let observation = selected(&f).await?; let run = observation.selected_run.unwrap(); let job = observation.jobs[0].clone();
        let client = f.client()?; let cancel = CancellationToken::new();
        let unsupported = if github {ForgeCiAction::ForceCancelJob {run:run.clone(),job:job.clone()}} else {ForgeCiAction::ForceCancelRun {run:run.clone()}};
        let target = unsupported.job().map_or(&run.handle,|job|&job.handle);
        assert!(matches!(ci_actions::prepare_action(&client,&f.context(),target,&unsupported,&policy(),&cancel).await,Err(ForgeError::Unsupported(_))));
        if !github {
            for action in [ForgeCiAction::RetryRunDebug {run:run.clone(),failed_only:false},ForgeCiAction::RetryJobDebug {run:run.clone(),job:job.clone()}] {
                let target = action.job().map_or(&run.handle,|job|&job.handle);
                assert!(matches!(ci_actions::prepare_action(&client,&f.context(),target,&action,&policy(),&cancel).await,Err(ForgeError::Unsupported(_))));
            }
        }
        let action = if github {ForgeCiAction::ForceCancelRun {run:run.clone()}} else {ForgeCiAction::ForceCancelJob {run:run.clone(),job:job.clone()}};
        let target = action.job().map_or(&run.handle,|job|&job.handle);
        if !github {
            f.set("/api/v4/version",json!({"version":"17.10.9-ee"}));
            assert!(matches!(ci_actions::prepare_action(&client,&f.context(),target,&action,&policy(),&cancel).await,Err(ForgeError::Unsupported(_))));
            f.set("/api/v4/version",json!({"version":"17.11.0-ee"}));
            let path = "/api/v4/projects/71"; let original = f.replies.lock()[path].body.clone(); let mut value = original.clone(); value["permissions"]["project_access"]["access_level"] = json!(30); f.set(path,value);
            assert!(matches!(ci_actions::prepare_action(&client,&f.context(),target,&action,&policy(),&cancel).await,Err(ForgeError::PermissionDenied(_))));
            f.set(path,original);
        }
        let prepared = ci_actions::prepare_action(&client,&f.context(),target,&action,&policy(),&cancel).await?;
        client.request(prepared,&cancel).await?;
        assert!(f.actions.writes.lock()[0].0.ends_with(if github {"/force-cancel"} else {"/cancel"}));
        if !github { assert_eq!(f.actions.writes.lock()[0].1,json!({"force":true})); }
        let evidence = ci_actions::reconcile_action(&client,&f.context(),&action,"19",0,&cancel).await?.unwrap();
        assert!(evidence.matches(&action,&f.context()));
        assert!(!evidence.matches(&ForgeCiAction::CancelRun {run},&f.context()),"Force cancellation cannot be stored as normal cancellation");
        assert_eq!(f.actions.effects.load(std::sync::atomic::Ordering::SeqCst),1);
    }
    Ok(())
}

#[tokio::test]
async fn control_discovery_fails_closed_for_incomplete_lists_and_non_dispatch_workflows() -> Result<()> {
    use base64::Engine;
    let f = Fixture::start(ForgeKind::Github).await?; reader_fixture::actions::enable(&f);
    let client = f.client()?; let cancel = CancellationToken::new();
    let selection = ForgeCiSelection {git_ref:Some("topic".into()),sha:Some(SHA.into()),..Default::default()};
    let path = "/api/v3/repos/group/repo/contents/%2Egithub/workflows/build%2Eyml";
    let mut content = f.replies.lock()[path].body.clone();
    content["content"] = json!(base64::engine::general_purpose::STANDARD.encode(b"on: push\njobs: {}\n")); f.set(path,content);
    let options = ci_actions::action_options(&client,&f.context(),&selection,Some("42"),policy(),&cancel).await?;
    assert!(!options.workflow.unwrap().dispatchable,"Workflow view supports workflows that cannot be dispatched");
    f.set("/api/v3/repos/group/repo/commits/topic",json!({"sha":"2".repeat(40)}));
    assert!(matches!(ci_actions::action_options(&client,&f.context(),&selection,Some("42"),policy(),&cancel).await,Err(ForgeError::Conflict(_))));
    f.replies.lock().get_mut("/api/v3/repos/group/repo/actions/workflows").unwrap().link = Some(format!("<{}/api/v3/repos/group/repo/actions/workflows?page=2>; rel=\"next\"",f.origin.web_base));
    assert!(ci_actions::action_options(&client,&f.context(),&ForgeCiSelection::default(),None,policy(),&cancel).await.is_err());
    assert_eq!(f.actions.effects.load(std::sync::atomic::Ordering::SeqCst),0);
    Ok(())
}

#[tokio::test]
async fn gitlab_developer_cannot_delete_pipeline_or_toggle_workflows() -> Result<()> {
    let f = Fixture::start(ForgeKind::Gitlab).await?; reader_fixture::actions::enable(&f);
    let path = "/api/v4/projects/71"; let mut value = f.replies.lock()[path].body.clone(); value["permissions"]["project_access"]["access_level"] = json!(30); f.set(path,value);
    let run = selected(&f).await?.selected_run.unwrap(); let client = f.client()?; let cancel = CancellationToken::new();
    assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&run.handle,&ForgeCiAction::DeleteRun {run:run.clone()},&policy(),&cancel).await,Err(ForgeError::PermissionDenied(_))));
    let options = ci_actions::action_options(&client,&f.context(),&ForgeCiSelection::default(),None,policy(),&cancel).await?;
    let action = ForgeCiAction::SetWorkflowEnabled {workflow:ForgeCiWorkflowChoice {id:"42".into(),name:"CI".into(),path:".github/workflows/ci.yml".into(),state:"active".into()},enabled:false};
    assert!(matches!(ci_actions::prepare_action(&client,&f.context(),&options.target,&action,&policy(),&cancel).await,Err(ForgeError::Unsupported(_))));
    assert_eq!(f.actions.effects.load(std::sync::atomic::Ordering::SeqCst),0);
    Ok(())
}

#[tokio::test]
async fn gitlab_typed_pipeline_and_private_trigger_use_distinct_native_sources() -> Result<()> {
    use noli_forge::transport::ForgeRequester;
    let fixture = Fixture::start(ForgeKind::Gitlab).await?; reader_fixture::actions::enable(&fixture);
    let client = fixture.client()?; let context = fixture.context(); let cancel = CancellationToken::new();
    let options = ci_actions::action_options(&client,&context,&ForgeCiSelection::default(),None,typed_policy(),&cancel).await?;
    let mut action = ForgeCiAction::TriggerPipeline {git_ref:"topic".into(),sha:SHA.into(),variables:BTreeMap::from([("MODE".into(),"safe".into())]),inputs:typed_values(),trigger:ForgeCiPipelineTrigger::Api};
    let request = ci_actions::prepare_action(&client,&context,&options.target,&action,&typed_policy(),&cancel).await?;
    let response = client.request(request,&cancel).await?;
    assert!(ci_actions::decode_action_receipt(&fixture.origin,&context,&action,&response)?.unwrap().matches(&action,&context));
    assert_eq!(fixture.actions.writes.lock()[0].1["inputs"],json!({"mode":"safe","dry_run":true,"count":3}));
    if let ForgeCiAction::TriggerPipeline {trigger,..} = &mut action { *trigger = ForgeCiPipelineTrigger::PrivateToken {selection_id:"00000000-0000-4000-8000-000000000256".into()}; }
    assert!(matches!(ci_actions::prepare_action(&client,&context,&options.target,&action,&typed_policy(),&cancel).await,Err(ForgeError::PermissionDenied(_))));
    let secret = reader_fixture::actions::PRIVATE_TRIGGER_TOKEN;
    let request = ci_actions::prepare_private_trigger(&client,&context,&options.target,&action,&typed_policy(),"88","19",secret,&cancel).await?;
    assert!(!format!("{request:?}").contains(secret)); assert!(!serde_json::to_string(&action)?.contains(secret));
    let response = client.request(request,&cancel).await?;
    assert!(ci_actions::decode_action_receipt(&fixture.origin,&context,&action,&response)?.unwrap().matches(&action,&context));
    assert!(fixture.actions.writes.lock()[1].0.ends_with("/trigger/pipeline"));
    assert_eq!(fixture.actions.writes.lock()[1].1["variables"],json!({"MODE":"safe"}));
    if let ForgeCiAction::TriggerPipeline {trigger,..} = &mut action { *trigger = ForgeCiPipelineTrigger::Api; }
    assert!(ci_actions::decode_action_receipt(&fixture.origin,&context,&action,&response).is_err(),"A trigger receipt cannot prove a pipeline API action");
    fixture.set("/api/v4/version",json!({"version":"17.11.0"}));
    assert!(matches!(ci_actions::prepare_action(&client,&context,&options.target,&action,&typed_policy(),&cancel).await,Err(ForgeError::Unsupported(_))));
    fixture.set("/api/v4/version",json!({"version":"18.1.0"}));
    if let ForgeCiAction::TriggerPipeline {inputs,..} = &mut action { inputs.insert("count".into(),ForgeCiInputValue::String("3".into())); }
    assert!(ci_actions::prepare_action(&client,&context,&options.target,&action,&typed_policy(),&cancel).await.is_err());
    fixture.set("/api/v4/projects/71/repository/commits/topic",json!({"id":"2".repeat(40)}));
    assert!(matches!(ci_actions::prepare_action(&client,&context,&options.target,&action,&typed_policy(),&cancel).await,Err(ForgeError::Conflict(_))));
    assert_eq!(fixture.actions.effects.load(std::sync::atomic::Ordering::SeqCst),2);
    Ok(())
}

#[test]
fn legacy_pipeline_actions_keep_approval_identity_bytes_without_secret_fields() {
    let legacy = json!({"action":"trigger_pipeline","git_ref":"topic","sha":SHA,"variables":{"MODE":"safe"}});
    let action: ForgeCiAction = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(serde_json::to_value(action).unwrap(),legacy,"Adding defaults must not change retained payload digests");
    let with_secret = json!({"action":"trigger_pipeline","git_ref":"topic","sha":SHA,"variables":{},"trigger_token":"must-not-enter-proposals"});
    assert!(serde_json::from_value::<ForgeCiAction>(with_secret).is_err());
}

#[tokio::test]
async fn private_trigger_provider_errors_never_echo_token_into_transport_error() -> Result<()> {
    use noli_forge::transport::ForgeRequester;
    use std::sync::atomic::Ordering;
    let fixture = Fixture::start(ForgeKind::Gitlab).await?;
    reader_fixture::actions::enable(&fixture);
    let client = fixture.client()?;
    let context = fixture.context();
    let cancel = CancellationToken::new();
    let options = ci_actions::action_options(&client,&context,&ForgeCiSelection::default(),None,typed_policy(),&cancel).await?;
    let action = ForgeCiAction::TriggerPipeline {
        git_ref:"topic".into(),sha:SHA.into(),variables:BTreeMap::from([("MODE".into(),"safe".into())]),inputs:typed_values(),
        trigger:ForgeCiPipelineTrigger::PrivateToken {selection_id:"00000000-0000-4000-8000-000000000256".into()},
    };
    let token = reader_fixture::actions::PRIVATE_TRIGGER_TOKEN;
    let request = ci_actions::prepare_private_trigger(&client,&context,&options.target,&action,&typed_policy(),"88","19",token,&cancel).await?;
    let revalidated = ci_actions::prepare_private_trigger(&client,&context,&options.target,&action,&typed_policy(),"88","19",token,&cancel).await?;
    assert_eq!(request.write_fingerprint()?,revalidated.write_fingerprint()?,"Private requests still support exact in-memory final-send comparison");
    assert!(!format!("{request:?}").contains(token));
    for status in [401, 403, 404, 409, 422, 500, 502] {
        fixture.actions.private_trigger_error_status.store(status,Ordering::SeqCst);
        let error = client.request(request.clone(),&cancel).await.unwrap_err();
        assert!(matches!((&error,status),
            (ForgeError::Auth(_),401) | (ForgeError::PermissionDenied(_),403) | (ForgeError::NotFound(_),404)
            | (ForgeError::Conflict(_),409) | (ForgeError::Input(_),422) | (ForgeError::UnknownOutcome(_),500|502)));
        for diagnostic in [error.to_string(),format!("{error:?}")] {
            assert!(!diagnostic.contains(token),"{diagnostic}");
            assert!(!diagnostic.contains("Trigger "),"{diagnostic}");
            assert!(diagnostic.len() < 512,"{diagnostic}");
        }
    }
    assert_eq!(fixture.actions.writes.lock().len(),7);
    assert_eq!(fixture.actions.effects.load(Ordering::SeqCst),0);
    Ok(())
}

#[tokio::test]
async fn gitlab_configuration_rejects_ref_moves_during_fetch_and_never_calls_logs() -> Result<()> {
    use base64::Engine;
    let fixture = Fixture::start(ForgeKind::Gitlab).await?; reader_fixture::actions::enable(&fixture);
    let client = fixture.client()?; let context = fixture.context(); let cancel = CancellationToken::new();
    let held = fixture.pause("/repository/files/%2Egitlab%2Dci%2Eyml");
    let fetch = ci_actions::config(&client,&context,"topic",SHA,ForgeCiConfigMode::Config,&cancel);
    let move_ref = async {
        tokio::time::timeout(std::time::Duration::from_secs(10),held.entered.notified()).await.unwrap();
        fixture.set("/api/v4/projects/71/repository/commits/topic",json!({"id":"2".repeat(40)}));
        held.release.notify_one();
    };
    let (fetched,()) = tokio::join!(fetch,move_ref);
    assert!(matches!(fetched,Err(ForgeError::Conflict(_))));
    fixture.set("/api/v4/projects/71/repository/commits/topic",json!({"id":SHA}));
    fixture.set("/api/v4/projects/71/ci/lint",json!({"valid":false,"errors":["Invalid job script"],"warnings":[]}));
    let invalid = ci_actions::config(&client,&context,"topic",SHA,ForgeCiConfigMode::Compile,&cancel).await?;
    assert_eq!(invalid.valid,Some(false)); assert!(invalid.content.is_none()); assert_eq!(invalid.errors,vec!["Invalid job script"]);
    fixture.set("/api/v4/projects/71/repository/files/%2Egitlab%2Dci%2Eyml",json!({"file_path":".gitlab-ci.yml","commit_id":SHA,"encoding":"base64","content":base64::engine::general_purpose::STANDARD.encode("x".repeat(256*1024+1))}));
    assert!(ci_actions::config(&client,&context,"topic",SHA,ForgeCiConfigMode::Config,&cancel).await.is_err());
    assert!(fixture.seen.lock().iter().all(|path| !path.contains("/trace") && !path.contains("/artifacts") && !path.contains("/test_report")));
    assert_eq!(fixture.actions.effects.load(std::sync::atomic::Ordering::SeqCst),0);
    Ok(())
}

#[test]
fn additive_workflow_discovery_fields_default_to_no_control_authority() {
    let choice: ForgeCiWorkflowChoice = serde_json::from_value(json!({"id":"42","name":"CI","path":".github/workflows/ci.yml"})).unwrap();
    assert!(choice.state.is_empty());
    let workflow: ForgeCiWorkflow = serde_json::from_value(json!({"id":"42","path":".github/workflows/ci.yml","git_ref":"topic","sha":SHA,"declaration_sha":SHA,"inputs":[]})).unwrap();
    assert!(workflow.state.is_empty());
    assert!(!workflow.dispatchable, "Missing native state never authorizes dispatch");
}

#[tokio::test]
async fn gitlab_array_inputs_keep_native_structure_in_both_trigger_apis() -> Result<()> {
    use base64::Engine;
    use noli_forge::transport::ForgeRequester;
    let fixture = Fixture::start(ForgeKind::Gitlab).await?; reader_fixture::actions::enable(&fixture);
    let client = fixture.client()?; let cancel = CancellationToken::new(); let context = fixture.context();
    let config = "spec:\n  inputs:\n    rules:\n      type: array\n---\nbuild:\n  script: echo test\n";
    fixture.set("/api/v4/projects/71/repository/files/%2Egitlab%2Dci%2Eyml",json!({"file_path":".gitlab-ci.yml","commit_id":SHA,"encoding":"base64","content":base64::engine::general_purpose::STANDARD.encode(config)}));
    let value = json!(["fast",3,true,{"if":"$CI_COMMIT_BRANCH"}]);
    let mut policy = typed_policy();
    policy.pipeline_variables.insert("rules".into(),vec![serde_json::to_string_pretty(&value)?.replace('\n', " ")]);
    let inputs = serde_json::from_value(json!({"rules":value.clone()}))?;
    assert!(ci_actions::validate_pipeline_inputs(&inputs,&policy).is_ok());
    assert!(ci_actions::validate_pipeline_inputs(&inputs,&ForgeCiInputPolicy::default()).is_err());
    let options = ci_actions::action_options(&client,&context,&ForgeCiSelection {git_ref:Some("topic".into()),sha:Some(SHA.into()),..Default::default()},None,policy.clone(),&cancel).await?;
    assert!(matches!(options.pipeline_inputs[0].input_type,ForgeCiInputType::Array));
    assert_eq!(options.pipeline_inputs[0].permitted_values.len(),1);
    for private in [false,true] {
        let action = ForgeCiAction::TriggerPipeline {git_ref:"topic".into(),sha:SHA.into(),variables:BTreeMap::new(),inputs:inputs.clone(),trigger:if private {ForgeCiPipelineTrigger::PrivateToken {selection_id:"private-array-selection".into()}} else {ForgeCiPipelineTrigger::Api}};
        let request = if private {ci_actions::prepare_private_trigger(&client,&context,&options.target,&action,&policy,"88","19",reader_fixture::actions::PRIVATE_TRIGGER_TOKEN,&cancel).await?}
            else {ci_actions::prepare_action(&client,&context,&options.target,&action,&policy,&cancel).await?};
        let response = client.request(request,&cancel).await?;
        assert!(ci_actions::decode_action_receipt(&fixture.origin,&context,&action,&response)?.unwrap().matches(&action,&context));
        assert_eq!(fixture.actions.writes.lock().last().unwrap().1["inputs"]["rules"],value);
    }
    Ok(())
}

#[test]
fn gitlab_regex_inputs_validate_locally_and_filter_human_choices() {
    let config = b"spec:\n  inputs:\n    mode:\n      type: string\n      regex: '^[a-z]{2,8}$'\n---\nbuild: {}";
    let values = serde_json::from_value(json!({"mode":"safe"})).unwrap();
    assert!(ci_actions::validate_pipeline_declarations(config,&values).is_ok());
    let invalid = serde_json::from_value(json!({"mode":"BAD"})).unwrap();
    assert!(ci_actions::validate_pipeline_declarations(config,&invalid).is_err());
    let mut policy = typed_policy(); policy.pipeline_variables.insert("mode".into(),vec!["safe".into(),"BAD".into()]);
    assert_eq!(ci_actions::declared_pipeline_inputs(config,&policy).unwrap()[0].permitted_values,vec!["safe"]);
    let invalid_pattern = b"spec:\n  inputs:\n    mode:\n      default: safe\n      regex: '['\n---\nbuild: {}";
    assert!(ci_actions::validate_pipeline_declarations(invalid_pattern,&BTreeMap::new()).is_err());
    assert!(ci_actions::declared_pipeline_inputs(invalid_pattern,&policy).is_err());
}

#[tokio::test]
async fn gitlab_external_config_uses_readable_native_projects_and_exact_refs() -> Result<()> {
    use base64::Engine;
    let fixture = Fixture::start(ForgeKind::Gitlab).await?; reader_fixture::actions::enable(&fixture);
    let client = fixture.client()?; let cancel = CancellationToken::new(); let context = fixture.context();
    let root = "/api/v4/projects/71"; let external = "/api/v4/projects/99"; let external_sha = "2".repeat(40);
    let descriptor = "ci/build.yml@templates/pipelines:stable";
    let mut project = fixture.replies.lock()[root].body.clone(); project["ci_config_path"] = json!(descriptor); fixture.set(root,project.clone());
    fixture.set("/api/v4/projects/templates%2Fpipelines",json!({"id":99,"path_with_namespace":"templates/pipelines","default_branch":"main"}));
    for git_ref in ["stable","main"] { fixture.set(&format!("{external}/repository/commits/{git_ref}"),json!({"id":external_sha})); }
    let file = format!("{external}/repository/files/ci%2Fbuild%2Eyml");
    fixture.set(&file,json!({"file_path":"ci/build.yml","commit_id":external_sha,"encoding":"base64","content":base64::engine::general_purpose::STANDARD.encode(reader_fixture::actions::PIPELINE_CONFIG)}));
    for mode in [ForgeCiConfigMode::Config,ForgeCiConfigMode::Compile,ForgeCiConfigMode::Lint] {
        let result = ci_actions::config(&client,&context,"topic",SHA,mode,&cancel).await?;
        assert_eq!(result.path,descriptor);
    }
    assert!(fixture.seen.lock().iter().any(|path|path.contains("projects/99/repository/files/") && path.contains(&format!("ref={external_sha}"))));
    project["ci_config_path"] = json!("ci/build.yml@templates/pipelines"); fixture.set(root,project.clone());
    assert!(ci_actions::config(&client,&context,"topic",SHA,ForgeCiConfigMode::Config,&cancel).await?.content.is_some());
    fixture.replies.lock().get_mut("/api/v4/projects/templates%2Fpipelines").unwrap().status = 403;
    assert!(ci_actions::config(&client,&context,"topic",SHA,ForgeCiConfigMode::Config,&cancel).await.is_err());
    fixture.replies.lock().get_mut("/api/v4/projects/templates%2Fpipelines").unwrap().status = 200;
    project["ci_config_path"] = json!("https://untrusted.invalid/config.yml"); fixture.set(root,project.clone());
    assert!(matches!(ci_actions::config(&client,&context,"topic",SHA,ForgeCiConfigMode::Config,&cancel).await,Err(ForgeError::Unsupported(_))));
    project["ci_config_path"] = json!(descriptor); fixture.set(root,project);
    let held = fixture.pause("/ci/lint");
    let fetch = ci_actions::config(&client,&context,"topic",SHA,ForgeCiConfigMode::Compile,&cancel);
    let move_ref = async {
        tokio::time::timeout(std::time::Duration::from_secs(10),held.entered.notified()).await.unwrap();
        fixture.set(&format!("{external}/repository/commits/stable"),json!({"id":"3".repeat(40)})); held.release.notify_one();
    };
    let (result,()) = tokio::join!(fetch,move_ref);
    assert!(matches!(result,Err(ForgeError::Conflict(_))));
    assert_eq!(fixture.actions.effects.load(std::sync::atomic::Ordering::SeqCst),0);
    assert!(fixture.seen.lock().iter().all(|path| !path.contains("untrusted.invalid") && !path.contains("/trace") && !path.contains("/artifacts")));
    Ok(())
}
