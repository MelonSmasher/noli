#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[allow(dead_code)]
mod support;
use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use noli_gateway::accounts::{AccountRecord, AccountState, SecretSyncScope};
use noli_gateway::auth::{AccessGrant, AuthHeader, SecretRef};
use noli_gateway::canonical::*;
use noli_gateway::ids::{AccountId, AttemptId, MachineId, RequestId};
use noli_gateway::protocol::{ResponseAssembler, StreamDecoder, StreamEncoder, StreamTransport};
use noli_gateway::provider::anthropic::{AnthropicAdapter, errors, quota};
use noli_gateway::provider::*;
use serde_json::{Value, json};
use std::time::Duration;
use support::mock_upstream::{MockUpstream, Reply};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const MODEL: &str = "claude-sonnet-4-5";
fn account() -> AccountCtx {
    let id = AccountId::generate();
    let access = AccessGrant { generation: Default::default(), scopes: Default::default(),
    header: AuthHeader::Header {
        name: http::HeaderName::from_static("x-api-key"),
        value: "fixture-api-key".to_owned().into(),
    },
    expires_ms: None,  };
    AccountCtx {
        record: AccountRecord {
            id: id.clone(),
            family: ProviderFamily::Anthropic,
            channel: Channel::ApiKey { workspace_id: None },
            label: "Fixture".into(),
            plan: None,
            secret: SecretRef::for_account(&id),
            state: AccountState::Ready,
            origin: MachineId::new("fixture"),
            sync: SecretSyncScope::ThisMachine,
            created_ms: 1,
            updated_ms: 1,
        },
        access,
        proxy: None,
        headers: HeaderMap::new(),
    }
}
fn context(account: AccountCtx) -> AttemptCtx {
    AttemptCtx {
        request: RequestId::generate(),
        attempt: AttemptId::generate(),
        operation: UpstreamOperation::Generate,
        stream: true,
        native_tools: Default::default(),
        client_frames: None,
        session: None,
        caller: None,
        native: None,
        input_accepted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        access: account.access.clone(),
        account,
        upstream_model: MODEL.into(),
        proxy: None,
        extra_headers: HeaderMap::new(),
        timeouts: noli_gateway::provider::AttemptTimeouts { first_event: Instant::now() + Duration::from_secs(10), total: None },
        progress: Default::default(),
    }
}

fn native(bytes: impl Into<Bytes>) -> UpstreamBody {
    UpstreamBody::Passthrough {
        protocol: WireProtocol::AnthropicMessages,
        bytes: bytes.into(),
        rewrite: PassthroughRewrite::default(),
    }
}
fn request() -> Value {
    json!({"model":MODEL,"max_tokens":4096,"stream":true,"messages":[{"role":"user","content":"hello"}]})
}
fn sse(events: &[Value]) -> Bytes {
    Bytes::from(
        events
            .iter()
            .map(|v| format!("event: {}\ndata: {v}\n\n", v["type"].as_str().unwrap()))
            .collect::<String>(),
    )
}
fn response() -> Value {
    json!({"id":"msg_fixture","type":"message","model":MODEL,"role":"assistant","content":[{"type":"text","text":"hello"}],"stop_reason":"end_turn","usage":{"input_tokens":8,"output_tokens":3}})
}
async fn collect(mut response: UpstreamResponse) -> (Vec<u8>, Vec<StreamEvent>) {
    let mut raw = Vec::new();
    let mut events = Vec::new();
    while let Some(chunk) = response.body.next().await {
        let chunk = chunk.unwrap();
        raw.extend_from_slice(&chunk.raw);
        events.extend(chunk.events);
    }
    (raw, events)
}
fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "fixtures/omp/anthropic-messages/tool-cycle.json"
    ))
    .unwrap()
}
fn adapter(upstream: &MockUpstream) -> AnthropicAdapter {
    AnthropicAdapter::with_base_url(upstream.base_url().parse().unwrap()).unwrap()
}

#[tokio::test]
async fn direct_adapter_rejects_subscriptions_bearers_and_plan_keys_before_dispatch() {
    let upstream = MockUpstream::start().await;
    let adapter = adapter(&upstream);
    let mut subscription = account();
    subscription.record.channel = Channel::Subscription;
    assert!(adapter.capabilities(&subscription.record, MODEL).is_none());
    assert!(adapter.builtin_models(&subscription.record).is_none());
    assert!(matches!(adapter.discover(&subscription, &CancellationToken::new()).await, Err(ProviderError::Unsupported(_))));
    let mut bearer = account();
    bearer.access.header = AuthHeader::Bearer("synthetic-non-api-token".to_owned().into());
    let mut plan_key = account();
    plan_key.access.header = AuthHeader::Header {
        name: http::HeaderName::from_static("x-api-key"),
        value: "sk-ant-oat-synthetic-plan-token".to_owned().into(),
    };
    for account in [subscription, bearer, plan_key] {
        for operation in [UpstreamOperation::Generate, UpstreamOperation::CountTokens] {
            let mut ctx = context(account.clone());
            ctx.operation = operation;
            let progress = ctx.progress.clone();
            assert!(matches!(adapter.send(ctx, native(request().to_string()), CancellationToken::new()).await, Err(ProviderError::Unsupported(_))));
            assert_eq!(progress.dispatch_count(), 0);
        }
    }
    assert!(upstream.requests().is_empty());
}

#[tokio::test]
async fn api_requests_preserve_caller_body_without_cli_identity_or_session_emulation() {
    let upstream = MockUpstream::start().await;
    upstream.push(Method::POST, "/v1/messages", Reply::json(StatusCode::OK, &response()));
    let adapter = adapter(&upstream);
    let raw = format!(r#" {{"model":"{MODEL}","stream":false,"max_tokens":4096,"metadata":{{"user_id":"caller-owned"}},"system":[{{"type":"text","text":"Stable instructions","cache_control":{{"type":"ephemeral","ttl":"1h"}}}}],"messages":[{{"role":"user","content":"hello"}}]}} "#);
    collect(adapter.send(context(account()), native(raw.clone()), CancellationToken::new()).await.unwrap()).await;
    let sent = &upstream.requests()[0];
    assert_eq!(sent.body, raw.as_bytes());
    assert_eq!(sent.headers["x-api-key"], "fixture-api-key");
    assert_eq!(sent.headers["anthropic-version"], "2023-06-01");
    assert!(sent.query.is_none());
    for name in ["authorization", "x-app", "anthropic-dangerous-direct-browser-access", "x-claude-code-session-id", "x-client-request-id"] {
        assert!(!sent.headers.contains_key(name), "unexpected emulated header: {name}");
    }
    assert!(!sent.headers.keys().any(|name| name.as_str().starts_with("x-stainless-")));
}

#[tokio::test]
async fn workspace_accounts_name_their_saved_workspace_and_refuse_another() {
    let upstream = MockUpstream::start().await;
    upstream.repeat(Method::POST, "/v1/messages", Reply::json(StatusCode::OK, &response()));
    upstream.repeat(Method::POST, "/v1/messages/count_tokens", Reply::json(StatusCode::OK, &json!({"input_tokens":1})));
    let adapter = adapter(&upstream);
    let mut workspace = account();
    // The stored form: absent for existing keys, a plain field when set.
    workspace.record.channel = serde_json::from_value(json!({"kind":"api_key","workspace_id":"wrkspc_01Fixture"})).unwrap();
    assert_eq!(serde_json::to_value(&account().record.channel).unwrap(), json!({"kind":"api_key"}));
    let body = |workspace_id: Option<&str>| {
        let mut body = json!({"model":MODEL,"max_tokens":16,"messages":[{"role":"user","content":"hello"}]});
        if let Some(id) = workspace_id { body["workspace_id"] = json!(id); }
        native(body.to_string())
    };
    for operation in [UpstreamOperation::Generate, UpstreamOperation::CountTokens] {
        for caller in [None, Some("wrkspc_01Fixture")] {
            let mut ctx = context(workspace.clone());
            ctx.operation = operation;
            collect(adapter.send(ctx, body(caller), CancellationToken::new()).await.unwrap()).await;
        }
        let mut ctx = context(workspace.clone());
        ctx.operation = operation;
        let progress = ctx.progress.clone();
        let refused = adapter.send(ctx, body(Some("wrkspc_01Other")), CancellationToken::new()).await;
        assert!(matches!(refused, Err(ProviderError::Upstream { status: 400, .. })), "{operation:?} routed a caller's other workspace");
        assert_eq!(progress.dispatch_count(), 0);
    }
    // A matching caller value never masks a conflicting machine header.
    let mut masked = workspace.clone();
    masked.headers.insert("anthropic-workspace-id", http::HeaderValue::from_static("wrkspc_01Other"));
    let ctx = context(masked);
    let progress = ctx.progress.clone();
    assert!(matches!(adapter.send(ctx, body(Some("wrkspc_01Fixture")), CancellationToken::new()).await, Err(ProviderError::Upstream { status: 400, .. })));
    assert_eq!(progress.dispatch_count(), 0);
    let requests = upstream.requests();
    assert_eq!(requests.len(), 4);
    for request in &requests {
        assert_eq!(request.header("anthropic-workspace-id"), Some("wrkspc_01Fixture"));
        assert!(request.json().get("workspace_id").is_none());
    }
    // Keys without a saved workspace keep the caller's own choice.
    collect(adapter.send(context(account()), body(Some("wrkspc_01Caller")), CancellationToken::new()).await.unwrap()).await;
    assert_eq!(upstream.requests()[4].header("anthropic-workspace-id"), Some("wrkspc_01Caller"));
}

#[tokio::test]
async fn sdk_two_turn_passthrough_preserves_every_byte_tools_and_signatures() {
    let upstream = MockUpstream::start().await;
    let adapter = adapter(&upstream);
    let fixture = fixture();
    for (i, turn) in ["first", "second"].iter().enumerate() {
        let wire = sse(fixture["scriptedResponses"][turn].as_array().unwrap());
        upstream.push(
            Method::POST,
            "/v1/messages",
            Reply::chunked(
                "text/event-stream",
                wire.chunks(7).map(Bytes::copy_from_slice),
            ),
        );
        let raw = fixture["requests"][i]["bodyRaw"]
            .as_str()
            .unwrap()
            .to_owned();
        let response = adapter
            .send(
                context(account()),
                native(raw.clone()),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let (returned, events) = collect(response).await;
        assert_eq!(returned, wire);
        assert_eq!(upstream.requests()[i].body, raw.as_bytes());
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, StreamEvent::Stop(_)))
                .count(),
            1
        );
        let mut assembled = ResponseAssembler::default();
        for event in &events {
            assembled.push(event).unwrap();
        }
        let response = assembled.finish().unwrap();
        assert_eq!(response.usage.input, Count::Reported(20));
        assert_eq!(response.usage.cache_read, Count::Reported(5));
        assert_eq!(response.usage.output, Count::Reported(12));
        if i == 0 {
            assert_eq!(
                events
                    .iter()
                    .filter(|e| matches!(e, StreamEvent::ToolCallStart { .. }))
                    .count(),
                2
            );
            assert!(events.iter().any(|e| matches!(e, StreamEvent::ReasoningSignature{sig,..} if sig.value == "fixture-anthropic-signature" && sig.origin.is_some())));
        }
    }
}

#[tokio::test]
async fn native_unknown_blocks_model_rewrite_images_documents_and_cache_are_lossless() {
    let upstream = MockUpstream::start().await;
    upstream.repeat(
        Method::POST,
        "/v1/messages",
        Reply::json(StatusCode::OK, &response()),
    );
    let adapter = adapter(&upstream);
    let raw = Bytes::from_static(br#" { "model" : "alias", "max_tokens":4096, "unknown":1.234567890123456789, "system":[{"type":"text","text":"cached","cache_control":{"type":"ephemeral","ttl":"1h"}}], "messages":[{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"cGl4ZWw="}},{"type":"document","source":{"type":"base64","media_type":"application/pdf","data":"ZG9j"}},{"type":"future_block","raw":true}]}] } "#);
    let mut ctx = context(account());
    ctx.extra_headers
        .insert("authorization", HeaderValue::from_static("Bearer stale"));
    ctx.extra_headers
        .insert("x-api-key", HeaderValue::from_static("stale"));
    ctx.extra_headers.insert(
        "anthropic-beta",
        HeaderValue::from_static("future-beta-2099-01-01"),
    );
    let result = adapter
        .send(ctx, native(raw.clone()), CancellationToken::new())
        .await
        .unwrap();
    collect(result).await;
    let sent = &upstream.requests()[0];
    let expected =
        String::from_utf8(raw.to_vec())
            .unwrap()
            .replacen("\"alias\"", &format!("\"{MODEL}\""), 1);
    assert_eq!(sent.body, expected.as_bytes());
    assert!(sent.headers.get("authorization").is_none());
    assert_eq!(sent.headers["x-api-key"], "fixture-api-key");
    // A final caller header replaces generated/default beta sources. The raw
    // cache marker remains exact; header merging must not invent a union.
    assert_eq!(sent.headers["anthropic-beta"], "future-beta-2099-01-01");
}

#[tokio::test]
async fn chat_responses_and_gemini_translate_through_messages_and_back() {
    let upstream = MockUpstream::start().await;
    let wire = sse(&[
        json!({"type":"message_start","message":{"id":"m","model":MODEL,"usage":{"input_tokens":20,"output_tokens":0,"cache_read_input_tokens":5}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Both pixels inspected."}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":12}}),
        json!({"type":"message_stop"}),
    ]);
    upstream.repeat(
        Method::POST,
        "/v1/messages",
        Reply::bytes(StatusCode::OK, "text/event-stream", wire),
    );
    let adapter = adapter(&upstream);
    let cases = [
        (
            WireProtocol::OpenAiChat,
            json!({"model":MODEL,"stream":true,"max_tokens":4096,"messages":[{"role":"user","content":"inspect"}],"tools":[{"type":"function","function":{"name":"inspect","parameters":{"type":"object"}}}]}),
        ),
        (
            WireProtocol::OpenAiResponses,
            json!({"model":MODEL,"stream":true,"max_output_tokens":4096,"input":[{"role":"user","content":[{"type":"input_text","text":"inspect"}]}],"tools":[{"type":"function","name":"inspect","parameters":{"type":"object"}}]}),
        ),
        (
            WireProtocol::GeminiGenerate,
            json!({"model":MODEL,"contents":[{"role":"user","parts":[{"text":"inspect"}]}],"generationConfig":{"maxOutputTokens":4096},"tools":[{"functionDeclarations":[{"name":"inspect","parameters":{"type":"object"}}]}]}),
        ),
    ];
    for (protocol, body) in cases {
        let mut canonical = noli_gateway::protocol::parse_request(
            protocol,
            &serde_json::to_vec(&body).unwrap(),
            Some(MODEL),
        )
        .unwrap();
        canonical.stream = true;
        let response = adapter
            .send(
                context(account()),
                UpstreamBody::Canonical(canonical),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let (_, events) = collect(response).await;
        let mut encoder = StreamEncoder::new(protocol, StreamTransport::Sse);
        let mut decoder = StreamDecoder::new(protocol, StreamTransport::Sse);
        let mut converted = Vec::new();
        for event in &events {
            for bytes in encoder.encode(event).unwrap() {
                converted.extend(decoder.push(&bytes));
            }
        }
        converted.extend(decoder.finish());
        assert!(
            converted.iter().any(
                |e| matches!(e,StreamEvent::TextDelta{text,..} if text.contains("Both pixels"))
            )
        );
        assert!(converted.iter().any(|e| matches!(e, StreamEvent::Stop(_))));
        assert!(!converted.iter().any(|e| matches!(e, StreamEvent::Error(_))));
    }
    // Nonzero Claude cache-write counters have no exact native target field.
    // The #84 contract rejects rather than silently losing billing semantics.
    for protocol in [
        WireProtocol::OpenAiChat,
        WireProtocol::OpenAiResponses,
        WireProtocol::GeminiGenerate,
    ] {
        let mut encoder = StreamEncoder::new(protocol, StreamTransport::Sse);
        assert!(
            encoder
                .encode(&StreamEvent::Usage(UsageReport {
                    cache_write: Count::Reported(10),
                    ..Default::default()
                }))
                .is_err()
        );
    }
    for sent in upstream.requests() {
        let body: Value = serde_json::from_slice(&sent.body).unwrap();
        assert_eq!(body["tools"][0]["name"], "inspect");
        assert_eq!(body["max_tokens"], 4096);
        assert_eq!(body["model"], MODEL);
    }
}

#[tokio::test]
async fn reported_cache_counts_remain_disjoint_and_missing_counts_unknown() {
    let upstream = MockUpstream::start().await;
    let adapter = adapter(&upstream);
    for streaming in [false, true] {
        for (raw_usage, expected) in [
            (
                json!({"input_tokens":11,"output_tokens":7,"cache_read_input_tokens":101,"cache_creation_input_tokens":50,"cache_creation":{"ephemeral_5m_input_tokens":20,"ephemeral_1h_input_tokens":30}}),
                UsageReport {
                    input: Count::Reported(11),
                    output: Count::Reported(7),
                    cache_read: Count::Reported(101),
                    cache_write: Count::Reported(50),
                    cache_write_5m: Count::Reported(20),
                    cache_write_1h: Count::Reported(30),
                    ..Default::default()
                },
            ),
            (
                json!({"input_tokens":9,"cache_creation_input_tokens":13}),
                UsageReport {
                    input: Count::Reported(9),
                    cache_write: Count::Reported(13),
                    ..Default::default()
                },
            ),
            (
                json!({"input_tokens":9}),
                UsageReport {
                    input: Count::Reported(9),
                    ..Default::default()
                },
            ),
        ] {
            let (content_type, wire) = if streaming {
                (
                    "text/event-stream",
                    sse(&[
                        json!({"type":"message_start","message":{"id":"m","model":MODEL,"usage":raw_usage}}),
                        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{}}),
                        json!({"type":"message_stop"}),
                    ]),
                )
            } else {
                let mut reply = response();
                reply["usage"] = raw_usage;
                ("application/json", Bytes::from(reply.to_string()))
            };
            upstream.push(
                Method::POST,
                "/v1/messages",
                Reply::bytes(StatusCode::OK, content_type, wire.clone()),
            );
            let mut body = request();
            body["stream"] = streaming.into();
            let (raw, events) = collect(
                adapter
                    .send(
                        context(account()),
                        native(body.to_string()),
                        CancellationToken::new(),
                    )
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(raw, wire);
            let mut assembled = ResponseAssembler::default();
            let mut encoder =
                StreamEncoder::new(WireProtocol::AnthropicMessages, StreamTransport::Sse);
            let mut decoder =
                StreamDecoder::new(WireProtocol::AnthropicMessages, StreamTransport::Sse);
            let mut emitted = ResponseAssembler::default();
            for event in &events {
                assembled.push(event).unwrap();
                for bytes in encoder.encode(event).unwrap() {
                    for decoded in decoder.push(&bytes) {
                        emitted.push(&decoded).unwrap();
                    }
                }
            }
            for event in decoder.finish() {
                emitted.push(&event).unwrap();
            }
            assert_eq!(assembled.finish().unwrap().usage, expected);
            assert_eq!(emitted.finish().unwrap().usage, expected);
        }
    }
}

#[tokio::test]
async fn adaptive_canonical_off_uses_model_specific_wire_contract() {
    let upstream = MockUpstream::start().await;
    upstream.repeat(Method::POST, "/v1/messages", Reply::json(StatusCode::OK, &response()));
    let adapter = adapter(&upstream);
    for (model, thinking, effort) in [
        ("claude-opus-5-5", Value::Null, json!("low")),
        ("claude-sonnet-5-5", json!({"type":"between_tools"}), Value::Null),
        ("claude-haiku-5-5", json!({"type":"disabled"}), Value::Null),
    ] {
        let body = json!({"model":model,"max_tokens":4096,"stream":false,
            "thinking":{"type":"disabled"},"messages":[{"role":"user","content":"Synthetic off."}]});
        let canonical = noli_gateway::protocol::parse_request(WireProtocol::AnthropicMessages, &serde_json::to_vec(&body).unwrap(), None).unwrap();
        let mut ctx = context(account());
        ctx.upstream_model = model.into();
        collect(adapter.send(ctx, UpstreamBody::Canonical(canonical), CancellationToken::new()).await.unwrap()).await;
        let sent: Value = serde_json::from_slice(&upstream.requests().last().unwrap().body).unwrap();
        assert_eq!(sent["thinking"], thinking);
        assert_eq!(sent["output_config"]["effort"], effort);
    }
}

// Guard for the still-open PERFORMANCE.md §9 finding on canonical thinking
// Off: until it is measured or redesigned, Off may change only
// `thinking`/`output_config`, never system, tools or messages, and must be
// byte-stable across repeated requests.
#[tokio::test]
async fn canonical_thinking_off_changes_only_top_level_controls() {
    let upstream = MockUpstream::start().await;
    upstream.repeat(Method::POST, "/v1/messages", Reply::json(StatusCode::OK, &response()));
    let adapter = adapter(&upstream);
    let conversation = json!({"model":"claude-opus-5-5","max_tokens":4096,"stream":false,
        "system":[{"type":"text","text":"Synthetic system.","cache_control":{"type":"ephemeral"}}],
        "tools":[{"name":"lookup","description":"Synthetic tool.","input_schema":{"type":"object","properties":{}}}],
        "messages":[{"role":"user","content":"First."},{"role":"assistant","content":"Answer."},{"role":"user","content":"Second."}]});
    let mut sent = Vec::new();
    for thinking in [json!({"type":"adaptive"}), json!({"type":"disabled"}), json!({"type":"disabled"})] {
        let mut body = conversation.clone();
        body["thinking"] = thinking;
        let canonical = noli_gateway::protocol::parse_request(WireProtocol::AnthropicMessages, &serde_json::to_vec(&body).unwrap(), None).unwrap();
        let mut ctx = context(account());
        ctx.upstream_model = "claude-opus-5-5".into();
        collect(adapter.send(ctx, UpstreamBody::Canonical(canonical), CancellationToken::new()).await.unwrap()).await;
        sent.push(upstream.requests().last().unwrap().body.clone());
    }
    let parsed: Vec<Value> = sent.iter().map(|body| serde_json::from_slice(body).unwrap()).collect();
    for field in ["system", "tools", "messages"] {
        assert_eq!(parsed[0][field], parsed[1][field], "thinking Off rewrote cached {field}");
    }
    assert_eq!(parsed[1]["output_config"]["effort"], "low");
    assert_eq!(sent[1], sent[2], "Off is byte-stable across requests");
}

#[tokio::test]
async fn anthropic_millisecond_retry_hint_wins_without_adapter_retries() {
    let upstream = MockUpstream::start().await;
    upstream.push(Method::POST, "/v1/messages", Reply::json(StatusCode::TOO_MANY_REQUESTS,
        &json!({"type":"error","error":{"type":"rate_limit_error","message":"synthetic limit"}}))
        .header("retry-after-ms", "125.5").header("retry-after", "9"));
    let error = match adapter(&upstream).send(context(account()), native(request().to_string()), CancellationToken::new()).await {
        Err(error) => error,
        Ok(_) => panic!("synthetic rate limit must fail"),
    };
    assert!(matches!(&error, ProviderError::Upstream { class: ErrorClass::RateLimited, status: 429, retry_after_ms: Some(126), diagnostic: Some(diagnostic) }
        if diagnostic.phase == UpstreamPhase::HttpResponse && diagnostic.reported_status == Some(429) && diagnostic.status_source == UpstreamStatusSource::Http));
    assert_eq!(upstream.requests().len(), 1);
}


#[tokio::test]
async fn unsigned_reasoning_is_omitted_without_touching_signed_native_state() {
    // Loopback-only transport and synthetic account grants: no provider is called.
    let upstream = MockUpstream::start().await;
    upstream.repeat(
        Method::POST,
        "/v1/messages",
        Reply::json(StatusCode::OK, &response()),
    );
    let adapter = adapter(&upstream);
    { for model in ["claude-opus-5-5", "claude-haiku-5-5"] {
        let raw = format!(r#" {{
            "model":"{model}","max_tokens":128000,"stream":false,
            "thinking":{{"type":"adaptive","display":"summarized"}},
            "output_config":{{"effort":"high"}},
            "context_management":{{"edits":[{{"type":"clear_thinking_20251015","keep":"all"}}]}},
            "future":1.234567890123456789,
            "messages":[
                {{"role":"user","content":"keep prompt"}},
                {{"role":"assistant","content":[
                    {{"type":"thinking","thinking":"foreign\\nreasoning \\u0061","signature":"","cache_control":{{"type":"ephemeral"}}}},
                    {{"type":"thinking","thinking":"unsigned reasoning"}},
                    {{"type":"thinking", "thinking":"signed reasoning", "signature":"fixture-signature"}},
                    {{"type":"thinking","thinking":"blank signature reasoning","signature":" \t\n"}},
                    {{"type":"redacted_thinking", "data":"fixture-redacted"}},
                    {{"type":"tool_use","id":"call_fixture","name":"echo","input":{{"text":"hello"}}}},
                    {{"type":"text", "text":"keep\\noutput \\u0061","cache_control":{{"type":"ephemeral"}}}},
                    {{"type":"thinking","thinking":"trailing unsigned reasoning"}}
                ]}},
                {{"role":"user","content":[{{"type":"tool_result","tool_use_id":"call_fixture","content":"hello","is_error":false}}]}}
            ],
            "tools":[{{"name":"echo","input_schema":{{"type":"object"}}}}]
        }} "#);
        let original: Value = serde_json::from_str(&raw).unwrap();
        let mut ctx = context(account());
        ctx.upstream_model = model.into();
        collect(
            adapter.send(ctx, native(raw), CancellationToken::new()).await.unwrap(),
        ).await;
        let sent = upstream.requests().last().unwrap().clone();
        let wire = std::str::from_utf8(&sent.body).unwrap();
        let body: Value = serde_json::from_slice(&sent.body).unwrap();
        assert_eq!(body["messages"][0], original["messages"][0]);
        assert_eq!(body["messages"][2], original["messages"][2]);
        assert_eq!(body["tools"], original["tools"]);
        assert_eq!(body["thinking"], original["thinking"]);
        assert_eq!(body["context_management"], original["context_management"]);
        let kept: Vec<_> = [2, 4, 5, 6].into_iter()
            .map(|index| original["messages"][1]["content"][index].clone()).collect();
        assert_eq!(body["messages"][1]["content"], json!(kept));
        assert!(wire.contains(r#"{"type":"thinking", "thinking":"signed reasoning", "signature":"fixture-signature"}"#));
        assert!(wire.contains(r#"{"type":"redacted_thinking", "data":"fixture-redacted"}"#));
        assert!(wire.contains(r#"{"type":"text", "text":"keep\\noutput \\u0061","cache_control":{"type":"ephemeral"}}"#));
        assert!(wire.contains(r#""future":1.234567890123456789"#));
        for omitted in ["foreign", "unsigned reasoning", "blank signature reasoning"] {
            assert!(!wire.contains(omitted));
        }
    } }
}

#[tokio::test]
async fn unsigned_only_assistant_messages_are_omitted_without_synthetic_content() {
    let upstream = MockUpstream::start().await;
    upstream.repeat(Method::POST, "/v1/messages", Reply::json(StatusCode::OK, &response()));
    let adapter = adapter(&upstream);
    let omitted = r#"{"role":"assistant","content":[{"type":"thinking","thinking":"private fixture reasoning"}]}"#;
    let user = r#"{"role":"user", "content":"keep prompt \u0061"}"#;
    let assistant = r#"{"role":"assistant", "content":[{"type":"text", "text":"keep answer"}]}"#;
    let cases = [
        (format!("{omitted}, {user}"), user.to_owned()),
        (format!("{user}, {omitted}"), user.to_owned()),
        (format!("{user}, {omitted}, {assistant}"), format!("{user}, {assistant}")),
        (format!("{omitted}, {omitted}, {user}, {omitted}, {omitted}, {assistant}, {omitted}"), format!("{user}, {assistant}")),
    ];
    { for (messages, expected_messages) in &cases {
        let raw = format!(r#" {{"model":"{MODEL}","max_tokens":4096,"stream":false,"future":1.234567890123456789,"messages":[{messages}]}} "#);
        let expected = format!(r#" {{"model":"{MODEL}","max_tokens":4096,"stream":false,"future":1.234567890123456789,"messages":[{expected_messages}]}} "#);
        collect(adapter.send(context(account()), native(raw), CancellationToken::new()).await.unwrap()).await;
        let sent = upstream.requests().last().unwrap().clone();
        let body: Value = serde_json::from_slice(&sent.body).unwrap();
        let expected: Value = serde_json::from_str(&expected).unwrap();
        assert_eq!(body["messages"], expected["messages"]);
        let wire = std::str::from_utf8(&sent.body).unwrap();
        assert!(wire.contains(user));
        if expected_messages.contains("keep answer") {
            assert!(wire.contains(assistant));
        }
        assert!(wire.contains(r#""future":1.234567890123456789"#));
        assert!(!wire.contains("private fixture reasoning"));
    } }
}

#[tokio::test]
async fn haiku_drops_unsigned_final_assistant_before_native_validation() {
    let upstream = MockUpstream::start().await;
    upstream.repeat(Method::POST, "/v1/messages", Reply::json(StatusCode::OK, &response()));
    let adapter = adapter(&upstream);
    { let body = json!({"model":"claude-haiku-5-5","max_tokens":4096,"stream":false,"messages":[
        {"role":"user","content":"keep prompt"},
        {"role":"assistant","content":[{"type":"thinking","thinking":"private fixture reasoning","signature":""}]}
    ]});
    let mut ctx = context(account());
    ctx.upstream_model = "claude-haiku-5-5".into();
    let canonical = noli_gateway::protocol::parse_request(
        WireProtocol::AnthropicMessages, &serde_json::to_vec(&body).unwrap(), None,
    ).unwrap();
    for request in [native(body.to_string()), UpstreamBody::Canonical(canonical)] {
        collect(adapter.send(ctx.clone(), request, CancellationToken::new()).await.unwrap()).await;
        let sent = upstream.requests().last().unwrap().clone();
        let body: Value = serde_json::from_slice(&sent.body).unwrap();
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["role"], "user");
        let request = noli_gateway::protocol::parse_request(WireProtocol::AnthropicMessages,
            &serde_json::to_vec(&body).unwrap(), None).unwrap();
        assert_eq!(request.messages[0].content, vec![ContentPart::Text { text: "keep prompt".into(), cache: None }]);
        assert!(!std::str::from_utf8(&sent.body).unwrap().contains("private fixture reasoning"));
    } }
}

#[tokio::test]
async fn malformed_thinking_or_empty_replay_rejects_before_dispatch() {
    let upstream = MockUpstream::start().await;
    let adapter = adapter(&upstream);
    { for signature in [Value::Null, json!(false), json!(123), json!([]), json!({})] {
        let body = json!({"model":MODEL,"max_tokens":4096,"stream":false,"messages":[
            {"role":"user","content":"keep prompt"},
            {"role":"assistant","content":[{"type":"thinking","thinking":"private fixture reasoning","signature":signature}]},
            {"role":"user","content":"continue"}
        ]});
        assert!(matches!(
            adapter.send(context(account()), native(body.to_string()), CancellationToken::new()).await,
            Err(ProviderError::Upstream { class: ErrorClass::InvalidRequest, status: 400, retry_after_ms: None, diagnostic: None })
        ));
    }
    for content in [
        json!({"type":"thinking","thinking":null}),
        json!({"type":"thinking","thinking":123,"signature":""}),
        json!({"type":"thinking","thinking":null,"signature":"fixture-signature"}),
    ] {
        let body = json!({"model":MODEL,"max_tokens":4096,"stream":false,"messages":[
            {"role":"user","content":"keep prompt"},
            {"role":"assistant","content":[content]}
        ]});
        assert!(matches!(
            adapter.send(context(account()), native(body.to_string()), CancellationToken::new()).await,
            Err(ProviderError::Upstream { class: ErrorClass::InvalidRequest, status: 400, retry_after_ms: None, diagnostic: None })
        ));
    }
    let body = json!({"model":MODEL,"max_tokens":4096,"stream":false,"messages":[
        {"role":"assistant","content":[{"type":"thinking","thinking":"private fixture reasoning"}]}
    ]});
    assert!(matches!(
        adapter.send(context(account()), native(body.to_string()), CancellationToken::new()).await,
        Err(ProviderError::Upstream { class: ErrorClass::InvalidRequest, status: 400, retry_after_ms: None, diagnostic: None })
    )); }
    assert!(upstream.requests().is_empty());
}

#[tokio::test]
async fn chat_unsigned_reasoning_is_omitted_but_text_and_tool_history_translate() {
    let upstream = MockUpstream::start().await;
    upstream.repeat(Method::POST, "/v1/messages", Reply::json(StatusCode::OK, &response()));
    let adapter = adapter(&upstream);
    let source = json!({"model":"claude-opus-5-5","stream":false,"max_tokens":4096,"messages":[
        {"role":"user","content":"keep prompt"},
        {"role":"assistant","reasoning_content":"Omit foreign readable reasoning.","content":"keep assistant output",
         "tool_calls":[{"id":"call_fixture","type":"function","function":{"name":"echo","arguments":"{\"text\":\"hello\"}"}}]},
        {"role":"tool","tool_call_id":"call_fixture","content":"hello"}
    ],"tools":[{"type":"function","function":{"name":"echo","parameters":{"type":"object"}}}]});
    let canonical = noli_gateway::protocol::parse_request(
        WireProtocol::OpenAiChat, &serde_json::to_vec(&source).unwrap(), None,
    ).unwrap();
    { let mut ctx = context(account());
    ctx.upstream_model = "claude-opus-5-5".into();
    collect(adapter.send(ctx, UpstreamBody::Canonical(canonical.clone()), CancellationToken::new()).await.unwrap()).await;
    let sent = upstream.requests().last().unwrap().clone();
    let body: Value = serde_json::from_slice(&sent.body).unwrap();
    assert_eq!(body["messages"][0]["content"][0]["text"], "keep prompt");
    assert_eq!(body["messages"][1]["content"], json!([
        {"type":"text","text":"keep assistant output"},
        {"type":"tool_use","id":"call_fixture","name":"echo","input":{"text":"hello"}}
    ]));
    assert_eq!(body["messages"][2]["content"][0]["type"], "tool_result");
    assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "call_fixture");
    assert!(!std::str::from_utf8(&sent.body).unwrap().contains("foreign readable reasoning")); }
}

#[tokio::test]
async fn canonical_anthropic_replay_omits_unsigned_parts_and_keeps_native_state() {
    let upstream = MockUpstream::start().await;
    upstream.repeat(Method::POST, "/v1/messages", Reply::json(StatusCode::OK, &response()));
    let adapter = adapter(&upstream);
    let source = json!({"model":MODEL,"max_tokens":4096,"stream":false,"messages":[
        {"role":"user","content":"keep prompt"},
        {"role":"assistant","content":[
            {"type":"thinking","thinking":"unsigned fixture one"},
            {"type":"thinking","thinking":"unsigned fixture two","signature":""},
            {"type":"thinking","thinking":"unsigned fixture three","signature":" \t\n"},
            {"type":"thinking","thinking":"unsigned fixture extension","cache_control":{"type":"ephemeral"}},
            {"type":"thinking","thinking":"signed fixture reasoning","signature":"fixture-signature"},
            {"type":"redacted_thinking","data":"fixture-redacted"},
            {"type":"text","text":"keep output"},
            {"type":"tool_use","id":"call_fixture","name":"echo","input":{"text":"hello"}}
        ]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"call_fixture","content":"hello","is_error":false}]}
    ],"tools":[{"name":"echo","input_schema":{"type":"object"}}]});
    let canonical = noli_gateway::protocol::parse_request(
        WireProtocol::AnthropicMessages, &serde_json::to_vec(&source).unwrap(), None,
    ).unwrap();
    { collect(adapter.send(context(account()), UpstreamBody::Canonical(canonical.clone()), CancellationToken::new()).await.unwrap()).await;
    let sent = upstream.requests().last().unwrap().clone();
    let body: Value = serde_json::from_slice(&sent.body).unwrap();
    assert_eq!(body["messages"][1]["content"], json!([
        {"type":"thinking","thinking":"signed fixture reasoning","signature":"fixture-signature"},
        {"type":"redacted_thinking","data":"fixture-redacted"},
        {"type":"text","text":"keep output"},
        {"type":"tool_use","id":"call_fixture","name":"echo","input":{"text":"hello"}}
    ]));
    assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "call_fixture");
    assert_eq!(body["messages"][2]["content"][0]["content"][0]["text"], "hello");
    assert!(!std::str::from_utf8(&sent.body).unwrap().contains("unsigned fixture")); }
}

#[tokio::test]
async fn budgets_capabilities_and_foreign_replay_reject_before_dispatch() {
    let upstream = MockUpstream::start().await;
    let adapter = adapter(&upstream);
    // Explicit wire budgets are preserved rather than clamped or expanded.
    for (max, budget) in [(1024, 1024), (64001, 1024)] {
        let mut body = request();
        body["max_tokens"] = max.into();
        body["thinking"] = json!({"type":"enabled","budget_tokens":budget});
        assert!(
            adapter
                .send(
                    context(account()),
                    native(body.to_string()),
                    CancellationToken::new()
                )
                .await
                .is_err()
        );
    }
    let req = noli_gateway::protocol::parse_request(
        WireProtocol::AnthropicMessages,
        &serde_json::to_vec(&request()).unwrap(),
        None,
    )
    .unwrap();
    { let account = account();
    for origin in [
        ReasoningOrigin { family: ProviderFamily::Anthropic, account: AccountId::new("other"), upstream_model: MODEL.into() },
        ReasoningOrigin { family: ProviderFamily::Anthropic, account: account.record.id.clone(), upstream_model: "claude-opus-4-6".into() },
        ReasoningOrigin { family: ProviderFamily::OpenAi, account: account.record.id.clone(), upstream_model: MODEL.into() },
    ] {
        for redacted in [false, true] {
            let mut request = req.clone();
            request.messages.push(Message {
                role: Role::Assistant,
                content: vec![if redacted {
                    ContentPart::Reasoning {
                        text: None,
                        signature: None,
                        encrypted: Some(EncryptedReasoning {
                            data: "fixture-redacted".into(),
                            item_id: None,
                            origin: Some(origin.clone()),
                        }),
                        redacted: true,
                    }
                } else {
                    ContentPart::Reasoning {
                        text: Some("private fixture reasoning".into()),
                        signature: Some(Signature { value: "opaque-fixture".into(), origin: Some(origin.clone()) }),
                        encrypted: None,
                        redacted: false,
                    }
                }],
            });
            assert!(matches!(
                adapter.send(context(account.clone()), UpstreamBody::Canonical(request), CancellationToken::new()).await,
                Err(ProviderError::Unsupported(_))
            ));
        }
    } }
    assert!(upstream.requests().is_empty());
    assert!(
        adapter
            .capabilities(&account().record, "claude-opus-4-6")
            .unwrap()
            .efforts
            .contains(&Effort::Max)
    );
    assert!(
        !adapter
            .capabilities(&account().record, "claude-3-5-haiku-20241022")
            .unwrap()
            .reasoning
    );
    assert!(
        adapter
            .capabilities(&account().record, "claude-future")
            .is_none()
    );
}

#[tokio::test]
async fn haiku_5_5_discovery_and_adaptive_requests() {
    let upstream = MockUpstream::start().await;
    let adapter = adapter(&upstream);
    let model = "claude-haiku-5-5";
    // Built-in metered API profiles need no credential-bearing discovery.
    let discovered = adapter.discover(&account(), &CancellationToken::new()).await.unwrap();
    assert!(upstream.requests().is_empty());
    let haiku = discovered.iter().find(|candidate| candidate.id == model).unwrap();
    let caps = haiku.capabilities.as_ref().expect("discovered Haiku must be usable");
    assert_eq!(caps.context_window, Some(1_000_000));
    assert_eq!(caps.max_output_tokens, Some(128_000));
    assert_eq!(caps.efforts, [Effort::None, Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh, Effort::Max]);
    for effort in [Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh, Effort::Max] {
        let body = json!({"model":model,"max_tokens":16000,"stream":false,
            "thinking":{"type":"adaptive"},"output_config":{"effort":effort},
            "messages":[{"role":"user","content":"hello"}]});
        let req = noli_gateway::protocol::parse_request(WireProtocol::AnthropicMessages,
            &serde_json::to_vec(&body).unwrap(), None).unwrap();
        let mut ctx = context(account());
        ctx.upstream_model = model.into();
        let mut reply = response();
        reply["model"] = model.into();
        upstream.push(Method::POST, "/v1/messages", Reply::json(StatusCode::OK, &reply));
        let (_, events) = collect(adapter.send(ctx, UpstreamBody::Canonical(req), CancellationToken::new()).await.unwrap()).await;
        assert!(events.iter().any(|event| matches!(event, StreamEvent::Stop(_))));
        let sent: Value = serde_json::from_slice(&upstream.requests().last().unwrap().body).unwrap();
        assert_eq!(sent["thinking"]["type"], "adaptive");
        assert_eq!(sent["output_config"]["effort"], serde_json::to_value(effort).unwrap());
        assert_eq!(sent["max_tokens"], 16000);
    }
    let before = upstream.requests().len();
    for changes in [json!({"max_tokens":128001}), json!({"thinking":{"type":"enabled","budget_tokens":1024}}),
        json!({"temperature":0.5}), json!({"top_p":1}), json!({"top_k":1}),
        json!({"output_config":{"effort":"minimal"}}),
        json!({"messages":[{"role":"assistant","content":"prefill"}]})] {
        let mut body = json!({"model":model,"max_tokens":4096,"stream":false,"messages":[{"role":"user","content":"hello"}]});
        body.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
        let mut ctx = context(account());
        ctx.upstream_model = model.into();
        assert!(matches!(adapter.send(ctx, native(body.to_string()), CancellationToken::new()).await, Err(ProviderError::Unsupported(_))));
    }
    assert_eq!(upstream.requests().len(), before);
}

#[tokio::test]
async fn discovery_is_the_built_in_catalog_without_any_request() {
    let upstream = MockUpstream::start().await;
    let adapter = adapter(&upstream);
    { let models = adapter.discover(&account(), &CancellationToken::new()).await.unwrap();
    let listed = noli_gateway::provider::anthropic::models::current().listed();
    assert_eq!(models.as_slice(), &listed[..]);
    let sonnet = models.iter().find(|model| model.id == MODEL).unwrap();
    assert_eq!(sonnet.capabilities.as_ref().unwrap().max_output_tokens, Some(64000));
    assert_eq!(sonnet.display_name.as_deref(), Some("Claude Sonnet 4.5"));
    // Retired models are never listed.
    assert!(!models.iter().any(|model| model.id == "claude-opus-4-1"));
    assert_eq!(adapter.builtin_models(&account().record).unwrap(), listed); }
    assert!(upstream.requests().is_empty(), "no /v1/models or any other request");
}

#[tokio::test]
async fn count_tokens_has_native_endpoint_and_no_inference_usage() {
    let upstream = MockUpstream::start().await;
    upstream.push(
        Method::POST,
        "/v1/messages/count_tokens",
        Reply::json(StatusCode::OK, &json!({"input_tokens":42})),
    );
    let adapter = adapter(&upstream);
    let mut ctx = context(account());
    ctx.operation = UpstreamOperation::CountTokens;
    let raw = json!({"model":MODEL,"messages":[{"role":"user","content":"hello"}]}).to_string();
    let (bytes, events) = collect(
        adapter
            .send(ctx, native(raw.clone()), CancellationToken::new())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["input_tokens"],
        42
    );
    assert!(events.is_empty());
    let sent = &upstream.requests()[0];
    assert_eq!(sent.body, raw.as_bytes());
}

#[tokio::test]
async fn cancellation_deadlines_and_truncation_end_without_retrying() {
    let upstream = MockUpstream::start().await;
    let adapter = adapter(&upstream);
    upstream.push(Method::POST, "/v1/messages", Reply::hang());
    let cancel = CancellationToken::new();
    let send = adapter.send(
        context(account()),
        native(request().to_string()),
        cancel.clone(),
    );
    let trigger = async {
        upstream.wait_requests(1).await;
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(send, trigger);
    assert!(matches!(result, Err(ProviderError::Cancelled)));
    // The 30 ms deadline may fire before dispatch on a loaded machine. Its own
    // upstream keeps an unconsumed hang reply from leaking into later cases.
    let deadline_upstream = MockUpstream::start().await;
    let deadline_adapter = self::adapter(&deadline_upstream);
    deadline_upstream.push(Method::POST, "/v1/messages", Reply::hang());
    let mut ctx = context(account());
    ctx.timeouts.first_event = Instant::now() + Duration::from_millis(30);
    assert!(matches!(
        deadline_adapter
            .send(ctx, native(request().to_string()), CancellationToken::new())
            .await,
        Err(ProviderError::Timeout { phase: noli_gateway::canonical::TimeoutPhase::FirstEvent })
    ));
    let wire =
        sse(&[json!({"type":"message_start","message":{"id":"m","model":MODEL,"usage":{}}})]);
    upstream.push(
        Method::POST,
        "/v1/messages",
        Reply::bytes(StatusCode::OK, "text/event-stream", wire),
    );
    let (_, events) = collect(
        adapter
            .send(
                context(account()),
                native(request().to_string()),
                CancellationToken::new(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert!(matches!(
        events.last(),
        Some(StreamEvent::Error(GatewayError::Interrupted))
    ));
    upstream.push(
        Method::POST,
        "/v1/messages",
        Reply::chunked(
            "text/event-stream",
            [sse(&[
                json!({"type":"message_start","message":{"id":"m","model":MODEL,"usage":{}}}),
            ])],
        )
        .hang_after(1),
    );
    let cancel = CancellationToken::new();
    let mut response = adapter
        .send(
            context(account()),
            native(request().to_string()),
            cancel.clone(),
        )
        .await
        .unwrap();
    assert!(response.body.next().await.unwrap().is_ok());
    cancel.cancel();
    assert!(matches!(
        response.body.next().await,
        Some(Err(ProviderError::Cancelled))
    ));
    assert!(response.body.next().await.is_none());
}

#[tokio::test]
async fn cancellation_preempts_buffered_native_events() {
    buffered_event_stops_before_delivery(true).await;
}

#[tokio::test]
async fn streaming_has_no_total_deadline_for_buffered_native_events() {
    buffered_event_stops_before_delivery(false).await;
}

async fn buffered_event_stops_before_delivery(cancel_request: bool) {
    let upstream = MockUpstream::start().await;
    let adapter = adapter(&upstream);
    let start =
        sse(&[json!({"type":"message_start","message":{"id":"m","model":MODEL,"usage":{}}})]);
    let content = sse(&[
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"buffered"}}),
    ]);
    let mut wire = start.to_vec();
    wire.extend_from_slice(&content);
    upstream.push(
        Method::POST,
        "/v1/messages",
        Reply::bytes(StatusCode::OK, "text/event-stream", wire),
    );
    let cancel = CancellationToken::new();
    let mut response = adapter
        .send(
            context(account()),
            native(request().to_string()),
            cancel.clone(),
        )
        .await
        .unwrap();
    let first = response.body.next().await.unwrap().unwrap();
    assert_eq!(first.raw, start);
    assert!(
        first
            .events
            .iter()
            .any(|event| matches!(event, StreamEvent::Start { .. }))
    );
    if cancel_request {
        cancel.cancel();
    } else {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(11)).await;
    }
    if cancel_request {
        assert!(matches!(response.body.next().await, Some(Err(ProviderError::Cancelled))));
        assert!(response.body.next().await.is_none());
    } else {
        assert_eq!(response.body.next().await.unwrap().unwrap().raw, content);
    }
    if !cancel_request {
        tokio::time::resume();
    }
}

#[tokio::test]
async fn every_http_error_class_and_retry_after_are_sanitized() {
    let upstream = MockUpstream::start().await;
    let adapter = adapter(&upstream);
    let cases = [
        (529, "overloaded_error", "busy", ErrorClass::Overloaded),
        // The same actual HTTP status can carry different native recovery
        // categories. Preserve the native type, not a status-only inference.
        (503, "api_error", "native transient detail", ErrorClass::Transient),
        (503, "overloaded_error", "native overload detail", ErrorClass::Overloaded),
        (
            500,
            "api_error",
            "private upstream text",
            ErrorClass::Transient,
        ),
        (
            429,
            "rate_limit_error",
            "requests per minute",
            ErrorClass::RateLimited,
        ),
        (
            429,
            "rate_limit_error",
            "weekly limit",
            ErrorClass::QuotaExhausted {
                scope: QuotaScope::Credential,
                resets_ms: None,
            },
        ),
        (
            401,
            "authentication_error",
            "OAuth token has expired",
            ErrorClass::AuthExpired,
        ),
        (
            401,
            "authentication_error",
            "credential revoked",
            ErrorClass::AuthRevoked,
        ),
        (
            403,
            "permission_error",
            "not allowed",
            ErrorClass::Forbidden,
        ),
        (
            400,
            "invalid_request_error",
            "invalid argument",
            ErrorClass::InvalidRequest,
        ),
        (
            400,
            "invalid_request_error",
            "prompt is too long",
            ErrorClass::ContextTooLong,
        ),
        (404, "not_found_error", "missing", ErrorClass::NotFound),
        (415, "invalid_media", "unsupported", ErrorClass::Unsupported),
    ];
    let expected_attempts = cases.len();
    for (status, kind, message, class) in cases {
        upstream.push(
            Method::POST,
            "/v1/messages",
            Reply::json(
                StatusCode::from_u16(status).unwrap(),
                &json!({"type":"error","error":{"type":kind,"message":message}}),
            )
            .header("retry-after", "1.25"),
        );
        let result = adapter
            .send(
                context(account()),
                native(request().to_string()),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(&result, ProviderError::Upstream {
            class: actual_class, status: actual_status, retry_after_ms: Some(1250), diagnostic: Some(diagnostic),
        } if actual_class == &class && *actual_status == status
            && diagnostic.phase == UpstreamPhase::HttpResponse
            && diagnostic.status_source == UpstreamStatusSource::Http
            && diagnostic.http_status() == Some(status)
            && diagnostic.error_type == Some(UpstreamErrorCode::from_token(kind))), "{result:?}");
        assert!(!format!("{result:?}").contains(message));
    }
    assert_eq!(upstream.requests().len(), expected_attempts);
}
#[tokio::test]
async fn in_band_error_uses_native_taxonomy_once() {
    let upstream = MockUpstream::start().await;
    upstream.push(Method::POST,"/v1/messages",Reply::bytes(StatusCode::OK,"text/event-stream",sse(&[json!({"type":"error","error":{"type":"overloaded_error","message":"private detail"}})])));
    let (_, events) = collect(
        adapter(&upstream)
            .send(
                context(account()),
                native(request().to_string()),
                CancellationToken::new(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        events,
        vec![StreamEvent::Error(GatewayError::Upstream {
            class: ErrorClass::Overloaded,
            status: 502,
            retry_after_ms: None,
            diagnostic: Some(UpstreamDiagnostic {
                event: Some(UpstreamEvent::Error),
                error_type: Some(UpstreamErrorCode::OverloadedError),
                status_source: UpstreamStatusSource::InBand,
                ..UpstreamDiagnostic::inferred(UpstreamPhase::SseStream)
            }),
        })]
    );
}

#[tokio::test]
async fn in_band_errors_never_expose_native_details_across_event_fragments() {
    let upstream = MockUpstream::start().await;
    let adapter = adapter(&upstream);
    let canary = "private-upstream-canary";
    for newline in ["\n", "\r\n", "\r"] {
        let prefix = format!(
            "event: message_start{newline}data: {}{newline}{newline}",
            json!({"type":"message_start","message":{"id":"m","model":MODEL,"usage":{}}})
        );
        let error = format!(
            "event: error{newline}data: {}{newline}{newline}",
            json!({"type":"error","error":{"type":"authentication_error","message":canary}})
        );
        let wire = format!("{prefix}{error}: ignored after terminal {canary}{newline}{newline}");
        for chunk_size in [1, 7, wire.len()] {
            upstream.push(
                Method::POST,
                "/v1/messages",
                Reply::chunked(
                    "text/event-stream",
                    wire.as_bytes()
                        .chunks(chunk_size)
                        .map(Bytes::copy_from_slice),
                ),
            );
            let (raw, events) = collect(
                adapter
                    .send(
                        context(account()),
                        native(request().to_string()),
                        CancellationToken::new(),
                    )
                    .await
                    .unwrap(),
            )
            .await;
            assert!(raw.starts_with(prefix.as_bytes()));
            assert!(!String::from_utf8_lossy(&raw).contains(canary));
            assert!(!format!("{events:?}").contains(canary));
            assert_eq!(
                events
                    .iter()
                    .filter(|event| matches!(event, StreamEvent::Error(_)))
                    .count(),
                1
            );
            assert!(matches!(
                events.last(),
                Some(StreamEvent::Error(GatewayError::Upstream {
                    class: ErrorClass::AuthRevoked,
                    diagnostic: Some(diagnostic),
                    ..
                })) if diagnostic.phase == UpstreamPhase::SseStream
                    && diagnostic.status_source == UpstreamStatusSource::InBand
                    && diagnostic.reported_status.is_none()
                    && diagnostic.http_status().is_none()
                    && diagnostic.error_type == Some(UpstreamErrorCode::AuthenticationError)
            ));
            let frame = std::str::from_utf8(&raw[prefix.len()..]).unwrap();
            let payload = frame
                .strip_prefix("event: error\ndata: ")
                .unwrap()
                .strip_suffix("\n\n")
                .unwrap();
            let payload: Value = serde_json::from_str(payload).unwrap();
            assert_eq!(payload["type"], "error");
            // The outward native envelope is a gateway error, not proof of an
            // upstream HTTP authentication response. Typed provenance is above.
            assert!(payload["error"]["type"].as_str().is_some_and(|value| !value.is_empty()));
            assert!(payload["error"]["message"].is_string());
        }
    }
}

#[test]
fn quota_windows_parse_fractional_iso_http_dates_and_scoped_rejection() {
    let mut h = HeaderMap::new();
    for (name, value) in [
        ("anthropic-ratelimit-unified-5h-utilization", "0.425"),
        ("anthropic-ratelimit-unified-5h-reset", "1700000000.125"),
        ("anthropic-ratelimit-unified-7d-utilization", "1.2"),
        (
            "anthropic-ratelimit-unified-7d-reset",
            "2023-11-14T22:13:20Z",
        ),
        ("retry-after", "Wed, 15 Nov 2023 00:00:00 GMT"),
    ] {
        h.insert(
            http::HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    let q = quota::observe(&h, 1_700_000_000_000).unwrap();
    assert_eq!(q.windows[0].used_bp, Some(4250));
    assert_eq!(q.windows[0].resets_ms, Some(1_700_000_000_125));
    assert_eq!(q.windows[1].resets_ms, Some(1_700_000_000_000));
    assert_eq!(q.retry_after_ms, Some(6_400_000));
    h.insert(
        "anthropic-ratelimit-unified-5h-utilization",
        HeaderValue::from_static("NaN"),
    );
    assert_eq!(quota::observe(&h, 0).unwrap().windows[0].used_bp, None);
    h.insert(
        "anthropic-ratelimit-unified-status",
        HeaderValue::from_static("rejected"),
    );
    h.insert(
        "anthropic-ratelimit-unified-5h-status",
        HeaderValue::from_static("allowed"),
    );
    h.insert(
        "anthropic-ratelimit-unified-7d-status",
        HeaderValue::from_static("allowed_warning"),
    );
    h.insert(
        "anthropic-ratelimit-unified-7d_oi-status",
        HeaderValue::from_static("rejected"),
    );
    assert!(matches!(
        errors::classify(429, &h, b"{}"),
        ErrorClass::QuotaExhausted {
            scope: QuotaScope::Model,
            ..
        }
    ));
    h.insert(
        "anthropic-ratelimit-unified-5h-status",
        HeaderValue::from_static("rejected"),
    );
    assert!(matches!(
        errors::classify(429, &h, b"{}"),
        ErrorClass::QuotaExhausted {
            scope: QuotaScope::Credential,
            resets_ms: Some(1_700_000_000_125)
        }
    ));
    assert!(quota::observe(&HeaderMap::new(), 0).is_none());
    for bad in ["NaN", "inf", "-1", "bad date"] {
        assert_eq!(quota::timestamp(bad), None);
    }
}

#[test]
fn model_quota_preserves_above_cap_readings_and_rejects_unrepresentable_values() {
    let mut headers = HeaderMap::new();
    headers.insert("anthropic-ratelimit-unified-7d_oi-reset", "1800604800".parse().unwrap());
    for (raw, expected) in [("1.02", Some(10_200)), ("NaN", None), ("inf", None), ("-0.00001", None), ("1e100", None)] {
        headers.insert("anthropic-ratelimit-unified-7d_oi-utilization", raw.parse().unwrap());
        let observation = quota::observe(&headers, 1_800_000_000_000).unwrap();
        assert_eq!(observation.windows[0].used_bp, expected, "{raw}");
        assert!(observation.credits.is_empty(), "model allowance does not manufacture a credit balance");
    }
}

async fn live() {
    let variable = "NOLI_GW_LIVE_ANTHROPIC_API_KEY";
    let token = zeroize::Zeroizing::new(
        std::env::var(variable).expect("explicit live Anthropic credential env required"),
    );
    let model = std::env::var("NOLI_GW_LIVE_ANTHROPIC_MODEL").unwrap_or_else(|_| MODEL.into());
    let mut account = account();
    account.access.header = AuthHeader::Header {
        name: http::HeaderName::from_static("x-api-key"),
        value: token,
    };
    let adapter = AnthropicAdapter::new().unwrap();
    let mut body = json!({"model":model,"stream":true,"max_tokens":4096,"thinking":{"type":"enabled","budget_tokens":1024},"messages":[{"role":"user","content":"Use the echo tool once with text hello. After its result, reply with that text."}],"tools":[{"name":"echo","description":"Echo text","input_schema":{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}}]});
    let caps = noli_gateway::provider::anthropic::thinking::capabilities(&model)
        .expect("live model must have published capabilities");
    if caps.efforts.contains(&Effort::High) {
        body["thinking"] = json!({"type":"adaptive","display":"summarized"});
        body["output_config"] = json!({"effort":"high"});
        body["context_management"] = json!({"edits":[{"type":"clear_thinking_20251015","keep":"all"}]});
    }
    let mut ctx = context(account.clone());
    ctx.upstream_model = model.clone();
    ctx.timeouts.first_event = Instant::now() + Duration::from_secs(120);
    let (_, events) = collect(
        adapter
            .send(ctx, native(body.to_string()), CancellationToken::new())
            .await
            .expect("live Messages request failed"),
    )
    .await;
    let mut assembler = ResponseAssembler::default();
    for event in &events {
        assembler.push(event).expect("valid live stream");
    }
    let first = assembler.finish().expect("completed live stream");
    assert!(
        first.content.iter().any(|p| matches!(
            p,
            ContentPart::Reasoning {
                signature: Some(_),
                ..
            }
        )),
        "live thinking signature required"
    );
    let native_response =
        noli_gateway::protocol::emit_response(WireProtocol::AnthropicMessages, &first).unwrap();
    let native_response: Value = serde_json::from_slice(&native_response).unwrap();
    body["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"assistant","content":native_response["content"]}));
    let calls: Vec<_> = first
        .content
        .iter()
        .filter_map(|p| {
            if let ContentPart::ToolCall { id, .. } = p {
                Some(json!({"type":"tool_result","tool_use_id":id,"content":"hello"}))
            } else {
                None
            }
        })
        .collect();
    assert!(!calls.is_empty(), "live tool call required");
    body["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"user","content":calls}));
    let mut ctx = context(account);
    ctx.upstream_model = model;
    ctx.timeouts.first_event = Instant::now() + Duration::from_secs(120);
    let (_, events) = collect(
        adapter
            .send(ctx, native(body.to_string()), CancellationToken::new())
            .await
            .expect("live continuation failed"),
    )
    .await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e,StreamEvent::TextDelta{text,..} if !text.is_empty()))
    );
    assert!(events.iter().any(|e| matches!(e, StreamEvent::Stop(_))));
}
#[tokio::test]
#[ignore = "requires NOLI_GW_LIVE_ANTHROPIC_API_KEY; paid provider smoke for #97"]
async fn live_anthropic_api_key_tool_thinking_continuation() {
    live().await;
}
#[tokio::test]
async fn active_stream_is_not_subject_to_the_header_deadline() {
    let upstream = MockUpstream::start().await;
    let adapter = adapter(&upstream);
    let values = [
        json!({"type":"message_start","message":{"id":"active","model":MODEL,"usage":{}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"still active"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}),
        json!({"type":"message_stop"}),
    ];
    // Headers get a full second on a loaded runner; the stream then outlives
    // that deadline (5 gaps of 300 ms) and must not be cut by it.
    upstream.push(Method::POST, "/v1/messages", Reply::chunked("text/event-stream", values.iter().map(|value| sse(std::slice::from_ref(value)))).chunk_gap(Duration::from_millis(300)));
    let mut ctx = context(account());
    ctx.timeouts.first_event = Instant::now() + Duration::from_secs(1);
    let started = Instant::now();
    let (_, events) = collect(adapter.send(ctx, native(request().to_string()), CancellationToken::new()).await.unwrap()).await;
    assert!(started.elapsed() > Duration::from_secs(1));
    assert!(matches!(events.last(), Some(StreamEvent::Stop(_))));
    assert_eq!(events.iter().filter(|event| event.is_terminal()).count(), 1);
    assert_eq!(upstream.requests().len(), 1);
}

#[tokio::test]
async fn nonstream_body_retains_explicit_total_deadline() {
    let upstream = MockUpstream::start().await;
    let adapter = adapter(&upstream);
    let raw = response().to_string();
    // Headers get a full second on a loaded runner; the body's second half
    // arrives after the total deadline.
    upstream.push(Method::POST, "/v1/messages", Reply::chunked("application/json", raw.as_bytes().chunks(raw.len().div_ceil(2)).map(Bytes::copy_from_slice)).chunk_gap(Duration::from_secs(2)));
    let mut body = request(); body["stream"] = json!(false);
    let mut ctx = context(account()); ctx.stream = false;
    ctx.timeouts.total = Some(Instant::now() + Duration::from_secs(1));
    let mut response = adapter.send(ctx, native(body.to_string()), CancellationToken::new()).await.unwrap();
    assert_eq!(response.status, 200);
    let mut saw_timeout = false;
    while let Some(chunk) = response.body.next().await {
        if let Err(error) = chunk {
            assert!(matches!(error, ProviderError::Timeout { phase: noli_gateway::canonical::TimeoutPhase::Total }));
            saw_timeout = true;
        }
    }
    assert!(saw_timeout);
    assert_eq!(upstream.requests().len(), 1);
}

#[tokio::test]
async fn buffered_fragment_activity_is_reported_without_releasing_incomplete_native_events() {
    let upstream = MockUpstream::start().await;
    let adapter = adapter(&upstream);
    let start = sse(&[json!({"type":"message_start","message":{"id":"fragment","model":MODEL,"usage":{}}})]);
    let block = sse(&[json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})]);
    let delta = sse(&[json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"x".repeat(8192)}})]);
    let mut chunks = vec![start.clone(), block];
    chunks.extend(delta.chunks(delta.len().div_ceil(5)).map(Bytes::copy_from_slice));
    chunks.push(sse(&[json!({"type":"content_block_stop","index":0}), json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}), json!({"type":"message_stop"})]));
    upstream.push(Method::POST, "/v1/messages", Reply::chunked("text/event-stream", chunks).chunk_gap(Duration::from_millis(40)));
    let ctx = context(account());
    let progress = ctx.progress.clone();
    let mut response = adapter.send(ctx, native(request().to_string()), CancellationToken::new()).await.unwrap();
    assert_eq!(response.body.next().await.unwrap().unwrap().raw, start);
    response.body.next().await.unwrap().unwrap();
    let before = progress.last_received().unwrap();
    {
        let next = response.body.next();
        tokio::pin!(next);
        // The first fragment arrives 40 ms after the block. Wait for its
        // progress, bounded, while the incomplete event stays unreleased: a
        // fixed 100 ms missed it on a loaded CI runner.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while progress.last_received().unwrap() <= before {
            assert!(tokio::time::Instant::now() < deadline, "fragment activity was never reported");
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(5)) => {},
                value = &mut next => panic!("incomplete native event escaped: {value:?}"),
            }
        }
        assert_eq!(next.await.unwrap().unwrap().raw, delta);
    }
    let (_, events) = collect(response).await;
    assert!(matches!(events.last(), Some(StreamEvent::Stop(_))));
}

async fn selected_native_runtime() -> std::path::PathBuf {
    let binary = std::path::PathBuf::from(std::env::var_os("NOLI_NATIVE_TEST_OMP").expect("explicit selected ELF required"));
    let expected = std::env::var("NOLI_NATIVE_TEST_OMP_SHA256").expect("explicit selected ELF digest required");
    assert!(binary.is_absolute(), "selected ELF path must be absolute");
    let path = binary.clone();
    tokio::task::spawn_blocking(move || {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let mut file = std::fs::File::open(path).unwrap();
        let mut digest = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let count = file.read(&mut buffer).unwrap();
            if count == 0 { break; }
            digest.update(&buffer[..count]);
        }
        assert_eq!(format!("{:x}", digest.finalize()), expected);
    }).await.unwrap();
    binary
}

#[tokio::test]
#[ignore = "requires explicit NOLI_NATIVE_TEST_OMP, NOLI_NATIVE_TEST_OMP_SHA256 and NOLI_OMP_SDK_ROOT selected18.12.6 fixtures; isolated network only"]
async fn managed_cache_controls_preserve_prefixes_across_resume() {
    use noli_gateway::{AccountStore, catalog::CatalogStore, caller::TokenScope, ledger::store::GatewayStore};
    use std::{path::PathBuf, process::Stdio, sync::Arc};
    use tokio::io::AsyncWriteExt;

    let home = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(home.path()).unwrap());
    let catalog = CatalogStore::new(store.clone());
    let upstream = MockUpstream::start().await;
    println!("ANTHROPIC_DIRECT_SDK_RUNTIME {}", json!({
        "test": "managed_cache_controls_preserve_prefixes_across_resume",
        "allowed_origins": [upstream.base_url().to_string()],
        "allowed_unix_paths": [],
        "boundary": "selected offline SDK fetch capture -> actual AnthropicAdapter -> scripted upstream; no listener/installed bridge exercised",
    }));
    let adapter = Arc::new(adapter(&upstream));
    catalog.register(adapter.clone()).unwrap();
    let api_account = account();
    store.upsert(api_account.record.clone()).unwrap();
    store.save_catalog_snapshot(&api_account.record.id, 1000, Some(vec![DiscoveredModel {
        id: "claude-opus-5-5".into(), display_name: None, capabilities: None,
    }])).unwrap();
    let scope = TokenScope { models: None, expires_ms: i64::MAX, budget_usd_micros: None };
    let snapshot = catalog.snapshot(1001).unwrap();
    let projection = snapshot.projection(&scope, 1001).unwrap();
    let routes = snapshot.resolve("claude-opus-5-5", &scope, 1001).unwrap();
    let mut child = tokio::process::Command::new(selected_native_runtime().await)
        .arg("--no-env-file")
        .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/support/anthropic_cache_consumer.ts"))
        .arg(std::env::var_os("NOLI_OMP_SDK_ROOT").expect("NOLI_OMP_SDK_ROOT"))
        .current_dir(home.path()).env_clear()
        .env("BUN_BE_BUN", "1").env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("HOME", home.path()).env("XDG_CONFIG_HOME", home.path())
        .env("OMP_NO_UPDATE_CHECK", "1").kill_on_drop(true)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().unwrap();
    child.stdin.take().unwrap().write_all(&serde_json::to_vec(&json!({
        "provider": projection.providers["noli-anthropic"],
        "responses": fixture()["scriptedResponses"],
    })).unwrap()).await.unwrap();
    let output = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output())
        .await.unwrap().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let requests: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
    upstream.repeat(Method::POST, "/v1/messages", Reply::chunked("text/event-stream", [sse(&[
        json!({"type":"message_start","message":{"id":"fixture","model":"claude-opus-5-5","usage":{}}}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":0}}),
        json!({"type":"message_stop"}),
    ])]));
    for raw in requests {
        let input: Value = serde_json::from_str(&raw).unwrap();
        let wire = routes[0].translate_request(WireProtocol::AnthropicMessages, Bytes::from(raw), None).unwrap();
        let mut ctx = context(api_account.clone());
        ctx.upstream_model = "claude-opus-5-5".into();
        collect(adapter.send(ctx, native(wire), CancellationToken::new()).await.unwrap()).await;
        let sent = upstream.requests().last().unwrap().clone();
        let body: Value = serde_json::from_slice(&sent.body).unwrap();
        for field in ["messages", "tools", "output_config", "system"] {
            assert_eq!(body[field], input[field], "native cache control changed: {field}");
        }
    }
}
