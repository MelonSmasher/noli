//! OMP Responses consumer/corpus protections against a metered API fixture.
//! Official-client subscription coverage is in anthropic_managed_parity.
#![allow(clippy::unwrap_used, clippy::expect_used)]
#[allow(dead_code)]
#[path = "../../noli-gateway/tests/support/mod.rs"]
mod support;

#[allow(dead_code)]
#[path = "../../noli-adapter-omp/src/translate.rs"]
mod omp_translate;

fn edit_tool(name: &str) -> bool {
    matches!(
        name.rsplit(['.', ':', '/']).next(),
        Some("edit" | "apply_patch")
    )
}

use async_trait::async_trait;
use axum::http::{Method, StatusCode};
use futures::{SinkExt, StreamExt};
use noli_gateway::catalog::CatalogStore;
use noli_gateway::exec::{ExecutionSnapshot, ExecutionSource, GatewayExecutor};
use noli_gateway::ledger::store::GatewayStore;
use noli_gateway::policy::{RoutingPolicy, ScheduleMode};
use noli_gateway::provider::openai::{OpenAiAdapter, OpenAiEndpoints};
use noli_gateway::router::{
    AttemptObservation, Busy, ReasonCode, RouteCandidate, RouteError, RouteRequest, Router,
};
use noli_gateway::{
    AccessGrant, AccessProvider, AccountId, AccountRecord, AccountState, AccountStore, AuthError,
    AuthHeader, CallerIdentity, CallerKind, Channel, ConcurrencyPermit, DiscoveredModel,
    GatewayError, MachineId, ProviderAdapter, ProviderRegistry, SecretRef, SecretSyncScope,
    TokenRegistry, TokenScope,
};
use noli_server::gateway::{
    internal::ExecutorSlot,
    listener::{GatewayListener, ListenerConfig},
    tokens::CallerTokens,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use support::mock_upstream::{MockUpstream, Reply, WsFrame, WsStep};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use tokio_util::sync::CancellationToken;

struct Access;
#[async_trait]
impl AccessProvider for Access {
    async fn access(&self, _: &AccountId) -> Result<AccessGrant, AuthError> {
        Ok(AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Bearer("test-only-upstream".to_owned().into()), expires_ms: None })
    }
    fn invalidate(&self, _: &AccountId) {}
}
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
struct Routes;
impl Router for Routes {
    fn plan(&self, request: &RouteRequest<'_>) -> Result<Vec<RouteCandidate>, RouteError> {
        Ok(vec![RouteCandidate {
            account: AccountId::new("account"),
            requested_model: request.model.into(),
            upstream_model: request.model.into(),
            channel: Channel::ApiKey { workspace_id: None },
            reason: ReasonCode::ColdPick(ScheduleMode::Balanced),
        }])
    }
    fn admit(&self, candidate: &RouteCandidate) -> Result<ConcurrencyPermit, Busy> {
        Ok(ConcurrencyPermit::unlimited(candidate.account.clone()))
    }
    fn observe(&self, _: &RouteCandidate, _: &AttemptObservation) {}
}
struct Harness {
    _dir: tempfile::TempDir,
    listener: GatewayListener,
    tokens: Arc<CallerTokens>,
    store: Arc<GatewayStore>,
    cancel: CancellationToken,
}
impl Harness {
    fn new(mock: &MockUpstream) -> Self {
        Self::with_policy(mock, None)
    }
    fn with_policy(mock: &MockUpstream, policy: Option<RoutingPolicy>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let catalog = CatalogStore::new(store.clone());
        let root: url::Url = format!("{}/", mock.base_url()).parse().unwrap();
        let adapter = Arc::new(
            OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: root })
            .unwrap().with_replay_store(store.clone()),
        );
        let id = AccountId::new("account");
        let record = AccountRecord {
            id: id.clone(),
            family: noli_gateway::ProviderFamily::OpenAi,
            channel: Channel::ApiKey { workspace_id: None },
            label: "fixture".into(),
            plan: None,
            secret: SecretRef::for_account(&id),
            state: AccountState::Ready,
            origin: MachineId::new("local"),
            sync: SecretSyncScope::ThisMachine,
            created_ms: 0,
            updated_ms: 0,
        };
        store.upsert(record.clone()).unwrap();
        store
            .save_catalog_snapshot(
                &id,
                1,
                Some(vec![DiscoveredModel {
                    id: "gpt-5.4".into(),
                    display_name: None,
                    capabilities: adapter.capabilities(&record, "gpt-5.4"),
                }]),
            )
            .unwrap();
        let mut accounts = BTreeMap::new();
        accounts.insert(id.clone(), record.clone());
        if policy.is_some() {
            let mut second = record;
            second.id = AccountId::new("second");
            second.secret = SecretRef::for_account(&second.id);
            store.upsert(second.clone()).unwrap();
            store
                .save_catalog_snapshot(
                    &second.id,
                    1,
                    Some(vec![DiscoveredModel {
                        id: "gpt-5.4".into(),
                        display_name: None,
                        capabilities: adapter.capabilities(&second, "gpt-5.4"),
                    }]),
                )
                .unwrap();
            accounts.insert(second.id.clone(), second);
        }
        catalog.register(adapter.clone()).unwrap();
        let mut providers = ProviderRegistry::new();
        providers.register(adapter).unwrap();
        let catalog = catalog.snapshot(2).unwrap();
        let router: Arc<dyn Router> = if let Some(policy) = &policy {
            Arc::new(
                noli_gateway::router::PolicyRouter::new(
                    noli_gateway::policy::project_router::RouterConfig::from_catalog(
                        policy.clone(),
                        catalog.clone(),
                        2,
                    ),
                    Arc::new(noli_gateway::quota::QuotaReader::new(store.clone())),
                    Arc::new(noli_gateway::pricing::card::Pricing::new(store.clone())),
                    Arc::new(noli_gateway::router::cooldown::SqliteRoutingState(
                        store.clone(),
                    )),
                    Arc::new(noli_gateway::router::SystemClock),
                    0,
                )
                .unwrap(),
            )
        } else {
            Arc::new(Routes)
        };
        let source = Source(ExecutionSnapshot {
            policy: Arc::new(policy.unwrap_or_default()),
            catalog: Arc::new(catalog),
            accounts,
            providers,
            router,
            rounds: 1,
        });
        let executor = GatewayExecutor { origin: MachineId::new("local"),
        source: Arc::new(source),
        ledger: store.clone(),
        access: Arc::new(Access),
        images: noli_gateway::images::ImageProcessor::new(store.clone(), Default::default())
            .unwrap(), timeouts: noli_gateway::exec::ExecutionTimeouts::uniform(Duration::from_secs(10)), keepalive: Duration::from_secs(1), };
        let slot = ExecutorSlot::default();
        slot.install(Arc::new(executor));
        let tokens = Arc::new(CallerTokens::default());
        let cancel = CancellationToken::new();
        let listener = GatewayListener::start(
            ListenerConfig::default(),
            tokens.clone(),
            slot,
            cancel.clone(),
        )
        .unwrap();
        Self {
            _dir: dir,
            listener,
            tokens,
            store,
            cancel,
        }
    }
    fn identity() -> CallerIdentity {
        CallerIdentity {
            machine: MachineId::new("local"),
            kind: CallerKind::ManagedSession {
                thread_id: "thread".into(),
                binding_id: "binding".into(),
                native_session_id: "session".into(),
            },
            scope: TokenScope {
                models: None,
                budget_usd_micros: None,
                expires_ms: i64::MAX,
            },
        }
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[tokio::test]
async fn websocket_listener_rejects_unsupported_metered_api_steering_without_replay() {
    let mock = MockUpstream::start().await;
    mock.push(Method::GET,"/responses",Reply::websocket([
        WsStep::Expect,
        WsStep::Send(WsFrame::Text(json!({"type":"response.created","response":{"id":"response-live","model":"gpt-5.4","status":"in_progress","output":[]}}).to_string())),
        WsStep::Hang,
    ]));
    let harness = Harness::new(&mock);
    let token = harness.tokens.mint(Harness::identity());
    let mut handshake = format!("ws://{}/v1/responses", harness.listener.addr())
        .into_client_request()
        .unwrap();
    handshake.headers_mut().insert(
        "authorization",
        format!("Bearer {}", token.secret.as_str()).parse().unwrap(),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(handshake).await.unwrap();
    socket
        .send(Message::Text(
            json!({"type":"response.create","model":"gpt-5.4","input":"hello"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let first = socket.next().await.unwrap().unwrap().into_text().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&first).unwrap()["type"],
        "response.created"
    );
    let steer=json!({"type":"response.steer","previous_response_id":"response-live","input":[{"role":"user","content":"change course"}]}).to_string();
    socket
        .send(Message::Text(steer.clone().into()))
        .await
        .unwrap();
    let rejected = socket.next().await.unwrap().unwrap().into_text().unwrap();
    let rejected: Value = serde_json::from_str(&rejected).unwrap();
    assert_eq!(rejected["type"], "error");
    assert_eq!(rejected["status"], 400);
    let accounting = || harness.store.read(|conn| {
        let mut query = conn.prepare(
            "SELECT requests.status, attempts.status, attempts.http_status FROM requests JOIN attempts ON attempts.request_id=requests.id",
        ).unwrap();
        Ok(query.query_map([], |row| Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<u16>>(2)?,
        ))).unwrap().collect::<Result<Vec<_>, _>>().unwrap())
    });
    // This local error rejects only the control, not the running response.
    let active = accounting().await.unwrap();
    assert!(matches!(active.as_slice(), [(request, attempt, _)] if request == "open" && attempt == "open"), "{active:?}");
    socket.close(None).await.unwrap();
    // Cancellation belongs to the explicit close; socket delivery does not
    // wait for the executor's durable request and attempt settlement.
    let settled = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let states = accounting().await.unwrap();
            if states.iter().all(|(request, attempt, _)| request != "open" && attempt != "open") {
                break states;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.expect("client close must settle the request and attempt");
    assert_eq!(settled, [("cancelled".into(), "cancelled".into(), Some(101))]);
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].ws_received.len(), 1, "unsupported steering never reaches the API socket");
}

async fn codex_socket(harness: &Harness, token: &str) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let mut handshake = format!("ws://{}/v1/responses", harness.listener.addr()).into_client_request().unwrap();
    handshake.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
    tokio_tungstenite::connect_async(handshake).await.unwrap().0
}
/// Next native frame, skipping the gateway heartbeat.
async fn next_frame(socket: &mut tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>) -> Value {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), socket.next()).await.unwrap().unwrap().unwrap();
        let value: Value = serde_json::from_str(&frame.into_text().unwrap()).unwrap();
        if value["type"] != "ping" { return value; }
    }
}

#[tokio::test]
async fn websocket_continuation_after_upstream_close_asks_for_full_replay_and_replay_succeeds() {
    let mock = MockUpstream::start().await;
    let created = |id: &str| WsStep::Send(WsFrame::Text(json!({"type":"response.created","response":{"id":id,"model":"gpt-5.4","status":"in_progress","output":[]}}).to_string()));
    let completed = |id: &str| WsStep::Send(WsFrame::Text(json!({"type":"response.completed","response":{"id":id,"model":"gpt-5.4","status":"completed","output":[],"usage":{"input_tokens":1,"output_tokens":1}}}).to_string()));
    // The upstream ends its socket between turns (#235); store=false chain
    // state lives only on that socket.
    mock.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), completed("one"), WsStep::Cut]));
    mock.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("two"), completed("two"), WsStep::Hang]));
    let harness = Harness::new(&mock);
    let token = harness.tokens.mint(Harness::identity());
    let mut socket = codex_socket(&harness, token.secret.as_str()).await;
    let first = json!({"type":"response.create","model":"gpt-5.4","input":[{"role":"user","content":"hello"}]});
    socket.send(Message::Text(first.to_string().into())).await.unwrap();
    assert_eq!(next_frame(&mut socket).await["type"], "response.created");
    assert_eq!(next_frame(&mut socket).await["type"], "response.completed");
    mock.wait_end(0).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let output = json!({"type":"function_call_output","call_id":"call-1","output":"result"});
    let mut delta = first.clone();
    delta["previous_response_id"] = json!("one");
    delta["input"] = json!([output.clone()]);
    socket.send(Message::Text(delta.to_string().into())).await.unwrap();
    let error = next_frame(&mut socket).await;
    assert_eq!(error["type"], "error", "{error}");
    assert_eq!(error["error"]["code"], "previous_response_not_found", "the client's stale-chain recovery must fire: {error}");
    assert_eq!(error["error"]["param"], "previous_response_id");
    // The client answers as OpenAI documents: the same turn, full input, no id.
    let mut replay = first.clone();
    replay["input"] = json!([{"role":"user","content":"hello"}, {"type":"function_call","call_id":"call-1","name":"inspect","arguments":"{}"}, output]);
    socket.send(Message::Text(replay.to_string().into())).await.unwrap();
    assert_eq!(next_frame(&mut socket).await["response"]["id"], "two");
    assert_eq!(next_frame(&mut socket).await["type"], "response.completed");
    // A reconnecting client that still holds the old id gets the same signal.
    let mut reconnected = codex_socket(&harness, token.secret.as_str()).await;
    delta["previous_response_id"] = json!("two");
    reconnected.send(Message::Text(delta.to_string().into())).await.unwrap();
    assert_eq!(next_frame(&mut reconnected).await["error"]["code"], "previous_response_not_found");
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 2, "no continuation is written into a dead or foreign socket");
    assert_eq!(recorded[0].ws_received.len(), 1);
    let WsFrame::Text(replayed) = &recorded[1].ws_received[0] else { panic!("native JSON create") };
    assert_eq!(serde_json::from_str::<Value>(replayed).unwrap(), replay, "the full replay is forwarded unchanged");
    let conn = rusqlite::Connection::open(harness.store.path()).unwrap();
    let rows: Vec<(String, Option<String>, Option<String>)> = conn
        .prepare("SELECT status,error_class,failure_json FROM attempts ORDER BY started_ms,n").unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap()
        .collect::<Result<_, _>>().unwrap();
    assert_eq!(rows.len(), 3, "the reconnected stale id never reaches an attempt");
    assert_eq!(rows[0].0, "succeeded");
    assert_eq!(rows[1].0, "failed_before_delivery");
    assert_eq!(rows[1].1.as_deref(), Some(r#"{"class":"unsupported"}"#), "a lost chain never cools the account down");
    assert!(rows[1].2.as_deref().is_some_and(|failure| failure.contains(r#""phase":"transport""#)), "upstream close evidence is kept: {:?}", rows[1].2);
    assert_eq!(rows[2].0, "succeeded");
    harness.cancel.cancel();
}

#[tokio::test]
async fn listener_models_uses_catalog_without_upstream_and_exhaustion_has_retry_after() {
    let mock = MockUpstream::start().await;
    let harness = Harness::new(&mock);
    let token = harness.tokens.mint(Harness::identity());
    let client = reqwest::Client::new();
    let models = client
        .get(format!("http://{}/v1/models", harness.listener.addr()))
        .bearer_auth(token.secret.as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(models.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&models.bytes().await.unwrap()).unwrap();
    assert!(
        body["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|model| model["id"] == "gpt-5.4")
    );
    assert!(mock.requests().is_empty());
    mock.repeat(
        Method::POST,
        "/responses",
        Reply::json(
            StatusCode::TOO_MANY_REQUESTS,
            &json!({"error":{"code":"insufficient_quota"}}),
        ),
    );
    let response = client
        .post(format!("http://{}/v1/responses", harness.listener.addr()))
        .bearer_auth(token.secret.as_str())
        .json(&json!({"model":"gpt-5.4","input":"hello","stream":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers().get("retry-after").unwrap(), "1");
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(body["error"]["code"], "usage_limit_reached");
}

#[tokio::test]
async fn listener_capability_revocation_closes_live_upstream_within_two_seconds() {
    let mock = MockUpstream::start().await;
    mock.push(Method::GET,"/responses",Reply::websocket([
        WsStep::Expect,
        WsStep::Send(WsFrame::Text(json!({"type":"response.created","response":{"id":"live","model":"gpt-5.4","status":"in_progress","output":[]}}).to_string())),
        WsStep::Hang,
    ]));
    let harness = Harness::new(&mock);
    let token = harness.tokens.mint(Harness::identity());
    let mut handshake = format!("ws://{}/v1/responses", harness.listener.addr())
        .into_client_request()
        .unwrap();
    handshake.headers_mut().insert(
        "authorization",
        format!("Bearer {}", token.secret.as_str()).parse().unwrap(),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(handshake).await.unwrap();
    socket
        .send(Message::Text(
            json!({"type":"response.create","model":"gpt-5.4","input":"hello"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let _ = socket.next().await.unwrap().unwrap();
    let connection = mock.requests()[0].connection;
    let at = tokio::time::Instant::now();
    harness.tokens.revoke(&token.id);
    let closed = tokio::time::timeout(
        Duration::from_secs(2),
        mock.server().wait_connection_closed(connection),
    )
    .await
    .unwrap();
    assert!(closed.duration_since(at) <= Duration::from_secs(2));
}

#[tokio::test]
async fn listener_midstream_cut_preserves_prefix_once_and_emits_one_native_terminal() {
    let mock = MockUpstream::start().await;
    let prefix = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({"type":"response.created","response":{"id":"live","model":"gpt-5.4","status":"in_progress","output":[]}}),
        json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"delta":"unique-prefix"})
    );
    mock.push(
        Method::POST,
        "/responses",
        Reply::chunked(
            "text/event-stream",
            [axum::body::Bytes::from(prefix.clone())],
        )
        .cut_after(1),
    );
    let harness = Harness::new(&mock);
    let token = harness.tokens.mint(Harness::identity());
    let response = reqwest::Client::new()
        .post(format!("http://{}/v1/responses", harness.listener.addr()))
        .bearer_auth(token.secret.as_str())
        .json(&json!({"model":"gpt-5.4","input":"hello","stream":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.bytes().await.unwrap();
    assert_eq!(&bytes[..prefix.len()], prefix.as_bytes());
    let suffix = std::str::from_utf8(&bytes[prefix.len()..]).unwrap();
    let frames: Vec<Value> = suffix
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["type"], "error");
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn upstream_response_id_joins_listener_ledger_and_persisted_timeline() {
    use noli_core::{BindingId, CommandId, Core, DecidedEvent, ObservedEvent, ThreadId};
    use noli_protocol::{Agent, AgentEvent, NativeSessionId, ResumeHandle};
    use noli_ui_api::{ThreadSettings, TimelineBody, Workspace, WorkspaceKind};

    let mock = MockUpstream::start().await;
    let completed = json!({"type":"response.completed","response":{
        "id":"resp-timeline-join", "model":"gpt-5.4", "status":"completed",
        "output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Answer"}]}],
        "usage":{"input_tokens":12,"output_tokens":4,"input_tokens_details":{"cached_tokens":0}}
    }});
    mock.push(Method::GET, "/responses", Reply::websocket([
        WsStep::Expect,
        WsStep::Send(WsFrame::Text(json!({"type":"response.created","response":{"id":"resp-timeline-join","model":"gpt-5.4","status":"in_progress","output":[]}}).to_string())),
        WsStep::Send(WsFrame::Text(completed.to_string())),
    ]));
    let harness = Harness::new(&mock);
    let token = harness.tokens.mint(Harness::identity());
    let mut handshake = format!("ws://{}/v1/responses", harness.listener.addr())
        .into_client_request()
        .unwrap();
    handshake.headers_mut().insert(
        "authorization",
        format!("Bearer {}", token.secret.as_str()).parse().unwrap(),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(handshake).await.unwrap();
    socket
        .send(Message::Text(
            json!({"type":"response.create","model":"gpt-5.4","input":"hello"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let created = socket.next().await.unwrap().unwrap().into_text().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&created).unwrap()["type"],
        "response.created"
    );
    let frame = socket.next().await.unwrap().unwrap().into_text().unwrap();
    let delivered: Value = serde_json::from_str(&frame).unwrap();
    assert_eq!(delivered["type"], "response.completed", "{delivered}");
    let response_id = delivered["response"]["id"].as_str().unwrap();
    let entry = omp_translate::entry(&json!({"id":"assistant-entry","type":"message","message":{
        "role":"assistant","provider":"noli-codex","model":"gpt-5.4",
        "responseId":response_id, "content":[{"type":"text","text":"Answer"}], "stopReason":"stop"
    }}))
    .unwrap();

    let core = Core::open_in_memory().unwrap();
    let thread = ThreadId::new("thread");
    let binding = BindingId::new("binding");
    core.apply(
        Some(&thread),
        &CommandId::generate(),
        vec![DecidedEvent::ThreadCreated {
            project_id: None,
            title: "Response join".into(),
            workspace: Workspace {
                kind: WorkspaceKind::Temporary,
                path: harness._dir.path().display().to_string(),
                branch: None,
                base: None,
            },
            settings: ThreadSettings {
                approval: noli_ui_api::ApprovalMode::AgentDefault,
                model: None,
                thinking: None,
                profile: None,
                auto_compaction: None,
                extended_context: None,
                prewalk: None,
            },
        }],
        vec![],
    )
    .unwrap();
    core.decide(
        &thread,
        &[DecidedEvent::BindingActivated {
            binding_id: binding.clone(),
            session: NativeSessionId::new("session"),
            handle: ResumeHandle(json!({})),
            parent: None,
            branched_from: None,
        }],
    )
    .unwrap();
    let agent = noli_adapter_fake::FakeAgent::new();
    let mut events = agent.events();
    agent.push_event(AgentEvent::HistoryAppended { entry });
    core.record_observed(
        &thread,
        &[ObservedEvent {
            binding_id: binding,
            generation: None,
            event: events.next().await.unwrap(),
        }],
    )
    .unwrap();
    let before = core.snapshot(&thread).unwrap().1;
    core.rebuild_projections().unwrap();
    let after = core.snapshot(&thread).unwrap().1;
    assert_eq!(before, after);
    let TimelineBody::Assistant {
        response_id: Some(timeline_id),
        ..
    } = &after[0].body
    else {
        panic!("assistant response identity");
    };
    assert_eq!(timeline_id, response_id);
    let ledger_id: String = harness
        .store
        .write(|conn| {
            conn.query_row(
                "SELECT upstream_response_id FROM attempts WHERE status='succeeded'",
                [],
                |row| row.get(0),
            )
            .map_err(|_| noli_gateway::StoreError::Corrupt("response identity fixture".into()))
        })
        .await
        .unwrap();
    assert_eq!(&ledger_id, timeline_id);
    let reader = noli_gateway::ledger::aggregate::UsageReader::new(
        harness.store.clone(),
        MachineId::new("local"),
    );
    let usage = reader
        .messages(thread.to_string(), vec![timeline_id.clone()])
        .unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(&usage[0].0, timeline_id);
    assert_eq!(usage[0].2.input.value, 12);
    assert!(
        reader
            .messages("different-thread".into(), vec![timeline_id.clone()])
            .unwrap()
            .is_empty()
    );
}

fn affinity_upstream(mock: &MockUpstream) {
    let created = json!({"type":"response.created","response":{
        "id":"affinity-response","model":"gpt-5.4","status":"in_progress","output":[]
    }});
    let completed = json!({"type":"response.completed","response":{
        "id":"affinity-response","model":"gpt-5.4","status":"completed","output":[]
    }});
    mock.repeat(
        Method::POST,
        "/responses",
        Reply::chunked(
            "text/event-stream",
            [axum::body::Bytes::from(format!(
                "data: {created}\n\ndata: {completed}\n\n"
            ))],
        ),
    );
    mock.repeat(
        Method::GET,
        "/responses",
        Reply::websocket([
            WsStep::Expect,
            WsStep::Send(WsFrame::Text(created.to_string())),
            WsStep::Send(WsFrame::Text(completed.to_string())),
        ]),
    );
}

impl Harness {
    async fn affinity_turn(&self, secret: &str, websocket: bool, hint: Option<&str>) {
        let mut input = json!({"model":"gpt-5.4","input":"hello","stream":true});
        if websocket {
            input["type"] = json!("response.create");
            let mut handshake = format!("ws://{}/v1/responses", self.listener.addr())
                .into_client_request()
                .unwrap();
            handshake
                .headers_mut()
                .insert("authorization", format!("Bearer {secret}").parse().unwrap());
            if let Some(hint) = hint {
                handshake
                    .headers_mut()
                    .insert("x-subagent-id", hint.parse().unwrap());
                handshake
                    .headers_mut()
                    .insert("x-session-id", hint.parse().unwrap());
            }
            let (mut socket, _) = tokio_tungstenite::connect_async(handshake).await.unwrap();
            socket
                .send(Message::Text(input.to_string().into()))
                .await
                .unwrap();
            for expected in ["response.created", "response.completed"] {
                let frame = tokio::time::timeout(Duration::from_secs(5), socket.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap()
                    .into_text()
                    .unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&frame).unwrap()["type"],
                    expected
                );
            }
            socket.close(None).await.unwrap();
        } else {
            let mut request = reqwest::Client::new()
                .post(format!("http://{}/v1/responses", self.listener.addr()))
                .bearer_auth(secret)
                .json(&input);
            if let Some(hint) = hint {
                request = request
                    .header("x-subagent-id", hint)
                    .header("x-session-id", hint);
            }
            let response = request.send().await.unwrap();
            let status = response.status();
            let text = response.text().await.unwrap();
            assert_eq!(status, StatusCode::OK, "{text}");
            assert!(text.contains("response.completed"));
        }
    }

    async fn affinity_accounts(&self, count: usize) -> Vec<String> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let rows = self
                    .store
                    .write(|conn| {
                        let mut query = conn.prepare(
                        "SELECT account_id FROM attempts WHERE status='succeeded' ORDER BY rowid"
                    ).unwrap();
                        Ok(query
                            .query_map([], |row| row.get::<_, String>(0))
                            .unwrap()
                            .collect::<Result<Vec<_>, _>>()
                            .unwrap())
                    })
                    .await
                    .unwrap();
                if rows.len() == count {
                    return rows;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn managed_affinity_http_and_websocket_follow_conversation_toggle() {
    for websocket in [false, true] {
        for enabled in [false, true] {
            let mock = MockUpstream::start().await;
            affinity_upstream(&mock);
            let harness = Harness::with_policy(
                &mock,
                Some(RoutingPolicy {
                    schedule: ScheduleMode::TakeTurns,
                    keep_conversations_together: enabled,
                    ..Default::default()
                }),
            );
            let root = harness.tokens.start_session(Harness::identity(), None)
                .unwrap();
            harness
                .affinity_turn(&root.token().secret, websocket, None)
                .await;
            let first = harness.affinity_accounts(1).await;
            // Renewal changes the capability, not its authenticated conversation.
            let renewed = harness.tokens.start_session(Harness::identity(), None)
                .unwrap();
            harness
                .affinity_turn(&renewed.token().secret, websocket, Some("forged-session"))
                .await;
            let second = harness.affinity_accounts(2).await;
            assert_eq!(
                second[0] == second[1],
                enabled,
                "websocket={websocket}, enabled={enabled}"
            );
            harness
                .affinity_turn(&root.token().secret, websocket, None)
                .await;
            let third = harness.affinity_accounts(3).await;
            assert_eq!(first[0], third[2]);
        }
    }
}

#[tokio::test]
async fn managed_affinity_subagents_follow_conversation_toggle() {
    for enabled in [false, true] {
        let mock = MockUpstream::start().await;
        affinity_upstream(&mock);
        let harness = Harness::with_policy(
            &mock,
            Some(RoutingPolicy {
                schedule: ScheduleMode::TakeTurns,
                keep_conversations_together: enabled,
                ..Default::default()
            }),
        );
        let root = harness.tokens.start_session(Harness::identity(), None)
            .unwrap();
        harness
            .affinity_turn(&root.token().secret, false, None)
            .await;
        harness.affinity_accounts(1).await;
        // Children share the root capability, not an authenticated child ID.
        // Their hints must not change the conversation's account choice.
        harness
            .affinity_turn(&root.token().secret, true, Some("child-one"))
            .await;
        let child = harness.affinity_accounts(2).await;
        assert_eq!(child[0] == child[1], enabled);
        let mut other = Harness::identity();
        other.kind = CallerKind::ManagedSession {
            thread_id: "other-thread".into(),
            binding_id: "other-binding".into(),
            native_session_id: "session".into(),
        };
        let other = harness.tokens.start_session(other, None).unwrap();
        harness
            .affinity_turn(&other.token().secret, false, Some("child-one"))
            .await;
        let separate = harness.affinity_accounts(3).await;
        assert_eq!(separate[0] == separate[2], !enabled);
        harness
            .affinity_turn(&root.token().secret, false, Some("other-thread"))
            .await;
        let root_again = harness.affinity_accounts(4).await;
        assert_eq!(root_again[0] == root_again[3], enabled);
    }
}

#[tokio::test]
#[ignore = "requires Bun and explicit SDK18.8.9 NOLI_OMP_SDK_ROOT; synthetic loopback only"]
async fn actual_sdk_delta_steering_incomplete_successor_and_stripped_tool_output() {
    use tokio::io::AsyncWriteExt;
    for (lite, terminal_output) in [(false, true), (true, true), (false, false), (true, false)] {
    let mock = MockUpstream::start().await;
    let created = |id| WsStep::Send(WsFrame::Text(json!({"type":"response.created","sequence_number":0,"response":{"id":id,"model":"gpt-5.4","status":"in_progress","output":[]}}).to_string()));
    let text_steps = |id: &str, text: &str, steered: bool| {
        let item = json!({"type":"message","id":format!("msg-{id}"),"role":"assistant","status":"completed","content":[{"type":"output_text","text":text,"annotations":[]}]});
        let mut output = vec![item.clone()];
        if id == "resp-one" { output.insert(0, json!({"type":"reasoning","id":"reasoning-one","encrypted_content":"synthetic-observed-cipher","summary":[{"type":"summary_text","text":"Synthetic reasoning"}]})); }
        let mut response = json!({"id":id,"model":"gpt-5.4","status":if steered { "incomplete" } else { "completed" },"output":output,"usage":{"input_tokens":1,"output_tokens":1}});
        if steered { response["incomplete_details"] = json!({"reason":"steered"}); }
        let mut events = Vec::new();
        if id == "resp-one" {
            events.push(WsStep::Send(WsFrame::Text(json!({"type":"response.output_item.added","sequence_number":1,"output_index":1,"item":{"type":"reasoning","id":"reasoning-one","summary":[]}}).to_string())));
            events.push(WsStep::Send(WsFrame::Text(json!({"type":"response.output_item.done","sequence_number":2,"output_index":1,"item":output[0]}).to_string())));
        }
        events.extend([
            WsStep::Send(WsFrame::Text(json!({"type":"response.output_item.added","sequence_number":3,"output_index":0,"item":{"type":"message","id":format!("msg-{id}"),"role":"assistant","status":"in_progress","content":[]}}).to_string())),
            WsStep::Send(WsFrame::Text(json!({"type":"response.content_part.added","sequence_number":4,"output_index":0,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}).to_string())),
            WsStep::Send(WsFrame::Text(json!({"type":"response.output_text.delta","sequence_number":5,"output_index":0,"content_index":0,"delta":text}).to_string())),
            WsStep::Send(WsFrame::Text(json!({"type":"response.output_item.done","sequence_number":6,"output_index":0,"item":item}).to_string())),
            WsStep::Send(WsFrame::Text(json!({"type":if steered { "response.incomplete" } else { "response.completed" },"sequence_number":7,"response":response}).to_string())),
        ]);
        events
    };
    let accepted = |id: &str| WsStep::Send(WsFrame::Text(json!({"type":"response.steer.accepted","steer":{"id":format!("steer-{id}"),"previous_response_id":id}}).to_string()));
    let mut steps = vec![WsStep::Expect, created("resp-one")];
    steps.extend(text_steps("resp-one", "FIRST_COMPLETE", false));
    steps.extend([WsStep::Expect, created("resp-delta"), WsStep::Expect, accepted("resp-delta")]);
    steps.extend(text_steps("resp-delta", "DELTA_STEER_STOP", true));
    // The server starts this successor itself; neither SDK nor gateway sends
    // another response.create for the native incomplete/steered handoff.
    steps.push(created("resp-successor"));
    steps.extend(text_steps("resp-successor", "STEER_SUCCESSOR_OK", false));
    steps.extend([WsStep::Expect, created("resp-tool"), WsStep::Expect, accepted("resp-tool")]);
    let tool = json!({"type":"function_call","id":"fc-inspect","call_id":"call-inspect","name":"inspect","arguments":"{}","status":"completed"});
    let mut tool_terminal = json!({"type":"response.completed","sequence_number":5,"response":{"id":"resp-tool","model":"gpt-5.4","status":"completed","output":[tool.clone()],"usage":{"input_tokens":1,"output_tokens":1}}});
    if !terminal_output { tool_terminal["response"].as_object_mut().unwrap().remove("output"); }
    steps.extend([
        WsStep::Send(WsFrame::Text(json!({"type":"response.output_item.added","sequence_number":1,"output_index":0,"item":{"type":"function_call","id":"fc-inspect","call_id":"call-inspect","name":"inspect","arguments":"","status":"in_progress"}}).to_string())),
        WsStep::Send(WsFrame::Text(json!({"type":"response.function_call_arguments.delta","sequence_number":2,"output_index":0,"delta":"{}"}).to_string())),
        WsStep::Send(WsFrame::Text(json!({"type":"response.function_call_arguments.done","sequence_number":3,"output_index":0,"arguments":"{}"}).to_string())),
        WsStep::Send(WsFrame::Text(json!({"type":"response.output_item.done","sequence_number":4,"output_index":0,"item":tool.clone()}).to_string())),
        WsStep::Send(WsFrame::Text(tool_terminal.to_string())),
        WsStep::Expect, created("resp-result"),
    ]);
    steps.extend(text_steps("resp-result", "TOOL_CONTINUATION_OK", false));
    steps.push(WsStep::Hang);
    mock.push(Method::GET, "/responses", Reply::websocket(steps));
    let mut reopened = vec![WsStep::Expect, created("resp-reopened")];
    reopened.extend(text_steps("resp-reopened", "REOPENED_HISTORY_OK", false));
    reopened.push(WsStep::Hang);
    mock.push(Method::GET, "/responses", Reply::websocket(reopened));
    let harness = Harness::new(&mock);
    let token = harness.tokens.mint(Harness::identity());
    let home = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new("bun")
        .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/gateway_codex_sessions.ts"))
        .arg(std::env::var_os("NOLI_OMP_SDK_ROOT").expect("NOLI_OMP_SDK_ROOT"))
        .current_dir(home.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
        .kill_on_drop(true).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(serde_json::to_vec(&json!({"home":home.path(),"base_url":format!("http://{}/codex", harness.listener.addr()),"token":token.secret.as_str(),"lite":lite})).unwrap().as_slice()).await.unwrap();
    drop(stdin);
    let output = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output()).await.unwrap().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result, json!({"sdk":"18.8.9","client_connections":2,"accepted_steers":2,"denied_external_egress":2,"responses":6,"full_history_reconnect":true}));
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 2, "five responses retain the first socket; full history reopens another");
    let frames: Vec<Value> = recorded[0].ws_received.iter().map(|frame| {
        let WsFrame::Text(text) = frame else { panic!("native JSON text frame"); };
        serde_json::from_str(text).unwrap()
    }).collect();
    assert_eq!(frames.iter().map(|value| value["type"].as_str().unwrap()).collect::<Vec<_>>(), ["response.create", "response.create", "response.steer", "response.create", "response.steer", "response.create"]);
    assert_eq!(frames[1]["previous_response_id"], "resp-one");
    assert_eq!(frames[3]["previous_response_id"], "resp-successor");
    assert_eq!(frames[5]["previous_response_id"], "resp-tool");
    let input = frames[5]["input"].as_array().unwrap();
    assert_eq!(input.len(), 1, "SDK stripped accepted steering before sending the tool result");
    assert_eq!(input[0]["type"], "function_call_output");
    assert_eq!(input[0]["call_id"], "call-inspect");
    let WsFrame::Text(reopened) = &recorded[1].ws_received[0] else { panic!("reopened JSON frame") };
    let reopened: Value = serde_json::from_str(reopened).unwrap();
    assert!(reopened.get("previous_response_id").is_none(), "full history has no socket delta id");
    assert!(reopened["input"].as_array().unwrap().iter().any(|item| item["encrypted_content"] == "synthetic-observed-cipher"));
    assert_eq!(harness.affinity_accounts(6).await, vec!["account"; 6]);
    harness.cancel.cancel();
    }
}

#[tokio::test]
#[ignore = "requires Bun and explicit SDK18.8.9 NOLI_OMP_SDK_ROOT; synthetic loopback only"]
async fn actual_sdk_native_lane_refusal_settles_claim_and_disables_live_steering() {
    use tokio::io::AsyncWriteExt;
    let mock = MockUpstream::start().await;
    let created = |id| WsStep::Send(WsFrame::Text(json!({"type":"response.created","sequence_number":0,"response":{"id":id,"model":"gpt-5.4","status":"in_progress","output":[]}}).to_string()));
    mock.push(Method::GET, "/responses", Reply::websocket([
        WsStep::Expect, created("resp-refused"),
        WsStep::Send(WsFrame::Text(json!({"type":"response.output_item.added","sequence_number":1,"output_index":0,"item":{"type":"message","id":"msg-refused","role":"assistant","status":"in_progress","content":[]}}).to_string())),
        WsStep::Send(WsFrame::Text(json!({"type":"response.content_part.added","sequence_number":2,"output_index":0,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}).to_string())),
        WsStep::Send(WsFrame::Text(json!({"type":"response.output_text.delta","sequence_number":3,"output_index":0,"content_index":0,"delta":"PARTIAL_REFUSAL"}).to_string())),
        WsStep::Expect,
        WsStep::Send(WsFrame::Text(json!({"type":"error","code":"unsupported_native_inflight_message","message":"private provider detail","headers":{"authorization":"private"}}).to_string())),
        WsStep::Hang,
    ]));
    let item = json!({"type":"message","id":"msg-recovered","role":"assistant","status":"completed","content":[{"type":"output_text","text":"REFUSAL_RECOVERY_OK","annotations":[]}]});
    mock.push(Method::GET, "/responses", Reply::websocket([
        WsStep::Expect, created("resp-recovered"),
        WsStep::Send(WsFrame::Text(json!({"type":"response.output_item.added","sequence_number":1,"output_index":0,"item":{"type":"message","id":"msg-recovered","role":"assistant","status":"in_progress","content":[]}}).to_string())),
        WsStep::Send(WsFrame::Text(json!({"type":"response.content_part.added","sequence_number":2,"output_index":0,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}).to_string())),
        WsStep::Send(WsFrame::Text(json!({"type":"response.output_text.delta","sequence_number":3,"output_index":0,"content_index":0,"delta":"REFUSAL_RECOVERY_OK"}).to_string())),
        WsStep::Send(WsFrame::Text(json!({"type":"response.output_item.done","sequence_number":4,"output_index":0,"item":item.clone()}).to_string())),
        WsStep::Send(WsFrame::Text(json!({"type":"response.completed","sequence_number":5,"response":{"id":"resp-recovered","model":"gpt-5.4","status":"completed","output":[item],"usage":{"input_tokens":1,"output_tokens":1}}}).to_string())),
        WsStep::Hang,
    ]));
    let harness = Harness::new(&mock);
    let token = harness.tokens.mint(Harness::identity());
    let home = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new("bun")
        .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/gateway_codex_sessions.ts"))
        .arg(std::env::var_os("NOLI_OMP_SDK_ROOT").expect("NOLI_OMP_SDK_ROOT"))
        .current_dir(home.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
        .kill_on_drop(true).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(serde_json::to_vec(&json!({"home":home.path(),"base_url":format!("http://{}/codex", harness.listener.addr()),"token":token.secret.as_str(),"lite":false,"scenario":"steering-refusal"})).unwrap().as_slice()).await.unwrap();
    drop(stdin);
    let output = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output()).await.unwrap().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result, json!({"sdk":"18.8.9","client_connections":2,"rejected_steers":1,"accepted_steers":0,"denied_external_egress":2,"refused_claim_settled":true,"subsequent_live_steering_disabled":true}));
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].ws_received.len(), 2, "one create and one refused steer");
    assert_eq!(recorded[1].ws_received.len(), 1, "the next turn sends history without live steering");
    let WsFrame::Text(recovered) = &recorded[1].ws_received[0] else { panic!("native JSON create"); };
    let recovered: Value = serde_json::from_str(recovered).unwrap();
    assert!(recovered.get("previous_response_id").is_none(), "refused steering retires the old chain");
    assert_eq!(recovered["input"].as_array().unwrap().iter().filter(|item| item["role"] == "user").count(), 2, "rejected input is ordinary history exactly once");
    let conn = rusqlite::Connection::open(harness.store.path()).unwrap();
    let rows: Vec<(String, Option<u16>)> = conn.prepare("SELECT status,http_status FROM attempts ORDER BY started_ms,n").unwrap()
        .query_map([], |row| Ok((row.get(0)?,row.get(1)?))).unwrap().collect::<Result<_,_>>().unwrap();
    assert_eq!(rows, [("failed_after_delivery".into(),Some(101)),("succeeded".into(),Some(101))]);
    harness.cancel.cancel();
}


#[tokio::test]
#[ignore = "requires Bun and explicit SDK18.8.9 NOLI_OMP_SDK_ROOT; synthetic loopback only"]
async fn actual_sdk_preserves_redacted_error_evidence_and_partial_history_without_replay() {
    use tokio::io::AsyncWriteExt;
    let mock = MockUpstream::start().await;
    mock.push(Method::GET, "/responses", Reply::websocket([
        WsStep::Expect,
        WsStep::Send(WsFrame::Text(json!({"type":"response.created","sequence_number":0,"response":{"id":"resp-diagnostic","model":"gpt-5.4","status":"in_progress","output":[]}}).to_string())),
        WsStep::Send(WsFrame::Text(json!({"type":"response.output_item.added","sequence_number":1,"output_index":0,"item":{"type":"message","id":"msg-diagnostic","role":"assistant","status":"in_progress","content":[]}}).to_string())),
        WsStep::Send(WsFrame::Text(json!({"type":"response.content_part.added","sequence_number":2,"output_index":0,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}).to_string())),
        WsStep::Send(WsFrame::Text(json!({"type":"response.output_text.delta","sequence_number":3,"output_index":0,"content_index":0,"delta":"PARTIAL_DIAGNOSTIC"}).to_string())),
        WsStep::Send(WsFrame::Text(json!({"type":"response.failed","sequence_number":4,"response":{"id":"resp-diagnostic","status":"failed","error":{"code":"invalid_value","type":"PRIVATE_CANARY_TYPE","message":"PRIVATE_CANARY_PROMPT","headers":{"authorization":"PRIVATE_CANARY_TOKEN"}}}}).to_string())),
        WsStep::Hang,
    ]));
    let harness = Harness::new(&mock);
    let token = harness.tokens.mint(Harness::identity());
    let home = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new("bun")
        .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/gateway_codex_sessions.ts"))
        .arg(std::env::var_os("NOLI_OMP_SDK_ROOT").expect("NOLI_OMP_SDK_ROOT"))
        .current_dir(home.path()).env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default()).env("HOME", home.path())
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
        .kill_on_drop(true).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(serde_json::to_vec(&json!({"home":home.path(),"base_url":format!("http://{}/codex",harness.listener.addr()),"token":token.secret.as_str(),"lite":false,"scenario":"diagnostic"})).unwrap().as_slice()).await.unwrap();
    drop(stdin);
    let output = tokio::time::timeout(Duration::from_secs(30),child.wait_with_output()).await.unwrap().unwrap();
    assert!(output.status.success(),"{}",String::from_utf8_lossy(&output.stderr));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["client_connections"],1);
    assert_eq!(result["partial_history_retained"],true);
    println!("Native diagnostic consumer: {result}");
    mock.wait_end(0).await;
    assert_eq!(mock.requests().len(),1);
    let conn = rusqlite::Connection::open(harness.store.path()).unwrap();
    let (status,http,failure):(String,u16,String)=conn.query_row("SELECT status,http_status,failure_json FROM attempts",[],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).unwrap();
    assert_eq!(status,"failed_after_delivery");
    assert_eq!(http,101);
    assert!(!failure.contains("PRIVATE_CANARY"));
    let failure: Value = serde_json::from_str(&failure).unwrap();
    assert_eq!(failure["diagnostic"]["status_source"],"inferred");
    assert_eq!(failure["diagnostic"]["code"],"invalid_value");
    assert_eq!(failure["diagnostic"]["event"],"response_failed");
    harness.cancel.cancel();
}

#[tokio::test]
#[ignore = "requires Bun and explicit SDK18.8.9 NOLI_OMP_SDK_ROOT; synthetic loopback only"]
async fn actual_sdk_replays_full_history_in_the_same_turn_when_upstream_closes_between_turns() {
    use tokio::io::AsyncWriteExt;
    let mock = MockUpstream::start().await;
    let answer = |id: &str, text: &str| {
        let item = json!({"type":"message","id":format!("msg-{id}"),"role":"assistant","status":"completed","content":[{"type":"output_text","text":text,"annotations":[]}]});
        [
            json!({"type":"response.created","sequence_number":0,"response":{"id":id,"model":"gpt-5.4","status":"in_progress","output":[]}}),
            json!({"type":"response.output_item.added","sequence_number":1,"output_index":0,"item":{"type":"message","id":format!("msg-{id}"),"role":"assistant","status":"in_progress","content":[]}}),
            json!({"type":"response.content_part.added","sequence_number":2,"output_index":0,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}),
            json!({"type":"response.output_text.delta","sequence_number":3,"output_index":0,"content_index":0,"delta":text}),
            json!({"type":"response.output_item.done","sequence_number":4,"output_index":0,"item":item.clone()}),
            json!({"type":"response.completed","sequence_number":5,"response":{"id":id,"model":"gpt-5.4","status":"completed","output":[item],"usage":{"input_tokens":1,"output_tokens":1}}}),
        ].map(|frame| WsStep::Send(WsFrame::Text(frame.to_string())))
    };
    let mut first = vec![WsStep::Expect];
    first.extend(answer("resp-one", "FIRST_COMPLETE"));
    first.push(WsStep::Cut);
    mock.push(Method::GET, "/responses", Reply::websocket(first));
    let mut replay = vec![WsStep::Expect];
    replay.extend(answer("resp-replay", "REPLAY_COMPLETE"));
    replay.push(WsStep::Hang);
    mock.push(Method::GET, "/responses", Reply::websocket(replay));
    let harness = Harness::new(&mock);
    let token = harness.tokens.mint(Harness::identity());
    let home = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new("bun")
        .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/gateway_codex_sessions.ts"))
        .arg(std::env::var_os("NOLI_OMP_SDK_ROOT").expect("NOLI_OMP_SDK_ROOT"))
        .current_dir(home.path()).env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default()).env("HOME", home.path())
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
        .kill_on_drop(true).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(serde_json::to_vec(&json!({"home":home.path(),"base_url":format!("http://{}/codex",harness.listener.addr()),"token":token.secret.as_str(),"lite":false,"scenario":"upstream-close"})).unwrap().as_slice()).await.unwrap();
    drop(stdin);
    let output = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output()).await.unwrap().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result, json!({"sdk":"18.8.9","client_connections":1,"denied_external_egress":2,"stale_chain_recovered":true}));
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 2, "the replay opens a fresh upstream socket");
    assert_eq!(recorded[0].ws_received.len(), 1);
    let WsFrame::Text(replayed) = &recorded[1].ws_received[0] else { panic!("native JSON create") };
    let replayed: Value = serde_json::from_str(replayed).unwrap();
    assert!(replayed.get("previous_response_id").is_none(), "the SDK resent full input");
    let input = replayed["input"].to_string();
    for expected in ["first synthetic turn", "FIRST_COMPLETE", "turn after upstream close"] {
        assert!(input.contains(expected), "full history carries {expected}: {input}");
    }
    let conn = rusqlite::Connection::open(harness.store.path()).unwrap();
    let statuses: Vec<String> = conn.prepare("SELECT status FROM attempts ORDER BY started_ms,n").unwrap()
        .query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(statuses, ["succeeded", "failed_before_delivery", "succeeded"]);
    harness.cancel.cancel();
}
