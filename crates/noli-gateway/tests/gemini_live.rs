#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Explicitly opt-in; these spend provider quota. Never invoked by CI.
use async_trait::async_trait;
use futures::StreamExt;
use noli_gateway::accounts::{AccountRecord, AccountState, SecretSyncScope};
use noli_gateway::auth::{
    AccessGrant, AuthHeader, CredentialVault, SecretMaterial, SecretRef, VaultError,
};
use noli_gateway::canonical::{ContentPart, Count, Message, RawJson, Role, StreamEvent, ToolDef};
use noli_gateway::ids::{AccountId, AttemptId, MachineId, RequestId};
use noli_gateway::provider::gemini::{GeminiAdapter, vertex::VertexAccess};
use noli_gateway::provider::{
    AccountCtx, AttemptCtx, Channel, ProviderAdapter, ProviderFamily, UpstreamBody,
};
use std::sync::Arc;
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

struct Vault(SecretMaterial);
#[async_trait]
impl CredentialVault for Vault {
    async fn get(&self, _: &SecretRef) -> Result<Option<SecretMaterial>, VaultError> {
        Ok(Some(self.0.clone()))
    }
    async fn put(&self, _: &SecretRef, _: &SecretMaterial) -> Result<(), VaultError> {
        unreachable!()
    }
    async fn put_if(&self, _: &SecretRef, _: &SecretMaterial, _: noli_gateway::auth::RejectionCheck) -> Result<bool, VaultError> {
        unreachable!("read-only live fixture cannot rotate credentials")
    }
    async fn delete(&self, _: &SecretRef) -> Result<(), VaultError> {
        unreachable!()
    }
}
async fn live(channel: Channel, variable: &str) {
    let secret = zeroize::Zeroizing::new(
        std::env::var(variable).expect("set the channel's NOLI_GW_LIVE_* credential variable"),
    );
    let model =
        std::env::var(format!("{variable}_MODEL")).unwrap_or_else(|_| "gemini-2.5-flash".into());
    let cancel = CancellationToken::new();
    let id = AccountId::generate();
    let (material, access) = match channel {
        Channel::ApiKey { .. } => (
            SecretMaterial::ApiKey(secret.clone()),
            AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Header {
                name: http::HeaderName::from_static("x-goog-api-key"),
                value: secret,
            },
            expires_ms: None, },
        ),
        Channel::Vertex { .. } => {
            let access = VertexAccess::new(cancel.clone())
                .unwrap()
                .exchange(&id, &secret, false)
                .await
                .expect("Vertex token exchange");
            (SecretMaterial::ServiceAccount(secret), access)
        }
        _ => panic!("only metered Gemini API and Vertex channels are supported"),
    };
    let account = AccountCtx {
        record: AccountRecord {
            secret: SecretRef::for_account(&id),
            id,
            family: ProviderFamily::Gemini,
            channel,
            label: "Live smoke".into(),
            plan: None,
            state: AccountState::Ready,
            origin: MachineId::new("live-smoke"),
            sync: SecretSyncScope::ThisMachine,
            created_ms: 0,
            updated_ms: 0,
        },
        access,
        proxy: None,
        headers: http::HeaderMap::new(),
    };
    let adapter = GeminiAdapter::new(Arc::new(Vault(material))).unwrap();
    assert!(
        adapter
            .discover(&account, &cancel)
            .await
            .expect("channel discovery")
            .iter()
            .any(|m| m.id == model),
        "selected model must be available on this channel"
    );
    let mut request = noli_gateway::protocol::parse_request(
        noli_gateway::canonical::WireProtocol::GeminiGenerate,
        br#"{"contents":[]}"#,
        Some(&model),
    )
    .unwrap();
    request.stream = true;
    request.messages.push(Message {
        role: Role::User,
        content: vec![ContentPart::Text {
            text: "Call lookup_weather for Athens, then summarize the returned weather.".into(),
            cache: None,
        }],
    });
    request.tools.push(ToolDef::Function {
        name: "lookup_weather".into(),
        description: Some("Look up current weather".into()),
        parameters: RawJson::from_string(
            r#"{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}"#
                .into(),
        )
        .unwrap(),
        strict: None,
    });
    for turn in 0..2 {
        let ctx = AttemptCtx { request: RequestId::generate(),
        attempt: AttemptId::generate(),
        operation: noli_gateway::provider::UpstreamOperation::Generate,
        account: account.clone(),
        access: account.access.clone(),
        upstream_model: model.clone(),
        proxy: None,
        extra_headers: http::HeaderMap::new(), timeouts: { let deadline = Instant::now() + Duration::from_secs(120); noli_gateway::provider::AttemptTimeouts { first_event: deadline, total: Some(deadline) } }, progress: Default::default(), stream: true,
        native_tools: Default::default(),
        client_frames: None,
        session: None,
        caller: None,
        native: None,
        input_accepted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), };
        let mut response = adapter
            .send(
                ctx,
                UpstreamBody::Canonical(request.clone()),
                cancel.clone(),
            )
            .await
            .expect("stream generation");
        let mut assembled = noli_gateway::protocol::ResponseAssembler::default();
        while let Some(chunk) = response.body.next().await {
            for event in chunk.expect("stream chunk").events {
                assert!(
                    !matches!(event, StreamEvent::Error(_)),
                    "provider stream failed"
                );
                assembled.push(&event).expect("canonical stream");
            }
        }
        let answer = assembled.finish().expect("completed turn");
        assert!(matches!(answer.usage.input, Count::Reported(_)));
        assert!(matches!(answer.usage.output, Count::Reported(_)));
        if turn == 0 {
            let results: Vec<_> = answer
                .content
                .iter()
                .filter_map(|part| match part {
                    ContentPart::ToolCall { id, name, .. } if name == "lookup_weather" => {
                        Some(ContentPart::ToolResult {
                            call_id: id.clone(),
                            content: vec![ContentPart::Text {
                                text: "Sunny, 25 C".into(),
                                cache: None,
                            }],
                            is_error: false,
                        })
                    }
                    ContentPart::ProviderNative { protocol, raw }
                        if *protocol == noli_gateway::canonical::WireProtocol::GeminiGenerate => {
                        let value = raw.parse::<serde_json::Value>().expect("native Gemini part");
                        let call = &value["functionCall"];
                        if call["name"] != "lookup_weather" { return None; }
                        let mut response = serde_json::json!({"name":"lookup_weather","response":{"result":"Sunny, 25 C"}});
                        if let Some(id) = call.get("id") { response["id"] = id.clone(); }
                        Some(ContentPart::ProviderNative {
                            protocol: *protocol,
                            raw: RawJson::from_string(serde_json::json!({"functionResponse":response}).to_string()).expect("tool result"),
                        })
                    }
                    _ => None,
                })
                .collect();
            assert!(!results.is_empty(), "model must call the weather tool");
            request.messages.push(Message {
                role: Role::Assistant,
                content: answer.content,
            });
            request.messages.push(Message {
                role: Role::User,
                content: results,
            });
        } else {
            assert!(
                answer
                    .content
                    .iter()
                    .any(|p| matches!(p, ContentPart::Text { text, .. } if !text.is_empty()))
            );
        }
    }
}
#[tokio::test]
#[ignore = "requires NOLI_GW_LIVE_GEMINI_KEY and paid provider access"]
async fn api_key() {
    live(Channel::ApiKey { workspace_id: None }, "NOLI_GW_LIVE_GEMINI_KEY").await;
}
#[tokio::test]
#[ignore = "requires NOLI_GW_LIVE_VERTEX_JSON and paid provider access"]
async fn vertex() {
    live(
        Channel::Vertex {
            location: Default::default(),
        },
        "NOLI_GW_LIVE_VERTEX_JSON",
    )
    .await;
}
