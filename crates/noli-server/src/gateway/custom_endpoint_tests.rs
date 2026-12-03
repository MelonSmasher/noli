#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use async_trait::async_trait;
use auth::tests::support::mock_upstream::{MockUpstream, Reply, SseEvent};
use axum::{
    body::Bytes,
    http::{HeaderMap, Method, StatusCode},
};
use futures::StreamExt;
use noli_gateway::{
    accounts::AccountStore,
    auth::{AccessProvider, AuthHeader, SecretMaterial},
    caller::{CallerIdentity, CallerKind, Component, TokenScope},
    canonical::{ErrorClass, GatewayError, StreamEvent, WireProtocol},
    exec::{
        ClientChunk, ClientOperation, ClientRequest, ClientTransport, ExecutionSnapshot,
        ExecutionSource, Executor, GatewayExecutor,
    },
    ids::AccountId,
    policy::{RoutingPolicy, project_router::RouterConfig},
    provider::{AccountCtx, ProviderFamily},
    router::{PolicyRouter, SystemClock, cooldown::SqliteRoutingState},
};
use noli_ui_api::gateway::{KeyResult, KeySecret, ProviderKind, SyncChoice};
use serde_json::json;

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
fn open_service(dir: &Path) -> GatewayService {
    let service = GatewayService::open(
        dir,
        Arc::new(crate::secrets::FileStore::new(dir.join("secrets.json"))),
    )
    .unwrap();
    service.initialize_auth(MachineId::new("local")).unwrap();
    service
}
fn scope() -> TokenScope {
    TokenScope {
        models: None,
        budget_usd_micros: None,
        expires_ms: i64::MAX,
    }
}
fn request(model: &str, streaming: bool) -> ClientRequest {
    let body = Bytes::from(json!({"model":model,"messages":[{"role":"user","content":"Hello"}],"stream":streaming,"parallel_tool_calls":true,"tools":[{"type":"function","function":{"name":"echo","parameters":{"type":"object","properties":{}}}}]}).to_string());
    let canonical =
        noli_gateway::protocol::parse_request(WireProtocol::OpenAiChat, &body, None).unwrap();
    ClientRequest { protocol: WireProtocol::OpenAiChat,
    body,
    operation: ClientOperation::Generate(canonical),
    transport: ClientTransport::Http,
    role: None,
    route: None,
    affinity: None,
    subagent_hint: None,
    project_id: None,
    forward_headers: HeaderMap::new(),
    client_frames: None, session: None, native: None, termination: Default::default() }
}
async fn added_endpoint_routes(secret: &str, streaming: bool, llama: bool) {
    let up = MockUpstream::start().await;
    // Preserve a models/ prefix: only Gemini strips that prefix from identifiers.
    let model = "models/local-model";
    let list = if llama {
        json!({"data":[{"id":model}],"models":[{"name":"ignored-legacy-name"}]})
    } else {
        json!({"data":[{"id":model}]})
    };
    up.repeat(
        Method::GET,
        "/v1/models",
        Reply::json(StatusCode::OK, &list),
    );
    let reply = if streaming {
        Reply::sse([
            SseEvent::data(json!({"id":"custom-response","model":model,"choices":[{"index":0,"delta":{"role":"assistant","content":"Hello"},"finish_reason":null}]}).to_string()),
            SseEvent::data(json!({"id":"custom-response","model":model,"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}}).to_string()),
            SseEvent::data("[DONE]"),
        ])
    } else {
        Reply::json(
            StatusCode::OK,
            &json!({"id":"custom-response","model":model,"choices":[{"index":0,"message":{"role":"assistant","content":"Hello"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}}),
        )
    };
    up.repeat(Method::POST, "/v1/chat/completions", reply);
    let dir = tempfile::tempdir().unwrap();
    let service = open_service(dir.path());
    let check = rpc_keys::handle_check(
        &service,
        KeySecret::new(secret.into()),
        Some(ProviderKind::OpenAiCompatible),
        Some(up.base_url()),
        None,
    )
    .await
    .unwrap();
    assert!(matches!(check.result, KeyResult::Works { models: 1, .. }));
    let added = rpc_keys::handle_add(
        &service,
        KeySecret::new(secret.into()),
        ProviderKind::OpenAiCompatible,
        None,
        Some(up.base_url()),
        SyncChoice::ThisMachine,
        None,
    )
    .await
    .unwrap();
    assert_eq!(added.models, 1);
    assert_eq!(added.kind, noli_ui_api::gateway::AccountKind::Custom);
    assert_eq!(added.status, noli_ui_api::gateway::AccountStatus::Ready);
    assert_eq!(
        service.auth().unwrap().list().await.unwrap()[0].id,
        added.id
    );
    let id = AccountId::new(&added.id);
    let store = service.store().unwrap().clone();
    let record = store.get(&id).unwrap();
    let material = service
        .auth()
        .unwrap()
        .accounts
        .vault
        .get(&record.secret)
        .await
        .unwrap()
        .unwrap();
    if secret.is_empty() {
        assert!(matches!(material, SecretMaterial::NoKey));
    } else {
        assert!(matches!(material, SecretMaterial::ApiKey(_)));
    }
    let access = service
        .auth()
        .unwrap()
        .accounts
        .access
        .access(&id)
        .await
        .unwrap();
    assert_eq!(matches!(access.header, AuthHeader::None), secret.is_empty());
    // Exercise refresh discovery too, not just keys.check's independent parser.
    let providers = service.catalog().unwrap().providers();
    let adapter = providers.get(ProviderFamily::OpenAiCompatible).unwrap();
    let refreshed = adapter
        .discover(
            &AccountCtx {
                record: record.clone(),
                access,
                proxy: None,
                headers: HeaderMap::new(),
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(refreshed[0].id, model);
    assert!(refreshed[0].capabilities.as_ref().unwrap().tools);
    let now = noli_gateway::auth::lifecycle::now_ms();
    let catalog = service.catalog().unwrap().snapshot(now).unwrap();
    let route = &catalog.resolve(model, &scope(), now).unwrap()[0];
    assert!(route.available());
    assert_eq!(route.protocol, WireProtocol::OpenAiChat);
    assert_eq!(route.capabilities.context_window, None);
    assert!(route.capabilities.effort_mapping.is_none());
    let projection = catalog.projection(&scope(), now).unwrap();
    let projected = &projection.providers["noli-openai-chat"];
    assert_eq!(projected.models[0].input, ["text"]);
    assert_eq!(projected.models[0].context_window, 128_000);
    assert_eq!(projected.models[0].max_tokens, 16_384);
    assert_eq!(projected.capabilities[model].context_window, None);
    assert!(projection.unavailable.is_empty());
    // Same upstream id as a hosted vendor must not inherit its price card.
    let pricing = noli_gateway::pricing::Pricing::new(store.clone());
    pricing
        .set(
            model.into(),
            noli_gateway::pricing::Rates {
                input: Some(100.0),
                output: Some(200.0),
                ..Default::default()
            },
            0,
            0,
        )
        .unwrap();
    let policy = RoutingPolicy::default();
    let router = Arc::new(
        PolicyRouter::new(
            RouterConfig::from_catalog(policy.clone(), catalog.clone(), now),
            Arc::new(noli_gateway::quota::QuotaReader::new(store.clone())),
            Arc::new(pricing),
            Arc::new(SqliteRoutingState(store.clone())),
            Arc::new(SystemClock),
            1,
        )
        .unwrap(),
    );
    let executor = GatewayExecutor { origin: MachineId::new("local"),
    source: Arc::new(Source(ExecutionSnapshot {
        policy: Arc::new(policy),
        catalog: Arc::new(catalog),
        accounts: BTreeMap::from([(id, record)]),
        providers,
        router,
        rounds: 1,
    })),
    ledger: store.clone(),
    access: service.auth().unwrap().accounts.access.clone(),
    images: noli_gateway::images::ImageProcessor::new(store.clone(), Default::default())
        .unwrap(), timeouts: noli_gateway::exec::ExecutionTimeouts::uniform(Duration::from_secs(10)), keepalive: Duration::from_secs(1), };
    let caller = Arc::new(CallerIdentity {
        machine: MachineId::new("local"),
        kind: CallerKind::Background {
            component: Component::ThreadTitle,
            task_id: "custom-test".into(),
        },
        scope: scope(),
    });
    let chunks: Vec<_> = executor
        .run(
            caller.clone(),
            request(model, streaming),
            CancellationToken::new(),
        )
        .items
        .collect()
        .await;
    let raw: Vec<u8> = chunks
        .iter()
        .filter_map(|chunk| match chunk {
            ClientChunk::Raw(bytes) => Some(bytes.as_ref()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    if streaming {
        let raw = String::from_utf8(raw).unwrap();
        assert!(raw.contains("Hello") && raw.ends_with("data: [DONE]\n\n"));
    } else {
        let raw: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(raw["choices"][0]["message"]["content"], "Hello");
        assert_eq!(raw["choices"][0]["finish_reason"], "stop");
    }
    assert!(
        !chunks
            .iter()
            .any(|chunk| matches!(chunk, ClientChunk::Event(StreamEvent::Error(_)))),
        "{chunks:?}"
    );
    let cost: (Option<i64>, Option<String>) = store
        .write_blocking(|db| {
            db.query_row(
                "SELECT cost_micros, price_card_id FROM attempts WHERE status='succeeded'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|e| StoreError::Database(e.to_string()))
        })
        .unwrap();
    assert_eq!(cost, (None, None));
    up.push(Method::POST, "/v1/chat/completions", Reply::json(StatusCode::BAD_REQUEST, &json!({"error":{"code":400,"type":"exceed_context_size_error","message":"request exceeds the available context size"}})));
    let chunks: Vec<_> = executor
        .run(caller, request(model, false), CancellationToken::new())
        .items
        .collect()
        .await;
    assert!(
        chunks.iter().any(|chunk| matches!(
            chunk,
            ClientChunk::Event(StreamEvent::Error(GatewayError::Upstream {
                class: ErrorClass::ContextTooLong,
                ..
            }))
        )),
        "{chunks:?}"
    );
    for req in up.requests() {
        assert_eq!(
            req.headers.contains_key("authorization"),
            !secret.is_empty()
        );
        if !secret.is_empty() {
            assert_eq!(req.headers["authorization"], format!("Bearer {secret}"));
        }
        if req.method == Method::POST {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            assert_eq!(body["model"], model);
            assert_eq!(body["tools"][0]["function"]["name"], "echo");
            assert_eq!(body["parallel_tool_calls"], true);
        }
    }
    service.shutdown();
    drop(executor);
    drop(service);
    let restarted = open_service(dir.path());
    let grant = restarted
        .auth()
        .unwrap()
        .accounts
        .access
        .access(&AccountId::new(&added.id))
        .await
        .unwrap();
    assert_eq!(matches!(grant.header, AuthHeader::None), secret.is_empty());
    restarted.shutdown();
}
#[tokio::test]
async fn keyless_loopback_ollama_check_add_discover_stream_route_and_restart() {
    added_endpoint_routes("", true, false).await;
}
#[tokio::test]
async fn keyed_llamacpp_check_add_discover_route_and_restart() {
    added_endpoint_routes("custom-fixture", false, true).await;
}

#[tokio::test]
async fn loopback_add_persists_explicit_scope_with_and_without_key() {
    let up = MockUpstream::start().await;
    up.repeat(Method::GET, "/v1/models", Reply::json(StatusCode::OK, &json!({"data":[{"id":"local-model"}]})));
    let dir = tempfile::tempdir().unwrap();
    let service = open_service(dir.path());
    let mut saved = Vec::new();
    for sync in [SyncChoice::ThisMachine, SyncChoice::Fleet] {
        for secret in ["", "loopback-key-fixture"] {
            let added = rpc_keys::handle_add(&service, KeySecret::new(secret.into()),
                ProviderKind::OpenAiCompatible, None, Some(up.base_url()), sync, None).await.unwrap();
            let expected = if matches!(sync, SyncChoice::Fleet) {
                noli_gateway::accounts::SecretSyncScope::Fleet
            } else {
                noli_gateway::accounts::SecretSyncScope::ThisMachine
            };
            let record = service.auth().unwrap().accounts.accounts.get(&AccountId::new(&added.id)).unwrap();
            assert_eq!(record.sync, expected);
            let material = service.auth().unwrap().accounts.vault.get(&record.secret).await.unwrap().unwrap();
            assert_eq!(matches!(material, SecretMaterial::NoKey), secret.is_empty());
            saved.push((record.id, expected));
        }
    }
    service.shutdown();
    drop(service);
    let restarted = open_service(dir.path());
    for (id, expected) in saved {
        assert_eq!(restarted.auth().unwrap().accounts.accounts.get(&id).unwrap().sync, expected);
    }
    restarted.shutdown();
}

#[test]
fn endpoint_suggestions_are_human_without_additional_probes() {
    use noli_gateway::auth::keycheck::{DetectionSource, KeyOutcome, KeyReport};
    for (url, expected) in [
        ("http://127.0.0.1:11434/v1", "Ollama"),
        ("http://studio.local:1234/v1", "LM Studio"),
        ("http://[::1]:8080/v1", "[::1]:8080"),
        ("https://inference.example/v1", "inference.example"),
    ] {
        let report = KeyReport {
            provider: Some(ProviderFamily::OpenAiCompatible),
            detected: DetectionSource::AsGiven,
            base_url: Some(url.parse().unwrap()),
            result: KeyOutcome::Works(vec![]),
        };
        assert_eq!(auth::key_label(&report), expected);
    }
}

#[tokio::test]
async fn keyless_auth_rejection_requests_a_key_while_keyed_rejection_stays_rejected() {
    let up = MockUpstream::start().await;
    let dir = tempfile::tempdir().unwrap();
    let service = open_service(dir.path());
    for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
        for (secret, expected) in [
            (
                "",
                "This endpoint needs a key. Paste its API key to connect.",
            ),
            (
                "invalid-fixture",
                "The key was not accepted; check the key and provider.",
            ),
        ] {
            up.repeat(
                Method::GET,
                "/v1/models",
                Reply::json(status, &json!({"error":"private upstream detail"})),
            );
            let check = rpc_keys::handle_check(
                &service,
                KeySecret::new(secret.into()),
                Some(ProviderKind::OpenAiCompatible),
                Some(up.base_url()),
                None,
            )
            .await
            .unwrap();
            assert!(matches!(check.result, KeyResult::Rejected { message } if message == expected));
            let error = rpc_keys::handle_add(
                &service,
                KeySecret::new(secret.into()),
                ProviderKind::OpenAiCompatible,
                None,
                Some(up.base_url()),
                SyncChoice::ThisMachine,
                None,
            )
            .await
            .unwrap_err();
            assert!(format!("{error:?}").contains(expected));
        }
    }
    assert!(service.auth().unwrap().list().await.unwrap().is_empty());
    service.shutdown();
}

#[tokio::test]
async fn compatible_profiles_repair_stale_snapshots_and_survive_restart() {
    let up = MockUpstream::start().await;
    up.repeat(Method::GET, "/v1/models", Reply::json(StatusCode::OK, &json!({"data":[{"id":"vision"},{"id":"text"}]})));
    let dir = tempfile::tempdir().unwrap();
    let service = open_service(dir.path());
    let account = rpc_keys::handle_add(&service, KeySecret::new(String::new()), ProviderKind::OpenAiCompatible, None, Some(up.base_url()), SyncChoice::ThisMachine, None).await.unwrap();
    let mut caps = noli_gateway::provider::openai_compat::default_capabilities();
    caps.image_in = true;
    caps.context_window = Some(272000);
    caps.parallel_tools = false;
    caps.max_output_tokens = Some(128000);
    let configuration = json!([{"base_url":format!("{}/v1",up.base_url()),"models":[{"id":"vision","protocol":"open_ai_responses","capabilities":caps}]}]).to_string();
    rpc_compatible::set(&service, configuration.clone()).await.unwrap();
    let now = noli_gateway::auth::lifecycle::now_ms();
    let verify = |service: &GatewayService| {
        let catalog = service.catalog().unwrap().snapshot(now).unwrap();
        let route = catalog.resolve("vision", &scope(), now).unwrap();
        assert!(route[0].capabilities.image_in);
        assert_eq!(route[0].protocol, WireProtocol::OpenAiResponses);
        assert_eq!(route[0].capabilities.context_window, Some(272000));
        let projection = catalog.projection(&scope(), now).unwrap();
        assert_eq!(projection.providers["noli-openai-responses"].models[0].input, ["text", "image"]);
        let text = catalog.resolve("text", &scope(), now).unwrap();
        assert!(!text[0].capabilities.image_in);
        let parallel = request("vision", false);
        assert!(matches!(noli_gateway::translate::translate_request(WireProtocol::OpenAiChat, route[0].protocol, parallel.body, None, &route[0].capabilities), Err(GatewayError::Capability { .. })));
        let body = Bytes::from_static(br#"{"model":"vision","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.com/picture.png"}}]}]}"#);
        assert!(noli_gateway::translate::translate_request(WireProtocol::OpenAiChat, route[0].protocol, body.clone(), None, &route[0].capabilities).is_ok());
        assert!(matches!(noli_gateway::translate::translate_request(WireProtocol::OpenAiChat, text[0].protocol, body, None, &text[0].capabilities), Err(GatewayError::Capability { .. })));
    };
    verify(&service);
    let adapter = service.catalog().unwrap().providers();
    let refreshed = adapter.get(ProviderFamily::OpenAiCompatible).unwrap().discover(&AccountCtx { record:service.store().unwrap().get(&AccountId::new(&account.id)).unwrap(), access:service.auth().unwrap().accounts.access.access(&AccountId::new(&account.id)).await.unwrap(),proxy:None,headers:HeaderMap::new() }, &CancellationToken::new()).await.unwrap();
    assert!(refreshed.iter().find(|model| model.id=="vision").unwrap().capabilities.as_ref().unwrap().image_in);
    assert!(rpc_compatible::set(&service,"not JSON".into()).await.is_err());
    verify(&service);
    service.shutdown();
    drop(service);
    let service = open_service(dir.path());
    verify(&service);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&rpc_compatible::get(&service).await.unwrap()).unwrap(), serde_json::from_str::<serde_json::Value>(&configuration).unwrap());
    service.shutdown();
}
