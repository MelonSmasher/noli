//! Bounded, cancellation-aware HTTP Responses/Chat/compact transport.
use super::stream::Decoder as StreamDecoder;
use super::*;
use crate::canonical::{StreamEvent, UpstreamPhase};
use crate::protocol::StreamTransport;
use futures::{stream, stream::BoxStream};
use smallvec::SmallVec;

pub(crate) const PATH: &str = "responses";
pub(crate) struct Prepared {
    pub bytes: Bytes,
    pub protocol: WireProtocol,
    pub stream: bool,
    pub websocket: bool,
    pub url: Url,
    pub binding: reasoning::ReplayBinding,
}

pub(crate) async fn send(
    adapter: &OpenAiAdapter,
    ctx: AttemptCtx,
    prepared: Prepared,
    cancel: CancellationToken,
) -> Result<UpstreamResponse, ProviderError> {
    let mut headers = authenticated_headers(&ctx.account.headers, &ctx.extra_headers, &ctx.access)?;
    headers.insert(
        "accept",
        HeaderValue::from_static(if prepared.stream {
            "text/event-stream"
        } else {
            "application/json"
        }),
    );
    let response = guarded(
        &cancel,
        ctx.timeouts.first_event_deadline(),
        adapter
            .client(ctx.proxy.as_ref())?
            .post(prepared.url)
            .headers(headers)
            .body(prepared.bytes)
            .send(),
    )
    .await?
    .map_err(transport_error)?;
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    if !(200..300).contains(&status) {
        let body = collect(response, &cancel, ctx.timeouts.first_event_deadline(), ERROR_LIMIT).await
            .map_err(|error| errors::with_http_status(error, status, UpstreamPhase::HttpResponse))?;
        return Err(errors::upstream(
            status,
            &headers,
            &body,
            crate::auth::lifecycle::now_ms(),
        ));
    }
    let state = HttpBody {
        input: response.bytes_stream().boxed(),
        decoder: prepared
            .stream
            .then(|| StreamDecoder::new(prepared.protocol, StreamTransport::Sse)),
        protocol: prepared.protocol,
        buffer: BytesMut::new(),
        frames: super::stream::Frames::default(),
        cancel,
        deadline: ctx.timeouts.body_deadline(),
        progress: ctx.progress,
        replay: adapter.replay.clone(),
        binding: prepared.binding,
        done: false,
    };
    let body = stream::unfold(state, |mut state| async move {
        if state.done { return None; }
        loop {
            let next = guarded(&state.cancel, state.deadline, state.input.next()).await;
            let result = match next {
                Err(error) => Err(error),
                Ok(Some(Err(error))) => Err(transport_error(error)),
                Ok(Some(Ok(raw))) if state.decoder.is_some() => {
                    state.progress.received(raw.len());
                    match state.frames.push(raw) {
                        Ok(frames) if frames.is_empty() => continue,
                        Ok(frames) => state.stream_chunk(frames).await,
                        Err(error) => Err(error),
                    }
                }
                Ok(Some(Ok(raw))) => {
                    if state.buffer.len().saturating_add(raw.len()) > BODY_LIMIT {
                        Err(crate::provider::transport_failure(UpstreamPhase::Decode, crate::canonical::UpstreamTransportCategory::Capacity, None))
                    } else {
                        state.buffer.extend_from_slice(&raw);
                        continue;
                    }
                }
                Ok(None) => {
                    state.done = true;
                    if state.decoder.is_some() {
                        match state.frames.finish() {
                            Ok(frames) => {
                                match state.stream_chunk(frames).await {
                                    Ok(mut chunk) => {
                                        let mut tail = state.decoder.as_mut().map(StreamDecoder::finish).unwrap_or_default();
                                        match state.replay.observe(&mut tail, None, &state.binding).await {
                                            Ok(()) => { chunk.events.extend(tail); Ok(chunk) },
                                            Err(error) => Err(error),
                                        }
                                    }
                                    Err(error) => Err(error),
                                }
                            }
                            Err(error) => Err(error),
                        }
                    } else {
                        match nonstream_events(state.protocol, &state.buffer) {
                            Ok(mut events) => {
                                let value = serde_json::from_slice::<Value>(&state.buffer).ok();
                                match state.replay.observe(&mut events, value.as_ref(), &state.binding).await {
                                    Ok(()) => Ok(UpstreamChunk { raw: state.buffer.split().freeze(), events: events.into() }),
                                    Err(error) => Err(error),
                                }
                            }
                            Err(error) => Ok(UpstreamChunk {
                                raw: state.buffer.split().freeze(),
                                events: smallvec::smallvec![StreamEvent::Error(error)],
                            }),
                        }
                    }
                }
            };
            if result.is_err() { state.done = true; }
            if result.as_ref().is_ok_and(|chunk| chunk.raw.is_empty() && chunk.events.is_empty()) && state.done { return None; }
            return Some((result, state));
        }
    })
    .boxed();
    Ok(UpstreamResponse {
        status,
        headers,
        body,
    })
}
struct HttpBody {
    input: BoxStream<'static, Result<Bytes, reqwest::Error>>,
    decoder: Option<StreamDecoder>,
    protocol: WireProtocol,
    buffer: BytesMut,
    cancel: CancellationToken,
    frames: super::stream::Frames,
    deadline: crate::provider::Deadline,
    progress: crate::provider::AttemptProgress,
    replay: Arc<reasoning::ReplayGuard>,
    binding: reasoning::ReplayBinding,
    done: bool,
}
impl HttpBody {
    async fn stream_chunk(&mut self, frames: Vec<Bytes>) -> Result<UpstreamChunk, ProviderError> {
        let mut events = SmallVec::new();
        let mut raw = BytesMut::new();
        let mut single = None;
        let count = frames.len();
        for frame in frames {
            let mut decoded = self.decoder.as_mut().map(|decoder| decoder.push(&frame)).unwrap_or_default();
            let value = super::stream::frame_value(&frame);
            self.replay.observe(&mut decoded, value.as_ref(), &self.binding).await?;
            events.extend(decoded);
            if count == 1 { single = Some(frame); } else { raw.extend_from_slice(&frame); }
        }
        self.done |= events.iter().any(StreamEvent::is_terminal);
        Ok(UpstreamChunk { raw: single.unwrap_or_else(|| raw.freeze()), events })
    }
}
fn nonstream_events(
    protocol: WireProtocol,
    bytes: &[u8],
) -> Result<Vec<StreamEvent>, GatewayError> {
    let mut value: Value = serde_json::from_slice(bytes).map_err(|_| GatewayError::Interrupted)?;
    let normalized;
    let bytes = if value["object"] == "response.compaction" {
        value["status"] = Value::String("completed".into());
        normalized = serde_json::to_vec(&value).map_err(|_| GatewayError::Interrupted)?;
        normalized.as_slice()
    } else {
        bytes
    };
    let response = crate::protocol::parse_response(protocol, bytes).map_err(|mut error| {
        if let GatewayError::Upstream { diagnostic, .. } = &mut error {
            *diagnostic = Some(errors::diagnostic(&value, UpstreamPhase::HttpResponse, None));
        }
        error
    })?;
    let items = if matches!(
        protocol,
        WireProtocol::OpenAiResponses | WireProtocol::CodexResponses
    ) {
        value["output"].as_array()
    } else {
        None
    };
    let mut events = Vec::with_capacity(response.content.len() + items.map_or(0, Vec::len) + 3);
    events.push(StreamEvent::Start {
        response_id: response.response_id,
        model: response.model,
    });
    for (index, content) in response.content.into_iter().enumerate() {
        if let Some(id) = items
            .and_then(|items| items.get(index))
            .and_then(|item| item["id"].as_str())
        {
            events.push(StreamEvent::ContentBlockId {
                index: index as u32,
                protocol,
                id: id.to_owned(),
            });
        }
        events.push(StreamEvent::ContentBlock {
            index: index as u32,
            content,
        });
    }
    events.push(StreamEvent::Usage(response.usage));
    events.push(StreamEvent::Stop(response.stop));
    Ok(events)
}
