#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[allow(dead_code)]
mod support;
use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, Method, StatusCode};
use noli_gateway::accounts::{AccountRecord, AccountState, SecretSyncScope};
use noli_gateway::auth::{
    AccessGrant, AuthHeader, CredentialVault, SecretMaterial, SecretRef, VaultError,
};
use noli_gateway::canonical::{Count, ErrorClass, StreamEvent, WireProtocol};
use noli_gateway::ids::{AccountId, AttemptId, MachineId, RequestId};
use noli_gateway::provider::gemini::{
    GeminiAdapter, GeminiEndpoints, errors, vertex::VertexAccess,
};
use noli_gateway::provider::{
    AccountCtx, AttemptCtx, Channel, PassthroughRewrite, ProviderAdapter, ProviderError,
    ProviderFamily, UpstreamBody,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use support::mock_upstream::{MockUpstream, Reply, SseEvent};
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Vault(Mutex<HashMap<SecretRef, SecretMaterial>>);
#[async_trait]
impl CredentialVault for Vault {
    async fn get(&self, key: &SecretRef) -> Result<Option<SecretMaterial>, VaultError> {
        Ok(self.0.lock().get(key).cloned())
    }
    async fn put(&self, key: &SecretRef, value: &SecretMaterial) -> Result<(), VaultError> {
        self.0.lock().insert(key.clone(), value.clone());
        Ok(())
    }
    async fn put_if(&self, key: &SecretRef, value: &SecretMaterial, valid: noli_gateway::auth::RejectionCheck) -> Result<bool, VaultError> {
        if !valid() { return Ok(false); }
        self.0.lock().insert(key.clone(), value.clone());
        Ok(true)
    }
    async fn delete(&self, key: &SecretRef) -> Result<(), VaultError> {
        self.0.lock().remove(key);
        Ok(())
    }
}
fn account(channel: Channel) -> AccountCtx {
    let id = AccountId::generate();
    AccountCtx {
        record: AccountRecord {
            secret: SecretRef::for_account(&id),
            id,
            family: ProviderFamily::Gemini,
            channel: channel.clone(),
            label: "Test".into(),
            plan: None,
            state: AccountState::Ready,
            origin: MachineId::new("local"),
            sync: SecretSyncScope::Fleet,
            created_ms: 0,
            updated_ms: 0,
        },
        access: AccessGrant { generation: Default::default(), scopes: Default::default(), header: if matches!(channel, Channel::ApiKey { .. }) {
            AuthHeader::Header {
                name: http::HeaderName::from_static("x-goog-api-key"),
                value: "key-canary".to_owned().into(),
            }
        } else {
            AuthHeader::Bearer("access-canary".to_owned().into())
        },
        expires_ms: None, },
        proxy: None,
        headers: HeaderMap::new(),
    }
}
fn attempt(account: AccountCtx, stream: bool) -> AttemptCtx {
    AttemptCtx { request: RequestId::generate(),
    attempt: AttemptId::generate(),
    operation: noli_gateway::provider::UpstreamOperation::Generate,
    access: account.access.clone(),
    account,
    upstream_model: "gemini-2.5-flash".into(),
    proxy: None,
    extra_headers: HeaderMap::new(), timeouts: { let deadline = Instant::now() + Duration::from_secs(5); noli_gateway::provider::AttemptTimeouts { first_event: deadline, total: Some(deadline) } }, progress: Default::default(), stream,
    native_tools: Default::default(),
    client_frames: None,
    session: None,
    caller: None,
    native: None,
    input_accepted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), }
}
fn endpoints(mock: &MockUpstream) -> GeminiEndpoints {
    let url: url::Url = mock.base_url().parse().unwrap();
    GeminiEndpoints {
        api: url.clone(),
        vertex: Some(url),
    }
}
fn body() -> UpstreamBody {
    UpstreamBody::Passthrough { protocol: WireProtocol::GeminiGenerate, bytes: Bytes::from_static(b" { \"contents\": [{\"role\":\"user\",\"parts\":[{\"text\":\"weather\"}]}],\"safetySettings\":[],\"cachedContent\":\"cachedContents/test\" } "), rewrite: PassthroughRewrite::default() }
}
fn model_list() -> Value {
    json!({"models":[{"name":"models/gemini-2.5-flash","displayName":"Flash","supportedGenerationMethods":["generateContent"],"inputTokenLimit":1048576,"outputTokenLimit":65536}]})
}
fn result() -> Value {
    json!({"responseId":"reply","modelVersion":"gemini-2.5-flash","candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call-1","name":"weather","args":{"city":"Athens"}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":5,"thoughtsTokenCount":3,"cachedContentTokenCount":10}})
}

#[tokio::test]
async fn metered_channels_stream_tools_usage_and_never_cross_channels() {
    for channel in [
        Channel::ApiKey { workspace_id: None },
        Channel::Vertex {
            location: Default::default(),
        },
    ] {
        let mock = MockUpstream::start().await;
        let vault = Arc::new(Vault::default());
        let account = account(channel.clone());
        if matches!(channel, Channel::Vertex { .. }) {
            vault.put(&account.record.secret, &SecretMaterial::ServiceAccount(json!({"type":"authorized_user","quota_project_id":"project-one","client_id":"id","client_secret":"not-live","refresh_token":"not-live"}).to_string().into())).await.unwrap();
        }
        let path = match &channel {
            Channel::ApiKey { .. } => {
                mock.push(
                    Method::GET,
                    "/v1beta/models",
                    Reply::json(StatusCode::OK, &model_list()),
                );
                "/v1beta/models/gemini-2.5-flash:streamGenerateContent"
            }
            Channel::Vertex { .. } => {
                mock.push(Method::GET, "/v1beta1/publishers/google/models", Reply::json(StatusCode::OK, &json!({"publisherModels":[{"name":"publishers/google/models/gemini-2.5-flash"}]})));
                "/v1/projects/project-one/locations/global/publishers/google/models/gemini-2.5-flash:streamGenerateContent"
            }
            _ => unreachable!(),
        };
        let reply = result();
        mock.push(
            Method::POST,
            path,
            Reply::sse([SseEvent::data(reply.to_string())]),
        );
        let adapter = GeminiAdapter::with_endpoints(vault, endpoints(&mock)).unwrap();
        let models = adapter
            .discover(&account, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(models.len(), 1);
        assert!(
            adapter
                .capabilities(&account.record, "gemini-not-here")
                .is_none()
        );
        let mut response = adapter
            .send(
                attempt(account.clone(), true),
                body(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let mut events = Vec::new();
        let mut raw = Vec::new();
        while let Some(chunk) = response.body.next().await {
            let chunk = chunk.unwrap();
            events.extend(chunk.events);
            raw.extend_from_slice(&chunk.raw);
        }
        assert!(
            events
                .iter()
                .any(|e| matches!(e, StreamEvent::ToolCallStart { name, .. } if name == "weather"))
        );
        assert!(events.iter().any(|e| matches!(e, StreamEvent::Usage(u) if u.input == Count::Reported(10) && u.output == Count::Reported(8) && u.reasoning == Count::Reported(3) && u.cache_read == Count::Reported(10))));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, StreamEvent::Stop(_)))
                .count(),
            1
        );
        let requests = mock.requests();
        let sent = requests.last().unwrap();
        assert_eq!(sent.path, path);
        assert_eq!(sent.query.as_deref(), Some("alt=sse"));
        if let UpstreamBody::Passthrough { bytes, .. } = body() {
            assert_eq!(sent.body, bytes);
        }
        let before = requests.len();
        let mut ctx = attempt(account, true);
        ctx.upstream_model = "gemini-not-here".into();
        assert!(matches!(
            adapter.send(ctx, body(), CancellationToken::new()).await,
            Err(ProviderError::Upstream {
                class: ErrorClass::NotFound,
                ..
            })
        ));
        assert_eq!(mock.requests().len(), before);
        mock.shutdown().await;
    }
}
#[tokio::test]
async fn native_nonstream_is_byte_exact_and_uses_generate_verb() {
    let mock = MockUpstream::start().await;
    let raw = format!("  {} \n", result());
    mock.push(
        Method::POST,
        "/v1beta/models/gemini-2.5-flash:generateContent",
        Reply::bytes(StatusCode::OK, "application/json", raw.clone()),
    );
    let adapter =
        GeminiAdapter::with_endpoints(Arc::new(Vault::default()), endpoints(&mock)).unwrap();
    let mut response = adapter
        .send(
            attempt(account(Channel::ApiKey { workspace_id: None }), false),
            body(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        response.body.next().await.unwrap().unwrap().raw.as_ref(),
        raw.as_bytes()
    );
    assert!(mock.requests()[0].query.is_none());
    mock.shutdown().await;
}
#[test]
fn retry_info_preserves_model_scoped_quota() {
    let value = json!({"error":{"code":429,"status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"1.000000001s"},{"@type":"type.googleapis.com/google.rpc.QuotaFailure","violations":[{"quotaId":"GenerateRequestsPerDayPerProjectPerModel","quotaDimensions":{"model":"gemini-2.5-flash"}}]}]}});
    assert_eq!(errors::retry_after(&HeaderMap::new(), &value), Some(1001));
    assert_eq!(errors::duration_ms("0.001s"), Some(1));
    assert_eq!(errors::duration_ms("-1s"), None);
    assert_eq!(errors::duration_ms("NaNs"), None);
    assert!(matches!(
        errors::classify(429, &HeaderMap::new(), &serde_json::to_vec(&value).unwrap()),
        ErrorClass::QuotaExhausted {
            scope: noli_gateway::canonical::QuotaScope::Model,
            ..
        }
    ));
}
#[tokio::test]
async fn in_band_retry_info_is_classified_and_terminal_once() {
    let mock = MockUpstream::start().await;
    mock.push(Method::POST, "/v1beta/models/gemini-2.5-flash:streamGenerateContent", Reply::sse([SseEvent::data(json!({"error":{"code":429,"details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"2.5s"}]}}).to_string())]));
    let adapter =
        GeminiAdapter::with_endpoints(Arc::new(Vault::default()), endpoints(&mock)).unwrap();
    let response = adapter
        .send(
            attempt(account(Channel::ApiKey { workspace_id: None }), true),
            body(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let chunks = response.body.collect::<Vec<_>>().await;
    let events: Vec<_> = chunks.into_iter().flat_map(|c| c.unwrap().events).collect();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(
                e,
                StreamEvent::Error(noli_gateway::canonical::GatewayError::Upstream {
                    class: ErrorClass::RateLimited,
                    retry_after_ms: Some(2500),
                    ..
                })
            ))
            .count(),
        1
    );
    mock.shutdown().await;
}
#[tokio::test]
async fn vertex_adc_exchange_is_cached_redacted_and_ignores_untrusted_token_uri() {
    let mock = MockUpstream::start().await;
    mock.repeat(
        Method::POST,
        "/token",
        Reply::json(
            StatusCode::OK,
            &json!({"access_token":"access-test","token_type":"Bearer","expires_in":3600}),
        ),
    );
    let access = VertexAccess::with_token_url(
        format!("{}/token", mock.base_url()).parse().unwrap(),
        CancellationToken::new(),
    )
    .unwrap();
    let material = json!({"type":"authorized_user","quota_project_id":"project-one","client_id":"test-id","client_secret":"adc-secret-canary","refresh_token":"adc-refresh-canary","token_uri":"https://evil.invalid/token"}).to_string();
    let id = AccountId::generate();
    let grant = access.exchange(&id, &material, false).await.unwrap();
    access.exchange(&id, &material, false).await.unwrap();
    assert_eq!(mock.requests().len(), 1);
    assert!(!format!("{grant:?} {access:?}").contains("access-test"));
    let request = &mock.requests()[0];
    assert!(!String::from_utf8_lossy(&request.body).contains("quota_project_id"));
    assert!(!String::from_utf8_lossy(&request.body).contains("token_uri"));
    access.exchange(&id, &material, true).await.unwrap();
    assert_eq!(mock.requests().len(), 2);
    assert_eq!(
        noli_gateway::provider::gemini::vertex::detect_project(&material).unwrap(),
        "project-one"
    );
    assert!(
        noli_gateway::provider::gemini::vertex::detect_project("{\"private_key\":\"canary\"}")
            .is_err()
    );
    mock.shutdown().await;
}
#[tokio::test]
async fn redirects_do_not_forward_credentials_and_cancel_stops_send() {
    let mock = MockUpstream::start().await;
    let destination = MockUpstream::start().await;
    mock.push(
        Method::POST,
        "/v1beta/models/gemini-2.5-flash:streamGenerateContent",
        Reply::json(StatusCode::TEMPORARY_REDIRECT, &json!({}))
            .header("location", &destination.base_url()),
    );
    let adapter =
        GeminiAdapter::with_endpoints(Arc::new(Vault::default()), endpoints(&mock)).unwrap();
    assert!(
        adapter
            .send(
                attempt(account(Channel::ApiKey { workspace_id: None }), true),
                body(),
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert!(destination.requests().is_empty());
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        adapter
            .send(attempt(account(Channel::ApiKey { workspace_id: None }), true), body(), cancel)
            .await,
        Err(ProviderError::Cancelled)
    ));
    assert_eq!(mock.requests().len(), 1);
    mock.shutdown().await;
    destination.shutdown().await;
}

#[tokio::test]
async fn vertex_signs_rs256_in_process_and_json_never_reaches_metadata_or_network() {
    use noli_gateway::accounts::AccountStore;
    use rsa::pkcs8::{EncodePrivateKey, EncodePublicKey};
    let private = rsa::RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048).unwrap();
    let pem = private.to_pkcs8_pem(rsa::pkcs8::LineEnding::LF).unwrap();
    let public = private
        .to_public_key()
        .to_public_key_pem(rsa::pkcs8::LineEnding::LF)
        .unwrap();
    let json = zeroize::Zeroizing::new(json!({"type":"service_account","project_id":"project-one","client_email":"gateway@example.iam.gserviceaccount.com","private_key":pem.as_str(),"private_key_id":"key-id","credential_canary":"vertex-json-canary-88"}).to_string());
    let mock = MockUpstream::start().await;
    mock.push(
        Method::POST,
        "/token",
        Reply::json(
            StatusCode::OK,
            &json!({"access_token":"vertex-access","expires_in":3600}),
        ),
    );
    let token_url = format!("{}/token", mock.base_url());
    let access =
        VertexAccess::with_token_url(token_url.parse().unwrap(), CancellationToken::new()).unwrap();
    let account = account(Channel::Vertex {
        location: Default::default(),
    });
    let vault = Vault::default();
    vault
        .put(
            &account.record.secret,
            &SecretMaterial::ServiceAccount(json.clone()),
        )
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = noli_gateway::ledger::store::GatewayStore::open(dir.path()).unwrap();
    store.upsert(account.record.clone()).unwrap();
    access
        .exchange(&account.record.id, &json, false)
        .await
        .unwrap();
    let request = &mock.requests()[0];
    let fields: HashMap<_, _> = url::form_urlencoded::parse(&request.body)
        .into_owned()
        .collect();
    assert_eq!(
        fields["grant_type"],
        "urn:ietf:params:oauth:grant-type:jwt-bearer"
    );
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::RS256);
    validation.set_audience(&[token_url]);
    let claims = jsonwebtoken::decode::<Value>(
        &fields["assertion"],
        &jsonwebtoken::DecodingKey::from_rsa_pem(public.as_bytes()).unwrap(),
        &validation,
    )
    .unwrap()
    .claims;
    assert_eq!(claims["iss"], "gateway@example.iam.gserviceaccount.com");
    assert_eq!(
        claims["scope"],
        "https://www.googleapis.com/auth/cloud-platform"
    );
    let debug = format!(
        "{account:?} {access:?} {:?}",
        SecretMaterial::ServiceAccount(json)
    );
    for canary in ["vertex-json-canary-88", "BEGIN PRIVATE KEY"] {
        assert!(!debug.contains(canary));
        assert!(!String::from_utf8_lossy(&request.body).contains(canary));
        for entry in std::fs::read_dir(dir.path().join("gateway")).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                assert!(
                    !String::from_utf8_lossy(&std::fs::read(entry.path()).unwrap())
                        .contains(canary)
                );
            }
        }
    }
    assert!(matches!(
        vault.get(&account.record.secret).await.unwrap(),
        Some(SecretMaterial::ServiceAccount(_))
    ));
    mock.shutdown().await;
}

#[tokio::test]
async fn native_interactions_complete() {
    let mock = MockUpstream::start().await;
    let adapter =
        GeminiAdapter::with_endpoints(Arc::new(Vault::default()), endpoints(&mock)).unwrap();
    mock.push(Method::POST, "/v1beta/interactions", Reply::sse([
        SseEvent::data(json!({"event_type":"interaction.created","interaction":{"id":"i1","model":"gemini-2.5-flash"}}).to_string()),
        SseEvent::data(json!({"event_type":"step.start","index":0,"step":{"type":"text"}}).to_string()),
        SseEvent::data(json!({"event_type":"step.delta","index":0,"delta":{"type":"text","text":"hello"}}).to_string()),
        SseEvent::data(json!({"event_type":"step.stop","index":0}).to_string()),
        SseEvent::data(json!({"event_type":"interaction.completed","interaction":{"id":"i1","status":"completed","usage":{"total_input_tokens":4,"total_output_tokens":2}}}).to_string()),
    ]));
    let body = UpstreamBody::Passthrough { protocol: WireProtocol::GeminiInteractions, bytes: Bytes::from_static(br#"{ "model":"gemini-2.5-flash", "input":"hello", "stream":true, "previous_interaction_id":"opaque" }"#), rewrite: PassthroughRewrite::default() };
    let response = adapter
        .send(
            attempt(account(Channel::ApiKey { workspace_id: None }), true),
            body,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let events: Vec<_> = response
        .body
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .flat_map(|c| c.unwrap().events)
        .collect();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, StreamEvent::TextDelta { text, .. } if text == "hello"))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, StreamEvent::Usage(u) if u.input == Count::Reported(4)))
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, StreamEvent::Stop(_)))
            .count(),
        1
    );
    mock.shutdown().await;
}

#[tokio::test]
async fn signed_native_parts_replay_only_on_the_original_account_and_model() {
    let mock = MockUpstream::start().await;
    let signed = json!({"candidates":[{"content":{"role":"model","parts":[{
        "functionCall":{"id":"call-1","name":"weather","args":{"city":"Athens"}},
        "thoughtSignature":"opaque-test-signature"
    }]},"finishReason":"STOP"}]});
    mock.push(
        Method::POST,
        "/v1beta/models/gemini-2.5-flash:generateContent",
        Reply::json(StatusCode::OK, &signed),
    );
    let adapter =
        GeminiAdapter::with_endpoints(Arc::new(Vault::default()), endpoints(&mock)).unwrap();
    let caller = noli_gateway::caller::CallerIdentity {
        machine: MachineId::new("gemini-replay"),
        kind: noli_gateway::caller::CallerKind::Background { component: noli_gateway::caller::Component::ThreadTitle, task_id: "replay".into() },
        scope: noli_gateway::caller::TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX },
    };
    let bound = |ctx: AttemptCtx| AttemptCtx { caller: Some(Arc::new(caller.clone())), ..ctx };
    let original = account(Channel::ApiKey { workspace_id: None });
    let response = adapter
        .send(
            bound(attempt(original.clone(), false)),
            body(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    for chunk in response.body.collect::<Vec<_>>().await {
        chunk.unwrap();
    }
    let replay_bytes = Bytes::from(
        serde_json::to_vec(&json!({"contents":[signed["candidates"][0]["content"].clone()]}))
            .unwrap(),
    );
    let request = noli_gateway::protocol::parse_request(WireProtocol::GeminiGenerate, &replay_bytes, Some("gemini-2.5-flash")).unwrap();
    let origin = |account: &AccountCtx, model: &str| noli_gateway::canonical::ReasoningOrigin {
        family: ProviderFamily::Gemini, account: account.record.id.clone(), upstream_model: model.into(),
    };
    // The executor projects every candidate's copy before dispatch: only the
    // signing account and model receive the signature.
    let same = adapter.project_history(&request, &caller, Some(&origin(&original, "gemini-2.5-flash")), WireProtocol::GeminiGenerate, replay_bytes.clone()).await.unwrap();
    assert_eq!(same, replay_bytes, "the original account and model replay exact bytes");
    for target in [origin(&account(Channel::ApiKey { workspace_id: None }), "gemini-2.5-flash"), origin(&original, "gemini-2.5-pro")] {
        let projected = adapter.project_history(&request, &caller, Some(&target), WireProtocol::GeminiGenerate, replay_bytes.clone()).await.unwrap();
        let value: Value = serde_json::from_slice(&projected).unwrap();
        let part = &value["contents"][0]["parts"][0];
        assert!(part.get("thoughtSignature").is_none(), "{value}");
        assert_eq!(part["functionCall"], signed["candidates"][0]["content"]["parts"][0]["functionCall"]);
    }
    let mut other = caller.clone();
    other.machine = MachineId::new("another-machine");
    assert!(matches!(
        adapter.project_history(&request, &other, Some(&origin(&original, "gemini-2.5-flash")), WireProtocol::GeminiGenerate, replay_bytes.clone()).await,
        Err(ProviderError::Unsupported(_))
    ), "another caller cannot claim this signature");
    mock.push(
        Method::POST,
        "/v1beta/models/gemini-2.5-flash:generateContent",
        Reply::json(StatusCode::OK, &result()),
    );
    let response = adapter
        .send(bound(attempt(original, false)), UpstreamBody::Passthrough {
            protocol: WireProtocol::GeminiGenerate,
            bytes: same,
            rewrite: PassthroughRewrite::default(),
        }, CancellationToken::new())
        .await
        .unwrap();
    for chunk in response.body.collect::<Vec<_>>().await {
        chunk.unwrap();
    }
    assert_eq!(mock.requests()[1].body, replay_bytes);
    mock.shutdown().await;
}

#[tokio::test]
async fn api_discovery_paginates() {
    let mock = MockUpstream::start().await;
    let mut first = model_list();
    first["nextPageToken"] = "page-two".into();
    mock.push(
        Method::GET,
        "/v1beta/models",
        Reply::json(StatusCode::OK, &first),
    );
    mock.push(Method::GET, "/v1beta/models", Reply::json(StatusCode::OK, &json!({"models":[{"name":"models/gemini-2.5-pro","supportedGenerationMethods":["generateContent"]}]})));
    let adapter =
        GeminiAdapter::with_endpoints(Arc::new(Vault::default()), endpoints(&mock)).unwrap();
    let key = account(Channel::ApiKey { workspace_id: None });
    assert_eq!(
        adapter
            .discover(&key, &CancellationToken::new())
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        mock.requests()[1].query.as_deref(),
        Some("pageToken=page-two")
    );
    mock.shutdown().await;
}

#[tokio::test]
async fn active_stream_cancellation_and_truncation_terminate_once() {
    let mock = MockUpstream::start().await;
    let text = json!({"candidates":[{"content":{"role":"model","parts":[{"text":"hello"}]}}]});
    mock.push(
        Method::POST,
        "/v1beta/models/gemini-2.5-flash:streamGenerateContent",
        Reply::sse([SseEvent::data(text.to_string())]).hang_after(1),
    );
    let adapter =
        GeminiAdapter::with_endpoints(Arc::new(Vault::default()), endpoints(&mock)).unwrap();
    let cancel = CancellationToken::new();
    let mut response = adapter
        .send(
            attempt(account(Channel::ApiKey { workspace_id: None }), true),
            body(),
            cancel.clone(),
        )
        .await
        .unwrap();
    response.body.next().await.unwrap().unwrap();
    cancel.cancel();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(1), response.body.next())
            .await
            .unwrap(),
        Some(Err(ProviderError::Cancelled))
    ));
    assert!(response.body.next().await.is_none());
    mock.push(
        Method::POST,
        "/v1beta/models/gemini-2.5-flash:streamGenerateContent",
        Reply::sse([SseEvent::data(text.to_string())]),
    );
    let response = adapter
        .send(
            attempt(account(Channel::ApiKey { workspace_id: None }), true),
            body(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let events: Vec<_> = response
        .body
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .flat_map(|c| c.unwrap().events)
        .collect();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, StreamEvent::Error(_)))
            .count(),
        1
    );
    assert!(!events.iter().any(|e| matches!(e, StreamEvent::Stop(_))));
    mock.shutdown().await;
}

#[tokio::test]
async fn interactions_preserves_signed_tool_steps_multimodal_output_and_errors() {
    let mock = MockUpstream::start().await;
    let steps = json!([
        {"type":"function_call","call_id":"call-1","name":"weather","arguments":{"city":"Athens"},"signature":"interactions-signature"},
        {"type":"model_output","content":[{"type":"image","mime_type":"image/png","data":"AQID"}],"provider_metadata":{"retained":true}}
    ]);
    let reply = json!({"id":"interaction-one","model":"gemini-2.5-flash","status":"requires_action","steps":steps,"usage":{"total_input_tokens":20,"total_output_tokens":8,"total_cached_tokens":10,"total_thought_tokens":3}});
    let raw = Bytes::from(format!("  {reply}  "));
    mock.push(
        Method::POST,
        "/v1beta/interactions",
        Reply::bytes(StatusCode::OK, "application/json", raw.clone()),
    );
    let adapter =
        GeminiAdapter::with_endpoints(Arc::new(Vault::default()), endpoints(&mock)).unwrap();
    let owner = account(Channel::ApiKey { workspace_id: None });
    let body = || UpstreamBody::Passthrough {
        protocol: WireProtocol::GeminiInteractions,
        bytes: Bytes::from_static(br#"{"model":"gemini-2.5-flash","input":"weather"}"#),
        rewrite: PassthroughRewrite::default(),
    };
    let mut response = adapter
        .send(
            attempt(owner.clone(), false),
            body(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let chunk = response.body.next().await.unwrap().unwrap();
    assert_eq!(chunk.raw, raw);
    let native: Vec<_> = chunk
        .events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::ContentBlock {
                content: noli_gateway::canonical::ContentPart::ProviderNative { raw, .. },
                ..
            } => Some(raw.parse::<Value>().unwrap()),
            _ => None,
        })
        .collect();
    assert_eq!(native, steps.as_array().unwrap().clone());
    assert!(chunk.events.iter().any(|e| matches!(e, StreamEvent::Usage(u) if u.input == Count::Reported(10) && u.output == Count::Reported(8))));
    let error = json!({"event_type":"interaction.failed","interaction":{"error":{"code":"resource_exhausted","details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"0.5s"}]}}});
    mock.push(
        Method::POST,
        "/v1beta/interactions",
        Reply::chunked(
            "text/event-stream",
            format!("data: {error}\r\n\r\n")
                .bytes()
                .map(|b| Bytes::from(vec![b])),
        ),
    );
    let response = adapter
        .send(attempt(owner, true), body(), CancellationToken::new())
        .await
        .unwrap();
    let events: Vec<_> = response
        .body
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .flat_map(|c| c.unwrap().events)
        .collect();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(
                e,
                StreamEvent::Error(noli_gateway::canonical::GatewayError::Upstream {
                    class: ErrorClass::RateLimited,
                    retry_after_ms: Some(500),
                    ..
                })
            ))
            .count(),
        1
    );
    mock.shutdown().await;
}

async fn assert_native_nonstream_response(value: Value) {
    let mock = MockUpstream::start().await;
    let raw = Bytes::from(format!("  {value}\n"));
    mock.repeat(
        Method::POST,
        "/v1beta/models/gemini-2.5-flash:generateContent",
        Reply::bytes(StatusCode::OK, "application/json", raw.clone()),
    );
    let adapter =
        GeminiAdapter::with_endpoints(Arc::new(Vault::default()), endpoints(&mock)).unwrap();
    let response = adapter
        .send(
            attempt(account(Channel::ApiKey { workspace_id: None }), false),
            body(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let chunks = response.body.collect::<Vec<_>>().await;
    let chunk = chunks[0].as_ref().unwrap();
    assert_eq!(chunk.raw, raw);
    assert!(
        !chunk
            .events
            .iter()
            .any(|e| matches!(e, StreamEvent::Error(_)))
    );
    assert!(
        chunk
            .events
            .iter()
            .any(|e| matches!(e, StreamEvent::Usage(u) if u.input == Count::Reported(1)))
    );
    assert_eq!(
        chunk
            .events
            .iter()
            .filter(|e| matches!(e, StreamEvent::Stop(_)))
            .count(),
        1
    );
    // Translation retains the canonical codec's explicit representation check.
    let canonical = noli_gateway::protocol::parse_request(
        WireProtocol::GeminiGenerate,
        br#"{"contents":[]}"#,
        Some("gemini-2.5-flash"),
    )
    .unwrap();
    assert!(
        adapter
            .send(
                attempt(account(Channel::ApiKey { workspace_id: None }), false),
                UpstreamBody::Canonical(canonical),
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    mock.shutdown().await;
}

#[tokio::test]
async fn native_multiple_candidates_must_be_forwarded_losslessly() {
    assert_native_nonstream_response(json!({
        "candidates":[
            {"index":0,"content":{"role":"model","parts":[{"text":"one"}]},"finishReason":"STOP"},
            {"index":1,"content":{"role":"model","parts":[{"text":"two"}]},"finishReason":"STOP"}
        ],"usageMetadata":{"promptTokenCount":1,"candidatesTokenCount":2}
    }))
    .await;
}

#[tokio::test]
async fn native_safety_block_must_retain_prompt_feedback() {
    for candidates in [None, Some(json!([]))] {
        let mut value = json!({"promptFeedback":{"blockReason":"SAFETY","safetyRatings":[]},"usageMetadata":{"promptTokenCount":1}});
        if let Some(candidates) = candidates {
            value["candidates"] = candidates;
        }
        assert_native_nonstream_response(value).await;
    }
}

#[tokio::test]
async fn native_interactions_image_delta_must_not_be_terminal_error() {
    let image = json!({"type":"image","mime_type":"image/png","data":"aGVsbG8="});
    let steps = json!([{"type":"model_output","content":[
        {"type":"text","text":"before"}, image.clone(), {"type":"text","text":"after"}
    ]}]);
    let frames = [
        json!({"event_type":"interaction.created","interaction":{"id":"review","model":"gemini-3.1-flash-lite-image"}}),
        json!({"event_type":"step.start","index":0,"step":{"type":"model_output"}}),
        json!({"event_type":"step.delta","index":0,"delta":{"type":"text","text":"before"}}),
        json!({"event_type":"step.delta","index":0,"delta":image}),
        json!({"event_type":"step.delta","index":0,"delta":{"type":"text","text":"after"}}),
        json!({"event_type":"step.stop","index":0}),
        // Omit final steps to prove delta assembly, not just final replacement.
        json!({"event_type":"interaction.completed","interaction":{"id":"review","status":"completed"}}),
    ];
    let events = interactions_chunkings(&frames).await;
    assert!(!events.iter().any(|e| matches!(e, StreamEvent::Error(_))));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, StreamEvent::Stop(_)))
            .count(),
        1
    );
    assert!(events.iter().any(|e| matches!(e,
        StreamEvent::ContentBlock { content: noli_gateway::canonical::ContentPart::ProviderNative { raw, .. }, .. }
            if raw.parse::<Value>().unwrap() == steps[0]
    )));
}

#[tokio::test]
async fn interactions_terminal_error_is_independent_of_chunk_boundaries() {
    let events = interactions_chunkings(&[
        json!({"event_type":"interaction.created","interaction":{"id":"review"}}),
        json!({"event_type":"step.start","index":0,"step":{"type":"model_output"}}),
        json!({"event_type":"step.delta","index":0,"delta":{"type":"arguments_delta","arguments":"{}"}}),
        json!({"event_type":"step.stop","index":0}),
        json!({"event_type":"interaction.completed","interaction":{"id":"review","status":"completed"}}),
    ]).await;
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, StreamEvent::Error(_)))
            .count(),
        1
    );
    assert!(!events.iter().any(|e| matches!(e, StreamEvent::Stop(_))));
}

async fn interactions_chunkings(frames: &[Value]) -> Vec<StreamEvent> {
    let frames: Vec<Bytes> = frames
        .iter()
        .map(|v| Bytes::from(format!("data: {v}\r\n\r\n")))
        .collect();
    let raw: Vec<u8> = frames.iter().flat_map(|f| f.iter().copied()).collect();
    let chunkings = [
        vec![Bytes::from(raw.clone())],
        frames,
        raw.iter().map(|b| Bytes::copy_from_slice(&[*b])).collect(),
    ];
    let mock = MockUpstream::start().await;
    let adapter =
        GeminiAdapter::with_endpoints(Arc::new(Vault::default()), endpoints(&mock)).unwrap();
    let mut expected = None;
    for chunks in chunkings {
        mock.push(
            Method::POST,
            "/v1beta/interactions",
            Reply::chunked("text/event-stream", chunks).chunk_gap(Duration::from_millis(1)),
        );
        let body = UpstreamBody::Passthrough {
            protocol: WireProtocol::GeminiInteractions,
            bytes: Bytes::from_static(
                br#"{"model":"gemini-3.1-flash-lite-image","input":"draw a cat","stream":true}"#,
            ),
            rewrite: PassthroughRewrite::default(),
        };
        let mut ctx = attempt(account(Channel::ApiKey { workspace_id: None }), true);
        ctx.upstream_model = "gemini-3.1-flash-lite-image".into();
        ctx.timeouts = { let deadline = Instant::now() + Duration::from_secs(20); noli_gateway::provider::AttemptTimeouts { first_event: deadline, total: Some(deadline) } };
        let response = adapter
            .send(ctx, body, CancellationToken::new())
            .await
            .unwrap();
        let mut events = Vec::new();
        let mut received = Vec::new();
        for chunk in response.body.collect::<Vec<_>>().await {
            let chunk = chunk.unwrap();
            received.extend_from_slice(&chunk.raw);
            events.extend(chunk.events);
        }
        if !events.iter().any(|e| matches!(e, StreamEvent::Error(_))) {
            assert_eq!(received, raw);
        }
        if let Some(expected) = &expected {
            assert_eq!(&events, expected);
        } else {
            expected = Some(events);
        }
    }
    mock.shutdown().await;
    expected.unwrap()
}

#[tokio::test]
async fn subscription_accounts_are_rejected_without_dispatch() {
    let mock = MockUpstream::start().await;
    let adapter = GeminiAdapter::with_endpoints(Arc::new(Vault::default()), endpoints(&mock)).unwrap();
    let account = account(Channel::Subscription);
    assert!(adapter.capabilities(&account.record, "gemini-2.5-flash").is_none());
    assert!(adapter.discover(&account, &CancellationToken::new()).await.is_err());
    assert!(adapter.send(attempt(account, false), body(), CancellationToken::new()).await.is_err());
    assert!(mock.requests().is_empty());
    mock.shutdown().await;
}

#[tokio::test]
async fn native_interactions_remaining_multimedia_deltas_must_complete() {
    // AudioDelta, DocumentDelta and VideoDelta are documented in StepDeltaData:
    // https://ai.google.dev/api/interactions-api#Resource:StepDelta
    for (kind, mime, metadata) in [
        (
            "audio",
            "audio/wav",
            json!({"channels":2,"sample_rate":24000}),
        ),
        ("document", "application/pdf", json!({})),
        ("video", "video/mp4", json!({"resolution":"high"})),
    ] {
        let mut inline = metadata;
        inline["type"] = kind.into();
        inline["mime_type"] = mime.into();
        inline["data"] = "aGVsbG8=".into();
        let uri = json!({"type":kind,"mime_type":mime,"uri":"https://example.invalid/media"});
        let content = json!([
            {"type":"text","text":"before"}, inline.clone(), uri.clone(), {"type":"text","text":"after"}
        ]);
        let events = interactions_chunkings(&[
            json!({"event_type":"interaction.created","interaction":{"id":"media"}}),
            json!({"event_type":"step.start","index":0,"step":{"type":"model_output"}}),
            json!({"event_type":"step.delta","index":0,"delta":{"type":"text","text":"before"}}),
            json!({"event_type":"step.delta","index":0,"delta":inline}),
            json!({"event_type":"step.delta","index":0,"delta":uri}),
            json!({"event_type":"step.delta","index":0,"delta":{"type":"text","text":"after"}}),
            json!({"event_type":"step.stop","index":0}),
            json!({"event_type":"interaction.completed","interaction":{"id":"media","status":"completed","usage":{"total_input_tokens":5,"total_output_tokens":7}}}),
        ]).await;
        assert_interactions_native_step(&events, &json!({"type":"model_output","content":content}));
        assert!(events.iter().any(|e| matches!(e, StreamEvent::Usage(u) if u.input == Count::Reported(5) && u.output == Count::Reported(7))));
    }
}

#[tokio::test]
async fn native_interactions_thought_summaries_preserve_every_content_modality() {
    let content = [
        json!({"type":"text","text":"summary"}),
        json!({"type":"image","mime_type":"image/png","data":"AQID"}),
        json!({"type":"audio","mime_type":"audio/wav","data":"AQID","sample_rate":24000}),
        json!({"type":"document","mime_type":"application/pdf","uri":"https://example.invalid/doc"}),
        json!({"type":"video","mime_type":"video/mp4","uri":"https://example.invalid/video"}),
    ];
    let mut frames = vec![
        json!({"event_type":"interaction.created","interaction":{"id":"summary"}}),
        json!({"event_type":"step.start","index":0,"step":{"type":"thought"}}),
    ];
    frames.extend(content.iter().map(|part| json!({"event_type":"step.delta","index":0,"delta":{"type":"thought_summary","content":part}})));
    frames.extend([
        json!({"event_type":"step.delta","index":0,"delta":{"type":"thought_signature","signature":"summary-signature"}}),
        json!({"event_type":"step.stop","index":0}),
        json!({"event_type":"interaction.completed","interaction":{"id":"summary","status":"completed"}}),
    ]);
    let events = interactions_chunkings(&frames).await;
    assert_interactions_native_step(
        &events,
        &json!({"type":"thought","summary":content,"signature":"summary-signature"}),
    );
}

#[tokio::test]
async fn native_interactions_provider_deltas_do_not_require_canonical_representation() {
    let deltas = [
        json!({"type":"text_annotation_delta","annotations":[{"type":"citation","source":"native"}]}),
        json!({"type":"code_execution_result","result":{"stdout":"ok"},"is_error":false}),
        json!({"type":"provider_native_delta","opaque":{"unchanged":[1,2,3]}}),
    ];
    let mut frames = vec![
        json!({"event_type":"interaction.created","interaction":{"id":"native"}}),
        json!({"event_type":"step.start","index":0,"step":{"type":"model_output"}}),
    ];
    frames.extend(
        deltas
            .iter()
            .map(|delta| json!({"event_type":"step.delta","index":0,"delta":delta})),
    );
    frames.extend([
        json!({"event_type":"step.stop","index":0}),
        json!({"event_type":"interaction.completed","interaction":{"id":"native","status":"completed"}}),
    ]);
    let events = interactions_chunkings(&frames).await;
    assert_interactions_native_step(&events, &json!({"type":"model_output","content":deltas}));
}

fn assert_interactions_native_step(events: &[StreamEvent], expected: &Value) {
    assert!(!events.iter().any(|e| matches!(e, StreamEvent::Error(_))));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, StreamEvent::Stop(_)))
            .count(),
        1
    );
    assert!(events.iter().any(|e| matches!(e,
        StreamEvent::ContentBlock { content: noli_gateway::canonical::ContentPart::ProviderNative { raw, .. }, .. }
            if raw.parse::<Value>().unwrap() == *expected
    )));
}

#[tokio::test]
async fn interactions_cross_protocol_content_rejects_before_dispatch() {
    let mock = MockUpstream::start().await;
    let adapter =
        GeminiAdapter::with_endpoints(Arc::new(Vault::default()), endpoints(&mock)).unwrap();
    let caps = noli_gateway::provider::gemini::generate::capabilities("gemini-2.5-flash").unwrap();
    let native = Bytes::from_static(
        br#"{"model":"gemini-2.5-flash","input":"generate media","stream":true}"#,
    );
    for target in [
        WireProtocol::OpenAiChat,
        WireProtocol::OpenAiResponses,
        WireProtocol::AnthropicMessages,
        WireProtocol::GeminiGenerate,
    ] {
        assert!(
            noli_gateway::translate::translate_request(
                WireProtocol::GeminiInteractions,
                target,
                native.clone(),
                None,
                &caps
            )
            .is_err()
        );
    }
    let mut request = noli_gateway::protocol::parse_request(
        WireProtocol::GeminiGenerate,
        br#"{"contents":[]}"#,
        Some("gemini-2.5-flash"),
    )
    .unwrap();
    request.messages.push(noli_gateway::canonical::Message {
        role: noli_gateway::canonical::Role::Assistant,
        content: vec![noli_gateway::canonical::ContentPart::ProviderNative {
            protocol: WireProtocol::GeminiInteractions,
            raw: noli_gateway::canonical::RawJson::from_string(
                json!({"type":"model_output","content":[{"type":"audio","data":"AQID"}]})
                    .to_string(),
            )
            .unwrap(),
        }],
    });
    assert!(
        adapter
            .send(
                attempt(account(Channel::ApiKey { workspace_id: None }), true),
                UpstreamBody::Canonical(request),
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert!(mock.requests().is_empty());
    mock.shutdown().await;
}

#[tokio::test]
async fn unsupported_gemini_operations_never_dispatch_generation() {
    let mock = MockUpstream::start().await;
    let adapter =
        GeminiAdapter::with_endpoints(Arc::new(Vault::default()), endpoints(&mock)).unwrap();
    for operation in [
        noli_gateway::provider::UpstreamOperation::CountTokens,
        noli_gateway::provider::UpstreamOperation::ResponsesCompact,
    ] {
        let mut ctx = attempt(account(Channel::ApiKey { workspace_id: None }), true);
        ctx.operation = operation;
        assert!(matches!(
            adapter.send(ctx, body(), CancellationToken::new()).await,
            Err(ProviderError::Unsupported(_))
        ));
    }
    assert!(mock.requests().is_empty());
    mock.shutdown().await;
}
