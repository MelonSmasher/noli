//! Explicit opt-in only. Never print provider bodies, tokens or token-file paths.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use futures::StreamExt;
use http::HeaderMap;
use noli_gateway::{
    accounts::{AccountRecord, AccountState, SecretSyncScope},
    auth::{AccessGrant, AuthHeader, SecretRef},
    canonical::{StreamEvent, WireProtocol},
    ids::{AccountId, AttemptId, MachineId, RequestId},
    provider::{
        AccountCtx, AttemptCtx, Channel, ProviderAdapter, ProviderFamily, UpstreamBody,
        UpstreamOperation,
        openai::{OpenAiAdapter, ResponsesTransport},
    },
};
use serde_json::{Value, json};
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

async fn conversation(websocket: bool) {
    // A second gate protects CI even when a broad runner includes ignored tests.
    assert!(
        std::env::var("NOLI_GW_LIVE_OPENAI").as_deref() == Ok("1")
            && std::env::var_os("CI").is_none(),
        "live tests require NOLI_GW_LIVE_OPENAI=1 outside CI"
    );
    let secret = Zeroizing::new(std::env::var("NOLI_GW_LIVE_OPENAI_API_KEY").expect("live credential env is required"));
    let model = std::env::var("NOLI_GW_LIVE_OPENAI_MODEL")
    .unwrap_or_else(|_| "gpt-5.4".into());
    let adapter = OpenAiAdapter::new()
        .unwrap()
        .with_responses_transport(if websocket {
            ResponsesTransport::WebSocket
        } else {
            ResponsesTransport::Http
        });
    let id = AccountId::new("live-openai");
    let access = AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Bearer(secret),
    expires_ms: None,
    };
    let account = AccountCtx {
        record: AccountRecord {
            id: id.clone(),
            family: ProviderFamily::OpenAi,
            channel: Channel::ApiKey { workspace_id: None },
            label: "Live".into(),
            plan: None,
            secret: SecretRef::for_account(&id),
            state: AccountState::Ready,
            origin: MachineId::new("live"),
            sync: SecretSyncScope::ThisMachine,
            created_ms: 0,
            updated_ms: 0,
        },
        access: access.clone(),
        proxy: None,
        headers: HeaderMap::new(),
    };
    let make_ctx = || AttemptCtx { request: RequestId::generate(),
    attempt: AttemptId::generate(),
    operation: UpstreamOperation::Generate,
    stream: true,
    native_tools: Default::default(),
    client_frames: None,
    session: None,
    caller: None,
    native: None,
    input_accepted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    account: account.clone(),
    access: access.clone(),
    upstream_model: model.clone(),
    proxy: None,
    extra_headers: HeaderMap::new(), timeouts: { let deadline = Instant::now() + Duration::from_secs(180); noli_gateway::provider::AttemptTimeouts { first_event: deadline, total: Some(deadline) } }, progress: Default::default(),  };
    let cancel = CancellationToken::new();
    assert!(
        adapter
            .discover(&account, &cancel)
            .await
            .unwrap()
            .iter()
            .any(|m| m.id == model)
    );
    let mut request = json!({"model":model,"stream":true,"store":false,"input":"Call echo with the word ready, then explain in one sentence why 17 is prime.","reasoning":{"effort":"medium"},"include":["reasoning.encrypted_content"],"tools":[{"type":"function","name":"echo","description":"Return a word","parameters":{"type":"object","properties":{"word":{"type":"string"}},"required":["word"],"additionalProperties":false},"strict":true}],"tool_choice":{"type":"function","name":"echo"}});
    let canonical = noli_gateway::protocol::parse_request(
        WireProtocol::OpenAiResponses,
        request.to_string().as_bytes(),
        None,
    )
    .unwrap();
    let first = adapter
        .send(
            make_ctx(),
            UpstreamBody::Canonical(canonical),
            cancel.clone(),
        )
        .await
        .unwrap();
    let mut assembler = noli_gateway::protocol::ResponseAssembler::default();
    let mut stream = first.body;
    while let Some(chunk) = stream.next().await {
        for event in chunk.unwrap().events {
            assembler.push(&event).unwrap();
        }
    }
    let result = assembler.finish().unwrap();
    assert!(result.usage.reasoning.value().is_some());
    let mut input = vec![
        json!({"role":"user","content":"Call echo with the word ready, then explain why 17 is prime."}),
    ];
    let encoded =
        noli_gateway::protocol::emit_response(WireProtocol::OpenAiResponses, &result).unwrap();
    let value: Value = serde_json::from_slice(&encoded).unwrap();
    input.extend(value["output"].as_array().unwrap().iter().cloned());
    let mut calls = 0;
    for item in value["output"].as_array().unwrap() {
        if item["type"] == "function_call" {
            let id = item["call_id"].as_str().unwrap();
            input.push(json!({"type":"function_call_output","call_id":id,"output":"ready"}));
            calls += 1;
        }
    }
    assert!(calls > 0);
    request["input"] = Value::Array(input);
    request["tool_choice"] = json!("none");
    let canonical = noli_gateway::protocol::parse_request(
        WireProtocol::OpenAiResponses,
        request.to_string().as_bytes(),
        None,
    )
    .unwrap();
    let mut response = adapter
        .send(make_ctx(), UpstreamBody::Canonical(canonical), cancel)
        .await
        .unwrap()
        .body;
    let mut text = false;
    let mut stop = false;
    while let Some(chunk) = response.next().await {
        for event in chunk.unwrap().events {
            assert!(!matches!(event, StreamEvent::Error(_)));
            text |= matches!(event, StreamEvent::TextDelta { .. });
            stop |= matches!(event, StreamEvent::Stop(_));
        }
    }
    assert!(text && stop);
}
#[tokio::test]
#[ignore = "requires NOLI_GW_LIVE_OPENAI_API_KEY; incurs provider usage"]
async fn api_key_streaming_tools_reasoning() {
    conversation(false).await;
}
#[tokio::test]
#[ignore = "requires NOLI_GW_LIVE_OPENAI_API_KEY; incurs provider usage"]
async fn api_key_websocket_tools_reasoning() {
    conversation(true).await;
}
