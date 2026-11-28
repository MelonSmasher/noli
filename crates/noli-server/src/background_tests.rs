//! Background workflows use real provider codecs, routing, execution and accounting.
use async_trait::async_trait;
use noli_gateway::{
    AccountId, GatewayError,
    accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope},
    auth::{CredentialVault, SecretMaterial, SecretRef},
    canonical::{ContentPart, StreamEvent, WireProtocol},
    catalog::CatalogStore,
    exec::{ExecutionSnapshot, ExecutionSource, GatewayExecutor},
    policy::{ModelRef, RoleName, RoleRoute, RoutingPolicy, project_router::RouterConfig},
    provider::{
        Channel, DiscoveredModel, ModelCapabilities, ModelControls, ProviderFamily,
        ProviderRegistry,
        openai_compat::{CompatibleModel, OpenAiCompatibleAdapter},
    },
    router::{PolicyRouter, SystemClock, cooldown::SqliteRoutingState},
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

pub(crate) struct MockBackground {
    pub requests: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for MockBackground {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Source(ExecutionSnapshot);
#[async_trait]
impl ExecutionSource for Source {
    async fn snapshot(&self) -> Result<ExecutionSnapshot, GatewayError> {
        Ok(self.0.clone())
    }
    async fn debit(
        &self,
        _: &Arc<noli_gateway::CallerIdentity>,
        _: &noli_gateway::AttemptId,
    ) -> Result<(), GatewayError> {
        Ok(())
    }
}

pub(crate) async fn install(
    runtime: &crate::runtime::Runtime,
    events: Vec<StreamEvent>,
) -> MockBackground {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint: reqwest::Url = format!("http://{}/", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let app = axum::Router::new().route("/responses", axum::routing::post(move |axum::Json(request): axum::Json<Value>| {
        let events = events.clone(); let recorded = recorded.clone();
        async move {
            recorded.lock().push(request.clone());
            tokio::time::sleep(Duration::from_millis(200)).await;
            let mut wire = format!("data: {}\n\n", json!({"type":"response.created","response":{"id":"background-response","model":request["model"],"status":"in_progress","output":[]}}));
            for event in events {
                let value = match event {
                    StreamEvent::TextDelta { index, text } => json!({"type":"response.output_text.delta","output_index":index,"content_index":0,"delta":text}),
                    StreamEvent::Stop(_) => json!({"type":"response.completed","response":{"id":"background-response","model":request["model"],"status":"completed","output":[],"usage":{"input_tokens":12,"input_tokens_details":{"cached_tokens":0},"output_tokens":4}}}),
                    StreamEvent::Error(_) => json!({"type":"response.failed","response":{"id":"background-response","status":"failed","error":{"code":"server_error"},"usage":{"input_tokens":12,"input_tokens_details":{"cached_tokens":0},"output_tokens":4}}}),
                    _ => continue,
                };
                wire.push_str(&format!("data: {value}\n\n"));
            }
            ([(axum::http::header::CONTENT_TYPE,"text/event-stream")], wire)
        }
    }));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let store = runtime.gateway.store().unwrap().clone();
    // Each installation replaces the test executor. Its catalog must not retain
    // a ready account belonging to an earlier upstream in the same workflow.
    for mut account in store.list() {
        if account.label == "Background loopback" {
            account.state = AccountState::Disabled;
            store.upsert(account).unwrap();
        }
    }
    let account_id = AccountId::generate();
    let account = AccountRecord {
        id: account_id.clone(),
        family: ProviderFamily::OpenAiCompatible,
        channel: Channel::Custom {
            base_url: endpoint.clone(),
        },
        label: "Background loopback".into(),
        plan: None,
        secret: SecretRef::for_account(&account_id),
        state: AccountState::Ready,
        origin: runtime.gateway.machine().unwrap().clone(),
        sync: SecretSyncScope::ThisMachine,
        created_ms: 0,
        updated_ms: 0,
    };
    let caps = ModelCapabilities {
        controls: Some(ModelControls::default()),
        ..Default::default()
    };
    let names = ["background-title", "background-commit"];
    let mut adapter = OpenAiCompatibleAdapter::new().unwrap();
    adapter
        .set_models(
            endpoint,
            names
                .iter()
                .map(|name| CompatibleModel {
                    id: (*name).into(),
                    protocol: WireProtocol::OpenAiResponses,
                    capabilities: caps.clone(),
                })
                .collect(),
        )
        .unwrap();
    let adapter = Arc::new(adapter);
    runtime
        .gateway
        .vault()
        .unwrap()
        .put(
            &account.secret,
            &SecretMaterial::ApiKey("loopback-fixture-only".to_owned().into()),
        )
        .await
        .unwrap();
    store.upsert(account.clone()).unwrap();
    store
        .save_catalog_snapshot(
            &account_id,
            crate::reactor::now_ms(),
            Some(
                names
                    .iter()
                    .map(|name| DiscoveredModel {
                        id: (*name).into(),
                        display_name: None,
                        capabilities: Some(caps.clone()),
                    })
                    .collect(),
            ),
        )
        .unwrap();
    let mut policy = RoutingPolicy::default();
    for (role, model) in [("title", names[0]), ("commit", names[1])] {
        policy.roles.insert(
            RoleName::new(role),
            RoleRoute {
                primary: ModelRef::new(model),
                effort: None,
                fallbacks: Vec::new(),
            },
        );
    }
    let catalog = CatalogStore::new(store.clone());
    catalog.register(adapter.clone()).unwrap();
    let catalog = catalog
        .snapshot_with_policy(&policy, crate::reactor::now_ms())
        .unwrap();
    let router = Arc::new(
        PolicyRouter::new(
            RouterConfig::from_catalog(policy.clone(), catalog.clone(), crate::reactor::now_ms()),
            Arc::new(noli_gateway::quota::QuotaReader::new(store.clone())),
            Arc::new(noli_gateway::pricing::Pricing::new(store.clone())),
            Arc::new(SqliteRoutingState(store.clone())),
            Arc::new(SystemClock),
            94,
        )
        .unwrap(),
    );
    let mut providers = ProviderRegistry::new();
    providers.register(adapter).unwrap();
    runtime.gateway.install_executor(Arc::new(GatewayExecutor { origin: runtime.gateway.machine().unwrap().clone(),
    source: Arc::new(Source(ExecutionSnapshot {
        policy: Arc::new(policy),
        catalog: Arc::new(catalog),
        accounts: BTreeMap::from([(account_id, account)]),
        providers,
        router,
        rounds: 1,
    })),
    ledger: store.clone(),
    access: runtime.gateway.auth().unwrap().accounts.access.clone(),
    images: noli_gateway::images::ImageProcessor::new(store, Default::default()).unwrap(), timeouts: noli_gateway::exec::ExecutionTimeouts::uniform(Duration::from_secs(10)), keepalive: Duration::from_secs(1), }));
    MockBackground { requests, task }
}

pub(crate) fn text(text: &str) -> Vec<StreamEvent> {
    vec![
        StreamEvent::TextDelta {
            index: 0,
            text: text.into(),
        },
        StreamEvent::Stop(noli_gateway::StopReason::EndTurn),
    ]
}
pub(crate) fn prompt(request: &Value) -> String {
    let canonical = noli_gateway::protocol::parse_request(
        WireProtocol::OpenAiResponses,
        request.to_string().as_bytes(),
        None,
    )
    .unwrap();
    canonical
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|part| {
            if let ContentPart::Text { text, .. } = part {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect()
}
pub(crate) fn assert_ledger(
    runtime: &crate::runtime::Runtime,
    component: noli_gateway::caller::Component,
    task: &str,
) {
    let db = rusqlite::Connection::open(runtime.gateway.store().unwrap().path()).unwrap();
    let row: (String, String, String) = db
        .query_row(
            "SELECT component,task_id,status FROM requests ORDER BY created_ms DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        row,
        (
            serde_json::to_string(&component).unwrap(),
            task.into(),
            "succeeded".into()
        )
    );
    let accounting:String=db.query_row("SELECT accounting_json FROM attempts WHERE status='succeeded' ORDER BY started_ms DESC LIMIT 1",[],|row|row.get(0)).unwrap();
    let report: Value = serde_json::from_str(&accounting).unwrap();
    assert_eq!(report["input"]["value"], 12, "accounting={report}");
    assert_eq!(report["output"]["value"], 4, "accounting={report}");
}
