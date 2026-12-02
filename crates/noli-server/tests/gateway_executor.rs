//! Protocol-neutral listener/executor invariants use a metered Responses endpoint.
//! Subscription process, history and quota coverage is in anthropic_managed_parity.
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
            .unwrap(),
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


#[cfg(unix)]
mod native_execution {
    use super::*;
    use std::{collections::HashMap, path::PathBuf, sync::atomic::{AtomicU8, Ordering}};
    use noli_gateway::{CredentialVault, OAuthTokenSet, SecretMaterial, VaultError};
    use noli_gateway::auth::{RejectionCheck, refresh::CredentialGeneration};
    use noli_gateway::canonical::{StreamEvent, WireProtocol};
    use noli_gateway::exec::{ClientChunk, ClientOperation, ClientRequest, ClientTransport, Executor};
    use noli_gateway::provider::{ProviderError, ProviderFamily, native_cli::{NativeAdapter, NativeClientHost, NativeRuntime, NativeRuntimeResolver, RequestContext, RequestPurpose}};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    #[derive(Default)]
    struct Vault(parking_lot::Mutex<HashMap<SecretRef, SecretMaterial>>, CredentialGeneration);
    #[async_trait]
    impl CredentialVault for Vault {
        async fn get(&self, key: &SecretRef) -> Result<Option<SecretMaterial>, VaultError> { Ok(self.0.lock().get(key).cloned()) }
        async fn snapshot(&self, key: &SecretRef) -> Result<Option<(SecretMaterial, Option<CredentialGeneration>)>, VaultError> { Ok(self.0.lock().get(key).cloned().map(|value| (value, Some(self.1)))) }
        fn cached_generation(&self, key: &SecretRef) -> Option<CredentialGeneration> { self.0.lock().contains_key(key).then_some(self.1) }
        async fn put(&self, key: &SecretRef, value: &SecretMaterial) -> Result<(), VaultError> { self.0.lock().insert(key.clone(), value.clone()); Ok(()) }
        async fn put_if(&self, key: &SecretRef, value: &SecretMaterial, valid: RejectionCheck) -> Result<bool, VaultError> { if !valid() { return Ok(false); } self.put(key, value).await?; Ok(true) }
        async fn delete(&self, key: &SecretRef) -> Result<(), VaultError> { self.0.lock().remove(key); Ok(()) }
    }
    struct NativeAccess { generation: CredentialGeneration, failure: Arc<AtomicU8> }
    #[async_trait]
    impl AccessProvider for NativeAccess {
        async fn access(&self, id: &AccountId) -> Result<AccessGrant, AuthError> {
            match self.failure.load(Ordering::Acquire) {
                2 => return Err(AuthError::AwaitingRefresh(id.clone())),
                3 => return Err(AuthError::NeedsSignIn(id.clone())),
                _ => {},
            }
            Ok(AccessGrant { generation:self.generation, scopes:Default::default(), header:AuthHeader::Bearer("synthetic".to_owned().into()), expires_ms:Some(i64::MAX) })
        }
        fn invalidate(&self, _: &AccountId) {}
        fn current_generation(&self, _: &AccountId) -> Option<CredentialGeneration> { Some(self.generation) }
    }
    struct Runtime { path: PathBuf, failure: Arc<AtomicU8> }
    #[async_trait]
    impl NativeRuntimeResolver for Runtime {
        async fn resolve(&self, _: ProviderFamily, cancel: &CancellationToken) -> Result<NativeRuntime, ProviderError> {
            if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
            if self.failure.load(Ordering::Acquire) == 1 { return Err(ProviderError::Unsupported("synthetic installation unavailable".into())); }
            Ok(NativeRuntime { runtime:self.path.clone(), executable:self.path.clone(), sdk_module:None, retention:None })
        }
        async fn verify(&self, _: ProviderFamily, pinned: &NativeRuntime, cancel: &CancellationToken) -> Result<(), ProviderError> {
            if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
            if pinned.runtime != self.path || pinned.executable != self.path || pinned.sdk_module.is_some()
                || !tokio::fs::metadata(&self.path).await.is_ok_and(|metadata| metadata.is_file()) {
                return Err(ProviderError::Unsupported("synthetic pinned installation unavailable".into()));
            }
            Ok(())
        }
    }
    struct NativeRoutes;
    impl Router for NativeRoutes {
        fn plan(&self, request: &RouteRequest<'_>) -> Result<Vec<RouteCandidate>, RouteError> {
            if !request.tried.is_empty() { return Err(RouteError::PoolExhausted { reason:noli_gateway::canonical::PoolExhaustionReason::BusyOrCooling, next_available_ms:Some(request.now_ms + 10) }); }
            Ok(vec![RouteCandidate { account:AccountId::new("native"), requested_model:request.model.into(), upstream_model:request.model.into(), channel:Channel::Subscription, reason:ReasonCode::ColdPick(ScheduleMode::Balanced) }])
        }
        fn admit(&self, candidate: &RouteCandidate) -> Result<ConcurrencyPermit, Busy> { Ok(ConcurrencyPermit::unlimited(candidate.account.clone())) }
        fn observe(&self, _: &RouteCandidate, _: &AttemptObservation) {}
    }
    struct NativeHarness {
        _dir: tempfile::TempDir,
        executor: Arc<GatewayExecutor>,
        host: Arc<NativeClientHost>,
        barrier: tokio::net::TcpListener,
        failure: Arc<AtomicU8>,
    }
    impl NativeHarness {
        async fn new() -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let node = std::env::var_os("NOLI_NATIVE_TEST_NODE").map(PathBuf::from).or_else(|| std::env::var_os("PATH")
                .and_then(|path| std::env::split_paths(&path).map(|entry|entry.join("node")).find(|path|path.is_file())))
                .expect("native executor regressions require Node or NOLI_NATIVE_TEST_NODE");
            let node = std::fs::canonicalize(node).unwrap();
            let barrier = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let script = dir.path().join("executor.mjs");
            std::fs::write(&script, r#"
import readline from 'node:readline';
import net from 'node:net';
const send = value => process.stdout.write(JSON.stringify(value)+'\n');
const pending = new Map();
let turn = 0;
readline.createInterface({input:process.stdin}).on('line', async line => {
 const {id,method,params} = JSON.parse(line);
 if(method==='ackDispatch') { pending.get(id)?.(); pending.delete(id); return; }
 if(method!=='infer') { send({id,result:null}); return; }
 const mode = params.body.input[0].content;
 const ack = new Promise(resolve=>pending.set(id,resolve));
 send({id,event:{type:'input_status',id:params.id,status:'dispatched'}}); await ack;
 if(mode==='cooldown'||mode==='exhausted') {
   send({id,event:{type:'input_status',id:params.id,status:'rejected'}});
   send({id,error:{code:'synthetic_rejection',class:mode==='cooldown'?'quota':'transient',status:mode==='cooldown'?429:503,retryAfterMs:10}}); return;
 }
 const sse = data => send({id,event:{type:'sse',id:params.id,data:'event: '+data.type+'\ndata: '+JSON.stringify(data)+'\n\n'}});
 const metadata = {pid:process.pid,thread:'native-thread-'+process.pid,turn:++turn};
 const response = {id:'resp-'+turn,model:params.model,status:'completed',output:[],metadata,usage:{input_tokens:10,output_tokens:2}};
 sse({type:'response.created',response:{...response,status:'in_progress',usage:null}});
 sse({type:'response.output_text.delta',item_id:'message-'+turn,output_index:0,content_index:0,delta:'LIVE_DELTA'});
 if(mode==='after-output') { send({id,error:{code:'synthetic_cut',class:'transient',status:503}}); return; }
 if(mode==='hold'||mode==='hold-error') {
   const socket=net.connect(PORT,'127.0.0.1'); await new Promise(resolve=>socket.once('connect',resolve));
   await new Promise(resolve=>socket.write(JSON.stringify(metadata)+'\n',resolve));
   sse({type:'response.completed',response});
   await new Promise(resolve=>socket.once('data',resolve)); socket.end();
 } else { sse({type:'response.completed',response}); }
 if(mode==='hold-error') { send({id,error:{code:'synthetic_terminal_failure',class:'transient',status:503}}); return; }
 // Simulate the later app-server turn/completed, worker complete and result.
 send({id,event:{type:'complete',id:params.id}}); send({id,result:null});
});
"#.replace("PORT", &barrier.local_addr().unwrap().port().to_string())).unwrap();
            fn quote(path: &std::path::Path) -> String { format!("'{}'",path.to_str().unwrap().replace('\'', "'\\''")) }
            let runtime = dir.path().join("runtime");
            std::fs::write(&runtime,format!("#!/bin/sh\nexec {} {}\n",quote(&node),quote(&script))).unwrap();
            std::fs::set_permissions(&runtime,std::fs::Permissions::from_mode(0o700)).unwrap();
            let failure = Arc::new(AtomicU8::new(0));
            let vault = Arc::new(Vault::default());
            let id = AccountId::new("native");
            let secret = SecretRef::for_account(&id);
            vault.put(&secret,&SecretMaterial::OAuth(OAuthTokenSet { access:"synthetic".to_owned().into(), refresh:Some("synthetic-refresh".to_owned().into()), id_token:None, expires_ms:i64::MAX, scopes:Default::default(), extra:Default::default() })).await.unwrap();
            let host = Arc::new(NativeClientHost::new(dir.path().join("profiles"),Arc::new(Runtime { path:runtime, failure:failure.clone() }),vault.clone()));
            let store = Arc::new(GatewayStore::open(&dir.path().join("gateway")).unwrap());
            let adapter = Arc::new(NativeAdapter::new(Arc::new(OpenAiAdapter::new().unwrap().with_replay_store(store.clone())),host.clone()));
            let record = AccountRecord { id:id.clone(), family:ProviderFamily::OpenAi, channel:Channel::Subscription, label:"synthetic".into(), plan:None, secret, state:AccountState::Ready, origin:MachineId::new("local"), sync:SecretSyncScope::ThisMachine, created_ms:0, updated_ms:0 };
            store.upsert(record.clone()).unwrap();
            let now = noli_gateway::pricing::feed::now_ms();
            store.save_catalog_snapshot(&id,now,Some(vec![DiscoveredModel { id:"gpt-5.4".into(), display_name:None, capabilities:Some(noli_gateway::provider::ModelCapabilities { context_window:Some(200_000), max_output_tokens:Some(8192), controls:Some(Default::default()), ..Default::default() }) }])).unwrap();
            let catalog = CatalogStore::new(store.clone()); catalog.register(adapter.clone()).unwrap();
            let catalog = catalog.snapshot(now).unwrap();
            assert_eq!(catalog.resolve("gpt-5.4",&Harness::identity().scope,now).unwrap().len(),1,"synthetic native route must be serving-eligible before exercising execution");
            let mut providers = ProviderRegistry::new(); providers.register(adapter).unwrap();
            let executor = Arc::new(GatewayExecutor { origin:MachineId::new("local"), source:Arc::new(Source(ExecutionSnapshot {
                policy:Arc::new(RoutingPolicy::default()), catalog:Arc::new(catalog), accounts:BTreeMap::from([(id,record)]), providers, router:Arc::new(NativeRoutes), rounds:1,
            })), ledger:store.clone(), access:Arc::new(NativeAccess { generation:vault.1, failure:failure.clone() }), images:noli_gateway::images::ImageProcessor::new(store,Default::default()).unwrap(), timeouts:noli_gateway::exec::ExecutionTimeouts::uniform(Duration::from_secs(5)), keepalive:Duration::from_secs(1) });
            Self { _dir:dir, executor, host, barrier, failure }
        }
        fn request(&self, mode: &str) -> ClientRequest {
            let protocol = WireProtocol::CodexResponses;
            let body = bytes::Bytes::from(json!({"model":"gpt-5.4","input":[{"role":"user","content":mode}],"stream":true}).to_string());
            ClientRequest { protocol, operation:ClientOperation::Generate(noli_gateway::protocol::parse_request(protocol,&body,None).unwrap()), body,
                transport:ClientTransport::Http, role:None, route:None, affinity:None, subagent_hint:None, project_id:None, forward_headers:Default::default(), client_frames:None, session:None,
                native:Some(RequestContext { omit_omp_session_metadata: false, session:"stable-native-session".into(), purpose:RequestPurpose::Main, omit_omp_cache_key:false }), termination:Default::default() }
        }
        async fn complete(&self, request: ClientRequest) -> Vec<ClientChunk> {
            tokio::time::timeout(Duration::from_secs(10),self.executor.run(Arc::new(Harness::identity()),request,CancellationToken::new()).items.collect()).await.unwrap()
        }
        async fn blocked(&self) -> (tokio::net::TcpStream, Value) {
            let (socket,_) = tokio::time::timeout(Duration::from_secs(5),self.barrier.accept()).await.unwrap().unwrap();
            let mut reader = BufReader::new(socket); let mut line = String::new();
            tokio::time::timeout(Duration::from_secs(5),reader.read_line(&mut line)).await.unwrap().unwrap();
            (reader.into_inner(),serde_json::from_str(&line).unwrap())
        }
    }
    impl Drop for NativeHarness { fn drop(&mut self) { self.host.invalidate(&AccountId::new("native")); } }
    fn text(chunks: &[ClientChunk]) -> String {
        chunks.iter().filter_map(|chunk| match chunk { ClientChunk::Raw(bytes)=>Some(String::from_utf8_lossy(bytes).into_owned()), _=>None }).collect()
    }

    #[tokio::test]
    async fn native_executor_delayed_terminal_reuses_process_and_thread_without_delaying_deltas() {
        let fixture = NativeHarness::new().await;
        let mut identities = Vec::new();
        for _ in 0..2 {
            let mut stream = fixture.executor.run(Arc::new(Harness::identity()),fixture.request("hold"),CancellationToken::new()).items;
            let mut chunks = Vec::new();
            while !text(&chunks).contains("LIVE_DELTA") {
                chunks.push(tokio::time::timeout(Duration::from_secs(5),stream.next()).await.unwrap().unwrap_or_else(|| panic!("expected live delta before native bookkeeping, got {chunks:?}")));
            }
            let (mut barrier,identity) = fixture.blocked().await;
            identities.push(identity);
            let mut remaining = tokio::spawn(async move { stream.collect::<Vec<_>>().await });
            let early = tokio::time::timeout(Duration::from_millis(100),&mut remaining).await;
            // Release the actual native terminal barrier, not a wall-clock sleep
            // in the worker. A successful executor must still own it until here.
            let release = barrier.write_all(b"terminal\n").await;
            let completed_early = early.is_ok();
            chunks.extend(match early { Ok(result)=>result.unwrap(), Err(_)=>tokio::time::timeout(Duration::from_secs(5),remaining).await.unwrap().unwrap() });
            assert!(!completed_early,"executor completed before native terminal/result and tore down its session");
            release.unwrap();
            let output = text(&chunks);
            assert_eq!(output.matches("LIVE_DELTA").count(),1,"no visible delta replay");
            assert_eq!(output.matches("event: response.completed").count(),1,"one terminal frame");
        }
        assert_eq!(identities[0]["pid"],identities[1]["pid"],"warm native worker reused");
        assert_eq!(identities[0]["thread"],identities[1]["thread"],"prompt-cache thread affinity retained");
        assert_eq!(identities[1]["turn"],2);
    }

    #[tokio::test]
    async fn native_executor_cancellation_preempts_delayed_terminal_bookkeeping() {
        let fixture = NativeHarness::new().await;
        let cancel = CancellationToken::new();
        let stream = fixture.executor.run(Arc::new(Harness::identity()),fixture.request("hold"),cancel.clone());
        let collect = tokio::spawn(async move { stream.items.collect::<Vec<_>>().await });
        let (mut barrier,_) = fixture.blocked().await;
        cancel.cancel();
        let mut byte = [0];
        assert_eq!(tokio::time::timeout(Duration::from_secs(2),barrier.read(&mut byte)).await.unwrap().unwrap(),0,"cancellation kills native process without releasing terminal barrier");
        let chunks = tokio::time::timeout(Duration::from_secs(2),collect).await.unwrap().unwrap();
        assert!(!text(&chunks).contains("event: response.completed"),"cancelled native completion cannot publish success");
    }

    #[tokio::test]
    async fn native_executor_terminal_bookkeeping_is_idle_bounded() {
        let fixture = NativeHarness::new().await;
        let mut executor = (*fixture.executor).clone();
        executor.timeouts.stream_idle = Duration::from_millis(100);
        let request = fixture.request("hold"); let termination = request.termination.clone();
        let stream = executor.run(Arc::new(Harness::identity()),request,CancellationToken::new());
        let collect = tokio::spawn(async move { stream.items.collect::<Vec<_>>().await });
        let (mut barrier,_) = fixture.blocked().await;
        let mut byte = [0];
        assert_eq!(tokio::time::timeout(Duration::from_secs(2),barrier.read(&mut byte)).await.unwrap().unwrap(),0,"idle bound cancels a native terminal which never settles");
        let chunks = tokio::time::timeout(Duration::from_secs(2),collect).await.unwrap().unwrap();
        assert!(!text(&chunks).contains("event: response.completed"));
        assert!(matches!(termination.error(),Some(GatewayError::Timeout { .. })),"bounded failure is not success or replayable: {chunks:?}");
    }

    #[tokio::test]
    async fn native_executor_native_failure_after_wire_terminal_does_not_publish_success() {
        let fixture = NativeHarness::new().await;
        let request = fixture.request("hold-error"); let termination = request.termination.clone();
        let stream = fixture.executor.run(Arc::new(Harness::identity()),request,CancellationToken::new());
        let collect = tokio::spawn(async move { stream.items.collect::<Vec<_>>().await });
        let (mut barrier,_) = fixture.blocked().await;
        barrier.write_all(b"fail\n").await.unwrap();
        let chunks = tokio::time::timeout(Duration::from_secs(2),collect).await.unwrap().unwrap();
        assert!(!text(&chunks).contains("event: response.completed"),"native failure must discard buffered success");
        assert_eq!(text(&chunks).matches("LIVE_DELTA").count(),1);
        assert!(termination.error().is_some(),"post-output failure cannot replay");
    }

    async fn local_recovery(mode: u8) {
        let fixture = NativeHarness::new().await;
        fixture.failure.store(mode,Ordering::Release);
        let request = fixture.request(if mode==4 { "cooldown" } else { "success" });
        let termination = request.termination.clone();
        let failed = fixture.complete(request).await;
        assert!(failed.iter().any(|chunk| matches!(chunk,ClientChunk::Event(StreamEvent::Error(_)))),"fixture must exercise a consumer-visible failure: {mode}");
        assert!(!termination.native_retry_exhausted(),"local repair/cooldown must not poison a ten-minute replay entry: {mode}");
        fixture.failure.store(0,Ordering::Release);
        let recovered = fixture.complete(fixture.request("success")).await;
        assert!(text(&recovered).contains("event: response.completed"),"corrected local state retries successfully: {mode}: {recovered:?}");
    }
    #[tokio::test]
    async fn native_executor_installation_repair_does_not_exhaust_inference_retries() { local_recovery(1).await; }
    #[tokio::test]
    async fn native_executor_refresh_recovery_does_not_exhaust_inference_retries() { local_recovery(2).await; }
    #[tokio::test]
    async fn native_executor_signin_recovery_does_not_exhaust_inference_retries() { local_recovery(3).await; }
    #[tokio::test]
    async fn native_executor_short_cooldown_does_not_exhaust_inference_retries() { local_recovery(4).await; }

    #[tokio::test]
    async fn native_executor_spent_official_retries_and_post_output_failures_remain_terminal() {
        let fixture = NativeHarness::new().await;
        let request = fixture.request("exhausted"); let termination = request.termination.clone();
        let failed = fixture.complete(request).await;
        assert!(failed.iter().any(|chunk|matches!(chunk,ClientChunk::Event(StreamEvent::Error(_)))));
        assert!(termination.native_retry_exhausted(),"official inference failures exhaust Gateway-owned retry budget: {failed:?}");
        let request = fixture.request("after-output"); let termination = request.termination.clone();
        let failed = fixture.complete(request).await;
        assert_eq!(text(&failed).matches("LIVE_DELTA").count(),1);
        assert!(termination.error().is_some(),"accepted output cannot be silently replayed");
    }
}
