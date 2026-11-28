//! Scheduled qualification through the real native Pool, server, approvals and TLS transport.
//! Uses new disposable directories and fixture-only tokens. No live provider or CI pipeline.
#[path = "../tests/support/mod.rs"] mod support;
#[path = "../../noli-forge/tests/ci_native.rs"] mod provider;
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
        bundles:Arc::new(BundledServers::new(root.join("bundle"))),options:ConnectOptions::new(ClientInfo { name: "CI action qualification".into(), version: "private".into(), device: "ci-actions-184".into(), kind: None }),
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
async fn observe(pool: &Pool, owner: &ForgeReadOwner, run: &ForgeResourceHandle, attempt: Option<u32>) -> Result<ForgeCiObservation> {
    match call(pool,UiCommand::ForgeCi {owner:owner.clone(),request:ForgeCiRequest {selection:ForgeCiSelection {run:Some(run.clone()),attempt,..Default::default()},include_retried:true,offline:false}}).await? {
        UiCommandResult::ForgeCi(response) => Ok(response.observation), _ => Err("Expected native CI observation".into()),
    }
}
async fn save_policy(pool: &Pool, target: &ForgeResourceHandle, policy: ForgeCiInputPolicy) -> Result<()> {
    let UiCommandResult::PreferencesGet(snapshot) = call(pool,UiCommand::PreferencesGet).await? else { return Err("Missing preference revision".into()); };
    let key = PreferenceKey::CiInputPolicy { repository:target.repository_ref(),account:target.account.clone() };
    let value = PreferenceValue::CiInputPolicy(policy);
    let request = PreferencesApply { expected:snapshot.revision,scope:PreferenceScope::ThisMachine,
        edits:vec![PreferenceEdit { key:key.clone(),change:PreferenceChange::Set(value.clone()) }] };
    let UiCommandResult::PreferencesApply(saved) = call(pool,UiCommand::PreferencesApply {request:request.clone()}).await? else { return Err("Missing saved preference receipt".into()); };
    let entry = saved.entries.iter().find(|entry| entry.key == key).ok_or("Missing account-bound CI preference")?;
    assert_eq!(entry.effective,value); assert_eq!(entry.local,Some(PreferenceDesired::Set(value))); assert_eq!(entry.source,PreferenceSource::ThisMachine);
    let stale = pool.call(THIS_DEVICE,ClientCall {command:UiCommand::PreferencesApply {request},expected:None}).await;
    assert_eq!(stale.err().ok_or("Stale preference revision was accepted")?.code,"preferences.stale");
    Ok(())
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
async fn qualify(root:&Path,server:PathBuf)->Result<()> {
    let fixtures = [provider::Fixture::start(ForgeKind::Github).await?,provider::Fixture::start(ForgeKind::Gitlab).await?]; seed(root,&fixtures)?;
    std::fs::create_dir(root.join("bundle"))?;
    let (os,arch) = noli_client::bundle::normalize_platform(std::env::consts::OS,std::env::consts::ARCH).map_err(std::io::Error::other)?;
    // A hard link where symbolic links need a privilege (Windows).
    #[cfg(unix)]
    std::os::unix::fs::symlink(server,root.join(format!("bundle/noli-server-{os}-{arch}")))?;
    #[cfg(windows)]
    std::fs::hard_link(server,root.join(format!("bundle/noli-server-{os}-{arch}")))?;
    let pool = start(root)?; ready(&pool).await?;
    let mut unknown_ids = Vec::new();
    for fixture in &fixtures {
        let github = fixture.origin.provider == ForgeKind::Github;
        let account = match call(&pool,UiCommand::Forge {request:ForgeAccountsRequest::ConnectToken {origin:fixture.origin.id.clone(),token:ForgeTokenInput(provider::TOKEN.into()),scope:ForgeCredentialScope::ThisMachine}}).await? {
            UiCommandResult::Forge(ForgeAccountsResponse::ConnectToken(account)) => account, _ => return Err("Missing actual account receipt".into()),
        };
        let repository = fixture.context().repository;
        call(&pool,UiCommand::Forge {request:ForgeAccountsRequest::BindRepository {repository:repository.clone(),account:account.id.clone()}}).await?;
        let owner = ForgeReadOwner::Repository {repository:repository.clone(),account:account.id.clone()};
        let subject = ForgeApprovalSubject::RepositoryHuman {repository};
        let mut run_handle = fixture.run_handle(); run_handle.account = account.id;
        let observation = observe(&pool,&owner,&run_handle,None).await?;
        let run = observation.selected_run.ok_or("Missing exact run")?;
        let options = match call(&pool,UiCommand::ForgeCiActions {owner:owner.clone(),request:ForgeCiActionsRequest::Inspect {selection:ForgeCiSelection::default(),workflow_id:None}}).await? {
            UiCommandResult::ForgeCiActions(options) => options, _ => return Err("Missing native action options".into()),
        };
        let invalid = ForgeCiAction::TriggerPipeline { git_ref: "topic".into(), sha: provider::SHA.into(), variables: std::collections::BTreeMap::from([("SECRET_TOKEN".into(),"not-a-real-secret".into())]), inputs: Default::default(), trigger: Default::default() };
        assert!(prepare(&pool,&subject,&options.target,invalid).await.is_err()); assert_eq!(fixture.actions.effects.load(Ordering::SeqCst),0);
        let retry = if github {ForgeCiAction::RetryRun {run:run.clone(),failed_only:false}} else {ForgeCiAction::RetryJob {run:run.clone(),job:observation.jobs.iter().find(|job|job.status=="failed").ok_or("Missing failed job")?.clone()}};
        let denied = prepare(&pool,&subject,&options.target,retry.clone()).await?;
        decide(&pool,&subject,&denied,false).await?; assert!(dispatch(&pool,&subject,&denied).await.is_err()); assert_eq!(fixture.actions.effects.load(Ordering::SeqCst),0);
        let approved = prepare(&pool,&subject,&options.target,retry).await?; decide(&pool,&subject,&approved,true).await?;
        let record = receipt(&pool,&subject,&approved).await?; assert_eq!(fixture.actions.effects.load(Ordering::SeqCst),1);
        let after = observe(&pool,&owner,&run_handle,None).await?;
        if github {
            assert_eq!(record.state,ForgeMutationState::Unknown); unknown_ids.push(record.identity.operation_id);
            assert_eq!(after.selected_run.as_ref().and_then(|run|run.attempt),Some(3));
            assert_eq!(observe(&pool,&owner,&run_handle,Some(2)).await?.selected_run.and_then(|run|run.attempt),Some(2));
        } else {
            assert_eq!(record.state,ForgeMutationState::Acknowledged);
            let Some(ForgeMutationEvidence::Ci {evidence:ForgeCiActionEvidence::Retried {original_job:Some(original),new_job:Some(new),..}}) = record.evidence else {return Err("Missing exact retry receipt".into());};
            assert!(!original.same_resource(&new)); assert!(after.jobs.iter().any(|job|job.handle.same_resource(&original) && job.retried)); assert!(after.jobs.iter().any(|job|job.handle.same_resource(&new)));
            let manual = after.jobs.iter().find(|job|job.status=="manual").ok_or("Missing manual job")?.clone();
            let play = prepare(&pool,&subject,&options.target,ForgeCiAction::PlayJob {run:run.clone(),job:manual}).await?; assert_eq!(play.approval.binding.tier,ForgeApprovalTier::Highest);
            decide(&pool,&subject,&play,true).await?; assert_eq!(receipt(&pool,&subject,&play).await?.state,ForgeMutationState::Acknowledged);
            let environment = prepare(&pool,&subject,&options.target,ForgeCiAction::ApproveEnvironment {run:run.clone(),environment_id:"9".into(),deployment_id:Some("77".into())}).await?;
            assert_eq!(environment.approval.binding.tier,ForgeApprovalTier::Highest); decide(&pool,&subject,&environment,true).await?;
            assert_eq!(receipt(&pool,&subject,&environment).await?.state,ForgeMutationState::Acknowledged);
            let latest = observe(&pool,&owner,&run_handle,None).await?; let cancelled = latest.jobs.iter().find(|job|job.status=="canceled").ok_or("Missing retry fault target")?.clone();
            let uncertain = prepare(&pool,&subject,&options.target,ForgeCiAction::RetryJob {run:run.clone(),job:cancelled}).await?;
            fixture.actions.drop_response.store(true,Ordering::SeqCst);
            decide(&pool,&subject,&uncertain,true).await?;
            let unknown = receipt(&pool,&subject,&uncertain).await?; assert_eq!(unknown.state,ForgeMutationState::Unknown);
            let effects = fixture.actions.effects.load(Ordering::SeqCst); assert!(dispatch(&pool,&subject,&uncertain).await.is_err()); assert_eq!(effects,fixture.actions.effects.load(Ordering::SeqCst)); unknown_ids.push(unknown.identity.operation_id);
        }
        let policy = if github {
            ForgeCiInputPolicy {workflow_inputs:std::collections::BTreeMap::from([("42".into(),std::collections::BTreeMap::from([("mode".into(),vec!["safe".into()])]))]),..Default::default()}
        } else { ForgeCiInputPolicy {pipeline_variables:std::collections::BTreeMap::from([("MODE".into(),vec!["safe".into()])]),..Default::default()} };
        save_policy(&pool,&options.target,policy).await?;
        let trigger = if github {
            let selected = ForgeCiSelection {git_ref:Some("topic".into()),sha:Some(provider::SHA.into()),..Default::default()};
            let UiCommandResult::ForgeCiActions(options) = call(&pool,UiCommand::ForgeCiActions {owner:owner.clone(),request:ForgeCiActionsRequest::Inspect {selection:selected,workflow_id:Some("42".into())}}).await? else {return Err("Missing workflow declaration".into());};
            let workflow = options.workflow.ok_or("Missing declared inputs")?;
            let invalid = ForgeCiAction::TriggerWorkflow {workflow_id:"42".into(),git_ref:"topic".into(),sha:provider::SHA.into(),declaration_sha:workflow.declaration_sha.clone(),inputs:std::collections::BTreeMap::from([("UNDECLARED".into(),"value".into())])};
            let before = fixture.actions.effects.load(Ordering::SeqCst); assert!(prepare(&pool,&subject,&options.target,invalid).await.is_err()); assert_eq!(before,fixture.actions.effects.load(Ordering::SeqCst));
            ForgeCiAction::TriggerWorkflow {workflow_id:"42".into(),git_ref:"topic".into(),sha:provider::SHA.into(),declaration_sha:workflow.declaration_sha,inputs:std::collections::BTreeMap::from([("mode".into(),"safe".into())])}
        } else { ForgeCiAction::TriggerPipeline { git_ref: "topic".into(), sha: provider::SHA.into(), variables: std::collections::BTreeMap::from([("MODE".into(),"safe".into())]), inputs: Default::default(), trigger: Default::default() } };
        let trigger_view = prepare(&pool,&subject,&options.target,trigger.clone()).await?; decide(&pool,&subject,&trigger_view,true).await?;
        let triggered = receipt(&pool,&subject,&trigger_view).await?;
        assert_eq!(triggered.state,if github {ForgeMutationState::Unknown} else {ForgeMutationState::Acknowledged});
        if github {unknown_ids.push(triggered.identity.operation_id);}
        let revoked = prepare(&pool,&subject,&options.target,trigger).await?;
        save_policy(&pool,&options.target,ForgeCiInputPolicy::default()).await?;
        let before = fixture.actions.effects.load(Ordering::SeqCst); assert!(decide(&pool,&subject,&revoked,true).await.is_err()); assert_eq!(before,fixture.actions.effects.load(Ordering::SeqCst));
        let latest = observe(&pool,&owner,&run_handle,None).await?.selected_run.ok_or("Missing cancellation target")?;
        let stale = prepare(&pool,&subject,&options.target,ForgeCiAction::CancelRun {run:latest}).await?;
        assert_eq!(stale.approval.binding.tier,ForgeApprovalTier::Destructive);
        let path = if github {"/api/v3/repos/group/repo/actions/runs/501"} else {"/api/v4/projects/71/pipelines/501"};
        let original = fixture.replies.lock()[path].body.clone(); let mut changed = original.clone(); changed["status"] = json!("completed"); fixture.set(path,changed);
        assert!(decide(&pool,&subject,&stale,true).await.is_err()); assert_eq!(before,fixture.actions.effects.load(Ordering::SeqCst));
        let mut restored = original; restored["updated_at"] = json!("2026-10-12T12:01:00Z"); fixture.set(path,restored);
        let latest = observe(&pool,&owner,&run_handle,None).await?.selected_run.ok_or("Missing refreshed cancellation target")?;
        let cancellation = prepare(&pool,&subject,&options.target,ForgeCiAction::CancelRun {run:latest}).await?; decide(&pool,&subject,&cancellation,true).await?;
        assert_eq!(receipt(&pool,&subject,&cancellation).await?.state,ForgeMutationState::Acknowledged);
        println!("CI_ACTION_NATIVE_PROVIDER {:?}: denied and invalid requests sent zero mutations; retry history retained; exact receipts or durable unknown",fixture.origin.provider);
    }
    let counts: Vec<_> = fixtures.iter().map(|fixture|fixture.actions.effects.load(Ordering::SeqCst)).collect();
    pool.shutdown().await; drop(pool);
    let restarted = start(root)?; ready(&restarted).await?; restarted.shutdown().await; drop(restarted);
    let core = Core::open(&root.join("data/noli.db"))?;
    for id in unknown_ids { assert_eq!(core.forge_mutation(&id)?.ok_or("Lost durable CI operation")?.state,ForgeMutationState::Unknown); }
    assert_eq!(counts,fixtures.iter().map(|fixture|fixture.actions.effects.load(Ordering::SeqCst)).collect::<Vec<_>>());
    println!("CI_ACTION_NATIVE_RESTART_NO_REPLAY_OK");
    Ok(())
}
