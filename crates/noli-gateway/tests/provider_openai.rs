#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[allow(dead_code)]
mod support;
use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use noli_gateway::{
    accounts::{AccountRecord, AccountState, SecretSyncScope},
    auth::{AccessGrant, AuthHeader, SecretRef},
    canonical::{ContentPart, Count, ErrorClass, QuotaScope, StreamEvent, WireProtocol, UpstreamDiagnostic, UpstreamErrorCode, UpstreamEvent, UpstreamPhase, UpstreamStatusSource},
    ids::{AccountId, AttemptId, MachineId, RequestId},
    provider::{
        AccountCtx, AttemptCtx, Channel, PassthroughRewrite, ProviderAdapter, ProviderError,
        ProviderFamily, UpstreamBody, UpstreamOperation,
        openai::{OpenAiAdapter, OpenAiEndpoints, ResponsesTransport, errors},
    },
};
use serde_json::{Value, json};
use support::mock_upstream::{MockUpstream, Reply, SseEvent, WsFrame, WsStep};
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

fn adapter(up: &MockUpstream) -> OpenAiAdapter {
    OpenAiAdapter::with_endpoints(OpenAiEndpoints {
        api: format!("{}/v1/", up.base_url()).parse().unwrap(),
    })
    .unwrap()
}
fn ctx() -> AttemptCtx {
    let id = AccountId::new("account-one");
    let access = AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Bearer("mock-test-credential".to_owned().into()),
    expires_ms: None,
    };
    AttemptCtx { request: RequestId::generate(),
    attempt: AttemptId::generate(),
    operation: UpstreamOperation::Generate,
    stream: true,
    native_tools: Default::default(),
    client_frames: None,
    session: None,
    caller: None,
    native: None,
    input_accepted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    account: AccountCtx {
        record: AccountRecord {
            id: id.clone(),
            family: ProviderFamily::OpenAi,
            channel: Channel::ApiKey { workspace_id: None },
            label: "Fixture".into(),
            plan: None,
            secret: SecretRef::for_account(&id),
            state: AccountState::Ready,
            origin: MachineId::new("local"),
            sync: SecretSyncScope::ThisMachine,
            created_ms: 0,
            updated_ms: 0,
        },
        access: access.clone(),
        proxy: None,
        headers: HeaderMap::new(),
    },
    access,
    upstream_model: "gpt-5.4".into(),
    proxy: None,
    extra_headers: HeaderMap::new(), timeouts: { let deadline = Instant::now() + Duration::from_secs(10); noli_gateway::provider::AttemptTimeouts { first_event: deadline, total: Some(deadline) } }, progress: Default::default(),  }
}
fn body(protocol: WireProtocol, value: &Value) -> UpstreamBody {
    raw_body(protocol, Bytes::from(value.to_string()))
}
fn raw_body(protocol: WireProtocol, bytes: Bytes) -> UpstreamBody {
    UpstreamBody::Passthrough {
        protocol,
        bytes,
        rewrite: PassthroughRewrite::default(),
    }
}
fn response() -> Value {
    json!({"id":"resp-one","model":"gpt-5.4","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"hello"}]}],"usage":{"input_tokens":20,"input_tokens_details":{"cached_tokens":7},"output_tokens":9,"output_tokens_details":{"reasoning_tokens":4}}})
}
async fn consume(
    response: noli_gateway::provider::UpstreamResponse,
) -> (Vec<u8>, Vec<StreamEvent>) {
    let mut stream = response.body;
    let mut raw = Vec::new();
    let mut events = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.unwrap();
        raw.extend_from_slice(&chunk.raw);
        events.extend(chunk.events);
    }
    assert_eq!(events.iter().filter(|e| e.is_terminal()).count(), 1);
    assert!(!events.iter().any(|e| matches!(e, StreamEvent::Error(_))));
    (raw, events)
}
fn fixture(name: &str) -> Value {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/omp");
    serde_json::from_slice(&std::fs::read(root.join(name).join("tool-cycle.json")).unwrap())
        .unwrap()
}
fn scripted(values: &Value) -> Reply {
    let values = values.as_array().unwrap();
    let mut events: Vec<_> = values
        .iter()
        .map(|v| SseEvent::data(v.to_string()))
        .collect();
    if values.first().is_some_and(|v| v.get("choices").is_some()) {
        events.push(SseEvent::data("[DONE]"));
    }
    Reply::sse(events)
}

fn assert_item_ids(events: &[StreamEvent], protocol: WireProtocol, output: &Value) {
    use noli_gateway::protocol::{StreamEncoder, StreamTransport};
    let output = output.as_array().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, StreamEvent::ContentBlockId { .. }))
            .count(),
        output.len()
    );
    for (index, item) in output.iter().enumerate() {
        let identity = events.iter().position(|event| matches!(event,
            StreamEvent::ContentBlockId { index: actual, protocol: source, id }
                if *actual == index as u32 && *source == protocol && id == item["id"].as_str().unwrap()
        )).expect("native item identity");
        let first_content = events
            .iter()
            .position(|event| match event {
                StreamEvent::ContentBlock { index: actual, .. }
                | StreamEvent::TextDelta { index: actual, .. }
                | StreamEvent::ReasoningDelta { index: actual, .. }
                | StreamEvent::ToolCallStart { index: actual, .. } => *actual == index as u32,
                _ => false,
            })
            .expect("item content");
        assert!(
            identity < first_content,
            "item identity must precede content"
        );
    }
    for target in [WireProtocol::OpenAiResponses] {
        let mut encoder = StreamEncoder::new(target, StreamTransport::WebSocket);
        let frames: Vec<Value> = events
            .iter()
            .flat_map(|event| encoder.encode(event).unwrap())
            .map(|bytes| serde_json::from_slice(&bytes).unwrap())
            .collect();
        for kind in ["response.output_item.added", "response.output_item.done"] {
            let items: Vec<_> = frames
                .iter()
                .filter(|frame| frame["type"] == kind)
                .collect();
            assert_eq!(items.len(), output.len());
            for frame in items {
                let index = frame["output_index"].as_u64().unwrap() as usize;
                assert_eq!(frame["item"]["id"], output[index]["id"]);
            }
        }
        for frame in frames.iter().filter(|frame| frame.get("item_id").is_some()) {
            let index = frame["output_index"].as_u64().unwrap() as usize;
            assert_eq!(frame["item_id"], output[index]["id"]);
        }
        assert_eq!(
            &frames.last().unwrap()["response"]["output"],
            &Value::Array(output.clone())
        );
    }
}

#[tokio::test]
async fn nonstream_responses_emit_item_identity_before_authoritative_content() {
    let up = MockUpstream::start().await;
    let adapter = adapter(&up);
    let fixture = fixture("openai-responses");
    for turn in ["first", "second"] {
        let response = &fixture["scriptedResponses"][turn]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["response"];
        up.push(
            Method::POST,
            "/v1/responses",
            Reply::json(StatusCode::OK, response),
        );
        let (_, events) = consume(
            adapter
                .send(
                    ctx(),
                    body(
                        WireProtocol::OpenAiResponses,
                        &json!({"model":"gpt-5.4","input":"hi","stream":false}),
                    ),
                    CancellationToken::new(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_item_ids(&events, WireProtocol::OpenAiResponses, &response["output"]);
    }
}

#[tokio::test]
async fn native_http_requests_and_responses_are_byte_exact() {
    let up = MockUpstream::start().await;
    let adapter = adapter(&up);
    let raw = Bytes::from_static(b" { \"model\" : \"gpt-5.4\", \"input\" : \"hi\", \"stream\":false, \"vendor_future\": { \"n\": 1e2 } } \n");
    let reply = format!(" {} \n", response());
    up.push(
        Method::POST,
        "/v1/responses",
        Reply::bytes(StatusCode::OK, "application/json", reply.clone()),
    );
    let (received, events) = consume(
        adapter
            .send(
                ctx(),
                raw_body(WireProtocol::OpenAiResponses, raw.clone()),
                CancellationToken::new(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(up.requests()[0].body, raw);
    assert_eq!(received, reply.as_bytes());
    let usage = events
        .iter()
        .find_map(|e| {
            if let StreamEvent::Usage(u) = e {
                Some(u)
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(usage.input, Count::Reported(13));
    assert_eq!(usage.cache_read, Count::Reported(7));
    assert_eq!(usage.reasoning, Count::Reported(4));
    assert_eq!(usage.output, Count::Reported(9));
    assert_eq!(usage.cache_write, Count::Unknown);
    assert_eq!(usage.cache_write_5m, Count::Unknown);
    assert_eq!(usage.cache_write_1h, Count::Unknown);
    let raw = Bytes::from_static(b"{\"model\":\"gpt-5.4\",\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}],\"temperature\":1e-1,\"service_tier\":\"priority\",\"response_format\":{\"type\":\"json_object\"}}");
    let chat = b" {\"id\":\"chat-one\",\"model\":\"gpt-5.4\",\"choices\":[{\"message\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":\"stop\"}]} ";
    up.push(
        Method::POST,
        "/v1/chat/completions",
        Reply::bytes(StatusCode::OK, "application/json", Bytes::from_static(chat)),
    );
    let (received, _) = consume(
        adapter
            .send(
                ctx(),
                raw_body(WireProtocol::OpenAiChat, raw.clone()),
                CancellationToken::new(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(received, chat);
    assert_eq!(up.requests()[1].body, raw);
}

#[tokio::test]
async fn sdk_tool_cycles_stream_over_both_http_protocols() {
    for (name, protocol, path) in [
        (
            "openai-responses",
            WireProtocol::OpenAiResponses,
            "/v1/responses",
        ),
        (
            "openai-completions",
            WireProtocol::OpenAiChat,
            "/v1/chat/completions",
        ),
    ] {
        let up = MockUpstream::start().await;
        let adapter = adapter(&up);
        let fixture = fixture(name);
        let model = fixture["requests"][0]["body"]["model"].as_str().unwrap();
        for (index, turn) in ["first", "second"].iter().enumerate() {
            up.push(
                Method::POST,
                path,
                scripted(&fixture["scriptedResponses"][turn]),
            );
            let mut context = ctx();
            context.upstream_model = model.into();
            let raw = Bytes::from(
                fixture["requests"][index]["bodyRaw"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            );
            let (_, events) = consume(
                adapter
                    .send(
                        context,
                        raw_body(protocol, raw.clone()),
                        CancellationToken::new(),
                    )
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(up.requests()[index].body, raw);
            if protocol != WireProtocol::OpenAiChat {
                let completed = fixture["scriptedResponses"][turn]
                    .as_array()
                    .unwrap()
                    .last()
                    .unwrap();
                assert_item_ids(&events, protocol, &completed["response"]["output"]);
            }
            if index == 0 {
                assert!(
                    events
                        .iter()
                        .any(|e| matches!(e, StreamEvent::ToolCallArgsDelta { .. }))
                );
                let usage = events
                    .iter()
                    .find_map(|event| match event {
                        StreamEvent::Usage(usage) => Some(usage),
                        _ => None,
                    })
                    .unwrap();
                assert_eq!(usage.cache_read, Count::Reported(5));
                assert_eq!(usage.cache_write, Count::Unknown);
                assert_eq!(usage.cache_write_5m, Count::Unknown);
                assert_eq!(usage.cache_write_1h, Count::Unknown);
                assert_eq!(
                    usage.reasoning,
                    if protocol == WireProtocol::OpenAiChat {
                        Count::Unknown // This SDK fixture does not report reasoning tokens.
                    } else {
                        Count::Reported(3)
                    }
                );
            }
        }
    }
}

#[tokio::test]
async fn responses_websocket_streams_tools_and_closes_on_terminal() {
    for (name, protocol, path) in [
        (
            "openai-responses",
            WireProtocol::OpenAiResponses,
            "/v1/responses",
        ),
    ] {
        let up = MockUpstream::start().await;
        let adapter = adapter(&up).with_responses_transport(ResponsesTransport::WebSocket);
        let fixture = fixture(name);
        for (index, turn) in ["first", "second"].iter().enumerate() {
            let script = fixture["scriptedResponses"][turn].as_array().unwrap();
            let mut steps = vec![WsStep::Expect];
            steps.extend(
                script
                    .iter()
                    .map(|value| WsStep::Send(WsFrame::Text(value.to_string()))),
            );
            steps.push(WsStep::Hang);
            up.push(Method::GET, path, Reply::websocket(steps));
            let value = &fixture["requests"][index]["body"];
            let mut context = ctx();
            context.upstream_model = value["model"].as_str().unwrap().into();
            let result = adapter
                .send(context, body(protocol, value), CancellationToken::new())
                .await
                .unwrap();
            assert_eq!(result.status, 101);
            let (_, events) = consume(result).await;
            assert_item_ids(
                &events,
                protocol,
                &script.last().unwrap()["response"]["output"],
            );
            if index == 0 {
                assert!(
                    events
                        .iter()
                        .any(|event| matches!(event, StreamEvent::ToolCallArgsDelta { .. }))
                );
            }
            let request = &up.requests()[index];
            assert_eq!(
                request.headers["openai-beta"],
                "responses_websockets=2026-02-06"
            );
            let WsFrame::Text(frame) = &request.ws_received[0] else {
                panic!("text frame");
            };
            let frame: Value = serde_json::from_str(frame).unwrap();
            assert_eq!(frame["type"], "response.create");
            up.wait_end(index).await;
        }
    }
}

// Inspect the real TLS ClientHello before certificates are exchanged. A cleartext
// loopback WebSocket cannot catch ALPN selecting HTTP/2 and dropping Upgrade.
async fn offered_alpn(websocket: bool, proxy: bool) -> Vec<Vec<u8>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let capture = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        if proxy {
            let mut connect = Vec::new();
            while !connect.ends_with(b"\r\n\r\n") {
                connect.push(socket.read_u8().await.unwrap());
                assert!(connect.len() < 8192);
            }
            assert!(connect.starts_with(b"CONNECT upstream.invalid:443 HTTP/1.1\r\n"));
            socket.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await.unwrap();
        }
        let mut header = [0; 5];
        socket.read_exact(&mut header).await.unwrap();
        assert_eq!(header[0], 22); // TLS handshake record
        let mut hello = vec![0; u16::from_be_bytes([header[3], header[4]]) as usize];
        socket.read_exact(&mut hello).await.unwrap();
        assert_eq!(hello[0], 1); // ClientHello
        // Handshake header, legacy version, random, session, cipher suites,
        // compression methods, then the length-delimited extension list.
        let mut p = 4 + 2 + 32;
        p += 1 + hello[p] as usize;
        p += 2 + u16::from_be_bytes([hello[p], hello[p + 1]]) as usize;
        p += 1 + hello[p] as usize;
        let end = p + 2 + u16::from_be_bytes([hello[p], hello[p + 1]]) as usize;
        p += 2;
        while p < end {
            let kind = u16::from_be_bytes([hello[p], hello[p + 1]]);
            let len = u16::from_be_bytes([hello[p + 2], hello[p + 3]]) as usize;
            p += 4;
            if kind == 16 { // ALPN protocol list
                let mut protocols = Vec::new();
                let mut item = p + 2;
                while item < p + len {
                    let size = hello[item] as usize;
                    protocols.push(hello[item + 1..item + 1 + size].to_vec());
                    item += 1 + size;
                }
                return protocols;
            }
            p += len;
        }
        panic!("missing ALPN offer");
    });
    let url = if proxy { "https://upstream.invalid/".to_owned() } else { format!("https://{address}/") };
    let adapter = OpenAiAdapter::with_endpoints(OpenAiEndpoints {
        api: url.parse().unwrap(),
    }).unwrap().with_responses_transport(if websocket { ResponsesTransport::WebSocket } else { ResponsesTransport::Http });
    let mut context = ctx();
    if proxy {
        context.proxy = Some(noli_gateway::provider::ProxySpec::Url(format!("http://{address}").parse().unwrap()));
    }
    // The capture intentionally closes before TLS completes; only the offered
    // application protocols are measured, not a synthetic success response.
    assert!(adapter.send(context, body(WireProtocol::OpenAiResponses,
        &json!({"model":"gpt-5.4","input":"hi","stream":true,"store":false,"instructions":""})),
        CancellationToken::new()).await.is_err());
    capture.await.unwrap()
}

#[tokio::test]
async fn websocket_tls_never_offers_http2_direct_or_through_machine_proxy() {
    for proxy in [false, true] {
        let http = offered_alpn(false, proxy).await;
        assert!(http.iter().any(|p| p == b"h2"), "positive control: ordinary HTTP negotiates HTTP/2");
        let websocket = offered_alpn(true, proxy).await;
        assert_eq!(websocket, vec![b"http/1.1".to_vec()], "RFC6455 upgrade cannot negotiate HTTP/2");
    }
}

#[tokio::test]
async fn compact_routes_explicitly_and_replay_is_account_model_bound() {
    {
        let up = MockUpstream::start().await;
        let adapter = adapter(&up);
        let fixture = fixture("responses-compact");
        let path = "/v1/responses/compact";
        up.push(
            Method::POST,
            path,
            Reply::json(StatusCode::OK, &fixture["scriptedResponses"]["compact"]),
        );
        let mut context = ctx();
        context.operation = UpstreamOperation::ResponsesCompact;
        let (_, events) = consume(
            adapter
                .send(
                    context,
                    body(
                        WireProtocol::OpenAiResponses,
                        &fixture["requests"][1]["body"],
                    ),
                    CancellationToken::new(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_item_ids(
            &events,
            WireProtocol::OpenAiResponses,
            &fixture["scriptedResponses"]["compact"]["output"],
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, StreamEvent::ContentBlock { .. }))
        );
        let mut replay = fixture["requests"][2]["body"].clone();
        replay["stream"] = json!(false);
        for changed in ["account", "model"] {
            let mut context = ctx();
            if changed == "account" {
                context.account.record.id = AccountId::new("other");
            } else {
                context.upstream_model = "gpt-5.3".into();
            }
            assert!(
                matches!(adapter.send(context, body(WireProtocol::OpenAiResponses, &replay), CancellationToken::new()).await, Err(ProviderError::Unsupported(_)))
            );
        }
        assert_eq!(up.requests().len(), 1);
        up.push(Method::POST, "/v1/responses", Reply::json(StatusCode::OK, &response()));
        consume(
            adapter
                .send(
                    ctx(),
                    body(WireProtocol::OpenAiResponses, &replay),
                    CancellationToken::new(),
                )
                .await
                .unwrap(),
        )
        .await;
    }
}

#[tokio::test]
async fn encrypted_reasoning_replay_is_tagged_and_unknown_or_foreign_state_rejects() {
    let up = MockUpstream::start().await;
    let adapter = adapter(&up);
    let item = json!({"type":"reasoning","id":"rs_test","summary":[],"encrypted_content":"opaque-mock-state"});
    let mut reply = response();
    reply["output"] = json!([item.clone()]);
    up.push(
        Method::POST,
        "/v1/responses",
        Reply::json(StatusCode::OK, &reply),
    );
    let (_, events) = consume(
        adapter
            .send(
                ctx(),
                body(
                    WireProtocol::OpenAiResponses,
                    &json!({"model":"gpt-5.4","input":"hi"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap(),
    )
    .await;
    let origin = events
        .iter()
        .find_map(|e| match e {
            StreamEvent::ContentBlock {
                content:
                    ContentPart::Reasoning {
                        encrypted: Some(e), ..
                    },
                ..
            } => e.origin.clone(),
            _ => None,
        })
        .unwrap();
    assert_eq!(origin.account, AccountId::new("account-one"));
    let replay = json!({"model":"gpt-5.4","input":[item]});
    let mut canonical = noli_gateway::protocol::parse_request(
        WireProtocol::OpenAiResponses,
        replay.to_string().as_bytes(),
        None,
    )
    .unwrap();
    let ContentPart::Reasoning {
        encrypted: Some(e), ..
    } = &mut canonical.messages[0].content[0]
    else {
        panic!("reasoning");
    };
    e.origin = Some(noli_gateway::canonical::ReasoningOrigin {
        family: ProviderFamily::Anthropic,
        ..origin
    });
    assert!(matches!(
        adapter
            .send(
                ctx(),
                UpstreamBody::Canonical(canonical),
                CancellationToken::new()
            )
            .await,
        Err(ProviderError::Unsupported(_))
    ));
    let mut unknown = replay.clone();
    unknown["input"][0]["encrypted_content"] = json!("unseen");
    assert!(matches!(
        adapter
            .send(
                ctx(),
                body(WireProtocol::OpenAiResponses, &unknown),
                CancellationToken::new()
            )
            .await,
        Err(ProviderError::Unsupported(_))
    ));
    up.push(
        Method::POST,
        "/v1/responses",
        Reply::json(StatusCode::OK, &response()),
    );
    consume(
        adapter
            .send(
                ctx(),
                body(WireProtocol::OpenAiResponses, &replay),
                CancellationToken::new(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(up.requests().len(), 2);
}

#[tokio::test]
async fn cross_protocol_anthropic_and_gemini_translate_before_dispatch() {
    for (protocol, request) in [
        (
            WireProtocol::AnthropicMessages,
            json!({"model":"gpt-5.4","max_tokens":100,"messages":[{"role":"user","content":[{"type":"text","text":"hi"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"aW1n"}}]}],"tools":[{"name":"inspect","input_schema":{"type":"object","properties":{}}}]}),
        ),
        (
            WireProtocol::GeminiGenerate,
            json!({"model":"gpt-5.4","contents":[{"role":"user","parts":[{"text":"hi"},{"inlineData":{"mimeType":"image/png","data":"aW1n"}}]}],"generationConfig":{"maxOutputTokens":100,"responseMimeType":"application/json","responseJsonSchema":{"type":"object"}}}),
        ),
    ] {
        let up = MockUpstream::start().await;
        let adapter = adapter(&up);
        up.push(
            Method::POST,
            "/v1/responses",
            Reply::json(StatusCode::OK, &response()),
        );
        consume(
            adapter
                .send(
                    ctx(),
                    body(protocol, &request),
                    CancellationToken::new(),
                )
                .await
                .unwrap(),
        )
        .await;
        let sent: Value = serde_json::from_slice(&up.requests()[0].body).unwrap();
        assert!(sent["input"].is_array());
        assert_eq!(sent["max_output_tokens"], 100);
        assert!(sent["input"].to_string().contains("input_image"));
        if protocol == WireProtocol::GeminiGenerate {
            assert_eq!(sent["text"]["format"]["type"], "json_schema");
        }
    }
}


#[tokio::test]
async fn api_error_classes_preserve_retry_after() {
    let mut headers = HeaderMap::new();
    let up = MockUpstream::start().await;
    let adapter = adapter(&up);
    for (status, code, expected) in [
        (429, "rate_limit_exceeded", ErrorClass::RateLimited),
        (
            429,
            "insufficient_quota",
            ErrorClass::QuotaExhausted {
                scope: QuotaScope::Credential,
                resets_ms: None,
            },
        ),
        (401, "invalid_api_key", ErrorClass::AuthRevoked),
        (401, "token_expired", ErrorClass::AuthExpired),
        (400, "bad_request", ErrorClass::InvalidRequest),
        (400, "context_length_exceeded", ErrorClass::ContextTooLong),
        (403, "forbidden", ErrorClass::Forbidden),
        (503, "overloaded", ErrorClass::Overloaded),
    ] {
        let error = json!({"error":{"code":code}});
        assert_eq!(
            errors::classify(status, error.to_string().as_bytes(), 0),
            expected
        );
        up.push(
            Method::POST,
            "/v1/responses",
            Reply::json(StatusCode::from_u16(status).unwrap(), &error).header("retry-after", "2"),
        );
        assert!(
            matches!(adapter.send(ctx(),body(WireProtocol::OpenAiResponses,&json!({"model":"gpt-5.4","input":"hi"})),CancellationToken::new()).await,Err(ProviderError::Upstream{class,retry_after_ms:Some(2000),..}) if class == expected)
        );
    }
    assert_eq!(
        errors::classify(
            429,
            br#"{"error":{"type":"usage_limit_reached","resets_in_seconds":5}}"#,
            1000
        ),
        ErrorClass::QuotaExhausted {
            scope: QuotaScope::Credential,
            resets_ms: Some(6000)
        }
    );
    headers.insert(
        "retry-after",
        HeaderValue::from_static("Thu, 01 Jan 1970 00:00:05 GMT"),
    );
    assert_eq!(errors::retry_after(&headers, 1000), Some(4000));
}


#[tokio::test]
async fn cancelled_deadline_redirect_and_truncated_streams_terminate_without_retries() {
    let up = MockUpstream::start().await;
    let adapter = adapter(&up);
    let request = json!({"model":"gpt-5.4","input":"hi","stream":true});
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        adapter
            .send(
                ctx(),
                body(WireProtocol::OpenAiResponses, &request),
                cancel
            )
            .await,
        Err(ProviderError::Cancelled)
    ));
    assert!(up.requests().is_empty());
    up.push(Method::POST, "/v1/responses", Reply::hang());
    let mut context = ctx();
    context.timeouts = noli_gateway::provider::AttemptTimeouts { first_event: Instant::now() + Duration::from_millis(20), total: None };
    assert!(matches!(
        adapter
            .send(
                context,
                body(WireProtocol::OpenAiResponses, &request),
                CancellationToken::new()
            )
            .await,
        Err(ProviderError::Timeout { phase: noli_gateway::canonical::TimeoutPhase::FirstEvent })
    ));
    up.push(
        Method::POST,
        "/v1/responses",
        Reply::sse([SseEvent::data(
            json!({"type":"response.created","response":{"id":"r","model":"gpt-5.4"}}).to_string(),
        )]),
    );
    let mut result = adapter
        .send(
            ctx(),
            body(WireProtocol::OpenAiResponses, &request),
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .body;
    let mut failed = false;
    while let Some(chunk) = result.next().await {
        if let Ok(chunk) = chunk {
            failed |= chunk
                .events
                .iter()
                .any(|e| matches!(e, StreamEvent::Error(_)));
        }
    }
    assert!(failed);
    let victim = MockUpstream::start().await;
    up.push(
        Method::POST,
        "/v1/responses",
        Reply::json(StatusCode::TEMPORARY_REDIRECT, &json!({}))
            .header("location", &format!("{}/stolen", victim.base_url())),
    );
    assert!(
        adapter
            .send(
                ctx(),
                body(WireProtocol::OpenAiResponses, &request),
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert!(victim.requests().is_empty());
}

#[tokio::test]
async fn unsupported_api_operations_fail_before_dispatch() {
    let up = MockUpstream::start().await;
    let adapter = adapter(&up);
    for operation in [
        UpstreamOperation::CountTokens,
        UpstreamOperation::ResponsesCompact,
    ] {
        let mut context = ctx();
        context.operation = operation;
        assert!(
            adapter
                .send(
                    context,
                    body(
                        WireProtocol::OpenAiResponses,
                        &json!({"model":"gpt-5.4","input":"hi","stream":true})
                    ),
                    CancellationToken::new()
                )
                .await
                .is_err()
        );
    }
    assert!(up.requests().is_empty());
}

#[tokio::test]
async fn upstream_stream_errors_preserve_quota_auth_and_retry_classification() {
    for websocket in [false, true] {
        for (code, class, status) in [
            (
                "usage_limit_reached",
                ErrorClass::QuotaExhausted {
                    scope: QuotaScope::Credential,
                    resets_ms: Some(1700000000000),
                },
                429,
            ),
            ("invalid_api_key", ErrorClass::AuthRevoked, 401),
            ("token_expired", ErrorClass::AuthExpired, 401),
            ("rate_limit_exceeded", ErrorClass::RateLimited, 429),
        ] {
            let up = MockUpstream::start().await;
            let adapter = adapter(&up).with_responses_transport(if websocket {
                ResponsesTransport::WebSocket
            } else {
                ResponsesTransport::Http
            });
            let value = json!({"type":"error","status":status,"error":{"code":code,"resets_at":1700000000},"headers":{"retry-after":"2"}});
            if websocket {
                up.push(
                    Method::GET,
                    "/v1/responses",
                    Reply::websocket([
                        WsStep::Expect,
                        WsStep::Send(WsFrame::Text(value.to_string())),
                        WsStep::Hang,
                    ]),
                );
            } else {
                // Multiline, CRLF SSE with arbitrary HTTP chunk boundaries.
                let frame = format!(
                    "data: {}\r\n\r\n",
                    serde_json::to_string_pretty(&value)
                        .unwrap()
                        .replace('\n', "\r\ndata: ")
                );
                up.push(
                    Method::POST,
                    "/v1/responses",
                    Reply::chunked(
                        "text/event-stream",
                        frame.as_bytes().chunks(7).map(Bytes::copy_from_slice),
                    ),
                );
            }
            let mut stream = adapter
                .send(
                    ctx(),
                    body(
                        WireProtocol::OpenAiResponses,
                        &json!({"model":"gpt-5.4","input":"hi","stream":true}),
                    ),
                    CancellationToken::new(),
                )
                .await
                .unwrap()
                .body;
            let mut terminal = 0;
            while let Some(chunk) = stream.next().await {
                for event in chunk.unwrap().events {
                    if let StreamEvent::Error(noli_gateway::canonical::GatewayError::Upstream {
                        class: actual,
                        status: actual_status,
                        retry_after_ms,
                        diagnostic,
                    }) = event
                    {
                        assert_eq!(actual, class);
                        assert_eq!(actual_status, status);
                        assert_eq!(retry_after_ms, Some(2000));
                        let diagnostic = diagnostic.unwrap();
                        assert_eq!(diagnostic.phase, if websocket { UpstreamPhase::WebsocketStream } else { UpstreamPhase::SseStream });
                        assert_eq!(diagnostic.event, Some(UpstreamEvent::Error));
                        assert_eq!(diagnostic.status_source, UpstreamStatusSource::InBand);
                        assert_eq!(diagnostic.reported_status, Some(status));
                        terminal += 1;
                    }
                }
            }
            assert_eq!(terminal, 1);
            assert_eq!(up.requests().len(), 1);
        }
    }
}

#[tokio::test]
async fn cancelled_active_streams_close_without_replaying_accepted_input() {
    for websocket in [false, true] {
        for deadline in [false, true] {
            let up = MockUpstream::start().await;
            let adapter = adapter(&up).with_responses_transport(if websocket {
                ResponsesTransport::WebSocket
            } else {
                ResponsesTransport::Http
            });
            let created =
                json!({"type":"response.created","response":{"id":"r","model":"gpt-5.4"}})
                    .to_string();
            if websocket {
                up.push(
                    Method::GET,
                    "/v1/responses",
                    Reply::websocket([
                        WsStep::Expect,
                        WsStep::Send(WsFrame::Text(created)),
                        WsStep::Hang,
                    ]),
                );
            } else {
                up.push(
                    Method::POST,
                    "/v1/responses",
                    Reply::sse([SseEvent::data(created)]).hang_after(1),
                );
            }
            let cancel = CancellationToken::new();
            let mut context = ctx();
            if deadline {
                context.timeouts = { let deadline = Instant::now() + Duration::from_millis(200); noli_gateway::provider::AttemptTimeouts { first_event: deadline, total: Some(deadline) } };
            }
            let mut stream = adapter
                .send(
                    context,
                    body(
                        WireProtocol::OpenAiResponses,
                        &json!({"model":"gpt-5.4","input":"hi","stream":true}),
                    ),
                    cancel.clone(),
                )
                .await
                .unwrap()
                .body;
            assert!(stream.next().await.unwrap().is_ok());
            if !deadline {
                cancel.cancel();
            }
            let result = tokio::time::timeout(Duration::from_secs(2), stream.next())
                .await
                .unwrap()
                .unwrap();
            assert!(if deadline {
                matches!(result, Err(ProviderError::Timeout { phase: noli_gateway::canonical::TimeoutPhase::Total }))
            } else {
                matches!(result, Err(ProviderError::Cancelled))
            });
            assert!(stream.next().await.is_none());
            drop(stream);
            up.wait_end(0).await;
            assert_eq!(up.requests().len(), 1);
            if websocket {
                assert_eq!(up.requests()[0].ws_received.len(), 1);
            }
        }
    }
}


#[tokio::test]
async fn trusted_ciphertext_cannot_launder_a_foreign_item_id_or_unknown_restart_state() {
    let up = MockUpstream::start().await;
    let provider = adapter(&up);
    let mut reply = response();
    reply["output"] =
        json!([{"type":"reasoning","id":"rs-good","encrypted_content":"cipher-good","summary":[]}]);
    up.push(
        Method::POST,
        "/v1/responses",
        Reply::json(StatusCode::OK, &reply),
    );
    consume(
        provider
            .send(
                ctx(),
                body(
                    WireProtocol::OpenAiResponses,
                    &json!({"model":"gpt-5.4","input":"hi"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap(),
    )
    .await;
    let mut request = json!({"model":"gpt-5.4","input":[{"type":"reasoning","id":"rs-foreign","encrypted_content":"cipher-good","summary":[]}]});
    assert!(matches!(
        provider
            .send(
                ctx(),
                body(WireProtocol::OpenAiResponses, &request),
                CancellationToken::new()
            )
            .await,
        Err(ProviderError::Unsupported(_))
    ));
    request["input"][0]["id"] = json!("rs-good");
    let restarted = adapter(&up);
    assert!(matches!(
        restarted
            .send(
                ctx(),
                body(WireProtocol::OpenAiResponses, &request),
                CancellationToken::new()
            )
            .await,
        Err(ProviderError::Unsupported(_))
    ));
    assert_eq!(up.requests().len(), 1);
}


#[tokio::test]
async fn headers_cannot_select_compaction_and_null_previous_response_is_not_state() {
    let up = MockUpstream::start().await;
    let adapter = adapter(&up);
    let mut context = ctx();
    context.extra_headers.insert(
        "x-noli-upstream-operation",
        HeaderValue::from_static("responses/compact"),
    );
    up.push(
        Method::POST,
        "/v1/responses",
        Reply::json(StatusCode::OK, &response()),
    );
    consume(
        adapter
            .send(
                context,
                body(
                    WireProtocol::OpenAiResponses,
                    &json!({"model":"gpt-5.4","input":"hi","previous_response_id":null}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(up.requests().len(), 1);
    assert!(
        !up.requests()[0]
            .headers
            .contains_key("x-noli-upstream-operation")
    );
}

#[tokio::test]
async fn compaction_errors_and_cancellation_preserve_transport_contracts() {
    {
        let up = MockUpstream::start().await;
        let adapter = adapter(&up);
        let path = "/v1/responses/compact";
        let mut context = ctx();
        context.operation = UpstreamOperation::ResponsesCompact;
        let request = json!({"model":"gpt-5.4","input":"hi"});
        up.push(
            Method::POST,
            path,
            Reply::json(
                StatusCode::UNAUTHORIZED,
                &json!({"error":{"code":"token_expired"}}),
            ),
        );
        assert!(matches!(
            adapter
                .send(
                    context.clone(),
                    body(WireProtocol::OpenAiResponses, &request),
                    CancellationToken::new()
                )
                .await,
            Err(ProviderError::Upstream {
                class: ErrorClass::AuthExpired,
                ..
            })
        ));
        up.push(
            Method::POST,
            path,
            Reply::chunked("application/json", [Bytes::from_static(b"{")]).hang_after(1),
        );
        let cancel = CancellationToken::new();
        let mut stream = adapter
            .send(
                context,
                body(WireProtocol::OpenAiResponses, &request),
                cancel.clone(),
            )
            .await
            .unwrap()
            .body;
        let pending = tokio::spawn(async move {
            let first = stream.next().await;
            let ended = stream.next().await.is_none();
            (first, ended)
        });
        up.wait_requests(2).await;
        cancel.cancel();
        let (first, ended) = pending.await.unwrap();
        assert!(matches!(
            first,
            Some(Err(ProviderError::Cancelled))
        ));
        assert!(ended);
        up.wait_end(1).await;
        assert_eq!(up.requests().len(), 2);
    }
}

async fn noncontent_event_survives_both_transports(sideband: Value) {
    use noli_gateway::protocol::{ResponseAssembler, StreamEncoder, StreamTransport};
    for websocket in [false, true] {
        for width in [1, 7, usize::MAX] {
            let up = MockUpstream::start().await;
            let adapter = adapter(&up).with_responses_transport(if websocket {
                ResponsesTransport::WebSocket
            } else {
                ResponsesTransport::Http
            });
            let values = [
                sideband.clone(),
                json!({"type":"response.created","response":{"id":"r","model":"gpt-5.4"}}),
                json!({"type":"response.output_item.added","output_index":0,"item":{"id":"msg","type":"message","role":"assistant","content":[]}}),
                json!({"type":"response.output_text.delta","output_index":0,"delta":"héllo"}),
                sideband.clone(),
                json!({"type":"response.output_text.delta","output_index":0,"delta":" world"}),
                json!({"type":"response.completed","response":{"status":"completed","output":[],"usage":{"input_tokens":1,"output_tokens":2}}}),
            ];
            let frames: Vec<String> = values
                .iter()
                .map(|value| {
                    // Preserve multiline SSE, CRLF, UTF-8 and numeric whitespace.
                    let json = serde_json::to_string_pretty(value).unwrap();
                    if websocket {
                        json
                    } else {
                        format!(
                            "event: {}\r\ndata: {}\r\n\r\n",
                            value["type"].as_str().unwrap(),
                            json.replace('\n', "\r\ndata: ")
                        )
                    }
                })
                .collect();
            let raw = frames.concat();
            if websocket {
                let mut steps = vec![WsStep::Expect];
                steps.extend(
                    frames
                        .iter()
                        .map(|frame| WsStep::Send(WsFrame::Text(frame.clone()))),
                );
                steps.push(WsStep::Hang);
                up.push(
                    Method::GET,
                    "/v1/responses",
                    Reply::websocket(steps),
                );
            } else {
                up.push(
                    Method::POST,
                    "/v1/responses",
                    Reply::chunked(
                        "text/event-stream",
                        raw.as_bytes().chunks(width).map(Bytes::copy_from_slice),
                    ),
                );
            }
            let (received, events) = consume(adapter.send(ctx(), body(WireProtocol::OpenAiResponses,
                &json!({"model":"gpt-5.4","input":"hi","stream":true,"store":false,"instructions":""})), CancellationToken::new()).await.unwrap()).await;
            assert_eq!(received, raw.as_bytes());
            assert_eq!(events.len(), 6); // Start, identity, two deltas, usage, stop; no sideband.
            let mut assembler = ResponseAssembler::default();
            let mut translated = StreamEncoder::new(WireProtocol::OpenAiChat, StreamTransport::Sse);
            let mut wire = Vec::new();
            for event in &events {
                assembler.push(event).unwrap();
                wire.extend(translated.encode(event).unwrap().into_iter().flatten());
            }
            let response = assembler.finish().unwrap();
            assert_eq!(
                response.content,
                vec![ContentPart::Text {
                    text: "héllo world".into(),
                    cache: None
                }]
            );
            assert!(
                !String::from_utf8(wire)
                    .unwrap()
                    .contains(sideband["type"].as_str().unwrap())
            );
            assert_eq!(up.requests().len(), 1);
        }
    }
}


#[tokio::test]
async fn unknown_noncontent_events_do_not_abort_started_generation() {
    noncontent_event_survives_both_transports(json!({"type":"response.future_notification","sequence_number":3,"metadata":{"label":"héllo"}})).await;
}

#[tokio::test]
async fn stream_error_unknown_code_falls_back_to_recognized_type() {
    use noli_gateway::canonical::GatewayError;
    for websocket in [false, true] {
        for nested in [false, true] {
            for (code, kind, class, status) in [
                (
                    "invalid_value",
                    "invalid_request_error",
                    ErrorClass::InvalidRequest,
                    400,
                ),
                (
                    "unsupported_native_inflight_message",
                    "future_type",
                    ErrorClass::InvalidRequest,
                    400,
                ),
                (
                    "future_code",
                    "rate_limit_error",
                    ErrorClass::RateLimited,
                    429,
                ),
                ("usage_not_included", "future_type", ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: None }, 429),
                ("context_too_large", "future_type", ErrorClass::ContextTooLong, 400),
                ("token_expired", "future_type", ErrorClass::AuthExpired, 401),
                (
                    "future_code",
                    "authentication_error",
                    ErrorClass::AuthExpired,
                    401,
                ),
                (
                    "future_code",
                    "permission_error",
                    ErrorClass::Forbidden,
                    403,
                ),
                ("future_code", "not_found_error", ErrorClass::NotFound, 404),
                ("future_code", "server_error", ErrorClass::Transient, 500),
                (
                    "future_code",
                    "overloaded_error",
                    ErrorClass::Overloaded,
                    503,
                ),
                (
                    "invalid_api_key",
                    "invalid_request_error",
                    ErrorClass::AuthRevoked,
                    401,
                ),
                ("future_code", "future_type", ErrorClass::Transient, 502),
            ] {
                let up = MockUpstream::start().await;
                let adapter = adapter(&up).with_responses_transport(if websocket {
                    ResponsesTransport::WebSocket
                } else {
                    ResponsesTransport::Http
                });
                let error = json!({"code":code,"type":kind,"message":"private error detail"});
                let failure = if nested {
                    json!({"type":"response.failed","response":{"error":error}})
                } else {
                    json!({"type":"error","error":error})
                };
                let values = [
                    json!({"type":"response.created","response":{"id":"r","model":"gpt-5.4"}}),
                    failure,
                ];
                if websocket {
                    let mut steps = vec![WsStep::Expect];
                    steps.extend(
                        values
                            .iter()
                            .map(|value| WsStep::Send(WsFrame::Text(value.to_string()))),
                    );
                    steps.push(WsStep::Hang);
                    up.push(
                        Method::GET,
                        "/v1/responses",
                        Reply::websocket(steps),
                    );
                } else {
                    let wire: String = values
                        .iter()
                        .map(|value| format!("data: {value}\r\n\r\n"))
                        .collect();
                    up.push(
                        Method::POST,
                        "/v1/responses",
                        Reply::chunked(
                            "text/event-stream",
                            wire.as_bytes().chunks(1).map(Bytes::copy_from_slice),
                        ),
                    );
                }
                let mut stream = adapter.send(ctx(), body(WireProtocol::OpenAiResponses,
                    &json!({"model":"gpt-5.4","input":"hi","stream":true,"store":false,"instructions":""})), CancellationToken::new()).await.unwrap().body;
                let mut events = Vec::new();
                while let Some(chunk) = stream.next().await {
                    events.extend(chunk.unwrap().events);
                }
                assert_eq!(events.iter().filter(|event| event.is_terminal()).count(), 1);
                assert_eq!(
                    events.last(),
                    Some(&StreamEvent::Error(GatewayError::Upstream {
                        class,
                        status,
                        retry_after_ms: None,
                        diagnostic: Some(UpstreamDiagnostic {
                            phase: if websocket { UpstreamPhase::WebsocketStream } else { UpstreamPhase::SseStream },
                            event: Some(if nested { UpstreamEvent::ResponseFailed } else { UpstreamEvent::Error }),
                            code: Some(UpstreamErrorCode::from_token(code)),
                            error_type: Some(UpstreamErrorCode::from_token(kind)),
                            status_source: UpstreamStatusSource::Inferred,
                            reported_status: None,
                            transport_category: None, websocket_close_code: None, context_tokens: None, detail: None, request_id: None, thinking_binding: None,
                        }),
                    }))
                );
                assert!(!format!("{events:?}").contains("private error detail"));
                assert_eq!(up.requests().len(), 1);
            }
        }
    }
}

#[tokio::test]
async fn websocket_close_and_eof_keep_safe_diagnostics_without_provider_reason() {
    use noli_gateway::canonical::{GatewayError, UpstreamTransportCategory};
    use noli_gateway::ledger::AttemptFailure;
    for (ending, category, close_code) in [
        (WsStep::Close { code: 1011, reason: "fixture-secret https://private.invalid/?token=secret".into() }, UpstreamTransportCategory::CloseFrame, Some(1011)),
        (WsStep::Cut, UpstreamTransportCategory::Eof, None),
    ] {
        let up = MockUpstream::start().await;
        up.push(Method::GET, "/v1/responses", Reply::websocket(vec![WsStep::Expect, ending]));
        let adapter = adapter(&up).with_responses_transport(ResponsesTransport::WebSocket);
        let response = adapter.send(ctx(), body(WireProtocol::OpenAiResponses,
            &json!({"model":"gpt-5.4","input":"hi","stream":true,"store":false,"instructions":""})), CancellationToken::new()).await.unwrap();
        assert_eq!(response.status, 101);
        let chunks: Vec<_> = response.body.collect().await;
        assert_eq!(chunks.len(), 1);
        let error = chunks.into_iter().next().unwrap().unwrap_err();
        let ProviderError::Upstream { class, status, retry_after_ms, diagnostic: Some(diagnostic) } = error else { panic!("expected safe upstream failure") };
        assert_eq!(class, ErrorClass::Transient);
        assert_eq!(status, 502);
        assert_eq!(retry_after_ms, None);
        assert_eq!(diagnostic.event, Some(UpstreamEvent::ConnectionClosed));
        assert_eq!(diagnostic.transport_category, Some(category));
        assert_eq!(diagnostic.websocket_close_code, close_code);
        assert_eq!(diagnostic.http_status(), None);
        let error = GatewayError::Upstream { class, status, retry_after_ms, diagnostic: Some(diagnostic) };
        let failure = AttemptFailure::from_error(&error).unwrap();
        let export = serde_json::to_value(failure).unwrap();
        assert_eq!(export["diagnostic"]["transport_category"], category.as_str());
        if let Some(code) = close_code { assert_eq!(export["diagnostic"]["websocket_close_code"], code); }
        else { assert!(export["diagnostic"].get("websocket_close_code").is_none()); }
        assert_eq!(serde_json::from_value::<AttemptFailure>(export.clone()).unwrap(), failure);
        let visible = format!("{diagnostic} {error:?} {export}");
        for private in ["fixture-secret", "private.invalid", "token=secret", "close_reason", "raw_error"] {
            assert!(!visible.contains(private), "{private}");
        }
        assert!(diagnostic.to_string().len() < 256);
        assert_eq!(up.requests().len(), 1);
    }
}




#[tokio::test]
async fn unknown_strict_generation_rejects_before_dispatch() {
    let up = MockUpstream::start().await;
    let adapter = adapter(&up);
    let strict = json!({"model":"unadvertised","input":"hi","tools":[{"type":"function","name":"inspect","strict":true,"parameters":{"type":"object","properties":{},"required":[],"additionalProperties":false}}]});
    let canonical = noli_gateway::protocol::parse_request(WireProtocol::OpenAiResponses, &Bytes::from(strict.to_string()), None).unwrap();
    let mut context = ctx();
    context.upstream_model = "unadvertised".into();
    assert!(matches!(adapter.send(context, UpstreamBody::Canonical(canonical), CancellationToken::new()).await,
        Err(ProviderError::Unsupported(_))));
    assert!(up.requests().is_empty(), "unknown strict generation must not reach the upstream");
}

#[tokio::test]
async fn upstream_http_diagnostics_retain_real_status_and_redact_payloads() {
    for websocket in [false, true] {
        let up = MockUpstream::start().await;
        let adapter = adapter(&up).with_responses_transport(if websocket { ResponsesTransport::WebSocket } else { ResponsesTransport::Http });
        let secret = "sk-private-diagnostic-fixture https://secret.example/path?credential=secret";
        up.push(if websocket { Method::GET } else { Method::POST }, "/v1/responses",
            Reply::json(StatusCode::BAD_GATEWAY, &json!({"status":401,"error":{"code":"server_error","type":secret,"message":secret},"headers":{"authorization":secret}})));
        let error = adapter.send(ctx(), body(WireProtocol::OpenAiResponses, &json!({"model":"gpt-5.4","input":"hi","stream":true})), CancellationToken::new()).await.unwrap_err();
        let ProviderError::Upstream { class, status, diagnostic: Some(diagnostic), .. } = &error else { panic!("upstream diagnostic missing"); };
        assert_eq!(*class, ErrorClass::Transient);
        assert_eq!(*status, 502);
        assert_eq!(diagnostic.phase, if websocket { UpstreamPhase::WebsocketHandshake } else { UpstreamPhase::HttpResponse });
        assert_eq!(diagnostic.event, Some(UpstreamEvent::Error));
        assert_eq!(diagnostic.code, Some(UpstreamErrorCode::ServerError));
        assert_eq!(diagnostic.error_type, Some(UpstreamErrorCode::Unrecognized));
        assert_eq!(diagnostic.status_source, UpstreamStatusSource::Http);
        assert_eq!(diagnostic.http_status(), Some(502));
        let serialized = serde_json::to_string(diagnostic).unwrap();
        assert!(serialized.len() < 512);
        for text in [format!("{error:?}"), error.to_string(), serialized, diagnostic.to_string()] {
            assert!(!text.contains(secret));
            assert!(!text.contains("secret.example"));
            assert!(!text.contains("authorization"));
        }
        assert_eq!(up.requests().len(), 1);
    }
}

#[tokio::test]
async fn upstream_inband_diagnostics_validate_status_without_changing_classifiers() {
    use noli_gateway::canonical::GatewayError;
    for websocket in [false, true] {
        for nested in [false, true] {
            for explicit in [Value::Null, json!(502), json!(0), json!(99), json!(600), json!(65536), json!(-1), json!(502.5), json!("502")] {
                let up = MockUpstream::start().await;
                let adapter = adapter(&up).with_responses_transport(if websocket { ResponsesTransport::WebSocket } else { ResponsesTransport::Http });
                let secret = "Bearer sk-private-fixture\nhttps://secret.example/error";
                let payload = json!({"status_code":explicit,"error":{"code":secret,"type":"invalid_request_error","message":secret},"headers":{"authorization":secret}});
                let failure = if nested { json!({"type":"response.failed","response":payload}) } else { json!({"type":"error","status_code":payload["status_code"],"error":payload["error"],"headers":payload["headers"]}) };
                if websocket {
                    up.push(Method::GET, "/v1/responses", Reply::websocket([WsStep::Expect, WsStep::Send(WsFrame::Text(failure.to_string())), WsStep::Hang]));
                } else {
                    up.push(Method::POST, "/v1/responses", Reply::chunked("text/event-stream", [Bytes::from(format!("data: {failure}\n\n"))]));
                }
                let response = adapter.send(ctx(), body(WireProtocol::OpenAiResponses, &json!({"model":"gpt-5.4","input":"hi","stream":true})), CancellationToken::new()).await.unwrap();
                assert_eq!(response.status, if websocket { 101 } else { 200 });
                let mut events = Vec::new();
                let mut stream = response.body;
                while let Some(chunk) = stream.next().await { events.extend(chunk.unwrap().events); }
                let Some(StreamEvent::Error(error @ GatewayError::Upstream { status, diagnostic: Some(diagnostic), .. })) = events.last() else { panic!("missing in-band diagnostic"); };
                // Metadata validation must not alter the legacy classifier's numeric fallback.
                let expected = explicit.as_u64().and_then(|status| u16::try_from(status).ok()).unwrap_or(400);
                assert_eq!(*status, expected);
                assert_eq!(diagnostic.phase, if websocket { UpstreamPhase::WebsocketStream } else { UpstreamPhase::SseStream });
                assert_eq!(diagnostic.event, Some(if nested { UpstreamEvent::ResponseFailed } else { UpstreamEvent::Error }));
                assert_eq!(diagnostic.code, Some(UpstreamErrorCode::Unrecognized));
                assert_eq!(diagnostic.error_type, Some(UpstreamErrorCode::InvalidRequestError));
                let valid = explicit.as_u64().and_then(|status| u16::try_from(status).ok()).filter(|status| (100..=599).contains(status));
                assert_eq!(diagnostic.reported_status, valid);
                assert_eq!(diagnostic.status_source, if valid.is_some() { UpstreamStatusSource::InBand } else { UpstreamStatusSource::Inferred });
                assert_eq!(diagnostic.http_status(), None);
                let serialized = serde_json::to_string(error).unwrap();
                assert!(serialized.len() < 1024);
                for text in [serialized, format!("{error:?}"), error.to_string()] {
                    assert!(!text.contains("sk-private-fixture"));
                    assert!(!text.contains("secret.example"));
                    assert!(!text.contains("authorization"));
                }
                assert_eq!(events.iter().filter(|event| event.is_terminal()).count(), 1);
                assert_eq!(up.requests().len(), 1);
            }
        }
    }
}

#[tokio::test]
async fn upstream_websocket_termination_diagnostics_withhold_raw_frames_and_close_reasons() {
    for decode in [false, true] {
        let up = MockUpstream::start().await;
        let adapter = adapter(&up).with_responses_transport(ResponsesTransport::WebSocket);
        let secret = "sk-private-frame https://secret.example";
        let failure = if decode { WsStep::Send(WsFrame::Text(secret.into())) } else { WsStep::Close { code: 1011, reason: secret.into() } };
        up.push(Method::GET, "/v1/responses", Reply::websocket([WsStep::Expect, failure, WsStep::Hang]));
        let mut response = adapter.send(ctx(), body(WireProtocol::OpenAiResponses, &json!({"model":"gpt-5.4","input":"hi","stream":true})), CancellationToken::new()).await.unwrap();
        let error = response.body.next().await.unwrap().unwrap_err();
        let ProviderError::Upstream { class, status, diagnostic: Some(diagnostic), .. } = &error else { panic!("termination diagnostic missing"); };
        assert_eq!(*class, ErrorClass::Transient);
        assert_eq!(*status, 502);
        assert_eq!(diagnostic.phase, if decode { UpstreamPhase::Decode } else { UpstreamPhase::Transport });
        assert_eq!(diagnostic.event, Some(if decode { UpstreamEvent::InvalidFrame } else { UpstreamEvent::ConnectionClosed }));
        assert_eq!(diagnostic.status_source, UpstreamStatusSource::Inferred);
        assert_eq!(diagnostic.reported_status, None);
        assert!(!format!("{error:?}").contains(secret));
        assert!(response.body.next().await.is_none());
        assert_eq!(up.requests().len(), 1);
    }
}

#[test]
fn upstream_diagnostics_withhold_malformed_and_misleading_code_tokens() {
    for code in [json!("server_error sk-private-code"), json!("Server_Error"), json!("server_error\n"), json!({"secret":"sk-private-code"}), json!(401)] {
        let bytes = serde_json::to_vec(&json!({"error":{"code":code,"type":"invalid_request_error","message":"sk-private-message"}})).unwrap();
        let error = errors::upstream(502, &HeaderMap::new(), &bytes, 0);
        let ProviderError::Upstream { class, status, diagnostic: Some(diagnostic), .. } = &error else { panic!("diagnostic missing"); };
        assert_eq!(*class, ErrorClass::Transient);
        assert_eq!(*status, 502);
        assert_eq!(diagnostic.code, Some(UpstreamErrorCode::Unrecognized));
        assert_eq!(diagnostic.error_type, Some(UpstreamErrorCode::InvalidRequestError));
        assert_eq!(diagnostic.reported_status, Some(502));
        for text in [format!("{error:?}"), serde_json::to_string(diagnostic).unwrap(), diagnostic.to_string()] {
            assert!(!text.contains("sk-private"));
            assert!(!text.contains("Server_Error"));
        }
    }
}

#[tokio::test]
async fn upstream_nonstream_failure_keeps_codec_classification_and_safe_diagnostic() {
    use noli_gateway::canonical::GatewayError;
    let up = MockUpstream::start().await;
    up.push(Method::POST, "/v1/responses", Reply::json(StatusCode::OK, &json!({"id":"r","object":"response","status":"failed","output":[],"error":{"code":"server_error","type":"internal_error","message":"sk-private-nonstream"}})));
    let mut context = ctx();
    context.stream = false;
    let mut response = adapter(&up).with_responses_transport(ResponsesTransport::Http).send(context,
        body(WireProtocol::OpenAiResponses, &json!({"model":"gpt-5.4","input":"hi","stream":false})), CancellationToken::new()).await.unwrap();
    assert_eq!(response.status, 200);
    let chunk = response.body.next().await.unwrap().unwrap();
    let Some(StreamEvent::Error(error @ GatewayError::Upstream { class, status, diagnostic: Some(diagnostic), .. })) = chunk.events.last() else { panic!("nonstream diagnostic missing"); };
    assert_eq!(*class, ErrorClass::InvalidRequest);
    assert_eq!(*status, 400);
    assert_eq!(diagnostic.phase, UpstreamPhase::HttpResponse);
    assert_eq!(diagnostic.code, Some(UpstreamErrorCode::ServerError));
    assert_eq!(diagnostic.error_type, Some(UpstreamErrorCode::InternalError));
    assert_eq!(diagnostic.status_source, UpstreamStatusSource::Inferred);
    assert_eq!(diagnostic.reported_status, None);
    assert!(!serde_json::to_string(error).unwrap().contains("sk-private-nonstream"));
    assert!(response.body.next().await.is_none());
    assert_eq!(up.requests().len(), 1);
}

#[tokio::test]
async fn upstream_incomplete_sse_frame_retains_safe_decode_termination() {
    let up = MockUpstream::start().await;
    up.push(Method::POST, "/v1/responses", Reply::chunked("text/event-stream", [Bytes::from_static(b"data: sk-private-incomplete-frame")]));
    let mut response = adapter(&up).with_responses_transport(ResponsesTransport::Http).send(ctx(),
        body(WireProtocol::OpenAiResponses, &json!({"model":"gpt-5.4","input":"hi","stream":true})), CancellationToken::new()).await.unwrap();
    let error = response.body.next().await.unwrap().unwrap_err();
    let ProviderError::Upstream { class, status, diagnostic: Some(diagnostic), .. } = &error else { panic!("decode evidence missing"); };
    assert_eq!(*class, ErrorClass::Transient);
    assert_eq!(*status, 502);
    assert_eq!(diagnostic.phase, UpstreamPhase::Decode);
    assert_eq!(diagnostic.event, Some(UpstreamEvent::InvalidFrame));
    assert_eq!(diagnostic.status_source, UpstreamStatusSource::Inferred);
    assert_eq!(diagnostic.reported_status, None);
    assert!(!format!("{error:?}").contains("sk-private-incomplete-frame"));
    assert!(response.body.next().await.is_none());
    assert_eq!(up.requests().len(), 1);
}

#[tokio::test]
async fn malformed_complete_sse_preserves_terminal_classification_and_decode_evidence() {
    use noli_gateway::canonical::GatewayError;
    let up = MockUpstream::start().await;
    up.push(Method::POST, "/v1/responses", Reply::chunked("text/event-stream", [Bytes::from_static(b"data: PRIVATE_DECODE_CANARY\n\n")]));
    let mut response = adapter(&up).with_responses_transport(ResponsesTransport::Http).send(ctx(),
        body(WireProtocol::OpenAiResponses, &json!({"model":"gpt-5.4","input":"hi","stream":true})), CancellationToken::new()).await.unwrap();
    assert_eq!(response.status,200);
    let chunk = response.body.next().await.unwrap().unwrap();
    let Some(StreamEvent::Error(error @ GatewayError::Upstream { class, status, retry_after_ms, diagnostic: Some(diagnostic) })) = chunk.events.last() else { panic!("missing codec diagnostic"); };
    assert_eq!(*class,ErrorClass::InvalidRequest);
    // The upstream answered 200: the gateway reports a bad stream, not a 400.
    assert_eq!(*status,502);
    assert_eq!(noli_gateway::protocol::encode_error(WireProtocol::OpenAiResponses, error).0, 502);
    assert_eq!(*retry_after_ms,None);
    assert_eq!(diagnostic.phase,UpstreamPhase::Decode);
    assert_eq!(diagnostic.event,Some(UpstreamEvent::InvalidFrame));
    assert_eq!(diagnostic.status_source,UpstreamStatusSource::Inferred);
    assert_eq!(diagnostic.reported_status,None);
    assert!(!format!("{error:?}").contains("PRIVATE_DECODE_CANARY"));
}

#[tokio::test]
async fn invalid_upgrade_preserves_observed_http_without_changing_retry_classification() {
    let up = MockUpstream::start().await;
    up.push(Method::GET, "/v1/responses", Reply::bytes(StatusCode::SWITCHING_PROTOCOLS,"text/plain",Bytes::new())
        .header("connection","Upgrade").header("upgrade","websocket").header("sec-websocket-accept","PRIVATE_UPGRADE_CANARY"));
    let error = adapter(&up).with_responses_transport(ResponsesTransport::WebSocket).send(ctx(),
        body(WireProtocol::OpenAiResponses, &json!({"model":"gpt-5.4","input":"hi","stream":true})), CancellationToken::new()).await.err().expect("invalid upgrade");
    let ProviderError::Upstream { class, status, retry_after_ms, diagnostic: Some(diagnostic) } = &error else { panic!("missing handshake diagnostic: {error:?}"); };
    assert_eq!(*class,ErrorClass::Transient);
    assert_eq!(*status,502);
    assert_eq!(*retry_after_ms,None);
    assert_eq!(diagnostic.phase,UpstreamPhase::WebsocketHandshake);
    assert_eq!(diagnostic.event,Some(UpstreamEvent::InvalidFrame));
    assert_eq!(diagnostic.status_source,UpstreamStatusSource::Http);
    assert_eq!(diagnostic.reported_status,Some(101));
    assert!(!format!("{error:?}").contains("PRIVATE_UPGRADE_CANARY"));
}

mod native_recovery {
    use super::*;
    use std::{collections::BTreeMap, sync::Arc};
    use noli_gateway::{
        accounts::AccountStore,
        auth::{AccessProvider, AuthError, refresh::CredentialGeneration},
        caller::{CallerIdentity, CallerKind, TokenScope},
        canonical::GatewayError,
        catalog::CatalogStore,
        exec::{ClientChunk, ClientOperation, ClientRequest, ClientTransport, ExecutionSnapshot, ExecutionSource, Executor, GatewayExecutor},
        ledger::{AttemptFailure, store::GatewayStore},
        policy::{RoutingPolicy, ScheduleMode, project_router::RouterConfig},
        provider::{DiscoveredModel, ProviderRegistry, openai::ws::Session},
        router::{PolicyRouter, SystemClock, cooldown::{RoutingState, SqliteRoutingState}},
    };

    struct Source(ExecutionSnapshot);
    #[async_trait::async_trait]
    impl ExecutionSource for Source {
        async fn snapshot(&self) -> Result<ExecutionSnapshot, GatewayError> { Ok(self.0.clone()) }
        async fn debit(&self, _: &Arc<CallerIdentity>, _: &AttemptId) -> Result<(), GatewayError> { Ok(()) }
    }
    struct Access(CredentialGeneration);
    #[async_trait::async_trait]
    impl AccessProvider for Access {
        async fn access(&self, account: &AccountId) -> Result<AccessGrant, AuthError> {
            Ok(AccessGrant {
                generation: self.0, scopes: Default::default(),
                header: AuthHeader::Bearer(format!("native-recovery-{account}").into()),
                expires_ms: None,
            })
        }
        fn current_generation(&self, _: &AccountId) -> Option<CredentialGeneration> { Some(self.0) }
        fn persistent_generation(&self, _: &AccountId) -> Option<CredentialGeneration> { Some(self.0) }
        fn invalidate(&self, _: &AccountId) {}
    }

    struct Harness {
        _dir: tempfile::TempDir,
        store: Arc<GatewayStore>,
        executor: GatewayExecutor,
        caller: Arc<CallerIdentity>,
        session: Arc<Session>,
        disconnect: CancellationToken,
        protocol: WireProtocol,
    }
    impl Harness {
        fn new(up: &MockUpstream) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
            let adapter: Arc<dyn ProviderAdapter> = Arc::new(adapter(up).with_responses_transport(ResponsesTransport::WebSocket));
            let catalog = CatalogStore::new(store.clone());
            catalog.register(adapter.clone()).unwrap();
            let mut providers = ProviderRegistry::new();
            providers.register(adapter.clone()).unwrap();
            let mut accounts = BTreeMap::new();
            for name in ["account-0", "account-1"] {
                let mut record = ctx().account.record;
                record.id = AccountId::new(name);
                record.secret = SecretRef::for_account(&record.id);
                record.label = name.into();
                store.upsert(record.clone()).unwrap();
                store.save_catalog_snapshot(&record.id, 1, Some(vec![DiscoveredModel {
                    id: "gpt-5.4".into(), display_name: None, capabilities: adapter.capabilities(&record, "gpt-5.4"),
                }])).unwrap();
                accounts.insert(record.id.clone(), record);
            }
            let policy = RoutingPolicy { schedule: ScheduleMode::TakeTurns, keep_conversations_together: true, ..Default::default() };
            store.set_policy(0, policy.clone()).unwrap();
            let catalog = Arc::new(catalog.snapshot(2).unwrap());
            let router = Arc::new(PolicyRouter::new(
                RouterConfig::from_catalog(policy.clone(), (*catalog).clone(), noli_gateway::auth::lifecycle::now_ms()),
                Arc::new(noli_gateway::quota::QuotaReader::new(store.clone())),
                Arc::new(noli_gateway::pricing::Pricing::new(store.clone())),
                Arc::new(SqliteRoutingState(store.clone())), Arc::new(SystemClock), 0,
            ).unwrap());
            let executor = GatewayExecutor {
                origin: MachineId::new("local"),
                source: Arc::new(Source(ExecutionSnapshot { policy: Arc::new(policy), catalog, accounts, providers, router, rounds: 1 })),
                ledger: store.clone(), access: Arc::new(Access(Default::default())),
                images: noli_gateway::images::ImageProcessor::new(store.clone(), Default::default()).unwrap(),
                timeouts: noli_gateway::exec::ExecutionTimeouts::uniform(Duration::from_secs(10)),
                keepalive: Duration::from_secs(1),
            };
            let caller = Arc::new(CallerIdentity {
                machine: MachineId::new("local"),
                kind: CallerKind::ManagedSession { thread_id: "recovery".into(), binding_id: "recovery".into(), native_session_id: "recovery".into() },
                scope: TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX },
            });
            let disconnect = CancellationToken::new();
            let session = Session::new(&caller, disconnect.clone());
            Self { _dir: dir, store, executor, caller, session, disconnect,
                protocol: WireProtocol::OpenAiResponses }
        }
        async fn turn(&self, previous: Option<&str>, input: Value) -> Vec<ClientChunk> {
            let mut value = json!({"type":"response.create","model":"gpt-5.4","instructions":"STABLE_PREFIX","stream":true,"store":false,"input":input});
            if let Some(id) = previous { value["previous_response_id"] = json!(id); }
            let body = Bytes::from(value.to_string());
            let request = ClientRequest {
                protocol: self.protocol,
                operation: ClientOperation::Generate(noli_gateway::protocol::parse_request(self.protocol, &body, None).unwrap()),
                body, transport: ClientTransport::WebSocket, role: None, route: None,
                affinity: Some(noli_gateway::router::AffinityKey::for_caller(&self.caller, "native-recovery-thread")),
                subagent_hint: Some("recovery-child".into()),
                project_id: None, forward_headers: HeaderMap::new(), client_frames: None,
                session: Some(self.session.clone()), native: None, termination: Default::default(),
            };
            tokio::time::timeout(support::WAIT, self.executor.run(self.caller.clone(), request, CancellationToken::new()).items.collect()).await.unwrap()
        }
    }
    impl Drop for Harness {
        fn drop(&mut self) { self.disconnect.cancel(); }
    }
    fn frame(value: Value) -> WsStep { WsStep::Send(WsFrame::Text(value.to_string())) }
    fn created(id: &str) -> WsStep {
        frame(json!({"type":"response.created","response":{"id":id,"model":"gpt-5.4","status":"in_progress","output":[]}}))
    }
    fn answer(id: &str, text: &str) -> Vec<WsStep> {
        let item = json!({"type":"message","id":format!("msg-{id}"),"role":"assistant","content":[{"type":"output_text","text":text}]});
        vec![created(id),
            frame(json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":format!("msg-{id}"),"role":"assistant","content":[]}})),
            frame(json!({"type":"response.content_part.added","output_index":0,"content_index":0,"part":{"type":"output_text","text":""}})),
            frame(json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"delta":text})),
            frame(json!({"type":"response.output_item.done","output_index":0,"item":item.clone()})),
            frame(json!({"type":"response.completed","response":{"id":id,"model":"gpt-5.4","status":"completed","output":[item],"usage":{"input_tokens":1,"output_tokens":1}}})),
        ]
    }
    fn errors(chunks: &[ClientChunk]) -> Vec<&GatewayError> {
        chunks.iter().filter_map(|chunk| match chunk { ClientChunk::Event(StreamEvent::Error(error)) => Some(error), _ => None }).collect()
    }
    fn text(chunks: &[ClientChunk]) -> Vec<String> {
        chunks.iter().filter_map(|chunk| match chunk {
            ClientChunk::Raw(raw) => {
                let value: Value = serde_json::from_slice(raw).unwrap();
                (value["type"] == "response.output_text.delta").then(|| value["delta"].as_str().unwrap().into())
            }
            _ => None,
        }).collect()
    }
    fn rejected(kind: &str, code: &str, status: u16) -> Value {
        let error = json!({"code":code,"type":if status == 400 { "invalid_request_error" } else { "provider_rejection" }});
        if kind == "response.failed" {
            json!({"type":kind,"response":{"id":"rejected","status":"failed","status_code":status,"error":error,"output":[],"usage":{"input_tokens":0,"output_tokens":0,"input_tokens_details":{"cached_tokens":0},"output_tokens_details":null},"headers":{"retry-after":"60"}}})
        } else {
            json!({"type":kind,"status":status,"error":error,"headers":{"retry-after":"60"}})
        }
    }

    #[tokio::test]
    async fn explicit_chain_quota_and_auth_rejections_preserve_health_then_full_history_succeeds_on_b() {
        {
            for kind in ["error", "response.failed"] {
                for (code, class, status) in [
                    ("usage_limit_reached", ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: None }, 429),
                    ("rate_limit_exceeded", ErrorClass::RateLimited, 429),
                    ("token_expired", ErrorClass::AuthExpired, 401),
                    ("invalid_api_key", ErrorClass::AuthRevoked, 401),
                ] {
                    let up = MockUpstream::start().await;
                    let path = "/v1/responses";
                    let mut first = vec![WsStep::Expect];
                    first.extend(answer("one", "FIRST_COMPLETE"));
                    first.extend([WsStep::Expect, frame(rejected(kind, code, status)), WsStep::Hang]);
                    up.push(Method::GET, path, Reply::websocket(first));
                    let mut second = vec![WsStep::Expect];
                    second.extend(answer("two", "RECOVERED_ON_B"));
                    second.push(WsStep::Hang);
                    up.push(Method::GET, path, Reply::websocket(second));
                    let harness = Harness::new(&up);
                    let initial = json!({"role":"user","content":"first turn"});
                    let first = harness.turn(None, json!([initial.clone()])).await;
                    assert!(errors(&first).is_empty(), "{first:?}");
                    assert_eq!(text(&first), ["FIRST_COMPLETE"]);
                    let delta = json!({"role":"user","content":"next turn"});
                    let rejected = harness.turn(Some("one"), json!([delta.clone()])).await;
                    assert!(matches!(errors(&rejected).as_slice(), [GatewayError::StaleChain { diagnostic: Some(evidence), .. }]
                        if evidence.phase == UpstreamPhase::WebsocketStream
                            && evidence.event == Some(if kind == "error" { UpstreamEvent::Error } else { UpstreamEvent::ResponseFailed })), "{rejected:?}");
                    assert!(text(&rejected).is_empty(), "no accepted response is replayed");
                    assert_eq!(up.requests().len(), 1, "delta is never moved to another account");
                    let full = json!([initial, {"role":"assistant","content":[{"type":"output_text","text":"FIRST_COMPLETE"}]},
                        {"type":"function_call","call_id":"written","name":"write_file","arguments":"{}"},
                        {"type":"function_call_output","call_id":"written","output":"already executed once"}, delta]);
                    let recovered = harness.turn(None, full.clone()).await;
                    assert!(errors(&recovered).is_empty(), "{recovered:?}");
                    assert_eq!(text(&recovered), ["RECOVERED_ON_B"]);
                    let requests = up.requests();
                    assert_eq!(requests.len(), 2);
                    assert_eq!(requests[0].headers["authorization"], "Bearer native-recovery-account-0");
                    assert_eq!(requests[1].headers["authorization"], "Bearer native-recovery-account-1");
                    assert_eq!(requests[0].ws_received.len(), 2, "one original create and one rejected delta");
                    assert_eq!(requests[1].ws_received.len(), 1, "only the SDK-style full-history replay reaches B");
                    let WsFrame::Text(replay) = &requests[1].ws_received[0] else { panic!("native create"); };
                    let replay: Value = serde_json::from_str(replay).unwrap();
                    assert!(replay.get("previous_response_id").is_none());
                    assert_eq!(replay["input"], full, "complete history and completed tool output survive untouched");
                    assert_eq!(replay["instructions"], "STABLE_PREFIX");
                    let connection = rusqlite::Connection::open(harness.store.path()).unwrap();
                    let (account, state, error_class, failure, delay): (String, String, String, String, u64) = connection.query_row(
                        "SELECT account_id,status,error_class,failure_json,retry_after_ms FROM attempts WHERE error_class IS NOT NULL",
                        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))).unwrap();
                    assert_eq!(account, "account-0");
                    assert_eq!(state, "failed_before_delivery");
                    assert_eq!(serde_json::from_str::<ErrorClass>(&error_class).unwrap(), class);
                    assert_eq!(delay, 60_000);
                    assert!(matches!(serde_json::from_str::<AttemptFailure>(&failure).unwrap(), AttemptFailure::Upstream { diagnostic }
                        if diagnostic.code == Some(UpstreamErrorCode::from_token(code))));
                        let attributed: u32 = connection.query_row(
                            "SELECT COUNT(*) FROM requests WHERE thread_id='recovery' AND binding_id='recovery' AND native_session_id='recovery' AND subagent_hint='recovery-child'",
                            [], |row| row.get(0)).unwrap();
                        assert_eq!(attributed, 3, "child attribution survives rejection and full-history recovery");
                    let cooldowns = SqliteRoutingState(harness.store.clone()).load(0).unwrap();
                    assert!(cooldowns.iter().any(|entry| entry.account == AccountId::new("account-0") && entry.class == class));
                }
            }
        }
    }

    #[tokio::test]
    async fn hard_chain_failures_never_request_full_input_or_dispatch_an_alternate() {
        for kind in ["error", "response.failed"] {
            for (code, status) in [("invalid_value", 400), ("permission_error", 403), ("context_length_exceeded", 400), ("unsupported_native_inflight_message", 400),
                ("invalid_value", 429), ("usage_limit_reached", 400), ("unknown_rejection", 429)] {
                let up = MockUpstream::start().await;
                let mut script = vec![WsStep::Expect];
                script.extend(answer("one", "FIRST_COMPLETE"));
                script.extend([WsStep::Expect, frame(rejected(kind, code, status)), WsStep::Hang]);
                up.push(Method::GET, "/v1/responses", Reply::websocket(script));
                let harness = Harness::new(&up);
                assert!(errors(&harness.turn(None, json!([{"role":"user","content":"first"}])).await).is_empty());
                let chunks = harness.turn(Some("one"), json!([{"role":"user","content":"delta"}])).await;
                assert!(matches!(errors(&chunks).as_slice(), [GatewayError::Upstream { status: actual, .. }] if *actual == status), "{code}: {chunks:?}");
                assert!(text(&chunks).is_empty());
                assert_eq!(up.requests().len(), 1);
                assert_eq!(up.requests()[0].ws_received.len(), 2);
            }
        }
    }

    #[tokio::test]
    async fn accepted_receipt_output_tools_and_failed_snapshots_never_release_the_delivery_guard() {
        for accepted in ["receipt", "text", "tool", "snapshot", "usage", "input_usage", "top_usage", "detail_usage", "malformed_usage", "timeout"] {
            let up = MockUpstream::start().await;
            let mut script = vec![WsStep::Expect];
            script.extend(answer("one", "FIRST_COMPLETE"));
            script.push(WsStep::Expect);
            let mut failure = rejected("response.failed", "usage_limit_reached", 429);
            let tool = json!({"type":"function_call","id":"fc-accepted","call_id":"accepted","name":"write_file","arguments":"{}"});
            match accepted {
                "receipt" => script.push(created("rejected")),
                "text" => script.extend([
                    frame(json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":"partial","role":"assistant","content":[]}})),
                    frame(json!({"type":"response.content_part.added","output_index":0,"content_index":0,"part":{"type":"output_text","text":""}})),
                    frame(json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"delta":"ACCEPTED_ONCE"})),
                ]),
                "tool" => script.push(frame(json!({"type":"response.output_item.added","output_index":0,"item":tool.clone()}))),
                "snapshot" => failure["response"]["output"] = json!([tool]),
                "usage" => failure["response"]["usage"] = json!({"output_tokens":1}),
                "input_usage" => failure["response"]["usage"] = json!({"input_tokens":100,"output_tokens":0}),
                "top_usage" => failure["usage"] = json!({"total_tokens":100,"output_tokens":0}),
                "detail_usage" => failure["response"]["usage"] = json!({"input_tokens":0,"output_tokens":0,"input_tokens_details":{"cached_tokens":100}}),
                "malformed_usage" => failure["response"]["usage"] = json!({"input_tokens":"unknown","output_tokens":0}),
                "timeout" => {},
                _ => unreachable!(),
            }
            if accepted != "timeout" { script.push(frame(failure)); }
            script.push(WsStep::Hang);
            up.push(Method::GET, "/v1/responses", Reply::websocket(script));
            let mut harness = Harness::new(&up);
            assert!(errors(&harness.turn(None, json!([{"role":"user","content":"first"}])).await).is_empty());
            if accepted == "timeout" {
                harness.executor.timeouts = noli_gateway::exec::ExecutionTimeouts::uniform(Duration::from_millis(200));
            }
            let chunks = harness.turn(Some("one"), json!([{"role":"user","content":"delta"}])).await;
            assert!(if accepted == "timeout" {
                matches!(errors(&chunks).as_slice(), [GatewayError::Timeout { .. }])
            } else {
                matches!(errors(&chunks).as_slice(), [GatewayError::Upstream { class: ErrorClass::QuotaExhausted { .. }, .. }])
            }, "{accepted}: {chunks:?}");
            assert_eq!(text(&chunks), if accepted == "text" { vec!["ACCEPTED_ONCE".to_owned()] } else { vec![] });
            assert_eq!(up.requests().len(), 1, "{accepted}: accepted input never reaches B");
            assert_eq!(up.requests()[0].ws_received.len(), 2);
        }
    }
}

#[tokio::test]
async fn direct_adapter_rejects_non_api_accounts_before_any_dispatch() {
    let up = MockUpstream::start().await;
    let adapter = adapter(&up);
    for channel in [
        Channel::Subscription,
        Channel::Vertex { location: Default::default() },
        Channel::Custom { base_url: up.base_url().parse().unwrap() },
    ] {
        let mut context = ctx();
        context.account.record.channel = channel;
        assert!(adapter.capabilities(&context.account.record, "gpt-5.4").is_none());
        assert!(matches!(adapter.discover(&context.account, &CancellationToken::new()).await,
            Err(ProviderError::Unsupported(_))));
        for operation in [UpstreamOperation::Generate, UpstreamOperation::ResponsesCompact] {
            context.operation = operation;
            assert!(matches!(adapter.send(context.clone(), body(WireProtocol::OpenAiResponses,
                &json!({"model":"gpt-5.4","input":"hello","stream":false})), CancellationToken::new()).await,
                Err(ProviderError::Unsupported(_))));
        }
        context.operation = UpstreamOperation::ImageGenerations;
        context.upstream_model = "gpt-image-1".into();
        let image = noli_gateway::images::ImageRequest::from_json(
            noli_gateway::images::ImageOperation::Generations,
            br#"{"model":"gpt-image-1","prompt":"synthetic"}"#,
        ).unwrap();
        assert!(matches!(adapter.send(context, UpstreamBody::Images(image), CancellationToken::new()).await,
            Err(ProviderError::Unsupported(_))));
    }
    assert!(up.requests().is_empty());
}

#[tokio::test]
async fn api_discovery_uses_api_bearer_and_reported_models_without_client_identity() {
    let up = MockUpstream::start().await;
    let adapter = adapter(&up);
    up.push(Method::GET, "/v1/models", Reply::json(StatusCode::OK,
        &json!({"data":[{"id":"gpt-4.1"},{"id":"text-embedding-3-small"}]})));
    let mut account = ctx().account;
    account.headers.insert("openai-organization", HeaderValue::from_static("org-test"));
    account.headers.insert("x-customer-route", HeaderValue::from_static("metered-region"));
    for name in ["x-api-key", "api-key", "proxy-authorization", "originator", "version", "chatgpt-account-id", "openai-beta", "session_id", "x-codex-turn-state"] {
        account.headers.insert(name, HeaderValue::from_static("must-not-leak"));
    }
    account.headers.insert("authorization", HeaderValue::from_static("Bearer wrong"));
    account.headers.insert("cookie", HeaderValue::from_static("private=wrong"));
    let models = adapter.discover(&account, &CancellationToken::new()).await.unwrap();
    assert_eq!(models.iter().map(|model| model.id.as_str()).collect::<Vec<_>>(),
        ["gpt-4.1", "text-embedding-3-small"]);
    assert!(models[0].capabilities.as_ref().unwrap().controls.unwrap().max_tokens);
    assert!(models[1].capabilities.is_none());
    let requests = up.requests();
    let sent = &requests[0];
    assert_eq!(sent.headers["authorization"], "Bearer mock-test-credential");
    assert_eq!(sent.headers["openai-organization"], "org-test");
    assert_eq!(sent.headers["x-customer-route"], "metered-region");
    for header in ["cookie", "x-api-key", "api-key", "proxy-authorization", "originator", "version", "chatgpt-account-id", "openai-beta", "session_id", "x-codex-turn-state"] {
        assert!(!sent.headers.contains_key(header));
    }
}

#[tokio::test]
async fn api_images_preserve_payload_and_reported_usage() {
    let up = MockUpstream::start().await;
    let adapter = adapter(&up);
    up.push(Method::POST, "/v1/images/generations", Reply::json(StatusCode::OK,
        &json!({"data":[{"b64_json":"c3ludGhldGlj"}],"usage":{"input_tokens":2,"output_tokens":3}})));
    let mut context = ctx();
    context.operation = UpstreamOperation::ImageGenerations;
    context.upstream_model = "gpt-image-1".into();
    let image = noli_gateway::images::ImageRequest::from_json(
        noli_gateway::images::ImageOperation::Generations,
        br#"{"model":"gpt-image-1","prompt":"synthetic"}"#,
    ).unwrap();
    let (raw, events) = consume(adapter.send(context, UpstreamBody::Images(image), CancellationToken::new()).await.unwrap()).await;
    assert_eq!(serde_json::from_slice::<Value>(&raw).unwrap()["data"][0]["b64_json"], "c3ludGhldGlj");
    let usage = events.iter().find_map(|event| match event { StreamEvent::Usage(usage) => Some(usage), _ => None }).unwrap();
    assert_eq!(usage.input, Count::Reported(2));
    assert_eq!(usage.output, Count::Reported(3));
    assert_eq!(up.requests()[0].headers["authorization"], "Bearer mock-test-credential");
}
