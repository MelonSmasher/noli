//! Synthetic JSONL transport, real GatewayExecutor/NativeAdapter/host. No OMP,
//! external provider, user credentials or direct subscription HTTP is involved.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]

use super::*;
use async_trait::async_trait;
use noli_gateway::{AccountRecord, AccountState, AccountStore};
use noli_gateway::auth::{AccessGrant, AccessProvider, AuthError, AuthHeader, CredentialVault, OAuthTokenSet, SecretMaterial};
use noli_gateway::catalog::CatalogStore;
use noli_gateway::exec::{ExecutionSnapshot, ExecutionSource, GatewayExecutor};
use noli_gateway::ids::{AccountId, AttemptId};
use noli_gateway::ledger::store::GatewayStore;
use noli_gateway::policy::{ModelRef, RoleRoute, RoutingPolicy, ScheduleMode};
use noli_gateway::provider::{Channel, DiscoveredModel, ProviderError, ProviderFamily,
    native_cli::{NativeAdapter, NativeClientHost, NativeRuntime, NativeRuntimeResolver}, openai::OpenAiAdapter};
use noli_gateway::router::{AttemptObservation, Busy, ConcurrencyPermit, ReasonCode, RouteCandidate, RouteError, RouteRequest, Router};
use serde_json::Value;
use std::path::PathBuf;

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
struct Access(AccessGrant);
#[async_trait]
impl AccessProvider for Access {
    async fn access(&self, _: &AccountId) -> Result<AccessGrant, AuthError> { Ok(self.0.clone()) }
    fn invalidate(&self, _: &AccountId) {}
    fn current_generation(&self, _: &AccountId) -> Option<noli_gateway::auth::refresh::CredentialGeneration> { Some(self.0.generation) }
    fn persistent_generation(&self, _: &AccountId) -> Option<noli_gateway::auth::refresh::CredentialGeneration> { Some(self.0.generation) }
}
struct Source {
    snapshot: ExecutionSnapshot,
    tokens: Arc<parking_lot::Mutex<Arc<CallerTokens>>>,
    debited: Arc<parking_lot::Mutex<Vec<Arc<CallerIdentity>>>>,
}
#[async_trait]
impl ExecutionSource for Source {
    async fn snapshot(&self) -> Result<ExecutionSnapshot, GatewayError> { Ok(self.snapshot.clone()) }
    async fn debit(&self, caller: &Arc<CallerIdentity>, _: &AttemptId) -> Result<(), GatewayError> {
        assert!(self.tokens.lock().caller(caller).is_some(), "task capability outlives terminal accounting");
        self.debited.lock().push(caller.clone());
        Ok(())
    }
}
struct Routes(AccountId);
impl Router for Routes {
    fn plan(&self, request: &RouteRequest<'_>) -> Result<Vec<RouteCandidate>, RouteError> {
        Ok(vec![RouteCandidate { account: self.0.clone(), requested_model: request.model.into(),
            upstream_model: request.model.into(), channel: Channel::Subscription, reason: ReasonCode::ColdPick(ScheduleMode::Balanced) }])
    }
    fn admit(&self, candidate: &RouteCandidate) -> Result<ConcurrencyPermit, Busy> { Ok(ConcurrencyPermit::unlimited(candidate.account.clone())) }
    fn observe(&self, _: &RouteCandidate, _: &AttemptObservation) {}
}

pub(crate) struct Fixture {
    _directory: tempfile::TempDir,
    pub(crate) client: GatewayClient,
    pub(crate) store: Arc<GatewayStore>,
    tokens: Arc<parking_lot::Mutex<Arc<CallerTokens>>>,
    debited: Arc<parking_lot::Mutex<Vec<Arc<CallerIdentity>>>>,
    capture: PathBuf,
    slot: ExecutorSlot,
    cancel: CancellationToken,
    _host: Arc<NativeClientHost>,
}
impl Drop for Fixture { fn drop(&mut self) { self.cancel.cancel(); self.tokens.lock().shutdown(); } }
impl Fixture {
    pub(crate) async fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let node = std::env::var_os("NOLI_NATIVE_TEST_NODE").map(PathBuf::from).or_else(||
            std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|entry| entry.join("node")).find(|path| path.is_file())))
            .expect("native helper tests require Node or NOLI_NATIVE_TEST_NODE");
        let node = std::fs::canonicalize(node).unwrap();
        let capture = directory.path().join("requests.jsonl");
        let script = directory.path().join("fixture.mjs");
        let source = r#"
import readline from 'node:readline';
import fs from 'node:fs';
let cycles=0;
const pending=new Map();
const send=value=>process.stdout.write(JSON.stringify(value)+'\n');
readline.createInterface({input:process.stdin}).on('line',async line=>{
 const {id,method,params}=JSON.parse(line);
 if(method==='ackDispatch'){pending.get(id)?.();pending.delete(id);return;}
 if(method!=='infer'){send({id,result:null});return;}
 fs.appendFileSync(CAPTURE,JSON.stringify({...params,cycles:++cycles})+'\n');
 const ack=new Promise(resolve=>pending.set(id,resolve));
 send({id,event:{type:'input_status',id:params.id,status:'dispatched'}});
 await ack;
 const started={type:'response.created',response:{id:'resp-helper-'+params.id,model:params.model,status:'in_progress',output:[]}};
 send({id,event:{type:'sse',id:params.id,data:'event: response.created\ndata: '+JSON.stringify(started)+'\n\n'}});
 if(params.model==='helper-hang')return;
 const text=params.model==='helper-judge'?'{"candidate":0,"reason":"The measured pair fits this task."}':params.model==='helper-title'?'Native helper title':'fix: fixed isolated helper context';
 const item={type:'message',id:'msg-helper-'+params.id,role:'assistant',status:'completed',content:[{type:'output_text',text,annotations:[]}]};
 for(const frame of [
  {type:'response.output_item.added',output_index:0,item:{...item,status:'in_progress',content:[]}},
  {type:'response.output_text.delta',output_index:0,content_index:0,item_id:item.id,delta:text},
  {type:'response.output_item.done',output_index:0,item},
  {type:'response.completed',response:{id:started.response.id,model:params.model,status:'completed',output:[item],usage:{input_tokens:11,output_tokens:3,input_tokens_details:{cached_tokens:0}}}}
 ])send({id,event:{type:'sse',id:params.id,data:'event: '+frame.type+'\ndata: '+JSON.stringify(frame)+'\n\n'}});
 send({id,event:{type:'complete',id:params.id}});
 send({id,result:null});
});
"#;
        std::fs::write(&script, source.replace("CAPTURE", &serde_json::to_string(&capture).unwrap())).unwrap();
        let runtime = directory.path().join("runtime");
        let quote = |path: &std::path::Path| format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''"));
        std::fs::write(&runtime, format!("#!/bin/sh\nexec {} {}\n", quote(&node), quote(&script))).unwrap();
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        let vault = Arc::new(super::super::vault::SecretStoreVault::new(Arc::new(crate::secrets::FileStore::new(directory.path().join("secrets.json")))));
        let id = AccountId::new(uuid::Uuid::new_v4().to_string());
        let secret = noli_gateway::SecretRef::for_account(&id);
        vault.put(&secret, &SecretMaterial::OAuth(OAuthTokenSet { access: "synthetic-native-helper".to_owned().into(),
            refresh: None, id_token: None, expires_ms: i64::MAX, scopes: Default::default(), extra: Default::default() })).await.unwrap();
        let generation = vault.snapshot(&secret).await.unwrap().unwrap().1.unwrap();
        let host = Arc::new(NativeClientHost::new(directory.path().join("profiles"), Arc::new(Runtime(runtime)), vault));
        let adapter = Arc::new(NativeAdapter::new(Arc::new(OpenAiAdapter::new().unwrap()), host.clone()));
        let store = Arc::new(GatewayStore::open(&directory.path().join("gateway")).unwrap());
        let record = AccountRecord { id: id.clone(), family: ProviderFamily::OpenAi, channel: Channel::Subscription,
            label: "Synthetic subscription".into(), plan: None, secret, state: AccountState::Ready,
            origin: MachineId::new("helpers"), sync: noli_gateway::SecretSyncScope::ThisMachine, created_ms: 0, updated_ms: 0 };
        store.upsert(record.clone()).unwrap();
        let catalog = CatalogStore::new(store.clone());
        catalog.register(adapter.clone()).unwrap();
        let now = noli_gateway::pricing::feed::now_ms();
        store.save_catalog_snapshot(&id, now, Some(["helper-title", "helper-judge", "helper-commit", "helper-hang"].into_iter()
            .map(|model| DiscoveredModel { id: model.into(), display_name: None, capabilities: Some(noli_gateway::provider::ModelCapabilities {
                context_window: Some(64_000), max_output_tokens: Some(4096), controls: Some(Default::default()), ..Default::default()
            }) }).collect())).unwrap();
        let mut policy = RoutingPolicy::default();
        for (role, model) in [("title", "helper-title"), ("judge", "helper-judge"), ("commit", "helper-commit"), ("smol", "helper-hang")] {
            policy.roles.insert(RoleName::new(role), RoleRoute { primary: ModelRef::new(model), effort: None, fallbacks: vec![] });
        }
        let mut providers = noli_gateway::ProviderRegistry::new(); providers.register(adapter).unwrap();
        let tokens = Arc::new(parking_lot::Mutex::new(Arc::new(CallerTokens::default())));
        let debited = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let source = Source { snapshot: ExecutionSnapshot { policy: Arc::new(policy), catalog: Arc::new(catalog.snapshot(now).unwrap()),
            accounts: [(id.clone(), record)].into(), providers, router: Arc::new(Routes(id)), rounds: 1 }, tokens: tokens.clone(), debited: debited.clone() };
        let slot = ExecutorSlot::default();
        slot.install(Arc::new(GatewayExecutor { origin: MachineId::new("helpers"), source: Arc::new(source), ledger: store.clone(),
            access: Arc::new(Access(AccessGrant { header: AuthHeader::Bearer("synthetic-native-helper".to_owned().into()),
                expires_ms: Some(i64::MAX), generation, scopes: Default::default() })),
            images: noli_gateway::images::ImageProcessor::new(store.clone(), Default::default()).unwrap(),
            timeouts: noli_gateway::exec::ExecutionTimeouts::uniform(Duration::from_secs(10)), keepalive: Duration::from_secs(1) }));
        let cancel = CancellationToken::new();
        let client = GatewayClient::new(MachineId::new("helpers"), tokens.lock().clone(), slot.clone(), cancel.clone(), Duration::from_secs(30));
        Self { _directory: directory, client, store, tokens, debited, capture, slot, cancel, _host: host }
    }
    pub(crate) fn captures(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.capture).unwrap_or_default().lines().map(|line| serde_json::from_str(line).unwrap()).collect()
    }
    pub(crate) async fn settled(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let done = { let callers = self.debited.lock(); callers.len() == count && callers.iter().all(|caller| self.tokens.lock().caller(caller).is_none()) };
                if done { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("accounting completes before task capabilities are revoked");
    }
}

#[tokio::test]
async fn subscription_commit_title_and_repeated_tasks_have_isolated_auxiliary_contexts() {
    let mut fixture = Fixture::new().await;
    for task in ["same-thread", "same-thread", "other-thread"] {
        assert_eq!(crate::background::commit_message(&fixture.client, task.into(), "+change".into()).await.unwrap(), "fix: fixed isolated helper context");
    }
    assert_eq!(crate::titles::generate(&fixture.client, "same-thread".into(), "First prompt before OMP exists").await.unwrap(), "Native helper title");
    fixture.settled(4).await;
    let old_client = fixture.client.clone();
    fixture.tokens.lock().shutdown();
    *fixture.tokens.lock() = Arc::new(CallerTokens::default());
    fixture.client = GatewayClient::new(MachineId::new("helpers"), fixture.tokens.lock().clone(), fixture.slot.clone(), fixture.cancel.clone(), Duration::from_secs(30));
    assert!(crate::background::commit_message(&old_client, "same-thread".into(), "+stale".into()).await.is_err());
    assert_eq!(crate::background::commit_message(&fixture.client, "same-thread".into(), "+restart".into()).await.unwrap(), "fix: fixed isolated helper context");
    fixture.settled(5).await;
    let captures = fixture.captures();
    assert_eq!(captures.len(), 5, "stale capabilities cannot reach a native worker");
    let sessions: std::collections::BTreeSet<_> = captures.iter().map(|capture| capture["session"].as_str().unwrap()).collect();
    assert_eq!(sessions.len(), captures.len(), "neither repeated task IDs nor restart reuse helper history");
    for capture in &captures {
        assert_eq!(capture["purpose"], "auxiliary");
        assert_eq!(capture["cycles"], 1, "each task owns a fresh native worker/conversation");
        assert_ne!(capture["session"], "same-thread");
        assert_eq!(capture["body"]["input"].as_array().unwrap().len(), 1, "only this task's prompt is sent");
    }
    let callers = fixture.debited.lock();
    assert!(matches!(&callers[0].kind, CallerKind::Background { component: Component::CommitMessage, task_id } if task_id == "same-thread"));
    assert!(matches!(&callers[3].kind, CallerKind::Background { component: Component::ThreadTitle, task_id } if task_id == "same-thread"));
    drop(callers);
    let counts = fixture.store.read(|connection| connection.query_row("SELECT COUNT(*), SUM(status='succeeded'), SUM(input), SUM(output) FROM attempts", [],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?)))
        .map_err(|_| noli_gateway::StoreError::Corrupt("native helper usage".into()))).await.unwrap();
    assert_eq!(counts, (5, 5, 55, 15));
}

#[tokio::test]
async fn cancelled_native_helper_releases_its_task_capability() {
    let fixture = Fixture::new().await;
    let task = tokio::spawn({ let client = fixture.client.clone(); async move {
        crate::background::complete(&client, Component::Other("cancel-test".into()), "cancelled-task".into(), "smol", "system", "prompt".into(), Duration::from_secs(20)).await
    }});
    tokio::time::timeout(Duration::from_secs(5), async {
        while fixture.captures().is_empty() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.expect("helper reaches native dispatch");
    fixture.cancel.cancel();
    assert!(tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap().is_err());
    fixture.settled(1).await;
    assert!(crate::background::commit_message(&fixture.client, "after-stop".into(), "+change".into()).await.is_err());
    assert_eq!(fixture.captures().len(), 1);
}
