//! Scheduled qualification through the real native Pool, server, approvals and TLS transport.
//! Uses new disposable directories and fixture-only tokens. No live provider or CI pipeline.
#[path = "../tests/support/mod.rs"] mod support;
#[path = "../../noli-forge/tests/ci_native.rs"] mod reader_fixture;
#[path = "../../noli-forge/tests/support/ci_schedules_fixture.rs"] mod schedules;
use reader_fixture as provider;
use std::{path::{Path,PathBuf},sync::{Arc,atomic::Ordering},time::Duration};
use noli_client::{Pool,PoolConfig,Registry,BundledServers,ConnectOptions,ClientInfo,ClientCall,MeshClient,THIS_DEVICE};
use noli_core::{Core,CommandId,DecidedEvent,ForgeRemoteBinding,ForgeRemoteDirection,ProjectId};
use noli_ui_api::*;
use serde_json::json;
type Result<T,E=Box<dyn std::error::Error+Send+Sync>> = std::result::Result<T,E>;
async fn call(pool: &Pool, command: UiCommand) -> Result<UiCommandResult> { Ok(pool.call(THIS_DEVICE,ClientCall {command,expected:None}).await.map_err(|error| format!("{}: {}",error.code,error.message))?) }
async fn ready(pool: &Pool) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(45),async { loop {
        if pool.machines().iter().any(|machine| matches!(machine.state,noli_client::ConnectionState::Connected {..})) { break; }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }}).await?; Ok(())
}
fn start(root: &Path) -> Result<Arc<Pool>> {
    Ok(Pool::start(Registry::load(root.join("machines.json"))?,PoolConfig {
        bundles:Arc::new(BundledServers::new(root.join("bundle"))),options:ConnectOptions::new(ClientInfo { name: "CI schedule qualification".into(), version: "private".into(), device: "ci-schedules-364".into(), kind: None }),
        local_server_dir:root.join("server"),local_data_dir:root.join("data"),mesh:MeshClient::new(root.join("no-mesh.sock")),
    },Arc::new(|_| {})))
}
async fn prepare(pool: &Pool, subject: &ForgeApprovalSubject, repository: &ForgeResourceHandle, action: ForgeCiAction) -> Result<ForgeApprovalView> {
    let target = action.job().map(|job| job.handle.clone()).or_else(|| action.run().map(|run| run.handle.clone())).unwrap_or_else(|| repository.clone());
    let result = call(pool,UiCommand::ForgeApprovals {subject:subject.clone(),request:ForgeApprovalsRequest::Prepare {proposal:ForgeWriteProposal {target,payload:ForgeMutationPayload::Ci {action},precondition:ForgeMutationPrecondition::Ci}}}).await?;
    match result { UiCommandResult::ForgeApprovals(ForgeApprovalsResponse::Approval(view)) => Ok(view), _ => Err("Expected actual approval record".into()) }
}
async fn decide(pool: &Pool, subject: &ForgeApprovalSubject, view: &ForgeApprovalView, approved: bool) -> Result<()> {
    let confirmation = (view.approval.binding.tier == ForgeApprovalTier::Destructive).then(|| ForgeDestructiveConfirmation {operation_id:view.operation.identity.operation_id.clone(),digest:view.approval.binding.digest.clone()});
    call(pool,UiCommand::ForgeApprovals {subject:subject.clone(),request:ForgeApprovalsRequest::Decide {answer:ForgeApprovalAnswer {operation_id:view.operation.identity.operation_id.clone(),digest:view.approval.binding.digest.clone(),decision:if approved {ForgeApprovalDecision::Approve {destructive_confirmation:confirmation}} else {ForgeApprovalDecision::Deny}}}}).await?;
    Ok(())
}
async fn dispatch(pool: &Pool, subject: &ForgeApprovalSubject, view: &ForgeApprovalView) -> Result<ForgeMutationRecord> {
    match call(pool,UiCommand::ForgeApprovals {subject:subject.clone(),request:ForgeApprovalsRequest::Dispatch {operation_id:view.operation.identity.operation_id.clone(),authorization:ForgeDispatchAuthorization::Approval}}).await? {
        UiCommandResult::ForgeApprovals(ForgeApprovalsResponse::Operation(record)) => Ok(record), _ => Err("Expected actual operation receipt".into()),
    }
}
async fn receipt(pool: &Pool, subject: &ForgeApprovalSubject, view: &ForgeApprovalView) -> Result<ForgeMutationRecord> {
    match call(pool,UiCommand::ForgeApprovals {subject:subject.clone(),request:ForgeApprovalsRequest::Read {operation_id:view.operation.identity.operation_id.clone()}}).await? {
        UiCommandResult::ForgeApprovals(ForgeApprovalsResponse::Approval(view)) => Ok(view.operation), _ => Err("Expected persisted native action receipt".into()),
    }
}
fn seed(root: &Path, fixtures: &[provider::Fixture]) -> Result<()> {
    std::fs::create_dir(root.join("data"))?; support::managed_selection(&root.join("data"));
    let core = Core::open(&root.join("data/noli.db"))?;
    for (index,fixture) in fixtures.iter().enumerate() {
        provider::actions::enable(fixture);
        core.put_forge_ca_policy(fixture.origin.ca_policy.as_ref().ok_or("Missing fixture CA")?,fixture.pem.as_bytes())?; core.put_forge_origin(&fixture.origin)?;
        let repository = fixture.context().repository; let project = ProjectId::new(format!("ci-action-{index}"));
        let known = ForgeRepository {repository:repository.clone(),path:"group/repo".into(),web_url:format!("{}/group/repo",fixture.origin.web_base),default_branch:Some("main".into()),upstream:None,fetched_ms:1};
        core.put_forge_repository(&known,None,1)?;
        let remote=format!("{}/group/repo.git",fixture.origin.web_base);
        let mut identity=noli_forge::identity_from_url("origin",&remote,&[fixture.origin.clone()]).ok_or("Private fixture remote must match configured origin")?;
        identity.stable=Some(repository.id.clone());
        let path = root.join(format!("project-{index}")); std::fs::create_dir(&path)?;
        for args in [vec!["init", "--initial-branch=main"], vec!["-c", "user.name=Native CI fixture", "-c", "user.email=ci-fixture@invalid", "-c", "core.hooksPath=/dev/null", "commit", "--allow-empty", "-m", "Private CI fixture"], vec!["remote", "add", "origin", remote.as_str()]] {
            let output=std::process::Command::new("git").args(args).current_dir(&path)
                .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null").output()?;
            if !output.status.success() { return Err(format!("Private repository setup failed: {}",String::from_utf8_lossy(&output.stderr)).into()); }
        }
        core.apply(None,&CommandId::generate(),vec![DecidedEvent::ProjectAdded {project_id:project.clone(),name:format!("CI actions {:?}",fixture.origin.provider),path:path.display().to_string(),is_git:true,default_branch:Some("main".into())},DecidedEvent::ProjectRepositorySet {project_id:project.clone(),repository:Some(identity.clone())}],vec![])?;
        core.bind_forge_remote(&ForgeRemoteBinding {project_id:project,remote:"origin".into(),direction:ForgeRemoteDirection::Fetch,locator_key:identity.key,origin:repository.origin,stable:Some(repository.id)})?;
    }
    Ok(())
}
#[tokio::main]
async fn main() -> Result<()> {
    if std::env::var("NOLI_SECRET_STORE").as_deref() != Ok("file") { return Err("NOLI_SECRET_STORE=file is required; platform and live stores are forbidden".into()); }
    let server = PathBuf::from(std::env::args().nth(1).ok_or("Pass the built native server binary")?).canonicalize()?;
    let directory = tempfile::tempdir()?; let root = directory.path();
    let result=qualify(root,server).await;
    if result.is_err() { eprintln!("Native approval failure artifacts retained at {}",directory.keep().display()); }
    result
}
async fn schedule(pool: &Pool, owner: &ForgeReadOwner, target: &ForgeResourceHandle) -> Result<ForgeCiSchedule> {
    match call(pool,UiCommand::ForgeCiActions {owner:owner.clone(),request:ForgeCiActionsRequest::Schedule {repository:target.clone(),schedule_id:"13".into()}}).await? {
        UiCommandResult::ForgeCiActions(response) => response.schedule.ok_or_else(|| "Missing schedule".into()), _ => Err("Missing schedule response".into())
    }
}
async fn qualify(root: &Path, server: PathBuf) -> Result<()> {
    let fixtures=[provider::Fixture::start(ForgeKind::Gitlab).await?]; seed(root,&fixtures)?;
    let fixture=&fixtures[0]; schedules::seed(fixture);
    std::fs::create_dir(root.join("bundle"))?;
    let (os,arch)=noli_client::bundle::normalize_platform(std::env::consts::OS,std::env::consts::ARCH).map_err(std::io::Error::other)?;
    #[cfg(unix)] std::os::unix::fs::symlink(server,root.join(format!("bundle/noli-server-{os}-{arch}")))?;
    #[cfg(windows)] std::fs::hard_link(server,root.join(format!("bundle/noli-server-{os}-{arch}")))?;
    let pool=start(root)?; ready(&pool).await?;
    let account=match call(&pool,UiCommand::Forge {request:ForgeAccountsRequest::ConnectToken {origin:fixture.origin.id.clone(),token:ForgeTokenInput(provider::TOKEN.into()),scope:ForgeCredentialScope::ThisMachine}}).await? {
        UiCommandResult::Forge(ForgeAccountsResponse::ConnectToken(account))=>account,_=>return Err("Missing account".into())
    };
    let repository=fixture.context().repository;
    call(&pool,UiCommand::Forge {request:ForgeAccountsRequest::BindRepository {repository:repository.clone(),account:account.id.clone()}}).await?;
    let owner=ForgeReadOwner::Repository {repository:repository.clone(),account:account.id.clone()};
    let subject=ForgeApprovalSubject::RepositoryHuman {repository};
    let mut target=schedules::repository(fixture); target.account=account.id;
    let mut orphan=schedules::schedule(); orphan["id"]=json!(14); orphan["owner"]=serde_json::Value::Null;
    fixture.set(schedules::ROOT,json!([schedules::schedule(),orphan]));
    let UiCommandResult::ForgeCiActions(listed)=call(&pool,UiCommand::ForgeCiActions {owner:owner.clone(),request:ForgeCiActionsRequest::Schedules {repository:target.clone(),page:None}}).await? else {return Err("Missing schedule list".into());};
    assert_eq!(listed.schedules.iter().map(|schedule|schedule.id.as_str()).collect::<Vec<_>>(),["13","14"]);
    assert!(listed.schedules[1].owner_id.is_empty() && !listed.schedules[1].configuration_complete);
    schedules::seed(fixture);
    let snapshot=schedule(&pool,&owner,&target).await?;
    assert!(snapshot.configuration_complete);
    assert!(!serde_json::to_string(&snapshot)?.contains(schedules::SECRET));
    let action=ForgeCiAction::PlaySchedule {schedule:snapshot.clone()};
    let denied=prepare(&pool,&subject,&target,action.clone()).await?;
    decide(&pool,&subject,&denied,false).await?;
    assert!(dispatch(&pool,&subject,&denied).await.is_err()); assert_eq!(schedules::sends(fixture),0);
    let stale=prepare(&pool,&subject,&target,action.clone()).await?;
    let mut changed=schedules::schedule(); changed["variables"][1]["value"]=json!("changed-private-value");
    fixture.set(&format!("{}/13",schedules::ROOT),changed);
    let _=decide(&pool,&subject,&stale,true).await;
    assert_eq!(dispatch(&pool,&subject,&stale).await?.state,ForgeMutationState::Conflict); assert_eq!(schedules::sends(fixture),0);
    schedules::seed(fixture);
    let approved=prepare(&pool,&subject,&target,action.clone()).await?; decide(&pool,&subject,&approved,true).await?;
    let accepted=receipt(&pool,&subject,&approved).await?; assert_eq!(accepted.state,ForgeMutationState::Acknowledged);
    assert!(matches!(accepted.evidence,Some(ForgeMutationEvidence::Ci {evidence:ForgeCiActionEvidence::SchedulePlayAccepted {..}})));
    assert_eq!(schedules::sends(fixture),1);
    let UiCommandResult::ForgeCiActions(associated)=call(&pool,UiCommand::ForgeCiActions {owner:owner.clone(),request:ForgeCiActionsRequest::SchedulePipelines {repository:target.clone(),schedule_id:"13".into(),page:None}}).await? else {return Err("Missing schedule associations".into());};
    let observed=associated.schedule_pipelines.first().ok_or("Missing observed schedule pipeline")?;
    let UiCommandResult::ForgeCi(observed)=call(&pool,UiCommand::ForgeCi {owner:owner.clone(),request:ForgeCiRequest {selection:ForgeCiSelection {run:Some(observed.clone()),..Default::default()},include_retried:false,offline:false}}).await? else {return Err("Missing observed CI pipeline".into());};
    assert_eq!(observed.observation.selected_run.ok_or("Missing exact pipeline")?.event,"schedule");
    assert!(observed.observation.jobs.iter().any(|job|job.name=="check_new_releases"));
    let lost=prepare(&pool,&subject,&target,action.clone()).await?;
    fixture.actions.drop_response.store(true,Ordering::SeqCst); decide(&pool,&subject,&lost,true).await?;
    assert_eq!(receipt(&pool,&subject,&lost).await?.state,ForgeMutationState::Unknown); assert_eq!(schedules::sends(fixture),2);
    assert_eq!(dispatch(&pool,&subject,&lost).await?.state,ForgeMutationState::Unknown); assert_eq!(schedules::sends(fixture),2);
    let rejected=prepare(&pool,&subject,&target,action).await?;
    fixture.replies.lock().insert(format!("POST {}/13/play",schedules::ROOT),provider::Reply {status:403,body:json!({"message":schedules::SECRET}),link:None});
    let _=decide(&pool,&subject,&rejected,true).await;
    let rejected=receipt(&pool,&subject,&rejected).await?;
    assert_eq!(rejected.state,ForgeMutationState::Failed);
    assert!(!serde_json::to_string(&rejected)?.contains(schedules::SECRET));
    let count=schedules::sends(fixture);
    pool.shutdown().await; drop(pool);
    let restarted=start(root)?; ready(&restarted).await?; restarted.shutdown().await; drop(restarted);
    let core=Core::open(&root.join("data/noli.db"))?;
    assert_eq!(core.forge_mutation(&accepted.identity.operation_id)?.ok_or("Lost acceptance")?.state,ForgeMutationState::Acknowledged);
    assert_eq!(core.forge_mutation(&lost.operation.identity.operation_id)?.ok_or("Lost unknown")?.state,ForgeMutationState::Unknown);
    assert_eq!(schedules::sends(fixture),count);
    println!("CI_SCHEDULE_QUALIFICATION_OK"); Ok(())
}
