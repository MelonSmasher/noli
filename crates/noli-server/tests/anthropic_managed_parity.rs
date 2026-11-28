//! Synthetic native-process boundary regressions, not official-client qualification.
//! The retired provider-identity/SDK-emulation oracle is intentionally gone.
//! Real official-client and OMP tool/compaction qualification lives in the native
//! qualification suite; these tests exercise Gateway consumers without provider HTTP.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]

#[allow(dead_code)]
#[path = "../../noli-gateway/tests/support/mod.rs"]
mod support;
#[path = "support/claude_request.rs"]
mod claude_request;

use std::{collections::HashMap, path::{Path, PathBuf}, sync::Arc, time::Duration};
use async_trait::async_trait;
use futures::StreamExt;
use noli_adapter_omp::GatewayLease;
use noli_gateway::{AccessGrant, AccessProvider, AccountId, AccountRecord, AccountState, AccountStore,
    AuthError, AuthHeader, CallerIdentity, CallerKind, Channel, CredentialVault, DiscoveredModel,
    GatewayError, MachineId, ProviderAdapter, ProviderFamily, ProviderRegistry, SecretMaterial,
    SecretRef, SecretSyncScope, TokenScope};
use noli_gateway::auth::{OAuthTokenSet, RejectionCheck, VaultError, refresh::CredentialGeneration};
use noli_gateway::catalog::CatalogStore;
use noli_gateway::exec::{ClientChunk, ClientOperation, ClientRequest, ClientTransport, ExecutionSnapshot, ExecutionSource, Executor, GatewayExecutor};
use noli_gateway::ledger::store::GatewayStore;
use noli_gateway::ledger::AttemptStatus;
use noli_gateway::policy::{RoutingPolicy, project_router::RouterConfig};
use noli_gateway::provider::{native_cli::{NativeAdapter, NativeClientHost, NativeRuntime, NativeRuntimeResolver, RequestContext, RequestPurpose}, anthropic::AnthropicAdapter, openai::{OpenAiAdapter, OpenAiEndpoints}, ProviderError};
use noli_gateway::canonical::{ErrorClass, QuotaScope, WireProtocol};
use noli_gateway::router::{AttemptObservation, AttemptResult, PolicyRouter, ReasonCode, RouteCandidate, Router, cooldown::SqliteRoutingState};
use noli_server::gateway::{internal::ExecutorSlot, listener::{GatewayListener, ListenerConfig}, tokens::CallerTokens};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Vault(Mutex<HashMap<SecretRef, SecretMaterial>>, CredentialGeneration);
#[async_trait]
impl CredentialVault for Vault {
    async fn get(&self, key: &SecretRef) -> Result<Option<SecretMaterial>, VaultError> { Ok(self.0.lock().get(key).cloned()) }
    async fn snapshot(&self, key: &SecretRef) -> Result<Option<(SecretMaterial, Option<CredentialGeneration>)>, VaultError> { Ok(self.0.lock().get(key).cloned().map(|value| (value, Some(self.1)))) }
    fn cached_generation(&self, key: &SecretRef) -> Option<CredentialGeneration> { self.0.lock().contains_key(key).then_some(self.1) }
    async fn put(&self, key: &SecretRef, value: &SecretMaterial) -> Result<(), VaultError> { self.0.lock().insert(key.clone(), value.clone()); Ok(()) }
    async fn put_if(&self, key: &SecretRef, value: &SecretMaterial, valid: RejectionCheck) -> Result<bool, VaultError> { if !valid() { return Ok(false); } self.put(key, value).await?; Ok(true) }
    async fn delete(&self, key: &SecretRef) -> Result<(), VaultError> { self.0.lock().remove(key); Ok(()) }
}
struct Access {
    generation: CredentialGeneration,
    generation_locks: HashMap<AccountId, Arc<tokio::sync::Mutex<()>>>,
}
#[async_trait]
impl AccessProvider for Access {
    async fn access(&self, account: &AccountId) -> Result<AccessGrant, AuthError> {
        Ok(AccessGrant { generation: self.generation, scopes: Default::default(),
            header: AuthHeader::Bearer(account.to_string().into()), expires_ms: Some(i64::MAX) })
    }
    fn invalidate(&self, _: &AccountId) {}
    fn current_generation(&self, _: &AccountId) -> Option<CredentialGeneration> { Some(self.generation) }
    fn persistent_generation(&self, _: &AccountId) -> Option<CredentialGeneration> { Some(self.generation) }
    fn try_lock_generation(&self, account: &AccountId) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        self.generation_locks.get(account)?.clone().try_lock_owned().ok()
    }
}
struct Runtime(PathBuf);
#[async_trait]
impl NativeRuntimeResolver for Runtime {
    async fn resolve(&self, _: ProviderFamily, cancel: &CancellationToken) -> Result<NativeRuntime, ProviderError> {
        if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
        Ok(NativeRuntime { runtime: self.0.clone(), executable: self.0.clone(), sdk_module: None, retention: None })
    }
    async fn verify(&self, _: ProviderFamily, pinned: &NativeRuntime, cancel: &CancellationToken) -> Result<(), ProviderError> {
        if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
        if pinned.runtime != self.0 || pinned.executable != self.0 || pinned.sdk_module.is_some()
            || !tokio::fs::metadata(&self.0).await.is_ok_and(|metadata| metadata.is_file()) {
            return Err(ProviderError::Unsupported("synthetic runtime unavailable".into()));
        }
        Ok(())
    }
}
struct Source(ExecutionSnapshot);
#[async_trait]
impl ExecutionSource for Source {
    async fn snapshot(&self) -> Result<ExecutionSnapshot, GatewayError> { Ok(self.0.clone()) }
    async fn debit(&self, _: &Arc<CallerIdentity>, _: &noli_gateway::AttemptId) -> Result<(), GatewayError> { Ok(()) }
}
struct FixedClock(i64);
impl noli_gateway::router::Clock for FixedClock {
    fn now_ms(&self) -> i64 { self.0 }
}
fn identity() -> CallerIdentity {
    CallerIdentity { machine: MachineId::new("local"), kind: CallerKind::ManagedSession {
        thread_id: "native-thread".into(), binding_id: "native-binding".into(), native_session_id: "native-session".into() },
        scope: TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX } }
}
struct Harness {
    dir: tempfile::TempDir,
    store: Arc<GatewayStore>,
    host: Arc<NativeClientHost>,
    executor: Arc<GatewayExecutor>,
    router: Arc<PolicyRouter>,
    records: Vec<AccountRecord>,
    family: ProviderFamily,
    api: support::mock_upstream::MockUpstream,
    access: Arc<Access>,
}
impl Harness {
    async fn new(family: ProviderFamily, count: usize) -> Self {
        Self::with_clock(family, count, Arc::new(noli_gateway::router::SystemClock)).await
    }
    async fn with_clock(family: ProviderFamily, count: usize, clock: Arc<dyn noli_gateway::router::Clock>) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let node = std::env::var_os("NOLI_NATIVE_TEST_NODE").map(PathBuf::from).or_else(||
            std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|entry| entry.join("node")).find(|path| path.is_file())))
            .expect("native consumer tests require Node or NOLI_NATIVE_TEST_NODE");
        let node = std::fs::canonicalize(node).unwrap();
        let capture = dir.path().join("calls.jsonl");
        let script = dir.path().join("fixture.mjs");
        let source = r#"
import readline from 'node:readline';
import fs from 'node:fs';
const capture = CAPTURE;
let token, home;
const pending = new Map();
const send = value => process.stdout.write(JSON.stringify(value)+'\n');
const result = (id,value=null) => send({id,result:value});
readline.createInterface({input:process.stdin}).on('line', line => {
 const {id,method,params} = JSON.parse(line);
 if (method === 'initialize') { home=params.home; result(id); }
 else if (method === 'importCredentials') {
   if (params.allowRefresh !== false) throw new Error('inference cannot refresh');
   token=params.data.claudeAiOauth?.accessToken ?? params.data.tokens?.access_token;
   result(id);
 } else if (method === 'discover') {
   fs.appendFileSync(capture,JSON.stringify({method,token,home,params})+'\n');
   result(id,{models:[],quota:{ordinaryUsageAllowed:true,rateLimits:{primary:{usedPercent:0,windowDurationMins:300,resetsAt:Math.floor(Date.now()/1000)+3600},planType:'plus'},rateLimitsByLimitId:null}});
 } else if (method === 'infer') {
   fs.appendFileSync(capture,JSON.stringify({method,token,home,...params})+'\n');
   if (fs.existsSync(capture+'.reject')) {
     params.fixtureRejection = fs.readFileSync(capture+'.reject','utf8');
     fs.unlinkSync(capture+'.reject');
   }
   if (params.fixtureRejection === 'auth') {
     send({id,error:{code:'auth_required',class:'auth',status:401}}); return;
   }
   pending.set(id, params);
   send({id,event:{type:'input_status',id:params.id,status:'dispatched'}});
 } else if (method === 'ackDispatch') {
   const params = pending.get(id);
   pending.delete(id);
   if (!params) throw new Error('dispatch acknowledgement without pending inference');
   fs.appendFileSync(capture+'.dispatch',JSON.stringify({id:params.id,token,status:'acknowledged'})+'\n');
   if (params.fixtureRejection === 'quota') {
     fs.appendFileSync(capture+'.dispatch',JSON.stringify({id:params.id,token,status:'rejected'})+'\n');
     send({id,event:{type:'input_status',id:params.id,status:'rejected'}});
     send({id,error:{code:'quota_exceeded',class:'quota',status:429}}); return;
   }
   if (params.fixtureRejection === 'ambiguous') {
     send({id,error:{code:'native_unavailable',class:'transient',status:503}}); return;
   }
   const event = data => send({id,event:{type:'sse',id:params.id,data}});
   const sse = frame => event('data: '+JSON.stringify(frame)+'\n\n');
   const key = token+'-'+params.id;
   const response = (params.body.messages ? 'msg-native-' : 'resp-native-')+key;
   if (params.body.messages) {
     const frames = [
       {type:'message_start',message:{id:response,type:'message',role:'assistant',model:params.model,content:[],stop_reason:null,stop_sequence:null,usage:{input_tokens:7,output_tokens:0,cache_read_input_tokens:3,cache_creation_input_tokens:0}}},
       {type:'content_block_start',index:0,content_block:{type:'text',text:''}},
       {type:'content_block_delta',index:0,delta:{type:'text_delta',text:'NATIVE_REPLY'}},
       {type:'content_block_stop',index:0},
       {type:'content_block_start',index:1,content_block:{type:'thinking',thinking:''}},
       {type:'content_block_delta',index:1,delta:{type:'thinking_delta',thinking:'private'}},
       {type:'content_block_delta',index:1,delta:{type:'signature_delta',signature:'opaque-native-signature-'+key}},
       {type:'content_block_stop',index:1},
       {type:'content_block_start',index:2,content_block:{type:'tool_use',id:'native-tool-id-'+key,name:'inspect',input:{}}},
       {type:'content_block_stop',index:2}];
     for (const frame of frames) event('event: '+frame.type+'\ndata: '+JSON.stringify(frame)+'\n\n');
     if (params.body.messages.some(message => message.content === 'pause')) return;
     for (const frame of [{type:'message_delta',delta:{stop_reason:'tool_use',stop_sequence:null},usage:{output_tokens:2}},{type:'message_stop'}])
       event('event: '+frame.type+'\ndata: '+JSON.stringify(frame)+'\n\n');
   } else {
     sse({type:'response.created',response:{id:response,model:params.model,status:'in_progress',output:[]}});
     sse({type:'response.completed',response:{id:response,model:params.model,status:'completed',output:[{type:'reasoning',id:'rs-original-'+key,encrypted_content:'opaque-native-history-'+key,summary:[]}],usage:{input_tokens:7,output_tokens:2,input_tokens_details:{cached_tokens:3}}}});
   }
   send({id,event:{type:'complete',id:params.id}}); result(id);
 } else result(id);
});
"#.replace("CAPTURE", &serde_json::to_string(&capture).unwrap());
        std::fs::write(&script, source).unwrap();
        fn quote(path: &Path) -> String { format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''")) }
        let runtime = dir.path().join("runtime");
        std::fs::write(&runtime, format!("#!/bin/sh\nexec {} {}\n", quote(&node), quote(&script))).unwrap();
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        let vault = Arc::new(Vault::default());
        // Tracked credentials must expose their mutation guard; otherwise the
        // probe correctly discards observations at its writer-time fence.
        let access=Arc::new(Access { generation: vault.1, generation_locks: (0..count)
            .map(|index| (AccountId::new(format!("account-{index}")), Arc::new(tokio::sync::Mutex::new(())))).collect() });
        let host = Arc::new(NativeClientHost::new(dir.path().join("profiles"), Arc::new(Runtime(runtime)), vault.clone()));
        let store = Arc::new(GatewayStore::open(&dir.path().join("gateway")).unwrap());
        let api = support::mock_upstream::MockUpstream::start().await;
        let endpoint = format!("{}/", api.base_url()).parse().unwrap();
        let direct: Arc<dyn ProviderAdapter> = match family {
            ProviderFamily::Anthropic => Arc::new(AnthropicAdapter::with_base_url(endpoint).unwrap().with_replay_store(store.clone())),
            ProviderFamily::OpenAi => Arc::new(OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: endpoint }).unwrap().with_replay_store(store.clone())),
            _ => unreachable!(),
        };
        let adapter = Arc::new(NativeAdapter::new(direct, host.clone()));
        let model = if family == ProviderFamily::Anthropic { "claude-sonnet-4-6" } else { "gpt-5.4" };
        let now = noli_gateway::pricing::feed::now_ms();
        let mut records = Vec::new();
        for index in 0..count {
            let id = AccountId::new(format!("account-{index}"));
            let secret = SecretRef::for_account(&id);
            vault.put(&secret, &SecretMaterial::OAuth(OAuthTokenSet { access:id.to_string().into(), refresh:Some("synthetic-refresh".to_owned().into()),
                expires_ms:i64::MAX, id_token:None, scopes:Default::default(), extra:Default::default() })).await.unwrap();
            let record = AccountRecord { id:id.clone(), family, channel:Channel::Subscription, label:"native fixture".into(), plan:None, secret,
                state:AccountState::Ready, origin:MachineId::new("local"), sync:SecretSyncScope::ThisMachine, created_ms:0, updated_ms:0 };
            store.upsert(record.clone()).unwrap();
            let capabilities = noli_gateway::provider::ModelCapabilities {
                context_window: Some(200_000), max_output_tokens: Some(8192), tools: true, parallel_tools: true,
                reasoning: true, prompt_cache: true,
                efforts: vec![noli_gateway::canonical::Effort::Low, noli_gateway::canonical::Effort::Medium, noli_gateway::canonical::Effort::High],
                effort_mapping: Some(noli_gateway::translate::effort::EffortMapping {
                    levels: [noli_gateway::canonical::Effort::Low, noli_gateway::canonical::Effort::Medium, noli_gateway::canonical::Effort::High]
                        .into_iter().map(|effort| (effort, noli_gateway::translate::effort::EffortEncoding::Level(effort))).collect(),
                    budget_range: None,
                }),
                controls: Some(noli_gateway::provider::ModelControls { max_tokens: family == ProviderFamily::Anthropic, ..Default::default() }),
                ..Default::default()
            };
            store.save_catalog_snapshot(&id, now, Some(vec![DiscoveredModel { id:model.into(), display_name:None, capabilities:Some(capabilities) }])).unwrap();
            records.push(record);
        }
        let catalog = CatalogStore::new(store.clone());
        catalog.register(adapter.clone()).unwrap();
        let catalog = catalog.snapshot(now).unwrap();
        assert_eq!(catalog.resolve(model, &identity().scope, now).unwrap().len(), count, "every synthetic subscription account must be dispatchable");
        let policy = RoutingPolicy::default();
        let router = Arc::new(PolicyRouter::new(RouterConfig::from_catalog(policy.clone(), catalog.clone(), now),
            Arc::new(noli_gateway::quota::QuotaReader::new(store.clone())), Arc::new(noli_gateway::pricing::card::Pricing::new(store.clone())),
            Arc::new(SqliteRoutingState(store.clone())), clock, 0).unwrap());
        let mut providers = ProviderRegistry::new(); providers.register(adapter).unwrap();
        let executor = Arc::new(GatewayExecutor { origin:MachineId::new("local"), source:Arc::new(Source(ExecutionSnapshot {
            policy:Arc::new(policy), catalog:Arc::new(catalog), accounts:records.iter().map(|record|(record.id.clone(),record.clone())).collect(), providers, router:router.clone(), rounds:1 })),
            ledger:store.clone(), access:access.clone(), images:noli_gateway::images::ImageProcessor::new(store.clone(),Default::default()).unwrap(),
            timeouts:noli_gateway::exec::ExecutionTimeouts::uniform(Duration::from_secs(5)), keepalive:Duration::from_secs(1) });
        Self { dir, store, host, executor, router, records, family, api, access }
    }
    fn calls(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("calls.jsonl")).unwrap_or_default().lines().map(|line|serde_json::from_str(line).unwrap()).collect()
    }
    fn output_key(&self, index: usize) -> String {
        let calls = self.calls();
        format!("{}-{}", calls[index]["token"].as_str().unwrap(), calls[index]["id"].as_str().unwrap())
    }
    fn dispatches(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("calls.jsonl.dispatch")).unwrap_or_default().lines().map(|line|serde_json::from_str(line).unwrap()).collect()
    }
    fn request(&self, body: Value) -> ClientRequest {
        let protocol = if self.family == ProviderFamily::Anthropic { WireProtocol::AnthropicMessages } else { WireProtocol::CodexResponses };
        let bytes = serde_json::to_vec(&body).unwrap();
        let parsed = noli_gateway::protocol::parse_request(protocol, &bytes, None).unwrap();
        ClientRequest { protocol, body:bytes.into(), operation:ClientOperation::Generate(parsed), transport:ClientTransport::Http, role:None, route:None,
            affinity:None, subagent_hint:None, project_id:None, forward_headers:Default::default(), client_frames:None, session:None,
            native:Some(RequestContext { omit_omp_session_metadata: false, session:"trusted-native-session".into(), purpose:RequestPurpose::Main, omit_omp_cache_key:false }), termination:Default::default() }
    }
    async fn complete(&self, body: Value) -> Vec<ClientChunk> {
        tokio::time::timeout(Duration::from_secs(10),self.executor.run(Arc::new(identity()),self.request(body),CancellationToken::new()).items.collect()).await.unwrap()
    }
    async fn attempts(&self, expected: i64) -> Vec<(String, AttemptStatus)> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let rows = self.store.read(|db| { let mut query=db.prepare("SELECT account_id,status FROM attempts ORDER BY rowid").unwrap();
                    Ok(query.query_map([],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?))).unwrap().collect::<Result<Vec<_>,_>>().unwrap()) }).await.unwrap();
                let rows: Vec<_> = rows.into_iter().map(|(account, status)|
                    (account, serde_json::from_value::<AttemptStatus>(Value::String(status)).unwrap())).collect();
                if rows.len() as i64 == expected && rows.iter().all(|(_,status)|*status != AttemptStatus::Open) { return rows; }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap()
    }
}

#[tokio::test]
async fn managed_native_listener_resume_preserves_history_cache_prefix_and_usage() {
    let harness=Harness::new(ProviderFamily::Anthropic,1).await;
    let tokens=Arc::new(CallerTokens::default());
    let lease=tokens.start_session(identity(),None).unwrap();
    let slot=ExecutorSlot::default(); slot.install(harness.executor.clone());
    let cancel=CancellationToken::new(); let _stop=cancel.clone().drop_guard();
    let listener=GatewayListener::start(ListenerConfig::default(),tokens,slot,cancel).unwrap();
    let system=json!([{"type":"text","text":"stable original instructions","cache_control":{"type":"ephemeral","ttl":"1h"}}]);
    let tools=json!([{"name":"inspect","description":"inspect only","input_schema":{"type":"object","properties":{}}}]);
    let initial=json!({"model":"claude-sonnet-4-6","stream":true,"max_tokens":32,"system":system,"tools":tools,"messages":[{"role":"user","content":"original task"}]});
    let mut resumed=initial.clone();
    for index in 0..2 {
        let body = if index == 0 { &initial } else {
            let key = harness.output_key(0);
            resumed["messages"]=json!([{"role":"user","content":"original task"},{"role":"assistant","content":[{"type":"text","text":"NATIVE_REPLY"},{"type":"thinking","thinking":"private","signature":format!("opaque-native-signature-{key}")},{"type":"tool_use","id":format!("native-tool-id-{key}"),"name":"inspect","input":{}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":format!("native-tool-id-{key}"),"content":"OMP executed this tool"},{"type":"text","text":"continue"}]}]);
            &resumed
        };
        let raw=serde_json::to_string(body).unwrap();
        let response=reqwest::Client::new().post(format!("http://{}/v1/messages",listener.addr())).bearer_auth(lease.token().secret.as_str())
            .header("x-noli-producer-session-id","native-session").body(claude_request::tagged(&lease,"native-session",&raw)).send().await.unwrap();
        assert_eq!(response.status(),200);
        assert_eq!(response.text().await.unwrap().matches("NATIVE_REPLY").count(),1);
    }
    let attempts=harness.attempts(2).await;
    assert!(attempts.iter().all(|(account,status)| account=="account-0" && *status==AttemptStatus::Succeeded));
    let calls=harness.calls(); assert_eq!(calls.len(),2);
    assert_eq!(calls[0]["body"],initial); assert_eq!(calls[1]["body"],resumed);
    assert_eq!(calls[0]["session"],calls[1]["session"]);
    assert_eq!(calls[0]["purpose"],"main");
    let usage:(i64,i64,i64)=harness.store.read(|db|db.query_row("SELECT SUM(input),SUM(output),SUM(cache_read) FROM attempts",[],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?)))
        .map_err(|error|noli_gateway::StoreError::Database(error.to_string()))).await.unwrap();
    assert_eq!(usage,(14,4,6));
    assert!(harness.api.requests().is_empty(),"subscription adapters never contact their direct HTTP endpoints");
}

#[tokio::test]
async fn native_quota_recovery_preserves_original_account_and_opaque_history() {
    use noli_gateway::quota::probe::ProbeWorker;
    // Receipt time comes from the router clock, not only AttemptObservation.
    // Fix it in the past so a real native probe is strictly newer, without
    // sleeps, retries, future evidence or weakening the recovery predicate.
    let base=noli_gateway::pricing::feed::now_ms()-1_000;
    let harness=Harness::with_clock(ProviderFamily::OpenAi,1,Arc::new(FixedClock(base))).await;
    let body=json!({"model":"gpt-5.4","stream":true,"store":false,"input":[{"role":"user","content":"original history"}]});
    let first=harness.complete(body.clone()).await;
    assert!(!first.iter().any(|chunk|matches!(chunk,ClientChunk::Event(noli_gateway::canonical::StreamEvent::Error(_)))));
    assert_eq!(harness.attempts(1).await, [("account-0".into(), AttemptStatus::Succeeded)]);
    let key = harness.output_key(0);
    let mut resumed=body;
    resumed["input"]=json!([{"role":"user","content":"original history"},{"type":"reasoning","id":format!("rs-original-{key}"),"encrypted_content":format!("opaque-native-history-{key}"),"summary":[]},{"role":"user","content":"resume same thread"}]);
    let candidate=RouteCandidate { account:harness.records[0].id.clone(),requested_model:"gpt-5.4".into(),upstream_model:"gpt-5.4".into(),channel:Channel::Subscription,reason:ReasonCode::ColdPick(Default::default()) };
    harness.router.observe(&candidate,&AttemptObservation { result:AttemptResult::Failed { class:ErrorClass::QuotaExhausted { scope:QuotaScope::Credential,resets_ms:Some(base+432_000_000) }, retry_after_ms:None },quota:None,affinity:None,ttft_ms:None,latency_ms:None,now_ms:base });
    let rejection:(String,String,i64,String,String)=harness.store.read(|db|db.query_row(
        "SELECT account_id,model,json_extract(class_json,'$.quota.failed_ms'),json_extract(class_json,'$.quota.funding'),json_extract(class_json,'$.failure.scope') FROM routing_cooldowns",[],
        |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)))
        .map_err(|error|noli_gateway::StoreError::Database(error.to_string()))).await.unwrap();
    assert_eq!(rejection,("account-0".into(),"".into(),base,"unknown".into(),"credential".into()),"the persisted rejection is credential-wide, ambiguously funded and strictly older than recovery");
    let blocked=harness.complete(resumed.clone()).await;
    assert!(blocked.iter().any(|chunk|matches!(chunk,ClientChunk::Event(noli_gateway::canonical::StreamEvent::Error(GatewayError::PoolExhausted { .. })))));
    assert_eq!(harness.calls().len(),1,"locally blocked resume creates no native request");
    assert_eq!(harness.attempts(1).await, [("account-0".into(), AttemptStatus::Succeeded)], "local blocking creates no attempt");
    let probe=ProbeWorker::new(harness.store.clone(),harness.access.clone(),Arc::new(support::account_settings::Settings(harness.store.clone())),harness.host.clone()).unwrap();
    let probe_at=noli_gateway::pricing::feed::now_ms();
    assert!(probe_at>base);
    let (snapshot,generation)=probe.fetch_with_generation(&harness.records[0],probe_at).await.unwrap().expect("native probe must report usage");
    assert_eq!(Some(generation),harness.access.current_generation(&harness.records[0].id));
    assert_eq!(Some(generation),harness.access.persistent_generation(&harness.records[0].id));
    assert_eq!(snapshot.observation.source,noli_gateway::quota::QuotaSource::Probe);
    assert_eq!(snapshot.observation.observed_ms,probe_at);
    assert_eq!(snapshot.observation.windows.len(),1);
    assert_eq!(snapshot.observation.windows[0].window,"primary");
    assert_eq!(snapshot.observation.windows[0].used_bp,Some(0));
    assert_eq!(snapshot.recovery,Some(noli_gateway::quota::RecoveryEvidence { allowed:Some(true),limit_reached:Some(false),credits_available:None }));
    let account=harness.records[0].clone();
    tokio::task::spawn_blocking(move || probe.observe_granted(&account,snapshot,generation,CancellationToken::new())).await.unwrap().unwrap();
    let (account,evidence,observed,retired,cooldowns):(String,String,i64,i64,i64)=harness.store.read(|db|db.query_row(
        "SELECT account_id,evidence_json,observed_ms,all_before_ms,(SELECT COUNT(*) FROM routing_cooldowns) FROM quota_recovery",[],
        |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)))
        .map_err(|error|noli_gateway::StoreError::Database(error.to_string()))).await.unwrap();
    assert_eq!(account,"account-0");
    assert_eq!(serde_json::from_str::<noli_gateway::quota::RecoveryEvidence>(&evidence).unwrap(),noli_gateway::quota::RecoveryEvidence { allowed:Some(true),limit_reached:Some(false),credits_available:None });
    assert_eq!((observed,retired,cooldowns),(probe_at,probe_at,0),"newer same-generation native proof durably retires the original account's block before resume");
    let calls=harness.calls();
    assert_eq!(calls.len(),2,"the probe performs discovery, not inference");
    assert_eq!(calls[1]["method"],"discover");
    assert_eq!(calls[1]["token"],"account-0");
    assert_eq!(calls[1]["params"],json!({}));
    let recovered=harness.complete(resumed.clone()).await;
    assert!(!recovered.iter().any(|chunk|matches!(chunk,ClientChunk::Event(noli_gateway::canonical::StreamEvent::Error(_)))));
    assert_eq!(harness.attempts(2).await, [("account-0".into(),AttemptStatus::Succeeded),("account-0".into(),AttemptStatus::Succeeded)]);
    let calls=harness.calls(); assert_eq!(calls.len(),3);
    assert_eq!(calls[2]["method"],"infer");
    assert_eq!(calls[2]["body"],resumed,"complete original opaque history survives recovery");
    assert_eq!(calls[2]["token"],"account-0");
    assert_eq!(calls[2]["session"],calls[0]["session"]);
    assert_eq!(harness.dispatches(),[
        json!({"id":calls[0]["id"],"token":"account-0","status":"acknowledged"}),
        json!({"id":calls[2]["id"],"token":"account-0","status":"acknowledged"}),
    ],"discovery never crosses an inference dispatch fence");
    assert!(harness.api.requests().is_empty());
}

#[tokio::test]
async fn native_cancellation_settles_attempt_without_duplicate_output_or_api_fallback() {
    let harness=Harness::new(ProviderFamily::Anthropic,1).await;
    let request=harness.request(json!({"model":"claude-sonnet-4-6","stream":true,"max_tokens":32,"messages":[{"role":"user","content":"pause"}]}));
    let cancel=CancellationToken::new();
    let mut stream=harness.executor.run(Arc::new(identity()),request,cancel.clone());
    let mut prefix=String::new();
    tokio::time::timeout(Duration::from_secs(5),async {
        while !prefix.contains("NATIVE_REPLY") {
            match stream.items.next().await.unwrap() { ClientChunk::Raw(bytes)=>prefix.push_str(std::str::from_utf8(&bytes).unwrap()),_=>{} }
        }
    }).await.unwrap();
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(5),async { while stream.items.next().await.is_some() {} }).await.unwrap();
    assert_eq!(prefix.matches("NATIVE_REPLY").count(),1);
    let attempts=harness.attempts(1).await;
    assert_eq!(attempts[0].1,AttemptStatus::Cancelled);
    assert_eq!(harness.calls().len(),1);
    assert!(harness.api.requests().is_empty());
}

#[tokio::test]
async fn three_claude_and_two_codex_accounts_fail_over_without_merging_native_profiles() {
    for (family,count) in [(ProviderFamily::Anthropic,3),(ProviderFamily::OpenAi,2)] {
        let harness=Harness::new(family,count).await;
        let body=if family==ProviderFamily::Anthropic {
            json!({"model":"claude-sonnet-4-6","stream":true,"max_tokens":32,"messages":[{"role":"user","content":"same original task"}]})
        } else { json!({"model":"gpt-5.4","stream":true,"input":[{"role":"user","content":"same original task"}]}) };
        let model=body["model"].as_str().unwrap();
        let mut accounts=std::collections::BTreeSet::new();
        let mut homes=std::collections::BTreeSet::new();
        for index in 0..count {
            harness.complete(body.clone()).await;
            let rows=harness.attempts((index+1) as i64).await;
            let (account,status)=rows.last().unwrap();
            assert_eq!(*status,AttemptStatus::Succeeded);
            assert!(accounts.insert(account.clone()),"quota exhaustion must advance to another independent account");
            let calls=harness.calls();
            let call=calls.last().unwrap();
            assert_eq!(call["token"],account.as_str());
            assert_eq!(call["body"],body);
            assert!(homes.insert(call["home"].as_str().unwrap().to_owned()),"each account owns its private native profile");
            let now=noli_gateway::pricing::feed::now_ms();
            let candidate=RouteCandidate { account:AccountId::new(account),requested_model:model.into(),upstream_model:model.into(),channel:Channel::Subscription,reason:ReasonCode::ColdPick(Default::default()) };
            harness.router.observe(&candidate,&AttemptObservation { result:AttemptResult::Failed { class:ErrorClass::QuotaExhausted { scope:QuotaScope::Credential,resets_ms:Some(now+3_600_000) },retry_after_ms:None },quota:None,affinity:None,ttft_ms:None,latency_ms:None,now_ms:now });
        }
        let exhausted=harness.complete(body).await;
        assert!(exhausted.iter().any(|chunk|matches!(chunk,ClientChunk::Event(noli_gateway::canonical::StreamEvent::Error(GatewayError::PoolExhausted { .. })))));
        assert_eq!(harness.calls().len(),count,"exhausted pool cannot start another native attempt");
        assert_eq!(accounts.len(),count); assert_eq!(homes.len(),count);
        assert!(harness.api.requests().is_empty(),"no subscription attempt may fall back to provider HTTP");
    }
}

#[tokio::test]
async fn native_opaque_history_rejects_unknown_cipher_and_foreign_caller_before_dispatch() {
    let harness=Harness::new(ProviderFamily::OpenAi,1).await;
    harness.complete(json!({"model":"gpt-5.4","stream":true,"input":[{"role":"user","content":"original"}]})).await;
    harness.attempts(1).await;
    let key = harness.output_key(0);
    let observed=json!({"model":"gpt-5.4","stream":true,"input":[{"type":"reasoning","id":format!("rs-original-{key}"),"encrypted_content":format!("opaque-native-history-{key}"),"summary":[]},{"role":"user","content":"continue"}]});
    let mut unknown=observed.clone(); unknown["input"][0]["encrypted_content"]=json!("unobserved-cipher");
    let rejected=harness.complete(unknown).await;
    assert!(rejected.iter().any(|chunk|matches!(chunk,ClientChunk::Event(noli_gateway::canonical::StreamEvent::Error(_)))));
    let mut foreign=identity();
    foreign.kind=CallerKind::ManagedSession { thread_id:"foreign-thread".into(),binding_id:"foreign-binding".into(),native_session_id:"foreign-session".into() };
    let rejected:Vec<_>=tokio::time::timeout(Duration::from_secs(5),harness.executor.run(Arc::new(foreign),harness.request(observed.clone()),CancellationToken::new()).items.collect()).await.unwrap();
    assert!(rejected.iter().any(|chunk|matches!(chunk,ClientChunk::Event(noli_gateway::canonical::StreamEvent::Error(_)))));
    assert_eq!(harness.calls().len(),1,"neither unknown nor another caller's observed ciphertext may reach a native process");
    harness.complete(observed).await;
    assert!(harness.attempts(2).await.iter().all(|(_,status)|*status==AttemptStatus::Succeeded),"positive control: the original caller can replay its authenticated output");
    assert_eq!(harness.calls().len(),2);
    assert!(harness.api.requests().is_empty());
}

#[tokio::test]
async fn native_opaque_history_projects_safely_on_quota_failover_to_another_account() {
    let harness=Harness::new(ProviderFamily::OpenAi,2).await;
    let initial=json!({"model":"gpt-5.4","stream":true,"input":[{"role":"user","content":"original"}]});
    let output=harness.complete(initial.clone()).await;
    harness.attempts(1).await;
    let calls=harness.calls();
    let account=calls[0]["token"].as_str().unwrap();
    let key = harness.output_key(0);
    let cipher=format!("opaque-native-history-{key}");
    assert!(output.iter().any(|chunk|matches!(chunk,ClientChunk::Raw(bytes) if std::str::from_utf8(bytes).unwrap().contains(&cipher))),"opaque authority comes from the actual native output");
    let now=noli_gateway::pricing::feed::now_ms();
    let candidate=RouteCandidate { account:AccountId::new(account),requested_model:"gpt-5.4".into(),upstream_model:"gpt-5.4".into(),channel:Channel::Subscription,reason:ReasonCode::ColdPick(Default::default()) };
    harness.router.observe(&candidate,&AttemptObservation { result:AttemptResult::Failed { class:ErrorClass::QuotaExhausted { scope:QuotaScope::Credential,resets_ms:Some(now+3_600_000) },retry_after_ms:None },quota:None,affinity:None,ttft_ms:None,latency_ms:None,now_ms:now });
    let resumed=json!({"model":"gpt-5.4","stream":true,"input":[
        {"role":"user","content":"original"},
        {"type":"reasoning","id":format!("rs-original-{key}"),"encrypted_content":cipher,"summary":[{"type":"summary_text","text":"private summary must not become visible"}]},
        {"type":"message","id":"msg-visible","status":"completed","role":"assistant","content":[{"type":"output_text","text":"visible progress","annotations":[]}]},
        {"type":"function_call","id":"fc-visible","status":"completed","call_id":"completed-tool","name":"inspect","arguments":"{}"},
        {"type":"function_call_output","id":"out-visible","status":"completed","call_id":"completed-tool","output":"OMP completed this tool"},
        {"role":"user","content":"continue"}]});
    let projected=json!({"model":"gpt-5.4","stream":true,"input":[
        {"role":"user","content":"original"},
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":"visible progress","annotations":[]}]},
        {"type":"function_call","call_id":"completed-tool","name":"inspect","arguments":"{}"},
        {"type":"function_call_output","call_id":"completed-tool","output":"OMP completed this tool"},
        {"role":"user","content":"continue"}]});
    for (index, protocol) in [WireProtocol::CodexResponses, WireProtocol::OpenAiResponses].into_iter().enumerate() {
        let mut request=harness.request(resumed.clone());
        request.protocol=protocol;
        request.operation=ClientOperation::Generate(noli_gateway::protocol::parse_request(protocol,&request.body,None).unwrap());
        let result:Vec<_>=tokio::time::timeout(Duration::from_secs(5),harness.executor.run(Arc::new(identity()),request,CancellationToken::new()).items.collect()).await.unwrap();
        assert!(!result.iter().any(|chunk|matches!(chunk,ClientChunk::Event(noli_gateway::canonical::StreamEvent::Error(_)))),"{protocol:?}: authenticated foreign-account reasoning must not prevent a safe switch");
        assert!(result.iter().any(|chunk|matches!(chunk,ClientChunk::Raw(bytes) if std::str::from_utf8(bytes).unwrap().contains("response.completed"))));
        let rows=harness.attempts(index as i64+2).await;
        let (selected_account,status)=rows.last().unwrap();
        assert_ne!(selected_account,account);
        assert_eq!(*status,AttemptStatus::Succeeded);
        let calls=harness.calls();
        assert_eq!(calls.len(),index+2);
        let call=calls.last().unwrap();
        assert_eq!(call["token"],selected_account.as_str());
        assert_eq!(call["body"],projected,"{protocol:?}: remove foreign ciphertext and upstream-local item IDs, preserving visible messages and completed tool pairing/results");
    }
    harness.complete(initial.clone()).await;
    let rows=harness.attempts(4).await;
    assert!(rows.iter().all(|(_,status)|*status==AttemptStatus::Succeeded));
    assert_eq!(rows[3].0,rows[1].0,"ordinary and safely projected history use the same remaining account");
    let calls=harness.calls(); assert_eq!(calls.len(),4);
    assert_eq!(calls[3]["body"],initial);
    assert!(calls[1..].iter().all(|call|call["token"]!=calls[0]["token"]));
    assert!(harness.api.requests().is_empty());
}

#[tokio::test]
async fn codex_native_listener_dispatches_registered_main_subagent_and_compaction() {
    let harness=Harness::new(ProviderFamily::OpenAi,1).await;
    let tokens=Arc::new(CallerTokens::default());
    let lease=tokens.start_session(identity(),None).unwrap();
    claude_request::announce(&lease,"native-session");
    let slot=ExecutorSlot::default(); slot.install(harness.executor.clone());
    let cancel=CancellationToken::new(); let _stop=cancel.clone().drop_guard();
    let listener=GatewayListener::start(ListenerConfig::default(),tokens,slot,cancel).unwrap();
    let endpoint=format!("http://{}/codex/responses",listener.addr());
    let body=json!({"model":"gpt-5.4","stream":true,"input":[{"role":"user","content":"private purpose comes from the bridge, not this task text"}]});
    let raw=serde_json::to_string(&body).unwrap();
    let response=reqwest::Client::new().post(&endpoint).bearer_auth(lease.token().secret.as_str())
        .header("x-noli-producer-session-id","native-session")
        .body(claude_request::tagged(&lease,"native-session",&raw)).send().await.unwrap();
    assert_eq!(response.status(),200); assert!(response.text().await.unwrap().contains("response.completed"));
    lease.producer_event("producer.session",&json!({"ompSessionId":"child","parentOmpSessionId":"native-session","agentKind":"sub","agentId":"fixture-child","epochEntryId":null,"ompVersion":"18.13.2","systemPrefix":null})).unwrap();
    let mut child=claude_request::facts("child");
    child["parentProducerSessionId"]=json!("native-session"); child["producerAgentId"]=json!("fixture-child"); child["requestClass"]=json!("subagent");
    let reference=lease.register_request("child",&child).unwrap();
    let response=reqwest::Client::new().post(&endpoint).bearer_auth(lease.token().secret.as_str())
        .header("x-noli-producer-session-id","child")
        .body(claude_request::tag(&raw,"child",Some(&reference))).send().await.unwrap();
    assert_eq!(response.status(),200); assert!(response.text().await.unwrap().contains("response.completed"));
    for kind in ["manual", "auto", "reactive"] {
        let mut compact=claude_request::facts("native-session");
        compact["requestClass"]=json!("compaction"); compact["compactionKind"]=json!(kind);
        lease.producer_event("producer.compaction",&json!({"ompSessionId":"native-session","phase":"begin","facts":compact,"dispatchSessionId":"native-session:side:compact"})).unwrap();
        let response=reqwest::Client::new().post(&endpoint).bearer_auth(lease.token().secret.as_str())
            .header("x-noli-producer-session-id","native-session:side:compact")
            .body(claude_request::tag(&raw,"native-session",None)).send().await.unwrap();
        assert_eq!(response.status(),200); assert!(response.text().await.unwrap().contains("response.completed"));
        lease.producer_event("producer.compaction",&json!({"ompSessionId":"native-session","phase":"end"})).unwrap();
    }
    assert!(harness.attempts(5).await.iter().all(|(account,status)|account=="account-0" && *status==AttemptStatus::Succeeded));
    let calls=harness.calls(); assert_eq!(calls.len(),5);
    assert_eq!(calls.iter().map(|call|call["purpose"].as_str().unwrap()).collect::<Vec<_>>(),["main","subagent","compaction","compaction","compaction"]);
    assert_ne!(calls[0]["session"],calls[1]["session"]); assert_eq!(calls[0]["session"],calls[2]["session"]);
    assert!(calls.iter().all(|call|call["body"]==body),"private tags and headers never enter the inference request");
    assert!(harness.api.requests().is_empty(),"every subscription purpose takes the owned native process, never provider HTTP");
}

#[tokio::test]
async fn responses_helpers_cannot_consume_main_reference_and_untagged_titles_use_native_auxiliary() {
    let harness = Harness::new(ProviderFamily::OpenAi, 1).await;
    let tokens = Arc::new(CallerTokens::default());
    let lease = tokens.start_session(identity(), None).unwrap();
    claude_request::announce(&lease, "native-session");
    let reference = lease.register_request("native-session", &claude_request::facts("native-session")).unwrap();
    let slot = ExecutorSlot::default(); slot.install(harness.executor.clone());
    let cancel = CancellationToken::new(); let _stop = cancel.clone().drop_guard();
    let listener = GatewayListener::start(ListenerConfig::default(), tokens, slot, cancel).unwrap();
    let endpoint = format!("http://{}/v1/responses", listener.addr());
    let body = json!({"model":"gpt-5.4","stream":true,"input":[{"role":"user","content":"an actual managed helper request"}]});
    let raw = serde_json::to_string(&body).unwrap();
    let tagged = claude_request::tag(&raw, "native-session", Some(&reference));
    let client = reqwest::Client::new();
    let missing = client.post(&endpoint).bearer_auth(lease.token().secret.as_str()).body(tagged.clone()).send().await.unwrap();
    assert_eq!(missing.status(), 401, "missing producer header cannot impersonate main from a shared body callback");
    let foreign = client.post(&endpoint).bearer_auth(lease.token().secret.as_str()).header("x-noli-producer-session-id", "foreign")
        .body(claude_request::tag(&raw, "foreign", Some(&reference))).send().await.unwrap();
    assert_eq!(foreign.status(), 401, "unregistered producer ownership remains unauthorized");
    assert!(harness.calls().is_empty());
    for session in ["native-session:side:conversation:btw", "01a1efd3-d51a-7490-8405-2aab3a0fa059"] {
        let response = client.post(&endpoint).bearer_auth(lease.token().secret.as_str()).header("x-noli-producer-session-id", session)
            .body(tagged.clone()).send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert!(response.text().await.unwrap().contains("response.completed"));
    }
    let title = client.post(&endpoint).bearer_auth(lease.token().secret.as_str()).header("x-noli-producer-session-id", "01a1efd3-d51a-7490-8405-2aab3a0fa060")
        .body(raw.clone()).send().await.unwrap();
    assert_eq!(title.status(), 200);
    assert!(title.text().await.unwrap().contains("response.completed"));
    let main = client.post(&endpoint).bearer_auth(lease.token().secret.as_str()).header("x-noli-producer-session-id", "native-session")
        .body(tagged).send().await.unwrap();
    assert_eq!(main.status(), 200, "the pending main reference remains admissible after all helpers");
    assert!(main.text().await.unwrap().contains("response.completed"));
    assert!(harness.attempts(4).await.iter().all(|(_, status)| *status == AttemptStatus::Succeeded));
    let calls = harness.calls();
    assert_eq!(calls.iter().map(|call| call["purpose"].as_str().unwrap()).collect::<Vec<_>>(), ["auxiliary", "auxiliary", "auxiliary", "main"]);
    assert!(calls.iter().all(|call| call["body"] == body));
    assert!(harness.api.requests().is_empty());
}

#[tokio::test]
async fn claude_signed_history_survives_same_model_account_failover() {
    let harness=Harness::new(ProviderFamily::Anthropic,2).await;
    let initial=json!({"model":"claude-sonnet-4-6","stream":true,"max_tokens":32,"messages":[{"role":"user","content":"original"}]});
    harness.complete(initial).await;
    harness.attempts(1).await;
    let first=harness.calls()[0]["token"].as_str().unwrap().to_owned();
    let key = harness.output_key(0);
    let now=noli_gateway::pricing::feed::now_ms();
    let candidate=RouteCandidate { account:AccountId::new(&first),requested_model:"claude-sonnet-4-6".into(),upstream_model:"claude-sonnet-4-6".into(),channel:Channel::Subscription,reason:ReasonCode::ColdPick(Default::default()) };
    harness.router.observe(&candidate,&AttemptObservation { result:AttemptResult::Failed { class:ErrorClass::QuotaExhausted { scope:QuotaScope::Credential,resets_ms:Some(now+3_600_000) },retry_after_ms:None },quota:None,affinity:None,ttft_ms:None,latency_ms:None,now_ms:now });
    let resumed=json!({"model":"claude-sonnet-4-6","stream":true,"max_tokens":32,"messages":[
        {"role":"user","content":"original"},
        {"role":"assistant","content":[{"type":"thinking","thinking":"private","signature":format!("opaque-native-signature-{key}")},
            {"type":"tool_use","id":format!("native-tool-id-{key}"),"name":"inspect","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":format!("native-tool-id-{key}"),"content":"OMP result"}]}]});
    let mut foreign=identity();
    foreign.kind=CallerKind::ManagedSession { thread_id:"foreign".into(),binding_id:"foreign".into(),native_session_id:"foreign".into() };
    let rejected:Vec<_>=tokio::time::timeout(Duration::from_secs(5),harness.executor.run(Arc::new(foreign),harness.request(resumed.clone()),CancellationToken::new()).items.collect()).await.unwrap();
    assert!(rejected.iter().any(|chunk|matches!(chunk,ClientChunk::Event(noli_gateway::canonical::StreamEvent::Error(_)))));
    assert_eq!(harness.calls().len(),1,"foreign callers cannot borrow observed thinking");
    let result=harness.complete(resumed.clone()).await;
    assert!(!result.iter().any(|chunk|matches!(chunk,ClientChunk::Event(noli_gateway::canonical::StreamEvent::Error(_)))));
    let calls=harness.calls();
    assert_eq!(calls.len(),2);
    assert_ne!(calls[1]["token"],first);
    assert_eq!(calls[1]["body"],resumed,"same-model signatures and tool IDs survive the account switch unchanged");
    assert!(harness.api.requests().is_empty());
}

#[tokio::test]
async fn native_definitive_rejection_falls_back_with_exact_attempt_accounting() {
    for family in [ProviderFamily::Anthropic, ProviderFamily::OpenAi] {
        for rejection in ["auth", "quota"] {
            let harness = Harness::new(family, 2).await;
            std::fs::write(harness.dir.path().join("calls.jsonl.reject"), rejection).unwrap();
            let body = if family == ProviderFamily::Anthropic {
                json!({"model":"claude-sonnet-4-6","stream":true,"max_tokens":32,"messages":[{"role":"user","content":"fallback without replay"}]})
            } else {
                json!({"model":"gpt-5.4","stream":true,"input":[{"role":"user","content":"fallback without replay"}]})
            };
            let chunks = harness.complete(body.clone()).await;
            assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(noli_gateway::canonical::StreamEvent::Error(_)))), "{family:?} {rejection} must recover before visible output");
            let rows = harness.attempts(2).await;
            assert_eq!(rows[0].1, AttemptStatus::FailedBeforeDelivery, "the rejection publishes no client bytes");
            assert_eq!(rows[1].1, AttemptStatus::Succeeded);
            assert_ne!(rows[0].0, rows[1].0, "safe rejection advances to a different account");
            let calls = harness.calls();
            assert_eq!(calls.len(), 2);
            assert!(calls.iter().all(|call| call["body"] == body));
            assert_eq!(calls.iter().map(|call| call["token"].as_str().unwrap()).collect::<Vec<_>>(), rows.iter().map(|(account, _)| account.as_str()).collect::<Vec<_>>(), "attempt rows retain exact dispatch account order");
            let mut expected_dispatches = Vec::new();
            if rejection == "quota" {
                expected_dispatches.push(json!({"id":calls[0]["id"],"token":calls[0]["token"],"status":"acknowledged"}));
                expected_dispatches.push(json!({"id":calls[0]["id"],"token":calls[0]["token"],"status":"rejected"}));
            }
            expected_dispatches.push(json!({"id":calls[1]["id"],"token":calls[1]["token"],"status":"acknowledged"}));
            assert_eq!(harness.dispatches(), expected_dispatches, "only definitive rejection releases an acknowledged dispatch");
            let text = chunks.iter().filter_map(|chunk| if let ClientChunk::Raw(bytes) = chunk { Some(String::from_utf8_lossy(bytes)) } else { None }).collect::<String>();
            assert_eq!(text.matches(if family == ProviderFamily::Anthropic { "NATIVE_REPLY" } else { "response.completed" }).count(), 1, "only the successful attempt publishes output");
            let usage: (i64, i64, i64) = harness.store.read(|db| db.query_row("SELECT SUM(input),SUM(output),SUM(cache_read) FROM attempts", [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)))
                .map_err(|error| noli_gateway::StoreError::Database(error.to_string()))).await.unwrap();
            // Codex input_tokens includes cached input; Anthropic reports only
            // uncached input there. The ledger normalizes both to uncached input.
            let input=if family==ProviderFamily::Anthropic { 7 } else { 4 };
            assert_eq!(usage, (input, 2, 3), "rejected attempts cannot fabricate or duplicate usage");
            let reported:Vec<(Option<i64>,Option<i64>,Option<i64>,String,String,String)>=harness.store.read(|db| {
                let mut query=db.prepare("SELECT input,output,cache_read,input_quality,output_quality,cache_read_quality FROM attempts ORDER BY rowid")
                    .map_err(|error|noli_gateway::StoreError::Database(error.to_string()))?;
                let rows=query.query_map([],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)))
                    .map_err(|error|noli_gateway::StoreError::Database(error.to_string()))?
                    .collect::<Result<Vec<_>,_>>().map_err(|error|noli_gateway::StoreError::Database(error.to_string()))?;
                Ok(rows)
            }).await.unwrap();
            assert_eq!(reported,vec![
                (None,None,None,"unknown".into(),"unknown".into(),"unknown".into()),
                (Some(input),Some(2),Some(3),"reported".into(),"reported".into(),"reported".into()),
            ],"only the successful account has provider-reported usage; rejection stays unknown, not estimated or zero-filled");
            assert!(harness.api.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn native_ambiguous_dispatch_never_replays_on_another_account() {
    for family in [ProviderFamily::Anthropic, ProviderFamily::OpenAi] {
        let harness = Harness::new(family, 2).await;
        std::fs::write(harness.dir.path().join("calls.jsonl.reject"), "ambiguous").unwrap();
        let body = if family == ProviderFamily::Anthropic {
            json!({"model":"claude-sonnet-4-6","stream":true,"max_tokens":32,"messages":[{"role":"user","content":"ambiguous dispatch"}]})
        } else {
            json!({"model":"gpt-5.4","stream":true,"input":[{"role":"user","content":"ambiguous dispatch"}]})
        };
        let chunks = harness.complete(body).await;
        assert!(chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(noli_gateway::canonical::StreamEvent::Error(_)))));
        assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Raw(_))));
        let rows = harness.attempts(1).await;
        assert_eq!(rows[0].1, AttemptStatus::FailedBeforeDelivery, "dispatch acceptance is not client delivery");
        let calls = harness.calls();
        assert_eq!(calls.len(), 1, "unknown downstream acceptance fences account fallback");
        assert_eq!(calls[0]["token"].as_str().unwrap(), rows[0].0);
        assert_eq!(harness.dispatches(), [json!({"id":calls[0]["id"],"token":calls[0]["token"],"status":"acknowledged"})], "the sole ambiguous attempt really crossed the dispatch fence");
        assert!(harness.api.requests().is_empty());
    }
}
