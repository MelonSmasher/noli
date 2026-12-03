#![allow(clippy::unwrap_used, clippy::expect_used)]
#[allow(dead_code)]
#[path = "../../noli-gateway/tests/support/mod.rs"]
mod support;
#[path = "support/claude_request.rs"]
mod claude_request;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use futures::{SinkExt, StreamExt, stream};
use noli_gateway::caller::{CallerIdentity, CallerKind, Component, TokenRegistry, TokenScope};
use noli_gateway::canonical::{
    CanonicalRequest, GatewayError, StopReason, StreamEvent, WireProtocol,
};
use noli_gateway::exec::{
    ClientChunk, ClientOperation, ClientRequest, ClientStream, ClientTransport, Executor,
};
use noli_gateway::ids::MachineId;
use noli_gateway::policy::RoleName;
use noli_server::gateway::internal::{ExecutorSlot, GatewayClient, RoleOrModel};
use noli_server::gateway::listener::{BODY_LIMIT, GatewayListener, ListenerConfig, LoopbackBind};
use noli_server::gateway::tokens::CallerTokens;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use tokio_util::sync::CancellationToken;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn identity() -> CallerIdentity {
    CallerIdentity {
        machine: MachineId::new("origin"),
        kind: CallerKind::ManagedSession {
            thread_id: "thread".into(),
            binding_id: "binding".into(),
            native_session_id: "native".into(),
        },
        scope: TokenScope {
            models: None,
            budget_usd_micros: None,
            expires_ms: now_ms() + 60_000,
        },
    }
}

fn background_identity() -> CallerIdentity {
    CallerIdentity { kind: CallerKind::Background { component: Component::Other("admission-test".into()), task_id: "task".into() }, ..identity() }
}

#[derive(Default)]
struct TestExecutor {
    requests: Mutex<Vec<(Arc<CallerIdentity>, ClientRequest, CancellationToken)>>,
    replies: Mutex<Vec<Vec<ClientChunk>>>,
    hang: bool,
    native_retry_exhausted: std::sync::atomic::AtomicBool,
}

impl Executor for TestExecutor {
    fn run(
        &self,
        caller: Arc<CallerIdentity>,
        request: ClientRequest,
        cancel: CancellationToken,
    ) -> ClientStream {
        let termination = request.termination.clone();
        self.requests.lock().push((caller, request, cancel.clone()));
        if self.hang {
            return ClientStream {
                items: stream::pending().take_until(cancel.cancelled_owned()).boxed(),
            };
        }
        let chunks = self
            .replies
            .lock()
            .pop()
            .unwrap_or_else(|| vec![ClientChunk::Raw(Bytes::from_static(b"{\"ok\":true}"))]);
        // Like the real attempt: a reply that does not fail before its first
        // chunk is an accepted upstream response.
        termination.set_claude_accepted(!matches!(chunks.first(), Some(ClientChunk::Event(StreamEvent::Error(_)))));
        if !termination.claude_accepted() && self.native_retry_exhausted.load(std::sync::atomic::Ordering::Relaxed) {
            termination.set_native_retry_exhausted();
        }
        ClientStream {
            items: stream::iter(chunks).boxed(),
        }
    }
}

struct Harness {
    listener: GatewayListener,
    tokens: Arc<CallerTokens>,
    executor: Arc<TestExecutor>,
    slot: ExecutorSlot,
    cancel: CancellationToken,
}

impl Harness {
    fn start(ready: bool, hang: bool, timeout: Duration) -> Self {
        let tokens = Arc::new(CallerTokens::new(1));
        let executor = Arc::new(TestExecutor {
            hang,
            ..Default::default()
        });
        let slot = ExecutorSlot::default();
        if ready {
            slot.install(executor.clone());
        }
        let cancel = CancellationToken::new();
        let listener = GatewayListener::start(
            ListenerConfig {
                request_timeout: timeout,
                ..Default::default()
            },
            tokens.clone(),
            slot.clone(),
            cancel.clone(),
        )
        .unwrap();
        Self {
            listener,
            tokens,
            executor,
            slot,
            cancel,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.listener.addr(), path)
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        secret: &str,
    ) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .request(method, self.url(path))
            .bearer_auth(secret)
    }

    fn registered_request(&self, method: reqwest::Method, path: &str, lease: &dyn noli_adapter_omp::GatewayLease, body: &str) -> reqwest::RequestBuilder {
        if method == reqwest::Method::POST && path.starts_with("/v1/messages") && body.starts_with('{') {
            self.request(method, path, lease.token()).header("x-noli-producer-session-id", "native")
                .body(claude_request::tagged(lease, "native", body))
        } else { self.request(method, path, lease.token()).body(body.to_owned()) }
    }
}

async fn body(response: reqwest::Response) -> Value {
    serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
}

fn assert_native(value: &Value, protocol: WireProtocol, status: u16) {
    assert!(value["error"]["message"].is_string(), "{value}");
    match protocol {
        WireProtocol::AnthropicMessages => {
            assert_eq!(value["type"], "error");
            let expected = match status {
                401 => "authentication_error",
                403 => "permission_error",
                404 => "not_found_error",
                413 => "request_too_large",
                429 => "rate_limit_error",
                503 => "overloaded_error",
                400 | 405 => "invalid_request_error",
                _ => "api_error",
            };
            assert_eq!(value["error"]["type"], expected);
        }
        WireProtocol::GeminiGenerate => {
            assert_eq!(value["error"]["code"], status);
            let expected = match status {
                400 | 405 => "INVALID_ARGUMENT",
                401 => "UNAUTHENTICATED",
                403 => "PERMISSION_DENIED",
                404 => "NOT_FOUND",
                408 | 504 => "DEADLINE_EXCEEDED",
                413 | 429 => "RESOURCE_EXHAUSTED",
                503 => "UNAVAILABLE",
                _ => "INTERNAL",
            };
            assert_eq!(value["error"]["status"], expected);
        }
        _ => assert!(value["error"]["type"].is_string()),
    }
}

#[test]
fn rejects_non_loopback_bind() {
    for addr in [
        "0.0.0.0:0",
        "[::]:0",
        "192.168.1.1:0",
        "8.8.8.8:443",
        "[::ffff:192.168.1.1]:0",
    ] {
        assert!(LoopbackBind::try_from(addr.parse::<std::net::SocketAddr>().unwrap()).is_err());
    }
    for addr in ["127.0.0.1:0", "127.10.2.3:123", "[::1]:0"] {
        assert!(LoopbackBind::try_from(addr.parse::<std::net::SocketAddr>().unwrap()).is_ok());
    }
}

#[tokio::test]
async fn all_routes_are_native_and_not_ready_never_fake_success() {
    let harness = Harness::start(false, false, Duration::from_secs(5));
    let lease = harness.tokens.start_session(identity(), None).unwrap();
    let routes = [
        (
            "/v1/chat/completions",
            "POST",
            json!({"model":"m","messages":[]}),
            WireProtocol::OpenAiChat,
        ),
        (
            "/v1/responses",
            "POST",
            json!({"model":"m","input":"hello"}),
            WireProtocol::OpenAiResponses,
        ),
        (
            "/v1/responses/compact",
            "POST",
            json!({"model":"m","input":[]}),
            WireProtocol::OpenAiResponses,
        ),
        (
            "/v1/messages",
            "POST",
            json!({"model":"m","max_tokens":10,"messages":[]}),
            WireProtocol::AnthropicMessages,
        ),
        (
            "/v1/messages/count_tokens",
            "POST",
            json!({"model":"m","messages":[]}),
            WireProtocol::AnthropicMessages,
        ),
        (
            "/v1beta/models/m:generateContent",
            "POST",
            json!({"contents":[]}),
            WireProtocol::GeminiGenerate,
        ),
        (
            "/v1beta/models/m:streamGenerateContent",
            "POST",
            json!({"contents":[]}),
            WireProtocol::GeminiGenerate,
        ),
        ("/v1/models", "GET", json!(null), WireProtocol::OpenAiChat),
        (
            "/v1beta/models",
            "GET",
            json!(null),
            WireProtocol::GeminiGenerate,
        ),
    ];
    for (path, method, input, protocol) in routes {
        let response = harness.registered_request(method.parse().unwrap(), path, &lease, &input.to_string())
            .send().await.unwrap();
        assert_eq!(response.status(), 503, "{path}");
        let value = body(response).await;
        assert_native(&value, protocol, 503);
        assert_eq!(value["error"]["message"], "gateway not ready");
        let response = reqwest::Client::new()
            .request(method.parse().unwrap(), harness.url(path))
            .body(input.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401, "{path}");
        assert_native(&body(response).await, protocol, 401);
    }
    assert!(harness.executor.requests.lock().is_empty());
    harness.listener.shutdown().await;
}

#[tokio::test]
async fn token_headers_revocation_expiry_and_spoofed_attribution() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let expected = identity();
    let capability = harness.tokens.start_session(expected.clone(), Some("trusted-project".into()))
        .unwrap();
    for header in ["Authorization", "x-api-key", "x-goog-api-key"] {
        let value = if header == "Authorization" {
            format!("Bearer {}", capability.token().secret.as_str())
        } else {
            capability.token().secret.to_string()
        };
        let response = reqwest::Client::new()
            .post(harness.url("/v1/chat/completions"))
            .header(header, value)
            .header("x-thread-id", "forged-thread")
            .header("x-project-id", "forged-project")
            .header("x-session-id", "forged-session")
            .header("x-task-id", "forged-task")
            .header("x-subagent-id", "forged-subagent")
            .header("anthropic-version", "2023-06-01")
            .header("anthropic-beta", "fine-grained-tool-streaming-2025-05-14")
            .header("anthropic-beta", "mid-conversation-output-config-2026-07-01")
            .body(r#"{"model":"m","messages":[]}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let requests = harness.executor.requests.lock();
        let (actual, request, _) = requests.last().unwrap();
        assert_eq!(actual.as_ref(), &expected);
        assert_eq!(request.project_id.as_deref(), Some("trusted-project"));
        assert!(request.subagent_hint.is_none());
        let root = noli_gateway::router::AffinityKey::for_caller(&expected, "managed-root");
        assert_eq!(request.affinity.as_ref(), Some(&root));
        assert_eq!(request.forward_headers.len(), 3);
        assert_eq!(request.forward_headers.get_all("anthropic-beta").iter().collect::<Vec<_>>(),
            ["fine-grained-tool-streaming-2025-05-14", "mid-conversation-output-config-2026-07-01"]);
        assert_eq!(request.forward_headers["anthropic-version"], "2023-06-01");
    }
    let response = harness
        .request(
            reqwest::Method::POST,
            "/v1/chat/completions",
            &capability.token().secret,
        )
        .header("x-api-key", capability.token().secret.as_str())
        .body(r#"{"model":"m","messages":[]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
    let ended_secret = capability.token().secret.clone();
    drop(capability);
    for secret in [&*ended_secret, &"x".repeat(43)] {
        let response = harness
            .request(reqwest::Method::POST, "/v1/chat/completions", secret)
            .body(r#"{"model":"m","messages":[]}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401);
    }
    let mut expiring = identity();
    expiring.scope.expires_ms = now_ms() + 100;
    let token = harness.tokens.mint(expiring);
    tokio::time::sleep(Duration::from_millis(110)).await;
    let response = harness
        .request(reqwest::Method::POST, "/v1/chat/completions", &token.secret)
        .body(r#"{"model":"m","messages":[]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
    assert_eq!(harness.executor.requests.lock().len(), 3);
}

#[tokio::test]
async fn scopes_and_cumulative_budget_reject_before_dispatch() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let mut scoped = identity();
    scoped.scope.models = Some(BTreeSet::from(["allowed".to_owned()]));
    scoped.scope.budget_usd_micros = Some(10);
    let token = harness.tokens.mint(scoped);
    let response = harness
        .request(reqwest::Method::POST, "/v1/chat/completions", &token.secret)
        .body(r#"{"model":"forbidden","messages":[]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    let response = harness
        .request(
            reqwest::Method::POST,
            "/v1beta/models/forbidden:generateContent",
            &token.secret,
        )
        .body(r#"{"contents":[]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert_native(&body(response).await, WireProtocol::GeminiGenerate, 403);
    let response = harness
        .request(reqwest::Method::POST, "/v1/chat/completions", &token.secret)
        .body(r#"{"model":"allowed","messages":[]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let caller_identity = harness.executor.requests.lock()[0].0.clone();
    let caller = harness.tokens.caller(&caller_identity).unwrap();
    assert_eq!(caller.debit(7), 7);
    assert_eq!(caller.debit(3), 10);
    let response = harness
        .request(reqwest::Method::POST, "/v1/chat/completions", &token.secret)
        .body(r#"{"model":"allowed","messages":[]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 429);
    let mut zero = identity();
    zero.scope.budget_usd_micros = Some(0);
    let zero = harness.tokens.mint(zero);
    let response = harness
        .request(reqwest::Method::GET, "/v1/models", &zero.secret)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 429);
    assert_eq!(harness.executor.requests.lock().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn body_limit_is_413_before_dispatch_for_length_and_chunked_bodies() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let harness = Harness::start(true, false, Duration::from_secs(10));
    let token = harness.tokens.mint(identity());
    // Declared oversize is rejected without requiring its bytes.
    let mut socket = tokio::net::TcpStream::connect(harness.listener.addr())
        .await
        .unwrap();
    socket.write_all(format!("POST /v1/messages HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", token.secret.as_str(), BODY_LIMIT + 1).as_bytes()).await.unwrap();
    let mut response = Vec::new();
    socket.read_to_end(&mut response).await.unwrap();
    let response = String::from_utf8(response).unwrap();
    assert!(response.starts_with("HTTP/1.1 413"));
    assert!(response.contains("\"type\":\"error\""));
    // An unknown-length upload stays open after crossing the cap: rejection
    // must not wait for its terminating chunk. Read the framed HTTP response,
    // not TCP EOF, which can race a reset when an upload is rejected early.
    let upload =
        stream::once(async { Ok::<_, std::io::Error>(Bytes::from(vec![b' '; BODY_LIMIT + 1])) })
            .chain(stream::pending());
    let response = harness
        .request(reqwest::Method::POST, "/v1/chat/completions", &token.secret)
        .body(reqwest::Body::wrap_stream(upload))
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 413);
    assert_native(&body(response).await, WireProtocol::OpenAiChat, 413);
    assert!(harness.executor.requests.lock().is_empty());
}

#[tokio::test]
async fn concurrent_caller_limit_timeouts_and_revocation_cancel_execution() {
    let harness = Harness::start(true, true, Duration::from_millis(200));
    let token = harness.tokens.mint(background_identity());
    let first = harness
        .request(reqwest::Method::POST, "/v1/chat/completions", &token.secret)
        .body(r#"{"model":"m","messages":[]}"#);
    let first = tokio::spawn(async move { first.send().await.unwrap() });
    tokio::time::timeout(Duration::from_secs(1), async {
        while harness.executor.requests.lock().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let response = harness
        .request(reqwest::Method::POST, "/v1/chat/completions", &token.secret)
        .body(r#"{"model":"m","messages":[]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 429);
    assert_eq!(first.await.unwrap().status(), 504);
    assert!(harness.executor.requests.lock()[0].2.is_cancelled());
    let second = harness
        .request(reqwest::Method::POST, "/v1/messages", &token.secret)
        .body(r#"{"model":"m","messages":[]}"#);
    let second = tokio::spawn(async move { second.send().await.unwrap() });
    tokio::time::timeout(Duration::from_secs(1), async {
        while harness.executor.requests.lock().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    harness.tokens.revoke(&token.id);
    assert_eq!(second.await.unwrap().status(), 401);
    assert!(harness.executor.requests.lock()[1].2.is_cancelled());
}

#[tokio::test]
async fn raw_stream_compact_and_endpoint_operations_are_preserved() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let lease = harness.tokens.start_session(identity(), None).unwrap();
    let token = lease.token();
    let compact = r#"{"id":"resp_compact","output":[{"type":"compaction","encrypted_content":"opaque-test-payload"}]}"#;
    harness
        .executor
        .replies
        .lock()
        .push(vec![ClientChunk::Raw(Bytes::from(compact))]);
    let input = r#"{ "model":"m", "input":[{"role":"user","content":"hello"}] }"#;
    let response = harness
        .request(
            reqwest::Method::POST,
            "/v1/responses/compact",
            &token.secret,
        )
        .body(input)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.unwrap(), compact);
    assert!(matches!(
        harness.executor.requests.lock()[0].1.operation,
        ClientOperation::ResponsesCompact(_)
    ));
    assert_eq!(
        &harness.executor.requests.lock()[0].1.body[..],
        input.as_bytes()
    );
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\ndata: [DONE]\n\n";
    harness
        .executor
        .replies
        .lock()
        .push(vec![ClientChunk::Raw(Bytes::from(sse))]);
    let response = harness
        .request(reqwest::Method::POST, "/v1/chat/completions", &token.secret)
        .body(r#"{"model":"m","messages":[],"stream":true}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    assert_eq!(response.text().await.unwrap(), sse);
    let response = harness.registered_request(reqwest::Method::POST, "/v1/messages/count_tokens", &lease, r#"{"model":"m","messages":[]}"#)
        .send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert!(matches!(
        harness.executor.requests.lock()[2].1.operation,
        ClientOperation::CountTokens(_)
    ));
    for path in ["/v1/models", "/v1beta/models"] {
        assert_eq!(
            harness
                .request(reqwest::Method::GET, path, &token.secret)
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert!(matches!(
            harness.executor.requests.lock().last().unwrap().1.operation,
            ClientOperation::ListModels
        ));
    }
}

#[tokio::test]
async fn canonical_stream_and_buffered_response_are_protocol_encoded() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let token = harness.tokens.mint(identity());
    for streaming in [false, true] {
        harness.executor.replies.lock().push(vec![
            ClientChunk::Event(StreamEvent::Start {
                response_id: Some("reply".into()),
                model: "m".into(),
            }),
            ClientChunk::Event(StreamEvent::TextDelta {
                index: 0,
                text: "hello".into(),
            }),
            ClientChunk::Event(StreamEvent::Stop(StopReason::EndTurn)),
        ]);
        let response = harness
            .request(reqwest::Method::POST, "/v1/chat/completions", &token.secret)
            .body(json!({"model":"m","messages":[],"stream":streaming}).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        if streaming {
            let text = response.text().await.unwrap();
            assert!(text.contains("hello"));
            assert!(text.contains("[DONE]"));
        } else {
            let response = body(response).await;
            let content = &response["choices"][0]["message"]["content"];
            assert!(content == "hello" || content == &json!([{"type":"text","text":"hello"}]));
        }
    }
}

#[tokio::test]
async fn websocket_auth_dispatch_and_revoked_connection() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let url = format!("ws://{}/v1/responses", harness.listener.addr());
    let failure = tokio_tungstenite::connect_async(&url).await.unwrap_err();
    match failure {
        tokio_tungstenite::tungstenite::Error::Http(response) => assert_eq!(response.status(), 401),
        other => panic!("unexpected failure {other}"),
    }
    let token = harness.tokens.mint(identity());
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("x-api-key", token.secret.parse().unwrap());
    harness
        .executor
        .replies
        .lock()
        .push(vec![ClientChunk::Raw(Bytes::from_static(
            b"{\"type\":\"response.completed\",\"response\":{\"id\":\"reply\"}}",
        ))]);
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket
        .send(Message::Text(
            r#"{"type":"response.create","model":"m","input":[]}"#.into(),
        ))
        .await
        .unwrap();
    let message = socket.next().await.unwrap().unwrap().into_text().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&message).unwrap()["type"],
        "response.completed"
    );
    assert_eq!(
        harness.executor.requests.lock()[0].1.transport,
        ClientTransport::WebSocket
    );
    harness.tokens.revoke(&token.id);
    let close = tokio::time::timeout(Duration::from_secs(1), socket.next())
        .await
        .unwrap();
    assert!(matches!(close, None | Some(Ok(Message::Close(_)))));
}

#[tokio::test]
async fn pool_exhaustion_has_retry_after_and_internal_client_keeps_attribution() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let lease = harness.tokens.start_session(identity(), None).unwrap();
    harness
        .executor
        .replies
        .lock()
        .push(vec![ClientChunk::Event(StreamEvent::Error(
            GatewayError::PoolExhausted {
                reason: noli_gateway::PoolExhaustionReason::QuotaExhausted,
                model: "m".into(),
                next_available_ms: Some(now_ms() + 5_000),
                accounts: Vec::new(),
            },
        ))]);
    let response = harness.registered_request(reqwest::Method::POST, "/v1/messages", &lease, r#"{"model":"m","messages":[]}"#)
        .send().await.unwrap();
    assert_eq!(response.status(), 429);
    assert!(
        response.headers()["retry-after"]
            .to_str()
            .unwrap()
            .parse::<u32>()
            .unwrap()
            > 0
    );
    assert_native(&body(response).await, WireProtocol::AnthropicMessages, 429);
    let client = GatewayClient::new(
        MachineId::new("local"),
        harness.tokens.clone(),
        harness.slot.clone(),
        harness.cancel.clone(),
        Duration::from_secs(5),
    );
    let request: CanonicalRequest = noli_gateway::protocol::parse_request(
        WireProtocol::OpenAiResponses,
        br#"{"model":"ignored","input":"title this"}"#,
        None,
    )
    .unwrap();
    let mut stream = client
        .complete(
            Component::ThreadTitle,
            "task-title".into(),
            RoleOrModel::Role(RoleName::new("title")),
            request,
        )
        .unwrap();
    assert!(stream.items.next().await.is_some());
    let (caller, request, cancel) = harness.executor.requests.lock().last().unwrap().clone();
    assert_eq!(caller.machine, MachineId::new("local"));
    assert_eq!(
        caller.kind,
        CallerKind::Background {
            component: Component::ThreadTitle,
            task_id: "task-title".into()
        }
    );
    assert_eq!(request.transport, ClientTransport::Internal);
    assert_eq!(request.role.unwrap().as_str(), "title");
    assert!(request.operation.canonical().unwrap().model.is_empty());
    drop(stream);
    assert!(cancel.is_cancelled());
    tokio::time::timeout(Duration::from_secs(1), async {
        while harness.tokens.caller(&caller).is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("pump releases the background capability independently of response polling");
}

#[tokio::test]
async fn malformed_bodies_methods_and_unpublished_routes_stay_protocol_native() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let lease = harness.tokens.start_session(identity(), None).unwrap();
    let token = lease.token();
    for (path, protocol) in [
        ("/v1/chat/completions", WireProtocol::OpenAiChat),
        ("/v1/messages", WireProtocol::AnthropicMessages),
        ("/v1/images/generations", WireProtocol::OpenAiResponses),
        ("/v1/images/edits", WireProtocol::OpenAiResponses),
        (
            "/v1beta/models/m:generateContent",
            WireProtocol::GeminiGenerate,
        ),
    ] {
        let response = harness.registered_request(reqwest::Method::POST, path, &lease, "not-json")
            .send().await.unwrap();
        assert_eq!(response.status(), 400);
        assert_native(&body(response).await, protocol, 400);
        let response = harness
            .request(reqwest::Method::DELETE, path, &token.secret)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 405);
        assert_native(&body(response).await, protocol, 405);
    }
    for path in ["/v1beta/models/m:unknown", "/v1/responses/unknown"] {
        assert_eq!(
            harness
                .request(reqwest::Method::POST, path, &token.secret)
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
    }
    assert!(harness.executor.requests.lock().is_empty());
}

#[tokio::test]
async fn slow_body_times_out_without_dispatch_and_disconnect_cancels_inflight() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let harness = Harness::start(true, true, Duration::from_millis(150));
    let token = harness.tokens.mint(identity());
    let mut socket = tokio::net::TcpStream::connect(harness.listener.addr())
        .await
        .unwrap();
    socket.write_all(format!("POST /v1/messages HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nContent-Length: 100\r\nConnection: close\r\n\r\n", token.secret.as_str()).as_bytes()).await.unwrap();
    let mut response = Vec::new();
    socket.read_to_end(&mut response).await.unwrap();
    assert!(response.starts_with(b"HTTP/1.1 408"));
    assert!(harness.executor.requests.lock().is_empty());
    let input = r#"{"model":"m","messages":[]}"#;
    let mut socket = tokio::net::TcpStream::connect(harness.listener.addr())
        .await
        .unwrap();
    socket.write_all(format!("POST /v1/chat/completions HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\n\r\n{input}", token.secret.as_str(), input.len()).as_bytes()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while harness.executor.requests.lock().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let cancellation = harness.executor.requests.lock()[0].2.clone();
    drop(socket);
    tokio::time::timeout(Duration::from_secs(1), cancellation.cancelled())
        .await
        .unwrap();
}

#[tokio::test]
async fn websocket_not_ready_invalid_upgrade_and_scope_fail_before_dispatch() {
    let harness = Harness::start(false, false, Duration::from_secs(5));
    let token = harness.tokens.mint(identity());
    let mut request = format!("ws://{}/v1/responses", harness.listener.addr())
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", token.secret.as_str()).parse().unwrap(),
    );
    match tokio_tungstenite::connect_async(request).await.unwrap_err() {
        tokio_tungstenite::tungstenite::Error::Http(response) => {
            assert_eq!(response.status(), 503);
            let body: Value = serde_json::from_slice(response.body().as_ref().unwrap()).unwrap();
            assert_eq!(body["error"]["message"], "gateway not ready");
        }
        other => panic!("unexpected upgrade failure: {other}"),
    }
    harness.slot.install(harness.executor.clone());
    let response = harness
        .request(reqwest::Method::GET, "/v1/responses", &token.secret)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    assert_native(&body(response).await, WireProtocol::OpenAiResponses, 400);
    let mut scoped = identity();
    scoped.scope.models = Some(BTreeSet::from(["allowed".into()]));
    let token = harness.tokens.mint(scoped);
    let mut request = format!("ws://{}/v1/responses", harness.listener.addr())
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("x-goog-api-key", token.secret.parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket
        .send(Message::Text(
            r#"{"type":"response.create","model":"forbidden","input":[]}"#.into(),
        ))
        .await
        .unwrap();
    let message = socket.next().await.unwrap().unwrap().into_text().unwrap();
    let error: Value = serde_json::from_str(&message).unwrap();
    assert_eq!(error["type"], "error");
    assert_eq!(error["status"], 403);
    assert!(harness.executor.requests.lock().is_empty());
}

#[tokio::test]
async fn internal_not_ready_and_runtime_shutdown_are_fail_closed() {
    let harness = Harness::start(false, false, Duration::from_secs(5));
    let client = GatewayClient::new(
        MachineId::new("local"),
        harness.tokens.clone(),
        harness.slot.clone(),
        harness.cancel.clone(),
        Duration::from_secs(5),
    );
    let request = noli_gateway::protocol::parse_request(
        WireProtocol::OpenAiResponses,
        br#"{"model":"m","input":"message"}"#,
        None,
    )
    .unwrap();
    assert!(matches!(
        client.complete(
            Component::CommitMessage,
            "commit".into(),
            RoleOrModel::Model("m".into()),
            request
        ),
        Err(noli_server::gateway::internal::DispatchError::NotReady)
    ));
    let dir = tempfile::tempdir().unwrap();
    let service = noli_server::gateway::GatewayService::open(
        dir.path(),
        Arc::new(noli_server::secrets::FileStore::new(
            dir.path().join("secrets.json"),
        )),
    )
    .unwrap();
    service.start();
    let token = service.tokens().mint(identity());
    assert!(service.listener_addr().unwrap().ip().is_loopback());
    service.shutdown();
    assert!(service.tokens().verify(&token.secret).is_none());
    assert!(service.listener_addr().is_none());
    service.start();
    assert!(service.listener_addr().is_none());
}

#[tokio::test]
async fn websocket_size_cap_is_native_413_without_dispatch() {
    let harness = Harness::start(true, false, Duration::from_secs(10));
    let token = harness.tokens.mint(identity());
    let mut request = format!("ws://{}/v1/responses", harness.listener.addr())
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("x-api-key", token.secret.parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    // The server rejects from the frame length, before buffering/JSON parsing.
    let _ = socket
        .send(Message::Text("x".repeat(BODY_LIMIT + 1).into()))
        .await;
    let response = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let error: Value = serde_json::from_str(&response.into_text().unwrap()).unwrap();
    assert_eq!(error["type"], "error");
    assert_eq!(error["status"], 413);
    assert!(harness.executor.requests.lock().is_empty());
}

#[tokio::test]
async fn gemini_url_scope_stream_mode_and_exact_body_limit_are_preserved() {
    let harness = Harness::start(true, false, Duration::from_secs(10));
    let mut scoped = identity();
    scoped.scope.models = Some(BTreeSet::from(["family/model".into()]));
    let token = harness.tokens.mint(scoped);
    for (action, streaming) in [("generateContent", false), ("streamGenerateContent", true)] {
        let response = harness
            .request(
                reqwest::Method::POST,
                &format!("/v1beta/models/family%2Fmodel:{action}?alt=sse"),
                &token.secret,
            )
            .body(r#"{"contents":[]}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.headers()["content-type"],
            if streaming {
                "text/event-stream"
            } else {
                "application/json"
            }
        );
        let requests = harness.executor.requests.lock();
        let canonical = requests.last().unwrap().1.operation.canonical().unwrap();
        assert_eq!(canonical.model, "family/model");
        assert_eq!(canonical.stream, streaming);
    }
    let mut exact = r#"{"model":"family/model","messages":[]}"#.to_owned();
    exact.extend(std::iter::repeat_n(' ', BODY_LIMIT - exact.len()));
    let response = harness
        .request(reqwest::Method::POST, "/v1/chat/completions", &token.secret)
        .body(exact)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(harness.executor.requests.lock().len(), 3);
}

#[tokio::test]
async fn every_generation_surface_preserves_raw_response_and_caller() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let expected = identity();
    let lease = harness.tokens.start_session(expected.clone(), None).unwrap();
    for (path, input, protocol, output) in [
        (
            "/v1/chat/completions",
            r#"{"model":"m","messages":[]}"#,
            WireProtocol::OpenAiChat,
            r#"{"id":"chat","choices":[{"message":{"role":"assistant","content":"hello"}}]}"#,
        ),
        (
            "/v1/responses",
            r#"{"model":"m","input":[]}"#,
            WireProtocol::OpenAiResponses,
            r#"{"id":"response","output":[{"type":"message","content":[{"type":"output_text","text":"hello"}]}]}"#,
        ),
        (
            "/v1/messages",
            r#"{"model":"m","messages":[],"max_tokens":20}"#,
            WireProtocol::AnthropicMessages,
            r#"{"id":"msg","type":"message","content":[{"type":"text","text":"hello"}]}"#,
        ),
        (
            "/v1beta/models/m:generateContent",
            r#"{"contents":[]}"#,
            WireProtocol::GeminiGenerate,
            r#"{"candidates":[{"content":{"parts":[{"text":"hello"}],"role":"model"}}]}"#,
        ),
    ] {
        harness
            .executor
            .replies
            .lock()
            .push(vec![ClientChunk::Raw(Bytes::from_static(
                output.as_bytes(),
            ))]);
        let response = harness.registered_request(reqwest::Method::POST, path, &lease, input)
            .send().await.unwrap();
        assert_eq!(response.status(), 200, "{path}");
        assert_eq!(response.text().await.unwrap(), output);
        let requests = harness.executor.requests.lock();
        let (caller, request, _) = requests.last().unwrap();
        assert_eq!(caller.as_ref(), &expected);
        assert_eq!(request.protocol, protocol);
        assert_eq!(&request.body[..], input.as_bytes());
    }
}

#[tokio::test]
async fn concurrency_limit_is_per_caller_not_global() {
    let harness = Harness::start(true, true, Duration::from_secs(5));
    let first = harness.tokens.mint(identity());
    let mut other = identity();
    if let CallerKind::ManagedSession { binding_id, .. } = &mut other.kind {
        *binding_id = "other".into();
    }
    let second = harness.tokens.mint(other);
    let mut calls = Vec::new();
    for token in [&first, &second] {
        let request = harness
            .request(reqwest::Method::POST, "/v1/chat/completions", &token.secret)
            .body(r#"{"model":"m","messages":[]}"#);
        calls.push(tokio::spawn(async move { request.send().await.unwrap() }));
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        while harness.executor.requests.lock().len() != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    harness.cancel.cancel();
    for call in calls {
        assert_eq!(call.await.unwrap().status(), 502);
    }
    assert!(
        harness
            .executor
            .requests
            .lock()
            .iter()
            .all(|(_, _, cancel)| cancel.is_cancelled())
    );
}

#[tokio::test]
async fn streaming_admission_is_held_until_body_drop() {
    struct StreamingExecutor {
        calls: Mutex<Vec<CancellationToken>>,
    }
    impl Executor for StreamingExecutor {
        fn run(
            &self,
            _: Arc<CallerIdentity>,
            _: ClientRequest,
            cancel: CancellationToken,
        ) -> ClientStream {
            self.calls.lock().push(cancel.clone());
            ClientStream {
                items: stream::once(async {
                    ClientChunk::Raw(Bytes::from_static(b"data: {\"ready\":true}\n\n"))
                })
                .chain(stream::pending())
                .take_until(cancel.cancelled_owned())
                .boxed(),
            }
        }
    }
    let harness = Harness::start(false, false, Duration::from_secs(10));
    let executor = Arc::new(StreamingExecutor {
        calls: Mutex::new(Vec::new()),
    });
    harness.slot.install(executor.clone());
    let token = harness.tokens.mint(background_identity());
    let request = || {
        harness
            .request(reqwest::Method::POST, "/v1/chat/completions", &token.secret)
            .body(r#"{"model":"m","messages":[],"stream":true}"#)
    };
    let mut first = request().send().await.unwrap();
    assert_eq!(first.status(), 200);
    assert!(first.chunk().await.unwrap().is_some());
    assert_eq!(request().send().await.unwrap().status(), 429);
    let cancel = executor.calls.lock()[0].clone();
    drop(first);
    tokio::time::timeout(Duration::from_secs(1), cancel.cancelled())
        .await
        .unwrap();
    assert_eq!(request().send().await.unwrap().status(), 200);
    assert_eq!(executor.calls.lock().len(), 2);
}

#[tokio::test]
async fn ambiguous_models_cannot_bypass_scope_through_passthrough() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let mut caller = identity();
    caller.scope.models = Some(BTreeSet::from(["allowed".into()]));
    let token = harness.tokens.mint(caller);
    for input in [
        r#"{"model":"forbidden","model":"allowed","messages":[]}"#,
        r#"{"model":"allowed","model":"forbidden","messages":[]}"#,
    ] {
        let response = harness
            .request(reqwest::Method::POST, "/v1/chat/completions", &token.secret)
            .body(input)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
    }
    let response = harness
        .request(
            reqwest::Method::POST,
            "/v1beta/models/forbidden:generateContent",
            &token.secret,
        )
        .body(r#"{"model":"allowed","contents":[]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    assert!(harness.executor.requests.lock().is_empty());
}

#[tokio::test]
async fn deadline_cancels_executor_even_when_internal_consumer_stops_polling() {
    let harness = Harness::start(true, true, Duration::from_secs(5));
    let client = GatewayClient::new(
        MachineId::new("local"),
        harness.tokens.clone(),
        harness.slot.clone(),
        harness.cancel.clone(),
        Duration::from_millis(30),
    );
    let request = noli_gateway::protocol::parse_request(
        WireProtocol::OpenAiResponses,
        br#"{"model":"m","input":"commit"}"#,
        None,
    )
    .unwrap();
    let response = client
        .complete(
            Component::CommitMessage,
            "deadline-task".into(),
            RoleOrModel::Model("m".into()),
            request,
        )
        .unwrap();
    let cancellation = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if let Some(request) = harness.executor.requests.lock().first() { break request.2.clone(); }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), cancellation.cancelled())
        .await
        .unwrap();
    // Cancellation was independent of polling or dropping the returned stream.
    drop(response);
}

#[tokio::test]
async fn responses_item_identity_survives_http_and_websocket_encoding() {
    use noli_gateway::canonical::{ContentPart, RawJson};

    let harness = Harness::start(true, false, Duration::from_secs(5));
    let token = harness.tokens.mint(identity());
    let item = json!({"type":"function_call","id":"fc_native","call_id":"call_native","name":"inspect","arguments":"{\"path\":\"src\"}","status":"completed"});
    let events = [
        StreamEvent::Start {
            response_id: Some("resp_native".into()),
            model: "m".into(),
        },
        StreamEvent::ContentBlockId {
            index: 0,
            protocol: WireProtocol::OpenAiResponses,
            id: "fc_native".into(),
        },
        StreamEvent::ToolCallStart {
            index: 0,
            id: "call_native".into(),
            name: "inspect".into(),
        },
        StreamEvent::ToolCallArgsDelta {
            index: 0,
            json_fragment: "{\"path\":\"src\"}".into(),
        },
        StreamEvent::ToolCallEnd { index: 0 },
        StreamEvent::ContentBlock {
            index: 0,
            content: ContentPart::ProviderNative {
                protocol: WireProtocol::OpenAiResponses,
                raw: RawJson::from_value(&item).unwrap(),
            },
        },
        StreamEvent::Stop(StopReason::ToolUse),
    ];
    for transport in ["buffered", "sse", "websocket"] {
        harness
            .executor
            .replies
            .lock()
            .push(events.iter().cloned().map(ClientChunk::Event).collect());
        let frames: Vec<Value> = if transport == "websocket" {
            let mut request = format!("ws://{}/v1/responses", harness.listener.addr())
                .into_client_request()
                .unwrap();
            request
                .headers_mut()
                .insert("x-api-key", token.secret.parse().unwrap());
            let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
            socket
                .send(Message::Text(
                    r#"{"type":"response.create","model":"m","input":[]}"#.into(),
                ))
                .await
                .unwrap();
            let mut frames = Vec::new();
            loop {
                let message = tokio::time::timeout(Duration::from_secs(2), socket.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                let frame: Value = serde_json::from_str(&message.into_text().unwrap()).unwrap();
                let terminal = frame["type"] == "response.completed";
                assert_ne!(frame["type"], "error");
                frames.push(frame);
                if terminal {
                    break;
                }
            }
            socket.close(None).await.unwrap();
            frames
        } else {
            let response = harness
                .request(reqwest::Method::POST, "/v1/responses", &token.secret)
                .json(&json!({"model":"m","input":[],"stream":transport == "sse"}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            if transport == "buffered" {
                assert_eq!(body(response).await["output"], json!([item]));
                continue;
            }
            response
                .text()
                .await
                .unwrap()
                .lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        };
        let added = frames
            .iter()
            .find(|frame| frame["type"] == "response.output_item.added")
            .unwrap();
        assert_eq!(added["item"]["id"], "fc_native");
        let delta = frames
            .iter()
            .find(|frame| frame["type"] == "response.function_call_arguments.delta")
            .unwrap();
        assert_eq!(delta["item_id"], "fc_native");
        let done = frames
            .iter()
            .find(|frame| frame["type"] == "response.output_item.done")
            .unwrap();
        assert_eq!(done["item"], item);
        let completed = frames
            .iter()
            .filter(|frame| frame["type"] == "response.completed")
            .collect::<Vec<_>>();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0]["response"]["output"], json!([item]));
    }
}

fn codex_native_chunks(id: &str) -> (Vec<ClientChunk>, Value) {
    let reasoning = json!({"type":"reasoning","id":"rs_fixture","summary":[{"type":"summary_text","text":"Inspect carefully"}],"encrypted_content":"fixture-encrypted-reasoning"});
    let tool = json!({"type":"function_call","id":"fc_fixture","status":"completed","call_id":"call_fixture","name":"inspect","arguments":"{\"path\":\"src\"}"});
    let native = vec![
        json!({"type":"response.created","response":{"id":id,"model":"gpt-5.4","status":"in_progress","output":[]}}),
        json!({"type":"response.output_item.added","output_index":0,"item":{"type":"reasoning","id":"rs_fixture","summary":[]}}),
        json!({"type":"response.reasoning_summary_part.added","output_index":0,"item_id":"rs_fixture","summary_index":0,"part":{"type":"summary_text","text":""}}),
        json!({"type":"response.reasoning_summary_text.delta","output_index":0,"item_id":"rs_fixture","summary_index":0,"delta":"Inspect carefully"}),
        json!({"type":"response.output_item.done","output_index":0,"item":reasoning}),
        json!({"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","id":"fc_fixture","status":"in_progress","call_id":"call_fixture","name":"inspect","arguments":""}}),
        json!({"type":"response.function_call_arguments.delta","output_index":1,"item_id":"fc_fixture","delta":"{\"path\":\"src\"}"}),
        json!({"type":"response.function_call_arguments.done","output_index":1,"item_id":"fc_fixture","arguments":"{\"path\":\"src\"}"}),
        json!({"type":"response.output_item.done","output_index":1,"item":tool}),
    ];
    let mut chunks = Vec::new();
    for (sequence, mut frame) in native.into_iter().enumerate() {
        frame["sequence_number"] = json!(sequence);
        chunks.push(ClientChunk::Raw(Bytes::from(format!(" {frame}\n"))));
    }
    let terminal = json!({"type":"response.completed","sequence_number":9,"response":{"id":id,"model":"gpt-5.4","status":"completed","output":[reasoning,tool]}});
    (chunks, terminal)
}

#[tokio::test]
async fn websocket_raw_progress_and_canonical_keepalive_error_share_response_sequence() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let token = harness.tokens.mint(identity());
    let mut request = format!("ws://{}/codex/responses", harness.listener.addr())
        .into_client_request()
        .unwrap();
    request.headers_mut().insert("x-api-key", token.secret.parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    for error in [false, true] {
        let id = if error { "resp_error" } else { "resp_success" };
        let (mut chunks, terminal) = codex_native_chunks(id);
        let exact: Vec<_> = chunks.iter().map(|chunk| match chunk {
            ClientChunk::Raw(bytes) => bytes.clone(),
            _ => unreachable!(),
        }).collect();
        chunks.push(ClientChunk::Event(StreamEvent::Keepalive));
        chunks.push(if error {
            ClientChunk::Event(StreamEvent::Error(GatewayError::Upstream { class: noli_gateway::canonical::ErrorClass::InvalidRequest,
            status: 400,
            retry_after_ms: None, diagnostic: None }))
        } else {
            ClientChunk::Raw(Bytes::from(terminal.to_string()))
        });
        harness.executor.replies.lock().push(chunks);
        socket.send(Message::Text(r#"{"type":"response.create","model":"gpt-5.4","input":[]}"#.into())).await.unwrap();
        let mut last_sequence = None;
        for position in 0..11 {
            let message = tokio::time::timeout(Duration::from_secs(2), socket.next()).await.unwrap().unwrap().unwrap();
            let text = message.into_text().unwrap();
            let frame: Value = serde_json::from_str(&text).unwrap();
            if position < exact.len() {
                assert_eq!(text.as_bytes(), &exact[position][..]);
            }
            if let Some(sequence) = frame["sequence_number"].as_u64() {
                assert!(last_sequence.is_none_or(|last| sequence > last), "nonmonotonic frame: {frame}");
                last_sequence = Some(sequence);
            }
            if position == 9 {
                assert_eq!(frame["type"], "ping");
                assert!(frame.get("sequence_number").is_none());
            } else if position == 10 {
                assert_eq!(frame["sequence_number"], 9);
                if error {
                    assert_eq!(frame["type"], "error");
                    assert_eq!(frame["error"]["type"], "invalid_request_error");
                } else {
                    assert_eq!(frame, terminal);
                }
            }
        }
    }
    assert_eq!(harness.executor.requests.lock().len(), 2);
    socket.close(None).await.unwrap();
    harness.listener.shutdown().await;
}

#[tokio::test]
#[ignore = "requires Bun and certified SDK 18.8.7 selected by NOLI_OMP_SDK_ROOT"]
async fn codex_certified_websocket_consumer_preserves_native_progress_without_replay() {
    use tokio::io::AsyncWriteExt;
    let harness = Harness::start(true, false, Duration::from_secs(30));
    let capability = harness.tokens.start_session(identity(), None).unwrap();
    let mut replies = Vec::new();
    for (id, error) in [("resp_first", false), ("resp_second", false), ("resp_error", true)] {
        let (mut chunks, terminal) = codex_native_chunks(id);
        chunks.push(ClientChunk::Event(StreamEvent::Keepalive));
        chunks.push(if error {
            ClientChunk::Event(StreamEvent::Error(GatewayError::Upstream { class: noli_gateway::canonical::ErrorClass::InvalidRequest,
            status: 400,
            retry_after_ms: None, diagnostic: None }))
        } else {
            ClientChunk::Raw(Bytes::from(terminal.to_string()))
        });
        replies.push(chunks);
    }
    replies.reverse();
    *harness.executor.replies.lock() = replies;
    let home = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new("bun")
        .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/gateway_codex_stream.ts"))
        .arg(std::env::var_os("NOLI_OMP_SDK_ROOT").expect("NOLI_OMP_SDK_ROOT"))
        .current_dir(home.path())
        .env("HOME", home.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn().unwrap();
    let input = json!({"base_url":format!("http://{}",harness.listener.addr()),"token":capability.token().secret.as_str(),"expected":["resp_first","resp_second","error"]});
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.to_string().as_bytes()).await.unwrap();
    drop(stdin);
    let output = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output()).await.unwrap().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["sdk"], "18.8.7");
    assert_eq!(result["results"].as_array().unwrap().len(), 3);
    assert_eq!(harness.executor.requests.lock().len(), 3, "accepted responses must never replay");
    harness.listener.shutdown().await;
}

#[tokio::test]
async fn managed_and_background_requests_persist_trusted_attribution() {
    use noli_gateway::ids::RequestId;
    use noli_gateway::ledger::store::GatewayStore;
    use noli_gateway::ledger::{Ledger, NewRequest, RequestOutcome, RequestStatus};

    // Only the test executor supplies inference; attribution uses the real #82
    // ledger through the same Executor contract as the listener/internal client.
    struct RecordingExecutor(Arc<GatewayStore>);
    impl Executor for RecordingExecutor {
        fn run(
            &self,
            caller: Arc<CallerIdentity>,
            request: ClientRequest,
            _: CancellationToken,
        ) -> ClientStream {
            let store = self.0.clone();
            ClientStream {
                items: stream::once(async move {
                    let model = request.operation.canonical().unwrap().model.clone();
                    let id = store
                        .begin_request(NewRequest {
                            id: RequestId::generate(),
                            origin: caller.machine.clone(),
                            caller: (*caller).clone(),
                            subagent_hint: request.subagent_hint,
                            project_id: request.project_id,
                            fleet_project_id: None,
                            client_protocol: request.protocol,
                            requested_model: model.clone(),
                            resolved_model: Some(model.clone()),
                            created_ms: now_ms(),
                        })
                        .await
                        .unwrap();
                    store
                        .finish_request(
                            &id,
                            RequestOutcome {
                                status: RequestStatus::Succeeded,
                                resolved_model: Some(model.clone()),
                                first_byte_ms: Some(now_ms()),
                                finished_ms: now_ms(),
                            },
                        )
                        .await
                        .unwrap();
                    stream::iter([
                        ClientChunk::Event(StreamEvent::Start {
                            response_id: Some(id.to_string()),
                            model,
                        }),
                        ClientChunk::Event(StreamEvent::TextDelta {
                            index: 0,
                            text: "accounted".into(),
                        }),
                        ClientChunk::Event(StreamEvent::Stop(StopReason::EndTurn)),
                    ])
                })
                .flatten()
                .boxed(),
            }
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let harness = Harness::start(false, false, Duration::from_secs(5));
    harness
        .slot
        .install(Arc::new(RecordingExecutor(store.clone())));
    let capability = harness.tokens.start_session(identity(), Some("trusted-project".into()))
        .unwrap();
    for streaming in [false, true] {
        let response = harness.request(reqwest::Method::POST, "/v1/chat/completions", &capability.token().secret)
            .header("x-thread-id", "forged-thread").header("x-project-id", "forged-project")
            .header("x-session-id", "forged-session").header("x-subagent-id", "forged-subagent")
            .header("x-task-id", "forged-task")
            .json(&json!({"model":"m","messages":[{"role":"user","content":"hello"}],"stream":streaming}))
            .send().await.unwrap();
        assert_eq!(response.status(), 200);
        let output = response.text().await.unwrap();
        assert!(output.contains("accounted"));
        if streaming {
            assert!(output.contains("[DONE]"));
        }
    }
    let client = GatewayClient::new(
        MachineId::new("origin"),
        harness.tokens.clone(),
        harness.slot.clone(),
        harness.cancel.clone(),
        Duration::from_secs(5),
    );
    let request = noli_gateway::protocol::parse_request(
        WireProtocol::OpenAiResponses,
        br#"{"model":"m","input":"commit"}"#,
        None,
    )
    .unwrap();
    let chunks = client
        .complete(
            Component::CommitMessage,
            "trusted-task".into(),
            RoleOrModel::Model("m".into()),
            request,
        )
        .unwrap()
        .items
        .collect::<Vec<_>>()
        .await;
    assert!(matches!(
        chunks.last(),
        Some(ClientChunk::Event(StreamEvent::Stop(StopReason::EndTurn)))
    ));
    let ended_token = capability.token().secret.clone();
    drop(capability);
    assert_eq!(
        harness
            .request(reqwest::Method::POST, "/v1/chat/completions", &ended_token)
            .body(r#"{"model":"m","messages":[]}"#)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    harness.listener.shutdown().await;
    harness.slot.clear();
    drop(store);
    let reopened = GatewayStore::open(dir.path()).unwrap();
    let conn = rusqlite::Connection::open(reopened.path()).unwrap();
    let mut statement = conn.prepare("SELECT origin_machine, caller_kind, thread_id, binding_id, native_session_id, project_id, subagent_hint, component, task_id, status, requested_model FROM requests ORDER BY rowid").unwrap();
    let rows = statement
        .query_map([], |row| {
            Ok((0..11)
                .map(|column| row.get::<_, Option<String>>(column))
                .collect::<Result<Vec<_>, _>>()
                .unwrap())
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        rows.len(),
        3,
        "ended-session rejection creates no request row"
    );
    for row in &rows[..2] {
        assert_eq!(row[0].as_deref(), Some("origin"));
        assert_eq!(
            serde_json::from_str::<CallerKind>(row[1].as_ref().unwrap()).unwrap(),
            identity().kind
        );
        assert_eq!(
            row[2..7],
            [
                Some("thread".into()),
                Some("binding".into()),
                Some("native".into()),
                Some("trusted-project".into()),
                None
            ]
        );
        assert_eq!(row[7..9], [None, None]);
    }
    let background = &rows[2];
    assert_eq!(background[0].as_deref(), Some("origin"));
    assert_eq!(
        serde_json::from_str::<CallerKind>(background[1].as_ref().unwrap()).unwrap(),
        CallerKind::Background {
            component: Component::CommitMessage,
            task_id: "trusted-task".into()
        }
    );
    assert_eq!(background[2..7], [None, None, None, None, None]);
    assert_eq!(background[7].as_deref(), Some("\"commit_message\""));
    assert_eq!(background[8].as_deref(), Some("trusted-task"));
    for row in rows {
        assert_eq!(row[9..11], [Some("succeeded".into()), Some("m".into())]);
    }
}

#[tokio::test]
async fn backpressured_http_releases_admission_at_deadline_without_client_reads() {
    use tokio::io::AsyncWriteExt;

    struct ContinuousExecutor(Mutex<Vec<CancellationToken>>);
    impl Executor for ContinuousExecutor {
        fn run(
            &self,
            _: Arc<CallerIdentity>,
            request: ClientRequest,
            cancel: CancellationToken,
        ) -> ClientStream {
            self.0.lock().push(cancel.clone());
            let items = if matches!(request.operation, ClientOperation::ListModels) {
                stream::iter([ClientChunk::Raw(Bytes::from_static(b"{\"data\":[]}"))]).boxed()
            } else {
                stream::repeat(ClientChunk::Raw(Bytes::from(vec![b'x'; 256 * 1024]))).boxed()
            };
            ClientStream { items: items.take_until(cancel.cancelled_owned()).boxed() }
        }
    }
    let harness = Harness::start(false, false, Duration::from_millis(150));
    let executor = Arc::new(ContinuousExecutor(Mutex::new(Vec::new())));
    harness.slot.install(executor.clone());
    let token = harness.tokens.mint(identity());
    let mut stalled = tokio::net::TcpStream::connect(harness.listener.addr())
        .await
        .unwrap();
    let input = r#"{"model":"m","messages":[],"stream":true}"#;
    stalled.write_all(format!("POST /v1/chat/completions HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\n\r\n{input}", token.secret.as_str(), input.len()).as_bytes()).await.unwrap();
    // Keep this socket alive without ever reading; Hyper's body becomes blocked
    // after filling the TCP send buffer. Cancellation alone is not the oracle.
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let cancellation = executor.0.lock().first().cloned();
            if let Some(cancellation) = cancellation {
                cancellation.cancelled().await;
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(executor.0.lock().len(), 1);
    let response = harness
        .request(reqwest::Method::GET, "/v1/models", &token.secret)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        200,
        "expired response must release its caller permit before the stalled socket closes"
    );
    assert_eq!(body(response).await, json!({"data":[]}));
    assert_eq!(executor.0.lock().len(), 2);
    drop(stalled);
    harness.listener.shutdown().await;
}

#[tokio::test]
async fn incomplete_headers_close_at_configured_deadline_without_dispatch() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let harness = Harness::start(true, false, Duration::from_millis(100));
    let token = harness.tokens.mint(identity());
    let response = harness
        .request(reqwest::Method::GET, "/v1/models", &token.secret)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        200,
        "complete headers are a positive control"
    );
    let _ = response.bytes().await.unwrap();
    for prefix in [
        b"".as_slice(),
        b"GET /v1/models HTTP/1.1\r\nHost: localhost\r\n",
    ] {
        let mut socket = tokio::net::TcpStream::connect(harness.listener.addr())
            .await
            .unwrap();
        socket.write_all(prefix).await.unwrap();
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(1), socket.read_to_end(&mut response))
            .await
            .expect("header deadline closes even silent or partially written sockets")
            .unwrap();
        assert!(response.is_empty() || response.starts_with(b"HTTP/1.1 408"));
        assert_eq!(
            harness.executor.requests.lock().len(),
            1,
            "partial headers never reach Executor"
        );
    }
    harness.listener.shutdown().await;
}

#[tokio::test]
async fn unpolled_internal_stream_releases_resources_on_every_cancellation_path() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct PumpExecutor {
        polled: Arc<AtomicUsize>,
        dropped: CancellationToken,
    }
    impl Executor for PumpExecutor {
        fn run(
            &self,
            _: Arc<CallerIdentity>,
            _: ClientRequest,
            cancel: CancellationToken,
        ) -> ClientStream {
            let polled = self.polled.clone();
            ClientStream {
                items: stream::unfold(self.dropped.clone().drop_guard(), move |guard| {
                    polled.fetch_add(1, Ordering::SeqCst);
                    async move { Some((ClientChunk::Raw(Bytes::from_static(b"data")), guard)) }
                })
                .take_until(cancel.cancelled_owned())
                .boxed(),
            }
        }
    }
    for action in ["deadline", "revoke", "shutdown", "drop"] {
        let harness = Harness::start(false, false, Duration::from_secs(5));
        let executor = Arc::new(PumpExecutor {
            polled: Arc::new(AtomicUsize::new(0)),
            dropped: CancellationToken::new(),
        });
        harness.slot.install(executor.clone());
        let client = GatewayClient::new(
            MachineId::new("origin"),
            harness.tokens.clone(),
            harness.slot.clone(),
            harness.cancel.clone(),
            if action == "deadline" {
                Duration::from_millis(200)
            } else {
                Duration::from_secs(5)
            },
        );
        let request = noli_gateway::protocol::parse_request(
            WireProtocol::OpenAiResponses,
            br#"{"model":"m","input":"commit"}"#,
            None,
        )
        .unwrap();
        let mut response = client
            .complete(
                Component::CommitMessage,
                action.into(),
                RoleOrModel::Model("m".into()),
                request,
            )
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            while executor.polled.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        match action {
            "revoke" => harness.tokens.revoke_where(&|_| true),
            "shutdown" => harness.cancel.cancel(),
            "drop" => {
                drop(response);
                tokio::time::timeout(Duration::from_secs(1), executor.dropped.cancelled())
                    .await
                    .unwrap();
                continue;
            }
            _ => {}
        }
        tokio::time::timeout(Duration::from_secs(1), executor.dropped.cancelled())
            .await
            .unwrap();
        assert!(matches!(
            response.items.next().await,
            Some(ClientChunk::Raw(_))
        ));
        let terminal = response.items.next().await.unwrap();
        assert!(matches!(
            (action, terminal),
            (
                "deadline" | "revoke",
                ClientChunk::Event(StreamEvent::Error(GatewayError::Unauthorized)),
            ) | (
                "shutdown",
                ClientChunk::Event(StreamEvent::Error(GatewayError::Interrupted))
            )
        ));
        assert!(
            response.items.next().await.is_none(),
            "one terminal survives a full channel"
        );
    }
}

#[tokio::test]
async fn image_routes_and_internal_api_share_model_scoped_admission() {
    use noli_gateway::images::{ImageOperation, ImageRequest};
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let token = harness.tokens.mint(identity());
    for (path, operation, payload) in [
        (
            "/v1/images/generations",
            ImageOperation::Generations,
            json!({"model":"gpt-image-1","prompt":"blue"}),
        ),
        (
            "/v1/images/edits",
            ImageOperation::Edits,
            json!({"model":"gpt-image-1","prompt":"blue","images":[{"image_url":"data:image/png;base64,aGk="}]}),
        ),
    ] {
        let response = harness
            .request(reqwest::Method::POST, path, &token.secret)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let requests = harness.executor.requests.lock();
        let request = &requests.last().unwrap().1;
        assert!(
            matches!(&request.operation, ClientOperation::Images(image) if image.operation == operation)
        );
        assert_eq!(request.operation.model(), Some("gpt-image-1"));
    }
    let mut limited = identity();
    limited.scope.models = Some(BTreeSet::from(["other-model".into()]));
    let denied = harness.tokens.mint(limited);
    let before = harness.executor.requests.lock().len();
    let response = harness
        .request(
            reqwest::Method::POST,
            "/v1/images/generations",
            &denied.secret,
        )
        .json(&json!({"model":"gpt-image-1","prompt":"blue"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert_eq!(harness.executor.requests.lock().len(), before);
    let client = GatewayClient::new(
        MachineId::new("origin"),
        harness.tokens.clone(),
        harness.slot.clone(),
        harness.cancel.clone(),
        Duration::from_secs(5),
    );
    let mut response = client
        .images(
            Component::Other("image_test".into()),
            "task-image".into(),
            ImageRequest::from_json(
                ImageOperation::Generations,
                br#"{"model":"gpt-image-1","prompt":"blue"}"#,
            )
            .unwrap(),
        )
        .unwrap();
    while response.items.next().await.is_some() {}
    let requests = harness.executor.requests.lock();
    let (caller, request, _) = requests.last().unwrap();
    assert!(
        matches!(&caller.kind, CallerKind::Background { component: Component::Other(component), task_id } if component == "image_test" && task_id == "task-image")
    );
    assert!(matches!(request.operation, ClientOperation::Images(_)));
}

#[tokio::test]
async fn image_multipart_and_oversize_are_bounded_before_dispatch() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let token = harness.tokens.mint(identity());
    let upload = "--image-boundary\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\nblue\r\n--image-boundary\r\nContent-Disposition: form-data; name=\"image\"; filename=\"image.png\"\r\nContent-Type: image/png\r\n\r\nimage\r\n--image-boundary--\r\n";
    let response = harness
        .request(reqwest::Method::POST, "/v1/images/edits", &token.secret)
        .header(
            "content-type",
            "multipart/form-data; boundary=image-boundary",
        )
        .body(upload)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let before = harness.executor.requests.lock().len();
    // Send only the oversized declaration: uploading bytes after the early
    // rejection races a TCP reset instead of observing the HTTP response.
    let mut socket = tokio::net::TcpStream::connect(harness.listener.addr()).await.unwrap();
    socket.write_all(format!("POST /v1/images/edits HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nContent-Type: multipart/form-data; boundary=image-boundary\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", token.secret.as_str(), BODY_LIMIT + 1).as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), socket.read_to_end(&mut response)).await.unwrap().unwrap();
    let response = String::from_utf8(response).unwrap();
    assert!(response.starts_with("HTTP/1.1 413"));
    assert!(response.contains("\"code\":\"request_too_large\""));
    assert_eq!(harness.executor.requests.lock().len(), before);
}

#[tokio::test]
#[ignore = "requires Bun and certified SDK 18.8.2 selected by NOLI_OMP_SDK_ROOT"]
async fn gateway_limits_walk_pinned_sdk_fallback_chains() {
    use tokio::io::AsyncWriteExt;
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let capability = harness.tokens.start_session(identity(), None).unwrap();
    let mut fixtures = Vec::new();
    for (path, api, request) in [
        (
            "/v1/chat/completions",
            "openai-completions",
            json!({"model":"primary","messages":[]}),
        ),
        (
            "/v1/responses",
            "openai-responses",
            json!({"model":"primary","input":"hello"}),
        ),
        (
            "/codex/responses",
            "openai-codex-responses",
            json!({"model":"primary","input":"hello"}),
        ),
        (
            "/v1/messages",
            "anthropic-messages",
            json!({"model":"primary","max_tokens":512,"messages":[]}),
        ),
        (
            "/v1beta/models/primary:generateContent",
            "google-generative-ai",
            json!({"contents":[]}),
        ),
    ] {
        for (reason, usage_limit) in [
            (noli_gateway::PoolExhaustionReason::QuotaExhausted, true),
            (noli_gateway::PoolExhaustionReason::BusyOrCooling, false),
        ] {
            harness
                .executor
                .replies
                .lock()
                .push(vec![ClientChunk::Event(StreamEvent::Error(
                    GatewayError::PoolExhausted {
                        reason,
                        model: "primary".into(),
                        next_available_ms: Some(now_ms() + 1000),
                        accounts: Vec::new(),
                    },
                ))]);
            let response = harness.registered_request(reqwest::Method::POST, path, &capability, &request.to_string())
                .send().await.unwrap();
            assert_eq!(response.status(), 429);
            let retry_after = response
                .headers()
                .get("retry-after")
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            fixtures.push(json!({"api":api,"usage_limit":usage_limit,"retry_after":retry_after,"body":response.text().await.unwrap()}));
        }
    }
    let home = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new("bun")
        .arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/support/gateway_fallback.ts"),
        )
        .arg(std::env::var_os("NOLI_OMP_SDK_ROOT").expect("NOLI_OMP_SDK_ROOT"))
        .current_dir(home.path())
        .env("HOME", home.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(serde_json::to_string(&fixtures).unwrap().as_bytes())
        .await
        .unwrap();
    drop(stdin);
    let output = tokio::time::timeout(Duration::from_secs(120), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["passed"], fixtures.len());
    // SDK18.8.2 openai-http.ts fixes six transport attempts; Codex matches it.
    // retry.maxDelayMs is not consumed by those transports. Classification and
    // ordered model fallback are checked after that bounded native retry loop.
    assert_eq!(result["captured"], 56);
    assert_eq!(
        result["attempts"],
        json!({"openai-completions":12,"openai-responses":6,"openai-codex-responses":6,"anthropic-messages":11,"google-generative-ai":1}),
        "transient native attempts: {}",
        result["attempts"]
    );
    assert_eq!(
        result["quotaAttempts"],
        json!({"openai-completions":6,"openai-responses":6,"openai-codex-responses":6,"anthropic-messages":1,"google-generative-ai":1})
    );
    assert_eq!(result["sdk"], "18.8.2");
    harness.listener.shutdown().await;
}

#[tokio::test]
async fn review_same_session_renewal_must_not_interrupt_admitted_request() {
    let harness = Harness::start(true, true, Duration::from_secs(10));
    let first = harness.tokens.start_session(identity(), None).unwrap();
    let first_secret = first.token().secret.clone();
    let request = harness.registered_request(reqwest::Method::POST, "/v1/messages", &first,
        &json!({"model":"m","messages":[],"max_tokens":8}).to_string());
    let pending = request.send();
    tokio::pin!(pending);
    tokio::time::timeout(Duration::from_secs(1), async {
        while harness.executor.requests.lock().is_empty() {
            tokio::select! {
                _ = &mut pending => panic!("request settled before renewal"),
                _ = tokio::task::yield_now() => {}
            }
        }
    })
    .await
    .unwrap();
    let replacement = harness.tokens.start_session(identity(), None).unwrap();
    let replacement_secret = replacement.token().secret.clone();
    drop(first);
    assert!(harness.tokens.verify(&first_secret).is_some());
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut pending)
            .await
            .is_err()
    );
    assert!(!harness.executor.requests.lock()[0].2.is_cancelled());
    drop(replacement);
    assert!(harness.tokens.verify(&first_secret).is_none());
    assert!(harness.tokens.verify(&replacement_secret).is_none());
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), pending)
            .await
            .unwrap()
            .unwrap()
            .status(),
        401
    );
    harness.listener.shutdown().await;
}

#[tokio::test]
async fn websocket_turns_share_trusted_session_but_new_connections_do_not() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let token = harness.tokens.mint(identity());
    let mut request = format!("ws://{}/v1/responses", harness.listener.addr()).into_client_request().unwrap();
    request.headers_mut().insert("authorization", format!("Bearer {}", token.secret.as_str()).parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request.clone()).await.unwrap();
    for _ in 0..2 {
        harness.executor.replies.lock().push(vec![ClientChunk::Raw(Bytes::from_static(b"{\"type\":\"response.completed\",\"response\":{\"id\":\"one\"}}"))]);
        socket.send(Message::Text(json!({"type":"response.create","model":"m","input":[]}).to_string().into())).await.unwrap();
        socket.next().await.unwrap().unwrap();
    }
    let sessions: Vec<_> = harness.executor.requests.lock().iter().map(|(_, request, _)| request.session.clone().unwrap()).collect();
    let authenticated = harness.executor.requests.lock()[0].0.clone();
    assert!(Arc::ptr_eq(&sessions[0], &sessions[1]));
    assert!(sessions[0].belongs_to(&authenticated));
    let mut foreign = (*authenticated).clone();
    foreign.machine = MachineId::new("foreign");
    assert!(!sessions[0].belongs_to(&foreign));
    harness.executor.replies.lock().push(vec![ClientChunk::Raw(Bytes::from_static(b"{\"type\":\"response.completed\",\"response\":{\"id\":\"other\"}}"))]);
    let (mut other, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    other.send(Message::Text(json!({"type":"response.create","model":"m","input":[]}).to_string().into())).await.unwrap();
    other.next().await.unwrap().unwrap();
    assert!(!Arc::ptr_eq(&sessions[0], harness.executor.requests.lock()[2].1.session.as_ref().unwrap()));
    socket.close(None).await.unwrap();
    other.close(None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while sessions[0].belongs_to(&authenticated) { tokio::task::yield_now().await; }
    }).await.unwrap();
    harness.listener.shutdown().await;
}

#[tokio::test]
async fn websocket_unsupported_steering_does_not_interrupt_active_response() {
    struct PausedExecutor {
        complete: CancellationToken,
    }
    impl Executor for PausedExecutor {
        fn run(&self, _: Arc<CallerIdentity>, _: ClientRequest, _: CancellationToken) -> ClientStream {
            let complete = self.complete.clone();
            ClientStream { items: stream::once(async {
                ClientChunk::Raw(Bytes::from_static(b"{\"type\":\"response.created\",\"response\":{\"id\":\"active\"}}"))
            }).chain(stream::once(async move {
                complete.cancelled().await;
                ClientChunk::Raw(Bytes::from_static(b"{\"type\":\"response.completed\",\"response\":{\"id\":\"active\"}}"))
            })).boxed() }
        }
    }
    let harness = Harness::start(false, false, Duration::from_secs(5));
    let complete = CancellationToken::new();
    harness.slot.install(Arc::new(PausedExecutor { complete: complete.clone() }));
    let token = harness.tokens.mint(identity());
    let mut request = format!("ws://{}/v1/responses", harness.listener.addr()).into_client_request().unwrap();
    request.headers_mut().insert("authorization", format!("Bearer {}", token.secret.as_str()).parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket.send(Message::Text(json!({"type":"response.create","model":"m","input":[]}).to_string().into())).await.unwrap();
    socket.next().await.unwrap().unwrap();
    socket.send(Message::Text(json!({"type":"response.steer","previous_response_id":"active","input":[{"role":"user","content":[{"type":"input_text","text":"valid"}]}]}).to_string().into())).await.unwrap();
    let rejected = tokio::time::timeout(Duration::from_secs(2), socket.next()).await.unwrap().unwrap().unwrap().into_text().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&rejected).unwrap()["status"], 400);
    complete.cancel();
    let message = tokio::time::timeout(Duration::from_secs(2), socket.next()).await.unwrap().unwrap().unwrap().into_text().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&message).unwrap()["type"], "response.completed");
    socket.close(None).await.unwrap();
    harness.listener.shutdown().await;
}


#[tokio::test]
async fn websocket_next_create_waits_for_prior_executor_eof_after_forwarded_terminal() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct FinalizingExecutor { calls: Arc<AtomicUsize>, finalized: CancellationToken, failed: bool }
    impl Executor for FinalizingExecutor {
        fn run(&self, _: Arc<CallerIdentity>, _: ClientRequest, _: CancellationToken) -> ClientStream {
            let first = self.calls.fetch_add(1, Ordering::SeqCst) == 0;
            let frame = if first && self.failed {
                json!({"type":"error","status":400,"error":{"type":"invalid_request_error","message":"synthetic rejection"}})
            } else {
                json!({"type":"response.completed","response":{"id":if first { "first" } else { "second" },"status":"completed","output":[]}})
            };
            let finalized = self.finalized.clone();
            let terminal = stream::once(async move { ClientChunk::Raw(Bytes::from(frame.to_string())) });
            let finalize = stream::once(async move {
                if first { finalized.cancelled().await; }
                None::<ClientChunk>
            }).filter_map(futures::future::ready);
            ClientStream { items: terminal.chain(finalize).boxed() }
        }
    }
    for failed in [false, true] {
        let harness = Harness::start(false, false, Duration::from_secs(5));
        let calls = Arc::new(AtomicUsize::new(0));
        let finalized = CancellationToken::new();
        harness.slot.install(Arc::new(FinalizingExecutor { calls: calls.clone(), finalized: finalized.clone(), failed }));
        let token = harness.tokens.mint(identity());
        let mut handshake = format!("ws://{}/v1/responses", harness.listener.addr()).into_client_request().unwrap();
        handshake.headers_mut().insert("authorization", format!("Bearer {}", token.secret.as_str()).parse().unwrap());
        let (mut socket, _) = tokio_tungstenite::connect_async(handshake).await.unwrap();
        let create = json!({"type":"response.create","model":"m","input":[]}).to_string();
        socket.send(Message::Text(create.clone().into())).await.unwrap();
        let first = socket.next().await.unwrap().unwrap().into_text().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&first).unwrap()["type"], if failed { "error" } else { "response.completed" });
        // Native clients can send the next create immediately after observing
        // the terminal, while durable finalization still owns the prior stream.
        socket.send(Message::Text(create.into())).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(50), socket.next()).await.is_err(), "next create must not be misclassified as live steering");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        finalized.cancel();
        let second = tokio::time::timeout(Duration::from_secs(2), socket.next()).await.unwrap().unwrap().unwrap().into_text().unwrap();
        let value: Value = serde_json::from_str(&second).unwrap();
        assert_eq!(value["type"], "response.completed");
        assert_eq!(value["response"]["id"], "second");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        socket.close(None).await.unwrap();
        harness.listener.shutdown().await;
    }
}

#[tokio::test]
async fn managed_subagents_wait_for_capacity_and_all_complete_without_429() {
    struct GatedExecutor {
        active: Arc<std::sync::atomic::AtomicUsize>,
        peak: Arc<std::sync::atomic::AtomicUsize>,
        started: tokio::sync::mpsc::UnboundedSender<()>,
        release: Arc<tokio::sync::Semaphore>,
    }
    impl Executor for GatedExecutor {
        fn run(&self, _: Arc<CallerIdentity>, _: ClientRequest, _: CancellationToken) -> ClientStream {
            use std::sync::atomic::Ordering;
            let count = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(count, Ordering::SeqCst);
            self.started.send(()).unwrap();
            let active = self.active.clone();
            let release = self.release.clone();
            ClientStream { items: stream::once(async move {
                let permit = release.acquire().await.unwrap();
                permit.forget();
                active.fetch_sub(1, Ordering::SeqCst);
                ClientChunk::Raw(Bytes::from_static(b"{\"ok\":true}"))
            }).boxed() }
        }
    }
    let harness = Harness::start(false, false, Duration::from_secs(5));
    let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    harness.slot.install(Arc::new(GatedExecutor {
        active: Arc::new(std::sync::atomic::AtomicUsize::new(0)), peak: peak.clone(), started, release: release.clone(),
    }));
    let token = harness.tokens.mint(identity());
    let mut calls = Vec::new();
    for _ in 0..4 {
        let request = harness.request(reqwest::Method::POST, "/v1/chat/completions", &token.secret)
            .body(r#"{"model":"m","messages":[]}"#);
        calls.push(tokio::spawn(async move { request.send().await.unwrap() }));
    }
    tokio::time::timeout(Duration::from_secs(1), starts.recv()).await.unwrap().unwrap();
    release.add_permits(4);
    for call in calls {
        let response = call.await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(body(response).await, json!({"ok":true}));
    }
    assert_eq!(peak.load(std::sync::atomic::Ordering::SeqCst), 1, "waiting never raises the active caller limit");
}

#[tokio::test]
async fn managed_queue_revocation_and_deadline_never_dispatch_waiting_work() {
    for revoke in [false, true] {
        let harness = Harness::start(true, true, Duration::from_millis(150));
        let token = harness.tokens.mint(identity());
        let first = harness.request(reqwest::Method::POST, "/v1/chat/completions", &token.secret)
            .body(r#"{"model":"m","messages":[]}"#);
        let first = tokio::spawn(async move { first.send().await.unwrap() });
        tokio::time::timeout(Duration::from_secs(1), async {
            while harness.executor.requests.lock().is_empty() { tokio::task::yield_now().await; }
        }).await.unwrap();
        let second = harness.request(reqwest::Method::POST, "/v1/chat/completions", &token.secret)
            .body(r#"{"model":"m","messages":[]}"#);
        let second = tokio::spawn(async move { second.send().await.unwrap() });
        if revoke { harness.tokens.revoke(&token.id); }
        let expected = if revoke { 401 } else { 504 };
        assert_eq!(first.await.unwrap().status(), expected);
        assert_eq!(second.await.unwrap().status(), expected);
        assert!(harness.executor.requests.lock().iter().all(|(_, _, cancel)| cancel.is_cancelled()));
    }
}

#[tokio::test]
async fn streaming_listener_does_not_impose_an_absolute_generation_lifetime() {
    struct ProgressExecutor;
    impl Executor for ProgressExecutor {
        fn run(&self, _: Arc<CallerIdentity>, _: ClientRequest, cancel: CancellationToken) -> ClientStream {
            ClientStream {
                items: stream::unfold(0_u8, |index| async move {
                    if index == 8 { return None; }
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    let frame = if index == 7 {
                        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_owned()
                    } else {
                        format!("event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"{index}\"}}}}\n\n")
                    };
                    Some((ClientChunk::Raw(Bytes::from(frame)), index + 1))
                }).take_until(cancel.cancelled_owned()).boxed(),
            }
        }
    }
    let harness = Harness::start(false, false, Duration::from_millis(100));
    harness.slot.install(Arc::new(ProgressExecutor));
    let lease = harness.tokens.start_session(identity(), None).unwrap();
    let response = harness.registered_request(reqwest::Method::POST, "/v1/messages", &lease, r#"{"model":"m","messages":[],"stream":true}"#)
        .send().await.unwrap();
    assert_eq!(response.status(), 200);
    let text = response.text().await.unwrap();
    assert!(text.contains("message_stop"), "{text}");
    assert!(!text.contains("api_error"), "{text}");
    assert!(text.contains(r#""text":"6""#), "{text}");
    harness.listener.shutdown().await;
}

#[tokio::test]
async fn ingress_shutdown_publishes_the_already_winning_failure() {
    let harness = Harness::start(true, true, Duration::from_secs(5));
    let client = GatewayClient::new(MachineId::new("local"), harness.tokens.clone(), harness.slot.clone(), harness.cancel.clone(), Duration::from_secs(5));
    let request = noli_gateway::protocol::parse_request(WireProtocol::OpenAiResponses, br#"{"model":"m","input":"hello","stream":true}"#, None).unwrap();
    let mut response = client.complete(Component::CommitMessage, "cause-race".into(), RoleOrModel::Model("m".into()), request).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while harness.executor.requests.lock().is_empty() { tokio::task::yield_now().await; }
    }).await.unwrap();
    let winner = GatewayError::Timeout { phase: noli_gateway::canonical::TimeoutPhase::StreamIdle };
    harness.executor.requests.lock()[0].1.termination.set(winner.clone());
    harness.cancel.cancel();
    assert!(matches!(response.items.next().await, Some(ClientChunk::Event(StreamEvent::Error(error))) if error == winner));
    assert!(response.items.next().await.is_none());
}

#[tokio::test]
async fn ingress_shutdown_after_completion_retains_queued_output_and_terminal() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    harness.executor.replies.lock().push(vec![ClientChunk::Raw(Bytes::from_static(b"first")), ClientChunk::Raw(Bytes::from_static(b"last")), ClientChunk::Event(StreamEvent::Stop(StopReason::EndTurn))]);
    let client = GatewayClient::new(MachineId::new("local"), harness.tokens.clone(), harness.slot.clone(), harness.cancel.clone(), Duration::from_secs(5));
    let request = noli_gateway::protocol::parse_request(WireProtocol::OpenAiResponses, br#"{"model":"m","input":"hello","stream":true}"#, None).unwrap();
    let mut response = client.complete(Component::CommitMessage, "completion-race".into(), RoleOrModel::Model("m".into()), request).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while harness.executor.requests.lock().is_empty() { tokio::task::yield_now().await; }
    }).await.unwrap();
    assert!(harness.executor.requests.lock()[0].1.termination.complete());
    harness.cancel.cancel();
    assert!(matches!(response.items.next().await, Some(ClientChunk::Raw(bytes)) if bytes == "first"));
    assert!(matches!(response.items.next().await, Some(ClientChunk::Raw(bytes)) if bytes == "last"));
    assert!(matches!(response.items.next().await, Some(ClientChunk::Event(StreamEvent::Stop(StopReason::EndTurn)))));
    assert!(response.items.next().await.is_none());
}

#[tokio::test]
async fn managed_claude_admission_follows_the_private_tag_and_strips_it() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let lease = harness.tokens.start_session(identity(), None).unwrap();
    let input = r#"{"model":"m","messages":[],"max_tokens":8}"#;
    let send = |path: &str| harness.request(reqwest::Method::POST, path, &lease.token().secret).header("x-noli-producer-session-id", "native");
    claude_request::announce(&lease, "native");
    // A tagged main loop without registration and forged private references
    // fail closed before dispatch. Untrusted purpose/context headers are not
    // producer registrations and cannot elevate an untagged helper.
    for request in [
        send("/v1/messages").body(claude_request::tag(input, "native", None)),
        send("/v1/messages").body(claude_request::tag(input, "native", Some(&"F".repeat(43)))),
        send("/v1/messages").body(input.replace("{\"model\"", "{\"noli_request\":null,\"model\""))] {
        assert_eq!(request.send().await.unwrap().status(), 401);
    }
    assert!(harness.executor.requests.lock().is_empty());
    let response = send("/v1/messages?beta=true").body(claude_request::tagged(&lease, "native", input)).send().await.unwrap();
    assert_eq!(response.status(), 200);
    let _ = response.bytes().await.unwrap();
    // An untagged request remains auxiliary even with a forged context header.
    let response = send("/v1/messages").header("x-noli-claude-context", r#"{"purpose":"main"}"#).body(input).send().await.unwrap();
    assert_eq!(response.status(), 200);
    let _ = response.bytes().await.unwrap();
    let requests = harness.executor.requests.lock();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].1.body.as_ref(), input.as_bytes(), "the private tag is removed by raw span");
    let main = requests[0].1.native.as_ref().unwrap();
    let helper = requests[1].1.native.as_ref().unwrap();
    assert_eq!(main.purpose, noli_gateway::provider::native_cli::RequestPurpose::Main);
    assert_eq!(helper.purpose, noli_gateway::provider::native_cli::RequestPurpose::Auxiliary);
    assert_eq!(helper.session, main.session, "helpers share the authenticated producer");
    assert!(requests.iter().all(|(_, request, _)| !request.forward_headers.contains_key("x-noli-claude-context")));
    drop(requests);
    harness.listener.shutdown().await;
}


#[tokio::test]
async fn failed_upstream_attempts_keep_the_reference_for_byte_identical_retries_until_accepted() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let lease = harness.tokens.start_session(identity(), None).unwrap();
    claude_request::announce(&lease, "native");
    let mut facts = claude_request::facts("native");
    facts["previousRequestId"] = json!("req_previous"); facts["previousMessageId"] = json!("msg_previous");
    let reference = claude_request::register_facts(&lease, "native", &facts);
    let body = claude_request::tag(r#"{"model":"m","messages":[],"max_tokens":8}"#, "native", Some(&reference));
    // Replies pop from the end: 429 (pool), then 500 (upstream failure before
    // acceptance), then an accepted response.
    harness.executor.replies.lock().extend([
        vec![ClientChunk::Raw(Bytes::from_static(b"{\"ok\":true}"))],
        vec![ClientChunk::Event(StreamEvent::Error(GatewayError::Internal))],
        vec![ClientChunk::Event(StreamEvent::Error(GatewayError::PoolExhausted {
            reason: noli_gateway::PoolExhaustionReason::QuotaExhausted, model: "m".into(), next_available_ms: Some(now_ms() + 5_000), accounts: Vec::new(),
        }))],
    ]);
    let send = |retry: Option<&'static str>| {
        let mut request = harness.request(reqwest::Method::POST, "/v1/messages?beta=true", &lease.token().secret)
            .header("x-noli-producer-session-id", "native");
        if let Some(retry) = retry { request = request.header("x-stainless-retry-count", retry); }
        request.body(body.clone()).send()
    };
    // The client sees the native failure, never a 401, and the same bytes retry.
    for (retry, status) in [(None, 429), (Some("1"), 500), (Some("2"), 200)] {
        let response = send(retry).await.unwrap();
        assert_eq!(response.status(), status, "presentation with retry {retry:?}");
        let _ = response.bytes().await.unwrap();
    }
    // An accepted response spends the reference.
    assert_eq!(send(Some("3")).await.unwrap().status(), 401);
    let requests = harness.executor.requests.lock();
    assert_eq!(requests.len(), 3);
    let contexts: Vec<_> = requests.iter().map(|(_, request, _)| request.native.as_ref().unwrap()).collect();
    for context in &contexts {
        assert_eq!(context.purpose, noli_gateway::provider::native_cli::RequestPurpose::Main);
        assert_eq!(context.session, contexts[0].session);
    }
    // The producer's retry ordinal is not a native client instruction.
    assert!(requests.iter().all(|(_, request, _)| request.forward_headers.get("x-stainless-retry-count").is_none()));
    assert!(requests.iter().all(|(_, request, _)| request.body == requests[0].1.body), "byte-identical stripped bodies");
    drop(requests);
    harness.listener.shutdown().await;
}

/// The native retry budget (Noli's executor) ended on an upstream failure:
/// OMP's provider-loop re-sends and turn-recovery reruns (a new ref, the same
/// stripped bytes) get that terminal error locally with zero upstream bytes;
/// a different body from the producer clears the marker.
#[tokio::test]
async fn exhausted_native_budget_replays_the_terminal_error_for_the_same_stripped_body() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    harness.executor.native_retry_exhausted.store(true, std::sync::atomic::Ordering::Relaxed);
    let lease = harness.tokens.start_session(identity(), None).unwrap();
    claude_request::announce(&lease, "native");
    let first = claude_request::register_facts(&lease, "native", &claude_request::facts("native"));
    let input = r#"{"model":"m","messages":[],"max_tokens":8}"#;
    harness.executor.replies.lock().extend([
        vec![ClientChunk::Raw(Bytes::from_static(b"{\"ok\":true}"))],
        vec![ClientChunk::Event(StreamEvent::Error(GatewayError::Upstream {
            class: noli_gateway::canonical::ErrorClass::Overloaded, status: 503, retry_after_ms: None, diagnostic: None,
        }))],
    ]);
    let send = |body: String| harness.request(reqwest::Method::POST, "/v1/messages?beta=true", &lease.token().secret)
        .header("x-noli-producer-session-id", "native").body(body).send();
    let terminal = send(claude_request::tag(input, "native", Some(&first))).await.unwrap();
    let status = terminal.status();
    // An overloaded-class upstream failure reaches a Messages client as 529
    // (`protocol::encode_error`); the replay must repeat exactly that.
    assert_eq!(status, 529);
    let terminal = terminal.bytes().await.unwrap();
    // Provider-loop re-send (same ref) and turn-recovery rerun (new ref).
    let rerun = claude_request::register_facts(&lease, "native", &claude_request::facts("native"));
    for reference in [&first, &rerun] {
        let replay = send(claude_request::tag(input, "native", Some(reference.as_str()))).await.unwrap();
        assert_eq!(replay.status(), status);
        assert_eq!(replay.bytes().await.unwrap(), terminal, "the same terminal error bytes");
    }
    assert_eq!(harness.executor.requests.lock().len(), 1, "replays never reach the executor");
    // A different body is a new request with its own native budget.
    let other = send(claude_request::tag(r#"{"model":"m","messages":[],"max_tokens":9}"#, "native", Some(&rerun))).await.unwrap();
    assert_eq!(other.status(), 200);
    let _ = other.bytes().await.unwrap();
    assert_eq!(harness.executor.requests.lock().len(), 2);
    harness.listener.shutdown().await;
}

#[tokio::test]
async fn detached_helper_after_reference_reclamation_keeps_owned_auxiliary_admission() {
    use noli_gateway::provider::native_cli::RequestPurpose;
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let lease = harness.tokens.start_session(identity(), None).unwrap();
    claude_request::announce(&lease, "native");
    let input = r#"{"model":"m","messages":[],"max_tokens":8}"#;
    let first = claude_request::register_facts(&lease, "native", &claude_request::facts("native"));
    let send = |reference: &str, header: &str| harness.request(reqwest::Method::POST, "/v1/messages", &lease.token().secret)
        .header("x-noli-producer-session-id", header).body(claude_request::tag(input, "native", Some(reference))).send();
    let response = send(&first, "native").await.unwrap();
    assert_eq!(response.status(), 200);
    let _ = response.bytes().await.unwrap();
    // Fill and reclaim the oldest settled record through the public bridge API.
    for _ in 0..128 {
        let reference = claude_request::register_facts(&lease, "native", &claude_request::facts("native"));
        let response = send(&reference, "native").await.unwrap();
        assert_eq!(response.status(), 200);
        let _ = response.bytes().await.unwrap();
    }
    let helper = send(&first, "detached-advisor").await.unwrap();
    assert_eq!(helper.status(), 200, "a minted helper proof survives bounded state reclamation");
    let _ = helper.bytes().await.unwrap();
    assert_eq!(harness.executor.requests.lock().last().unwrap().1.native.as_ref().unwrap().purpose, RequestPurpose::Auxiliary);
    assert_eq!(send(&first, "native").await.unwrap().status(), 401, "reclamation never reopens main replay");
    assert_eq!(send(&"X".repeat(43), "detached-advisor").await.unwrap().status(), 401);
    harness.listener.shutdown().await;
}

#[tokio::test]
async fn terminal_replay_never_authorizes_forged_foreign_or_auxiliary_requests() {
    use noli_adapter_omp::GatewayLease;
    use noli_gateway::provider::native_cli::RequestPurpose;
    let harness = Harness::start(true, false, Duration::from_secs(5));
    harness.executor.native_retry_exhausted.store(true, std::sync::atomic::Ordering::Relaxed);
    let lease = harness.tokens.start_session(identity(), None).unwrap();
    claude_request::announce(&lease, "native");
    let first = claude_request::register_facts(&lease, "native", &claude_request::facts("native"));
    lease.producer_event("producer.session", &json!({"ompSessionId":"child","parentOmpSessionId":"native","agentKind":"sub","agentId":"fixture-child","epochEntryId":null,"ompVersion":"18.19.0","systemPrefix":null})).unwrap();
    let mut facts = claude_request::facts("child");
    facts["parentProducerSessionId"] = json!("native");
    facts["producerAgentId"] = json!("fixture-child");
    facts["requestClass"] = json!("subagent");
    let foreign = lease.register_request("child", &facts).unwrap();
    let input = r#"{"model":"m","messages":[],"max_tokens":8}"#;
    harness.executor.replies.lock().push(vec![ClientChunk::Event(StreamEvent::Error(GatewayError::Upstream {
        class: noli_gateway::canonical::ErrorClass::Overloaded, status: 503, retry_after_ms: None, diagnostic: None,
    }))]);
    let send = |reference: &str, header: &str| harness.request(reqwest::Method::POST, "/v1/messages", &lease.token().secret)
        .header("x-noli-producer-session-id", header).body(claude_request::tag(input, "native", Some(reference))).send();
    assert_eq!(send(&first, "native").await.unwrap().status(), 529);
    for reference in [&"X".repeat(43), &foreign] {
        for header in ["native", "detached-advisor"] {
            assert_eq!(send(reference, header).await.unwrap().status(), 401, "terminal marker cannot replace ownership checks");
        }
    }
    let helper = send(&first, "detached-advisor").await.unwrap();
    assert_eq!(helper.status(), 200, "a main budget marker does not poison auxiliary inference");
    let _ = helper.bytes().await.unwrap();
    assert_eq!(harness.executor.requests.lock().last().unwrap().1.native.as_ref().unwrap().purpose, RequestPurpose::Auxiliary);
    for _ in 0..20 {
        assert_eq!(send(&first, "native").await.unwrap().status(), 529, "local replay never spends presentations");
    }
    assert_eq!(harness.executor.requests.lock().len(), 2);
    harness.listener.shutdown().await;
}

#[tokio::test]
async fn locally_repaired_wire_request_does_not_spend_admission_before_parsing() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let lease = harness.tokens.start_session(identity(), None).unwrap();
    claude_request::announce(&lease, "native");
    let reference = claude_request::register_facts(&lease, "native", &claude_request::facts("native"));
    let send = |input: &str| harness.request(reqwest::Method::POST, "/v1/messages", &lease.token().secret)
        .header("x-noli-producer-session-id", "native").body(claude_request::tag(input, "native", Some(&reference))).send();
    for _ in 0..20 {
        assert_eq!(send(r#"{"model":"m","messages":[],"max_tokens":"invalid"}"#).await.unwrap().status(), 400);
    }
    assert!(harness.executor.requests.lock().is_empty());
    let repaired = send(r#"{"model":"m","messages":[],"max_tokens":8}"#).await.unwrap();
    assert_eq!(repaired.status(), 200);
    let _ = repaired.bytes().await.unwrap();
    assert_eq!(harness.executor.requests.lock().len(), 1);
    assert_eq!(send(r#"{"model":"m","messages":[],"max_tokens":8}"#).await.unwrap().status(), 401);
    harness.listener.shutdown().await;
}

#[tokio::test]
async fn foreign_root_cannot_consume_a_reference_and_concurrent_snapshots_remain_admissible() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let root = harness.tokens.start_session(identity(), None).unwrap();
    let mut foreign_identity = identity();
    if let CallerKind::ManagedSession { thread_id, binding_id, native_session_id } = &mut foreign_identity.kind {
        *thread_id = "foreign-thread".into(); *binding_id = "foreign-binding".into(); *native_session_id = "foreign-root".into();
    }
    let foreign = harness.tokens.start_session(foreign_identity, None).unwrap();
    let input = r#"{"model":"m","messages":[],"max_tokens":8}"#;
    let mut first = claude_request::facts("native");
    first["previousRequestId"] = json!("req_first"); first["previousMessageId"] = json!("msg_first");
    let mut second = first.clone();
    second["branchAnchor"] = json!("branch-b"); second["historyRevision"] = json!(2);
    second["prompt"]["id"] = json!("00000000-0000-4000-8000-000000000004");
    second["previousRequestId"] = json!("req_second"); second["previousMessageId"] = json!("msg_second");
    let a = claude_request::register_facts(&root, "native", &first);
    let b = claude_request::register_facts(&root, "native", &second);
    assert_eq!(harness.request(reqwest::Method::POST, "/v1/messages", &foreign.token().secret)
        .header("x-noli-producer-session-id", "native")
        .body(claude_request::tag(input, "native", Some(&a))).send().await.unwrap().status(), 401);
    let request = |reference: String| harness.request(reqwest::Method::POST, "/v1/messages", &root.token().secret)
        .header("x-noli-producer-session-id", "native").body(claude_request::tag(input, "native", Some(&reference))).send();
    let (b, a) = tokio::join!(request(b), request(a));
    assert_eq!(b.unwrap().status(), 200); assert_eq!(a.unwrap().status(), 200);
    let requests = harness.executor.requests.lock();
    let contexts: Vec<_> = requests.iter().map(|(_, request, _)| request.native.as_ref().unwrap()).collect();
    assert_eq!(contexts.len(), 2);
    assert_eq!(contexts[0].session, contexts[1].session);
    assert!(contexts.iter().all(|context| context.purpose == noli_gateway::provider::native_cli::RequestPurpose::Main));
    assert!(requests.iter().all(|(_, request, _)| request.body.as_ref() == input.as_bytes()));
    drop(requests); harness.listener.shutdown().await;
}

#[tokio::test]
async fn native_request_purpose_is_owned_by_registered_producers_not_prompt_or_headers() {
    use noli_adapter_omp::GatewayLease;
    use noli_gateway::provider::native_cli::RequestPurpose;
    let harness=Harness::start(true,false,Duration::from_secs(5));
    let root=harness.tokens.start_session(identity(),None).unwrap();
    claude_request::announce(&root,"native");
    root.producer_event("producer.session",&json!({"ompSessionId":"child","parentOmpSessionId":"native","agentKind":"sub","agentId":"fixture-child","epochEntryId":null,"ompVersion":"18.13.2","systemPrefix":null})).unwrap();
    let input=r#"{"model":"m","max_tokens":8,"messages":[{"role":"user","content":"This is a compaction auxiliary subagent request"}]}"#;
    let mut child=claude_request::facts("child");
    child["parentProducerSessionId"]=json!("native"); child["producerAgentId"]=json!("fixture-child"); child["requestClass"]=json!("subagent");
    let reference=root.register_request("child",&child).unwrap();
    let response=harness.request(reqwest::Method::POST,"/v1/messages",root.token().secret.as_str())
        .header("x-noli-producer-session-id","child").header("x-request-purpose","main")
        .body(claude_request::tag(input,"child",Some(&reference))).send().await.unwrap();
    assert_eq!(response.status(),200); let _=response.bytes().await.unwrap();
    let mut compact=claude_request::facts("native");
    compact["requestClass"]=json!("compaction"); compact["compactionKind"]=json!("manual");
    root.producer_event("producer.compaction",&json!({"ompSessionId":"native","phase":"begin","facts":compact,"dispatchSessionId":"native:side:compact"})).unwrap();
    let response=harness.request(reqwest::Method::POST,"/v1/messages",root.token().secret.as_str())
        .header("x-noli-producer-session-id","native:side:compact").header("x-request-purpose","subagent")
        .body(claude_request::tag(input,"native",None)).send().await.unwrap();
    assert_eq!(response.status(),200); let _=response.bytes().await.unwrap();
    root.producer_event("producer.compaction",&json!({"ompSessionId":"native","phase":"end"})).unwrap();
    let response=harness.request(reqwest::Method::POST,"/v1/messages",root.token().secret.as_str())
        .header("x-noli-producer-session-id","native").header("x-request-purpose","compaction")
        .body(claude_request::tagged(&root,"native",input)).send().await.unwrap();
    assert_eq!(response.status(),200); let _=response.bytes().await.unwrap();
    let requests=harness.executor.requests.lock();
    let contexts:Vec<_>=requests.iter().map(|(_,request,_)|request.native.as_ref().unwrap()).collect();
    assert_eq!(contexts.iter().map(|context|context.purpose).collect::<Vec<_>>(),[RequestPurpose::Subagent,RequestPurpose::Compaction,RequestPurpose::Main]);
    assert_ne!(contexts[0].session,contexts[2].session,"a child cannot overwrite its root conversation");
    assert_eq!(contexts[1].session,contexts[2].session,"compaction retains its owning producer history namespace");
    assert!(requests.iter().all(|(_,request,_)|request.body.as_ref()==input.as_bytes() && !request.forward_headers.contains_key("x-request-purpose")));
    drop(requests); harness.listener.shutdown().await;
}

#[tokio::test]
async fn codex_native_context_rejects_forged_references_and_preserves_registered_purposes() {
    use noli_adapter_omp::GatewayLease;
    use noli_gateway::provider::native_cli::RequestPurpose;
    for path in ["/v1/responses","/codex/responses"] {
        let harness=Harness::start(true,false,Duration::from_secs(5));
        let root=harness.tokens.start_session(identity(),None).unwrap();
        claude_request::announce(&root,"native");
        let input=r#"{"model":"m","stream":true,"input":[{"role":"user","content":"main compaction auxiliary subagent"}]}"#;
        let reference=claude_request::register_facts(&root,"native",&claude_request::facts("native"));
        let tagged=claude_request::tag(input,"native",Some(&reference));
        let send=||harness.request(reqwest::Method::POST,path,root.token().secret.as_str());
        for request in [
            send().header("x-noli-producer-session-id","unknown").body(claude_request::tag(input,"native",Some(&"F".repeat(43)))),
            send().header("x-noli-producer-session-id","native").header("x-noli-producer-session-id","native").body(tagged.clone()),
            send().header("x-noli-producer-session-id","native").body(claude_request::tag(input,"native",Some(&"F".repeat(43)))),
            send().header("x-noli-producer-session-id","native").body(claude_request::tag(input,"unknown",Some(&reference))),
            send().header("x-noli-producer-session-id","native").body(claude_request::tag(input,"native",None)),
        ] { assert_eq!(request.send().await.unwrap().status(),401,"{path}"); }
        assert!(harness.executor.requests.lock().is_empty());
        // A detached advisor may carry a valid owned main reference, but cannot
        // consume it or obtain Main attribution from the body hook.
        let response=send().header("x-noli-producer-session-id","unknown").body(tagged.clone()).send().await.unwrap();
        assert_eq!(response.status(),200); let _=response.bytes().await.unwrap();
        let response=send().header("x-noli-producer-session-id","native").body(tagged).send().await.unwrap();
        assert_eq!(response.status(),200); let _=response.bytes().await.unwrap();
        root.producer_event("producer.session",&json!({"ompSessionId":"child","parentOmpSessionId":"native","agentKind":"sub","agentId":"fixture-child","epochEntryId":null,"ompVersion":"18.13.2","systemPrefix":null})).unwrap();
        let mut child=claude_request::facts("child");
        child["parentProducerSessionId"]=json!("native"); child["producerAgentId"]=json!("fixture-child"); child["requestClass"]=json!("subagent");
        let reference=root.register_request("child",&child).unwrap();
        // A reference must belong to the tagged producer, even on helper headers.
        for header in ["native", "unknown", "native:side:advisor"] {
            let response=send().header("x-noli-producer-session-id",header)
                .body(claude_request::tag(input,"native",Some(&reference))).send().await.unwrap();
            assert_eq!(response.status(),401,"{path}: child reference presented as native by {header}");
        }
        let response=send().header("x-noli-producer-session-id","child").body(claude_request::tag(input,"child",Some(&reference))).send().await.unwrap();
        assert_eq!(response.status(),200); let _=response.bytes().await.unwrap();
        let mut compact=claude_request::facts("native");
        compact["requestClass"]=json!("compaction"); compact["compactionKind"]=json!("manual");
        root.producer_event("producer.compaction",&json!({"ompSessionId":"native","phase":"begin","facts":compact,"dispatchSessionId":"native:side:compact"})).unwrap();
        let response=send().header("x-noli-producer-session-id","native:side:compact").body(claude_request::tag(input,"native",None)).send().await.unwrap();
        assert_eq!(response.status(),200); let _=response.bytes().await.unwrap();
        root.producer_event("producer.compaction",&json!({"ompSessionId":"native","phase":"end"})).unwrap();
        let requests=harness.executor.requests.lock();
        let contexts:Vec<_>=requests.iter().map(|(_,request,_)|request.native.as_ref().unwrap()).collect();
        assert_eq!(contexts.iter().map(|context|context.purpose).collect::<Vec<_>>(),[RequestPurpose::Auxiliary,RequestPurpose::Main,RequestPurpose::Subagent,RequestPurpose::Compaction]);
        assert_eq!(contexts[0].session,contexts[1].session);
        assert_ne!(contexts[1].session,contexts[2].session); assert_eq!(contexts[1].session,contexts[3].session);
        assert!(requests.iter().all(|(_,request,_)|request.body.as_ref()==input.as_bytes() && !request.forward_headers.contains_key("x-noli-producer-session-id")));
        drop(requests); harness.listener.shutdown().await;
    }
}

#[tokio::test]
async fn managed_responses_cache_hint_requires_the_actual_dispatch_session() {
    for path in ["/v1/responses", "/codex/responses"] {
        let harness = Harness::start(true, false, Duration::from_secs(5));
        let root = harness.tokens.start_session(identity(), None).unwrap();
        claude_request::announce(&root, "native");
        for (header, key, tagged, expected) in [
            (Some("native"), Some("native"), true, true),
            (Some("native"), Some("explicit-cache"), true, false),
            (Some("native"), None, true, false),
            (Some("native:side:compact"), Some("native:side:compact"), true, true),
            (Some("native:side:conversation:topic"), Some("native"), true, true),
            (Some("native:side:conversation:topic"), Some("explicit-cache"), true, false),
            (Some("foreign:side:conversation:topic"), Some("foreign"), true, false),
            (Some("native-prefix:side:conversation:topic"), Some("native"), true, false),
            (Some("native:side:conversation:"), Some("native"), true, false),
            (Some("native:side:compact"), Some("native"), true, false),
            (Some("native:side:conversation:topic"), Some("native"), false, false),
            (Some("019a0000-0000-7000-8000-000000000001"), Some("019a0000-0000-7000-8000-000000000001"), false, true),
            (None, Some("native"), false, false),
        ] {
            let mut body = json!({"model":"m","stream":true,"input":[{"role":"user","content":"cache provenance"}]});
            if let Some(key) = key { body["prompt_cache_key"] = json!(key); }
            let original = body.to_string();
            let sent = if tagged {
                let reference = claude_request::register_facts(&root, "native", &claude_request::facts("native"));
                claude_request::tag(&original, "native", Some(&reference))
            } else { original.clone() };
            let mut request = harness.request(reqwest::Method::POST, path, root.token().secret.as_str());
            if let Some(header) = header { request = request.header("x-noli-producer-session-id", header); }
            let response = request.body(sent).send().await.unwrap();
            assert_eq!(response.status(), 200, "{path}: {header:?}");
            let _ = response.bytes().await.unwrap();
            let requests = harness.executor.requests.lock();
            let (_, request, _) = requests.last().unwrap();
            assert_eq!(request.native.as_ref().unwrap().omit_omp_cache_key, expected, "{path}: {header:?} / {key:?}");
            assert_eq!(request.body.as_ref(), original.as_bytes(), "metered candidates must retain the exact caller body");
        }
        // A header alone on an unmanaged token is not managed provenance.
        let token = harness.tokens.mint(background_identity());
        let response = harness.request(reqwest::Method::POST, path, token.secret.as_str())
            .header("x-noli-producer-session-id", "native")
            .body(r#"{"model":"m","stream":true,"input":[],"prompt_cache_key":"native"}"#).send().await.unwrap();
        assert_eq!(response.status(), 200);
        let _ = response.bytes().await.unwrap();
        assert!(harness.executor.requests.lock().last().unwrap().1.native.is_none());
        harness.listener.shutdown().await;
    }
}

#[tokio::test]
async fn adversarial_managed_metered_responses_recover_after_identical_503() {
    for path in ["/v1/responses", "/codex/responses"] {
        let harness = Harness::start(true, false, Duration::from_secs(5));
        let lease = harness.tokens.start_session(identity(), None).unwrap();
        claude_request::announce(&lease, "native");
        let reference = claude_request::register_facts(&lease, "native", &claude_request::facts("native"));
        let input = r#"{"model":"metered","input":"retry unchanged","stream":true}"#;
        let tagged = claude_request::tag(input, "native", Some(&reference));
        harness.executor.replies.lock().extend([
            // Use the canonical stream fixture: a Raw Responses SSE payload
            // without a required `type` is rejected by observe_raw instead of
            // representing recovered provider output.
            vec![
                ClientChunk::Event(StreamEvent::Start {
                    response_id: Some("recovered-reply".into()),
                    model: "metered".into(),
                }),
                ClientChunk::Event(StreamEvent::TextDelta {
                    index: 0,
                    text: "recovered".into(),
                }),
                ClientChunk::Event(StreamEvent::Stop(StopReason::EndTurn)),
            ],
            vec![ClientChunk::Event(StreamEvent::Error(GatewayError::Upstream {
                class: noli_gateway::canonical::ErrorClass::Overloaded,
                status: 503, retry_after_ms: None, diagnostic: None,
            }))],
        ]);
        let send = || harness.request(reqwest::Method::POST, path, lease.token().secret.as_str())
            .header("x-noli-producer-session-id", "native").body(tagged.clone()).send();
        let failed = send().await.unwrap();
        assert!(!failed.status().is_success());
        let _ = failed.bytes().await.unwrap();
        let recovered = send().await.unwrap();
        assert_eq!(recovered.status(), 200, "{path}: a metered failure did not exhaust a native retry budget");
        let recovered = recovered.text().await.unwrap();
        let frames: Vec<Value> = recovered.lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|data| serde_json::from_str(data).unwrap())
            .collect();
        assert!(frames.iter().any(|frame| frame["type"] == "response.output_text.delta" && frame["delta"] == "recovered"), "{path}: {recovered}");
        let completed = frames.iter().find(|frame| frame["type"] == "response.completed").expect("recovered response completes");
        assert_eq!(completed["response"]["output"][0]["content"][0]["text"], "recovered", "{path}: {recovered}");
        assert_eq!(harness.executor.requests.lock().len(), 2, "the byte-identical retry must reach the executor");
        assert!(harness.executor.requests.lock().iter().all(|(_, request, _)| request.body.as_ref() == input.as_bytes()));
        assert_eq!(send().await.unwrap().status(), 401, "an accepted duplicate must still fail closed");
        harness.listener.shutdown().await;
    }
}

#[tokio::test]
async fn adversarial_stock_codex_turn_metadata_keeps_main_and_side_authority_distinct() {
    use noli_gateway::provider::native_cli::RequestPurpose;
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let lease = harness.tokens.start_session(identity(), None).unwrap();
    claude_request::announce(&lease, "native");
    let reference = claude_request::register_facts(&lease, "native", &claude_request::facts("native"));
    let input = r#"{"model":"m","input":"stock Codex provenance","stream":true}"#;
    let tagged = claude_request::tag(input, "native", Some(&reference));
    let send = || harness.request(reqwest::Method::POST, "/codex/responses", lease.token().secret.as_str())
        .header("session_id", "native").body(tagged.clone());
    // Codex's affinity header is identical on these two dispatches. Only the
    // actual turn-metadata session can distinguish the helper from the main.
    for session in ["native:side:conversation:topic", "native"] {
        let response = send().header("x-codex-turn-metadata", json!({"session_id":session,"request_kind":"turn","thread_id":"stock-thread"}).to_string())
            .send().await.unwrap();
        assert_eq!(response.status(), 200);
        let _ = response.bytes().await.unwrap();
    }
    let requests = harness.executor.requests.lock();
    let contexts: Vec<_> = requests.iter().map(|(_, request, _)| request.native.as_ref().unwrap()).collect();
    assert_eq!(contexts.iter().map(|context| context.purpose).collect::<Vec<_>>(), [RequestPurpose::Auxiliary, RequestPurpose::Main]);
    assert_eq!(contexts[0].session, contexts[1].session);
    assert!(requests.iter().all(|(_, request, _)| request.body.as_ref() == input.as_bytes()
        && !request.forward_headers.contains_key("x-codex-turn-metadata") && !request.forward_headers.contains_key("session_id")));
    drop(requests);
    assert_eq!(send().header("x-codex-turn-metadata", r#"{"session_id":"native"}"#).send().await.unwrap().status(), 401, "successful main dispatch spends its reference");
    harness.listener.shutdown().await;
}

#[tokio::test]
async fn adversarial_codex_metadata_never_resolves_ambiguous_or_invented_provenance() {
    for path in ["/v1/responses", "/codex/responses"] {
        let harness = Harness::start(true, false, Duration::from_secs(5));
        let lease = harness.tokens.start_session(identity(), None).unwrap();
        claude_request::announce(&lease, "native");
        let reference = claude_request::register_facts(&lease, "native", &claude_request::facts("native"));
        let input = r#"{"model":"m","input":"strict provenance","stream":true}"#;
        let tagged = claude_request::tag(input, "native", Some(&reference));
        let send = || harness.request(reqwest::Method::POST, path, lease.token().secret.as_str()).body(tagged.clone());
        if path == "/codex/responses" {
            for request in [
                send().header("x-codex-turn-metadata", "invalid-json"),
                send().header("x-codex-turn-metadata", "{}"),
                send().header("x-codex-turn-metadata", r#"{"session_id":"native","session_id":"foreign"}"#),
                send().header("x-codex-turn-metadata", r#"{"session_id":"native"}"#).header("x-codex-turn-metadata", r#"{"session_id":"native"}"#),
                send().header("x-noli-producer-session-id", "native").header("x-codex-turn-metadata", r#"{"session_id":"native:side:conversation:topic"}"#),
                send().header("session_id", "native"),
            ] { assert_eq!(request.send().await.unwrap().status(), 401); }
        } else {
            assert_eq!(send().header("x-codex-turn-metadata", r#"{"session_id":"native"}"#).send().await.unwrap().status(), 401, "Codex metadata is not a generic Responses header substitute");
        }
        let forged = claude_request::tag(input, "native", Some(&"F".repeat(43)));
        assert_eq!(harness.request(reqwest::Method::POST, path, lease.token().secret.as_str()).header("x-noli-producer-session-id", "native")
            .header("x-codex-turn-metadata", r#"{"session_id":"native"}"#).body(forged).send().await.unwrap().status(), 401);
        assert!(harness.executor.requests.lock().is_empty());
        let accepted = send().header("x-noli-producer-session-id", "native").header("x-codex-turn-metadata", r#"{"session_id":"native"}"#).send().await.unwrap();
        assert_eq!(accepted.status(), 200, "matching stock and private headers remain unambiguous");
        let _ = accepted.bytes().await.unwrap();
        harness.listener.shutdown().await;
    }
}

#[tokio::test]
async fn adversarial_trusted_native_budget_replays_responses_without_spending_more_attempts() {
    for path in ["/v1/responses", "/codex/responses"] {
        let harness = Harness::start(true, false, Duration::from_secs(5));
        harness.executor.native_retry_exhausted.store(true, std::sync::atomic::Ordering::Relaxed);
        let lease = harness.tokens.start_session(identity(), None).unwrap();
        claude_request::announce(&lease, "native");
        let reference = claude_request::register_facts(&lease, "native", &claude_request::facts("native"));
        let input = r#"{"model":"native","input":"bounded budget","stream":true}"#;
        harness.executor.replies.lock().push(vec![ClientChunk::Event(StreamEvent::Error(GatewayError::Upstream {
            class: noli_gateway::canonical::ErrorClass::Overloaded, status: 503, retry_after_ms: None, diagnostic: None,
        }))]);
        let send = |reference: &str| harness.request(reqwest::Method::POST, path, lease.token().secret.as_str())
            .header("x-noli-producer-session-id", "native").body(claude_request::tag(input, "native", Some(reference))).send();
        let terminal = send(&reference).await.unwrap();
        let status = terminal.status();
        assert!(!status.is_success());
        let terminal = terminal.bytes().await.unwrap();
        let rerun = claude_request::register_facts(&lease, "native", &claude_request::facts("native"));
        for reference in [&reference, &rerun] {
            let replay = send(reference).await.unwrap();
            assert_eq!(replay.status(), status);
            assert_eq!(replay.bytes().await.unwrap(), terminal);
        }
        assert_eq!(harness.executor.requests.lock().len(), 1);
        harness.listener.shutdown().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn managed_anthropic_metadata_is_omitted_only_after_authenticated_native_admission() {
    use noli_adapter_omp::GatewayLease;
    use tokio::io::AsyncWriteExt;

    // The HTTP listener and production Claude provider execute together. Only
    // the SDK is synthetic: it produces a complete native stream and refuses
    // caller metadata in EXTRA_BODY. No provider, keychain or installed CLI runs.
    struct NativeExecutor { node: std::path::PathBuf, driver: std::path::PathBuf, root: std::path::PathBuf }
    impl Executor for NativeExecutor {
        fn run(&self, _: Arc<CallerIdentity>, request: ClientRequest, _: CancellationToken) -> ClientStream {
            let node = self.node.clone();
            let driver = self.driver.clone();
            let root = self.root.clone();
            ClientStream { items: stream::once(async move {
                let context = request.native.as_ref();
                let params = json!({"body":std::str::from_utf8(&request.body).unwrap(),
                    "session":context.map_or("untrusted", |context| context.session.as_str()),
                    "purpose":context.map_or(noli_gateway::provider::native_cli::RequestPurpose::Auxiliary, |context| context.purpose),
                    "omitOmpSessionMetadata":context.is_some_and(|context| context.omit_omp_session_metadata)});
                let mut child = tokio::process::Command::new(node).arg(driver).arg(root)
                    .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped()).kill_on_drop(true).spawn().unwrap();
                let mut stdin = child.stdin.take().unwrap();
                stdin.write_all(params.to_string().as_bytes()).await.unwrap();
                drop(stdin);
                let output = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output()).await.unwrap().unwrap();
                assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
                let result: Value = serde_json::from_slice(&output.stdout).unwrap();
                let chunks = if let Some(error) = result.get("error") {
                    assert_eq!(error, "unsupported_metadata", "unexpected native fixture error: {result}");
                    vec![ClientChunk::Event(StreamEvent::Error(GatewayError::Upstream {
                        class: noli_gateway::canonical::ErrorClass::InvalidRequest, status: 400,
                        retry_after_ms: None, diagnostic: None,
                    }))]
                } else {
                    request.termination.set_claude_accepted(true);
                    result["events"].as_array().unwrap().iter().filter(|event| event["type"] == "sse")
                        .map(|event| ClientChunk::Raw(Bytes::from(event["data"].as_str().unwrap().to_owned()))).collect()
                };
                stream::iter(chunks)
            }).flatten().boxed() }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let node = std::env::var_os("NOLI_NATIVE_TEST_NODE").map(std::path::PathBuf::from).or_else(||
        std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path)
            .map(|entry| entry.join("node")).find(|path| path.is_file())))
        .expect("native listener regressions require Node or NOLI_NATIVE_TEST_NODE");
    let sdk = dir.path().join("sdk/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs");
    let mcp = dir.path().join("sdk/node_modules/@modelcontextprotocol/sdk");
    std::fs::create_dir_all(sdk.parent().unwrap()).unwrap();
    std::fs::create_dir_all(mcp.join("server")).unwrap();
    std::fs::write(mcp.join("package.json"), r#"{"type":"module","exports":{"./server/mcp.js":"./server/mcp.js","./types.js":"./types.js"}}"#).unwrap();
    std::fs::write(mcp.join("server/mcp.js"), "export class McpServer { constructor(){this.server={setRequestHandler(){}}} async close(){} }").unwrap();
    std::fs::write(mcp.join("types.js"), "export const ListToolsRequestSchema={}, CallToolRequestSchema={};").unwrap();
    std::fs::write(&sdk, r#"
export class InMemorySessionStore { async append(){} }
export function query({prompt,options}) {
  const extra=JSON.parse(options.settings.env.CLAUDE_CODE_EXTRA_BODY);
  if(Object.hasOwn(extra,'metadata')) throw new Error('caller metadata reached native EXTRA_BODY');
  let closed=false;
  return { close(){closed=true}, async *[Symbol.asyncIterator](){
    for await(const input of prompt) {
      const events=[
        {type:'message_start',message:{id:'msg_metadata',type:'message',role:'assistant',model:'m',content:[],usage:{input_tokens:1,output_tokens:0}}},
        {type:'content_block_start',index:0,content_block:{type:'text',text:''}},
        {type:'content_block_delta',index:0,delta:{type:'text_delta',text:'NATIVE_METADATA_OMITTED'}},
        {type:'content_block_stop',index:0},
        {type:'message_delta',delta:{stop_reason:'end_turn',stop_sequence:null},usage:{output_tokens:1}},
        {type:'message_stop'},
      ];
      for(const event of events) { if(closed) return; yield {type:'stream_event',parent_tool_use_id:null,event}; }
      return;
    }
  }};
}
"#).unwrap();
    let provider = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../noli-gateway/src/provider/native_cli/claude.mjs");
    let driver = dir.path().join("driver.mjs");
    std::fs::write(&driver, format!(r#"
import {{ createProvider }} from {provider};
import {{ pathToFileURL }} from 'node:url';
import {{ randomUUID }} from 'node:crypto';
let text=''; for await(const chunk of process.stdin) text+=chunk;
const params=JSON.parse(text), root=process.argv[2], events=[];
const provider=await createProvider({{executable:root+'/never-executed',sdkModule:pathToFileURL(root+'/sdk/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs').href,
  home:root+'/accounts/'+randomUUID(),cwd:root+'/empty',env:{{USER:'synthetic'}},emit:async event=>events.push(event)}});
try {{
  await provider.importCredentials({{format:'claude-code',data:{{claudeAiOauth:{{accessToken:'synthetic-only',expiresAt:4102444800000}}}},allowRefresh:false}});
  await provider.infer({{...params,id:'metadata',body:JSON.parse(params.body)}});
  process.stdout.write(JSON.stringify({{events}}));
}} catch(error) {{ process.stdout.write(JSON.stringify({{error:error.code??error.message}})); }}
finally {{ await provider.close(); }}
"#, provider = serde_json::to_string(provider.to_str().unwrap()).unwrap())).unwrap();
    let harness = Harness::start(false, false, Duration::from_secs(10));
    harness.slot.install(Arc::new(NativeExecutor { node, driver, root: dir.path().to_owned() }));
    let root = harness.tokens.start_session(identity(), None).unwrap();
    claude_request::announce(&root, "native");
    root.producer_event("producer.session", &json!({"ompSessionId":"child","parentOmpSessionId":"native","agentKind":"sub","agentId":"fixture-child","epochEntryId":null,"ompVersion":"18.19.0","systemPrefix":null})).unwrap();
    let mut child = claude_request::facts("child");
    child["parentProducerSessionId"] = json!("native");
    child["producerAgentId"] = json!("fixture-child");
    child["requestClass"] = json!("subagent");
    let foreign = root.register_request("child", &child).unwrap();
    let matching = r#""metadata":{"user_id":"{\"session_id\":\"native\"}"}"#;
    for (fields, header, provenance, status) in [
        (matching, Some("native"), "owned", 200),
        // #148: OMP's untagged judgment requests carry their own producer's
        // exact hint; without it they are admitted the same way.
        (matching, Some("native"), "absent", 200),
        (r#""metadata":{"user_id":"{\"session_id\":\"child\"}"}"#, Some("child"), "absent", 200),
        (matching, None, "absent", 400),
        (matching, Some("child"), "absent", 400),
        (r#""metadata":{"user_id":"{\"session_id\":\"foreign\"}"}"#, Some("foreign"), "absent", 400),
        (r#""metadata":{"user_id":"{\"session_id\":\"native:side:conversation:topic\"}"}"#, Some("native:side:conversation:topic"), "absent", 400),
        (r#""metadata":{"user_id":"{\"session_id\":\"native\",\"account_uuid\":\"extra\"}"}"#, Some("native"), "absent", 400),
        (matching, None, "owned", 401),
        (matching, Some("native"), "forged", 401),
        (matching, Some("native"), "foreign", 401),
        (matching, Some("foreign"), "owned", 400),
        (matching, Some("native:side:conversation:topic"), "owned", 200),
        (matching, Some("native:side:conversation:"), "owned", 400),
        (matching, Some("native:side:ephemeral"), "owned", 400),
        (matching, Some("native:side:1234567890abcdef"), "owned", 200),
        (matching, Some("native:side:1234567890abcdef"), "unowned", 400),
        (matching, Some("native:side:1234567890abcdef"), "forged", 401),
        (matching, Some("native:side:1234567890abcdef"), "foreign", 401),
        (matching, Some("native:side:1234567890abcde"), "owned", 400),
        (matching, Some("native:side:1234567890abcdef0"), "owned", 400),
        (matching, Some("native:side:1234567890abcdeF"), "owned", 400),
        (matching, Some("native:side:1234567890abcdeg"), "owned", 400),
        (matching, Some("native:side:1234567890abcdef:extra"), "owned", 400),
        (matching, Some("foreign:side:1234567890abcdef"), "owned", 400),
        (matching, Some("foreign:side:conversation:topic"), "owned", 400),
        (matching, Some("native-prefix:side:conversation:topic"), "owned", 400),
        (matching, Some("native:side:conversation:topic"), "unowned", 400),
        (matching, Some("native:side:conversation:topic"), "forged", 401),
        (matching, Some("native:side:conversation:topic"), "foreign", 401),
        (r#""metadata":{"user_id":"{\"session_id\":\"foreign\"}"}"#, Some("native"), "owned", 400),
        (r#""metadata":{"user_id":"{\"session_id\":\"native:side:conversation:topic\"}"}"#, Some("native:side:conversation:topic"), "owned", 200),
        (r#""metadata":{"user_id":"{\"session_id\":\"advisor\"}"}"#, Some("advisor"), "owned", 200),
        (matching, Some("advisor"), "owned", 400),
        (r#""metadata":{"user_id":"{\"session_id\":\"\"}"}"#, Some("native"), "owned", 400),
        (r#""metadata":{"user_id":"malformed"}"#, Some("native"), "owned", 400),
        (r#""metadata":null"#, Some("native"), "owned", 400),
        (r#""metadata":["{\"session_id\":\"native\"}"]"#, Some("native"), "owned", 400),
        (r#""metadata":{"user_id":"[\"native\"]"}"#, Some("native"), "owned", 400),
        (r#""metadata":{"user_id":"{\"session_id\":3}"}"#, Some("native"), "owned", 400),
        (r#""metadata":{"user_id":"{\"session_id\":\"native\",\"account_uuid\":\"extra\"}"}"#, Some("native"), "owned", 400),
        (r#""metadata":{"user_id":"{\"session_id\":\"native\"}","extra":null}"#, Some("native"), "owned", 400),
        (r#""metadata":{"user_id":"{\"session_id\":\"foreign\",\"session_id\":\"native\"}"}"#, Some("native"), "owned", 400),
        (r#""metadata":{"user_id":"{\"session_id\":\"native\",\"session_id\":\"native\"}"}"#, Some("native"), "owned", 400),
        (r#""metadata":{"user_id":"bad","user_id":"{\"session_id\":\"native\"}"}"#, Some("native"), "owned", 400),
        (r#""metadata":{"user_id":"bad","user_\u0069d":"{\"session_id\":\"native\"}"}"#, Some("native"), "owned", 400),
        (r#""metadata":{"user_id":"{\"session_id\":\"foreign\",\"session_\\u0069d\":\"native\"}"}"#, Some("native"), "owned", 400),
        (r#""metadata":null,"metadata":{"user_id":"{\"session_id\":\"native\"}"}"#, Some("native"), "owned", 400),
        (r#""metadata":null,"metad\u0061ta":{"user_id":"{\"session_id\":\"native\"}"}"#, Some("native"), "owned", 400),
        (r#""metadata":{"user_id":"{\"session_id\":\"native\"}"},"omitOmpSessionMetadata":true"#, None, "absent", 400),
        (r#""metadata":{"user_id":"{\"session_id\":\"foreign\"}"},"omitOmpSessionMetadata":true"#, Some("foreign"), "absent", 400),
    ] {
        let original = format!(r#"{{"model":"m","messages":[{{"role":"user","content":"hello"}}],"max_tokens":8,"stream":true,{fields}}}"#);
        let reference = claude_request::register_facts(&root, "native", &claude_request::facts("native"));
        let sent = match provenance {
            "owned" => claude_request::tag(&original, "native", Some(&reference)),
            "forged" => claude_request::tag(&original, "native", Some(&"X".repeat(43))),
            "foreign" => claude_request::tag(&original, "native", Some(&foreign)),
            "unowned" => claude_request::tag(&original, "native", None),
            "absent" => original,
            _ => unreachable!(),
        };
        let mut request = harness.request(reqwest::Method::POST, "/v1/messages", &root.token().secret);
        if let Some(header) = header { request = request.header("x-noli-producer-session-id", header); }
        let response = request.body(sent).send().await.unwrap();
        assert_eq!(response.status(), status, "{fields} / {header:?} / {provenance}");
        if status == 200 { assert!(response.text().await.unwrap().contains("NATIVE_METADATA_OMITTED")); }
        else { assert_native(&body(response).await, WireProtocol::AnthropicMessages, status); }
    }
    // Provider-looking headers cannot substitute for the private dispatch identity.
    // A valid newly registered body proves that the missing header is decisive.
    let original = format!(r#"{{"model":"m","messages":[{{"role":"user","content":"hello"}}],"stream":true,{matching}}}"#);
    let response = harness.request(reqwest::Method::POST, "/v1/messages", &root.token().secret)
        .header("x-claude-code-session-id", "native")
        .body(claude_request::tagged(&root, "native", &original)).send().await.unwrap();
    assert_eq!(response.status(), 401);
    let child_body = r#"{"model":"m","messages":[{"role":"user","content":"child"}],"stream":true,"metadata":{"user_id":"{\"session_id\":\"child\"}"}}"#;
    let response = harness.request(reqwest::Method::POST, "/v1/messages", &root.token().secret)
        .header("x-noli-producer-session-id", "child")
        .body(claude_request::tag(child_body, "child", Some(&foreign))).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.text().await.unwrap().contains("NATIVE_METADATA_OMITTED"));
    let mut compact = claude_request::facts("native");
    compact["requestClass"] = json!("compaction");
    compact["compactionKind"] = json!("manual");
    root.producer_event("producer.compaction", &json!({"ompSessionId":"native","phase":"begin","facts":compact,"dispatchSessionId":"native:side:compact"})).unwrap();
    for (session, status) in [("native", 400), ("native:side:compact", 200), ("foreign", 400)] {
        let original = json!({"model":"m","messages":[{"role":"user","content":"compact"}],"stream":true,
            "metadata":{"user_id":json!({"session_id":session}).to_string()}}).to_string();
        let response = harness.request(reqwest::Method::POST, "/v1/messages", &root.token().secret)
            .header("x-noli-producer-session-id", "native:side:compact")
            .body(claude_request::tag(&original, "native", None)).send().await.unwrap();
        assert_eq!(response.status(), status, "compaction metadata session {session}");
        if status == 200 { assert!(response.text().await.unwrap().contains("NATIVE_METADATA_OMITTED")); }
        else { assert_native(&body(response).await, WireProtocol::AnthropicMessages, status); }
    }
    root.producer_event("producer.compaction", &json!({"ompSessionId":"native","phase":"end"})).unwrap();
    let closed_compact = r#"{"model":"m","messages":[{"role":"user","content":"closed compact"}],"stream":true,"metadata":{"user_id":"{\"session_id\":\"native:side:compact\"}"}}"#;
    let response = harness.request(reqwest::Method::POST, "/v1/messages", &root.token().secret)
        .header("x-noli-producer-session-id", "native:side:compact")
        .body(claude_request::tag(closed_compact, "native", None)).send().await.unwrap();
    assert_eq!(response.status(), 400, "a closed bracket cannot attest an unowned side dispatch");
    let unowned = format!(r#"{{"noli_request":{{"session":"native","ref":null,"warm":true}},"model":"m","messages":[{{"role":"user","content":"warm"}}],"stream":true,{matching}}}"#);
    let response = harness.request(reqwest::Method::POST, "/v1/messages", &root.token().secret)
        .header("x-noli-producer-session-id", "native").body(unowned).send().await.unwrap();
    assert_eq!(response.status(), 400, "a body-only warm claim does not attest metadata");
    let mut other_identity = identity();
    if let CallerKind::ManagedSession { binding_id, native_session_id, .. } = &mut other_identity.kind {
        *binding_id = "other-binding".into();
        *native_session_id = "other".into();
    }
    let other = harness.tokens.start_session(other_identity, None).unwrap();
    claude_request::announce(&other, "other");
    let reference = claude_request::register_facts(&root, "native", &claude_request::facts("native"));
    let original = format!(r#"{{"model":"m","messages":[{{"role":"user","content":"foreign registry"}}],"stream":true,{matching}}}"#);
    let response = harness.request(reqwest::Method::POST, "/v1/messages", &other.token().secret)
        .header("x-noli-producer-session-id", "native").body(claude_request::tag(&original, "native", Some(&reference)))
        .send().await.unwrap();
    assert_eq!(response.status(), 401);
    // A managed token alone, or an unmanaged body/header claim, never attests.
    let unmanaged = harness.tokens.mint(background_identity());
    let response = harness.request(reqwest::Method::POST, "/v1/messages", &unmanaged.secret)
        .header("x-noli-producer-session-id", "native")
        .body(format!(r#"{{"model":"m","messages":[{{"role":"user","content":"hello"}}],"stream":true,{matching}}}"#))
        .send().await.unwrap();
    assert_eq!(response.status(), 400);
    harness.listener.shutdown().await;
}

#[tokio::test]
async fn managed_anthropic_metadata_preserves_exact_metered_candidate_bytes() {
    let harness = Harness::start(true, false, Duration::from_secs(5));
    let root = harness.tokens.start_session(identity(), None).unwrap();
    for metadata in [
        r#"{"user_id":"{\"session_id\":\"native\"}"}"#,
        r#"{"user_id":"{\"session_id\":\"foreign\"}","extra":true}"#,
        r#"{"user_id":"bad","user_id":"{\"session_id\":\"native\"}"}"#,
    ] {
        let original = format!(r#"{{ "model" : "metered", "messages" : [], "max_tokens":8, "metadata" : {metadata} }}"#);
        let response = harness.registered_request(reqwest::Method::POST, "/v1/messages", &root, &original).send().await.unwrap();
        assert_eq!(response.status(), 200);
        let _ = response.bytes().await.unwrap();
        let requests = harness.executor.requests.lock();
        assert_eq!(requests.last().unwrap().1.body.as_ref(), original.as_bytes());
    }
    harness.listener.shutdown().await;
}
