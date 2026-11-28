#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#![cfg(unix)]

use std::{collections::HashMap, path::{Path, PathBuf}, sync::Arc, time::Duration};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use http::HeaderMap;
use noli_gateway::{AccountStore, accounts::{AccountRecord, AccountState, SecretSyncScope}, auth::{AccessGrant, AuthHeader, CredentialVault, OAuthTokenSet, RejectionCheck, SecretMaterial, SecretRef, VaultError, refresh::CredentialGeneration}, ids::{AccountId, MachineId}, provider::{AccountCtx, Channel, ProviderAdapter, ProviderError, ProviderFamily, native_cli::{NativeAdapter, NativeClientHost, NativeRuntime, NativeRuntimeResolver}, openai::OpenAiAdapter}};
use parking_lot::Mutex;
use tokio::{io::AsyncReadExt, net::TcpListener};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Vault(Mutex<HashMap<SecretRef, (SecretMaterial, CredentialGeneration)>>);
#[async_trait]
impl CredentialVault for Vault {
    async fn get(&self, key: &SecretRef) -> Result<Option<SecretMaterial>, VaultError> { Ok(self.0.lock().get(key).map(|(material,_)| material.clone())) }
    async fn snapshot(&self, key: &SecretRef) -> Result<Option<(SecretMaterial, Option<CredentialGeneration>)>, VaultError> { Ok(self.0.lock().get(key).map(|(material,generation)| (material.clone(),Some(*generation)))) }
    fn cached_generation(&self, key: &SecretRef) -> Option<CredentialGeneration> { self.0.lock().get(key).map(|(_,generation)| *generation) }
    async fn put(&self, key: &SecretRef, material: &SecretMaterial) -> Result<(), VaultError> { self.0.lock().insert(key.clone(), (material.clone(), CredentialGeneration::default())); Ok(()) }
    async fn put_if(&self, key: &SecretRef, material: &SecretMaterial, valid: RejectionCheck) -> Result<bool, VaultError> { if !valid() { return Ok(false); } self.put(key, material).await?; Ok(true) }
    async fn delete(&self, key: &SecretRef) -> Result<(), VaultError> { self.0.lock().remove(key); Ok(()) }
}
struct Runtime(PathBuf);
#[async_trait]
impl NativeRuntimeResolver for Runtime {
    async fn resolve(&self, _: ProviderFamily, cancel: &CancellationToken) -> Result<NativeRuntime, ProviderError> {
        if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
        Ok(NativeRuntime { runtime: self.0.clone(), executable: self.0.clone(), sdk_module: None, retention: None })
    }
    async fn verify(&self, _: ProviderFamily, pinned: &NativeRuntime, cancel: &CancellationToken) -> Result<(), ProviderError> {
        verify_fixture(pinned, &self.0, &self.0, cancel).await
    }
}

async fn verify_fixture(pinned: &NativeRuntime, runtime: &Path, executable: &Path, cancel: &CancellationToken) -> Result<(), ProviderError> {
    if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
    if pinned.runtime != runtime || pinned.executable != executable || pinned.sdk_module.is_some()
        || !tokio::fs::metadata(runtime).await.is_ok_and(|metadata| metadata.is_file())
        || !tokio::fs::metadata(executable).await.is_ok_and(|metadata| metadata.is_file()) {
        return Err(ProviderError::Unsupported("synthetic pinned runtime".into()));
    }
    Ok(())
}

// This is deliberately a synthetic JSONL process, not a substitute for the
// parent's mandatory real official-client qualification. It exercises process
// ownership, admission, private profiles, vault-generation fencing and native
// quota delivery through the real adapter/executor boundary.
struct Fixture {
    _directory: tempfile::TempDir,
    vault: Arc<Vault>,
    host: Arc<NativeClientHost>,
    adapter: Arc<NativeAdapter>,
    paused: TcpListener,
}
impl Fixture {
    async fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let node = std::env::var_os("NOLI_NATIVE_TEST_NODE").map(PathBuf::from).or_else(||
            std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|entry| entry.join("node")).find(|path| path.is_file())))
            .expect("native host behavior tests require Node (or NOLI_NATIVE_TEST_NODE)");
        let node = std::fs::canonicalize(node).unwrap();
        let paused = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let script = directory.path().join("fixture.mjs");
        std::fs::write(&script, format!(r#"
import readline from 'node:readline';
import net from 'node:net';
import {{ spawn }} from 'node:child_process';
import fs from 'node:fs';
process.umask(0o077);
let home, token, cycles=0, allowRefresh=false;
const acknowledgements=new Map();
const reply = (id, result) => process.stdout.write(JSON.stringify({{id,result}})+'\n');
readline.createInterface({{input:process.stdin}}).on('line', async line => {{
 const {{id,method,params}} = JSON.parse(line);
 if(method==='ackDispatch') {{ acknowledgements.get(id)?.(); acknowledgements.delete(id); return; }}
 if (method === 'initialize') {{
   home=params.home; fs.writeFileSync(home+'/environment.json',JSON.stringify(params.env));
   if(process.env.NOLI_FIXTURE_PAUSE_INIT==='1') {{
     const socket=net.connect({port},'127.0.0.1'); await new Promise(resolve=>socket.once('connect',resolve)); socket.write('init\n');
     await new Promise(resolve=>socket.once('data',resolve)); socket.end();
   }}
   reply(id,null);
 }}
 else if (method === 'importCredentials') {{
   allowRefresh=params.allowRefresh===true;
   if (!allowRefresh && (params.data.tokens?.refresh_token != null || params.data.claudeAiOauth?.refreshToken != null)) throw new Error('refresh secret leaked to inference worker');
   token=params.data.tokens?.access_token??params.data.claudeAiOauth.accessToken; fs.writeFileSync(home+'/credential-test','synthetic');
   fs.writeFileSync(home+'/authority.json',JSON.stringify({{allowRefresh}})); reply(id,null);
 }} else if (method === 'discover') {{
   if (token === 'paused') {{
     const socket=net.connect({port},'127.0.0.1');
     await new Promise(resolve=>socket.once('connect',resolve));
     // A descendant inherits this socket: EOF proves the owned process tree
     // was killed, not merely the JSONL leader.
     spawn(process.execPath,['-e','setInterval(()=>{{}},100000)'],{{stdio:['ignore','ignore','ignore',socket]}});
     socket.write('ready');
     return;
   }}
   if(token==='metadata'){{reply(id,{{models:[{{id:'advertised-only',name:'Native Display',contextWindow:123456,maxOutputTokens:6543,efforts:['low','high'],reasoning:true,imageInput:true,metadata:{{defaultReasoningEffort:'low',native:{{description:'Native description',aliases:['alias'],variant_of:'base',default_reasoning_level:'high',max_context_window:234567,prefer_websockets:true,use_responses_lite:false,tool_mode:'code_mode_only',visibility:'list',priority:7,service_tiers:[{{id:'fast',name:'Fast',description:'Native fast tier'}}],available_access_programs:{{cyber:['native-cyber']}},unknown_native_field:'PRIVATE_NATIVE_CANARY'}},nativeControls:{{max_tokens:false,temperature:false,top_p:false,stop:false,service_tier:true}},nativeCapabilities:{{tools:true,parallel_tools:true,unknown_capability:'PRIVATE_CAP_CANARY'}},unknown_account_field:'PRIVATE_ACCOUNT_CANARY'}}}}]}});return;}}
   if(token==='claude-alias'){{reply(id,{{models:[{{id:'native-claude-alias',name:'Native Claude Alias',efforts:['low','high'],reasoning:true,metadata:{{resolvedModel:'claude-haiku-4-5',supportsAdaptiveThinking:true,nativeCapabilities:{{tools:true,parallel_tools:true}},unrecognized:'PRIVATE_ALIAS_CANARY'}}}}]}});return;}}
   reply(id,{{models:[{{id:token,name:home,...(['controls','quota-notifications','preflight-auth'].includes(token)||token.startsWith('auth-')?{{metadata:{{nativeControls:{{max_tokens:token!=='controls'&&token!=='quota-notifications',temperature:false,top_p:false,stop:false,service_tier:true}},nativeCapabilities:{{tools:true,parallel_tools:true,strict_tools:false,structured_output:true,prompt_cache:true}}}}}}:{{}})}}]}});
 }} else if (method === 'infer') {{
   if(token==='preflight-auth') {{ process.stdout.write(JSON.stringify({{id,error:{{code:'refresh_required',class:'auth',status:401}}}})+'\n'); return; }}
   const ack=new Promise(resolve=>acknowledgements.set(id,resolve));
   process.stdout.write(JSON.stringify({{id,event:{{type:'input_status',id:params.id,status:'dispatched'}}}})+'\n');
   await ack;
   if(['quota-reject','auth-reject','auth-ambiguous','ambiguous'].includes(token)||token.startsWith('auth-reject-permanent')) {{
     if(!['ambiguous','auth-ambiguous'].includes(token)) process.stdout.write(JSON.stringify({{id,event:{{type:'input_status',id:params.id,status:'rejected'}}}})+'\n');
     process.stdout.write(JSON.stringify({{id,error:token==='quota-reject'?{{code:'native_quota',class:'quota',status:429}}:token.startsWith('auth-')?{{code:'refresh_required',class:'auth',status:401}}:{{code:'native_client_failed',class:'transient',status:503}}}})+'\n'); return;
   }}
   if(Array.isArray(params.body.messages)) {{
     const send=data=>process.stdout.write(JSON.stringify({{id,event:{{type:'sse',id:params.id,data:'event: '+data.type+'\ndata: '+JSON.stringify(data)+'\n\n'}}}})+'\n');
     send({{type:'message_start',message:{{id:'msg-fixture',type:'message',role:'assistant',model:params.model,content:[],usage:{{input_tokens:10,output_tokens:0}}}}}});
     if(token==='auth-after-output') {{process.stdout.write(JSON.stringify({{id,error:{{code:'refresh_required',class:'auth',status:401}}}})+'\n');return;}}
     send({{type:'content_block_start',index:0,content_block:{{type:'text',text:''}}}});
     send({{type:'content_block_delta',index:0,delta:{{type:'text_delta',text:'NATIVE_RECOVERED'}}}});
     send({{type:'content_block_stop',index:0}});
     send({{type:'message_delta',delta:{{stop_reason:'end_turn',stop_sequence:null}},usage:{{output_tokens:2}}}});
     send({{type:'message_stop'}});
     process.stdout.write(JSON.stringify({{id,event:{{type:'complete',id:params.id}}}})+'\n');reply(id,null);return;
   }}
   if(token==='quota-notifications') {{
     const quota=data=>process.stdout.write(JSON.stringify({{id,event:{{type:'quota',data}}}})+'\n');
     quota({{rateLimits:{{limitId:'pool-a',normalModelSlug:'gpt-6.1-sol',primary:{{usedPercent:100,windowDurationMins:300,resetsAt:4102444800}}}}}});
     quota({{rateLimits:{{limitId:'pool-b',normalModelSlug:'gpt-6-astra',primary:{{usedPercent:15,windowDurationMins:300,resetsAt:4102444900}},secondary:{{usedPercent:40,windowDurationMins:10080,resetsAt:4102445000}}}}}});
     quota({{rateLimits:{{limitId:'pool-a',normalModelSlug:null,primary:null,secondary:null,credits:null,planType:null}}}});
     quota({{rateLimits:{{limitId:'pool-b',normalModelSlug:'gpt-6-astra',primary:{{usedPercent:35,windowDurationMins:300,resetsAt:4102444900}}}}}});
     quota({{rateLimits:{{}}}});
   }}
   const event={{type:'response.completed',response:{{id:'resp-fixture',model:params.model,status:'completed',output:[],usage:{{input_tokens:10,output_tokens:2}},metadata:{{home,cycles:++cycles,input:params.body.input}}}}}};
   const started={{type:'response.created',response:{{...event.response,status:'in_progress',usage:null}}}};
   process.stdout.write(JSON.stringify({{id,event:{{type:'sse',id:params.id,data:'event: response.created\ndata: '+JSON.stringify(started)+'\n\n'}}}})+'\n');
   process.stdout.write(JSON.stringify({{id,event:{{type:'sse',id:params.id,data:'event: response.completed\ndata: '+JSON.stringify(event)+'\n\n'}}}})+'\n');
   process.stdout.write(JSON.stringify({{id,event:{{type:'complete',id:params.id}}}})+'\n');
   reply(id,null);
 }} else if(method==='refresh') {{
   if(!allowRefresh) throw new Error('missing refresh authority');
   const socket=net.connect({port},'127.0.0.1'); await new Promise(resolve=>socket.once('connect',resolve));
   socket.write(JSON.stringify({{home,env:process.env}})+'\n');
   socket.once('data',()=>{{ token='rotated-synthetic'; process.stdout.write(JSON.stringify({{id,result:null,credentials:{{format:'claude-code',data:{{claudeAiOauth:{{accessToken:token,refreshToken:'rotated-refresh',expiresAt:4102444800000}}}}}}}})+'\n'); socket.end(); }});
 }} else if(method==='credentials') {{
   reply(id,{{format:'claude-code',data:{{claudeAiOauth:{{accessToken:token,refreshToken:'rotated-refresh',expiresAt:4102444800000}}}}}});
 }} else {{ reply(id,null); }}
}});
"#, port=paused.local_addr().unwrap().port())).unwrap();
        let runtime = directory.path().join("runtime");
        fn quote(path: &Path) -> String { format!("'{}'",path.to_str().unwrap().replace('\'', "'\\''")) }
        std::fs::write(&runtime, format!("#!/bin/sh\nexec {} {}\n", quote(&node), quote(&script))).unwrap();
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        let vault = Arc::new(Vault::default());
        let host = Arc::new(NativeClientHost::new(directory.path().join("profiles"), Arc::new(Runtime(runtime)), vault.clone()));
        let adapter = Arc::new(NativeAdapter::new(Arc::new(OpenAiAdapter::new().unwrap()), host.clone()));
        Self { _directory:directory, vault, host, adapter, paused }
    }
    async fn account(&self, id: &str, token: &str) -> AccountCtx {
        let id = AccountId::new(id);
        let secret = SecretRef::for_account(&id);
        let tokens = OAuthTokenSet { access:token.to_owned().into(), refresh:Some("synthetic-refresh".to_owned().into()), id_token:None, expires_ms:i64::MAX, scopes:Default::default(), extra:Default::default() };
        self.vault.put(&secret, &SecretMaterial::OAuth(tokens)).await.unwrap();
        let access = AccessGrant { header:AuthHeader::Bearer(token.to_owned().into()), expires_ms:Some(i64::MAX), generation:self.vault.cached_generation(&secret).unwrap(), scopes:Default::default() };
        AccountCtx { record:AccountRecord { id, family:ProviderFamily::OpenAi, channel:Channel::Subscription, label:"fixture".into(), plan:None, secret, state:AccountState::Ready, origin:MachineId::new("fixture"), sync:SecretSyncScope::ThisMachine, created_ms:0, updated_ms:0 }, access, proxy:None, headers:HeaderMap::new() }
    }
}

#[tokio::test]
async fn private_profiles_are_account_isolated_and_reused_without_idle_work() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new().await;
    let first = fixture.account("first", "first-model").await;
    let second = fixture.account("second", "second-model").await;
    let cancel = CancellationToken::new();
    let a = fixture.adapter.discover(&first, &cancel).await.unwrap();
    let b = fixture.adapter.discover(&second, &cancel).await.unwrap();
    assert_eq!(a[0].id, "first-model");
    assert_eq!(b[0].id, "second-model");
    assert_ne!(a[0].display_name, b[0].display_name);
    let home = Path::new(a[0].display_name.as_ref().unwrap());
    assert_eq!(std::fs::metadata(home).unwrap().permissions().mode() & 0o777,0o700);
    assert_eq!(std::fs::metadata(home.join("credential-test")).unwrap().permissions().mode() & 0o777,0o600);
    let again = fixture.adapter.discover(&first, &cancel).await.unwrap();
    assert_eq!(a, again);
    assert!(a[0].capabilities.is_none(), "no fabricated capabilities");
}

#[tokio::test]
async fn cancelled_paused_worker_does_not_block_another_account_or_leave_descendants() {
    let fixture = Fixture::new().await;
    let paused = fixture.account("paused", "paused").await;
    let fast = fixture.account("fast", "fast-model").await;
    let cancel = CancellationToken::new();
    let task = { let adapter = fixture.adapter.clone(); let cancel=cancel.clone(); tokio::spawn(async move { adapter.discover(&paused,&cancel).await }) };
    let (mut socket,_) = tokio::time::timeout(Duration::from_secs(5),fixture.paused.accept()).await.unwrap().unwrap();
    let mut ready=[0;5];
    socket.read_exact(&mut ready).await.unwrap();
    let models = tokio::time::timeout(Duration::from_secs(2), fixture.adapter.discover(&fast,&CancellationToken::new())).await.unwrap().unwrap();
    assert_eq!(models[0].id,"fast-model");
    cancel.cancel();
    assert!(matches!(tokio::time::timeout(Duration::from_secs(2),task).await.unwrap().unwrap(),Err(ProviderError::Cancelled)));
    let mut byte=[0];
    assert_eq!(tokio::time::timeout(Duration::from_secs(2),socket.read(&mut byte)).await.unwrap().unwrap(),0);
    assert!(fixture.adapter.discover(&fast,&CancellationToken::new()).await.is_ok());
}

#[tokio::test]
async fn stale_generation_and_stale_bearer_are_rejected_before_worker_use() {
    let fixture=Fixture::new().await;
    let original=fixture.account("account","original-model").await;
    fixture.adapter.discover(&original,&CancellationToken::new()).await.unwrap();
    let replacement=fixture.account("account","replacement-model").await;
    assert!(matches!(fixture.adapter.discover(&original,&CancellationToken::new()).await,Err(ProviderError::Auth(_))));
    let models=fixture.adapter.discover(&replacement,&CancellationToken::new()).await.unwrap();
    assert_eq!(models[0].id,"replacement-model");
    let mut wrong_generation=replacement.clone();
    wrong_generation.access.generation=CredentialGeneration::default();
    assert!(matches!(fixture.adapter.discover(&wrong_generation,&CancellationToken::new()).await,Err(ProviderError::Auth(_))));
    fixture.host.invalidate(&replacement.record.id);
}

#[tokio::test]
async fn unsupported_native_controls_never_fall_back_to_metered_discovery() {
    let fixture=Fixture::new().await;
    let mut account=fixture.account("account","native-model").await;
    account.headers.insert("x-custom",http::HeaderValue::from_static("private"));
    assert!(matches!(fixture.adapter.discover(&account,&CancellationToken::new()).await,Err(ProviderError::Unsupported(_))));
    account.headers.clear();
    account.proxy=Some(noli_gateway::provider::ProxySpec::Url("socks5://127.0.0.1:9".parse().unwrap()));
    assert!(matches!(fixture.adapter.discover(&account,&CancellationToken::new()).await,Err(ProviderError::Unsupported(_))));
    account.proxy=None;
    assert!(matches!(fixture.host.quota(&account,&CancellationToken::new()).await,Err(ProviderError::Unsupported(_))));
}

fn attempt(account: &AccountCtx, session: &str, purpose: noli_gateway::provider::native_cli::RequestPurpose) -> noli_gateway::provider::AttemptCtx {
    use noli_gateway::{ids::{AttemptId, RequestId}, provider::{AttemptCtx, AttemptTimeouts, UpstreamOperation, native_cli::RequestContext}};
    let deadline=tokio::time::Instant::now()+Duration::from_secs(5);
    AttemptCtx { request:RequestId::generate(), attempt:AttemptId::generate(), operation:UpstreamOperation::Generate,
        account:account.clone(), access:account.access.clone(), upstream_model:"native-model".into(), proxy:None,
        extra_headers:HeaderMap::new(), timeouts:AttemptTimeouts{first_event:deadline,total:Some(deadline)}, progress:Default::default(),
        stream:true,native_tools:Default::default(),client_frames:None,session:None,caller:None,
        native:Some(RequestContext { omit_omp_session_metadata: false, session:session.into(),purpose,omit_omp_cache_key:false }),input_accepted:Arc::new(std::sync::atomic::AtomicBool::new(false)) }
}

async fn infer(fixture: &Fixture, account: &AccountCtx, session: &str, purpose: noli_gateway::provider::native_cli::RequestPurpose, input: Value) -> Value {
    use noli_gateway::{canonical::{StreamEvent,WireProtocol},provider::{PassthroughRewrite,UpstreamBody}};
    let context=attempt(account,session,purpose);
    let progress=context.progress.clone();
    let accepted=context.input_accepted.clone();
    let mut response=fixture.adapter.send(context,UpstreamBody::Passthrough{protocol:WireProtocol::OpenAiResponses,
        bytes:serde_json::to_vec(&json!({"model":"native-model","input":input,"stream":true})).unwrap().into(),rewrite:PassthroughRewrite::default()},CancellationToken::new()).await.unwrap();
    let mut raw=Vec::new();
    let mut usage=false;
    while let Some(chunk)=response.body.next().await {
        let chunk=chunk.unwrap();
        usage |= chunk.events.iter().any(|event| matches!(event,StreamEvent::Usage(_)));
        raw.extend_from_slice(&chunk.raw);
    }
    assert!(accepted.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(progress.dispatch_count(),1);
    assert!(usage,"native decoder retains usage");
    let raw=std::str::from_utf8(&raw).unwrap();
    let event:Value=serde_json::from_str(raw.lines().find_map(|line|line.strip_prefix("data: ")).unwrap()).unwrap();
    event["response"]["metadata"].clone()
}

#[tokio::test]
async fn authenticated_sessions_and_subagents_retain_only_their_own_history_cycles() {
    use noli_gateway::provider::native_cli::RequestPurpose;
    let fixture=Fixture::new().await;
    let account=fixture.account("account","native-model").await;
    let first=infer(&fixture,&account,"first",RequestPurpose::Main,json!([{"role":"user","content":"one"}])).await;
    let history=json!([{"role":"user","content":"one"},{"type":"function_call","call_id":"call-exact","name":"lookup","arguments":"{}"},{"type":"function_call_output","call_id":"call-exact","output":"exact tool result"}]);
    let next=infer(&fixture,&account,"first",RequestPurpose::Main,history.clone()).await;
    let other=infer(&fixture,&account,"second",RequestPurpose::Main,json!([])).await;
    let child=infer(&fixture,&account,"first",RequestPurpose::Subagent,json!([])).await;
    let child_next=infer(&fixture,&account,"first",RequestPurpose::Subagent,history.clone()).await;
    assert_eq!(first["home"],next["home"]);
    assert_eq!(next["cycles"],2);
    assert_eq!(next["input"],history);
    assert_ne!(first["home"],other["home"]);
    assert_ne!(first["home"],child["home"]);
    assert_eq!(child["home"],child_next["home"]);
    assert_eq!(child_next["cycles"],2);
}

#[tokio::test]
async fn discovery_exposes_observed_native_controls_without_optional_defaults() {
    let fixture=Fixture::new().await;
    let account=fixture.account("account","controls").await;
    let models=fixture.adapter.discover(&account,&CancellationToken::new()).await.unwrap();
    let caps=models[0].capabilities.as_ref().unwrap();
    let controls=caps.controls.unwrap();
    assert!(!controls.max_tokens && !controls.temperature && !controls.top_p && !controls.stop);
    assert!(controls.service_tier && caps.tools && caps.parallel_tools && caps.structured_output);
    assert_eq!(caps.strict_tools,Some(false));
}

#[tokio::test]
async fn unknown_native_ciphertext_is_rejected_before_owned_input_dispatch() {
    use noli_gateway::{canonical::WireProtocol,provider::{PassthroughRewrite,UpstreamBody,native_cli::RequestPurpose}};
    let fixture=Fixture::new().await;
    let account=fixture.account("account","native-model").await;
    let context=attempt(&account,"first",RequestPurpose::Main);
    let accepted=context.input_accepted.clone();
    let progress=context.progress.clone();
    let body=json!({"model":"native-model","stream":true,"input":[{"type":"reasoning","id":"rs-unobserved","encrypted_content":"unobserved-ciphertext"},{"role":"user","content":"continue"}]});
    let result=fixture.adapter.send(context,UpstreamBody::Passthrough{protocol:WireProtocol::OpenAiResponses,
        bytes:serde_json::to_vec(&body).unwrap().into(),rewrite:PassthroughRewrite::default()},CancellationToken::new()).await;
    assert!(matches!(result,Err(ProviderError::Unsupported(_))));
    assert!(!accepted.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(progress.dispatch_count(),0);
}

#[tokio::test]
async fn discovery_retains_safe_native_metadata_without_leaking_unknown_fields() {
    let fixture=Fixture::new().await;
    let account=fixture.account("metadata-account","metadata").await;
    let models=fixture.adapter.discover(&account,&CancellationToken::new()).await.unwrap();
    assert_eq!(models.len(),1);
    assert_eq!(models[0].id,"advertised-only");
    let caps=models[0].capabilities.as_ref().unwrap();
    assert_eq!(caps.context_window,Some(123456));
    assert_eq!(caps.max_output_tokens,Some(6543));
    let metadata=caps.metadata.as_ref().unwrap();
    assert_eq!(metadata.description.as_deref(),Some("Native description"));
    assert_eq!(metadata.aliases.as_ref().unwrap(),&["alias"]);
    assert_eq!(metadata.variant_of.as_deref(),Some("base"));
    assert_eq!(metadata.default_effort,Some("high".parse().unwrap()));
    assert_eq!(metadata.max_context_window,Some(234567));
    assert_eq!(metadata.prefer_websockets,Some(true));
    assert_eq!(metadata.use_responses_lite,Some(false));
    assert_eq!(metadata.tool_mode.as_deref(),Some("code_mode_only"));
    assert_eq!(metadata.visibility.as_deref(),Some("list"));
    assert_eq!(metadata.priority,Some(7));
    assert_eq!(metadata.service_tiers.as_ref().unwrap()[0].id,"fast");
    assert_eq!(metadata.cyber_programs.as_ref().unwrap(),&["native-cyber"]);
    noli_gateway::catalog::resolve::validate_capabilities(caps).unwrap();
    let db=Arc::new(noli_gateway::ledger::store::GatewayStore::open(fixture._directory.path().join("catalog.db")).unwrap());
    db.upsert(account.record.clone()).unwrap();
    db.save_catalog_snapshot(&account.record.id,1000,Some(models.clone())).unwrap();
    let store=noli_gateway::catalog::CatalogStore::new(db);
    store.register(fixture.adapter.clone()).unwrap();
    let snapshot=store.snapshot(1001).unwrap();
    assert_eq!(snapshot.models().len(),1,"invalid native metadata must not silently hide the account model");
    let scope=noli_gateway::caller::TokenScope{models:None,budget_usd_micros:None,expires_ms:i64::MAX};
    let projection=snapshot.projection(&scope,1001).unwrap();
    assert_eq!(projection.providers["noli-codex"].models[0].id,"advertised-only");
    assert_eq!(projection.providers["noli-codex"].api,"openai-responses");
    assert_eq!(projection.providers["noli-codex"].native_metadata["advertised-only"].tool_mode.as_deref(),Some("code_mode_only"));
    let public=serde_json::to_string(&models).unwrap();
    for private in ["PRIVATE_NATIVE_CANARY","PRIVATE_CAP_CANARY","PRIVATE_ACCOUNT_CANARY","unknown_native_field","unknown_capability"] { assert!(!public.contains(private)); }
}

#[tokio::test]
async fn claude_alias_uses_resolved_feed_facts_without_adding_unadvertised_models() {
    let fixture=Fixture::new().await;
    let mut account=fixture.account("claude-account","claude-alias").await;
    account.record.family=ProviderFamily::Anthropic;
    let adapter=NativeAdapter::new(Arc::new(noli_gateway::provider::anthropic::AnthropicAdapter::new().unwrap()),fixture.host.clone());
    let models=adapter.discover(&account,&CancellationToken::new()).await.unwrap();
    assert_eq!(models.len(),1);
    assert_eq!(models[0].id,"native-claude-alias");
    let baseline=noli_gateway::provider::anthropic::models::current();
    let expected=baseline.model("claude-haiku-4-5").unwrap().capabilities();
    let caps=models[0].capabilities.as_ref().unwrap();
    assert_eq!(caps.context_window,expected.context_window);
    assert_eq!(caps.max_output_tokens,expected.max_output_tokens);
    assert_eq!(caps.efforts,vec!["low".parse().unwrap(),"high".parse().unwrap()]);
    let mapping=caps.effort_mapping.as_ref().unwrap();
    assert_eq!(mapping.levels.len(),2);
    assert!(mapping.budget_range.is_none());
    assert!(!serde_json::to_string(&models).unwrap().contains("PRIVATE_ALIAS_CANARY"));
}

#[tokio::test]
async fn completed_sessions_are_evicted_under_pressure_without_interrupting_active_work() {
    use noli_gateway::provider::native_cli::RequestPurpose;
    let fixture=Fixture::new().await;
    let paused=fixture.account("active","paused").await;
    let cancel=CancellationToken::new();
    let task={let adapter=fixture.adapter.clone();let cancel=cancel.clone();tokio::spawn(async move{adapter.discover(&paused,&cancel).await})};
    let (mut socket,_)=tokio::time::timeout(Duration::from_secs(5),fixture.paused.accept()).await.unwrap().unwrap();
    socket.read_exact(&mut [0;5]).await.unwrap();
    let account=fixture.account("sessions","native-model").await;
    for index in 0..70 {
        let result=infer(&fixture,&account,&format!("sequential-{index}"),RequestPurpose::Main,json!([])).await;
        assert_eq!(result["cycles"],1);
    }
    // A retained active actor is not an eviction candidate even while every
    // completed session is different and the bounded worker map is full.
    let mut byte=[0];
    assert!(tokio::time::timeout(Duration::from_millis(30),socket.read(&mut byte)).await.is_err());
    assert!(!task.is_finished());
    cancel.cancel();
    assert!(matches!(task.await.unwrap(),Err(ProviderError::Cancelled)));
    assert_eq!(tokio::time::timeout(Duration::from_secs(2),socket.read(&mut byte)).await.unwrap().unwrap(),0);
}

#[tokio::test]
async fn only_native_dispatch_acknowledgement_fences_ambiguous_delivery() {
    use noli_gateway::{canonical::WireProtocol,provider::{PassthroughRewrite,UpstreamBody,native_cli::RequestPurpose}};
    let fixture=Fixture::new().await;
    for (token,accepted,dispatches) in [("preflight-auth",false,0),("auth-reject",false,1),("quota-reject",false,1),("ambiguous",true,1)] {
        let account=fixture.account(token,token).await;
        let context=attempt(&account,token,RequestPurpose::Main);
        let observed=context.input_accepted.clone();
        let progress=context.progress.clone();
        let result=fixture.adapter.send(context,UpstreamBody::Passthrough{protocol:WireProtocol::OpenAiResponses,
            bytes:serde_json::to_vec(&json!({"model":"native-model","input":[],"stream":true})).unwrap().into(),rewrite:PassthroughRewrite::default()},CancellationToken::new()).await;
        assert!(result.is_err(),"{token}");
        assert_eq!(observed.load(std::sync::atomic::Ordering::Acquire),accepted,"{token}");
        assert_eq!(progress.dispatch_count(),dispatches,"{token}");
    }
}

struct GatedRuntime {
    runtime: PathBuf,
    entered: tokio::sync::Notify,
    release: tokio::sync::Semaphore,
}
#[async_trait]
impl NativeRuntimeResolver for GatedRuntime {
    async fn resolve(&self,_:ProviderFamily,cancel:&CancellationToken)->Result<NativeRuntime,ProviderError>{
        self.entered.notify_one();
        tokio::select!{biased;_=cancel.cancelled()=>return Err(ProviderError::Cancelled),permit=self.release.acquire()=>{permit.map_err(|_|ProviderError::Cancelled)?.forget();}}
        Ok(NativeRuntime{runtime:self.runtime.clone(),executable:self.runtime.clone(),sdk_module:None,retention:None})
    }
    async fn verify(&self, _: ProviderFamily, pinned: &NativeRuntime, cancel: &CancellationToken) -> Result<(), ProviderError> {
        verify_fixture(pinned, &self.runtime, &self.runtime, cancel).await
    }
}

#[tokio::test]
async fn refresh_checks_live_authority_after_runtime_and_initialization_waits() {
    use noli_gateway::auth::native::{NativeCredentialClient,NativeRefreshContext,OAuthError};
    use std::sync::atomic::{AtomicBool,Ordering};
    use tokio::io::{AsyncBufReadExt,AsyncWriteExt,BufReader};
    use std::os::unix::fs::PermissionsExt;
    for pause_initialize in [false,true] {
        let fixture=Fixture::new().await;
        let mut account=fixture.account("refresh","native-model").await;
        account.record.family=ProviderFamily::Anthropic;
        let SecretMaterial::OAuth(tokens)=fixture.vault.get(&account.record.secret).await.unwrap().unwrap() else{panic!("OAuth fixture");};
        let runtime=fixture._directory.path().join("runtime");
        let gated=Arc::new(GatedRuntime{runtime:runtime.clone(),entered:tokio::sync::Notify::new(),release:tokio::sync::Semaphore::new(0)});
        let resolver:Arc<dyn NativeRuntimeResolver>=if pause_initialize {
            let wrapper=fixture._directory.path().join("pause-init-runtime");
            std::fs::write(&wrapper,format!("#!/bin/sh\nNOLI_FIXTURE_PAUSE_INIT=1 exec '{}'\n",runtime.display())).unwrap();
            std::fs::set_permissions(&wrapper,std::fs::Permissions::from_mode(0o700)).unwrap();
            Arc::new(Runtime(wrapper))
        }else{gated.clone()};
        let host=Arc::new(NativeClientHost::new(fixture._directory.path().join("fenced-profiles"),resolver,fixture.vault.clone()));
        let valid=Arc::new(AtomicBool::new(true));
        let context=NativeRefreshContext{proxy:None,valid:{let valid=valid.clone();Arc::new(move||valid.load(Ordering::Acquire))}};
        let task=tokio::spawn(async move{host.refresh(&account.record,&tokens,true,context,&CancellationToken::new()).await});
        if pause_initialize {
            let (socket,_)=tokio::time::timeout(Duration::from_secs(5),fixture.paused.accept()).await.unwrap().unwrap();
            let mut socket=BufReader::new(socket);
            let mut ready=String::new();socket.read_line(&mut ready).await.unwrap();assert_eq!(ready,"init\n");
            valid.store(false,Ordering::Release);
            socket.get_mut().write_all(b"continue").await.unwrap();
        }else{
            tokio::time::timeout(Duration::from_secs(5),gated.entered.notified()).await.unwrap();
            valid.store(false,Ordering::Release);
            gated.release.add_permits(1);
        }
        assert!(matches!(tokio::time::timeout(Duration::from_secs(5),task).await.unwrap().unwrap(),Err(OAuthError::Cancelled)));
        assert!(tokio::time::timeout(Duration::from_millis(30),fixture.paused.accept()).await.is_err(),"withdrawn authority reached provider refresh");
    }
}

#[tokio::test]
async fn refresh_uses_inference_proxy_and_finishes_dispatched_rotation_after_waiter_loss() {
    use noli_gateway::{auth::native::{NativeCredentialClient,NativeRefreshContext},provider::ProxySpec};
    use std::sync::atomic::{AtomicBool,Ordering};
    use tokio::io::{AsyncBufReadExt,AsyncWriteExt,BufReader};
    let fixture=Fixture::new().await;
    let mut account=fixture.account("proxy","proxy-model").await;
    let proxy=ProxySpec::Url("http://127.0.0.1:8123".parse().unwrap());
    account.proxy=Some(proxy.clone());
    let models=fixture.adapter.discover(&account,&CancellationToken::new()).await.unwrap();
    let inference:Value=serde_json::from_slice(&std::fs::read(Path::new(models[0].display_name.as_ref().unwrap()).join("environment.json")).unwrap()).unwrap();
    account.record.family=ProviderFamily::Anthropic;
    let SecretMaterial::OAuth(tokens)=fixture.vault.get(&account.record.secret).await.unwrap().unwrap() else{panic!("OAuth fixture");};
    let valid=Arc::new(AtomicBool::new(true));
    let context=NativeRefreshContext{proxy:Some(proxy),valid:{let valid=valid.clone();Arc::new(move||valid.load(Ordering::Acquire))}};
    let host=fixture.host.clone();
    let task=tokio::spawn(async move{host.refresh(&account.record,&tokens,true,context,&CancellationToken::new()).await});
    let (socket,_)=tokio::time::timeout(Duration::from_secs(5),fixture.paused.accept()).await.unwrap().unwrap();
    let mut socket=BufReader::new(socket);
    let mut line=String::new();socket.read_line(&mut line).await.unwrap();
    let renewal:Value=serde_json::from_str(&line).unwrap();
    for key in ["HTTP_PROXY","HTTPS_PROXY"] { assert_eq!(renewal["env"][key],inference[key]);assert_eq!(inference[key],"http://127.0.0.1:8123/"); }
    for key in ["ALL_PROXY","all_proxy","http_proxy","https_proxy","NO_PROXY","no_proxy"]{assert!(renewal["env"].get(key).is_none(),"ambient proxy {key} inherited");}
    // Receipt here proves dispatch. Loss of waiters must not discard rotated
    // refresh credentials after the provider may already have consumed them.
    valid.store(false,Ordering::Release);
    socket.get_mut().write_all(b"finish").await.unwrap();
    let fresh=tokio::time::timeout(Duration::from_secs(5),task).await.unwrap().unwrap().unwrap();
    assert_eq!(fresh.access.as_str(),"rotated-synthetic");
    assert_eq!(fresh.refresh.as_deref().map(String::as_str),Some("rotated-refresh"));
}

struct InstalledRuntime { node:PathBuf, executable:PathBuf }
#[async_trait]
impl NativeRuntimeResolver for InstalledRuntime {
    async fn resolve(&self,_:ProviderFamily,_:&CancellationToken)->Result<NativeRuntime,ProviderError>{
        Ok(NativeRuntime{runtime:self.node.clone(),executable:self.executable.clone(),sdk_module:None,retention:None})
    }
    async fn verify(&self, _: ProviderFamily, pinned: &NativeRuntime, cancel: &CancellationToken) -> Result<(), ProviderError> {
        verify_fixture(pinned, &self.node, &self.executable, cancel).await
    }
}

#[tokio::test]
async fn actual_codex_module_cancellation_kills_app_server_and_eof_resistant_descendant() {
    use std::os::unix::fs::PermissionsExt;
    let fixture=Fixture::new().await;
    let mut account=fixture.account("codex-tree","synthetic-access").await;
    let SecretMaterial::OAuth(mut tokens)=fixture.vault.get(&account.record.secret).await.unwrap().unwrap() else{panic!("OAuth fixture");};
    tokens.extra.insert("account_id".into(),"synthetic-codex-account".into());
    fixture.vault.put(&account.record.secret,&SecretMaterial::OAuth(tokens)).await.unwrap();
    account.access.generation=fixture.vault.cached_generation(&account.record.secret).unwrap();
    let node=std::env::var_os("NOLI_NATIVE_TEST_NODE").map(PathBuf::from).or_else(||std::env::var_os("PATH").and_then(|path|std::env::split_paths(&path).map(|entry|entry.join("node")).find(|path|path.is_file()))).unwrap();
    let node=std::fs::canonicalize(node).unwrap();
    let script=fixture._directory.path().join("app-server.mjs");
    let methods=["thread/start","thread/inject_items","turn/start","turn/interrupt","thread/unsubscribe","model/list","account/read","account/login/start","account/login/cancel","account/rateLimits/read","item/tool/call","account/chatgptAuthTokens/refresh","rawResponseItem/completed","rawResponse/completed"];
    let schema=json!({"enum":methods,"properties":{"experimentalRawEvents":{},"dynamicTools":{},"responseId":{},"usage":{},"encrypted_content":{},"chatgptAuthTokens":{},"allowProviderModelFallback":{}}});
    std::fs::write(&script,format!(r#"
import fs from 'node:fs';import net from 'node:net';import {{spawn}} from 'node:child_process';
if(process.argv.includes('generate-json-schema')){{fs.writeFileSync(process.argv[process.argv.indexOf('--out')+1]+'/codex_app_server_protocol.schemas.json',JSON.stringify({schema}));process.exit(0);}}
if(process.argv.includes('generate-ts')){{const out=process.argv[process.argv.indexOf('--out')+1];fs.mkdirSync(out+'/v2',{{recursive:true}});fs.writeFileSync(out+'/ServerNotification.ts',['rawResponseItem/completed','rawResponse/completed','item/started','item/completed','item/agentMessage/delta','item/reasoning/summaryTextDelta','item/reasoning/textDelta','item/reasoning/summaryPartAdded'].map(method=>'{{ "method": "'+method+'" }}').join(' | '));fs.writeFileSync(out+'/v2/RawResponseCompletedNotification.ts','type RawResponseCompletedNotification = {{ responseId: string; usage: unknown }}');fs.writeFileSync(out+'/ResponseItem.ts','type ResponseItem = {{ encrypted_content: string }}');process.exit(0);}}
const socket=net.connect({port},'127.0.0.1');
socket.once('connect',()=>{{spawn(process.execPath,['-e',"process.on('SIGTERM',()=>{{}});setInterval(()=>{{}},100000)"],{{stdio:['ignore','ignore','ignore',socket]}});socket.write('ready');}});
process.on('SIGTERM',()=>{{}});process.stdin.resume();process.stdin.on('end',()=>{{}});setInterval(()=>{{}},100000);
"#,schema=schema,port=fixture.paused.local_addr().unwrap().port())).unwrap();
    let executable=fixture._directory.path().join("codex");
    std::fs::write(&executable,format!("#!/bin/sh\nexec '{}' '{}' \"$@\"\n",node.display(),script.display())).unwrap();
    std::fs::set_permissions(&executable,std::fs::Permissions::from_mode(0o700)).unwrap();
    let host=Arc::new(NativeClientHost::new(fixture._directory.path().join("real-module-profiles"),Arc::new(InstalledRuntime{node,executable}),fixture.vault.clone()));
    let cancel=CancellationToken::new();
    let task={let cancel=cancel.clone();tokio::spawn(async move{host.quota(&account,&cancel).await})};
    let (mut socket,_)=tokio::time::timeout(Duration::from_secs(5),fixture.paused.accept()).await.unwrap().unwrap();
    socket.read_exact(&mut [0;5]).await.unwrap();
    cancel.cancel();
    assert!(matches!(tokio::time::timeout(Duration::from_secs(2),task).await.unwrap().unwrap(),Err(ProviderError::Cancelled)));
    let mut byte=[0];
    assert_eq!(tokio::time::timeout(Duration::from_secs(2),socket.read(&mut byte)).await.unwrap().unwrap(),0,"Codex or descendant escaped Rust's process group");
}

#[tokio::test]
async fn native_executor_retains_scoped_quota_updates_without_extra_attempts_or_usage() {
    use std::collections::BTreeMap;
    use noli_gateway::{
        auth::{AccessProvider, AuthError},
        caller::{CallerIdentity, CallerKind, TokenScope},
        canonical::{GatewayError, StreamEvent, WireProtocol},
        catalog::CatalogStore,
        exec::{ClientChunk, ClientOperation, ClientRequest, ClientTransport, ExecutionSnapshot, ExecutionSource, Executor, GatewayExecutor},
        ids::AttemptId,
        ledger::store::GatewayStore,
        policy::{RoutingPolicy, project_router::RouterConfig},
        provider::{ProviderRegistry, native_cli::{RequestContext, RequestPurpose}},
        quota::{QuotaReader, native},
        router::{PolicyRouter, SystemClock, cooldown::SqliteRoutingState},
        store::StoreError,
    };
    struct Source(ExecutionSnapshot);
    #[async_trait]
    impl ExecutionSource for Source {
        async fn snapshot(&self) -> Result<ExecutionSnapshot, GatewayError> { Ok(self.0.clone()) }
        async fn debit(&self, _: &Arc<CallerIdentity>, _: &AttemptId) -> Result<(), GatewayError> { Ok(()) }
    }
    struct Access(AccountCtx);
    #[async_trait]
    impl AccessProvider for Access {
        async fn access(&self, id: &AccountId) -> Result<AccessGrant, AuthError> {
            assert_eq!(id, &self.0.record.id, "only the selected account may dispatch");
            Ok(self.0.access.clone())
        }
        fn current_generation(&self, _: &AccountId) -> Option<CredentialGeneration> { Some(self.0.access.generation) }
        fn persistent_generation(&self, _: &AccountId) -> Option<CredentialGeneration> { Some(self.0.access.generation) }
        fn invalidate(&self, _: &AccountId) {}
    }
    let fixture = Fixture::new().await;
    let account = fixture.account("quota-dispatched", "quota-notifications").await;
    let unrelated = fixture.account("quota-unrelated", "unrelated").await;
    let store = Arc::new(GatewayStore::open(fixture._directory.path().join("quota.db")).unwrap());
    store.upsert(account.record.clone()).unwrap();
    store.upsert(unrelated.record.clone()).unwrap();
    let now = noli_gateway::auth::lifecycle::now_ms();
    let reader = Arc::new(QuotaReader::new(store.clone()));
    reader.observe(&unrelated.record.id, native::parse(ProviderFamily::OpenAi,
        &json!({"rateLimits":{"limitId":"unrelated","primary":{"usedPercent":52}}}), now).unwrap().observation).unwrap();
    let unrelated_before = reader.windows(&unrelated.record.id, now).unwrap();
    let catalog = CatalogStore::new(store.clone());
    catalog.register(fixture.adapter.clone()).unwrap();
    let models = fixture.adapter.discover(&account, &CancellationToken::new()).await.unwrap();
    store.save_catalog_snapshot(&account.record.id, now, Some(models)).unwrap();
    let policy = RoutingPolicy::default();
    store.set_policy(0, policy.clone()).unwrap();
    let catalog = Arc::new(catalog.snapshot(now).unwrap());
    let router = Arc::new(PolicyRouter::new(
        RouterConfig::from_catalog(policy.clone(), (*catalog).clone(), now), reader.clone(),
        Arc::new(noli_gateway::pricing::Pricing::new(store.clone())),
        Arc::new(SqliteRoutingState(store.clone())), Arc::new(SystemClock), 0,
    ).unwrap());
    let mut providers = ProviderRegistry::new();
    providers.register(fixture.adapter.clone()).unwrap();
    let accounts = BTreeMap::from([(account.record.id.clone(), account.record.clone())]);
    let executor = GatewayExecutor {
        origin: MachineId::new("fixture"),
        source: Arc::new(Source(ExecutionSnapshot { policy: Arc::new(policy), catalog, accounts, providers, router, rounds: 1 })),
        ledger: store.clone(), access: Arc::new(Access(account.clone())),
        images: noli_gateway::images::ImageProcessor::new(store.clone(), Default::default()).unwrap(),
        timeouts: noli_gateway::exec::ExecutionTimeouts::uniform(Duration::from_secs(10)),
        keepalive: Duration::from_secs(1),
    };
    let caller = Arc::new(CallerIdentity { machine: MachineId::new("fixture"),
        kind: CallerKind::ManagedSession { thread_id: "quota".into(), binding_id: "quota".into(), native_session_id: "quota".into() },
        scope: TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX } });
    let protocol = WireProtocol::CodexResponses;
    let body = bytes::Bytes::from(json!({"model":"quota-notifications","input":[],"stream":true,"prompt_cache_key":"quota"}).to_string());
    let request = ClientRequest { protocol,
        operation: ClientOperation::Generate(noli_gateway::protocol::parse_request(protocol, &body, None).unwrap()),
        body, transport: ClientTransport::Http, role: None, route: None, affinity: None, subagent_hint: None,
        project_id: None, forward_headers: HeaderMap::new(), client_frames: None, session: None,
        native: Some(RequestContext { omit_omp_session_metadata: false, session: "quota".into(), purpose: RequestPurpose::Main, omit_omp_cache_key: true }), termination: Default::default() };
    let chunks: Vec<_> = tokio::time::timeout(Duration::from_secs(10),
        executor.run(caller, request, CancellationToken::new()).items.collect()).await.unwrap();
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let windows = reader.windows(&account.record.id, noli_gateway::auth::lifecycle::now_ms()).unwrap();
    let observed: BTreeMap<_, _> = windows.iter().map(|window|
        (window.window.window.as_str(), (window.window.used_bp, window.window.resets_ms, window.window.limit_window_seconds))).collect();
    assert_eq!(observed, BTreeMap::from([
        ("model:gpt-6.1-sol/limit:pool-a/primary", (Some(10_000), Some(4_102_444_800_000), Some(18_000))),
        ("model:gpt-6-astra/limit:pool-b/primary", (Some(3_500), Some(4_102_444_900_000), Some(18_000))),
        ("model:gpt-6-astra/limit:pool-b/secondary", (Some(4_000), Some(4_102_445_000_000), Some(604_800))),
    ]), "independent exhausted windows survive sparse updates; repeated keys retain their latest value");
    assert_eq!(reader.windows(&unrelated.record.id, now).unwrap(), unrelated_before, "notifications belong only to the dispatched account");
    let usage = store.read_blocking(|db| db.query_row(
        "SELECT count(*),min(account_id),min(status),sum(input),sum(output) FROM attempts", [],
        |row| Ok((row.get::<_, u64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, u64>(3)?, row.get::<_, u64>(4)?)),
    ).map_err(|error| StoreError::Database(error.to_string()))).unwrap();
    assert_eq!(usage, (1, account.record.id.as_str().to_owned(), "succeeded".into(), 10, 2), "quota notifications must not add attempts or usage");
}

#[tokio::test]
async fn native_claude_rejection_recovers_only_before_acceptance_and_accounts_each_attempt() {
    use std::{collections::BTreeMap, sync::atomic::{AtomicUsize, Ordering}};
    use noli_gateway::{
        auth::{AccessProvider, AuthError, RejectedGrant},
        caller::{CallerIdentity, CallerKind, TokenScope},
        canonical::{GatewayError, StreamEvent, WireProtocol},
        catalog::CatalogStore,
        exec::{ClientChunk, ClientOperation, ClientRequest, ClientTransport, ExecutionSnapshot, ExecutionSource, Executor, GatewayExecutor},
        ids::AttemptId,
        ledger::store::GatewayStore,
        policy::{RoutingPolicy, project_router::RouterConfig},
        provider::{ProviderRegistry, anthropic::AnthropicAdapter, native_cli::{RequestContext, RequestPurpose}},
        quota::QuotaReader,
        router::{PolicyRouter, SystemClock, cooldown::SqliteRoutingState},
        store::StoreError,
    };
    struct Source(ExecutionSnapshot);
    #[async_trait]
    impl ExecutionSource for Source {
        async fn snapshot(&self) -> Result<ExecutionSnapshot, GatewayError> { Ok(self.0.clone()) }
        async fn debit(&self, _: &Arc<CallerIdentity>, _: &AttemptId) -> Result<(), GatewayError> { Ok(()) }
    }
    struct Access {
        id: AccountId,
        current: Mutex<AccessGrant>,
        vault: Arc<Vault>,
        replacement: &'static str,
        rejected: AtomicUsize,
        quarantined: AtomicUsize,
    }
    #[async_trait]
    impl AccessProvider for Access {
        async fn access(&self, id: &AccountId) -> Result<AccessGrant, AuthError> {
            assert_eq!(id, &self.id);
            Ok(self.current.lock().clone())
        }
        fn invalidate(&self, _: &AccountId) { panic!("native rejection must use the generation-fenced path"); }
        fn current_generation(&self, _: &AccountId) -> Option<CredentialGeneration> { Some(self.current.lock().generation) }
        fn persistent_generation(&self, _: &AccountId) -> Option<CredentialGeneration> { Some(self.current.lock().generation) }
        fn replay_eligible(&self, id: &AccountId, generation: CredentialGeneration) -> bool {
            id == &self.id && self.current.lock().generation == generation
        }
        async fn reject(&self, id: &AccountId, rejected: CredentialGeneration) -> Result<RejectedGrant, AuthError> {
            assert_eq!(id, &self.id);
            assert_eq!(self.current.lock().generation, rejected, "only the sent generation may be rejected");
            self.rejected.fetch_add(1, Ordering::SeqCst);
            let secret = SecretRef::for_account(id);
            self.vault.put(&secret, &SecretMaterial::OAuth(OAuthTokenSet {
                access: self.replacement.to_owned().into(), refresh: Some("rotated-refresh".to_owned().into()),
                id_token: None, expires_ms: i64::MAX, scopes: Default::default(), extra: Default::default(),
            })).await?;
            let grant = AccessGrant { header: AuthHeader::Bearer(self.replacement.to_owned().into()),
                expires_ms: Some(i64::MAX), generation: self.vault.cached_generation(&secret).unwrap(), scopes: Default::default() };
            *self.current.lock() = grant.clone();
            Ok(RejectedGrant { grant, material_changed: true, replay_eligible: true })
        }
        async fn quarantine(&self, id: &AccountId, generation: CredentialGeneration) -> Result<bool, AuthError> {
            assert_eq!(id, &self.id);
            assert_eq!(generation, self.current.lock().generation);
            self.quarantined.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        }
    }
    // A local native auth report, even with status 401, is not provider rejection
    // evidence and must not rotate or quarantine the account's credential.
    for (token, recover, permanent) in [
        ("preflight-auth", false, false), ("auth-reject", true, false),
        ("auth-ambiguous", false, false), ("auth-after-output", false, false),
        ("auth-reject-permanent", true, true),
    ] {
        let fixture = Fixture::new().await;
        let mut account = fixture.account("native-claude", token).await;
        account.record.family = ProviderFamily::Anthropic;
        let store = Arc::new(GatewayStore::open(fixture._directory.path().join("recovery.db")).unwrap());
        store.upsert(account.record.clone()).unwrap();
        let adapter = Arc::new(NativeAdapter::new(Arc::new(AnthropicAdapter::new().unwrap()), fixture.host.clone()));
        let now = noli_gateway::auth::lifecycle::now_ms();
        let catalog = CatalogStore::new(store.clone());
        catalog.register(adapter.clone()).unwrap();
        store.save_catalog_snapshot(&account.record.id, now, Some(adapter.discover(&account, &CancellationToken::new()).await.unwrap())).unwrap();
        let policy = RoutingPolicy::default();
        store.set_policy(0, policy.clone()).unwrap();
        let catalog = Arc::new(catalog.snapshot(now).unwrap());
        let router = Arc::new(PolicyRouter::new(RouterConfig::from_catalog(policy.clone(), (*catalog).clone(), now),
            Arc::new(QuotaReader::new(store.clone())), Arc::new(noli_gateway::pricing::Pricing::new(store.clone())),
            Arc::new(SqliteRoutingState(store.clone())), Arc::new(SystemClock), 0).unwrap());
        let mut providers = ProviderRegistry::new();
        providers.register(adapter).unwrap();
        let access = Arc::new(Access { id: account.record.id.clone(), current: Mutex::new(account.access.clone()), vault: fixture.vault.clone(),
            replacement: if permanent { "auth-reject-permanent-rotated" } else { "recovered" }, rejected: AtomicUsize::new(0), quarantined: AtomicUsize::new(0) });
        let executor = GatewayExecutor { origin: MachineId::new("fixture"),
            source: Arc::new(Source(ExecutionSnapshot { policy: Arc::new(policy), catalog, accounts: BTreeMap::from([(account.record.id.clone(), account.record.clone())]), providers, router, rounds: 1 })),
            ledger: store.clone(), access: access.clone(), images: noli_gateway::images::ImageProcessor::new(store.clone(), Default::default()).unwrap(),
            timeouts: noli_gateway::exec::ExecutionTimeouts::uniform(Duration::from_secs(10)), keepalive: Duration::from_secs(1) };
        let caller = Arc::new(CallerIdentity { machine: MachineId::new("fixture"),
            kind: CallerKind::ManagedSession { thread_id: "recovery".into(), binding_id: "recovery".into(), native_session_id: "recovery".into() },
            scope: TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX } });
        let protocol = WireProtocol::AnthropicMessages;
        let body = bytes::Bytes::from(json!({"model":token,"max_tokens":32,"stream":true,"messages":[{"role":"user","content":"recover the rejected native credential"}]}).to_string());
        let request = ClientRequest { protocol, operation: ClientOperation::Generate(noli_gateway::protocol::parse_request(protocol, &body, None).unwrap()),
            body, transport: ClientTransport::Http, role: None, route: None, affinity: None, subagent_hint: None, project_id: None,
            forward_headers: HeaderMap::new(), client_frames: None, session: None, native: Some(RequestContext { omit_omp_session_metadata: false, session: "recovery".into(), purpose: RequestPurpose::Main, omit_omp_cache_key: false }), termination: Default::default() };
        let chunks: Vec<_> = tokio::time::timeout(Duration::from_secs(10), executor.run(caller, request, CancellationToken::new()).items.collect()).await.unwrap();
        let failed = chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_))));
        assert_eq!(failed, !recover || permanent, "{token}: {chunks:?}");
        assert_eq!(access.rejected.load(Ordering::SeqCst), usize::from(recover), "{token}");
        assert_eq!(access.quarantined.load(Ordering::SeqCst), usize::from(permanent), "{token}");
        let (attempts, successes, input, output) = store.read_blocking(|db| db.query_row(
            "SELECT count(*),sum(status='succeeded'),sum(input),sum(output) FROM attempts", [],
            |row| Ok((row.get::<_, u64>(0)?, row.get::<_, u64>(1)?, row.get::<_, Option<u64>>(2)?, row.get::<_, Option<u64>>(3)?)),
        ).map_err(|error| StoreError::Database(error.to_string()))).unwrap();
        assert_eq!(attempts, if recover { 2 } else { 1 }, "{token}: recovery must be a distinct attempt");
        assert_eq!(successes, u64::from(recover && !permanent), "{token}");
        if recover && !permanent { assert_eq!((input, output), (Some(10), Some(2)), "failed attempts cannot duplicate native usage"); }
    }
}
