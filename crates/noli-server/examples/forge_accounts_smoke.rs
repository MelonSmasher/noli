//! Isolated Runtime + SecretStore + native TLS transport qualification.
//! No production profile, CLI identity or live forge credential is accessed.
use std::{sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}}, time::Duration};
use noli_core::{Core, forge_cache::ForgeResourceCache};
use noli_forge::{ForgeError, transport::{ApiRequest, CaTrust, ForgeRequester, MutationMethod}};
use noli_server::{runtime::{Runtime, RuntimeConfig, ServerIdentity}, secrets::{FileStore, SecretStore}};
use noli_ui_api::*;
use parking_lot::Mutex;
use serde_json::json;
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
use tokio_rustls::{TlsAcceptor, rustls};
use tokio_util::sync::CancellationToken;

type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
const TOKEN_A: &str = "native-forge-canary-account-A-167";
const TOKEN_B: &str = "native-forge-canary-account-B-167";
const TOKEN_ROTATED: &str = "native-forge-canary-rotated-167";
const REFRESH: &str = "native-forge-canary-refresh-167";

struct Fixture {
    origin: ForgeOrigin,
    pem: String,
    seen: Arc<Mutex<Vec<(String, String)>>>,
    rotations: Arc<AtomicUsize>,
    holds: Arc<AtomicUsize>,
    boards_denied: Arc<AtomicBool>,
    stop: CancellationToken,
}
impl Drop for Fixture { fn drop(&mut self) { self.stop.cancel(); } }
impl Fixture {
    async fn start() -> Result<Self> {
        let certificate = rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()])?;
        let pem = certificate.cert.pem();
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der());
        let config = rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![certificate.cert.der().clone()], key.into())?;
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("https://{}", listener.local_addr()?);
        let origin = ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId(base.clone()), provider: ForgeKind::Gitlab, web_base: base.clone(), rest_base: format!("{base}/api/v4"), graphql_base: Some(format!("{base}/api/graphql")), ca_policy: Some(CaTrust::from_pem(pem.as_bytes())?.policy_ref()), revision: 1 };
        let seen = Arc::new(Mutex::new(Vec::new()));
        let rotations = Arc::new(AtomicUsize::new(0));
        let holds = Arc::new(AtomicUsize::new(0));
        let boards_denied = Arc::new(AtomicBool::new(false));
        let stop = CancellationToken::new();
        let task_stop = stop.clone();
        let task_seen = seen.clone();
        let task_rotations = rotations.clone();
        let task_holds = holds.clone();
        let task_boards_denied = boards_denied.clone();
        tokio::spawn(async move {
            loop {
                let accepted = tokio::select! { _ = task_stop.cancelled() => break, result = listener.accept() => result };
                let Ok((stream, _)) = accepted else { break; };
                let acceptor = acceptor.clone();
                let seen = task_seen.clone();
                let rotations = task_rotations.clone();
                let holds = task_holds.clone();
                let stop = task_stop.clone();
                let boards_denied = task_boards_denied.clone();
                let web_base = base.clone();
                tokio::spawn(async move {
                    let Ok(mut stream) = acceptor.accept(stream).await else { return; };
                    let mut bytes = Vec::new();
                    let mut buffer = [0;4096];
                    let (header_end, length) = loop {
                        let count = stream.read(&mut buffer).await.unwrap_or(0);
                        if count == 0 || bytes.len() > 1024 * 1024 { return; }
                        bytes.extend_from_slice(&buffer[..count]);
                        if let Some(end) = bytes.windows(4).position(|value| value == b"\r\n\r\n") {
                            let header = String::from_utf8_lossy(&bytes[..end]);
                            let length = header.lines().filter_map(|line| line.split_once(':')).find(|(name,_)| name.eq_ignore_ascii_case("content-length")).and_then(|(_,value)| value.trim().parse::<usize>().ok()).unwrap_or(0);
                            break (end+4,length);
                        }
                    };
                    while bytes.len() < header_end + length {
                        let count = stream.read(&mut buffer).await.unwrap_or(0);
                        if count == 0 { return; }
                        bytes.extend_from_slice(&buffer[..count]);
                    }
                    let header = String::from_utf8_lossy(&bytes[..header_end]);
                    let target = header.lines().next().and_then(|line| line.split_ascii_whitespace().nth(1)).unwrap_or("").to_owned();
                    let bearer = header.lines().filter_map(|line| line.split_once(':')).find(|(name,_)| name.eq_ignore_ascii_case("authorization")).map(|(_,value)| value.trim().strip_prefix("Bearer ").unwrap_or("").to_owned()).unwrap_or_default();
                    seen.lock().push((target.clone(), bearer.clone()));
                    let body = if target == "/oauth/token" {
                        let incoming: std::collections::BTreeMap<_,_> = url::form_urlencoded::parse(&bytes[header_end..header_end+length]).into_owned().collect();
                        assert!(incoming.get("refresh_token").is_some_and(|value| value == REFRESH), "refresh credential mismatch");
                        assert!(incoming.get("client_id").is_some_and(|value| value == "fixture-public-app-id"));
                        assert!(incoming.get("redirect_uri").is_some_and(|value| value == "http://127.0.0.1:12345/callback"));
                        assert!(!incoming.contains_key("client_secret"));
                        assert!(bearer.is_empty(), "OAuth token endpoint must not inherit stale bearer authorization");
                        rotations.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        json!({"access_token":TOKEN_ROTATED,"refresh_token":"rotated-refresh-167","expires_in":7200,"token_type":"bearer"})
                    } else if target == "/oauth/token/info" {
                        assert_eq!(header.lines().next().and_then(|line| line.split_ascii_whitespace().next()),Some("GET"));
                        assert_eq!(bearer,TOKEN_ROTATED,"token-info must attest the rotated credential, not the old bearer");
                        assert_eq!(length,0,"token-info must not carry a request body");
                        json!({"resource_owner_id":202,"scope":["api"]})
                    } else if target.ends_with("/user") {
                        json!({"id":if bearer == TOKEN_A {101} else {202},"username":if bearer == TOKEN_A {"alice"} else {"bob"}})
                    } else if target.ends_with("/personal_access_tokens/self") {
                        json!({"id":71,"user_id":if bearer == TOKEN_A {101} else {202},"active":true,"revoked":false,"scopes":["api"]})
                    } else if target.ends_with("/hold") {
                        holds.fetch_add(1, Ordering::SeqCst);
                        tokio::select! { _ = stop.cancelled() => return, _ = tokio::time::sleep(Duration::from_secs(30)) => {} }
                        json!({"ok":true})
                    } else if target.ends_with("/boards") {
                        json!([])
                    } else if target == "/api/graphql" {
                        json!({"data":{"currentUser":{"username":"alice"}}})
                    } else if target.contains("/projects/") {
                        json!({"id":17,"path_with_namespace":"group/project","web_url":format!("{web_base}/group/project"),"http_url_to_repo":format!("{web_base}/group/project.git"),"ssh_url_to_repo":"git@localhost:group/project.git","default_branch":"main","permissions":{"project_access":{"access_level":20},"group_access":null}})
                    } else { json!({"ok":true}) };
                    let body = serde_json::to_vec(&body).unwrap();
                    let status = if target.ends_with("/boards") && boards_denied.load(Ordering::SeqCst) { "403 Forbidden" } else { "200 OK" };
                    let response = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Ok(Self { origin, pem, seen, rotations, holds, boards_denied, stop })
    }
    async fn held(&self, count: usize) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.holds.load(Ordering::SeqCst) < count { tokio::time::sleep(Duration::from_millis(5)).await; }
        }).await?;
        Ok(())
    }
}

fn make_runtime(path: &std::path::Path, core: Arc<Core>, secrets: Arc<dyn SecretStore>) -> Result<Arc<Runtime>> {
    Ok(Runtime::with_factory(core, RuntimeConfig {
        identity: ServerIdentity { server_id: "forge-account-runtime-smoke".into(), server_version: "isolated".into(), started_ms: 0 },
        data_dir: path.into(), host: noli_host::Host::local(), launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()), omp_path: None,
        secrets, live: Arc::new(|_,_|{}),
    }, Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new())))?)
}
fn cache_resource(context: &ForgeCacheContext) -> ForgeResource {
    ForgeResource { handle: ForgeResourceHandle { origin: context.repository.origin.clone(), account: context.account.clone(), repository: context.repository.id.clone(), kind: ForgeResourceKind::Label,
        resource: ForgeResourceId::Gitlab { id:"33".into(), number:None }, web_url:format!("{}/group/project/-/labels/33",context.repository.origin.0) },
        data: ForgeResourceData::Label(LabelResource { name:"private".into(), description:None, color:"#123456".into(), extension:ForgeExtension::Gitlab(GitlabLabel {text_color:"#ffffff".into(),priority:None,is_project_label:true,archived:false}) }) }
}
fn assert_no_canaries(path: &std::path::Path) -> Result<()> {
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() { assert_no_canaries(&entry.path())?; continue; }
        if entry.file_name() == "secrets.json" || entry.file_name().to_string_lossy().ends_with(".lock") { continue; }
        let bytes = std::fs::read(entry.path())?;
        for canary in [TOKEN_A,TOKEN_B,TOKEN_ROTATED,REFRESH] {
            assert!(!bytes.windows(canary.len()).any(|window| window == canary.as_bytes()),"credential appeared outside SecretStore");
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let directory = tempfile::tempdir()?;
    let fixture = Fixture::start().await?;
    let core = Arc::new(Core::open(&directory.path().join("state.db"))?);
    core.put_forge_ca_policy(fixture.origin.ca_policy.as_ref().unwrap(), fixture.pem.as_bytes())?;
    core.put_forge_origin(&fixture.origin)?;
    let secrets = Arc::new(FileStore::new(directory.path().join("secrets.json")));
    let runtime = make_runtime(directory.path(), core.clone(), secrets.clone())?;
    let service = runtime.forge_accounts();
    let cancel = CancellationToken::new();
    let UiCommandResult::Forge(ForgeAccountsResponse::ConnectToken(a)) = runtime.execute(UiCommand::Forge {
        request: ForgeAccountsRequest::ConnectToken { origin: fixture.origin.id.clone(), token: ForgeTokenInput(TOKEN_A.into()), scope: ForgeCredentialScope::ThisMachine },
    }).await? else { panic!("unexpected account command response"); };
    let UiCommandResult::Forge(ForgeAccountsResponse::ConnectToken(b)) = runtime.execute(UiCommand::Forge {
        request: ForgeAccountsRequest::ConnectToken { origin: fixture.origin.id.clone(), token: ForgeTokenInput(TOKEN_B.into()), scope: ForgeCredentialScope::ThisMachine },
    }).await? else { panic!("unexpected account command response"); };
    assert_ne!(a.id,b.id);
    assert_eq!(a.user_id,"101"); assert_eq!(b.user_id,"202");
    let repository = ForgeRepositoryRef { origin:fixture.origin.id.clone(),id:StableRepositoryId::Gitlab {project_id:"17".into()} };
    assert!(service.client_for_repository(&repository).await.is_err());
    service.bind_repository(&repository,&a.id)?;
    let client_a = service.client_for_repository(&repository).await?;
    let client_b = service.client_for_origin(&fixture.origin.id,&b.id).await?;
    client_a.request(ApiRequest::get("check-a"),&cancel).await?;
    client_b.request(ApiRequest::get("check-b"),&cancel).await?;
    assert!(fixture.seen.lock().iter().any(|(path,bearer)|path.ends_with("check-a") && bearer == TOKEN_A));
    assert!(fixture.seen.lock().iter().any(|(path,bearer)|path.ends_with("check-b") && bearer == TOKEN_B));
    println!("PASS runtime scoped-token validation: two native identities, explicit repository binding, isolated bearer headers");
    let UiCommandResult::SourcesLookup(found) = runtime.execute(UiCommand::SourcesLookup {
        origin: fixture.origin.id.clone(), account: a.id.clone(), repository: "group/project".into(),
    }).await? else { panic!("unexpected source command response"); };
    assert_eq!(found.repository, repository);
    assert_eq!(found.actor.account, a.id);
    assert_eq!(found.name_with_owner, "group/project");
    assert_eq!(core.forge_repository(&repository)?.unwrap().path, "group/project");
    println!("PASS source command: native authenticated repository lookup publishes stable identity and explicit actor without CLI discovery");
    let cache = ForgeResourceCache::open(directory.path())?;
    let context_a = client_a.cache_context(&repository).await?;
    let context_b = client_b.cache_context(&repository).await?;
    let resource_a = cache_resource(&context_a); let resource_b = cache_resource(&context_b);
    cache.store_200(&context_a,resource_a.clone(),1000,ForgeValidators::default())?;
    assert!(cache.read(&context_b,&resource_b.handle,true)?.is_none());
    cache.store_200(&context_b,resource_b.clone(),1001,ForgeValidators::default())?;
    let diagnostics = service.diagnostics(&repository,&cancel).await?;
    assert_eq!(diagnostics.access_level,Some(20)); assert_eq!(diagnostics.permissions.get("push"),Some(&false));
    assert_eq!(diagnostics.projects,ForgeAccountCapabilityState::Supported);
    assert!(!diagnostics.limitations.is_empty());
    println!("PASS diagnostics: GitLab reporter level20, push denied, native boards and GraphQL probed, limitations retained");
    fixture.boards_denied.store(true, Ordering::SeqCst);
    let UiCommandResult::Forge(ForgeAccountsResponse::Diagnostics(denied)) = runtime.execute(UiCommand::Forge {
        request: ForgeAccountsRequest::Diagnostics { repository: repository.clone() },
    }).await? else { panic!("unexpected diagnostics command response"); };
    assert!(matches!(denied.projects, ForgeAccountCapabilityState::PermissionDenied { .. }));
    assert_eq!(denied.graphql, ForgeAccountCapabilityState::Supported);
    println!("PASS partial diagnostics command: Projects permission denied independently of available GraphQL");
    service.bind_repository(&repository,&b.id)?;
    assert!(client_a.ensure_current().await.is_err());
    service.bind_repository(&repository,&a.id)?;
    let client_a = service.client_for_repository(&repository).await?;
    let held_client = client_a.clone(); let held_cancel = cancel.clone();
    let held = tokio::spawn(async move { held_client.request(ApiRequest::get("hold"),&held_cancel).await });
    fixture.held(1).await?;
    let logout = service.logout(&a.id).await?;
    assert_eq!(logout.purged_rows,1);
    assert!(tokio::time::timeout(Duration::from_secs(2),held).await??.is_err());
    assert!(client_a.request(ApiRequest::get("must-not-send"),&cancel).await.is_err());
    assert!(service.client_for_repository(&repository).await.is_err());
    assert!(secrets.get(&format!("forge.account.{}",a.id.0))?.is_none());
    assert!(cache.read(&context_a,&resource_a.handle,true).is_err());
    assert!(cache.read(&context_b,&resource_b.handle,true)?.is_some());
    println!("PASS revoke: in-flight read cancelled, next request denied without fallback, owned secret removed, real account cache purge=1 and other actor retained");
    let mut oauth = b.clone(); oauth.method = ForgeAuthMethod::OAuth;
    assert!(core.compare_exchange_forge_account(Some(&b),&oauth)?);
    let key = format!("forge.account.{}",b.id.0);
    secrets.set(&key,&json!({"access":TOKEN_B,"refresh":REFRESH,"expires_ms":1,"grant":"gitlab_pkce","refresh_expires_ms":null,"public_client_id":"fixture-public-app-id","redirect_uri":"http://127.0.0.1:12345/callback","revision":1,"refresh_pending":false}).to_string())?;
    let client = service.client_for_origin(&fixture.origin.id,&b.id).await?;
    let mut requests = tokio::task::JoinSet::new();
    let mut first = None;
    for index in 0..20 {
        let client = client.clone();
        let handle = requests.spawn(async move { client.request(ApiRequest::get("after-renewal"),&CancellationToken::new()).await });
        if index == 0 { first = Some(handle); }
    }
    tokio::time::timeout(Duration::from_secs(5),async {
        while fixture.rotations.load(Ordering::SeqCst) == 0 { tokio::time::sleep(Duration::from_millis(2)).await; }
    }).await?;
    first.unwrap().abort();
    let mut abandoned = 0;
    while let Some(result) = requests.join_next().await {
        match result { Ok(result) => { result?; }, Err(error) if error.is_cancelled() => abandoned += 1, Err(error) => return Err(error.into()) }
    }
    assert_eq!(abandoned,1);
    client.request(ApiRequest::get("after-renewal"),&cancel).await?;
    assert_eq!(fixture.rotations.load(Ordering::SeqCst),1);
    assert_eq!(client.authorization_generation(),b.authorization_generation);
    assert_eq!(fixture.seen.lock().iter().filter(|(path,bearer)|path.ends_with("after-renewal") && bearer == TOKEN_ROTATED).count(),20);
    let introspections = fixture.seen.lock().iter().filter(|(path,bearer)|path == "/oauth/token/info" && bearer == TOKEN_ROTATED).count();
    assert_eq!(introspections,1,"one authenticated introspection must verify the detached renewal");
    println!("PASS renewed grant: authenticated token-info requests={introspections}, exact owner202 and api scope");
    println!("PASS renewal:20 concurrent native callers with1 abandoned, exactly1 detached HTTP refresh,20 authorized responses including replacement caller, durable rotation and unchanged authorization generation");
    let mutation_client = client.clone();
    let mutation = tokio::spawn(async move { mutation_client.request(ApiRequest::mutation(MutationMethod::Post,"hold",Some(b"{}".to_vec())),&CancellationToken::new()).await });
    fixture.held(2).await?;
    let mut changed = fixture.origin.clone(); changed.revision += 1;
    core.put_forge_origin(&changed)?; service.origin_changed(&changed.id);
    assert!(matches!(tokio::time::timeout(Duration::from_secs(2),mutation).await??,Err(ForgeError::UnknownOutcome(_))));
    assert!(client.ensure_current().await.is_err());
    println!("PASS mutation fence: dispatched mutation preserved UnknownOutcome after origin revision cancellation");
    secrets.set(&key,&json!({"access":TOKEN_ROTATED,"refresh":REFRESH,"expires_ms":1,"grant":"gitlab_pkce","refresh_expires_ms":null,"public_client_id":"fixture-public-app-id","redirect_uri":"http://127.0.0.1:12345/callback","revision":2,"refresh_pending":true}).to_string())?;
    drop(service); drop(runtime);
    let restarted = make_runtime(directory.path(),core.clone(),secrets.clone())?;
    let client = restarted.forge_accounts().client_for_origin(&changed.id,&b.id).await?;
    assert!(client.request(ApiRequest::get("must-not-refresh"),&cancel).await.is_err());
    assert_eq!(fixture.rotations.load(Ordering::SeqCst),1);
    let payload = serde_json::to_string(&restarted.forge_accounts().connections()?)?;
    assert!(![TOKEN_A,TOKEN_B,TOKEN_ROTATED,REFRESH].iter().any(|token|payload.contains(token)));
    assert_no_canaries(directory.path())?;
    println!("PASS restart fence: interrupted rotation not replayed; no canaries in SQLite/WAL/cache/metadata/public connection payloads");
    println!("FORGE_ACCOUNTS_RUNTIME_OK: isolated TLS fixture, not live-provider or packaged qualification");
    Ok(())
}
