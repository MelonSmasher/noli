//! Shared metered API HTTP mechanics; endpoints and capabilities belong to each adapter.
use crate::auth::AccessGrant;
use crate::canonical::{ErrorClass, GatewayError, StreamEvent, WireProtocol};
use crate::protocol::{StreamDecoder, StreamTransport};
use crate::provider::openai::reasoning::ReplayGuard;
use crate::provider::{ProviderError, ProxySpec, UpstreamChunk, UpstreamResponse};
use bytes::{Bytes, BytesMut};
use futures::{StreamExt, stream, stream::BoxStream};
use http::{HeaderMap, HeaderValue};
use parking_lot::Mutex;
use serde_json::Value;
use std::sync::Arc;
use tokio::time::Duration;
use tokio_util::sync::CancellationToken;
use url::Url;

pub(crate) const LIMIT: usize = 32 * 1024 * 1024;
pub(crate) type Classifier = fn(u16, &[u8]) -> ErrorClass;

pub(crate) struct Transport {
    direct: reqwest::Client,
    proxies: Mutex<Vec<(ProxySpec, reqwest::Client)>>,
}
impl Transport {
    pub fn new() -> Result<Self, ProviderError> {
        Ok(Self {
            direct: client(None)?,
            proxies: Mutex::new(Vec::new()),
        })
    }
    pub fn client(&self, proxy: Option<&ProxySpec>) -> Result<reqwest::Client, ProviderError> {
        let Some(proxy @ ProxySpec::Url(_)) = proxy else {
            return Ok(self.direct.clone());
        };
        let mut clients = self.proxies.lock();
        if let Some((_, client)) = clients.iter().find(|(key, _)| key == proxy) {
            return Ok(client.clone());
        }
        let client = client(Some(proxy))?;
        if clients.len() == 32 {
            clients.remove(0);
        }
        clients.push((proxy.clone(), client.clone()));
        Ok(client)
    }
}
fn client(proxy: Option<&ProxySpec>) -> Result<reqwest::Client, ProviderError> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(30));
    if let Some(ProxySpec::Url(url)) = proxy {
        builder = builder.proxy(reqwest::Proxy::all(url.as_str()).map_err(transport_error)?);
    }
    builder.build().map_err(transport_error)
}
pub(crate) fn endpoint(base: &Url, path: &str) -> Result<Url, ProviderError> {
    if !matches!(base.scheme(), "https" | "http")
        || base.host_str().is_none()
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
    {
        return Err(ProviderError::Unsupported("upstream endpoint URL".into()));
    }
    let mut url = base.clone();
    url.set_path(&format!("{}/{path}", base.path().trim_end_matches('/')));
    Ok(url)
}
pub(crate) fn headers(
    account: &HeaderMap,
    access: &AccessGrant,
) -> Result<HeaderMap, ProviderError> {
    let mut headers = account.clone();
    // Machine-only custom headers are supported; caller extra_headers are never copied.
    for name in [
        "authorization",
        "proxy-authorization",
        "x-api-key",
        "x-goog-api-key",
        "cookie",
        "host",
        "content-length",
        "transfer-encoding",
        "connection",
        "upgrade",
        "trailer",
        "te",
    ] {
        headers.remove(name);
    }
    if let Some((name, value)) = access.header.to_header().map_err(|_| wire_error())? {
        headers.insert(name, value);
    }
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    Ok(headers)
}
pub(crate) async fn guarded<T>(
    cancel: &CancellationToken,
    deadline: impl Into<crate::provider::Deadline>,
    future: impl Future<Output = T>,
) -> Result<T, ProviderError> {
    let deadline = deadline.into();
    tokio::select! { biased;
        _ = cancel.cancelled() => Err(ProviderError::Cancelled),
        _ = deadline.wait() => Err(deadline.error()),
        result = future => Ok(result),
    }
}
pub(crate) async fn collect(
    response: reqwest::Response,
    cancel: &CancellationToken,
    deadline: impl Into<crate::provider::Deadline> + Copy,
    limit: usize,
) -> Result<Bytes, ProviderError> {
    let mut input = response.bytes_stream();
    let mut buffer = BytesMut::new();
    while let Some(chunk) = guarded(cancel, deadline, input.next()).await? {
        let chunk = chunk.map_err(transport_error)?;
        if buffer.len().saturating_add(chunk.len()) > limit {
            return Err(wire_error());
        }
        buffer.extend_from_slice(&chunk);
    }
    Ok(buffer.freeze())
}
pub(crate) fn upstream(
    status: u16,
    headers: &HeaderMap,
    body: &[u8],
    classify: Classifier,
) -> ProviderError {
    ProviderError::Upstream {
        class: classify(status, body),
        status,
        retry_after_ms: super::super::openai::errors::retry_after(
            headers,
            crate::auth::lifecycle::now_ms(),
        ),
        diagnostic: None,
    }
}
pub(crate) async fn checked(
    response: reqwest::Response,
    cancel: &CancellationToken,
    deadline: impl Into<crate::provider::Deadline> + Copy,
    classify: Classifier,
) -> Result<reqwest::Response, ProviderError> {
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = collect(response, cancel, deadline, 64 * 1024).await?;
    Err(upstream(status, &headers, &bytes, classify))
}
pub(crate) async fn json_response(
    response: reqwest::Response,
    cancel: &CancellationToken,
    deadline: impl Into<crate::provider::Deadline> + Copy,
    classify: Classifier,
) -> Result<Value, ProviderError> {
    let response = checked(response, cancel, deadline, classify).await?;
    let body = collect(response, cancel, deadline, LIMIT).await?;
    serde_json::from_slice(&body).map_err(|_| wire_error())
}

pub(crate) struct DecodeOptions {
    pub protocol: WireProtocol,
    pub streaming: bool,
    pub error: fn(&Value) -> GatewayError,
    pub ignore: fn(&Value) -> bool,
    pub replay: Arc<ReplayGuard>,
    pub progress: crate::provider::AttemptProgress,
    pub binding: crate::provider::openai::reasoning::ReplayBinding,
}
pub(crate) async fn decode(
    response: reqwest::Response,
    cancel: CancellationToken,
    deadline: impl Into<crate::provider::Deadline>,
    classify: Classifier,
    options: DecodeOptions,
) -> Result<UpstreamResponse, ProviderError> {
    let deadline = deadline.into();
    let response = checked(response, &cancel, deadline, classify).await?;
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let streaming = options.streaming
        || headers
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|h| h.starts_with("text/event-stream"));
    let state = Body {
        input: response.bytes_stream().boxed(),
        cancel,
        deadline,
        progress: options.progress,
        decoder: streaming.then(|| {
            StreamDecoder::new(options.protocol, StreamTransport::Sse)
                .with_error_classifier(options.error)
                .with_ignored_response_events(options.ignore)
        }),
        protocol: options.protocol,
        buffer: BytesMut::new(),
        done: false,
        scan_from: 0,
        line_start: 0,
        eof: false,
        replay: options.replay,
        binding: options.binding,
    };
    let body = stream::unfold(state, |mut state| async move {
        if state.done {
            return None;
        }
        let result = state.next().await;
        if result.is_err() {
            state.done = true;
        }
        Some((result, state))
    })
    .boxed();
    Ok(UpstreamResponse {
        status,
        headers,
        body,
    })
}
struct Body {
    input: BoxStream<'static, Result<Bytes, reqwest::Error>>,
    decoder: Option<StreamDecoder>,
    protocol: WireProtocol,
    buffer: BytesMut,
    cancel: CancellationToken,
    deadline: crate::provider::Deadline,
    progress: crate::provider::AttemptProgress,
    done: bool,
    scan_from: usize,
    line_start: usize,
    eof: bool,
    replay: Arc<ReplayGuard>,
    binding: crate::provider::openai::reasoning::ReplayBinding,
}
impl Body {
    async fn next(&mut self) -> Result<UpstreamChunk, ProviderError> {
        loop {
            if self.cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }
            if self.deadline.expired() {
                return Err(self.deadline.error());
            }
            if self.decoder.is_some() {
                if let Some(raw) = self.frame() {
                    let decoder = self.decoder.as_mut().ok_or_else(wire_error)?;
                    let mut events = decoder.push(&raw);
                    if raw.last() == Some(&b'\r') {
                        events.extend(decoder.push(b"\n"));
                    }
                    let value = crate::provider::openai::stream::frame_value(&raw);
                    self.replay.observe(&mut events, value.as_ref(), &self.binding).await?;
                    self.done = events.iter().any(StreamEvent::is_terminal);
                    let raw = sanitize(self.protocol, &events).unwrap_or(raw);
                    return Ok(UpstreamChunk {
                        raw,
                        events: events.into(),
                    });
                }
                if self.eof {
                    self.done = true;
                    let events = self.decoder.as_mut().ok_or_else(wire_error)?.finish();
                    return Ok(UpstreamChunk {
                        raw: sanitize(self.protocol, &events).unwrap_or_default(),
                        events: events.into(),
                    });
                }
            } else if self.eof {
                self.done = true;
                let mut events = nonstream(self.protocol, &self.buffer)?;
                let value = serde_json::from_slice(&self.buffer).ok();
                self.replay.observe(&mut events, value.as_ref(), &self.binding).await?;
                return Ok(UpstreamChunk {
                    raw: self.buffer.split().freeze(),
                    events: events.into(),
                });
            }
            match guarded(&self.cancel, self.deadline, self.input.next()).await? {
                Some(Ok(bytes)) => {
                    self.progress.received(bytes.len());
                    if self.buffer.len().saturating_add(bytes.len()) > LIMIT {
                        return Err(wire_error());
                    }
                    self.buffer.extend_from_slice(&bytes);
                }
                Some(Err(error)) => return Err(transport_error(error)),
                None => self.eof = true,
            }
        }
    }
    fn frame(&mut self) -> Option<Bytes> {
        while let Some(relative) = self.buffer[self.scan_from..]
            .iter()
            .position(|byte| matches!(byte, b'\r' | b'\n'))
        {
            let end = self.scan_from + relative;
            if self.buffer[end] == b'\r' && end + 1 == self.buffer.len() && !self.eof {
                self.scan_from = end;
                return None;
            }
            let width = if self.buffer[end] == b'\r' && self.buffer.get(end + 1) == Some(&b'\n') {
                2
            } else {
                1
            };
            let boundary = end == self.line_start;
            self.line_start = end + width;
            self.scan_from = self.line_start;
            if boundary {
                let raw = self.buffer.split_to(self.scan_from).freeze();
                self.scan_from = 0;
                self.line_start = 0;
                return Some(raw);
            }
        }
        self.scan_from = self.buffer.len();
        None
    }
}
fn sanitize(protocol: WireProtocol, events: &[StreamEvent]) -> Option<Bytes> {
    let error = events.iter().find_map(|event| {
        if let StreamEvent::Error(error) = event {
            Some(error)
        } else {
            None
        }
    })?;
    let (_, bytes) = crate::protocol::encode_error(protocol, error);
    let mut out = BytesMut::with_capacity(bytes.len() + 22);
    out.extend_from_slice(b"event: error\ndata: ");
    out.extend_from_slice(&bytes);
    out.extend_from_slice(b"\n\n");
    Some(out.freeze())
}
fn nonstream(protocol: WireProtocol, bytes: &[u8]) -> Result<Vec<StreamEvent>, ProviderError> {
    let response = crate::protocol::parse_response(protocol, bytes).map_err(protocol_error)?;
    let mut events = Vec::with_capacity(response.content.len() + 3);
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
pub(crate) fn protocol_error(error: GatewayError) -> ProviderError {
    match error {
        GatewayError::Capability { feature, .. } => ProviderError::Unsupported(feature),
        GatewayError::Upstream { diagnostic: Some(diagnostic), .. } => ProviderError::Upstream {
            class: crate::canonical::ErrorClass::Transient,
            status: 502,
            retry_after_ms: None,
            diagnostic: Some(diagnostic),
        },
        _ => wire_error(),
    }
}
pub(crate) fn wire_error() -> ProviderError {
    ProviderError::Decode("provider protocol".into())
}
pub(crate) fn transport_error(error: reqwest::Error) -> ProviderError {
    crate::provider::reqwest_transport_error(error)
}
pub(crate) fn ignore_none(_: &Value) -> bool {
    false
}
