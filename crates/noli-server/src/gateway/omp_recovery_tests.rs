//! Credential-free official OMP session qualification against metered API fixtures.
//! Native subscription process/provenance regressions live in anthropic_managed_parity;
//! these scenarios qualify OMP recovery, routing and visible/tool history semantics.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::super::{
    auth::tests::support::mock_upstream::{MockUpstream, Reply, WsFrame, WsStep},
    internal::ExecutorSlot,
    listener::{GatewayListener, ListenerConfig},
};
use super::*;
use async_trait::async_trait;
use axum::http::Method;
use noli_gateway::exec::{ExecutionSnapshot, ExecutionSource, GatewayExecutor};
use noli_gateway::ledger::store::GatewayStore;
use noli_gateway::policy::{ModelRef, RoleRoute, project_router::RouterConfig};
use noli_gateway::provider::openai::{OpenAiAdapter, OpenAiEndpoints};
use noli_gateway::router::{PolicyRouter, SystemClock, cooldown::SqliteRoutingState};
use noli_gateway::{
    AccessGrant, AccessProvider, AccountId, AccountStore, AuthError, AuthHeader, Channel,
    DiscoveredModel, GatewayError, MachineId, ProviderAdapter, ProviderFamily, ProviderRegistry,
    TokenRegistry,
};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

struct Source(Mutex<ExecutionSnapshot>);
#[async_trait]
impl ExecutionSource for Source {
    async fn snapshot(&self) -> Result<ExecutionSnapshot, GatewayError> {
        Ok(self.0.lock().clone())
    }
    async fn debit(
        &self,
        _: &Arc<CallerIdentity>,
        _: &noli_gateway::AttemptId,
    ) -> Result<(), GatewayError> {
        Ok(())
    }
}
struct Access;
#[async_trait]
impl AccessProvider for Access {
    async fn access(&self, account: &AccountId) -> Result<AccessGrant, AuthError> {
        let child = account.as_str() == "child-role";
        Ok(AccessGrant { generation: Default::default(), scopes: Default::default(),
        header: if child {
            AuthHeader::Header { name: "x-api-key".parse().unwrap(), value: "synthetic-child-role".to_owned().into() }
        } else { AuthHeader::Bearer(format!("synthetic-{account}").into()) },
        expires_ms: None,  })
    }
    fn invalidate(&self, _: &AccountId) {}
}
fn frame(value: Value) -> WsStep {
    WsStep::Send(WsFrame::Text(value.to_string()))
}
fn created(id: &str) -> WsStep {
    frame(
        json!({"type":"response.created","sequence_number":0,"response":{"id":id,"model":"gpt-5.4","status":"in_progress","output":[]}}),
    )
}
fn text(id: &str, value: &str) -> Vec<WsStep> {
    vec![
        created(id),
        frame(
            json!({"type":"response.output_item.added","sequence_number":1,"output_index":0,"item":{"type":"message","id":id,"role":"assistant","status":"in_progress","content":[]}}),
        ),
        frame(
            json!({"type":"response.content_part.added","sequence_number":2,"output_index":0,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}),
        ),
        frame(
            json!({"type":"response.output_text.delta","sequence_number":3,"output_index":0,"content_index":0,"delta":value}),
        ),
    ]
}
fn completed(id: &str, output: Value) -> WsStep {
    frame(
        json!({"type":"response.completed","sequence_number":6,"response":{"id":id,"model":"gpt-5.4","status":"completed","output":output,"usage":{"input_tokens":100,"output_tokens":10}}}),
    )
}
fn success() -> Vec<WsStep> {
    let mut steps = vec![WsStep::Expect];
    steps.extend(text("recovered", "RECOVERY_COMPLETE"));
    let item = json!({"type":"message","id":"recovered","role":"assistant","status":"completed","content":[{"type":"output_text","text":"RECOVERY_COMPLETE","annotations":[]}]});
    steps.push(frame(json!({"type":"response.output_item.done","sequence_number":4,"output_index":0,"item":item})));
    steps.push(completed("recovered", json!([item])));
    steps.push(WsStep::Hang);
    steps
}

async fn scenario(name: &str) {
    let mock = MockUpstream::start().await;
    // A completed native write precedes the broken model response. Recovery must
    // carry its result forward, not regenerate the user prompt or execute it again.
    let call = json!({"type":"function_call","id":"fc-write","call_id":"call-write","name":"write","arguments":"{\"path\":\"recovery-proof.txt\",\"content\":\"written once\\n\"}","status":"completed"});
    let opaque = json!({"type":"reasoning","id":"account-reason","encrypted_content":"account-a-cipher","summary":[{"type":"summary_text","text":"Preserve completed write"}]});
    let output = if name == "account" { json!([opaque, call]) } else { json!([call]) };
    let tool_index = usize::from(name == "account");
    let mut first = vec![
        WsStep::Expect,
        created("tool"),
        frame(
            json!({"type":"response.output_item.added","sequence_number":1,"output_index":tool_index,"item":call}),
        ),
        frame(
            json!({"type":"response.output_item.done","sequence_number":2,"output_index":tool_index,"item":call}),
        ),
        completed("tool", output),
        WsStep::Expect,
    ];
    if name == "account" {
        first.splice(2..2, [
            frame(json!({"type":"response.output_item.added","output_index":0,"item":{"type":"reasoning","id":"account-reason","summary":[]}})),
            frame(json!({"type":"response.reasoning_summary_part.added","output_index":0,"summary_index":0,"part":{"type":"summary_text","text":""}})),
            frame(json!({"type":"response.reasoning_summary_text.delta","output_index":0,"summary_index":0,"delta":"Preserve completed write"})),
            frame(json!({"type":"response.output_item.done","output_index":0,"item":opaque})),
        ]);
        first.extend(text("source-ready", "SOURCE_READY"));
        let ready = json!({"type":"message","id":"source-ready","role":"assistant","status":"completed","content":[{"type":"output_text","text":"SOURCE_READY","annotations":[]}]});
        first.push(frame(json!({"type":"response.output_item.done","sequence_number":4,"output_index":0,"item":ready})));
        first.push(completed("source-ready", json!([ready])));
    } else if matches!(name, "invalid" | "permission" | "steering") {
        first.push(created("broken"));
    } else if name == "thinking" {
        first.push(created("broken"));
        first.push(frame(json!({"type":"response.output_item.added","sequence_number":1,"output_index":0,"item":{"type":"reasoning","id":"reasoning","summary":[]}})));
        first.push(frame(json!({"type":"response.reasoning_summary_text.delta","sequence_number":2,"output_index":0,"summary_index":0,"delta":"Working through the request"})));
    } else {
        first.extend(text("broken", "PARTIAL_RECOVERY_TEXT"));
    }
    match name {
        "invalid" | "permission" | "steering" => {
            let (status, code, kind) = match name {
                "invalid" => (400, "invalid_value", "invalid_request_error"),
                "permission" => (403, "permission_error", "permission_error"),
                _ => (
                    400,
                    "unsupported_native_inflight_message",
                    "invalid_request_error",
                ),
            };
            first.push(frame(json!({"type":"error","sequence_number":4,"status":status,"error":{"code":code,"type":kind,"message":"PRIVATE_CANARY"}})));
            first.push(WsStep::Hang);
        }
        "cancel" | "account" => first.push(WsStep::Hang),
        _ => first.push(WsStep::Cut),
    }
    mock.push(Method::GET, "/responses", Reply::websocket(first));
    if name == "cap" {
        for index in 0..4 {
            let mut steps = vec![WsStep::Expect];
            steps.extend(text(&format!("drop-{index}"), "PARTIAL_RECOVERY_TEXT"));
            steps.push(WsStep::Cut);
            mock.push(Method::GET, "/responses", Reply::websocket(steps));
        }
    } else {
        mock.push(Method::GET, "/responses", Reply::websocket(success()));
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let root: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
    let adapter = Arc::new(
        OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: root.clone() })
        .unwrap()
        .with_replay_store(store.clone()),
    );
    let record = fixture::account("recovery", ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None });
    let standby = (name == "account").then(|| fixture::account("recovery-b", ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None }));
    for account in std::iter::once(&record).chain(standby.as_ref()) {
        store.upsert(account.clone()).unwrap();
        store
        .save_catalog_snapshot(
            &account.id,
            tokens::now_ms(),
            Some(
                ["gpt-5.4", "gpt-5.3-codex"]
                    .into_iter()
                    .map(|model| {
                        let mut capabilities = adapter.capabilities(account, model).unwrap();
                        // Synthetic advertised API limits keep the real OMP
                        // projection populated without borrowing subscription defaults.
                        capabilities.context_window = Some(32_768);
                        capabilities.max_output_tokens = Some(1_024);
                        DiscoveredModel { id: model.into(), display_name: None, capabilities: Some(capabilities) }
                    })
                    .collect(),
            ),
        )
        .unwrap();
    }
    let catalog_store = noli_gateway::catalog::CatalogStore::new(store.clone());
    catalog_store.register(adapter.clone()).unwrap();
    let mut policy = RoutingPolicy::default();
    policy.roles.insert(
        RoleName::new("default"),
        RoleRoute {
            primary: ModelRef::new("gpt-5.4"),
            effort: None,
            fallbacks: vec![ModelRef::new("gpt-5.3-codex")],
        },
    );
    let catalog = catalog_store
        .snapshot_with_policy(&policy, tokens::now_ms())
        .unwrap();
    if let Some(account) = &standby {
        policy.accounts.insert(account.id.clone(), noli_gateway::AccountRule { enabled: false, ..Default::default() });
    }
    let scope = TokenScope {
        models: None,
        budget_usd_micros: None,
        expires_ms: i64::MAX,
    };
    let projection = catalog.projection(&scope, tokens::now_ms()).unwrap();
    let projected = overlay(&policy, &projection, &ExistingRoutingKeys::default());
    let provider = projection.providers.iter().find(|(_, provider)| provider.models.iter().any(|model| model.id == "gpt-5.4"))
        .map(|(name, _)| name.clone()).expect("projected metered recovery model");
    let selector = format!("{provider}/gpt-5.4");
    // Exercise OMP's Responses WebSocket consumer against the same metered
    // API account. This fixture transport override is not subscription routing.
    let mut socket_providers = projection.providers.clone();
    let socket_provider = socket_providers.get_mut(&provider).unwrap();
    socket_provider.api = "openai-codex-responses".into();
    for model in &mut socket_provider.models { model.prefer_websockets = Some(true); }
    let config = RouterConfig::from_catalog(policy.clone(), catalog.clone(), tokens::now_ms());
    let router = Arc::new(
        PolicyRouter::new(
            config,
            Arc::new(noli_gateway::quota::QuotaReader::new(store.clone())),
            Arc::new(noli_gateway::pricing::card::Pricing::new(store.clone())),
            Arc::new(SqliteRoutingState(store.clone())),
            Arc::new(SystemClock),
            0,
        )
        .unwrap(),
    );
    let mut providers = ProviderRegistry::new();
    providers.register(adapter).unwrap();
    let source = Arc::new(Source(Mutex::new(ExecutionSnapshot {
        policy: Arc::new(policy),
        catalog: Arc::new(catalog),
        accounts: std::iter::once(record).chain(standby).map(|account| (account.id.clone(), account)).collect(),
        providers,
        router: router.clone(),
        rounds: 1,
    })));
    let mut control_server = None;
    let control_url = if name == "account" {
        let source = source.clone();
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/switch", tcp.local_addr().unwrap());
        let app = axum::Router::new().route("/switch", axum::routing::post(move || {
            let source = source.clone();
            let router = router.clone();
            async move {
                let config = {
                    let mut snapshot = source.0.lock();
                    let mut policy = (*snapshot.policy).clone();
                    policy.accounts.insert(AccountId::new("recovery"), noli_gateway::AccountRule { enabled: false, ..Default::default() });
                    policy.accounts.insert(AccountId::new("recovery-b"), noli_gateway::AccountRule::default());
                    let config = RouterConfig::from_catalog(policy.clone(), (*snapshot.catalog).clone(), tokens::now_ms());
                    snapshot.policy = Arc::new(policy);
                    config
                };
                router.replace_config(config);
                axum::http::StatusCode::NO_CONTENT
            }
        }));
        control_server = Some(tokio::spawn(async move { axum::serve(tcp, app).await.unwrap(); }));
        Some(url)
    } else { None };
    let slot = ExecutorSlot::default();
    slot.install(Arc::new(GatewayExecutor {
        origin: MachineId::new("fixture"),
        source,
        ledger: store.clone(),
        access: Arc::new(Access),
        images: noli_gateway::images::ImageProcessor::new(store.clone(), Default::default())
            .unwrap(),
        timeouts: noli_gateway::exec::ExecutionTimeouts::uniform(Duration::from_secs(30)),
        keepalive: Duration::from_secs(1),
    }));
    let tokens = Arc::new(tokens::CallerTokens::default());
    let cancel = CancellationToken::new();
    let listener = GatewayListener::start(
        ListenerConfig::default(),
        tokens.clone(),
        slot,
        cancel.clone(),
    )
    .unwrap();
    let token = tokens.mint(CallerIdentity {
        machine: MachineId::new("fixture"),
        kind: CallerKind::ManagedSession {
            thread_id: "recovery".into(),
            binding_id: "recovery".into(),
            native_session_id: "recovery".into(),
        },
        scope,
    });
    let home = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new("bun")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/gateway_recovery.ts"))
        .arg(std::env::var_os("NOLI_OMP_SDK_ROOT").expect("explicit official SDK"))
        .current_dir(home.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(serde_json::to_vec(&json!({"scenario":name,"home":home.path(),"base_url":format!("http://{}/codex",listener.addr()),"token":token.secret.as_str(),"overlay":projected,"providers":socket_providers,"selector":selector,"control_url":control_url})).unwrap().as_slice()).await.unwrap();
    let output = tokio::time::timeout(Duration::from_secs(420), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    cancel.cancel();
    if let Some(server) = control_server { server.abort(); }
    assert!(
        output.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    println!("{name}: {result}");
    let recorded = mock.requests();
    let expected = match name {
        "partial" | "thinking" | "account" => 2,
        "cap" => 3,
        _ => 1,
    };
    assert_eq!(
        recorded.len(),
        expected,
        "gateway never silently replays after delivery"
    );
    assert_eq!(
        recorded[0].ws_received.len(),
        2,
        "tool call followed by its result"
    );
    if name == "partial" || name == "thinking" || name == "cap" || name == "account" {
        let WsFrame::Text(recovered) = &recorded[1].ws_received[0] else {
            panic!("JSON create required")
        };
        let recovered: Value = serde_json::from_str(recovered).unwrap();
        assert!(
            recovered.get("previous_response_id").is_none(),
            "broken socket identity is retired"
        );
        let input = recovered["input"].to_string();
        assert!(
            input.contains("call-write") && input.contains("recovery-proof.txt"),
            "completed tool context survives"
        );
        if name == "account" {
            assert!(!input.contains("account-a-cipher"), "destination must not receive source-account reasoning");
            assert!(input.contains("Write the requested proof file") && input.contains("SOURCE_READY"), "full visible conversation survives the account change");
            assert_eq!(recorded[0].headers.get("authorization").unwrap(), "Bearer synthetic-recovery");
            assert_eq!(recorded[1].headers.get("authorization").unwrap(), "Bearer synthetic-recovery-b");
            let WsFrame::Text(previous) = &recorded[0].ws_received[1] else { panic!("JSON source followup required") };
            let previous: Value = serde_json::from_str(previous).unwrap();
            assert_eq!(previous["previous_response_id"], "tool", "qualify a genuinely stateful native session");
        } else if name != "thinking" {
            assert!(
                input.contains("PARTIAL_RECOVERY_TEXT"),
                "partial text remains context"
            );
        }
    }
    let conn = rusqlite::Connection::open(store.path()).unwrap();
    let statuses: Vec<String> = conn
        .prepare("SELECT status FROM attempts ORDER BY started_ms,n")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(statuses[0], "succeeded");
    if name != "cancel" && name != "account" {
        assert_eq!(statuses[1], "failed_after_delivery");
    }
    if name == "partial" || name == "thinking" || name == "account" {
        assert_eq!(statuses.last().unwrap(), "succeeded");
    }
}

#[tokio::test]
#[ignore = "requires explicit certified OMP18.13.3 SDK and Bun; isolated loopback RPC session"]
async fn managed_codex_transport_recovery() {
    for name in ["partial", "thinking"] {
        scenario(name).await;
    }
    println!("MANAGED_CODEX_RECOVERY_OK");
}
#[tokio::test]
#[ignore = "requires explicit certified OMP18.13.3 SDK and Bun; isolated loopback RPC session"]
async fn managed_codex_recovery_boundaries() {
    for name in [
        "invalid",
        "permission",
        "steering",
        "cancel",
        "cancel-backoff",
        "cap",
    ] {
        scenario(name).await;
    }
    println!("MANAGED_CODEX_BOUNDARIES_OK");
}

#[tokio::test]
#[ignore = "requires explicit certified OMP18.13.3 SDK and Bun; isolated loopback RPC session"]
async fn managed_codex_policy_account_transition() {
    scenario("account").await;
    println!("MANAGED_CODEX_ACCOUNT_TRANSITION_OK");
}

/// Exercise the exact private provider projection that native Start and Resume
/// select, rather than manufacturing a ClientRequest.role in an executor test.
struct MainRoleHarness {
    _dir: tempfile::TempDir,
    mock: MockUpstream,
    listener: GatewayListener,
    cancel: CancellationToken,
    token: noli_gateway::caller::CallerToken,
    tokens: Arc<tokens::CallerTokens>,
    providers: BTreeMap<String, Value>,
    settings: Value,
}

impl MainRoleHarness {
    async fn new() -> Self {
        let mock = MockUpstream::start().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let root: url::Url = mock.base_url().parse().unwrap();
        let adapter = Arc::new(OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: root.clone() }).unwrap());
        let mut accounts = BTreeMap::new();
        for (id, model) in [("main-role", "gpt-5.4"), ("fallback-role", "gpt-5.3-codex")] {
            let account = fixture::account(id, ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None });
            store.upsert(account.clone()).unwrap();
            // API-key discovery reports limits separately from the adapter's
            // control profile. Without them the managed catalog rightly omits
            // this model, so it cannot represent a configured native role.
            let mut capabilities = adapter.capabilities(&account, model).unwrap();
            capabilities.context_window = Some(32_768);
            capabilities.max_output_tokens = Some(1_024);
            store.save_catalog_snapshot(&account.id, tokens::now_ms(), Some(vec![DiscoveredModel {
                id: model.into(), display_name: None, capabilities: Some(capabilities),
            }])).unwrap();
            accounts.insert(account.id.clone(), account);
        }
        let claude = Arc::new(noli_gateway::provider::anthropic::AnthropicAdapter::with_base_url(
            mock.base_url().parse().unwrap(),
        ).unwrap());
        let account = fixture::account("child-role", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
        store.upsert(account.clone()).unwrap();
        store.save_catalog_snapshot(&account.id, tokens::now_ms(), Some(vec![fixture::model("claude-opus-5-5")])).unwrap();
        accounts.insert(account.id.clone(), account);
        let mut policy = RoutingPolicy::default();
        // 503 is typed overload, distinct from default unavailable fallback.
        // Opt this fixture into it explicitly; 502 also exercises unavailable.
        policy.switch_models_when.overloaded = true;
        policy.roles.insert(RoleName::new("default"), RoleRoute {
            primary: ModelRef::new("gpt-5.4"), effort: None,
            fallbacks: vec![ModelRef::new("gpt-5.3-codex")],
        });
        // The same primary with a different chain must not steal Main's route.
        policy.roles.insert(RoleName::new("plan"), RoleRoute {
            primary: ModelRef::new("gpt-5.4"), effort: None, fallbacks: vec![],
        });
        policy.roles.insert(RoleName::new("task"), RoleRoute {
            primary: ModelRef::new("claude-opus-5-5"), effort: None,
            fallbacks: vec![ModelRef::new("gpt-5.3-codex")],
        });
        let catalog_store = noli_gateway::catalog::CatalogStore::new(store.clone());
        catalog_store.register(adapter.clone()).unwrap();
        catalog_store.register(claude.clone()).unwrap();
        let catalog = catalog_store.snapshot_with_policy(&policy, tokens::now_ms()).unwrap();
        let scope = TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX };
        let projection = catalog.projection(&scope, tokens::now_ms()).unwrap();
        let router = Arc::new(PolicyRouter::new(
            RouterConfig::from_catalog(policy.clone(), catalog.clone(), tokens::now_ms()),
            Arc::new(noli_gateway::quota::QuotaReader::new(store.clone())),
            Arc::new(noli_gateway::pricing::card::Pricing::new(store.clone())),
            Arc::new(SqliteRoutingState(store.clone())), Arc::new(SystemClock), 0,
        ).unwrap());
        let mut registry = ProviderRegistry::new();
        registry.register(adapter).unwrap();
        registry.register(claude).unwrap();
        let slot = ExecutorSlot::default();
        slot.install(Arc::new(GatewayExecutor {
            origin: MachineId::new("fixture"),
            source: Arc::new(Source(Mutex::new(ExecutionSnapshot {
                policy: Arc::new(policy.clone()), catalog: Arc::new(catalog),
                accounts, providers: registry,
                router, rounds: 1,
            }))),
            ledger: store.clone(), access: Arc::new(Access),
            images: noli_gateway::images::ImageProcessor::new(store, Default::default()).unwrap(),
            timeouts: noli_gateway::exec::ExecutionTimeouts::uniform(Duration::from_secs(10)),
            keepalive: Duration::from_secs(1),
        }));
        let tokens = Arc::new(tokens::CallerTokens::default());
        let cancel = CancellationToken::new();
        let listener = GatewayListener::start(ListenerConfig::default(), tokens.clone(), slot, cancel.clone()).unwrap();
        let token = tokens.mint(CallerIdentity {
            machine: MachineId::new("fixture"),
            kind: CallerKind::ManagedSession {
                thread_id: "main-role".into(), binding_id: "main-role".into(), native_session_id: "main-role".into(),
            }, scope,
        });
        let (providers, settings) = native_projection(&policy, &projection, &ExistingRoutingKeys::default(),
            &format!("http://{}/v1", listener.addr())).unwrap();
        Self { _dir: dir, mock, listener, cancel, token, tokens, providers, settings }
    }

    fn success(&self) {
        self.mock.push(Method::POST, "/responses", Reply::json(axum::http::StatusCode::OK,
            &json!({"id":"main-fallback","model":"gpt-5.3-codex","status":"completed","output":[],"usage":{"input_tokens":1,"output_tokens":1}})));
    }
}

impl Drop for MainRoleHarness {
    fn drop(&mut self) { self.cancel.cancel(); }
}

#[tokio::test]
async fn native_main_projection_honors_configured_fallback_and_terminal_errors() {
    for selected in [Some("default"), None, Some("plan")] {
        for status in [429, 502, 503, 400, 403] {
            let harness = MainRoleHarness::new().await;
            let status = axum::http::StatusCode::from_u16(status).unwrap();
            harness.mock.push(Method::POST, "/responses", Reply::json(status, &json!({"error":{
                "code": if status.as_u16() == 429 { "insufficient_quota" } else { "fixture_error" },
                "message":"synthetic pre-delivery failure"
            }})));
            harness.success();
            let selector = selected.map_or("noli-openai-responses/gpt-5.4", |role| harness.settings["modelRoles"][role].as_str().unwrap());
            let (provider, model) = selector.split_once('/').unwrap();
            let projected = harness.providers[provider]["models"].as_array().unwrap().iter()
                .find(|entry| entry["id"] == model).unwrap();
            let mut request = reqwest::Client::new().post(format!("http://{}/v1/responses", harness.listener.addr()))
                .bearer_auth(harness.token.secret.as_str())
                .json(&json!({"model":model,"input":[{"role":"user","content":"preserve Main identity"}],"stream":false}));
            if let Some(headers) = projected["headers"].as_object() {
                for (name, value) in headers { request = request.header(name.as_str(), value.as_str().unwrap()); }
            }
            let response = request.send().await.unwrap();
            let succeeded = response.status().is_success();
            let body = response.bytes().await.unwrap();
            let fallback = selected == Some("default") && matches!(status.as_u16(), 429 | 502 | 503);
            assert_eq!(succeeded, fallback, "selection={selected:?}, status={status}: {}", String::from_utf8_lossy(&body));
            let recorded = harness.mock.requests();
            assert_eq!(recorded.len(), if fallback { 2 } else { 1 }, "selection={selected:?}, status={status}");
            assert!(recorded.iter().all(|request| !request.headers.contains_key(ROLE_HEADER)), "role hint must never leak upstream");
            assert_eq!(recorded[0].json()["model"], "gpt-5.4");
            if fallback {
                assert_eq!(recorded[1].json()["model"], "gpt-5.3-codex");
                assert_eq!(recorded[1].json()["input"], recorded[0].json()["input"], "fallback preserves the full input");
            }
        }
    }
}

const MAIN_ROLE_DRIVER: &str = r#"
const input=JSON.parse(await new Response(Bun.stdin.stream()).text());
const load=p=>import(input.sdkRoot+'/src/'+p+'.ts');
const {setTransports}=await import(Bun.resolveSync('@oh-my-pi/pi-utils/logger',input.sdkRoot));
setTransports({file:false,console:false});
for(const method of ['log','info','warn','error','debug'])console[method]=()=>{};
const {Settings}=await load('config/settings');
const {discoverAuthStorage}=await load('session/auth-broker-config');
const {ModelRegistry}=await load('config/model-registry');
const {createAgentSession}=await load('sdk');
const {SessionManager}=await load('session/session-manager');
await Bun.write(input.home+'/agent/config.yml',JSON.stringify(input.settings));
const settings=await Settings.loadReadOnly({cwd:input.home,agentDir:input.home+'/agent'});
const auth=await discoverAuthStorage(input.home+'/agent');
const registry=new ModelRegistry(auth,input.home+'/agent/models.yml',{settings});
for(const [name,provider] of Object.entries(input.providers))registry.registerProvider(name,{...provider,apiKey:input.token},'noli-main-role-contract');
const nativeFetch=globalThis.fetch;
// Keep the SDK real, but reject accidental credentialed external traffic.
globalThis.fetch=async(url,options)=>{
 const target=url instanceof Request?url.url:String(url);
 if(new URL(target).origin!==input.origin)throw Error('unexpected external request');
 return nativeFetch(url,options);
};
const common={cwd:input.home,agentDir:input.home+'/agent',settings,authStorage:auth,modelRegistry:registry,
 // This gate exercises Main routing, not the separate auto-thinking Judge role.
 thinkingLevel:'off',toolNames:[],restrictToolNames:true,skills:[],rules:[],contextFiles:[],disableExtensionDiscovery:true,
 enableMCP:false,enableLsp:false,enableIrc:false,skipPythonPreflight:true,cacheWarming:false};
const reply=session=>session.agent.state.messages.findLast(message=>message.role==='assistant');
const ok=session=>reply(session)?.stopReason==='stop'&&reply(session).content.some(block=>block.type==='text'&&block.text==='MAIN_ROLE_FALLBACK_OK');
const mainSelector=input.settings.modelRoles.default.split(':')[0];
const [roleProvider,mainModel]=mainSelector.split('/');
let session;
const result={};
try{
 // New default selection must carry Main identity without an explicit model.
 const manager=SessionManager.create(input.home,input.home+'/sessions');
 ({session}=await createAgentSession({...common,sessionManager:manager}));
 await session.prompt('MAIN_ROLE_FIRST: preserve this original turn');
 result.first=ok(session);
 if(!result.first)result.firstFailure={stopReason:reply(session)?.stopReason,error:reply(session)?.errorMessage};
 const file=manager.getSessionFile();
 await session.dispose();session=undefined;
 // Runtime supplies the current role provider when resuming saved history.
 const restored=await SessionManager.open(file,input.home+'/sessions');
 ({session}=await createAgentSession({...common,model:registry.find(roleProvider,mainModel),sessionManager:restored}));
 await session.prompt('MAIN_ROLE_RESUME: keep the full conversation');
 result.resumed=ok(session);
 if(!result.resumed)result.resumedFailure={stopReason:reply(session)?.stopReason,error:reply(session)?.errorMessage};
 await session.dispose();session=undefined;
 // Selecting the public concrete model is not a request for Main's chain.
 ({session}=await createAgentSession({...common,model:registry.find('noli-openai-responses','gpt-5.4'),sessionManager:SessionManager.inMemory(input.home)}));
 await session.prompt('MAIN_ROLE_PINNED: never substitute a model');
 result.pinnedFailed=reply(session)?.stopReason==='error';
}finally{await session?.dispose();settings.cancelPendingSaves();auth.close();}
process.stdout.write(JSON.stringify(result));process.exit(0);
"#;

#[tokio::test]
#[ignore = "requires NOLI_OMP_SDK_ROOT and Bun; real native new/resumed/pinned sessions on loopback"]
async fn managed_main_role_fallback_survives_new_and_resumed_sessions() {
    use super::super::auth::tests::support::mock_upstream::SseEvent;
    let harness = MainRoleHarness::new().await;
    // The three real SDK sessions must share one still-exhausted primary pool;
    // do not let an unspecified reset expire while native sessions start.
    harness.mock.push(Method::POST, "/responses", Reply::json(axum::http::StatusCode::TOO_MANY_REQUESTS,
        &json!({"error":{"code":"insufficient_quota","message":"synthetic source quota","resets_in_seconds":3600}}))
        .header("retry-after", "3600"));
    let frame = |value: Value| SseEvent::named(value["type"].as_str().unwrap(), value.to_string());
    for suffix in ["first", "resumed"] {
        let response_id = format!("resp_main_{suffix}");
        let message_id = format!("msg_main_{suffix}");
        let part = json!({"type":"output_text","text":"MAIN_ROLE_FALLBACK_OK","annotations":[]});
        let item = json!({"type":"message","id":message_id,"role":"assistant","status":"completed","content":[part]});
        harness.mock.push(Method::POST, "/responses", Reply::sse([
            frame(json!({"type":"response.created","sequence_number":0,"response":{"id":response_id,"object":"response","model":"gpt-5.3-codex","status":"in_progress","output":[]}})),
            frame(json!({"type":"response.output_item.added","sequence_number":1,"output_index":0,"item":{"type":"message","id":message_id,"role":"assistant","status":"in_progress","content":[]}})),
            frame(json!({"type":"response.content_part.added","sequence_number":2,"item_id":message_id,"output_index":0,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}})),
            frame(json!({"type":"response.output_text.delta","sequence_number":3,"item_id":message_id,"output_index":0,"content_index":0,"delta":"MAIN_ROLE_FALLBACK_OK"})),
            frame(json!({"type":"response.output_text.done","sequence_number":4,"item_id":message_id,"output_index":0,"content_index":0,"text":"MAIN_ROLE_FALLBACK_OK"})),
            frame(json!({"type":"response.content_part.done","sequence_number":5,"item_id":message_id,"output_index":0,"content_index":0,"part":part})),
            frame(json!({"type":"response.output_item.done","sequence_number":6,"output_index":0,"item":item})),
            frame(json!({"type":"response.completed","sequence_number":7,"response":{"id":response_id,"object":"response","model":"gpt-5.3-codex","status":"completed","output":[item],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2,"input_tokens_details":{"cached_tokens":0},"output_tokens_details":{"reasoning_tokens":0}}}})),
        ]));
    }
    let home = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new("bun").arg("--eval").arg(MAIN_ROLE_DRIVER)
        .current_dir(home.path()).env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default()).env("HOME", home.path())
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
        .kill_on_drop(true).spawn().unwrap();
    child.stdin.take().unwrap().write_all(serde_json::to_vec(&json!({
        "sdkRoot":std::env::var("NOLI_OMP_SDK_ROOT").expect("explicit official SDK"),
        "home":home.path(),"settings":harness.settings,"providers":harness.providers,
        "token":harness.token.secret.as_str(),"origin":format!("http://{}",harness.listener.addr()),
    })).unwrap().as_slice()).await.unwrap();
    let output = tokio::time::timeout(Duration::from_secs(120), child.wait_with_output()).await.unwrap().unwrap();
    assert!(output.status.success(), "native Main role qualification failed: {}", String::from_utf8_lossy(&output.stderr));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    let recorded = harness.mock.requests();
    assert_eq!(result["first"], true, "{result}; upstream={:?}", recorded.iter().map(|request| (&request.path, request.json()["model"].clone())).collect::<Vec<_>>());
    assert_eq!(result["resumed"], true, "{result}; upstream={:?}", recorded.iter().map(|request| (&request.path, request.json()["model"].clone())).collect::<Vec<_>>());
    assert_eq!(result["pinnedFailed"], true, "{result}");
    assert_eq!(recorded.len(), 3, "one rejected primary, two fallback turns; pin is blocked without substitution");
    assert_eq!(recorded[0].json()["model"], "gpt-5.4");
    for request in &recorded[1..] {
        assert_eq!(request.json()["model"], "gpt-5.3-codex");
        assert!(!request.headers.contains_key(ROLE_HEADER));
    }
    let resumed = recorded[2].json()["input"].to_string();
    for retained in ["MAIN_ROLE_FIRST", "MAIN_ROLE_FALLBACK_OK", "MAIN_ROLE_RESUME"] {
        assert!(resumed.contains(retained), "native resume dropped visible conversation: {retained}");
    }
    println!("MANAGED_MAIN_ROLE_FALLBACK_OK: new + resumed + concrete pin");
}

#[tokio::test]
async fn native_attributed_child_uses_its_own_role_chain_not_parent_account() {
    use super::super::request_registry::tests::{announce, facts};
    for status in [429, 502, 503, 400, 403] {
        let harness = MainRoleHarness::new().await;

        let lease = harness.tokens.start_session(CallerIdentity {
            machine: MachineId::new("fixture"),
            kind: CallerKind::ManagedSession {
                thread_id: "main-role".into(), binding_id: "main-role".into(), native_session_id: "root".into(),
            },
            scope: TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX },
        }, None).unwrap();
        lease.producer_event("producer.session", &announce("root", None)).unwrap();
        lease.producer_event("producer.session", &announce("child", Some("root"))).unwrap();
        let mut child = facts("child");
        child["parentProducerSessionId"] = json!("root");
        child["requestClass"] = json!("subagent");
        child["querySource"] = json!("task");
        child["firstEligible"]["sample"] = json!("def");
        child["prompt"] = json!({"id":null,"origin":null,"position":null});
        let reference = lease.register_request("child", &child).unwrap();
        // Establish real root affinity first; child dispatch must not hard-pin
        // either its primary or its fallback to that parent account.
        harness.mock.push(Method::POST, "/responses", Reply::json(axum::http::StatusCode::OK,
            &json!({"id":"parent","model":"gpt-5.4","status":"completed","output":[],"usage":{"input_tokens":1,"output_tokens":1}})));
        let client = reqwest::Client::new();
        let parent = client.post(format!("http://{}/v1/responses", harness.listener.addr()))
            .bearer_auth(lease.token().secret.as_str()).header(ROLE_HEADER, "default")
            .json(&json!({"model":"gpt-5.4","input":"parent affinity","stream":false}))
            .send().await.unwrap();
        assert!(parent.status().is_success());
        parent.bytes().await.unwrap();
        let status = axum::http::StatusCode::from_u16(status).unwrap();
        // This provider explicitly rejects another same-account retry. Native
        // retry wrappers must obey that signal before the role advances.
        harness.mock.push(Method::POST, "/v1/messages", Reply::json(status, &json!({"error":{
            "type": if status.as_u16() == 429 { "rate_limit_error" } else { "api_error" },
            "message":"synthetic child pre-delivery failure"
        }})).header("x-should-retry", "false"));
        harness.success();
        let selector = harness.settings["modelRoles"]["task"].as_str().unwrap();
        let (provider, model) = selector.split_once('/').unwrap();
        let native_model = &harness.providers[provider]["models"][0];
        let role = native_model["headers"][ROLE_HEADER].as_str().unwrap();
        let response = client.post(format!("http://{}/v1/messages", harness.listener.addr()))
            .bearer_auth(lease.token().secret.as_str()).header(ROLE_HEADER, role)
            .header("x-noli-producer-session-id", "child").header("anthropic-version", "2023-06-01")
            .json(&json!({"model":model,"max_tokens":128,"stream":false,
                "messages":[{"role":"user","content":[{"type":"text","text":"def"}]}],
                "noli_request":{"session":"child","ref":reference,"warm":false}}))
            .send().await.unwrap();
        let succeeded = response.status().is_success();
        let body = response.bytes().await.unwrap();
        let fallback = matches!(status.as_u16(), 429 | 502 | 503);
        let recorded = harness.mock.requests();
        assert_eq!(succeeded, fallback, "child status={status}: {}; actual upstream routes={:?}",
            String::from_utf8_lossy(&body), recorded.iter().map(|request| (&request.method, &request.path)).collect::<Vec<_>>());
        assert_eq!(recorded.len(), if fallback { 3 } else { 2 }, "child status={status}");
        assert_eq!(recorded[0].headers.get("authorization").unwrap(), "Bearer synthetic-main-role");
        assert_eq!(recorded[1].json()["model"], "claude-opus-5-5");
        assert_eq!(recorded[1].headers.get("x-api-key").unwrap(), "synthetic-child-role");
        assert!(!recorded[1].headers.contains_key("x-claude-code-request-class"), "metered API requests must not emulate a native producer");
        assert!(!recorded[1].headers.contains_key("x-claude-code-agent-id"));
        assert!(recorded[1].json().get("noli_request").is_none(), "private authenticated child tag is stripped");
        assert!(recorded.iter().all(|request| !request.headers.contains_key(ROLE_HEADER)));
        if fallback {
            assert_eq!(recorded[2].json()["model"], "gpt-5.3-codex");
            assert_eq!(recorded[2].headers.get("authorization").unwrap(), "Bearer synthetic-fallback-role");
            assert!(recorded[2].json()["input"].to_string().contains("def"), "child full input survives cross-provider fallback");
        }
    }
}
