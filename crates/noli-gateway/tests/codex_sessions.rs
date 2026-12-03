//! Metered OpenAI Responses WebSocket continuation and authenticated session tests.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[allow(dead_code)]
mod support;
use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, HeaderValue, Method};
use noli_gateway::{
    accounts::{AccountRecord, AccountState, SecretSyncScope},
    auth::{AccessGrant, AuthHeader, SecretRef},
    caller::{CallerIdentity, CallerKind, TokenScope},
    canonical::{GatewayError, StreamEvent, UpstreamErrorCode, UpstreamTransportCategory, WireProtocol},
    ids::{AccountId, AttemptId, MachineId, RequestId},
    provider::{AccountCtx, AttemptCtx, Channel, PassthroughRewrite, ProviderAdapter, ProviderError, ProviderFamily, UpstreamBody, UpstreamOperation,
        openai::{OpenAiAdapter, OpenAiEndpoints, ws::Session}},
};
use serde_json::{Value, json};
use std::sync::Arc;
use support::mock_upstream::{MockUpstream, Outcome, Reply, WsFrame, WsStep};
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

fn caller(name: &str) -> CallerIdentity {
    CallerIdentity {
        machine: MachineId::new("synthetic"),
        kind: CallerKind::ManagedSession { thread_id: name.into(), binding_id: name.into(), native_session_id: name.into() },
        scope: TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX },
    }
}
fn context(session: Arc<Session>) -> AttemptCtx {
    let id = AccountId::new("account");
    let access = AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Bearer("synthetic-test-grant".to_owned().into()), expires_ms: None };
    AttemptCtx { request: RequestId::generate(), attempt: AttemptId::generate(), operation: UpstreamOperation::Generate,
    stream: true, native_tools: Default::default(), client_frames: None, session: Some(session),
    caller: None,
    native: None,
    input_accepted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    account: AccountCtx {
        record: AccountRecord { id: id.clone(), family: ProviderFamily::OpenAi, channel: Channel::ApiKey { workspace_id: None }, label: "test".into(), plan: None,
            secret: SecretRef::for_account(&id), state: AccountState::Ready, origin: MachineId::new("local"), sync: SecretSyncScope::ThisMachine, created_ms: 0, updated_ms: 0 },
        access: access.clone(), proxy: None, headers: HeaderMap::new(),
    }, access, upstream_model: "gpt-5.4".into(), proxy: None, extra_headers: HeaderMap::new(), timeouts: { let deadline = Instant::now() + Duration::from_secs(5); noli_gateway::provider::AttemptTimeouts { first_event: deadline, total: Some(deadline) } }, progress: Default::default(),  }
}
fn adapter(up: &MockUpstream) -> OpenAiAdapter {
    let root: url::Url = format!("{}/", up.base_url()).parse().unwrap();
    OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: root }).unwrap()
}
fn create(previous: Option<&str>) -> Value {
    let mut value = json!({"type":"response.create","model":"gpt-5.4","instructions":"synthetic","stream":true,"store":false,"input":[{"role":"user","content":[{"type":"input_text","text":"turn"}]}]});
    if let Some(id) = previous { value["previous_response_id"] = json!(id); }
    value
}
fn body(value: Value) -> UpstreamBody {
    UpstreamBody::Passthrough { protocol: WireProtocol::OpenAiResponses, bytes: Bytes::from(value.to_string()), rewrite: PassthroughRewrite::default() }
}
fn created(id: &str) -> WsStep { WsStep::Send(WsFrame::Text(json!({"type":"response.created","response":{"id":id,"model":"gpt-5.4","status":"in_progress","output":[]}}).to_string())) }
fn completed(id: &str) -> WsStep { WsStep::Send(WsFrame::Text(json!({"type":"response.completed","response":{"id":id,"model":"gpt-5.4","status":"completed","output":[],"usage":{"input_tokens":1,"output_tokens":0}}}).to_string())) }
async fn consume(mut response: noli_gateway::provider::UpstreamResponse) {
    let mut terminal = 0;
    while let Some(chunk) = response.body.next().await {
        let chunk = chunk.unwrap();
        assert!(!chunk.events.iter().any(|event| matches!(event, StreamEvent::Error(_))));
        terminal += chunk.events.iter().filter(|event| event.is_terminal()).count();
    }
    assert_eq!(terminal, 1);
}

#[tokio::test]
async fn two_turn_delta_chains_use_one_actual_socket() {
    let up = MockUpstream::start().await;
    up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), completed("one"), WsStep::Expect, created("two"), completed("two"), WsStep::Hang]));
    let adapter = adapter(&up);
    let disconnect = CancellationToken::new();
    let session = Session::new(&caller("first"), disconnect.clone());
    consume(adapter.send(context(session.clone()), body(create(None)), CancellationToken::new()).await.unwrap()).await;
    consume(adapter.send(context(session.clone()), body(create(Some("one"))), CancellationToken::new()).await.unwrap()).await;
    let requests = up.requests();
    assert_eq!(requests.len(), 1, "two actual response.create frames must share one upgrade");
    assert_eq!(requests[0].ws_received.len(), 2);
    let WsFrame::Text(frame) = &requests[0].ws_received[1] else { panic!("text"); };
    assert_eq!(serde_json::from_str::<Value>(frame).unwrap()["previous_response_id"], "one");
    disconnect.cancel();
    assert_eq!(up.wait_end(0).await.outcome, Outcome::Abandoned);
    assert_eq!(session.account(), None);
}

#[tokio::test]
async fn delta_rejects_other_connection_account_model_grant_proxy_headers_and_options() {
    for change in ["connection", "account", "model", "grant", "grant_expiry", "proxy", "headers", "generation", "options", "old_id"] {
        let up = MockUpstream::start().await;
        up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), completed("one"), WsStep::Hang]));
        let adapter = adapter(&up);
        let disconnect = CancellationToken::new();
        let session = Session::new(&caller("first"), disconnect.clone());
        consume(adapter.send(context(session.clone()), body(create(None)), CancellationToken::new()).await.unwrap()).await;
        assert!(!session.belongs_to(&caller("another")));
        let mut ctx = context(session.clone());
        let mut value = create(Some("one"));
        match change {
            "connection" => ctx.session = Some(Session::new(&caller("first"), CancellationToken::new())),
            "account" => ctx.account.record.id = AccountId::new("different"),
            "model" => { ctx.upstream_model = "gpt-4.1".into(); value["model"] = json!("gpt-4.1"); },
            "grant" => ctx.access.header = AuthHeader::Bearer("rotated-synthetic-grant".to_owned().into()),
            "grant_expiry" => ctx.access.expires_ms = Some(0),
            "proxy" => ctx.proxy = Some(noli_gateway::provider::ProxySpec::Url("http://127.0.0.1:1".parse().unwrap())),
            "headers" => { ctx.account.headers.insert("openai-organization", HeaderValue::from_static("changed")); },
            "generation" => ctx.account.record.updated_ms = 1,
            "options" => value["instructions"] = json!("changed"),
            "old_id" => value["previous_response_id"] = json!("not-one"),
            _ => unreachable!(),
        }
        let error = adapter.send(ctx, body(value), CancellationToken::new()).await.unwrap_err();
        assert!(matches!(error, ProviderError::StaleChain { diagnostic: None, .. }), "{change}: {error}");
        assert_eq!(up.requests().len(), 1);
        assert_eq!(up.requests()[0].ws_received.len(), 1, "rejected chains never touch upstream");
        disconnect.cancel();
        up.wait_end(0).await;
    }
}


#[tokio::test]
async fn native_websocket_creates_preserve_exact_bytes_without_required_rewrite() {
    let up = MockUpstream::start().await;
    up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), completed("one"), WsStep::Expect, created("two"), completed("two"), WsStep::Hang]));
    let adapter = adapter(&up); let disconnect = CancellationToken::new();
    let session = Session::new(&caller("first"), disconnect.clone());
    let initial = Bytes::from_static(br#"{ "type":"response.create", "model":"gpt-5.4", "instructions":"synthetic", "stream":true, "store":false, "input":[{"role":"user","content":[{"type":"input_text","text":"\u0074urn"}]}], "client_metadata":{"number":1.00} }"#);
    let delta = Bytes::from_static(br#"{ "type":"response.create", "model":"gpt-5.4", "instructions":"synthetic", "stream":true, "store":false, "previous_response_id":"one", "input":[{"role":"user","content":[{"type":"input_text","text":"\u006eext"}]}], "client_metadata":{"number":1.00} }"#);
    for bytes in [&initial, &delta] {
        let body = UpstreamBody::Passthrough { protocol: WireProtocol::OpenAiResponses, bytes: bytes.clone(), rewrite: PassthroughRewrite::default() };
        consume(adapter.send(context(session.clone()), body, CancellationToken::new()).await.unwrap()).await;
    }
    assert_eq!(up.requests()[0].ws_received, vec![WsFrame::Text(String::from_utf8(initial.to_vec()).unwrap()), WsFrame::Text(String::from_utf8(delta.to_vec()).unwrap())]);
    disconnect.cancel(); up.wait_end(0).await;
}


#[tokio::test]
async fn cancel_disconnect_and_unpolled_drop_close_active_socket_without_replay() {
    for action in ["cancel", "disconnect", "drop", "unpolled_drop"] {
        let up = MockUpstream::start().await;
        up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), WsStep::Hang]));
        let adapter = adapter(&up); let disconnect = CancellationToken::new(); let cancel = CancellationToken::new();
        let session = Session::new(&caller("first"), disconnect.clone());
        let mut response = adapter.send(context(session.clone()), body(create(None)), cancel.clone()).await.unwrap();
        if action != "unpolled_drop" { response.body.next().await.unwrap().unwrap(); }
        match action {
            "cancel" => cancel.cancel(),
            "disconnect" => disconnect.cancel(),
            "drop" | "unpolled_drop" => {},
            _ => unreachable!(),
        }
        if matches!(action, "cancel" | "disconnect") { assert!(response.body.next().await.unwrap().is_err()); }
        drop(response);
        up.wait_end(0).await;
        assert_eq!(session.account(), None);
        assert_eq!(up.requests().len(), 1);
        assert_eq!(up.requests()[0].ws_received.len(), 1);
    }
}

#[tokio::test]
async fn separate_sessions_run_concurrently_and_same_session_never_double_leases() {
    let up = MockUpstream::start().await;
    for id in ["one", "other"] { up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created(id), WsStep::Hang])); }
    let adapter = adapter(&up); let d1 = CancellationToken::new(); let d2 = CancellationToken::new();
    let s1 = Session::new(&caller("first"), d1.clone()); let s2 = Session::new(&caller("other"), d2.clone());
    let mut a = adapter.send(context(s1.clone()), body(create(None)), CancellationToken::new()).await.unwrap();
    let mut b = adapter.send(context(s2), body(create(None)), CancellationToken::new()).await.unwrap();
    a.body.next().await.unwrap().unwrap(); b.body.next().await.unwrap().unwrap();
    assert!(adapter.send(context(s1), body(create(None)), CancellationToken::new()).await.is_err());
    assert_eq!(up.requests().len(), 2);
    d1.cancel(); d2.cancel(); drop(a); drop(b); up.wait_end(0).await; up.wait_end(1).await;
}

#[tokio::test]
async fn terminal_quota_errors_reset_chain_and_never_reuse_failed_socket() {
    let up = MockUpstream::start().await;
    up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), WsStep::Send(WsFrame::Text(json!({"type":"error","status":429,"error":{"code":"usage_limit_reached"}}).to_string())), WsStep::Hang]));
    let adapter = adapter(&up); let disconnect = CancellationToken::new(); let session = Session::new(&caller("first"), disconnect);
    let mut response = adapter.send(context(session.clone()), body(create(None)), CancellationToken::new()).await.unwrap();
    while let Some(chunk) = response.body.next().await { let _ = chunk; }
    drop(response); up.wait_end(0).await;
    assert!(adapter.send(context(session), body(create(Some("one"))), CancellationToken::new()).await.is_err());
    assert_eq!(up.requests().len(), 1);
}

#[tokio::test]
async fn idle_chain_expiration_is_proactive_and_fail_closed() {
    let up = MockUpstream::start().await;
    up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), completed("one"), WsStep::Hang]));
    let adapter = adapter(&up); let session = Session::new(&caller("first"), CancellationToken::new());
    consume(adapter.send(context(session.clone()), body(create(None)), CancellationToken::new()).await.unwrap()).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::task::yield_now().await;
    assert!(matches!(adapter.send(context(session), body(create(Some("one"))), CancellationToken::new()).await, Err(ProviderError::StaleChain { .. })));
    assert_eq!(up.requests().len(), 1);
}


#[tokio::test]
async fn legitimate_full_history_survives_fresh_authenticated_session() {
    let up = MockUpstream::start().await;
    let opaque = json!({"type":"reasoning","id":"rs-reconnect","encrypted_content":"synthetic-reconnect-cipher","summary":[]});
    up.push(Method::GET, "/responses", Reply::websocket([
        WsStep::Expect, created("one"),
        WsStep::Send(WsFrame::Text(json!({"type":"response.output_item.done","output_index":0,"item":opaque.clone()}).to_string())),
        WsStep::Send(WsFrame::Text(json!({"type":"response.completed","response":{"id":"one","model":"gpt-5.4","status":"completed","output":[opaque.clone()]}}).to_string())),
        WsStep::Hang,
    ]));
    up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("two"), completed("two"), WsStep::Hang]));
    let adapter = adapter(&up);
    let disconnect = CancellationToken::new();
    let identity = caller("first");
    consume(adapter.send(context(Session::new(&identity, disconnect.clone())), body(create(None)), CancellationToken::new()).await.unwrap()).await;
    disconnect.cancel(); up.wait_end(0).await;
    let disconnect = CancellationToken::new();
    let mut replay = create(None); replay["input"] = json!([opaque.clone(), {"role":"user","content":"next"}]);
    consume(adapter.send(context(Session::new(&identity, disconnect.clone())), body(replay.clone()), CancellationToken::new()).await.unwrap()).await;
    let requests = up.requests();
    assert_eq!(requests.len(), 2, "full history opens a fresh actual socket");
    let WsFrame::Text(frame) = &requests[1].ws_received[0] else { panic!("text"); };
    assert_eq!(serde_json::from_str::<Value>(frame).unwrap()["input"], replay["input"], "opaque history is not stripped or rewritten");
    disconnect.cancel(); up.wait_end(1).await;
}

#[tokio::test]
async fn opaque_replay_rejects_another_authenticated_caller_on_same_account_model() {
    let up = MockUpstream::start().await;
    let opaque = json!({"type":"reasoning","id":"rs1","encrypted_content":"synthetic-cipher","summary":[]});
    up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), WsStep::Send(WsFrame::Text(json!({"type":"response.output_item.done","output_index":0,"item":opaque.clone()}).to_string())), WsStep::Send(WsFrame::Text(json!({"type":"response.completed","response":{"id":"one","model":"gpt-5.4","status":"completed","output":[opaque.clone()]}}).to_string())), WsStep::Hang]));
    let adapter = adapter(&up); let disconnect = CancellationToken::new();
    let first = Session::new(&caller("first"), disconnect.clone());
    consume(adapter.send(context(first), body(create(None)), CancellationToken::new()).await.unwrap()).await;
    let second = Session::new(&caller("second"), CancellationToken::new());
    let mut replay = create(None); replay["input"] = json!([opaque]);
    assert!(adapter.send(context(second), body(replay), CancellationToken::new()).await.is_err());
    assert_eq!(up.requests().len(), 1);
    disconnect.cancel(); up.wait_end(0).await;
}


#[tokio::test]
async fn interleaved_response_identity_resets_socket_and_acceptance_fence() {
    let up = MockUpstream::start().await;
    up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), completed("foreign"), WsStep::Hang]));
    let adapter = adapter(&up); let session = Session::new(&caller("first"), CancellationToken::new());
    let ctx = context(session.clone()); let accepted = ctx.input_accepted.clone();
    let mut response = adapter.send(ctx, body(create(None)), CancellationToken::new()).await.unwrap();
    response.body.next().await.unwrap().unwrap();
    assert!(response.body.next().await.unwrap().is_err());
    assert!(accepted.load(std::sync::atomic::Ordering::Acquire));
    up.wait_end(0).await;
    assert_eq!(session.account(), None);
    assert_eq!(up.requests()[0].ws_received.len(), 1);
}

#[tokio::test]
async fn persistent_capacity_is_bounded_without_evicting_active_sessions() {
    let up = MockUpstream::start().await;
    up.repeat(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), completed("one"), WsStep::Hang]));
    let adapter = adapter(&up);
    let mut sessions = Vec::new();
    for index in 0..64 {
        let disconnect = CancellationToken::new();
        let session = Session::new(&caller(&format!("session-{index}")), disconnect.clone());
        consume(adapter.send(context(session.clone()), body(create(None)), CancellationToken::new()).await.unwrap()).await;
        sessions.push((session, disconnect));
    }
    let extra = Session::new(&caller("extra"), CancellationToken::new());
    assert!(matches!(adapter.send(context(extra.clone()), body(create(None)), CancellationToken::new()).await, Err(ProviderError::Upstream { status: 429, .. })));
    assert_eq!(up.requests().len(), 64);
    sessions[0].1.cancel(); up.wait_end(0).await;
    consume(adapter.send(context(extra), body(create(None)), CancellationToken::new()).await.unwrap()).await;
    assert_eq!(up.requests().len(), 65);
    for (_, disconnect) in sessions { disconnect.cancel(); }
}

/// Let the reactor observe a peer close on the pooled, unpolled socket.
async fn settle_close(up: &MockUpstream, index: usize) {
    assert_eq!(up.wait_end(index).await.outcome, Outcome::Cut);
    tokio::time::sleep(Duration::from_millis(50)).await;
}

#[tokio::test]
async fn continuation_after_upstream_closes_idle_socket_is_stale_and_full_replay_succeeds() {
    let up = MockUpstream::start().await;
    // The upstream ends the socket between turns, taking its connection-local
    // store=false chain state with it (#235).
    up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), completed("one"), WsStep::Cut]));
    up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("two"), completed("two"), WsStep::Hang]));
    let adapter = adapter(&up); let disconnect = CancellationToken::new();
    let session = Session::new(&caller("first"), disconnect.clone());
    consume(adapter.send(context(session.clone()), body(create(None)), CancellationToken::new()).await.unwrap()).await;
    settle_close(&up, 0).await;
    let mut delta = create(Some("one")); delta["input"] = json!([{"type":"function_call_output","call_id":"call1","output":"result"}]);
    let error = adapter.send(context(session.clone()), body(delta), CancellationToken::new()).await.unwrap_err();
    assert!(matches!(&error, ProviderError::StaleChain { diagnostic: Some(evidence), .. }
        if evidence.transport_category.is_some()), "a dead chain must ask for full input, not fail the turn: {error}");
    assert_eq!(session.account(), None, "the dead chain is retired");
    let mut replay = create(None);
    replay["input"] = json!([{"role":"user","content":[{"type":"input_text","text":"turn"}]}, {"type":"function_call","call_id":"call1","name":"test","arguments":"{}"}, {"type":"function_call_output","call_id":"call1","output":"result"}]);
    consume(adapter.send(context(session.clone()), body(replay.clone()), CancellationToken::new()).await.unwrap()).await;
    let requests = up.requests();
    assert_eq!(requests.len(), 2, "the full replay opens a fresh upstream socket");
    assert_eq!(requests[0].ws_received.len(), 1, "the continuation never reached the closed socket");
    let WsFrame::Text(frame) = &requests[1].ws_received[0] else { panic!("text"); };
    let replayed: Value = serde_json::from_str(frame).unwrap();
    assert_eq!(replayed["input"], replay["input"], "the full history is forwarded, not rewritten");
    assert!(replayed.get("previous_response_id").is_none());
    disconnect.cancel(); up.wait_end(1).await;
}

#[tokio::test]
async fn full_create_after_upstream_closes_idle_socket_reconnects() {
    let up = MockUpstream::start().await;
    up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), completed("one"), WsStep::Cut]));
    up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("two"), completed("two"), WsStep::Hang]));
    let adapter = adapter(&up); let disconnect = CancellationToken::new();
    let session = Session::new(&caller("first"), disconnect.clone());
    consume(adapter.send(context(session.clone()), body(create(None)), CancellationToken::new()).await.unwrap()).await;
    settle_close(&up, 0).await;
    consume(adapter.send(context(session.clone()), body(create(None)), CancellationToken::new()).await.unwrap()).await;
    assert_eq!(up.requests().len(), 2, "nothing was sent, so a fresh socket is not a retry");
    disconnect.cancel(); up.wait_end(1).await;
}

#[tokio::test]
async fn socket_closing_before_continuation_ack_is_stale_but_full_create_keeps_transport_error() {
    for previous in [Some("one"), None] {
        let up = MockUpstream::start().await;
        up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), completed("one"), WsStep::Expect, WsStep::Close { code: 1011, reason: String::new() }]));
        let adapter = adapter(&up); let disconnect = CancellationToken::new();
        let session = Session::new(&caller("first"), disconnect.clone());
        consume(adapter.send(context(session.clone()), body(create(None)), CancellationToken::new()).await.unwrap()).await;
        let mut response = adapter.send(context(session.clone()), body(create(previous)), CancellationToken::new()).await.unwrap();
        let error = response.body.next().await.unwrap().unwrap_err();
        match previous {
            Some(_) => assert!(matches!(&error, ProviderError::StaleChain { diagnostic: Some(evidence), .. }
                if evidence.transport_category == Some(UpstreamTransportCategory::CloseFrame) && evidence.websocket_close_code == Some(1011)), "{error}"),
            None => assert!(matches!(&error, ProviderError::Upstream { diagnostic: Some(evidence), .. }
                if evidence.websocket_close_code == Some(1011)), "an accepted full create is never misreported as a chain: {error}"),
        }
        assert_eq!(up.requests()[0].ws_received.len(), 2);
        assert_eq!(session.account(), None);
        disconnect.cancel(); up.wait_end(0).await;
    }
}

#[tokio::test]
async fn upstream_chain_rejection_before_output_is_stale_but_other_invalid_requests_are_not() {
    let cases = [
        (json!({"type":"error","status":400,"error":{"type":"invalid_request_error","code":"previous_response_not_found","message":"synthetic","param":"previous_response_id"}}), Some(UpstreamErrorCode::PreviousResponseNotFound)),
        (json!({"type":"error","status":400,"error":{"type":"invalid_request_error","code":"websocket_connection_limit_reached","message":"synthetic"}}), Some(UpstreamErrorCode::Unrecognized)),
        (json!({"type":"error","status":400,"error":{"type":"invalid_request_error","code":null,"message":"synthetic","param":"previous_response_id"}}), None),
        // The #235 field failures: a different upstream rejection that also hit
        // a full-input request. Replaying full input cannot fix it.
        (json!({"type":"error","status":400,"error":{"type":"invalid_request","code":"synthetic_unrecognized","message":"synthetic"}}), None),
    ];
    for (index, (frame, expected_code)) in cases.into_iter().enumerate() {
        let up = MockUpstream::start().await;
        up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), completed("one"), WsStep::Expect, created("two"), WsStep::Send(WsFrame::Text(frame.to_string())), WsStep::Hang]));
        let adapter = adapter(&up); let disconnect = CancellationToken::new();
        let session = Session::new(&caller("first"), disconnect.clone());
        consume(adapter.send(context(session.clone()), body(create(None)), CancellationToken::new()).await.unwrap()).await;
        let response = adapter.send(context(session.clone()), body(create(Some("one"))), CancellationToken::new()).await.unwrap();
        let chunks: Vec<_> = response.body.collect().await;
        let errors: Vec<_> = chunks.iter().flat_map(|chunk| chunk.as_ref().unwrap().events.iter())
            .filter_map(|event| match event { StreamEvent::Error(error) => Some(error), _ => None }).collect();
        assert_eq!(errors.len(), 1, "case {index}");
        let chain = index < 3;
        assert_eq!(matches!(errors[0], GatewayError::StaleChain { diagnostic: Some(_), .. }), chain, "case {index}: {:?}", errors[0]);
        if let (GatewayError::StaleChain { diagnostic: Some(evidence), .. }, Some(code)) = (errors[0], expected_code) {
            assert_eq!(evidence.code, Some(code), "case {index}");
        }
        assert_eq!(session.account(), None, "case {index}: the rejected chain is retired");
        disconnect.cancel(); up.wait_end(0).await;
    }
}

#[tokio::test]
async fn continuation_output_before_acknowledgement_then_close_is_not_stale() {
    let item = json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":"msg-early","role":"assistant","status":"in_progress","content":[]}});
    for end in [WsStep::Close { code: 1011, reason: String::new() }, WsStep::Cut] {
        let up = MockUpstream::start().await;
        // Output arrives before response.created, then the socket ends.
        up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), completed("one"), WsStep::Expect, WsStep::Send(WsFrame::Text(item.to_string())), end.clone()]));
        let adapter = adapter(&up); let disconnect = CancellationToken::new();
        let session = Session::new(&caller("first"), disconnect.clone());
        consume(adapter.send(context(session.clone()), body(create(None)), CancellationToken::new()).await.unwrap()).await;
        let mut response = adapter.send(context(session.clone()), body(create(Some("one"))), CancellationToken::new()).await.unwrap();
        assert!(response.body.next().await.unwrap().is_ok(), "{end:?}: early output is delivered");
        let error = response.body.next().await.unwrap().unwrap_err();
        assert!(matches!(error, ProviderError::Upstream { .. }), "{end:?}: delivered output must not trigger a full replay: {error}");
        assert_eq!(session.account(), None);
        disconnect.cancel(); up.wait_end(0).await;
    }
}

#[tokio::test]
async fn expired_grant_on_full_create_keeps_credential_error() {
    let up = MockUpstream::start().await;
    let adapter = adapter(&up); let disconnect = CancellationToken::new();
    let session = Session::new(&caller("first"), disconnect.clone());
    let mut ctx = context(session.clone());
    ctx.access.expires_ms = Some(0);
    let error = adapter.send(ctx, body(create(None)), CancellationToken::new()).await.unwrap_err();
    assert!(matches!(&error, ProviderError::Unsupported(reason) if reason.contains("credential grant expired")),
        "a full create has no chain to replay: {error}");
    assert!(up.requests().is_empty());
    disconnect.cancel();
}

#[tokio::test]
async fn api_live_frames_are_rejected_without_forwarding_to_upstream() {
    let up = MockUpstream::start().await;
    up.push(Method::GET, "/responses", Reply::websocket([WsStep::Expect, created("one"), WsStep::Hang]));
    let adapter = adapter(&up);
    let session = Session::new(&caller("first"), CancellationToken::new());
    let (sink, frames) = noli_gateway::provider::ClientFrames::channel();
    let mut ctx = context(session.clone());
    ctx.client_frames = Some(frames);
    let mut response = adapter.send(ctx, body(create(None)), CancellationToken::new()).await.unwrap();
    response.body.next().await.unwrap().unwrap();
    sink.try_send(Bytes::from_static(br#"{"type":"response.steer","previous_response_id":"one","input":[{"role":"user","content":"redirect"}]}"#)).unwrap();
    assert!(matches!(response.body.next().await, Some(Err(ProviderError::Unsupported(_)))));
    assert!(response.body.next().await.is_none());
    up.wait_end(0).await;
    assert_eq!(up.requests()[0].ws_received.len(), 1, "only the original create reaches the API");
    assert_eq!(session.account(), None);
}
