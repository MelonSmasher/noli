//! Metered Messages requests, token counting and byte-preserving response decoding.
use super::{AnthropicAdapter, errors, thinking, transport};
use crate::auth::AuthHeader;
use crate::auth::lifecycle::now_ms;
use crate::canonical::{ReasoningOrigin, StreamEvent, WireProtocol};
use crate::protocol::{StreamDecoder, StreamTransport};
use crate::provider::{
    AttemptCtx, Channel, PassthroughRewrite, ProviderError, ProviderFamily, ProxySpec,
    UpstreamBody, UpstreamChunk, UpstreamOperation, UpstreamResponse,
};
use bytes::{Bytes, BytesMut};
use futures::{StreamExt, stream};
use http::{HeaderMap, HeaderValue};
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

const MAX_BODY: usize = 32 * 1024 * 1024;
const MAX_ERROR: usize = 64 * 1024;

// Bound preparation independently of Tokio's blocking-pool maximum. A dropped
// request cancels queued work; running jobs retain their permit until completion.
static PREPARATION: std::sync::LazyLock<std::sync::Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| std::sync::Arc::new(tokio::sync::Semaphore::new(2)));

pub(super) async fn blocking<T: Send + 'static>(
    cancel: &CancellationToken,
    work: impl FnOnce() -> Result<T, ProviderError> + Send + 'static,
) -> Result<T, ProviderError> {
    // The caller token can outlive a deadline-dropped future. Tie queued work
    // to this future as well, without cancelling the caller or sibling work.
    let token = cancel.child_token();
    let _cancel_on_drop = token.clone().drop_guard();
    let permit = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
        permit = PREPARATION.clone().acquire_owned() => permit.map_err(|_| errors::invalid())?,
    };
    let job = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if token.is_cancelled() { return Err(ProviderError::Cancelled); }
        work()
    });
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(ProviderError::Cancelled),
        result = job => result.map_err(|_| ProviderError::Transport("request preparation failed".into()))?,
    }
}
struct Shaped {
    raw: Bytes,
    headers: HeaderMap,
    streaming: bool,
    cache_writes: crate::pricing::normalize::CacheWriteApplicability,
}

fn validate_account(ctx: &AttemptCtx) -> Result<(), ProviderError> {
    if ctx.account.record.family != ProviderFamily::Anthropic
        || !matches!(ctx.account.record.channel, Channel::ApiKey { .. })
        || !matches!(&ctx.access.header, AuthHeader::Header { name, value } if name == "x-api-key" && !value.starts_with("sk-ant-oat"))
    {
        return Err(ProviderError::Unsupported("Anthropic API-key account required".into()));
    }
    Ok(())
}

// Parsing, serialization and replay filtering run on the bounded blocking owner.
// Untouched native members retain their exact bytes, including cache markers.
fn shape(ctx: AttemptCtx, body: UpstreamBody, origin: &ReasoningOrigin, counting: bool) -> Result<Shaped, ProviderError> {
    validate_account(&ctx)?;
    let raw = match body {
        UpstreamBody::Images(_) => return Err(ProviderError::Unsupported("image generation".into())),
        UpstreamBody::Passthrough { protocol: WireProtocol::AnthropicMessages, bytes, rewrite } => {
            if bytes.len() > MAX_BODY || rewrite.model.as_ref().is_some_and(|model| model != &ctx.upstream_model) { return Err(errors::invalid()); }
            crate::translate::passthrough(bytes, &PassthroughRewrite { model: Some(ctx.upstream_model.clone()) }).map_err(errors::request)?
        }
        UpstreamBody::Passthrough { .. } => return Err(ProviderError::Unsupported("non-Messages passthrough".into())),
        UpstreamBody::Canonical(mut request) => {
            if counting { return Err(ProviderError::Unsupported("translated token counting".into())); }
            request.model.clone_from(&ctx.upstream_model);
            let caps = thinking::capabilities(&request.model).ok_or_else(|| ProviderError::Unsupported("unknown model capabilities".into()))?;
            thinking::prepare(&mut request, origin, &caps)?;
            crate::protocol::emit_request(WireProtocol::AnthropicMessages, &request).map_err(errors::request)?
        }
    };
    if raw.len() > MAX_BODY { return Err(errors::invalid()); }
    let mut value: Value = serde_json::from_slice(&raw).map_err(|_| errors::invalid())?;
    let raw = lower_output_format(raw, &mut value)?;
    let raw = super::replay::native(raw, &mut value)?;
    thinking::validate_native(&value, &ctx.upstream_model, counting)?;
    let streaming = !counting && value["stream"].as_bool().unwrap_or(false);
    let headers = api_headers(ctx, &value)?;
    // These SDK options are HTTP headers, not Messages body fields.
    let raw = crate::translate::strip_fields(raw, &["betas", "user_profile_id", "workspace_id"]).map_err(errors::request)?;
    let cache_writes = crate::pricing::normalize::CacheWriteApplicability::from_anthropic_request(&value);
    Ok(Shaped { raw, headers, streaming, cache_writes })
}

fn api_headers(ctx: AttemptCtx, body: &Value) -> Result<HeaderMap, ProviderError> {
    // An organization-scoped key's saved workspace is part of the account. Every
    // other source naming another workspace is refused, never routed or masked.
    let saved = match &ctx.account.record.channel {
        Channel::ApiKey { workspace_id } => workspace_id.as_ref(),
        _ => None,
    };
    let conflicts = |value: &[u8]| saved.is_some_and(|workspace| value != workspace.as_str().as_bytes());
    if [&ctx.account.headers, &ctx.extra_headers].into_iter()
        .any(|headers| headers.get_all("anthropic-workspace-id").iter().any(|value| conflicts(value.as_bytes())))
    {
        return Err(errors::invalid());
    }
    let mut headers = ctx.account.headers;
    if let Some(betas) = body.get("betas").filter(|value| !value.is_null()) {
        let betas = betas.as_array().ok_or_else(errors::invalid)?.iter()
            .map(|value| value.as_str().ok_or_else(errors::invalid))
            .collect::<Result<Vec<_>, _>>()?.join(",");
        headers.insert("anthropic-beta", HeaderValue::from_str(&betas).map_err(|_| errors::invalid())?);
    }
    for (field, header) in [("user_profile_id", "anthropic-user-profile-id"), ("workspace_id", "anthropic-workspace-id")] {
        if let Some(value) = body.get(field).filter(|value| !value.is_null()) {
            let value = value.as_str().ok_or_else(errors::invalid)?;
            if header == "anthropic-workspace-id" && conflicts(value.as_bytes()) {
                return Err(errors::invalid());
            }
            headers.insert(header, HeaderValue::from_str(value).map_err(|_| errors::invalid())?);
        }
    }
    headers.extend(ctx.extra_headers);
    if let Some(workspace) = saved {
        headers.insert("anthropic-workspace-id", HeaderValue::from_str(workspace.as_str()).map_err(|_| errors::invalid())?);
    }
    for name in ["authorization", "x-api-key", "proxy-authorization", "host", "content-length", "content-encoding", "transfer-encoding", "connection"] {
        headers.remove(name);
    }
    let (name, value) = ctx.access.header.to_header().map_err(|_| errors::invalid())?.ok_or_else(errors::invalid)?;
    headers.insert(name, value);
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    headers.entry("anthropic-version").or_insert(HeaderValue::from_static("2023-06-01"));
    headers.entry("accept").or_insert(HeaderValue::from_static("application/json"));
    Ok(headers)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn lower_output_format(raw: Bytes, value: &mut Value) -> Result<Bytes, ProviderError> {
    if !truthy(&value["output_format"]) { return Ok(raw); }
    if truthy(&value["output_config"]["format"]) { return Err(errors::invalid()); }
    #[derive(Deserialize)]
    struct Format<'a> {
        #[serde(borrow)]
        output_format: &'a serde_json::value::RawValue,
    }
    let format: Format<'_> = serde_json::from_slice(&raw).map_err(|_| errors::invalid())?;
    let format = format.output_format.get().to_owned();
    let raw = crate::translate::patch_field(raw, "output_format", None).map_err(errors::request)?;
    let raw = crate::translate::effort::patch_nested(raw, "output_config", "format", Some(&format)).map_err(errors::request)?;
    let object = value.as_object_mut().ok_or_else(errors::invalid)?;
    let format = object.remove("output_format").ok_or_else(errors::invalid)?;
    let output = object.entry("output_config").or_insert_with(|| Value::Object(Default::default()));
    output.as_object_mut().ok_or_else(errors::invalid)?.insert("format".into(), format);
    Ok(raw)
}

impl AnthropicAdapter {

    async fn http(&self, proxy: Option<&ProxySpec>, cancel: &CancellationToken) -> Result<transport::Client, ProviderError> {
        match proxy {
            None | Some(ProxySpec::Direct) => Ok(self.direct.clone()),
            Some(ProxySpec::Url(url)) => {
                if let Some(client) = self.proxies.lock().get(url).cloned() { return Ok(client); }
                let proxy = proxy.cloned();
                let options = self.transport_options.clone();
                let pool = self.proxies.clone();
                let url = url.clone();
                blocking(cancel, move || {
                    let client = transport::client_with_options(proxy.as_ref(), options)?;
                    // Construct and retire off-thread, never under the lock.
                    // A concurrent winner owns publication; retire duplicates.
                    let (published, retired) = { pool.lock().insert(url, client) };
                    drop(retired);
                    Ok(published)
                }).await
            }
        }
    }
    pub(crate) async fn messages(
        &self,
        ctx: AttemptCtx,
        body: UpstreamBody,
        cancel: CancellationToken,
    ) -> Result<UpstreamResponse, ProviderError> {
        // Reject subscriptions before preparation, pool creation or any dispatch.
        validate_account(&ctx)?;
        let counting = match ctx.operation {
            UpstreamOperation::Generate => false,
            UpstreamOperation::CountTokens => true,
            UpstreamOperation::ResponsesCompact
            | UpstreamOperation::ImageGenerations
            | UpstreamOperation::ImageEdits => {
                return Err(ProviderError::Unsupported(
                    "Anthropic endpoint operation".into(),
                ));
            }
        };
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        if ctx.timeouts.first_event_deadline().expired() {
            return Err(ctx.timeouts.first_event_deadline().error());
        }
        let origin = ReasoningOrigin {
            family: crate::provider::ProviderFamily::Anthropic,
            account: ctx.account.record.id.clone(),
            upstream_model: ctx.upstream_model.clone(),
        };
        let prepared_ctx = ctx.clone();
        let prepared_origin = origin.clone();
        let deadline = ctx.timeouts.first_event_deadline();
        let shaped = await_stage(blocking(&cancel, move || shape(prepared_ctx, body, &prepared_origin, counting)), &cancel, deadline).await?;
        // Detached/cancelled blocking work may finish, but cannot publish facts
        // into an attempt whose preparation was never admitted here.
        ctx.progress.set_cache_writes(shaped.cache_writes);
        let streaming = shaped.streaming;
        let headers = shaped.headers;
        let path = if counting { "v1/messages/count_tokens" } else { "v1/messages" };
        let url = self.base.join(path).map_err(|_| errors::invalid())?;
        let http = await_stage(self.http(ctx.proxy.as_ref(), &cancel), &cancel, deadline).await?;
        let lease = await_stage(transport::active_lease(&cancel), &cancel, deadline).await?;
        ctx.progress.dispatched();
        let send = http.post(url.as_str()).headers(headers).body(shaped.raw).send();
        let response = await_io(send, &cancel, deadline).await?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let headers = response.headers().clone();
            let body = read_bounded(response, MAX_ERROR, &cancel, deadline).await?;
            ctx.progress.set_error_headers(headers.clone());
            return Err(errors::upstream(status, &headers, &body, now_ms()));
        }
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let decoder = if streaming {
            ResponseDecoder::Sse(SseResponse {
                decoder: StreamDecoder::new(WireProtocol::AnthropicMessages, StreamTransport::Sse)
                    .with_error_classifier(errors::stream),
                bytes: BytesMut::new(),
                scan_from: 0,
                line_start: 0,
            })
        } else {
            ResponseDecoder::Json {
                bytes: BytesMut::new(),
                counting,
            }
        };
        let binding = crate::provider::openai::reasoning::ReplayBinding {
            caller: ctx.caller.as_deref().map(crate::provider::openai::reasoning::caller_fingerprint),
            origin: origin.clone(),
        };
        let state = ResponseState {
            input: response.bytes_stream().boxed(),
            _lease: lease,
            decoder,
            origin,
            replay: self.replay.clone(),
            binding,
            cancel,
            deadline: ctx.timeouts.body_deadline(),
            progress: ctx.progress,
            done: false,
        };
        let body = stream::unfold(state, |mut state| async move {
            if state.done {
                return None;
            }
            let item = loop {
                if state.cancel.is_cancelled() {
                    state.done = true;
                    break Err(ProviderError::Cancelled);
                }
                if state.deadline.expired() {
                    state.done = true;
                    break Err(state.deadline.error());
                }
                if let ResponseDecoder::Sse(decoder) = &mut state.decoder
                    && let Some(mut chunk) = decoder.next(false)
                {
                    if let Err(error) = super::replay::observe_native(&state.replay, &chunk.raw, &state.binding).await {
                        state.done = true;
                        break Err(error);
                    }
                    if let Err(error) = state.replay.observe_reasoning(&mut chunk.events, &state.binding).await {
                        state.done = true;
                        break Err(error);
                    }
                    thinking::stamp(&mut chunk.events, &state.origin);
                    state.done = chunk
                        .events
                        .iter()
                        .any(|event| matches!(event, StreamEvent::Stop(_) | StreamEvent::Error(_)));
                    break Ok(chunk);
                }
                let next = tokio::select! {
                    biased;
                    _ = state.cancel.cancelled() => Err(ProviderError::Cancelled),
                    _ = state.deadline.wait() => Err(state.deadline.error()),
                    next = state.input.next() => Ok(next),
                };
                match next {
                    Err(error) => {
                        state.done = true;
                        break Err(error);
                    }
                    Ok(Some(Err(error))) => {
                        state.done = true;
                        break Err(transport::error(error));
                    }
                    Ok(Some(Ok(raw))) => {
                        state.progress.received(raw.len());
                        match &mut state.decoder {
                        ResponseDecoder::Sse(decoder) => {
                            if decoder.bytes.len().saturating_add(raw.len()) > MAX_BODY {
                                state.done = true;
                                break Err(ProviderError::Decode(
                                    "response exceeds size limit".into(),
                                ));
                            }
                            decoder.bytes.extend_from_slice(&raw);
                        }
                        ResponseDecoder::Json { bytes, .. } => {
                            if bytes.len().saturating_add(raw.len()) > MAX_BODY {
                                state.done = true;
                                break Err(ProviderError::Decode(
                                    "response exceeds size limit".into(),
                                ));
                            }
                            bytes.extend_from_slice(&raw);
                            // Non-streaming opaque blocks are not exposed before
                            // their complete authenticated evidence commits.
                        }
                        }
                    },
                    Ok(None) => {
                        if let ResponseDecoder::Sse(decoder) = &mut state.decoder
                            && let Some(mut chunk) = decoder.next(true)
                        {
                            if let Err(error) = super::replay::observe_native(&state.replay, &chunk.raw, &state.binding).await {
                                state.done = true;
                                break Err(error);
                            }
                            if let Err(error) = state.replay.observe_reasoning(&mut chunk.events, &state.binding).await {
                                state.done = true;
                                break Err(error);
                            }
                            thinking::stamp(&mut chunk.events, &state.origin);
                            state.done = chunk.events.iter().any(|event| {
                                matches!(event, StreamEvent::Stop(_) | StreamEvent::Error(_))
                            });
                            break Ok(chunk);
                        }
                        state.done = true;
                        let mut raw = Bytes::new();
                        let events = match &mut state.decoder {
                            ResponseDecoder::Sse(decoder) => Ok(decoder.decoder.finish()),
                            ResponseDecoder::Json { bytes, counting } => {
                                let bytes = std::mem::take(bytes).freeze();
                                let counting = *counting;
                                raw = bytes.clone();
                                blocking(&state.cancel, move || decode_json(&bytes, counting)).await
                            }
                        };
                        break match events {
                            Ok(mut events) => {
                                if let Err(error) = state.replay.observe_reasoning(&mut events, &state.binding).await { break Err(error); }
                                thinking::stamp(&mut events, &state.origin);
                                Ok(UpstreamChunk { raw: sanitized_error(&events).unwrap_or(raw), events: events.into() })
                            }
                            Err(error) => Err(error),
                        };
                    }
                }
            };
            Some((item, state))
        })
        .boxed();
        Ok(UpstreamResponse {
            status,
            headers,
            body,
        })
    }
}
// One decoder is already inside the boxed response stream; another allocation
// on every streaming request would not reduce the stream state's lifetime.
#[allow(clippy::large_enum_variant)]
enum ResponseDecoder {
    Sse(SseResponse),
    Json { bytes: BytesMut, counting: bool },
}
struct ResponseState {
    input: futures::stream::BoxStream<'static, Result<Bytes, transport::Error>>,
    _lease: tokio::sync::OwnedSemaphorePermit,
    decoder: ResponseDecoder,
    origin: ReasoningOrigin,
    replay: std::sync::Arc<crate::provider::openai::reasoning::ReplayGuard>,
    binding: crate::provider::openai::reasoning::ReplayBinding,
    cancel: CancellationToken,
    deadline: crate::provider::Deadline,
    progress: crate::provider::AttemptProgress,
    done: bool,
}

// Native passthrough may release only complete SSE events: any fragment can be
// part of an error containing private provider details. Other events stay exact.
struct SseResponse {
    decoder: StreamDecoder,
    bytes: BytesMut,
    scan_from: usize,
    line_start: usize,
}
impl SseResponse {
    fn next(&mut self, eof: bool) -> Option<UpstreamChunk> {
        while let Some(relative) = self.bytes[self.scan_from..]
            .iter()
            .position(|byte| matches!(byte, b'\r' | b'\n'))
        {
            let end = self.scan_from + relative;
            if self.bytes[end] == b'\r' && end + 1 == self.bytes.len() && !eof {
                self.scan_from = end;
                return None;
            }
            let width = if self.bytes[end] == b'\r' && self.bytes.get(end + 1) == Some(&b'\n') {
                2
            } else {
                1
            };
            let boundary = end == self.line_start;
            self.line_start = end + width;
            self.scan_from = self.line_start;
            if boundary {
                let raw = self.bytes.split_to(self.scan_from).freeze();
                self.scan_from = 0;
                self.line_start = 0;
                let mut events = self.decoder.push(&raw);
                if raw.last() == Some(&b'\r') {
                    events.extend(self.decoder.push(b"\n"));
                }
                return Some(UpstreamChunk {
                    raw: sanitized_error(&events).unwrap_or(raw),
                    events: events.into(),
                });
            }
        }
        self.scan_from = self.bytes.len();
        None
    }
}
fn sanitized_error(events: &[StreamEvent]) -> Option<Bytes> {
    let error = events.iter().find_map(|event| match event {
        StreamEvent::Error(error) => Some(error),
        _ => None,
    })?;
    let (_, body) = crate::protocol::encode_error(WireProtocol::AnthropicMessages, error);
    let mut frame = BytesMut::with_capacity(body.len() + 22);
    frame.extend_from_slice(b"event: error\ndata: ");
    frame.extend_from_slice(&body);
    frame.extend_from_slice(b"\n\n");
    Some(frame.freeze())
}
fn decode_json(bytes: &[u8], counting: bool) -> Result<Vec<StreamEvent>, ProviderError> {
    if counting {
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|_| ProviderError::Decode("token count".into()))?;
        if value["input_tokens"].as_u64().is_none() {
            return Err(ProviderError::Decode("token count".into()));
        }
        // A count is not billed inference usage and must not enter the ledger.
        return Ok(Vec::new());
    }
    let response = crate::protocol::parse_response(WireProtocol::AnthropicMessages, bytes)
        .map_err(|_| ProviderError::Decode("Messages response".into()))?;
    let mut events = Vec::with_capacity(response.content.len() + 3 + usize::from(response.native_metadata.is_some()));
    // Match the stream decoder's metadata-before-Start contract. Otherwise a
    // buffered canonical consumer could silently bypass native egress guards.
    if let Some(raw) = response.native_metadata {
        events.push(StreamEvent::NativeProgress { protocol: WireProtocol::AnthropicMessages, raw });
    }
    events.push(StreamEvent::Start {
        response_id: response.response_id,
        model: response.model,
    });
    for (index, content) in response.content.into_iter().enumerate() {
        events.push(StreamEvent::ContentBlock {
            index: index as u32,
            content,
        });
    }
    events.push(StreamEvent::Usage(response.usage));
    events.push(StreamEvent::Stop(response.stop));
    Ok(events)
}
async fn await_io<T>(
    future: impl Future<Output = Result<T, transport::Error>>,
    cancel: &CancellationToken,
    deadline: impl Into<crate::provider::Deadline>,
) -> Result<T, ProviderError> {
    await_stage(async { future.await.map_err(transport::error) }, cancel, deadline).await
}

async fn await_stage<T>(
    future: impl Future<Output = Result<T, ProviderError>>,
    cancel: &CancellationToken,
    deadline: impl Into<crate::provider::Deadline>,
) -> Result<T, ProviderError> {
    let deadline = deadline.into();
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(ProviderError::Cancelled),
        _ = deadline.wait() => Err(deadline.error()),
        result = future => result,
    }
}
async fn read_bounded(
    response: transport::Response,
    limit: usize,
    cancel: &CancellationToken,
    deadline: impl Into<crate::provider::Deadline>,
) -> Result<Bytes, ProviderError> {
    let deadline = deadline.into();
    let mut input = response.bytes_stream();
    let mut bytes = BytesMut::new();
    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
            _ = deadline.wait() => return Err(deadline.error()),
            next = input.next() => next,
        };
        match next {
            Some(Ok(chunk)) if bytes.len().saturating_add(chunk.len()) <= limit => {
                bytes.extend_from_slice(&chunk)
            }
            Some(Ok(_)) => return Err(ProviderError::Decode("response exceeds size limit".into())),
            Some(Err(error)) => return Err(transport::error(error)),
            None => return Ok(bytes.freeze()),
        }
    }
}

#[cfg(test)]
mod preparation_tests {
    #[tokio::test(flavor = "current_thread")]
    async fn preparation_runs_off_the_coordination_worker() {
        let owner = std::thread::current().id();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let task = tokio::spawn(async move {
            super::blocking(&tokio_util::sync::CancellationToken::new(), move || {
                assert_ne!(owner, std::thread::current().id());
                let _ = started.send(());
                gate.recv_timeout(std::time::Duration::from_secs(5)).map_err(|_| super::errors::invalid())?;
                Ok(())
            }).await
        });
        assert!(tokio::time::timeout(std::time::Duration::from_secs(2), ready).await.is_ok());
        // An unrelated async interaction remains schedulable while request
        // preparation deliberately waits on its blocking worker.
        tokio::task::yield_now().await;
        assert!(release.send(()).is_ok());
        assert!(task.await.is_ok_and(|result| result.is_ok()));
    }

    #[test]
    fn dropped_and_expired_queued_preparation_skips_work_and_releases_lane() {
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
        use std::time::Duration;
        use tokio::sync::oneshot;

        struct Completed(Option<oneshot::Sender<()>>);
        impl Drop for Completed {
            fn drop(&mut self) {
                if let Some(done) = self.0.take() { let _ = done.send(()); }
            }
        }

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all().max_blocking_threads(1).build().unwrap();
        runtime.block_on(async {
            for deadline in [false, true] {
                let (started, ready) = oneshot::channel();
                let (release, gate) = std::sync::mpsc::channel();
                let occupied = tokio::task::spawn_blocking(move || {
                    started.send(()).unwrap();
                    gate.recv_timeout(Duration::from_secs(10)).unwrap();
                });
                ready.await.unwrap();

                let caller = tokio_util::sync::CancellationToken::new();
                let ran = Arc::new(AtomicBool::new(false));
                let observed = ran.clone();
                let (finished, mut done) = oneshot::channel();
                let completion = Completed(Some(finished));
                let mut pending = Box::pin(super::blocking(&caller, move || {
                    let _completion = completion;
                    observed.store(true, Ordering::SeqCst);
                    Ok(())
                }));
                std::future::poll_fn(|cx| {
                    assert!(pending.as_mut().poll(cx).is_pending());
                    std::task::Poll::Ready(())
                }).await;
                if deadline {
                    let result = super::await_stage(pending, &caller,
                        tokio::time::Instant::now() + Duration::from_millis(1)).await;
                    assert!(result.is_err());
                } else {
                    drop(pending);
                }
                assert!(!caller.is_cancelled(), "request lifetime must not cancel its owner");
                assert!(matches!(done.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
                    "preparation must actually be queued behind the occupied worker");
                release.send(()).unwrap();
                occupied.await.unwrap();
                tokio::time::timeout(Duration::from_secs(10), done).await.unwrap().unwrap();
                assert!(!ran.load(Ordering::SeqCst), "abandoned queued work ran");

                // Verify every preparation permit is returned, then exercise
                // the same production owner with a live, successful request.
                let lanes = tokio::time::timeout(Duration::from_secs(10),
                    super::PREPARATION.clone().acquire_many_owned(2)).await.unwrap().unwrap();
                drop(lanes);
                let positive = ran.clone();
                tokio::time::timeout(Duration::from_secs(10), super::blocking(&caller, move || {
                    ran.store(true, Ordering::SeqCst);
                    Ok(())
                })).await.unwrap().unwrap();
                assert!(positive.load(Ordering::SeqCst));
            }
        });
    }
}
