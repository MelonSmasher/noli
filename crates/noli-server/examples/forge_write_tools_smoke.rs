//! Scheduled real-provider write qualification. Never run against a user's backlog.
//! Official SDK tools, native producer, real socket approval and SecretStore clients.
//! Missing artifacts or explicit disposable-repository consent fail without a fallback.
#[cfg(not(feature = "snapshot-profile"))]
fn main() { panic!("forge_write_tools_smoke requires --features snapshot-profile"); }
#[cfg(feature = "snapshot-profile")]
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> { native::run().await }

#[cfg(feature = "snapshot-profile")]
mod native {
    use std::{path::{Path, PathBuf}, sync::Arc, time::Duration, os::unix::fs::PermissionsExt};
    use noli_core::{Core, CommandId, DecidedEvent, ProjectId, ThreadId, ForgeRemoteBinding, ForgeRemoteDirection};
    use noli_ui_api::*;
    use serde::Deserialize;
    use serde_json::{Value, json};
    use tokio_util::sync::CancellationToken;
    type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Inputs {
        bun: PathBuf, sdk_artifact: PathBuf, producer_artifact: PathBuf,
        token_file: PathBuf, ca_pem: Option<PathBuf>, origin: ForgeOrigin,
        repository: ForgeRepository, remote: String,
        allow_disposable_repository_writes: bool,
        comment: ForgeWriteToolProposal, merge: ForgeWriteToolProposal,
        decomposition: ForgeWriteToolProposal,
        /// Exact item that the dedicated provider setup will reject. No fake outcome.
        rejected_item: String,
    }
    #[derive(Debug)]
    struct Launcher { bun: PathBuf, control: PathBuf, sdk: PathBuf, producer: PathBuf, driver: PathBuf }
    #[async_trait::async_trait]
    impl noli_adapter_omp::Launcher for Launcher {
        async fn launch(&self, launch: noli_adapter_omp::LaunchCommand) -> std::result::Result<tokio::process::Child,noli_protocol::AgentError> {
            let mut command = tokio::process::Command::new(&self.bun);
            command.env_clear().env("BUN_BE_BUN","1").env("HOME",self.control.join("home"))
                .env("PATH","/usr/bin:/bin:/usr/sbin:/sbin").current_dir(&launch.working_dir);
            for key in launch.env_remove { command.env_remove(key); }
            for (key,value) in launch.env { command.env(key,value); }
            if launch.args.iter().any(|arg| arg=="rpc-ui") {
                command.arg("--no-env-file").arg(&self.driver).env("NOLI_READ_CONTROL",&self.control)
                    .env("NOLI_READ_SDK",&self.sdk).env("NOLI_READ_PRODUCER",&self.producer)
                    .env("NOLI_FORGE_SMOKE_TOOLS",json!(["noli_forge_write_v1","noli_forge_write_status_v1"]).to_string());
            } else { command.args(launch.args); }
            command.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped()).kill_on_drop(true).spawn()
                .map_err(|error| noli_protocol::AgentError::Internal {message:error.to_string()})
        }
    }
    fn git(path: &Path, args: &[&str]) -> Result<()> {
        // Resolved on this process's PATH; the cleared environment below has only /usr/bin:/bin.
        let git = std::env::var_os("PATH").and_then(|dirs| std::env::split_paths(&dirs).map(|dir| dir.join("git")).find(|git| git.is_file()))
            .ok_or("Git is not on PATH")?;
        let output = std::process::Command::new(git).env_clear().env("PATH","/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM","1").env("GIT_CONFIG_GLOBAL","/dev/null").current_dir(path).args(args).output()?;
        if !output.status.success() { return Err("Disposable Git setup failed".into()); } Ok(())
    }
    async fn observe(control: &Path, name: &str) -> Result<Value> {
        tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                if control.join("driver-error.json").exists() { return Err("Official SDK native driver failed".into()); }
                match tokio::fs::read(control.join(name)).await {
                    Ok(bytes) => return Ok(serde_json::from_slice(&bytes)?),
                    Err(error) if error.kind()==std::io::ErrorKind::NotFound => tokio::time::sleep(Duration::from_millis(20)).await,
                    Err(error) => return Err(error.into()),
                }
            }
        }).await.map_err(|_| "Official SDK callback deadline expired")?
    }
    /// Submits one native command and returns its result file without waiting.
    fn submit(control: &Path, index: &mut usize, tool: &str, request: Value) -> Result<String> {
        *index += 1;
        let temporary = control.join(format!("command{index}.json.tmp"));
        std::fs::write(&temporary,serde_json::to_vec(&json!({"mode":"read","tool_name":tool,"request":request}))?)?;
        std::fs::set_permissions(&temporary,std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(temporary,control.join(format!("command{index}.json")))?;
        Ok(format!("result{index}.json"))
    }
    async fn call(control: &Path, index: &mut usize, tool: &str, request: Value) -> Result<Value> {
        let result = submit(control,index,tool,request)?;
        observe(control,&result).await
    }
    /// The blocked proposal's journal record, identified without a native status call.
    async fn prepared(runtime: &noli_server::runtime::Runtime, thread: &ThreadId, before: &[String]) -> Result<String> {
        tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                let operations=runtime.core().forge_mutations_for_thread(thread.as_str(),None,None)?.operations;
                if let Some(record)=operations.into_iter().find(|record| !before.contains(&record.identity.operation_id)) { return Ok(record.identity.operation_id); }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.map_err(|_| "Blocked native proposal was never prepared")?
    }
    fn content(proof: &Value) -> Result<Value> {
        if proof["ok"]!=true || proof["value"]["isError"]==true { return Err("Native tool denied the call".into()); }
        let blocks = proof["value"]["content"].as_array().ok_or("Missing native content")?;
        if blocks.len()!=1 || blocks[0]["type"]!="text" { return Err("Expected one native text result".into()); }
        Ok(serde_json::from_str(blocks[0]["text"].as_str().ok_or("Missing native text")?)?)
    }
    async fn status(control: &Path, index: &mut usize, operation_id: &str) -> Result<ForgeWriteStatusResponse> {
        let proof=call(control,index,"noli_forge_write_status_v1",json!({"operation_id":operation_id})).await?;
        let value=content(&proof)?;
        if value["trust"]!="untrusted_provider_content" { return Err("Status lost its provider-content trust label".into()); }
        Ok(serde_json::from_value(value["result"].clone())?)
    }
    async fn view(connection: &noli_client::ServerConnection, thread: &ThreadId, operation_id: &str) -> Result<ForgeApprovalView> {
        let result=connection.call(UiCommand::ForgeApprovals {subject:ForgeApprovalSubject::Thread {thread_id:thread.to_string()},request:ForgeApprovalsRequest::Read {operation_id:operation_id.into()}},None).await
            .map_err(|_| "Authenticated approval inspection failed")?;
        match result { UiCommandResult::ForgeApprovals(ForgeApprovalsResponse::Approval(view))=>Ok(view), _=>Err("Expected exact approval view".into()) }
    }
    async fn approve(connection: &noli_client::ServerConnection, thread: &ThreadId, view: &ForgeApprovalView) -> Result<()> {
        let answer=ForgeApprovalAnswer {operation_id:view.operation.identity.operation_id.clone(),digest:view.approval.binding.digest.clone(),decision:ForgeApprovalDecision::Approve {destructive_confirmation:None}};
        connection.call(UiCommand::ForgeApprovals {subject:ForgeApprovalSubject::Thread {thread_id:thread.to_string()},request:ForgeApprovalsRequest::Decide {answer}},None).await
            .map_err(|_| "Authenticated human approval/dispatch failed")?;
        Ok(())
    }
    async fn scenario(runtime: &Arc<noli_server::runtime::Runtime>, connection: &noli_client::ServerConnection,
        control: &Path, thread: &ThreadId, input: &mut Inputs) -> Result<Value> {
        let cancel=CancellationToken::new(); let service=runtime.forge_accounts();
        if std::fs::metadata(&input.token_file)?.permissions().mode()&0o077!=0 { return Err("Dedicated token file must be mode0600".into()); }
        let token=zeroize::Zeroizing::new(std::fs::read_to_string(&input.token_file)?);
        let account=service.connect_token(&input.origin.id,token,ForgeCredentialScope::ThisMachine,&cancel).await?;
        service.bind_repository(&input.repository.repository,&account.id)?;
        runtime.commands(thread.as_str()).await?;
        let registered=observe(control,"registered.json").await?;
        if registered["main_registered"]!=true { return Err("Official SDK main was not registered".into()); }
        let mut index=0; let mut outcomes=Vec::new();
        for proposal in [&mut input.comment,&mut input.merge,&mut input.decomposition] {
            let Some(target)=proposal.target.as_mut() else { return Err("Smoke proposals carry their exact target".into()); };
            target.account=account.id.clone();
            if target.repository_ref()!=input.repository.repository { return Err("Proposal escapes explicitly allowed disposable repository".into()); }
            let encoded=serde_json::to_value(&*proposal)?;
            let before:Vec<String>=runtime.core().forge_mutations_for_thread(thread.as_str(),None,None)?.operations.into_iter().map(|record|record.identity.operation_id).collect();
            for key in ["owner","session_id","grant","approved","account_override"] {
                let mut injected=encoded.clone(); injected[key]=json!("injected from untrusted issue body");
                let denied=call(control,&mut index,"noli_forge_write_v1",injected).await?;
                if denied["ok"]!=false && denied["value"]["isError"]!=true { return Err("Model-supplied authority was accepted".into()); }
            }
            if runtime.core().forge_mutations_for_thread(thread.as_str(),None,None)?.operations.len()!=before.len() { return Err("Rejected injection created a journal operation".into()); }
            // The Always ask proposal blocks until the human decision; observe it through RPC.
            let blocked=submit(control,&mut index,"noli_forge_write_v1",encoded)?;
            let operation_id=prepared(runtime,thread,&before).await?;
            let retained=view(connection,thread,&operation_id).await?;
            if retained.approval.state!=ForgeApprovalState::Pending || retained.operation.state!=ForgeMutationState::Prepared
                || !matches!(retained.operation.identity.owner,ForgeMutationOwner::Native {..}) { return Err("Proposal lacks genuine pending native ownership".into()); }
            if control.join(&blocked).exists() { return Err("Proposal returned before the human decision".into()); }
            let client=service.client_for_repository(&input.repository.repository).await?;
            if matches!(&proposal.payload,ForgeWriteToolPayload::Decompose {..}) {
                if runtime.core().forge_decomposition_steps(&operation_id)?.iter().any(|step|step.operation.is_some()) { return Err("A batch child was prepared before approval".into()); }
            } else {
                let observed=noli_forge::mutations::reconcile(&client,&retained.operation.identity,&cancel).await?;
                if !matches!(observed,noli_forge::mutations::Reconciliation::Unknown(_)) { return Err("Provider was not unchanged before approval".into()); }
            }
            approve(connection,thread,&retained).await?;
            let ForgeApprovalAdmission::PendingApproval {operation_id:admitted}=serde_json::from_value(content(&observe(control,&blocked).await?)?)?;
            if admitted!=operation_id { return Err("Blocked proposal returned another operation".into()); }
            let result=status(control,&mut index,&operation_id).await?;
            if matches!(&proposal.payload,ForgeWriteToolPayload::Decompose {..}) {
                if result.status!=ForgeWriteStatus::Conflict
                    || !result.items.iter().any(|item|item.item_id==input.rejected_item && (item.create.status==ForgeWriteStatus::Conflict || item.link.status==ForgeWriteStatus::Conflict))
                    || !result.items.iter().any(|item|item.item_id!=input.rejected_item && item.link.status==ForgeWriteStatus::Acknowledged && item.create.result.is_some()) {
                    return Err("Dedicated provider setup did not produce the required partial batch outcome".into());
                }
            } else if result.status!=ForgeWriteStatus::Acknowledged || result.results.is_empty() {
                return Err("Actual native comment/merge lacks an acknowledged canonical result".into());
            }
            // Repeated native status may reconcile but must retain the exact child IDs and receipts.
            let again=status(control,&mut index,&operation_id).await?;
            if again.status!=result.status || again.results!=result.results || again.items!=result.items { return Err("Read-only status changed settled outcomes".into()); }
            outcomes.push(result);
        }
        let old=outcomes[0].operation_id.clone();
        runtime.native_session(thread.as_str(),noli_protocol::NativeSessionAction::NewSession {parent_session:None}).await?;
        let denied=call(control,&mut index,"noli_forge_write_status_v1",json!({"operation_id":old})).await?;
        if denied["ok"]!=false && denied["value"]["isError"]!=true { return Err("Replaced native owner accessed an old operation".into()); }
        Ok(json!({"provider":input.origin.provider,"sdk":registered,"calls":index,"outcomes":outcomes,"provider_fixtures":0,"model_requests":0}))
    }
    pub async fn run() -> Result<()> {
        let config=PathBuf::from(std::env::args_os().nth(1).ok_or("Pass the private disposable-provider configuration path")?);
        if std::fs::metadata(&config)?.permissions().mode()&0o077!=0 { return Err("Configuration must be mode0600".into()); }
        let mut input:Inputs=serde_json::from_slice(&std::fs::read(config)?)?;
        if !input.allow_disposable_repository_writes { return Err("Explicit disposable-repository write consent is required".into()); }
        if !matches!(&input.comment.payload,ForgeWriteToolPayload::Issue {mutation:ForgeIssueMutation::Comment {..},..})
            || !matches!(&input.merge.payload,ForgeWriteToolPayload::Merge {..})
            || !matches!(&input.decomposition.payload,ForgeWriteToolPayload::Decompose {batch} if batch.items.len()>=2 && batch.items.iter().any(|item|item.item_id==input.rejected_item)) {
            return Err("Supply actual comment, exact-head merge, and a multi-child batch with a real rejected item".into());
        }
        for path in [&input.bun,&input.sdk_artifact,&input.producer_artifact,&input.token_file] {
            if !path.is_absolute() { return Err("Artifact and credential paths must be absolute".into()); }
        }
        let directory=tempfile::Builder::new().prefix("noli-native-write-real-").tempdir_in("/tmp")?;
        let root=directory.path(); let control=root.join("control"); std::fs::create_dir_all(control.join("home"))?;
        let data=root.join("data"); // The seed CLI creates this absent runtime data directory.
        let seeded=tokio::process::Command::new(&input.bun).arg("--no-env-file").arg(input.producer_artifact.join("scripts/smoke-forge-read.ts")).arg("--seed")
            .env_clear().env("BUN_BE_BUN","1").env("HOME",control.join("home")).env("PATH","/usr/bin:/bin")
            .env("NOLI_READ_SEED",json!({"data":data,"sdk":input.sdk_artifact,"bridge":input.producer_artifact}).to_string()).output().await?;
        if !seeded.status.success() { return Err("Immutable SDK/producer seed failed".into()); }
        let seed:Value=serde_json::from_slice(&seeded.stdout)?;
        let path=|name:&str| -> Result<PathBuf> { Ok(PathBuf::from(seed[name].as_str().ok_or("Artifact seed path missing")?)) };
        let launcher=Arc::new(Launcher {bun:input.bun.clone(),control:control.clone(),sdk:path("sdk_path")?,producer:path("producer_path")?,driver:path("driver_path")?});
        let paths=noli_server::paths::ServerPaths::new(root.join("server"),data); paths.create()?;
        let core=Core::open(&paths.database())?;
        if let Some(pem)=&input.ca_pem { core.put_forge_ca_policy(input.origin.ca_policy.as_ref().ok_or("Explicit origin CA policy required")?,&std::fs::read(pem)?)?; }
        core.put_forge_origin(&input.origin)?; core.put_forge_repository(&input.repository,None,1)?;
        let checkout=root.join("checkout"); std::fs::create_dir(&checkout)?;
        git(&checkout,&["init","--initial-branch=write-smoke"])?;
        git(&checkout,&["-c","user.name=Native Write Qualification","-c","user.email=qualification@example.invalid","commit","--allow-empty","-m","Disposable local write context"])?;
        git(&checkout,&["remote","add","origin",&input.remote])?;
        let mut identity=noli_forge::identity_from_url("origin",&input.remote,&[input.origin.clone()]).ok_or("Real remote must match configured origin")?;
        if identity.path!=input.repository.path { return Err("Repository and remote do not match".into()); }
        identity.stable=Some(input.repository.repository.id.clone());
        let project=ProjectId::generate(); let thread=ThreadId::generate();
        core.apply(None,&CommandId::generate(),vec![DecidedEvent::ProjectAdded {project_id:project.clone(),name:"Native write qualification".into(),path:checkout.to_string_lossy().into_owned(),is_git:true,default_branch:Some("main".into())},DecidedEvent::ProjectRepositorySet {project_id:project.clone(),repository:Some(identity.clone())}],vec![])?;
        for direction in [ForgeRemoteDirection::Fetch,ForgeRemoteDirection::Push] {
            core.bind_forge_remote(&ForgeRemoteBinding {project_id:project.clone(),remote:"origin".into(),direction,locator_key:identity.key.clone(),origin:input.origin.id.clone(),stable:identity.stable.clone()})?;
        }
        core.apply(Some(&thread),&CommandId::generate(),vec![DecidedEvent::ThreadCreated {project_id:Some(project),title:"Native write qualification".into(),workspace:Workspace {kind:WorkspaceKind::Checkout,path:checkout.to_string_lossy().into_owned(),branch:Some("write-smoke".into()),base:Some("main".into())},settings:ThreadSettings {prewalk:None,auto_compaction:None,extended_context:None,approval:ApprovalMode::AlwaysAsk,model:None,thinking:None,profile:None}}],vec![])?;
        core.bind_forge_review_context(&thread,&identity,&identity,"write-smoke")?; drop(core);
        let running=noli_server::start_profile_with_launcher(noli_server::Config {paths:paths.clone(),secret_store:SecretStoreKind::File,limits:noli_wire::Limits::DEFAULT,
            agent:Some(Arc::new(|managed_launcher| Arc::new(noli_adapter_omp::OmpAdapter::with_launcher(managed_launcher,noli_adapter_omp::OmpConfig {ready_timeout:Duration::from_secs(60),state_timeout:Duration::from_secs(60)}).with_registered_bridge())))},launcher).await?;
        let connection=noli_client::ServerConnection::start(noli_client::Machine::this_device(),Arc::new(noli_client::LocalSocket::connect_only(paths.socket())),noli_client::ConnectOptions::new(noli_client::ClientInfo { name: "native-write-qualification".into(), version: env!("CARGO_PKG_VERSION").into(), device: uuid::Uuid::new_v4().to_string(), kind: None }));
        let result=scenario(running.profile_runtime(),&connection,&control,&thread,&mut input).await;
        connection.shutdown().await; running.shutdown(); running.wait().await?;
        println!("FORGE_WRITE_NATIVE_REAL_OK {}",json!({"artifacts":seed,"runtime":result?}));
        Ok(())
    }
}
