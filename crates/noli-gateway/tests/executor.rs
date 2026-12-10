#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, Method, StatusCode};
use noli_gateway::accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope};
use noli_gateway::auth::{AccessGrant, AccessProvider, AuthError, AuthHeader, SecretRef};
use noli_gateway::caller::{CallerIdentity, CallerKind, Component, TokenScope};
use noli_gateway::canonical::{ErrorClass, GatewayError, StreamEvent, WireProtocol};
use noli_gateway::catalog::CatalogStore;
use noli_gateway::exec::{
    ClientChunk, ClientOperation, ClientRequest, ClientTransport, ExecutionSnapshot,
    ExecutionSource, Executor, GatewayExecutor,
};
use noli_gateway::ids::{AccountId, MachineId};
use noli_gateway::ledger::store::GatewayStore;
use noli_gateway::policy::{ModelRef, RoleName, RoleRoute, RoutingPolicy, ScheduleMode};
use noli_gateway::provider::openai::{OpenAiAdapter, OpenAiEndpoints};
use noli_gateway::provider::{Channel, DiscoveredModel, ProviderAdapter, ProviderRegistry};
use noli_gateway::router::{
    AttemptObservation, Busy, ConcurrencyPermit, ReasonCode, RouteCandidate, RouteError,
    RouteRequest, Router,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use support::mock_upstream::{MockUpstream, Reply, SseEvent};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Source(ExecutionSnapshot);
#[async_trait]
impl ExecutionSource for Source {
    async fn snapshot(&self) -> Result<ExecutionSnapshot, GatewayError> {
        Ok(self.0.clone())
    }
    async fn debit(
        &self,
        _: &Arc<CallerIdentity>,
        _: &noli_gateway::AttemptId,
    ) -> Result<(), GatewayError> {
        Ok(())
    }
}
struct Access {
    calls: Mutex<Vec<AccountId>>,
    headers: BTreeMap<AccountId, AuthHeader>,
    /// Accounts whose credential another machine must refresh first, with
    /// their current credential generation.
    awaiting_refresh: Mutex<BTreeMap<AccountId, noli_gateway::auth::refresh::CredentialGeneration>>,
}
fn fixture_generation(account: &AccountId) -> noli_gateway::auth::refresh::CredentialGeneration {
    use sha2::{Digest, Sha256};
    let digest=Sha256::digest(account.as_str().as_bytes());
    let mut revision=[0;16];
    revision.copy_from_slice(&digest[..16]);
    noli_gateway::auth::refresh::CredentialGeneration::from_revision(uuid::Uuid::from_bytes(revision))
}
#[async_trait]
impl AccessProvider for Access {
    async fn access(&self, account: &AccountId) -> Result<AccessGrant, AuthError> {
        self.calls.lock().push(account.clone());
        if self.awaiting_refresh.lock().contains_key(account) {
            return Err(AuthError::AwaitingRefresh(account.clone()));
        }
        Ok(AccessGrant { generation: fixture_generation(account), scopes: Default::default(), header: self.headers.get(account).unwrap().clone(),
        expires_ms: None,  })
    }
    fn current_generation(&self, account: &AccountId) -> Option<noli_gateway::auth::refresh::CredentialGeneration> {
        self.awaiting_refresh.lock().get(account).copied()
            .or_else(|| self.headers.contains_key(account).then(|| fixture_generation(account)))
    }
    fn invalidate(&self, _: &AccountId) {}
}

/// Synthetic private JSONL runtime for policy/executor tests. The loopback
/// HTTP server is a test script source, never a production native fallback.
#[cfg(unix)]
mod native_fixture {
    use super::*;
    use noli_gateway::{auth::{CredentialVault,OAuthTokenSet,SecretMaterial,VaultError,RejectionCheck},provider::{ProviderError,ProviderFamily,native_cli::{NativeAdapter,NativeClientHost,NativeRuntime,NativeRuntimeResolver}}};
    use std::path::{Path,PathBuf};
    struct Vault(Arc<Access>);
    #[async_trait]
    impl CredentialVault for Vault {
        async fn get(&self,key:&SecretRef)->Result<Option<SecretMaterial>,VaultError> {
            let Some(id)=key.account() else { return Ok(None); };
            let Some(AuthHeader::Bearer(token))=self.0.headers.get(&id) else { return Ok(None); };
            Ok(Some(SecretMaterial::OAuth(OAuthTokenSet{access:token.clone(),refresh:None,id_token:None,expires_ms:i64::MAX,scopes:Default::default(),extra:Default::default()})))
        }
        async fn snapshot(&self,key:&SecretRef)->Result<Option<(SecretMaterial,Option<noli_gateway::auth::refresh::CredentialGeneration>)>,VaultError> {
            Ok(self.get(key).await?.map(|material|(material,key.account().map(|id|fixture_generation(&id)))))
        }
        async fn put(&self,_:&SecretRef,_:&SecretMaterial)->Result<(),VaultError> { Err(VaultError::Unavailable("read-only fixture".into())) }
        async fn put_if(&self,_:&SecretRef,_:&SecretMaterial,_:RejectionCheck)->Result<bool,VaultError> { Ok(false) }
        async fn delete(&self,_:&SecretRef)->Result<(),VaultError> { Err(VaultError::Unavailable("read-only fixture".into())) }
    }
    struct Resolver(PathBuf);
    #[async_trait]
    impl NativeRuntimeResolver for Resolver {
        async fn resolve(&self,_:ProviderFamily,cancel:&CancellationToken)->Result<NativeRuntime,ProviderError> {
            if cancel.is_cancelled(){return Err(ProviderError::Cancelled);}
            Ok(NativeRuntime{runtime:self.0.clone(),executable:self.0.clone(),sdk_module:None,retention:None})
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
    pub async fn create(mock:&MockUpstream,policy:RoutingPolicy)->(Fixture,Arc<NativeAdapter>) {
        use std::os::unix::fs::PermissionsExt;
        let mut fixture=Fixture::new(mock,policy,1);
        let node=std::env::var_os("NOLI_NATIVE_TEST_NODE").map(PathBuf::from).or_else(||std::env::var_os("PATH").and_then(|path|std::env::split_paths(&path).map(|dir|dir.join("node")).find(|path|path.is_file()))).expect("native executor fixture requires Node");
        let node=std::fs::canonicalize(node).unwrap();
        let script=fixture._dir.path().join("native-policy-fixture.mjs");
        std::fs::write(&script,format!(r#"
import readline from 'node:readline';
process.umask(0o077);
let token;
const acknowledgements=new Map();
const send=value=>process.stdout.write(JSON.stringify(value)+'\n');
readline.createInterface({{input:process.stdin}}).on('line',async line=>{{
 const {{id,method,params}}=JSON.parse(line);
 if(method==='ackDispatch'){{acknowledgements.get(id)?.();return;}}
 if(method==='initialize'){{send({{id,result:null}});return;}}
 if(method==='importCredentials'){{if(params.allowRefresh!==false||params.data.tokens.refresh_token)throw new Error();token=params.data.tokens.access_token;send({{id,result:null}});return;}}
 if(method!=='infer')throw new Error();
 if(JSON.stringify(params.body).includes('NATIVE_BODY_REFUSAL')){{send({{id,error:{{code:'unsupported_metadata',class:'unsupported'}}}});return;}}
 const dispatched=new Promise(resolve=>acknowledgements.set(id,resolve));
 send({{id,event:{{type:'input_status',status:'dispatched'}}}});
 await dispatched;acknowledgements.delete(id);
 if(JSON.stringify(params.body).includes('NATIVE_BROKEN_STREAM')){{send({{id,event:{{type:'sse',id:params.id,data:'data: '+JSON.stringify({{type:'response.created',response:{{id:'broken',model:'gpt-5.4',status:'in_progress',output:[]}}}})+'\n\n'}}}});send({{id,error:{{code:'native_duplicate_response',class:'transient'}}}});return;}}
 let response;
 try {{response=await fetch({endpoint},{{method:'POST',headers:{{'content-type':'application/json','authorization':'Bearer '+token}},body:JSON.stringify(params.body)}});}}
 catch {{send({{id,error:{{code:'transport_failed',class:'transient',status:502}}}});return;}}
 if(!response.ok){{send({{id,event:{{type:'input_status',status:'rejected'}}}});send({{id,error:{{code:'quota_exceeded',class:'quota',status:response.status}}}});return;}}
 let text;
 try {{text=await response.text();}}
 catch {{send({{id,error:{{code:'transport_failed',class:'transient',status:502}}}});return;}}
 for(const frame of text.split('\n\n').filter(frame=>frame.trim()))send({{id,event:{{type:'sse',id:params.id,data:frame+'\n\n'}}}});
 send({{id,event:{{type:'complete',id:params.id}}}});send({{id,result:null}});
}});
"#,endpoint=serde_json::to_string(&format!("{}/responses",mock.base_url())).unwrap())).unwrap();
        fn quote(path:&Path)->String{format!("'{}'",path.to_str().unwrap().replace('\'',"'\\''"))}
        let runtime=fixture._dir.path().join("native-policy-runtime");
        std::fs::write(&runtime,format!("#!/bin/sh\nexec {} {}\n",quote(&node),quote(&script))).unwrap();
        std::fs::set_permissions(&runtime,std::fs::Permissions::from_mode(0o700)).unwrap();
        let access=Arc::new(Access{calls:Mutex::default(),awaiting_refresh:Mutex::default(),headers:[(AccountId::new("account-0"),AuthHeader::Bearer("synthetic-a".to_owned().into())),(AccountId::new("account-1"),AuthHeader::Bearer("synthetic-b".to_owned().into()))].into()});
        fixture.executor.access=access.clone();fixture.access=access.clone();
        let host=Arc::new(NativeClientHost::new(fixture._dir.path().join("native-profiles"),Arc::new(Resolver(runtime)),Arc::new(Vault(access))));
        let api=OpenAiAdapter::with_endpoints(OpenAiEndpoints{api:format!("{}/",mock.base_url()).parse().unwrap()}).unwrap().with_replay_store(fixture.store.clone());
        let adapter=Arc::new(NativeAdapter::new(Arc::new(api),host));
        let mut snapshot=fixture.executor.source.snapshot().await.unwrap();
        for record in snapshot.accounts.values_mut(){record.channel=Channel::Subscription;fixture.store.upsert(record.clone()).unwrap();}
        let catalog=CatalogStore::new(fixture.store.clone());catalog.register(adapter.clone()).unwrap();
        snapshot.catalog=Arc::new(catalog.snapshot(2).unwrap());
        fixture.router=Arc::new(FakeRouter{catalog:snapshot.catalog.clone(),rounds:Mutex::default(),admitted:Mutex::default(),observed:Mutex::default()});
        snapshot.router=fixture.router.clone();
        snapshot.providers.replace(adapter.clone());
        fixture.executor.source=Arc::new(Source(snapshot));
        (fixture,adapter)
    }
}
struct FakeRouter {
    catalog: Arc<noli_gateway::catalog::Catalog>,
    rounds: Mutex<Vec<u32>>,
    admitted: Mutex<Vec<AccountId>>,
    observed: Mutex<Vec<AttemptObservation>>,
}
impl Router for FakeRouter {
    fn plan(&self, request: &RouteRequest<'_>) -> Result<Vec<RouteCandidate>, RouteError> {
        self.rounds.lock().push(request.round);
        let models = self
            .catalog
            .resolve(request.model, &request.caller.scope, request.now_ms)
            .map_err(|_| RouteError::ModelNotFound)?;
        Ok(models
            .iter()
            .filter(|model| !request.tried.contains(&model.account))
            .filter(|model| request.required_account.is_none_or(|account| account == &model.account))
            .map(|model| RouteCandidate {
                account: model.account.clone(),
                requested_model: model.requested_model.clone(),
                upstream_model: model.upstream_model.clone(),
                channel: model.channel.clone(),
                reason: ReasonCode::ColdPick(ScheduleMode::Balanced),
            })
            .collect())
    }
    fn admit(&self, candidate: &RouteCandidate) -> Result<ConcurrencyPermit, Busy> {
        self.admitted.lock().push(candidate.account.clone());
        Ok(ConcurrencyPermit::unlimited(candidate.account.clone()))
    }
    fn observe(&self, _: &RouteCandidate, observation: &AttemptObservation) {
        self.observed.lock().push(observation.clone());
    }
}
struct Fixture {
    _dir: tempfile::TempDir,
    store: Arc<GatewayStore>,
    executor: GatewayExecutor,
    router: Arc<FakeRouter>,
    access: Arc<Access>,
}
impl Fixture {
    fn new(mock: &MockUpstream, policy: RoutingPolicy, rounds: u32) -> Self {
        let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
        let adapter = Arc::new(
            OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: url.clone() })
            .unwrap(),
        );
        Self::with_provider(
            adapter,
            &["gpt-5.4", "gpt-5.3-codex", "gpt-image-1"],
            policy,
            rounds,
        )
    }
    fn with_provider(
        adapter: Arc<dyn ProviderAdapter>,
        models: &[&str],
        policy: RoutingPolicy,
        rounds: u32,
    ) -> Self {
        Self::with_accounts(
            &[
                (adapter.clone(), Channel::ApiKey { workspace_id: None }, models),
                (adapter, Channel::ApiKey { workspace_id: None }, models),
            ],
            policy,
            rounds,
        )
    }
    fn with_accounts(
        entries: &[(Arc<dyn ProviderAdapter>, Channel, &[&str])],
        policy: RoutingPolicy,
        rounds: u32,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let catalog = CatalogStore::new(store.clone());
        let mut providers = ProviderRegistry::new();
        let mut accounts = BTreeMap::new();
        for (index, (adapter, channel, models)) in entries.iter().enumerate() {
            if providers.get(adapter.family()).is_none() {
                catalog.register(adapter.clone()).unwrap();
                providers.register(adapter.clone()).unwrap();
            }
            let name = format!("account-{index}");
            let id = AccountId::new(&name);
            let record = AccountRecord {
                id: id.clone(),
                family: adapter.family(),
                channel: channel.clone(),
                label: name,
                plan: None,
                secret: SecretRef::for_account(&id),
                state: AccountState::Ready,
                origin: MachineId::new("machine"),
                sync: SecretSyncScope::ThisMachine,
                created_ms: 0,
                updated_ms: 0,
            };
            store.upsert(record.clone()).unwrap();
            store
                .save_catalog_snapshot(
                    &id,
                    1,
                    Some(
                        models
                            .iter()
                            .copied()
                            .map(|model| DiscoveredModel {
                                id: model.into(),
                                display_name: None,
                                capabilities: adapter.capabilities(&record, model),
                            })
                            .collect(),
                    ),
                )
                .unwrap();
            accounts.insert(id, record);
        }
        store.set_policy(0, policy.clone()).unwrap();
        let catalog = Arc::new(catalog.snapshot(2).unwrap());
        let router = Arc::new(FakeRouter {
            catalog: catalog.clone(),
            rounds: Mutex::new(Vec::new()),
            observed: Mutex::new(Vec::new()),
            admitted: Mutex::new(Vec::new()),
        });
        let access = Arc::new(Access {
            calls: Mutex::new(Vec::new()),
            awaiting_refresh: Mutex::default(),
            headers: accounts.iter().map(|(id, account)| {
                let header = if account.family == noli_gateway::provider::ProviderFamily::Anthropic
                    && matches!(account.channel, Channel::ApiKey { .. })
                {
                    AuthHeader::Header {
                        name: http::HeaderName::from_static("x-api-key"),
                        value: "executor-fixture".to_owned().into(),
                    }
                } else {
                    AuthHeader::Bearer("executor-fixture".to_owned().into())
                };
                (id.clone(), header)
            }).collect(),
        });
        let source = Source(ExecutionSnapshot {
            policy: Arc::new(policy),
            catalog,
            accounts,
            providers,
            router: router.clone(),
            rounds,
        });
        let executor = GatewayExecutor {
            origin: MachineId::new("machine"),
            source: Arc::new(source),
            ledger: store.clone(),
            access: access.clone(),
            images: noli_gateway::images::ImageProcessor::new(store.clone(), Default::default())
                .unwrap(),
            timeouts: noli_gateway::exec::ExecutionTimeouts::uniform(Duration::from_secs(10)),
            keepalive: Duration::from_secs(1),
        };
        Self {
            _dir: dir,
            store,
            executor,
            router,
            access,
        }
    }
    fn mixed(
        mock: &MockUpstream,
        first_protocol: WireProtocol,
        first_controls: noli_gateway::provider::ModelControls,
        openai: bool,
        policy: RoutingPolicy,
        rounds: u32,
    ) -> Self {
        use noli_gateway::provider::openai_compat::{CompatibleModel, OpenAiCompatibleAdapter};
        let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
        let mut compatible = OpenAiCompatibleAdapter::new().unwrap();
        compatible
            .set_models(
                url.clone(),
                vec![CompatibleModel {
                    id: "gpt-5.4".into(),
                    protocol: first_protocol,
                    capabilities: noli_gateway::provider::ModelCapabilities {
                        controls: Some(first_controls),
                        ..noli_gateway::provider::openai_compat::default_capabilities()
                    },
                }],
            )
            .unwrap();
        let mut entries: Vec<(Arc<dyn ProviderAdapter>, Channel, &[&str])> = vec![(
            Arc::new(compatible),
            Channel::Custom { base_url: url.clone() },
            &["gpt-5.4"],
        )];
        if openai {
            entries.push((
                Arc::new(
                    OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: url.clone() })
                    .unwrap(),
                ),
                Channel::ApiKey { workspace_id: None },
                &["gpt-5.4"],
            ));
        }
        Self::with_accounts(&entries, policy, rounds)
    }
    fn rows(&self) -> Vec<(String, Option<u16>)> {
        let conn = rusqlite::Connection::open(self.store.path()).unwrap();
        conn.prepare("SELECT status, http_status FROM attempts ORDER BY started_ms,n")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}
fn caller(managed: bool) -> Arc<CallerIdentity> {
    Arc::new(CallerIdentity {
        machine: MachineId::new("machine"),
        kind: if managed {
            CallerKind::ManagedSession {
                thread_id: "thread".into(),
                binding_id: "binding".into(),
                native_session_id: "session".into(),
            }
        } else {
            CallerKind::Background {
                component: Component::ThreadTitle,
                task_id: "task".into(),
            }
        },
        scope: TokenScope {
            models: None,
            budget_usd_micros: None,
            expires_ms: i64::MAX,
        },
    })
}
fn request(streaming: bool) -> ClientRequest {
    let body =
        Bytes::from(json!({"model":"gpt-5.4","input":"hello","stream":streaming}).to_string());
    let canonical =
        noli_gateway::protocol::parse_request(WireProtocol::OpenAiResponses, &body, None).unwrap();
    ClientRequest {
        protocol: WireProtocol::OpenAiResponses,
        body,
        operation: ClientOperation::Generate(canonical),
        transport: ClientTransport::Http,
        role: None,
        route: None,
        affinity: None,
        subagent_hint: None,
        project_id: None,
        forward_headers: HeaderMap::new(),
        client_frames: None,
        session: None,
        native: None,
        termination: Default::default(),
    }
}
fn success() -> Reply {
    Reply::json(
        StatusCode::OK,
        &json!({"id":"response-ok","model":"gpt-5.4","status":"completed","output":[],"usage":{"input_tokens":10,"output_tokens":2}}),
    )
}
fn start() -> Value {
    json!({"type":"response.created","response":{"id":"response-one","model":"gpt-5.4","status":"in_progress","output":[]}})
}
fn delta() -> Value {
    json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"delta":"once"})
}
fn prefix() -> Bytes {
    Bytes::from(format!("data: {}\n\ndata: {}\n\n", start(), delta()))
}
async fn collect(fixture: &Fixture, request: ClientRequest) -> Vec<ClientChunk> {
    fixture
        .executor
        .run(caller(true), request, CancellationToken::new())
        .items
        .collect()
        .await
}
fn error(chunks: &[ClientChunk]) -> &GatewayError {
    match chunks.last().unwrap() {
        ClientChunk::Event(StreamEvent::Error(error)) => error,
        other => panic!("expected error, got {other:?}"),
    }
}

fn sampling_request() -> ClientRequest {
    let mut req = request(false);
    req.body = Bytes::from_static(
        br#"{"model":"gpt-5.4","input":"hello","temperature":0.5,"stream":false}"#,
    );
    req.operation = ClientOperation::Generate(
        noli_gateway::protocol::parse_request(req.protocol, &req.body, None).unwrap(),
    );
    req
}

fn controls(temperature: bool) -> noli_gateway::provider::ModelControls {
    noli_gateway::provider::ModelControls {
        max_tokens: true,
        temperature,
        top_p: true,
        stop: true,
        service_tier: true,
    }
}

#[tokio::test]
async fn mixed_family_generation_skips_unsupported_controls_and_protocol_fields() {
    for (protocol, temperature, native_fields) in [
        (WireProtocol::OpenAiResponses, false, false),
        (WireProtocol::OpenAiChat, true, true),
    ] {
        let mock = MockUpstream::start().await;
        mock.push(Method::POST, "/responses", success());
        let mut policy = RoutingPolicy::default();
        policy.patience.accounts_per_round = Some(1);
        let fixture = Fixture::mixed(&mock, protocol, controls(temperature), true, policy, 3);
        let snapshot = fixture.executor.source.snapshot().await.unwrap();
        let pool = snapshot.catalog.resolve("gpt-5.4", &caller(true).scope, 2).unwrap();
        assert_eq!(pool.len(), 2);
        assert_ne!(pool[0].family, pool[1].family);
        let mut req = sampling_request();
        if native_fields {
            req.body = Bytes::from_static(
                br#"{"model":"gpt-5.4","input":"hello","truncation":"auto","stream":false}"#,
            );
            req.operation = ClientOperation::Generate(
                noli_gateway::protocol::parse_request(req.protocol, &req.body, None).unwrap(),
            );
        }
        let chunks = collect(&fixture, req).await;
        assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(_)]), "{chunks:?}");
        assert_eq!(fixture.rows(), vec![("succeeded".into(), Some(200))]);
        assert_eq!(*fixture.access.calls.lock(), vec![AccountId::new("account-1")]);
        assert_eq!(*fixture.router.admitted.lock(), vec![AccountId::new("account-1")]);
        assert_eq!(*fixture.router.rounds.lock(), vec![0, 0]);
        let sent = mock.requests();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].path, "/responses");
        let body: Value = serde_json::from_slice(&sent[0].body).unwrap();
        assert_eq!(body["model"], "gpt-5.4");
        if native_fields {
            assert_eq!(body["truncation"], "auto");
        } else {
            assert_eq!(body["temperature"], 0.5);
        }
    }
}

#[tokio::test]
async fn mixed_family_auxiliary_skips_cross_protocol_and_unsupported_provider_operations() {
    for protocol in [WireProtocol::OpenAiChat, WireProtocol::OpenAiResponses] {
        let mock = MockUpstream::start().await;
        let reply = Bytes::from_static(
            br#"{"id":"compact-mixed","object":"response.compaction","model":"gpt-5.4","output":[]}"#,
        );
        mock.push(Method::POST, "/responses/compact", Reply::bytes(StatusCode::OK, "application/json", reply.clone()));
        let mut policy = RoutingPolicy::default();
        policy.patience.accounts_per_round = Some(1);
        let fixture = Fixture::mixed(&mock, protocol, controls(true), true, policy, 3);
        let mut req = request(false);
        req.operation = ClientOperation::ResponsesCompact(req.operation.canonical().unwrap().clone());
        let chunks = collect(&fixture, req).await;
        assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(bytes)] if bytes == &reply), "{chunks:?}");
        assert_eq!(fixture.rows(), vec![("succeeded".into(), Some(200))]);
        assert_eq!(*fixture.access.calls.lock(), vec![AccountId::new("account-1")]);
        assert_eq!(*fixture.router.admitted.lock(), vec![AccountId::new("account-1")]);
        assert_eq!(*fixture.router.rounds.lock(), vec![0, 0]);
        assert_eq!(mock.requests().len(), 1);
        assert_eq!(mock.requests()[0].path, "/responses/compact");
    }
}

#[tokio::test]
async fn real_router_mixed_family_pool_skips_unsupported_candidate_before_dispatch() {
    use noli_gateway::policy::project_router::RouterConfig;
    use noli_gateway::router::{PolicyRouter, SystemClock, cooldown::SqliteRoutingState};
    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/responses", success());
    let mut policy = RoutingPolicy::default();
    policy.schedule = ScheduleMode::OneAtATime;
    policy.patience.accounts_per_round = Some(1);
    let mut fixture = Fixture::mixed(
        &mock,
        WireProtocol::OpenAiResponses,
        controls(false),
        true,
        policy,
        3,
    );
    let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
    let router = Arc::new(PolicyRouter::new(
        RouterConfig::from_catalog(
            (*snapshot.policy).clone(),
            (*snapshot.catalog).clone(),
            noli_gateway::auth::lifecycle::now_ms(),
        ),
        Arc::new(noli_gateway::quota::QuotaReader::new(fixture.store.clone())),
        Arc::new(noli_gateway::pricing::Pricing::new(fixture.store.clone())),
        Arc::new(SqliteRoutingState(fixture.store.clone())),
        Arc::new(SystemClock),
        91,
    ).unwrap());
    let req = sampling_request();
    let identity = caller(true);
    let needs = noli_gateway::translate::matrix::needs(req.operation.canonical().unwrap()).unwrap();
    let planned = router.plan(&RouteRequest {
        caller: &identity,
        model: "gpt-5.4",
        needs: &needs,
        affinity: None,
        required_account: None,
        tried: &[],
        round: 0,
        now_ms: noli_gateway::auth::lifecycle::now_ms(),
    }).unwrap();
    assert_eq!(planned.len(), 1);
    assert_eq!(planned[0].account, AccountId::new("account-0"));
    snapshot.router = router;
    fixture.executor.source = Arc::new(Source(snapshot));
    let chunks = collect(&fixture, req).await;
    assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(_)]), "{chunks:?}");
    assert_eq!(fixture.rows(), vec![("succeeded".into(), Some(200))]);
    assert_eq!(*fixture.access.calls.lock(), vec![AccountId::new("account-1")]);
    assert_eq!(mock.requests().len(), 1);
    assert_eq!(mock.requests()[0].path, "/responses");
    assert_eq!(mock.requests()[0].json()["temperature"], 0.5);

    let mut incompatible = sampling_request();
    incompatible.protocol = WireProtocol::OpenAiChat;
    incompatible.body = Bytes::from_static(
        br#"{"model":"gpt-5.4","messages":[{"role":"user","content":"hello"}],"temperature":0.5,"stop":["end"],"stream":false}"#,
    );
    incompatible.operation = ClientOperation::Generate(
        noli_gateway::protocol::parse_request(incompatible.protocol, &incompatible.body, None).unwrap(),
    );
    let chunks = collect(&fixture, incompatible).await;
    assert!(matches!(error(&chunks), GatewayError::Capability { model, .. } if model == "gpt-5.4"), "{chunks:?}");
    assert_eq!(fixture.rows(), vec![("succeeded".into(), Some(200))]);
    assert_eq!(*fixture.access.calls.lock(), vec![AccountId::new("account-1")]);
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn mixed_family_count_tokens_skips_unsupported_provider_before_dispatch() {
    use noli_gateway::provider::anthropic::AnthropicAdapter;
    use noli_gateway::provider::openai_compat::{CompatibleModel, OpenAiCompatibleAdapter};
    let mock = MockUpstream::start().await;
    let reply = Bytes::from_static(br#"{"input_tokens":7}"#);
    mock.push(
        Method::POST,
        "/v1/messages/count_tokens",
        Reply::bytes(StatusCode::OK, "application/json", reply.clone()),
    );
    let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
    let mut compatible = OpenAiCompatibleAdapter::new().unwrap();
    compatible.set_models(url.clone(), vec![CompatibleModel {
        id: "claude-haiku-4-5".into(),
        protocol: WireProtocol::OpenAiResponses,
        capabilities: noli_gateway::provider::openai_compat::default_capabilities(),
    }]).unwrap();
    let mut policy = RoutingPolicy::default();
    policy.patience.accounts_per_round = Some(1);
    let fixture = Fixture::with_accounts(
        &[
            (Arc::new(compatible) as Arc<dyn ProviderAdapter>, Channel::Custom { base_url: url.clone() }, &["claude-haiku-4-5"]),
            (Arc::new(AnthropicAdapter::with_base_url(url).unwrap()), Channel::ApiKey { workspace_id: None }, &["claude-haiku-4-5"]),
        ],
        policy,
        3,
    );
    let mut req = request(false);
    req.protocol = WireProtocol::AnthropicMessages;
    req.body = Bytes::from_static(
        br#"{"model":"claude-haiku-4-5","messages":[{"role":"user","content":"hello"}]}"#,
    );
    req.operation = ClientOperation::CountTokens(
        noli_gateway::protocol::parse_request(req.protocol, &req.body, None).unwrap(),
    );
    let chunks = collect(&fixture, req).await;
    assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(bytes)] if bytes == &reply), "{chunks:?}");
    assert_eq!(fixture.rows(), vec![("succeeded".into(), Some(200))]);
    assert_eq!(*fixture.access.calls.lock(), vec![AccountId::new("account-1")]);
    assert_eq!(*fixture.router.admitted.lock(), vec![AccountId::new("account-1")]);
    assert_eq!(*fixture.router.rounds.lock(), vec![0, 0]);
    let sent = mock.requests();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].path, "/v1/messages/count_tokens");
    assert_eq!(sent[0].json()["model"], "claude-haiku-4-5");
}

fn anthropic_api_key_pair(mock: &MockUpstream) -> Fixture {
    use noli_gateway::provider::anthropic::AnthropicAdapter;
    let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(AnthropicAdapter::with_base_url(url).unwrap());
    Fixture::with_provider(adapter, &["claude-opus-5-5"], RoutingPolicy::default(), 3)
}
fn anthropic_body_request(body: &'static str, betas: Option<&'static str>) -> ClientRequest {
    let mut req = request(false);
    req.protocol = WireProtocol::AnthropicMessages;
    req.body = Bytes::from_static(body.as_bytes());
    req.operation = ClientOperation::Generate(
        noli_gateway::protocol::parse_request(req.protocol, &req.body, None).unwrap(),
    );
    if let Some(betas) = betas {
        req.forward_headers.insert("anthropic-beta", http::HeaderValue::from_static(betas));
    }
    req
}

#[tokio::test]
async fn anthropic_rejection_is_one_correlated_terminal_failure_without_provider_text() {
    use noli_gateway::canonical::UpstreamErrorDetail;
    let mock = MockUpstream::start().await;
    mock.repeat(Method::POST, "/v1/messages", Reply::json(StatusCode::BAD_REQUEST, &json!({
        "type":"error","request_id":"req_body",
        "error":{"type":"invalid_request_error","message":"secret https://private.invalid",
            "details":{"error_code":"tool_reference_unresolved"}},
    })).header("request-id", "req_011CExecutor400"));
    let fixture = anthropic_api_key_pair(&mock);
    let chunks = collect(&fixture, anthropic_body_request(
        r#"{"model":"claude-opus-5-5","max_tokens":1024,"messages":[{"role":"user","content":"hello"}]}"#, None)).await;
    let GatewayError::Upstream { class: ErrorClass::InvalidRequest, status: 400, diagnostic: Some(diagnostic), .. } = error(&chunks)
    else { panic!("{chunks:?}") };
    assert_eq!(diagnostic.detail, Some(UpstreamErrorDetail::ToolReferenceUnresolved));
    assert_eq!(diagnostic.request_id.map(|id| id.to_string()).as_deref(), Some("req_011CExecutor400"));
    // A generic validation rejection is terminal: no replay, no second account.
    assert_eq!(mock.requests().len(), 1);
    assert_eq!(fixture.rows(), vec![("failed_before_delivery".into(), Some(400))]);
    let conn = rusqlite::Connection::open(fixture.store.path()).unwrap();
    let failure: String = conn.query_row("SELECT failure_json FROM attempts", [], |row| row.get(0)).unwrap();
    assert!(failure.contains("tool_reference_unresolved") && failure.contains("req_011CExecutor400"), "{failure}");
    assert!(!failure.contains("secret") && !failure.contains("private"), "{failure}");
}

#[tokio::test]
async fn anthropic_api_key_without_credit_fails_over_to_the_next_key() {
    let mock = MockUpstream::start().await;
    // Anthropic refuses a key with no credit as a 400, not a 429.
    mock.push(Method::POST, "/v1/messages", Reply::json(StatusCode::BAD_REQUEST, &json!({
        "type":"error","error":{"type":"invalid_request_error",
            "message":"Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing to upgrade or purchase credits."},
    })));
    mock.push(Method::POST, "/v1/messages", Reply::json(StatusCode::OK, &json!({
        "id":"msg_fixture","type":"message","model":"claude-opus-5-5","role":"assistant",
        "content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":8,"output_tokens":1},
    })));
    let fixture = anthropic_api_key_pair(&mock);
    let chunks = collect(&fixture, anthropic_body_request(
        r#"{"model":"claude-opus-5-5","max_tokens":1024,"messages":[{"role":"user","content":"hello"}]}"#, None)).await;
    assert!(!matches!(chunks.last(), Some(ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    assert_eq!(mock.requests().len(), 2);
    assert_eq!(fixture.rows(), vec![("failed_before_delivery".into(), Some(400)), ("succeeded".into(), Some(200))]);
    let conn = rusqlite::Connection::open(fixture.store.path()).unwrap();
    let accounts: Vec<String> = conn.prepare("SELECT account_id FROM attempts ORDER BY started_ms, n").unwrap()
        .query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(accounts.len(), 2);
    assert_ne!(accounts[0], accounts[1], "the empty key must not be retried");
}

#[tokio::test]
async fn anthropic_api_key_route_forwards_per_message_effort_beta_with_native_bytes() {
    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/v1/messages", Reply::json(StatusCode::OK, &json!({
        "id":"msg_fixture","type":"message","model":"claude-opus-5-5","role":"assistant",
        "content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":8,"output_tokens":1},
    })));
    let fixture = anthropic_api_key_pair(&mock);
    // Saved history: a tool call and its result under a cache marker, then a
    // positioned effort control below the request's top-level effort. Literal
    // spacing and key order prove the bytes are forwarded, not re-serialized.
    let body = r#"{"model": "claude-opus-5-5", "max_tokens": 1024, "output_config": {"effort": "high"},
  "tools": [{"name": "read", "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}, "description": "Read a file"}],
  "messages": [
    {"role": "user", "content": "status"},
    {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_1", "name": "read", "input": {"path": "a"}}]},
    {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok", "cache_control": {"type": "ephemeral"}}]},
    {"role": "assistant", "content": [{"type": "text", "text": "done"}]},
    {"role": "user", "content": "again"},
    {"role": "system", "content": [], "output_config": {"effort": "medium"}}
  ]}"#;
    let request = anthropic_body_request(body, Some("mid-conversation-output-config-2026-07-01,mid-conversation-tool-changes-2026-07-01"));
    let sent_body = request.body.clone();
    let chunks = collect(&fixture, request).await;
    assert!(!matches!(chunks.last(), Some(ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let sent = mock.requests();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].header("anthropic-beta"), Some("mid-conversation-output-config-2026-07-01,mid-conversation-tool-changes-2026-07-01"));
    assert_eq!(sent[0].body, sent_body, "native control bytes changed");
}

#[tokio::test]
async fn compact_streaming_rejects_before_account_admission_or_credentials() {
    let mock = MockUpstream::start().await;
    let fixture = Fixture::mixed(
        &mock,
        WireProtocol::OpenAiResponses,
        controls(true),
        true,
        RoutingPolicy::default(),
        3,
    );
    let mut req = request(true);
    req.operation = ClientOperation::ResponsesCompact(req.operation.canonical().unwrap().clone());
    let chunks = collect(&fixture, req).await;
    assert!(matches!(error(&chunks), GatewayError::Capability { .. }));
    assert_eq!(*fixture.router.rounds.lock(), vec![0, 0]);
    assert!(fixture.rows().is_empty());
    assert!(fixture.router.admitted.lock().is_empty());
    assert!(fixture.access.calls.lock().is_empty());
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn incompatible_pool_returns_capability_without_retry_rounds_or_credentials() {
    for auxiliary in [false, true] {
        let mock = MockUpstream::start().await;
        let fixture = Fixture::mixed(
            &mock,
            WireProtocol::OpenAiResponses,
            controls(false),
            true,
            RoutingPolicy::default(),
            3,
        );
        let mut req = request(false);
        if auxiliary {
            req.operation = ClientOperation::CountTokens(req.operation.canonical().unwrap().clone());
        } else {
            req.protocol = WireProtocol::OpenAiChat;
            req.body = Bytes::from_static(
                br#"{"model":"gpt-5.4","messages":[{"role":"user","content":"hello"}],"temperature":0.5,"stop":["end"],"stream":false}"#,
            );
            req.operation = ClientOperation::Generate(
                noli_gateway::protocol::parse_request(req.protocol, &req.body, None).unwrap(),
            );
        }
        let chunks = collect(&fixture, req).await;
        assert!(matches!(error(&chunks), GatewayError::Capability { model, .. } if model == "gpt-5.4"), "{chunks:?}");
        assert_eq!(*fixture.router.rounds.lock(), vec![0, 0]);
        assert!(fixture.rows().is_empty());
        assert!(fixture.access.calls.lock().is_empty());
        assert!(fixture.router.admitted.lock().is_empty());
        assert!(mock.requests().is_empty());
    }
}

#[tokio::test]
async fn candidate_mismatch_does_not_hide_malformed_input_or_source_encoding_failure() {
    for mode in ["generate", "auxiliary", "role-effort", "internal"] {
        let mock = MockUpstream::start().await;
        let fixture = Fixture::mixed(
            &mock,
            WireProtocol::OpenAiChat,
            controls(true),
            true,
            RoutingPolicy::default(),
            3,
        );
        let mut req = request(false);
        if mode == "internal" {
            req.protocol = WireProtocol::GeminiInteractions;
            req.body = Bytes::new();
            req.transport = ClientTransport::Internal;
        } else {
            req.body = Bytes::from_static(br#"{"model":"gpt-5.4","input":false}"#);
            if mode == "auxiliary" {
                req.operation = ClientOperation::ResponsesCompact(req.operation.canonical().unwrap().clone());
            }
        }
        if mode == "role-effort" {
            req.route = Some(RoleRoute {
                primary: ModelRef::new("gpt-5.4"),
                effort: Some(noli_gateway::canonical::Effort::Low),
                fallbacks: Vec::new(),
            });
        }
        let chunks = collect(&fixture, req).await;
        if mode == "internal" {
            assert!(matches!(error(&chunks), GatewayError::Capability { .. }));
            assert!(fixture.router.rounds.lock().is_empty());
        } else {
            assert!(matches!(error(&chunks), GatewayError::Upstream { class: ErrorClass::InvalidRequest, status: 400, .. }));
            assert!(fixture.router.rounds.lock().is_empty());
        }
        assert!(fixture.rows().is_empty());
        assert!(fixture.access.calls.lock().is_empty());
        assert!(fixture.router.admitted.lock().is_empty());
        assert!(mock.requests().is_empty());
    }
}

#[tokio::test]
async fn expired_caller_stops_before_mixed_candidate_planning() {
    let mock = MockUpstream::start().await;
    let fixture = Fixture::mixed(&mock, WireProtocol::OpenAiChat, controls(true), true, RoutingPolicy::default(), 3);
    let mut identity = (*caller(false)).clone();
    identity.scope.expires_ms = 0;
    let chunks: Vec<_> = fixture.executor.run(Arc::new(identity), request(false), CancellationToken::new()).items.collect().await;
    assert_eq!(error(&chunks), &GatewayError::Unauthorized);
    assert!(fixture.router.rounds.lock().is_empty());
    assert!(fixture.rows().is_empty());
    assert!(fixture.access.calls.lock().is_empty());
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn mixed_family_preparation_does_not_consume_attempt_round_budget() {
    let mock = MockUpstream::start().await;
    mock.repeat(
        Method::POST,
        "/responses",
        Reply::json(StatusCode::BAD_GATEWAY, &json!({"error":{"message":"fixture"}})),
    );
    let mut policy = RoutingPolicy::default();
    policy.patience.accounts_per_round = Some(1);
    let fixture = Fixture::mixed(
        &mock,
        WireProtocol::OpenAiResponses,
        controls(false),
        true,
        policy,
        3,
    );
    let chunks = collect(&fixture, sampling_request()).await;
    assert!(matches!(error(&chunks), GatewayError::Upstream { status: 502, .. }));
    assert_eq!(fixture.rows(), vec![("failed_before_delivery".into(), Some(502)); 3]);
    assert_eq!(*fixture.access.calls.lock(), vec![AccountId::new("account-1"); 3]);
    assert_eq!(*fixture.router.admitted.lock(), vec![AccountId::new("account-1"); 3]);
    assert_eq!(*fixture.router.rounds.lock(), vec![0, 0, 1, 2]);
    assert_eq!(mock.requests().len(), 3);
}

#[tokio::test]
async fn mixed_family_failure_after_output_never_retries() {
    let mock = MockUpstream::start().await;
    let expected = prefix();
    mock.repeat(
        Method::POST,
        "/responses",
        Reply::chunked("text/event-stream", [expected.clone()]).cut_after(1),
    );
    let mut policy = RoutingPolicy::default();
    policy.patience.accounts_per_round = Some(1);
    let fixture = Fixture::mixed(
        &mock,
        WireProtocol::OpenAiResponses,
        controls(false),
        true,
        policy,
        3,
    );
    let mut req = sampling_request();
    req.body = Bytes::from_static(
        br#"{"model":"gpt-5.4","input":"hello","temperature":0.5,"stream":true}"#,
    );
    req.operation = ClientOperation::Generate(
        noli_gateway::protocol::parse_request(req.protocol, &req.body, None).unwrap(),
    );
    let chunks = collect(&fixture, req).await;
    let delivered: Vec<_> = chunks.iter().flat_map(|chunk| match chunk {
        ClientChunk::Raw(bytes) => bytes.as_ref(),
        _ => &[],
    }).copied().collect();
    assert_eq!(delivered.as_slice(), expected.as_ref());
    assert_eq!(chunks.iter().filter(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))).count(), 1);
    let rows = fixture.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "failed_after_delivery");
    assert_eq!(*fixture.access.calls.lock(), vec![AccountId::new("account-1")]);
    assert_eq!(*fixture.router.admitted.lock(), vec![AccountId::new("account-1")]);
    assert_eq!(*fixture.router.rounds.lock(), vec![0, 0]);
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn statuses_fail_over_before_delivery_and_every_attempt_is_recorded() {
    for status in [429, 500, 502, 503, 529] {
        let mock = MockUpstream::start().await;
        mock.push(
            Method::POST,
            "/responses",
            Reply::json(
                StatusCode::from_u16(status).unwrap(),
                &json!({"error":{"type":"rate_limit_error","message":"fixture"}}),
            ),
        );
        mock.push(Method::POST, "/responses", success());
        let fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
        let chunks = collect(&fixture, request(false)).await;
        assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(_)]));
        assert_eq!(
            fixture.rows(),
            vec![
                ("failed_before_delivery".into(), Some(status)),
                ("succeeded".into(), Some(200))
            ]
        );
        assert_eq!(fixture.router.observed.lock().len(), 2);
    }
}

/// #366: a credential this machine cannot use until another machine refreshes
/// it stayed the cold pick and failed every request. It fails over, and the
/// router learns to pause that account for the credential generation it saw.
#[tokio::test]
async fn stale_credential_fails_over_and_pauses_its_account() {
    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/responses", success());
    let fixture = Fixture::new(&mock, RoutingPolicy::default(), 3);
    fixture.access.awaiting_refresh.lock().insert(AccountId::new("account-0"), Default::default());
    let chunks = collect(&fixture, request(false)).await;
    assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(_)]));
    assert_eq!(*fixture.access.calls.lock(), vec![AccountId::new("account-0"), AccountId::new("account-1")]);
    let observed = fixture.router.observed.lock();
    assert!(matches!(observed[0].result, noli_gateway::router::AttemptResult::CredentialFailed { class: ErrorClass::Transient, .. }), "{:?}", observed[0].result);
    assert!(matches!(observed[1].result, noli_gateway::router::AttemptResult::Succeeded));
}

#[tokio::test]
async fn non_retriable_client_errors_never_retry() {
    for status in [400, 403, 404, 413, 422] {
        let mock = MockUpstream::start().await;
        mock.repeat(
            Method::POST,
            "/responses",
            Reply::json(
                StatusCode::from_u16(status).unwrap(),
                &json!({"error":{"type":"invalid_request_error","message":"fixture"}}),
            ),
        );
        let fixture = Fixture::new(&mock, RoutingPolicy::default(), 3);
        let chunks = collect(&fixture, request(false)).await;
        assert!(matches!(error(&chunks), GatewayError::Upstream { .. }));
        assert_eq!(fixture.rows().len(), 1);
    }
}

#[tokio::test]
async fn permission_and_invalid_statuses_never_replay_despite_retriable_error_codes() {
    for status in [400, 403] {
        for code in ["token_revoked", "token_expired", "account_deactivated", "usage_limit_reached"] {
            if status == 403 && code != "usage_limit_reached" { continue; }
            let mock=MockUpstream::start().await;
            mock.repeat(Method::POST,"/responses",Reply::json(StatusCode::from_u16(status).unwrap(),
                &json!({"error":{"code":code,"message":"Synthetic terminal restriction"}})));
            let fixture=Fixture::new(&mock,RoutingPolicy::default(),3);
            let chunks=collect(&fixture,request(false)).await;
            assert!(matches!(error(&chunks),GatewayError::Upstream { status: actual, .. } if *actual == status));
            assert_eq!(mock.requests().len(),1,"{status}/{code} replayed");
            assert_eq!(fixture.rows().len(),1);
        }
    }
}

#[tokio::test]
async fn retry_round_and_credential_caps_are_enforced() {
    let mock = MockUpstream::start().await;
    mock.repeat(
        Method::POST,
        "/responses",
        Reply::json(
            StatusCode::BAD_GATEWAY,
            &json!({"error":{"message":"fixture"}}),
        ),
    );
    let mut policy = RoutingPolicy::default();
    policy.patience.accounts_per_round = Some(1);
    let fixture = Fixture::new(&mock, policy, 3);
    let _ = collect(&fixture, request(false)).await;
    assert_eq!(fixture.rows().len(), 3);
    assert_eq!(*fixture.router.rounds.lock(), vec![0, 1, 2]);
}

#[cfg(unix)]
#[tokio::test]
async fn native_retry_exhaustion_never_poison_capped_mixed_routes() {
    for mixed in [false, true] {
        let mock = MockUpstream::start().await;
        mock.repeat(Method::POST, "/responses", Reply::json(StatusCode::TOO_MANY_REQUESTS,
            &json!({"error":{"code":"usage_limit_reached"}})));
        let mut policy = RoutingPolicy::default();
        policy.patience.accounts_per_round = Some(1);
        let (mut fixture, adapter) = native_fixture::create(&mock, policy).await;
        if mixed {
            let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
            let account = snapshot.accounts.get_mut(&AccountId::new("account-1")).unwrap();
            account.channel = Channel::ApiKey { workspace_id: None };
            fixture.store.upsert(account.clone()).unwrap();
            let catalog = CatalogStore::new(fixture.store.clone());
            catalog.register(adapter).unwrap();
            snapshot.catalog = Arc::new(catalog.snapshot(2).unwrap());
            fixture.router = Arc::new(FakeRouter { catalog: snapshot.catalog.clone(), rounds: Mutex::default(), admitted: Mutex::default(), observed: Mutex::default() });
            snapshot.router = fixture.router.clone();
            fixture.executor.source = Arc::new(Source(snapshot));
        }
        let request = replay_request(json!([{"role":"user","content":"retry budget boundary"}]));
        let termination = request.termination.clone();
        let chunks = collect(&fixture, request).await;
        assert!(matches!(error(&chunks), GatewayError::PoolExhausted { .. } | GatewayError::Upstream { .. }), "{chunks:?}");
        assert_eq!(mock.requests().len(), 1, "per-round cap prevents the second account being tried");
        assert_eq!(fixture.rows().len(), 1, "classifying untried candidates must not create attempts");
        assert_eq!(fixture.router.observed.lock().len(), 1);
        assert_eq!(termination.native_retry_exhausted(), !mixed,
            "a metered candidate outside the attempt cap remains recoverable on a later request");
    }
}

/// #148: a body the official client refuses is refused on every account it
/// serves; one refusal walked six Claude accounts. A metered account for the
/// same model, or a native account whose own payload rule shapes the body
/// differently, still gets its chance.
#[cfg(unix)]
#[tokio::test]
async fn native_body_refusal_skips_other_native_accounts_but_not_metered_ones() {
    for case in ["native", "mixed", "shaped", "preflight"] {
        let mock = MockUpstream::start().await;
        mock.repeat(Method::POST, "/responses", success());
        let mut policy = RoutingPolicy::default();
        if case == "shaped" {
            policy.models.insert(noli_gateway::policy::ModelPattern::new("account:account-1/gpt-5.4"), noli_gateway::policy::ModelRule {
                payload_filters: vec!["metadata".into()], ..Default::default() });
        }
        let (mut fixture, adapter) = native_fixture::create(&mock, policy).await;
        if case == "mixed" {
            let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
            let account = snapshot.accounts.get_mut(&AccountId::new("account-1")).unwrap();
            account.channel = Channel::ApiKey { workspace_id: None };
            fixture.store.upsert(account.clone()).unwrap();
            let catalog = CatalogStore::new(fixture.store.clone());
            catalog.register(adapter).unwrap();
            snapshot.catalog = Arc::new(catalog.snapshot(2).unwrap());
            fixture.router = Arc::new(FakeRouter { catalog: snapshot.catalog.clone(), rounds: Mutex::default(), admitted: Mutex::default(), observed: Mutex::default() });
            snapshot.router = fixture.router.clone();
            fixture.executor.source = Arc::new(Source(snapshot));
        }
        if case == "preflight" {
            // The first account cannot even sign in; its retryable preflight
            // failure must not hide the refusal every account would return.
            let account = AccountId::new("account-0");
            fixture.access.awaiting_refresh.lock().insert(account.clone(), fixture_generation(&account));
        }
        let chunks = collect(&fixture, replay_request(json!([{"role":"user","content":"NATIVE_BODY_REFUSAL"}]))).await;
        let admitted = fixture.router.admitted.lock().clone();
        if case == "native" {
            assert_eq!(admitted, [AccountId::new("account-0")], "the second native account would refuse the same body");
        } else {
            assert_eq!(admitted, [AccountId::new("account-0"), AccountId::new("account-1")], "{case}");
        }
        if case == "mixed" {
            assert_eq!(mock.requests().len(), 1, "the metered account serves the refused body");
            continue;
        }
        let GatewayError::NativeRefusal { reason } = error(&chunks) else { panic!("{chunks:?}") };
        assert_eq!(reason, "caller request metadata (unsupported_metadata)");
        let (status, body) = noli_gateway::protocol::encode_error(WireProtocol::AnthropicMessages, error(&chunks));
        assert_eq!(status, 400);
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(body.contains("the official client refused this request: caller request metadata (unsupported_metadata)"), "{body}");
        assert!(!body.contains("does not support"), "{body}");
        assert!(mock.requests().is_empty());
    }
}

/// #148: a native client that breaks its own stream contract returns a
/// retryable error, but every account runs the same client: the account
/// keeps its health, so OMP's retry stays on its warm prompt cache. The
/// fixture is Codex-family; the no-cooldown rule is family-agnostic, and the
/// Claude-shaped path through the real worker is covered in host_tests.
#[cfg(unix)]
#[tokio::test]
async fn native_broken_stream_is_retryable_without_cooling_the_account() {
    let mock = MockUpstream::start().await;
    let (fixture, _) = native_fixture::create(&mock, RoutingPolicy::default()).await;
    let chunks = collect(&fixture, replay_request(json!([{"role":"user","content":"NATIVE_BROKEN_STREAM"}]))).await;
    let GatewayError::Upstream { class: ErrorClass::Transient, status: 503, .. } = error(&chunks) else { panic!("{chunks:?}") };
    let (_, body) = noli_gateway::protocol::encode_error(WireProtocol::AnthropicMessages, error(&chunks));
    let body = String::from_utf8(body.to_vec()).unwrap();
    assert!(body.contains("overloaded_error") && body.contains("phase=sse_stream; event=invalid_frame"), "{body}");
    assert_eq!(fixture.rows().len(), 1, "output was delivered, so no other account is tried");
    let observed = fixture.router.observed.lock();
    assert!(matches!(observed.as_slice(), [observation] if observation.result == noli_gateway::router::AttemptResult::Cancelled), "{observed:?}");
}

#[tokio::test]
async fn five_hundred_faults_never_duplicate_native_bytes_or_terminal_errors() {
    let mock = MockUpstream::start().await;
    let expected = prefix();
    mock.repeat(
        Method::POST,
        "/responses",
        Reply::chunked("text/event-stream", [expected.clone()]).cut_after(1),
    );
    let fixture = Fixture::new(&mock, RoutingPolicy::default(), 3);
    for _ in 0..500 {
        let chunks = collect(&fixture, request(true)).await;
        let raw: Vec<u8> = chunks
            .iter()
            .filter_map(|c| match c {
                ClientChunk::Raw(raw) => Some(raw.as_ref()),
                _ => None,
            })
            .flatten()
            .copied()
            .collect();
        assert_eq!(raw, expected.as_ref());
        assert_eq!(
            chunks
                .iter()
                .filter(|c| matches!(c, ClientChunk::Event(StreamEvent::Error(_))))
                .count(),
            1
        );
    }
    let rows = fixture.rows();
    assert_eq!(rows.len(), 500);
    assert!(
        rows.iter()
            .all(|(status, _)| status == "failed_after_delivery")
    );
}

#[tokio::test]
async fn explicit_roles_walk_policy_chain_but_managed_concrete_models_do_not() {
    for (managed, explicit_role) in [(true, true), (false, true), (true, false)] {
        let mock = MockUpstream::start().await;
        for _ in 0..2 {
            mock.push(
                Method::POST,
                "/responses",
                Reply::json(
                    StatusCode::TOO_MANY_REQUESTS,
                    &json!({"error":{"code":"insufficient_quota"}}),
                ),
            );
        }
        mock.push(Method::POST, "/responses", success());
        let mut policy = RoutingPolicy::default();
        policy.roles.insert(
            RoleName::new("title"),
            RoleRoute {
                primary: ModelRef::new("gpt-5.4"),
                effort: None,
                fallbacks: vec![ModelRef::new("gpt-5.3-codex")],
            },
        );
        let fixture = Fixture::new(&mock, policy, 1);
        let mut req = request(false);
        if explicit_role { req.role = Some(RoleName::new("title")); }
        let chunks: Vec<_> = fixture
            .executor
            .run(caller(managed), req, CancellationToken::new())
            .items
            .collect()
            .await;
        if !explicit_role {
            assert!(matches!(error(&chunks), GatewayError::PoolExhausted { .. }));
            assert_eq!(fixture.rows().len(), 2);
        } else {
            assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(_)]));
            assert_eq!(fixture.rows().len(), 3);
        }
    }
}

#[test]
fn native_error_contract_distinguishes_exhaustion_overload_and_invalid_input() {
    for protocol in [
        WireProtocol::OpenAiChat,
        WireProtocol::OpenAiResponses,
        WireProtocol::CodexResponses,
        WireProtocol::AnthropicMessages,
        WireProtocol::GeminiGenerate,
        WireProtocol::GeminiInteractions,
    ] {
        let (status, _) = noli_gateway::protocol::encode_error(
            protocol,
            &GatewayError::PoolExhausted {
                reason: noli_gateway::PoolExhaustionReason::QuotaExhausted,
                model: "fixture".into(),
                next_available_ms: Some(1000),
                accounts: Vec::new(),
            },
        );
        assert_eq!(status, 429);
        let (status, _) = noli_gateway::protocol::encode_error(
            protocol,
            &GatewayError::Upstream { class: ErrorClass::Overloaded,
            status: 503,
            retry_after_ms: None, diagnostic: None },
        );
        assert_eq!(
            status,
            if protocol == WireProtocol::AnthropicMessages {
                529
            } else {
                503
            }
        );
        let (status, _) = noli_gateway::protocol::encode_error(
            protocol,
            &GatewayError::Capability {
                feature: "tools".into(),
                model: "fixture".into(),
            },
        );
        assert_eq!(status, 400);
    }
}

#[test]
fn stale_chain_renders_openai_previous_response_not_found_for_full_replay() {
    let mut evidence = noli_gateway::canonical::UpstreamDiagnostic::inferred(noli_gateway::canonical::UpstreamPhase::Transport);
    evidence.transport_category = Some(noli_gateway::canonical::UpstreamTransportCategory::CloseFrame);
    evidence.websocket_close_code = Some(1011);
    for protocol in [WireProtocol::OpenAiResponses, WireProtocol::CodexResponses] {
        for diagnostic in [None, Some(evidence)] {
            let error = GatewayError::StaleChain { reason: "upstream closed the connection between responses".into(), diagnostic };
            let (status, body) = noli_gateway::protocol::encode_error(protocol, &error);
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(status, 400);
            // OpenAI's documented WebSocket-mode shape; OMP's stale-chain
            // recovery keys on this code and resends full input.
            assert_eq!(body["error"]["code"], "previous_response_not_found");
            assert_eq!(body["error"]["type"], "invalid_request_error");
            assert_eq!(body["error"]["param"], "previous_response_id");
            let message = body["error"]["message"].as_str().unwrap();
            assert!(message.contains("resend the full input"), "{message}");
            assert_eq!(message.contains("websocket_close=1011"), diagnostic.is_some(), "{message}");
        }
    }
}

#[tokio::test]
async fn cancellation_closes_upstream_within_two_seconds_even_without_consumer_reads() {
    let mock = MockUpstream::start().await;
    mock.repeat(
        Method::POST,
        "/responses",
        Reply::sse([SseEvent::data(start().to_string())]).hang_after(1),
    );
    let fixture = Fixture::new(&mock, RoutingPolicy::default(), 3);
    let cancel = CancellationToken::new();
    let response = fixture
        .executor
        .run(caller(true), request(true), cancel.clone());
    let connection = mock.wait_requests(1).await[0].connection;
    let cancelled_at = tokio::time::Instant::now();
    cancel.cancel();
    let closed = tokio::time::timeout(
        Duration::from_secs(2),
        mock.server().wait_connection_closed(connection),
    )
    .await
    .unwrap();
    assert!(closed.duration_since(cancelled_at) <= Duration::from_secs(2));
    let chunks: Vec<_> = response.items.collect().await;
    assert!(matches!(error(&chunks), GatewayError::Cancelled));
    assert_eq!(fixture.rows()[0].0, "cancelled");
}

#[tokio::test]
async fn dropping_an_unpolled_client_stream_cancels_and_finalizes() {
    let mock = MockUpstream::start().await;
    mock.repeat(
        Method::POST,
        "/responses",
        Reply::sse([SseEvent::data(start().to_string())]).hang_after(1),
    );
    let fixture = Fixture::new(&mock, RoutingPolicy::default(), 3);
    let response = fixture
        .executor
        .run(caller(true), request(true), CancellationToken::new());
    let connection = mock.wait_requests(1).await[0].connection;
    let dropped_at = tokio::time::Instant::now();
    drop(response);
    let closed = tokio::time::timeout(
        Duration::from_secs(2),
        mock.server().wait_connection_closed(connection),
    )
    .await
    .unwrap();
    assert!(closed.duration_since(dropped_at) <= Duration::from_secs(2));
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if fixture.rows()[0].0 == "cancelled" {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn precommit_error_frames_fail_over_at_every_byte_boundary() {
    let error_frame = Bytes::from_static(b"data: {\"type\":\"error\",\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"private upstream body\"}}\n\n");
    for width in [1, 7, error_frame.len()] {
        let mock = MockUpstream::start().await;
        mock.push(
            Method::POST,
            "/responses",
            Reply::chunked(
                "text/event-stream",
                error_frame.chunks(width).map(Bytes::copy_from_slice),
            ),
        );
        mock.push(Method::POST,"/responses",Reply::sse([SseEvent::data(start().to_string()),SseEvent::data(json!({"type":"response.completed","response":{"id":"response-one","model":"gpt-5.4","status":"completed","output":[]}}).to_string())]));
        let fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
        let chunks = collect(&fixture, request(true)).await;
        assert!(
            chunks
                .iter()
                .all(|chunk| matches!(chunk, ClientChunk::Raw(_)))
        );
        assert_eq!(fixture.rows().len(), 2);
        assert_eq!(fixture.rows()[0].0, "failed_before_delivery");
        let raw: Vec<_> = chunks
            .iter()
            .flat_map(|chunk| match chunk {
                ClientChunk::Raw(bytes) => bytes.to_vec(),
                _ => Vec::new(),
            })
            .collect();
        assert!(!String::from_utf8(raw).unwrap().contains("private"));
    }
}

#[tokio::test]
async fn first_event_timeout_is_independent_of_account_patience_and_keepalive() {
    let mock = MockUpstream::start().await;
    mock.repeat(Method::POST, "/responses", Reply::hang());
    let mut policy = RoutingPolicy::default();
    policy.patience.max_wait_s = 1;
    let mut fixture = Fixture::new(&mock, policy, 3);
    fixture.executor.keepalive = Duration::from_millis(5);
    fixture.executor.timeouts.first_event = Duration::from_millis(30);
    let started = tokio::time::Instant::now();
    let chunks = collect(&fixture, request(true)).await;
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(chunks.len(), 1);
    assert!(matches!(
        error(&chunks),
        GatewayError::Timeout { phase: noli_gateway::canonical::TimeoutPhase::FirstEvent }
    ));
    assert_eq!(fixture.rows()[0].0, "failed_before_delivery");
}

#[tokio::test]
async fn metered_api_steering_is_rejected_without_replay() {
    use support::mock_upstream::{WsFrame, WsStep};
    let mock = MockUpstream::start().await;
    mock.push(Method::GET, "/responses", Reply::websocket([
        WsStep::Expect,
        WsStep::Send(WsFrame::Text(start().to_string())),
        WsStep::Hang,
    ]));
    let fixture = Fixture::new(&mock, RoutingPolicy::default(), 3);
    let (sink, frames) = noli_gateway::provider::ClientFrames::channel();
    let mut req = request(true);
    req.transport = ClientTransport::WebSocket;
    req.client_frames = Some(frames.clone());
    req.body = Bytes::from(json!({"type":"response.create","model":"gpt-5.4","input":"hello"}).to_string());
    let mut response = fixture.executor.run(caller(true), req, CancellationToken::new());
    assert!(matches!(response.items.next().await, Some(ClientChunk::Raw(_))));
    sink.try_send(Bytes::from(json!({"type":"response.steer","previous_response_id":"response-one","input":[{"role":"user","content":"change course"}]}).to_string())).unwrap();
    let chunks: Vec<_> = response.items.collect().await;
    assert!(matches!(error(&chunks), GatewayError::Capability { feature, .. } if feature == "OpenAI API live steering"));
    assert!(frames.consumed());
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 1, "unsupported steering never retries the running turn");
    assert_eq!(recorded[0].ws_received.len(), 1, "no steer reaches the metered API socket");
    assert_eq!(fixture.rows(), [("failed_after_delivery".into(), Some(101))]);
}

#[tokio::test]
async fn codex_refusal_without_submitted_steering_keeps_generic_error_boundary() {
    use support::mock_upstream::{WsFrame, WsStep};
    let mock = MockUpstream::start().await;
    mock.push(Method::GET, "/responses", Reply::websocket([
        WsStep::Expect,
        WsStep::Send(WsFrame::Text(start().to_string())),
        WsStep::Send(WsFrame::Text(json!({"type":"error","code":"unsupported_native_inflight_message","message":"private provider detail"}).to_string())),
        WsStep::Hang,
    ]));
    let fixture = Fixture::new(&mock, RoutingPolicy::default(), 3);
    let (_sink, frames) = noli_gateway::provider::ClientFrames::channel();
    let mut req = request(true);
    req.transport = ClientTransport::WebSocket;
    req.client_frames = Some(frames.clone());
    req.body = Bytes::from(json!({"type":"response.create","model":"gpt-5.4","input":"hello"}).to_string());
    let chunks = collect(&fixture, req).await;
    assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(_), ClientChunk::Event(StreamEvent::Error(GatewayError::Upstream { class: ErrorClass::InvalidRequest, status: 400, .. }))]));
    assert!(!frames.consumed());
    assert_eq!(fixture.rows(), [("failed_after_delivery".into(), Some(101))]);
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
#[ignore = "requires the pinned 18.8.2 SDK installation selected by NOLI_OMP_SDK_ROOT"]
async fn gateway_exhaustion_bodies_trigger_the_real_omp_fallback_chain() {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    let root = std::env::var_os("NOLI_OMP_SDK_ROOT").expect("NOLI_OMP_SDK_ROOT");
    let mut fixtures = Vec::new();
    for (protocol, api) in [
        (WireProtocol::OpenAiChat, "openai-completions"),
        (WireProtocol::OpenAiResponses, "openai-responses"),
        (WireProtocol::CodexResponses, "openai-codex-responses"),
        (WireProtocol::AnthropicMessages, "anthropic-messages"),
        (WireProtocol::GeminiGenerate, "google-generative-ai"),
        (WireProtocol::GeminiInteractions, "google-generative-ai"),
    ] {
        let (status, body) = noli_gateway::protocol::encode_error(
            protocol,
            &GatewayError::PoolExhausted {
                reason: noli_gateway::PoolExhaustionReason::QuotaExhausted,
                model: "model".into(),
                next_available_ms: Some(1000),
                accounts: Vec::new(),
            },
        );
        assert_eq!(status, 429);
        fixtures.push(json!({"api":api,"body":String::from_utf8(body.to_vec()).unwrap()}));
    }
    let home = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new("bun")
        .arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/support/executor_classifier.ts"),
        )
        .arg(root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&fixtures).unwrap())
        .await
        .unwrap();
    let output = child.wait_with_output().await.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["passed"], 6);
    assert_eq!(result["sdk"], "18.8.2");
}

#[tokio::test]
async fn provider_keepalive_preamble_does_not_commit_a_failed_attempt() {
    let mock = MockUpstream::start().await;
    mock.push(
        Method::POST,
        "/responses",
        Reply::chunked(
            "text/event-stream",
            [
                Bytes::from_static(b": ping\n\n"),
                Bytes::from_static(
                    b"data: {\"type\":\"error\",\"error\":{\"code\":\"rate_limit_exceeded\"}}\n\n",
                ),
            ],
        ),
    );
    let expected = Bytes::from(format!(
        "data: {}\n\ndata: {}\n\n",
        start(),
        json!({"type":"response.completed","response":{"id":"response-one","model":"gpt-5.4","status":"completed","output":[]}})
    ));
    mock.push(
        Method::POST,
        "/responses",
        Reply::chunked("text/event-stream", [expected.clone()]),
    );
    let fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
    let chunks = collect(&fixture, request(true)).await;
    let raw: Vec<_> = chunks
        .iter()
        .flat_map(|chunk| match chunk {
            ClientChunk::Raw(bytes) => bytes.to_vec(),
            _ => Vec::new(),
        })
        .collect();
    assert_eq!(raw, expected);
    assert_eq!(fixture.rows()[0].0, "failed_before_delivery");
    assert_eq!(fixture.rows().len(), 2);
}

#[tokio::test]
async fn raw_accounting_preserves_native_omission_null_and_reported_evidence() {
    for (details, expected) in [
        (json!({}), "zero_by_contract"),
        (
            json!({"input_tokens_details":{"cached_tokens":null}}),
            "unknown",
        ),
        (
            json!({"input_tokens_details":{"cached_tokens":3}}),
            "reported",
        ),
    ] {
        let mock = MockUpstream::start().await;
        let mut usage = json!({"input_tokens":10,"output_tokens":2});
        usage
            .as_object_mut()
            .unwrap()
            .extend(details.as_object().unwrap().clone());
        mock.push(Method::POST,"/responses",Reply::json(StatusCode::OK,&json!({"id":"accounting","model":"gpt-5.4","status":"completed","output":[],"usage":usage})));
        let fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
        let chunks = collect(&fixture, request(false)).await;
        assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(_)]));
        let value: String = fixture
            .store
            .write(|conn| {
                conn.query_row("SELECT accounting_json FROM attempts", [], |row| row.get(0))
                    .map_err(|_| noli_gateway::StoreError::Corrupt("accounting fixture".into()))
            })
            .await
            .unwrap();
        let report: Value = serde_json::from_str(&value).unwrap();
        assert_eq!(report["cache_read"]["basis"], expected);
        assert_eq!(report["output"]["value"], 2);
        assert_eq!(fixture.router.observed.lock().len(), 1);
    }
}

#[tokio::test]
async fn legacy_remote_callers_cannot_start_local_execution() {
    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/responses", success());
    let fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
    for managed in [true, false] {
        let origin = (*caller(managed)).clone();
        let mut identity = origin.clone();
        identity.machine = MachineId::new("remote");
        identity.kind = CallerKind::Remote {
            origin: Box::new(origin),
            peer: MachineId::new("remote"),
        };
        let chunks: Vec<_> = fixture
            .executor
            .run(Arc::new(identity), request(false), CancellationToken::new())
            .items
            .collect()
            .await;
        assert_eq!(error(&chunks), &GatewayError::Unauthorized);
    }
    assert!(fixture.rows().is_empty());
    assert!(mock.requests().is_empty());
    assert!(fixture.router.rounds.lock().is_empty());
    let requests = fixture
        .store
        .write(|conn| {
            conn.query_row("SELECT count(*) FROM requests", [], |row| row.get::<_, i64>(0))
                .map_err(|_| noli_gateway::StoreError::Corrupt("request count fixture".into()))
        })
        .await
        .unwrap();
    assert_eq!(requests, 0);
}

#[tokio::test]
async fn idle_committed_stream_emits_keepalive_and_cancellation_still_closes_socket() {
    let mock = MockUpstream::start().await;
    mock.push(
        Method::POST,
        "/responses",
        Reply::sse([SseEvent::data(start().to_string())]).hang_after(1),
    );
    let mut fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
    fixture.executor.keepalive = Duration::from_millis(10);
    let cancel = CancellationToken::new();
    let mut response = fixture
        .executor
        .run(caller(true), request(true), cancel.clone());
    assert!(matches!(
        response.items.next().await,
        Some(ClientChunk::Raw(_))
    ));
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(1), response.items.next())
            .await
            .unwrap(),
        Some(ClientChunk::Event(StreamEvent::Keepalive))
    ));
    let connection = mock.requests()[0].connection;
    cancel.cancel();
    tokio::time::timeout(
        Duration::from_secs(2),
        mock.server().wait_connection_closed(connection),
    )
    .await
    .unwrap();
    let chunks: Vec<_> = response.items.collect().await;
    assert!(matches!(error(&chunks), GatewayError::Cancelled));
}

#[tokio::test]
async fn compact_operation_preserves_native_auxiliary_response() {
    let mock = MockUpstream::start().await;
    let reply = Bytes::from_static(b"{ \"id\":\"cmp-one\", \"object\":\"response.compaction\", \"model\":\"gpt-5.4\", \"output\":[] }");
    mock.push(
        Method::POST,
        "/responses/compact",
        Reply::bytes(StatusCode::OK, "application/json", reply.clone()),
    );
    let fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
    let mut req = request(false);
    req.operation = ClientOperation::ResponsesCompact(req.operation.canonical().unwrap().clone());
    let chunks = collect(&fixture, req).await;
    assert!(matches!(chunks.as_slice(),[ClientChunk::Raw(bytes)] if bytes == &reply));
    assert_eq!(mock.requests()[0].path, "/responses/compact");
    assert_eq!(fixture.rows()[0].0, "succeeded");
}

#[tokio::test]
async fn all_overloaded_attempts_never_masquerade_as_usage_limits() {
    let mock = MockUpstream::start().await;
    mock.repeat(
        Method::POST,
        "/responses",
        Reply::json(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({"error":{"type":"overloaded_error"}}),
        ),
    );
    let fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
    let chunks = collect(&fixture, request(true)).await;
    assert!(matches!(
        error(&chunks),
        GatewayError::Upstream {
            class: ErrorClass::Overloaded,
            status: 503,
            ..
        }
    ));
    assert_eq!(fixture.rows().len(), 2);
}

#[tokio::test]
async fn nonstream_client_buffers_upstream_sse_and_can_failover_before_delivery() {
    let mock = MockUpstream::start().await;
    mock.push(
        Method::POST,
        "/responses",
        // A semantic response.created commits the attempt even while buffered.
        // Only a pre-semantic transport failure remains eligible for failover.
        Reply::chunked("text/event-stream", [Bytes::from_static(b": ping\n\n")]).cut_after(1),
    );
    mock.push(Method::POST,"/responses",Reply::sse([SseEvent::data(start().to_string()),SseEvent::data(json!({"type":"response.completed","response":{"id":"response-one","model":"gpt-5.4","status":"completed","output":[]}}).to_string())]));
    let fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
    let mut req = request(false);
    // A payload rule may request upstream SSE while the client expects a
    // buffered nonstream response.
    req.body = Bytes::from(json!({"model":"gpt-5.4","input":"hello","stream":true}).to_string());
    let chunks = collect(&fixture, req).await;
    assert!(
        chunks
            .iter()
            .all(|chunk| matches!(chunk, ClientChunk::Event(_)))
    );
    assert!(matches!(
        chunks.last(),
        Some(ClientChunk::Event(StreamEvent::Stop(_)))
    ), "{chunks:?}");
    assert_eq!(fixture.rows().len(), 2);
    assert_eq!(fixture.rows()[0].0, "failed_before_delivery");
}

#[tokio::test]
async fn nonstream_semantic_start_prevents_failover_before_client_delivery() {
    let mock = MockUpstream::start().await;
    // This response is accepted semantically, then ends without a terminal.
    mock.push(Method::POST, "/responses", Reply::sse([SseEvent::data(start().to_string())]));
    // A ready fallback must not turn that ambiguous execution into a replay.
    mock.push(Method::POST, "/responses", success());
    let fixture = Fixture::new(&mock, RoutingPolicy::default(), 3);
    let mut req = request(false);
    req.body = Bytes::from(json!({"model":"gpt-5.4","input":"hello","stream":true}).to_string());
    let termination = req.termination.clone();
    let chunks = collect(&fixture, req).await;
    assert!(matches!(chunks.as_slice(), [ClientChunk::Event(StreamEvent::Error(GatewayError::Interrupted))]), "{chunks:?}");
    assert_eq!(fixture.rows(), [("failed_before_delivery".into(), Some(200))]);
    assert_eq!(mock.requests().len(), 1);
    assert_eq!(fixture.access.calls.lock().len(), 1);
    assert_eq!(termination.error(), Some(GatewayError::Interrupted));
    assert!(!termination.is_complete());
}

#[tokio::test]
async fn durable_begin_attempt_precedes_any_upstream_dispatch() {
    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/responses", Reply::hang());
    let fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
    let cancel = CancellationToken::new();
    let response = fixture
        .executor
        .run(caller(true), request(true), cancel.clone());
    mock.wait_requests(1).await;
    assert_eq!(fixture.rows(), vec![("open".into(), None)]);
    cancel.cancel();
    let _: Vec<_> = response.items.collect().await;
    assert_eq!(fixture.rows()[0].0, "cancelled");
}

#[tokio::test]
async fn background_titles_and_commits_inherit_ready_small_then_default_routes() {
    for name in ["title", "commit", "judge"] {
        for small_ready in [true, false] {
            let mock = MockUpstream::start().await;
            mock.push(Method::POST, "/responses", success());
            let mut policy = RoutingPolicy::default();
            for (role, model) in [
                (
                    "smol",
                    if small_ready {
                        "gpt-5.3-codex"
                    } else {
                        "missing"
                    },
                ),
                ("default", "gpt-5.4"),
            ] {
                policy.roles.insert(
                    RoleName::new(role),
                    RoleRoute {
                        primary: ModelRef::new(model),
                        effort: None,
                        fallbacks: Vec::new(),
                    },
                );
            }
            let fixture = Fixture::new(&mock, policy, 1);
            let mut req = request(false);
            req.role = Some(RoleName::new(name));
            let chunks: Vec<_> = fixture
                .executor
                .run(caller(false), req, CancellationToken::new())
                .items
                .collect()
                .await;
            assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(_)]));
            let expected = if name != "judge" && small_ready {
                "gpt-5.3-codex"
            } else {
                "gpt-5.4"
            };
            assert_eq!(mock.requests()[0].json()["model"], expected);
            assert_eq!(fixture.rows().len(), 1);
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn accepted_native_dispatch_is_never_replayed_before_upstream_output() {
    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/responses", Reply::chunked("text/event-stream", [Bytes::from_static(b": ping\n\n")]).cut_after(1));
    let (fixture, _) = native_fixture::create(&mock, RoutingPolicy::default()).await;
    let chunks = collect(&fixture, replay_request(json!([{"role":"user","content":"execute once"}]))).await;
    assert!(matches!(error(&chunks), GatewayError::Upstream { .. } | GatewayError::Interrupted), "{:?}", error(&chunks));
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Raw(_))), "the accepted native dispatch fails before producing client output");
    assert_eq!(mock.requests().len(), 1, "dispatch acknowledgement fences account fallback before any output");
    assert_eq!(fixture.rows().len(), 1);
}

#[tokio::test]
async fn internal_role_request_resolves_model_before_wire_encoding() {
    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/responses", success());
    let mut policy = RoutingPolicy::default();
    policy.roles.insert(
        RoleName::new("default"),
        RoleRoute {
            primary: ModelRef::new("gpt-5.4"),
            effort: None,
            fallbacks: Vec::new(),
        },
    );
    let fixture = Fixture::new(&mock, policy, 1);
    let mut req = request(false);
    let mut canonical = req.operation.canonical().unwrap().clone();
    canonical.model.clear();
    req.operation = ClientOperation::Generate(canonical);
    req.body = Bytes::new();
    req.role = Some(RoleName::new("title"));
    req.transport = ClientTransport::Internal;
    let chunks: Vec<_> = fixture
        .executor
        .run(caller(false), req, CancellationToken::new())
        .items
        .collect()
        .await;
    assert!(matches!(
        chunks.last(),
        Some(ClientChunk::Event(StreamEvent::Stop(_)))
    ));
    assert_eq!(mock.requests()[0].json()["model"], "gpt-5.4");
}

#[tokio::test]
async fn failed_terminal_usage_is_accounted_without_forwarding_provider_error_body() {
    let mock = MockUpstream::start().await;
    mock.push(Method::POST,"/responses",Reply::sse([
        SseEvent::data(start().to_string()),
        SseEvent::data(json!({"type":"response.failed","response":{"id":"response-one","status":"failed","usage":{"input_tokens":8,"output_tokens":3},"error":{"code":"server_error","message":"private"}}}).to_string()),
    ]));
    let fixture = Fixture::new(&mock, RoutingPolicy::default(), 3);
    let chunks = collect(&fixture, request(true)).await;
    assert_eq!(
        chunks
            .iter()
            .filter(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_))))
            .count(),
        1
    );
    assert_eq!(fixture.rows().len(), 1);
    assert_eq!(fixture.rows()[0].0, "failed_after_delivery");
    let value: String = fixture
        .store
        .write(|conn| {
            conn.query_row("SELECT accounting_json FROM attempts", [], |row| row.get(0))
                .map_err(|_| noli_gateway::StoreError::Corrupt("accounting fixture".into()))
        })
        .await
        .unwrap();
    let report: Value = serde_json::from_str(&value).unwrap();
    assert_eq!(report["output"]["value"], 3);
    assert!(chunks.iter().all(|chunk| match chunk {
        ClientChunk::Raw(bytes) => !String::from_utf8_lossy(bytes).contains("private"),
        _ => true,
    }));
}

fn image_request() -> ClientRequest {
    let mut request = request(false);
    let body = Bytes::from_static(br#"{"model":"gpt-image-1","prompt":"blue"}"#);
    request.operation = ClientOperation::Images(
        noli_gateway::images::ImageRequest::from_json(
            noli_gateway::images::ImageOperation::Generations,
            &body,
        )
        .unwrap(),
    );
    request.body = body;
    request
}

#[tokio::test]
async fn image_validation_retains_failed_usage_and_never_delivers_bad_output() {
    let mock = MockUpstream::start().await;
    mock.push(Method::POST,"/images/generations",Reply::json(StatusCode::OK,&json!({"data":[{"b64_json":"bm90LWFuLWltYWdl"}],"usage":{"input_tokens":7,"output_tokens":3}})));
    let fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
    let chunks = collect(&fixture, image_request()).await;
    assert!(
        chunks
            .iter()
            .all(|chunk| !matches!(chunk, ClientChunk::Raw(_)))
    );
    assert_eq!(fixture.rows()[0].0, "failed_before_delivery");
    let encoded: String = fixture
        .store
        .write(|conn| {
            conn.query_row("SELECT accounting_json FROM attempts", [], |row| row.get(0))
                .map_err(|_| noli_gateway::StoreError::Corrupt("accounting fixture".into()))
        })
        .await
        .unwrap();
    let accounting: Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(accounting["output"]["value"], 3);
}

#[tokio::test]
async fn image_delivery_persists_outputs_and_normalizes_observed_counts() {
    use base64::Engine;
    for native_images in [None, Some(9)] {
        let mock = MockUpstream::start().await;
        let mut usage = json!({"input_tokens":7,"output_tokens":3});
        if let Some(count) = native_images {
            usage["images"] = count.into();
        }
        let value = json!({"data":[{"b64_json":base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nfixture")}],"usage":usage});
        mock.push(
            Method::POST,
            "/images/generations",
            Reply::json(StatusCode::OK, &value),
        );
        let fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
        let chunks = collect(&fixture, image_request()).await;
        assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(_)]));
        assert_eq!(fixture.rows()[0].0, "succeeded");
        let (encoded, stored): (String, i64) = fixture
            .store
            .write(|conn| {
                conn.query_row(
                    "SELECT accounting_json,(SELECT count(*) FROM image_media) FROM attempts",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(|_| noli_gateway::StoreError::Corrupt("image fixture".into()))
            })
            .await
            .unwrap();
        let accounting: Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(stored, 1);
        assert_eq!(accounting["images"]["value"], native_images.unwrap_or(1));
        assert_eq!(
            accounting["images"]["basis"],
            if native_images.is_some() {
                "reported"
            } else {
                "estimated"
            }
        );
    }
}

#[tokio::test]
async fn disabled_images_reject_before_admission_and_upstream_access() {
    let mock = MockUpstream::start().await;
    let policy = RoutingPolicy {
        image_generation: noli_gateway::images::ImageMode::Disabled,
        ..Default::default()
    };
    let fixture = Fixture::new(&mock, policy, 1);
    let chunks = collect(&fixture, image_request()).await;
    assert!(matches!(
        error(&chunks),
        GatewayError::Upstream { status: 404, .. }
    ));
    assert!(mock.requests().is_empty());
    assert!(fixture.router.rounds.lock().is_empty());
    assert!(fixture.rows().is_empty());
}

#[tokio::test]
async fn real_router_rotates_failed_account_and_persists_cooldown() {
    use noli_gateway::policy::project_router::RouterConfig;
    use noli_gateway::router::{PolicyRouter, SystemClock, cooldown::SqliteRoutingState};
    let mock = MockUpstream::start().await;
    mock.push(
        Method::POST,
        "/responses",
        Reply::json(
            StatusCode::TOO_MANY_REQUESTS,
            &json!({"error":{"code":"rate_limit_exceeded"}}),
        ),
    );
    mock.push(Method::POST, "/responses", success());
    let mut fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
    let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
    let config = RouterConfig::from_catalog(
        (*snapshot.policy).clone(),
        (*snapshot.catalog).clone(),
        noli_gateway::auth::lifecycle::now_ms(),
    );
    let router = Arc::new(
        PolicyRouter::new(
            config,
            Arc::new(noli_gateway::quota::QuotaReader::new(fixture.store.clone())),
            Arc::new(noli_gateway::pricing::Pricing::new(fixture.store.clone())),
            Arc::new(SqliteRoutingState(fixture.store.clone())),
            Arc::new(SystemClock),
            91,
        )
        .unwrap(),
    );
    snapshot.router = router.clone();
    fixture.executor.source = Arc::new(Source(snapshot));
    let chunks = collect(&fixture, request(false)).await;
    assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(_)]));
    assert_eq!(
        fixture.rows(),
        vec![
            ("failed_before_delivery".into(), Some(429)),
            ("succeeded".into(), Some(200))
        ]
    );
    use noli_gateway::router::cooldown::RoutingState;
    assert_eq!(
        SqliteRoutingState(fixture.store.clone())
            .load(0)
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn native_tool_injection_is_policy_controlled_audited_and_accounted() {
    for enabled in [false, true] {
        let mock = MockUpstream::start().await;
        mock.push(Method::POST, "/responses", success());
        let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
        let adapter = Arc::new(
            noli_gateway::provider::xai::XaiAdapter::with_base_url(url).unwrap(),
        );
        let mut policy = RoutingPolicy::default();
        policy.models.insert(
            noli_gateway::ModelPattern::new("grok-4.7"),
            noli_gateway::ModelRule {
                native_tools: Some(noli_gateway::provider::NativeToolPolicy { x_search: enabled }),
                ..Default::default()
            },
        );
        let fixture = Fixture::with_provider(adapter, &["grok-4.7"], policy, 1);
        let mut request = request(false);
        request.body =
            Bytes::from_static(br#"{"model":"grok-4.7","input":"hello","stream":false}"#);
        request.operation = ClientOperation::Generate(
            noli_gateway::protocol::parse_request(
                WireProtocol::OpenAiResponses,
                &request.body,
                None,
            )
            .unwrap(),
        );
        let chunks = collect(&fixture, request).await;
        assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(_)]));
        let recorded = mock.requests();
        let sent: Value = serde_json::from_slice(&recorded[0].body).unwrap();
        assert_eq!(
            sent["tools"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(|tool| tool["type"] == "x_search")),
            enabled
        );
        let conn = rusqlite::Connection::open(fixture.store.path()).unwrap();
        let (tools, accounting): (String, String) = conn
            .query_row(
                "SELECT injected_tools_json, accounting_json FROM attempts",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&tools).unwrap(),
            if enabled {
                json!(["x_search"])
            } else {
                json!([])
            }
        );
        let accounting: noli_gateway::pricing::normalize::AccountingReport =
            serde_json::from_str(&accounting).unwrap();
        assert_eq!(
            accounting.web_search_calls,
            if enabled {
                noli_gateway::pricing::normalize::Counter::Unknown
            } else {
                noli_gateway::pricing::normalize::Counter::NotApplicable
            }
        );
    }
}

struct GeminiVault;
#[async_trait]
impl noli_gateway::auth::CredentialVault for GeminiVault {
    async fn get(
        &self,
        _: &SecretRef,
    ) -> Result<Option<noli_gateway::auth::SecretMaterial>, noli_gateway::auth::VaultError> {
        Ok(None)
    }
    async fn put(
        &self,
        _: &SecretRef,
        _: &noli_gateway::auth::SecretMaterial,
    ) -> Result<(), noli_gateway::auth::VaultError> {
        Ok(())
    }
    async fn put_if(&self, _: &SecretRef, _: &noli_gateway::auth::SecretMaterial, _: noli_gateway::auth::RejectionCheck) -> Result<bool, noli_gateway::auth::VaultError> {
        unreachable!("empty non-OAuth fixture cannot rotate credentials")
    }
    async fn delete(&self, _: &SecretRef) -> Result<(), noli_gateway::auth::VaultError> {
        Ok(())
    }
}

#[tokio::test]
async fn gemini_nonstream_decodes_translated_and_internal_content_but_preserves_native_bytes() {
    use noli_gateway::provider::gemini::{GeminiAdapter, GeminiEndpoints};
    for (protocol, transport) in [
        (WireProtocol::OpenAiResponses, ClientTransport::Http),
        (WireProtocol::OpenAiResponses, ClientTransport::Internal),
        (WireProtocol::GeminiGenerate, ClientTransport::Internal),
        (WireProtocol::GeminiGenerate, ClientTransport::Http),
    ] {
        let mock = MockUpstream::start().await;
        let response = json!({
            "responseId":"gemini-result", "modelVersion":"gemini-2.5-flash",
            "candidates":[{"content":{"role":"model","parts":[{"text":"GENERATED CONTENT"}]},"finishReason":"STOP"}],
            "usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":3}
        });
        mock.push(
            Method::POST,
            "/v1beta/models/gemini-2.5-flash:generateContent",
            Reply::json(StatusCode::OK, &response),
        );
        let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
        let adapter = Arc::new(
            GeminiAdapter::with_endpoints(
                Arc::new(GeminiVault),
                GeminiEndpoints {
                    api: url.clone(),
                    vertex: Some(url),
                },
            )
            .unwrap(),
        );
        let mut policy = RoutingPolicy::default();
        policy.models.insert(
            noli_gateway::ModelPattern::new("gemini-2.5-flash"),
            noli_gateway::ModelRule {
                payload_overrides: BTreeMap::from([(
                    "generationConfig.temperature".into(),
                    json!(0.5),
                )]),
                ..Default::default()
            },
        );
        let fixture = Fixture::with_provider(adapter, &["gemini-2.5-flash"], policy, 1);
        let mut req = request(false);
        req.protocol = protocol;
        req.transport = transport;
        req.body = if protocol == WireProtocol::GeminiGenerate {
            Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hello"}]}]}"#)
        } else {
            Bytes::from_static(br#"{"model":"gemini-2.5-flash","input":"hello","stream":false}"#)
        };
        req.operation = ClientOperation::Generate(
            noli_gateway::protocol::parse_request(protocol, &req.body, Some("gemini-2.5-flash"))
                .unwrap(),
        );
        let chunks = collect(&fixture, req).await;
        assert_eq!(fixture.rows()[0].0, "succeeded");
        if protocol == WireProtocol::GeminiGenerate && transport == ClientTransport::Http {
            assert!(
                matches!(chunks.as_slice(), [ClientChunk::Raw(bytes)] if bytes.as_ref() == response.to_string().as_bytes())
            );
        } else {
            assert!(chunks.iter().any(|c| matches!(c, ClientChunk::Event(StreamEvent::ContentBlock { content:noli_gateway::ContentPart::Text { text,.. },.. }) if text == "GENERATED CONTENT")), "generated text lost: {chunks:?}");
        }
        let sent = mock.requests();
        let body: Value = serde_json::from_slice(&sent[0].body).unwrap();
        assert_eq!(body["generationConfig"]["temperature"], 0.5);
    }
}

struct AccountingDebitSource {
    snapshot: ExecutionSnapshot,
    store: Arc<GatewayStore>,
    reports: Arc<Mutex<Vec<Value>>>,
}
#[async_trait]
impl ExecutionSource for AccountingDebitSource {
    async fn snapshot(&self) -> Result<ExecutionSnapshot, GatewayError> {
        Ok(self.snapshot.clone())
    }
    async fn debit(
        &self,
        _: &Arc<CallerIdentity>,
        attempt: &noli_gateway::AttemptId,
    ) -> Result<(), GatewayError> {
        let conn = rusqlite::Connection::open(self.store.path()).unwrap();
        let encoded: String = conn
            .query_row(
                "SELECT accounting_json FROM attempts WHERE id=?1",
                [attempt.as_str()],
                |r| r.get(0),
            )
            .unwrap();
        self.reports
            .lock()
            .push(serde_json::from_str(&encoded).unwrap());
        Ok(())
    }
}

#[tokio::test]
async fn failed_nonstream_native_json_usage_reaches_accounting_and_debit() {
    let mock = MockUpstream::start().await;
    mock.repeat(
        Method::POST,
        "/responses",
        Reply::json(
            StatusCode::OK,
            &json!({
                "id":"failed-one", "model":"gpt-5.4", "status":"failed", "output":[],
                "error":{"code":"server_error","message":"private-provider-message"},
                "usage":{"input_tokens":8,"output_tokens":3}
            }),
        ),
    );
    let mut fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
    let reports = Arc::new(Mutex::new(Vec::new()));
    fixture.executor.source = Arc::new(AccountingDebitSource {
        snapshot: fixture.executor.source.snapshot().await.unwrap(),
        store: fixture.store.clone(),
        reports: reports.clone(),
    });
    let chunks = collect(&fixture, request(false)).await;
    assert!(matches!(
        error(&chunks),
        GatewayError::Upstream { .. } | GatewayError::Interrupted
    ));
    assert!(
        chunks
            .iter()
            .all(|chunk| !matches!(chunk, ClientChunk::Raw(_)))
    );
    assert_eq!(fixture.rows().len(), 1);
    let reports = reports.lock();
    assert_eq!(reports.len(), 1);
    for report in reports.iter() {
        assert_eq!(report["input"]["value"], 8);
        assert_eq!(report["output"]["value"], 3);
    }
}

#[tokio::test]
async fn payload_added_image_tool_obeys_surface_policy_before_dispatch() {
    for mode in [
        noli_gateway::images::ImageMode::Disabled,
        noli_gateway::images::ImageMode::EndpointsOnly,
    ] {
        let mock = MockUpstream::start().await;
        mock.push(Method::POST, "/responses", success());
        let mut policy = RoutingPolicy {
            image_generation: mode,
            ..Default::default()
        };
        policy.models.insert(
            noli_gateway::ModelPattern::new("gpt-5.4"),
            noli_gateway::ModelRule {
                payload_overrides: BTreeMap::from([(
                    "tools".into(),
                    json!([{"type":"image_generation"}]),
                )]),
                ..Default::default()
            },
        );
        let fixture = Fixture::new(&mock, policy, 1);
        let chunks = collect(&fixture, request(false)).await;
        assert!(matches!(
            error(&chunks),
            GatewayError::Upstream { status: 404, .. }
        ));
        assert!(mock.requests().is_empty());
        assert!(fixture.rows().is_empty());
    }
}

#[tokio::test]
async fn payload_added_image_tool_uses_provider_checks_and_response_validation() {
    for model in ["gpt-5.4", "gpt-3.5-turbo"] {
        let mock = MockUpstream::start().await;
        mock.push(Method::POST,"/responses",Reply::json(StatusCode::OK,&json!({
            "id":"bad-image", "model":model, "status":"completed",
            "output":[{"type":"image_generation_call","id":"image-one","status":"completed","result":"bm90LWFuLWltYWdl"}],
            "usage":{"input_tokens":7,"output_tokens":3}
        })));
        let mut policy = RoutingPolicy::default();
        policy.models.insert(
            noli_gateway::ModelPattern::new(model),
            noli_gateway::ModelRule {
                payload_overrides: BTreeMap::from([(
                    "tools".into(),
                    json!([{"type":"image_generation"}]),
                )]),
                ..Default::default()
            },
        );
        let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
        let adapter = Arc::new(
            OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: url.clone() })
            .unwrap(),
        );
        let fixture = Fixture::with_provider(adapter, &[model], policy, 1);
        let mut req = request(false);
        req.body = Bytes::from(json!({"model":model,"input":"hello","stream":false}).to_string());
        req.operation = ClientOperation::Generate(
            noli_gateway::protocol::parse_request(req.protocol, &req.body, None).unwrap(),
        );
        let chunks = collect(&fixture, req).await;
        assert!(
            chunks
                .iter()
                .all(|chunk| !matches!(chunk, ClientChunk::Raw(_)))
        );
        if model == "gpt-3.5-turbo" {
            assert!(matches!(error(&chunks), GatewayError::Capability { .. }));
            assert!(mock.requests().is_empty());
            assert!(fixture.rows().is_empty());
        } else {
            assert_eq!(fixture.rows()[0].0, "failed_before_delivery");
            let conn = rusqlite::Connection::open(fixture.store.path()).unwrap();
            let encoded: String = conn
                .query_row(
                    "SELECT accounting_json FROM attempts ORDER BY n LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let accounting: Value = serde_json::from_str(&encoded).unwrap();
            assert_eq!(accounting["output"]["value"], 3);
        }
    }
}

#[tokio::test]
async fn long_quota_reset_preserves_patience_for_ready_background_fallback() {
    let mock = MockUpstream::start().await;
    for _ in 0..2 {
        mock.push(
            Method::POST,
            "/responses",
            Reply::json(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({"error":{"code":"insufficient_quota"}}),
            )
            .header("retry-after", "60"),
        );
    }
    mock.push(Method::POST, "/responses", success());
    let mut policy = RoutingPolicy::default();
    policy.patience.max_wait_s = 1;
    policy.roles.insert(
        RoleName::new("title"),
        RoleRoute {
            primary: ModelRef::new("gpt-5.4"),
            effort: None,
            fallbacks: vec![ModelRef::new("gpt-5.3-codex")],
        },
    );
    let fixture = Fixture::new(&mock, policy, 3);
    let mut req = request(false);
    req.role = Some(RoleName::new("title"));
    let chunks: Vec<_> = fixture
        .executor
        .run(caller(false), req, CancellationToken::new())
        .items
        .collect()
        .await;
    assert!(
        matches!(chunks.as_slice(), [ClientChunk::Raw(_)]),
        "fallback not attempted: {chunks:?}"
    );
    assert_eq!(fixture.rows().len(), 3);
    let sent = mock.requests();
    let body: Value = serde_json::from_slice(&sent[2].body).unwrap();
    assert_eq!(body["model"], "gpt-5.3-codex");
    assert!(fixture.router.rounds.lock().iter().all(|round| *round == 0));
}

/// #158: OMP's Main role (`default`) behind a cooling primary. account-0
/// serves the primary `gpt-5.4` and `gpt-5.2` through the OpenAI API;
/// account-1 is a compatible endpoint whose `gpt-5.3-codex` takes neither
/// parallel tool calls nor temperature. `codex_api` adds account-2, which
/// offers `gpt-5.3-codex` through the OpenAI API. `adapter_rejects` keeps
/// parallel tools in account-1's discovered capabilities but not in its
/// adapter, so only the attempt itself refuses them. `cooldowns` cool more
/// models alongside the primary; the instant they all end is returned.
async fn cooling_primary(
    mock: &MockUpstream,
    fallbacks: &[&str],
    codex_api: bool,
    adapter_rejects: bool,
    cooldowns: &[(&str, &str, ErrorClass)],
    configure: impl FnOnce(&mut RoutingPolicy),
) -> (Fixture, i64) {
    use noli_gateway::provider::openai_compat::{CompatibleModel, OpenAiCompatibleAdapter};
    let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
    let compatible = |parallel_tools| {
        let mut adapter = OpenAiCompatibleAdapter::new().unwrap();
        adapter.set_models(url.clone(), vec![CompatibleModel {
            id: "gpt-5.3-codex".into(),
            protocol: WireProtocol::OpenAiResponses,
            capabilities: noli_gateway::provider::ModelCapabilities {
                parallel_tools,
                controls: Some(controls(false)),
                ..noli_gateway::provider::openai_compat::default_capabilities()
            },
        }]).unwrap();
        Arc::new(adapter)
    };
    let openai: Arc<dyn ProviderAdapter> =
        Arc::new(OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: url.clone() }).unwrap());
    let mut entries: Vec<(Arc<dyn ProviderAdapter>, Channel, &[&str])> = vec![
        (openai.clone(), Channel::ApiKey { workspace_id: None }, &["gpt-5.4", "gpt-5.2"]),
        (compatible(adapter_rejects), Channel::Custom { base_url: url.clone() }, &["gpt-5.3-codex"]),
    ];
    if codex_api {
        entries.push((openai, Channel::ApiKey { workspace_id: None }, &["gpt-5.3-codex"]));
    }
    let mut policy = RoutingPolicy::default();
    policy.patience.max_wait_s = 0;
    policy.roles.insert(RoleName::new("default"), RoleRoute {
        primary: ModelRef::new("gpt-5.4"),
        effort: None,
        fallbacks: fallbacks.iter().copied().map(ModelRef::new).collect(),
    });
    configure(&mut policy);
    let mut fixture = Fixture::with_accounts(&entries, policy, 1);
    if adapter_rejects {
        let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
        snapshot.providers.replace(compatible(false));
        fixture.executor.source = Arc::new(Source(snapshot));
    }
    let mut cooled = vec![("account-0", "gpt-5.4", ErrorClass::Transient)];
    cooled.extend_from_slice(cooldowns);
    let until = route_with_cooldowns(&mut fixture, &cooled).await;
    (fixture, until)
}
/// Cools each `(account, model, class)` until a minute from now, then routes
/// `fixture` through a PolicyRouter that loaded those cooldowns. Returns
/// that instant.
async fn route_with_cooldowns(fixture: &mut Fixture, cooldowns: &[(&str, &str, ErrorClass)]) -> i64 {
    use noli_gateway::policy::project_router::RouterConfig;
    use noli_gateway::router::cooldown::{Cooldown, CooldownBinding, RoutingState, SqliteRoutingState};
    use noli_gateway::router::{PolicyRouter, SystemClock};
    let now = noli_gateway::auth::lifecycle::now_ms();
    let until = now + 60_000;
    let state = SqliteRoutingState(fixture.store.clone());
    for (account, model, class) in cooldowns {
        state.save(&Cooldown {
            account: AccountId::new(*account),
            model: (*model).into(),
            until_ms: until,
            failures: 1,
            class: *class,
            binding: CooldownBinding::Administrative,
            quota: None,
            observed_ms: now,
        }).unwrap();
    }
    let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
    snapshot.router = Arc::new(PolicyRouter::new(
        RouterConfig::from_catalog((*snapshot.policy).clone(), (*snapshot.catalog).clone(), now),
        Arc::new(noli_gateway::quota::QuotaReader::new(fixture.store.clone())),
        Arc::new(noli_gateway::pricing::Pricing::new(fixture.store.clone())),
        Arc::new(state),
        Arc::new(SystemClock),
        91,
    ).unwrap());
    fixture.executor.source = Arc::new(Source(snapshot));
    until
}
/// A managed Main-role request: `parallel` asks for parallel tool calls,
/// otherwise it sets a temperature.
fn main_role_request(parallel: bool) -> ClientRequest {
    let mut req = if parallel { request(false) } else { sampling_request() };
    if parallel {
        req.body = Bytes::from(json!({"model":"gpt-5.4","input":"hello","stream":false,"parallel_tool_calls":true,
            "tools":[{"type":"function","name":"lookup","parameters":{"type":"object","properties":{}}}]}).to_string());
        req.operation = ClientOperation::Generate(
            noli_gateway::protocol::parse_request(req.protocol, &req.body, None).unwrap(),
        );
    }
    req.role = Some(RoleName::new("default"));
    req
}
/// The cooling primary's own retryable 429 naming its cooling `accounts`,
/// never a fallback's refusal.
fn assert_primary_cooling(chunks: &[ClientChunk], until: i64, accounts: &[&str], case: &str) {
    use noli_gateway::canonical::{AccountBlock, AccountBlockCause, PoolExhaustionReason};
    let error = error(chunks);
    let GatewayError::PoolExhausted { reason, model, next_available_ms, accounts: blocked } = error else {
        panic!("{case}: {chunks:?}");
    };
    assert_eq!((*reason, model.as_str()), (PoolExhaustionReason::BusyOrCooling, "gpt-5.4"), "{case}");
    assert!(next_available_ms.is_some_and(|at| at.abs_diff(until) <= 1_000), "{case}: {next_available_ms:?} vs {until}");
    let cooling: Vec<_> = accounts.iter().map(|account| AccountBlock {
        account: (*account).into(),
        cause: AccountBlockCause::Cooling { until_ms: until },
    }).collect();
    assert_eq!(blocked, &cooling, "{case}");
    assert_eq!(noli_gateway::protocol::encode_error(WireProtocol::AnthropicMessages, error).0, 429, "{case}");
}

#[tokio::test]
async fn fallback_that_cannot_serve_keeps_the_cooling_primarys_429() {
    for case in ["router", "prepare", "adapter", "replan", "missing", "unroutable"] {
        let mock = MockUpstream::start().await;
        let fallbacks: &[&str] = if case == "missing" { &["gpt-missing", "gpt-5.3-codex"] } else { &["gpt-5.3-codex"] };
        let (fixture, until) = cooling_primary(&mock, fallbacks, case == "replan", case == "adapter", &[], |policy| {
            // Routing never plans a weight-0 account: account-2 sits beside
            // a refusing account-1, or account-1 is the fallback's only account.
            let unplanned = match case { "replan" => "account-2", "unroutable" => "account-1", _ => return };
            policy.accounts.insert(AccountId::new(unplanned), noli_gateway::policy::AccountRule { weight: 0, ..Default::default() });
        }).await;
        let chunks = collect(&fixture, main_role_request(matches!(case, "router" | "adapter" | "missing" | "unroutable"))).await;
        assert_primary_cooling(&chunks, until, &["account-0"], case);
        let rows = if case == "adapter" { vec![("failed_before_delivery".into(), None)] } else { Vec::new() };
        assert_eq!(fixture.rows(), rows, "{case}");
        assert!(mock.requests().is_empty(), "{case}");
    }
}

/// Plans through `inner` but refuses every admission to `busy`, as when
/// another request takes its last slot between planning and admission.
struct LostAdmission {
    inner: Arc<dyn Router>,
    busy: AccountId,
}
impl Router for LostAdmission {
    fn plan(&self, request: &RouteRequest<'_>) -> Result<Vec<RouteCandidate>, RouteError> {
        self.inner.plan(request)
    }
    fn admit(&self, candidate: &RouteCandidate) -> Result<ConcurrencyPermit, Busy> {
        if candidate.account == self.busy {
            return Err(Busy);
        }
        self.inner.admit(candidate)
    }
    fn observe(&self, candidate: &RouteCandidate, observation: &AttemptObservation) {
        self.inner.observe(candidate, observation);
    }
}

#[tokio::test]
async fn fallback_with_its_own_outcome_reports_it_despite_a_refusing_account() {
    use noli_gateway::canonical::{PoolExhaustionReason, QuotaScope};
    for case in ["dispatched", "admission", "preflight", "quota", "overloaded"] {
        let mock = MockUpstream::start().await;
        mock.repeat(Method::POST, "/responses", Reply::json(StatusCode::TOO_MANY_REQUESTS,
            &json!({"error":{"code":"rate_limit_exceeded"}})).header("retry-after", "7"));
        let blocked = match case {
            "quota" => vec![("account-2", "gpt-5.3-codex", ErrorClass::QuotaExhausted { scope: QuotaScope::Model, resets_ms: None })],
            "overloaded" => vec![("account-2", "gpt-5.3-codex", ErrorClass::Overloaded)],
            _ => Vec::new(),
        };
        let (mut fixture, _) = cooling_primary(&mock, &["gpt-5.3-codex"], true, false, &blocked, |policy| {
            // The lost admission ends the round: no re-plan sees the slot taken.
            if case == "admission" {
                policy.patience.accounts_per_round = Some(1);
            }
        }).await;
        if case == "admission" {
            let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
            snapshot.router = Arc::new(LostAdmission { inner: snapshot.router.clone(), busy: AccountId::new("account-2") });
            fixture.executor.source = Arc::new(Source(snapshot));
        }
        if case == "preflight" {
            let account = AccountId::new("account-2");
            fixture.access.awaiting_refresh.lock().insert(account.clone(), fixture_generation(&account));
        }
        // account-1 refuses the temperature; account-2 has its own outcome.
        let chunks = collect(&fixture, main_role_request(false)).await;
        let error = error(&chunks);
        match case {
            "dispatched" | "admission" => assert!(matches!(error, GatewayError::PoolExhausted { reason: PoolExhaustionReason::BusyOrCooling, model, .. }
                if model == "gpt-5.3-codex"), "{case}: {chunks:?}"),
            "preflight" => assert!(matches!(error, GatewayError::Preflight { .. }), "{case}: {chunks:?}"),
            "quota" => assert!(matches!(error, GatewayError::PoolExhausted { reason: PoolExhaustionReason::QuotaExhausted, model, .. }
                if model == "gpt-5.3-codex"), "{case}: {chunks:?}"),
            _ => assert!(matches!(error, GatewayError::Upstream { class: ErrorClass::Overloaded, .. }), "{case}: {chunks:?}"),
        }
        let sent = mock.requests();
        assert_eq!(sent.len(), usize::from(case == "dispatched"), "{case}");
        if let Some(sent) = sent.first() {
            assert_eq!(sent.json()["model"], "gpt-5.3-codex");
        }
    }
}

#[tokio::test]
async fn fallback_that_cannot_serve_lets_a_later_fallback_serve() {
    for unusable in ["gpt-5.3-codex", "gpt-missing"] {
        let mock = MockUpstream::start().await;
        mock.push(Method::POST, "/responses", success());
        // Only the primary's usage limit triggers fallbacks: a fallback that
        // replaced it with its own refusal or 404 would end the walk.
        let (fixture, _) = cooling_primary(&mock, &[unusable, "gpt-5.2"], false, false, &[], |policy| {
            policy.switch_models_when.unavailable = false;
        }).await;
        let chunks = collect(&fixture, main_role_request(true)).await;
        assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(_)]), "{unusable}: {chunks:?}");
        assert_eq!(fixture.rows(), vec![("succeeded".into(), Some(200))], "{unusable}");
        let sent = mock.requests();
        assert_eq!(sent.len(), 1, "{unusable}");
        assert_eq!(sent[0].json()["model"], "gpt-5.2", "{unusable}");
    }
}

#[tokio::test]
async fn primary_refusal_and_fallbackless_cooling_keep_their_own_errors() {
    // A primary that cannot serve the request it was asked for still refuses it.
    let mock = MockUpstream::start().await;
    let (fixture, _) = cooling_primary(&mock, &[], false, false, &[], |policy| {
        policy.roles.insert(RoleName::new("default"), RoleRoute {
            primary: ModelRef::new("gpt-5.3-codex"),
            effort: None,
            fallbacks: vec![ModelRef::new("gpt-5.2")],
        });
    }).await;
    let mut request = main_role_request(true);
    let mut body: Value = serde_json::from_slice(&request.body).unwrap();
    body["model"] = json!("gpt-5.3-codex");
    request.body = Bytes::from(body.to_string());
    request.operation = ClientOperation::Generate(noli_gateway::protocol::parse_request(request.protocol, &request.body, None).unwrap());
    let chunks = collect(&fixture, request).await;
    assert!(matches!(error(&chunks), GatewayError::Capability { feature, model } if feature == "parallel tools" && model == "gpt-5.3-codex"), "{chunks:?}");
    assert_eq!(noli_gateway::protocol::encode_error(WireProtocol::AnthropicMessages, error(&chunks)).0, 400);
    // A cooling primary without fallbacks reports its cooldown.
    let mock = MockUpstream::start().await;
    let (fixture, until) = cooling_primary(&mock, &[], false, false, &[], |_| {}).await;
    assert_primary_cooling(&collect(&fixture, main_role_request(true)).await, until, &["account-0"], "no fallbacks");
    assert!(fixture.rows().is_empty());
}

/// #158: a metered fallback that refuses the request is skipped as if it
/// were not configured, so the native primary's spent retry stays terminal.
#[cfg(unix)]
#[tokio::test]
async fn skipped_metered_fallback_keeps_native_retry_exhaustion() {
    let mock = MockUpstream::start().await;
    mock.repeat(Method::POST, "/responses", Reply::json(StatusCode::TOO_MANY_REQUESTS,
        &json!({"error":{"code":"usage_limit_reached"}})));
    let mut policy = RoutingPolicy::default();
    policy.roles.insert(RoleName::new("default"), RoleRoute {
        primary: ModelRef::new("gpt-5.4"),
        effort: None,
        fallbacks: vec![ModelRef::new("gpt-5.3-codex")],
    });
    let (mut fixture, adapter) = native_fixture::create(&mock, policy).await;
    // account-0 serves only the primary through the official client;
    // account-1 serves only the metered fallback, which refuses temperature.
    let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
    let metered = snapshot.accounts.get_mut(&AccountId::new("account-1")).unwrap();
    metered.channel = Channel::ApiKey { workspace_id: None };
    fixture.store.upsert(metered.clone()).unwrap();
    for (account, model) in [("account-0", "gpt-5.4"), ("account-1", "gpt-5.3-codex")] {
        let record = &snapshot.accounts[&AccountId::new(account)];
        let mut capabilities = snapshot.catalog.resolve(model, &caller(true).scope, 2).unwrap()
            .iter().find(|resolved| resolved.account == record.id).unwrap().capabilities.clone();
        if account == "account-1" {
            capabilities.controls = Some(controls(false));
        }
        fixture.store.save_catalog_snapshot(&record.id, 1, Some(vec![DiscoveredModel {
            id: model.into(), display_name: None, capabilities: Some(capabilities),
        }])).unwrap();
    }
    let catalog = CatalogStore::new(fixture.store.clone());
    catalog.register(adapter).unwrap();
    snapshot.catalog = Arc::new(catalog.snapshot(2).unwrap());
    fixture.router = Arc::new(FakeRouter { catalog: snapshot.catalog.clone(), rounds: Mutex::default(), admitted: Mutex::default(), observed: Mutex::default() });
    snapshot.router = fixture.router.clone();
    fixture.executor.source = Arc::new(Source(snapshot));
    let mut request = replay_request(json!([{"role":"user","content":"fallback boundary"}]));
    request.body = Bytes::from(json!({"model":"gpt-5.4","stream":true,"temperature":0.5,
        "input":[{"role":"user","content":"fallback boundary"}]}).to_string());
    request.operation = ClientOperation::Generate(noli_gateway::protocol::parse_request(request.protocol, &request.body, None).unwrap());
    request.role = Some(RoleName::new("default"));
    let termination = request.termination.clone();
    let chunks = collect(&fixture, request).await;
    assert!(matches!(error(&chunks), GatewayError::PoolExhausted { model, .. } if model == "gpt-5.4"), "{chunks:?}");
    assert_eq!(mock.requests().len(), 1);
    assert_eq!(*fixture.router.admitted.lock(), [AccountId::new("account-0")]);
    assert!(termination.native_retry_exhausted());
}

/// #158: a fallback whose every account refuses the request through the
/// official client, or cannot take its authenticated history, is skipped
/// and the cooling primary's 429 stands, even when a sibling first failed
/// to sign in (that account would refuse the same body once signed in) and
/// another account offering the fallback is never planned ("unplanned"),
/// whether a re-plan or the per-round attempt cap ("capped") ends the round.
/// A sibling the planner really blocks keeps the fallback's own outcome
/// ("blocked").
#[cfg(unix)]
#[tokio::test]
async fn refused_native_fallback_is_skipped_unless_a_sibling_is_blocked() {
    for case in ["refusal", "preflight", "unplanned", "capped", "blocked", "projection"] {
        let mock = MockUpstream::start().await;
        let mut policy = RoutingPolicy { schedule: ScheduleMode::OneAtATime, ..Default::default() };
        policy.patience.max_wait_s = 0;
        if case == "capped" {
            policy.patience.accounts_per_round = Some(2);
        }
        policy.roles.insert(RoleName::new("default"), RoleRoute {
            primary: ModelRef::new("gpt-5.4"),
            effort: None,
            fallbacks: vec![ModelRef::new("gpt-5.3-codex")],
        });
        let (mut fixture, adapter) = native_fixture::create(&mock, policy).await;
        let mut input = json!([{"role":"user","content":"NATIVE_BODY_REFUSAL"}]);
        if case == "projection" {
            // account-0 authenticates reasoning as `gpt-5.4`. Moving it to
            // any fallback target needs every replayed item complete.
            mock.push(Method::POST, "/responses", replay_response("response-a", "reason-a", "cipher-a"));
            let seed = collect(&fixture, replay_request(json!([{"role":"user","content":"first message"}]))).await;
            assert!(!seed.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{seed:?}");
            input = json!([
                {"role":"user","content":"first message"},
                {"type":"reasoning","id":"reason-a","encrypted_content":"cipher-a","summary":[]},
                {"type":"function_call","call_id":"pending-call","name":"write_file","arguments":"{}","status":"in_progress"},
                {"role":"user","content":"continue"}
            ]);
        }
        if matches!(case, "preflight" | "unplanned" | "capped" | "blocked") {
            let account = AccountId::new("account-0");
            fixture.access.awaiting_refresh.lock().insert(account.clone(), fixture_generation(&account));
        }
        if matches!(case, "unplanned" | "capped" | "blocked") {
            // A metered account-2 offers the fallback, at weight 0 unless the
            // planner is to block it on its usage limit.
            add_metered_account(&mut fixture, adapter, &["gpt-5.3-codex"], noli_gateway::policy::AccountRule {
                weight: u32::from(case == "blocked"), ..Default::default()
            }).await;
        }
        let mut cooldowns = vec![
            ("account-0", "gpt-5.4", ErrorClass::Transient),
            ("account-1", "gpt-5.4", ErrorClass::Transient),
        ];
        if case == "blocked" {
            cooldowns.push(("account-2", "gpt-5.3-codex", ErrorClass::QuotaExhausted {
                scope: noli_gateway::canonical::QuotaScope::Model, resets_ms: None,
            }));
        }
        let until = route_with_cooldowns(&mut fixture, &cooldowns).await;
        let mut request = replay_request(input);
        request.role = Some(RoleName::new("default"));
        let chunks = collect(&fixture, request).await;
        if case == "blocked" {
            assert!(matches!(error(&chunks), GatewayError::PoolExhausted {
                reason: noli_gateway::canonical::PoolExhaustionReason::QuotaExhausted, model, ..
            } if model == "gpt-5.3-codex"), "{case}: {chunks:?}");
        } else {
            assert_primary_cooling(&chunks, until, &["account-0", "account-1"], case);
        }
        assert_eq!(mock.requests().len(), usize::from(case == "projection"), "{case}");
        if matches!(case, "preflight" | "unplanned" | "capped" | "blocked") {
            assert_eq!(fixture.access.calls.lock().first(), Some(&AccountId::new("account-0")), "the sibling failed to sign in before the refusal");
        }
    }
}

/// Adds metered account-2 to a native fixture, offering `models` (with
/// `gpt-5.3-codex`'s capabilities) under routing `rule`.
#[cfg(unix)]
async fn add_metered_account(fixture: &mut Fixture, adapter: Arc<dyn ProviderAdapter>, models: &[&str], rule: noli_gateway::policy::AccountRule) {
    let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
    let id = AccountId::new("account-2");
    let mut record = snapshot.accounts[&AccountId::new("account-1")].clone();
    record.id = id.clone();
    record.label = "account-2".into();
    record.secret = SecretRef::for_account(&id);
    record.channel = Channel::ApiKey { workspace_id: None };
    fixture.store.upsert(record.clone()).unwrap();
    let mut headers = fixture.access.headers.clone();
    headers.insert(id.clone(), AuthHeader::Bearer("synthetic-c".to_owned().into()));
    let access = Arc::new(Access {
        calls: Mutex::default(),
        awaiting_refresh: Mutex::new(fixture.access.awaiting_refresh.lock().clone()),
        headers,
    });
    fixture.executor.access = access.clone();
    fixture.access = access;
    let capabilities = snapshot.catalog.resolve("gpt-5.3-codex", &caller(true).scope, 2).unwrap()[0].capabilities.clone();
    fixture.store.save_catalog_snapshot(&id, 1, Some(models.iter().map(|model| DiscoveredModel {
        id: (*model).into(), display_name: None, capabilities: Some(capabilities.clone()),
    }).collect())).unwrap();
    snapshot.accounts.insert(id.clone(), record);
    let mut policy = (*snapshot.policy).clone();
    policy.accounts.insert(id.clone(), rule);
    snapshot.policy = Arc::new(policy);
    let catalog = CatalogStore::new(fixture.store.clone());
    catalog.register(adapter).unwrap();
    snapshot.catalog = Arc::new(catalog.snapshot(2).unwrap());
    for model in models {
        assert!(snapshot.catalog.resolve(model, &caller(true).scope, 2).unwrap().iter().any(|resolved| resolved.account == id), "{model}");
    }
    fixture.executor.source = Arc::new(Source(snapshot));
}

/// #158: a fallback reports only outcomes of accounts that have not refused
/// since. Subscriptions lead (#183), so account-0 cannot sign in, account-1's
/// official client refuses for both, and only then metered account-2 fails
/// retryably: account-2's transient failure, not account-0's covered
/// preflight, decides that the next fallback runs.
#[cfg(unix)]
#[tokio::test]
async fn covered_failure_does_not_replace_a_live_fallback_outcome() {
    use noli_gateway::policy::AccountRule;
    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/responses", Reply::json(StatusCode::BAD_GATEWAY, &json!({"error":{"message":"upstream unavailable"}})));
    mock.push(Method::POST, "/responses", replay_response("served", "reason-served", "cipher-served"));
    let mut policy = RoutingPolicy { schedule: ScheduleMode::OneAtATime, ..Default::default() };
    policy.patience.max_wait_s = 0;
    policy.roles.insert(RoleName::new("default"), RoleRoute {
        primary: ModelRef::new("gpt-5.4"),
        effort: None,
        fallbacks: vec![ModelRef::new("gpt-5.3-codex"), ModelRef::new("gpt-5.2")],
    });
    for (account, order) in [("account-0", 1), ("account-1", 2)] {
        policy.accounts.insert(AccountId::new(account), AccountRule { order, ..Default::default() });
    }
    let (mut fixture, adapter) = native_fixture::create(&mock, policy).await;
    add_metered_account(&mut fixture, adapter, &["gpt-5.3-codex", "gpt-5.2"], AccountRule { order: 0, ..Default::default() }).await;
    let account = AccountId::new("account-0");
    fixture.access.awaiting_refresh.lock().insert(account.clone(), fixture_generation(&account));
    route_with_cooldowns(&mut fixture, &[
        ("account-0", "gpt-5.4", ErrorClass::Transient),
        ("account-1", "gpt-5.4", ErrorClass::Transient),
    ]).await;
    let mut request = replay_request(json!([{"role":"user","content":"NATIVE_BODY_REFUSAL"}]));
    request.role = Some(RoleName::new("default"));
    let chunks = collect(&fixture, request).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    assert_eq!(fixture.access.calls.lock()[..3], [account.clone(), AccountId::new("account-1"), AccountId::new("account-2")], "subscriptions before the metered account");
    let sent = mock.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!((sent[0].json()["model"].as_str(), sent[1].json()["model"].as_str()), (Some("gpt-5.3-codex"), Some("gpt-5.2")));
}

#[tokio::test]
async fn websocket_native_regression_after_delivery_never_reaches_client_or_replays() {
    use support::mock_upstream::{WsFrame, WsStep};
    for invalid in [
        json!({"type":"response.output_text.delta","sequence_number":1,"output_index":0,"delta":"stale"}),
        json!({"type":"response.in_progress","sequence_number":3,"response":{"id":"other-response"}}),
    ] {
        let mock = MockUpstream::start().await;
        let mut created = start();
        created["sequence_number"] = json!(2);
        mock.push(Method::GET, "/responses", Reply::websocket([
            WsStep::Expect,
            WsStep::Send(WsFrame::Text(created.to_string())),
            WsStep::Send(WsFrame::Text(invalid.to_string())),
            WsStep::Hang,
        ]));
        let fixture = Fixture::new(&mock, RoutingPolicy::default(), 3);
        let mut req = request(true);
        req.transport = ClientTransport::WebSocket;
        req.body = Bytes::from(json!({"type":"response.create","model":"gpt-5.4","input":"hello"}).to_string());
        let chunks = collect(&fixture, req).await;
        assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(bytes), ClientChunk::Event(StreamEvent::Error(_))] if bytes.as_ref() == created.to_string().as_bytes()));
        assert_eq!(mock.requests().len(), 1, "accepted request must not replay");
        assert_eq!(fixture.rows().len(), 1);
        assert_eq!(fixture.rows()[0].0, "failed_after_delivery");
    }
}

#[tokio::test]
async fn websocket_policy_transition_requires_full_input_before_destination_dispatch() {
    use noli_gateway::policy::project_router::RouterConfig;
    use noli_gateway::provider::openai::ws::Session;
    use noli_gateway::router::{PolicyRouter, SystemClock, cooldown::SqliteRoutingState};
    use support::mock_upstream::{WsFrame, WsStep};
    let mock = MockUpstream::start().await;
    let created = |id| WsStep::Send(WsFrame::Text(json!({"type":"response.created","response":{"id":id,"model":"gpt-5.4","status":"in_progress","output":[]}}).to_string()));
    let completed = |id, output: Value| WsStep::Send(WsFrame::Text(json!({"type":"response.completed","response":{"id":id,"model":"gpt-5.4","status":"completed","output":output}}).to_string()));
    let opaque = json!({"type":"reasoning","id":"source-reason","encrypted_content":"source-cipher","summary":[]});
    mock.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), completed("one", json!([opaque.clone()])), WsStep::Hang]));
    mock.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("two"), completed("two", json!([])), WsStep::Hang]));
    let policy = RoutingPolicy { schedule: ScheduleMode::TakeTurns, keep_conversations_together: false, ..Default::default() };
    let mut fixture = Fixture::new(&mock, policy, 1);
    let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
    let router = Arc::new(PolicyRouter::new(
        RouterConfig::from_catalog((*snapshot.policy).clone(), (*snapshot.catalog).clone(), noli_gateway::auth::lifecycle::now_ms()),
        Arc::new(noli_gateway::quota::QuotaReader::new(fixture.store.clone())),
        Arc::new(noli_gateway::pricing::Pricing::new(fixture.store.clone())),
        Arc::new(SqliteRoutingState(fixture.store.clone())), Arc::new(SystemClock), 0,
    ).unwrap());
    snapshot.router = router.clone();
    fixture.executor.source = Arc::new(Source(snapshot.clone()));
    let disconnect = CancellationToken::new();
    let session = Session::new(&caller(true), disconnect.clone());
    let turn = |previous: Option<&str>, session: Arc<Session>, input: Value| {
        let mut req = replay_request(input);
        let mut value: Value = serde_json::from_slice(&req.body).unwrap();
        value["type"] = json!("response.create");
        if let Some(id) = previous { value["previous_response_id"] = json!(id); }
        req.body = Bytes::from(value.to_string());
        req.operation = ClientOperation::Generate(noli_gateway::protocol::parse_request(req.protocol, &req.body, None).unwrap());
        req.transport = ClientTransport::WebSocket;
        req.session = Some(session);
        req
    };
    let first = collect(&fixture, turn(None, session.clone(), json!([{"role":"user","content":"first message"}]))).await;
    assert!(!first.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{first:?}");
    assert_eq!(session.account(), Some(AccountId::new("account-0")));
    let mut disabled = (*snapshot.policy).clone();
    disabled.accounts.insert(AccountId::new("account-0"), noli_gateway::policy::AccountRule { enabled: false, ..Default::default() });
    router.replace_config(RouterConfig::from_catalog(disabled.clone(), (*snapshot.catalog).clone(), noli_gateway::auth::lifecycle::now_ms()));
    snapshot.policy = Arc::new(disabled);
    fixture.executor.source = Arc::new(Source(snapshot));
    let chunks = collect(&fixture, turn(Some("one"), session.clone(), json!([{"role":"user","content":"delta only"}]))).await;
    assert!(matches!(error(&chunks), GatewayError::StaleChain { diagnostic: None, .. }));
    assert_eq!(fixture.access.calls.lock().len(), 1, "a delta must never reach a different account");
    assert_eq!(mock.requests().len(), 1);
    let full = json!([{"role":"user","content":"first message"}, opaque, {"type":"function_call","call_id":"done","name":"write_file","arguments":"{}"}, {"type":"function_call_output","call_id":"done","output":"already completed"}, {"role":"user","content":"second message"}]);
    let chunks = collect(&fixture, turn(None, session.clone(), full)).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    assert_eq!(session.account(), Some(AccountId::new("account-1")));
    assert_eq!(*fixture.access.calls.lock(), vec![AccountId::new("account-0"), AccountId::new("account-1")]);
    let requests = mock.requests();
    let WsFrame::Text(frame) = &requests[1].ws_received[0] else { panic!("expected native create frame") };
    let sent: Value = serde_json::from_str(frame).unwrap();
    assert!(sent.get("previous_response_id").is_none());
    assert!(!frame.contains("source-cipher"));
    assert_eq!(sent["input"][0]["content"], "first message");
    assert_eq!(sent["input"][2]["output"], "already completed");
    assert_eq!(sent["input"][3]["content"], "second message");
    disconnect.cancel(); mock.wait_end(0).await; mock.wait_end(1).await;
}

fn anthropic_lifecycle_fixture(mock: &MockUpstream) -> (Fixture, ClientRequest) {
    lifecycle_fixture(anthropic_adapter(mock))
}
fn anthropic_adapter(mock: &MockUpstream) -> Arc<dyn ProviderAdapter> {
    use noli_gateway::provider::anthropic::AnthropicAdapter;
    Arc::new(AnthropicAdapter::with_base_url(format!("{}/", mock.base_url()).parse().unwrap()).unwrap())
}
fn lifecycle_fixture(adapter: Arc<dyn ProviderAdapter>) -> (Fixture, ClientRequest) {
    let mut policy = RoutingPolicy::default();
    policy.patience.max_wait_s = 1;
    let mut fixture = Fixture::with_accounts(&[(adapter, Channel::ApiKey { workspace_id: None }, &["claude-haiku-4-5"])], policy, 3);
    fixture.executor.timeouts = noli_gateway::exec::ExecutionTimeouts {
        first_event: Duration::from_secs(2),
        stream_idle: Duration::from_millis(150),
        total: Duration::from_millis(50),
        delivery: Duration::from_millis(150),
        ..Default::default()
    };
    fixture.executor.keepalive = Duration::from_millis(10);
    let mut req = request(true);
    req.protocol = WireProtocol::AnthropicMessages;
    req.body = Bytes::from_static(br#"{"model":"claude-haiku-4-5","max_tokens":128,"stream":true,"messages":[{"role":"user","content":"hello"}]}"#);
    req.operation = ClientOperation::Generate(noli_gateway::protocol::parse_request(req.protocol, &req.body, None).unwrap());
    (fixture, req)
}
fn anthropic_start() -> Value {
    json!({"type":"message_start","message":{"id":"lifecycle","model":"claude-haiku-4-5","usage":{"input_tokens":10,"output_tokens":0}}})
}
fn anthropic_frame(value: Value) -> Bytes {
    Bytes::from(format!("event: {}\ndata: {value}\n\n", value["type"].as_str().unwrap()))
}

fn anthropic_tool_loop(signature: &str) -> Value {
    json!([
        {"role":"user","content":"write the file"},
        {"role":"assistant","content":[
            {"type":"thinking","thinking":"plan the write","signature":signature},
            {"type":"tool_use","id":"toolu_write","name":"write_file","input":{"path":"done"}}
        ]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_write","content":"written once"}]}
    ])
}
fn anthropic_text_reply(id: &str) -> Reply {
    Reply::chunked("text/event-stream", [
        anthropic_frame(json!({"type":"message_start","message":{"id":id,"model":"claude-haiku-4-5","usage":{"input_tokens":10,"output_tokens":0}}})),
        anthropic_frame(json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"continued"}})),
        anthropic_frame(json!({"type":"content_block_stop","index":0})),
        anthropic_frame(json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}})),
        anthropic_frame(json!({"type":"message_stop"})),
    ])
}
fn anthropic_request(messages: Value) -> ClientRequest {
    let mut req = request(true);
    req.protocol = WireProtocol::AnthropicMessages;
    req.body = Bytes::from(json!({"model":"claude-haiku-4-5","max_tokens":128,"stream":true,"messages":messages}).to_string());
    req.operation = ClientOperation::Generate(noli_gateway::protocol::parse_request(req.protocol, &req.body, None).unwrap());
    req
}

// A Claude tool loop from before durable provenance carries a signature this
// gateway never recorded. Anthropic requires the turn's thinking block back
// unchanged with its tool result, and verifies the signature itself, so the
// thread continues with exact bytes.
#[tokio::test]
async fn pre_provenance_claude_tool_loop_continues_with_its_thinking_block() {
    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/v1/messages", anthropic_text_reply("continued"));
    let (fixture, _) = anthropic_lifecycle_fixture(&mock);
    let req = anthropic_request(anthropic_tool_loop("pre-provenance-signature"));
    let chunks = collect(&fixture, req).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let sent: Value = serde_json::from_slice(&mock.requests()[0].body).unwrap();
    assert_eq!(sent["messages"], anthropic_tool_loop("pre-provenance-signature"), "the unchanged thinking block reaches Anthropic");
}

// Expiring soonest (or any eligibility change) moves a Claude tool loop from
// account A to B. Anthropic signatures are portable across accounts, and the
// tool result needs its thinking block unchanged, so B receives A's block.
#[tokio::test]
async fn claude_tool_loop_moves_accounts_with_its_thinking_block_unchanged() {
    use noli_gateway::policy::project_router::RouterConfig;
    use noli_gateway::router::{PolicyRouter, SystemClock, cooldown::SqliteRoutingState};
    let mock = MockUpstream::start().await;
    let adapter = anthropic_adapter(&mock);
    let mut fixture = Fixture::with_accounts(&[(adapter.clone(), Channel::ApiKey { workspace_id: None }, &["claude-haiku-4-5"]), (adapter, Channel::ApiKey { workspace_id: None }, &["claude-haiku-4-5"])], RoutingPolicy::default(), 1);
    let key = |value: &str| AuthHeader::Header { name: http::HeaderName::from_static("x-api-key"), value: value.to_owned().into() };
    let access = Arc::new(Access { calls: Mutex::default(), awaiting_refresh: Mutex::default(), headers: [
        (AccountId::new("account-0"), key("synthetic-a")), (AccountId::new("account-1"), key("synthetic-b")),
    ].into() });
    fixture.executor.access = access.clone(); fixture.access = access;
    mock.push(Method::POST, "/v1/messages", Reply::chunked("text/event-stream", [
        anthropic_frame(json!({"type":"message_start","message":{"id":"plan","model":"claude-haiku-4-5","usage":{"input_tokens":10,"output_tokens":0}}})),
        anthropic_frame(json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}})),
        anthropic_frame(json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"plan the write"}})),
        anthropic_frame(json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"account-a-signature"}})),
        anthropic_frame(json!({"type":"content_block_stop","index":0})),
        anthropic_frame(json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_write","name":"write_file","input":{}}})),
        anthropic_frame(json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"done\"}"}})),
        anthropic_frame(json!({"type":"content_block_stop","index":1})),
        anthropic_frame(json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":5}})),
        anthropic_frame(json!({"type":"message_stop"})),
    ]));
    let chunks = collect(&fixture, anthropic_request(json!([{"role":"user","content":"write the file"}]))).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    assert_eq!(mock.requests()[0].headers["x-api-key"], "synthetic-a");
    let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
    let mut policy = (*snapshot.policy).clone();
    policy.accounts.insert(AccountId::new("account-0"), noli_gateway::policy::AccountRule { enabled: false, ..Default::default() });
    policy.accounts.insert(AccountId::new("account-1"), noli_gateway::policy::AccountRule::default());
    snapshot.policy = Arc::new(policy);
    snapshot.router = Arc::new(PolicyRouter::new(
        RouterConfig::from_catalog((*snapshot.policy).clone(), (*snapshot.catalog).clone(), noli_gateway::auth::lifecycle::now_ms()),
        Arc::new(noli_gateway::quota::QuotaReader::new(fixture.store.clone())), Arc::new(noli_gateway::pricing::Pricing::new(fixture.store.clone())),
        Arc::new(SqliteRoutingState(fixture.store.clone())), Arc::new(SystemClock), 0,
    ).unwrap());
    fixture.executor.source = Arc::new(Source(snapshot));
    mock.push(Method::POST, "/v1/messages", anthropic_text_reply("continued"));
    let chunks = collect(&fixture, anthropic_request(anthropic_tool_loop("account-a-signature"))).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].headers["x-api-key"], "synthetic-b");
    let sent: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(sent["messages"], anthropic_tool_loop("account-a-signature"), "B receives the tool loop's thinking block unchanged");
}

/// Delegates to a real adapter, keeping each attempt's transport progress so
/// a paced test can tell when the executor has read the bytes it released,
/// and counting dispatches so a test can tell when a retry starts.
struct Observed {
    inner: Arc<dyn ProviderAdapter>,
    progress: Mutex<Option<noli_gateway::provider::AttemptProgress>>,
    sends: tokio::sync::watch::Sender<usize>,
    projections: std::sync::atomic::AtomicUsize,
}
impl Observed {
    fn new(inner: Arc<dyn ProviderAdapter>) -> Arc<Self> {
        Arc::new(Self { inner, progress: Mutex::default(), sends: tokio::sync::watch::Sender::new(0), projections: Default::default() })
    }
    fn received(&self) -> Option<tokio::time::Instant> {
        self.progress.lock().as_ref().and_then(|progress| progress.last_received())
    }
    /// Resolves once `count` attempts have started dispatching.
    async fn sent(&self, count: usize) {
        self.sends.subscribe().wait_for(|sent| *sent >= count).await.expect("the adapter outlives the test");
    }
}
#[async_trait]
impl ProviderAdapter for Observed {
    fn family(&self) -> noli_gateway::provider::ProviderFamily {
        self.inner.family()
    }
    fn native_protocol(&self, channel: &Channel, model: &str) -> WireProtocol {
        self.inner.native_protocol(channel, model)
    }
    fn capabilities(&self, account: &AccountRecord, model: &str) -> Option<noli_gateway::provider::ModelCapabilities> {
        self.inner.capabilities(account, model)
    }
    fn supports_history_projection(&self, protocol: WireProtocol) -> bool {
        self.inner.supports_history_projection(protocol)
    }
    async fn project_history(
        &self,
        request: &noli_gateway::canonical::CanonicalRequest,
        caller: &CallerIdentity,
        target: Option<&noli_gateway::canonical::ReasoningOrigin>,
        protocol: WireProtocol,
        bytes: Bytes,
    ) -> Result<Bytes, noli_gateway::provider::ProviderError> {
        self.projections.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.project_history(request, caller, target, protocol, bytes).await
    }
    async fn discover(
        &self,
        account: &noli_gateway::provider::AccountCtx,
        cancel: &CancellationToken,
    ) -> Result<Vec<DiscoveredModel>, noli_gateway::provider::ProviderError> {
        self.inner.discover(account, cancel).await
    }
    fn builtin_models(&self, account: &AccountRecord) -> Option<std::sync::Arc<[DiscoveredModel]>> {
        self.inner.builtin_models(account)
    }
    async fn send(
        &self,
        ctx: noli_gateway::provider::AttemptCtx,
        body: noli_gateway::provider::UpstreamBody,
        cancel: CancellationToken,
    ) -> Result<noli_gateway::provider::UpstreamResponse, noli_gateway::provider::ProviderError> {
        *self.progress.lock() = Some(ctx.progress.clone());
        self.sends.send_modify(|sent| *sent += 1);
        self.inner.send(ctx, body, cancel).await
    }
    fn classify(&self, status: u16, headers: &HeaderMap, body: &[u8]) -> ErrorClass {
        self.inner.classify(status, headers, body)
    }
    fn observe_quota(&self, headers: &HeaderMap, now_ms: i64) -> Option<noli_gateway::QuotaObservation> {
        self.inner.observe_quota(headers, now_ms)
    }
    fn key_prefixes(&self) -> &'static [noli_gateway::KeyPrefix] {
        self.inner.key_prefixes()
    }
}

/// How long a test may hold the paused clock. Only a liveness bound: virtual
/// time cannot pass while a test holds it.
const HOLD: Duration = Duration::from_secs(30);

/// Yields until `ready()`, holding the paused clock meanwhile.
///
/// Loopback bytes in flight carry no virtual timestamp. If the runtime idled
/// while they were, Tokio would auto-advance the clock to the next timer and
/// could expire a budget those bytes were about to satisfy. Yielding keeps the
/// runtime busy, and a busy runtime never advances the clock.
async fn hold_until(what: &str, ready: impl Fn() -> bool) {
    let bound = std::time::Instant::now() + HOLD;
    while !ready() {
        assert!(std::time::Instant::now() < bound, "timed out waiting until {what}");
        tokio::task::yield_now().await;
    }
}

/// Drives `future` to completion while holding the paused clock, as
/// [`hold_until`] does.
async fn holding<F: Future>(what: &str, future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let bound = std::time::Instant::now() + HOLD;
    loop {
        if let std::task::Poll::Ready(output) = futures::poll!(future.as_mut()) {
            return output;
        }
        assert!(std::time::Instant::now() < bound, "timed out waiting until {what}");
        tokio::task::yield_now().await;
    }
}

fn observed_lifecycle_fixture(mock: &MockUpstream) -> (Fixture, ClientRequest, Arc<Observed>) {
    let upstream = Observed::new(anthropic_adapter(mock));
    let (fixture, req) = lifecycle_fixture(upstream.clone());
    (fixture, req, upstream)
}

/// An upstream stream whose chunks the test releases itself, one per gap of
/// paused virtual time, so the stream budgets see exactly the intervals the
/// test states however loaded the machine is.
struct Paced {
    upstream: Arc<Observed>,
    gate: Arc<tokio::sync::Semaphore>,
    chunks: usize,
}
fn paced_lifecycle_fixture(mock: &MockUpstream, chunks: Vec<Bytes>) -> (Fixture, ClientRequest, Paced) {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let count = chunks.len();
    mock.push(Method::POST, "/v1/messages", Reply::chunked("text/event-stream", chunks).chunk_gate(gate.clone()));
    let (fixture, req, upstream) = observed_lifecycle_fixture(mock);
    (fixture, req, Paced { upstream, gate, chunks: count })
}
impl Paced {
    /// Collects the client stream while releasing every chunk, `gap` apart.
    /// After each release the clock is held until the executor's transport
    /// progress records that same instant.
    async fn collect(&self, fixture: &Fixture, request: ClientRequest, gap: Duration) -> Vec<ClientChunk> {
        let release = async {
            for chunk in 0..self.chunks {
                if chunk > 0 {
                    tokio::time::sleep(gap).await;
                }
                self.gate.add_permits(1);
                let released = tokio::time::Instant::now();
                hold_until(&format!("the executor read upstream chunk {chunk}"), || self.upstream.received() == Some(released)).await;
            }
        };
        let mut collecting = std::pin::pin!(collect(fixture, request));
        // A failing execution ends the client stream before every chunk is read.
        tokio::select! {
            chunks = &mut collecting => chunks,
            () = release => collecting.await,
        }
    }
}

#[tokio::test(start_paused = true)]
async fn active_anthropic_generation_outlives_total_and_account_wait_budgets() {
    let mock = MockUpstream::start().await;
    let mut chunks = vec![anthropic_frame(anthropic_start()), anthropic_frame(json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}))];
    chunks.extend((0..30).map(|_| anthropic_frame(json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"active"}}))));
    chunks.push(anthropic_frame(json!({"type":"content_block_stop","index":0})));
    chunks.push(anthropic_frame(json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":30}})));
    chunks.push(anthropic_frame(json!({"type":"message_stop"})));
    let (fixture, req, paced) = paced_lifecycle_fixture(&mock, chunks);
    let termination = req.termination.clone();
    let started = tokio::time::Instant::now();
    let chunks = paced.collect(&fixture, req, Duration::from_millis(40)).await;
    assert!(started.elapsed() > Duration::from_secs(1));
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))));
    assert_eq!(fixture.rows(), [("succeeded".into(), Some(200))]);
    assert_eq!(mock.requests().len(), 1);
    assert!(termination.is_complete());
    termination.set(GatewayError::Cancelled);
    assert_eq!(termination.error(), None, "observed natural terminal must remain final");
}

#[tokio::test]
async fn admitted_first_event_has_its_own_budget_not_account_patience() {
    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/v1/messages", Reply::chunked("text/event-stream", [anthropic_frame(anthropic_start()), anthropic_frame(json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":0}})), anthropic_frame(json!({"type":"message_stop"}))]).delay(Duration::from_millis(1100)));
    let (fixture, req) = anthropic_lifecycle_fixture(&mock);
    let chunks = collect(&fixture, req).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    assert_eq!(fixture.rows(), [("succeeded".into(), Some(200))]);
}

#[tokio::test(start_paused = true)]
async fn true_anthropic_stall_times_out_despite_noli_keepalives_without_replay() {
    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/v1/messages", Reply::chunked("text/event-stream", [anthropic_frame(anthropic_start())]).hang_after(1));
    let (fixture, req) = anthropic_lifecycle_fixture(&mock);
    let mut items = fixture.executor.run(caller(true), req, CancellationToken::new()).items;
    // Hold the clock while the one event is on the wire. After that the
    // upstream is silent, and virtual time runs on to the idle budget.
    let first = holding("the first event reached the client", items.next()).await;
    let chunks: Vec<_> = first.into_iter().chain(items.collect::<Vec<_>>().await).collect();
    assert!(chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Keepalive))));
    assert!(matches!(error(&chunks), GatewayError::Timeout { phase: noli_gateway::canonical::TimeoutPhase::StreamIdle }));
    assert_eq!(fixture.rows(), [("failed_after_delivery".into(), Some(200))]);
    assert_eq!(mock.requests().len(), 1);
    assert!(fixture.router.observed.lock().iter().all(|observation| matches!(observation.result, noli_gateway::router::AttemptResult::Cancelled)));
}

#[tokio::test(start_paused = true)]
async fn upstream_ping_grace_is_bounded_by_semantic_progress() {
    let mock = MockUpstream::start().await;
    let chunks = std::iter::once(anthropic_frame(anthropic_start())).chain((0..100).map(|_| anthropic_frame(json!({"type":"ping"})))).collect();
    let (fixture, req, paced) = paced_lifecycle_fixture(&mock, chunks);
    let started = tokio::time::Instant::now();
    let chunks = paced.collect(&fixture, req, Duration::from_millis(30)).await;
    assert!(started.elapsed() >= Duration::from_millis(400));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(matches!(error(&chunks), GatewayError::Timeout { phase: noli_gateway::canonical::TimeoutPhase::StreamIdle }));
    assert_eq!(fixture.rows(), [("failed_after_delivery".into(), Some(200))]);
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn ping_only_before_first_event_cannot_commit_or_extend_first_event_budget() {
    let mock = MockUpstream::start().await;
    mock.repeat(Method::POST, "/v1/messages", Reply::chunked("text/event-stream", (0..100).map(|_| anthropic_frame(json!({"type":"ping"})))).chunk_gap(Duration::from_millis(20)));
    let (mut fixture, req, upstream) = observed_lifecycle_fixture(&mock);
    fixture.executor.timeouts.first_event = Duration::from_millis(100);
    let mut collecting = std::pin::pin!(collect(&fixture, req));
    let chunks = tokio::select! {
        chunks = &mut collecting => chunks,
        () = async {
            // Hold the clock from each dispatch until its response starts, so
            // every attempt gets its headers. The pings after that arrive on
            // virtual time, and none of them extends the first-event budget.
            for attempt in 1.. {
                upstream.sent(attempt).await;
                hold_until(&format!("attempt {attempt}'s response started"), || upstream.received().is_some()).await;
            }
        } => unreachable!("every attempt is followed by another or by the end of the stream"),
    };
    assert_eq!(chunks.len(), 1);
    assert!(matches!(error(&chunks), GatewayError::Timeout { phase: noli_gateway::canonical::TimeoutPhase::FirstEvent }));
    assert!(fixture.rows().iter().all(|(status, http)| status == "failed_before_delivery" && *http == Some(200)));
}

#[tokio::test(start_paused = true)]
async fn fragmented_large_tool_event_gets_bounded_transport_grace_without_leaking_fragments() {
    let mock = MockUpstream::start().await;
    let args = "x".repeat(16 * 1024);
    let args_frame = anthropic_frame(json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":json!({"payload":args}).to_string()}}));
    let mut chunks = vec![anthropic_frame(anthropic_start()), anthropic_frame(json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"call","name":"inspect","input":{}}}))];
    // Seven fragments 40 ms apart span more than one 150 ms idle window and
    // stay inside the three-window semantic cap.
    chunks.extend(args_frame.chunks(args_frame.len().div_ceil(7)).map(Bytes::copy_from_slice));
    chunks.push(anthropic_frame(json!({"type":"content_block_stop","index":0})));
    chunks.push(anthropic_frame(json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}})));
    chunks.push(anthropic_frame(json!({"type":"message_stop"})));
    let (fixture, req, paced) = paced_lifecycle_fixture(&mock, chunks);
    let chunks = paced.collect(&fixture, req, Duration::from_millis(40)).await;
    assert!(chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Raw(raw) if raw == &args_frame)));
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))));
    assert_eq!(fixture.rows(), [("succeeded".into(), Some(200))]);
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn incomplete_byte_trickle_cannot_keep_generation_alive_forever() {
    let mock = MockUpstream::start().await;
    let chunks = std::iter::once(anthropic_frame(anthropic_start())).chain(std::iter::once(Bytes::from_static(b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\""))).chain((0..100).map(|_| Bytes::from_static(b"x")));
    mock.push(Method::POST, "/v1/messages", Reply::chunked("text/event-stream", chunks).chunk_gap(Duration::from_millis(30)));
    let (fixture, req) = anthropic_lifecycle_fixture(&mock);
    let started = tokio::time::Instant::now();
    let chunks = collect(&fixture, req).await;
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(matches!(error(&chunks), GatewayError::Timeout { phase: noli_gateway::canonical::TimeoutPhase::StreamIdle }));
    assert_eq!(fixture.rows(), [("failed_after_delivery".into(), Some(200))]);
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn ingress_timeout_revocation_and_client_cancellation_retain_first_cause_and_http_status() {
    for cause in [GatewayError::Timeout { phase: noli_gateway::canonical::TimeoutPhase::Delivery }, GatewayError::Unauthorized, GatewayError::Cancelled] {
        let mock = MockUpstream::start().await;
        mock.push(Method::POST, "/v1/messages", Reply::chunked("text/event-stream", [anthropic_frame(anthropic_start())]).hang_after(1));
        let (fixture, req) = anthropic_lifecycle_fixture(&mock);
        let termination = req.termination.clone();
        let cancel = CancellationToken::new();
        let mut items = fixture.executor.run(caller(true), req, cancel.clone()).items;
        assert!(matches!(items.next().await, Some(ClientChunk::Raw(_))));
        termination.set(cause.clone());
        termination.set(GatewayError::Interrupted);
        cancel.cancel();
        let chunks: Vec<_> = items.collect().await;
        assert_eq!(error(&chunks), &cause);
        let status = if cause == GatewayError::Cancelled { "cancelled" } else { "failed_after_delivery" };
        assert_eq!(fixture.rows(), [(status.into(), Some(200))]);
        assert_eq!(mock.requests().len(), 1);
        assert_eq!(termination.error(), Some(cause));
        assert!(!termination.complete());
    }
}

#[tokio::test(start_paused = true)]
async fn nonstream_retains_total_bound_and_slow_delivery_has_its_own_phase() {
    let mock = MockUpstream::start().await;
    mock.repeat(Method::POST, "/responses", success().delay(Duration::from_millis(100)));
    let mut fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
    fixture.executor.timeouts.total = Duration::from_millis(30);
    let mut collecting = std::pin::pin!(collect(&fixture, request(false)));
    // Hold the clock until the request reaches the mock. The mock withholds
    // its response for 100 ms of virtual time, so the 30 ms total runs out.
    let chunks = tokio::select! {
        chunks = &mut collecting => chunks,
        () = hold_until("the request reached the withheld reply", || mock.requests().len() == 1) => collecting.await,
    };
    assert!(matches!(error(&chunks), GatewayError::Timeout { phase: noli_gateway::canonical::TimeoutPhase::Total }));

    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/v1/messages", Reply::chunked("text/event-stream", [anthropic_frame(anthropic_start()), anthropic_frame(json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"queued"}}))]).hang_after(2));
    let (mut fixture, req) = anthropic_lifecycle_fixture(&mock);
    fixture.executor.timeouts.delivery = Duration::from_millis(30);
    let mut items = fixture.executor.run(caller(true), req, CancellationToken::new()).items;
    // Hold the clock while the first event is on the wire, then withhold the
    // client's credit: nothing reads while 100 ms of virtual time pass.
    let first = holding("the first event reached the client", items.next()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let chunks: Vec<_> = first.into_iter().chain(items.collect::<Vec<_>>().await).collect();
    assert!(matches!(error(&chunks), GatewayError::Timeout { phase: noli_gateway::canonical::TimeoutPhase::Delivery }));
    assert_eq!(fixture.rows(), [("failed_after_delivery".into(), Some(200))]);
}

#[tokio::test(start_paused = true)]
async fn first_event_timeout_can_replay_only_before_any_client_delivery() {
    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/v1/messages", Reply::hang());
    mock.push(Method::POST, "/v1/messages", Reply::chunked("text/event-stream", [anthropic_frame(anthropic_start()), anthropic_frame(json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":0}})), anthropic_frame(json!({"type":"message_stop"}))]));
    let (mut fixture, req, upstream) = observed_lifecycle_fixture(&mock);
    fixture.executor.timeouts.first_event = Duration::from_millis(100);
    let termination = req.termination.clone();
    let mut collecting = std::pin::pin!(collect(&fixture, req));
    let chunks = tokio::select! {
        chunks = &mut collecting => chunks,
        () = async {
            // The first attempt's budget may run out only once its request
            // has reached the hanging reply.
            hold_until("the first attempt reached the hanging reply", || mock.requests().len() == 1).await;
            // Virtual time runs on through that timeout and the retry wait,
            // until the retry starts its dispatch.
            upstream.sent(2).await;
        } => holding("the retry finished", collecting).await,
    };
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))));
    assert_eq!(fixture.rows(), [("failed_before_delivery".into(), None), ("succeeded".into(), Some(200))]);
    assert_eq!(mock.requests().len(), 2);
    assert!(termination.is_complete());
    assert_eq!(termination.error(), None, "a replayable attempt must not terminate the request");
}

#[tokio::test]
async fn coalesced_terminal_cannot_hide_undelivered_output_as_success() {
    let mock = MockUpstream::start().await;
    let frames = [start(), delta(), delta(), json!({"type":"response.completed","response":{"id":"response-one","model":"gpt-5.4","status":"completed","output":[],"usage":{"input_tokens":4,"output_tokens":2}}})];
    let body = frames.iter().map(|frame| format!("data: {frame}\n\n")).collect::<String>();
    mock.push(Method::POST, "/responses", Reply::bytes(StatusCode::OK, "text/event-stream", body));
    let mut fixture = Fixture::new(&mock, RoutingPolicy::default(), 3);
    fixture.executor.timeouts.delivery = Duration::from_millis(50);
    let req = request(true);
    let termination = req.termination.clone();
    let stream = fixture.executor.run(caller(true), req, CancellationToken::new());
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if fixture.rows().first().is_some_and(|row| row.0 == "failed_after_delivery") { break; }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    let chunks: Vec<_> = stream.items.collect().await;
    assert!(matches!(error(&chunks), GatewayError::Timeout { phase: noli_gateway::canonical::TimeoutPhase::Delivery }));
    assert!(!termination.is_complete());
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Raw(raw) if String::from_utf8_lossy(raw).contains("response.completed"))));
    assert_eq!(fixture.rows(), [("failed_after_delivery".into(), Some(200))]);
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn in_band_error_evidence_survives_without_fabricated_http_status_or_replay() {
    for reported_status in [None, Some(503)] {
        let mock = MockUpstream::start().await;
        let mut failure = json!({"type":"response.failed","response":{"id":"response-one","status":"failed","error":{"code":"invalid_value","type":"PRIVATE_DIAGNOSTIC_CANARY","message":"PRIVATE_DIAGNOSTIC_CANARY","request":{"authorization":"PRIVATE_DIAGNOSTIC_CANARY"}}}});
        if let Some(status) = reported_status { failure["response"]["status_code"] = json!(status); }
        mock.push(Method::POST,"/responses",Reply::sse([
            SseEvent::data(start().to_string()), SseEvent::data(delta().to_string()), SseEvent::data(failure.to_string()),
        ]));
        let fixture = Fixture::new(&mock,RoutingPolicy::default(),3);
        let chunks = collect(&fixture,request(true)).await;
        let terminal = error(&chunks);
        let GatewayError::Upstream { diagnostic: Some(diagnostic), status, .. } = terminal else { panic!("missing diagnostic: {terminal:?}"); };
        assert_eq!(*status,reported_status.unwrap_or(502));
        assert_eq!(diagnostic.phase,noli_gateway::canonical::UpstreamPhase::SseStream);
        assert_eq!(diagnostic.code,Some(noli_gateway::canonical::UpstreamErrorCode::InvalidValue));
        assert_eq!(diagnostic.error_type,Some(noli_gateway::canonical::UpstreamErrorCode::Unrecognized));
        assert_eq!(diagnostic.reported_status,reported_status);
        assert_eq!(diagnostic.status_source,if reported_status.is_some() { noli_gateway::canonical::UpstreamStatusSource::InBand } else { noli_gateway::canonical::UpstreamStatusSource::Inferred });
        assert_eq!(fixture.rows(),[("failed_after_delivery".into(),Some(200))]);
        assert_eq!(mock.requests().len(),1);
        let conn = rusqlite::Connection::open(fixture.store.path()).unwrap();
        let stored:String = conn.query_row("SELECT failure_json FROM attempts",[],|row|row.get(0)).unwrap();
        assert!(!stored.contains("PRIVATE_DIAGNOSTIC_CANARY"));
        let stored:Value = serde_json::from_str(&stored).unwrap();
        assert_eq!(stored["cause"],"upstream");
        assert_eq!(stored["diagnostic"],serde_json::to_value(diagnostic).unwrap());
        let (_,native) = noli_gateway::protocol::encode_error(WireProtocol::CodexResponses,terminal);
        let text = String::from_utf8_lossy(&native);
        assert!(text.contains("invalid_value"));
        assert!(text.contains("response.failed"));
        assert!(!text.contains("PRIVATE_DIAGNOSTIC_CANARY"));
        for chunk in &chunks { if let ClientChunk::Raw(raw) = chunk { assert!(!String::from_utf8_lossy(raw).contains("PRIVATE_DIAGNOSTIC_CANARY")); } }
    }
}

#[tokio::test]
async fn metered_billing_diagnostics_never_claim_subscription_paid_credit_funding() {
    use noli_gateway::router::AttemptResult;
    for error in [
        json!({"code":"billing_hard_limit_reached"}),
        json!({"code":"usage_limit_reached"}),
        json!({"type":"billing_hard_limit_reached"}),
    ] {
        let mock = MockUpstream::start().await;
        mock.push(Method::POST, "/responses", Reply::json(StatusCode::TOO_MANY_REQUESTS, &json!({"error":error})));
        let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
        let adapter: Arc<dyn ProviderAdapter> = Arc::new(OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: url.clone() }).unwrap());
        let fixture = Fixture::with_accounts(&[(adapter, Channel::ApiKey { workspace_id: None }, &["gpt-5.4"])], RoutingPolicy::default(), 1);
        let chunks = collect(&fixture, request(true)).await;
        assert_eq!(mock.requests().len(), 1, "{chunks:?}");
        let observed = fixture.router.observed.lock();
        assert_eq!(observed.len(), 1);
        assert!(matches!(observed[0].result, AttemptResult::Failed { class: ErrorClass::QuotaExhausted { .. }, .. }));
    }
}

/// #366: one account out of usage and the other turned off in routing
/// settings produced "All accounts … reached their usage limit", hiding the
/// turned-off account. The exhausted pool now names each account's cause.
#[tokio::test]
async fn exhausted_pool_names_each_accounts_cause() {
    use noli_gateway::canonical::{AccountBlock, AccountBlockCause};
    use noli_gateway::policy::project_router::RouterConfig;
    use noli_gateway::router::{PolicyRouter, SystemClock, cooldown::SqliteRoutingState};
    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/responses", Reply::json(StatusCode::TOO_MANY_REQUESTS, &json!({"error":{"code":"usage_limit_reached"}})));
    let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: url.clone() }).unwrap());
    let mut policy = RoutingPolicy::default();
    policy.accounts.insert(AccountId::new("account-1"), noli_gateway::policy::AccountRule { enabled: false, ..Default::default() });
    let mut fixture = Fixture::with_accounts(&[(adapter.clone(), Channel::ApiKey { workspace_id: None }, &["gpt-5.4"]), (adapter, Channel::ApiKey { workspace_id: None }, &["gpt-5.4"])], policy, 1);
    let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
    snapshot.router = Arc::new(PolicyRouter::new(
        RouterConfig::from_catalog((*snapshot.policy).clone(), (*snapshot.catalog).clone(), noli_gateway::auth::lifecycle::now_ms()),
        Arc::new(noli_gateway::quota::QuotaReader::new(fixture.store.clone())),
        Arc::new(noli_gateway::pricing::Pricing::new(fixture.store.clone())), Arc::new(SqliteRoutingState(fixture.store.clone())), Arc::new(SystemClock), 0,
    ).unwrap());
    fixture.executor.source = Arc::new(Source(snapshot));
    let chunks = collect(&fixture, request(true)).await;
    assert_eq!(mock.requests().len(), 1, "the turned-off account is never sent a request");
    let GatewayError::PoolExhausted { reason, accounts, .. } = error(&chunks) else { panic!("{chunks:?}") };
    assert_eq!(*reason, noli_gateway::PoolExhaustionReason::QuotaExhausted);
    assert!(matches!(accounts.as_slice(), [
        AccountBlock { account: spent, cause: AccountBlockCause::UsageLimit { resets_ms: Some(_) } },
        AccountBlock { account: off, cause: AccountBlockCause::TurnedOff },
    ] if spent == "account-0" && off == "account-1"), "{accounts:?}");
}

#[derive(Default)]
struct ReplayExpirySignals(Mutex<BTreeMap<AccountId, i64>>);
impl noli_gateway::router::signals::QuotaSource for ReplayExpirySignals {
    fn windows(&self, account: &AccountId, now: i64) -> Result<Vec<noli_gateway::router::signals::QuotaSignal>, noli_gateway::store::StoreError> {
        Ok(self.0.lock().get(account).map(|reset| vec![noli_gateway::router::signals::QuotaSignal {
            window: "five_hour".into(), remaining: Some(0.9), resets_ms: Some(*reset), observed_ms: now, stale: false,
        }]).unwrap_or_default())
    }
    fn observe(&self, _: &AccountId, _: noli_gateway::QuotaObservation) -> Result<(), noli_gateway::store::StoreError> { Ok(()) }
}

fn replay_response(id: &str, item: &str, cipher: &str) -> Reply {
    Reply::sse([
        SseEvent::data(json!({"type":"response.created","response":{"id":id,"model":"gpt-5.4","status":"in_progress","output":[]}}).to_string()),
        SseEvent::data(json!({"type":"response.completed","response":{"id":id,"model":"gpt-5.4","status":"completed","output":[{"type":"reasoning","id":item,"encrypted_content":cipher,"summary":[]},{"type":"message","id":format!("{id}-visible"),"role":"assistant","status":"completed","content":[{"type":"output_text","text":"provider visible message","annotations":[]}]}],"usage":{"input_tokens":10,"output_tokens":2}}}).to_string()),
    ])
}

fn replay_request(input: Value) -> ClientRequest {
    let mut req = request(true);
    req.body = Bytes::from(json!({"model":"gpt-5.4","stream":true,"input":input}).to_string());
    req.operation = ClientOperation::Generate(noli_gateway::protocol::parse_request(req.protocol, &req.body, None).unwrap());
    req.native = Some(noli_gateway::provider::native_cli::RequestContext { omit_omp_session_metadata: false, session: "executor-replay-fixture".into(), purpose: noli_gateway::provider::native_cli::RequestPurpose::Main, omit_omp_cache_key: false });
    req
}

#[cfg(unix)]
#[tokio::test]
async fn expiring_policy_projects_authenticated_account_history_and_accepts_mixed_origins() {
    use noli_gateway::policy::project_router::RouterConfig;
    use noli_gateway::router::{PolicyRouter, SystemClock, cooldown::SqliteRoutingState};
    let mock = MockUpstream::start().await;
    let policy = RoutingPolicy { schedule: ScheduleMode::ExpiringSoonest, keep_conversations_together: false, ..Default::default() };
    let (mut fixture, adapter) = native_fixture::create(&mock, policy).await;
    let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
    let signals = Arc::new(ReplayExpirySignals::default());
    let now = noli_gateway::auth::lifecycle::now_ms();
    signals.0.lock().extend([(AccountId::new("account-0"), now + 60_000), (AccountId::new("account-1"), now + 600_000)]);
    snapshot.router = Arc::new(PolicyRouter::new(
        RouterConfig::from_catalog((*snapshot.policy).clone(), (*snapshot.catalog).clone(), now), signals.clone(),
        Arc::new(noli_gateway::pricing::Pricing::new(fixture.store.clone())), Arc::new(SqliteRoutingState(fixture.store.clone())), Arc::new(SystemClock), 0,
    ).unwrap());
    fixture.executor.source = Arc::new(Source(snapshot));
    mock.push(Method::POST, "/responses", replay_response("response-a", "reason-a", "cipher-a"));
    let seed = collect(&fixture, replay_request(json!([{"role":"user","content":"first message"}]))).await;
    assert!(!seed.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{seed:?}");
    let history = json!([
        {"role":"user","content":"first message"},
        {"type":"reasoning","id":"reason-a","encrypted_content":"cipher-a","summary":[]},
        {"type":"function_call","id":"foreign-item","call_id":"completed-call","name":"write_file","arguments":"{\"path\":\"done\"}"},
        {"type":"function_call_output","call_id":"completed-call","output":"completed exactly once"},
        {"role":"user","content":"continue without rerunning the action"}
    ]);
    mock.push(Method::POST, "/responses", replay_response("same-origin", "reason-a-next", "cipher-a-next"));
    let same = replay_request(history.clone());
    let canonical = same.operation.canonical().unwrap();
    let origin = noli_gateway::canonical::ReasoningOrigin { family: noli_gateway::ProviderFamily::OpenAi, account: AccountId::new("account-0"), upstream_model: "gpt-5.4".into() };
    assert_eq!(adapter.project_history(canonical, &caller(true), Some(&origin), same.protocol, same.body.clone()).await.unwrap(), same.body, "same-origin source bytes must remain untouched");
    let chunks = collect(&fixture, same.clone()).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let source_fields: BTreeMap<String, noli_gateway::canonical::RawJson> = serde_json::from_slice(&same.body).unwrap();
    let sent_fields: BTreeMap<String, noli_gateway::canonical::RawJson> = serde_json::from_slice(&mock.requests()[1].body).unwrap();
    assert_eq!(source_fields["input"].get(), sent_fields["input"].get(), "same-origin native history prefix stays byte stable");
    signals.0.lock().extend([(AccountId::new("account-0"), now + 600_000), (AccountId::new("account-1"), now + 30_000)]);
    mock.push(Method::POST, "/responses", replay_response("response-b", "reason-b", "cipher-b"));
    let chunks = collect(&fixture, replay_request(history.clone())).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let sent = mock.requests();
    assert_eq!(sent[2].headers["authorization"], "Bearer synthetic-b", "credential admissions: {:?}", fixture.access.calls.lock());
    let projected: Value = serde_json::from_slice(&sent[2].body).unwrap();
    assert!(!sent[2].body.windows(b"cipher-a".len()).any(|window| window == b"cipher-a"));
    assert_eq!(projected["input"][1]["call_id"], "completed-call");
    assert!(projected["input"][1].get("id").is_none());
    assert_eq!(projected["input"][2]["output"], "completed exactly once");
    assert_eq!(projected["input"][0]["content"], "first message");
    let mut mixed = history.clone();
    mixed.as_array_mut().unwrap().push(json!({"type":"reasoning","id":"reason-b","encrypted_content":"cipher-b","summary":[]}));
    mixed.as_array_mut().unwrap().push(json!({"role":"user","content":"both authenticated origins"}));
    mock.push(Method::POST, "/responses", replay_response("mixed", "reason-b-next", "cipher-b-next"));
    let chunks = collect(&fixture, replay_request(mixed.clone())).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let sent = mock.requests();
    assert_eq!(sent[3].headers["authorization"], "Bearer synthetic-b");
    let body = String::from_utf8(sent[3].body.to_vec()).unwrap();
    assert!(!body.contains("cipher-a")); assert!(body.contains("cipher-b"));
    signals.0.lock().extend([(AccountId::new("account-0"), now + 20_000), (AccountId::new("account-1"), now + 600_000)]);
    mock.push(Method::POST, "/responses", replay_response("returned-a", "reason-a-return", "cipher-a-return"));
    let chunks = collect(&fixture, replay_request(mixed.clone())).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let sent = mock.requests();
    assert_eq!(sent[4].headers["authorization"], "Bearer synthetic-a");
    let body = String::from_utf8(sent[4].body.to_vec()).unwrap();
    assert!(body.contains("cipher-a")); assert!(!body.contains("cipher-b"));
    let visible = replay_request(json!([
        {"type":"message","id":"response-a-visible","role":"assistant","status":"completed","content":[{"type":"output_text","text":"provider visible message","annotations":[]}]},
        {"type":"message","id":"pre-upgrade-visible-id","role":"assistant","status":"completed","content":[{"type":"output_text","text":"old visible context","annotations":[]}]},
        {"role":"user","content":"continue visible-only history"}
    ]));
    signals.0.lock().extend([(AccountId::new("account-0"), now + 600_000), (AccountId::new("account-1"), now + 10_000)]);
    mock.push(Method::POST, "/responses", replay_response("visible-only", "visible-next-reason", "visible-next-cipher"));
    let chunks = collect(&fixture, visible).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let sent = mock.requests();
    assert_eq!(sent[5].headers["authorization"], "Bearer synthetic-b");
    let body = String::from_utf8(sent[5].body.to_vec()).unwrap();
    assert!(body.contains("provider visible message")); assert!(body.contains("old visible context"));
    assert!(!body.contains("response-a-visible")); assert!(!body.contains("pre-upgrade-visible-id"));
    let mut forged = mixed.clone(); forged[1]["encrypted_content"] = json!("unobserved-cipher");
    let chunks = collect(&fixture, replay_request(forged)).await;
    assert!(matches!(error(&chunks), GatewayError::Capability { .. }));
    let mut other = (*caller(true)).clone();
    other.kind = CallerKind::ManagedSession { thread_id: "foreign".into(), binding_id: "foreign".into(), native_session_id: "foreign".into() };
    let chunks: Vec<_> = fixture.executor.run(Arc::new(other), replay_request(mixed), CancellationToken::new()).items.collect().await;
    assert!(matches!(error(&chunks), GatewayError::Capability { .. }));
    assert_eq!(mock.requests().len(), 6, "invalid provenance must reject before any destination dispatch");
}

#[tokio::test]
async fn managed_role_fallback_projects_openai_history_before_real_anthropic_dispatch() {
    let mock = MockUpstream::start().await;
    let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
    let openai = Arc::new(OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: url.clone() }).unwrap());
    let mut policy = RoutingPolicy::default();
    policy.roles.insert(RoleName::new("default"), RoleRoute { primary: ModelRef::new("gpt-5.4"), effort: None, fallbacks: vec![ModelRef::new("claude-haiku-4-5")] });
    let mut fixture = Fixture::with_accounts(&[(openai, Channel::ApiKey { workspace_id: None }, &["gpt-5.4"]), (anthropic_adapter(&mock), Channel::ApiKey { workspace_id: None }, &["claude-haiku-4-5"])], policy, 1);
    let access = Arc::new(Access { calls: Mutex::default(), awaiting_refresh: Mutex::default(), headers: [
        (AccountId::new("account-0"), AuthHeader::Bearer("synthetic-openai".to_owned().into())),
        (AccountId::new("account-1"), AuthHeader::Header { name: http::HeaderName::from_static("x-api-key"), value: "synthetic-claude".to_owned().into() }),
    ].into() });
    fixture.executor.access = access.clone(); fixture.access = access;
    mock.push(Method::POST, "/responses", replay_response("source", "source-item", "source-opaque"));
    let seed = collect(&fixture, replay_request(json!([{"role":"user","content":"original request"}]))).await;
    assert!(!seed.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{seed:?}");
    mock.push(Method::POST, "/responses", Reply::json(StatusCode::TOO_MANY_REQUESTS, &json!({"error":{"code":"insufficient_quota"}})));
    mock.push(Method::POST, "/v1/messages", Reply::chunked("text/event-stream", [
        anthropic_frame(json!({"type":"message_start","message":{"id":"destination","model":"claude-haiku-4-5","type":"message","role":"assistant","content":[],"usage":{"input_tokens":10,"output_tokens":0}}})),
        anthropic_frame(json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}})),
        anthropic_frame(json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"destination reasoning stays visible"}})),
        anthropic_frame(json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"authenticated-claude-signature"}})),
        anthropic_frame(json!({"type":"content_block_stop","index":0})),
        anthropic_frame(json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":"continued"}})),
        anthropic_frame(json!({"type":"content_block_stop","index":1})),
        anthropic_frame(json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}})),
        anthropic_frame(json!({"type":"message_stop"})),
    ]));
    let mut req = replay_request(json!([
        {"role":"user","content":"original request"},
        {"type":"reasoning","id":"source-item","encrypted_content":"source-opaque","summary":[{"type":"summary_text","text":"visible summary preserved"}]},
        {"type":"function_call","id":"provider-local-id","call_id":"finished-action","name":"write_file","arguments":"{\"path\":\"done\"}"},
        {"type":"function_call_output","call_id":"finished-action","output":"action already completed"},
        {"role":"user","content":"continue from the result"}
    ]));
    req.role = Some(RoleName::new("default"));
    let mut continuation: Value = serde_json::from_slice::<Value>(&req.body).unwrap()["input"].clone();
    let chunks = collect(&fixture, req).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].path, "/v1/messages");
    assert_eq!(requests[2].headers["x-api-key"], "synthetic-claude");
    assert!(requests[2].headers.get("authorization").is_none());
    let sent: Value = serde_json::from_slice(&requests[2].body).unwrap();
    assert_eq!(sent["model"], "claude-haiku-4-5");
    let text = String::from_utf8(requests[2].body.to_vec()).unwrap();
    for visible in ["original request", "finished-action", "write_file", "action already completed", "continue from the result"] { assert!(text.contains(visible), "missing {visible}: {sent}"); }
    for foreign in ["source-opaque", "source-item", "provider-local-id", "previous_response_id", "visible summary preserved", "\"type\":\"thinking\""] { assert!(!text.contains(foreign), "foreign {foreign}: {sent}"); }
    let tool_results: Vec<_> = sent["messages"].as_array().unwrap().iter().flat_map(|message| message["content"].as_array().into_iter().flatten()).filter(|part| part["type"] == "tool_result").collect();
    assert_eq!(tool_results.len(), 1, "completed result is context, not another action invocation");
    assert_eq!(*fixture.access.calls.lock(), vec![AccountId::new("account-0"), AccountId::new("account-0"), AccountId::new("account-1")]);
    let mut encoder = noli_gateway::protocol::StreamEncoder::new(WireProtocol::OpenAiResponses, noli_gateway::protocol::StreamTransport::Sse);
    let mut output = None;
    for chunk in &chunks {
        if let ClientChunk::Event(event) = chunk {
            assert!(!matches!(event, StreamEvent::ReasoningSignature { .. }));
            for frame in encoder.encode(event).unwrap() {
                let frame = std::str::from_utf8(&frame).unwrap();
                for line in frame.lines().filter_map(|line| line.strip_prefix("data: ")) {
                    let value: Value = serde_json::from_str(line).unwrap();
                    if value["type"] == "response.completed" { output = Some(value["response"]["output"].clone()); }
                }
            }
        }
    }
    let output = output.expect("translated response completed");
    assert!(output.to_string().contains("continued"));
    assert!(!output.to_string().contains("destination reasoning stays visible"), "another model's reasoning must not become visible text");
    assert!(!output.to_string().contains("authenticated-claude-signature"));
    assert!(output.as_array().unwrap().iter().all(|item| item["type"] != "reasoning"));
    continuation.as_array_mut().unwrap().extend(output.as_array().unwrap().iter().cloned());
    continuation.as_array_mut().unwrap().push(json!({"role":"user","content":"next turn after signed fallback"}));
    mock.push(Method::POST, "/responses", Reply::json(StatusCode::TOO_MANY_REQUESTS, &json!({"error":{"code":"insufficient_quota"}})));
    mock.push(Method::POST, "/v1/messages", Reply::chunked("text/event-stream", [
        anthropic_frame(json!({"type":"message_start","message":{"id":"next","model":"claude-haiku-4-5","type":"message","role":"assistant","content":[],"usage":{"input_tokens":20,"output_tokens":0}}})),
        anthropic_frame(json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"next continued"}})),
        anthropic_frame(json!({"type":"content_block_stop","index":0})),
        anthropic_frame(json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}})),
        anthropic_frame(json!({"type":"message_stop"})),
    ]));
    let mut req = replay_request(continuation);
    req.role = Some(RoleName::new("default"));
    let chunks = collect(&fixture, req).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let requests = mock.requests();
    let next = String::from_utf8(requests[4].body.to_vec()).unwrap();
    assert!(next.contains("continued"));
    assert!(!next.contains("destination reasoning stays visible"));
    assert!(!next.contains("visible summary preserved"));
    assert!(next.contains("action already completed"));
    assert!(next.contains("next turn after signed fallback"));
    assert!(!next.contains("source-opaque"));
    assert!(!next.contains("authenticated-claude-signature"));
}

// OMP demotes another model's reasoning to tagged assistant text after a model
// or provider change; managed requests must not carry it to the destination.
#[tokio::test]
async fn managed_requests_drop_omp_demoted_foreign_reasoning() {
    let input = json!([
        {"role":"user","content":"original request"},
        {"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"<think>\nClaude private reasoning\n</think>","annotations":[]}]},
        {"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"visible answer","annotations":[]}]},
        {"type":"function_call","call_id":"done","name":"write_file","arguments":"{}"},
        {"type":"function_call_output","call_id":"done","output":"completed once"},
        {"role":"user","content":"resume"}
    ]);
    for managed in [true, false] {
        let mock = MockUpstream::start().await;
        let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
        let adapter = Arc::new(OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: url.clone() }).unwrap());
        let fixture = Fixture::with_accounts(&[(adapter, Channel::ApiKey { workspace_id: None }, &["gpt-5.4"])], RoutingPolicy::default(), 1);
        mock.push(Method::POST, "/responses", replay_response("resumed", "resumed-reason", "resumed-cipher"));
        let chunks: Vec<_> = fixture.executor.run(caller(managed), replay_request(input.clone()), CancellationToken::new()).items.collect().await;
        assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
        let body = String::from_utf8(mock.requests()[0].body.to_vec()).unwrap();
        for visible in ["original request", "visible answer", "completed once", "resume"] { assert!(body.contains(visible), "missing {visible}: {body}"); }
        // Other callers' bytes are theirs: only OMP's demotion artifact is known.
        assert_eq!(body.contains("Claude private reasoning"), !managed, "{body}");
    }
}

#[tokio::test]
async fn role_fallback_fits_the_callers_output_cap_to_the_fallback_ceiling() {
    let mock = MockUpstream::start().await;
    let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
    let openai = Arc::new(OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: url.clone() }).unwrap());
    let mut policy = RoutingPolicy::default();
    policy.roles.insert(RoleName::new("default"), RoleRoute { primary: ModelRef::new("gpt-5.4"), effort: None, fallbacks: vec![ModelRef::new("claude-haiku-4-5")] });
    let mut fixture = Fixture::with_accounts(&[(openai, Channel::ApiKey { workspace_id: None }, &["gpt-5.4"]), (anthropic_adapter(&mock), Channel::ApiKey { workspace_id: None }, &["claude-haiku-4-5"])], policy, 1);
    let access = Arc::new(Access { calls: Mutex::default(), awaiting_refresh: Mutex::default(), headers: [
        (AccountId::new("account-0"), AuthHeader::Bearer("synthetic-openai".to_owned().into())),
        (AccountId::new("account-1"), AuthHeader::Header { name: http::HeaderName::from_static("x-api-key"), value: "synthetic-claude".to_owned().into() }),
    ].into() });
    fixture.executor.access = access.clone(); fixture.access = access;
    mock.push(Method::POST, "/responses", Reply::json(StatusCode::TOO_MANY_REQUESTS, &json!({"error":{"code":"insufficient_quota"}})));
    mock.push(Method::POST, "/v1/messages", Reply::chunked("text/event-stream", [
        anthropic_frame(json!({"type":"message_start","message":{"id":"fitted","model":"claude-haiku-4-5","type":"message","role":"assistant","content":[],"usage":{"input_tokens":10,"output_tokens":0}}})),
        anthropic_frame(json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"fitted"}})),
        anthropic_frame(json!({"type":"content_block_stop","index":0})),
        anthropic_frame(json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}})),
        anthropic_frame(json!({"type":"message_stop"})),
    ]));
    // OMP sizes the cap for the model it selected, not for a gateway fallback,
    // and sends its Responses transport hints on every request.
    let mut req = request(true);
    req.body = Bytes::from(json!({"model":"gpt-5.4","stream":true,"store":false,"include":["reasoning.encrypted_content"],"prompt_cache_key":"omp-session","reasoning":{"effort":"high","summary":"auto"},"max_output_tokens":1_000_000,
        "tools":[{"type":"function","name":"eval","strict":true,"parameters":{"type":"object","properties":{"language":{"type":"string","enum":["py","js"]}},"required":["language"],"additionalProperties":false}}],
        "input":[{"role":"user","content":"long answer"}]}).to_string());
    req.operation = ClientOperation::Generate(noli_gateway::protocol::parse_request(req.protocol, &req.body, None).unwrap());
    req.role = Some(RoleName::new("default"));
    let chunks = collect(&fixture, req).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].path, "/v1/messages");
    let sent: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let cap = sent["max_tokens"].as_u64().unwrap();
    assert!(cap > 0 && cap < 1_000_000, "fallback cap must fit its own ceiling: {sent}");
    let tool = &sent["tools"][0];
    assert_eq!(tool["name"], "eval");
    assert_eq!(tool["input_schema"]["properties"]["language"]["enum"], json!(["py","js"]), "the schema itself is never repaired");
    assert_ne!(tool.get("strict"), Some(&json!(true)), "managed OMP validates arguments; the fallback must not demand strict generation it cannot enforce");
    for hint in ["prompt_cache_key", "store", "include", "encrypted_content"] { assert!(!requests[1].body.windows(hint.len()).any(|window| window == hint.as_bytes()), "{hint} reached the fallback: {sent}"); }
}

/// A managed session's role projection named `claude-haiku-4-5` when it was
/// built; the role's primary is now a Responses model that takes no output cap
/// (a Codex subscription re-enabled). The Claude body cannot go there, so the
/// primary is skipped as a fallback would be, and the role's Claude fallback
/// serves it instead of the request failing with a capability 400.
#[tokio::test]
async fn header_role_primary_that_cannot_take_the_session_body_is_skipped() {
    use noli_gateway::provider::openai_compat::{CompatibleModel, OpenAiCompatibleAdapter};
    let mock = MockUpstream::start().await;
    let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
    let codex = || {
        let mut codex = OpenAiCompatibleAdapter::new().unwrap();
        codex.set_models(url.clone(), vec![CompatibleModel {
            id: "gpt-codex".into(),
            protocol: WireProtocol::OpenAiResponses,
            capabilities: noli_gateway::provider::ModelCapabilities {
                controls: Some(noli_gateway::provider::ModelControls { max_tokens: false, ..controls(true) }),
                ..noli_gateway::provider::openai_compat::default_capabilities()
            },
        }]).unwrap();
        Arc::new(codex)
    };
    // The role's fallback serves whether or not `unavailable` switches models:
    // a skipped primary produced no outcome for that trigger to judge.
    for (fallbacks, unavailable) in [(true, true), (true, false), (false, true)] {
        let mut policy = RoutingPolicy::default();
        policy.switch_models_when.unavailable = unavailable;
        policy.roles.insert(RoleName::new("review"), RoleRoute {
            primary: ModelRef::new("gpt-codex"),
            effort: None,
            fallbacks: if fallbacks { vec![ModelRef::new("claude-haiku-4-5")] } else { vec![] },
        });
        let mut fixture = Fixture::with_accounts(&[
            (codex(), Channel::Custom { base_url: url.clone() }, &["gpt-codex"]),
            (anthropic_adapter(&mock), Channel::ApiKey { workspace_id: None }, &["claude-haiku-4-5"]),
        ], policy, 1);
        let access = Arc::new(Access { calls: Mutex::default(), awaiting_refresh: Mutex::default(), headers: [
            (AccountId::new("account-0"), AuthHeader::Bearer("synthetic-endpoint".to_owned().into())),
            (AccountId::new("account-1"), AuthHeader::Header { name: http::HeaderName::from_static("x-api-key"), value: "synthetic-claude".to_owned().into() }),
        ].into() });
        fixture.executor.access = access.clone(); fixture.access = access;
        let sent = mock.requests().len();
        if fallbacks { mock.push(Method::POST, "/v1/messages", anthropic_text_reply("reviewed")); }
        let mut req = anthropic_request(json!([{"role":"user","content":"review this"}]));
        req.role = Some(RoleName::new("review"));
        let chunks = collect(&fixture, req).await;
        let requests = mock.requests().split_off(sent);
        if !fallbacks {
            // Nothing serves: the caller learns why the primary could not.
            assert!(matches!(error(&chunks), GatewayError::Capability { model, .. } if model == "gpt-codex"), "{chunks:?}");
            assert!(requests.is_empty());
            continue;
        }
        assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{unavailable}: {chunks:?}");
        assert_eq!(requests.iter().map(|request| request.path.as_str()).collect::<Vec<_>>(), ["/v1/messages"]);
        assert_eq!(serde_json::from_slice::<Value>(&requests[0].body).unwrap()["model"], "claude-haiku-4-5");
    }
}

#[tokio::test]
async fn shared_responses_provenance_uses_one_projector_across_provider_families() {
    use noli_gateway::provider::openai_compat::{CompatibleModel, OpenAiCompatibleAdapter};
    use noli_gateway::policy::project_router::RouterConfig;
    use noli_gateway::router::{PolicyRouter, SystemClock, cooldown::SqliteRoutingState};
    let mock = MockUpstream::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
    let mut compatible = OpenAiCompatibleAdapter::new().unwrap().with_replay_store(store.clone());
    compatible.set_models(url.clone(), vec![CompatibleModel { id: "gpt-5.4".into(), protocol: WireProtocol::OpenAiResponses, capabilities: noli_gateway::provider::openai_compat::default_capabilities() }]).unwrap();
    let source = Observed::new(Arc::new(compatible));
    let target = Observed::new(Arc::new(OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: url.clone() }).unwrap().with_replay_store(store)));
    let mut fixture = Fixture::with_accounts(&[(source.clone(), Channel::Custom { base_url: url }, &["gpt-5.4"]), (target.clone(), Channel::ApiKey { workspace_id: None }, &["gpt-5.4"])], RoutingPolicy::default(), 1);
    let access = Arc::new(Access { calls: Mutex::default(), awaiting_refresh: Mutex::default(), headers: [
        (AccountId::new("account-0"), AuthHeader::Bearer("synthetic-compatible".to_owned().into())),
        (AccountId::new("account-1"), AuthHeader::Bearer("synthetic-openai".to_owned().into())),
    ].into() });
    fixture.executor.access = access.clone(); fixture.access = access;
    mock.push(Method::POST, "/responses", replay_response("compatible-source", "compatible-reason", "compatible-cipher"));
    let chunks = collect(&fixture, replay_request(json!([{"role":"user","content":"original visible request"}]))).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
    let mut policy = (*snapshot.policy).clone();
    policy.accounts.insert(AccountId::new("account-0"), noli_gateway::policy::AccountRule { enabled: false, ..Default::default() });
    snapshot.policy = Arc::new(policy);
    snapshot.router = Arc::new(PolicyRouter::new(
        RouterConfig::from_catalog((*snapshot.policy).clone(), (*snapshot.catalog).clone(), noli_gateway::auth::lifecycle::now_ms()),
        Arc::new(noli_gateway::quota::QuotaReader::new(fixture.store.clone())), Arc::new(noli_gateway::pricing::Pricing::new(fixture.store.clone())),
        Arc::new(SqliteRoutingState(fixture.store.clone())), Arc::new(SystemClock), 0,
    ).unwrap());
    fixture.executor.source = Arc::new(Source(snapshot));
    mock.push(Method::POST, "/responses", replay_response("openai-target", "target-reason", "target-cipher"));
    let chunks = collect(&fixture, replay_request(json!([
        {"role":"user","content":"original visible request"},
        {"type":"reasoning","id":"compatible-reason","encrypted_content":"compatible-cipher","summary":[]},
        {"type":"function_call","call_id":"finished","name":"write_file","arguments":"{}"},
        {"type":"function_call_output","call_id":"finished","output":"completed once"},
        {"role":"user","content":"continue on the policy destination"}
    ]))).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].headers["authorization"], "Bearer synthetic-compatible");
    assert_eq!(requests[1].headers["authorization"], "Bearer synthetic-openai");
    let body = String::from_utf8(requests[1].body.to_vec()).unwrap();
    assert!(!body.contains("compatible-cipher"));
    assert!(body.contains("original visible request")); assert!(body.contains("completed once"));
    let counts = [source.projections.load(std::sync::atomic::Ordering::Relaxed), target.projections.load(std::sync::atomic::Ordering::Relaxed)];
    assert_eq!(counts.iter().sum::<usize>(), 4, "exactly one authentication and one candidate projection per request");
    assert!(counts.contains(&0), "one source-format projector is selected, not every registered same-wire family: {counts:?}");
}

#[tokio::test]
async fn protected_history_without_source_authenticator_rejects_before_routing() {
    let mock = MockUpstream::start().await;
    let mut fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
    let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
    snapshot.providers = ProviderRegistry::new();
    fixture.executor.source = Arc::new(Source(snapshot));
    let chunks = collect(&fixture, replay_request(json!([
        {"type":"reasoning","id":"untrusted-id","encrypted_content":"untrusted-cipher","summary":[]},
        {"role":"user","content":"visible message"}
    ]))).await;
    assert!(matches!(error(&chunks), GatewayError::Capability { feature, .. } if feature == "authenticated source history adapter unavailable"));
    assert!(fixture.router.rounds.lock().is_empty());
    assert!(fixture.access.calls.lock().is_empty());
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn wholly_unrecorded_opaque_history_rejects_before_routing() {
    let mock = MockUpstream::start().await;
    let fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
    let chunks = collect(&fixture, replay_request(json!([
        {"role":"user","content":"visible message"},
        {"type":"reasoning","id":"never-observed-id","encrypted_content":"never-observed-cipher","summary":[]},
        {"role":"user","content":"continue"}
    ]))).await;
    assert!(matches!(error(&chunks), GatewayError::Capability { .. }), "{chunks:?}");
    assert!(fixture.router.rounds.lock().is_empty());
    assert!(fixture.access.calls.lock().is_empty());
    assert!(mock.requests().is_empty());
}

// Reproduces the Panoptes recovery thread: an earlier Codex model's reasoning,
// a visible-only Claude turn, then `resume` on another Codex model failed with
// "does not support reasoning replay origin" and the prompt was never sent.
#[tokio::test]
async fn returning_to_responses_after_another_model_sends_the_prompt_without_its_reasoning() {
    let mock = MockUpstream::start().await;
    let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
    let adapter = Arc::new(OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: url.clone() }).unwrap());
    let fixture = Fixture::with_accounts(&[(adapter, Channel::ApiKey { workspace_id: None }, &["gpt-5.3-codex", "gpt-5.4"])], RoutingPolicy::default(), 1);
    mock.push(Method::POST, "/responses", replay_response("earlier", "earlier-reason", "earlier-model-cipher"));
    let mut seed = replay_request(json!([{"role":"user","content":"review the queue"}]));
    seed.body = Bytes::from(json!({"model":"gpt-5.3-codex","stream":true,"input":[{"role":"user","content":"review the queue"}]}).to_string());
    seed.operation = ClientOperation::Generate(noli_gateway::protocol::parse_request(seed.protocol, &seed.body, None).unwrap());
    let chunks = collect(&fixture, seed).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    mock.push(Method::POST, "/responses", replay_response("resumed", "resumed-reason", "resumed-cipher"));
    let chunks = collect(&fixture, replay_request(json!([
        {"role":"user","content":"review the queue"},
        {"type":"reasoning","id":"earlier-reason","encrypted_content":"earlier-model-cipher","summary":[{"type":"summary_text","text":"earlier model private summary"}]},
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":"queue reviewed"}]},
        {"role":"user","content":"status"},
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":"answer from the Claude turn"}]},
        {"role":"user","content":"resume"}
    ]))).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let requests = mock.requests();
    assert_eq!(requests.len(), 2, "the resumed prompt reaches the destination exactly once");
    let sent: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(sent["model"], "gpt-5.4");
    let body = sent.to_string();
    for visible in ["review the queue", "queue reviewed", "answer from the Claude turn", "resume"] { assert!(body.contains(visible), "missing {visible}: {body}"); }
    for foreign in ["earlier-model-cipher", "earlier-reason", "earlier model private summary"] { assert!(!body.contains(foreign), "foreign {foreign}: {body}"); }
}

// Same thread, router path: the reasoning's account is no longer eligible
// when the user resumes on Codex after a Claude turn.
#[tokio::test]
async fn responses_api_account_change_after_claude_turn_sends_the_prompt() {
    use noli_gateway::policy::project_router::RouterConfig;
    use noli_gateway::router::{PolicyRouter, SystemClock, cooldown::SqliteRoutingState};
    let mock = MockUpstream::start().await;
    let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
    let adapter = Arc::new(OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: url.clone() }).unwrap());
    let mut fixture = Fixture::with_accounts(&[(adapter.clone(), Channel::ApiKey { workspace_id: None }, &["gpt-5.4"]), (adapter, Channel::ApiKey { workspace_id: None }, &["gpt-5.4"])], RoutingPolicy::default(), 1);
    let access = Arc::new(Access { calls: Mutex::default(), awaiting_refresh: Mutex::default(), headers: [(AccountId::new("account-0"), AuthHeader::Bearer("synthetic-a".to_owned().into())), (AccountId::new("account-1"), AuthHeader::Bearer("synthetic-b".to_owned().into()))].into() });
    fixture.executor.access = access.clone(); fixture.access = access;
    mock.push(Method::POST, "/responses", replay_response("earlier", "earlier-reason", "account-a-cipher"));
    let chunks = collect(&fixture, replay_request(json!([{"role":"user","content":"review the queue"}]))).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    assert_eq!(mock.requests()[0].headers["authorization"], "Bearer synthetic-a");
    let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
    let mut policy = (*snapshot.policy).clone();
    policy.accounts.insert(AccountId::new("account-0"), noli_gateway::policy::AccountRule { enabled: false, ..Default::default() });
    snapshot.policy = Arc::new(policy);
    snapshot.router = Arc::new(PolicyRouter::new(
        RouterConfig::from_catalog((*snapshot.policy).clone(), (*snapshot.catalog).clone(), noli_gateway::auth::lifecycle::now_ms()),
        Arc::new(noli_gateway::quota::QuotaReader::new(fixture.store.clone())), Arc::new(noli_gateway::pricing::Pricing::new(fixture.store.clone())),
        Arc::new(SqliteRoutingState(fixture.store.clone())), Arc::new(SystemClock), 0,
    ).unwrap());
    fixture.executor.source = Arc::new(Source(snapshot));
    mock.push(Method::POST, "/responses", replay_response("resumed", "resumed-reason", "account-b-cipher"));
    let chunks = collect(&fixture, replay_request(json!([
        {"role":"user","content":"review the queue"},
        {"type":"reasoning","id":"earlier-reason","encrypted_content":"account-a-cipher","summary":[{"type":"summary_text","text":"account A private summary"}]},
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":"queue reviewed"}]},
        {"role":"user","content":"status"},
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":"answer from the Claude turn"}]},
        {"role":"user","content":"resume"}
    ]))).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let requests = mock.requests();
    assert_eq!(requests.len(), 2, "the resumed prompt reaches the destination exactly once");
    assert_eq!(requests[1].headers["authorization"], "Bearer synthetic-b");
    let body = String::from_utf8(requests[1].body.to_vec()).unwrap();
    for visible in ["review the queue", "queue reviewed", "answer from the Claude turn", "resume"] { assert!(body.contains(visible), "missing {visible}: {body}"); }
    for foreign in ["account-a-cipher", "earlier-reason", "account A private summary"] { assert!(!body.contains(foreign), "foreign {foreign}: {body}"); }
}

/// #366: a conversation whose account runs out of usage continues on another
/// account with usage in the same request, without the spent account's reasoning.
#[tokio::test]
async fn conversation_fails_over_when_its_account_hits_the_usage_limit() {
    let mock = MockUpstream::start().await;
    let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
    let adapter = Arc::new(OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: url.clone() }).unwrap());
    let mut fixture = Fixture::with_accounts(&[(adapter.clone(), Channel::ApiKey { workspace_id: None }, &["gpt-5.4"]), (adapter, Channel::ApiKey { workspace_id: None }, &["gpt-5.4"])], RoutingPolicy::default(), 1);
    let access = Arc::new(Access { calls: Mutex::default(), awaiting_refresh: Mutex::default(), headers: [(AccountId::new("account-0"), AuthHeader::Bearer("synthetic-a".to_owned().into())), (AccountId::new("account-1"), AuthHeader::Bearer("synthetic-b".to_owned().into()))].into() });
    fixture.executor.access = access.clone(); fixture.access = access;
    mock.push(Method::POST, "/responses", replay_response("earlier", "earlier-reason", "account-a-cipher"));
    let chunks = collect(&fixture, replay_request(json!([{"role":"user","content":"review the queue"}]))).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    mock.push(Method::POST, "/responses", Reply::json(StatusCode::TOO_MANY_REQUESTS, &json!({"error":{"code":"usage_limit_reached"}})));
    mock.push(Method::POST, "/responses", replay_response("resumed", "resumed-reason", "account-b-cipher"));
    let chunks = collect(&fixture, replay_request(json!([
        {"role":"user","content":"review the queue"},
        {"type":"reasoning","id":"earlier-reason","encrypted_content":"account-a-cipher","summary":[{"type":"summary_text","text":"account A private summary"}]},
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":"queue reviewed"}]},
        {"role":"user","content":"resume"}
    ]))).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1].headers["authorization"], "Bearer synthetic-a", "the conversation's own account is tried first");
    assert_eq!(requests[2].headers["authorization"], "Bearer synthetic-b");
    let body = String::from_utf8(requests[2].body.to_vec()).unwrap();
    for visible in ["review the queue", "queue reviewed", "resume"] { assert!(body.contains(visible), "missing {visible}: {body}"); }
    for foreign in ["account-a-cipher", "earlier-reason", "account A private summary"] { assert!(!body.contains(foreign), "foreign {foreign}: {body}"); }
}


async fn install_policy_router(fixture: &mut Fixture) -> Arc<noli_gateway::router::PolicyRouter> {
    use noli_gateway::policy::project_router::RouterConfig;
    use noli_gateway::router::{PolicyRouter, SystemClock, cooldown::SqliteRoutingState};
    let mut snapshot = fixture.executor.source.snapshot().await.unwrap();
    let router = Arc::new(PolicyRouter::new(
        RouterConfig::from_catalog((*snapshot.policy).clone(), (*snapshot.catalog).clone(), noli_gateway::auth::lifecycle::now_ms()),
        Arc::new(noli_gateway::quota::QuotaReader::new(fixture.store.clone())),
        Arc::new(noli_gateway::pricing::Pricing::new(fixture.store.clone())),
        Arc::new(SqliteRoutingState(fixture.store.clone())), Arc::new(SystemClock), 0,
    ).unwrap());
    snapshot.router = router.clone();
    fixture.executor.source = Arc::new(Source(snapshot));
    router
}

#[tokio::test]
async fn conversation_affinity_moves_after_quota_or_expired_credentials() {
    for (status, code) in [(429, "usage_limit_reached"), (401, "token_expired"), (401, "token_revoked"), (403, "token_revoked"), (403, "account_deactivated")] {
        let mock = MockUpstream::start().await;
        mock.push(Method::POST, "/responses", success());
        mock.push(Method::POST, "/responses", Reply::json(StatusCode::from_u16(status).unwrap(), &json!({"error":{"code":code}})));
        mock.push(Method::POST, "/responses", success());
        mock.push(Method::POST, "/responses", success());
        let mut fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
        install_policy_router(&mut fixture).await;
        let turn = || {
            let mut req = request(false);
            req.affinity = Some(noli_gateway::router::AffinityKey::for_caller(&caller(true), "same-conversation"));
            req
        };
        for _ in 0..3 {
            let chunks = collect(&fixture, turn()).await;
            assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(_)]), "{status}/{code}: {chunks:?}");
        }
        assert_eq!(*fixture.access.calls.lock(), ["account-0", "account-0", "account-1", "account-1"].map(AccountId::new), "{status}/{code}");
        assert_eq!(mock.requests().len(), 4, "accepted output is never replayed");
        assert!(mock.requests().iter().all(|sent| sent.json()["model"] == "gpt-5.4"));
    }
}

struct DisableDuringAccess {
    inner: Arc<Access>,
    router: Arc<noli_gateway::router::PolicyRouter>,
    replacement: Mutex<Option<noli_gateway::policy::project_router::RouterConfig>>,
}
#[async_trait]
impl AccessProvider for DisableDuringAccess {
    async fn access(&self, account: &AccountId) -> Result<AccessGrant, AuthError> {
        let grant = self.inner.access(account).await?;
        if let Some(config) = self.replacement.lock().take() { self.router.replace_config(config); }
        Ok(grant)
    }
    fn invalidate(&self, account: &AccountId) { self.inner.invalidate(account); }
}

#[tokio::test]
async fn account_disabled_while_loading_credentials_is_never_dispatched() {
    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/responses", success());
    let mut fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
    let router = install_policy_router(&mut fixture).await;
    let snapshot = fixture.executor.source.snapshot().await.unwrap();
    let mut policy = (*snapshot.policy).clone();
    policy.accounts.insert(AccountId::new("account-0"), noli_gateway::policy::AccountRule { enabled: false, ..Default::default() });
    fixture.executor.access = Arc::new(DisableDuringAccess {
        inner: fixture.access.clone(), router,
        replacement: Mutex::new(Some(noli_gateway::policy::project_router::RouterConfig::from_catalog(
            policy, (*snapshot.catalog).clone(), noli_gateway::auth::lifecycle::now_ms(),
        ))),
    });
    let chunks = collect(&fixture, request(false)).await;
    assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(_)]), "{chunks:?}");
    assert_eq!(*fixture.access.calls.lock(), ["account-0", "account-1"].map(AccountId::new));
    assert_eq!(mock.requests().len(), 1, "the stale account receives no provider request");
    assert_eq!(fixture.rows(), vec![("failed_before_delivery".into(), None), ("succeeded".into(), Some(200))]);
}

#[tokio::test]
async fn native_chain_stale_credentials_request_full_replay_on_same_session() {
    use noli_gateway::provider::openai::ws::Session;
    use support::mock_upstream::{WsFrame, WsStep};
    let mock = MockUpstream::start().await;
    for id in ["one", "two"] {
        mock.push(Method::GET, "/responses", Reply::websocket([
            WsStep::Expect,
            WsStep::Send(WsFrame::Text(json!({"type":"response.created","response":{"id":id,"model":"gpt-5.4","status":"in_progress","output":[]}}).to_string())),
            WsStep::Send(WsFrame::Text(json!({"type":"response.completed","response":{"id":id,"model":"gpt-5.4","status":"completed","output":[]}}).to_string())),
            WsStep::Hang,
        ]));
    }
    let mut fixture = Fixture::new(&mock, RoutingPolicy::default(), 1);
    install_policy_router(&mut fixture).await;
    let disconnect = CancellationToken::new();
    let session = Session::new(&caller(true), disconnect.clone());
    let turn = |previous: Option<&str>, input: Value| {
        let mut req = request(true);
        let mut value = json!({"type":"response.create","model":"gpt-5.4","input":input});
        if let Some(id) = previous { value["previous_response_id"] = json!(id); }
        req.body = Bytes::from(value.to_string());
        req.operation = ClientOperation::Generate(noli_gateway::protocol::parse_request(req.protocol, &req.body, None).unwrap());
        req.transport = ClientTransport::WebSocket;
        req.session = Some(session.clone());
        req.affinity = Some(noli_gateway::router::AffinityKey::for_caller(&caller(true), "native-thread"));
        req
    };
    let chunks = collect(&fixture, turn(None, json!([{"role":"user","content":"first message"}]))).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    fixture.access.awaiting_refresh.lock().insert(AccountId::new("account-0"), Default::default());
    let chunks = collect(&fixture, turn(Some("one"), json!([{"role":"user","content":"second message"}]))).await;
    assert!(matches!(error(&chunks), GatewayError::StaleChain { .. }), "{chunks:?}");
    assert_eq!(mock.requests().len(), 1, "an unaccepted delta never reaches another account");
    let chunks = collect(&fixture, turn(None, json!([
        {"role":"user","content":"first message"},
        {"role":"assistant","content":"first answer"},
        {"role":"user","content":"second message"},
    ]))).await;
    assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    assert_eq!(session.account(), Some(AccountId::new("account-1")));
    let sent = mock.requests();
    assert_eq!(sent.len(), 2);
    let WsFrame::Text(frame) = &sent[1].ws_received[0] else { panic!("expected full replay") };
    for content in ["first message", "first answer", "second message"] { assert!(frame.contains(content), "{frame}"); }
    assert!(!frame.contains("previous_response_id"));
    disconnect.cancel(); mock.wait_end(0).await; mock.wait_end(1).await;
}

#[tokio::test]
async fn managed_explicit_role_falls_back_after_typed_pool_quota_exhaustion() {
    for enabled in [true, false] {
        let mock = MockUpstream::start().await;
        mock.push(Method::POST, "/responses", Reply::json(StatusCode::TOO_MANY_REQUESTS, &json!({"error":{"code":"usage_limit_reached"}})));
        mock.push(Method::POST, "/responses", success());
        let url: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
        let adapter: Arc<dyn ProviderAdapter> = Arc::new(OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: url.clone() }).unwrap());
        let mut policy = RoutingPolicy::default();
        policy.switch_models_when.limit_reached = enabled;
        policy.roles.insert(RoleName::new("default"), RoleRoute {
            primary: ModelRef::new("gpt-5.4"), effort: None,
            fallbacks: vec![ModelRef::new("gpt-5.3-codex")],
        });
        let mut fixture = Fixture::with_accounts(&[
            (adapter.clone(), Channel::ApiKey { workspace_id: None }, &["gpt-5.4"]),
            (adapter, Channel::ApiKey { workspace_id: None }, &["gpt-5.3-codex"]),
        ], policy, 1);
        install_policy_router(&mut fixture).await;
        let mut req = request(false);
        req.role = Some(RoleName::new("default"));
        let chunks = collect(&fixture, req).await;
        if enabled {
            assert!(matches!(chunks.as_slice(), [ClientChunk::Raw(_)]), "{chunks:?}");
            assert_eq!(mock.requests()[1].json()["model"], "gpt-5.3-codex");
        } else {
            assert!(matches!(error(&chunks), GatewayError::PoolExhausted { reason: noli_gateway::PoolExhaustionReason::QuotaExhausted, .. }), "{chunks:?}");
        }
        assert_eq!(mock.requests().len(), if enabled { 2 } else { 1 });
    }
}

#[tokio::test]
async fn claude_conversation_auth_expiry_moves_affinity_without_changing_history() {
    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/v1/messages", anthropic_text_reply("first answer"));
    mock.push(Method::POST, "/v1/messages", Reply::json(StatusCode::UNAUTHORIZED, &json!({"type":"error","error":{"type":"authentication_error","message":"Synthetic expired credential"}})));
    mock.push(Method::POST, "/v1/messages", anthropic_text_reply("continued"));
    mock.push(Method::POST, "/v1/messages", anthropic_text_reply("continued again"));
    let adapter = anthropic_adapter(&mock);
    let mut fixture = Fixture::with_accounts(&[
        (adapter.clone(), Channel::ApiKey { workspace_id: None }, &["claude-haiku-4-5"]),
        (adapter, Channel::ApiKey { workspace_id: None }, &["claude-haiku-4-5"]),
    ], RoutingPolicy::default(), 1);
    install_policy_router(&mut fixture).await;
    let history = json!([
        {"role":"user","content":"first request"},
        {"role":"assistant","content":"first answer"},
        {"role":"user","content":"continue same thread"},
    ]);
    for messages in [json!([{"role":"user","content":"first request"}]), history.clone(), history.clone()] {
        let mut req = anthropic_request(messages);
        req.affinity = Some(noli_gateway::router::AffinityKey::for_caller(&caller(true), "same-claude-thread"));
        let chunks = collect(&fixture, req).await;
        assert!(!chunks.iter().any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))), "{chunks:?}");
    }
    assert_eq!(*fixture.access.calls.lock(), ["account-0", "account-0", "account-1", "account-1"].map(AccountId::new));
    let sent = mock.requests();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[2].json()["messages"], history, "the failed attempt does not consume or rewrite history");
    assert_eq!(sent[2].json()["model"], "claude-haiku-4-5");
}
