//! User-owned credentials only; never print secrets, provider bodies, or paths.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use futures::StreamExt;
use http::HeaderMap;
use noli_gateway::{
    accounts::{AccountRecord, AccountState, SecretSyncScope},
    auth::{AccessGrant, AuthHeader, SecretRef},
    canonical::{ContentPart, Message, Role, WireProtocol},
    ids::{AccountId, AttemptId, MachineId, RequestId},
    provider::{
        AccountCtx, AttemptCtx, Channel, ProviderAdapter, ProviderFamily, UpstreamBody,
        UpstreamOperation, kimi::KimiAdapter,
        openai_compat::OpenAiCompatibleAdapter, xai::XaiAdapter,
    },
};
use serde_json::{Value, json};
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

async fn conversation(family: ProviderFamily, name: &str) {
    let prefix = format!("NOLI_GW_LIVE_{name}");
    assert!(
        std::env::var(&prefix).as_deref() == Ok("1") && std::env::var_os("CI").is_none(),
        "live test needs explicit provider opt-in outside CI"
    );
    let secret = Zeroizing::new(
        std::env::var(format!("{prefix}_API_KEY"))
        .expect("live credential is required"),
    );
    let model = std::env::var(format!("{prefix}_MODEL")).expect("explicit live model is required");
    let channel = if family == ProviderFamily::OpenAiCompatible {
        Channel::Custom {
            base_url: std::env::var(format!("{prefix}_BASE_URL"))
                .expect("compatible base URL required")
                .parse()
                .expect("valid base URL required"),
        }
    } else {
        Channel::ApiKey { workspace_id: None }
    };
    let adapter: Box<dyn ProviderAdapter> = match family {
        ProviderFamily::Xai => Box::new(XaiAdapter::new().unwrap()),
        ProviderFamily::Kimi => Box::new(KimiAdapter::new().unwrap()),
        ProviderFamily::OpenCode => {
            Box::new(noli_gateway::provider::opencode::OpenCodeAdapter::new().unwrap())
        }
        _ => Box::new(
            OpenAiCompatibleAdapter::from_config(
                std::env::var(format!("{prefix}_MODELS_JSON"))
                    .expect("explicit compatible model claims required")
                    .as_bytes(),
            )
            .unwrap(),
        ),
    };
    let id = AccountId::new("live-provider");
    let access = AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Bearer(secret),
    expires_ms: None,
    };
    let account = AccountCtx {
        record: AccountRecord {
            id: id.clone(),
            family,
            channel,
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
    let cancel = CancellationToken::new();
    assert!(
        adapter
            .discover(&account, &cancel)
            .await
            .unwrap()
            .iter()
            .any(|entry| entry.id == model),
        "explicit live model must be discoverable"
    );
    let ctx = || AttemptCtx { request: RequestId::generate(),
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
    let mut request = noli_gateway::protocol::parse_request(WireProtocol::AnthropicMessages, json!({"model":model,"stream":true,"max_tokens":1024,"messages":[{"role":"user","content":"Call echo with word ready, then after the tool returns explain why 17 is prime."}],"tools":[{"name":"echo","description":"Return a word","input_schema":{"type":"object","properties":{"word":{"type":"string"}},"required":["word"]}}]}).to_string().as_bytes(), None).unwrap();
    let first = adapter
        .send(
            ctx(),
            UpstreamBody::Canonical(request.clone()),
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
    let response = assembler.finish().unwrap();
    let mut results = Vec::new();
    for content in &response.content {
        let id = match content {
            ContentPart::ToolCall { id, .. } => Some(id.clone()),
            ContentPart::ProviderNative { raw, .. } => {
                let value: Value = raw.parse().unwrap();
                (value["type"] == "function_call")
                    .then(|| value["call_id"].as_str().unwrap().to_owned())
            }
            _ => None,
        };
        if let Some(tool_call_id) = id {
            results.push(ContentPart::ToolResult {
                call_id: tool_call_id,
                content: vec![ContentPart::Text {
                    text: "ready".into(),
                    cache: None,
                }],
                is_error: false,
            });
        }
    }
    assert!(!results.is_empty(), "live model must call echo");
    request.messages.push(Message {
        role: Role::Assistant,
        content: response.content,
    });
    request.messages.push(Message {
        role: Role::User,
        content: results,
    });
    request.messages.push(Message {
        role: Role::User,
        content: vec![ContentPart::Text {
            text: "Now answer in one sentence without calling tools again.".into(),
            cache: None,
        }],
    });
    let mut second = adapter
        .send(ctx(), UpstreamBody::Canonical(request), cancel)
        .await
        .unwrap()
        .body;
    let mut assembler = noli_gateway::protocol::ResponseAssembler::default();
    while let Some(chunk) = second.next().await {
        for event in chunk.unwrap().events {
            assembler.push(&event).unwrap();
        }
    }
    let response = assembler.finish().unwrap();
    assert!(
        response.content.iter().any(|part| match part {
            ContentPart::Text { text, .. } => !text.is_empty(),
            ContentPart::ProviderNative { raw, .. } =>
                raw.parse::<Value>().is_ok_and(|v| v["type"] == "message"),
            _ => false,
        }),
        "tool reply must produce text"
    );
}
#[tokio::test]
#[ignore = "requires NOLI_GW_LIVE_XAI_API credentials; incurs usage"]
async fn xai_api() {
    conversation(ProviderFamily::Xai, "XAI_API").await;
}
#[tokio::test]
#[ignore = "requires NOLI_GW_LIVE_KIMI_API credentials; incurs usage"]
async fn kimi_api() {
    conversation(ProviderFamily::Kimi, "KIMI_API").await;
}
#[tokio::test]
#[ignore = "requires compatible base URL and explicit capability claims; incurs usage"]
async fn compatible() {
    conversation(ProviderFamily::OpenAiCompatible, "COMPATIBLE").await;
}

#[tokio::test]
#[ignore = "requires own OpenCode Zen key; incurs usage"]
async fn opencode_zen() {
    conversation(ProviderFamily::OpenCode, "OPENCODE_ZEN").await;
}
