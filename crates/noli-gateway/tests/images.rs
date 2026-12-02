#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[allow(dead_code)]
mod support;
use base64::Engine;
use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, Method, StatusCode};
use noli_gateway::{
    accounts::{AccountRecord, AccountState, SecretSyncScope},
    auth::{AccessGrant, AuthHeader, SecretRef},
    canonical::{GatewayError, MediaSource, StreamEvent, WireProtocol},
    ids::{AccountId, AttemptId, MachineId, RequestId},
    images::{
        ImageMode, ImageOperation, ImageProcessor, ImageRequest, ImageSurface, MediaLimits,
        MediaStore, check_provider, check_surface, tool_surface,
    },
    ledger::store::GatewayStore,
    provider::{
        AccountCtx, AttemptCtx, Channel, ModelCapabilities, PassthroughRewrite, ProviderAdapter,
        ProviderFamily, UpstreamBody, UpstreamOperation, UpstreamResponse,
        openai::{OpenAiAdapter, OpenAiEndpoints},
    },
};
use serde_json::{Value, json};
use std::sync::Arc;
use support::mock_upstream::{MockUpstream, Reply, SseEvent};
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfixture";
fn encoded() -> String {
    base64::engine::general_purpose::STANDARD.encode(PNG)
}
fn context(subscription: bool) -> AttemptCtx {
    let id = AccountId::generate();
    let access = AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Bearer("image-fixture".to_owned().into()),
    expires_ms: None,  };
    AttemptCtx { request: RequestId::generate(),
    attempt: AttemptId::generate(),
    operation: UpstreamOperation::ImageGenerations,
    native_tools: Default::default(),
    stream: false,
    client_frames: None,
    session: None,
    caller: None,
    native: None,
    input_accepted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    account: AccountCtx {
        record: AccountRecord {
            id: id.clone(),
            family: ProviderFamily::OpenAi,
            channel: if subscription {
                Channel::Subscription
            } else {
                Channel::ApiKey { workspace_id: None }
            },
            label: "Images".into(),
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
    upstream_model: "gpt-image-1".into(),
    proxy: None,
    extra_headers: HeaderMap::new(), timeouts: { let deadline = Instant::now() + Duration::from_secs(10); noli_gateway::provider::AttemptTimeouts { first_event: deadline, total: Some(deadline) } }, progress: Default::default(),  }
}
fn adapter(mock: &MockUpstream) -> OpenAiAdapter {
    OpenAiAdapter::with_endpoints(OpenAiEndpoints { api: format!("{}/v1/", mock.base_url()).parse().unwrap() })
    .unwrap()
}
fn processor() -> (tempfile::TempDir, ImageProcessor) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let images = ImageProcessor::new(store, MediaLimits::default()).unwrap();
    (dir, images)
}
async fn consume(mut response: UpstreamResponse) -> (Vec<u8>, Vec<StreamEvent>) {
    let mut raw = Vec::new();
    let mut events = Vec::new();
    while let Some(chunk) = response.body.next().await {
        let chunk = chunk.unwrap();
        raw.extend_from_slice(&chunk.raw);
        events.extend(chunk.events);
    }
    (raw, events)
}
fn stored(events: &[StreamEvent]) -> &str {
    events
        .iter()
        .find_map(|event| match event {
            StreamEvent::ImageOutput { media, .. } => match &media.source {
                MediaSource::Stored { media_id, .. } => Some(media_id.as_str()),
                _ => None,
            },
            _ => None,
        })
        .expect("stored image")
}
#[tokio::test]
async fn generations_openai_preserve_options_and_store_output() {
        let mock = MockUpstream::start().await;
        let expected = json!({"created":1,"data":[{"b64_json":encoded(),"revised_prompt":"a blue square"}],"usage":{"input_tokens":7,"output_tokens":9}});
        mock.push(
            Method::POST,
            "/v1/images/generations",
            Reply::json(StatusCode::OK, &expected),
        );
        let ctx = context(false);
        let (_dir, images) = processor();
        let req = ImageRequest::from_json(
            ImageOperation::Generations,
            br#"{"model":"gpt-image-1","prompt":"square","quality":"low","user":"unchanged"}"#,
        )
        .unwrap();
        let cancel = CancellationToken::new();
        let response = adapter(&mock)
            .send(ctx.clone(), UpstreamBody::Images(req), cancel.clone())
            .await
            .unwrap();
        let (raw, events) = consume(images.wrap(
            ctx.request.clone(),
            ctx.attempt,
            WireProtocol::OpenAiResponses,
            false,
            response,
            cancel,
        ))
        .await;
        assert_eq!(serde_json::from_slice::<Value>(&raw).unwrap(), expected);
        assert_eq!(
            images
                .media()
                .get(&ctx.request, stored(&events), i64::MIN)
                .unwrap(),
            Some(PNG.to_vec())
        );
        let requests = mock.requests();
        let sent: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(sent["quality"], "low");
        assert_eq!(sent["user"], "unchanged");
        assert_eq!(events.iter().filter(|e| e.is_terminal()).count(), 1);
        mock.shutdown().await;
}

#[tokio::test]
async fn metered_image_adapter_rejects_subscription_discovery_and_endpoints() {
    use noli_gateway::provider::ProviderError;
    let mock = MockUpstream::start().await;
    let adapter = adapter(&mock);
    let ctx = context(true);
    assert!(adapter.capabilities(&ctx.account.record, "gpt-image-1").is_none());
    assert!(matches!(adapter.discover(&ctx.account, &CancellationToken::new()).await,
        Err(ProviderError::Unsupported(_))));
    for (operation, upstream) in [
        (ImageOperation::Generations, UpstreamOperation::ImageGenerations),
        (ImageOperation::Edits, UpstreamOperation::ImageEdits),
    ] {
        let body = serde_json::to_vec(&json!({"model":"gpt-image-1","prompt":"blue","image":format!("data:image/png;base64,{}", encoded())})).unwrap();
        let request = ImageRequest::from_json(operation, &body).unwrap();
        let mut attempt = ctx.clone();
        attempt.operation = upstream;
        assert!(matches!(adapter.send(attempt, UpstreamBody::Images(request), CancellationToken::new()).await,
            Err(ProviderError::Unsupported(_))));
    }
    assert!(mock.requests().is_empty(), "the metered adapter must never reach a subscription endpoint");
}
#[tokio::test]
async fn multipart_edits_preserve_files_mask_and_fields() {
    let mut body = b"--boundary\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\ngpt-image-1\r\n--boundary\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\nblue\r\n".to_vec();
    for name in ["image[]", "mask"] {
        body.extend_from_slice(format!("--boundary\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"../../outside.png\"\r\nContent-Type: image/png\r\n\r\n").as_bytes());
        body.extend_from_slice(PNG);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(b"--boundary--\r\n");
    let req = ImageRequest::parse(
        ImageOperation::Edits,
        "multipart/form-data; boundary=boundary",
        body.into(),
    )
    .await
    .unwrap();
    let mock = MockUpstream::start().await;
    mock.push(
        Method::POST,
        "/v1/images/edits",
        Reply::json(
            StatusCode::OK,
            &json!({"created":1,"data":[{"b64_json":encoded()}]}),
        ),
    );
    let mut ctx = context(false);
    ctx.operation = UpstreamOperation::ImageEdits;
    let (_dir, images) = processor();
    let cancel = CancellationToken::new();
    let response = adapter(&mock)
        .send(ctx.clone(), UpstreamBody::Images(req), cancel.clone())
        .await
        .unwrap();
    let (_, events) = consume(images.wrap(
        ctx.request,
        ctx.attempt,
        WireProtocol::OpenAiResponses,
        false,
        response,
        cancel,
    ))
    .await;
    stored(&events);
    let requests = mock.requests();
    let wire = &requests[0].body;
    assert!(wire.windows(PNG.len()).filter(|w| *w == PNG).count() == 2);
    assert!(!String::from_utf8_lossy(wire).contains("outside.png"));
    assert!(String::from_utf8_lossy(wire).contains("name=\"mask\""));
    mock.shutdown().await;
}
#[test]
fn disabled_surfaces_and_provider_capabilities_fail_closed() {
    for surface in [
        ImageSurface::Generations,
        ImageSurface::Edits,
        ImageSurface::Chat,
        ImageSurface::Responses,
        ImageSurface::Gemini,
    ] {
        let error = check_surface(ImageMode::Disabled, surface).unwrap_err();
        assert_eq!(
            noli_gateway::protocol::encode_error(WireProtocol::OpenAiResponses, &error).0,
            404
        );
        assert!(check_surface(ImageMode::Passthrough, surface).is_ok());
        assert_eq!(
            check_surface(ImageMode::EndpointsOnly, surface).is_ok(),
            matches!(surface, ImageSurface::Generations | ImageSurface::Edits)
        );
    }
    let mut account = context(false).account.record;
    account.family = ProviderFamily::Anthropic;
    assert!(
        check_provider(
            ImageSurface::Generations,
            &account,
            &ModelCapabilities {
                image_out: true,
                ..Default::default()
            },
            "claude"
        )
        .is_err()
    );
}

#[test]
fn gemini_image_eligibility_excludes_retired_subscription_channels() {
    let mut account = context(false).account.record;
    account.family = ProviderFamily::Gemini;
    let capabilities = ModelCapabilities { image_out: true, ..Default::default() };
    for channel in [Channel::GeminiCli, Channel::Antigravity, Channel::Subscription] {
        account.channel = channel;
        assert!(check_provider(ImageSurface::Gemini, &account, &capabilities, "gemini-image").is_err());
    }
    account.channel = Channel::ApiKey { workspace_id: None };
    assert!(check_provider(ImageSurface::Gemini, &account, &capabilities, "gemini-image").is_ok());
}
#[tokio::test]
async fn unsupported_image_model_never_dispatches() {
    let mock = MockUpstream::start().await;
    let mut ctx = context(false);
    ctx.upstream_model = "gpt-3.5-turbo".into();
    let req = ImageRequest::from_json(
        ImageOperation::Generations,
        br#"{"model":"gpt-3.5-turbo","prompt":"blue"}"#,
    )
    .unwrap();
    assert!(
        adapter(&mock)
            .send(ctx, UpstreamBody::Images(req), CancellationToken::new())
            .await
            .is_err()
    );
    assert!(mock.requests().is_empty());
    mock.shutdown().await;
}
#[tokio::test]
async fn oversize_response_rejected_before_client_bytes_and_input_bounded() {
    let mock = MockUpstream::start().await;
    mock.push(
        Method::POST,
        "/v1/images/generations",
        Reply::json(StatusCode::OK, &json!({"data":[{"b64_json":encoded()}]})),
    );
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let images = ImageProcessor::new(
        store,
        MediaLimits {
            max_image_bytes: 8,
            max_response_bytes: 256,
            ..Default::default()
        },
    )
    .unwrap();
    let req =
        ImageRequest::from_json(ImageOperation::Generations, br#"{"prompt":"blue"}"#).unwrap();
    let ctx = context(false);
    let cancel = CancellationToken::new();
    let response = adapter(&mock)
        .send(ctx.clone(), UpstreamBody::Images(req), cancel.clone())
        .await
        .unwrap();
    let (raw, events) = consume(images.wrap(
        ctx.request,
        ctx.attempt,
        WireProtocol::OpenAiResponses,
        false,
        response,
        cancel,
    ))
    .await;
    assert!(raw.is_empty());
    assert!(matches!(
        &events[..],
        [StreamEvent::Error(GatewayError::PayloadTooLarge { .. })]
    ));
    assert!(matches!(
        ImageRequest::from_json(
            ImageOperation::Generations,
            &vec![b' '; 32 * 1024 * 1024 + 1]
        ),
        Err(GatewayError::PayloadTooLarge { .. })
    ));
    mock.shutdown().await;
}
#[test]
fn retention_enforces_bytes_count_expiry_and_restart_scope() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let limits = MediaLimits {
        max_image_bytes: 64,
        max_response_bytes: 128,
        max_total_bytes: 64,
        max_files: 2,
        retention_ms: 86_400_000,
    };
    let media = MediaStore::open(store.clone(), limits).unwrap();
    let req = RequestId::generate();
    let att = AttemptId::generate();
    let now = noli_gateway::auth::lifecycle::now_ms();
    let one = media.put(&req, &att, PNG, "image/png", now).unwrap();
    media.put(&req, &att, PNG, "image/png", now + 1).unwrap();
    let three = media.put(&req, &att, PNG, "image/png", now + 2).unwrap();
    let id = |item: &noli_gateway::images::StoredImage| match &item.media.source {
        MediaSource::Stored { media_id, .. } => media_id.clone(),
        _ => panic!(),
    };
    assert!(media.get(&req, &id(&one), now + 3).unwrap().is_none());
    assert!(
        media
            .get(&RequestId::generate(), &id(&three), now + 3)
            .unwrap()
            .is_none()
    );
    assert!(media.get(&req, "../gateway.db", now + 3).unwrap().is_none());
    drop(media);
    let media = MediaStore::open(store, limits).unwrap();
    assert!(media.get(&req, &id(&three), now + 3).unwrap().is_some());
    media.prune(now + limits.retention_ms + 3).unwrap();
    assert_eq!(
        std::fs::read_dir(dir.path().join("gateway/media"))
            .unwrap()
            .count(),
        0
    );
}

// PERFORMANCE.md §5/§11: retention filters expiry in SQL through an index, an
// idle prune writes nothing, and expired media are deleted in one transaction.
#[test]
fn prune_filters_expiry_in_sql_and_deletes_in_one_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let limits = MediaLimits { retention_ms: 100_000, ..MediaLimits::default() };
    let media = MediaStore::open(store.clone(), limits).unwrap();
    let (req, att) = (RequestId::generate(), AttemptId::generate());
    let now = noli_gateway::auth::lifecycle::now_ms();
    for offset in 0..4 {
        media.put(&req, &att, PNG, "image/png", now + offset * 10).unwrap();
    }
    let revision = store.revision();
    media.prune(now + 500).unwrap();
    assert_eq!(store.revision(), revision, "nothing expired: no write");
    media.prune(now + 100_025).unwrap();
    assert_eq!(store.revision(), revision + 1, "three expired rows, one transaction");
    let left = store.read_blocking(|conn| conn.query_row("SELECT count(*) FROM image_media", [], |r| r.get::<_, i64>(0)).map_err(|e| noli_gateway::store::StoreError::Database(e.to_string()))).unwrap();
    assert_eq!(left, 1);
    assert_eq!(std::fs::read_dir(dir.path().join("gateway/media")).unwrap().count(), 1);
    let plan: Vec<String> = store.read_blocking(|conn| {
        conn.prepare("EXPLAIN QUERY PLAN SELECT id FROM image_media WHERE expires_ms<=?1")
            .and_then(|mut stmt| stmt.query_map([0_i64], |r| r.get::<_, String>(3))?.collect())
            .map_err(|e| noli_gateway::store::StoreError::Database(e.to_string()))
    }).unwrap();
    assert!(plan.iter().any(|step| step.contains("image_media_expiry")), "{plan:?}");
}
#[tokio::test]
async fn responses_and_chat_image_tools_passthrough_with_stored_final_only() {
    for protocol in [WireProtocol::OpenAiResponses, WireProtocol::OpenAiChat] {
        let mock = MockUpstream::start().await;
        let mut ctx = context(false);
        ctx.operation = UpstreamOperation::Generate;
        ctx.upstream_model = "gpt-5.4".into();
        let request = if protocol == WireProtocol::OpenAiChat {
            json!({"model":"gpt-5.4","messages":[{"role":"user","content":"blue"}],"tools":[{"type":"image_generation","quality":"low"}]})
        } else {
            json!({"model":"gpt-5.4","input":"blue","tools":[{"type":"image_generation","quality":"low"}]})
        };
        let response = if protocol == WireProtocol::OpenAiChat {
            json!({"id":"chat","model":"gpt-5.4","choices":[{"index":0,"message":{"role":"assistant","content":"done","images":[{"image_url":{"url":format!("data:image/png;base64,{}",encoded())}}]},"finish_reason":"stop"}]})
        } else {
            json!({"id":"resp","model":"gpt-5.4","status":"completed","output":[{"id":"img","type":"image_generation_call","status":"completed","result":encoded()}]})
        };
        mock.push(
            Method::POST,
            if protocol == WireProtocol::OpenAiChat {
                "/v1/chat/completions"
            } else {
                "/v1/responses"
            },
            Reply::json(StatusCode::OK, &response),
        );
        let raw = Bytes::from(request.to_string());
        let parsed = noli_gateway::protocol::parse_request(protocol, &raw, None).unwrap();
        assert!(tool_surface(protocol, &parsed).unwrap().is_some());
        let (_dir, images) = processor();
        let cancel = CancellationToken::new();
        let upstream = adapter(&mock)
            .send(
                ctx.clone(),
                UpstreamBody::Passthrough {
                    protocol,
                    bytes: raw,
                    rewrite: PassthroughRewrite::default(),
                },
                cancel.clone(),
            )
            .await
            .unwrap();
        let (raw, events) =
            consume(images.wrap(ctx.request, ctx.attempt, protocol, false, upstream, cancel)).await;
        assert_eq!(serde_json::from_slice::<Value>(&raw).unwrap(), response);
        stored(&events);
        let mut assembler = noli_gateway::protocol::ResponseAssembler::default();
        for event in &events {
            assembler.push(event).unwrap();
        }
        let assembled = assembler.finish().unwrap();
        assert!(assembled.content.iter().any(|content| matches!(
            content,
            noli_gateway::canonical::ContentPart::Image {
                source: MediaSource::Stored { .. },
                ..
            }
        )));
        if protocol == WireProtocol::OpenAiChat {
            assert!(assembled.content.iter().any(|content| matches!(content,noli_gateway::canonical::ContentPart::Text {text,..} if text == "done")));
        }
        assert_eq!(
            serde_json::from_slice::<Value>(&mock.requests()[0].body).unwrap()["tools"],
            request["tools"]
        );
        mock.shutdown().await;
    }
}
#[tokio::test]
async fn image_stream_partial_previews_do_not_duplicate_final_attachment() {
    let mock = MockUpstream::start().await;
    let mut ctx = context(false);
    ctx.stream = true;
    mock.push(Method::POST,"/v1/images/generations",Reply::sse([SseEvent::data(json!({"type":"image_generation.partial_image","b64_json":encoded(),"partial_image_index":0}).to_string()),SseEvent::data(json!({"type":"image_generation.completed","b64_json":encoded(),"usage":{"output_tokens":7}}).to_string())]));
    let req = ImageRequest::from_json(
        ImageOperation::Generations,
        br#"{"prompt":"blue","stream":true}"#,
    )
    .unwrap();
    let (_dir, images) = processor();
    let cancel = CancellationToken::new();
    let response = adapter(&mock)
        .send(ctx.clone(), UpstreamBody::Images(req), cancel.clone())
        .await
        .unwrap();
    let (raw, events) = consume(images.wrap(
        ctx.request,
        ctx.attempt,
        WireProtocol::OpenAiResponses,
        true,
        response,
        cancel,
    ))
    .await;
    assert!(String::from_utf8(raw).unwrap().contains("partial_image"));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, StreamEvent::ImageOutput { .. }))
            .count(),
        1
    );
    mock.shutdown().await;
}
#[tokio::test]
#[ignore = "requires explicit paid OpenAI image opt-in"]
async fn live_openai_image() {
    assert!(
        std::env::var("NOLI_GW_LIVE_OPENAI_IMAGE").as_deref() == Ok("1")
            && std::env::var_os("CI").is_none(),
        "explicit live image opt-in required outside CI"
    );
    let mut ctx = context(false);
    ctx.access.header = AuthHeader::Bearer(zeroize::Zeroizing::new(
        std::env::var("NOLI_GW_LIVE_OPENAI_API_KEY").expect("live credential required"),
    ));
    ctx.account.access = ctx.access.clone();
    ctx.timeouts = { let deadline = Instant::now() + Duration::from_secs(180); noli_gateway::provider::AttemptTimeouts { first_event: deadline, total: Some(deadline) } };
    let req=ImageRequest::from_json(ImageOperation::Generations,br#"{"model":"gpt-image-1","prompt":"A plain blue square","quality":"low","size":"1024x1024","n":1}"#).unwrap();
    let (_dir, images) = processor();
    let cancel = CancellationToken::new();
    let response = OpenAiAdapter::new()
        .unwrap()
        .send(ctx.clone(), UpstreamBody::Images(req), cancel.clone())
        .await
        .unwrap();
    let (_, events) = consume(images.wrap(
        ctx.request,
        ctx.attempt,
        WireProtocol::OpenAiResponses,
        false,
        response,
        cancel,
    ))
    .await;
    stored(&events);
}

#[derive(Default)]
struct EmptyVault;
#[async_trait::async_trait]
impl noli_gateway::auth::CredentialVault for EmptyVault {
    async fn get(
        &self,
        _: &SecretRef,
    ) -> Result<Option<noli_gateway::auth::SecretMaterial>, noli_gateway::auth::VaultError> {
        Ok(None)
    }
    async fn put(
        &self,
        _: &SecretRef,
        _: &noli_gateway::auth::SecretMaterial,
    ) -> Result<(), noli_gateway::auth::VaultError> {
        Ok(())
    }
    async fn put_if(&self, _: &SecretRef, _: &noli_gateway::auth::SecretMaterial, _: noli_gateway::auth::RejectionCheck) -> Result<bool, noli_gateway::auth::VaultError> {
        unreachable!("empty non-OAuth fixture cannot rotate credentials")
    }
    async fn delete(&self, _: &SecretRef) -> Result<(), noli_gateway::auth::VaultError> {
        Ok(())
    }
}

#[tokio::test]
async fn gemini_generation_and_edit_use_native_channel_and_preserve_usage() {
    use noli_gateway::provider::gemini::{GeminiAdapter, GeminiEndpoints};
    for operation in [ImageOperation::Generations, ImageOperation::Edits] {
        for streaming in [false, true] {
            let mock = MockUpstream::start().await;
            mock.push(Method::POST, "/v1beta/models/gemini-2.5-flash-image:generateContent", Reply::json(StatusCode::OK, &json!({"candidates":[{"content":{"role":"model","parts":[{"inlineData":{"mimeType":"image/png","data":encoded()}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":8}})));
            let url: url::Url = mock.base_url().parse().unwrap();
            let adapter = GeminiAdapter::with_endpoints(
                Arc::new(EmptyVault),
                GeminiEndpoints {
                    api: url.clone(),
                    vertex: Some(url),
                },
            )
            .unwrap();
            let mut ctx = context(false);
            ctx.account.record.family = ProviderFamily::Gemini;
            ctx.upstream_model = "gemini-2.5-flash-image".into();
            ctx.operation = match operation {
                ImageOperation::Generations => UpstreamOperation::ImageGenerations,
                ImageOperation::Edits => UpstreamOperation::ImageEdits,
            };
            ctx.stream = streaming;
            let mut value = json!({"model":ctx.upstream_model,"prompt":"blue","stream":streaming});
            if operation == ImageOperation::Edits {
                value["images"] =
                    json!([{"image_url":format!("data:image/png;base64,{}",encoded())}]);
            }
            let request = ImageRequest::from_json(operation, value.to_string().as_bytes()).unwrap();
            let (_dir, images) = processor();
            let cancel = CancellationToken::new();
            let response = adapter
                .send(ctx.clone(), UpstreamBody::Images(request), cancel.clone())
                .await
                .unwrap();
            assert_eq!(
                response.headers[http::header::CONTENT_TYPE],
                if streaming {
                    "text/event-stream"
                } else {
                    "application/json"
                }
            );
            assert!(!response.headers.contains_key(http::header::CONTENT_LENGTH));
            let (raw, events) = consume(images.wrap(
                ctx.request,
                ctx.attempt,
                WireProtocol::GeminiGenerate,
                streaming,
                response,
                cancel,
            ))
            .await;
            let value: Value = if streaming {
                let wire = std::str::from_utf8(&raw).unwrap();
                assert!(wire.starts_with("event: image_"));
                serde_json::from_str(
                    wire.lines()
                        .find_map(|line| line.strip_prefix("data: "))
                        .unwrap(),
                )
                .unwrap()
            } else {
                serde_json::from_slice(&raw).unwrap()
            };
            assert_eq!(value["data"][0]["b64_json"], encoded());
            assert_eq!(value["usageMetadata"]["promptTokenCount"], 5);
            stored(&events);
            let wire: Value = serde_json::from_slice(&mock.requests()[0].body).unwrap();
            assert_eq!(
                wire["generationConfig"]["responseModalities"],
                json!(["TEXT", "IMAGE"])
            );
            assert_eq!(
                wire["contents"][0]["parts"].as_array().unwrap().len(),
                if operation == ImageOperation::Edits {
                    2
                } else {
                    1
                }
            );
            mock.shutdown().await;
        }
    }
}

#[tokio::test]
async fn cancelled_processor_drops_upstream_and_creates_no_media() {
    let (dir, images) = processor();
    let cancel = CancellationToken::new();
    let response = UpstreamResponse {
        status: 200,
        headers: HeaderMap::new(),
        body: futures::stream::pending().boxed(),
    };
    let mut response = images.wrap(
        RequestId::generate(),
        AttemptId::generate(),
        WireProtocol::OpenAiResponses,
        true,
        response,
        cancel.clone(),
    );
    cancel.cancel();
    assert!(matches!(
        response.body.next().await,
        Some(Err(noli_gateway::provider::ProviderError::Cancelled))
    ));
    assert!(response.body.next().await.is_none());
    assert_eq!(
        std::fs::read_dir(dir.path().join("gateway/media"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn image_output_validation_preserves_websocket_frame_boundaries() {
    let (_dir, images) = processor();
    let frames=[json!({"type":"response.output_item.done","output_index":0,"item":{"id":"img","type":"image_generation_call","result":encoded()}}).to_string(),json!({"type":"response.completed","response":{"output":[{"id":"img","type":"image_generation_call","result":encoded()}]}}).to_string()];
    let chunks = frames
        .iter()
        .enumerate()
        .map(|(index, frame)| {
            Ok(noli_gateway::provider::UpstreamChunk {
                raw: Bytes::from(frame.clone()),
                events: if index == 1 {
                    smallvec::smallvec![StreamEvent::Stop(
                        noli_gateway::canonical::StopReason::EndTurn
                    )]
                } else {
                    smallvec::SmallVec::new()
                },
            })
        })
        .collect::<Vec<_>>();
    let response = UpstreamResponse {
        status: 200,
        headers: HeaderMap::new(),
        body: futures::stream::iter(chunks).boxed(),
    };
    let mut response = images.wrap(
        RequestId::generate(),
        AttemptId::generate(),
        WireProtocol::OpenAiResponses,
        true,
        response,
        CancellationToken::new(),
    );
    for frame in frames {
        assert_eq!(response.body.next().await.unwrap().unwrap().raw, frame);
    }
    assert!(response.body.next().await.is_none());
}

#[test]
fn gemini_response_modalities_activate_image_policy() {
    for key in ["responseModalities", "response_modalities"] {
        for image in [false, true] {
            let mut input = json!({"contents":[{"role":"user","parts":[{"text":"blue"}]}],"generationConfig":{}});
            input["generationConfig"][key] = if image {
                json!(["TEXT", "IMAGE"])
            } else {
                json!(["TEXT"])
            };
            let canonical = noli_gateway::protocol::parse_request(
                WireProtocol::GeminiGenerate,
                input.to_string().as_bytes(),
                Some("gemini-2.5-flash-image"),
            )
            .unwrap();
            let surface = tool_surface(WireProtocol::GeminiGenerate, &canonical).unwrap();
            assert_eq!(surface, image.then_some(ImageSurface::Gemini));
            if let Some(surface) = surface {
                assert!(check_surface(ImageMode::Disabled, surface).is_err());
            }
        }
    }
}

#[tokio::test]
async fn invalid_second_output_does_not_persist_first_or_leak_remote_urls() {
    for second in [
        json!({"b64_json":"invalid!"}),
        json!({"url":"http://127.0.0.1/private"}),
    ] {
        let (dir, images) = processor();
        let payload = json!({"data":[{"b64_json":encoded()},second]});
        let response = UpstreamResponse {
            status: 200,
            headers: HeaderMap::new(),
            body: futures::stream::iter([Ok(noli_gateway::provider::UpstreamChunk {
                raw: payload.to_string().into(),
                events: smallvec::smallvec![StreamEvent::Stop(
                    noli_gateway::canonical::StopReason::EndTurn
                )],
            })])
            .boxed(),
        };
        let (raw, events) = consume(images.wrap(
            RequestId::generate(),
            AttemptId::generate(),
            WireProtocol::OpenAiResponses,
            false,
            response,
            CancellationToken::new(),
        ))
        .await;
        assert!(raw.is_empty());
        assert!(matches!(&events[..], [StreamEvent::Error(_)]));
        assert_eq!(
            std::fs::read_dir(dir.path().join("gateway/media"))
                .unwrap()
                .count(),
            0
        );
    }
}

#[tokio::test]
async fn stored_image_usage_is_normalized_and_priced_by_durable_ledger() {
    use noli_gateway::{
        accounts::AccountStore,
        caller::{CallerIdentity, CallerKind, Component, TokenScope},
        ledger::{
            AttemptOutcome, AttemptStatus, Ledger, NewAttempt, NewRequest, RequestOutcome,
            RequestStatus,
        },
        policy::ScheduleMode,
        pricing::{
            Pricing, Rates,
            normalize::{Applicability, Counter, UsageApplicability, account},
        },
        router::ReasonCode,
    };
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let images = ImageProcessor::new(store.clone(), MediaLimits::default()).unwrap();
    let mock = MockUpstream::start().await;
    let ctx = context(false);
    store.upsert(ctx.account.record.clone()).unwrap();
    Pricing::new(store.clone())
        .set(
            "openai/gpt-image-1".into(),
            Rates {
                input: Some(1.0),
                output: Some(2.0),
                image: Some(0.04),
                ..Default::default()
            },
            0,
            0,
        )
        .unwrap();
    let now = noli_gateway::auth::lifecycle::now_ms();
    store
        .begin_request(NewRequest {
            id: ctx.request.clone(),
            origin: MachineId::new("local"),
            caller: CallerIdentity {
                machine: MachineId::new("local"),
                kind: CallerKind::Background {
                    component: Component::ThreadTitle,
                    task_id: "image-fixture".into(),
                },
                scope: TokenScope {
                    models: None,
                    budget_usd_micros: None,
                    expires_ms: i64::MAX,
                },
            },
            subagent_hint: None,
            project_id: None,
            fleet_project_id: None,
            client_protocol: WireProtocol::OpenAiResponses,
            requested_model: ctx.upstream_model.clone(),
            resolved_model: None,
            created_ms: now,
        })
        .await
        .unwrap();
    store
        .begin_attempt(NewAttempt {
            id: ctx.attempt.clone(),
            request: ctx.request.clone(),
            n: 1,
            account: ctx.account.record.id.clone(),
            provider: ctx.account.record.family,
            channel: ctx.account.record.channel.clone(),
            upstream_model: ctx.upstream_model.clone(),
            upstream_protocol: WireProtocol::OpenAiResponses,
            route_reason: ReasonCode::ColdPick(ScheduleMode::Balanced),
            injected_tools: Vec::new(),
            started_ms: now,
        })
        .await
        .unwrap();
    mock.push(
        Method::POST,
        "/v1/images/generations",
        Reply::json(
            StatusCode::OK,
            &json!({"data":[{"b64_json":encoded()}],"usage":{"input_tokens":7,"output_tokens":93}}),
        ),
    );
    let response = adapter(&mock)
        .send(
            ctx.clone(),
            UpstreamBody::Images(
                ImageRequest::from_json(ImageOperation::Generations, br#"{"prompt":"blue"}"#)
                    .unwrap(),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let (raw, events) = consume(images.wrap(
        ctx.request.clone(),
        ctx.attempt.clone(),
        WireProtocol::OpenAiResponses,
        false,
        response,
        CancellationToken::new(),
    ))
    .await;
    let wire: Value = serde_json::from_slice(&raw).unwrap();
    let observed = events
        .iter()
        .filter(|event| matches!(event, StreamEvent::ImageOutput { .. }))
        .count() as u64;
    let accounting = account(
        ProviderFamily::OpenAi,
        WireProtocol::OpenAiResponses,
        wire.get("usage"),
        &UsageApplicability {
            cache_read: Applicability::NotApplicable,
            cache_write_5m: Applicability::NotApplicable,
            cache_write_1h: Applicability::NotApplicable,
            reasoning: Applicability::NotApplicable,
            images: Applicability::Applicable,
            web_search_calls: Applicability::NotApplicable,
            observed_output_images: Some(observed),
        },
    );
    assert_eq!(accounting.images, Counter::Estimated(1));
    let usage = events
        .iter()
        .find_map(|event| match event {
            StreamEvent::Usage(usage) => Some(*usage),
            _ => None,
        })
        .unwrap();
    store
        .finish_attempt(
            &ctx.attempt,
            AttemptOutcome { failure: None, status: AttemptStatus::Succeeded,
            http_status: Some(200), error_class: None, retry_after_ms: None,
            upstream_response_id: None,
            usage,
            accounting,
            finished_ms: now + 1, },
        )
        .await
        .unwrap();
    store
        .finish_request(
            &ctx.request,
            RequestOutcome {
                status: RequestStatus::Succeeded,
                resolved_model: None,
                first_byte_ms: Some(now),
                finished_ms: now + 1,
            },
        )
        .await
        .unwrap();
    let attempt = ctx.attempt.clone();
    let (cost, report) = store
        .write_blocking(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT cost_micros,accounting_json FROM attempts WHERE id=?1",
                    [attempt.as_str()],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
                )
                .unwrap())
        })
        .unwrap();
    assert_eq!(cost, 40193);
    assert_eq!(
        serde_json::from_str::<noli_gateway::pricing::normalize::AccountingReport>(&report)
            .unwrap(),
        accounting
    );
    assert_eq!(
        images
            .media()
            .get(&ctx.request, stored(&events), now + 2)
            .unwrap()
            .unwrap(),
        PNG
    );
    mock.shutdown().await;
}

#[tokio::test]
async fn streaming_chat_and_gemini_replace_images_without_overwriting_text() {
    use noli_gateway::{
        canonical::{ContentPart, StopReason},
        protocol::{ResponseAssembler, StreamDecoder, StreamTransport},
        provider::UpstreamChunk,
    };
    for protocol in [WireProtocol::OpenAiChat, WireProtocol::GeminiGenerate] {
        let frames = if protocol == WireProtocol::OpenAiChat {
            vec![
                json!({"id":"chat","model":"gpt-5.4","choices":[{"index":0,"delta":{"content":"blue","reasoning_content":"reason","tool_calls":[{"index":0,"id":"one","function":{"name":"one","arguments":"{}"}},{"index":1,"id":"two","function":{"name":"two","arguments":"{}"}}]}}]}),
                json!({"choices":[{"index":0,"delta":{"images":[{"index":0,"image_url":{"url":format!("data:image/png;base64,{}",encoded())}},{"index":1,"image_url":{"url":format!("data:image/png;base64,{}",encoded())}}]},"finish_reason":"tool_calls"}]}),
            ]
        } else {
            vec![
                json!({"modelVersion":"gemini-2.5-flash-image","candidates":[{"content":{"role":"model","parts":[{"text":"blue"},{"inlineData":{"mimeType":"image/png","data":encoded()}},{"text":"again"},{"inlineData":{"mimeType":"image/png","data":encoded()}}]},"finishReason":"STOP"}]}),
            ]
        };
        let mut decoder = StreamDecoder::new(protocol, StreamTransport::Sse);
        let mut chunks = Vec::new();
        for frame in frames {
            let raw = Bytes::from(format!("data: {frame}\n\n"));
            let events = raw
                .chunks(7)
                .flat_map(|part| decoder.push(part))
                .collect::<Vec<_>>();
            chunks.push(Ok(UpstreamChunk {
                raw,
                events: events.into(),
            }));
        }
        let suffix = if protocol == WireProtocol::OpenAiChat {
            Bytes::from_static(b"data: [DONE]\n\n")
        } else {
            Bytes::new()
        };
        let mut events = decoder.push(&suffix);
        events.extend(decoder.finish());
        chunks.push(Ok(UpstreamChunk {
            raw: suffix,
            events: events.into(),
        }));
        let (_dir, images) = processor();
        let response = UpstreamResponse {
            status: 200,
            headers: HeaderMap::new(),
            body: futures::stream::iter(chunks).boxed(),
        };
        let (_, events) = consume(images.wrap(
            RequestId::generate(),
            AttemptId::generate(),
            protocol,
            true,
            response,
            CancellationToken::new(),
        ))
        .await;
        let mut assembler = ResponseAssembler::default();
        for event in &events {
            assembler.push(event).unwrap();
        }
        let response = assembler.finish().unwrap();
        assert_eq!(
            response
                .content
                .iter()
                .filter(|part| matches!(
                    part,
                    ContentPart::Image {
                        source: MediaSource::Stored { .. },
                        ..
                    }
                ))
                .count(),
            2
        );
        assert!(
            response
                .content
                .iter()
                .any(|part| matches!(part,ContentPart::Text {text,..} if text=="blue"))
        );
        assert_eq!(
            response.stop,
            if protocol == WireProtocol::OpenAiChat {
                StopReason::ToolUse
            } else {
                StopReason::EndTurn
            }
        );
    }
}

#[tokio::test]
async fn image_url_clients_receive_validated_data_without_remote_fetches() {
    let mock = MockUpstream::start().await;
    mock.push(
        Method::POST,
        "/v1/images/generations",
        Reply::json(StatusCode::OK, &json!({"data":[{"b64_json":encoded()}]})),
    );
    let ctx = context(false);
    let request = ImageRequest::from_json(
        ImageOperation::Generations,
        br#"{"prompt":"blue","response_format":"url"}"#,
    )
    .unwrap();
    let (dalle, _) = request.encode("dall-e-3").unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&dalle).unwrap()["response_format"],
        "b64_json"
    );
    let response = adapter(&mock)
        .send(
            ctx.clone(),
            UpstreamBody::Images(request),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let (_dir, images) = processor();
    let (raw, events) = consume(images.wrap(
        ctx.request,
        ctx.attempt,
        WireProtocol::OpenAiResponses,
        false,
        response,
        CancellationToken::new(),
    ))
    .await;
    stored(&events);
    assert_eq!(
        serde_json::from_slice::<Value>(&raw).unwrap()["data"][0]["url"],
        format!("data:image/png;base64,{}", encoded())
    );
    assert!(
        serde_json::from_slice::<Value>(&mock.requests()[0].body)
            .unwrap()
            .get("response_format")
            .is_none()
    );
    mock.shutdown().await;
}

#[tokio::test]
async fn dedicated_api_image_profiles_resolve_without_text_projection() {
    use noli_gateway::{
        accounts::AccountStore, caller::TokenScope, catalog::CatalogStore, provider::ModelControls,
    };
        let mock = MockUpstream::start().await;
        mock.push(Method::GET, "/v1/models", Reply::json(StatusCode::OK,
            &json!({"data":[{"id":"gpt-image-1","context_window":10000},{"id":"dall-e-3"}]})));
        let ctx = context(false);
        let adapter = Arc::new(adapter(&mock));
        let models = adapter
            .discover(&ctx.account, &CancellationToken::new())
            .await
            .unwrap();
        let declared = models[0].capabilities.as_ref().unwrap();
        assert_eq!(declared.controls, Some(ModelControls::default()));
        assert!(!declared.reasoning);
        assert!(declared.efforts.is_empty());
        assert!(declared.effort_mapping.is_none());
        assert_eq!(declared.context_window, None);
        assert_eq!(declared.max_output_tokens, None);
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        store.upsert(ctx.account.record.clone()).unwrap();
        store
            .save_catalog_snapshot(&ctx.account.record.id, 1000, Some(models))
            .unwrap();
        let catalog = CatalogStore::new(store);
        catalog.register(adapter).unwrap();
        let snapshot = catalog.snapshot(1001).unwrap();
        let scope = TokenScope {
            models: None,
            budget_usd_micros: None,
            expires_ms: i64::MAX,
        };
        let image_model = "gpt-image-1";
        assert_eq!(
            snapshot.resolve(image_model, &scope, 1001).unwrap().len(),
            1
        );
        let projection = snapshot.projection(&scope, 1001).unwrap();
        assert!(projection.providers.is_empty());
        assert!(!projection.unavailable.is_empty());
        assert_eq!(
            snapshot.list(&scope, 1001).unwrap().data.len(),
            2
        );
        mock.shutdown().await;
}


#[tokio::test]
async fn review99_streaming_multiple_completed_images_are_all_stored() {
    use noli_gateway::pricing::normalize::{Applicability, Counter, UsageApplicability, account};
    for operation in [ImageOperation::Generations, ImageOperation::Edits] {
        let mock = MockUpstream::start().await;
        let (path, event) = match operation {
            ImageOperation::Generations => ("/v1/images/generations", "image_generation.completed"),
            ImageOperation::Edits => ("/v1/images/edits", "image_edit.completed"),
        };
        mock.push(
            Method::POST,
            path,
            Reply::sse([
                SseEvent::data(json!({"type":event,"b64_json":encoded()}).to_string()),
                SseEvent::data(json!({"type":event,"b64_json":encoded()}).to_string()),
            ]),
        );
        let req = ImageRequest::from_json(
            operation,
            br#"{"prompt":"blue","n":2,"stream":true,"image":"data:image/png;base64,eA=="}"#,
        )
        .unwrap();
        let mut ctx = context(false);
        ctx.stream = true;
        ctx.operation = match operation {
            ImageOperation::Generations => UpstreamOperation::ImageGenerations,
            ImageOperation::Edits => UpstreamOperation::ImageEdits,
        };
        let (_dir, images) = processor();
        let cancel = CancellationToken::new();
        let response = adapter(&mock)
            .send(ctx.clone(), UpstreamBody::Images(req), cancel.clone())
            .await
            .unwrap();
        let (_, events) = consume(images.wrap(
            ctx.request.clone(),
            ctx.attempt,
            WireProtocol::OpenAiResponses,
            true,
            response,
            cancel,
        ))
        .await;
        let outputs: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::ImageOutput { index, media } => Some((*index, media)),
                _ => None,
            })
            .collect();
        assert_eq!(
            outputs.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
            [0, 1]
        );
        assert_ne!(outputs[0].1.source, outputs[1].1.source);
        for (_, media) in &outputs {
            let MediaSource::Stored { media_id, .. } = &media.source else {
                panic!()
            };
            assert_eq!(
                images
                    .media()
                    .get(
                        &ctx.request,
                        media_id,
                        noli_gateway::auth::lifecycle::now_ms()
                    )
                    .unwrap()
                    .unwrap(),
                PNG
            );
        }
        let report = account(
            ProviderFamily::OpenAi,
            WireProtocol::OpenAiResponses,
            None,
            &UsageApplicability {
                images: Applicability::Applicable,
                observed_output_images: Some(outputs.len() as u64),
                ..Default::default()
            },
        );
        assert_eq!(report.images, Counter::Estimated(2));
        mock.shutdown().await;
    }
}

#[tokio::test]
async fn review99_streaming_url_format_matches_nonstreaming() {
    for (format, mime, data) in [
        ("png", "image/png", PNG),
        ("jpeg", "image/jpeg", b"\xff\xd8\xfffixture".as_slice()),
        (
            "webp",
            "image/webp",
            b"RIFF\x00\x00\x00\x00WEBPfixture".as_slice(),
        ),
    ] {
        let mock = MockUpstream::start().await;
        let encoded = base64::engine::general_purpose::STANDARD.encode(data);
        mock.push(Method::POST, "/v1/images/generations", Reply::sse([
            SseEvent::data(json!({"type":"image_generation.partial_image","b64_json":"preview","partial_image_index":0}).to_string()),
            SseEvent::data(json!({"type":"image_generation.completed","b64_json":encoded,"output_format":format,"usage":{"output_tokens":7}}).to_string()),
        ]));
        let req = ImageRequest::from_json(
            ImageOperation::Generations,
            br#"{"prompt":"blue","response_format":"url","stream":true}"#,
        )
        .unwrap();
        let mut ctx = context(false);
        ctx.stream = true;
        let (_dir, images) = processor();
        let cancel = CancellationToken::new();
        let response = adapter(&mock)
            .send(ctx.clone(), UpstreamBody::Images(req), cancel.clone())
            .await
            .unwrap();
        assert!(!response.headers.contains_key(http::header::CONTENT_LENGTH));
        let (raw, events) = consume(images.wrap(
            ctx.request,
            ctx.attempt,
            WireProtocol::OpenAiResponses,
            true,
            response,
            cancel,
        ))
        .await;
        stored(&events);
        let text = String::from_utf8(raw).unwrap();
        let values: Vec<Value> = text
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|data| serde_json::from_str(data).unwrap())
            .collect();
        assert_eq!(values[0]["b64_json"], "preview");
        assert!(values[0].get("url").is_none());
        assert_eq!(values[1]["url"], format!("data:{mime};base64,{encoded}"));
        assert!(values[1].get("b64_json").is_none());
        assert_eq!(values[1]["usage"]["output_tokens"], 7);
        mock.shutdown().await;
    }
}

#[test]
fn review99_private_media_retention_and_reported_image_count() {
    use noli_gateway::pricing::normalize::{Applicability, Counter, UsageApplicability, account};
    let applicability = UsageApplicability {
        images: Applicability::Applicable,
        observed_output_images: Some(2),
        ..Default::default()
    };
    for count in [0, 3] {
        assert_eq!(
            account(
                ProviderFamily::OpenAi,
                WireProtocol::OpenAiResponses,
                Some(&json!({"images":count})),
                &applicability
            )
            .images,
            Counter::Reported(count)
        );
    }
    assert_eq!(
        account(
            ProviderFamily::OpenAi,
            WireProtocol::OpenAiResponses,
            Some(&json!({"output_tokens":7})),
            &applicability
        )
        .images,
        Counter::Estimated(2)
    );
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let limits = MediaLimits {
        max_image_bytes: 64,
        max_response_bytes: 128,
        max_total_bytes: 64,
        max_files: 2,
        retention_ms: 86_400_000,
    };
    let media = MediaStore::open(store.clone(), limits).unwrap();
    let request = RequestId::generate();
    let now = noli_gateway::auth::lifecycle::now_ms();
    let saved = media
        .put(&request, &AttemptId::generate(), PNG, "image/png", now)
        .unwrap();
    let MediaSource::Stored { media_id, .. } = saved.media.source else {
        panic!()
    };
    let directory = dir.path().join("gateway/media");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(directory.join(&media_id))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    drop(media);
    let media = MediaStore::open(store, limits).unwrap();
    assert_eq!(
        media.get(&request, &media_id, now + 1).unwrap().unwrap(),
        PNG
    );
    media.prune(now + limits.retention_ms).unwrap();
    assert_eq!(std::fs::read_dir(directory).unwrap().count(), 0);
}

// Review regression: capacity eviction unlinks files before deleting rows. A
// crash in between leaves rows without files; reads treat them as evicted and
// the next open removes them so they stop consuming capacity.
#[test]
fn eviction_interrupted_after_unlink_recovers_on_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let limits = MediaLimits::default();
    let media = MediaStore::open(store.clone(), limits).unwrap();
    let (req, att) = (RequestId::generate(), AttemptId::generate());
    let now = noli_gateway::auth::lifecycle::now_ms();
    let kept = media.put(&req, &att, PNG, "image/png", now).unwrap();
    let lost = media.put(&req, &att, PNG, "image/png", now).unwrap();
    let id = |item: &noli_gateway::images::StoredImage| match &item.media.source {
        MediaSource::Stored { media_id, .. } => media_id.clone(),
        _ => panic!(),
    };
    // Simulate the crash: the file is gone, its row is not.
    std::fs::remove_file(dir.path().join("gateway/media").join(id(&lost))).unwrap();
    assert!(media.get(&req, &id(&lost), now + 1).unwrap().is_none(), "a missing file reads as evicted");
    drop(media);
    let media = MediaStore::open(store.clone(), limits).unwrap();
    let rows = store.read_blocking(|conn| conn.query_row("SELECT count(*) FROM image_media", [], |r| r.get::<_, i64>(0)).map_err(|e| noli_gateway::store::StoreError::Database(e.to_string()))).unwrap();
    assert_eq!(rows, 1, "startup reconciliation drops rows whose files are gone");
    assert!(media.get(&req, &id(&kept), now + 1).unwrap().is_some());
}
