#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[allow(dead_code)]
mod support;

use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, Method, StatusCode};
use noli_gateway::{
    accounts::{AccountRecord, AccountState, SecretSyncScope},
    auth::{AccessGrant, AuthHeader, SecretRef},
    caller::{CallerIdentity, CallerKind, TokenScope},
    canonical::{ContentPart, ReasoningOrigin, StreamEvent, WireProtocol},
    ids::{AccountId, AttemptId, MachineId, RequestId},
    ledger::store::GatewayStore,
    provider::{AccountCtx, AttemptCtx, Channel, PassthroughRewrite, ProviderAdapter, ProviderError,
        ProviderFamily, UpstreamBody, UpstreamOperation,
        openai::{OpenAiAdapter, OpenAiEndpoints, ws::Session}},
    store::StoreError,
};
use serde_json::{Value, json};
use std::sync::Arc;
use support::mock_upstream::{MockUpstream, Reply, WsFrame, WsStep};
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

fn caller() -> CallerIdentity {
    CallerIdentity {
        machine: MachineId::new("synthetic-machine"),
        kind: CallerKind::ManagedSession {
            thread_id: "thread".into(), binding_id: "binding".into(), native_session_id: "native-session".into(),
        },
        scope: TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX },
    }
}
fn context(caller: &CallerIdentity, session: Option<Arc<Session>>) -> AttemptCtx {
    let id = AccountId::new("synthetic-account");
    let access = AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Bearer("synthetic-test-grant".to_owned().into()), expires_ms: None };
    AttemptCtx { request: RequestId::generate(), attempt: AttemptId::generate(), operation: UpstreamOperation::Generate,
    stream: true, native_tools: Default::default(), client_frames: None, session,
    native: None,
    caller: Some(Arc::new(caller.clone())), input_accepted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    account: AccountCtx {
        record: AccountRecord {
            id: id.clone(), family: ProviderFamily::OpenAi, channel: Channel::ApiKey { workspace_id: None },
            label: "test".into(), plan: None, secret: SecretRef::for_account(&id), state: AccountState::Ready,
            origin: MachineId::new("local"), sync: SecretSyncScope::ThisMachine, created_ms: 0, updated_ms: 0,
        }, access: access.clone(), proxy: None, headers: HeaderMap::new(),
    }, access, upstream_model: "gpt-5.4".into(), proxy: None, extra_headers: HeaderMap::new(), timeouts: { let deadline = Instant::now() + Duration::from_secs(5); noli_gateway::provider::AttemptTimeouts { first_event: deadline, total: Some(deadline) } }, progress: Default::default(),  }
}
fn adapter(up: &MockUpstream, store: Arc<GatewayStore>) -> OpenAiAdapter {
    let root: url::Url = format!("{}/", up.base_url()).parse().unwrap();
    OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: root.clone() })
        .unwrap().with_replay_store(store)
}
fn opaque(id: &str, cipher: &str) -> Value {
    json!({"type":"reasoning","id":id,"encrypted_content":cipher,"summary":[]})
}
fn create(input: Value) -> Value {
    json!({"type":"response.create","model":"gpt-5.4","instructions":"synthetic","stream":true,"store":false,"input":input})
}
fn body(value: &Value) -> UpstreamBody {
    native_body(Bytes::from(value.to_string()))
}
fn native_body(bytes: Bytes) -> UpstreamBody {
    UpstreamBody::Passthrough { protocol: WireProtocol::OpenAiResponses, bytes, rewrite: PassthroughRewrite::default() }
}
fn created(id: &str) -> WsStep {
    WsStep::Send(WsFrame::Text(json!({"type":"response.created","response":{"id":id,"model":"gpt-5.4","status":"in_progress","output":[]}}).to_string()))
}
fn completed(id: &str, items: Vec<Value>) -> WsStep {
    WsStep::Send(WsFrame::Text(json!({"type":"response.completed","response":{"id":id,"model":"gpt-5.4","status":"completed","output":items,"usage":{"input_tokens":1,"output_tokens":0}}}).to_string()))
}
fn response(id: &str, item: Value) -> Reply {
    Reply::websocket([
        WsStep::Expect, created(id),
        WsStep::Send(WsFrame::Text(json!({"type":"response.output_item.added","output_index":0,"item":{"type":"reasoning","id":item["id"],"summary":[]}}).to_string())),
        WsStep::Send(WsFrame::Text(json!({"type":"response.output_item.done","output_index":0,"item":item.clone()}).to_string())),
        completed(id, vec![item]), WsStep::Hang,
    ])
}
async fn consume(mut response: noli_gateway::provider::UpstreamResponse) -> Vec<Bytes> {
    let mut terminal = 0;
    let mut raw = Vec::new();
    while let Some(chunk) = response.body.next().await {
        let chunk = chunk.unwrap();
        assert!(!chunk.events.iter().any(|event| matches!(event, StreamEvent::Error(_))));
        terminal += chunk.events.iter().filter(|event| event.is_terminal()).count();
        raw.push(chunk.raw);
    }
    assert_eq!(terminal, 1);
    raw
}
async fn observe(provider: &OpenAiAdapter, up: &MockUpstream, item: Value, identity: &CallerIdentity) {
    let index = up.requests().len();
    up.push(Method::GET, "/responses", response("observed-response", item));
    let disconnect = CancellationToken::new();
    consume(provider.send(context(identity, Some(Session::new(identity, disconnect.clone()))),
        body(&create(json!([{"role":"user","content":"first"}]))), CancellationToken::new()).await.unwrap()).await;
    disconnect.cancel(); up.wait_end(index).await;
}
fn canonical(value: &Value) -> noli_gateway::canonical::CanonicalRequest {
    noli_gateway::protocol::parse_request(WireProtocol::OpenAiResponses, value.to_string().as_bytes(), None).unwrap()
}
fn db_error(error: rusqlite::Error) -> StoreError { StoreError::Database(error.to_string()) }
fn fail_writes(store: &GatewayStore) {
    store.write_blocking(|conn| conn.execute_batch("CREATE TRIGGER deny_reasoning BEFORE INSERT ON reasoning_provenance BEGIN SELECT RAISE(FAIL, 'synthetic write failure'); END;").map_err(db_error)).unwrap();
}

#[tokio::test]
async fn full_history_reopens_store_adapter_and_authenticated_socket_with_exact_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let up = MockUpstream::start().await;
    let store = Arc::new(GatewayStore::open(directory.path()).unwrap());
    let provider = adapter(&up, store.clone());
    let identity = caller();
    let item = opaque("synthetic-opaque-item", "synthetic-opaque-ciphertext");
    observe(&provider, &up, item, &identity).await;
    drop(provider); drop(store);
    let store = Arc::new(GatewayStore::open(directory.path()).unwrap());
    let provider = adapter(&up, store.clone());
    // Whitespace, Unicode spelling and number representation must survive too.
    let raw = Bytes::from_static(br#"{ "type":"response.create", "model":"gpt-5.4", "instructions":"synthetic", "stream":true, "store":false, "input":[{"type":"reasoning", "id":"synthetic-opaque-item", "encrypted_content":"synthetic-opaque-ciphertext", "summary":[]}, {"role":"user","content":[{"type":"input_text","text":"\u006eext"}]}], "client_metadata":{"number":1.00} }"#);
    let request = noli_gateway::protocol::parse_request(WireProtocol::OpenAiResponses, &raw, None).unwrap();
    let origin = provider.reasoning_origin(&request, &identity).await.unwrap().unwrap();
    assert_eq!(origin.account, AccountId::new("synthetic-account"));
    assert_eq!(origin.upstream_model, "gpt-5.4");
    up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("reopened"), completed("reopened", vec![]), WsStep::Hang]));
    let disconnect = CancellationToken::new();
    consume(provider.send(context(&identity, Some(Session::new(&identity, disconnect.clone()))), native_body(raw.clone()), CancellationToken::new()).await.unwrap()).await;
    let requests = up.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].ws_received, [WsFrame::Text(String::from_utf8(raw.to_vec()).unwrap())]);
    disconnect.cancel(); up.wait_end(1).await;
    let conn = rusqlite::Connection::open(store.path()).unwrap();
    let columns: Vec<String> = conn.prepare("PRAGMA table_info(reasoning_provenance)").unwrap().query_map([], |row| row.get(1)).unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(columns, ["fingerprint", "caller_fingerprint", "origin_json", "poisoned", "created_ms"]);
    let rows: Vec<(Vec<u8>, Vec<u8>, String)> = conn.prepare("SELECT fingerprint,caller_fingerprint,origin_json FROM reasoning_provenance").unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(rows.len(), 3, "ciphertext, item and exact item/ciphertext pair only; no socket response id");
    for (fingerprint, caller_fingerprint, origin) in rows {
        assert_eq!(fingerprint.len(), 32); assert_eq!(caller_fingerprint.len(), 32);
        assert!(!origin.contains("synthetic-opaque")); assert!(!origin.contains("synthetic-test-grant"));
    }
    drop(conn); drop(provider); drop(store);
    let persisted = std::fs::read(directory.path().join("gateway/gateway.db")).unwrap();
    for forbidden in [b"synthetic-opaque-ciphertext".as_slice(), b"synthetic-opaque-item".as_slice(), b"synthetic-test-grant".as_slice()] {
        assert!(!persisted.windows(forbidden.len()).any(|bytes| bytes == forbidden));
    }
}

#[tokio::test]
async fn reopened_evidence_rejects_foreign_unknown_and_tampered_history_before_upstream() {
    let directory = tempfile::tempdir().unwrap();
    let up = MockUpstream::start().await;
    let store = Arc::new(GatewayStore::open(directory.path()).unwrap());
    let provider = adapter(&up, store.clone());
    let identity = caller();
    observe(&provider, &up, opaque("item-a", "cipher-a"), &identity).await;
    observe(&provider, &up, opaque("item-b", "cipher-b"), &identity).await;
    drop(provider); drop(store);
    let provider = adapter(&up, Arc::new(GatewayStore::open(directory.path()).unwrap()));
    for change in ["account", "model", "caller", "machine", "unknown", "cipher", "item", "pair", "scope_session", "provider"] {
        let mut identity = identity.clone();
        if change == "caller" {
            let CallerKind::ManagedSession { binding_id, .. } = &mut identity.kind else { panic!("managed"); };
            *binding_id = "foreign-binding".into();
        }
        if change == "machine" { identity.machine = MachineId::new("foreign-machine"); }
        let session = Session::new(&identity, CancellationToken::new());
        let mut ctx = context(&identity, Some(session));
        let mut value = create(json!([opaque("item-a", "cipher-a")]));
        match change {
            "account" => ctx.account.record.id = AccountId::new("foreign-account"),
            "model" => { ctx.upstream_model = "gpt-5.3-codex".into(); value["model"] = json!("gpt-5.3-codex"); },
            "unknown" => value["input"] = json!([opaque("unknown-item", "unknown-cipher")]),
            "cipher" => value["input"][0]["encrypted_content"] = json!("tampered-cipher"),
            "item" => value["input"][0]["id"] = json!("tampered-id"),
            "pair" => value["input"][0]["encrypted_content"] = json!("cipher-b"),
            "scope_session" => ctx.caller = Some(Arc::new({ let mut other = identity.clone(); other.machine = MachineId::new("other"); other })),
            "provider" => ctx.account.record.family = ProviderFamily::Anthropic,
            _ => {},
        }
        assert!(matches!(provider.send(ctx, body(&value), CancellationToken::new()).await, Err(ProviderError::Unsupported(_))), "{change}");
        assert_eq!(up.requests().len(), 2, "{change} must never open or write upstream");
    }
    for change in ["caller", "unknown", "pair"] {
        let mut identity = identity.clone(); let mut value = create(json!([opaque("item-a", "cipher-a")]));
        if change == "caller" { identity.machine = MachineId::new("another"); }
        if change == "unknown" { value["input"][0]["encrypted_content"] = json!("unknown"); }
        if change == "pair" { value["input"][0]["encrypted_content"] = json!("cipher-b"); }
        assert!(provider.reasoning_origin(&canonical(&value), &identity).await.is_err(), "{change} pre-router evidence must reject");
    }
    let independent = create(json!([opaque("independent-provider-item", "independent-provider-cipher")]));
    assert_eq!(provider.reasoning_origin(&canonical(&independent), &identity).await.unwrap(), None, "unobserved OpenAI evidence does not constrain an independent compatible provider");
    assert!(provider.send(context(&identity, Some(Session::new(&identity, CancellationToken::new()))), body(&independent), CancellationToken::new()).await.is_err(), "actual OpenAI dispatch still rejects unknown history");
    assert_eq!(up.requests().len(), 2);
}

#[tokio::test]
async fn renewed_caller_token_scope_reuses_same_authenticated_history() {
    let directory = tempfile::tempdir().unwrap(); let up = MockUpstream::start().await;
    let provider = adapter(&up, Arc::new(GatewayStore::open(directory.path()).unwrap()));
    let mut identity = caller();
    observe(&provider, &up, opaque("renewed-item", "renewed-cipher"), &identity).await;
    identity.scope.expires_ms = 123456;
    identity.scope.budget_usd_micros = Some(100);
    let request = create(json!([opaque("renewed-item", "renewed-cipher")]));
    assert!(provider.reasoning_origin(&canonical(&request), &identity).await.unwrap().is_some());
    up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("renewed"), completed("renewed", vec![]), WsStep::Hang]));
    let disconnect = CancellationToken::new();
    consume(provider.send(context(&identity, Some(Session::new(&identity, disconnect.clone()))), body(&request), CancellationToken::new()).await.unwrap()).await;
    disconnect.cancel(); up.wait_end(1).await;
}

#[tokio::test]
async fn persisted_full_history_never_authorizes_previous_response_id_on_new_socket() {
    let directory = tempfile::tempdir().unwrap(); let up = MockUpstream::start().await;
    let store = Arc::new(GatewayStore::open(directory.path()).unwrap()); let provider = adapter(&up, store.clone());
    let identity = caller(); observe(&provider, &up, opaque("delta-item", "delta-cipher"), &identity).await;
    drop(provider); drop(store);
    let provider = adapter(&up, Arc::new(GatewayStore::open(directory.path()).unwrap()));
    let mut value = create(json!([opaque("delta-item", "delta-cipher")]));
    value["previous_response_id"] = json!("observed-response");
    assert!(provider.reasoning_origin(&canonical(&value), &identity).await.unwrap().is_some());
    assert!(matches!(provider.send(context(&identity, Some(Session::new(&identity, CancellationToken::new()))), body(&value), CancellationToken::new()).await,
        Err(ProviderError::StaleChain { diagnostic: None, .. })));
    assert_eq!(up.requests().len(), 1);
}

#[tokio::test]
async fn unknown_pre_upgrade_history_and_forged_canonical_origin_are_not_imported() {
    let directory = tempfile::tempdir().unwrap(); let up = MockUpstream::start().await;
    let provider = adapter(&up, Arc::new(GatewayStore::open(directory.path()).unwrap())); let identity = caller();
    let value = create(json!([opaque("old-native-item", "old-native-cipher")]));
    let mut request = canonical(&value);
    let ContentPart::Reasoning { encrypted: Some(encrypted), .. } = &mut request.messages[0].content[0] else { panic!("reasoning"); };
    encrypted.origin = Some(ReasoningOrigin { family: ProviderFamily::OpenAi, account: AccountId::new("synthetic-account"), upstream_model: "gpt-5.4".into() });
    assert!(provider.reasoning_origin(&request, &identity).await.is_err());
    assert!(matches!(provider.send(context(&identity, Some(Session::new(&identity, CancellationToken::new()))), UpstreamBody::Canonical(request), CancellationToken::new()).await, Err(ProviderError::Unsupported(_))));
    assert!(up.requests().is_empty());
}

#[tokio::test]
async fn write_failure_withholds_opaque_websocket_frame_and_leaves_no_replay_authority() {
    let directory = tempfile::tempdir().unwrap(); let up = MockUpstream::start().await;
    let store = Arc::new(GatewayStore::open(directory.path()).unwrap()); fail_writes(&store);
    let provider = adapter(&up, store.clone()); let identity = caller(); let item = opaque("failed-item", "failed-cipher");
    up.push(Method::GET, "/responses", response("failed-response", item.clone()));
    let session = Session::new(&identity, CancellationToken::new());
    let mut response = provider.send(context(&identity, Some(session.clone())), body(&create(json!([{"role":"user","content":"first"}]))), CancellationToken::new()).await.unwrap();
    let mut exposed = Vec::new(); let mut failed = false;
    while let Some(chunk) = response.body.next().await {
        match chunk {
            Ok(chunk) => exposed.extend_from_slice(&chunk.raw),
            Err(ProviderError::Transport(message)) => { assert!(message.contains("provenance persistence")); failed = true; },
            Err(error) => panic!("unexpected {error}"),
        }
    }
    assert!(failed);
    assert!(!String::from_utf8(exposed).unwrap().contains("failed-item"), "even item.added is withheld until committed");
    assert_eq!(session.account(), None);
    up.wait_end(0).await;
    let count = store.write_blocking(|conn| conn.query_row("SELECT count(*) FROM reasoning_provenance", [], |row| row.get::<_, i64>(0)).map_err(db_error)).unwrap();
    assert_eq!(count, 0);
    assert!(provider.send(context(&identity, Some(Session::new(&identity, CancellationToken::new()))), body(&create(json!([item]))), CancellationToken::new()).await.is_err());
    assert_eq!(up.requests().len(), 1);
}

#[tokio::test]
async fn split_sse_and_nonstream_json_withhold_raw_ciphertext_on_failed_commit() {
    for stream in [false, true] {
        let directory = tempfile::tempdir().unwrap(); let up = MockUpstream::start().await;
        let store = Arc::new(GatewayStore::open(directory.path()).unwrap()); fail_writes(&store);
        let provider = adapter(&up, store); let identity = caller(); let item = opaque("failed-http-item", "failed-http-cipher");
        let reply = json!({"id":"http-response","object":"response","model":"gpt-5.4","status":"completed","output":[item.clone()],"usage":{"input_tokens":1,"output_tokens":0}});
        if stream {
            let frame = format!("data: {}\r\n\r\n", json!({"type":"response.output_item.done","output_index":0,"item":item}));
            let split = frame.find("cipher").unwrap();
            up.push(Method::POST, "/responses", Reply::chunked("text/event-stream", [Bytes::copy_from_slice(&frame.as_bytes()[..split]), Bytes::copy_from_slice(&frame.as_bytes()[split..])]));
        } else { up.push(Method::POST, "/responses", Reply::json(StatusCode::OK, &reply)); }
        let mut ctx = context(&identity, None); ctx.account.record.channel = Channel::ApiKey { workspace_id: None };
        let value = json!({"model":"gpt-5.4","stream":stream,"input":"first"});
        let mut response = provider.send(ctx, UpstreamBody::Passthrough { protocol: WireProtocol::OpenAiResponses, bytes: Bytes::from(value.to_string()), rewrite: PassthroughRewrite::default() }, CancellationToken::new()).await.unwrap();
        let mut chunks = Vec::new();
        while let Some(chunk) = response.body.next().await { chunks.push(chunk); }
        assert!(chunks.iter().any(|chunk| matches!(chunk, Err(ProviderError::Transport(_)))), "stream={stream}");
        assert!(!chunks.iter().filter_map(|chunk| chunk.as_ref().ok()).any(|chunk| !chunk.raw.is_empty()), "no split ciphertext prefix or JSON body may escape a failed commit");
    }
}

#[tokio::test]
async fn conflicting_upstream_fingerprints_are_permanently_poisoned_across_reopen() {
    for conflict in ["account", "model", "caller"] {
        let directory = tempfile::tempdir().unwrap(); let up = MockUpstream::start().await;
        let store = Arc::new(GatewayStore::open(directory.path()).unwrap()); let provider = adapter(&up, store.clone());
        let identity = caller(); let item = opaque("collision-item", "collision-cipher");
        observe(&provider, &up, item.clone(), &identity).await;
        let mut other = identity.clone();
        if conflict == "caller" { other.machine = MachineId::new("other-machine"); }
        let mut ctx = context(&other, Some(Session::new(&other, CancellationToken::new())));
        if conflict == "account" { ctx.account.record.id = AccountId::new("other-account"); }
        if conflict == "model" { ctx.upstream_model = "gpt-5.3-codex".into(); }
        up.push(Method::GET, "/responses", response("collision-response", item.clone()));
        let response = provider.send(ctx, body(&create(json!([{"role":"user","content":"second"}]))), CancellationToken::new()).await.unwrap();
        let chunks: Vec<_> = response.body.collect().await;
        assert!(chunks.iter().any(|chunk| matches!(chunk, Err(ProviderError::Unsupported(_)))), "{conflict}");
        up.wait_end(1).await;
        drop(provider); drop(store);
        let store = Arc::new(GatewayStore::open(directory.path()).unwrap()); let provider = adapter(&up, store.clone());
        let value = create(json!([item]));
        assert!(provider.reasoning_origin(&canonical(&value), &identity).await.is_err());
        assert!(provider.reasoning_origin(&canonical(&value), &other).await.is_err());
        for identity in [&identity, &other] {
            assert!(provider.send(context(identity, Some(Session::new(identity, CancellationToken::new()))), body(&value), CancellationToken::new()).await.is_err());
        }
        assert_eq!(up.requests().len(), 2, "poisoned history never touches upstream after restart");
        let poisoned = store.write_blocking(|conn| conn.query_row("SELECT count(*) FROM reasoning_provenance WHERE poisoned=1", [], |row| row.get::<_, i64>(0)).map_err(db_error)).unwrap();
        assert!(poisoned >= 1);
    }
}

#[tokio::test]
async fn terminal_only_native_reasoning_and_compaction_are_observed_before_raw_delivery() {
    for item in [opaque("terminal-item", "terminal-cipher"), json!({"type":"compaction","id":"compaction-item","encrypted_content":"compaction-cipher"})] {
        let directory = tempfile::tempdir().unwrap(); let up = MockUpstream::start().await;
        let store = Arc::new(GatewayStore::open(directory.path()).unwrap()); let provider = adapter(&up, store.clone());
        let identity = caller(); let disconnect = CancellationToken::new();
        up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("terminal-only"), completed("terminal-only", vec![item.clone()]), WsStep::Hang]));
        consume(provider.send(context(&identity, Some(Session::new(&identity, disconnect.clone()))), body(&create(json!([{"role":"user","content":"first"}]))), CancellationToken::new()).await.unwrap()).await;
        assert!(provider.reasoning_origin(&canonical(&create(json!([item.clone()]))), &identity).await.unwrap().is_some());
        disconnect.cancel(); up.wait_end(0).await;
        drop(provider); drop(store);
        let provider = adapter(&up, Arc::new(GatewayStore::open(directory.path()).unwrap()));
        assert!(provider.reasoning_origin(&canonical(&create(json!([item]))), &identity).await.unwrap().is_some());
    }
}

#[tokio::test]
async fn replay_renews_old_evidence_and_retention_never_removes_collisions() {
    let directory = tempfile::tempdir().unwrap();
    let up = MockUpstream::start().await;
    let store = Arc::new(GatewayStore::open(directory.path()).unwrap());
    let provider = adapter(&up, store.clone());
    let identity = caller();
    let item = opaque("retained-item", "retained-cipher");
    observe(&provider, &up, item.clone(), &identity).await;
    store.write_blocking(|conn| { conn.execute("UPDATE reasoning_provenance SET created_ms=0", []).map_err(db_error)?; Ok(()) }).unwrap();
    let revision = store.revision();
    assert!(provider.reasoning_origin(&canonical(&create(json!([item.clone()]))), &identity).await.unwrap().is_some());
    assert_eq!(store.revision(), revision + 1, "one transaction renews all authenticated replay fingerprints");
    let revision = store.revision();
    assert!(provider.reasoning_origin(&canonical(&create(json!([item]))), &identity).await.unwrap().is_some());
    assert_eq!(store.revision(), revision, "same-day replay renewal is read-only");
    store.write_blocking(|conn| { conn.execute("UPDATE reasoning_provenance SET created_ms=0,poisoned=CASE WHEN fingerprint=(SELECT fingerprint FROM reasoning_provenance LIMIT 1) THEN 1 ELSE 0 END", []).map_err(db_error)?; Ok(()) }).unwrap();
    assert_eq!(store.prune_reasoning(noli_gateway::pricing::feed::now_ms()).await.unwrap(), 2);
    let poisoned = store.read_blocking(|conn| conn.query_row("SELECT count(*) FROM reasoning_provenance WHERE poisoned=1", [], |row| row.get::<_, i64>(0)).map_err(db_error)).unwrap();
    assert_eq!(poisoned, 1);
}

#[tokio::test]
async fn repeated_authenticated_items_and_terminal_frames_do_not_write_again() {
    let directory = tempfile::tempdir().unwrap();
    let up = MockUpstream::start().await;
    let store = Arc::new(GatewayStore::open(directory.path()).unwrap());
    let provider = adapter(&up, store.clone());
    let identity = caller();
    let item = opaque("coalesced-item", "coalesced-cipher");
    observe(&provider, &up, item.clone(), &identity).await;
    let revision = store.revision();
    observe(&provider, &up, item, &identity).await;
    assert_eq!(store.revision(), revision, "already acknowledged evidence is coalesced without a writer job");
}

// PERFORMANCE.md §4/§5/§11: replayed history is verified from memory. An
// unrelated store write no longer invalidates the evidence cache, and the
// pre-routing check completes while every pooled reader is busy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cached_replay_survives_unrelated_writes_and_needs_no_reader() {
    let directory = tempfile::tempdir().unwrap();
    let up = MockUpstream::start().await;
    let store = Arc::new(GatewayStore::open(directory.path()).unwrap());
    let provider = adapter(&up, store.clone());
    let identity = caller();
    let item = opaque("cached-item", "cached-cipher");
    observe(&provider, &up, item.clone(), &identity).await;
    let request = canonical(&create(json!([item])));
    assert!(provider.reasoning_origin(&request, &identity).await.unwrap().is_some());
    store.write_blocking(|conn| conn.execute_batch("CREATE TABLE unrelated(value INTEGER); INSERT INTO unrelated VALUES (1)").map_err(db_error)).unwrap();
    let gate = Arc::new((parking_lot::Mutex::new(false), parking_lot::Condvar::new()));
    let (started, running) = std::sync::mpsc::channel();
    let readers: Vec<_> = (0..4).map(|_| {
        let (store, gate, started) = (store.clone(), gate.clone(), started.clone());
        std::thread::spawn(move || store.read_blocking(move |_| {
            started.send(()).unwrap();
            let (lock, wake) = &*gate;
            let mut released = lock.lock();
            wake.wait_while(&mut released, |released| !*released);
            Ok(())
        }))
    }).collect();
    for _ in 0..4 { running.recv().unwrap(); }
    let revision = store.revision();
    let origin = tokio::time::timeout(Duration::from_secs(2), provider.reasoning_origin(&request, &identity)).await;
    { let (lock, wake) = &*gate; *lock.lock() = true; wake.notify_all(); }
    for reader in readers { reader.join().unwrap().unwrap(); }
    assert!(origin.expect("replay verification waited for a database reader").unwrap().is_some());
    assert_eq!(store.revision(), revision, "verification of fresh evidence writes nothing");
}

// PERFORMANCE.md §4/§11: a preparation-time cache miss reads evidence on the
// blocking pool. With every pooled reader held, the single runtime thread
// keeps serving other tasks, and the request still succeeds afterwards.
#[tokio::test(flavor = "current_thread")]
async fn preparation_cache_miss_never_blocks_the_runtime() {
    let directory = tempfile::tempdir().unwrap();
    let up = MockUpstream::start().await;
    let store = Arc::new(GatewayStore::open(directory.path()).unwrap());
    let identity = caller();
    let item = opaque("miss-item", "miss-cipher");
    observe(&adapter(&up, store.clone()), &up, item.clone(), &identity).await;
    // A fresh adapter has an empty evidence cache: preparation must read.
    let provider = Arc::new(adapter(&up, store.clone()));
    let gate = Arc::new((parking_lot::Mutex::new(false), parking_lot::Condvar::new()));
    let (started, running) = std::sync::mpsc::channel();
    let readers: Vec<_> = (0..4).map(|_| {
        let (store, gate, started) = (store.clone(), gate.clone(), started.clone());
        std::thread::spawn(move || store.read_blocking(move |_| {
            started.send(()).unwrap();
            let (lock, wake) = &*gate;
            let mut released = lock.lock();
            // Watchdog: a blocked runtime thread could never release us.
            wake.wait_while_for(&mut released, |released| !*released, Duration::from_secs(3));
            Ok(())
        }))
    }).collect();
    for _ in 0..4 { running.recv().unwrap(); }
    up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("miss"), completed("miss", vec![]), WsStep::Hang]));
    let disconnect = CancellationToken::new();
    let request = create(json!([item, {"role":"user","content":"next"}]));
    let send = tokio::spawn({
        let (provider, identity, disconnect) = (provider.clone(), identity.clone(), disconnect.clone());
        async move { provider.send(context(&identity, Some(Session::new(&identity, disconnect))), body(&request), CancellationToken::new()).await }
    });
    let started = std::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let responsive = started.elapsed();
    { let (lock, wake) = &*gate; *lock.lock() = true; wake.notify_all(); }
    for reader in readers { reader.join().unwrap().unwrap(); }
    assert!(responsive < Duration::from_secs(1), "the runtime thread blocked on the reader pool for {responsive:?}");
    consume(send.await.unwrap().expect("authenticated evidence is accepted after the read")).await;
    disconnect.cancel();
}
