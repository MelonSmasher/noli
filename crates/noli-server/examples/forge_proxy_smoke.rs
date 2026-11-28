//! Genuine192 a0761023 two-server scenario, extended with retained187 SDK controls.
//! The owner is already running. The dedicated, genuinely paired caller profile is
//! stopped and its qualification thread has never owned a native session.
//! No pairing substitute, ordinary live-session retrofit or product credential copy.
#[cfg(not(feature = "snapshot-profile"))]
fn main() { panic!("forge_proxy_smoke requires --features snapshot-profile"); }
#[cfg(feature = "snapshot-profile")]
#[path = "support/forge_native_control.rs"]
mod native_control;
#[cfg(feature = "snapshot-profile")]
#[tokio::main]
async fn main() -> native_control::Result<()> { native::run().await }

#[cfg(feature = "snapshot-profile")]
mod native {
    use std::{path::{Path, PathBuf}, sync::Arc, time::Duration};
    use noli_client::{ConnectOptions, ConnectionState, ServerConnection};
    use noli_server::{paths::ServerPaths, secrets::{FileStore, SecretStore}};
    use noli_ui_api::*;
    use serde::Deserialize;
    use serde_json::{Value, json};
    use super::native_control::{Result, call, call_tool, denied_code, document, observe, page, seed_native_tools};

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Scenario {
        owner_dir: PathBuf, caller_dir: PathBuf, caller_machine: String, caller_thread: String,
        bun: PathBuf, sdk_artifact: PathBuf, producer_artifact: PathBuf,
        owner_account: ForgeAccountId, issue: ForgeResourceHandle, expected_updated_at: String,
        permit_comment_to_disposable_repository: bool,
        permit_fresh_instrumented_caller: bool,
    }
    fn now() -> i64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
    }
    fn paths(root: &Path) -> Result<ServerPaths> {
        if !root.is_absolute() || std::fs::read_to_string(root.join("forge-proxy-disposable"))?.trim() != "noli-forge-proxy-qualification-v1" {
            return Err("Use an explicitly marked disposable server directory, never a user profile".into());
        }
        Ok(ServerPaths::new(root.into(), root.into()))
    }
    async fn connect(paths: &ServerPaths) -> Result<ServerConnection> {
        let connection = ServerConnection::start(noli_client::Machine::this_device(),
            Arc::new(noli_client::LocalSocket::connect_only(paths.socket())),
            ConnectOptions::new(noli_client::ClientInfo { name: "forge-proxy-native-qualification".into(), version: env!("CARGO_PKG_VERSION").into(), device: uuid::Uuid::now_v7().to_string(), kind: None }));
        let mut state = connection.watch();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if matches!(&*state.borrow_and_update(), ConnectionState::Connected { .. }) { return Ok::<(), Box<dyn std::error::Error + Send + Sync>>(()); }
                state.changed().await?;
            }
        }).await??;
        Ok(connection)
    }
    async fn proxy(connection: &ServerConnection, request: ForgeProxyRequest) -> Result<ForgeProxyResponse> {
        match connection.call_connected(UiCommand::ForgeProxy { request }, None).await.map_err(|error| format!("{}: {}", error.code, error.message))? {
            UiCommandResult::ForgeProxy(response) => Ok(response),
            _ => Err("Unexpected proxy response".into()),
        }
    }
    async fn accounts(connection: &ServerConnection) -> Result<Vec<NativeForgeAccount>> {
        match connection.call_connected(UiCommand::Forge { request: ForgeAccountsRequest::Connections }, None).await
            .map_err(|error| format!("{}: {}", error.code, error.message))? {
            UiCommandResult::Forge(ForgeAccountsResponse::Connections(connections)) => Ok(connections.into_iter().flat_map(|connection| connection.accounts).collect()),
            _ => Err("Unexpected account response".into()),
        }
    }
    async fn invoke(connection: &ServerConnection, thread: &str, request: ForgeProxyAction) -> Result<ForgeProxyResponse> {
        proxy(connection, ForgeProxyRequest::Invoke { thread_id: thread.into(), request }).await
    }
    fn native_value(proof: &Value) -> Result<Value> {
        if proof["ok"] != true || proof["value"]["isError"] == true { return Err("Registered SDK forge tool failed; no write success is inferred".into()); }
        let blocks = proof["value"]["content"].as_array().ok_or("Native result missing")?;
        if blocks.len() != 1 || blocks[0]["type"] != "text" { return Err("Native result must remain one untrusted text block".into()); }
        let text = blocks[0]["text"].as_str().ok_or("Native text missing")?;
        if text.len() > 65536 { return Err("Native result exceeded its output budget".into()); }
        Ok(serde_json::from_str(text)?)
    }
    async fn cursor(control: &Path, index: &mut usize, request: &Value) -> Result<String> {
        page(&call(control,index,"read",request.clone()).await?,1024)?.next_cursor
            .ok_or_else(|| "A genuine issue large enough for a1024-byte continuation is required".into())
    }
    async fn scenario(runtime: &Arc<noli_server::runtime::Runtime>, owner: &ServerConnection,
        caller: &ServerConnection, caller_paths: &ServerPaths, input: &Scenario) -> Result<Value> {
        let owner_account = accounts(owner).await?.into_iter().find(|account| account.id == input.owner_account).ok_or("Connect the owner account first")?;
        if owner_account.scope != ForgeCredentialScope::ThisMachine || owner_account.state != ForgeAccountState::Ready {
            return Err("The owner account must be connected with ThisMachine scope".into());
        }
        let caller_secrets = FileStore::new(caller_paths.secrets());
        let key = format!("forge.account.{}", input.owner_account.0);
        if caller_secrets.get(&key)?.is_some() || accounts(caller).await?.iter().any(|account| account.origin == input.issue.origin) {
            return Err("Calling server already has credentials or an account for this origin".into());
        }
        let ForgeProxyResponse::Route(initial) = proxy(caller, ForgeProxyRequest::Route { thread_id: input.caller_thread.clone() }).await?
            else { return Err("Expected caller route".into()); };
        if initial.route.is_some() { return Err("Qualification thread must start without a proxy route".into()); }
        let ForgeProxyResponse::Grant(grant) = proxy(owner, ForgeProxyRequest::Grant { scope: ForgeProxyGrantRequest {
            peer: input.caller_machine.clone(), origin: input.issue.origin.clone(), account: input.owner_account.clone(),
            repositories: vec![input.issue.repository_ref()], operations: vec![ForgeProxyOperation::ReadIssues,
                ForgeProxyOperation::Write { class: ForgeWriteClass::Comment }], expires_ms: now() + 10 * 60 * 1000,
        } }).await? else { return Err("Expected explicit genuinely paired grant".into()); };
        let route = ForgeProxyRoute { owner_machine: grant.grant.owner_machine.clone(), grant_id: grant.grant.grant_id.clone(), repository: input.issue.repository_ref() };
        let control = input.caller_dir.join("control");
        let mut index = 0;
        let run = async {
            proxy(caller, ForgeProxyRequest::SetRoute { thread_id: input.caller_thread.clone(), route: Some(route.clone()) }).await?;
            runtime.commands(&input.caller_thread).await?;
            let registered = observe(&control,"registered.json").await?;
            if registered["main_registered"] != true { return Err::<Value, Box<dyn std::error::Error + Send + Sync>>("Official SDK owning main was not registered".into()); }
            let intent = ForgeReadToolIntent::Issues(ForgeIssuesRequest { read: ForgeIssueRead::Detail { handle: input.issue.clone() }, offline: false });
            let request = serde_json::to_value(ForgeReadToolRequest::Read { read: intent.clone(), byte_budget: 1024 })?;
            let (read, pages) = document(&control,&mut index,intent,1024).await?;
            if read["source"] != "peer" || serde_json::from_value::<ForgeCacheContext>(read["context"].clone())?.account != input.owner_account
                || serde_json::from_value::<ForgeCacheContext>(read["context"].clone())?.repository != input.issue.repository_ref() {
                return Err("SDK read acted under another account or repository".into());
            }
            let _:ForgeIssueData = serde_json::from_value(read["data"].clone())?;
            let mut offline = request.clone(); offline["read"]["request"]["offline"] = json!(true);
            denied_code(&call(&control,&mut index,"read",offline).await?,"forge_proxy_offline")?;
            let old = cursor(&control,&mut index,&request).await?;
            let ForgeProxyResponse::Route(cleared) = proxy(caller, ForgeProxyRequest::SetRoute { thread_id: input.caller_thread.clone(), route: None }).await?
                else { return Err("Route clear missing".into()); };
            let ForgeProxyResponse::Route(restored) = proxy(caller, ForgeProxyRequest::SetRoute { thread_id: input.caller_thread.clone(), route: Some(route.clone()) }).await?
                else { return Err("Route restore missing".into()); };
            if restored.route != Some(route.clone()) || restored.revision <= cleared.revision { return Err("Route ABA did not advance its durable revision".into()); }
            denied_code(&call(&control,&mut index,"read",json!({"action":"continue","cursor":old,"byte_budget":1024})).await?,"forge_proxy_denied")?;
            let proposal = json!({"target":input.issue,"payload":{"kind":"issue","mutation":{"action":"comment","body":format!("Noli SDK two-server proxy qualification {}",uuid::Uuid::now_v7())}},
                "precondition":{"kind":"updated_at","value":input.expected_updated_at}});
            let admission = native_value(&call_tool(&control,&mut index,"read",Some("noli_forge_write_v1"),proposal).await?)?;
            if admission["status"] != "pending_approval" { return Err("SDK proposal bypassed exact approval".into()); }
            let operation_id = admission["operation_id"].as_str().ok_or("Native operation ID missing")?.to_owned();
            let ForgeProxyResponse::Approval(view) = invoke(caller,&input.caller_thread,ForgeProxyAction::Approval { operation_id: operation_id.clone() }).await?
                else { return Err("Expected pending exact approval".into()); };
            if view.operation.state != ForgeMutationState::Prepared || view.approval.state != ForgeApprovalState::Pending
                || !matches!(&view.operation.identity.owner,ForgeMutationOwner::Native {native_session_id,..} if registered["session_id"].as_str() == Some(native_session_id.as_str())) {
                return Err("Owner journal did not retain the genuine SDK session proposal".into());
            }
            invoke(caller,&input.caller_thread,ForgeProxyAction::Decide { answer: ForgeApprovalAnswer {
                operation_id: operation_id.clone(), digest: view.approval.binding.digest.clone(),
                decision: ForgeApprovalDecision::Approve { destructive_confirmation: None },
            } }).await?;
            let status:ForgeWriteStatusResponse = serde_json::from_value(native_value(&call_tool(&control,&mut index,"read",Some("noli_forge_write_status_v1"),json!({"operation_id":operation_id})).await?)?)?;
            if status.operation_id != operation_id || status.status != ForgeWriteStatus::Acknowledged || status.journal_state != ForgeMutationState::Acknowledged
                || status.target.account != input.owner_account || status.results.is_empty() {
                return Err("Native SDK status did not return the actual acknowledged provider result".into());
            }
            if caller_secrets.get(&key)?.is_some() || accounts(caller).await?.iter().any(|account| account.origin == input.issue.origin) {
                return Err("Proxy copied credentials or account activation to the calling machine".into());
            }
            let pending = cursor(&control,&mut index,&request).await?;
            let ForgeProxyResponse::Grant(revoked) = proxy(owner, ForgeProxyRequest::Revoke { grant_id: grant.grant.grant_id.clone() }).await?
                else { return Err("Expected persisted grant revocation".into()); };
            if revoked.revoked_ms.is_none() { return Err("Proxy grant was not revoked".into()); }
            denied_code(&call(&control,&mut index,"read",json!({"action":"continue","cursor":pending,"byte_budget":1024})).await?,"peer.request_failed")?;
            let core = noli_core::Core::open(&paths(&input.owner_dir)?.database())?;
            let (recorded_grant, provenance) = core.forge_proxy_provenance(&operation_id)?.ok_or("Owner journal lacks caller provenance")?;
            if recorded_grant != grant.grant.grant_id || provenance.machine_id != input.caller_machine
                || provenance.subject.thread_id() != Some(input.caller_thread.as_str())
                || core.forge_mutation(&operation_id)?.is_none_or(|record| record.state != ForgeMutationState::Acknowledged) {
                return Err("Revocation lost native provenance or falsely rolled back acknowledged state".into());
            }
            Ok(json!({"sdk":registered,"operation_id":operation_id,"grant_id":recorded_grant,"calls":index,"read_pages":pages,
                "proofs":["real paired owner","owning SDK scoped read","offline remote read denied","route ABA revokes retained cursor","SDK proposal requires approval","authenticated controller answer","full SDK durable status","grant revocation suppresses retained bytes","acknowledged state retained","caller credentials absent"],
                "model_requests":0,"provider_fixtures":0}))
        }.await;
        // Always revoke and clear. Never delete an acknowledged upstream comment.
        let revoked = proxy(owner, ForgeProxyRequest::Revoke { grant_id: grant.grant.grant_id }).await;
        let cleared = proxy(caller, ForgeProxyRequest::SetRoute { thread_id: input.caller_thread.clone(), route: None }).await;
        let result = run?; revoked?; cleared?; Ok(result)
    }
    pub async fn run() -> Result<()> {
        let config = std::env::args_os().nth(1).ok_or("Pass a credential-free dedicated scenario JSON file")?;
        let input:Scenario = serde_json::from_slice(&std::fs::read(config)?)?;
        if !input.permit_comment_to_disposable_repository || !input.permit_fresh_instrumented_caller
            || input.issue.kind != ForgeResourceKind::Issue || input.issue.account != input.owner_account {
            return Err("Explicit disposable issue/account and fresh instrumentation permission required".into());
        }
        let owner_paths = paths(&input.owner_dir)?; let caller_paths = paths(&input.caller_dir)?;
        if std::fs::canonicalize(&input.owner_dir)? == std::fs::canonicalize(&input.caller_dir)? {
            return Err("Use a distinct stopped paired caller".into());
        }
        for path in [caller_paths.socket(),input.caller_dir.join("control"),input.caller_dir.join("managed-omp"),input.caller_dir.join("bridge-releases")] {
            match std::fs::symlink_metadata(path) {
                Err(error) if error.kind()==std::io::ErrorKind::NotFound => {},
                Err(error) => return Err(error.into()),
                Ok(_) => return Err("Use a stopped paired caller with no prior SDK instrumentation or bridge artifacts".into()),
            }
        }
        let core = noli_core::Core::open(&caller_paths.database())?;
        core.thread(&noli_core::ThreadId::new(&input.caller_thread))?;
        if !core.bindings(&noli_core::ThreadId::new(&input.caller_thread))?.is_empty() {
            return Err("Qualification thread has native session history; ordinary sessions cannot be retrofitted".into());
        }
        drop(core);
        let (seed,launcher) = seed_native_tools(&input.caller_dir,&input.bun,&input.sdk_artifact,&input.producer_artifact,
            &["noli_forge_read_v1","noli_forge_write_v1","noli_forge_write_status_v1"]).await?;
        let running = noli_server::start_profile_with_launcher(noli_server::Config { paths: caller_paths.clone(), secret_store: SecretStoreKind::File,
            limits: noli_wire::Limits::DEFAULT, agent: Some(Arc::new(|managed_launcher| Arc::new(noli_adapter_omp::OmpAdapter::with_launcher(managed_launcher,
                noli_adapter_omp::OmpConfig {ready_timeout:Duration::from_secs(60),state_timeout:Duration::from_secs(60)}).with_registered_bridge()))) },launcher).await?;
        let result = async {
            let owner = connect(&owner_paths).await?; let caller = connect(&caller_paths).await?;
            let result = scenario(running.profile_runtime(),&owner,&caller,&caller_paths,&input).await;
            caller.shutdown().await; owner.shutdown().await; result
        }.await;
        running.shutdown(); running.wait().await?;
        println!("FORGE_PROXY_NATIVE_SDK_REAL_OK {}",json!({"artifacts":seed,"runtime":result?}));
        Ok(())
    }
}
