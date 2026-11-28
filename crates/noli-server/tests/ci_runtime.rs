//! Real Runtime, account service, native TLS reader and disposable cache qualification.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "../../noli-forge/tests/ci_native.rs"]
mod provider;
use std::{path::Path, sync::Arc, time::Duration};
use noli_core::{Core, CommandId, DecidedEvent, ForgeRemoteBinding, ForgeRemoteDirection, ProjectId};
use noli_server::{runtime::{Runtime, RuntimeConfig, ServerIdentity}, secrets::FileStore};
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;

fn open_runtime(root: &Path) -> Arc<Runtime> {
    Runtime::with_factory(Arc::new(Core::open(&root.join("state.sqlite")).unwrap()),RuntimeConfig {
        identity:ServerIdentity { server_id:"ci-runtime-180".into(),server_version:"private-fixture".into(),started_ms:0 },
        data_dir:root.into(),host:noli_host::Host::local(),launcher:Arc::new(noli_adapter_omp::LocalLauncher::default()),omp_path:None,
        secrets:Arc::new(FileStore::new(root.join("secrets.json"))),live:Arc::new(|_,_| {}),
    },Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new()))).unwrap()
}
async fn connect(runtime: &Arc<Runtime>, fixture: &provider::Fixture, root: &Path) -> ForgeReadOwner {
    runtime.execute(UiCommand::Forge { request:ForgeAccountsRequest::ConfigureOrigin { origin:fixture.origin.clone(),ca_pem:Some(fixture.pem.clone()) } }).await.unwrap();
    let account = runtime.forge_accounts().connect_token(&fixture.origin.id,zeroize::Zeroizing::new(provider::TOKEN.into()),ForgeCredentialScope::ThisMachine,&CancellationToken::new()).await.unwrap();
    let repository = fixture.context().repository;
    let known = ForgeRepository { repository:repository.clone(),path:"group/repo".into(),web_url:format!("{}/group/repo",fixture.origin.web_base),default_branch:Some("main".into()),upstream:None,fetched_ms:1 };
    runtime.core().put_forge_repository(&known,None,1).unwrap();
    let project = ProjectId::new("ci-project");
    let mut identity=noli_forge::identity_from_url("origin",&format!("{}/group/repo.git",fixture.origin.web_base),&[fixture.origin.clone()]).unwrap();
    identity.stable=Some(repository.id.clone());
    runtime.core().apply(None,&CommandId::generate(),vec![
        DecidedEvent::ProjectAdded { project_id:project.clone(),name:"CI qualification".into(),path:root.display().to_string(),is_git:true,default_branch:Some("main".into()) },
        DecidedEvent::ProjectRepositorySet { project_id:project.clone(),repository:Some(identity.clone()) },
    ],vec![]).unwrap();
    runtime.core().bind_forge_remote(&ForgeRemoteBinding { project_id:project,remote:"origin".into(),direction:ForgeRemoteDirection::Fetch,locator_key:identity.key,origin:repository.origin.clone(),stable:Some(repository.id.clone()) }).unwrap();
    runtime.forge_accounts().bind_repository(&repository,&account.id).unwrap();
    ForgeReadOwner::Repository { repository,account:account.id }
}
fn request(fixture: &provider::Fixture, owner: &ForgeReadOwner, attempt: Option<u32>, offline: bool) -> ForgeCiRequest {
    let ForgeReadOwner::Repository { account,.. } = owner else { unreachable!() };
    let mut review = fixture.review_handle(); review.account = account.clone();
    let mut run = fixture.run_handle(); run.account = account.clone();
    ForgeCiRequest { selection:ForgeCiSelection { review:Some(review),run:Some(run),attempt,..Default::default() },include_retried:fixture.origin.provider==ForgeKind::Gitlab,offline }
}
#[tokio::test]
async fn runtime_ci_exact_cache_restart_and_revocation() -> provider::Result<()> {
    for forge in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture = provider::Fixture::start(forge).await?;
        let directory = tempfile::tempdir()?;
        let runtime = open_runtime(directory.path());
        let owner = connect(&runtime,&fixture,directory.path()).await;
        let selected = request(&fixture,&owner,None,false);
        let UiCommandResult::ForgeCi(current) = runtime.execute(UiCommand::ForgeCi { owner:owner.clone(),request:selected.clone() }).await? else { panic!("CI RPC result"); };
        assert!(matches!(current.freshness,ForgeFreshness::Fresh { .. }));
        if forge == ForgeKind::Github {
            let historical = runtime.forge_ci_request(&owner,request(&fixture,&owner,Some(1),false),&CancellationToken::new()).await?;
            assert_eq!(historical.observation.selected_run.unwrap().attempt,Some(1));
            assert_eq!(historical.observation.summary,Some(ChecksState::Pending));
        } else {
            assert!(current.observation.jobs.iter().any(|job| job.retried));
            assert_eq!(current.observation.bridges.len(),3);
        }
        let reads = fixture.seen.lock().len();
        let cached = runtime.forge_ci_request(&owner,request(&fixture,&owner,None,true),&CancellationToken::new()).await?;
        assert!(matches!(cached.freshness,ForgeFreshness::Stale { reason:ForgeStaleReason::Offline,.. }));
        assert_eq!(cached.observation,current.observation); assert_eq!(reads,fixture.seen.lock().len());
        runtime.shutdown().await; drop(runtime);
        let restarted = open_runtime(directory.path());
        let cached = restarted.forge_ci_request(&owner,request(&fixture,&owner,None,true),&CancellationToken::new()).await?;
        assert_eq!(cached.observation,current.observation);
        let gate = fixture.pause(if forge==ForgeKind::Github {"/check-runs"} else {"/bridges"});
        let reading = restarted.clone(); let reading_owner = owner.clone();
        let pending = tokio::spawn(async move { reading.forge_ci_request(&reading_owner,selected,&CancellationToken::new()).await });
        tokio::time::timeout(Duration::from_secs(15),gate.entered.notified()).await?;
        let ForgeReadOwner::Repository { account,.. } = &owner else { unreachable!() };
        restarted.forge_accounts().logout(account).await?;
        gate.release.notify_one();
        assert!(tokio::time::timeout(Duration::from_secs(15),pending).await??.is_err());
        assert!(restarted.forge_ci_request(&owner,request(&fixture,&owner,None,true),&CancellationToken::new()).await.is_err());
        restarted.shutdown().await;
    }
    println!("CI_RUNTIME_CACHE_RESTART_REVOCATION_OK"); Ok(())
}

#[tokio::test]
async fn runtime_ci_unknown_repository_and_wrong_actor_are_denied() -> provider::Result<()> {
    let fixture = provider::Fixture::start(ForgeKind::Gitlab).await?;
    let directory = tempfile::tempdir()?; let runtime = open_runtime(directory.path());
    let owner = connect(&runtime,&fixture,directory.path()).await;
    let mut wrong = owner.clone();
    if let ForgeReadOwner::Repository { account,.. } = &mut wrong { account.0="0199d3a0-0000-7000-8000-000000000999".into(); }
    let before = fixture.seen.lock().len();
    assert!(runtime.forge_ci_request(&wrong,request(&fixture,&owner,None,false),&CancellationToken::new()).await.is_err());
    let mut unknown = owner.clone();
    if let ForgeReadOwner::Repository { repository,.. } = &mut unknown { repository.id=StableRepositoryId::Gitlab { project_id:"99".into() }; }
    assert!(runtime.forge_ci_request(&unknown,request(&fixture,&owner,None,false),&CancellationToken::new()).await.is_err());
    assert_eq!(before,fixture.seen.lock().len());
    runtime.shutdown().await;
    println!("CI_RUNTIME_OWNER_DENIAL_OK"); Ok(())
}

#[tokio::test]
async fn runtime_ci_binding_switch_with_unchanged_accounts_rejects_inflight() -> provider::Result<()> {
    for forge in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture = provider::Fixture::start(forge).await?;
        let directory = tempfile::tempdir()?;
        let runtime = open_runtime(directory.path());
        let owner = connect(&runtime,&fixture,directory.path()).await;
        let second = runtime.forge_accounts().connect_token(&fixture.origin.id,zeroize::Zeroizing::new(provider::TOKEN_B.into()),ForgeCredentialScope::ThisMachine,&CancellationToken::new()).await?;
        let accounts = runtime.forge_accounts().connections()?;
        let selected = request(&fixture,&owner,None,false);
        let gate = fixture.pause(if forge==ForgeKind::Github {"/check-runs"} else {"/bridges"});
        let reading = runtime.clone(); let reading_owner = owner.clone();
        let pending = tokio::spawn(async move { reading.forge_ci_request(&reading_owner,selected,&CancellationToken::new()).await });
        tokio::time::timeout(Duration::from_secs(15),gate.entered.notified()).await?;
        let ForgeReadOwner::Repository { repository,account } = &owner else { unreachable!() };
        runtime.execute(UiCommand::Forge { request:ForgeAccountsRequest::BindRepository { repository:repository.clone(),account:second.id } }).await?;
        assert_eq!(accounts,runtime.forge_accounts().connections()?);
        gate.release.notify_one();
        assert!(tokio::time::timeout(Duration::from_secs(15),pending).await??.is_err());
        runtime.execute(UiCommand::Forge { request:ForgeAccountsRequest::BindRepository { repository:repository.clone(),account:account.clone() } }).await?;
        assert!(runtime.forge_ci_request(&owner,request(&fixture,&owner,None,true),&CancellationToken::new()).await.is_err());
        runtime.shutdown().await;
    }
    println!("CI_RUNTIME_UNCHANGED_ACCOUNTS_BINDING_FENCE_OK"); Ok(())
}

#[tokio::test]
async fn runtime_ci_review_head_change_rejects_publication() -> provider::Result<()> {
    for forge in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture = provider::Fixture::start(forge).await?;
        let directory = tempfile::tempdir()?;
        let runtime = open_runtime(directory.path());
        let owner = connect(&runtime,&fixture,directory.path()).await;
        let gate = fixture.pause(if forge==ForgeKind::Github {"/check-runs"} else {"/bridges"});
        let selected = request(&fixture,&owner,None,false);
        let reading = runtime.clone(); let reading_owner = owner.clone();
        let pending = tokio::spawn(async move { reading.forge_ci_request(&reading_owner,selected,&CancellationToken::new()).await });
        tokio::time::timeout(Duration::from_secs(15),gate.entered.notified()).await?;
        {
            let mut replies = fixture.replies.lock();
            let sha = serde_json::json!("2222222222222222222222222222222222222222");
            if forge==ForgeKind::Github { replies.get_mut("/api/v3/repos/group/repo/pulls/17").unwrap().body["head"]["sha"] = sha; }
            else { replies.get_mut("/api/v4/projects/71/merge_requests/17").unwrap().body["sha"] = sha; }
        }
        gate.release.notify_one();
        assert!(tokio::time::timeout(Duration::from_secs(15),pending).await??.is_err());
        assert!(runtime.forge_ci_request(&owner,request(&fixture,&owner,None,true),&CancellationToken::new()).await.is_err());
        runtime.shutdown().await;
    }
    println!("CI_RUNTIME_MOVING_REVIEW_HEAD_FENCE_OK"); Ok(())
}

#[tokio::test]
async fn runtime_ci_offline_app_cache_does_not_request_membership() -> provider::Result<()> {
    let fixture = provider::Fixture::start(ForgeKind::Github).await?;
    fixture.set("/api/v3/user/installations",serde_json::json!({"installations":[{"id":41,"app_id":167,"repository_selection":"selected","suspended_at":null,"suspended_by":null,"permissions":{"issues":"read"}}]}));
    fixture.set("/api/v3/user/installations/41/repositories",serde_json::json!({"repositories":[{"id":71,"node_id":"repo-node"}]}));
    let directory = tempfile::tempdir()?;
    let runtime = open_runtime(directory.path());
    let owner = connect(&runtime,&fixture,directory.path()).await;
    let ForgeReadOwner::Repository { account,.. } = &owner else { unreachable!() };
    // Private authorization fixture metadata, not authentication-acquisition evidence.
    let previous = runtime.core().forge_account(account)?.unwrap();
    let mut app_account = previous.clone();
    app_account.method = ForgeAuthMethod::GithubApp;
    app_account.installations = vec!["41".into()];
    app_account.authorization_generation += 1;
    assert!(runtime.core().compare_exchange_forge_account(Some(&previous),&app_account)?);
    let online = runtime.forge_ci_request(&owner,request(&fixture,&owner,None,false),&CancellationToken::new()).await?;
    assert!(fixture.seen.lock().iter().any(|path| path.contains("installations/41/repositories")));
    let offline = request(&fixture,&owner,None,true);
    drop(fixture);
    let cached = tokio::time::timeout(Duration::from_secs(5),runtime.forge_ci_request(&owner,offline.clone(),&CancellationToken::new())).await??;
    assert_eq!(cached.observation,online.observation);
    assert_eq!(cached.fetched_ms,online.fetched_ms);
    assert!(matches!(cached.freshness,ForgeFreshness::Stale { reason:ForgeStaleReason::Offline,.. }));
    runtime.forge_accounts().logout(account).await?;
    assert!(runtime.forge_ci_request(&owner,offline,&CancellationToken::new()).await.is_err());
    runtime.shutdown().await;
    println!("CI_RUNTIME_CACHE_ONLY_APP_OFFLINE_OK"); Ok(())
}
