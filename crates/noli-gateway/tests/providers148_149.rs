#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[allow(dead_code)]
mod support;
use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, Method, StatusCode};
use noli_gateway::{
    accounts::{AccountRecord, AccountState, SecretSyncScope},
    auth::{AccessGrant, AuthHeader, SecretRef},
    canonical::*,
    ids::*,
    provider::{opencode::OpenCodeAdapter, *},
};
use serde_json::json;
use support::mock_upstream::{MockUpstream, Reply, SseEvent};
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

fn ctx(family: ProviderFamily, model: &str, stream: bool) -> AttemptCtx {
    let id = AccountId::new("test-provider");
    let access = AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Bearer("fixture-key".to_owned().into()),
    expires_ms: None,  };
    AttemptCtx { request: RequestId::generate(),
    attempt: AttemptId::generate(),
    operation: UpstreamOperation::Generate,
    caller: None,
    account: AccountCtx {
        record: AccountRecord {
            id: id.clone(),
            family,
            channel: Channel::ApiKey { workspace_id: None },
            label: "Fixture".into(),
            plan: None,
            secret: SecretRef::for_account(&id),
            state: AccountState::Ready,
            origin: MachineId::new("test"),
            sync: SecretSyncScope::Fleet,
            created_ms: 0,
            updated_ms: 0,
        },
        access: access.clone(),
        proxy: None,
        headers: HeaderMap::new(),
    },
    access,
    upstream_model: model.into(),
    proxy: None,
    extra_headers: HeaderMap::new(), timeouts: { let deadline = Instant::now() + Duration::from_secs(10); noli_gateway::provider::AttemptTimeouts { first_event: deadline, total: Some(deadline) } }, progress: Default::default(), stream,
    native_tools: Default::default(),
    client_frames: None,
    session: None,
    native: None,
    input_accepted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), }
}
fn request(model: &str) -> CanonicalRequest {
    noli_gateway::protocol::parse_request(WireProtocol::OpenAiChat, json!({"model":model,"stream":true,"messages":[{"role":"system","content":"Keep the caller's instructions."},{"role":"user","content":"Use echo"}],"tools":[{"type":"function","function":{"name":"echo","parameters":{"type":"object","properties":{"word":{"type":"string"}}}}}]}).to_string().as_bytes(), None).unwrap()
}
#[tokio::test]
async fn zen_discovery_authenticates_and_rejects_subscription_accounts() {
    let up = MockUpstream::start().await;
    up.push(Method::GET, "/v1/models", Reply::json(StatusCode::OK, &json!({"data":[{"id":"big-pickle"}]})));
    let adapter = OpenCodeAdapter::with_endpoint(format!("{}/v1", up.base_url()).parse().unwrap()).unwrap();
    let mut ctx = ctx(ProviderFamily::OpenCode, "big-pickle", false);
    let models = adapter.discover(&ctx.account, &CancellationToken::new()).await.unwrap();
    assert_eq!(models[0].id, "big-pickle");
    assert!(models[0].capabilities.is_some());
    assert_eq!(up.requests()[0].headers["authorization"], "Bearer fixture-key");
    ctx.account.record.channel = Channel::Subscription;
    assert!(adapter.capabilities(&ctx.account.record, "big-pickle").is_none());
    assert!(matches!(adapter.discover(&ctx.account, &CancellationToken::new()).await, Err(ProviderError::Unsupported(_))));
    assert!(matches!(adapter.send(ctx, UpstreamBody::Canonical(request("big-pickle")), CancellationToken::new()).await, Err(ProviderError::Unsupported(_))));
    assert_eq!(up.requests().len(), 1);
    up.shutdown().await;
}
#[tokio::test]
async fn opencode_streams_real_tools_and_uses_model_protocol() {
    let up = MockUpstream::start().await;
    up.repeat(Method::POST,"/v1/chat/completions",Reply::sse([
        SseEvent::data(json!({"id":"reply","model":"glm-5.3","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_one","type":"function","function":{"name":"echo","arguments":"{\"word\":\"ok\"}"}}]},"finish_reason":null}]}).to_string()),
        SseEvent::data(json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":12,"completion_tokens":3}}).to_string()), SseEvent::data("[DONE]")
    ]));
    let adapter =
        OpenCodeAdapter::with_endpoint(format!("{}/v1", up.base_url()).parse().unwrap())
            .unwrap();
    let mut response = adapter
        .send(
            ctx(ProviderFamily::OpenCode, "glm-5.3", true),
            UpstreamBody::Canonical(request("glm-5.3")),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let mut events = vec![];
    while let Some(chunk) = response.body.next().await {
        events.extend(chunk.unwrap().events);
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e,StreamEvent::ToolCallStart{name,..} if name=="echo"))
    );
    assert!(matches!(
        events.last(),
        Some(StreamEvent::Stop(StopReason::ToolUse))
    ));
    let zen = OpenCodeAdapter::new().unwrap();
    assert_eq!(
        zen.native_protocol(&Channel::ApiKey { workspace_id: None }, "claude-haiku-5-5"),
        WireProtocol::AnthropicMessages
    );
    assert!(
        zen.capabilities(
            &ctx(ProviderFamily::OpenCode, "future-unknown", false)
                .account
                .record,
            "future-unknown"
        )
        .is_none()
    );
}
#[test]
fn metered_limits_are_not_transient_throttles() {
    let zen = OpenCodeAdapter::new().unwrap();
    for kind in [
        "CreditsError",
        "MonthlyLimitError",
    ] {
        assert!(matches!(
            zen.classify(
                429,
                &HeaderMap::new(),
                json!({"error":{"type":kind}}).to_string().as_bytes()
            ),
            ErrorClass::QuotaExhausted { .. }
        ));
    }
    assert_eq!(
        zen.classify(
            429,
            &HeaderMap::new(),
            br#"{"error":{"type":"RateLimitError"}}"#
        ),
        ErrorClass::RateLimited
    );
    for (family, prefix) in [
        (ProviderFamily::OpenCode, "opencode-zen"),
        (ProviderFamily::OpenAiCompatible, "openai-compatible"),
    ] {
        assert_eq!(
            noli_gateway::pricing::card::model_ref(family, "shared-model"),
            format!("{prefix}/shared-model")
        );
    }
}
#[tokio::test]
async fn review_managed_pi_ai_defaults_reach_every_provider_model_protocol() {
    use WireProtocol::*;
    let up = MockUpstream::start().await;
    for path in [
        "/v1/messages",
        "/v1/chat/completions",
        "/v1/responses",
        "/v1/models/gemini-3-flash:streamGenerateContent",
    ] {
        up.repeat(Method::POST, path, Reply::sse([SseEvent::data("{}")]));
    }
    for (family, model, protocol) in [
        (
            ProviderFamily::OpenCode,
            "claude-haiku-4-5",
            AnthropicMessages,
        ),
        (ProviderFamily::OpenCode, "big-pickle", OpenAiChat),
        (ProviderFamily::OpenCode, "gpt-5-codex", OpenAiResponses),
        (ProviderFamily::OpenCode, "gemini-3-flash", GeminiGenerate),
    ] {
        // Pinned pi-ai 18.8.2 default native builder envelopes, including
        // Anthropic cache/tool annotations and Responses affinity retention.
        let body = match protocol {
            AnthropicMessages => {
                json!({"model":model,"messages":[{"role":"user","content":[{"type":"text","text":"hello","cache_control":{"type":"ephemeral"}}]}],"system":[{"type":"text","text":"Caller instructions","cache_control":{"type":"ephemeral"}}],"tools":[{"name":"echo","description":"Echo","input_schema":{"type":"object"},"cache_control":{"type":"ephemeral"}}],"metadata":{"user_id":"session"},"max_tokens":8192,"stream":true})
            }
            OpenAiChat => {
                json!({"model":model,"messages":[{"role":"system","content":"Caller instructions"},{"role":"user","content":"hello"}],"stream":true,"stream_options":{"include_usage":true},"store":false,"tools":[{"type":"function","function":{"name":"echo","description":"Echo","parameters":{"type":"object"}}}]})
            }
            OpenAiResponses => {
                json!({"model":model,"input":[{"role":"user","content":[{"type":"input_text","text":"hello"}]}],"instructions":"Caller instructions","stream":true,"store":false,"prompt_cache_key":"session","prompt_cache_retention":"in_memory","tools":[{"type":"function","name":"echo","description":"Echo","parameters":{"type":"object"},"strict":false}]})
            }
            GeminiGenerate => {
                json!({"contents":[{"role":"user","parts":[{"text":"hello"}]}],"systemInstruction":{"parts":[{"text":"Caller instructions"}]},"tools":[{"functionDeclarations":[{"name":"echo","description":"Echo","parameters":{"type":"object"}}]}]})
            }
            _ => unreachable!(),
        };
        let adapter = OpenCodeAdapter::with_endpoint(format!("{}/v1", up.base_url()).parse().unwrap()).unwrap();
        let ctx = ctx(family, model, true);
        assert_eq!(
            adapter.native_protocol(&ctx.account.record.channel, model),
            protocol
        );
        let resolved = noli_gateway::catalog::ResolvedModel {
            requested_model: model.into(),
            upstream_model: model.into(),
            account: ctx.account.record.id.clone(),
            account_label: ctx.account.record.label.clone(),
            enabled: true,
            unavailable_reason: None,
            family,
            channel: ctx.account.record.channel.clone(),
            protocol,
            name: model.into(),
            capabilities: adapter.capabilities(&ctx.account.record, model).unwrap(),
            rule: Default::default(),
            stale: false,
            created_ms: 0,
            prefix_pinned: false,
        };
        let translated = resolved
            .translate_request(protocol, Bytes::from(body.to_string()), Some(model))
            .unwrap();
        let request =
            noli_gateway::protocol::parse_request(protocol, &translated, Some(model)).unwrap();
        let before = up.requests().len();
        let _response = adapter
            .send(
                ctx,
                UpstreamBody::Canonical(request),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(up.requests().len(), before + 1);
    }
}
