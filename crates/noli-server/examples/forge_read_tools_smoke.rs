//! Scheduled real-provider qualification: official SDK -> registered producer -> Runtime -> native readers.
//! All local state is disposable. Configuration contains dedicated read-only forge credentials, not CLI identity.
//! Build with --features snapshot-profile. Missing live data or immutable artifacts is an error, never a fixture fallback.
#[cfg(not(feature = "snapshot-profile"))]
fn main() { panic!("forge_read_tools_smoke requires --features snapshot-profile"); }
#[cfg(feature = "snapshot-profile")]
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> { native::run().await }

#[cfg(feature = "snapshot-profile")]
#[path = "task_snapshots_smoke.rs"]
mod snapshot_fixture;

#[cfg(feature = "snapshot-profile")]
#[path = "support/forge_native_control.rs"]
mod native_control;

#[cfg(feature = "snapshot-profile")]
mod native {
    use std::{path::{Path, PathBuf}, sync::Arc, time::Duration, os::unix::fs::PermissionsExt};
    use noli_core::{Core, CommandId, DecidedEvent, ProjectId, ThreadId, ForgeRemoteBinding, ForgeRemoteDirection};
    use noli_ui_api::*;
    use serde::Deserialize;
    use serde_json::{Value, json};
    use tokio_util::sync::CancellationToken;
    type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
    use super::native_control::{call,denied,document,observe,page,seed_native};

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Inputs {
        bun: PathBuf, sdk_artifact: PathBuf, producer_artifact: PathBuf,
        token_file: PathBuf, ca_pem: Option<PathBuf>, origin: ForgeOrigin,
        repository: ForgeRepository, remote: String,
        #[serde(default)] issue: Option<ForgeResourceHandle>,
        #[serde(default)] review_number: Option<String>,
        #[serde(default)] selection: Option<ForgeCiDataSelection>,
        report_artifact: Option<String>,
        #[serde(default)] allow_ci_content: bool,
        allow_native_file_handover: bool,
    }
    fn git(path: &Path, args: &[&str]) -> Result<()> {
        // Resolved on this process's PATH; the cleared environment below has only /usr/bin:/bin.
        let git = std::env::var_os("PATH").and_then(|dirs| std::env::split_paths(&dirs).map(|dir| dir.join("git")).find(|git| git.is_file()))
            .ok_or("Git is not on PATH")?;
        let output = std::process::Command::new(git).env_clear().env("PATH","/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM","1").env("GIT_CONFIG_GLOBAL","/dev/null").current_dir(path).args(args).output()?;
        if !output.status.success() { return Err("Disposable Git setup failed".into()); } Ok(())
    }
    async fn asset_command(connection: &noli_client::ServerConnection, thread: &ThreadId,
        request: ForgeReleaseAssetRequest) -> Result<ForgeReleaseAssetResponse> {
        let response=connection.call(UiCommand::ForgeReleaseAssets {owner:ForgeReadOwner::Thread {thread_id:thread.to_string()},request},None).await
            .map_err(|_| "Authenticated release selection command failed")?;
        let UiCommandResult::ForgeReleaseAssets(response)=response else { return Err("Release selection returned another command result".into()); };
        Ok(response)
    }
    async fn handed_over_files(connection: &noli_client::ServerConnection, control: &Path, thread: &ThreadId,
        index: &mut usize) -> Result<usize> {
        let (empty,_)=document(control,index,ForgeReadToolIntent::ReleaseFiles {},1024).await?;
        if !serde_json::from_value::<ForgeReleaseSelectedFiles>(empty)?.assets.is_empty() { return Err("Disposable session unexpectedly inherited selected files".into()); }
        let bytes=b"private-selected-file-bytes: never return file contents through metadata tools";
        let mut expected=Vec::new();
        for number in 0..4 {
            let name=format!("qualification-selected-{number}-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx.txt");
            let ForgeReleaseAssetResponse::Staging {selection_id,..}=asset_command(connection,thread,ForgeReleaseAssetRequest::Begin {name,size:bytes.len() as u64,content_type:"text/plain".into()}).await? else { return Err("Native file staging did not begin".into()); };
            asset_command(connection,thread,ForgeReleaseAssetRequest::Append {selection_id:selection_id.clone(),offset:0,bytes:bytes.to_vec()}).await?;
            let ForgeReleaseAssetResponse::Selected {asset:rpc_asset}=asset_command(connection,thread,ForgeReleaseAssetRequest::Seal {selection_id}).await? else { return Err("Native file staging was not sealed".into()); };
            let ForgeReleaseAssetResponse::HandedOver {asset,thread_id}=asset_command(connection,thread,ForgeReleaseAssetRequest::Handover {selection_id:rpc_asset.selection_id.clone()}).await? else { return Err("Explicit human handover was not retained".into()); };
            if thread_id!=thread.as_str() || asset.selection_id==rpc_asset.selection_id || asset.name!=rpc_asset.name || asset.sha256!=rpc_asset.sha256 || asset.size!=rpc_asset.size {
                return Err("Handover did not replace RPC ownership while preserving sealed metadata".into());
            }
            let repeated=connection.call(UiCommand::ForgeReleaseAssets {owner:ForgeReadOwner::Thread {thread_id:thread.to_string()},request:ForgeReleaseAssetRequest::Handover {selection_id:rpc_asset.selection_id}},None).await;
            if repeated.is_ok() { return Err("The old RPC selection ticket remained usable after native handover".into()); }
            expected.push(asset);
        }
        expected.sort_unstable_by(|left,right|left.selection_id.cmp(&right.selection_id));
        let (files,pages)=document(control,index,ForgeReadToolIntent::ReleaseFiles {},1024).await?;
        if files.to_string().contains("private-selected-file-bytes") { return Err("Selected-file contents escaped the metadata-only tool".into()); }
        let files:ForgeReleaseSelectedFiles=serde_json::from_value(files)?;
        if files.assets!=expected || pages<2 { return Err("Genuine native metadata did not preserve the bounded handed-over selections".into()); }
        let first=page(&call(control,index,"read",serde_json::to_value(ForgeReadToolRequest::Read {read:ForgeReadToolIntent::ReleaseFiles {},byte_budget:1024})?).await?,1024)?;
        let cursor=first.next_cursor.ok_or("Selected-file metadata must exercise a retained page")?;
        let revoked=expected[0].selection_id.clone();
        asset_command(connection,thread,ForgeReleaseAssetRequest::RevokeHandover {selection_id:revoked.clone()}).await?;
        denied(&call(control,index,"read",json!({"action":"continue","cursor":cursor,"byte_budget":1024})).await?)?;
        let (fresh,_)=document(control,index,ForgeReadToolIntent::ReleaseFiles {},1024).await?;
        let fresh:ForgeReleaseSelectedFiles=serde_json::from_value(fresh)?;
        if fresh.assets.len()!=3 || fresh.assets.iter().any(|asset|asset.selection_id==revoked) { return Err("Revoked selected file remained visible to the native owner".into()); }
        Ok(pages)
    }
    async fn connect_account(runtime: &Arc<noli_server::runtime::Runtime>, input: &Inputs) -> Result<ForgeAccountId> {
        if std::fs::metadata(&input.token_file)?.permissions().mode()&0o077!=0 { return Err("Dedicated token file must be mode0600".into()); }
        let token=zeroize::Zeroizing::new(std::fs::read_to_string(&input.token_file)?);
        let service=runtime.forge_accounts();
        let account=service.connect_token(&input.origin.id,token,ForgeCredentialScope::ThisMachine,&CancellationToken::new()).await?;
        service.bind_repository(&input.repository.repository,&account.id)?;
        Ok(account.id)
    }
    async fn native_files(runtime: &Arc<noli_server::runtime::Runtime>, connection: &noli_client::ServerConnection,
        control: &Path, thread: &ThreadId, input: &Inputs) -> Result<Value> {
        connect_account(runtime,input).await?;
        runtime.commands(thread.as_str()).await?;
        let registered=observe(control,"registered.json").await?;
        if registered["main_registered"]!=true { return Err("Official SDK owning main was not registered".into()); }
        let mut index=0;
        let pages=handed_over_files(connection,control,thread,&mut index).await?;
        let request=serde_json::to_value(ForgeReadToolRequest::Read {read:ForgeReadToolIntent::ReleaseFiles {},byte_budget:1024})?;
        let mut forged=request.clone(); forged["session_id"]=json!("model-supplied-not-authority");
        denied(&call(control,&mut index,"read",forged).await?)?;
        let cancelled=call(control,&mut index,"cancel",request).await?;
        denied(&cancelled)?;
        Ok(json!({"sdk":registered,"file_pages":pages,"calls":index,"proofs":["genuine owning-main SDK registration","authenticated sealed file selection and explicit handover","RPC selection ticket replaced","metadata-only paginated read","revoked handover invalidates retained cursor","fresh metadata omits revoked selection","model-supplied session denied","cancelled read denied"],"live_ci_qualification":false}))
    }
    async fn scenario(runtime: &Arc<noli_server::runtime::Runtime>, connection: &noli_client::ServerConnection, control: &Path,
        thread: &ThreadId, input: &mut Inputs) -> Result<Value> {
        let mut issue_handle=input.issue.take().ok_or("Full live qualification requires an actual issue handle")?;
        let review_number=input.review_number.take().ok_or("Full live qualification requires an actual review number")?;
        let mut selection=input.selection.take().ok_or("Full live qualification requires an actual failing job selection")?;
        let account=connect_account(runtime,input).await?;
        issue_handle.account=account.clone(); selection.run.account=account.clone(); selection.job.account=account.clone();
        runtime.commands(thread.as_str()).await?;
        let registered=observe(control,"registered.json").await?;
        if registered["main_registered"]!=true { return Err("Official SDK owning main was not registered".into()); }
        let mut index=0;
        let file_pages=handed_over_files(connection,control,thread,&mut index).await?;
        let issue_intent=ForgeReadToolIntent::Issues(ForgeIssuesRequest {read:ForgeIssueRead::Detail {handle:issue_handle.clone()},offline:false});
        let (issue,issue_pages)=document(control,&mut index,issue_intent.clone(),1024).await?;
        let issue:ForgeIssuesResponse=serde_json::from_value(issue)?;
        if !matches!(issue.snapshot.data,ForgeIssueData::Detail(_)) { return Err("Expected an actual issue detail".into()); }
        let (resolved,_)=document(control,&mut index,ForgeReadToolIntent::Review(ForgeResourcesRequest::ResolveReview {number:review_number}),4096).await?;
        let resolved:ForgeResourcesResponse=serde_json::from_value(resolved)?;
        let handle=resolved.snapshot.resource.handle;
        let (detail,_)=document(control,&mut index,ForgeReadToolIntent::Reviews(ForgeReviewsRequest {read:ForgeReviewRead::Detail {handle:handle.clone()},offline:false}),4096).await?;
        let detail:ForgeReviewsResponse=serde_json::from_value(detail)?;
        let ForgeReviewData::Detail(_)=detail.snapshot.data else { return Err("Expected real review detail".into()); };
        let (threads,thread_pages)=document(control,&mut index,ForgeReadToolIntent::Reviews(ForgeReviewsRequest {read:ForgeReviewRead::Threads {handle,page:1,cursor:None},offline:false}),4096).await?;
        let threads:ForgeReviewsResponse=serde_json::from_value(threads)?;
        let ForgeReviewData::Threads(threads)=threads.snapshot.data else { return Err("Expected review threads".into()); };
        if threads.items.is_empty() { return Err("A real review with at least one discussion thread is required".into()); }
        let (job,_) = document(control,&mut index,ForgeReadToolIntent::Review(ForgeResourcesRequest::Read {handle:selection.job.clone(),offline:false}),4096).await?;
        let job:ForgeResourcesResponse = serde_json::from_value(job)?;
        let ForgeResourceData::Job(job) = job.snapshot.resource.data else { return Err("Expected native job metadata".into()); };
        let failed = match job.extension {
            ForgeExtension::Github(job) => job.conclusion==Some(GithubConclusion::Failure),
            ForgeExtension::Gitlab(job) => job.status==GitlabJobStatus::Failed,
        };
        if !failed { return Err("Acceptance requires an actual failing job, not a successful log substitute".into()); }
        let log_intent=ForgeReadToolIntent::Log {selection:selection.clone(),window:ForgeCiLogWindow::Range {offset:0,length:4096}};
        let report_intent=ForgeReadToolIntent::Report {selection:selection.clone(),artifact_id:input.report_artifact.clone()};
        for intent in [log_intent.clone(),report_intent.clone()] {
            denied(&call(control,&mut index,"read",serde_json::to_value(ForgeReadToolRequest::Read {read:intent,byte_budget:16384})?).await?)?;
        }
        // Each denied read raised its exact-content question in the dock; the
        // authenticated controller answers it as a human would.
        let questions:Vec<String>=runtime.thread_snapshot(thread.as_str())?.items.into_iter().filter_map(|item| match item.body {
            TimelineBody::Input {request_id,prompt:InputPrompt::ForgeReadConsent {selection:asked,..},state:InputState::Live,..} if asked==selection=>Some(request_id),
            _=>None,
        }).collect();
        if questions.len()!=2 { return Err("Each denied CI content class must raise its own dock question".into()); }
        for request_id in questions {
            let response=connection.call(UiCommand::InputsAnswer {thread_id:thread.to_string(),request_id,answer:InputAnswer::Confirmed {confirmed:true}},None).await.map_err(|_| "Authenticated consent answer failed")?;
            if !matches!(response,UiCommandResult::InputsAnswer) { return Err("Human-authorized CI content permission was not recorded".into()); }
        }
        let (log,log_pages)=document(control,&mut index,log_intent.clone(),16384).await?;
        let log:ForgeCiDataResponse=serde_json::from_value(log)?;
        if !matches!(&log.data,ForgeCiData::Log(log) if log.availability==ForgeCiAvailability::Available && !log.text.is_empty() && log.bytes<=4096) { return Err("A real available failing job log range is required".into()); }
        let (report,report_pages)=document(control,&mut index,report_intent,16384).await?;
        let report:ForgeCiDataResponse=serde_json::from_value(report)?;
        if !matches!(&report.data,ForgeCiData::Reports(report) if report.availability==ForgeCiAvailability::Available && !report.items.is_empty()) { return Err("An available real test report is required".into()); }
        let request=serde_json::to_value(ForgeReadToolRequest::Read {read:issue_intent.clone(),byte_budget:1024})?;
        let mut forged=request.clone(); forged["session_id"]=json!("model-forged-session");
        denied(&call(control,&mut index,"read",forged).await?)?;
        let mut forbidden=issue_handle;
        forbidden.repository=match &forbidden.repository {
            StableRepositoryId::Github {node_id,..}=>StableRepositoryId::Github {repository_id:"9007199254740888".into(),node_id:node_id.clone()},
            StableRepositoryId::Gitlab {..}=>StableRepositoryId::Gitlab {project_id:"9007199254740888".into()},
        };
        let forbidden=ForgeReadToolIntent::Issues(ForgeIssuesRequest {read:ForgeIssueRead::Detail {handle:forbidden},offline:false});
        denied(&call(control,&mut index,"read",serde_json::to_value(ForgeReadToolRequest::Read {read:forbidden,byte_budget:1024})?).await?)?;
        denied(&call(control,&mut index,"cancel",request.clone()).await?)?;
        let before=page(&call(control,&mut index,"read",request.clone()).await?,1024)?;
        let old=before.next_cursor.ok_or("A real issue body large enough for a1024-byte continuation is required")?;
        runtime.native_session(thread.as_str(),noli_protocol::NativeSessionAction::NewSession {parent_session:None}).await?;
        denied(&call(control,&mut index,"read",json!({"action":"continue","cursor":old,"byte_budget":1024})).await?)?;
        let current=page(&call(control,&mut index,"read",request).await?,1024)?;
        let revoked=current.next_cursor.ok_or("Current cursor missing")?;
        runtime.forge_accounts().logout(&account).await?;
        denied(&call(control,&mut index,"read",json!({"action":"continue","cursor":revoked,"byte_budget":1024})).await?)?;
        Ok(json!({"provider":input.origin.provider,"sdk":registered,"calls":index,
            "pages":{"issue":issue_pages,"threads":thread_pages,"log":log_pages,"report":report_pages,"selected_files":file_pages},
            "proofs":["explicit human file handover","opaque native metadata only","old RPC ticket invalid","selected-file cursor revocation","actual issue","revision-pinned review threads","explicit content consent","bounded log range","real report","forged session denied","disallowed repository denied","native cancellation","session adoption invalidates cursor","logout invalidates cursor"],
            "model_requests":0,"provider_fixtures":0}))
    }
    async fn snapshot_callbacks(runtime: &Arc<noli_server::runtime::Runtime>, core: &Core, root: &Path,
        fixture: &super::snapshot_fixture::Provider) -> Result<Value> {
        use std::sync::atomic::Ordering;
        let (request,target)=super::snapshot_fixture::setup_project(root,core,runtime,fixture).await?;
        let source=request.issue.repository.clone();
        let UiCommandResult::TasksStart(attempt)=runtime.execute(UiCommand::TasksStart {request}).await? else { return Err("Actual task saga did not return an attempt".into()); };
        if attempt.phase!=TaskSagaPhase::Active { return Err("Actual native task saga did not reach Active".into()); }
        let thread=&attempt.association.thread_id; let id=&attempt.association.attempt_id;
        let control=root.join("control"); let cancel=CancellationToken::new(); let mut index=0;
        let registered=observe(&control,"registered.json").await?;
        if registered["main_registered"]!=true { return Err("Snapshot consumer is not the genuine SDK owning main".into()); }
        let request=serde_json::to_value(ForgeReadToolRequest::Read {read:ForgeReadToolIntent::TaskSnapshot {attempt_id:id.clone(),sequence:0},byte_budget:1024})?;
        let initial=page(&call(&control,&mut index,"read",request).await?,1024)?;
        let initial_cursor=initial.next_cursor.ok_or("Snapshot fixture must exceed one native page")?;
        fixture.state.store(4,Ordering::SeqCst);
        runtime.task_snapshot_refresh(thread,id,&cancel).await?;
        let moved=core.task_attempt(id)?.ok_or("Actual moved attempt missing")?;
        if moved.association.issue.repository!=target.id || moved.association.issue.repository==source { return Err("Fixture did not transfer away from the thread Git repository".into()); }
        denied(&call(&control,&mut index,"read",json!({"action":"continue","cursor":initial_cursor,"byte_budget":1024})).await?)?;
        let UiCommandResult::TaskWatches(watches)=runtime.execute(UiCommand::TaskWatches {thread_id:thread.clone()}).await? else { return Err("Actual watch listing returned another result".into()); };
        let watch_id=watches.into_iter().find(|watch|watch.owner.attempt_id.as_ref()==Some(id) && matches!(watch.target,WatchTarget::Issue {..}))
            .ok_or("Actual saga did not advertise its issue watch")?.id;
        let (watch,_) = document(&control,&mut index,ForgeReadToolIntent::Watch {watch_id:watch_id.clone()},1024).await?;
        let watch:ForgeWatchReadResponse=serde_json::from_value(watch)?;
        let intent=watch.next_read.ok_or("Transferred issue watch did not expose its real scoped snapshot reference")?;
        if !matches!(&intent,ForgeReadToolIntent::TaskSnapshot {attempt_id,..} if attempt_id==id) { return Err("Watch lookup changed the owning attempt".into()); }
        let (snapshot,pages)=document(&control,&mut index,intent.clone(),1024).await?;
        let snapshot:TaskIssueSnapshot=serde_json::from_value(snapshot)?;
        if snapshot.issue.repository!=target.id || pages<2 { return Err("Native SDK did not read paginated target-B content".into()); }
        let request=serde_json::to_value(ForgeReadToolRequest::Read {read:intent.clone(),byte_budget:1024})?;
        let before=page(&call(&control,&mut index,"read",request.clone()).await?,1024)?;
        let old_cursor=before.next_cursor.ok_or("Target-B cursor missing")?;
        let before_attempt=core.task_attempt(id)?.ok_or("Target-B attempt missing")?;
        fixture.state.store(8,Ordering::SeqCst);
        runtime.task_snapshot_refresh(thread,id,&cancel).await?;
        let middle=core.task_attempt(id)?.ok_or("Target-C attempt missing")?;
        if middle.association.issue.repository==before_attempt.association.issue.repository { return Err("Native provider did not move target B to C".into()); }
        fixture.state.store(9,Ordering::SeqCst);
        runtime.task_snapshot_refresh(thread,id,&cancel).await?;
        let returned=core.task_attempt(id)?.ok_or("Returned target-B attempt missing")?;
        if returned.association.issue!=before_attempt.association.issue || returned.revision<=before_attempt.revision { return Err("Native roundtrip did not restore the exact handle with a newer canonical attempt revision".into()); }
        let revoked=call(&control,&mut index,"read",json!({"action":"continue","cursor":old_cursor,"byte_budget":1024})).await?;
        denied(&revoked)?;
        let failure:Value=serde_json::from_str(revoked["error_message"].as_str().ok_or("Official SDK typed denial missing")?)?;
        if failure["error"]["code"]!="task_snapshot_scope" || revoked.to_string().contains("private-provider-canary") { return Err("ABA cursor leaked retained content or lost its typed scope denial".into()); }
        let (fresh,_)=document(&control,&mut index,intent.clone(),1024).await?;
        let fresh:TaskIssueSnapshot=serde_json::from_value(fresh)?;
        if fresh!=snapshot { return Err("Historical snapshot bytes changed across a provider transfer roundtrip".into()); }
        let current=page(&call(&control,&mut index,"read",request.clone()).await?,1024)?;
        let cursor=current.next_cursor.ok_or("Permission regression cursor missing")?;
        fixture.state.store(5,Ordering::SeqCst);
        let lost=call(&control,&mut index,"read",json!({"action":"continue","cursor":cursor,"byte_budget":1024})).await?;
        denied(&lost)?;
        if lost.to_string().contains("private-provider-canary") { return Err("Permission loss leaked retained snapshot content".into()); }
        fixture.state.store(9,Ordering::SeqCst);
        let (restored,_)=document(&control,&mut index,intent,1024).await?;
        if serde_json::from_value::<TaskIssueSnapshot>(restored)?!=snapshot { return Err("Restored permission changed immutable history".into()); }
        runtime.execute(UiCommand::TaskWatchControl {thread_id:thread.clone(),watch_id:watch_id.clone(),action:WatchAction::Stop}).await?;
        let stopped=serde_json::to_value(ForgeReadToolRequest::Read {read:ForgeReadToolIntent::Watch {watch_id},byte_budget:1024})?;
        denied(&call(&control,&mut index,"read",stopped).await?)?;
        let current=page(&call(&control,&mut index,"read",request).await?,1024)?;
        runtime.forge_accounts().logout(&returned.association.issue.account).await?;
        denied(&call(&control,&mut index,"read",json!({"action":"continue","cursor":current.next_cursor.ok_or("Logout cursor missing")?,"byte_budget":1024})).await?)?;
        Ok(json!({"provider":fixture.origin.provider,"sdk":registered,"attempt_id":id,"calls":index,"snapshot_pages":pages,
            "proofs":["real TasksStart saga","actual SDK native tool","watch ID resolves to scoped target-B snapshot","target-B read while Git remains target A","transfer revokes original cursor","native B-C-B roundtrip revokes old cursor","fresh historical read unchanged","provider permission loss suppresses retained bytes","permission restoration","stopped watch denied","account logout revokes cursor"],
            "provider_fixture":true,"live_provider_acceptance":false}))
    }
    async fn native_denial() -> Result<()> {
        let required=|name:&str| -> Result<PathBuf> {
            let path=PathBuf::from(std::env::var_os(name).ok_or_else(||format!("Set {name} to the exact immutable native qualification input"))?);
            if !path.is_absolute() { return Err("Native qualification inputs must be absolute".into()); } Ok(path)
        };
        let bun=required("NOLI_TEST_BUN")?; let sdk=required("NOLI_TEST_OMP_ARTIFACT")?; let producer=required("NOLI_TEST_FORGE_BRIDGE_ARTIFACT")?;
        let directory=tempfile::Builder::new().prefix("noli-native-denial-").tempdir_in("/tmp")?;
        let root=directory.path(); let control=root.join("control");
        let (seed,launcher)=seed_native(root,&bun,&sdk,&producer).await?;
        let paths=noli_server::paths::ServerPaths::new(root.join("server"),root.into()); paths.create()?;
        let running=noli_server::start_profile_with_launcher(noli_server::Config {paths:paths.clone(),secret_store:SecretStoreKind::File,limits:noli_wire::Limits::DEFAULT,
            agent:Some(Arc::new(|managed_launcher| Arc::new(noli_adapter_omp::OmpAdapter::with_launcher(managed_launcher,noli_adapter_omp::OmpConfig {ready_timeout:Duration::from_secs(60),state_timeout:Duration::from_secs(60)}).with_registered_bridge())))},launcher).await?;
        let connection=noli_client::ServerConnection::start(noli_client::Machine::this_device(),Arc::new(noli_client::LocalSocket::connect_only(paths.socket())),noli_client::ConnectOptions::new(noli_client::ClientInfo { name: "native-denial-qualification".into(), version: env!("CARGO_PKG_VERSION").into(), device: uuid::Uuid::new_v4().to_string(), kind: None }));
        let result:Result<Value>=async {
            let UiCommandResult::ThreadsCreate(thread)=connection.call(UiCommand::ThreadsCreate {project_id:None,title:Some("Native authority denial".into()),worktree:false,base:None,
                settings:ThreadSettings { prewalk:None, auto_compaction: None, extended_context: None, approval:ApprovalMode::AlwaysAsk,model:None,thinking:None,profile:None }},None).await.map_err(|error|format!("Authenticated thread creation failed: {}: {}",error.code,error.message))? else { return Err("Authenticated thread creation returned another result".into()); };
            git(Path::new(&thread.workspace.path),&["init","--initial-branch=native-denial"])?;
            git(Path::new(&thread.workspace.path),&["-c","user.name=Native Denial Qualification","-c","user.email=qualification@example.invalid","commit","--allow-empty","-m","Disposable local-only context"])?;
            running.profile_runtime().commands(&thread.id).await?;
            let registered=observe(&control,"registered.json").await?;
            if registered["main_registered"]!=true { return Err("Official SDK owning main was not registered".into()); }
            let request=serde_json::to_value(ForgeReadToolRequest::Read {read:ForgeReadToolIntent::ReleaseFiles {},byte_budget:1024})?;
            let mut index=0;
            let missing=call(&control,&mut index,"read",request.clone()).await?; denied(&missing)?;
            let text=missing["error_message"].as_str().or_else(||missing["value"]["content"][0]["text"].as_str()).ok_or("Native denial must contain its typed error")?;
            let error:Value=serde_json::from_str(text)?;
            let error:UiError=serde_json::from_value(error["error"].clone())?;
            if error.class!=ErrorClass::Input || !error.code.starts_with("forge_") { return Err("No-account control returned a launcher/transport failure, not a typed native context denial".into()); }
            let mut forged=request; forged["session_id"]=json!("model-supplied-not-authority");
            let injected=call(&control,&mut index,"read",forged).await?; denied(&injected)?;
            Ok(json!({"sdk":registered,"thread_id":thread.id,"native_denial":error,"model_session_denied":true,"calls":index,"negative_only":true,"account_installed":false,"provider_fixture":false,"live_provider_acceptance":false}))
        }.await;
        connection.shutdown().await; running.shutdown(); running.wait().await?;
        if result.is_err() { eprintln!("Native SDK failure artifacts retained at {}",directory.keep().display()); }
        println!("FORGE_NATIVE_DENIAL_SDK_OK {}",json!({"artifacts":seed,"runtime":result?}));
        Ok(())
    }
    async fn saga_move_recovery(runtime: &Arc<noli_server::runtime::Runtime>, core: &Core, root: &Path,
        fixture: &super::snapshot_fixture::Provider) -> Result<Value> {
        use std::sync::atomic::Ordering;
        let (request,target)=super::snapshot_fixture::setup_project(root,core,runtime,fixture).await?;
        let database=rusqlite::Connection::open(root.join("snapshot.sqlite"))?;
        database.execute_batch("CREATE TRIGGER qualification_branch_checkpoint BEFORE UPDATE ON task_attempts WHEN NEW.phase='branch' BEGIN SELECT RAISE(ABORT,'qualification branch checkpoint interrupted'); END;")?;
        if runtime.execute(UiCommand::TasksStart {request:request.clone()}).await.is_ok() {return Err("The actual branch checkpoint was not interrupted".into());}
        database.execute_batch("DROP TRIGGER qualification_branch_checkpoint;")?;
        let attempts=core.task_attempts_for_issue(&request.issue)?;
        if attempts.len()!=1 {return Err("Interrupted Start did not retain one canonical attempt".into());}
        let reserved=&attempts[0]; let id=&reserved.association.attempt_id;
        if reserved.phase!=TaskSagaPhase::Reserved || !reserved.branch_created || reserved.thread_created || Path::new(&reserved.workspace_path).exists() {return Err("The interrupted attempt did not preserve its owned branch before later effects".into());}
        for state in [5,6] {
            fixture.state.store(state,Ordering::SeqCst);
            if runtime.execute(UiCommand::TasksResume {project_id:request.project_id.clone(),attempt_id:id.clone()}).await.is_ok() {return Err("Inaccessible/deleted issue resumed workspace effects".into());}
            let current=core.task_attempt(id)?.ok_or("Reserved attempt missing after denial")?;
            if current.phase!=TaskSagaPhase::Reserved || current.thread_created || Path::new(&current.workspace_path).exists() {return Err("A denied recovery created workspace resources".into());}
        }
        fixture.state.store(4,Ordering::SeqCst);
        let UiCommandResult::TasksResume(recovered)=runtime.execute(UiCommand::TasksResume {project_id:request.project_id.clone(),attempt_id:id.clone()}).await? else {return Err("Actual Resume returned another result".into());};
        if recovered.phase!=TaskSagaPhase::Active || recovered.association.attempt_id!=*id || recovered.branch!=reserved.branch || recovered.association.project_id!=reserved.association.project_id
            || recovered.association.provenance!=reserved.association.provenance || recovered.association.issue.repository!=target.id || core.task_attempts_for_issue(&recovered.association.issue)?.len()!=1 {return Err("Moved-issue recovery replaced the attempt, branch, execution project or immutable provenance".into());}
        let control=root.join("control");let registered=observe(&control,"registered.json").await?;
        if registered["main_registered"]!=true {return Err("Recovered attempt is not attached to the genuine SDK owning main".into());}
        let mut index=0;
        let (snapshot,pages)=document(&control,&mut index,ForgeReadToolIntent::TaskSnapshot {attempt_id:id.clone(),sequence:0},1024).await?;
        let snapshot:TaskIssueSnapshot=serde_json::from_value(snapshot)?;
        if snapshot.attempt_id!=*id || pages<2 {return Err("Recovered attempt did not retain readable bounded native snapshot history".into());}
        Ok(json!({"provider":fixture.origin.provider,"sdk":registered,"attempt_id":id,"branch":recovered.branch,"snapshot_pages":pages,
            "proofs":["real branch checkpoint interrupted","same reserved attempt retains owned branch","permission loss blocks worktree and native seed","deletion blocks worktree and native seed","provider-verified transfer resumes same attempt/branch/project","immutable original provenance retained","genuine owning-main SDK snapshot read"],"provider_fixture":true,"live_provider_acceptance":false}))
    }
    async fn snapshot_native(saga_recovery:bool) -> Result<()> {
        let required=|name:&str| -> Result<PathBuf> {
            let path=PathBuf::from(std::env::var_os(name).ok_or_else(||format!("Set {name} to the exact immutable native qualification input"))?);
            if !path.is_absolute() { return Err("Native qualification inputs must be absolute".into()); } Ok(path)
        };
        let bun=required("NOLI_TEST_BUN")?; let sdk=required("NOLI_TEST_OMP_ARTIFACT")?; let producer=required("NOLI_TEST_FORGE_BRIDGE_ARTIFACT")?;
        for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
            let directory=tempfile::Builder::new().prefix("noli-snapshot-sdk-").tempdir_in("/tmp")?; let root=directory.path();
            let (seed,launcher)=seed_native(root,&bun,&sdk,&producer).await?;
            let fixture=super::snapshot_fixture::Provider::start(provider).await?;
            let core=Arc::new(Core::open(&root.join("snapshot.sqlite"))?);
            let runtime=noli_server::runtime::Runtime::with_factory(core.clone(),noli_server::runtime::RuntimeConfig {
                identity:noli_server::runtime::ServerIdentity {server_id:"snapshot-native-proof".into(),server_version:"isolated".into(),started_ms:0},
                data_dir:root.into(),host:noli_host::Host::local(),launcher,omp_path:None,
                secrets:Arc::new(noli_server::secrets::FileStore::new(root.join("fixture-secrets.json"))),live:Arc::new(|_,_|{})},
                Arc::new(|launcher|Arc::new(noli_adapter_omp::OmpAdapter::with_launcher(launcher,noli_adapter_omp::OmpConfig {ready_timeout:Duration::from_secs(60),state_timeout:Duration::from_secs(60)}).with_registered_bridge())))?;
            runtime.start();
            let result=if saga_recovery {saga_move_recovery(&runtime,&core,root,&fixture).await} else {snapshot_callbacks(&runtime,&core,root,&fixture).await};
            runtime.shutdown().await;
            if result.is_err() { eprintln!("Native SDK failure artifacts retained at {}",directory.keep().display()); }
            println!("{} {}",if saga_recovery {"TASK_SAGA_SDK_FIXTURE_OK"} else {"FORGE_READ_SNAPSHOT_SDK_FIXTURE_OK"},json!({"artifacts":seed,"runtime":result?}));
        }
        Ok(())
    }
    pub async fn run() -> Result<()> {
        let mut config=PathBuf::from(std::env::args_os().nth(1).ok_or("Pass the private real-provider configuration path")?);
        if config.as_os_str()=="--task-snapshot-sdk" { return snapshot_native(false).await; }
        if config.as_os_str()=="--task-saga-sdk" { return snapshot_native(true).await; }
        if config.as_os_str()=="--native-denial-sdk" { return native_denial().await; }
        let files_only=config.as_os_str()=="--native-file-sdk";
        if files_only { config=PathBuf::from(std::env::args_os().nth(2).ok_or("Pass the private native-file configuration path after --native-file-sdk")?); }
        if std::fs::metadata(&config)?.permissions().mode()&0o077!=0 { return Err("Configuration must be mode0600".into()); }
        let mut input:Inputs=serde_json::from_slice(&std::fs::read(config)?)?;
        if !files_only && !input.allow_ci_content { return Err("Explicit operator allow_ci_content permission is required".into()); }
        if !input.allow_native_file_handover { return Err("Explicit operator allow_native_file_handover permission is required for disposable file selection".into()); }
        for path in [&input.bun,&input.sdk_artifact,&input.producer_artifact,&input.token_file] {
            if !path.is_absolute() { return Err("Artifact and credential paths must be absolute".into()); }
        }
        let directory=tempfile::Builder::new().prefix("noli-native-read-real-").tempdir_in("/tmp")?;
        let root=directory.path(); let control=root.join("control");
        let (seed,launcher)=seed_native(root,&input.bun,&input.sdk_artifact,&input.producer_artifact).await?;
        let paths=noli_server::paths::ServerPaths::new(root.join("server"),root.into()); paths.create()?;
        let core=Core::open(&paths.database())?;
        if let Some(pem)=&input.ca_pem { core.put_forge_ca_policy(input.origin.ca_policy.as_ref().ok_or("Explicit origin CA policy required")?,&std::fs::read(pem)?)?; }
        core.put_forge_origin(&input.origin)?; core.put_forge_repository(&input.repository,None,1)?;
        let checkout=root.join("checkout"); std::fs::create_dir(&checkout)?;
        git(&checkout,&["init","--initial-branch=read-smoke"])?;
        git(&checkout,&["-c","user.name=Native Read Qualification","-c","user.email=qualification@example.invalid","commit","--allow-empty","-m","Disposable local read context"])?;
        git(&checkout,&["remote","add","origin",&input.remote])?;
        git(&checkout,&["symbolic-ref","refs/remotes/origin/HEAD","refs/remotes/origin/main"])?;
        let mut identity=noli_forge::identity_from_url("origin",&input.remote,&[input.origin.clone()]).ok_or("Real forge remote must match configured origin")?;
        if identity.path!=input.repository.path { return Err("Repository and real remote do not match".into()); }
        identity.stable=Some(input.repository.repository.id.clone());
        let project=ProjectId::generate(); let thread=ThreadId::generate();
        core.apply(None,&CommandId::generate(),vec![DecidedEvent::ProjectAdded {project_id:project.clone(),name:"Native read qualification".into(),path:checkout.to_string_lossy().into_owned(),is_git:true,default_branch:Some("main".into())},DecidedEvent::ProjectRepositorySet {project_id:project.clone(),repository:Some(identity.clone())}],vec![])?;
        for direction in [ForgeRemoteDirection::Fetch,ForgeRemoteDirection::Push] {
            core.bind_forge_remote(&ForgeRemoteBinding {project_id:project.clone(),remote:"origin".into(),direction,locator_key:identity.key.clone(),origin:input.origin.id.clone(),stable:identity.stable.clone()})?;
        }
        core.apply(Some(&thread),&CommandId::generate(),vec![DecidedEvent::ThreadCreated {project_id:Some(project),title:"Native read qualification".into(),workspace:Workspace {kind:WorkspaceKind::Checkout,path:checkout.to_string_lossy().into_owned(),branch:Some("read-smoke".into()),base:Some("main".into())},settings:ThreadSettings {prewalk:None,auto_compaction:None,extended_context:None,approval:ApprovalMode::AlwaysAsk,model:None,thinking:None,profile:None}}],vec![])?;
        core.bind_forge_review_context(&thread,&identity,&identity,"read-smoke")?; drop(core);
        let running=noli_server::start_profile_with_launcher(noli_server::Config {paths:paths.clone(),secret_store:SecretStoreKind::File,limits:noli_wire::Limits::DEFAULT,
            agent:Some(Arc::new(|managed_launcher| Arc::new(noli_adapter_omp::OmpAdapter::with_launcher(managed_launcher,noli_adapter_omp::OmpConfig {ready_timeout:Duration::from_secs(60),state_timeout:Duration::from_secs(60)}).with_registered_bridge())))},launcher).await?;
        let connection=noli_client::ServerConnection::start(noli_client::Machine::this_device(),Arc::new(noli_client::LocalSocket::connect_only(paths.socket())),noli_client::ConnectOptions::new(noli_client::ClientInfo { name: "native-read-qualification".into(), version: env!("CARGO_PKG_VERSION").into(), device: uuid::Uuid::new_v4().to_string(), kind: None }));
        let result=if files_only { native_files(running.profile_runtime(),&connection,&control,&thread,&input).await }
            else { scenario(running.profile_runtime(),&connection,&control,&thread,&mut input).await };
        connection.shutdown().await; running.shutdown(); running.wait().await?;
        println!("{} {}",if files_only {"FORGE_NATIVE_FILES_REAL_OK"} else {"FORGE_READ_NATIVE_REAL_OK"},json!({"artifacts":seed,"runtime":result?}));
        Ok(())
    }
}
