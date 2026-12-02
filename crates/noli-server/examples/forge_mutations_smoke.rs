//! Disposable Core + Runtime + account SecretStore + strict native TLS restart qualification.
//! Provider effects are real HTTP writes to a stateful fixture, not adapter callbacks.
#[path="../../noli-forge/tests/native_mutations.rs"]
pub mod native;
use std::{path::Path,sync::{Arc,atomic::Ordering}};
use noli_core::{Core,CommandId,DecidedEvent,ProjectId,ThreadId,ForgeRemoteBinding,ForgeRemoteDirection};
use noli_server::{runtime::{Runtime,RuntimeConfig,ServerIdentity},secrets::FileStore};
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;
#[cfg(feature="snapshot-profile")]
use futures::{SinkExt,StreamExt};
type Result<T,E=Box<dyn std::error::Error+Send+Sync>>=std::result::Result<T,E>;
pub fn runtime(paths:&noli_server::paths::ServerPaths,core:Arc<Core>)->Result<Arc<Runtime>> {
    let server_id=noli_server::paths::server_id(paths)?;
    Ok(Runtime::with_factory(core,RuntimeConfig {identity:ServerIdentity {server_id,server_version:"isolated-171".into(),started_ms:0},data_dir:paths.data.clone(),host:noli_host::Host::local(),launcher:Arc::new(noli_adapter_omp::LocalLauncher::default()),omp_path:None,secrets:Arc::new(FileStore::new(paths.secrets())),live:Arc::new(|_,_|{})},Arc::new(|_|Arc::new(noli_adapter_fake::FakeAgent::new())))?)
}
fn git(path:&Path,args:&[&str])->Result<()> {
    let result=std::process::Command::new("git").args(args).current_dir(path).env("GIT_CONFIG_GLOBAL","/dev/null").env("GIT_CONFIG_SYSTEM","/dev/null").output()?;
    if !result.status.success(){return Err(format!("Disposable Git setup: {}",String::from_utf8_lossy(&result.stderr)).into());}Ok(())
}
pub fn thread(core:&Core,path:&Path,fixture:&native::Fixture)->Result<(ThreadId,ForgeRepositoryRef)> {
    let checkout=path.join("checkout");std::fs::create_dir(&checkout)?;
    git(&checkout,&["init","--initial-branch=topic"])?;
    git(&checkout,&["-c","user.name=Fixture","-c","user.email=fixture@example.invalid","commit","--allow-empty","-m","Fixture"])?;
    let remote=format!("{}/group/repo.git",fixture.origin.web_base);
    git(&checkout,&["remote","add","origin",&remote])?;git(&checkout,&["symbolic-ref","refs/remotes/origin/HEAD","refs/remotes/origin/main"])?;
    let project=ProjectId::generate();let thread=ThreadId::generate();let repository=fixture.identity(0)?.target.repository_ref();
    core.put_forge_repository(&ForgeRepository {repository:repository.clone(),path:"group/repo".into(),web_url:format!("{}/group/repo",fixture.origin.web_base),default_branch:Some("main".into()),upstream:None,fetched_ms:1},None,1)?;
    let mut identity=noli_forge::identity_from_url("origin",&remote,&[fixture.origin.clone()]).ok_or("fixture origin mapping")?;identity.stable=Some(repository.id.clone());
    core.apply(None,&CommandId::generate(),vec![DecidedEvent::ProjectAdded {project_id:project.clone(),name:"Journal fixture".into(),path:checkout.to_str().ok_or("checkout path")?.into(),is_git:true,default_branch:Some("main".into())},DecidedEvent::ProjectRepositorySet {project_id:project.clone(),repository:Some(identity.clone())}],vec![])?;
    for direction in [ForgeRemoteDirection::Fetch,ForgeRemoteDirection::Push] {core.bind_forge_remote(&ForgeRemoteBinding {project_id:project.clone(),remote:"origin".into(),direction,locator_key:identity.key.clone(),origin:fixture.origin.id.clone(),stable:Some(repository.id.clone())})?;}
    core.apply(Some(&thread),&CommandId::generate(),vec![DecidedEvent::ThreadCreated {project_id:Some(project),title:"Native journal".into(),workspace:Workspace {kind:WorkspaceKind::Checkout,path:checkout.to_str().ok_or("checkout path")?.into(),branch:Some("topic".into()),base:Some("main".into())},settings:ThreadSettings {prewalk:None,auto_compaction:None,extended_context:None,approval:ApprovalMode::AlwaysAsk,model:None,thinking:None,profile:None}},DecidedEvent::ChangeLinked {forge:fixture.origin.provider,host:identity.host.clone(),repository:identity.path.clone(),number:17,link:ChangeLinkSource::Manual,url:Some(format!("{}/group/repo",fixture.origin.web_base))}],vec![])?;
    core.bind_forge_review_context(&thread,&identity,&identity,"topic")?;
    Ok((thread,repository))
}
const SEED_DRIVER: &str = r###"
import assert from 'node:assert/strict';
import { constants } from 'node:fs';
import { cp, mkdir, readFile, writeFile } from 'node:fs/promises';
import { basename, join } from 'node:path';
const input = JSON.parse(process.env.NOLI_JOURNAL_SEED);
const binary = /^(\d+\.\d+\.\d+)-(omp-[a-z]+-[a-z0-9_]+)-([a-f0-9]{64})$/.exec(basename(input.sdk));
const bridge = /^(\d+\.\d+\.\d+)-([a-f0-9]{40})$/.exec(basename(input.bridge));
assert(binary && bridge, 'Exact immutable official SDK and producer directories required');
const manifest = JSON.parse(await readFile(join(input.sdk, 'sdk/node_modules/@oh-my-pi/pi-coding-agent/package.json'), 'utf8'));
assert.equal(manifest.name, '@oh-my-pi/pi-coding-agent'); assert.equal(manifest.version, binary[1]);
const bridgeManifest = JSON.parse(await readFile(join(input.bridge, 'package.json'), 'utf8'));
assert.equal(bridgeManifest.name, 'omp-noli'); assert.equal(bridgeManifest.version, bridge[1]);
const managed = join(input.data, 'managed-omp');
const release = join(managed, 'releases', basename(input.sdk));
await mkdir(join(release, 'sdk'), { recursive: true, mode: 0o700 });
for (const file of ['omp', 'sdk-ready.json', 'sdk/package.json', 'sdk/bun.lock', 'sdk/official-package.tgz', 'sdk/node_modules']) {
  await cp(join(input.sdk, file), join(release, file), { recursive: true, preserveTimestamps: true, verbatimSymlinks: true, mode: constants.COPYFILE_FICLONE });
}
await mkdir(join(input.data, 'bridge-releases'), { recursive: true, mode: 0o700 });
await cp(input.bridge, join(input.data, 'bridge-releases', basename(input.bridge)), { recursive: true, preserveTimestamps: true, verbatimSymlinks: true, mode: constants.COPYFILE_FICLONE });
const id = crypto.randomUUID();
await mkdir(join(managed, 'generations', id, 'root'), { recursive: true, mode: 0o700 });
await writeFile(join(managed, 'active.json'), JSON.stringify({ format: 1, id,
  binary: { version: binary[1], asset: binary[2], sha256: binary[3] },
  bridge_version: bridge[1], bridge_commit: bridge[2], state_generation: id, previous: null }), { mode: 0o600 });
await writeFile(join(managed, 'activation.json'), 'null', { mode: 0o600 });
process.stdout.write(JSON.stringify({sdk_version:binary[1],sdk_sha256:binary[3],bridge_version:bridge[1],bridge_commit:bridge[2]}));
"###;
pub async fn seed_runtime(path: &Path) -> Result<()> {
    let required = |name| -> Result<std::path::PathBuf> {
        let path = std::path::PathBuf::from(std::env::var_os(name).ok_or_else(|| format!("Set {name} to its immutable qualification input"))?);
        if !path.is_absolute() { return Err(format!("{name} must be absolute").into()); }
        Ok(path)
    };
    let bun = required("NOLI_TEST_BUN")?;
    let sdk = required("NOLI_TEST_OMP_ARTIFACT")?;
    let bridge = required("NOLI_TEST_FORGE_BRIDGE_ARTIFACT")?;
    let output = tokio::process::Command::new(bun).args(["--no-env-file", "--eval", SEED_DRIVER])
        .env_clear().env("BUN_BE_BUN", "1").env("HOME", path).env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("NOLI_JOURNAL_SEED", serde_json::json!({"data":path,"sdk":sdk,"bridge":bridge}).to_string())
        .kill_on_drop(true).output().await?;
    if !output.status.success() { return Err(format!("Immutable runtime seed failed: {}", String::from_utf8_lossy(&output.stderr)).into()); }
    std::fs::write(path.join("qualification-inputs.json"), output.stdout)?;
    Ok(())
}
#[cfg(feature="snapshot-profile")]
async fn scenario(fixture:&native::Fixture,index:usize,fault:usize)->Result<()> {
    fixture.reset();
    let directory=tempfile::Builder::new().prefix("noli-journal-").tempdir_in("/tmp")?;
    let database=directory.path().join("noli.db");let core=Arc::new(Core::open(&database)?);
    core.put_forge_ca_policy(fixture.origin.ca_policy.as_ref().ok_or("fixture trust")?,fixture.pem.as_bytes())?;
    core.put_forge_origin(&fixture.origin)?;
    let (thread,repository)=thread(&core,directory.path(),fixture)?;
    let paths=noli_server::paths::ServerPaths::new(directory.path().into(),directory.path().into());
    let initial=runtime(&paths,core.clone())?;
    let service=initial.forge_accounts();let cancel=CancellationToken::new();
    let account=service.connect_token(&fixture.origin.id,Zeroizing::new(native::TOKEN.into()),ForgeCredentialScope::ThisMachine,&cancel).await?;
    service.bind_repository(&repository,&account.id)?;
    let mut template=fixture.identity(index)?;template.target.account=account.id;
    seed_runtime(directory.path()).await?;
    let selection_path=directory.path().join("managed-omp/active.json");let selected=std::fs::read(&selection_path)?;
    let running=start_server(&paths).await?;let connection=connect(&paths);
    let engine=running.profile_runtime();
    drop(engine.profile_capture_forge_caller()?);
    let armed=engine.profile_capture_forge_caller()?;
    assert!(engine.profile_capture_forge_caller().is_err(),"Only one capture may be armed per Runtime");
    let mut rpc=JournalRpc::connect(&paths.socket()).await?;
    let command_id=noli_ui_api::CommandId(uuid::Uuid::now_v7().to_string());
    let request=CommandRequest {command_id:Some(command_id.clone()),expected:None,command:UiCommand::ForgeMutations {thread_id:thread.to_string(),request:ForgeMutationsRequest::Prepare {target:template.target.clone(),payload:template.payload.clone(),precondition:template.precondition.clone()}}};
    let prepared=rpc.operation(request.clone()).await?;
    assert_eq!(prepared.identity.owner,ForgeMutationOwner::Rpc { session_id: rpc.session_id.clone() });assert_eq!(prepared.identity.command_id,command_id.0);
    assert_eq!(rpc.operation(request.clone()).await?,prepared,"A repeated command must return its original operation");
    assert_eq!(rpc.status(&command_id).await?,prepared);
    let mut changed=request.clone();
    if let UiCommand::ForgeMutations {request:ForgeMutationsRequest::Prepare {payload,..},..}=&mut changed.command {*payload=ForgeMutationPayload::Comment {body:"Changed receipt payload".into()};}
    assert!(matches!(rpc.call(changed.clone()).await?,noli_wire::Outcome::Err {error} if error.code=="command.id_reused"));
    let unrelated=CommandRequest {command_id:Some(command_id.clone()),expected:None,command:UiCommand::Forge {request:ForgeAccountsRequest::Logout {account:template.target.account.clone()}}};
    assert!(matches!(rpc.call(unrelated).await?,noli_wire::Outcome::Err {error} if error.code=="command.id_reused"));
    assert_eq!(core.forge_mutations_for_thread(thread.as_str(),None,None)?.operations.len(),1);
    let caller=armed.take(&prepared.identity.operation_id)?;
    assert!(initial.profile_dispatch_forge_mutation(&caller,&prepared,&cancel).await.is_err(),"A sealed caller cannot cross Runtime instances");
    drop(initial);drop(service);
    engine.profile_check_forge_mutation_denials(&caller,&prepared).await?;
    let mut altered=prepared.clone();altered.identity.payload_digest.push('0');
    assert!(engine.profile_dispatch_forge_mutation(&caller,&altered,&cancel).await.is_err());
    assert_eq!(fixture.state.lock().effects,0,"Denied or altered approval records cannot send");
    let approval = core.forge_approval(&prepared.identity.operation_id)?.ok_or("approval missing")?;
    engine.profile_decide_forge_mutation(&caller, &ForgeApprovalAnswer { operation_id: prepared.identity.operation_id.clone(),
        digest: approval.binding.digest, decision: ForgeApprovalDecision::Approve { destructive_confirmation: None } }, &cancel).await?;
    let injected=rusqlite::Connection::open(&database)?;
    if fault==0 {cancel.cancel();}
    else if fault==1 {fixture.drop_response.store(true,Ordering::SeqCst);}
    else if fault==2 {injected.execute_batch("CREATE TRIGGER fixture_commit_fault BEFORE UPDATE ON forge_mutations WHEN NEW.state='acknowledged' BEGIN SELECT RAISE(ABORT,'injected after-response commit fault'); END;")?;}
    if fault==3 {
        let (left,right)=tokio::join!(engine.profile_dispatch_forge_mutation(&caller,&prepared,&cancel),engine.profile_dispatch_forge_mutation(&caller,&prepared,&cancel));
        assert_eq!(usize::from(left.is_ok())+usize::from(right.is_ok()),1,"Exactly one concurrent coordinator may consume an approved record");
    } else {
        let result=engine.profile_dispatch_forge_mutation(&caller,&prepared,&cancel).await;
        if fault==1 {assert_eq!(result?.state,ForgeMutationState::Unknown);}
        else {assert!(result.is_err(),"Cancellation or the injected durable commit fault must be reported");}
    }
    if fault==2 {injected.execute_batch("DROP TRIGGER fixture_commit_fault;")?;}
    drop(injected);
    let before=core.forge_mutation(&prepared.identity.operation_id)?.ok_or("durable coordinator intent")?;
    assert_eq!(before.state,match fault {0=>ForgeMutationState::Prepared,1=>ForgeMutationState::Unknown,2=>ForgeMutationState::Dispatched,_=>ForgeMutationState::Acknowledged});
    assert_eq!(fixture.state.lock().effects,usize::from(fault!=0));
    if fault==1 {assert!(core.thread(&thread)?.needs_attention,"Unknown must raise actual thread attention");}
    let identity=prepared.identity.clone();
    drop(caller);rpc.socket.close(None).await?;connection.shutdown().await;running.shutdown();running.wait().await?;drop(core);
    let running=start_server(&paths).await?;let connection=connect(&paths);
    let mut rpc=JournalRpc::connect(&paths.socket()).await?;
    assert_ne!(identity.owner,ForgeMutationOwner::Rpc { session_id: rpc.session_id.clone() },"Restart must establish a new authenticated session");
    assert_eq!(rpc.status(&command_id).await?,prepared,"The RPC receipt must preserve the original prepare outcome and operation correlation");
    assert_eq!(rpc.operation(request).await?,prepared,"Receipt replay after restart must not prepare another operation");
    assert!(matches!(rpc.call(changed).await?,noli_wire::Outcome::Err {error} if error.code=="command.id_reused"));
    rpc.socket.close(None).await?;
    let record=tokio::time::timeout(std::time::Duration::from_secs(30),async {
        loop {
            let response=connection.call(UiCommand::ForgeMutations {thread_id:thread.to_string(),request:ForgeMutationsRequest::List {target:None,cursor:None}},None).await.map_err(|error|format!("journal RPC: {error:?}"))?;
            let UiCommandResult::ForgeMutations(ForgeMutationsResponse::List(page))=response else{return Err("wrong journal RPC response".to_owned());};
            if let Some(record)=page.operations.into_iter().find(|record|record.identity.operation_id==identity.operation_id && record.state==if fault==0 {ForgeMutationState::Prepared} else {ForgeMutationState::Acknowledged}) {return Ok(record);}
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }).await??;
    assert_eq!(record.identity,identity);assert_eq!(record.evidence.is_some(),fault!=0);
    assert_eq!(fixture.state.lock().effects,usize::from(fault!=0));
    let response=connection.call(UiCommand::ForgeMutations {thread_id:thread.to_string(),request:ForgeMutationsRequest::Reconcile {operation_id:identity.operation_id.clone()}},None).await.map_err(|error|format!("reconcile RPC: {error:?}"))?;
    assert!(matches!(response,UiCommandResult::ForgeMutations(ForgeMutationsResponse::Operation(_))));
    assert_eq!(fixture.state.lock().effects,usize::from(fault!=0));
    let raw=std::fs::read(&database)?;assert!(!raw.windows(native::TOKEN.len()).any(|value|value==native::TOKEN.as_bytes()));
    let ForgeMutationOwner::Rpc { session_id } = &identity.owner else { return Err("expected authenticated RPC owner".into()); };
    assert!(uuid::Uuid::parse_str(session_id).is_ok());assert!(uuid::Uuid::parse_str(&identity.command_id).is_ok());
    assert!(serde_json::from_value::<ForgeMutationsRequest>(serde_json::json!({"op":"dispatch","operation_id":identity.operation_id})).is_err());
    if index==0 && fault==0 {
        connection.call(UiCommand::Forge {request:ForgeAccountsRequest::Logout {account:identity.actor.account.clone()}},None).await.map_err(|error|format!("logout RPC: {error:?}"))?;
        let reads=fixture.state.lock().reads;
        let history=connection.call(UiCommand::ForgeMutations {thread_id:thread.to_string(),request:ForgeMutationsRequest::List {target:Some(identity.target.clone()),cursor:None}},None).await.map_err(|error|format!("offline journal RPC: {error:?}"))?;
        let UiCommandResult::ForgeMutations(ForgeMutationsResponse::List(page))=history else{return Err("wrong local history response".into());};
        assert_eq!(page.operations.len(),1);assert_eq!(page.operations[0].identity.actor,identity.actor);assert_eq!(fixture.state.lock().reads,reads);
        assert!(connection.call(UiCommand::ForgeMutations {thread_id:thread.to_string(),request:ForgeMutationsRequest::Reconcile {operation_id:identity.operation_id.clone()}},None).await.is_err());
    }
    connection.shutdown().await;running.shutdown();running.wait().await?;
    assert_eq!(std::fs::read(&selection_path)?,selected,"Journal recovery must not activate another runtime release");
    assert_eq!(std::fs::read_dir(directory.path().join("managed-omp/releases"))?.count(),1,"No new runtime release may be downloaded");
    println!("PASS {:?} operation={index} fault={fault} authenticated_runtime_dispatch=true actual_effects={} durable={:?} evidence={} restart_read_only=true command_replay_and_status_preserved=true",fixture.origin.provider,fixture.state.lock().effects,record.state,record.evidence.is_some());
    Ok(())
}

pub async fn start_server(paths:&noli_server::paths::ServerPaths)->Result<noli_server::Running> {
    Ok(noli_server::start(noli_server::Config {paths:paths.clone(),secret_store:SecretStoreKind::File,limits:noli_wire::Limits::DEFAULT,agent:Some(Arc::new(|_|Arc::new(noli_adapter_fake::FakeAgent::new())))}).await?)
}
pub fn connect(paths:&noli_server::paths::ServerPaths)->noli_client::ServerConnection {
    noli_client::ServerConnection::start(noli_client::Machine::this_device(),Arc::new(noli_client::LocalSocket::connect_only(paths.socket())),
        noli_client::ConnectOptions::new(noli_client::ClientInfo { name: "native-journal-qualification".into(), version: env!("CARGO_PKG_VERSION").into(), device: uuid::Uuid::now_v7().to_string(), kind: None }))
}
async fn prepare_rpc(connection:&noli_client::ServerConnection,thread:&ThreadId,template:&ForgeMutationIdentity)->Result<ForgeMutationRecord> {
    let result=connection.call(UiCommand::ForgeMutations {thread_id:thread.to_string(),request:ForgeMutationsRequest::Prepare {target:template.target.clone(),payload:template.payload.clone(),precondition:template.precondition.clone()}},None).await.map_err(|error|format!("prepare RPC: {error:?}"))?;
    let UiCommandResult::ForgeMutations(ForgeMutationsResponse::Operation(record))=result else{return Err("wrong prepare RPC response".into());};
    assert_eq!(record.state,ForgeMutationState::Prepared);assert!(record.evidence.is_none());Ok(record)
}
#[cfg(feature="snapshot-profile")]
async fn coordinator_races(fixture:&native::Fixture)->Result<()> {
    use std::time::Duration;
    for fault in ["cancel", "logout", "remote", "review_remote", "binding"] {
        fixture.reset();
        let directory=tempfile::Builder::new().prefix("noli-journal-races-").tempdir_in("/tmp")?;
        let database=directory.path().join("noli.db");let core=Arc::new(Core::open(&database)?);
        core.put_forge_ca_policy(fixture.origin.ca_policy.as_ref().ok_or("fixture trust")?,fixture.pem.as_bytes())?;core.put_forge_origin(&fixture.origin)?;
        let (thread,repository)=thread(&core,directory.path(),fixture)?;
        let paths=noli_server::paths::ServerPaths::new(directory.path().into(),directory.path().into());
        let initial=runtime(&paths,core.clone())?;let service=initial.forge_accounts();
        let account=service.connect_token(&fixture.origin.id,Zeroizing::new(native::TOKEN.into()),ForgeCredentialScope::ThisMachine,&CancellationToken::new()).await?;
        service.bind_repository(&repository,&account.id)?;drop(service);drop(initial);
        seed_runtime(directory.path()).await?;
        let running=start_server(&paths).await?;let connection=connect(&paths);let engine=running.profile_runtime().clone();
        let mut template=fixture.identity(0)?;template.target.account=account.id.clone();
        let capture=engine.profile_capture_forge_caller()?;let prepared=prepare_rpc(&connection,&thread,&template).await?;
        let caller=capture.take(&prepared.identity.operation_id)?;
        let suffix=if fixture.origin.provider==ForgeKind::Github {"/comments"} else {"/notes"};
        let native_gate=fixture.pause_next_read(suffix);let cancel=CancellationToken::new();
        let send={let engine=engine.clone();let prepared=prepared.clone();let cancel=cancel.clone();tokio::spawn(async move {engine.profile_dispatch_forge_mutation(&caller,&prepared,&cancel).await})};
        tokio::time::timeout(Duration::from_secs(30),native_gate.entered.notified()).await?;
        // Skip the post-GET check and suspend the final evidence-adoption authority await.
        let authority=engine.profile_pause_forge_authority(1)?;
        native_gate.release.notify_one();tokio::time::timeout(Duration::from_secs(30),authority.entered()).await?;
        let outcome=if fault=="cancel" {
            cancel.cancel();
            let outcome=tokio::time::timeout(Duration::from_secs(2),send).await???;
            authority.release();outcome
        } else {
            match fault {
                "logout" => {engine.forge_accounts().logout(&account.id).await?;},
                "remote" => git(&directory.path().join("checkout"),&["remote","set-url","origin",&format!("{}/group/replaced.git",fixture.origin.web_base)])?,
                "review_remote" => git(&directory.path().join("checkout"),&["config","noli.reviewRemote","different-target"] )?,
                "binding" => {
                    let mut replacement=core.forge_repository(&repository)?.ok_or("stored repository")?;
                    replacement.repository.id=if fixture.origin.provider==ForgeKind::Github {StableRepositoryId::Github {repository_id:"72".into(),node_id:"other-node".into()}} else {StableRepositoryId::Gitlab {project_id:"72".into()}};
                    replacement.path="group/replaced".into();replacement.web_url=format!("{}/group/replaced",fixture.origin.web_base);
                    core.put_forge_repository(&replacement,None,fixture.origin.revision)?;
                    let project=ProjectId::new(core.thread(&thread)?.project_id.ok_or("owning project")?);
                    let observed=core.project(&project)?.repository.ok_or("project repository")?;
                    core.bind_forge_remote(&ForgeRemoteBinding {project_id:project,remote:"origin".into(),direction:ForgeRemoteDirection::Fetch,locator_key:observed.key,origin:repository.origin.clone(),stable:Some(replacement.repository.id)})?;
                },
                _ => unreachable!(),
            }
            authority.release();tokio::time::timeout(Duration::from_secs(10),send).await???
        };
        assert_eq!(outcome.state,ForgeMutationState::Unknown);assert!(outcome.evidence.is_none());assert_eq!(fixture.state.lock().effects,1);
        println!("PASS {:?} final_authority_await={fault} no_false_ack=true bounded_cancel={}",fixture.origin.provider,fault=="cancel");
        if fault=="cancel" {
            let authority=engine.profile_pause_forge_authority(0)?;let cancel=CancellationToken::new();
            let recovery={let engine=engine.clone();let cancel=cancel.clone();tokio::spawn(async move {engine.resume_forge_mutations(&cancel).await})};
            tokio::time::timeout(Duration::from_secs(30),authority.entered()).await?;cancel.cancel();
            tokio::time::timeout(Duration::from_secs(2),recovery).await???;authority.release();
            let capture=engine.profile_capture_forge_caller()?;let second=prepare_rpc(&connection,&thread,&template).await?;
            let caller=capture.take(&second.identity.operation_id)?;fixture.drop_response.store(true,Ordering::SeqCst);
            assert_eq!(engine.profile_dispatch_forge_mutation(&caller,&second,&CancellationToken::new()).await?.state,ForgeMutationState::Unknown);
            let first=core.forge_mutations_pending(None)?.operations.first().ok_or("pending recovery record")?.identity.operation_id.clone();
            let native_gate=fixture.pause_next_read(suffix);
            let recovery={let engine=engine.clone();tokio::spawn(async move {engine.resume_forge_mutations(&CancellationToken::new()).await})};
            tokio::time::timeout(Duration::from_secs(30),native_gate.entered.notified()).await?;
            let winner=connection.call(UiCommand::ForgeMutations {thread_id:thread.to_string(),request:ForgeMutationsRequest::Reconcile {operation_id:first}},None).await.map_err(|error|format!("concurrent reconcile RPC: {error:?}"))?;
            assert!(matches!(winner,UiCommandResult::ForgeMutations(ForgeMutationsResponse::Operation(record)) if record.state==ForgeMutationState::Acknowledged));
            native_gate.release.notify_one();
            assert_eq!(tokio::time::timeout(Duration::from_secs(30),recovery).await???,1,"A stale first record must not prevent the next record from reconciling");
            assert!(core.forge_mutations_pending(None)?.operations.is_empty());assert_eq!(fixture.state.lock().effects,2);
            let capture=engine.profile_capture_forge_caller()?;let third=prepare_rpc(&connection,&thread,&template).await?;
            let caller=capture.take(&third.identity.operation_id)?;fixture.drop_response.store(true,Ordering::SeqCst);
            assert_eq!(engine.profile_dispatch_forge_mutation(&caller,&third,&CancellationToken::new()).await?.state,ForgeMutationState::Unknown);
            let injected=rusqlite::Connection::open(&database)?;
            injected.execute_batch("CREATE TRIGGER fixture_recovery_fault BEFORE UPDATE ON forge_mutations WHEN NEW.state='acknowledged' BEGIN SELECT RAISE(ABORT,'unexpected recovery database fault'); END;")?;
            assert!(matches!(engine.resume_forge_mutations(&CancellationToken::new()).await,Err(noli_server::runtime::Failure::Core(noli_core::CoreError::Storage(_)))));
            injected.execute_batch("DROP TRIGGER fixture_recovery_fault;")?;
            assert_eq!(core.forge_mutation(&third.identity.operation_id)?.ok_or("third operation")?.state,ForgeMutationState::Unknown);
            assert_eq!(engine.resume_forge_mutations(&CancellationToken::new()).await?,1);assert_eq!(fixture.state.lock().effects,3);
            println!("PASS {:?} recovery_authority_cancel_bounded=true concurrent_RPC_winner_does_not_abort_later_rows=true unexpected_database_error_preserved=true effects=3",fixture.origin.provider);
        }
        connection.shutdown().await;running.shutdown();running.wait().await?;
    }
    Ok(())
}

#[cfg(feature="snapshot-profile")]
#[derive(Clone, Default)]
struct OfficialProvider {
    requests: Arc<parking_lot::Mutex<Vec<serde_json::Value>>>,
}

#[cfg(feature="snapshot-profile")]
async fn official_completion(
    axum::extract::State(provider): axum::extract::State<OfficialProvider>,
    axum::Json(request): axum::Json<serde_json::Value>,
) -> std::result::Result<impl axum::response::IntoResponse, axum::http::StatusCode> {
    use serde_json::{Value, json};
    provider.requests.lock().push(request.clone());
    if request["model"] != "stable" { return Err(axum::http::StatusCode::BAD_REQUEST); }
    let messages = request["messages"].as_array().ok_or(axum::http::StatusCode::BAD_REQUEST)?;
    let scenario = messages.iter().rev().filter(|message| message["role"] == "user")
        .find_map(|message| {
            [("JOURNAL_FACTS:", "FACTS"), ("JOURNAL_CANCEL:", "CANCEL"), ("JOURNAL_RESUME:", "RESUME"), ("JOURNAL_BRANCH:", "BRANCH")]
                .into_iter().find_map(|(prefix, scenario)| {
                    let content = &message["content"];
                    (content.as_str().is_some_and(|text| text.contains(prefix))
                        || content.as_array().is_some_and(|blocks| blocks.iter().any(|block| block["text"].as_str().is_some_and(|text| text.contains(prefix)))))
                        .then_some(scenario)
                })
        }).ok_or(axum::http::StatusCode::BAD_REQUEST)?;
    let after_tool = messages.last().is_some_and(|message| message["role"] == "tool");
    let delta = if after_tool {
        json!({"role":"assistant","content":format!("NATIVE_JOURNAL_{scenario}_OK")})
    } else {
        if !request["tools"].as_array().is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "bash")) {
            return Err(axum::http::StatusCode::BAD_REQUEST);
        }
        let suffix = scenario.to_lowercase();
        let command = if scenario == "CANCEL" {
            "printf '%s' \"$$\" > native-journal-cancel-pid; printf RUNNING > native-journal-cancel; sleep 12; printf LATE > native-journal-late".to_owned()
        } else {
            format!("printf '%s' \"$$\" > native-journal-{suffix}-pid; printf NATIVE_TOOL_{scenario} > native-journal-{suffix}")
        };
        json!({"role":"assistant","tool_calls":[{"index":0,"id":format!("call_journal_{suffix}"),"type":"function","function":{"name":"bash","arguments":json!({"command":command,"timeout":20}).to_string()}}]})
    };
    let chunk = |delta: Value, finish: Value| json!({"id":"chatcmpl-journal","object":"chat.completion.chunk","created":1,"model":"stable","choices":[{"index":0,"delta":delta,"finish_reason":finish}]}).to_string();
    let stream = format!("data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        chunk(delta, Value::Null), chunk(json!({}), json!(if after_tool { "stop" } else { "tool_calls" })),
        json!({"id":"chatcmpl-journal","object":"chat.completion.chunk","created":1,"model":"stable","choices":[],"usage":{"prompt_tokens":32,"completion_tokens":12,"total_tokens":44}}));
    Ok(([(axum::http::header::CONTENT_TYPE, "text/event-stream")], stream))
}

#[cfg(feature="snapshot-profile")]
async fn official_idle(engine: &Arc<Runtime>, thread: &ThreadId, file: &Path, marker: &str) -> Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        loop {
            let snapshot = engine.thread_snapshot(thread.as_str())?;
            if engine.core().open_turns(thread)?.is_empty() && snapshot.thread.activity == ThreadActivity::Idle
                && std::fs::read_to_string(file).is_ok_and(|history| history.contains(marker)) {
                assert!(!engine.core().last_turn_failed(thread)?);
                assert_eq!(snapshot.live.process, ProcessState::Live);
                assert_eq!(snapshot.live.session.as_ref().and_then(|session| session.model.as_ref()).map(|model| model.id.as_str()), Some("noli-openai-chat/stable"));
                let messages = std::fs::read_to_string(file)?.lines().map(serde_json::from_str::<serde_json::Value>).collect::<std::result::Result<Vec<_>, _>>()?;
                assert!(messages.iter().any(|row| row["type"] == "message" && row["message"]["role"] == "assistant"
                    && row["message"]["content"].as_array().is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "text" && block["text"] == marker))), "Native assistant result is absent from its own session file");
                return Ok::<(), Box<dyn std::error::Error + Send + Sync>>(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }).await??;
    Ok(())
}

#[cfg(feature="snapshot-profile")]
fn official_pid(file: &Path, binary: &Path) -> Result<i32> {
    let pid: i32 = std::fs::read_to_string(file)?.trim().parse()?;
    assert!(pid > 1 && pid != std::process::id() as i32);
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None)?;
    // Embedded native bash's $$ must identify OMP itself, not a tool subprocess.
    let observed = std::process::Command::new("/bin/ps").args(["-p", &pid.to_string(), "-o", "comm="]).output()?;
    assert!(observed.status.success());
    assert_eq!(Path::new(std::str::from_utf8(&observed.stdout)?.trim()).canonicalize()?, binary.canonicalize()?);
    Ok(pid)
}

#[cfg(feature="snapshot-profile")]
async fn official_session() -> Result<()> {
    use futures::FutureExt;
    use serde_json::{Value, json};
    use std::time::Duration;
    let directory = tempfile::Builder::new().prefix("noli-journal-producer-").tempdir_in("/tmp")?;
    let evidence = tempfile::Builder::new().prefix("noli-journal-producer-evidence-").tempdir_in("/tmp")?.keep();
    let root = directory.path();
    let fixture = native::Fixture::start(ForgeKind::Gitlab).await?;
    let core = Arc::new(Core::open(&root.join("noli.db"))?);
    core.put_forge_ca_policy(fixture.origin.ca_policy.as_ref().ok_or("fixture trust")?, fixture.pem.as_bytes())?;
    core.put_forge_origin(&fixture.origin)?;
    let checkout = root.join("checkout");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let capabilities = noli_gateway::provider::ModelCapabilities {
        context_window: Some(32768), max_output_tokens: Some(1024), tools: true, parallel_tools: true,
        controls: Some(noli_gateway::provider::ModelControls { max_tokens: true, temperature: true, top_p: true, stop: true, ..Default::default() }),
        ..Default::default()
    };
    std::fs::create_dir_all(root.join("gateway"))?;
    std::fs::write(root.join("gateway/compatible-models.json"), serde_json::to_vec(&json!([{"base_url":format!("{url}/"),"models":[{"id":"stable","protocol":"open_ai_chat","capabilities":capabilities}]}]))?)?;
    // Immutable cache and paired selection are inputs, not installation/activation proof.
    seed_runtime(root).await?;
    let input: Value = serde_json::from_slice(&std::fs::read(root.join("qualification-inputs.json"))?)?;
    let artifact = std::path::PathBuf::from(std::env::var_os("NOLI_TEST_OMP_ARTIFACT").ok_or("missing immutable artifact")?);
    let binary = root.join("managed-omp/releases").join(artifact.file_name().ok_or("artifact name")?).join("omp");
    let selected = std::fs::read(root.join("managed-omp/active.json"))?;
    let paths = noli_server::paths::ServerPaths::new(root.into(), root.into());
    let running = noli_server::start(noli_server::Config { paths: paths.clone(), secret_store: SecretStoreKind::File, limits: noli_wire::Limits::DEFAULT, agent: None }).await?;
    let engine = running.profile_runtime().clone();
    let provider = OfficialProvider::default();
    let router = axum::Router::new().route("/v1/chat/completions", axum::routing::post(official_completion))
        .route("/v1/models", axum::routing::get(|| async { axum::Json(json!({"object":"list","data":[{"id":"stable","object":"model"}]})) }))
        .with_state(provider.clone());
    let http = tokio::spawn(async move { axum::serve(listener, router).await });
    let mut gateway_account = None;
    let mut forge_account = None;
    let mut histories = Vec::new();
    let mut proof = json!({"inputs":input,"paired_selection_is_input":true,"installer_activation_qualified":false,"phase":"onboarding"});
    let outcome = std::panic::AssertUnwindSafe(async {
        let mut rpc = JournalRpc::connect(&paths.socket()).await?;
        let initial_profile = core.settings()?.0.omp.default_profile;
        let preparation = rpc.command(UiCommand::OmpControl { profile: initial_profile, request: NativeControlRequest::Workflow { workflow: "onboarding.prepare".into(), parameters: Default::default(), confirmed: false } }).await?;
        let UiCommandResult::OmpControl(NativeControlResponse::Workflow(preparation)) = preparation else { return Err("wrong actual onboarding response".into()); };
        assert_eq!(preparation["completion"], true);
        let settings = core.settings()?.0.omp;
        let profile = settings.default_profile;
        assert_eq!(preparation["profile"], profile);
        assert!(settings.profiles.iter().any(|entry| entry.id == profile && entry.source == OmpProfileSource::Managed));
        let added = rpc.command(UiCommand::Gateway { request: gateway::GatewayRequest::KeysAdd { secret: gateway::KeySecret::new("journal-credential-free-model-fixture".into()), provider: gateway::ProviderKind::OpenAiCompatible, label: Some("Isolated journal producer".into()), base_url: Some(url.clone()), sync: gateway::SyncChoice::ThisMachine, workspace_id: None } }).await?;
        let UiCommandResult::Gateway(gateway::GatewayResponse::KeysAdd(account)) = added else { return Err("wrong actual gateway key response".into()); };
        gateway_account = Some(account.id);
        rpc.command(UiCommand::ServerRescan).await?;
        let mut info = engine.server_info();
        tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                if info.borrow().as_ref().and_then(|info| info.model_catalogs.get(&profile)).is_some_and(|catalog| catalog.models.iter().any(|model| model.id == "noli-openai-chat/stable")) { break; }
                info.changed().await?;
            }
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        }).await??;
        proof["managed_profile"] = json!(profile);
        // Git/project/forge association are fixture inputs; thread creation is real authenticated RPC.
        std::fs::create_dir(&checkout)?;
        git(&checkout, &["init", "--initial-branch=topic"])?;
        git(&checkout, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "--allow-empty", "-m", "Fixture"])?;
        let remote = format!("{}/group/repo.git", fixture.origin.web_base);
        git(&checkout, &["remote", "add", "origin", &remote])?;
        git(&checkout, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"])?;
        let project = ProjectId::generate();
        let repository = fixture.identity(0)?.target.repository_ref();
        core.put_forge_repository(&ForgeRepository { repository: repository.clone(), path: "group/repo".into(), web_url: format!("{}/group/repo", fixture.origin.web_base), default_branch: Some("main".into()), upstream: None, fetched_ms: 1 }, None, 1)?;
        let mut identity = noli_forge::identity_from_url("origin", &remote, &[fixture.origin.clone()]).ok_or("fixture origin mapping")?;
        identity.stable = Some(repository.id.clone());
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectAdded { project_id: project.clone(), name: "Journal producer fixture".into(), path: checkout.to_str().ok_or("checkout path")?.into(), is_git: true, default_branch: Some("main".into()) }, DecidedEvent::ProjectRepositorySet { project_id: project.clone(), repository: Some(identity.clone()) }], vec![])?;
        for direction in [ForgeRemoteDirection::Fetch, ForgeRemoteDirection::Push] {
            core.bind_forge_remote(&ForgeRemoteBinding { project_id: project.clone(), remote: "origin".into(), direction, locator_key: identity.key.clone(), origin: fixture.origin.id.clone(), stable: Some(repository.id.clone()) })?;
        }
        let created = rpc.command(UiCommand::ThreadsCreate { project_id: Some(project.to_string()), title: Some("Actual native journal producer".into()), worktree: false, base: None, settings: ThreadSettings { approval: ApprovalMode::Never, model: Some("noli-openai-chat/stable".into()), thinking: None, profile: Some(profile.clone()), auto_compaction: None, extended_context: None, prewalk: Some(gateway::policy::PrewalkOverride { enabled: Some(false), target: None }) } }).await?;
        let UiCommandResult::ThreadsCreate(created) = created else { return Err("wrong actual thread creation response".into()); };
        assert_eq!(created.settings.profile.as_deref(), Some(profile.as_str()));
        assert_eq!(Path::new(&created.workspace.path).canonicalize()?, checkout.canonicalize()?);
        let thread = ThreadId::new(created.id);
        assert!(core.active_binding(&thread)?.is_none(), "No native binding may be seeded");
        core.apply(Some(&thread), &CommandId::generate(), vec![DecidedEvent::ChangeLinked { forge: fixture.origin.provider, host: identity.host.clone(), repository: identity.path.clone(), number: 17, link: ChangeLinkSource::Manual, url: Some(format!("{}/group/repo", fixture.origin.web_base)) }], vec![])?;
        core.bind_forge_review_context(&thread, &identity, &identity, "topic")?;
        proof["thread"] = json!(thread);
        proof["thread_created_via"] = json!("authenticated threads.create after onboarding");
        let account = engine.forge_accounts().connect_token(&fixture.origin.id, Zeroizing::new(native::TOKEN.into()), ForgeCredentialScope::ThisMachine, &CancellationToken::new()).await?;
        forge_account = Some(account.id.clone());
        engine.forge_accounts().bind_repository(&repository, &account.id)?;
        proof["phase"] = json!("native_start");
        rpc.command(UiCommand::TurnsSend { thread_id: thread.to_string(), turn_id: uuid::Uuid::now_v7().to_string(), text: "JOURNAL_FACTS: run the native lifecycle tool".into(), context_source: None, images: vec![], delivery: PromptDelivery::Prompt }).await?;
        let binding = core.active_binding(&thread)?.ok_or("actual native binding missing")?;
        let file = std::path::PathBuf::from(binding.handle.0["sessionFile"].as_str().ok_or("actual native session file missing")?);
        assert!(file.canonicalize()?.starts_with(root.canonicalize()?));
        assert_eq!(binding.handle.0["sessionId"], binding.session.as_str());
        histories.push(file.clone());
        official_idle(&engine, &thread, &file, "NATIVE_JOURNAL_FACTS_OK").await?;
        assert_eq!(std::fs::read_to_string(checkout.join("native-journal-facts"))?, "NATIVE_TOOL_FACTS");
        let pid = official_pid(&checkout.join("native-journal-facts-pid"), &binary)?;
        assert_ne!(binding.session.as_str(), rpc.session_id, "Native model and authenticated user session namespaces are separate");
        proof["native_start"] = json!({"pid":pid,"binding":binding.id,"native_session":binding.session,"rpc_session":rpc.session_id,"model":"noli-openai-chat/stable"});
        println!("FORGE_JOURNAL_OFFICIAL_STARTED {}", proof["native_start"]);

        proof["phase"] = json!("journal_unknown_reconcile");
        let mut template = fixture.identity(0)?;
        template.target.account = account.id;
        let capture = engine.profile_capture_forge_caller()?;
        let command_id = noli_ui_api::CommandId(uuid::Uuid::now_v7().to_string());
        let request = CommandRequest { command_id: Some(command_id.clone()), expected: None, command: UiCommand::ForgeMutations { thread_id: thread.to_string(), request: ForgeMutationsRequest::Prepare { target: template.target.clone(), payload: template.payload.clone(), precondition: template.precondition.clone() } } };
        let prepared = rpc.operation(request.clone()).await?;
        assert_eq!(prepared.identity.subject.thread_id(), Some(thread.as_str()));
        assert_eq!(prepared.identity.owner, ForgeMutationOwner::Rpc { session_id: rpc.session_id.clone() });
        assert_eq!(prepared.identity.command_id, command_id.0);
        assert_eq!(rpc.operation(request.clone()).await?, prepared);
        assert_eq!(rpc.status(&command_id).await?, prepared);
        let caller = capture.take(&prepared.identity.operation_id)?;
        engine.profile_check_forge_mutation_denials(&caller, &prepared).await?;
        assert_eq!(fixture.state.lock().effects, 0);
        let approval = core.forge_approval(&prepared.identity.operation_id)?.ok_or("approval missing")?;
        engine.profile_decide_forge_mutation(&caller, &ForgeApprovalAnswer { operation_id: prepared.identity.operation_id.clone(),
            digest: approval.binding.digest, decision: ForgeApprovalDecision::Approve { destructive_confirmation: None } }, &CancellationToken::new()).await?;
        fixture.drop_response.store(true, Ordering::SeqCst);
        let unknown = engine.profile_dispatch_forge_mutation(&caller, &prepared, &CancellationToken::new()).await?;
        assert_eq!(unknown.state, ForgeMutationState::Unknown);
        assert_eq!(fixture.state.lock().effects, 1);
        let reconciled = rpc.command(UiCommand::ForgeMutations { thread_id: thread.to_string(), request: ForgeMutationsRequest::Reconcile { operation_id: prepared.identity.operation_id.clone() } }).await?;
        let UiCommandResult::ForgeMutations(ForgeMutationsResponse::Operation(reconciled)) = reconciled else { return Err("wrong actual reconcile response".into()); };
        assert_eq!(reconciled.state, ForgeMutationState::Acknowledged);
        assert_eq!(reconciled.identity, prepared.identity);
        assert!(reconciled.evidence.is_some());
        assert_eq!(fixture.state.lock().effects, 1);
        assert_eq!(engine.thread_snapshot(thread.as_str())?.live.process, ProcessState::Live);
        proof["journal"] = json!({"command":command_id,"operation":prepared.identity.operation_id,"owner":prepared.identity.owner,"before":"unknown","after":"acknowledged","effects":fixture.state.lock().effects,"evidence":reconciled.evidence});

        proof["phase"] = json!("native_cancel");
        let tree = rpc.command(UiCommand::ThreadsBindings { thread_id: thread.to_string(), binding_id: None }).await?;
        let UiCommandResult::ThreadsBindings(tree) = tree else { return Err("wrong actual binding tree response".into()); };
        let entry = tree.entries.iter().find(|entry| entry.kind == "user_message" && entry.on_path).ok_or("native branch entry missing")?.entry_id.clone();
        rpc.command(UiCommand::TurnsSend { thread_id: thread.to_string(), turn_id: uuid::Uuid::now_v7().to_string(), text: "JOURNAL_CANCEL: run the cancellable native tool".into(), context_source: None, images: vec![], delivery: PromptDelivery::Prompt }).await?;
        tokio::time::timeout(Duration::from_secs(120), async {
            while !checkout.join("native-journal-cancel").is_file() { tokio::time::sleep(Duration::from_millis(50)).await; }
        }).await?;
        assert_eq!(official_pid(&checkout.join("native-journal-cancel-pid"), &binary)?, pid);
        assert!(!checkout.join("native-journal-late").exists());
        assert!(matches!(rpc.call(CommandRequest { command_id: Some(noli_ui_api::CommandId(uuid::Uuid::now_v7().to_string())), expected: None, command: UiCommand::ThreadsBranch { thread_id: thread.to_string(), entry_id: entry.clone() } }).await?, noli_wire::Outcome::Err { error } if error.code == "turn_running"));
        assert_eq!(core.active_binding(&thread)?.ok_or("binding after denied branch")?.id, binding.id);
        let capture = engine.profile_capture_forge_caller()?;
        template.payload = ForgeMutationPayload::Comment { body: "Cancelled on an actual OMP-owned thread".into() };
        let cancelled = rpc.operation(CommandRequest { command_id: Some(noli_ui_api::CommandId(uuid::Uuid::now_v7().to_string())), expected: None, command: UiCommand::ForgeMutations { thread_id: thread.to_string(), request: ForgeMutationsRequest::Prepare { target: template.target.clone(), payload: template.payload, precondition: template.precondition } } }).await?;
        let cancelled_caller = capture.take(&cancelled.identity.operation_id)?;
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(engine.profile_dispatch_forge_mutation(&cancelled_caller, &cancelled, &cancel).await.is_err());
        assert_eq!(core.forge_mutation(&cancelled.identity.operation_id)?, Some(cancelled.clone()));
        assert_eq!(fixture.state.lock().effects, 1);
        rpc.command(UiCommand::TurnsInterrupt { thread_id: thread.to_string() }).await?;
        assert_eq!(engine.thread_snapshot(thread.as_str())?.live.process, ProcessState::Exited);
        assert_eq!(nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None), Err(nix::errno::Errno::ESRCH));
        let stopped = std::fs::read(&file)?;
        tokio::time::sleep(Duration::from_secs(14)).await;
        assert!(!checkout.join("native-journal-late").exists());
        assert_eq!(std::fs::read(&file)?, stopped, "Stopped native owner changed history");
        proof["cancel"] = json!({"pid":pid,"exited":true,"late_marker":false,"history_unchanged":true,"prepared_operation":cancelled.identity.operation_id,"effects":fixture.state.lock().effects});

        proof["phase"] = json!("native_resume");
        rpc.command(UiCommand::TurnsSend { thread_id: thread.to_string(), turn_id: uuid::Uuid::now_v7().to_string(), text: "JOURNAL_RESUME: continue the persisted native session".into(), context_source: None, images: vec![], delivery: PromptDelivery::Prompt }).await?;
        official_idle(&engine, &thread, &file, "NATIVE_JOURNAL_RESUME_OK").await?;
        let resumed = core.active_binding(&thread)?.ok_or("actual resumed binding missing")?;
        assert_eq!(resumed.id, binding.id);
        assert_eq!(resumed.session, binding.session);
        assert_eq!(resumed.handle, binding.handle);
        assert!(std::fs::read(&file)?.starts_with(&stopped));
        let resumed_pid = official_pid(&checkout.join("native-journal-resume-pid"), &binary)?;
        assert_ne!(resumed_pid, pid);
        assert_eq!(std::fs::read_to_string(checkout.join("native-journal-resume"))?, "NATIVE_TOOL_RESUME");
        proof["resume"] = json!({"pid":resumed_pid,"binding":resumed.id,"native_session":resumed.session,"prior_history_preserved":true});

        proof["phase"] = json!("native_branch");
        let branched = rpc.command(UiCommand::ThreadsBranch { thread_id: thread.to_string(), entry_id: entry.clone() }).await?;
        let UiCommandResult::ThreadsBranch(branched) = branched else { return Err("wrong actual branch response".into()); };
        let replacement = core.active_binding(&thread)?.ok_or("actual replacement binding missing")?;
        assert_eq!(branched.binding_id, replacement.id.as_str());
        assert_ne!(replacement.id, binding.id);
        assert_ne!(replacement.session, binding.session);
        let replacement_file = std::path::PathBuf::from(replacement.handle.0["sessionFile"].as_str().ok_or("replacement session file")?);
        assert_ne!(replacement_file, file);
        assert!(replacement_file.canonicalize()?.starts_with(root.canonicalize()?));
        histories.push(replacement_file.clone());
        let old_history_command = UiCommand::ThreadsBindingHistory { thread_id: thread.to_string(), binding_id: binding.id.to_string(), before: None, limit: None };
        let old_history = rpc.command(old_history_command.clone()).await?;
        let old_native = std::fs::read(&file)?;
        let tree = rpc.command(UiCommand::ThreadsBindings { thread_id: thread.to_string(), binding_id: Some(binding.id.to_string()) }).await?;
        let UiCommandResult::ThreadsBindings(tree) = tree else { return Err("wrong superseded binding tree response".into()); };
        assert!(tree.bindings.iter().any(|entry| entry.binding_id == binding.id.as_str() && entry.state == BindingStatus::Superseded));
        assert!(matches!(rpc.call(CommandRequest { command_id: Some(noli_ui_api::CommandId(uuid::Uuid::now_v7().to_string())), expected: None, command: UiCommand::ThreadsBranch { thread_id: thread.to_string(), entry_id: entry } }).await?, noli_wire::Outcome::Err { error } if error.code == "branch.entry"));
        rpc.command(UiCommand::TurnsSend { thread_id: thread.to_string(), turn_id: uuid::Uuid::now_v7().to_string(), text: "JOURNAL_BRANCH: run only on the new native owner".into(), context_source: None, images: vec![], delivery: PromptDelivery::Prompt }).await?;
        official_idle(&engine, &thread, &replacement_file, "NATIVE_JOURNAL_BRANCH_OK").await?;
        let replacement_pid = official_pid(&checkout.join("native-journal-branch-pid"), &binary)?;
        assert_eq!(std::fs::read_to_string(checkout.join("native-journal-branch"))?, "NATIVE_TOOL_BRANCH");
        assert_eq!(std::fs::read(&file)?, old_native, "Replacement appended to the superseded native session");
        assert_eq!(rpc.command(old_history_command).await?, old_history);
        assert_eq!(rpc.operation(request).await?, prepared);
        assert_eq!(rpc.status(&command_id).await?, prepared);
        let listed = rpc.command(UiCommand::ForgeMutations { thread_id: thread.to_string(), request: ForgeMutationsRequest::List { target: None, cursor: None } }).await?;
        let UiCommandResult::ForgeMutations(ForgeMutationsResponse::List(listed)) = listed else { return Err("wrong actual journal history response".into()); };
        assert_eq!(listed.operations.len(), 2);
        assert!(listed.operations.contains(&reconciled));
        assert!(listed.operations.contains(&cancelled));
        assert_eq!(fixture.state.lock().effects, 1);
        proof["branch"] = json!({"pid":replacement_pid,"binding":replacement.id,"native_session":replacement.session,"old_binding":binding.id,"old_native_session":binding.session,"old_history_read_only":true,"receipt_replay_preserved":true});
        rpc.command(UiCommand::TurnsInterrupt { thread_id: thread.to_string() }).await?;
        assert_eq!(nix::sys::signal::kill(nix::unistd::Pid::from_raw(replacement_pid), None), Err(nix::errno::Errno::ESRCH));
        assert_eq!(std::fs::read(root.join("managed-omp/active.json"))?, selected);
        assert_eq!(std::fs::read_dir(root.join("managed-omp/releases"))?.count(), 1);
        assert!(provider.requests.lock().len() >= 7, "Actual native tool and lifecycle model requests missing");
        proof["phase"] = json!("complete");
        rpc.socket.close(None).await?;
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    }).catch_unwind().await;
    // Teardown must not be skipped by an evidence-file error or a failed assertion.
    let gateway_removed = match gateway_account {
        Some(account_id) => engine.execute(UiCommand::Gateway { request: gateway::GatewayRequest::AccountsRemove { account_id, everywhere: false } }).await.is_ok(),
        None => true,
    };
    let forge_removed = match forge_account { Some(account) => engine.forge_accounts().logout(&account).await.is_ok(), None => true };
    let effects = fixture.state.lock().effects;
    running.shutdown();
    let stopped = running.wait().await;
    http.abort();
    let http_stopped = match http.await { Err(error) => error.is_cancelled(), Ok(result) => result.is_ok() };
    let preserved = (|| -> Result<()> {
        for (index, file) in histories.iter().enumerate() {
            let bytes = std::fs::read(file)?;
            for secret in [native::TOKEN, "journal-credential-free-model-fixture"] {
                if bytes.windows(secret.len()).any(|window| window == secret.as_bytes()) { return Err("Credential persisted in actual native history".into()); }
            }
            std::fs::write(evidence.join(format!("native-session-{index}.jsonl")), bytes)?;
        }
        std::fs::write(evidence.join("model-requests.json"), serde_json::to_vec_pretty(&*provider.requests.lock())?)?;
        Ok(())
    })();
    drop(engine);
    drop(core);
    drop(fixture);
    let root_path = root.to_owned();
    let removed = directory.close();
    proof["model_requests"] = json!(provider.requests.lock().len());
    proof["effects"] = json!(effects);
    proof["cleanup"] = json!({"gateway_account_removed":gateway_removed,"forge_account_removed":forge_removed,"runtime_stopped":stopped.is_ok(),"provider_stopped":http_stopped,"private_root_removed":removed.is_ok() && !root_path.exists()});
    proof["failure"] = match &outcome {
        Ok(Ok(())) => Value::Null,
        Ok(Err(error)) => json!(error.to_string()),
        Err(panic) => json!(panic.downcast_ref::<String>().map(String::as_str).or_else(|| panic.downcast_ref::<&str>().copied()).unwrap_or("native producer assertion panicked")),
    };
    std::fs::write(evidence.join("proof.json"), serde_json::to_vec_pretty(&proof)?)?;
    println!("FORGE_JOURNAL_OFFICIAL_EVIDENCE {}", evidence.display());
    stopped?;
    removed?;
    preserved?;
    assert!(gateway_removed && forge_removed && http_stopped, "Disposable account/provider removal failed");
    match outcome { Ok(result) => result?, Err(panic) => std::panic::resume_unwind(panic) }
    println!("FORGE_JOURNAL_OFFICIAL_OK {proof}");
    Ok(())
}

#[cfg(feature="snapshot-profile")]
struct JournalRpc {
    socket:tokio_tungstenite::WebSocketStream<tokio::net::UnixStream>,
    next:u64,
    session_id:String,
}

#[cfg(feature="snapshot-profile")]
impl JournalRpc {
    async fn connect(path:&Path)->Result<Self> {
        let (socket,_)=tokio_tungstenite::client_async("ws://noli/ws",tokio::net::UnixStream::connect(path).await?).await?;
        let mut rpc=Self {socket,next:0,session_id:String::new()};
        rpc.send(&noli_wire::ClientMessage::Hello {wire_version:noli_wire::WIRE_VERSION,client:noli_wire::ClientInfo { name: "journal-receipt-qualification".into(), version: env!("CARGO_PKG_VERSION").into(), device: uuid::Uuid::now_v7().to_string(), kind: None },credential:None,features:vec![]}).await?;
        let noli_wire::ServerMessage::Welcome {session,..}=rpc.receive().await? else{return Err("Actual server did not authenticate the journal RPC client".into());};
        assert!(session.scopes.contains(&Scope::Admin));assert!(session.scopes.contains(&Scope::Operate));
        rpc.session_id=session.session_id;Ok(rpc)
    }
    async fn send(&mut self,message:&noli_wire::ClientMessage)->Result<()> {
        self.socket.send(tokio_tungstenite::tungstenite::Message::text(noli_wire::encode(message)?)).await?;Ok(())
    }
    async fn receive(&mut self)->Result<noli_wire::ServerMessage> {
        loop {
            let frame=tokio::time::timeout(std::time::Duration::from_secs(30),self.socket.next()).await?.ok_or("Journal RPC socket closed")??;
            if let tokio_tungstenite::tungstenite::Message::Text(text)=frame {
                let message=noli_wire::decode::<noli_wire::ServerMessage>(&text)?;
                if let noli_wire::ServerMessage::Ping {nonce}=message {self.send(&noli_wire::ClientMessage::Pong {nonce}).await?;continue;}
                return Ok(message);
            }
        }
    }
    async fn call(&mut self,request:CommandRequest)->Result<noli_wire::Outcome> {
        self.next+=1;let id=noli_wire::RequestId(self.next);
        self.send(&noli_wire::ClientMessage::Request {id,trace_id:None,timeout_ms:None,request}).await?;
        loop {if let noli_wire::ServerMessage::Result {id:received,outcome}=self.receive().await? && received==id {return Ok(outcome);}}
    }
    async fn command(&mut self, command: UiCommand) -> Result<UiCommandResult> {
        let command_id = (command.meta().effect == Effect::Mutate).then(|| noli_ui_api::CommandId(uuid::Uuid::now_v7().to_string()));
        match self.call(CommandRequest { command_id, expected: None, command }).await? {
            noli_wire::Outcome::Ok { result } => Ok(result),
            other => Err(format!("Unexpected actual RPC outcome: {other:?}").into()),
        }
    }
    async fn operation(&mut self,request:CommandRequest)->Result<ForgeMutationRecord> {
        match self.call(request).await? {
            noli_wire::Outcome::Ok {result:UiCommandResult::ForgeMutations(ForgeMutationsResponse::Operation(record))}=>Ok(record),
            other=>Err(format!("Unexpected prepare outcome: {other:?}").into()),
        }
    }
    async fn status(&mut self,command_id:&noli_ui_api::CommandId)->Result<ForgeMutationRecord> {
        let result=self.call(CommandRequest {command_id:None,expected:None,command:UiCommand::CommandsStatus {command_id:command_id.clone()}}).await?;
        if let noli_wire::Outcome::Ok {result:UiCommandResult::CommandsStatus(status)}=result
            && let CommandStatus::Succeeded {result:UiCommandResult::ForgeMutations(ForgeMutationsResponse::Operation(record))}=*status {return Ok(record);}
        Err("Command status did not preserve the successful prepare operation".into())
    }
}

#[cfg(feature="snapshot-profile")]
async fn ui_fixture(owned:bool)->Result<()> {
    let fixture=native::Fixture::start(ForgeKind::Gitlab).await?;fixture.reset();
    let temporary=if owned {None} else {Some(tempfile::Builder::new().prefix("noli-journal-ui-").tempdir_in("/tmp")?)};
    let owned_root=if owned {Some(journal_pool_root()?)} else {None};
    let owned_data=owned_root.as_ref().map(|root|root.join("data"));
    let directory=owned_data.as_deref().or_else(||temporary.as_ref().map(|directory|directory.path())).ok_or("fixture directory")?;
    let (owner_gone,mut owner_closed)=tokio::sync::oneshot::channel();
    if owned {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut input=std::io::stdin().lock();let mut buffer=[0_u8;64];
            let outcome=loop {match input.read(&mut buffer) {Ok(0)=>break Ok(()),Err(error)=>break Err(error),Ok(_)=>{}}};
            let _=owner_gone.send(outcome);
        });
    }
    let mut owner_eof=false;
    let mut owner_error=None;
    let database=directory.join("noli.db");let core=Arc::new(Core::open(&database)?);
    core.put_forge_ca_policy(fixture.origin.ca_policy.as_ref().ok_or("fixture trust")?,fixture.pem.as_bytes())?;core.put_forge_origin(&fixture.origin)?;
    let (thread,repository)=thread(&core,directory,&fixture)?;
    let other=ThreadId::generate();let summary=core.thread(&thread)?;
    core.apply(Some(&other),&CommandId::generate(),vec![DecidedEvent::ThreadCreated {project_id:summary.project_id.map(ProjectId::new),title:"Other journal thread".into(),workspace:summary.workspace,settings:summary.settings}],vec![])?;
    let paths=noli_server::paths::ServerPaths::new(owned_root.as_ref().map_or_else(||directory.to_path_buf(),|root|root.join("server")),directory.into());
    let initial=runtime(&paths,core.clone())?;let service=initial.forge_accounts();
    let account=service.connect_token(&fixture.origin.id,Zeroizing::new(native::TOKEN.into()),ForgeCredentialScope::ThisMachine,&CancellationToken::new()).await?;
    service.bind_repository(&repository,&account.id)?;drop(service);drop(initial);
    let resource_body="Actual native review body for journal inspection.";
    {let mut state=fixture.state.lock();state.title=Some("Journal inspection review".into());state.body=Some(resource_body.into());}
    seed_runtime(directory).await?;
    let running=start_server(&paths).await?;let connection=connect(&paths);let engine=running.profile_runtime().clone();
    let mut operations=std::collections::BTreeMap::new();
    for index in 0..35 {
        let mut template=fixture.identity(0)?;template.target.account=account.id.clone();
        template.payload=ForgeMutationPayload::Comment {body:if index==34 {format!("Journal fixture: large exact payload\n{}","x".repeat(128*1024))} else {format!("Journal fixture: awaiting approval {index}")}};
        let prepared=prepare_rpc(&connection,&thread,&template).await?;
        if index==34 {operations.insert("large_prepared",prepared.identity.operation_id);}
    }
    for case in ["acknowledged","recoverable_unknown","edited_unknown","conflict","failed"] {
        let mut template=fixture.identity(match case {"conflict"=>1,"failed"=>2,_=>0})?;
        template.target.account=account.id.clone();
        match &mut template.payload {
            ForgeMutationPayload::Comment {body}=>*body=format!("Journal fixture: {case}"),
            ForgeMutationPayload::CreateReview {head_repository,..}=>*head_repository=StableRepositoryId::Gitlab {project_id:"72".into()},
            _=>{},
        }
        if case=="conflict" {template.precondition=ForgeMutationPrecondition::Labels {values:vec!["changed-on-provider".into()]};}
        let capture=engine.profile_capture_forge_caller()?;let prepared=prepare_rpc(&connection,&thread,&template).await?;
        let caller=capture.take(&prepared.identity.operation_id)?;
        if matches!(case,"recoverable_unknown"|"edited_unknown") {fixture.drop_response.store(true,Ordering::SeqCst);}
        let mut record=engine.profile_dispatch_forge_mutation(&caller,&prepared,&CancellationToken::new()).await?;
        if case=="edited_unknown" {
            {let mut state=fixture.state.lock();let comment=state.comments.last_mut().ok_or("native comment")?;comment["body"]=serde_json::json!(format!("{}\nEdited on provider",comment["body"].as_str().ok_or("native comment body")?));}
            let response=connection.call(UiCommand::ForgeMutations {thread_id:thread.to_string(),request:ForgeMutationsRequest::Reconcile {operation_id:record.identity.operation_id.clone()}},None).await.map_err(|error|format!("edited native reconciliation: {error:?}"))?;
            let UiCommandResult::ForgeMutations(ForgeMutationsResponse::Operation(observed))=response else{return Err("wrong reconciliation response".into());};record=observed;
        }
        assert_eq!(record.state,match case {"acknowledged"=>ForgeMutationState::Acknowledged,"conflict"=>ForgeMutationState::Conflict,"failed"=>ForgeMutationState::Failed,_=>ForgeMutationState::Unknown});
        assert_eq!(record.evidence.is_some(),case=="acknowledged");operations.insert(case,record.identity.operation_id);
    }
    assert_eq!(fixture.state.lock().effects,3,"Only three real comment writes seed the mounted journal");
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await?;let port=listener.local_addr()?.port();
    let mut secret=Zeroizing::new([0u8;32]);getrandom::fill(secret.as_mut()).map_err(|error|format!("Fixture capability entropy unavailable: {error}"))?;
    let mut encoded=Zeroizing::new([0u8;64]);let digits=b"0123456789abcdef";
    for (index,byte) in secret.iter().enumerate() {encoded[index*2]=digits[(byte>>4) as usize];encoded[index*2+1]=digits[(byte&15) as usize];}
    let capability=Zeroizing::new(String::from_utf8(encoded.to_vec())?);
    let prefix=Arc::new(Zeroizing::new(format!("NOLI-JOURNAL-CAP {}\n",capability.as_str()).into_bytes()));
    let stop=CancellationToken::new();let _stop_on_drop=stop.clone().drop_guard();
    let unix_opens=Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let bridge=start_fixture_bridge(listener,paths.socket(),prefix.clone(),stop.clone(),unix_opens.clone());
    qualify_fixture_bridge(port,&prefix,&unix_opens).await?;
    if owned {eprintln!("FORGE_JOURNAL_BRIDGE_AUTH_OK denied_cases=6 denied_unix_opens=0 actual_authenticated_admin_welcome=true positive_unix_opens={}",unix_opens.load(Ordering::SeqCst));}
    let metadata=serde_json::json!({"root":directory,"socket":paths.socket(),"pid":std::process::id(),"pool_owned":owned,"port":port,"bridge_capability":capability.as_str(),"thread":thread,"other_thread":other,"account":account.id,"operations":operations,"prepared_count":35,"provider_effects":3,"resource_body":resource_body,"limits":["stateful native TLS provider is disposable","copied SDK/bridge selection is fixture input, not lifecycle qualification","172 live-session grant consumer is not qualified"]});
    let fixture_path=directory.join("fixture.json");std::fs::write(&fixture_path,serde_json::to_vec_pretty(&metadata)?)?;
    println!("FORGE_JOURNAL_UI_READY {}",fixture_path.display());
    if owned {eprintln!("FORGE_JOURNAL_UI_READY {} pid={}",fixture_path.display(),std::process::id());}
    let mut read_gate:Option<Arc<native::ReadGate>>=None;let mut entered=false;
    let mut ticks=tokio::time::interval(std::time::Duration::from_millis(100));
    loop {
        let observed_gate=if entered {None} else {read_gate.clone()};
        tokio::select! {
            _=tokio::signal::ctrl_c()=>break,
            outcome=&mut owner_closed,if owned=>{
                match outcome {
                    Ok(Ok(()))=>owner_eof=true,
                    Ok(Err(error))=>owner_error=Some(error),
                    Err(error)=>owner_error=Some(std::io::Error::other(format!("Owned stdin reader ended without a result: {error}"))),
                }
                break;
            },
            _=async {if let Some(gate)=observed_gate {gate.entered.notified().await;} else {std::future::pending::<()>().await;}}=>{
                entered=true;std::fs::write(directory.join("read-held"),b"held")?;
            },
            _=ticks.tick()=>{
                if take_control(directory,"stop")? {break;}
                for (control,suffix) in [("hold-read","/notes"),("hold-resource","/merge_requests/17")] {
                    if take_control(directory,control)? {
                        if read_gate.is_some() {return Err("A native read gate is already armed".into());}
                        read_gate=Some(fixture.pause_next_read(suffix));entered=false;
                        std::fs::write(directory.join("read-armed"),control)?;
                    }
                }
                if take_control(directory,"release-read")? {
                    if let Some(gate)=read_gate.take() {gate.release.notify_one();}entered=false;
                    for name in ["read-armed","read-held"] {let _=std::fs::remove_file(directory.join(name));}
                }
                if take_control(directory,"logout")? {
                    let result=engine.forge_accounts().logout(&account.id).await?;
                    std::fs::write(directory.join("logged-out.json"),serde_json::to_vec(&result)?)?;
                }
                let state=fixture.state.lock();let stats=serde_json::json!({"effects":state.effects,"reads":state.reads});drop(state);
                std::fs::write(directory.join("stats-next.json"),serde_json::to_vec(&stats)?)?;
                std::fs::rename(directory.join("stats-next.json"),directory.join("stats.json"))?;
            },
        }
    }
    if let Some(gate)=read_gate {gate.release.notify_one();}stop.cancel();
    connection.shutdown().await;running.shutdown();running.wait().await?;
    bridge.await??;
    assert_eq!(fixture.state.lock().effects,3,"UI reconciliation and inspection must never send another native write");
    drop(engine);drop(core);drop(fixture);
    assert!(!paths.socket().exists(),"Runtime socket must be removed");
    assert!(!paths.pidfile().exists(),"Runtime PID must be removed");
    assert_eq!(noli_server::instance::running(&paths)?,None,"Runtime lock must be released");
    if let Some(root)=owned_root {
        std::fs::remove_dir_all(directory)?;
        std::fs::remove_file(paths.secrets())?;
        if let Some(error)=owner_error {return Err(error.into());}
        assert!(owner_eof,"Pool must stop its actual Runtime by closing owned stdin");
        std::fs::write(root.join("runtime-stopped.json"),serde_json::to_vec(&serde_json::json!({"pid":std::process::id(),"owner_stdin_eof":owner_eof,"provider_effects":3,"socket_removed":true,"pid_removed":true,"lock_released":true,"private_secrets_removed":!paths.secrets().exists(),"disposable_state_removed":!directory.exists()}))?)?;
        eprintln!("FORGE_JOURNAL_UI_STOPPED provider_effects=3 owner_stdin_eof=true disposable_state_removed=true");
    } else if let Some(temporary)=temporary {temporary.close()?;}
    println!("FORGE_JOURNAL_UI_STOPPED provider_effects=3 disposable_state_removed=true");
    Ok(())
}

#[cfg(feature="snapshot-profile")]
fn start_fixture_bridge(listener:tokio::net::TcpListener,socket:std::path::PathBuf,prefix:Arc<Zeroizing<Vec<u8>>>,stop:CancellationToken,unix_opens:Arc<std::sync::atomic::AtomicUsize>)->tokio::task::JoinHandle<std::io::Result<()>> {
    tokio::spawn(async move {
        let mut connections=tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                _=stop.cancelled()=>break,
                Some(result)=connections.join_next()=>result.map_err(std::io::Error::other)??,
                accepted=listener.accept(), if connections.len()<16=>{
                    let (tcp,_)=accepted?;
                    connections.spawn(fixture_bridge_connection(tcp,socket.clone(),prefix.clone(),stop.clone(),unix_opens.clone()));
                },
            }
        }
        while let Some(result)=connections.join_next().await {result.map_err(std::io::Error::other)??;}
        Ok(())
    })
}

#[cfg(feature="snapshot-profile")]
async fn fixture_bridge_connection(mut tcp:tokio::net::TcpStream,socket:std::path::PathBuf,prefix:Arc<Zeroizing<Vec<u8>>>,stop:CancellationToken,unix_opens:Arc<std::sync::atomic::AtomicUsize>)->std::io::Result<()> {
    use tokio::io::AsyncReadExt;
    use subtle::ConstantTimeEq;
    // The fixed prefix is consumed before any Unix connection or forwarded byte.
    let mut supplied=Zeroizing::new([0u8;82]);
    let authenticated=tokio::select! {
        _=stop.cancelled()=>false,
        result=tokio::time::timeout(std::time::Duration::from_secs(2),tcp.read_exact(supplied.as_mut()))=>
            matches!(result,Ok(Ok(_))) && bool::from(supplied[..].ct_eq(prefix.as_slice())),
    };
    if !authenticated {return Ok(());}
    unix_opens.fetch_add(1,Ordering::SeqCst);
    let mut unix=tokio::select! {_=stop.cancelled()=>return Ok(()),result=tokio::net::UnixStream::connect(socket)=>result?};
    tokio::select! {_=stop.cancelled()=>Ok(()),result=tokio::io::copy_bidirectional(&mut tcp,&mut unix)=>match result {
        Ok(_)=>Ok(()),
        // macOS may report NotConnected when copying finishes after a peer closed its socket.
        Err(error) if matches!(error.kind(),std::io::ErrorKind::ConnectionReset|std::io::ErrorKind::BrokenPipe|std::io::ErrorKind::UnexpectedEof|std::io::ErrorKind::NotConnected)=>Ok(()),
        Err(error)=>Err(error),
    }}
}

#[cfg(feature="snapshot-profile")]
async fn qualify_fixture_bridge(port:u16,prefix:&[u8],unix_opens:&std::sync::atomic::AtomicUsize)->Result<()> {
    use tokio::io::{AsyncReadExt,AsyncWriteExt};
    let mut wrong=Zeroizing::new([0u8;82]);wrong.copy_from_slice(prefix);wrong[17]^=1;
    let mut extra=Zeroizing::new([0u8;83]);extra[..81].copy_from_slice(&prefix[..81]);extra[81]=b'0';extra[82]=b'\n';
    for (name,input,finish) in [("missing",&b""[..],true),("short",&prefix[..81],true),("wrong",&wrong[..],false),("extra",&extra[..],false),("oversized",&[b'x';128][..],false),("timeout",&b"N"[..],false)] {
        let mut tcp=tokio::net::TcpStream::connect(("127.0.0.1",port)).await?;
        let _=tcp.write_all(input).await;
        if finish {tcp.shutdown().await?;}
        let mut byte=[0u8;1];
        let result=tokio::time::timeout(std::time::Duration::from_secs(3),tcp.read(&mut byte)).await?;
        assert!(matches!(&result,Ok(0)) || matches!(&result,Err(error) if error.kind()==std::io::ErrorKind::ConnectionReset),"Rejected {name} capability must close without a server response");
        assert_eq!(unix_opens.load(Ordering::SeqCst),0,"Rejected {name} capability must not open the privileged Unix socket");
    }
    let mut tcp=tokio::net::TcpStream::connect(("127.0.0.1",port)).await?;tcp.write_all(prefix).await?;
    let (mut socket,_)=tokio_tungstenite::client_async("ws://noli/ws",tcp).await?;
    socket.send(tokio_tungstenite::tungstenite::Message::text(noli_wire::encode(&noli_wire::ClientMessage::Hello {wire_version:noli_wire::WIRE_VERSION,client:noli_wire::ClientInfo { name: "journal-bridge-auth-probe".into(), version: env!("CARGO_PKG_VERSION").into(), device: uuid::Uuid::now_v7().to_string(), kind: None },credential:None,features:vec![]})?)).await?;
    let frame=tokio::time::timeout(std::time::Duration::from_secs(5),socket.next()).await?.ok_or("Authenticated fixture socket closed")??;
    let noli_wire::ServerMessage::Welcome {session,..}=noli_wire::decode(frame.to_text()?)? else{return Err("Authenticated fixture bridge did not reach the actual server".into());};
    assert!(session.scopes.contains(&Scope::Admin));assert_eq!(unix_opens.load(Ordering::SeqCst),1);
    socket.close(None).await?;
    println!("FORGE_JOURNAL_BRIDGE_AUTH_OK missing_short_wrong_extra_oversized_timeout_denied_before_unix=true actual_authenticated_welcome=true");
    Ok(())
}

#[cfg(feature="snapshot-profile")]
fn take_control(root:&Path,name:&str)->Result<bool> {
    match std::fs::remove_file(root.join(name)) {Ok(())=>Ok(true),Err(error) if error.kind()==std::io::ErrorKind::NotFound=>Ok(false),Err(error)=>Err(error.into())}
}

#[cfg(feature="snapshot-profile")]
fn journal_pool_root()->Result<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let root=std::fs::canonicalize(std::env::var_os("NOLI_JOURNAL_POOL_ROOT").ok_or("missing private Pool root")?)?;
    let tmp=std::fs::canonicalize("/tmp")?;
    let metadata=std::fs::metadata(&root)?;
    if root.parent()!=Some(tmp.as_path()) || !root.file_name().and_then(|name|name.to_str()).is_some_and(|name|name.starts_with("noli-journal-pool-")) || metadata.mode()&0o777!=0o700 {
        return Err("Pool fixture requires a fresh owner-only /tmp/noli-journal-pool-* root".into());
    }
    for (variable,suffix) in [("HOME","home"),("NOLI_SERVER_DIR","server"),("NOLI_DATA_DIR","data")] {
        let path=std::fs::canonicalize(std::env::var_os(variable).ok_or_else(||format!("missing {variable}"))?)?;
        if path!=root.join(suffix) || std::fs::metadata(&path)?.uid()!=metadata.uid() {return Err(format!("{variable} must name its private owned fixture directory").into());}
    }
    if root.join("data/noli.db").exists() || std::fs::read(root.join("journal-owner"))?!=b"native-journal-ui-v1\n" {return Err("Refusing existing Runtime state or unmarked Pool root".into());}
    Ok(root)
}

#[cfg(feature="snapshot-profile")]
#[tokio::main]
async fn main()->Result<()> {
    let owned=std::env::args().skip(1).collect::<Vec<_>>().starts_with(&["serve".into(),"--owner-stdin".into()]);
    if owned && !std::env::args().any(|arg|arg=="--isolated") {
        use std::os::unix::process::CommandExt;
        let root=journal_pool_root()?;
        let mut command=std::process::Command::new(std::env::current_exe()?);
        command.args(["serve","--owner-stdin","--isolated"]).env_clear()
            .env("HOME",root.join("home")).env("TMPDIR",root.join("home")).env("PATH","/usr/bin:/bin:/usr/sbin:/sbin")
            .env("NOLI_JOURNAL_POOL_ROOT",&root).env("NOLI_SERVER_DIR",root.join("server")).env("NOLI_DATA_DIR",root.join("data"))
            .env("NOLI_SECRET_STORE","file").env("HTTPS_PROXY","http://127.0.0.1:9").env("HTTP_PROXY","http://127.0.0.1:9").env("NO_PROXY","127.0.0.1,localhost");
        for name in ["NOLI_TEST_BUN","NOLI_TEST_OMP_ARTIFACT","NOLI_TEST_FORGE_BRIDGE_ARTIFACT"] {command.env(name,std::env::var_os(name).ok_or_else(||format!("Set {name} to its immutable qualification input"))?);}
        // exec retains the exact child PID and stdin writer owned by LocalSocket.
        return Err(command.exec().into());
    }
    if !std::env::args().any(|arg| arg == "--isolated") {
        let home = tempfile::Builder::new().prefix("noli-journal-home-").tempdir_in("/tmp")?;
        let mut command = tokio::process::Command::new(std::env::current_exe()?);
        command.args(std::env::args().skip(1)).arg("--isolated").env_clear().env("HOME", home.path()).env("TMPDIR", home.path())
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("HTTPS_PROXY", "http://127.0.0.1:9").env("HTTP_PROXY", "http://127.0.0.1:9").env("NO_PROXY", "127.0.0.1,localhost");
        for name in ["NOLI_TEST_BUN", "NOLI_TEST_OMP_ARTIFACT", "NOLI_TEST_FORGE_BRIDGE_ARTIFACT"] {
            command.env(name, std::env::var_os(name).ok_or_else(|| format!("Set {name} to its immutable qualification input"))?);
        }
        let status = command.kill_on_drop(true).status().await?;
        if !status.success() { return Err(format!("Isolated journal qualification failed: {status}").into()); }
        return Ok(());
    }
    if owned || std::env::args().any(|arg|arg=="--ui-fixture") {return ui_fixture(owned).await;}
    if std::env::args().any(|arg| arg == "--official-session") { return official_session().await; }
    native::qualify_native().await?;
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {let fixture=native::Fixture::start(provider).await?;for index in 0..6{for fault in 0..4{scenario(&fixture,index,fault).await?;}}coordinator_races(&fixture).await?;}
    println!("FORGE_MUTATIONS_RUNTIME_OK 48 authenticated Runtime coordinator/restart cases; native effects; zero duplicates; denial/cancellation/concurrent consumption; no public approval bypass; 172 live grant consumer not qualified");
    Ok(())
}

#[cfg(not(feature="snapshot-profile"))]
fn main() { eprintln!("This isolated coordinator qualification requires --features snapshot-profile."); std::process::exit(2); }
