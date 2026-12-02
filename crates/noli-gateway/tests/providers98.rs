#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[allow(dead_code)]
mod support;
use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, Method, StatusCode};
use noli_gateway::provider::{
    kimi::KimiAdapter,
    openai_compat::{CompatibleModel, OpenAiCompatibleAdapter},
    xai::XaiAdapter,
};
use noli_gateway::{
    accounts::{AccountRecord, AccountState, SecretSyncScope},
    auth::{AccessGrant, AuthHeader, SecretRef},
    canonical::*,
    ids::*,
    provider::*,
};
use serde_json::{Value, json};
use support::mock_upstream::{MockUpstream, Reply};
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

fn context(family: ProviderFamily, channel: Channel, stream: bool) -> AttemptCtx {
    let id = AccountId::new("fixture-account");
    let access = AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Bearer("fixture-credential".to_owned().into()),
    expires_ms: None,  };
    AttemptCtx { request: RequestId::generate(),
    attempt: AttemptId::generate(),
    operation: UpstreamOperation::Generate,
    caller: None,
    account: AccountCtx {
        record: AccountRecord {
            id: id.clone(),
            secret: SecretRef::for_account(&id),
            family,
            channel,
            label: "Fixture".into(),
            plan: None,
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
    upstream_model: model(family).into(),
    proxy: None,
    extra_headers: HeaderMap::new(), timeouts: { let deadline = Instant::now() + Duration::from_secs(10); noli_gateway::provider::AttemptTimeouts { first_event: deadline, total: Some(deadline) } }, progress: Default::default(), stream,
    native_tools: NativeToolPolicy::default(),
    client_frames: None,
    session: None,
    native: None,
    input_accepted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), }
}
fn model(family: ProviderFamily) -> &'static str {
    match family {
        ProviderFamily::Xai => "grok-4.7",
        ProviderFamily::Kimi => "k3",
        _ => "explicit-model",
    }
}
fn configured_model() -> CompatibleModel {
    CompatibleModel {
        id: "explicit-model".into(),
        protocol: WireProtocol::OpenAiChat,
        capabilities: ModelCapabilities {
            tools: true,
            parallel_tools: true,
            prompt_cache: true,
            context_window: Some(32_768),
            max_output_tokens: Some(4096),
            controls: Some(ModelControls {
                max_tokens: true,
                temperature: true,
                top_p: true,
                stop: true,
                service_tier: false,
            }),
            ..Default::default()
        },
    }
}
fn adapter(family: ProviderFamily, up: &MockUpstream) -> Box<dyn ProviderAdapter> {
    let api: url::Url = format!("{}/v1/", up.base_url()).parse().unwrap();
    match family {
        ProviderFamily::Xai => Box::new(XaiAdapter::with_base_url(api).unwrap()),
        ProviderFamily::Kimi => Box::new(KimiAdapter::with_base_url(api).unwrap()),
        _ => {
            let mut adapter = OpenAiCompatibleAdapter::new().unwrap();
            adapter.set_models(api, vec![configured_model()]).unwrap();
            Box::new(adapter)
        }
    }
}
fn channel(family: ProviderFamily, up: &MockUpstream) -> Channel {
    match family {
        ProviderFamily::OpenAiCompatible => Channel::Custom {
            base_url: format!("{}/v1/", up.base_url()).parse().unwrap(),
        },
        _ => Channel::ApiKey { workspace_id: None },
    }
}
fn body(protocol: WireProtocol, model: &str, stream: bool, tools: bool) -> UpstreamBody {
    let value = if protocol == WireProtocol::OpenAiChat {
        json!({"model":model,"messages":[{"role":"user","content":"Use echo"}],"stream":stream})
    } else if protocol == WireProtocol::AnthropicMessages {
        json!({"model":model,"max_tokens":1024,"messages":[{"role":"user","content":"Use echo"}],"stream":stream})
    } else {
        json!({"model":model,"input":"Use echo","stream":stream})
    };
    let mut request =
        noli_gateway::protocol::parse_request(protocol, value.to_string().as_bytes(), None)
            .unwrap();
    if tools {
        request.tools.push(ToolDef::Function {
            name: "echo".into(),
            description: Some("Return text".into()),
            parameters: RawJson::from_value(
                &json!({"type":"object","properties":{"text":{"type":"string"}}}),
            )
            .unwrap(),
            strict: None,
        });
    }
    UpstreamBody::Canonical(request)
}
fn raw(protocol: WireProtocol, value: Value) -> UpstreamBody {
    UpstreamBody::Passthrough {
        protocol,
        bytes: Bytes::from(value.to_string()),
        rewrite: PassthroughRewrite::default(),
    }
}
async fn events(mut response: UpstreamResponse) -> (Vec<StreamEvent>, Vec<u8>) {
    let mut events = Vec::new();
    let mut raw = Vec::new();
    while let Some(chunk) = response.body.next().await {
        let chunk = chunk.unwrap();
        events.extend(chunk.events);
        raw.extend_from_slice(&chunk.raw);
    }
    (events, raw)
}
fn response(protocol: WireProtocol, model: &str, tool: bool) -> Value {
    if protocol == WireProtocol::OpenAiChat {
        json!({"id":"reply","model":model,"choices":[{"index":0,"message": if tool { json!({"role":"assistant","content":null,"tool_calls":[{"id":"call1","type":"function","function":{"name":"echo","arguments":"{\"text\":\"ok\"}"}}]}) } else { json!({"role":"assistant","content":"ok"}) },"finish_reason":if tool {"tool_calls"}else{"stop"}}],"usage":{"prompt_tokens":7,"completion_tokens":3}})
    } else {
        json!({"id":"reply","object":"response","model":model,"status":"completed","output": if tool {json!([{"type":"function_call","id":"item1","call_id":"call1","name":"echo","arguments":"{\"text\":\"ok\"}"}])} else {json!([{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ok"}]}])},"usage":{"input_tokens":7,"output_tokens":3}})
    }
}
fn sse(protocol: WireProtocol, model: &str, tool: bool) -> Bytes {
    let values = if protocol == WireProtocol::OpenAiChat {
        vec![
            json!({"id":"reply","model":model,"choices":[{"index":0,"delta":if tool {json!({"tool_calls":[{"index":0,"id":"call1","type":"function","function":{"name":"echo","arguments":"{\"text\":\"ok\"}"}}]})}else{json!({"content":"ok"})}}]}),
            json!({"id":"reply","model":model,"choices":[{"index":0,"delta":{},"finish_reason":if tool{"tool_calls"}else{"stop"}}],"usage":{"prompt_tokens":7,"completion_tokens":3}}),
        ]
    } else {
        let mut values =
            vec![json!({"type":"response.created","response":{"id":"reply","model":model}})];
        if tool {
            values.extend([json!({"type":"response.output_item.added","output_index":0,"item":{"id":"item1","type":"function_call","call_id":"call1","name":"echo","arguments":""}}),json!({"type":"response.function_call_arguments.delta","output_index":0,"delta":"{\"text\":\"ok\"}"}),json!({"type":"response.function_call_arguments.done","output_index":0})]);
        } else {
            values.push(json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"delta":"ok"}));
        }
        values.push(json!({"type":"response.completed","response":{"id":"reply","model":model,"status":"completed","usage":{"input_tokens":7,"output_tokens":3}}}));
        values
    };
    let mut out = values
        .into_iter()
        .map(|value| format!("data: {value}\r\n\r\n"))
        .collect::<String>();
    if protocol == WireProtocol::OpenAiChat {
        out.push_str("data: [DONE]\r\n\r\n");
    }
    Bytes::from(out)
}
async fn http_family(family: ProviderFamily) {
    let up = MockUpstream::start().await;
    let adapter = adapter(family, &up);
    let ctx = context(family, channel(family, &up), false);
    let protocol = adapter.native_protocol(&ctx.account.record.channel, model(family));
    let path = if protocol == WireProtocol::OpenAiChat {
        "/v1/chat/completions"
    } else {
        "/v1/responses"
    };
    up.repeat(
        Method::GET,
        "/v1/models",
        Reply::json(
            StatusCode::OK,
            &json!({"data":[{"id":model(family),"capabilities":{"audio_in":true}}]}),
        ),
    );
    let discovered = adapter
        .discover(&ctx.account, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(discovered.len(), 1);
    assert!(!discovered[0].capabilities.as_ref().unwrap().audio_in);
    for streaming in [false, true] {
        let mut ctx = ctx.clone();
        ctx.stream = streaming;
        let reply = if streaming {
            Reply::chunked(
                "text/event-stream",
                sse(protocol, model(family), true)
                    .chunks(1)
                    .map(Bytes::copy_from_slice),
            )
        } else {
            Reply::json(StatusCode::OK, &response(protocol, model(family), true))
        };
        up.push(Method::POST, path, reply);
        let (events, _) = events(
            adapter
                .send(
                    ctx,
                    body(protocol, model(family), streaming, true),
                    CancellationToken::new(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, StreamEvent::Stop(_)))
                .count(),
            1
        );
        assert!(events.iter().any(|event| {
            match event {
                StreamEvent::ToolCallStart { name, .. }
                | StreamEvent::ContentBlock {
                    content: ContentPart::ToolCall { name, .. },
                    ..
                } => name == "echo",
                StreamEvent::ContentBlock {
                    content: ContentPart::ProviderNative { raw, .. },
                    ..
                } => raw.parse::<Value>().is_ok_and(|v| {
                    v["type"] == "function_call" && v["name"] == "echo" && v["id"] == "item1"
                }),
                _ => false,
            }
        }));
        assert!(events.iter().any(|e|matches!(e,StreamEvent::Usage(u) if u.input==Count::Reported(7)&&u.output==Count::Reported(3))));
    }
    for (status, payload, expected) in [
        (
            401,
            json!({"error":{"code":"token_expired"}}),
            ErrorClass::AuthExpired,
        ),
        (
            429,
            json!({"error":{"code":"insufficient_quota"}}),
            ErrorClass::QuotaExhausted {
                scope: QuotaScope::Credential,
                resets_ms: None,
            },
        ),
        (503, json!({}), ErrorClass::Overloaded),
    ] {
        up.push(
            Method::POST,
            path,
            Reply::json(StatusCode::from_u16(status).unwrap(), &payload).header("retry-after", "2"),
        );
        let error = adapter
            .send(
                ctx.clone(),
                body(protocol, model(family), false, false),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error,
            ProviderError::Upstream {
                class: expected,
                status,
                retry_after_ms: Some(2000),
                diagnostic: None,
            }
        );
    }
    up.push(Method::POST, path, Reply::hang());
    let cancel = CancellationToken::new();
    let future = adapter.send(
        ctx.clone(),
        body(protocol, model(family), false, false),
        cancel.clone(),
    );
    tokio::pin!(future);
    tokio::select! { result=&mut future => panic!("unexpected {result:?}"), _=tokio::time::sleep(Duration::from_millis(25))=>cancel.cancel() }
    assert!(matches!(future.await, Err(ProviderError::Cancelled)));
    let mut headers = HeaderMap::new();
    headers.insert("x-ratelimit-limit-tokens", "100".parse().unwrap());
    headers.insert("x-ratelimit-remaining-tokens", "25".parse().unwrap());
    assert_eq!(
        adapter.observe_quota(&headers, 100).unwrap().windows[0].used_bp,
        Some(7500)
    );
    assert!(adapter.observe_quota(&HeaderMap::new(), 100).is_none());
}
#[tokio::test]
async fn xai_generation_streaming_errors_quota_cancellation() {
    http_family(ProviderFamily::Xai).await;
}
#[tokio::test]
async fn kimi_generation_streaming_errors_quota_cancellation() {
    http_family(ProviderFamily::Kimi).await;
}
#[tokio::test]
async fn compatible_generation_streaming_errors_quota_cancellation() {
    http_family(ProviderFamily::OpenAiCompatible).await;
}

#[tokio::test]
async fn search_policy_preserves_payload_and_matches_audit_decision() {
    let up = MockUpstream::start().await;
    let adapter = adapter(ProviderFamily::Xai, &up);
    up.repeat(
        Method::POST,
        "/v1/responses",
        Reply::json(
            StatusCode::OK,
            &response(WireProtocol::OpenAiResponses, "grok-4.7", false),
        ),
    );
    let value = json!({"model":"grok-4.7","input":"hi","stream":false,"vendor":{"untouched":7}});
    for enabled in [false, true] {
        let mut ctx = context(ProviderFamily::Xai, Channel::ApiKey { workspace_id: None }, false);
        ctx.native_tools.x_search = enabled;
        let request = raw(WireProtocol::OpenAiResponses, value.clone());
        let injected = xai::injected_tools(ctx.native_tools, &request).unwrap();
        assert_eq!(
            injected,
            if enabled {
                vec![NativeTool::XSearch]
            } else {
                vec![]
            }
        );
        events(
            adapter
                .send(ctx, request, CancellationToken::new())
                .await
                .unwrap(),
        )
        .await;
        let requests = up.requests();
        let sent: Value = serde_json::from_slice(&requests.last().unwrap().body).unwrap();
        assert_eq!(sent["vendor"], value["vendor"]);
        assert_eq!(sent["tools"].is_array(), enabled);
    }
    let client = raw(
        WireProtocol::OpenAiResponses,
        json!({"model":"grok-4.7","input":"hi","tools":[{"type":"x_search"}]}),
    );
    assert!(xai::injected_tools(NativeToolPolicy::default(), &client).is_err());
    assert!(
        xai::injected_tools(NativeToolPolicy { x_search: true }, &client)
            .unwrap()
            .is_empty()
    );
    let forced = raw(
        WireProtocol::OpenAiResponses,
        json!({"model":"grok-4.7","input":"hi","tool_choice":{"type":"function","name":"echo"}}),
    );
    assert!(
        xai::injected_tools(NativeToolPolicy { x_search: true }, &forced)
            .unwrap()
            .is_empty()
    );
}
#[tokio::test]
async fn compatible_explicit_vision_profiles_send_chat_and_responses() {
    for protocol in [WireProtocol::OpenAiChat, WireProtocol::OpenAiResponses] {
        let up = MockUpstream::start().await;
        let base: url::Url = format!("{}/v1/", up.base_url()).parse().unwrap();
        let mut adapter = OpenAiCompatibleAdapter::new().unwrap();
        let mut profile = configured_model();
        profile.protocol = protocol;
        profile.capabilities.image_in = true;
        let caps = profile.capabilities.clone();
        adapter.set_models(base.clone(), vec![profile]).unwrap();
        let ctx = context(ProviderFamily::OpenAiCompatible, Channel::Custom { base_url: base }, false);
        let raw = Bytes::from_static(br#"{"model":"explicit-model","parallel_tool_calls":true,"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,aGVsbG8="}}]}]}"#);
        let translated = noli_gateway::translate::translate_request(WireProtocol::OpenAiChat, protocol, raw, None, &caps).unwrap();
        let request = noli_gateway::protocol::parse_request(protocol, &translated, None).unwrap();
        let path = if protocol == WireProtocol::OpenAiChat { "/v1/chat/completions" } else { "/v1/responses" };
        up.push(Method::POST, path, Reply::json(StatusCode::OK, &response(protocol, "explicit-model", false)));
        events(adapter.send(ctx, UpstreamBody::Canonical(request), CancellationToken::new()).await.unwrap()).await;
        let requests = up.requests();
        let sent: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(sent["parallel_tool_calls"], true);
        let image = if protocol == WireProtocol::OpenAiChat { &sent["messages"][0]["content"][0]["image_url"]["url"] } else { &sent["input"][0]["content"][0]["image_url"] };
        assert_eq!(image, "data:image/png;base64,aGVsbG8=");
    }
}
#[tokio::test]
async fn compatible_profiles_override_defaults_and_headers_remain_machine_only() {
    let up = MockUpstream::start().await;
    let base: url::Url = format!("{}/v1/", up.base_url()).parse().unwrap();
    let mut adapter = OpenAiCompatibleAdapter::new().unwrap();
    let mut ctx = context(
        ProviderFamily::OpenAiCompatible,
        Channel::Custom {
            base_url: base.clone(),
        },
        false,
    );
    let request = body(WireProtocol::OpenAiChat, "explicit-model", false, true);
    assert_eq!(
        adapter.capabilities(&ctx.account.record, "explicit-model"),
        Some(noli_gateway::provider::openai_compat::default_capabilities())
    );
    adapter.set_models(base, vec![configured_model()]).unwrap();
    ctx.account
        .headers
        .insert("x-machine-only", "trusted".parse().unwrap());
    ctx.extra_headers
        .insert("x-machine-only", "untrusted".parse().unwrap());
    ctx.extra_headers
        .insert("x-request-secret", "private".parse().unwrap());
    let UpstreamBody::Canonical(mut request) = request else {
        unreachable!()
    };
    request.cache.prompt_cache_key = Some("session-cache".into());
    up.push(
        Method::POST,
        "/v1/chat/completions",
        Reply::json(
            StatusCode::OK,
            &response(WireProtocol::OpenAiChat, "explicit-model", false),
        ),
    );
    events(
        adapter
            .send(
                ctx,
                UpstreamBody::Canonical(request),
                CancellationToken::new(),
            )
            .await
            .unwrap(),
    )
    .await;
    let requests = up.requests();
    assert_eq!(requests[0].headers["x-machine-only"], "trusted");
    assert!(!requests[0].headers.contains_key("x-request-secret"));
    assert_eq!(
        serde_json::from_slice::<Value>(&requests[0].body).unwrap()["prompt_cache_key"],
        "session-cache"
    );
}
#[tokio::test]
async fn subscriptions_are_rejected_without_dispatch() {
    for family in [ProviderFamily::Xai, ProviderFamily::Kimi, ProviderFamily::OpenAiCompatible] {
        let up = MockUpstream::start().await;
        let adapter = adapter(family, &up);
        let ctx = context(family, Channel::Subscription, false);
        let protocol = adapter.native_protocol(&Channel::Subscription, model(family));
        assert!(adapter.capabilities(&ctx.account.record, model(family)).is_none());
        assert!(matches!(adapter.discover(&ctx.account, &CancellationToken::new()).await, Err(ProviderError::Unsupported(_))));
        assert!(matches!(adapter.send(ctx, body(protocol, model(family), false, false), CancellationToken::new()).await, Err(ProviderError::Unsupported(_))));
        assert!(up.requests().is_empty());
        up.shutdown().await;
    }
}

#[tokio::test]
async fn kimi_plan_keys_are_not_repointed_at_metered_moonshot() {
    let up = MockUpstream::start().await;
    let adapter = adapter(ProviderFamily::Kimi, &up);
    let mut ctx = context(ProviderFamily::Kimi, Channel::ApiKey { workspace_id: None }, false);
    ctx.access.header = AuthHeader::Bearer("sk-kimi-plan-key".to_owned().into());
    ctx.account.access = ctx.access.clone();
    assert!(matches!(adapter.discover(&ctx.account, &CancellationToken::new()).await, Err(ProviderError::Unsupported(_))));
    assert!(matches!(adapter.send(ctx, body(WireProtocol::OpenAiChat, "k3", false, false), CancellationToken::new()).await, Err(ProviderError::Unsupported(_))));
    assert!(up.requests().is_empty());
    up.shutdown().await;
}
#[tokio::test]
async fn streamed_errors_never_leak_partial_private_bodies_and_buffered_cancellation_wins() {
    for family in [
        ProviderFamily::Xai,
        ProviderFamily::Kimi,
        ProviderFamily::OpenAiCompatible,
    ] {
        let up = MockUpstream::start().await;
        let adapter = adapter(family, &up);
        let mut ctx = context(family, channel(family, &up), true);
        let protocol = adapter.native_protocol(&ctx.account.record.channel, model(family));
        let path = if protocol == WireProtocol::OpenAiChat {
            "/v1/chat/completions"
        } else {
            "/v1/responses"
        };
        let error=Bytes::from_static(b"data: {\"type\":\"error\",\"status\":401,\"error\":{\"code\":\"token_expired\",\"message\":\"PRIVATE-CANARY\"}}\r\n\r\n");
        up.push(
            Method::POST,
            path,
            Reply::chunked(
                "text/event-stream",
                error.chunks(1).map(Bytes::copy_from_slice),
            ),
        );
        let (ev, raw) = events(
            adapter
                .send(
                    ctx.clone(),
                    body(protocol, model(family), true, false),
                    CancellationToken::new(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert!(matches!(
            ev.as_slice(),
            [StreamEvent::Error(GatewayError::Upstream {
                class: ErrorClass::AuthExpired,
                ..
            })]
        ));
        assert!(!String::from_utf8_lossy(&raw).contains("PRIVATE-CANARY"));
        up.push(
            Method::POST,
            path,
            Reply::chunked("text/event-stream", [sse(protocol, model(family), false)]),
        );
        ctx.timeouts = { let deadline = Instant::now() + Duration::from_secs(5); noli_gateway::provider::AttemptTimeouts { first_event: deadline, total: Some(deadline) } };
        let cancel = CancellationToken::new();
        let mut reply = adapter
            .send(
                ctx,
                body(protocol, model(family), true, false),
                cancel.clone(),
            )
            .await
            .unwrap();
        reply.body.next().await.unwrap().unwrap();
        cancel.cancel();
        assert_eq!(
            reply.body.next().await.unwrap().unwrap_err(),
            ProviderError::Cancelled
        );
        assert!(reply.body.next().await.is_none());
    }
}

#[test]
fn compatible_profiles_deserialize_only_explicit_claims() {
    let profile = json!([{"base_url":"https://compat.example/v1/", "models":[{"id":"explicit-model", "protocol":"open_ai_chat", "capabilities":configured_model().capabilities}]}]);
    let adapter = OpenAiCompatibleAdapter::from_config(profile.to_string().as_bytes()).unwrap();
    let ctx = context(
        ProviderFamily::OpenAiCompatible,
        Channel::Custom {
            base_url: "https://compat.example/v1/".parse().unwrap(),
        },
        false,
    );
    assert_eq!(
        adapter.capabilities(&ctx.account.record, "explicit-model"),
        Some(configured_model().capabilities)
    );
    assert_eq!(
        adapter.capabilities(&ctx.account.record, "unknown-model"),
        Some(noli_gateway::provider::openai_compat::default_capabilities())
    );
    assert!(OpenAiCompatibleAdapter::from_config(br#"[{"base_url":"https://compat.example/v1/","models":[{"id":"unknown","protocol":"open_ai_chat"}]}]"#).is_err());
}


#[tokio::test]
async fn kimi_native_thinking_preserves_vendor_payload_and_xai_ignores_configuration_frames() {
    let up = MockUpstream::start().await;
    let kimi = adapter(ProviderFamily::Kimi, &up);
    up.push(
        Method::POST,
        "/v1/chat/completions",
        Reply::json(
            StatusCode::OK,
            &response(WireProtocol::OpenAiChat, "k3", false),
        ),
    );
    let bytes=Bytes::from_static(br#"{ "model":"k3", "stream":false, "messages":[{"role":"user","content":"hi"}], "reasoning_effort":"high", "vendor" : { "untouched" : 7 } }"#);
    events(
        kimi.send(
            context(ProviderFamily::Kimi, Channel::ApiKey { workspace_id: None }, false),
            UpstreamBody::Passthrough {
                protocol: WireProtocol::OpenAiChat,
                bytes,
                rewrite: Default::default(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap(),
    )
    .await;
    let requests = up.requests();
    let sent = &requests[0].body;
    let value: Value = serde_json::from_slice(sent).unwrap();
    assert_eq!(value["thinking"], json!({"type":"enabled","effort":"high"}));
    assert!(value.get("reasoning_effort").is_none());
    assert!(
        std::str::from_utf8(sent)
            .unwrap()
            .contains("\"vendor\" : { \"untouched\" : 7 }")
    );
    let xai = adapter(ProviderFamily::Xai, &up);
    let mut bytes = b"data: {\"type\":\"configuration_update\",\"configuration\":{}}\n\n".to_vec();
    bytes.extend_from_slice(&sse(WireProtocol::OpenAiResponses, "grok-4.7", false));
    up.push(
        Method::POST,
        "/v1/responses",
        Reply::chunked("text/event-stream", [Bytes::from(bytes)]),
    );
    let (events, _) = events(
        xai.send(
            context(ProviderFamily::Xai, Channel::ApiKey { workspace_id: None }, true),
            body(WireProtocol::OpenAiResponses, "grok-4.7", true, false),
            CancellationToken::new(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, StreamEvent::Error(_)))
    );
    assert_eq!(events.iter().filter(|event| event.is_terminal()).count(), 1);
}


#[tokio::test]
async fn review_statusless_rate_limits_are_retryable_throttles() {
    for family in [
        ProviderFamily::Xai,
        ProviderFamily::Kimi,
        ProviderFamily::OpenAiCompatible,
    ] {
        let up = MockUpstream::start().await;
        let adapter = adapter(family, &up);
        let ctx = context(family, channel(family, &up), true);
        let protocol = adapter.native_protocol(&ctx.account.record.channel, model(family));
        let path = if protocol == WireProtocol::OpenAiChat {
            "/v1/chat/completions"
        } else {
            "/v1/responses"
        };
        for payload in [
            json!({"type":"error","error":{"code":"rate_limit_exceeded"}}),
            json!({"type":"error","error":{"type":"rate_limit_error"}}),
            json!({"type":"response.failed","response":{"error":{"code":"rate_limit_exceeded"}}}),
        ] {
            up.push(
                Method::POST,
                path,
                Reply::chunked(
                    "text/event-stream",
                    [Bytes::from(format!("data: {payload}\n\n"))],
                ),
            );
            let (events, _) = events(
                adapter
                    .send(
                        ctx.clone(),
                        body(protocol, model(family), true, false),
                        CancellationToken::new(),
                    )
                    .await
                    .unwrap(),
            )
            .await;
            assert!(matches!(
                events.as_slice(),
                [StreamEvent::Error(GatewayError::Upstream {
                    class: ErrorClass::RateLimited,
                    status: 429,
                    ..
                })]
            ));
        }
    }
}

#[tokio::test]
async fn review_statusless_errors_share_openai_code_then_type_inference() {
    for family in [
        ProviderFamily::Xai,
        ProviderFamily::Kimi,
        ProviderFamily::OpenAiCompatible,
    ] {
        let up = MockUpstream::start().await;
        let adapter = adapter(family, &up);
        let ctx = context(family, channel(family, &up), true);
        let protocol = adapter.native_protocol(&ctx.account.record.channel, model(family));
        let path = if protocol == WireProtocol::OpenAiChat {
            "/v1/chat/completions"
        } else {
            "/v1/responses"
        };
        for nested in [false, true] {
            for (code, kind, explicit, class, status) in [
                (
                    "invalid_value",
                    "invalid_request_error",
                    None,
                    ErrorClass::InvalidRequest,
                    400,
                ),
                (
                    "future_code",
                    "authentication_error",
                    None,
                    ErrorClass::AuthExpired,
                    401,
                ),
                (
                    "future_code",
                    "permission_error",
                    None,
                    ErrorClass::Forbidden,
                    403,
                ),
                (
                    "future_code",
                    "not_found_error",
                    None,
                    ErrorClass::NotFound,
                    404,
                ),
                (
                    "future_code",
                    "rate_limit_error",
                    None,
                    ErrorClass::RateLimited,
                    429,
                ),
                (
                    "future_code",
                    "server_error",
                    None,
                    ErrorClass::Transient,
                    500,
                ),
                (
                    "future_code",
                    "overloaded_error",
                    None,
                    ErrorClass::Overloaded,
                    503,
                ),
                (
                    "token_expired",
                    "invalid_request_error",
                    None,
                    ErrorClass::AuthExpired,
                    401,
                ),
                (
                    "invalid_api_key",
                    "invalid_request_error",
                    None,
                    ErrorClass::AuthRevoked,
                    401,
                ),
                (
                    "future_code",
                    "future_type",
                    None,
                    ErrorClass::Transient,
                    502,
                ),
                (
                    "invalid_value",
                    "invalid_request_error",
                    Some(403),
                    ErrorClass::Forbidden,
                    403,
                ),
            ] {
                let mut error =
                    json!({"error":{"code":code,"type":kind,"message":"private error detail"}});
                if let Some(status) = explicit {
                    error["status_code"] = json!(status);
                }
                let payload = if nested {
                    json!({"type":"response.failed","response":error})
                } else {
                    error["type"] = json!("error");
                    error
                };
                up.push(
                    Method::POST,
                    path,
                    Reply::chunked(
                        "text/event-stream",
                        [Bytes::from(format!("data: {payload}\n\n"))],
                    ),
                );
                let (events, _) = events(
                    adapter
                        .send(
                            ctx.clone(),
                            body(protocol, model(family), true, false),
                            CancellationToken::new(),
                        )
                        .await
                        .unwrap(),
                )
                .await;
                assert_eq!(
                    events,
                    vec![StreamEvent::Error(GatewayError::Upstream {
                        class,
                        status,
                        retry_after_ms: None,
                        diagnostic: None,
                    })],
                    "{family:?}: {payload}"
                );
                assert!(!format!("{events:?}").contains("private error detail"));
            }
        }
    }
}

#[test]
fn kimi_model_access_denial_is_not_an_expired_token() {
    let adapter = KimiAdapter::new().unwrap();
    for message in [
        "Account does not have access to this model",
    ] {
        let payload = json!({"error":{"message":message}});
        assert_eq!(
            adapter.classify(401, &HeaderMap::new(), payload.to_string().as_bytes()),
            ErrorClass::Forbidden
        );
    }
    assert_eq!(
        adapter.classify(
            401,
            &HeaderMap::new(),
            br#"{"error":{"message":"token expired"}}"#
        ),
        ErrorClass::AuthExpired
    );
}

#[tokio::test]
async fn every_shipped_model_has_catalog_controls_and_exact_effort_mapping() {
    use noli_gateway::{
        accounts::AccountStore, caller::TokenScope, catalog::CatalogStore,
        ledger::store::GatewayStore, translate::effort::EffortEncoding,
    };
    use std::sync::Arc;
    let families: &[(ProviderFamily, &[&str])] = &[
        (
            ProviderFamily::Xai,
            &[
                "grok-4.7",
                "grok-4.7-build-fast",
                "grok-4.6",
                "grok-4.5",
                "grok-4.3",
                "grok-build-0.1",
                "grok-4.20-0309-reasoning",
                "grok-4.20-0309-non-reasoning",
                "grok-3-mini",
                "grok-3-mini-fast",
            ],
        ),
        (
            ProviderFamily::Kimi,
            &[
                "kimi-k2",
                "k2",
                "kimi-k2-thinking",
                "k2-thinking",
                "kimi-k2.5",
                "k2.5",
                "kimi-k2.6",
                "k2.6",
                "kimi-k2.7-code",
                "k2.7-code",
                "kimi-k2.7-code-highspeed",
                "k2.7-code-highspeed",
                "kimi-k3",
                "k3",
                "kimi-k2.8",
                "k2.8",
                "kimi-k2.8-code",
                "k2.8-code",
                "kimi-k3-256k",
                "k3-256k",
                "moonshot-v1-8k",
                "moonshot-v1-32k",
                "moonshot-v1-128k",
            ],
        ),
        (ProviderFamily::OpenAiCompatible, &["explicit-model"]),
    ];
    for &(family, models) in families {
        let up = MockUpstream::start().await;
        let adapter: Arc<dyn ProviderAdapter> = Arc::from(adapter(family, &up));
        let channels = [channel(family, &up)];
        for channel in channels {
            let account = context(family, channel, false).account.record;
            let dir = tempfile::tempdir().unwrap();
            let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
            store.upsert(account.clone()).unwrap();
            let catalog = CatalogStore::new(store.clone());
            catalog.register(adapter.clone()).unwrap();
            let mut discovered = Vec::new();
            for &model in models {
                let caps = adapter.capabilities(&account, model).unwrap();
                assert!(caps.controls.is_some(), "{family:?}/{model}");
                if caps.reasoning {
                    let mapping = caps.effort_mapping.as_ref().unwrap();
                    assert!(
                        mapping.budget_range.is_none(),
                        "no #98 provider declares a native token budget"
                    );
                    assert_eq!(mapping.levels.len(), caps.efforts.len());
                    for effort in &caps.efforts {
                        assert_eq!(
                            mapping.levels.get(effort),
                            Some(&EffortEncoding::Level(*effort))
                        );
                    }
                } else {
                    assert!(caps.effort_mapping.is_none());
                    assert!(caps.efforts.is_empty());
                }
                discovered.push(DiscoveredModel {
                    id: model.into(),
                    display_name: None,
                    capabilities: Some(caps),
                });
            }
            store
                .save_catalog_snapshot(&account.id, 1000, Some(discovered))
                .unwrap();
            let snapshot = catalog.snapshot(1001).unwrap();
            let scope = TokenScope {
                models: None,
                budget_usd_micros: None,
                expires_ms: 2000,
            };
            let projection = snapshot.projection(&scope, 1001).unwrap();
            assert!(projection.unavailable.is_empty(), "{family:?}");
            for &model in models {
                let resolved = &snapshot.resolve(model, &scope, 1001).unwrap()[0];
                assert!(resolved.available());
                let UpstreamBody::Canonical(request) = body(resolved.protocol, model, false, false)
                else {
                    unreachable!()
                };
                let native =
                    noli_gateway::protocol::emit_request(resolved.protocol, &request).unwrap();
                resolved
                    .translate_request(resolved.protocol, native, None)
                    .unwrap();
                for effort in &resolved.capabilities.efforts {
                    let mut request = request.clone();
                    request.reasoning = Some(ReasoningConfig {
                        effort: Some(*effort),
                        ..Default::default()
                    });
                    let chat =
                        noli_gateway::protocol::emit_request(WireProtocol::OpenAiChat, &request)
                            .unwrap();
                    let translated = resolved
                        .translate_request(WireProtocol::OpenAiChat, chat, None)
                        .unwrap();
                    let parsed =
                        noli_gateway::protocol::parse_request(resolved.protocol, &translated, None)
                            .unwrap();
                    assert_eq!(parsed.reasoning.unwrap().effort, Some(*effort));
                }
            }
        }
    }
}

#[test]
fn compatible_config_rejects_missing_catalog_declarations() {
    for missing in ["controls", "effort_mapping"] {
        let mut caps = serde_json::to_value(configured_model().capabilities).unwrap();
        caps["reasoning"] = json!(true);
        caps.as_object_mut().unwrap().remove(missing);
        let profile = json!([{"base_url":"https://compat.example/v1/","models":[{"id":"explicit-model","protocol":"open_ai_chat","capabilities":caps}]}]);
        assert!(OpenAiCompatibleAdapter::from_config(profile.to_string().as_bytes()).is_err());
    }
}

#[tokio::test]
async fn local_context_errors_keep_overflow_classification_without_leaking_messages() {
    let up = MockUpstream::start().await;
    let adapter = OpenAiCompatibleAdapter::new().unwrap();
    let ctx = context(
        ProviderFamily::OpenAiCompatible,
        channel(ProviderFamily::OpenAiCompatible, &up),
        false,
    );
    for error in [
        json!({"error":{"code":400,"type":"exceed_context_size_error","message":"private detail"}}),
        json!({"error":{"message":"This model's maximum context length is 8192 tokens"}}),
        json!({"error":{"message":"request (9000 tokens) exceeds the available context size (8192 tokens)"}}),
        json!({"error":"Trying to keep the first 9000 tokens when context length is only 8192"}),
        json!({"error":"input length exceeds maximum context length"}),
        json!({"error":{"type":"invalid_request_error","message":"The prompt is too long for this context window"}}),
        json!({"error":{"type":"BadRequestError","message":"This model's maximum context length is 8192 tokens. However, you requested 9000 tokens"}}),
        json!({"error":{"message":"Requested tokens exceed n_ctx"}}),
        json!({"error":{"code":"context_length_exceeded"}}),
    ] {
        up.push(
            Method::POST,
            "/v1/chat/completions",
            Reply::json(StatusCode::BAD_REQUEST, &error),
        );
        assert!(matches!(
            adapter
                .send(
                    ctx.clone(),
                    body(WireProtocol::OpenAiChat, "explicit-model", false, false),
                    CancellationToken::new()
                )
                .await,
            Err(ProviderError::Upstream {
                class: ErrorClass::ContextTooLong,
                ..
            })
        ));
    }
    up.push(
        Method::POST,
        "/v1/chat/completions",
        Reply::json(
            StatusCode::BAD_REQUEST,
            &json!({"error":{"message":"Invalid tool schema"}}),
        ),
    );
    assert!(matches!(
        adapter
            .send(
                ctx,
                body(WireProtocol::OpenAiChat, "explicit-model", false, false),
                CancellationToken::new()
            )
            .await,
        Err(ProviderError::Upstream {
            class: ErrorClass::InvalidRequest,
            ..
        })
    ));
}
